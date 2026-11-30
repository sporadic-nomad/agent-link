//! A controllable substitute for the configured backend. It never opens a keychain.
use agent_link_config::{SecretError, SecretId, SecretStore, SecretValue};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct MemorySecrets {
    pub values: Mutex<BTreeMap<SecretId, String>>,
}

impl SecretStore for MemorySecrets {
    fn put(&self, id: &SecretId, value: &SecretValue) -> Result<(), SecretError> {
        self.values
            .lock()
            .unwrap()
            .insert(id.clone(), value.expose().to_owned());
        Ok(())
    }
    fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError> {
        self.values
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .map(SecretValue::new)
            .ok_or(SecretError::Missing)
    }
    fn delete(&self, id: &SecretId) -> Result<(), SecretError> {
        self.values.lock().unwrap().remove(id);
        Ok(())
    }
}
pub fn memory() -> Arc<dyn SecretStore> {
    Arc::new(MemorySecrets::default())
}
