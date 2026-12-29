// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Calls into the app. Each listener has a thread of its own, so an app that waits for its main
//! thread inside a call never stops the connection, and a slow screen gets the newest values
//! instead of a queue of old ones.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Something to tell a listener.
pub(crate) trait News: Send + 'static {
    /// Takes `next` in when only the newest of the two matters. Gives it back otherwise.
    fn absorb(&mut self, next: Self) -> Option<Self>
    where
        Self: Sized;
}

struct Queue<T> {
    waiting: VecDeque<T>,
    stopped: bool,
}

struct Shared<T> {
    queue: Mutex<Queue<T>>,
    more: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Queue<T>> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Stops delivering when it is dropped.
pub(crate) struct Mailbox<T: News>(Arc<Shared<T>>);

impl<T: News> Mailbox<T> {
    pub(crate) fn new(mut deliver: impl FnMut(T) + Send + 'static) -> Mailbox<T> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue { waiting: VecDeque::new(), stopped: false }),
            more: Condvar::new(),
        });
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name("kr-tell".into())
            .spawn(move || {
                loop {
                    let mut queue = theirs.lock();
                    while queue.waiting.is_empty() && !queue.stopped {
                        queue = theirs.more.wait(queue).unwrap_or_else(|p| p.into_inner());
                    }
                    if queue.stopped {
                        return;
                    }
                    let next = queue.waiting.pop_front();
                    drop(queue);
                    if let Some(next) = next {
                        deliver(next);
                    }
                }
            })
            .expect("a thread to tell the app on");
        Mailbox(shared)
    }

    pub(crate) fn post(&self, news: T) {
        let mut queue = self.0.lock();
        if queue.stopped {
            return;
        }
        let left = match queue.waiting.back_mut() {
            Some(last) => last.absorb(news),
            None => Some(news),
        };
        if let Some(news) = left {
            queue.waiting.push_back(news);
        }
        drop(queue);
        self.0.more.notify_one();
    }

    /// Nothing more is delivered. Safe to call from inside a delivery.
    pub(crate) fn stop(&self) {
        let mut queue = self.0.lock();
        queue.stopped = true;
        queue.waiting.clear();
        drop(queue);
        self.0.more.notify_one();
    }
}

impl<T: News> Drop for Mailbox<T> {
    fn drop(&mut self) {
        self.stop();
    }
}
