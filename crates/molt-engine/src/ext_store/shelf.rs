// SPDX-License-Identifier: GPL-3.0-or-later

//! What one book's store holds: records by root (the request), who pays for
//! their room, the tombstones, and the disk step owed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use molt_core::ext_store::record_hash_bytes;
use molt_net::ext_frames::{row_digest, Hash, RowDigest, SUMMARY_ROWS_MAX};
use molt_storage::ext_files::{ExtChange, ExtIndex, ExtLoaded};
use molt_storage::StorageError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::files::Attached;

/// Roots a store takes from peers.
pub(crate) const ROOTS_MAX: u64 = 12_000;
/// Bytes of record files.
pub(crate) const DISK_MAX: u64 = 512 * 1024 * 1024;
/// Bytes of record files per group (an API key).
pub(crate) const GROUP_MAX: u64 = 128 * 1024 * 1024;
/// Bytes of the index, well under [`molt_storage::ext_files::INDEX_CAP`].
pub(crate) const INDEX_MAX: u64 = 24 * 1024 * 1024;
/// Tombstones kept.
pub(crate) const TOMBS_MAX: usize = 10_000;
/// How long a tombstone stays.
pub(crate) const TOMB_SECS: u64 = 400 * 86_400;
/// What a root has paid in advance for a small record without a price of its own.
pub(crate) const MARK_COST: u64 = 480;
/// What an index entry costs beside its record.
pub(crate) const ENTRY_COST: u64 = 96;
/// The same for one with a file: its name in the list of files, its length.
const FILE_COST: u64 = 48;
/// What a root costs beside its owner, its group and its life.
const ROOT_COST: u64 = 132;

// a full store still fits one summary
#[allow(clippy::as_conversions)]
const _: () = assert!(ROOTS_MAX < SUMMARY_ROWS_MAX as u64);

/// A record type a store can hold. Arrival rules and the closing rule are
/// the book's driver's.
pub(crate) trait StoreRecord: Sized + Clone + Serialize + DeserializeOwned {
    /// What the book looks its records up by.
    type Index: Default;
    /// An inert record is held for the others too; else a summary leaves it
    /// out and no peer is sent it.
    const INERT_LISTED: bool = true;
    /// A root holds these records now; none: it is gone.
    fn index(_: &mut Self::Index, _: &Hash, _: &mut dyn Iterator<Item = &Self>) {}
    /// The canonical bytes and nothing else.
    fn read(bytes: &[u8]) -> Result<Self, String>;
    /// The canonical bytes.
    fn write(&self) -> Vec<u8>;
    /// The root it belongs to; its ids are checked by then.
    fn root(&self) -> Hash;
    /// Its place under the root; at most one record holds it. Records are
    /// served in this order.
    fn slot(&self) -> Slot;
    /// Whether it replaces `other` in the same slot: a total order.
    fn beats(&self, other: &Self) -> bool;
    /// What stays in memory when the record itself goes to its own file.
    fn stub(&self) -> Option<Self>;
    /// The seat that pays for it; `None`: the root's owner.
    fn payer(&self) -> Option<&str>;
    /// The account it is charged to in a root of `owner`.
    fn account(&self, owner: &str) -> String {
        self.payer().unwrap_or(owner).to_string()
    }
    /// What its root has paid for it in advance: no more than the root is
    /// charged for, or the index outgrows its count.
    fn prepaid(&self) -> u64;
    /// What it can add to the life of its root.
    fn beside(&self) -> u64 {
        0
    }
    /// Its files, if it has any; `group`: that of its root.
    fn attached<'a>(&'a self, _group: &'a str) -> Option<Attached<'a>> {
        None
    }
    /// When its seat made it, by that seat's clock.
    fn made_at(&self) -> Option<u64> {
        None
    }
    /// Its files come after it.
    fn comes_ahead(&self) -> bool {
        false
    }
    /// v0.2.1 cannot read it: that build starts an empty store at the first
    /// such record in its part of the index.
    fn is_later(&self) -> bool {
        false
    }
    /// The root without which v0.2.1 drops this one.
    fn rests_on(_: &Self::Index, _root: &Hash) -> Option<Hash> {
        None
    }
    /// Where its room comes from when `payer` pays.
    fn room(&self, _payer: &str) -> Room {
        Room::All
    }
    /// A client brings it in and may bring many: it goes out in turns by the
    /// root's group.
    fn is_a_clients(&self) -> bool {
        false
    }
    /// The seat that vouches with it for having the root in; its slot is
    /// that seat's.
    fn opener(&self) -> Option<&str>;
}

/// Which part of a store a record's room comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Room {
    /// All of it, in shares per payer.
    All,
    /// The part of the partners' mail: a payer is a partner, and none gets the
    /// room of another.
    Partner,
    /// The other part, but for a rest that texts leave free.
    Text,
    /// All of the other part.
    Vital,
    /// None is asked for, and nobody pays: a small one, and one per seat.
    Free,
}

/// Begins the name of a payer that is a partner; no seat's name has it.
pub(crate) const PARTNER: char = '\0';
/// The same of a seat's texts, apart from all else it pays for.
pub(crate) const TEXTS: char = '\u{1}';
/// The partners' part of every bound, and what texts of our own may take.
/// A quarter stays for what keeps a connection alive.
const PARTNERS_PART: (u64, u64) = (1, 2);
const TEXTS_PART: (u64, u64) = (1, 4);
/// The partners' part is shared by at least so many, so that one more partner
/// takes nothing from those that are here.
const PARTNERS_MIN: u64 = 16;

/// The book's state of a root.
pub(crate) trait RootLife: Default + Clone + Serialize + DeserializeOwned {
    /// It takes one of the places its openers have.
    fn counts(&self) -> bool;
    /// Since when it is here, unix seconds.
    fn since(&self) -> u64 {
        0
    }
    /// Who sent it took it back.
    fn is_taken_back(&self) -> bool {
        false
    }
    /// Its longest JSON, but for what its records pay.
    const LONGEST: u64;
}

impl RootLife for () {
    const LONGEST: u64 = 4;
    fn counts(&self) -> bool {
        false
    }
}

/// A record's place under its root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Slot(pub(crate) u8, pub(crate) String);

/// Hex to a hash; the callers have checked the shape.
pub(crate) fn hash_of(hex64: &str) -> Hash {
    let mut h = [0u8; 32];
    let _ = hex::decode_to_slice(hex64, &mut h);
    h
}

fn under<'a, V>(map: &'a BTreeMap<Hash, V>, half: &[u8; 16]) -> Option<(&'a Hash, &'a V)> {
    let mut from = [0u8; 32];
    from[..16].copy_from_slice(half);
    map.range(from..).next().filter(|(id, _)| id.starts_with(half))
}

pub(crate) fn len64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Whether nobody pays for `rec`, nor for the root it is alone in.
fn is_free<R: StoreRecord>(rec: &R) -> bool {
    rec.room("") == Room::Free
}

pub(crate) fn json_len<T: Serialize>(v: &T) -> u64 {
    serde_json::to_vec(v).map_or(u64::MAX / 4, |b| len64(b.len()))
}

/// One record as held.
#[derive(Clone)]
pub(crate) struct Held<R> {
    /// The record, or its stub when `file`.
    pub(crate) rec: R,
    /// Its hash.
    pub(crate) hash: Hash,
    /// It came after the end of its root: kept so that the stores agree,
    /// and nothing else.
    pub(crate) inert: bool,
    /// The bytes are in a file.
    file: bool,
    cost: Load,
}

impl<R> Held<R> {
    /// The bytes of its file.
    pub(crate) fn disk(&self) -> u64 {
        self.cost.disk
    }
}

/// What a seat uses of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Load {
    pub(crate) roots: u64,
    pub(crate) disk: u64,
    pub(crate) index: u64,
}

impl Load {
    fn plus(self, o: Self) -> Self {
        Self { roots: self.roots + o.roots, disk: self.disk + o.disk, index: self.index + o.index }
    }

    fn minus(self, o: Self) -> Self {
        Self {
            roots: self.roots.saturating_sub(o.roots),
            disk: self.disk.saturating_sub(o.disk),
            index: self.index.saturating_sub(o.index),
        }
    }
}

/// One root and all that belongs to it.
pub(crate) struct RootEntry<R, X> {
    /// The seat that brought it in and pays for it.
    pub(crate) owner: String,
    /// What its bytes count against beside the store (the API key).
    pub(crate) group: String,
    /// The book's own state of it.
    pub(crate) life: X,
    slots: BTreeMap<Slot, Held<R>>,
    digest: RowDigest,
    /// Paid by the owner for the root itself.
    base: Load,
    /// Its part of the index, until it changes.
    saved: Option<Arc<SavedPart>>,
}

/// One root as the index has it.
struct SavedPart {
    json: Vec<u8>,
    /// See [`StoreRecord::is_later`].
    later: bool,
    files: Vec<Hash>,
}

/// Record files by name.
type Files = BTreeMap<Hash, Arc<Vec<u8>>>;

/// A step of the disk, cheap to take: [`Self::build`] does the work and
/// needs nothing of the store.
pub(crate) struct Step {
    put: Files,
    gone: BTreeSet<Hash>,
    meta: Vec<u8>,
    /// With whether it lies in the later part.
    roots: Vec<(Arc<SavedPart>, bool)>,
    tombs: Arc<Vec<u8>>,
}

impl Step {
    /// One that lies in the later part for another's sake lies in both.
    fn of(&self, later: bool) -> impl Iterator<Item = &SavedPart> {
        self.roots.iter().filter(move |(r, in_later)| if later { *in_later } else { !r.later }).map(|(r, _)| &**r)
    }

    fn list(&self, later: bool) -> Vec<u8> {
        let mut out = vec![b'['];
        for (i, r) in self.of(later).enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&r.json);
        }
        out.push(b']');
        out
    }

    fn files(&self, later: bool) -> BTreeSet<String> {
        self.of(later).flat_map(|r| &r.files).map(hex::encode).collect()
    }

    /// The change of the files.
    pub(crate) fn build(self) -> ExtChange {
        // [`SavedBody`], from parts serialised before
        let mut body = format!("{{\"v\":{BODY_V},\"meta\":").into_bytes();
        body.extend_from_slice(&self.meta);
        body.extend_from_slice(b",\"roots\":");
        body.extend_from_slice(&self.list(false));
        body.extend_from_slice(b",\"tombs\":");
        body.extend_from_slice(&self.tombs);
        body.push(b'}');
        let later = if self.roots.iter().any(|(_, later)| *later) {
            let body = [format!("{{\"v\":{BODY_V},\"roots\":").as_bytes(), &self.list(true), b"}"].concat();
            ExtIndex { records: self.files(true), body }
        } else {
            ExtIndex::default()
        };
        ExtChange {
            put: self.put.iter().map(|(h, b)| (hex::encode(h), b.to_vec())).collect(),
            index: ExtIndex { records: self.files(false), body },
            later,
            drop: self.gone.iter().map(hex::encode).collect(),
        }
    }
}

fn json<T: Serialize>(v: &T) -> Result<Vec<u8>, StorageError> {
    serde_json::to_vec(v).map_err(|e| StorageError::Corrupt(e.to_string()))
}

impl<R, X> RootEntry<R, X> {
    /// Its records in serving order.
    pub(crate) fn records(&self) -> impl Iterator<Item = &Held<R>> {
        self.slots.values()
    }

    /// Its records as the others are told of them.
    pub(crate) fn listed(&self) -> impl Iterator<Item = &Held<R>>
    where
        R: StoreRecord,
    {
        self.slots.values().filter(|h| R::INERT_LISTED || !h.inert)
    }

    /// One of them v0.2.1 cannot read.
    pub(crate) fn is_later(&self) -> bool
    where
        R: StoreRecord,
    {
        self.records().any(|h| h.rec.is_later())
    }

    /// The record in `slot`.
    pub(crate) fn at(&self, slot: &Slot) -> Option<&Held<R>> {
        self.slots.get(slot)
    }

    /// The digest a summary lists.
    pub(crate) fn digest(&self) -> RowDigest {
        self.digest
    }

    fn redigest(&mut self)
    where
        R: StoreRecord,
    {
        self.digest = row_digest(&self.listed().map(|h| h.hash).collect());
    }
}

/// What stays of a deleted root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tomb<K> {
    pub(crate) id: String,
    pub(crate) owner: String,
    /// The group its bytes counted against.
    pub(crate) group: String,
    /// What a late retry is found by.
    pub(crate) retry: String,
    pub(crate) kind: K,
    pub(crate) closed_at: u64,
    pub(crate) deleted_at: u64,
}

/// What the store remembers beside its roots.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Meta {
    /// It holds what the others listed (design 3.8).
    pub(crate) synced: bool,
    /// The head when it became so; earlier signatures die above it.
    pub(crate) settle_above: u64,
    /// Until such a block: requests the others listed that never came, whose
    /// signatures this seat may have forgotten.
    pub(crate) given_up: BTreeSet<String>,
    /// There were more: any may be one.
    pub(crate) given_up_more: bool,
    /// Seats whose first listing is still to come.
    pub(crate) unheard: BTreeSet<String>,
    /// The last summary's number.
    pub(crate) gen: u64,
    /// The retention the last final settings gave.
    pub(crate) retention: Option<u32>,
    /// Roots whose end this seat signed, with the highest height it signed
    /// at; gone once that height is final.
    pub(crate) signed: BTreeMap<String, u64>,
    /// Until when this seat has read each mailbox; what it had by then is in
    /// the same index.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) read: BTreeMap<String, u64>,
    /// How long a bot's decisions have waited to become final, by proposal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) waited: BTreeMap<u64, super::consulate::Waited>,
    /// By proposal, how long a decision has stood here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) stood: BTreeMap<u64, Stood>,
    /// The DAO's key, and since when this seat has known it for the current
    /// one. Without it, as in an older or a lost store, that starts now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) key_since: Option<(String, u64)>,
    /// What this seat named of each reply of a bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) choices: Option<super::bots::Choices>,
    /// Files whose pieces from outside made up another content, by their name on
    /// the disk: how often, and until when they rest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) spoiled: BTreeMap<String, (u32, u64)>,
    /// By partner, the newest card of ours it said it has: our key, the number.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) known_cards: BTreeMap<String, (String, u32)>,
    /// The partners this seat told of a switch-off, and of which one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) off_said: Option<(u32, BTreeSet<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stood {
    /// The block that carries it.
    pub(crate) block: String,
    pub(crate) secs: u64,
}

#[derive(Serialize, Deserialize)]
struct SavedRecord<R> {
    hash: String,
    file: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inert: bool,
    rec: R,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "R: Serialize + DeserializeOwned, X: Serialize + DeserializeOwned")]
struct SavedRoot<R, X> {
    id: String,
    owner: String,
    group: String,
    reserve: u64,
    life: X,
    records: Vec<SavedRecord<R>>,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "R: Serialize + DeserializeOwned, X: Serialize + DeserializeOwned, K: Serialize + DeserializeOwned")]
struct SavedBody<R, X, K> {
    v: u32,
    meta: Meta,
    roots: Vec<SavedRoot<R, X>>,
    tombs: Vec<Tomb<K>>,
}

/// The roots with a record v0.2.1 cannot read, in an index it does not know.
#[derive(Serialize, Deserialize)]
#[serde(bound = "R: Serialize + DeserializeOwned, X: Serialize + DeserializeOwned")]
struct LaterBody<R, X> {
    v: u32,
    roots: Vec<SavedRoot<R, X>>,
}

const BODY_V: u32 = 1;

/// The contents. `X` is the book's state of a root, `K` why one closed.
pub(crate) struct Shelf<R: StoreRecord, X, K> {
    rid: String,
    pub(crate) meta: Meta,
    roots: BTreeMap<Hash, RootEntry<R, X>>,
    tombs: BTreeMap<Hash, Tomb<K>>,
    /// Every record hash held, and its root.
    names: BTreeMap<Hash, Hash>,
    by_seat: BTreeMap<String, Load>,
    by_group: BTreeMap<String, BTreeMap<String, u64>>,
    /// Roots that count, by group and an opener's slot.
    open: BTreeMap<(String, Slot), usize>,
    /// Record files owed to the disk.
    put: Files,
    gone: BTreeSet<Hash>,
    dirty: bool,
    /// The step on its way: what it writes and removes.
    flight: Option<(Files, BTreeSet<Hash>)>,
    index: R::Index,
    /// Roots with files, and those where that changed.
    filed: BTreeSet<Hash>,
    refiled: BTreeSet<Hash>,
    /// Records that may not be on the disk yet, by the step that puts them there.
    fresh: BTreeMap<Hash, u64>,
    /// Steps taken, and the last durable one.
    steps: u64,
    durable: u64,
    saved_tombs: Option<Arc<Vec<u8>>>,
}

#[cfg(test)]
thread_local! {
    /// Stores of this thread take whatever comes, for a measurement.
    pub(crate) static ROOMY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why a record finds no room.
pub(crate) type Full = &'static str;

impl<R, X, K> Shelf<R, X, K>
where
    R: StoreRecord,
    X: RootLife,
    K: Clone + Serialize + DeserializeOwned,
{
    /// An empty store, not caught up.
    pub(crate) fn new(rid: &str) -> Self {
        Self {
            rid: rid.to_string(),
            meta: Meta::default(),
            roots: BTreeMap::new(),
            tombs: BTreeMap::new(),
            names: BTreeMap::new(),
            by_seat: BTreeMap::new(),
            by_group: BTreeMap::new(),
            open: BTreeMap::new(),
            put: BTreeMap::new(),
            gone: BTreeSet::new(),
            dirty: false,
            flight: None,
            index: R::Index::default(),
            filed: BTreeSet::new(),
            refiled: BTreeSet::new(),
            fresh: BTreeMap::new(),
            steps: 0,
            durable: 0,
            saved_tombs: None,
        }
    }

    /// The store the indexes describe, no more than what v0.2.1 cannot read when
    /// the first is not there. A root whose file is `missing` is
    /// left out, and the store counts as not caught up.
    ///
    /// # Errors
    /// Not a body this build wrote.
    pub(crate) fn load(rid: &str, l: &ExtLoaded) -> Result<Self, String> {
        let mut s = Self::new(rid);
        let (mut roots, mut lost_later) = (Vec::new(), l.later_lost);
        let version = |v: u32| if v == BODY_V { Ok(()) } else { Err(format!("body version {v}")) };
        for later in &l.later {
            let body = serde_json::from_slice::<LaterBody<R, X>>(&later.body).map_err(|e| e.to_string());
            match body.and_then(|b| version(b.v).map(|()| b)) {
                Ok(body) => roots.extend(body.roots.into_iter().map(|r| (r, later))),
                // from a build after this one: the rest stays
                Err(error) => {
                    tracing::error!(%error, "ext_store=damaged, its later part starts empty");
                    (lost_later, s.dirty) = (true, true);
                    s.gone.extend(later.records.iter().map(|h| hash_of(h)));
                }
            }
        }
        if let Some(index) = &l.index {
            let body: SavedBody<R, X, K> = serde_json::from_slice(&index.body).map_err(|e| e.to_string())?;
            version(body.v)?;
            s.meta = body.meta;
            s.tombs = body.tombs.into_iter().map(|t| (hash_of(&t.id), t)).collect();
            roots.extend(body.roots.into_iter().map(|r| (r, index)));
        }
        s.meta.synced &= !lost_later;
        s.dirty |= l.later.len() > 1;
        for (root, index) in roots {
            let id = hash_of(&root.id);
            if s.tombs.contains_key(&id) {
                s.gone.extend(root.records.iter().filter(|r| r.file.is_some()).map(|r| hash_of(&r.hash)));
                s.dirty = true;
                continue;
            }
            let lost = |r: &SavedRecord<R>| r.file.is_some() && (l.missing.contains(&r.hash) || !index.records.contains(&r.hash));
            if root.records.iter().any(lost) {
                tracing::warn!(root = %root.id, "ext_root=lost");
                s.meta.synced = false;
                s.gone.extend(root.records.iter().filter(|r| r.file.is_some()).map(|r| hash_of(&r.hash)).filter(|h| !s.names.contains_key(h)));
                s.dirty = true;
                continue;
            }
            // v0.2.1 may have begun one anew that lies in the later part
            s.dirty |= s.roots.get(&id).is_some_and(RootEntry::is_later);
            if !s.roots.contains_key(&id) {
                let base = if root.records.iter().any(|r| is_free(&r.rec)) { Load::default() } else { Load { roots: 1, disk: 0, index: root.reserve } };
                s.pay(&root.owner, &root.group, base);
                s.roots.insert(id, RootEntry {
                    owner: root.owner,
                    group: root.group,
                    life: root.life,
                    slots: BTreeMap::new(),
                    digest: row_digest(&BTreeSet::new()),
                    base,
                    saved: None,
                });
            }
            for r in root.records {
                let held = s.roots.get(&id).and_then(|e| e.slots.get(&r.rec.slot()));
                if held.is_some_and(|h| !r.rec.beats(&h.rec)) {
                    if r.file.is_some() && !s.names.contains_key(&hash_of(&r.hash)) {
                        s.gone.insert(hash_of(&r.hash));
                    }
                    continue;
                }
                let cost = Self::cost(&r.rec, r.file);
                s.place(id, Held { hash: hash_of(&r.hash), inert: r.inert, file: r.file.is_some(), rec: r.rec, cost });
            }
        }
        s.gone.retain(|h| !s.names.contains_key(h));
        s.fresh.clear();
        Ok(s)
    }

    pub(crate) fn index(&self) -> &R::Index {
        &self.index
    }

    fn reindex(&mut self, id: &Hash) {
        let records = self.roots.get(id).into_iter().flat_map(|r| r.slots.values()).map(|h| &h.rec);
        R::index(&mut self.index, id, &mut { records });
        let files = self.roots.get(id).is_some_and(|r| r.slots.values().any(|h| h.rec.attached(&r.group).is_some()));
        let had = if files { !self.filed.insert(*id) } else { self.filed.remove(id) };
        if files || had {
            self.refiled.insert(*id);
        }
    }

    pub(super) fn has_refiled(&self) -> bool {
        !self.refiled.is_empty()
    }

    /// The roots whose files may be others than at the last call.
    pub(super) fn take_filed(&mut self) -> BTreeSet<Hash> {
        std::mem::take(&mut self.refiled)
    }

    /// The roots with files.
    pub(super) fn with_files(&self) -> impl Iterator<Item = &Hash> {
        self.filed.iter()
    }

    pub(crate) fn has_files(&self) -> bool {
        !self.filed.is_empty()
    }

    /// Whether this record is here and survives a crash.
    pub(crate) fn on_disk(&self, hash: &Hash) -> bool {
        self.names.contains_key(hash) && !self.fresh.contains_key(hash)
    }

    /// Whether this record is here and a crash now would lose it.
    pub(crate) fn is_fresh(&self, hash: &Hash) -> bool {
        self.fresh.contains_key(hash)
    }

    /// The hash `rec` is held and named under.
    pub(crate) fn name(&self, rec: &R) -> Hash {
        Sha256::digest(record_hash_bytes(&self.rid, &rec.write())).into()
    }

    pub(crate) fn root(&self, id: &Hash) -> Option<&RootEntry<R, X>> {
        self.roots.get(id)
    }

    /// Changes the book's state of a root; the change is owed to the disk.
    pub(crate) fn edit(&mut self, id: &Hash, f: impl FnOnce(&mut X)) {
        let Some(root) = self.roots.get_mut(id) else { return };
        let (before, was_back) = (root.life.counts(), root.life.is_taken_back());
        root.saved = None;
        f(&mut root.life);
        let after = root.life.counts();
        self.dirty = true;
        if was_back != root.life.is_taken_back() {
            self.refiled.extend(self.filed.get(id));
        }
        if before != after {
            self.tally(id, after);
        }
    }

    /// Counts a root for every seat that vouches for it, or no longer.
    fn tally(&mut self, id: &Hash, add: bool) {
        let Some(root) = self.roots.get(id) else { return };
        let slots: Vec<Slot> = root.records().filter(|h| h.rec.opener().is_some()).map(|h| h.rec.slot()).collect();
        let group = root.group.clone();
        for slot in slots {
            self.tally_one((group.clone(), slot), add);
        }
    }

    fn tally_one(&mut self, at: (String, Slot), add: bool) {
        let n = self.open.entry(at.clone()).or_default();
        *n = if add { *n + 1 } else { n.saturating_sub(1) };
        if *n == 0 {
            self.open.remove(&at);
        }
    }

    /// Roots of `group` that count for the seat of `slot`.
    pub(crate) fn open_of(&self, group: &str, slot: Slot) -> usize {
        self.open.get(&(group.to_string(), slot)).copied().unwrap_or(0)
    }

    pub(crate) fn roots(&self) -> impl Iterator<Item = (&Hash, &RootEntry<R, X>)> {
        self.roots.iter()
    }

    pub(crate) fn tomb(&self, id: &Hash) -> Option<&Tomb<K>> {
        self.tombs.get(id)
    }

    pub(crate) fn tombs(&self) -> impl Iterator<Item = &Tomb<K>> {
        self.tombs.values()
    }

    /// The root whose id starts with `half`.
    pub(crate) fn root_under(&self, half: &[u8; 16]) -> Option<&RootEntry<R, X>> {
        under(&self.roots, half).map(|(_, e)| e)
    }

    pub(crate) fn id_under(&self, half: &[u8; 16]) -> Option<Hash> {
        under(&self.roots, half).map(|(id, _)| *id)
    }

    pub(crate) fn tomb_under(&self, half: &[u8; 16]) -> Option<&Tomb<K>> {
        under(&self.tombs, half).map(|(_, t)| t)
    }

    /// The root of a held record, and the client it waits in line with.
    pub(crate) fn line_of(&self, hash: &Hash) -> Option<(Hash, Option<&str>)> {
        let id = self.names.get(hash)?;
        let root = self.roots.get(id)?;
        let held = root.records().find(|h| h.hash == *hash)?;
        Some((*id, held.rec.is_a_clients().then_some(root.group.as_str())))
    }

    /// Whether a record of this hash is here.
    pub(crate) fn holds(&self, hash: &Hash) -> bool {
        self.names.contains_key(hash)
    }

    /// What everything costs together.
    pub(crate) fn total(&self) -> Load {
        self.by_seat.values().fold(Load::default(), |a, b| a.plus(*b))
    }

    /// What `seat` pays for.
    #[cfg(test)]
    pub(crate) fn load_of(&self, seat: &str) -> Load {
        self.by_seat.get(seat).copied().unwrap_or_default()
    }

    /// The rows of a summary.
    pub(crate) fn rows(&self) -> BTreeMap<Hash, RowDigest> {
        self.roots.iter().filter(|(_, r)| R::INERT_LISTED || r.listed().next().is_some()).map(|(id, r)| (*id, r.digest)).collect()
    }

    /// The roots with a record v0.2.1 cannot read that came before `at`.
    pub(crate) fn later_before(&self, at: u64) -> BTreeSet<Hash> {
        self.roots.iter().filter(|(_, r)| r.is_later() && r.life.since() < at).map(|(id, _)| *id).collect()
    }

    fn cost(rec: &R, file: Option<u64>) -> Load {
        if is_free(rec) {
            return Load::default();
        }
        let index = json_len(rec) + ENTRY_COST + rec.beside();
        let index = if file.is_none() { index.saturating_sub(rec.prepaid()) } else { index + FILE_COST };
        Load { roots: 0, disk: file.unwrap_or(0), index }
    }

    fn cost_of(rec: &R) -> Load {
        match rec.stub() {
            Some(stub) => Self::cost(&stub, Some(len64(rec.write().len()))),
            None => Self::cost(rec, None),
        }
    }

    fn pay(&mut self, seat: &str, group: &str, add: Load) {
        if add == Load::default() {
            return;
        }
        let l = self.by_seat.entry(seat.to_string()).or_default();
        *l = l.plus(add);
        if add.disk > 0 {
            *self.by_group.entry(group.to_string()).or_default().entry(seat.to_string()).or_default() += add.disk;
        }
    }

    fn refund(&mut self, seat: &str, group: &str, less: Load) {
        if let Some(l) = self.by_seat.get_mut(seat) {
            *l = l.minus(less);
            if *l == Load::default() {
                self.by_seat.remove(seat);
            }
        }
        if let Some(g) = self.by_group.get_mut(group) {
            if let Some(d) = g.get_mut(seat) {
                *d = d.saturating_sub(less.disk);
                if *d == 0 {
                    g.remove(seat);
                }
            }
            if g.is_empty() {
                self.by_group.remove(group);
            }
        }
    }

    /// Whether `seat` may add `add`. A seat never holds more than what stays
    /// free, so k flooding seats leave 1/(k+1) of every bound to the rest.
    /// `local` keeps a tenth back: what this seat takes from a client, its
    /// peers must have room for.
    fn fits(&self, seat: &str, group: &str, add: Load, local: bool, room: Room) -> Result<(), Full> {
        #[cfg(test)]
        if ROOMY.get() {
            return Ok(());
        }
        if room == Room::Free {
            return Ok(());
        }
        if room != Room::All {
            return self.fits_part(seat, add, local, room);
        }
        let own = self.by_seat.get(seat).copied().unwrap_or_default();
        let all = self.total();
        let of_group = self.by_group.get(group);
        let group_own = of_group.and_then(|g| g.get(seat)).copied().unwrap_or(0);
        let group_all = of_group.map_or(0, |g| g.values().sum());
        for (what, cap, own, all, add) in [
            ("requests", ROOTS_MAX, own.roots, all.roots, add.roots),
            ("disk", DISK_MAX, own.disk, all.disk, add.disk),
            ("index", INDEX_MAX, own.index, all.index, add.index),
            ("key", GROUP_MAX, group_own, group_all, add.disk),
        ] {
            let cap = if local { cap - cap / 10 } else { cap };
            if add > 0 && own + add > cap.saturating_sub(all + add) {
                return Err(what);
            }
        }
        Ok(())
    }

    /// The same for a book with partners. Theirs are fixed shares; what the
    /// seats bring in follows the rule above within its part.
    fn fits_part(&self, payer: &str, add: Load, local: bool, room: Room) -> Result<(), Full> {
        if room == Room::Text {
            self.fits_among(payer, add, local, TEXTS_PART, |p| p.starts_with(TEXTS), None)?;
        }
        let (num, den) = PARTNERS_PART;
        if room == Room::Partner {
            return self.fits_among(payer, add, local, (num, den), |p| p.starts_with(PARTNER), Some(PARTNERS_MIN));
        }
        self.fits_among(payer, add, local, (den - num, den), |p| !p.starts_with(PARTNER), None)
    }

    /// `part` of each bound is for the payers of `among`: in fixed shares for
    /// at least so many of them, or none holds more than it leaves free.
    fn fits_among(&self, payer: &str, add: Load, local: bool, part: (u64, u64), among: impl Fn(&str) -> bool, shares: Option<u64>) -> Result<(), Full> {
        let own = self.by_seat.get(payer).copied().unwrap_or_default();
        let held = self.by_seat.iter().filter(|(p, _)| among(p));
        let (all, payers) = held.fold((Load::default(), 0), |(l, n), (_, x)| (l.plus(*x), n + 1));
        let payers = payers + u64::from(own == Load::default());
        for (what, cap, own, all, add) in [
            ("requests", ROOTS_MAX, own.roots, all.roots, add.roots),
            ("disk", DISK_MAX, own.disk, all.disk, add.disk),
            ("index", INDEX_MAX, own.index, all.index, add.index),
        ] {
            let cap = cap / part.1 * part.0;
            let cap = if local { cap - cap / 10 } else { cap };
            let left = cap.saturating_sub(all + add);
            let over = shares.map_or(own + add > left, |n| all + add > cap || own + add > cap / payers.max(n));
            if add > 0 && over {
                return Err(what);
            }
        }
        Ok(())
    }

    fn place(&mut self, id: Hash, held: Held<R>) {
        let Some(root) = self.roots.get_mut(&id) else { return };
        let (slot, hash) = (held.rec.slot(), held.hash);
        let payer = held.rec.account(&root.owner);
        let group = root.group.clone();
        self.names.insert(held.hash, id);
        let cost = held.cost;
        let vouches = held.rec.opener().is_some() && root.life.counts();
        let old = root.slots.insert(slot.clone(), held);
        root.redigest();
        root.saved = None;
        if vouches && old.is_none() {
            self.tally_one((group.clone(), slot), true);
        }
        self.pay(&payer, &group, cost);
        if let Some(old) = old {
            self.forget(&old, &id);
        }
        self.dirty = true;
        self.fresh.insert(hash, self.stamp());
        self.reindex(&id);
    }

    /// Gives a record's room back; its slot is taken already.
    fn forget(&mut self, old: &Held<R>, id: &Hash) {
        let Some(root) = self.roots.get(id) else { return };
        let (payer, group) = (old.rec.account(&root.owner), root.group.clone());
        self.names.remove(&old.hash);
        self.fresh.remove(&old.hash);
        self.refund(&payer, &group, old.cost);
        if old.file && self.put.remove(&old.hash).is_none() {
            self.gone.insert(old.hash);
        }
    }

    /// [`Self::open_paid`] with a flat price for so many small records.
    #[cfg(test)]
    pub(crate) fn open_root(&mut self, rec: R, owner: &str, group: &str, seats: usize, local: bool) -> Result<Hash, Full> {
        self.open_paid(rec, owner, group, MARK_COST * len64(seats), local)
    }

    /// Opens a root for `owner` with its first record. `small`: what the small
    /// records it pays for may cost together.
    ///
    /// # Errors
    /// No room for it.
    pub(crate) fn open_paid(&mut self, rec: R, owner: &str, group: &str, small: u64, local: bool) -> Result<Hash, Full> {
        let id = rec.root();
        let own = ROOT_COST + json_len(&owner) + json_len(&group) + X::LONGEST;
        let base = if is_free(&rec) { Load::default() } else { Load { roots: 1, disk: 0, index: own + small } };
        self.fits(owner, group, base.plus(Self::cost_of(&rec)), local, rec.room(owner))?;
        self.pay(owner, group, base);
        self.roots.insert(id, RootEntry {
            owner: owner.to_string(),
            group: group.to_string(),
            life: X::default(),
            slots: BTreeMap::new(),
            digest: row_digest(&BTreeSet::new()),
            base,
            saved: None,
        });
        self.hold(rec);
        Ok(id)
    }

    /// Puts a record in its slot of a root that is here, replacing what it
    /// beats; the caller has compared them.
    ///
    /// # Errors
    /// No room for it.
    pub(crate) fn put(&mut self, rec: R, local: bool) -> Result<(), Full> {
        let id = rec.root();
        let Some(root) = self.roots.get(&id) else { return Err("root") };
        let payer = rec.account(&root.owner);
        let freed = root.at(&rec.slot()).filter(|h| h.rec.payer() == rec.payer()).map(|h| h.cost).unwrap_or_default();
        self.fits(&payer, &root.group, Self::cost_of(&rec).minus(freed), local, rec.room(&payer))?;
        self.hold(rec);
        Ok(())
    }

    fn hold(&mut self, rec: R) {
        let (id, hash, cost) = (rec.root(), self.name(&rec), Self::cost_of(&rec));
        let stub = rec.stub();
        if stub.is_some() {
            self.gone.remove(&hash);
            self.put.insert(hash, Arc::new(rec.write()));
        }
        let inert = self.roots.get(&id).and_then(|r| r.at(&rec.slot())).is_some_and(|h| h.inert);
        self.place(id, Held { hash, inert, file: stub.is_some(), rec: stub.unwrap_or(rec), cost });
    }

    /// Takes one record out of its root.
    pub(crate) fn take_out(&mut self, id: &Hash, slot: &Slot) {
        let Some(root) = self.roots.get_mut(id) else { return };
        let Some(old) = root.slots.remove(slot) else { return };
        root.redigest();
        root.saved = None;
        self.dirty = true;
        self.forget(&old, id);
        self.reindex(id);
    }

    /// Says which records of a root are inert.
    pub(crate) fn set_inert(&mut self, id: &Hash, inert: impl Fn(&R, bool) -> bool) {
        let Some(root) = self.roots.get_mut(id) else { return };
        for h in root.slots.values_mut() {
            let now = inert(&h.rec, h.inert);
            if now != h.inert {
                (h.inert, root.saved, self.dirty) = (now, None, true);
                self.refiled.extend(self.filed.get(id));
            }
        }
        if root.saved.is_none() {
            root.redigest();
        }
    }

    /// Removes a root without a trace: what refuses it here must refuse it
    /// again.
    pub(crate) fn discard(&mut self, id: &Hash) {
        if self.roots.get(id).is_some_and(|r| r.life.counts()) {
            self.tally(id, false);
        }
        let Some(root) = self.roots.get_mut(id) else { return };
        let slots = std::mem::take(&mut root.slots);
        for held in slots.values() {
            self.forget(held, id);
        }
        if let Some(root) = self.roots.remove(id) {
            self.refund(&root.owner, &root.group, root.base);
        }
        self.reindex(id);
        self.dirty = true;
    }

    /// Removes a root and leaves its tombstone.
    pub(crate) fn bury(&mut self, id: &Hash, tomb: Tomb<K>) {
        if !self.roots.contains_key(id) {
            return;
        }
        self.discard(id);
        self.tombs.insert(*id, tomb);
        self.saved_tombs = None;
        while self.tombs.len() > TOMBS_MAX {
            self.drop_tomb();
        }
    }

    /// Takes a tombstone away: what it stood for is back.
    pub(crate) fn unbury(&mut self, id: &Hash) {
        if self.tombs.remove(id).is_some() {
            (self.saved_tombs, self.dirty) = (None, true);
        }
    }

    /// The oldest tombstone of the seat with most: a flood displaces its own.
    fn drop_tomb(&mut self) {
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for t in self.tombs.values() {
            *count.entry(&t.owner).or_default() += 1;
        }
        let Some(most) = count.into_iter().max_by_key(|(_, n)| *n).map(|(s, _)| s.to_string()) else { return };
        let oldest = self.tombs.iter().filter(|(_, t)| t.owner == most).min_by_key(|(_, t)| t.deleted_at).map(|(id, _)| *id);
        if let Some(id) = oldest {
            self.tombs.remove(&id);
        }
    }

    /// Drops the tombstones past their time.
    pub(crate) fn expire_tombs(&mut self, now: u64) {
        let before = self.tombs.len();
        self.tombs.retain(|_, t| now.saturating_sub(t.deleted_at) < TOMB_SECS);
        if self.tombs.len() != before {
            (self.saved_tombs, self.dirty) = (None, true);
        }
    }

    /// Something is owed to the disk.
    pub(crate) fn dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn touch(&mut self) {
        self.dirty = true;
    }

    /// Bytes of record files owed to the disk.
    pub(crate) fn owed(&self) -> usize {
        self.put.values().map(|b| b.len()).sum()
    }

    /// The step after which what is here now is durable.
    pub(crate) fn stamp(&self) -> u64 {
        self.steps + u64::from(self.dirty)
    }

    pub(crate) fn is_durable(&self, stamp: u64) -> bool {
        stamp <= self.durable
    }

    /// Takes the step that makes the disk match; one at a time, until
    /// [`Self::stepped`]. Only what changed is serialised.
    ///
    /// # Errors
    /// It does not serialise.
    pub(crate) fn step(&mut self) -> Result<Step, StorageError> {
        let mut roots = Vec::with_capacity(self.roots.len());
        for (id, r) in &mut self.roots {
            if r.saved.is_none() {
                let root = SavedRoot {
                    id: hex::encode(id),
                    owner: r.owner.clone(),
                    group: r.group.clone(),
                    reserve: r.base.index,
                    life: r.life.clone(),
                    records: r
                        .records()
                        .map(|h| SavedRecord {
                            hash: hex::encode(h.hash),
                            file: h.file.then_some(h.cost.disk),
                            inert: h.inert,
                            rec: h.rec.clone(),
                        })
                        .collect(),
                };
                let files = r.records().filter(|h| h.file).map(|h| h.hash).collect();
                let later = r.is_later();
                r.saved = Some(Arc::new(SavedPart { json: json(&root)?, later, files }));
            }
        }
        for (id, r) in &self.roots {
            let Some(part) = r.saved.clone() else { continue };
            // v0.2.1 needs to see it, and may drop it
            let on = || R::rests_on(&self.index, id).and_then(|on| self.roots.get(&on)?.saved.as_ref());
            let later = part.later || part.files.is_empty() && on().is_some_and(|p| p.later);
            roots.push((part, later));
        }
        let tombs = match self.saved_tombs.clone() {
            Some(t) => t,
            None => Arc::new(json(&self.tombs.values().collect::<Vec<_>>())?),
        };
        self.saved_tombs = Some(tombs.clone());
        let meta = json(&self.meta)?;
        let (put, gone) = (std::mem::take(&mut self.put), std::mem::take(&mut self.gone));
        self.flight = Some((put.clone(), gone.clone()));
        self.steps += 1;
        self.dirty = false;
        Ok(Step { put, gone, meta, roots, tombs })
    }

    /// The step taken last is durable, or is owed again.
    pub(crate) fn stepped(&mut self, durable: bool) {
        let Some((put, gone)) = self.flight.take() else { return };
        if durable {
            self.durable = self.steps;
            self.fresh.retain(|_, step| *step > self.steps);
            return;
        }
        self.dirty = true;
        for (hash, bytes) in put {
            if self.names.contains_key(&hash) {
                self.put.entry(hash).or_insert(bytes);
            } else {
                // some of it may be on the disk
                self.gone.insert(hash);
            }
        }
        self.gone.extend(gone.into_iter().filter(|h| !self.names.contains_key(h)));
    }

    /// A held record's bytes, when they are in memory; `Err` = in its file.
    pub(crate) fn bytes(&self, hash: &Hash) -> Option<Result<Vec<u8>, ()>> {
        let root = self.roots.get(self.names.get(hash)?)?;
        let held = root.records().find(|h| h.hash == *hash)?;
        if !held.file {
            return Some(Ok(held.rec.write()));
        }
        let owed = self.put.get(hash).or_else(|| self.flight.as_ref()?.0.get(hash));
        Some(owed.map(|b| b.to_vec()).ok_or(()))
    }

    /// The meters counted afresh.
    #[cfg(test)]
    pub(crate) fn recount(&self) -> (BTreeMap<String, Load>, usize) {
        let mut out: BTreeMap<String, Load> = BTreeMap::new();
        for r in self.roots.values() {
            let l = out.entry(r.owner.clone()).or_default();
            *l = l.plus(r.base);
            for h in r.records() {
                let l = out.entry(h.rec.account(&r.owner)).or_default();
                *l = l.plus(h.cost);
            }
        }
        out.retain(|_, l| *l != Load::default());
        (out, self.roots.values().map(|r| r.slots.len()).sum())
    }

    /// The counter, and counted afresh.
    #[cfg(test)]
    pub(crate) fn open_counts(&self) -> [BTreeMap<(String, Slot), usize>; 2] {
        let mut out = BTreeMap::new();
        for r in self.roots.values().filter(|r| r.life.counts()) {
            for h in r.records().filter(|h| h.rec.opener().is_some()) {
                *out.entry((r.group.clone(), h.rec.slot())).or_default() += 1;
            }
        }
        [self.open.clone(), out]
    }

    /// The meters as kept.
    #[cfg(test)]
    pub(crate) fn meters(&self) -> (BTreeMap<String, Load>, usize) {
        (self.by_seat.clone(), self.names.len())
    }
}
