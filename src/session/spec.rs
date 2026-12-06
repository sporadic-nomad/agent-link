//! What to start: a profile or a prepared spawn, its protocol, and the facade's options.
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{ApprovalPolicy, SessionError};
use crate::acp::AcpLimits;
use crate::agent::{AgentProfile, RpcLaunch, RpcLaunchOptions, RpcProtocol};
use crate::codex::CodexLimits;
use crate::rpc::{RpcSpawn, RpcSpawnSpec};

/// Whether events keep the complete native envelope
/// ([`SessionEvent::native`](super::SessionEvent::native)).
///
/// Approval tokens keep their request either way, and nothing here affects logging.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeEvents {
    /// Keep each event's native envelope (default).
    #[default]
    Retain,
    /// Keep only the portable projection and the facade's facts.
    Omit,
}

pub(super) enum Source {
    Profile {
        profile: Arc<dyn AgentProfile>,
        cwd: PathBuf,
    },
    Prepared {
        spawn: Box<RpcSpawn>,
        protocol: RpcProtocol,
    },
}

/// Everything [`Session::spawn`](super::Session::spawn) needs: what to start, which native
/// protocol it speaks, and the facade's options. Nothing starts until then.
///
/// Build it from a profile with [`from_profile`](Self::from_profile), or from a prepared
/// spawn with [`from_spawn`](Self::from_spawn), then use the `with_*` methods. `Debug`
/// shows no argument, environment value, resume ID or client identity.
pub struct SessionSpec {
    pub(super) source: Source,
    pub(super) options: Option<RpcLaunchOptions>,
    pub(super) resume: Option<String>,
    pub(super) client_name: String,
    pub(super) client_version: String,
    pub(super) native_events: NativeEvents,
    pub(super) startup_timeout: Duration,
    pub(super) turn_timeout: Duration,
    pub(super) approvals: ApprovalPolicy,
    pub(super) codex_limits: CodexLimits,
    pub(super) acp_limits: AcpLimits,
    pub(super) claude_limits: crate::claude::Limits,
    pub(super) pi_limits: crate::pi::Limits,
}

impl fmt::Debug for SessionSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("SessionSpec");
        match &self.source {
            Source::Profile { profile, .. } => s
                .field("profile", &profile.id())
                .field("protocol", &profile.rpc_protocol()),
            // `RpcSpawn`'s own `Debug` leaves out the arguments.
            Source::Prepared { spawn, protocol } => {
                s.field("spawn", spawn).field("protocol", protocol)
            }
        };
        // Launch options can hold credentials in custom permission arguments.
        s.field("has_launch_options", &self.options.is_some())
            .field("has_resume", &self.resume.is_some())
            .field("native_events", &self.native_events)
            .field("startup_timeout", &self.startup_timeout)
            .field("turn_timeout", &self.turn_timeout)
            .field("approvals", &self.approvals)
            .finish_non_exhaustive()
    }
}

impl SessionSpec {
    fn new(source: Source) -> Self {
        Self {
            source,
            options: None,
            resume: None,
            client_name: "agent-link".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            native_events: NativeEvents::default(),
            startup_timeout: Duration::from_secs(60),
            turn_timeout: DEFAULT_TURN_TIMEOUT,
            approvals: ApprovalPolicy::default(),
            codex_limits: CodexLimits::default(),
            acp_limits: AcpLimits::default(),
            claude_limits: default_claude_limits(),
            pi_limits: crate::pi::Limits::default(),
        }
    }

    /// Starts `profile`'s stdio launch in `cwd`, with the protocol from
    /// [`AgentProfile::rpc_protocol`] and default [`RpcLaunchOptions`]: unattended
    /// permissions. The child inherits the host's environment and runs through the user's
    /// login shell on Unix, as [`RpcSpawnSpec::new`] does; build the spawn with
    /// [`profile_launch`] and use [`from_spawn`](Self::from_spawn) to change that.
    ///
    /// For a profile whose ID is `claude`, the launch is the adapter's own
    /// ([`claude::launch_with_options`](crate::claude::launch_with_options)) with approvals
    /// routed over stdio, not the profile's `--print` launch, and for `pi` it's
    /// [`pi::launch_with_options`](crate::pi::launch_with_options): see [`profile_launch`].
    /// A profile without a protocol is refused by [`Session::spawn`](super::Session::spawn),
    /// before anything starts.
    ///
    /// ACP sends `cwd` to the agent as the session's folder, so it must be absolute
    /// and valid UTF-8 for that protocol.
    pub fn from_profile(profile: Arc<dyn AgentProfile>, cwd: impl Into<PathBuf>) -> Self {
        Self::new(Source::Profile {
            profile,
            cwd: cwd.into(),
        })
    }

    /// Starts a prepared spawn, which must speak `protocol` on stdio. Use it for a custom
    /// environment, shell, final environment step, trace setting or tool attachment.
    /// Nothing about the launch is checked against the protocol; a launch that doesn't
    /// speak it fails the handshake. For Claude, the launch must not resume or continue a
    /// session itself: use [`with_resume`](Self::with_resume). Without
    /// `--permission-prompt-tool stdio`, Claude sends no approval requests. With or
    /// without `--include-partial-messages`, which the built-in profile's own stdio launch
    /// has, [`SessionEvent::reply`](super::SessionEvent::reply) gives each reply's text
    /// once. For Pi, the launch must not choose a session (`--continue`, `--session` and
    /// the others that [`PiSession::spawn`](crate::pi::PiSession::spawn) refuses), and with
    /// a resume it must not have `--no-session` or `--`.
    pub fn from_spawn(spawn: impl Into<RpcSpawn>, protocol: RpcProtocol) -> Self {
        Self::new(Source::Prepared {
            spawn: Box::new(spawn.into()),
            protocol,
        })
    }

    /// The profile's launch options: permissions, program, model and extra arguments.
    /// Defaults to [`RpcLaunchOptions::default`]. Their `resume` and `probe` must stay
    /// `false`: use [`with_resume`](Self::with_resume). Only for
    /// [`from_profile`](Self::from_profile); a prepared spawn is refused with them.
    #[must_use]
    pub fn with_launch_options(mut self, options: RpcLaunchOptions) -> Self {
        self.options = Some(options);
        self
    }

    /// Restores exactly the native session `id` instead of starting one: Codex
    /// `thread/resume`, ACP `session/resume` if the agent advertises it, else
    /// `session/load` if it advertises that (history is replayed as events), Claude
    /// `--resume`, and Pi `--session` with [`pi::Resume::id`](crate::pi::Resume::id), whose
    /// `get_state` must then report exactly `id`. Nothing falls back to a new session.
    ///
    /// Pi takes only an ID that it reads as one (ASCII letters, digits, `.`, `_` and `-`,
    /// starting and ending with a letter or digit, and not ending in `.jsonl`): spawn refuses
    /// any other before anything starts. Pi finds the ID in the working folder's project and
    /// runs the session in the folder recorded in it. Pi saves a session's file with its
    /// first message, so a session without one can't be resumed.
    ///
    /// Claude's ID is checked with
    /// [`ResumeCheck::AfterFirstInput`](crate::claude::ResumeCheck::AfterFirstInput),
    /// because some sessions report their ID only with the first turn. **So the first
    /// message can be written before the ID is confirmed.** If Claude then reports another
    /// ID, the session fails with [`SessionFailure::Protocol`](super::SessionFailure::Protocol)
    /// and the message may already have been sent; never resend it. For the strict check,
    /// drive `claude::ClaudeSession` directly.
    #[must_use]
    pub fn with_resume(mut self, id: impl Into<String>) -> Self {
        self.resume = Some(id.into());
        self
    }

    /// The application identity sent in Codex's and ACP's `initialize`. Defaults to
    /// `agent-link` and this crate's version. Claude and Pi have no such field.
    #[must_use]
    pub fn with_client(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.client_name = name.into();
        self.client_version = version.into();
        self
    }

    /// Native envelope retention in events. Defaults to [`NativeEvents::Retain`].
    #[must_use]
    pub fn with_native_events(mut self, native_events: NativeEvents) -> Self {
        self.native_events = native_events;
        self
    }

    /// How long the whole handshake may take, from spawn. Defaults to 60 seconds. It ends
    /// the session with [`SessionFailure::DeadlineExceeded`](super::SessionFailure) if it
    /// passes. Zero is refused at spawn.
    #[must_use]
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// How long an ACP turn may take, from [`Session::send`](super::Session::send) to its
    /// `session/prompt` response, which is the turn's end. Defaults to 1 hour. Missing it
    /// ends the connection with
    /// [`SessionFailure::DeadlineExceeded`](super::SessionFailure::DeadlineExceeded), and
    /// whether the agent finished the turn is unknown. Zero is refused at spawn.
    ///
    /// It also bounds a Pi `abort`, from [`Session::interrupt`](super::Session::interrupt)
    /// to its response, which Pi sends only once the run has settled: an interrupted Pi run
    /// must stop within it, or the connection ends the same way.
    ///
    /// **It doesn't bound Codex, Claude or Pi turns**: their acknowledgements end their
    /// requests, and the facade adds no timer thread to watch a turn after that. On every
    /// protocol, [`Session::interrupt`](super::Session::interrupt) asks the agent to end a
    /// stuck turn, and [`Session::close`](super::Session::close) ends the session.
    #[must_use]
    pub fn with_turn_timeout(mut self, timeout: Duration) -> Self {
        self.turn_timeout = timeout;
        self
    }

    /// What to do with approval requests. Defaults to [`ApprovalPolicy::Surface`].
    #[must_use]
    pub fn with_approvals(mut self, policy: ApprovalPolicy) -> Self {
        self.approvals = policy;
        self
    }

    /// Codex adapter budgets. Defaults to [`CodexLimits::default`].
    #[must_use]
    pub fn with_codex_limits(mut self, limits: CodexLimits) -> Self {
        self.codex_limits = limits;
        self
    }

    /// ACP adapter budgets. Defaults to [`AcpLimits::default`].
    #[must_use]
    pub fn with_acp_limits(mut self, limits: AcpLimits) -> Self {
        self.acp_limits = limits;
        self
    }

    /// Claude adapter budgets. Defaults to
    /// [`claude::Limits::default`](crate::claude::Limits::default) with a 5-minute
    /// `approval_timeout`, the same as Codex's and ACP's, instead of the adapter's 60
    /// seconds. **`limits` replaces that default whole**, so set its `approval_timeout`
    /// too: `claude::Limits::default()` itself still allows 60 seconds.
    #[must_use]
    pub fn with_claude_limits(mut self, limits: crate::claude::Limits) -> Self {
        self.claude_limits = limits;
        self
    }

    /// Pi adapter budgets, including how long a dialog waits for an answer before the
    /// adapter cancels it (`dialog_timeout`, 5 minutes). Defaults to
    /// [`pi::Limits::default`](crate::pi::Limits::default).
    #[must_use]
    pub fn with_pi_limits(mut self, limits: crate::pi::Limits) -> Self {
        self.pi_limits = limits;
        self
    }

    /// The protocol that this spec will speak, or `None` for a profile that declares none.
    pub fn protocol(&self) -> Option<RpcProtocol> {
        match &self.source {
            Source::Profile { profile, .. } => profile.rpc_protocol(),
            Source::Prepared { protocol, .. } => Some(*protocol),
        }
    }

    /// The spawn, its protocol and the folder for ACP. Starts nothing.
    pub(super) fn prepare(self) -> Result<Prepared, SessionError> {
        if self.startup_timeout.is_zero() {
            return Err(invalid("session startup timeout must not be zero"));
        }
        if self.turn_timeout.is_zero() {
            return Err(invalid("session turn timeout must not be zero"));
        }
        if self.resume.as_deref() == Some("") {
            return Err(invalid("session resume ID must not be empty"));
        }
        let Self {
            source, options, ..
        } = self;
        let (spawn, protocol) = match source {
            Source::Profile { profile, cwd } => {
                let options = options.unwrap_or_default();
                let (launch, protocol) = profile_launch(profile.as_ref(), &options)?;
                (RpcSpawn::from(RpcSpawnSpec::new(launch, cwd)), protocol)
            }
            Source::Prepared { spawn, protocol } => {
                if options.is_some() {
                    return Err(invalid(
                        "launch options apply only to a profile; build them into the spawn",
                    ));
                }
                (*spawn, protocol)
            }
        };
        let cwd = match protocol {
            RpcProtocol::Acp => {
                let cwd = spawn
                    .spec
                    .cwd
                    .to_str()
                    .filter(|_| spawn.spec.cwd.is_absolute());
                Some(
                    cwd.ok_or_else(|| invalid("ACP needs an absolute UTF-8 working folder"))?
                        .to_owned(),
                )
            }
            _ => None,
        };
        Ok(Prepared {
            spawn,
            protocol,
            cwd,
        })
    }
}

pub(super) struct Prepared {
    pub(super) spawn: RpcSpawn,
    pub(super) protocol: RpcProtocol,
    pub(super) cwd: Option<String>,
}

fn invalid(message: &str) -> SessionError {
    SessionError::Transport(crate::Error::InvalidInput(message.into()))
}

/// [`SessionSpec::with_turn_timeout`]'s default.
const DEFAULT_TURN_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// The adapter's defaults with the 5-minute approval timeout of the other two adapters.
fn default_claude_limits() -> crate::claude::Limits {
    crate::claude::Limits {
        approval_timeout: Duration::from_secs(5 * 60),
        ..crate::claude::Limits::default()
    }
}

/// The launch that [`SessionSpec::from_profile`] starts, and its protocol, without
/// starting anything: for a host that prepares the spawn itself and then uses
/// [`SessionSpec::from_spawn`].
///
/// It's [`RpcLaunch::for_profile`], except for two IDs. The rules key on the ID alone, so
/// they apply to a host profile registered under that ID too, in place of the built-in:
///
/// - `claude`, declaring [`RpcProtocol::ClaudeStreamJson`]:
///   [`claude::launch_with_options`](crate::claude::launch_with_options) with approvals
///   routed over stdio (`--permission-prompt-tool stdio`), so that the session's
///   [`ApprovalPolicy`] decides them when the permissions ask. A host profile with another
///   ID that declares `ClaudeStreamJson` gets its own launch, which must start a persistent
///   stream-json session.
/// - `pi`, declaring [`RpcProtocol::PiRpc`]:
///   [`pi::launch_with_options`](crate::pi::launch_with_options), `pi --mode rpc` with the
///   same options, which never adds `--continue`: a resume is an exact `--session` instead
///   ([`SessionSpec::with_resume`]). A host profile with another ID that declares `PiRpc`
///   gets its own launch, which must not choose a session.
///
/// For both, the profile's own `rpc_launch_with_options` isn't used.
///
/// The `claude` launch doesn't ask for partial messages (`--include-partial-messages`,
/// which the built-in profile's `--print` launch has), so Claude's reply text arrives one
/// whole content block at a time. The adapter's evidence covers only a partial text
/// delta's envelope, without its message: not how partial deltas line up with the whole
/// messages after them, which the facade would rely on to stream them. A prepared spawn
/// can add the flag: [`SessionEvent::reply`](super::SessionEvent::reply) then streams
/// each block and reports a block that its deltas contradict as a rewrite.
///
/// # Errors
///
/// [`SessionError::Unsupported`] if the profile declares no protocol
/// ([`AgentProfile::rpc_protocol`]). `Transport(`[`InvalidInput`](crate::Error::InvalidInput)`)`
/// if `options` asks for `resume` or `probe`, which the facade does with an exact ID
/// instead, and any error from the launch builder for options that the profile refuses.
pub fn profile_launch(
    profile: &dyn AgentProfile,
    options: &RpcLaunchOptions,
) -> Result<(RpcLaunch, RpcProtocol), SessionError> {
    let protocol = profile.rpc_protocol().ok_or(SessionError::Unsupported)?;
    if options.resume || options.probe {
        return Err(invalid(
            "session launches don't use resume or probe; use SessionSpec::with_resume",
        ));
    }
    let launch = match protocol {
        RpcProtocol::ClaudeStreamJson if profile.id() == "claude" => {
            crate::claude::launch_with_options(options, true)?
        }
        RpcProtocol::PiRpc if profile.id() == "pi" => crate::pi::launch_with_options(options)?,
        _ => RpcLaunch::for_profile(profile, options)?,
    };
    Ok((launch, protocol))
}
