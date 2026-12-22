// SPDX-License-Identifier: GPL-3.0-or-later
//! Device-local share journal. The actor supplies independently verified
//! epoch digests. Nothing here determines consent or chain finality.

use super::{
    device_key_path, hkdf32, read_capped, seal_blob, unseal_blob, write_atomic, OpenedWorkspace,
    StorageError,
};
use zeroize::Zeroizing;

type Digest = [u8; 32];
type Material = Zeroizing<[u8; 32]>;
const DOMAIN: &str = "molt-vault-local-epoch-v1";
const WHAT: &str = "vault epoch";
/// Prefix of the folder beside the workspace's.
pub(super) const LOCAL_PREFIX: &str = ".vault-local-";
const SLOT: usize = 1 + 32 + 32;
const MAX_ROUND: usize = 8 * 1024 * 1024;
const MAX_ABORTS: usize = 4096;
const HEADER: usize = SLOT * 2 + 1 + 1 + 32 + 4;
const OBSERVATION: usize = 8 + 32;
const MAX_RECORD: usize = HEADER + OBSERVATION + MAX_ABORTS * 32 + MAX_ROUND + 40;
type Round = Zeroizing<Vec<u8>>;

pub(super) fn file_name(id: Digest) -> String {
    format!("vault-local-{}.state", hex::encode(id))
}

pub(super) fn is_local_file(name: &str) -> bool {
    name.strip_prefix("vault-local-")
        .and_then(|s| s.strip_suffix(".state"))
        .is_some_and(super::is_secret_id)
}

fn conflict() -> StorageError {
    StorageError::Corrupt("vault epoch mismatch".into())
}

#[derive(PartialEq, Eq)]
struct Generation {
    id: Digest,
    share: Material,
}

/// Authenticated local record summary for retirement after a covering cut.
pub struct VaultCustody {
    /// Immutable deposit identifier.
    pub id: [u8; 32],
    /// Verified adopted height and slot digest. Pending proposals have none.
    pub observed: Option<(u64, [u8; 32])>,
    /// Whether the local intent slot is in use.
    pub round: bool,
}

#[derive(Default, PartialEq, Eq)]
struct Journal {
    observed: Option<(u64, Digest)>,
    active: Option<Generation>,
    candidate: Option<Generation>,
    // A replacement holder has no active local share. Its signed parent
    // remains mandatory even though the local slot is empty.
    recovery_parent: Option<Digest>,
    aborted: Vec<Digest>,
    retired: bool,
    paused: bool,
    round: Option<Round>,
}

fn decode(slot: &[u8]) -> Result<Option<Generation>, StorageError> {
    match slot[0] {
        0 if slot[1..].iter().all(|b| *b == 0) => Ok(None),
        1 => {
            let mut share = Zeroizing::new([0; 32]);
            share.copy_from_slice(&slot[33..]);
            let id = slot[1..33].try_into().map_err(|_| conflict())?;
            Ok(Some(Generation { id, share }))
        }
        _ => Err(conflict()),
    }
}

impl OpenedWorkspace {
    fn epoch_key(&self) -> Result<Material, StorageError> {
        self.local_key(DOMAIN)
    }

    /// A key that needs both this device's key and the workspace key.
    pub(super) fn local_key(&self, domain: &str) -> Result<Material, StorageError> {
        let root = self.dir.parent().ok_or_else(conflict)?;
        let device = Zeroizing::new(read_capped(&device_key_path(root), 32, "device key")?);
        // An open workspace can outlive a device-key replacement. Do not
        // acknowledge even a first generation under a different device.
        let sealed = read_capped(
            &self.dir.join(&self.manifest.crypto.key_file),
            super::READ_CAP_KEY,
            "workspace key",
        )?;
        let key = device.as_slice().try_into().map_err(|_| conflict())?;
        let opened = Zeroizing::new(unseal_blob(key, &self.id, &sealed, "workspace key")?);
        if opened.as_slice() != self.key.as_slice() {
            return Err(conflict());
        }
        let mut input = Zeroizing::new([0u8; 64]);
        input[..32].copy_from_slice(&device);
        input[32..].copy_from_slice(&*self.key);
        Ok(Zeroizing::new(hkdf32(&*input, domain, &self.id)))
    }

    // Keep custody outside the directory swapped into trash during
    // backup replacement. Only this device and workspace can open it.
    pub(super) fn epoch_dir(&self) -> Result<std::path::PathBuf, StorageError> {
        self.local_dir(LOCAL_PREFIX)
    }

    pub(super) fn local_dir_path(&self, prefix: &str) -> Result<std::path::PathBuf, StorageError> {
        let root = self.dir.parent().ok_or_else(conflict)?;
        Ok(root.join(format!("{prefix}{}", hex::encode(self.id))))
    }

    /// The folder, created if absent.
    pub(super) fn local_dir(&self, prefix: &str) -> Result<std::path::PathBuf, StorageError> {
        let dir = self.local_dir_path(prefix)?;
        match std::fs::create_dir(&dir) {
            Ok(()) => super::restrict_dir(&dir)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !std::fs::symlink_metadata(&dir)?.file_type().is_dir() {
                    return Err(conflict());
                }
            }
            Err(e) => return Err(e.into()),
        }
        Ok(dir)
    }

    // A restore can rename the workspace while this device still has
    // pending storage requests. Serialize all read-modify-write transactions
    // on the stable custody directory, including stale tmp cleanup.
    fn epoch_lock(&self, id: Digest) -> Result<super::WorkspaceLock, StorageError> {
        let dir = self.epoch_dir()?;
        let lock = super::acquire_lock(&dir)?;
        let tmp = dir.join("tmp");
        match std::fs::symlink_metadata(&tmp) {
            Ok(meta) if meta.is_dir() => {
                let pending = tmp.join(file_name(id));
                if pending.try_exists()? {
                    super::remove_if_present(&pending)?;
                    std::fs::File::open(&tmp)?.sync_all()?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(conflict()),
        }
        Ok(lock)
    }

    fn epoch_journal(&self, id: Digest, key: &Digest) -> Result<Journal, StorageError> {
        let file = match read_capped(
            &self.epoch_dir()?.join(file_name(id)),
            u64::try_from(MAX_RECORD).map_err(|_| conflict())?,
            WHAT,
        ) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Journal::default()),
            Err(e) => return Err(e.into()),
        };
        let plain = Zeroizing::new(unseal_blob(key, &id, &file, WHAT)?);
        if plain.len() < HEADER {
            return Err(conflict());
        }
        let header = &plain[2 * SLOT..HEADER];
        let retired = match header[0] {
            0 | 2 | 4 | 6 => false,
            1 => true,
            _ => return Err(conflict()),
        };
        let recovery_parent = match header[1] {
            0 => None,
            1 => Some(header[2..34].try_into().map_err(|_| conflict())?),
            _ => return Err(conflict()),
        };
        let count = usize::try_from(u32::from_le_bytes(
            header[34..].try_into().map_err(|_| conflict())?,
        ))
        .map_err(|_| conflict())?;
        if count > MAX_ABORTS || plain.len() < HEADER + count * 32 {
            return Err(conflict());
        }
        let (history, rest) = plain[HEADER..].split_at(count * 32);
        let (observed, round) = if header[0] & 2 != 0 {
            let item = rest.get(..OBSERVATION).ok_or_else(conflict)?;
            let height = u64::from_le_bytes(item[..8].try_into().map_err(|_| conflict())?);
            let slot = item[8..].try_into().map_err(|_| conflict())?;
            (Some((height, slot)), &rest[OBSERVATION..])
        } else {
            (None, rest)
        };
        if round.len() > MAX_ROUND {
            return Err(conflict());
        }
        let aborted = history
            .chunks_exact(32)
            .map(|d| d.try_into().map_err(|_| conflict()))
            .collect::<Result<_, _>>()?;
        Ok(Journal {
            observed,
            active: decode(&plain[..SLOT])?,
            candidate: decode(&plain[SLOT..2 * SLOT])?,
            retired,
            paused: header[0] & 4 != 0,
            recovery_parent,
            aborted,
            round: (!round.is_empty()).then(|| Zeroizing::new(round.to_vec())),
        })
    }

    fn persist_epoch(
        &mut self,
        id: Digest,
        key: &Digest,
        record: &Journal,
    ) -> Result<(), StorageError> {
        if record.aborted.len() > MAX_ABORTS {
            return Err(conflict());
        }
        let len = HEADER
            + OBSERVATION
            + record.aborted.len() * 32
            + record.round.as_ref().map_or(0, |r| r.len());
        let mut plain = Zeroizing::new(Vec::with_capacity(len));
        plain.resize(2 * SLOT, 0);
        for (slot, generation) in plain
            .chunks_exact_mut(SLOT)
            .zip([&record.active, &record.candidate])
        {
            if let Some(g) = generation {
                slot[0] = 1;
                slot[1..33].copy_from_slice(&g.id);
                slot[33..].copy_from_slice(&*g.share);
            }
        }
        plain.push(
            u8::from(record.retired)
                | (u8::from(record.observed.is_some()) << 1)
                | (u8::from(record.paused) << 2),
        );
        plain.push(u8::from(record.recovery_parent.is_some()));
        plain.extend(record.recovery_parent.unwrap_or_default());
        plain.extend(
            u32::try_from(record.aborted.len())
                .map_err(|_| conflict())?
                .to_le_bytes(),
        );
        for digest in &record.aborted {
            plain.extend(digest);
        }
        if let Some((height, slot)) = record.observed {
            plain.extend(height.to_le_bytes());
            plain.extend(slot);
        }
        if let Some(round) = &record.round {
            plain.extend_from_slice(round);
        }
        let blob = seal_blob(key, &id, &plain, WHAT)?;
        let name = file_name(id);
        let dir = self.epoch_dir()?;
        write_atomic(&dir, &name, &blob, true)?;
        std::fs::File::open(dir.join("tmp"))?.sync_all()?;
        std::fs::File::open(self.dir.parent().ok_or_else(conflict)?)?.sync_all()?;
        // Re-open with the device binding that a restart will see.
        if &self.epoch_journal(id, &*self.epoch_key()?)? != record {
            return Err(conflict());
        }
        Ok(())
    }

    /// Durably prepare one candidate. A receipt may follow successful readback.
    ///
    /// # Errors
    /// Fails on stale parent, competing candidate, corruption or I/O failure.
    pub fn stage_vault_epoch(
        &mut self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
        share: &Digest,
    ) -> Result<(), StorageError> {
        self.stage_local(id, parent, None, next, share)
    }

    /// Stage for a replacement device after verified re-admission.
    ///
    /// # Errors
    /// Requires a missing or stale local share and the certified previous epoch.
    /// The caller verifies the covering certificate before requesting recovery.
    pub fn stage_recovered_vault_epoch(
        &mut self,
        id: Digest,
        parent: Digest,
        next: Digest,
        share: &Digest,
    ) -> Result<(), StorageError> {
        self.stage_local(id, None, Some(parent), next, share)
    }

    fn stage_local(
        &mut self,
        id: Digest,
        parent: Option<Digest>,
        recovery: Option<Digest>,
        next: Digest,
        share: &Digest,
    ) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        let current = record.active.as_ref().map(|g| g.id);
        if record.retired
            || record.aborted.contains(&next)
            || parent.or(recovery) == Some(next)
            || current == Some(next)
            || (recovery.is_none() && current != parent)
            || (recovery.is_some() && current == recovery)
        {
            return Err(conflict());
        }
        if let Some(g) = &record.candidate {
            if record.recovery_parent != recovery || g.id != next || &*g.share != share {
                return Err(conflict());
            }
        }
        record.recovery_parent = recovery;
        record.candidate = Some(Generation {
            id: next,
            share: Zeroizing::new(*share),
        });
        self.persist_epoch(id, &key, &record)
    }

    /// Replace the active generation at a caller-verified finalized cut.
    ///
    /// # Errors
    /// Fails unless the expected successor is staged or already active.
    pub fn activate_vault_epoch(
        &mut self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
    ) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        let current = record.active.as_ref().map(|g| g.id);
        if current == Some(next) {
            // Retry the directory barrier if a previous fsync failed.
            self.epoch_barrier()?;
            return Ok(());
        }
        if record.recovery_parent.or(current) != parent
            || record.candidate.as_ref().map(|g| g.id) != Some(next)
        {
            return Err(conflict());
        }
        record.active = record.candidate.take();
        record.recovery_parent = None;
        record.aborted.clear();
        self.persist_epoch(id, &key, &record)
    }

    /// Discard just the named candidate after a verified abort.
    ///
    /// # Errors
    /// Rejects a different candidate, an active generation or unreadable state.
    pub fn abort_vault_epoch(&mut self, id: Digest, next: Digest) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if record.active.as_ref().is_some_and(|g| g.id == next)
            || record.candidate.as_ref().is_some_and(|g| g.id != next)
        {
            return Err(conflict());
        }
        if record.retired || record.aborted.contains(&next) {
            self.epoch_barrier()?;
            return Ok(());
        }
        record.candidate = None;
        record.recovery_parent = None;
        record.aborted.push(next);
        self.persist_epoch(id, &key, &record)
    }

    /// Retrieve only the active share matching the verified chain.
    ///
    /// # Errors
    /// Missing, stale, staged or corrupt generations never yield shares.
    pub fn active_vault_epoch(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Zeroizing<[u8; 32]>, StorageError> {
        self.held_vault_epoch(id, expected)?.ok_or_else(conflict)
    }

    /// The same share, `None` when this device verifiably does not hold it.
    ///
    /// # Errors
    /// An unreadable journal, which says nothing about the share.
    pub fn held_vault_epoch(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, StorageError> {
        let _lock = self.epoch_lock(id)?;
        let record = self.epoch_journal(id, &*self.epoch_key()?)?;
        Ok(record
            .active
            .filter(|g| g.id == expected)
            .map(|g| g.share))
    }

    fn epoch_barrier(&self) -> Result<(), StorageError> {
        self.local_barrier(&self.epoch_dir()?)
    }

    pub(super) fn local_barrier(&self, dir: &std::path::Path) -> Result<(), StorageError> {
        std::fs::File::open(dir)?.sync_all()?;
        let tmp = dir.join("tmp");
        if tmp.try_exists()? {
            std::fs::File::open(tmp)?.sync_all()?;
        }
        std::fs::File::open(self.dir.parent().ok_or_else(conflict)?)?.sync_all()?;
        Ok(())
    }

    /// Read encrypted local intent and protocol secrets.
    ///
    /// # Errors
    /// Rejects unreadable state and device changes.
    pub fn read_vault_round(&self, id: Digest) -> Result<Option<Round>, StorageError> {
        let _lock = self.epoch_lock(id)?;
        Ok(self.epoch_journal(id, &*self.epoch_key()?)?.round)
    }

    /// Atomically persist opaque local intent and round secrets.
    ///
    /// # Errors
    /// Rejects empty or oversized state, retired deposits and storage errors.
    pub fn write_vault_round(&mut self, id: Digest, state: Round) -> Result<(), StorageError> {
        if state.is_empty() || state.len() > MAX_ROUND {
            return Err(conflict());
        }
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if record.retired {
            return Err(conflict());
        }
        record.round = Some(state);
        self.persist_epoch(id, &key, &record)
    }

    /// Clear the local intent while leaving share slots intact.
    ///
    /// # Errors
    /// Fails on unreadable state or a storage failure.
    pub fn clear_vault_round(&mut self, id: Digest) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        record.round = None;
        self.persist_epoch(id, &key, &record)
    }

    /// Store the device's immediate stop for protected grant answers.
    /// Staging and activation retain this decision.
    ///
    /// # Errors
    /// Fails on retired deposits, unreadable state or a storage failure.
    pub fn set_vault_paused(&mut self, id: Digest, paused: bool) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if record.retired {
            return Err(conflict());
        }
        if record.paused == paused {
            return self.epoch_barrier();
        }
        record.paused = paused;
        self.persist_epoch(id, &key, &record)
    }

    /// Check the local grant stop before responding. An error must inhibit the answer.
    ///
    /// # Errors
    /// Fails on retired deposits and unreadable state.
    pub fn vault_paused(&self, id: Digest) -> Result<bool, StorageError> {
        let _lock = self.epoch_lock(id)?;
        let record = self.epoch_journal(id, &*self.epoch_key()?)?;
        if record.retired {
            return Err(conflict());
        }
        Ok(record.paused)
    }

    /// Inventory active material even if the corresponding payload was lost.
    ///
    /// # Errors
    /// Fails closed on unreadable journals and directory errors.
    pub fn vault_custody(&self) -> Result<Vec<VaultCustody>, StorageError> {
        let mut out = Vec::new();
        let key = self.epoch_key()?;
        for entry in std::fs::read_dir(self.epoch_dir()?)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|s| is_local_file(s)) else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                return Err(conflict());
            }
            let digest = name
                .strip_prefix("vault-local-")
                .and_then(|s| s.strip_suffix(".state"))
                .ok_or_else(conflict)?;
            let id = hex::decode(digest)
                .map_err(|_| conflict())?
                .try_into()
                .map_err(|_| conflict())?;
            let _lock = self.epoch_lock(id)?;
            let record = self.epoch_journal(id, &key)?;
            if !record.retired
                && (record.paused
                    || record.active.is_some()
                    || record.candidate.is_some()
                    || record.round.is_some())
            {
                out.push(VaultCustody {
                    id,
                    observed: record.observed,
                    round: record.round.is_some(),
                });
            }
        }
        Ok(out)
    }

    /// Associate existing custody with the first verified adopted block or base.
    ///
    /// # Errors
    /// Refuses a slot change, unreadable state or a storage failure.
    pub fn note_vault_custody(
        &mut self,
        id: Digest,
        height: u64,
        slot: Digest,
    ) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if let Some((_, previous)) = record.observed {
            return if previous == slot {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        if record.retired
            || (!record.paused
                && record.active.is_none()
                && record.candidate.is_none()
                && record.round.is_none())
        {
            return Ok(());
        }
        record.observed = Some((height, slot));
        self.persist_epoch(id, &key, &record)
    }

    /// Replace all material with an authenticated tombstone after a finalized replacement.
    ///
    /// # Errors
    /// Propagates device binding and storage failures.
    pub fn retire_vault_deposit(&mut self, id: Digest) -> Result<(), StorageError> {
        let _lock = self.epoch_lock(id)?;
        let key = self.epoch_key()?;
        self.epoch_journal(id, &key)?;
        self.persist_epoch(
            id,
            &key,
            &Journal {
                retired: true,
                ..Journal::default()
            },
        )
    }
}

use super::{writer_gone, StorageHandle, WriterMsg};

pub(super) struct Request(Box<dyn FnOnce(&mut OpenedWorkspace) + Send>);

impl Request {
    pub(super) fn run(self, ws: &mut OpenedWorkspace) {
        (self.0)(ws);
    }
}

impl StorageHandle {
    async fn epoch_request<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut OpenedWorkspace) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(f(ws));
        }));
        if !self.send_from_async(WriterMsg::VaultEpoch(req)).await {
            return Err(writer_gone());
        }
        rx.await.map_err(|_| writer_gone())?
    }

    fn epoch_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut OpenedWorkspace) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(f(ws));
        }));
        self.tx
            .send(WriterMsg::VaultEpoch(req))
            .map_err(|_| writer_gone())?;
        rx.recv().map_err(|_| writer_gone())?
    }
    /// Store a local grant stop or explicit resume before returning.
    ///
    /// # Errors
    /// Propagates writer loss, corruption and storage failures.
    pub fn set_vault_paused_blocking(&self, id: Digest, paused: bool) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.set_vault_paused(id, paused))
    }

    /// Read the local stop. An error must inhibit the answer.
    ///
    /// # Errors
    /// Propagates writer loss, corruption and storage failures.
    pub fn vault_paused_blocking(&self, id: Digest) -> Result<bool, StorageError> {
        self.epoch_blocking(move |ws| ws.vault_paused(id))
    }

    /// Inventory custody after queued writes finish.
    ///
    /// # Errors
    /// Propagates writer loss, corruption and storage failures.
    pub fn vault_custody_blocking(&self) -> Result<Vec<VaultCustody>, StorageError> {
        self.epoch_blocking(|ws| ws.vault_custody())
    }
    /// Bind existing custody to its verified adopted slot and height.
    ///
    /// # Errors
    /// Propagates writer loss, corruption and storage failures.
    pub fn note_vault_custody_blocking(
        &self,
        id: Digest,
        height: u64,
        slot: Digest,
    ) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.note_vault_custody(id, height, slot))
    }
    /// Stage a share against the active local epoch.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn stage_vault_epoch(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
        share: Material,
    ) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.stage_vault_epoch(id, parent, next, &share))
            .await
    }
    /// Stage a share against the active local epoch. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn stage_vault_epoch_blocking(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
        share: Material,
    ) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.stage_vault_epoch(id, parent, next, &share))
    }
    /// Stage after device recovery against the verified chain parent.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn stage_recovered_vault_epoch(
        &self,
        id: Digest,
        parent: Digest,
        next: Digest,
        share: Material,
    ) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.stage_recovered_vault_epoch(id, parent, next, &share))
            .await
    }
    /// Stage after device recovery against the verified chain parent. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn stage_recovered_vault_epoch_blocking(
        &self,
        id: Digest,
        parent: Digest,
        next: Digest,
        share: Material,
    ) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.stage_recovered_vault_epoch(id, parent, next, &share))
    }
    /// Activate a staged share at the verified cut.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn activate_vault_epoch(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
    ) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.activate_vault_epoch(id, parent, next))
            .await
    }
    /// Activate a staged share at the verified cut. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn activate_vault_epoch_blocking(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
    ) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.activate_vault_epoch(id, parent, next))
    }
    /// Discard an aborted generation.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn abort_vault_epoch(&self, id: Digest, next: Digest) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.abort_vault_epoch(id, next))
            .await
    }
    /// Discard an aborted generation. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn abort_vault_epoch_blocking(&self, id: Digest, next: Digest) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.abort_vault_epoch(id, next))
    }
    /// Read the authorized share.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn active_vault_epoch(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Material, StorageError> {
        self.epoch_request(move |ws| ws.active_vault_epoch(id, expected))
            .await
    }
    /// Read the authorized share. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn active_vault_epoch_blocking(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Material, StorageError> {
        self.epoch_blocking(move |ws| ws.active_vault_epoch(id, expected))
    }
    /// The authorized share, or `None` when it is not held. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss and storage failures.
    pub fn held_vault_epoch_blocking(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Option<Material>, StorageError> {
        self.epoch_blocking(move |ws| ws.held_vault_epoch(id, expected))
    }
    /// Save local protocol state.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn write_vault_round(&self, id: Digest, state: Round) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.write_vault_round(id, state))
            .await
    }
    /// Save local protocol state. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn write_vault_round_blocking(&self, id: Digest, state: Round) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.write_vault_round(id, state))
    }
    /// Read local protocol state.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn read_vault_round(&self, id: Digest) -> Result<Option<Round>, StorageError> {
        self.epoch_request(move |ws| ws.read_vault_round(id)).await
    }
    /// Read local protocol state. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn read_vault_round_blocking(&self, id: Digest) -> Result<Option<Round>, StorageError> {
        self.epoch_blocking(move |ws| ws.read_vault_round(id))
    }
    /// Forget local protocol state.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn clear_vault_round(&self, id: Digest) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.clear_vault_round(id)).await
    }
    /// Forget local protocol state. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn clear_vault_round_blocking(&self, id: Digest) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.clear_vault_round(id))
    }
    /// Retire custody after finalized replacement.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub async fn retire_vault_deposit(&self, id: Digest) -> Result<(), StorageError> {
        self.epoch_request(move |ws| ws.retire_vault_deposit(id))
            .await
    }
    /// Retire custody after finalized replacement. Waits for the writer.
    ///
    /// # Errors
    /// Propagates writer loss, journal conflicts and storage failures.
    pub fn retire_vault_deposit_blocking(&self, id: Digest) -> Result<(), StorageError> {
        self.epoch_blocking(move |ws| ws.retire_vault_deposit(id))
    }
}
