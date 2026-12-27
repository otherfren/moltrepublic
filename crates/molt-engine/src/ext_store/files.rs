// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a store's records (`docs_archive/consulate/external_files.md`): which are
//! needed, which are whole on this disk, and the room they take. A record holds
//! all of its files or counts as not held.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use molt_core::ext_store::{clean_file_name, files_bytes, sha256_hex, Book, ExtFile, ExtText, FileState, FileView, EXT_FILES_CAP};
use molt_core::check::file_text_id;
use molt_core::MessageId;
use molt_daokey::seal::MAX_PIECES;
use molt_net::ext_frames::Hash;
use molt_net::file_plane::{ext_files_key, Manifest};
use molt_storage::ext_blobs::{blob_disk_len, BlobFound, BlobReader, ExtBlobs, Lease, StagedBlob, BLOB_PIECE};
use tokio::sync::oneshot;

use super::bots::texts::text_of;
use super::bots::Bots;
use super::carry::{Carry, PIECE_SECS, STALL_SECS};
use super::landing::Mail;
use super::shelf::{hash_of, len64, RootEntry, StoreRecord, RootLife as _};
use super::{Consulate, NotPut, Open, Rules};
use crate::diplomacy::{Diplomacy, PIECES_EVERY};
use crate::State;

/// How long a file that came in waits for the record that names it.
pub(crate) const STAGED_SECS: u64 = 3_600;
/// Of the room one key or partner gets one part in so many, and what members
/// attach for it as much again.
const PER_GROUP: u64 = 4;
/// Files from outside that no record names get one part of the room in so many,
/// and those of one key or partner one part of its own.
const UNNAMED: u64 = 4;
const UNNAMED_PER_GROUP: u64 = 8;
/// Files that come in at once, per key or partner and direction.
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
pub(crate) fn off_actor<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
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

    pub(super) fn scope(group: &str, ours: bool) -> String {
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
    /// When a piece of it last came.
    moved: Option<u64>,
    /// It became whole after the look that is under way began.
    fresh: bool,
    /// The other seats had it from here, or have it themselves.
    handed: bool,
    /// When all of it was last read and right.
    checked: Option<u64>,
}

impl One {
    fn new(name: String, whole: bool) -> Self {
        Self { name, recs: BTreeSet::new(), staged: None, whole, held: 0, moved: None, fresh: false, handed: whole, checked: None }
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
    /// Whose place on the disk it takes now.
    settles: Option<FileId>,
    /// Over what files without a record may take: only one that is here
    /// already passes.
    provisional: bool,
}

/// Files that are to go, by name. Another thread removes them, and none that
/// is wanted again meanwhile.
#[derive(Clone, Default)]
pub(super) struct Leaving(Arc<Mutex<BTreeSet<String>>>);

impl Leaving {
    pub(super) fn names(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn stays(&self, name: &str) {
        self.names().remove(name);
    }

    pub(super) fn remove(&self, blobs: &ExtBlobs) {
        loop {
            let mut names = self.names();
            let Some(name) = names.pop_first() else { return };
            // under the lock: whoever wants the name waits for this one file
            if let Err(e) = blobs.remove(&name) {
                // the next look finds it again
                tracing::warn!(error = %e, "store_file=left");
            }
        }
    }
}

/// A whole file on the disk; opening it is not the actor's work.
pub(crate) struct BlobAt {
    blobs: ExtBlobs,
    name: String,
    sha256: String,
    size: u64,
}

impl BlobAt {
    pub(crate) fn new(blobs: &ExtBlobs, name: &str, sha256: &str, size: u64) -> Self {
        Self { blobs: blobs.clone(), name: name.to_string(), sha256: sha256.to_string(), size }
    }

    pub(crate) fn open(&self) -> std::io::Result<BlobReader> {
        self.blobs.read(&self.name, &self.sha256, self.size)
    }

    /// All of `f`, checked again: who took it in is not relied on.
    pub(crate) fn read_all(&self, f: &ExtFile) -> Option<Vec<u8>> {
        let (mut file, mut out) = (self.open().ok()?, Vec::new());
        for i in 0..molt_storage::ext_blobs::blob_pieces(f.size) {
            out.extend(file.piece(i).ok()?);
        }
        (sha256_hex(&out) == f.sha256).then_some(out)
    }
}

/// A file from outside that a record here names.
pub(crate) struct Outside {
    /// The check's name for its content.
    pub(crate) id: Hash,
    pub(crate) root: Hash,
    /// The text it opens after.
    pub(crate) text: Hash,
    pub(crate) file: ExtFile,
    /// Once it is whole here.
    pub(crate) at: Option<BlobAt>,
}

/// The names the check has for the files from outside that `e` brought.
pub(crate) fn outside_ids<B: Rules>(e: &RootEntry<B::Rec, B::Life>) -> impl Iterator<Item = (Book, Hash)> + '_ {
    let theirs = e.records().filter_map(|h| h.rec.attached(&e.group).filter(|a| !a.ours));
    theirs.flat_map(|a| a.files).map(|f| (B::BOOK, hash_of(&file_text_id(B::BOOK, &f.sha256))))
}

/// What becomes of a file that came in.
pub(crate) enum Placed {
    /// It was here already.
    Here(FileId),
    /// Its writer is to keep it under this scope, and say so.
    At(String),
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
    /// Groups that name the same bytes share one file on the disk; each pays.
    shared: bool,
    files: BTreeMap<FileId, One>,
    /// Who shares a file, by its name.
    by_name: BTreeMap<String, BTreeSet<FileId>>,
    recs: BTreeMap<Hash, Rec>,
    by_root: BTreeMap<Hash, BTreeSet<Hash>>,
    uploads: BTreeMap<u64, Upload>,
    next: u64,
    leaving: Leaving,
    /// The disk as last looked at.
    found: Found,
    looked_at: Option<u64>,
    /// The clock at the last beat.
    clock: u64,
    looking: Option<oneshot::Receiver<std::io::Result<Found>>>,
    /// The files read now, and what came of each; `None`: the disk failed.
    checking: Option<(Vec<FileId>, oneshot::Receiver<Checked>)>,
    /// On the disk, and no record names them.
    orphans: Vec<String>,
    /// Series nobody is to have any more.
    ended: Vec<MessageId>,
    /// Roots whose files another group's file completed.
    completed: BTreeSet<Hash>,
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
            shared: false,
            files: BTreeMap::new(),
            by_name: BTreeMap::new(),
            recs: BTreeMap::new(),
            by_root: BTreeMap::new(),
            uploads: BTreeMap::new(),
            next: 0,
            leaving: Leaving::default(),
            found: BTreeMap::new(),
            looked_at: None,
            clock: 0,
            looking: None,
            checking: None,
            orphans: Vec::new(),
            ended: Vec::new(),
            completed: BTreeSet::new(),
            retry: false,
            room: Room::default(),
            series: BTreeMap::new(),
            carry: Carry::default(),
            mail: Mail::default(),
        }
    }

    /// The same, where one file on the disk serves every group that names it.
    pub(super) fn sharing(blobs: ExtBlobs) -> Self {
        Self { shared: true, ..Self::new(blobs) }
    }

    fn scope(&self, id: &FileId) -> String {
        FileId::scope(if self.shared { "" } else { &id.group }, id.ours)
    }

    pub(super) fn name(&self, id: &FileId) -> String {
        if self.shared { self.blobs.name(&self.scope(id), &id.sha256, id.size) } else { id.name(&self.blobs) }
    }

    /// `id` and whoever shares its file.
    fn sharers(&self, id: &FileId) -> Vec<FileId> {
        self.by_name.get(&self.name(id)).into_iter().flatten().cloned().collect()
    }

    /// Adds an entry for `id` where there is none.
    fn enter(&mut self, id: &FileId) {
        if !self.files.contains_key(id) {
            let one = self.one(id);
            self.leaving.stays(&one.name);
            self.by_name.entry(one.name.clone()).or_default().insert(id.clone());
            self.files.insert(id.clone(), one);
        }
    }

    /// Its file's name, where nobody else shares it.
    fn leave(&mut self, id: &FileId) -> Option<String> {
        let name = self.files.remove(id)?.name;
        let ids = self.by_name.get_mut(&name)?;
        ids.remove(id);
        ids.is_empty().then(|| self.by_name.remove(&name)).map(|_| name)
    }

    /// The file of `id` was just written: it is here for all who share it.
    /// The roots of those who missed it.
    fn came(&mut self, id: &FileId, now: u64) -> BTreeSet<Hash> {
        let mut roots = BTreeSet::new();
        for id in self.sharers(id) {
            let Some(f) = self.files.get_mut(&id) else { continue };
            let missed = !f.whole;
            f.came(now);
            if missed {
                roots.extend(self.roots_of(&id));
            }
        }
        roots
    }

    /// Whether every file of `a` is whole here.
    pub(crate) fn holds(&self, a: &Attached<'_>) -> bool {
        a.ids().all(|id| self.files.get(&id).is_some_and(|f| f.whole))
    }

    /// The bytes that are spoken for: all, and by direction and group.
    pub(crate) fn taken(&self) -> (u64, BTreeMap<(bool, &str), u64>) {
        let mut by: BTreeMap<(bool, &str), u64> = BTreeMap::new();
        for (id, _) in self.files.iter().filter(|(_, f)| self.is_paid(f)) {
            *by.entry((id.ours, &id.group)).or_default() += id.cost();
        }
        for u in self.uploads.values() {
            *by.entry((u.ours, &u.group)).or_default() += u.size.max(COST_MIN);
        }
        (by.values().sum(), by)
    }

    fn is_paid(&self, f: &One) -> bool {
        f.whole || f.staged.is_some() || f.recs.iter().any(|r| self.recs.get(r).is_some_and(|r| r.room))
    }

    /// Whether there is room for `size` bytes more from outside that no record
    /// names; one file of a group always is no reason to refuse.
    fn fits_unnamed(&self, group: &str, size: u64, room: Room) -> bool {
        let files = self.files.iter().filter(|(id, f)| !id.ours && f.recs.is_empty() && f.staged.is_some());
        let files = files.map(|(id, _)| (id.group.as_str(), id.cost()));
        let coming = self.uploads.values().filter(|u| !u.ours && !u.provisional).map(|u| (u.group.as_str(), u.size.max(COST_MIN)));
        let (mut all, mut own) = (size.max(COST_MIN), 0u64);
        for (g, n) in files.chain(coming) {
            all = all.saturating_add(n);
            own = own.saturating_add(if g == group { n } else { 0 });
        }
        let most = room.most / PER_GROUP / UNNAMED_PER_GROUP;
        all <= room.most / UNNAMED && (own == 0 || own.saturating_add(size.max(COST_MIN)) <= most)
    }

    fn fits(&self, ours: bool, group: &str, size: u64, room: Room) -> bool {
        let (all, by) = self.taken();
        let own = by.get(&(ours, group)).copied().unwrap_or_default();
        let size = size.max(COST_MIN);
        room.takes(all.saturating_add(size), own.saturating_add(size))
    }

    /// Room for a file that comes in; a tenth stays free, so that the other
    /// seats have room for what this one takes.
    fn begin(&mut self, group: &str, ours: bool, size: u64, room: Room, now: u64) -> Result<(u64, ExtBlobs), NotPut> {
        self.end_uploads(now);
        if self.uploads.values().filter(|u| u.ours == ours && u.group == group).count() >= UPLOADS_MAX {
            return Err(NotPut::Full("uploads"));
        }
        let provisional = !ours && !self.fits_unnamed(group, size, room);
        let another = || self.uploads.values().any(|u| u.provisional && u.group == group);
        if !self.fits(ours, group, size, Room { most: room.most - room.most / 10, ..room }) || (provisional && another()) {
            return Err(NotPut::Full("files"));
        }
        self.next += 1;
        let lease = Lease::default();
        let blobs = self.blobs.leased(&lease);
        let upload = Upload { group: group.to_string(), ours, size, until: now.saturating_add(STAGED_SECS), lease, settles: None, provisional };
        self.uploads.insert(self.next, upload);
        Ok((self.next, blobs))
    }

    /// The file of `ticket` is in, or will not come.
    fn staged(&mut self, ticket: u64, blob: Option<StagedBlob>, room: Room, now: u64) -> Result<FileId, NotPut> {
        let Some(blob) = blob else {
            self.give_up(ticket, now)?;
            return Err(NotPut::Refused("no file"));
        };
        let scope = match self.place(ticket, &blob, room, now)? {
            Placed::Here(id) => return Ok(id),
            Placed::At(scope) => scope,
        };
        if let Err(e) = blob.keep(&scope) {
            tracing::warn!(error = %e, "store_file=not_kept");
            self.give_up(ticket, now)?;
            return Err(NotPut::Disk);
        }
        self.kept(ticket, now)
    }

    /// Its room stays taken until its writer let go.
    fn give_up(&mut self, ticket: u64, now: u64) -> Result<(), NotPut> {
        self.under_way(ticket, now)?.until = now;
        self.end_uploads(now);
        Ok(())
    }

    fn under_way(&mut self, ticket: u64, now: u64) -> Result<&mut Upload, NotPut> {
        self.uploads.get_mut(&ticket).filter(|u| now < u.until).ok_or(NotPut::Refused("upload over"))
    }

    /// Where the file of `ticket` belongs, its bytes being here.
    fn place(&mut self, ticket: u64, blob: &StagedBlob, room: Room, now: u64) -> Result<Placed, NotPut> {
        let up = self.under_way(ticket, now)?;
        if up.settles.is_some() {
            return Err(NotPut::Refused("upload over"));
        }
        if blob.size > up.size {
            self.give_up(ticket, now)?;
            return Err(NotPut::Refused("no file"));
        }
        let provisional = up.provisional;
        let id = FileId { group: up.group.clone(), ours: up.ours, sha256: blob.sha256.clone(), size: blob.size };
        let scope = self.scope(&id);
        if self.is_here(&id) {
            self.uploads.remove(&ticket);
            self.retry = true;
            self.stage(&id, now);
            return Ok(Placed::Here(id));
        }
        if provisional && !self.fits_unnamed(&id.group, id.size, room) {
            self.give_up(ticket, now)?;
            return Err(NotPut::Full("files"));
        }
        self.leaving.stays(&self.name(&id));
        let up = self.under_way(ticket, now)?;
        (up.settles, up.provisional) = (Some(id), false);
        Ok(Placed::At(scope))
    }

    /// The file of `ticket` is in its place.
    fn kept(&mut self, ticket: u64, now: u64) -> Result<FileId, NotPut> {
        let id = self.under_way(ticket, now)?.settles.clone().ok_or(NotPut::Refused("no file"))?;
        self.uploads.remove(&ticket);
        self.retry = true;
        self.enter(&id);
        let roots = self.came(&id, now);
        self.completed.extend(roots);
        self.stage(&id, now);
        Ok(id)
    }

    /// Gives group `to` a claim on the file that was brought for `from`, as a
    /// record of `to` names it. `from` lets go of it unless another group may
    /// ask for it (`more`).
    fn hand_over(&mut self, from: &str, to: &str, file: &ExtFile, more: bool, room: Room, now: u64) -> Result<(), NotPut> {
        let (old, new) = (FileId::new(from, false, file), FileId::new(to, false, file));
        if !self.shared || !self.files.get(&old).is_some_and(|f| f.whole && f.staged.is_some_and(|until| now < until)) {
            return Ok(());
        }
        let goes = !more && self.files.get(&old).is_some_and(|f| f.recs.is_empty());
        if !self.files.get(&new).is_some_and(|f| self.is_paid(f)) {
            let (all, by) = self.taken();
            let own = by.get(&(false, to)).copied().unwrap_or_default();
            // its room goes along
            let all = if goes { all.saturating_sub(old.cost()) } else { all };
            if !room.takes(all.saturating_add(new.cost()), own.saturating_add(new.cost())) {
                return Err(NotPut::Full("files"));
            }
        }
        self.enter(&new);
        if let Some(f) = self.files.get_mut(&old).filter(|_| goes) {
            f.staged = Some(now);
        }
        self.retry = true;
        self.stage(&new, now);
        Ok(())
    }

    /// An entry for `id`, as whoever shares its file has it.
    fn one(&self, id: &FileId) -> One {
        let name = self.name(id);
        let sharers = self.sharers(id);
        match sharers.first().and_then(|x| self.files.get(x)) {
            Some(f) => {
                let handed = sharers.iter().any(|x| self.files.get(x).is_some_and(|f| f.handed));
                One { held: f.held, fresh: f.fresh, checked: f.checked, handed, ..One::new(name, f.whole) }
            }
            None => {
                let whole = self.was_found(&name, id);
                One::new(name, whole)
            }
        }
    }

    fn is_here(&self, id: &FileId) -> bool {
        self.files.get(id).is_some_and(|f| f.whole)
    }

    /// It waits for a record of its group, whatever others name it.
    fn stage(&mut self, id: &FileId, now: u64) {
        let named = self.sharers(id).iter().any(|x| self.files.get(x).is_some_and(|f| !f.recs.is_empty()));
        if let Some(f) = self.files.get_mut(id) {
            f.staged = Some(now.saturating_add(STAGED_SECS));
            f.handed &= named;
        }
    }

    /// Whether an upload takes the place of `id` now.
    fn settles(&self, id: &FileId) -> bool {
        self.uploads.values().any(|u| u.settles.as_ref() == Some(id))
    }

    /// The names of the files that are known here.
    fn names(&self) -> BTreeSet<String> {
        let settle = self.uploads.values().filter_map(|u| u.settles.as_ref()).map(|id| self.name(id));
        self.by_name.keys().cloned().chain(settle).collect()
    }

    /// Ends the uploads whose time is over; one is counted until its writer
    /// let go.
    fn end_uploads(&mut self, now: u64) {
        let before = self.uploads.len();
        let mut left = Vec::new();
        self.uploads.retain(|_, u| {
            let over = now >= u.until;
            if over {
                u.lease.end();
            }
            let stays = !over || u.lease.is_shared();
            if !stays {
                left.extend(u.settles.take());
            }
            stays
        });
        self.retry |= self.uploads.len() != before;
        left.retain(|id| !self.files.contains_key(id) && !self.settles(id));
        self.unlink(left.iter().map(|id| self.name(id)).collect());
    }

    /// Removes these files but those still in use.
    fn unlink(&mut self, mut names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        let settle: BTreeSet<String> = self.uploads.values().filter_map(|u| u.settles.as_ref()).map(|id| self.name(id)).collect();
        names.retain(|n| !self.by_name.contains_key(n) && !settle.contains(n));
        for name in &names {
            self.found.remove(name);
        }
        self.leaving.names().extend(names);
        let (leaving, blobs) = (self.leaving.clone(), self.blobs.clone());
        drop(off_actor(move || leaving.remove(&blobs)));
    }

    /// Whether the last look found `id` as `name` whole.
    fn was_found(&self, name: &str, id: &FileId) -> bool {
        self.found.get(name).is_some_and(|f| f.whole && f.disk == blob_disk_len(id.size))
    }

    /// Notes which files the records of `root` name now; `wall`: the time as
    /// the seats tell it.
    fn note(&mut self, root: Hash, now: BTreeMap<Hash, Named>, since: u64, wall: u64) {
        let before = self.by_root.remove(&root).unwrap_or_default();
        let mut loose = Vec::new();
        let stay: BTreeSet<&FileId> = now.values().flat_map(|n| &n.files).collect();
        for rec in before.iter().filter(|r| !now.contains_key(*r)) {
            let gone: Vec<MessageId> = self.series.iter().filter(|(_, (r, _))| r == rec).map(|(s, _)| *s).collect();
            loose.extend(gone);
            for id in self.recs.remove(rec).into_iter().flat_map(|r| r.files) {
                if let Some(f) = self.files.get_mut(&id) {
                    f.recs.remove(rec);
                    // with their records the others let go of it
                    f.handed &= !f.recs.is_empty() || stay.contains(&id);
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
                self.enter(id);
                if let Some(f) = self.files.get_mut(id) {
                    f.recs.insert(*rec);
                }
            }
            let from = named.at.unwrap_or(wall).min(wall);
            self.recs.insert(*rec, Rec { root, since, from, key: named.key, files: named.files.clone(), order: named.order.clone(), ahead: named.ahead, over: named.over, room: false });
            let travels = self.of_record(rec).into_iter().map(|w| (w.series(), (*rec, w.id)));
            self.series.extend(travels);
            self.retry = true;
        }
        // another record may name the same file under the same keys
        let named: Vec<(Hash, Wanted)> = now.keys().flat_map(|rec| self.of_record(rec).into_iter().map(move |w| (*rec, w))).collect();
        for (rec, w) in named {
            if loose.contains(&w.series()) {
                self.series.insert(w.series(), (rec, w.id));
            }
        }
        for series in loose {
            if self.series.get(&series).is_some_and(|(rec, _)| !self.recs.contains_key(rec)) {
                self.series.remove(&series);
                self.ended.push(series);
            }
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
        let mut by: BTreeMap<(bool, String), u64> = by.into_iter().map(|((ours, g), n)| ((ours, g.to_string()), n)).collect();
        for (_, hash) in open {
            let Some(r) = self.recs.get(&hash) else { continue };
            let more = r.files.iter().filter(|id| self.files.get(*id).is_some_and(|f| !self.is_paid(f)));
            let more = more.fold(0u64, |n, id| n.saturating_add(id.cost()));
            let own = by.entry(r.files.first().map(|id| (id.ours, id.group.clone())).unwrap_or_default()).or_default();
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

    /// Removes what no record names and nobody waits for; of a group that is not
    /// `welcome` nothing waits.
    fn tidy(&mut self, now: u64, welcome: impl Fn(&str) -> bool) {
        for u in self.uploads.values_mut().filter(|u| !welcome(&u.group)) {
            u.until = u.until.min(now);
        }
        self.end_uploads(now);
        for (_, f) in self.files.iter_mut().filter(|(id, f)| f.staged.is_some_and(|t| now >= t || !welcome(&id.group))) {
            f.staged = None;
            self.retry = true;
        }
        let over = self.files.iter().filter(|(id, f)| f.recs.is_empty() && f.staged.is_none() && !self.settles(id));
        let over: Vec<FileId> = over.map(|(id, _)| id.clone()).collect();
        self.retry |= !over.is_empty();
        let over: Vec<String> = over.iter().filter_map(|id| self.leave(id)).collect();
        self.unlink(over);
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
        for id in self.sharers(id) {
            if let Some(f) = self.files.get_mut(&id) {
                (f.whole, f.held, f.checked) = (false, 0, None);
            }
        }
        // what was paid because it was here
        self.retry = true;
    }

    pub(super) fn root_of(&self, rec: &Hash) -> Option<Hash> {
        self.recs.get(rec).map(|r| r.root)
    }

    /// The records that name `id`.
    pub(super) fn records_of(&self, id: &FileId) -> Vec<Hash> {
        self.files.get(id).into_iter().flat_map(|f| f.recs.iter().copied()).collect()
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
                hurt.extend(self.sharers(&id).iter().flat_map(|id| self.roots_of(id)));
            } else if let Some(f) = self.files.get_mut(&id) {
                f.checked = Some(now);
            }
        }
        hurt
    }

    /// Notes what the last look found and no record names.
    fn find_orphans(&mut self) {
        let known = self.names();
        self.orphans = self.found.keys().filter(|n| !known.contains(*n)).cloned().collect();
    }

    /// Removes some of them.
    fn sweep(&mut self) {
        if self.orphans.is_empty() {
            return;
        }
        let some = self.orphans.split_off(self.orphans.len().saturating_sub(SWEEP_FILES));
        self.unlink(some);
    }

    /// So many pieces of the file `name` are here. The roots it completes when
    /// it is `whole`.
    pub(crate) fn landed(&mut self, id: &FileId, held: u32, whole: bool, now: u64) -> BTreeSet<Hash> {
        for id in self.sharers(id) {
            if let Some(f) = self.files.get_mut(&id) {
                if held > f.held {
                    f.moved = Some(now);
                }
                f.held = held;
            }
        }
        if whole && self.files.get(id).is_some_and(|f| !f.whole) { self.came(id, now) } else { BTreeSet::new() }
    }

    /// The files of `rec` that are to go out from here: each once, whatever
    /// records name it. Who misses one asks.
    pub(super) fn hand_out(&mut self, rec: &Hash) -> Vec<Wanted> {
        if self.recs.get(rec).is_some_and(|r| r.over) {
            return Vec::new();
        }
        let files = self.of_record(rec);
        let mut first = |w: &Wanted| {
            let new = self.files.get(&w.id).is_some_and(|f| f.whole && !f.handed);
            if new {
                self.is_theirs(&w.id);
            }
            new
        };
        files.into_iter().filter(|w| first(w)).collect()
    }

    /// The series that may still go out unasked.
    fn on_their_way(&self) -> Vec<MessageId> {
        let goes = |rec: &Hash| self.recs.get(rec).is_some_and(|r| !r.over);
        self.series.iter().filter(|(_, (rec, _))| goes(rec)).map(|(s, _)| *s).collect()
    }

    /// The other seats have `id` themselves.
    pub(super) fn is_theirs(&mut self, id: &FileId) {
        for id in self.sharers(id) {
            if let Some(f) = self.files.get_mut(&id) {
                f.handed = true;
            }
        }
    }

    /// The files to fetch, those of the oldest record first.
    pub(crate) fn wanted(&self) -> Vec<Wanted> {
        let missing: BTreeSet<&Hash> = self.files.values().filter(|f| !f.whole).flat_map(|f| &f.recs).collect();
        let mut recs: Vec<(&Hash, &Rec)> = missing.into_iter().filter_map(|h| Some((h, self.recs.get(h).filter(|r| r.room && !r.over)?))).collect();
        recs.sort_by_key(|(h, r)| (r.since, **h));
        let mut seen = BTreeSet::new();
        let files = recs.into_iter().flat_map(|(h, _)| self.of_record(h));
        files.filter(|w| self.files.get(&w.id).is_some_and(|f| !f.whole) && !self.is_disproved(&w.id) && seen.insert(w.name.clone())).collect()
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

    pub(super) fn was_looked_at(&self) -> bool {
        self.looked_at.is_some()
    }

    /// A file of its hash is whole here, and has another size: there is none of
    /// this one.
    fn is_disproved(&self, id: &FileId) -> bool {
        let of = |size: u64| FileId { size, ..id.clone() };
        self.files.range(of(0)..=of(u64::MAX)).any(|(other, f)| f.whole && other.size != id.size)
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
        let known = self.mail.here(id).or_else(|| self.carry.here(id));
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

    /// About how long `id` still takes, and nothing of it while no piece comes.
    fn secs_left(&self, id: &FileId) -> Option<u64> {
        let f = self.files.get(id).filter(|f| !f.whole && self.is_paid(f))?;
        let left = u64::from(Manifest::piece_count_for(id.size).saturating_sub(f.held));
        let mailed = left.div_ceil(len64(MAX_PIECES)).saturating_mul(PIECES_EVERY.as_secs());
        Some(if self.is_mailed(id) { mailed } else { left.saturating_mul(PIECE_SECS) })
    }

    /// How `a`'s files stand here; `named`: with their names and types;
    /// `unsettled`: records came this book has not heard of.
    fn views(&self, a: &Attached<'_>, named: bool, unsettled: bool) -> Vec<FileView> {
        let ids: Vec<FileId> = a.files.iter().map(|f| FileId::new(a.group, a.ours, f)).collect();
        let last = ids.iter().filter_map(|id| self.files.get(id)?.moved).max();
        let comes = last.is_some_and(|at| self.clock.saturating_sub(at) < STALL_SECS);
        // one after the other
        let mut line = 0u64;
        let mut view = |f: &ExtFile| {
            let id = FileId::new(a.group, a.ours, f);
            let here = self.files.get(&id);
            let state = match here {
                Some(x) if x.whole => FileState::Here,
                Some(x) if self.is_paid(x) => FileState::UnderWay,
                // the room is shared out with the next beat
                _ if unsettled || self.retry => FileState::UnderWay,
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
                secs_left: self.secs_left(&id).map(|s| {
                    line = line.saturating_add(s);
                    line
                }).filter(|_| comes),
                check: None,
                check_id: None,
            }
        };
        a.files.iter().map(&mut view).collect()
    }

    /// The record under `root` came before its one file `w`.
    #[cfg(test)]
    pub(super) fn __ahead(&mut self, root: Hash, w: &Wanted) {
        let rec = Rec { root, since: 0, from: 0, key: w.key, files: [w.id.clone()].into(), order: vec![w.id.clone()], ahead: true, over: false, room: true };
        self.recs.insert(root, rec);
        self.by_root.insert(root, [root].into());
        self.enter(&w.id);
        if let Some(f) = self.files.get_mut(&w.id) {
            f.recs.insert(root);
        }
    }

    #[cfg(test)]
    pub(crate) fn __went(&self) -> &[u64] {
        &self.carry.went
    }

    #[cfg(test)]
    pub(super) fn __held(&self, id: &FileId) -> Option<u32> {
        self.files.get(id).map(|f| f.held)
    }

    /// Spoken for: all bytes and those of `group`.
    #[cfg(test)]
    pub(crate) fn taken_by(&self, group: &str) -> (u64, u64) {
        let (all, by) = self.taken();
        (all, [true, false].iter().filter_map(|ours| by.get(&(*ours, group))).sum())
    }
}

impl<B: Rules> Open<B> {
    /// Whether this seat holds `rec`, a record of `e`, with every file it names.
    pub(crate) fn is_whole(&self, e: &RootEntry<B::Rec, B::Life>, rec: &B::Rec) -> bool {
        rec.attached(&e.group).map_or(true, |a| self.files.as_ref().is_some_and(|f| f.holds(&a)))
    }

    /// The files that records here name, members' or from outside, with their
    /// roots.
    fn named_files(&self, ours: bool) -> impl Iterator<Item = (Hash, &B::Rec, &str, &ExtFile)> {
        let entries = self.shelf.with_files().filter_map(|root| Some((root, self.shelf.root(root)?)));
        let records = entries.flat_map(|(root, e)| e.records().map(move |h| (root, e, h)));
        let files = records.filter_map(move |(root, e, h)| Some((root, &h.rec, h.rec.attached(&e.group).filter(|a| a.ours == ours)?)));
        files.flat_map(|(root, rec, a)| a.files.iter().map(move |f| (*root, rec, a.group, f)))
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
        self.may_hold_files::<Consulate>() || self.may_hold_files::<Diplomacy>() || self.may_hold_files::<Bots>()
    }

    fn may_hold_files<B: Rules>(&self) -> bool {
        B::enabled(self) && B::runtime(self).open.as_ref().map_or(true, |o| o.shelf.has_files())
    }

    /// The room for the files of `book`; all stores share it.
    fn files_room(&self, book: Book) -> Room {
        let taken = |b: Book| match b {
            _ if b == book => 0,
            Book::Consulate => self.files_taken::<Consulate>(),
            Book::Diplomacy => self.files_taken::<Diplomacy>(),
            Book::Bots => self.files_taken::<Bots>(),
        };
        Room { most: self.session.settings.external_files_bytes, beside: Book::ALL.into_iter().map(taken).sum() }
    }

    fn files_taken<B: Rules>(&self) -> u64 {
        B::runtime(self).open.as_ref().and_then(|o| o.files.as_ref()).map_or(0, |f| f.taken().0)
    }

    /// The files of `rec`, a record of `e`, as this caller may see them;
    /// `open`: they are still checked.
    pub(crate) fn files_shown<B: Rules>(
        &self,
        o: &Open<B>,
        e: &RootEntry<B::Rec, B::Life>,
        rec: &B::Rec,
        withheld: bool,
        open: bool,
    ) -> Vec<FileView> {
        let Some((a, book)) = rec.attached(&e.group).zip(o.files.as_ref()) else { return Vec::new() };
        let mut views = book.views(&a, !withheld, o.shelf.has_refiled());
        if withheld {
            views.iter_mut().for_each(|v| v.sha256.clear());
        }
        if self.session.settings.consulate_check {
            for (v, f) in views.iter_mut().zip(a.files).filter(|(_, f)| !a.ours || self.is_also_from_outside(B::BOOK, f)) {
                // a member's is checked as long as the one from outside is
                let same = |x: &Outside| x.file.sha256 == f.sha256 && self.text_open(&(B::BOOK, x.text));
                let open = open || a.ours && self.outside_files(B::BOOK).iter().any(same);
                v.check = Some(self.file_state(B::BOOK, f, open));
                v.check_id = Some(file_text_id(B::BOOK, &f.sha256));
            }
        }
        views
    }

    /// The files from outside in `book`, by the name the check has for them.
    pub(crate) fn outside_files(&self, book: Book) -> Vec<Outside> {
        fn of<B: Rules>(o: Option<&Open<B>>, text: impl Fn(&B::Rec) -> Option<Hash>) -> Vec<Outside> {
            let Some((o, book)) = o.and_then(|o| Some((o, o.files.as_ref()?))) else { return Vec::new() };
            let at = |group: &str, f: &ExtFile| {
                let id = FileId::new(group, false, f);
                let one = book.files.get(&id).filter(|x| x.whole)?;
                Some(BlobAt::new(&book.blobs, &one.name, &f.sha256, f.size))
            };
            let file = |(root, rec, group, f): (Hash, &B::Rec, &str, &ExtFile)| Outside {
                id: hash_of(&file_text_id(B::BOOK, &f.sha256)),
                root,
                text: text(rec).unwrap_or(root),
                at: at(group, f),
                file: f.clone(),
            };
            o.named_files(false).map(file).collect()
        }
        match book {
            Book::Consulate => of(self.ext.open.as_deref(), |_| None),
            Book::Diplomacy => of(self.dip.ext.open.as_deref(), |_| None),
            Book::Bots => of(self.ext_bots.open.as_deref(), text_of),
        }
    }

    /// The files members put up in `book`, by the name the check would have.
    pub(crate) fn members_files(&self, book: Book) -> BTreeSet<Hash> {
        fn of<B: Rules>(o: Option<&Open<B>>) -> BTreeSet<Hash> {
            o.into_iter().flat_map(|o| o.named_files(true)).map(|(_, _, _, f)| hash_of(&file_text_id(B::BOOK, &f.sha256))).collect()
        }
        match book {
            Book::Consulate => of(self.ext.open.as_deref()),
            Book::Diplomacy => of(self.dip.ext.open.as_deref()),
            Book::Bots => of(self.ext_bots.open.as_deref()),
        }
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
        book.tidy(clock, |group| B::takes_from(self, group));
        book.make_room(self.files_room(B::BOOK));
        let ended = std::mem::take(&mut book.ended);
        if !ended.is_empty() {
            self.spawn_end_publish(ended);
        }
    }

    /// The same, and now and then a look at the disk.
    pub(super) fn ext_files_beat<B: Rules>(&self, o: &mut Open<B>, clock: u64) {
        let Some(book) = o.files.as_mut() else { return };
        book.clock = clock;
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
        o.touched.append(&mut book.completed);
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
    pub(crate) fn ext_file_staged<B: Rules>(&mut self, ticket: u64, blob: Option<StagedBlob>) -> Result<FileId, NotPut> {
        let (clock, room) = (self.ext_clock(), self.files_room(B::BOOK));
        self.with_files::<B, _>(|book| book.staged(ticket, blob, room, clock))
    }

    /// The first half of [`Self::ext_file_staged`], for who keeps the file off
    /// the actor; [`Self::ext_file_kept`] is the other.
    pub(crate) fn ext_file_place<B: Rules>(&mut self, ticket: u64, blob: &StagedBlob) -> Result<Placed, NotPut> {
        let (clock, room) = (self.ext_clock(), self.files_room(B::BOOK));
        self.with_files::<B, _>(|book| book.place(ticket, blob, room, clock))
    }

    pub(crate) fn ext_file_kept<B: Rules>(&mut self, ticket: u64) -> Result<FileId, NotPut> {
        let clock = self.ext_clock();
        self.with_files::<B, _>(|book| book.kept(ticket, clock))
    }

    /// Gives `to` a file that was brought for `from`; see
    /// [`FileBook::hand_over`].
    ///
    /// # Errors
    /// `to` has no room for it.
    pub(crate) fn ext_file_hand_over<B: Rules>(&mut self, from: &str, to: &str, file: &ExtFile, more: bool) -> Result<(), NotPut> {
        let (clock, room) = (self.ext_clock(), self.files_room(B::BOOK));
        self.with_files::<B, _>(|book| book.hand_over(from, to, file, more, room, clock))
    }

    fn with_files<B: Rules, T>(&mut self, f: impl FnOnce(&mut FileBook) -> Result<T, NotPut>) -> Result<T, NotPut> {
        let done = self.with_ext::<B, _>(|_, o| f(o.files.as_mut().ok_or(NotPut::NotOpen)?));
        done.unwrap_or(Err(NotPut::NotOpen))
    }

    /// File `sha256` of record `rec` under `root`, once it is whole here. Who
    /// may have it is the caller's to decide.
    pub(crate) fn ext_file_at<B: Rules>(&self, o: &Open<B>, root: &Hash, rec: &Hash, sha256: &str) -> Option<BlobAt> {
        let e = o.shelf.root(root)?;
        let a = e.records().find(|h| h.hash == *rec)?.rec.attached(&e.group)?;
        let (book, f) = (o.files.as_ref()?, a.files.iter().find(|f| f.sha256 == sha256)?);
        let id = FileId::new(a.group, a.ours, f);
        let one = book.files.get(&id).filter(|x| x.whole)?;
        Some(BlobAt::new(&book.blobs, &one.name, sha256, f.size))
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
