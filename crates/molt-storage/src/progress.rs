// SPDX-License-Identifier: GPL-3.0-or-later

//! Count work through completion, including the request no longer in the queue.

use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub(super) struct WriterQueue<T> {
    pub(super) tx: mpsc::SyncSender<T>,
    pub(super) progress: Arc<Progress>,
}

impl<T> WriterQueue<T> {
    pub(super) fn send(&self, msg: T) -> Result<(), mpsc::SendError<T>> {
        // The writer can finish before send returns. Never hold the lock over a send.
        self.progress.start();
        self.tx.send(msg).inspect_err(|_| self.progress.cancel())
    }

    pub(super) fn try_send(&self, msg: T) -> Result<(), mpsc::TrySendError<T>> {
        self.progress.start();
        self.tx.try_send(msg).inspect_err(|_| self.progress.cancel())
    }
}

#[derive(Default)]
pub(super) struct Progress(Mutex<Work>);

#[derive(Default)]
struct Work {
    outstanding: usize,
    since: Option<Instant>,
    stopped: bool,
}

impl Progress {
    fn lock(&self) -> MutexGuard<'_, Work> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn read(&self) -> (usize, Duration) {
        let work = self.lock();
        if work.stopped {
            return (0, Duration::ZERO);
        }
        (work.outstanding, work.since.map_or(Duration::ZERO, |at| at.elapsed()))
    }

    // Unread requests die with the receiver. Concurrent sends still balance their counts.
    pub(super) fn stopped(&self) {
        self.lock().stopped = true;
    }

    pub(super) fn start(&self) {
        let mut work = self.lock();
        work.outstanding += 1;
        work.since.get_or_insert_with(Instant::now);
    }

    // Rejected sends must not reset the clock for work already waiting.
    fn cancel(&self) {
        let mut work = self.lock();
        work.outstanding -= 1;
        if work.outstanding == 0 {
            work.since = None;
        }
    }

    pub(super) fn running(&self) -> Running<'_> {
        Running(self)
    }

    pub(super) fn maintenance(&self) -> Running<'_> {
        self.start();
        self.running()
    }
}

// Also finish on early returns from a writer arm.
pub(super) struct Running<'a>(&'a Progress);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut work = self.0.lock();
        work.outstanding -= 1;
        work.since = (work.outstanding > 0).then(Instant::now);
    }
}
