use std::{
    collections::VecDeque,
    fmt,
    ops::{Deref, DerefMut},
    sync::{Condvar, Mutex, MutexGuard},
    thread,
};

const MAX_FOREGROUND_STREAK: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Foreground,
    Background,
}

#[derive(Default)]
struct Queue {
    locked: bool,
    poisoned: bool,
    next_ticket: u64,
    granted: Option<u64>,
    foreground_streak: usize,
    foreground: VecDeque<u64>,
    background: VecDeque<u64>,
}
impl Queue {
    fn poison(&mut self) {
        self.poisoned = true;
        self.locked = false;
        self.foreground.clear();
        self.background.clear();
    }
}

pub(crate) struct PriorityMutex<T> {
    queue: Mutex<Queue>,
    changed: Condvar,
    value: Mutex<T>,
}

impl<T> PriorityMutex<T> {
    pub(crate) fn new(value: T) -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            changed: Condvar::new(),
            value: Mutex::new(value),
        }
    }

    pub(crate) fn lock(&self, priority: Priority) -> PriorityGuard<'_, T> {
        {
            let mut queue = self.queue.lock().expect("priority queue lock");
            assert!(!queue.poisoned, "priority mutex poisoned");
            if !queue.locked {
                queue.locked = true;
            } else {
                let ticket = queue.next_ticket;
                queue.next_ticket += 1;
                match priority {
                    Priority::Foreground => queue.foreground.push_back(ticket),
                    Priority::Background => queue.background.push_back(ticket),
                }
                while !queue.poisoned && queue.granted != Some(ticket) {
                    queue = self.changed.wait(queue).expect("priority queue lock");
                }
                assert!(!queue.poisoned, "priority mutex poisoned");
                queue.granted = None;
            }
        }
        PriorityGuard {
            guard: Some(self.value.lock().expect("priority mutex poisoned")),
            mutex: self,
        }
    }

    pub(crate) fn foreground(&self) -> PriorityGuard<'_, T> {
        self.lock(Priority::Foreground)
    }
}

impl<T: fmt::Debug> fmt::Debug for PriorityMutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriorityMutex").finish_non_exhaustive()
    }
}

pub(crate) struct PriorityGuard<'a, T> {
    guard: Option<MutexGuard<'a, T>>,
    mutex: &'a PriorityMutex<T>,
}

impl<T> Deref for PriorityGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.guard.as_deref().expect("live priority guard")
    }
}

impl<T> DerefMut for PriorityGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.guard.as_deref_mut().expect("live priority guard")
    }
}

impl<T> Drop for PriorityGuard<'_, T> {
    fn drop(&mut self) {
        let panicking = thread::panicking();
        drop(self.guard.take());
        let mut queue = self.mutex.queue.lock().expect("priority queue lock");
        if panicking {
            queue.poison();
        } else {
            let background_due = !queue.background.is_empty()
                && (queue.foreground.is_empty()
                    || queue.foreground_streak >= MAX_FOREGROUND_STREAK);
            let next = if background_due {
                queue.foreground_streak = 0;
                queue.background.pop_front()
            } else {
                let next = queue.foreground.pop_front();
                if next.is_some() {
                    queue.foreground_streak += 1;
                }
                next
            };
            match next {
                Some(ticket) => queue.granted = Some(ticket),
                None => {
                    queue.locked = false;
                    queue.foreground_streak = 0;
                    return;
                }
            }
        }
        drop(queue);
        self.mutex.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    fn wait_queued<T>(mutex: &PriorityMutex<T>, priority: Priority, count: usize) {
        loop {
            {
                let queue = mutex.queue.lock().unwrap();
                let queued = match priority {
                    Priority::Foreground => queue.foreground.len(),
                    Priority::Background => queue.background.len(),
                };
                if queued >= count {
                    return;
                }
            }
            thread::yield_now();
        }
    }

    #[test]
    fn foreground_waiters_preempt_queued_background_waiters_in_fifo_order() {
        let mutex = Arc::new(PriorityMutex::new(Vec::<&'static str>::new()));
        let guard = mutex.foreground();

        let spawn = |priority: Priority, label: &'static str| {
            let mutex = Arc::clone(&mutex);
            thread::spawn(move || mutex.lock(priority).push(label))
        };

        let bg1 = spawn(Priority::Background, "bg1");
        wait_queued(&mutex, Priority::Background, 1);
        let bg2 = spawn(Priority::Background, "bg2");
        wait_queued(&mutex, Priority::Background, 2);

        let fg1 = spawn(Priority::Foreground, "fg1");
        wait_queued(&mutex, Priority::Foreground, 1);
        let fg2 = spawn(Priority::Foreground, "fg2");
        wait_queued(&mutex, Priority::Foreground, 2);

        drop(guard);
        for handle in [bg1, bg2, fg1, fg2] {
            handle.join().unwrap();
        }
        assert_eq!(*mutex.foreground(), vec!["fg1", "fg2", "bg1", "bg2"]);
    }

    #[test]
    fn a_foreground_streak_cannot_starve_background_waiters() {
        let mutex = Arc::new(PriorityMutex::new(Vec::<&'static str>::new()));
        let guard = mutex.foreground();
        let waiter = |priority: Priority, label: &'static str| {
            let mutex = Arc::clone(&mutex);
            thread::spawn(move || mutex.lock(priority).push(label))
        };
        let background = waiter(Priority::Background, "background");
        wait_queued(&mutex, Priority::Background, 1);
        let foreground: Vec<_> = (0..MAX_FOREGROUND_STREAK + 4)
            .map(|i| {
                let handle = waiter(Priority::Foreground, "foreground");
                wait_queued(&mutex, Priority::Foreground, i + 1);
                handle
            })
            .collect();
        drop(guard);
        background.join().unwrap();
        for handle in foreground {
            handle.join().unwrap();
        }
        let order = mutex.foreground().clone();
        let position = order
            .iter()
            .position(|label| *label == "background")
            .unwrap();
        assert!(position <= MAX_FOREGROUND_STREAK, "{order:?}");
    }

    #[test]
    fn panic_under_guard_poisons_current_and_future_callers() {
        let mutex = Arc::new(PriorityMutex::new(()));
        let m1 = Arc::clone(&mutex);
        let (locked_tx, locked_rx) = mpsc::channel();
        let (panic_tx, panic_rx) = mpsc::channel();
        let holder = thread::spawn(move || {
            let _g = m1.foreground();
            locked_tx.send(()).unwrap();
            panic_rx.recv().unwrap();
            panic!("intentional holder panic");
        });
        locked_rx.recv().unwrap();
        let m2 = Arc::clone(&mutex);
        let waiter = thread::spawn(move || {
            let _g = m2.lock(Priority::Background);
        });
        wait_queued(&mutex, Priority::Background, 1);
        panic_tx.send(()).unwrap();
        assert!(holder.join().is_err());
        assert!(waiter.join().is_err());
        for _ in 0..2 {
            let later = Arc::clone(&mutex);
            assert!(
                thread::spawn(move || drop(later.foreground()))
                    .join()
                    .is_err()
            );
        }
    }
}
