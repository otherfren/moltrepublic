// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a store's records (`docs/16_external_files.md`): which are
//! needed, which are whole on this disk, and the room they take. A record holds
//! all of its files or counts as not held.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::ext_store::{clean_file_name, files_bytes, Book, ExtFile, ExtText, FileState, FileView, EXT_FILES_CAP};
use molt_core::MessageId;
use molt_net::ext_frames::Hash;
use molt_net::file_plane::ext_files_key;
use molt_storage::ext_blobs::{blob_disk_len, BlobFound, BlobReader, ExtBlobs, Lease, StagedBlob, BLOB_PIECE};
use tokio::sync::oneshot;

use super::carry::Carry;
use super::landing::Mail;
use super::shelf::{hash_of, len64, RootEntry, StoreRecord, RootLife as _};
use super::{Consulate, NotPut, Open, Rules};
use crate::diplomacy::Diplomacy;
use crate::{Caller, State};

/// How long a file that came in waits for the record that names it.
pub(crate) const STAGED_SECS: u64 = 3_600;
/// Of the room one key or partner gets one part in so many.
const PER_GROUP: u64 = 4;
/// Files that come in at once, per key or partner.
const UPLOADS_MAX: usize = 4;
/// The least a file costs: its block on the disk, and its place in memory.
const COST_MIN: u64 = 4_096;
/// A whole file is read again after so long.
const CHECK_SECS: u64 = 86_400;
/// Files and bytes read in one go.
const CHECK_FILES: usize = 256;
const CHECK_BYTES: u64 = 64 << 20;
/// Files nobody names that go in one beat.
const SWEEP_FILES: usize = 64;

/// Runs `f` off the actor; tests see its result at once.
pub(super) fn off_actor<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (say, hear) = oneshot::channel();
    let run = move || drop(say.send(f()));
    if cfg!(test) {
        run();
    } else {
        tokio::task::spawn_blocking(run);
    }
    hear
}

/// Where the keys of a record's files come from.
#[derive(Clone, Copy)]
pub(crate) enum Seed<'a> {
    /// The record's salt.
    Salt(&'a str),
    /// The key itself: a partner gives no salt away.
    Key(&'a str),
}

/// What a record brings along beside its text.
pub(crate) struct Attached<'a> {
    /// The key or the partner it counts against.
    pub(crate) group: &'a str,
    /// A member wrote it: its names are no outside text, and nobody outside
    /// learns that such a file is here.
    pub(crate) ours: bool,
    /// What the files' keys come from, 64 hex.
    pub(crate) seed: Seed<'a>,
    pub(crate) files: &'a [ExtFile],
}

impl Attached<'_> {
    /// What opens its files.
    pub(crate) fn key(&self) -> [u8; 32] {
        match self.seed {
            Seed::Salt(salt) => ext_files_key(&hash_of(salt)),
            Seed::Key(key) => hash_of(key),
        }
    }

    fn ids(&self) -> impl Iterator<Item = FileId> + '_ {
        self.files.iter().map(|f| FileId::new(self.group, self.ours, f))
    }
}

/// One file as a group pays for it, however many records name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileId {
    pub(super) group: String,
    pub(super) ours: bool,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

impl FileId {
    pub(crate) fn new(group: &str, ours: bool, f: &ExtFile) -> Self {
        Self { group: group.to_string(), ours, sha256: f.sha256.clone(), size: f.size }
    }

    fn scope(group: &str, ours: bool) -> String {
        format!("{}{group}", if ours { "ours " } else { "theirs " })
    }

    fn cost(&self) -> u64 {
        self.size.max(COST_MIN)
    }

    /// Its name on the disk.
    pub(crate) fn name(&self, blobs: &ExtBlobs) -> String {
        blobs.name(&Self::scope(&self.group, self.ours), &self.sha256, self.size)
    }
}

struct One {
    name: String,
    /// The records that name it.
    recs: BTreeSet<Hash>,
    /// It waits for its record until then.
    staged: Option<u64>,
    whole: bool,
    /// Pieces of it that are here.
    held: u32,
    /// It became whole after the look that is under way began.
    fresh: bool,
    /// The other seats had it from here, or have it themselves.
    handed: bool,
    /// When all of it was last read and right.
    checked: Option<u64>,
}

impl One {
    fn new(name: String, whole: bool) -> Self {
        Self { name, recs: BTreeSet::new(), staged: None, whole, held: 0, fresh: false, handed: whole, checked: None }
    }

    /// All of it was just written and matched its hash.
    fn came(&mut self, now: u64) {
        (self.whole, self.fresh, self.checked) = (true, true, Some(now));
    }
}

/// A record's files as its root names them now.
pub(super) struct Named {
    key: [u8; 32],
    files: BTreeSet<FileId>,
    /// In the record's order.
    order: Vec<FileId>,
    ahead: bool,
    over: bool,
    /// Its seat's clock when it was taken in.
    at: Option<u64>,
}

struct Rec {
    root: Hash,
    since: u64,
    /// No piece of its files is older, by the seats' clocks.
    from: u64,
    key: [u8; 32],
    files: BTreeSet<FileId>,
    order: Vec<FileId>,
    /// It came before its files.
    ahead: bool,
    /// Its client took the request back: only who asks gets its files.
    over: bool,
    /// There is room for all of them.
    room: bool,
}

/// The room of this seat, and what the other store has of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Room {
    most: u64,
    beside: u64,
}

impl Room {
    fn takes(self, all: u64, own: u64) -> bool {
        all.saturating_add(self.beside) <= self.most && own <= self.most / PER_GROUP
    }
}

struct Upload {
    group: String,
    ours: bool,
    size: u64,
    until: u64,
    lease: Lease,
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.lease.end();
    }
}

type Found = BTreeMap<String, BlobFound>;

/// Of each file read: whether it is what it should be; `None`: not readable now.
type Checked = Vec<Option<bool>>;

/// The files of one store.
pub(crate) struct FileBook {
    pub(crate) blobs: ExtBlobs,
    files: BTreeMap<FileId, One>,
    recs: BTreeMap<Hash, Rec>,
    by_root: BTreeMap<Hash, BTreeSet<Hash>>,
    uploads: BTreeMap<u64, Upload>,
    next: u64,
    /// The disk as last looked at.
    found: Found,
    looked_at: Option<u64>,
    looking: Option<oneshot::Receiver<std::io::Result<Found>>>,
    /// The files read now, and what came of each; `None`: the disk failed.
    checking: Option<(Vec<FileId>, oneshot::Receiver<Checked>)>,
    /// On the disk, and no record names them.
    orphans: Vec<String>,
    /// Series nobody is to have any more.
    ended: Vec<MessageId>,
    /// Room was given back, or there is more of it.
    retry: bool,
    room: Room,
    /// The files by the series they travel as.
    series: BTreeMap<MessageId, (Hash, FileId)>,
    pub(super) carry: Carry,
    pub(super) mail: Mail,
}

/// A file of a record, to fetch or to hand on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) id: FileId,
    /// What opens the record's files.
    pub(crate) key: [u8; 32],
    pub(crate) name: String,
    /// No piece of it is older.
    pub(super) from: u64,
}

impl FileBook {
    pub(crate) fn new(blobs: ExtBlobs) -> Self {
        Self {
            blobs,
            files: BTreeMap::new(),
            recs: BTreeMap::new(),
            by_root: BTreeMap::new(),
            uploads: BTreeMap::new(),
            next: 0,
            found: BTreeMap::new(),
            looked_at: None,
            looking: None,
            checking: None,
            orphans: Vec::new(),
            ended: Vec::new(),
            retry: false,
            room: Room::default(),
            series: BTreeMap::new(),
            carry: Carry::default(),
            mail: Mail::default(),
        }
    }

    /// Whether every file of `a` is whole here.
    pub(crate) fn holds(&self, a: &Attached<'_>) -> bool {
        a.ids().all(|id| self.files.get(&id).is_some_and(|f| f.whole))
    }

    /// The bytes that are spoken for: all, and by group.
    pub(crate) fn taken(&self) -> (u64, BTreeMap<&str, u64>) {
        let mut by: BTreeMap<&str, u64> = BTreeMap::new();
        for (id, _) in self.files.iter().filter(|(_, f)| self.is_paid(f)) {
            *by.entry(&id.group).or_default() += id.cost();
        }
        for u in self.uploads.values() {
            *by.entry(&u.group).or_default() += u.size.max(COST_MIN);
        }
        (by.values().sum(), by)
    }

    fn is_paid(&self, f: &One) -> bool {
        f.whole || f.staged.is_some() || f.recs.iter().any(|r| self.recs.get(r).is_some_and(|r| r.room))
    }

    fn fits(&self, group: &str, size: u64, room: Room) -> bool {
        let (all, by) = self.taken();
        let own = by.get(group).copied().unwrap_or_default();
        let size = size.max(COST_MIN);
        room.takes(all.saturating_add(size), own.saturating_add(size))
    }

    /// Room for a file that comes in; a tenth stays free, so that the other
    /// seats have room for what this one takes.
    fn begin(&mut self, group: &str, ours: bool, size: u64, room: Room, now: u64) -> Result<(u64, ExtBlobs), NotPut> {
        if self.uploads.values().filter(|u| u.group == group).count() >= UPLOADS_MAX {
            return Err(NotPut::Full("uploads"));
        }
        if !self.fits(group, size, Room { most: room.most - room.most / 10, ..room }) {
            return Err(NotPut::Full("files"));
        }
        self.next += 1;
        let lease = Lease::default();
        let blobs = self.blobs.leased(&lease);
        let upload = Upload { group: group.to_string(), ours, size, until: now.saturating_add(STAGED_SECS), lease };
        self.uploads.insert(self.next, upload);
        Ok((self.next, blobs))
    }

    /// The file of `ticket` is in, or will not come.
    fn staged(&mut self, ticket: u64, blob: Option<StagedBlob>, now: u64) -> Result<FileId, NotPut> {
        let Some(up) = self.uploads.get_mut(&ticket).filter(|u| now < u.until) else {
            return Err(NotPut::Refused("upload over"));
        };
        let Some(blob) = blob.filter(|b| b.size <= up.size) else {
            // its room stays taken until its writer let go
            up.lease.end();
            up.until = now;
            self.end_uploads(now);
            return Err(NotPut::Refused("no file"));
        };
        let id = FileId { group: std::mem::take(&mut up.group), ours: up.ours, sha256: blob.sha256.clone(), size: blob.size };
        self.uploads.remove(&ticket);
        let until = now.saturating_add(STAGED_SECS);
        if let Some(f) = self.files.get_mut(&id).filter(|f| f.whole) {
            if f.recs.is_empty() {
                (f.staged, f.handed) = (Some(until), false);
            }
            return Ok(id);
        }
        let name = blob.keep(&FileId::scope(&id.group, id.ours)).map_err(|e| {
            tracing::warn!(error = %e, "store_file=not_kept");
            NotPut::Disk
        })?;
        let f = self.files.entry(id.clone()).or_insert(One::new(name, false));
        f.came(now);
        f.staged = f.recs.is_empty().then_some(until);
        Ok(id)
    }

    /// Ends the uploads whose time is over; one is counted until its writer
    /// let go.
    fn end_uploads(&mut self, now: u64) {
        let before = self.uploads.len();
        self.uploads.retain(|_, u| {
            let over = now >= u.until;
            if over {
                u.lease.end();
            }
            !over || u.lease.is_shared()
        });
        self.retry |= self.uploads.len() != before;
    }

    /// Whether the last look found `id` as `name` whole.
    fn was_found(&self, name: &str, id: &FileId) -> bool {
        self.found.get(name).is_some_and(|f| f.whole && f.disk == blob_disk_len(id.size))
    }

    /// Notes which files the records of `root` name now; `wall`: the time as
    /// the seats tell it.
    fn note(&mut self, root: Hash, now: BTreeMap<Hash, Named>, since: u64, wall: u64) {
        let before = self.by_root.remove(&root).unwrap_or_default();
        for rec in before.iter().filter(|r| !now.contains_key(*r)) {
            let ended = &mut self.ended;
            self.series.retain(|series, (r, _)| {
                if r == rec {
                    ended.push(*series);
                }
                r != rec
            });
            for id in self.recs.remove(rec).into_iter().flat_map(|r| r.files) {
                if let Some(f) = self.files.get_mut(&id) {
                    f.recs.remove(rec);
                }
            }
            self.retry = true;
        }
        for (rec, named) in &now {
            if let Some(r) = self.recs.get_mut(rec) {
                if named.over && !std::mem::replace(&mut r.over, named.over) {
                    self.ended.extend(self.series.iter().filter(|(_, (r, _))| r == rec).map(|(s, _)| *s));
                }
                r.over = named.over;
                continue;
            }
            for id in &named.files {
                if !self.files.contains_key(id) {
                    let name = id.name(&self.blobs);
                    let whole = self.was_found(&name, id);
                    self.files.insert(id.clone(), One::new(name, whole));
                }
                if let Some(f) = self.files.get_mut(id) {
                    f.recs.insert(*rec);
                    f.staged = None;
                }
            }
            let from = named.at.unwrap_or(wall).min(wall);
            self.recs.insert(*rec, Rec { root, since, from, key: named.key, files: named.files.clone(), order: named.order.clone(), ahead: named.ahead, over: named.over, room: false });
            let travels = self.of_record(rec).into_iter().map(|w| (w.series(), (*rec, w.id)));
            self.series.extend(travels);
            self.retry = true;
        }
        if !now.is_empty() {
            self.by_root.insert(root, now.into_keys().collect());
        }
    }

    /// Gives room to the records that have none, the oldest first; one gets it
    /// for all of its files or not at all.
    fn make_room(&mut self, room: Room) {
        if !std::mem::take(&mut self.retry) && room == self.room {
            return;
        }
        self.room = room;
        let mut open: Vec<(u64, Hash)> = self.recs.iter().filter(|(_, r)| !r.room).map(|(h, r)| (r.since, *h)).collect();
        open.sort_unstable();
        let (mut all, by) = self.taken();
        let mut by: BTreeMap<String, u64> = by.into_iter().map(|(g, n)| (g.to_string(), n)).collect();
        for (_, hash) in open {
            let Some(r) = self.recs.get(&hash) else { continue };
            let more = r.files.iter().filter(|id| self.files.get(*id).is_some_and(|f| !self.is_paid(f)));
            let more = more.fold(0u64, |n, id| n.saturating_add(id.cost()));
            let own = by.entry(r.files.first().map(|id| id.group.clone()).unwrap_or_default()).or_default();
            // what is here stays
            if more > 0 && !room.takes(all.saturating_add(more), own.saturating_add(more)) {
                continue;
            }
            all = all.saturating_add(more);
            *own = own.saturating_add(more);
            if let Some(r) = self.recs.get_mut(&hash) {
                r.room = true;
            }
        }
    }

    /// Removes what no record names and nobody waits for.
    fn tidy(&mut self, now: u64) {
        self.end_uploads(now);
        let over: Vec<FileId> =
            self.files.iter().filter(|(_, f)| f.recs.is_empty() && f.staged.map_or(true, |t| now >= t)).map(|(id, _)| id.clone()).collect();
        for id in over {
            let Some(f) = self.files.remove(&id) else { continue };
            self.found.remove(&f.name);
            self.retry = true;
            if let Err(e) = self.blobs.remove(&f.name) {
                // the next look finds it again
                tracing::warn!(error = %e, "store_file=left");
            }
        }
    }

    /// Begins to look at the disk.
    pub(super) fn look(&mut self, now: u64) {
        self.looked_at = Some(now);
        self.files.values_mut().for_each(|f| f.fresh = false);
        let blobs = self.blobs.clone();
        self.looking = Some(off_actor(move || blobs.list()));
    }

    /// The same at once, before anything is known of the files.
    fn look_first(&mut self, now: u64) {
        self.looked_at = Some(now);
        let found = self.blobs.list();
        self.seen(found);
    }

    /// Takes over what a look found: what is gone, or not as long as it has to
    /// be, is missing. The roots it changes.
    fn seen(&mut self, found: std::io::Result<Found>) -> BTreeSet<Hash> {
        let mut hurt = BTreeSet::new();
        match found {
            Ok(found) => self.found = found,
            Err(e) => {
                tracing::warn!(error = %e, "store_files=unreadable");
                return hurt;
            }
        }
        let turned: Vec<(FileId, bool)> = self
            .files
            .iter()
            .filter(|(_, f)| !f.fresh)
            .map(|(id, f)| (id, f, self.was_found(&f.name, id)))
            .filter(|(_, f, whole)| f.whole != *whole)
            .map(|(id, _, whole)| (id.clone(), whole))
            .collect();
        for (id, whole) in turned {
            if whole {
                if let Some(f) = self.files.get_mut(&id) {
                    (f.whole, f.handed) = (true, true);
                }
            } else {
                tracing::warn!(size = id.size, "store_file=lost");
                self.miss(&id);
            }
            hurt.extend(self.roots_of(&id));
        }
        hurt
    }

    /// The file is not here after all; it is to be fetched again.
    fn miss(&mut self, id: &FileId) {
        if let Some(f) = self.files.get_mut(id) {
            (f.whole, f.held, f.checked) = (false, 0, None);
        }
        // what was paid because it was here
        self.retry = true;
    }

    fn roots_of(&self, id: &FileId) -> BTreeSet<Hash> {
        let recs = self.files.get(id).into_iter().flat_map(|f| &f.recs);
        recs.filter_map(|r| self.recs.get(r)).map(|r| r.root).collect()
    }

    /// Begins to read files that were not read since the start, or not for long.
    fn check(&mut self, now: u64) {
        if self.checking.is_some() {
            return;
        }
        let due = |f: &One| f.whole && f.checked.map_or(true, |at| now.saturating_sub(at) >= CHECK_SECS);
        let mut open: Vec<(Option<u64>, &FileId, &str)> =
            self.files.iter().filter(|(_, f)| due(f)).map(|(id, f)| (f.checked, id, f.name.as_str())).collect();
        if open.is_empty() {
            return;
        }
        open.sort_unstable();
        let mut bytes = 0u64;
        let some = open.into_iter().take(CHECK_FILES).take_while(|(_, id, _)| {
            let first = bytes == 0;
            bytes = bytes.saturating_add(id.size);
            first || bytes <= CHECK_BYTES
        });
        let some: Vec<(FileId, String)> = some.map(|(_, id, name)| (id.clone(), name.to_string())).collect();
        let (ids, blobs) = (some.iter().map(|(id, _)| id.clone()).collect(), self.blobs.clone());
        let read = move || {
            let verify = |(id, name): (FileId, String)| {
                let right = blobs.verify(&name, &id.sha256, id.size);
                right.map_err(|e| tracing::warn!(error = %e, "store_file=unreadable")).ok()
            };
            some.into_iter().map(verify).collect()
        };
        self.checking = Some((ids, off_actor(read)));
    }

    /// Takes over what was read. The roots it changes.
    fn checked(&mut self, now: u64) -> BTreeSet<Hash> {
        let mut hurt = BTreeSet::new();
        let Some((ids, hear)) = self.checking.as_mut() else { return hurt };
        let right = match hear.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return hurt,
            done => done.unwrap_or_default(),
        };
        let ids = std::mem::take(ids);
        self.checking = None;
        for (id, right) in ids.into_iter().zip(right) {
            if right == Some(false) && self.files.get(&id).is_some_and(|f| f.whole) {
                self.miss(&id);
                hurt.extend(self.roots_of(&id));
            } else if let Some(f) = self.files.get_mut(&id) {
                f.checked = Some(now);
            }
        }
        hurt
    }

    /// Notes what the last look found and no record names.
    fn find_orphans(&mut self) {
        let known: BTreeSet<&String> = self.files.values().map(|f| &f.name).collect();
        self.orphans = self.found.keys().filter(|n| !known.contains(n)).cloned().collect();
    }

    /// Removes some of them.
    fn sweep(&mut self) {
        if self.orphans.is_empty() {
            return;
        }
        let some = self.orphans.split_off(self.orphans.len().saturating_sub(SWEEP_FILES));
        let known: BTreeSet<&String> = self.files.values().map(|f| &f.name).collect();
        for name in some.iter().filter(|n| !known.contains(n)) {
            match self.blobs.remove(name) {
                Ok(()) => drop(self.found.remove(name)),
                Err(e) => tracing::warn!(error = %e, "store_file=left"),
            }
        }
    }

    /// So many pieces of the file `name` are here. The roots it completes when
    /// it is `whole`.
    pub(crate) fn landed(&mut self, id: &FileId, held: u32, whole: bool, now: u64) -> BTreeSet<Hash> {
        let Some(f) = self.files.get_mut(id) else { return BTreeSet::new() };
        f.held = held;
        if !whole || f.whole {
            return BTreeSet::new();
        }
        f.came(now);
        self.roots_of(id)
    }

    /// The files of `rec` that are to go out from here: each once, whatever
    /// records name it. Who misses one asks.
    pub(super) fn hand_out(&mut self, rec: &Hash) -> Vec<Wanted> {
        if self.recs.get(rec).is_some_and(|r| r.over) {
            return Vec::new();
        }
        let files = self.of_record(rec);
        let first = |w: &Wanted| self.files.get_mut(&w.id).is_some_and(|f| f.whole && !std::mem::replace(&mut f.handed, true));
        files.into_iter().filter(first).collect()
    }

    /// The series that may still go out unasked.
    fn on_their_way(&self) -> Vec<MessageId> {
        let goes = |rec: &Hash| self.recs.get(rec).is_some_and(|r| !r.over);
        self.series.iter().filter(|(_, (rec, _))| goes(rec)).map(|(s, _)| *s).collect()
    }

    /// The other seats have `id` themselves.
    pub(super) fn is_theirs(&mut self, id: &FileId) {
        if let Some(f) = self.files.get_mut(id) {
            f.handed = true;
        }
    }

    /// The files to fetch, those of the oldest record first.
    pub(crate) fn wanted(&self) -> Vec<Wanted> {
        let missing: BTreeSet<&Hash> = self.files.values().filter(|f| !f.whole).flat_map(|f| &f.recs).collect();
        let mut recs: Vec<(&Hash, &Rec)> = missing.into_iter().filter_map(|h| Some((h, self.recs.get(h).filter(|r| r.room && !r.over)?))).collect();
        recs.sort_by_key(|(h, r)| (r.since, **h));
        let mut seen = BTreeSet::new();
        let files = recs.into_iter().flat_map(|(h, _)| self.of_record(h));
        files.filter(|w| self.files.get(&w.id).is_some_and(|f| !f.whole) && seen.insert(w.id.clone())).collect()
    }

    /// The files of record `rec`.
    pub(super) fn of_record(&self, rec: &Hash) -> Vec<Wanted> {
        let Some(r) = self.recs.get(rec) else { return Vec::new() };
        r.files.iter().filter_map(|id| Some(Wanted { id: id.clone(), key: r.key, name: self.files.get(id)?.name.clone(), from: r.from })).collect()
    }

    /// The file that travels as `series`, and whether it is whole here.
    pub(super) fn of_series(&self, series: MessageId) -> Option<(Wanted, bool)> {
        let (rec, id) = self.series.get(&series)?;
        let (r, f) = (self.recs.get(rec)?, self.files.get(id)?);
        Some((Wanted { id: id.clone(), key: r.key, name: f.name.clone(), from: r.from }, f.whole))
    }

    /// File number `place` of the record under `root` that came before its
    /// files.
    pub(super) fn placed(&self, root: &Hash, place: u8) -> Option<Wanted> {
        let recs = self.by_root.get(root)?;
        let (_, r) = recs.iter().filter_map(|h| self.recs.get_key_value(h)).find(|(_, r)| r.ahead)?;
        let id = r.order.get(usize::from(place))?;
        Some(Wanted { id: id.clone(), key: r.key, name: self.files.get(id)?.name.clone(), from: r.from })
    }

    pub(super) fn is_whole(&self, id: &FileId) -> bool {
        self.files.get(id).is_some_and(|f| f.whole)
    }

    pub(super) fn has_room(&self, id: &FileId) -> bool {
        self.files.get(id).is_some_and(|f| self.is_paid(f))
    }

    /// The files that are not whole here.
    pub(super) fn missing(&self) -> Vec<FileId> {
        self.files.iter().filter(|(_, f)| !f.whole && !f.recs.is_empty()).map(|(id, _)| id.clone()).collect()
    }

    pub(super) fn missing_of(&self, root: &Hash) -> Vec<Wanted> {
        (0u8..=u8::MAX).map_while(|n| self.placed(root, n)).filter(|w| !self.is_whole(&w.id)).collect()
    }

    /// The roots with a record that came before its files, some still missing.
    pub(crate) fn awaited(&self) -> BTreeSet<Hash> {
        self.by_root.keys().filter(|root| !self.missing_of(root).is_empty()).copied().collect()
    }

    /// The pieces of an unfinished file, if this seat knows them.
    pub(super) fn here(&self, id: &FileId) -> Option<BTreeSet<u32>> {
        let known = match (self.mail.here(id), self.carry.here(id)) {
            (Some(a), Some(b)) => Some(a.union(&b).copied().collect()),
            (a, b) => a.or(b),
        };
        // one restarted has them on the disk, and has not looked yet
        known.or_else(|| {
            let f = self.files.get(id)?;
            (f.held == 0 && !self.found.contains_key(&f.name)).then(BTreeSet::new)
        })
    }

    /// Whether a record that came before its files names it.
    pub(super) fn is_mailed(&self, id: &FileId) -> bool {
        self.files.get(id).is_some_and(|f| f.recs.iter().any(|r| self.recs.get(r).is_some_and(|r| r.ahead)))
    }

    /// How `a`'s files stand here; `named`: with their names and types.
    fn views(&self, a: &Attached<'_>, named: bool) -> Vec<FileView> {
        let view = |f: &ExtFile| {
            let here = self.files.get(&FileId::new(a.group, a.ours, f));
            let state = match here {
                Some(x) if x.whole => FileState::Here,
                Some(x) if self.is_paid(x) => FileState::UnderWay,
                _ => FileState::NoRoom,
            };
            let held = match state {
                FileState::Here => f.size,
                FileState::UnderWay => (u64::from(here.map_or(0, |x| x.held)) * len64(BLOB_PIECE)).min(f.size),
                FileState::NoRoom => 0,
            };
            FileView {
                name: named.then(|| ExtText(clean_file_name(&f.name.0))),
                mime: named.then(|| f.mime.clone()),
                size: f.size,
                sha256: f.sha256.clone(),
                state,
                held,
            }
        };
        a.files.iter().map(view).collect()
    }

    /// Spoken for: all bytes and those of `group`.
    #[cfg(test)]
    pub(crate) fn taken_by(&self, group: &str) -> (u64, u64) {
        let (all, by) = self.taken();
        (all, by.get(group).copied().unwrap_or_default())
    }
}

impl<B: Rules> Open<B> {
    /// Whether this seat holds `rec`, a record of `e`, with every file it names.
    pub(crate) fn is_whole(&self, e: &RootEntry<B::Rec, B::Life>, rec: &B::Rec) -> bool {
        rec.attached(&e.group).map_or(true, |a| self.files.as_ref().is_some_and(|f| f.holds(&a)))
    }

    /// The files of `rec` for the views; `named`: with their names.
    pub(crate) fn file_views(&self, e: &RootEntry<B::Rec, B::Life>, rec: &B::Rec, named: impl Fn(bool) -> bool) -> Vec<FileView> {
        let Some(a) = rec.attached(&e.group) else { return Vec::new() };
        self.files.as_ref().map(|f| f.views(&a, named(a.ours))).unwrap_or_default()
    }
}

impl State {
    /// Why no file is taken in or put up now: the seats whose build does not
    /// say that it reads records with files.
    pub(crate) fn ext_files_unready(&self) -> Option<String> {
        let me = self.member();
        let mut lacking: Vec<String> =
            self.roster().into_iter().filter(|m| *m != me && self.seat_announced(m, EXT_FILES_CAP) != Some(true)).collect();
        lacking.sort();
        (!lacking.is_empty()).then(|| lacking.join(", "))
    }

    /// Records with files are here: a device that takes a seat has to read them.
    /// A store that is not open may hold some.
    pub(crate) fn restore_needs_files(&self) -> bool {
        self.may_hold_files::<Consulate>() || self.may_hold_files::<Diplomacy>()
    }

    fn may_hold_files<B: Rules>(&self) -> bool {
        B::enabled(self) && B::runtime(self).open.as_ref().map_or(true, |o| o.shelf.has_files())
    }

    /// The room for the files of `book`; both stores share it.
    fn files_room(&self, book: Book) -> Room {
        let other = match book {
            Book::Consulate => self.dip.ext.open.as_ref().and_then(|o| o.files.as_ref()),
            Book::Diplomacy => self.ext.open.as_ref().and_then(|o| o.files.as_ref()),
        };
        Room { most: self.session.settings.external_files_bytes, beside: other.map_or(0, |f| f.taken().0) }
    }

    /// Whether this caller reads the names of files from outside: they are
    /// text the check has not seen.
    pub(crate) fn reads_file_names(&self) -> bool {
        self.caller == Caller::Window || !self.session.settings.consulate_check
    }

    /// Brings the files in line with the records.
    pub(super) fn ext_files_sync<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let Some(book) = o.files.as_mut() else { return };
        let wall = self.presence_now();
        for root in o.shelf.take_filed() {
            let e = o.shelf.root(&root);
            let over = e.is_some_and(|e| e.life.is_taken_back());
            let named = e.into_iter().flat_map(|e| {
                let live = e.records().filter(|h| !h.inert);
                let taken = e.records().filter_map(|h| h.rec.made_at()).min();
                live.filter_map(move |h| {
                    let a = h.rec.attached(&e.group)?;
                    Some((h.hash, Named { key: a.key(), files: a.ids().collect(), order: a.ids().collect(), ahead: h.rec.comes_ahead(), over, at: h.rec.made_at().or(taken) }))
                })
            });
            let named = named.collect();
            book.note(root, named, clock, wall);
        }
        book.tidy(clock);
        book.make_room(self.files_room(B::BOOK));
        let ended = std::mem::take(&mut book.ended);
        if !ended.is_empty() {
            self.spawn_end_publish(ended);
        }
    }

    /// The same, and now and then a look at the disk.
    pub(super) fn ext_files_beat<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let Some(book) = o.files.as_mut() else { return };
        let first = book.looked_at.is_none();
        if first {
            book.look_first(clock);
        } else if book.looking.is_none() && book.looked_at.map_or(true, |at| clock.saturating_sub(at) >= super::SWEEP_SECS) {
            book.look(clock);
        }
        let found = book.looking.as_mut().and_then(|l| match l.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => None,
            done => Some(done.unwrap_or_else(|_| Err(std::io::Error::other("the look ended")))),
        });
        let looked = found.map(|found| {
            book.looking = None;
            o.touched.extend(book.seen(found));
        });
        self.ext_files_sync(o, clock);
        let Some(book) = o.files.as_mut() else { return };
        // before that a record may still come that names one
        if (first || looked.is_some()) && o.shelf.meta.synced {
            book.find_orphans();
        }
        book.sweep();
        book.check(clock);
        o.touched.extend(book.checked(clock));
        if first {
            self.spawn_keep_publish(B::BOOK, book.on_their_way());
        }
    }

    /// Whether every file of `recs` came in here.
    pub(super) fn ext_files_came<B: Rules>(&self, o: &Open<B>, recs: &[B::Rec]) -> Result<(), NotPut> {
        let group = |r: &B::Rec| o.shelf.root(&r.root()).map(|e| e.group.clone());
        for r in recs {
            if r.is_later() && self.ext_files_unready().is_some() {
                return Err(NotPut::FilesUnready);
            }
            let group = group(r).unwrap_or_default();
            let Some(a) = r.attached(&group).filter(|_| !r.comes_ahead()) else { continue };
            if self.ext_files_unready().is_some() {
                return Err(NotPut::FilesUnready);
            }
            if !o.files.as_ref().is_some_and(|f| f.holds(&a)) {
                return Err(NotPut::FileMissing);
            }
        }
        Ok(())
    }

    /// Room for a file of at most `size` bytes that comes in for `group`: its
    /// ticket, and where to write it, off the actor. [`Self::ext_file_staged`]
    /// ends it either way, and so does [`STAGED_SECS`]: then writing fails with
    /// `TimedOut`. The room is taken until the last of these is dropped. `ours`: a member brings it.
    ///
    /// # Errors
    /// A seat's build cannot take files, or there is no room.
    #[cfg_attr(not(test), allow(dead_code))] // called by the doors (F3, F5)
    pub(crate) fn ext_file_begin<B: Rules>(&mut self, group: &str, ours: bool, size: u64) -> Result<(u64, ExtBlobs), NotPut> {
        if self.ext_files_unready().is_some() {
            return Err(NotPut::FilesUnready);
        }
        let (clock, room) = (self.ext_clock(), self.files_room(B::BOOK));
        let begun = self.with_ext::<B, _>(|st, o| {
            st.ext_files_beat_once(o, clock);
            o.files.as_mut().ok_or(NotPut::NotOpen)?.begin(group, ours, size, room, clock)
        });
        begun.unwrap_or(Err(NotPut::NotOpen))
    }

    /// The file of `ticket` is whole on the disk, or (`None`) will not come. It
    /// waits [`STAGED_SECS`] for a record of its group that names it.
    ///
    /// # Errors
    /// The ticket is over, or the disk fails.
    #[cfg_attr(not(test), allow(dead_code))] // called by the doors (F3, F5)
    pub(crate) fn ext_file_staged<B: Rules>(&mut self, ticket: u64, blob: Option<StagedBlob>) -> Result<FileId, NotPut> {
        let clock = self.ext_clock();
        let staged = self.with_ext::<B, _>(|_, o| {
            let book = o.files.as_mut().ok_or(NotPut::NotOpen)?;
            book.staged(ticket, blob, clock)
        });
        staged.unwrap_or(Err(NotPut::NotOpen))
    }

    /// The bytes of file `sha256` of record `rec` under `root`, once it is whole
    /// here. Who may have them is the caller's to decide.
    #[cfg_attr(not(test), allow(dead_code))] // called by the doors (F3, F5)
    pub(crate) fn ext_file_read<B: Rules>(&self, o: &Open<B>, root: &Hash, rec: &Hash, sha256: &str) -> Option<BlobReader> {
        let e = o.shelf.root(root)?;
        let a = e.records().find(|h| h.hash == *rec)?.rec.attached(&e.group)?;
        let (book, f) = (o.files.as_ref()?, a.files.iter().find(|f| f.sha256 == sha256)?);
        let id = FileId::new(a.group, a.ours, f);
        let one = book.files.get(&id).filter(|x| x.whole)?;
        match book.blobs.read(&one.name, sha256, f.size) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(error = %e, "store_file=unreadable");
                None
            }
        }
    }

    fn ext_files_beat_once<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        if o.files.as_ref().is_some_and(|b| b.looked_at.is_none()) {
            self.ext_files_beat(o, clock);
        }
    }
}

/// The bytes of a record's text, JSON and files: what a limit counts.
pub(crate) fn whole_bytes(text: Option<&ExtText>, json: Option<&ExtText>, files: &[ExtFile]) -> u64 {
    let beside = [text, json].into_iter().flatten().fold(0u64, |n, t| n.saturating_add(len64(t.0.len())));
    files_bytes(files).saturating_add(beside)
}

/// Files that are whole here.
#[cfg(test)]
pub(crate) fn whole_files<B: Rules>(o: &Open<B>) -> usize {
    o.files.as_ref().map_or(0, |b| b.files.values().filter(|f| f.whole).count())
}
