//! Write scheduling, transport receipts, and dispatcher lifecycle.

use super::*;

/// An interrupt that the dispatcher hasn't handed to the transport. The interrupt is the
/// only control request besides `initialize`; approval replies are writes.
fn is_unsent_interrupt(p: &Pending) -> bool {
    p.action == Action::Control && p.line.is_some()
}

pub(super) fn run(
    shared: Arc<Shared>,
    child: RpcChild,
    incoming: crossbeam_channel::Receiver<RpcEvent>,
) {
    run_loop(Arc::clone(&shared), incoming, |line, deadline| {
        child.send_line_tracked(line, deadline)
    });
    drop(child);
    shared.dispatcher_finished.store(true, Ordering::Release);
}
pub(super) fn run_loop(
    shared: Arc<Shared>,
    incoming: crossbeam_channel::Receiver<RpcEvent>,
    mut send: impl FnMut(&str, Instant) -> crate::Result<RpcWriteReceipt>,
) {
    let mut draining = false;
    // The user message that is next to write, by ID, and how many of the lines that the
    // receiver already held when it became so are still to be routed. They go first, so
    // that what Claude had already said, such as another session's ID, is acted on before
    // the message is written. Bounded by the receiver's length then, so later output
    // never holds a message back; control frames never wait. It isn't what keeps an
    // earlier `result` from ending the message's turn: the reader can add lines while
    // these are routed, so that is the transport's count at the writer's claim
    // (`MessageResults::last`).
    let mut backlog: Option<(String, usize)> = None;
    loop {
        let (dispatch, complete, failure) = {
            let mut state = lock(&shared.state);
            // Under the lock that `stop` classifies the frames under: one that it has
            // settled as unwritten must never be written afterwards.
            if state.snapshot.failure.is_some() {
                break;
            }
            let now = Instant::now();
            let mut failure = state
                .approvals
                .values()
                .map(|p| p.deadline)
                .chain(state.unchecked_until)
                .any(|deadline| deadline <= now)
                .then_some(Failure::Deadline);
            let mut complete = Vec::new();
            for p in &mut state.pending {
                // The receipt first, read once: `Written` says that the transport's writer
                // flushed the line before its deadline, which can be just before it while
                // this pass comes just after it. A write that needs only that is on time.
                let status = p.receipt.as_ref().map(RpcWriteReceipt::status);
                let written = status == Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written));
                match status {
                    Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                        if p.action == Action::Write =>
                    {
                        p.committed = Some(Outcome::Written);
                    }
                    Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written)) => {}
                    Some(RpcWriteStatus::Finished(_)) => {
                        draining = true;
                    }
                    _ => {}
                }
                if p.deadline <= now && (p.committed.is_none() || !written) {
                    failure = Some(Failure::Deadline);
                }
                if let Some(outcome) = p.committed.clone() {
                    complete.push((Arc::clone(&p.ticket), outcome));
                }
            }
            if draining {
                state.draining = true;
            }
            // Registration remains charged until publication on the next pass.
            prune(&mut state);
            let ordinary_active = state.pending.iter().any(|p| {
                !p.control
                    && p.line.is_none()
                    && !p.receipt.as_ref().is_some_and(|r| {
                        matches!(
                            r.status(),
                            RpcWriteStatus::Finished(RpcWriteOutcome::Written)
                        )
                    })
            });
            let control_active = state.pending.iter().any(|p| {
                p.control
                    && p.line.is_none()
                    && !p.receipt.as_ref().is_some_and(|r| {
                        matches!(
                            r.status(),
                            RpcWriteStatus::Finished(RpcWriteOutcome::Written)
                        )
                    })
            });
            // An interrupt names no turn. A message admitted after one may enter the
            // transport's FIFO only after it, even while the control lane is busy with
            // another frame: written after the message, the interrupt would stop the
            // message's turn instead of the one that it was admitted for.
            let interrupt = state.pending.iter().position(is_unsent_interrupt);
            let dispatch = state
                .pending
                .iter_mut()
                .enumerate()
                .filter(|(index, p)| {
                    failure.is_none()
                        && !draining
                        && p.line.is_some()
                        && if p.control {
                            !control_active
                        } else {
                            !ordinary_active && interrupt.is_none_or(|at| *index < at)
                        }
                })
                .map(|(_, p)| p)
                .min_by_key(|p| !p.control)
                .and_then(|p| {
                    if !p.control {
                        if !matches!(&backlog, Some((id, _)) if *id == p.id) {
                            backlog = Some((p.id.clone(), incoming.len()));
                        }
                        if matches!(&backlog, Some((_, left)) if *left > 0) {
                            return None;
                        }
                        backlog = None;
                    }
                    p.line.take().map(|line| {
                        p.dispatched = true;
                        (p.id.clone(), line, p.deadline)
                    })
                });
            (dispatch, complete, failure)
        };
        for (ticket, outcome) in complete {
            ticket.finish(outcome);
        }
        if let Some(failure) = failure {
            shared.stop(failure);
            break;
        }
        if let Some((id, line, deadline)) = dispatch.filter(|_| !draining) {
            match send(&line, deadline) {
                Ok(receipt) => {
                    if let Some(p) = lock(&shared.state)
                        .pending
                        .iter_mut()
                        .find(|p| p.id == id && p.receipt.is_none())
                    {
                        p.receipt = Some(receipt);
                    }
                }
                Err(Error::Closed) => {
                    let mut state = lock(&shared.state);
                    state.draining = true;
                    if let Some(p) = state.pending.iter_mut().find(|p| p.id == id) {
                        p.dispatched = false;
                    }
                    draining = true;
                }
                Err(_) => {
                    // A refused admission wrote nothing.
                    let mut state = lock(&shared.state);
                    if let Some(p) = state.pending.iter_mut().find(|p| p.id == id) {
                        p.dispatched = false;
                    }
                    drop(state);
                    // The transport refuses a line whose deadline passed after this
                    // pass's check: the same failure as when that check sees it.
                    shared.stop(if deadline <= Instant::now() {
                        Failure::Deadline
                    } else {
                        Failure::Transport
                    });
                    break;
                }
            }
        }
        let received = incoming.recv_timeout(Duration::from_millis(5));
        if let (Ok(_), Some((_, left))) = (&received, &mut backlog) {
            *left = left.saturating_sub(1);
        }
        match received {
            Ok(RpcEvent::Line { seq, line, .. }) => {
                if let Err(failure) = route(&shared, seq, &line) {
                    shared.stop(failure);
                }
            }
            Ok(RpcEvent::StdinError { .. }) => {
                draining = true;
                lock(&shared.state).draining = true;
            }
            Ok(RpcEvent::Exit { .. }) => shared.stop(Failure::Eof),
            Ok(RpcEvent::Error { error, .. }) => {
                // Before the failure, which settles the tickets: whoever reads one of them
                // reads this too.
                let _ = shared.transport_error.set(error);
                shared.stop(Failure::Transport);
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => shared.stop(Failure::Eof),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
    }
}
