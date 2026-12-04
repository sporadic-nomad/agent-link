//! What a change returns, and the errors that every settings request shares.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::AgentSettingsSnapshot;
use crate::check::{InvalidSettings, SettingsPlace};
use crate::id::{InstanceId, McpServerId};
use crate::mutation::MutationError;
use crate::store::LoadError;

/// The response to a saved change. In JSON, all but the first field are there only if they
/// have a value. `Debug` hides the folders' paths.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationResponse {
    /// A snapshot from after the save. It can include later changes.
    pub snapshot: AgentSettingsSnapshot,
    /// The new account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_instance_id: Option<InstanceId>,
    /// The new MCP server, from [`created_mcp_server`](crate::MutationOutcome::created_mcp_server).
    /// Its ID is random and never used again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_mcp_server_id: Option<McpServerId>,
    /// A removed account's folders, as full paths, starting with the one that it used.
    /// **Show them to the operator, but never log them.**
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_folders: Vec<String>,
}

impl MutationResponse {
    /// Takes the account and folders from the [`MutationOutcome`](crate::MutationOutcome).
    pub fn new(
        snapshot: AgentSettingsSnapshot,
        created_instance_id: Option<InstanceId>,
        kept_folders: Vec<String>,
    ) -> Self {
        Self {
            snapshot,
            created_instance_id,
            created_mcp_server_id: None,
            kept_folders,
        }
    }

    /// Adds the new MCP server's ID, if the change added one.
    #[must_use]
    pub fn with_created_mcp_server_id(mut self, id: impl Into<Option<McpServerId>>) -> Self {
        self.created_mcp_server_id = id.into();
        self
    }
}

impl fmt::Debug for MutationResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MutationResponse")
            .field("snapshot", &self.snapshot)
            .field("created_instance_id", &self.created_instance_id)
            .field("created_mcp_server_id", &self.created_mcp_server_id)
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
    /// The agent can't launch, or an extra account can't be created. The main account may
    /// still work then.
    AgentUnavailable,
    /// There were too many failed sign-in attempts.
    RateLimited,
    /// The chosen secret store isn't available.
    SecretStoreUnavailable,
    /// The app failed, such as its storage, and the change wasn't saved. **Never use this
    /// if a change was saved, or could have been.** That includes when only building the
    /// response failed.
    Internal,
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

    /// The error for a failed change. **If a change's error has a code, the change wasn't
    /// saved.** Loading the settings may still have saved their first or upgraded document,
    /// and a failed new account can leave its folder.
    ///
    /// `None` is only for [`UnknownResult`](MutationError::UnknownResult). Return the host's
    /// generic server error then, without a code. A UI must treat any error without one as
    /// an unknown result, so it reloads before it saves anything else.
    ///
    /// **If a change was saved but its response can't be built, also return that generic
    /// error.**
    pub fn from_mutation(error: &MutationError) -> Option<Self> {
        use ErrorCode as Code;
        use MutationError as E;
        let (code, place) = match error {
            E::InvalidRequest => (Code::Invalid, None),
            E::Rejected { place, .. } | E::Invalid(InvalidSettings { place, .. }) => {
                (Code::Invalid, Some(place))
            }
            E::NotFound(_) => (Code::NotFound, None),
            E::Conflict { .. } => (Code::RevisionConflict, None),
            E::Locked(_) => (Code::SettingsLocked, None),
            E::SecretStoreUnavailable => (Code::SecretStoreUnavailable, None),
            E::AccountBlocked(_) | E::AccountFolder(_) => (Code::AgentUnavailable, None),
            E::RandomUnavailable | E::Load(_) | E::Repository(_) => (Code::Internal, None),
            E::UnknownResult => return None,
        };
        let message = match error {
            // Its own message is about the first or upgraded document, not this change.
            E::Load(LoadError::UnknownResult) => {
                "the settings couldn't be loaded, so this change wasn't saved".to_owned()
            }
            error => error.to_string(),
        };
        let mut shown = Self::new(code, message);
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
