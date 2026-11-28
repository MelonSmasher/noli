//! Per-thread command serialization (ARCHITECTURE.md section 2, event log).
//!
//! Commands for one thread run one at a time, in arrival order, so a command
//! always decides against the state its predecessor committed. Commands for
//! different threads run concurrently, so a busy thread never delays others.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard};

use crate::ids::ThreadId;

type Slots = HashMap<ThreadId, Arc<tokio::sync::Mutex<()>>>;

#[derive(Debug, Default)]
pub struct ThreadQueues {
    slots: Mutex<Slots>,
}

impl ThreadQueues {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `work` once every earlier `run` for `thread` has finished. Waiters
    /// are served first-in, first-out (tokio's mutex is fair). If the returned
    /// future is dropped while waiting or running, the thread's queue moves on.
    pub async fn run<F: Future>(&self, thread: &ThreadId, work: F) -> F::Output {
        let slot = SlotRef::acquire(self, thread);
        let _turn = slot.lock.lock().await;
        work.await
    }

    /// Threads with a command running or waiting.
    pub fn busy_threads(&self) -> usize {
        self.slots().len()
    }

    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock()
    }
}

/// A reference to one thread's lock. Dropping the last one removes the
/// thread's entry, so idle threads cost nothing.
struct SlotRef<'q> {
    queues: &'q ThreadQueues,
    thread: ThreadId,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl<'q> SlotRef<'q> {
    fn acquire(queues: &'q ThreadQueues, thread: &ThreadId) -> Self {
        let lock = queues.slots().entry(thread.clone()).or_default().clone();
        Self {
            queues,
            thread: thread.clone(),
            lock,
        }
    }
}

impl Drop for SlotRef<'_> {
    fn drop(&mut self) {
        // Every clone and this check happen under the map lock, so a count of
        // two (the map's and ours) means nobody else is running or waiting.
        let mut slots = self.queues.slots();
        if Arc::strong_count(&self.lock) == 2 {
            slots.remove(&self.thread);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn same_thread_commands_run_one_at_a_time_in_order() {
        let queues = Arc::new(ThreadQueues::new());
        let thread = ThreadId::new("t1");
        let running = Arc::new(AtomicUsize::new(0));
        let max_running = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(tokio::sync::Semaphore::new(0));

        let mut tasks = Vec::new();
        for i in 0..8 {
            let (queues, thread, running, max_running, order, release) = (
                queues.clone(),
                thread.clone(),
                running.clone(),
                max_running.clone(),
                order.clone(),
                release.clone(),
            );
            let (arrived, arrival) = tokio::sync::oneshot::channel();
            tasks.push(tokio::spawn(async move {
                let mut work = std::pin::pin!(queues.run(&thread, async {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    max_running.fetch_max(now, Ordering::SeqCst);
                    order.lock().push(i);
                    release.acquire().await.expect("release work").forget();
                    running.fetch_sub(1, Ordering::SeqCst);
                }));
                let mut arrived = Some(arrived);
                std::future::poll_fn(|cx| {
                    let result = work.as_mut().poll(cx);
                    if let Some(arrived) = arrived.take() {
                        arrived.send(()).expect("arrival receiver");
                    }
                    result
                })
                .await;
            }));
            // Acknowledgement follows the first poll, which registers the mutex waiter.
            arrival.await.expect("command arrival");
        }
        release.add_permits(8);
        for task in tasks {
            task.await.expect("task");
        }
        assert_eq!(max_running.load(Ordering::SeqCst), 1);
        assert_eq!(*order.lock(), (0..8).collect::<Vec<_>>());
        assert_eq!(
            queues.busy_threads(),
            0,
            "idle threads must not keep an entry"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn different_threads_run_concurrently() {
        // Each command waits for the other to start. If the queue serialized
        // different threads, neither could finish.
        let queues = Arc::new(ThreadQueues::new());
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let run = |name: &'static str| {
            let (queues, barrier) = (queues.clone(), barrier.clone());
            tokio::spawn(async move {
                queues
                    .run(&ThreadId::new(name), async {
                        barrier.wait().await;
                    })
                    .await;
            })
        };
        let both = async {
            let (a, b) = (run("a"), run("b"));
            a.await.expect("a");
            b.await.expect("b");
        };
        tokio::time::timeout(Duration::from_secs(5), both)
            .await
            .expect("threads a and b must not block each other");
    }

    #[tokio::test]
    async fn cancelled_command_releases_the_thread() {
        let queues = ThreadQueues::new();
        let thread = ThreadId::new("t1");
        let stuck = queues.run(&thread, std::future::pending::<()>());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), stuck)
                .await
                .is_err()
        );
        let next =
            tokio::time::timeout(Duration::from_secs(1), queues.run(&thread, async { 7 })).await;
        assert_eq!(next.expect("queue must move on after a dropped command"), 7);
        assert_eq!(queues.busy_threads(), 0);
    }
}
