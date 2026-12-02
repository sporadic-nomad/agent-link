//! Shared version/login runner. Observations retain outcomes, never login payloads.
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(any(all(test, unix), feature = "probe-models"))]
use std::time::Duration;

use super::login::{classify_login, describe_login, has_signed_out_marker};
use super::sign_in::sign_in_method;
use super::*;
use crate::agent::{AgentProfile, LoginCheck, Timing};
use crate::env::EnvPolicy;
use crate::error::Error;
use crate::final_env::FinalEnv;
use crate::proc::capture::{Captured, capture};
use crate::program::ProgramError;

/// How much of each output stream a probe keeps.
const STREAM_LIMIT: usize = 8 * 1024;

/// What a command printed. Login output is dropped as soon as it has been read. There's no
/// `Debug`, so nothing can print it by accident.
pub(super) struct Output {
    pub(super) stdout: String,
    pub(super) stderr: String,
}

impl Output {
    /// If the output was cut short, each stream ends with its last whole line. The rest
    /// could be the start of a longer line, such as part of a version.
    fn new(captured: &Captured) -> Self {
        let text = |bytes: &[u8]| {
            let whole = match captured.cut_short {
                true => bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |i| i + 1),
                false => bytes.len(),
            };
            let mut s = String::from_utf8_lossy(&bytes[..whole]).into_owned();
            let mut end = s.len().min(STREAM_LIMIT);
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
            s
        };
        Self {
            stdout: text(&captured.stdout.bytes),
            stderr: text(&captured.stderr.bytes),
        }
    }

    fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    /// For [`ProbeReport::version_output`].
    fn version(&self) -> Option<String> {
        let text = self.combined().trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

/// What both of a target's checks run, so that they can't differ.
struct TargetLaunch<'a> {
    program: &'a Path,
    env: EnvPolicy,
    final_env: FinalEnv,
}

pub(super) struct Probe {
    env: EnvPolicy,
    path: Option<OsString>,
    options: ProbeOptions,
    cwd: Option<PathBuf>,
    shell: Option<String>,
}

impl Probe {
    #[cfg(all(test, unix))]
    pub(super) fn new(env: &EnvPolicy, timeout: Duration, shell: Option<&str>) -> Self {
        let options = ProbeOptions {
            timeout,
            shell: shell.map(str::to_owned),
            ..ProbeOptions::default()
        };
        Self::with_options(env, &options)
    }

    pub(super) fn with_options(env: &EnvPolicy, options: &ProbeOptions) -> Self {
        let mut options = options.clone();
        options.timeout = options.timeout.min(Timing::MAX_WAIT);
        let cwd = match &options.cwd {
            Some(path) if path.is_absolute() => Some(path.clone()),
            other => std::env::current_dir()
                .ok()
                .map(|base| other.as_ref().map_or(base.clone(), |p| base.join(p))),
        };
        #[cfg(unix)]
        let shell = (options.mode == ProbeMode::LoginShell).then(|| {
            options
                .shell
                .clone()
                .unwrap_or_else(crate::shell::login_shell)
        });
        #[cfg(not(unix))]
        let shell = None;
        Self {
            env: env.clone(),
            path: child_path(env),
            options,
            cwd,
            shell,
        }
    }

    pub(super) fn empty_report(&self) -> ProbeReport {
        let mut diagnostics = Vec::new();
        if self.shell.is_some() {
            diagnostics.push(ContextDiagnostic::ShellMayOverrideContext);
        }
        if self.cwd.is_none() {
            diagnostics.push(ContextDiagnostic::WorkingDirectoryUnavailable);
        }
        ProbeReport {
            result: ProbeResult::default(),
            sign_in_method: SignInMethod::Unknown,
            lookup_error: None,
            readiness: RuntimeReadiness::Untested,
            compatibility: Default::default(),
            platform: (std::env::consts::OS, std::env::consts::ARCH),
            mode: if self.shell.is_some() {
                ProbeMode::LoginShell
            } else {
                ProbeMode::Direct
            },
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            version_output: None,
            observations: Vec::new(),
            diagnostics,
        }
    }

    /// For the grouped checks, which search for programs with this process's `PATHEXT`.
    /// A target's program was found before the check, which never searches.
    pub(super) fn grouped_report(&self) -> ProbeReport {
        #[allow(unused_mut)]
        let mut report = self.empty_report();
        #[cfg(windows)]
        report.diagnostics.push(ContextDiagnostic::HostPathExt);
        report
    }

    pub(super) fn profile(&self, profile: &dyn AgentProfile) -> ProbeReport {
        let mut report = self.grouped_report();
        report.compatibility = profile.compatibility();
        if self.cwd.is_none() {
            return report;
        }
        let id = profile.id();
        let bins = profile.launchers();
        if bins.is_empty() {
            log::warn!("[probe-agents] {id}: no launcher names configured ⇒ unavailable");
            report.readiness = RuntimeReadiness::Unsupported;
            return report;
        }
        let env = self.profile_env(profile);
        for &bin in bins {
            let executable = if self.shell.is_none() {
                self.resolve(bin)
            } else {
                None
            };
            let (observation, output) = self.observe(
                &env,
                bin,
                executable.as_deref(),
                &["--version"],
                ProbeOperation::Version,
            );
            let success = matches!(
                observation.outcome,
                ProbeOutcome::Exited { success: true, .. }
            );
            let ran = !matches!(observation.outcome, ProbeOutcome::NotFound);
            let shown = self.shown(bin, executable.as_deref(), &["--version"]);
            if success {
                log::info!("[probe-agents] {id}: `{shown}` exited 0");
            } else if matches!(observation.outcome, ProbeOutcome::Exited { .. }) {
                log::info!("[probe-agents] {id}: `{shown}` exited non-zero; trying next launcher");
            }
            report.observations.push(observation);
            if success {
                report.result.installed = true;
                report.readiness = RuntimeReadiness::Available;
                report.version_output = output.and_then(|output| output.version());
                if let Some(check) = self.login_check(profile) {
                    let (observation, output) = self.observe(
                        &env,
                        bin,
                        executable.as_deref(),
                        check.args,
                        ProbeOperation::LoginStatus,
                    );
                    let shown = self.shown(bin, executable.as_deref(), check.args);
                    let login = (observation, output);
                    read_login(profile, &check, &shown, login, None, &mut report);
                }
                return report;
            }
            // Preserve Windows' first-resolved-launcher policy. Unix tries all names.
            #[cfg(windows)]
            if ran {
                break;
            }
            #[cfg(not(windows))]
            let _ = ran;
        }
        report.readiness = if report
            .observations
            .iter()
            .all(|o| o.outcome == ProbeOutcome::NotFound)
        {
            RuntimeReadiness::Missing
        } else {
            RuntimeReadiness::Unknown
        };
        log::info!("[probe-agents] {id}: no launcher among {bins:?} succeeded ⇒ unavailable");
        report
    }

    /// Checks `target`'s program. `self` must have its environment.
    pub(super) fn target(
        &self,
        profile: &dyn AgentProfile,
        target: &ProbeTarget,
        allow_login: impl FnOnce(&ProbeReport) -> bool,
    ) -> ProbeReport {
        let mut report = self.empty_report();
        report.compatibility = profile.compatibility();
        let id = profile.id();
        let found = match &target.program {
            Ok(found) => found,
            Err(error) => {
                report.readiness = match error {
                    ProgramError::NotFound => RuntimeReadiness::Missing,
                    _ => RuntimeReadiness::Unknown,
                };
                let readiness = report.readiness;
                log::info!("[probe-agents] {id}: the lookup found no program ⇒ {readiness:?}");
                report.lookup_error = Some(error.clone());
                return report;
            }
        };
        if self.cwd.is_none() {
            return report;
        }
        #[allow(unused_mut)]
        let mut final_env = target.final_env(found);
        #[cfg(unix)]
        if self.shell.is_some() {
            final_env.exec_failure_marker = Some(format!(
                "agent-link-exec-{}",
                crate::agent::launch::random_word()
            ));
        }
        let launch = TargetLaunch {
            program: &found.program,
            env: self.profile_env(profile),
            final_env,
        };
        let args = &["--version"];
        let (observation, version) = self.observe_target(&launch, args, ProbeOperation::Version);
        let success = matches!(
            observation.outcome,
            ProbeOutcome::Exited { success: true, .. }
        );
        report.observations.push(observation);
        let shown = launch.shown(args);
        if !success {
            log::info!("[probe-agents] {id}: `{shown}` did not succeed ⇒ unavailable");
            report.readiness = RuntimeReadiness::Unknown;
            return report;
        }
        log::info!("[probe-agents] {id}: `{shown}` exited 0");
        report.result.installed = true;
        report.readiness = RuntimeReadiness::Available;
        // Preserve line boundaries and spaces so a whole-line parser cannot accept a
        // padded or partial line as a release.
        report.version_output = version.as_ref().and_then(|o| {
            let combined = o.combined();
            (!combined.trim().is_empty()).then_some(combined)
        });
        if let Some(check) = self.login_check(profile).filter(|_| allow_login(&report)) {
            let login = self.observe_target(&launch, check.args, ProbeOperation::LoginStatus);
            let shown = launch.shown(check.args);
            read_login(
                profile,
                &check,
                &shown,
                login,
                version.as_ref(),
                &mut report,
            );
        }
        report
    }

    /// Runs one of a target's checks, with the final environment.
    fn observe_target(
        &self,
        launch: &TargetLaunch<'_>,
        args: &[&str],
        operation: ProbeOperation,
    ) -> (ProbeObservation, Option<Output>) {
        let mut observation = ProbeObservation {
            operation,
            launcher: launch.program.to_string_lossy().into_owned(),
            executable: Some(launch.program.to_path_buf()),
            outcome: ProbeOutcome::InvalidCommand,
            start_failed: false,
            output_truncated: false,
            output_lossy: false,
            output_cut_short: false,
        };
        let command = launch.final_env.command(
            self.shell.as_deref(),
            launch.program,
            args.iter().copied(),
            &launch.env,
        );
        let mut command = match command {
            Ok(command) => command,
            Err(error) => {
                if let Error::EnvName(error) = error {
                    observation.outcome = ProbeOutcome::InvalidEnvironment(error);
                }
                return (observation, None);
            }
        };
        command.stdin(Stdio::null());
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        let (started, captured) =
            crate::proc::capture::observe_spawn(command, self.options.timeout, STREAM_LIMIT);
        let (mut observation, output) = self.record(observation, &launch.shown(args), captured);
        observation.start_failed = self.shell.is_none() && !started;
        #[cfg(unix)]
        if let Some(marker) = &launch.final_env.exec_failure_marker {
            observation.start_failed = matches!(
                observation.outcome,
                ProbeOutcome::Exited { success: false, .. }
            ) && output
                .as_ref()
                .is_some_and(|o| o.stderr.lines().any(|line| line == marker));
        }
        (observation, output)
    }

    /// Nothing for a version-only check, which never calls the profile for it either.
    fn login_check(&self, profile: &dyn AgentProfile) -> Option<LoginCheck> {
        if self.options.version_only {
            return None;
        }
        profile.login_check()
    }

    fn resolve(&self, bin: &str) -> Option<PathBuf> {
        let cwd = self.cwd.as_ref()?;
        let bin_path = Path::new(bin);
        if bin_path.is_absolute() || bin_path.components().count() > 1 {
            return crate::resolve::find_bin_in(std::slice::from_ref(cwd), &[bin]);
        }
        let dirs: Vec<_> = std::env::split_paths(self.path.as_ref()?)
            // Match the Windows RPC resolver: empty entries must not implicitly
            // search a possibly untrusted workspace. Unix direct mode retains
            // the shell convention that an empty PATH entry denotes cwd.
            .filter(|dir| !cfg!(windows) || !dir.as_os_str().is_empty())
            .map(|dir| {
                if dir.is_absolute() {
                    dir
                } else {
                    cwd.join(dir)
                }
            })
            .collect();
        crate::resolve::find_bin_in(&dirs, &[bin])
    }

    fn profile_env(&self, profile: &dyn AgentProfile) -> EnvPolicy {
        with_no_update_env(&self.env, profile)
    }

    fn command(&self, env: &EnvPolicy, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.stdin(Stdio::null());
        env.apply(&mut cmd);
        match &self.path {
            Some(path) => {
                cmd.env("PATH", path);
            }
            None => {
                cmd.env_remove("PATH");
            }
        }
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }

    /// `line` run by the login shell. An inherited `SHELLOPTS` is removed, unless `env` sets
    /// it: with `xtrace`, Bash would print what startup files run, values included, and the
    /// version output keeps that. A startup file can still export one.
    fn in_login_shell(&self, env: &EnvPolicy, shell: &str, line: &str) -> Command {
        let (program, args) = crate::shell::login_shell_argv(shell, line);
        let mut cmd = self.command(env, program);
        cmd.args(args);
        #[cfg(unix)]
        crate::agent::launch::remove_shell_options(&mut cmd, env);
        cmd
    }

    fn shown(&self, bin: &str, executable: Option<&Path>, args: &[&str]) -> String {
        if let Some(shell) = &self.shell {
            return crate::agent::launch::login_shell_command(
                shell,
                std::iter::once(bin).chain(args.iter().copied()),
            )
            .unwrap_or_else(|_| "[invalid command]".into());
        }
        format!(
            "{} {}",
            executable.unwrap_or_else(|| Path::new(bin)).display(),
            args.join(" ")
        )
    }

    fn observe(
        &self,
        env: &EnvPolicy,
        bin: &str,
        executable: Option<&Path>,
        args: &[&str],
        operation: ProbeOperation,
    ) -> (ProbeObservation, Option<Output>) {
        let mut observation = ProbeObservation {
            operation,
            launcher: bin.into(),
            executable: executable.map(Path::to_path_buf),
            outcome: ProbeOutcome::NotFound,
            start_failed: false,
            output_truncated: false,
            output_lossy: false,
            output_cut_short: false,
        };
        let cmd = if let Some(shell) = &self.shell {
            let Ok(line) = crate::agent::launch::login_shell_command(
                shell,
                std::iter::once(bin).chain(args.iter().copied()),
            ) else {
                observation.outcome = ProbeOutcome::InvalidCommand;
                return (observation, None);
            };
            self.in_login_shell(env, shell, &line)
        } else if let Some(path) = executable {
            let mut cmd = self.command(env, path);
            cmd.args(args);
            cmd
        } else {
            return (observation, None);
        };
        let shown = self.shown(bin, executable, args);
        let captured = capture(cmd, self.options.timeout, STREAM_LIMIT);
        self.record(observation, &shown, captured)
    }

    /// Adds a command's result to `observation`. There's only output if it finished.
    fn record(
        &self,
        mut observation: ProbeObservation,
        shown: &str,
        captured: io::Result<Option<Captured>>,
    ) -> (ProbeObservation, Option<Output>) {
        match captured {
            Ok(Some(output)) => {
                observation.outcome = ProbeOutcome::Exited {
                    success: output.code == Some(0),
                    code: output.code,
                };
                observation.output_truncated = output.stdout.truncated || output.stderr.truncated;
                observation.output_lossy = std::str::from_utf8(&output.stdout.bytes).is_err()
                    || std::str::from_utf8(&output.stderr.bytes).is_err();
                observation.output_cut_short = output.cut_short;
                (observation, Some(Output::new(&output)))
            }
            Ok(None) => {
                log::warn!(
                    "[probe-agents] `{shown}` timed out after {:?}, killed",
                    self.options.timeout
                );
                observation.outcome = ProbeOutcome::TimedOut;
                (observation, None)
            }
            Err(e) => {
                log::warn!("[probe-agents] could not run `{shown}`: {:?}", e.kind());
                observation.outcome = ProbeOutcome::IoError(e.kind());
                (observation, None)
            }
        }
    }

    /// What a grouped check runs, with `command` as the line.
    #[cfg(all(test, unix))]
    pub(super) fn shell_command_for(&self, command: &str) -> Command {
        self.in_login_shell(&self.env, self.shell.as_deref().unwrap(), command)
    }
    #[cfg(all(test, unix))]
    pub(super) fn run(&self, command: &str) -> Option<(bool, String)> {
        let cmd = self.shell_command_for(command);
        let output = capture(cmd, self.options.timeout, STREAM_LIMIT).ok()??;
        Some((output.code == Some(0), Output::new(&output).combined()))
    }
}

impl TargetLaunch<'_> {
    /// For logs. Never the final step's command line.
    fn shown(&self, args: &[&str]) -> String {
        format!("{} {}", self.program.display(), args.join(" "))
    }
}

/// The host's policy, plus the variables that turn off `profile`'s updates. One that the
/// policy already sets or removes doesn't change. Model lookups use it too.
pub(super) fn with_no_update_env(env: &EnvPolicy, profile: &dyn AgentProfile) -> EnvPolicy {
    let mut env = env.clone();
    for (name, value) in profile.no_update_env() {
        if !env.sets(OsStr::new(name)) {
            env.set(name, value);
        }
    }
    env
}

/// Like the program lookup, this doesn't wait for a process that a startup file or the CLI
/// left running. Otherwise, a program that the lookup found could never be checked. The
/// capture says if it stopped reading early. [`Output::new`] then drops a last line that
/// has no ending, and a model lookup refuses one. Windows has only [`capture`].
#[cfg(feature = "probe-models")]
pub(super) fn capture_target(
    command: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<Option<Captured>> {
    #[cfg(unix)]
    return crate::proc::capture::capture_until_exit(command, timeout, limit);
    #[cfg(not(unix))]
    capture(command, timeout, limit)
}

/// Adds a login check's answer to `report`, and drops its output. `version` is a target's
/// version output. If it has the signed-out text too, startup files printed it, so it isn't
/// an answer.
fn read_login(
    profile: &dyn AgentProfile,
    check: &LoginCheck,
    shown: &str,
    (observation, output): (ProbeObservation, Option<Output>),
    version: Option<&Output>,
    report: &mut ProbeReport,
) {
    let markers = profile.sign_in_markers();
    let is_whole = !observation.output_truncated && !observation.output_lossy;
    if let (ProbeOutcome::Exited { success, .. }, Some(output), true) =
        (&observation.outcome, output, is_whole)
    {
        let printed_before = version.is_some_and(|v| has_signed_out_marker(check, &v.combined()));
        report.result.signed_in = classify_login(check, Some((*success, output.combined())))
            .filter(|signed_in| *signed_in || !printed_before);
        if report.result.signed_in == Some(true) {
            report.sign_in_method = sign_in_method(markers, &output, version);
        }
    }
    let id = profile.id();
    let verdict = describe_login(report.result.signed_in);
    log::info!("[probe-agents] {id}: `{shown}` ⇒ {verdict}");
    report.observations.push(observation);
}

fn child_path(env: &EnvPolicy) -> Option<OsString> {
    let key = OsStr::new("PATH");
    (!env.path_prepend.is_empty()
        || env.sets(key)
        || (env.inherit && !env.removes(key) && std::env::var_os(key).is_some()))
    .then(|| env.effective_path())
}
