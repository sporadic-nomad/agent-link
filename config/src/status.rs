//! Explicit status and model work. Three synchronous workers share the two queues.
//! Settings revisions fence in-flight work. Model fingerprints survive appearance edits.
mod runner;
mod state;
mod work;
use crate::*;
use agent_link::probe::{ModelList, ModelProbeError, SignInMethod};
pub use runner::{CheckRunner, LookupFailure};
use serde::{Deserialize, Serialize};
use state::{Intent, Job, Kind, State, VersionJob, VersionWait};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// Outcome of testing the program, independent of the sign-in check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgramState {
    /// Version command completed successfully.
    Available,
    /// Program discovery positively identified a missing executable.
    Missing,
    /// The resolved executable could not be started.
    CannotStart,
    /// The shell, PATH, or other lookup context could not establish a path.
    LookupFailed,
    /// Failed, timed out or otherwise inconclusive version command.
    #[default]
    Unknown,
}

/// Redacted facts from the last status action. An unreadable version replaces the old one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CheckEvidence {
    /// Result of discovery and execution.
    pub program: ProgramState,
    /// Absolute executable for display to the operator. Debug omits paths.
    pub executable: Option<std::path::PathBuf>,
    /// Typed program-discovery diagnostic. Production strips free-form invalid-input text.
    pub lookup_error: Option<agent_link::program::ProgramError>,
    /// The driver's three-way sign-in result.
    pub signed_in: Option<bool>,
    /// Recognized sign-in method, if any.
    pub method: SignInMethod,
    /// Only the shared parser's version number.
    pub cli_version: Option<String>,
    /// The file that `cli_version` came from, if it stayed the same during the check. Pass
    /// both in [`LaunchStatus`]: an extra account and an OpenCode app session only launch
    /// this file.
    pub checked_program: Option<ProgramIdentity>,
    /// Current separation evidence, including unreadable versions.
    pub blocked: Option<AccountBlock>,
    /// Opaque digest of the canonical executable and stable launch context.
    pub program_key: Option<String>,
}

/// A version and the file that it came from, from one check. They're only used together.
#[derive(Clone, Default)]
struct Checked {
    version: Option<String>,
    program: Option<ProgramIdentity>,
}
impl Checked {
    fn of(evidence: &CheckEvidence) -> Self {
        Self {
            version: evidence.cli_version.clone(),
            program: evidence.checked_program.clone(),
        }
    }
}

impl std::fmt::Debug for CheckEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckEvidence")
            .field("program", &self.program)
            .field("signed_in", &self.signed_in)
            .field("method", &self.method)
            .field("cli_version", &self.cli_version)
            .field("blocked", &self.blocked)
            .finish_non_exhaustive()
    }
}

/// Value-free failures, including local admission and lifecycle errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CheckFailure {
    /// Settings are locked, unreadable, invalid for this action, or unavailable.
    #[error("the settings are unavailable for this check")]
    Settings,
    /// Missing, disabled or unregistered instance.
    #[error("the instance is unavailable")]
    Unavailable,
    /// The account directory is missing, linked or shared.
    #[error("the separate account folder is missing")]
    MissingFolder,
    /// A configured secret cannot be used.
    #[error(transparent)]
    Secret(SecretError),
    /// Version evidence blocks an extra account.
    #[error(transparent)]
    Account(AccountBlock),
    /// Fresh program discovery failed definitively.
    #[error("the program is missing")]
    MissingProgram,
    /// Fresh evidence identified a start failure.
    #[error("the program cannot start")]
    CannotStart,
    /// This extra account has no other configured credentials.
    #[error("the separate account is signed out")]
    SignedOut,
    /// The coordinator shut down.
    #[error("the check coordinator has stopped")]
    Stopped,
    /// A deadline expired.
    #[error("the check timed out")]
    Timeout,
    /// A worker could not start or its action panicked.
    #[error("the check worker failed")]
    Worker,
    /// The repository could not confirm the model cache operation.
    #[error("the model cache is unavailable")]
    Cache,
}

/// A status observation for this engine, or the failure that prevented it.
#[derive(Clone, Debug)]
pub struct CheckedStatus {
    /// Completion time on the host's monotonic clock.
    pub checked_at: Instant,
    /// Current program, account and sign-in evidence.
    pub result: Result<CheckEvidence, CheckFailure>,
    /// Use a saved model row only when it matches this digest.
    pub model_fingerprint: Option<String>,
    /// Fresh evidence that prevents ordinary launches. Sign-in itself can fix SignedOut.
    pub launch_block: Option<CheckFailure>,
    /// For display, what [`MissingFolder`](CheckFailure::MissingFolder) means here. It's
    /// looked up just after the failed check, so `None` can mean that it isn't known.
    pub folder_problem: Option<FolderProblem>,
}
impl CheckedStatus {
    fn needs_refresh(&self, now: Instant, checks_login: bool) -> bool {
        self.launch_block.is_some()
            || now.saturating_duration_since(self.checked_at) > Duration::from_secs(30)
            || self.result.as_ref().map_or(true, |e| {
                e.program != ProgramState::Available || (checks_login && e.signed_in.is_none())
            })
    }
}

/// One repository row, also for failed lookups. Cache writes never change the settings revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredModelCache {
    /// Digest of process inputs, exact executable and CLI version. Contains no settings text.
    pub fingerprint: String,
    /// Settings revision when this lookup completed.
    pub revision: u64,
    /// The bounded list or its value-free failure.
    pub result: Result<ModelList, ModelProbeError>,
}

/// A callback tells the host which snapshot to reload. It contains no settings or output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckChange {
    /// A current status check finished, including a failure. **This always means that one
    /// finished.** It also ends a shown lookup that the check cancelled.
    Status(InstanceId),
    /// The settings couldn't be read or were locked, which withdrew a check or lookup that
    /// [`observe`](StatusCoordinator::observe) had shown. Its result no longer counts.
    /// **It stays paused until one of the host's own calls reads the settings**, because
    /// the withdrawn run never restarts it. Such a read can restart it, so limit how often
    /// this notice leads to one. Otherwise, reads that keep failing can restart checks
    /// without a limit.
    Withdrawn(InstanceId),
    /// A current model result or cache failure became available.
    Models(InstanceId),
}

/// Single-use completion handle owned by the sign-in session. Dropping it starts nothing.
pub struct SignInTicket {
    owner: Weak<Shared>,
    id: InstanceId,
}

/// Per-engine pool. Construction starts idle threads only. Drop or shutdown cancels queued
/// work and wakes launch waiters. An already-running bounded action releases its worker on exit.
pub struct StatusCoordinator {
    shared: Arc<Shared>,
}
struct Shared {
    store: SettingsStore,
    runner: Arc<dyn CheckRunner>,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    notify: Box<dyn Fn(CheckChange) + Send + Sync>,
    state: Mutex<State>,
    changed: Condvar,
    // Order cache commits with local version/sign-in invalidation. Never run a process,
    // notification or clock callback under this gate or the queue mutex.
    publish: Mutex<()>,
}
impl StatusCoordinator {
    /// Create a production coordinator with the launch context for this host.
    ///
    /// On Unix, a context without a `shell` gets the process's
    /// [login shell](agent_link::shell::login_shell) here, once. Every check and lookup
    /// then runs that shell, and its saved model lists are only for engines that use the
    /// same one, because its startup files can give the agent other credentials.
    pub fn new(
        store: SettingsStore,
        mut context: LaunchContext,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
        notify: impl Fn(CheckChange) + Send + Sync + 'static,
    ) -> Result<Self, CheckFailure> {
        context.timeout = context.timeout.min(Duration::from_secs(8));
        // The cache key hashes this shell, so it must be the one that the probes run.
        #[cfg(unix)]
        if context.shell.is_none() {
            context.shell = Some(agent_link::shell::login_shell());
        }
        let runner = runner::ProductionRunner {
            store: store.clone(),
            context,
        };
        Self::with_runner(store, Arc::new(runner), clock, notify)
    }
    /// Substitute the action boundary for deterministic tests.
    pub fn with_runner(
        store: SettingsStore,
        runner: Arc<dyn CheckRunner>,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
        notify: impl Fn(CheckChange) + Send + Sync + 'static,
    ) -> Result<Self, CheckFailure> {
        let this = Self {
            shared: Arc::new(Shared {
                store,
                runner,
                now: Box::new(clock),
                notify: Box::new(notify),
                state: Mutex::default(),
                changed: Condvar::new(),
                publish: Mutex::new(()),
            }),
        };
        for _ in 0..3 {
            let shared = this.shared.clone();
            std::thread::Builder::new()
                .name("agent-check".into())
                .spawn(move || shared.worker())
                .map_err(|_| CheckFailure::Worker)?;
        }
        Ok(this)
    }
    /// Schedule every enabled instance once when the host starts background work.
    pub fn start(&self) -> Result<(), CheckFailure> {
        let _gate = self.shared.gate();
        let synced = self.shared.sync_under_gate();
        let mut state = self.shared.state();
        state.live()?;
        if synced.is_err() {
            if !state.started {
                for slot in state.slots.values_mut() {
                    slot.pending.get_or_insert_default().merge(Intent::auto());
                }
            }
            state.started = true;
            return synced;
        }
        if !state.started {
            state.started = true;
            for id in state.slots.keys().cloned().collect::<Vec<_>>() {
                state.request(&id, Intent::auto());
            }
            self.shared.changed.notify_all();
        }
        Ok(())
    }
    /// Observe the latest settings. Before activation this only establishes a baseline.
    pub fn settings_changed(&self) -> Result<(), CheckFailure> {
        self.shared.sync()
    }
    /// Explicitly refresh status and request new models, sharing any current lookup.
    pub fn refresh(&self, id: &InstanceId) -> Result<(), CheckFailure> {
        self.shared.sync()?;
        let mut state = self.shared.state();
        let slot = state.slot(id)?;
        let intent = Intent::manual(slot.models.as_ref().map(|m| m.serial));
        if let Some(lookup) = state.slots.get_mut(id).and_then(|s| s.models.as_mut()) {
            lookup.intent.merge(intent);
        }
        state.active = true;
        state.request(id, intent);
        self.shared.changed.notify_all();
        Ok(())
    }
    /// Refresh old, unknown and potentially blocking evidence. Returns as soon as status
    /// finishes, even when a model lookup is queued or running.
    pub fn before_launch(&self, id: &InstanceId) -> Result<CheckedStatus, CheckFailure> {
        let status = self.check_before_launch(id)?;
        match status.launch_block {
            Some(e) => Err(e),
            None => Ok(status),
        }
    }
    /// As for before_launch, but return the fresh block reason to callers such as sign-in.
    pub fn check_before_launch(&self, id: &InstanceId) -> Result<CheckedStatus, CheckFailure> {
        self.shared.sync()?;
        let now = (self.shared.now)();
        let mut state = self.shared.state();
        let slot = state.slot(id)?;
        if slot.check.is_none() {
            if let Some(status) = &slot.status {
                if !status.needs_refresh(now, slot.checks_login) {
                    return Ok(status.clone());
                }
            }
        }
        state.active = true;
        state.request(id, Intent::auto());
        self.shared.changed.notify_all();
        loop {
            let slot = state.slot(id)?;
            if slot.check.is_none() {
                return slot.status.clone().ok_or(CheckFailure::Unavailable);
            }
            state = self.shared.changed.wait(state).unwrap();
        }
    }
    /// Read per-engine evidence, reconciling any newly observed settings revision.
    pub fn status(&self, id: &InstanceId) -> Result<Option<CheckedStatus>, CheckFailure> {
        self.shared.sync()?;
        Ok(self.shared.state().slot(id)?.status.clone())
    }
    /// Read the settings and their current checks together, for
    /// [`SnapshotPublisher::publish`]. They always belong to the same revision. **This
    /// requests no checks, but it can restart some**, as
    /// [`settings_changed`](Self::settings_changed) does. That's if another engine changed
    /// the settings, or if this is the first successful read after they couldn't be read or
    /// were locked. That last case can recheck every enabled instance, even at the same
    /// revision. Repository calls can block.
    pub fn observe(&self) -> Result<ObservedSettings, ObserveError> {
        self.shared.observe()
    }
    /// Whether a current status request is queued or running. Reading this flag starts no work.
    pub fn checking(&self, id: &InstanceId) -> bool {
        self.shared
            .state()
            .slots
            .get(id)
            .is_some_and(|s| s.check.is_some())
    }
    /// Current model cache I/O error, cleared after the next successful cache operation.
    pub fn model_error(&self, id: &InstanceId) -> Option<CheckFailure> {
        self.shared.state().slots.get(id)?.model_error
    }
    /// Give an actual sign-in session one completion handle.
    pub fn sign_in(&self, id: &InstanceId) -> Result<SignInTicket, CheckFailure> {
        self.shared.sync()?;
        self.shared.state().slot(id)?;
        Ok(SignInTicket {
            owner: Arc::downgrade(&self.shared),
            id: id.clone(),
        })
    }
    /// Every exit requests newer status. A failed exit preserves outstanding lookup triggers.
    /// A settings read error pauses the recorded request until one of the host's own calls
    /// reads the settings. Publish a snapshot afterwards, so that a later
    /// [`Withdrawn`](CheckChange::Withdrawn) notice isn't left out.
    pub fn sign_in_exited(
        &self,
        ticket: SignInTicket,
        exit: Option<i32>,
    ) -> Result<(), CheckFailure> {
        if !ticket.owner.ptr_eq(&Arc::downgrade(&self.shared)) {
            return Err(CheckFailure::Unavailable);
        }
        let _gate = self.shared.gate();
        {
            let mut state = self.shared.state();
            state.live()?;
            if !state.slots.contains_key(&ticket.id) {
                return Err(CheckFailure::Unavailable);
            }
            state.active = true;
            let intent = if exit == Some(0) {
                Intent::sign_in()
            } else {
                Intent::default()
            };
            state.replace(&ticket.id, intent);
        }
        let synced = self.shared.sync_under_gate();
        self.shared.changed.notify_all();
        synced?;
        self.shared.state().slot(&ticket.id).map(|_| ())
    }
    /// How many new accounts' version checks wait for a slot. **This is only for this
    /// crate's tests**, to know that a request is queued.
    #[doc(hidden)]
    pub fn queued_new_accounts(&self) -> usize {
        self.shared.state().versions.len()
    }

    /// Checks the version of a driver's default program for a new account, in one of the
    /// three check slots, so that no more than three agent processes run. It goes before
    /// every queued check, because a person is waiting for it.
    ///
    /// It waits up to `wait` (real time) for a slot. **If none is free by then, it leaves
    /// the queue and returns [`Timeout`](CheckFailure::Timeout)**, so it never runs for a
    /// caller that has gone. A worker that takes the queue after that time drops it too.
    /// A check that has started always finishes, which can take about twice the context's
    /// timeout, so callers must allow for both. Each call is a new check with the
    /// [runner](CheckRunner::new_account_version), never an earlier result, and holds no
    /// settings lock. Shutdown wakes it with [`Stopped`](CheckFailure::Stopped), and a
    /// panicking runner gives [`Worker`](CheckFailure::Worker).
    pub fn new_account_version(
        &self,
        driver_id: &str,
        wait: Duration,
    ) -> Result<Option<String>, CheckFailure> {
        let deadline = Instant::now().checked_add(wait);
        let mut state = self.shared.state();
        state.live()?;
        let serial = state.next();
        state.versions.push_back(VersionJob {
            serial,
            driver_id: driver_id.into(),
            deadline,
        });
        state.version_waits.insert(serial, VersionWait::Queued);
        self.shared.changed.notify_all();
        loop {
            state.live()?;
            // Taken out only while the queue is locked, so no worker sees it missing.
            let waiting = match state.version_waits.remove(&serial) {
                // Shutdown cleared it.
                None => return Err(CheckFailure::Stopped),
                Some(VersionWait::Done(result)) => return result,
                Some(waiting) => waiting,
            };
            // Only the wait for a slot has a limit.
            let left = match waiting {
                VersionWait::Queued => {
                    deadline.map(|d| d.saturating_duration_since(Instant::now()))
                }
                _ => None,
            };
            if left.is_some_and(|left| left.is_zero()) {
                state.versions.retain(|job| job.serial != serial);
                self.shared.changed.notify_all();
                return Err(CheckFailure::Timeout);
            }
            state.version_waits.insert(serial, waiting);
            state = match left {
                Some(left) => self.shared.changed.wait_timeout(state, left).unwrap().0,
                None => self.shared.changed.wait(state).unwrap(),
            };
        }
    }
    /// Wait for queued actions, running actions and their notifications, with a real deadline.
    pub fn wait_idle(&self, timeout: Duration) -> Result<(), CheckFailure> {
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.state(), timeout, |s| !s.stopped && s.busy())
            .unwrap();
        state.live()?;
        if state.busy() {
            Err(CheckFailure::Timeout)
        } else {
            Ok(())
        }
    }
    /// Cancel outstanding requests and discard late results. Does not wait on a subprocess.
    pub fn shutdown(&self) {
        let _gate = self.shared.gate();
        let mut state = self.shared.state();
        state.stopped = true;
        state.queue.clear();
        state.versions.clear();
        state.version_waits.clear();
        state.suspended_shown.clear();
        state.slots.clear();
        self.shared.changed.notify_all();
    }
}
impl Drop for StatusCoordinator {
    fn drop(&mut self) {
        self.shutdown()
    }
}
