// SPDX-License-Identifier: GPL-3.0-or-later

//! `molt-export-v1` — the encrypted single-file workspace export (milestone
//! S4, `docs_archive/storage/backup_restore_design.md` §3).
//!
//! One `.molt.enc` file + one secret = restored **knowledge**: the manifest,
//! the encrypted history (verbatim ciphertext — the frames stay under the
//! workspace key, whose AAD already binds them to this workspace), the
//! threshold-signed chain, the newest snapshot and the logo. Live protocol
//! state — the MLS ratchet and the transport queue credentials in
//! `transport.state` — is **hard-excluded** (design §3.3): restoring it would
//! fork the ratchet (nonce reuse), freeze forward secrecy and fight the
//! original for its queues. Membership comes back via the recovery ritual,
//! never via this blob.
//!
//! Byte layout (design §3.5):
//!
//! ```text
//! .molt.enc := magic(15) | header_len:u32le | header JSON | chunk*
//! chunk     := nonce(24) | ct_len:u32le | XChaCha20-Poly1305 ciphertext
//! aad(i)    := magic ‖ workspace_id(32) ‖ i:u64le ‖ final:u8
//! payload   := meta_len:u32le | meta JSON | entry*
//! entry     := path_len:u16le | path | data_len:u64le | data
//! ```
//!
//! The header is plaintext but needs no MAC: the stream key binds it —
//! `k_stream = HKDF(k_root, "molt-export-stream-v1", header_bytes)` — so any
//! header tampering fails authentication on the first chunk. The AAD's chunk
//! index kills reorder, its `final` flag kills truncation, and a non-final
//! chunk must decrypt to exactly `chunk_bytes` (no splice-shortening).
//!
//! Key modes (design §3.4): `passphrase` (manual export, Argon2id over the
//! NFC-normalized passphrase) and `workspace`
//! (`HKDF(workspace_key, "molt-export-backup-v1", id)` — the S5 auto-backup,
//! restorable from recovery phrase + workspace id, no prompt).
//!
//! The functions here run Argon2 and file I/O — they **block** and must only
//! ever be called off-actor (`spawn_blocking` / spawned tasks).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use zeroize::{Zeroize, Zeroizing};

use crate::StorageError;

/// The plaintext magic every export starts with (repo tag convention).
pub const EXPORT_MAGIC: &[u8; 15] = b"molt-export-v1\0";
/// Format version this build writes and reads.
pub const EXPORT_VERSION: u32 = 1;
/// Plaintext chunk size the writer cuts the payload at (4 MiB).
pub const EXPORT_CHUNK_BYTES: u32 = 4 * 1024 * 1024;
/// Minimum export-passphrase length (characters of the NFC form; length
/// only, no composition rules — design §3.4).
pub const EXPORT_PASSPHRASE_MIN_CHARS: usize = 10;
/// Argon2id v1 defaults (RFC 9106's second recommended profile).
pub const EXPORT_ARGON2_M_KIB: u32 = 64 * 1024;
/// Argon2id iterations (t_cost).
pub const EXPORT_ARGON2_T: u32 = 3;
/// Argon2id lanes (p_cost).
pub const EXPORT_ARGON2_P: u32 = 1;
/// Length of the mandatory per-blob header salt (design §3.7).
pub const EXPORT_SALT_LEN: usize = 32;

// Import-side caps — a malicious header must not DoS the reader (§3.4).
const IMPORT_ARGON2_M_KIB_MAX: u32 = 1024 * 1024; // 1 GiB
const IMPORT_ARGON2_T_MAX: u32 = 16;
const IMPORT_ARGON2_P_MAX: u32 = 8;
const IMPORT_CHUNK_BYTES_MAX: u32 = 64 * 1024 * 1024;
const IMPORT_HEADER_MAX: u32 = 64 * 1024;
const IMPORT_META_MAX: u32 = 16 * 1024 * 1024;

/// The HKDF domain deriving `k_root` in `workspace` key mode.
const EXPORT_BACKUP_TAG: &str = "molt-export-backup-v1";
/// The HKDF domain binding the header into the stream key.
const EXPORT_STREAM_TAG: &str = "molt-export-stream-v1";

/// Where an entry's bytes come from: most files are read lazily at write
/// time; a snapshot is captured EAGERLY at collect time because the live
/// writer prunes old snapshots — a path picked now could be gone by the
/// time the writer reaches it (spurious failure on a healthy workspace).
enum ExportSource {
    /// Read from disk when the entry is written.
    File(PathBuf),
    /// Bytes captured at collect time.
    Bytes(Vec<u8>),
}

/// Included entries as `(relative path, source)` + the skipped names.
type CollectedEntries = (Vec<(String, ExportSource)>, Vec<String>);

/// Lossless `u32 → usize` (every supported target has ≥32-bit pointers).
fn usize_of(v: u32) -> usize {
    usize::try_from(v).expect("u32 fits in usize")
}

/// How the export blob's protection key is derived (design §3.4).
pub enum ExportKey {
    /// Manual export (story 9): a user-chosen passphrase, Argon2id-stretched.
    /// Minimum [`EXPORT_PASSPHRASE_MIN_CHARS`] characters.
    Passphrase(Zeroizing<String>),
    /// Automatic backup (story 12): the key derives from the workspace's own
    /// key — restorable from recovery phrase + workspace id, promptless.
    Workspace,
}

impl ExportKey {
    /// Passphrase mode, wrapping the secret so it is wiped on drop.
    pub fn passphrase(s: impl Into<String>) -> Self {
        ExportKey::Passphrase(Zeroizing::new(s.into()))
    }
}

/// The secret the reading side supplies (story 13 maps a typed recovery
/// phrase to [`ExportSecret::WorkspaceKey`] via the id in the header).
pub enum ExportSecret {
    /// For `key_mode = "passphrase"` blobs.
    Passphrase(Zeroizing<String>),
    /// For `key_mode = "workspace"` blobs: the re-derived workspace key.
    WorkspaceKey([u8; 32]),
}

impl ExportSecret {
    /// Passphrase mode, wrapping the secret so it is wiped on drop.
    pub fn passphrase(s: impl Into<String>) -> Self {
        ExportSecret::Passphrase(Zeroizing::new(s.into()))
    }
}

/// What an export produced — the caller reports these honestly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    /// Total bytes written to the output.
    pub bytes: u64,
    /// Unknown files in the workspace dir the blob does NOT contain
    /// (honesty: the user sees what was left out).
    pub skipped: Vec<String>,
    /// Unix seconds the export was taken (also authenticated in the meta).
    pub created: u64,
    /// The content fingerprint of what was written; only [`export_backup`]
    /// takes one.
    pub fingerprint: Option<[u8; 32]>,
}

/// The plaintext header (kept minimal on purpose: the workspace-id pseudonym
/// — never the shared republic id, which would let a storage provider
/// correlate different members' backups — plus the crypto parameters).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportHeader {
    /// `"molt-export-v1"`.
    pub format: String,
    /// [`EXPORT_VERSION`].
    pub version: u32,
    /// The per-member workspace-id pseudonym (64 hex chars).
    pub workspace_id: String,
    /// `"passphrase" | "workspace"`.
    pub key_mode: String,
    /// KDF parameters (passphrase mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<ExportKdf>,
    /// `"xchacha20poly1305"`.
    pub cipher: String,
    /// Plaintext bytes per chunk.
    pub chunk_bytes: u32,
    /// A fresh 32-byte random salt (64 hex), **mandatory in both key modes**.
    /// It lands in `header_bytes`, so it binds
    /// `k_stream = HKDF(k_root, "molt-export-stream-v1", header_bytes)`
    /// uniquely per export — and thus every chunk's AEAD key. Two retained
    /// backups of the same workspace therefore get distinct stream keys, so a
    /// chunk of one never authenticates at the same position of another
    /// (cross-blob splice, design §3.7). `#[serde(default)]` so the version
    /// gate still refuses a *newer* blob with `NewerVersion` before this
    /// field's presence is required.
    #[serde(default)]
    pub export_salt: String,
}

/// The `kdf` table of a passphrase-mode header.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportKdf {
    /// `"argon2id"`.
    pub algo: String,
    /// Memory cost in KiB.
    pub m_kib: u32,
    /// Iterations.
    pub t: u32,
    /// Lanes.
    pub p: u32,
    /// 32-byte salt, hex.
    pub salt: String,
}

/// The authenticated metadata at the head of the payload (design §3.5).
///
/// Carries raw seat-capability secrets (`workspace_key`, `seed`) as hex
/// strings, so its heap is **wiped on drop** ([`Drop`]) and its [`Debug`]
/// **redacts** them — neither may reach a log line or linger in freed memory.
/// The fields stay `String` (not `Zeroizing<String>`) to keep the
/// `Serialize`/`Deserialize` derives and the public API unchanged.
#[derive(Clone, Serialize, Deserialize)]
pub struct ExportMeta {
    /// Unix seconds the export was taken.
    pub created: u64,
    /// The exporting crate version.
    pub exporter: String,
    /// At-rest state of the source dir at export time: `"device" | "phrase"`.
    pub at_rest: String,
    /// The workspace key, hex — re-keyed under the export secret so the
    /// history inside is readable off-device.
    pub workspace_key: String,
    /// The 32-byte recovery-seed entropy, hex, when the exporting side has
    /// it (design §3.6: blob + secret then replaces the recovery phrase —
    /// full seat capability; `None` on phrase-sealed sources).
    #[serde(default)]
    pub seed: Option<String>,
    /// Number of file entries following.
    pub files: u64,
}

// Redact the seat-capability secrets from any `{:?}` — only their presence,
// never their value, may surface (mirrors `ImportStaging`'s redaction).
impl std::fmt::Debug for ExportMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportMeta")
            .field("created", &self.created)
            .field("exporter", &self.exporter)
            .field("at_rest", &self.at_rest)
            .field("workspace_key", &"<redacted>")
            .field("seed", &self.seed.as_ref().map(|_| "<redacted>"))
            .field("files", &self.files)
            .finish()
    }
}

// Wipe the raw workspace key + seed entropy (hex) when the meta is dropped —
// every other copy of this material is `Zeroizing`; these were not.
impl Drop for ExportMeta {
    fn drop(&mut self) {
        self.workspace_key.zeroize();
        if let Some(seed) = self.seed.as_mut() {
            seed.zeroize();
        }
    }
}

/// One decrypted file entry of the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportEntry {
    /// Relative path inside the workspace dir (validated: no `..`, no
    /// absolute paths, no empty components).
    pub path: String,
    /// The file bytes, verbatim.
    pub data: Vec<u8>,
}

/// A fully decrypted and verified export blob (storage-layer view; the
/// engine-side import of story 13 stages, chain-verifies and materializes it).
pub struct ExportArchive {
    /// The plaintext header (already authenticated via the stream key).
    pub header: ExportHeader,
    /// The authenticated payload metadata.
    pub meta: ExportMeta,
    /// The file entries, in payload order (lexicographic by path).
    pub entries: Vec<ExportEntry>,
}

// Manual `Debug`: delegate to `ExportMeta`'s redaction and summarize entries
// by `(path, len)` rather than dumping every file's bytes into a log line.
impl std::fmt::Debug for ExportArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportArchive")
            .field("header", &self.header)
            .field("meta", &self.meta)
            .field(
                "entries",
                &self
                    .entries
                    .iter()
                    .map(|e| (e.path.as_str(), e.data.len()))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Export (writer)
// ---------------------------------------------------------------------------

/// Export the workspace directory `ws_dir` (under the workspace root `root`,
/// which holds the device key) as one `molt-export-v1` blob into `out`.
///
/// The include/exclude table is design §3.2: manifest, prefs, every log
/// segment (verbatim ciphertext — crash-consistent even while a writer
/// appends), the newest snapshot, `chain.state`, the folded wiki base, the
/// logo. `transport.state`
/// (MLS ratchet + transport queue credentials) is **never** exported; unknown extra
/// files are skipped and named in the outcome. Blocking (Argon2 + I/O) —
/// call off-actor only.
pub fn export_dir(
    root: &Path,
    ws_dir: &Path,
    key: &ExportKey,
    out: &mut dyn Write,
) -> Result<ExportOutcome, StorageError> {
    export_dir_chunked(root, ws_dir, key, EXPORT_CHUNK_BYTES, out)
}

/// The auto-backup export (`backup_restore_design.md` §6.4a): workspace key
/// mode, cut files from `pin` when the writer runs. `Ok(None)` - nothing
/// written - when the content fingerprint equals `unless`, the last
/// confirmed upload's.
pub fn export_backup(
    root: &Path,
    ws_dir: &Path,
    pin: Option<crate::ExportPin>,
    unless: Option<&[u8; 32]>,
    out: &mut dyn Write,
) -> Result<Option<ExportOutcome>, StorageError> {
    let mark = unless.map_or(Fingerprinting::Take, Fingerprinting::Unless);
    export_dir_impl(root, ws_dir, &ExportKey::Workspace, EXPORT_CHUNK_BYTES, pin, mark, out)
}

/// [`export_dir`] of a workspace whose writer runs: the cut's files come
/// from `pin` ([`crate::StorageHandle::pin_for_export`]), so a cut landing
/// mid-export cannot split the chain from its bases.
pub fn export_dir_pinned(
    root: &Path,
    ws_dir: &Path,
    key: &ExportKey,
    pin: crate::ExportPin,
    out: &mut dyn Write,
) -> Result<ExportOutcome, StorageError> {
    export_dir_impl(root, ws_dir, key, EXPORT_CHUNK_BYTES, Some(pin), Fingerprinting::Off, out)
        .map(|o| o.expect("no fingerprint to match"))
}

/// [`export_dir`] with an explicit chunk size (tests exercise the chunking
/// edge cases with tiny chunks; production always uses the default).
pub(crate) fn export_dir_chunked(
    root: &Path,
    ws_dir: &Path,
    key: &ExportKey,
    chunk_bytes: u32,
    out: &mut dyn Write,
) -> Result<ExportOutcome, StorageError> {
    export_dir_impl(root, ws_dir, key, chunk_bytes, None, Fingerprinting::Off, out)
        .map(|o| o.expect("no fingerprint to match"))
}

fn export_dir_impl(
    root: &Path,
    ws_dir: &Path,
    key: &ExportKey,
    chunk_bytes: u32,
    pin: Option<crate::ExportPin>,
    mark: Fingerprinting<'_>,
    out: &mut dyn Write,
) -> Result<Option<ExportOutcome>, StorageError> {
    if chunk_bytes == 0 {
        return Err(StorageError::BadFile("export chunk size must be > 0".to_string()));
    }
    // passphrase policy first — before touching the directory
    if let ExportKey::Passphrase(p) = key {
        check_passphrase_policy(p)?;
    }

    let manifest = crate::read_manifest(ws_dir)?;
    // a phrase-sealed dir (story 10 / S6) has NO key material on disk —
    // refuse on the MARKER, not on the missing file, so the typed error
    // routes to the decrypt flow and a half-sealed crash window can never
    // export an inconsistent blob
    if crate::is_sealed(&manifest) {
        return Err(StorageError::Sealed(manifest.workspace.id.clone()));
    }
    let id_hex = manifest.workspace.id.clone();
    let id = crate::id_bytes(&id_hex)?;
    let device_key = crate::load_or_create_device_key(&crate::device_key_path(root))?;
    let sealed = crate::read_capped(&ws_dir.join(&manifest.crypto.key_file), crate::READ_CAP_KEY, "workspace key").map_err(|e| {
        StorageError::BadFile(format!(
            "no device-sealed workspace key ({e}) - cannot export"
        ))
    })?;
    let ws_key = Zeroizing::new(crate::unseal_workspace_key(&device_key, &id, &sealed)?);

    // the seed entropy, when stored (design §3.6): unseal, and pin the key
    // hierarchy — an inconsistent dir must refuse, not export a broken blob
    let seed = read_seed_entropy(ws_dir, &device_key, &id)?;
    if let Some(s) = &seed {
        if crate::derive_workspace_key(s, &id_hex) != *ws_key {
            return Err(StorageError::Crypto(
                "the stored seed does not derive this workspace's key - \
                 refusing to export"
                    .to_string(),
            ));
        }
    }

    let (mut files, mut skipped) = collect_entries(ws_dir)?;
    #[cfg(test)]
    tests::mid_export();
    if let Some(pin) = pin {
        files.retain(|(rel, _)| !crate::CUT_FILES.contains(&rel.as_str()));
        for (name, file) in pin.files {
            let base = matches!(name, "wiki_base.bin" | "vault_base.bin");
            let cap = match name {
                "wiki_base.bin" => crate::READ_CAP_WIKI_BASE,
                "vault_base.bin" => crate::READ_CAP_VAULT_BASE,
                _ => 512 * 1024 * 1024,
            };
            match file.and_then(|f| f.map(|f| crate::read_capped_open(f, cap, name)).transpose()) {
                Ok(Some(data)) => files.push((name.to_string(), ExportSource::Bytes(data))),
                Ok(None) => {}
                // a base costs only itself, like the checked loop below
                Err(e) if base => {
                    tracing::warn!(file = %name, error = %e, "export_skip reason=unreadable");
                    skipped.push(name.to_string());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    // the folded bases and the vault payloads ride only when they
    // authenticate: a rotted copy must cost that file (re-fetchable while a
    // holder lives), never the whole backup - an import that met it would
    // refuse everything else too. Read eagerly, so the checked bytes are
    // the shipped bytes.
    // The purse's keys file is the exception (wallet design W5): its loss
    // would drop a share silently, so it fails the whole export.
    let checked_kind = |rel: &str| -> Option<u64> {
        match rel {
            crate::WALLET_KEYS_FILE | crate::WALLET_SCAN_FILE => Some(crate::READ_CAP_STATE),
            "wiki_base.bin" => Some(crate::READ_CAP_WIKI_BASE),
            "vault_base.bin" => Some(crate::READ_CAP_VAULT_BASE),
            r if crate::vault_payload_stem(r).is_some() => Some(crate::READ_CAP_VAULT_PAYLOAD),
            _ => None,
        }
    };
    let mut kept = Vec::with_capacity(files.len());
    for (rel, src) in files {
        let Some(cap) = checked_kind(&rel) else {
            kept.push((rel, src));
            continue;
        };
        let checked = match src {
            ExportSource::File(path) => crate::read_capped(&path, cap, &rel).map_err(StorageError::from),
            ExportSource::Bytes(bytes) => Ok(bytes),
        }
        .and_then(|data| {
            match rel.as_str() {
                crate::WALLET_KEYS_FILE => crate::decode_wallet_keys_file(&ws_key, &id, &data).map(drop),
                crate::WALLET_SCAN_FILE => crate::decode_wallet_scan_file(&ws_key, &id, &data).map(drop),
                "wiki_base.bin" => crate::verify_wiki_base(&ws_key, &id, &data),
                "vault_base.bin" => crate::verify_vault_base(&ws_key, &id, &data),
                r => crate::verify_vault_payload(&ws_key, &id, crate::vault_payload_stem(r).unwrap_or_default(), &data),
            }
            .map(|()| data)
        });
        match checked {
            Ok(data) => kept.push((rel, ExportSource::Bytes(data))),
            Err(e) if rel == crate::WALLET_KEYS_FILE => match e {
                StorageError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {} // set aside meanwhile
                StorageError::Io(io) if io.kind() != std::io::ErrorKind::InvalidData => return Err(io.into()),
                _ => {
                    tracing::error!(file = %rel, "export_fail reason=unauthenticated");
                    return Err(StorageError::WalletKeysDamaged);
                }
            },
            Err(e) => {
                tracing::warn!(file = %rel, error = %e, "export_skip reason=unauthenticated");
                skipped.push(rel);
            }
        }
    }
    files = kept;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    skipped.sort();

    if let Fingerprinting::Unless(last) = mark {
        let mut fp = Fingerprint::new(seed.is_some());
        for (rel, src) in &files {
            match src {
                ExportSource::File(path) => {
                    fp.entry(rel, &crate::read_capped(path, 512 * 1024 * 1024, "import blob")?, &ws_key, &id);
                }
                ExportSource::Bytes(bytes) => fp.entry(rel, bytes, &ws_key, &id),
            }
        }
        if fp.finish() == *last {
            return Ok(None);
        }
    }

    let kdf = match key {
        ExportKey::Passphrase(_) => {
            let salt: [u8; 32] = crate::os_random()?;
            Some(ExportKdf {
                algo: "argon2id".to_string(),
                m_kib: EXPORT_ARGON2_M_KIB,
                t: EXPORT_ARGON2_T,
                p: EXPORT_ARGON2_P,
                salt: hex::encode(salt),
            })
        }
        ExportKey::Workspace => None,
    };
    // the mandatory per-blob salt (both key modes) — fresh OS entropy so two
    // backups of the same workspace never share a stream key (design §3.7)
    let salt: [u8; EXPORT_SALT_LEN] = crate::os_random()?;
    let header = ExportHeader {
        format: "molt-export-v1".to_string(),
        version: EXPORT_VERSION,
        workspace_id: id_hex.clone(),
        key_mode: match key {
            ExportKey::Passphrase(_) => "passphrase".to_string(),
            ExportKey::Workspace => "workspace".to_string(),
        },
        kdf,
        cipher: "xchacha20poly1305".to_string(),
        chunk_bytes,
        export_salt: hex::encode(salt),
    };
    let header_bytes = serde_json::to_vec(&header)
        .map_err(|e| StorageError::Corrupt(format!("encoding export header: {e}")))?;

    let k_root: Zeroizing<[u8; 32]> = match key {
        ExportKey::Passphrase(p) => {
            let kdf = header.kdf.as_ref().expect("passphrase header carries kdf");
            let salt = hex::decode(&kdf.salt).expect("salt was just hex-encoded");
            passphrase_key(p, &salt, kdf.m_kib, kdf.t, kdf.p)?
        }
        ExportKey::Workspace => Zeroizing::new(crate::hkdf32(&*ws_key, EXPORT_BACKUP_TAG, &id)),
    };
    let k_stream = Zeroizing::new(crate::hkdf32(&*k_root, EXPORT_STREAM_TAG, &header_bytes));

    // magic + header
    let mut written: u64 = 0;
    out.write_all(EXPORT_MAGIC)?;
    let header_len = u32::try_from(header_bytes.len())
        .map_err(|_| StorageError::Corrupt("export header too large".to_string()))?;
    out.write_all(&header_len.to_le_bytes())?;
    out.write_all(&header_bytes)?;
    written += 15 + 4 + u64::from(header_len);

    // encrypted payload stream
    let created = crate::now_secs();
    let meta = ExportMeta {
        created,
        exporter: env!("CARGO_PKG_VERSION").to_string(),
        // every exportable dir is device-sealed (a phrase-sealed dir was
        // refused on its marker above); shared vocabulary with the S6
        // manifest marker
        at_rest: molt_core::SEALED_DEVICE.to_string(),
        workspace_key: hex::encode(*ws_key),
        seed: seed.as_ref().map(|s| hex::encode(s.as_slice())),
        files: u64::try_from(files.len()).unwrap_or(0),
    };
    // the serialized meta carries the raw key + seed hex — wipe it on drop
    let meta_bytes = Zeroizing::new(
        serde_json::to_vec(&meta)
            .map_err(|e| StorageError::Corrupt(format!("encoding export meta: {e}")))?,
    );

    let mut w = ChunkWriter::new(out, &k_stream, id, usize_of(chunk_bytes));
    let meta_len = u32::try_from(meta_bytes.len())
        .map_err(|_| StorageError::Corrupt("export meta too large".to_string()))?;
    w.write(&meta_len.to_le_bytes())?;
    w.write(&meta_bytes)?;
    let mut fp = (!matches!(mark, Fingerprinting::Off)).then(|| Fingerprint::new(seed.is_some()));
    for (rel, src) in &files {
        let owned;
        let data: &[u8] = match src {
            ExportSource::File(path) => {
                // the engine's restore plan caps the blob at 512 MiB before
                // handing it here — mirror that bound (L8)
                owned = crate::read_capped(path, 512 * 1024 * 1024, "import blob")?;
                &owned
            }
            ExportSource::Bytes(bytes) => bytes,
        };
        let path_len = u16::try_from(rel.len())
            .map_err(|_| StorageError::Corrupt(format!("entry path too long: {rel}")))?;
        w.write(&path_len.to_le_bytes())?;
        w.write(rel.as_bytes())?;
        w.write(&u64::try_from(data.len()).unwrap_or(0).to_le_bytes())?;
        w.write(data)?;
        if let Some(fp) = fp.as_mut() {
            fp.entry(rel, data, &ws_key, &id);
        }
    }
    written += w.finish()?;

    Ok(Some(ExportOutcome { bytes: written, skipped, created, fingerprint: fp.map(Fingerprint::finish) }))
}

/// Whether an export fingerprints its content, and against what.
#[derive(Clone, Copy)]
enum Fingerprinting<'a> {
    /// A manual export: none.
    Off,
    /// Take one.
    Take,
    /// Write nothing when the content matches this one.
    Unless(&'a [u8; 32]),
}

/// What a backup holds, minus what changes without new content
/// (`backup_restore_design.md` §6.4a): the backup stamps and the presence
/// memory in `prefs.toml`, and the purse scanner's progress (a cache a
/// rescan rebuilds). A snapshot counts by its plaintext - a rewrite of the
/// same state carries a fresh nonce.
struct Fingerprint(sha2::Sha256);

impl Fingerprint {
    fn new(seed: bool) -> Self {
        use sha2::Digest as _;
        let mut h = sha2::Sha256::new_with_prefix(b"molt-backup-fingerprint-v1\0");
        h.update(EXPORT_VERSION.to_le_bytes());
        h.update([u8::from(seed)]);
        Fingerprint(h)
    }

    fn entry(&mut self, rel: &str, data: &[u8], ws_key: &[u8; 32], id: &[u8; 32]) {
        use sha2::Digest as _;
        if rel == crate::WALLET_SCAN_FILE {
            return;
        }
        let normalized = match rel {
            "prefs.toml" => stable_prefs(data),
            _ => snapshot_plaintext(rel, data, ws_key, id),
        };
        let data = normalized.as_ref().map_or(data, |n| n.as_slice());
        self.0.update(u64::try_from(rel.len()).unwrap_or(u64::MAX).to_le_bytes());
        self.0.update(rel.as_bytes());
        self.0.update(u64::try_from(data.len()).unwrap_or(u64::MAX).to_le_bytes());
        self.0.update(data);
    }

    fn finish(self) -> [u8; 32] {
        use sha2::Digest as _;
        self.0.finalize().into()
    }
}

/// `prefs.toml` without the fields that move on their own; `None` = hash
/// the bytes as they are.
fn stable_prefs(data: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut prefs: crate::WorkspacePrefs = toml::from_str(std::str::from_utf8(data).ok()?).ok()?;
    prefs.last_backup = None;
    prefs.backup_mark = None;
    prefs.last_seen.clear();
    toml::to_string(&prefs).ok().map(|t| Zeroizing::new(t.into_bytes()))
}

/// A snapshot entry's plaintext; `None` for any other entry, or one that
/// does not decrypt (then its bytes count).
fn snapshot_plaintext(rel: &str, data: &[u8], ws_key: &[u8; 32], id: &[u8; 32]) -> Option<Zeroizing<Vec<u8>>> {
    let at_seq: u64 = rel.strip_prefix("snapshots/")?.strip_suffix(".msnap")?.parse().ok()?;
    let frame = crate::single_frame_max(data, crate::SNAPSHOT_FRAME_MAX_LEN)?;
    crate::decrypt_frame(ws_key, id, crate::SNAPSHOT_SEGMENT, at_seq, frame.nonce, frame.ciphertext)
        .ok()
        .map(Zeroizing::new)
}

/// Enforce the passphrase policy (design §3.4): at least
/// [`EXPORT_PASSPHRASE_MIN_CHARS`] characters **as typed** (length only, no
/// composition rules; NFC is applied to the KDF *input*, not to the count —
/// counting post-NFC could reject a passphrase the UI's character gate
/// accepted). Public so the engine enforces the same rule synchronously
/// before spawning the task.
pub fn check_passphrase_policy(pass: &str) -> Result<(), StorageError> {
    if pass.chars().count() < EXPORT_PASSPHRASE_MIN_CHARS {
        return Err(StorageError::BadFile(format!(
            "the export passphrase needs at least {EXPORT_PASSPHRASE_MIN_CHARS} characters"
        )));
    }
    Ok(())
}

/// Unseal `keys/seed.sealed`, if present. Absent file → `None` (a workspace
/// from before seed storage exports as a knowledge archive); an unreadable
/// or tampered blob is a hard error — exporting a backup that silently lost
/// its seat capability would be dishonest.
fn read_seed_entropy(
    ws_dir: &Path,
    device_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
    let blob = match crate::read_capped(&ws_dir.join("keys").join("seed.sealed"), crate::READ_CAP_KEY, "seed.sealed") {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(Some(Zeroizing::new(crate::unseal_seed_entropy(
        device_key, id, &blob,
    )?)))
}

/// Walk the workspace dir into the design-§3.2 include table. Returns the
/// included files as `(relative path, absolute path)` sorted lexicographically
/// (deterministic payload), plus the skipped *unknown* files by name.
/// Designed exclusions (keys, LOCK, tmp, dot-files, `transport.state`, older
/// snapshots) are silent — they are the format's contract, not a surprise.
fn collect_entries(
    ws_dir: &Path,
) -> Result<CollectedEntries, StorageError> {
    let mut files: Vec<(String, ExportSource)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for entry in fs::read_dir(ws_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue; // runtime scratch (staging, trash markers)
        }
        let path = entry.path();
        let is_dir = entry.file_type()?.is_dir();
        match name.as_str() {
            // `wiki_base.bin`: after a K6 cut the only local copy of the
            // shared memory (the chain keeps just its hash)
            "manifest.toml" | "prefs.toml" | "chain.state" | "wiki_base.bin" | "vault_base.bin"
            | crate::WALLET_KEYS_FILE | crate::WALLET_SCAN_FILE
                if !is_dir =>
            {
                files.push((name, ExportSource::File(path)));
            }
            // the vault payloads (spec §9.5): `<secret_id>.bin` only
            "vault" if is_dir => {
                for f in fs::read_dir(&path)? {
                    let f = f?;
                    let f_name = f.file_name().to_string_lossy().into_owned();
                    let rel = format!("vault/{f_name}");
                    if crate::vault_payload_stem(&rel).is_some() && f.file_type()?.is_file() {
                        files.push((rel, ExportSource::File(f.path())));
                    } else if !f_name.starts_with('.') {
                        skipped.push(rel);
                    }
                }
            }
            // §3.3 hard exclusion + runtime scratch
            "transport.state" | "LOCK" => {}
            // local working copies and fired wakes: this node's, not history;
            // the `kanban_*` files are pre-Robo-Scrum leftovers, silent as well
            "wiki_draft.json" | "board_draft.json" | "board_wakes.json" | "kanban_draft.json"
            | "kanban_wakes.json"
            | crate::PREFS_SEALED_FILE
            | crate::CHAIN_LOCK_FILE
            | crate::branch::BRANCH_FILE
            | crate::dao_key::MARK_FILE
                if !is_dir => {}
            local if !is_dir && crate::vault_epoch::is_local_file(local) => {}
            "keys" | "tmp" if is_dir => {}
            // content with a retention: a backup would keep it past that
            dir if is_dir && crate::ext_files::is_store_dir(dir) => {}
            "log" if is_dir => {
                for seg in fs::read_dir(&path)? {
                    let seg = seg?;
                    let seg_name = seg.file_name().to_string_lossy().into_owned();
                    // the segments AND, on a compacted workspace, the key
                    // table that unlocks them (WP4a): a blob with segments
                    // but no `log/keys.state` would restore into a log
                    // nobody can decrypt. It is encrypted under a workspace
                    // sub-key, exactly like the exported `chain.state`.
                    if (seg_name.ends_with(".mlog") || seg_name == "keys.state")
                        && seg.file_type()?.is_file()
                    {
                        files.push((format!("log/{seg_name}"), ExportSource::File(seg.path())));
                    } else if !seg_name.starts_with('.') {
                        skipped.push(format!("log/{seg_name}"));
                    }
                }
            }
            "snapshots" if is_dir => {
                // newest snapshot only — snapshots are droppable
                // optimizations, one keeps the blob small (§3.2). Its bytes
                // are captured NOW: the open workspace's writer prunes old
                // snapshots concurrently, so the picked file may vanish —
                // re-pick a bounded number of times, and a workspace whose
                // snapshots all vanished simply exports without one.
                for _ in 0..3 {
                    let Some((_, newest)) = crate::list_sorted(&path, ".msnap").pop() else {
                        break;
                    };
                    match crate::read_capped(&newest, crate::READ_CAP_SNAPSHOT, "snapshot") {
                        Ok(bytes) => {
                            let rel = format!(
                                "snapshots/{}",
                                newest.file_name().unwrap_or_default().to_string_lossy()
                            );
                            files.push((rel, ExportSource::Bytes(bytes)));
                            break;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
                for snap in fs::read_dir(&path)? {
                    let snap = snap?;
                    let snap_name = snap.file_name().to_string_lossy().into_owned();
                    if !snap_name.ends_with(".msnap") && !snap_name.starts_with('.') {
                        skipped.push(format!("snapshots/{snap_name}"));
                    }
                }
            }
            _ if !is_dir && name.starts_with("logo.") => {
                files.push((name, ExportSource::File(path)));
            }
            _ => {
                // unknown — named honestly so the user sees what the blob
                // does not contain
                skipped.push(if is_dir { format!("{name}/") } else { name });
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    skipped.sort();
    Ok((files, skipped))
}

/// Argon2id: stretch the NFC-normalized passphrase into 32 key bytes.
pub(crate) fn passphrase_key(
    pass: &str,
    salt: &[u8],
    m_kib: u32,
    t: u32,
    p: u32,
) -> Result<Zeroizing<[u8; 32]>, StorageError> {
    let norm: Zeroizing<String> = Zeroizing::new(pass.nfc().collect());
    let params = argon2::Params::new(m_kib, t, p, Some(32))
        .map_err(|e| StorageError::BadFile(format!("export kdf parameters: {e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    a.hash_password_into(norm.as_bytes(), salt, &mut *out)
        .map_err(|e| StorageError::Crypto(format!("export kdf failed: {e}")))?;
    Ok(out)
}

/// The AAD binding chunk `index` to this blob: magic ‖ id ‖ index ‖ final.
fn export_aad(id: &[u8; 32], index: u64, last: bool) -> [u8; 56] {
    let mut aad = [0u8; 56];
    aad[..15].copy_from_slice(EXPORT_MAGIC);
    aad[15..47].copy_from_slice(id);
    aad[47..55].copy_from_slice(&index.to_le_bytes());
    aad[55] = u8::from(last);
    aad
}

/// Buffers plaintext and emits full AEAD chunks; `finish` seals the final
/// (possibly empty) chunk with the `final` AAD flag set.
struct ChunkWriter<'a> {
    out: &'a mut dyn Write,
    cipher: XChaCha20Poly1305,
    id: [u8; 32],
    chunk_bytes: usize,
    /// Plaintext staging buffer — holds the meta (raw key + seed hex) and file
    /// bytes, so it is wiped on drop.
    buf: Zeroizing<Vec<u8>>,
    index: u64,
    written: u64,
}

impl<'a> ChunkWriter<'a> {
    fn new(out: &'a mut dyn Write, key: &[u8; 32], id: [u8; 32], chunk_bytes: usize) -> Self {
        ChunkWriter {
            out,
            cipher: XChaCha20Poly1305::new(key.into()),
            id,
            chunk_bytes,
            buf: Zeroizing::new(Vec::new()),
            index: 0,
            written: 0,
        }
    }

    fn write(&mut self, mut data: &[u8]) -> Result<(), StorageError> {
        // stage at most one chunk: a large entry is cut straight from the
        // caller's slice instead of being copied whole and re-split
        while self.buf.len() + data.len() >= self.chunk_bytes {
            let (head, rest) = data.split_at(self.chunk_bytes - self.buf.len());
            self.buf.extend_from_slice(head);
            data = rest;
            // the emitted chunk holds plaintext too — wipe it on drop
            let full = Zeroizing::new(std::mem::take(&mut *self.buf));
            self.emit(&full, false)?;
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    fn emit(&mut self, plaintext: &[u8], last: bool) -> Result<(), StorageError> {
        let nonce: [u8; crate::NONCE_LEN] = crate::os_random()?;
        let aad = export_aad(&self.id, self.index, last);
        let ct = self
            .cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad })
            .map_err(|_| StorageError::Crypto("sealing an export chunk failed".to_string()))?;
        self.out.write_all(&nonce)?;
        let ct_len = u32::try_from(ct.len())
            .map_err(|_| StorageError::Corrupt("export chunk too large".to_string()))?;
        self.out.write_all(&ct_len.to_le_bytes())?;
        self.out.write_all(&ct)?;
        self.index += 1;
        self.written += u64::try_from(crate::NONCE_LEN + 4 + ct.len()).unwrap_or(0);
        Ok(())
    }

    /// Seal the trailing plaintext as the final chunk (empty when the payload
    /// is an exact multiple of the chunk size — the flag still travels).
    fn finish(mut self) -> Result<u64, StorageError> {
        let tail = Zeroizing::new(std::mem::take(&mut *self.buf));
        self.emit(&tail, true)?;
        self.out.flush()?;
        Ok(self.written)
    }
}

// ---------------------------------------------------------------------------
// Read side (the storage-layer decrypt story 13's import stages on)
// ---------------------------------------------------------------------------

/// Parse and gate the plaintext magic + header of one export blob (shared
/// by [`read_export`] and the import's secret-mode dispatch): bad magic,
/// unknown format, a newer version (polite [`StorageError::NewerVersion`],
/// refused *before* any KDF work), an unsupported cipher and implausible
/// lengths all reject here. Returns the parsed header plus its verbatim
/// bytes (the stream-key binding input).
pub(crate) fn read_header(
    input: &mut dyn Read,
) -> Result<(ExportHeader, Vec<u8>), StorageError> {
    let mut magic = [0u8; 15];
    read_exact(input, &mut magic, "export magic")?;
    if magic != *EXPORT_MAGIC {
        return Err(StorageError::BadFile(
            "not a molt export (bad magic)".to_string(),
        ));
    }
    let mut len4 = [0u8; 4];
    read_exact(input, &mut len4, "export header length")?;
    let header_len = u32::from_le_bytes(len4);
    if header_len == 0 || header_len > IMPORT_HEADER_MAX {
        return Err(StorageError::BadFile("implausible export header length".to_string()));
    }
    let mut header_bytes = vec![0u8; usize_of(header_len)];
    read_exact(input, &mut header_bytes, "export header")?;
    let header: ExportHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| StorageError::BadFile(format!("export header: {e}")))?;
    if header.format != "molt-export-v1" {
        return Err(StorageError::BadFile(format!(
            "unknown export format `{}`",
            header.format
        )));
    }
    // version gate BEFORE any KDF work — a newer blob gets a polite refusal
    if header.version != EXPORT_VERSION {
        return Err(StorageError::NewerVersion(header.version));
    }
    if header.cipher != "xchacha20poly1305" {
        return Err(StorageError::BadFile(format!(
            "unsupported export cipher `{}`",
            header.cipher
        )));
    }
    if header.chunk_bytes == 0 || header.chunk_bytes > IMPORT_CHUNK_BYTES_MAX {
        return Err(StorageError::BadFile("implausible export chunk size".to_string()));
    }
    // MANDATORY per-blob salt (design §3.7): required in BOTH key modes.
    // Checked AFTER the version gate so a newer blob is refused with
    // `NewerVersion` first; a v1 blob lacking it (serde-defaults to "") or
    // carrying a malformed one is rejected here. The salt is bound purely
    // through `header_bytes` → `k_stream`; it needs no separate decode beyond
    // this well-formedness gate.
    if hex::decode(&header.export_salt)
        .ok()
        .filter(|s| s.len() == EXPORT_SALT_LEN)
        .is_none()
    {
        return Err(StorageError::BadFile(
            "export header missing its per-blob salt".to_string(),
        ));
    }
    Ok((header, header_bytes))
}

/// Parse, decrypt and verify one export blob. Every failure is honest and
/// hard: bad magic, unknown version (refused *before* any KDF work), KDF
/// parameters beyond the caps, a failed chunk (wrong secret and tampering are
/// deliberately indistinguishable — the AEAD cannot tell and we do not
/// guess), truncation, reorder, a short non-final chunk, malformed entry
/// paths, or a payload whose seed does not derive its workspace key.
/// Blocking (Argon2) — call off-actor only. v1 buffers the whole blob and
/// its decrypted payload in memory (bounded by the blob the caller chose to
/// open); story 13's import should stream chunks into its staging dir
/// instead of holding large archives resident.
pub fn read_export(
    input: &mut dyn Read,
    secret: &ExportSecret,
) -> Result<ExportArchive, StorageError> {
    let (header, header_bytes) = read_header(input)?;
    let id = crate::id_bytes(&header.workspace_id)?;

    // derive the stream key per key mode
    let k_root: Zeroizing<[u8; 32]> = match (header.key_mode.as_str(), secret) {
        ("passphrase", ExportSecret::Passphrase(p)) => {
            let kdf = header.kdf.as_ref().ok_or_else(|| {
                StorageError::BadFile("passphrase export without kdf parameters".to_string())
            })?;
            if kdf.algo != "argon2id" {
                return Err(StorageError::BadFile(format!(
                    "unsupported export kdf `{}`",
                    kdf.algo
                )));
            }
            if kdf.m_kib > IMPORT_ARGON2_M_KIB_MAX
                || kdf.t > IMPORT_ARGON2_T_MAX
                || kdf.p > IMPORT_ARGON2_P_MAX
            {
                return Err(StorageError::BadFile(
                    "export kdf parameters beyond the import caps".to_string(),
                ));
            }
            let salt = hex::decode(&kdf.salt)
                .map_err(|e| StorageError::BadFile(format!("export kdf salt: {e}")))?;
            if salt.len() != 32 {
                return Err(StorageError::BadFile("export kdf salt is not 32 bytes".to_string()));
            }
            passphrase_key(p, &salt, kdf.m_kib, kdf.t, kdf.p)?
        }
        ("workspace", ExportSecret::WorkspaceKey(k)) => {
            Zeroizing::new(crate::hkdf32(k, EXPORT_BACKUP_TAG, &id))
        }
        (mode @ ("passphrase" | "workspace"), _) => {
            return Err(StorageError::BadFile(format!(
                "this export uses key mode `{mode}` - a different secret kind was supplied"
            )));
        }
        (other, _) => {
            return Err(StorageError::BadFile(format!(
                "unknown export key mode `{other}`"
            )));
        }
    };
    let k_stream = Zeroizing::new(crate::hkdf32(&*k_root, EXPORT_STREAM_TAG, &header_bytes));
    let cipher = XChaCha20Poly1305::new((&*k_stream).into());

    // decrypt the chunk stream
    let mut rest = Vec::new();
    input.read_to_end(&mut rest)?;
    if rest.is_empty() {
        return Err(StorageError::Corrupt(
            "truncated export (missing final chunk)".to_string(),
        ));
    }
    // decrypted payload holds the meta (raw key + seed hex) and file bytes —
    // wipe it on drop
    let mut plaintext: Zeroizing<Vec<u8>> = Zeroizing::new(Vec::new());
    let mut offset = 0usize;
    let mut index = 0u64;
    while offset < rest.len() {
        if rest.len() - offset < crate::NONCE_LEN + 4 {
            return Err(StorageError::Corrupt("truncated export chunk".to_string()));
        }
        let nonce = &rest[offset..offset + crate::NONCE_LEN];
        offset += crate::NONCE_LEN;
        let ct_len = usize_of(u32::from_le_bytes(
            rest[offset..offset + 4].try_into().expect("4-byte slice"),
        ));
        offset += 4;
        if ct_len > usize_of(header.chunk_bytes) + 16 {
            return Err(StorageError::Corrupt("implausible export chunk length".to_string()));
        }
        if rest.len() - offset < ct_len {
            return Err(StorageError::Corrupt("truncated export chunk".to_string()));
        }
        let ct = &rest[offset..offset + ct_len];
        offset += ct_len;
        let last = offset == rest.len();
        let aad = export_aad(&id, index, last);
        let pt = Zeroizing::new(
            cipher
                .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad })
                .map_err(|_| {
                    StorageError::Crypto(
                        "wrong passphrase or damaged blob (chunk authentication failed)"
                            .to_string(),
                    )
                })?,
        );
        if !last && pt.len() != usize_of(header.chunk_bytes) {
            return Err(StorageError::Corrupt(
                "short non-final export chunk (spliced blob?)".to_string(),
            ));
        }
        plaintext.extend_from_slice(&pt);
        index += 1;
    }

    let (meta, entries) = parse_payload(&plaintext)?;

    // key-hierarchy pin (design §3.6): a blob whose seed does not derive its
    // workspace key violates the hierarchy invariant — refuse it
    let ws_key = hex::decode(&meta.workspace_key)
        .ok()
        .and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok())
        .ok_or_else(|| {
            StorageError::Corrupt("export meta carries no valid workspace key".to_string())
        })?;
    if let Some(seed_hex) = &meta.seed {
        let seed = hex::decode(seed_hex)
            .map_err(|e| StorageError::Corrupt(format!("export meta seed: {e}")))?;
        if crate::derive_workspace_key(&seed, &header.workspace_id) != ws_key {
            return Err(StorageError::Crypto(
                "blob is internally inconsistent (key hierarchy)".to_string(),
            ));
        }
    }

    Ok(ExportArchive { header, meta, entries })
}

/// Split the decrypted payload into meta + entries, validating lengths and
/// entry paths (relative, no `..`, no empty components — subsumes traversal).
fn parse_payload(pt: &[u8]) -> Result<(ExportMeta, Vec<ExportEntry>), StorageError> {
    let take = |offset: &mut usize, n: usize, what: &str| -> Result<(), StorageError> {
        if pt.len() - *offset < n {
            return Err(StorageError::Corrupt(format!("truncated export payload ({what})")));
        }
        *offset += n;
        Ok(())
    };
    let mut offset = 0usize;
    take(&mut offset, 4, "meta length")?;
    let meta_len = u32::from_le_bytes(pt[0..4].try_into().expect("4-byte slice"));
    if meta_len > IMPORT_META_MAX {
        return Err(StorageError::Corrupt("implausible export meta length".to_string()));
    }
    let meta_start = offset;
    take(&mut offset, usize_of(meta_len), "meta")?;
    let meta: ExportMeta = serde_json::from_slice(&pt[meta_start..offset])
        .map_err(|e| StorageError::Corrupt(format!("export meta: {e}")))?;

    let mut entries = Vec::new();
    while offset < pt.len() {
        let at = offset;
        take(&mut offset, 2, "entry path length")?;
        let path_len =
            usize::from(u16::from_le_bytes(pt[at..at + 2].try_into().expect("2-byte slice")));
        let p_start = offset;
        take(&mut offset, path_len, "entry path")?;
        let path = std::str::from_utf8(&pt[p_start..offset])
            .map_err(|_| StorageError::Corrupt("entry path is not UTF-8".to_string()))?
            .to_string();
        if path.is_empty()
            || path.starts_with('/')
            || path.contains('\\')
            || path.contains('\0')
            || path.contains(':') // Windows drive-letter escape (C:/…)
            || path.split('/').any(|c| c.is_empty() || c == "." || c == "..")
        {
            return Err(StorageError::Corrupt(format!("illegal entry path `{path}`")));
        }
        let at = offset;
        take(&mut offset, 8, "entry data length")?;
        let data_len = u64::from_le_bytes(pt[at..at + 8].try_into().expect("8-byte slice"));
        let data_len = usize::try_from(data_len)
            .map_err(|_| StorageError::Corrupt("implausible entry length".to_string()))?;
        let d_start = offset;
        take(&mut offset, data_len, "entry data")?;
        entries.push(ExportEntry { path, data: pt[d_start..offset].to_vec() });
    }
    if u64::try_from(entries.len()).unwrap_or(u64::MAX) != meta.files {
        return Err(StorageError::Corrupt(
            "entry count does not match the authenticated meta".to_string(),
        ));
    }
    Ok((meta, entries))
}

/// `read_exact` with an honest per-field truncation error.
fn read_exact(input: &mut dyn Read, buf: &mut [u8], what: &str) -> Result<(), StorageError> {
    input.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            StorageError::Corrupt(format!("truncated export ({what})"))
        } else {
            StorageError::Io(e)
        }
    })
}

// ---------------------------------------------------------------------------
// Tests — the red anchors of design §8.1 that live at the storage layer
// (full import/materialization round-trip is story 13)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use molt_core::{EventEnvelope, WorkspaceEvent};

    fn founded() -> EventEnvelope {
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 42,
            by: "mithra".to_string(),
            body: WorkspaceEvent::Founded {
                name: "Chess Club".to_string(),
                rule_m: 2,
                rule_n: 3,
                member: "mithra".to_string(),
                roster: vec!["mithra".to_string(), "anahita".to_string()],
                identities: Vec::new(),
                attestations: Vec::new(),
                republic_id: String::new(),
                agenda: String::new(),
                relays: Vec::new(),
                features: None,
            },
        }
    }

    /// A populated workspace dir: genesis + chain.state + logo + a decoy
    /// transport.state, an unknown file, and two snapshots (raw fixtures —
    /// the export copies snapshot bytes verbatim, so their content does not
    /// matter here). Returns `(root, ws_dir, seed)`.
    fn make_ws(tmp: &std::path::Path) -> (PathBuf, PathBuf, Vec<u8>) {
        let root = tmp.join("workspaces");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        let dir = ws.dir().to_path_buf();
        drop(ws); // release the LOCK — the export reads a closed dir
        fs::write(dir.join("logo.png"), b"not really a png").expect("logo");
        fs::write(dir.join("transport.state"), b"MUST NEVER BE EXPORTED").expect("ts");
        fs::write(dir.join("notes.txt"), b"unknown extra file").expect("notes");
        fs::write(dir.join("snapshots").join("000005.msnap"), b"old snap").expect("snap5");
        fs::write(dir.join("snapshots").join("000009.msnap"), b"new snap").expect("snap9");
        (root, dir, seed)
    }

    /// Review A4: only the backup export decrypts snapshots for a
    /// fingerprint; a manual export takes none.
    #[test]
    fn a_manual_export_takes_no_fingerprint() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        let mut blob = Vec::new();
        let outcome = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert_eq!(outcome.fingerprint, None);
    }

    /// The local drafts and fired wakes never travel, and are no surprise.
    #[test]
    fn local_drafts_stay_home_silently() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        for f in ["wiki_draft.json", "board_draft.json", "board_wakes.json", "kanban_draft.json", "kanban_wakes.json", crate::CHAIN_LOCK_FILE, crate::branch::BRANCH_FILE] {
            fs::write(dir.join(f), b"local").expect("draft");
        }
        let mut blob = Vec::new();
        let outcome = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob)
            .expect("export");
        assert_eq!(outcome.skipped, vec!["notes.txt".to_string()]);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        for f in ["wiki_draft.json", "board_draft.json", "board_wakes.json", "kanban_draft.json", "kanban_wakes.json", crate::CHAIN_LOCK_FILE, crate::branch::BRANCH_FILE] {
            assert!(entry(&a, f).is_none(), "{f} travelled");
        }
    }

    /// The store has a retention a backup would outlive.
    #[test]
    fn the_store_is_not_exported() {
        use crate::ext_files::{ExtChange, ExtIndex};
        use molt_core::ext_store::Book;
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        let (ws, _) = crate::open_workspace(&dir).expect("open");
        let hash = "ab".repeat(32);
        let change = ExtChange {
            put: vec![(hash.clone(), b"one".to_vec())],
            later: ExtIndex { records: [hash.clone()].into(), body: Vec::new() },
            ..ExtChange::default()
        };
        for book in Book::ALL {
            ws.apply_ext(book, &change).expect("apply");
            ws.write_ext_keys(book, b"k").expect("keys");
            let files = dir.join(book.as_str()).join("files");
            std::fs::create_dir_all(&files).expect("dir");
            std::fs::write(files.join(format!("{hash}.whole")), b"one").expect("file");
        }
        drop(ws);
        let mut blob = Vec::new();
        let outcome = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert_eq!(outcome.skipped, vec!["notes.txt".to_string()], "and no surprise");
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS)).expect("decrypt");
        assert!(a.entries.iter().all(|e| Book::ALL.iter().all(|b| !e.path.contains(b.as_str()))));
    }

    /// A backup export of `dir` skipping when its content matches `unless`;
    /// the fingerprint, or `None` when skipped.
    fn backup(root: &Path, dir: &Path, unless: Option<[u8; 32]>) -> Option<[u8; 32]> {
        let mut blob = Vec::new();
        let outcome = export_backup(root, dir, None, unless.as_ref(), &mut blob).expect("export");
        assert_eq!(outcome.is_none(), blob.is_empty(), "a skip writes nothing");
        outcome.map(|o| o.fingerprint.expect("a backup takes a fingerprint"))
    }

    /// Issue #7: an unchanged workspace is recognised as such - also when
    /// only the bookkeeping that moves on its own changed.
    #[test]
    fn an_unchanged_workspace_matches_its_fingerprint() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        let (ws, _) = crate::open_workspace(&dir).expect("open");
        ws.write_wallet_scan(b"scanned to 1").expect("scan");
        let fp = backup(&root, &dir, None).expect("first");
        assert_eq!(backup(&root, &dir, Some(fp)), None, "nothing changed");
        assert_eq!(backup(&root, &dir, None), Some(fp), "deterministic");

        let mut prefs = crate::read_prefs(&dir);
        prefs.last_backup = Some(7);
        prefs.last_seen.insert("bob".to_string(), 9);
        prefs.backup_mark = Some(molt_core::BackupMark::default());
        crate::write_prefs(&dir, &prefs).expect("prefs");
        ws.write_wallet_scan(b"scanned to 2").expect("scan");
        assert_eq!(backup(&root, &dir, Some(fp)), None, "stamps, presence and scan progress are no content");
    }

    /// Issue #7 counter-side: every content change makes the next backup run.
    #[test]
    fn every_content_change_breaks_the_fingerprint() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        let fp = backup(&root, &dir, None).expect("first");
        let changed = |f: &dyn Fn()| {
            f();
            backup(&root, &dir, Some(fp)).is_some()
        };
        let seg = crate::list_sorted(&dir.join("log"), ".mlog").pop().expect("a segment").1;
        let log = fs::read(&seg).expect("segment");
        assert!(changed(&|| fs::write(&seg, [log.as_slice(), b"x"].concat()).expect("append")), "log");
        fs::write(&seg, &log).expect("restore");
        assert!(!changed(&|| {}), "back to the fingerprint");
        assert!(changed(&|| {
            let mut prefs = crate::read_prefs(&dir);
            prefs.read_cursors.insert("general".to_string(), "ab".to_string());
            crate::write_prefs(&dir, &prefs).expect("prefs");
        }), "a pref that travels");
        let fp = backup(&root, &dir, None).expect("again");
        let changed = |f: &dyn Fn()| {
            f();
            backup(&root, &dir, Some(fp)).is_some()
        };
        assert!(changed(&|| fs::write(dir.join("logo.png"), b"another logo").expect("logo")), "logo");
        let fp = backup(&root, &dir, None).expect("again");
        let (ws, _) = crate::open_workspace(&dir).expect("open");
        ws.write_chain(None, &[]).expect("chain.state");
        assert!(backup(&root, &dir, Some(fp)).is_some(), "a chain write (a new block) counts");
    }

    /// A snapshot rewritten with the same state (a clean close) carries a
    /// fresh nonce, not new content.
    #[test]
    fn a_rewritten_snapshot_of_the_same_state_is_no_change() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        for f in ["000005.msnap", "000009.msnap"] {
            fs::remove_file(dir.join("snapshots").join(f)).expect("fixture snapshot");
        }
        let (mut ws, _) = crate::open_workspace(&dir).expect("open");
        let snap = molt_core::WorkspaceSnapshot {
            version: 1,
            at_seq: 1,
            state: molt_core::EngineStateDump::default(),
            chain_height: None,
        };
        ws.write_snapshot(&snap).expect("snapshot");
        let fp = backup(&root, &dir, None).expect("first");
        let path = dir.join("snapshots").join(format!("{:012}.msnap", 1));
        let before = fs::read(&path).expect("snapshot bytes");
        ws.write_snapshot(&snap).expect("rewrite");
        assert_ne!(fs::read(&path).expect("snapshot bytes"), before, "a fresh nonce");
        assert_eq!(backup(&root, &dir, Some(fp)), None);
        let other = molt_core::WorkspaceSnapshot { chain_height: Some(3), ..snap };
        ws.write_snapshot(&other).expect("new state");
        assert!(backup(&root, &dir, Some(fp)).is_some(), "a different state");
    }

    fn entry<'a>(a: &'a ExportArchive, path: &str) -> Option<&'a ExportEntry> {
        a.entries.iter().find(|e| e.path == path)
    }

    const PASS: &str = "correct horse battery";

    /// **A compacted workspace exports the key that unlocks its log** (WP4a).
    /// Its segments are encrypted under per-segment data keys living in
    /// `log/keys.state`; a blob carrying the segments but not the table would
    /// restore into a log nobody can decrypt — silent, total history loss on
    /// the one path that exists to recover it.
    #[test]
    fn a_compacted_workspaces_key_table_travels_with_its_segments() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _seed) = make_ws(tmp.path());
        // pretend a compaction ran: the table is what it leaves behind
        fs::write(dir.join("log").join("keys.state"), b"a key table").expect("table");
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert!(
            !outcome.skipped.iter().any(|s| s.contains("keys.state")),
            "the key table is not an unknown file: {:?}",
            outcome.skipped
        );
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        let e = entry(&a, "log/keys.state").expect("the key table travels");
        assert_eq!(e.data, b"a key table", "byte-identical");
    }

    /// **A folded wiki base travels with the backup** (K6). After a cut the
    /// patch history is folded away and the chain keeps only a hash, so
    /// `wiki_base.bin` is the one local copy of the shared memory. A backup
    /// without it restores a wiki that exists only as a commitment - and
    /// when every holder restores from backup, nobody can serve it.
    #[test]
    fn a_folded_wiki_base_travels_with_the_backup() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        ws.write_wiki_base(b"the folded tree").expect("wiki base");
        let dir = ws.dir().to_path_buf();
        drop(ws);
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert!(
            !outcome.skipped.iter().any(|s| s == "wiki_base.bin"),
            "the wiki base is not an unknown file: {:?}",
            outcome.skipped
        );
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        let e = entry(&a, "wiki_base.bin").expect("the wiki base travels");
        assert_eq!(
            e.data,
            fs::read(dir.join("wiki_base.bin")).expect("disk"),
            "byte-identical"
        );
    }

    /// A wiki base that rotted on disk is left out and NAMED - it must not
    /// poison the backup: an import meeting it would refuse the chain, the
    /// log and the keys along with it, and a rotating S3 retention would
    /// push the last good copies out.
    #[test]
    fn a_damaged_wiki_base_is_named_and_the_rest_still_backs_up() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        ws.write_wiki_base(b"the folded tree").expect("wiki base");
        let dir = ws.dir().to_path_buf();
        drop(ws);
        rot(&dir.join("wiki_base.bin")); // flip one bit of the final AEAD tag

        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert!(
            outcome.skipped.iter().any(|s| s == "wiki_base.bin"),
            "the left-out base is named: {:?}",
            outcome.skipped
        );
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(entry(&a, "wiki_base.bin").is_none(), "the rotted base does not travel");
        assert!(entry(&a, "chain.state").is_some(), "everything else still does");
    }

    thread_local! {
        static MID_EXPORT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            std::cell::RefCell::new(None);
    }

    /// Test seam: runs once after the pin is taken, before any cut file is
    /// read through it.
    pub(super) fn mid_export() {
        if let Some(f) = MID_EXPORT.with(|m| m.borrow_mut().take()) {
            f();
        }
    }

    /// **A cut landing mid-export still yields a restorable pair.** A
    /// folded cut writes `wiki_base.bin` and then `chain.state`; the blob
    /// must carry both from one side of it, or the restored base answers
    /// no commitment its chain carries.
    #[test]
    fn a_cut_landing_mid_export_ships_a_consistent_pair() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = crate::start_writer(ws);
        assert!(handle.persist_chain_blocking(None, Vec::new()), "chain before the cut");
        assert!(handle.persist_wiki_base_blocking(Some(b"tree before".to_vec())), "base before");
        let pre = (
            fs::read(dir.join("chain.state")).expect("chain"),
            fs::read(dir.join("wiki_base.bin")).expect("base"),
        );
        let cut = handle.clone();
        MID_EXPORT.with(|m| {
            *m.borrow_mut() = Some(Box::new(move || {
                // the governance order: the new base first, the new chain second
                assert!(cut.persist_wiki_base_blocking(Some(b"tree after".to_vec())), "base after");
                assert!(cut.persist_chain_blocking(None, Vec::new()), "chain after");
            }));
        });
        let pin = handle.pin_for_export().expect("queued").recv().expect("pinned");
        assert!(pin.flushed, "flushed");
        let mut blob = Vec::new();
        export_dir_pinned(&root, &dir, &ExportKey::passphrase(PASS), pin, &mut blob).expect("export");
        let post = (
            fs::read(dir.join("chain.state")).expect("chain"),
            fs::read(dir.join("wiki_base.bin")).expect("base"),
        );
        handle.close(None);
        assert_ne!(pre, post, "the cut landed");
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        let shipped = (
            entry(&a, "chain.state").expect("chain travels").data.clone(),
            entry(&a, "wiki_base.bin").expect("base travels").data.clone(),
        );
        assert!(shipped == pre, "the blob pairs a chain and a base from two sides of the cut");
    }

    /// A pinned base that cannot be read costs that base, never the backup.
    #[test]
    fn an_unreadable_pinned_base_is_skipped_and_the_rest_still_exports() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = crate::start_writer(ws);
        assert!(handle.persist_chain_blocking(None, Vec::new()), "chain");
        assert!(handle.persist_wiki_base_blocking(Some(b"tree".to_vec())), "base");
        // sparse: over the cap without writing 64 MiB
        fs::File::create(dir.join("vault_base.bin"))
            .expect("vault base")
            .set_len(crate::READ_CAP_VAULT_BASE + 1)
            .expect("over cap");
        let mut pin = handle.pin_for_export().expect("queued").recv().expect("pinned");
        for (name, file) in &mut pin.files {
            if *name == "wiki_base.bin" {
                *file = Err(std::io::Error::other("injected open failure"));
            }
        }
        let mut blob = Vec::new();
        let outcome = export_dir_pinned(&root, &dir, &ExportKey::passphrase(PASS), pin, &mut blob)
            .expect("export survives a bad base");
        handle.close(None);
        assert_eq!(outcome.skipped, ["vault_base.bin", "wiki_base.bin"]);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(entry(&a, "wiki_base.bin").is_none(), "the bad base does not travel");
        assert!(entry(&a, "vault_base.bin").is_none(), "the over-cap base does not travel");
        assert!(entry(&a, "chain.state").is_some(), "everything else still does");
    }

    fn sid(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    /// A workspace holding a keys record and a scan file, closed.
    fn wallet_ws(tmp: &std::path::Path) -> (PathBuf, PathBuf) {
        let root = tmp.join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        ws.append_wallet_keys(b"the share").expect("keys");
        ws.write_wallet_scan(b"the cursor").expect("scan");
        let dir = ws.dir().to_path_buf();
        drop(ws);
        (root, dir)
    }

    fn rot(path: &std::path::Path) {
        let mut bytes = fs::read(path).expect("read");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        fs::write(path, &bytes).expect("rot");
    }

    /// Wallet plan test 16 (W5): both wallet files travel while they
    /// authenticate; a damaged keys file fails the whole export, naming it,
    /// before a byte is written - a backup that lost the share silently is
    /// worse than none.
    #[test]
    fn a_damaged_keys_file_fails_the_export() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir) = wallet_ws(tmp.path());
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        for f in [crate::WALLET_KEYS_FILE, crate::WALLET_SCAN_FILE] {
            let shipped = entry(&a, f).expect("travels");
            assert_eq!(shipped.data, fs::read(dir.join(f)).expect("disk"), "{f} verbatim");
        }

        rot(&dir.join(crate::WALLET_KEYS_FILE));
        let mut blob = Vec::new();
        let err = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob)
            .expect_err("no backup without the share");
        assert!(matches!(err, StorageError::WalletKeysDamaged), "{err:?}");
        assert_eq!(err.to_string(), "wallet_keys.state is damaged");
        assert!(blob.is_empty(), "nothing written");
    }

    /// An unreadable keys file is an I/O failure, not damage: the ticker
    /// must not hold on it, and set-aside would refuse it as intact.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_keys_file_is_not_called_damaged() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir) = wallet_ws(tmp.path());
        let keys = dir.join(crate::WALLET_KEYS_FILE);
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o000)).expect("chmod");
        if fs::read(&keys).is_ok() {
            return; // root reads through the mode
        }
        let err = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut Vec::new())
            .expect_err("no backup without the share");
        assert!(matches!(err, StorageError::Io(_)), "{err:?}");
    }

    /// Wallet plan test 18: a damaged scan file costs a rescan, never the
    /// backup - left out and named.
    #[test]
    fn a_damaged_scan_file_is_skipped_and_named() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir) = wallet_ws(tmp.path());
        rot(&dir.join(crate::WALLET_SCAN_FILE));
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert_eq!(outcome.skipped, [crate::WALLET_SCAN_FILE]);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(entry(&a, crate::WALLET_SCAN_FILE).is_none());
        assert!(entry(&a, crate::WALLET_KEYS_FILE).is_some(), "the share still travels");
    }

    /// Wallet plan test 19 (W5's way out): once the loss is acknowledged
    /// the damaged file sits aside as a dot-file and exports resume
    /// without it, silently.
    #[test]
    fn an_acknowledged_loss_lets_the_export_resume() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir) = wallet_ws(tmp.path());
        rot(&dir.join(crate::WALLET_KEYS_FILE));
        assert!(export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut Vec::new()).is_err());
        let (ws, _) = crate::open_workspace(&dir).expect("open");
        assert!(ws.set_aside_wallet_keys().expect("set aside"));
        drop(ws);
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("resumes");
        assert!(outcome.skipped.is_empty(), "the dot-file is no surprise: {:?}", outcome.skipped);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(a.entries.iter().all(|e| !e.path.contains("wallet_keys")), "nothing of it travels");
        assert!(entry(&a, crate::WALLET_SCAN_FILE).is_some());
    }

    /// Spec §9.5: after a cut the vault base and the current payloads are
    /// the only local copies; a backup carries them.
    #[test]
    fn a_vault_base_and_payloads_travel_with_the_backup() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        ws.write_vault_base(b"the folded vault").expect("vault base");
        ws.write_vault_payload(&sid('a'), b"one").expect("payload");
        ws.stage_vault_epoch([1; 32], None, [2; 32], &[3; 32]).expect("staged generation");
        let local = crate::vault_epoch::file_name([1; 32]);
        assert!(ws.epoch_dir().expect("epoch directory").join(&local).exists());
        let dir = ws.dir().to_path_buf();
        drop(ws);
        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        assert!(outcome.skipped.is_empty(), "nothing unknown: {:?}", outcome.skipped);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(entry(&a, &local).is_none());
        let base = entry(&a, "vault_base.bin").expect("the vault base travels");
        assert_eq!(base.data, fs::read(dir.join("vault_base.bin")).expect("disk"));
        let rel = format!("vault/{}.bin", sid('a'));
        let payload = entry(&a, &rel).expect("the payload travels");
        assert_eq!(payload.data, fs::read(dir.join(&rel)).expect("disk"));
    }

    /// A rotted vault file is left out and named; the rest backs up.
    #[test]
    fn a_damaged_vault_file_is_named_and_the_rest_still_backs_up() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = crate::create_workspace(&root, &seed, &founded()).expect("create");
        ws.write_chain(None, &[]).expect("chain.state");
        ws.write_vault_base(b"the folded vault").expect("vault base");
        ws.write_vault_payload(&sid('a'), b"one").expect("payload");
        ws.write_vault_payload(&sid('b'), b"two").expect("payload");
        let dir = ws.dir().to_path_buf();
        drop(ws);
        rot(&dir.join("vault_base.bin"));
        let bad = format!("vault/{}.bin", sid('a'));
        rot(&dir.join(&bad));
        // a payload renamed to another deposit does not open under its stem
        let good = format!("vault/{}.bin", sid('b'));
        let moved = format!("vault/{}.bin", sid('c'));
        fs::copy(dir.join(&good), dir.join(&moved)).expect("copy");

        let mut blob = Vec::new();
        let outcome =
            export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        for named in ["vault_base.bin", bad.as_str(), moved.as_str()] {
            assert!(outcome.skipped.iter().any(|s| s == named), "{named}: {:?}", outcome.skipped);
        }
        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        assert!(entry(&a, "vault_base.bin").is_none());
        assert!(entry(&a, &bad).is_none());
        assert!(entry(&a, &moved).is_none());
        assert!(entry(&a, &good).is_some(), "the sound payload still travels");
        assert!(entry(&a, "chain.state").is_some());
    }

    /// Round-trip keystone (storage half): everything the include table
    /// names is in the blob byte-identical, the exclusions are hard, the
    /// unknown file is named, and the meta carries the real key material.
    #[test]
    fn round_trip_passphrase_restores_every_included_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, seed) = make_ws(tmp.path());
        let mut blob = Vec::new();
        let outcome = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob)
            .expect("export");
        assert_eq!(outcome.bytes, u64::try_from(blob.len()).expect("len"), "honest byte count");
        assert_eq!(outcome.skipped, vec!["notes.txt".to_string()], "unknown file named");

        let a = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect("decrypt");
        // include table
        for p in ["manifest.toml", "prefs.toml", "chain.state", "logo.png", "log/000001.mlog"] {
            let e = entry(&a, p).unwrap_or_else(|| panic!("blob misses {p}"));
            assert_eq!(e.data, fs::read(dir.join(p)).expect("disk"), "{p} byte-identical");
        }
        // newest snapshot only
        assert!(entry(&a, "snapshots/000009.msnap").is_some(), "newest snapshot travels");
        assert!(entry(&a, "snapshots/000005.msnap").is_none(), "older snapshot dropped");
        // §3.3 exclusion pin — the regression fence
        assert!(entry(&a, "transport.state").is_none(), "transport.state must never travel");
        assert!(
            a.entries.iter().all(|e| !e.path.starts_with("keys/")),
            "sealed keys must never travel"
        );
        assert!(entry(&a, "notes.txt").is_none(), "unknown files are skipped, not shipped");
        // deterministic order
        let mut sorted: Vec<&str> = a.entries.iter().map(|e| e.path.as_str()).collect();
        let orig = sorted.clone();
        sorted.sort_unstable();
        assert_eq!(orig, sorted, "entries are lexicographically ordered");
        // meta: real key material, hierarchy-consistent
        let id_hex = &a.header.workspace_id;
        assert_eq!(
            a.meta.workspace_key,
            hex::encode(crate::derive_workspace_key(&seed, id_hex)),
            "workspace key travels re-keyed"
        );
        assert_eq!(a.meta.seed.as_deref(), Some(hex::encode(&seed).as_str()), "seed travels");
        assert_eq!(a.meta.at_rest, "device");
        assert_eq!(a.meta.files, u64::try_from(a.entries.len()).expect("count"));
        assert_eq!(a.header.key_mode, "passphrase");
        assert_eq!(a.header.chunk_bytes, EXPORT_CHUNK_BYTES);
    }

    /// Wrong passphrase → the §4.2 message; deliberately indistinguishable
    /// from tampering.
    #[test]
    fn wrong_passphrase_is_rejected() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _) = make_ws(tmp.path());
        let mut blob = Vec::new();
        export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob).expect("export");
        let err = read_export(
            &mut blob.as_slice(),
            &ExportSecret::passphrase("not the passphrase"),
        )
        .expect_err("wrong passphrase must fail");
        assert!(
            err.to_string().contains("wrong passphrase or damaged blob"),
            "honest, non-oracle error: {err}"
        );
    }

    /// The engine-enforced policy also holds at the storage layer: a short
    /// passphrase never produces a blob.
    #[test]
    fn passphrase_below_minimum_is_refused() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _) = make_ws(tmp.path());
        let mut blob = Vec::new();
        let err = export_dir(&root, &dir, &ExportKey::passphrase("neunchars"), &mut blob)
            .expect_err("9 chars must be refused");
        assert!(err.to_string().contains("at least 10 characters"), "{err}");
        assert!(blob.is_empty(), "nothing may be written on refusal");
    }

    /// Workspace key mode round-trips (the S5 auto-backup mode of §3.4) —
    /// also the fast fixture the tamper/truncation loops build on.
    fn workspace_mode_blob(chunk: u32) -> (Vec<u8>, [u8; 32]) {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, seed) = make_ws(tmp.path());
        let id_hex = crate::read_manifest(&dir).expect("manifest").workspace.id;
        let key = crate::derive_workspace_key(&seed, &id_hex);
        let mut blob = Vec::new();
        export_dir_chunked(&root, &dir, &ExportKey::Workspace, chunk, &mut blob)
            .expect("export");
        (blob, key)
    }

    #[test]
    fn workspace_key_mode_round_trips() {
        let (blob, key) = workspace_mode_blob(EXPORT_CHUNK_BYTES);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::WorkspaceKey(key))
            .expect("decrypt");
        assert_eq!(a.header.key_mode, "workspace");
        assert!(a.header.kdf.is_none(), "workspace mode needs no kdf table");
        assert!(entry(&a, "manifest.toml").is_some());
        // supplying the wrong secret KIND is refused with a clear message
        let err = read_export(&mut blob.as_slice(), &ExportSecret::passphrase(PASS))
            .expect_err("secret kind mismatch");
        assert!(err.to_string().contains("key mode"), "{err}");
    }

    /// Tamper rejection: flipping ANY single byte of the blob — magic,
    /// header, every chunk — must hard-reject (property-style loop; small
    /// chunks keep the blob multi-chunk and the loop meaningful).
    #[test]
    fn any_flipped_byte_is_rejected() {
        let (blob, key) = workspace_mode_blob(256);
        assert!(blob.len() > 1000, "fixture should be multi-chunk");
        // step through the whole blob (every byte would be ~2min of AEAD
        // work; a stride covers magic, header and every chunk region, and
        // the boundaries are hit explicitly)
        let mut offsets: Vec<usize> = (0..blob.len()).step_by(37).collect();
        offsets.extend([0, 14, 15, 18, 19, blob.len() - 1]);
        for at in offsets {
            let mut bad = blob.clone();
            bad[at] ^= 0x01;
            assert!(
                read_export(&mut bad.as_slice(), &ExportSecret::WorkspaceKey(key)).is_err(),
                "flipped byte at {at} must reject"
            );
        }
    }

    /// Truncation: cut at every chunk boundary and mid-chunk → reject
    /// (missing final flag / short chunk). Also: chunk reorder → reject.
    #[test]
    fn truncation_and_reorder_are_rejected() {
        let (blob, key) = workspace_mode_blob(256);
        // walk the chunk boundaries after the header
        let header_len =
            usize_of(u32::from_le_bytes(blob[15..19].try_into().expect("4-byte slice")));
        let chunks_at = 15 + 4 + header_len;
        let mut boundaries = vec![];
        let mut off = chunks_at;
        while off < blob.len() {
            let ct_len = usize_of(u32::from_le_bytes(
                blob[off + 24..off + 28].try_into().expect("4-byte slice"),
            ));
            off += 24 + 4 + ct_len;
            boundaries.push(off);
        }
        assert!(boundaries.len() >= 3, "fixture should be multi-chunk");
        assert_eq!(*boundaries.last().expect("nonempty"), blob.len());
        // cut at every chunk boundary except the true end: the now-last
        // chunk was sealed with final=0 → its AAD check fails
        for b in &boundaries[..boundaries.len() - 1] {
            assert!(
                read_export(&mut blob[..*b].to_vec().as_slice(), &ExportSecret::WorkspaceKey(key))
                    .is_err(),
                "cut at chunk boundary {b} must reject"
            );
        }
        // cut mid-chunk
        let mid = boundaries[0] + 13;
        assert!(
            read_export(&mut blob[..mid].to_vec().as_slice(), &ExportSecret::WorkspaceKey(key))
                .is_err(),
            "mid-chunk cut must reject"
        );
        // swap chunk 0 and 1 (position binding via the AAD index)
        let (a0, a1, a2) = (chunks_at, boundaries[0], boundaries[1]);
        let mut swapped = blob[..chunks_at].to_vec();
        swapped.extend_from_slice(&blob[a1..a2]);
        swapped.extend_from_slice(&blob[a0..a1]);
        swapped.extend_from_slice(&blob[a2..]);
        assert_eq!(swapped.len(), blob.len());
        assert!(
            read_export(&mut swapped.as_slice(), &ExportSecret::WorkspaceKey(key)).is_err(),
            "reordered chunks must reject"
        );
    }

    /// Chunk-boundary edge: chunk size 1 forces the payload to be an exact
    /// multiple of the chunk size — the final chunk is EMPTY and the blob
    /// must still round-trip (the final flag travels on an empty chunk).
    #[test]
    fn exact_multiple_payload_round_trips_with_empty_final_chunk() {
        let (blob, key) = workspace_mode_blob(1);
        let a = read_export(&mut blob.as_slice(), &ExportSecret::WorkspaceKey(key))
            .expect("decrypt");
        assert!(entry(&a, "manifest.toml").is_some());
    }

    /// A blob of the magic, `header` and 64 zero bytes of body: enough for
    /// the header gates, which refuse before the body is read.
    fn forge_header(header: &serde_json::Value) -> Vec<u8> {
        let hb = serde_json::to_vec(header).expect("json");
        let mut b = EXPORT_MAGIC.to_vec();
        b.extend_from_slice(&u32::try_from(hb.len()).expect("len").to_le_bytes());
        b.extend_from_slice(&hb);
        b.extend_from_slice(&[0u8; 64]); // never reached
        b
    }

    /// Format gates: bad magic; a newer version is refused politely BEFORE
    /// any KDF work; KDF parameters beyond the caps are refused before
    /// allocation; a zero chunk size is implausible.
    #[test]
    fn format_and_kdf_gates_hold() {
        let secret = ExportSecret::passphrase(PASS);
        // bad magic
        let mut bad = forge_header(&serde_json::json!({}));
        bad[0] ^= 0xff;
        let err = read_export(&mut bad.as_slice(), &secret).expect_err("bad magic");
        assert!(err.to_string().contains("bad magic"), "{err}");
        // newer version → polite NewerVersion refusal, no KDF attempted
        // (the huge m_kib would violate the caps if it were consulted)
        let v2 = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 2,
            "workspace_id": "00".repeat(32), "key_mode": "passphrase",
            "kdf": { "algo": "argon2id", "m_kib": 8 * 1024 * 1024, "t": 1, "p": 1,
                     "salt": "11".repeat(32) },
            "cipher": "xchacha20poly1305", "chunk_bytes": 4096
        }));
        match read_export(&mut v2.as_slice(), &secret) {
            Err(StorageError::NewerVersion(2)) => {}
            other => panic!("expected NewerVersion(2), got {other:?}", other = other.err()),
        }
        // KDF caps: m_cost over 1 GiB → refusal before any allocation
        let big = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 1,
            "workspace_id": "00".repeat(32), "key_mode": "passphrase",
            "kdf": { "algo": "argon2id", "m_kib": 2 * 1024 * 1024, "t": 1, "p": 1,
                     "salt": "11".repeat(32) },
            "cipher": "xchacha20poly1305", "chunk_bytes": 4096,
            "export_salt": "22".repeat(32)
        }));
        let err = read_export(&mut big.as_slice(), &secret).expect_err("m_kib cap");
        assert!(err.to_string().contains("import caps"), "{err}");
        // zero chunk size
        let zero = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 1,
            "workspace_id": "00".repeat(32), "key_mode": "workspace",
            "cipher": "xchacha20poly1305", "chunk_bytes": 0
        }));
        let err = read_export(&mut zero.as_slice(), &ExportSecret::WorkspaceKey([0u8; 32]))
            .expect_err("zero chunk size");
        assert!(err.to_string().contains("chunk size"), "{err}");
    }

    /// Key-hierarchy pin, export side: a dir whose stored seed does not
    /// derive its workspace key must refuse to export at all.
    #[test]
    fn export_refuses_a_dir_with_inconsistent_seed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, _) = make_ws(tmp.path());
        // replace the sealed seed with entropy from a DIFFERENT phrase,
        // validly sealed to the same device key + id
        let other =
            crate::seed_entropy(&crate::generate_seed_phrase().expect("gen")).expect("entropy");
        let id_hex = crate::read_manifest(&dir).expect("manifest").workspace.id;
        let id = crate::id_bytes(&id_hex).expect("id");
        let dk = crate::load_or_create_device_key(&crate::device_key_path(&root)).expect("dk");
        let sealed = crate::seal_seed_entropy(&dk, &id, &other).expect("seal");
        fs::write(dir.join("keys").join("seed.sealed"), sealed).expect("write");
        let mut blob = Vec::new();
        let err = export_dir(&root, &dir, &ExportKey::passphrase(PASS), &mut blob)
            .expect_err("inconsistent hierarchy must refuse");
        assert!(err.to_string().contains("does not derive"), "{err}");
    }

    /// Cross-blob splice resistance (design §3.7): two `workspace`-mode
    /// exports of the SAME content must NOT share a stream key. A per-blob
    /// random `export_salt` in the header binds
    /// `k_stream = HKDF(k_root, .., header_bytes)` per export; without it,
    /// chunk `i` of one retained backup authenticates at position `i` of
    /// another, letting an untrusted store splice two points in time into one
    /// "authenticated" archive.
    #[test]
    fn workspace_mode_is_per_blob_salted_against_cross_blob_splice() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (root, dir, seed) = make_ws(tmp.path());
        let id_hex = crate::read_manifest(&dir).expect("manifest").workspace.id;
        let key = crate::derive_workspace_key(&seed, &id_hex);

        let export = |chunk: u32| {
            let mut b = Vec::new();
            export_dir_chunked(&root, &dir, &ExportKey::Workspace, chunk, &mut b).expect("export");
            b
        };
        // small chunks → guaranteed multi-chunk, identical content ⇒ aligned
        let blob_a = export(256);
        let blob_b = export(256);

        // the plaintext headers themselves must differ per export (the salt
        // lives there) → the stream key differs per blob
        let (_, hb_a) = read_header(&mut blob_a.as_slice()).expect("hdr a");
        let (_, hb_b) = read_header(&mut blob_b.as_slice()).expect("hdr b");
        assert_ne!(hb_a, hb_b, "each workspace-mode export carries a fresh header salt");

        // both still decrypt independently
        read_export(&mut blob_a.as_slice(), &ExportSecret::WorkspaceKey(key)).expect("a decrypts");
        read_export(&mut blob_b.as_slice(), &ExportSecret::WorkspaceKey(key)).expect("b decrypts");

        // locate chunk regions (nonce(24) | ct_len(4) | ct) in each blob
        let regions = |blob: &[u8]| -> Vec<(usize, usize)> {
            let hl = usize_of(u32::from_le_bytes(blob[15..19].try_into().expect("4-byte slice")));
            let mut off = 15 + 4 + hl;
            let mut r = Vec::new();
            while off < blob.len() {
                let ct_len = usize_of(u32::from_le_bytes(
                    blob[off + 24..off + 28].try_into().expect("4-byte slice"),
                ));
                let end = off + 24 + 4 + ct_len;
                r.push((off, end));
                off = end;
            }
            r
        };
        let ra = regions(&blob_a);
        let rb = regions(&blob_b);
        assert!(ra.len() >= 3 && ra.len() == rb.len(), "aligned multi-chunk fixtures");

        // splice chunk index 1 (a middle, non-final chunk) from A into B at
        // the SAME index — the AAD position matches, so only a per-blob key
        // difference can reject it
        let i = 1;
        let (sa, ea) = ra[i];
        let (sb, eb) = rb[i];
        assert_eq!(ea - sa, eb - sb, "identical content ⇒ identical chunk sizes");
        let mut spliced = blob_b.clone();
        spliced.splice(sb..eb, blob_a[sa..ea].iter().copied());
        assert_eq!(spliced.len(), blob_b.len(), "in-place chunk swap");
        assert!(
            read_export(&mut spliced.as_slice(), &ExportSecret::WorkspaceKey(key)).is_err(),
            "a chunk spliced from another retained backup must FAIL authentication"
        );
    }

    /// The mandatory-salt gate (design §3.7): a v1 blob lacking `export_salt`
    /// is cleanly refused — but the version gate still runs FIRST, so a newer
    /// blob lacking it is refused as `NewerVersion`, not for the salt.
    #[test]
    fn header_requires_export_salt_but_after_the_version_gate() {
        let key = ExportSecret::WorkspaceKey([0u8; 32]);
        // v1, workspace mode, NO export_salt → clean BadFile at read_header
        let no_salt = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 1,
            "workspace_id": "00".repeat(32), "key_mode": "workspace",
            "cipher": "xchacha20poly1305", "chunk_bytes": 4096
        }));
        let err = read_export(&mut no_salt.as_slice(), &key).expect_err("missing salt");
        assert!(err.to_string().contains("per-blob salt"), "{err}");
        // a malformed salt (not 32-byte hex) is refused the same way
        let bad_salt = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 1,
            "workspace_id": "00".repeat(32), "key_mode": "workspace",
            "cipher": "xchacha20poly1305", "chunk_bytes": 4096,
            "export_salt": "nothex"
        }));
        let err = read_export(&mut bad_salt.as_slice(), &key).expect_err("bad salt");
        assert!(err.to_string().contains("per-blob salt"), "{err}");
        // v2 without a salt → the version gate wins (NewerVersion, not salt)
        let v2 = forge_header(&serde_json::json!({
            "format": "molt-export-v1", "version": 2,
            "workspace_id": "00".repeat(32), "key_mode": "workspace",
            "cipher": "xchacha20poly1305", "chunk_bytes": 4096
        }));
        match read_export(&mut v2.as_slice(), &key) {
            Err(StorageError::NewerVersion(2)) => {}
            other => panic!("expected NewerVersion(2), got {other:?}", other = other.err()),
        }
    }

    /// Key-hierarchy pin, read side: a forged blob whose authenticated meta
    /// carries a seed that does not derive its workspace key is rejected —
    /// and so are traversal entry paths.
    #[test]
    fn read_rejects_inconsistent_hierarchy_and_traversal_paths() {
        let key = [7u8; 32];
        let id_hex = "ab".repeat(32);
        let forge = |meta: &serde_json::Value, entries: &[(&str, &[u8])]| -> Vec<u8> {
            let header = ExportHeader {
                format: "molt-export-v1".to_string(),
                version: 1,
                workspace_id: id_hex.clone(),
                key_mode: "workspace".to_string(),
                kdf: None,
                cipher: "xchacha20poly1305".to_string(),
                chunk_bytes: 4096,
                export_salt: "44".repeat(32),
            };
            let hb = serde_json::to_vec(&header).expect("json");
            let id = crate::id_bytes(&id_hex).expect("id");
            let k_root = crate::hkdf32(&key, EXPORT_BACKUP_TAG, &id);
            let k_stream = crate::hkdf32(&k_root, EXPORT_STREAM_TAG, &hb);
            let mut blob = EXPORT_MAGIC.to_vec();
            blob.extend_from_slice(&u32::try_from(hb.len()).expect("len").to_le_bytes());
            blob.extend_from_slice(&hb);
            let mb = serde_json::to_vec(meta).expect("meta json");
            let mut payload =
                u32::try_from(mb.len()).expect("len").to_le_bytes().to_vec();
            payload.extend_from_slice(&mb);
            for (p, d) in entries {
                payload
                    .extend_from_slice(&u16::try_from(p.len()).expect("len").to_le_bytes());
                payload.extend_from_slice(p.as_bytes());
                payload
                    .extend_from_slice(&u64::try_from(d.len()).expect("len").to_le_bytes());
                payload.extend_from_slice(d);
            }
            let mut w = ChunkWriter::new(&mut blob, &k_stream, id, 4096);
            // route via a local Vec: ChunkWriter borrows blob mutably
            w.write(&payload).expect("chunk");
            w.finish().expect("finish");
            blob
        };
        // seed that does NOT derive workspace_key
        let bad_meta = serde_json::json!({
            "created": 1, "exporter": "test", "at_rest": "device",
            "workspace_key": "22".repeat(32), "seed": "33".repeat(32), "files": 0
        });
        let err = read_export(
            &mut forge(&bad_meta, &[]).as_slice(),
            &ExportSecret::WorkspaceKey(key),
        )
        .expect_err("hierarchy violation");
        assert!(err.to_string().contains("key hierarchy"), "{err}");
        // traversal / absolute entry paths
        let plain_meta = serde_json::json!({
            "created": 1, "exporter": "test", "at_rest": "device",
            "workspace_key": "22".repeat(32), "files": 1
        });
        for evil in ["../x", "/etc/passwd", "a//b", "log/../../x", ".", "C:/evil", "C:evil"] {
            let err = read_export(
                &mut forge(&plain_meta, &[(evil, b"x")]).as_slice(),
                &ExportSecret::WorkspaceKey(key),
            )
            .expect_err("illegal path");
            assert!(
                err.to_string().contains("entry path") || err.to_string().contains("illegal"),
                "path `{evil}`: {err}"
            );
        }
    }
}
