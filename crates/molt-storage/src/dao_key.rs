// SPDX-License-Identifier: GPL-3.0-or-later

//! This seat's shares of the DAO key, its unfinished key generations
//! (`molt_daokey::dkg`), opaque here, and what it signed with them: one digest
//! per reference, for as long as a share could sign a second one.
//!
//! The file lies beside the workspace folder, not in it: no export, backup or
//! trash copy can take it along, and a restore over the folder leaves it. Its
//! key needs this device's key and the workspace key, so a workspace sealed
//! by its phrase seals it too. It goes with the last copy of its workspace.
//!
//! A small mark in the workspace folder repeats the file's counter and its
//! newest final generation. It tells an older copy of the file, and a missing
//! one, from the right state. An older copy of both is not noticed.
//!
//! What was signed lies in the file of the shares, so it is never lost alone. A
//! share that came back with an older file signs only what that file names: the
//! rest it may have signed before, with another text.
//!
//! A run only moves on: a step names the one it replaces, by its digest, and
//! neither goes back a stage nor changes a fixed transcript.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use molt_core::{put_bytes, put_count};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    decrypt_state_file, encode_frame, hkdf32, read_capped, read_capped_open, remove_if_present, seal_blob, unseal_blob,
    write_atomic, OpenedWorkspace, StorageError, StorageHandle, WorkspaceLock,
};

type Digest = [u8; 32];

/// AAD segment marker of the mark.
pub(crate) const MARK_SEGMENT: u64 = u64::MAX - 18;
/// The mark's name in the workspace folder; never exported.
pub(crate) const MARK_FILE: &str = "dao_key_mark.state";
/// Prefix of the folder beside the workspace's.
pub(crate) const DIR_PREFIX: &str = ".dao-key-";

const FILE: &str = "shares.state";
/// Prefix of the damaged files of accepted losses, one number each, until the
/// next key is final.
const LOST_FILE: &str = "shares.lost";
const LOST_PART: &str = "shares.lost.part";
/// The most of them. The oldest stay: they may hold a final share.
const LOST_MAX: usize = 4;
const DOMAIN: &str = "molt-dao-key-store-v1";
const WHAT: &str = "DAO key store";
const FILE_TAG: &[u8] = b"molt-dao-key-slots-v1";
const MARK_TAG: &[u8] = b"molt-dao-key-mark-v1";

/// The longest step or share.
pub const SLOT_MAX: usize = 8 * 1024 * 1024;
/// The most runs held at once.
pub const SLOTS_MAX: usize = 8;
/// Ended runs remembered. Over it no new run starts, none is forgotten.
const ENDED_MAX: usize = 1024;
/// References remembered. Over it nothing new is signed, none is forgotten.
pub const PINS_MAX: usize = 65_536;
const PIN_LEN: usize = 68;
/// A slot without its step, at most.
const SLOT_HEAD: usize = 96;
const FILE_CAP: usize = SLOTS_MAX * (SLOT_MAX + SLOT_HEAD) + ENDED_MAX * 36 + PINS_MAX * PIN_LEN + 1024;

/// Secret bytes, wiped on drop and never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DaoSecret(Zeroizing<Vec<u8>>);

impl std::ops::Deref for DaoSecret {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for DaoSecret {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }
}

impl From<Zeroizing<Vec<u8>>> for DaoSecret {
    fn from(bytes: Zeroizing<Vec<u8>>) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for DaoSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DaoSecret({} bytes)", self.len())
    }
}

/// How far a run is; it never goes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaoStage {
    /// Round 1 is out.
    Dealing,
    /// The transcript is fixed, by its hash, and never another one.
    Fixed([u8; 32]),
    /// The share under this transcript is complete.
    Held([u8; 32]),
}

impl DaoStage {
    fn parts(self) -> (u8, Option<Digest>) {
        match self {
            Self::Dealing => (0, None),
            Self::Fixed(t) => (1, Some(t)),
            Self::Held(t) => (2, Some(t)),
        }
    }

    fn may_become(self, next: Self) -> bool {
        let ((a, old), (b, new)) = (self.parts(), next.parts());
        (b == a || b == a + 1) && (old.is_none() || old == new)
    }
}

/// What a [`OpenedWorkspace::put_dao_step`] names the step before it by.
#[must_use]
pub fn dao_step_digest(step: &[u8]) -> [u8; 32] {
    Sha256::digest(step).into()
}

/// What is held of one run.
#[derive(Clone, PartialEq, Eq)]
pub struct DaoSlot {
    /// The run's hash.
    pub run: Digest,
    /// The key generation it makes.
    pub generation: u32,
    /// The key is final: `bytes` is the share alone, without the seed.
    pub is_final: bool,
    /// How far the run is.
    pub stage: DaoStage,
    /// The last stored step, or the share.
    pub bytes: DaoSecret,
}

impl std::fmt::Debug for DaoSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DaoSlot(gen {}, final {})", self.generation, self.is_final)
    }
}

/// What this seat signed under a reference; it signs nothing else there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaoPin {
    /// The statement's reference.
    pub reference: Digest,
    /// The newest key generation that can sign it: a handover's is the new
    /// key's.
    pub generation: u32,
    /// The digest of the one text.
    pub digest: Digest,
}

/// Why the store cannot be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaoKeyLoss {
    /// The file does not read or authenticate.
    Damaged,
    /// The file is gone.
    Missing,
    /// The file is an older copy than the one last written.
    RolledBack,
}

/// The store as loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaoKeys {
    /// Every run held. Of a rolled-back file: what the old copy holds, which
    /// must not go on from a step before the transcript was fixed.
    pub slots: Vec<DaoSlot>,
    /// Runs that ended here and never start again, with their generation.
    pub ended: Vec<(Digest, u32)>,
    /// What was signed, by reference.
    pub pins: Vec<DaoPin>,
    /// Up to this generation nothing is signed that `pins` does not name.
    pub silent: u32,
    /// No run starts at or below this generation.
    pub floor: u32,
    /// `lost` ends with the first final key above it.
    pub lost_to: u32,
    /// Nothing can be stored until [`OpenedWorkspace::accept_dao_key_loss`].
    pub loss: Option<DaoKeyLoss>,
    /// A loss was accepted or a recovery settled, and no new key has become
    /// final since.
    pub lost: bool,
    /// The mark confirms the file. `false` after a restore over the
    /// workspace folder or a damaged mark, since an older file would pass, and
    /// until [`OpenedWorkspace::settle_dao_recovery`].
    pub confirmed: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Journal {
    count: u64,
    lost: bool,
    /// The file came back without its mark and nothing has settled that yet.
    pending: bool,
    /// The newest final generation: no run starts at or below it.
    floor: u32,
    /// The floor at the last loss, or the last key final before this device's
    /// first.
    silent: u32,
    /// Runs up to here may have ended unremembered: `lost` ends above it.
    lost_to: u32,
    /// Ended runs above the floor, with their generation.
    ended: Vec<(Digest, u32)>,
    /// By reference: the generation and the digest.
    pins: BTreeMap<Digest, (u32, Digest)>,
    slots: Vec<DaoSlot>,
}

fn bad(why: &str) -> StorageError {
    StorageError::Corrupt(format!("{WHAT}: {why}"))
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}

fn take_n<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    take(rest, N)?.try_into().ok()
}

fn take_u32(rest: &mut &[u8]) -> Option<u32> {
    take_n(rest).map(u32::from_le_bytes)
}

fn take_len(rest: &mut &[u8]) -> Option<usize> {
    usize::try_from(take_u32(rest)?).ok()
}

fn take_flag(rest: &mut &[u8]) -> Option<bool> {
    match take_n(rest)? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

fn take_tag(rest: &mut &[u8], tag: &[u8]) -> Option<()> {
    let n = take_len(rest)?;
    (take(rest, n)? == tag).then_some(())
}

impl Journal {
    fn encode(&self) -> Zeroizing<Vec<u8>> {
        // full size at once: growing would leave copies of the secrets
        let len = self.slots.iter().map(|s| s.bytes.len() + SLOT_HEAD).sum::<usize>() + self.ended.len() * 36 + self.pins.len() * PIN_LEN + 128;
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        put_bytes(&mut out, FILE_TAG);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.push(u8::from(self.lost));
        out.push(u8::from(self.pending));
        out.extend_from_slice(&self.floor.to_le_bytes());
        out.extend_from_slice(&self.silent.to_le_bytes());
        out.extend_from_slice(&self.lost_to.to_le_bytes());
        put_count(&mut out, self.ended.len());
        for (run, generation) in &self.ended {
            out.extend_from_slice(run);
            out.extend_from_slice(&generation.to_le_bytes());
        }
        put_count(&mut out, self.pins.len());
        for (reference, (generation, digest)) in &self.pins {
            out.extend_from_slice(reference);
            out.extend_from_slice(&generation.to_le_bytes());
            out.extend_from_slice(digest);
        }
        put_count(&mut out, self.slots.len());
        for s in &self.slots {
            out.extend_from_slice(&s.run);
            out.extend_from_slice(&s.generation.to_le_bytes());
            out.push(u8::from(s.is_final));
            let (stage, transcript) = s.stage.parts();
            out.push(stage);
            out.extend_from_slice(transcript.as_ref().map_or(&[], |t| t.as_slice()));
            put_bytes(&mut out, &s.bytes);
        }
        out
    }

    fn decode(plain: &[u8]) -> Option<Self> {
        let mut r = plain;
        take_tag(&mut r, FILE_TAG)?;
        let count = u64::from_le_bytes(take_n(&mut r)?);
        let lost = take_flag(&mut r)?;
        let pending = take_flag(&mut r)?;
        let floor = take_u32(&mut r)?;
        let silent = take_u32(&mut r)?;
        let lost_to = take_u32(&mut r)?;
        let n = take_len(&mut r).filter(|n| *n <= ENDED_MAX)?;
        let ended = (0..n).map(|_| Some((take_n(&mut r)?, take_u32(&mut r)?))).collect::<Option<Vec<_>>>()?;
        let mut runs = BTreeSet::new();
        if !ended.iter().all(|(run, _): &(Digest, u32)| runs.insert(*run)) {
            return None;
        }
        let n = take_len(&mut r).filter(|n| *n <= PINS_MAX)?;
        let mut pins = BTreeMap::new();
        for _ in 0..n {
            let reference: Digest = take_n(&mut r)?;
            if pins.last_key_value().is_some_and(|(last, _)| *last >= reference) {
                return None;
            }
            pins.insert(reference, (take_u32(&mut r)?, take_n(&mut r)?));
        }
        let n = take_len(&mut r).filter(|n| *n <= SLOTS_MAX)?;
        let mut slots: Vec<DaoSlot> = Vec::with_capacity(n);
        for _ in 0..n {
            let run = take_n(&mut r)?;
            let generation = take_u32(&mut r)?;
            let is_final = take_flag(&mut r)?;
            let stage = match take_n(&mut r)? {
                [0] => DaoStage::Dealing,
                [1] => DaoStage::Fixed(take_n(&mut r)?),
                [2] => DaoStage::Held(take_n(&mut r)?),
                _ => return None,
            };
            let len = take_len(&mut r).filter(|n| (1..=SLOT_MAX).contains(n))?;
            let bytes = take(&mut r, len)?;
            if !runs.insert(run) || is_final && !matches!(stage, DaoStage::Held(_)) {
                return None;
            }
            slots.push(DaoSlot { run, generation, is_final, stage, bytes: bytes.to_vec().into() });
        }
        r.is_empty().then_some(Self { count, lost, pending, floor, silent, lost_to, ended, pins, slots })
    }

    /// What this seat dealt or signed up to the floor may be forgotten.
    /// `newest` is final on the chain, which a file without its mark may lack.
    fn forget(&mut self, newest: u32) {
        self.floor = self.floor.max(newest);
        // higher only where a restart has lowered the floor
        self.lost_to = self.lost_to.max(self.floor);
        (self.lost, self.silent) = (true, self.lost_to);
    }

    fn end(&mut self, gone: impl Fn(&DaoSlot) -> bool) {
        self.ended.extend(self.slots.iter().filter(|s| gone(s)).map(|s| (s.run, s.generation)));
        self.slots.retain(|s| !gone(s));
        // the floor refuses these by itself
        self.ended.retain(|(_, generation)| *generation > self.floor);
        // no share that could sign them is left, and none can come: they are at
        // or below the floor
        let oldest = self.slots.iter().map(|s| s.generation).min();
        self.pins.retain(|_, (generation, _)| oldest.is_some_and(|o| o <= *generation));
    }

    fn pin(&mut self, new: &DaoPin) -> Result<(), StorageError> {
        if let Some((generation, digest)) = self.pins.get_mut(&new.reference) {
            if *digest != new.digest {
                return Err(bad("signed with another text"));
            }
            *generation = new.generation.max(*generation);
            return Ok(());
        }
        if new.generation <= self.silent {
            return Err(bad("may have been signed before the loss"));
        }
        let share = self.slots.iter().any(|s| s.is_final && s.generation <= new.generation);
        if new.generation > self.floor || !share {
            return Err(bad("no share of this key"));
        }
        if self.pins.len() >= PINS_MAX {
            return Err(bad("too many signed statements"));
        }
        self.pins.insert(new.reference, (new.generation, new.digest));
        Ok(())
    }

    /// A run may start only if its end can be remembered.
    fn may_start(&self, run: &Digest, generation: u32) -> Result<(), StorageError> {
        if generation <= self.floor {
            return Err(bad("a key of this generation is final"));
        }
        if self.ended.iter().any(|(r, _)| r == run) {
            return Err(bad("the run has ended here"));
        }
        let open = self.slots.iter().filter(|s| !s.is_final).count();
        if self.slots.len() >= SLOTS_MAX || self.ended.len() + open >= ENDED_MAX {
            return Err(bad("too many runs"));
        }
        Ok(())
    }
}

/// The file's counter, the hash of its sealed bytes, and what a lost file
/// must not take along.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mark {
    count: u64,
    hash: Digest,
    floor: u32,
    lost_to: u32,
}

enum MarkRead {
    Absent,
    Damaged,
    Good(Mark),
}

impl Mark {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, MARK_TAG);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.hash);
        out.extend_from_slice(&self.floor.to_le_bytes());
        out.extend_from_slice(&self.lost_to.to_le_bytes());
        out
    }

    fn decode(plain: &[u8]) -> Option<Self> {
        let mut r = plain;
        take_tag(&mut r, MARK_TAG)?;
        let count = u64::from_le_bytes(take_n(&mut r)?);
        let mark = Self { count, hash: take_n(&mut r)?, floor: take_u32(&mut r)?, lost_to: take_u32(&mut r)? };
        r.is_empty().then_some(mark)
    }
}

struct Loaded {
    journal: Journal,
    loss: Option<DaoKeyLoss>,
    confirmed: bool,
    /// The highest counter seen in file or mark.
    count: u64,
    /// The mark the file should have, while it has another: the file may not
    /// be durable yet.
    behind: Option<Mark>,
    /// `journal.pending` is not in the file yet.
    newly_pending: bool,
}

impl OpenedWorkspace {
    fn dao_dir(&self) -> Result<PathBuf, StorageError> {
        self.local_dir_path(DIR_PREFIX)
    }

    fn dao_mark_key(&self) -> Zeroizing<Digest> {
        Zeroizing::new(hkdf32(&*self.key, "molt-dao-key-mark", &self.id))
    }

    fn read_dao_mark(&self) -> Result<MarkRead, StorageError> {
        let data = match read_capped(&self.dir.join(MARK_FILE), 1024, MARK_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(MarkRead::Absent),
            Err(e) if e.kind() == ErrorKind::InvalidData => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mark = decrypt_state_file(&self.dao_mark_key(), &self.id, MARK_SEGMENT, &data).ok();
        Ok(mark.and_then(|plain| Mark::decode(&plain)).map_or_else(
            || {
                tracing::warn!("dao_key_mark=damaged");
                MarkRead::Damaged
            },
            MarkRead::Good,
        ))
    }

    fn write_dao_mark(&self, mark: &Mark) -> Result<(), StorageError> {
        let frame = encode_frame(&self.dao_mark_key(), &self.id, MARK_SEGMENT, 0, &mark.encode())?;
        write_atomic(&self.dir, MARK_FILE, &frame, true)
    }

    /// Reads only.
    fn load_dao(&self) -> Result<Loaded, StorageError> {
        // first, so a missing device key is an error and never a loss
        let key = self.local_key(DOMAIN)?;
        let (mark, unused) = match self.read_dao_mark()? {
            MarkRead::Absent => (None, true),
            MarkRead::Damaged => (None, false),
            MarkRead::Good(m) => (Some(m), false),
        };
        let (marked, floor, lost_to) = mark.map_or((0, 0, 0), |m| (m.count, m.floor, m.lost_to));
        let gone = |loss: Option<DaoKeyLoss>| Loaded {
            journal: Journal { floor, lost_to, ..Journal::default() },
            loss,
            confirmed: loss.is_none(),
            count: marked,
            behind: None,
            newly_pending: false,
        };
        let cap = u64::try_from(FILE_CAP).unwrap_or(u64::MAX);
        let blob = match open_own(&self.dao_dir()?.join(FILE), false).and_then(|f| read_capped_open(f, cap, FILE)) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(gone((!unused).then_some(DaoKeyLoss::Missing)));
            }
            Err(e) if e.kind() == ErrorKind::InvalidData => return Ok(gone(Some(DaoKeyLoss::Damaged))),
            Err(e) => return Err(e.into()),
        };
        let Ok(plain) = unseal_blob(&key, &self.id, &blob, WHAT).map(Zeroizing::new) else {
            return Ok(gone(Some(DaoKeyLoss::Damaged)));
        };
        // authentic but unknown: a newer build wrote it, nothing is lost
        let mut journal = Journal::decode(&plain).ok_or_else(|| bad("layout unknown to this build"))?;
        let hash: Digest = Sha256::digest(&blob).into();
        // a newer file has lowered it on purpose
        if mark.map_or(true, |m| journal.count <= m.count) {
            journal.floor = journal.floor.max(floor);
        }
        journal.lost_to = journal.lost_to.max(lost_to);
        let own = Mark { count: journal.count, hash, floor: journal.floor, lost_to: journal.lost_to };
        let (loss, marked_right) = match mark {
            Some(m) if journal.count < m.count || (journal.count == m.count && hash != m.hash) => {
                (Some(DaoKeyLoss::RolledBack), false)
            }
            // one ahead: a crash came between file and mark
            Some(m) => (None, journal.count - m.count <= 1),
            None => (None, false),
        };
        let behind = (loss.is_none() && mark != Some(own)).then_some(own);
        let newly_pending = loss.is_none() && !marked_right && !journal.pending;
        journal.pending |= newly_pending;
        let confirmed = loss.is_none() && !journal.pending;
        Ok(Loaded { count: journal.count.max(marked), journal, loss, confirmed, behind, newly_pending })
    }

    /// File, then mark; both durable and read back on return.
    fn save_dao(&self, mut journal: Journal, count: u64) -> Result<(), StorageError> {
        journal.count = count.checked_add(1).ok_or_else(|| bad("counter"))?;
        let key = self.local_key(DOMAIN)?;
        let blob = seal_blob(&key, &self.id, &journal.encode(), WHAT)?;
        let dir = self.local_dir(DIR_PREFIX)?;
        let old = open_own(&dir.join(FILE), true).ok();
        write_atomic(&dir, FILE, &blob, true)?;
        self.local_barrier(&dir)?;
        self.write_dao_mark(&Mark { count: journal.count, hash: Sha256::digest(&blob).into(), floor: journal.floor, lost_to: journal.lost_to })?;
        let back = self.load_dao()?;
        if back.journal != journal || back.loss.is_some() || back.behind.is_some() {
            return Err(bad("read back differs"));
        }
        if let Some(old) = &old {
            wipe(old);
        }
        Ok(())
    }

    fn lock_dao(&self) -> Result<WorkspaceLock, StorageError> {
        crate::acquire_lock(&self.local_dir(DIR_PREFIX)?)
    }

    fn change_dao(&self, f: impl FnOnce(&mut Journal) -> Result<(), StorageError>) -> Result<(), StorageError> {
        let _lock = self.lock_dao()?;
        let Loaded { mut journal, loss, count, behind, .. } = self.load_dao()?;
        if loss.is_some() {
            return Err(StorageError::DaoKeyLost);
        }
        let before = journal.clone();
        f(&mut journal)?;
        let lost = journal.lost;
        if journal != before || behind.is_some() {
            self.save_dao(journal, count)?;
        }
        if !lost {
            self.drop_lost();
        }
        Ok(())
    }

    /// Not an error: the change before it is stored, and the next one tries
    /// again.
    fn drop_lost(&self) {
        let drop = || self.lost_files()?.iter().try_for_each(|(_, f)| erase(f));
        if let Err(e) = drop() {
            tracing::warn!(error = %e, "dao_key_lost_file=not_removed");
        }
    }

    /// By number; an unfinished copy has none and comes first.
    fn lost_files(&self) -> Result<Vec<(Option<u64>, PathBuf)>, StorageError> {
        let entries = match fs::read_dir(self.dao_dir()?) {
            Ok(d) => d,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(LOST_FILE)) {
                out.push((rest.strip_prefix('.').and_then(|n| n.parse().ok()), entry.path()));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Copies the damaged file, so that a crash leaves the loss standing.
    fn set_aside(&self, count: u64) -> Result<(), StorageError> {
        let dir = self.dao_dir()?;
        let from = match open_own(&dir.join(FILE), false) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::InvalidData => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let part = dir.join(LOST_PART);
        remove_if_present(&part)?;
        let mut to = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
        std::io::copy(&mut from.take(u64::try_from(FILE_CAP).unwrap_or(u64::MAX)), &mut to)?;
        to.sync_all()?;
        let held: Vec<_> = self.lost_files()?.into_iter().filter_map(|(n, f)| Some((n?, f))).collect();
        let next = held.last().map_or(Some(0), |(n, _)| n.checked_add(1)).ok_or_else(|| bad("counter"))?;
        fs::rename(&part, dir.join(format!("{LOST_FILE}.{}", next.max(count))))?;
        File::open(&dir)?.sync_all()?;
        if held.len() >= LOST_MAX {
            held[LOST_MAX - 1..].iter().try_for_each(|(_, f)| erase(f))?;
        }
        Ok(())
    }

    /// Everything held, durable on return: after a crash or a restore this
    /// syncs the file and rewrites the mark first, which settles nothing by
    /// itself. A loss is a state here, not an error.
    ///
    /// # Errors
    /// The device key or a file cannot be read, a newer build wrote it, or it
    /// cannot be made durable.
    pub fn load_dao_keys(&self) -> Result<DaoKeys, StorageError> {
        let mut l = self.load_dao()?;
        let left_over = |l: &Loaded| Ok::<_, StorageError>(l.loss.is_none() && !l.journal.lost && !self.lost_files()?.is_empty());
        if l.behind.is_some() || left_over(&l)? {
            let _lock = self.lock_dao()?;
            l = self.load_dao()?;
            if l.newly_pending {
                self.save_dao(l.journal.clone(), l.count)?;
            } else if let Some(mark) = &l.behind {
                let dir = self.dao_dir()?;
                open_own(&dir.join(FILE), false)?.sync_all()?;
                self.local_barrier(&dir)?;
                self.write_dao_mark(mark)?;
            }
            if left_over(&l)? {
                self.drop_lost();
            }
        }
        let j = l.journal;
        let pin = |(reference, (generation, digest))| DaoPin { reference, generation, digest };
        Ok(DaoKeys {
            slots: j.slots,
            ended: j.ended,
            pins: j.pins.into_iter().map(pin).collect(),
            silent: j.silent,
            floor: j.floor,
            lost_to: j.lost_to,
            loss: l.loss,
            lost: j.lost,
            confirmed: l.confirmed,
        })
    }

    /// Stores a run's step in place of the one `over` names, the
    /// [`dao_step_digest`] of the bytes held; `None` starts the run. The held
    /// step again is no change. Durable on return: only then may the caller
    /// take the step (`Unstored::stored`). No run starts at or below a final
    /// generation.
    ///
    /// # Errors
    /// [`StorageError::DaoKeyLost`]; another step is held than `over` names;
    /// the stage goes back or the transcript changes; the run is final, has
    /// ended or comes too late; it is before its transcript and a recovery is
    /// not settled; over a bound; or the write failed and the old step or the
    /// new one stands.
    pub fn put_dao_step(
        &self,
        run: Digest,
        generation: u32,
        over: Option<Digest>,
        stage: DaoStage,
        step: &[u8],
    ) -> Result<(), StorageError> {
        within(step)?;
        self.change_dao(|j| {
            if j.pending && stage == DaoStage::Dealing {
                return Err(bad("a recovery is not settled"));
            }
            let Some(s) = j.slots.iter_mut().find(|s| s.run == run) else {
                if over.is_some() || stage != DaoStage::Dealing {
                    return Err(bad("the run is not held"));
                }
                j.may_start(&run, generation)?;
                j.slots.push(DaoSlot { run, generation, is_final: false, stage, bytes: step.to_vec().into() });
                return Ok(());
            };
            if s.is_final || s.generation != generation {
                return Err(bad("not a step of this run"));
            }
            if s.stage == stage && *s.bytes == *step {
                return Ok(());
            }
            if over != Some(dao_step_digest(&s.bytes)) {
                return Err(bad("another step is held"));
            }
            if !s.stage.may_become(stage) {
                return Err(bad("the run is past this step"));
            }
            (s.stage, s.bytes) = (stage, step.to_vec().into());
            Ok(())
        })
    }

    /// The run's key is final: `share`, without the seed, takes the place of
    /// its last step, and every other unfinished run up to this generation
    /// goes. The share of an older final key stays, since that key signs the
    /// handover to this one; [`Self::end_dao_run`] removes it. The same share
    /// again is no change.
    ///
    /// # Errors
    /// As [`Self::put_dao_step`], or no [`DaoStage::Held`] step of the run is
    /// held.
    pub fn finish_dao_key(&self, run: Digest, over: Option<Digest>, share: &[u8]) -> Result<(), StorageError> {
        within(share)?;
        self.change_dao(|j| {
            let slot = j.slots.iter_mut().find(|s| s.run == run).ok_or_else(|| bad("the run is not held"))?;
            if slot.is_final {
                return if *slot.bytes == *share { Ok(()) } else { Err(bad("the key is final already")) };
            }
            if over != Some(dao_step_digest(&slot.bytes)) || !matches!(slot.stage, DaoStage::Held(_)) {
                return Err(bad("another step is held"));
            }
            slot.bytes = share.to_vec().into();
            slot.is_final = true;
            let generation = slot.generation;
            // a kept run's key was final before the loss
            j.lost &= generation <= j.lost_to;
            // a key was final that this device never had: it was restored
            if !j.slots.iter().any(|s| s.is_final && s.generation < generation) && j.floor.saturating_add(1) < generation {
                j.silent = j.silent.max(generation - 1);
            }
            j.floor = j.floor.max(generation);
            j.end(|s| !s.is_final && s.generation <= generation);
            Ok(())
        })
    }

    /// Removes one run and all it holds; the run never starts again here. The
    /// newest final share goes only when its key is `compromised`. Absent: no
    /// change.
    ///
    /// # Errors
    /// As [`Self::put_dao_step`], or the share is still needed.
    pub fn end_dao_run(&self, run: Digest, compromised: bool) -> Result<(), StorageError> {
        self.change_dao(|j| {
            let Some(slot) = j.slots.iter().find(|s| s.run == run) else { return Ok(()) };
            let newer = j.slots.iter().any(|s| s.is_final && s.generation > slot.generation);
            if slot.is_final && !newer && !compromised {
                return Err(bad("no newer key is final"));
            }
            j.end(|s| s.run == run);
            Ok(())
        })
    }

    /// The member starts over: the unfinished runs `over` end, and with
    /// `newest`, the generation the chain has now, also every key above it,
    /// which another branch displaced. Nothing else frees their generation.
    /// What was dealt there may be forgotten, so every run up to the old floor
    /// has to be fresh. `silent` stays: the old key may have signed a handover
    /// to that generation.
    ///
    /// # Errors
    /// As [`Self::put_dao_step`], or a run of `over` is final.
    pub fn restart_dao_keys(&self, over: &[Digest], newest: Option<u32>) -> Result<(), StorageError> {
        self.change_dao(|j| {
            if j.slots.iter().any(|s| s.is_final && over.contains(&s.run)) {
                return Err(bad("the key is final"));
            }
            if let Some(newest) = newest.filter(|n| *n < j.floor) {
                (j.lost, j.lost_to) = (true, j.lost_to.max(j.floor));
                j.floor = newest;
            }
            let floor = j.floor;
            j.end(|s| over.contains(&s.run) || s.is_final && s.generation > floor);
            Ok(())
        })
    }

    /// Stores what this seat is about to sign. Durable on return: only then may
    /// its signature share leave. The entry goes once no share of its
    /// generation or an older one is held; none can come back then.
    ///
    /// # Errors
    /// As [`Self::put_dao_step`]; another text is signed under the reference;
    /// one may have been before a loss; no share of that key is held; or over
    /// [`PINS_MAX`].
    pub fn pin_dao_statement(&self, pin: &DaoPin) -> Result<(), StorageError> {
        self.change_dao(|j| j.pin(pin))
    }

    /// Accepts a loss so that a new run can be stored. `keep` names runs of a
    /// rolled-back file whose share still fits the chain; every other one
    /// ends. A damaged file is set aside until the next key is final. A kept
    /// run goes on even at the floor, since its key may be the one that set it,
    /// but no key that was final before the loss signs anything new. `newest` as
    /// in [`Self::settle_dao_recovery`].
    ///
    /// # Errors
    /// There is no loss, a run of `keep` is not held or before its transcript,
    /// or the write failed.
    pub fn accept_dao_key_loss(&self, keep: &[Digest], newest: u32) -> Result<(), StorageError> {
        let _lock = self.lock_dao()?;
        let Loaded { mut journal, loss, count, .. } = self.load_dao()?;
        let Some(loss) = loss else { return Err(bad("nothing is lost")) };
        let kept = |k: &Digest| journal.slots.iter().any(|s| s.run == *k && s.stage != DaoStage::Dealing);
        if !keep.iter().all(kept) {
            return Err(bad("a kept run is not held"));
        }
        journal.forget(newest);
        journal.end(|s| !keep.contains(&s.run));
        journal.pending = false;
        if loss == DaoKeyLoss::Damaged {
            self.set_aside(count)?;
        }
        self.save_dao(journal, count)
    }

    /// Ends every run before its transcript, whose later steps an unconfirmed
    /// file may lack, and confirms the rest, in one write. `newest`, the newest
    /// final generation on the chain, raises the floor, and up to it nothing is
    /// signed that the file does not name. No such recovery: no change.
    ///
    /// # Errors
    /// [`StorageError::DaoKeyLost`], or the write failed.
    pub fn settle_dao_recovery(&self, newest: u32) -> Result<(), StorageError> {
        self.change_dao(|j| {
            if j.pending {
                j.forget(newest);
                j.end(|s| s.stage == DaoStage::Dealing);
                j.pending = false;
            }
            Ok(())
        })
    }
}

fn within(bytes: &[u8]) -> Result<(), StorageError> {
    if bytes.is_empty() || bytes.len() > SLOT_MAX {
        return Err(bad("step size"));
    }
    Ok(())
}

/// A regular file and no link; anything else is [`ErrorKind::InvalidData`].
fn open_own(path: &Path, write: bool) -> std::io::Result<File> {
    use rustix::fs::OFlags;
    let flags = i32::try_from((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits()).map_err(std::io::Error::other)?;
    let odd = || std::io::Error::new(ErrorKind::InvalidData, "not a regular file");
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(odd());
    }
    let f = OpenOptions::new().read(!write).write(write).custom_flags(flags).open(path)?;
    if f.metadata()?.is_file() {
        Ok(f)
    } else {
        Err(odd())
    }
}

/// Wiped only while no other name leads to it.
fn erase(path: &Path) -> Result<(), StorageError> {
    if let Ok(f) = open_own(path, true) {
        if f.metadata()?.nlink() == 1 {
            wipe(&f);
        }
    }
    remove_if_present(path)
}

/// Best effort: a disk that writes elsewhere keeps the old blocks.
fn wipe(mut f: &File) {
    let len = f.metadata().map_or(0, |m| m.len());
    let zeros = [0u8; 4096];
    let mut left = usize::try_from(len).unwrap_or(0).min(FILE_CAP);
    while left > 0 {
        let n = left.min(zeros.len());
        if f.write_all(&zeros[..n]).is_err() {
            break;
        }
        left -= n;
    }
    if left > 0 || f.sync_all().is_err() {
        tracing::warn!("dao_key_old_file=not_wiped");
    }
}

impl StorageHandle {
    /// [`OpenedWorkspace::load_dao_keys`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn load_dao_keys_blocking(&self) -> Result<DaoKeys, StorageError> {
        self.ext_blocking(OpenedWorkspace::load_dao_keys)
    }

    /// [`OpenedWorkspace::put_dao_step`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn put_dao_step_blocking(
        &self,
        run: Digest,
        generation: u32,
        over: Option<Digest>,
        stage: DaoStage,
        step: Zeroizing<Vec<u8>>,
    ) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.put_dao_step(run, generation, over, stage, &step))
    }

    /// [`OpenedWorkspace::finish_dao_key`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn finish_dao_key_blocking(&self, run: Digest, over: Option<Digest>, share: Zeroizing<Vec<u8>>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.finish_dao_key(run, over, &share))
    }

    /// [`OpenedWorkspace::end_dao_run`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn end_dao_run_blocking(&self, run: Digest, compromised: bool) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.end_dao_run(run, compromised))
    }

    /// [`OpenedWorkspace::restart_dao_keys`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn restart_dao_keys_blocking(&self, over: Vec<Digest>, newest: Option<u32>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.restart_dao_keys(&over, newest))
    }

    /// [`OpenedWorkspace::pin_dao_statement`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn pin_dao_statement_blocking(&self, pin: DaoPin) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.pin_dao_statement(&pin))
    }

    /// [`OpenedWorkspace::accept_dao_key_loss`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn accept_dao_key_loss_blocking(&self, keep: Vec<Digest>, newest: u32) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.accept_dao_key_loss(&keep, newest))
    }

    /// [`OpenedWorkspace::settle_dao_recovery`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn settle_dao_recovery_blocking(&self, newest: u32) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.settle_dao_recovery(newest))
    }
}

#[cfg(test)]
mod tests;
