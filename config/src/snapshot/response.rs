//! What a change returns, and the errors that every settings request shares.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::AgentSettingsSnapshot;
use crate::check::{InvalidSettings, SettingsPlace};
use crate::id::InstanceId;
use crate::mutation::MutationError;

/// The response to a saved change. In JSON, the last two fields are there only if they
/// have a value. `Debug` hides the folders' paths.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationResponse {
    /// A snapshot from after the save. It can include later changes.
    pub snapshot: AgentSettingsSnapshot,
    /// The new account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_instance_id: Option<InstanceId>,
    /// A removed account's folders, as full paths, starting with the one that it used.
    /// **Show them to the operator, but never log them.**
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_folders: Vec<String>,
}

impl MutationResponse {
    /// Takes the last two from the [`MutationOutcome`](crate::MutationOutcome).
    pub fn new(
        snapshot: AgentSettingsSnapshot,
        created_instance_id: Option<InstanceId>,
        kept_folders: Vec<String>,
    ) -> Self {
        Self {
            snapshot,
            created_instance_id,
            kept_folders,
        }
    }
}

impl fmt::Debug for MutationResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MutationResponse")
            .field("snapshot", &self.snapshot)
            .field("created_instance_id", &self.created_instance_id)
            .finish_non_exhaustive()
    }
}

/// An error that a UI can act on. In JSON, the last two fields are there only if they have
/// a value. **The message must never have a value, path, login output or command.**
///
/// A host's API can add its own fields, so this is the only response type that ignores
/// unknown ones. They're lost if it's written again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettingsError {
    /// What kind of error it is.
    pub code: ErrorCode,
    /// Text for people.
    pub message: String,
    /// The saved field that it's about, such as `extra_args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// For [`RevisionConflict`](ErrorCode::RevisionConflict), the revision now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
}

/// Every kind of error. The host's own API can also return the ones that no change does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The input isn't valid.
    Invalid,
    /// Sign-in is required.
    Unauthorized,
    /// The origin or host isn't allowed.
    Forbidden,
    /// The item doesn't exist.
    NotFound,
    /// The change was based on an old revision. Reload first.
    RevisionConflict,
    /// The settings are damaged or too new.
    SettingsLocked,
    /// The conversation's original setup isn't available.
    ConversationReadOnly,
    /// The agent can't launch, or its extra accounts can't be created.
    AgentUnavailable,
    /// There were too many failed sign-in attempts.
    RateLimited,
    /// The chosen secret store isn't available.
    SecretStoreUnavailable,
}

impl AgentSettingsError {
    /// An error about no field or revision.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
            current_revision: None,
        }
    }

    /// The error for a failed change. **`None` means that the contract has no code for it**:
    /// the result isn't known, or the app's own storage or random numbers failed. Return
    /// the host's generic server error then. A UI must treat that as an unknown result,
    /// so it reloads before it saves anything else.
    pub fn from_mutation(error: &MutationError) -> Option<Self> {
        use ErrorCode as Code;
        use MutationError as E;
        let (code, place) = match error {
            E::InvalidRequest | E::McpUnavailable => (Code::Invalid, None),
            E::Rejected { place, .. } | E::Invalid(InvalidSettings { place, .. }) => {
                (Code::Invalid, Some(place))
            }
            E::NotFound(_) => (Code::NotFound, None),
            E::Conflict { .. } => (Code::RevisionConflict, None),
            E::Locked(_) => (Code::SettingsLocked, None),
            E::SecretStoreUnavailable => (Code::SecretStoreUnavailable, None),
            E::AccountBlocked(_) | E::AccountFolder(_) => (Code::AgentUnavailable, None),
            E::RandomUnavailable | E::Load(_) | E::Repository(_) | E::UnknownResult => {
                return None;
            }
        };
        let mut shown = Self::new(code, error.to_string());
        shown.field = place.and_then(|place| match place {
            SettingsPlace::Instance { field, .. } | SettingsPlace::McpServer { field, .. } => {
                Some((*field).to_owned())
            }
            SettingsPlace::Role(_) => Some("roles".to_owned()),
            SettingsPlace::Document | SettingsPlace::WholeInstance(_) => None,
        });
        if let E::Conflict { current_revision } = error {
            shown.current_revision = Some(*current_revision);
        }
        Some(shown)
    }
}
