//! What a settings UI shows, as one versioned snapshot.
//!
//! [`StatusCoordinator::observe`](crate::StatusCoordinator::observe) reads the settings and
//! their checks together. [`SnapshotPublisher::publish`] builds the snapshot and gives it a
//! version. `snapshot/types.rs` has the JSON, `snapshot/build.rs` fills it in, and
//! `snapshot/response.rs` has the other responses.

mod build;
mod response;
mod types;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use crate::host::Host;
use crate::id::InstanceId;
use crate::status::{CheckFailure, CheckedStatus, StoredModelCache};
use crate::store::{LoadError, LoadedSettings};

pub use response::{AgentSettingsError, ErrorCode, MutationResponse};
pub use types::*;

/// The settings and what's known about their instances, all read together. It's the only
/// input for a snapshot, apart from the host.
#[derive(Debug)]
#[non_exhaustive]
pub struct ObservedSettings {
    /// What the load found.
    pub loaded: LoadedSettings,
    /// Whether this build has the host's secret store.
    pub secret_store_available: bool,
    /// The current checks. Instances that aren't checked, such as disabled ones, can be
    /// missing.
    pub instances: BTreeMap<InstanceId, ObservedInstance>,
}

impl ObservedSettings {
    /// Settings whose instances haven't been checked yet.
    pub fn new(loaded: LoadedSettings, secret_store_available: bool) -> Self {
        Self {
            loaded,
            secret_store_available,
            instances: BTreeMap::new(),
        }
    }

    /// Adds what's known about one instance. It must belong to these exact settings.
    #[must_use]
    pub fn with_instance(mut self, id: InstanceId, instance: ObservedInstance) -> Self {
        self.instances.insert(id, instance);
        self
    }
}

/// What's known about one instance now. `Debug` hides its results.
#[derive(Clone, Default)]
pub struct ObservedInstance {
    /// Its last finished check, if that's still current.
    pub status: Option<CheckedStatus>,
    /// Whether a status check is queued or running.
    pub checking: bool,
    /// Whether a model lookup is queued or running.
    pub looking_up: bool,
    /// Why its last model result couldn't be saved or read.
    pub model_error: Option<CheckFailure>,
    /// Its saved model result. A snapshot uses it only if it matches the status's
    /// [`model_fingerprint`](CheckedStatus::model_fingerprint).
    pub models: Option<StoredModelCache>,
}

impl fmt::Debug for ObservedInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObservedInstance")
            .field("checking", &self.checking)
            .field("looking_up", &self.looking_up)
            .finish_non_exhaustive()
    }
}

/// Why the settings and checks can't be read. It never holds a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ObserveError {
    /// The settings can't be loaded. **Locked settings aren't an error**, because they have
    /// their own snapshot.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// The coordinator has stopped.
    #[error("the check coordinator has stopped")]
    Stopped,
}

/// The system has no random numbers for a publisher's epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("random numbers aren't available")]
pub struct EpochUnavailable;

/// Builds snapshots and gives them versions. **Use one for each service, and publish every
/// snapshot with it**, including the ones in responses to changes.
///
/// The last snapshot stays in memory. It never has the value of a known secret, but plain
/// values in fields that this version doesn't know could be secrets. Showing those is a
/// deliberate decision for v1.
pub struct SnapshotPublisher {
    epoch: String,
    last: Mutex<Option<AgentSettingsSnapshot>>,
}

impl SnapshotPublisher {
    /// A publisher with a new random epoch.
    pub fn new() -> Result<Self, EpochUnavailable> {
        let mut bits = [0; 16];
        getrandom::fill(&mut bits).map_err(|_| EpochUnavailable)?;
        let epoch = format!("{:032x}", u128::from_ne_bytes(bits));
        Ok(Self::with_epoch(epoch))
    }

    /// Uses a fixed epoch. **This is only for tests.** In an app, a repeated epoch makes
    /// UIs ignore the snapshots after a restart.
    #[doc(hidden)]
    pub fn with_epoch(epoch: impl Into<String>) -> Self {
        Self {
            epoch: epoch.into(),
            last: Mutex::new(None),
        }
    }

    /// Reads, builds and versions one snapshot. `seq` increases only if it differs from the
    /// last one. After an error, the version stays the same.
    ///
    /// **`read` must do the whole read**, usually with
    /// [`observe`](crate::StatusCoordinator::observe). Only one runs at a time, so an older
    /// read can never get a newer `seq`. Never call this from inside `read`, or while
    /// holding a lock that `read` needs. It can block, and starts no checks itself.
    pub fn publish<E>(
        &self,
        host: &Host,
        read: impl FnOnce() -> Result<ObservedSettings, E>,
    ) -> Result<AgentSettingsSnapshot, E> {
        // A panic in `read` or the builder leaves the last snapshot as it was.
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let version = last.as_ref().map_or_else(
            || SnapshotVersion {
                epoch: self.epoch.clone(),
                seq: 0,
            },
            |last| last.version().clone(),
        );
        // It starts with the last version, so only other changes make a difference.
        let mut snapshot = build::snapshot(host, read()?, version);
        if last.as_ref() != Some(&snapshot) {
            snapshot.version_mut().seq += 1;
            *last = Some(snapshot.clone());
        }
        Ok(snapshot)
    }
}

impl fmt::Debug for SnapshotPublisher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotPublisher")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}
