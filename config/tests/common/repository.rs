//! A settings row in memory. It can fail, lose results and let another engine go first.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use agent_link_config::{
    CommitOutcome, RepositoryError, SettingsCommit, SettingsRepository, StoredSettings,
};

/// What goes wrong with one write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// It fails, and nothing is saved.
    Fails(RepositoryError),
    /// Nothing is saved, but the caller can't tell.
    UnknownNotSaved,
    /// It's saved as usual, but the caller can't tell.
    UnknownSaved,
}

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    row: Option<StoredSettings>,
    loads: usize,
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

    fn write(&self, expected: Option<u64>, json: &str) -> Result<CommitOutcome, RepositoryError> {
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
            Some(Fault::UnknownSaved) | None => {}
        }
        if state.row.as_ref().map(|row| row.revision) != expected {
            return Ok(CommitOutcome::Conflict);
        }
        state.row = Some(StoredSettings {
            revision: expected.map_or(1, |revision| revision + 1),
            json: json.to_owned(),
        });
        Ok(match fault {
            Some(_) => CommitOutcome::Unknown,
            None => CommitOutcome::Saved,
        })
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
        let mut state = self.state();
        match state.load_errors.pop_front().flatten() {
            Some(error) => Err(error),
            None => Ok(state.row.clone()),
        }
    }

    fn initialize(&self, json: &str) -> Result<CommitOutcome, RepositoryError> {
        self.write(None, json)
    }

    fn commit(&self, commit: SettingsCommit<'_>) -> Result<CommitOutcome, RepositoryError> {
        let shown = format!("{commit:?}");
        assert!(shown.contains("expected_revision") && !shown.contains("schema_version"));
        self.write(Some(commit.expected_revision), commit.json)
    }
}
