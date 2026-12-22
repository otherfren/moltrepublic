// SPDX-License-Identifier: GPL-3.0-or-later

//! This seat's shares of the DAO key and its unfinished key generations
//! (`molt_daokey::dkg`), opaque here. Nothing uses it yet.
//!
//! The file lies beside the workspace folder, not in it: no export, backup or
//! trash copy can take it along, and a restore over the folder leaves it. Its
//! key needs this device's key and the workspace key, so a workspace sealed
//! by its phrase seals it too. It goes with the last copy of its workspace.
//!
//! A small mark in the workspace folder repeats the file's counter. It tells
//! an older copy of the file, and a missing one, from the right state. An
//! older copy of both is not noticed.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;

use molt_core::{put_bytes, put_count};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    decrypt_state_file, encode_frame, hkdf32, read_capped, remove_if_present, seal_blob, unseal_blob, write_atomic,
    OpenedWorkspace, StorageError, StorageHandle, WorkspaceLock,
};

type Digest = [u8; 32];

/// AAD segment marker of the mark.
pub(crate) const MARK_SEGMENT: u64 = u64::MAX - 18;
/// The mark's name in the workspace folder; never exported.
pub(crate) const MARK_FILE: &str = "dao_key_mark.state";
/// Prefix of the folder beside the workspace's.
pub(crate) const DIR_PREFIX: &str = ".dao-key-";

const FILE: &str = "shares.state";
/// The damaged file of an acknowledged loss, until the next key is final.
const LOST_FILE: &str = "shares.lost";
const DOMAIN: &str = "molt-dao-key-store-v1";
const WHAT: &str = "DAO key store";
const FILE_TAG: &[u8] = b"molt-dao-key-slots-v1";
const MARK_TAG: &[u8] = b"molt-dao-key-mark-v1";

/// The longest step or share.
pub const SLOT_MAX: usize = 8 * 1024 * 1024;
/// The most runs held at once.
pub const SLOTS_MAX: usize = 8;
/// Ended runs remembered; the oldest go.
const ENDED_MAX: usize = 1024;
const FILE_CAP: usize = SLOTS_MAX * (SLOT_MAX + 64) + ENDED_MAX * 32 + 1024;

/// What is held of one run.
#[derive(Clone, PartialEq, Eq)]
pub struct DaoSlot {
    /// The run's hash.
    pub run: Digest,
    /// The key generation it makes.
    pub generation: u32,
    /// The key is final: `bytes` is the share alone, without the seed.
    pub is_final: bool,
    /// The last stored step, or the share.
    pub bytes: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for DaoSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DaoSlot(gen {}, final {})", self.generation, self.is_final)
    }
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
    /// Nothing can be stored until [`OpenedWorkspace::accept_dao_key_loss`].
    pub loss: Option<DaoKeyLoss>,
    /// A loss was accepted and no key has become final since.
    pub lost: bool,
    /// The mark confirms the file. `false` after a restore over the
    /// workspace folder or a damaged mark: an older file would pass.
    pub confirmed: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Journal {
    count: u64,
    lost: bool,
    ended: Vec<Digest>,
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

fn take_len(rest: &mut &[u8]) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(take_n(rest)?)).ok()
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
        let len = self.slots.iter().map(|s| s.bytes.len() + 64).sum::<usize>() + self.ended.len() * 32 + 128;
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        put_bytes(&mut out, FILE_TAG);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.push(u8::from(self.lost));
        put_count(&mut out, self.ended.len());
        for run in &self.ended {
            out.extend_from_slice(run);
        }
        put_count(&mut out, self.slots.len());
        for s in &self.slots {
            out.extend_from_slice(&s.run);
            out.extend_from_slice(&s.generation.to_le_bytes());
            out.push(u8::from(s.is_final));
            put_bytes(&mut out, &s.bytes);
        }
        out
    }

    fn decode(plain: &[u8]) -> Option<Self> {
        let mut r = plain;
        take_tag(&mut r, FILE_TAG)?;
        let count = u64::from_le_bytes(take_n(&mut r)?);
        let lost = take_flag(&mut r)?;
        let n = take_len(&mut r).filter(|n| *n <= ENDED_MAX)?;
        let ended = (0..n).map(|_| take_n(&mut r)).collect::<Option<Vec<_>>>()?;
        let n = take_len(&mut r).filter(|n| *n <= SLOTS_MAX)?;
        let mut slots: Vec<DaoSlot> = Vec::with_capacity(n);
        for _ in 0..n {
            let run = take_n(&mut r)?;
            let generation = u32::from_le_bytes(take_n(&mut r)?);
            let is_final = take_flag(&mut r)?;
            let len = take_len(&mut r)?;
            let bytes = Zeroizing::new(take(&mut r, len)?.to_vec());
            if slots.iter().any(|s| s.run == run) {
                return None;
            }
            slots.push(DaoSlot { run, generation, is_final, bytes });
        }
        r.is_empty().then_some(Self { count, lost, ended, slots })
    }

    fn end(&mut self, gone: impl Fn(&DaoSlot) -> bool) {
        self.ended.extend(self.slots.iter().filter(|s| gone(s)).map(|s| s.run));
        self.slots.retain(|s| !gone(s));
        let over = self.ended.len().saturating_sub(ENDED_MAX);
        self.ended.drain(..over);
    }
}

/// The file's counter and the hash of its sealed bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mark {
    count: u64,
    hash: Digest,
}

impl Mark {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, MARK_TAG);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.hash);
        out
    }

    fn decode(plain: &[u8]) -> Option<Self> {
        let mut r = plain;
        take_tag(&mut r, MARK_TAG)?;
        let mark = Self { count: u64::from_le_bytes(take_n(&mut r)?), hash: take_n(&mut r)? };
        r.is_empty().then_some(mark)
    }
}

struct Loaded {
    journal: Journal,
    loss: Option<DaoKeyLoss>,
    confirmed: bool,
    /// The highest counter seen in file or mark.
    count: u64,
}

impl OpenedWorkspace {
    fn dao_dir(&self) -> Result<PathBuf, StorageError> {
        self.local_dir_path(DIR_PREFIX)
    }

    fn dao_mark_key(&self) -> Zeroizing<Digest> {
        Zeroizing::new(hkdf32(&*self.key, "molt-dao-key-mark", &self.id))
    }

    /// `None`: absent or damaged.
    fn read_dao_mark(&self) -> Result<Option<Mark>, StorageError> {
        let data = match read_capped(&self.dir.join(MARK_FILE), 1024, MARK_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == ErrorKind::InvalidData => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mark = decrypt_state_file(&self.dao_mark_key(), &self.id, MARK_SEGMENT, &data).ok();
        let mark = mark.and_then(|plain| Mark::decode(&plain));
        if mark.is_none() {
            tracing::warn!("dao_key_mark=damaged");
        }
        Ok(mark)
    }

    fn load_dao(&self) -> Result<Loaded, StorageError> {
        // first, so a missing device key is an error and never a loss
        let key = self.local_key(DOMAIN)?;
        let mark = self.read_dao_mark()?;
        let marked = mark.map_or(0, |m| m.count);
        let gone = |loss| Loaded { journal: Journal::default(), loss, confirmed: loss.is_none(), count: marked };
        let cap = u64::try_from(FILE_CAP).unwrap_or(u64::MAX);
        let blob = match read_capped(&self.dao_dir()?.join(FILE), cap, FILE) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(gone(mark.is_some().then_some(DaoKeyLoss::Missing)));
            }
            Err(e) if e.kind() == ErrorKind::InvalidData => return Ok(gone(Some(DaoKeyLoss::Damaged))),
            Err(e) => return Err(e.into()),
        };
        let Ok(plain) = unseal_blob(&key, &self.id, &blob, WHAT).map(Zeroizing::new) else {
            return Ok(gone(Some(DaoKeyLoss::Damaged)));
        };
        // authentic but unknown: a newer build wrote it, nothing is lost
        let journal = Journal::decode(&plain).ok_or_else(|| bad("layout unknown to this build"))?;
        let hash: Digest = Sha256::digest(&blob).into();
        let (loss, confirmed) = match mark {
            Some(m) if journal.count < m.count || (journal.count == m.count && hash != m.hash) => {
                (Some(DaoKeyLoss::RolledBack), false)
            }
            // one ahead: a crash came between file and mark
            Some(m) => (None, journal.count - m.count <= 1),
            None => (None, false),
        };
        Ok(Loaded { count: journal.count.max(marked), journal, loss, confirmed })
    }

    /// File, then mark; both durable and read back on return.
    fn save_dao(&self, mut journal: Journal, count: u64) -> Result<(), StorageError> {
        journal.count = count.checked_add(1).ok_or_else(|| bad("counter"))?;
        let key = self.local_key(DOMAIN)?;
        let blob = seal_blob(&key, &self.id, &journal.encode(), WHAT)?;
        let dir = self.local_dir(DIR_PREFIX)?;
        let nofollow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(|_| bad("open flag"))?;
        let old = OpenOptions::new().write(true).custom_flags(nofollow).open(dir.join(FILE)).ok();
        write_atomic(&dir, FILE, &blob, true)?;
        self.local_barrier(&dir)?;
        let mark = Mark { count: journal.count, hash: Sha256::digest(&blob).into() };
        let frame = encode_frame(&self.dao_mark_key(), &self.id, MARK_SEGMENT, 0, &mark.encode())?;
        write_atomic(&self.dir, MARK_FILE, &frame, true)?;
        let back = self.load_dao()?;
        if back.journal != journal || back.loss.is_some() || !back.confirmed {
            return Err(bad("read back differs"));
        }
        if let Some(old) = old {
            wipe(old);
        }
        Ok(())
    }

    fn lock_dao(&self) -> Result<WorkspaceLock, StorageError> {
        crate::acquire_lock(&self.local_dir(DIR_PREFIX)?)
    }

    fn change_dao(&self, f: impl FnOnce(&mut Journal) -> Result<(), StorageError>) -> Result<(), StorageError> {
        let _lock = self.lock_dao()?;
        let Loaded { mut journal, loss, count, confirmed } = self.load_dao()?;
        if loss.is_some() {
            return Err(StorageError::DaoKeyLost);
        }
        let before = journal.clone();
        f(&mut journal)?;
        if journal == before && confirmed {
            return Ok(());
        }
        self.save_dao(journal, count)
    }

    /// Everything held. A loss is a state here, not an error.
    ///
    /// # Errors
    /// The device key or a file cannot be read, or a newer build wrote it.
    pub fn load_dao_keys(&self) -> Result<DaoKeys, StorageError> {
        let l = self.load_dao()?;
        Ok(DaoKeys { slots: l.journal.slots, loss: l.loss, lost: l.journal.lost, confirmed: l.confirmed })
    }

    /// Stores a run's step over the one before. Durable on return: only then
    /// may the caller take the step (`Unstored::stored`).
    ///
    /// # Errors
    /// [`StorageError::DaoKeyLost`]; the run is final or has ended; over a
    /// bound; or the write failed and the old step or the new one stands.
    pub fn put_dao_step(&self, run: Digest, generation: u32, step: &[u8]) -> Result<(), StorageError> {
        within(step)?;
        self.change_dao(|j| {
            if j.ended.contains(&run) {
                return Err(bad("the run has ended here"));
            }
            let full = j.slots.len() >= SLOTS_MAX;
            match j.slots.iter_mut().find(|s| s.run == run) {
                Some(s) if s.is_final || s.generation != generation => return Err(bad("not a step of this run")),
                Some(s) => s.bytes = Zeroizing::new(step.to_vec()),
                None if full => return Err(bad("too many runs")),
                None => j.slots.push(DaoSlot {
                    run,
                    generation,
                    is_final: false,
                    bytes: Zeroizing::new(step.to_vec()),
                }),
            }
            Ok(())
        })
    }

    /// The run's key is final: `share`, without the seed, takes the place of
    /// its last step, and every other unfinished run up to this generation
    /// goes. The share of an older final key stays, since that key signs the
    /// handover to this one; [`Self::end_dao_run`] removes it.
    ///
    /// # Errors
    /// As [`Self::put_dao_step`], or the run is not held.
    pub fn finish_dao_key(&self, run: Digest, share: &[u8]) -> Result<(), StorageError> {
        within(share)?;
        self.change_dao(|j| {
            let slot = j.slots.iter_mut().find(|s| s.run == run).ok_or_else(|| bad("the run is not held"))?;
            if slot.is_final && slot.bytes.as_slice() != share {
                return Err(bad("the key is final already"));
            }
            slot.bytes = Zeroizing::new(share.to_vec());
            slot.is_final = true;
            let generation = slot.generation;
            j.end(|s| !s.is_final && s.generation <= generation);
            j.lost = false;
            Ok(())
        })?;
        let _lock = self.lock_dao()?;
        let lost = self.dao_dir()?.join(LOST_FILE);
        if let Ok(f) = OpenOptions::new().write(true).open(&lost) {
            wipe(f);
        }
        remove_if_present(&lost)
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

    /// Accepts a loss so that a new run can be stored. `keep` names runs of a
    /// rolled-back file whose share still fits the chain; every other one
    /// ends. A damaged file is set aside until the next key is final.
    ///
    /// # Errors
    /// There is no loss, `keep` is not held, or the write failed.
    pub fn accept_dao_key_loss(&self, keep: &[Digest]) -> Result<(), StorageError> {
        let _lock = self.lock_dao()?;
        let Loaded { mut journal, loss, count, .. } = self.load_dao()?;
        let Some(loss) = loss else { return Err(bad("nothing is lost")) };
        if keep.iter().any(|k| !journal.slots.iter().any(|s| s.run == *k)) {
            return Err(bad("a kept run is not held"));
        }
        journal.end(|s| !keep.contains(&s.run));
        journal.lost = true;
        if loss == DaoKeyLoss::Damaged {
            let dir = self.dao_dir()?;
            // a copy, so a crash leaves the loss standing
            fs::copy(dir.join(FILE), dir.join(LOST_FILE))?;
            File::open(dir.join(LOST_FILE))?.sync_all()?;
        }
        self.save_dao(journal, count)
    }
}

fn within(bytes: &[u8]) -> Result<(), StorageError> {
    if bytes.is_empty() || bytes.len() > SLOT_MAX {
        return Err(bad("step size"));
    }
    Ok(())
}

/// Best effort: a disk that writes elsewhere keeps the old blocks.
fn wipe(mut f: File) {
    let len = f.metadata().map_or(0, |m| m.len());
    let zeros = [0u8; 4096];
    let mut left = usize::try_from(len).unwrap_or(0);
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
    pub fn put_dao_step_blocking(&self, run: Digest, generation: u32, step: Zeroizing<Vec<u8>>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.put_dao_step(run, generation, &step))
    }

    /// [`OpenedWorkspace::finish_dao_key`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn finish_dao_key_blocking(&self, run: Digest, share: Zeroizing<Vec<u8>>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.finish_dao_key(run, &share))
    }

    /// [`OpenedWorkspace::end_dao_run`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn end_dao_run_blocking(&self, run: Digest, compromised: bool) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.end_dao_run(run, compromised))
    }

    /// [`OpenedWorkspace::accept_dao_key_loss`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn accept_dao_key_loss_blocking(&self, keep: Vec<Digest>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.accept_dao_key_loss(&keep))
    }
}

#[cfg(test)]
mod tests;
