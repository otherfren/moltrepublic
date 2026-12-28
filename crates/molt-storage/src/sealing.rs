// SPDX-License-Identifier: GPL-3.0-or-later

//! S6 at-rest sealing (`docs_archive/storage/backup_restore_design.md` §5): the
//! recovery phrase is the credential; **sealed = no key material on disk**.
//!
//! The workspace key is HKDF-derivable from the phrase + the plaintext
//! manifest id, so sealing does not store a phrase-encrypted key copy —
//! it *removes* `keys/workspace.key` and `keys/seed.sealed` and marks the
//! manifest (`[crypto] sealed = "phrase"`, version raised to
//! `STORAGE_VERSION_SEALED` so older binaries refuse politely instead of
//! tripping over the keyless dir). Unsealing derives the key from the
//! typed phrase and **verifies it against the encrypted genesis frame**
//! (the Poly1305 tag is the real phrase check — a wrong phrase is a hard
//! error that changes nothing on disk), then re-seals the key material
//! under the local device key and restores the version floor.
//!
//! Verification-oracle note (design §5.1): deriving-and-trying against the
//! genesis frame exposes exactly the brute-force interface the AEAD already
//! gives an attacker holding the directory — nothing new. The phrase carries
//! 256-bit entropy, which is also why no memory-hard KDF is needed here
//! (`[crypto].kdf = "argon2id"` stays reserved for a possible future
//! weak-password mode, deliberately not built).
//!
//! Both operations take the workspace flock for their duration, so an OPEN
//! workspace (this process or another) can never be sealed or unsealed from
//! under its writer. Both verify the phrase BEFORE touching any file:
//! sealing must prove the caller holds the credential before deleting their
//! only other way in (encrypt-requires-phrase-proof).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use molt_core::{
    WorkspaceManifest, SEALED_DEVICE, SEALED_PHRASE, STORAGE_VERSION, STORAGE_VERSION_PRUNED,
    STORAGE_VERSION_SEALED,
};
use zeroize::Zeroizing;

use crate::StorageError;

/// Whether a manifest marks its directory as phrase-sealed at rest. Derived
/// from the directory (not from any session flag), so the state survives
/// restarts — `scan_workspaces` reports it through this one predicate.
pub fn is_sealed(manifest: &WorkspaceManifest) -> bool {
    manifest.crypto.sealed == SEALED_PHRASE
}

/// S7: a fetched-but-unopened backup stub — the directory holds the
/// verbatim `.molt.enc` blob and nothing else (no key material, no log);
/// opening runs the verified restore pipeline instead of an unseal.
pub fn is_restored(manifest: &WorkspaceManifest) -> bool {
    manifest.crypto.sealed == molt_core::SEALED_RESTORED
}

/// Seal a closed workspace at rest under its recovery phrase.
///
/// Verifies the phrase first (BIP-39 checksum, then an authenticated
/// decrypt of the genesis frame with the derived workspace key) — only
/// then removes the device-sealed key material (best-effort overwrite,
/// then unlink), marks the manifest `sealed = "phrase"` and raises its
/// version to [`STORAGE_VERSION_SEALED`]. Idempotent: re-sealing an
/// already-sealed directory (e.g. after a crash between the deletion and
/// the manifest write) converges to the sealed state.
///
/// Blocking (file I/O under the workspace flock) — call it off-actor or
/// from a synchronous handler that accepts the few file operations; the
/// crypto itself is one HKDF + one AEAD open (no Argon2, see module doc).
pub fn seal_at_rest(ws_dir: &Path, phrase: &str) -> Result<(), StorageError> {
    // cheap pre-checks before the LOCK is even created: is this a
    // workspace at all, and does the phrase pass its BIP-39 checksum
    // (typos fail here, before any file is touched)
    crate::read_manifest(ws_dir)?;
    let seed = Zeroizing::new(crate::seed_entropy(phrase)?);
    // hold the flock: an OPEN workspace must never lose its keys mid-run
    let _lock = crate::acquire_lock(ws_dir)?;
    // (re)read the manifest UNDER the lock — a copy taken before it could
    // be stale (a concurrently-closing engine's rename or version bump)
    // and writing it back below would silently revert those updates
    let manifest = crate::read_manifest(ws_dir)?;
    if manifest.version > crate::VERSION_NEWEST {
        return Err(StorageError::NewerVersion(manifest.version));
    }
    let id = crate::id_bytes(&manifest.workspace.id)?;
    let key = Zeroizing::new(crate::derive_workspace_key(&seed, &manifest.workspace.id));
    // proof-of-credential: the caller must hold the phrase BEFORE we delete
    // their only other way in
    verify_phrase_key(ws_dir, &id, &key)?;
    // a replace-restore or delete parked device-sealed copies of this very
    // workspace in `.trash`; they hold the same seed
    seal_trash_copies(ws_dir, &manifest.workspace.id, &id, &key)?;
    seal_dir(ws_dir, manifest, &id, &key)
}

/// The sealing proper of a dir whose phrase key is verified.
///
/// Point of no return: deletion first, manifest second — a crash in
/// between leaves a dir whose marker ("device") and key files disagree,
/// which `open_workspace` reports as honest corruption and `unseal_at_rest`
/// repairs (it rewrites both).
fn seal_dir(
    ws_dir: &Path,
    mut manifest: WorkspaceManifest,
    id: &[u8; 32],
    key: &[u8; 32],
) -> Result<(), StorageError> {
    strip_key_material(ws_dir, &manifest)?;
    // the materialized logo and the member avatars are republic CONTENT in
    // plaintext (applied images, mirrored out of the encrypted log for
    // display) — they must not stay readable in a sealed dir. Deleting it
    // is safe: the log replays it and `sync_logo_file` rebuilds the file at
    // the next open after a decrypt. The manifest (name, m/n) deliberately
    // stays — the Open screen lists sealed workspaces by their identity card.
    remove_logo_files(ws_dir)?;
    seal_prefs(ws_dir, key, id)?;
    crate::seal_plain_wiki_draft(ws_dir, key, id)?;
    manifest.crypto.sealed = SEALED_PHRASE.to_string();
    manifest.version = manifest.version.max(STORAGE_VERSION_SEALED);
    crate::write_manifest(ws_dir, &manifest)
}

/// Remove the device-sealed key files and the `tmp/` staging that may hold
/// a copy of one.
fn strip_key_material(ws_dir: &Path, manifest: &WorkspaceManifest) -> Result<(), StorageError> {
    // the parent too: O_NOFOLLOW guards the last component only, and a
    // planted `keys` symlink would steer the zero-fill into its target
    if fs::symlink_metadata(ws_dir.join("keys")).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(StorageError::BadFile("keys is a symlink - refusing to seal".to_string()));
    }
    secure_remove(&ws_dir.join(&manifest.crypto.key_file))?;
    secure_remove(&ws_dir.join("keys").join("seed.sealed"))?;
    // sweep the atomic-write staging dir: an unseal interrupted between
    // write_atomic's tmp write and its rename can leave a device-sealed key
    // blob under tmp/ (keys/workspace.key → tmp/keys_workspace.key) — key
    // material inside a dir that claims to hold none. tmp/ only ever holds
    // transient staging, so clearing it in a CLOSED (locked) workspace is
    // always safe and idempotent.
    remove_tmp_staging(ws_dir)
}

/// Seal every `.trash` copy of the workspace `ws_id`. A copy the phrase key
/// opens is sealed like the live dir (and stays recoverable by the phrase);
/// any other same-id copy still loses its key files.
fn seal_trash_copies(
    ws_dir: &Path,
    ws_id: &str,
    id: &[u8; 32],
    key: &[u8; 32],
) -> Result<(), StorageError> {
    let Some(root) = ws_dir.parent() else {
        return Ok(());
    };
    let Ok(rd) = fs::read_dir(root.join(".trash")) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        // DirEntry::file_type does not follow a planted symlink
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        if crate::read_manifest(&dir).map_or(true, |m| m.workspace.id != ws_id) {
            continue;
        }
        let _lock = crate::acquire_lock(&dir)?;
        let manifest = crate::read_manifest(&dir)?;
        if manifest.version <= crate::VERSION_NEWEST && verify_phrase_key(&dir, id, key).is_ok() {
            seal_dir(&dir, manifest, id, key)?;
        } else {
            strip_key_material(&dir, &manifest)?;
            tracing::warn!(dir = %dir.display(), "trash_copy=keys_stripped unverified=true");
        }
    }
    Ok(())
}

/// The content-bearing fields of [`crate::WorkspacePrefs`]: member handles,
/// topic names, local paths and hashes. A phrase-sealed dir keeps them in
/// [`crate::PREFS_SEALED_FILE`] only.
#[derive(Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct SealedPrefs {
    #[serde(default)]
    shared_files: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    shared_file_mtimes: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    read_cursors: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    forgotten_threads: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    local_copies: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    mirror_dir: String,
    #[serde(default)]
    last_seen: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    seat_caps: std::collections::BTreeMap<String, Vec<String>>,
}

impl SealedPrefs {
    /// Move the content out of `p` (its entries win); whether `p` changed.
    fn absorb(&mut self, p: &mut crate::WorkspacePrefs) -> bool {
        let mut taken = SealedPrefs::default();
        taken.swap(p);
        let changed = !taken.is_empty();
        self.fill(taken);
        changed
    }

    /// Put the content back into `p`; entries `p` already holds win.
    fn restore(mut self, p: &mut crate::WorkspacePrefs) {
        let mut newer = SealedPrefs::default();
        newer.swap(p);
        self.fill(newer);
        self.swap(p);
    }

    /// Exchange the content fields with `p`'s. No `..` here or below: a new
    /// pref does not compile until it is sorted into content or switch.
    fn swap(&mut self, p: &mut crate::WorkspacePrefs) {
        let SealedPrefs {
            shared_files,
            shared_file_mtimes,
            read_cursors,
            forgotten_threads,
            local_copies,
            mirror_dir,
            last_seen,
            seat_caps,
        } = self;
        let crate::WorkspacePrefs {
            format: _,
            version: _,
            s3_backup: _,
            last_backup: _,
            backup_mark: _,
            simulated_members: _,
            shared_files: p_shared_files,
            shared_file_mtimes: p_shared_file_mtimes,
            read_cursors: p_read_cursors,
            forgotten_threads: p_forgotten_threads,
            local_copies: p_local_copies,
            mirror_dir: p_mirror_dir,
            last_seen: p_last_seen,
            seat_caps: p_seat_caps,
            chain_lock: _,
            lock_unknown: _,
            branch_unknown: _,
            joined_at: _,
            dao_key: _,
        } = p;
        std::mem::swap(shared_files, p_shared_files);
        std::mem::swap(shared_file_mtimes, p_shared_file_mtimes);
        std::mem::swap(read_cursors, p_read_cursors);
        std::mem::swap(forgotten_threads, p_forgotten_threads);
        std::mem::swap(local_copies, p_local_copies);
        std::mem::swap(mirror_dir, p_mirror_dir);
        std::mem::swap(last_seen, p_last_seen);
        std::mem::swap(seat_caps, p_seat_caps);
    }

    /// Add `other`'s entries; they win.
    fn fill(&mut self, other: SealedPrefs) {
        let SealedPrefs {
            mut shared_files,
            mut shared_file_mtimes,
            mut read_cursors,
            mut forgotten_threads,
            mut local_copies,
            mirror_dir,
            mut last_seen,
            mut seat_caps,
        } = other;
        self.shared_files.append(&mut shared_files);
        self.shared_file_mtimes.append(&mut shared_file_mtimes);
        self.read_cursors.append(&mut read_cursors);
        self.forgotten_threads.append(&mut forgotten_threads);
        self.local_copies.append(&mut local_copies);
        self.last_seen.append(&mut last_seen);
        self.seat_caps.append(&mut seat_caps);
        if !mirror_dir.is_empty() {
            self.mirror_dir = mirror_dir;
        }
    }

    fn is_empty(&self) -> bool {
        *self == SealedPrefs::default()
    }
}

fn prefs_sealed_key(key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(crate::hkdf32(key, "molt-prefs-sealed", id))
}

/// The sealed prefs; absent, over the cap or not opening under `key` reads
/// as empty, any other read error is one.
fn read_sealed_prefs(ws_dir: &Path, key: &[u8; 32], id: &[u8; 32]) -> Result<SealedPrefs, StorageError> {
    use std::io::ErrorKind::{InvalidData, NotFound};
    let path = ws_dir.join(crate::PREFS_SEALED_FILE);
    let data = match crate::read_capped(&path, crate::READ_CAP_TOML, crate::PREFS_SEALED_FILE) {
        Ok(data) => data,
        Err(e) if matches!(e.kind(), NotFound | InvalidData) => return Ok(SealedPrefs::default()),
        Err(e) => return Err(e.into()),
    };
    let opened = crate::decrypt_state_file(&prefs_sealed_key(key, id), id, crate::PREFS_SEALED_SEGMENT, &data)
        .and_then(|plain| {
            serde_json::from_slice(&plain).map_err(|e| StorageError::Corrupt(e.to_string()))
        });
    Ok(opened.unwrap_or_else(|e| {
        tracing::warn!(dir = %ws_dir.display(), error = %e, "prefs_sealed=unreadable");
        SealedPrefs::default()
    }))
}

/// Move the content-bearing prefs into the sealed file (sealed file first,
/// stripped `prefs.toml` second: a crash in between loses nothing).
fn seal_prefs(ws_dir: &Path, key: &[u8; 32], id: &[u8; 32]) -> Result<(), StorageError> {
    let mut prefs = crate::load_prefs(ws_dir)?;
    let mut held = read_sealed_prefs(ws_dir, key, id)?;
    if !held.absorb(&mut prefs) {
        return Ok(());
    }
    let plain = serde_json::to_vec(&held)
        .map_err(|e| StorageError::Corrupt(format!("encoding {}: {e}", crate::PREFS_SEALED_FILE)))?;
    let frame = crate::encode_frame(&prefs_sealed_key(key, id), id, crate::PREFS_SEALED_SEGMENT, 0, &plain)?;
    crate::write_atomic(ws_dir, crate::PREFS_SEALED_FILE, &frame, true)?;
    crate::write_prefs(ws_dir, &prefs)
}

/// Merge the sealed prefs back into `prefs.toml`, then drop the sealed file.
fn unseal_prefs(ws_dir: &Path, key: &[u8; 32], id: &[u8; 32]) -> Result<(), StorageError> {
    let path = ws_dir.join(crate::PREFS_SEALED_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return Ok(());
    }
    let mut prefs = crate::load_prefs(ws_dir)?;
    read_sealed_prefs(ws_dir, key, id)?.restore(&mut prefs);
    crate::write_prefs(ws_dir, &prefs)?;
    fs::remove_file(&path)?;
    Ok(())
}

/// Unseal a phrase-sealed workspace: derive the workspace key from the
/// typed phrase, verify it against the encrypted genesis (wrong phrase =
/// hard [`StorageError::Crypto`], nothing changed on disk), re-seal
/// `keys/workspace.key` + `keys/seed.sealed` under the local device key,
/// set `sealed = "device"` and restore the manifest version floor
/// (pruned chain present → [`STORAGE_VERSION_PRUNED`], else
/// [`STORAGE_VERSION`]) so older binaries can open it again.
///
/// Also the repair path for a crash window that left the marker and the
/// key files disagreeing — it rewrites both from the verified phrase.
pub fn unseal_at_rest(root: &Path, ws_dir: &Path, phrase: &str) -> Result<(), StorageError> {
    // cheap pre-checks before the LOCK is created (see seal_at_rest)
    crate::read_manifest(ws_dir)?;
    let seed = Zeroizing::new(crate::seed_entropy(phrase)?);
    let _lock = crate::acquire_lock(ws_dir)?;
    // (re)read under the lock — the pre-lock copy could be stale and its
    // write-back below would revert concurrent manifest updates
    let mut manifest = crate::read_manifest(ws_dir)?;
    if manifest.version > crate::VERSION_NEWEST {
        return Err(StorageError::NewerVersion(manifest.version));
    }
    let id = crate::id_bytes(&manifest.workspace.id)?;
    let key = Zeroizing::new(crate::derive_workspace_key(&seed, &manifest.workspace.id));
    // the Poly1305 tag of the genesis frame IS the real phrase verification
    verify_phrase_key(ws_dir, &id, &key)?;
    // prefs first: a crash after it leaves a dir still marked sealed, which
    // a second decrypt converges
    unseal_prefs(ws_dir, &key, &id)?;
    // re-seal the key material under the local device key (keys first,
    // manifest second: a crash in between leaves the dir marked sealed
    // with keys present — a second decrypt converges it)
    let device_key = crate::load_or_create_device_key(&crate::device_key_path(root))?;
    let sealed_key = crate::seal_workspace_key(&device_key, &id, &key)?;
    crate::write_atomic(ws_dir, "keys/workspace.key", &sealed_key, true)?;
    let sealed_seed = crate::seal_seed_entropy(&device_key, &id, &seed)?;
    crate::write_atomic(ws_dir, "keys/seed.sealed", &sealed_seed, true)?;
    manifest.version = chain_version_floor(ws_dir, &key, &id);
    manifest.crypto.sealed = SEALED_DEVICE.to_string();
    crate::write_manifest(ws_dir, &manifest)
}

/// Authenticated decrypt of the genesis frame (segment 1, seq 1) with the
/// phrase-derived key — succeeds iff the phrase is THIS workspace's.
fn verify_phrase_key(ws_dir: &Path, id: &[u8; 32], key: &[u8; 32]) -> Result<(), StorageError> {
    // a compacted log keeps its genesis under segment 1's DEK (or in the
    // snapshot only) — the key TABLE, sealed under the workspace key with
    // the id as AAD, is then the proof the phrase is this workspace's
    // (review 2026-08-26: the frame-1 check refused every compacted
    // republic's seal as "phrase does not match")
    match crate::segkeys::read_table(ws_dir, key, id) {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(StorageError::NewerVersion(v)) => return Err(StorageError::NewerVersion(v)),
        Err(_) => {
            return Err(StorageError::Crypto(
                "the recovery phrase does not match this workspace".to_string(),
            ))
        }
    }
    let data = crate::read_capped(&ws_dir.join("log").join(crate::segment_name(1)), crate::READ_CAP_SEGMENT, "log segment")?;
    // (the decrypted genesis is zeroized on drop; no table = segment 1 is
    // under the workspace key, so both key slots are the phrase's key)
    crate::decrypt_genesis_frame(&data, key, key, id).map_err(|f| match f {
        crate::GenesisFault::NoFrame => {
            StorageError::Corrupt("workspace has no genesis frame".to_string())
        }
        crate::GenesisFault::Auth => {
            StorageError::Crypto("the recovery phrase does not match this workspace".to_string())
        }
    })?;
    Ok(())
}

/// The manifest version floor a decrypted workspace returns to, decided by
/// `chain.state`:
///
/// * absent → [`STORAGE_VERSION`] (pre-chain / freshly founded);
/// * readable FULL chain → [`STORAGE_VERSION`] (old binaries read it fine);
/// * readable PRUNED chain → [`STORAGE_VERSION_PRUNED`] (the WP4b gate);
/// * **present but unreadable** (torn, tampered, newer layout) →
///   [`STORAGE_VERSION_PRUNED`], the CONSERVATIVE answer: the file might be
///   a pruned chain, and dropping the floor would let a pre-pruning binary
///   run a pruned republic chainless — the state fork the version gate
///   exists to hard-stop. Over-describing only costs an old binary a
///   polite refusal.
fn chain_version_floor(ws_dir: &Path, key: &[u8; 32], id: &[u8; 32]) -> u32 {
    if let Some(wall) = crate::read_chain_at(ws_dir, key, id).ok().and_then(|(c, b)| crate::chain_wall(c.as_ref(), &b)) {
        return wall;
    }
    // the lock ran here: an older binary would ignore its promises
    if ws_dir.join(crate::CHAIN_LOCK_FILE).exists() {
        return molt_core::STORAGE_VERSION_LOCK;
    }
    // the marker without the file (amnesia, B-F6) - only where the chain
    // runs the mode: v0.1.1 set it on EVERY import, and a stale one would
    // wall a plain workspace off from v0.1.0 (D1)
    if let Some(mut prefs) = crate::load_prefs(ws_dir).ok().filter(|p| p.chain_lock) {
        let runs = crate::read_chain_at(ws_dir, key, id).is_ok_and(|(c, b)| crate::chain_runs_lock(c.as_ref(), &b));
        if runs {
            return molt_core::STORAGE_VERSION_LOCK;
        }
        prefs.chain_lock = false;
        if let Err(e) = crate::write_prefs(ws_dir, &prefs) {
            tracing::warn!(error = %e, "stale lock marker not cleared");
        }
    }
    // a log under per-segment keys is PRUNED-class too: a pre-WP4a binary
    // cannot replay it (it would report corruption instead of "newer")
    if ws_dir.join(crate::segkeys::KEYS_FILE).exists() {
        return STORAGE_VERSION_PRUNED;
    }
    match crate::read_chain_at(ws_dir, key, id) {
        // absent, or a readable FULL chain
        Ok((None, _)) => STORAGE_VERSION,
        // a readable PRUNED chain — or any fault on a present file
        Ok((Some(_), _)) | Err(_) => STORAGE_VERSION_PRUNED,
    }
}

/// Remove every materialized `logo.*` and `avatar-*` file (plaintext
/// republic content mirrored out of the encrypted log; rebuilt by
/// `sync_logo_file` / `sync_avatar_files` at the next open after a decrypt).
fn remove_logo_files(ws_dir: &Path) -> Result<(), StorageError> {
    let Ok(rd) = fs::read_dir(ws_dir) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("logo.") || name.starts_with("avatar-") {
            secure_remove(&entry.path())?;
        }
    }
    Ok(())
}

/// Scrub the atomic-write staging dir (`tmp/`). `write_atomic` stages every
/// write there (`keys/workspace.key` → `tmp/keys_workspace.key`) and renames
/// into place; an unseal interrupted between the tmp write and the rename can
/// leave a device-sealed key blob behind — key material inside a sealed dir.
/// `tmp/` only ever holds transient staging, so overwrite-then-unlinking
/// every file in a CLOSED (flock-held) workspace is safe and idempotent.
fn remove_tmp_staging(ws_dir: &Path) -> Result<(), StorageError> {
    let rd = match fs::read_dir(ws_dir.join("tmp")) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_file() {
            secure_remove(&path)?;
        }
    }
    Ok(())
}

/// Best-effort overwrite-then-unlink (design §5.1). Honest limits: on
/// modern filesystems/SSDs (journaling, wear leveling, snapshots) the
/// overwrite is not guaranteed to reach the old blocks — the threat model
/// is the synced/backed-up workspace directory, same as the rest of
/// storage. A missing file is fine (idempotent re-seal after a crash
/// window); a file that cannot be REMOVED is a hard error (key material
/// would stay behind while the manifest claims sealed).
fn secure_remove(path: &Path) -> Result<(), StorageError> {
    // NEVER through a symlink: a planted link (`logo.png` → a key elsewhere)
    // would have the zero-fill land on its target. The link itself is
    // removed; the open below refuses to follow one that appears in between
    match fs::symlink_metadata(path) {
        Ok(md) => {
            if !md.file_type().is_symlink() {
                let nofollow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
                    .expect("O_NOFOLLOW fits an open flag");
                if let Ok(mut f) = OpenOptions::new()
                    .write(true)
                    .custom_flags(nofollow)
                    .open(path)
                {
                    let len = usize::try_from(md.len()).unwrap_or(0).min(1 << 20);
                    let _ = f.write_all(&vec![0u8; len]);
                    let _ = f.sync_all();
                }
            }
            fs::remove_file(path)?;
            // make the unlink itself durable BEFORE the manifest is marked
            // sealed: without the parent-dir fsync a power loss could keep
            // the durably-sealed marker while resurrecting the key file —
            // key material riding along in every "sealed" backup, and no
            // path that ever notices (same rule as write_atomic's rename).
            // A FAILED barrier is a hard error, NOT a swallowed success: the
            // seal must not be reported durable when the unlink might not be.
            if let Some(parent) = path.parent() {
                fsync_dir(parent)?;
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// fsync a directory so an unlink/rename within it survives a power loss.
/// Both the open and the sync are propagated — a durability barrier that
/// silently failed would let a `sealed` marker outlive the key file it was
/// supposed to have durably removed (finding: a failed barrier read as
/// success). Overwriting the file's contents stays best-effort; *removing*
/// it durably does not.
fn fsync_dir(dir: &Path) -> Result<(), StorageError> {
    let d = fs::File::open(dir)?;
    d.sync_all()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests (design §8.2 — the red anchors of story 10)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        create_workspace, open_workspace, peek_genesis, read_manifest, read_sealed_seed,
        scan_workspaces, seed_entropy, StorageError,
    };
    use molt_core::{EventEnvelope, WorkspaceEvent};
    use std::path::PathBuf;

    fn founded() -> EventEnvelope {
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 42,
            by: "petra".to_string(),
            body: WorkspaceEvent::Founded {
                name: "Sealed Club".to_string(),
                rule_m: 2,
                rule_n: 3,
                member: "petra".to_string(),
                roster: vec!["petra".to_string(), "juno".to_string()],
                identities: Vec::new(),
                attestations: Vec::new(),
                republic_id: String::new(),
                agenda: "keep secrets".to_string(),
                relays: Vec::new(),
                features: None,
            },
        }
    }

    /// Create a workspace under `root` and return `(dir, phrase, id)`.
    fn make_ws(root: &Path) -> (PathBuf, String, String) {
        let phrase = crate::generate_seed_phrase().expect("gen");
        let seed = seed_entropy(&phrase).expect("entropy");
        let ws = create_workspace(root, &seed, &founded()).expect("create");
        let dir = ws.dir().to_path_buf();
        let id = ws.manifest.workspace.id.clone();
        drop(ws); // release the LOCK
        (dir, phrase, id)
    }

    /// The at-rest-relevant bytes of a workspace dir (manifest, key files,
    /// log), for "nothing changed" assertions. The LOCK is excluded on
    /// purpose: taking the flock rewrites its pid note.
    fn state_fingerprint(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for rel in ["manifest.toml", "keys/workspace.key", "keys/seed.sealed", "log/000001.mlog"] {
            out.push((rel.to_string(), crate::read_capped(&dir.join(rel), crate::READ_CAP_SEGMENT, rel).unwrap_or_default()));
        }
        out
    }

    /// A manifest is plaintext anyone syncing the dir (or the cover sheet
    /// of an imported blob) can write; `key_file` is joined and, at a seal,
    /// zero-filled and unlinked. Only the canonical path is honoured — a
    /// foreign one is refused before anything is touched (review 2026-08-25).
    #[test]
    fn a_manifest_naming_a_foreign_key_file_is_refused_untouched() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let victim = tmp.path().join("id_ed25519");
        std::fs::write(&victim, b"precious").expect("victim");
        let manifest_path = dir.join("manifest.toml");
        let text = std::fs::read_to_string(&manifest_path).expect("manifest");
        assert!(text.contains("keys/workspace.key"));
        std::fs::write(
            &manifest_path,
            text.replace("keys/workspace.key", victim.to_str().expect("utf8")),
        )
        .expect("rewrite");
        assert!(read_manifest(&dir).is_err(), "a foreign key_file is refused");
        assert!(seal_at_rest(&dir, &phrase).is_err(), "the seal refuses");
        assert_eq!(std::fs::read(&victim).expect("victim"), b"precious");
    }

    /// The seal removes a planted symlink AS A LINK — its target is never
    /// zero-filled or unlinked.
    #[test]
    fn sealing_never_follows_a_planted_symlink() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let victim = tmp.path().join("secret.txt");
        std::fs::write(&victim, b"keep").expect("victim");
        std::os::unix::fs::symlink(&victim, dir.join("logo.png")).expect("link");
        seal_at_rest(&dir, &phrase).expect("seal");
        assert_eq!(std::fs::read(&victim).expect("victim"), b"keep");
        assert!(
            std::fs::symlink_metadata(dir.join("logo.png")).is_err(),
            "the link itself is gone"
        );
    }

    /// `O_NOFOLLOW` guards the last path component only: a planted `keys`
    /// symlink is refused outright, its target untouched.
    #[test]
    fn sealing_refuses_a_symlinked_keys_dir() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::rename(dir.join("keys"), &elsewhere).expect("move keys");
        std::os::unix::fs::symlink(&elsewhere, dir.join("keys")).expect("link");
        let before = std::fs::read(elsewhere.join("workspace.key")).expect("key");
        assert!(seal_at_rest(&dir, &phrase).is_err(), "refused");
        assert_eq!(std::fs::read(elsewhere.join("workspace.key")).expect("key"), before);
    }

    /// A migrated log SEALS at all (the phrase check read frame 1 under
    /// the workspace key, which a compacted log no longer uses — review
    /// 2026-08-26) and keeps the PRUNED version gate across the round
    /// trip (S4): a pre-WP4a binary must be told "newer", not "corrupt".
    #[test]
    fn a_migrated_log_seals_unseals_and_keeps_the_pruned_gate() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        {
            let (mut ws, _) = open_workspace(&dir).expect("open");
            ws.migrate_to_segment_keys().expect("migrate");
        }
        seal_at_rest(&dir, &phrase).expect("seal");
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(
            read_manifest(&dir).expect("manifest").version,
            molt_core::STORAGE_VERSION_PRUNED
        );
    }

    /// B-F6/D1: a lock marker without the file keeps version 4 through a
    /// seal round trip only where the chain runs Strict Order Mode; on a
    /// plain chain (v0.1.1 marked EVERY import) it is cleared, so v0.1.0
    /// still opens the workspace.
    #[test]
    fn a_lock_marker_keeps_version_four_only_where_the_chain_runs_the_mode() {
        for runs in [false, true] {
            let tmp = tempfile::tempdir().expect("tmp");
            let root = tmp.path().join("workspaces");
            let (dir, phrase, _id) = make_ws(&root);
            if runs {
                let (ws, _) = open_workspace(&dir).expect("open");
                let block = molt_core::ChainBlock {
                    height: 1,
                    prev: String::new(),
                    change: molt_core::ChainChange::Applied {
                        proposal_id: 1,
                        surface: molt_core::Surface::Organization,
                        payload: serde_json::json!({ "op": "set_features", "value": "chain-lock memory" }),
                    },
                    sigs: Vec::new(),
                };
                ws.write_chain(None, &[block]).expect("chain");
            }
            let mut prefs = crate::read_prefs(&dir);
            prefs.chain_lock = true;
            crate::write_prefs(&dir, &prefs).expect("prefs");
            seal_at_rest(&dir, &phrase).expect("seal");
            unseal_at_rest(&root, &dir, &phrase).expect("unseal");
            let version = read_manifest(&dir).expect("manifest").version;
            assert_eq!(version == molt_core::STORAGE_VERSION_LOCK, runs, "runs={runs}: version {version}");
            assert_eq!(crate::read_prefs(&dir).chain_lock, runs, "runs={runs}: the marker");
        }
    }

    /// Sealing keeps a feature's wall, unsealing returns to it.
    #[test]
    fn seal_and_unseal_keep_the_wall() {
        keeps_wall("consulate", molt_core::STORAGE_VERSION_CONSULATE);
        keeps_wall("diplomacy", molt_core::STORAGE_VERSION_DIPLOMACY);
        keeps_wall("consulate-bots", molt_core::STORAGE_VERSION_CONSULATE_BOTS);
    }

    fn keeps_wall(feature: &str, wall: u32) {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        {
            let (mut ws, _) = open_workspace(&dir).expect("open");
            let block = molt_core::ChainBlock {
                height: 1,
                prev: String::new(),
                change: molt_core::ChainChange::Applied {
                    proposal_id: 1,
                    surface: molt_core::Surface::Organization,
                    payload: serde_json::json!({ "op": "set_features", "value": feature }),
                },
                sigs: Vec::new(),
            };
            ws.write_chain_walled(None, &[block], false).expect("chain");
        }
        let version = || read_manifest(&dir).expect("manifest").version;
        seal_at_rest(&dir, &phrase).expect("seal");
        assert_eq!(version(), wall);
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(version(), wall);
        open_workspace(&dir).expect("this build opens it");
    }

    /// B-F3: a lock file whose version raise never reached the disk is
    /// healed at the next open.
    #[test]
    fn a_lock_file_raises_the_version_at_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, _phrase, _id) = make_ws(&root);
        std::fs::write(dir.join(crate::CHAIN_LOCK_FILE), b"held").expect("plant");
        assert!(read_manifest(&dir).expect("manifest").version < molt_core::STORAGE_VERSION_LOCK);
        let _ = open_workspace(&dir).expect("open");
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_LOCK);
    }

    #[test]
    fn seal_removes_key_material_and_scan_reports_encrypted() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, id) = make_ws(&root);
        assert!(dir.join("keys/workspace.key").exists());
        assert!(dir.join("keys/seed.sealed").exists());

        seal_at_rest(&dir, &phrase).expect("seal");

        // design §8.2 test 4: NO key material while sealed
        assert!(!dir.join("keys/workspace.key").exists(), "workspace.key removed");
        assert!(!dir.join("keys/seed.sealed").exists(), "seed.sealed removed");
        assert_eq!(read_sealed_seed(&root, &dir, &id), None, "no phrase to show");
        assert!(peek_genesis(&root, &dir, &id).is_none(), "no roster to peek");

        // the marker + version gate are on disk
        let m = read_manifest(&dir).expect("manifest");
        assert!(is_sealed(&m));
        assert_eq!(m.version, STORAGE_VERSION_SEALED);

        // design §8.2 test 1: the state is derived from the directory — a
        // FRESH scan (≈ restart) reports it, no session memory involved
        let entries = scan_workspaces(&root);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].info().encrypted, "scan derives encrypted from the dir");

        // …and open refuses with the TYPED sealed error (mapped to
        // MoltError::WorkspaceEncrypted, so every frontend routes it to
        // the decrypt flow even when its session flag is stale)
        match open_workspace(&dir) {
            Err(StorageError::Sealed(sealed_id)) => assert_eq!(sealed_id, id),
            other => panic!("expected Sealed, got {:?}", other.map(|_| ())),
        }
    }

    /// Story 9 × story 10: exporting a phrase-sealed dir refuses on the
    /// marker with the TYPED sealed error (design §5 — the blob would need
    /// the phrase-derived key, which is not on disk).
    #[test]
    fn a_sealed_dir_refuses_export_honestly() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, id) = make_ws(&root);
        seal_at_rest(&dir, &phrase).expect("seal");
        let mut out = Vec::new();
        match crate::export::export_dir(
            &root,
            &dir,
            &crate::export::ExportKey::Passphrase(zeroize::Zeroizing::new(
                "long enough passphrase".to_string(),
            )),
            &mut out,
        ) {
            Err(StorageError::Sealed(sealed_id)) => assert_eq!(sealed_id, id),
            other => panic!("expected Sealed, got {other:?}"),
        }
        assert!(out.is_empty(), "not a single blob byte written");
    }

    /// An unseal interrupted between `write_atomic`'s tmp write and its
    /// rename leaves a device-sealed key blob under `tmp/` (write_atomic
    /// maps `keys/workspace.key` → `tmp/keys_workspace.key`). Sealing must
    /// sweep it: key material must not survive inside a dir claiming to
    /// hold none.
    #[test]
    fn sealing_sweeps_stale_tmp_key_blobs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        // plant staging blobs exactly as an interrupted write_atomic would
        let staging = dir.join("tmp");
        fs::create_dir_all(&staging).expect("tmp dir");
        fs::write(staging.join("keys_workspace.key"), b"stale device-sealed key blob")
            .expect("plant key blob");
        fs::write(staging.join("keys_seed.sealed"), b"stale sealed seed blob")
            .expect("plant seed blob");

        seal_at_rest(&dir, &phrase).expect("seal");

        // not one key blob remains under tmp/ in a sealed dir
        assert!(!staging.join("keys_workspace.key").exists(), "stale key blob swept");
        assert!(!staging.join("keys_seed.sealed").exists(), "stale seed blob swept");
        let leftover: Vec<String> = fs::read_dir(&staging)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(leftover.is_empty(), "tmp/ holds no staging material, found {leftover:?}");
    }

    /// The materialized plaintext logo is republic content — it must not
    /// stay readable in a sealed dir (it is rebuilt from the log at the
    /// next open after a decrypt). A member's avatar is exactly the same
    /// class of content and leaves with it.
    #[test]
    fn sealing_removes_the_plaintext_logo() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        fs::write(dir.join("logo.png"), b"the republic's face").expect("logo");
        fs::write(dir.join("avatar-petra-0123456789abcdef.png"), b"a member's face")
            .expect("avatar");
        seal_at_rest(&dir, &phrase).expect("seal");
        assert!(!dir.join("logo.png").exists(), "content removed while sealed");
        assert!(
            !dir.join("avatar-petra-0123456789abcdef.png").exists(),
            "a member picture is republic content too"
        );
    }

    /// A damaged (present-but-unreadable) chain.state must keep the PRUNED
    /// floor on unseal: the file might be a pruned chain, and dropping to
    /// the base version would let a pre-pruning binary run the republic
    /// chainless — over-describing only costs an old binary a refusal.
    #[test]
    fn a_damaged_chain_state_keeps_the_conservative_pruned_floor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        seal_at_rest(&dir, &phrase).expect("seal");
        fs::write(dir.join("chain.state"), b"torn garbage").expect("damage");
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(
            read_manifest(&dir).expect("m").version,
            STORAGE_VERSION_PRUNED,
            "unreadable chain.state must not drop the version floor"
        );
    }

    #[test]
    fn seal_with_wrong_phrase_is_refused_and_deletes_nothing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, _phrase, _id) = make_ws(&root);
        let before = state_fingerprint(&dir);

        // design §8.2 test 6: encrypt requires proof — a VALID BIP-39
        // phrase that is not this workspace's is refused
        let foreign = crate::generate_seed_phrase().expect("gen");
        match seal_at_rest(&dir, &foreign) {
            Err(StorageError::Crypto(_)) => {}
            other => panic!("expected Crypto, got {other:?}"),
        }
        assert_eq!(state_fingerprint(&dir), before, "nothing deleted, nothing changed");
        assert!(!is_sealed(&read_manifest(&dir).expect("manifest")));

        // a typo'd phrase fails the BIP-39 checksum before any crypto
        match seal_at_rest(&dir, "amber basalt cedar") {
            Err(StorageError::BadSeed(_)) => {}
            other => panic!("expected BadSeed, got {other:?}"),
        }
        assert_eq!(state_fingerprint(&dir), before);
    }

    #[test]
    fn unseal_with_wrong_phrase_is_a_hard_error_and_stays_sealed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        seal_at_rest(&dir, &phrase).expect("seal");
        let before = state_fingerprint(&dir);

        // design §8.2 test 2: wrong (valid BIP-39) phrase → Crypto error,
        // dir unchanged
        let foreign = crate::generate_seed_phrase().expect("gen");
        match unseal_at_rest(&root, &dir, &foreign) {
            Err(StorageError::Crypto(_)) => {}
            other => panic!("expected Crypto, got {other:?}"),
        }
        assert_eq!(state_fingerprint(&dir), before, "still sealed, nothing changed");
        assert!(is_sealed(&read_manifest(&dir).expect("manifest")));

        // typo'd phrase → BIP-39 checksum error before any file is touched
        match unseal_at_rest(&root, &dir, "amber basalt cedar") {
            Err(StorageError::BadSeed(_)) => {}
            other => panic!("expected BadSeed, got {other:?}"),
        }
        assert_eq!(state_fingerprint(&dir), before);
    }

    #[test]
    fn unseal_with_the_right_phrase_restores_keys_floor_and_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, id) = make_ws(&root);
        seal_at_rest(&dir, &phrase).expect("seal");

        // design §8.2 test 3
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        let m = read_manifest(&dir).expect("manifest");
        assert!(!is_sealed(&m));
        assert_eq!(m.version, STORAGE_VERSION, "version floor restored");
        // the key material is back and device-unsealable
        assert_eq!(read_sealed_seed(&root, &dir, &id).as_deref(), Some(phrase.as_str()));
        let genesis = peek_genesis(&root, &dir, &id).expect("peek");
        assert!(matches!(genesis.body, WorkspaceEvent::Founded { ref name, .. } if name == "Sealed Club"));
        // …and a full open replays the history
        let (ws, loaded) = open_workspace(&dir).expect("open");
        assert_eq!(ws.next_seq, 2);
        assert_eq!(loaded.tail.len(), 1);
        // a fresh scan agrees
        assert!(!scan_workspaces(&root)[0].info().encrypted);
    }

    #[test]
    fn seal_and_unseal_preserve_the_pruned_version_floor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        // prune the chain through the real writer wiring (raises to v2)
        let (ws, _loaded) = open_workspace(&dir).expect("open");
        let blob = molt_core::CheckpointState {
            founding_name: "t".to_string(),
            rule_m: 1,
            rule_n: 1,
            founding_identities: Vec::new(),
            agenda: String::new(),
            founding_features: None,
            republic_id: String::new(),
            roster: Vec::new(),
            applied: Vec::new(),
            consumed_ids: Vec::new(),
            anchors: Vec::new(),
            member_relays: Vec::new(),
            upto: 0,
            relays: Vec::new(),
        };
        let handle = crate::start_writer(ws);
        assert!(handle.persist_chain_blocking(Some(blob), Vec::new()), "durable");
        handle.close(None);
        assert_eq!(read_manifest(&dir).expect("m").version, STORAGE_VERSION_PRUNED);

        seal_at_rest(&dir, &phrase).expect("seal");
        assert_eq!(read_manifest(&dir).expect("m").version, STORAGE_VERSION_SEALED);
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        // the floor comes back as PRUNED, not base — an old binary must
        // still refuse to run chainless on the pruned view
        assert_eq!(read_manifest(&dir).expect("m").version, STORAGE_VERSION_PRUNED);
        assert!(open_workspace(&dir).is_ok(), "this build reopens it fine");
    }

    #[test]
    fn a_locked_open_workspace_refuses_sealing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let (_ws, _loaded) = open_workspace(&dir).expect("open holds the LOCK");
        match seal_at_rest(&dir, &phrase) {
            Err(StorageError::Busy(_)) => {}
            other => panic!("expected Busy, got {other:?}"),
        }
    }

    /// Design §8.2 test 7 (golden-fixture style): the sealed manifest sits
    /// at [`STORAGE_VERSION_SEALED`]; an older reader — whose gate is
    /// `version > its own max` — refuses politely. This build's own gate
    /// demonstrates the mechanism one version up.
    #[test]
    fn the_version_gate_stops_older_readers_politely() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        seal_at_rest(&dir, &phrase).expect("seal");
        // sealing must be above every version an older binary accepts
        const {
            assert!(STORAGE_VERSION_SEALED > STORAGE_VERSION_PRUNED);
        }
        // simulate a manifest one capability ahead of THIS build
        let mut m = read_manifest(&dir).expect("m");
        m.version = crate::VERSION_NEWEST + 1;
        let text = toml::to_string_pretty(&m).expect("render");
        fs::write(dir.join("manifest.toml"), text).expect("write");
        match open_workspace(&dir) {
            Err(StorageError::NewerVersion(v)) => assert_eq!(v, crate::VERSION_NEWEST + 1),
            other => panic!("expected NewerVersion, got {:?}", other.map(|_| ())),
        }
        match seal_at_rest(&dir, &phrase) {
            Err(StorageError::NewerVersion(_)) => {}
            other => panic!("sealing a too-new dir must refuse, got {other:?}"),
        }
        match unseal_at_rest(&root, &dir, &phrase) {
            Err(StorageError::NewerVersion(_)) => {}
            other => panic!("unsealing a too-new dir must refuse, got {other:?}"),
        }
    }

    /// Zero-migration: a pre-S6 manifest (no `sealed` field at all) parses
    /// as device-sealed, scans as unencrypted and opens unchanged.
    #[test]
    fn old_unsealed_dirs_keep_working_untouched() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, _phrase, _id) = make_ws(&root);
        // strip the `sealed` line: the manifest a pre-S6 binary wrote
        let text = fs::read_to_string(dir.join("manifest.toml")).expect("read");
        assert!(text.contains("sealed"), "new manifests carry the marker");
        let stripped: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("sealed"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("manifest.toml"), stripped).expect("write");

        let m = read_manifest(&dir).expect("manifest");
        assert_eq!(m.crypto.sealed, SEALED_DEVICE, "serde default = device");
        assert!(!is_sealed(&m));
        assert_eq!(m.version, STORAGE_VERSION, "version untouched — no gate change");
        assert!(!scan_workspaces(&root)[0].info().encrypted);
        assert!(open_workspace(&dir).is_ok(), "opens exactly as before");
    }

    /// The parent-dir fsync is the durability barrier that stops a power
    /// loss from resurrecting a deleted key file under a "sealed" marker.
    /// A FAILED barrier must propagate, never report a silent success —
    /// fault-injecting a real fsync error is impractical, so this pins the
    /// error-propagation shape: an existing dir syncs, a missing one errors.
    #[test]
    fn fsync_dir_propagates_a_failed_barrier() {
        let tmp = tempfile::tempdir().expect("tmp");
        fsync_dir(tmp.path()).expect("an existing dir fsyncs cleanly");
        assert!(
            fsync_dir(&tmp.path().join("does-not-exist")).is_err(),
            "a barrier that cannot open its dir must surface the error, not swallow it"
        );
    }

    /// The crash window between key deletion and the manifest write leaves
    /// marker and key files disagreeing: open reports honest corruption
    /// (never a guess), unseal repairs.
    #[test]
    fn a_half_sealed_dir_is_honest_corruption_and_unseal_repairs_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        // simulate the crash: keys gone, manifest still says "device"
        fs::remove_file(dir.join("keys/workspace.key")).expect("rm key");
        fs::remove_file(dir.join("keys/seed.sealed")).expect("rm seed");
        match open_workspace(&dir) {
            Err(StorageError::BadFile(msg)) => {
                assert!(msg.contains("key material"), "honest reason, got: {msg}")
            }
            other => panic!("expected BadFile, got {:?}", other.map(|_| ())),
        }
        // the phrase repairs the dir either way
        unseal_at_rest(&root, &dir, &phrase).expect("repair");
        assert!(open_workspace(&dir).is_ok());
    }

    /// Content-bearing prefs (handles, topics, local paths, hashes).
    fn content_prefs(dir: &Path) -> crate::WorkspacePrefs {
        let mut p = crate::read_prefs(dir);
        p.s3_backup = true;
        p.last_seen.insert("juno".to_string(), 1_700_000_000);
        p.seat_caps.insert("kepler".to_string(), vec!["molt-restore-consent-v2".to_string()]);
        p.read_cursors.insert("topic:secret-plans".to_string(), "00".repeat(16));
        p.forgotten_threads.insert("old-quarrel".to_string(), "11".repeat(16));
        p.shared_files.insert("ab".repeat(16), "/home/petra/plans.pdf".to_string());
        p.shared_file_mtimes.insert("ab".repeat(16), 7);
        p.local_copies.insert("cd".repeat(32), "/home/petra/dl/x.pdf".to_string());
        p.mirror_dir = "/srv/mirror-petra".to_string();
        crate::write_prefs(dir, &p).expect("prefs");
        p
    }

    /// A sealed dir hides the roster (design §5.2): no member handle, topic
    /// name or local path stays readable in `prefs.toml`; unsealing brings
    /// the seat's local state back unchanged.
    #[test]
    fn sealing_hides_the_content_bearing_prefs_and_unsealing_restores_them() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let before = content_prefs(&dir);
        seal_at_rest(&dir, &phrase).expect("seal");
        let mut plain = Vec::new();
        for entry in walk(&dir) {
            plain.extend(fs::read(&entry).unwrap_or_default());
        }
        let plain = String::from_utf8_lossy(&plain);
        for needle in ["juno", "kepler", "secret-plans", "old-quarrel", "/home/petra", "/srv/mirror-petra", &"cd".repeat(32)] {
            assert!(!plain.contains(needle), "{needle} readable in a sealed dir");
        }
        assert!(crate::read_prefs(&dir).s3_backup, "local switches stay plaintext");
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(crate::read_prefs(&dir), before, "unseal restores the prefs");
        assert!(!dir.join(crate::PREFS_SEALED_FILE).exists());
    }

    /// Prefs that cannot be read now stop the sealing and the unsealing.
    #[cfg(unix)]
    #[test]
    fn prefs_that_cannot_be_read_are_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let before = content_prefs(&dir);
        let mode = |rel: &str, mode| fs::set_permissions(dir.join(rel), fs::Permissions::from_mode(mode)).expect("chmod");
        mode("prefs.toml", 0o000);
        assert!(seal_at_rest(&dir, &phrase).is_err());
        mode("prefs.toml", 0o600);
        seal_at_rest(&dir, &phrase).expect("seal");
        for rel in ["prefs.toml", crate::PREFS_SEALED_FILE] {
            mode(rel, 0o000);
            assert!(unseal_at_rest(&root, &dir, &phrase).is_err(), "{rel}");
            mode(rel, 0o600);
        }
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(crate::read_prefs(&dir), before);
    }

    /// A dir an earlier build sealed holds `forgotten_threads` beside a
    /// `prefs.sealed` without that field: sealing again moves it in.
    #[test]
    fn sealing_again_moves_a_left_out_field_into_the_sealed_prefs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let before = content_prefs(&dir);
        let mut held_back = before.clone();
        held_back.forgotten_threads.clear();
        crate::write_prefs(&dir, &held_back).expect("prefs");
        seal_at_rest(&dir, &phrase).expect("seal");
        let mut old = crate::read_prefs(&dir);
        old.forgotten_threads = before.forgotten_threads.clone();
        crate::write_prefs(&dir, &old).expect("prefs");

        seal_at_rest(&dir, &phrase).expect("seal again");
        assert!(crate::read_prefs(&dir).forgotten_threads.is_empty());
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        assert_eq!(crate::read_prefs(&dir), before);
    }

    /// A draft written before drafts were sealed is sealed with the dir
    /// and still opens afterwards.
    #[test]
    fn sealing_covers_a_plaintext_wiki_draft() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        let file = dir.join("wiki_draft.json");
        fs::write(&file, "{\"page\":\"unvoted words\"}").expect("draft");
        seal_at_rest(&dir, &phrase).expect("seal");
        let raw = fs::read(&file).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&raw).contains("unvoted"), "readable in a sealed dir");
        // sealing twice leaves the sealed frame alone
        seal_at_rest(&dir, &phrase).expect("seal again");
        unseal_at_rest(&root, &dir, &phrase).expect("unseal");
        let (ws, _) = open_workspace(&dir).expect("open");
        assert_eq!(ws.read_wiki_draft().expect("draft"), "{\"page\":\"unvoted words\"}");
    }

    /// Every regular file under `dir`.
    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).expect("dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("mkdir");
        for e in fs::read_dir(from).expect("dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                copy_tree(&p, &to.join(e.file_name()));
            } else {
                fs::copy(&p, to.join(e.file_name())).expect("copy");
            }
        }
    }

    /// A replace-restore (or delete) parks a device-sealed copy of the SAME
    /// workspace in `.trash`; sealing the live dir must not leave that
    /// copy's key material behind. It stays recoverable by the phrase; a
    /// foreign workspace in the trash is left alone.
    #[test]
    fn sealing_strips_key_material_from_same_id_trash_copies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let (dir, phrase, _id) = make_ws(&root);
        content_prefs(&dir);
        let copy = root.join("replaced-copy");
        copy_tree(&dir, &copy);
        let same = crate::trash_workspace(&root, &copy).expect("trash");
        let (other_dir, _other_phrase, _) = make_ws(&root);
        let other = crate::trash_workspace(&root, &other_dir).expect("trash other");

        seal_at_rest(&dir, &phrase).expect("seal");

        assert!(!same.join("keys/workspace.key").exists(), "trashed key removed");
        assert!(!same.join("keys/seed.sealed").exists(), "trashed seed removed");
        assert!(is_sealed(&read_manifest(&same).expect("m")), "the copy reads as sealed");
        assert!(!fs::read_to_string(same.join("prefs.toml")).unwrap_or_default().contains("juno"));
        assert!(other.join("keys/workspace.key").exists(), "a foreign workspace is untouched");
        assert!(other.join("keys/seed.sealed").exists());
        // moved back out of the trash, the phrase still recovers it
        let back = root.join("recovered");
        fs::rename(&same, &back).expect("untrash");
        unseal_at_rest(&root, &back, &phrase).expect("unseal the copy");
        assert!(open_workspace(&back).is_ok());
    }
}
