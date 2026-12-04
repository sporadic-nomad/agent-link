//! Where the host keeps the saved document. This crate never opens a database itself.

use crate::{SecretBackendConfig, SecretRef};
use std::{fmt, time::SystemTime};

/// One row that holds the settings document, which several engines can share.
///
/// The host implements this, and its calls can block. It never reads the JSON. **Each write
/// must be one transaction**, so that the check and the save can't be separated.
pub trait SettingsRepository: Send + Sync {
    /// Reads the row. **`Ok(None)` means that there is no row**, so the caller can save the
    /// first one. A row that exists but can't be read is
    /// [`Unreadable`](RepositoryError::Unreadable).
    fn load(&self) -> Result<Option<StoredSettings>, RepositoryError>;

    /// Reads only the revision, or `Ok(None)` if there's no row. Hosts often use this to
    /// look for another engine's changes. **The default reads the whole row, so implement
    /// this if the store can read only the revision.** It can then succeed even if the JSON
    /// can't be read.
    fn revision(&self) -> Result<Option<u64>, RepositoryError> {
        Ok(self.load()?.map(|row| row.revision))
    }

    /// Saves the first row, as revision 1. If there's already a row, even one that can't be
    /// read, this changes nothing and returns [`Conflict`](CommitOutcome::Conflict).
    fn initialize(&self, json: &str) -> Result<CommitOutcome, RepositoryError>;

    /// Replaces the row's JSON and adds 1 to its revision. If it doesn't have the expected
    /// revision, or there's no row, this changes nothing and returns
    /// [`Conflict`](CommitOutcome::Conflict).
    fn commit(&self, commit: SettingsCommit<'_>) -> Result<CommitOutcome, RepositoryError>;
    /// Last completed model lookup, including failures. The row is independent of settings saves.
    fn load_model_cache(
        &self,
        _id: &crate::InstanceId,
    ) -> Result<Option<crate::StoredModelCache>, RepositoryError> {
        Err(RepositoryError::Unavailable)
    }

    /// Atomically replace one cache row only if the settings revision and previously observed row both match.
    /// Compare the decoded row, including absence. An unchanged row returned by
    /// `load_model_cache` must match even if its stored JSON has additional fields.
    /// A mismatch returns Conflict. Cache writes leave the settings revision unchanged.
    fn save_model_cache(
        &self,
        _revision: u64,
        _id: &crate::InstanceId,
        _previous: Option<&crate::StoredModelCache>,
        _entry: &crate::StoredModelCache,
    ) -> Result<CommitOutcome, RepositoryError> {
        Err(RepositoryError::Unavailable)
    }

    /// Atomically inserts a fresh pending row for this reference, keeping all of its fields,
    /// including its `store`. Report a lost insertion result as [`ReserveError::Unknown`].
    /// The guard excludes cleanup by *all* engines until it's dropped, which a mutation
    /// does only after its commit, so a recovery never deletes a value the new row names.
    /// Process exit releases it. Never return an open database transaction or settings lock.
    fn reserve_secret(
        &self,
        _reference: &SecretRef,
        _now: SystemTime,
    ) -> Result<Box<dyn Send>, ReserveError> {
        Err(RepositoryError::Unavailable.into())
    }

    /// In one transaction check the revision and all introduced pending IDs, write the
    /// document, consume those IDs and mark the retired references deleting, each with its
    /// own `store`, which can belong to another engine. A missing or
    /// claimed reservation is a conflict. An ambiguous transaction returns Unknown.
    /// Legacy hosts can still commit ordinary changes through `commit`.
    fn commit_secrets(
        &self,
        _commit: SettingsCommit<'_>,
        _introduced: &[SecretRef],
        _retired: &[SecretRef],
    ) -> Result<CommitOutcome, RepositoryError> {
        Err(RepositoryError::Unavailable)
    }

    /// At the checked revision, claim only eligible rows that `store`
    /// [`holds`](SecretBackendConfig::holds), skipping active writes and existing owners.
    /// **Match the exact store, not just its kind:** the reference's `backend` is
    /// `store.kind()`, and its `store` is [`store.store_id()`](SecretBackendConfig::store_id)
    /// or, for one saved before schema version 3, none. Another engine can use another
    /// folder or service of the same kind, where the entry would only seem to be deleted.
    /// Transition them to deleting before returning.
    /// A claim guard provides exclusive ownership across engines, independent of any DB
    /// transaction. Dropping it or a crash leaves unfinished deleting rows retryable. **A row
    /// without a store stays until a store reports that it
    /// [removed](crate::SecretDeletion::Removed) the entry**, so another engine's sweep can
    /// claim it again.
    fn claim_secret_cleanup(
        &self,
        _revision: u64,
        _store: &SecretBackendConfig,
        _scope: &CleanupScope,
    ) -> Result<Vec<CleanupClaim>, RepositoryError> {
        Ok(Vec::new())
    }

    /// Remove only this owner's deleting row after successful, idempotent backend deletion.
    fn finish_secret_cleanup(&self, _claim: &CleanupClaim) -> Result<(), RepositoryError> {
        Err(RepositoryError::Unavailable)
    }
}

/// The saved row. `Debug` hides the JSON.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredSettings {
    /// How many times it has been saved. It's only stored here, not in the JSON.
    pub revision: u64,
    /// The document, as the text that was saved.
    pub json: String,
}

impl fmt::Debug for StoredSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSettings")
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// A change to the saved row. `Debug` hides the JSON.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct SettingsCommit<'a> {
    /// The revision that the change was based on.
    pub expected_revision: u64,
    /// The new document. It has already been checked.
    pub json: &'a str,
}

impl<'a> SettingsCommit<'a> {
    /// A commit of this document, based on this revision.
    pub fn new(expected_revision: u64, json: &'a str) -> Self {
        Self {
            expected_revision,
            json,
        }
    }
}

impl fmt::Debug for SettingsCommit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsCommit")
            .field("expected_revision", &self.expected_revision)
            .finish_non_exhaustive()
    }
}

/// What happened to a save that didn't fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum CommitOutcome {
    /// It was saved.
    Saved,
    /// Nothing changed, because the row isn't the expected one. Load it again.
    Conflict,
    /// It may have been saved, or may still be. An example is a lost connection during the
    /// commit. **Never send the same save again.** Load the row, and compare its revision
    /// with the one that the save expected. A first save counts as expecting 0, and no row
    /// counts as 0 too.
    ///
    /// - **The same:** it's still unknown, because the save may still happen.
    /// - **Exactly 1 more:** it was saved if the JSON is exactly the same. Otherwise,
    ///   another save took its place, so it never will be.
    /// - **Higher:** something that only this save could add, such as a new account's
    ///   random ID, proves that it was saved. **If that's missing, it proves nothing,**
    ///   because a later save may have removed it.
    ///
    /// Unless it's certain that nothing was saved, keep whatever the save needs. **Always
    /// keep a new account's folder**, because another engine may have chosen it too.
    Unknown,
}

/// Why the store couldn't do something. **After a write, it means that nothing was saved.**
/// If that isn't certain, return [`CommitOutcome::Unknown`] instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    /// There's a row, but its columns can't be read. The JSON itself doesn't matter here.
    #[error("the saved agent settings can't be read")]
    Unreadable,
    /// The store doesn't work, for example because the database can't be opened.
    #[error("the agent settings store isn't available")]
    Unavailable,
}

/// Which journal rows a cleanup may claim. All three scopes exclude active operations.
#[derive(Debug)]
pub enum CleanupScope {
    /// Only these fresh IDs of an unsuccessful request. No minimum age.
    Reservations(Vec<SecretRef>),
    /// Only these replaced IDs already marked deleting. No minimum age.
    Retired(Vec<SecretRef>),
    /// All deleting rows and pending rows created on or before the cutoff.
    Recovery {
        /// Absent when the cutoff precedes the Unix epoch.
        pending_through: Option<SystemTime>,
    },
}

/// A durable deleting row and its transient exclusive ownership.
pub struct CleanupClaim {
    reference: SecretRef,
    _owner: Box<dyn Send>,
}
impl CleanupClaim {
    /// Wraps a repository-specific guard which releases ownership on drop.
    pub fn new(reference: SecretRef, owner: Box<dyn Send>) -> Self {
        Self {
            reference,
            _owner: owner,
        }
    }
    /// The only backend entry this claim authorizes deleting.
    pub fn reference(&self) -> &SecretRef {
        &self.reference
    }
}

/// Outcome of an unsuccessful reservation. An uncertain insertion never authorizes a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReserveError {
    /// Nothing was inserted, including on an ID collision.
    #[error(transparent)]
    Failed(#[from] RepositoryError),
    /// The caller lost the result of inserting its freshly generated ID.
    #[error("the secret reservation result is unknown")]
    Unknown,
}
