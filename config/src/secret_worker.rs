//! Serialized backend I/O. Admission reserves room for a save's follow-up cleanup even
//! when the write times out and every other caller has filled the queue.
use crate::{
    CleanupScope, SecretDeletion, SecretError, SecretRef, SecretStore, SecretValue, SettingsStore,
};
use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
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
    pub supported: bool,
    jobs: Mutex<Option<mpsc::SyncSender<Job>>>,
    retired: Mutex<BTreeSet<SecretRef>>,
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
            supported: backend.is_supported(),
            backend,
            clock,
            jobs: Mutex::default(),
            retired: Mutex::default(),
            admission: Arc::default(),
            recovery: Mutex::default(),
        }
    }
    /// Publish the sender only after the thread starts. A transient spawn error can
    /// be retried by any later request, including this save's cleanup.
    fn sender_or_start(
        &self,
        start: impl FnOnce() -> Result<mpsc::SyncSender<Job>, SecretError>,
    ) -> Result<mpsc::SyncSender<Job>, SecretError> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(sender) = jobs.as_ref() {
            return Ok(sender.clone());
        }
        let sender = start()?;
        *jobs = Some(sender.clone());
        Ok(sender)
    }

    fn enqueue(&self, job: Job) -> Result<(), SecretError> {
        let sender = self.sender_or_start(|| {
            // Reserve room for a call and its cleanup per ticket, plus the coalesced
            // recovery and removal-only jobs.
            let (tx, rx) = mpsc::sync_channel::<Job>(2 * CAPACITY + 2);
            std::thread::Builder::new()
                .name("secret-store".into())
                .spawn(move || {
                    for job in rx {
                        // Dropping a panicking host callback's reply sender wakes the
                        // caller. Other queued jobs can still use the same worker.
                        let _ = catch_unwind(AssertUnwindSafe(job));
                    }
                })
                .map_err(|_| SecretError::Unavailable)?;
            Ok(tx)
        })?;
        sender.try_send(job).map_err(|_| SecretError::Unavailable)
    }
    pub fn admit(&self) -> Result<Arc<Ticket>, SecretError> {
        #[allow(deprecated, reason = "try_update is unavailable on the Rust 1.85 MSRV")]
        self.admission
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < CAPACITY).then_some(n + 1)
            })
            .map(|_| Arc::new(Ticket(self.admission.clone())))
            .map_err(|_| SecretError::Unavailable)
    }
    /// Runs `op` on the worker. The caller waits up to the clock's limit, including queue
    /// time, and never past `deadline`. A caller with several calls passes one deadline, so
    /// their waits together stay within one limit.
    pub fn call_until<T: Send + 'static>(
        &self,
        ticket: Arc<Ticket>,
        deadline: Option<Instant>,
        op: impl FnOnce(&dyn SecretStore) -> Result<T, SecretError> + Send + 'static,
    ) -> Result<T, SecretError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let start = Instant::now();
        let limit = self
            .clock
            .wait_limit()
            .min(deadline.map_or(Duration::MAX, |d| d.saturating_duration_since(start)));
        if limit.is_zero() {
            return Err(SecretError::Unavailable);
        }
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
    /// Read one version on the worker, only if the selected store
    /// [`holds`](crate::SecretBackendConfig::holds) it. Otherwise, it's
    /// [`WrongBackend`](SecretError::WrongBackend), even with the same kind of store.
    pub fn read_secret(&self, reference: &SecretRef) -> Result<SecretValue, SecretError> {
        self.read_secret_until(reference, None)
    }
    pub(crate) fn read_secret_until(
        &self,
        reference: &SecretRef,
        deadline: Option<Instant>,
    ) -> Result<SecretValue, SecretError> {
        if !self.host().config().secret_backend.holds(reference) {
            return Err(SecretError::WrongBackend(reference.backend));
        }
        let id = reference.id.clone();
        self.worker
            .call_until(self.worker.admit()?, deadline, move |backend| {
                backend.get(&id)
            })
    }

    /// Run startup recovery once and enable recovery after subsequent successful saves.
    /// Constructors never start a sweep. Per-request cleanup runs independently.
    pub fn start_secret_recovery(&self) {
        self.schedule_recovery(true);
    }
    pub(crate) fn schedule_recovery(&self, start: bool) {
        if !self.worker.supported {
            return;
        }
        let now = self.worker.clock.instant();
        {
            let mut state = self.worker.recovery.lock().unwrap();
            if start && state.enabled && state.last.is_some() {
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
        // Release the slot on success, failed enqueue or a panic inside the job.
        struct Queued(Arc<Worker>);
        impl Drop for Queued {
            fn drop(&mut self) {
                self.0.recovery.lock().unwrap().queued = false;
            }
        }
        let queued = Queued(self.worker.clone());
        let _ = self.worker.enqueue(Box::new(move || {
            let _queued = queued;
            let started = store.worker.clock.instant();
            store.worker.recovery.lock().unwrap().last = Some(started);
            let scope = CleanupScope::Recovery {
                pending_through: store
                    .worker
                    .clock
                    .now()
                    .checked_sub(PENDING_AGE)
                    .filter(|t| *t >= SystemTime::UNIX_EPOCH),
            };
            store.cleanup(&scope);
        }));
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
    /// Removal-only saves can commit even while all caller slots are in use. Share one
    /// queue slot across those commits. The journal remains authoritative after a crash.
    pub(crate) fn schedule_retired(&self, refs: Vec<SecretRef>) {
        if !self.worker.supported {
            return;
        }
        let mut pending = self.worker.retired.lock().unwrap();
        let already_queued = !pending.is_empty();
        pending.extend(refs);
        if already_queued {
            return;
        }
        let store = self.clone();
        let result = self.worker.enqueue(Box::new(move || {
            let refs = std::mem::take(&mut *store.worker.retired.lock().unwrap());
            store.cleanup(&CleanupScope::Retired(refs.into_iter().collect()));
        }));
        if result.is_err() {
            pending.clear(); // Durable deleting rows remain eligible for recovery.
        }
    }

    /// A claim fences a late commit. Check the current document again immediately
    /// before touching each backend entry, including ones left deleting by a crash.
    /// Only the exact store may delete an entry: deleting a missing one succeeds, so
    /// another folder or service of the same kind would drop the row and keep the value.
    ///
    /// A reference saved before schema version 3 names no store, so any store of its kind
    /// deletes it. Only a store that removed something proves that it had it, so only then
    /// does its row go. Otherwise the row stays for the engine whose store has it.
    fn cleanup(&self, scope: &CleanupScope) {
        let repo = &self.repository;
        let store = &self.host().config().secret_backend;
        let claims = loop {
            let Ok(Some(row)) = repo.load() else { return };
            if self.settings_in(&row).is_none() {
                return;
            }
            let Ok(claims) = repo.claim_secret_cleanup(row.revision, store, scope) else {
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
            if !store.holds(reference) || settings.secrets().contains(reference) {
                continue;
            }
            let deleted = self.worker.backend.delete(&reference.id);
            let exact = reference.store.is_some();
            if matches!(
                (deleted, exact),
                (Ok(SecretDeletion::Removed), _)
                    | (Ok(SecretDeletion::Absent) | Err(SecretError::Missing), true)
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
    fn failed_thread_start_can_be_retried() {
        let backend = SecretBackendConfig::OsKeychain {
            service: "unused".into(),
        }
        .store();
        let worker = Worker::new(backend, Arc::new(SystemSecretClock));
        assert!(
            worker
                .sender_or_start(|| Err(SecretError::Unavailable))
                .is_err()
        );
        let (send, received) = mpsc::channel();
        worker
            .enqueue(Box::new(move || send.send(()).unwrap()))
            .unwrap();
        received.recv_timeout(Duration::from_secs(3)).unwrap();
    }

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
