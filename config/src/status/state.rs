//! Queue transitions under the coordinator mutex. Each enabled instance has at most
//! one queued status and one queued lookup. Superseded running work loses its serial.
use super::*;
use std::collections::{BTreeSet, VecDeque};

/// Independent reasons for work. A completed shared refresh or a signed-out check
/// can discharge one reason while another still requires a lookup.
#[derive(Clone, Copy, Default)]
pub(super) struct Intent {
    auto: bool,
    changed_since: Option<u64>,
    pub sign_in: bool,
    manual: Option<Manual>,
}
#[derive(Clone, Copy)]
enum Manual {
    Fresh,
    Shared(u64),
}
impl Intent {
    pub fn auto() -> Self {
        Self {
            auto: true,
            ..Self::default()
        }
    }
    pub fn changed(old: u64) -> Self {
        Self {
            changed_since: Some(old),
            ..Self::default()
        }
    }
    pub fn manual(serial: Option<u64>) -> Self {
        Self {
            manual: Some(serial.map_or(Manual::Fresh, Manual::Shared)),
            ..Self::default()
        }
    }
    pub fn sign_in() -> Self {
        Self {
            sign_in: true,
            ..Self::default()
        }
    }
    pub fn merge(&mut self, new: Self) {
        self.auto |= new.auto;
        self.sign_in |= new.sign_in;
        self.changed_since = self.changed_since.max(new.changed_since);
        self.manual = new.manual.or(self.manual);
    }
    pub fn forced(&self) -> bool {
        self.sign_in || self.manual.is_some()
    }
    pub fn wants_lookup(&self) -> bool {
        self.forced() || self.auto || self.changed_since.is_some()
    }
    pub fn accepts_row(&self, revision: u64) -> bool {
        !self.forced() && self.changed_since.is_none_or(|old| revision > old)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Status,
    Models,
}
/// A new account's version check. It has no instance, so it has its own queue.
pub(super) struct VersionJob {
    pub serial: u64,
    pub driver_id: String,
    /// When its caller stops waiting for a slot. A worker never starts it after that, even
    /// if it takes the queue's lock before the caller does.
    pub deadline: Option<Instant>,
}
/// Where a caller's version check is. Only its caller removes it, or shutdown.
pub(super) enum VersionWait {
    Queued,
    Running,
    Done(Result<Option<String>, CheckFailure>),
}
#[derive(Clone)]
pub(super) struct Job {
    pub id: InstanceId,
    pub serial: u64,
    pub kind: Kind,
}
pub(super) struct Check {
    pub serial: u64,
    pub intent: Intent,
}
#[derive(Clone)]
pub(super) struct Lookup {
    pub serial: u64,
    pub key: String,
    pub program: String,
    // Admission evidence belongs to this job even when a later status is inconclusive.
    // The version only counts for the file that it came from.
    pub checked: Checked,
    pub intent: Intent,
}
#[derive(Default)]
pub(super) struct Slot {
    pub check: Option<Check>,
    pub models: Option<Lookup>,
    pub status: Option<CheckedStatus>,
    pub checks_login: bool,
    pub pending: Option<Intent>,
    pub retried_program: bool,
    pub last_key: Option<String>,
    // Keep an observed version authoritative until its owed lookup is settled.
    pub owed_readable_key: Option<String>,
    pub announced: Option<StoredModelCache>,
    // The newest row that was read or saved, or that there was none. It's only for when a
    // read fails, so unlike `announced`, it never decides whether to send a notice.
    pub row: Option<StoredModelCache>,
    pub row_order: u64,
    // Whether an observation showed a check or lookup, and no notice has ended it since.
    // If so, its end needs a notice, even if it's withdrawn or nothing else changes.
    pub shown_check: bool,
    pub shown_lookup: bool,
    pub announcing_status: Option<u64>,
    pub last_completed: Option<(u64, String)>,
    pub model_error: Option<CheckFailure>,
    pub input: String,
}
impl Slot {
    /// Keep actionable triggers until discovery or a dependency is available again.
    pub fn defer_lookup(&mut self, intent: Intent) {
        if let Some(lookup) = &mut self.models {
            lookup.intent.merge(intent);
        } else if intent.wants_lookup() {
            self.pending.get_or_insert_default().merge(intent);
        }
    }

    /// For when a status notice is about to be sent. It also ends a lookup that was cancelled.
    pub fn announce_status(&mut self) {
        self.shown_check = false;
        self.shown_lookup &= self.models.is_some();
    }

    /// Keep a row, unless a newer one is already kept.
    pub fn keep_row(&mut self, order: u64, row: Option<&StoredModelCache>) {
        if order > self.row_order {
            self.row_order = order;
            self.row = row.cloned();
        }
    }

    /// Transfer all unfulfilled triggers before withdrawing their generations.
    fn withdraw(&mut self) -> Option<Intent> {
        let mut pending = self.pending.take();
        for next in [
            self.models.take().map(|m| m.intent),
            self.check.take().map(|c| c.intent),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(intent) = &mut pending {
                intent.merge(next);
            } else {
                pending = Some(next);
            }
        }
        self.announcing_status = None;
        pending
    }
}
#[derive(Default)]
pub(super) struct State {
    pub stopped: bool,
    pub suspended: bool,
    pub started: bool,
    pub active: bool,
    pub revision: Option<u64>,
    pub settings: Option<Arc<AgentSettings>>,
    pub slots: BTreeMap<InstanceId, Slot>,
    pub queue: VecDeque<Job>,
    // Workers take these before `queue`, because a person is waiting for each one.
    pub versions: VecDeque<VersionJob>,
    pub version_waits: BTreeMap<u64, VersionWait>,
    // Instances whose shown work was suspended. A worker sends each one's notice, because
    // whoever suspends the work can hold the publication gate.
    pub suspended_shown: BTreeSet<InstanceId>,
    pub running: usize,
    // Even when invalidated, let a running lookup exit before starting its replacement.
    pub model_workers: BTreeSet<InstanceId>,
    next: u64,
}
impl State {
    pub fn live(&self) -> Result<(), CheckFailure> {
        if self.stopped {
            Err(CheckFailure::Stopped)
        } else {
            Ok(())
        }
    }
    /// Removes the new accounts' version checks whose callers stopped waiting by `now`.
    /// Returns whether it removed any.
    pub fn drop_expired_versions(&mut self, now: Instant) -> bool {
        let before = self.versions.len();
        self.versions
            .retain(|job| job.deadline.is_none_or(|deadline| deadline > now));
        self.versions.len() != before
    }
    /// Whether any work or notice is queued or running.
    pub fn busy(&self) -> bool {
        !self.queue.is_empty()
            || !self.versions.is_empty()
            || !self.suspended_shown.is_empty()
            || self.running != 0
    }
    pub fn slot(&self, id: &InstanceId) -> Result<&Slot, CheckFailure> {
        self.live()?;
        if self.suspended {
            return Err(CheckFailure::Settings);
        }
        self.slots.get(id).ok_or(CheckFailure::Unavailable)
    }
    pub fn current(&self, job: &Job) -> bool {
        self.slots.get(&job.id).is_some_and(|s| match job.kind {
            Kind::Status => s.check.as_ref().is_some_and(|c| c.serial == job.serial),
            Kind::Models => s.models.as_ref().is_some_and(|c| c.serial == job.serial),
        })
    }
    /// A number that's higher than any earlier one, for jobs and model rows.
    pub fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    fn job(&mut self, id: &InstanceId, kind: Kind) -> u64 {
        let serial = self.next();
        self.queue.push_back(Job {
            id: id.clone(),
            serial,
            kind,
        });
        serial
    }
    pub fn request(&mut self, id: &InstanceId, reason: Intent) {
        let slot = self.slots.get_mut(id).unwrap();
        let mut intent = slot.pending.take().unwrap_or_default();
        intent.merge(reason);
        if let Some(check) = &mut slot.check {
            check.intent.merge(intent);
            return;
        }
        let serial = self.job(id, Kind::Status);
        self.slots.get_mut(id).unwrap().check = Some(Check { serial, intent });
    }
    pub fn replace(&mut self, id: &InstanceId, reason: Intent) {
        self.queue.retain(|j| &j.id != id);
        let slot = self.slots.get_mut(id).unwrap();
        let mut intent = slot.withdraw().unwrap_or_default();
        intent.merge(reason);
        if self.suspended {
            slot.pending = Some(intent);
        } else {
            self.request(id, intent);
        }
    }

    /// Keep the last readable document for reconciliation, but fence every job.
    pub fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        self.queue.clear();
        for (id, slot) in &mut self.slots {
            let shown_check = std::mem::take(&mut slot.shown_check);
            if std::mem::take(&mut slot.shown_lookup) || shown_check {
                self.suspended_shown.insert(id.clone());
            }
            slot.pending = slot.withdraw();
            if slot.status.take().is_some() || self.started {
                slot.pending.get_or_insert(Intent::auto());
            }
        }
        self.suspended = true;
    }
    pub fn cancel_models(&mut self, id: &InstanceId) {
        self.queue.retain(|j| &j.id != id || j.kind != Kind::Models);
        self.slots.get_mut(id).unwrap().models = None;
    }
    pub fn lookup(
        &mut self,
        id: &InstanceId,
        key: String,
        program: String,
        checked: Checked,
        mut intent: Intent,
    ) {
        let slot = self.slots.get_mut(id).unwrap();
        if let Some(Manual::Shared(serial)) = intent.manual {
            if slot
                .last_completed
                .as_ref()
                .is_some_and(|(done, seen)| *done == serial && seen == &key)
            {
                intent.manual = None;
            }
        }
        if !intent.wants_lookup() {
            return;
        }
        if checked.version.is_some() {
            slot.owed_readable_key = Some(key.clone());
        }
        if let Some(lookup) = slot.models.as_mut() {
            if lookup.key == key {
                if checked.version.is_some() {
                    lookup.checked = checked;
                }
                lookup.intent.merge(intent);
                return;
            }
            let mut pending = lookup.intent;
            pending.merge(intent);
            intent = pending;
        }
        self.cancel_models(id);
        let serial = self.job(id, Kind::Models);
        self.slots.get_mut(id).unwrap().models = Some(Lookup {
            serial,
            key,
            program,
            checked,
            intent,
        });
    }
    /// Completed observations can survive unrelated revisions. In-flight observations
    /// never do, including on an appearance-only save.
    pub fn install(&mut self, host: &Host, revision: u64, settings: AgentSettings) {
        let changes = self
            .settings
            .as_ref()
            .map(|old| reconcile_with_drivers(old, &settings, host.drivers()));
        self.queue.clear();
        let mut old = std::mem::take(&mut self.slots);
        let active = self.started || self.active;
        for (id, it) in &settings.instances {
            if !it.enabled || it.driver(host.drivers()).is_none() {
                continue;
            }
            // A read for an earlier instance with this ID is older than the new slot.
            let mut slot = old.remove(id).unwrap_or_else(|| Slot {
                row_order: self.next,
                ..Slot::default()
            });
            let changed = changes.as_ref().is_some_and(|d| d.checks.contains(id));
            // A deferred trigger waits for the next requested check. A presentation
            // edit by itself only replaces work that was already queued or running.
            let mut intent = if self.suspended || slot.check.is_some() || slot.models.is_some() {
                slot.withdraw()
            } else {
                None
            };
            if changed || (changes.is_none() && self.started) {
                slot.status = None;
                slot.model_error = None;
                if active {
                    let reason = match &changes {
                        Some(d) if d.launches.contains(id) => {
                            slot.last_key = None;
                            slot.owed_readable_key = None;
                            Intent::changed(self.revision.unwrap())
                        }
                        _ => Intent::auto(),
                    };
                    intent.get_or_insert_default().merge(reason);
                }
            }
            slot.input = crate::reconcile::input_key(&settings, id, host.drivers()).unwrap();
            self.slots.insert(id.clone(), slot);
            if let Some(intent) = intent {
                self.request(id, intent);
            }
        }
        self.suspended = false;
        self.revision = Some(revision);
        self.settings = Some(Arc::new(settings));
    }
    pub fn take(&mut self) -> Option<Job> {
        let pos = self.queue.iter().position(|j| {
            j.kind == Kind::Status
                || (!self.model_workers.contains(&j.id)
                    && self.slots[&j.id].announcing_status.is_none())
        })?;
        let job = self.queue.remove(pos)?;
        if job.kind == Kind::Models {
            self.model_workers.insert(job.id.clone());
        }
        self.running += 1;
        Some(job)
    }
}

#[cfg(test)]
#[test]
fn a_worker_never_takes_a_version_check_whose_caller_stopped_waiting() {
    let now = Instant::now();
    let job = |serial, deadline| VersionJob {
        serial,
        driver_id: "claude".into(),
        deadline,
    };
    let mut state = State::default();
    state.versions.extend([
        job(1, Some(now)),
        job(2, Some(now + std::time::Duration::from_secs(1))),
        job(3, None),
        job(4, now.checked_sub(std::time::Duration::from_secs(1))),
    ]);
    assert!(state.drop_expired_versions(now));
    let left: Vec<_> = state.versions.iter().map(|job| job.serial).collect();
    assert_eq!(left, [2, 3]);
    assert!(!state.drop_expired_versions(now));
}
