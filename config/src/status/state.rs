//! Queue transitions under the coordinator mutex. Each enabled instance has at most
//! one queued status and one queued lookup. Superseded running work loses its serial.
use super::*;
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone)]
pub(super) enum Intent {
    StatusOnly,
    Auto,
    // Last observed revision with the old inputs.
    Changed(u64),
    SignIn,
    // A shared lookup can finish while the manual status is still running.
    Manual(Option<u64>),
}
impl Intent {
    pub fn merge(&mut self, new: Self) {
        use Intent::*;
        match (&*self, new) {
            (Changed(old), Changed(new)) => *self = Changed((*old).max(new)),
            (_, StatusOnly)
            | (Changed(_) | Manual(_) | SignIn, Auto)
            | (Manual(_) | SignIn, Changed(_))
            | (Manual(_), SignIn) => {}
            (_, new) => *self = new,
        }
    }
    pub fn forced(&self) -> bool {
        matches!(self, Self::Manual(_) | Self::SignIn)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Status,
    Models,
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
    pub version_unknown: bool,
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
    pub announced: Option<StoredModelCache>,
    pub announcing_status: Option<u64>,
    pub last_completed: Option<(u64, String)>,
    pub model_error: Option<CheckFailure>,
    pub input: String,
}
impl Slot {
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
    fn job(&mut self, id: &InstanceId, kind: Kind) -> u64 {
        self.next += 1;
        self.queue.push_back(Job {
            id: id.clone(),
            serial: self.next,
            kind,
        });
        self.next
    }
    pub fn request(&mut self, id: &InstanceId, intent: Intent) {
        if let Some(check) = self.slots.get_mut(id).and_then(|s| s.check.as_mut()) {
            check.intent.merge(intent);
            return;
        }
        let serial = self.job(id, Kind::Status);
        self.slots.get_mut(id).unwrap().check = Some(Check { serial, intent });
    }
    pub fn replace(&mut self, id: &InstanceId, reason: Intent) {
        self.queue.retain(|j| &j.id != id);
        let slot = self.slots.get_mut(id).unwrap();
        let mut intent = slot.withdraw().unwrap_or(Intent::StatusOnly);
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
        for slot in self.slots.values_mut() {
            slot.pending = slot.withdraw();
            if slot.status.take().is_some() || self.started {
                slot.pending.get_or_insert(Intent::Auto);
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
        version_unknown: bool,
        mut intent: Intent,
    ) {
        let slot = self.slots.get_mut(id).unwrap();
        if let Some(lookup) = slot.models.as_mut() {
            if lookup.key == key {
                lookup.version_unknown = version_unknown;
                lookup.intent.merge(intent);
                return;
            }
            let mut pending = lookup.intent.clone();
            pending.merge(intent);
            intent = pending;
        }
        // The shared process may have finished while the manual status was running.
        if let Intent::Manual(Some(serial)) = &intent {
            if slot
                .last_completed
                .as_ref()
                .is_some_and(|(started, seen)| started == serial && seen == &key)
            {
                return;
            }
        }
        self.cancel_models(id);
        let serial = self.job(id, Kind::Models);
        self.slots.get_mut(id).unwrap().models = Some(Lookup {
            serial,
            key,
            program,
            version_unknown,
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
            let mut slot = old.remove(id).unwrap_or_default();
            let changed = changes.as_ref().is_some_and(|d| d.checks.contains(id));
            let mut intent = slot.withdraw();
            if changed || (changes.is_none() && self.started) {
                slot.status = None;
                slot.model_error = None;
                if active {
                    let reason = match &changes {
                        Some(d) if d.launches.contains(id) => {
                            slot.last_key = None;
                            Intent::Changed(self.revision.unwrap())
                        }
                        _ => Intent::Auto,
                    };
                    intent.get_or_insert(Intent::StatusOnly).merge(reason);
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
