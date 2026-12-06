//! One kind of reply text over the four protocols' text updates.
//!
//! Codex streams deltas and then snapshots of the same item, ACP streams deltas only,
//! Claude sends each content block whole, after its partial deltas when the launch asks
//! for them, and Pi streams each text block's deltas and then the block whole. [`Replies`] turns each of them into the text that the item hasn't shown yet,
//! keeping per item only lengths and digests, never text.
use std::collections::VecDeque;
use std::fmt;

use crate::portable::{TextPhase, TextUpdate};

/// How many reply items a session tracks at once: the facade's whole memory for reply
/// text, with [`SessionEvent::reply`](super::SessionEvent::reply).
///
/// Each tracked item is a fixed-size record without text or ID (48 bytes on 64-bit
/// targets): a 64-bit digest of the native item ID, the length and a 64-bit digest of the
/// text delivered so far, the item's phase and its [`ReplyItem`]. The table is cleared at
/// each turn end. When a new item arrives with all of them in use, the one updated least
/// recently is dropped; if the agent changes that item again in the same turn, its text is
/// reported as a new item's: a delta as it comes, a snapshot whole again.
///
/// A snapshot extends an item when its first bytes have the delivered length and digest.
/// The digest is FNV-1a, not a cryptographic hash: an agent could craft a snapshot that
/// collides, and its rewrite would then pass as an extension.
pub const REPLY_ITEMS: usize = 64;

/// The facade's local identity for one reply item, unique within a session. Text with the
/// same `ReplyItem` belongs to one block; a new one starts another. It never names a
/// native item: the native IDs stay in the event's
/// [`portable`](super::SessionEvent::portable) context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReplyItem(u64);

/// The reply text that one event adds, from [`SessionEvent::reply`](super::SessionEvent::reply).
///
/// Concatenating `text` from every event that has one gives each reply item's text exactly
/// once, on every protocol, as far as each protocol streams it. `Debug` leaves the text out.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct ReplyText<'a> {
    /// Text to append to the item's text. Never empty, unless
    /// [`rewrite`](Self::rewrite) replaces the item's text with nothing.
    pub text: &'a str,
    /// The item that the text belongs to. Start a new line or block when it changes.
    pub item: ReplyItem,
    /// The item's native phase: from this event, or from an earlier snapshot of the same
    /// item (Codex reports it on snapshots, not on deltas). `Unknown` for ACP, Claude and
    /// Pi.
    pub phase: TextPhase,
    /// The agent sent a snapshot of the item that doesn't extend the text already
    /// delivered for it. `text` is then the item's whole new text, which replaces what was
    /// shown for the item instead of extending it. A host that appends it anyway shows the
    /// old text followed by the new, and loses nothing.
    pub rewrite: bool,
}

impl fmt::Debug for ReplyText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyText")
            .field("bytes", &self.text.len())
            .field("item", &self.item)
            .field("phase", &self.phase)
            .field("rewrite", &self.rewrite)
            .finish()
    }
}

/// What an event adds, as an offset into its own text: kept on the event, so the text is
/// never copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reply {
    pub(super) start: usize,
    pub(super) item: ReplyItem,
    pub(super) phase: TextPhase,
    pub(super) rewrite: bool,
}

/// FNV-1a, 64 bits, fed in pieces: the digest of a text doesn't depend on how it was split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Digest(u64);

impl Digest {
    const EMPTY: Self = Self(0xcbf2_9ce4_8422_2325);

    fn of(bytes: &[u8]) -> Self {
        Self::EMPTY.then(bytes)
    }

    fn then(self, bytes: &[u8]) -> Self {
        Self(bytes.iter().fold(self.0, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        }))
    }
}

/// One item's delivered text, without the text.
#[derive(Debug)]
struct Tracked {
    /// The native item ID's digest; `None` for text without one.
    key: Option<Digest>,
    item: ReplyItem,
    len: usize,
    digest: Digest,
    phase: TextPhase,
}

impl Tracked {
    /// What `text` adds to this item, which it then holds.
    fn update(&mut self, text: &str, update: TextUpdate) -> Option<Reply> {
        let start = match update {
            TextUpdate::Delta => {
                self.len += text.len();
                self.digest = self.digest.then(text.as_bytes());
                0
            }
            TextUpdate::Replace => {
                let extends = text.len() >= self.len
                    && text.is_char_boundary(self.len)
                    && Digest::of(&text.as_bytes()[..self.len]) == self.digest;
                if !extends {
                    self.len = text.len();
                    self.digest = Digest::of(text.as_bytes());
                    return Some(self.reply(0, true));
                }
                let start = self.len;
                self.digest = self.digest.then(&text.as_bytes()[start..]);
                self.len = text.len();
                start
            }
        };
        (start < text.len()).then(|| self.reply(start, false))
    }

    fn reply(&self, start: usize, rewrite: bool) -> Reply {
        Reply {
            start,
            item: self.item,
            phase: self.phase,
            rewrite,
        }
    }
}

/// How a protocol's snapshots relate to what came before them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// Codex, ACP and Pi: a snapshot holds its item's whole text, deltas included.
    Items,
    /// Claude: each whole `assistant` text is one content block and its own item. Partial
    /// deltas, which carry no message ID, belong to the next whole text.
    Blocks,
}

/// The facade's reply-text state for the root session; see [`REPLY_ITEMS`].
#[derive(Debug)]
pub(super) struct Replies {
    mode: Mode,
    /// Least recently updated first. At most [`REPLY_ITEMS`]; at most one for Claude.
    items: VecDeque<Tracked>,
    next: u64,
}

impl Replies {
    pub(super) fn new(mode: Mode) -> Self {
        Self {
            mode,
            items: VecDeque::new(),
            next: 0,
        }
    }

    /// What a root, live text update adds to its item.
    pub(super) fn text(
        &mut self,
        item: Option<&str>,
        text: &str,
        update: TextUpdate,
        phase: TextPhase,
    ) -> Option<Reply> {
        match (self.mode, update) {
            (Mode::Items, _) | (Mode::Blocks, TextUpdate::Delta) => {
                let key = match self.mode {
                    Mode::Items => item.map(|id| Digest::of(id.as_bytes())),
                    Mode::Blocks => None,
                };
                let tracked = self.track(key);
                if phase != TextPhase::Unknown {
                    tracked.phase = phase;
                }
                tracked.update(text, update)
            }
            (Mode::Blocks, TextUpdate::Replace) => {
                // The block that its partial deltas streamed, or a new one.
                let mut block = self.items.pop_front().unwrap_or_else(|| {
                    let item = self.next_item();
                    Tracked {
                        key: None,
                        item,
                        len: 0,
                        digest: Digest::EMPTY,
                        phase,
                    }
                });
                block.update(text, update)
            }
        }
    }

    /// A root event that names an item of its own, such as an ACP tool call, ends the text
    /// that had no item ID: text after it starts a new item.
    pub(super) fn boundary(&mut self) {
        self.items.retain(|tracked| tracked.key.is_some());
    }

    /// The turn has ended: nothing more is reconciled against its text.
    pub(super) fn clear(&mut self) {
        self.items.clear();
    }

    fn next_item(&mut self) -> ReplyItem {
        let item = ReplyItem(self.next);
        self.next = self.next.wrapping_add(1);
        item
    }

    /// The item with `key`, most recently updated from now on, added if new.
    fn track(&mut self, key: Option<Digest>) -> &mut Tracked {
        let tracked = match self.items.iter().position(|tracked| tracked.key == key) {
            Some(index) => self.items.remove(index).expect("index is in range"),
            None => {
                if self.items.len() >= REPLY_ITEMS {
                    self.items.pop_front();
                }
                Tracked {
                    key,
                    item: self.next_item(),
                    len: 0,
                    digest: Digest::EMPTY,
                    phase: TextPhase::Unknown,
                }
            }
        };
        self.items.push_back(tracked);
        self.items.back_mut().expect("just pushed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELTA: TextUpdate = TextUpdate::Delta;
    const REPLACE: TextUpdate = TextUpdate::Replace;
    const UNKNOWN: TextPhase = TextPhase::Unknown;

    /// The text that `reply` selects from `text`.
    fn added(text: &str, reply: Option<Reply>) -> Option<(&str, bool)> {
        reply.map(|reply| (&text[reply.start..], reply.rewrite))
    }

    #[test]
    fn the_record_is_small_and_holds_no_text() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Tracked>(), 48);
        assert_eq!(
            Digest::of(b"hello world"),
            Digest::of(b"hello").then(b" world")
        );
        assert_ne!(Digest::of(b"ab"), Digest::of(b"ba"));
    }

    #[test]
    fn items_append_deltas_and_only_the_new_part_of_a_snapshot() {
        let mut replies = Replies::new(Mode::Items);
        let mut text = |item, text, update| replies.text(Some(item), text, update, UNKNOWN);
        assert_eq!(added("", text("m", "", REPLACE)), None);
        assert_eq!(added("Hel", text("m", "Hel", DELTA)), Some(("Hel", false)));
        assert_eq!(added("lo", text("m", "lo", DELTA)), Some(("lo", false)));
        // The same text again, then text that extends it.
        assert_eq!(added("Hello", text("m", "Hello", REPLACE)), None);
        assert_eq!(
            added("Hello!", text("m", "Hello!", REPLACE)),
            Some(("!", false))
        );
        // Another item's whole snapshot.
        assert_eq!(
            added("whole", text("n", "whole", REPLACE)),
            Some(("whole", false))
        );
        assert_eq!(added("", text("m", "", DELTA)), None);
    }

    #[test]
    fn a_snapshot_that_does_not_extend_its_item_is_a_rewrite() {
        let mut replies = Replies::new(Mode::Items);
        let mut text = |text, update| replies.text(Some("m"), text, update, UNKNOWN);
        text("draft", DELTA);
        assert_eq!(
            added("final", text("final", REPLACE)),
            Some(("final", true))
        );
        // Shorter is a rewrite too, even as a prefix.
        assert_eq!(added("fin", text("fin", REPLACE)), Some(("fin", true)));
        // The delivered `finé` ends inside this snapshot's `é`.
        text("é", DELTA);
        assert_eq!(
            added("finxé", text("finxé", REPLACE)),
            Some(("finxé", true))
        );
        // The rewrite is what the item holds now.
        assert_eq!(
            added("finxé and more", text("finxé and more", REPLACE)),
            Some((" and more", false))
        );
        assert_eq!(added("", text("", REPLACE)), Some(("", true)));
    }

    #[test]
    fn a_snapshots_phase_applies_to_its_items_later_deltas() {
        let mut replies = Replies::new(Mode::Items);
        replies.text(Some("m"), "", REPLACE, TextPhase::Commentary);
        let reply = replies.text(Some("m"), "x", DELTA, UNKNOWN).unwrap();
        assert_eq!(reply.phase, TextPhase::Commentary);
        let other = replies.text(Some("n"), "y", DELTA, UNKNOWN).unwrap();
        assert_eq!(other.phase, UNKNOWN);
        assert_ne!(other.item, reply.item);
    }

    #[test]
    fn text_without_an_item_id_ends_at_an_item_of_another_kind() {
        let mut replies = Replies::new(Mode::Items);
        let first = replies.text(None, "a", DELTA, UNKNOWN).unwrap();
        assert_eq!(
            replies.text(None, "b", DELTA, UNKNOWN).unwrap().item,
            first.item
        );
        replies.boundary();
        let second = replies.text(None, "c", DELTA, UNKNOWN).unwrap();
        assert_ne!(second.item, first.item);
    }

    #[test]
    fn claude_blocks_take_their_partial_deltas_into_account() {
        let mut replies = Replies::new(Mode::Blocks);
        let mut text = |text, update| replies.text(None, text, update, UNKNOWN);
        // Without partial messages: each whole block is new.
        let first = text("Hello", REPLACE).unwrap();
        assert_eq!((first.start, first.rewrite), (0, false));
        let second = text("Hello", REPLACE).unwrap();
        assert_ne!(second.item, first.item);
        // With them: the block's whole text adds nothing to its deltas.
        let delta = text("Wor", DELTA).unwrap();
        text("ld", DELTA);
        assert_eq!(text("World", REPLACE), None);
        // A block whose deltas fell short, and one that they contradict.
        text("Wo", DELTA);
        assert_eq!(added("Word", text("Word", REPLACE)), Some(("rd", false)));
        let block = text("draft", DELTA).unwrap();
        let rewrite = text("final", REPLACE).unwrap();
        assert_eq!((rewrite.start, rewrite.rewrite), (0, true));
        assert_eq!(rewrite.item, block.item);
        assert!(delta.item > second.item && block.item > delta.item);
    }

    #[test]
    fn the_cap_drops_the_least_recently_updated_item() {
        let mut replies = Replies::new(Mode::Items);
        let ids: Vec<String> = (0..=REPLY_ITEMS).map(|i| format!("item-{i}")).collect();
        let mut text = |id: &str, text, update| replies.text(Some(id), text, update, UNKNOWN);
        text(&ids[0], "first", DELTA);
        text(&ids[1], "second", DELTA);
        // Updated last, so kept.
        text(&ids[0], "!", DELTA);
        for id in &ids[2..] {
            text(id, "x", DELTA);
        }
        assert_eq!(replies.items.len(), REPLY_ITEMS);
        let mut text = |id: &str, text, update| replies.text(Some(id), text, update, UNKNOWN);
        assert_eq!(added("first!", text(&ids[0], "first!", REPLACE)), None);
        // `item-1` was dropped: its snapshot is a new item's whole text again.
        assert_eq!(
            added("second", text(&ids[1], "second", REPLACE)),
            Some(("second", false))
        );
        assert_eq!(replies.items.len(), REPLY_ITEMS);
        replies.clear();
        assert!(replies.items.is_empty());
    }
}
