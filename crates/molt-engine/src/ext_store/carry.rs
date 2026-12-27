// SPDX-License-Identifier: GPL-3.0-or-later

//! How the files of a store's records reach the other seats
//! (`docs_archive/consulate/external_files.md`, "Between the seats"): the seat that took one
//! in publishes it, the others fetch it into its place on their disk, and who
//! misses a piece asks. Nothing here holds more than a piece in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use molt_core::ext_store::{Book, EXT_FILES_CAP};
use molt_core::{Command, ExtSource, MessageId, PublishJob};
use molt_net::ext_frames::Hash;
use molt_net::file_plane::{ext_file_key, fetch_series_v2_with, FetchOpts, Manifest, PieceSink, SeriesExpect, TopTurns, FETCH_QUIET};
use molt_net::ritual_net::GroupChannel;
use molt_storage::ext_blobs::{BlobPart, ExtBlobs};
use molt_daokey::seal::MAX_RANGES;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::files::{FileId, Wanted};
use super::landing::QUIET_SECS;
use super::shelf::hash_of;
use super::{Open, Rules};
use crate::diplomacy::Diplomacy;
use crate::{Envelope, State};

/// Files of one store fetched at once.
const FETCHES: usize = 2;
/// A fetch without a new piece for so long makes way for another file.
pub(super) const STALL_SECS: u64 = 600;
/// After a failed fetch.
const RETRY_SECS: u64 = 60;
/// The relays are read from the time the record was taken in, but for what
/// two clocks may differ.
const SLACK_SECS: u64 = 60 * 60;
/// Bytes of pieces held in memory that contradict one on the disk.
const SIDE_MAX: usize = 2 << 20;
/// A fetch taken off lets go of its file a moment later.
const RESUMES: u32 = 10;
/// Without a new piece for so long a fetch asks, and again as often: the
/// publisher sends one every 15 s or so.
const ASK_EVERY: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 90 });
/// With every piece here and a manifest that disowns some a fetch asks so often.
const ASKS_MAX: u32 = 4;
/// A seat answers for the same file at most so often.
const ANSWER_SECS: u64 = if cfg!(test) { 2 } else { 60 };
/// After this without a want its count starts anew.
const WANT_EPISODE_SECS: u64 = 600;

/// How a fetch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    /// Whole on the disk, and its hash is right.
    Whole,
    Failed,
}

/// What the task and the beat both see.
#[derive(Debug, Default)]
struct Seen {
    /// The pieces that are on the disk.
    here: BTreeSet<u32>,
    /// The disk was read: `here` is all there is.
    looked: bool,
    end: Option<End>,
}

type Shared = Arc<Mutex<Seen>>;

fn look<T>(s: &Shared, f: impl FnOnce(&mut Seen) -> T) -> T {
    f(&mut s.lock().unwrap_or_else(PoisonError::into_inner))
}

/// What a fetch reads from; it holds on to what it began with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Way {
    relays: Vec<String>,
    seed: [u8; 32],
    scope: u64,
}

/// A running fetch; it ends when this is dropped.
struct Fetch {
    series: MessageId,
    way: Way,
    task: Option<tokio::task::AbortHandle>,
    seen: Shared,
    held: u32,
    moved_at: u64,
}

impl Drop for Fetch {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// The wants of one seat for one file.
struct Asked {
    at: u64,
    times: usize,
}

/// The files of one store on their way.
#[derive(Default)]
pub(super) struct Carry {
    running: BTreeMap<FileId, Fetch>,
    /// When a file may be tried, and its place in the line: the turn it was
    /// first asked for in, then the one it had last.
    tried: BTreeMap<FileId, (u64, u64)>,
    /// The pieces of files that no fetch reads now, as the last one left them.
    known: BTreeMap<FileId, BTreeSet<u32>>,
    /// The top records the fetches of a file saw: the next one goes on from them.
    tops: BTreeMap<FileId, TopTurns>,
    /// The turn each key or partner had last.
    served: BTreeMap<String, u64>,
    turns: u64,
    wants: BTreeMap<(MessageId, String), Asked>,
    answered: BTreeMap<MessageId, u64>,
    /// Records whose files came by the mailbox and may have to go out from here,
    /// since when.
    owed: BTreeMap<Hash, u64>,
    /// The sizes of the files that went out unasked.
    #[cfg(test)]
    pub(super) went: Vec<u64>,
}

impl Carry {
    /// What the running fetches brought since the last beat.
    fn news(&mut self, clock: u64) -> Vec<(FileId, u32, Option<End>)> {
        let mut out = Vec::new();
        for (id, f) in &mut self.running {
            let (held, end) = look(&f.seen, |s| (u32::try_from(s.here.len()).unwrap_or(u32::MAX), s.end));
            if held != f.held {
                (f.held, f.moved_at) = (held, clock);
            } else if end.is_none() {
                continue;
            }
            out.push((id.clone(), held, end));
        }
        for (id, _, _) in out.iter().filter(|(_, _, end)| end.is_some()) {
            self.leave(id);
        }
        out
    }

    /// The pieces of `id` on the disk, as far as a fetch found out.
    pub(super) fn here(&self, id: &FileId) -> Option<BTreeSet<u32>> {
        // one that just began has not looked yet
        let runs = self.running.get(id).and_then(|f| look(&f.seen, |s| s.looked.then(|| s.here.clone())));
        runs.or_else(|| self.known.get(id).cloned())
    }

    /// The disk holds these pieces of `id`, as another reader left it.
    pub(super) fn knows(&mut self, id: &FileId, here: BTreeSet<u32>) {
        self.known.insert(id.clone(), here);
    }

    /// Ends the fetch of `id`: it comes another way.
    pub(super) fn leave(&mut self, id: &FileId) {
        let Some(f) = self.running.remove(id) else { return };
        match look(&f.seen, |s| (s.looked.then(|| std::mem::take(&mut s.here)), s.end)) {
            (Some(here), _) => drop(self.known.insert(id.clone(), here)),
            (None, Some(End::Failed)) => self.unknown(id),
            _ => {}
        }
    }

    /// What was known of the pieces of `id` holds no more.
    pub(super) fn unknown(&mut self, id: &FileId) {
        self.known.remove(id);
    }

    /// Forgets what it knows of files that are not `missing`.
    pub(super) fn forget(&mut self, missing: impl Fn(&FileId) -> bool) {
        self.known.retain(|id, _| missing(id));
        self.tops.retain(|id, _| missing(id));
    }

    /// The fetches to start now, in turn by whose they are; of one key the file
    /// whose turn, or whose coming, is longest ago, else in the order given. One
    /// that stands still, or reads what nobody sends any more, ends.
    fn turn(&mut self, wanted: &[Wanted], way: &Way, clock: u64) -> Vec<Wanted> {
        let ids: BTreeMap<&FileId, &Wanted> = wanted.iter().map(|w| (&w.id, w)).collect();
        self.tried.retain(|id, _| ids.contains_key(id));
        let mut over = Vec::new();
        for (id, f) in &self.running {
            let changed = ids.get(id).is_some_and(|w| f.series != w.series() || f.way != *way);
            if changed {
                self.tried.remove(id);
            }
            if changed || !ids.contains_key(id) || clock.saturating_sub(f.moved_at) >= STALL_SECS {
                over.push(id.clone());
            }
        }
        over.iter().for_each(|id| self.leave(id));
        for w in wanted {
            self.tried.entry(w.id.clone()).or_insert((0, self.turns));
        }
        let mut next: Vec<&Wanted> = wanted
            .iter()
            .filter(|w| !self.running.contains_key(&w.id) && self.tried.get(&w.id).map_or(true, |(at, _)| clock >= *at))
            .collect();
        next.sort_by_key(|w| self.tried.get(&w.id).map_or(0, |(_, turn)| *turn));
        let mut at_once: BTreeMap<&str, usize> = BTreeMap::new();
        for id in self.running.keys() {
            *at_once.entry(&id.group).or_default() += 1;
        }
        let mut out = Vec::new();
        for _ in self.running.len()..FETCHES {
            let whose = |w: &&Wanted| (at_once.get(&*w.id.group).copied(), self.served.get(&w.id.group).copied());
            let Some(i) = (0..next.len()).min_by_key(|i| next.get(*i).map(whose)) else { break };
            let w = next.remove(i);
            *at_once.entry(&w.id.group).or_default() += 1;
            out.push(w.clone());
        }
        out
    }

    fn started(&mut self, w: &Wanted, way: Way, task: Option<tokio::task::AbortHandle>, seen: Shared, clock: u64) {
        self.turns += 1;
        self.served.insert(w.id.group.clone(), self.turns);
        self.tried.insert(w.id.clone(), (clock.saturating_add(RETRY_SECS), self.turns));
        self.running.insert(w.id.clone(), Fetch { series: w.series(), way, task, seen, held: 0, moved_at: clock });
    }

    /// The files `asker` asked for lately.
    #[cfg(test)]
    pub(super) fn asked_by(&self, asker: &str) -> usize {
        self.wants.keys().filter(|(_, a)| a == asker).count()
    }

    /// Whether this seat answers `asker` now: the first in `line` at its first
    /// want, the next one at the second as well, and so on, for a seat may miss
    /// the file itself.
    fn answers(&mut self, me: &str, asker: &str, line: &[String], id: MessageId, clock: u64) -> bool {
        self.wants.retain(|_, w| clock.saturating_sub(w.at) < WANT_EPISODE_SECS);
        self.answered.retain(|_, at| clock.saturating_sub(*at) < ANSWER_SECS);
        let w = self.wants.entry((id, asker.to_string())).or_insert(Asked { at: clock, times: 0 });
        (w.at, w.times) = (clock, w.times.saturating_add(1));
        let place = line.iter().filter(|n| *n != asker).position(|n| n == me);
        let turn = place.is_some_and(|p| p < w.times);
        turn && self.answered.insert(id, clock).is_none()
    }
}

/// A file as it lands piece by piece.
struct Sink {
    part: Mutex<BlobPart>,
    held: Vec<u32>,
    seen: Shared,
    /// Pieces of an earlier run do not make up the file.
    stale: Arc<AtomicBool>,
}

impl PieceSink for Sink {
    fn put(&mut self, index: u32, payload: &[u8]) -> std::io::Result<()> {
        self.part.get_mut().unwrap_or_else(PoisonError::into_inner).put(index, payload)?;
        look(&self.seen, |s| s.here.insert(index));
        Ok(())
    }

    fn held(&self) -> Vec<u32> {
        self.held.clone()
    }

    fn digest(&self, _size: u64) -> Option<[u8; 32]> {
        let sum = || self.part.lock().unwrap_or_else(PoisonError::into_inner).digest().ok();
        // 50 MB from the disk
        let threads = tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor());
        let sum = match threads {
            Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(sum),
            _ => sum(),
        };
        // the caller only asks when all pieces are here; a fault of the disk
        // tells nothing of the series, and the last step meets it again
        self.stale.store(sum.is_some() && !self.held.is_empty(), Ordering::SeqCst);
        sum
    }
}

/// Whether a part of the manifest below its top record is `missing`.
fn lacks_manifest(missing: &[(u32, u32)], count: u32) -> bool {
    let top = Manifest::layout_for(count).map_or(count, |l| l.top);
    missing.iter().any(|(first, last)| *last >= count && *first < top)
}

/// The ranges to ask for. Until the manifest is here every piece counts as
/// missing; those on the disk are only asked for again once it disowns them.
fn to_ask(missing: Vec<(u32, u32)>, here: &BTreeSet<u32>, count: u32) -> Vec<(u32, u32)> {
    if !lacks_manifest(&missing, count) {
        return missing;
    }
    let mut out: Vec<(u32, u32)> = Vec::new();
    for i in missing.into_iter().flat_map(|(a, b)| a..=b).filter(|i| !here.contains(i)) {
        match out.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(i) => *last = i,
            _ => out.push((i, i)),
        }
    }
    out
}

/// What of `ranges` is `here`.
fn held_of(ranges: &[(u32, u32)], here: &BTreeSet<u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for i in here.iter().filter(|i| ranges.iter().any(|(a, b)| (a..=b).contains(i))) {
        let full = out.len() >= MAX_RANGES;
        match out.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(*i) => *last = *i,
            _ if full => break,
            _ => out.push((*i, *i)),
        }
    }
    out
}

/// One file to fetch, with all a task needs.
struct Job {
    channel: GroupChannel,
    blobs: ExtBlobs,
    want: Wanted,
    from: u64,
    scope: u64,
    ask: mpsc::Sender<Envelope>,
    tops: TopTurns,
}

/// How long a seat takes over each piece it hands on.
pub(super) const PIECE_SECS: u64 = 15;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> std::io::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(std::io::Error::other)?
}

/// One of another content is gone from the disk; after any other fault the next
/// look tells what is there.
async fn finish(part: BlobPart, seen: &Shared) -> Result<(), String> {
    let done = blocking(move || part.finish()).await;
    match &done {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => look(seen, |s| s.here.clear()),
        Err(_) => look(seen, |s| s.looked = false),
        Ok(()) => {}
    }
    done.map_err(|e| e.to_string())
}

async fn fetch(job: Job, seen: Shared) -> Result<(), String> {
    let Job { channel, blobs, want, from, scope, ask, tops } = job;
    let (id, series) = (want.id.clone(), want.series());
    let name = want.name.clone();
    let (sha256, size) = (id.sha256.clone(), id.size);
    let opened = blocking(move || {
        let mut tries = 1;
        let mut part = loop {
            match blobs.resume(&name, &sha256, size) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && tries < RESUMES => tries += 1,
                done => break done?,
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let held = part.held()?;
        Ok((part, held))
    });
    let (part, held) = opened.await.map_err(|e| e.to_string())?;
    let count = Manifest::piece_count_for(id.size);
    look(&seen, |s| (s.here, s.looked) = (held.iter().copied().collect(), true));
    if held.len() == usize::try_from(count).unwrap_or(usize::MAX) {
        return finish(part, &seen).await;
    }
    let stale = Arc::new(AtomicBool::new(false));
    let over = seen.clone();
    let mut sink = Sink { part: Mutex::new(part), held, seen: seen.clone(), stale: stale.clone() };
    let (mut quiet_since, mut had) = (Instant::now(), 0usize);
    let (gone, all) = (stale.clone(), usize::try_from(count).unwrap_or(usize::MAX));
    let (enough, mut asked) = (Arc::new(AtomicBool::new(false)), 0u32);
    let ends = enough.clone();
    let mut on_quiet = move |missing: Vec<(u32, u32)>| {
        // a manifest may still disown a piece, and the right one be on its way
        let asks = if lacks_manifest(&missing, count) { 1 } else { ASKS_MAX };
        let (have, ranges) = look(&seen, |s| (s.here.len(), to_ask(missing, &s.here, count)));
        if gone.load(Ordering::SeqCst) {
            return false;
        }
        if have != had {
            (had, quiet_since) = (have, Instant::now());
        } else if quiet_since.elapsed() >= ASK_EVERY && !ranges.is_empty() {
            // nobody who has a file whole sends its manifest: its hash decides
            if have == all && asked >= asks {
                ends.store(true, Ordering::SeqCst);
                return false;
            }
            asked += u32::from(have == all);
            quiet_since = Instant::now();
            crate::try_send_internal(&ask, Command::NetPieceWantSend { id: series, ranges, generation: Some(scope) });
        }
        true
    };
    let expect = SeriesExpect { count, size: id.size, root: None, content: Some(id.sha256.clone()) };
    let opts = FetchOpts { quiet: FETCH_QUIET.min(ASK_EVERY), ceiling: None, on_quiet: Some(&mut on_quiet), side_max: SIDE_MAX, tops };
    let key = ext_file_key(&want.key, &hash_of(&id.sha256));
    let done = fetch_series_v2_with(&channel, &key, from, &expect, &mut sink, opts).await;
    let part = sink.part.into_inner().unwrap_or_else(PoisonError::into_inner);
    match done {
        Ok(_) => finish(part, &over).await,
        Err(_) if enough.load(Ordering::SeqCst) => finish(part, &over).await,
        Err(e) => {
            if stale.load(Ordering::SeqCst) {
                look(&over, |s| s.here.clear());
                blocking(move || part.discard()).await.map_err(|e| e.to_string())?;
            }
            Err(e.to_string())
        }
    }
}

impl Wanted {
    /// The series it travels as.
    pub(super) fn series(&self) -> MessageId {
        MessageId(molt_net::file_plane::ext_file_series(&self.key, &hash_of(&self.id.sha256), self.id.size))
    }

    fn job(&self, book: Book, ranges: Vec<(u32, u32)>) -> PublishJob {
        PublishJob {
            series: self.series().to_string(),
            key: ext_file_key(&self.key, &hash_of(&self.id.sha256)).to_vec(),
            path: String::new(),
            count: Manifest::piece_count_for(self.id.size),
            size: self.id.size,
            root: String::new(),
            ranges,
            next: 0,
            started_at: crate::now_secs(),
            stored: false,
            wiki_base: false,
            vault: None,
            ext: Some(ExtSource { book, file: self.name.clone(), sha256: self.id.sha256.clone(), owner: self.id.group.clone(), part: false }),
            expires_at: None,
        }
    }
}

impl State {
    /// Takes over what came in and starts what is still to fetch.
    pub(super) fn ext_files_carry<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let Some(book) = o.files.as_mut() else { return };
        for (id, held, end) in book.carry.news(clock) {
            o.changed = true;
            let whole = end == Some(End::Whole);
            o.touched.extend(book.landed(&id, held, whole, clock));
            if whole {
                book.is_theirs(&id);
            }
        }
        let (moved, done, new) = book.mail_news(clock);
        if let Some(spoiled) = book.mail.spoiled_news(clock, self.presence_now()) {
            o.shelf.meta.spoiled = spoiled;
            o.shelf.touch();
        }
        o.changed |= moved;
        o.touched.extend(done);
        self.ext_files_hand_on(o, new, clock);
        let Some(book) = o.files.as_mut() else { return };
        let mut wanted = book.wanted();
        wanted.retain(|w| !book.mail.has(&w.id));
        if wanted.is_empty() && book.carry.running.is_empty() {
            return;
        }
        let relays = self.dialable_group_relays();
        let seed = self.nostr.as_ref().map(|n| n.rotation_seed).unwrap_or_default();
        let way = Way { relays, seed, scope: self.net_scope };
        for want in book.carry.turn(&wanted, &way, clock) {
            let (Some(ask), Some(channel)) = (self.cmd_tx.upgrade(), self.nostr_file_channel()) else { return };
            let seen = Shared::default();
            let w = want.clone();
            tracing::info!(size = want.id.size, "store_file=fetching");
            let from = want.from.saturating_sub(SLACK_SECS);
            let tops = book.carry.tops.entry(w.id.clone()).or_default().clone();
            let job = Job { channel, blobs: book.blobs.clone(), want, from, scope: self.net_scope, ask, tops };
            let theirs = seen.clone();
            let task = tokio::spawn(async move {
                let done = fetch(job, theirs.clone()).await;
                let end = match done {
                    Ok(()) => End::Whole,
                    Err(e) => {
                        tracing::warn!(error = %e, "store_file=not_fetched");
                        End::Failed
                    }
                };
                look(&theirs, |s| s.end = Some(end));
            });
            book.carry.started(&w, way.clone(), Some(task.abort_handle()), seen, clock);
        }
    }

    /// Publishes the files of the record `rec`, whole here, to the other seats:
    /// once, by the seat that took them in, and no longer than the record is
    /// here. The job outlives a restart.
    pub(crate) fn ext_files_publish<B: Rules>(&self, o: &mut Open<B>, rec: &Hash) {
        let Some(book) = o.files.as_mut() else { return };
        for w in book.hand_out(rec) {
            if let Some(layout) = Manifest::layout_for(Manifest::piece_count_for(w.id.size)) {
                #[cfg(test)]
                {
                    book.carry.went.push(w.id.size);
                }
                self.spawn_enqueue_publish(w.job(B::BOOK, molt_net::trickle::whole_series_ranges(layout)));
            }
        }
    }

    /// One of the seats that got the files of `new` from outside hands them on;
    /// the next in line does when the one before had the time for it and nothing
    /// shows that others have them. Who misses one asks.
    fn ext_files_hand_on<B: Rules>(&self, o: &mut Open<B>, new: BTreeSet<Hash>, clock: u64) {
        let Some(book) = o.files.as_mut() else { return };
        let mut owed = std::mem::take(&mut book.carry.owed);
        owed.extend(new.into_iter().map(|rec| (rec, clock)));
        let line = |o: &Open<B>, rec: &Hash| {
            let book = o.files.as_ref()?;
            let pieces: u64 = book.of_record(rec).iter().map(|w| u64::from(Manifest::piece_count_for(w.id.size))).sum();
            Some(B::hands_on(self, o, &book.root_of(rec)?)?.saturating_mul(pieces.saturating_mul(PIECE_SECS).saturating_add(QUIET_SECS)))
        };
        owed.retain(|rec, since| {
            let Some(wait) = line(o, rec) else { return false };
            let goes = clock.saturating_sub(*since) >= wait;
            if goes {
                self.ext_files_publish(o, rec);
            }
            !goes
        });
        if let Some(book) = o.files.as_mut() {
            book.carry.owed = owed;
        }
    }

    /// A seat misses pieces of a file: who holds it whole answers in turn, past
    /// the switches and limits for shared files. `false`: no such file.
    pub(crate) fn serve_ext_files(&mut self, from: &str, id: MessageId, ranges: &[(u32, u32)]) -> bool {
        self.serve_files_of::<super::Consulate>(from, id, ranges) || self.serve_files_of::<Diplomacy>(from, id, ranges) || self.serve_files_of::<super::Bots>(from, id, ranges)
    }

    fn serve_files_of<B: Rules>(&mut self, from: &str, id: MessageId, ranges: &[(u32, u32)]) -> bool {
        let job = self.with_ext::<B, _>(|st, o| {
            let book = o.files.as_mut()?;
            let (w, whole) = book.of_series(id)?;
            let me = st.member();
            let mut line: Vec<String> = st.roster().into_iter().filter(|n| *n == me || st.member_online(n) && st.seat_announced(n, EXT_FILES_CAP) != Some(false)).collect();
            line.sort_unstable();
            let layout = Manifest::layout_for(Manifest::piece_count_for(w.id.size))?;
            let ranges = crate::net::files::bounded_want_ranges(ranges, layout.top);
            // of a partner's file two seats may have a half each
            let here = if whole { None } else { Some(book.here(&w.id).filter(|_| book.is_mailed(&w.id))?) };
            let ranges = here.as_ref().map_or(ranges.clone(), |here| held_of(&ranges, here));
            let answers = !ranges.is_empty() && book.carry.answers(&me, from, &line, id, st.ext_clock());
            Some(answers.then(|| {
                let mut job = w.job(B::BOOK, ranges);
                job.ext.iter_mut().for_each(|e| e.part = !whole);
                job
            }))
        });
        let Some(Some(job)) = job else { return false };
        if let Some(job) = job {
            self.spawn_enqueue_publish(job);
        }
        true
    }
}

#[cfg(test)]
#[path = "carry_tests.rs"]
mod tests;
