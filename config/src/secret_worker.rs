//! Serialized backend I/O. Admission reserves room for a save's follow-up cleanup even
//! when the write times out and every other caller has filled the queue.
use crate::{CleanupScope, SecretError, SecretRef, SecretStore, SecretValue, SettingsStore};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

const CAPACITY: usize = 32;
const RECOVERY_INTERVAL: Duration = Duration::from_secs(60);
const PENDING_AGE: Duration = Duration::from_secs(600);

/// Time used for journal timestamps, recovery intervals and backend wait limits.
pub trait SecretClock: Send + Sync {
    /// Current wall time, comparable across engines.
    fn now(&self) -> SystemTime;
    /// Monotonic time for rate limiting, independent of changes to the system clock.
    fn instant(&self) -> Instant {
        Instant::now()
    }
    /// Maximum wait including queue time. Override only for tests.
    fn wait_limit(&self) -> Duration {
        Duration::from_secs(30)
    }
}
/// Production clock with a thirty-second backend deadline.
pub struct SystemSecretClock;
impl SecretClock for SystemSecretClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

type Job = Box<dyn FnOnce() + Send>;
#[derive(Default)]
struct Recovery {
    enabled: bool,
    queued: bool,
    last: Option<Instant>,
}
pub(crate) struct Worker {
    backend: Arc<dyn SecretStore>,
    pub clock: Arc<dyn SecretClock>,
    jobs: OnceLock<mpsc::SyncSender<Job>>,
    admission: Arc<AtomicUsize>,
    recovery: Mutex<Recovery>,
}
pub(crate) struct Ticket(Arc<AtomicUsize>);
impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
impl Worker {
    pub fn new(backend: Arc<dyn SecretStore>, clock: Arc<dyn SecretClock>) -> Self {
        Self {
            backend,
            clock,
            jobs: OnceLock::new(),
            admission: Arc::default(),
            recovery: Mutex::default(),
        }
    }
    fn enqueue(&self, job: Job) -> Result<(), SecretError> {
        let sender = self.jobs.get_or_init(|| {
            // Each admission can have a call and its cleanup queued simultaneously.
            // Recovery has one separate, coalesced slot.
            let (tx, rx) = mpsc::sync_channel::<Job>(2 * CAPACITY + 1);
            // A failed spawn disconnects the channel; ordinary settings can still be saved.
            let _ = std::thread::Builder::new()
                .name("secret-store".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                });
            tx
        });
        sender.try_send(job).map_err(|_| SecretError::Unavailable)
    }
    pub fn admit(&self) -> Result<Arc<Ticket>, SecretError> {
        self.admission
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < CAPACITY).then_some(n + 1)
            })
            .map(|_| Arc::new(Ticket(self.admission.clone())))
            .map_err(|_| SecretError::Unavailable)
    }
    pub fn call<T: Send + 'static>(
        &self,
        ticket: Arc<Ticket>,
        op: impl FnOnce(&dyn SecretStore) -> Result<T, SecretError> + Send + 'static,
    ) -> Result<T, SecretError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let limit = self.clock.wait_limit();
        let start = Instant::now();
        let backend = self.backend.clone();
        self.enqueue(Box::new(move || {
            let _ticket = ticket;
            // A queued request whose caller already timed out need never enter the store.
            if start.elapsed() < limit {
                let _ = tx.send(op(backend.as_ref()));
            }
        }))?;
        let result = rx
            .recv_timeout(limit.saturating_sub(start.elapsed()))
            .map_err(|_| SecretError::Unavailable)?;
        if start.elapsed() >= limit {
            return Err(SecretError::Unavailable);
        }
        result
    }
}
impl SettingsStore {
    /// Override the selected backend's implementation and clock, e.g. for an isolated
    /// host test. Configure the store before sharing it with callers.
    #[must_use]
    pub fn with_secret_store(
        mut self,
        backend: Arc<dyn SecretStore>,
        clock: Arc<dyn SecretClock>,
    ) -> Self {
        self.worker = Arc::new(Worker::new(backend, clock));
        self
    }
    /// Read one version on the worker, only if its recorded store is currently selected.
    pub fn read_secret(&self, reference: &SecretRef) -> Result<SecretValue, SecretError> {
        if self.host().config().secret_backend.kind() != reference.backend {
            return Err(SecretError::WrongBackend(reference.backend));
        }
        let id = reference.id.clone();
        self.worker
            .call(self.worker.admit()?, move |backend| backend.get(&id))
    }

    /// Run startup recovery once and enable recovery after subsequent successful saves.
    /// Constructors never start a sweep. Per-request cleanup runs independently.
    pub fn start_secret_recovery(&self) {
        self.schedule_recovery(true);
    }
    pub(crate) fn schedule_recovery(&self, start: bool) {
        let now = self.worker.clock.instant();
        {
            let mut state = self.worker.recovery.lock().unwrap();
            if start && state.enabled {
                return;
            }
            state.enabled |= start;
            if !state.enabled
                || state.queued
                || state
                    .last
                    .is_some_and(|last| now.saturating_duration_since(last) < RECOVERY_INTERVAL)
            {
                return;
            }
            state.queued = true;
        }
        let store = self.clone();
        let queued = self.worker.enqueue(Box::new(move || {
            let started = store.worker.clock.instant();
            store.worker.recovery.lock().unwrap().last = Some(started);
            let scope = CleanupScope::Recovery {
                pending_through: store.worker.clock.now().checked_sub(PENDING_AGE),
            };
            store.cleanup(&scope);
            store.worker.recovery.lock().unwrap().queued = false;
        }));
        if queued.is_err() {
            self.worker.recovery.lock().unwrap().queued = false;
        }
    }
    pub(crate) fn schedule_cleanup(&self, ticket: Arc<Ticket>, scopes: Vec<CleanupScope>) {
        let store = self.clone();
        let _ = self.worker.enqueue(Box::new(move || {
            let _ticket = ticket;
            for scope in scopes {
                store.cleanup(&scope);
            }
        }));
    }
    /// A claim fences a late commit. Check the current document again immediately
    /// before touching each backend entry, including ones left deleting by a crash.
    fn cleanup(&self, scope: &CleanupScope) {
        let repo = &self.repository;
        let backend = self.host().config().secret_backend.kind();
        let claims = loop {
            let Ok(Some(row)) = repo.load() else { return };
            if self.settings_in(&row).is_none() {
                return;
            }
            let Ok(claims) = repo.claim_secret_cleanup(row.revision, backend, scope) else {
                return;
            };
            // An intervening save can invalidate the revision checked by claim. Reload it
            // rather than leaving this request's cleanup for the next recovery sweep.
            if !claims.is_empty() || !matches!(repo.revision(),Ok(Some(rev)) if rev!=row.revision) {
                break claims;
            }
        };
        for claim in claims {
            let reference = claim.reference();
            let Ok(Some(row)) = repo.load() else { return };
            let Some(settings) = self.settings_in(&row) else {
                return;
            };
            if reference.backend != backend || settings.secrets().contains(reference) {
                continue;
            }
            if matches!(
                self.worker.backend.delete(&reference.id),
                Ok(()) | Err(SecretError::Missing)
            ) {
                let _ = repo.finish_secret_cleanup(&claim);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SecretBackendConfig;

    #[test]
    fn admission_is_bounded_and_late_work_retains_its_slot() {
        // Admission alone never starts a thread or opens this backend.
        let backend = SecretBackendConfig::OsKeychain {
            service: "unused".into(),
        }
        .store();
        let worker = Worker::new(backend, Arc::new(SystemSecretClock));
        let mut tickets: Vec<_> = (0..CAPACITY).map(|_| worker.admit().unwrap()).collect();
        let caller = tickets.pop().unwrap();
        let late = caller.clone();
        drop(caller);
        assert!(matches!(worker.admit(), Err(SecretError::Unavailable)));
        drop(late);
        assert!(worker.admit().is_ok());
    }
}
