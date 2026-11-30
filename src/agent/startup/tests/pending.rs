//! Prompts that the profile leaves to the user while steering is on
//! (`AgentProfile::leaves_dialog_to_user`). Each prompt can be found on the screen, only in
//! the raw output, or in both.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// [`Scripted`]'s prompts, but the warning is answered too, the latest prompt in the text
/// counts, and the `leaves` kinds are left to the user, even when they suggest a key.
struct Leaving {
    leaves: &'static [DialogKind],
    /// Panic when asked about this kind.
    panics_on: Option<DialogKind>,
    asked: AtomicUsize,
}

impl Leaving {
    fn kinds(leaves: &'static [DialogKind]) -> Self {
        Self {
            leaves,
            panics_on: None,
            asked: AtomicUsize::new(0),
        }
    }

    fn trust() -> Self {
        Self::kinds(&[DialogKind::Trust])
    }

    fn panicking(panics_on: DialogKind) -> Self {
        Self {
            panics_on: Some(panics_on),
            ..Self::trust()
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

impl AgentProfile for Leaving {
    fn id(&self) -> &str {
        "leaving"
    }

    fn dialog(&self, text: &str) -> Option<Dialog> {
        let text = normalize(text).replace('❯', ">");
        let (at, kind) = [
            ("trust dialog", DialogKind::Trust),
            ("bypass warning", DialogKind::BypassWarning),
            ("update prompt", DialogKind::UpdatePrompt),
        ]
        .into_iter()
        .filter_map(|(header, kind)| Some((text.rfind(header)?, kind)))
        .max_by_key(|(at, _)| *at)?;
        let tail = &text[at..];
        let key = match (tail.rfind("> no"), tail.rfind("> yes")) {
            _ if kind == DialogKind::UpdatePrompt => Some(TrustKey::Enter),
            (None, None) => None,
            (no, yes) if no > yes => Some(TrustKey::Down),
            _ => Some(TrustKey::Enter),
        };
        Some(Dialog { kind, key })
    }

    fn input_ready(&self, screen: &str) -> bool {
        Scripted.input_ready(screen) && self.dialog(screen).is_none()
    }

    fn leaves_dialog_to_user(&self, kind: DialogKind) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed);
        assert!(self.panics_on != Some(kind), "profile bug");
        self.leaves.contains(&kind)
    }
}

const BYPASS_YES: &str = "bypass warning\n  no, exit\n> yes, i accept";
const CLEAR: &str = "\u{1b}[2J";
/// The default trust window.
const LIMIT: u64 = 12_000;
const SETTLE: u64 = 300;

/// Where a prompt can be found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Screen,
    Raw,
    Both,
}

const EVERYWHERE: [Found; 3] = [Found::Screen, Found::Raw, Found::Both];

impl Found {
    fn bytes(self, prompt: &str) -> &str {
        if self == Found::Screen { "" } else { prompt }
    }

    fn screen(self, prompt: &str) -> &str {
        if self == Found::Raw { LOADING } else { prompt }
    }
}

/// A launched gate. [`draw`](Self::draw) reads one chunk and checks the screen, as the
/// monitor does when no more chunks are queued. Each deadline fires at its own time.
struct Session<'p> {
    gate: StartupGate,
    profile: &'p dyn AgentProfile,
    t0: Instant,
    now: u64,
    /// Chunks that are already on the screen but haven't been read yet.
    unread: u64,
    screen: String,
    keys: Vec<(u64, DialogKind, TrustKey)>,
    effects: Vec<GateEffect>,
    /// After each step: the time, state and `blocking`.
    seen: Vec<(u64, AgentState, bool)>,
}

impl<'p> Session<'p> {
    /// The default timing, with the dialog settle.
    fn new(profile: &'p dyn AgentProfile) -> Self {
        Self::with(profile, Timing::default(), true)
    }

    fn with(profile: &'p dyn AgentProfile, timing: Timing, steer: bool) -> Self {
        let (gate, t0) = launched_with(timing, steer);
        Self {
            gate,
            profile,
            t0,
            now: 0,
            unread: 0,
            screen: String::new(),
            keys: Vec::new(),
            effects: Vec::new(),
            seen: Vec::new(),
        }
    }

    fn record(&mut self, effects: Vec<GateEffect>) {
        for effect in &effects {
            if let GateEffect::Key { kind, key } = effect {
                self.keys.push((self.now, *kind, *key));
            }
        }
        self.effects.extend(effects);
        let step = (self.now, self.gate.state(), self.gate.blocking());
        self.seen.push(step);
    }

    /// Fires every deadline up to `to`.
    fn wait_until(&mut self, to: u64) {
        for _ in 0..1_000 {
            let due = self
                .gate
                .next_deadline()
                .filter(|at| *at <= self.t0 + ms(to));
            let Some(at) = due else {
                self.now = to;
                return;
            };
            self.now = (at - self.t0).as_millis() as u64;
            let effects = self.gate.on_deadline(at, &self.screen, self.profile);
            self.record(effects);
        }
        panic!("the deadlines never end before {to} ms");
    }

    /// One chunk arrives at `at`, and `screen` is what it leaves on the screen.
    fn draw(&mut self, at: u64, bytes: &str, screen: &str) {
        self.draw_bytes(at, bytes.as_bytes(), screen);
    }

    fn draw_bytes(&mut self, at: u64, bytes: &[u8], screen: &str) {
        self.read(at, bytes);
        self.check(screen);
    }

    /// Reads one chunk without a check. The monitor can read several before one.
    fn read(&mut self, at: u64, bytes: &[u8]) {
        self.wait_until(at);
        self.gate.on_output(bytes, self.t0 + ms(at));
        self.unread = self.unread.saturating_sub(1);
    }

    /// [`draw`](Self::draw), when the screen already shows `unread` more chunks.
    fn draw_ahead(&mut self, at: u64, bytes: &str, screen: &str, unread: u64) {
        self.unread = unread + 1;
        self.draw(at, bytes, screen);
    }

    fn check(&mut self, screen: &str) {
        let now = self.t0 + ms(self.now);
        self.gate.set_unread_chunks(self.unread);
        self.screen = screen.into();
        let effects = self.gate.evaluate(screen, self.profile, now);
        self.record(effects);
    }

    fn show(&mut self, at: u64, found: Found, prompt: &str) {
        self.draw(at, found.bytes(prompt), found.screen(prompt));
    }

    /// The warning shown at `at` is answered with Down, then Enter, after its own settle
    /// time. Then the composer makes the agent ready.
    fn check_warning_accepted(&mut self, at: u64, found: Found, case: &str) {
        let before = self.keys.len();
        self.wait_until(at + SETTLE - 1);
        assert_eq!(self.keys.len(), before, "a key before the settle, {case}");
        self.wait_until(at + SETTLE);
        let down = (at + SETTLE, DialogKind::BypassWarning, TrustKey::Down);
        assert_eq!(self.keys[before..], [down], "{case}");
        assert!(self.gate.blocking(), "{case}");
        self.show(at + SETTLE + 50, found, BYPASS_YES);
        let enter = (at + SETTLE + 50, DialogKind::BypassWarning, TrustKey::Enter);
        assert_eq!(self.keys[before..], [down, enter], "{case}");
        self.check_never_ready(case);
        self.draw(at + SETTLE + 100, CLEAR, READY);
        assert!(self.gate.ready() && !self.gate.blocking(), "{case}");
    }

    fn check_never_ready(&self, case: &str) {
        let ready = self.seen.iter().find(|s| s.1 == AgentState::Ready);
        assert_eq!(ready, None, "{case}");
    }

    /// The gate is ready exactly `LIMIT` after `from`, with no key and nothing on screen.
    fn check_ready_at_new_limit(&mut self, from: u64, case: &str) {
        let keys = self.keys.len();
        self.wait_until(from + LIMIT - 1);
        assert!(!self.gate.ready(), "ready before the new limit, {case}");
        assert!(!self.gate.blocking(), "{case}");
        self.wait_until(from + LIMIT);
        assert!(self.gate.ready(), "not ready at the new limit, {case}");
        assert_eq!(
            notes(&self.effects).last(),
            Some(&"ready (trust window over)")
        );
        assert_eq!(self.keys.len(), keys, "{case}: {:?}", self.keys);
    }
}

/// How the warning follows the trust prompt.
#[derive(Clone, Copy, Debug)]
enum Change {
    /// One chunk holds the old trust prompt and the warning.
    OneBatch,
    /// A blank screen first, for this long.
    Blank(u64),
}

#[test]
fn the_defaults_leave_no_prompt_to_the_user() {
    for kind in [
        DialogKind::Trust,
        DialogKind::FullAccess,
        DialogKind::BypassWarning,
        DialogKind::UpdatePrompt,
    ] {
        assert!(!Scripted.leaves_dialog_to_user(kind), "{kind:?}");
    }
    assert!(Scripted.leaving_trust_to_user().is_none());
}

#[test]
fn the_warning_is_accepted_however_long_the_trust_prompt_takes() {
    let changes = [
        Change::OneBatch,
        Change::Blank(0),
        Change::Blank(1),
        Change::Blank(5_000),
        Change::Blank(LIMIT - SETTLE - 1),
    ];
    for trust in EVERYWHERE {
        for warning in EVERYWHERE {
            for change in changes {
                for (prompt, held) in [
                    (ON_NO, 200),
                    (ON_YES, 5_000),
                    (ON_YES, 60_000),
                    (UNREADABLE, 60_000),
                    (ON_NO, 3_600_000),
                ] {
                    let case = format!("{trust:?}, {warning:?}, {change:?}, {prompt:?}, {held}");
                    let profile = Leaving::trust();
                    let mut s = Session::new(&profile);
                    s.show(100, trust, prompt);
                    assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{case}");
                    s.wait_until(held);
                    assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{case}");
                    assert_eq!(s.gate.blocking(), held < 3_000, "{case}");
                    let shown = match change {
                        Change::OneBatch => {
                            let bytes = format!("{ON_YES}{CLEAR}{}", warning.bytes(BYPASS));
                            s.draw(held, &bytes, warning.screen(BYPASS));
                            held
                        }
                        Change::Blank(wait) => {
                            s.draw(held, CLEAR, LOADING);
                            s.show(held + wait, warning, BYPASS);
                            held + wait
                        }
                    };
                    assert_eq!(s.keys, [], "{case}");
                    s.check_warning_accepted(shown, warning, &case);
                }
            }
        }
    }
}

/// A raw-only prompt has no end that the gate can see, so the wait for the next prompt has
/// no limit either.
#[test]
fn a_raw_only_prompt_stays_pending_until_the_composer_or_another_prompt() {
    let hour = 3_600_000;
    let start = |s: &mut Session| {
        s.show(100, Found::Raw, ON_YES);
        // Its text leaves the buffer too.
        for n in 1..=20 {
            s.draw(n * 1_000, &"x".repeat(1_000), LOADING);
        }
        assert!(!s.gate.output.text().contains("trust"));
        s.wait_until(hour);
        assert_eq!(s.gate.state(), AgentState::TrustPrompt);
        assert!(!s.gate.blocking());
        assert_eq!(s.gate.next_deadline(), None);
        s.check_never_ready("pending");
        assert_eq!(s.keys, []);
    };
    let profile = Leaving::trust();
    for warning in EVERYWHERE {
        let mut s = Session::new(&profile);
        start(&mut s);
        s.show(hour, warning, BYPASS);
        s.check_warning_accepted(hour, warning, &format!("{warning:?}"));
    }
    let mut s = Session::new(&profile);
    start(&mut s);
    s.draw(hour, CLEAR, READY);
    assert!(s.gate.ready() && !s.gate.blocking());
}

#[test]
fn a_raw_only_prompt_ends_with_the_agent() {
    let profile = Leaving::trust();
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, ON_YES);
    s.gate.end_session();
    assert_eq!(s.gate.state(), AgentState::Exited);
    assert_eq!(s.gate.next_deadline(), None);

    // The shell is in front again. The next launch starts clean, with nothing pending and
    // no old output: the same prompt is new.
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, ON_YES);
    // Unread chunks from this launch don't make the next launch's output old.
    s.draw_ahead(200, "", UPDATE, 5);
    s.unread = 0;
    s.gate.leave();
    assert_eq!(s.gate.state(), AgentState::ShellOnly);
    let mut relaunch = |found: Option<Found>| {
        s.screen = LOADING.into();
        s.now += 100;
        s.gate.launch(s.t0 + ms(s.now));
        let launched = s.now;
        if let Some(found) = found {
            s.show(launched + 10, found, ON_YES);
            assert_eq!(s.gate.state(), AgentState::TrustPrompt);
            s.wait_until(launched + 2 * LIMIT);
            assert_eq!(s.gate.state(), AgentState::TrustPrompt);
            s.gate.leave();
        } else {
            s.check_ready_at_new_limit(launched, "relaunched");
        }
    };
    relaunch(Some(Found::Raw));
    relaunch(Some(Found::Screen));
    relaunch(None);
}

#[test]
fn declining_trust_or_no_warning_sends_no_key() {
    let profile = Leaving::trust();
    for trust in EVERYWHERE {
        // Trusted, and no warning follows.
        let mut s = Session::new(&profile);
        s.show(100, trust, ON_NO);
        s.draw(60_000, trust.bytes(ON_YES), READY);
        assert!(s.gate.ready(), "{trust:?}");
        // Declined: the agent draws something else, then exits.
        let mut declined = Session::new(&profile);
        declined.show(100, trust, ON_NO);
        declined.draw(60_000, "bye", "bye");
        declined.wait_until(60_100);
        declined.check_never_ready("declined");
        declined.gate.end_session();
        assert_eq!(declined.gate.state(), AgentState::Exited);
        declined.wait_until(120_000);
        assert_eq!((s.keys, declined.keys), (vec![], vec![]), "{trust:?}");
    }
}

#[test]
fn the_limit_never_readies_a_pending_prompt() {
    for found in EVERYWHERE {
        for prompt in [ON_NO, ON_YES, UNREADABLE] {
            let profile = Leaving::trust();
            let mut s = Session::new(&profile);
            for n in 0..200 {
                s.show(100 + n * 700, found, prompt);
            }
            let seen: Vec<_> = s.seen.iter().map(|(_, st, b)| (*st, *b)).collect();
            assert_parked(&seen, &s.effects);
            let left = s.effects.iter().filter(|e| {
                matches!(e, GateEffect::Note(n) if n.contains("the profile leaves it to the user"))
            });
            assert_eq!(left.count(), 1, "{found:?}, {prompt:?}: {:?}", s.effects);
            // A stalled monitor fires every limit late, all at once.
            let mut late = Session::new(&profile);
            late.show(100, found, prompt);
            late.gate
                .on_deadline(late.t0 + ms(60_000), found.screen(prompt), &profile);
            assert_eq!(late.gate.state(), AgentState::TrustPrompt, "{found:?}");
            assert!(!late.gate.blocking());
        }
    }
}

/// `blocking()` changes exactly when it does today for a prompt with no key.
#[test]
fn blocking_ends_at_its_normal_time() {
    let changes = |profile: &dyn AgentProfile, found: Found, prompt: &str, quiet: bool| {
        let mut s = Session::new(profile);
        s.show(100, found, prompt);
        if !quiet {
            // Never quiet, so the cap ends it.
            for n in 1..20 {
                s.show(100 + n * 200, found, prompt);
            }
        }
        s.wait_until(30_000);
        let mut changes: Vec<_> = s.seen.iter().map(|(at, _, b)| (*at, *b)).collect();
        changes.dedup_by_key(|(_, blocking)| *blocking);
        changes
    };
    for found in EVERYWHERE {
        for (quiet, lifted) in [(true, 550), (false, 3_000)] {
            let today = changes(&Scripted, found, UNREADABLE, quiet);
            assert_eq!(today, [(100, true), (lifted, false)], "{found:?}");
            for prompt in [ON_NO, ON_YES, UNREADABLE] {
                let left = changes(&Leaving::trust(), found, prompt, quiet);
                assert_eq!(left, today, "{found:?}, {prompt:?}");
            }
        }
    }
}

#[test]
fn a_blank_screen_is_ready_only_at_the_new_limit() {
    let profile = Leaving::trust();
    for found in [Found::Screen, Found::Both] {
        // Before, at and long after the first limit.
        for left in [200, 5_000, LIMIT, 60_000] {
            let case = format!("{found:?}, left at {left}");
            let mut s = Session::new(&profile);
            s.show(100, found, ON_YES);
            s.wait_until(left);
            let blocking = s.gate.blocking();
            s.draw(left, CLEAR, LOADING);
            assert_eq!(s.gate.state(), AgentState::Starting, "{case}");
            assert_eq!(s.gate.blocking(), blocking, "{case}");
            s.check_ready_at_new_limit(left, &case);

            // Its normal composer still makes it ready at once.
            let mut s = Session::new(&profile);
            s.show(100, found, ON_YES);
            s.draw(left, CLEAR, LOADING);
            s.draw(left + 600, CLEAR, READY);
            assert!(s.gate.ready(), "{case}");
        }
    }
}

#[test]
fn an_earlier_accepted_prompt_cannot_make_it_ready_sooner() {
    let profile = Leaving::trust();
    for update in EVERYWHERE {
        let accept = |s: &mut Session| {
            s.show(100, update, UPDATE);
            s.wait_until(100 + SETTLE);
            let enter = (100 + SETTLE, DialogKind::UpdatePrompt, TrustKey::Enter);
            assert_eq!(s.keys, [enter], "{update:?}");
        };
        for trust in [Found::Screen, Found::Both] {
            for left in [600, 5_000, 60_000] {
                let case = format!("{update:?}, {trust:?}, left at {left}");
                let mut s = Session::new(&profile);
                accept(&mut s);
                s.show(500, trust, ON_YES);
                s.draw(left, CLEAR, LOADING);
                s.check_ready_at_new_limit(left, &case);
            }
        }
        // Nor can it end a raw-only prompt.
        let mut s = Session::new(&profile);
        accept(&mut s);
        s.draw(500, ON_YES, LOADING);
        s.wait_until(60_000);
        assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{update:?}");
        s.check_never_ready("raw only");
    }
}

/// Another prompt gets new budgets and its own settle time, even if its kind used up its
/// budget before the prompt that was left to the user.
#[test]
fn a_different_prompt_restarts_the_key_limits() {
    let profile = Leaving::trust();
    for trust in EVERYWHERE {
        let mut s = Session::new(&profile);
        for at in [100, 2_000, 4_000] {
            s.draw(at, UPDATE, LOADING);
        }
        s.wait_until(4_200);
        assert_eq!(s.keys.len(), 2, "the budget is used up: {:?}", s.keys);
        s.show(4_200, trust, ON_YES);
        s.wait_until(60_000);
        assert_eq!(s.keys.len(), 2, "{trust:?}");
        s.draw(60_000, UPDATE, LOADING);
        s.wait_until(60_000 + SETTLE - 1);
        assert_eq!(s.keys.len(), 2, "{trust:?}: no new settle time");
        s.wait_until(60_000 + SETTLE);
        assert_eq!(s.keys.len(), 3, "{trust:?}");
        s.draw(62_000, UPDATE, LOADING);
        assert_eq!(s.keys.len(), 4, "{trust:?}");
        s.draw(64_000, UPDATE, LOADING);
        s.wait_until(66_000);
        assert_eq!(s.keys.len(), 4, "{trust:?}: still limited");
    }
}

/// Nothing is cleared while the prompt is on the screen, because the start of a newer one
/// may have arrived. Its own matches still don't count once it's gone.
#[test]
fn a_check_that_still_shows_the_prompt_keeps_the_output() {
    let profile = Leaving::trust();
    let mut s = Session::new(&profile);
    s.draw(50, "banner", LOADING);
    assert_eq!(s.gate.output.text(), "banner");
    // What the screen showed before the prompt is older, so only that is dropped.
    s.draw(100, ON_YES, ON_YES);
    let mut kept = ON_YES.to_owned();
    assert_eq!(s.gate.output.text(), kept);
    for at in [200, 5_000, 60_000] {
        s.draw(at, ON_NO, ON_NO);
        s.draw(at + 100, "part of a redraw", ON_NO);
        kept += &format!("{ON_NO}part of a redraw");
        assert_eq!(s.gate.output.text(), kept, "at {at}");
    }
    s.draw(61_000, "new output", LOADING);
    s.draw(61_100, ", and more", LOADING);
    assert_eq!(s.gate.output.text(), kept + "new output, and more");
    assert_eq!(s.gate.state(), AgentState::Starting);
    s.check_ready_at_new_limit(61_000, "only old matches");
}

/// The warning starts to arrive while the trust prompt is still pending, over several
/// checks, and never reaches the screen itself. These are Claude's own markers, because
/// its parser needs both the header and "Yes, I accept".
#[test]
fn a_warning_that_starts_while_trust_is_pending_is_accepted() {
    let copy = crate::agent::profiles::ClaudeProfile::new()
        .leaving_trust_to_user()
        .unwrap();
    let trust = "Quick safety check\n ❯ No, exit\n   Yes, I trust this folder";
    let warning = "WARNING: Claude Code running in Bypass Permissions mode\n \
                   ❯ No, exit\n   Yes, I accept";
    let bytes = warning.as_bytes();
    let left = 60_000;
    for found in [Found::Screen, Found::Both] {
        for cut in 2..=bytes.len() {
            // The rest arrives as the trust prompt leaves the screen, or just after.
            for rest_at in [left, left + 10] {
                let case = format!("{found:?}, cut at {cut}, the rest at {rest_at}");
                let mut s = Session::new(copy.as_ref());
                s.show(100, found, trust);
                s.draw_bytes(30_000, &bytes[..cut / 2], trust);
                s.draw_bytes(40_000, &bytes[cut / 2..cut], trust);
                s.wait_until(left - 1);
                assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{case}");
                assert_eq!(s.keys, [], "{case}");
                if rest_at > left {
                    s.draw(left, "", LOADING);
                }
                s.draw_bytes(rest_at, &bytes[cut..], LOADING);
                s.wait_until(rest_at + SETTLE);
                let keys: Vec<_> = s.keys.iter().map(|(_, kind, key)| (*kind, *key)).collect();
                assert_eq!(
                    keys,
                    [(DialogKind::BypassWarning, TrustKey::Down)],
                    "{case}"
                );
                assert!(s.keys[0].0 >= left + SETTLE, "{case}: {:?}", s.keys);
                s.check_never_ready(&case);
            }
        }
    }

    // The same when the trust prompt was found only in the raw output. Only the last part
    // completes the warning, and each check keeps what came before it. The first part can
    // come in the same chunk as the trust prompt, or in the next one.
    for same_chunk in [false, true] {
        for cut in 1..bytes.len() - 1 {
            let case = format!("raw only, same chunk: {same_chunk}, cut at {cut}");
            let last = (cut + bytes.len()) / 2;
            let mut s = Session::new(copy.as_ref());
            if same_chunk {
                s.draw_bytes(100, &[trust.as_bytes(), &bytes[..cut]].concat(), LOADING);
            } else {
                s.show(100, Found::Raw, trust);
                s.draw_bytes(30_000, &bytes[..cut], LOADING);
            }
            s.draw_bytes(40_000, &bytes[cut..last], LOADING);
            s.wait_until(left - 1);
            assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{case}");
            assert_eq!(s.keys, [], "{case}");
            s.draw_bytes(left, &bytes[last..], LOADING);
            s.wait_until(left + SETTLE);
            let down = (left + SETTLE, DialogKind::BypassWarning, TrustKey::Down);
            assert_eq!(s.keys, [down], "{case}");
            s.check_never_ready(&case);
        }
    }
}

/// Old matches, in the chunk that clears the prompt and repeated in every check after it.
#[test]
fn old_matches_never_restart_the_limits() {
    let profile = Leaving::trust();
    for found in [Found::Screen, Found::Both] {
        for left in [5_000, 60_000] {
            let case = format!("{found:?}, left at {left}");
            let mut s = Session::new(&profile);
            s.show(100, found, ON_NO);
            s.draw(left, &format!("{ON_YES}{CLEAR}"), LOADING);
            for n in 1..23 {
                s.draw(left + n * 500, "x", LOADING);
                assert_eq!(s.gate.state(), AgentState::Starting, "{case}");
                assert!(s.gate.output.text().contains("trust dialog"), "{case}");
            }
            // The same again for a second trust prompt.
            let again = left + LIMIT - 100;
            s.show(again, found, ON_NO);
            assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{case}");
            s.draw(again + 60_000, &format!("{ON_YES}{CLEAR}"), LOADING);
            s.draw(again + 60_500, "x", LOADING);
            assert_eq!(s.gate.state(), AgentState::Starting, "{case}");
            s.check_ready_at_new_limit(again + 60_000, &case);
        }
    }
}

/// The trust prompt was found only in the raw output, and its text stays there while the
/// warning is on the screen. When the warning's redraw can't be read for a moment, that
/// text is still old.
#[test]
fn an_old_raw_match_does_not_come_back_after_a_newer_prompt() {
    let profile = Leaving::trust();
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, ON_YES);
    let shown = 60_000;
    s.show(shown, Found::Screen, BYPASS);
    s.wait_until(shown + SETTLE);
    assert_eq!(s.keys.len(), 1);
    s.draw(shown + 1_000, "x", LOADING);
    assert!(s.gate.output.text().contains("trust dialog"));
    assert_eq!(s.gate.state(), AgentState::Starting);
    s.check_ready_at_new_limit(shown, "the warning restarted the limits only once");

    // A new trust prompt after that is found again.
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, ON_YES);
    s.show(shown, Found::Screen, BYPASS);
    s.draw(shown + 100, "x", LOADING);
    s.draw(shown + 200, ON_YES, LOADING);
    assert_eq!(s.gate.state(), AgentState::TrustPrompt);
    s.wait_until(shown + 10 * LIMIT);
    assert_eq!((s.gate.state(), s.keys), (AgentState::TrustPrompt, vec![]));
}

/// The screen still shows the trust prompt, and a newer warning is only in the raw output.
/// No key is sent while the trust prompt is up, but its checks don't lose the warning.
#[test]
fn a_newer_raw_prompt_waits_for_the_one_on_the_screen() {
    let profile = Leaving::trust();
    let one_batch = format!("{ON_YES}{BYPASS}");
    let both = one_batch.as_str();
    for (first, second) in [(ON_YES, BYPASS), ("", BYPASS), (both, ""), ("", both)] {
        let case = format!("{first:?}, {second:?}");
        let mut s = Session::new(&profile);
        s.draw(100, first, ON_YES);
        s.draw(200, second, ON_YES);
        s.draw(30_000, "x", ON_YES);
        s.wait_until(60_000);
        assert_eq!(
            (s.gate.state(), &s.keys),
            (AgentState::TrustPrompt, &vec![])
        );
        s.draw(60_000, CLEAR, LOADING);
        s.check_warning_accepted(60_000, Found::Raw, &case);
    }
    // The same if the trust prompt was first found only in the raw output.
    let mut s = Session::new(&profile);
    s.draw(100, ON_YES, LOADING);
    s.draw(200, BYPASS, ON_YES);
    s.wait_until(60_000);
    assert_eq!(
        (s.gate.state(), &s.keys),
        (AgentState::TrustPrompt, &vec![])
    );
    s.draw(60_000, CLEAR, LOADING);
    s.check_warning_accepted(60_000, Found::Raw, "raw first");

    // If the trust prompt was drawn again after the warning, the warning is the old one.
    let mut s = Session::new(&profile);
    s.draw(100, ON_YES, ON_YES);
    s.draw(200, BYPASS, ON_YES);
    s.draw(300, ON_YES, ON_YES);
    s.draw(60_000, CLEAR, LOADING);
    s.check_ready_at_new_limit(60_000, "older warning");
}

/// Output from before the prompt reached the screen is older than it, so it never gets a
/// key once the prompt has gone, even if the prompt itself can't be read there.
#[test]
fn an_older_prompt_in_the_output_gets_no_key_afterwards() {
    let profile = Leaving::trust();
    let mut s = Session::new(&profile);
    s.draw(100, UPDATE, LOADING);
    s.wait_until(100 + SETTLE);
    assert_eq!(s.keys.len(), 1);
    // The answered prompt is drawn once more, then the trust prompt is on the screen.
    s.draw(450, UPDATE, LOADING);
    s.draw(500, "", ON_YES);
    s.draw(60_000, CLEAR, LOADING);
    s.check_ready_at_new_limit(60_000, "older update prompt");
}

/// The screen was ahead at the last check, so it already showed the chunk with the update
/// prompt, but not the trust prompt. That chunk is older, even if it's read later, together
/// with the one that draws the trust prompt.
#[test]
fn an_older_prompt_from_an_unread_chunk_gets_no_key_afterwards() {
    let profile = Leaving::trust();
    for trust in [Found::Screen, Found::Both] {
        let mut s = Session::new(&profile);
        s.draw_ahead(100, "x", LOADING, 1);
        s.read(200, UPDATE.as_bytes());
        s.show(200, trust, ON_YES);
        s.draw(60_000, CLEAR, LOADING);
        s.wait_until(60_000 + SETTLE);
        assert_eq!(s.keys, [], "{trust:?}");
        s.check_ready_at_new_limit(60_000, "older update prompt");
    }
}

/// Chunks that were unread when the agent left say nothing about the next launch.
#[test]
fn a_relaunch_forgets_unread_chunks() {
    let profile = Leaving::trust();
    let mut s = Session::new(&profile);
    s.draw_ahead(100, "x", LOADING, 5);
    s.unread = 0;
    s.gate.leave();
    s.gate.launch(s.t0 + ms(200));
    s.draw(300, &format!("{ON_YES}{BYPASS}"), ON_YES);
    s.draw(60_000, CLEAR, LOADING);
    s.check_warning_accepted(60_000, Found::Raw, "relaunched");
}

/// Both kinds are left to the user. An old match of one never counts as a newer prompt
/// than the other.
#[test]
fn two_kinds_left_to_the_user_do_not_take_turns() {
    let profile = Leaving::kinds(&[DialogKind::Trust, DialogKind::UpdatePrompt]);
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, UPDATE);
    s.show(20_000, Found::Raw, ON_YES);
    s.draw(40_000, "", UPDATE);
    s.draw(60_000, "", ON_YES);
    assert_eq!(s.gate.output.text(), "");
    s.draw(80_000, &format!("{ON_YES}{UPDATE}"), LOADING);
    assert_eq!(
        s.gate.state(),
        AgentState::TrustPrompt,
        "a newer update prompt"
    );
    s.draw(100_000, CLEAR, READY);
    assert!(s.gate.ready());
    assert_eq!(s.keys, []);

    // The update prompt's text is older than the trust prompt on the screen.
    let mut s = Session::new(&profile);
    s.show(100, Found::Raw, UPDATE);
    s.draw(20_000, "", ON_YES);
    s.draw(40_000, CLEAR, LOADING);
    assert_eq!(s.gate.state(), AgentState::Starting);
    s.check_ready_at_new_limit(40_000, "older update prompt");
}

/// The screen can be ahead of the output that the gate has read. Chunks that it already
/// shows are as old as the prompt that left it.
#[test]
fn unread_output_already_on_the_screen_is_old() {
    let profile = Leaving::trust();
    for found in [Found::Screen, Found::Both] {
        let left = |unread: u64| {
            let mut s = Session::new(&profile);
            s.show(100, found, ON_NO);
            s.draw_ahead(60_000, "x", LOADING, unread);
            s
        };
        // Two more chunks were already on the screen, and the first one redraws the prompt.
        let mut s = left(2);
        s.draw(60_010, ON_YES, LOADING);
        assert_eq!(s.gate.state(), AgentState::Starting, "{found:?}");
        s.draw(60_020, CLEAR, LOADING);
        s.check_ready_at_new_limit(60_000, "unread output");

        // A chunk after those is new.
        let mut s = left(2);
        s.draw(60_010, "x", LOADING);
        s.draw(60_020, "x", LOADING);
        s.draw(60_030, ON_YES, LOADING);
        assert_eq!(s.gate.state(), AgentState::TrustPrompt, "{found:?}");

        // Unread output can hold the newer prompt too.
        let mut s = left(1);
        s.draw(60_010, &format!("{ON_YES}{BYPASS}"), LOADING);
        s.check_warning_accepted(60_010, Found::Raw, "unread warning");
    }
}

#[test]
fn output_is_collected_within_its_limit_while_a_prompt_is_pending() {
    let profile = Leaving::trust();
    let timing = Timing {
        startup_buffer_chars: 200,
        ..Timing::default()
    };
    let mut s = Session::with(&profile, timing.clone(), true);
    s.show(100, Found::Raw, ON_YES);
    s.draw(60_000, &"é".repeat(5_000), LOADING);
    assert_eq!(s.gate.output.text().chars().count(), 200);
    s.draw(60_100, BYPASS, LOADING);
    assert_eq!(s.gate.output.text().chars().count(), 200);
    s.check_warning_accepted(60_100, Found::Raw, "small buffer");

    // The same while the prompt is on the screen.
    let mut s = Session::with(&profile, timing, true);
    s.show(100, Found::Both, ON_YES);
    for at in [30_000, 60_000] {
        s.draw(at, &"é".repeat(5_000), ON_YES);
        assert_eq!(s.gate.output.text().chars().count(), 200, "at {at}");
    }
    s.draw(60_100, BYPASS, LOADING);
    assert_eq!(s.gate.output.text().chars().count(), 200);
    s.check_warning_accepted(60_100, Found::Raw, "small buffer, on the screen");
}

/// The restart keeps what has already arrived: half of a character, and half of a prompt.
#[test]
fn a_prompt_split_across_the_restart_is_found() {
    let profile = Leaving::trust();
    let warning = "bypass warning\n❯ no, exit\n  yes, i accept".as_bytes();
    for found in [Found::Screen, Found::Both] {
        for left in [5_000, 60_000] {
            for cut in 1..warning.len() {
                let case = format!("{found:?}, left at {left}, cut at {cut}");
                let mut s = Session::new(&profile);
                s.show(100, found, ON_YES);
                let mut first = format!("{ON_YES}{CLEAR}").into_bytes();
                first.extend(&warning[..cut]);
                s.draw_bytes(left, &first, LOADING);
                s.draw_bytes(left + 10, &warning[cut..], LOADING);
                s.wait_until(left + 1_000);
                let key = s.keys.first().map(|(_, kind, key)| (*kind, *key));
                assert_eq!(
                    key,
                    Some((DialogKind::BypassWarning, TrustKey::Down)),
                    "{case}"
                );
            }
        }
    }
}

/// The limit had already ended, unsettled, when the prompt first appeared.
#[test]
fn a_prompt_first_seen_after_the_limit_restarts_it_too() {
    let profile = Leaving::trust();
    let timing = Timing {
        startup_quiet: ms(50_000),
        startup_max: ms(50_000),
        ..Timing::default()
    };
    for found in [Found::Screen, Found::Both] {
        let mut s = Session::with(&profile, timing.clone(), true);
        // Nothing is collected after the limit, so this half character must not be joined
        // to the output that's collected for the prompt.
        s.draw_bytes(LIMIT - 1, &"❯".as_bytes()[..1], LOADING);
        s.show(20_000, found, ON_YES);
        assert_eq!(s.gate.state(), AgentState::TrustPrompt);
        s.draw(30_000, &format!("{ON_YES}{BYPASS}"), LOADING);
        assert!(s.gate.output.text().starts_with("trust dialog"));
        s.check_warning_accepted(30_000, Found::Raw, "late prompt");
    }

    // Output from before that gap is older, even if no check followed it.
    let mut s = Session::with(&profile, timing, true);
    s.read(LIMIT - 1, UPDATE.as_bytes());
    s.draw(20_000, "", ON_YES);
    s.draw(30_000, CLEAR, LOADING);
    s.wait_until(30_000 + SETTLE);
    assert_eq!(s.keys, []);
}

#[test]
fn a_prompt_right_after_ready_is_left_to_the_user() {
    let profile = Leaving::trust();
    let late = || {
        let mut s = Session::new(&profile);
        s.draw(100, "", READY);
        assert!(s.gate.ready());
        s.draw(400, ON_YES, ON_YES);
        assert!(!s.gate.ready() && s.gate.blocking());
        s.seen.clear();
        s.wait_until(3_399);
        assert!(s.gate.blocking());
        s.wait_until(3_400);
        assert!(
            !s.gate.blocking(),
            "the cap ends it, as for a prompt with no key"
        );
        s.wait_until(60_000);
        assert_eq!(
            (s.gate.state(), &s.keys),
            (AgentState::TrustPrompt, &vec![])
        );
        s
    };
    for warning in EVERYWHERE {
        let mut s = late();
        s.draw(
            60_000,
            &format!("{ON_YES}{}", warning.bytes(BYPASS)),
            warning.screen(BYPASS),
        );
        s.check_warning_accepted(60_000, warning, &format!("{warning:?}"));
    }
    let mut s = late();
    s.draw(60_000, CLEAR, LOADING);
    s.check_ready_at_new_limit(60_000, "blank");
}

/// Without the settle time, a key would be sent at the very first check.
#[test]
fn no_key_is_sent_at_the_first_check_without_a_settle_time() {
    for panics in [false, true] {
        for found in EVERYWHERE {
            let profile = if panics {
                Leaving::panicking(DialogKind::Trust)
            } else {
                Leaving::trust()
            };
            for prompt in [ON_NO, ON_YES] {
                let mut s = Session::with(&profile, panel_timing(), true);
                s.show(100, found, prompt);
                s.wait_until(LIMIT);
                assert_eq!(s.keys, [], "{found:?}, panics: {panics}");
                // Right after ready.
                let mut s = Session::with(&profile, panel_timing(), true);
                s.draw(100, "", READY);
                s.draw(400, prompt, prompt);
                assert!(!s.gate.ready(), "panics: {panics}");
                s.wait_until(LIMIT);
                assert_eq!(s.keys, [], "right after ready, panics: {panics}");
            }
        }
    }
}

#[test]
fn a_panic_when_asked_sends_no_key() {
    for found in EVERYWHERE {
        for prompt in [ON_NO, ON_YES, UNREADABLE] {
            let profile = Leaving::panicking(DialogKind::Trust);
            let mut s = Session::new(&profile);
            s.show(100, found, prompt);
            assert_eq!(panics(&s.effects), 1, "{found:?}");
            // It's reported once and never called again. The timers decide, as after any
            // other profile panic.
            for (at, screen) in [(1_000, ON_YES), (2_000, BYPASS_YES), (3_000, UPDATE)] {
                s.draw(at, screen, screen);
            }
            s.wait_until(LIMIT - 1);
            assert!(!s.gate.ready() && !s.gate.blocking(), "{found:?}");
            s.wait_until(LIMIT);
            assert!(s.gate.ready(), "{found:?}");
            s.draw(60_000, ON_YES, ON_YES);
            assert_eq!(
                (s.keys, panics(&s.effects), profile.asked()),
                (vec![], 1, 1)
            );
        }
    }

    // Right after ready: the prompt was recognised, so it isn't ready until the new limit.
    let profile = Leaving::panicking(DialogKind::Trust);
    let mut s = Session::new(&profile);
    s.draw(100, "", READY);
    s.draw(400, ON_YES, ON_YES);
    assert!(!s.gate.ready());
    assert_eq!((panics(&s.effects), profile.asked()), (1, 1));
    s.check_ready_at_new_limit(400, "after ready");
}

/// The profile panics about the next prompt, so nothing can tell when a prompt is gone.
#[test]
fn a_panic_while_a_prompt_is_pending_restarts_the_limit() {
    for trust in EVERYWHERE {
        for warning in EVERYWHERE {
            let case = format!("{trust:?}, {warning:?}");
            let profile = Leaving::panicking(DialogKind::BypassWarning);
            let mut s = Session::new(&profile);
            s.show(100, trust, ON_YES);
            s.show(60_000, warning, BYPASS_YES);
            assert_eq!(panics(&s.effects), 1, "{case}");
            s.check_ready_at_new_limit(60_000, &case);
        }
    }
}

/// With steering off, the profile isn't asked, and every prompt behaves as it does today.
#[test]
fn steering_off_never_asks_the_profile() {
    let profile = Leaving::panicking(DialogKind::Trust);
    for found in EVERYWHERE {
        let mut s = Session::with(&profile, Timing::default(), false);
        s.show(100, found, ON_YES);
        s.wait_until(60_000);
        let want = match found {
            Found::Raw => AgentState::Ready,
            Found::Screen | Found::Both => AgentState::TrustPrompt,
        };
        assert_eq!(s.gate.state(), want, "{found:?}");
        assert_eq!((s.keys, profile.asked()), (vec![], 0));
    }
}
