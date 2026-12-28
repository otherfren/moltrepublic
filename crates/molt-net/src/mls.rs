// SPDX-License-Identifier: GPL-3.0-or-later

//! MLS group encryption (transport concept §1, §3.3, §6) — the confidentiality
//! layer whose ciphertext *is* the SMP payload.
//!
//! This module wraps OpenMLS (RFC 9420) behind a small, molt-shaped API used
//! in two places:
//!
//! * the **founding ritual** ([`crate::invite`], driven by the engine): each
//!   member advertises a [`MlsMember::key_package`] in its `JoinRequest`; the
//!   founder [`MlsMember::create_group`]s and [`MlsMember::add_members`] to
//!   produce one Welcome; every member [`MlsMember::join_from_welcome`]s and
//!   finishes the ritual already inside the group;
//! * the **runtime transport** (the supervisor): [`MlsMember::encrypt`] turns a
//!   serialized workspace event into an MLS application message, and
//!   [`MlsMember::decrypt`] reverses it, authenticating the sender.
//!
//! Ciphersuite is fixed to `MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519` —
//! the RFC's mandatory-to-implement suite, matching our Ed25519 identity keys
//! and X25519 exactly. The signer is built **from the member's derived
//! identity key** (not MLS-generated), so the KeyPackage credential and the
//! genesis identity table anchor the *same* key (concept §3.3, "one identity,
//! two anchors").
//!
//! **Provider & persistence.** OpenMLS keeps all secret state (ratchets, the
//! secret tree, key packages, the signer) inside its `StorageProvider`. We use
//! the pure-Rust [`OpenMlsRustCrypto`] provider and snapshot its byte-keyed map
//! into an opaque blob ([`MlsMember::snapshot`]) that the caller seals into
//! `transport.state`. This file must never accrete history: MLS deletes key
//! material on purpose (that deletion *is* forward secrecy), so the snapshot is
//! always the *current* state, atomically overwritten — never appended (concept
//! §6). Founding-time state is sealed durably and synchronously at genesis (the
//! engine's `materialize_workspace`). The **write-ahead** ordering for the
//! *running* traffic — persist the advanced ratchet before a ciphertext leaves /
//! before an inbound plaintext reaches the engine — is the contract the future
//! supervisor integration must honour (`encrypt`/`decrypt` mutate, then the
//! caller persists `snapshot()` before releasing the result); it is **not yet
//! wired**, because nothing encrypts the running traffic with the group yet
//! (the last open T2 piece).

use ed25519_dalek::SigningKey;
use openmls::framing::errors::{MessageDecryptionError, SecretTreeError};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::types::SignatureScheme;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::HashMap;
use tls_codec::{Deserialize as _, Serialize as _};

/// The one ciphersuite MoltRepublic speaks (RFC 9420 mandatory-to-implement).
const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

/// The sender-ratchet window, set EXPLICITLY on both the create and join
/// configs (delivery guarantee §4.6). BOTH directions are widened from the
/// openmls defaults (5 / 1000):
///
/// * forward 100_000 — every send advances the sender ratchet whether it is
///   delivered or not, so a deaf leg can swallow thousands of generations;
///   the first frame after the heal arrives with the whole gap at once, and
///   a receiver refusing the jump kills the leg forever (V5). A forward
///   skip costs only chain derivations, no stored keys.
/// * backward (out-of-order tolerance) 5_000 — the deaf window's ORIGINAL
///   frames sit in the server queue and arrive after the resubscribe/rotate
///   heal, by which time the receiver has usually consumed the fresh
///   RESENDS (higher generations). With the default 5, every stored
///   original was `TooDistantInThePast`-discarded (the 2026-07-28 live
///   validation) and content had to wait for the next resend backoff; with
///   the window it decrypts the moment the leg heals. Cost: up to 5k
///   retained unused ratchet keys per sender (~hundreds of KB, bounded);
///   used keys are still deleted on first use, so replay stays rejected.
fn ratchet_window() -> SenderRatchetConfiguration {
    SenderRatchetConfiguration::new(5_000, 100_000)
}

/// The snapshot schema version (bumped on any incompatible blob layout).
const SNAPSHOT_VERSION: u8 = 5;

/// Everything that can go wrong inside the MLS layer. All variants are local
/// bugs or corrupt/hostile wire input — never a transient network condition.
#[derive(Debug, thiserror::Error)]
pub enum MlsError {
    /// An OpenMLS operation failed (create/add/join/encrypt/decrypt).
    #[error("mls: {0}")]
    Mls(String),
    /// A wire message (KeyPackage, Welcome, application message) did not parse
    /// or did not authenticate — untrusted input, dropped, never a panic.
    #[error("mls wire: {0}")]
    Wire(String),
    /// A group operation was attempted before the group exists (create/join).
    #[error("mls: no group yet")]
    NoGroup,
    /// The persisted snapshot could not be encoded/decoded.
    #[error("mls snapshot: {0}")]
    Snapshot(String),
    /// The ratchet already spent this generation, or it lies behind the
    /// out-of-order window: a replay, nothing to do.
    #[error("mls: stale frame - {0}")]
    Stale(&'static str),
    /// Our own frame, echoed back by the transport.
    #[error("mls: own frame echoed back")]
    OwnEcho,
    /// A Welcome for a KeyPackage this member does not hold (another
    /// attempt's). Nothing was consumed.
    #[error("mls: welcome is for another key package")]
    NotForUs,
    /// The next own generation could not be reserved on disk (§16).
    #[error("mls: own generation not reserved")]
    Reserve,
}

/// A `process_message` failure by class: the routine ones get their own
/// variant so the caller can keep them off the operator's terminal.
fn classify_process_error<E: std::fmt::Debug>(e: ProcessMessageError<E>) -> MlsError {
    match e {
        ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
            MessageDecryptionError::SecretTreeError(SecretTreeError::SecretReuseError),
        )) => MlsError::Stale("generation already spent"),
        ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
            MessageDecryptionError::SecretTreeError(SecretTreeError::TooDistantInThePast),
        )) => MlsError::Stale("generation behind the window"),
        // D11: the rest of "this ratchet cannot serve that generation".
        // A hard restart resumes from a ratchet up to 10 s old, so the
        // peers' rewind-resend lands OUTSIDE the window in both
        // directions and openmls answers with either of these - routine
        // after a kill, and not the operator's business.
        ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
            MessageDecryptionError::SecretTreeError(SecretTreeError::TooDistantInTheFuture),
        )) => MlsError::Stale("generation ahead of the window"),
        ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
            MessageDecryptionError::GenerationOutOfBound,
        )) => MlsError::Stale("generation out of bounds"),
        ProcessMessageError::ValidationError(ValidationError::CannotDecryptOwnMessage) => {
            MlsError::OwnEcho
        }
        // a commit from before the prior epoch, replayed by the relay's day
        // window: `decrypt` already routed anything AHEAD of us
        ProcessMessageError::ValidationError(ValidationError::WrongEpoch) => {
            MlsError::Stale("past epoch")
        }
        e => MlsError::Wire(format!("processing message: {e:?}")),
    }
}

/// Whether openmls refused the frame before it moved a ratchet
/// (`DecryptionRatchet::secret_for_decryption`, 0.8.1).
fn ratchet_unmoved<E>(e: &ProcessMessageError<E>) -> bool {
    use SecretTreeError as Tree;
    match e {
        ProcessMessageError::IncompatibleWireFormat | ProcessMessageError::GroupStateError(_) => true,
        ProcessMessageError::ValidationError(e) => matches!(
            e,
            ValidationError::WrongEpoch
                | ValidationError::WrongGroupId
                | ValidationError::CannotDecryptOwnMessage
                | ValidationError::UnableToDecrypt(MessageDecryptionError::SecretTreeError(
                    Tree::SecretReuseError
                        | Tree::TooDistantInThePast
                        | Tree::TooDistantInTheFuture
                        | Tree::IndexOutOfBounds
                        | Tree::RatchetTypeError
                ))
        ),
        _ => false,
    }
}

/// `process_message`, undone when the frame does not authenticate: openmls
/// moves the named sender's ratchet and drops its keys before it checks the
/// content, and stores that before it checks the signature.
fn process_or_roll_back(
    group: &mut MlsGroup,
    provider: &OpenMlsRustCrypto,
    protocol: ProtocolMessage,
) -> Result<ProcessedMessage, MlsError> {
    let poisoned = |_| MlsError::Mls("storage lock poisoned".into());
    let id = group.group_id().clone();
    // the memory storage's key: label, JSON group id, version
    let mut key = b"MessageSecrets".to_vec();
    key.extend(serde_json::to_vec(&id).map_err(|e| MlsError::Mls(format!("encoding group id: {e}")))?);
    key.extend(openmls_traits::storage::CURRENT_VERSION.to_be_bytes());
    // moved out, not copied: a processed private message writes its own
    let before = provider.storage().values.write().map_err(poisoned)?.remove(&key);
    let outcome = group.process_message(provider, protocol);
    if let Some(before) = before {
        let mut values = provider.storage().values.write().map_err(poisoned)?;
        if outcome.is_err() {
            values.insert(key, before);
        } else {
            values.entry(key).or_insert(before);
        }
    }
    if outcome.as_ref().is_err_and(|e| !ratchet_unmoved(e)) {
        *group = MlsGroup::load(provider.storage(), &id)
            .map_err(|e| MlsError::Mls(format!("reloading group: {e:?}")))?
            .ok_or_else(|| MlsError::Mls("group missing from storage".into()))?;
    }
    outcome.map_err(classify_process_error)
}

/// A leaf that replaces leaf `idx` (an update path or an Update proposal)
/// must keep that leaf's name and, once the roster is armed, carry the
/// name's anchored key.
fn check_replacement(
    group: &MlsGroup,
    roster: Option<&BTreeMap<String, Vec<u8>>>,
    idx: Option<LeafNodeIndex>,
    leaf: &LeafNode,
) -> Result<(), MlsError> {
    let old = idx
        .and_then(|i| group.member_at(i))
        .ok_or_else(|| MlsError::Wire("leaf update: no such sender leaf".into()))?;
    let name = String::from_utf8_lossy(old.credential.serialized_content()).into_owned();
    if leaf.credential().serialized_content() != old.credential.serialized_content() {
        return Err(MlsError::Wire(format!("leaf update: {name} renamed")));
    }
    if let Some(roster) = roster {
        if roster.get(&name).map(Vec::as_slice) != Some(leaf.signature_key().as_slice()) {
            return Err(MlsError::Wire(format!("leaf update: {name} is not its anchored key")));
        }
    }
    Ok(())
}

/// What a decrypted inbound MLS message turned out to be.
#[derive(Debug)]
pub enum MlsIncoming {
    /// An application message: the authenticated sender's identity (the member
    /// handle, from the leaf credential) and the plaintext payload.
    Application {
        /// The sending member's handle (credential identity bytes → UTF-8).
        from: String,
        /// The decrypted application payload (a serialized workspace event).
        plaintext: Vec<u8>,
    },
    /// A membership change (Add/Remove/Update) was merged — the epoch advanced.
    /// `readmitted` carries the identities the commit ADDED (a recovery
    /// re-key re-adds the recovered seat): the caller must forget those
    /// members' accept windows BEFORE it processes anything of the new
    /// epoch, and this merge is the one point ordered before every frame
    /// the new incarnation can produce (its frames cannot decrypt earlier —
    /// live incident 2026-08-09 §2, field rerun 2026-08-17).
    Commit {
        /// Member handles the merged commit added to the group.
        readmitted: Vec<String>,
    },
    /// We had merged our OWN commit, a concurrent one won the tiebreak, and
    /// we rewound onto it. **The work our commit carried is gone** — a
    /// recovery re-key in particular, whose Welcome the rejoiner may already
    /// hold for a branch nobody is on. The caller must re-issue it against
    /// the new epoch; treating this like an ordinary merge strands the
    /// member it was for (review finding 2026-07-31). `readmitted` reports
    /// the WINNING commit's adds, exactly like [`MlsIncoming::Commit`].
    CommitRewound {
        /// Member handles the winning commit added to the group.
        readmitted: Vec<String>,
    },
    /// A same-epoch commit that LOST the deterministic tiebreak
    /// ([`CommitKey`]): our own commit stands, this one is superseded. The
    /// sender will rewind to ours; its proposals are re-decided at the new
    /// epoch by the chain layer, never replayed.
    CommitSuperseded,
    /// The merged commit removed THIS node's own leaf (a re-key of its seat
    /// for another device), directly or through a rewind onto a winning
    /// concurrent commit. The group is inactive from here on: nothing this
    /// node encrypts can be read, nothing it receives decrypts.
    Evicted {
        /// The committer's member handle.
        by: String,
    },
    /// A bare proposal, dropped: the protocol sends none.
    Proposal,
    /// The message claims an epoch **ahead** of this group's — its re-key
    /// commit is still in flight. The message was NOT consumed: buffer it and
    /// feed the SAME bytes back through [`MlsMember::decrypt`] once a commit
    /// merges (the transport's cross-epoch retry). NB the epoch header is
    /// unauthenticated pre-decryption — a forgery can claim a future epoch, so
    /// the buffer must be bounded and shed-tolerant.
    FutureEpoch,
}

/// The engine's answer to "may this group-data change be applied?" —
/// defined here (molt-net), implemented by molt-engine, handed into the
/// runtime, exactly like [`crate::EngineSink`]. It exists because the chain
/// lives in engine state and the layering forbids molt-net reading it
/// (`nostr_n05_engine_inventory.md` §5).
///
/// **Drop BEFORE merge.** A commit that changes group data is authorized by
/// a threshold-decided chain block, and that authorization is checked
/// before `merge_staged_commit` — never merge-then-reject. Merging first
/// would advance the epoch on a change the republic never decided, and
/// every node that refused it would then be on a different epoch: the
/// permanent split concept §5 warns about.
///
/// TEST-ONLY until N6 wires it (`nostr_n4_plan.md`): no implementor and no
/// caller exist outside the keystone test, so the seam is `cfg(test)` rather
/// than a public API that promises a gate nothing enforces yet (review M12).
#[cfg(test)]
pub trait ChainOracle: Send + Sync + 'static {
    /// Does a threshold-decided chain block with this hash authorize a
    /// group-data change? Pure over the applied chain.
    fn authorizes(&self, block_hash: &str) -> bool;
    /// The current verified head `(height, hash)` — for staleness checks
    /// and the AAD binding.
    fn head(&self) -> Option<(u64, String)>;
}

/// How many past epochs' exporter secrets stay available for the OUTER
/// envelope layer (§10.4, K = 3). Epochs change only on membership and
/// recovery, so three covers the recent ones; beyond the ring an event is
/// epoch-opaque and must be reported loudly (G4), never silently skipped.
/// The ring holds OUTER secrets only — the inner MLS layer keeps
/// `max_past_epochs = 0`, so an evicted leaf's old-epoch message stays
/// rejected (the asymmetry, concept §6).
// 8 (was 3, 2026-08-24): the ring is the HEALING WINDOW — a laggard is
// reachable by an epoch-correct commit resend only while the commit's
// exporter is still in every sender's ring (`detached_reattach.md` §7).
// Cost: 32 bytes per entry and a bounded forward-secrecy trade on the
// OUTER metadata layer only (the inner MLS ratchet is untouched).
pub const EXPORTER_RING_K: usize = 8;

/// The epoch a serialized MLS group message was made AT — for a commit, the
/// epoch its still-behind recipients sit on. `None` when the bytes do not
/// parse as a group message (never guess an epoch).
pub fn wire_epoch(bytes: &[u8]) -> Option<u64> {
    let msg = MlsMessageIn::tls_deserialize_exact(bytes).ok()?;
    let protocol: ProtocolMessage = match msg.extract() {
        MlsMessageBodyIn::PrivateMessage(m) => m.into(),
        MlsMessageBodyIn::PublicMessage(m) => m.into(),
        _ => return None,
    };
    Some(protocol.epoch().as_u64())
}

/// The NIP-EE exporter label and length: the outer sealing key of a kind-445
/// event is `export_secret("nostr", &[], 32)` of the epoch.
const EXPORTER_LABEL: &str = "nostr";
const EXPORTER_LEN: usize = 32;

/// Why a group-data change was refused. Both cases are hard drops — there
/// is no "apply provisionally" path, for the same reason `verify_chain` is
/// all-or-nothing: a partially-trusted change could fork state.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GroupDataRefused {
    /// The commit carries no chain-block binding at all.
    #[error("group-data change carries no chain-block binding")]
    Unbound,
    /// The binding names no threshold-decided block of the applied chain.
    #[error("no threshold-decided block authorizes this group-data change")]
    NotAuthorized,
}

/// The deterministic total order over commits of the SAME epoch
/// (`docs_archive/transport/nostr_transport_marmot.md` §5): **lowest digest
/// wins**. The digest alone, never the carrier `created_at` (audit #9,
/// 2026-10-11): the stamp is publisher-chosen, so a re-stamped losing commit
/// would move some nodes and not others. Grindable by a committer, which
/// wins only a race it is already party to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CommitKey {
    /// SHA-256 of the commit bytes.
    pub digest: [u8; 32],
}

impl CommitKey {
    /// The key of `commit_bytes`.
    pub fn new(commit_bytes: &[u8]) -> CommitKey {
        use sha2::Digest as _;
        CommitKey { digest: sha2::Sha256::digest(commit_bytes).into() }
    }
}

/// The SHA-256 of raw commit bytes (the [`CommitKey`] digest).
#[must_use]
pub fn commit_digest(commit_bytes: &[u8]) -> [u8; 32] {
    CommitKey::new(commit_bytes).digest
}

/// The epoch and the commit merged last ([`MlsMember::branch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupBranch {
    epoch: u64,
    commit: Option<[u8; 32]>,
}

/// The winning commit of a contest this seat decided, for the winner echo
/// (`rekey_binding_plan.md` §4.1): its bytes and the exporter of the epoch
/// it was made at, the one its laggards still open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitEcho {
    /// The contested epoch.
    pub epoch: u64,
    /// The winning commit's raw bytes.
    pub commit: Vec<u8>,
    /// The exporter secret of `epoch`.
    pub exporter: [u8; 32],
}

/// The v4 snapshot's persisted key: a stamp that no longer orders anything.
#[derive(Serialize, Deserialize)]
struct CommitKeyV4 {
    _created_at: u64,
    digest: [u8; 32],
}

/// Own sender generations reserved on disk, per epoch (delivery guarantee
/// §16): none at or above the mark is used before the mark is durable.
pub type OwnMarks = BTreeMap<u64, u32>;

/// Makes the marks durable; `false` refuses the send.
pub type ReserveSink = Box<dyn FnMut(&OwnMarks) -> bool + Send>;

/// Generations reserved per durable write: the most a reopen skips, far
/// inside every receiver's 5,000 / 100,000 window.
pub const OWN_RESERVE_BLOCK: u32 = 256;

/// Epochs whose mark is kept.
const OWN_MARK_EPOCHS: usize = 4;

/// The one-time skip for a blob an older build wrote (no counter, no mark):
/// more than such a build sends between two ratchet persists.
pub const OWN_LEGACY_SKIP: u32 = 4_096;

/// The most one skip moves; far inside the receivers' forward limit.
pub const OWN_SKIP_MAX: u32 = 8_192;

/// Application messages this member sent in `epoch`: its own sender
/// generation there. Trails the v5 snapshot (an older reader ignores it).
#[derive(Serialize, Deserialize, Clone, Copy, Default, Debug, PartialEq, Eq)]
struct OwnSends {
    epoch: u64,
    sent: u32,
}

/// Keep the newest [`OWN_MARK_EPOCHS`] marks, never `epoch`'s own.
fn prune_marks(marks: &mut OwnMarks, epoch: u64) {
    while marks.len() > OWN_MARK_EPOCHS {
        let Some(&oldest) = marks.keys().find(|e| **e != epoch) else { break };
        marks.remove(&oldest);
    }
}

/// The write-ahead of own generations; runtime-only.
struct Reservation {
    marks: OwnMarks,
    sink: ReserveSink,
    /// The epoch already moved up to its mark in this session.
    aligned: Option<u64>,
}

/// The prior-state slot: the epoch, the pre-merge snapshot, the merged
/// commit's key, the leaves it removed, its committer (empty = unknown, a
/// v4 slot).
type PriorSlot = (u64, Vec<u8>, CommitKey, Vec<String>, String);

/// One node's live MLS membership: the provider (holding all secret state), the
/// signer built from the node's identity key, the node's own handle, and — once
/// created or joined — the group.
pub struct MlsMember {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    name: String,
    /// The PRIOR-STATE SLOT (N3 §1): the snapshot taken immediately before
    /// merging our OWN commit, the epoch it was built on, and that commit's
    /// [`CommitKey`]. It lets us REWIND when a concurrent same-epoch commit
    /// wins the tiebreak — without it, a losing committer would sit in a
    /// state nobody else shares (a silent permanent fork). Cleared as soon
    /// as the epoch moves on.
    /// The removed leaves and the committer decide a race before the
    /// digest does: a commit whose committer the other removed loses in
    /// every arrival order (an evicted device grinds its digest).
    prior: Option<PriorSlot>,
    /// The anchored identity key per roster member — the ONLY signature key
    /// a leaf added for that member may carry. `None` = no authority set
    /// (a test group, a workspace without a chain): adds go unchecked, as
    /// they did before the review 2026-08-25 finding. The engine sets it
    /// from the chain's identity table at every runtime build.
    roster_keys: Option<BTreeMap<String, Vec<u8>>>,
    /// The bounded ring of PAST epochs' exporter secrets (newest first), for
    /// the outer envelope layer only — see [`EXPORTER_RING_K`].
    exporter_ring: Vec<[u8; EXPORTER_LEN]>,
    /// WHICH epoch each ring entry belonged to, head-aligned with
    /// [`Self::exporter_ring`] (v3; a legacy snapshot restores with this
    /// empty — its old tail entries stay usable for the opening ladder but
    /// cannot be addressed by epoch). What lets a commit RESEND be sealed
    /// under the epoch it was made at (`detached_reattach.md` §7).
    exporter_ring_epochs: Vec<u64>,
    group: Option<MlsGroup>,
    /// Seats re-keyed by a merged commit - received or our own - that the
    /// caller has not taken yet ([`Self::take_rekeyed`]); runtime-only. A
    /// snapshot taken while it is non-empty holds a merge whose window
    /// reset may not be on disk. The list, not a message in flight, is
    /// what the caller drains.
    rekeyed: Vec<String>,
    /// The raw bytes of the commit the prior slot's key names, when this
    /// session saw them; runtime-only.
    slot_commit: Option<Vec<u8>>,
    /// Digests of the commits that lost against the prior slot's: each is
    /// contested once, not per copy; runtime-only.
    judged: Vec<[u8; 32]>,
    /// Contest winners not taken yet ([`Self::take_echoes`]); runtime-only.
    echoes: Vec<CommitEcho>,
    /// Own commits a contest rolled back, not taken yet; runtime-only.
    lost_own: Vec<[u8; 32]>,
    /// Own re-keys the caller has not stored yet ([`Self::commit_stored`]):
    /// no echo of them; runtime-only.
    unstored: Vec<[u8; 32]>,
    /// Seats whose re-key a rewind rolled back after the caller took it
    /// ([`Self::take_rewound`]); runtime-only.
    rewound: Vec<String>,
    /// Calls that may have moved the group state; runtime-only.
    moves: u64,
    /// Own sends in the current epoch; persisted behind the snapshot.
    own: OwnSends,
    /// The counter came with the state (false: a blob of an older build).
    own_known: bool,
    reserve: Option<Reservation>,
    /// The last reservation was refused; runtime-only.
    reserve_refused: bool,
    /// Per seat, the leaf keys that left the tree, oldest first: a
    /// KeyPackage re-keys its seat once. State of the branch, like the group.
    used_packages: UsedPackages,
}

/// Commits remembered as lost per contested epoch.
const JUDGED_MAX: usize = 256;

/// See [`MlsMember::used_packages`]; trails the own-send counter in the
/// snapshot (an older reader ignores it).
type UsedPackages = BTreeMap<String, Vec<Vec<u8>>>;

/// Used leaf keys kept per seat.
const USED_PACKAGES_MAX: usize = 64;

/// Untaken contest reports kept; a mesh-only caller never takes them.
const CONTEST_REPORTS_MAX: usize = 8;

/// The self-contained persistence blob: the provider's whole key-value map plus
/// the handles needed to rehydrate the signer and group. bincode (not JSON):
/// the storage keys are `Vec<u8>`, which JSON object keys cannot represent.
/// v2 (N4 §6.1) appends the exporter ring — bincode is positional, so the
/// version byte at offset 0 is what [`MlsMember::restore`] dispatches on;
/// never reorder the leading field.
#[derive(Serialize, Deserialize)]
struct MlsSnapshot {
    version: u8,
    name: String,
    signer_pub: Vec<u8>,
    group_id: Vec<u8>,
    storage: Vec<u8>,
    exporter_ring: Vec<[u8; EXPORTER_LEN]>,
    /// v3: the ring entries' epochs, head-aligned (bincode is positional —
    /// appended field, dispatched by the version byte).
    exporter_ring_epochs: Vec<u64>,
    /// v4: the PRIOR-STATE SLOT (N3 §1) rides the snapshot — a node that
    /// restarted between two concurrent same-epoch commits decided the
    /// tiebreak differently from one that did not (no slot = the loser's
    /// commit is refused instead of rewound onto): a silent fork among
    /// survivors (review 2026-08-25 M3). v5: the key is the digest alone,
    /// and the slot names its committer.
    prior: Option<PriorSlot>,
}

/// The v4 layout (prior slot keyed by stamp + digest).
#[derive(Serialize, Deserialize)]
struct MlsSnapshotV4 {
    version: u8,
    name: String,
    signer_pub: Vec<u8>,
    group_id: Vec<u8>,
    storage: Vec<u8>,
    exporter_ring: Vec<[u8; EXPORTER_LEN]>,
    exporter_ring_epochs: Vec<u64>,
    prior: Option<(u64, Vec<u8>, CommitKeyV4, Vec<String>)>,
}

/// The v3 layout (ring + epochs, no prior slot).
#[derive(Serialize, Deserialize)]
struct MlsSnapshotV3 {
    version: u8,
    name: String,
    signer_pub: Vec<u8>,
    group_id: Vec<u8>,
    storage: Vec<u8>,
    exporter_ring: Vec<[u8; EXPORTER_LEN]>,
    exporter_ring_epochs: Vec<u64>,
}

/// The v2 layout (ring, no epochs) — kept so every blob written before the
/// v3 bump keeps restoring; its epochs restore empty (the ladder still
/// works, epoch-addressed resends fall back to one-back).
#[derive(Serialize, Deserialize)]
struct MlsSnapshotV2 {
    version: u8,
    name: String,
    signer_pub: Vec<u8>,
    group_id: Vec<u8>,
    storage: Vec<u8>,
    exporter_ring: Vec<[u8; EXPORTER_LEN]>,
}

/// The pre-N4 blob layout (no ring) — kept so every `transport.state.mls`
/// written before the v2 bump keeps restoring, with the ring empty exactly
/// as those builds behaved.
#[derive(Serialize, Deserialize)]
struct MlsSnapshotV1 {
    version: u8,
    name: String,
    signer_pub: Vec<u8>,
    group_id: Vec<u8>,
    storage: Vec<u8>,
}

impl MlsMember {
    /// Build a member from its derived Ed25519 identity key and handle. The
    /// signer wraps the *same* key the genesis identity table anchors — the
    /// 32-byte seed and public key go in verbatim (`from_raw`), never
    /// regenerated. No group yet: the caller either [`create_group`] (founder)
    /// or [`join_from_welcome`] (joiner).
    ///
    /// [`create_group`]: MlsMember::create_group
    /// [`join_from_welcome`]: MlsMember::join_from_welcome
    pub fn new(signing_key: &SigningKey, name: &str) -> Result<MlsMember, MlsError> {
        let provider = OpenMlsRustCrypto::default();
        let signer = SignatureKeyPair::from_raw(
            SignatureScheme::ED25519,
            signing_key.to_bytes().to_vec(),
            signing_key.verifying_key().to_bytes().to_vec(),
        );
        signer
            .store(provider.storage())
            .map_err(|e| MlsError::Mls(format!("storing signer: {e:?}")))?;
        Ok(MlsMember {
            provider,
            signer,
            name: name.to_string(),
            group: None,
            prior: None,
            roster_keys: None,
            exporter_ring: Vec::new(),
            exporter_ring_epochs: Vec::new(),
            rekeyed: Vec::new(),
            slot_commit: None,
            judged: Vec::new(),
            echoes: Vec::new(),
            lost_own: Vec::new(),
            unstored: Vec::new(),
            rewound: Vec::new(),
            moves: 0,
            own: OwnSends::default(),
            own_known: true,
            reserve: None,
            reserve_refused: false,
            used_packages: UsedPackages::new(),
        })
    }

    fn credential(&self) -> CredentialWithKey {
        CredentialWithKey {
            credential: BasicCredential::new(self.name.as_bytes().to_vec()).into(),
            signature_key: self.signer.public().into(),
        }
    }

    /// The wire-serialized KeyPackage this member advertises so the founder can
    /// add it. Its private halves are already in this member's provider — the
    /// same provider must live until the Welcome is processed, then be
    /// snapshotted.
    pub fn key_package(&self) -> Result<Vec<u8>, MlsError> {
        let bundle = KeyPackage::builder()
            .build(SUITE, &self.provider, &self.signer, self.credential())
            .map_err(|e| MlsError::Mls(format!("building key package: {e:?}")))?;
        bundle
            .key_package()
            .tls_serialize_detached()
            .map_err(|e| MlsError::Wire(format!("serializing key package: {e}")))
    }

    /// Founder: create the group with this member as its sole initial leaf.
    /// Idempotent guard: a second call is a bug and errors rather than silently
    /// replacing a live group.
    pub fn create_group(&mut self) -> Result<(), MlsError> {
        if self.group.is_some() {
            return Err(MlsError::Mls("group already exists".into()));
        }
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            // ship the ratchet tree in-band so a joiner needs nothing else
            .use_ratchet_tree_extension(true)
            // NO past-epoch receive window (`max_past_epochs` stays 0): the
            // recovery re-key exists to EVICT a possibly-compromised device,
            // and past-epoch keys would let that evicted leaf keep speaking as
            // the member, authenticated, until further re-keys (pinned by
            // `the_evicted_leaf_cannot_speak_after_the_rekey`). The price: a
            // delayed pre-re-key message crossing the commit is dropped
            // (chat is ephemeral; chain blocks have catch-up; the delivery
            // guarantee's resend re-encrypts at the current epoch). Forward-
            // racing messages are covered separately by the FutureEpoch retry.
            .sender_ratchet_configuration(ratchet_window())
            .build();
        let group = MlsGroup::new(&self.provider, &self.signer, &config, self.credential())
            .map_err(|e| MlsError::Mls(format!("creating group: {e:?}")))?;
        self.group = Some(group);
        Ok(())
    }

    /// Founder: add every member from its wire KeyPackage in a single commit and
    /// return the one Welcome that covers them all (empty input → no commit,
    /// `None`). The commit itself needs no distribution: at founding the founder
    /// is the only prior member and merges it locally. Every added member
    /// processes the same Welcome.
    pub fn add_members(&mut self, key_packages: &[Vec<u8>]) -> Result<Option<Vec<u8>>, MlsError> {
        self.moves = self.moves.wrapping_add(1);
        if key_packages.is_empty() {
            return Ok(None);
        }
        let mut parsed = Vec::with_capacity(key_packages.len());
        for kp in key_packages {
            parsed.push(validated_key_package(&self.provider, kp)?);
        }
        // this add advances the epoch, so its outgoing exporter secret has
        // to enter the ring — otherwise catch-up across a founding-time add
        // hits a hole nobody can strip
        self.retire_exporter();
        let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
        let (_commit, welcome) = stage_own_commit(group, &self.provider, &self.signer, &[], &parsed)?;
        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| MlsError::Mls(format!("merging add commit: {e:?}")))?;
        let bytes = welcome
            .to_bytes()
            .map_err(|e| MlsError::Wire(format!("serializing welcome: {e}")))?;
        Ok(Some(bytes))
    }

    /// Approver: **restore** a member's seat — remove its lost leaf (found by
    /// the credential handle) and add the rejoiner's fresh KeyPackage in ONE
    /// commit. Returns `(commit, welcome)`: the commit is broadcast to the OTHER
    /// existing members (they merge it to advance the epoch and drop the old
    /// leaf), the Welcome brings the rejoiner in. The rejoiner re-derives the
    /// SAME identity from its phrase, so the new leaf's credential equals the
    /// removed one — a re-key of the same seat, not a new member (concept §3.3).
    pub fn restore_member(
        &mut self,
        member: &str,
        new_key_package: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), MlsError> {
        self.moves = self.moves.wrapping_add(1);
        let validated = validated_key_package(&self.provider, new_key_package)?;
        // the survivors' decrypt check, applied before merging: a leaf they
        // refuse would leave this node alone on the new epoch
        if let Some(roster) = &self.roster_keys {
            let leaf = validated.leaf_node();
            if leaf.credential().serialized_content() != member.as_bytes()
                || roster.get(member).map(Vec::as_slice) != Some(leaf.signature_key().as_slice())
            {
                return Err(MlsError::Wire(format!(
                    "re-key refused: leaf for {member} is not its anchored key"
                )));
            }
        }
        // the survivors refuse it too, see `used_packages`
        if self.leaf_used(member, validated.leaf_node()) {
            return Err(MlsError::Wire(format!("re-key refused: key package for {member} was used before")));
        }
        let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
        // the leaf whose credential handle is this member (its lost identity)
        let old_leaf = group
            .members()
            .find(|m| m.credential.serialized_content() == member.as_bytes())
            .map(|m| m.index)
            .ok_or_else(|| MlsError::Mls(format!("no leaf anchors {member}")))?;
        let (commit, welcome) = stage_own_commit(group, &self.provider, &self.signer, &[old_leaf], &[validated])?;
        let commit_bytes = commit
            .to_bytes()
            .map_err(|e| MlsError::Wire(format!("serializing restore commit: {e}")))?;
        // PRIOR-STATE SLOT before we merge our own commit: a concurrent
        // same-epoch commit may win the tiebreak, and then we must rewind to
        // exactly this state instead of forking the group (N3 §1)
        let me = self.name.clone();
        self.arm_prior_slot(&commit_bytes, me, vec![member.to_string()])?;
        self.retire_exporter();
        let leaves = self.leaf_keys();
        let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| MlsError::Mls(format!("merging restore commit: {e:?}")))?;
        self.retire_leaf_keys(leaves);
        self.rekeyed.push(member.to_string());
        self.unstored.push(commit_digest(&commit_bytes));
        let welcome_bytes = welcome
            .to_bytes()
            .map_err(|e| MlsError::Wire(format!("serializing restore welcome: {e}")))?;
        Ok((commit_bytes, welcome_bytes))
    }

    /// Joiner: enter the group from the founder's Welcome bytes. The ratchet
    /// tree rides the Welcome (`use_ratchet_tree_extension`), so nothing else is
    /// needed.
    pub fn join_from_welcome(&mut self, welcome_bytes: &[u8]) -> Result<(), MlsError> {
        if self.group.is_some() {
            return Err(MlsError::Mls("already in a group".into()));
        }
        let msg = MlsMessageIn::tls_deserialize_exact(welcome_bytes)
            .map_err(|e| MlsError::Wire(format!("parsing welcome: {e}")))?;
        let welcome = match msg.extract() {
            MlsMessageBodyIn::Welcome(w) => w,
            other => {
                return Err(MlsError::Wire(format!(
                    "expected a welcome, got {other:?}"
                )))
            }
        };
        // same policy as create_group: NO past-epoch receive window — the
        // eviction property of a recovery re-key outranks delayed delivery —
        // and the same widened forward window (§4.6)
        let config = MlsGroupJoinConfig::builder()
            .sender_ratchet_configuration(ratchet_window())
            .build();
        let staged = match StagedWelcome::new_from_welcome(&self.provider, &config, welcome, None) {
            Ok(staged) => staged,
            Err(WelcomeError::NoMatchingKeyPackage) => return Err(MlsError::NotForUs),
            Err(e) => return Err(MlsError::Mls(format!("staging welcome: {e:?}"))),
        };
        let group = staged
            .into_group(&self.provider)
            .map_err(|e| MlsError::Mls(format!("joining from welcome: {e:?}")))?;
        self.group = Some(group);
        Ok(())
    }

    /// Encrypt one application payload into an MLS message (wire bytes). Mutates
    /// the ratchet; the snapshot is persisted debounced. A member armed with
    /// [`MlsMember::reserve_own_sends`] never uses an own generation twice,
    /// whatever the stop (§16).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, MlsError> {
        self.moves = self.moves.wrapping_add(1);
        self.reserve_next()?;
        let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
        let out = group
            .create_message(&self.provider, &self.signer, plaintext)
            .map_err(|e| MlsError::Mls(format!("encrypting: {e:?}")))?;
        self.own.sent = self.own.sent.saturating_add(1);
        out.to_bytes()
            .map_err(|e| MlsError::Wire(format!("serializing message: {e}")))
    }

    /// Arm the write-ahead of own generations (§16) with the marks last
    /// made durable. A live member keeps its marks and alignment; only the
    /// sink is replaced.
    pub fn reserve_own_sends(&mut self, marks: OwnMarks, sink: ReserveSink) {
        match self.reserve.as_mut() {
            Some(r) => r.sink = sink,
            None => self.reserve = Some(Reservation { marks, sink, aligned: None }),
        }
    }

    /// This member's own sender generation in the current epoch.
    #[must_use]
    pub fn own_generation(&self) -> u32 {
        if self.own.epoch == self.epoch() { self.own.sent } else { 0 }
    }

    /// Whether the last reservation was refused (the disk did not take it).
    #[must_use]
    pub fn reserve_refused(&self) -> bool {
        self.reserve_refused
    }

    /// The snapshot for a clean close and its marks, for the same durable
    /// write: lowered to the exact position only where this session moved
    /// up to the mark; a mark an earlier session left above it stays.
    pub fn close_snapshot(&self) -> Result<(Vec<u8>, OwnMarks), MlsError> {
        let epoch = self.epoch();
        let own = self.own_generation();
        let (mut marks, aligned) = self.reserve.as_ref().map(|r| (r.marks.clone(), r.aligned)).unwrap_or_default();
        let mark = marks.entry(epoch).or_insert(0);
        *mark = if aligned == Some(epoch) { own } else { (*mark).max(own) };
        prune_marks(&mut marks, epoch);
        Ok((self.snapshot()?, marks))
    }

    /// Before the next own generation is used: move up to the epoch's mark
    /// once per session (a restored ratchet may lie below what was used),
    /// then make sure the generation is reserved on disk.
    fn reserve_next(&mut self) -> Result<(), MlsError> {
        let epoch = self.epoch();
        if self.own.epoch != epoch {
            self.own = OwnSends { epoch, sent: 0 };
        }
        let Some(res) = self.reserve.as_mut() else { return Ok(()) };
        if res.aligned != Some(epoch) {
            let legacy = if self.own_known { 0 } else { OWN_LEGACY_SKIP };
            let mark = res.marks.get(&epoch).copied().unwrap_or(legacy);
            let mut skip = mark.saturating_sub(self.own.sent);
            if skip > OWN_SKIP_MAX {
                tracing::warn!(epoch, mark, sent = self.own.sent, skip, cap = OWN_SKIP_MAX, "own_generation_skip_capped");
                skip = OWN_SKIP_MAX;
            }
            let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
            for _ in 0..skip {
                group
                    .create_message(&self.provider, &self.signer, b"")
                    .map_err(|e| MlsError::Mls(format!("skipping a reserved generation: {e:?}")))?;
                self.own.sent += 1;
            }
            res.aligned = Some(epoch);
            self.own_known = true;
        }
        if self.own.sent < res.marks.get(&epoch).copied().unwrap_or(0) {
            return Ok(());
        }
        let mut next = res.marks.clone();
        next.insert(epoch, (self.own.sent / OWN_RESERVE_BLOCK + 1).saturating_mul(OWN_RESERVE_BLOCK));
        prune_marks(&mut next, epoch);
        if !(res.sink)(&next) {
            if !self.reserve_refused {
                tracing::warn!(epoch, mark = next.get(&epoch).copied().unwrap_or(0), "own_generation_unreserved");
            }
            self.reserve_refused = true;
            return Err(MlsError::Reserve);
        }
        if self.reserve_refused {
            tracing::info!(epoch, "own_generation_reserved");
        }
        self.reserve_refused = false;
        res.marks = next;
        Ok(())
    }

    /// Decrypt one inbound MLS message. Application messages return the
    /// authenticated sender handle and plaintext; membership commits are merged
    /// (epoch advances); bare proposals are dropped. Mutates state — the caller must
    /// persist [`snapshot`](MlsMember::snapshot) before an application plaintext
    /// reaches the engine (write-ahead, concept §6). Untrusted input: parse and
    /// verification failures are `Err`, never panics.
    pub fn decrypt(&mut self, wire: &[u8]) -> Result<MlsIncoming, MlsError> {
        self.moves = self.moves.wrapping_add(1);
        let msg = MlsMessageIn::tls_deserialize_exact(wire)
            .map_err(|e| MlsError::Wire(format!("parsing message: {e}")))?;
        let protocol: ProtocolMessage = match msg.extract() {
            MlsMessageBodyIn::PrivateMessage(m) => m.into(),
            MlsMessageBodyIn::PublicMessage(m) => m.into(),
            other => return Err(MlsError::Wire(format!("not a group message: {other:?}"))),
        };
        let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
        // a message claiming an epoch we have NOT reached yet is not an error —
        // its re-key commit is still in flight. Nothing is consumed; the caller
        // buffers the bytes and feeds them back once a commit merges (the
        // transport's cross-epoch retry). The claimed epoch is unauthenticated
        // at this point, so the caller's buffer must be bounded.
        if protocol.epoch().as_u64() > group.epoch().as_u64() {
            return Ok(MlsIncoming::FutureEpoch);
        }
        // CONCURRENT COMMIT (N3 §1): a message built on the epoch our OWN
        // in-flight commit was built on. Both commits are valid, both nodes
        // merged their own — without a shared rule they now hold different
        // key schedules under the same epoch number, forever and silently.
        // The rule: a commit whose committer the other removed loses;
        // otherwise the lowest CommitKey (the digest) wins. We either keep
        // ours or rewind to the state ours was built on and apply theirs.
        // …and ONLY for a commit: an application message of the prior epoch
        // is a forward-secrecy question, not a race. Treating one as a
        // commit would rewind the group into a state that can still read
        // old traffic — the exact hole `max_past_epochs = 0` exists to
        // close. The content type rides in the cleartext framing header.
        if let Some((prior_epoch, _, own_key, _, _)) = &self.prior {
            if protocol.epoch().as_u64() == *prior_epoch
                && protocol.content_type() == openmls::framing::ContentType::Commit
            {
                let theirs = CommitKey::new(wire);
                // the commit we merged, re-delivered
                if *own_key == theirs || self.judged.contains(&theirs.digest) {
                    return Ok(MlsIncoming::CommitSuperseded);
                }
                let lower = theirs < *own_key;
                return self.contest(wire, lower);
            }
        }
        let processed = process_or_roll_back(group, &self.provider, protocol)?;
        let from = String::from_utf8_lossy(processed.credential().serialized_content()).into_owned();
        // a credential name is a claim; the leaf's signature key is the
        // proof - a second leaf under a roster name must not speak as it
        if let Some(roster) = &self.roster_keys {
            let key = match processed.sender() {
                Sender::Member(idx) => group.member_at(*idx).map(|m| m.signature_key),
                _ => None,
            };
            if key.is_none() || roster.get(&from) != key.as_ref() {
                return Err(MlsError::Wire(format!("sender {from} is not its anchored key")));
            }
        }
        let sender_leaf = match processed.sender() {
            Sender::Member(idx) => Some(*idx),
            _ => None,
        };
        match processed.into_content() {
            // NOTE (review 2026-07-31): application traffic must NOT clear
            // the slot. Doing so re-opened the bystander fork: a member that
            // merged the loser, then accepted one message, could no longer
            // take the winning commit and was stranded alone forever. The
            // slot is already bounded — `arm_prior_slot` runs on EVERY merge,
            // so it always points exactly one epoch back — and a replay of
            // the commit we applied is a no-op, because the tiebreak treats
            // an equal key (or the same digest) as superseded. Only a strictly
            // LOWER key of a different commit rewinds, which is precisely the
            // convergence rule.
            ProcessedMessageContent::ApplicationMessage(app) => Ok(MlsIncoming::Application {
                from,
                plaintext: app.into_bytes(),
            }),
            ProcessedMessageContent::StagedCommitMessage(staged) => {
                // WHO does this commit add, read BEFORE the merge consumes
                // it: a recovery re-key re-adds the recovered seat, and the
                // caller must reset that member's accept window in-stream
                // (see [`MlsIncoming::Commit`]).
                let readmitted: Vec<String> = staged
                    .add_proposals()
                    .map(|add| {
                        String::from_utf8_lossy(
                            add.add_proposal()
                                .key_package()
                                .leaf_node()
                                .credential()
                                .serialized_content(),
                        )
                        .into_owned()
                    })
                    .collect();
                // AUTHORIZATION, before anything is merged: a leaf added for
                // a roster member must carry that member's anchored identity
                // key — the same pairing the founder enforced at join. A
                // refusal leaves the epoch untouched (the commit was only
                // staged).
                if let Some(roster) = &self.roster_keys {
                    for add in staged.add_proposals() {
                        let leaf = add.add_proposal().key_package().leaf_node();
                        let name =
                            String::from_utf8_lossy(leaf.credential().serialized_content())
                                .into_owned();
                        let key = leaf.signature_key().as_slice();
                        if roster.get(&name).map(Vec::as_slice) != Some(key) {
                            return Err(MlsError::Wire(format!(
                                "re-key refused: leaf for {name} is not its anchored key"
                            )));
                        }
                    }
                }
                // a re-key swaps one seat's leaf, for a package that seat
                // never used (founding adds do not travel as commits)
                if staged.add_proposals().count() > 1 || staged.remove_proposals().count() > 1 {
                    return Err(MlsError::Wire("commit re-keys more than one seat".into()));
                }
                for add in staged.add_proposals() {
                    let leaf = add.add_proposal().key_package().leaf_node();
                    let name = String::from_utf8_lossy(leaf.credential().serialized_content()).into_owned();
                    if self.leaf_used(&name, leaf) {
                        return Err(MlsError::Wire(format!("re-key refused: key package for {name} was used before")));
                    }
                }
                // a REPLACED leaf keeps its seat: openmls leaves this
                // identity check to the application (`credentials_to_verify`)
                {
                    let group = self.group.as_ref().ok_or(MlsError::NoGroup)?;
                    let roster = self.roster_keys.as_ref();
                    if let Some(leaf) = staged.update_path_leaf_node() {
                        check_replacement(group, roster, sender_leaf, leaf)?;
                    }
                    for update in staged.update_proposals() {
                        let idx = match update.sender() {
                            Sender::Member(idx) => Some(*idx),
                            _ => None,
                        };
                        check_replacement(group, roster, idx, update.update_proposal().leaf_node())?;
                    }
                }
                // WHO this commit removes, read BEFORE the merge drops the
                // leaves: a later rewind must not hand the epoch to one of them
                let removed: Vec<String> = {
                    let group = self.group.as_ref().ok_or(MlsError::NoGroup)?;
                    let gone: Vec<_> = staged
                        .remove_proposals()
                        .map(|r| r.remove_proposal().removed())
                        .collect();
                    group
                        .members()
                        .filter(|m| gone.contains(&m.index))
                        .map(|m| {
                            String::from_utf8_lossy(m.credential.serialized_content()).into_owned()
                        })
                        .collect()
                };
                // the one removal the protocol makes is a seat's re-key: a
                // bare kick would let an evicted leaf evict its evictor
                if let Some(name) = removed.iter().find(|n| !readmitted.contains(n)) {
                    return Err(MlsError::Wire(format!("removal of {name} without its re-key")));
                }
                let self_removed = staged.self_removed();
                let retiring = self.exporter_secret().ok();
                let retiring_epoch = self.epoch();
                // BYSTANDERS CONVERGE TOO (review finding 2026-07-31): a node
                // that authored no commit still has to survive a race — it
                // merges whichever of two concurrent commits arrives first,
                // and without a rewind slot the loser's branch would be its
                // permanent home. Arming the slot on EVERY merge gives every
                // node the same rule as the committers.
                let rekeyed = removed.clone();
                self.arm_prior_slot(wire, from.clone(), removed)?;
                let leaves = self.leaf_keys();
                let group = self.group.as_mut().ok_or(MlsError::NoGroup)?;
                group
                    .merge_staged_commit(&self.provider, *staged)
                    .map_err(|e| MlsError::Mls(format!("merging commit: {e:?}")))?;
                self.retire_leaf_keys(leaves);
                if let Some(secret) = retiring {
                    if self.exporter_ring.first() != Some(&secret) {
                        self.exporter_ring.insert(0, secret);
                        self.exporter_ring.truncate(EXPORTER_RING_K);
                        self.exporter_ring_epochs.insert(0, retiring_epoch);
                        self.exporter_ring_epochs.truncate(EXPORTER_RING_K);
                    }
                }
                if self_removed {
                    return Ok(MlsIncoming::Evicted { by: from });
                }
                self.rekeyed.extend(rekeyed);
                Ok(MlsIncoming::Commit { readmitted })
            }
            // never stored: our commits carry their proposals inline, and
            // openmls refuses to encrypt while one is pending
            ProcessedMessageContent::ProposalMessage(_) | ProcessedMessageContent::ExternalJoinProposalMessage(_) => {
                tracing::debug!(%from, "bare_proposal=dropped");
                Ok(MlsIncoming::Proposal)
            }
        }
    }

    /// The N3 §5 gate: may a group-data change carrying `block_hash` be
    /// applied? Call this BEFORE processing such a commit — a refusal must
    /// drop the commit with the epoch untouched. Test-only until N6 wires
    /// it (see [`ChainOracle`]).
    #[cfg(test)]
    pub fn authorize_group_data(
        &self,
        oracle: &dyn ChainOracle,
        block_hash: Option<&str>,
    ) -> Result<(), GroupDataRefused> {
        let hash = block_hash.ok_or(GroupDataRefused::Unbound)?;
        if oracle.authorizes(hash) {
            Ok(())
        } else {
            Err(GroupDataRefused::NotAuthorized)
        }
    }

    /// This epoch's exporter secret — the OUTER envelope key of a kind-445
    /// event (§10.11: `ChaCha20Poly1305(exporter_secret, …)`). It
    /// authenticates nothing and grants no MLS read capability.
    pub fn exporter_secret(&self) -> Result<[u8; EXPORTER_LEN], MlsError> {
        let group = self.group.as_ref().ok_or(MlsError::NoGroup)?;
        let raw = group
            .export_secret(self.provider.crypto(), EXPORTER_LABEL, &[], EXPORTER_LEN)
            .map_err(|e| MlsError::Mls(format!("exporting secret: {e:?}")))?;
        raw.try_into()
            .map_err(|_| MlsError::Mls("exporter secret has the wrong length".into()))
    }

    /// The PAST epochs' exporter secrets still held for the outer layer,
    /// newest first (bounded by [`EXPORTER_RING_K`]).
    pub fn exporter_ring(&self) -> &[[u8; EXPORTER_LEN]] {
        &self.exporter_ring
    }

    /// Push the CURRENT epoch's exporter secret into the ring — called right
    /// before an epoch change, so the secret that just became "past" stays
    /// strippable for the outer layer.
    fn retire_exporter(&mut self) {
        let epoch = self.epoch();
        if let Ok(secret) = self.exporter_secret() {
            if self.exporter_ring.first() != Some(&secret) {
                self.exporter_ring.insert(0, secret);
                self.exporter_ring.truncate(EXPORTER_RING_K);
                self.exporter_ring_epochs.insert(0, epoch);
                self.exporter_ring_epochs.truncate(EXPORTER_RING_K);
            }
        }
    }

    /// The exporter secret of ONE specific epoch — the current one, or a
    /// ring entry whose epoch label matches (head-aligned; legacy tail
    /// entries without labels are not addressable). What an epoch-correct
    /// commit RESEND seals under (`detached_reattach.md` §7).
    pub fn exporter_for_epoch(&self, epoch: u64) -> Option<[u8; EXPORTER_LEN]> {
        if self.group.is_some() && self.epoch() == epoch {
            return self.exporter_secret().ok();
        }
        let i = self.exporter_ring_epochs.iter().position(|e| *e == epoch)?;
        self.exporter_ring.get(i).copied()
    }

    /// Snapshot the CURRENT (pre-merge) state into the prior slot, so a
    /// losing concurrent commit can be rewound (N3 §1). One level only: the
    /// slot before it is dropped, not nested.
    fn arm_prior_slot(
        &mut self,
        commit_bytes: &[u8],
        committer: String,
        removed: Vec<String>,
    ) -> Result<(), MlsError> {
        let epoch = self.epoch();
        let before = self.prior.take();
        let snapshot = match self.snapshot() {
            Ok(s) => s,
            Err(e) => {
                self.prior = before;
                return Err(e);
            }
        };
        self.prior = Some((epoch, snapshot, CommitKey::new(commit_bytes), removed, committer));
        self.slot_commit = Some(commit_bytes.to_vec());
        self.judged.clear();
        Ok(())
    }

    /// Decide a race between our merged commit and a foreign one of the
    /// same epoch, rewinding onto the foreign one if it wins. The foreign
    /// commit is applied on the state ours was built on (what every node
    /// that never saw ours does) to learn its committer and removals; if it
    /// loses, that is undone. `lower`: its digest is the lower one.
    fn contest(&mut self, wire: &[u8], lower: bool) -> Result<MlsIncoming, MlsError> {
        // TRANSACTIONAL: the frame is unauthenticated until it processes
        // (the content type is cleartext framing), so a forged one must not
        // roll this node back. DISARM first: the frame re-enters decrypt,
        // and a still-armed slot would send it straight back here.
        let Some(ours) = self.prior.take() else {
            return Err(MlsError::NoGroup);
        };
        let ours_bytes = self.slot_commit.take();
        let mut judged = std::mem::take(&mut self.judged);
        let current = self.snapshot()?;
        let ring = (self.exporter_ring.clone(), self.exporter_ring_epochs.clone());
        self.provider_swap(MlsMember::restore(&ours.1)?);
        let rekeyed = self.rekeyed.clone();
        let outcome = self.decrypt(wire);
        let theirs_win = match (&outcome, &self.prior) {
            (Ok(MlsIncoming::Commit { .. } | MlsIncoming::Evicted { .. }), Some(theirs)) => {
                // an evicted device grinds its digest: eviction decides first
                let we_evict_them = ours.3.contains(&theirs.4);
                let they_evict_us = theirs.3.contains(&ours.4);
                match (they_evict_us, we_evict_them) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => lower,
                }
            }
            _ => false,
        };
        if theirs_win {
            match outcome {
                // the winner merged — but say WHOSE work was dropped doing so
                Ok(MlsIncoming::Commit { readmitted }) => {
                    let lost = (ours.4 == self.name).then_some(ours.2.digest);
                    self.note_contest(ours.0, Some(wire.to_vec()), lost);
                    self.unlist_rekeys(rekeyed, &ours.3);
                    return Ok(MlsIncoming::CommitRewound { readmitted });
                }
                // …and if the winner removed our own leaf, that outranks it
                Ok(evicted @ MlsIncoming::Evicted { .. }) => {
                    let lost = (ours.4 == self.name).then_some(ours.2.digest);
                    self.note_contest(ours.0, None, lost);
                    self.unlist_rekeys(rekeyed, &ours.3);
                    return Ok(evicted);
                }
                _ => {}
            }
        }
        self.provider_swap(MlsMember::restore(&current)?);
        self.rekeyed = rekeyed;
        (self.exporter_ring, self.exporter_ring_epochs) = ring;
        let epoch = ours.0;
        self.prior = Some(ours);
        self.slot_commit.clone_from(&ours_bytes);
        judged.push(commit_digest(wire));
        let over = judged.len().saturating_sub(JUDGED_MAX);
        judged.drain(..over);
        self.judged = judged;
        // only a real competitor that lost earns an echo, never junk
        if matches!(outcome, Ok(MlsIncoming::Commit { .. } | MlsIncoming::Evicted { .. })) {
            self.note_contest(epoch, ours_bytes, None);
        }
        match outcome {
            Ok(MlsIncoming::Commit { .. } | MlsIncoming::Evicted { .. }) => Ok(MlsIncoming::CommitSuperseded),
            // a higher digest was never a threat: no need to say it was junk
            Err(_) | Ok(_) if !lower => Ok(MlsIncoming::CommitSuperseded),
            Err(e) => Err(e),
            Ok(other) => Err(MlsError::Wire(format!("not a commit: {other:?}"))),
        }
    }

    /// Adopt another member value's secret state (provider + signer + group)
    /// into `self`, keeping the handle. The one place group state is
    /// replaced wholesale — used by the rewind path only.
    fn provider_swap(&mut self, other: MlsMember) {
        self.provider = other.provider;
        self.signer = other.signer;
        self.group = other.group;
        self.own = other.own;
        self.used_packages = other.used_packages;
        // another branch of the epoch: move up to its mark again
        if let Some(r) = self.reserve.as_mut() {
            r.aligned = None;
        }
    }

    /// The leaf key of every seat in the tree.
    fn leaf_keys(&self) -> BTreeMap<String, Vec<u8>> {
        let leaf = |m: openmls::group::Member| {
            (String::from_utf8_lossy(m.credential.serialized_content()).into_owned(), m.encryption_key)
        };
        self.group.as_ref().map(|g| g.members().map(leaf).collect()).unwrap_or_default()
    }

    /// Whether the package behind `leaf` holds, or held, `member`'s seat on
    /// this branch.
    fn leaf_used(&self, member: &str, leaf: &LeafNode) -> bool {
        let same = |k: &Vec<u8>| *leaf.encryption_key() == k.clone().into();
        self.leaf_keys().get(member).is_some_and(same)
            || self.used_packages.get(member).is_some_and(|used| used.iter().any(same))
    }

    /// Keep the leaf keys a merge took out of the tree; `before` is the
    /// tree's [`Self::leaf_keys`] ahead of it.
    fn retire_leaf_keys(&mut self, before: BTreeMap<String, Vec<u8>>) {
        let now = self.leaf_keys();
        for (member, key) in before {
            if now.get(&member) == Some(&key) {
                continue;
            }
            let used = self.used_packages.entry(member).or_default();
            used.push(key);
            let over = used.len().saturating_sub(USED_PACKAGES_MAX);
            used.drain(..over);
        }
    }

    /// Whether the newest commit merged here re-keyed `seat`.
    #[must_use]
    pub fn newest_rekeyed(&self, seat: &str) -> bool {
        self.prior.as_ref().is_some_and(|slot| slot.3.iter().any(|s| s == seat))
    }

    /// Whether a merged re-key, or an own one's loss, waits to be taken.
    #[must_use]
    pub fn rekeys_pending(&self) -> bool {
        !self.rekeyed.is_empty() || !self.rewound.is_empty() || !self.lost_own.is_empty()
    }

    /// `false`: another commit took the epoch `commit` was made at. Only the
    /// newest contest is known; anything older reads as standing.
    #[must_use]
    pub fn commit_stands(&self, commit: &[u8]) -> bool {
        self.prior.as_ref().map_or(true, |slot| Some(slot.0) != wire_epoch(commit) || slot.2.digest == commit_digest(commit))
    }

    /// Where the group stands: two commits of one epoch differ in it.
    #[must_use]
    pub fn branch(&self) -> GroupBranch {
        GroupBranch { epoch: self.epoch(), commit: self.prior.as_ref().map(|slot| slot.2.digest) }
    }

    /// Grows with every call that may move the ratchet: a persist is owed
    /// while it differs from the value the last snapshot was taken at.
    pub fn moves(&self) -> u64 {
        self.moves
    }

    /// Take the seats re-keyed since the last call; the caller resets each.
    pub fn take_rekeyed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.rekeyed)
    }

    /// Take the winners of the contests decided since the last call. An own
    /// one not stored yet stays: others would follow into an epoch this
    /// seat may lose.
    pub fn take_echoes(&mut self) -> Vec<CommitEcho> {
        let unstored = &self.unstored;
        let (kept, out) = std::mem::take(&mut self.echoes)
            .into_iter()
            .partition(|e| unstored.contains(&commit_digest(&e.commit)));
        self.echoes = kept;
        out
    }

    /// The own re-key `digest` is on disk together with its epoch.
    pub fn commit_stored(&mut self, digest: &[u8; 32]) {
        self.unstored.retain(|d| d != digest);
    }

    /// A rewind rolled back the re-keys of `rolled_back`: one still listed
    /// in `before` is unlisted, one already taken is reported rewound.
    fn unlist_rekeys(&mut self, mut before: Vec<String>, rolled_back: &[String]) {
        let theirs = self.rekeyed.split_off(before.len().min(self.rekeyed.len()));
        for seat in rolled_back {
            match before.iter().position(|s| s == seat) {
                Some(i) => {
                    before.remove(i);
                }
                None => self.rewound.push(seat.clone()),
            }
        }
        before.extend(theirs);
        self.rekeyed = before;
    }

    /// Take the seats whose taken re-key a rewind rolled back.
    pub fn take_rewound(&mut self) -> Vec<String> {
        std::mem::take(&mut self.rewound)
    }

    /// Take the digests of this seat's own commits a contest rolled back.
    pub fn take_lost_own(&mut self) -> Vec<[u8; 32]> {
        std::mem::take(&mut self.lost_own)
    }

    /// A contest at `epoch` ended with `winner` standing.
    fn note_contest(&mut self, epoch: u64, winner: Option<Vec<u8>>, lost_own: Option<[u8; 32]>) {
        if let Some((commit, exporter)) = winner.zip(self.exporter_for_epoch(epoch)) {
            self.echoes.push(CommitEcho { epoch, commit, exporter });
            let over = self.echoes.len().saturating_sub(CONTEST_REPORTS_MAX);
            self.echoes.drain(..over);
        }
        if let Some(d) = lost_own {
            // no winner any more, stored or not
            self.echoes.retain(|e| commit_digest(&e.commit) != d);
            self.unstored.retain(|u| *u != d);
            self.lost_own.push(d);
            let over = self.lost_own.len().saturating_sub(CONTEST_REPORTS_MAX);
            self.lost_own.drain(..over);
        }
    }

    /// The anchored identity signature key per roster member (raw bytes,
    /// as `key_package_binding` reports them). Once set, a commit that adds
    /// a leaf for `member` under any OTHER key is refused before the merge:
    /// without it any current leaf could re-key any seat under a key it
    /// holds and speak as that member (review 2026-08-25, HIGH).
    pub fn set_roster_keys(&mut self, keys: BTreeMap<String, Vec<u8>>) {
        self.roster_keys = Some(keys);
        self.judged.clear();
    }

    /// Whether the group's leaves are exactly `roster`: one leaf per member,
    /// each under its anchored key. The Welcome's tree is the founder's word
    /// alone; this is what binds it to the table everyone signed.
    pub fn check_tree(&self, roster: &BTreeMap<String, Vec<u8>>) -> Result<(), MlsError> {
        let group = self.group.as_ref().ok_or(MlsError::NoGroup)?;
        let mut seen = std::collections::BTreeSet::new();
        for m in group.members() {
            let name = String::from_utf8_lossy(m.credential.serialized_content()).into_owned();
            if roster.get(&name) != Some(&m.signature_key) || !seen.insert(name.clone()) {
                return Err(MlsError::Mls(format!("leaf {name} is not an anchored seat")));
            }
        }
        if seen.len() != roster.len() {
            return Err(MlsError::Mls(format!(
                "tree has {} leaves, roster {}",
                seen.len(),
                roster.len()
            )));
        }
        Ok(())
    }

    /// This node's own handle.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether a group has been created or joined.
    pub fn has_group(&self) -> bool {
        self.group.is_some()
    }

    /// Whether a merged commit removed this node's own leaf. Survives a
    /// snapshot round trip: openmls persists the inactive group state.
    pub fn is_evicted(&self) -> bool {
        self.group.as_ref().is_some_and(|g| !g.is_active())
    }

    /// The current epoch (0 before any membership change), for dedup/debugging.
    pub fn epoch(&self) -> u64 {
        self.group.as_ref().map(|g| g.epoch().as_u64()).unwrap_or(0)
    }

    /// Serialize the entire MLS state (provider storage + handles) into an
    /// opaque blob for `transport.state`. Requires a group (only meaningful once
    /// founding sealed). The blob is always the *current* state — the caller
    /// overwrites, never appends.
    pub fn snapshot(&self) -> Result<Vec<u8>, MlsError> {
        let group = self.group.as_ref().ok_or(MlsError::NoGroup)?;
        let storage = {
            let map = self
                .provider
                .storage()
                .values
                .read()
                .map_err(|_| MlsError::Snapshot("storage lock poisoned".into()))?;
            bincode::serialize(&*map)
                .map_err(|e| MlsError::Snapshot(format!("encoding storage: {e}")))?
        };
        let snap = MlsSnapshot {
            version: SNAPSHOT_VERSION,
            name: self.name.clone(),
            signer_pub: self.signer.public().to_vec(),
            group_id: group.group_id().as_slice().to_vec(),
            storage,
            exporter_ring: self.exporter_ring.clone(),
            exporter_ring_epochs: self.exporter_ring_epochs.clone(),
            prior: self.prior.clone(),
        };
        let mut blob = bincode::serialize(&snap).map_err(|e| MlsError::Snapshot(format!("encoding snapshot: {e}")))?;
        let own = bincode::serialize(&self.own).map_err(|e| MlsError::Snapshot(format!("encoding own sends: {e}")))?;
        blob.extend_from_slice(&own);
        let used = bincode::serialize(&self.used_packages)
            .map_err(|e| MlsError::Snapshot(format!("encoding used packages: {e}")))?;
        blob.extend_from_slice(&used);
        Ok(blob)
    }

    /// Rehydrate a member from a [`snapshot`](MlsMember::snapshot) blob. Fully
    /// self-contained: the signer's private half round-trips inside the provider
    /// storage, so no external key is needed. Dispatches on the version byte
    /// at offset 0: v2 carries the exporter ring (N4 §6.1); a v1 blob (pre-N4)
    /// restores with an empty ring — past-epoch catch-up falls back to the
    /// ACK/rewind layer until the ring re-fills, exactly as those builds ran.
    pub fn restore(blob: &[u8]) -> Result<MlsMember, MlsError> {
        let mut own = OwnSends::default();
        let mut own_known = false;
        let mut used_packages = UsedPackages::new();
        let snap: MlsSnapshot = match blob.first() {
            Some(&SNAPSHOT_VERSION) => {
                let snap: MlsSnapshot = bincode::deserialize(blob)
                    .map_err(|e| MlsError::Snapshot(format!("decoding snapshot: {e}")))?;
                let head = bincode::serialized_size(&snap)
                    .ok()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(blob.len());
                if let Some(tail) = blob.get(head..).filter(|t| !t.is_empty()) {
                    own = bincode::deserialize(tail)
                        .map_err(|e| MlsError::Snapshot(format!("decoding own sends: {e}")))?;
                    own_known = true;
                    let own_len = bincode::serialized_size(&own).ok().and_then(|n| usize::try_from(n).ok());
                    if let Some(rest) = own_len.and_then(|n| tail.get(n..)).filter(|r| !r.is_empty()) {
                        used_packages = bincode::deserialize(rest)
                            .map_err(|e| MlsError::Snapshot(format!("decoding used packages: {e}")))?;
                    }
                }
                snap
            }
            Some(4) => {
                let v4: MlsSnapshotV4 = bincode::deserialize(blob)
                    .map_err(|e| MlsError::Snapshot(format!("decoding v4 snapshot: {e}")))?;
                MlsSnapshot {
                    version: SNAPSHOT_VERSION,
                    name: v4.name,
                    signer_pub: v4.signer_pub,
                    group_id: v4.group_id,
                    storage: v4.storage,
                    exporter_ring: v4.exporter_ring,
                    exporter_ring_epochs: v4.exporter_ring_epochs,
                    prior: v4.prior.map(|(epoch, snap, key, removed)| {
                        (epoch, snap, CommitKey { digest: key.digest }, removed, String::new())
                    }),
                }
            }
            Some(3) => {
                let v3: MlsSnapshotV3 = bincode::deserialize(blob)
                    .map_err(|e| MlsError::Snapshot(format!("decoding v3 snapshot: {e}")))?;
                MlsSnapshot {
                    version: SNAPSHOT_VERSION,
                    name: v3.name,
                    signer_pub: v3.signer_pub,
                    group_id: v3.group_id,
                    storage: v3.storage,
                    exporter_ring: v3.exporter_ring,
                    exporter_ring_epochs: v3.exporter_ring_epochs,
                    prior: None,
                }
            }
            Some(2) => {
                let v2: MlsSnapshotV2 = bincode::deserialize(blob)
                    .map_err(|e| MlsError::Snapshot(format!("decoding v2 snapshot: {e}")))?;
                MlsSnapshot {
                    version: SNAPSHOT_VERSION,
                    name: v2.name,
                    signer_pub: v2.signer_pub,
                    group_id: v2.group_id,
                    storage: v2.storage,
                    exporter_ring: v2.exporter_ring,
                    exporter_ring_epochs: Vec::new(),
                    prior: None,
                }
            }
            Some(1) => {
                let v1: MlsSnapshotV1 = bincode::deserialize(blob)
                    .map_err(|e| MlsError::Snapshot(format!("decoding v1 snapshot: {e}")))?;
                MlsSnapshot {
                    version: SNAPSHOT_VERSION,
                    name: v1.name,
                    signer_pub: v1.signer_pub,
                    group_id: v1.group_id,
                    storage: v1.storage,
                    exporter_ring: Vec::new(),
                    exporter_ring_epochs: Vec::new(),
                    prior: None,
                }
            }
            other => {
                return Err(MlsError::Snapshot(format!(
                    "unsupported snapshot version {other:?}"
                )));
            }
        };
        let provider = OpenMlsRustCrypto::default();
        {
            let map: HashMap<Vec<u8>, Vec<u8>> = bincode::deserialize(&snap.storage)
                .map_err(|e| MlsError::Snapshot(format!("decoding storage: {e}")))?;
            *provider
                .storage()
                .values
                .write()
                .map_err(|_| MlsError::Snapshot("storage lock poisoned".into()))? = map;
        }
        let signer =
            SignatureKeyPair::read(provider.storage(), &snap.signer_pub, SignatureScheme::ED25519)
                .ok_or_else(|| MlsError::Snapshot("signer missing from restored storage".into()))?;
        let group_id = GroupId::from_slice(&snap.group_id);
        let mut group = MlsGroup::load(provider.storage(), &group_id)
            .map_err(|e| MlsError::Snapshot(format!("loading group: {e:?}")))?
            .ok_or_else(|| MlsError::Snapshot("group missing from restored storage".into()))?;
        // an older build stored bare proposals, and a pending one mutes the seat
        group
            .clear_pending_proposals(provider.storage())
            .map_err(|e| MlsError::Snapshot(format!("clearing proposals: {e:?}")))?;
        Ok(MlsMember {
            provider,
            signer,
            name: snap.name,
            group: Some(group),
            // v4 carries the slot; older blobs restore without one
            prior: snap.prior.map(|p| (p.0, without_prior(p.1), p.2, p.3, p.4)),
            roster_keys: None,
            // v2 blobs carry the ring; a v1 blob restored it empty above
            exporter_ring: snap.exporter_ring,
            exporter_ring_epochs: snap.exporter_ring_epochs,
            rekeyed: Vec::new(),
            slot_commit: None,
            judged: Vec::new(),
            echoes: Vec::new(),
            lost_own: Vec::new(),
            unstored: Vec::new(),
            rewound: Vec::new(),
            moves: 0,
            own,
            own_known,
            reserve: None,
            reserve_refused: false,
            used_packages,
        })
    }
}

/// `blob` without the prior slot an older build nested in it, everything
/// behind the layout kept. An unreadable one is returned as it is.
fn without_prior(blob: Vec<u8>) -> Vec<u8> {
    fn cut<T: Serialize + serde::de::DeserializeOwned>(blob: &[u8], clear: impl Fn(&mut T) -> bool) -> Option<Vec<u8>> {
        let mut snap: T = bincode::deserialize(blob).ok()?;
        let head = usize::try_from(bincode::serialized_size(&snap).ok()?).ok()?;
        if !clear(&mut snap) {
            return None;
        }
        let mut out = bincode::serialize(&snap).ok()?;
        out.extend_from_slice(blob.get(head..)?);
        Some(out)
    }
    let pruned = match blob.first() {
        Some(&SNAPSHOT_VERSION) => cut::<MlsSnapshot>(&blob, |s| s.prior.take().is_some()),
        Some(4) => cut::<MlsSnapshotV4>(&blob, |s| s.prior.take().is_some()),
        _ => None,
    };
    pruned.unwrap_or(blob)
}

/// Stage one commit with exactly `removals` and `adds` as INLINE proposals
/// (a recipient needs no prior distribution) and return `(commit, welcome)`.
/// The group's proposal store takes no part in it.
fn stage_own_commit(
    group: &mut MlsGroup,
    provider: &OpenMlsRustCrypto,
    signer: &SignatureKeyPair,
    removals: &[LeafNodeIndex],
    adds: &[KeyPackage],
) -> Result<(MlsMessageOut, MlsMessageOut), MlsError> {
    let bundle = group
        .commit_builder()
        .consume_proposal_store(false)
        .force_self_update(true)
        .propose_removals(removals.iter().copied())
        .propose_adds(adds.iter().cloned())
        .load_psks(provider.storage())
        .map_err(|e| MlsError::Mls(format!("loading psks: {e:?}")))?
        // ship the ratchet tree in the Welcome so a joiner needs nothing
        // else (the group's join config may not carry the create-time flag)
        .use_ratchet_tree_extension(true)
        .build(provider.rand(), provider.crypto(), signer, |_| true)
        .map_err(|e| MlsError::Mls(format!("building commit: {e:?}")))?
        .stage_commit(provider)
        .map_err(|e| MlsError::Mls(format!("staging commit: {e:?}")))?;
    if !group.pending_commit().is_some_and(|staged| commits_exactly(staged, removals, adds)) {
        group
            .clear_pending_commit(provider.storage())
            .map_err(|e| MlsError::Mls(format!("clearing commit: {e:?}")))?;
        return Err(MlsError::Mls("own commit holds other proposals".into()));
    }
    let (commit, welcome, _group_info) = bundle.into_messages();
    let welcome = welcome.ok_or_else(|| MlsError::Mls("commit produced no welcome".into()))?;
    Ok((commit, welcome))
}

/// Whether `staged` holds these removals and adds and no other proposal.
fn commits_exactly(staged: &StagedCommit, removals: &[LeafNodeIndex], adds: &[KeyPackage]) -> bool {
    let removed: Vec<_> = staged.remove_proposals().map(|r| r.remove_proposal().removed()).collect();
    let added: Vec<_> = staged.add_proposals().map(|a| a.add_proposal().key_package().clone()).collect();
    staged.queued_proposals().count() == removals.len() + adds.len()
        && removed.len() == removals.len()
        && added.len() == adds.len()
        && removals.iter().all(|r| removed.contains(r))
        && adds.iter().all(|a| added.contains(a))
}

/// Parse and validate one wire KeyPackage (untrusted input).
fn validated_key_package(
    provider: &OpenMlsRustCrypto,
    bytes: &[u8],
) -> Result<KeyPackage, MlsError> {
    KeyPackageIn::tls_deserialize_exact(bytes)
        .map_err(|e| MlsError::Wire(format!("parsing key package: {e}")))?
        .validate(provider.crypto(), ProtocolVersion::Mls10)
        .map_err(|e| MlsError::Wire(format!("invalid key package: {e:?}")))
}

/// The identity a wire `KeyPackage` commits to: its credential identity (the
/// member handle bytes) and its signature public key. The founder uses this to
/// enforce that a joiner's KeyPackage matches the exact `(name, key)` it
/// anchored in the roster — otherwise a joiner could send a MAC-valid
/// `JoinRequest` for one handle but a KeyPackage credentialed as another, and
/// authenticate inside the group under a handle the roster does not bind
/// ("one identity, two anchors", concept §3.3). Validates the KeyPackage
/// itself (self-consistency, signature, lifetime) as a side effect.
pub fn key_package_binding(kp_bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>), MlsError> {
    let provider = OpenMlsRustCrypto::default();
    let kp = validated_key_package(&provider, kp_bytes)?;
    let leaf = kp.leaf_node();
    let identity = leaf.credential().serialized_content().to_vec();
    let sig_key = leaf.signature_key().as_slice().to_vec();
    Ok((identity, sig_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    /// The full ritual-shaped flow through the module API: founder creates,
    /// adds two members from their wire KeyPackages, each joins from the one
    /// Welcome, and all three exchange authenticated application messages.
    /// Assert a decrypted message is an application message from `who`.
    fn assert_app(incoming: MlsIncoming, who: &str, body: &[u8]) {
        match incoming {
            MlsIncoming::Application { from, plaintext } => {
                assert_eq!(from, who, "authenticated sender");
                assert_eq!(plaintext, body);
            }
            other => panic!("expected an application message, got {other:?}"),
        }
    }

    /// A second decrypt of a consumed generation is a replay with its own
    /// class - the caller must not have to read openmls's error text.
    #[test]
    fn a_replayed_ciphertext_is_stale_not_a_wire_error() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");
        let ct = founder.encrypt(b"once").expect("encrypt");
        assert_app(bob.decrypt(&ct).expect("first decrypt"), "founder", b"once");
        assert!(matches!(bob.decrypt(&ct), Err(MlsError::Stale(_))));
    }

    /// D11: every "the ratchet cannot serve that generation" answer is
    /// the same class - a resent frame after a hard restart, which the
    /// group runtime logs at debug. A real decrypt failure stays a wire
    /// error and keeps its one WARN line.
    #[test]
    fn every_out_of_bounds_generation_is_stale_not_a_wire_error() {
        let stale = |e: SecretTreeError| {
            classify_process_error::<std::convert::Infallible>(
                ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
                    MessageDecryptionError::SecretTreeError(e),
                )),
            )
        };
        for e in [
            SecretTreeError::SecretReuseError,
            SecretTreeError::TooDistantInThePast,
            SecretTreeError::TooDistantInTheFuture,
        ] {
            assert!(matches!(stale(e.clone()), MlsError::Stale(_)), "{e:?}");
        }
        assert!(matches!(
            classify_process_error::<std::convert::Infallible>(
                ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
                    MessageDecryptionError::GenerationOutOfBound,
                )),
            ),
            MlsError::Stale(_)
        ));
        // …and the genuine failure is still a wire error
        assert!(matches!(
            classify_process_error::<std::convert::Infallible>(
                ProcessMessageError::ValidationError(ValidationError::UnableToDecrypt(
                    MessageDecryptionError::AeadError,
                )),
            ),
            MlsError::Wire(_)
        ));
    }

    /// The transport hands a member its own frames back (a relay replays
    /// the day window to its publisher too): its own class, no wire error.
    #[test]
    fn an_own_frame_echoed_back_is_not_a_wire_error() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let ct = founder.encrypt(b"mine").expect("encrypt");
        assert!(matches!(founder.decrypt(&ct), Err(MlsError::OwnEcho)));
    }

    /// N4 §6.1 (the N3 §5.5 debt): the exporter ring survives the
    /// snapshot/restore cycle. Without this, a restarted node cannot strip
    /// the outer layer of any 445 sealed under a recent prior epoch and the
    /// catch-up silently degrades to the ACK/rewind layer.
    #[test]
    fn the_exporter_ring_survives_snapshot_and_restore() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("welcome");
        assert!(
            !founder.exporter_ring().is_empty(),
            "the add_members epoch change must have retired a secret into the ring"
        );
        let ring_before = founder.exporter_ring().to_vec();

        let blob = founder.snapshot().expect("snapshot");
        let restored = MlsMember::restore(&blob).expect("restore");
        assert_eq!(
            restored.exporter_ring(),
            ring_before.as_slice(),
            "the ring must round-trip through the snapshot"
        );
    }

    /// A pre-N4 (version-1) snapshot blob still restores — with an empty
    /// ring, exactly the old behavior. The version byte is the first byte of
    /// the blob; nothing else about the v1 layout is reinterpreted.
    #[test]
    fn a_legacy_v1_snapshot_blob_still_restores_with_an_empty_ring() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("welcome");

        let v2_blob = founder.snapshot().expect("snapshot");
        let snap: MlsSnapshot = bincode::deserialize(&v2_blob).expect("decode own snapshot");
        let v1_blob = bincode::serialize(&MlsSnapshotV1 {
            version: 1,
            name: snap.name,
            signer_pub: snap.signer_pub,
            group_id: snap.group_id,
            storage: snap.storage,
        })
        .expect("encode v1 twin");

        let restored = MlsMember::restore(&v1_blob).expect("a v1 blob must restore");
        assert!(
            restored.exporter_ring().is_empty(),
            "a legacy blob carries no ring — it re-fills as epochs advance"
        );
        assert_eq!(restored.name(), "founder");
    }

    /// A pair with `founder` armed against an in-memory "disk" of marks.
    fn armed_pair() -> (MlsMember, MlsMember, std::sync::Arc<std::sync::Mutex<OwnMarks>>) {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder.add_members(&[bob.key_package().expect("bob kp")]).expect("add").expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");
        let disk = std::sync::Arc::new(std::sync::Mutex::new(OwnMarks::new()));
        arm(&mut founder, &disk);
        (founder, bob, disk)
    }

    fn arm(m: &mut MlsMember, disk: &std::sync::Arc<std::sync::Mutex<OwnMarks>>) {
        let marks = disk.lock().expect("disk").clone();
        let disk = disk.clone();
        m.reserve_own_sends(
            marks,
            Box::new(move |m: &OwnMarks| {
                *disk.lock().expect("disk") = m.clone();
                true
            }),
        );
    }

    /// Gap 10 (§16): a hard kill restores the ratchet from the last persist;
    /// the next send must use a generation above every one used before, so
    /// a receiver that read them all still opens it.
    #[test]
    fn a_hard_kill_never_reuses_an_own_generation() {
        let (mut founder, mut bob, disk) = armed_pair();
        let persisted = founder.snapshot().expect("snapshot");
        for i in 0..(OWN_RESERVE_BLOCK + 44) {
            let ct = founder.encrypt(format!("m{i}").as_bytes()).expect("encrypt");
            bob.decrypt(&ct).expect("bob reads every one");
        }
        drop(founder);
        let mut reopened = MlsMember::restore(&persisted).expect("restore the last persist");
        arm(&mut reopened, &disk);
        let started = std::time::Instant::now();
        let ct = reopened.encrypt(b"after").expect("encrypt");
        eprintln!("realign_took={:?}", started.elapsed());
        assert_app(bob.decrypt(&ct).expect("a fresh generation, not a spent one"), "founder", b"after");
    }

    /// A clean close stores the exact position: the reopen spends nothing.
    #[test]
    fn a_clean_close_reopens_without_a_jump() {
        let (mut founder, mut bob, disk) = armed_pair();
        for _ in 0..3 {
            let ct = founder.encrypt(b"x").expect("encrypt");
            bob.decrypt(&ct).expect("read");
        }
        let (blob, exact) = founder.close_snapshot().expect("close snapshot");
        assert_eq!(exact.get(&founder.epoch()), Some(&3), "the exact position");
        *disk.lock().expect("disk") = exact;
        let mut reopened = MlsMember::restore(&blob).expect("restore");
        arm(&mut reopened, &disk);
        let ct = reopened.encrypt(b"y").expect("encrypt");
        assert_app(bob.decrypt(&ct).expect("read"), "founder", b"y");
        assert_eq!(reopened.own_generation(), 4, "no generation burnt");
    }

    /// Re-review 1: a session that never sent closes without lowering the
    /// mark below what an earlier, hard-killed session used.
    #[test]
    fn a_close_without_sends_keeps_the_mark_of_a_killed_session() {
        let (mut founder, mut bob, disk) = armed_pair();
        for _ in 0..10 {
            let ct = founder.encrypt(b"x").expect("encrypt");
            bob.decrypt(&ct).expect("read");
        }
        let persisted = founder.snapshot().expect("the last persist");
        for _ in 0..90 {
            let ct = founder.encrypt(b"y").expect("encrypt");
            bob.decrypt(&ct).expect("read");
        }
        drop(founder);
        let mut second = MlsMember::restore(&persisted).expect("restore");
        arm(&mut second, &disk);
        let (blob, marks) = second.close_snapshot().expect("a clean close, nothing sent");
        *disk.lock().expect("disk") = marks;
        let mut third = MlsMember::restore(&blob).expect("restore");
        arm(&mut third, &disk);
        let ct = third.encrypt(b"z").expect("encrypt");
        assert_app(bob.decrypt(&ct).expect("never a spent generation"), "founder", b"z");
    }

    /// Re-review 2: a reopen on a losing branch aligns there; when the
    /// winning commit arrives again and the contest rewinds onto it, the
    /// epoch is aligned anew, so the sends made on the winner before the
    /// crash are not reused.
    #[test]
    fn a_rewind_after_a_reopen_aligns_the_winning_branch_again() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let dave_again = MlsMember::new(&key(5), "dave").expect("dave again");
        let disk = std::sync::Arc::new(std::sync::Mutex::new(OwnMarks::new()));
        let (commit_a, _w) = alice.restore_member("carol", &carol_again.key_package().expect("kp")).expect("a");
        let (commit_b, _w) = bob.restore_member("dave", &dave_again.key_package().expect("kp")).expect("b");
        // the loser is the one whose commit has the higher digest
        let a_loses = CommitKey::new(&commit_b) < CommitKey::new(&commit_a);
        let (mut loser, winner_commit) = if a_loses { (alice, commit_b) } else { (bob, commit_a) };
        arm(&mut loser, &disk);
        let on_losing_branch = loser.snapshot().expect("persisted on the losing branch");
        founder.decrypt(&winner_commit).expect("founder takes the winner");
        assert!(matches!(loser.decrypt(&winner_commit).expect("contest"), MlsIncoming::CommitRewound { .. }));
        for _ in 0..20 {
            let ct = loser.encrypt(b"on the winner").expect("encrypt");
            founder.decrypt(&ct).expect("founder reads");
        }
        drop(loser);
        let mut reopened = MlsMember::restore(&on_losing_branch).expect("restore");
        arm(&mut reopened, &disk);
        reopened.encrypt(b"aligns on the losing branch").expect("encrypt");
        assert!(matches!(reopened.decrypt(&winner_commit).expect("contest again"), MlsIncoming::CommitRewound { .. }));
        let ct = reopened.encrypt(b"after the rewind").expect("encrypt");
        match founder.decrypt(&ct).expect("never a spent generation") {
            MlsIncoming::Application { plaintext, .. } => assert_eq!(plaintext, b"after the rewind"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// Re-review 4: the first open after an upgrade restores a blob with no
    /// counter and finds no mark; generations the older build used after
    /// its last persist are skipped once.
    #[test]
    fn a_legacy_blob_skips_once_past_what_the_older_build_may_have_used() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder.add_members(&[bob.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");
        let blob = founder.snapshot().expect("snapshot");
        let snap: MlsSnapshot = bincode::deserialize(&blob).expect("head");
        let head = usize::try_from(bincode::serialized_size(&snap).expect("size")).expect("fits");
        let legacy = blob[..head].to_vec();
        for _ in 0..300 {
            let ct = founder.encrypt(b"older build").expect("encrypt");
            bob.decrypt(&ct).expect("read");
        }
        drop(founder);
        let mut upgraded = MlsMember::restore(&legacy).expect("a legacy blob restores");
        let disk = std::sync::Arc::new(std::sync::Mutex::new(OwnMarks::new()));
        arm(&mut upgraded, &disk);
        let ct = upgraded.encrypt(b"first send of the new build").expect("encrypt");
        assert_app(bob.decrypt(&ct).expect("never a spent generation"), "founder", b"first send of the new build");
        assert!(upgraded.own_generation() > OWN_LEGACY_SKIP, "skipped once: {}", upgraded.own_generation());
    }

    /// Re-review 5: a skip is capped; the send goes on after the capped
    /// skip instead of grinding toward the receivers' forward limit.
    #[test]
    fn a_skip_beyond_the_cap_is_capped_and_the_send_goes_on() {
        let (founder, mut bob, disk) = armed_pair();
        let epoch = founder.epoch();
        *disk.lock().expect("disk") = OwnMarks::from([(epoch, 90_000)]);
        let blob = founder.snapshot().expect("snapshot");
        drop(founder);
        let mut reopened = MlsMember::restore(&blob).expect("restore");
        arm(&mut reopened, &disk);
        let ct = reopened.encrypt(b"after the cap").expect("the send goes on");
        assert_eq!(reopened.own_generation(), OWN_SKIP_MAX + 1);
        assert_app(bob.decrypt(&ct).expect("inside the forward window"), "founder", b"after the cap");
    }

    /// Re-review 6: the close keeps only the newest epochs' marks.
    #[test]
    fn the_close_keeps_the_newest_marks_only() {
        let (mut founder, _bob, disk) = armed_pair();
        founder.encrypt(b"x").expect("encrypt");
        let epoch = founder.epoch();
        *disk.lock().expect("disk") = (1..=6).map(|e| (epoch + 100 + e, 9)).collect();
        let blob = founder.snapshot().expect("snapshot");
        let mut reopened = MlsMember::restore(&blob).expect("restore");
        arm(&mut reopened, &disk);
        let (_, marks) = reopened.close_snapshot().expect("close");
        assert!(marks.len() <= 4, "{marks:?}");
        assert!(marks.contains_key(&epoch), "the current epoch's mark stays: {marks:?}");
    }

    /// A refused reservation refuses the send: no unreserved generation.
    #[test]
    fn a_refused_reservation_refuses_the_send() {
        let (mut founder, _bob, _disk) = armed_pair();
        founder.reserve_own_sends(OwnMarks::new(), Box::new(|_: &OwnMarks| false));
        assert!(founder.encrypt(b"x").is_err());
    }

    /// The snapshot keeps its v5 shape for an older reader: the own counter
    /// rides behind it, and a blob without it restores.
    #[test]
    fn the_own_counter_trails_the_v5_snapshot() {
        let (mut founder, _bob, _disk) = armed_pair();
        founder.encrypt(b"x").expect("encrypt");
        let blob = founder.snapshot().expect("snapshot");
        let snap: MlsSnapshot = bincode::deserialize(&blob).expect("an older reader takes it");
        assert_eq!(snap.version, 5);
        let head = usize::try_from(bincode::serialized_size(&snap).expect("size")).expect("fits");
        assert!(blob.len() > head, "the counter trails");
        let restored = MlsMember::restore(&blob[..head]).expect("a blob without it restores");
        assert_eq!(restored.own_generation(), 0);
        assert_eq!(MlsMember::restore(&blob).expect("restore").own_generation(), 1);
    }

    /// Delivery guarantee §4.6 (V5): a receiver must survive a FORWARD jump
    /// far beyond openmls's default `maximum_forward_distance = 1000` — a
    /// deaf leg can swallow thousands of sender-ratchet generations (every
    /// send advances it, delivered or not) and the first message after the
    /// heal arrives with that whole gap at once. With the default config
    /// this decrypt fails and the leg is dead forever.
    #[test]
    fn a_forward_jump_beyond_the_old_default_window_still_decrypts() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");

        // 3000 sends into the void (a deaf queue) — only the last arrives
        let mut last = Vec::new();
        for _ in 0..3000 {
            last = founder.encrypt(b"into the void").expect("encrypt");
        }
        assert_app(
            bob.decrypt(&last).expect("a >1000-generation jump must decrypt"),
            "founder",
            b"into the void",
        );
    }

    /// §4.6 backward window (the 2026-07-28 live validation): the deaf
    /// window's server-stored ORIGINALS arrive after the receiver already
    /// consumed the fresh resends — generations far BEHIND its ratchet.
    /// The default tolerance of 5 discarded them (`TooDistantInThePast`)
    /// and forced every late frame onto the next resend backoff.
    #[test]
    fn frames_far_behind_the_ratchet_still_decrypt_after_the_heal() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");

        // 100 originals go into the (deaf) queue; the RESEND of the last
        // one is consumed first, advancing bob's ratchet far past them
        let originals: Vec<Vec<u8>> =
            (0..100).map(|i| founder.encrypt(format!("msg-{i}").as_bytes()).expect("encrypt")).collect();
        let resend = founder.encrypt(b"resend of the tail").expect("encrypt resend");
        assert_app(bob.decrypt(&resend).expect("the fresh resend decrypts"), "founder", b"resend of the tail");
        // …then the queue delivers the stored originals: ~100 generations
        // behind, every one must still decrypt (old default: discard at >5)
        assert_app(
            bob.decrypt(&originals[0]).expect("a 100-generation-late original decrypts"),
            "founder",
            b"msg-0",
        );
        assert_app(
            bob.decrypt(&originals[50]).expect("mid-window late original decrypts"),
            "founder",
            b"msg-50",
        );
    }

    #[test]
    fn founder_adds_two_members_and_all_three_chat() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");

        founder.create_group().expect("create group");
        let kps = vec![
            bob.key_package().expect("bob kp"),
            cara.key_package().expect("cara kp"),
        ];
        let welcome = founder.add_members(&kps).expect("add").expect("a welcome");

        let mut bob = bob;
        let mut cara = cara;
        bob.join_from_welcome(&welcome).expect("bob joins");
        cara.join_from_welcome(&welcome).expect("cara joins");

        // founder → the others
        let ct = founder.encrypt(b"agenda: fix the fence").expect("encrypt");
        for m in [&mut bob, &mut cara] {
            assert_app(m.decrypt(&ct).expect("decrypt"), "founder", b"agenda: fix the fence");
        }

        // a member → founder
        let ct = bob.encrypt(b"+1").expect("encrypt");
        assert_app(founder.decrypt(&ct).expect("decrypt"), "bob", b"+1");
    }

    /// Recovery (concept §3.3): an existing member removes a lost member's leaf
    /// and adds its RE-DERIVED KeyPackage in one commit. The other members merge
    /// the commit; the rejoiner joins from the welcome; the re-keyed seat chats;
    /// and the old, removed leaf is locked out of the new epoch.
    #[test]
    fn restore_member_rekeys_the_seat_and_the_rejoiner_chats() {
        let (mut founder, mut bob, mut cara) = three_seats();

        // bob lost its workspace; a fresh node re-derives the SAME identity (key 2)
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let bob2_kp = bob2.key_package().expect("bob2 kp");

        // cara (an existing member, NOT the founder) approves: remove old bob + add bob2
        let (commit, welcome2) = cara.restore_member("bob", &bob2_kp).expect("restore");

        // every OTHER existing member merges the commit to advance the epoch
        match founder.decrypt(&commit).expect("founder processes the restore commit") {
            MlsIncoming::Commit { .. } => {}
            other => panic!("expected a commit, got {other:?}"),
        }
        // the rejoiner joins from the welcome
        let mut bob2 = bob2;
        bob2.join_from_welcome(&welcome2).expect("bob2 joins");

        // the re-keyed seat is live in both directions
        let ct = bob2.encrypt(b"back from the dead").expect("enc");
        assert_app(founder.decrypt(&ct).expect("dec"), "bob", b"back from the dead");
        assert_app(cara.decrypt(&ct).expect("dec"), "bob", b"back from the dead");
        let ct = founder.encrypt(b"welcome back bob").expect("enc");
        assert_app(bob2.decrypt(&ct).expect("dec"), "founder", b"welcome back bob");

        // the OLD bob leaf was removed — the new-epoch message shows up only as
        // an opaque future-epoch header (no plaintext, no authentication), and
        // even fed the very commit that removed it, the stale leaf never
        // reaches an epoch that would decrypt it: the lock-out holds
        match bob.decrypt(&ct) {
            Ok(MlsIncoming::FutureEpoch) => {}
            other => panic!("expected an opaque future-epoch hold, got {other:?}"),
        }
        let _ = bob.decrypt(&commit); // removal commit: unprocessable or self-removing
        assert!(
            !matches!(bob.decrypt(&ct), Ok(MlsIncoming::Application { .. })),
            "the removed leaf is locked out of the new epoch"
        );
    }

    /// A Welcome for ANOTHER KeyPackage of the same seat (an earlier,
    /// aborted attempt's) is classified and consumes nothing: the member
    /// still joins from its own Welcome afterwards.
    #[test]
    fn a_welcome_for_another_key_package_is_not_for_us_and_consumes_nothing() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let welcome_first = {
            let first = MlsMember::new(&key(2), "bob").expect("first attempt");
            founder
                .add_members(&[first.key_package().expect("kp")])
                .expect("add")
                .expect("welcome")
        };
        let mut second = MlsMember::new(&key(2), "bob").expect("second attempt");
        let kp_second = second.key_package().expect("kp");
        match second.join_from_welcome(&welcome_first) {
            Err(MlsError::NotForUs) => {}
            other => panic!("expected NotForUs, got {other:?}"),
        }
        let (_commit, welcome_second) = founder
            .restore_member("bob", &kp_second)
            .expect("restore");
        second
            .join_from_welcome(&welcome_second)
            .expect("joins from its own welcome");
    }

    /// **Cross-epoch delivery, forward direction.** A message encrypted at an
    /// epoch the receiver has NOT reached yet (its re-key commit is still in
    /// flight) classifies as [`MlsIncoming::FutureEpoch`] — the transport
    /// buffers it and retries after the commit merges instead of dropping it —
    /// and the SAME ciphertext decrypts normally once the epoch caught up.
    #[test]
    fn a_future_epoch_message_classifies_for_retry_and_decrypts_after_the_commit() {
        let (mut founder, _bob, mut cara) = three_seats();

        // bob's seat is re-keyed by cara → cara is at N+1, the founder still at N
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (commit, _welcome2) =
            cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        let ct = cara.encrypt(b"raced ahead of the commit").expect("enc");

        // ❶ ahead of the commit: classified for retry, not dropped as an error
        match founder.decrypt(&ct) {
            Ok(MlsIncoming::FutureEpoch) => {}
            other => panic!("expected FutureEpoch, got {other:?}"),
        }
        // ❷ the commit lands …
        match founder.decrypt(&commit).expect("merge the commit") {
            MlsIncoming::Commit { .. } => {}
            other => panic!("expected a commit, got {other:?}"),
        }
        // ❸ … and the SAME ciphertext now decrypts, sender authenticated
        assert_app(
            founder.decrypt(&ct).expect("decrypts at the caught-up epoch"),
            "cara",
            b"raced ahead of the commit",
        );
    }

    /// Two re-keys at one epoch: alice re-keys carol, bob dave; the founder
    /// a bystander. `(founder, alice, bob, commit_a, commit_b, a_wins)`.
    fn crossed_rekeys() -> (MlsMember, MlsMember, MlsMember, Vec<u8>, Vec<u8>, bool) {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let dave_again = MlsMember::new(&key(5), "dave").expect("dave again");
        let (commit_a, _w) = alice.restore_member("carol", &carol_again.key_package().expect("kp")).expect("a");
        let (commit_b, _w) = bob.restore_member("dave", &dave_again.key_package().expect("kp")).expect("b");
        let a_wins = CommitKey::new(&commit_a) < CommitKey::new(&commit_b);
        (founder, alice, bob, commit_a, commit_b, a_wins)
    }

    /// F3: the committer took its re-key; losing the contest names it as
    /// rewound, and only the winner's seat as re-keyed.
    #[test]
    fn a_committer_learns_its_taken_rekey_was_rewound() {
        let (_, mut alice, mut bob, commit_a, commit_b, a_wins) = crossed_rekeys();
        let (loser, wire, lost_seat, won_seat) =
            if a_wins { (&mut bob, &commit_a, "dave", "carol") } else { (&mut alice, &commit_b, "carol", "dave") };
        assert_eq!(loser.take_rekeyed(), vec![lost_seat.to_string()]);
        assert!(matches!(loser.decrypt(wire).expect("contest"), MlsIncoming::CommitRewound { .. }));
        assert_eq!(loser.take_rewound(), vec![lost_seat.to_string()]);
        assert_eq!(loser.take_rekeyed(), vec![won_seat.to_string()]);
    }

    /// F3 on a bystander that merged and took the losing re-key first.
    #[test]
    fn a_bystander_learns_its_taken_rekey_was_rewound() {
        let (mut founder, _, _, commit_a, commit_b, a_wins) = crossed_rekeys();
        let (lost_wire, won_wire, lost_seat, won_seat) =
            if a_wins { (&commit_b, &commit_a, "dave", "carol") } else { (&commit_a, &commit_b, "carol", "dave") };
        assert!(matches!(founder.decrypt(lost_wire).expect("merge"), MlsIncoming::Commit { .. }));
        assert_eq!(founder.take_rekeyed(), vec![lost_seat.to_string()]);
        assert!(matches!(founder.decrypt(won_wire).expect("contest"), MlsIncoming::CommitRewound { .. }));
        assert_eq!(founder.take_rewound(), vec![lost_seat.to_string()]);
        assert_eq!(founder.take_rekeyed(), vec![won_seat.to_string()]);
    }

    /// A losing re-key nobody took yet is simply no longer listed.
    #[test]
    fn an_untaken_rewound_rekey_is_dropped_not_reported() {
        let (mut founder, _, _, commit_a, commit_b, a_wins) = crossed_rekeys();
        let (lost_wire, won_wire, won_seat) =
            if a_wins { (&commit_b, &commit_a, "carol") } else { (&commit_a, &commit_b, "dave") };
        assert!(matches!(founder.decrypt(lost_wire).expect("merge"), MlsIncoming::Commit { .. }));
        assert!(matches!(founder.decrypt(won_wire).expect("contest"), MlsIncoming::CommitRewound { .. }));
        assert!(founder.take_rewound().is_empty());
        assert_eq!(founder.take_rekeyed(), vec![won_seat.to_string()]);
    }

    /// Every merged re-key - received or committed - stays listed until the
    /// caller takes it; a contested commit that loses lists nothing.
    #[test]
    fn a_merged_rekey_stays_listed_until_taken() {
        let (mut founder, _bob, mut cara) = three_seats();
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (commit, _w) = cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        assert_eq!(cara.take_rekeyed(), vec!["bob".to_string()], "the committer lists its own re-key");
        assert!(!founder.rekeys_pending());
        founder.decrypt(&commit).expect("merge");
        assert!(founder.rekeys_pending());
        assert_eq!(founder.take_rekeyed(), vec!["bob".to_string()]);
        assert!(!founder.rekeys_pending(), "taken once");
    }

    /// **Security: the EVICTED device cannot keep speaking.** The recovery
    /// re-key exists to evict a possibly-compromised lost device. A message the
    /// removed leaf encrypts at its OLD epoch must be rejected by every
    /// survivor — keeping past-epoch receive keys around (`max_past_epochs`)
    /// would let the stolen device keep speaking as the member, authenticated,
    /// for an unbounded wall-clock window (epochs only advance on re-keys).
    #[test]
    fn the_evicted_leaf_cannot_speak_after_the_rekey() {
        let (mut founder, mut bob, mut cara) = three_seats();

        // bob's (compromised) device is evicted by the recovery re-key
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (commit, _welcome2) =
            cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        match founder.decrypt(&commit).expect("merge") {
            MlsIncoming::Commit { .. } => {}
            other => panic!("expected a commit, got {other:?}"),
        }

        // the stolen device keeps encrypting at its old epoch — every survivor
        // (the re-keyer AND a member that merged the broadcast commit) must
        // reject it, never attribute it to the member
        let stolen = bob.encrypt(b"i was evicted but still talk").expect("enc");
        assert!(
            !matches!(founder.decrypt(&stolen), Ok(MlsIncoming::Application { .. })),
            "a survivor that merged the re-key must reject the evicted leaf's sends"
        );
        let stolen = bob.encrypt(b"second try").expect("enc");
        assert!(
            !matches!(cara.decrypt(&stolen), Ok(MlsIncoming::Application { .. })),
            "the re-keying coordinator must reject the evicted leaf's sends"
        );
    }

    /// **A snapshot this build writes is one v0.1.2 reads.** The layout of
    /// `MlsSnapshot` in v0.1.2 (`git show v0.1.2:crates/molt-net/src/mls.rs`),
    /// copied field for field: a rollback to the released build must restore
    /// every ratchet this one persisted. Bump the version only with a plan
    /// for the downgrade.
    #[test]
    fn a_snapshot_of_this_build_decodes_as_v0_1_2() {
        #[derive(Serialize, Deserialize)]
        struct V012 {
            version: u8,
            name: String,
            signer_pub: Vec<u8>,
            group_id: Vec<u8>,
            storage: Vec<u8>,
            exporter_ring: Vec<[u8; EXPORTER_LEN]>,
            exporter_ring_epochs: Vec<u64>,
            prior: Option<PriorSlot>,
        }
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let mut cara = MlsMember::new(&key(3), "cara").expect("cara");
        founder.create_group().expect("create");
        let welcome = founder
            .add_members(&[bob.key_package().expect("kp"), cara.key_package().expect("kp")])
            .expect("add")
            .expect("welcome");
        cara.join_from_welcome(&welcome).expect("cara joins");
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        let blob = cara.snapshot().expect("snapshot");
        let old: V012 = bincode::deserialize(&blob).expect("v0.1.2 decodes it");
        assert_eq!(old.version, 5, "v0.1.2 accepts version 5 only");
        assert!(old.prior.is_some());
        let head = bincode::serialize(&old).expect("bytes");
        assert!(blob.starts_with(&head), "v0.1.2 reads every field it knows");
        // an older reader takes the counter and ignores what follows it
        let own: OwnSends = bincode::deserialize(&blob[head.len()..]).expect("the own counter trails (§16)");
        let own = bincode::serialize(&own).expect("bytes").len();
        let used: UsedPackages = bincode::deserialize(&blob[head.len() + own..]).expect("then the used packages");
        assert_eq!(bincode::serialize(&used).expect("bytes").len(), blob.len() - head.len() - own);
    }

    /// **The prior slot survives a snapshot round trip (M3).** A node that
    /// restarted between two concurrent same-epoch commits must decide the
    /// tiebreak exactly like one that did not — else survivors fork.
    #[test]
    fn the_prior_slot_survives_snapshot_and_restore() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");
        founder.create_group().expect("create");
        let welcome = founder
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
            ])
            .expect("add")
            .expect("welcome");
        let mut cara = cara;
        cara.join_from_welcome(&welcome).expect("cara joins");
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (_commit, _) = cara
            .restore_member("bob", &bob2.key_package().expect("kp"))
            .expect("restore");
        assert!(cara.prior.is_some(), "the committer armed its slot");
        let blob = cara.snapshot().expect("snapshot");
        let restored = MlsMember::restore(&blob).expect("restore");
        assert_eq!(
            restored.prior.as_ref().map(|p| (p.0, p.2, p.3.clone(), p.4.clone())),
            cara.prior.as_ref().map(|p| (p.0, p.2, p.3.clone(), p.4.clone())),
            "epoch, key, removed leaves and committer ride the snapshot"
        );
        assert_eq!(cara.prior.as_ref().map(|p| p.4.as_str()), Some("cara"));
        // and a pre-v4 blob still restores, without a slot
        let v3 = MlsSnapshotV3 {
            version: 3,
            name: "cara".into(),
            signer_pub: cara.signer.public().to_vec(),
            group_id: cara.group.as_ref().expect("group").group_id().as_slice().to_vec(),
            storage: bincode::deserialize::<MlsSnapshot>(&blob).expect("v4").storage,
            exporter_ring: cara.exporter_ring.clone(),
            exporter_ring_epochs: cara.exporter_ring_epochs.clone(),
        };
        let old = MlsMember::restore(&bincode::serialize(&v3).expect("v3 bytes")).expect("v3");
        assert!(old.prior.is_none());
        // a v4 blob keeps its slot; its stamp is dropped, the digest stays
        let v5: MlsSnapshot = bincode::deserialize(&blob).expect("v5");
        assert_eq!(v5.version, 5);
        let v4 = MlsSnapshotV4 {
            version: 4,
            name: v5.name,
            signer_pub: v5.signer_pub,
            group_id: v5.group_id,
            storage: v5.storage,
            exporter_ring: v5.exporter_ring,
            exporter_ring_epochs: v5.exporter_ring_epochs,
            prior: v5.prior.map(|(e, snap, k, removed, _)| {
                (e, snap, CommitKeyV4 { _created_at: 1_760_000_000, digest: k.digest }, removed)
            }),
        };
        let old = MlsMember::restore(&bincode::serialize(&v4).expect("v4 bytes")).expect("v4");
        assert_eq!(
            old.prior.as_ref().map(|p| (p.0, p.2, p.3.clone(), p.4.clone())),
            cara.prior.as_ref().map(|p| (p.0, p.2, p.3.clone(), String::new())),
            "a v4 slot restores under its digest, its committer unknown"
        );
    }

    /// **A leaf added under a key that is not the member's anchored identity
    /// key is refused before the merge.** Any current leaf could otherwise
    /// re-key any seat under a key it holds and speak as that member
    /// (review 2026-08-25, HIGH). A re-key under the genuine key merges.
    #[test]
    fn an_added_leaf_must_carry_the_anchored_identity_key() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");
        founder.create_group().expect("create");
        let welcome = founder
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
            ])
            .expect("add")
            .expect("welcome");
        let mut cara = cara;
        cara.join_from_welcome(&welcome).expect("cara joins");
        founder.set_roster_keys(honest_roster());

        // the genuine re-key (bob's new device, same identity) merges
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (commit, _) = cara
            .restore_member("bob", &bob2.key_package().expect("kp"))
            .expect("restore");
        assert!(matches!(founder.decrypt(&commit), Ok(MlsIncoming::Commit { .. })));
        let epoch = founder.epoch();

        // cara re-keys bob's seat under HER OWN fresh key: refused, epoch untouched
        let mallory = MlsMember::new(&key(9), "bob").expect("mallory as bob");
        let (forged, _) = cara
            .restore_member("bob", &mallory.key_package().expect("kp"))
            .expect("cara can build it");
        assert!(
            founder.decrypt(&forged).is_err(),
            "a leaf for bob under a foreign key is refused"
        );
        assert_eq!(founder.epoch(), epoch, "nothing merged");
    }

    /// The committer refuses the leaf the survivors would refuse: with the
    /// roster armed, a re-key whose KeyPackage is not the seat's own name
    /// and anchored key never merges locally, so it cannot strand the
    /// committer alone on an epoch nobody else takes.
    #[test]
    fn restore_member_refuses_a_leaf_the_roster_does_not_anchor() {
        let (mut cara, _bob) = {
            let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
            let bob = MlsMember::new(&key(2), "bob").expect("bob");
            let cara = MlsMember::new(&key(3), "cara").expect("cara");
            founder.create_group().expect("create");
            let welcome = founder
                .add_members(&[bob.key_package().expect("kp"), cara.key_package().expect("kp")])
                .expect("add")
                .expect("welcome");
            let mut cara = cara;
            cara.join_from_welcome(&welcome).expect("cara joins");
            (cara, bob)
        };
        cara.set_roster_keys(honest_roster());
        let epoch = cara.epoch();
        let foreign = MlsMember::new(&key(9), "bob").expect("foreign key");
        assert!(cara
            .restore_member("bob", &foreign.key_package().expect("kp"))
            .is_err());
        let renamed = MlsMember::new(&key(1), "founder").expect("another seat");
        assert!(cara
            .restore_member("bob", &renamed.key_package().expect("kp"))
            .is_err());
        assert_eq!(cara.epoch(), epoch, "nothing merged");
        let genuine = MlsMember::new(&key(2), "bob").expect("bob2");
        cara.restore_member("bob", &genuine.key_package().expect("kp"))
            .expect("the seat's own key re-keys");
    }

    /// A founder that slips a second leaf named "bob" under its own key into
    /// the founding tree: the tree fails the roster check, and once the
    /// roster keys are armed that leaf cannot speak as bob - neither an
    /// application message nor a commit. The genuine bob still can.
    #[test]
    fn a_rogue_leaf_under_a_roster_name_cannot_speak() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");
        let rogue = MlsMember::new(&key(9), "bob").expect("rogue bob");
        founder.create_group().expect("create");
        let honest_roster = honest_roster();
        let welcome = founder
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
                rogue.key_package().expect("rogue kp"),
            ])
            .expect("add")
            .expect("welcome");
        let (mut bob, mut cara, mut rogue) = (bob, cara, rogue);
        for m in [&mut bob, &mut cara, &mut rogue] {
            m.join_from_welcome(&welcome).expect("joins");
        }
        assert!(
            cara.check_tree(&honest_roster).is_err(),
            "a tree with a leaf the roster does not anchor is refused"
        );
        cara.set_roster_keys(honest_roster.clone());

        let forged = rogue.encrypt(b"I resign").expect("encrypt");
        assert!(cara.decrypt(&forged).is_err(), "the rogue leaf cannot speak as bob");
        let genuine = bob.encrypt(b"+1").expect("encrypt");
        assert_app(cara.decrypt(&genuine).expect("bob speaks"), "bob", b"+1");

        let epoch = cara.epoch();
        let cara_kp = MlsMember::new(&key(3), "cara")
            .expect("cara2")
            .key_package()
            .expect("kp");
        let (commit, _) = rogue
            .restore_member("cara", &cara_kp)
            .expect("the rogue can build a commit");
        assert!(cara.decrypt(&commit).is_err(), "nor can it commit");
        assert_eq!(cara.epoch(), epoch, "nothing merged");

        // the honest tree passes
        let mut f2 = MlsMember::new(&key(1), "founder").expect("founder");
        f2.create_group().expect("create");
        let w2 = f2
            .add_members(&[
                MlsMember::new(&key(2), "bob").expect("b").key_package().expect("kp"),
                MlsMember::new(&key(3), "cara").expect("c").key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        drop(w2);
        f2.check_tree(&honest_roster).expect("the honest tree matches the roster");
        let mut short = honest_roster;
        short.remove("cara");
        assert!(f2.check_tree(&short).is_err(), "a leaf beyond the roster is refused");
    }

    /// founder, bob and cara in one group, every one of them joined
    fn three_seats() -> (MlsMember, MlsMember, MlsMember) {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        let mut cara = MlsMember::new(&key(3), "cara").expect("cara");
        founder.create_group().expect("create");
        let welcome = founder
            .add_members(&[bob.key_package().expect("kp"), cara.key_package().expect("kp")])
            .expect("add")
            .expect("welcome");
        bob.join_from_welcome(&welcome).expect("bob joins");
        cara.join_from_welcome(&welcome).expect("cara joins");
        (founder, bob, cara)
    }

    /// founder, bob, cara and dave in one group
    fn four_seats() -> [MlsMember; 4] {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        let mut cara = MlsMember::new(&key(3), "cara").expect("cara");
        let mut dave = MlsMember::new(&key(4), "dave").expect("dave");
        let welcome = founder
            .add_members(&[bob.key_package().expect("kp"), cara.key_package().expect("kp"), dave.key_package().expect("kp")])
            .expect("add")
            .expect("welcome");
        for m in [&mut bob, &mut cara, &mut dave] {
            m.join_from_welcome(&welcome).expect("join");
        }
        [founder, bob, cara, dave]
    }

    /// `m`'s bare proposal to update its own leaf.
    fn bare_update(m: &mut MlsMember) -> Vec<u8> {
        let group = m.group.as_mut().expect("group");
        let (p, _) = group
            .propose_self_update(&m.provider, &m.signer, LeafNodeParameters::default())
            .expect("propose");
        p.to_bytes().expect("bytes")
    }

    /// Put a bare proposal into `m`'s store, as older builds did.
    fn store_bare(m: &mut MlsMember, wire: &[u8]) {
        let protocol: ProtocolMessage = match MlsMessageIn::tls_deserialize_exact(wire).expect("parse").extract() {
            MlsMessageBodyIn::PrivateMessage(msg) => msg.into(),
            other => panic!("not a private message: {other:?}"),
        };
        let group = m.group.as_mut().expect("group");
        match group.process_message(&m.provider, protocol).expect("process").into_content() {
            ProcessedMessageContent::ProposalMessage(p) => {
                group.store_pending_proposal(m.provider.storage(), *p).expect("store");
            }
            other => panic!("not a proposal: {other:?}"),
        }
    }

    /// `m` commits a fresh leaf of its own and merges it.
    fn self_update(m: &mut MlsMember) -> Vec<u8> {
        let group = m.group.as_mut().expect("group");
        let commit = group
            .self_update(&m.provider, &m.signer, LeafNodeParameters::default())
            .expect("update")
            .into_messages()
            .0
            .to_bytes()
            .expect("bytes");
        group.merge_pending_commit(&m.provider).expect("merge");
        commit
    }

    fn reopened(m: &MlsMember) -> MlsMember {
        MlsMember::restore(&m.snapshot().expect("snapshot")).expect("restore")
    }

    /// The prior slot inside the prior slot of `m`'s own snapshot.
    fn nested(m: &MlsMember) -> Option<PriorSlot> {
        let blob = &m.prior.as_ref().expect("armed").1;
        match blob[0] {
            4 => {
                let v4: MlsSnapshotV4 = bincode::deserialize(blob).expect("v4");
                v4.prior.map(|(e, s, k, r)| (e, s, CommitKey { digest: k.digest }, r, String::new()))
            }
            _ => bincode::deserialize::<MlsSnapshot>(blob).expect("v5").prior,
        }
    }

    /// A snapshot holds one prior state, however many commits were merged.
    #[test]
    fn snapshots_do_not_nest() {
        let [mut founder, _, mut cara, _] = four_seats();
        let mut sizes = Vec::new();
        for _ in 0..12 {
            founder.decrypt(&self_update(&mut cara)).expect("founder merges");
            assert!(nested(&founder).is_none());
            sizes.push(founder.snapshot().expect("snap").len());
        }
        assert!(sizes[11] < sizes[1] * 2, "snapshot grows per commit: {sizes:?}");
    }

    /// A nested blob of an older build opens with its one prior state, whose
    /// own-send counter stays.
    #[test]
    fn a_restore_prunes_a_nested_prior() {
        let [mut founder, _, mut cara, _] = four_seats();
        founder.decrypt(&self_update(&mut cara)).expect("merge");
        founder.encrypt(b"counted").expect("send");
        let (own, inner) = (founder.own, founder.snapshot().expect("nesting blob"));
        founder.decrypt(&self_update(&mut cara)).expect("merge");
        founder.prior.as_mut().expect("armed").1 = inner.clone();
        assert!(nested(&founder).is_some(), "the older build's shape");
        let again = reopened(&founder);
        assert!(nested(&again).is_none());
        let slot = again.prior.as_ref().expect("the one level stays");
        assert_eq!((slot.0, slot.2), founder.prior.as_ref().map(|p| (p.0, p.2)).expect("armed"));
        let back = MlsMember::restore(&slot.1).expect("the pruned state opens");
        assert!(back.own_known && back.own == own && back.epoch() == slot.0);
        // the same for a prior state written as v4
        let v5: MlsSnapshot = bincode::deserialize(&inner).expect("v5");
        let v4 = MlsSnapshotV4 {
            version: 4,
            name: v5.name,
            signer_pub: v5.signer_pub,
            group_id: v5.group_id,
            storage: v5.storage,
            exporter_ring: v5.exporter_ring,
            exporter_ring_epochs: v5.exporter_ring_epochs,
            prior: v5.prior.map(|(e, s, k, r, _)| (e, s, CommitKeyV4 { _created_at: 1, digest: k.digest }, r)),
        };
        founder.prior.as_mut().expect("armed").1 = bincode::serialize(&v4).expect("v4 bytes");
        assert!(nested(&founder).is_some());
        let again = reopened(&founder);
        assert!(nested(&again).is_none());
        MlsMember::restore(&again.prior.expect("slot").1).expect("the pruned v4 state opens");
    }

    /// A seat that reopens before, between and after two crossed commits
    /// ends where one that never closed does.
    #[test]
    fn a_reopen_at_any_point_keeps_the_rewind() {
        for cuts in 0..8u8 {
            let (mut founder, mut alice, mut bob, commit_a, commit_b, a_wins) = crossed_rekeys();
            let cut = |m: MlsMember, at: u8| if cuts & at == 0 { m } else { reopened(&m) };
            let (lost, won) = if a_wins { (&commit_b, &commit_a) } else { (&commit_a, &commit_b) };
            founder = cut(founder, 1);
            assert!(matches!(founder.decrypt(lost).expect("merge"), MlsIncoming::Commit { .. }));
            founder = cut(founder, 2);
            assert!(matches!(founder.decrypt(won).expect("contest"), MlsIncoming::CommitRewound { .. }));
            founder = cut(founder, 4);
            assert!(matches!(founder.decrypt(lost).expect("late copy"), MlsIncoming::CommitSuperseded));
            let (winner, who) = if a_wins { (&mut alice, "alice") } else { (&mut bob, "bob") };
            let m = winner.encrypt(b"on the winner").expect("send");
            assert_app(founder.decrypt(&m).expect("reads"), who, b"on the winner");
        }
    }

    /// A commit that lost its contest is contested once; its copies are
    /// superseded without another rewind, until a new commit is merged.
    #[test]
    fn a_lost_commit_is_contested_once() {
        let (mut founder, mut alice, mut bob, commit_a, commit_b, a_wins) = crossed_rekeys();
        let (lost, won) = if a_wins { (&commit_b, &commit_a) } else { (&commit_a, &commit_b) };
        founder.decrypt(won).expect("merge");
        for round in 0..3 {
            assert!(matches!(founder.decrypt(lost).expect("loser"), MlsIncoming::CommitSuperseded));
            let echoed = founder.take_echoes().len();
            assert_eq!(echoed, usize::from(round == 0), "round {round} contested");
        }
        // junk of that epoch is judged once too
        let junk = garbled(lost);
        assert!(!matches!(founder.decrypt(&junk), Ok(MlsIncoming::Commit { .. } | MlsIncoming::CommitRewound { .. })));
        assert!(matches!(founder.decrypt(&junk), Ok(MlsIncoming::CommitSuperseded)));
        assert_eq!(founder.judged.len(), 2);
        founder.decrypt(&self_update(if a_wins { &mut alice } else { &mut bob })).expect("the next epoch");
        assert!(founder.judged.is_empty());
    }

    /// `wire` with its last ciphertext byte flipped: the framing and the
    /// sender data still open, the content does not authenticate.
    fn garbled(wire: &[u8]) -> Vec<u8> {
        let mut out = wire.to_vec();
        *out.last_mut().expect("a frame") ^= 1;
        out
    }

    /// `m` with its state moved onto `name`'s leaf: its frames carry that
    /// leaf's keys and generations under `m`'s own signature.
    fn on_leaf_of(m: &MlsMember, name: &str) -> MlsMember {
        fn moved(v: &mut serde_json::Value, leaf: u32) {
            match v {
                serde_json::Value::Object(o) => {
                    for (k, v) in o.iter_mut() {
                        if k == "own_index" {
                            *v = leaf.into();
                        } else {
                            moved(v, leaf);
                        }
                    }
                }
                serde_json::Value::Array(a) => a.iter_mut().for_each(|v| moved(v, leaf)),
                _ => {}
            }
        }
        let group = m.group.as_ref().expect("group");
        let leaf =
            group.members().find(|l| l.credential.serialized_content() == name.as_bytes()).expect("leaf").index.u32();
        let mut out = reopened(m);
        for (k, v) in out.provider.storage().values.write().expect("storage").iter_mut() {
            if k.starts_with(b"OwnLeafNodeIndex") {
                *v = serde_json::to_vec(&leaf).expect("leaf");
            } else if k.starts_with(b"MessageSecrets") {
                let mut secrets = serde_json::from_slice(v).expect("secrets");
                moved(&mut secrets, leaf);
                *v = serde_json::to_vec(&secrets).expect("secrets");
            }
        }
        out.group = MlsGroup::load(out.provider.storage(), group.group_id()).expect("load");
        out
    }

    /// The last of `n` messages `m` sends.
    fn nth_send(m: &mut MlsMember, n: usize) -> Vec<u8> {
        let mut last = Vec::new();
        for _ in 0..n {
            last = m.encrypt(b"far ahead").expect("send");
        }
        last
    }

    /// A frame whose content does not open moves no ratchet: neither the
    /// sender's earlier frames nor the real frame of that generation are lost.
    #[test]
    fn a_frame_that_does_not_open_moves_no_ratchet() {
        let [mut founder, mut bob, _, _] = four_seats();
        let early = bob.encrypt(b"early").expect("send");
        let late = nth_send(&mut bob, 5_100);
        assert!(matches!(founder.decrypt(&garbled(&late)), Err(MlsError::Wire(_))));
        assert_app(founder.decrypt(&early).expect("still in the window"), "bob", b"early");
        assert_app(founder.decrypt(&late).expect("its key is still there"), "bob", b"far ahead");
    }

    /// A frame signed by another seat than its leaf names moves no ratchet,
    /// neither in memory nor in the next snapshot.
    #[test]
    fn a_frame_under_another_seats_signature_moves_no_ratchet() {
        let [mut founder, mut bob, _, dave] = four_seats();
        let early = bob.encrypt(b"early").expect("send");
        let foreign = nth_send(&mut on_leaf_of(&dave, "bob"), 5_100);
        assert!(matches!(founder.decrypt(&foreign), Err(MlsError::Wire(_))));
        let mut again = reopened(&founder);
        assert_app(again.decrypt(&early).expect("stored state unmoved"), "bob", b"early");
        assert_app(founder.decrypt(&early).expect("live state unmoved"), "bob", b"early");
    }

    /// Around refused frames, late frames still open and spent ones stay spent.
    #[test]
    fn a_refused_frame_leaves_order_and_replay_as_they_were() {
        let [mut founder, mut bob, _, _] = four_seats();
        let sent: Vec<_> = (0..6u8).map(|i| bob.encrypt(&[i]).expect("send")).collect();
        for i in [3u8, 0, 5, 1] {
            let wire = &sent[usize::from(i)];
            assert!(matches!(founder.decrypt(&garbled(wire)), Err(MlsError::Wire(_))));
            assert_app(founder.decrypt(wire).expect("opens"), "bob", &[i]);
            for w in [wire, &garbled(wire)] {
                assert!(matches!(founder.decrypt(w), Err(MlsError::Stale(_))), "spent stays spent");
            }
        }
        let mut again = reopened(&founder);
        for m in [&mut founder, &mut again] {
            assert!(matches!(m.decrypt(&sent[3]), Err(MlsError::Stale(_))));
            assert_app(m.decrypt(&sent[2]).expect("a late one"), "bob", &[2]);
            assert_app(m.decrypt(&sent[4]).expect("a late one"), "bob", &[4]);
        }
        let reply = founder.encrypt(b"and sends").expect("send");
        assert_app(bob.decrypt(&reply).expect("opens"), "founder", b"and sends");
    }

    /// What a refused frame costs, by jump and window (run by hand).
    #[test]
    #[ignore = "measurement"]
    fn cost_of_a_refused_frame() {
        let time = |f: &mut dyn FnMut()| {
            let t = std::time::Instant::now();
            f();
            t.elapsed().as_micros()
        };
        for window in [0usize, 5_000] {
            let [mut founder, mut bob, _, _] = four_seats();
            if window > 0 {
                founder.decrypt(&nth_send(&mut bob, window)).expect("fill the window");
            }
            for jump in [1usize, 1_000, 10_000, 90_000] {
                let mut far = reopened(&bob);
                let wire = nth_send(&mut far, jump);
                let bad = garbled(&wire);
                let bad_us = time(&mut || assert!(founder.decrypt(&bad).is_err()));
                let mut honest = reopened(&founder);
                let good_us = time(&mut || assert!(honest.decrypt(&wire).is_ok()));
                eprintln!("window={window} jump={jump} refused_us={bad_us} honest_us={good_us}");
            }
        }
    }

    /// A member's bare proposal is dropped: its receivers go on sending.
    #[test]
    fn a_bare_proposal_is_not_stored() {
        let [mut founder, mut bob, mut cara, _] = four_seats();
        let p = bare_update(&mut cara);
        assert!(matches!(bob.decrypt(&p), Ok(MlsIncoming::Proposal)));
        let m = bob.encrypt(b"still here").expect("bob can still send");
        assert_app(founder.decrypt(&m).expect("reads"), "bob", b"still here");
    }

    /// A state saved with a stored proposal opens with an empty store and
    /// keeps its place in the group.
    #[test]
    fn a_restore_clears_stored_proposals() {
        let [mut founder, mut bob, mut cara, _] = four_seats();
        let p = bare_update(&mut cara);
        store_bare(&mut bob, &p);
        assert!(bob.encrypt(b"muted").is_err(), "a stored proposal blocks sending");
        let mut again = MlsMember::restore(&bob.snapshot().expect("snap")).expect("restore");
        let m = again.encrypt(b"back").expect("sends again");
        assert_app(founder.decrypt(&m).expect("reads"), "bob", b"back");
        let m = founder.encrypt(b"hello").expect("encrypt");
        assert_app(again.decrypt(&m).expect("reads"), "founder", b"hello");
        // gone from the storage as well, not only from the loaded group
        let id = again.group.as_ref().expect("group").group_id().clone();
        let group = MlsGroup::load(again.provider.storage(), &id).expect("load").expect("group");
        assert!(!group.has_pending_proposals());
    }

    /// `m`'s bare proposal to remove `name`.
    fn bare_removal(m: &mut MlsMember, name: &str) -> Vec<u8> {
        let group = m.group.as_mut().expect("group");
        let leaf = group.members().find(|l| l.credential.serialized_content() == name.as_bytes()).expect("leaf").index;
        let (p, _) = group.propose_remove_member(&m.provider, &m.signer, leaf).expect("propose");
        p.to_bytes().expect("bytes")
    }

    fn names(m: &MlsMember) -> std::collections::BTreeSet<String> {
        let group = m.group.as_ref().expect("group");
        group.members().map(|l| String::from_utf8_lossy(l.credential.serialized_content()).into_owned()).collect()
    }

    /// A re-key commits its own seat's swap and nothing from the store: the
    /// other seats merge it and all of them read each other.
    #[test]
    fn a_rekey_takes_nothing_from_the_proposal_store() {
        let [mut founder, _, mut cara, mut dave] = four_seats();
        let p = bare_removal(&mut cara, "dave");
        store_bare(&mut founder, &p);
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        let (rekey, welcome) = founder.restore_member("bob", &bob.key_package().expect("kp")).expect("re-key");
        assert!(matches!(dave.decrypt(&rekey), Ok(MlsIncoming::Commit { .. })), "dave follows");
        assert!(matches!(cara.decrypt(&rekey), Ok(MlsIncoming::Commit { .. })), "cara follows");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let m = founder.encrypt(b"all here").expect("the store is empty after the merge");
        for seat in [&mut bob, &mut cara, &mut dave] {
            assert_app(seat.decrypt(&m).expect("reads"), "founder", b"all here");
        }
    }

    /// The founder's add commits the named seats and nothing from the store.
    #[test]
    fn an_add_takes_nothing_from_the_proposal_store() {
        let [mut founder, _, mut cara, _] = four_seats();
        let p = bare_removal(&mut cara, "dave");
        store_bare(&mut founder, &p);
        let eve = MlsMember::new(&key(5), "eve").expect("eve");
        founder.add_members(&[eve.key_package().expect("kp")]).expect("add");
        assert_eq!(names(&founder), ["bob", "cara", "dave", "eve", "founder"].map(String::from).into());
    }

    /// The check before our own merge: the intended set passes, one
    /// proposal more, fewer or other does not.
    #[test]
    fn an_own_commit_holds_exactly_what_was_asked() {
        let [mut founder, _, mut cara, _] = four_seats();
        let p = bare_update(&mut cara);
        store_bare(&mut founder, &p);
        let kp = |k: u8, name: &str| {
            let m = MlsMember::new(&key(k), name).expect("member");
            let bytes = m.key_package().expect("kp");
            validated_key_package(&m.provider, &bytes).expect("valid")
        };
        let (bob, eve) = ([kp(2, "bob")], [kp(5, "eve")]);
        let group = founder.group.as_mut().expect("group");
        let leaf = |g: &MlsGroup, name: &str| {
            g.members().find(|l| l.credential.serialized_content() == name.as_bytes()).expect("leaf").index
        };
        let (old_bob, dave) = (leaf(group, "bob"), leaf(group, "dave"));
        stage_own_commit(group, &founder.provider, &founder.signer, &[old_bob], &bob).expect("staged");
        let staged = group.pending_commit().expect("staged");
        assert!(commits_exactly(staged, &[old_bob], &bob));
        assert!(!commits_exactly(staged, &[], &bob));
        assert!(!commits_exactly(staged, &[dave], &bob));
        assert!(!commits_exactly(staged, &[old_bob], &eve));
        group.clear_pending_commit(founder.provider.storage()).expect("clear");
        // one that takes the stored update along
        group
            .commit_builder()
            .propose_removals([old_bob])
            .propose_adds(bob.clone())
            .load_psks(founder.provider.storage())
            .expect("psks")
            .build(founder.provider.rand(), founder.provider.crypto(), &founder.signer, |_| true)
            .expect("build")
            .stage_commit(&founder.provider)
            .expect("stage");
        assert!(!commits_exactly(group.pending_commit().expect("staged"), &[old_bob], &bob));
    }

    fn honest_roster() -> BTreeMap<String, Vec<u8>> {
        [(1u8, "founder"), (2, "bob"), (3, "cara")]
            .into_iter()
            .map(|(k, n)| (n.to_string(), key(k).verifying_key().to_bytes().to_vec()))
            .collect()
    }

    fn as_bob(signature_key: &[u8]) -> CredentialWithKey {
        CredentialWithKey {
            credential: BasicCredential::new(b"bob".to_vec()).into(),
            signature_key: signature_key.to_vec().into(),
        }
    }

    /// **A commit's update path cannot rename the committer's leaf.**
    /// openmls leaves the identity check of a replaced leaf to the
    /// application (`credentials_to_verify`): cara re-keying her own leaf
    /// as "bob" would otherwise hold a second bob leaf (audit 2026-10, HIGH).
    #[test]
    fn an_update_path_cannot_rename_the_committers_leaf() {
        let (mut founder, mut bob, mut cara) = three_seats();
        founder.set_roster_keys(honest_roster());
        let epoch = founder.epoch();

        // under a fresh key: the roster refuses it
        let k9 = key(9);
        let fresh = SignatureKeyPair::from_raw(
            SignatureScheme::ED25519,
            k9.to_bytes().to_vec(),
            k9.verifying_key().to_bytes().to_vec(),
        );
        let group = cara.group.as_mut().expect("group");
        let (commit, _, _) = group
            .self_update_with_new_signer(
                &cara.provider,
                &cara.signer,
                NewSignerBundle { signer: &fresh, credential_with_key: as_bob(fresh.public()) },
                LeafNodeParameters::default(),
            )
            .expect("cara can build it")
            .into_messages();
        group.clear_pending_commit(cara.provider.storage()).expect("clear");
        let commit = commit.to_bytes().expect("bytes");
        assert!(founder.decrypt(&commit).is_err(), "a fresh-key bob leaf is refused");
        assert_eq!(founder.epoch(), epoch, "nothing merged");

        // under her own key, at a node with no roster armed: still refused
        let own = as_bob(cara.signer.public());
        let group = cara.group.as_mut().expect("group");
        let (commit, _, _) = group
            .self_update(
                &cara.provider,
                &cara.signer,
                LeafNodeParameters::builder().with_credential_with_key(own).build(),
            )
            .expect("cara can build it")
            .into_messages();
        group.clear_pending_commit(cara.provider.storage()).expect("clear");
        let commit = commit.to_bytes().expect("bytes");
        assert!(bob.decrypt(&commit).is_err(), "a renamed leaf is refused");
        assert_eq!(bob.epoch(), epoch, "nothing merged");

        // a plain self-update keeps its name and merges
        let group = cara.group.as_mut().expect("group");
        let (commit, _, _) = group
            .self_update(&cara.provider, &cara.signer, LeafNodeParameters::default())
            .expect("self update")
            .into_messages();
        let commit = commit.to_bytes().expect("bytes");
        assert!(matches!(founder.decrypt(&commit), Ok(MlsIncoming::Commit { .. })));
    }

    /// The same rename carried by an Update PROPOSAL that an honest member
    /// commits: the leaf it installs is checked like an update path's.
    #[test]
    fn an_update_proposal_cannot_rename_the_proposers_leaf() {
        let (mut founder, mut bob, mut cara) = three_seats();
        bob.set_roster_keys(honest_roster());
        let epoch = bob.epoch();
        let renamed = as_bob(cara.signer.public());
        let group = cara.group.as_mut().expect("group");
        let (proposal, _) = group
            .propose_self_update(
                &cara.provider,
                &cara.signer,
                LeafNodeParameters::builder().with_credential_with_key(renamed).build(),
            )
            .expect("cara can propose it");
        let proposal = proposal.to_bytes().expect("bytes");
        // stored by hand: `decrypt` keeps no bare proposal
        store_bare(&mut founder, &proposal);
        store_bare(&mut bob, &proposal);
        let group = founder.group.as_mut().expect("group");
        let (commit, _, _) = group
            .commit_to_pending_proposals(&founder.provider, &founder.signer)
            .expect("founder commits it");
        let commit = commit.to_bytes().expect("bytes");
        assert!(bob.decrypt(&commit).is_err(), "the renamed leaf is refused");
        assert_eq!(bob.epoch(), epoch, "nothing merged");
    }

    /// **A re-delivered copy of the commit already merged is a no-op** -
    /// never a rewind and re-merge (audit 2026-10, MEDIUM).
    #[test]
    fn a_redelivered_copy_of_the_merged_commit_is_a_no_op() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let (commit, _) = alice
            .restore_member("carol", &carol_again.key_package().expect("kp"))
            .expect("alice re-keys carol");
        assert!(matches!(bob.decrypt(&commit), Ok(MlsIncoming::Commit { .. })));
        let m1 = bob.encrypt(b"one").expect("encrypt");
        assert_app(alice.decrypt(&m1).expect("m1"), "bob", b"one");
        for round in 0..3 {
            assert!(
                matches!(bob.decrypt(&commit), Ok(MlsIncoming::CommitSuperseded)),
                "round {round}: the merged commit again"
            );
        }
        let m2 = bob.encrypt(b"two").expect("encrypt");
        assert_app(alice.decrypt(&m2).expect("m2"), "bob", b"two");
    }

    /// **Concurrent commits converge on the LOWER DIGEST in every arrival
    /// order, and a re-delivered copy changes nothing** (audit #9, decided
    /// 2026-10-11). No carrier stamp enters the order; the runtime twin
    /// `the_carrier_stamp_never_picks_the_commit_winner` varies the stamps.
    #[test]
    fn concurrent_commits_converge_on_the_lower_digest_in_every_arrival_order() {
        use sha2::Digest as _;
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let mut chris = MlsMember::new(&key(6), "chris").expect("chris");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                chris.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        for m in [&mut alice, &mut bob, &mut chris] {
            m.join_from_welcome(&welcome).expect("join");
        }
        let (commit_a, _) = alice
            .restore_member("carol", &MlsMember::new(&key(4), "carol").expect("c").key_package().expect("kp"))
            .expect("alice commits");
        let (commit_b, _) = bob
            .restore_member("dave", &MlsMember::new(&key(5), "dave").expect("d").key_package().expect("kp"))
            .expect("bob commits");
        let a_wins = sha2::Sha256::digest(&commit_a) < sha2::Sha256::digest(&commit_b);
        let blobs = [alice.snapshot(), bob.snapshot(), chris.snapshot()].map(|s| s.expect("snapshot"));

        for committers_first in [true, false] {
            for bystander_a_first in [true, false] {
                let [mut a, mut b, mut c] = blobs.clone().map(|s| MlsMember::restore(&s).expect("restore"));
                let ctx = format!("committers first {committers_first}, bystander a-first {bystander_a_first}");
                let order = if bystander_a_first { [&commit_a, &commit_b] } else { [&commit_b, &commit_a] };
                if !committers_first {
                    for wire in order {
                        c.decrypt(wire).expect("bystander takes both");
                    }
                }
                let to_a = a.decrypt(&commit_b).expect("a takes b");
                let to_b = b.decrypt(&commit_a).expect("b takes a");
                if a_wins {
                    assert!(matches!(to_a, MlsIncoming::CommitSuperseded), "{ctx}: {to_a:?}");
                    assert!(matches!(to_b, MlsIncoming::CommitRewound { .. }), "{ctx}: {to_b:?}");
                } else {
                    assert!(matches!(to_a, MlsIncoming::CommitRewound { .. }), "{ctx}: {to_a:?}");
                    assert!(matches!(to_b, MlsIncoming::CommitSuperseded), "{ctx}: {to_b:?}");
                }
                if committers_first {
                    for wire in order {
                        c.decrypt(wire).expect("bystander takes both");
                    }
                }
                // re-delivered copies of either commit change nothing
                for m in [&mut a, &mut b, &mut c] {
                    for _ in 0..2 {
                        let _ = m.decrypt(&commit_a);
                        let _ = m.decrypt(&commit_b);
                    }
                }
                let (winner, others): (&mut MlsMember, [&mut MlsMember; 2]) =
                    if a_wins { (&mut a, [&mut b, &mut c]) } else { (&mut b, [&mut a, &mut c]) };
                let who = winner.name.clone();
                let probe = winner.encrypt(b"one group").expect("probe");
                for m in others {
                    assert_app(m.decrypt(&probe).unwrap_or_else(|e| panic!("{ctx}: {e}")), &who, b"one group");
                }
            }
        }
    }

    /// **An evicted leaf cannot undo its eviction with a lower-keyed commit.**
    /// The prior slot stays armed until the next epoch change: the evicted
    /// device published a same-epoch commit that won the tiebreak and every
    /// survivor rewound onto it (review 2026-08-25, HIGH). A digest is
    /// grindable, so the test grinds one.
    #[test]
    fn an_evicted_leaf_cannot_undo_its_eviction_with_a_lower_keyed_commit() {
        let (mut founder, mut bob, mut cara) = three_seats();

        // the re-key evicts bob's old device at stamp 100
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (rekey, _) = cara
            .restore_member("bob", &bob2.key_package().expect("kp"))
            .expect("restore");
        assert!(matches!(founder.decrypt(&rekey), Ok(MlsIncoming::Commit { .. })));
        let epoch = founder.epoch();

        // the evicted device, still at the old epoch, grinds a commit with a
        // LOWER digest that evicts its evictor
        let old_device = bob.snapshot().expect("snapshot");
        let undo = (0..4096)
            .find_map(|_| {
                let undo = kick(&mut MlsMember::restore(&old_device).expect("restore"), "cara");
                (CommitKey::new(&undo) < CommitKey::new(&rekey)).then_some(undo)
            })
            .expect("a lower digest within 4096 tries");
        let outcome = founder.decrypt(&undo);
        assert!(
            !matches!(outcome, Ok(MlsIncoming::CommitRewound { .. })),
            "a removed leaf must not win the epoch: {outcome:?}"
        );
        assert_eq!(founder.epoch(), epoch, "the re-key stands");
        let stolen = bob.encrypt(b"still here?").expect("enc");
        assert!(!matches!(founder.decrypt(&stolen), Ok(MlsIncoming::Application { .. })));
    }

    /// **B2: the device a re-key replaced is told so.** The old device
    /// merges the commit that removes its own leaf: that is `Evicted`, never
    /// a plain `Commit`, and it survives a snapshot round trip. A bystander
    /// merging the same commit sees an ordinary re-key.
    #[test]
    fn the_replaced_device_learns_it_was_evicted() {
        let (mut founder, mut bob, mut cara) = three_seats();
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (rekey, _) = cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        let to_bob = bob.decrypt(&rekey).expect("the old device merges");
        assert!(matches!(&to_bob, MlsIncoming::Evicted { by } if by == "cara"), "{to_bob:?}");
        assert!(bob.is_evicted());
        let reopened = MlsMember::restore(&bob.snapshot().expect("snapshot")).expect("restore");
        assert!(reopened.is_evicted(), "a restart still knows");
        let to_founder = founder.decrypt(&rekey).expect("bystander merges");
        assert!(matches!(to_founder, MlsIncoming::Commit { .. }), "{to_founder:?}");
        assert!(!founder.is_evicted() && !cara.is_evicted());
    }

    /// **B2: the tie-break loser whose rewind removes its leaf is told.**
    /// Two seats re-key each other at one epoch; whoever loses the digest
    /// race rewinds onto the winner, which evicts it.
    #[test]
    fn the_tiebreak_loser_evicted_by_the_winner_learns_it() {
        let (_founder, mut bob, mut cara) = three_seats();
        let (by_bob, _) = bob
            .restore_member("cara", &MlsMember::new(&key(3), "cara").expect("c").key_package().expect("kp"))
            .expect("bob re-keys cara");
        let (by_cara, _) = cara
            .restore_member("bob", &MlsMember::new(&key(2), "bob").expect("b").key_package().expect("kp"))
            .expect("cara re-keys bob");
        let bob_wins = CommitKey::new(&by_bob) < CommitKey::new(&by_cara);
        let to_bob = bob.decrypt(&by_cara).expect("bob takes cara's");
        let to_cara = cara.decrypt(&by_bob).expect("cara takes bob's");
        let (loser, lost, winner_out) =
            if bob_wins { (&cara, to_cara, to_bob) } else { (&bob, to_bob, to_cara) };
        let winner = if bob_wins { "bob" } else { "cara" };
        assert!(matches!(&lost, MlsIncoming::Evicted { by } if by == winner), "{lost:?}");
        assert!(loser.is_evicted());
        assert!(matches!(winner_out, MlsIncoming::CommitSuperseded), "{winner_out:?}");
    }

    /// A commit from `m` that removes `name`'s leaf and adds nothing.
    fn kick(m: &mut MlsMember, name: &str) -> Vec<u8> {
        let group = m.group.as_mut().expect("group");
        let leaf = group
            .members()
            .find(|x| x.credential.serialized_content() == name.as_bytes())
            .expect("leaf")
            .index;
        let bundle = group
            .commit_builder()
            .propose_removals([leaf])
            .load_psks(m.provider.storage())
            .expect("psks")
            .build(m.provider.rand(), m.provider.crypto(), &m.signer, |_| true)
            .expect("build")
            .stage_commit(&m.provider)
            .expect("stage");
        bundle.into_messages().0.to_bytes().expect("bytes")
    }

    /// **A removal must re-key the seat it removes.** The only removal the
    /// protocol makes is `restore_member`'s remove+add of one seat; a bare
    /// kick would let any leaf drop another seat - and let an evicted leaf
    /// evict its own evictor to contest the epoch.
    #[test]
    fn a_commit_that_removes_a_seat_without_rekeying_it_is_refused() {
        let (mut founder, mut bob, _cara) = three_seats();
        let epoch = founder.epoch();
        let commit = kick(&mut bob, "cara");
        assert!(founder.decrypt(&commit).is_err(), "a bare removal is refused");
        assert_eq!(founder.epoch(), epoch);
    }

    /// A commit by `m` that swaps the leaves of `seats` for `packages`.
    fn swap_all(m: &mut MlsMember, seats: &[&str], packages: &[Vec<u8>]) -> Vec<u8> {
        let adds: Vec<KeyPackage> =
            packages.iter().map(|p| validated_key_package(&m.provider, p).expect("valid")).collect();
        let group = m.group.as_mut().expect("group");
        let leaves: Vec<_> = group
            .members()
            .filter(|x| seats.iter().any(|s| x.credential.serialized_content() == s.as_bytes()))
            .map(|x| x.index)
            .collect();
        let bundle = group
            .commit_builder()
            .propose_removals(leaves)
            .propose_adds(adds)
            .load_psks(m.provider.storage())
            .expect("psks")
            .use_ratchet_tree_extension(true)
            .build(m.provider.rand(), m.provider.crypto(), &m.signer, |_| true)
            .expect("build")
            .stage_commit(&m.provider)
            .expect("stage");
        let commit = bundle.into_messages().0.to_bytes().expect("bytes");
        m.group.as_mut().expect("group").merge_pending_commit(&m.provider).expect("merge");
        commit
    }

    fn package(k: u8, name: &str) -> Vec<u8> {
        MlsMember::new(&key(k), name).expect("member").key_package().expect("kp")
    }

    /// founder, bob and cara in one group, and the package cara joined with.
    fn seats_and_founding_package() -> (MlsMember, MlsMember, Vec<u8>) {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = package(3, "cara");
        let welcome =
            founder.add_members(&[bob.key_package().expect("kp"), cara.clone()]).expect("add").expect("welcome");
        bob.join_from_welcome(&welcome).expect("join");
        (founder, bob, cara)
    }

    /// One commit re-keys one seat: two at once are refused, the epoch stays.
    #[test]
    fn a_commit_rekeys_at_most_one_seat() {
        let (_, alice, bob, ..) = crossed_rekeys();
        let mut alice = MlsMember::restore(&alice.prior.as_ref().expect("slot").1).expect("before her re-key");
        let mut bob = MlsMember::restore(&bob.prior.as_ref().expect("slot").1).expect("before his re-key");
        let epoch = alice.epoch();
        let commit = swap_all(&mut bob, &["carol", "dave"], &[package(4, "carol"), package(5, "dave")]);
        let refused = alice.decrypt(&commit).expect_err("two seats in one commit").to_string();
        assert!(refused.contains("more than one seat"), "{refused}");
        assert_eq!(alice.epoch(), epoch);
    }

    /// A KeyPackage re-keys its seat once: the one in the tree, one that was
    /// replaced since and the one the seat was founded with are refused, by
    /// a receiver and by the committer itself.
    #[test]
    fn a_used_key_package_never_rekeys_its_seat_again() {
        let (mut founder, mut bob, founded) = seats_and_founding_package();
        let (one, two) = (package(3, "cara"), package(3, "cara"));
        for kp in [&one, &two] {
            let (commit, _) = bob.restore_member("cara", kp).expect("a fresh package");
            assert!(matches!(founder.decrypt(&commit), Ok(MlsIncoming::Commit { .. })));
        }
        let epoch = founder.epoch();
        for kp in [&two, &one, &founded] {
            assert!(bob.restore_member("cara", kp).is_err(), "the committer refuses it");
            assert_eq!(bob.epoch(), epoch);
            // copies: a refused frame still spends its sender's generation
            let mut other = MlsMember::restore(&bob.snapshot().expect("snap")).expect("restore");
            let mut reader = MlsMember::restore(&founder.snapshot().expect("snap")).expect("restore");
            let commit = swap_all(&mut other, &["cara"], std::slice::from_ref(kp));
            let refused = reader.decrypt(&commit).expect_err("a receiver refuses it").to_string();
            assert!(refused.contains("was used before"), "{refused}");
            assert_eq!(reader.epoch(), epoch);
        }
        let (commit, _) = bob.restore_member("cara", &package(3, "cara")).expect("a fresh one goes on");
        assert!(matches!(founder.decrypt(&commit), Ok(MlsIncoming::Commit { .. })));
    }

    /// What a lost race used counts as unused: the package that lost may
    /// re-key its seat on the winning branch, on every seat.
    #[test]
    fn a_package_of_a_lost_race_is_free_again() {
        let (mut founder, mut alice, mut bob, commit_a, commit_b, a_wins) = crossed_rekeys();
        let (lost, won) = if a_wins { (&commit_b, &commit_a) } else { (&commit_a, &commit_b) };
        // the loser's commit re-keyed this seat; its package is in its tree
        let (seat, package) = {
            let loser = if a_wins { &bob } else { &alice };
            let seat = if a_wins { "dave" } else { "carol" };
            (seat, loser.leaf_keys().remove(seat).expect("leaf"))
        };
        founder.decrypt(lost).expect("the loser first");
        founder.decrypt(won).expect("then the winner");
        let (loser, winner) = if a_wins { (&mut bob, &mut alice) } else { (&mut alice, &mut bob) };
        loser.decrypt(won).expect("the loser rewinds");
        for m in [&founder, &*loser, &*winner] {
            let used = m.used_packages.get(seat).is_some_and(|u| u.contains(&package));
            assert!(!used && m.leaf_keys().get(seat) != Some(&package), "{}", m.name());
        }
    }

    /// A state an older build wrote (nothing behind its own counter) loads,
    /// and an older build reads ours: it ignores what follows the counter.
    #[test]
    fn a_snapshot_without_used_packages_loads() {
        let (mut founder, mut bob, _) = three_seats();
        let (commit, _) = bob.restore_member("cara", &package(3, "cara")).expect("re-key");
        founder.decrypt(&commit).expect("merged");
        let blob = founder.snapshot().expect("snap");
        let snap: MlsSnapshot = bincode::deserialize(&blob).expect("the leading part");
        let head = usize::try_from(bincode::serialized_size(&snap).expect("size")).expect("fits");
        let own: OwnSends = bincode::deserialize(&blob[head..]).expect("an older reader's tail");
        let old = head + usize::try_from(bincode::serialized_size(&own).expect("size")).expect("fits");
        assert!(blob.len() > old, "the used packages follow");
        let back = MlsMember::restore(&blob[..old]).expect("an older state loads");
        assert!(back.used_packages.is_empty());
        assert_eq!(MlsMember::restore(&blob).expect("ours").used_packages, founder.used_packages);
    }

    /// **The evicted leaf loses in EVERY arrival order** (audit #9 review).
    /// A bystander that merged the evicted device's ground low-digest commit
    /// before the re-key must still land on the re-key: the re-key removes
    /// that commit's committer, so it wins whatever the digests say. Only a
    /// commit that re-keys the re-keyer under its anchored key (a peer, not
    /// a stolen leaf) is a plain race, decided by the digest.
    #[test]
    fn an_evicted_leafs_commit_loses_in_every_arrival_order() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create");
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        let mut cara = MlsMember::new(&key(3), "cara").expect("cara");
        let mut dave = MlsMember::new(&key(4), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                bob.key_package().expect("kp"),
                cara.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        for m in [&mut bob, &mut cara, &mut dave] {
            m.join_from_welcome(&welcome).expect("join");
        }
        let bystander = founder.snapshot().expect("snapshot");
        let old_device = bob.snapshot().expect("snapshot");
        let (rekey, _) = cara
            .restore_member("bob", &MlsMember::new(&key(2), "bob").expect("b").key_package().expect("kp"))
            .expect("cara re-keys bob");
        let grind = |target: &str, seed: u8| {
            (0..256)
                .find_map(|_| {
                    let mut bob = MlsMember::restore(&old_device).expect("restore");
                    let kp = MlsMember::new(&key(seed), target).expect("t").key_package().expect("kp");
                    let (undo, _) = bob.restore_member(target, &kp).expect("old device commits");
                    (CommitKey::new(&undo) < CommitKey::new(&rekey)).then_some(undo)
                })
                .expect("a lower digest within 256 tries")
        };
        // the evicted device re-keys an uninvolved seat: the re-key wins
        let undo = grind("dave", 4);
        for undo_first in [true, false] {
            let mut f = MlsMember::restore(&bystander).expect("restore");
            let order = if undo_first { [&undo, &rekey] } else { [&rekey, &undo] };
            for wire in order {
                let _ = f.decrypt(wire);
            }
            let probe = cara.encrypt(b"the re-key stands").expect("probe");
            assert_app(
                f.decrypt(&probe).unwrap_or_else(|e| panic!("undo first {undo_first}: {e}")),
                "cara",
                b"the re-key stands",
            );
        }
        let to_cara = cara.decrypt(&undo).expect("cara keeps its re-key");
        assert!(matches!(to_cara, MlsIncoming::CommitSuperseded), "{to_cara:?}");
        // a bare kick of the re-keyer is refused, not a contest
        let kick_cara = kick(&mut MlsMember::restore(&old_device).expect("restore"), "cara");
        let mut f = MlsMember::restore(&bystander).expect("restore");
        assert!(f.decrypt(&kick_cara).is_err(), "a bare kick is refused");
        assert!(matches!(f.decrypt(&rekey), Ok(MlsIncoming::Commit { .. })));
        assert!(!matches!(f.decrypt(&kick_cara), Ok(MlsIncoming::CommitRewound { .. })));
        // two re-keys of each other's committer: a plain race, every order
        // lands on the same commit
        let mutual = grind("cara", 3);
        let mut tips = Vec::new();
        for mutual_first in [true, false] {
            let mut f = MlsMember::restore(&bystander).expect("restore");
            let order = if mutual_first { [&mutual, &rekey] } else { [&rekey, &mutual] };
            for wire in order {
                let _ = f.decrypt(wire);
            }
            tips.push(f.exporter_secret().expect("secret"));
        }
        assert_eq!(tips[0], tips[1], "one epoch in both orders");
    }

    /// **Cross-epoch delivery, backward direction — deliberately NOT
    /// supported.** A message encrypted at the PREVIOUS epoch that arrives
    /// after the receiver already merged the re-key commit is rejected:
    /// keeping past-epoch receive keys (`max_past_epochs`) would equally let a
    /// just-evicted device keep speaking as the member (see
    /// [`the_evicted_leaf_cannot_speak_after_the_rekey`]), so forward secrecy
    /// wins. A delayed pre-re-key message is dropped — chat is ephemeral and
    /// chain blocks have catch-up.
    /// A commit replayed from before the prior epoch (the relay's day window
    /// after two re-keys) is stale, not a wire error.
    #[test]
    fn a_replayed_commit_two_epochs_back_is_stale() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");
        founder.create_group().expect("create");
        let welcome = founder
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
            ])
            .expect("add")
            .expect("welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");
        let fresh = |n: &str| MlsMember::new(&key(3), n).expect("fresh cara");
        let (first, _) = founder
            .restore_member("cara", &fresh("cara").key_package().expect("kp"))
            .expect("first re-key");
        bob.decrypt(&first).expect("bob merges the first");
        let (second, _) = founder
            .restore_member("cara", &fresh("cara").key_package().expect("kp"))
            .expect("second re-key");
        bob.decrypt(&second).expect("bob merges the second");
        match bob.decrypt(&first) {
            Err(MlsError::Stale(_)) => {}
            other => panic!("expected Stale, got {other:?}"),
        }
    }

    #[test]
    fn an_old_epoch_message_is_rejected_after_a_rekey() {
        let (mut founder, _bob, mut cara) = three_seats();

        // cara re-keys bob's seat and is at N+1; the founder, still at N,
        // has a chat in flight that was encrypted before the commit
        let bob2 = MlsMember::new(&key(2), "bob").expect("bob2");
        let (_commit, _welcome2) =
            cara.restore_member("bob", &bob2.key_package().expect("kp")).expect("restore");
        let delayed = founder.encrypt(b"sent before the re-key").expect("enc");

        // the delayed epoch-N message arriving AFTER the re-key is rejected
        // as stale (max_past_epochs = 0), never as a wire error
        assert!(
            matches!(cara.decrypt(&delayed), Err(MlsError::Stale(_))),
            "past-epoch messages must not decrypt after a re-key"
        );
    }

    /// A member snapshotted after founding rehydrates and still decrypts a
    /// message minted after the snapshot — proving the ratchet state (not just
    /// a static key) round-tripped through `transport.state`.
    #[test]
    fn snapshot_restore_survives_and_still_decrypts() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("a welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");

        let blob = bob.snapshot().expect("snapshot");
        drop(bob);
        let mut bob = MlsMember::restore(&blob).expect("restore");

        let ct = founder.encrypt(b"after restart").expect("encrypt");
        assert_app(bob.decrypt(&ct).expect("decrypt"), "founder", b"after restart");

        // and the restored member can still send (signer round-tripped)
        let ct = bob.encrypt(b"back online").expect("encrypt");
        assert_app(founder.decrypt(&ct).expect("decrypt"), "bob", b"back online");
    }

    /// The reopen guarantee: a snapshot taken **mid-session** (after the ratchet
    /// has advanced through real traffic) restores to the SAME advanced state, so
    /// chat resumes without replay-rejection — this is what lets a reopened
    /// workspace continue its mesh.
    #[test]
    fn snapshot_mid_session_resumes_the_advanced_ratchet() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        founder.create_group().expect("create group");
        let welcome = founder
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("a welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");

        // advance BOTH ratchets through a few rounds of live traffic
        for i in 0..3u8 {
            let ct = founder.encrypt(&[b'f', i]).expect("f enc");
            assert_app(bob.decrypt(&ct).expect("b dec"), "founder", &[b'f', i]);
            let ct = bob.encrypt(&[b'b', i]).expect("b enc");
            assert_app(founder.decrypt(&ct).expect("f dec"), "bob", &[b'b', i]);
        }

        // snapshot mid-session (as a clean close does), drop, restore both
        let f_blob = founder.snapshot().expect("f snapshot");
        let b_blob = bob.snapshot().expect("b snapshot");
        drop(founder);
        drop(bob);
        let mut founder = MlsMember::restore(&f_blob).expect("restore founder");
        let mut bob = MlsMember::restore(&b_blob).expect("restore bob");

        // resume: the next message uses the NEXT generation, accepted (not a replay)
        let ct = founder.encrypt(b"resumed after reopen").expect("enc");
        assert_app(bob.decrypt(&ct).expect("dec"), "founder", b"resumed after reopen");
        let ct = bob.encrypt(b"still here").expect("enc");
        assert_app(founder.decrypt(&ct).expect("dec"), "bob", b"still here");
    }

    /// A forged/garbage application message is rejected, never panics.
    #[test]
    fn garbage_ciphertext_is_rejected() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        assert!(matches!(founder.decrypt(b"not an mls message"), Err(MlsError::Wire(_))));
        assert!(matches!(founder.decrypt(&[]), Err(MlsError::Wire(_))));
    }

    /// A solo founder (n = 1) has a group but no one to add.
    #[test]
    fn solo_founder_creates_a_group_with_no_welcome() {
        let mut founder = MlsMember::new(&key(1), "solo").expect("founder");
        founder.create_group().expect("create group");
        assert!(founder.has_group());
        assert_eq!(founder.add_members(&[]).expect("add none"), None);
    }

    /// A KeyPackage's binding is exactly the (handle, signature key) it was
    /// built with — so the founder can hold a joiner to the identity it
    /// anchored, and a mismatch (different handle or key) is detectable.
    #[test]
    fn key_package_binding_exposes_the_committed_identity() {
        let sk = key(7);
        let member = MlsMember::new(&sk, "bob").expect("member");
        let (id, sig) = key_package_binding(&member.key_package().expect("kp")).expect("binding");
        assert_eq!(id, b"bob");
        assert_eq!(hex::encode(&sig), hex::encode(sk.verifying_key().to_bytes()));
        // a different member commits to a different handle
        let eve = MlsMember::new(&key(8), "eve").expect("m");
        let (id2, _) = key_package_binding(&eve.key_package().expect("kp")).expect("binding");
        assert_eq!(id2, b"eve");
        // garbage is rejected, never panics
        assert!(key_package_binding(&[0xde, 0xad]).is_err());
    }

    /// A garbage KeyPackage (well-formed bytes, but not an MLS KeyPackage) is
    /// rejected before it touches the group — the founder cannot be tricked into
    /// KEYSTONE (N3 §1, `mdk_evaluation.md` §2.4) — CONCURRENT COMMITS MUST
    /// NOT FORK THE GROUP. Two members that each commit at the SAME epoch
    /// without having seen the other (two recoveries running at once) end up
    /// in different key schedules; if each merely merges its own and drops
    /// the other's, the two states diverge **permanently and silently** —
    /// same epoch number, different secrets, no error anywhere. Both nodes
    /// must converge on the SAME commit and still be able to talk.
    #[test]
    fn concurrent_same_epoch_commits_converge_instead_of_forking() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");

        // carol and dave return on fresh devices at the same time: alice
        // coordinates carol's re-key, bob coordinates dave's — neither has
        // seen the other's commit, so both are built on the SAME epoch
        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let dave_again = MlsMember::new(&key(5), "dave").expect("dave again");
        let epoch_before = alice.epoch();
        assert_eq!(bob.epoch(), epoch_before, "both start from the same epoch");
        let (commit_a, _w) = alice
            .restore_member("carol", &carol_again.key_package().expect("kp"))
            .expect("alice commits carol's re-key");
        let (commit_b, _w) = bob
            .restore_member("dave", &dave_again.key_package().expect("kp"))
            .expect("bob commits dave's re-key");

        // …and the commits cross on the wire
        let to_alice = alice
            .decrypt(&commit_b)
            .expect("alice takes bob's commit");
        let to_bob = bob
            .decrypt(&commit_a)
            .expect("bob takes alice's commit");
        // the lower digest is the winner everywhere; the loser rewinds onto
        // it and is TOLD its own was rolled back
        let (won, lost) = if CommitKey::new(&commit_a) < CommitKey::new(&commit_b) {
            (&to_alice, &to_bob)
        } else {
            (&to_bob, &to_alice)
        };
        assert!(matches!(won, MlsIncoming::CommitSuperseded), "the winner keeps its own: {won:?}");
        assert!(matches!(lost, MlsIncoming::CommitRewound { .. }), "the loser rewinds: {lost:?}");
        assert!(
            matches!(
                to_alice,
                MlsIncoming::Commit { .. }
                    | MlsIncoming::CommitSuperseded
                    | MlsIncoming::CommitRewound { .. }
            ),
            "a same-epoch commit is a known outcome, not an error: {to_alice:?}"
        );

        assert_eq!(alice.epoch(), bob.epoch(), "the epochs must not diverge");
        // the real divergence detector: same epoch NUMBER means nothing if
        // the key schedules differ — a message must still cross
        let wire = alice.encrypt(b"are we still one group?").expect("alice encrypts");
        match bob.decrypt(&wire).expect("bob decrypts") {
            MlsIncoming::Application { from, plaintext } => {
                assert_eq!(from, "alice");
                assert_eq!(plaintext, b"are we still one group?");
            }
            other => panic!("the group forked — bob cannot read alice: {other:?}"),
        }
    }

    /// The winner echo's source: every seat whose contest ended reports the
    /// WINNING commit once, sealed under the contested epoch; a committer
    /// whose own commit lost reports its digest. A re-delivery reports
    /// nothing, and nothing is rolled back beyond the contest itself.
    #[test]
    fn a_contest_reports_its_winner_and_a_lost_own_commit() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let at = alice.epoch();
        let exporter_at = alice.exporter_secret().expect("exporter");
        let (commit_a, _) = alice
            .restore_member("carol", &MlsMember::new(&key(4), "carol").expect("c").key_package().expect("kp"))
            .expect("alice re-keys carol");
        let (commit_b, _) = bob
            .restore_member("dave", &MlsMember::new(&key(5), "dave").expect("d").key_package().expect("kp"))
            .expect("bob re-keys dave");
        let a_wins = CommitKey::new(&commit_a) < CommitKey::new(&commit_b);
        let (winner, loser) = if a_wins { (&commit_a, &commit_b) } else { (&commit_b, &commit_a) };
        let echo = |commit: &Vec<u8>| vec![CommitEcho { epoch: at, commit: commit.clone(), exporter: exporter_at }];
        alice.decrypt(&commit_b).expect("alice takes bob's");
        bob.decrypt(&commit_a).expect("bob takes alice's");
        for (seat, own) in [(&mut alice, &commit_a), (&mut bob, &commit_b)] {
            if own == winner {
                assert!(seat.take_echoes().is_empty(), "{}: not before it is stored", seat.name());
                seat.commit_stored(&commit_digest(own));
            }
            assert_eq!(seat.take_echoes(), echo(winner), "{}: the winner, once", seat.name());
            let lost = if own == loser { vec![CommitKey::new(own).digest] } else { Vec::new() };
            assert_eq!(seat.take_lost_own(), lost, "{}", seat.name());
            assert!(seat.take_echoes().is_empty(), "taken once");
        }
        // a bystander that merged the loser first ends on the winner too
        assert!(matches!(founder.decrypt(loser), Ok(MlsIncoming::Commit { .. })));
        assert!(founder.take_echoes().is_empty(), "a plain merge is no contest");
        assert!(matches!(founder.decrypt(winner), Ok(MlsIncoming::CommitRewound { .. })));
        assert_eq!(founder.take_echoes(), echo(winner));
        assert!(founder.take_lost_own().is_empty(), "not its own commit");
        // the winner again, and the loser again (its secrets spent here)
        assert!(matches!(founder.decrypt(winner), Ok(MlsIncoming::CommitSuperseded)));
        assert!(founder.take_echoes().is_empty(), "a re-delivery is no contest");
        assert!(matches!(founder.decrypt(loser), Ok(MlsIncoming::CommitSuperseded)));
        assert!(founder.take_echoes().is_empty(), "a spent loser is no competitor");
        assert_eq!(founder.epoch(), alice.epoch());
    }

    /// An own commit that won one contest unstored and lost the next is no
    /// winner to report.
    #[test]
    fn a_lost_own_commit_takes_its_waiting_echo_with_it() {
        let member = |s: u8, n: &str| MlsMember::new(&key(s), n).expect("member");
        let mut founder = member(1, "founder");
        founder.create_group().expect("create group");
        let mut alice = member(2, "alice");
        let mut bob = member(3, "bob");
        let packages = [(2, "alice"), (3, "bob"), (4, "carol")].map(|(s, n)| match n {
            "alice" => alice.key_package().expect("kp"),
            "bob" => bob.key_package().expect("kp"),
            _ => member(s, n).key_package().expect("kp"),
        });
        let welcome = founder.add_members(&packages).expect("add").expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let (own, _) = alice.restore_member("carol", &member(4, "carol").key_package().expect("kp")).expect("own");
        let at = bob.snapshot().expect("snapshot");
        let rival = |lower: bool| {
            std::iter::repeat_with(|| {
                let mut b = MlsMember::restore(&at).expect("restore");
                b.restore_member("carol", &member(4, "carol").key_package().expect("kp")).expect("rival").0
            })
            .find(|c| (commit_digest(c) < commit_digest(&own)) == lower)
            .expect("endless")
        };
        alice.decrypt(&rival(false)).expect("judged");
        assert!(alice.take_echoes().is_empty(), "won, but not stored");
        let winner = rival(true);
        assert!(matches!(alice.decrypt(&winner), Ok(MlsIncoming::CommitRewound { .. })));
        let echoed: Vec<_> = alice.take_echoes().iter().map(|e| commit_digest(&e.commit)).collect();
        assert!(echoed == [commit_digest(&winner)], "{} echoes", echoed.len());
    }

    /// **Review 4:** a contest that evicts this seat still reports its own
    /// commit as lost (the owed Welcome must end with it).
    #[test]
    fn an_eviction_reports_the_own_commit_it_rolled_back() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let welcome = founder
            .add_members(&[alice.key_package().expect("kp"), bob.key_package().expect("kp"), carol.key_package().expect("kp")])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let (own, _) = alice
            .restore_member("carol", &MlsMember::new(&key(4), "carol").expect("c").key_package().expect("kp"))
            .expect("alice re-keys carol");
        let (evicting, _) = bob
            .restore_member("alice", &MlsMember::new(&key(2), "alice").expect("a").key_package().expect("kp"))
            .expect("bob re-keys alice");
        assert!(matches!(alice.decrypt(&evicting), Ok(MlsIncoming::Evicted { .. })));
        assert_eq!(alice.take_lost_own(), vec![CommitKey::new(&own).digest]);
    }

    /// The rewind is TRANSACTIONAL and the tiebreak is commit-only. The
    /// content type rides in cleartext framing, so anything can CLAIM to be
    /// a same-epoch commit; if such a frame could roll a node back, an
    /// attacker would hold a state-reset button (and a rewound node can read
    /// traffic its own commit had already sealed off). Garbage that claims
    /// the race must leave the state exactly as it was.
    #[test]
    fn a_forged_same_epoch_commit_cannot_roll_the_state_back() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                carol.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");

        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let (_commit, _w) = alice
            .restore_member("carol", &carol_again.key_package().expect("kp"))
            .expect("alice commits");
        let after = alice.epoch();

        // a frame stamped BEFORE alice's commit (so it would win the
        // tiebreak) but which is not a processable commit at all
        for junk in [vec![0u8; 0], vec![0xde, 0xad, 0xbe, 0xef], vec![0x01; 64]] {
            let _ = alice.decrypt(&junk);
            assert_eq!(alice.epoch(), after, "the state must not move");
        }
        // …and the real race still works afterwards: the slot is re-armed,
        // so a genuine lower-keyed commit is still honoured
        assert!(alice.encrypt(b"still me").is_ok(), "the group still works");
    }

    /// KEYSTONE (N3 §2, concept §6 finding 1) — THE ASYMMETRY: the bounded
    /// ring of past exporter secrets lets a laggard STRIP THE OUTER layer of
    /// an event published before a re-key, while the INNER MLS layer still
    /// REJECTS an evicted leaf's old-epoch message. Keeping outer secrets is
    /// therefore not a re-opening of the eviction hole — the two secrets do
    /// different jobs, and this test is what says so.
    #[test]
    fn the_exporter_ring_strips_the_outer_layer_but_mls_still_rejects_the_old_epoch() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut evicted = MlsMember::new(&key(3), "evicted").expect("evicted");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                evicted.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        evicted.join_from_welcome(&welcome).expect("evicted joins");

        // the epoch's outer secret, and a message sealed under it
        let old_secret = alice.exporter_secret().expect("exporter secret");
        assert_eq!(founder.exporter_secret().expect("same group"), old_secret);
        let old_epoch_wire = evicted.encrypt(b"from the old epoch").expect("encrypt");

        // …then the seat is re-keyed: the epoch (and the exporter) advance
        let back = MlsMember::new(&key(3), "evicted").expect("returning");
        let (commit, _w) = founder
            .restore_member("evicted", &back.key_package().expect("kp"))
            .expect("re-key");
        alice.decrypt(&commit).expect("alice merges the re-key");
        let new_secret = alice.exporter_secret().expect("new exporter secret");
        assert_ne!(new_secret, old_secret, "the exporter rotates with the epoch");

        // OUTER: the ring still holds the previous secret, so a pre-commit
        // event is not an opaque blob — catch-up across one re-key works
        assert!(
            alice.exporter_ring().contains(&old_secret),
            "the last K exporter secrets stay available for the outer layer"
        );
        // INNER: …and the evicted leaf's old-epoch message is STILL rejected
        assert!(
            matches!(alice.decrypt(&old_epoch_wire), Err(MlsError::Stale(_))),
            "max_past_epochs = 0 must still refuse an old-epoch message"
        );

        // the ring is bounded at K: after K further re-keys the oldest is gone
        let mut member = alice;
        for _ in 0..EXPORTER_RING_K {
            let again = MlsMember::new(&key(3), "evicted").expect("returning");
            let (c, _w) = founder
                .restore_member(
                    "evicted",
                    &again.key_package().expect("kp"),
                )
                .expect("re-key");
            member
                .decrypt(&c)
                .expect("merge");
        }
        assert!(
            !member.exporter_ring().contains(&old_secret),
            "beyond the ring an old epoch is opaque — reported loudly, never silently skipped"
        );
        assert!(member.exporter_ring().len() <= EXPORTER_RING_K);
    }

    /// KEYSTONE (N3 §5) — the `ChainOracle` seam is a HARD gate, and it is
    /// consulted BEFORE the merge: an unauthorized group-data change is
    /// dropped with the epoch untouched. Merging first and rejecting after
    /// would advance this node past a change the republic never decided,
    /// while every node that refused it stayed behind — the permanent
    /// epoch split concept §5 exists to prevent.
    #[test]
    fn an_unauthorized_group_data_commit_is_dropped_before_the_merge() {
        struct Oracle {
            allowed: &'static str,
        }
        impl ChainOracle for Oracle {
            fn authorizes(&self, block_hash: &str) -> bool {
                block_hash == self.allowed
            }
            fn head(&self) -> Option<(u64, String)> {
                Some((7, self.allowed.to_string()))
            }
        }
        let oracle = Oracle { allowed: "abc123" };
        assert!(oracle.authorizes("abc123"), "the decided block authorizes");
        assert!(!oracle.authorizes("beef99"), "any other hash does not");
        assert!(!oracle.authorizes(""), "and neither does an absent binding");
        assert_eq!(oracle.head().map(|(h, _)| h), Some(7));

        // the gate itself: a group-data commit is applied only when its
        // block binding is authorized, and a refusal leaves the epoch alone
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let before = founder.epoch();
        assert_eq!(
            founder.authorize_group_data(&oracle, Some("beef99")),
            Err(GroupDataRefused::NotAuthorized),
            "an unauthorized binding is refused"
        );
        assert_eq!(
            founder.authorize_group_data(&oracle, None),
            Err(GroupDataRefused::Unbound),
            "…as is a group-data commit with no binding at all"
        );
        assert_eq!(founder.epoch(), before, "a refusal never moves the epoch");
        assert_eq!(founder.authorize_group_data(&oracle, Some("abc123")), Ok(()));
    }

    /// KEYSTONE (review finding 2026-07-31, CRITICAL) — convergence through
    /// the PRODUCTION entry points, and for a BYSTANDER too.
    ///
    /// The first version of this mechanism passed its keystone while being
    /// broken in the wired path: the test drove explicit-stamp variants that
    /// nothing outside tests called, while production stamped its own commit
    /// from a local clock and every foreign commit with 0 — so the local
    /// commit ALWAYS lost, both racers rewound onto each other's branch, and
    /// each silently reverted the eviction it had just performed. This test
    /// uses exactly what the engine uses.
    #[test]
    fn concurrent_commits_converge_through_the_production_entry_points() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        // …and a BYSTANDER that authors no commit at all: the majority of a
        // real republic. It must land on the same branch as the committers.
        let mut chris = MlsMember::new(&key(6), "chris").expect("chris");
        // a second bystander, to see the commits in the OTHER order, and a
        // third that accepts traffic BETWEEN the two commits
        let mut dana = MlsMember::new(&key(7), "dana").expect("dana");
        let mut erik = MlsMember::new(&key(8), "erik").expect("erik");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                chris.key_package().expect("kp"),
                dana.key_package().expect("kp"),
                erik.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        for m in [&mut alice, &mut bob, &mut chris, &mut dana, &mut erik] {
            m.join_from_welcome(&welcome).expect("join");
        }

        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let dave_again = MlsMember::new(&key(5), "dave").expect("dave again");
        // the ENGINE's call shape
        let (commit_a, _w) = alice
            .restore_member("carol", &carol_again.key_package().expect("kp"))
            .expect("alice commits");
        let (commit_b, _w) = bob
            .restore_member("dave", &dave_again.key_package().expect("kp"))
            .expect("bob commits");

        // A bystander that accepts TRAFFIC BETWEEN the two commits must still
        // be able to take the winner afterwards. This runs FIRST, while bob
        // is still on his own branch — a "close the window on traffic" rule
        // stranded exactly this node (review finding 2026-07-31).
        erik.decrypt(&commit_b).expect("erik merges bob's first");
        let bob_talk = bob.encrypt(b"between the commits").expect("bob talks");
        assert!(
            matches!(erik.decrypt(&bob_talk), Ok(MlsIncoming::Application { .. })),
            "erik reads bob's branch, which he just joined"
        );
        erik.decrypt(&commit_a).expect("…and can still take the winner");

        // …and the ENGINE's receive shape.
        // The bystanders see the commits in opposite orders: whichever one
        // is merged first, the other must still be able to take it there.
        alice.decrypt(&commit_b).expect("alice takes bob's");
        bob.decrypt(&commit_a).expect("bob takes alice's");
        chris.decrypt(&commit_a).expect("chris takes alice's first");
        chris.decrypt(&commit_b).expect("…then bob's");

        assert_eq!(alice.epoch(), bob.epoch(), "the committers agree on the epoch");
        assert_eq!(chris.epoch(), alice.epoch(), "…and so does the bystander");
        // the real detector: one key schedule, or nothing crosses
        let wire = alice.encrypt(b"one group?").expect("alice encrypts");
        for (who, m) in [("bob", &mut bob), ("chris", &mut chris), ("erik", &mut erik)] {
            match m.decrypt(&wire).expect("decrypt") {
                MlsIncoming::Application { from, plaintext } => {
                    assert_eq!(from, "alice");
                    assert_eq!(plaintext, b"one group?");
                }
                other => panic!("{who} forked away from alice: {other:?}"),
            }
        }
        // …and the bystander that saw them in the OTHER order lands there too
        dana.decrypt(&commit_b).expect("dana takes bob's first");
        dana.decrypt(&commit_a).expect("…then alice's");
        assert_eq!(dana.epoch(), alice.epoch(), "order of arrival must not matter");
    }

    /// KEYSTONE (review findings 2026-07-31) — the race window CLOSES, and
    /// the loser is TOLD.
    ///
    /// Without an expiry the prior-state slot held a full pre-eviction key
    /// schedule forever, so replaying a commit the relay still holds could
    /// roll a node back at any later time. And a coordinator whose re-key
    /// lost the tiebreak saw an ordinary `Commit` — while the member it
    /// re-keyed already held a Welcome for a branch nobody is on.
    #[test]
    fn the_race_window_closes_and_the_rewound_committer_is_told() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        let mut alice = MlsMember::new(&key(2), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(3), "bob").expect("bob");
        let carol = MlsMember::new(&key(4), "carol").expect("carol");
        let dave = MlsMember::new(&key(5), "dave").expect("dave");
        let welcome = founder
            .add_members(&[
                alice.key_package().expect("kp"),
                bob.key_package().expect("kp"),
                carol.key_package().expect("kp"),
                dave.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("welcome");
        alice.join_from_welcome(&welcome).expect("alice joins");
        bob.join_from_welcome(&welcome).expect("bob joins");

        let carol_again = MlsMember::new(&key(4), "carol").expect("carol again");
        let dave_again = MlsMember::new(&key(5), "dave").expect("dave again");
        let (commit_a, _w) = alice
            .restore_member("carol", &carol_again.key_package().expect("kp"))
            .expect("alice commits");
        let (commit_b, _w) = bob
            .restore_member("dave", &dave_again.key_package().expect("kp"))
            .expect("bob commits");

        // name the higher digest's committer `bob`: he LOSES and must hear
        // about it — the re-key he already Welcomed is gone
        let (mut alice, mut bob, commit_a, commit_b) =
            if CommitKey::new(&commit_a) < CommitKey::new(&commit_b) {
                (alice, bob, commit_a, commit_b)
            } else {
                (bob, alice, commit_b, commit_a)
            };
        assert!(
            matches!(bob.decrypt(&commit_a), Ok(MlsIncoming::CommitRewound { .. })),
            "a rewound committer must not see an ordinary merge"
        );
        assert!(matches!(
            alice.decrypt(&commit_b),
            Ok(MlsIncoming::CommitSuperseded)
        ));

        // REPLAY IS A NO-OP: an equal key is "superseded", never a rewind —
        // so re-sending bytes the relay still holds cannot roll a node back.
        // The detector is not the epoch NUMBER (a rewind returns to the same
        // number on a different key schedule) but whether alice's branch
        // still reaches bob.
        for round in 0..5 {
            let _ = bob.decrypt(&commit_a);
            let _ = bob.decrypt(&commit_b);
            let probe = alice.encrypt(b"still one group").expect("encrypt");
            assert!(
                matches!(bob.decrypt(&probe), Ok(MlsIncoming::Application { .. })),
                "replay round {round} knocked the loser off the winner's branch"
            );
        }
    }

    /// building the group around a bogus member — and a real add still works
    /// afterwards (the group state was not left half-mutated).
    #[test]
    fn garbage_key_package_is_rejected() {
        let mut founder = MlsMember::new(&key(1), "founder").expect("founder");
        founder.create_group().expect("create group");
        assert!(founder.add_members(&[vec![0xde, 0xad, 0xbe, 0xef]]).is_err());
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        assert!(founder
            .add_members(&[bob.key_package().expect("kp")])
            .is_ok());
    }
}
