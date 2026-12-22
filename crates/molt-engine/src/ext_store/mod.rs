// SPDX-License-Identifier: GPL-3.0-or-later

//! The replicated store for content from outside (`docs/11_consulate.md`):
//! records come in over control frames or from this seat, are kept beside
//! the workspace, and are compared with the peers' by summaries.
//!
//! [`shelf`] and [`sync`] serve any book; [`consulate`] holds the rules of
//! this one, and the driver below runs it.

pub(crate) mod consulate;
pub(crate) mod shelf;
pub(crate) mod sync;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_core::consulate::ConsulateRefusal;
use molt_core::ext_store::{Book, ClosedKind, ExtRecord};
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::{
    record_frames, summary_frames, want_frame, Accepted, Assembler, ExtFrame, Hash, SUMMARY_ROWS_MAX, WANT_HELD_MAX,
    WANT_IDS_MAX,
};
use molt_storage::StorageError;

use self::consulate::{refusal, Life};
use self::shelf::{Shelf, StoreRecord};
use self::sync::{Mine, Sync, SUMMARY_MIN_SECS, SUMMARY_SECS};
use crate::consulate::client::Calls;
use crate::consulate::release::Release;
use crate::State;

const BOOK: Book = Book::Consulate;
/// Frames sent per beat.
const FRAMES_PER_BEAT: usize = 8;
/// Quiet after relays refused a frame, then one more per beat this often.
const PAUSE_SECS: u64 = 5;
const FASTER_SECS: u64 = 10;
/// Slots of the control queue left to everybody else.
const QUEUE_RESERVE: usize = 24;
/// Own records waiting to go out; a summary repairs what falls off.
const OUTBOX_MAX: usize = 1_024;
/// Record bytes that go to the disk without waiting.
const OWED_MAX: usize = 4 * 1024 * 1024;
/// The full sweep and the retry after a failed read.
const SWEEP_SECS: u64 = 60;
/// How long a request is not asked for: refused for good, or for want of
/// room.
const REFUSED_SECS: u64 = 86_400;
const FULL_SECS: u64 = 3_600;
const REFUSED_MAX: usize = 4_096;

pub(crate) type Store = Shelf<ExtRecord, Life, ClosedKind>;

/// What came of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Stored.
    Took,
    /// Here already, or beaten by what is here.
    Known,
    /// It needs something that is not here yet.
    Wait,
    /// Refused now.
    No(&'static str),
    /// There is no room for it now.
    Full(&'static str),
    /// Refused, and so will every record of its request be.
    Never(&'static str),
}

/// Records that cannot be judged yet, few and not for long.
#[derive(Default)]
pub(crate) struct Waiting {
    list: Vec<Waits>,
}

struct Waits {
    from: String,
    at: u64,
    root: Hash,
    len: usize,
    rec: ExtRecord,
}

impl Waiting {
    const ALL: usize = 64;
    const BYTES: usize = 4 * 1024 * 1024;
    const SECS: u64 = 300;

    pub(crate) fn of<'a>(&'a self, root: &'a Hash) -> impl Iterator<Item = &'a ExtRecord> {
        self.list.iter().filter(move |w| w.root == *root).map(|w| &w.rec)
    }

    fn bytes(&self) -> usize {
        self.list.iter().map(|w| w.len).sum()
    }

    /// Keeps one more; over the bound the sender with most loses its oldest.
    fn add(&mut self, w: Waits) {
        if self.list.iter().any(|x| x.rec == w.rec) {
            return;
        }
        self.list.push(w);
        while self.list.len() > Self::ALL || self.bytes() > Self::BYTES {
            let mut by: BTreeMap<&str, usize> = BTreeMap::new();
            for w in &self.list {
                // bytes and places weigh alike
                *by.entry(&w.from).or_default() += w.len + Self::BYTES / Self::ALL;
            }
            let most = by.into_iter().max_by_key(|(_, n)| *n).map(|(m, _)| m.to_string());
            let Some(i) = self.list.iter().position(|w| Some(&w.from) == most.as_ref()) else { return };
            self.list.remove(i);
        }
    }

    fn take(&mut self, root: Option<&Hash>) -> Vec<Waits> {
        let (out, keep) = std::mem::take(&mut self.list).into_iter().partition(|w| root.map_or(true, |r| w.root == *r));
        self.list = keep;
        out
    }
}

/// The store of the open workspace.
pub(crate) struct Open {
    pub(crate) shelf: Store,
    pub(crate) sync: Sync,
    frames: Assembler,
    pub(crate) waiting: Waiting,
    /// Roots to judge on the next beat.
    pub(crate) touched: BTreeSet<Hash>,
    /// Roots refused, until when.
    refused: BTreeMap<Hash, u64>,
    /// Own records to broadcast once durable.
    outbox: VecDeque<Hash>,
    /// Frames of the item being sent.
    tx: VecDeque<Vec<u8>>,
    /// The head the roots were judged on.
    head: Option<String>,
    pub(crate) swept_at: u64,
    written_at: u64,
    write_failed: bool,
    /// Frames per beat the relays take, since when, and the refusals seen.
    pace: usize,
    paced_at: u64,
    failed: u64,
    summary_due: u64,
    summary_sent: u64,
    online: BTreeSet<String>,
    noted_at: u64,
    /// The decisions waiting to leave.
    pub(crate) release: Release,
    /// Calls per API key.
    pub(crate) calls: Calls,
    /// The frontends show something else now.
    pub(crate) changed: bool,
    /// Requests and withdrawals new to this seat once caught up.
    news: BTreeSet<Hash>,
    /// A root was deleted.
    pub(crate) gone: bool,
}

impl Open {
    fn new(rid: &str, shelf: Store) -> Self {
        Self {
            shelf,
            sync: Sync::default(),
            frames: Assembler::new(rid),
            waiting: Waiting::default(),
            touched: BTreeSet::new(),
            refused: BTreeMap::new(),
            outbox: VecDeque::new(),
            tx: VecDeque::new(),
            head: None,
            swept_at: 0,
            written_at: 0,
            write_failed: false,
            pace: FRAMES_PER_BEAT,
            paced_at: 0,
            failed: 0,
            summary_due: 0,
            summary_sent: 0,
            online: BTreeSet::new(),
            noted_at: 0,
            release: Release::default(),
            calls: Calls::default(),
            changed: false,
            news: BTreeSet::new(),
            gone: false,
        }
    }

    /// Queues an own record for the peers.
    pub(crate) fn broadcast(&mut self, hash: Hash) {
        self.outbox.push_back(hash);
        if self.outbox.len() > OUTBOX_MAX {
            self.outbox.pop_front();
        }
    }

    fn note(&mut self, now: u64, from: &str, why: &str) {
        if now.saturating_sub(self.noted_at) >= SWEEP_SECS {
            self.noted_at = now;
            tracing::info!(%from, why, "ext_record=dropped");
        }
    }

    fn refuse(&mut self, id: Hash, until: u64) {
        if self.shelf.tomb(&id).is_some() {
            return;
        }
        if self.refused.len() >= REFUSED_MAX {
            if let Some(oldest) = self.refused.iter().min_by_key(|(_, until)| **until).map(|(id, _)| *id) {
                self.refused.remove(&oldest);
            }
        }
        self.refused.insert(id, until);
    }

    fn held_of(&self, id: &Hash) -> impl Iterator<Item = Hash> + '_ {
        self.shelf.root(id).into_iter().flat_map(|e| e.records().map(|h| h.hash))
    }
}

/// An odd summary number: its sender has not caught up and wants an answer
/// also when nothing differs.
fn asks(gen: u64) -> bool {
    gen % 2 == 1
}

/// What the shelf has of a root, for a comparison.
fn mine(shelf: &Store, refused: &BTreeMap<Hash, u64>, id: &Hash) -> Mine {
    if shelf.tomb(id).is_some() || refused.contains_key(id) {
        return Mine::Settled;
    }
    shelf.root(id).map_or(Mine::None, |e| Mine::Digest(e.digest()))
}

/// The store's place in the engine.
#[derive(Default)]
pub(crate) struct ExtRuntime {
    pub(crate) open: Option<Box<Open>>,
    retry_at: u64,
    /// Without a transport: what would have gone out.
    #[cfg(test)]
    pub(crate) sent: Option<Vec<Vec<u8>>>,
    /// And how much of it was refused.
    #[cfg(test)]
    pub(crate) failed: u64,
}

impl State {
    /// The store is open and holds what the others listed.
    pub(crate) fn ext_synced(&self) -> bool {
        self.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced)
    }

    /// Runs `f` on the open store with the state beside it.
    pub(crate) fn with_ext<T>(&mut self, f: impl FnOnce(&mut Self, &mut Open) -> T) -> Option<T> {
        let mut o = self.ext.open.take()?;
        let out = f(self, &mut o);
        self.ext.open = Some(o);
        Some(out)
    }

    /// Opens the store once the republic has the Consulate. A damaged index
    /// starts an empty one; an unreadable disk is tried again.
    fn ext_open_store(&mut self, now: u64) {
        if self.ext.open.is_some() || now < self.ext.retry_at {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let rid = self.republic_id();
        let damaged = |why: String| {
            tracing::error!(error = %why, "ext_store=damaged, starting empty");
            active.handle.reset_ext_blocking(BOOK).map(|()| Store::new(&rid))
        };
        let shelf = match active.handle.load_ext_blocking(BOOK) {
            Ok(l) => match l.index {
                None => Ok(Store::new(&rid)),
                Some(index) => Store::load(&rid, &index, &l.missing).or_else(damaged),
            },
            Err(e @ (StorageError::Corrupt(_) | StorageError::Crypto(_) | StorageError::TooLarge { .. })) => damaged(e.to_string()),
            Err(e) => Err(e),
        };
        match shelf {
            Ok(shelf) => self.ext.open = Some(Box::new(Open::new(&rid, shelf))),
            Err(e) => {
                tracing::warn!(error = %e, "ext_store=unavailable");
                self.ext.retry_at = now.saturating_add(SWEEP_SECS);
            }
        }
    }

    /// The store's beat.
    pub(crate) fn ext_tick(&mut self, now: u64) {
        #[cfg(test)]
        relay_tests::run_jobs(self);
        if !self.consulate_enabled() {
            // a displaced enabling vote; the files stay for its return
            self.ext.open = None;
            return;
        }
        self.ext_open_store(now);
        let seen = self.with_ext(|st, o| {
            o.frames.expire(now);
            o.sync.prune();
            o.waiting.list.retain(|w| now.saturating_sub(w.at) < Waiting::SECS);
            o.refused.retain(|_, until| now < *until);
            st.ext_sweep(o, now);
            st.ext_release(o, now);
            st.ext_settle(o, now);
            st.ext_write_if_due(o, now);
            st.ext_plan_summary(o, now);
            st.ext_send(o, now);
            // what closed a request may still come with the chain
            let news = if st.chain_behind() { BTreeSet::new() } else { std::mem::take(&mut o.news) };
            (news, std::mem::take(&mut o.gone))
        });
        let (news, gone) = seen.unwrap_or_default();
        if gone {
            // its thread leaves the views now and the disk on the next round
            self.compacted_at = 0;
        }
        let cards = self.settle_request_cards();
        if self.ext.open.as_mut().is_some_and(|o| std::mem::take(&mut o.changed)) || cards {
            self.emit_session(crate::SessionScope::Full);
        }
        if !news.is_empty() {
            self.external_news(&news);
        }
    }

    /// Judges the touched requests, and all of them after a new head or a
    /// minute.
    fn ext_sweep(&self, o: &mut Open, now: u64) {
        let head = self.chain.head.as_ref().map(|h| h.hash.clone());
        let moved = o.head != head;
        if moved {
            o.head = head;
            for w in o.waiting.take(None) {
                self.ext_take(o, w, now, false);
            }
        }
        let ids: Vec<Hash> = if moved || now.saturating_sub(o.swept_at) >= SWEEP_SECS {
            o.swept_at = now;
            o.shelf.expire_tombs(now);
            o.touched.clear();
            o.shelf.roots().map(|(id, _)| *id).collect()
        } else {
            std::mem::take(&mut o.touched).into_iter().collect()
        };
        if ids.is_empty() {
            return;
        }
        let facts = self.ext_facts(o, now);
        for id in &ids {
            self.ext_judge(o, &facts, id);
        }
    }

    /// Whether the store has caught up: what enough others listed is here.
    fn ext_settle(&self, o: &mut Open, now: u64) {
        o.sync.catching_up = !o.shelf.meta.synced;
        let (shelf, refused) = (&o.shelf, &o.refused);
        let met = o.sync.settle(now, |id| mine(shelf, refused, id));
        let need = self.threshold().min(self.roster().len().saturating_sub(1));
        if o.shelf.meta.synced || met < need || self.chain_behind() {
            return;
        }
        o.shelf.meta.synced = true;
        o.shelf.meta.settle_above = self.chain.head.as_ref().map_or(0, |h| h.height);
        o.shelf.touch();
        o.swept_at = 0;
        tracing::info!(peers = met, "ext_store=caught_up");
    }

    /// Makes the disk match. `false`: it does not.
    pub(crate) fn ext_write(&self, o: &mut Open, now: u64) -> bool {
        if !o.shelf.dirty() {
            return true;
        }
        let Some(active) = self.active.as_ref() else { return false };
        o.written_at = now;
        let done = o.shelf.step().and_then(|step| active.handle.apply_ext_blocking(BOOK, step).map_err(|e| e.to_string()));
        match done {
            Ok(()) => o.shelf.stepped(),
            Err(e) => {
                if !o.write_failed {
                    tracing::error!(error = %e, "ext_store=not_written");
                }
                o.write_failed = true;
                return false;
            }
        }
        o.write_failed = false;
        true
    }

    /// A large index is written less often: it is written whole.
    fn ext_write_if_due(&self, o: &mut Open, now: u64) {
        let every = 1 + o.shelf.total().index / (1024 * 1024);
        if now >= o.written_at.saturating_add(every) || o.shelf.owed() > OWED_MAX || o.written_at > now {
            self.ext_write(o, now);
        }
    }

    fn ext_plan_summary(&self, o: &mut Open, now: u64) {
        let me = self.member();
        let online: BTreeSet<String> = self.roster().into_iter().filter(|m| *m != me && self.member_online(m)).collect();
        if online.iter().any(|m| !o.online.contains(m)) {
            o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS).max(now));
        }
        o.online = online;
        if o.summary_sent > now {
            // the clock went back
            (o.summary_sent, o.summary_due) = (0, now);
        }
        if !o.shelf.meta.synced {
            o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS));
        }
    }

    fn ext_failed(&self) -> u64 {
        #[cfg(test)]
        if self.ext.sent.is_some() {
            return self.ext.failed;
        }
        self.group_net.as_ref().map_or(0, |g| g.handle.controls_failed())
    }

    /// Frames to send on this beat. A relay that limits its rate refuses
    /// what is over: the store backs off, the chain's frames share it.
    fn ext_pace(&self, o: &mut Open, now: u64) -> usize {
        let failed = self.ext_failed();
        if failed != o.failed {
            // a new runtime counts from zero
            if failed > o.failed {
                (o.pace, o.paced_at) = (1, now + PAUSE_SECS);
            }
            o.failed = failed;
        }
        if now < o.paced_at {
            return 0;
        }
        if o.pace < FRAMES_PER_BEAT && now >= o.paced_at + FASTER_SECS {
            (o.pace, o.paced_at) = (o.pace + 1, now);
        }
        o.pace
    }

    fn ext_room(&self) -> usize {
        #[cfg(test)]
        if let Some(sent) = self.ext.sent.as_ref() {
            return 64usize.saturating_sub(sent.len());
        }
        self.group_net.as_ref().map_or(0, |g| g.handle.control_room())
    }

    fn ext_publish(&mut self, frame: Vec<u8>) -> bool {
        #[cfg(test)]
        if let Some(sent) = self.ext.sent.as_mut() {
            sent.push(frame);
            return true;
        }
        self.group_net.as_ref().is_some_and(|g| g.handle.publish_control(frame))
    }

    /// Sends the beat's frames, one item after the other: own records, a
    /// want, the summary, then what others lack.
    fn ext_send(&mut self, o: &mut Open, now: u64) {
        for _ in 0..self.ext_pace(o, now) {
            if self.ext_room() <= QUEUE_RESERVE || (o.tx.is_empty() && !self.ext_next(o, now)) {
                return;
            }
            let Some(frame) = o.tx.front().cloned() else { return };
            if !self.ext_publish(frame) {
                return;
            }
            o.tx.pop_front();
        }
    }

    /// Fills the send queue with the next item. `false`: nothing to say.
    fn ext_next(&self, o: &mut Open, now: u64) -> bool {
        // what others hear of must survive a crash here
        while !o.shelf.dirty() {
            let Some(hash) = o.outbox.pop_front() else { break };
            if self.ext_record_frames(o, &hash) {
                return true;
            }
        }
        self.ext_next_want(o, now) || self.ext_next_summary(o, now) || self.ext_next_serve(o, now)
    }

    pub(crate) fn ext_bytes(&self, o: &Open, hash: &Hash) -> Option<Vec<u8>> {
        if let Ok(bytes) = o.shelf.bytes(hash)? {
            return Some(bytes);
        }
        let name = hex::encode(hash);
        match self.active.as_ref()?.handle.load_ext_record_blocking(BOOK, &name) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(record = %name, error = %e, "ext_record=unreadable");
                None
            }
        }
    }

    fn ext_record_frames(&self, o: &mut Open, hash: &Hash) -> bool {
        let frames = self.ext_bytes(o, hash).and_then(|b| record_frames(BOOK, *hash, &b).ok());
        o.tx.extend(frames.into_iter().flatten());
        !o.tx.is_empty()
    }

    fn ext_next_want(&self, o: &mut Open, now: u64) -> bool {
        // keys and epochs come with the chain
        if self.chain_behind() {
            return false;
        }
        let shelf = &o.shelf;
        let records = |id: &Hash| shelf.root(id).map_or(0, |e| e.records().count());
        let ids = o.sync.next_want(now, WANT_IDS_MAX, records, WANT_HELD_MAX);
        if ids.is_empty() {
            return false;
        }
        let held: BTreeSet<Hash> = ids.iter().flat_map(|id| o.held_of(id)).take(WANT_HELD_MAX).collect();
        o.tx.extend(want_frame(BOOK, &ids, &held).ok());
        !o.tx.is_empty()
    }

    fn ext_next_summary(&self, o: &mut Open, now: u64) -> bool {
        if now < o.summary_due {
            return false;
        }
        o.summary_due = now.saturating_add(SUMMARY_SECS);
        o.summary_sent = now;
        // peers ignore a number that does not grow, also after a restart
        let gen = now.max(o.shelf.meta.gen.saturating_add(1));
        o.shelf.meta.gen = if asks(gen) == o.shelf.meta.synced { gen.saturating_add(1) } else { gen };
        o.shelf.touch();
        if !self.ext_write(o, now) {
            return false;
        }
        let mut rows = o.shelf.rows();
        if rows.len() > SUMMARY_ROWS_MAX {
            tracing::error!(rows = rows.len(), "ext_summary=truncated");
            rows = rows.into_iter().take(SUMMARY_ROWS_MAX).collect();
        }
        o.tx.extend(summary_frames(BOOK, o.shelf.meta.gen, &rows).into_iter().flatten());
        !o.tx.is_empty()
    }

    fn ext_next_serve(&self, o: &mut Open, now: u64) -> bool {
        while let Some(hash) = o.sync.next_serve(now) {
            let Some(bytes) = self.ext_bytes(o, &hash) else {
                o.sync.forget(&hash);
                continue;
            };
            let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if o.sync.served(&hash, None, (len, o.shelf.total().disk), now) {
                o.tx.extend(record_frames(BOOK, hash, &bytes).into_iter().flatten());
                return !o.tx.is_empty();
            }
        }
        false
    }

    /// A store frame landed. The sender is the MLS sender.
    pub(crate) fn cmd_net_ext_frame(&mut self, from: &str, body: &[u8]) -> Result<Reply, MoltError> {
        let now = self.presence_now();
        if from == self.member() || !self.roster().iter().any(|m| m == from) {
            return Ok(Reply::Ack);
        }
        self.with_ext(|st, o| {
            if !o.sync.admits(from, now) {
                return o.note(now, from, "too many frames");
            }
            match ExtFrame::from_frame(body) {
                Ok(frame) => st.ext_frame(o, from, frame, now),
                Err(e) => tracing::debug!(%from, error = %e, "ext_frame=dropped"),
            }
        });
        Ok(Reply::Ack)
    }

    fn ext_frame(&self, o: &mut Open, from: &str, frame: ExtFrame, now: u64) {
        if let ExtFrame::Part(p) = &frame {
            if o.sync.queued(&p.hash) {
                let mut sync = std::mem::take(&mut o.sync);
                let len = sync.part_by_other(&p.hash, (usize::from(p.index), &p.bytes), || self.ext_bytes(o, &p.hash));
                o.sync = sync;
                if let Some(len) = len {
                    o.sync.served(&p.hash, Some(from), (len, o.shelf.total().disk), now);
                }
            }
        }
        let shelf = &o.shelf;
        match o.frames.accept(now, from, frame, |h| shelf.holds(h)) {
            Accepted::Nothing => {}
            Accepted::Bad(why) => o.note(now, from, why),
            Accepted::Record { bytes, .. } => match ExtRecord::read(&bytes) {
                Ok(rec) => {
                    let waits = Waits { from: from.to_string(), at: now, root: rec.root(), len: bytes.len(), rec };
                    self.ext_take(o, waits, now, false);
                }
                Err(_) => o.note(now, from, "form"),
            },
            Accepted::Summary { gen, rows, .. } => {
                let (shelf, refused) = (&o.shelf, &o.refused);
                let held: BTreeSet<Hash> = shelf.roots().map(|(id, _)| *id).collect();
                let differs = o.sync.listing(from, (gen, rows), now, &held, |id| mine(shelf, refused, id));
                match differs {
                    Some(true) => {
                        o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS).max(now + 1));
                    }
                    // equal, and the peer waits to hear so
                    Some(false) if asks(gen) && now.saturating_sub(o.summary_sent) >= SUMMARY_MIN_SECS => o.summary_due = now + 1,
                    _ => {}
                }
            }
            Accepted::Want(w) => {
                let mut online: Vec<String> = self.roster().into_iter().filter(|m| self.member_online(m)).collect();
                online.sort();
                for id in &w.ids {
                    if o.shelf.root(id).is_none() {
                        continue;
                    }
                    let lacks: Vec<Hash> = o.held_of(id).filter(|h| !w.held.contains(h)).collect();
                    o.sync.queue(from, *id, lacks, now, &self.member(), &online);
                }
            }
        }
    }

    /// Judges one record from a peer; one that opened a request lets in what
    /// waited for it.
    fn ext_take(&self, o: &mut Open, w: Waits, now: u64, local: bool) -> Verdict {
        if o.write_failed && !local {
            return Verdict::No("disk");
        }
        let opens = o.shelf.root(&w.root).is_none();
        let news = opens || (matches!(w.rec, ExtRecord::Cancel(_)) && !o.shelf.root(&w.root).is_some_and(self::consulate::has_cancel));
        let verdict = self.ext_place(o, &w.rec, now, local);
        match verdict {
            Verdict::Took => {
                o.sync.took(now);
                o.changed = true;
                if news && o.shelf.meta.synced {
                    o.news.insert(w.root);
                }
                if opens {
                    for next in o.waiting.take(Some(&w.root)) {
                        self.ext_take(o, next, now, local);
                    }
                }
            }
            Verdict::Known => {}
            Verdict::Wait => o.waiting.add(w),
            Verdict::No(why) => o.note(now, &w.from, why),
            Verdict::Full(why) => {
                o.note(now, &w.from, why);
                if opens {
                    // its other half need not wait
                    o.waiting.list.retain(|x| x.root != w.root || x.from != w.from);
                    o.refuse(w.root, now.saturating_add(FULL_SECS));
                }
            }
            Verdict::Never(why) => {
                o.note(now, &w.from, why);
                o.refuse(w.root, now.saturating_add(REFUSED_SECS));
            }
        }
        verdict
    }

    /// Stores records this seat made or took from a client, durably, and
    /// owes them to the peers. A request comes with its intake.
    ///
    /// # Errors
    /// Why one of them may not stay, or the disk did not take it.
    pub(crate) fn ext_put_local(&mut self, records: Vec<ExtRecord>) -> Result<(), ConsulateRefusal> {
        let now = self.presence_now();
        let from = self.member();
        self.with_ext(|st, o| {
            let names: Vec<Hash> = records.iter().map(|r| o.shelf.name(r)).collect();
            for rec in records {
                let w = Waits { from: from.clone(), at: now, root: rec.root(), len: rec.write().len(), rec };
                let root = w.root;
                let verdict = st.ext_take(o, w, now, true);
                if let Verdict::No(why) | Verdict::Full(why) | Verdict::Never(why) = verdict {
                    o.waiting.take(Some(&root));
                    return Err(refusal(why, matches!(verdict, Verdict::Full(_))));
                }
            }
            if names.iter().any(|h| !o.shelf.holds(h)) {
                return Err(ConsulateRefusal::Malformed("incomplete".to_string()));
            }
            if !st.ext_write(o, now) {
                return Err(ConsulateRefusal::NotWritten);
            }
            for hash in names {
                o.broadcast(hash);
            }
            Ok(())
        })
        .unwrap_or(Err(ConsulateRefusal::StoreBehind))
    }
}

#[cfg(test)]
mod relay_tests;
#[cfg(test)]
mod tests;
