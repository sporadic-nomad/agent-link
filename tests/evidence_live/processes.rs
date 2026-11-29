//! Follows the processes a test starts, including ones in other process groups, and
//! ends whatever is left.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::output::{Check, Label, Stop};

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A process identified by its PID and start time, so a reused PID never matches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Process {
    pid: i32,
    parent: i32,
    pub(super) group: i32,
    started: (u64, u64),
}

impl Process {
    /// Reads numbers only: never a name, arguments or environment. Zombies are gone.
    fn read(pid: i32) -> Option<Self> {
        // SAFETY: all-zero bytes are a valid `proc_bsdinfo`, which holds only integers.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is writable for exactly `size` bytes.
        let read = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        (read == size && info.pbi_status != libc::SZOMB).then_some(Self {
            pid,
            parent: info.pbi_ppid as i32,
            group: info.pbi_pgid as i32,
            started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        })
    }

    fn all() -> Vec<Self> {
        let mut pids = vec![0i32; 16 * 1024];
        let size = (pids.len() * std::mem::size_of::<i32>()) as libc::c_int;
        // SAFETY: `pids` is writable for exactly `size` bytes.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        pids.truncate(usize::try_from(n).unwrap_or(0));
        pids.into_iter().filter_map(Self::read).collect()
    }

    /// This process as it is now. Its group can have changed since it was first seen.
    fn current(self) -> Option<Self> {
        Self::read(self.pid).filter(|now| now.started == self.started)
    }
}

/// Follows every descendant of this test process, by parent and by process group. A
/// process that starts and detaches between two checks (5 ms apart) could be missed.
pub(super) struct Processes {
    pub(super) seen: Arc<Mutex<HashMap<i32, Process>>>,
    stop: Arc<AtomicBool>,
    poller: Option<JoinHandle<()>>,
}

impl Processes {
    pub(super) fn follow() -> Check<Self> {
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (map, stopped) = (Arc::clone(&seen), Arc::clone(&stop));
        let poller = std::thread::Builder::new()
            .name("evidence-processes".into())
            .spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    Self::update(&map);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
            .map_err(|_| Stop(Label::StartFailed))?;
        Ok(Self {
            seen,
            stop,
            poller: Some(poller),
        })
    }

    fn update(seen: &Mutex<HashMap<i32, Process>>) {
        let me = std::process::id() as i32;
        // SAFETY: `getpgrp` has no preconditions.
        let my_group = unsafe { libc::getpgrp() };
        let all = Process::all();
        let now: HashMap<i32, Process> = all.iter().map(|p| (p.pid, *p)).collect();
        let mut seen = lock(seen);
        loop {
            let ours = |pid: i32| {
                seen.get(&pid)
                    .is_some_and(|p| now.get(&pid).is_some_and(|n| n.started == p.started))
            };
            let groups: HashSet<i32> = seen
                .values()
                .filter(|p| ours(p.pid))
                .map(|p| now[&p.pid].group)
                .filter(|group| *group != my_group)
                .collect();
            let new: Vec<Process> = all
                .iter()
                .filter(|p| p.pid != me && !ours(p.pid))
                .filter(|p| p.parent == me || ours(p.parent) || groups.contains(&p.group))
                .copied()
                .collect();
            if new.is_empty() {
                return;
            }
            for process in new {
                seen.insert(process.pid, process);
            }
        }
    }

    pub(super) fn running(&self) -> Vec<Process> {
        Self::update(&self.seen);
        let seen = lock(&self.seen);
        seen.values().filter_map(|p| p.current()).collect()
    }

    fn wait_until_gone(&self, seconds: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(seconds);
        loop {
            if self.running().is_empty() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Gives children time to end by themselves, such as a helper that stops when its
    /// parent's pipe closes, then kills the rest. Returns how many it had to kill.
    pub(super) fn end_all(&self) -> Check<usize> {
        let mut killed = HashSet::new();
        if self.wait_until_gone(5) {
            return Ok(0);
        }
        // SAFETY: `getpgrp` has no preconditions.
        let my_group = unsafe { libc::getpgrp() };
        for _ in 0..5 {
            for process in self.running() {
                let Some(now) = process.current() else {
                    continue;
                };
                killed.insert(now.pid);
                // Only a group led by a process this test started is signalled whole.
                let group = now.group != my_group && lock(&self.seen).contains_key(&now.group);
                let target = if group { -now.group } else { now.pid };
                // SAFETY: `target` is a process or group this test started, checked just above.
                unsafe { libc::kill(target, libc::SIGKILL) };
            }
            if self.wait_until_gone(1) {
                return Ok(killed.len());
            }
        }
        Err(Stop(Label::ProcessesLeft))
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        let _ = self.end_all();
        self.stop.store(true, Ordering::Release);
        if let Some(poller) = self.poller.take() {
            let _ = poller.join();
        }
    }
}
