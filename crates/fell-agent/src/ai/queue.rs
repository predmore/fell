use std::collections::VecDeque;
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::task::Poll;
use std::time::Instant;

use async_io::Timer;
use futures::future::{Either, poll_fn, select};
use futures::task::AtomicWaker;

use super::{AiCancel, AiError};

const MAX_RUNNING: usize = 2;

pub(super) static TASK_QUEUE: LazyLock<Arc<TaskQueue>> = LazyLock::new(Arc::default);

#[derive(Default)]
pub(super) struct TaskQueue(Mutex<State>);

#[derive(Default)]
struct State {
    waiting: VecDeque<Arc<PendingTask>>,
    running: Vec<Arc<str>>,
}

struct PendingTask {
    account: Arc<str>,
    waker: AtomicWaker,
}

struct Waiter<'a> {
    queue: &'a TaskQueue,
    task: Arc<PendingTask>,
}

pub(crate) struct TaskSlot {
    queue: Arc<TaskQueue>,
    account: Arc<str>,
}

impl TaskQueue {
    pub(super) async fn acquire(
        self: &Arc<Self>,
        account: &str,
        cancel: &AiCancel,
        deadline: Instant,
    ) -> Result<Arc<TaskSlot>, AiError> {
        let task = Arc::new(PendingTask {
            account: Arc::from(account),
            waker: AtomicWaker::new(),
        });
        let waiter = Waiter { queue: self, task };
        self.0
            .lock()
            .unwrap()
            .waiting
            .push_back(waiter.task.clone());
        let cancelled = pin!(cancel.cancelled());
        let stop = select(cancelled, Timer::at(deadline));
        let ready = poll_fn(|cx| {
            waiter.task.waker.register(cx.waker());
            let next = {
                let mut state = self.0.lock().unwrap();
                if state.running.len() == MAX_RUNNING
                    || !state
                        .waiting
                        .front()
                        .is_some_and(|front| Arc::ptr_eq(front, &waiter.task))
                    || state.running.contains(&waiter.task.account)
                {
                    return Poll::Pending;
                }
                state.waiting.pop_front();
                state.running.push(waiter.task.account.clone());
                state.waiting.front().cloned()
            };
            wake(next);
            Poll::Ready(Arc::new(TaskSlot {
                queue: self.clone(),
                account: waiter.task.account.clone(),
            }))
        });
        match select(stop, ready).await {
            Either::Left((Either::Left(_), _)) => Err(AiError::Cancelled),
            Either::Left((Either::Right(_), _)) => Err(AiError::TimedOut),
            Either::Right((slot, _)) => Ok(slot),
        }
    }
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let next = {
            let mut state = self.queue.0.lock().unwrap();
            let Some(index) = state
                .waiting
                .iter()
                .position(|task| Arc::ptr_eq(task, &self.task))
            else {
                return;
            };
            state.waiting.remove(index);
            state.waiting.front().cloned()
        };
        wake(next);
    }
}

impl Drop for TaskSlot {
    fn drop(&mut self) {
        let next = {
            let mut state = self.queue.0.lock().unwrap();
            state
                .running
                .retain(|account| !Arc::ptr_eq(account, &self.account));
            state.waiting.front().cloned()
        };
        wake(next);
    }
}

fn wake(next: Option<Arc<PendingTask>>) {
    if let Some(next) = next {
        next.waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn admits_two_distinct_accounts_in_order_and_waits_for_the_worker() {
        async_io::block_on(async {
            let queue = Arc::new(TaskQueue::default());
            let cancel = AiCancel::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            let first = queue.acquire("a", &cancel, deadline).await.unwrap();
            let worker = first.clone();
            let mut same_account = pin!(queue.acquire("a", &cancel, deadline));
            let mut second_account = pin!(queue.acquire("b", &cancel, deadline));
            assert!(futures::poll!(&mut same_account).is_pending());
            assert!(futures::poll!(&mut second_account).is_pending());
            drop(first);
            assert!(futures::poll!(&mut same_account).is_pending());

            drop(worker);
            assert!(futures::poll!(&mut second_account).is_pending());
            let first = same_account.await.unwrap();
            let second = second_account.await.unwrap();
            let mut third_account = pin!(queue.acquire("c", &cancel, deadline));
            assert!(futures::poll!(&mut third_account).is_pending());
            drop(first);
            let third = third_account.await.unwrap();
            drop((second, third));
        });
    }

    #[test]
    fn cancelling_or_expiring_the_first_waiter_releases_the_next_account() {
        async_io::block_on(async {
            let queue = Arc::new(TaskQueue::default());
            let cancel = AiCancel::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            let _first = queue.acquire("a", &cancel, deadline).await.unwrap();
            let cancel_waiter = AiCancel::default();
            let mut waiting = pin!(queue.acquire("a", &cancel_waiter, deadline));
            let mut next_account = pin!(queue.acquire("b", &cancel, deadline));
            assert!(futures::poll!(&mut waiting).is_pending());
            assert!(futures::poll!(&mut next_account).is_pending());
            cancel_waiter.cancel();
            assert!(matches!(waiting.await, Err(AiError::Cancelled)));
            drop(next_account.await.unwrap());

            let mut waiting =
                pin!(queue.acquire("a", &cancel, Instant::now() + Duration::from_millis(1)));
            assert!(matches!(waiting.as_mut().await, Err(AiError::TimedOut)));
            assert!(queue.acquire("b", &cancel, deadline).await.is_ok());
        });
    }
}
