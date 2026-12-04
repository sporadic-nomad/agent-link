//! Install and sign-in probes for agent CLIs — what an agent picker shows. For each
//! [`AgentProfile`], [`probe_agents`] answers two separate questions ([`ProbeResult`]): is the
//! CLI installed (a launcher answers `--version` with exit 0), and is it signed in (the
//! profile's [`login_check`](AgentProfile::login_check), read by [`classify_login`]).
//!
//! **Sign-in is three-way; unknown is never "signed out".** `Some(false)` only when the check
//! exited non-zero with its signed-out marker in the output
//! ([`LoginCheck`](crate::agent::LoginCheck) has the verification table). No check, a CLI
//! that is not installed, a timeout, a spawn failure, an unsupported subcommand or a reworded
//! message all read `None`: "assume fine".
//!
//! **One instance**: [`probe_profile_detailed`] checks a [`ProbeTarget`] instead: the
//! program that a lookup found, and one instance's environment, which startup files can't
//! change. The context and process notes below are about the grouped checks, except for
//! the output limits and null stdin. Its own docs describe the differences.
//!
//! **Sign-in types**: reports can have a fixed [`SignInMethod`]. No login output is kept.
//!
//! **Models**: with the `probe-models` feature, `probe_models` asks a target's agent which
//! models it offers, without sending a prompt. It has its own docs, limits and errors.
//!
//! **Context**: the entire [`EnvPolicy`] is applied, including configured values and
//! `inherit: false`. Unix defaults to the interactive login shell; its startup files
//! may override environment, cwd or launcher resolution. [`probe_agents_detailed`]
//! exposes this limitation and accepts [`ProbeOptions`] for direct resolution and an
//! explicit cwd. Windows resolves directly (including `.cmd` shims). The login shell never
//! gets an inherited `SHELLOPTS`, unless the policy sets it: with `xtrace`, Bash would print
//! what its startup files run, values included, into the version output. Direct mode
//! passes it on.
//!
//! **Bounds**: each command has a timeout and retains at most 8 KiB per output stream,
//! draining excess bytes. Truncated/invalid UTF-8 login output is inconclusive. Commands
//! have null stdin, Unix runs in a new session and Windows suppresses console windows.
//! On Unix, teardown signals the owned process group even if the direct child has
//! exited. Descendants that move to another process group or session can survive.
//! On Windows, teardown attempts best-effort tree cleanup with `taskkill` and skips it
//! when the direct child's exit is already confirmed. A descendant can survive and
//! keep output pipes open until the timeout. Capture closes its pipes when it returns.
//! Probes are synchronous and run one worker per supplied profile.
//!
//! **Logging**: every outcome, prefixed `[probe-agents]` (see [`probe_agents`]).
//!
//! ```no_run
//! use agent_link::agent::{profiles, Timing};
//! use agent_link::env::EnvPolicy;
//! use agent_link::probe::probe_agents;
//!
//! // The spawns' `PATH` and the keys the host keeps from its children.
//! let mut env = EnvPolicy::default();
//! env.remove("SECRET_TOKEN");
//! // Blocks for seconds: call it on a worker thread, never on a UI thread.
//! let results = probe_agents(&profiles::builtin(), &env, Timing::default().probe_timeout);
//! for (id, probe) in &results {
//!     // `signed_in: None` is unknown ("assume fine"), never "signed out".
//!     println!("{id}: installed={} signed_in={:?}", probe.installed, probe.signed_in);
//! }
//! ```

mod login;
#[cfg(feature = "probe-models")]
mod models;
mod report;
mod run;
mod sign_in;
mod target;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub use login::classify_login;
#[cfg(feature = "probe-models")]
pub use models::{
    ModelInfo, ModelList, ModelProbeError, ModelProbeOptions, ModelSource, probe_models,
};
pub use report::*;
pub use target::ProbeTarget;

use self::run::Probe;
use crate::agent::AgentProfile;
pub use crate::agent::SignInMethod;
use crate::env::EnvPolicy;
use crate::screen::catch_panic;

/// One profile's answer: two facts, deliberately not folded into one — offering "Install"
/// for a CLI that is installed but signed out sends the user to reinstall it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProbeResult {
    /// A launcher answered `--version` with exit 0. `false` means no successful
    /// check, not proof that the CLI is absent. Use [`ProbeReport::readiness`]
    /// and diagnostics to distinguish missing launchers from untested contexts.
    pub installed: bool,
    /// `Some(true)` signed in, `Some(false)` signed out — only when the profile's own check
    /// said so. `None` is unknown (no check, not installed, an inconclusive run): treat it as
    /// "assume fine", never as signed out.
    pub signed_in: Option<bool>,
}

/// Convenience projection of [`probe_agents_detailed`] using login-shell defaults.
/// Blocks until all probes finish. Timeout is per command (capped at one day), plus
/// up to two seconds to reap on Unix; Windows taskkill can add time. Launchers run
/// sequentially per profile; Unix tries until one succeeds, Windows stops at the first
/// resolved launcher. Duplicate IDs keep the later profile's answer.
///
/// The full environment policy now applies (including config directories and clearing
/// inheritance). Shell startup files can override it. Use detailed direct mode when
/// matching a direct spawn. Sign-in stays unknown for absent/failed/inconclusive checks.
/// A panicking profile or unavailable worker maps to the historical default result;
/// detailed reports preserve those failures. An unreadable host working directory also
/// maps to the default result; detailed reports retain `Untested` readiness and
/// [`ContextDiagnostic::WorkingDirectoryUnavailable`]. Panicking `id()` callbacks are skipped.
/// Logs use `[probe-agents]`; version/login payloads and environment values are not logged.
pub fn probe_agents(
    profiles: &[Arc<dyn AgentProfile>],
    env: &EnvPolicy,
    timeout: Duration,
) -> HashMap<String, ProbeResult> {
    let options = ProbeOptions {
        timeout,
        ..ProbeOptions::default()
    };
    probe_agents_detailed(profiles, env, &options)
        .into_iter()
        .map(|(id, report)| (id, report.result))
        .collect()
}

/// Probe installation and sign-in with explicit context and operation-scoped evidence.
/// See [`probe_agents`] for blocking, launcher fallback and duplicate-ID behavior.
/// The result records version output, platform, profile revision, command outcomes and
/// context caveats. It does not negotiate a protocol, run a model turn, or reject versions
/// outside a tested range. No login payload or environment value is retained.
///
/// ```no_run
/// use agent_link::{agent::profiles, env::EnvPolicy, probe::*};
/// let mut options = ProbeOptions::default();
/// options.mode = ProbeMode::Direct;
/// options.cwd = Some("/path/to/project".into());
/// let reports = probe_agents_detailed(&profiles::builtin(), &EnvPolicy::default(), &options);
/// for (id, report) in reports {
///     println!("{id}: {:?}, signed in {:?}", report.readiness, report.result.signed_in);
/// }
/// ```
pub fn probe_agents_detailed(
    profiles: &[Arc<dyn AgentProfile>],
    env: &EnvPolicy,
    options: &ProbeOptions,
) -> HashMap<String, ProbeReport> {
    let probe = Arc::new(Probe::with_options(env, options));
    let threads: Vec<_> = profiles
        .iter()
        .filter_map(|profile| {
            let id = catch_panic(|| profile.id().to_string())
                .inspect_err(|_| {
                    log::warn!("[probe-agents] a profile's id() panicked ⇒ skipped");
                })
                .ok()?;
            let (worker, profile) = (Arc::clone(&probe), Arc::clone(profile));
            let thread = std::thread::Builder::new()
                .name("agent-link-probe".into())
                .spawn(move || catch_panic(|| worker.profile(profile.as_ref())));
            Some((id, thread))
        })
        .collect();
    let mut results = HashMap::with_capacity(threads.len());
    for (id, thread) in threads {
        let answer = match thread {
            Ok(handle) => handle
                .join()
                .ok()
                .and_then(Result::ok)
                .ok_or(ContextDiagnostic::ProfilePanicked),
            Err(_) => Err(ContextDiagnostic::WorkerUnavailable),
        };
        let report = answer
            .unwrap_or_else(|diagnostic| failed_report(probe.grouped_report(), &id, diagnostic));
        results.insert(id, report);
    }
    results
}

fn failed_report(mut report: ProbeReport, id: &str, diagnostic: ContextDiagnostic) -> ProbeReport {
    log::warn!("[probe-agents] {id}: {diagnostic:?} ⇒ reported as not installed");
    // A later callback (such as login_check) can panic after version ran.
    // Do not claim that the runtime was never tested in that case.
    if diagnostic == ContextDiagnostic::ProfilePanicked {
        report.readiness = RuntimeReadiness::Unknown;
    }
    report.diagnostics.push(diagnostic);
    report
}

/// Checks one instance: the program that a lookup found, with the instance's environment.
/// It never searches for a program. Both checks use the same path, which is in
/// [`ProbeObservation::executable`], and the same final environment.
///
/// - **Missing:** readiness is [`RuntimeReadiness::Missing`] only if the lookup returned
///   [`ProgramError::NotFound`](crate::program::ProgramError::NotFound), on every platform.
///   For any other error, it's [`RuntimeReadiness::Unknown`]. Either way, nothing runs, and
///   [`ProbeReport::lookup_error`] has the error. If the program can't start, or the final
///   step fails, readiness is `Unknown` too.
/// - **Environment:** a Unix login shell runs the target's checks with a
///   [`FinalEnv`](crate::final_env::FinalEnv), so startup files can't change the program,
///   `PATH` or anything that the target sets or removes. [`ProbeMode::Direct`], and
///   Windows, set the same values directly. If a name can't be used, the outcome is
///   [`ProbeOutcome::InvalidEnvironment`] and nothing starts.
/// - **Sign-in:** as in the grouped checks, only an exit code of 0 means signed in, and only
///   the profile's signed-out text with another exit code means signed out. Here, that text
///   doesn't count if the version check printed it too. Startup files print before both
///   checks, and a message such as "not logged into any GitHub hosts" can match. Text that
///   they print only before the login check can still be mistaken for its answer.
///   [`ProbeReport::sign_in_method`] gives the type, if it's known. **No login output is
///   kept.** [`ProbeOptions::version_only`] skips this check.
/// - **Limits:** each check has its own timeout and keeps at most 8 KiB of each output
///   stream. It doesn't run the profile's launchers.
///
/// Blocks the calling thread until both checks finish. Each takes up to the timeout, plus up
/// to two seconds to clean up (Windows can take longer). On Unix, the process group is
/// always killed at the end. **A process that moved to another group or session isn't.**
/// Neither kind blocks the check. If one keeps the output open after the program exits, the
/// check waits up to 0.7 seconds for more output, but never past the timeout. Output that a
/// process such as `tee` passes on more slowly can be lost, including part of a version.
/// On Windows, the output must close first. If a profile method panics, the report has
/// [`ContextDiagnostic::ProfilePanicked`].
///
/// ```no_run
/// use agent_link::agent::ProfileRegistry;
/// use agent_link::env::EnvPolicy;
/// use agent_link::probe::{ProbeOptions, ProbeTarget, probe_profile_detailed};
/// use agent_link::program::{ProgramOptions, find_program};
///
/// let profile = ProfileRegistry::builtin().get("claude").expect("a built-in profile");
/// let mut env = EnvPolicy::default();
/// env.set("CLAUDE_CONFIG_DIR", "/path/to/account");
/// // Use the same shell and working folder for the lookup and the check.
/// let found = find_program(profile.launchers(), &env, &ProgramOptions::default());
/// let target = ProbeTarget::new(found, env)
///     .without_inherited(profile.api_key_env())
///     .without_inherited(profile.login_storage_env());
/// let report = probe_profile_detailed(&*profile, &target, &ProbeOptions::default());
/// println!("{:?}: {:?}", report.readiness, report.sign_in_method);
/// ```
pub fn probe_profile_detailed(
    profile: &dyn AgentProfile,
    target: &ProbeTarget,
    options: &ProbeOptions,
) -> ProbeReport {
    let mut report = probe_profile_guarded(profile, target, options, |_| true);
    // Keep this API's original trimmed output contract. Guarded consumers match whole lines.
    report.version_output = report.version_output.map(|text| text.trim().to_owned());
    report
}

/// Like [`probe_profile_detailed`], but calls `allow_login` with the completed version
/// observation before starting the separate login-status process. Version output retains
/// the original line boundaries and surrounding whitespace for whole-line matching. Returning false keeps
/// the version result and skips login. The callback must never log raw version output.
pub fn probe_profile_guarded(
    profile: &dyn AgentProfile,
    target: &ProbeTarget,
    options: &ProbeOptions,
    allow_login: impl FnOnce(&ProbeReport) -> bool,
) -> ProbeReport {
    let probe = Probe::with_options(&target.env, options);
    catch_panic(|| probe.target(profile, target, allow_login)).unwrap_or_else(|_| {
        let id = catch_panic(|| profile.id().to_string()).unwrap_or_default();
        failed_report(
            probe.empty_report(),
            &id,
            ContextDiagnostic::ProfilePanicked,
        )
    })
}

#[cfg(all(test, unix))]
fn probe_agents_in(
    profiles: &[Arc<dyn AgentProfile>],
    env: &EnvPolicy,
    timeout: Duration,
    shell: Option<&str>,
) -> HashMap<String, ProbeResult> {
    let options = ProbeOptions {
        timeout,
        shell: shell.map(str::to_owned),
        ..ProbeOptions::default()
    };
    probe_agents_detailed(profiles, env, &options)
        .into_iter()
        .map(|(id, report)| (id, report.result))
        .collect()
}
