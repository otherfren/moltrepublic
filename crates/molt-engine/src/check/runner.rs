// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the checker's command while a text waits: one run at a time, outside
//! the wake's rest and budget. It gets nothing but its own command line; the
//! texts it reads with its key.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use molt_net::ext_frames::Hash;

use crate::State;

/// How long one run may take.
const RUN_SECS: u64 = 120;
/// Runs a UTC day.
pub(crate) const DAILY_MAX: u64 = 200;
/// The key that carries their count among the fired wake keys.
pub(crate) const BUDGET: &str = "client_check:";
/// The pause after a failure; it doubles up to [`PAUSE_MAX_SECS`].
const PAUSE_SECS: u64 = 60;
const PAUSE_MAX_SECS: u64 = 3_600;

/// The run under way.
struct Run {
    /// What waited when it began.
    queue: Vec<Hash>,
    /// The texts it was given.
    served: BTreeSet<Hash>,
    /// It said a word on one.
    judged: bool,
}

/// The runner. Runtime only; the day's count is saved with the wakes.
#[derive(Default)]
pub(crate) struct Runner {
    /// A process is running; cleared by its reaper thread.
    running: Arc<AtomicBool>,
    /// How it ended.
    ended: Arc<Mutex<Option<String>>>,
    /// None once the workspace it began for was left.
    run: Option<Run>,
    /// Runs in a row without a word, and when the next may begin.
    fruitless: u32,
    not_before: u64,
    /// How often a run began (tests only).
    #[cfg(test)]
    pub(crate) runs: usize,
}

/// The pause after the `n`th failure in a row.
fn pause(n: u32) -> u64 {
    PAUSE_SECS.saturating_mul(1 << n.saturating_sub(1).min(10)).min(PAUSE_MAX_SECS)
}

impl Runner {
    pub(super) fn reset_workspace(&mut self) {
        self.run = None;
        self.retry_now();
    }

    pub(super) fn retry_now(&mut self) {
        (self.fruitless, self.not_before) = (0, 0);
    }

    /// Whether a process runs, and if this text went to it already.
    pub(super) fn gave(&self, id: &Hash) -> Option<bool> {
        self.run.as_ref().map(|r| r.served.contains(id))
    }

    pub(super) fn note_served(&mut self, id: Hash) {
        if let Some(r) = self.run.as_mut() {
            r.served.insert(id);
        }
    }

    pub(super) fn note_judged(&mut self) {
        self.retry_now();
        if let Some(r) = self.run.as_mut() {
            r.judged = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn await_idle(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.running.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "the check never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl State {
    /// The 1 s beat: settles a finished run, begins the next.
    pub(crate) fn check_tick(&mut self) {
        let now = self.presence_now();
        let ended = self.check.runner.ended.lock().ok().and_then(|mut e| e.take());
        if let Some(outcome) = ended {
            self.check_ended(&outcome, now);
        }
        self.check_pump(now);
    }

    fn check_ended(&mut self, outcome: &str, now: u64) {
        let Some(run) = self.check.runner.run.take() else { return };
        // a run that asked for nothing failed them all
        let given: Vec<Hash> = if run.served.is_empty() { run.queue } else { run.served.into_iter().collect() };
        let waiting: BTreeSet<Hash> = self.check_queue().into_iter().collect();
        let mut failed = 0_u32;
        for id in given.into_iter().filter(|id| waiting.contains(id)) {
            let n = self.check.failed.get(&id).map_or(0, |f| f.0).saturating_add(1);
            self.check.failed.insert(id, (n, now.saturating_add(pause(n))));
            failed += 1;
        }
        if !run.judged {
            let r = &mut self.check.runner;
            r.fruitless = r.fruitless.saturating_add(1);
            r.not_before = now.saturating_add(pause(r.fruitless));
        }
        if failed > 0 {
            tracing::warn!(failed, exit = outcome.strip_prefix("exit ").unwrap_or(outcome), "check=failed");
            self.emit_session(crate::SessionScope::Full);
        }
    }

    fn check_pump(&mut self, now: u64) {
        let r = &self.check.runner;
        // one that ended just now is settled first
        let busy = r.running.load(Ordering::SeqCst) || r.ended.lock().map_or(true, |e| e.is_some());
        if busy || !self.check_ready() || now < r.not_before || !self.wake.check_budget.admits(now, 0, DAILY_MAX) {
            return;
        }
        let queue = self.check_queue();
        let due = |id: &Hash| self.check.failed.get(id).map_or(true, |f| now >= f.1);
        if !queue.iter().any(due) {
            return;
        }
        // counted before it runs
        self.wake.check_budget = self.wake.check_budget.spend(now);
        self.save_fired();
        tracing::info!(waiting = queue.len(), "check=spawned");
        let cmd = self.session.settings.consulate_check_command.trim().to_string();
        let r = &mut self.check.runner;
        #[cfg(test)]
        {
            r.runs += 1;
        }
        r.run = Some(Run { queue, served: BTreeSet::new(), judged: false });
        r.running.store(true, Ordering::SeqCst);
        let (running, ended) = (r.running.clone(), r.ended.clone());
        let end = move |outcome: String| {
            if let Ok(mut slot) = ended.lock() {
                *slot = Some(outcome);
            }
            running.store(false, Ordering::SeqCst);
        };
        let refused = end.clone();
        // `Builder::spawn`: `thread::spawn` panics when the OS refuses a thread
        let spawned = std::thread::Builder::new()
            .name("molt-check".to_string())
            .spawn(move || end(crate::wake::run_silent(&cmd, Duration::from_secs(RUN_SECS))));
        if let Err(e) = spawned {
            refused(format!("error: {e}"));
        }
    }
}
