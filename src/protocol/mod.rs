//! Wire-independent bounded lifecycle primitives. Provider routing stays in adapters.
//! No host callbacks or wake functions run under these locks.
//!
//! With `session` and `tokio`, the session facade's async adapters also wait here without
//! a thread: a [`Completion`] wakes its waiting tasks once it settles, and a [`Queue`]
//! wakes its one polling consumer after each push and at close. Wakers are always woken
//! after the lock that guards the change is released.

#[cfg(any(feature = "codex", feature = "acp", feature = "pi"))]
mod pending;
#[cfg(any(feature = "codex", feature = "acp", feature = "pi"))]
pub(crate) use pending::{Pending, admit};

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
#[cfg(all(feature = "session", feature = "tokio"))]
use std::task::{Context, Poll, Waker};
use std::time::Instant;

#[cfg(all(
    test,
    any(feature = "codex", feature = "acp", feature = "claude", feature = "pi")
))]
use crossbeam_channel::bounded;
#[cfg(test)]
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Completion<T> {
    value: Mutex<Option<Arc<T>>>,
    changed: Condvar,
    /// Wakes every task in [`settled`](Self::settled) once the value is set.
    #[cfg(all(feature = "session", feature = "tokio"))]
    tasks: tokio::sync::Notify,
    #[cfg(test)]
    before_finish: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl<T> Completion<T> {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(None),
            changed: Condvar::new(),
            #[cfg(all(feature = "session", feature = "tokio"))]
            tasks: tokio::sync::Notify::new(),
            #[cfg(test)]
            before_finish: Mutex::new(None),
        })
    }

    pub(crate) fn finish(&self, value: T) {
        if self.set(value) {
            self.wake();
        }
    }

    /// Sets the value unless there is one, and tells whether it did. Blocked waiters see
    /// it at once; waiting tasks only after [`wake`](Self::wake). For a caller that
    /// decides the value under a lock of its own, where no task may be woken:
    /// [`finish`](Self::finish) is both steps.
    pub(crate) fn set(&self, value: T) -> bool {
        #[cfg(test)]
        {
            let pause = lock(&self.before_finish).take();
            if let Some((entered, resume)) = pause {
                let _ = entered.send(());
                // Dropping the sender also releases the worker on test failure.
                assert!(
                    !matches!(
                        resume.recv_timeout(std::time::Duration::from_secs(10)),
                        Err(RecvTimeoutError::Timeout)
                    ),
                    "completion publication pause timed out"
                );
            }
        }
        let mut slot = lock(&self.value);
        if slot.is_some() {
            return false;
        }
        *slot = Some(Arc::new(value));
        self.changed.notify_all();
        true
    }

    /// Wakes the tasks that wait for a value that [`set`](Self::set) has set. Never under
    /// a lock: a waker is the host's code.
    pub(crate) fn wake(&self) {
        #[cfg(all(feature = "session", feature = "tokio"))]
        self.tasks.notify_waiters();
    }

    /// The value, waiting without a thread until it is set. Holds no lock across the
    /// await, and dropping the future changes nothing.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) async fn settled(&self) -> Arc<T> {
        loop {
            // Created before the check: `notify_waiters` reaches every `Notified` that
            // exists at the call, polled or not.
            let finished = self.tasks.notified();
            if let Some(value) = self.get() {
                return value;
            }
            finished.await;
        }
    }

    #[cfg(all(
        test,
        any(feature = "codex", feature = "acp", feature = "claude", feature = "pi")
    ))]
    pub(crate) fn pause_next_finish(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, paused) = bounded(1);
        let (resume, released) = bounded(1);
        *lock(&self.before_finish) = Some((entered, released));
        (paused, resume)
    }

    pub(crate) fn get(&self) -> Option<Arc<T>> {
        lock(&self.value).clone()
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Option<Arc<T>> {
        let mut slot = lock(&self.value);
        loop {
            if slot.is_some() {
                return slot.clone();
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            slot = self
                .changed
                .wait_timeout(slot, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct QueueState<T> {
    items: VecDeque<(T, usize)>,
    bytes: usize,
    closed: bool,
}

/// One consumer; storage is released on pop, never on a separate acknowledgement.
pub(crate) struct Queue<T> {
    state: Mutex<QueueState<T>>,
    ready: Condvar,
    /// The waker of the last [`poll_recv`](Self::poll_recv) that may still be pending. A
    /// leaf lock: it's never held with `state`, and no waker runs under it.
    #[cfg(all(feature = "session", feature = "tokio"))]
    poller: Mutex<Option<Waker>>,
    max_items: usize,
    max_bytes: usize,
}

impl<T> Queue<T> {
    pub(crate) fn new(max_items: usize, max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            ready: Condvar::new(),
            #[cfg(all(feature = "session", feature = "tokio"))]
            poller: Mutex::new(None),
            max_items,
            max_bytes,
        })
    }

    pub(crate) fn push(&self, item: T, bytes: usize) -> bool {
        {
            let mut state = lock(&self.state);
            if state.closed
                || state.items.len() >= self.max_items
                || bytes > self.max_bytes - state.bytes
            {
                return false;
            }
            state.items.push_back((item, bytes));
            state.bytes += bytes;
            self.ready.notify_one();
        }
        #[cfg(all(feature = "session", feature = "tokio"))]
        self.wake_poller();
        true
    }

    /// Pops without blocking: `Pending` while the queue is empty and open, after
    /// registering `cx`'s waker, which the next push or the close wakes. Registering comes
    /// first, so a push after the check can't be missed. Only the latest waker is kept:
    /// one consumer polls at a time.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let registered = lock(&self.poller)
            .as_ref()
            .is_some_and(|waker| waker.will_wake(cx.waker()));
        if !registered {
            let waker = cx.waker().clone();
            // The replaced waker is dropped after the lock is released.
            let replaced = lock(&self.poller).replace(waker);
            drop(replaced);
        }
        let mut state = lock(&self.state);
        if let Some((item, bytes)) = state.items.pop_front() {
            state.bytes -= bytes;
            return Poll::Ready(Some(item));
        }
        if state.closed {
            return Poll::Ready(None);
        }
        Poll::Pending
    }

    /// Wakes the registered poller, if any, outside every lock.
    #[cfg(all(feature = "session", feature = "tokio"))]
    fn wake_poller(&self) {
        let waker = lock(&self.poller).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn recv_until(&self, deadline: Instant) -> Option<T> {
        let mut state = lock(&self.state);
        loop {
            if let Some((item, bytes)) = state.items.pop_front() {
                state.bytes -= bytes;
                return Some(item);
            }
            if state.closed {
                return None;
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            state = self
                .ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(crate) fn close(&self) {
        lock(&self.state).closed = true;
        self.ready.notify_all();
        #[cfg(all(feature = "session", feature = "tokio"))]
        self.wake_poller();
    }
}

/// The waits without a thread, polled by hand with wakers that count their wake-ups.
#[cfg(all(test, feature = "session", feature = "tokio"))]
mod async_tests {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    use super::*;

    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Count {
        fn get(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn counter() -> (Arc<Count>, Waker) {
        let count = Arc::new(Count::default());
        (Arc::clone(&count), Waker::from(count))
    }

    /// A pending poll takes nothing and is woken by the next push; a woken poll that is
    /// never repeated leaves the item for the next receive, blocking or not, in order.
    #[test]
    fn a_poll_takes_only_what_it_returns() {
        let queue = Queue::new(4, 64);
        let (count, waker) = counter();
        let mut cx = Context::from_waker(&waker);
        assert!(queue.poll_recv(&mut cx).is_pending());
        assert!(queue.push(1, 1));
        assert_eq!(count.get(), 1);
        // The waker was used up: nothing to wake until the next poll registers again.
        assert!(queue.push(2, 1));
        assert_eq!(count.get(), 1);
        assert_eq!(queue.recv_until(Instant::now()), Some(1));
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(Some(2)));
        assert!(queue.poll_recv(&mut cx).is_pending());
        assert!(queue.push(3, 1));
        assert_eq!(count.get(), 2);
    }

    /// Only the latest poll's waker is kept, and it's woken once.
    #[test]
    fn the_latest_poll_is_woken() {
        let queue = Queue::new(4, 64);
        let (first, first_waker) = counter();
        let (second, second_waker) = counter();
        assert!(
            queue
                .poll_recv(&mut Context::from_waker(&first_waker))
                .is_pending()
        );
        assert!(
            queue
                .poll_recv(&mut Context::from_waker(&second_waker))
                .is_pending()
        );
        assert!(queue.push(1, 1));
        assert!(queue.push(2, 1));
        assert_eq!((first.get(), second.get()), (0, 1));
    }

    /// Polling keeps the queue's bounds. Close wakes the poller; the queued items come
    /// first, then the end, which stays the end.
    #[test]
    fn close_wakes_the_poller_after_the_queued_items() {
        let queue = Queue::new(1, 64);
        let (count, waker) = counter();
        let mut cx = Context::from_waker(&waker);
        assert!(queue.push(1, 1));
        assert!(!queue.push(2, 1), "one item at most");
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(Some(1)));
        assert!(queue.poll_recv(&mut cx).is_pending());
        queue.close();
        assert_eq!(count.get(), 1);
        assert!(!queue.push(3, 1));
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(None));
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(None));

        let queue = Queue::new(4, 64);
        assert!(queue.push(1, 1));
        assert!(queue.push(2, 1));
        queue.close();
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(Some(1)));
        assert_eq!(queue.recv_until(Instant::now()), Some(2));
        assert_eq!(queue.poll_recv(&mut cx), Poll::Ready(None));
    }

    /// Every waiting future is woken once the value is set, and every later wait answers
    /// at once with the first value. A dropped wait changes nothing.
    #[test]
    fn settled_wakes_every_waiter_with_the_first_value() {
        let completion = Completion::<u32>::new();
        let (count, waker) = counter();
        let mut cx = Context::from_waker(&waker);
        let mut first = pin!(completion.settled());
        let mut second = pin!(completion.settled());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        {
            let mut dropped = pin!(completion.settled());
            assert!(dropped.as_mut().poll(&mut cx).is_pending());
        }
        completion.finish(7);
        completion.finish(8);
        assert_eq!(count.get(), 2);
        for wait in [first, second] {
            assert!(matches!(wait.poll(&mut cx), Poll::Ready(value) if *value == 7));
        }
        let mut later = pin!(completion.settled());
        assert!(matches!(later.as_mut().poll(&mut cx), Poll::Ready(value) if *value == 7));
        assert_eq!(count.get(), 2);
    }
}
