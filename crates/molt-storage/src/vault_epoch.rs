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
const SLOT: usize = 1 + 32 + 32;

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

#[derive(Default, PartialEq, Eq)]
struct Journal {
    active: Option<Generation>,
    candidate: Option<Generation>,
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
        Ok(Zeroizing::new(hkdf32(&*input, DOMAIN, &self.id)))
    }

    fn epoch_journal(&self, id: Digest, key: &Digest) -> Result<Journal, StorageError> {
        let file = match read_capped(&self.dir.join(file_name(id)), 256, WHAT) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Journal::default()),
            Err(e) => return Err(e.into()),
        };
        let plain = Zeroizing::new(unseal_blob(key, &id, &file, WHAT)?);
        if plain.len() != 2 * SLOT {
            return Err(conflict());
        }
        Ok(Journal {
            active: decode(&plain[..SLOT])?,
            candidate: decode(&plain[SLOT..])?,
        })
    }

    fn persist_epoch(
        &mut self,
        id: Digest,
        key: &Digest,
        record: &Journal,
    ) -> Result<(), StorageError> {
        let mut plain = Zeroizing::new([0u8; 2 * SLOT]);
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
        let blob = seal_blob(key, &id, &*plain, WHAT)?;
        let name = file_name(id);
        write_atomic(&self.dir, &name, &blob, true)?;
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
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if parent == Some(next) || record.active.as_ref().map(|g| g.id) != parent {
            return Err(conflict());
        }
        if let Some(g) = &record.candidate {
            if g.id != next || &*g.share != share {
                return Err(conflict());
            }
        }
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
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        let current = record.active.as_ref().map(|g| g.id);
        if current == Some(next) {
            // Retry the directory barrier if a previous fsync failed.
            std::fs::File::open(&self.dir)?.sync_all()?;
            return Ok(());
        }
        if current != parent || record.candidate.as_ref().map(|g| g.id) != Some(next) {
            return Err(conflict());
        }
        record.active = record.candidate.take();
        self.persist_epoch(id, &key, &record)
    }

    /// Discard just the named candidate after a verified abort.
    ///
    /// # Errors
    /// Rejects a different candidate, an active generation or unreadable state.
    pub fn abort_vault_epoch(&mut self, id: Digest, next: Digest) -> Result<(), StorageError> {
        let key = self.epoch_key()?;
        let mut record = self.epoch_journal(id, &key)?;
        if record.active.as_ref().is_some_and(|g| g.id == next)
            || record.candidate.as_ref().is_some_and(|g| g.id != next)
        {
            return Err(conflict());
        }
        if record.candidate.is_none() {
            std::fs::File::open(&self.dir)?.sync_all()?;
            return Ok(());
        }
        record.candidate = None;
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
        let record = self.epoch_journal(id, &*self.epoch_key()?)?;
        record
            .active
            .filter(|g| g.id == expected)
            .map(|g| g.share)
            .ok_or_else(conflict)
    }
}

use super::{writer_gone, StorageHandle, WriterMsg};
use tokio::sync::oneshot;

type Ack<T> = oneshot::Sender<Result<T, StorageError>>;

pub(super) enum Request {
    Stage(Digest, Option<Digest>, Digest, Material, Ack<()>),
    Activate(Digest, Option<Digest>, Digest, Ack<()>),
    Abort(Digest, Digest, Ack<()>),
    Read(Digest, Digest, Ack<Material>),
}

impl Request {
    pub(super) fn run(self, ws: &mut OpenedWorkspace) {
        match self {
            Self::Stage(id, parent, next, share, ack) => {
                let _ = ack.send(ws.stage_vault_epoch(id, parent, next, &share));
            }
            Self::Activate(id, parent, next, ack) => {
                let _ = ack.send(ws.activate_vault_epoch(id, parent, next));
            }
            Self::Abort(id, next, ack) => {
                let _ = ack.send(ws.abort_vault_epoch(id, next));
            }
            Self::Read(id, epoch, reply) => {
                let _ = reply.send(ws.active_vault_epoch(id, epoch));
            }
        }
    }
}

impl StorageHandle {
    async fn epoch_request<T>(
        &self,
        build: impl FnOnce(Ack<T>) -> Request,
    ) -> Result<T, StorageError> {
        let (tx, rx) = oneshot::channel();
        if !self
            .send_from_async(WriterMsg::VaultEpoch(Box::new(build(tx))))
            .await
        {
            return Err(writer_gone());
        }
        rx.await.map_err(|_| writer_gone())?
    }

    /// Wait for durable storage and readback before acknowledging a candidate.
    ///
    /// # Errors
    /// Propagates writer loss, stale parent, conflict and storage failures.
    pub async fn stage_vault_epoch(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
        share: Material,
    ) -> Result<(), StorageError> {
        self.epoch_request(|ack| Request::Stage(id, parent, next, share, ack))
            .await
    }

    /// Switch the local generation after the engine verifies the finalized cut.
    ///
    /// # Errors
    /// Propagates writer loss, stale parent, missing candidate and storage failures.
    pub async fn activate_vault_epoch(
        &self,
        id: Digest,
        parent: Option<Digest>,
        next: Digest,
    ) -> Result<(), StorageError> {
        self.epoch_request(|ack| Request::Activate(id, parent, next, ack))
            .await
    }

    /// Discard the matching candidate.
    ///
    /// # Errors
    /// Propagates writer loss, mismatched candidate and storage failures.
    pub async fn abort_vault_epoch(&self, id: Digest, next: Digest) -> Result<(), StorageError> {
        self.epoch_request(|ack| Request::Abort(id, next, ack))
            .await
    }

    /// Read the currently authorized generation.
    ///
    /// # Errors
    /// Fails if the writer, matching generation or local key is unavailable.
    pub async fn active_vault_epoch(
        &self,
        id: Digest,
        expected: Digest,
    ) -> Result<Material, StorageError> {
        self.epoch_request(|reply| Request::Read(id, expected, reply))
            .await
    }
}
