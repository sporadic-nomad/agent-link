//! Queue transitions under the coordinator mutex. Each enabled instance has at most
//! one queued status and one queued lookup. Superseded running work loses its serial.
use super::*;
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone)]
pub(super) enum Intent {
    Auto,
    Changed,
    // Captured at admission. A lookup can finish while the manual status is still running.
    Manual(Option<u64>),
    SignIn(bool),
}
impl Intent {
    fn merge(&mut self, new: Self) {
        match (&self, &new) {
            (_, Self::Auto) | (Self::Manual(_) | Self::SignIn(_), Self::Changed) => {}
            _ => *self = new,
        }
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
    pub intent: Intent,
}
#[derive(Default)]
pub(super) struct Slot {
    pub check: Option<Check>,
    pub models: Option<Lookup>,
    pub status: Option<CheckedStatus>,
    pub last_started: Option<(u64, String)>,
    pub model_error: Option<CheckFailure>,
    pub input: String,
}
#[derive(Default)]
pub(super) struct State {
    pub stopped: bool,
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
    pub fn cancel(&mut self, id: &InstanceId) {
        self.queue.retain(|j| &j.id != id);
        if let Some(slot) = self.slots.get_mut(id) {
            slot.check = None;
            slot.models = None;
        }
    }
    pub fn cancel_models(&mut self, id: &InstanceId) {
        self.queue.retain(|j| &j.id != id || j.kind != Kind::Models);
        self.slots.get_mut(id).unwrap().models = None;
    }
    pub fn lookup(&mut self, id: &InstanceId, key: String, intent: Intent) {
        let slot = self.slots.get_mut(id).unwrap();
        if let Some(lookup) = slot.models.as_mut() {
            if lookup.key == key {
                lookup.intent.merge(intent);
                return;
            }
        }
        // The shared process may have finished while the manual status was running.
        if let Intent::Manual(Some(serial)) = &intent {
            if slot
                .last_started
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
            intent,
        });
    }
    /// Completed observations can survive unrelated revisions. In-flight observations
    /// never do, including on an appearance-only save.
    pub fn install(&mut self, host: &Host, revision: u64, settings: AgentSettings) {
        let changes = self.settings.as_ref().map(|old| reconcile(old, &settings));
        self.queue.clear();
        let mut old = std::mem::take(&mut self.slots);
        let active = self.started || self.active;
        for (id, it) in &settings.instances {
            if !it.enabled || it.driver(host.drivers()).is_none() {
                continue;
            }
            let mut slot = old.remove(id).unwrap_or_default();
            let changed = changes.as_ref().is_some_and(|d| d.checks.contains(id));
            let mut intent = slot.check.take().map(|c| c.intent);
            if let Some(model) = slot.models.take() {
                intent.get_or_insert(model.intent);
            }
            if changed || (changes.is_none() && self.started) {
                slot.status = None;
                slot.model_error = None;
                if active {
                    intent.get_or_insert(Intent::Changed);
                }
            }
            slot.input = crate::reconcile::input_key(&settings, id).unwrap();
            self.slots.insert(id.clone(), slot);
            if let Some(intent) = intent {
                self.request(id, intent);
            }
        }
        self.revision = Some(revision);
        self.settings = Some(Arc::new(settings));
    }
    pub fn take(&mut self) -> Option<Job> {
        let pos = self
            .queue
            .iter()
            .position(|j| j.kind == Kind::Status || !self.model_workers.contains(&j.id))?;
        let job = self.queue.remove(pos)?;
        if job.kind == Kind::Models {
            self.model_workers.insert(job.id.clone());
        }
        self.running += 1;
        Some(job)
    }
}
