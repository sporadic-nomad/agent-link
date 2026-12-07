use super::*;

pub(super) fn run(
    shared: Arc<Shared>,
    child: RpcChild,
    incoming: Receiver<RpcEvent>,
    wakes: Receiver<()>,
) {
    run_loop(shared, incoming, wakes, |line, deadline| {
        child.send_line_tracked(line, deadline)
    });
    drop(child);
}
pub(super) fn run_loop(
    shared: Arc<Shared>,
    incoming: Receiver<RpcEvent>,
    wakes: Receiver<()>,
    mut send: impl FnMut(&str, Instant) -> crate::Result<crate::rpc::RpcWriteReceipt>,
) {
    let mut draining = false;
    loop {
        if let Err(f) = maintenance(&shared, &mut draining) {
            shared.stop(f);
        }
        if lock(&shared.state).snapshot.failure.is_some() {
            break;
        }
        if !draining {
            for control in [true, false] {
                if let Some((completion, line, deadline)) = take_write(&shared, control) {
                    match send(&line, deadline) {
                        Ok(receipt) => {
                            let mut state = lock(&shared.state);
                            if matches!(receipt.status(), RpcWriteStatus::Finished(o) if o != RpcWriteOutcome::Written)
                            {
                                state.input_closed = true;
                                draining = true;
                            }
                            if let Some(p) =
                                state
                                    .pending
                                    .iter_mut()
                                    .find(|p| match (&p.request, &completion) {
                                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                                        _ => false,
                                    })
                            {
                                p.receipt = Some(receipt);
                            }
                            if draining {
                                break;
                            }
                        }
                        Err(error) => {
                            // Rejected admission emits no bytes; Closed can precede
                            // buffered native responses and the ordered EOF event.
                            {
                                let mut state = lock(&shared.state);
                                if matches!(error, Error::Closed) {
                                    state.input_closed = true;
                                }
                                if let Some(p) = state.pending.iter_mut().find(|p| {
                                    match (&p.request, &completion) {
                                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                                        _ => false,
                                    }
                                }) {
                                    p.dispatched = false;
                                }
                            }
                            if matches!(error, Error::Closed) {
                                draining = true;
                            } else if deadline <= Instant::now() {
                                // The transport refuses a line whose deadline passed after
                                // this pass's maintenance: the same failure as when
                                // maintenance sees it.
                                shared.stop(Failure::DeadlineExceeded);
                            } else {
                                shared.stop(Failure::WriteFailed);
                            }
                            break;
                        }
                    }
                }
            }
        }
        crossbeam_channel::select! {
            recv(incoming) -> event => {
                let result = match event {
                    Ok(RpcEvent::Line { seq, line, .. }) => ingress(&shared, seq, &line),
                    Ok(RpcEvent::StdinError { .. }) => { lock(&shared.state).input_closed = true; draining = true; Ok(()) },
                    Ok(RpcEvent::Error { error, .. }) => Err(Failure::Transport(error)),
                    Ok(RpcEvent::Exit { .. }) | Err(_) => Err(Failure::Eof),
                };
                if let Err(f) = result { shared.stop(f); }
            }
            recv(wakes) -> _ => {}
            default(Duration::from_millis(5)) => {}
        }
    }
}
/// A frame for the transport: its ticket, its line and its deadline.
type Outgoing = (Option<Arc<Completion<RequestOutcome>>>, String, Instant);
/// A lane's next frame for the transport, marked as dispatched.
pub(super) fn take_write(shared: &Shared, control: bool) -> Option<Outgoing> {
    let mut state = lock(&shared.state);
    // Under the lock that `stop` classifies the requests under: one that it has settled
    // as never sent must never be written afterwards.
    if state.snapshot.failure.is_some() {
        return None;
    }
    next_write(&mut state.pending, control).map(|p| {
        p.dispatched = true;
        (p.request.clone(), p.line.take().unwrap(), p.deadline)
    })
}
fn next_write(pending: &mut VecDeque<Pending>, control: bool) -> Option<&mut Pending> {
    if pending.iter().any(|p| {
        p.control == control
            && p.dispatched
            && !matches!(
                p.receipt.as_ref().map(crate::rpc::RpcWriteReceipt::status),
                Some(RpcWriteStatus::Finished(_))
            )
    }) {
        return None;
    }
    let index = pending
        .iter()
        .position(|p| p.control == control && !p.dispatched)?;
    // A session/cancel names no prompt. A later prompt may enter the transport FIFO
    // only after every earlier cancel has entered it, even when the control lane stalls.
    if matches!(pending[index].action, Action::Prompt)
        && pending
            .range(..index)
            .any(|p| matches!(p.action, Action::Cancel) && !p.dispatched)
    {
        return None;
    }
    pending.get_mut(index)
}

pub(super) fn maintenance(shared: &Shared, draining: &mut bool) -> Result<(), Failure> {
    let mut finish = Vec::new();
    {
        let mut state = lock(&shared.state);
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        if state
            .permissions
            .values()
            .any(|p| p.deadline <= Instant::now())
        {
            return Err(Failure::ApprovalExpired);
        }
        *draining |= state.input_closed;
        let mut observed_failure = false;
        let now = Instant::now();
        for p in &mut state.pending {
            // Written certifies a flush before the deadline, even on a later pass.
            match p.receipt.as_ref().map(|r| r.status()) {
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                    if p.id.is_none() && !p.responded =>
                {
                    p.responded = true;
                    p.request_outcome = Some(RequestOutcome::Written);
                    if let Some(c) = &p.request {
                        finish.push((Arc::clone(c), p.request_outcome.clone().unwrap()));
                    }
                }
                _ if p.deadline <= now && !p.responded => return Err(Failure::DeadlineExceeded),
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written)) => {}
                Some(RpcWriteStatus::Finished(_)) => {
                    *draining = true;
                    observed_failure = true;
                    if p.deadline <= now {
                        return Err(Failure::WriteFailed);
                    }
                }
                _ if p.deadline <= now => return Err(Failure::DeadlineExceeded),
                _ => {}
            }
        }
        state.input_closed |= observed_failure;
    }
    for (c, o) in finish {
        c.finish(o);
    }
    lock(&shared.state).pending.retain(|p| {
        !(p.responded
            && p.request.as_ref().is_none_or(|c| c.get().is_some())
            && matches!(
                p.receipt.as_ref().map(|r| r.status()),
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
            ))
    });
    Ok(())
}
