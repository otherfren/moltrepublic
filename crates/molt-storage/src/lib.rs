// SPDX-License-Identifier: GPL-3.0-or-later

//! `molt-storage`: the on-disk reality of a workspace.
//!
//! Implements `docs_archive/storage/concept-workspace-storage.md`: a workspace directory
//! holds a plaintext `manifest.toml` (the identity card the Open screen lists
//! without decrypting), local `prefs.toml`, a sealed workspace key, an
//! **encrypted, append-only event log** in framed segments, and state
//! snapshots. The typed structs in `molt-core` are the schema; this crate is
//! only the I/O.
//!
//! Frame layout (`.mlog` segments; the whole segment is encrypted per frame
//! so appends never rewrite):
//!
//! ```text
//! frame     := len:u32le | crc32c(ciphertext):u32le | nonce:24B | ciphertext
//! plaintext := serde_json(EventEnvelope with optional local_vote)
//! aad       := workspace_id(32B) | segment_no:u64le | seq:u64le
//! ```
//!
//! * The CRC is over the **ciphertext** — it exists solely for torn-write /
//!   bitrot detection without decrypting. A plaintext crc would hand an
//!   attacker a confirmation oracle for guessed content.
//! * The AAD binds each frame to its position: an intact frame cannot be
//!   reordered, replayed, or transplanted into another segment or workspace
//!   without the AEAD open failing.
//! * Torn-write recovery: a frame whose `len`/`crc` does not check out marks
//!   the torn tail of the **last** segment — it is truncated to the last
//!   valid frame boundary. The same damage in a *middle* segment is bitrot
//!   and a hard error.
//!
//! Key hierarchy: the recovery seed (real OS-CSPRNG entropy, rendered as a
//! BIP-39 phrase) is the root. `workspace_id = HKDF(seed, "molt-ws-id",
//! member)`, `workspace_key = HKDF(seed, "molt-ws-key", workspace_id)`. The
//! key is stored sealed to a device key (`~/.moltrepublic/device.key`, 0600)
//! so day-to-day opens never touch the seed. The seed entropy itself is also
//! stored device-sealed (`keys/seed.sealed`, own AAD domain — decision
//! 2026-07-15) so the Open screen can show the phrase of an
//! at-rest-unencrypted workspace. The opt-in S6 phrase sealing ([`sealing`])
//! removes BOTH key files: the recovery phrase becomes the only credential
//! (derive-and-verify — no phrase-sealed copy is stored).
//! Honest threat-model note: the device-sealed default protects the synced /
//! backed-up workspace dir, not a fully compromised home directory — that is
//! what the opt-in phrase sealing is for.

pub mod sealing;
pub use sealing::{is_restored, is_sealed, seal_at_rest, unseal_at_rest};

pub mod branch;
pub mod consulate_key;
mod dao_key;
pub mod export;
pub mod ext_blobs;
pub mod ext_files;
pub mod import;
mod log_tail;
mod segkeys;
mod vault_epoch;
pub use dao_key::{dao_step_digest, DaoKeyLoss, DaoKeys, DaoPin, DaoSecret, DaoSlot, DaoStage, PINS_MAX as DAO_PINS_MAX, SLOTS_MAX as DAO_SLOTS_MAX};
pub use vault_epoch::VaultCustody;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, VerifyingKey};
pub use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use molt_core::{
    EventEnvelope, ManifestWorkspace, RawEnvelope, TransportState, WorkspaceEvent, WorkspaceId,
    WorkspaceManifest, WorkspacePrefs, WorkspaceSnapshot, MANIFEST_FORMAT, STORAGE_VERSION,
    TRANSPORT_STATE_VERSION,
};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

/// Segment rotation threshold (~8 MiB keeps recovery scans and future
/// S3 diff-uploads bounded).
pub const SEGMENT_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// Snapshots kept per workspace (newest N; older ones are deleted).
pub const SNAPSHOTS_KEPT: usize = 2;
/// Upper bound a frame's `len` field may claim (corruption guard).
const FRAME_MAX_LEN: u32 = 64 * 1024 * 1024;

/// How many times its own length a damaged segment's tail may be CRC'd
/// before the torn-tail scan gives up (see `has_valid_frame_after`).
const TORN_SCAN_BUDGET_FACTOR: usize = 4;
/// The XChaCha20 nonce size.
const NONCE_LEN: usize = 24;
/// Frame header: len(4) + crc(4).
const FRAME_HEADER_LEN: usize = 8;
/// L8 read caps, derived from the writers' own bounds — the cap is
/// checked on METADATA before any allocation, so a sparse, bit-rotted or
/// hostile file becomes a typed refusal instead of an OOM.
pub(crate) const READ_CAP_KEY: u64 = 4 * 1024; // sealed key/seed blobs, LOCK pids
pub(crate) const READ_CAP_TOML: u64 = 64 * 1024; // manifest.toml / prefs.toml scalars
/// Small single-frame state files (keys.state, branch, wakes, wallet): the
/// writer emits exactly one frame, so header + nonce + max frame is a
/// structural ceiling it cannot exceed.
#[allow(clippy::as_conversions)] // usize/u32 → u64 in const context is lossless
pub(crate) const READ_CAP_STATE: u64 =
    (FRAME_HEADER_LEN as u64) + (NONCE_LEN as u64) + (FRAME_MAX_LEN as u64);
/// The engine-state files (snapshots, `chain.state`, `transport.state`):
/// one frame that grows with the republic (issue 22: a 72 MB snapshot).
/// A local DoS ceiling on a damaged or planted file, not a product limit;
/// writer and reader enforce the same number.
pub(crate) const SNAPSHOT_FRAME_MAX_LEN: u32 = 1024 * 1024 * 1024;
#[allow(clippy::as_conversions)] // usize/u32 → u64 in const context is lossless
pub(crate) const READ_CAP_SNAPSHOT: u64 =
    (FRAME_HEADER_LEN as u64) + (NONCE_LEN as u64) + (SNAPSHOT_FRAME_MAX_LEN as u64);
/// Log segments rotate BEFORE the append at [`SEGMENT_ROTATE_BYTES`], so
/// an honest segment is bounded by the threshold plus one max frame.
#[allow(clippy::as_conversions)] // usize/u32 → u64 in const context is lossless
pub(crate) const READ_CAP_SEGMENT: u64 =
    SEGMENT_ROTATE_BYTES + (FRAME_HEADER_LEN as u64) + (NONCE_LEN as u64) + (FRAME_MAX_LEN as u64);
pub(crate) const READ_CAP_CONTENT: u64 = 16 * 1024 * 1024; // wiki draft / logo files
/// The folded wiki base (K6): unlike every other state file this one is
/// deliberately not frame-bounded — the knowledge base is the content, and
/// `knowledge_base_scale.md` §3 sizes it at 100 MiB. The cap is a local
/// DoS ceiling on a damaged or planted file, not a product limit.
pub(crate) const READ_CAP_WIKI_BASE: u64 = 512 * 1024 * 1024;
/// A vault payload: the 100 KiB plaintext cap plus the AEAD, in a few
/// frames - 1 MiB is far above any honest file.
pub(crate) const READ_CAP_VAULT_PAYLOAD: u64 = 1024 * 1024;
/// The folded vault base: current deposits of a few KiB each - a local
/// ceiling on a damaged or planted file.
pub(crate) const READ_CAP_VAULT_BASE: u64 = 64 * 1024 * 1024;

/// The cap every bounded read enforces before the bytes are touched.
fn within_cap(len: u64, cap: u64, what: &str) -> std::io::Result<()> {
    if len > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{what} is {len} bytes - beyond the {cap}-byte cap"),
        ));
    }
    Ok(())
}

/// `N` bytes from the OS CSPRNG.
pub(crate) fn os_random<const N: usize>() -> Result<[u8; N], StorageError> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out)
        .map_err(|e| StorageError::Crypto(format!("os rng unavailable: {e}")))?;
    Ok(out)
}

/// The ONE sanctioned whole-file read (L8): metadata-checked against the
/// cap before the bytes are touched. An over-cap file surfaces as
/// `InvalidData` so every existing "unreadable" error path applies.
pub(crate) fn read_capped(path: &Path, cap: u64, what: &str) -> std::io::Result<Vec<u8>> {
    within_cap(fs::metadata(path)?.len(), cap, what)?;
    fs::read(path) // READ_CAPPED_HELPER
}

/// [`read_capped`] through a handle already open (an [`ExportPin`]).
pub(crate) fn read_capped_open(file: File, cap: u64, what: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let len = file.metadata()?.len();
    within_cap(len, cap, what)?;
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(cap).read_to_end(&mut out)?;
    Ok(out)
}

/// The files one folded cut rewrites in a single actor step (the bases
/// first, `chain.state` last).
pub(crate) const CUT_FILES: [&str; 3] = ["chain.state", "wiki_base.bin", "vault_base.bin"];

/// [`CUT_FILES`] opened together on the writer thread. Every rewrite is a
/// rename, so an open handle keeps its instant's bytes: an export reading
/// through these cannot pair two sides of a cut.
pub struct ExportPin {
    /// `None` = absent at the pin.
    pub(crate) files: Vec<(&'static str, std::io::Result<Option<File>>)>,
    /// Whether the flush ahead of the pin reached the disk.
    pub flushed: bool,
}

impl ExportPin {
    fn open(dir: &Path, flushed: bool) -> Self {
        let files = CUT_FILES
            .iter()
            .map(|name| {
                let f = match File::open(dir.join(name)) {
                    Ok(f) => Ok(Some(f)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e),
                };
                (*name, f)
            })
            .collect();
        ExportPin { files, flushed }
    }
}

/// [`read_capped`] for the two small TOML/text files.
pub(crate) fn read_string_capped(path: &Path, cap: u64, what: &str) -> std::io::Result<String> {
    within_cap(fs::metadata(path)?.len(), cap, what)?;
    fs::read_to_string(path) // READ_CAPPED_HELPER
}

/// AAD segment number that marks a snapshot frame (never a real segment).
const SNAPSHOT_SEGMENT: u64 = u64::MAX;
/// AAD segment number that marks the `transport.state` frame.
const TRANSPORT_SEGMENT: u64 = u64::MAX - 1;
/// AAD segment number that marks the `chain.state` frame (the persistent
/// commit-block chain — `docs_archive/chain/persistent_chain.md`).
const CHAIN_SEGMENT: u64 = u64::MAX - 2;
/// AAD segment number that marks the `log/keys.state` frame (the per-segment
/// log key table — WP4a, [`segkeys`]).
const KEYS_SEGMENT: u64 = u64::MAX - 3;
/// AAD segment number that marks the `wiki_base.bin` frames (K6: the folded
/// wiki tree a compaction cut committed to).
const WIKI_BASE_SEGMENT: u64 = u64::MAX - 4;
/// AAD segment number that marks the `vault_base.bin` frames (vault plan
/// S5: the folded vault a cut committed to).
const VAULT_BASE_SEGMENT: u64 = u64::MAX - 5;
/// AAD segment number that marks the `vault/<secret_id>.bin` frames (vault
/// plan S3a: one deposit's payload ciphertext).
const VAULT_PAYLOAD_SEGMENT: u64 = u64::MAX - 6;
/// AAD segment marker for `board_wakes.json`.
const BOARD_WAKES_SEGMENT: u64 = u64::MAX - 7;
/// AAD segment marker for `board_draft.json`.
const BOARD_DRAFT_SEGMENT: u64 = u64::MAX - 8;
/// AAD segment marker for `wallet_keys.state` (the purse's keys records).
const WALLET_KEYS_SEGMENT: u64 = u64::MAX - 9;
/// AAD segment marker for `wallet_scan.state` (the scanner's progress).
const WALLET_SCAN_SEGMENT: u64 = u64::MAX - 10;
/// AAD segment marker for [`PREFS_SEALED_FILE`].
const PREFS_SEALED_SEGMENT: u64 = u64::MAX - 11;
/// AAD segment marker for `wiki_draft.json`.
const WIKI_DRAFT_SEGMENT: u64 = u64::MAX - 12;
/// AAD segment marker for [`CHAIN_LOCK_FILE`].
const CHAIN_LOCK_SEGMENT: u64 = u64::MAX - 13;
/// The lowest reserved marker — a log file numbered at or above it is
/// ignored (see [`list_sorted`]).
const RESERVED_SEGMENT_FLOOR: u64 = ext_files::CHECKS_SEGMENT;
/// Epochs whose own MLS generation mark is kept (delivery guarantee §16).
const OWN_MARK_EPOCHS: usize = 4;
/// B7: this seat's sealing-lock promises (`docs_archive/chain/chain_lock_design.md`
/// §6) - local, sealed, never exported.
pub const CHAIN_LOCK_FILE: &str = "chain_lock.state";
/// The content-bearing prefs of a phrase-sealed dir, sealed under the
/// workspace key while `prefs.toml` keeps only the local switches.
pub const PREFS_SEALED_FILE: &str = "prefs.sealed";
/// The purse's keys records (`docs_archive/chain/wallet_treasury_design.md` §6).
pub const WALLET_KEYS_FILE: &str = "wallet_keys.state";
/// The purse scanner's progress; damage costs a rescan.
pub const WALLET_SCAN_FILE: &str = "wallet_scan.state";
const WALLET_KEYS_TAG: &[u8] = b"molt-wallet-keys-file-v1";
/// Plaintext per wiki-base frame: EXACTLY one file-plane piece
/// (`molt_net::file_plane::PIECE_PAYLOAD_LEN`, cross-checked by a static
/// assertion in molt-engine - this crate sits below molt-net and cannot
/// name it). Frame `k` therefore starts at `k * WIKI_BASE_STRIDE`, so a
/// holder serves piece `k` with one seek and one decrypt, and the wiki
/// never touches the disk in plaintext.
pub const WIKI_BASE_CHUNK: usize = 44_000;
/// The on-disk stride of one wiki-base frame: header, nonce, plaintext,
/// AEAD tag. Every frame but the last has exactly this length.
const WIKI_BASE_STRIDE: usize = FRAME_HEADER_LEN + NONCE_LEN + WIKI_BASE_CHUNK + 16;

/// The on-disk shape of `chain.state` (WP4b): historically a bare block
/// array; a PRUNED holder stores the checkpoint blob next to its suffix.
/// Untagged: an array parses as `Full`, an object as `Pruned` — old files
/// keep reading, old code meets the unknown `Checkpoint` variant inside a
/// pruned file's blocks and refuses (additive-only rule).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
// the pruned arm carries a whole founding summary and the full arm a Vec; the
// gap grew when the checkpoint gained the relay pool. Boxing would change the
// serde shape of a PERSISTED file for a transient enum that exists only to
// pick a parse — not a trade worth making.
#[allow(clippy::large_enum_variant)]
enum ChainStateFile {
    Pruned {
        checkpoint_blob: molt_core::CheckpointState,
        blocks: Vec<molt_core::ChainBlock>,
    },
    Full(Vec<molt_core::ChainBlock>),
}
/// Group-commit window: fsync at most this often under sustained load.
const GROUP_COMMIT: Duration = Duration::from_millis(50);
/// Bound of the writer queue; a full queue means the disk is falling behind.
const WRITER_QUEUE: usize = 1024;
/// `.trash` entries older than this are purged at startup (30 days).
pub const TRASH_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Everything that can go wrong between a workspace dir and the engine.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// Underlying I/O failure.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The workspace is locked by another opener.
    #[error("workspace is busy (held by pid {0})")]
    Busy(String),
    /// The file is replaced, but its folder did not sync.
    #[error("the folder did not sync: {0}")]
    InPlace(std::io::Error),
    /// Structural damage that is not a recoverable torn tail.
    #[error("corrupt: {0}")]
    Corrupt(String),
    /// A cryptographic operation failed (wrong key, tampered frame, …).
    #[error("crypto: {0}")]
    Crypto(String),
    /// The workspace was written by a newer node version.
    #[error("workspace version {0} is newer than this build supports")]
    NewerVersion(u32),
    /// The workspace (carried by id) is phrase-sealed at rest (S6): no key
    /// material on disk — opening is impossible by design, not an I/O
    /// accident. Mapped to [`molt_core::MoltError::WorkspaceEncrypted`] so
    /// every frontend routes it to the decrypt flow.
    #[error("workspace is sealed at rest - decrypt it with its recovery phrase first")]
    Sealed(String),
    /// The recovery phrase did not parse / carry valid entropy.
    #[error("seed: {0}")]
    BadSeed(String),
    /// The target directory already exists.
    #[error("workspace directory already exists: {0}")]
    Exists(PathBuf),
    /// A malformed file that is not the log (manifest, prefs, key file).
    #[error("{0}")]
    BadFile(String),
    /// The purse's keys file does not authenticate: no export may drop
    /// the share silently (wallet design W5).
    #[error("wallet_keys.state is damaged")]
    WalletKeysDamaged,
    /// An intact keys file is never set aside.
    #[error("wallet_keys.state is intact")]
    WalletKeysIntact,
    /// The DAO key store is damaged, missing or an older copy
    /// ([`DaoKeyLoss`]).
    #[error("the DAO key share is lost")]
    DaoKeyLost,
    /// A state file past the cap its reader enforces.
    #[error("{what} too large: {bytes} bytes, cap {cap}")]
    TooLarge {
        /// Which file.
        what: &'static str,
        /// Its size.
        bytes: u64,
        /// The cap.
        cap: u64,
    },
}

impl StorageError {
    /// Map into the shared [`molt_core::MoltError`] vocabulary.
    pub fn into_molt(self) -> molt_core::MoltError {
        match self {
            StorageError::Busy(pid) => molt_core::MoltError::WorkspaceBusy(pid),
            StorageError::Sealed(id) => molt_core::MoltError::WorkspaceEncrypted(id),
            other => molt_core::MoltError::Storage(other.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// Seed & key hierarchy
// ---------------------------------------------------------------------------

/// Generate a fresh recovery phrase: 256 bits from the OS CSPRNG, rendered
/// as 24 BIP-39 words — the 32-byte root the concept demands, matching the
/// Monero posture (25-word/256-bit seeds) the wallet surface will need
/// anyway. The full key hierarchy expands from this entropy via HKDF.
pub fn generate_seed_phrase() -> Result<String, StorageError> {
    let entropy: [u8; 32] = crate::os_random()?;
    let m = bip39::Mnemonic::from_entropy(&entropy)
        .map_err(|e| StorageError::BadSeed(e.to_string()))?;
    Ok(m.to_string())
}

/// Parse a recovery phrase back into its seed entropy (checksummed by the
/// BIP-39 wordlist; typos are caught here, not by a failed decrypt later).
pub fn seed_entropy(phrase: &str) -> Result<Vec<u8>, StorageError> {
    let m = bip39::Mnemonic::parse_normalized(phrase.trim())
        .map_err(|e| StorageError::BadSeed(e.to_string()))?;
    Ok(m.to_entropy())
}

/// Whether `word` is a BIP-39 English list word, exactly as the phrase
/// parser will read it (no case folding).
pub fn phrase_word_known(word: &str) -> bool {
    bip39::Language::English.find_word(word).is_some()
}

/// Whether some BIP-39 English word starts with `prefix`.
pub fn phrase_word_prefix(prefix: &str) -> bool {
    !bip39::Language::English.words_by_prefix(prefix).is_empty()
}

/// HKDF-SHA256: 32 bytes from `(ikm, tag || context)`.
fn hkdf32(ikm: &[u8], tag: &str, context: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut info = Vec::with_capacity(tag.len() + context.len());
    info.extend_from_slice(tag.as_bytes());
    info.extend_from_slice(context);
    let mut okm = [0u8; 32];
    hk.expand(&info, &mut okm)
        .expect("32 bytes is a valid HKDF output length");
    okm
}

/// `workspace_id = HKDF(seed, "molt-ws-id", member)` — deterministic, so
/// seed + own handle re-derive the identity; including the member handle
/// gives two local instances of the same republic distinct ids and dirs.
pub fn derive_workspace_id(seed: &[u8], member: &str) -> WorkspaceId {
    hex::encode(hkdf32(seed, "molt-ws-id", member.as_bytes()))
}

/// `workspace_key = HKDF(seed, "molt-ws-key", workspace_id)` (32 B), used
/// with XChaCha20-Poly1305 for frames, snapshots and exports.
pub fn derive_workspace_key(seed: &[u8], id: &str) -> [u8; 32] {
    hkdf32(seed, "molt-ws-key", id.as_bytes())
}

/// The republic's shared id: a **neutral, content-derived** value every
/// member computes identically from the sealed roster. It is the salt the
/// roster table is signed over, and — stored in the `Founded` genesis — the
/// anchor the attestations verify against. Unlike a [`derive_workspace_id`]
/// it depends on **no member's seed**, so the founder is not privileged and
/// every member's local workspace (its own seed, its own id) still verifies
/// the same roster. v2 commits to the full anchor content: each member's
/// `(identity_pk, nostr_pk)` PAIR is hashed as one sorted unit, so the id
/// stays roster-order-independent but anchor pairings cannot be permuted.
///
/// **Every field is le32-length-prefixed and the entry count is hashed**, so
/// the preimage is INJECTIVE for arbitrary field content — v1's 0-separated
/// layout was only injective because every field was hex; the moment a field
/// can carry a NUL (a member supplies its own `nostr_pk`), separators alone
/// let one roster's preimage equal another's with extra identities spliced in,
/// and `republic_id` is the genesis-forgery anchor a pruned-chain holder
/// checks. Validation at ingest is the other half of that defense; this
/// layout does not depend on it.
///
/// `hex(SHA-256("molt-republic-id-v2\0" ‖ le32|name| ‖ name ‖ m ‖ n ‖
/// le32(count) ‖ per pair sorted by identity pk: (le32|identity_pk| ‖
/// identity_pk ‖ le32|nostr_pk| ‖ nostr_pk)))`.
pub fn republic_id(
    name: &str,
    rule_m: u8,
    rule_n: u8,
    identities: &[molt_core::MemberIdentity],
) -> String {
    use sha2::Digest;
    let mut pairs: Vec<(&str, &str)> = identities
        .iter()
        .map(|i| (i.identity_pk.as_str(), i.nostr_pk.as_str()))
        .collect();
    pairs.sort_unstable();
    // the same le32 framing as every other canonical layout (one
    // definition: `molt_core::put_bytes`), built as a preimage buffer and
    // hashed whole — byte-identical to the streamed v2 layout
    let mut pre = Vec::new();
    molt_core::put_bytes(&mut pre, name.as_bytes());
    pre.extend_from_slice(&[rule_m, rule_n]);
    molt_core::put_count(&mut pre, pairs.len());
    for (pk, npk) in pairs {
        molt_core::put_bytes(&mut pre, pk.as_bytes());
        molt_core::put_bytes(&mut pre, npk.as_bytes());
    }
    let h = Sha256::new_with_prefix(b"molt-republic-id-v2\0").chain_update(&pre);
    hex::encode(h.finalize())
}

/// Lowercase-hex SHA-256 of `bytes`. The persistent chain hashes each block's
/// [`molt_core::block_link_bytes`] with this to get the link the *next* block's
/// `prev` points at; the bytes already carry their own domain tag, so no prefix
/// is added here.
pub fn content_hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(Sha256::digest(bytes))
}

/// The member's per-workspace **identity keypair** (transport concept
/// §3.3): Ed25519, derived from the member's own recovery seed via the
/// same HKDF hierarchy — per-workspace (keeps the fresh-per-group rule),
/// deterministic (the phrase re-derives it after total loss), never
/// random. Returns `(signing key, public key hex)`.
pub fn derive_identity_key(seed: &[u8], id: &str) -> (SigningKey, String) {
    let sk_bytes = Zeroizing::new(hkdf32(seed, "molt-ws-identity", id.as_bytes()));
    let sk = SigningKey::from_bytes(&sk_bytes);
    let pk = hex::encode(sk.verifying_key().to_bytes());
    (sk, pk)
}

/// What a member signs to attest its recovery-phrase BACKUP during the
/// founding (`docs_archive/ritual/seed_backup_confirmation.md` ❻½): a domain tag
/// followed by the sha256 of the RATIFIED canonical table, so the
/// attestation is bound to exactly this ritual's charter and cannot
/// replay into another founding. It deliberately claims no key
/// possession beyond what the ratify signature already proved — it is
/// the second, separate human act ("my phrase is stored").
pub fn backup_confirm_bytes(table: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    let mut out = b"molt-backup-confirmed-v1".to_vec();
    out.extend_from_slice(&Sha256::digest(table));
    out
}

/// Sign `msg` with a member's identity key; returns the signature as
/// lowercase hex (64 bytes).
pub fn identity_sign(sk: &SigningKey, msg: &[u8]) -> String {
    hex::encode(sk.sign(msg).to_bytes())
}

/// Verify an identity signature (hex sig, hex pk) over `msg`. False on any
/// malformed input — never panics on untrusted data.
pub fn identity_verify(pk_hex: &str, msg: &[u8], sig_hex: &str) -> bool {
    let Ok(pk_bytes) = hex::decode(pk_hex) else {
        return false;
    };
    let Ok(pk_arr) = <[u8; 32]>::try_from(pk_bytes.as_slice()) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk_arr) else {
        return false;
    };
    let Ok(sig_bytes) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    vk.verify_strict(msg, &Signature::from_bytes(&sig_arr)).is_ok()
}

/// Decode the hex workspace id into the 32 raw bytes the AAD uses.
fn id_bytes(id: &str) -> Result<[u8; 32], StorageError> {
    let v = hex::decode(id).map_err(|e| StorageError::BadFile(format!("workspace id: {e}")))?;
    <[u8; 32]>::try_from(v.as_slice())
        .map_err(|_| StorageError::BadFile("workspace id is not 32 bytes".to_string()))
}

/// Where the device key lives for a given workspace root
/// (`<root>/../device.key`, i.e. `~/.moltrepublic/device.key` by default).
pub fn device_key_path(workspace_root: &Path) -> PathBuf {
    workspace_root
        .parent()
        .unwrap_or(workspace_root)
        .join("device.key")
}

/// Load the device key, creating it (0600) on first use.
pub fn load_or_create_device_key(path: &Path) -> Result<[u8; 32], StorageError> {
    match read_capped(path, READ_CAP_KEY, "device.key") {
        Ok(bytes) => <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
            StorageError::BadFile(format!("device key {} is not 32 bytes", path.display()))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let key: [u8; 32] = crate::os_random()?;
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(path) {
                Ok(mut f) => {
                    f.write_all(&key)?;
                    f.sync_all()?;
                    Ok(key)
                }
                // lost a creation race: the other creator's key is the key
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    load_or_create_device_key(path)
                }
                Err(e) => Err(e.into()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// `nonce || ciphertext` under `key`, bound to `aad` — the ONE sealing
/// shape of every device-sealed key blob (`keys/workspace.key`,
/// `keys/seed.sealed`). The wrappers below only pick the AAD domain.
fn seal_blob(key: &[u8; 32], aad: &[u8], msg: &[u8], what: &str) -> Result<Vec<u8>, StorageError> {
    let nonce: [u8; NONCE_LEN] = crate::os_random()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg, aad })
        .map_err(|_| StorageError::Crypto(format!("sealing the {what} failed")))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Open a [`seal_blob`] blob: too short → `BadFile`; not authenticating
/// (foreign device key, tampered, the other AAD domain) → `Crypto`.
fn unseal_blob(key: &[u8; 32], aad: &[u8], blob: &[u8], what: &str) -> Result<Vec<u8>, StorageError> {
    if blob.len() <= NONCE_LEN {
        return Err(StorageError::BadFile(format!("sealed {what} is too short")));
    }
    let (nonce, ct) = blob.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| {
            StorageError::Crypto(format!("unsealing the {what} failed (wrong device key?)"))
        })
}

/// Seal the workspace key to the device key (the workspace id is the AAD,
/// binding the blob to its workspace).
fn seal_workspace_key(
    device_key: &[u8; 32],
    id: &[u8; 32],
    ws_key: &[u8; 32],
) -> Result<Vec<u8>, StorageError> {
    seal_blob(device_key, id, ws_key, "workspace key")
}

/// Unseal `keys/workspace.key` with the device key.
fn unseal_workspace_key(
    device_key: &[u8; 32],
    id: &[u8; 32],
    blob: &[u8],
) -> Result<[u8; 32], StorageError> {
    let pt = unseal_blob(device_key, id, blob, "workspace key")?;
    <[u8; 32]>::try_from(pt.as_slice())
        .map_err(|_| StorageError::BadFile("unsealed workspace key is not 32 bytes".to_string()))
}

/// The AAD for `keys/seed.sealed` — its own domain (`molt-seed-v1` ‖ id),
/// so the sealed seed and the sealed workspace key can never be swapped
/// for one another on disk.
fn seed_seal_aad(id: &[u8; 32]) -> [u8; 44] {
    let mut aad = [0u8; 44];
    aad[..12].copy_from_slice(b"molt-seed-v1");
    aad[12..].copy_from_slice(id);
    aad
}

/// Seal the recovery-seed entropy to the device key (AAD
/// [`seed_seal_aad`]). Stored so the details panel can show the phrase
/// of an at-rest-unencrypted workspace (decision 2026-07-15); the opt-in
/// passphrase sealing (S6) removes the file.
fn seal_seed_entropy(
    device_key: &[u8; 32],
    id: &[u8; 32],
    entropy: &[u8],
) -> Result<Vec<u8>, StorageError> {
    seal_blob(device_key, &seed_seal_aad(id), entropy, "seed")
}

/// Unseal a `keys/seed.sealed` blob with the device key (AAD
/// [`seed_seal_aad`]). The ONE unseal path for the sealed seed — the phrase
/// readout and the export both go through here, so the wire format never
/// forks (S6 changes it in exactly one place).
fn unseal_seed_entropy(
    device_key: &[u8; 32],
    id: &[u8; 32],
    blob: &[u8],
) -> Result<Vec<u8>, StorageError> {
    unseal_blob(device_key, &seed_seal_aad(id), blob, "seed")
}

/// Read a workspace's recovery phrase back from `keys/seed.sealed`.
/// `None` for anything that isn't a healthy sealed seed — absent file
/// (pre-seed-storage workspace), foreign device key, tampered blob —
/// the Open screen shows an honest "not stored" instead of failing.
pub fn read_sealed_seed(root: &Path, ws_dir: &Path, id_hex: &str) -> Option<String> {
    let blob = match read_capped(&ws_dir.join("keys").join("seed.sealed"), READ_CAP_KEY, "seed.sealed") {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(dir = %ws_dir.display(), error = %e, "sealed seed unreadable");
            return None;
        }
    };
    let id = id_bytes(id_hex).ok()?;
    let device_key = match load_or_create_device_key(&device_key_path(root)) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(error = %e, "device key unavailable for the sealed seed");
            return None;
        }
    };
    let entropy = match unseal_seed_entropy(&device_key, &id, &blob) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(dir = %ws_dir.display(), error = %e, "sealed seed unusable");
            return None;
        }
    };
    Some(bip39::Mnemonic::from_entropy(&entropy).ok()?.to_string())
}

/// Decrypt just the genesis (frame 1 of segment 1) of a workspace directory —
/// enough for the Open screen to show a CLOSED workspace's roster and charter
/// without replaying its log or taking its lock. `None` for anything that
/// isn't a healthy readable genesis (foreign device key, corrupt frame, …).
pub fn peek_genesis(root: &Path, ws_dir: &Path, id_hex: &str) -> Option<EventEnvelope> {
    let id = id_bytes(id_hex).ok()?;
    let manifest = read_manifest(ws_dir).ok()?;
    let sealed = read_capped(&ws_dir.join(&manifest.crypto.key_file), READ_CAP_KEY, "workspace key").ok()?;
    let device_key = load_or_create_device_key(&device_key_path(root)).ok()?;
    let key = unseal_workspace_key(&device_key, &id, &sealed).ok()?;
    // the genesis is the log's first frame — while the log still HAS one.
    // WP4a compaction encrypts each segment under its own key and may drop
    // the earliest segments entirely, so try that first, then fall back to
    // the snapshot, which carries every genesis-derived fact by design (it
    // has to: the genesis is before the snapshot and never replayed).
    if let Ok(env) = genesis_frame_at(ws_dir, &key, &id) {
        return Some(env);
    }
    genesis_from_snapshot(ws_dir, &manifest, &key, &id)
}

/// Decrypt a workspace directory's `transport.state` without its LOCK, so
/// an observer can watch a live node's delivery bookkeeping (the file is
/// replaced atomically). `None` = absent or unreadable; never writes the
/// workspace.
pub fn peek_transport_state(ws_dir: &Path) -> Option<TransportState> {
    let manifest = read_manifest(ws_dir).ok()?;
    let (key, id) = open_key_material(ws_dir, &manifest).ok()?;
    read_transport_state_raw(ws_dir, &key, &id).ok()
}

/// Why the genesis frame (segment 1, seq 1) did not open. The three
/// readers (the Open screen's peek, the phrase check of a seal/unseal, the
/// import's blob check) map it to their own wording.
pub(crate) enum GenesisFault {
    /// The first segment holds no structurally valid frame.
    NoFrame,
    /// Neither key authenticates the frame.
    Auth,
}

/// Decrypt the genesis frame out of a first-segment image (`data` =
/// `log/000001.mlog`, on disk or inside a blob) under the segment's own
/// key, falling back to the workspace key for a half-migrated segment 1 —
/// the same rule `open_workspace`'s replay applies to every segment.
/// Decrypt only: the caller parses (the phrase check never needs to).
pub(crate) fn decrypt_genesis_frame(
    data: &[u8],
    seg_key: &[u8; 32],
    ws_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, GenesisFault> {
    let (frames, _torn) = split_frames(data);
    let first = frames.first().ok_or(GenesisFault::NoFrame)?;
    decrypt_frame(seg_key, id, 1, 1, first.nonce, first.ciphertext)
        .or_else(|e| {
            if seg_key == ws_key {
                Err(e)
            } else {
                decrypt_frame(ws_key, id, 1, 1, first.nonce, first.ciphertext)
            }
        })
        .map(Zeroizing::new)
        .map_err(|_| GenesisFault::Auth)
}

/// The genesis envelope as it lies in a workspace directory's first log
/// segment, under whatever key that segment uses (a compacted log gives
/// it its own DEK). The segment unreadable → `Io`; no frame → `Corrupt`;
/// not authenticating → `Crypto`.
pub(crate) fn genesis_frame_at(
    ws_dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<EventEnvelope, StorageError> {
    let seg_key = segkeys::read_table(ws_dir, ws_key, id)
        .ok()
        .flatten()
        .and_then(|t| t.dek(1))
        .unwrap_or(*ws_key);
    let data = read_capped(&ws_dir.join("log").join(segment_name(1)), READ_CAP_SEGMENT, "log segment")?;
    let plaintext = decrypt_genesis_frame(&data, &seg_key, ws_key, id).map_err(|f| match f {
        GenesisFault::NoFrame => StorageError::Corrupt("workspace has no genesis frame".to_string()),
        GenesisFault::Auth => StorageError::Crypto("the genesis frame does not authenticate".to_string()),
    })?;
    serde_json::from_slice(&plaintext)
        .map_err(|e| StorageError::Corrupt(format!("genesis envelope: {e}")))
}

/// Rebuild the genesis facts from the newest snapshot — the honest source once
/// compaction has dropped the segment the real genesis frame lived in. Every
/// field comes from persisted state (`rule_n` from the manifest's identity
/// card); the attestation set is deliberately empty, exactly as for a
/// checkpoint-recovered workspace: this is display/bootstrap metadata, never
/// consensus input, and the chain holds the authority either way.
fn genesis_from_snapshot(
    ws_dir: &Path,
    manifest: &WorkspaceManifest,
    key: &[u8; 32],
    id: &[u8; 32],
) -> Option<EventEnvelope> {
    list_sorted(&ws_dir.join("snapshots"), ".msnap")
        .into_iter()
        .rev()
        .find_map(|(at_seq, path)| read_snapshot(key, id, at_seq, &path).ok())
        .map(|snap| genesis_envelope_of(snap, manifest))
}

/// The genesis envelope a snapshot implies (every genesis-derived fact is
/// carried by design — the genesis itself is before the snapshot and never
/// replayed). Attestations and relays are not in the snapshot: empty.
pub(crate) fn genesis_envelope_of(
    snap: WorkspaceSnapshot,
    manifest: &WorkspaceManifest,
) -> EventEnvelope {
    let st = snap.state;
    EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts: st.founded_ts,
        by: st.member.clone(),
        body: WorkspaceEvent::Founded {
            name: st.name,
            rule_m: st.rule_m,
            rule_n: manifest.workspace.rule_n,
            member: st.member,
            roster: st.roster,
            identities: st.identities,
            attestations: Vec::new(),
            republic_id: st.republic_id,
            agenda: st.agenda,
            relays: Vec::new(),
            features: st.features,
        },
    }
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// The AAD that binds a frame to `(workspace, segment, seq)`.
fn frame_aad(id: &[u8; 32], segment: u64, seq: u64) -> [u8; 48] {
    let mut aad = [0u8; 48];
    aad[..32].copy_from_slice(id);
    aad[32..40].copy_from_slice(&segment.to_le_bytes());
    aad[40..48].copy_from_slice(&seq.to_le_bytes());
    aad
}

/// Encrypt + frame one plaintext.
fn encode_frame(
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    seq: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let nonce: [u8; NONCE_LEN] = crate::os_random()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let aad = frame_aad(id, segment, seq);
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| StorageError::Crypto("frame encryption failed".to_string()))?;
    let len = u32::try_from(ct.len())
        .map_err(|_| StorageError::Corrupt("frame over 4 GiB".to_string()))?;
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + NONCE_LEN + ct.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc32c::crc32c(&ct).to_le_bytes());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt one frame body back into its plaintext.
fn decrypt_frame(
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    seq: u64,
    nonce: &[u8],
    ct: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let aad = frame_aad(id, segment, seq);
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad })
        .map_err(|_| {
            StorageError::Crypto(format!(
                "frame authentication failed at segment {segment}, seq {seq} \
                 (tampered, transplanted, or wrong key)"
            ))
        })
}

/// Decrypt a single-frame state file (`transport.state`, `chain.state`,
/// `log/keys.state`): exactly one well-formed frame under `key`, at the
/// file's own AAD segment marker and seq 0.
fn decrypt_state_file(
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    data: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let frame = single_frame(data)
        .ok_or_else(|| StorageError::Corrupt("state-file framing".to_string()))?;
    decrypt_frame(key, id, segment, 0, frame.nonce, frame.ciphertext)
}

/// The one frame of a single-frame state file — `None` for anything else
/// (no frame, several, or a torn tail behind the one).
fn single_frame(data: &[u8]) -> Option<RawFrame<'_>> {
    single_frame_max(data, FRAME_MAX_LEN)
}

/// [`single_frame`] under a frame-length limit of its own.
pub(crate) fn single_frame_max(data: &[u8], max_len: u32) -> Option<RawFrame<'_>> {
    let (mut frames, torn) = split_frames_max(data, max_len);
    if frames.len() != 1 || torn.is_some() {
        return None;
    }
    frames.pop()
}

/// The frame-length limit a single-frame file cap implies.
fn frame_max_of(file_cap: u64) -> u32 {
    #[allow(clippy::as_conversions)] // usize → u64 is lossless
    let overhead = (FRAME_HEADER_LEN + NONCE_LEN) as u64;
    u32::try_from(file_cap.saturating_sub(overhead)).unwrap_or(u32::MAX)
}

/// The one size gate of the engine-state files, shared by writer and
/// reader: `bytes` is the whole file.
fn within_state_cap(what: &'static str, bytes: u64, cap: u64) -> Result<(), StorageError> {
    if bytes > cap {
        return Err(StorageError::TooLarge { what, bytes, cap });
    }
    Ok(())
}

/// Refuse a frame its reader would not load; warn once it passes half.
fn writable_state_frame(what: &'static str, frame: &[u8], cap: u64) -> Result<(), StorageError> {
    let bytes = u64::try_from(frame.len()).unwrap_or(u64::MAX);
    if let Err(e) = within_state_cap(what, bytes, cap) {
        tracing::error!(file = what, bytes, cap, "state_write=refused reason=too_large");
        return Err(e);
    }
    if bytes > cap / 2 {
        tracing::warn!(file = what, bytes, cap, "state_file=past_half_cap");
    }
    Ok(())
}

/// Read an engine-state file whole, its size gated before allocation.
fn read_state_file(path: &Path, what: &'static str, cap: u64) -> Result<Vec<u8>, StorageError> {
    within_state_cap(what, fs::metadata(path)?.len(), cap)?;
    Ok(read_capped(path, cap, what)?)
}

/// One structurally valid frame inside a segment buffer.
struct RawFrame<'a> {
    nonce: &'a [u8],
    ciphertext: &'a [u8],
    /// Byte offset just past this frame.
    end: usize,
}

/// Split a segment buffer into structurally valid frames. Returns the frames
/// and, when the buffer does not end on a frame boundary, the offset of the
/// first invalid byte (the torn tail begins there).
/// Does a structurally valid frame begin anywhere after `from`?
///
/// The discriminator between a torn write and in-place corruption (M6). The
/// writer only appends, so a torn append can have nothing behind its partial
/// frame: the file ends there. Anything valid behind the damage means the
/// file was whole, and the maximal-valid-prefix truncation would be
/// destroying acknowledged history rather than recovering a tail.
///
/// The CRC is only computed once a length has passed its sanity check, so
/// random bytes are rejected in a few instructions each; this runs once, on
/// a segment already known to be damaged.
fn has_valid_frame_after(data: &[u8], from: usize) -> bool {
    // BUDGETED (review 2026-08-25 S3): a planted tail whose every offset
    // reads as a plausible length costs one CRC over that length per
    // offset — quadratic, hours on a large segment, under the LOCK. Past a
    // few multiples of the segment the answer is "cannot classify", which
    // the caller treats as the conservative refusal.
    let mut budget = data.len().saturating_mul(TORN_SCAN_BUDGET_FACTOR);
    let mut pos = from.saturating_add(1);
    while pos + FRAME_HEADER_LEN + NONCE_LEN <= data.len() {
        let rest = &data[pos..];
        let len_bytes: [u8; 4] = rest[0..4].try_into().unwrap_or([0; 4]);
        let crc_bytes: [u8; 4] = rest[4..8].try_into().unwrap_or([0; 4]);
        let len = u32::from_le_bytes(len_bytes);
        if len != 0 && len <= FRAME_MAX_LEN {
            if let Ok(len_usize) = usize::try_from(len) {
                let total = FRAME_HEADER_LEN + NONCE_LEN + len_usize;
                if rest.len() >= total {
                    if budget < len_usize {
                        return false;
                    }
                    budget -= len_usize;
                    let ciphertext = &rest[FRAME_HEADER_LEN + NONCE_LEN..total];
                    if crc32c::crc32c(ciphertext) == u32::from_le_bytes(crc_bytes) {
                        return true;
                    }
                }
            }
        }
        pos += 1;
    }
    false
}

fn split_frames(data: &[u8]) -> (Vec<RawFrame<'_>>, Option<usize>) {
    split_frames_max(data, FRAME_MAX_LEN)
}

fn split_frames_max(data: &[u8], max_len: u32) -> (Vec<RawFrame<'_>>, Option<usize>) {
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let rest = &data[pos..];
        if rest.len() < FRAME_HEADER_LEN + NONCE_LEN {
            return (frames, Some(pos));
        }
        let len_bytes: [u8; 4] = rest[0..4].try_into().unwrap_or([0; 4]);
        let crc_bytes: [u8; 4] = rest[4..8].try_into().unwrap_or([0; 4]);
        let len = u32::from_le_bytes(len_bytes);
        if len == 0 || len > max_len {
            return (frames, Some(pos));
        }
        let Ok(len_usize) = usize::try_from(len) else {
            return (frames, Some(pos));
        };
        let total = FRAME_HEADER_LEN + NONCE_LEN + len_usize;
        if rest.len() < total {
            return (frames, Some(pos));
        }
        let nonce = &rest[FRAME_HEADER_LEN..FRAME_HEADER_LEN + NONCE_LEN];
        let ciphertext = &rest[FRAME_HEADER_LEN + NONCE_LEN..total];
        if crc32c::crc32c(ciphertext) != u32::from_le_bytes(crc_bytes) {
            return (frames, Some(pos));
        }
        pos += total;
        frames.push(RawFrame {
            nonce,
            ciphertext,
            end: pos,
        });
    }
    (frames, None)
}

// ---------------------------------------------------------------------------
// Paths, atomic writes, slug
// ---------------------------------------------------------------------------

/// Expand a leading `~` / `~/` against `$HOME`; leave other paths untouched.
pub fn expand_tilde(input: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if input == "~" {
        if let Some(h) = home {
            return h;
        }
    } else if let Some(rest) = input.strip_prefix("~/") {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(input)
}

// The slug rule lives in molt-core (shared vocabulary: the GUI previews
// the directory name live); re-exported here so storage callers keep
// their one import path.
pub use molt_core::slugify;

/// The directory name of a workspace: `<slug>.<short-id>`. Display names may
/// repeat; the id disambiguates. Never parsed back.
pub fn workspace_dirname(name: &str, id: &str) -> String {
    format!("{}.{}", slugify(name), &id[..id.len().min(6)])
}

/// Write a file atomically through the workspace's same-fs `tmp/` dir.
/// Create `dir` (and its parents) and make it owner-only: the plaintext
/// files inside follow the umask.
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    restrict_dir(dir)
}

fn restrict_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

thread_local! {
    /// Test seam ([`StorageHandle::__fail_next_sync`]).
    pub(crate) static FAIL_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn write_atomic(ws_dir: &Path, rel: &str, bytes: &[u8], mode_600: bool) -> Result<(), StorageError> {
    let tmp_dir = ws_dir.join("tmp");
    fs::create_dir_all(&tmp_dir)?;
    let tmp = tmp_dir.join(rel.replace('/', "_"));
    {
        // a FRESH file every time: a leftover (or planted) tmp file would
        // keep its own mode — `mode` applies at creation only — and a
        // symlink there would be followed (review 2026-08-25 S8)
        let _ = fs::remove_file(&tmp);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if mode_600 {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    let target = ws_dir.join(rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&tmp, &target)?;
    // make the rename itself durable: without the parent-dir fsync a power
    // loss can undo the rename even though the data blocks were synced. A
    // FAILED barrier is an error, not a swallowed success — the chain
    // commit's durability promise rests on it (review 2026-08-25 S9)
    if FAIL_SYNC.with(|f| f.replace(false)) {
        return Err(StorageError::InPlace(std::io::ErrorKind::Other.into()));
    }
    if let Some(parent) = target.parent() {
        File::open(parent).and_then(|d| d.sync_all()).map_err(StorageError::InPlace)?;
    }
    Ok(())
}

/// Seconds since the Unix epoch (pre-epoch clocks clamp to 0). The one
/// clock helper the storage layer, the engine and the tools share — event
/// timestamps and backup/trash age math must not drift apart.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Manifest & prefs I/O
// ---------------------------------------------------------------------------

/// Read and (leniently) parse a workspace's `manifest.toml`.
pub fn read_manifest(ws_dir: &Path) -> Result<WorkspaceManifest, StorageError> {
    let path = ws_dir.join("manifest.toml");
    let text = read_string_capped(&path, READ_CAP_TOML, "manifest.toml")?;
    let m: WorkspaceManifest = toml::from_str(&text)
        .map_err(|e| StorageError::BadFile(format!("{}: {e}", path.display())))?;
    if m.format != MANIFEST_FORMAT {
        return Err(StorageError::BadFile(format!(
            "{} is not a workspace manifest (format `{}`)",
            path.display(),
            m.format
        )));
    }
    // the key path is joined and, at a seal, zero-filled and unlinked — a
    // manifest is plaintext anyone syncing or importing can write, so only
    // the one canonical location is ever honoured (review 2026-08-25)
    if m.crypto.key_file != molt_core::DEFAULT_KEY_FILE {
        return Err(StorageError::BadFile(format!(
            "{}: key_file must be {}",
            path.display(),
            molt_core::DEFAULT_KEY_FILE
        )));
    }
    Ok(m)
}

fn write_manifest(ws_dir: &Path, m: &WorkspaceManifest) -> Result<(), StorageError> {
    let text = toml::to_string_pretty(m)
        .map_err(|e| StorageError::BadFile(format!("rendering manifest: {e}")))?;
    write_atomic(ws_dir, "manifest.toml", text.as_bytes(), false)
}

/// S7 — the verbatim blob a fetched backup stub holds, relative to its dir.
pub const RESTORED_BLOB_FILE: &str = "restore.molt.enc";

/// S7 (`backup_restore_design.md` §10): land a fetched backup blob as a
/// SEALED stub the Open list shows. The directory holds a minimal manifest
/// (the id pseudonym as its label — the real name is inside the ciphertext,
/// by design) and the blob byte-for-byte as the bucket served it. No key
/// material, no log: opening runs the verified restore pipeline. Refused
/// when any directory already carries this id.
pub fn write_restored_stub(
    root: &Path,
    id: &str,
    ts: u64,
    blob: &[u8],
) -> Result<PathBuf, StorageError> {
    if find_workspace_dir(root, id).is_some() {
        return Err(StorageError::BadFile(format!(
            "workspace {id} already exists locally"
        )));
    }
    let short: String = id.chars().take(12).collect();
    let dir = root.join(format!("restored-{short}"));
    create_private_dir(&dir)?;
    let manifest = WorkspaceManifest {
        format: MANIFEST_FORMAT.to_string(),
        version: STORAGE_VERSION,
        workspace: molt_core::ManifestWorkspace {
            id: id.to_string(),
            name: format!("restored {short}…"),
            created: ts,
            rule_m: 0,
            rule_n: 0,
        },
        crypto: molt_core::CryptoParams {
            sealed: molt_core::SEALED_RESTORED.to_string(),
            ..molt_core::CryptoParams::default()
        },
    };
    write_manifest(&dir, &manifest)?;
    write_atomic(&dir, RESTORED_BLOB_FILE, blob, true)?;
    Ok(dir)
}

/// Read a workspace's `prefs.toml` for a look; a missing or broken file
/// falls back to defaults. What is written back comes from [`load_prefs`].
pub fn read_prefs(ws_dir: &Path) -> WorkspacePrefs {
    load_prefs(ws_dir).unwrap_or_default()
}

/// [`read_prefs`] to change and write back: a file the disk does not hand
/// out is an error, or defaults would replace it.
///
/// # Errors
/// The file is there and cannot be read.
pub fn load_prefs(ws_dir: &Path) -> Result<WorkspacePrefs, StorageError> {
    use std::io::ErrorKind::{InvalidData, NotFound};
    match read_string_capped(&ws_dir.join("prefs.toml"), READ_CAP_TOML, "prefs.toml") {
        Ok(text) => Ok(toml::from_str(&text).unwrap_or_default()),
        Err(e) if matches!(e.kind(), NotFound | InvalidData) => Ok(WorkspacePrefs::default()),
        Err(e) => Err(e.into()),
    }
}

/// Rewrite a workspace's `prefs.toml` (atomic via `tmp/`).
pub fn write_prefs(ws_dir: &Path, p: &WorkspacePrefs) -> Result<(), StorageError> {
    let text = toml::to_string_pretty(p)
        .map_err(|e| StorageError::BadFile(format!("rendering prefs: {e}")))?;
    write_atomic(ws_dir, "prefs.toml", text.as_bytes(), false)
}

const WIKI_DRAFT_FILE: &str = "wiki_draft.json";

/// Seal a wiki draft written before drafts were sealed; a sealed one stays.
fn seal_plain_wiki_draft(ws_dir: &Path, key: &[u8; 32], id: &[u8; 32]) -> Result<(), StorageError> {
    let path = ws_dir.join(WIKI_DRAFT_FILE);
    let data = match read_capped(&path, READ_CAP_CONTENT, WIKI_DRAFT_FILE) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        // past the cap no build reads it, and it must not stay in the clear
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return remove_if_present(&path),
        Err(e) => return Err(e.into()),
    };
    if single_frame(&data).is_some() {
        return Ok(());
    }
    let frame = encode_frame(&wiki_draft_key(key, id), id, WIKI_DRAFT_SEGMENT, 0, &data)?;
    write_atomic(ws_dir, WIKI_DRAFT_FILE, &frame, true)
}

fn remove_if_present(path: &Path) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// [`remove_if_present`] for a named state file: a failure is
/// `Corrupt("removing <what>: ..")`.
fn remove_state_file(path: &Path, what: &str) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::Corrupt(format!("removing {what}: {e}"))),
    }
}
const BOARD_DRAFT_FILE: &str = "board_draft.json";
const BOARD_WAKES_FILE: &str = "board_wakes.json";

/// Reconcile the one `<prefix><ext>` image file in `dir` with `image`:
/// write the wanted bytes (atomic, skipped when identical), remove every
/// other `<prefix>*` (an older extension, or all of them for `None`).
fn reconcile_image(
    dir: &Path,
    prefix: &str,
    what: &str,
    image: Option<(String, Vec<u8>)>,
) -> Result<(), StorageError> {
    let want_name = image.as_ref().map(|(ext, _)| format!("{prefix}{ext}"));
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(prefix) && Some(&name) != want_name.as_ref() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    if let (Some(name), Some((_, bytes))) = (want_name, image) {
        if read_capped(&dir.join(&name), READ_CAP_CONTENT, what).is_ok_and(|have| have == bytes) {
            return Ok(()); // already materialized
        }
        write_atomic(dir, &name, &bytes, false)?;
    }
    Ok(())
}

/// Seal `bytes` as fixed-stride frames of one chunk each. An EMPTY input
/// is still one (empty) frame: an empty base is still a base (a republic
/// can ratify a cut with no documents left).
fn encode_stride_frames(
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    bytes: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::with_capacity(bytes.len() + 128);
    for (i, part) in bytes.chunks(WIKI_BASE_CHUNK).chain(bytes.is_empty().then_some(&[][..])).enumerate() {
        let seq = u64::try_from(i).unwrap_or(u64::MAX);
        out.extend_from_slice(&encode_frame(key, id, segment, seq, part)?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The LOCK
// ---------------------------------------------------------------------------

/// The held per-workspace flock; dropping it releases the lock.
struct WorkspaceLock {
    _file: File,
}

// Closing is not enough: a child between fork and exec still has the
// descriptor, and with it the lock.
impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self._file, rustix::fs::FlockOperation::Unlock);
    }
}

fn acquire_lock(ws_dir: &Path) -> Result<WorkspaceLock, StorageError> {
    let path = ws_dir.join("LOCK");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {
            // record the holder for the Busy message of the *next* claimant
            let mut f = &file;
            let _ = rustix::fs::ftruncate(&file, 0);
            let _ = f.write_all(std::process::id().to_string().as_bytes());
            Ok(WorkspaceLock { _file: file })
        }
        Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::AGAIN => {
            let holder = read_string_capped(&path, READ_CAP_KEY, "LOCK").unwrap_or_default();
            let holder = holder.trim();
            Err(StorageError::Busy(if holder.is_empty() {
                "unknown".to_string()
            } else {
                holder.to_string()
            }))
        }
        Err(e) => Err(StorageError::Io(e.into())),
    }
}

// ---------------------------------------------------------------------------
// The opened workspace
// ---------------------------------------------------------------------------

/// Facts available only at receipt. Never part of an outbox envelope.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum LocalVote {
    /// Local time when a stance started waiting for its card.
    ParkedAt(u64),
    /// A later signature stays outside the collected votes of older readers.
    Waiting {
        /// The uncounted signature of this approval.
        sig: String,
        /// Local time the wait began.
        since: u64,
        /// The peer height used for catch-up admission, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reported_head: Option<u64>,
        /// The local seal predates this wait, so replay must not clear it again.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        after_apply: bool,
    },
    /// A wiki card already conflicted when registered, before waiting votes drained.
    WikiConflict,
}

#[derive(serde::Serialize)]
struct LogEntry<'a> {
    #[serde(flatten)]
    env: &'a EventEnvelope,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_vote: Option<&'a LocalVote>,
}

/// What replaying the log (plus the newest snapshot) yields on open. The
/// append position is [`OpenedWorkspace::next_seq`] — the one source of
/// truth for where the log continues.
pub struct LoadedState {
    /// The newest valid snapshot, if any.
    pub snapshot: Option<WorkspaceSnapshot>,
    /// Envelopes with `seq > snapshot.at_seq`, in order.
    pub tail: Vec<EventEnvelope>,
    /// Local metadata keyed by the corresponding tail sequence.
    pub local_votes: BTreeMap<u64, LocalVote>,
    /// Frames written by a newer node that this build cannot apply. The
    /// frames themselves stay untouched on disk; only this count surfaces.
    /// Non-zero means the caller must not write to this workspace (a
    /// partial history would fork state).
    pub unknown_events: u64,
    /// The compaction floor (WP4a): the highest seq physically dropped from
    /// this log. 0 = the log is complete. A peer whose delivery cursor is at
    /// or below it can no longer be served from the log (§A.1 C2).
    pub compaction_floor: u64,
}

/// An open (locked) workspace directory: the append handle of the active
/// segment plus everything needed to frame, encrypt and rotate.
pub struct OpenedWorkspace {
    dir: PathBuf,
    /// The plaintext identity card.
    pub manifest: WorkspaceManifest,
    /// The local node preferences.
    pub prefs: WorkspacePrefs,
    key: Zeroizing<[u8; 32]>,
    id: [u8; 32],
    _lock: WorkspaceLock,
    /// The per-segment log key table (WP4a §A.3), once this workspace has
    /// been compacted at least once. `None` = never compacted: every segment
    /// is under the workspace key, exactly the pre-WP4a shape.
    seg_keys: Option<segkeys::SegmentKeyTable>,
    seg_no: u64,
    seg: File,
    seg_len: u64,
    /// The next seq this log expects (strictly monotonic).
    pub next_seq: u64,
    /// Unsynced appends are pending.
    dirty: bool,
    /// The segment past `synced_len` is not to be trusted: a write or an
    /// fsync failed. Nothing is appended before [`Self::cut_unsynced`].
    torn: bool,
    /// A rewrite may have put another file in the active segment's place:
    /// [`Self::cut_unsynced`] opens it anew.
    replaced: bool,
    /// The active segment's length and the next seq at the last good fsync.
    synced_len: u64,
    synced_next: u64,
    /// The first commit whose state is in place in a folder that did not
    /// sync: it stays in the log, and nothing from it on counts as synced.
    unsettled: Option<u64>,
    /// For tests: how the disk behaves.
    seam: Arc<WriterSeam>,
    /// `transport.state` as last decoded or written through this handle
    /// (S11): the file carries the whole MLS ratchet blob, and the
    /// supervisor's frequent cursor saves each read-modify-write it — one
    /// decrypt per open, not per save. `None` = not read yet, or the last
    /// write failed (the file's content is then unknown). Sound because
    /// the flock makes this handle the only writer of the file.
    transport: std::sync::Mutex<TransportState>,
}

impl OpenedWorkspace {
    /// The workspace directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Append one envelope to the active segment (rotating first when the
    /// segment is full). The write is buffered by the OS; call [`Self::sync`]
    /// (or let the writer task group-commit) to make it durable.
    pub fn append(&mut self, env: &EventEnvelope) -> Result<(), StorageError> {
        self.append_local(env, None)
    }

    fn append_local(&mut self, env: &EventEnvelope, local_vote: Option<&LocalVote>) -> Result<(), StorageError> {
        if env.seq != self.next_seq {
            return Err(StorageError::Corrupt(format!(
                "append out of order: got seq {}, expected {}",
                env.seq, self.next_seq
            )));
        }
        if self.torn {
            return Err(torn_tail());
        }
        if self.seg_len >= SEGMENT_ROTATE_BYTES {
            self.rotate()?;
        }
        let plaintext = serde_json::to_vec(&LogEntry { env, local_vote })
            .map_err(|e| StorageError::Corrupt(format!("encoding envelope: {e}")))?;
        if self.seam.refuse_seq.compare_exchange(env.seq, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            return Err(std::io::Error::from(std::io::ErrorKind::Other).into());
        }
        let frame = encode_frame(
            &self.segment_key(self.seg_no),
            &self.id,
            self.seg_no,
            env.seq,
            &plaintext,
        )?;
        if let Err(e) = self.write_frame(&frame) {
            self.torn = true;
            return Err(e.into());
        }
        self.seg_len += u64::try_from(frame.len()).unwrap_or(u64::MAX);
        self.next_seq += 1;
        self.dirty = true;
        Ok(())
    }

    fn write_frame(&mut self, frame: &[u8]) -> std::io::Result<()> {
        let fits = || self.seam.still_fit.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        if self.seam.disk_full.load(Ordering::SeqCst) && !fits() {
            self.seg.write_all(&frame[..frame.len() / 2])?;
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.seg.write_all(frame)
    }

    /// Cut the segment back to its last good fsync. A later fsync that
    /// succeeds says nothing of what an earlier one lost.
    fn cut_unsynced(&mut self) -> Result<(), StorageError> {
        if self.replaced {
            // it held exactly the synced frames, before and after
            let path = self.dir.join("log").join(segment_name(self.seg_no));
            self.seg = OpenOptions::new().append(true).open(&path)?;
            self.synced_len = self.seg.metadata()?.len();
            if let Some(parent) = path.parent() {
                File::open(parent)?.sync_all()?;
            }
        }
        self.seg.set_len(self.synced_len)?;
        (self.seg_len, self.next_seq) = (self.synced_len, self.synced_next);
        self.fsync()?;
        (self.dirty, self.torn, self.replaced) = (false, false, false);
        Ok(())
    }

    /// The newest seq that is on disk with all that belongs to it.
    fn synced_through(&self) -> u64 {
        self.unsettled.unwrap_or(self.synced_next).saturating_sub(1)
    }

    /// Sync the folder a commit's state was put into.
    fn settle_folder(&mut self) -> Result<(), StorageError> {
        if self.unsettled.is_some() {
            if self.seam.folder_fails() {
                return Err(StorageError::InPlace(std::io::ErrorKind::Other.into()));
            }
            File::open(&self.dir).and_then(|d| d.sync_all()).map_err(StorageError::InPlace)?;
            self.unsettled = None;
        }
        Ok(())
    }

    fn fsync(&self) -> std::io::Result<()> {
        if self.seam.fsync_fails.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::Other.into());
        }
        self.seam.fsyncs.fetch_add(1, Ordering::SeqCst);
        self.seg.sync_data()
    }

    /// The key one segment's frames are encrypted under: its own data key
    /// once the log has been migrated (WP4a §A.3), else the workspace key —
    /// which is where every segment of a never-compacted workspace lives.
    fn segment_key(&self, no: u64) -> [u8; 32] {
        self.seg_keys
            .as_ref()
            .and_then(|t| t.dek(no))
            .unwrap_or(*self.key)
    }

    /// Decrypt one log frame, tolerating a **half-finished migration**: the
    /// table gets its DEKs before the segment files are rewritten (losing the
    /// key of an already-rewritten segment would lose the log), so a crash in
    /// between leaves segments that are still under the workspace key while
    /// the table already names a DEK. Trying the DEK first and the workspace
    /// key second makes the migration crash-safe and repeatable; a genuinely
    /// bad frame still fails, with the DEK error (the expected one).
    fn decrypt_log_frame(
        &self,
        no: u64,
        seq: u64,
        nonce: &[u8],
        ct: &[u8],
    ) -> Result<Vec<u8>, StorageError> {
        let dek = self.seg_keys.as_ref().and_then(|t| t.dek(no));
        match dek {
            Some(dek) => match decrypt_frame(&dek, &self.id, no, seq, nonce, ct) {
                Ok(p) => Ok(p),
                Err(e) => decrypt_frame(&self.key, &self.id, no, seq, nonce, ct).map_err(|_| e),
            },
            None => decrypt_frame(&self.key, &self.id, no, seq, nonce, ct),
        }
    }

    /// The compaction floor: the highest seq physically dropped (0 = the log
    /// is complete).
    pub fn compaction_floor(&self) -> u64 {
        self.seg_keys.as_ref().map(|t| t.floor).unwrap_or(0)
    }

    /// **F6 migration: put every existing segment under its own data key.**
    /// Idempotent and crash-safe — the table (with the new keys AND each
    /// segment's first seq) is written first, then each segment is rewritten
    /// via `tmp/` + rename; a crash leaves a segment readable under either
    /// key ([`Self::decrypt_log_frame`]) and the next run finishes the job.
    /// Runs once, before the first drop: from then on there is exactly ONE
    /// deletion class (erase the key, unlink the file).
    pub fn migrate_to_segment_keys(&mut self) -> Result<(), StorageError> {
        // the active segment is rewritten from what is ON DISK, so any
        // buffered append has to be there first
        self.sync()?;
        let mut table = self.seg_keys.clone().unwrap_or_else(segkeys::SegmentKeyTable::new);
        // 1) every segment gets an entry (number, first seq, fresh key).
        // Once the table exists, "no key" below its highest entry means
        // ERASED by a drop, not unmigrated: a dropped file that reappears
        // (an unlink error, a sync tool restoring it) must not be minted a
        // fresh key and a bogus first seq — that poisoned the table and the
        // next open failed on it (review 2026-08-25 S2)
        let highest_keyed = table.highest_no();
        let segments = list_sorted(&self.dir.join("log"), ".mlog");
        let mut seq = table.floor;
        for (no, path) in &segments {
            if table.dek(*no).is_none() && highest_keyed.is_some_and(|h| *no < h) {
                tracing::warn!(segment = no, "an erased segment's file is back, not resurrecting it");
                continue;
            }
            let first_seq = seq + 1;
            if table.dek(*no).is_none() {
                table.put(segkeys::SegmentKey {
                    no: *no,
                    first_seq,
                    dek: segkeys::SegmentKeyTable::fresh_dek()?,
                    realigned: false,
                });
            }
            let data = read_capped(path, READ_CAP_SEGMENT, "log segment")?;
            let (frames, _torn) = split_frames(&data);
            seq += u64::try_from(frames.len()).unwrap_or(0);
        }
        self.install_table(table)?;

        // 2) rewrite each segment under its key (skipping ones already done)
        for (no, path) in &segments {
            if highest_keyed.is_some_and(|h| *no < h)
                && self.seg_keys.as_ref().and_then(|t| t.dek(*no)).is_none()
            {
                continue; // erased, see above
            }
            let data = read_capped(path, READ_CAP_SEGMENT, "log segment")?;
            let (frames, torn) = split_frames(&data);
            if torn.is_some() {
                return Err(StorageError::Corrupt(format!(
                    "segment {} has a torn tail - not migrating a damaged log",
                    path.display()
                )));
            }
            let Some(dek) = self.seg_keys.as_ref().and_then(|t| t.dek(*no)) else {
                continue;
            };
            let first_seq = self
                .seg_keys
                .as_ref()
                .and_then(|t| t.first_seq(*no))
                .unwrap_or(1);
            let mut out = Vec::with_capacity(data.len());
            let mut migrated = false;
            for (i, frame) in frames.iter().enumerate() {
                let seq = first_seq + u64::try_from(i).unwrap_or(0);
                // a frame already under the DEK stays in the output: a run
                // after a killed migration appends under the DEK into a
                // segment whose older frames are not rewritten yet
                let plaintext = match decrypt_frame(&dek, &self.id, *no, seq, frame.nonce, frame.ciphertext) {
                    Ok(p) => p,
                    Err(_) => {
                        migrated = true;
                        decrypt_frame(&self.key, &self.id, *no, seq, frame.nonce, frame.ciphertext)?
                    }
                };
                out.extend_from_slice(&encode_frame(&dek, &self.id, *no, seq, &plaintext)?);
            }
            if !migrated {
                continue; // this segment was already rewritten
            }
            let rel = format!("log/{}", segment_name(*no));
            // the ACTIVE segment's append handle points at the replaced
            // file, also when the replacing fails half-way: nothing is
            // appended before it is open again
            if *no == self.seg_no {
                (self.torn, self.replaced) = (true, true);
            }
            write_atomic(&self.dir, &rel, &out, false)?;
            if self.seam.reopen_fails.swap(false, Ordering::SeqCst) {
                return Err(std::io::Error::from(std::io::ErrorKind::Other).into());
            }
            if self.replaced {
                self.cut_unsynced()?;
            }
        }
        // the log is now under per-segment keys, which a pre-WP4a binary
        // cannot read: raise the version gate NOW, not only at the first
        // drop, or such a binary reports "corrupt" instead of "newer"
        self.bump_pruned_version()?;
        Ok(())
    }

    /// Write the key table and use what the disk then holds: a segment made
    /// without its entry is gone at the next open.
    fn install_table(&mut self, table: segkeys::SegmentKeyTable) -> Result<(), StorageError> {
        let written = segkeys::write_table(&self.dir, &self.key, &self.id, &table);
        if matches!(written, Ok(()) | Err(StorageError::InPlace(_))) {
            self.seg_keys = Some(table);
        }
        written
    }

    /// **Drop every segment that lies entirely at or below `floor`** — erase
    /// its data key, then unlink the file (WP4a §A.4 order: the key first, so
    /// a crash cannot leave readable bytes without a key entry). Partially
    /// covered segments are never touched: compaction drops whole segments,
    /// it never rewrites one. The active segment is never dropped.
    ///
    /// Requires the F6 migration (a log still under the workspace key would
    /// leave decryptable bytes behind on an unlink); it is a no-op otherwise.
    /// Returns how many segments went.
    pub fn drop_segments_below(&mut self, floor: u64) -> Result<usize, StorageError> {
        let Some(mut table) = self.seg_keys.clone() else {
            return Ok(0);
        };
        let segments = list_sorted(&self.dir.join("log"), ".mlog");
        // (segment, its file, its last seq)
        let mut doomed: Vec<(u64, PathBuf, u64)> = Vec::new();
        for (idx, (no, path)) in segments.iter().enumerate() {
            if *no == self.seg_no {
                continue;
            }
            // the segment's last seq = the next segment's first_seq - 1
            let Some(first) = table.first_seq(*no) else {
                continue;
            };
            let next_first = segments
                .get(idx + 1)
                .and_then(|(n, _)| table.first_seq(*n))
                .unwrap_or(self.next_seq);
            let last = next_first.saturating_sub(1);
            if last <= floor && first <= last {
                doomed.push((*no, path.clone(), last));
            }
        }
        if doomed.is_empty() {
            return Ok(0);
        }
        let dropped_to = doomed
            .iter()
            .map(|(_, _, last)| *last)
            .max()
            .unwrap_or(table.floor);
        for (no, _, _) in &doomed {
            table.forget(*no);
        }
        table.floor = table.floor.max(dropped_to);
        // 1) the keys are gone and durable …
        self.install_table(table)?;
        // 2) … only then the bytes (a crash in between leaves files nobody
        //    can read, which the next run unlinks)
        for (no, path, _) in &doomed {
            let _ = fs::remove_file(path);
            // part of it may be sealed under the workspace key (§24)
            let _ = fs::remove_file(self.dir.join("log").join(realign_kept_name(*no)));
        }
        Ok(doomed.len())
    }

    /// Unlink log segments the table has no key for — the crash-recovery half
    /// of [`Self::drop_segments_below`] (§A.4: orphans under the floor are
    /// cleaned by the next run). Their bytes are already worthless.
    fn sweep_keyless_segments(&self) -> usize {
        let Some(table) = self.seg_keys.as_ref() else {
            return 0;
        };
        let mut swept = 0;
        for (no, path) in list_sorted(&self.dir.join("log"), ".mlog") {
            if table.dek(no).is_none() && fs::remove_file(&path).is_ok() {
                tracing::info!(segment = no, "swept a log segment whose key was erased");
                swept += 1;
            }
        }
        let kept = fs::read_dir(self.dir.join("log")).into_iter().flatten().flatten().filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let no = name.strip_prefix(REALIGN_KEPT)?.strip_prefix('-')?.parse::<u64>().ok()?;
            Some((no, e.path()))
        });
        for (no, path) in kept {
            if table.dek(no).is_none() && fs::remove_file(&path).is_ok() {
                tracing::info!(segment = no, "swept a kept damaged segment whose key was erased");
            }
        }
        swept
    }

    /// fsync the active segment (the group-commit point).
    pub fn sync(&mut self) -> Result<(), StorageError> {
        if self.torn {
            return Err(torn_tail());
        }
        if self.dirty {
            if let Err(e) = self.fsync() {
                self.torn = true;
                return Err(e.into());
            }
            self.dirty = false;
            (self.synced_len, self.synced_next) = (self.seg_len, self.next_seq);
        }
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), StorageError> {
        self.sync()?;
        let no = self.seg_no.saturating_add(1);
        // a compacted log gives every segment its own key — minted and made
        // DURABLE before the first frame lands in it, or a crash would leave
        // frames nobody holds a key for (unrecoverable, unlike the reverse)
        if let Some(table) = self.seg_keys.clone() {
            let mut table = table;
            table.put(segkeys::SegmentKey {
                no,
                first_seq: self.next_seq,
                dek: segkeys::SegmentKeyTable::fresh_dek()?,
                realigned: false,
            });
            self.install_table(table)?;
        }
        let path = self.dir.join("log").join(segment_name(no));
        self.seg = OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(path)?;
        self.seg_no = no;
        (self.seg_len, self.synced_len) = (0, 0);
        Ok(())
    }

    /// Write a state snapshot (atomic via `tmp/` + rename; a torn snapshot
    /// never shadows an older valid one), then prune to the newest
    /// [`SNAPSHOTS_KEPT`].
    /// One the reader would refuse is not written (and prunes nothing).
    pub fn write_snapshot(&mut self, snap: &WorkspaceSnapshot) -> Result<(), StorageError> {
        self.write_snapshot_capped(snap, READ_CAP_SNAPSHOT)
    }

    fn write_snapshot_capped(&mut self, snap: &WorkspaceSnapshot, cap: u64) -> Result<(), StorageError> {
        let plaintext = serde_json::to_vec(snap)
            .map_err(|e| StorageError::Corrupt(format!("encoding snapshot: {e}")))?;
        let frame = encode_frame(&self.key, &self.id, SNAPSHOT_SEGMENT, snap.at_seq, &plaintext)?;
        writable_state_frame("snapshot", &frame, cap)?;
        write_atomic(&self.dir, &snapshot_rel(snap.at_seq), &frame, false)?;
        self.prune_snapshots();
        Ok(())
    }

    fn prune_snapshots(&self) {
        let mut files = list_sorted(&self.dir.join("snapshots"), ".msnap");
        files.reverse(); // newest first
        for (_, path) in files.into_iter().skip(SNAPSHOTS_KEPT) {
            let _ = fs::remove_file(path);
        }
    }

    /// Rewrite the manifest's display name (atomic; no-op when unchanged).
    /// The directory name deliberately stays — it is never parsed back.
    pub fn set_display_name(&mut self, name: &str) -> Result<(), StorageError> {
        if self.manifest.workspace.name == name {
            return Ok(());
        }
        self.manifest.workspace.name = name.to_string();
        write_manifest(&self.dir, &self.manifest)
    }

    /// Reconcile the workspace's `logo.<ext>` file with the applied image
    /// state: write the wanted bytes (atomic, skipped when identical),
    /// remove every other `logo.*`. `None` removes the logo entirely.
    pub fn set_logo(&mut self, logo: Option<(String, Vec<u8>)>) -> Result<(), StorageError> {
        reconcile_image(&self.dir, "logo.", "logo", logo)
    }

    /// The per-member twin of [`WorkspaceStore::set_logo`]: reconcile ONE
    /// member's `avatar-<stem>.<ext>` with its applied profile picture,
    /// dropping any other file of that stem. `None` removes it. The stem
    /// is the engine's stable per-member name — nothing here parses it back.
    pub fn set_avatar(
        &mut self,
        stem: &str,
        avatar: Option<(String, Vec<u8>)>,
    ) -> Result<(), StorageError> {
        // the stem lands in a file name: keep the path-escape door shut here
        // too, not only at the (single, sanitizing) caller
        if stem.is_empty() || !stem.chars().all(|c| c.is_alphanumeric() || c == '-') {
            return Err(StorageError::BadFile(format!("bad avatar name: {stem}")));
        }
        reconcile_image(&self.dir, &format!("avatar-{stem}."), "avatar", avatar)
    }

    /// Persist new prefs for this workspace.
    pub fn set_prefs(&mut self, p: WorkspacePrefs) -> Result<(), StorageError> {
        write_prefs(&self.dir, &p)?;
        self.prefs = p;
        Ok(())
    }

    /// Read `transport.state` (transport concept §6): node-local encrypted
    /// transport bookkeeping. An absent or damaged file falls back to
    /// defaults, one that cannot be read refuses the open. For the resendable state (cursors, ratchets, queue
    /// credentials) that costs resends/re-negotiation, never history — but
    /// since N1 (v3) the file may also hold `nostr_sk`, the seat's
    /// NON-re-derivable transport secret (its salting ticket died with the
    /// ritual), so a fallback on an EXISTING file is a loud, named loss,
    /// not a shrug (see [`read_transport_state_at`]). Decoded once, at the
    /// open (S11), then served from the cache every write keeps current.
    pub fn read_transport_state(&self) -> TransportState {
        self.transport.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Rewrite `transport.state` atomically (via `tmp/`, mode 0600), old
    /// content discarded — this file must never accrete history (from T2
    /// it holds ratchet state whose deletion IS forward secrecy).
    pub fn write_transport_state(&self, state: &TransportState) -> Result<(), StorageError> {
        // the lock spans the write: cache and file move together
        let mut cache = self.transport.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let refused = self.seam.state_fails.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        if !refused && self.seam.folder_fails() {
            FAIL_SYNC.with(|f| f.set(true));
        }
        let written = if refused {
            Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into())
        } else {
            write_transport_state_at(&self.dir, &self.key, &self.id, state)
        };
        // any other error leaves the old file, and the cache with it
        if matches!(written, Ok(()) | Err(StorageError::InPlace(_))) {
            *cache = TransportState { version: TRANSPORT_STATE_VERSION, ..state.clone() };
        }
        written
    }

    /// Read `chain.state`: the republic's persistent commit-block chain
    /// (`docs_archive/chain/persistent_chain.md`). Absent → `Ok(empty)` (a
    /// pre-chain or freshly-founded-before-write workspace). PRESENT but
    /// unreadable → a typed error (L7): a damaged chain read as "no chain"
    /// made the open run a chain republic CHAINLESS on the legacy counted
    /// path, and the next governance write then overwrote the damaged
    /// file — destroying the evidence. Same policy as
    /// `sealing::chain_version_floor` and the import path: on this file,
    /// present-but-unreadable is the dangerous case, never "absent".
    pub fn read_chain(
        &self,
    ) -> Result<(Option<molt_core::CheckpointState>, Vec<molt_core::ChainBlock>), StorageError>
    {
        read_chain_at(&self.dir, &self.key, &self.id)
    }

    /// WP4b stage 5: raise the manifest to [`molt_core::STORAGE_VERSION_PRUNED`]
    /// once — the additive-only stop for older binaries (they refuse the
    /// whole workspace at the manifest gate instead of running chainless
    /// on a partial view). Idempotent.
    pub fn bump_lock_version(&mut self) -> Result<(), StorageError> {
        if self.manifest.version >= molt_core::STORAGE_VERSION_LOCK {
            return Ok(());
        }
        // B-F3: the version is raised in memory only once it is on disk -
        // else a failed write leaves every later call a no-op at v3
        let mut raised = self.manifest.clone();
        raised.version = molt_core::STORAGE_VERSION_LOCK;
        write_manifest(&self.dir, &raised)?;
        self.manifest = raised;
        Ok(())
    }

    /// [`Self::write_chain`] behind the manifest walls its content needs,
    /// raised first: a crash in between only over-describes.
    /// `block_v2` is a claim the chain cannot prove yet (a coordinator's
    /// word at an anchor below the switch): it only ever raises the wall.
    pub fn write_chain_walled(
        &mut self,
        blob: Option<&molt_core::CheckpointState>,
        chain: &[molt_core::ChainBlock],
        block_v2: bool,
    ) -> Result<(), StorageError> {
        if blob.is_some() {
            self.bump_pruned_version()?;
        }
        if block_v2 {
            self.bump_block_v2_version()?;
        }
        if let Some(wall) = chain_wall(blob, chain) {
            self.raise_version(wall)?;
        }
        self.write_chain(blob, chain)
    }

    /// Raise the manifest to [`molt_core::STORAGE_VERSION_BLOCK_V2`] once,
    /// before a chain that enables the v2 identity reaches the disk.
    /// Idempotent.
    pub fn bump_block_v2_version(&mut self) -> Result<(), StorageError> {
        self.raise_version(molt_core::STORAGE_VERSION_BLOCK_V2)
    }

    /// Raise the manifest to `version` once; idempotent.
    pub fn raise_version(&mut self, version: u32) -> Result<(), StorageError> {
        if self.manifest.version >= version {
            return Ok(());
        }
        let mut raised = self.manifest.clone();
        raised.version = version;
        write_manifest(&self.dir, &raised)?;
        self.manifest = raised;
        Ok(())
    }

    /// WP4b stage 5 (see [`Self::bump_lock_version`] for the lock's twin).
    pub fn bump_pruned_version(&mut self) -> Result<(), StorageError> {
        if self.manifest.version >= molt_core::STORAGE_VERSION_PRUNED {
            return Ok(());
        }
        let mut raised = self.manifest.clone();
        raised.version = molt_core::STORAGE_VERSION_PRUNED;
        write_manifest(&self.dir, &raised)?;
        self.manifest = raised;
        Ok(())
    }

    /// Rewrite `chain.state` atomically (via `tmp/`, mode 0600). The chain is
    /// append-only in meaning but written whole each time (it is small — one
    /// block per committed governance change, not per message).
    pub fn write_chain(
        &self,
        blob: Option<&molt_core::CheckpointState>,
        chain: &[molt_core::ChainBlock],
    ) -> Result<(), StorageError> {
        // an older binary must never open a chain it cannot verify
        if chain_wall(blob, chain).is_some_and(|v| self.manifest.version < v) {
            return Err(StorageError::Corrupt("a chain under an older manifest".to_string()));
        }
        let plaintext = match blob {
            // WP4b: a pruned holder persists the checkpoint blob next to
            // its suffix. A FULL chain keeps the bare-array layout, so
            // pre-checkpoint files and unpruned republics stay byte-shaped
            // as before (additive rule).
            Some(blob) => serde_json::to_vec(&ChainStateFile::Pruned {
                checkpoint_blob: blob.clone(),
                blocks: chain.to_vec(),
            }),
            None => serde_json::to_vec(chain),
        }
        .map_err(|e| StorageError::Corrupt(format!("encoding chain.state: {e}")))?;
        let frame = encode_frame(
            &chain_state_key(&self.key, &self.id),
            &self.id,
            CHAIN_SEGMENT,
            0,
            &plaintext,
        )?;
        writable_state_frame("chain.state", &frame, READ_CAP_SNAPSHOT)?;
        write_atomic(&self.dir, "chain.state", &frame, true)
    }

    /// The fired `wait_due` keys (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4): local to
    /// this node, sealed, never exported. Absent = none.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_board_wakes(&self) -> Result<Vec<String>, StorageError> {
        let data = match read_capped(&self.dir.join(BOARD_WAKES_FILE), READ_CAP_STATE, BOARD_WAKES_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StorageError::Corrupt(format!("reading {BOARD_WAKES_FILE}: {e}"))),
        };
        let plain = decrypt_state_file(&board_wakes_key(&self.key, &self.id), &self.id, BOARD_WAKES_SEGMENT, &data)?;
        serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Corrupt(format!("decoding {BOARD_WAKES_FILE}: {e}")))
    }

    /// The local board draft (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7):
    /// staged acts not yet proposed, sealed, never exported. Absent = "".
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_board_draft(&self) -> Result<String, StorageError> {
        let data = match read_capped(&self.dir.join(BOARD_DRAFT_FILE), READ_CAP_CONTENT, BOARD_DRAFT_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(e) => return Err(StorageError::Corrupt(format!("reading {BOARD_DRAFT_FILE}: {e}"))),
        };
        let plain = decrypt_state_file(&board_draft_key(&self.key, &self.id), &self.id, BOARD_DRAFT_SEGMENT, &data)?;
        String::from_utf8(plain)
            .map_err(|e| StorageError::Corrupt(format!("decoding {BOARD_DRAFT_FILE}: {e}")))
    }

    /// The local wiki draft (`shared_memory_real.md` §9.2): the member's
    /// unvoted working copy, sealed, never exported. Absent = "". A file
    /// that is not one frame (a pre-seal plaintext draft) reads as none and
    /// is removed.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_wiki_draft(&self) -> Result<String, StorageError> {
        let path = self.dir.join(WIKI_DRAFT_FILE);
        let data = match read_capped(&path, READ_CAP_CONTENT, WIKI_DRAFT_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(e) => return Err(StorageError::Corrupt(format!("reading {WIKI_DRAFT_FILE}: {e}"))),
        };
        if single_frame(&data).is_none() {
            tracing::warn!(file = WIKI_DRAFT_FILE, action = "dropped", "unsealed draft");
            remove_if_present(&path)?;
            return Ok(String::new());
        }
        let plain = decrypt_state_file(&wiki_draft_key(&self.key, &self.id), &self.id, WIKI_DRAFT_SEGMENT, &data)?;
        String::from_utf8(plain).map_err(|e| StorageError::Corrupt(format!("decoding {WIKI_DRAFT_FILE}: {e}")))
    }

    /// Rewrite the wiki draft (atomic, sealed); empty removes the file.
    pub fn write_wiki_draft(&self, draft: &str) -> Result<(), StorageError> {
        let key = wiki_draft_key(&self.key, &self.id);
        self.write_sealed_draft(WIKI_DRAFT_FILE, &key, WIKI_DRAFT_SEGMENT, draft)
    }

    fn write_sealed_draft(
        &self,
        file: &str,
        key: &[u8; 32],
        segment: u64,
        draft: &str,
    ) -> Result<(), StorageError> {
        if draft.is_empty() {
            return remove_if_present(&self.dir.join(file));
        }
        let frame = encode_frame(key, &self.id, segment, 0, draft.as_bytes())?;
        write_atomic(&self.dir, file, &frame, true)
    }

    /// Rewrite the board draft (atomic, sealed); empty removes the file.
    pub fn write_board_draft(&self, draft: &str) -> Result<(), StorageError> {
        let key = board_draft_key(&self.key, &self.id);
        self.write_sealed_draft(BOARD_DRAFT_FILE, &key, BOARD_DRAFT_SEGMENT, draft)
    }

    /// The sealing lock's state ([`CHAIN_LOCK_FILE`]); `None` = no file.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_chain_lock(&self) -> Result<Option<Vec<u8>>, StorageError> {
        let data = match read_capped(&self.dir.join(CHAIN_LOCK_FILE), READ_CAP_STATE, CHAIN_LOCK_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StorageError::Corrupt(format!("reading {CHAIN_LOCK_FILE}: {e}"))),
        };
        decrypt_state_file(&chain_lock_key(&self.key, &self.id), &self.id, CHAIN_LOCK_SEGMENT, &data).map(Some)
    }

    /// Rewrite [`CHAIN_LOCK_FILE`] (atomic, sealed).
    pub fn write_chain_lock(&self, bytes: &[u8]) -> Result<(), StorageError> {
        let frame = encode_frame(&chain_lock_key(&self.key, &self.id), &self.id, CHAIN_LOCK_SEGMENT, 0, bytes)?;
        write_atomic(&self.dir, CHAIN_LOCK_FILE, &frame, true)
    }

    /// Rewrite `board_wakes.json` (atomic, sealed).
    pub fn write_board_wakes(&self, keys: &[String]) -> Result<(), StorageError> {
        let plain = serde_json::to_vec(keys)
            .map_err(|e| StorageError::Corrupt(format!("encoding {BOARD_WAKES_FILE}: {e}")))?;
        let frame = encode_frame(
            &board_wakes_key(&self.key, &self.id),
            &self.id,
            BOARD_WAKES_SEGMENT,
            0,
            &plain,
        )?;
        write_atomic(&self.dir, BOARD_WAKES_FILE, &frame, true)
    }

    /// The purse's keys records (wallet plan §9); absent = none.
    ///
    /// # Errors
    /// [`StorageError::WalletKeysDamaged`] when the file does not
    /// authenticate or parse; I/O otherwise.
    pub fn read_wallet_keys(&self) -> Result<WalletRecords, StorageError> {
        let data = match read_capped(&self.dir.join(WALLET_KEYS_FILE), READ_CAP_STATE, WALLET_KEYS_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(StorageError::WalletKeysDamaged),
            Err(e) => return Err(e.into()),
        };
        decode_wallet_keys_file(&self.key, &self.id, &data)
    }

    fn write_wallet_keys(&self, records: &[Zeroizing<Vec<u8>>]) -> Result<(), StorageError> {
        write_wallet_keys_at(&self.dir, &self.key, &self.id, records)
    }

    /// Add one keys record; a record already held is a no-op. A damaged
    /// file is never replaced (design I16) - set it aside first.
    pub fn append_wallet_keys(&self, record: &[u8]) -> Result<(), StorageError> {
        let mut records = self.read_wallet_keys()?;
        if records.iter().any(|r| r.as_slice() == record) {
            return Ok(());
        }
        records.push(Zeroizing::new(record.to_vec()));
        self.write_wallet_keys(&records)
    }

    /// Keep only `keep`, the purse's record, once the purse committed.
    /// Refuses when `keep` is not held: the share it names must survive.
    pub fn prune_wallet_keys(&self, keep: &[u8]) -> Result<(), StorageError> {
        let mut records = self.read_wallet_keys()?;
        if !records.iter().any(|r| r.as_slice() == keep) {
            return Err(StorageError::BadFile("wallet_keys.state: the kept record is not held".to_string()));
        }
        records.retain(|r| r.as_slice() == keep);
        self.write_wallet_keys(&records)
    }

    /// Drop exactly these records (other runs', once the purse committed
    /// and this seat holds none of it); a record not named stays.
    pub fn drop_wallet_keys(&self, drop: &[Zeroizing<Vec<u8>>]) -> Result<(), StorageError> {
        let mut records = self.read_wallet_keys()?;
        let before = records.len();
        records.retain(|r| !drop.iter().any(|d| d.as_slice() == r.as_slice()));
        if records.len() == before {
            return Ok(());
        }
        self.write_wallet_keys(&records)
    }

    /// A retired copy's keys records join this workspace's (design I12).
    ///
    /// # Errors
    /// I/O; a damaged file here is never rewritten.
    pub fn carry_wallet_keys(&self, old_dir: &Path) -> Result<(), StorageError> {
        merge_wallet_keys(old_dir, &self.dir, &self.key, &self.id)
    }

    /// The acknowledged loss (wallet design W5): a damaged keys file moves
    /// aside as `.wallet_keys.state.lost<n>`, which nothing exports or
    /// reads. `false` when there is no file.
    ///
    /// # Errors
    /// An intact file is never set aside; I/O.
    pub fn set_aside_wallet_keys(&self) -> Result<bool, StorageError> {
        let path = self.dir.join(WALLET_KEYS_FILE);
        match self.read_wallet_keys() {
            Err(StorageError::WalletKeysDamaged) => {}
            Ok(_) if !path.exists() => return Ok(false),
            Ok(_) => return Err(StorageError::WalletKeysIntact),
            Err(e) => return Err(e),
        }
        let aside = (0u32..)
            .map(|n| self.dir.join(format!(".{WALLET_KEYS_FILE}.lost{n}")))
            .find(|p| !p.exists())
            .ok_or_else(|| StorageError::BadFile("no name to set wallet_keys.state aside".to_string()))?;
        fs::rename(&path, &aside)?;
        // its time pins the older backups that may still carry the share
        OpenOptions::new().write(true).open(&aside)?.set_modified(std::time::SystemTime::now())?;
        File::open(&self.dir)?.sync_all()?;
        Ok(true)
    }

    /// The scanner's progress bytes; absent = `None`.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate:
    /// the caller rescans from the birthday.
    pub fn read_wallet_scan(&self) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        let data = match read_capped(&self.dir.join(WALLET_SCAN_FILE), READ_CAP_STATE, WALLET_SCAN_FILE) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        decode_wallet_scan_file(&self.key, &self.id, &data).map(Some)
    }

    /// Rewrite `wallet_scan.state` (atomic, sealed).
    pub fn write_wallet_scan(&self, bytes: &[u8]) -> Result<(), StorageError> {
        let frame = encode_frame(&wallet_scan_key(&self.key, &self.id), &self.id, WALLET_SCAN_SEGMENT, 0, bytes)?;
        write_atomic(&self.dir, WALLET_SCAN_FILE, &frame, true)
    }

    /// **K6: the folded wiki base**, sealed at rest like every other state
    /// file. The bytes are [`molt_core::wiki_fold::wiki_base_canonical_bytes`]
    /// — the exact preimage of the commitment the chain carries, so a
    /// reader can check what it loaded against the chain and delete it if
    /// it does not match. Written as consecutive frames because a knowledge
    /// base outgrows the single-frame ceiling every other state file
    /// respects. Part of every export: after a cut the folded history is
    /// gone and the chain keeps only the hash, so this file is the one local
    /// copy of the shared memory - re-fetchable only while some holder
    /// still has it.
    pub fn write_wiki_base(&self, bytes: &[u8]) -> Result<(), StorageError> {
        let key = wiki_base_key(&self.key, &self.id);
        let out = encode_stride_frames(&key, &self.id, WIKI_BASE_SEGMENT, bytes)?;
        write_atomic(&self.dir, "wiki_base.bin", &out, true)
    }

    /// The stored wiki base, or `None` when this holder keeps none.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_wiki_base(&self) -> Result<Option<Vec<u8>>, StorageError> {
        let path = self.dir.join("wiki_base.bin");
        let data = match read_capped(&path, READ_CAP_WIKI_BASE, "wiki_base.bin") {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StorageError::Corrupt(format!("reading wiki_base.bin: {e}"))),
        };
        decode_wiki_base(&self.key, &self.id, &data).map(Some)
    }

    /// One piece of the stored wiki base, decrypted: what a holder
    /// publishes when a peer asks for piece `index` (K6). Frames are
    /// fixed-stride, so this is a seek and a single frame decrypt - no
    /// scan, and never the whole base in memory.
    ///
    /// # Errors
    /// Unreadable, or a frame that does not authenticate.
    pub fn read_wiki_base_piece(&self, index: u32) -> Result<Option<Vec<u8>>, StorageError> {
        read_stride_piece(
            &self.dir.join("wiki_base.bin"),
            &wiki_base_key(&self.key, &self.id),
            &self.id,
            WIKI_BASE_SEGMENT,
            index,
            "wiki_base.bin",
        )
    }

    /// Drop the stored wiki base — the answer to bytes that fail their
    /// commitment (§4.9.9): the tree is a cache of threshold-signed
    /// content, so a damaged one is re-fetched, never a refused workspace.
    ///
    /// # Errors
    /// The file exists but cannot be removed.
    pub fn remove_wiki_base(&self) -> Result<(), StorageError> {
        remove_state_file(&self.dir.join("wiki_base.bin"), "wiki_base.bin")
    }

    /// **The folded vault base** (vault plan S5, spec §9.3): the canonical
    /// `molt-vault-base-v1` bytes a vault cut commits to, sealed at rest in
    /// fixed-stride frames like the wiki base.
    ///
    /// # Errors
    /// The write fails.
    pub fn write_vault_base(&self, bytes: &[u8]) -> Result<(), StorageError> {
        let key = vault_base_key(&self.key, &self.id);
        let out = encode_stride_frames(&key, &self.id, VAULT_BASE_SEGMENT, bytes)?;
        write_atomic(&self.dir, "vault_base.bin", &out, true)
    }

    /// The stored vault base, or `None` when this holder keeps none.
    ///
    /// # Errors
    /// Unreadable, over the cap, or a frame that does not authenticate.
    pub fn read_vault_base(&self) -> Result<Option<Vec<u8>>, StorageError> {
        let data = match read_capped(&self.dir.join("vault_base.bin"), READ_CAP_VAULT_BASE, "vault_base.bin") {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StorageError::Corrupt(format!("reading vault_base.bin: {e}"))),
        };
        let mut out = Vec::with_capacity(data.len());
        let key = vault_base_key(&self.key, &self.id);
        for_each_frame(&key, &self.id, VAULT_BASE_SEGMENT, &data, "vault_base.bin", |p| out.extend_from_slice(&p))?;
        Ok(Some(out))
    }

    /// One decrypted piece of the stored vault base, for the trickle.
    ///
    /// # Errors
    /// Unreadable, or a frame that does not authenticate.
    pub fn read_vault_base_piece(&self, index: u32) -> Result<Option<Vec<u8>>, StorageError> {
        read_stride_piece(
            &self.dir.join("vault_base.bin"),
            &vault_base_key(&self.key, &self.id),
            &self.id,
            VAULT_BASE_SEGMENT,
            index,
            "vault_base.bin",
        )
    }

    /// Drop the stored vault base (absent is not an error).
    ///
    /// # Errors
    /// The file exists but cannot be removed.
    pub fn remove_vault_base(&self) -> Result<(), StorageError> {
        remove_state_file(&self.dir.join("vault_base.bin"), "vault_base.bin")
    }

    /// **A vault payload** (plan S3a, spec §9.2): the deposit's ciphertext,
    /// sealed at rest again under a key derived from `secret_id`, so a file
    /// renamed to another deposit's name does not open. Fixed-stride frames
    /// of one file-plane piece each, like the wiki base.
    ///
    /// # Errors
    /// `secret_id` is not 64 lowercase hex, or the write fails.
    pub fn write_vault_payload(&self, secret_id: &str, bytes: &[u8]) -> Result<(), StorageError> {
        let rel = vault_payload_rel(secret_id)?;
        let key = vault_payload_key(&self.key, secret_id);
        let out = encode_stride_frames(&key, &self.id, VAULT_PAYLOAD_SEGMENT, bytes)?;
        fs::create_dir_all(self.dir.join(VAULT_DIR))?;
        write_atomic(&self.dir, &rel, &out, true)
    }

    /// The stored payload of `secret_id`, or `None` when not held.
    ///
    /// # Errors
    /// Unreadable, or a frame that does not authenticate.
    pub fn read_vault_payload(&self, secret_id: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let rel = vault_payload_rel(secret_id)?;
        let data = match read_capped(&self.dir.join(&rel), READ_CAP_VAULT_PAYLOAD, "vault payload") {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StorageError::Corrupt(format!("reading {rel}: {e}"))),
        };
        let key = vault_payload_key(&self.key, secret_id);
        let mut out = Vec::with_capacity(data.len());
        for_each_frame(&key, &self.id, VAULT_PAYLOAD_SEGMENT, &data, &rel, |p| out.extend_from_slice(&p))?;
        Ok(Some(out))
    }

    /// One decrypted piece of the stored payload of `secret_id`: a seek and
    /// one frame decrypt.
    ///
    /// # Errors
    /// Unreadable, or a frame that does not authenticate.
    pub fn read_vault_payload_piece(
        &self,
        secret_id: &str,
        index: u32,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let rel = vault_payload_rel(secret_id)?;
        let key = vault_payload_key(&self.key, secret_id);
        read_stride_piece(&self.dir.join(&rel), &key, &self.id, VAULT_PAYLOAD_SEGMENT, index, &rel)
    }

    /// Drop the stored payload of `secret_id` (absent is not an error).
    ///
    /// # Errors
    /// The file exists but cannot be removed.
    pub fn remove_vault_payload(&self, secret_id: &str) -> Result<(), StorageError> {
        let rel = vault_payload_rel(secret_id)?;
        remove_state_file(&self.dir.join(&rel), &rel)
    }

    /// The `secret_id`s whose payload this holder keeps, sorted.
    #[must_use]
    pub fn list_vault_payloads(&self) -> Vec<String> {
        list_vault_payloads(&self.dir)
    }

    /// Read every envelope with `seq >= from_seq` from the log — the
    /// log-backed outbox source (transport concept §2). Seq is positional
    /// (frame k of the whole log is seq k), so frames before `from_seq`
    /// are counted but not decrypted. Reads on the writer thread are
    /// consistently ordered with its own appends (same handle, page cache
    /// — no fsync needed to see them).
    pub fn read_log_from(&self, from_seq: u64) -> Result<Vec<EventEnvelope>, StorageError> {
        self.read_log_range(from_seq, u64::MAX)
    }

    /// [`Self::read_log_from`] up to `to_seq` inclusive: frames past it are
    /// neither decrypted nor read.
    pub fn read_log_range(&self, from_seq: u64, to_seq: u64) -> Result<Vec<EventEnvelope>, StorageError> {
        // the common wakeup finds the cursor at the tip — answer without
        // touching a single segment (the full scan below is O(log bytes);
        // a per-segment seq index for long logs is T3 work)
        if from_seq >= self.next_seq || from_seq > to_seq {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        // seq of the previous frame; current = seq + 1. On a compacted log the
        // first surviving segment starts above 1 and says so.
        let mut seq: u64 = self.compaction_floor();
        for (seg_no, path) in list_sorted(&self.dir.join("log"), ".mlog") {
            if let Some(table) = self.seg_keys.as_ref() {
                if table.dek(seg_no).is_none() {
                    continue; // dropped, awaiting the unlink sweep
                }
                if let Some(first) = table.first_seq(seg_no) {
                    seq = first.saturating_sub(1);
                }
            }
            let data = read_capped(&path, READ_CAP_SEGMENT, "log segment")?;
            let (frames, _torn) = split_frames(&data);
            for frame in frames {
                seq += 1;
                if seq < from_seq {
                    continue;
                }
                if seq > to_seq {
                    return Ok(out);
                }
                let plaintext =
                    self.decrypt_log_frame(seg_no, seq, frame.nonce, frame.ciphertext)?;
                match serde_json::from_slice::<EventEnvelope>(&plaintext) {
                    Ok(env) => out.push(env),
                    Err(_) => {
                        // an event from a newer node: it stays on disk and
                        // is not ours to fan out
                        tracing::warn!(seq, "skipping an unknown event in the outbox read");
                    }
                }
            }
        }
        Ok(out)
    }
}

/// The `chain.state` sub-key (its own HKDF tag, distinct from the
/// transport key).
fn chain_state_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-chain-state", id))
}

/// The `wiki_base.bin` sub-key (K6).
fn wiki_base_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-wiki-base", id))
}

/// The `board_wakes.json` sub-key.
fn board_wakes_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-board-wakes", id))
}

/// The `board_draft.json` sub-key.
fn board_draft_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-board-draft", id))
}

/// The `wiki_draft.json` sub-key.
fn wiki_draft_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-wiki-draft", id))
}

/// The [`CHAIN_LOCK_FILE`] sub-key.
fn chain_lock_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-chain-lock", id))
}

/// The `wallet_keys.state` sub-key.
fn wallet_keys_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-wallet-keys", id))
}

/// The `wallet_scan.state` sub-key.
fn wallet_scan_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-wallet-scan", id))
}

/// The keys records of `wallet_keys.state`, each an opaque
/// `molt_treasury::keys::KeysRecord` encoding.
pub type WalletRecords = Vec<Zeroizing<Vec<u8>>>;

/// `tag ‖ count ‖ record*`, each record length-prefixed.
fn encode_wallet_keys(records: &[Zeroizing<Vec<u8>>]) -> Zeroizing<Vec<u8>> {
    let len = records.iter().map(|r| 4 + r.len()).sum::<usize>();
    let mut out = Zeroizing::new(Vec::with_capacity(4 + WALLET_KEYS_TAG.len() + 4 + len));
    molt_core::put_bytes(&mut out, WALLET_KEYS_TAG);
    molt_core::put_count(&mut out, records.len());
    for r in records {
        molt_core::put_bytes(&mut out, r);
    }
    out
}

fn decode_wallet_keys(plain: &[u8]) -> Option<WalletRecords> {
    fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        if rest.len() < n {
            return None;
        }
        let (head, tail) = rest.split_at(n);
        *rest = tail;
        Some(head)
    }
    fn len(rest: &mut &[u8]) -> Option<usize> {
        usize::try_from(u32::from_le_bytes(take(rest, 4)?.try_into().ok()?)).ok()
    }
    let mut rest = plain;
    let tag_len = len(&mut rest)?;
    if take(&mut rest, tag_len)? != WALLET_KEYS_TAG {
        return None;
    }
    let count = len(&mut rest)?;
    let mut out = Vec::new();
    for _ in 0..count {
        let n = len(&mut rest)?;
        out.push(Zeroizing::new(take(&mut rest, n)?.to_vec()));
    }
    rest.is_empty().then_some(out)
}

/// The keys records of a `wallet_keys.state` image; any damage is
/// [`StorageError::WalletKeysDamaged`].
pub(crate) fn decode_wallet_keys_file(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
) -> Result<WalletRecords, StorageError> {
    let plain = Zeroizing::new(
        decrypt_state_file(&wallet_keys_key(ws_key, id), id, WALLET_KEYS_SEGMENT, data)
            .map_err(|_| StorageError::WalletKeysDamaged)?,
    );
    decode_wallet_keys(&plain).ok_or(StorageError::WalletKeysDamaged)
}

/// Write `wallet_keys.state` into `dir` (atomic, sealed).
/// `old_dir`'s keys records join `dir`'s (design I12). A damaged file
/// the target cannot replace is carried as is, so the loss stays loud.
pub(crate) fn merge_wallet_keys(
    old_dir: &Path,
    dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<(), StorageError> {
    let old = old_dir.join(WALLET_KEYS_FILE);
    let target = dir.join(WALLET_KEYS_FILE);
    let old_records = match read_capped(&old, READ_CAP_STATE, WALLET_KEYS_FILE) {
        Ok(data) => decode_wallet_keys_file(ws_key, id, &data).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => None,
        Err(e) => return Err(e.into()),
    };
    let Some(old_records) = old_records else {
        if !target.exists() {
            fs::copy(&old, &target)?;
            File::open(&target)?.sync_all()?;
        }
        return Ok(());
    };
    let mut records = if target.exists() {
        let data = read_capped(&target, READ_CAP_STATE, WALLET_KEYS_FILE)?;
        decode_wallet_keys_file(ws_key, id, &data)?
    } else {
        Vec::new()
    };
    let held = records.len();
    for r in old_records {
        if !records.contains(&r) {
            records.push(r);
        }
    }
    if records.len() == held {
        return Ok(());
    }
    write_wallet_keys_at(dir, ws_key, id, &records)
}

pub(crate) fn write_wallet_keys_at(
    dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
    records: &[Zeroizing<Vec<u8>>],
) -> Result<(), StorageError> {
    let frame = encode_frame(&wallet_keys_key(ws_key, id), id, WALLET_KEYS_SEGMENT, 0, &encode_wallet_keys(records))?;
    write_atomic(dir, WALLET_KEYS_FILE, &frame, true)
}

/// The scan bytes of a `wallet_scan.state` image.
pub(crate) fn decode_wallet_scan_file(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    decrypt_state_file(&wallet_scan_key(ws_key, id), id, WALLET_SCAN_SEGMENT, data).map(Zeroizing::new)
}

/// The `vault_base.bin` sub-key (vault S5).
fn vault_base_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-vault-base", id))
}

/// Check every frame of a `vault_base.bin` image under this workspace's
/// key (the commitment is the open's check).
pub(crate) fn verify_vault_base(ws_key: &[u8; 32], id: &[u8; 32], data: &[u8]) -> Result<(), StorageError> {
    for_each_frame(&vault_base_key(ws_key, id), id, VAULT_BASE_SEGMENT, data, "vault_base.bin", drop)
}

/// Check every frame of a `vault/<stem>.bin` image under the key its stem
/// derives: a payload filed under another deposit's name does not open.
pub(crate) fn verify_vault_payload(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    secret_id: &str,
    data: &[u8],
) -> Result<(), StorageError> {
    let rel = vault_payload_rel(secret_id)?;
    for_each_frame(&vault_payload_key(ws_key, secret_id), id, VAULT_PAYLOAD_SEGMENT, data, &rel, drop)
}

/// The `secret_id` of a `vault/<stem>.bin` path, when it is one.
pub(crate) fn vault_payload_stem(rel: &str) -> Option<&str> {
    let stem = rel.strip_prefix("vault/")?.strip_suffix(".bin")?;
    is_secret_id(stem).then_some(stem)
}

/// The `secret_id`s with a payload file under `ws_dir/vault/`, sorted;
/// anything else there is ignored.
#[must_use]
pub fn list_vault_payloads(ws_dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(ws_dir.join(VAULT_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".bin").map(str::to_string))
        .filter(|stem| is_secret_id(stem))
        .collect();
    out.sort();
    out
}

/// The vault payloads' folder inside a workspace.
const VAULT_DIR: &str = "vault";

/// A payload's file is named by its `secret_id`: 64 lowercase hex, no
/// other path part.
fn is_secret_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn vault_payload_rel(secret_id: &str) -> Result<String, StorageError> {
    if !is_secret_id(secret_id) {
        return Err(StorageError::Corrupt("a vault payload name is not a secret id".to_string()));
    }
    Ok(format!("{VAULT_DIR}/{secret_id}.bin"))
}

/// The sub-key of one payload file: bound to its `secret_id`, which
/// already commits to the payload hash.
fn vault_payload_key(ws_key: &[u8; 32], secret_id: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-vault-payload", secret_id.as_bytes()))
}

/// Decrypt every frame of a multi-frame state file under one key and
/// segment marker; a torn tail is an error.
fn for_each_frame(
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    data: &[u8],
    what: &str,
    mut sink: impl FnMut(Vec<u8>),
) -> Result<(), StorageError> {
    let (frames, torn) = split_frames(data);
    if torn.is_some() {
        return Err(StorageError::Corrupt(format!("{what} is torn")));
    }
    for (i, frame) in frames.iter().enumerate() {
        let seq = u64::try_from(i).unwrap_or(u64::MAX);
        sink(decrypt_frame(key, id, segment, seq, frame.nonce, frame.ciphertext)?);
    }
    Ok(())
}

/// Frame `index` of a fixed-stride multi-frame file, decrypted: one seek,
/// one frame. `None` when the file or the frame is absent.
fn read_stride_piece(
    path: &Path,
    key: &[u8; 32],
    id: &[u8; 32],
    segment: u64,
    index: u32,
    what: &str,
) -> Result<Option<Vec<u8>>, StorageError> {
    use std::io::{Read as _, Seek as _};
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StorageError::Corrupt(format!("reading {what}: {e}"))),
    };
    let Some(at) = usize::try_from(index)
        .ok()
        .and_then(|i| i.checked_mul(WIKI_BASE_STRIDE))
        .and_then(|o| u64::try_from(o).ok())
    else {
        return Ok(None);
    };
    if file.seek(std::io::SeekFrom::Start(at)).is_err() {
        return Ok(None);
    }
    let mut buf = vec![0u8; WIKI_BASE_STRIDE];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) => return Err(StorageError::Corrupt(format!("reading {what}: {e}"))),
        }
    }
    let (frames, _) = split_frames(&buf[..filled]);
    let Some(frame) = frames.first() else {
        return Ok(None);
    };
    decrypt_frame(key, id, segment, u64::from(index), frame.nonce, frame.ciphertext).map(Some)
}

/// The `transport.state` sub-key.
fn transport_state_key(ws_key: &[u8; 32], id: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-transport-state", id))
}

/// Why a `chain.state` image did not yield a chain. The three policies map
/// it themselves: the open (typed errors, [`read_chain_at`]), the unseal's
/// version floor (every fault is the conservative PRUNED answer) and the
/// import (hard errors in the blob's wording).
pub(crate) enum ChainStateFault {
    /// Not exactly one well-formed frame.
    Framing,
    /// The frame does not authenticate under the chain sub-key.
    Auth(StorageError),
    /// The plaintext is no chain-state layout this build knows.
    Decode(serde_json::Error),
}

/// Decrypt one `wiki_base.bin` image (`data` = the file's bytes, or a blob
/// entry's) into the canonical tree bytes — the ONE decoder of its framing.
pub(crate) fn decode_wiki_base(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::with_capacity(data.len());
    for_each_wiki_base_frame(ws_key, id, data, |plain| out.extend_from_slice(&plain))?;
    Ok(out)
}

/// Check that every frame of a `wiki_base.bin` image authenticates under
/// this workspace's key, without holding the decrypted tree. It does NOT
/// check the chain commitment (a base cut short at a frame boundary still
/// passes); the open does that, as for any held base.
pub(crate) fn verify_wiki_base(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
) -> Result<(), StorageError> {
    for_each_wiki_base_frame(ws_key, id, data, drop)
}

fn for_each_wiki_base_frame(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
    sink: impl FnMut(Vec<u8>),
) -> Result<(), StorageError> {
    let key = wiki_base_key(ws_key, id);
    for_each_frame(&key, id, WIKI_BASE_SEGMENT, data, "wiki_base.bin", sink)
}

/// Decrypt + parse one `chain.state` image (`data` = the file's bytes, or
/// a blob entry's) into `(checkpoint, blocks)` — the ONE decoder of the
/// [`ChainStateFile`] layout.
pub(crate) fn decode_chain_state(
    ws_key: &[u8; 32],
    id: &[u8; 32],
    data: &[u8],
) -> Result<(Option<molt_core::CheckpointState>, Vec<molt_core::ChainBlock>), ChainStateFault> {
    let frame = single_frame_max(data, SNAPSHOT_FRAME_MAX_LEN).ok_or(ChainStateFault::Framing)?;
    let plaintext = decrypt_frame(
        &chain_state_key(ws_key, id),
        id,
        CHAIN_SEGMENT,
        0,
        frame.nonce,
        frame.ciphertext,
    )
    .map(Zeroizing::new)
    .map_err(ChainStateFault::Auth)?;
    match serde_json::from_slice::<ChainStateFile>(&plaintext) {
        Ok(ChainStateFile::Full(chain)) => Ok((None, chain)),
        Ok(ChainStateFile::Pruned {
            checkpoint_blob,
            blocks,
        }) => Ok((Some(checkpoint_blob), blocks)),
        Err(e) => Err(ChainStateFault::Decode(e)),
    }
}

/// Read the `chain.state` of a workspace directory: absent → `Ok((None,
/// []))`; present but unreadable → a typed error (the L7 policy, see
/// [`OpenedWorkspace::read_chain`]).
/// The chain enables [`molt_core::chain::BLOCK_V2_FEATURE`]: in the
/// genesis, a checkpoint's state or a `set_features` block.
pub(crate) fn chain_runs_block_v2(checkpoint: Option<&molt_core::CheckpointState>, blocks: &[molt_core::ChainBlock]) -> bool {
    chain_enables(checkpoint, blocks, molt_core::chain::BLOCK_V2_FEATURE)
}

/// The chain enables [`molt_core::chain::RANK_FEATURE`], found like
/// [`chain_runs_block_v2`].
pub(crate) fn chain_runs_rank(checkpoint: Option<&molt_core::CheckpointState>, blocks: &[molt_core::ChainBlock]) -> bool {
    chain_enables(checkpoint, blocks, molt_core::chain::RANK_FEATURE)
}

/// The manifest version `chain` on disk needs, at least.
pub(crate) fn chain_wall(checkpoint: Option<&molt_core::CheckpointState>, blocks: &[molt_core::ChainBlock]) -> Option<u32> {
    if chain_enables(checkpoint, blocks, molt_core::chain::CONSULATE_BOTS_FEATURE) {
        Some(molt_core::STORAGE_VERSION_CONSULATE_BOTS)
    } else if chain_enables(checkpoint, blocks, molt_core::diplomacy::DIPLOMACY_FEATURE) {
        Some(molt_core::STORAGE_VERSION_DIPLOMACY)
    } else if chain_enables(checkpoint, blocks, molt_core::chain::CONSULATE_FEATURE) {
        Some(molt_core::STORAGE_VERSION_CONSULATE)
    } else if chain_enables(checkpoint, blocks, molt_core::chain::FINAL_HOLD_FEATURE) {
        Some(molt_core::STORAGE_VERSION_FINAL_HOLD)
    } else if chain_enables(checkpoint, blocks, molt_core::chain::VAULT_ROTATION_FEATURE) {
        Some(molt_core::STORAGE_VERSION_VAULT_ROTATION)
    } else if chain_runs_rank(checkpoint, blocks) {
        Some(molt_core::STORAGE_VERSION_RANK)
    } else if chain_runs_block_v2(checkpoint, blocks) {
        Some(molt_core::STORAGE_VERSION_BLOCK_V2)
    } else {
        None
    }
}

fn chain_enables(checkpoint: Option<&molt_core::CheckpointState>, blocks: &[molt_core::ChainBlock], key: &str) -> bool {
    let sets = |payload: &serde_json::Value| {
        payload.get("op").and_then(serde_json::Value::as_str) == Some("set_features")
            && payload
                .get("value")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|v| v.split_whitespace().any(|k| k == key))
    };
    if let Some(c) = checkpoint {
        if c.founding_features.as_ref().is_some_and(|f| f.iter().any(|k| k == key))
            || c.applied.iter().any(|(s, l)| *s == molt_core::Surface::Organization && l.iter().any(|(_, p)| sets(p)))
        {
            return true;
        }
    }
    blocks.iter().any(|b| match &b.change {
        molt_core::ChainChange::Genesis { features: Some(f), .. } => f.iter().any(|k| k == key),
        molt_core::ChainChange::Applied { surface: molt_core::Surface::Organization, payload, .. } => sets(payload),
        _ => false,
    })
}

/// The chain carries Strict Order Mode's key ([`molt_core::chain::CHAIN_LOCK_FEATURE`]):
/// in the genesis, a checkpoint's state or a `set_features` block.
/// Conservative (a cut's state is searched whole); a false yes only sets a
/// marker the first open clears.
pub(crate) fn chain_runs_lock(checkpoint: Option<&molt_core::CheckpointState>, blocks: &[molt_core::ChainBlock]) -> bool {
    let key = molt_core::chain::CHAIN_LOCK_FEATURE;
    if checkpoint.is_some_and(|c| serde_json::to_string(c).is_ok_and(|s| s.contains(key))) {
        return true;
    }
    blocks.iter().any(|b| match &b.change {
        molt_core::ChainChange::Genesis { features: Some(f), .. } => f.iter().any(|k| k == key),
        molt_core::ChainChange::Applied { surface: molt_core::Surface::Organization, payload, .. } => {
            payload.get("op").and_then(serde_json::Value::as_str) == Some("set_features")
                && payload
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|v| v.split_whitespace().any(|k| k == key))
        }
        _ => false,
    })
}

pub(crate) fn read_chain_at(
    dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<(Option<molt_core::CheckpointState>, Vec<molt_core::ChainBlock>), StorageError> {
    let data = match read_state_file(&dir.join("chain.state"), "chain.state", READ_CAP_SNAPSHOT) {
        Ok(d) => d,
        Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, Vec::new())),
        Err(e @ StorageError::TooLarge { .. }) => return Err(e),
        Err(e) => return Err(StorageError::Corrupt(format!("reading chain.state: {e}"))),
    };
    decode_chain_state(ws_key, id, &data).map_err(|f| match f {
        ChainStateFault::Framing => {
            StorageError::Corrupt("chain.state framing is damaged".to_string())
        }
        ChainStateFault::Auth(e) => {
            StorageError::Crypto(format!("chain.state does not authenticate: {e}"))
        }
        ChainStateFault::Decode(e) => StorageError::Corrupt(format!("chain.state decode: {e}")),
    })
}

/// Why a `transport.state` did not yield a state. Two policies read it:
/// the open refuses `Newer` ([`open_transport_state`]); both refuse `Read`
/// and start fresh on the rest, loudly on everything but `Absent`
/// ([`transport_state_or_fresh`]).
enum TransportStateFault {
    /// No file — a fresh workspace.
    Absent,
    Read(std::io::Error),
    /// Not exactly one well-formed frame.
    Framing,
    Auth(StorageError),
    /// Written by a newer build than this one.
    Newer(u32),
    Decode(serde_json::Error),
}

/// Decode a workspace directory's `transport.state`, every fault typed —
/// the ONE reader behind both policies.
fn read_transport_state_raw(
    dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
) -> Result<TransportState, TransportStateFault> {
    let data = match read_capped(&dir.join("transport.state"), READ_CAP_SNAPSHOT, "transport.state") {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(TransportStateFault::Absent),
        Err(e) => return Err(TransportStateFault::Read(e)),
    };
    let frame = single_frame_max(&data, SNAPSHOT_FRAME_MAX_LEN).ok_or(TransportStateFault::Framing)?;
    let plaintext = decrypt_frame(
        &transport_state_key(ws_key, id),
        id,
        TRANSPORT_SEGMENT,
        0,
        frame.nonce,
        frame.ciphertext,
    )
    .map_err(TransportStateFault::Auth)?;
    match serde_json::from_slice::<TransportState>(&plaintext) {
        Ok(st) if st.version <= TRANSPORT_STATE_VERSION => Ok(st),
        Ok(st) => Err(TransportStateFault::Newer(st.version)),
        Err(e) => Err(TransportStateFault::Decode(e)),
    }
}

/// Read a `transport.state` for a workspace directory — shared by
/// the open and the import commit (which carries
/// the replaced dir's non-re-derivable `nostr_sk` over). An ABSENT file is
/// silently the default (a fresh workspace has none). A DAMAGED one
/// (framing, failed authentication, decode error, newer version) also falls
/// back to the default — but LOUDLY, at
/// error level, naming what may be lost: since v3 the file can hold the
/// seat's nostr transport secret, which no phrase or seed re-derives (the
/// salting ticket died with the founding ritual), so "starting fresh" is
/// only harmless for the resendable state (cursors, ratchets, creds), not
/// for that identity. One the disk does not hand out is an error: it may be
/// whole, and a default written over it would replace it.
fn read_transport_state_at(dir: &Path, ws_key: &[u8; 32], id: &[u8; 32]) -> Result<TransportState, StorageError> {
    transport_state_or_fresh(read_transport_state_raw(dir, ws_key, id))
}

/// The policy of [`read_transport_state_at`].
fn transport_state_or_fresh(read: Result<TransportState, TransportStateFault>) -> Result<TransportState, StorageError> {
    // starting fresh loses the non-re-derivable nostr_sk until a recovery
    // ritual re-anchors the seat; the fields keep the log line greppable
    const LOST: &str = "transport.state unreadable, starting fresh";
    match read {
        Ok(st) => return Ok(st),
        Err(TransportStateFault::Absent) => {}
        Err(TransportStateFault::Read(e)) => return Err(e.into()),
        Err(TransportStateFault::Framing) => {
            tracing::error!(cause = "framing", loses = "nostr_sk", "{LOST}");
        }
        Err(TransportStateFault::Auth(e)) => {
            tracing::error!(error = %e, cause = "auth", loses = "nostr_sk", "{LOST}");
        }
        Err(TransportStateFault::Newer(version)) => {
            tracing::error!(version, cause = "newer", loses = "nostr_sk", "{LOST}");
        }
        Err(TransportStateFault::Decode(e)) => {
            tracing::error!(error = %e, cause = "decode", loses = "nostr_sk", "{LOST}");
        }
    }
    Ok(TransportState::default())
}

/// Write a `transport.state` for a workspace directory that is not (yet)
/// open — shared by [`OpenedWorkspace::write_transport_state`] and the
/// import commit (which writes the fresh minimal identity-only state into
/// its staging dir before the rename). Same framing, same sub-key
/// derivation, atomic via `tmp/`, mode 0600, stamped with this build's
/// version.
fn write_transport_state_at(
    dir: &Path,
    ws_key: &[u8; 32],
    id: &[u8; 32],
    state: &TransportState,
) -> Result<(), StorageError> {
    let mut state = state.clone();
    state.version = TRANSPORT_STATE_VERSION;
    let plaintext = serde_json::to_vec(&state)
        .map_err(|e| StorageError::Corrupt(format!("encoding transport.state: {e}")))?;
    let frame = encode_frame(
        &transport_state_key(ws_key, id),
        id,
        TRANSPORT_SEGMENT,
        0,
        &plaintext,
    )?;
    writable_state_frame("transport.state", &frame, READ_CAP_SNAPSHOT)?;
    write_atomic(dir, "transport.state", &frame, true)
}

/// `000042.mlog`-style segment file name.
fn segment_name(no: u64) -> String {
    format!("{no:06}.mlog")
}

/// Numeric-sorted `(number, path)` list of files with `ext` in `dir`.
fn list_sorted(dir: &Path, ext: &str) -> Vec<(u64, PathBuf)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(ext) {
            if let Ok(no) = stem.parse::<u64>() {
                // the top numbers are the reserved AAD markers (snapshot,
                // transport, chain, keys): a planted file up there would
                // become the active segment under a marker's domain, and
                // its successor number overflows — ignore it (review S5)
                if no >= RESERVED_SEGMENT_FLOOR {
                    tracing::warn!(path = %path.display(), "ignoring a file with a reserved number");
                    continue;
                }
                out.push((no, path));
            }
        }
    }
    out.sort_by_key(|(no, _)| *no);
    out
}

// ---------------------------------------------------------------------------
// Create & open
// ---------------------------------------------------------------------------

/// Materialize a new workspace directory under `root` from its genesis
/// event: manifest, prefs, sealed key, and a log whose frame 1 is the
/// `Founded` genesis — the log is never empty. The directory is built in a
/// same-fs staging dir and atomically renamed into place. Returns the
/// workspace opened (locked, ready to append seq 2).
pub fn create_workspace(
    root: &Path,
    seed: &[u8],
    genesis: &EventEnvelope,
) -> Result<OpenedWorkspace, StorageError> {
    let WorkspaceEvent::Founded {
        name,
        rule_m,
        rule_n,
        member,
        ..
    } = &genesis.body
    else {
        return Err(StorageError::Corrupt(
            "the genesis event must be Founded".to_string(),
        ));
    };
    if genesis.seq != 1 {
        return Err(StorageError::Corrupt("genesis must be seq 1".to_string()));
    }

    let id_hex = derive_workspace_id(seed, member);
    let key = derive_workspace_key(seed, &id_hex);
    let id = id_bytes(&id_hex)?;

    fs::create_dir_all(root)?;
    let dirname = workspace_dirname(name, &id_hex);
    let final_dir = root.join(&dirname);
    if final_dir.exists() {
        return Err(StorageError::Exists(final_dir));
    }

    // stage under a dot-name (the Open scan skips dot-entries), same fs
    let staging = root.join(format!(".create-{dirname}"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    create_private_dir(&staging)?;
    for sub in ["keys", "log", "snapshots", "tmp"] {
        fs::create_dir_all(staging.join(sub))?;
    }

    let manifest = WorkspaceManifest {
        format: MANIFEST_FORMAT.to_string(),
        version: STORAGE_VERSION,
        workspace: ManifestWorkspace {
            id: id_hex.clone(),
            name: name.clone(),
            created: genesis.ts,
            rule_m: *rule_m,
            rule_n: *rule_n,
        },
        crypto: molt_core::CryptoParams::default(),
    };
    write_manifest(&staging, &manifest)?;
    let prefs = WorkspacePrefs::default();
    write_prefs(&staging, &prefs)?;

    let device_key = load_or_create_device_key(&device_key_path(root))?;
    let sealed = seal_workspace_key(&device_key, &id, &key)?;
    write_atomic(&staging, "keys/workspace.key", &sealed, true)?;
    // the recovery phrase, device-sealed (own AAD domain): the Open screen's
    // details panel shows it while the workspace is at-rest-unencrypted
    let sealed_seed = seal_seed_entropy(&device_key, &id, seed)?;
    write_atomic(&staging, "keys/seed.sealed", &sealed_seed, true)?;

    // frame 1: the genesis
    let plaintext = serde_json::to_vec(genesis)
        .map_err(|e| StorageError::Corrupt(format!("encoding genesis: {e}")))?;
    let frame = encode_frame(&key, &id, 1, genesis.seq, &plaintext)?;
    let seg_path = staging.join("log").join(segment_name(1));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&seg_path)?;
        f.write_all(&frame)?;
        f.sync_all()?;
    }

    fs::rename(&staging, &final_dir)?;
    // best-effort: make the rename itself durable
    if let Ok(d) = File::open(root) {
        let _ = d.sync_all();
    }

    let lock = acquire_lock(&final_dir)?;
    let seg = OpenOptions::new()
        .append(true)
        .open(final_dir.join("log").join(segment_name(1)))?;
    let seg_len = u64::try_from(frame.len()).unwrap_or(0);
    Ok(OpenedWorkspace {
        dir: final_dir,
        manifest,
        prefs,
        key: Zeroizing::new(key),
        id,
        _lock: lock,
        // a fresh workspace has never been compacted: its segments live
        // under the workspace key until the first compaction migrates them
        seg_keys: None,
        seg_no: 1,
        seg,
        seg_len,
        next_seq: 2,
        dirty: false,
        torn: false,
        replaced: false,
        unsettled: None,
        synced_len: seg_len,
        synced_next: 2,
        seam: Arc::default(),
        // a fresh workspace has no transport.state yet
        transport: std::sync::Mutex::new(TransportState::default()),
    })
}

/// [`molt_core::STORAGE_VERSION_NEWEST`]; tests open every known version,
/// whatever is switched on.
const VERSION_NEWEST: u32 = if cfg!(any(test, feature = "test-forge")) {
    molt_core::STORAGE_VERSION_CONSULATE_BOTS
} else {
    molt_core::STORAGE_VERSION_NEWEST
};

/// The manifest-level preconditions of opening: version within this
/// build's ceiling, and not phrase-sealed (S6 — a sealed dir has NO key
/// material on disk; opening it is impossible by design, not an I/O
/// accident, and the typed [`StorageError::Sealed`] routes every frontend
/// to the decrypt flow).
fn openable_gate(manifest: &WorkspaceManifest) -> Result<(), StorageError> {
    if manifest.version > crate::VERSION_NEWEST {
        return Err(StorageError::NewerVersion(manifest.version));
    }
    // both sealed shapes route to the decrypt flow: S6 (unseal) and the S7
    // restored stub (whose "decrypt" is the verified restore pipeline)
    if sealing::is_sealed(manifest) || sealing::is_restored(manifest) {
        return Err(StorageError::Sealed(manifest.workspace.id.clone()));
    }
    Ok(())
}

/// Open an existing workspace directory: check the manifest version, take
/// the LOCK, unseal the key, load the newest valid snapshot, replay the log
/// tail (recovering a torn last segment), and position the writer.
pub fn open_workspace(ws_dir: &Path) -> Result<(OpenedWorkspace, LoadedState), StorageError> {
    // cheap pre-check on the un-locked manifest: never create a LOCK file
    // in a directory that is not an openable workspace
    openable_gate(&read_manifest(ws_dir)?)?;
    let lock = acquire_lock(ws_dir)?;
    if let Err(e) = restrict_dir(ws_dir) {
        tracing::warn!(dir = %ws_dir.display(), error = %e, "workspace dir not made owner-only");
    }
    // re-read under the flock: a seal_at_rest may have raced the pre-check
    // (its marker + key deletion land under the flock we now hold) — the
    // stale copy would misreport a healthy sealed dir as corruption
    let mut manifest = read_manifest(ws_dir)?;
    openable_gate(&manifest)?;
    // B-F3: a lock file whose version raise did not reach the disk is
    // healed here, before an older build could open the directory again
    if ws_dir.join(CHAIN_LOCK_FILE).exists() && manifest.version < molt_core::STORAGE_VERSION_LOCK {
        let mut raised = manifest.clone();
        raised.version = molt_core::STORAGE_VERSION_LOCK;
        match write_manifest(ws_dir, &raised) {
            Ok(()) => manifest = raised,
            Err(e) => tracing::warn!(error = %e, "lock version not raised"),
        }
    }

    let (key, id) = open_key_material(ws_dir, &manifest)?;
    let transport = open_transport_state(ws_dir, &key, &id)?;
    let prefs = load_prefs(ws_dir)?;

    // The per-segment key table (WP4a). Absent = never compacted: every
    // segment is under the workspace key and seq counts from 1, exactly as
    // before. Present = the log may start above 1 and each segment names both
    // its first seq and its own key.
    let seg_keys = segkeys::read_table(ws_dir, &key, &id)?;
    let compaction_floor = seg_keys.as_ref().map(|t| t.floor).unwrap_or(0);
    let mut failed_in = None;
    let (replay, seg_keys) = match replay_log(ws_dir, &key, &id, seg_keys.as_ref(), &mut failed_in) {
        Ok(r) => (r, seg_keys),
        Err(e) => {
            let (Some(no), Some(table)) = (failed_in, seg_keys.as_ref()) else { return Err(e) };
            let out = realign_shifted_log(ws_dir, &key, &id, table, no)?;
            if out.moved == 0 && out.unplaced == 0 && out.after == 0 {
                return Err(e);
            }
            let outcome = if out.done { "done" } else { "refused" };
            tracing::warn!(
                log_realign = outcome, segment = no, frames = out.frames,
                moved = out.moved, unplaced = out.unplaced, after = out.after, "log realign"
            );
            if !out.done {
                return Err(e);
            }
            let seg_keys = segkeys::read_table(ws_dir, &key, &id)?;
            (replay_log(ws_dir, &key, &id, seg_keys.as_ref(), &mut None)?, seg_keys)
        }
    };
    let snapshot = covering_snapshot(ws_dir, &key, &id, compaction_floor, &replay)?;
    let floor = snapshot.as_ref().map(|s| s.at_seq).unwrap_or(0);
    let tail: Vec<EventEnvelope> = replay.history.into_iter().filter(|e| e.seq > floor).collect();

    let (seg_no, seg_len) = replay.last_seg;
    let seg = OpenOptions::new()
        .append(true)
        .open(ws_dir.join("log").join(segment_name(seg_no)))?;
    let opened = OpenedWorkspace {
        dir: ws_dir.to_path_buf(),
        manifest,
        prefs,
        key: Zeroizing::new(key),
        id,
        _lock: lock,
        seg_keys,
        seg_no,
        seg,
        seg_len,
        next_seq: replay.last_seq + 1,
        dirty: false,
        torn: false,
        replaced: false,
        unsettled: None,
        synced_len: seg_len,
        synced_next: replay.last_seq + 1,
        seam: Arc::default(),
        transport: std::sync::Mutex::new(transport),
    };
    // §A.4 crash recovery: a segment whose key was erased but whose file
    // survived the crash is already unreadable — unlink it now (the replay
    // above skipped it, so this only reclaims the bytes)
    opened.sweep_keyless_segments();
    Ok((
        opened,
        LoadedState {
            snapshot,
            tail,
            local_votes: replay.local_votes.into_iter().filter(|(seq, _)| *seq > floor).collect(),
            unknown_events: replay.unknown_events,
            compaction_floor,
        },
    ))
}

/// Open step 1: the workspace key (unsealed with the device key) and the
/// binary workspace id.
fn open_key_material(
    ws_dir: &Path,
    manifest: &WorkspaceManifest,
) -> Result<([u8; 32], [u8; 32]), StorageError> {
    let root = ws_dir.parent().unwrap_or(ws_dir);
    let device_key = load_or_create_device_key(&device_key_path(root))?;
    let id = id_bytes(&manifest.workspace.id)?;
    let sealed = match read_capped(&ws_dir.join(&manifest.crypto.key_file), READ_CAP_KEY, "workspace key") {
        Ok(b) => b,
        // marker and key files disagree (crashed seal?): honest corruption,
        // never a guess — decrypting with the recovery phrase repairs it
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(StorageError::BadFile(format!(
                "{} says device-sealed but the key material is missing - \
                 decrypt with the recovery phrase to repair",
                ws_dir.display()
            )));
        }
        Err(e) => return Err(e.into()),
    };
    let key = unseal_workspace_key(&device_key, &id, &sealed)?;
    Ok((key, id))
}

/// Open step 2: the same refusal for `transport.state` that the manifest
/// gets (M5). The open falls back to a default on damage — right for
/// a ratchet, which re-establishes — but a file written by a NEWER node is
/// not damage: the first save would rewrite it under this build's version,
/// and with it go the MLS ratchet and the transport identity's
/// non-re-derivable secret. An older reader meeting something unknown
/// must not WRITE (the additive-only rule), so it does not open at all.
///
/// A damaged file is no refusal: that would make a recoverable workspace
/// unopenable. One the disk does not hand out is.
fn open_transport_state(
    ws_dir: &Path,
    key: &[u8; 32],
    id: &[u8; 32],
) -> Result<TransportState, StorageError> {
    match read_transport_state_raw(ws_dir, key, id) {
        Err(TransportStateFault::Newer(v)) => Err(StorageError::NewerVersion(v)),
        read => transport_state_or_fresh(read),
    }
}

/// Where a re-alignment keeps the damaged segment it replaced (§24).
const REALIGN_KEPT: &str = "realign.damaged";

/// The kept copy of segment `no`, under `log/`.
fn realign_kept_name(no: u64) -> String {
    format!("{REALIGN_KEPT}-{no:06}")
}

#[cfg(test)]
thread_local! {
    /// Test seam: stop a re-alignment after its key table, before the swap.
    static REALIGN_STOP_AFTER_TABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Test seam: trial decrypts a re-alignment ran.
    static REALIGN_TRIALS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// What [`realign_shifted_log`] found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct RealignOutcome {
    /// Frames in the damaged segment.
    frames: u64,
    /// Frames that authenticate only above their position.
    moved: u64,
    /// Frames that authenticate nowhere in reach.
    unplaced: u64,
    /// Segments behind the damaged one (then nothing is moved).
    after: usize,
    /// The re-aligned log was written.
    done: bool,
}

/// How far above its position a shifted frame is searched: more frames
/// than one segment can hold, so every dropped run is in reach.
// the smallest frame: header, nonce, tag
const REALIGN_REACH: u64 = SEGMENT_ROTATE_BYTES / (8 + 24 + 16) + 1;

/// The `seq` an envelope plaintext states, also for a newer node's event.
fn envelope_seq(plaintext: &[u8]) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Seq {
        seq: u64,
    }
    serde_json::from_slice::<Seq>(plaintext).ok().map(|s| s.seq)
}

/// Re-align the log the pre-fix migration shifted (§24): it dropped a run
/// of frames from segment `no`, so every frame appended after sits below
/// the seq its AAD binds. Each frame is placed where it AUTHENTICATES and
/// its envelope states that seq; the frames past a gap move to new
/// segments whose table entries state their first seq. Writes nothing
/// unless every frame is placed; the damaged segment is kept beside.
fn realign_shifted_log(
    ws_dir: &Path,
    key: &[u8; 32],
    id: &[u8; 32],
    table: &segkeys::SegmentKeyTable,
    no: u64,
) -> Result<RealignOutcome, StorageError> {
    let mut out = RealignOutcome::default();
    let (Some(first), Some(dek)) = (table.first_seq(no), table.dek(no)) else {
        return Ok(out);
    };
    let path = ws_dir.join("log").join(segment_name(no));
    let data = read_capped(&path, READ_CAP_SEGMENT, "log segment")?;
    let (frames, torn) = split_frames(&data);
    if torn.is_some() {
        return Ok(out);
    }
    let under = |k: &[u8; 32], seq: u64, f: &RawFrame<'_>| {
        #[cfg(test)]
        REALIGN_TRIALS.with(|t| t.set(t.get() + 1));
        decrypt_frame(k, id, no, seq, f.nonce, f.ciphertext).ok().filter(|p| envelope_seq(p) == Some(seq))
    };
    out.frames = u64::try_from(frames.len()).unwrap_or(u64::MAX);
    // the moved runs take the numbers above `no`: only free behind the
    // newest segment, or behind an earlier killed re-alignment's own
    out.after = list_sorted(&ws_dir.join("log"), ".mlog")
        .iter()
        .filter(|(n, _)| *n > no && table.dek(*n).is_some() && !table.realigned(*n))
        .count();
    if out.after > 0 {
        return Ok(out);
    }
    let (mut next, mut keep_end, mut shifted) = (first, 0usize, false);
    let mut placed: Vec<(u64, Zeroizing<Vec<u8>>)> = Vec::new();
    // bounds the open: past it, a frame that does not follow on is unplaced
    let mut budget = REALIGN_REACH.saturating_mul(4);
    for (i, frame) in frames.iter().enumerate() {
        if !shifted {
            if under(&dek, next, frame).or_else(|| under(key, next, frame)).is_some() {
                next += 1;
                keep_end = frame.end;
                continue;
            }
            // the next frame at its own seq: this one is damaged, not shifted
            if frames.get(i + 1).is_some_and(|f| under(&dek, next + 1, f).or_else(|| under(key, next + 1, f)).is_some()) {
                out.unplaced = 1;
                return Ok(out);
            }
            shifted = true;
        }
        // appended after the migration: under the segment's own key
        let reach = REALIGN_REACH.min(budget.max(1));
        let found = (next..next.saturating_add(reach)).find_map(|seq| under(&dek, seq, frame).map(|p| (seq, p)));
        budget = budget.saturating_sub(found.as_ref().map_or(reach, |(seq, _)| seq - next + 1));
        match found {
            Some((seq, plain)) => {
                out.moved += 1;
                placed.push((seq, Zeroizing::new(plain)));
                next = seq + 1;
            }
            None => out.unplaced += 1,
        }
    }
    if out.moved == 0 || out.unplaced > 0 {
        return Ok(out);
    }
    let kept = format!("log/{}", realign_kept_name(no));
    if !ws_dir.join(&kept).exists() {
        write_atomic(ws_dir, &kept, &data, false)?;
    }
    let mut table = table.clone();
    let mut target = no;
    let mut run: Vec<u8> = Vec::new();
    let mut run_dek = [0u8; 32];
    for (i, (seq, plain)) in placed.iter().enumerate() {
        if i == 0 || placed[i - 1].0 + 1 != *seq {
            if i > 0 {
                write_atomic(ws_dir, &format!("log/{}", segment_name(target)), &run, false)?;
            }
            target += 1;
            run.clear();
            run_dek = segkeys::SegmentKeyTable::fresh_dek()?;
            table.put(segkeys::SegmentKey { no: target, first_seq: *seq, dek: run_dek, realigned: true });
        }
        run.extend_from_slice(&encode_frame(&run_dek, id, target, *seq, plain)?);
    }
    run_dek.zeroize();
    write_atomic(ws_dir, &format!("log/{}", segment_name(target)), &run, false)?;
    segkeys::write_table(ws_dir, key, id, &table)?;
    #[cfg(test)]
    if REALIGN_STOP_AFTER_TABLE.with(std::cell::Cell::get) {
        return Err(StorageError::Corrupt("test stop".to_string()));
    }
    write_atomic(ws_dir, &format!("log/{}", segment_name(no)), &data[..keep_end], false)?;
    out.done = true;
    Ok(out)
}

/// What replaying the surviving log segments produced.
struct LogReplay {
    local_votes: BTreeMap<u64, LocalVote>,
    /// Every decodable envelope, in seq order.
    history: Vec<EventEnvelope>,
    /// Frames from a newer node: kept on disk, not applied.
    unknown_events: u64,
    /// The seq of the first surviving frame — what a usable snapshot must
    /// reach on a compacted log.
    log_starts_at: u64,
    /// The seq of the last frame.
    last_seq: u64,
    /// The active segment: (number, byte length after torn-tail recovery).
    last_seg: (u64, u64),
}

/// Open step 3: replay the segments. Seq is positional and strictly
/// monotonic — from 1 on a complete log, from the surviving segment's own
/// first seq after a compaction dropped the ones below it.
fn replay_log(
    ws_dir: &Path,
    key: &[u8; 32],
    id: &[u8; 32],
    seg_keys: Option<&segkeys::SegmentKeyTable>,
    failed_in: &mut Option<u64>,
) -> Result<LogReplay, StorageError> {
    let mut segments = list_sorted(&ws_dir.join("log"), ".mlog");
    if let Some(table) = seg_keys {
        // a segment whose key was erased is dropped-but-not-yet-unlinked (a
        // crash between §A.4's key-erase and unlink): its bytes are already
        // worthless, so it is not part of the log
        segments.retain(|(no, _)| table.dek(*no).is_some());
    }
    if segments.is_empty() {
        return Err(StorageError::Corrupt(
            "workspace has no log segments".to_string(),
        ));
    }
    let mut history = Vec::new();
    let mut local_votes = BTreeMap::new();
    let mut unknown_events: u64 = 0;
    let mut expected_seq: u64 = match (seg_keys, segments.first()) {
        (Some(table), Some((no, _))) => table.first_seq(*no).unwrap_or(1),
        _ => 1,
    };
    let log_starts_at = expected_seq;
    let last_idx = segments.len() - 1;
    let mut last_seg = (1u64, 0u64);
    for (idx, (seg_no, path)) in segments.iter().enumerate() {
        let data = read_capped(path, READ_CAP_SEGMENT, "log segment")?;
        let (frames, torn_at) = split_frames(&data);
        if let Some(pos) = torn_at {
            // A torn APPEND leaves a partial frame at the end of the file
            // and nothing behind it — the writer only ever appends, so
            // there is no later content to survive. A valid frame BEHIND
            // the damage therefore means the file was complete and
            // something corrupted it in place, and truncating there would
            // throw away history this node already acknowledged. That is
            // the same situation the middle segments refuse to guess about.
            if idx == last_idx && has_valid_frame_after(&data, pos) {
                return Err(StorageError::Corrupt(format!(
                    "segment {seg_no} is damaged at byte {pos} but valid frames \
                     follow it - refusing to truncate history away"
                )));
            }
            if idx == last_idx {
                tracing::warn!(
                    segment = seg_no,
                    at = pos,
                    "torn tail truncated to the last valid frame boundary"
                );
                let f = OpenOptions::new().write(true).open(path)?;
                f.set_len(u64::try_from(pos).unwrap_or(0))?;
                f.sync_all()?;
            } else {
                return Err(StorageError::Corrupt(format!(
                    "segment {} is damaged at byte {} but is not the last segment - \
                     refusing to guess",
                    path.display(),
                    pos
                )));
            }
        }
        // a compacted log states each segment's first seq; a disagreement with
        // the running count means the table and the files no longer describe
        // the same log — refuse rather than replay at a shifted seq (the AAD
        // would fail anyway, but the honest error names the cause)
        if let Some(stated) = seg_keys.and_then(|t| t.first_seq(*seg_no)) {
            // a re-aligned segment starts past the frames the migration lost
            let gap = stated > expected_seq && seg_keys.is_some_and(|t| t.realigned(*seg_no));
            if stated != expected_seq && !gap {
                return Err(StorageError::Corrupt(format!(
                    "log key table says segment {seg_no} starts at seq {stated}, \
                     the surviving log reaches it at {expected_seq}"
                )));
            }
            expected_seq = stated;
        }
        let seg_key = seg_keys.and_then(|t| t.dek(*seg_no)).unwrap_or(*key);
        let mut seg_len = 0u64;
        for frame in &frames {
            let plaintext = match decrypt_frame(
                &seg_key,
                id,
                *seg_no,
                expected_seq,
                frame.nonce,
                frame.ciphertext,
            ) {
                Ok(p) => p,
                // a half-finished F6 migration: this segment is still under
                // the workspace key (see `decrypt_log_frame`)
                Err(e) => {
                    let fallback = (seg_key != *key)
                        .then(|| decrypt_frame(key, id, *seg_no, expected_seq, frame.nonce, frame.ciphertext).ok())
                        .flatten();
                    match fallback {
                        Some(p) => p,
                        None => {
                            *failed_in = Some(*seg_no);
                            return Err(e);
                        }
                    }
                }
            };
            match serde_json::from_slice::<EventEnvelope>(&plaintext) {
                Ok(env) => {
                    if env.seq != expected_seq {
                        return Err(StorageError::Corrupt(format!(
                            "envelope seq {} at log position {}",
                            env.seq, expected_seq
                        )));
                    }
                    if matches!(env.body, WorkspaceEvent::Approved { .. } | WorkspaceEvent::Declined { .. }
                        | WorkspaceEvent::Proposed { surface: molt_core::Surface::Memory, .. })
                    {
                        #[derive(serde::Deserialize)]
                        struct Local {
                            #[serde(default)]
                            local_vote: Option<LocalVote>,
                        }
                        if let Ok(Local { local_vote: Some(vote) }) = serde_json::from_slice(&plaintext) {
                            local_votes.insert(env.seq, vote);
                        }
                    }
                    history.push(env);
                }
                Err(_) => {
                    // a frame from a newer node: keep it on disk, refuse to apply
                    let raw: Result<RawEnvelope, _> = serde_json::from_slice(&plaintext);
                    if raw.is_err() {
                        return Err(StorageError::Corrupt(format!(
                            "frame at seq {expected_seq} is not an event envelope"
                        )));
                    }
                    unknown_events += 1;
                }
            }
            expected_seq += 1;
            seg_len = u64::try_from(frame.end).unwrap_or(seg_len);
        }
        last_seg = (*seg_no, seg_len);
    }
    Ok(LogReplay {
        local_votes,
        history,
        unknown_events,
        log_starts_at,
        last_seq: expected_seq - 1,
        last_seg,
    })
}

/// Open step 4: the newest decodable snapshot the surviving log can
/// continue from. A snapshot ahead of the log (partial dir copy, torn
/// tail behind an old backup) would make the append position diverge
/// from the positional seq the AAD binds, bricking every later open; such
/// a snapshot is skipped and the state rebuilt from the log alone.
///
/// WP4a: on a COMPACTED log the surviving frames start above 1, so a
/// snapshot must reach at least to the seq before them or the replay would
/// have a hole where the dropped segments used to be. An older snapshot
/// (kept as the spare) is exactly such a hole — skip it, and if none
/// covers, that is a hard error rather than silently thinner state.
fn covering_snapshot(
    ws_dir: &Path,
    key: &[u8; 32],
    id: &[u8; 32],
    compaction_floor: u64,
    replay: &LogReplay,
) -> Result<Option<WorkspaceSnapshot>, StorageError> {
    let log_starts_at = replay.log_starts_at;
    let last_seq = replay.last_seq;
    let mut snapshot: Option<WorkspaceSnapshot> = None;
    let mut too_large: Option<StorageError> = None;
    let mut snaps = list_sorted(&ws_dir.join("snapshots"), ".msnap");
    snaps.reverse();
    for (at_seq, path) in snaps {
        if compaction_floor > 0 && at_seq.saturating_add(1) < log_starts_at {
            tracing::warn!(
                path = %path.display(),
                at_seq,
                log_starts_at,
                "snapshot predates the compacted log, skipping it"
            );
            continue;
        }
        if at_seq > last_seq {
            tracing::warn!(
                path = %path.display(),
                last_seq,
                "snapshot is ahead of the log, skipping it"
            );
            continue;
        }
        match read_snapshot(key, id, at_seq, &path) {
            Ok(s) => {
                snapshot = Some(s);
                break;
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "skipping snapshot");
                if matches!(e, StorageError::TooLarge { .. }) {
                    too_large.get_or_insert(e);
                }
            }
        }
    }
    if compaction_floor > 0 && snapshot.is_none() {
        if let Some(e) = too_large {
            return Err(e);
        }
        // the dropped history lived only in that snapshot; replaying the
        // surviving tail alone would present a partial state as complete
        return Err(StorageError::Corrupt(format!(
            "the log starts at seq {log_starts_at} (compacted) but no usable \
             snapshot covers what came before - refusing to open a partial state"
        )));
    }
    Ok(snapshot)
}

fn snapshot_rel(at_seq: u64) -> String {
    format!("snapshots/{at_seq:012}.msnap")
}

fn read_snapshot(
    key: &[u8; 32],
    id: &[u8; 32],
    at_seq: u64,
    path: &Path,
) -> Result<WorkspaceSnapshot, StorageError> {
    read_snapshot_capped(key, id, at_seq, path, READ_CAP_SNAPSHOT)
}

fn read_snapshot_capped(
    key: &[u8; 32],
    id: &[u8; 32],
    at_seq: u64,
    path: &Path,
    cap: u64,
) -> Result<WorkspaceSnapshot, StorageError> {
    let data = read_state_file(path, "snapshot", cap)?;
    decode_snapshot_capped(key, id, at_seq, &data, cap)
}

/// [`read_snapshot`] on bytes already in memory (the import reads them out
/// of a blob before anything is on disk).
pub(crate) fn decode_snapshot(
    key: &[u8; 32],
    id: &[u8; 32],
    at_seq: u64,
    data: &[u8],
) -> Result<WorkspaceSnapshot, StorageError> {
    decode_snapshot_capped(key, id, at_seq, data, READ_CAP_SNAPSHOT)
}

fn decode_snapshot_capped(
    key: &[u8; 32],
    id: &[u8; 32],
    at_seq: u64,
    data: &[u8],
    cap: u64,
) -> Result<WorkspaceSnapshot, StorageError> {
    within_state_cap("snapshot", u64::try_from(data.len()).unwrap_or(u64::MAX), cap)?;
    let frame = single_frame_max(data, frame_max_of(cap))
        .ok_or_else(|| StorageError::Corrupt("snapshot framing".to_string()))?;
    let plaintext =
        decrypt_frame(key, id, SNAPSHOT_SEGMENT, at_seq, frame.nonce, frame.ciphertext)?;
    let snap: WorkspaceSnapshot = serde_json::from_slice(&plaintext)
        .map_err(|e| StorageError::Corrupt(format!("snapshot decode: {e}")))?;
    if snap.at_seq != at_seq {
        return Err(StorageError::Corrupt(
            "snapshot at_seq does not match its file name".to_string(),
        ));
    }
    Ok(snap)
}

// ---------------------------------------------------------------------------
// Scanning, trash
// ---------------------------------------------------------------------------

/// One workspace directory found under the root.
pub struct ScanEntry {
    /// The workspace directory.
    pub dir: PathBuf,
    /// Its plaintext identity card.
    pub manifest: WorkspaceManifest,
    /// Its local prefs.
    pub prefs: WorkspacePrefs,
    /// On-disk size in KiB.
    pub size_kib: u64,
}

impl ScanEntry {
    /// Project this directory entry into the session's workspace-list shape.
    /// Only plaintext facts: sync/presence fields stay neutral (they are the
    /// transport's runtime state) and roster/seed flag stay empty here. The
    /// app's startup scan fills them via [`read_sealed_seed`] / [`peek_genesis`]
    /// (both open with the device-sealed key material) so the details panel
    /// of an at-rest-unencrypted workspace shows the roster and offers the phrase.
    pub fn info(&self) -> molt_core::WorkspaceInfo {
        let w = &self.manifest.workspace;
        let last_backup_min = self
            .prefs
            .last_backup
            .map(|ts| u32::try_from(now_secs().saturating_sub(ts) / 60).unwrap_or(u32::MAX - 1))
            .unwrap_or(molt_core::WorkspaceInfo::NEVER);
        molt_core::WorkspaceInfo {
            id: w.id.clone(),
            name: w.name.clone(),
            detail: molt_core::WorkspaceInfo::rule_detail(w.rule_m, usize::from(w.rule_n)),
            synced: true,
            state: 0,
            last_sync_min: 0,
            sync_queue: 0,
            s3: self.prefs.s3_backup,
            size_kib: u32::try_from(self.size_kib).unwrap_or(u32::MAX),
            last_backup_min,
            backup_checked_min: molt_core::WorkspaceInfo::NEVER,
            // bucket-side facts appear only from a real listing/attempt
            backup_copies: 0,
            backup_error: String::new(),
            has_seed: false,
            dao_key: self.prefs.dao_key,
            // the manifest carries no network label — the caller stamps the
            // effective global setting (`molt_core::effective_net_label`);
            // claiming one here would mislabel every entry after a restart
            net: String::new(),
            // derived from the directory (S6/S7 markers), so the sealed
            // state survives restarts instead of living in session memory
            encrypted: sealing::is_sealed(&self.manifest) || sealing::is_restored(&self.manifest),
            restored: sealing::is_restored(&self.manifest),
            members: Vec::new(),
            // the charter is in the encrypted genesis — filled in on open
            // (refresh_active_entry), like the roster
            agenda: String::new(),
        }
    }
}

/// Scan `root/*/manifest.toml` — cheap, no decryption: exactly what the Open
/// screen needs. Unreadable entries are skipped with a log line; dot-entries
/// (`.trash`, staging) are ignored. Sorted by display name.
pub fn scan_workspaces(root: &Path) -> Vec<ScanEntry> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return out;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !dir.is_dir() {
            continue;
        }
        match read_manifest(&dir) {
            Ok(manifest) => {
                let prefs = read_prefs(&dir);
                let size_kib = workspace_size_kib(&dir);
                out.push(ScanEntry {
                    dir,
                    manifest,
                    prefs,
                    size_kib,
                });
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "skipping non-workspace entry");
            }
        }
    }
    out.sort_by(|a, b| a.manifest.workspace.name.cmp(&b.manifest.workspace.name));
    out
}

/// Find the directory of the workspace with this id, if present under root.
/// Deliberately lighter than [`scan_workspaces`]: it reads one manifest per
/// candidate directory and never walks file sizes — this runs on the engine
/// actor for open/delete/prefs, where a recursive stat storm would stall
/// every operator.
pub fn find_workspace_dir(root: &Path, id: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(root).ok()?;
    for entry in rd.flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !dir.is_dir() {
            continue;
        }
        if let Ok(manifest) = read_manifest(&dir) {
            if manifest.workspace.id == id {
                return Some(dir);
            }
        }
    }
    None
}

/// The real on-disk footprint of a workspace directory in KiB, rounded
/// **up** (a directory holding any file bytes never reports 0). One
/// recursive walk, tolerant of concurrent writers: entries that vanish
/// mid-walk (or a directory that does not exist at all) simply contribute
/// nothing — never an error, never a panic. Symlinks are **not** followed:
/// a link cycle must not recurse and a link must not pull foreign bytes
/// into the footprint. Both the boot scan and the engine's list-entry
/// refreshes report through this one helper so the two can never disagree
/// on what "size" means.
pub fn workspace_size_kib(dir: &Path) -> u64 {
    dir_size(dir).div_ceil(1024)
}

fn dir_size(dir: &Path) -> u64 {
    dir_size_to(dir, 0)
}

/// How deep [`dir_size`] recurses. A workspace is three levels at most
/// (`log/`, `tmp/`, `.trash/`); anything past this is not a workspace and
/// must not be able to walk the open path into a stack overflow. Symlinks
/// are already not followed, so this is only about honest depth.
const DIR_SIZE_MAX_DEPTH: u32 = 16;

fn dir_size_to(dir: &Path, depth: u32) -> u64 {
    let mut total = 0u64;
    if depth > DIR_SIZE_MAX_DEPTH {
        tracing::warn!(dir = %dir.display(), "directory nesting past the scan depth, size not counted below");
        return total;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return total;
    };
    for entry in rd.flatten() {
        // the readdir entry's own type (one syscall at most, and symlinks
        // are NOT followed — no cycle recursion, no foreign bytes)
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            total += dir_size_to(&entry.path(), depth + 1);
        } else if ft.is_file() {
            if let Ok(md) = entry.metadata() {
                total += md.len();
            }
        }
    }
    total
}

/// When the newest damaged keys file was set aside in `ws_dir` (unix
/// seconds); `None` without one. A backup older than this may hold the share.
pub fn wallet_keys_set_aside_at(ws_dir: &Path) -> Option<u64> {
    let prefix = format!(".{WALLET_KEYS_FILE}.lost");
    fs::read_dir(ws_dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&prefix)))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .max()
}

/// Move a workspace directory to `root/.trash/<name>-<ts>` (recoverable
/// delete). Returns the trash location.
pub fn trash_workspace(root: &Path, ws_dir: &Path) -> Result<PathBuf, StorageError> {
    let trash = root.join(".trash");
    fs::create_dir_all(&trash)?;
    let base = ws_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let target = trash.join(format!("{base}-{}", now_secs()));
    fs::rename(ws_dir, &target)?;
    Ok(target)
}

/// Delete `.trash` entries older than `max_age_secs` (called at startup).
pub fn purge_trash(root: &Path, max_age_secs: u64) {
    let trash = root.join(".trash");
    let Ok(rd) = fs::read_dir(&trash) else {
        return;
    };
    let cutoff = now_secs().saturating_sub(max_age_secs);
    for entry in rd.flatten() {
        let path = entry.path();
        // the timestamp is the suffix after the last '-'
        let stamp = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.rsplit('-').next())
            .and_then(|s| s.parse::<u64>().ok());
        if let Some(ts) = stamp {
            if ts <= cutoff {
                let id = read_manifest(&path).ok().map(|m| m.workspace.id);
                if let Err(e) = fs::remove_dir_all(&path) {
                    tracing::warn!(path = %path.display(), error = %e, "purging trash entry failed");
                } else if let Some(id) = id {
                    purge_custody(root, &id);
                }
            }
        }
    }
}

/// The device-local vault and DAO key shares go with the last copy of their workspace.
/// A copy whose manifest does not read may be that workspace.
fn purge_custody(root: &Path, id: &str) {
    let needed = |dir: &Path| {
        fs::symlink_metadata(dir.join("manifest.toml")).is_ok()
            && read_manifest(dir).map_or(true, |m| m.workspace.id == id)
    };
    for parent in [root.to_path_buf(), root.join(".trash")] {
        let Ok(rd) = fs::read_dir(&parent) else { return };
        for entry in rd {
            if entry.map_or(true, |e| needed(&e.path())) {
                return;
            }
        }
    }
    if !is_secret_id(id) {
        return;
    }
    for prefix in [vault_epoch::LOCAL_PREFIX, dao_key::DIR_PREFIX] {
        let custody = root.join(format!("{prefix}{id}"));
        if !custody.is_dir() {
            continue;
        }
        if let Err(e) = fs::remove_dir_all(&custody) {
            tracing::warn!(path = %custody.display(), error = %e, "purging local shares failed");
        }
    }
}

// ---------------------------------------------------------------------------
// The writer task: one per open workspace
// ---------------------------------------------------------------------------

struct WalletSeat {
    status: std::collections::BTreeMap<molt_core::MemberId, molt_core::wallet::ShareStatus>,
    view: Option<molt_core::vault::SecretBytes>,
}

/// The receive-side accept windows, per sender.
pub type AcceptedWindows = BTreeMap<molt_core::MemberId, molt_core::AcceptedWindow>;

enum WriterMsg {
    Append(EventEnvelope, Option<LocalVote>),
    /// One envelope and the MLS snapshot that merged it, written and synced
    /// as one step: no log read sees the envelope before the snapshot.
    /// `welcomes` also replaces the owed re-key Welcomes in the same step.
    AppendWithMls {
        env: EventEnvelope,
        mls: Vec<u8>,
        /// The windows of the moment `mls` was taken: a ratchet never
        /// reaches the disk ahead of them.
        accepted: Option<AcceptedWindows>,
        welcomes: Option<Vec<molt_core::PendingRekeyWelcome>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Replace the owed re-key Welcomes, synced.
    SetRekeyWelcomes { welcomes: Vec<molt_core::PendingRekeyWelcome>, ack: mpsc::SyncSender<bool> },
    /// Raise the own MLS generation marks, synced; refused once sealed.
    ReserveOwn { marks: BTreeMap<u64, u32>, ack: mpsc::SyncSender<bool> },
    Prefs(WorkspacePrefs),
    /// Rewrite the manifest's display name (an applied `set_name`): the
    /// plaintext identity card must agree with the replayed state so the
    /// undecrypted Open-screen scan lists the effective name.
    Rename(String),
    /// Reconcile the workspace's logo file with the applied image state:
    /// `Some((ext, bytes))` materializes `logo.<ext>` (removing any other
    /// `logo.*`), `None` removes it. Idempotent.
    Logo(Option<(String, Vec<u8>)>),
    /// The per-member twin of [`WriterMsg::Logo`]: reconcile ONE member's
    /// `avatar-<stem>.<ext>` with its applied profile picture. Idempotent.
    Avatar(String, Option<(String, Vec<u8>)>),
    /// Write a snapshot; whoever waits hears whether it is on disk.
    Snapshot(WorkspaceSnapshot, Option<mpsc::SyncSender<bool>>),
    /// Outbox read: every envelope with `from <= seq <= to`. Served by the
    /// writer thread so reads are consistently ordered with queued appends
    /// (same channel, FIFO — a read enqueued after an append sees it).
    ReadFrom(u64, u64, tokio::sync::oneshot::Sender<Result<Vec<EventEnvelope>, StorageError>>),
    /// Persist `transport.state` (atomic rewrite).
    SaveTransport(Box<TransportState>),
    /// Merge the engine's receive-side accept windows (delivery guarantee
    /// §4.2/§4.7) into `transport.state`, touching nothing else. Its own
    /// message (not part of `SaveTransport`) because the ENGINE owns the
    /// windows while the SUPERVISOR owns the cursors — each overlays only
    /// its own fields, so neither clobbers the other.
    SaveAccepted(AcceptedWindows),
    /// The engine's purse statuses and handed-over view key (wallet plan
    /// §7.8), its own message for the reason of `SaveAccepted`.
    SaveWalletSeat(WalletSeat),
    /// The purse address `WalletCreated` went out for.
    SaveWalletAnnounced(String),
    /// N3: the device key latched final and the stop's hold height.
    SaveSeatStop(String, u64),
    /// The reached final height and its block id (effect gate).
    SaveFinalReached(u64, String),
    /// `TransportState::link_coordinator`, engine-owned.
    SaveLinkCoordinator(String),
    /// The engine's vault receipts and reveal outcomes, its own message for
    /// the reason of `SaveAccepted`.
    SaveVaultStatus(Box<molt_core::vault::VaultStatusStore>),
    /// The engine's vault answer ops (effect gate E-V), applied to the
    /// file state in queue order.
    SaveVaultAnswers(Vec<molt_core::vault::VaultAnswerOp>),
    /// Rewrite `board_wakes.json` with these fired keys.
    SaveBoardWakes(Vec<String>),
    /// Rewrite the sealed `board_draft.json` ("" removes it).
    SaveBoardDraft(String),
    /// Rewrite the sealed `wiki_draft.json` ("" removes it).
    SaveWikiDraft(String),
    /// A piece fetch's bookkeeping (mirroring §3.2): upsert by series.
    SaveFetchJob(Box<molt_core::FetchJob>),
    /// The fetch of this series ended.
    RemoveFetchJob(String),
    /// A mirror's bookkeeping (mirroring §3.3): upsert by series.
    SaveMirrorJob(String, Box<molt_core::MirrorJob>),
    /// The mirror of this series is gone.
    RemoveMirrorJob(String),
    /// Merge the runtime crypto (MLS snapshot + queue creds) into the CURRENT
    /// `transport.state` — read-modify-write on the writer thread, so it
    /// preserves the outbox/inbound cursors the supervisor left. Acks when
    /// durable (a blocking clean-close persist).
    MergeCrypto {
        mls: Option<Vec<u8>>,
        /// `Some` = the windows of the moment `mls` was taken, one write.
        accepted: Option<AcceptedWindows>,
        smp_queues: Option<Vec<u8>>,
        /// `Some` replaces the persisted mesh links (dynamic mesh membership:
        /// a grown/re-keyed mesh must survive a reopen); `None` leaves them.
        mesh: Option<Vec<molt_core::MeshLink>>,
        /// `Some` = the exact own generation marks of this `mls` (a clean
        /// close), written in the same step.
        own_marks: Option<BTreeMap<u64, u32>>,
        /// `true` = the CLEAN-CLOSE merge: later `SaveTransport` cursor saves
        /// from a supervisor winding down are ignored. `false` = a live
        /// mid-session merge (mesh extension) — the running supervisor keeps
        /// saving cursors afterwards.
        seal: bool,
        /// `None` = nobody waits.
        ack: Option<mpsc::SyncSender<bool>>,
    },
    /// Load `transport.state` (defaults when absent/damaged).
    LoadTransport(tokio::sync::oneshot::Sender<TransportState>),
    /// **One compaction round** (WP4a): write the trimmed snapshot, then drop
    /// every log segment the snapshot and the peers no longer need. The floor
    /// is computed HERE because the writer owns both inputs — the snapshot
    /// position (R1) and the persisted delivery cursors (R2); the engine
    /// contributes the policy: which content aged out (it trimmed the
    /// snapshot) and which peers are past their grace and no longer hold the
    /// floor (`ignore_peers`, F4).
    Compact {
        snapshot: WorkspaceSnapshot,
        holding_peers: Vec<String>,
        clock: AckClock,
        ack: mpsc::SyncSender<CompactionOutcome>,
    },
    /// Flush + fsync everything queued so far, acking when durable. The
    /// group-commit means a just-appended event can still be in the buffer;
    /// anything that COPIES the directory (backup, export) has to force it
    /// out first or the copy silently misses the newest frames.
    Flush(mpsc::SyncSender<bool>),
    /// [`WriterMsg::Flush`], then open the [`ExportPin`].
    PinForExport(mpsc::SyncSender<ExportPin>),
    /// Persist the whole persistent commit-block chain (`chain.state`), acking
    /// when durable — a governance commit must not be lost, so it uses the same
    /// blocking-ack shape as `MergeCrypto`.
    PersistChain {
        blob: Option<molt_core::CheckpointState>,
        blocks: Vec<molt_core::ChainBlock>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Rewrite [`CHAIN_LOCK_FILE`], acking when durable (B7 §6).
    PersistChainLock {
        bytes: Vec<u8>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Rewrite [`branch::BRANCH_FILE`], acking when durable.
    PersistBranch {
        bytes: Vec<u8>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Append one keys record, acking when durable (wallet design I4).
    PersistWalletKeys {
        record: Zeroizing<Vec<u8>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Keep only this keys record (the purse's), acking when durable.
    PruneWalletKeys {
        keep: Zeroizing<Vec<u8>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Drop exactly these keys records, acking when durable.
    DropWalletKeys {
        drop: Vec<Zeroizing<Vec<u8>>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Set a damaged keys file aside (the acknowledged loss).
    SetAsideWalletKeys(mpsc::SyncSender<Result<bool, StorageError>>),
    /// Rewrite `wallet_scan.state`.
    SaveWalletScan(Zeroizing<Vec<u8>>),
    /// K6: persist (or drop, on `None`) the folded wiki base. Same blocking
    /// ack as the chain: a cut that dropped the patches has to know the tree
    /// reached the disk before it forgets them.
    PersistWikiBase {
        bytes: Option<Vec<u8>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// K6: one decrypted piece of the stored wiki base (the publish path).
    LoadWikiBasePiece {
        index: u32,
        reply: tokio::sync::oneshot::Sender<Option<Vec<u8>>>,
    },
    /// Vault S5: persist (or drop, on `None`) the folded vault base.
    PersistVaultBase {
        bytes: Option<Vec<u8>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Vault S5: one decrypted piece of the stored vault base.
    LoadVaultBasePiece {
        index: u32,
        reply: tokio::sync::oneshot::Sender<Option<Vec<u8>>>,
    },
    /// Vault S3a: persist (or drop, on `None`) one payload, acking when
    /// durable.
    PersistVaultPayload {
        secret_id: String,
        bytes: Option<Vec<u8>>,
        ack: mpsc::SyncSender<bool>,
    },
    /// Vault S3a: one decrypted payload piece (the publish path).
    LoadVaultPayloadPiece {
        secret_id: String,
        index: u32,
        reply: tokio::sync::oneshot::Sender<Option<Vec<u8>>>,
    },
    /// Vault S3a: one whole decrypted payload.
    LoadVaultPayload {
        secret_id: String,
        reply: tokio::sync::oneshot::Sender<Option<Vec<u8>>>,
    },
    VaultEpoch(vault_epoch::Request),
    ExtFiles(ext_files::Request),
    Close(mpsc::SyncSender<()>),
}

fn torn_tail() -> StorageError {
    StorageError::Io(std::io::Error::other("the log's tail is not synced"))
}

/// The supervisor's fields of `transport.state`: its clone of the rest may
/// predate a live crypto merge.
fn merge_cursors(ts: &mut TransportState, state: TransportState) {
    ts.outbound = state.outbound;
    ts.inbound = state.inbound;
    // …and the broadcast cursor. Without this line it
    // works in-process and silently resets on every
    // open, which reads as "the runtime republishes
    // the whole log after a restart".
    ts.group = state.group;
    ts.relay_walks = state.relay_walks;
    // …and the file plane (mirroring §3.2/§3.4): the
    // publish queue, the daily counter and the gossip
    // ride the cursor saves; the fetch and mirror jobs
    // have their own messages and stay untouched (a
    // load-modify-save around one would clobber it)
    ts.file_jobs.publish = state.file_jobs.publish;
    ts.file_jobs.sent_day = state.file_jobs.sent_day;
    ts.file_jobs.sent_bytes = state.file_jobs.sent_bytes;
    ts.mirror.on = state.mirror.on;
    ts.mirror.quota = state.mirror.quota;
    ts.mirror.rev = state.mirror.rev;
    ts.mirror.decls = state.mirror.decls;
    ts.mirror.status = state.mirror.status;
    // vault_status is the engine's (SaveVaultStatus)
    // a re-derived seed lands; a clone without one never clears it
    if state.vault_seed.is_some() {
        ts.vault_seed = state.vault_seed;
    }
    // append-only union: a stale clone never erases an audit line
    for d in state.vault_displaced {
        if !ts.vault_displaced.iter().any(|x| x.grant_id == d.grant_id) {
            ts.vault_displaced.push(d);
        }
    }
}

/// A cheap handle to a workspace's writer thread (one writer per open
/// workspace, same single-owner pattern as the engine actor). The engine
/// applies an event in memory and enqueues the envelope; the thread frames,
/// encrypts, appends and group-commits (fsync at most every 50 ms). The
/// actor never blocks on a healthy disk.
#[derive(Clone)]
pub struct StorageHandle {
    tx: mpsc::SyncSender<WriterMsg>,
    failed: Arc<AtomicBool>,
    log: Arc<log_tail::LogState>,
    log_unreadable: Arc<AtomicBool>,
    wakes_unwritten: Arc<AtomicBool>,
    seam: Arc<WriterSeam>,
    /// Serializes every read-modify-write of `transport.state` across the
    /// handle's clones (the group runtime's tasks each hold one): the state
    /// file is rewritten whole, so two interleaved updaters lost each
    /// other's writes (review 2026-08-25 M7).
    transport_gate: Arc<tokio::sync::Mutex<()>>,
    /// For [`StorageHandle::keyed_mark`] alone.
    mark_key: Arc<Zeroizing<[u8; 32]>>,
    blobs: Arc<ext_blobs::BlobRoot>,
}

/// Test seam: hold the writer, then end it as a SIGKILL would - whatever
/// is still queued never reaches the disk.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct WriterSeam {
    /// The writer waits before its next message.
    pub stall: AtomicBool,
    /// The writer stops at once, dropping its queue.
    pub killed: AtomicBool,
    /// The writer stops between the log's sync and the next write of
    /// windows or ratchet.
    pub kill_before_state: AtomicBool,
    /// Log frames are written by half, then the write fails.
    pub disk_full: AtomicBool,
    /// So many frames still fit on the full disk.
    pub still_fit: AtomicU32,
    /// The log's fsync fails.
    pub fsync_fails: AtomicBool,
    /// The next rewritten segment is in place, but not opened again.
    pub reopen_fails: AtomicBool,
    /// Good fsyncs of the log.
    pub fsyncs: AtomicU32,
    /// So many writes of `transport.state` fail.
    pub state_fails: AtomicU32,
    /// So many syncs of its folder fail; the file is in place by then.
    pub folder_fails: AtomicU32,
    /// The message of this seq fails once, before a byte of it is written.
    pub refuse_seq: AtomicU64,
}

impl WriterSeam {
    fn folder_fails(&self) -> bool {
        self.folder_fails.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
    }

    /// Whether the writer must stop now; waits while stalled.
    fn stop(&self) -> bool {
        while self.stall.load(Ordering::SeqCst) && !self.killed.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.killed.load(Ordering::SeqCst)
    }
}

impl StorageHandle {
    /// Test seam: this writer's stall and kill switches.
    #[doc(hidden)]
    pub fn __seam(&self) -> Arc<WriterSeam> {
        self.seam.clone()
    }

    /// The gate every `transport.state` updater takes (see the field).
    pub fn transport_gate(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.transport_gate.clone()
    }

    /// Queue `msg` without blocking; a full queue drops it with a warning.
    /// Whether it was queued.
    fn try_queue(&self, msg: WriterMsg, dropped: &'static str) -> bool {
        match self.tx.try_send(msg) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                tracing::warn!(dropped, "writer queue full");
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }

    /// Send a message that carries a bool ack and wait for it; `false`
    /// when the writer is gone (nothing reached the disk).
    fn send_acked(&self, msg: impl FnOnce(mpsc::SyncSender<bool>) -> WriterMsg) -> bool {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(msg(ack_tx)).is_err() {
            return false;
        }
        ack_rx.recv().unwrap_or(false)
    }

    /// Enqueue one envelope. Returns `false` when the bounded queue was full
    /// (storage is lagging — the caller should surface that honestly); the
    /// envelope is still delivered, blocking until there is room.
    pub fn append(&self, env: EventEnvelope) -> bool {
        self.append_local(env, None)
    }

    /// Enqueue an envelope with local replay context in the same encrypted frame.
    pub fn append_local(&self, env: EventEnvelope, local: Option<LocalVote>) -> bool {
        match self.tx.try_send(WriterMsg::Append(env, local)) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(msg)) => {
                let _ = self.tx.send(msg);
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.failed.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// Persist new prefs.
    pub fn set_prefs(&self, p: WorkspacePrefs) {
        let _ = self.tx.send(WriterMsg::Prefs(p));
    }

    /// Rewrite the manifest's display name (an applied `set_name`); no-op
    /// when unchanged. Fire-and-forget like `set_prefs`.
    pub fn set_display_name(&self, name: String) {
        let _ = self.tx.send(WriterMsg::Rename(name));
    }

    /// Reconcile the workspace's logo file with the applied image state
    /// (`Some((ext, bytes))` materializes, `None` removes). Fire-and-forget.
    pub fn set_logo(&self, logo: Option<(String, Vec<u8>)>) {
        let _ = self.tx.send(WriterMsg::Logo(logo));
    }

    /// Reconcile ONE member's avatar file with its applied profile picture
    /// (`Some((ext, bytes))` materializes, `None` removes). Fire-and-forget.
    pub fn set_avatar(&self, stem: String, avatar: Option<(String, Vec<u8>)>) {
        let _ = self.tx.send(WriterMsg::Avatar(stem, avatar));
    }

    /// Force everything queued so far to disk and wait for it. Call before
    /// copying the workspace directory (backup/export): without it the copy
    /// can miss events the caller already considers written.
    #[must_use]
    #[allow(clippy::missing_panics_doc)]
    pub fn flush_blocking(&self) -> bool {
        self.send_acked(WriterMsg::Flush)
    }

    /// [`Self::flush_blocking`], given up after `limit`.
    #[must_use]
    pub fn flush_within(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        let (ack, done) = mpsc::sync_channel(1);
        let mut msg = WriterMsg::Flush(ack);
        while let Err(e) = self.tx.try_send(msg) {
            let mpsc::TrySendError::Full(back) = e else { return false };
            if Instant::now() >= until {
                return false;
            }
            msg = back;
            std::thread::sleep(Duration::from_millis(10));
        }
        done.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap_or(false)
    }

    /// Flush, then pin the cut's files for an export. Call it ON THE
    /// ACTOR: a cut is written within one handler, so a request enqueued
    /// from another lands wholly before or after it. The receiver is
    /// waited on off-actor; it errors when the writer is gone.
    pub fn pin_for_export(&self) -> mpsc::Receiver<ExportPin> {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = self.tx.send(WriterMsg::PinForExport(tx));
        rx
    }

    /// Enqueue a snapshot write.
    pub fn snapshot(&self, snap: WorkspaceSnapshot) {
        let _ = self.tx.send(WriterMsg::Snapshot(snap, None));
    }

    /// [`Self::snapshot`], waited for. One over the size cap counts as
    /// written: no later one would fit either.
    #[must_use]
    pub fn snapshot_blocking(&self, snap: WorkspaceSnapshot) -> bool {
        self.send_acked(|ack| WriterMsg::Snapshot(snap, Some(ack)))
    }

    /// Run one compaction round on the writer thread and wait for it (WP4a
    /// §A.4). Blocking, like the other durability-critical calls: the trimmed
    /// snapshot must be on disk before any segment is dropped, and the caller
    /// wants the honest outcome to log.
    pub fn compact_blocking(
        &self,
        snapshot: WorkspaceSnapshot,
        holding_peers: Vec<String>,
        clock: AckClock,
    ) -> CompactionOutcome {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(WriterMsg::Compact {
                snapshot,
                holding_peers,
                clock,
                ack: ack_tx,
            })
            .is_err()
        {
            return CompactionOutcome::default();
        }
        ack_rx.recv().unwrap_or_default()
    }

    /// Enqueue one message from an async context. The writer queue is a
    /// bounded std channel whose `send` blocks when the disk falls behind
    /// — that must stall a blocking-pool thread, never a tokio worker
    /// (a couple of blocked workers would freeze the engine and UI).
    async fn send_from_async(&self, msg: WriterMsg) -> bool {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || tx.send(msg).is_ok())
            .await
            .unwrap_or(false)
    }

    /// Read every envelope with `seq >= from_seq` — the log-backed outbox
    /// source. `Err` when the log cannot be read or the writer is gone:
    /// never an empty read.
    pub async fn read_log_from(&self, from_seq: u64) -> Result<Vec<EventEnvelope>, StorageError> {
        self.read_log_range(from_seq, u64::MAX).await
    }

    /// [`Self::read_log_from`] up to `to_seq` inclusive.
    pub async fn read_log_range(&self, from_seq: u64, to_seq: u64) -> Result<Vec<EventEnvelope>, StorageError> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.send_from_async(WriterMsg::ReadFrom(from_seq, to_seq, tx)).await {
            return Err(writer_gone());
        }
        rx.await.unwrap_or_else(|_| Err(writer_gone()))
    }

    /// A log read failed within the last read-failure episode.
    pub fn log_unreadable(&self) -> bool {
        self.log_unreadable.load(Ordering::Relaxed)
    }

    /// Test seam: raise or clear [`Self::log_unreadable`].
    #[doc(hidden)]
    pub fn __set_log_unreadable(&self, on: bool) {
        self.log_unreadable.store(on, Ordering::Relaxed);
    }

    /// Queue a `transport.state` rewrite (fire-and-forget, like prefs).
    /// Persist the engine's receive-side accept windows (delivery guarantee
    /// §4.7), merged into `transport.state` without touching the cursors or
    /// crypto. Fire-and-forget like [`Self::save_transport_state`]: a lost
    /// save only regresses the windows, which resends + re-dedup absorb.
    /// `false` = not queued (writer full or gone): the caller keeps it dirty.
    pub fn save_accepted(&self, accepted: AcceptedWindows) -> bool {
        self.try_queue(WriterMsg::SaveAccepted(accepted), "accept-window save")
    }

    /// Persist the purse statuses and view key into `transport.state`,
    /// touching nothing else.
    pub fn save_wallet_seat(
        &self,
        status: std::collections::BTreeMap<molt_core::MemberId, molt_core::wallet::ShareStatus>,
        view: Option<molt_core::vault::SecretBytes>,
    ) {
        let _ = self.try_queue(WriterMsg::SaveWalletSeat(WalletSeat { status, view }), "wallet seat save");
    }

    /// Persist the purse address `WalletCreated` went out for, touching nothing else.
    pub fn save_wallet_announced(&self, address: String) {
        let _ = self.try_queue(WriterMsg::SaveWalletAnnounced(address), "wallet announced save");
    }

    /// Persist the reached final height, touching nothing else.
    /// Whether it was queued.
    pub fn save_final_reached(&self, height: u64, id: String) -> bool {
        self.try_queue(WriterMsg::SaveFinalReached(height, id), "final reached save")
    }

    /// Persist N3's latched device key and hold height, touching nothing else.
    pub fn save_seat_stop(&self, anchor_final: String, held_at: u64) {
        let _ = self.try_queue(WriterMsg::SaveSeatStop(anchor_final, held_at), "seat stop save");
    }

    /// Persist whose link restored this device ("" = its word ended).
    /// Whether it was queued.
    pub fn save_link_coordinator(&self, key: String) -> bool {
        self.try_queue(WriterMsg::SaveLinkCoordinator(key), "link coordinator save")
    }

    /// Persist the vault receipts into `transport.state`, touching nothing
    /// else.
    pub fn save_vault_status(&self, status: molt_core::vault::VaultStatusStore) {
        let _ = self.try_queue(WriterMsg::SaveVaultStatus(Box::new(status)), "vault status save");
    }

    /// Apply vault answer ops to `transport.state`, touching nothing else.
    pub fn save_vault_answers(&self, ops: Vec<molt_core::vault::VaultAnswerOp>) {
        let _ = self.try_queue(WriterMsg::SaveVaultAnswers(ops), "vault answers save");
    }

    /// Persist the fired `wait_due` keys (fire-and-forget like prefs: a
    /// lost save can only refire a due time conditional once). Whether it
    /// was queued.
    pub fn save_board_wakes(&self, keys: Vec<String>) -> bool {
        self.try_queue(WriterMsg::SaveBoardWakes(keys), "board wakes save")
    }

    /// Whether the last save the writer got to is not on the disk.
    pub fn board_wakes_unwritten(&self) -> bool {
        self.wakes_unwritten.load(Ordering::SeqCst)
    }

    /// Persist the board draft (fire-and-forget like the wakes).
    pub fn save_board_draft(&self, draft: String) {
        let _ = self.try_queue(WriterMsg::SaveBoardDraft(draft), "board draft save");
    }

    /// Persist the wiki draft (fire-and-forget like the board draft).
    pub fn save_wiki_draft(&self, draft: String) {
        let _ = self.try_queue(WriterMsg::SaveWikiDraft(draft), "wiki draft save");
    }

    /// Upsert one piece fetch's job (`docs_archive/files/mirroring.md` §3.2) into
    /// `transport.state`, touching nothing else. Fire-and-forget and
    /// synchronous, so a fetch task can save from its sink; a lost save
    /// only re-lands pieces the relay replays anyway.
    pub fn save_fetch_job(&self, job: molt_core::FetchJob) {
        let _ = self.try_queue(WriterMsg::SaveFetchJob(Box::new(job)), "fetch job save");
    }

    /// Forget the fetch job of `series` (it completed or failed).
    pub fn remove_fetch_job(&self, series: &str) {
        let _ = self.try_queue(WriterMsg::RemoveFetchJob(series.to_string()), "fetch job removal");
    }

    /// Upsert one mirrored series' job (`docs_archive/files/mirroring.md` §3.3);
    /// fire-and-forget like [`Self::save_fetch_job`].
    pub fn save_mirror_job(&self, series: &str, job: molt_core::MirrorJob) {
        let _ = self.try_queue(WriterMsg::SaveMirrorJob(series.to_string(), Box::new(job)), "mirror job save");
    }

    /// Forget the mirror job of `series`.
    pub fn remove_mirror_job(&self, series: &str) {
        let _ = self.try_queue(WriterMsg::RemoveMirrorJob(series.to_string()), "mirror job removal");
    }

    /// A full writer queue drops the save with a warning: stale cursors
    /// only cost resends, which the peers' dedup absorbs — better than
    /// blocking the transport on a struggling disk.
    pub fn save_transport_state(&self, state: TransportState) {
        let _ = self.try_queue(WriterMsg::SaveTransport(Box::new(state)), "transport.state save");
    }

    /// Merge the runtime crypto (MLS snapshot + queue creds) into the current
    /// `transport.state`, preserving the delivery cursors, and BLOCK until it is
    /// durable (fsync'd). The clean-close persist that lets a reopened node
    /// resume the mesh.
    ///
    /// Returns whether it really is durable. It used to ack unconditionally,
    /// so a failed write reported success and the node closed believing its
    /// ratchet snapshot was on disk.
    #[must_use]
    pub fn persist_crypto_blocking(&self, mls: Option<Vec<u8>>, smp_queues: Option<Vec<u8>>) -> bool {
        self.merge_crypto_blocking(mls, smp_queues, None, true)
    }

    /// A **live** (mid-session) variant of [`Self::persist_crypto_blocking`]
    /// that can also replace the persisted **mesh links** — dynamic mesh
    /// membership grows/re-keys the mesh at runtime, and a reopen must resume
    /// the grown mesh, not the founded one. Does NOT seal `transport.state`:
    /// the (rebuilt) supervisor keeps saving its cursors afterwards.
    ///
    /// Returns whether it really is durable — see
    /// [`Self::persist_crypto_blocking`].
    #[must_use]
    pub fn persist_mesh_crypto_blocking(
        &self,
        mls: Option<Vec<u8>>,
        smp_queues: Option<Vec<u8>>,
        mesh: Vec<molt_core::MeshLink>,
    ) -> bool {
        self.merge_crypto_blocking(mls, smp_queues, Some(mesh), false)
    }

    /// Append `env` and merge `mls` into `transport.state` as one writer
    /// step, then sync; `true` only when both are durable. For an own MLS
    /// commit: the outbox reads the log through this writer, so the commit
    /// cannot leave before the epoch it moved to is on disk.
    #[must_use]
    pub fn append_with_mls_blocking(&self, env: EventEnvelope, mls: Vec<u8>, accepted: Option<AcceptedWindows>) -> bool {
        self.send_acked(|ack| WriterMsg::AppendWithMls { env, mls, accepted, welcomes: None, ack })
    }

    /// [`Self::append_with_mls_blocking`] for an own re-key: the owed
    /// Welcomes land in the same step as the commit and its ratchet.
    #[must_use]
    pub fn append_rekey_blocking(
        &self,
        env: EventEnvelope,
        mls: Vec<u8>,
        accepted: Option<AcceptedWindows>,
        welcomes: Vec<molt_core::PendingRekeyWelcome>,
    ) -> bool {
        self.send_acked(|ack| WriterMsg::AppendWithMls { env, mls, accepted, welcomes: Some(welcomes), ack })
    }

    /// Replace the owed re-key Welcomes and BLOCK until durable.
    #[must_use]
    pub fn set_rekey_welcomes_blocking(&self, welcomes: Vec<molt_core::PendingRekeyWelcome>) -> bool {
        self.send_acked(|ack| WriterMsg::SetRekeyWelcomes { welcomes, ack })
    }

    /// Fire-and-forget MLS-snapshot merge (delivery guarantee §4.6 / E6, the
    /// debounced ratchet persist): merges ONLY the MLS blob and the accept
    /// windows taken with it, no seal, does not wait for the fsync.
    /// `try_send`, never `send` — this rides the engine actor's hot path (`record`), and a writer stalled in a
    /// compaction round or a slow fsync must cost a dropped merge (the next
    /// debounce beat retries; a lost merge only widens the crash-regression
    /// window the resend heals), never a frozen actor (E7 review).
    pub fn merge_mls_async(&self, mls: Vec<u8>, accepted: Option<AcceptedWindows>) -> bool {
        let msg = WriterMsg::MergeCrypto {
            mls: Some(mls),
            accepted,
            smp_queues: None,
            mesh: None,
            own_marks: None,
            seal: false,
            ack: None,
        };
        self.try_queue(msg, "live MLS merge")
    }

    fn merge_crypto_blocking(
        &self,
        mls: Option<Vec<u8>>,
        smp_queues: Option<Vec<u8>>,
        mesh: Option<Vec<molt_core::MeshLink>>,
        seal: bool,
    ) -> bool {
        if mls.is_none() && smp_queues.is_none() && mesh.is_none() {
            return true; // nothing asked for, nothing owed
        }
        self.send_acked(|ack| WriterMsg::MergeCrypto { mls, accepted: None, smp_queues, mesh, own_marks: None, seal, ack: Some(ack) })
    }

    /// The clean close's merge of `mls` together with its exact own
    /// generation marks (§16), sealed and synced.
    #[must_use]
    pub fn persist_close_crypto_blocking(
        &self,
        mls: Vec<u8>,
        accepted: Option<AcceptedWindows>,
        smp_queues: Option<Vec<u8>>,
        own_marks: BTreeMap<u64, u32>,
    ) -> bool {
        self.send_acked(|ack| WriterMsg::MergeCrypto {
            mls: Some(mls),
            accepted,
            smp_queues,
            mesh: None,
            own_marks: Some(own_marks),
            seal: true,
            ack: Some(ack),
        })
    }

    /// Raise the own MLS generation marks and BLOCK until durable: a
    /// generation at or above the old mark is used only after `true`.
    #[must_use]
    pub fn reserve_own_generations_blocking(&self, marks: BTreeMap<u64, u32>) -> bool {
        self.send_acked(|ack| WriterMsg::ReserveOwn { marks, ack })
    }

    /// Persist the whole persistent commit-block chain and BLOCK until it is
    /// durable (fsync'd) — a governance commit must survive a crash the instant
    /// it is broadcast.
    ///
    /// Returns whether it really is durable. It used to ack unconditionally,
    /// so a failed write let the engine broadcast a threshold-signed block
    /// while nothing was on the disk.
    #[must_use]
    pub fn persist_chain_blocking(
        &self,
        blob: Option<molt_core::CheckpointState>,
        blocks: Vec<molt_core::ChainBlock>,
    ) -> bool {
        self.send_acked(|ack| WriterMsg::PersistChain { blob, blocks, ack })
    }

    /// Rewrite the sealing lock's state and BLOCK until it is durable: the
    /// promise, acceptance or free signature it records may leave only
    /// after this returned `true` (B7 §6; the I4 precedent below).
    #[must_use]
    pub fn persist_chain_lock_blocking(&self, bytes: Vec<u8>) -> bool {
        self.send_acked(|ack| WriterMsg::PersistChainLock { bytes, ack })
    }

    /// Rewrite the branch choice record and BLOCK until it is durable: the
    /// signature it records may leave only after this returned `true`.
    #[must_use]
    pub fn persist_branch_blocking(&self, bytes: Vec<u8>) -> bool {
        self.send_acked(|ack| WriterMsg::PersistBranch { bytes, ack })
    }

    /// Append a keys record and BLOCK until it is durable: the attestation
    /// may leave only after this returns `true` (wallet design I4).
    #[must_use]
    pub fn persist_wallet_keys_blocking(&self, record: Zeroizing<Vec<u8>>) -> bool {
        self.send_acked(|ack| WriterMsg::PersistWalletKeys { record, ack })
    }

    /// Prune the keys file to the purse's record, blocking until durable.
    #[must_use]
    pub fn prune_wallet_keys_blocking(&self, keep: Zeroizing<Vec<u8>>) -> bool {
        self.send_acked(|ack| WriterMsg::PruneWalletKeys { keep, ack })
    }

    /// [`OpenedWorkspace::drop_wallet_keys`], blocking until durable.
    #[must_use]
    pub fn drop_wallet_keys_blocking(&self, drop: Vec<Zeroizing<Vec<u8>>>) -> bool {
        self.send_acked(|ack| WriterMsg::DropWalletKeys { drop, ack })
    }

    /// [`OpenedWorkspace::set_aside_wallet_keys`] on the writer thread.
    pub fn set_aside_wallet_keys_blocking(&self) -> Result<bool, StorageError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(WriterMsg::SetAsideWalletKeys(tx))
            .map_err(|_| StorageError::BadFile("storage writer stopped".to_string()))?;
        rx.recv()
            .map_err(|_| StorageError::BadFile("storage writer stopped".to_string()))?
    }

    /// Persist the scanner's progress; `false` when nothing was queued.
    #[must_use]
    pub fn save_wallet_scan(&self, bytes: Zeroizing<Vec<u8>>) -> bool {
        self.try_queue(WriterMsg::SaveWalletScan(bytes), "wallet scan save")
    }

    /// K6: persist the folded wiki base (`None` drops it), acking when
    /// durable. The bytes are the canonical preimage of the commitment the
    /// chain carries.
    #[must_use]
    pub fn persist_wiki_base_blocking(&self, bytes: Option<Vec<u8>>) -> bool {
        self.send_acked(|ack| WriterMsg::PersistWikiBase { bytes, ack })
    }

    /// K6: one decrypted piece of the stored wiki base, for the trickle
    /// sender. `None` when this holder keeps no base, the index is past
    /// its end, or the writer is gone.
    pub async fn load_wiki_base_piece(&self, index: u32) -> Option<Vec<u8>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self
            .send_from_async(WriterMsg::LoadWikiBasePiece { index, reply: tx })
            .await
        {
            return None;
        }
        rx.await.ok().flatten()
    }

    /// Vault S5: persist the folded vault base (`None` drops it), acking
    /// when durable.
    #[must_use]
    pub fn persist_vault_base_blocking(&self, bytes: Option<Vec<u8>>) -> bool {
        self.send_acked(|ack| WriterMsg::PersistVaultBase { bytes, ack })
    }

    /// Vault S5: one decrypted piece of the stored vault base.
    pub async fn load_vault_base_piece(&self, index: u32) -> Option<Vec<u8>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.send_from_async(WriterMsg::LoadVaultBasePiece { index, reply: tx }).await {
            return None;
        }
        rx.await.ok().flatten()
    }

    /// Vault S3a: persist the payload of `secret_id` (`None` drops it),
    /// acking when durable.
    #[must_use]
    pub fn persist_vault_payload_blocking(&self, secret_id: &str, bytes: Option<Vec<u8>>) -> bool {
        let secret_id = secret_id.to_string();
        self.send_acked(|ack| WriterMsg::PersistVaultPayload { secret_id, bytes, ack })
    }

    /// Vault S3a: one decrypted piece of a held payload, for the trickle
    /// sender. `None` when not held, past its end, or the writer is gone.
    pub async fn load_vault_payload_piece(&self, secret_id: &str, index: u32) -> Option<Vec<u8>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let msg = WriterMsg::LoadVaultPayloadPiece { secret_id: secret_id.to_string(), index, reply: tx };
        if !self.send_from_async(msg).await {
            return None;
        }
        rx.await.ok().flatten()
    }

    /// Vault S3a: a whole held payload. `None` when not held, unreadable,
    /// or the writer is gone.
    pub async fn load_vault_payload(&self, secret_id: &str) -> Option<Vec<u8>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let msg = WriterMsg::LoadVaultPayload { secret_id: secret_id.to_string(), reply: tx };
        if !self.send_from_async(msg).await {
            return None;
        }
        rx.await.ok().flatten()
    }

    /// Load `transport.state` (defaults when absent, damaged, or the
    /// writer is gone).
    pub async fn load_transport_state(&self) -> TransportState {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.send_from_async(WriterMsg::LoadTransport(tx)).await {
            return TransportState::default();
        }
        rx.await.unwrap_or_default()
    }

    /// Whether the writer hit a fatal error (dying disk); appends after this
    /// are lost and the workspace should be closed.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed) || self.log_behind()
    }

    /// Appends wait for the disk; what builds on them waits with them.
    pub fn log_behind(&self) -> bool {
        self.log.behind.load(Ordering::SeqCst)
    }

    /// So many wait that no more of the peers' frames may be taken.
    pub fn log_full(&self) -> bool {
        self.log.full.load(Ordering::SeqCst)
    }

    /// Test seam: raise or clear [`Self::log_full`] until the next append.
    #[doc(hidden)]
    pub fn __set_log_full(&self, on: bool) {
        self.log.full.store(on, Ordering::SeqCst);
    }

    /// The newest seq that survives a hard kill.
    pub fn synced_seq(&self) -> u64 {
        self.log.synced.load(Ordering::SeqCst)
    }

    /// Wake `sleeper` whenever the synced log grew: reads show no more.
    pub fn wake_on_growth(&self, sleeper: &Arc<tokio::sync::watch::Sender<u64>>) {
        self.log.wake(sleeper);
    }

    /// Flush everything, optionally write a closing snapshot, fsync, release
    /// the LOCK, and join the thread. Blocks until durable.
    pub fn close(self, closing_snapshot: Option<WorkspaceSnapshot>) {
        if let Some(snap) = closing_snapshot {
            let _ = self.tx.send(WriterMsg::Snapshot(snap, None));
        }
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(WriterMsg::Close(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

/// What one compaction round did — honest zeroes when nothing was eligible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactionOutcome {
    /// The floor after this round: the highest seq physically dropped.
    pub floor: u64,
    /// How many log segments were dropped.
    pub segments_dropped: usize,
}

/// The ack-progress grace of one compaction round (`log_compaction.md`
/// F4b): a holding peer whose hold has not moved for `stall_secs` stops
/// holding; a gap between two rounds longer than `absence_secs` is our own
/// downtime and is not charged to the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AckClock {
    /// Unix seconds of this round.
    pub now: u64,
    /// How long a hold may stand still.
    pub stall_secs: u64,
    /// The longest gap between two rounds that still counts.
    pub absence_secs: u64,
}

/// One compaction round on the writer thread (WP4a §A.4), in the order that
/// makes every step idempotent and a crash between them harmless:
///
/// 1. the TRIMMED snapshot, atomically — the surviving state must be durable
///    before anything is dropped (R1: the floor can never exceed it);
/// 2. the floor: the snapshot position, held back by the delivery cursor of
///    every peer still inside its grace (`holding_peers`; R2/C2 — a peer past
///    its grace is redirected to the chain catch-up instead of pinning the log
///    forever). A holding peer with NO cursor at all — never delivered to, or
///    its `transport.state` was lost — counts as cursor 0 and stops the round:
///    "no record of having sent it anything" must never read as "it has
///    everything";
/// 3. the F6 migration, once, so every segment is under its own key;
/// 4. the drop itself (keys erased first, then the files).
///
/// The manifest version is raised on the first real drop: an older binary,
/// which knows neither the key table nor a log that starts above seq 1, then
/// refuses the workspace politely instead of reading it as damaged.
fn compact_once(
    ws: &mut OpenedWorkspace,
    snapshot: &WorkspaceSnapshot,
    holding_peers: &[String],
    clock: AckClock,
) -> Result<CompactionOutcome, StorageError> {
    compact_once_capped(ws, snapshot, holding_peers, clock, READ_CAP_SNAPSHOT)
}

fn compact_once_capped(
    ws: &mut OpenedWorkspace,
    snapshot: &WorkspaceSnapshot,
    holding_peers: &[String],
    clock: AckClock,
    cap: u64,
) -> Result<CompactionOutcome, StorageError> {
    ws.write_snapshot_capped(snapshot, cap)?;
    ws.sync()?;
    // history goes only below a snapshot the open itself loads (issue 22)
    let path = ws.dir.join(snapshot_rel(snapshot.at_seq));
    read_snapshot_capped(&ws.key, &ws.id, snapshot.at_seq, &path, cap)?;
    let mut ts = ws.read_transport_state();
    let mut progress = std::collections::BTreeMap::new();
    let mut floor = snapshot.at_seq;
    for peer in holding_peers {
        // delivery guarantee §4.9: a proven-acking peer holds the log down to
        // its ACKED floor, not merely to the send cursor — the unacked tail
        // must stay resendable (every rebuild rewinds to the floor). An old
        // (never-acking) peer keeps the plain cursor gate.
        let hold = ts.outbound.get(peer).map_or(0, |c| {
            if c.ack_seen {
                c.acked_floor
            } else {
                c.log_seq
            }
        });
        let seen = ack_progress(ts.ack_progress.get(peer).copied(), hold, snapshot.at_seq, clock);
        progress.insert(peer.clone(), seen);
        if clock.now.saturating_sub(seen.since) <= clock.stall_secs {
            floor = floor.min(hold);
        } else {
            tracing::info!(%peer, hold, since = seen.since, reason = "ack_stall", "compaction hold released");
        }
    }
    // peers that no longer hold drop out; one that holds again starts afresh
    if ts.ack_progress != progress {
        ts.ack_progress = progress;
        ws.write_transport_state(&ts)?;
    }
    if floor == 0 {
        return Ok(CompactionOutcome {
            floor: ws.compaction_floor(),
            segments_dropped: 0,
        });
    }
    ws.migrate_to_segment_keys()?;
    let segments_dropped = ws.drop_segments_below(floor)?;
    if segments_dropped > 0 {
        ws.bump_pruned_version()?;
    }
    Ok(CompactionOutcome {
        floor: ws.compaction_floor(),
        segments_dropped,
    })
}

/// How often a lasting outbox read failure repeats its line.
const READ_FAIL_REPEAT: Duration = Duration::from_secs(600);
/// Failure-free time after which a success ends the episode.
const READ_FAIL_QUIET: Duration = Duration::from_secs(60);

/// What the writer logs for one outbox read outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadFailLine {
    Quiet,
    First,
    Still { repeated: u64, window_s: u64 },
    Ended { repeated: u64, lasted_s: u64 },
}

fn writer_gone() -> StorageError {
    StorageError::Io(std::io::Error::other("storage writer gone"))
}

/// One unreadable frame fails every outbox wakeup; this keeps it to one
/// line per episode plus a periodic count.
#[derive(Default)]
struct ReadFailures {
    open: Option<ReadFailEpisode>,
}

struct ReadFailEpisode {
    /// The range the last failed read asked for.
    range: (u64, u64),
    since: Instant,
    last_line: Instant,
    last_fail: Instant,
    pending: u64,
}

impl ReadFailures {
    fn failed(&mut self, now: Instant, range: (u64, u64)) -> ReadFailLine {
        let Some(ep) = self.open.as_mut() else {
            self.open = Some(ReadFailEpisode { range, since: now, last_line: now, last_fail: now, pending: 0 });
            return ReadFailLine::First;
        };
        ep.range = range;
        ep.last_fail = now;
        ep.pending = ep.pending.saturating_add(1);
        let window = now.saturating_duration_since(ep.last_line);
        if window < READ_FAIL_REPEAT {
            return ReadFailLine::Quiet;
        }
        let line = ReadFailLine::Still { repeated: ep.pending, window_s: window.as_secs() };
        ep.pending = 0;
        ep.last_line = now;
        line
    }

    /// A read covering the range that last failed ends the episode at
    /// once: a quiet node may read nothing for hours after its retry. Any
    /// other success ends it after the quiet time.
    fn succeeded(&mut self, now: Instant, range: (u64, u64)) -> ReadFailLine {
        match &self.open {
            Some(ep)
                if (range.0 <= ep.range.0 && range.1 >= ep.range.1)
                    || now.saturating_duration_since(ep.last_fail) >= READ_FAIL_QUIET =>
            {
                let line = ReadFailLine::Ended {
                    repeated: ep.pending,
                    lasted_s: ep.last_fail.saturating_duration_since(ep.since).as_secs(),
                };
                self.open = None;
                line
            }
            _ => ReadFailLine::Quiet,
        }
    }
}

/// One peer's hold progress after this round (F4b). The clock restarts
/// when the hold advanced or caught up with the snapshot; a gap between
/// rounds longer than `absence_secs` shifts it forward by that gap.
fn ack_progress(
    prev: Option<molt_core::AckProgress>,
    hold: u64,
    at_seq: u64,
    clock: AckClock,
) -> molt_core::AckProgress {
    let now = clock.now;
    let since = match prev {
        None => now,
        Some(_) if hold >= at_seq => now,
        Some(p) if hold > p.floor => now,
        Some(p) => {
            let gap = now.saturating_sub(p.checked);
            if gap > clock.absence_secs {
                p.since.saturating_add(gap).min(now)
            } else {
                p.since.min(now)
            }
        }
    };
    molt_core::AckProgress { floor: hold, since, checked: now }
}

/// Move an opened workspace onto its own writer thread and return the handle.
pub fn start_writer(mut ws: OpenedWorkspace) -> StorageHandle {
    let mark_key = Arc::new(ws.mark_key());
    let blobs = Arc::new(ws.blob_root());
    let (tx, rx) = mpsc::sync_channel::<WriterMsg>(WRITER_QUEUE);
    let failed = Arc::new(AtomicBool::new(false));
    let failed_flag = failed.clone();
    let wakes_unwritten = Arc::new(AtomicBool::new(false));
    let wakes_flag = wakes_unwritten.clone();
    let log_unreadable = Arc::new(AtomicBool::new(false));
    let unreadable_flag = log_unreadable.clone();
    let seam = ws.seam.clone();
    let seam_w = seam.clone();
    let mut log = log_tail::LogTail::default();
    let log_state = Arc::new(log_tail::LogState::default());
    log.publish(&ws, &log_state);
    let state_w = log_state.clone();
    std::thread::Builder::new()
        .name("molt-storage-writer".to_string())
        .spawn(move || {
            let mut last_sync = Instant::now();
            let fail = |flag: &AtomicBool, what: &str, e: &StorageError| {
                tracing::error!(error = %e, "storage writer: {what} failed");
                flag.store(true, Ordering::Relaxed);
            };
            let mut close_ack = None;
            // once a clean-close crypto merge lands, this handle is terminal for
            // transport.state: a `MergeCrypto` is always immediately followed by
            // close/switch, so a LATER `SaveTransport` can only be a stale cursor
            // update from a supervisor task still winding down — it must not
            // clobber the merged MLS + queue creds (else reopen loses the mesh)
            let mut crypto_sealed = false;
            let mut read_failures = ReadFailures::default();
            let end = |ws: &mut OpenedWorkspace, log: &mut log_tail::LogTail| {
                log.hurry();
                if !log.settle(ws, &state_w, &failed_flag) {
                    if let Err(e) = log.give_up(ws) {
                        fail(&failed_flag, "log cut", &e);
                    }
                }
                if log.owes(ws) {
                    // for whoever asks after the close
                    state_w.behind.store(true, Ordering::SeqCst);
                }
            };
            loop {
                if log.owes(&ws) && log.is_due() {
                    log.settle(&mut ws, &state_w, &failed_flag);
                }
                // idle and clean: sleep until work arrives (no 50 ms wakeups
                // on an idle workspace); dirty: wake at the commit deadline
                let msg = if log.is_behind(&ws) {
                    rx.recv_timeout(log_tail::RETRY)
                } else if ws.dirty {
                    rx.recv_timeout(GROUP_COMMIT)
                } else if log.owes(&ws) {
                    rx.recv_timeout(log_tail::RETRY)
                } else {
                    rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                };
                if msg.is_ok() && seam_w.stop() {
                    break;
                }
                match msg {
                    Ok(WriterMsg::AppendWithMls { env, mls, accepted, welcomes, ack }) => {
                        let commit = log_tail::Commit { env, mls, accepted, welcomes };
                        let ok = log.push(&mut ws, &state_w, log_tail::Entry::Commit(Box::new(commit)))
                            && log.settle(&mut ws, &state_w, &failed_flag);
                        last_sync = Instant::now();
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::Append(env, local)) => {
                        if !ws.dirty {
                            last_sync = Instant::now();
                        }
                        let written = log.push(&mut ws, &state_w, log_tail::Entry::Event(Box::new(env), local));
                        if written && last_sync.elapsed() >= GROUP_COMMIT {
                            log.settle(&mut ws, &state_w, &failed_flag);
                            last_sync = Instant::now();
                        }
                    }
                    Ok(WriterMsg::Prefs(p)) => {
                        if let Err(e) = ws.set_prefs(p) {
                            fail(&failed_flag, "prefs write", &e);
                        }
                    }
                    Ok(WriterMsg::Rename(name)) => {
                        if let Err(e) = ws.set_display_name(&name) {
                            fail(&failed_flag, "manifest rename", &e);
                        }
                    }
                    Ok(WriterMsg::Logo(logo)) => {
                        if let Err(e) = ws.set_logo(logo) {
                            fail(&failed_flag, "logo write", &e);
                        }
                    }
                    Ok(WriterMsg::Avatar(stem, avatar)) => {
                        if let Err(e) = ws.set_avatar(&stem, avatar) {
                            fail(&failed_flag, "avatar write", &e);
                        }
                    }
                    Ok(WriterMsg::ReadFrom(from_seq, to_seq, reply)) => {
                        // only what cannot be cut off again
                        let read = ws.read_log_range(from_seq, to_seq.min(ws.synced_through()));
                        match &read {
                            Ok(_) => {
                                if let ReadFailLine::Ended { repeated, lasted_s } =
                                    read_failures.succeeded(Instant::now(), (from_seq, to_seq))
                                {
                                    tracing::info!(repeated, lasted_s, "outbox log read recovered");
                                }
                            }
                            Err(e) => match read_failures.failed(Instant::now(), (from_seq, to_seq)) {
                                ReadFailLine::First => {
                                    tracing::warn!(error = %e, from_seq, "outbox log read failed");
                                }
                                ReadFailLine::Still { repeated, window_s } => {
                                    tracing::warn!(error = %e, from_seq, repeated, window_s, "outbox log read failed");
                                }
                                ReadFailLine::Quiet | ReadFailLine::Ended { .. } => {}
                            },
                        }
                        unreadable_flag.store(read_failures.open.is_some(), Ordering::Relaxed);
                        let _ = reply.send(read);
                    }
                    Ok(WriterMsg::SaveTransport(state)) => {
                        // a stale cursor update from a supervisor task winding
                        // down after the clean-close merge — dropping it protects
                        // the merged crypto (the workspace is closing anyway)
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge transport.state save");
                        } else {
                            log.keep_cursors(state);
                            log.settle(&mut ws, &state_w, &failed_flag);
                        }
                    }
                    Ok(WriterMsg::SaveAccepted(accepted)) => {
                        // same posture as SaveTransport
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge accept-window save");
                        } else {
                            // never a window before the messages it claims
                            log.keep_merge(log_tail::Merge { accepted: Some(accepted), ..Default::default() });
                            if seam_w.kill_before_state.load(Ordering::SeqCst) {
                                log.settle_log(&mut ws, &state_w);
                                break;
                            }
                            log.settle(&mut ws, &state_w, &failed_flag);
                        }
                    }
                    Ok(WriterMsg::SaveWalletSeat(seat)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge wallet seat save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.wallet_status = seat.status;
                            ts.wallet_view = seat.view;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "wallet seat write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveSeatStop(anchor_final, held_at)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge seat stop save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.anchor_final = anchor_final;
                            ts.stop_held_at = held_at;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "seat stop write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveFinalReached(height, id)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge final reached save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.final_reached = height;
                            ts.final_reached_id = id;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "final reached write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveLinkCoordinator(key)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge link coordinator save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.link_coordinator = key;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "link coordinator write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveWalletAnnounced(address)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge wallet announced save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.wallet_announced = address;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "wallet announced write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveVaultStatus(status)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge vault status save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            ts.vault_status = *status;
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "vault status write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveVaultAnswers(ops)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge vault answers save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            if molt_core::vault::apply_answer_ops(&mut ts, &ops) {
                                if let Err(e) = ws.write_transport_state(&ts) {
                                    fail(&failed_flag, "vault answers write", &e);
                                }
                            }
                        }
                    }
                    Ok(WriterMsg::SaveBoardWakes(keys)) => {
                        let written = ws.write_board_wakes(&keys);
                        wakes_flag.store(written.is_err(), Ordering::SeqCst);
                        if let Err(e) = written {
                            fail(&failed_flag, "board_wakes.json write", &e);
                        }
                    }
                    Ok(WriterMsg::SaveBoardDraft(draft)) => {
                        if let Err(e) = ws.write_board_draft(&draft) {
                            tracing::warn!(error = %e, "board_draft=unwritten");
                        }
                    }
                    Ok(WriterMsg::SaveWikiDraft(draft)) => {
                        if let Err(e) = ws.write_wiki_draft(&draft) {
                            tracing::warn!(error = %e, "wiki_draft=unwritten");
                        }
                    }
                    Ok(WriterMsg::SaveFetchJob(job)) => {
                        if crypto_sealed {
                            tracing::debug!("ignoring a post-merge fetch job save");
                        } else {
                            let mut ts = ws.read_transport_state();
                            match ts.file_jobs.fetch.iter_mut().find(|j| j.series == job.series) {
                                Some(slot) => *slot = *job,
                                None => ts.file_jobs.fetch.push(*job),
                            }
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "fetch job write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::SaveMirrorJob(series, job)) => {
                        if !crypto_sealed {
                            let mut ts = ws.read_transport_state();
                            ts.mirror.jobs.insert(series, *job);
                            if let Err(e) = ws.write_transport_state(&ts) {
                                fail(&failed_flag, "mirror job write", &e);
                            }
                        }
                    }
                    Ok(WriterMsg::RemoveMirrorJob(series)) => {
                        if !crypto_sealed {
                            let mut ts = ws.read_transport_state();
                            if ts.mirror.jobs.remove(&series).is_some() {
                                if let Err(e) = ws.write_transport_state(&ts) {
                                    fail(&failed_flag, "mirror job write", &e);
                                }
                            }
                        }
                    }
                    Ok(WriterMsg::RemoveFetchJob(series)) => {
                        if !crypto_sealed {
                            let mut ts = ws.read_transport_state();
                            let before = ts.file_jobs.fetch.len();
                            ts.file_jobs.fetch.retain(|j| j.series != series);
                            if before != ts.file_jobs.fetch.len() {
                                if let Err(e) = ws.write_transport_state(&ts) {
                                    fail(&failed_flag, "fetch job write", &e);
                                }
                            }
                        }
                    }
                    Ok(WriterMsg::MergeCrypto { mls, accepted, smp_queues, mesh, own_marks, seal, ack }) => {
                        log.keep_merge(log_tail::Merge { mls, accepted, smp_queues, mesh, own_marks });
                        // only the CLEAN-CLOSE merge seals — a live mesh-extension
                        // merge is followed by a rebuilt supervisor that keeps
                        // saving its cursors. A failed one waits for the close.
                        crypto_sealed |= seal;
                        if ack.is_some() {
                            log.hurry();
                        }
                        if seam_w.kill_before_state.load(Ordering::SeqCst) {
                            log.settle_log(&mut ws, &state_w);
                            break;
                        }
                        let ok = log.settle(&mut ws, &state_w, &failed_flag) && !log.owes_state();
                        if let Some(ack) = ack {
                            let _ = ack.send(ok);
                        }
                    }
                    Ok(WriterMsg::LoadTransport(reply)) => {
                        let mut ts = ws.read_transport_state();
                        log.overlay(&mut ts);
                        let _ = reply.send(ts);
                    }
                    Ok(WriterMsg::ReserveOwn { marks, ack }) => {
                        if crypto_sealed {
                            let _ = ack.send(false);
                            continue;
                        }
                        let mut ts = ws.read_transport_state();
                        for (epoch, mark) in &marks {
                            let m = ts.own_marks.entry(*epoch).or_insert(0);
                            *m = (*m).max(*mark);
                        }
                        // the sender's own marks stay; older ones go first
                        while ts.own_marks.len() > OWN_MARK_EPOCHS {
                            let Some(&oldest) = ts.own_marks.keys().find(|e| !marks.contains_key(e)) else { break };
                            ts.own_marks.remove(&oldest);
                        }
                        let ok = match ws.write_transport_state(&ts) {
                            Ok(()) => log.settle(&mut ws, &state_w, &failed_flag),
                            Err(e) => {
                                fail(&failed_flag, "own generation marks write", &e);
                                false
                            }
                        };
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::SetRekeyWelcomes { welcomes, ack }) => {
                        if !log.settle(&mut ws, &state_w, &failed_flag) && log.amend_welcomes(&welcomes) {
                            let _ = ack.send(false);
                            continue;
                        }
                        let mut ts = ws.read_transport_state();
                        ts.rekey_welcomes = welcomes;
                        let ok = match ws.write_transport_state(&ts) {
                            Ok(()) => log.settle(&mut ws, &state_w, &failed_flag),
                            Err(e) => {
                                fail(&failed_flag, "owed welcome write", &e);
                                false
                            }
                        };
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::Flush(ack)) => {
                        log.hurry();
                        let ok = log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::PinForExport(reply)) => {
                        log.hurry();
                        log.settle(&mut ws, &state_w, &failed_flag);
                        let flushed = !log.owes(&ws);
                        let _ = reply.send(ExportPin::open(ws.dir(), flushed));
                    }
                    Ok(WriterMsg::Compact { snapshot, holding_peers, clock, ack }) => {
                        // the floor reads the cursors on disk
                        if !log.settle(&mut ws, &state_w, &failed_flag) || log.owes_state() {
                            let _ = ack.send(CompactionOutcome::default());
                            continue;
                        }
                        let outcome = match compact_once(&mut ws, &snapshot, &holding_peers, clock) {
                            Ok(o) => o,
                            Err(e) => {
                                // compaction is hygiene, never correctness: a
                                // failed round leaves the log exactly as it
                                // was and the next one retries — so it is a
                                // warning, never the fatal storage flag
                                tracing::warn!(error = %e, "log compaction failed - next round retries");
                                CompactionOutcome::default()
                            }
                        };
                        log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(outcome);
                    }
                    Ok(WriterMsg::PersistChain { blob, blocks, ack }) => {
                        // WP4b: raise the manifest version BEFORE writing a
                        // pruned chain.state (total-review fix). Bumping
                        // first is strictly safe — a crash in between only
                        // OVER-describes (an old binary refuses a still-full
                        // workspace: availability loss). The reverse order
                        // left a window where a pruned chain.state sat under
                        // the old version, and an old binary would run
                        // chainless on it (a governance fork).
                        // The engine retries this whole write. The shared failure flag is permanent.
                        let mut ok = true;
                        if blob.is_some() {
                            if let Err(e) = ws.bump_pruned_version() {
                                tracing::error!(error = %e, "storage writer: manifest version bump failed");
                                ok = false;
                            }
                        }
                        // the same order for the v2 identity's wall
                        if let Some(wall) = chain_wall(blob.as_ref(), &blocks) {
                            if let Err(e) = ws.raise_version(wall) {
                                tracing::error!(error = %e, "storage writer: manifest version bump failed");
                                ok = false;
                            }
                        }
                        if let Err(e) = ws.write_chain(blob.as_ref(), &blocks) {
                            tracing::error!(error = %e, "storage writer: chain.state write failed");
                            ok = false;
                        }
                        ok &= log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::PersistChainLock { bytes, ack }) => {
                        let wrote = ws.write_chain_lock(&bytes).and_then(|()| ws.bump_lock_version());
                        if let Err(e) = &wrote {
                            tracing::error!(error = %e, "chain_lock=unwritten");
                        }
                        let _ = ack.send(wrote.is_ok());
                    }
                    Ok(WriterMsg::PersistBranch { bytes, ack }) => {
                        let wrote = ws.write_branch_state(&bytes);
                        if let Err(e) = &wrote {
                            tracing::error!(error = %e, "branch=unwritten");
                        }
                        let _ = ack.send(wrote.is_ok());
                    }
                    Ok(WriterMsg::PersistWalletKeys { record, ack }) => {
                        let wrote = ws.append_wallet_keys(&record);
                        if let Err(e) = &wrote {
                            tracing::error!(error = %e, "wallet_keys=unwritten");
                        }
                        let _ = ack.send(log.settle(&mut ws, &state_w, &failed_flag) && wrote.is_ok());
                    }
                    Ok(WriterMsg::PruneWalletKeys { keep, ack }) => {
                        let wrote = ws.prune_wallet_keys(&keep);
                        if let Err(e) = &wrote {
                            tracing::error!(error = %e, "wallet_keys=unpruned");
                        }
                        let _ = ack.send(log.settle(&mut ws, &state_w, &failed_flag) && wrote.is_ok());
                    }
                    Ok(WriterMsg::DropWalletKeys { drop, ack }) => {
                        let wrote = ws.drop_wallet_keys(&drop);
                        if let Err(e) = &wrote {
                            tracing::error!(error = %e, "wallet_keys=unpruned");
                        }
                        let _ = ack.send(log.settle(&mut ws, &state_w, &failed_flag) && wrote.is_ok());
                    }
                    Ok(WriterMsg::SetAsideWalletKeys(reply)) => {
                        let _ = reply.send(ws.set_aside_wallet_keys());
                    }
                    Ok(WriterMsg::SaveWalletScan(bytes)) => {
                        if let Err(e) = ws.write_wallet_scan(&bytes) {
                            tracing::warn!(error = %e, "wallet_scan=unwritten");
                        }
                    }
                    Ok(WriterMsg::PersistWikiBase { bytes, ack }) => {
                        let wrote = match &bytes {
                            Some(b) => ws.write_wiki_base(b),
                            None => ws.remove_wiki_base(),
                        };
                        let mut ok = true;
                        if let Err(e) = wrote {
                            fail(&failed_flag, "wiki_base.bin write", &e);
                            ok = false;
                        }
                        ok &= log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::LoadWikiBasePiece { index, reply }) => {
                        let piece = ws.read_wiki_base_piece(index).unwrap_or_else(|e| {
                            tracing::warn!(error = %e, index, "wiki base piece unreadable");
                            None
                        });
                        let _ = reply.send(piece);
                    }
                    Ok(WriterMsg::PersistVaultBase { bytes, ack }) => {
                        let wrote = match &bytes {
                            Some(b) => ws.write_vault_base(b),
                            None => ws.remove_vault_base(),
                        };
                        let mut ok = true;
                        if let Err(e) = wrote {
                            fail(&failed_flag, "vault_base.bin write", &e);
                            ok = false;
                        }
                        ok &= log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::LoadVaultBasePiece { index, reply }) => {
                        let piece = ws.read_vault_base_piece(index).unwrap_or_else(|e| {
                            tracing::warn!(error = %e, index, "vault base piece unreadable");
                            None
                        });
                        let _ = reply.send(piece);
                    }
                    Ok(WriterMsg::PersistVaultPayload { secret_id, bytes, ack }) => {
                        let wrote = match &bytes {
                            Some(b) => ws.write_vault_payload(&secret_id, b),
                            None => ws.remove_vault_payload(&secret_id),
                        };
                        let mut ok = true;
                        if let Err(e) = wrote {
                            fail(&failed_flag, "vault payload write", &e);
                            ok = false;
                        }
                        ok &= log.settle(&mut ws, &state_w, &failed_flag);
                        let _ = ack.send(ok);
                    }
                    Ok(WriterMsg::LoadVaultPayloadPiece { secret_id, index, reply }) => {
                        let piece = ws.read_vault_payload_piece(&secret_id, index).unwrap_or_else(|e| {
                            tracing::warn!(error = %e, index, "vault payload piece unreadable");
                            None
                        });
                        let _ = reply.send(piece);
                    }
                    Ok(WriterMsg::VaultEpoch(request)) => request.run(&mut ws),
                    Ok(WriterMsg::ExtFiles(request)) => request.run(&mut ws),
                    Ok(WriterMsg::LoadVaultPayload { secret_id, reply }) => {
                        let bytes = ws.read_vault_payload(&secret_id).unwrap_or_else(|e| {
                            tracing::warn!(error = %e, "vault payload unreadable");
                            None
                        });
                        let _ = reply.send(bytes);
                    }
                    Ok(WriterMsg::Snapshot(snap, ack)) => {
                        let before = log.keep_snapshot(snap);
                        if let Some(ack) = ack {
                            log.hurry();
                            log.settle(&mut ws, &state_w, &failed_flag);
                            let ok = log.snapshot_written();
                            if !ok {
                                // the caller takes back what it tells of
                                log.put_back(before);
                            }
                            let _ = ack.send(ok);
                        } else {
                            log.settle(&mut ws, &state_w, &failed_flag);
                        }
                        last_sync = Instant::now();
                    }
                    Ok(WriterMsg::Close(ack)) => {
                        end(&mut ws, &mut log);
                        close_ack = Some(ack);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // what is owed is tried at the top
                        if ws.dirty {
                            log.settle(&mut ws, &state_w, &failed_flag);
                        }
                        last_sync = Instant::now();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        end(&mut ws, &mut log);
                        break;
                    }
                }
            }
            // the LOCK must be released before the closer is acked —
            // otherwise an immediate reopen races the drop and sees Busy
            drop(ws);
            if let Some(ack) = close_ack {
                let _ = ack.send(());
            }
        })
        .expect("spawning the storage writer thread");
    StorageHandle { tx, failed, log: log_state, log_unreadable, wakes_unwritten, seam, transport_gate: Arc::new(tokio::sync::Mutex::new(())), mark_key, blobs }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use molt_core::{ChatMessage, MemberId, MemberIdentity};
    use std::collections::BTreeMap;

    /// The rejoin phrase area tones each word by the BIP-39 list: a list
    /// word, a word still being typed toward one, or neither.
    #[test]
    fn phrase_words_follow_the_bip39_list() {
        assert!(phrase_word_known("abandon"));
        assert!(!phrase_word_known("abandonx"));
        assert!(!phrase_word_known("Abandon"), "the engine parses lowercase only");
        assert!(phrase_word_prefix("aband"));
        assert!(!phrase_word_prefix("xyzq"));
    }

    fn ids() -> Vec<MemberIdentity> {
        vec![
            MemberIdentity {
                member: "founder".into(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "juno".into(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "ee".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "mira".into(),
                identity_pk: "cc".repeat(32),
                nostr_pk: "ff".repeat(32),
                vault_pk: String::new(),
            },
        ]
    }

    /// N1 PIN — `molt-republic-id-v2` binds identity/nostr anchor PAIRS
    /// (sorted by identity_pk): `sha256(tag ‖ name ‖ 0 ‖ m ‖ n ‖ per sorted
    /// pair (0 ‖ identity_pk ‖ 0 ‖ nostr_pk))`. Fixture computed
    /// INDEPENDENTLY (python hashlib) — the pairing lives inside the sorted
    /// unit so a founder cannot permute nostr anchors against identity keys
    /// without changing the id.
    #[test]
    fn republic_id_v2_binds_anchor_pairs() {
        let ids = vec![
            MemberIdentity {
                member: "ada".to_string(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "cc".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "bob".to_string(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: String::new(),
            },
        ];
        let id = republic_id("R", 1, 2, &ids);
        assert_eq!(
            id, "a0414686dbfce13d1967053e6892a9d0dfb4d2fa16ce672cbb407818ec8f91b9",
            "independently computed v2 fixture"
        );
        // permuting the nostr anchors between seats changes the id
        let mut permuted = ids.clone();
        permuted[0].nostr_pk = "dd".repeat(32);
        permuted[1].nostr_pk = "cc".repeat(32);
        assert_ne!(republic_id("R", 1, 2, &permuted), id);
        // roster-order independence survives v2 (pairs are sorted)
        let reversed: Vec<_> = ids.iter().rev().cloned().collect();
        assert_eq!(republic_id("R", 1, 2, &reversed), id);
    }

    /// The republic id must be INJECTIVE over arbitrary field content, not
    /// just over hex. A member supplies its own `nostr_pk`, so a hostile one
    /// can put NULs (and anything else) in it; with v1's separator-only
    /// layout that let a 2-seat roster's preimage equal a 3-seat roster's
    /// with an attacker identity spliced in — and `republic_id` is exactly
    /// what a pruned-chain holder recomputes to reject a forged genesis
    /// (`verify_suffix_chain`). Length prefixes make the splice impossible
    /// regardless of ingest validation.
    #[test]
    fn republic_id_v2_resists_a_spliced_nostr_anchor() {
        let seat = |idpk: &str, npk: &str| MemberIdentity {
            member: "x".to_string(),
            identity_pk: idpk.to_string(),
            nostr_pk: npk.to_string(),
            vault_pk: String::new(),
        };
        // a crafted anchor that CONTINUES the hash stream of the old layout:
        // <64hex> NUL <evil identity> NUL <evil anchor>
        let spliced_anchor = format!("{}\0{}\0{}", "bb".repeat(32), "33".repeat(32), "ee".repeat(32));
        let crafted = vec![
            seat(&"11".repeat(32), &"aa".repeat(32)),
            seat(&"22".repeat(32), &spliced_anchor),
        ];
        let forged_table = vec![
            seat(&"11".repeat(32), &"aa".repeat(32)),
            seat(&"22".repeat(32), &"bb".repeat(32)),
            seat(&"33".repeat(32), &"ee".repeat(32)),
        ];
        assert_ne!(
            republic_id("Club", 2, 2, &crafted),
            republic_id("Club", 2, 2, &forged_table),
            "a spliced anchor must not collide with a larger founding table"
        );
        // the same holds for the boundary between the two fields of ONE pair
        let a = vec![seat("aabb", "ccdd")];
        let b = vec![seat("aa", "bbccdd")];
        assert_ne!(republic_id("Club", 1, 1, &a), republic_id("Club", 1, 1, &b));
        // …and for the name/roster boundary
        assert_ne!(
            republic_id("Club", 1, 1, &[seat("aa", "bb")]),
            republic_id("Clu", 1, 1, &[seat("baa", "bb")]),
        );
    }

    #[test]
    fn republic_id_is_order_independent_and_deterministic() {
        let a = ids();
        let mut rev = a.clone();
        rev.reverse();
        // the load-bearing property: every member computes the SAME id no
        // matter what order its local identity table happens to be in
        assert_eq!(
            republic_id("Chess Club", 2, 3, &a),
            republic_id("Chess Club", 2, 3, &rev),
        );
        // deterministic across calls
        assert_eq!(republic_id("Chess Club", 2, 3, &a), republic_id("Chess Club", 2, 3, &a));
    }

    #[test]
    fn republic_id_changes_with_name_rules_and_keys() {
        let base = republic_id("Chess Club", 2, 3, &ids());
        assert_ne!(base, republic_id("Chess Clubs", 2, 3, &ids()), "name matters");
        assert_ne!(base, republic_id("Chess Club", 3, 3, &ids()), "m matters");
        assert_ne!(base, republic_id("Chess Club", 2, 4, &ids()), "n matters");
        let mut changed = ids();
        changed[0].identity_pk = "dd".repeat(32);
        assert_ne!(base, republic_id("Chess Club", 2, 3, &changed), "a key matters");
    }

    fn founded(seq_ts: u64) -> EventEnvelope {
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: seq_ts,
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

    /// A deterministic non-nil message id for hand-built test envelopes.
    fn test_msg_id(seq: u64) -> molt_core::MessageId {
        let mut b = [0xa5u8; 16];
        b[..8].copy_from_slice(&seq.to_le_bytes());
        molt_core::MessageId(b)
    }

    fn chat(seq: u64, body: &str) -> EventEnvelope {
        EventEnvelope { prev_seq: 0,
            seq,
            ts: 1_000_000 + seq,
            by: "mithra".to_string(),
            body: WorkspaceEvent::Chat(ChatMessage {
                id: test_msg_id(seq),
                from: "mithra".to_string(),
                body: body.to_string(),
                ts: 1_000_000 + seq,
                quote: None,
                quote_id: None,
                channel: molt_core::ChannelRef::Group,
                kind: molt_core::ChatKind::User,
                reactions: BTreeMap::new(),
                read_by: Default::default(),
                deleted_by: None,
                file: None,
                thread_op: None,
                operator: None,
            }),
        }
    }

    fn make_ws(root: &Path, extra_events: u64) -> PathBuf {
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(root, &seed, &founded(42)).expect("create");
        for i in 0..extra_events {
            ws.append(&chat(2 + i, &format!("msg {i}"))).expect("append");
        }
        ws.sync().expect("sync");
        ws.dir().to_path_buf()
    }

    /// S3 (review 2026-08-25): a tail whose every offset reads as a
    /// plausible frame length cost one CRC over that length per offset —
    /// quadratic, hours under the LOCK. The scan is budgeted and answers
    /// "cannot classify" instead.
    #[test]
    fn a_torn_tail_scan_is_budgeted() {
        // every 4-byte word says "length 1 MiB"; the next word (the CRC
        // slot) never matches
        let word = 0x0010_0000u32.to_le_bytes();
        let data: Vec<u8> = word.iter().copied().cycle().take(2 * 1024 * 1024).collect();
        let started = std::time::Instant::now();
        assert!(!has_valid_frame_after(&data, 0));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the scan must give up within its budget"
        );
    }

    /// S5: a planted file with a reserved number (the AAD markers at the
    /// top of `u64`) is ignored — it must neither become the active
    /// segment under a marker's domain nor overflow its successor.
    #[test]
    fn planted_reserved_numbers_are_ignored() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 2);
        std::fs::write(dir.join("log").join(format!("{}.mlog", u64::MAX)), b"").expect("plant");
        std::fs::write(
            dir.join("snapshots").join(format!("{}.msnap", u64::MAX)),
            b"",
        )
        .expect("plant");
        let (ws, loaded) = open_workspace(&dir).expect("opens despite the planted files");
        assert_eq!(loaded.tail.len(), 3);
        assert!(ws.seg_no < KEYS_SEGMENT);
    }

    /// S2: once the key table exists, a keyless segment BELOW its highest
    /// entry was erased by a drop — a file that reappears must not be
    /// minted a fresh key (the next open would fail on it).
    #[test]
    fn migration_does_not_resurrect_an_erased_segment() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 0);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        rotate_n(&mut ws, 1, 2);
        ws.migrate_to_segment_keys().expect("migrate");
        // simulate the drop's key erasure while the file stays behind
        let mut table = ws.seg_keys.clone().expect("table");
        assert!(table.dek(1).is_some());
        table.forget(1);
        segkeys::write_table(&ws.dir, &ws.key, &ws.id, &table).expect("write");
        ws.seg_keys = Some(table);
        ws.migrate_to_segment_keys().expect("migrate again");
        assert!(
            ws.seg_keys.as_ref().and_then(|t| t.dek(1)).is_none(),
            "an erased segment stays erased"
        );
        assert!(ws.seg_keys.as_ref().and_then(|t| t.dek(2)).is_some());
    }

    /// S4: a migrated log is unreadable for a pre-WP4a binary — the
    /// version gate rises with the migration, not only with the first drop.
    #[test]
    fn migration_raises_the_version_gate() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 1);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        ws.migrate_to_segment_keys().expect("migrate");
        drop(ws);
        assert_eq!(
            read_manifest(&dir).expect("manifest").version,
            molt_core::STORAGE_VERSION_PRUNED
        );
    }

    /// S8: a leftover tmp file keeps its own mode (`mode` applies at
    /// creation only) — the writer starts fresh every time.
    #[cfg(unix)]
    #[test]
    fn write_atomic_never_reuses_a_leftover_tmp_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("ws");
        std::fs::create_dir_all(dir.join("tmp")).expect("tmp dir");
        let leftover = dir.join("tmp").join("keys_workspace.key");
        std::fs::write(&leftover, b"old").expect("leftover");
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        write_atomic(&dir, "keys/workspace.key", b"new", true).expect("write");
        let mode = std::fs::metadata(dir.join("keys/workspace.key"))
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// S7: the DEK never reaches Debug output.
    #[test]
    fn a_segment_key_debugs_without_its_dek() {
        let key = segkeys::SegmentKey { no: 7, first_seq: 1, dek: [0xabu8; 32], realigned: false };
        let shown = format!("{key:?}");
        assert!(shown.contains("no: 7"));
        assert!(!shown.contains("ab, ab") && !shown.contains("171"), "{shown}");
    }

    /// A compacted workspace — segments under their own keys, segment 1
    /// DROPPED, the genesis living only in the snapshot — exports and
    /// imports (review 2026-08-26: the import decrypted frame 1 under the
    /// workspace key and required the segment, so every backup of a
    /// compacted republic was unrestorable).
    #[test]
    fn a_compacted_workspace_exports_and_imports() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().to_path_buf();
        let dir = make_ws(&root, 0);
        {
            let (mut ws, _) = open_workspace(&dir).expect("open");
            rotate_n(&mut ws, 2, 2);
            ws.migrate_to_segment_keys().expect("migrate");
            cover_with_snapshot(&mut ws);
            assert!(ws.drop_segments_below(u64::MAX).expect("drop") >= 1);
            assert!(!dir.join("log").join(segment_name(1)).exists(), "segment 1 is gone");
        }
        let pass = "a passphrase long enough for the export";
        let mut blob = Vec::new();
        crate::export::export_dir(&root, &dir, &crate::export::ExportKey::passphrase(pass), &mut blob)
            .expect("export");
        let dest_root = tmp.path().join("dest-root");
        std::fs::create_dir_all(&dest_root).expect("dest root");
        let staging = crate::import::import_stage(&dest_root, &blob, pass).expect("stage");
        assert_eq!(staging.genesis.seq, 1, "the genesis comes from the snapshot");
        let imported = staging.commit(&dest_root, false, None).expect("commit");
        let (_ws, loaded) = open_workspace(&imported).expect("the import opens");
        assert!(loaded.snapshot.is_some(), "restored from the snapshot");
    }

    /// The lighter twin: migrated (frame 1 under the segment's DEK) but not
    /// dropped — the import must read the table, not assume the workspace key.
    #[test]
    fn a_migrated_workspace_exports_and_imports() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().to_path_buf();
        let dir = make_ws(&root, 2);
        {
            let (mut ws, _) = open_workspace(&dir).expect("open");
            ws.migrate_to_segment_keys().expect("migrate");
        }
        let pass = "a passphrase long enough for the export";
        let mut blob = Vec::new();
        crate::export::export_dir(&root, &dir, &crate::export::ExportKey::passphrase(pass), &mut blob)
            .expect("export");
        let dest_root = tmp.path().join("dest-root");
        std::fs::create_dir_all(&dest_root).expect("dest root");
        let staging = crate::import::import_stage(&dest_root, &blob, pass).expect("stage");
        let imported = staging.commit(&dest_root, false, None).expect("commit");
        let (_ws, loaded) = open_workspace(&imported).expect("the import opens");
        assert_eq!(loaded.tail.len(), 3);
    }

    /// There is ONE export, and it carries the recovery seed (ADR-0007):
    /// the MCP door and the GUI's file dialog write the same blob, so an
    /// agent's backup restores a seat exactly like the human's. The audit
    /// of 2026-08-26 had made the MCP form a seedless, phrase-sealed
    /// "knowledge archive"; that split is gone.
    #[test]
    fn an_export_carries_the_seed_and_imports_unsealed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().to_path_buf();
        let phrase = generate_seed_phrase().expect("gen");
        let seed = seed_entropy(&phrase).expect("entropy");
        let dir = {
            let mut ws = create_workspace(&root, &seed, &founded(42)).expect("create");
            ws.append(&chat(2, "knowledge")).expect("append");
            ws.sync().expect("sync");
            ws.dir().to_path_buf()
        };
        let pass = "a passphrase long enough for the export";
        let mut blob = Vec::new();
        crate::export::export_dir(&root, &dir, &crate::export::ExportKey::passphrase(pass), &mut blob)
            .expect("export");
        let dest_root = tmp.path().join("dest-root");
        std::fs::create_dir_all(&dest_root).expect("dest root");
        let staging = crate::import::import_stage(&dest_root, &blob, pass).expect("stage");
        assert!(staging.seed_entropy().is_some(), "the seed rides along");
        assert_eq!(staging.at_rest, molt_core::SEALED_DEVICE);
        let imported = staging.commit(&dest_root, false, None).expect("import");
        assert!(
            !is_sealed(&read_manifest(&imported).expect("manifest")),
            "the import opens without the phrase"
        );
        let (_ws, loaded) = open_workspace(&imported).expect("open");
        assert_eq!(loaded.tail.len(), 2, "the knowledge is all there");
    }

    /// Append until the active segment has rotated `n` times — the compactor
    /// can only drop WHOLE segments, so every drop test needs a multi-segment
    /// log. Rotation is size-driven in production (8 MiB); driving it
    /// directly keeps the test to a handful of frames.
    fn rotate_n(ws: &mut OpenedWorkspace, n: usize, per_segment: u64) {
        for _ in 0..n {
            for _ in 0..per_segment {
                let seq = ws.next_seq;
                ws.append(&chat(seq, &format!("seg {} msg {seq}", ws.seg_no)))
                    .expect("append");
            }
            ws.rotate().expect("rotate");
        }
        for _ in 0..per_segment {
            let seq = ws.next_seq;
            ws.append(&chat(seq, &format!("tail msg {seq}"))).expect("append");
        }
        ws.sync().expect("sync");
    }

    /// Write a snapshot covering the whole log so far — what the real
    /// compactor always does BEFORE dropping anything (R1). The drop tests
    /// exercise the primitives directly, so they have to do it themselves.
    fn cover_with_snapshot(ws: &mut OpenedWorkspace) {
        // a real snapshot carries the genesis-derived facts (the genesis is
        // before it and never replayed) — the empty default would make the
        // compacted workspace look rosterless, which is not what production
        // writes
        let state = molt_core::EngineStateDump {
            name: "Chess Club".to_string(),
            member: "mithra".to_string(),
            rule_m: 2,
            roster: vec!["mithra".to_string(), "anahita".to_string()],
            founded_ts: 42,
            ..molt_core::EngineStateDump::default()
        };
        let snap = WorkspaceSnapshot {
            version: molt_core::STORAGE_VERSION,
            at_seq: ws.next_seq - 1,
            state,
            chain_height: None,
        };
        ws.write_snapshot(&snap).expect("snapshot");
    }

    /// Past the 64 MiB log-frame cap: the issue 22 scale.
    const PAST_FRAME_CAP: usize = 65 * 1024 * 1024;

    /// A covering snapshot whose agenda pads it to `pad` bytes and more.
    fn padded_snapshot(at_seq: u64, pad: usize) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            version: molt_core::STORAGE_VERSION,
            at_seq,
            state: molt_core::EngineStateDump {
                name: "Chess Club".to_string(),
                member: "mithra".to_string(),
                rule_m: 2,
                roster: vec!["mithra".to_string(), "anahita".to_string()],
                founded_ts: 42,
                agenda: "x".repeat(pad),
                ..molt_core::EngineStateDump::default()
            },
            chain_height: None,
        }
    }

    /// Issue 22: two kept snapshots past the log-frame cap, the log
    /// compacted below them. Every byte is on disk; the open must load it.
    #[test]
    fn a_compacted_workspace_opens_from_snapshots_past_the_log_frame_cap() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        ws.write_snapshot(&padded_snapshot(ws.next_seq - 1, PAST_FRAME_CAP)).expect("older snapshot");
        rotate_n(&mut ws, 1, 3);
        let at = ws.next_seq - 1;
        ws.write_snapshot(&padded_snapshot(at, PAST_FRAME_CAP)).expect("newer snapshot");
        assert!(ws.drop_segments_below(at).expect("drop") > 0, "the log is compacted");
        drop(ws);
        let snaps = list_sorted(&dir.join("snapshots"), ".msnap");
        assert_eq!(snaps.len(), 2, "both snapshots kept");
        for (_, p) in &snaps {
            assert!(fs::metadata(p).expect("meta").len() > READ_CAP_STATE, "past the old cap");
        }

        let (_ws, loaded) = open_workspace(&dir).expect("a compacted workspace with big snapshots opens");
        let snap = loaded.snapshot.expect("the covering snapshot");
        assert_eq!(snap.at_seq, at);
        assert_eq!(snap.state.agenda.len(), PAST_FRAME_CAP);
    }

    /// When size is the only obstacle, the open says so - not "corrupt".
    #[test]
    fn an_open_stopped_only_by_snapshot_size_names_the_size() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        cover_with_snapshot(&mut ws);
        assert!(ws.drop_segments_below(4).expect("drop") > 0);
        drop(ws);
        let (_, path) = list_sorted(&dir.join("snapshots"), ".msnap").pop().expect("snapshot");
        File::create(&path).expect("plant").set_len(READ_CAP_SNAPSHOT + 1).expect("sparse");

        let err = open_workspace(&dir).err().expect("refused").to_string();
        assert_eq!(
            err,
            format!("snapshot too large: {} bytes, cap {READ_CAP_SNAPSHOT}", READ_CAP_SNAPSHOT + 1)
        );
    }

    /// `chain.state` is read at open as the trust root: past the log-frame
    /// cap it must still read back, or the workspace is locked out.
    #[test]
    fn a_chain_state_past_the_log_frame_cap_reads_back() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let block = molt_core::ChainBlock {
            height: 1,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: 1,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "x", "value": "x".repeat(PAST_FRAME_CAP) }),
            },
            sigs: Vec::new(),
        };
        ws.write_chain(None, &[block]).expect("chain");
        assert!(fs::metadata(ws.dir().join("chain.state")).expect("meta").len() > READ_CAP_STATE);
        let (_, blocks) = ws.read_chain().expect("a big chain.state reads back");
        assert_eq!(blocks.len(), 1);
    }

    /// `transport.state` holds the non-re-derivable `nostr_sk`: past the
    /// log-frame cap it must read back, not fall back to fresh.
    #[test]
    fn a_transport_state_past_the_log_frame_cap_reads_back() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let ts = TransportState { mls: Some(vec![7; PAST_FRAME_CAP / 2]), ..TransportState::default() };
        ws.write_transport_state(&ts).expect("transport state");
        assert!(fs::metadata(ws.dir().join("transport.state")).expect("meta").len() > READ_CAP_STATE);
        let read = read_transport_state_at(ws.dir(), &ws.key, &ws.id).expect("read");
        assert_eq!(read.mls.map(|m| m.len()), Some(PAST_FRAME_CAP / 2));
    }

    /// Writer and reader share one cap: what the writer accepts the reader
    /// loads, and one byte over is refused by both, typed and unwritten.
    #[test]
    fn the_snapshot_writer_accepts_exactly_what_the_reader_loads() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let snap = padded_snapshot(ws.next_seq - 1, 4096);
        ws.write_snapshot(&snap).expect("snapshot");
        let path = ws.dir().join(snapshot_rel(snap.at_seq));
        let len = fs::metadata(&path).expect("meta").len();

        ws.write_snapshot_capped(&snap, len).expect("at the cap");
        let at_cap = fs::read(&path).expect("bytes");
        read_snapshot_capped(&ws.key, &ws.id, snap.at_seq, &path, len).expect("loads at the cap");

        let over = len - 1;
        let refused = ws.write_snapshot_capped(&snap, over).expect_err("one byte over");
        assert!(matches!(refused, StorageError::TooLarge { bytes, cap, .. } if bytes == len && cap == over));
        assert_eq!(refused.to_string(), format!("snapshot too large: {len} bytes, cap {over}"));
        assert_eq!(fs::read(&path).expect("bytes"), at_cap, "a refused snapshot is not written");
        let unread = read_snapshot_capped(&ws.key, &ws.id, snap.at_seq, &path, over).expect_err("over");
        assert!(matches!(unread, StorageError::TooLarge { .. }), "{unread}");
        let undecoded = decode_snapshot_capped(&ws.key, &ws.id, snap.at_seq, &at_cap, over).expect_err("over");
        assert!(matches!(undecoded, StorageError::TooLarge { .. }), "{undecoded}");
    }

    /// A refused snapshot never pushes a loadable one out of the kept set.
    #[test]
    fn a_refused_snapshot_prunes_no_loadable_one() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 0, 2);
        ws.write_snapshot(&padded_snapshot(ws.next_seq - 1, 0)).expect("first");
        rotate_n(&mut ws, 0, 2);
        ws.write_snapshot(&padded_snapshot(ws.next_seq - 1, 0)).expect("second");
        let kept = list_sorted(&ws.dir().join("snapshots"), ".msnap");
        rotate_n(&mut ws, 0, 2);
        let refused = ws.write_snapshot_capped(&padded_snapshot(ws.next_seq - 1, 0), 64);
        assert!(matches!(refused, Err(StorageError::TooLarge { .. })));
        assert_eq!(list_sorted(&ws.dir().join("snapshots"), ".msnap"), kept, "both kept");
    }

    /// A compaction round whose snapshot the reader would refuse drops no
    /// history: the log stays complete and the workspace opens.
    #[test]
    fn a_compaction_round_drops_nothing_below_a_refused_snapshot() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3);
        let dir = ws.dir().to_path_buf();
        let segments = list_sorted(&dir.join("log"), ".mlog").len();
        let at = ws.next_seq - 1;
        let refused = compact_once_capped(&mut ws, &padded_snapshot(at, 0), &[], ack_clock(0), 64);
        assert!(matches!(refused, Err(StorageError::TooLarge { .. })));
        assert_eq!(ws.compaction_floor(), 0, "nothing dropped");
        assert_eq!(list_sorted(&dir.join("log"), ".mlog").len(), segments);
        drop(ws);
        let (_ws, loaded) = open_workspace(&dir).expect("opens");
        assert_eq!(loaded.compaction_floor, 0);
        assert_eq!(loaded.tail.first().map(|e| e.seq), Some(1), "the whole log replays");
    }

    /// An export that cannot be imported is issue 22 again: a compacted
    /// workspace with a big snapshot must survive the round trip.
    #[test]
    fn a_compacted_workspace_with_a_big_snapshot_exports_and_imports() {
        const PASS: &str = "correct horse battery";
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("root");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        let id = ws.manifest.workspace.id.clone();
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        let at = ws.next_seq - 1;
        ws.write_snapshot(&padded_snapshot(at, PAST_FRAME_CAP)).expect("snapshot");
        assert!(ws.drop_segments_below(at).expect("drop") > 0);
        drop(ws);

        let mut blob = Vec::new();
        export::export_dir(&root, &dir, &export::ExportKey::passphrase(PASS), &mut blob).expect("export");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).expect("dest");
        let staging = import::import_stage(&dest, &blob, PASS).expect("stage");
        let (sk, _pk) = derive_identity_key(&seed, &id);
        let imported = staging.commit(&dest, false, Some(&sk)).expect("commit");
        let (_ws, loaded) = open_workspace(&imported).expect("the import opens");
        assert_eq!(loaded.snapshot.map(|s| s.state.agenda.len()), Some(PAST_FRAME_CAP));
    }

    /// A workspace dir is owner-only whatever the umask: its plaintext
    /// manifest, prefs, logo and avatars follow the umask inside it.
    #[cfg(unix)]
    #[test]
    fn workspace_dirs_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let dir = ws.dir().to_path_buf();
        assert_eq!(mode(&dir), 0o700, "a created workspace");
        drop(ws);

        // a dir an older build left world-traversable heals at open
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod");
        let (ws, _) = open_workspace(&dir).expect("open");
        assert_eq!(mode(&dir), 0o700, "an opened workspace");
        drop(ws);

        let stub = write_restored_stub(tmp.path(), &"ab".repeat(32), 1, b"blob").expect("stub");
        assert_eq!(mode(&stub), 0o700, "a restored stub");
    }

    /// **WP4a F6 migration.** Putting every segment under its own data key is
    /// invisible to the log: the same events replay, at the same seqs, and the
    /// workspace reopens exactly as before. It is also idempotent — running it
    /// twice changes nothing.
    #[test]
    fn migrating_to_segment_keys_keeps_the_log_replaying_identically() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        let before: Vec<EventEnvelope> = ws.read_log_from(1).expect("read");
        assert_eq!(before.len(), 10, "genesis + 3 segments à 3 messages");

        ws.migrate_to_segment_keys().expect("migrate");
        ws.migrate_to_segment_keys().expect("migrate again (idempotent)");
        assert_eq!(ws.read_log_from(1).expect("read"), before, "the live handle still reads it");
        drop(ws);

        let (ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_log_from(1).expect("read"), before, "and so does a fresh open");
        assert_eq!(loaded.compaction_floor, 0, "migration alone drops nothing");
        assert_eq!(ws.next_seq, 11, "the append position is unchanged");
        // the segments really are under their own keys now: the workspace key
        // no longer opens a frame
        let (no, path) = list_sorted(&dir.join("log"), ".mlog").remove(0);
        let data = fs::read(&path).expect("segment bytes");
        let (frames, _) = split_frames(&data);
        assert!(
            decrypt_frame(&ws.key, &ws.id, no, 1, frames[0].nonce, frames[0].ciphertext).is_err(),
            "a migrated segment is no longer readable with the workspace key"
        );
    }

    #[test]
    fn a_lasting_read_failure_logs_once_then_a_periodic_count_then_its_end() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut f = ReadFailures::default();
        let (bad, below) = ((40, 90), (1, 30));
        assert_eq!(f.succeeded(t0, bad), ReadFailLine::Quiet, "no episode, nothing to say");
        assert_eq!(f.failed(t0, bad), ReadFailLine::First);
        for i in 1..=100 {
            assert_eq!(f.failed(t0 + Duration::from_millis(i), bad), ReadFailLine::Quiet);
        }
        assert_eq!(f.succeeded(t0 + s(1), below), ReadFailLine::Quiet, "a read below the bad frame ends nothing");
        assert!(f.open.is_some(), "the unreadable flag stays up");
        assert_eq!(
            f.failed(t0 + READ_FAIL_REPEAT, bad),
            ReadFailLine::Still { repeated: 101, window_s: READ_FAIL_REPEAT.as_secs() }
        );
        assert_eq!(f.failed(t0 + READ_FAIL_REPEAT + s(5), bad), ReadFailLine::Quiet);
        let end = t0 + READ_FAIL_REPEAT + s(5) + READ_FAIL_QUIET;
        assert_eq!(
            f.succeeded(end, below),
            ReadFailLine::Ended { repeated: 1, lasted_s: READ_FAIL_REPEAT.as_secs() + 5 }
        );
        assert_eq!(f.succeeded(end + s(1), below), ReadFailLine::Quiet);
        assert!(f.open.is_none(), "the unreadable flag clears");
        // the retry of the failed range itself ends an episode at once
        assert_eq!(f.failed(end + s(2), bad), ReadFailLine::First);
        assert_eq!(f.succeeded(end + s(3), (40, 200)), ReadFailLine::Ended { repeated: 0, lasted_s: 0 });
        assert!(f.open.is_none(), "a quiet node is not left flagged");
        assert_eq!(f.failed(end + s(4), bad), ReadFailLine::First, "a new episode speaks at once");
    }

    /// A migration killed after its key table landed but before the active
    /// segment was rewritten leaves that segment MIXED once the next run
    /// appends under the new DEK. Finishing the migration must keep those
    /// frames, or every later frame reads at a shifted seq.
    #[test]
    fn finishing_a_killed_migration_keeps_the_frames_appended_under_the_new_key() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        let dir = ws.dir().to_path_buf();
        // step 1 of the migration only: segment 1 holds seqs 1..=4, 2 starts at 5
        let mut table = segkeys::SegmentKeyTable::new();
        for (no, first_seq) in [(1, 1), (2, 5)] {
            table.put(segkeys::SegmentKey {
                no,
                first_seq,
                dek: segkeys::SegmentKeyTable::fresh_dek().expect("dek"),
                realigned: false,
            });
        }
        segkeys::write_table(&dir, &ws.key, &ws.id, &table).expect("table");
        drop(ws);

        let (mut ws, _) = open_workspace(&dir).expect("a half-migrated log opens");
        for _ in 0..3 {
            let seq = ws.next_seq;
            ws.append(&chat(seq, &format!("after the kill {seq}"))).expect("append");
        }
        let before = ws.read_log_from(1).expect("the mixed segment reads");
        assert_eq!(before.len(), 10);

        ws.migrate_to_segment_keys().expect("finish the migration");
        assert_eq!(ws.read_log_from(1).expect("read after migrating"), before);
        let seq = ws.next_seq;
        ws.append(&chat(seq, "after the migration")).expect("append");
        assert_eq!(ws.read_log_from(seq).expect("read the new tail").len(), 1);
        drop(ws);
        let (ws, _) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_log_from(1).expect("read").len(), 11);
    }

    /// The log the pre-fix migration left (§24): segment 2 holds seqs 5, 6;
    /// 7 and 8 were dropped; 9..=11 were appended after it at positions
    /// 7..=9. Returns the workspace dir and segment 2's damaged bytes.
    fn shifted_log(root: &Path, extra: Option<Vec<u8>>) -> (PathBuf, Vec<u8>) {
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(root, &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        ws.migrate_to_segment_keys().expect("migrate");
        ws.append(&chat(8, "msg 8")).expect("append");
        ws.sync().expect("sync");
        let dir = ws.dir().to_path_buf();
        let (key, id) = (*ws.key, ws.id);
        let dek = ws.seg_keys.as_ref().and_then(|t| t.dek(2)).expect("segment 2 key");
        drop(ws);
        let path = dir.join("log").join(segment_name(2));
        let data = fs::read(&path).expect("segment 2");
        let (frames, _) = split_frames(&data);
        let mut damaged = data[..frames[1].end].to_vec();
        for (i, seq) in (9..=11u64).enumerate() {
            let plain = serde_json::to_vec(&chat(seq, &format!("msg {seq}"))).expect("encode");
            damaged.extend_from_slice(&encode_frame(&dek, &id, 2, seq, &plain).expect("frame"));
            if i == 0 {
                if let Some(junk) = &extra {
                    damaged.extend_from_slice(&encode_frame(&key, &id, 2, 99, junk).expect("junk"));
                }
            }
        }
        fs::write(&path, &damaged).expect("write the damage");
        (dir, damaged)
    }

    /// §24: a log shifted by the killed migration is re-aligned at open by
    /// each frame's own seq; the original stays beside it, and a second open
    /// finds nothing to do.
    #[test]
    fn a_log_shifted_by_the_killed_migration_is_realigned_at_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, damaged) = shifted_log(tmp.path(), None);
        let (mut ws, loaded) = open_workspace(&dir).expect("the shifted log opens");
        let seqs: Vec<u64> = loaded.tail.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 9, 10, 11]);
        assert!(loaded.tail.iter().filter(|e| e.seq >= 9).all(|e| matches!(&e.body, WorkspaceEvent::Chat(m) if m.body == format!("msg {}", e.seq))), "{:?}", loaded.tail);
        assert_eq!(ws.next_seq, 12);
        let kept = dir.join("log").join(format!("{REALIGN_KEPT}-000002"));
        assert_eq!(fs::read(&kept).expect("the damaged original is kept"), damaged);
        ws.append(&chat(12, "after the repair")).expect("append");
        assert_eq!(ws.read_log_range(5, 12).expect("read").iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5, 6, 9, 10, 11, 12]);
        drop(ws);

        let before = dir_bytes(&dir.join("log"));
        let (_ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(loaded.tail.last().map(|e| e.seq), Some(12));
        assert_eq!(dir_bytes(&dir.join("log")), before, "a log that reads fine is not touched");
    }

    /// §24: a frame that authenticates nowhere leaves the log exactly as it
    /// was, with the count it could not place.
    #[test]
    fn a_log_with_an_unplaceable_frame_is_left_as_it_was() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, _) = shifted_log(tmp.path(), Some(b"not an envelope".to_vec()));
        let before = dir_bytes(&dir.join("log"));
        let table = segkeys::read_table(&dir, &workspace_key_of(&dir), &id_of(&dir)).expect("table").expect("some");
        let out = realign_shifted_log(&dir, &workspace_key_of(&dir), &id_of(&dir), &table, 2).expect("plan");
        assert_eq!((out.frames, out.moved, out.unplaced, out.after, out.done), (6, 3, 1, 0, false));
        assert!(open_workspace(&dir).is_err(), "still refused");
        assert_eq!(dir_bytes(&dir.join("log")), before, "nothing written");
    }

    /// §24: killed after the key table landed and before the segment swap,
    /// the next open re-runs the re-alignment from the damaged segment.
    #[test]
    fn a_realignment_killed_before_the_swap_finishes_at_the_next_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, _) = shifted_log(tmp.path(), None);
        REALIGN_STOP_AFTER_TABLE.with(|s| s.set(true));
        assert!(open_workspace(&dir).is_err(), "killed mid-repair");
        REALIGN_STOP_AFTER_TABLE.with(|s| s.set(false));
        let (_ws, loaded) = open_workspace(&dir).expect("finished at the next open");
        let seqs: Vec<u64> = loaded.tail.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 9, 10, 11]);
    }

    /// §24: bit rot in a keyed segment's nonce is no shift: the frame behind
    /// the damaged one opens at its own seq, so the open refuses without a
    /// search.
    #[test]
    fn bit_rot_in_a_keyed_segment_is_refused_without_a_search() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        ws.migrate_to_segment_keys().expect("migrate");
        for seq in 8..=10 {
            ws.append(&chat(seq, &format!("msg {seq}"))).expect("append");
        }
        ws.sync().expect("sync");
        let dir = ws.dir().to_path_buf();
        drop(ws);
        let path = dir.join("log").join(segment_name(2));
        let mut data = fs::read(&path).expect("segment 2");
        let (frames, _) = split_frames(&data);
        // the CRC covers the ciphertext only: rot in the nonce reaches the AEAD
        let rot = frames[1].end + FRAME_HEADER_LEN;
        data[rot] ^= 0x01;
        fs::write(&path, &data).expect("rot");
        let before = dir_bytes(&dir.join("log"));
        let table = segkeys::read_table(&dir, &workspace_key_of(&dir), &id_of(&dir)).expect("table").expect("some");
        REALIGN_TRIALS.with(|t| t.set(0));
        let out = realign_shifted_log(&dir, &workspace_key_of(&dir), &id_of(&dir), &table, 2).expect("plan");
        assert!(!out.done && out.unplaced == 1 && out.moved == 0, "{out:?}");
        assert!(REALIGN_TRIALS.with(std::cell::Cell::get) < 16, "searched: {} trial decrypts", REALIGN_TRIALS.with(std::cell::Cell::get));
        assert!(open_workspace(&dir).is_err(), "still refused");
        assert_eq!(dir_bytes(&dir.join("log")), before, "nothing written");
    }

    /// §24: a shifted segment with a normal segment behind it is refused
    /// before any frame is searched.
    #[test]
    fn a_shifted_segment_with_one_behind_is_refused_before_the_search() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, _) = shifted_log(tmp.path(), None);
        let (key, id) = (workspace_key_of(&dir), id_of(&dir));
        let mut table = segkeys::read_table(&dir, &key, &id).expect("table").expect("some");
        table.put(segkeys::SegmentKey { no: 3, first_seq: 12, dek: segkeys::SegmentKeyTable::fresh_dek().expect("dek"), realigned: false });
        fs::write(dir.join("log").join(segment_name(3)), b"").expect("segment 3");
        REALIGN_TRIALS.with(|t| t.set(0));
        let out = realign_shifted_log(&dir, &key, &id, &table, 2).expect("plan");
        assert_eq!((out.after, out.done), (1, false), "{out:?}");
        assert_eq!(REALIGN_TRIALS.with(std::cell::Cell::get), 0, "searched before refusing");
    }

    /// §24: a shifted active segment whose last append was also torn is
    /// re-aligned: the open drops the torn fragment first, as always.
    #[test]
    fn a_shifted_log_with_a_torn_tail_is_realigned() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, damaged) = shifted_log(tmp.path(), None);
        let path = dir.join("log").join(segment_name(2));
        let mut torn = damaged.clone();
        torn.extend_from_slice(&damaged[..20]);
        fs::write(&path, &torn).expect("tear");
        let (_ws, loaded) = open_workspace(&dir).expect("opens");
        let seqs: Vec<u64> = loaded.tail.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 9, 10, 11]);
    }

    /// §24 + WP4a: the kept damaged copy goes when compaction drops its
    /// segment, and an orphaned copy is swept like a keyless segment.
    #[test]
    fn a_kept_damaged_segment_goes_with_its_compacted_segment() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (dir, damaged) = shifted_log(tmp.path(), None);
        let kept = dir.join("log").join(format!("{REALIGN_KEPT}-000002"));
        let (mut ws, _) = open_workspace(&dir).expect("realigned");
        assert!(kept.exists());
        ws.rotate().expect("rotate");
        ws.append(&chat(12, "after")).expect("append");
        assert!(ws.drop_segments_below(11).expect("drop") >= 2);
        assert!(!dir.join("log").join(segment_name(2)).exists());
        assert!(!kept.exists(), "the damaged copy outlived its segment");

        fs::write(&kept, &damaged).expect("an orphan from a crash");
        ws.sweep_keyless_segments();
        assert!(!kept.exists(), "the orphaned copy was not swept");
    }

    fn dir_bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(dir)
            .expect("dir")
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), fs::read(e.path()).expect("read")))
            .collect()
    }

    fn workspace_key_of(dir: &Path) -> [u8; 32] {
        open_key_material(dir, &read_manifest(dir).expect("manifest")).expect("key").0
    }

    fn id_of(dir: &Path) -> [u8; 32] {
        open_key_material(dir, &read_manifest(dir).expect("manifest")).expect("key").1
    }

    /// **WP4a §A.4: dropping a segment erases its key first, then unlinks the
    /// file** — and what survives replays from the floor. This is the whole
    /// point of compaction: after it, the dropped content is not merely
    /// unreachable but undecryptable, while the surviving log opens normally
    /// at its own starting seq.
    #[test]
    fn dropping_segments_erases_their_keys_and_the_rest_replays_from_the_floor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        cover_with_snapshot(&mut ws);
        // keep a copy of segment 1's bytes: after the drop they must be
        // undecryptable even if the file itself is recovered
        let seg1_path = dir.join("log").join(segment_name(1));
        let seg1_bytes = fs::read(&seg1_path).expect("segment 1");

        // segment 1 holds seqs 1..=4 (genesis + 3), segment 2 starts at 5
        let dropped = ws.drop_segments_below(4).expect("drop");
        assert_eq!(dropped, 1, "exactly the fully covered segment goes");
        assert_eq!(ws.compaction_floor(), 4);
        assert!(!seg1_path.exists(), "the file is unlinked");
        // …and the ACTIVE segment is never dropped, however high the floor
        assert_eq!(ws.drop_segments_below(u64::MAX).expect("drop the rest"), 1);
        assert!(ws.next_seq > ws.compaction_floor(), "the active segment survives");
        drop(ws);

        let (ws, loaded) = open_workspace(&dir).expect("reopen after compaction");
        assert_eq!(loaded.compaction_floor, 7, "the floor persisted");
        let rest = ws.read_log_from(1).expect("read");
        assert_eq!(
            rest.first().map(|e| e.seq),
            Some(8),
            "the surviving log starts above the floor"
        );
        assert_eq!(ws.next_seq, 11, "the append position is untouched by compaction");

        // the erasure is real: the recovered bytes of segment 1 no longer
        // decrypt under ANY key this workspace still holds
        let (frames, _) = split_frames(&seg1_bytes);
        assert!(
            decrypt_frame(&ws.key, &ws.id, 1, 1, frames[0].nonce, frames[0].ciphertext).is_err(),
            "recovered bytes of a dropped segment stay undecryptable"
        );
    }

    /// A crash between erasing a segment's key (§A.4 step 3a) and unlinking
    /// its file (3b) must be harmless: the orphan is not part of the log, and
    /// the next open sweeps it. The reverse order — unlink first — would leave
    /// a live key for bytes still on the medium, which is why it is not used.
    #[test]
    fn a_keyless_orphan_segment_is_ignored_and_swept_on_the_next_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        cover_with_snapshot(&mut ws);
        let seg1 = dir.join("log").join(segment_name(1));
        let bytes = fs::read(&seg1).expect("segment 1");
        ws.drop_segments_below(4).expect("drop");
        drop(ws);
        // the crash: the file comes back (an interrupted unlink, a restored
        // backup copy) while its key stays erased
        fs::write(&seg1, &bytes).expect("resurrect the file");

        let (ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(loaded.compaction_floor, 4);
        assert!(!seg1.exists(), "the keyless orphan is swept");
        assert_eq!(
            ws.read_log_from(1).expect("read").first().map(|e| e.seq),
            Some(5),
            "and was never part of the replayed log"
        );
    }

    /// **One full compaction round through the real writer** (WP4a §A.4): the
    /// trimmed snapshot lands first, the floor respects the slowest peer that
    /// is still inside its grace (R2), the covered segments go, and the
    /// manifest version rises so an older binary refuses the compacted
    /// workspace instead of reading it as damaged.
    #[test]
    fn a_compaction_round_writes_the_snapshot_then_drops_what_nobody_needs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3); // segments 1..4, seqs 1..=13
        let dir = ws.dir().to_path_buf();
        // two peers: one still around but far behind, one long gone
        let mut ts = TransportState::default();
        ts.outbound.insert(
            "slowpoke".to_string(),
            molt_core::OutboundCursor { log_seq: 5, wire_seq: 1, ..Default::default() },
        );
        ts.outbound.insert(
            "ghost".to_string(),
            molt_core::OutboundCursor { log_seq: 2, wire_seq: 1, ..Default::default() },
        );
        ws.write_transport_state(&ts).expect("transport state");
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);

        // the ghost is past its peer grace and no longer holds the log back;
        // the slow peer does — so the floor is ITS cursor, not the snapshot
        let out = handle.compact_blocking(snapshot_at(at_seq), vec!["slowpoke".to_string()], ack_clock(0));
        assert_eq!(out.floor, 4, "the floor stops at the slow peer's covered segment");
        assert_eq!(out.segments_dropped, 1, "only segment 1 is fully below it");
        handle.close(None);

        let manifest = read_manifest(&dir).expect("manifest");
        assert_eq!(
            manifest.version,
            molt_core::STORAGE_VERSION_PRUNED,
            "a compacted workspace stops older binaries at the gate"
        );
        let (ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(loaded.compaction_floor, 4);
        assert_eq!(
            ws.read_log_from(1).expect("read").first().map(|e| e.seq),
            Some(5),
            "the surviving log starts right above the floor"
        );
        assert_eq!(ws.next_seq, at_seq + 1, "the append position is untouched");
    }

    /// Delivery guarantee §4.9: a proven-acking peer holds the log down to
    /// its ACKED floor, not to the (further-ahead) send cursor — the unacked
    /// tail must stay resendable across the rebuild rewind. An old peer
    /// (never acked) keeps the plain cursor gate.
    #[test]
    fn an_acking_peer_holds_the_log_down_to_its_acked_floor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(43)).expect("create");
        rotate_n(&mut ws, 3, 3); // segments 1..4, seqs 1..=13
        let mut ts = TransportState::default();
        // everything SENT (cursor at the head), but only seqs ≤ 5 CONFIRMED
        ts.outbound.insert(
            "acker".to_string(),
            molt_core::OutboundCursor {
                log_seq: 13,
                wire_seq: 9,
                acked_floor: 5,
                ack_seen: true,
                resend_epoch: 1,
                ..Default::default()
            },
        );
        ws.write_transport_state(&ts).expect("transport state");
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);
        let out = handle.compact_blocking(snapshot_at(at_seq), vec!["acker".to_string()], ack_clock(0));
        assert_eq!(
            out.floor, 4,
            "the ACKED floor gates the round (send cursor 13 would have dropped \
             three segments) — the unacked tail stays resendable"
        );
        assert_eq!(out.segments_dropped, 1, "only the fully-confirmed segment goes");
        handle.close(None);
    }

    const DAY: u64 = 86_400;

    /// A 7-day retention window: holds may stand still for two windows, and
    /// a gap longer than one window is our own absence.
    fn ack_clock(now: u64) -> AckClock {
        AckClock { now, stall_secs: 14 * DAY, absence_secs: 7 * DAY }
    }

    fn snapshot_at(at_seq: u64) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            version: molt_core::STORAGE_VERSION,
            at_seq,
            state: molt_core::EngineStateDump::default(),
            chain_height: None,
        }
    }

    /// F4b: a peer in contact that never acks holds the log only for the
    /// ack-progress grace, counted from the first round that saw it.
    #[test]
    fn a_silent_but_present_peer_stops_pinning_after_the_ack_grace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3); // segments 1..4, seqs 1..=13
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);
        let t0 = 1_000 * DAY;
        let lurker = vec!["lurker".to_string()];
        for now in [t0, t0 + 7 * DAY, t0 + 14 * DAY] {
            let out = handle.compact_blocking(snapshot_at(at_seq), lurker.clone(), ack_clock(now));
            assert_eq!(out, CompactionOutcome::default(), "inside the grace it holds");
        }
        let out = handle.compact_blocking(snapshot_at(at_seq), lurker, ack_clock(t0 + 15 * DAY));
        assert_eq!(out.segments_dropped, 3, "past the grace it no longer holds");
        handle.close(None);
    }

    /// An acking peer whose floor keeps moving holds the log for as long as
    /// it is behind, however long that is.
    #[test]
    fn an_acking_peer_keeps_pinning_past_the_ack_grace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3); // segments 1..4, seqs 1..=13
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);
        let t0 = 1_000 * DAY;
        let acker = vec!["acker".to_string()];
        for (i, floor) in [1u64, 2, 3, 4, 5].into_iter().enumerate() {
            let mut ts = TransportState::default();
            ts.outbound.insert(
                "acker".to_string(),
                molt_core::OutboundCursor { log_seq: 13, acked_floor: floor, ack_seen: true, ..Default::default() },
            );
            handle.save_transport_state(ts);
            let now = t0 + 7 * DAY * u64::try_from(i).expect("small");
            let out = handle.compact_blocking(snapshot_at(at_seq), acker.clone(), ack_clock(now));
            assert!(out.floor <= floor, "the acked floor still gates the round at day {}", 7 * i);
        }
        handle.close(None);
    }

    /// The grace clock lives in `transport.state`: a reopen must not restart
    /// it, or a node that restarts daily would be pinned forever.
    #[test]
    fn the_ack_grace_survives_a_reopen() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3);
        let dir = ws.dir().to_path_buf();
        let at_seq = ws.next_seq - 1;
        let lurker = vec!["lurker".to_string()];
        let t0 = 1_000 * DAY;
        let handle = start_writer(ws);
        for now in [t0, t0 + 7 * DAY] {
            handle.compact_blocking(snapshot_at(at_seq), lurker.clone(), ack_clock(now));
        }
        handle.close(None);

        let (ws, _) = open_workspace(&dir).expect("reopen");
        let handle = start_writer(ws);
        let out = handle.compact_blocking(snapshot_at(at_seq), lurker.clone(), ack_clock(t0 + 14 * DAY));
        assert_eq!(out, CompactionOutcome::default(), "still inside the grace");
        let out = handle.compact_blocking(snapshot_at(at_seq), lurker, ack_clock(t0 + 15 * DAY));
        assert_eq!(out.segments_dropped, 3, "the stall counted from before the reopen");
        handle.close(None);
    }

    /// A gap between two rounds longer than a window is our downtime: the
    /// peer could not ack a node that was not running.
    #[test]
    fn our_own_absence_is_not_charged_to_the_peer() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 3, 3);
        let at_seq = ws.next_seq - 1;
        let lurker = vec!["lurker".to_string()];
        let t0 = 1_000 * DAY;
        let handle = start_writer(ws);
        for now in [t0, t0 + 30 * DAY, t0 + 37 * DAY, t0 + 44 * DAY] {
            let out = handle.compact_blocking(snapshot_at(at_seq), lurker.clone(), ack_clock(now));
            assert_eq!(out, CompactionOutcome::default(), "the 30-day gap is not the peer's stall");
        }
        let out = handle.compact_blocking(snapshot_at(at_seq), lurker, ack_clock(t0 + 45 * DAY));
        assert_eq!(out.segments_dropped, 3, "two observed windows later it is");
        handle.close(None);
    }

    /// A round with no eligible terrain must be a **no-op**, not a partial
    /// migration: a peer sitting at cursor 0 (never delivered anything) holds
    /// the whole log, so nothing is dropped and nothing is rewritten.
    #[test]
    fn a_compaction_round_that_can_drop_nothing_changes_nothing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        let dir = ws.dir().to_path_buf();
        let mut ts = TransportState::default();
        ts.outbound.insert(
            "fresh-peer".to_string(),
            molt_core::OutboundCursor { log_seq: 0, wire_seq: 0, ..Default::default() },
        );
        ws.write_transport_state(&ts).expect("transport state");
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);
        let out = handle.compact_blocking(snapshot_at(at_seq), vec!["fresh-peer".to_string()], ack_clock(0));
        assert_eq!(out, CompactionOutcome::default(), "nothing dropped, no floor");
        handle.close(None);
        assert!(
            !dir.join(segkeys::KEYS_FILE).exists(),
            "a no-op round does not even migrate the log"
        );
        assert_eq!(
            read_manifest(&dir).expect("manifest").version,
            molt_core::STORAGE_VERSION,
            "and leaves older binaries able to open it"
        );
    }

    /// **A compacted log with no snapshot covering what was dropped must not
    /// open.** The dropped history lived only in that snapshot; replaying the
    /// surviving tail alone would present a PARTIAL state as complete — the
    /// one failure mode compaction must never have. (`compact_once` writes the
    /// snapshot first, so this is the guard against a torn/lost one.)
    #[test]
    fn a_compacted_log_without_a_covering_snapshot_refuses_to_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 1, 3);
        let dir = ws.dir().to_path_buf();
        ws.migrate_to_segment_keys().expect("migrate");
        cover_with_snapshot(&mut ws);
        ws.drop_segments_below(4).expect("drop");
        drop(ws);
        // the covering snapshot is lost (torn write, partial restore)
        for (_, path) in list_sorted(&dir.join("snapshots"), ".msnap") {
            fs::remove_file(path).expect("remove snapshot");
        }
        let err = match open_workspace(&dir) {
            Err(e) => e,
            Ok(_) => panic!("a partial state must not open"),
        };
        assert!(
            err.to_string().contains("compacted"),
            "the error names the cause: {err}"
        );
    }

    /// **A peer inside its grace with NO cursor at all must stop the round.**
    /// "We have no record of ever delivering to it" is the opposite of "it has
    /// everything" — treating an absent cursor as satisfied would drop the log
    /// out from under exactly the peers that still need it (a fresh member, or
    /// one whose `transport.state` was lost, which the design elsewhere calls
    /// merely a cause for resends).
    #[test]
    fn a_holding_peer_without_a_cursor_stops_the_round() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        // one peer HAS delivered far along; the other has no cursor at all
        let mut ts = TransportState::default();
        ts.outbound.insert(
            "delivered".to_string(),
            molt_core::OutboundCursor { log_seq: 9, wire_seq: 3, ..Default::default() },
        );
        ws.write_transport_state(&ts).expect("transport state");
        let at_seq = ws.next_seq - 1;
        let handle = start_writer(ws);
        let out = handle.compact_blocking(
            snapshot_at(at_seq),
            vec!["delivered".to_string(), "never-heard-from".to_string()],
            ack_clock(0),
        );
        assert_eq!(out, CompactionOutcome::default(), "the cursorless peer holds everything");
        handle.close(None);
        assert!(
            !dir.join(segkeys::KEYS_FILE).exists(),
            "and the log is not even migrated"
        );
    }

    /// **The Open screen must still know the republic after a compaction.**
    /// `peek_genesis` reads the log's first frame; compaction re-keys that
    /// segment and eventually drops it entirely, which would leave the
    /// workspace list without a roster or charter for exactly the long-lived
    /// workspaces. Both stages are covered: keyed segment, then snapshot.
    #[test]
    fn the_genesis_stays_peekable_across_migration_and_drop() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        rotate_n(&mut ws, 2, 3);
        let dir = ws.dir().to_path_buf();
        let id = ws.manifest.workspace.id.clone();
        let roster_of = |env: &EventEnvelope| match &env.body {
            WorkspaceEvent::Founded { roster, .. } => roster.clone(),
            _ => panic!("not a genesis"),
        };
        let before = peek_genesis(tmp.path(), &dir, &id).expect("peek before");

        // 1) after the migration the frame lives under the segment key
        ws.migrate_to_segment_keys().expect("migrate");
        let after_migrate = peek_genesis(tmp.path(), &dir, &id).expect("peek after migrate");
        assert_eq!(roster_of(&after_migrate), roster_of(&before));

        // 2) after the drop it comes from the snapshot, with the same facts
        cover_with_snapshot(&mut ws);
        assert_eq!(ws.drop_segments_below(4).expect("drop"), 1, "segment 1 goes");
        drop(ws);
        let after_drop = peek_genesis(tmp.path(), &dir, &id).expect("peek after drop");
        assert_eq!(
            roster_of(&after_drop),
            roster_of(&before),
            "the roster survives the loss of the genesis frame"
        );
    }

    /// The table is the log's map: a version from a newer build must stop the
    /// open, never make this build guess which segments it may drop.
    #[test]
    fn a_newer_key_table_refuses_the_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        ws.migrate_to_segment_keys().expect("migrate");
        let dir = ws.dir().to_path_buf();
        let (key, id) = (*ws.key, ws.id);
        let mut table = segkeys::read_table(&dir, &key, &id)
            .expect("read")
            .expect("a migrated workspace has a table");
        table.version = segkeys::KEYS_VERSION + 1;
        segkeys::write_table(&dir, &key, &id, &table).expect("write");
        drop(ws);
        assert!(
            matches!(open_workspace(&dir), Err(StorageError::NewerVersion(_))),
            "a too-new key table stops the open"
        );
    }

    /// **H3: "blocks until durable" now answers whether it IS durable.**
    ///
    /// The blocking persists acked unconditionally — a failed write, or a
    /// writer that was already gone, both reported success. The engine then
    /// broadcast a threshold-signed block, or closed believing its ratchet
    /// snapshot was on disk, with nothing written. The ack carries the
    /// outcome now, and `#[must_use]` is what makes every call site say what
    /// it does with it.
    ///
    /// A gone writer is the case a test can produce without breaking a
    /// filesystem, and it is the honest one to pin: nothing was written, so
    /// nothing may be claimed.
    #[test]
    fn a_gone_writer_reports_failure_instead_of_durability() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let handle = start_writer(created);
        assert!(handle.flush_blocking(), "a live writer really does flush");
        handle.clone().close(None);

        assert!(
            !handle.flush_blocking(),
            "a flush that reached no writer is not a flush"
        );
        assert!(
            !handle.persist_chain_blocking(None, Vec::new()),
            "a chain that reached no writer is not persisted - the caller \
             must not broadcast on the strength of it"
        );
        assert!(
            !handle.persist_crypto_blocking(Some(b"mls".to_vec()), None),
            "…and neither is a ratchet snapshot"
        );
        assert!(
            !handle.append_with_mls_blocking(founded(8), b"mls".to_vec(), None),
            "…nor a commit with its ratchet"
        );
    }

    /// An own commit and the ratchet that merged it are one write: a log
    /// read that returns the commit finds the ratchet on disk.
    #[test]
    fn a_commit_and_its_ratchet_are_one_write() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let mut env = founded(9);
        env.seq = 2;
        assert!(handle.append_with_mls_blocking(env, b"epoch-2".to_vec(), None), "durable");
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        let read = rt.block_on(handle.read_log_from(2)).expect("read");
        assert_eq!(read.len(), 1, "the commit is in the log");
        let ts = peek_transport_state(&dir).unwrap_or_default();
        assert_eq!(ts.mls.as_deref(), Some(&b"epoch-2"[..]), "with its ratchet");
    }

    /// Killed on either side of a save, the disk holds one state: windows
    /// and ratchet both old or both new, and every message they claim.
    #[test]
    fn a_kill_around_the_ratchet_save_leaves_windows_ratchet_and_log_together() {
        let windows = |high: u64| {
            let mut w = molt_core::AcceptedWindow::default();
            assert!(w.accept(high));
            AcceptedWindows::from([("b".to_string(), w)])
        };
        for after_the_write in [false, true] {
            let tmp = tempfile::tempdir().expect("tmp");
            let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
            let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
            let dir = created.dir().to_path_buf();
            let handle = start_writer(created);
            assert!(handle.merge_mls_async(b"old".to_vec(), Some(windows(1))));
            assert!(handle.flush_blocking());
            let seam = handle.__seam();
            seam.kill_before_state.store(!after_the_write, Ordering::SeqCst);
            let mut env = founded(9);
            env.seq = 2;
            assert!(handle.append(env));
            assert!(handle.merge_mls_async(b"new".to_vec(), Some(windows(2))));
            assert_eq!(handle.flush_blocking(), after_the_write, "the writer died where told");
            seam.killed.store(true, Ordering::SeqCst);
            let ts = peek_transport_state(&dir).unwrap_or_default();
            let high = ts.accepted.get("b").map(|w| w.high);
            let want = if after_the_write { (&b"new"[..], Some(2)) } else { (&b"old"[..], Some(1)) };
            assert_eq!((ts.mls.as_deref().unwrap_or_default(), high), want);
            let (_, path) = list_sorted(&dir.join("log"), ".mlog").pop().expect("segment");
            let data = fs::read(path).expect("segment");
            assert_eq!(split_frames(&data).0.len(), 2, "the message is in the log either way");
        }
    }

    fn at_seq(seq: u64) -> EventEnvelope {
        EventEnvelope { seq, ..founded(9) }
    }

    fn window_to(high: u64) -> AcceptedWindows {
        let mut w = molt_core::AcceptedWindow::default();
        assert!(w.accept(high));
        AcceptedWindows::from([("b".to_string(), w)])
    }

    /// The seqs in the log, the stored ratchet and the stored window of "b".
    fn on_disk(dir: &Path, handle: &StorageHandle) -> (Vec<u64>, String, Option<u64>) {
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        let log = rt.block_on(handle.read_log_from(1)).expect("read");
        let ts = peek_transport_state(dir).unwrap_or_default();
        let mls = String::from_utf8(ts.mls.unwrap_or_default()).expect("utf8");
        (log.iter().map(|e| e.seq).collect(), mls, ts.accepted.get("b").map(|w| w.high))
    }

    /// While the disk is full nothing is saved that builds on the messages
    /// it refused; once there is room all of it is there, in order.
    #[test]
    fn a_full_disk_loses_no_message_and_lets_nothing_pass_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seam = handle.__seam();
        assert!(handle.append(at_seq(2)));
        assert!(handle.flush_blocking());
        seam.disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(3));
        handle.append(at_seq(4));
        handle.save_accepted(window_to(3));
        handle.merge_mls_async(b"four".to_vec(), Some(window_to(4)));
        assert!(!handle.flush_blocking());
        assert!(handle.failed(), "the seat says so");
        assert_eq!(on_disk(&dir, &handle), (vec![1, 2], String::new(), None));
        assert!(!handle.append_with_mls_blocking(at_seq(5), b"five".to_vec(), Some(window_to(5))));
        handle.append(at_seq(6));
        assert!(!handle.persist_close_crypto_blocking(b"six".to_vec(), None, None, BTreeMap::new()), "it waits");
        assert_eq!(on_disk(&dir, &handle), (vec![1, 2], String::new(), None));
        assert_eq!(handle.synced_seq(), 2);
        seam.disk_full.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert!(!handle.failed(), "it is over");
        assert_eq!(on_disk(&dir, &handle), (vec![1, 2, 3, 4, 5, 6], "six".to_string(), Some(5)));
        assert_eq!(handle.synced_seq(), 6);
        handle.close(None);
        let (_, loaded) = open_workspace(&dir).expect("opens");
        assert_eq!(loaded.tail.len(), 6);
    }

    /// It comes back by itself: nobody has to ask for a flush.
    #[test]
    fn a_log_that_is_behind_is_tried_again() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let handle = start_writer(created);
        let seam = handle.__seam();
        seam.disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        assert!(!handle.flush_blocking());
        seam.disk_full.store(false, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(20);
        while handle.failed() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!((handle.failed(), handle.synced_seq()), (false, 2));
    }

    /// A page a failed fsync lost is written again, although the next fsync
    /// succeeds.
    #[test]
    fn what_a_failed_fsync_covered_is_written_again() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seam = handle.__seam();
        let (_, path) = list_sorted(&dir.join("log"), ".mlog").pop().expect("segment");
        let synced = fs::metadata(&path).expect("segment").len();
        seam.fsync_fails.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        assert!(!handle.flush_blocking());
        // the lost page reads as zeroes
        let mut data = fs::read(&path).expect("segment");
        let from = usize::try_from(synced).expect("small");
        data[from..].fill(0);
        fs::write(&path, &data).expect("segment");
        seam.fsync_fails.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle).0, [1, 2]);
    }

    /// A close with a full disk ends and leaves an older, whole state.
    #[test]
    fn a_close_with_a_full_disk_leaves_a_state_that_opens() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        handle.__seam().disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        handle.save_accepted(window_to(2));
        let state = handle.clone();
        handle.close(None);
        assert!(state.log_behind());
        let (ws, loaded) = open_workspace(&dir).expect("opens");
        assert_eq!((loaded.tail.len(), ws.next_seq), (1, 2));
        assert!(ws.read_transport_state().accepted.is_empty());
    }

    /// What waited is replaced by what is newer, also when the disk refuses
    /// the first write after it has room again.
    #[test]
    fn an_older_ratchet_never_comes_back_over_a_newer_one() {
        for close in [false, true] {
            let tmp = tempfile::tempdir().expect("tmp");
            let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
            let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
            let dir = created.dir().to_path_buf();
            let handle = start_writer(created);
            let seam = handle.__seam();
            seam.disk_full.store(true, Ordering::SeqCst);
            handle.append(at_seq(2));
            handle.merge_mls_async(b"old".to_vec(), Some(window_to(1)));
            assert!(!handle.flush_blocking());
            seam.state_fails.store(1, Ordering::SeqCst);
            seam.disk_full.store(false, Ordering::SeqCst);
            if close {
                let _ = handle.persist_close_crypto_blocking(b"new".to_vec(), Some(window_to(2)), None, BTreeMap::new());
            } else {
                handle.merge_mls_async(b"new".to_vec(), Some(window_to(2)));
            }
            assert!(handle.flush_blocking());
            assert_eq!(on_disk(&dir, &handle), (vec![1, 2], "new".to_string(), Some(2)), "close={close}");
            handle.close(None);
            let ts = peek_transport_state(&dir).unwrap_or_default();
            assert_eq!(ts.mls.as_deref(), Some(&b"new"[..]), "close={close}");
        }
    }

    /// Welcomes that changed after a commit was stored reach the disk
    /// although a later message still waits.
    #[test]
    fn newer_welcomes_are_not_lost_to_a_stored_commit() {
        let owed = |stamp: u64| {
            vec![molt_core::PendingRekeyWelcome {
                member: "b".to_string(),
                to: "cd".repeat(32),
                from: String::new(),
                height: 4,
                commit: vec![5; 8],
                stamp,
                welcome: vec![6; 8],
                link_relays: Vec::new(),
                founded_ts: 0,
                block_v2: false,
                rekeyed: Vec::new(),
                held: false,
            }]
        };
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seam = handle.__seam();
        seam.disk_full.store(true, Ordering::SeqCst);
        assert!(!handle.append_rekey_blocking(at_seq(2), b"two".to_vec(), None, owed(1)));
        handle.append(at_seq(3));
        assert!(!handle.flush_blocking());
        // room for the commit, not for the message behind it
        seam.still_fit.store(1, Ordering::SeqCst);
        assert!(!handle.flush_blocking());
        let _ = handle.set_rekey_welcomes_blocking(owed(2));
        seam.disk_full.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        let ts = peek_transport_state(&dir).unwrap_or_default();
        assert_eq!(ts.rekey_welcomes, owed(2));
    }

    /// The ratchet of an own commit is stored after the commit's fsync: a
    /// state in the new epoch without the commit could never send it.
    #[test]
    fn no_ratchet_is_stored_before_its_commit_is_synced() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seam = handle.__seam();
        seam.fsync_fails.store(true, Ordering::SeqCst);
        assert!(!handle.append_with_mls_blocking(at_seq(2), b"two".to_vec(), None));
        seam.killed.store(true, Ordering::SeqCst);
        assert!(peek_transport_state(&dir).unwrap_or_default().mls.is_none());
    }

    fn fresh_writer() -> (StorageHandle, Arc<WriterSeam>, PathBuf, tempfile::TempDir) {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seam = handle.__seam();
        (handle, seam, dir, tmp)
    }

    /// A close that could not store a commit's ratchet leaves no commit.
    #[test]
    fn a_close_leaves_no_commit_without_its_ratchet() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.state_fails.store(100, Ordering::SeqCst);
        assert!(!handle.append_with_mls_blocking(at_seq(2), b"two".to_vec(), None));
        handle.close(None);
        let (ws, _) = open_workspace(&dir).expect("opens");
        assert_eq!(ws.next_seq, 2);
    }

    /// A rewrite of the active segment that fails half-way loses no later
    /// message: nothing is appended to the replaced file.
    #[test]
    fn a_half_done_rewrite_takes_no_message_before_the_segment_is_open_again() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 0);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        let next = ws.next_seq;
        ws.seam.reopen_fails.store(true, Ordering::SeqCst);
        assert!(ws.migrate_to_segment_keys().is_err());
        let handle = start_writer(ws);
        handle.append(at_seq(next));
        assert!(handle.flush_blocking());
        assert_eq!(handle.synced_seq(), next);
        handle.close(None);
        let (ws, _) = open_workspace(&dir).expect("opens");
        assert_eq!(ws.next_seq, next + 1);
        assert_eq!(ws.read_log_from(next).expect("read").len(), 1);
    }

    /// Whatever synced the log says so.
    #[test]
    fn every_sync_of_the_log_is_published() {
        let (handle, _seam, _dir, _tmp) = fresh_writer();
        handle.append(at_seq(2));
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(1, 8)])));
        assert_eq!(handle.synced_seq(), 2);
        handle.append(at_seq(3));
        assert!(handle.persist_wiki_base_blocking(None));
        assert_eq!(handle.synced_seq(), 3);
    }

    /// A read shows only what no failed fsync can take back, and costs no
    /// fsync of its own.
    #[test]
    fn a_read_shows_only_what_is_synced() {
        let (handle, seam, _dir, _tmp) = fresh_writer();
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        assert!(handle.flush_blocking());
        let before = seam.fsyncs.load(Ordering::SeqCst);
        let started = Instant::now();
        for seq in 2..=400 {
            handle.append(at_seq(seq));
            let read = rt.block_on(handle.read_log_from(1)).expect("read");
            let shown = read.last().map_or(0, |e| e.seq);
            assert!(shown <= handle.synced_seq(), "{shown}");
        }
        let beats = started.elapsed().as_millis() / GROUP_COMMIT.as_millis() + 2;
        let fsyncs = u128::from(seam.fsyncs.load(Ordering::SeqCst) - before);
        assert!(fsyncs <= beats, "{fsyncs} fsyncs in {beats} beats");
        assert!(handle.flush_blocking());
        assert_eq!(rt.block_on(handle.read_log_from(1)).expect("read").len(), 400);
    }

    /// What an fsync refused is still owed: the bound counts it.
    #[test]
    fn the_backlog_counts_what_no_fsync_covered() {
        let (handle, seam, _dir, _tmp) = fresh_writer();
        seam.disk_full.store(true, Ordering::SeqCst);
        let text = "x".repeat(64 * 1024);
        for seq in 2..302 {
            let id = molt_core::MessageId([1; 16]);
            let body = WorkspaceEvent::Chat(molt_core::ChatMessage::text(id, "a", text.clone(), 9));
            handle.append(EventEnvelope { body, ..at_seq(seq) });
        }
        assert!(!handle.flush_blocking());
        assert!(handle.log_full());
        seam.still_fit.store(60, Ordering::SeqCst);
        assert!(!handle.flush_blocking());
        assert!(handle.log_full(), "a retry that failed made no room");
        seam.disk_full.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert!(!handle.log_full());
    }

    /// Whoever repairs the log also writes what waited for it, and a write
    /// that fails is tried again without a new message.
    #[test]
    fn what_waited_is_written_by_whoever_repairs_the_log() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        handle.save_accepted(window_to(2));
        assert!(!handle.flush_blocking());
        seam.disk_full.store(false, Ordering::SeqCst);
        assert!(handle.pin_for_export().recv().expect("pin").flushed);
        assert_eq!(on_disk(&dir, &handle).2, Some(2));

        seam.state_fails.store(1, Ordering::SeqCst);
        handle.save_accepted(window_to(3));
        let until = Instant::now() + Duration::from_secs(10);
        while peek_transport_state(&dir).unwrap_or_default().accepted.get("b").map(|w| w.high) != Some(3) {
            assert!(Instant::now() < until, "never tried again");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A state the disk refuses is tried once a second, not per message.
    #[test]
    fn a_refused_state_is_not_tried_with_every_message() {
        let (handle, seam, _dir, _tmp) = fresh_writer();
        seam.state_fails.store(1000, Ordering::SeqCst);
        handle.save_accepted(window_to(1));
        for seq in 2..8 {
            handle.append(at_seq(seq));
            std::thread::sleep(GROUP_COMMIT + Duration::from_millis(20));
        }
        let tries = 1000 - seam.state_fails.load(Ordering::SeqCst);
        assert!((1..=2).contains(&tries), "{tries}");
        assert_eq!(handle.synced_seq(), 7);
    }

    /// New content does not end the wait after a refused write; a caller
    /// that waits for the answer does.
    #[test]
    fn a_refused_state_rests_whatever_new_comes_in() {
        let (handle, seam, _dir, _tmp) = fresh_writer();
        seam.state_fails.store(1000, Ordering::SeqCst);
        for high in 1..=20 {
            handle.save_accepted(window_to(high));
            std::thread::sleep(Duration::from_millis(10));
        }
        let tries = 1000 - seam.state_fails.load(Ordering::SeqCst);
        assert!((1..=2).contains(&tries), "{tries}");
        seam.state_fails.store(0, Ordering::SeqCst);
        assert!(handle.persist_crypto_blocking(Some(b"new".to_vec()), None));
    }

    /// A commit whose state is in place stays in the log, though its folder
    /// did not sync; it is shown once that is made good.
    #[test]
    fn a_commit_whose_state_is_in_place_is_not_cut() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.folder_fails.store(1000, Ordering::SeqCst);
        assert!(!handle.append_with_mls_blocking(at_seq(2), b"two".to_vec(), None));
        assert!(!handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle), (vec![1], "two".to_string(), None), "in place, not shown");
        assert_eq!(handle.synced_seq(), 1);
        let (_, path) = list_sorted(&dir.join("log"), ".mlog").pop().expect("segment");
        assert_eq!(split_frames(&fs::read(path).expect("segment")).0.len(), 2, "the commit is there");
        handle.append(at_seq(3));
        seam.folder_fails.store(0, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle).0, [1, 2, 3]);
    }

    /// A message that fails before it is written leaves a log that goes on.
    #[test]
    fn a_message_refused_before_its_write_blocks_nothing() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        assert!(handle.flush_blocking());
        seam.stall.store(true, Ordering::SeqCst);
        seam.refuse_seq.store(3, Ordering::SeqCst);
        for seq in 2..=4 {
            handle.append(at_seq(seq));
        }
        seam.stall.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle).0, [1, 2, 3, 4]);
    }

    fn snapshots(dir: &Path) -> Vec<u64> {
        list_sorted(&dir.join("snapshots"), ".msnap").into_iter().map(|(no, _)| no).collect()
    }

    /// A snapshot tells of merges whose ratchet still waits: it waits too.
    #[test]
    fn a_snapshot_waits_for_the_state_before_it() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.state_fails.store(1000, Ordering::SeqCst);
        handle.merge_mls_async(b"new".to_vec(), None);
        handle.snapshot(snapshot_at(1));
        assert!(handle.flush_blocking());
        assert_eq!(snapshots(&dir), Vec::<u64>::new());
        seam.state_fails.store(0, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert_eq!(snapshots(&dir), [1]);
    }

    /// A snapshot whose caller was told no is not written later; the one
    /// that waited before it is.
    #[test]
    fn a_refused_snapshot_is_not_written_later() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        handle.snapshot(snapshot_at(1));
        assert!(!handle.snapshot_blocking(snapshot_at(2)));
        seam.disk_full.store(false, Ordering::SeqCst);
        assert!(handle.flush_blocking());
        assert_eq!(snapshots(&dir), [1]);
    }

    /// An export and a close say that windows or ratchet are not written.
    #[test]
    fn an_export_and_a_close_tell_of_unwritten_state() {
        let (handle, seam, _dir, _tmp) = fresh_writer();
        seam.state_fails.store(1000, Ordering::SeqCst);
        handle.save_accepted(window_to(1));
        assert!(!handle.pin_for_export().recv().expect("pin").flushed);
        assert!(handle.flush_blocking(), "the log itself is whole");
        assert!(!handle.log_behind());
        handle.clone().close(None);
        assert!(handle.log_behind());
    }

    /// A key table that could not be written leaves the one in use; one that
    /// is in place is used, though its folder did not sync.
    #[test]
    fn a_failed_key_table_write_leaves_the_table_of_the_disk() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 3);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        let keys = |ws: &OpenedWorkspace| {
            let on_disk = segkeys::read_table(&ws.dir, &ws.key, &ws.id).expect("read");
            let nos = |t: Option<&segkeys::SegmentKeyTable>| t.map(|t| t.segments.iter().map(|s| (s.no, s.dek)).collect::<Vec<_>>());
            assert_eq!(nos(ws.seg_keys.as_ref()), nos(on_disk.as_ref()));
            ws.seg_keys.is_some()
        };
        FAIL_SYNC.with(|f| f.set(true));
        assert!(ws.migrate_to_segment_keys().is_err());
        assert!(keys(&ws), "in place");
        ws.migrate_to_segment_keys().expect("again");
        let block = dir.join("tmp").join("log_keys.state");
        fs::create_dir_all(block.join("in the way")).expect("dir");
        assert!(ws.migrate_to_segment_keys().is_err());
        assert!(keys(&ws), "kept");
        fs::remove_dir_all(&block).expect("free");
        ws.rotate().expect("rotate");
        ws.append(&at_seq(ws.next_seq)).expect("append");
        ws.sync().expect("sync");
        let next = ws.next_seq;
        drop(ws);
        let (ws, _) = open_workspace(&dir).expect("opens");
        assert_eq!(ws.next_seq, next);
    }

    /// Puts `rel` out of reach while `f` runs: it is there, but a read fails.
    fn unreadable<R>(dir: &Path, rel: &str, f: impl FnOnce() -> R) -> R {
        let (file, aside) = (dir.join(rel), dir.join("aside"));
        fs::rename(&file, &aside).expect("aside");
        fs::create_dir(&file).expect("in its place");
        let out = f();
        fs::remove_dir(&file).expect("free");
        fs::rename(&aside, &file).expect("back");
        out
    }

    /// A failed write followed by a failed read never starts the state file
    /// afresh.
    #[cfg(unix)]
    #[test]
    fn a_state_file_that_cannot_be_read_is_not_written_over() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        assert!(handle.append(at_seq(2)));
        handle.merge_mls_async(b"two".to_vec(), Some(window_to(2)));
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle).1, "two");
        seam.state_fails.store(1, Ordering::SeqCst);
        handle.save_wallet_announced("4a".to_string());
        assert!(handle.flush_blocking());
        // no read, but a rename over it goes through
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("transport.state");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).expect("chmod");
        handle.save_wallet_announced("4c".to_string());
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle).1, "two");
        assert_eq!(peek_transport_state(&dir).expect("a state").wallet_announced, "4c");
    }

    /// After a write that is in place the handle knows what the file holds.
    #[test]
    fn a_state_in_place_is_the_state_in_use() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (ws, _) = open_workspace(&make_ws(tmp.path(), 0)).expect("open");
        let state = |mls: &[u8]| TransportState { mls: Some(mls.to_vec()), ..TransportState::default() };
        ws.write_transport_state(&state(b"one")).expect("write");
        ws.seam.folder_fails.store(1, Ordering::SeqCst);
        assert!(matches!(ws.write_transport_state(&state(b"two")), Err(StorageError::InPlace(_))));
        let read = unreadable(ws.dir(), "transport.state", || ws.read_transport_state());
        assert_eq!(read.mls.as_deref(), Some(b"two".as_slice()));
        ws.seam.state_fails.store(1, Ordering::SeqCst);
        assert!(ws.write_transport_state(&state(b"three")).is_err());
        let read = unreadable(ws.dir(), "transport.state", || ws.read_transport_state());
        assert_eq!(read, peek_transport_state(ws.dir()).expect("a state"));
    }

    /// What cannot be read now is no reason to open without it.
    #[test]
    fn a_workspace_does_not_open_on_defaults_for_a_file_it_cannot_read() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 0);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        ws.write_transport_state(&TransportState { mls: Some(b"one".to_vec()), ..TransportState::default() }).expect("write");
        ws.set_prefs(WorkspacePrefs { lock_unknown: true, ..WorkspacePrefs::default() }).expect("prefs");
        drop(ws);
        for rel in ["transport.state", "prefs.toml"] {
            let refused = unreadable(&dir, rel, || open_workspace(&dir).err());
            assert!(matches!(refused, Some(StorageError::Io(_))), "{rel}: {refused:?}");
        }
        let (ws, _) = open_workspace(&dir).expect("opens again");
        assert_eq!(ws.read_transport_state().mls.as_deref(), Some(b"one".as_slice()));
        assert!(ws.prefs.lock_unknown);
    }

    /// All of an entry counts, from the moment it is taken to its sync.
    #[test]
    fn the_backlog_counts_an_entry_whole_and_until_its_sync() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (mut ws, _) = open_workspace(&make_ws(tmp.path(), 0)).expect("open");
        let (mut log, state, failed) = (log_tail::LogTail::default(), log_tail::LogState::default(), AtomicBool::new(false));
        let text = "x".repeat(64 * 1024);
        for _ in 0..300 {
            let body = WorkspaceEvent::Chat(molt_core::ChatMessage::text(molt_core::MessageId([1; 16]), "a", text.clone(), 9));
            let env = EventEnvelope { body, ..at_seq(ws.next_seq) };
            assert!(log.push(&mut ws, &state, log_tail::Entry::Event(Box::new(env), None)));
        }
        assert!(state.full.load(Ordering::SeqCst), "written, not synced");
        assert!(log.settle(&mut ws, &state, &failed));
        assert!(!state.full.load(Ordering::SeqCst));
        ws.seam.disk_full.store(true, Ordering::SeqCst);
        let mut w = window_to(1);
        if let Some(w) = w.get_mut("b") {
            w.links = (0..2_000_000).map(|n| (n, n)).collect();
        }
        let commit = log_tail::Commit { env: at_seq(ws.next_seq), mls: Vec::new(), accepted: Some(w), welcomes: None };
        assert!(!log.push(&mut ws, &state, log_tail::Entry::Commit(Box::new(commit))));
        assert!(state.full.load(Ordering::SeqCst), "the windows count");
    }

    /// The final ratchet waits until the close is decided.
    #[test]
    fn the_last_ratchet_waits_for_the_close() {
        let (handle, seam, dir, _tmp) = fresh_writer();
        seam.disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        handle.merge_mls_async(b"old".to_vec(), Some(window_to(1)));
        assert!(!handle.persist_close_crypto_blocking(b"new".to_vec(), Some(window_to(2)), None, BTreeMap::from([(1, 5)])));
        seam.disk_full.store(false, Ordering::SeqCst);
        handle.close(None);
        let ts = peek_transport_state(&dir).unwrap_or_default();
        assert_eq!(ts.mls.as_deref(), Some(&b"new"[..]));
        assert_eq!(ts.accepted.get("b").map(|w| w.high), Some(2));
        assert_eq!(ts.own_marks, BTreeMap::from([(1, 5)]));
    }

    /// An append out of order is our fault, not the disk's: it is refused,
    /// what came before it is stored, and nothing passes the gap.
    #[test]
    fn an_append_out_of_order_stops_the_log_and_what_builds_on_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        handle.__seam().disk_full.store(true, Ordering::SeqCst);
        handle.append(at_seq(2));
        handle.append(at_seq(4));
        handle.append(at_seq(5));
        handle.__seam().disk_full.store(false, Ordering::SeqCst);
        handle.save_accepted(window_to(5));
        assert!(!handle.flush_blocking());
        assert!(handle.failed() && handle.log_full(), "no more of the peers' frames");
        assert_eq!(on_disk(&dir, &handle), (vec![1, 2], String::new(), None));
        handle.close(None);
        let (ws, _) = open_workspace(&dir).expect("opens");
        assert_eq!(ws.next_seq, 3);
    }

    /// An own commit whose ratchet the disk refused is not in the log: the
    /// outbox would send it before its epoch is stored.
    #[test]
    fn a_commit_without_its_ratchet_is_not_in_the_log() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        // no file can be renamed over a directory
        let state = dir.join("transport.state");
        fs::create_dir(&state).expect("in the way");
        assert!(!handle.append_with_mls_blocking(at_seq(2), b"two".to_vec(), None));
        assert_eq!(on_disk(&dir, &handle).0, [1]);
        fs::remove_dir(&state).expect("out of the way");
        assert!(handle.flush_blocking());
        assert_eq!(on_disk(&dir, &handle), (vec![1, 2], "two".to_string(), None));
    }

    /// A log read that fails is an error, never an empty read, and it
    /// raises the unreadable flag; a read below the damage still works.
    #[test]
    fn a_failed_log_read_is_an_error_and_raises_the_flag() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        for seq in 2..=3 {
            let mut env = founded(9);
            env.seq = seq;
            assert!(handle.append(env));
        }
        assert!(handle.flush_blocking());
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        assert_eq!(rt.block_on(handle.read_log_range(1, u64::MAX)).expect("readable").len(), 3);
        assert!(!handle.log_unreadable());
        // the last frame's nonce: outside the CRC, so the frame stays whole
        // and its authentication fails
        let (_, path) = list_sorted(&dir.join("log"), ".mlog").pop().expect("segment");
        let mut data = fs::read(&path).expect("segment bytes");
        let at = {
            let (frames, _) = split_frames(&data);
            let last = frames.last().expect("a frame");
            last.end - last.ciphertext.len() - NONCE_LEN
        };
        data[at] ^= 0xff;
        fs::write(&path, data).expect("damage");
        assert!(rt.block_on(handle.read_log_range(2, u64::MAX)).is_err(), "a failed read reads as empty");
        assert!(handle.log_unreadable());
        assert_eq!(rt.block_on(handle.read_log_range(1, 2)).expect("below the damage").len(), 2);
        assert!(handle.log_unreadable(), "the episode outlasts one good read");
        handle.clone().close(None);
        assert!(rt.block_on(handle.read_log_range(1, 2)).is_err(), "a gone writer read nothing");
    }

    /// An own re-key's owed Welcome is written with the commit and its
    /// ratchet; a runtime cursor save never drops it, an explicit clear does.
    #[test]
    fn an_owed_welcome_rides_the_commit_write_and_survives_cursor_saves() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(tmp.path(), &seed, &founded(7)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let owed = molt_core::PendingRekeyWelcome {
            member: "b".to_string(),
            to: "cd".repeat(32),
            from: String::new(),
            height: 4,
            commit: vec![5; 8],
            stamp: 1_751_000_000,
            welcome: vec![6; 8],
            link_relays: Vec::new(),
            founded_ts: 0,
            block_v2: false,
            rekeyed: Vec::new(),
            held: false,
        };
        let mut env = founded(9);
        env.seq = 2;
        assert!(handle.append_rekey_blocking(env, b"epoch-2".to_vec(), None, vec![owed.clone()]), "durable");
        let ts = peek_transport_state(&dir).unwrap_or_default();
        assert_eq!(ts.mls.as_deref(), Some(&b"epoch-2"[..]));
        assert_eq!(ts.rekey_welcomes, vec![owed.clone()], "in the same step");
        handle.save_transport_state(molt_core::TransportState::default());
        assert!(handle.flush_blocking());
        assert_eq!(peek_transport_state(&dir).unwrap_or_default().rekey_welcomes, vec![owed]);
        assert!(handle.set_rekey_welcomes_blocking(Vec::new()));
        assert!(peek_transport_state(&dir).unwrap_or_default().rekey_welcomes.is_empty());
    }

    /// **M5: a `transport.state` from a newer build stops the open, instead
    /// of being silently rewritten at this build's version.**
    ///
    /// The read path answers "start fresh" for anything it cannot use — the
    /// right call for a ratchet, which re-establishes. But a NEWER file is
    /// not damage: the first save rewrote it under the old version, taking
    /// the MLS ratchet and the transport identity's non-re-derivable secret
    /// with it. The additive-only rule says an older reader meeting
    /// something unknown must not WRITE; here that means it must not open.
    #[test]
    fn a_newer_transport_state_refuses_the_open() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let dir = ws.dir().to_path_buf();
        let (key, id) = (*ws.key, ws.id);
        // …written the way a future build would write it
        let st = TransportState {
            version: TRANSPORT_STATE_VERSION + 1,
            ..TransportState::default()
        };
        let plaintext = serde_json::to_vec(&st).expect("encode");
        let tkey = hkdf32(&key, "molt-transport-state", &id);
        let frame = encode_frame(&tkey, &id, TRANSPORT_SEGMENT, 0, &plaintext).expect("frame");
        drop(ws);
        write_atomic(&dir, "transport.state", &frame, true).expect("write");

        assert!(
            matches!(open_workspace(&dir), Err(StorageError::NewerVersion(v)) if v == TRANSPORT_STATE_VERSION + 1),
            "a too-new transport.state stops the open"
        );
        // …and the file is still there, untouched, for the build that wrote it
        let after = fs::read(dir.join("transport.state")).expect("still there");
        assert_eq!(after, frame, "the refusal must not have rewritten it");
    }

    /// The board draft round-trips sealed at rest; empty removes it.
    #[test]
    fn the_board_draft_round_trips_sealed_and_clears() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert_eq!(ws.read_board_draft().expect("read"), "");
        let draft = "{\"acts\":[{\"title\":\"marker-title\"}]}";
        ws.write_board_draft(draft).expect("write");
        assert_eq!(ws.read_board_draft().expect("read"), draft);
        let raw = fs::read(ws.dir().join("board_draft.json")).expect("raw");
        assert!(!raw.windows(12).any(|w| w == b"marker-title"), "sealed at rest");
        ws.write_board_draft("").expect("clear");
        assert!(!ws.dir().join("board_draft.json").exists());
        ws.write_board_draft("").expect("clearing nothing is fine");
    }

    /// A Kanban draft left on disk is never read as the board draft.
    #[test]
    fn an_old_kanban_draft_is_not_the_board_draft() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        ws.write_board_draft("x").expect("write");
        fs::rename(ws.dir().join(BOARD_DRAFT_FILE), ws.dir().join("kanban_draft.json")).expect("move");
        assert_eq!(ws.read_board_draft().expect("read"), "");
    }

    /// `shared_memory_real.md` §9.2: the wiki draft round-trips sealed at
    /// rest; empty removes it.
    #[test]
    fn the_wiki_draft_round_trips_sealed_and_clears() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert_eq!(ws.read_wiki_draft().expect("read"), "");
        let draft = "{\"stack\":[{\"text\":\"marker-title\"}]}";
        ws.write_wiki_draft(draft).expect("write");
        assert_eq!(ws.read_wiki_draft().expect("read"), draft);
        let raw = fs::read(ws.dir().join("wiki_draft.json")).expect("raw");
        assert!(!raw.windows(12).any(|w| w == b"marker-title"), "sealed at rest");
        // its own sub-key: the board draft's key does not open it
        assert!(decrypt_state_file(&board_draft_key(&ws.key, &ws.id), &ws.id, WIKI_DRAFT_SEGMENT, &raw).is_err());
        ws.write_wiki_draft("").expect("clear");
        assert!(!ws.dir().join("wiki_draft.json").exists());
        ws.write_wiki_draft("").expect("clearing nothing is fine");
    }

    /// A pre-seal plaintext draft reads as none and is removed; a frame that
    /// does not authenticate is an error.
    #[test]
    fn a_legacy_plaintext_wiki_draft_reads_as_none() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        let path = ws.dir().join("wiki_draft.json");
        fs::write(&path, b"{\"stack\":[\"legacy\"]}").expect("plant");
        assert_eq!(ws.read_wiki_draft().expect("legacy"), "");
        assert!(!path.exists(), "the plaintext is dropped");
        let foreign = encode_frame(&board_draft_key(&ws.key, &ws.id), &ws.id, WIKI_DRAFT_SEGMENT, 0, b"x").expect("frame");
        fs::write(&path, &foreign).expect("plant");
        assert!(ws.read_wiki_draft().is_err(), "a frame that does not open is not silently empty");
    }

    #[test]
    fn the_chain_lock_round_trips_sealed_and_durably() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert_eq!(ws.read_chain_lock().expect("read"), None, "absent = no file");
        ws.write_chain_lock(br#"{"free":[7]}"#).expect("write");
        assert_eq!(ws.read_chain_lock().expect("read").as_deref(), Some(&br#"{"free":[7]}"#[..]));
        let raw = fs::read(ws.dir().join(CHAIN_LOCK_FILE)).expect("raw");
        assert!(!raw.windows(b"free".len()).any(|w| w == b"free"), "sealed at rest");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        assert!(handle.persist_chain_lock_blocking(br#"{"free":[8]}"#.to_vec()), "acked when durable");
        drop(handle);
        let (ws, _) = open_eventually(&dir);
        assert_eq!(ws.read_chain_lock().expect("read").as_deref(), Some(&br#"{"free":[8]}"#[..]));
        // W3: the first lock write raises the manifest past what an older
        // build opens - it would ignore the promises in this file
        assert_eq!(ws.manifest.version, molt_core::STORAGE_VERSION_LOCK);
        const {
            assert!(molt_core::STORAGE_VERSION_LOCK > molt_core::STORAGE_VERSION_SEALED);
        }
    }

    fn open_eventually(dir: &Path) -> (OpenedWorkspace, LoadedState) {
        for _ in 0..200 {
            if let Ok(o) = open_workspace(dir) {
                return o;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the writer never released the workspace");
    }

    /// The fired `wait_due` keys live sealed beside the state, local to
    /// this node; absent reads as none fired.
    #[test]
    fn the_board_wakes_round_trip_sealed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert!(ws.read_board_wakes().expect("read").is_empty());
        let keys = vec!["wait:a@2026-10-12T14:00".to_string(), "wait:b@2026-10-13T00:00".to_string()];
        ws.write_board_wakes(&keys).expect("write");
        assert_eq!(ws.read_board_wakes().expect("read"), keys);
        let raw = fs::read(ws.dir().join("board_wakes.json")).expect("raw");
        assert!(
            !raw.windows(b"2026-10-12".len()).any(|w| w == b"2026-10-12"),
            "sealed at rest"
        );
    }

    /// The Kanban's fired keys are never read: they can never match again.
    #[test]
    fn old_kanban_wakes_are_not_the_board_wakes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        ws.write_board_wakes(&["x".to_string()]).expect("write");
        fs::rename(ws.dir().join(BOARD_WAKES_FILE), ws.dir().join("kanban_wakes.json")).expect("move");
        assert!(ws.read_board_wakes().expect("read").is_empty());
    }

    /// K6: the folded wiki base round-trips through its own sealed file,
    /// across the single-frame ceiling every other state file lives under -
    /// the knowledge base is the content, and a 100 MiB tree is the point.
    #[test]
    fn the_wiki_base_round_trips_across_frames() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert_eq!(ws.read_wiki_base().expect("read"), None, "no base, no file");

        // an empty base is still a base
        ws.write_wiki_base(&[]).expect("write empty");
        assert_eq!(ws.read_wiki_base().expect("read"), Some(Vec::new()));

        // …and one larger than a single frame comes back byte-identical
        let big: Vec<u8> = (0..WIKI_BASE_CHUNK + 4096)
            .map(|i| u8::try_from(i % 251).unwrap_or(0))
            .collect();
        ws.write_wiki_base(&big).expect("write big");
        assert_eq!(ws.read_wiki_base().expect("read"), Some(big));

        // …and a holder serves piece k with one seek: the frames are
        // fixed-stride, which is what makes a 100 MiB base publishable
        // without ever writing the wiki out in plaintext
        let again = ws.read_wiki_base().expect("read").expect("present");
        for (index, want) in again.chunks(WIKI_BASE_CHUNK).enumerate() {
            let got = ws
                .read_wiki_base_piece(u32::try_from(index).expect("index"))
                .expect("piece")
                .expect("present");
            assert_eq!(got, want, "piece {index}");
        }
        assert_eq!(ws.read_wiki_base_piece(9_999).expect("past the end"), None);

        // a damaged base is refused, not half-returned
        let path = ws.dir().join("wiki_base.bin");
        let mut raw = fs::read(&path).expect("raw");
        let n = raw.len();
        raw[n - 1] ^= 0xff;
        fs::write(&path, &raw).expect("tamper");
        assert!(ws.read_wiki_base().is_err());

        ws.remove_wiki_base().expect("remove");
        assert_eq!(ws.read_wiki_base().expect("read"), None);
        ws.remove_wiki_base().expect("removing twice is not an error");
    }

    fn vault_ws(root: &Path) -> OpenedWorkspace {
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        create_workspace(root, &seed, &founded(42)).expect("create")
    }

    #[test]
    fn vault_local_pause_persists_across_restart_and_activation() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(&tmp.path().join("workspaces"));
        let path = ws.dir().to_owned();
        let handle = start_writer(ws);
        let id = [1; 32];
        assert!(!handle.vault_paused_blocking(id).expect("no decision"));
        handle.set_vault_paused_blocking(id, true).expect("pause");
        handle.stage_vault_epoch_blocking(id,None,id,Zeroizing::new([2;32])).expect("stage");
        handle.note_vault_custody_blocking(id,3,[4;32]).expect("observed");
        handle.clone().close(None);
        assert!(handle.vault_paused_blocking(id).is_err());
        let (ws, _) = open_workspace(&path).expect("reopen");
        let handle = start_writer(ws);
        handle.activate_vault_epoch_blocking(id,None,id).expect("activate");
        assert!(handle.vault_paused_blocking(id).expect("still paused"));
        handle.set_vault_paused_blocking(id,false).expect("resume");
        assert!(!handle.vault_paused_blocking(id).expect("resumed"));
        handle.retire_vault_deposit_blocking(id).expect("retire");
        assert!(handle.set_vault_paused_blocking(id,false).is_err());
        assert!(handle.vault_paused_blocking(id).is_err());
        handle.close(None);
    }

    #[test]
    fn vault_custody_inventory_survives_recovery_over_a_stale_local_share() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(&tmp.path().join("workspaces"));
        let path = ws.dir().to_owned();
        let handle = start_writer(ws);
        let id = [1; 32];
        let stale = [2; 32];
        let certified = [3; 32];
        let next = [4; 32];
        let slot = [5; 32];
        handle.stage_vault_epoch_blocking(id, None, stale, Zeroizing::new([6; 32])).expect("stage");
        handle.activate_vault_epoch_blocking(id, None, stale).expect("active");
        handle.note_vault_custody_blocking(id, 20, slot).expect("observed");
        assert!(handle.note_vault_custody_blocking(id, 21, [8; 32]).is_err());
        assert!(handle.stage_recovered_vault_epoch_blocking(id, certified, stale, Zeroizing::new([8; 32])).is_err());
        handle.stage_recovered_vault_epoch_blocking(id, certified, next, Zeroizing::new([7; 32])).expect("catch up");
        assert!(handle.activate_vault_epoch_blocking(id, Some(stale), next).is_err());
        assert_eq!(&*handle.active_vault_epoch_blocking(id, stale).expect("preserved"), &[6; 32]);
        handle.close(None);
        let (ws, _) = open_workspace(&path).expect("reopen");
        let handle = start_writer(ws);
        let items = handle.vault_custody_blocking().expect("inventory");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, id);
        assert_eq!(items[0].observed, Some((20, slot)));
        handle.activate_vault_epoch_blocking(id, Some(certified), next).expect("adopt");
        assert_eq!(&*handle.active_vault_epoch_blocking(id, next).expect("new active"), &[7; 32]);
        handle.retire_vault_deposit_blocking(id).expect("retire");
        assert!(handle.vault_custody_blocking().expect("inventory").is_empty());
        handle.close(None);
    }

    #[test]
    fn vault_device_journal_rejects_competing_writer_and_cleans_failed_staging() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut ws = vault_ws(&tmp.path().join("workspaces"));
        let sid = [1; 32];
        let dir = ws.epoch_dir().expect("epoch directory");
        let lock = acquire_lock(&dir).expect("other writer");
        assert!(matches!(ws.write_vault_round(sid, Zeroizing::new(vec![8; 100])), Err(StorageError::Busy(_))));
        drop(lock);
        ws.write_vault_round(sid, Zeroizing::new(vec![8; 100])).expect("save");
        let file = vault_epoch::file_name(sid);
        let disk = read_capped(&dir.join(&file), 4096, "local state").expect("disk");
        assert!(!disk.windows(32).any(|w| w == [8; 32]));
        let tmp_file = dir.join("tmp").join(file);
        fs::write(&tmp_file, &disk).expect("interrupted staging");
        assert_eq!(ws.read_vault_round(sid).expect("read").expect("state").as_slice(), &[8;100]);
        assert!(!tmp_file.exists(), "stale staging copy cleaned");
    }

    #[test]
    fn vault_recovered_recipient_and_round_journal() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(&tmp.path().join("workspaces"));
        let path = ws.dir().to_owned();
        let id = [1;32];
        let first = [2;32];
        let next = [3;32];
        let handle = start_writer(ws);
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        assert!(handle.read_vault_round_blocking(id).expect("missing").is_none());
        handle.write_vault_round_blocking(id, Zeroizing::new(vec![8; 128])).expect("intent");
        assert!(handle.stage_vault_epoch_blocking(id, Some(first), next, Zeroizing::new([7;32])).is_err());
        handle.stage_recovered_vault_epoch_blocking(id, first, next, Zeroizing::new([7;32])).expect("recover");
        handle.close(None);
        let (ws, _) = open_workspace(&path).expect("reopen");
        let handle = start_writer(ws);
        rt.block_on(async {
            assert_eq!(handle.read_vault_round(id).await.expect("read").expect("state").as_slice(), &[8;128]);
            assert!(handle.stage_recovered_vault_epoch(id, [4;32], next, Zeroizing::new([7;32])).await.is_err());
            assert!(handle.activate_vault_epoch(id, None, next).await.is_err());
            assert!(handle.activate_vault_epoch(id, Some([4;32]), next).await.is_err());
            handle.activate_vault_epoch_blocking(id, Some(first), next).expect("activate recovered");
            assert_eq!(&*handle.active_vault_epoch_blocking(id,next).expect("active"), &[7;32]);
            handle.clear_vault_round(id).await.expect("clear");
            assert!(handle.read_vault_round_blocking(id).expect("missing").is_none());
            handle.write_vault_round(id,Zeroizing::new(vec![9;64])).await.expect("intent");
            handle.retire_vault_deposit(id).await.expect("retire");
            assert!(handle.read_vault_round(id).await.expect("cleared").is_none());
            assert!(handle.active_vault_epoch(id,next).await.is_err());
            assert!(handle.stage_vault_epoch(id,None,first,Zeroizing::new([4;32])).await.is_err());
            assert!(handle.write_vault_round(id,Zeroizing::new(vec![1])).await.is_err());
            handle.retire_vault_deposit_blocking(id).expect("replay");
        });
        handle.close(None);
    }

    #[test]
    fn vault_epoch_writer_orders_storage_before_receipt_and_refuses_after_close() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(&tmp.path().join("workspaces"));
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
        let handle = start_writer(ws);
        let sid = [8; 32];
        let first = [1; 32];
        let next = [2; 32];
        rt.block_on(async {
            handle.stage_vault_epoch(sid, None, first, Zeroizing::new([7; 32])).await.expect("stage");
            assert!(handle.active_vault_epoch(sid, first).await.is_err());
            handle.activate_vault_epoch(sid, None, first).await.expect("activate");
            handle.stage_vault_epoch(sid, Some(first), next, Zeroizing::new([9; 32])).await.expect("prepare");
            handle.abort_vault_epoch(sid, next).await.expect("abort");
            assert_eq!(&*handle.active_vault_epoch(sid, first).await.expect("still active"), &[7; 32]);
            handle.clone().close(None);
            assert!(handle.stage_vault_epoch(sid, Some(first), next, Zeroizing::new([9; 32])).await.is_err());
            assert!(handle.active_vault_epoch(sid, first).await.is_err());
        });
    }

    #[test]
    fn vault_epoch_journal_keeps_active_and_candidate_distinct_across_restart() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut ws = vault_ws(&tmp.path().join("workspaces"));
        let sid = [1; 32];
        let first = [2; 32];
        let next = [3; 32];
        let old = [4; 32];
        let new = [5; 32];
        ws.stage_vault_epoch(sid, None, first, &old).expect("stage");
        assert!(ws.active_vault_epoch(sid, first).is_err());
        ws.activate_vault_epoch(sid, None, first).expect("activate");
        assert!(ws.stage_vault_epoch(sid, None, next, &new).is_err());
        ws.stage_vault_epoch(sid, Some(first), next, &new).expect("stage");
        ws.stage_vault_epoch(sid, Some(first), next, &new).expect("retry");
        assert!(ws.stage_vault_epoch(sid, Some(first), next, &old).is_err());
        assert!(ws.stage_vault_epoch(sid, Some(first), [6; 32], &new).is_err());
        let path = ws.dir().to_owned();
        drop(ws);
        let (mut ws, _) = open_workspace(&path).expect("recover");
        assert_eq!(&*ws.active_vault_epoch(sid, first).expect("active"), &old);
        assert!(ws.active_vault_epoch(sid, next).is_err());
        assert!(ws.activate_vault_epoch(sid, None, next).is_err());
        assert!(ws.abort_vault_epoch(sid, first).is_err());
        ws.abort_vault_epoch(sid, next).expect("abort");
        ws.abort_vault_epoch(sid, next).expect("replay abort after restart");
        assert!(ws.abort_vault_epoch(sid, first).is_err());
        assert!(ws.activate_vault_epoch(sid, Some(first), next).is_err());
        assert_eq!(&*ws.active_vault_epoch(sid, first).expect("still active"), &old);
        assert!(ws.stage_vault_epoch(sid, Some(first), next, &new).is_err(), "late stage after abort");
        let next = [11; 32];
        ws.stage_vault_epoch(sid, Some(first), next, &new).expect("fresh attempt");
        ws.activate_vault_epoch(sid, Some(first), next).expect("switch");
        ws.activate_vault_epoch(sid, Some(first), next).expect("replay cut");
        drop(ws);
        let (ws, _) = open_workspace(&path).expect("reopen");
        assert!(ws.active_vault_epoch(sid, first).is_err());
        assert_eq!(&*ws.active_vault_epoch(sid, next).expect("current"), &new);
    }

    #[test]
    fn vault_epoch_journal_is_device_and_deposit_bound() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let mut ws = vault_ws(&root);
        let sid = [1; 32];
        let epoch = [2; 32];
        let material = [7; 32];
        ws.stage_vault_epoch(sid, None, epoch, &material).expect("stage");
        ws.activate_vault_epoch(sid, None, epoch).expect("activate");
        let src = ws.epoch_dir().expect("epoch directory").join(vault_epoch::file_name(sid));
        let blob = read_capped(&src, 8192, "record").expect("disk");
        assert!(!blob.windows(32).any(|w| w == material));
        fs::copy(&src, ws.epoch_dir().expect("epoch directory").join(vault_epoch::file_name([9; 32]))).expect("copy");
        assert!(ws.active_vault_epoch([9; 32], epoch).is_err());
        fs::write(device_key_path(&root), [9; 32]).expect("different device");
        assert!(ws.stage_vault_epoch([6; 32], None, epoch, &material).is_err());
        assert!(ws.active_vault_epoch(sid, epoch).is_err());
        assert!(ws.stage_vault_epoch(sid, None, epoch, &material).is_err());
    }

    /// Plan S3a: a payload round-trips through `vault/<secret_id>.bin`
    /// across several pieces, is served piece by piece, and never sits on
    /// disk as the bytes it holds.
    #[test]
    fn a_vault_payload_round_trips_sealed_at_rest() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(tmp.path());
        let sid = "ab".repeat(32);
        assert_eq!(ws.read_vault_payload(&sid).expect("read"), None, "not held");
        assert!(ws.list_vault_payloads().is_empty());

        let payload: Vec<u8> = b"one two ".iter().copied().cycle().take(2 * WIKI_BASE_CHUNK + 40).collect();
        ws.write_vault_payload(&sid, &payload).expect("write");
        assert_eq!(ws.read_vault_payload(&sid).expect("read"), Some(payload.clone()));
        for (index, want) in payload.chunks(WIKI_BASE_CHUNK).enumerate() {
            let got = ws
                .read_vault_payload_piece(&sid, u32::try_from(index).expect("index"))
                .expect("piece")
                .expect("present");
            assert_eq!(got, want, "piece {index}");
        }
        assert_eq!(ws.read_vault_payload_piece(&sid, 3).expect("past the end"), None);
        let raw = fs::read(ws.dir().join("vault").join(format!("{sid}.bin"))).expect("raw");
        assert!(!raw.windows(16).any(|w| w == &payload[..16]), "sealed at rest");
        assert_eq!(ws.list_vault_payloads(), vec![sid.clone()]);

        assert!(ws.write_vault_payload("../escape", b"x").is_err(), "the name is a secret_id");
        assert!(ws.write_vault_payload(&"AB".repeat(32), b"x").is_err());

        ws.remove_vault_payload(&sid).expect("remove");
        assert_eq!(ws.read_vault_payload(&sid).expect("read"), None);
        ws.remove_vault_payload(&sid).expect("removing twice is not an error");
        assert!(ws.list_vault_payloads().is_empty());
    }

    /// Plan S3a: the key is bound to the file's `secret_id`, so deposit B's
    /// file renamed to A's name fails to decrypt instead of serving B as A.
    #[test]
    fn two_vault_files_cannot_swap() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(tmp.path());
        let (a, b) = ("aa".repeat(32), "bb".repeat(32));
        ws.write_vault_payload(&a, b"one").expect("a");
        ws.write_vault_payload(&b, b"two").expect("b");
        let dir = ws.dir().join("vault");
        fs::copy(dir.join(format!("{b}.bin")), dir.join(format!("{a}.bin"))).expect("swap");
        assert!(ws.read_vault_payload(&a).is_err(), "B's bytes do not open as A");
        assert!(ws.read_vault_payload_piece(&a, 0).is_err());
        assert_eq!(ws.read_vault_payload(&b).expect("b").as_deref(), Some(&b"two"[..]));
    }

    /// Wallet plan §9 (test 15): the keys records append, dedupe and prune
    /// to the purse's; both files sit under their own segment marker and
    /// sub-key, so neither opens under the other's name.
    #[test]
    fn wallet_keys_and_scan_round_trip_under_their_segments() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(tmp.path());
        assert!(ws.read_wallet_keys().expect("absent").is_empty());
        assert_eq!(ws.read_wallet_scan().expect("absent"), None);
        ws.append_wallet_keys(b"run one").expect("first");
        ws.append_wallet_keys(b"run two").expect("second");
        ws.append_wallet_keys(b"run one").expect("a repeat is a no-op");
        let held: Vec<Vec<u8>> =
            ws.read_wallet_keys().expect("read").iter().map(|r| r.to_vec()).collect();
        assert_eq!(held, [b"run one".to_vec(), b"run two".to_vec()]);
        ws.write_wallet_scan(b"cursor").expect("scan");
        assert_eq!(ws.read_wallet_scan().expect("read").as_deref().map(|b| b.as_slice()), Some(&b"cursor"[..]));

        let dir = ws.dir().to_path_buf();
        let keys = fs::read(dir.join(WALLET_KEYS_FILE)).expect("keys file");
        assert!(!keys.windows(7).any(|w| w == b"run one"), "sealed at rest");
        let scan = fs::read(dir.join(WALLET_SCAN_FILE)).expect("scan file");
        fs::write(dir.join(WALLET_SCAN_FILE), &keys).expect("swap");
        assert!(ws.read_wallet_scan().is_err(), "the keys frame does not open as the scan file");
        fs::write(dir.join(WALLET_KEYS_FILE), &scan).expect("swap");
        assert!(ws.read_wallet_keys().is_err(), "the scan frame does not open as the keys file");
        assert!(ws.append_wallet_keys(b"run three").is_err(), "a damaged file is never replaced");
        assert_eq!(fs::read(dir.join(WALLET_KEYS_FILE)).expect("kept"), scan);
        fs::write(dir.join(WALLET_KEYS_FILE), &keys).expect("restore");

        assert!(ws.prune_wallet_keys(b"run three").is_err(), "pruning never drops the kept share");
        drop(ws);
        let (ws, _) = open_workspace(&dir).expect("reopen");
        let handle = start_writer(ws);
        assert!(handle.persist_wallet_keys_blocking(Zeroizing::new(b"run three".to_vec())));
        assert!(handle.prune_wallet_keys_blocking(Zeroizing::new(b"run two".to_vec())));
        assert!(handle.persist_wallet_keys_blocking(Zeroizing::new(b"run four".to_vec())));
        assert!(handle.drop_wallet_keys_blocking(vec![Zeroizing::new(b"run four".to_vec()), Zeroizing::new(b"run five".to_vec())]));
        assert!(handle.save_wallet_scan(Zeroizing::new(b"cursor 2".to_vec())));
        handle.close(None);
        let (ws, _) = open_workspace(&dir).expect("reopen");
        let held: Vec<Vec<u8>> =
            ws.read_wallet_keys().expect("read").iter().map(|r| r.to_vec()).collect();
        assert_eq!(held, [b"run two".to_vec()], "only the purse's record is left");
        assert_eq!(ws.read_wallet_scan().expect("read").as_deref().map(|b| b.as_slice()), Some(&b"cursor 2"[..]));
    }

    /// A scan save the full queue dropped is reported, so it is sent again.
    #[test]
    fn a_dropped_scan_save_is_reported() {
        let (tx, _rx) = mpsc::sync_channel::<WriterMsg>(0);
        let handle = StorageHandle { tx, failed: Arc::new(AtomicBool::new(false)), log: Arc::default(), log_unreadable: Arc::default(), wakes_unwritten: Arc::default(), seam: Arc::default(), transport_gate: Arc::default(), mark_key: Arc::default(), blobs: Arc::default() };
        assert!(!handle.save_wallet_scan(Zeroizing::new(b"cursor".to_vec())));
    }

    /// The keys file's plaintext layout: tag, record count, length-prefixed records.
    #[test]
    fn the_wallet_keys_file_layout_is_pinned() {
        let records = [Zeroizing::new(b"a".to_vec()), Zeroizing::new(b"bc".to_vec())];
        let mut want = Vec::new();
        molt_core::put_bytes(&mut want, b"molt-wallet-keys-file-v1");
        want.extend_from_slice(&2u32.to_le_bytes());
        molt_core::put_bytes(&mut want, b"a");
        molt_core::put_bytes(&mut want, b"bc");
        assert_eq!(*encode_wallet_keys(&records), want);
        assert_eq!(decode_wallet_keys(&want).map(|r| r.len()), Some(2));
        assert!(decode_wallet_keys(&want[..want.len() - 1]).is_none());
        assert!(decode_wallet_keys(&[want.as_slice(), &[0]].concat()).is_none());
    }

    /// Wallet plan §9 (W5's way out): only a damaged keys file is set
    /// aside, as a dot-file nothing exports or reads.
    #[test]
    fn only_a_damaged_keys_file_is_set_aside() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = vault_ws(tmp.path());
        assert!(!ws.set_aside_wallet_keys().expect("absent: nothing to do"));
        ws.append_wallet_keys(b"share").expect("append");
        assert!(
            matches!(ws.set_aside_wallet_keys(), Err(StorageError::WalletKeysIntact)),
            "an intact share is never set aside"
        );
        let path = ws.dir().join(WALLET_KEYS_FILE);
        let mut rotted = fs::read(&path).expect("keys");
        let last = rotted.len() - 1;
        rotted[last] ^= 1;
        fs::write(&path, &rotted).expect("rot");
        assert_eq!(wallet_keys_set_aside_at(ws.dir()), None);
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        OpenOptions::new().write(true).open(&path).expect("keys").set_modified(old).expect("age");
        let before = now_secs();
        assert!(ws.set_aside_wallet_keys().expect("damaged"));
        assert!(wallet_keys_set_aside_at(ws.dir()).is_some_and(|t| t >= before), "stamped now");
        assert!(!path.exists());
        assert!(ws.read_wallet_keys().expect("gone").is_empty());
        assert_eq!(fs::read(ws.dir().join(".wallet_keys.state.lost0")).expect("kept aside"), rotted);
        fs::write(&path, &rotted).expect("rot again");
        assert!(ws.set_aside_wallet_keys().expect("damaged again"));
        assert!(ws.dir().join(".wallet_keys.state.lost1").exists(), "an earlier one is not clobbered");
        // over the cap is damage too: the export refuses it, so the way out must take it
        File::create(&path).expect("plant").set_len(READ_CAP_STATE + 1).expect("sparse");
        assert!(matches!(ws.read_wallet_keys(), Err(StorageError::WalletKeysDamaged)));
        assert!(ws.set_aside_wallet_keys().expect("over the cap"));
    }

    /// Plan S3a: the vault and kanban-wake markers sit below the wiki base's,
    /// and the reserved floor moves down with them - a planted log file at any
    /// number is ignored, never the active segment.
    #[test]
    fn segment_floor_ignores_the_reserved_markers() {
        assert_eq!(RESERVED_SEGMENT_FLOOR, ext_files::CHECKS_SEGMENT);
        const {
            assert!(
                ext_files::CHECKS_SEGMENT < dao_key::MARK_SEGMENT
                    && dao_key::MARK_SEGMENT < ext_files::KEYS_SEGMENT
                    && ext_files::KEYS_SEGMENT < ext_files::RECORD_SEGMENT
                    && ext_files::RECORD_SEGMENT < ext_files::INDEX_SEGMENT
                    && ext_files::INDEX_SEGMENT < branch::BRANCH_SEGMENT
                    && branch::BRANCH_SEGMENT < CHAIN_LOCK_SEGMENT
                    && CHAIN_LOCK_SEGMENT < WIKI_DRAFT_SEGMENT
                    && WIKI_DRAFT_SEGMENT < PREFS_SEALED_SEGMENT
                    && PREFS_SEALED_SEGMENT < WALLET_SCAN_SEGMENT
                    && WALLET_SCAN_SEGMENT < WALLET_KEYS_SEGMENT
                    && WALLET_KEYS_SEGMENT < BOARD_DRAFT_SEGMENT
                    && BOARD_DRAFT_SEGMENT < BOARD_WAKES_SEGMENT
                    && BOARD_WAKES_SEGMENT < VAULT_PAYLOAD_SEGMENT
                    && VAULT_PAYLOAD_SEGMENT < VAULT_BASE_SEGMENT
                    && VAULT_BASE_SEGMENT < WIKI_BASE_SEGMENT
            )
        };
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = make_ws(tmp.path(), 2);
        for no in [
            branch::BRANCH_SEGMENT,
            CHAIN_LOCK_SEGMENT,
            WIKI_DRAFT_SEGMENT,
            PREFS_SEALED_SEGMENT,
            WALLET_SCAN_SEGMENT,
            WALLET_KEYS_SEGMENT,
            BOARD_DRAFT_SEGMENT,
            BOARD_WAKES_SEGMENT,
            VAULT_PAYLOAD_SEGMENT,
            VAULT_BASE_SEGMENT,
        ] {
            std::fs::write(dir.join("log").join(format!("{no}.mlog")), b"").expect("plant");
        }
        let (ws, loaded) = open_workspace(&dir).expect("opens despite the planted files");
        assert_eq!(loaded.tail.len(), 3);
        assert!(ws.seg_no < branch::BRANCH_SEGMENT);
    }

    /// WP4b stage 5: the FIRST pruned chain persist raises the manifest
    /// version, so an OLDER binary refuses the whole workspace instead of
    /// running chainless on a partial view (additive-only stop). Unpruned
    /// workspaces keep the old version — old binaries read them unchanged.
    #[test]
    fn a_pruned_persist_raises_the_manifest_version_gate() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(42)).expect("create");
        assert_eq!(ws.manifest.version, molt_core::STORAGE_VERSION);
        // a FULL chain persist does not bump (old binaries keep reading)
        ws.write_chain(None, &[]).expect("full write");
        assert_eq!(ws.manifest.version, molt_core::STORAGE_VERSION);
        // the first PRUNED persist bumps — through the real writer wiring
        // (the production trigger), not a direct method call
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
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
        assert!(handle.persist_chain_blocking(Some(blob), Vec::new()), "durable");
        handle.close(None);
        let on_disk = read_manifest(&dir).expect("manifest reads");
        assert_eq!(on_disk.version, molt_core::STORAGE_VERSION_PRUNED);
        let mut m = read_manifest(&dir).expect("manifest");
        // one past everything this build understands (S6 raised the ceiling
        // to STORAGE_VERSION_SEALED)
        m.version = crate::VERSION_NEWEST + 1;
        {
            let text = toml::to_string_pretty(&m).expect("render");
            fs::write(dir.join("manifest.toml"), text).expect("write");
        }
        assert!(
            open_workspace(&dir).is_err(),
            "a too-new manifest version refuses the workspace"
        );
    }

    /// The v2 identity's wall: the first persist of a chain that enables
    /// it raises the manifest; a chain without it keeps the version.
    #[test]
    fn a_chain_enabling_block_v2_raises_the_manifest() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(43)).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        let block = |h: u64, value: &str| molt_core::ChainBlock {
            height: h,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: h,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": value }),
            },
            sigs: Vec::new(),
        };
        assert!(handle.persist_chain_blocking(None, vec![block(1, "memory quests")]), "durable");
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION);
        let key = molt_core::chain::BLOCK_V2_FEATURE;
        assert!(handle.persist_chain_blocking(None, vec![block(1, "memory quests"), block(2, key)]), "durable");
        handle.close(None);
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_BLOCK_V2);
        open_workspace(&dir).expect("this build opens it");
    }

    /// The rank's wall: a chain that enables it raises the manifest past
    /// what a build without the rank opens.
    #[test]
    fn a_chain_enabling_the_rank_raises_the_manifest() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(44)).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        let block = |h: u64, value: &str| molt_core::ChainBlock {
            height: h,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: h,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": value }),
            },
            sigs: Vec::new(),
        };
        let v2 = molt_core::chain::BLOCK_V2_FEATURE;
        assert!(handle.persist_chain_blocking(None, vec![block(1, v2)]), "durable");
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_BLOCK_V2);
        let rank = molt_core::chain::RANK_FEATURE;
        assert!(handle.persist_chain_blocking(None, vec![block(1, v2), block(2, rank)]), "durable");
        handle.close(None);
        const {
            assert!(molt_core::STORAGE_VERSION_RANK > molt_core::STORAGE_VERSION_BLOCK_V2);
        }
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_RANK);
        open_workspace(&dir).expect("this build opens it");
    }

    /// The hold's wall lies above every other one, whatever else the
    /// chain enables.
    #[test]
    fn a_hold_chain_raises_the_manifest() {
        let block = |h: u64, value: &str| molt_core::ChainBlock {
            height: h,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: h,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": value }),
            },
            sigs: Vec::new(),
        };
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(45)).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        let lower = block(1, "block-v2 height-rank vault-rotation");
        assert!(handle.persist_chain_blocking(None, vec![lower.clone()]), "durable");
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_VAULT_ROTATION);
        let hold = block(2, molt_core::chain::FINAL_HOLD_FEATURE);
        assert!(handle.persist_chain_blocking(None, vec![lower, hold]), "durable");
        handle.close(None);
        const {
            assert!(molt_core::STORAGE_VERSION_FINAL_HOLD > molt_core::STORAGE_VERSION_VAULT_ROTATION);
        }
        assert_eq!(read_manifest(&dir).expect("manifest").version, molt_core::STORAGE_VERSION_FINAL_HOLD);
        open_workspace(&dir).expect("this build opens it");
    }

    /// Each newer surface's wall lies above the older ones, from the block
    /// that enables it: in memory order, in a cut's state, with or without
    /// the other features.
    #[test]
    fn the_wall_rises_with_the_feature() {
        let block = |h: u64, value: &str| molt_core::ChainBlock {
            height: h,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: h,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": value }),
            },
            sigs: Vec::new(),
        };
        const {
            assert!(molt_core::STORAGE_VERSION_CONSULATE == molt_core::STORAGE_VERSION_FINAL_HOLD + 1);
            assert!(molt_core::STORAGE_VERSION_DIPLOMACY == molt_core::STORAGE_VERSION_CONSULATE + 1);
            assert!(molt_core::STORAGE_VERSION_CONSULATE_BOTS == molt_core::STORAGE_VERSION_DIPLOMACY + 1);
            assert!(crate::VERSION_NEWEST == molt_core::STORAGE_VERSION_CONSULATE_BOTS);
        }
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(46)).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        let steps = [
            ("block-v2 height-rank vault-rotation final-hold", molt_core::STORAGE_VERSION_FINAL_HOLD),
            (molt_core::chain::CONSULATE_FEATURE, molt_core::STORAGE_VERSION_CONSULATE),
            (molt_core::diplomacy::DIPLOMACY_FEATURE, molt_core::STORAGE_VERSION_DIPLOMACY),
            (molt_core::chain::CONSULATE_BOTS_FEATURE, molt_core::STORAGE_VERSION_CONSULATE_BOTS),
        ];
        let mut chain = Vec::new();
        for (height, (value, wall)) in (1..).zip(steps) {
            chain.push(block(height, value));
            assert!(handle.persist_chain_blocking(None, chain.clone()), "durable");
            assert_eq!(read_manifest(&dir).expect("manifest").version, wall, "{value}");
        }
        handle.close(None);
        open_workspace(&dir).expect("this build opens it");

        for (value, wall) in &steps[1..] {
            let alone = block(1, &format!("block-v2 {value}"));
            assert_eq!(chain_wall(None, std::slice::from_ref(&alone)), Some(*wall), "{value} without the hold");
            let molt_core::ChainChange::Applied { payload, .. } = alone.change else { panic!("a vote") };
            let cut = molt_core::CheckpointState {
                founding_name: String::new(),
                rule_m: 1,
                rule_n: 1,
                founding_identities: Vec::new(),
                agenda: String::new(),
                republic_id: String::new(),
                relays: Vec::new(),
                founding_features: None,
                roster: Vec::new(),
                applied: vec![(molt_core::Surface::Organization, vec![(2, payload)])],
                consumed_ids: vec![2],
                anchors: Vec::new(),
                member_relays: Vec::new(),
                upto: 2,
            };
            assert_eq!(chain_wall(Some(&cut), &[]), Some(*wall), "{value} in a cut's state");
        }
    }

    #[test]
    fn vault_rotation_raises_the_version_above_rank() {
        let b = molt_core::ChainBlock {
            height: 2,
            prev: String::new(),
            change: molt_core::ChainChange::Applied {
                proposal_id: 2,
                surface: molt_core::Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": "vault-rotation height-rank" }),
            },
            sigs: Vec::new(),
        };
        let tmp = tempfile::tempdir().expect("tmp");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(tmp.path(), &seed, &founded(44)).expect("create");
        let dir = ws.dir().to_path_buf();
        let handle = start_writer(ws);
        assert!(handle.persist_chain_blocking(None, vec![b]), "durable");
        handle.close(None);
        assert_eq!(read_manifest(&dir).expect("manifest").version, 7);
        open_workspace(&dir).expect("this build opens it");
    }

    #[test]
    fn seed_phrase_is_24_words_and_roundtrips() {
        let phrase = generate_seed_phrase().expect("gen");
        assert_eq!(phrase.split(' ').count(), 24);
        let entropy = seed_entropy(&phrase).expect("parse");
        assert_eq!(entropy.len(), 32, "the 32-byte root of the key hierarchy");
        assert!(seed_entropy("amber basalt cedar").is_err());
        // two generations never collide
        assert_ne!(phrase, generate_seed_phrase().expect("gen2"));
    }

    #[test]
    fn the_seed_phrase_is_stored_sealed_and_reads_back() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let phrase = generate_seed_phrase().expect("gen");
        let seed = seed_entropy(&phrase).expect("entropy");
        let ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        let dir = ws.dir().to_path_buf();
        let id_hex = ws.manifest.workspace.id.clone();
        drop(ws);
        assert!(dir.join("keys").join("seed.sealed").exists());
        assert_eq!(
            read_sealed_seed(&root, &dir, &id_hex).as_deref(),
            Some(phrase.as_str())
        );
    }

    #[test]
    fn a_missing_tampered_or_foreign_sealed_seed_reads_as_none() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let phrase = generate_seed_phrase().expect("gen");
        let seed = seed_entropy(&phrase).expect("entropy");
        let ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        let dir = ws.dir().to_path_buf();
        let id_hex = ws.manifest.workspace.id.clone();
        drop(ws);
        let sealed = dir.join("keys").join("seed.sealed");

        // the sealed workspace KEY must not unseal as a seed (distinct
        // AAD domain — otherwise the two blobs would be interchangeable)
        let key_blob = fs::read(dir.join("keys").join("workspace.key")).expect("read key");
        let seed_blob = fs::read(&sealed).expect("read seed");
        fs::write(&sealed, &key_blob).expect("swap");
        assert_eq!(read_sealed_seed(&root, &dir, &id_hex), None);

        // a truncated/tampered blob reads as None, never panics
        fs::write(&sealed, &seed_blob[..10]).expect("truncate");
        assert_eq!(read_sealed_seed(&root, &dir, &id_hex), None);

        // a pre-seed-storage workspace (no file) reads as None
        fs::remove_file(&sealed).expect("rm");
        assert_eq!(read_sealed_seed(&root, &dir, &id_hex), None);

        // a foreign device key cannot unseal the phrase
        fs::write(&sealed, &seed_blob).expect("restore");
        fs::write(device_key_path(&root), [9u8; 32]).expect("swap device key");
        assert_eq!(read_sealed_seed(&root, &dir, &id_hex), None);
    }

    #[test]
    fn peek_genesis_reads_frame_one_without_a_replay() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        // extra chat frames prove the peek stops at the genesis
        let dir = make_ws(&root, 3);
        let manifest = read_manifest(&dir).expect("manifest");
        let id_hex = manifest.workspace.id.clone();

        let genesis = peek_genesis(&root, &dir, &id_hex).expect("peek");
        assert_eq!(genesis.seq, 1);
        match genesis.body {
            WorkspaceEvent::Founded { ref name, .. } => assert_eq!(name, "Chess Club"),
            ref other => panic!("expected Founded, got {other:?}"),
        }

        // a foreign device key cannot peek
        fs::write(device_key_path(&root), [9u8; 32]).expect("swap device key");
        assert!(peek_genesis(&root, &dir, &id_hex).is_none());
    }

    #[test]
    fn peek_transport_state_reads_a_live_workspace_without_its_lock() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        let dir = ws.dir().to_path_buf();
        assert!(peek_transport_state(&dir).is_none(), "no file yet is not a state");

        let mut ts = TransportState::default();
        ts.outbound.insert(
            "petra".to_string(),
            molt_core::OutboundCursor { acked_floor: 3, ack_seen: true, ..Default::default() },
        );
        ws.write_transport_state(&ts).expect("write");
        // `ws` still holds the LOCK: the peek must not need it
        let seen = peek_transport_state(&dir).expect("peek");
        let cursor = seen.outbound.get("petra").expect("petra's cursor");
        assert!(cursor.ack_seen);
        assert_eq!(cursor.acked_floor, 3);

        fs::write(device_key_path(&root), [9u8; 32]).expect("swap device key");
        assert!(peek_transport_state(&dir).is_none(), "a foreign device key cannot peek");
        drop(ws);
    }

    #[test]
    fn identity_key_derives_deterministically_and_signs() {
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let id = derive_workspace_id(&seed, "petra");
        let (sk, pk) = derive_identity_key(&seed, &id);
        // deterministic: the phrase re-derives the same key
        let (_sk2, pk2) = derive_identity_key(&seed, &id);
        assert_eq!(pk, pk2);
        assert_eq!(pk.len(), 64);
        // per-workspace: a different id yields a different identity
        let other = derive_workspace_id(&seed, "walter");
        assert_ne!(pk, derive_identity_key(&seed, &other).1);
        // sign/verify round-trips; tampered message or wrong key fail
        let msg = b"the canonical roster table";
        let sig = identity_sign(&sk, msg);
        assert!(identity_verify(&pk, msg, &sig));
        assert!(!identity_verify(&pk, b"other bytes", &sig));
        assert!(!identity_verify(&derive_identity_key(&seed, &other).1, msg, &sig));
        // malformed inputs never panic
        assert!(!identity_verify("zz", msg, &sig));
        assert!(!identity_verify(&pk, msg, "beef"));
    }

    #[test]
    fn derivations_are_deterministic_and_member_scoped() {
        let seed = [7u8; 16];
        let a = derive_workspace_id(&seed, "mithra");
        assert_eq!(a.len(), 64);
        assert_eq!(a, derive_workspace_id(&seed, "mithra"));
        // same DAO under two member identities => two distinct ids
        assert_ne!(a, derive_workspace_id(&seed, "anahita"));
        let k = derive_workspace_key(&seed, &a);
        assert_eq!(k, derive_workspace_key(&seed, &a));
        assert_ne!(k[..], derive_workspace_key(&seed, &derive_workspace_id(&seed, "anahita"))[..]);
    }

    #[test]
    fn create_then_open_replays_the_full_history() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 3);

        let (ws, loaded) = open_workspace(&dir).expect("open");
        assert_eq!(ws.next_seq, 5);
        assert!(loaded.snapshot.is_none());
        assert_eq!(loaded.unknown_events, 0);
        assert_eq!(loaded.tail.len(), 4);
        assert!(matches!(
            loaded.tail[0].body,
            WorkspaceEvent::Founded { .. }
        ));
        assert!(matches!(loaded.tail[3].body, WorkspaceEvent::Chat(ref m) if m.body == "msg 2"));
        assert_eq!(ws.manifest.workspace.name, "Chess Club");
    }

    #[test]
    fn second_open_gets_busy_with_the_holder_pid() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 0);
        let (_ws, _loaded) = open_workspace(&dir).expect("open");
        match open_workspace(&dir) {
            Err(StorageError::Busy(pid)) => {
                assert_eq!(pid, std::process::id().to_string());
            }
            other => panic!("expected Busy, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn truncate_anywhere_recovers_the_maximal_valid_prefix() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 2); // 3 frames total
        let seg = dir.join("log").join(segment_name(1));
        let full = fs::read(&seg).expect("read");
        let (frames, torn) = split_frames(&full);
        assert_eq!(frames.len(), 3);
        assert!(torn.is_none());
        let boundaries: Vec<usize> = frames.iter().map(|f| f.end).collect();

        for cut in 0..=full.len() {
            fs::write(&seg, &full[..cut]).expect("chop");
            let (ws, loaded) = open_workspace(&dir).expect("open never panics");
            // the recovered history is the maximal prefix of whole frames
            let want = boundaries.iter().filter(|b| **b <= cut).count();
            assert_eq!(loaded.tail.len(), want, "cut at {cut}");
            assert_eq!(ws.next_seq, u64::try_from(want).expect("small") + 1);
            drop(ws);
            // the truncation is persistent: the file now ends on a boundary
            let after = fs::read(&seg).expect("reread");
            assert_eq!(after.len(), boundaries[..want].last().copied().unwrap_or(0));
            fs::write(&seg, &full).expect("restore");
        }
    }

    /// **M6: damage with VALID frames behind it is not a torn tail, and
    /// truncating it destroys already-acked history.**
    ///
    /// The recovery treated the last segment's first invalid byte as the
    /// start of a torn write and cut the file there — so one flipped bit
    /// early in an 8 MiB segment silently discarded every good frame after
    /// it, and `open_workspace` then "succeeded" on the shortened history.
    ///
    /// The two cases are distinguishable, and cheaply: the writer only ever
    /// APPENDS, so a torn append leaves a partial frame at the END of the
    /// file with nothing behind it. Anything valid behind the damage means
    /// the file was complete and something corrupted it in place — the same
    /// situation the middle segments already refuse to guess about.
    #[test]
    fn bitrot_with_good_frames_behind_it_is_refused_not_truncated() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 2); // 3 frames in one segment
        let seg = dir.join("log").join(segment_name(1));
        let full = fs::read(&seg).expect("read");
        let (frames, torn) = split_frames(&full);
        assert_eq!(frames.len(), 3);
        assert!(torn.is_none());

        // flip a bit INSIDE the first frame's ciphertext: its CRC now fails,
        // and frames 2 and 3 are still perfectly good behind it
        let mut rotted = full.clone();
        let victim = FRAME_HEADER_LEN + NONCE_LEN + 1;
        rotted[victim] ^= 0b0000_1000;
        fs::write(&seg, &rotted).expect("rot");

        match open_workspace(&dir) {
            Err(StorageError::Corrupt(_)) => {}
            other => panic!(
                "damage with history behind it must be refused, got {:?}",
                other.map(|_| ())
            ),
        }
        // …and above all: the good frames are STILL THERE
        let after = fs::read(&seg).expect("reread");
        assert_eq!(
            after.len(),
            rotted.len(),
            "the refusal must not have truncated anything away"
        );
    }

    #[test]
    fn transplanted_frames_fail_authentication() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 2);
        let seg = dir.join("log").join(segment_name(1));
        let full = fs::read(&seg).expect("read");
        let (frames, _) = split_frames(&full);
        let (a, b) = (frames[1].end, frames[2].end);
        // swap frames 2 and 3: structurally valid (crc intact), but the AAD
        // binds each frame to its seq — the AEAD open must fail
        let mut swapped = full[..frames[0].end].to_vec();
        swapped.extend_from_slice(&full[a..b]);
        swapped.extend_from_slice(&full[frames[0].end..a]);
        fs::write(&seg, &swapped).expect("swap");
        match open_workspace(&dir) {
            Err(StorageError::Crypto(_)) => {}
            other => panic!("expected Crypto error, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn snapshot_plus_tail_equals_replay_from_zero() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        for i in 0..4u64 {
            ws.append(&chat(2 + i, &format!("m{i}"))).expect("append");
        }
        ws.sync().expect("sync");
        // snapshot at seq 3 (pretend state), then two more events
        let snap = WorkspaceSnapshot {
            version: STORAGE_VERSION,
            at_seq: 3,
            state: molt_core::EngineStateDump {
                name: "Chess Club".to_string(),
                member: "mithra".to_string(),
                ..Default::default()
            },
            chain_height: None,
        };
        ws.write_snapshot(&snap).expect("snapshot");
        drop(ws);

        let (ws, loaded) = open_workspace(&root.join(workspace_dirname(
            "Chess Club",
            &derive_workspace_id(&seed, "mithra"),
        )))
        .expect("open");
        let got = loaded.snapshot.expect("snapshot loaded");
        assert_eq!(got.at_seq, 3);
        assert_eq!(got.state.name, "Chess Club");
        // tail holds only seq 4 and 5
        let seqs: Vec<u64> = loaded.tail.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![4, 5]);
        assert_eq!(ws.next_seq, 6);
    }

    #[test]
    fn snapshots_are_pruned_to_the_newest_two() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        for at in [1u64, 2, 3] {
            // at_seq beyond the log is fine for this pruning-only test
            ws.write_snapshot(&snapshot_at(at)).expect("snapshot");
        }
        let files = list_sorted(&ws.dir().join("snapshots"), ".msnap");
        let nos: Vec<u64> = files.iter().map(|(n, _)| *n).collect();
        assert_eq!(nos, vec![2, 3]);
    }

    #[test]
    fn unknown_event_variants_are_counted_not_fatal() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        // simulate a newer node: append a frame whose body variant we don't know
        let raw = serde_json::json!({
            "seq": 2, "ts": 5, "by": "x",
            "body": { "type": "from_the_future", "x": 1 }
        });
        let plaintext = serde_json::to_vec(&raw).expect("encode");
        let frame = encode_frame(
            &derive_workspace_key(&seed, &ws.manifest.workspace.id),
            &id_bytes(&ws.manifest.workspace.id).expect("id"),
            1,
            2,
            &plaintext,
        )
        .expect("frame");
        use std::io::Write as _;
        let mut f = OpenOptions::new()
            .append(true)
            .open(ws.dir().join("log").join(segment_name(1)))
            .expect("open seg");
        f.write_all(&frame).expect("write");
        f.sync_all().expect("sync");
        let dir = ws.dir().to_path_buf();
        drop(ws);

        let (ws, loaded) = open_workspace(&dir).expect("open");
        assert_eq!(loaded.unknown_events, 1);
        assert_eq!(loaded.tail.len(), 1); // only the genesis is applicable
        assert_eq!(ws.next_seq, 3, "the unknown frame still occupies seq 2");
    }

    #[test]
    fn manifest_version_gate_refuses_newer_workspaces() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 0);
        let manifest_path = dir.join("manifest.toml");
        let text = fs::read_to_string(&manifest_path)
            .expect("read")
            .replace("version = 1", "version = 99");
        fs::write(&manifest_path, text).expect("write");
        // still listable (forward compatibility of the list screen) …
        let entries = scan_workspaces(&root);
        assert_eq!(entries.len(), 1);
        // … but not openable
        match open_workspace(&dir) {
            Err(StorageError::NewerVersion(99)) => {}
            other => panic!("expected NewerVersion, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn wrong_device_key_cannot_unseal() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 0);
        // rotate the device key out from under the workspace
        fs::remove_file(device_key_path(&root)).expect("rm");
        let _ = load_or_create_device_key(&device_key_path(&root)).expect("new key");
        match open_workspace(&dir) {
            Err(StorageError::Crypto(msg)) => assert!(msg.contains("device key")),
            other => panic!("expected Crypto, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn workspace_size_kib_sums_recursively_and_rounds_up() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("ws");
        fs::create_dir_all(dir.join("sub")).expect("mkdir");
        fs::write(dir.join("a.bin"), vec![0u8; 1500]).expect("write a");
        fs::write(dir.join("sub").join("b.bin"), vec![0u8; 600]).expect("write b");
        // 2100 bytes round UP to 3 KiB — a non-empty dir is never under-reported
        assert_eq!(workspace_size_kib(&dir), 3);
        // exactly on a KiB boundary there is nothing to round
        fs::write(dir.join("a.bin"), vec![0u8; 1448]).expect("rewrite a");
        assert_eq!(workspace_size_kib(&dir), 2, "1448 + 600 = 2048 = 2 KiB");
        // a dir that vanished (or never existed) reports 0 instead of failing
        assert_eq!(workspace_size_kib(&tmp.path().join("gone")), 0);
        // an empty dir occupies no KiB
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).expect("mkdir empty");
        assert_eq!(workspace_size_kib(&empty), 0);
        // symlinks are never followed: a link to a large outside dir must not
        // inflate the footprint, and a self-link must not recurse forever
        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside");
            fs::create_dir_all(&outside).expect("mkdir outside");
            fs::write(outside.join("big.bin"), vec![0u8; 8192]).expect("write big");
            std::os::unix::fs::symlink(&outside, dir.join("link-out")).expect("link out");
            std::os::unix::fs::symlink(&dir, dir.join("link-self")).expect("link self");
            assert_eq!(workspace_size_kib(&dir), 2, "links contribute nothing");
        }
    }

    #[test]
    fn scan_lists_trash_hides_and_purge_expires() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 1);
        let entries = scan_workspaces(&root);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].manifest.workspace.name, "Chess Club");
        assert!(entries[0].size_kib > 0);
        // the manifest does not persist a network label, so a scanned entry
        // must not claim one — the app stamps the effective global setting
        // (a hardcoded "tor" here mislabeled every workspace after a restart)
        assert_eq!(entries[0].info().net, "");
        let id = entries[0].manifest.workspace.id.clone();
        assert_eq!(find_workspace_dir(&root, &id), Some(dir.clone()));

        let trashed = trash_workspace(&root, &dir).expect("trash");
        assert!(scan_workspaces(&root).is_empty());
        assert!(trashed.exists());
        // young entries survive a purge, expired ones do not
        purge_trash(&root, TRASH_MAX_AGE_SECS);
        assert!(trashed.exists());
        purge_trash(&root, 0);
        assert!(!trashed.exists());
    }

    /// A child between fork and exec shares every open file description.
    #[test]
    fn a_dropped_lock_is_free_while_a_duplicate_descriptor_lives() {
        let tmp = tempfile::tempdir().expect("tmp");
        let lock = acquire_lock(tmp.path()).expect("lock");
        let shared = lock._file.try_clone().expect("duplicate");
        assert!(matches!(acquire_lock(tmp.path()), Err(StorageError::Busy(_))));
        drop(lock);
        let again = acquire_lock(tmp.path()).expect("released");
        drop(shared);
        assert!(matches!(acquire_lock(tmp.path()), Err(StorageError::Busy(_))), "the new holder keeps it");
        drop(again);
    }

    #[test]
    fn a_purge_keeps_the_local_shares_a_workspace_still_needs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 0);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        ws.stage_vault_epoch([1; 32], None, [2; 32], &[3; 32]).expect("stage");
        let custody = ws.epoch_dir().expect("custody");
        drop(ws);
        let trashed = trash_workspace(&root, &dir).expect("trash");
        purge_trash(&root, TRASH_MAX_AGE_SECS);
        assert!(custody.exists(), "recoverable with its workspace");
        // a replaced copy goes, the workspace lives on
        fs::create_dir_all(&dir).expect("live");
        fs::copy(trashed.join("manifest.toml"), dir.join("manifest.toml")).expect("manifest");
        let older = root.join(".trash").join("older-1");
        fs::create_dir_all(&older).expect("older");
        fs::copy(trashed.join("manifest.toml"), older.join("manifest.toml")).expect("manifest");
        purge_trash(&root, TRASH_MAX_AGE_SECS);
        assert!(!older.exists());
        assert!(custody.exists());
        // an unreadable manifest may be the one that needs it
        fs::write(dir.join("manifest.toml"), "damaged").expect("damage");
        fs::create_dir_all(&older).expect("older");
        fs::copy(trashed.join("manifest.toml"), older.join("manifest.toml")).expect("manifest");
        fs::remove_dir_all(&trashed).expect("only one copy left");
        purge_trash(&root, TRASH_MAX_AGE_SECS);
        assert!(!older.exists());
        assert!(custody.exists());
    }

    #[test]
    fn a_deleted_workspace_takes_its_local_shares_when_the_trash_is_emptied() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let dir = make_ws(&root, 0);
        let (mut ws, _) = open_workspace(&dir).expect("open");
        ws.stage_vault_epoch([1; 32], None, [2; 32], &[3; 32]).expect("stage");
        let custody = ws.epoch_dir().expect("custody");
        drop(ws);
        let trashed = trash_workspace(&root, &dir).expect("trash");
        purge_trash(&root, 0);
        assert!(!trashed.exists());
        assert!(!custody.exists());
    }

    #[test]
    fn writer_thread_appends_and_closes_durably() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(42)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        for i in 0..5u64 {
            assert!(handle.append(chat(2 + i, &format!("t{i}"))));
        }
        let by: MemberId = "mithra".to_string();
        handle.close(Some(WorkspaceSnapshot {
            version: STORAGE_VERSION,
            at_seq: 6,
            state: molt_core::EngineStateDump {
                member: by,
                ..Default::default()
            },
            chain_height: None,
        }));

        let (ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.next_seq, 7);
        assert_eq!(loaded.snapshot.expect("snap").at_seq, 6);
        assert!(loaded.tail.is_empty()); // everything is under the snapshot floor
    }

    /// The receipts are the engine's; a supervisor's stale clone never
    /// writes older ones back.
    #[test]
    fn a_stale_transport_save_keeps_the_vault_status() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let mut status = molt_core::vault::VaultStatusStore::default();
        status
            .receipts
            .entry("ab".repeat(32))
            .or_default()
            .insert("b".to_string(), molt_core::vault::VaultReceipt { verified: true, rev: 3 });
        handle.save_vault_status(status.clone());
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().vault_status, status);
    }

    /// Wallet 7b: the key part statuses and a handed-over view key are the
    /// engine's; a supervisor's stale clone never overwrites them.
    #[test]
    fn a_stale_transport_save_keeps_the_purse_status_and_view() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let status = BTreeMap::from([("b".to_string(), molt_core::wallet::ShareStatus::WatchOnly)]);
        let view = Some(molt_core::vault::SecretBytes(vec![5; 32]));
        handle.save_wallet_seat(status.clone(), view.clone());
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!(ts.wallet_status, status);
        assert_eq!(ts.wallet_view, view);
    }

    #[test]
    fn a_stale_transport_save_keeps_the_announced_purse() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        handle.save_wallet_announced("4abc".to_string());
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().wallet_announced, "4abc");
    }

    /// N3: the seat stop survives a plain transport save and a reopen.
    #[test]
    fn a_stale_transport_save_keeps_the_seat_stop() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        handle.save_seat_stop("ab".repeat(32), 7);
        handle.save_wallet_announced("4abc".to_string());
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!((ts.anchor_final, ts.stop_held_at), ("ab".repeat(32), 7));
        assert_eq!(ts.wallet_announced, "4abc");
    }

    #[test]
    fn a_stale_transport_save_keeps_the_reached_final_height() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        assert!(handle.save_final_reached(14, "cd".repeat(32)));
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!((ts.final_reached, ts.final_reached_id), (14, "cd".repeat(32)));
        let back = serde_json::to_value(TransportState::default()).expect("encode");
        assert!(back.get("final_reached").is_none() && back.get("final_reached_id").is_none(), "no key written");
    }

    #[test]
    fn a_stale_transport_save_keeps_the_link_coordinator() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        assert!(handle.save_link_coordinator("ab".repeat(32)));
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().link_coordinator, "ab".repeat(32));
        let back = serde_json::to_value(TransportState::default()).expect("encode");
        assert!(back.get("link_coordinator").is_none(), "no key written");
    }

    #[test]
    fn an_older_transport_state_reads_without_a_seat_stop() {
        let old = r#"{"version":4,"wallet_announced":"4abc"}"#;
        let ts: TransportState = serde_json::from_str(old).expect("an older file decodes");
        assert_eq!((ts.anchor_final.as_str(), ts.stop_held_at), ("", 0));
        let back = serde_json::to_value(&ts).expect("encode");
        assert!(back.get("anchor_final").is_none() && back.get("stop_held_at").is_none(), "no key written");
    }

    #[test]
    fn an_older_transport_state_reads_with_nothing_announced() {
        let old = r#"{"version":4,"wallet_status":{"b":"held"}}"#;
        let ts: TransportState = serde_json::from_str(old).expect("an older file decodes");
        assert_eq!(ts.wallet_announced, "");
        let back = serde_json::to_value(&ts).expect("encode");
        assert!(back.get("wallet_announced").is_none(), "nothing announced: no key written");
    }

    /// Vault S5: a re-derived seed rides the transport save; a later save
    /// without one (a supervisor clone) keeps it.
    #[test]
    fn a_transport_save_keeps_a_set_vault_seed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let vault = molt_core::vault::SecretBytes(vec![7; 32]);
        handle.save_transport_state(TransportState { vault_seed: Some(vault.clone()), ..TransportState::default() });
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().vault_seed, Some(vault));
    }

    /// §23: the relay page walks ride the supervisor's transport save.
    #[test]
    fn a_transport_save_persists_the_relay_walks() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let mut ts = TransportState::default();
        let walk = molt_core::RelayWalk { key: "k".into(), since: None, until: 90, newest: Some(100) };
        ts.relay_walks.insert("ws://a.example".into(), walk);
        handle.save_transport_state(ts.clone());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().relay_walks, ts.relay_walks);
    }

    /// Effect gate E-V: the answer ops reach the disk, survive a stale
    /// transport save, and apply in queue order.
    #[test]
    fn vault_answer_ops_survive_a_reopen_in_queue_order() {
        use molt_core::vault::{VaultAnswerOp as Op, VaultApplyMark};
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let mark = |block: &str| VaultApplyMark { block: block.to_string(), waited: 5 };
        handle.save_vault_answers(vec![Op::Mark("g".into(), mark("x")), Op::Mark("h".into(), mark("y"))]);
        handle.save_vault_answers(vec![Op::Answered(vec!["a".into()])]);
        handle.save_transport_state(TransportState::default());
        // an older mark queued before its removal never resurrects it
        handle.save_vault_answers(vec![Op::Mark("h".into(), mark("y2"))]);
        handle.save_vault_answers(vec![Op::Unmark("h".into())]);
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!(ts.vault_answered, Some(vec!["a".to_string()]));
        assert_eq!(ts.vault_applied.into_iter().collect::<Vec<_>>(), vec![("g".to_string(), mark("x"))]);
    }

    /// The engine's own writer messages keep each other's fields, and a
    /// plain transport save keeps both.
    #[test]
    fn vault_answers_and_wallet_announced_keep_each_other() {
        use molt_core::vault::VaultAnswerOp as Op;
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        handle.save_vault_answers(vec![Op::Answered(vec!["a".into()])]);
        handle.save_wallet_announced("addr".to_string());
        handle.save_vault_answers(vec![Op::Mark("g".into(), molt_core::vault::VaultApplyMark::default())]);
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!(ts.vault_answered, Some(vec!["a".to_string()]));
        assert!(ts.vault_applied.contains_key("g"));
        assert_eq!(ts.wallet_announced, "addr");
    }

    /// A `transport.state` written before the gate opens as `None`.
    #[test]
    fn a_pre_gate_transport_file_has_no_answered_set() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let seed = molt_core::vault::SecretBytes(vec![7; 32]);
        handle.save_transport_state(TransportState { vault_seed: Some(seed), ..TransportState::default() });
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert!(ts.vault_seed.is_some(), "the file was written");
        assert_eq!((ts.vault_answered, ts.vault_applied.len()), (None, 0));
    }

    #[test]
    fn a_transport_save_keeps_the_displaced_grant_lines() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        let line = molt_core::vault::VaultDisplacedGrant {
            grant_id: "g".to_string(),
            name: "n".to_string(),
            reader: "d".to_string(),
        };
        handle.save_transport_state(TransportState { vault_displaced: vec![line.clone()], ..TransportState::default() });
        handle.save_transport_state(TransportState::default());
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().vault_displaced, vec![line]);
    }

    /// §16: own generation marks only rise and survive the supervisor's
    /// saves; the clean close writes the exact position with its snapshot;
    /// after it nothing more is reserved.
    #[test]
    fn own_generation_marks_rise_and_the_close_writes_them_exactly() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(3, 512)])));
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(3, 256), (4, 256)])));
        handle.save_transport_state(TransportState::default());
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(1, 9), (2, 9), (5, 9)])));
        assert!(handle.persist_close_crypto_blocking(b"mls".to_vec(), None, None, BTreeMap::from([(4, 7)])));
        assert!(!handle.reserve_own_generations_blocking(BTreeMap::from([(4, 256)])), "sealed");
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(ws.read_transport_state().own_marks, BTreeMap::from([(4, 7)]));
        drop(ws);
    }

    /// The marks keep four epochs: the ones just sent, then the newest.
    #[test]
    fn own_generation_marks_keep_the_newest_epochs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(3, 512)])));
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(3, 256), (4, 256)])));
        handle.save_transport_state(TransportState::default());
        assert!(handle.reserve_own_generations_blocking(BTreeMap::from([(1, 9), (5, 9), (6, 9)])));
        handle.close(None);
        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(
            ws.read_transport_state().own_marks,
            BTreeMap::from([(1, 9), (4, 256), (5, 9), (6, 9)]),
            "risen, kept through a cursor save, the oldest not just sent dropped"
        );
    }

    /// The clean-close crypto merge (MLS snapshot + queue creds) must NOT clobber
    /// the delivery cursors the supervisor left — else a reopen re-sends all
    /// history and the peer re-applies it as duplicates.
    #[test]
    fn merge_crypto_preserves_delivery_cursors() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);

        // the supervisor persisted delivery cursors (with the stale load-time MLS)
        let mut outbound = std::collections::BTreeMap::new();
        outbound.insert(
            "bob".to_string(),
            molt_core::OutboundCursor { log_seq: 7, wire_seq: 3, ..Default::default() },
        );
        let mut inbound = std::collections::BTreeMap::new();
        inbound.insert("bob".to_string(), 5u64);
        handle.save_transport_state(TransportState {
            outbound,
            inbound,
            ..TransportState::default()
        });

        // a clean close merges the advanced MLS + queue creds — cursors survive
        assert!(
            handle.persist_crypto_blocking(Some(b"mls-blob".to_vec()), Some(b"queue-creds".to_vec())),
            "durable"
        );

        // a supervisor task winding down enqueues one last stale save (its
        // in-memory state still has the load-time MLS = None and no creds). The
        // writer is SEALED by the merge and must ignore it — else reopen loses
        // the mesh (the exact close-persist race).
        handle.save_transport_state(TransportState::default());
        handle.close(None);

        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!(
            ts.mls.as_deref(),
            Some(b"mls-blob".as_slice()),
            "MLS merged and NOT clobbered by the late save"
        );
        assert_eq!(
            ts.smp_queues.as_deref(),
            Some(b"queue-creds".as_slice()),
            "queue creds merged and NOT clobbered by the late save"
        );
        assert_eq!(
            ts.outbound.get("bob").map(|c| (c.log_seq, c.wire_seq)),
            Some((7, 3)),
            "outbound cursor preserved through the merge"
        );
        assert_eq!(ts.inbound.get("bob").copied(), Some(5), "inbound cursor preserved");
    }

    /// Delivery guarantee §4.7: the ENGINE-owned accept windows and the
    /// SUPERVISOR-owned cursors overlay only their own fields — a cursor
    /// save never clobbers the windows, a window save never clobbers the
    /// cursors, and the clean-close flush (enqueued before the merge) lands
    /// while a post-seal straggler is ignored.
    #[test]
    fn accept_window_saves_and_cursor_saves_do_not_clobber_each_other() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);

        // the engine persists an accept window for bob…
        let mut win = molt_core::AcceptedWindow::default();
        assert!(win.accept(41));
        assert!(win.accept(43));
        let mut accepted = std::collections::BTreeMap::new();
        accepted.insert("bob".to_string(), win.clone());
        handle.save_accepted(accepted.clone());

        // …then the supervisor saves cursors (its clone knows no windows)
        let mut outbound = std::collections::BTreeMap::new();
        outbound.insert(
            "bob".to_string(),
            molt_core::OutboundCursor { log_seq: 7, wire_seq: 3, ..Default::default() },
        );
        handle.save_transport_state(TransportState {
            outbound,
            ..TransportState::default()
        });

        // …the engine flushes a GROWN window right before the close merge
        assert!(win.accept(44));
        accepted.insert("bob".to_string(), win);
        handle.save_accepted(accepted);
        assert!(
            handle.persist_crypto_blocking(Some(b"mls-blob".to_vec()), Some(b"creds".to_vec())),
            "durable"
        );
        // a straggler after the seal is ignored
        handle.save_accepted(std::collections::BTreeMap::new());
        handle.close(None);

        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        let bob = ts.accepted.get("bob").expect("bob's window survived");
        assert_eq!(bob.high, 44, "the flushed (grown) window landed");
        assert!(bob.is_accepted(41) && bob.is_accepted(43));
        assert!(!bob.is_accepted(42), "unseen seq stays unaccepted");
        assert_eq!(
            ts.outbound.get("bob").map(|c| c.log_seq),
            Some(7),
            "cursor save survived the window saves"
        );
        assert_eq!(ts.mls.as_deref(), Some(b"mls-blob".as_slice()), "merge landed");
    }

    /// **A live mesh-extension merge must survive later cursor saves.** The
    /// live merge (dynamic mesh membership) deliberately does NOT seal the
    /// state — the rebuilt supervisor keeps saving cursors afterwards. Those
    /// saves come from a full in-memory `TransportState` clone the supervisor
    /// loaded BEFORE the merge, so a save must only carry the supervisor-owned
    /// cursor maps into the file — never write its stale mls/mesh/creds copies
    /// back over the merged values.
    #[test]
    fn a_cursor_save_never_clobbers_a_live_crypto_merge() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let created = create_workspace(&root, &seed, &founded(1)).expect("create");
        let dir = created.dir().to_path_buf();
        let handle = start_writer(created);

        // the extension merges the grown mesh + fresh crypto, LIVE (no seal)
        let grown = vec![molt_core::MeshLink {
            member: "bob".to_string(),
            snd_server: "smp://fp@host".to_string(),
            snd_queue: "aa".to_string(),
            snd_wrap: "bb".to_string(),
            rcv_server: String::new(),
            rcv_queue: "cc".to_string(),
            rcv_wrap: "dd".to_string(),
            snd_extra: Vec::new(),
            rcv_extra: Vec::new(),
        }];
        assert!(
            handle.persist_mesh_crypto_blocking(
                Some(b"fresh-mls".to_vec()),
                Some(b"fresh-creds".to_vec()),
                grown.clone(),
            ),
            "durable"
        );

        // the rebuilt supervisor saves a cursor advance from its PRE-merge
        // in-memory clone (mls/mesh/creds all stale/empty in that clone)
        let mut outbound = std::collections::BTreeMap::new();
        outbound.insert(
            "bob".to_string(),
            molt_core::OutboundCursor { log_seq: 9, wire_seq: 4, ..Default::default() },
        );
        let mut inbound = std::collections::BTreeMap::new();
        inbound.insert("bob".to_string(), 6u64);
        handle.save_transport_state(TransportState {
            outbound,
            inbound,
            ..TransportState::default()
        });
        handle.close(None);

        let (ws, _loaded) = open_workspace(&dir).expect("reopen");
        let ts = ws.read_transport_state();
        assert_eq!(
            ts.mesh, grown,
            "the grown mesh survives a later cursor save"
        );
        assert_eq!(
            ts.mls.as_deref(),
            Some(b"fresh-mls".as_slice()),
            "the merged MLS snapshot survives a later cursor save"
        );
        assert_eq!(
            ts.smp_queues.as_deref(),
            Some(b"fresh-creds".as_slice()),
            "the merged queue creds survive a later cursor save"
        );
        assert_eq!(
            ts.outbound.get("bob").map(|c| (c.log_seq, c.wire_seq)),
            Some((9, 4)),
            "the cursor save itself lands"
        );
        assert_eq!(ts.inbound.get("bob").copied(), Some(6));
    }

    /// S11: `transport.state` is decoded ONCE per open handle. Every
    /// cursor / accept-window save merges into that cached copy — the file
    /// carries the whole MLS ratchet blob, and re-decrypting it for each
    /// of the supervisor's frequent saves was the largest read a save did.
    /// Proven by clobbering the file behind the open handle: a re-decrypt
    /// would now read garbage (and fall back to the default).
    #[test]
    fn a_cursor_save_reads_the_cached_transport_state() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let ws = create_workspace(&root, &seed, &founded(1)).expect("create");
        ws.write_transport_state(&TransportState {
            mls: Some(b"ratchet".to_vec()),
            ..TransportState::default()
        })
        .expect("write");
        fs::write(ws.dir().join("transport.state"), b"clobbered behind the handle")
            .expect("clobber");
        assert_eq!(
            ws.read_transport_state().mls.as_deref(),
            Some(b"ratchet".as_slice()),
            "a read after a write is served from the cached state, not a re-decrypt"
        );
        drop(ws);
        // …and a fresh open decodes the file exactly once, at the open
        let dir = find_workspace_dir(&root, &derive_workspace_id(&seed, "mithra")).expect("dir");
        let (ws, _loaded) = open_workspace(&dir).expect("open");
        assert!(ws.read_transport_state().mls.is_none(), "the clobbered file reads as fresh");
        ws.write_transport_state(&TransportState {
            mls: Some(b"again".to_vec()),
            ..TransportState::default()
        })
        .expect("write");
        fs::write(ws.dir().join("transport.state"), b"clobbered again").expect("clobber");
        assert_eq!(ws.read_transport_state().mls.as_deref(), Some(b"again".as_slice()));
    }

    /// A snapshot pointing past the surviving log (partial dir copy, old
    /// backup) must not poison the append position — it is skipped and the
    /// state rebuilds from the log alone.
    #[test]
    fn snapshot_ahead_of_the_log_is_skipped() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("workspaces");
        let seed = seed_entropy(&generate_seed_phrase().expect("gen")).expect("entropy");
        let mut ws = create_workspace(&root, &seed, &founded(42)).expect("create");
        ws.append(&chat(2, "only real event")).expect("append");
        ws.sync().expect("sync");
        // at_seq 999 claims history the log does not hold
        ws.write_snapshot(&snapshot_at(999)).expect("snapshot");
        let dir = ws.dir().to_path_buf();
        drop(ws);

        let (mut ws, loaded) = open_workspace(&dir).expect("open");
        assert!(loaded.snapshot.is_none(), "the phantom snapshot is ignored");
        assert_eq!(loaded.tail.len(), 2);
        assert_eq!(ws.next_seq, 3, "append continues exactly after the log");
        // and the workspace keeps working: append + reopen round-trips
        ws.append(&chat(3, "after recovery")).expect("append");
        ws.sync().expect("sync");
        drop(ws);
        let (ws, loaded) = open_workspace(&dir).expect("reopen");
        assert_eq!(loaded.tail.len(), 3);
        assert_eq!(ws.next_seq, 4);
    }

    #[test]
    fn slugs_and_dirnames_are_tame() {
        assert_eq!(slugify("Family Office"), "family-office");
        assert_eq!(slugify("  Ünïcode!! DAO  "), "ünïcode-dao");
        assert_eq!(slugify("///"), "workspace");
        let id = "a1b2c3d4e5f6";
        assert_eq!(workspace_dirname("Family Office", id), "family-office.a1b2c3");
    }
}
