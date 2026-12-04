//! A settings row in memory. It can fail, lose results and let another engine go first.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use agent_link_config::ReserveError;
use agent_link_config::{
    CleanupClaim, CleanupScope, CommitOutcome, RepositoryError, SecretBackendConfig, SecretRef,
    SettingsCommit, SettingsRepository, StoredSettings,
};
use std::time::SystemTime;

/// What goes wrong with one write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// It fails, and nothing is saved.
    Fails(RepositoryError),
    /// Nothing is saved, but the caller can't tell.
    UnknownNotSaved,
    /// It's saved as usual, but the caller can't tell.
    UnknownSaved,
    /// A transaction whose outcome is decided only when the test lets it run.
    Deferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalFault {
    ReserveUnknown,
    ClaimUnknown,
    FinishUnknown,
    Reserve,
    Claim,
    Finish,
}

type Hook = Box<dyn FnOnce() + Send>;

struct DeferredWrite {
    expected: Option<u64>,
    json: String,
    introduced: Vec<SecretRef>,
    retired: Vec<SecretRef>,
}

struct JournalRow {
    deleting: bool,
    created: SystemTime,
    owner: Weak<()>,
}
#[derive(Default)]
struct State {
    row: Option<StoredSettings>,
    loads: usize,
    models: BTreeMap<agent_link_config::InstanceId, agent_link_config::StoredModelCache>,
    journal: BTreeMap<SecretRef, JournalRow>,
    journal_faults: VecDeque<JournalFault>,
    sweeps: usize,
    before_claim: Option<Hook>,
    reject_cache_writes: bool,
    before_cache_read: Option<Hook>,
    fail_cache_read: bool,
    after_cache_read: Option<Hook>,
    after_load: Option<Hook>,
    before_cache_write: Option<Hook>,
    deferred: Option<DeferredWrite>,
    /// Every write tried, as the revision it expects (`None` for the first) and its JSON.
    writes: Vec<(Option<u64>, String)>,
    /// What each of the next loads returns instead of the row. `None` means the row.
    load_errors: VecDeque<Option<RepositoryError>>,
    /// What happens to each of the next writes. `None` means nothing goes wrong.
    faults: VecDeque<Option<Fault>>,
    /// Run just before each of the next writes, like another engine.
    hooks: VecDeque<Hook>,
    /// Run just before the load with this number, counting from 1.
    load_hooks: BTreeMap<usize, Hook>,
}

#[derive(Default)]
pub struct MemoryRepository(Mutex<State>);

impl MemoryRepository {
    pub fn empty() -> Arc<Self> {
        Arc::default()
    }

    pub fn with_row(revision: u64, json: impl Into<String>) -> Arc<Self> {
        let repository = Self::empty();
        repository.put(revision, json);
        repository
    }

    /// Replaces the row without checks. This isn't recorded as a write.
    pub fn put(&self, revision: u64, json: impl Into<String>) {
        let json = json.into();
        self.state().row = Some(StoredSettings { revision, json });
    }

    /// Removes the row without checks. This isn't recorded as a write.
    pub fn remove(&self) {
        self.state().row = None;
    }

    pub fn row(&self) -> Option<(u64, String)> {
        let row = self.state().row.clone();
        row.map(|row| (row.revision, row.json))
    }

    pub fn journal_rows(&self) -> Vec<SecretRef> {
        self.state().journal.keys().cloned().collect()
    }
    /// Lets cleanups claim every reservation, as if the engines that hold them had stopped.
    pub fn lose_owners(&self) {
        let mut state = self.state();
        state
            .journal
            .values_mut()
            .for_each(|row| row.owner = Weak::new());
    }
    pub fn next_journal_fault(&self, fault: JournalFault) {
        self.state().journal_faults.push_back(fault);
    }
    pub fn before_claim(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().before_claim = Some(Box::new(hook));
    }

    pub fn finish_deferred(&self) -> CommitOutcome {
        let mut state = self.state();
        let write = state
            .deferred
            .take()
            .expect("expected an unfinished transaction");
        state.apply(
            write.expected,
            &write.json,
            &write.introduced,
            &write.retired,
        )
    }

    /// Simulate a host that reports a conflict without changing the observed row.
    pub fn reject_cache_writes(&self) {
        self.state().reject_cache_writes = true;
    }

    /// One-shot interleavings at the two shared model-cache boundaries.
    pub fn before_cache_read(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().before_cache_read = Some(Box::new(hook));
    }
    /// Makes one more model cache read fail.
    pub fn fail_next_cache_read(&self) {
        self.state().fail_cache_read = true;
    }
    /// Runs after one more model cache read has read the row, but before it returns it.
    pub fn after_cache_read(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().after_cache_read = Some(Box::new(hook));
    }
    /// Replaces or removes a model row without checks, like another engine.
    pub fn put_models(
        &self,
        id: &agent_link_config::InstanceId,
        row: Option<agent_link_config::StoredModelCache>,
    ) {
        let models = &mut self.state().models;
        match row {
            Some(row) => models.insert(id.clone(), row),
            None => models.remove(id),
        };
    }
    /// Runs after one more load has read the row, but before it returns it.
    pub fn after_load(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().after_load = Some(Box::new(hook));
    }
    pub fn before_cache_write(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().before_cache_write = Some(Box::new(hook));
    }

    pub fn sweeps(&self) -> usize {
        self.state().sweeps
    }
    pub fn loads(&self) -> usize {
        self.state().loads
    }

    pub fn writes(&self) -> Vec<(Option<u64>, String)> {
        self.state().writes.clone()
    }

    /// Queues what one more load returns.
    pub fn next_load(&self, error: Option<RepositoryError>) {
        self.state().load_errors.push_back(error);
    }

    /// Queues what happens to one more write.
    pub fn next_write(&self, fault: Option<Fault>) {
        self.state().faults.push_back(fault);
    }

    /// Queues something to run just before one more write.
    pub fn before_write(&self, hook: impl FnOnce() + Send + 'static) {
        self.state().hooks.push_back(Box::new(hook));
    }

    /// Queues something to run just before a later load. The next one is 1.
    pub fn before_load(&self, later: usize, hook: impl FnOnce() + Send + 'static) {
        let mut state = self.state();
        let number = state.loads + later;
        state.load_hooks.insert(number, Box::new(hook));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn write(
        &self,
        expected: Option<u64>,
        json: &str,
        introduced: &[SecretRef],
        retired: &[SecretRef],
    ) -> Result<CommitOutcome, RepositoryError> {
        // Hooks use this repository too, so nothing can be locked here.
        let hook = self.state().hooks.pop_front();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.state();
        state.writes.push((expected, json.to_owned()));
        let fault = state.faults.pop_front().flatten();
        match fault {
            Some(Fault::Fails(error)) => return Err(error),
            Some(Fault::UnknownNotSaved) => return Ok(CommitOutcome::Unknown),
            Some(Fault::Deferred) => {
                state.deferred = Some(DeferredWrite {
                    expected,
                    json: json.to_owned(),
                    introduced: introduced.to_vec(),
                    retired: retired.to_vec(),
                });
                return Ok(CommitOutcome::Unknown);
            }
            Some(Fault::UnknownSaved) | None => {}
        }
        let outcome = state.apply(expected, json, introduced, retired);
        Ok(
            if fault == Some(Fault::UnknownSaved) && outcome == CommitOutcome::Saved {
                CommitOutcome::Unknown
            } else {
                outcome
            },
        )
    }
}

impl State {
    fn apply(
        &mut self,
        expected: Option<u64>,
        json: &str,
        introduced: &[SecretRef],
        retired: &[SecretRef],
    ) -> CommitOutcome {
        if self.row.as_ref().map(|row| row.revision) != expected {
            return CommitOutcome::Conflict;
        }
        if introduced
            .iter()
            .any(|r| !self.journal.get(r).is_some_and(|row| !row.deleting))
        {
            return CommitOutcome::Conflict;
        }
        for r in introduced {
            self.journal.remove(r);
        }
        for r in retired {
            self.journal.insert(
                r.clone(),
                JournalRow {
                    deleting: true,
                    created: SystemTime::UNIX_EPOCH,
                    owner: Default::default(),
                },
            );
        }
        self.row = Some(StoredSettings {
            revision: expected.map_or(1, |revision| revision + 1),
            json: json.to_owned(),
        });
        CommitOutcome::Saved
    }
}

impl SettingsRepository for MemoryRepository {
    fn load(&self) -> Result<Option<StoredSettings>, RepositoryError> {
        // As for writes, nothing can be locked while a hook runs.
        let hook = {
            let mut state = self.state();
            state.loads += 1;
            let number = state.loads;
            state.load_hooks.remove(&number)
        };
        if let Some(hook) = hook {
            hook();
        }
        let (row, hook) = {
            let mut state = self.state();
            let row = match state.load_errors.pop_front().flatten() {
                Some(error) => Err(error),
                None => Ok(state.row.clone()),
            };
            (row, state.after_load.take())
        };
        if let Some(hook) = hook {
            hook();
        }
        row
    }

    fn initialize(&self, json: &str) -> Result<CommitOutcome, RepositoryError> {
        self.write(None, json, &[], &[])
    }

    fn commit(&self, commit: SettingsCommit<'_>) -> Result<CommitOutcome, RepositoryError> {
        let shown = format!("{commit:?}");
        assert!(shown.contains("expected_revision") && !shown.contains("schema_version"));
        self.write(Some(commit.expected_revision), commit.json, &[], &[])
    }
    fn load_model_cache(
        &self,
        id: &agent_link_config::InstanceId,
    ) -> Result<Option<agent_link_config::StoredModelCache>, RepositoryError> {
        let hook = self.state().before_cache_read.take();
        if let Some(hook) = hook {
            hook();
        }
        let (row, hook) = {
            let mut state = self.state();
            if std::mem::take(&mut state.fail_cache_read) {
                return Err(RepositoryError::Unavailable);
            }
            (state.models.get(id).cloned(), state.after_cache_read.take())
        };
        if let Some(hook) = hook {
            hook();
        }
        Ok(row)
    }
    fn save_model_cache(
        &self,
        revision: u64,
        id: &agent_link_config::InstanceId,
        previous: Option<&agent_link_config::StoredModelCache>,
        entry: &agent_link_config::StoredModelCache,
    ) -> Result<CommitOutcome, RepositoryError> {
        let hook = self.state().before_cache_write.take();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.state();
        if state.reject_cache_writes
            || state.row.as_ref().map(|r| r.revision) != Some(revision)
            || state.models.get(id) != previous
        {
            return Ok(CommitOutcome::Conflict);
        }
        state.models.insert(id.clone(), entry.clone());
        Ok(CommitOutcome::Saved)
    }
    fn reserve_secret(
        &self,
        r: &SecretRef,
        now: SystemTime,
    ) -> Result<Box<dyn Send>, ReserveError> {
        let mut state = self.state();
        state.fail_at(JournalFault::Reserve)?;
        if state.journal.contains_key(r) {
            return Err(RepositoryError::Unavailable.into());
        }
        let guard = Arc::new(());
        state.journal.insert(
            r.clone(),
            JournalRow {
                created: now,
                deleting: false,
                owner: Arc::downgrade(&guard),
            },
        );
        if state.fail_at(JournalFault::ReserveUnknown).is_err() {
            return Err(ReserveError::Unknown);
        }
        Ok(Box::new(guard))
    }
    fn commit_secrets(
        &self,
        commit: SettingsCommit<'_>,
        introduced: &[SecretRef],
        retired: &[SecretRef],
    ) -> Result<CommitOutcome, RepositoryError> {
        // A guard dropped before this would let a recovery delete a new value that the
        // row is about to name. Cleanups can still claim rows whose owner is lost.
        let state = self.state();
        for r in introduced {
            let reserved = state.journal.get(r).filter(|row| !row.deleting);
            let dropped = reserved.is_some_and(|row| row.owner.upgrade().is_none());
            assert!(
                !dropped,
                "a new secret's guard was dropped before the commit"
            );
        }
        drop(state);
        self.write(
            Some(commit.expected_revision),
            commit.json,
            introduced,
            retired,
        )
    }
    fn claim_secret_cleanup(
        &self,
        revision: u64,
        store: &SecretBackendConfig,
        scope: &CleanupScope,
    ) -> Result<Vec<CleanupClaim>, RepositoryError> {
        let hook = self.state().before_claim.take();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.state();
        state.fail_at(JournalFault::Claim)?;
        if state.row.as_ref().map(|r| r.revision) != Some(revision) {
            return Ok(vec![]);
        }
        if matches!(scope, CleanupScope::Recovery { .. }) {
            state.sweeps += 1;
        }
        let mut claims = vec![];
        for (r, row) in &mut state.journal {
            if !store.holds(r) || row.owner.upgrade().is_some() {
                continue;
            }
            let eligible = match scope {
                CleanupScope::Reservations(ids) => ids.contains(r),
                CleanupScope::Retired(ids) => row.deleting && ids.contains(r),
                CleanupScope::Recovery { pending_through } => {
                    assert!(pending_through.is_none_or(|limit| limit >= SystemTime::UNIX_EPOCH));
                    row.deleting || pending_through.is_some_and(|limit| row.created <= limit)
                }
            };
            if eligible {
                row.deleting = true;
                let guard = Arc::new(());
                row.owner = Arc::downgrade(&guard);
                claims.push(CleanupClaim::new(r.clone(), Box::new(guard)));
            }
        }
        state.fail_at(JournalFault::ClaimUnknown)?;
        Ok(claims)
    }
    fn finish_secret_cleanup(&self, claim: &CleanupClaim) -> Result<(), RepositoryError> {
        let mut state = self.state();
        state.fail_at(JournalFault::Finish)?;
        let row = state.journal.get(claim.reference()).unwrap();
        assert!(row.deleting && row.owner.upgrade().is_some());
        state.journal.remove(claim.reference());
        state.fail_at(JournalFault::FinishUnknown)
    }
}
impl State {
    fn fail_at(&mut self, step: JournalFault) -> Result<(), RepositoryError> {
        if self.journal_faults.front() == Some(&step) {
            self.journal_faults.pop_front();
            Err(RepositoryError::Unavailable)
        } else {
            Ok(())
        }
    }
}
