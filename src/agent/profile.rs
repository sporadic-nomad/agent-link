//! [`AgentProfile`]: what a host needs to know about one agent CLI — its startup dialogs
//! and the key that answers them, its ready composer, whether text just sent still sits in
//! that composer; and how to start it ([`LaunchPlan`]), reset it, find it on `PATH`, ask
//! whether it is signed in ([`LoginCheck`]) and run it over stdio ([`RpcLaunch`]). It also
//! holds facts for a host's settings ([`SignInCommand`], [`SeparationEvidence`], variables)
//! and checks of what an operator adds to a launch.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use super::launch::{
    check_overrides, env_keys, merge_launch_env, refuse_end_of_options, split_operands,
};
use super::{LaunchPlan, ModelChoice, Permissions, ShellKind, TrustPolicy, detect};
use crate::env::EnvPolicy;
use crate::identity::KnownTerminal;
use crate::{Error, Result};

/// A key the startup gate sends to a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrustKey {
    /// Confirms the selected option (`\r`).
    Enter,
    /// Moves the selection up (`ESC [ A`).
    Up,
    /// Moves the selection down (`ESC [ B`).
    Down,
}

impl TrustKey {
    /// The bytes to write to the PTY.
    pub fn bytes(self) -> &'static [u8] {
        match self {
            TrustKey::Enter => b"\r",
            TrustKey::Up => b"\x1b[A",
            TrustKey::Down => b"\x1b[B",
        }
    }
}

/// Which startup dialog is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DialogKind {
    /// "Do you trust this folder?" — the CLI loads project files only once trusted.
    Trust,
    /// codex's "Enable full access?" confirmation.
    FullAccess,
    /// claude's bypass-permissions warning (`--permission-mode bypassPermissions`).
    BypassWarning,
    /// codex's startup "Update available!" prompt. Its default option runs an installer,
    /// so the answer steered to is "Skip".
    UpdatePrompt,
}

/// A recognised startup dialog and the next key toward the answer the profile gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Dialog {
    /// Which dialog.
    pub kind: DialogKind,
    /// The next key: Enter once the wanted option is selected, an arrow toward it
    /// otherwise. `None` when the selection cannot be read or the profile does not answer
    /// this dialog: leave it to the user — never press Enter blind, the default may be
    /// "exit" or "update now".
    pub key: Option<TrustKey>,
}

/// What a screen shows, for the startup gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScreenState {
    /// A startup dialog: the agent is not safe for programmatic input.
    Dialog(Dialog),
    /// The agent's composer is up and ready for input.
    InputReady,
    /// Neither (still starting, or a screen the profile does not know).
    Unknown,
}

/// When an agent emits a terminal signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Unlock {
    /// Never seen.
    Never,
    /// Always, whatever the terminal identity.
    Always,
    /// Only when the terminal identity claims this terminal
    /// ([`TerminalIdentity::Impersonate`](crate::TerminalIdentity::Impersonate)).
    WithIdentity(KnownTerminal),
    /// Only with this setting of the agent's own turned on.
    WithAgentSetting(&'static str),
    /// Only once the agent's terminal-mode query (DECRQM) for it is answered as supported:
    /// by the crate ([`ScreenConfig::answer_queries`](crate::ScreenConfig::answer_queries))
    /// or by a host renderer that knows the mode — one that does not (xterm.js 5.5 has no
    /// DEC 2026) turns it off.
    WhenQueryAnswered,
    /// Not measured.
    #[default]
    Unknown,
}

/// Which activity signals an agent emits, for a host choosing how to tell "working" from
/// "idle". [`Default`]: nothing known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct SignalHints {
    /// The window title animates a Braille spinner (`⠋⠙⠹…`) while the agent works.
    pub title_spinner: bool,
    /// OSC 9;4 progress reports ([`Event::Progress`](crate::Event::Progress)).
    pub osc_progress: Unlock,
    /// Synchronized-output frames (DEC mode 2026, [`Event::Frame`](crate::Event::Frame)).
    pub sync_frames: Unlock,
}

/// How to ask an agent CLI whether it is signed in: run `<launcher> <args>`.
///
/// Every row is verified in **both** states and against an unsupported subcommand, because
/// the failure that must never happen is "signed out" reported for a working account:
///
/// | | signed out | signed in | unsupported subcommand |
/// | --- | --- | --- | --- |
/// | `codex login status` | 1, stderr `Not logged in` | 0 | **2** |
/// | `claude auth status` | 1, stdout `"loggedIn": false` | 0 | **1**, stderr, no stdout |
///
/// So a non-zero exit means "signed out" only when the output also holds
/// [`signed_out_marker`](Self::signed_out_marker): claude's unsupported-subcommand exit is
/// `1` too, and only the marker tells it apart (signed out prints JSON on stdout, an unknown
/// subcommand an error on stderr). Anything else is "unknown" — which a host treats as
/// "assume fine", never as signed out. An agent without a verified command has no check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LoginCheck {
    /// The argv after the launcher.
    pub args: &'static [&'static str],
    /// Text the output must contain for a non-zero exit to mean "signed out". Match it
    /// case-insensitively with all whitespace removed on both sides, so pretty-printed and
    /// compact output both match.
    pub signed_out_marker: &'static str,
}

/// How an account is signed in. A fixed list, so it never holds account details.
///
/// **Only types that a recorded check confirmed are listed.** Everything else is
/// [`Unknown`](Self::Unknown), which says nothing about whether the account is signed in.
///
/// With the `serde` feature, the names are `claude_ai`, `chatgpt` and `unknown`. Any other
/// name is read as `unknown`, so a type from a newer version doesn't cause an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum SignInMethod {
    /// Claude with a claude.ai account (2.1.332).
    #[cfg_attr(feature = "serde", serde(rename = "claude_ai"))]
    ClaudeAi,
    /// Codex with a ChatGPT account (0.172.0).
    #[cfg_attr(feature = "serde", serde(rename = "chatgpt"))]
    ChatGpt,
    /// Anything else, including an account that is signed out or wasn't checked.
    #[default]
    #[cfg_attr(feature = "serde", serde(rename = "unknown", other))]
    Unknown,
}

/// Exact [`LoginCheck`] output that shows how an account is signed in. It's data, so that
/// **profile code never gets login output**: only the probe compares them. See
/// [`AgentProfile::sign_in_markers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SignInMarker {
    /// A whole line of error output, with its line ending. Other lines are ignored.
    StderrLine(&'static str),
    /// The JSON object that standard output ends with has each of these fields once, at
    /// its top level. The values are JSON text, such as `true` or `"\"text\""`, and must
    /// match exactly. **The whole object must be valid JSON**, or nothing matches. If any
    /// name at its top level has an escape, such as `\u004d`, nothing matches, because it
    /// could be one of these fields written in another way. Lines before the object are
    /// ignored, because startup files can print.
    StdoutJson(&'static [(&'static str, &'static str)]),
}

/// How an operator signs in to an agent CLI: run `<launcher> <args>` in a terminal.
///
/// The command can open a browser and wait for the operator. Never run it unattended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SignInCommand {
    /// The complete argv after the launcher.
    Fixed(&'static [&'static str]),
    /// The argv after the launcher, followed by the provider to sign in to.
    WithProvider(&'static [&'static str]),
}

impl SignInCommand {
    /// Build the direct PTY arguments for the resolved executable, including the native
    /// batch-launcher argument checks on Windows.
    pub fn direct_args(&self, program: &str, provider: Option<&str>) -> Result<Vec<String>> {
        let args = self.args(provider)?;
        if cfg!(windows) {
            let program_word = program.to_owned();
            super::launch::check_windows_words(
                program,
                std::iter::once(&program_word).chain(&args),
            )?;
        }
        Ok(args)
    }

    /// Whether [`args`](Self::args) needs a provider.
    pub fn needs_provider(&self) -> bool {
        matches!(self, Self::WithProvider(_))
    }

    /// The argv after the launcher, unquoted.
    ///
    /// `provider` must be set exactly when [`needs_provider`](Self::needs_provider) is
    /// true. It becomes one argument, so it must be a single line, must not be blank and
    /// must not start with `-`. Anything else is [`Error::InvalidInput`], which never
    /// repeats the provider.
    pub fn args(&self, provider: Option<&str>) -> Result<Vec<String>> {
        let refuse = |reason: &str| Err(Error::InvalidInput(reason.into()));
        let (fixed, provider) = match (*self, provider) {
            (Self::Fixed(fixed), None) => (fixed, None),
            (Self::Fixed(_), Some(_)) => return refuse("this sign-in command takes no provider"),
            (Self::WithProvider(_), None) => {
                return refuse("this sign-in command needs a provider");
            }
            (Self::WithProvider(fixed), Some(provider)) => (fixed, Some(provider)),
        };
        if let Some(provider) = provider {
            // U+2028 and U+2029 end a line but are not control characters.
            let one_line = !provider
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'));
            if provider.trim().is_empty() || provider.starts_with('-') || !one_line {
                return refuse(
                    "the sign-in provider must be one nonblank line that does not start with '-'",
                );
            }
        }
        Ok(fixed
            .iter()
            .copied()
            .chain(provider)
            .map(String::from)
            .collect())
    }
}

/// What a real test showed about whether two config folders keep separate logins.
///
/// The folders are set with [`AgentProfile::config_dir_env`]. **No evidence means unproven,
/// not separate.** Versions are the CLI's own text. This crate doesn't compare
/// them; the host decides what a record allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SeparationEvidence {
    /// Logins stayed separate in a real test. Build with [`passed`](Self::passed).
    #[non_exhaustive]
    Passed {
        /// The tested CLI version.
        cli_version: &'static str,
        /// The operating system, as in [`std::env::consts::OS`].
        os: &'static str,
        /// The architecture, as in [`std::env::consts::ARCH`].
        arch: &'static str,
        /// The test date, as `YYYY-MM-DD`.
        date: &'static str,
    },
    /// These versions are known to share a login. Build with
    /// [`known_problem`](Self::known_problem).
    #[non_exhaustive]
    KnownProblem {
        /// The first affected version.
        first_version: &'static str,
        /// The last affected version, included. `None` while the range has no known end.
        last_version: Option<&'static str>,
    },
}

impl SeparationEvidence {
    /// A passing test of `cli_version` on one operating system and architecture.
    pub const fn passed(
        cli_version: &'static str,
        os: &'static str,
        arch: &'static str,
        date: &'static str,
    ) -> Self {
        Self::Passed {
            cli_version,
            os,
            arch,
            date,
        }
    }

    /// A problem from `first_version` up to and including `last_version`, or with no known
    /// end. Use the same version twice if only that one was tested.
    pub const fn known_problem(
        first_version: &'static str,
        last_version: Option<&'static str>,
    ) -> Self {
        Self::KnownProblem {
            first_version,
            last_version,
        }
    }
}

/// Options for [`RpcLaunch::for_profile`] and [`AgentProfile::rpc_launch_with_options`].
///
/// Defaults to a fresh, non-probe launch with [`Permissions::Unattended`] (YOLO or
/// the profile's equivalent), matching [`AgentSpec::new`](super::AgentSpec::new).
/// Launch policy does not implement protocol approval handling: the host must service
/// any approval requests produced by its chosen CLI configuration. Profiles that cannot
/// honor these options return [`Error::Unsupported`] before a child is spawned.
///
/// The struct is `#[non_exhaustive]` so options can be added without breaking hosts:
/// build it from [`default`](Default::default) with the `with_*` methods, or assign
/// the public fields of a default value.
///
/// ```
/// use agent_link::agent::{Permissions, RpcLaunchOptions};
///
/// let options = RpcLaunchOptions::default()
///     .with_resume(true)
///     .with_permissions(Permissions::AgentDefault);
/// assert!(options.resume && !options.probe);
/// ```
///
/// `Debug` shows how many extra arguments there are and whether a model is set, but not
/// their values. **A finished [`RpcLaunch`] shows all of its arguments, so don't log one
/// whose extra arguments may be private.**
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RpcLaunchOptions {
    /// Continue the previous conversation where supported. Codex and OpenCode resume
    /// through their protocols instead of a launch flag; the host sends those requests.
    pub resume: bool,
    /// Short-lived child (e.g. a model-catalog query); avoid creating a session where
    /// the CLI supports it. Pi's `resume` flag takes precedence over `probe`.
    pub probe: bool,
    /// Approval posture. Defaults to [`Permissions::Unattended`]. Explicitly select
    /// [`Permissions::AgentDefault`] or [`Permissions::Custom`] to configure restrictions.
    pub permissions: Permissions,
    /// The program to run instead of the profile's launcher: one executable name or an
    /// absolute path, without arguments.
    pub launcher_override: Option<String>,
    /// The model and optional effort. `None` adds nothing, so the CLI chooses. An effort
    /// always needs a model.
    pub model: Option<ModelChoice>,
    /// The operator's own arguments, unquoted and already split. They go after the
    /// profile's arguments and the model, and before any tool options. They must pass
    /// [`AgentProfile::check_user_args`]. `--` is refused, because adapters and tools can
    /// still add options after it, such as Claude's resume ID. If
    /// [`Permissions::Custom`] has arguments, the first one here must be an option, because
    /// a bare word or negative number could become another value of the last custom option.
    pub extra_args: Vec<String>,
}

impl RpcLaunchOptions {
    /// Sets [`resume`](Self::resume).
    #[must_use]
    pub fn with_resume(mut self, resume: bool) -> Self {
        self.resume = resume;
        self
    }

    /// Sets [`probe`](Self::probe).
    #[must_use]
    pub fn with_probe(mut self, probe: bool) -> Self {
        self.probe = probe;
        self
    }

    /// Sets [`permissions`](Self::permissions).
    #[must_use]
    pub fn with_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = permissions;
        self
    }

    /// Sets [`launcher_override`](Self::launcher_override).
    #[must_use]
    pub fn with_launcher_override(mut self, program: impl Into<String>) -> Self {
        self.launcher_override = Some(program.into());
        self
    }

    /// Sets [`model`](Self::model).
    #[must_use]
    pub fn with_model(mut self, model: ModelChoice) -> Self {
        self.model = Some(model);
        self
    }

    /// Sets [`extra_args`](Self::extra_args), replacing any already set.
    #[must_use]
    pub fn with_extra_args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.extra_args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Refuses what `profile` doesn't support, then anything invalid.
    fn check(&self, profile: &dyn AgentProfile) -> Result<()> {
        let supported = profile.rpc_overrides();
        for (requested, supported, name) in [
            (
                self.launcher_override.is_some(),
                supported.launcher,
                "a program override",
            ),
            (self.model.is_some(), supported.model, "a model choice"),
            (
                !self.extra_args.is_empty(),
                supported.extra_args,
                "extra arguments",
            ),
        ] {
            if requested && !supported {
                return Err(Error::Unsupported(format!(
                    "{name} for RPC launches of profile {}",
                    profile.id()
                )));
            }
        }
        check_overrides(
            profile,
            &self.permissions,
            self.launcher_override.as_deref(),
            self.model.as_ref(),
            &self.extra_args,
        )?;
        refuse_end_of_options(&self.extra_args)
    }

    /// Whether these options add a model or extra arguments. If not, built-ins keep their
    /// original argument order, with any session option after their own `--`.
    pub(crate) fn adds_arguments(&self) -> bool {
        self.model.is_some() || !self.extra_args.is_empty()
    }
}

impl fmt::Debug for RpcLaunchOptions {
    // Extra arguments can hold tokens.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RpcLaunchOptions")
            .field("resume", &self.resume)
            .field("probe", &self.probe)
            .field("permissions", &self.permissions)
            .field("launcher_override", &self.launcher_override)
            .field("has_model_choice", &self.model.is_some())
            .field("extra_arg_count", &self.extra_args.len())
            .finish()
    }
}

/// Which [`RpcLaunchOptions`] overrides a profile's RPC launches apply. Defaults to none.
/// Build it from [`default`](Default::default) with the `with_*` methods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RpcOverrides {
    /// Applies [`RpcLaunchOptions::launcher_override`].
    pub launcher: bool,
    /// Applies [`RpcLaunchOptions::model`]. A particular effort can still be unsupported.
    pub model: bool,
    /// Applies [`RpcLaunchOptions::extra_args`].
    pub extra_args: bool,
}

impl RpcOverrides {
    /// Sets [`launcher`](Self::launcher).
    #[must_use]
    pub const fn with_launcher(mut self, supported: bool) -> Self {
        self.launcher = supported;
        self
    }

    /// Sets [`model`](Self::model).
    #[must_use]
    pub const fn with_model(mut self, supported: bool) -> Self {
        self.model = supported;
        self
    }

    /// Sets [`extra_args`](Self::extra_args).
    #[must_use]
    pub const fn with_extra_args(mut self, supported: bool) -> Self {
        self.extra_args = supported;
        self
    }
}

/// How to run an agent as a headless child speaking JSON lines over stdio.
///
/// Built-in profiles apply [`RpcLaunchOptions::permissions`]; [`new`](Self::new) is
/// a raw command constructor and adds no permission settings itself. Arguments and
/// environment entries are inspectable before spawning. They describe launch inputs,
/// not a guarantee that native policy, managed rules or resumed sessions allow tools.
#[derive(Clone, PartialEq, Eq)]
pub struct RpcLaunch {
    /// The launcher name, e.g. `claude` (looked up on the child's `PATH`).
    pub launcher: String,
    /// Arguments after the launcher, unquoted.
    pub args: Vec<String>,
    /// Variables always set for the agent, overriding host values for the same key.
    /// A key the host environment policy removes stays removed.
    pub env: Vec<(String, String)>,
    /// Variables set only when the host's env policy does not set the key.
    pub env_defaults: Vec<(String, String)>,
    /// Optional tool configuration and its shared temporary-file lifetime. Constructors
    /// default to `None`. Keep this attached when forwarding a prepared launch.
    #[cfg(feature = "tools")]
    pub tools: Option<crate::tools::ToolAttachment>,
}

impl RpcLaunch {
    /// `launcher` with `args` and no environment or permission overrides.
    pub fn new(launcher: &str, args: &[&str]) -> Self {
        Self {
            launcher: launcher.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            env_defaults: Vec::new(),
            #[cfg(feature = "tools")]
            tools: None,
        }
    }

    /// Append the permission settings after the transport arguments. Unattended uses
    /// the supplied profile args/env defaults; native policy adds nothing; custom
    /// settings replace the unattended ones. This does not install an approval handler.
    pub fn with_permissions(
        mut self,
        perms: &Permissions,
        unattended_args: &[&str],
        unattended_env_defaults: &[(&str, &str)],
    ) -> Self {
        match perms {
            Permissions::Unattended => {
                self.args
                    .extend(unattended_args.iter().map(|a| a.to_string()));
                self.env_defaults.extend(
                    unattended_env_defaults
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string())),
                );
            }
            Permissions::AgentDefault => {}
            Permissions::Custom { args, env } => {
                self.args.extend(args.iter().cloned());
                self.env.extend(env.iter().cloned());
            }
        }
        self
    }

    /// Builds `profile`'s RPC launch after checking `options`. **Use this instead of calling
    /// [`AgentProfile::rpc_launch_with_options`] when a program, model or extra arguments
    /// may be set.** It starts nothing. It only checks the options: a host profile still
    /// has to apply the ones it reports, in the order given by
    /// [`RpcLaunchOptions::extra_args`].
    ///
    /// # Errors
    ///
    /// - [`Error::Unsupported`], without calling the profile's launch method, for an
    ///   override that [`AgentProfile::rpc_overrides`] doesn't report. The profile can also
    ///   return it, for example for an effort it doesn't have.
    /// - [`Error::InvalidInput`], also without calling that method, for an invalid program,
    ///   model or effort, a `--` in the extra arguments, a first one that isn't an option
    ///   after custom permission arguments, or ones that [`AgentProfile::check_user_args`] refuses.
    ///   Built-ins also return it for a model
    ///   that the permission arguments already set.
    /// - Any other error from the profile.
    pub fn for_profile(
        profile: &dyn AgentProfile,
        options: &RpcLaunchOptions,
    ) -> Result<RpcLaunch> {
        options.check(profile)?;
        profile.rpc_launch_with_options(options)
    }

    /// Checks and applies `options` to a built-in's launch. It adds `session_option`, the
    /// model and the extra arguments, in that order. With a model or extra arguments, they
    /// all go before any `--`. Otherwise, the arguments are the same as before overrides
    /// existed. `model_args` maps the model for this transport, given the options so far.
    pub(crate) fn with_options(
        mut self,
        profile: &dyn AgentProfile,
        options: &RpcLaunchOptions,
        session_option: Option<&str>,
        model_args: impl FnOnce(&ModelChoice, &[String]) -> Result<Vec<String>>,
    ) -> Result<Self> {
        // Checked here too, for hosts that call a built-in directly.
        options.check(profile)?;
        let operands = if options.adds_arguments() {
            split_operands(profile, &mut self.args)
        } else {
            Vec::new()
        };
        self.args.extend(session_option.map(String::from));
        if let Some(choice) = &options.model {
            let words = model_args(choice, &self.args)?;
            self.args.extend(words);
        }
        self.args.extend(options.extra_args.iter().cloned());
        self.args.extend(operands);
        if let Some(program) = &options.launcher_override {
            self.launcher.clone_from(program);
        }
        Ok(self)
    }

    /// Add env defaults unless the host already sets the key, then explicit
    /// [`env`](Self::env) overrides. Host removals take precedence over both.
    /// Unix login-shell startup files can subsequently change the child's environment.
    pub fn merge_env_into(&self, policy: &mut EnvPolicy) {
        merge_launch_env(policy, &self.env_defaults, &self.env);
        #[cfg(feature = "tools")]
        if let Some(tools) = &self.tools {
            tools.apply_path(policy);
        }
    }
}

impl fmt::Debug for RpcLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RpcLaunch")
            .field("launcher", &self.launcher)
            .field("args", &self.args)
            .field("env_keys", &env_keys(&self.env))
            .field("env_default_keys", &env_keys(&self.env_defaults))
            .finish()
    }
}

/// The native protocol that a profile's stdio launch speaks, from
/// [`AgentProfile::rpc_protocol`].
///
/// It names which native adapter can drive the launch: [`CodexAppServer`](Self::CodexAppServer)
/// for `codex::CodexAppServer`, [`Acp`](Self::Acp) for `acp::AcpClient`,
/// [`ClaudeStreamJson`](Self::ClaudeStreamJson) for `claude::ClaudeSession` and
/// [`PiRpc`](Self::PiRpc) for `pi::PiSession` (features `codex`, `acp`, `claude` and `pi`;
/// the `session` feature's `session::Session` drives all four). It is a declaration, not
/// evidence that an installed CLI speaks it: see [`AgentProfile::compatibility`] for
/// evidence. Always available, whatever adapters are compiled. New protocols may be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RpcProtocol {
    /// Codex app-server v2 JSON-RPC over stdio (`codex app-server`).
    CodexAppServer,
    /// Agent Client Protocol stable v1 over stdio, such as `opencode acp` or `agy acp`.
    Acp,
    /// Claude Code's persistent stream-json control protocol.
    ClaudeStreamJson,
    /// Pi's RPC mode (`pi --mode rpc`): commands correlated by ID, runs that end at
    /// `agent_settled`, and extension dialogs.
    PiRpc,
}

/// One agent CLI: its screens and how to start it.
///
/// Screen checks take text, not a screen: either the visible screen's rows joined by `\n`,
/// or — for [`dialog`](Self::dialog) only — the raw output stream decoded as UTF-8 (a
/// rolling buffer, for a dialog drawn with cursor moves that the screen read missed).
/// The delivery thread calls [`question_dialog`](Self::question_dialog) on the visible
/// rows drawn since launch. Startup classification and steering use [`dialog`](Self::dialog).
///
/// A host profile implements [`id`](Self::id), [`dialog`](Self::dialog) and
/// [`input_ready`](Self::input_ready); the launch and data methods have defaults (launch
/// the first launcher, else the id, with no flags; no reset, login check or RPC launch;
/// no facts beyond its id, and checks of operator input that accept everything).
///
/// Callbacks must return promptly. Screen classification runs on the monitor or delivery
/// thread, outside the controller state mutex; the same profile may be called concurrently.
/// Teardown does not wait for a blocked callback. Its detached thread and bounded snapshots
/// remain until it returns. Screen results are discarded when output, geometry, or the
/// agent lifecycle changed during evaluation, and cancellation is rechecked before use.
/// Callbacks may be repeated on a newer observation; a stale absence of a dialog cannot
/// authorize input, and a stale composer result cannot prove delivery.
/// A stalled monitor has a bounded event queue: overflow disables automation for that
/// session (`NotConnected`) while the host's raw terminal stream remains available.
/// Metadata and launch callbacks run synchronously before a child is spawned.
pub trait AgentProfile: Send + Sync {
    /// Per-run MCP configuration supported by this profile and transport. This is a
    /// configuration mapping, not evidence that an installed CLI connected successfully.
    /// Custom profiles opt in explicitly; the default never guesses from a profile ID.
    #[cfg(feature = "tools")]
    fn mcp_backend(
        &self,
        _transport: crate::tools::ToolTransport,
    ) -> Option<crate::tools::McpBackend> {
        None
    }

    /// The agent's id (`claude`, `codex`, …).
    fn id(&self) -> &str;

    /// Whether this profile can be used with [`AgentTerminal`](super::AgentTerminal).
    /// Defaults to true. Profiles that only provide raw launch commands or structured
    /// stdio can return false to reject managed PTY use before spawning a process.
    fn supports_managed_pty(&self) -> bool {
        true
    }

    /// A recognised startup dialog in `text` (screen text or the raw rolling buffer), with
    /// the next key toward the profile's answer. When `text` holds several dialogs (a
    /// rolling buffer), the latest one counts.
    fn dialog(&self, text: &str) -> Option<Dialog>;

    /// Whether this kind of startup dialog is always left to the user. With
    /// [`TrustPolicy::steer_dialogs`] on, the startup gate still recognises the dialog, but
    /// never sends it a key, whatever key [`dialog`](Self::dialog) suggests. The agent isn't
    /// ready until the dialog is over, however long that takes. Its startup limits then
    /// start again, so a dialog that follows can still be answered. The agent can still
    /// become ready with the dialog open after a profile panic, or if the dialog can't be
    /// read on the screen any more. With steering off, the gate doesn't ask, because it
    /// answers nothing. Always give the same answer for a kind. Default: `false`, so **a
    /// profile that wraps another must pass this on**.
    fn leaves_dialog_to_user(&self, _kind: DialogKind) -> bool {
        false
    }

    /// A copy of this profile that leaves only [`DialogKind::Trust`] to the user, and
    /// otherwise works the same. A host can use it, with steering on, in a folder that it
    /// mustn't trust by itself. Don't add pre-trust flags there. Default: `None`, for a
    /// profile that has no such copy. Of the built-ins, only Claude has one, and it still
    /// accepts the bypass warning if this profile does.
    fn leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>> {
        None
    }

    /// The ready composer is on `screen`. Pass the **current screen** only, never a rolling
    /// buffer: old output in a buffer can fake readiness under a dialog. Return false
    /// while a startup dialog is visible. Delivery checks for questions separately.
    fn input_ready(&self, screen: &str) -> bool;

    /// Dialog first, then the ready composer, else [`ScreenState::Unknown`]: a dialog wins
    /// over ready-looking text on the same screen.
    fn classify(&self, screen: &str) -> ScreenState {
        if let Some(dialog) = self.dialog(screen) {
            ScreenState::Dialog(dialog)
        } else if self.input_ready(screen) {
            ScreenState::InputReady
        } else {
            ScreenState::Unknown
        }
    }

    /// Whether `sent` (text the host just pasted or typed) still sits unsubmitted in the
    /// composer on `screen` (the current screen). `Some(false)` must mean a readable
    /// composer no longer holds `sent`; `None` means the composer cannot be read and
    /// never proves submission or permits an Enter retry. Verification first observes
    /// `Some(true)` after the paste, then requires fresh output and stable `Some(false)`
    /// after Enter. Only a send that opted into
    /// [`UnreadableComposer::EnterOnce`](super::UnreadableComposer::EnterOnce) treats `None`
    /// on every screen of the paste check as grounds for one unverified Enter
    /// ([`AbortReason::UnverifiedEnter`](super::AbortReason::UnverifiedEnter)). The
    /// final screen must still return `None` after the paste goes quiet. A `Some(_)`
    /// during the original paste check keeps the verified path. See
    /// [`detect::pending_input_default`] for the default rule.
    fn pending_input(&self, screen: &str, sent: &str) -> Option<bool> {
        detect::pending_input_default(screen, sent)
    }

    /// Recognizes a visible diagnostic that the agent refused its explicit reset command.
    /// Delivery passes the visible rows drawn since the reset's Enter. On a match it also
    /// checks the pre-Enter screen to distinguish a newly drawn refusal from an old one.
    /// Match the agent's diagnostic in its UI context, accounting for wrapping, quoted
    /// replies and editable composer text. The default recognizes no refusal.
    ///
    /// A fresh match ends the reset with
    /// [`AbortReason::ResetRejected`](super::AbortReason::ResetRejected).
    /// Ordinary [`send`](super::AgentTerminal::send) calls skip this hook.
    fn reset_rejected(&self, _fresh_screen: &str) -> bool {
        false
    }

    /// Whether a question or choice on the current screen owns keyboard input. Delivery
    /// passes only the visible rows drawn since launch. Recognize the active dialog,
    /// accounting for old prompts or quoted instructions above a redrawn composer.
    ///
    /// A match stops the pending paste or Enter. After a paste, delivery rechecks the
    /// foreground owner before reporting
    /// [`AbortReason::DialogBlocking`](super::AbortReason::DialogBlocking).
    /// This hook defaults to `false`. See [`detect::dialog_at_bottom`]
    /// for matching a recorded layout. Reserve [`dialog`](Self::dialog) for startup
    /// prompts because the startup gate may independently steer prompts it recognizes.
    fn question_dialog(&self, _screen: &str) -> bool {
        false
    }

    /// Decode a complete active question on this launch's current screen. The controller
    /// first calls [`Self::question_dialog`]. An incomplete redraw must return `None`.
    #[cfg(feature = "questions")]
    fn question_on_screen(&self, _screen: &str) -> Option<super::questions::PendingQuestion> {
        None
    }

    /// Confirm that this exact pending request is visible on the current screen. Used
    /// again before each answer key. A transcript's provider ID may be invisible.
    #[cfg(feature = "questions")]
    fn question_shown(&self, screen: &str, pending: &super::questions::PendingQuestion) -> bool {
        self.question_on_screen(screen).is_some_and(|p| {
            p.questions == pending.questions && (p.id.is_empty() || p.id == pending.id)
        })
    }

    /// Encode an explicitly requested host answer for this exact screen. A multi-step
    /// answer is rechecked between writes. The default leaves the question to the user.
    #[cfg(feature = "questions")]
    fn answer_keys(
        &self,
        _screen: &str,
        _pending: &super::questions::PendingQuestion,
        _answers: &[super::questions::Answer],
    ) -> Result<Vec<super::questions::KeyStep>, super::questions::AnswerError> {
        Err(super::questions::AnswerError::Unsupported)
    }

    /// Operation-scoped declarations and provenance, independent of runtime readiness.
    /// Defaults to unknown; overriding a built-in profile does not inherit its evidence.
    fn compatibility(&self) -> super::compatibility::Compatibility {
        super::compatibility::Compatibility::default()
    }

    /// This CLI's best-effort ("ambient") transcript source, which
    /// [`AgentTerminal::attach_ambient_turns`](super::AgentTerminal::attach_ambient_turns)
    /// follows for any terminal running the profile. Called on the host's thread at each
    /// attach. Default: `None` (attach returns
    /// [`AttachError::NoAmbientSource`](super::turns::AttachError::NoAmbientSource)). The
    /// built-in Claude, Codex, Pi and Cursor profiles return their CLI's source (Cursor's
    /// reports completion only; see
    /// [`CursorProfile::ambient_turns_with_unseparated_text`](super::profiles::CursorProfile::ambient_turns_with_unseparated_text)).
    /// Ambient observations carry no writer exclusion and no attribution guarantee; see
    /// [`turns::ambient`](super::turns::ambient).
    #[cfg(feature = "turns")]
    fn ambient_turns(&self) -> Option<std::sync::Arc<dyn super::turns::ambient::AmbientSource>> {
        None
    }

    /// This CLI's best-effort ambient turn feed, for a CLI that serves its turns instead
    /// of writing a transcript to tail (OpenCode's TUI server):
    /// [`AgentTerminal::attach_ambient_turns`](super::AgentTerminal::attach_ambient_turns)
    /// polls it when [`ambient_turns`](Self::ambient_turns) is `None`. Called on the host's
    /// thread at each attach. Default: `None`. A feed that reads the agent's own server
    /// usually needs [`ambient_feed_launch`](Self::ambient_feed_launch) too.
    #[cfg(feature = "turns")]
    fn ambient_feed(&self) -> Option<std::sync::Arc<dyn super::turns::ambient::AmbientFeed>> {
        None
    }

    /// What a launch must carry for the agent to serve its ambient feed, added to `plan`
    /// by [`AgentTerminal::spawn_with_ambient_feed`](super::AgentTerminal::spawn_with_ambient_feed)
    /// (and never by an ordinary spawn): `plan` is the profile's [`launch`](Self::launch)
    /// for a shell spawn, or the host's direct argv with the launch's environment. Called
    /// once per spawn, on the host's thread, before any process starts. Returns where the
    /// agent will serve and the credentials the launch gave it; `Ok(None)` when the profile
    /// serves no feed. Variables added to [`LaunchPlan::env`] reach the agent's
    /// environment (and, for a shell spawn, the shell's). Default: `Ok(None)`.
    #[cfg(feature = "turns")]
    fn ambient_feed_launch(
        &self,
        plan: &mut LaunchPlan,
    ) -> crate::Result<Option<super::turns::ambient::AmbientEndpoint>> {
        let _ = plan;
        Ok(None)
    }

    /// Launcher names to look for on `PATH`, in priority order (an install probe tries
    /// each). Default: none.
    fn launchers(&self) -> &'static [&'static str] {
        &[]
    }

    /// The command that starts the agent in a shell running in `cwd`, for this approval
    /// posture and trust policy, quoted later for `shell` (some flags are left out for a
    /// shell kind they do not survive). Default: the first [`launchers`](Self::launchers)
    /// entry, else [`id`](Self::id), with only [`Permissions::Custom`]'s args and env.
    fn launch(
        &self,
        perms: &Permissions,
        trust: &TrustPolicy,
        cwd: &Path,
        shell: ShellKind,
    ) -> LaunchPlan {
        let _ = (trust, cwd, shell);
        let program = self.launchers().first().copied().unwrap_or(self.id());
        LaunchPlan::new(program).with_permissions(perms, &[], &[])
    }

    /// Maps the whole choice to additional, unquoted argv words for a terminal launch.
    /// Spawn validates the identifiers and calls this hook once after [`launch`](Self::launch),
    /// before tool attachment or child creation. The same line is used on every relaunch.
    /// [`DirectLaunchBuilder`](super::DirectLaunchBuilder) does the same, but passes only
    /// the arguments before [`options_end`](Self::options_end). RPC launches don't call this hook, though
    /// built-ins that support RPC model choices reuse it.
    ///
    /// Inspect `base_args` for the profile's own model options, aliases and config
    /// overrides. Return [`Error::InvalidInput`] for a duplicate setting of a requested
    /// field and [`Error::Unsupported`] if either the model or the requested effort
    /// cannot be mapped. A successful mapping must contain at least one word. Spawn
    /// reserves a standalone `--` in `base_args` as the end of options.
    /// The default returns [`Error::Unsupported`] for every explicit choice.
    fn model_args(&self, _choice: &ModelChoice, _base_args: &[String]) -> Result<Vec<String>> {
        Err(Error::Unsupported(format!(
            "PTY model selection for profile {}",
            self.id()
        )))
    }

    /// The efforts ([`ModelChoice::effort`]) that this profile's launches accept, in the
    /// order to show them. Launches that can't choose a model accept none, and a model may
    /// support fewer. Default: empty, so **an empty list doesn't mean that every effort is
    /// refused.** Built-ins check choices against this same list, so theirs is exact. List
    /// only names that [`model_args`](Self::model_args) or the RPC launch accepts.
    fn efforts(&self) -> &'static [&'static str] {
        &[]
    }

    /// Where the options in a launch's own `args` end: the index of the `--` that ends
    /// them, or the number of arguments if there isn't one. The launch builders add their
    /// options there. Default: the first standalone `--`.
    ///
    /// **Override this if an option can take `--` as its value.** Otherwise, options could
    /// be added between the two, which changes the value and turns the arguments after it
    /// into operands. Claude, Pi and Antigravity skip the values of the options they list.
    /// Tools that add options still refuse any `--` before them, even a value.
    fn options_end(&self, args: &[String]) -> usize {
        args.iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len())
    }

    /// The command typed into the composer to start a fresh conversation (`/clear`,
    /// `/new`). Default: none.
    fn reset_command(&self) -> Option<&'static str> {
        None
    }

    /// The activity signals the agent emits. Default: nothing known.
    fn signals(&self) -> SignalHints {
        SignalHints::default()
    }

    /// A verified "is it signed in" command. Default: none (the answer is unknown).
    fn login_check(&self) -> Option<LoginCheck> {
        None
    }

    /// Output of a successful [`login_check`](Self::login_check) that shows how the account
    /// is signed in. If markers for two types match, the type is
    /// [`Unknown`](SignInMethod::Unknown), as it is if none match. Only list output that a
    /// real check has confirmed. Default: none.
    fn sign_in_markers(&self) -> &'static [(SignInMarker, SignInMethod)] {
        &[]
    }

    /// The agent's name for people. Default: the [`id`](Self::id).
    fn display_name(&self) -> &str {
        self.id()
    }

    /// The agent's home page. Default: none.
    fn homepage(&self) -> Option<&str> {
        None
    }

    /// Variables that turn off the CLI's automatic updates, with their values. Probes set
    /// them unless the host's [`EnvPolicy`] sets or removes them. Launches don't read this,
    /// so a profile that lists any should also add them to its launches' `env_defaults`, as
    /// Antigravity does. Other built-ins list none. Default: empty.
    fn no_update_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// The variable that moves the CLI's config folder. Setting it doesn't prove that
    /// logins move too; see [`separation_evidence`](Self::separation_evidence).
    /// Default: none.
    fn config_dir_env(&self) -> Option<&'static str> {
        None
    }

    /// The entry in the CLI's own model list that only means its default model, such as
    /// `default`. Choosing no model means the same, so a host can leave this entry out.
    /// Default: none.
    fn default_model_alias(&self) -> Option<&'static str> {
        None
    }

    /// The config folder that the CLI uses if
    /// [`config_dir_env`](Self::config_dir_env) isn't set, as a path in the home folder.
    /// Its parts are separated by `/` on every platform, such as `.agent/config`. `None`
    /// means that it isn't known. Default: none.
    ///
    /// A host that offers other config folders can use this to keep them apart from the
    /// default one. **Startup files can still set the variable.**
    fn default_config_dir(&self) -> Option<&'static str> {
        None
    }

    /// Paths in the home folder, with `/` between their parts, that the CLI reads whatever
    /// its config folder is, and that can sign it in. Default: none.
    ///
    /// **A host that offers other config folders must not run them while one exists,**
    /// because each of them could use the same login. Removing variables doesn't help.
    fn shared_login_dirs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Inherited variables that override a managed session or terminal's launch policy.
    /// Hosts should remove these before and after shell startup, then apply the profile's launch.
    fn managed_launch_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Inherited model settings to remove before and after shell startup. A probe or
    /// sign-in passes no choice. A managed launch passes only the choice it will apply.
    /// Profiles can keep provider-specific defaults with inherited credentials while
    /// protecting explicit model and effort selections. Default: no exclusions.
    fn excluded_model_env(
        &self,
        _inherit_credentials: bool,
        _choice: Option<&ModelChoice>,
    ) -> Vec<&'static str> {
        Vec::new()
    }

    /// Variables that hold a key, token or other credential the CLI can sign in with,
    /// including cloud providers' own. Some name a file that holds one. No name is in two
    /// of the three lists, or is [`config_dir_env`](Self::config_dir_env). Default: empty.
    ///
    /// Built-in lists can be incomplete; the manual gives each list's sources and gaps.
    fn api_key_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Variables that choose where requests go or as whom: endpoints, headers, and
    /// provider, profile, project, account or region choices. They include where a cloud
    /// account's credentials are found. Default: empty.
    fn routing_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Variables other than [`config_dir_env`](Self::config_dir_env) that move where the
    /// CLI keeps its login, or state that may hold one. Default: empty.
    fn login_storage_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Other variables that can change which models the CLI lists, such as ones that
    /// name a config file or hold config. Launches and model lookups keep them, so a host
    /// that caches a model list should key it by their values, as well as by the three
    /// lists above and [`config_dir_env`](Self::config_dir_env), none of which this repeats.
    /// Built-in lists can be incomplete. Default: empty.
    fn model_list_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// The command that signs in to this agent. Default: none.
    fn sign_in_command(&self) -> Option<SignInCommand> {
        None
    }

    /// Test results about separate logins in separate config folders. Default: empty,
    /// which means unproven. Overriding a built-in profile doesn't inherit its evidence.
    fn separation_evidence(&self) -> &'static [SeparationEvidence] {
        &[]
    }

    /// Checks arguments that an operator wants to add to this agent's launches.
    ///
    /// Built-ins refuse options that change access or routing, and ones that set or replace
    /// what the host manages: for example the model, effort, session, MCP servers, config
    /// folder, working folder or transport. The result is [`Error::InvalidInput`], which
    /// names the option, subcommand or config key but **never repeats a value**. It's a
    /// check for conflicts, not a sandbox: unknown options are accepted, except Codex
    /// config keys and features. Default: accepts everything.
    ///
    /// A registered profile can use [`Error::ManagedArgument`] to identify a conflict
    /// with a static name. Settings hosts may redact its free-form errors.
    ///
    /// Pass only the operator's words, already split. Arguments from the profile itself
    /// would be refused too. [`RpcLaunch::for_profile`] and
    /// [`DirectLaunchBuilder`](super::DirectLaunchBuilder) run this check on extra
    /// arguments. No launch checks [`AgentSpec`](super::AgentSpec) or direct argv.
    fn check_user_args(&self, args: &[String]) -> Result<()> {
        let _ = args;
        Ok(())
    }

    /// Checks the name of a variable that an operator wants to set for this agent. Its
    /// value isn't needed, so secrets don't have to be read.
    ///
    /// Built-ins refuse variables that change access or replace what the host manages,
    /// including the config folder, with [`Error::InvalidInput`] naming the variable.
    /// [Key](Self::api_key_env), [routing](Self::routing_env) and
    /// [login storage](Self::login_storage_env) variables are accepted. A host that keeps
    /// accounts apart must refuse login storage itself. Default: accepts everything.
    fn check_user_env(&self, name: &str) -> Result<()> {
        let _ = name;
        Ok(())
    }

    /// Which [`RpcLaunchOptions`] overrides this profile's RPC launches apply.
    /// [`RpcLaunch::for_profile`] refuses the others before it calls the profile, because
    /// an older [`rpc_launch_with_options`](Self::rpc_launch_with_options) would ignore
    /// them. Report one only if that method applies it. Terminal launches don't use this.
    /// Default: none.
    fn rpc_overrides(&self) -> RpcOverrides {
        RpcOverrides::default()
    }

    /// The native protocol that [`rpc_launch_with_options`](Self::rpc_launch_with_options)
    /// starts, if a native adapter can drive it. `None` (the default) means the launch is
    /// plain JSON lines, or there is none, so the `session` feature's facade refuses the
    /// profile before starting anything.
    ///
    /// Built-ins: `codex` is [`RpcProtocol::CodexAppServer`], `opencode` and `antigravity`
    /// are [`RpcProtocol::Acp`], `claude` is [`RpcProtocol::ClaudeStreamJson`], `pi` is
    /// [`RpcProtocol::PiRpc`], and `cursor` has none. A host profile can declare one, for
    /// example for another CLI that speaks ACP. Declare it only if the launch speaks that
    /// protocol on stdio as soon as it starts. For the built-in `claude` and `pi` IDs, the
    /// facade uses the adapter's own launch (`claude::launch_with_options`,
    /// `pi::launch_with_options`) instead of this profile's.
    fn rpc_protocol(&self) -> Option<RpcProtocol> {
        None
    }

    /// Convenience launch with default unattended permissions (YOLO or equivalent).
    /// `resume` and `probe` have the meanings in [`RpcLaunchOptions`].
    ///
    /// Calls [`rpc_launch_with_options`](Self::rpc_launch_with_options) and maps errors
    /// to `None`. Use that fallible method to configure permissions
    /// and retain the reason for refusal. Existing host profiles overriding this method
    /// retain their own behavior; implementing the options method is required to support
    /// explicit policy selection.
    fn rpc_launch(&self, resume: bool, probe: bool) -> Option<RpcLaunch> {
        self.rpc_launch_with_options(
            &RpcLaunchOptions::default()
                .with_resume(resume)
                .with_probe(probe),
        )
        .ok()
    }

    /// Build an inspectable stdio launch for this policy, before spawning any child.
    /// Default: [`Error::Unsupported`] (no policy-aware stdio launch). This also applies
    /// to host profiles that implement only the older [`rpc_launch`](Self::rpc_launch):
    /// the crate cannot safely remove their hardcoded permission settings.
    ///
    /// Do not implement this method by calling the default
    /// [`rpc_launch`](Self::rpc_launch): that default calls this method, so the two
    /// would recurse until the stack overflows. Build the [`RpcLaunch`] directly.
    ///
    /// Built-ins support unattended, native and custom launch settings. Cursor has no
    /// supported stdio preset and returns `Unsupported` for every policy. No profile
    /// method installs protocol approval callbacks; the RPC transport only carries lines.
    ///
    /// **Calling this directly skips the [`rpc_overrides`](Self::rpc_overrides) check.**
    /// Built-ins still check and apply every option, but an older host profile ignores a
    /// program, model or extra arguments. [`RpcLaunch::for_profile`] refuses them instead.
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> Result<RpcLaunch> {
        let _ = options;
        Err(Error::Unsupported(format!(
            "profile {} does not support policy-aware RPC launch",
            self.id()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        dialog: bool,
        ready: bool,
    }

    impl AgentProfile for Fixed {
        fn id(&self) -> &str {
            "fixed"
        }
        fn dialog(&self, _: &str) -> Option<Dialog> {
            self.dialog.then_some(Dialog {
                kind: DialogKind::Trust,
                key: None,
            })
        }
        fn input_ready(&self, _: &str) -> bool {
            self.ready
        }
    }

    #[test]
    fn keys_write_enter_and_arrow_sequences() {
        assert_eq!(TrustKey::Enter.bytes(), b"\r");
        assert_eq!(TrustKey::Up.bytes(), b"\x1b[A");
        assert_eq!(TrustKey::Down.bytes(), b"\x1b[B");
    }

    #[test]
    fn the_launch_and_data_defaults_need_no_override() {
        let p = Fixed {
            dialog: false,
            ready: false,
        };
        let trust = TrustPolicy::default();
        let plan = p.launch(
            &Permissions::Unattended,
            &trust,
            Path::new("/x"),
            ShellKind::Posix,
        );
        assert_eq!(plan, LaunchPlan::new("fixed"));
        let custom = Permissions::Custom {
            args: vec!["--go".into()],
            env: vec![("K".into(), "v".into())],
        };
        let plan = p.launch(&custom, &trust, Path::new("/x"), ShellKind::Cmd);
        assert_eq!(plan.args, ["--go"]);
        assert_eq!(plan.env, [("K".into(), "v".into())]);
        assert!(!p.question_dialog("Choose an option\nEnter to confirm"));
        assert!(p.launchers().is_empty());
        assert_eq!(p.reset_command(), None);
        assert_eq!(p.signals(), SignalHints::default());
        assert_eq!(p.signals().sync_frames, Unlock::Unknown);
        assert_eq!(p.login_check(), None);
        assert!(p.sign_in_markers().is_empty());
        assert_eq!(p.rpc_launch(true, true), None);
        assert!(matches!(
            p.rpc_launch_with_options(&RpcLaunchOptions::default()),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn rpc_launch_debug_never_prints_env_values() {
        let mut launch = RpcLaunch::new("x", &["--rpc"]);
        launch.env_defaults = vec![("K".into(), "default-secret".into())];
        launch.env = vec![("TOKEN".into(), "override-secret".into())];
        let shown = format!("{launch:?}");
        assert!(shown.contains("--rpc") && shown.contains('K'), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("TOKEN"), "{shown}");
    }

    #[test]
    fn classify_puts_a_dialog_before_readiness() {
        let both = Fixed {
            dialog: true,
            ready: true,
        };
        assert!(matches!(both.classify(""), ScreenState::Dialog(_)));
        let ready = Fixed {
            dialog: false,
            ready: true,
        };
        assert_eq!(ready.classify(""), ScreenState::InputReady);
        let neither = Fixed {
            dialog: false,
            ready: false,
        };
        assert_eq!(neither.classify(""), ScreenState::Unknown);
    }
}
