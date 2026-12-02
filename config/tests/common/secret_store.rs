//! A controllable substitute for the configured backend. It never opens a keychain.
use agent_link_config::{SecretDeletion, SecretError, SecretId, SecretStore, SecretValue};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[derive(Default)]
pub struct MemorySecrets {
    pub unavailable: AtomicBool,
    pub reads: AtomicUsize,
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
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(SecretError::Unavailable);
        }
        self.values
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .map(SecretValue::new)
            .ok_or(SecretError::Missing)
    }
    fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError> {
        Ok(match self.values.lock().unwrap().remove(id) {
            Some(_) => SecretDeletion::Removed,
            None => SecretDeletion::Absent,
        })
    }
}
pub fn memory() -> Arc<dyn SecretStore> {
    Arc::new(MemorySecrets::default())
}
