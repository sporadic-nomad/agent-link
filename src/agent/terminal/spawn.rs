//! Starting an [`AgentTerminal`](crate::agent::AgentTerminal): launch preparation, the PTY spawn and the controller
//! threads.

use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, bounded};

#[cfg(feature = "turns")]
use super::observation::Observation;
use super::{AgentSpec, AgentTerminal};
use crate::agent::state::{AgentProgram, Config, Controller};
use crate::agent::{LaunchPlan, ShellKind, controller, monitor};
use crate::error::Result;
use crate::{Event, SpawnMode, SpawnSpec, Terminal};

impl AgentTerminal {
    /// Preserve the resolved program through profile callbacks and PTY spawn so the
    /// same shell is used to prepare and execute the launch line.
    pub(super) fn resolve_shell(spec: &mut SpawnSpec) -> ShellKind {
        let SpawnMode::Shell(shell) = &mut spec.mode else {
            return ShellKind::native();
        };
        let (program, _) = shell.resolve();
        let kind = if cfg!(unix) {
            ShellKind::for_unix_shell(&program)
        } else {
            ShellKind::native()
        };
        shell.program = Some(program);
        kind
    }

    /// Starts `spec` with an agent controller and returns the terminal with its first event
    /// receiver (PTY and agent events).
    ///
    /// The screen model is forced on. For a profile-built shell launch, the launch plan
    /// uses [`ShellKind::Fish`](crate::agent::ShellKind::Fish) for a Unix shell named `fish`, POSIX quoting for other
    /// Unix shells, and `cmd.exe` quoting on Windows. The plan's environment is merged
    /// into `spec.env` (a default only where the host policy does not set the key).
    /// The agent started inside a shell inherits that environment from the shell.
    ///
    /// # Errors
    ///
    /// Preparation can return these errors in addition to those from [`Terminal::spawn`](crate::Terminal::spawn).
    ///
    /// - [`Error::InvalidInput`](crate::Error::InvalidInput) for invalid admission limits
    ///   or an untypable line (an empty program, a control character, or a character
    ///   `cmd.exe` would expand). A [`ModelChoice`](crate::agent::ModelChoice) requires a profile and a shell,
    ///   nonblank identifiers that do not start with `-`, and a nonempty mapping
    ///   compatible with the base arguments. Its full quoted command must fit the
    ///   platform's canonical input line or the cmd.exe command-line limit.
    /// - [`Error::Unsupported`](crate::Error::Unsupported) if the profile cannot map
    ///   the whole model and effort request or does not support managed PTY use.
    /// - [`Error::InputTooLarge`](crate::Error::InputTooLarge) if an explicit choice
    ///   makes the quoted launch write, including the terminator and clear-line keys,
    ///   exceed [`max_write_bytes`](crate::InputLimits::max_write_bytes).
    ///
    /// If a controller thread fails to start, the session is torn down and spawn
    /// returns [`Error::Spawn`](crate::Error::Spawn).
    pub fn spawn(
        mut spec: SpawnSpec,
        agent: AgentSpec,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        agent.limits.validate()?;
        let shell = Self::resolve_shell(&mut spec);
        let plan = agent.prepare_launch(&spec, shell)?;
        Self::spawn_prepared(
            spec,
            agent,
            shell,
            plan,
            #[cfg(feature = "turns")]
            None,
            #[cfg(feature = "turns")]
            None,
        )
    }

    /// Starts a PTY agent with consumer-owned CLI/MCP tools scoped to this launch.
    /// Preserves the profile's permissions, trust and screen handling. Preparation
    /// validates descriptors and may write private temporary configuration files;
    /// it does not start a server or contact an agent. Unsupported MCP mappings fail
    /// before spawn. In Direct mode tool arguments are appended to the host's explicit
    /// argv; profile permission/trust arguments are still not added, matching ordinary
    /// Direct launches. Tool-configured Direct argv must be UTF-8. Unix login-shell
    /// startup files may change the child environment in Shell mode.
    ///
    /// For an explicit [`ModelChoice`](crate::agent::ModelChoice), the profile arguments come first, then the
    /// model arguments, then any tool arguments. The selected plan must fit both
    /// the shell line limit and the PTY write budget before attachment preparation
    /// and again with the tool arguments included.
    /// Model selection errors are the same as for [`spawn`](Self::spawn).
    #[cfg(feature = "tools")]
    pub fn spawn_with_tools(
        mut spec: SpawnSpec,
        agent: AgentSpec,
        tools: &crate::tools::AgentTools,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        let profile = agent
            .profile
            .as_ref()
            .ok_or_else(|| crate::Error::InvalidInput("tools require an agent profile".into()))?;
        agent.limits.validate()?;
        let shell = Self::resolve_shell(&mut spec);
        let plan = if let Some(plan) = agent.prepare_launch(&spec, shell)? {
            plan.launch_line(shell, Some(spec.input_limits.max_write_bytes))?;
            tools.configure_pty(profile.as_ref(), plan)?
        } else if let SpawnMode::Direct { program, args } = &spec.mode {
            let launch =
                agent.direct_launch_plan(profile.as_ref(), program, args, &spec.cwd, shell)?;
            tools.configure_pty(profile.as_ref(), launch)?
        } else {
            tools.pty_launch(
                profile.as_ref(),
                &agent.permissions,
                &agent.trust,
                &spec.cwd,
                shell,
            )?
        };
        Self::spawn_prepared(
            spec,
            agent,
            shell,
            Some(plan),
            #[cfg(feature = "turns")]
            None,
            #[cfg(feature = "turns")]
            None,
        )
    }

    pub(super) fn spawn_prepared(
        mut spec: SpawnSpec,
        agent: AgentSpec,
        shell: ShellKind,
        prepared: Option<LaunchPlan>,
        #[cfg(feature = "turns")] exclusive: Option<Observation<'_>>,
        #[cfg(feature = "turns")] endpoint: Option<crate::agent::turns::ambient::AmbientEndpoint>,
    ) -> Result<(AgentTerminal, Receiver<Event>)> {
        spec.screen.enabled = true;
        let direct = matches!(spec.mode, SpawnMode::Direct { .. });
        let mut launch_line = None;
        #[cfg(all(unix, any(test, feature = "turns")))]
        let mut observer_plan = None;
        #[cfg(feature = "tools")]
        let mut tool_attachment = None;
        if let Some(profile) = &agent.profile {
            if direct {
                if let Some(plan) = &prepared {
                    spec.mode = SpawnMode::Direct {
                        program: plan.program.clone().into(),
                        args: plan.args.iter().map(Into::into).collect(),
                    };
                }
            }
            let plan = prepared.unwrap_or_else(|| {
                profile.launch(&agent.permissions, &agent.trust, &spec.cwd, shell)
            });
            plan.merge_env_into(&mut spec.env);
            #[cfg(feature = "tools")]
            {
                tool_attachment = plan.tools.clone();
            }
            if !direct {
                let limit = agent
                    .model
                    .as_ref()
                    .map(|_| spec.input_limits.max_write_bytes);
                launch_line = Some(plan.launch_line(shell, limit)?);
            }
            #[cfg(all(unix, any(test, feature = "turns")))]
            {
                observer_plan = Some(plan);
            }
        }
        let trace = agent.trace.unwrap_or_else(|| {
            cfg!(debug_assertions) || std::env::var("AGENT_LINK_TRACE").is_ok_and(|v| v == "1")
        });
        let identity = spec.identity.clone();
        let reset_command = agent.profile.as_ref().and_then(|p| p.reset_command());
        // All profile metadata is collected before a child exists: a blocking host
        // callback must not strand a newly spawned process without a returned handle.
        let profile_id = agent
            .profile
            .as_ref()
            .map_or_else(String::new, |p| p.id().to_string());
        #[cfg(feature = "turns")]
        if exclusive.is_some_and(|observation| match observation {
            Observation::Claude(_) => profile_id != "claude",
            Observation::Other(source, _) => profile_id != source.profile(),
        }) {
            return Err(crate::Error::InvalidInput(
                "controlled transcript source requires its matching profile".into(),
            ));
        }
        #[cfg(all(unix, any(test, feature = "turns")))]
        let mut turn_claim = None;
        #[cfg(all(unix, any(test, feature = "turns")))]
        if let Some(plan) = observer_plan {
            #[cfg(feature = "turns")]
            if let Some(observation) = exclusive {
                turn_claim = Some(match observation {
                    Observation::Claude(root) => {
                        crate::agent::profiles::turns::claude::capture_exclusive(
                            &mut spec, &plan, root,
                        )?
                    }
                    Observation::Other(source, root) => {
                        crate::agent::profiles::turns::isolated::capture(&mut spec, source, root)?
                    }
                });
            }
            #[cfg(test)]
            if let Some(capture) = agent.turn_launch.as_ref().filter(|_| turn_claim.is_none()) {
                turn_claim = Some(capture(&mut spec, &plan)?);
            }
        }
        #[cfg(feature = "turns")]
        #[cfg(unix)]
        let reserved_claim = turn_claim.as_ref();
        #[cfg(feature = "turns")]
        let admit = exclusive.map(|observation| {
            move || {
                let guard = observation.root().admit_spawn()?;
                #[cfg(unix)]
                if let Some(claim) = reserved_claim {
                    if claim.source.is_some() {
                        crate::agent::profiles::turns::isolated::check_empty(claim)?;
                    }
                }
                Ok(guard)
            }
        });
        #[cfg(not(feature = "turns"))]
        let admit = None::<fn() -> Result<()>>;
        #[cfg(feature = "turns")]
        let ambient = (
            std::path::absolute(&spec.cwd).unwrap_or_else(|_| spec.cwd.clone()),
            spec.env.clone(),
        );
        #[cfg(feature = "turns")]
        let mut spawned_at = None;
        let (term, events, watch) = Terminal::spawn_watched(spec, admit, || {
            #[cfg(all(unix, any(test, feature = "turns")))]
            if let Some(writer) = turn_claim.as_ref().and_then(|claim| claim.writer.as_ref()) {
                writer.begin_spawn();
            }
            #[cfg(feature = "turns")]
            {
                spawned_at = Some(std::time::SystemTime::now());
            }
        })?;
        // Wake notifications coalesce; the monitor always reads the current state.
        let (monitor_tx, monitor_rx) = bounded(1);
        let cfg = Config {
            id: term.id(),
            profile_id,
            profile: agent.profile,
            launch_line,
            has_model_choice: agent.model.is_some(),
            reset_command,
            shell,
            trust: agent.trust,
            timing: agent.timing.clamped(),
            limits: agent.limits,
            foreground_policy: agent.foreground_policy,
            trace,
            identity,
        };
        let has_profile = cfg.profile.is_some();
        let launches = cfg.launch_line.is_some();
        let ctl = Arc::new(Controller::new(cfg, term.handle(), monitor_tx));
        #[cfg(all(unix, any(test, feature = "turns")))]
        let turns = turn_claim.map(|claim| {
            if let Some(writer) = claim.writer.as_ref().filter(|_| direct) {
                writer.spawned(&term);
            }
            crate::agent::turns::Slot::new(claim, &ctl)
        });
        if direct && has_profile {
            // The child is the agent: armed from its first output on.
            ctl.update_quietly(|st, now| {
                st.trace("direct agent: startup gate armed");
                st.program = AgentProgram::Session;
                st.launch(now);
            });
        }
        if launches {
            // The agent is told from a program the user starts by the lines they submit.
            ctl.term().count_shell_lines();
        }
        #[cfg(feature = "turns")]
        let ambient = Arc::new(crate::agent::turns::ambient::Base {
            cwd: ambient.0,
            env: ambient.1,
            direct,
            child: term.pid(),
            spawned_at: spawned_at.expect("successful spawn ran its pre-spawn hook"),
            endpoint,
        });
        let agent_term = AgentTerminal {
            term,
            ctl,
            #[cfg(all(unix, any(test, feature = "turns")))]
            turns,
            #[cfg(feature = "turns")]
            ambient,
            queueing: Mutex::new(()),
            #[cfg(feature = "tools")]
            _tools: tool_attachment,
        };
        // On an error `agent_term` drops: the controller is disposed, the session torn down.
        drop(monitor::spawn(
            Arc::clone(&agent_term.ctl),
            watch,
            monitor_rx,
        )?);
        drop(controller::spawn(Arc::clone(&agent_term.ctl))?);
        Ok((agent_term, events))
    }
}
