//! Agent profiles for the fake agent (`tests/support/fake_agent.rs`): [`fake_profile`]
//! launches it with a scene and flags, [`unlaunchable_profile`] launches `false` (exits at
//! once — "the agent will not relaunch"). Screens are read from the fake's own text:
//! dialog `fake trust dialog` (pointer `❯` on `1. No, exit` / `2. Yes, trust this folder`),
//! ready footer `fake-agent ready · esc to interrupt` (in full: the echoed launch line
//! `…/agent-link-fake-agent ready` holds `fake-agent ready`); pending input is the trait's
//! default (composer `> `).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use agent_link::Terminal;
use agent_link::agent::detect::{dialog_at_bottom, from_last, has_all, steer_two};
use agent_link::agent::{
    AgentProfile, Dialog, DialogKind, LaunchPlan, Permissions, ShellKind, SignalHints, TrustPolicy,
    Unlock,
};
use agent_link::screen::normalize;
use regex::Regex;

use super::{WAIT, fake_agent_path, screen_contains};

// The binary's own list, so the two cannot drift.
#[path = "../support/fake_agent/scenes.rs"]
mod scenes;

/// The fake agent's scenes (its binary exits 2 on any other).
pub use scenes::{RESET_REFUSAL, SCENES as FAKE_SCENES};

/// The fake's dialog header (normalised).
pub const DIALOG_HEADER: &str = "fake trust dialog";
/// The fake's ready footer (normalised). Matched in full: the shell's echo of the launch
/// line for the `ready` scene contains `fake-agent ready`.
pub const READY_MARKER: &str = "fake-agent ready · esc to interrupt";
pub const QUESTION_FOOTER: &str = "press 1 to answer";
/// The header of the `trust-warning` scene's second dialog (normalised).
pub const WARNING_HEADER: &str = "fake bypass warning";
const YES: &str = "yes, trust this folder";
const ACCEPT: &str = "yes, i accept";
const NO: &str = "no, exit";

fn pointer() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[❯›>] ?(?:[0-9]+\. ?)?(yes, trust this folder|yes, i accept|no, exit)")
            .expect("pattern compiles")
    })
}

/// A test profile: launches `program args…`, reads the fake agent's screens.
#[derive(Clone, Debug)]
pub struct FakeProfile {
    id: &'static str,
    program: String,
    args: Vec<String>,
    /// The trust dialog is left to the user, although it still suggests a key.
    leaves_trust: bool,
    #[cfg(feature = "questions")]
    question_reads: Option<crossbeam_channel::Sender<()>>,
    /// The question read off the screen offers a typed answer (as Claude's single-choice
    /// questions do).
    #[cfg(feature = "questions")]
    question_free_text: bool,
}

impl FakeProfile {
    /// The fake agent with `scene` and `flags` (e.g. `["--dialog-after-ms", "300"]`).
    /// Panics on an unknown scene.
    pub fn new(scene: &str, flags: &[&str]) -> Self {
        assert!(FAKE_SCENES.contains(&scene), "unknown fake scene {scene:?}");
        let program = fake_agent_path().to_str().expect("UTF-8 path").to_string();
        let args = std::iter::once(scene)
            .chain(flags.iter().copied())
            .map(String::from)
            .collect();
        Self {
            id: "fake",
            program,
            args,
            leaves_trust: false,
            #[cfg(feature = "questions")]
            question_reads: None,
            #[cfg(feature = "questions")]
            question_free_text: false,
        }
    }

    #[cfg(feature = "questions")]
    pub fn with_question_reads(mut self, signal: crossbeam_channel::Sender<()>) -> Self {
        self.question_reads = Some(signal);
        self
    }

    /// The question read off the screen offers a typed answer.
    #[cfg(feature = "questions")]
    pub fn with_question_free_text(mut self) -> Self {
        self.question_free_text = true;
        self
    }

    fn has_arg(&self, arg: &str) -> bool {
        self.args.iter().any(|a| a == arg)
    }
}

/// [`FakeProfile::new`] as a shared profile.
pub fn fake_profile(scene: &str, flags: &[&str]) -> Arc<dyn AgentProfile> {
    Arc::new(FakeProfile::new(scene, flags))
}

/// Draw the question on demand in the `question-dialog` scene.
pub fn open_question(term: &Terminal) {
    term.write(b"\x1b[A").unwrap();
    screen_contains(term, QUESTION_FOOTER, WAIT);
}

/// Wait for the peer to consume the answer and all input queued before it.
pub fn answer_question(term: &Terminal) {
    term.write(b"1").unwrap();
    screen_contains(term, "question answered", WAIT);
}

/// A profile like [`fake_profile`] whose launch line is `false`: the "agent" exits at once
/// and the shell stays in front.
pub fn unlaunchable_profile() -> Arc<dyn AgentProfile> {
    Arc::new(FakeProfile {
        id: "fake-unlaunchable",
        program: "false".into(),
        args: Vec::new(),
        leaves_trust: false,
        #[cfg(feature = "questions")]
        question_reads: None,
        #[cfg(feature = "questions")]
        question_free_text: false,
    })
}

/// The line that starts `profile` (default permissions and trust) in the POSIX test shell,
/// with its `\n`.
pub fn launch_line(profile: &dyn AgentProfile, cwd: &Path) -> String {
    let plan = profile.launch(
        &Permissions::default(),
        &TrustPolicy::default(),
        cwd,
        ShellKind::Posix,
    );
    let line = plan.command_line(ShellKind::Posix).expect("a typable line");
    format!("{line}{}", ShellKind::Posix.line_terminator())
}

impl AgentProfile for FakeProfile {
    fn id(&self) -> &str {
        self.id
    }

    fn dialog(&self, text: &str) -> Option<Dialog> {
        let text = normalize(text);
        let trust = has_all(&text, &[DIALOG_HEADER, YES]);
        let warning = has_all(&text, &[WARNING_HEADER, ACCEPT]);
        // The latest one counts.
        if warning && (!trust || text.rfind(WARNING_HEADER) > text.rfind(DIALOG_HEADER)) {
            let dialog = from_last(&text, WARNING_HEADER);
            return Some(Dialog {
                kind: DialogKind::BypassWarning,
                key: steer_two(dialog, pointer(), ACCEPT, NO),
            });
        }
        if !trust {
            return None;
        }
        let dialog = from_last(&text, DIALOG_HEADER);
        Some(Dialog {
            kind: DialogKind::Trust,
            key: steer_two(dialog, pointer(), YES, NO),
        })
    }

    fn input_ready(&self, screen: &str) -> bool {
        normalize(screen).contains(READY_MARKER) && self.dialog(screen).is_none()
    }

    fn leaves_dialog_to_user(&self, kind: DialogKind) -> bool {
        self.leaves_trust && kind == DialogKind::Trust
    }

    fn leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>> {
        Some(Arc::new(Self {
            leaves_trust: true,
            ..self.clone()
        }))
    }

    fn question_dialog(&self, screen: &str) -> bool {
        #[cfg(feature = "questions")]
        if let Some(tx) = &self.question_reads {
            let _ = tx.try_send(());
        }
        dialog_at_bottom(
            screen,
            24,
            "fake question dialog",
            &["1. continue"],
            QUESTION_FOOTER,
        )
    }

    #[cfg(feature = "questions")]
    fn question_on_screen(
        &self,
        screen: &str,
    ) -> Option<agent_link::agent::questions::PendingQuestion> {
        use agent_link::agent::questions::{PendingQuestion, QuestionItem};
        screen.contains("1. Continue").then(|| {
            PendingQuestion::new(
                "",
                vec![
                    QuestionItem::new("Fake", "Continue the fixture?", vec!["Continue".into()])
                        .with_free_text(self.question_free_text),
                ],
            )
        })
    }
    #[cfg(feature = "questions")]
    fn answer_keys(
        &self,
        _: &str,
        _: &agent_link::agent::questions::PendingQuestion,
        answers: &[agent_link::agent::questions::Answer],
    ) -> Result<Vec<agent_link::agent::questions::KeyStep>, agent_link::agent::questions::AnswerError>
    {
        use agent_link::agent::questions::{Answer, AnswerError, KeyStep};
        match answers {
            [Answer::Choice(0)] => Ok(vec![KeyStep::new(b"1", std::time::Duration::ZERO)]),
            _ => Err(AnswerError::Unsupported),
        }
    }

    fn launchers(&self) -> &'static [&'static str] {
        &["agent-link-fake-agent"]
    }

    fn launch(
        &self,
        perms: &Permissions,
        _trust: &TrustPolicy,
        _cwd: &Path,
        _shell: ShellKind,
    ) -> LaunchPlan {
        let mut plan = LaunchPlan::new(self.program.clone());
        plan.args = self.args.clone();
        plan.with_permissions(perms, &[], &[])
    }

    fn reset_command(&self) -> Option<&'static str> {
        Some("/new")
    }

    fn reset_rejected(&self, fresh_screen: &str) -> bool {
        fresh_screen.lines().any(|row| row == RESET_REFUSAL)
    }

    fn signals(&self) -> SignalHints {
        let unlock = |on: bool| if on { Unlock::Always } else { Unlock::Never };
        SignalHints {
            title_spinner: self.has_arg("--title"),
            osc_progress: unlock(self.args.first().is_some_and(|s| s == "progress")),
            sync_frames: unlock(self.has_arg("--sync")),
        }
    }
}
