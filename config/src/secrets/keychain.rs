//! A private store instance. The provider may block for an OS prompt.
use super::*;
use keyring_core::{CredentialStore, Entry, Error};

pub(super) struct Keychain {
    service: String,
    open: fn() -> keyring_core::Result<Arc<CredentialStore>>,
}
impl Keychain {
    pub(super) fn new(service: String) -> Self {
        Self {
            service,
            open: || Ok(apple_native_keyring_store::keychain::Store::new()?),
        }
    }
    fn entry(&self, id: &SecretId) -> Result<Entry, SecretError> {
        let store = (self.open)().map_err(|_| SecretError::Unavailable)?;
        Entry::new_in_store(&store, &self.service, id.as_str())
            .map_err(|_| SecretError::Unavailable)
    }
}
fn read(entry: &Entry) -> Result<SecretValue, SecretError> {
    entry
        .get_password()
        .map(SecretValue::new)
        .map_err(|e| match e {
            Error::NoEntry => SecretError::Missing,
            _ => SecretError::Unavailable,
        })
}
fn write(entry: &Entry, value: &SecretValue) -> Result<(), SecretError> {
    entry
        .set_password(value.expose())
        .map_err(|_| SecretError::Unavailable)
}
fn delete(entry: &Entry) -> Result<SecretDeletion, SecretError> {
    match entry.delete_credential() {
        Ok(()) => Ok(SecretDeletion::Removed),
        Err(Error::NoEntry) => Ok(SecretDeletion::Absent),
        Err(_) => Err(SecretError::Unavailable),
    }
}
impl SecretStore for Keychain {
    fn put(&self, id: &SecretId, v: &SecretValue) -> Result<(), SecretError> {
        write(&self.entry(id)?, v)
    }
    fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError> {
        read(&self.entry(id)?)
    }
    fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError> {
        delete(&self.entry(id)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_mock_entry_handles_values_missing_and_deletion() {
        // The core mock retains values on the entry itself.
        let backend = Keychain {
            service: "test".into(),
            open: || Ok(keyring_core::mock::Store::new()?),
        };
        let entry = backend.entry(&SecretId::new("one").unwrap()).unwrap();
        assert_eq!(read(&entry).unwrap_err(), SecretError::Missing);
        write(&entry, &SecretValue::new("private")).unwrap();
        assert_eq!(read(&entry).unwrap().expose(), "private");
        let mock = entry
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .unwrap();
        let fail = || mock.set_error(Error::Invalid("mock".into(), "injected failure".into()));
        fail();
        assert_eq!(read(&entry).unwrap_err(), SecretError::Unavailable);
        fail();
        assert_eq!(
            write(&entry, &SecretValue::new("other")).unwrap_err(),
            SecretError::Unavailable
        );
        fail();
        assert_eq!(delete(&entry).unwrap_err(), SecretError::Unavailable);
        assert_eq!(read(&entry).unwrap().expose(), "private");
        assert_eq!(delete(&entry).unwrap(), SecretDeletion::Removed);
        assert_eq!(delete(&entry).unwrap(), SecretDeletion::Absent);
        assert_eq!(read(&entry).unwrap_err(), SecretError::Missing);
    }
}
