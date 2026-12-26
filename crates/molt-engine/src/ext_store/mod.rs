// SPDX-License-Identifier: GPL-3.0-or-later

//! The replicated store for content from outside (`docs_archive/consulate/consulate.md`):
//! records come in over control frames or from this seat, are kept beside
//! the workspace, and are compared with the peers' by summaries.
//!
//! [`shelf`] and [`sync`] serve any book; [`consulate`] holds the rules of
//! the Consulate, and the driver below runs any book that states its [`Rules`].

pub(crate) mod bots;
pub(crate) mod consulate;
mod carry;
pub(crate) mod files;
mod landing;
pub(crate) mod member_files;
pub(crate) mod outbox;
pub(crate) mod shelf;
pub(crate) mod sync;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use molt_core::consulate::ConsulateRefusal;
use molt_core::ext_store::{Book, ClosedKind, ExtRecord, EXT_FILES_CAP};
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::{
    record_frames, summary_frames, want_frame, Accepted, Assembler, ExtFrame, Hash, SUMMARY_ROWS_MAX, WANT_HELD_MAX,
    WANT_IDS_MAX,
};
use molt_storage::StorageError;
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::oneshot;

use self::bots::Bots;
use self::consulate::{refusal, Consulate, Life};
use self::files::FileBook;
use self::outbox::{Outbox, OUTBOX_MAX};
use self::shelf::{RootLife, Shelf, StoreRecord};
use self::sync::{Mine, Sync, SUMMARY_MIN_SECS, SUMMARY_SECS};
use crate::consulate::client::Calls;
use crate::consulate::release::Release;
use crate::diplomacy::Diplomacy;
use crate::State;

/// Frames sent per beat.
const FRAMES_PER_BEAT: usize = 8;
/// Quiet after relays refused a frame, then one more per beat this often.
const PAUSE_SECS: u64 = 5;
const FASTER_SECS: u64 = 10;
/// While the relays are congested, one frame this often; they count as
/// congested this long after a refusal.
const YIELD_SECS: u64 = 5;
const CONGESTED_SECS: u64 = 10;
/// Slots of the control queue left to everybody else.
const QUEUE_RESERVE: usize = 24;
/// This many first marks go before one own record that waits.
const MARKS_FIRST: u8 = 3;
/// Record bytes that go to the disk without waiting.
const OWED_MAX: usize = 4 * 1024 * 1024;
/// Bytes of an index whose write takes no longer than a beat may.
const WAIT_BELOW: u64 = 1024 * 1024;
/// The full sweep and the retry after a failed read.
const SWEEP_SECS: u64 = 60;
/// How long a request refused for good is not asked for.
const REFUSED_SECS: u64 = 86_400;
/// How long one there was no room for is not asked for on the word of the
/// seat it came from; shorter while catching up.
const FULL_SECS: u64 = 3_600;
const FULL_AGAIN_SECS: u64 = 300;
const REFUSED_MAX: usize = 4_096;
/// Roots remembered that never came in a catch-up.
const GIVEN_UP_MAX: usize = 1_024;
/// This seat was away when a beat is this late.
const AWAY_SECS: u64 = 30;
/// How long summaries name a new root v0.2.1 cannot read, and how often then.
const LATER_SECS: u64 = 86_400;
/// Its first summaries follow each other soon: one may get lost.
const AGAIN: u8 = 3;

pub(crate) type Store = Shelf<ExtRecord, Life, ClosedKind>;

type StoreOf<B> = Shelf<<B as Rules>::Rec, <B as Rules>::Life, <B as Rules>::End>;

/// What one book decides for itself.
pub(crate) trait Rules: Sized + 'static {
    const BOOK: Book;
    /// A record can let in what waits for it under another root.
    const OPENS_OTHERS: bool = false;
    /// What never came in the catch-up is noted: this seat may have signed on it.
    const NOTES_MISSING: bool = false;
    /// Its doors open only once it was compared in this run: until then it
    /// asks the others for their lists.
    const COMPARES_FIRST: bool = false;
    /// A peer may still have what brings back a root that ended so.
    fn may_return(_: &Self::End) -> bool {
        false
    }
    type Rec: StoreRecord + PartialEq;
    /// Its own state of a root.
    type Life: RootLife;
    /// Why a root is gone.
    type End: Clone + Serialize + DeserializeOwned;
    /// The chain and the roster as one sweep needs them.
    type Facts;

    fn enabled(st: &State) -> bool;
    fn runtime(st: &State) -> &ExtRuntime<Self>;
    fn runtime_mut(st: &mut State) -> &mut ExtRuntime<Self>;
    fn facts(st: &State, o: &mut Open<Self>, now: u64) -> Self::Facts;
    /// Brings one root up to date.
    fn judge(st: &State, o: &mut Open<Self>, facts: &Self::Facts, id: &Hash);
    /// Judges one record and stores it if it may stay.
    fn place(st: &State, o: &mut Open<Self>, rec: &Self::Rec, now: u64, local: bool) -> Verdict;
    /// Before the roots are judged.
    fn begins(_: &State, _: &mut Open<Self>) {}
    /// After the roots were judged; the flag says whether all were.
    fn swept(_: &State, _: &mut Open<Self>, _: u64, _: bool) {}
    /// Nothing is asked for while blocks may be missing here.
    fn chain_waits(st: &State, _: &Open<Self>) -> bool {
        st.chain_behind()
    }
    /// Whether what `group` brought may wait for its record.
    fn takes_from(_: &State, _group: &str) -> bool {
        true
    }
    /// This seat's place among those that may hand on the files of `root` that
    /// came another way than from the group. `None`: others have them already.
    fn hands_on(_: &State, _: &Open<Self>, _root: &Hash) -> Option<u64> {
        Some(0)
    }
    /// The roots a seat on v0.2.1 drops as long as it lacks these, which it
    /// cannot read.
    fn dropped_without(_: &State, _: &Open<Self>, _later: &BTreeSet<Hash>) -> Vec<Hash> {
        Vec::new()
    }
    /// The members hear of its root when this record comes in.
    fn is_news(_: &Open<Self>, _: &Self::Rec) -> bool {
        false
    }
}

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
pub(crate) struct Waiting<R = ExtRecord> {
    list: Vec<Waits<R>>,
}

struct Waits<R> {
    from: String,
    at: u64,
    root: Hash,
    len: usize,
    rec: R,
}

const WAITING_MAX: usize = 64;
const WAITING_BYTES: usize = 4 * 1024 * 1024;
const WAITING_SECS: u64 = 300;

impl<R: PartialEq> Waiting<R> {
    pub(crate) fn of<'a>(&'a self, root: &'a Hash) -> impl Iterator<Item = &'a R> {
        self.list.iter().filter(move |w| w.root == *root).map(|w| &w.rec)
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &R> {
        self.list.iter().map(|w| &w.rec)
    }

    fn bytes(&self) -> usize {
        self.list.iter().map(|w| w.len).sum()
    }

    /// Keeps one more; over the bound the sender with most loses its oldest.
    fn add(&mut self, w: Waits<R>) {
        if self.list.iter().any(|x| x.rec == w.rec) {
            return;
        }
        self.list.push(w);
        while self.list.len() > WAITING_MAX || self.bytes() > WAITING_BYTES {
            let mut by: BTreeMap<&str, usize> = BTreeMap::new();
            for w in &self.list {
                // bytes and places weigh alike
                *by.entry(&w.from).or_default() += w.len + WAITING_BYTES / WAITING_MAX;
            }
            let most = by.into_iter().max_by_key(|(_, n)| *n).map(|(m, _)| m.to_string());
            let Some(i) = self.list.iter().position(|w| Some(&w.from) == most.as_ref()) else { return };
            self.list.remove(i);
        }
    }

    fn take(&mut self, root: Option<&Hash>) -> Vec<Waits<R>> {
        let (out, keep) = std::mem::take(&mut self.list).into_iter().partition(|w| root.map_or(true, |r| w.root == *r));
        self.list = keep;
        out
    }
}

/// The store of the open workspace.
pub(crate) struct Open<B: Rules = Consulate> {
    pub(crate) shelf: StoreOf<B>,
    pub(crate) sync: Sync,
    /// The files of its records.
    pub(crate) files: Option<FileBook>,
    frames: Assembler,
    pub(crate) waiting: Waiting<B::Rec>,
    /// Roots to judge on the next beat.
    pub(crate) touched: BTreeSet<Hash>,
    /// Roots refused, until when.
    refused: BTreeMap<Hash, u64>,
    /// The same for want of room, by the seat they came from.
    full: BTreeMap<(Hash, String), u64>,
    /// Own records to broadcast.
    outbox: Outbox,
    /// The first marks on others' requests with the step that makes each
    /// durable, and how many went in a row.
    marks: VecDeque<(Hash, u64)>,
    marks_run: u8,
    /// The step on its way to the disk.
    writing: Option<Receiver<Result<(), StorageError>>>,
    /// The step that makes the next summary's number durable.
    summary_step: Option<u64>,
    /// Frames of the item being sent.
    tx: VecDeque<Vec<u8>>,
    /// The question that item is, and those that wait to hear of a relay.
    question: Option<u64>,
    asked: Vec<(u64, oneshot::Receiver<()>)>,
    /// The head the roots were judged on.
    head: Option<String>,
    pub(crate) swept_at: u64,
    beat_at: u64,
    /// Summaries still to come soon after a start or an absence, and who
    /// has answered since.
    again: u8,
    heard: BTreeSet<String>,
    /// It was compared in this run ([`State::ext_is_level`]).
    pub(crate) level: bool,
    /// The same, whether it ever caught up or not.
    pub(crate) met: bool,
    /// The seats whose first listing since a start or an absence was looked
    /// at, and the roots that differed there and are still on their way.
    looked: BTreeSet<String>,
    unsure: BTreeSet<Hash>,
    /// When enough of the others were here last, by the running clock.
    met_at: u64,
    written_at: u64,
    write_failed: bool,
    /// An index smaller than this is waited for.
    wait_below: u64,
    /// Frames per beat the relays take, since when, and the refusals seen.
    pace: usize,
    paced_at: u64,
    failed: u64,
    /// When the last frame went out.
    sent_at: u64,
    pub(crate) summary_due: u64,
    summary_sent: u64,
    /// When a summary last named every root, and whether the next one has to.
    listed_all: Option<u64>,
    list_all: bool,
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

impl<B: Rules> Open<B> {
    /// Whether a seat's first listing had `id` in another state than here and
    /// that is still on its way: this store may be an older copy.
    pub(crate) fn is_fetching(&self, id: &Hash) -> bool {
        let new = self.sync.listers().any(|m| !self.looked.contains(m) && self.sync.is_fetching(m, id));
        new || self.unsure.contains(id) && self.sync.listers().any(|m| self.sync.is_fetching(m, id))
    }

    /// Whether the members may go by it: it caught up once, or was compared in
    /// this run, which one seat away for good cannot prevent.
    pub(crate) fn is_current(&self) -> bool {
        self.shelf.meta.synced || self.met
    }

    /// Notes them; `true`: one of before came or was given up.
    pub(crate) fn note_fetching(&mut self) -> bool {
        let Self { looked, unsure, sync, .. } = self;
        for m in sync.listers().filter(|m| !looked.contains(*m)).cloned().collect::<Vec<_>>() {
            unsure.extend(sync.fetching(&m));
            looked.insert(m);
        }
        let before = unsure.len();
        unsure.retain(|id| sync.listers().any(|m| sync.is_fetching(m, id)));
        unsure.len() != before
    }

    fn new(rid: &str, shelf: StoreOf<B>) -> Self {
        Self {
            shelf,
            sync: Sync::default(),
            files: None,
            frames: Assembler::new(rid),
            waiting: Waiting { list: Vec::new() },
            touched: BTreeSet::new(),
            refused: BTreeMap::new(),
            full: BTreeMap::new(),
            outbox: Outbox::default(),
            marks: VecDeque::new(),
            marks_run: 0,
            writing: None,
            summary_step: None,
            tx: VecDeque::new(),
            question: None,
            asked: Vec::new(),
            head: None,
            swept_at: 0,
            beat_at: 0,
            again: AGAIN,
            heard: BTreeSet::new(),
            level: false,
            met: false,
            looked: BTreeSet::new(),
            unsure: BTreeSet::new(),
            met_at: 0,
            written_at: 0,
            write_failed: false,
            wait_below: WAIT_BELOW,
            pace: FRAMES_PER_BEAT,
            paced_at: 0,
            failed: 0,
            sent_at: 0,
            summary_due: 0,
            summary_sent: 0,
            listed_all: None,
            list_all: false,
            online: BTreeSet::new(),
            noted_at: 0,
            release: Release::default(),
            calls: Calls::default(),
            changed: false,
            news: BTreeSet::new(),
            gone: false,
        }
    }

    /// This seat was away: what it heard before says nothing of now, and it
    /// asks what it missed.
    pub(crate) fn forget_heard(&mut self) {
        (self.summary_due, self.again) = (0, AGAIN);
        self.heard.clear();
        (self.level, self.met) = (false, false);
    }

    /// The disk took nothing: no question under way counts, and the one made
    /// does not go out.
    fn disk_failed(&mut self) {
        self.write_failed = true;
        self.sync.void();
        self.asked.clear();
        if self.question.take().is_some() {
            self.tx.clear();
        }
    }

    pub(crate) fn take_news(&mut self) -> BTreeSet<Hash> {
        std::mem::take(&mut self.news)
    }

    /// Queues an own record for the peers.
    pub(crate) fn broadcast(&mut self, hash: Hash) {
        let Some((root, client)) = self.shelf.line_of(&hash) else { return };
        self.outbox.push(client, root, (hash, self.shelf.stamp()));
    }

    /// Queues a first mark: a client waits for it.
    pub(crate) fn broadcast_mark(&mut self, hash: Hash) {
        self.marks.push_back((hash, self.shelf.stamp()));
        if self.marks.len() > OUTBOX_MAX {
            self.marks.pop_front();
        }
    }

    /// The next own record to go out. What others hear of must survive a
    /// crash here.
    fn next_own(&mut self) -> Option<Hash> {
        let durable = |step: u64| self.shelf.is_durable(step);
        let (mark, own) = (self.marks.front().is_some_and(|(_, step)| durable(*step)), self.outbox.is_ready(durable));
        if mark && (self.marks_run < MARKS_FIRST || !own) {
            self.marks_run = self.marks_run.saturating_add(1);
            return self.marks.pop_front().map(|(hash, _)| hash);
        }
        self.marks_run = 0;
        self.outbox.pop(durable)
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
        keep(&mut self.refused, id, until);
    }

    /// There was no room for `id` as `from` sent it.
    fn no_room(&mut self, id: Hash, from: &str, now: u64) {
        let secs = if self.shelf.meta.synced { FULL_SECS } else { FULL_AGAIN_SECS };
        keep(&mut self.full, (id, from.to_string()), now.saturating_add(secs));
    }

    fn held_of(&self, id: &Hash) -> impl Iterator<Item = Hash> + '_ {
        self.shelf.root(id).into_iter().flat_map(|e| e.records().map(|h| h.hash))
    }
}

/// Adds a refusal; over the bound the one that ends first goes.
fn keep<K: Ord + Clone>(map: &mut BTreeMap<K, u64>, key: K, until: u64) {
    if map.len() >= REFUSED_MAX {
        if let Some(first) = map.iter().min_by_key(|(_, until)| **until).map(|(k, _)| k.clone()) {
            map.remove(&first);
        }
    }
    map.insert(key, until);
}

/// An odd summary number: its sender has not caught up and wants an answer
/// also when nothing differs.
fn asks(gen: u64) -> bool {
    gen % 2 == 1
}

/// What the shelf has of a root, for a comparison.
fn mine<B: Rules>(shelf: &StoreOf<B>, refused: &BTreeMap<Hash, u64>, id: &Hash) -> Mine {
    if refused.contains_key(id) {
        return Mine::Settled;
    }
    if let Some(t) = shelf.tomb(id) {
        return if B::may_return(&t.kind) { Mine::Gone } else { Mine::Settled };
    }
    shelf.root(id).map_or(Mine::None, |e| Mine::Digest(e.digest()))
}

/// The store's place in the engine.
pub(crate) struct ExtRuntime<B: Rules = Consulate> {
    pub(crate) open: Option<Box<Open<B>>>,
    retry_at: u64,
    /// Where the running clock starts.
    started: Option<Instant>,
    /// Without a transport: what would have gone out.
    #[cfg(test)]
    pub(crate) sent: Option<Vec<Vec<u8>>>,
    /// The running clock.
    #[cfg(test)]
    pub(crate) mono: Option<u64>,
    /// And how much of it was refused.
    #[cfg(test)]
    pub(crate) failed: u64,
    /// The chain wants the relays.
    #[cfg(test)]
    pub(crate) congested: bool,
    /// What becomes of a frame; `None`: all are taken.
    #[cfg(test)]
    pub(crate) fate: Option<fn(&[u8]) -> Fate>,
    /// Those whose word is still to come.
    #[cfg(test)]
    pub(crate) later: Vec<oneshot::Sender<()>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Taken,
    /// No relay took it.
    Refused,
    /// It went with its transport, which counted nothing.
    Dropped,
    /// A relay takes it, and word of that comes when the test says so.
    Later,
    /// It is not queued.
    Busy,
}

impl<B: Rules> ExtRuntime<B> {
    /// It is open, or the next beat opens it: no try failed.
    pub(crate) fn may_open(&self) -> bool {
        self.open.is_some() || self.retry_at == 0
    }
}

impl<B: Rules> Default for ExtRuntime<B> {
    fn default() -> Self {
        Self {
            open: None,
            retry_at: 0,
            started: None,
            #[cfg(test)]
            sent: None,
            #[cfg(test)]
            mono: None,
            #[cfg(test)]
            failed: 0,
            #[cfg(test)]
            congested: false,
            #[cfg(test)]
            fate: None,
            #[cfg(test)]
            later: Vec::new(),
        }
    }
}

/// Why records of this seat were not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotPut {
    Refused(&'static str),
    Full(&'static str),
    Incomplete,
    /// A seat's build does not read records with files.
    FilesUnready,
    /// A file it names did not come in before.
    FileMissing,
    Disk,
    NotOpen,
}

impl std::fmt::Display for NotPut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Refused(why) | Self::Full(why) => why,
            Self::Incomplete => "incomplete",
            Self::FilesUnready => "a seat takes no files yet",
            Self::FileMissing => "file not uploaded",
            Self::Disk => "disk",
            Self::NotOpen => "store not open",
        })
    }
}

impl State {
    /// Seconds on a clock nobody sets. Only differences count; it starts
    /// again with the program.
    pub(crate) fn passed_secs(&self) -> u64 {
        #[cfg(test)]
        if let Some(secs) = self.ext.mono.or(self.presence.clock_override) {
            return secs;
        }
        self.ext.started.map_or(0, |at| at.elapsed().as_secs())
    }

    /// The running clock at a height that leaves room for what was before the
    /// start: every interval and budget of the exchange, so that a wall clock
    /// set back holds nothing up.
    pub(crate) fn ext_clock(&self) -> u64 {
        self.passed_secs().saturating_add(1 << 40)
    }

    /// Whether the store holds what enough others listed since this seat
    /// started or was away, and could take it; `None`: it kept not all that
    /// came. Stricter than `synced`, which stays set for good.
    pub(crate) fn ext_compared<B: Rules>(&self, o: &Open<B>) -> Option<bool> {
        self.ext_compared_since(o, &BTreeMap::new())
    }

    /// Whether the store was compared since the start, or since this seat was
    /// away, with as many as let a door open. What comes later does not undo it.
    fn ext_is_level<B: Rules>(&self, o: &Open<B>) -> bool {
        o.level || self.ext_compared_with(o, &BTreeMap::new(), self.ext_level_need()) == Some(true)
    }

    fn ext_level_need(&self) -> usize {
        self.roster().len().saturating_sub(self.threshold()).max(1)
    }

    /// The same of lists newer than those in `since` alone.
    pub(crate) fn ext_compared_since<B: Rules>(&self, o: &Open<B>, since: &BTreeMap<String, u64>) -> Option<bool> {
        self.ext_compared_with(o, since, self.threshold().min(self.roster().len().saturating_sub(1)))
    }

    /// Whether it was compared so, though it may never have caught up.
    fn ext_has_met<B: Rules>(&self, o: &Open<B>) -> bool {
        o.met || self.ext_met_with(o, &BTreeMap::new(), self.ext_level_need()) == Some(true)
    }

    fn ext_compared_with<B: Rules>(&self, o: &Open<B>, since: &BTreeMap<String, u64>, need: usize) -> Option<bool> {
        if o.shelf.meta.synced { self.ext_met_with(o, since, need) } else { Some(false) }
    }

    fn ext_met_with<B: Rules>(&self, o: &Open<B>, since: &BTreeMap<String, u64>, need: usize) -> Option<bool> {
        let (done, short) = o.sync.compared(o.heard.iter().filter(|m| o.sync.listed_since(m, since)), |id, from| o.full.contains_key(&(*id, from.to_string())));
        if o.write_failed || done + short < need {
            return Some(false);
        }
        (done >= need).then_some(true)
    }

    /// The store is open and holds what the others listed.
    pub(crate) fn ext_synced(&self) -> bool {
        self.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced)
    }

    /// Runs `f` on the open store with the state beside it.
    pub(crate) fn with_ext<B: Rules, T>(&mut self, f: impl FnOnce(&mut Self, &mut Open<B>) -> T) -> Option<T> {
        let mut o = B::runtime_mut(self).open.take()?;
        let out = f(self, &mut o);
        B::runtime_mut(self).open = Some(o);
        Some(out)
    }

    /// Opens the store once the republic has the book. A damaged index
    /// starts an empty one; an unreadable disk is tried again.
    fn ext_open_store<B: Rules>(&mut self) {
        let rt = B::runtime(self);
        if rt.open.is_some() || self.ext_clock() < rt.retry_at {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let rid = self.republic_id();
        let damaged = |why: String| {
            tracing::error!(error = %why, "ext_store=damaged, starting empty");
            active.handle.reset_ext_blocking(B::BOOK).map(|()| StoreOf::<B>::new(&rid))
        };
        let shelf = match active.handle.load_ext_blocking(B::BOOK) {
            Ok(l) => StoreOf::<B>::load(&rid, &l).or_else(damaged),
            Err(e @ (StorageError::Corrupt(_) | StorageError::Crypto(_) | StorageError::TooLarge { .. })) => damaged(e.to_string()),
            Err(e) => Err(e),
        };
        match shelf {
            Ok(shelf) => {
                let blobs = active.handle.ext_blobs(B::BOOK);
                let mut files = if B::BOOK == Book::Bots { FileBook::sharing(blobs) } else { FileBook::new(blobs) };
                files.mail.resume(&shelf.meta.spoiled, self.ext_clock(), self.presence_now());
                tracing::info!(book = ?B::BOOK, roots = shelf.roots().count(), later = shelf.later_before(u64::MAX).len(), "ext_store=opened");
                let open = Open { files: Some(files), ..Open::new(&rid, shelf) };
                B::runtime_mut(self).open = Some(Box::new(open));
            }
            Err(e) => {
                tracing::warn!(error = %e, "ext_store=unavailable");
                B::runtime_mut(self).retry_at = self.ext_clock().saturating_add(SWEEP_SECS);
            }
        }
    }

    /// The Consulate's beat.
    pub(crate) fn ext_tick(&mut self, now: u64) {
        #[cfg(test)]
        relay_tests::run_jobs(self);
        self.end_uploads();
        if !self.ext_beat::<Consulate>(now) {
            return;
        }
        self.note_held(Book::Consulate);
        let behind = self.chain_behind();
        let seen = self.with_ext::<Consulate, _>(|_, o| {
            // what closed a request may still come with the chain
            let news = if behind { BTreeSet::new() } else { std::mem::take(&mut o.news) };
            (news, std::mem::take(&mut o.gone))
        });
        let (news, gone) = seen.unwrap_or_default();
        if gone {
            // its thread leaves the views now and the disk on the next round
            self.compacted_at = 0;
            self.check.pruned = false;
        }
        let cards = self.settle_request_cards();
        if self.ext.open.as_mut().is_some_and(|o| std::mem::take(&mut o.changed)) || cards {
            self.emit_session(crate::SessionScope::Full);
        }
        if !news.is_empty() {
            self.external_news(&news);
        }
    }

    /// `false`: the republic does not have the book.
    pub(crate) fn ext_beat<B: Rules>(&mut self, now: u64) -> bool {
        self.ext.started.get_or_insert_with(Instant::now);
        if !B::enabled(self) {
            // a displaced enabling vote; the files stay for its return
            B::runtime_mut(self).open = None;
            return false;
        }
        self.ext_open_store::<B>();
        let clock = self.ext_clock();
        self.with_ext::<B, _>(|st, o| {
            o.frames.expire(clock);
            o.sync.prune();
            o.waiting.list.retain(|w| clock.saturating_sub(w.at) < WAITING_SECS);
            o.refused.retain(|_, until| clock < *until);
            o.full.retain(|_, until| clock < *until);
            // who was away asks what it missed; the running clock may have
            // stood still meanwhile
            let away = o.beat_at > 0 && now.saturating_sub(o.beat_at) > AWAY_SECS;
            if away || st.ext_cut_off(o, clock) {
                (o.summary_due, o.again) = (clock, AGAIN);
                o.heard.clear();
                o.looked.clear();
                (o.level, o.met) = (false, false);
            }
            o.beat_at = now;
            Self::ext_asked(o, clock);
            st.ext_files_carry(o, clock);
            st.ext_files_beat(o, clock);
            B::begins(st, o);
            let all = st.ext_sweep(o, now);
            B::swept(st, o, now, all);
            // what went took its files along
            st.ext_files_sync(o, clock);
            st.ext_settle(o, clock);
            st.ext_write_if_due(o, now);
            st.ext_plan_summary(o, clock);
        });
        true
    }

    /// Whether too few of the others were here for a while to have told this
    /// seat what it missed.
    fn ext_cut_off<B: Rules>(&self, o: &mut Open<B>, clock: u64) -> bool {
        let me = self.member();
        let now = self.presence_now();
        let here = self.roster().iter().filter(|m| **m != me && self.shows_head(m, now)).count();
        if o.beat_at == 0 || here >= self.ext_level_need() {
            o.met_at = clock;
        }
        let compared = o.level || !o.heard.is_empty();
        B::COMPARES_FIRST && compared && clock.saturating_sub(o.met_at) > AWAY_SECS
    }

    /// Hears what became of this seat's questions, of the disk first.
    fn ext_asked<B: Rules>(o: &mut Open<B>, clock: u64) {
        Self::ext_written(o, false);
        let Open { asked, sync, .. } = o;
        asked.retain_mut(|(question, taken)| {
            let took = match taken.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return true,
                done => done.is_ok(),
            };
            sync.asked(*question, took, clock);
            false
        });
    }

    /// The last write of the store failed: it takes nothing now.
    pub(crate) fn ext_write_failed<B: Rules>(&self) -> bool {
        B::runtime(self).open.as_ref().is_some_and(|o| o.write_failed)
    }

    /// Judges a new head before a client reads between two beats. `false`:
    /// the last write failed, and the beat tries again.
    pub(crate) fn ext_ready_for_client(&mut self, now: u64) -> bool {
        self.ext_ready::<Consulate>(now)
    }

    /// The same for either store.
    pub(crate) fn ext_ready<B: Rules>(&mut self, now: u64) -> bool {
        self.with_ext::<B, _>(|st, o| {
            Self::ext_written(o, false);
            if o.write_failed {
                return false;
            }
            if o.head.as_ref() != st.chain.head.as_ref().map(|h| &h.hash) {
                st.ext_sweep(o, now);
            }
            true
        })
        .unwrap_or(false)
    }

    /// Judges the touched requests, and all of them after a new head or a
    /// minute.
    /// `true`: all.
    pub(crate) fn ext_sweep<B: Rules>(&self, o: &mut Open<B>, now: u64) -> bool {
        let head = self.chain.head.as_ref().map(|h| h.hash.clone());
        let moved = o.head != head;
        if moved {
            o.head = head;
            for w in o.waiting.take(None) {
                self.ext_take(o, w, now, false);
            }
        }
        let clock = self.ext_clock();
        let all = moved || clock.saturating_sub(o.swept_at) >= SWEEP_SECS;
        let ids: Vec<Hash> = if all {
            o.swept_at = clock;
            o.shelf.expire_tombs(now);
            o.touched.clear();
            o.shelf.roots().map(|(id, _)| *id).collect()
        } else {
            std::mem::take(&mut o.touched).into_iter().collect()
        };
        if ids.is_empty() {
            return all;
        }
        let facts = B::facts(self, o, now);
        for id in &ids {
            B::judge(self, o, &facts, id);
        }
        all
    }

    /// Whether the store has caught up: what enough others listed is here.
    fn ext_settle<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        o.sync.catching_up = !o.shelf.meta.synced;
        let (shelf, refused, full) = (&o.shelf, &o.refused, &o.full);
        let met = o.sync.settle(clock, |id| mine::<B>(shelf, refused, id), |id, from| full.contains_key(&(*id, from.to_string())));
        let need = self.threshold().min(self.roster().len().saturating_sub(1));
        if o.shelf.meta.synced || met < need || self.chain_behind() {
            return;
        }
        o.shelf.meta.synced = true;
        o.sync.catching_up = false;
        o.shelf.meta.settle_above = self.chain.head.as_ref().map_or(0, |h| h.height);
        let me = self.member();
        o.shelf.meta.unheard = self.roster().into_iter().filter(|m| B::NOTES_MISSING && *m != me).collect();
        for from in self.roster() {
            Self::ext_give_up(o, &from);
        }
        o.shelf.touch();
        o.swept_at = 0;
        tracing::info!(peers = met, "ext_store=caught_up");
    }

    /// Notes what `from` listed and this seat lacks at the end of the
    /// catch-up, once per seat.
    fn ext_give_up<B: Rules>(o: &mut Open<B>, from: &str) {
        let Some(missing) = o.sync.missing(from) else { return };
        let meta = &mut o.shelf.meta;
        if !meta.unheard.remove(from) {
            return;
        }
        for id in missing {
            if meta.given_up.len() >= GIVEN_UP_MAX {
                meta.given_up_more = true;
                break;
            }
            meta.given_up.insert(hex::encode(id));
        }
        o.shelf.touch();
    }

    /// Notes what came of the step on its way. `wait`: only once it is known.
    fn ext_written<B: Rules>(o: &mut Open<B>, wait: bool) {
        let Some(rx) = o.writing.as_ref() else { return };
        let gone = || Err(StorageError::Corrupt("the writer is gone".to_string()));
        let done = if wait {
            rx.recv().unwrap_or_else(|_| gone())
        } else {
            match rx.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => gone(),
            }
        };
        o.writing = None;
        o.shelf.stepped(done.is_ok());
        let Err(e) = &done else {
            o.write_failed = false;
            return;
        };
        if !o.write_failed {
            tracing::error!(error = %e, "ext_store=not_written");
        }
        o.disk_failed();
    }

    /// Hands what changed to the writer. One step at a time.
    fn ext_write_start<B: Rules>(&self, o: &mut Open<B>, now: u64) {
        Self::ext_written(o, false);
        if o.writing.is_some() || !o.shelf.dirty() {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        o.written_at = now;
        match o.shelf.step() {
            Ok(step) => {
                o.writing = active.handle.apply_ext_later(B::BOOK, move || Ok(step.build()));
                if o.writing.is_none() {
                    o.shelf.stepped(false);
                    o.disk_failed();
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "ext_store=not_written");
                o.disk_failed();
            }
        }
    }

    /// Makes the disk match and waits for it: for what must not be lost once
    /// it is answered. `false`: it does not.
    pub(crate) fn ext_write<B: Rules>(&self, o: &mut Open<B>, now: u64) -> bool {
        Self::ext_written(o, true);
        if !o.shelf.dirty() {
            return true;
        }
        if self.active.is_none() {
            return false;
        }
        self.ext_write_start(o, now);
        Self::ext_written(o, true);
        !o.shelf.dirty()
    }

    /// The same without waiting, unless there is little to write.
    fn ext_write_soon<B: Rules>(&self, o: &mut Open<B>, now: u64) {
        self.ext_write_start(o, now);
        if o.shelf.total().index < o.wait_below {
            Self::ext_written(o, true);
        }
    }

    /// A large index is written less often: it is written whole.
    fn ext_write_if_due<B: Rules>(&self, o: &mut Open<B>, now: u64) {
        Self::ext_written(o, false);
        let every = 1 + o.shelf.total().index / (1024 * 1024);
        if now >= o.written_at.saturating_add(every) || o.shelf.owed() > OWED_MAX || o.written_at > now {
            self.ext_write_soon(o, now);
        }
    }

    /// Something waits for the others: they compare within a minute.
    pub(crate) fn ext_summary_soon<B: Rules>(o: &mut Open<B>) {
        o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS));
    }

    fn ext_plan_summary<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let me = self.member();
        let online: BTreeSet<String> = self.roster().into_iter().filter(|m| *m != me && self.member_online(m)).collect();
        if online.iter().any(|m| !o.online.contains(m)) {
            o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS).max(clock));
        }
        o.online = online;
        let need = self.threshold().min(self.roster().len().saturating_sub(1));
        // what this seat has no room for no list helps
        let level = || self.ext_compared_with(o, &BTreeMap::new(), self.ext_level_need()) != Some(false);
        let shut = B::COMPARES_FIRST && !o.level && !level();
        if !o.shelf.meta.synced || shut || (o.again > 0 && o.heard.len() < need) {
            Self::ext_summary_soon(o);
        }
    }

    fn ext_failed<B: Rules>(&self) -> u64 {
        #[cfg(test)]
        if B::runtime(self).sent.is_some() {
            return B::runtime(self).failed;
        }
        self.group_net.as_ref().map_or(0, |g| g.handle.controls_failed())
    }

    fn ext_congested(&self) -> bool {
        #[cfg(test)]
        if self.ext.sent.is_some() {
            return self.ext.congested;
        }
        self.group_net.as_ref().is_some_and(|g| g.handle.congested(Duration::from_secs(CONGESTED_SECS)))
    }

    /// Frames a book may send on this beat. A relay that limits its rate
    /// refuses what is over: the store backs off, the chain's frames share it.
    fn ext_pace<B: Rules>(&mut self) -> usize {
        let (failed, clock) = (self.ext_failed::<B>(), self.ext_clock());
        let Some(o) = B::runtime_mut(self).open.as_mut() else { return 0 };
        if failed != o.failed {
            // a new runtime counts from zero
            if failed > o.failed {
                (o.pace, o.paced_at) = (1, clock + PAUSE_SECS);
                // nobody else tells of what was lost
                o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS).max(clock));
            }
            o.failed = failed;
        }
        if clock < o.paced_at {
            return 0;
        }
        if o.pace < FRAMES_PER_BEAT && clock >= o.paced_at + FASTER_SECS {
            (o.pace, o.paced_at) = (o.pace + 1, clock);
        }
        o.pace
    }

    fn ext_room(&self) -> usize {
        #[cfg(test)]
        if self.ext.sent.is_some() || self.dip.ext.sent.is_some() || self.ext_bots.sent.is_some() {
            let sent = [&self.ext.sent, &self.dip.ext.sent, &self.ext_bots.sent].into_iter().flatten().map(Vec::len).sum();
            return (64 - QUEUE_RESERVE).saturating_sub(sent);
        }
        self.group_net.as_ref().map_or(0, |g| g.handle.control_room().saturating_sub(QUEUE_RESERVE).min(g.handle.bulk_room()))
    }

    /// `None`: not queued. Else who hears once a relay took it.
    fn ext_publish<B: Rules>(&mut self, frame: Vec<u8>) -> Option<oneshot::Receiver<()>> {
        #[cfg(test)]
        {
            let rt = B::runtime_mut(self);
            if let Some(sent) = rt.sent.as_mut() {
                let (taken, hears) = oneshot::channel();
                match rt.fate.map_or(Fate::Taken, |f| f(&frame)) {
                    Fate::Taken => {
                        sent.push(frame);
                        let _ = taken.send(());
                    }
                    Fate::Refused => rt.failed += 1,
                    Fate::Dropped => {}
                    Fate::Later => {
                        sent.push(frame);
                        rt.later.push(taken);
                    }
                    Fate::Busy => return None,
                }
                return Some(hears);
            }
        }
        self.group_net.as_ref()?.handle.publish_bulk(frame)
    }

    /// Sends the beat's frames. The books share one budget and take turns
    /// frame by frame, over the beats too: a busy one leaves the others theirs.
    pub(crate) fn ext_send(&mut self, now: u64) {
        let mut left = [self.ext_pace::<Consulate>(), self.ext_pace::<Diplomacy>(), self.ext_pace::<Bots>()];
        let mut all = left.into_iter().max().unwrap_or_default();
        let clock = self.ext_clock();
        if self.ext_congested() {
            // the chain fills a slow relay by itself: never nothing, or it starves the store
            let sent = [
                self.ext.open.as_ref().map(|o| o.sent_at),
                self.dip.ext.open.as_ref().map(|o| o.sent_at),
                self.ext_bots.open.as_ref().map(|o| o.sent_at),
            ];
            all = all.min(usize::from(sent.into_iter().flatten().all(|at| clock.abs_diff(at) >= YIELD_SECS)));
        }
        while all > 0 {
            let Some(book) = (0..left.len()).map(|n| (self.ext_turn + n) % left.len()).find(|b| left[*b] > 0) else { return };
            let sent = match book {
                0 => self.ext_send_one::<Consulate>(now),
                1 => self.ext_send_one::<Diplomacy>(now),
                _ => self.ext_send_one::<Bots>(now),
            };
            if sent {
                left[book] -= 1;
                all -= 1;
                self.ext_turn = (book + 1) % left.len();
            } else {
                left[book] = 0;
            }
        }
    }

    /// Sends a book's next frame, one item after the other: marks, own
    /// records, a want, the summary, then what others lack.
    fn ext_send_one<B: Rules>(&mut self, now: u64) -> bool {
        let clock = self.ext_clock();
        self.with_ext::<B, _>(|st, o| {
            if o.question.is_some() {
                Self::ext_written(o, false);
            }
            if st.ext_room() == 0 || (o.tx.is_empty() && !st.ext_next(o, now)) {
                return false;
            }
            let Some(frame) = o.tx.front().cloned() else { return false };
            let Some(hears) = st.ext_publish::<B>(frame) else { return false };
            o.tx.pop_front();
            o.sent_at = clock;
            if let Some(question) = o.question.take() {
                o.asked.push((question, hears));
            }
            true
        })
        .unwrap_or(false)
    }

    /// Fills the send queue with the next item. `false`: nothing to say.
    fn ext_next<B: Rules>(&self, o: &mut Open<B>, now: u64) -> bool {
        while let Some(hash) = o.next_own() {
            if self.ext_record_frames(o, &hash) {
                return true;
            }
        }
        self.ext_next_want(o) || self.ext_next_summary(o, now) || self.ext_next_serve(o)
    }

    pub(crate) fn ext_bytes<B: Rules>(&self, o: &Open<B>, hash: &Hash) -> Option<Vec<u8>> {
        if let Ok(bytes) = o.shelf.bytes(hash)? {
            return Some(bytes);
        }
        let name = hex::encode(hash);
        match self.active.as_ref()?.handle.load_ext_record_blocking(B::BOOK, &name) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(record = %name, error = %e, "ext_record=unreadable");
                None
            }
        }
    }

    fn ext_record_frames<B: Rules>(&self, o: &mut Open<B>, hash: &Hash) -> bool {
        let frames = self.ext_bytes(o, hash).and_then(|b| record_frames(B::BOOK, *hash, &b).ok());
        o.tx.extend(frames.into_iter().flatten());
        !o.tx.is_empty()
    }

    fn ext_next_want<B: Rules>(&self, o: &mut Open<B>) -> bool {
        // keys and epochs come with the chain, and no answer could be kept
        if B::chain_waits(self, o) || o.write_failed {
            return false;
        }
        let (shelf, clock) = (&o.shelf, self.ext_clock());
        let records = |id: &Hash| shelf.root(id).map_or(0, |e| e.records().count());
        let full = &o.full;
        let next = o.sync.next_want(clock, WANT_IDS_MAX, records, WANT_HELD_MAX, |id, from| full.contains_key(&(*id, from.to_string())));
        let Some((question, ids)) = next else { return false };
        let held: BTreeSet<Hash> = ids.iter().flat_map(|id| o.held_of(id)).take(WANT_HELD_MAX).collect();
        let Ok(frame) = want_frame(B::BOOK, &ids, &held) else {
            o.sync.asked(question, false, clock);
            return false;
        };
        o.tx.push_back(frame);
        o.question = Some(question);
        true
    }

    fn ext_next_summary<B: Rules>(&self, o: &mut Open<B>, now: u64) -> bool {
        if let Some(step) = o.summary_step {
            self.ext_write_soon(o, now);
            return self.ext_say_summary(o, step);
        }
        let clock = self.ext_clock();
        if clock < o.summary_due {
            return false;
        }
        (o.summary_due, o.summary_sent) = (clock.saturating_add(SUMMARY_SECS), clock);
        o.again = o.again.saturating_sub(1);
        // peers ignore a number that does not grow, also after a restart
        let gen = now.max(o.shelf.meta.gen.saturating_add(1));
        let asking = !o.shelf.meta.synced || (B::COMPARES_FIRST && !o.level);
        o.shelf.meta.gen = if asks(gen) == asking { gen } else { gen.saturating_add(1) };
        o.shelf.touch();
        let step = o.shelf.stamp();
        self.ext_write_soon(o, now);
        self.ext_say_summary(o, step)
    }

    /// The summary, once its number is durable by `step`.
    fn ext_say_summary<B: Rules>(&self, o: &mut Open<B>, step: u64) -> bool {
        if !o.shelf.is_durable(step) {
            o.summary_step = Some(step).filter(|_| !o.write_failed);
            return false;
        }
        o.summary_step = None;
        let clock = self.ext_clock();
        let mut rows = o.shelf.rows();
        if o.list_all || o.listed_all.map_or(true, |at| clock.saturating_sub(at) >= LATER_SECS) {
            (o.list_all, o.listed_all) = (false, Some(clock));
        } else {
            let left = self.ext_left_out(o);
            rows.retain(|id, _| !left.contains(id));
        }
        if rows.len() > SUMMARY_ROWS_MAX {
            tracing::error!(rows = rows.len(), "ext_summary=truncated");
            rows = rows.into_iter().take(SUMMARY_ROWS_MAX).collect();
        }
        o.tx.extend(summary_frames(B::BOOK, o.shelf.meta.gen, &rows).into_iter().flatten());
        !o.tx.is_empty()
    }

    /// Whether `seat` said that it reads the records v0.2.1 cannot.
    fn ext_reads_later(&self, seat: &str) -> bool {
        self.seat_announced(seat, EXT_FILES_CAP) == Some(true)
    }

    /// The roots summaries leave out while a seat cannot read them, or it asks
    /// for them for ever: those the others had a day to hear of.
    fn ext_left_out<B: Rules>(&self, o: &Open<B>) -> BTreeSet<Hash> {
        let mut old = o.shelf.later_before(self.presence_now().saturating_sub(LATER_SECS));
        if old.is_empty() || self.ext_files_unready().is_none() {
            return BTreeSet::new();
        }
        old.extend(B::dropped_without(self, o, &old));
        old
    }

    fn ext_next_serve<B: Rules>(&self, o: &mut Open<B>) -> bool {
        let clock = self.ext_clock();
        // what others hear of must survive a crash here
        while let Some(hash) = o.sync.next_serve(clock, |h| o.shelf.is_fresh(h)) {
            let Some(bytes) = self.ext_bytes(o, &hash) else {
                o.sync.forget(&hash);
                continue;
            };
            let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if o.sync.served(&hash, None, (len, o.shelf.total().disk), clock) {
                o.tx.extend(record_frames(B::BOOK, hash, &bytes).into_iter().flatten());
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
        match ExtFrame::book_of(body) {
            Some(Book::Consulate) => self.ext_landed::<Consulate>(from, body, now),
            Some(Book::Diplomacy) => self.ext_landed::<Diplomacy>(from, body, now),
            Some(Book::Bots) => self.ext_landed::<Bots>(from, body, now),
            None => tracing::debug!(%from, "ext_frame=dropped"),
        }
        Ok(Reply::Ack)
    }

    fn ext_landed<B: Rules>(&mut self, from: &str, body: &[u8], now: u64) {
        let clock = self.ext_clock();
        self.with_ext::<B, _>(|st, o| {
            if !o.sync.admits(from, clock) {
                return o.note(now, from, "too many frames");
            }
            match ExtFrame::from_frame(body) {
                Ok(frame) => st.ext_frame(o, from, frame, now),
                Err(e) => tracing::debug!(%from, error = %e, "ext_frame=dropped"),
            }
        });
    }

    fn ext_frame<B: Rules>(&self, o: &mut Open<B>, from: &str, frame: ExtFrame, now: u64) {
        let clock = self.ext_clock();
        if let ExtFrame::Part(p) = &frame {
            if o.sync.queued(&p.hash) {
                let mut sync = std::mem::take(&mut o.sync);
                let len = sync.part_by_other(&p.hash, (usize::from(p.index), &p.bytes), || self.ext_bytes(o, &p.hash));
                o.sync = sync;
                if let Some(len) = len {
                    o.sync.served(&p.hash, Some(from), (len, o.shelf.total().disk), clock);
                }
            }
        }
        let shelf = &o.shelf;
        match o.frames.accept(clock, from, frame, |h| shelf.holds(h)) {
            Accepted::Nothing => {}
            Accepted::Bad(why) => o.note(now, from, why),
            Accepted::Record { bytes, .. } => match B::Rec::read(&bytes) {
                Ok(rec) => {
                    let waits = Waits { from: from.to_string(), at: clock, root: rec.root(), len: bytes.len(), rec };
                    self.ext_take(o, waits, now, false);
                }
                Err(_) => o.note(now, from, "form"),
            },
            Accepted::Summary { gen, rows, .. } => {
                let news = o.sync.is_news(from, gen);
                let (shelf, refused) = (&o.shelf, &o.refused);
                let left = self.ext_left_out(o);
                let held: BTreeSet<Hash> = shelf.rows().into_keys().filter(|id| !left.contains(id)).collect();
                // one that catches up hears of all it can read
                o.list_all |= asks(gen) && !left.is_empty() && self.ext_reads_later(from);
                let differs = o.sync.listing(from, (gen, rows), clock, &held, |id| mine::<B>(shelf, refused, id));
                // an older one took the place of the one compared
                match differs {
                    Some(_) if news => drop(o.heard.insert(from.to_string())),
                    Some(_) => drop(o.heard.remove(from)),
                    None => {}
                }
                if shelf.meta.synced && shelf.meta.unheard.contains(from) {
                    Self::ext_give_up(o, from);
                }
                match differs {
                    Some(true) => {
                        o.summary_due = o.summary_due.min(o.summary_sent.saturating_add(SUMMARY_MIN_SECS).max(clock + 1));
                    }
                    // equal, and the peer waits to hear so
                    Some(false) if asks(gen) && clock.saturating_sub(o.summary_sent) >= SUMMARY_MIN_SECS => o.summary_due = clock + 1,
                    _ => {}
                }
            }
            Accepted::Want(w) => {
                let mut online: Vec<String> = self.roster().into_iter().filter(|m| self.member_online(m)).collect();
                online.sort();
                let reads = self.ext_reads_later(from);
                for id in &w.ids {
                    if !o.shelf.root(id).is_some_and(|e| reads || !e.is_later()) {
                        tracing::debug!(%from, "ext_want=not_served");
                        continue;
                    }
                    let lacks: Vec<Hash> = o.shelf.root(id).into_iter().flat_map(|e| e.listed()).map(|h| h.hash).filter(|h| !w.held.contains(h)).collect();
                    o.sync.queue(from, *id, lacks, clock, &self.member(), &online);
                }
            }
        }
    }

    /// Judges one record from a peer; one that opened a request lets in what
    /// waited for it.
    fn ext_take<B: Rules>(&self, o: &mut Open<B>, w: Waits<B::Rec>, now: u64, local: bool) -> Verdict {
        if o.write_failed && !local {
            o.sync.turned_away(&w.root);
            return Verdict::No("disk");
        }
        let opens = o.shelf.root(&w.root).is_none();
        let news = B::is_news(o, &w.rec);
        let verdict = B::place(self, o, &w.rec, now, local);
        match verdict {
            Verdict::Took => {
                o.sync.took(self.ext_clock());
                o.changed = true;
                if news && o.is_current() {
                    o.news.insert(w.root);
                }
                if opens {
                    let root = if B::OPENS_OTHERS { None } else { Some(&w.root) };
                    for next in o.waiting.take(root) {
                        self.ext_take(o, next, now, local);
                    }
                }
            }
            Verdict::Known => {}
            Verdict::Wait => o.waiting.add(w),
            Verdict::No(why) => o.note(now, &w.from, why),
            Verdict::Full(why) => {
                o.note(now, &w.from, why);
                o.sync.turned_away(&w.root);
                if opens {
                    // its other half need not wait
                    o.waiting.list.retain(|x| x.root != w.root || x.from != w.from);
                    o.no_room(w.root, &w.from, self.ext_clock());
                }
            }
            Verdict::Never(why) => {
                o.note(now, &w.from, why);
                o.refuse(w.root, self.ext_clock().saturating_add(REFUSED_SECS));
            }
        }
        verdict
    }

    /// Stores records this seat made or took from a client, durably, and
    /// owes them to the peers. A request comes with its intake.
    ///
    /// # Errors
    /// Why one of them may not stay, or the disk did not take it.
    pub(crate) fn ext_put<B: Rules>(&mut self, records: Vec<B::Rec>) -> Result<(), NotPut> {
        let names = self.ext_take_own::<B>(records)?;
        self.ext_keep_own::<B>(names)
    }

    /// The first half of [`Self::ext_put`]: in the store, not yet durable.
    /// Returns what the second half owes the peers.
    pub(crate) fn ext_take_own<B: Rules>(&mut self, records: Vec<B::Rec>) -> Result<Vec<Hash>, NotPut> {
        let now = self.presence_now();
        let from = self.member();
        self.with_ext::<B, _>(|st, o| {
            st.ext_files_came(o, &records)?;
            let names: Vec<Hash> = records.iter().map(|r| o.shelf.name(r)).collect();
            for rec in records {
                let w = Waits { from: from.clone(), at: now, root: rec.root(), len: rec.write().len(), rec };
                let root = w.root;
                let why = match st.ext_take(o, w, now, true) {
                    Verdict::Took | Verdict::Known | Verdict::Wait => continue,
                    Verdict::No(why) | Verdict::Never(why) => NotPut::Refused(why),
                    Verdict::Full(why) => NotPut::Full(why),
                };
                o.waiting.take(Some(&root));
                return Err(why);
            }
            if names.iter().any(|h| !o.shelf.holds(h)) {
                return Err(NotPut::Incomplete);
            }
            Ok(names)
        })
        .unwrap_or(Err(NotPut::NotOpen))
    }

    /// The second half: durable, then on its way to the peers.
    pub(crate) fn ext_keep_own<B: Rules>(&mut self, names: Vec<Hash>) -> Result<(), NotPut> {
        let now = self.presence_now();
        let clock = self.ext_clock();
        self.with_ext::<B, _>(|st, o| {
            st.ext_files_sync(o, clock);
            if !st.ext_write(o, now) {
                return Err(NotPut::Disk);
            }
            for hash in names {
                st.ext_files_publish(o, &hash);
                o.broadcast(hash);
            }
            Ok(())
        })
        .unwrap_or(Err(NotPut::NotOpen))
    }

    /// [`Self::ext_put`] for the Consulate.
    pub(crate) fn ext_put_local(&mut self, records: Vec<ExtRecord>) -> Result<(), ConsulateRefusal> {
        self.ext_put::<Consulate>(records).map_err(|e| self.consulate_not_put(e))
    }

    /// The Consulate's word for it.
    pub(crate) fn consulate_not_put(&self, why: NotPut) -> ConsulateRefusal {
        match why {
            NotPut::Refused(why) => refusal(why, false),
            NotPut::Full(why) => refusal(why, true),
            NotPut::Incomplete => ConsulateRefusal::Malformed("incomplete".to_string()),
            NotPut::Disk => ConsulateRefusal::NotWritten,
            NotPut::NotOpen => ConsulateRefusal::StoreBehind,
            NotPut::FilesUnready => ConsulateRefusal::FilesUnready(self.ext_files_unready().unwrap_or_default()),
            NotPut::FileMissing => ConsulateRefusal::FileMissing,
        }
    }
}

#[cfg(test)]
pub(crate) mod relay_tests;
#[cfg(test)]
const BOOK: Book = Book::Consulate;
#[cfg(test)]
impl Waiting {
    const ALL: usize = WAITING_MAX;
    const SECS: u64 = WAITING_SECS;
}
#[cfg(test)]
mod tests;
