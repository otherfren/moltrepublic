// SPDX-License-Identifier: GPL-3.0-or-later

//! What the writer still owes the log. A frame counts once its fsync
//! succeeded; after a failed write or fsync everything since the last good
//! one is cut off and written again, in order. What builds on the log
//! (windows, ratchet, cursors, a snapshot) waits here until it is complete.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use molt_core::{EventEnvelope, PendingRekeyWelcome, TransportState, WorkspaceSnapshot};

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
    /// More than [`BACKLOG_MAX`] of them.
    pub(crate) full: AtomicBool,
    /// The newest seq an fsync covered.
    pub(crate) synced: AtomicU64,
}

/// One step of the log.
pub(crate) enum Entry {
    Event(Box<EventEnvelope>),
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
            Entry::Event(env) => env,
            Entry::Commit(c) => &c.env,
        }
    }

    fn size(&self) -> usize {
        let mls = match self {
            Entry::Event(_) => 0,
            Entry::Commit(c) => c.mls.len(),
        };
        mls.saturating_add(serde_json::to_vec(self.env()).map_or(0, |v| v.len()))
    }

    fn write(&self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        let c = match self {
            Entry::Event(env) => return ws.append(env),
            Entry::Commit(c) => c,
        };
        // the messages the windows claim first
        ws.sync()?;
        ws.append(&c.env)?;
        let mut ts = ws.read_transport_state();
        ts.mls = Some(c.mls.clone());
        if let Some(a) = &c.accepted {
            ts.accepted = a.clone();
        }
        if let Some(w) = &c.welcomes {
            ts.rekey_welcomes = w.clone();
        }
        ws.write_transport_state(&ts).inspect_err(|_| ws.torn = true)
    }
}

/// A ratchet and the windows taken with it.
pub(crate) type Merge = (Vec<u8>, Option<AcceptedWindows>);

#[derive(Default)]
pub(crate) struct LogTail {
    /// Written, not covered by an fsync.
    unsynced: VecDeque<Entry>,
    /// Not written, or cut off again.
    waiting: VecDeque<(Entry, usize)>,
    /// The size of `waiting`.
    bytes: usize,
    /// An append came out of order: a fault of the caller no retry mends.
    /// The log takes nothing more, and nothing passes it before a restart.
    broken: bool,
    tried: Option<Instant>,
    said: Option<Instant>,
    /// The newest of each kind that waits for the log.
    pub(crate) cursors: Option<Box<TransportState>>,
    pub(crate) merge: Option<Merge>,
    pub(crate) accepted: Option<AcceptedWindows>,
    pub(crate) snapshot: Option<WorkspaceSnapshot>,
}

impl LogTail {
    pub(crate) fn is_behind(&self, ws: &OpenedWorkspace) -> bool {
        ws.torn || self.broken || !self.waiting.is_empty()
    }

    /// Whether the next try is due.
    pub(crate) fn is_due(&self) -> bool {
        self.tried.map_or(true, |at| at.elapsed() >= RETRY)
    }

    pub(crate) fn owed(&self) -> usize {
        self.waiting.len().saturating_add(self.unsynced.len())
    }

    /// Append `entry` behind all that waits; `false` = it waits too.
    pub(crate) fn push(&mut self, ws: &mut OpenedWorkspace, state: &LogState, entry: Entry) -> bool {
        let (got, next) = (entry.env().seq, self.waiting.back().map_or(ws.next_seq, |(e, _)| e.env().seq.saturating_add(1)));
        if self.broken || got != next {
            if !std::mem::replace(&mut self.broken, true) {
                tracing::error!(got, next, "log=out_of_order");
            }
            self.publish(ws, state);
            return false;
        }
        if let Entry::Commit(c) = &entry {
            // older than the commit's own
            self.merge = None;
            if c.accepted.is_some() {
                self.accepted = None;
            }
        }
        if !self.is_behind(ws) {
            match entry.write(ws) {
                Ok(()) => {
                    self.unsynced.push_back(entry);
                    return true;
                }
                Err(e) => self.failed(&e),
            }
        }
        let size = entry.size();
        self.bytes = self.bytes.saturating_add(size);
        self.waiting.push_back((entry, size));
        self.publish(ws, state);
        false
    }

    /// Write what waits and sync; `true` = the log is complete on disk.
    pub(crate) fn settle(&mut self, ws: &mut OpenedWorkspace, state: &LogState) -> bool {
        let was = self.is_behind(ws);
        let done = self.try_settle(ws);
        match &done {
            Ok(()) if was || self.said.is_some() => {
                self.said = None;
                tracing::info!(seq = ws.synced_next.saturating_sub(1), "log=complete");
            }
            Ok(()) => {}
            Err(e) => self.failed(e),
        }
        self.publish(ws, state);
        done.is_ok()
    }

    fn try_settle(&mut self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        // a rotation synced these
        while self.unsynced.front().is_some_and(|e| e.env().seq < ws.synced_next) {
            self.unsynced.pop_front();
        }
        if ws.torn {
            ws.cut_unsynced()?;
        }
        if ws.next_seq == ws.synced_next {
            while let Some(e) = self.unsynced.pop_back() {
                let size = e.size();
                self.bytes = self.bytes.saturating_add(size);
                self.waiting.push_front((e, size));
            }
        }
        while let Some((e, _)) = self.waiting.front() {
            e.write(ws)?;
            if let Some((e, size)) = self.waiting.pop_front() {
                self.bytes = self.bytes.saturating_sub(size);
                self.unsynced.push_back(e);
            }
        }
        ws.sync()?;
        self.unsynced.clear();
        if self.broken {
            return Err(StorageError::Corrupt("append out of order".to_string()));
        }
        Ok(())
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

    /// `ts` with everything that waits for the log.
    pub(crate) fn overlay(&self, ts: &mut TransportState) {
        if let Some(state) = &self.cursors {
            merge_cursors(ts, (**state).clone());
        }
        if let Some((mls, accepted)) = &self.merge {
            ts.mls = Some(mls.clone());
            if let Some(a) = accepted {
                ts.accepted = a.clone();
            }
        }
        if let Some(a) = &self.accepted {
            ts.accepted = a.clone();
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
        state.synced.store(ws.synced_next.saturating_sub(1), Ordering::SeqCst);
    }

    /// Give the newest owed Welcomes to a commit that waits with older ones.
    pub(crate) fn amend_welcomes(&mut self, welcomes: &[PendingRekeyWelcome]) -> bool {
        let last = self.waiting.iter_mut().map(|(e, _)| e).chain(self.unsynced.iter_mut()).filter_map(|e| match e {
            Entry::Commit(c) => c.welcomes.as_mut(),
            Entry::Event(_) => None,
        });
        let mut any = false;
        for w in last {
            *w = welcomes.to_vec();
            any = true;
        }
        any
    }
}
