// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a store's records (`docs/16_external_files.md`): which are
//! needed, which are whole on this disk, and the room they take. A record holds
//! all of its files or counts as not held.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::ext_store::{clean_file_name, files_bytes, Book, ExtFile, ExtText, FileState, FileView, EXT_FILES_CAP};
use molt_core::MessageId;
use molt_net::ext_frames::Hash;
use molt_net::file_plane::ext_files_key;
use molt_storage::ext_blobs::{BlobFound, BlobReader, ExtBlobs, StagedBlob, BLOB_PIECE};

use super::carry::Carry;
use super::shelf::{hash_of, len64, RootEntry, StoreRecord};
use super::{NotPut, Open, Rules};
use crate::{Caller, State};

/// How long a file that came in waits for the record that names it.
pub(crate) const STAGED_SECS: u64 = 3_600;
/// Of the room one key or partner gets one part in so many.
const PER_GROUP: u64 = 4;
/// Files that come in at once, per key or partner.
const UPLOADS_MAX: usize = 4;

/// What a record brings along beside its text.
pub(crate) struct Attached<'a> {
    /// The key or the partner it counts against.
    pub(crate) group: &'a str,
    /// A member wrote it: its names are no outside text, and nobody outside
    /// learns that such a file is here.
    pub(crate) ours: bool,
    /// The record's salt, 64 hex.
    pub(crate) salt: &'a str,
    pub(crate) files: &'a [ExtFile],
}

impl Attached<'_> {
    /// What opens its files.
    pub(crate) fn key(&self) -> [u8; 32] {
        ext_files_key(&hash_of(self.salt))
    }

    fn ids(&self) -> impl Iterator<Item = FileId> + '_ {
        self.files.iter().map(|f| FileId::new(self.group, self.ours, f))
    }
}

/// One file as a group pays for it, however many records name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileId {
    group: String,
    ours: bool,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

impl FileId {
    pub(super) fn new(group: &str, ours: bool, f: &ExtFile) -> Self {
        Self { group: group.to_string(), ours, sha256: f.sha256.clone(), size: f.size }
    }

    fn scope(group: &str, ours: bool) -> String {
        format!("{}{group}", if ours { "ours " } else { "theirs " })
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
}

struct Rec {
    root: Hash,
    since: u64,
    key: [u8; 32],
    files: BTreeSet<FileId>,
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
}

/// The files of one store.
pub(crate) struct FileBook {
    pub(crate) blobs: ExtBlobs,
    files: BTreeMap<FileId, One>,
    recs: BTreeMap<Hash, Rec>,
    by_root: BTreeMap<Hash, BTreeSet<Hash>>,
    uploads: BTreeMap<u64, Upload>,
    next: u64,
    /// The disk as last looked at.
    found: BTreeMap<String, BlobFound>,
    looked_at: Option<u64>,
    /// Room was given back, or there is more of it.
    retry: bool,
    room: Room,
    /// The files by the series they travel as.
    series: BTreeMap<MessageId, (Hash, FileId)>,
    pub(super) carry: Carry,
}

/// A file of a record, to fetch or to hand on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) id: FileId,
    /// What opens the record's files.
    pub(crate) key: [u8; 32],
    pub(crate) name: String,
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
            retry: false,
            room: Room::default(),
            series: BTreeMap::new(),
            carry: Carry::default(),
        }
    }

    /// Whether every file of `a` is whole here.
    pub(crate) fn holds(&self, a: &Attached<'_>) -> bool {
        a.ids().all(|id| self.files.get(&id).is_some_and(|f| f.whole))
    }

    /// The bytes that are spoken for: all, and by group.
    fn taken(&self) -> (u64, BTreeMap<&str, u64>) {
        let mut by: BTreeMap<&str, u64> = BTreeMap::new();
        for (id, _) in self.files.iter().filter(|(_, f)| self.is_paid(f)) {
            *by.entry(&id.group).or_default() += id.size;
        }
        for u in self.uploads.values() {
            *by.entry(&u.group).or_default() += u.size;
        }
        (by.values().sum(), by)
    }

    fn is_paid(&self, f: &One) -> bool {
        f.whole || f.staged.is_some() || f.recs.iter().any(|r| self.recs.get(r).is_some_and(|r| r.room))
    }

    fn fits(&self, group: &str, size: u64, room: Room) -> bool {
        let (all, by) = self.taken();
        let own = by.get(group).copied().unwrap_or_default();
        room.takes(all.saturating_add(size), own.saturating_add(size))
    }

    /// Room for a file that comes in; a tenth stays free, so that the other
    /// seats have room for what this one takes.
    fn begin(&mut self, group: &str, ours: bool, size: u64, room: Room, now: u64) -> Result<u64, NotPut> {
        if self.uploads.values().filter(|u| u.group == group).count() >= UPLOADS_MAX {
            return Err(NotPut::Full("uploads"));
        }
        if !self.fits(group, size, Room { most: room.most - room.most / 10, ..room }) {
            return Err(NotPut::Full("files"));
        }
        self.next += 1;
        let upload = Upload { group: group.to_string(), ours, size, until: now.saturating_add(STAGED_SECS) };
        self.uploads.insert(self.next, upload);
        Ok(self.next)
    }

    /// The file of `ticket` is in, or will not come.
    fn staged(&mut self, ticket: u64, blob: Option<StagedBlob>, now: u64) -> Result<FileId, NotPut> {
        let up = self.uploads.remove(&ticket).ok_or(NotPut::Refused("upload over"))?;
        let blob = blob.filter(|b| b.size <= up.size).ok_or(NotPut::Refused("no file"))?;
        let id = FileId { group: up.group, ours: up.ours, sha256: blob.sha256.clone(), size: blob.size };
        let until = now.saturating_add(STAGED_SECS);
        if let Some(f) = self.files.get_mut(&id).filter(|f| f.whole) {
            if f.recs.is_empty() {
                f.staged = Some(until);
            }
            return Ok(id);
        }
        let name = blob.keep(&FileId::scope(&id.group, id.ours)).map_err(|e| {
            tracing::warn!(error = %e, "store_file=not_kept");
            NotPut::Disk
        })?;
        let f = self.files.entry(id.clone()).or_insert(One { name, recs: BTreeSet::new(), staged: None, whole: true, held: 0 });
        (f.whole, f.staged) = (true, f.recs.is_empty().then_some(until));
        Ok(id)
    }

    /// Notes which files the records of `root` name now.
    fn note(&mut self, root: Hash, now: BTreeMap<Hash, ([u8; 32], BTreeSet<FileId>)>, since: u64) {
        let before = self.by_root.remove(&root).unwrap_or_default();
        for rec in before.iter().filter(|r| !now.contains_key(*r)) {
            self.series.retain(|_, (r, _)| r != rec);
            for id in self.recs.remove(rec).into_iter().flat_map(|r| r.files) {
                if let Some(f) = self.files.get_mut(&id) {
                    f.recs.remove(rec);
                }
            }
            self.retry = true;
        }
        for (rec, (key, files)) in &now {
            if self.recs.contains_key(rec) {
                continue;
            }
            for id in files {
                if !self.files.contains_key(id) {
                    let name = id.name(&self.blobs);
                    let whole = self.found.get(&name).is_some_and(|f| f.whole);
                    self.files.insert(id.clone(), One { name, recs: BTreeSet::new(), staged: None, whole, held: 0 });
                }
                if let Some(f) = self.files.get_mut(id) {
                    f.recs.insert(*rec);
                    f.staged = None;
                }
            }
            self.recs.insert(*rec, Rec { root, since, key: *key, files: files.clone(), room: false });
            let travels = self.of_record(rec).into_iter().map(|w| (w.series(), (*rec, w.id)));
            self.series.extend(travels);
            self.retry = true;
        }
        if !now.is_empty() {
            self.by_root.insert(root, now.into_keys().collect());
        }
    }

    /// Gives room to the records that have none, those that are whole here
    /// first, then the oldest; one gets it for all of its files or not at all.
    fn make_room(&mut self, room: Room) {
        if !std::mem::take(&mut self.retry) && room == self.room {
            return;
        }
        self.room = room;
        let is_whole = |r: &Rec| r.files.iter().all(|id| self.files.get(id).is_some_and(|f| f.whole));
        let mut open: Vec<(bool, u64, Hash)> = self.recs.iter().filter(|(_, r)| !r.room).map(|(h, r)| (!is_whole(r), r.since, *h)).collect();
        open.sort_unstable();
        let (mut all, by) = self.taken();
        let mut by: BTreeMap<String, u64> = by.into_iter().map(|(g, n)| (g.to_string(), n)).collect();
        for (_, _, hash) in open {
            let Some(r) = self.recs.get(&hash) else { continue };
            let more = r.files.iter().filter(|id| self.files.get(*id).is_some_and(|f| !self.is_paid(f)));
            let more = more.fold(0u64, |n, id| n.saturating_add(id.size));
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
        let before = self.uploads.len();
        self.uploads.retain(|_, u| now < u.until);
        self.retry |= self.uploads.len() != before;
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

    /// Looks at the disk: what is gone from it is missing. The roots it changes.
    fn look(&mut self, now: u64) -> BTreeSet<Hash> {
        self.looked_at = Some(now);
        let mut hurt = BTreeSet::new();
        match self.blobs.list() {
            Ok(found) => self.found = found,
            Err(e) => {
                tracing::warn!(error = %e, "store_files=unreadable");
                return hurt;
            }
        }
        for f in self.files.values_mut() {
            let whole = self.found.get(&f.name).is_some_and(|x| x.whole);
            if whole != f.whole {
                (f.whole, f.held) = (whole, 0);
                hurt.extend(f.recs.iter().filter_map(|r| self.recs.get(r)).map(|r| r.root));
            }
        }
        hurt
    }

    /// Removes what the last look found and no record names.
    fn sweep(&mut self) {
        let known: BTreeSet<&String> = self.files.values().map(|f| &f.name).collect();
        let (blobs, found) = (&self.blobs, &mut self.found);
        found.retain(|name, _| {
            known.contains(name) || blobs.remove(name).map_err(|e| tracing::warn!(error = %e, "store_file=left")).is_err()
        });
    }

    /// So many pieces of the file `name` are here. The roots it completes when
    /// it is `whole`.
    pub(crate) fn landed(&mut self, id: &FileId, held: u32, whole: bool) -> BTreeSet<Hash> {
        let Some(f) = self.files.get_mut(id) else { return BTreeSet::new() };
        f.held = held;
        if !whole || f.whole {
            return BTreeSet::new();
        }
        f.whole = true;
        f.recs.iter().filter_map(|r| self.recs.get(r)).map(|r| r.root).collect()
    }

    /// The files to fetch, those of the oldest record first.
    pub(crate) fn wanted(&self) -> Vec<Wanted> {
        let missing: BTreeSet<&Hash> = self.files.values().filter(|f| !f.whole).flat_map(|f| &f.recs).collect();
        let mut recs: Vec<(&Hash, &Rec)> = missing.into_iter().filter_map(|h| Some((h, self.recs.get(h).filter(|r| r.room)?))).collect();
        recs.sort_by_key(|(h, r)| (r.since, **h));
        let mut seen = BTreeSet::new();
        let files = recs.into_iter().flat_map(|(h, _)| self.of_record(h));
        files.filter(|w| self.files.get(&w.id).is_some_and(|f| !f.whole) && seen.insert(w.id.clone())).collect()
    }

    /// The files of record `rec`.
    pub(super) fn of_record(&self, rec: &Hash) -> Vec<Wanted> {
        let Some(r) = self.recs.get(rec) else { return Vec::new() };
        r.files.iter().filter_map(|id| Some(Wanted { id: id.clone(), key: r.key, name: self.files.get(id)?.name.clone() })).collect()
    }

    /// The file that travels as `series`, and whether it is whole here.
    pub(super) fn of_series(&self, series: MessageId) -> Option<(Wanted, bool)> {
        let (rec, id) = self.series.get(&series)?;
        let (key, f) = (self.recs.get(rec)?.key, self.files.get(id)?);
        Some((Wanted { id: id.clone(), key, name: f.name.clone() }, f.whole))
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
    pub(crate) fn restore_needs_files(&self) -> bool {
        fn any<B: Rules>(o: Option<&Open<B>>) -> bool {
            o.is_some_and(|o| o.shelf.has_files())
        }
        any(self.ext.open.as_deref()) || any(self.dip.ext.open.as_deref())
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
        for root in o.shelf.take_filed() {
            let e = o.shelf.root(&root);
            let named = e.into_iter().flat_map(|e| {
                let live = e.records().filter(|h| !h.inert);
                live.filter_map(|h| h.rec.attached(&e.group).map(|a| (h.hash, (a.key(), a.ids().collect()))))
            });
            let named = named.collect();
            book.note(root, named, clock);
        }
        book.tidy(clock);
        book.make_room(self.files_room(B::BOOK));
    }

    /// The same, and now and then a look at the disk.
    pub(super) fn ext_files_beat<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let due = |b: &&mut FileBook| b.looked_at.map_or(true, |at| clock.saturating_sub(at) >= super::SWEEP_SECS);
        let looked = o.files.as_mut().filter(due).map(|b| b.look(clock));
        self.ext_files_sync(o, clock);
        let Some(hurt) = looked else { return };
        o.touched.extend(hurt);
        // before that a record may still come that names one
        if let Some(book) = o.files.as_mut().filter(|_| o.shelf.meta.synced) {
            book.sweep();
        }
    }

    /// Whether every file of `recs` came in here.
    pub(super) fn ext_files_came<B: Rules>(&self, o: &Open<B>, recs: &[B::Rec]) -> Result<(), NotPut> {
        let group = |r: &B::Rec| o.shelf.root(&r.root()).map(|e| e.group.clone());
        for r in recs {
            let group = group(r).unwrap_or_default();
            let Some(a) = r.attached(&group) else { continue };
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
    /// ends it either way. `ours`: a member brings it.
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
            let book = o.files.as_mut().ok_or(NotPut::NotOpen)?;
            Ok((book.begin(group, ours, size, room, clock)?, book.blobs.clone()))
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
pub(super) fn whole_files<B: Rules>(o: &Open<B>) -> usize {
    o.files.as_ref().map_or(0, |b| b.files.values().filter(|f| f.whole).count())
}
