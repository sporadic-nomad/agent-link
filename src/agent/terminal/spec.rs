//! [`AgentSpec`](crate::agent::AgentSpec): what an [`AgentTerminal`](super::AgentTerminal) runs and how its
//! controller behaves.

#[cfg(any(feature = "tools", feature = "turns"))]
use std::ffi::OsString;
use std::fmt;
#[cfg(any(feature = "tools", feature = "turns"))]
use std::path::Path;
use std::sync::Arc;

use crate::agent::{
    AgentLimits, AgentProfile, ForegroundPolicy, LaunchPlan, ModelChoice, Permissions, ShellKind,
    Timing, TrustPolicy,
};
use crate::error::Result;
use crate::{SpawnMode, SpawnSpec};

/// What an [`AgentTerminal`](crate::agent::AgentTerminal) runs and how its controller behaves.
#[derive(Clone)]
pub struct AgentSpec {
    /// In-crate tests can inject a synthetic transcript writer at launch.
    #[cfg(all(test, unix))]
    pub(in crate::agent) turn_launch: Option<crate::agent::turns::CaptureLaunch>,
    /// The agent; `None` for a bare shell: no launch, no gate, no activity and no agent
    /// events — [`state`](crate::agent::AgentTerminal::state) stays [`AgentState::ShellOnly`](crate::agent::AgentState::ShellOnly) until the
    /// session ends ([`AgentState::Exited`](crate::agent::AgentState::Exited)), [`activity`](crate::agent::AgentTerminal::activity)
    /// [`Activity::Unknown`](crate::agent::Activity::Unknown).
    pub profile: Option<Arc<dyn AgentProfile>>,
    /// The approval posture of the launch line. Defaults to
    /// [`Permissions::Unattended`] (YOLO or the profile's equivalent).
    /// Explicit [`SpawnMode::Direct`] argv is supplied by the host and is not rewritten.
    pub permissions: Permissions,
    /// Pre-trust flags and dialog steering.
    pub trust: TrustPolicy,
    /// Optional model and reasoning effort for a profile-built shell launch. `None`
    /// (the default) uses the profile's ordinary launch. An explicit choice requires
    /// a profile and [`SpawnMode::Shell`]. See [`AgentProfile::model_args`].
    pub model: Option<ModelChoice>,
    /// Waits, windows and budgets.
    pub timing: Timing,
    /// Byte and job admission limits, including pending delivery events.
    pub limits: AgentLimits,
    /// Which foreground answers a delivery trusts (heuristic ones: Windows), and so what
    /// proves a strict delivery's agent ([`SendOptions::strict`](crate::agent::SendOptions::strict)).
    pub foreground_policy: ForegroundPolicy,
    /// Controller trace lines (`[agent-link:<id>] …` at `info`): `None` turns them on when
    /// the `AGENT_LINK_TRACE` environment variable is `1` or in a debug build (read once at
    /// spawn).
    pub trace: Option<bool>,
}

impl AgentSpec {
    /// `profile` with the defaults: [`Permissions::Unattended`], [`TrustPolicy::default`],
    /// [`Timing::default`], [`ForegroundPolicy::ExactOnly`], trace by environment.
    pub fn new(profile: Arc<dyn AgentProfile>) -> Self {
        Self {
            profile: Some(profile),
            ..Self::default()
        }
    }

    /// Check managed PTY support and prepare any explicit model choice before spawn.
    pub(super) fn prepare_launch(
        &self,
        spec: &SpawnSpec,
        shell: ShellKind,
    ) -> Result<Option<LaunchPlan>> {
        if let Some(profile) = self.profile.as_ref().filter(|p| !p.supports_managed_pty()) {
            return Err(crate::Error::Unsupported(format!(
                "managed PTY for {}. Use Terminal for a raw PTY",
                profile.id()
            )));
        }
        let Some(choice) = &self.model else {
            return Ok(None);
        };
        let profile = self.profile.as_deref().ok_or_else(|| {
            crate::Error::InvalidInput("model selection requires an agent profile".into())
        })?;
        if !matches!(spec.mode, SpawnMode::Shell(_)) {
            return Err(crate::Error::InvalidInput(
                "model selection requires a profile-built shell launch".into(),
            ));
        }
        choice.validate(shell)?;
        spec.input_limits.validate()?;
        let mut plan = profile.launch(&self.permissions, &self.trust, &spec.cwd, shell);
        let args = profile.model_args(choice, &plan.args)?;
        plan.append_model_args(args)?;
        Ok(Some(plan))
    }

    /// Build a [`LaunchPlan`] from explicit UTF-8 [`SpawnMode::Direct`] argv while
    /// inheriting the profile's launch environment (and any existing tool attachment),
    /// matching ordinary direct launches.
    #[cfg(any(feature = "tools", feature = "turns"))]
    pub(super) fn direct_launch_plan(
        &self,
        profile: &dyn AgentProfile,
        program: &Path,
        args: &[OsString],
        cwd: &Path,
        shell: ShellKind,
    ) -> Result<LaunchPlan> {
        let mut launch =
            LaunchPlan::new(program.to_str().ok_or_else(|| {
                crate::Error::InvalidInput("direct executable must be UTF-8".into())
            })?);
        launch.args = args
            .iter()
            .map(|arg| {
                arg.to_str().map(str::to_owned).ok_or_else(|| {
                    crate::Error::InvalidInput("direct arguments must be UTF-8".into())
                })
            })
            .collect::<Result<_>>()?;
        // Ordinary Direct launches still inherit the profile's launch environment.
        let defaults = profile.launch(&self.permissions, &self.trust, cwd, shell);
        launch.env = defaults.env;
        launch.env_defaults = defaults.env_defaults;
        #[cfg(feature = "tools")]
        {
            launch.tools = defaults.tools;
        }
        Ok(launch)
    }
}

impl Default for AgentSpec {
    /// A bare shell.
    fn default() -> Self {
        Self {
            #[cfg(all(test, unix))]
            turn_launch: None,
            profile: None,
            permissions: Permissions::default(),
            trust: TrustPolicy::default(),
            model: None,
            timing: Timing::default(),
            limits: AgentLimits::default(),
            foreground_policy: ForegroundPolicy::default(),
            trace: None,
        }
    }
}

impl fmt::Debug for AgentSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSpec")
            .field("profile", &self.profile.as_ref().map(|p| p.id()))
            .field("permissions", &self.permissions)
            .field("trust", &self.trust)
            .field("has_model_choice", &self.model.is_some())
            .field("timing", &self.timing)
            .field("limits", &self.limits)
            .field("foreground_policy", &self.foreground_policy)
            .field("trace", &self.trace)
            .finish()
    }
}
