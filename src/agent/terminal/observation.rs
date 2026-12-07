//! Controlled and best-effort turn observation: the spawns that prepare it and the
//! attachments that start it (feature `turns`).

use std::sync::Arc;

use crossbeam_channel::Receiver;

use super::{AgentSpec, AgentTerminal};
use crate::error::Result;
use crate::{Event, SpawnMode, SpawnSpec};

#[derive(Clone, Copy)]
pub(super) enum Observation<'a> {
    Claude(&'a crate::agent::turns::ExclusiveClaudeRoot),
    Other(
        crate::agent::turns::TranscriptSource,
        &'a crate::agent::turns::IsolatedTranscriptRoot,
    ),
}

impl<'a> Observation<'a> {
    pub(super) fn root(self) -> &'a crate::agent::turns::ExclusiveClaudeRoot {
        match self {
            Self::Claude(root) => root,
            Self::Other(_, isolated) => &isolated.0,
        }
    }
}

impl AgentTerminal {
    /// Starts a directly executed Claude Code 2.1.296 PTY whose session writers the
    /// host controls through [crate::agent::turns::ExclusiveClaudeRoot]. The host supplies an
    /// absolute native executable named `claude`, the Claude profile, and exactly one
    /// fresh, canonical lowercase v4 UUID in its explicit `--session-id` argv.
    /// The configuration root in the merged PTY environment, including terminal
    /// identity settings and host overrides, must match the pinned lease. The child
    /// receives a `CLAUDE_CONFIG_DIR` path based on the leased directory's macOS
    /// volume and file ID. Immediately before spawn both this path and the lease
    /// pathname must still resolve to that directory. Preparation reserves the UUID.
    /// Peer readers treat the launch as a possible writer once process creation can begin.
    ///
    /// The admitted interactive options are `--model MODEL`, `--tools ""`,
    /// `--strict-mcp-config` and `--settings` containing just a boolean `showTurnDuration`.
    /// Startup performs local filesystem/process checks. Conflicting arguments, a
    /// preexisting transcript, a revoked or mismatched lease, and exhausted launch
    /// reservations return [crate::Error::InvalidInput] before spawn. Requires the
    /// `turns` feature and native macOS arm64. Other platforms and shell launches return
    /// [crate::Error::Unsupported]. Remaining errors follow [Self::spawn].
    /// Use [Self::attach_claude_turns] to start observing.
    pub fn spawn_with_claude_turns(
        mut spec: SpawnSpec,
        agent: AgentSpec,
        exclusive: &crate::agent::turns::ExclusiveClaudeRoot,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || !matches!(spec.mode, SpawnMode::Direct { .. })
        {
            return Err(crate::Error::Unsupported(
                "Claude PTY turns require a native direct launch on macOS arm64".into(),
            ));
        }
        agent.limits.validate()?;
        let shell = Self::resolve_shell(&mut spec);
        let plan = agent.prepare_launch(&spec, shell)?;
        Self::spawn_prepared(
            spec,
            agent,
            shell,
            plan,
            Some(Observation::Claude(exclusive)),
            None,
        )
    }

    /// Attaches at the verified EOF of the current session of a controlled Claude PTY.
    /// This starts a dedicated worker and performs no filesystem I/O on the caller.
    /// Wait for the baseline or a typed gap with
    /// [crate::agent::turns::TurnReceiver::wait_status_change], or read its status.
    /// A new prompt and an explicit end marker are required for a reply.
    ///
    /// Ordinary spawns, ended launches and unsupported platforms return
    /// [crate::agent::turns::AttachError::NoLaunch]. Invalid options or a revoked lease
    /// return a typed error. One worker may run per terminal, with four active or
    /// retiring workers across the process. After a gap, reattach when the worker
    /// has retired to start at a new EOF.
    pub fn attach_claude_turns(
        &self,
        options: crate::agent::turns::TurnOptions,
    ) -> std::result::Result<crate::agent::turns::TurnReceiver, crate::agent::turns::AttachError>
    {
        #[cfg(unix)]
        {
            crate::agent::profiles::turns::claude::ClaudeSource::attach(self, options.into())
        }
        #[cfg(not(unix))]
        {
            let _ = options;
            Err(crate::agent::turns::AttachError::NoLaunch)
        }
    }

    /// Launch a trusted direct Codex, Pi or Cursor interactive CLI in a transcript
    /// namespace dedicated to this PTY. Requires `turns` on native macOS arm64.
    /// The matching profile, an absolute program and a leased directory are required.
    /// Admission validates bounded interactive argv, installs the provider's root
    /// environment variable and refuses pre-existing transcripts and competing launches.
    /// Pi and Cursor take the absolute Node executable and their packaged CLI script.
    /// Explicitly removed or conflicting provider-root environment settings are refused.
    /// Configure model access separately. See the host guide for the accepted options
    /// and the host's ongoing isolation responsibilities.
    pub fn spawn_with_transcript_turns(
        mut spec: SpawnSpec,
        agent: AgentSpec,
        source: crate::agent::turns::TranscriptSource,
        root: &crate::agent::turns::IsolatedTranscriptRoot,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || !matches!(spec.mode, SpawnMode::Direct { .. })
        {
            return Err(crate::Error::Unsupported(
                "isolated transcript turns require a direct macOS arm64 launch".into(),
            ));
        }
        agent.limits.validate()?;
        let shell = Self::resolve_shell(&mut spec);
        let plan = agent.prepare_launch(&spec, shell)?;
        Self::spawn_prepared(
            spec,
            agent,
            shell,
            plan,
            Some(Observation::Other(source, root)),
            None,
        )
    }

    /// Observe new turns beginning after verified EOF. Each nonempty pull rechecks
    /// file, process and writer isolation. Ambiguity, divergent history, or session change
    /// discards pending data and reports a persistent gap. Returns NoLaunch on an
    /// ordinary or Claude-only terminal. One active or retiring worker per terminal.
    pub fn attach_transcript_turns(
        &self,
        options: crate::agent::turns::TurnOptions,
    ) -> std::result::Result<
        crate::agent::turns::TranscriptReceiver,
        crate::agent::turns::AttachError,
    > {
        #[cfg(unix)]
        {
            crate::agent::profiles::turns::isolated::attach(self, options)
        }
        #[cfg(not(unix))]
        {
            let _ = options;
            Err(crate::agent::turns::AttachError::NoLaunch)
        }
    }

    /// Starts best-effort ("ambient") turn observation with the profile's
    /// [`ambient_turns`](crate::agent::AgentProfile::ambient_turns) source. Works for every terminal —
    /// shell or direct spawn, any platform, no lease, no isolated root, no pinned CLI
    /// version — because it verifies nothing: it provides **no writer exclusion and no
    /// attribution guarantee**, so another process of the same user can write a transcript
    /// the source locates. Use its replies for convenience relaying, never for
    /// authorisation. See [`turns::ambient`](crate::agent::turns::ambient).
    ///
    /// A profile with no transcript source but an
    /// [`ambient_feed`](crate::agent::AgentProfile::ambient_feed) (OpenCode) is followed through that feed
    /// instead, which reads the agent's own server when the terminal was spawned with
    /// [`spawn_with_ambient_feed`](Self::spawn_with_ambient_feed).
    ///
    /// Validates `options` and starts one worker thread; performs no file or network I/O
    /// on the caller. Errors: [`NoAmbientSource`](crate::agent::turns::AttachError::NoAmbientSource)
    /// without a profile source or feed, [`InvalidLimits`](crate::agent::turns::AttachError::InvalidLimits),
    /// [`NoLaunch`](crate::agent::turns::AttachError::NoLaunch) once the PTY records child exit, the
    /// session ends, the terminal is dropped or its monitor fails, [`Busy`](crate::agent::turns::AttachError::Busy)
    /// at the process-wide
    /// [`ambient_worker_limit`](crate::agent::turns::ambient::ambient_worker_limit), and
    /// [`Spawn`](crate::agent::turns::AttachError::Spawn). Several attachments to one terminal are
    /// independent.
    pub fn attach_ambient_turns(
        &self,
        options: crate::agent::turns::ambient::AmbientOptions,
    ) -> std::result::Result<
        crate::agent::turns::ambient::AmbientReceiver,
        crate::agent::turns::AttachError,
    > {
        use crate::agent::turns::ambient::Source;
        let profile = self.ctl.cfg.profile.as_ref();
        let source = profile
            .and_then(|profile| profile.ambient_turns())
            .map(Source::Transcript)
            .or_else(|| profile.and_then(|p| p.ambient_feed()).map(Source::Feed))
            .ok_or(crate::agent::turns::AttachError::NoAmbientSource)?;
        crate::agent::turns::ambient::attach(&self.ctl, &self.ambient, source, options)
    }

    /// [`attach_ambient_turns`](Self::attach_ambient_turns) with a host-supplied source,
    /// for a CLI whose profile has none or a custom transcript layout. The same best-effort
    /// limits apply.
    pub fn attach_ambient_turns_with(
        &self,
        source: Arc<dyn crate::agent::turns::ambient::AmbientSource>,
        options: crate::agent::turns::ambient::AmbientOptions,
    ) -> std::result::Result<
        crate::agent::turns::ambient::AmbientReceiver,
        crate::agent::turns::AttachError,
    > {
        let source = crate::agent::turns::ambient::Source::Transcript(source);
        crate::agent::turns::ambient::attach(&self.ctl, &self.ambient, source, options)
    }

    /// [`attach_ambient_turns`](Self::attach_ambient_turns) with a host-supplied
    /// [`AmbientFeed`](crate::agent::turns::ambient::AmbientFeed): a source the worker polls
    /// instead of a transcript it tails. Its reader gets the terminal's endpoint when the
    /// terminal was spawned with [`spawn_with_ambient_feed`](Self::spawn_with_ambient_feed).
    /// The same best-effort terms, limits and errors apply.
    pub fn attach_ambient_feed_with(
        &self,
        feed: Arc<dyn crate::agent::turns::ambient::AmbientFeed>,
        options: crate::agent::turns::ambient::AmbientOptions,
    ) -> std::result::Result<
        crate::agent::turns::ambient::AmbientReceiver,
        crate::agent::turns::AttachError,
    > {
        let source = crate::agent::turns::ambient::Source::Feed(feed);
        crate::agent::turns::ambient::attach(&self.ctl, &self.ambient, source, options)
    }

    /// Starts `spec` like [`spawn`](Self::spawn), with the agent launched to serve its
    /// best-effort ambient feed: the profile's
    /// [`ambient_feed_launch`](crate::agent::AgentProfile::ambient_feed_launch) adds what that needs to the
    /// launch, and the terminal keeps the endpoint for
    /// [`attach_ambient_turns`](Self::attach_ambient_turns). For OpenCode that is its TUI's
    /// HTTP server on a loopback port free at spawn, behind a password made from 16 bytes
    /// of OS randomness. Ordinary spawns are unchanged; nothing serves without this opt-in.
    ///
    /// - **Shell spawn**: the arguments join the launch line, and the variables join the
    ///   shell's spawn environment, so every launch typed in this terminal uses the same
    ///   port and password, and **every process the shell starts inherits the password**.
    ///   Spawn a new terminal for a new port and password.
    /// - **Direct spawn**: the arguments are appended to the host's argv (which must be
    ///   UTF-8) and the profile's launch environment is applied; the agent and its
    ///   children inherit the password. Each direct spawn has its own port and password.
    ///
    /// The password is never logged or shown by a `Debug` impl, and the ambient feed sends
    /// it only on a connection whose server end it found held by the launched agent's
    /// process (see [`turns::ambient`](crate::agent::turns::ambient)). Other processes of the same
    /// user can read the environment of the shell and its children.
    ///
    /// # Errors
    ///
    /// Those of [`spawn`](Self::spawn), and [`Error::InvalidInput`](crate::Error::InvalidInput)
    /// without a profile, for a non-UTF-8 direct argv, for an OpenCode plan that contains
    /// `--`, enables `--mini`, or already sets `--port` or `--hostname`, or when `spec.env` removes a
    /// variable the feed launch sets (the server would start without its password);
    /// [`Error::Unsupported`](crate::Error::Unsupported) when the profile serves no feed;
    /// [`Error::Io`](crate::Error::Io) when no loopback port or OS randomness is available.
    /// Not combinable with `spawn_with_tools` (feature `tools`) or the controlled tier's
    /// spawns.
    pub fn spawn_with_ambient_feed(
        mut spec: SpawnSpec,
        agent: AgentSpec,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        let profile = agent.profile.clone().ok_or_else(|| {
            crate::Error::InvalidInput("an ambient feed launch requires an agent profile".into())
        })?;
        agent.limits.validate()?;
        let shell = Self::resolve_shell(&mut spec);
        let mut plan = match (agent.prepare_launch(&spec, shell)?, &spec.mode) {
            (Some(plan), _) => plan,
            (None, SpawnMode::Direct { program, args }) => {
                agent.direct_launch_plan(profile.as_ref(), program, args, &spec.cwd, shell)?
            }
            (None, SpawnMode::Shell(_)) => {
                profile.launch(&agent.permissions, &agent.trust, &spec.cwd, shell)
            }
        };
        let before = plan.env.clone();
        let endpoint = profile.ambient_feed_launch(&mut plan)?.ok_or_else(|| {
            crate::Error::Unsupported(format!("ambient feed launch for {}", profile.id()))
        })?;
        // A variable the launch sets that the policy removes would leave the server
        // without its password (or the agent without its port): refused.
        let mut merged = spec.env.clone();
        plan.merge_env_into(&mut merged);
        if let Some((key, _)) = plan
            .env
            .iter()
            .filter(|entry| !before.contains(entry))
            .find(|(key, value)| {
                merged.child_var(std::ffi::OsStr::new(key)).as_deref()
                    != Some(std::ffi::OsStr::new(value))
            })
        {
            return Err(crate::Error::InvalidInput(format!(
                "the environment policy removes {key}, which the ambient feed launch sets"
            )));
        }
        if matches!(spec.mode, SpawnMode::Shell(_)) {
            plan.launch_line(shell, Some(spec.input_limits.max_write_bytes))?;
        }
        Self::spawn_prepared(spec, agent, shell, Some(plan), None, Some(endpoint))
    }
}
