//! Where the host keeps the saved document. This crate never opens a database itself.

use std::fmt;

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
