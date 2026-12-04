//! Worker execution and publication. Revalidate on both sides of each action and
//! condition cache writes on the repository revision inside the host transaction.
use super::*;
use agent_link::env::same_key;

impl Shared {
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    /// Host repository calls run under this gate, and a worker catches their panics. The
    /// gate guards no data, so recover it after one. Otherwise every later call, even
    /// `shutdown` in `Drop`, would panic. The worker publishes the failure, and later work
    /// reads the repository's row again, whether or not the panicking write saved it.
    pub(super) fn gate(&self) -> MutexGuard<'_, ()> {
        self.publish.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(super) fn sync(&self) -> Result<(), CheckFailure> {
        let _gate = self.gate();
        self.sync_under_gate()
    }
    pub(super) fn sync_under_gate(&self) -> Result<(), CheckFailure> {
        self.state().live()?;
        match self.load_under_gate() {
            Ok(LoadedSettings::Ready { .. }) => Ok(()),
            _ => Err(CheckFailure::Settings),
        }
    }
    /// The state now matches what this returns. No other load can change that until the
    /// gate is released, although finished checks still can.
    fn load_under_gate(&self) -> Result<LoadedSettings, LoadError> {
        let loaded = self.store.load();
        let mut state = self.state();
        match &loaded {
            Ok(LoadedSettings::Ready {
                settings, revision, ..
            }) => {
                if state.suspended || state.revision != Some(*revision) {
                    state.install(self.store.host(), *revision, settings.clone());
                    self.changed.notify_all();
                }
            }
            _ => {
                state.suspend();
                self.changed.notify_all();
            }
        }
        loaded
    }
    pub(super) fn observe(&self) -> Result<ObservedSettings, ObserveError> {
        let mut observed = {
            let _gate = self.gate();
            self.state().live().map_err(|_| ObserveError::Stopped)?;
            let loaded = self.load_under_gate()?;
            let is_ready = matches!(loaded, LoadedSettings::Ready { .. });
            let mut observed = ObservedSettings::new(loaded, self.store.worker.supported);
            let mut state = self.state();
            state.live().map_err(|_| ObserveError::Stopped)?;
            for (id, slot) in state.slots.iter_mut().filter(|_| is_ready) {
                slot.shown_check = slot.check.is_some();
                slot.shown_lookup = slot.models.is_some();
                let instance = ObservedInstance {
                    status: slot.status.clone(),
                    checking: slot.check.is_some(),
                    looking_up: slot.models.is_some(),
                    model_error: slot.model_error,
                    models: slot.row.clone(),
                };
                observed.instances.insert(id.clone(), instance);
            }
            observed
        };
        // Outside the gate, because these can be slow. Each row must still match its
        // status's fingerprint, so a newer row can't be paired with an older status.
        for (id, instance) in &mut observed.instances {
            let status = instance.status.as_ref();
            let Some(current) = status.and_then(|status| status.model_fingerprint.as_ref()) else {
                continue;
            };
            match self.read_row(id) {
                Ok(row) => instance.models = row,
                // Nothing announces that reads work again. So if the last row that this
                // engine read or saved still matches, use it, and don't show an error
                // that could stay.
                Err(_) => {
                    let last = instance.models.as_ref();
                    if last.is_none_or(|row| row.fingerprint != *current) {
                        instance.model_error.get_or_insert(CheckFailure::Cache);
                    }
                }
            }
        }
        Ok(observed)
    }
    /// Also keeps the row. Reads overlap, so each is ordered by when it started. A save is
    /// ordered by when it finished, because an earlier read may not have seen it.
    fn read_row(&self, id: &InstanceId) -> Result<Option<StoredModelCache>, RepositoryError> {
        let order = self.state().next();
        let row = self.store.repository.load_model_cache(id)?;
        if let Some(slot) = self.state().slots.get_mut(id) {
            slot.keep_row(order, row.as_ref());
        }
        Ok(row)
    }
    pub(super) fn worker(&self) {
        loop {
            let next = {
                let mut state = self.state();
                loop {
                    if state.stopped {
                        return;
                    }
                    if let Some(id) = state.suspended_shown.pop_first() {
                        state.running += 1;
                        break Next::Withdrawn(id);
                    }
                    let now = Instant::now();
                    let expired = |job: &VersionJob| job.deadline.is_some_and(|d| d <= now);
                    if state.versions.iter().any(expired) {
                        // Their callers return Timeout when they wake.
                        state.versions.retain(|job| !expired(job));
                        self.changed.notify_all();
                    }
                    if let Some(job) = state.versions.pop_front() {
                        state.running += 1;
                        if let Some(wait) = state.version_waits.get_mut(&job.serial) {
                            *wait = VersionWait::Running;
                        }
                        break Next::Version(job);
                    }
                    if let Some(job) = state.take() {
                        break Next::Job(job);
                    }
                    state = self.changed.wait(state).unwrap();
                }
            };
            let job = match next {
                Next::Job(job) => job,
                Next::Withdrawn(id) => {
                    self.announce(CheckChange::Withdrawn(id));
                    self.state().running -= 1;
                    self.changed.notify_all();
                    continue;
                }
                Next::Version(job) => {
                    self.run_version(job);
                    continue;
                }
            };
            // A host-supplied profile, runner or notification must not strand waiters.
            if catch_unwind(AssertUnwindSafe(|| self.execute(&job))).is_err() {
                let mut state = self.state();
                if state.current(&job) {
                    let slot = state.slots.get_mut(&job.id).unwrap();
                    let change = match job.kind {
                        Kind::Status => {
                            let intent = slot.check.take().unwrap().intent;
                            slot.announce_status();
                            slot.defer_lookup(intent);
                            slot.status = Some(CheckedStatus {
                                checked_at: Instant::now(),
                                result: Err(CheckFailure::Worker),
                                model_fingerprint: slot.last_key.clone(),
                                launch_block: None,
                                folder_problem: None,
                            });
                            CheckChange::Status(job.id.clone())
                        }
                        Kind::Models => {
                            slot.models = None;
                            slot.shown_lookup = false;
                            slot.owed_readable_key = None;
                            slot.model_error = Some(CheckFailure::Worker);
                            CheckChange::Models(job.id.clone())
                        }
                    };
                    drop(state);
                    self.announce(change);
                }
            }
            let mut state = self.state();
            state.running -= 1;
            if job.kind == Kind::Models {
                state.model_workers.remove(&job.id);
            }
            self.changed.notify_all();
        }
    }
    /// Runs a new account's version check in this worker's slot, and hands the result to
    /// its caller, unless the caller has gone.
    fn run_version(&self, job: VersionJob) {
        let driver = &job.driver_id;
        let result = catch_unwind(AssertUnwindSafe(|| self.runner.new_account_version(driver)))
            .map_err(|_| CheckFailure::Worker);
        let mut state = self.state();
        if let Some(wait) = state.version_waits.get_mut(&job.serial) {
            *wait = VersionWait::Done(result);
        }
        state.running -= 1;
        self.changed.notify_all();
    }
    fn announce(&self, change: CheckChange) {
        let _ = catch_unwind(AssertUnwindSafe(|| (self.notify)(change)));
    }
    /// Whether this job is still current, after it has read the settings. **A job that isn't
    /// current never reads them**, because a read that works restarts withdrawn work, and
    /// only the host's own calls can do that. Otherwise, each withdrawn run could restart
    /// the next one, without a limit.
    ///
    /// All of a job's reads must use this, or [`valid`](Self::valid), which takes the gate.
    /// No other read can withdraw the job between these steps while the gate is held.
    fn sync_for(&self, job: &Job) -> bool {
        // A closure, so that the state is unlocked again before the read.
        let is_current = || self.state().current(job);
        is_current() && self.sync_under_gate().is_ok() && is_current()
    }
    fn valid(&self, job: &Job) -> bool {
        let _gate = self.gate();
        self.sync_for(job)
    }
    fn execute(&self, job: &Job) {
        if !self.valid(job) {
            return;
        }
        let state = self.state();
        if !state.current(job) {
            return;
        }
        let settings = state.settings.clone().unwrap();
        match job.kind {
            Kind::Status => {
                let checked = state.slots[&job.id]
                    .status
                    .as_ref()
                    .and_then(|s| s.result.as_ref().ok())
                    .map(Checked::of)
                    .unwrap_or_default();
                drop(state);
                let result = self.status_action(job, &settings, checked);
                let folder_problem = match &result {
                    // This is only shown, so a panic here must not replace the block.
                    Err(CheckFailure::MissingFolder) => catch_unwind(AssertUnwindSafe(|| {
                        let launch = self.resolve(&job.id, &settings, Checked::default()).ok()?;
                        self.runner.folder_problem(&launch)
                    }))
                    .unwrap_or_default(),
                    _ => None,
                };
                let block = match &result {
                    Err(e @ (CheckFailure::MissingFolder | CheckFailure::Account(_))) => Some(*e),
                    Err(_) => None,
                    Ok(e) => {
                        launch_block(e, &job.id, &settings.instances[&job.id], self.store.host())
                    }
                };
                let checks_login = self
                    .store
                    .host()
                    .drivers()
                    .profile(&settings.instances[&job.id].driver_id)
                    .is_some_and(|p| p.login_check().is_some());
                self.finish_status(job, result, block, folder_problem, checks_login);
            }
            Kind::Models => {
                drop(state);
                self.model_action(job, &settings);
            }
        }
    }
    fn resolve(
        &self,
        id: &InstanceId,
        settings: &AgentSettings,
        checked: Checked,
    ) -> Result<ResolvedLaunch, CheckFailure> {
        let instance = &settings.instances[id];
        let driver = instance
            .driver(self.store.host().drivers())
            .ok_or(CheckFailure::Unavailable)?;
        let status = LaunchStatus {
            cli_version: checked.version,
            checked_program: checked.program,
            ..Default::default()
        };
        let status = BTreeMap::from([(id.clone(), status)]);
        // Checks aren't launches, so settings that only one transport accepts don't stop
        // them. The order is fixed, because the choice is part of the model key.
        [Transport::Terminal, Transport::AppSession]
            .into_iter()
            .filter(|transport| driver.transport(*transport).is_some())
            .find_map(|transport| {
                let target = LaunchTarget::Instance(id.clone());
                let changes = LaunchOverrides::default();
                let host = self.store.host();
                resolve(host, settings, target, transport, changes, &status).ok()
            })
            .ok_or(CheckFailure::Settings)
    }
    fn status_action(
        &self,
        job: &Job,
        settings: &AgentSettings,
        checked: Checked,
    ) -> Result<CheckEvidence, CheckFailure> {
        let launch = self.resolve(&job.id, settings, checked)?;
        let version_only = matches!(launch.account_decision(), Some(AccountDecision::Blocked(_)));
        let observed = self
            .runner
            .status(&launch, version_only, &|| self.valid(job))?;
        // A newly permitted account needs its sign-in evidence too. Resolve again with
        // the observed version before attempting that protected action.
        if version_only && observed.blocked.is_none() && observed.program == ProgramState::Available
        {
            if !self.valid(job) {
                return Err(CheckFailure::Unavailable);
            }
            let launch = self.resolve(&job.id, settings, Checked::of(&observed))?;
            return self.runner.status(&launch, false, &|| self.valid(job));
        }
        Ok(observed)
    }
    fn finish_status(
        &self,
        job: &Job,
        result: Result<CheckEvidence, CheckFailure>,
        block: Option<CheckFailure>,
        folder_problem: Option<FolderProblem>,
        checks_login: bool,
    ) {
        let now = (self.now)();
        {
            let _gate = self.gate();
            if !self.sync_for(job) {
                return;
            }
            let mut state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = state.slots.get_mut(&job.id).unwrap();
            slot.checks_login = checks_login;
            let mut intent = slot.check.take().unwrap().intent;
            let evidence = result.as_ref().ok();
            let checked = evidence.map(Checked::of).unwrap_or_default();
            let program = evidence.and_then(|e| e.program_key.clone());
            let inconclusive = block.is_none()
                && (matches!(
                    result,
                    Err(CheckFailure::Secret(_) | CheckFailure::Settings | CheckFailure::Worker)
                ) || evidence.is_some_and(|e| {
                    matches!(
                        e.program,
                        ProgramState::Unknown | ProgramState::LookupFailed
                    )
                }));
            let key = evidence.zip(program.as_ref()).and_then(|(e, program)| {
                if block.is_some()
                    || !matches!(e.program, ProgramState::Available | ProgramState::Unknown)
                {
                    return None;
                }
                // A missing version alone is never a model trigger. The prefix also lets
                // a new engine recover the last readable version from the shared row.
                let base = format!(
                    "{}:",
                    crate::reconcile::digest(("models-v2", &slot.input, program))
                );
                Some(match &e.cli_version {
                    Some(v) => base + &crate::reconcile::digest(v),
                    None => slot
                        .last_key
                        .as_ref()
                        .filter(|k| k.starts_with(&base))
                        .cloned()
                        .unwrap_or(base),
                })
            });
            if evidence.is_some_and(|e| e.signed_in == Some(false)) {
                intent.sign_in = false;
            }
            if key.is_some() {
                slot.last_key.clone_from(&key);
            }
            slot.status = Some(CheckedStatus {
                result,
                checked_at: now,
                launch_block: block,
                folder_problem,
                model_fingerprint: if inconclusive {
                    key.clone().or_else(|| slot.last_key.clone())
                } else {
                    key.clone()
                },
            });
            slot.announcing_status = Some(job.serial);
            match (key, program) {
                (Some(key), Some(program)) if intent.wants_lookup() => {
                    state.lookup(&job.id, key, program, checked, intent)
                }
                _ if inconclusive => slot.defer_lookup(intent),
                _ => {
                    slot.retried_program = false;
                    slot.owed_readable_key = None;
                    state.cancel_models(&job.id);
                }
            }
            state.slots.get_mut(&job.id).unwrap().announce_status();
            self.changed.notify_all();
        }
        self.announce(CheckChange::Status(job.id.clone()));
        let mut state = self.state();
        if let Some(slot) = state.slots.get_mut(&job.id) {
            if slot.announcing_status == Some(job.serial) {
                slot.announcing_status = None;
                self.changed.notify_all();
            }
        }
    }
    fn model_action(&self, job: &Job, settings: &AgentSettings) {
        let (mut lookup, revision) = {
            let state = self.state();
            if !state.current(job) {
                return;
            }
            (
                state.slots[&job.id].models.clone().unwrap(),
                state.revision.unwrap(),
            )
        };
        let previous = match self.read_row(&job.id) {
            Ok(row) => row,
            Err(_) => {
                self.cache_error(job);
                return;
            }
        };
        // Claim the actual process only after re-reading the shared row. A concurrent
        // manual refresh can upgrade a queued cache read before this decision.
        let reused = {
            let _gate = self.gate();
            if !self.sync_for(job) {
                return;
            }
            let mut state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = state.slots.get_mut(&job.id).unwrap();
            let current = slot.models.as_mut().unwrap();
            let mut status_key_changed = false;
            if let Some(row) = previous.as_ref().filter(|row| {
                slot.owed_readable_key.as_ref() != Some(&lookup.key)
                    && lookup
                        .key
                        .split_once(':')
                        .zip(row.fingerprint.split_once(':'))
                        .is_some_and(|(local, saved)| local.0 == saved.0)
            }) {
                status_key_changed = row.fingerprint != lookup.key;
                lookup.key.clone_from(&row.fingerprint);
                current.key.clone_from(&lookup.key);
                slot.last_key = Some(lookup.key.clone());
                if let Some(status) = &mut slot.status {
                    status.model_fingerprint = Some(lookup.key.clone());
                }
            }
            let intent = &slot.models.as_ref().unwrap().intent;
            let reusable = previous
                .as_ref()
                .filter(|r| r.fingerprint == lookup.key && intent.accepts_row(r.revision));
            reusable.map(|row| Self::complete_row(slot, row, status_key_changed))
        };
        if let Some(announce) = reused {
            if announce {
                self.announce(CheckChange::Models(job.id.clone()));
            }
            return;
        }
        let budget = Duration::from_secs(30);
        let start = (self.now)();
        let outcome = self
            .resolve(&job.id, settings, lookup.checked)
            .map_err(|_| LookupFailure::Probe(ModelProbeError::InvalidCommand))
            .and_then(|launch| {
                self.runner
                    .models(&launch, &lookup.program, budget, &|| self.valid(job))
            });
        let result = match outcome {
            Err(LookupFailure::Changed) => {
                let mut state = self.state();
                if !state.current(job) {
                    return;
                }
                let slot = state.slots.get_mut(&job.id).unwrap();
                if !slot.retried_program {
                    slot.retried_program = true;
                    state.replace(&job.id, Intent::auto());
                    self.changed.notify_all();
                    return;
                }
                Err(ModelProbeError::ProgramLookupFailed)
            }
            _ if (self.now)().saturating_duration_since(start) >= budget => {
                Err(ModelProbeError::TimedOut)
            }
            Err(LookupFailure::Probe(e)) => Err(e),
            Ok(list) => Ok(list),
        };
        let row = StoredModelCache {
            revision,
            fingerprint: lookup.key,
            result,
        };
        self.publish_row(job, previous, &row);
    }

    /// Each attempt compares the exact row. Release the publication gate between
    /// attempts so newer local triggers and shutdown can invalidate a contested write.
    fn publish_row(
        &self,
        job: &Job,
        mut previous: Option<StoredModelCache>,
        row: &StoredModelCache,
    ) {
        let announce = loop {
            let _gate = self.gate();
            if !self.sync_for(job) {
                return;
            }
            match self.store.repository.save_model_cache(
                row.revision,
                &job.id,
                previous.as_ref(),
                row,
            ) {
                Ok(CommitOutcome::Saved) => {
                    let mut state = self.state();
                    let order = state.next();
                    let slot = state.slots.get_mut(&job.id).unwrap();
                    slot.keep_row(order, Some(row));
                    break Self::complete_row(slot, row, true);
                }
                Ok(CommitOutcome::Conflict) => {
                    if !self.sync_for(job) {
                        return;
                    }
                    match self.read_row(&job.id) {
                        // An unchanged observation gives a retry nothing to compare against.
                        Ok(observed) if observed == previous => break self.fail_cache(job),
                        Ok(Some(winner)) if winner.fingerprint == row.fingerprint => {
                            let mut state = self.state();
                            let slot = state.slots.get_mut(&job.id).unwrap();
                            if slot.models.as_ref().unwrap().intent.forced() && winner != *row {
                                previous = Some(winner);
                                continue;
                            }
                            break Self::complete_row(slot, &winner, true);
                        }
                        Ok(_) => {
                            self.state().replace(&job.id, Intent::auto());
                            self.changed.notify_all();
                            return;
                        }
                        Err(_) => break self.fail_cache(job),
                    }
                }
                _ => break self.fail_cache(job),
            }
        };
        if announce {
            self.announce(CheckChange::Models(job.id.clone()));
        }
    }

    /// Only a published or adopted row fulfills a manual request sharing this serial.
    fn complete_row(slot: &mut state::Slot, row: &StoredModelCache, announce: bool) -> bool {
        let lookup = slot.models.take().unwrap();
        slot.last_completed = Some((lookup.serial, row.fingerprint.clone()));
        slot.retried_program = false;
        slot.owed_readable_key = None;
        let recovered = slot.model_error.take().is_some();
        let changed = slot.announced.as_ref() != Some(row);
        if changed {
            slot.announced = Some(row.clone());
        }
        let shown = std::mem::take(&mut slot.shown_lookup);
        announce || recovered || changed || shown
    }
    fn cache_error(&self, job: &Job) {
        let announce = {
            let _gate = self.gate();
            self.sync_for(job) && self.fail_cache(job)
        };
        if announce {
            self.announce(CheckChange::Models(job.id.clone()));
        }
    }
    fn fail_cache(&self, job: &Job) -> bool {
        let mut state = self.state();
        if !state.current(job) {
            return false;
        }
        let slot = state.slots.get_mut(&job.id).unwrap();
        slot.models = None;
        slot.shown_lookup = false;
        slot.retried_program = false;
        slot.owed_readable_key = None;
        slot.model_error = Some(CheckFailure::Cache);
        true
    }
}
/// What a worker does next.
enum Next {
    Job(Job),
    /// Announce that shown work was withdrawn.
    Withdrawn(InstanceId),
    Version(VersionJob),
}

/// Main accounts and accounts with another configured credential can still launch when
/// signed out. The profile supplies key/routing names and the descriptor marks routing fields.
fn launch_block(
    e: &CheckEvidence,
    id: &InstanceId,
    it: &AgentInstanceConfig,
    host: &Host,
) -> Option<CheckFailure> {
    match e.program {
        ProgramState::Missing => return Some(CheckFailure::MissingProgram),
        ProgramState::CannotStart => return Some(CheckFailure::CannotStart),
        _ => {}
    }
    if let Some(reason) = e.blocked {
        return Some(CheckFailure::Account(reason));
    }
    if e.signed_in != Some(false)
        || id.as_str() == it.driver_id
        || it.inherit_credentials == Some(true)
    {
        return None;
    }
    let drivers = host.drivers();
    let profile = drivers.profile(&it.driver_id)?;
    let names = profile
        .api_key_env()
        .iter()
        .chain(profile.routing_env())
        .copied()
        .collect::<Vec<_>>();
    let credential = |name: &str| {
        names
            .iter()
            .any(|key| same_key(name.as_ref(), (*key).as_ref()))
    };
    let set = |v: &StoredValue| !matches!(v,StoredValue::Plain{value} if value.as_str().is_some_and(str::is_empty) || value.as_bool()==Some(false));
    let env = it
        .environment
        .iter()
        .any(|v| credential(&v.name) && set(&v.value));
    let field = it.driver(drivers)?.fields.iter().any(|f| {
        (f.routing || matches!(&f.target,FieldTarget::Environment{name} if credential(name)))
            && it.driver_fields.get(&f.key).is_some_and(set)
    });
    (!env && !field).then_some(CheckFailure::SignedOut)
}
