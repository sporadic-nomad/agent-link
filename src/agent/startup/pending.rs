//! The prompt that the gate leaves to the user
//! ([`AgentProfile::leaves_dialog_to_user`](crate::agent::AgentProfile::leaves_dialog_to_user)),
//! and which matches in the raw output are older than the prompt that followed it.
//!
//! The profile only says which prompt is the latest in a text, not where it is. So for each
//! kind that ended, this keeps the position where the output was then. A match of that kind
//! counts again only if the output after that position holds it. The output before it is
//! kept, because it can hold the start of a newer prompt.

use super::rolling::RollingText;
use crate::agent::DialogKind;

/// A prompt left to the user that hasn't ended yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pending {
    pub(super) kind: DialogKind,
    /// The last check found it on the screen, so it ends when it leaves the screen. If it
    /// was found only in the raw output, only the composer or another prompt ends it.
    pub(super) on_screen: bool,
}

/// The end of the output that the screen showed at a check. The screen can be ahead of the
/// gate, so this moves on as the gate reads the chunks that were already on it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Shown {
    /// A [`RollingText`] position.
    end: u64,
    /// Chunks that the screen already showed, but the gate hasn't read yet.
    unread: u64,
}

impl Shown {
    /// `unread` is how many chunks the screen is ahead now.
    pub(super) fn now(output: &RollingText, unread: u64) -> Self {
        Self {
            end: output.end(),
            unread,
        }
    }

    /// One chunk was read, and `output` includes it.
    pub(super) fn chunk_read(&mut self, output: &RollingText) {
        if self.unread > 0 {
            self.unread -= 1;
            self.end = output.end();
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.end
    }
}

/// Where the old matches of one kind end.
#[derive(Clone, Copy, Debug)]
struct Old {
    kind: DialogKind,
    shown: Shown,
}

/// Where the old matches end, with at most one entry for each kind.
#[derive(Clone, Debug, Default)]
pub(super) struct OldMatches(Vec<Old>);

impl OldMatches {
    /// A prompt of this kind ended. `unread` is how many chunks the screen is ahead.
    pub(super) fn ended(&mut self, kind: DialogKind, output: &RollingText, unread: u64) {
        self.0.retain(|old| old.kind != kind);
        let shown = Shown::now(output, unread);
        self.0.push(Old { kind, shown });
    }

    /// One chunk was read, and `output` includes it.
    pub(super) fn chunk_read(&mut self, output: &RollingText) {
        for old in &mut self.0 {
            old.shown.chunk_read(output);
        }
    }

    /// Where the old matches of this kind end.
    pub(super) fn end(&self, kind: DialogKind) -> Option<u64> {
        let old = self.0.iter().find(|old| old.kind == kind)?;
        Some(old.shown.end())
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}
