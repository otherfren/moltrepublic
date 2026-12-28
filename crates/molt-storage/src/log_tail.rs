// SPDX-License-Identifier: GPL-3.0-or-later

//! What the writer still owes the log. A frame counts once its fsync
//! succeeded; after a failed write or fsync everything since the last good
//! one is cut off and written again, in order. What builds on the log
//! (windows, ratchet, cursors, a snapshot) waits here until it is complete.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use molt_core::{EventEnvelope, MeshLink, PendingRekeyWelcome, TransportState, WorkspaceSnapshot};
use tokio::sync::watch;

use crate::{merge_cursors, AcceptedWindows, OpenedWorkspace, StorageError};

/// The log is tried again this often.
pub(crate) const RETRY: Duration = Duration::from_secs(1);
/// And said to be behind this often.
const SAY_AGAIN: Duration = Duration::from_secs(600);
/// Owed bytes from which on no peer's frame is taken any more.
pub(crate) const BACKLOG_MAX: usize = 16 * 1024 * 1024;

/// What the engine reads of the log's state.
#[derive(Debug, Default)]
pub(crate) struct LogState {
    /// Appends wait for the disk.
    pub(crate) behind: AtomicBool,
    /// Recoverable failures are independent of the writer's permanent flag.
    pub(crate) state_failed: AtomicBool,
    pub(crate) files_failed: AtomicBool,
    pub(crate) reservation_failed: AtomicBool,
    pub(crate) welcome_failed: AtomicBool,
    pub(crate) wakes_unwritten: AtomicBool,
    /// More than [`BACKLOG_MAX`] of them.
    pub(crate) full: AtomicBool,
    /// The newest seq an fsync covered.
    pub(crate) synced: AtomicU64,
    /// Who sleeps until the log grew; a dropped one leaves by itself.
    wakes: Mutex<Vec<Weak<watch::Sender<u64>>>>,
}

impl LogState {
    pub(crate) fn wake(&self, sleeper: &Arc<watch::Sender<u64>>) {
        self.wakes.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::downgrade(sleeper));
    }

    fn grew(&self, synced: u64) {
        self.wakes.lock().unwrap_or_else(PoisonError::into_inner).retain(|w| match w.upgrade() {
            Some(w) => {
                w.send_replace(synced);
                true
            }
            None => false,
        });
    }
}

/// One step of the log.
pub(crate) enum Entry {
    Event(Box<EventEnvelope>, Option<crate::LocalVote>),
    /// An own commit and the state that merged it: the log never holds the
    /// commit without them, or it would leave before its epoch is on disk.
    Commit(Box<Commit>),
}

pub(crate) struct Commit {
    pub(crate) env: EventEnvelope,
    pub(crate) mls: Vec<u8>,
    pub(crate) accepted: Option<AcceptedWindows>,
    pub(crate) welcomes: Option<Vec<PendingRekeyWelcome>>,
}

impl Entry {
    fn env(&self) -> &EventEnvelope {
        match self {
            Entry::Event(env, _) => env,
            Entry::Commit(c) => &c.env,
        }
    }

    fn size(&self) -> usize {
        fn json(v: &impl serde::Serialize) -> usize {
            serde_json::to_vec(v).map_or(0, |v| v.len())
        }
        let state = match self {
            Entry::Event(env, local_vote) => return json(&crate::LogEntry { env, local_vote: local_vote.as_ref() }),
            Entry::Commit(c) => c.mls.len() + json(&c.accepted) + json(&c.welcomes),
        };
        state.saturating_add(json(self.env()))
    }

    fn write(&self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        let c = match self {
            Entry::Event(env, local) => return ws.append_local(env, local.as_ref()),
            Entry::Commit(c) => c,
        };
        // the messages the windows claim first
        ws.sync()?;
        ws.append(&c.env)?;
        // the commit first: a state in its epoch without it could not send it
        let before = (ws.synced_len, ws.synced_next);
        ws.sync()?;
        let mut ts = ws.read_transport_state();
        ts.mls = Some(c.mls.clone());
        if let Some(a) = &c.accepted {
            ts.accepted = a.clone();
        }
        if let Some(w) = &c.welcomes {
            ts.rekey_welcomes = w.clone();
        }
        match ws.write_transport_state(&ts) {
            // the new epoch is in place: its commit stays
            Err(StorageError::InPlace(_)) => {
                ws.unsettled.get_or_insert(c.env.seq);
                Ok(())
            }
            written => written.inspect_err(|_| {
                (ws.synced_len, ws.synced_next, ws.torn) = (before.0, before.1, true);
                if let Err(e) = ws.cut_unsynced() {
                    tracing::error!(error = %e, "log=uncut");
                }
            }),
        }
    }
}

/// What a crypto merge replaces; an absent field stays.
#[derive(Default)]
pub(crate) struct Merge {
    pub(crate) mls: Option<Vec<u8>>,
    pub(crate) accepted: Option<AcceptedWindows>,
    pub(crate) smp_queues: Option<Vec<u8>>,
    pub(crate) mesh: Option<Vec<MeshLink>>,
    pub(crate) own_marks: Option<BTreeMap<u64, u32>>,
}

impl Merge {
    /// `newer` laid over this one.
    fn take(&mut self, newer: Merge) {
        fn lay<T>(old: &mut Option<T>, new: Option<T>) {
            if new.is_some() {
                *old = new;
            }
        }
        lay(&mut self.mls, newer.mls);
        lay(&mut self.accepted, newer.accepted);
        lay(&mut self.smp_queues, newer.smp_queues);
        lay(&mut self.mesh, newer.mesh);
        lay(&mut self.own_marks, newer.own_marks);
    }

    fn overlay(&self, ts: &mut TransportState) {
        if self.mls.is_some() {
            ts.mls.clone_from(&self.mls);
        }
        if let Some(a) = &self.accepted {
            ts.accepted.clone_from(a);
        }
        if self.smp_queues.is_some() {
            ts.smp_queues.clone_from(&self.smp_queues);
        }
        if let Some(mesh) = &self.mesh {
            ts.mesh.clone_from(mesh);
        }
        if let Some(marks) = &self.own_marks {
            ts.own_marks.clone_from(marks);
        }
    }
}

#[derive(Default)]
pub(crate) struct LogTail {
    pub(super) effects: crate::handoff::EffectMarks,
    /// Written, not covered by an fsync, each with its size. Empty while
    /// the log is behind.
    unsynced: VecDeque<(Entry, usize)>,
    /// Not written, or cut off again.
    waiting: VecDeque<(Entry, usize)>,
    /// The size of both.
    bytes: usize,
    /// An append came out of order: a fault of the caller no retry mends.
    /// The log takes nothing more, and nothing passes it before a restart.
    broken: bool,
    tried: Option<Instant>,
    said: Option<Instant>,
    /// The newest of each kind that waits for the log, or for its write.
    cursors: Option<Box<TransportState>>,
    engine: Option<Box<TransportState>>,
    merge: Option<Merge>,
    snapshot: Option<WorkspaceSnapshot>,
    /// The last failed write of the kept state and of the snapshot; `None` =
    /// it may be written now.
    state_failed: Option<Instant>,
    snapshot_failed: Option<Instant>,
}

impl LogTail {
    pub(crate) fn is_behind(&self, ws: &OpenedWorkspace) -> bool {
        ws.torn || ws.unsettled.is_some() || self.broken || !self.waiting.is_empty()
    }

    /// State that still has to be written.
    pub(crate) fn owes_state(&self) -> bool {
        self.cursors.is_some() || self.merge.is_some() || self.engine.is_some()
    }

    /// Anything to try again without a new message.
    pub(crate) fn owes(&self, ws: &OpenedWorkspace) -> bool {
        self.is_behind(ws) || self.owes_state() || self.snapshot.is_some()
    }

    /// A busy inbox must not restart the one-second wait.
    pub(crate) fn wait(&self, ws: &OpenedWorkspace) -> Option<Duration> {
        self.owes(ws).then(|| self.tried.map_or(Duration::ZERO, |at| RETRY.saturating_sub(at.elapsed())))
    }

    pub(crate) fn owed(&self) -> usize {
        self.waiting.len().saturating_add(self.unsynced.len())
    }

    /// Append `entry` behind all that waits; `false` = it waits too.
    pub(crate) fn push(&mut self, ws: &mut OpenedWorkspace, state: &LogState, mut entry: Entry) -> bool {
        let (got, next) = (entry.env().seq, self.waiting.back().map_or(ws.next_seq, |(e, _)| e.env().seq.saturating_add(1)));
        if self.broken || got != next {
            if !std::mem::replace(&mut self.broken, true) {
                tracing::error!(got, next, "log=out_of_order");
            }
            self.publish(ws, state);
            return false;
        }
        if let (Entry::Commit(c), Some(old)) = (&mut entry, &mut self.merge) {
            // the kept ratchet is older than the commit's own
            old.mls = None;
            let kept = old.accepted.take();
            c.accepted = c.accepted.take().or(kept);
        }
        let size = entry.size();
        if !self.is_behind(ws) {
            match entry.write(ws) {
                Ok(()) => {
                    // a commit is synced by its own write
                    if entry.env().seq >= ws.synced_next {
                        self.bytes = self.bytes.saturating_add(size);
                        self.unsynced.push_back((entry, size));
                    }
                    self.publish(ws, state);
                    return true;
                }
                Err(e) => {
                    self.requeue(ws);
                    self.failed(&e);
                }
            }
        }
        self.bytes = self.bytes.saturating_add(size);
        self.waiting.push_back((entry, size));
        self.publish(ws, state);
        false
    }

    /// Write what waits and sync, then the state that waited for it;
    /// `true` = the log is complete on disk.
    pub(crate) fn settle(&mut self, ws: &mut OpenedWorkspace, state: &LogState) -> bool {
        let done = self.settle_log(ws, state);
        if done {
            self.write_state(ws, &state.state_failed);
        }
        done
    }

    /// A snapshot-only vote has no fallback in the log.
    pub(crate) fn settle_snapshot(&mut self, ws: &mut OpenedWorkspace, state: &LogState) -> bool {
        self.settle_log(ws, state) && self.write_state(ws, &state.state_failed)
    }

    /// [`Self::settle`] without the state.
    pub(crate) fn settle_log(&mut self, ws: &mut OpenedWorkspace, state: &LogState) -> bool {
        let was = self.is_behind(ws);
        let done = self.try_settle(ws);
        match &done {
            Ok(()) if was => {
                self.said = None;
                tracing::info!(seq = ws.synced_through(), "log=complete");
            }
            Ok(()) => {}
            Err(e) => {
                self.requeue(ws);
                self.failed(e);
            }
        }
        self.publish(ws, state);
        done.is_ok()
    }

    fn try_settle(&mut self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        if ws.torn {
            ws.cut_unsynced()?;
        }
        ws.settle_folder()?;
        while let Some((e, _)) = self.waiting.front() {
            e.write(ws)?;
            self.unsynced.extend(self.waiting.pop_front());
        }
        ws.sync()?;
        ws.settle_folder()?;
        self.forget_synced();
        if self.broken {
            return Err(StorageError::Corrupt("append out of order".to_string()));
        }
        Ok(())
    }

    /// After a failure: what no fsync covered waits again.
    fn requeue(&mut self, ws: &mut OpenedWorkspace) {
        // the file is whole: what is written need not be written again
        if !ws.torn {
            let _ = ws.sync();
        }
        while let Some(e) = self.unsynced.pop_back() {
            if e.0.env().seq < ws.synced_next {
                self.unsynced.push_back(e);
                return self.forget_synced();
            }
            self.waiting.push_front(e);
        }
    }

    fn forget_synced(&mut self) {
        let size: usize = self.unsynced.drain(..).map(|(_, size)| size).sum();
        self.bytes = self.bytes.saturating_sub(size);
    }

    /// The writer ends: what no fsync covered leaves the file, or the next
    /// start would read it without the state it belongs to.
    pub(crate) fn give_up(&self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        if self.is_behind(ws) {
            tracing::error!(lost = self.owed(), "log=incomplete at the close");
            ws.cut_unsynced()?;
        }
        Ok(())
    }

    /// One write for all that waits; what fails stays.
    /// True only when this call wrote a snapshot.
    fn write_state(&mut self, ws: &mut OpenedWorkspace, failed: &AtomicBool) -> bool {
        let mut written = false;
        let rests = |at: Option<Instant>| at.is_some_and(|at| at.elapsed() < RETRY);
        if self.owes_state() && !rests(self.state_failed) {
            let mut ts = ws.read_transport_state();
            self.overlay(&mut ts);
            match ws.write_transport_state(&ts) {
                Ok(()) => {
                    if self.engine.is_some() {
                        self.effects.confirm(&ts);
                    }
                    (self.cursors, self.engine, self.merge, self.state_failed) = (None, None, None, None);
                }
                Err(e) => {
                    self.state_failed = Some(Instant::now());
                    self.unwritten(failed, "transport.state write", &e);
                }
            }
        }
        // it may tell of a merge whose ratchet is not written yet
        let ready = !self.owes_state() && !rests(self.snapshot_failed);
        if let Some(snap) = self.snapshot.take_if(|_| ready) {
            match ws.write_snapshot(&snap) {
                Ok(()) => {
                    self.snapshot_failed = None;
                    written = true;
                }
                // The log still opens it, but a snapshot-only vote is unconfirmed.
                Err(StorageError::TooLarge { .. }) => self.snapshot_failed = None,
                Err(e) => {
                    self.snapshot_failed = Some(Instant::now());
                    self.unwritten(failed, "snapshot", &e);
                    self.snapshot = Some(snap);
                }
            }
        }
        if !self.owes_state() && self.snapshot.is_none() {
            failed.store(false, Ordering::SeqCst);
            self.said = None;
        }
        written
    }

    fn unwritten(&mut self, failed: &AtomicBool, what: &str, e: &StorageError) {
        self.tried = Some(Instant::now());
        failed.store(true, Ordering::Relaxed);
        if self.said.map_or(true, |at| at.elapsed() >= SAY_AGAIN) {
            self.said = Some(Instant::now());
            tracing::error!(error = %e, "storage writer: {what} failed");
        }
    }

    /// Somebody waits for the answer: the next settle tries all of it.
    pub(crate) fn hurry(&mut self) {
        (self.state_failed, self.snapshot_failed) = (None, None);
    }

    pub(crate) fn keep_merge(&mut self, newer: Merge) {
        self.merge.get_or_insert_with(Merge::default).take(newer);
    }

    /// The newest snapshot waits; the one it replaces is returned.
    pub(crate) fn keep_snapshot(&mut self, snap: WorkspaceSnapshot) -> Option<WorkspaceSnapshot> {
        self.snapshot.replace(snap)
    }

    /// The snapshot kept last is no longer wanted.
    pub(crate) fn put_back(&mut self, before: Option<WorkspaceSnapshot>) {
        self.snapshot = before;
    }

    /// Whether the snapshot kept last is written.
    pub(crate) fn snapshot_written(&self) -> bool {
        self.snapshot.is_none()
    }

    /// Keep the supervisor's newest clone; what an older one alone carried
    /// stays with it.
    pub(crate) fn keep_cursors(&mut self, mut state: Box<TransportState>) {
        if let Some(old) = self.cursors.take() {
            if state.vault_seed.is_none() {
                state.vault_seed = old.vault_seed;
            }
            for d in old.vault_displaced {
                if !state.vault_displaced.iter().any(|x| x.grant_id == d.grant_id) {
                    state.vault_displaced.push(d);
                }
            }
        }
        self.cursors = Some(state);
    }

    /// Fold edits into the pending result. The ordinary write needs no log sync.
    pub(crate) fn edit_engine(
        &mut self,
        ws: &OpenedWorkspace,
        state: &LogState,
        sealed: bool,
        edit: impl FnOnce(&mut TransportState) -> bool,
    ) {
        if sealed {
            return;
        }
        if let Some(kept) = &mut self.engine {
            edit(kept);
            return;
        }
        let mut ts = ws.read_transport_state();
        if !edit(&mut ts) {
            return;
        }
        if self.state_failed.is_none() {
            match ws.write_transport_state(&ts) {
                Ok(()) => {
                    self.effects.confirm(&ts);
                    return;
                }
                Err(e) => {
                    self.state_failed = Some(Instant::now());
                    self.unwritten(&state.state_failed, "transport.state write", &e);
                }
            }
        }
        let mut kept = Box::<TransportState>::default();
        copy_engine(&mut kept, &ts);
        self.engine = Some(kept);
    }

    /// `ts` with everything that waits for the log.
    pub(crate) fn overlay(&self, ts: &mut TransportState) {
        if let Some(state) = &self.cursors {
            merge_cursors(ts, (**state).clone());
        }
        if let Some(engine) = &self.engine {
            copy_engine(ts, engine);
        }
        if let Some(merge) = &self.merge {
            merge.overlay(ts);
        }
    }

    fn failed(&mut self, e: &StorageError) {
        self.tried = Some(Instant::now());
        if self.said.map_or(true, |at| at.elapsed() >= SAY_AGAIN) {
            self.said = Some(Instant::now());
            tracing::error!(error = %e, owed = self.owed(), "log=behind");
        }
    }

    pub(crate) fn publish(&self, ws: &OpenedWorkspace, state: &LogState) {
        let behind = self.is_behind(ws);
        state.behind.store(behind, Ordering::SeqCst);
        state.full.store(self.broken || self.bytes > BACKLOG_MAX, Ordering::SeqCst);
        let synced = ws.synced_through();
        if state.synced.swap(synced, Ordering::SeqCst) != synced {
            state.grew(synced);
        }
    }

    /// Give the newest owed Welcomes to a commit that waits with older ones.
    pub(crate) fn amend_welcomes(&mut self, welcomes: &[PendingRekeyWelcome]) -> bool {
        let last = self.waiting.iter_mut().chain(self.unsynced.iter_mut()).filter_map(|(e, _)| match e {
            Entry::Commit(c) => c.welcomes.as_mut(),
            Entry::Event(..) => None,
        });
        let mut any = false;
        for w in last {
            *w = welcomes.to_vec();
            any = true;
        }
        any
    }
}

/// Only fields with their own engine messages. A later crypto merge or
/// supervisor save must survive the retry.
fn copy_engine(to: &mut TransportState, from: &TransportState) {
    to.wallet_status.clone_from(&from.wallet_status);
    to.wallet_view.clone_from(&from.wallet_view);
    to.wallet_announced.clone_from(&from.wallet_announced);
    to.anchor_final.clone_from(&from.anchor_final);
    to.stop_held_at = from.stop_held_at;
    to.final_reached = from.final_reached;
    to.final_reached_id.clone_from(&from.final_reached_id);
    to.link_coordinator.clone_from(&from.link_coordinator);
    to.vault_status.clone_from(&from.vault_status);
    to.vault_answered.clone_from(&from.vault_answered);
    to.vault_applied.clone_from(&from.vault_applied);
    to.file_jobs.fetch.clone_from(&from.file_jobs.fetch);
    to.mirror.jobs.clone_from(&from.mirror.jobs);
}
