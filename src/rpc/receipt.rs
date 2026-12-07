//! Per-admission observations. No history is retained by the transport.

use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use super::input::QueuedInput;
use super::lock;

/// Why an admitted stdin write did not receive a successful flush receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RpcWriteFailure {
    /// The absolute deadline elapsed, including time waiting in the queue.
    DeadlineExceeded,
    /// EOF, transport failure, or teardown stopped input.
    Closed,
    /// [`RpcWriteReceipt::cancel_queued`] withdrew the line before the writer claimed it.
    Cancelled,
    /// Writing or flushing failed. No payload-bearing error string is retained.
    Io(std::io::ErrorKind),
}

/// Terminal transport observation for one admitted line; never a provider receipt.
///
/// Treat unknown future variants (the `_` match arm) like [`Self::PossiblyWritten`]:
/// bytes may have reached the child, so never automatically resend. Only
/// [`Self::NotWritten`] establishes that no bytes from this line were emitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RpcWriteOutcome {
    /// The entire line and newline were written and flushed before the deadline.
    Written,
    /// The writer never started this line. No bytes from it were emitted.
    NotWritten(RpcWriteFailure),
    /// Writing started, but successful flush was not established. Zero, some, or all
    /// bytes may have reached the child. Never automatically resend this operation.
    PossiblyWritten(RpcWriteFailure),
}

/// Snapshot of an admitted write. A successful admission initially queues the line;
/// the writer may advance it before the caller first observes the receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RpcWriteStatus {
    /// Accepted, waiting for the writer.
    Queued,
    /// The writer has claimed the line; emission may have begun.
    Writing,
    /// A sticky terminal outcome.
    Finished(RpcWriteOutcome),
}

#[derive(Debug)]
pub(super) struct ReceiptState {
    status: Mutex<RpcWriteStatus>,
    changed: Condvar,
    /// How many stdout lines the reader had read when the writer claimed the line. Set
    /// before the status leaves `Queued`.
    lines_read: OnceLock<u64>,
}

impl ReceiptState {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(RpcWriteStatus::Queued),
            changed: Condvar::new(),
            lines_read: OnceLock::new(),
        })
    }

    /// The writer's claim, after the reader had read `lines_read` stdout lines.
    pub(super) fn claim(&self, lines_read: u64) {
        let _ = self.lines_read.set(lines_read);
        self.set(RpcWriteStatus::Writing);
    }

    pub(super) fn set(&self, status: RpcWriteStatus) {
        let mut current = lock(&self.status);
        if !matches!(*current, RpcWriteStatus::Finished(_)) {
            *current = status;
            self.changed.notify_all();
        }
    }
}

/// A bounded, independently readable write observation from
/// [`RpcChild::send_line_tracked`](super::RpcChild::send_line_tracked).
///
/// Dropping this handle does not cancel the write. The transport retains at most one
/// receipt per admitted line, with no completion history; finished receipts retained
/// by the host consume host-owned memory. Waiting does not drain the event receiver.
/// No async runtime is required; use a blocking worker when waiting from an async host.
#[derive(Debug)]
pub struct RpcWriteReceipt {
    pub(super) state: Arc<ReceiptState>,
    /// The queue that admitted the line. Never keeps the transport alive.
    pub(super) input: Option<QueuedInput>,
}

impl RpcWriteReceipt {
    #[cfg(all(
        test,
        any(feature = "codex", feature = "acp", feature = "claude", feature = "pi")
    ))]
    pub(crate) fn finished_for_test(outcome: RpcWriteOutcome) -> Self {
        let state = ReceiptState::new();
        state.set(RpcWriteStatus::Finished(outcome));
        Self { state, input: None }
    }

    /// Reads the current status without waiting for child I/O.
    pub fn status(&self) -> RpcWriteStatus {
        *lock(&self.state.status)
    }

    /// How many stdout lines the transport's reader had read when the writer claimed
    /// this line, once it has: the lines with a smaller `seq`. The child sent each of
    /// them before any byte of this line was written, so none of them can answer it,
    /// even one that is still waiting in the event receiver. `None` while the line is
    /// queued, and for a line that the writer never claimed.
    ///
    /// A lower bound only: output that the reader hadn't read yet, such as what the pipe
    /// still held, isn't counted.
    #[cfg(any(test, feature = "claude", feature = "acp"))]
    pub(crate) fn lines_read_before_claim(&self) -> Option<u64> {
        self.state.lines_read.get().copied()
    }

    /// Withdraws the line if the writer hasn't claimed it yet. Never waits for child I/O.
    ///
    /// `true`: the line left the queue under the same lock that the writer claims lines
    /// under, so no byte of it was or will be emitted. The receipt finishes with
    /// [`RpcWriteOutcome::NotWritten`]`(`[`RpcWriteFailure::Cancelled`]`)`, its queue
    /// capacity is free again, and lines queued behind it keep their order.
    ///
    /// `false`: nothing changed. The writer has claimed the line (emission may have
    /// begun, and can't be taken back), the receipt has already finished, or the
    /// transport is gone.
    pub fn cancel_queued(&self) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.cancel(&self.state))
    }

    /// Blocks until a terminal observation, including deadline expiry or teardown.
    /// A full event receiver or blocked pipe cannot prevent settlement.
    pub fn wait(&self) -> RpcWriteOutcome {
        let mut status = lock(&self.state.status);
        loop {
            if let RpcWriteStatus::Finished(outcome) = *status {
                return outcome;
            }
            status = self
                .state
                .changed
                .wait(status)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits only until `deadline`. `None` means observation timed out; it does not
    /// cancel the write or alter the write's own deadline or outcome.
    pub fn wait_until(&self, deadline: Instant) -> Option<RpcWriteOutcome> {
        let mut status = lock(&self.state.status);
        loop {
            if let RpcWriteStatus::Finished(outcome) = *status {
                return Some(outcome);
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            status = self
                .state
                .changed
                .wait_timeout(status, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
