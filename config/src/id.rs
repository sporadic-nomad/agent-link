//! Checked IDs. The same rule covers roles, instances, MCP servers, secrets, field keys and
//! driver IDs.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The most characters an ID can have.
const MAX_ID: usize = 64;

/// The most characters a driver ID can have. An extra account's instance ID adds `_` and
/// 16 hex characters to it, and must still be a valid ID.
pub const MAX_DRIVER_ID: usize = MAX_ID - 17;

/// Whether `text` matches `^[a-z][a-z0-9_-]*$` and has at most 64 characters.
pub(crate) fn is_id(text: &str) -> bool {
    text.len() <= MAX_ID
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// The driver's part of an extra account's ID, which is followed by `_` and 16 hex digits.
/// `None` if `id` doesn't look like one. Driver IDs can't look like one either, so nobody
/// can mistake an account for a driver's built-in instance.
pub(crate) fn account_driver(id: &str) -> Option<&str> {
    let (driver, suffix) = id.rsplit_once('_')?;
    let is_hex = suffix
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (suffix.len() == 16 && is_hex).then_some(driver)
}

/// Text that isn't a valid ID. It never holds the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "an ID must start with a-z, contain only a-z, 0-9, _ and -, and have at most {MAX_ID} characters"
)]
pub struct InvalidId;

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Checks `id`, which must match `^[a-z][a-z0-9_-]{0,63}$`.
            pub fn new(id: impl Into<String>) -> Result<Self, InvalidId> {
                let id = id.into();
                if is_id(&id) { Ok(Self(id)) } else { Err(InvalidId) }
            }

            /// The ID as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;

            fn try_from(id: String) -> Result<Self, InvalidId> {
                Self::new(id)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_type! {
    /// A job that the host gives to an agent. The host chooses its roles.
    RoleId
}

id_type! {
    /// One configured agent. A driver's built-in instance has the driver's ID. An extra
    /// account has a random ID that starts with it.
    InstanceId
}

id_type! {
    /// An MCP server in the settings.
    McpServerId
}

id_type! {
    /// A secret in its store, but never its value. Each new value gets a new random ID.
    SecretId
}

id_type! {
    /// Which store of its kind has a secret: a fingerprint of the Keychain service or
    /// plaintext folder, from [`SecretBackendConfig::store_id`](crate::SecretBackendConfig::store_id).
    /// It never holds that name or path.
    SecretStoreId
}
