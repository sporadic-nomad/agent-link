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
    /// It may have been saved, or may still be. **Load the row to find out, and never send
    /// the same save again.** An example is a lost connection during the commit.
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
