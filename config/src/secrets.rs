//! Versioned secret values. Backends are synchronous and never select a fallback.
#[cfg(all(target_os = "macos", feature = "keychain"))]
mod keychain;
mod plaintext;
use crate::{SecretBackendConfig, SecretBackendKind, SecretId, SecretRef, SecretStoreId};
use sha2::{Digest, Sha256};
use std::{fmt, sync::Arc};

/// Sensitive text. Only code materializing a launch or persisting a secret needs the text.
pub struct SecretValue(String);
impl SecretValue {
    /// Takes ownership of sensitive text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
    /// Borrows the contents. Never log the result.
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([redacted])")
    }
}

/// Safe to return or log. OS and credential-provider errors may contain private data.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum SecretError {
    /// The backend failed, timed out or has no capacity.
    #[error("the secret store isn't available")]
    Unavailable,
    /// The referenced value no longer exists.
    #[error("the secret is missing")]
    Missing,
    /// The reference belongs to a different configured backend.
    #[error("the secret uses a different store ({0:?})")]
    WrongBackend(SecretBackendKind),
}

/// What a [`SecretStore::delete`] that worked found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretDeletion {
    /// It removed the value or a partly written one, so this store had the ID.
    Removed,
    /// Nothing was there.
    Absent,
}

/// Synchronous operations on a single backend. A write uses a freshly reserved ID.
/// After a failed write, delete must also remove any partially written value.
pub trait SecretStore: Send + Sync {
    /// Whether this build implements the backend. This is a fixed capability and must not perform I/O.
    fn is_supported(&self) -> bool {
        true
    }
    /// Writes one value and makes it durable before returning success.
    fn put(&self, id: &SecretId, value: &SecretValue) -> Result<(), SecretError>;
    /// Reads the exact ID or reports that it is missing.
    fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError>;
    /// Deletes the secret and its staging file, if any. Missing is success, as
    /// [`Absent`](SecretDeletion::Absent). **Return [`Removed`](SecretDeletion::Removed)
    /// only if something was there**: for a reference saved before schema version 3, that's
    /// the only evidence that this store had it, so its cleanup can finish.
    fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError>;
}

impl SecretBackendConfig {
    /// The backend recorded with each new secret.
    pub fn kind(&self) -> SecretBackendKind {
        match self {
            Self::OsKeychain { .. } => SecretBackendKind::OsKeychain,
            Self::PlaintextFile { .. } => SecretBackendKind::PlaintextFile,
        }
    }

    /// The exact store, recorded with each new secret: a SHA-256 fingerprint of the kind
    /// and the service name or folder path, exactly as configured. It never holds them.
    /// **Any other text is another store**, even a path to the same folder.
    pub fn store_id(&self) -> SecretStoreId {
        let mut hash = Sha256::new();
        match self {
            Self::OsKeychain { service } => {
                hash.update(b"os_keychain\0");
                hash.update(service.as_bytes());
            }
            Self::PlaintextFile { folder } => {
                hash.update(b"plaintext_file\0");
                hash.update(folder.as_os_str().as_encoded_bytes());
            }
        }
        let digest: [u8; 16] = hash.finalize()[..16].try_into().expect("16 bytes");
        let id = format!("st_{:032x}", u128::from_be_bytes(digest));
        SecretStoreId::new(id).expect("hex store ID")
    }

    /// Whether this store has `reference`, so that it may read or delete it: the same kind,
    /// and the same [`store_id`](Self::store_id). A reference without one, saved before
    /// schema version 3, belongs to any store of its kind. **Its cleanup only finishes in
    /// a store that [removed](SecretDeletion::Removed) it**, because it can be in another.
    pub fn holds(&self, reference: &SecretRef) -> bool {
        reference.backend == self.kind()
            && reference
                .store
                .as_ref()
                .is_none_or(|store| *store == self.store_id())
    }
    /// Constructs only the selected backend. No credential or filesystem access yet.
    pub fn store(&self) -> Arc<dyn SecretStore> {
        match self {
            Self::PlaintextFile { folder } => Arc::new(plaintext::Plaintext(folder.clone())),
            #[cfg(all(target_os = "macos", feature = "keychain"))]
            Self::OsKeychain { service } => Arc::new(keychain::Keychain::new(service.clone())),
            #[cfg(not(all(target_os = "macos", feature = "keychain")))]
            Self::OsKeychain { .. } => Arc::new(Unavailable),
        }
    }
}
#[cfg(not(all(target_os = "macos", feature = "keychain")))]
struct Unavailable;
#[cfg(not(all(target_os = "macos", feature = "keychain")))]
impl SecretStore for Unavailable {
    fn is_supported(&self) -> bool {
        false
    }
    fn put(&self, _: &SecretId, _: &SecretValue) -> Result<(), SecretError> {
        Err(SecretError::Unavailable)
    }
    fn get(&self, _: &SecretId) -> Result<SecretValue, SecretError> {
        Err(SecretError::Unavailable)
    }
    fn delete(&self, _: &SecretId) -> Result<SecretDeletion, SecretError> {
        Err(SecretError::Unavailable)
    }
}

pub(crate) fn new_reference(
    store: &SecretBackendConfig,
) -> Result<SecretRef, crate::MutationError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| crate::MutationError::RandomUnavailable)?;
    let id =
        SecretId::new(format!("s_{:032x}", u128::from_be_bytes(bytes))).expect("hex secret ID");
    Ok(SecretRef {
        id,
        backend: store.kind(),
        store: Some(store.store_id()),
    })
}
