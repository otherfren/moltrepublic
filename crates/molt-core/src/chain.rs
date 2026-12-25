// SPDX-License-Identifier: GPL-3.0-or-later

//! The republic's **persistent-change chain** — the one converged,
//! self-authenticating record of everything that mutates shared republic
//! state. It is a *single-branch* sequence of threshold-signed commit blocks
//! ("git patches"): block 0 is the founding constitution, and every later
//! block is one gated change that reached its m-of-n approval, appended as the
//! next step at the head.
//!
//! What is **not** here is as load-bearing as what is: chat and the
//! propose/approve *deliberation* are **ephemeral** — they never become blocks
//! (transport concept: chat is flüchtig). Only the committed change, with its
//! member signatures bundled, joins the chain. A member who deliberately
//! persists content into the brain does so through a *gated* change, so that
//! promotion is itself a block.
//!
//! This module holds only the **types and their canonical bytes** — the exact
//! same split the founding roster already follows: [`roster_canonical_bytes`]
//! lives here, its Ed25519 verification lives in `molt-engine`. So the chain's
//! hashing (`molt-storage`) and signature checking (`molt-engine::chain`) sit a
//! layer up; this file has no crypto and no I/O.
//!
//! ## Load-bearing invariants
//!
//! * **Position-bound signatures.** Each of the m signatures on a block is over
//!   `republic_id ‖ height ‖ change` — it authenticates the block's *exact*
//!   sequence number. A block cannot be moved, reordered or spliced onto a
//!   different history without the members re-signing (which is exactly what a
//!   "re-base" onto a new slot means). Reorder/splice is therefore dead: the
//!   height is inside the signed bytes and the genesis is content-fixed.
//! * **Genesis reuses the roster bytes.** Block 0's signatures *are* the
//!   founding attestations over [`roster_canonical_bytes`], so founding needs no
//!   new signing path and a rejoiner verifies the constitution the same way
//!   every member ratified it.
//! * **`prev` links, and from the v2 activation it is signed.** Each block
//!   records the previous block's identity ([`block_link_bytes`], from
//!   [`BLOCK_V2_FEATURE`]'s activation [`block_id_bytes`]); the verifier checks
//!   the links form an unbroken line from the genesis. From the activation the
//!   members sign [`approval_bytes_v3`], which covers `prev`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{put_bytes, put_count_u64, roster_canonical_bytes, MemberId, MemberIdentity, RosterAttestation, Surface};

/// The `prev` of the genesis block: 32 zero bytes as lowercase hex. A chain
/// roots here and nowhere else.
pub const GENESIS_PREV: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// The kind of membership transition a [`ChainChange::Membership`] block
/// enacts. Additive-only, like [`crate::WorkspaceEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MembershipOp {
    /// A seat filled via invite: the member and its anchored identity join the
    /// roster.
    Joined,
    /// A member re-keyed after recovery: the seat keeps its handle but adopts a
    /// freshly derived identity key (the old device is gone).
    Restored,
}

/// The persistent change one chain block commits. Additive-only: a new kind of
/// gated mutation appends a variant; an older reader that meets an unknown
/// variant must refuse to extend the chain (applying a partial history would
/// fork shared state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChainChange {
    /// Block 0 only: the sealed founding constitution. Its block signatures are
    /// the roster attestations, and its canonical bytes are exactly
    /// [`roster_canonical_bytes`] — so the founding *is* the first commit block.
    Genesis {
        /// The republic's display name (folded into `republic_id`).
        name: String,
        /// The neutral, content-derived republic id (the roster salt).
        republic_id: String,
        /// Approval threshold (m) for every later block.
        rule_m: u8,
        /// Founding member count (n) — the genesis is unanimous (n-of-n).
        rule_n: u8,
        /// name → identity key, founder first, then invite order.
        identities: Vec<MemberIdentity>,
        /// The ratified free-text charter.
        agenda: String,
        /// The group's relay pool, ratified with the rest of the founding
        /// table (v4). Carried HERE because the genesis's `approval_bytes`
        /// IS `roster_canonical_bytes` — a verifier that cannot see the pool
        /// cannot recompute what the founders signed.
        #[serde(default)]
        relays: Vec<String>,
        /// The ratified feature set (roster-v5), carried for the same
        /// recompute reason. `None` on every pre-v5 genesis — presence
        /// decides the tag [`roster_canonical_bytes`] emits, which is what
        /// keeps live v4 republics verifying.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        features: Option<Vec<String>>,
    },
    /// A gated surface transition that reached threshold and is applied.
    Applied {
        /// The proposal this commits — unique across the chain (no double-apply).
        proposal_id: u64,
        /// The gated target surface.
        surface: Surface,
        /// The surface-specific transition payload.
        payload: Value,
    },
    /// A membership change (invite add or recovery re-key).
    Membership {
        /// Add a fresh seat, or re-key an existing one.
        op: MembershipOp,
        /// The affected member handle.
        member: MemberId,
        /// The member's anchored Ed25519 identity key, lowercase hex.
        identity_pk: String,
        /// A RECOVERED seat's new transport anchor (N4b): the founding
        /// anchor is ticket-salted and cannot be re-derived once the ticket
        /// is gone, so a rejoiner brings a fresh key and this block is what
        /// makes it authoritative. Inside `approval_bytes`, so it cannot be
        /// swapped after the members signed.
        ///
        /// `None` for a `Joined` seat (its anchor is in the roster) and for
        /// every block written before N4b.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nostr_pk: Option<String>,
        /// The relays this seat declares it reaches (R3b, the ledger): the
        /// pool a restored seat re-joined over. Threshold-signed with the
        /// rest of the block, so nobody can move a member's declared
        /// reachability after the fact. Empty = no declaration (every block
        /// written before R3b, and `Joined` seats — the genesis pool covers
        /// the founding roster).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        relays: Vec<String>,
        /// The RESTORED member's own co-signature over
        /// [`restore_consent_bytes`] (recovery approval design, 2026-08-08):
        /// hex Ed25519 by the seat's anchored identity key. Height-free by
        /// design — it authorizes "re-admit ME with this identity and this
        /// transport anchor", not a chain position — and it counts as one
        /// distinct signer toward the threshold, which is what lets an
        /// m = n republic recover a seat at all. `None` on `Joined` blocks
        /// and every block written before the design landed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        consent: Option<String>,
    },
    /// WP4b: a threshold-signed compaction cut. m-of-n members signed the
    /// SHA-256 of the deterministically serialized republic state after
    /// block `upto` ([`checkpoint_canonical_bytes`]) — confirming the
    /// CORRECTNESS of the compaction, sign-what-you-see (every signer
    /// recomputes the bytes from its own chain before signing). Once
    /// committed, blocks `<= upto` may be dropped locally; a newcomer
    /// bootstraps from checkpoint + suffix (`docs_archive/chain/log_compaction.md`
    /// Teil B).
    Checkpoint {
        /// The last folded-in block: the checkpoint attests the state
        /// AFTER applying block `upto`.
        upto: u64,
        /// SHA-256 (lowercase hex) over the canonical state bytes.
        state_hash: String,
    },
    /// A cut that also FOLDS the shared memory (`knowledge_base_scale.md`
    /// §4.9): identical to [`ChainChange::Checkpoint`] except that the
    /// hashed state carries the wiki as ONE commitment entry instead of
    /// every ratified patch. Its own variant because the verifier has to
    /// know WHICH fold to run before it can recompute the hash - and
    /// because an older build then meets an unknown variant and stops,
    /// rather than computing a different hash and calling the cut forged.
    ///
    /// Once a chain carries one of these, a later legacy `Checkpoint` is
    /// refused: what a node hashes must not depend on whether it pruned.
    CheckpointFolded {
        /// The last folded-in block, as in [`ChainChange::Checkpoint`].
        upto: u64,
        /// SHA-256 (lowercase hex) over the canonical state bytes, the
        /// memory group summarized.
        state_hash: String,
    },
    /// The only cut a roster-v6 (vault) republic takes (vault plan 1.3.6):
    /// the vault group always folds to one `vault_base` entry, the wiki
    /// fold stays the proposer's choice and `wiki_folded` records it. Its
    /// state hashes under `molt-chain-checkpoint-v10`. Its own variant so
    /// an older build stops instead of computing a different hash.
    CheckpointVault {
        /// The last folded-in block, as in [`ChainChange::Checkpoint`].
        upto: u64,
        /// SHA-256 (lowercase hex) over the canonical v10 state bytes.
        state_hash: String,
        /// The memory group is folded too.
        wiki_folded: bool,
    },
    /// m members chose which branch of a fork stays the chain
    /// (`docs_archive/chain/chain_rescue_plan.md` §1). Sealed at `tip_height + 1`
    /// on the chosen branch; `tip_hash` binds it there, since member
    /// signatures do not cover `prev`.
    BranchChosen {
        /// The last block both branches share.
        base_height: u64,
        /// Its link hash.
        base_hash: String,
        /// The chosen tip: the block height minus one.
        tip_height: u64,
        /// Its link hash: the block's `prev`.
        tip_hash: String,
        /// The chosen branch's block at `base_height + 1`; "" when the tip
        /// is the base.
        chosen_root: String,
        /// The runs that stop counting, as the proposer saw them.
        dropped: Vec<DroppedRun>,
    },
}

/// One run of blocks a [`ChainChange::BranchChosen`] drops: another
/// branch from the fork point, or the chosen branch above its tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedRun {
    /// The run's first height.
    pub from_height: u64,
    /// The link hash of its first block.
    pub first_hash: String,
    /// The run's last height.
    pub head_height: u64,
    /// The link hash of its last block.
    pub head_hash: String,
}

/// One committed block in the persistent chain: a threshold-signed change plus
/// its position (`height`) and a structural link to its predecessor (`prev`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainBlock {
    /// The block's sequence number: 0 = genesis, strictly monotonic, no gaps.
    pub height: u64,
    /// Hash (lowercase hex of SHA-256 over [`block_link_bytes`]) of the previous
    /// block; [`GENESIS_PREV`] for block 0.
    pub prev: String,
    /// The persistent change this block enacts.
    pub change: ChainChange,
    /// The member signatures over [`approval_bytes`]: n-of-n at the genesis
    /// (the founding attestations), m-of-n for every later block.
    pub sigs: Vec<RosterAttestation>,
}

/// **What the m members sign.** Position-bound: the block's `height` is folded
/// in, so a signature authenticates the change *at that exact sequence number*.
///
/// The genesis is special — its bytes are exactly [`roster_canonical_bytes`],
/// so the founding attestations validate a genesis block with no new signing
/// path. `height`/`republic_id` arguments are ignored for the genesis (it is
/// always height 0 and carries its own id).
pub fn approval_bytes(republic_id: &str, height: u64, change: &ChainChange) -> Vec<u8> {
    change_bytes(republic_id, height, None, change)
}

/// The fields every non-genesis change starts with: the tag, the republic
/// id, the height, and from v3 on the predecessor's identity.
fn change_head(republic_id: &str, height: u64, prev: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    match prev {
        None => out.extend_from_slice(b"molt-chain-change-v2\0"),
        Some(_) => out.extend_from_slice(b"molt-chain-change-v3\0"),
    }
    put_bytes(&mut out, republic_id.as_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    if let Some(prev) = prev {
        put_bytes(&mut out, prev.as_bytes());
    }
    out
}

/// [`approval_bytes`] (`prev` = `None`) and [`approval_bytes_v3`] in one
/// writer, so no variant can take one layout's head without the other's.
fn change_bytes(republic_id: &str, height: u64, prev: Option<&str>, change: &ChainChange) -> Vec<u8> {
    match change {
        ChainChange::Genesis {
            name: _,
            republic_id: rid,
            rule_m,
            rule_n,
            identities,
            agenda,
            relays,
            features,
        } => roster_canonical_bytes(
            rid,
            *rule_m,
            *rule_n,
            identities,
            agenda,
            relays,
            features.as_deref(),
        ),
        ChainChange::Applied {
            proposal_id,
            surface,
            payload,
        } => {
            let mut out = change_head(republic_id, height, prev);
            out.push(1); // variant tag: applied
            out.extend_from_slice(&proposal_id.to_le_bytes());
            put_bytes(&mut out, surface.as_str().as_bytes());
            // serde_json has no `preserve_order` here, so `Value::Object` is a
            // BTreeMap and this serialization is canonical across members.
            put_bytes(&mut out, &serde_json::to_vec(payload).expect("a serde_json::Value serializes - an empty frame would sign a different payload"));
            out
        }
        ChainChange::Membership {
            op,
            member,
            identity_pk,
            nostr_pk,
            relays,
            consent,
        } => {
            let mut out = change_head(republic_id, height, prev);
            out.push(2); // variant tag: membership
            out.push(match op {
                MembershipOp::Joined => 0,
                MembershipOp::Restored => 1,
            });
            put_bytes(&mut out, member.as_bytes());
            put_bytes(&mut out, identity_pk.as_bytes());
            // presence is signed too: a 0/1 discriminator keeps `Some("")`
            // and `None` from hashing to the same preimage
            match nostr_pk {
                None => out.push(0),
                Some(pk) => {
                    out.push(1);
                    put_bytes(&mut out, pk.as_bytes());
                }
            }
            // R3b: the relay declaration, signed too. CONDITIONAL on purpose:
            // an empty declaration appends NOTHING, so every pre-R3b block's
            // preimage — and its recorded signatures — stay byte-identical
            // under the same tag. Non-empty extends with a 1-marker + counted
            // run, so "no declaration" and "declared nothing" cannot collide
            // (the marker occupies a position no v2 preimage ever wrote).
            if !relays.is_empty() {
                out.push(1);
                put_count_u64(&mut out, relays.len());
                for r in relays {
                    put_bytes(&mut out, r.as_bytes());
                }
            }
            // the restored member's consent (recovery approval design,
            // 2026-08-08) — same conditional-extension scheme, its own
            // marker byte: absent appends NOTHING (pre-consent preimages
            // stay byte-identical), present extends with a 2-marker no
            // other extension writes, so the streams cannot collide.
            if let Some(c) = consent {
                out.push(2);
                put_bytes(&mut out, c.as_bytes());
            }
            out
        }
        ChainChange::Checkpoint { upto, state_hash }
        | ChainChange::CheckpointFolded { upto, state_hash } => {
            let mut out = change_head(republic_id, height, prev);
            // the folded cut is its own tag: the two commit to different
            // states, so their signatures must not be interchangeable
            out.push(match change {
                ChainChange::CheckpointFolded { .. } => 4,
                _ => 3,
            });
            out.extend_from_slice(&upto.to_le_bytes());
            put_bytes(&mut out, state_hash.as_bytes());
            out
        }
        ChainChange::CheckpointVault { upto, state_hash, wiki_folded } => {
            let mut out = change_head(republic_id, height, prev);
            out.push(5);
            out.push(u8::from(*wiki_folded));
            out.extend_from_slice(&upto.to_le_bytes());
            put_bytes(&mut out, state_hash.as_bytes());
            out
        }
        ChainChange::BranchChosen { base_height, base_hash, tip_height, tip_hash, chosen_root, dropped } => {
            let mut out = change_head(republic_id, height, prev);
            out.push(6);
            out.extend_from_slice(&base_height.to_le_bytes());
            put_bytes(&mut out, base_hash.as_bytes());
            out.extend_from_slice(&tip_height.to_le_bytes());
            put_bytes(&mut out, tip_hash.as_bytes());
            put_bytes(&mut out, chosen_root.as_bytes());
            put_count_u64(&mut out, dropped.len());
            for run in dropped {
                out.extend_from_slice(&run.from_height.to_le_bytes());
                put_bytes(&mut out, run.first_hash.as_bytes());
                out.extend_from_slice(&run.head_height.to_le_bytes());
                put_bytes(&mut out, run.head_hash.as_bytes());
            }
            out
        }
    }
}

/// **What a returning seat signs to co-approve its own re-admission**
/// (recovery approval design, 2026-08-08). Height-free on purpose — the
/// consent authorizes content ("re-admit ME, with this identity and this
/// transport anchor"), never a chain position; the survivors' position-bound
/// signatures cover the block, and they sign over the consent riding inside
/// the change. Versioned + length-prefixed like every sibling layout (never
/// separator-joined). `nostr_pk` is the
/// CANONICAL new transport anchor ("" on loopback), carried with the same
/// presence discriminator the block layout uses.
pub fn restore_consent_bytes(
    republic_id: &str,
    member: &str,
    identity_pk: &str,
    nostr_pk: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"molt-restore-consent-v1\0");
    put_bytes(&mut out, republic_id.as_bytes());
    put_bytes(&mut out, member.as_bytes());
    put_bytes(&mut out, identity_pk.as_bytes());
    if nostr_pk.is_empty() {
        out.push(0);
    } else {
        out.push(1);
        put_bytes(&mut out, nostr_pk.as_bytes());
    }
    out
}

/// How many blocks past its anchor height a v2 restore consent may seal
/// (`recovery_auto_approval.md` §7e). Single use is what closes the
/// replay; this only bounds how late a consent may land.
pub const RESTORE_CONSENT_WINDOW: u64 = 1024;

/// The capability a seat announces when its build verifies a v2 restore
/// consent; a v2 anchor is minted only once every seat announced it.
pub const RESTORE_CONSENT_V2_CAP: &str = "molt-restore-consent-v2";

/// The capability a seat announces when its build runs the sealing lock
/// (`docs_archive/chain/chain_lock_design.md` §8).
pub const CHAIN_LOCK_CAP: &str = "molt-chain-lock-v1";

/// The feature key that turns the sealing lock on: ratified at every
/// founding of a build that knows it, added to an older republic by a
/// `set_features` vote. Not a surface key (the one exception to
/// `charter_features.md` D1).
pub const CHAIN_LOCK_FEATURE: &str = "chain-lock";

/// The feature key that switches the block identity to
/// [`block_id_bytes`] from the height after the enabling block (height 1
/// when the founding ratifies it). Not a surface key, like
/// [`CHAIN_LOCK_FEATURE`].
pub const BLOCK_V2_FEATURE: &str = "block-v2";

/// The capability a seat announces when its build follows a
/// [`BLOCK_V2_FEATURE`] chain; enabling it needs every seat's.
pub const BLOCK_V2_CAP: &str = "molt-block-identity-v2";

/// The feature key of the rank at one height (cut, then `Restored`, then
/// any other block, then the lower identity), active from the height after
/// the enabling block. Not a surface key.
pub const RANK_FEATURE: &str = "height-rank";

/// The capability a seat announces when its build ranks by
/// [`RANK_FEATURE`]; enabling it needs every seat's.
pub const RANK_CAP: &str = "molt-height-rank-v1";

/// The feature key of the final hold: a seat never replaces a block that is
/// final here. On once the enabling block is final. Not a surface key.
pub const FINAL_HOLD_FEATURE: &str = "final-hold";

/// The capability a seat announces when its build holds final blocks by
/// [`FINAL_HOLD_FEATURE`]; enabling it needs every seat's.
pub const FINAL_HOLD_CAP: &str = "molt-final-hold-v1";

/// Enable-only upgrade for device-bound Vault generations.
pub const VAULT_ROTATION_FEATURE: &str = "vault-rotation";
/// Support for epoch records, all-seat cuts and device-bound recovery.
pub const VAULT_ROTATION_CAP: &str = "molt-vault-rotation-v1";
/// Capability advertisement only. Activation requires a separate charter vote.
pub const VAULT_ROTATION_READY: bool = true;

/// The feature key of the Consulate, its surface's name.
pub const CONSULATE_FEATURE: &str = "consulate";
/// The capability a seat announces when its build folds the Consulate's
/// blocks; enabling it needs every seat's.
pub const CONSULATE_CAP: &str = "molt-consulate-v1";
/// Until set, no seat announces the capability, proposes or signs the
/// enabling vote, or follows a chain that holds it.
pub const CONSULATE_READY: bool = true;

/// The feature key of bots, customers and replies in the Consulate; needs
/// [`CONSULATE_FEATURE`]. Not a surface key.
pub const CONSULATE_BOTS_FEATURE: &str = "consulate-bots";
/// The capability a seat announces when its build folds their blocks;
/// enabling it needs every seat's.
pub const CONSULATE_BOTS_CAP: &str = "molt-consulate-bots-v1";
/// As [`CONSULATE_READY`]. Set once admission, events, delivery and the
/// members' commands work end to end, in a commit of its own.
pub const CONSULATE_BOTS_READY: bool = false;

/// A lock ballot on the wire: ordered by round, then leader name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockBallot {
    /// The round.
    pub round: u64,
    /// The seat leading it.
    pub leader: String,
}

/// What a promising seat last accepted at the slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockAcceptedValue {
    /// The ballot it accepted at.
    pub round: u64,
    /// That ballot's leader.
    pub leader: String,
    /// sha256 (hex) of the change's approval bytes at the slot's height.
    pub digest: String,
    /// Live acceptances that seal it.
    pub need: u64,
    /// The proposal id the change is voted under.
    pub id: u64,
    /// The change itself for a membership change or a cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChainChange>,
    /// The holder's own position signature over the change at the slot's
    /// height: evidence a leader forwards on a forced Accept.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sig: String,
}

/// A seat's acceptance of a forced value, carried by the leader: `sig` is
/// `member`'s position signature over exactly that change at that height.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEvidence {
    /// The seat that accepted the value.
    pub member: String,
    /// Its position signature.
    pub sig: String,
}

/// What a v2 restore consent anchors to: the chain height its signer saw
/// and the seat's working transport anchor the restore replaces. Minted
/// into the recovery link (a total-loss rejoiner holds no chain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentAnchor {
    /// The minting node's head height.
    pub height: u64,
    /// The seat's working transport anchor at that head ("" on loopback).
    #[serde(default)]
    pub prev_anchor: String,
}

/// A parsed restore consent string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreConsent<'a> {
    /// The legacy bare signature over [`restore_consent_bytes`].
    V1 {
        /// Hex Ed25519 signature.
        sig: &'a str,
    },
    /// `v2:<height>:<prev_anchor>:<sig>` over [`restore_consent_bytes_v2`].
    V2 {
        /// The height the consent anchors to.
        anchor_height: u64,
        /// The working anchor the restore replaces.
        prev_anchor: &'a str,
        /// Hex Ed25519 signature.
        sig: &'a str,
    },
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse a consent string. `None` = a `v2:` string that is not in its one
/// canonical rendering (refused, never normalized: the string is inside the
/// block's signed bytes).
pub fn parse_restore_consent(s: &str) -> Option<RestoreConsent<'_>> {
    let Some(rest) = s.strip_prefix("v2:") else {
        return Some(RestoreConsent::V1 { sig: s });
    };
    let mut parts = rest.splitn(3, ':');
    let (h, prev, sig) = (parts.next()?, parts.next()?, parts.next()?);
    let anchor_height: u64 = h.parse().ok()?;
    if anchor_height.to_string() != h || !is_lower_hex(prev) || sig.is_empty() || !is_lower_hex(sig) {
        return None;
    }
    Some(RestoreConsent::V2 { anchor_height, prev_anchor: prev, sig })
}

/// Render a v2 consent string from its anchor and signature hex.
pub fn render_restore_consent_v2(anchor: &ConsentAnchor, sig: &str) -> String {
    format!("v2:{}:{}:{sig}", anchor.height, anchor.prev_anchor)
}

/// **The v2 restore consent preimage** (`recovery_auto_approval.md` §7e):
/// v1's fields plus the block's relay declaration, the anchor height and
/// the working anchor the restore replaces - so a consent binds the ledger
/// entry it writes and seals at most once.
pub fn restore_consent_bytes_v2(
    republic_id: &str,
    member: &str,
    identity_pk: &str,
    nostr_pk: &str,
    relays: &[String],
    anchor_height: u64,
    prev_anchor: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"molt-restore-consent-v2\0");
    put_bytes(&mut out, republic_id.as_bytes());
    put_bytes(&mut out, member.as_bytes());
    put_bytes(&mut out, identity_pk.as_bytes());
    if nostr_pk.is_empty() {
        out.push(0);
    } else {
        out.push(1);
        put_bytes(&mut out, nostr_pk.as_bytes());
    }
    put_count_u64(&mut out, relays.len());
    for r in relays {
        put_bytes(&mut out, r.as_bytes());
    }
    out.extend_from_slice(&anchor_height.to_le_bytes());
    put_bytes(&mut out, prev_anchor.as_bytes());
    out
}

/// The projected republic state a checkpoint attests — everything a
/// suffix-only bootstrapper needs, and nothing a node could disagree on:
/// every field is derived from the totally ordered chain, so equal chains
/// yield equal structs yield equal [`checkpoint_canonical_bytes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointState {
    /// The founding display name (genesis).
    pub founding_name: String,
    /// Approval threshold m (genesis; immutable for the republic's life).
    pub rule_m: u8,
    /// Founding member count n (genesis).
    pub rule_n: u8,
    /// The GENESIS identity table, founding order — lets every verifier
    /// RECOMPUTE `republic_id` from content (the genesis forgery check
    /// survives the genesis block being dropped).
    pub founding_identities: Vec<MemberIdentity>,
    /// The ratified founding charter (genesis).
    pub agenda: String,
    /// The ratified relay pool (genesis, roster-v4). Carried for the same
    /// reason as `founding_identities`: once the genesis block is pruned away,
    /// this summary is the ONLY threshold-signed record of what the founders
    /// agreed, and a pool that fell out of it could be swapped on a rejoiner
    /// without changing any hash.
    #[serde(default)]
    pub relays: Vec<String>,
    /// The ratified founding feature set (genesis, roster-v5). Carried for
    /// the same reason as `relays` — and the suffix walk needs it to
    /// recompute the v5 founding bytes at all. `None` on a republic founded
    /// pre-v5; presence decides the checkpoint tag (v6 stays byte-stable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub founding_features: Option<Vec<String>>,
    /// The content-derived republic id (must equal the recomputation).
    pub republic_id: String,
    /// The CURRENT roster after every membership block `<= upto`, in
    /// chain order (deterministic — the block sequence is totally ordered).
    pub roster: Vec<MemberIdentity>,
    /// The applied projection: per surface (in [`Surface::ALL`] order; the
    /// [`Surface::CHECKPOINT_V7_SURFACES`] included empty, a later surface
    /// only once it holds state), the `(proposal id, payload)` list in
    /// block order — **summarized**, not archived: a
    /// last-write-wins slot keeps only its latest entry, accumulating items
    /// all survive ([`applied_lww_slot`], v4).
    pub applied: Vec<(Surface, Vec<(u64, Value)>)>,
    /// Every proposal id consumed by an `Applied` block `<= upto`, sorted —
    /// seeds the double-apply guard of a suffix verifier.
    ///
    /// **Every** id, including those whose payload the summary dropped: this
    /// is the double-apply guard, and a summarized-away payload must never
    /// become a re-appliable proposal.
    pub consumed_ids: Vec<u64>,
    /// The **working transport anchors** at the cut: `(member, nostr_pk)` for
    /// every seat a `Restored` block re-anchored, sorted by member.
    ///
    /// Carried for the same reason as [`Self::relays`]: the blocks that
    /// re-anchored a seat are dropped at the cut, and [`Self::roster`] keeps
    /// each seat's FOUNDING anchor by design (a `Restored` block may not move
    /// a seat's identity key, so the anchor rides beside the roster rather
    /// than inside it). Without this, a compaction makes every recovered
    /// member addressable only at the key it no longer holds — silently.
    #[serde(default)]
    pub anchors: Vec<(MemberId, String)>,
    /// The relay LEDGER at the cut (R3b): `(member, relays)` for every seat
    /// whose `Membership` block declared the pool it re-joined over, sorted
    /// by member. Carried for the same reason as [`Self::anchors`]: the
    /// declaring blocks are dropped at the cut, and without the summary a
    /// compaction silently forgets who said they can reach what — the
    /// split-detection input (R4). Members without a declaration are covered
    /// by [`Self::relays`], the ratified group pool.
    #[serde(default)]
    pub member_relays: Vec<(MemberId, Vec<String>)>,
    /// The last folded-in block height.
    pub upto: u64,
}

/// **How a checkpoint summarizes one applied entry** (`log_compaction.md`
/// §B.6a, product decision 2026-08-03).
///
/// A checkpoint's state carries what the republic **is**, never the path that
/// produced it. The two kinds of applied entry are not the same:
///
/// - a **last-write-wins slot** holds a superseded *state* — only its latest
///   entry survives a cut. This is no new judgement about what matters:
///   `org_effective` already folds exactly this way, so the summary is that
///   fold's own answer, kept instead of recomputed from a history nobody
///   reads.
/// - an **accumulating item** is a distinct object rather than a superseded
///   state (Memory's notes). Those all survive — a checkpoint is a summary,
///   not a delete.
///
/// Returns the slot an entry occupies, or `None` when it accumulates. **An
/// undeclared op accumulates**: dropping something that was not superseded
/// loses data, so the unknown case takes the conservative direction. That
/// also makes the rule safe for an op an older build never heard of.
///
/// `set_image` and `remove_image` share ONE slot — a removal supersedes the
/// image it removes, which is precisely what "last write wins" means here.
///
/// The member-profile ops (`member_profiles_plan.md` §3) name the member in
/// their slot: such an edit supersedes only that seat's own picture or
/// description, so the slot is DYNAMIC — which is why this returns an owned
/// `String`. A profile payload without a `member` names no slot and
/// accumulates, so a malformed entry can never collapse two seats into one.
#[must_use]
pub fn applied_lww_slot(surface: Surface, payload: &Value) -> Option<String> {
    // Shared Files: one slot per share — the latest persist/unpersist/delete
    // IS the file's state (`persistent_uploads.md` D1, `delete_upload.md` D1)
    if surface == Surface::Files {
        return match payload.get("op").and_then(Value::as_str)? {
            "persist" | "unpersist" | "delete" => payload
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|id| format!("files.{id}")),
            _ => None,
        };
    }
    if surface != Surface::Organization {
        return None;
    }
    let member = || {
        payload
            .get("member")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
    };
    match payload.get("op").and_then(Value::as_str)? {
        "set_name" => Some("organization.name".to_string()),
        "set_charter" => Some("organization.charter".to_string()),
        "set_chat_retention" => Some("organization.retention".to_string()),
        "set_image" | "remove_image" => Some("organization.image".to_string()),
        // R6: the governed pool is a state, not a history — the latest edit
        // IS the pool
        "set_relays" => Some("organization.relays".to_string()),
        // one seat's picture, one slot — the `:` keeps the string injective
        // for member names carrying dots
        "set_member_image" | "remove_member_image" => {
            member().map(|m| format!("member.image:{m}"))
        }
        "set_member_desc" => member().map(|m| format!("member.desc:{m}")),
        _ => None,
    }
}

/// **What checkpoint signers hash.** The canonical, versioned
/// serialization of [`CheckpointState`] (`molt-chain-checkpoint-v10` for a
/// vault republic: the v9 wide layout plus `vault_pk` in both identity
/// tables; `molt-chain-checkpoint-v8` — v8
/// carries an applied group for a surface outside the frozen
/// [`Surface::CHECKPOINT_V7_SURFACES`], conditionally: the group exists
/// only once that surface holds state, so every cut made before it keeps
/// its bytes; under v8 a presence byte precedes the feature run and the
/// group count is explicit; v7
/// carries the ratified founding FEATURE SET (roster-v5), conditionally:
/// a state without one hashes byte-identically to v6; v6
/// carries the relay LEDGER, without which a cut forgets every declared
/// reachability and split detection runs on stale data; v5
/// carries the WORKING transport anchors, without which a cut strands every
/// seat that had recovered; v4 is
/// the SUMMARY rule ([`applied_lww_slot`]): item 5 carries the current state
/// rather than the complete applied history, so the same chain hashes
/// differently than it did under v3 and the tag has to say so; v3 adds
/// the ratified relay pool (roster-v4); v2
/// covers each member's `nostr_pk` third anchor in BOTH tables; under v1 a
/// served checkpoint's roster anchor could be swapped without changing the
/// state hash, so the tamper-evidence the signed roster gives the genesis vanished
/// the moment a republic pruned) —
/// same length-prefixed framing as [`roster_canonical_bytes`], so the
/// layouts stay siblings. JSON payloads serialize canonically because
/// `serde_json::Map` is a BTreeMap here (no `preserve_order` feature —
/// pinned by `serde_json_object_serializes_with_sorted_keys`).
pub fn checkpoint_canonical_bytes(s: &CheckpointState) -> Vec<u8> {
    let groups: Vec<(&str, &[(u64, Value)])> = s
        .applied
        .iter()
        .map(|(sf, entries)| (sf.as_str(), entries.as_slice()))
        .collect();
    canonical_bytes_over(s, &groups)
}

/// The layout over the applied groups as KEYS, so the v8 branch (a group
/// outside the frozen set) is pinned without such a surface existing.
fn canonical_bytes_over(s: &CheckpointState, groups: &[(&str, &[(u64, Value)])]) -> Vec<u8> {
    let mut out = Vec::new();
    // v8: a group outside the frozen v7 set — `fold_one` adds one with its
    // first entry, so a cut made before that surface existed keeps its
    // bytes. Every group present is hashed (a phantom one fails the signed
    // hash); the tag then no longer tells None from Some on the feature
    // set (presence byte), and the group count is explicit.
    let later = groups.iter().any(|(key, _)| {
        !Surface::CHECKPOINT_V7_SURFACES.iter().any(|sf| sf.as_str() == *key)
    });
    // v9: the memory group carries the wiki as ONE commitment entry
    // instead of its ratified patches (`knowledge_base_scale.md` §4.9.3).
    // Content-selected like v7 and v8, so no existing cut moves; a folded
    // state is materially different from the same chain unfolded, and the
    // tag has to say so.
    let folded = groups.iter().any(|(key, entries)| {
        *key == Surface::Memory.as_str()
            && entries
                .iter()
                .any(|(_, p)| p.get("op").and_then(Value::as_str) == Some("wiki_base"))
    });
    // v9 inherits the v8 layout wholesale: an explicit group count and the
    // feature-set presence byte.
    // v10: a vault republic's cut (vault plan 1.3.6) - the v9 wide layout
    // plus `vault_pk` as a fourth field in BOTH identity tables, the only
    // record of the keys once the genesis is pruned.
    let vault = s
        .founding_identities
        .iter()
        .chain(&s.roster)
        .any(|i| !i.vault_pk.is_empty());
    let later = later || folded || vault;
    // v7 carries the ratified founding FEATURE SET — conditionally, like
    // roster-v5 itself: a state without one (every pre-v5 republic) hashes
    // byte-identically to v6, so existing checkpoints keep verifying.
    out.extend_from_slice(if vault {
        b"molt-chain-checkpoint-v10\0".as_slice()
    } else if folded {
        b"molt-chain-checkpoint-v9\0".as_slice()
    } else if later {
        b"molt-chain-checkpoint-v8\0".as_slice()
    } else if s.founding_features.is_some() {
        b"molt-chain-checkpoint-v7\0".as_slice()
    } else {
        b"molt-chain-checkpoint-v6\0".as_slice()
    });
    put_bytes(&mut out, s.republic_id.as_bytes());
    put_bytes(&mut out, s.founding_name.as_bytes());
    out.push(s.rule_m);
    out.push(s.rule_n);
    put_count_u64(&mut out, s.founding_identities.len());
    for i in &s.founding_identities {
        put_bytes(&mut out, i.member.as_bytes());
        put_bytes(&mut out, i.identity_pk.as_bytes());
        put_bytes(&mut out, i.nostr_pk.as_bytes());
        if vault {
            put_bytes(&mut out, i.vault_pk.as_bytes());
        }
    }
    put_bytes(&mut out, s.agenda.as_bytes());
    // v3: the ratified relay pool. Without it a pruned republic's summary
    // says nothing about who can reach whom, and the tamper-evidence
    // roster-v4 gives the genesis vanishes the moment the genesis is dropped
    // — exactly what the v1→v2 bump fixed for the third anchor.
    put_count_u64(&mut out, s.relays.len());
    for r in &s.relays {
        put_bytes(&mut out, r.as_bytes());
    }
    // v7: the ratified founding feature set (see the field's own doc).
    // Written only when present, so a v6 state stays byte-identical.
    if later {
        out.push(u8::from(s.founding_features.is_some()));
    }
    if let Some(features) = &s.founding_features {
        put_count_u64(&mut out, features.len());
        for f in features {
            put_bytes(&mut out, f.as_bytes());
        }
    }
    put_count_u64(&mut out, s.roster.len());
    for i in &s.roster {
        put_bytes(&mut out, i.member.as_bytes());
        put_bytes(&mut out, i.identity_pk.as_bytes());
        put_bytes(&mut out, i.nostr_pk.as_bytes());
        if vault {
            put_bytes(&mut out, i.vault_pk.as_bytes());
        }
    }
    if later {
        put_count_u64(&mut out, groups.len());
    }
    for (key, entries) in groups {
        put_bytes(&mut out, key.as_bytes());
        put_count_u64(&mut out, entries.len());
        for (id, payload) in *entries {
            out.extend_from_slice(&id.to_le_bytes());
            put_bytes(&mut out, &serde_json::to_vec(payload).expect("a serde_json::Value serializes - an empty frame would sign a different payload"));
        }
    }
    put_count_u64(&mut out, s.consumed_ids.len());
    for id in &s.consumed_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    // v5: the working transport anchors. Without them a cut silently strands
    // every seat that had recovered (see the field's own doc).
    put_count_u64(&mut out, s.anchors.len());
    for (member, pk) in &s.anchors {
        put_bytes(&mut out, member.as_bytes());
        put_bytes(&mut out, pk.as_bytes());
    }
    // v6: the relay ledger. Without it a cut forgets every declared
    // reachability (see the field's own doc).
    put_count_u64(&mut out, s.member_relays.len());
    for (member, relays) in &s.member_relays {
        put_bytes(&mut out, member.as_bytes());
        put_count_u64(&mut out, relays.len());
        for r in relays {
            put_bytes(&mut out, r.as_bytes());
        }
    }
    out.extend_from_slice(&s.upto.to_le_bytes());
    out
}

/// **What a block's content hash is taken over** — the bytes whose SHA-256
/// becomes the *next* block's `prev`. It commits to the height, the `prev`
/// link, the [`approval_bytes`] and the exact signature set (sorted by member),
/// so neither the change nor its signatures can be altered without breaking the
/// chain's `prev` links downstream.
pub fn block_link_bytes(republic_id: &str, block: &ChainBlock) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"molt-chain-block-v1\0");
    out.extend_from_slice(&block.height.to_le_bytes());
    put_bytes(&mut out, block.prev.as_bytes());
    put_bytes(&mut out, &approval_bytes(republic_id, block.height, &block.change));
    let mut sigs: Vec<(&str, &str)> = block
        .sigs
        .iter()
        .map(|a| (a.member.as_str(), a.sig.as_str()))
        .collect();
    sigs.sort_unstable();
    for (member, sig) in sigs {
        put_bytes(&mut out, member.as_bytes());
        put_bytes(&mut out, sig.as_bytes());
    }
    out
}

/// **A block's identity from the activation height on**
/// (`block_identity_plan.md` §3, [`BLOCK_V2_FEATURE`]): what [`block_link_bytes`]
/// commits to, without the signer set. Any valid m-subset attests the same
/// block, so two seats that sealed one decision hold one identity.
pub fn block_id_bytes(republic_id: &str, block: &ChainBlock) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"molt-chain-block-v2\0");
    out.extend_from_slice(&block.height.to_le_bytes());
    put_bytes(&mut out, block.prev.as_bytes());
    put_bytes(&mut out, &approval_bytes(republic_id, block.height, &block.change));
    out
}

/// **What a member signs from the v2 activation on** (`molt-chain-change-v3`,
/// `block_identity_plan.md` §3b): `republic_id ‖ height ‖ prev ‖ change`,
/// the [`approval_bytes`] fields with the predecessor's identity after the
/// height, so a signature is valid on one branch only. The genesis keeps
/// its roster bytes.
pub fn approval_bytes_v3(republic_id: &str, height: u64, prev: &str, change: &ChainChange) -> Vec<u8> {
    change_bytes(republic_id, height, Some(prev), change)
}

#[cfg(test)]
mod branch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// v3 over the applied and the membership arm: the v2 fields with
    /// `prev` after the height, nothing else moved.
    #[test]
    fn approval_bytes_v3_pins_every_arm() {
        let applied = ChainChange::Applied { proposal_id: 9, surface: Surface::Memory, payload: json!({ "op": "x" }) };
        let mut want = b"molt-chain-change-v3\0".to_vec();
        pin_put(&mut want, b"f00");
        want.extend_from_slice(&7u64.to_le_bytes());
        pin_put(&mut want, b"ab");
        want.push(1);
        want.extend_from_slice(&9u64.to_le_bytes());
        pin_put(&mut want, b"memory");
        pin_put(&mut want, br#"{"op":"x"}"#);
        assert_eq!(approval_bytes_v3("f00", 7, "ab", &applied), want);
        let restored = ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "petra".to_string(),
            identity_pk: "aa".to_string(),
            nostr_pk: None,
            relays: vec!["r".to_string()],
            consent: Some("c".to_string()),
        };
        let mut want = b"molt-chain-change-v3\0".to_vec();
        pin_put(&mut want, b"f00");
        want.extend_from_slice(&7u64.to_le_bytes());
        pin_put(&mut want, b"ab");
        want.push(2);
        want.push(1);
        pin_put(&mut want, b"petra");
        pin_put(&mut want, b"aa");
        want.push(0);
        want.push(1);
        want.extend_from_slice(&1u64.to_le_bytes());
        pin_put(&mut want, b"r");
        want.push(2);
        pin_put(&mut want, b"c");
        assert_eq!(approval_bytes_v3("f00", 7, "ab", &restored), want);
    }

    #[test]
    fn approval_bytes_v3_pin() {
        let change = ChainChange::Checkpoint { upto: 6, state_hash: "cd".to_string() };
        let mut want = b"molt-chain-change-v3\0".to_vec();
        pin_put(&mut want, b"f00");
        want.extend_from_slice(&7u64.to_le_bytes());
        pin_put(&mut want, b"ab");
        want.push(3);
        want.extend_from_slice(&6u64.to_le_bytes());
        pin_put(&mut want, b"cd");
        assert_eq!(approval_bytes_v3("f00", 7, "ab", &change), want);
        assert_ne!(approval_bytes_v3("f00", 7, "ac", &change), want, "another predecessor, another signature");
    }

    fn ident(name: &str, pk: &str) -> MemberIdentity {
        MemberIdentity {
            member: name.to_string(),
            identity_pk: pk.to_string(),
            nostr_pk: "cc".repeat(32),
            vault_pk: String::new(),
        }
    }

    /// The determinism keystone the canonical-bytes comments PROMISE (and a
    /// total-review finding flagged missing): `serde_json::Value::Object`
    /// must serialize with sorted keys, i.e. the `preserve_order` feature
    /// must NOT be active anywhere in the build graph. If a dependency ever
    /// enables it, `Value::Object` becomes insertion-ordered and two nodes
    /// building the same logical payload differently would produce diverging
    /// `approval_bytes`/`checkpoint_canonical_bytes` — silent signature and
    /// convergence failure. This pins it at compile+test time.
    #[test]
    fn serde_json_object_serializes_with_sorted_keys() {
        // insertion order z, a, m — canonical output must reorder to a, m, z
        let mut v = serde_json::Value::Object(serde_json::Map::new());
        if let serde_json::Value::Object(m) = &mut v {
            m.insert("z".to_string(), json!(1));
            m.insert("a".to_string(), json!(2));
            m.insert("m".to_string(), json!(3));
        }
        assert_eq!(
            serde_json::to_string(&v).expect("serialize"),
            r#"{"a":2,"m":3,"z":1}"#,
            "serde_json preserve_order is ON — canonical signed bytes are no longer deterministic"
        );
        // and a byte-for-byte re-parse → re-serialize is stable
        let reparsed: serde_json::Value =
            serde_json::from_str(r#"{"m":3,"z":1,"a":2}"#).expect("parse");
        assert_eq!(
            serde_json::to_vec(&reparsed).expect("serialize"),
            r#"{"a":2,"m":3,"z":1}"#.as_bytes()
        );
    }

    /// L14 guard, permanent form: the always-present group set is
    /// [`Surface::CHECKPOINT_V7_SURFACES`], FROZEN — never `Surface::ALL`.
    /// `ALL` may grow: a later surface reaches a cut with its first applied
    /// entry (v8, `fold_one`), so a checkpoint made before it existed keeps
    /// its bytes on every build. Red only when the frozen set is touched.
    #[test]
    fn the_v7_group_set_is_frozen() {
        assert_eq!(
            Surface::CHECKPOINT_V7_SURFACES.map(|s| s.as_str()),
            ["organization", "chat", "memory", "quests", "vault", "wallet"],
            "the v7 group set is frozen — a change here re-hashes every cut checkpoint"
        );
        // a real (genesis_base-shaped) state carries one applied group per
        // frozen surface, empty ones included — pin that the bytes really
        // contain one length-prefixed group key per entry
        let mut s = pinned_state();
        s.applied = Surface::CHECKPOINT_V7_SURFACES
            .into_iter()
            .map(|sf| {
                (
                    sf,
                    if sf == Surface::Organization {
                        vec![(7, json!({ "op": "set_name", "value": "X" }))]
                    } else {
                        Vec::new()
                    },
                )
            })
            .collect();
        let bytes = checkpoint_canonical_bytes(&s);
        assert!(
            bytes.starts_with(b"molt-chain-checkpoint-v6\0"),
            "the frozen set alone stays on the old tag"
        );
        for sf in Surface::CHECKPOINT_V7_SURFACES {
            let mut needle = Vec::new();
            let name = sf.as_str().as_bytes();
            needle.extend_from_slice(
                &u32::try_from(name.len()).expect("short name").to_le_bytes(),
            );
            needle.extend_from_slice(name);
            assert!(
                bytes.windows(needle.len()).any(|w| w == needle),
                "the applied section must carry a group for {sf:?}"
            );
        }
    }

    /// **The `-v8` byte pin.** A group for a surface outside the frozen v7
    /// set — one `Surface::ALL` grew by later — moves the tag, adds a
    /// feature-set presence byte (the tag no longer tells `None` from
    /// `Some`) and an explicit group count (no longer the implied six).
    /// Nothing is skipped: a phantom empty group changes the bytes, so the
    /// signed hash refuses it and no shape check is needed. Pinned over
    /// keys, because no such surface exists in this build — that is the
    /// point of the rule.
    #[test]
    fn checkpoint_canonical_bytes_are_pinned_at_v8() {
        let s = pinned_state();
        let org: Vec<(u64, Value)> =
            vec![(7, json!({ "op": "set_name", "value": "Chess Club Reloaded" }))];
        let later: Vec<(u64, Value)> = vec![(9, json!({ "op": "share", "value": "x" }))];
        let six: Vec<(&str, &[(u64, Value)])> = Surface::CHECKPOINT_V7_SURFACES
            .iter()
            .map(|sf| {
                (
                    sf.as_str(),
                    if *sf == Surface::Organization { org.as_slice() } else { &[] },
                )
            })
            .collect();
        // the key form hashes exactly as the struct form — the six alone
        // stay on the old layout
        let mut as_struct = s.clone();
        as_struct.applied = Surface::CHECKPOINT_V7_SURFACES
            .into_iter()
            .map(|sf| (sf, if sf == Surface::Organization { org.clone() } else { Vec::new() }))
            .collect();
        let base = canonical_bytes_over(&s, &six);
        assert_eq!(base, checkpoint_canonical_bytes(&as_struct));
        assert!(base.starts_with(b"molt-chain-checkpoint-v6\0"));

        // a phantom EMPTY later group is not invisible: the bytes change,
        // so a served blob carrying one fails its signed hash
        let mut with_empty = six.clone();
        with_empty.push(("later", &[]));
        let phantom = canonical_bytes_over(&s, &with_empty);
        assert!(phantom.starts_with(b"molt-chain-checkpoint-v8\0"));
        assert_ne!(phantom, base);

        // the independent recomputation, like the v6/v7 pins
        let mut with_state = six.clone();
        with_state.push(("later", later.as_slice()));
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-chain-checkpoint-v8\0");
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(&mut want, b"f00");
        put(&mut want, b"Chess Club");
        want.push(2);
        want.push(2);
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        put(&mut want, b"play chess");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://relay.example");
        // v8: the feature-set presence byte — `None` here, so no run follows
        want.push(0);
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        // v8: the explicit group count, then every group in state order
        want.extend_from_slice(&7u64.to_le_bytes());
        for (key, entries) in &with_state {
            put(&mut want, key.as_bytes());
            want.extend_from_slice(&u64::try_from(entries.len()).expect("small").to_le_bytes());
            for (id, payload) in *entries {
                want.extend_from_slice(&id.to_le_bytes());
                put(&mut want, &serde_json::to_vec(payload).expect("serializes"));
            }
        }
        want.extend_from_slice(&2u64.to_le_bytes());
        want.extend_from_slice(&3u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        put(&mut want, "ab".repeat(32).as_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://other.example");
        want.extend_from_slice(&9u64.to_le_bytes());
        assert_eq!(
            canonical_bytes_over(&s, &with_state),
            want,
            "the v8 layout moved — bump the tag and move this pin with it"
        );

        // under one tag the presence byte must tell None from Some([])
        // from Some([x]): three different tables
        let none = canonical_bytes_over(&s, &with_state);
        let mut some = s.clone();
        some.founding_features = Some(Vec::new());
        let empty = canonical_bytes_over(&some, &with_state);
        some.founding_features = Some(vec!["memory".to_string()]);
        let one = canonical_bytes_over(&some, &with_state);
        for b in [&none, &empty, &one] {
            assert!(b.starts_with(b"molt-chain-checkpoint-v8\0"));
        }
        assert_ne!(none, empty, "v8 must tell an absent feature set from an empty one");
        assert_ne!(empty, one);
        let k = none.iter().zip(&empty).position(|(a, b)| a != b).expect("they differ");
        assert_eq!((none[k], empty[k]), (0, 1), "the presence byte");
        assert_eq!(&empty[k + 1..k + 9], &0u64.to_le_bytes());
        assert_eq!(&empty[k + 9..], &none[k + 1..]);
    }

    fn pinned_state() -> CheckpointState {
        CheckpointState {
            founding_name: "Chess Club".to_string(),
            rule_m: 2,
            rule_n: 2,
            founding_identities: vec![ident("petra", "aa"), ident("walter", "bb")],
            agenda: "play chess".to_string(),
            relays: vec!["wss://relay.example".to_string()],
            founding_features: None,
            republic_id: "f00".to_string(),
            roster: vec![ident("petra", "aa"), ident("walter", "bb")],
            applied: vec![(
                Surface::Organization,
                vec![(7, json!({ "op": "set_name", "value": "Chess Club Reloaded" }))],
            )],
            consumed_ids: vec![3, 7],
            anchors: vec![("petra".to_string(), "ab".repeat(32))],
            member_relays: vec![(
                "petra".to_string(),
                vec!["wss://other.example".to_string()],
            )],
            upto: 9,
        }
    }

    /// **The `-v4` byte pin.** The canonical bytes are what an m-of-n
    /// signature is taken over, so a change to the layout that nobody
    /// noticed breaks every signature silently. This recomputes the layout
    /// INDEPENDENTLY, field by field, rather than trusting a magic digest:
    /// when it goes red the diff says which field moved.
    ///
    /// If you meant to change the layout, bump the tag in the SAME commit
    /// and move this pin with it (the CLAUDE.md versioned-layout rule).
    #[test]
    fn checkpoint_canonical_bytes_are_pinned_at_v6() {
        let s = pinned_state();

        // the independent recomputation
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-chain-checkpoint-v6\0");
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(&mut want, b"f00");
        put(&mut want, b"Chess Club");
        want.push(2);
        want.push(2);
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        put(&mut want, b"play chess");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://relay.example");
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        put(&mut want, b"organization");
        want.extend_from_slice(&1u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        put(&mut want, br#"{"op":"set_name","value":"Chess Club Reloaded"}"#);
        want.extend_from_slice(&2u64.to_le_bytes());
        want.extend_from_slice(&3u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        put(&mut want, "ab".repeat(32).as_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://other.example");
        want.extend_from_slice(&9u64.to_le_bytes());

        assert_eq!(
            checkpoint_canonical_bytes(&s),
            want,
            "the checkpoint layout moved — bump the version tag and move this pin with it"
        );
    }

    /// The tag itself, called out separately: a layout change that forgets
    /// the bump is the failure mode the whole versioning rule exists for.
    /// A state WITHOUT a founding feature set stays v6 byte-for-byte (that
    /// is what keeps every existing checkpoint verifying); one WITH a set
    /// carries v7.
    #[test]
    fn the_checkpoint_layout_carries_its_version() {
        assert!(checkpoint_canonical_bytes(&pinned_state())
            .starts_with(b"molt-chain-checkpoint-v6\0"));
        let mut with = pinned_state();
        with.founding_features = Some(vec!["wallet".to_string()]);
        assert!(checkpoint_canonical_bytes(&with).starts_with(b"molt-chain-checkpoint-v7\0"));
    }

    /// **The `-v9` tag rule.** A cut that folded the shared memory hashes a
    /// materially different state than the same chain unfolded, so the tag
    /// moves - content-selected on the commitment entry, so no existing cut
    /// changes a byte. v9 is the v8 layout: the wide form, presence byte
    /// and explicit group count included.
    #[test]
    fn a_folded_memory_group_moves_the_tag_to_v9() {
        let base = |op: &str| {
            let mut s = pinned_state();
            s.applied = vec![(
                Surface::Memory,
                vec![(
                    0,
                    json!({ "op": op, "hash": "ab", "size": 3, "root": "cd" }),
                )],
            )];
            s
        };
        let folded = base("wiki_base");
        let plain = base("wiki_patch");
        assert!(checkpoint_canonical_bytes(&folded).starts_with(b"molt-chain-checkpoint-v9\0"));
        assert!(checkpoint_canonical_bytes(&plain).starts_with(b"molt-chain-checkpoint-v6\0"));

        // the wide layout rides along: `None` and `Some([])` must not
        // collide once the tag no longer tells them apart
        let mut some = folded.clone();
        some.founding_features = Some(Vec::new());
        let none_b = checkpoint_canonical_bytes(&folded);
        let some_b = checkpoint_canonical_bytes(&some);
        assert_ne!(none_b, some_b);
        let k = none_b
            .iter()
            .zip(&some_b)
            .position(|(a, b)| a != b)
            .expect("they differ");
        assert_eq!((none_b[k], some_b[k]), (0, 1), "the presence byte");
    }

    /// **The `-v7` byte pin** — the ratified founding FEATURE SET rides the
    /// checkpoint (`charter_features.md` D4): the suffix walk recomputes the
    /// v5 founding bytes from the blob, and a pruned republic must not lose
    /// what the founders ratified. Independent recomputation, like the v6
    /// pin above; `Some([])` and `None` must never share a byte form.
    #[test]
    fn checkpoint_canonical_bytes_are_pinned_at_v7() {
        let mut s = pinned_state();
        s.founding_features = Some(vec!["memory".to_string(), "wallet".to_string()]);

        let mut want = Vec::new();
        want.extend_from_slice(b"molt-chain-checkpoint-v7\0");
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(&mut want, b"f00");
        put(&mut want, b"Chess Club");
        want.push(2);
        want.push(2);
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        put(&mut want, b"play chess");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://relay.example");
        // v7: the founding feature run, right after the founding relay pool
        want.extend_from_slice(&2u64.to_le_bytes());
        put(&mut want, b"memory");
        put(&mut want, b"wallet");
        want.extend_from_slice(&2u64.to_le_bytes());
        for (m, pk) in [("petra", "aa"), ("walter", "bb")] {
            put(&mut want, m.as_bytes());
            put(&mut want, pk.as_bytes());
            put(&mut want, "cc".repeat(32).as_bytes());
        }
        put(&mut want, b"organization");
        want.extend_from_slice(&1u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        put(&mut want, br#"{"op":"set_name","value":"Chess Club Reloaded"}"#);
        want.extend_from_slice(&2u64.to_le_bytes());
        want.extend_from_slice(&3u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        put(&mut want, "ab".repeat(32).as_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://other.example");
        want.extend_from_slice(&9u64.to_le_bytes());

        assert_eq!(
            checkpoint_canonical_bytes(&s),
            want,
            "the v7 layout moved — bump the version tag and move this pin with it"
        );

        // an explicitly empty selection is NOT the legacy absence
        let mut empty = pinned_state();
        empty.founding_features = Some(Vec::new());
        assert_ne!(
            checkpoint_canonical_bytes(&empty),
            checkpoint_canonical_bytes(&pinned_state()),
            "Some([]) and None must never share a byte form"
        );
    }

    /// R3b's relay declaration is CONDITIONALLY signed: an empty declaration
    /// appends nothing, so every pre-R3b `Membership` preimage — and the
    /// signatures recorded over it — stays byte-identical under the v2 tag;
    /// a non-empty one strictly extends it. Both directions pinned, because
    /// either regression breaks chains silently.
    #[test]
    fn an_empty_relay_declaration_leaves_the_membership_preimage_untouched() {
        let without = approval_bytes(
            "f00",
            3,
            &ChainChange::Membership {
                op: MembershipOp::Restored,
                member: "petra".to_string(),
                identity_pk: "aa".to_string(),
                nostr_pk: Some("cc".repeat(32)),
                relays: Vec::new(),
                consent: None,
            },
        );
        // the pre-R3b layout, recomputed independently
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-chain-change-v2\0");
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(&mut want, b"f00");
        want.extend_from_slice(&3u64.to_le_bytes());
        want.push(2);
        want.push(1);
        put(&mut want, b"petra");
        put(&mut want, b"aa");
        want.push(1);
        put(&mut want, "cc".repeat(32).as_bytes());
        assert_eq!(without, want, "an empty declaration must not move a signed byte");

        let with = approval_bytes(
            "f00",
            3,
            &ChainChange::Membership {
                op: MembershipOp::Restored,
                member: "petra".to_string(),
                identity_pk: "aa".to_string(),
                nostr_pk: Some("cc".repeat(32)),
                relays: vec!["wss://relay.example".to_string()],
                consent: None,
            },
        );
        want.push(1);
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://relay.example");
        assert_eq!(with, want, "a declaration extends the preimage with a counted run");
    }

    /// **The summary rule, declared** (§B.6a). Organization's four state
    /// slots are last-write-wins — `set_image` and `remove_image` sharing
    /// ONE slot, because a removal supersedes the image it removes. Every
    /// other surface, and every undeclared op, ACCUMULATES: dropping
    /// something that was not superseded loses data, so the unknown case
    /// takes the conservative direction.
    #[test]
    fn the_last_write_wins_slots_are_exactly_the_declared_ones() {
        let op = |o: &str| json!({ "op": o, "value": "x" });
        assert_eq!(
            applied_lww_slot(Surface::Organization, &op("set_image")),
            applied_lww_slot(Surface::Organization, &op("remove_image")),
            "a removal must land in the same slot as the image it removes"
        );
        for o in ["set_name", "set_charter", "set_chat_retention", "set_relays"] {
            assert!(
                applied_lww_slot(Surface::Organization, &op(o)).is_some(),
                "{o} holds superseded state and must be summarized"
            );
        }
        // …and the three of them are distinct slots
        let slots: std::collections::BTreeSet<_> =
            ["set_name", "set_charter", "set_chat_retention", "set_image"]
                .iter()
                .filter_map(|o| applied_lww_slot(Surface::Organization, &op(o)))
                .collect();
        assert_eq!(slots.len(), 4, "distinct settings must not share a slot");

        // an op this build never heard of accumulates
        assert_eq!(applied_lww_slot(Surface::Organization, &op("set_mascot")), None);
        assert_eq!(applied_lww_slot(Surface::Organization, &json!({})), None);
        // Shared Files: the latest op per share id is the file's state
        let share = |op: &str| json!({"op": op, "id": "ab".repeat(16)});
        assert_eq!(
            applied_lww_slot(Surface::Files, &share("persist")),
            Some(format!("files.{}", "ab".repeat(16)))
        );
        assert_eq!(
            applied_lww_slot(Surface::Files, &share("unpersist")),
            applied_lww_slot(Surface::Files, &share("persist")),
            "persist and unpersist of one share share a slot"
        );
        assert_eq!(applied_lww_slot(Surface::Files, &json!({"op": "persist", "id": "nope"})), None);
        // …and a delete shares that same slot: the cut keeps the latest op,
        // so a rejoiner never sees a deleted share come back
        assert_eq!(
            applied_lww_slot(Surface::Files, &share("delete")),
            applied_lww_slot(Surface::Files, &share("persist")),
            "a delete supersedes the share it deletes"
        );
        // and no other surface declares slots — a note is a distinct object
        for s in Surface::ALL {
            if s != Surface::Organization && s != Surface::Files {
                assert_eq!(
                    applied_lww_slot(s, &op("add_note")),
                    None,
                    "{s:?} must accumulate — a checkpoint is a summary, not a delete"
                );
            }
        }
    }

    /// **Member profiles are per-member slots** (`member_profiles_plan.md`
    /// §3). A profile edit supersedes only that member's own state, so the
    /// slot carries the member: two members' pictures must never collapse
    /// into one another, while `set_member_image`/`remove_member_image`
    /// share one slot the way the org image ops do. A profile payload
    /// WITHOUT a member names no slot and accumulates — the conservative
    /// direction, so a malformed entry can never mis-collapse two seats.
    #[test]
    fn member_profile_ops_occupy_per_member_slots() {
        let op = |o: &str, m: &str| json!({ "op": o, "member": m, "value": "x" });
        let slot = |v: &Value| applied_lww_slot(Surface::Organization, v);

        assert_eq!(
            slot(&op("set_member_image", "walter")),
            slot(&op("remove_member_image", "walter")),
            "a removal must land in the same slot as the picture it removes"
        );
        assert_ne!(
            slot(&op("set_member_image", "walter")),
            slot(&op("set_member_image", "petra")),
            "two members' pictures must not share a slot"
        );
        assert_ne!(
            slot(&op("set_member_desc", "walter")),
            slot(&op("set_member_image", "walter")),
            "picture and description are two independent votes, two slots"
        );
        assert_ne!(
            slot(&op("set_member_desc", "walter")),
            slot(&op("set_member_desc", "petra")),
            "two members' descriptions must not share a slot"
        );
        // the separator keeps the slot injective for names carrying dots
        assert_ne!(
            slot(&op("set_member_image", "a.b")),
            slot(&op("set_member_image", "a")),
            "the slot string must stay injective for arbitrary member names"
        );
        // a profile payload without a member accumulates
        for o in ["set_member_image", "remove_member_image", "set_member_desc"] {
            assert_eq!(
                applied_lww_slot(Surface::Organization, &json!({ "op": o })),
                None,
                "{o} without a member must accumulate"
            );
        }
    }

    /// The genesis approval bytes must equal the roster bytes every member
    /// already signed at founding — otherwise the attestations would not
    /// validate a genesis block.
    #[test]
    fn genesis_approval_bytes_are_the_roster_bytes() {
        let identities = vec![ident("petra", "aa"), ident("walter", "bb")];
        let change = ChainChange::Genesis {
            name: "Chess Club".to_string(),
            republic_id: "f00".to_string(),
            rule_m: 2,
            rule_n: 2,
            identities: identities.clone(),
            agenda: "play".to_string(),
            relays: Vec::new(),
            features: None,
        };
        assert_eq!(
            approval_bytes("f00", 0, &change),
            roster_canonical_bytes("f00", 2, 2, &identities, "play", &[], None),
        );
    }

    /// N4b step 2 — the recovered seat's NEW transport anchor is INSIDE the
    /// signed bytes, and the layout tag was bumped for it.
    ///
    /// The whole point of the re-anchor decision is that the working key
    /// becomes authoritative by riding a threshold-signed block. If
    /// `nostr_pk` sat OUTSIDE `approval_bytes`, a relay or a hostile
    /// coordinator could swap it after the members signed and every signature
    /// would still verify — re-addressing the seat's traffic with the
    /// republic's own blessing.
    ///
    /// The tag bump is not cosmetic: reusing `-v1` for a changed layout makes
    /// old and new nodes compute different bytes for the same block, so
    /// signatures fail with nothing pointing at why.
    #[test]
    fn membership_approval_bytes_bind_the_transport_anchor() {
        let mk = |npk: Option<&str>| ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: "aa".repeat(32),
            nostr_pk: npk.map(str::to_string),
            relays: Vec::new(),
            consent: None,
        };
        let with = mk(Some(&"bb".repeat(32)));
        assert_ne!(
            approval_bytes("f00", 4, &with),
            approval_bytes("f00", 4, &mk(Some(&"cc".repeat(32)))),
            "swapping the anchor after signing must change the signed bytes"
        );
        assert_ne!(
            approval_bytes("f00", 4, &with),
            approval_bytes("f00", 4, &mk(None)),
            "an absent anchor must not collide with a present one"
        );
        assert_ne!(
            approval_bytes("f00", 4, &mk(Some(""))),
            approval_bytes("f00", 4, &mk(None)),
            "present-but-empty must not collide with absent"
        );
        assert!(
            approval_bytes("f00", 4, &with).starts_with(b"molt-chain-change-v2\0"),
            "the layout tag must be bumped when the layout changes"
        );
    }

    /// The consent extension (recovery approval design, 2026-08-08): absent
    /// consent appends NOTHING — a pre-consent block's preimage, and every
    /// signature recorded over it, stays byte-identical — while a present
    /// consent extends the bytes (the survivors sign over it, so it cannot
    /// be stripped or swapped after the fact).
    #[test]
    fn membership_approval_bytes_bind_the_consent() {
        let mk = |consent: Option<&str>| ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: "aa".repeat(32),
            nostr_pk: Some("bb".repeat(32)),
            relays: vec!["wss://r.example".to_string()],
            consent: consent.map(str::to_string),
        };
        let plain = approval_bytes("f00", 4, &mk(None));
        let with = approval_bytes("f00", 4, &mk(Some(&"dd".repeat(64))));
        assert_ne!(plain, with, "consent must be inside the signed bytes");
        assert!(
            with.starts_with(&plain[..]),
            "absent consent appends nothing — the pre-consent preimage is a strict prefix, \
             so every pre-consent signature stays valid unchanged"
        );
        assert_ne!(
            with,
            approval_bytes("f00", 4, &mk(Some(&"ee".repeat(64)))),
            "swapping the consent after signing must change the signed bytes"
        );
        assert_ne!(
            plain,
            approval_bytes("f00", 4, &mk(Some(""))),
            "present-but-empty must not collide with absent"
        );
    }

    /// The consent preimage is versioned and length-prefixed — field
    /// boundaries cannot slide (the separator-collision class the
    /// republic-id v2 rework closed stays closed here).
    #[test]
    fn restore_consent_bytes_are_versioned_and_injective() {
        let b = restore_consent_bytes("f00d", "dora", "aabb", "ccdd");
        assert!(b.starts_with(b"molt-restore-consent-v1\0"));
        assert_ne!(
            restore_consent_bytes("f00d", "ab", "c", ""),
            restore_consent_bytes("f00d", "a", "bc", ""),
            "shifting a boundary between fields must change the bytes"
        );
        assert_ne!(
            restore_consent_bytes("f00d", "dora", "aabb", ""),
            restore_consent_bytes("f00d", "dora", "aabb", "ccdd"),
            "the transport anchor is bound"
        );
        assert_ne!(
            restore_consent_bytes("f00d", "dora", "aabb", "ccdd"),
            restore_consent_bytes("beef", "dora", "aabb", "ccdd"),
            "the republic id is bound"
        );
    }

    /// v1 byte pin: the legacy layout stays byte-identical, so every sealed
    /// v1 consent keeps verifying.
    #[test]
    fn restore_consent_v1_bytes_are_pinned() {
        let mut want = b"molt-restore-consent-v1\0".to_vec();
        for f in ["f00d", "dora", "aabb"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        want.push(1);
        want.extend_from_slice(&4u32.to_le_bytes());
        want.extend_from_slice(b"ccdd");
        assert_eq!(restore_consent_bytes("f00d", "dora", "aabb", "ccdd"), want);
    }

    /// v2 byte pin (audit 2026-10-10 #5/#6): relays, anchor height and the
    /// replaced anchor are inside the signed bytes.
    #[test]
    fn restore_consent_v2_bytes_are_pinned() {
        let f = |out: &mut Vec<u8>, s: &str| {
            out.extend_from_slice(&u32::try_from(s.len()).expect("short").to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        };
        let mut want = b"molt-restore-consent-v2\0".to_vec();
        for s in ["f00d", "dora", "aabb"] {
            f(&mut want, s);
        }
        want.push(1);
        f(&mut want, "ccdd");
        want.extend_from_slice(&2u64.to_le_bytes());
        f(&mut want, "wss://a");
        f(&mut want, "wss://b");
        want.extend_from_slice(&7u64.to_le_bytes());
        f(&mut want, "ee");
        let relays = vec!["wss://a".to_string(), "wss://b".to_string()];
        assert_eq!(
            restore_consent_bytes_v2("f00d", "dora", "aabb", "ccdd", &relays, 7, "ee"),
            want
        );
        let mut empty = b"molt-restore-consent-v2\0".to_vec();
        for s in ["f00d", "dora", "aabb"] {
            f(&mut empty, s);
        }
        empty.push(0);
        empty.extend_from_slice(&0u64.to_le_bytes());
        empty.extend_from_slice(&0u64.to_le_bytes());
        f(&mut empty, "");
        assert_eq!(restore_consent_bytes_v2("f00d", "dora", "aabb", "", &[], 0, ""), empty);
    }

    #[test]
    fn restore_consent_v2_binds_relays_height_and_prev_anchor() {
        let r = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let base = restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&["wss://a"]), 5, "ee");
        for other in [
            restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&["wss://x"]), 5, "ee"),
            restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&[]), 5, "ee"),
            restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&["wss://a"]), 6, "ee"),
            restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&["wss://a"]), 5, "ef"),
            restore_consent_bytes_v2("f00d", "dora", "aabb", "cc", &r(&["wss://a", "wss://b"]), 5, "ee"),
        ] {
            assert_ne!(base, other);
        }
        assert_ne!(base, restore_consent_bytes("f00d", "dora", "aabb", "cc"));
    }

    /// The consent string: v1 is the bare signature, v2 is
    /// `v2:<height>:<prev_anchor>:<sig>` in one canonical rendering.
    #[test]
    fn restore_consent_strings_parse_canonically() {
        assert_eq!(parse_restore_consent("abcd"), Some(RestoreConsent::V1 { sig: "abcd" }));
        let anchor = ConsentAnchor { height: 12, prev_anchor: "ee".to_string() };
        let s = render_restore_consent_v2(&anchor, "abcd");
        assert_eq!(s, "v2:12:ee:abcd");
        assert_eq!(
            parse_restore_consent(&s),
            Some(RestoreConsent::V2 { anchor_height: 12, prev_anchor: "ee", sig: "abcd" })
        );
        assert_eq!(
            parse_restore_consent("v2:0::abcd"),
            Some(RestoreConsent::V2 { anchor_height: 0, prev_anchor: "", sig: "abcd" })
        );
        for bad in ["v2:012:ee:abcd", "v2:+1:ee:abcd", "v2:1:EE:abcd", "v2:1:ee:", "v2:1:ee", "v2::ee:ab", "v2:1:e:e:ab"] {
            assert_eq!(parse_restore_consent(bad), None, "{bad} is not canonical");
        }
    }

    /// Height is inside the signed bytes: the *same* change at a different
    /// sequence number signs different bytes (so it cannot be re-slotted
    /// without re-signing).
    #[test]
    fn approval_bytes_are_height_bound() {
        let change = ChainChange::Applied {
            proposal_id: 7,
            surface: Surface::Memory,
            payload: json!({"op": "add_note", "title": "t"}),
        };
        assert_ne!(
            approval_bytes("f00", 3, &change),
            approval_bytes("f00", 4, &change),
        );
    }

    /// A folded cut is not a legacy cut. Same `upto`, same hash, DIFFERENT
    /// signed bytes - otherwise a signature collected for the summarized
    /// state would also authorize the unsummarized one, and which state a
    /// node believes would depend on which build it runs.
    #[test]
    fn a_folded_checkpoint_signs_different_bytes_than_a_legacy_one() {
        let legacy = ChainChange::Checkpoint {
            upto: 9,
            state_hash: "ab".to_string(),
        };
        let folded = ChainChange::CheckpointFolded {
            upto: 9,
            state_hash: "ab".to_string(),
        };
        let a = approval_bytes("f00", 10, &legacy);
        let b = approval_bytes("f00", 10, &folded);
        assert_ne!(a, b);
        assert_eq!(a.len(), b.len(), "one byte apart: the variant tag");
        // the tag sits before `upto` (8) and the length-prefixed hash (4 + 2)
        assert_eq!(a[a.len() - 15], 3);
        assert_eq!(b[b.len() - 15], 4);
    }

    /// The block link commits to the signatures: swapping a sig changes the
    /// hashed bytes (so a downstream `prev` would no longer match).
    #[test]
    fn block_link_bytes_bind_the_signature_set() {
        let block = ChainBlock {
            height: 2,
            prev: GENESIS_PREV.to_string(),
            change: ChainChange::Applied {
                proposal_id: 1,
                surface: Surface::Quests,
                payload: json!({"op": "board_ops"}),
            },
            sigs: vec![RosterAttestation {
                member: "petra".to_string(),
                sig: "1111".to_string(),
            }],
        };
        let mut tampered = block.clone();
        tampered.sigs[0].sig = "2222".to_string();
        assert_ne!(
            block_link_bytes("f00", &block),
            block_link_bytes("f00", &tampered),
        );
    }

    /// Sorting the sig set makes the link bytes independent of collection order.
    #[test]
    fn block_link_bytes_ignore_signature_order() {
        let mk = |sigs: Vec<RosterAttestation>| ChainBlock {
            height: 5,
            prev: "ab".to_string(),
            change: ChainChange::Membership {
                op: MembershipOp::Joined,
                member: "dora".to_string(),
                identity_pk: "cc".to_string(),
                nostr_pk: None,
                relays: Vec::new(),
                consent: None,
            },
            sigs,
        };
        let a = mk(vec![
            RosterAttestation { member: "petra".to_string(), sig: "11".to_string() },
            RosterAttestation { member: "walter".to_string(), sig: "22".to_string() },
        ]);
        let b = mk(vec![
            RosterAttestation { member: "walter".to_string(), sig: "22".to_string() },
            RosterAttestation { member: "petra".to_string(), sig: "11".to_string() },
        ]);
        assert_eq!(block_link_bytes("f00", &a), block_link_bytes("f00", &b));
    }

    // -----------------------------------------------------------------
    // checkpoint-v10 and CheckpointVault (vault plan S5, 1.3.6)
    // -----------------------------------------------------------------

    /// The Consulate's group on the unchanged v8 and v10 layouts: the tail
    /// is written out byte by byte, everything before it is the state
    /// without the group, its count of seven aside.
    #[test]
    fn consulate_group_bytes_are_pinned() {
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).expect("short").to_le_bytes());
            out.extend_from_slice(b);
        };
        let mode = json!({ "op": "mode", "rev": 2, "value": "paused", "off_rev": 0 });
        let revoke = json!({ "op": "key_revoke", "key": "00000000000000aa" });
        let mut group = Vec::new();
        put(&mut group, b"consulate");
        group.extend_from_slice(&2u64.to_le_bytes());
        group.extend_from_slice(&11u64.to_le_bytes());
        put(&mut group, br#"{"key":"00000000000000aa","op":"key_revoke"}"#);
        group.extend_from_slice(&12u64.to_le_bytes());
        put(&mut group, br#"{"off_rev":0,"op":"mode","rev":2,"value":"paused"}"#);

        let mut plain = pinned_state();
        plain.founding_features = Some(vec!["block-v2".to_string()]);
        plain.applied = Surface::CHECKPOINT_V7_SURFACES.into_iter().map(|sf| (sf, Vec::new())).collect();
        for (s, tag) in [(plain, "v8"), (v10_state(), "v10")] {
            let without = checkpoint_canonical_bytes(&s);
            let mut with = s.clone();
            with.applied.push((Surface::Consulate, vec![(11, revoke.clone()), (12, mode.clone())]));
            let got = checkpoint_canonical_bytes(&with);
            assert!(got.starts_with(format!("molt-chain-checkpoint-{tag}\0").as_bytes()), "{tag}");
            // everything after the groups: the consumed ids, anchors, ledger
            let tail = {
                let mut t = Vec::new();
                t.extend_from_slice(&u64::try_from(s.consumed_ids.len()).expect("few").to_le_bytes());
                for id in &s.consumed_ids {
                    t.extend_from_slice(&id.to_le_bytes());
                }
                without.windows(t.len()).rposition(|w| w == t.as_slice()).map(|at| without[at..].to_vec()).expect("a tail")
            };
            let mut want_end = group.clone();
            want_end.extend_from_slice(&tail);
            assert!(got.ends_with(&want_end), "{tag}: the group, then the unchanged tail");
            if tag == "v10" {
                let head = &without[..without.len() - tail.len()];
                let mut want = head.to_vec();
                // the count before the first group key
                let first = want.windows(16).position(|w| w == b"\x0c\0\0\0organization").expect("groups");
                want[first - 8..first].copy_from_slice(&7u64.to_le_bytes());
                want.extend_from_slice(&want_end);
                assert_eq!(got, want);
            } else {
                assert!(without.starts_with(b"molt-chain-checkpoint-v7\0"), "no group: the old layout");
            }
        }
    }

    /// Diplomacy's group stands after the Consulate's, on the same layout.
    #[test]
    fn diplomacy_group_bytes_are_pinned() {
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).expect("short").to_le_bytes());
            out.extend_from_slice(b);
        };
        let mut with = v10_state();
        with.applied.push((Surface::Consulate, vec![(11, json!({ "op": "key_revoke", "key": "00000000000000aa" }))]));
        let mut group = Vec::new();
        put(&mut group, b"consulate");
        group.extend_from_slice(&1u64.to_le_bytes());
        group.extend_from_slice(&11u64.to_le_bytes());
        put(&mut group, br#"{"key":"00000000000000aa","op":"key_revoke"}"#);
        let before = checkpoint_canonical_bytes(&with);
        with.applied.push((Surface::Diplomacy, vec![(12, json!({ "op": "key_init", "gen": 1, "reason": "first" }))]));
        let got = checkpoint_canonical_bytes(&with);
        let at = before.windows(group.len()).position(|w| w == group).expect("the Consulate's group") + group.len();
        put(&mut group, b"diplomacy");
        group.extend_from_slice(&1u64.to_le_bytes());
        group.extend_from_slice(&12u64.to_le_bytes());
        put(&mut group, br#"{"gen":1,"op":"key_init","reason":"first"}"#);
        assert!(got.starts_with(b"molt-chain-checkpoint-v10\0"));
        assert!(got.ends_with(&[group, before[at..].to_vec()].concat()), "the group, then the unchanged tail");
    }

    fn keyed(name: &str, pk: &str, vault: &str) -> MemberIdentity {
        MemberIdentity { vault_pk: vault.to_string(), ..ident(name, pk) }
    }

    fn vault_entry(hash: &str, size: u64) -> (u64, Value) {
        (0, json!({ "op": "vault_base", "hash": hash, "size": size }))
    }

    /// A vault republic's cut: keyed tables, the vault group folded.
    fn v10_state() -> CheckpointState {
        let mut s = pinned_state();
        s.founding_identities = vec![keyed("petra", "aa", "11"), keyed("walter", "bb", "22")];
        s.roster = s.founding_identities.clone();
        s.founding_features = Some(vec!["vault".to_string()]);
        s.applied = Surface::CHECKPOINT_V7_SURFACES
            .into_iter()
            .map(|sf| (sf, if sf == Surface::Vault { vec![vault_entry("ee", 19)] } else { Vec::new() }))
            .collect();
        s
    }

    #[test]
    fn checkpoint_v10_byte_pin() {
        let s = v10_state();
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        let table = |want: &mut Vec<u8>| {
            want.extend_from_slice(&2u64.to_le_bytes());
            for (m, pk, v) in [("petra", "aa", "11"), ("walter", "bb", "22")] {
                put(want, m.as_bytes());
                put(want, pk.as_bytes());
                put(want, "cc".repeat(32).as_bytes());
                put(want, v.as_bytes());
            }
        };
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-chain-checkpoint-v10\0");
        put(&mut want, b"f00");
        put(&mut want, b"Chess Club");
        want.push(2);
        want.push(2);
        table(&mut want);
        put(&mut want, b"play chess");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://relay.example");
        // the v8 wide form: presence byte, then the feature run
        want.push(1);
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"vault");
        table(&mut want);
        want.extend_from_slice(&6u64.to_le_bytes());
        for sf in Surface::CHECKPOINT_V7_SURFACES {
            put(&mut want, sf.as_str().as_bytes());
            if sf == Surface::Vault {
                want.extend_from_slice(&1u64.to_le_bytes());
                want.extend_from_slice(&0u64.to_le_bytes());
                put(&mut want, br#"{"hash":"ee","op":"vault_base","size":19}"#);
            } else {
                want.extend_from_slice(&0u64.to_le_bytes());
            }
        }
        want.extend_from_slice(&2u64.to_le_bytes());
        want.extend_from_slice(&3u64.to_le_bytes());
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        put(&mut want, "ab".repeat(32).as_bytes());
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"petra");
        want.extend_from_slice(&1u64.to_le_bytes());
        put(&mut want, b"wss://other.example");
        want.extend_from_slice(&9u64.to_le_bytes());
        assert_eq!(
            checkpoint_canonical_bytes(&s),
            want,
            "the v10 layout moved - bump the tag and move this pin with it"
        );
    }

    /// `founding_identities` is the only record of the vault keys after the
    /// genesis is pruned: both tables bind them.
    #[test]
    fn checkpoint_v10_hashes_vault_pk_in_both_tables() {
        let s = v10_state();
        let base = checkpoint_canonical_bytes(&s);
        let mut founding = s.clone();
        founding.founding_identities[1].vault_pk = "33".to_string();
        let mut roster = s.clone();
        roster.roster[1].vault_pk = "33".to_string();
        assert_ne!(checkpoint_canonical_bytes(&founding), base);
        assert_ne!(checkpoint_canonical_bytes(&roster), base);
        assert_ne!(checkpoint_canonical_bytes(&founding), checkpoint_canonical_bytes(&roster));
    }

    /// The tag is the vault's whether or not the wiki folded too.
    #[test]
    fn checkpoint_v10_with_and_without_wiki_fold() {
        let plain = v10_state();
        let mut wiki = v10_state();
        if let Some((_, g)) = wiki.applied.iter_mut().find(|(sf, _)| *sf == Surface::Memory) {
            g.push((0, json!({ "op": "wiki_base", "hash": "ab", "size": 3, "rev_at_cut": 1 })));
        }
        let a = checkpoint_canonical_bytes(&plain);
        let b = checkpoint_canonical_bytes(&wiki);
        assert!(a.starts_with(b"molt-chain-checkpoint-v10\0"));
        assert!(b.starts_with(b"molt-chain-checkpoint-v10\0"));
        assert_ne!(a, b);
    }

    /// A republic that never got a deposit still folds to one entry; a
    /// keyless state never takes the vault tag.
    #[test]
    fn checkpoint_v10_with_an_empty_vault_base() {
        let mut s = v10_state();
        if let Some((_, g)) = s.applied.iter_mut().find(|(sf, _)| *sf == Surface::Vault) {
            *g = vec![vault_entry("e3", 27)];
        }
        let b = checkpoint_canonical_bytes(&s);
        assert!(b.starts_with(b"molt-chain-checkpoint-v10\0"));
        assert_ne!(b, checkpoint_canonical_bytes(&v10_state()));
        assert!(checkpoint_canonical_bytes(&pinned_state()).starts_with(b"molt-chain-checkpoint-v6\0"));
    }

    #[test]
    fn checkpoint_vault_approval_bytes_pin() {
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        let mut seen = Vec::new();
        for wiki_folded in [false, true] {
            let c = ChainChange::CheckpointVault { upto: 9, state_hash: "ab".to_string(), wiki_folded };
            let mut want = b"molt-chain-change-v2\0".to_vec();
            put(&mut want, b"f00");
            want.extend_from_slice(&10u64.to_le_bytes());
            want.push(5);
            want.push(u8::from(wiki_folded));
            want.extend_from_slice(&9u64.to_le_bytes());
            put(&mut want, b"ab");
            assert_eq!(approval_bytes("f00", 10, &c), want);
            seen.push(want);
        }
        for legacy in [
            ChainChange::Checkpoint { upto: 9, state_hash: "ab".to_string() },
            ChainChange::CheckpointFolded { upto: 9, state_hash: "ab".to_string() },
        ] {
            let b = approval_bytes("f00", 10, &legacy);
            assert!(seen.iter().all(|v| *v != b));
        }
        assert_ne!(seen[0], seen[1]);
    }

    fn pin_block(sigs: &[(&str, &str)]) -> ChainBlock {
        ChainBlock {
            height: 7,
            prev: "ab".to_string(),
            change: ChainChange::Checkpoint { upto: 6, state_hash: "cd".to_string() },
            sigs: sigs
                .iter()
                .map(|(m, s)| RosterAttestation { member: (*m).to_string(), sig: (*s).to_string() })
                .collect(),
        }
    }

    fn pin_put(out: &mut Vec<u8>, b: &[u8]) {
        out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(b);
    }

    #[test]
    fn block_link_bytes_v1_pin() {
        let block = pin_block(&[("walter", "02"), ("petra", "01")]);
        let mut want = b"molt-chain-block-v1\0".to_vec();
        want.extend_from_slice(&7u64.to_le_bytes());
        pin_put(&mut want, b"ab");
        pin_put(&mut want, &approval_bytes("f00", 7, &block.change));
        for (m, s) in [("petra", "01"), ("walter", "02")] {
            pin_put(&mut want, m.as_bytes());
            pin_put(&mut want, s.as_bytes());
        }
        assert_eq!(block_link_bytes("f00", &block), want);
    }

    /// `block_identity_plan.md` §3: the v2 identity drops the signer set.
    #[test]
    fn block_id_bytes_v2_pin() {
        let block = pin_block(&[("petra", "01"), ("walter", "02")]);
        let mut want = b"molt-chain-block-v2\0".to_vec();
        want.extend_from_slice(&7u64.to_le_bytes());
        pin_put(&mut want, b"ab");
        pin_put(&mut want, &approval_bytes("f00", 7, &block.change));
        assert_eq!(block_id_bytes("f00", &block), want);
        let other = pin_block(&[("dora", "03"), ("walter", "02")]);
        assert_eq!(block_id_bytes("f00", &other), want, "another attestation, one identity");
        assert_ne!(block_link_bytes("f00", &other), block_link_bytes("f00", &block));
        let mut moved = block.clone();
        moved.prev = "ac".to_string();
        assert_ne!(block_id_bytes("f00", &moved), want, "prev is part of the identity");
    }

    /// The additive-only rule: a build that predates the variant refuses
    /// the block instead of reading it as something else.
    #[test]
    fn an_older_reader_stops_at_checkpoint_vault() {
        #[derive(Debug, Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        #[allow(dead_code)]
        enum Older {
            Genesis {},
            Applied {},
            Membership {},
            Checkpoint { upto: u64, state_hash: String },
            CheckpointFolded { upto: u64, state_hash: String },
        }
        let c = ChainChange::CheckpointVault { upto: 9, state_hash: "ab".to_string(), wiki_folded: true };
        let json = serde_json::to_value(&c).expect("serializes");
        assert_eq!(json.get("kind").and_then(Value::as_str), Some("checkpoint_vault"));
        assert!(serde_json::from_value::<Older>(json.clone()).is_err());
        let legacy = serde_json::to_value(ChainChange::Checkpoint { upto: 9, state_hash: "ab".to_string() })
            .expect("serializes");
        assert!(serde_json::from_value::<Older>(legacy).is_ok(), "the twin decodes");
        assert_eq!(serde_json::from_value::<ChainChange>(json).expect("round trip"), c);
    }
}
