//! Worker execution and publication. Revalidate on both sides of each action and
//! condition cache writes on the repository revision inside the host transaction.
use super::*;
use agent_link::env::same_key;

impl Shared {
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    pub(super) fn sync(&self) -> Result<(), CheckFailure> {
        let _gate = self.publish.lock().unwrap();
        self.sync_under_gate()
    }
    fn sync_under_gate(&self) -> Result<(), CheckFailure> {
        self.state().live()?;
        let loaded = self.store.load();
        let mut state = self.state();
        let Ok(LoadedSettings::Ready {
            settings, revision, ..
        }) = loaded
        else {
            state.settings = None;
            state.revision = None;
            state.slots.clear();
            state.queue.clear();
            self.changed.notify_all();
            return Err(CheckFailure::Settings);
        };
        if state.revision != Some(revision) {
            state.install(self.store.host(), revision, settings);
            self.changed.notify_all();
        }
        Ok(())
    }
    pub(super) fn worker(&self) {
        loop {
            let job = {
                let mut state = self.state();
                loop {
                    if state.stopped {
                        return;
                    }
                    if let Some(job) = state.take() {
                        break job;
                    }
                    state = self.changed.wait(state).unwrap();
                }
            };
            // A host-supplied profile, runner or notification must not strand waiters.
            if catch_unwind(AssertUnwindSafe(|| self.execute(&job))).is_err() {
                let mut state = self.state();
                if state.current(&job) {
                    let slot = state.slots.get_mut(&job.id).unwrap();
                    match job.kind {
                        Kind::Status => {
                            slot.check = None;
                            slot.status = Some(CheckedStatus {
                                checked_at: Instant::now(),
                                result: Err(CheckFailure::Worker),
                                model_fingerprint: None,
                                launch_block: None,
                            });
                        }
                        Kind::Models => {
                            slot.models = None;
                            slot.model_error = Some(CheckFailure::Worker);
                        }
                    }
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
    fn valid(&self, job: &Job) -> bool {
        self.sync().is_ok() && self.state().current(job)
    }
    fn execute(&self, job: &Job) {
        if self.sync().is_err() {
            return;
        }
        let (settings, version) = {
            let state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = &state.slots[&job.id];
            let version = slot
                .status
                .as_ref()
                .and_then(|s| s.result.as_ref().ok())
                .and_then(|e| e.cli_version.clone());
            (state.settings.clone().unwrap(), version)
        };
        match job.kind {
            Kind::Status => {
                let result = self.status_action(job, &settings, version);
                let block = match &result {
                    Err(CheckFailure::Worker) => None,
                    Err(e) => Some(*e),
                    Ok(e) => {
                        launch_block(e, &job.id, &settings.instances[&job.id], self.store.host())
                    }
                };
                self.finish_status(job, result, block);
            }
            Kind::Models => self.model_action(job, &settings, version),
        }
    }
    fn resolve(
        &self,
        id: &InstanceId,
        settings: &AgentSettings,
        version: Option<String>,
    ) -> Result<ResolvedLaunch, CheckFailure> {
        let instance = &settings.instances[id];
        let driver = instance
            .driver(self.store.host().drivers())
            .ok_or(CheckFailure::Unavailable)?;
        let transport = if driver.transport(Transport::Terminal).is_some() {
            Transport::Terminal
        } else {
            Transport::AppSession
        };
        resolve(
            self.store.host(),
            settings,
            LaunchTarget::Instance(id.clone()),
            transport,
            LaunchOverrides::default(),
            &BTreeMap::from([(
                id.clone(),
                LaunchStatus {
                    cli_version: version,
                    ..Default::default()
                },
            )]),
        )
        .map_err(|_| CheckFailure::Settings)
    }
    fn status_action(
        &self,
        job: &Job,
        settings: &AgentSettings,
        version: Option<String>,
    ) -> Result<CheckEvidence, CheckFailure> {
        let launch = self.resolve(&job.id, settings, version)?;
        let version_only = matches!(launch.account_decision(), Some(AccountDecision::Blocked(_)));
        let observed = self
            .runner
            .status(&launch, version_only, &|| self.valid(job))?;
        // A newly permitted account needs its sign-in evidence too. Resolve again with
        // the observed version before attempting that protected action.
        if version_only && observed.blocked.is_none() && observed.program == ProgramState::Available
        {
            self.sync()?;
            if !self.state().current(job) {
                return Err(CheckFailure::Unavailable);
            }
            let launch = self.resolve(&job.id, settings, observed.cli_version)?;
            return self.runner.status(&launch, false, &|| self.valid(job));
        }
        Ok(observed)
    }
    fn finish_status(
        &self,
        job: &Job,
        result: Result<CheckEvidence, CheckFailure>,
        block: Option<CheckFailure>,
    ) {
        let now = (self.now)();
        {
            let _gate = self.publish.lock().unwrap();
            if self.sync_under_gate().is_err() {
                return;
            }
            let mut state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = state.slots.get_mut(&job.id).unwrap();
            let intent = slot.check.take().unwrap().intent;
            let evidence = result.as_ref().ok();
            let key = evidence.and_then(|e| {
                let program = e.program_key.as_ref()?;
                (block.is_none() && e.program == ProgramState::Available).then(|| {
                    crate::reconcile::digest(("models-v1", &slot.input, program, &e.cli_version))
                })
            });
            let eligible = match (&intent, evidence) {
                (Intent::SignIn(success), Some(e)) => *success && e.signed_in != Some(false),
                _ => true,
            };
            slot.status = Some(CheckedStatus {
                result,
                checked_at: now,
                launch_block: block,
                model_fingerprint: key.clone(),
            });
            match key {
                Some(key) if eligible => state.lookup(&job.id, key, intent),
                _ => state.cancel_models(&job.id),
            }
            self.changed.notify_all();
        }
        (self.notify)(CheckChange::Status(job.id.clone()));
    }
    fn model_action(&self, job: &Job, settings: &AgentSettings, version: Option<String>) {
        let (lookup, revision, program) = {
            let state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = &state.slots[&job.id];
            let Some(program) = slot
                .status
                .as_ref()
                .and_then(|s| s.result.as_ref().ok())
                .and_then(|e| e.program_key.clone())
            else {
                return;
            };
            (
                slot.models.clone().unwrap(),
                state.revision.unwrap(),
                program,
            )
        };
        let previous = match self.store.repository.load_model_cache(&job.id) {
            Ok(row) => row,
            Err(_) => {
                self.finish_cache(job, Err(CheckFailure::Cache));
                return;
            }
        };
        // Claim the actual process only after re-reading the shared row. A concurrent
        // manual refresh can upgrade a queued cache read before this decision.
        let reused = {
            let _gate = self.publish.lock().unwrap();
            if self.sync_under_gate().is_err() {
                return;
            }
            let mut state = self.state();
            if !state.current(job) {
                return;
            }
            let slot = state.slots.get_mut(&job.id).unwrap();
            let intent = &slot.models.as_ref().unwrap().intent;
            let reusable = previous.as_ref().is_some_and(|r| {
                r.fingerprint == lookup.key
                    && match intent {
                        Intent::Auto => true,
                        Intent::Changed => r.revision >= revision,
                        Intent::Manual(_) | Intent::SignIn(_) => false,
                    }
            });
            if reusable {
                slot.models = None;
                Some(slot.model_error.take().is_some())
            } else {
                slot.last_started = Some((job.serial, lookup.key.clone()));
                None
            }
        };
        if let Some(announce) = reused {
            if announce {
                (self.notify)(CheckChange::Models(job.id.clone()));
            }
            return;
        }
        let budget = Duration::from_secs(30);
        let start = (self.now)();
        let outcome = self
            .resolve(&job.id, settings, version)
            .map_err(|_| LookupFailure::Probe(ModelProbeError::InvalidCommand))
            .and_then(|launch| {
                self.runner
                    .models(&launch, &program, budget, &|| self.valid(job))
            });
        let result = match outcome {
            Err(LookupFailure::Changed) => {
                let mut state = self.state();
                if state.current(job) {
                    state.cancel_models(&job.id);
                    state.request(&job.id, lookup.intent);
                    self.changed.notify_all();
                }
                return;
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
        let announce = {
            let _gate = self.publish.lock().unwrap();
            if self.sync_under_gate().is_err() || !self.state().current(job) {
                return;
            }
            let saved =
                self.store
                    .repository
                    .save_model_cache(revision, &job.id, previous.as_ref(), &row);
            if matches!(saved, Ok(CommitOutcome::Conflict)) {
                if self.sync_under_gate().is_err() || !self.state().current(job) {
                    return;
                }
                // Another engine won the row while the settings stayed current. Accept
                // its matching result, or recheck which executable/version is current.
                match self.store.repository.load_model_cache(&job.id) {
                    Ok(Some(winner)) if winner.fingerprint == row.fingerprint => {
                        self.complete_cache(job, None)
                    }
                    Ok(_) => {
                        let mut state = self.state();
                        state.cancel_models(&job.id);
                        state.request(&job.id, Intent::Auto);
                        self.changed.notify_all();
                        false
                    }
                    Err(_) => self.complete_cache(job, Some(CheckFailure::Cache)),
                }
            } else {
                let error =
                    (!matches!(saved, Ok(CommitOutcome::Saved))).then_some(CheckFailure::Cache);
                self.complete_cache(job, error)
            }
        };
        if announce {
            (self.notify)(CheckChange::Models(job.id.clone()));
        }
    }
    fn finish_cache(&self, job: &Job, result: Result<(), CheckFailure>) {
        let announce = {
            let _gate = self.publish.lock().unwrap();
            self.sync_under_gate().is_ok() && self.complete_cache(job, result.err())
        };
        if announce {
            (self.notify)(CheckChange::Models(job.id.clone()));
        }
    }
    fn complete_cache(&self, job: &Job, error: Option<CheckFailure>) -> bool {
        let mut state = self.state();
        if !state.current(job) {
            return false;
        }
        let slot = state.slots.get_mut(&job.id).unwrap();
        slot.models = None;
        slot.model_error = error;
        true
    }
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
