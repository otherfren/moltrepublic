// SPDX-License-Identifier: GPL-3.0-or-later

//! Founding-ritual invites (transport concept §3.3).
//!
//! A founding invite carries a **high-entropy single-use ticket** and the
//! transport path to the founder's invite queue. Activating it is bound to
//! the ticket by a MAC: the member sends
//! `JoinRequest{ name, identity pk, nostr pk, mac }` with
//! `mac = HMAC-SHA256(KDF(ticket), 0x02 ‖ name ‖ 0 ‖ pk ‖ 0 ‖ nostr_pk)`
//! (v2 — the explicit version byte keeps a v1 link from being replayed into
//! a v2 seat, and binding the Nostr key is what anchors the roster's third
//! anchor to the ticket holder). The founder verifies the MAC against the
//! unspent ticket and spends it — a bare leaked queue address cannot knock,
//! and a replayed ticket is rejected.
//!
//! The ritual's two wire messages (`JoinRequest` on the invite queue,
//! `SealSigned` on the reply queue) ride the transport as ordinary
//! payloads; here they are the plaintext inside the per-queue wrap. From
//! T2 on they sit inside MLS ciphertext.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::NetError;

type HmacSha256 = Hmac<Sha256>;

/// Ticket length in bytes (256-bit single-use secret).
const TICKET_LEN: usize = 32;

/// A fresh single-use invite ticket, lowercase hex (256-bit).
pub fn mint_ticket() -> Result<String, NetError> {
    Ok(hex::encode(crate::os_random::<TICKET_LEN>()?))
}

/// The MAC binding an activation to its ticket (v2):
/// `HMAC-SHA256(KDF(ticket), 0x02 ‖ name ‖ 0 ‖ pk ‖ 0 ‖ nostr_pk)`,
/// lowercase hex. The leading version byte makes the layout explicit, so a
/// MAC minted under the v1 formula (`name ‖ 0 ‖ pk` — no version byte, no
/// Nostr anchor) can never verify against a v2 seat; binding `nostr_pk`
/// makes the roster's third anchor as ticket-bound as the identity key.
/// `KDF(ticket)` is a domain-separated SHA-256 of the ticket (unchanged
/// from v1), so the raw ticket is never the HMAC key directly.
pub fn join_mac(ticket: &str, name: &str, identity_pk: &str, nostr_pk: &str) -> String {
    hex::encode(
        join_mac_state(ticket, name, identity_pk, nostr_pk)
            .finalize()
            .into_bytes(),
    )
}

/// The keyed, fully-updated HMAC state behind [`join_mac`] and
/// [`verify_join_mac`] — ONE place computes the layout, so mint and verify
/// cannot drift.
fn join_mac_state(ticket: &str, name: &str, identity_pk: &str, nostr_pk: &str) -> HmacSha256 {
    let mut kdf = Sha256::new_with_prefix(b"molt-invite-mac-key\0");
    use sha2::Digest;
    kdf.update(ticket.as_bytes());
    let key = kdf.finalize();
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts any key length");
    mac.update(&[0x02u8]);
    mac.update(name.as_bytes());
    mac.update(&[0u8]);
    mac.update(identity_pk.as_bytes());
    mac.update(&[0u8]);
    mac.update(nostr_pk.as_bytes());
    mac
}

/// Verify an activation MAC against the ticket in constant time. The
/// caller is still responsible for single-use (spend the ticket on the
/// first accepted request).
pub fn verify_join_mac(
    ticket: &str,
    name: &str,
    identity_pk: &str,
    nostr_pk: &str,
    mac_hex: &str,
) -> bool {
    // The wire form is exactly lowercase hex of a 32-byte HMAC — an
    // uppercase or malformed spelling is not the MAC we minted (this
    // shape check is over the ATTACKER'S input only, so its timing
    // reveals nothing about the expected value).
    if mac_hex.len() != 64
        || !mac_hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let Ok(given) = hex::decode(mac_hex) else {
        return false;
    };
    // the battle-tested constant-time compare (subtle, inside hmac) —
    // replaces the hand-rolled XOR fold (mdk_evaluation.md §7.7)
    join_mac_state(ticket, name, identity_pk, nostr_pk)
        .verify_slice(&given)
        .is_ok()
}

/// The **v2 invite handover** (N4a, `nostr_n4_plan.md` §3): what a founding
/// invite link carries beyond the display preview — everything a joining
/// node needs to reach the founder over Nostr. Replaces the queue-shaped
/// `server\nqueue_id\nwrap\nseat` blob of the pre-N4 link, which could not
/// even authenticate a join (it carried only a ticket prefix).
///
/// In memory the npub is the CANONICAL hex anchor (the roster form); on the
/// wire it travels as bech32 (`npub1…`, the link/UI form — concept §3). The
/// decode side is strict and fail-closed: a link is untrusted input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteHandoverV2 {
    /// The seat this invite fills (0-based).
    pub seat: u32,
    /// The FULL single-use ticket (64 lowercase hex) — the MAC key material.
    pub ticket: String,
    /// The founder's transport anchor, canonical x-only hex (the gift-wrap
    /// recipient for the JoinRequest).
    pub npub: String,
    /// The invite relays (normalized `ws://`/`wss://` URLs, 1..=
    /// [`crate::welcome::MAX_PAYLOAD_RELAYS`]).
    pub relays: Vec<String>,
}

const INVITE_HANDOVER_VERSION: u8 = 2;

/// The transport handover a **recovery** link carries (N4b).
///
/// The founding twin plus the republic id, minus the seat: a rejoiner is
/// returning to a seat it already holds, so there is no seat index to pick,
/// but it CANNOT derive the republic id (it has no roster yet) while the seat
/// proof must bind exactly that id — so the coordinator carries it.
///
/// Both sides then check it against their own: the coordinator verifies the
/// proof against ITS id, so a doctored link's id simply fails to verify, and
/// the rejoiner re-derives the real id from the genesis once it catches up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryHandoverV2 {
    /// The FULL single-use recovery ticket (64 lowercase hex).
    pub ticket: String,
    /// The COORDINATOR's transport anchor — the gift-wrap recipient for the
    /// RecoverRequest.
    pub npub: String,
    /// The relays the coordinator listens on.
    pub relays: Vec<String>,
    /// The republic's content-derived id, which the seat proof binds.
    pub republic_id: String,
    /// The seat's ANCHORED identity pk (public, from the coordinator's
    /// roster). The rejoiner uses it to resolve WHICH ritual derivation this
    /// seat's identity used (founder vs joiner salt) and to refuse a wrong
    /// phrase locally. Additive: empty on links minted by older builds.
    pub identity_pk: String,
    /// What the rejoiner's v2 restore consent binds (the minting head and
    /// the seat's working anchor). `None` on links minted by older builds:
    /// the rejoiner then signs a v1 consent.
    pub consent_anchor: Option<molt_core::chain::ConsentAnchor>,
}

const RECOVERY_HANDOVER_VERSION: u8 = 2;

#[derive(Serialize, Deserialize)]
struct RecoveryWire {
    v: u8,
    ticket: String,
    npub: String,
    relays: Vec<String>,
    republic_id: String,
    #[serde(default)]
    identity_pk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consent_anchor: Option<molt_core::chain::ConsentAnchor>,
}

impl RecoveryHandoverV2 {
    /// Render the handover as one URL-safe hex segment.
    pub fn encode(&self) -> Result<String, NetError> {
        use nostr::nips::nip19::ToBech32;
        if self.ticket.len() != 64 || !is_lower_hex(&self.ticket) {
            return Err(NetError::Framing("recovery ticket is malformed".into()));
        }
        if self.republic_id.is_empty() || !is_lower_hex(&self.republic_id) {
            return Err(NetError::Framing("recovery republic id is malformed".into()));
        }
        let relays = InviteHandoverV2::check_relays(&self.relays)?;
        let canonical = crate::nostr::canonical_nostr_pk(&self.npub)?;
        let npub = nostr::PublicKey::from_hex(&canonical)
            .map_err(|e| NetError::Framing(format!("npub encode: {e}")))?
            .to_bech32()
            .map_err(|e| NetError::Framing(format!("npub encode: {e}")))?;
        if !self.identity_pk.is_empty()
            && (self.identity_pk.len() != 64 || !is_lower_hex(&self.identity_pk))
        {
            return Err(NetError::Framing("recovery identity pk is malformed".into()));
        }
        let wire = RecoveryWire {
            v: RECOVERY_HANDOVER_VERSION,
            ticket: self.ticket.clone(),
            npub,
            relays,
            republic_id: self.republic_id.clone(),
            identity_pk: self.identity_pk.clone(),
            consent_anchor: self.consent_anchor.clone(),
        };
        Ok(hex::encode(
            serde_json::to_string(&wire).map_err(|e| NetError::Framing(e.to_string()))?,
        ))
    }

    /// Parse and validate — strict, fail-closed, and honest about a
    /// pre-N4b (queue-shaped) recovery link.
    pub fn decode(blob: &str) -> Result<Self, NetError> {
        let bytes = hex::decode(blob.trim())
            .map_err(|_| NetError::Framing("not a recovery handover segment".into()))?;
        let wire = String::from_utf8(bytes)
            .map_err(|_| NetError::Framing("not a recovery handover segment".into()))?;
        let parsed: RecoveryWire = serde_json::from_str(&wire).map_err(|_| {
            if wire.contains('\n') {
                NetError::Framing(
                    "this is a recovery link from an older build - ask for a fresh one"
                        .into(),
                )
            } else {
                NetError::Framing("not a recovery handover".into())
            }
        })?;
        if parsed.v != RECOVERY_HANDOVER_VERSION {
            return Err(NetError::Framing(format!(
                "unsupported recovery handover version {} - this build reads \
                 v{RECOVERY_HANDOVER_VERSION}",
                parsed.v
            )));
        }
        if parsed.ticket.len() != 64 || !is_lower_hex(&parsed.ticket) {
            return Err(NetError::Framing("recovery ticket is malformed".into()));
        }
        if parsed.republic_id.is_empty() || !is_lower_hex(&parsed.republic_id) {
            return Err(NetError::Framing("recovery republic id is malformed".into()));
        }
        if !parsed.identity_pk.is_empty()
            && (parsed.identity_pk.len() != 64 || !is_lower_hex(&parsed.identity_pk))
        {
            return Err(NetError::Framing("recovery identity pk is malformed".into()));
        }
        if parsed.consent_anchor.as_ref().is_some_and(|a| !a.prev_anchor.is_empty() && !is_lower_hex(&a.prev_anchor)) {
            return Err(NetError::Framing("recovery consent anchor is malformed".into()));
        }
        use nostr::nips::nip19::FromBech32;
        let pk = nostr::PublicKey::from_bech32(&parsed.npub)
            .map_err(|e| NetError::Framing(format!("recovery npub: {e}")))?;
        // bech32 decoding does no curve validation — the ONE anchor gate does
        let npub = crate::nostr::canonical_nostr_pk(&pk.to_hex())?;
        let relays = InviteHandoverV2::check_relays(&parsed.relays)?;
        Ok(RecoveryHandoverV2 {
            ticket: parsed.ticket,
            npub,
            relays,
            republic_id: parsed.republic_id,
            identity_pk: parsed.identity_pk,
            consent_anchor: parsed.consent_anchor,
        })
    }
}

/// The wire form: versioned JSON, npub as bech32.
#[derive(Serialize, Deserialize)]
struct HandoverWire {
    v: u8,
    seat: u32,
    ticket: String,
    npub: String,
    relays: Vec<String>,
}

fn is_lower_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl InviteHandoverV2 {
    /// The pre-hex wire JSON — split from [`encode`](Self::encode) so tests
    /// can tamper with individual fields.
    fn wire(&self) -> Result<String, NetError> {
        use nostr::nips::nip19::ToBech32;
        let canonical = crate::nostr::canonical_nostr_pk(&self.npub)?;
        let npub = nostr::PublicKey::from_hex(&canonical)
            .map_err(|e| NetError::Framing(format!("npub encode: {e}")))?
            .to_bech32()
            .map_err(|e| NetError::Framing(format!("npub encode: {e}")))?;
        let wire = HandoverWire {
            v: INVITE_HANDOVER_VERSION,
            seat: self.seat,
            ticket: self.ticket.clone(),
            npub,
            relays: self.relays.clone(),
        };
        serde_json::to_string(&wire).map_err(|e| NetError::Framing(e.to_string()))
    }

    /// Render the handover as one URL-safe hex segment.
    pub fn encode(&self) -> Result<String, NetError> {
        if self.ticket.len() != 64 || !is_lower_hex(&self.ticket) {
            return Err(NetError::Framing("invite ticket is malformed".into()));
        }
        Self::check_relays(&self.relays)?;
        Ok(hex::encode(self.wire()?))
    }

    /// Parse and validate a handover segment — strict, fail-closed, and
    /// honest about a pre-N4 (queue-shaped) link.
    pub fn decode(blob: &str) -> Result<Self, NetError> {
        let bytes = hex::decode(blob.trim())
            .map_err(|_| NetError::Framing("not an invite handover segment".into()))?;
        let wire = String::from_utf8(bytes)
            .map_err(|_| NetError::Framing("not an invite handover segment".into()))?;
        let parsed: HandoverWire = serde_json::from_str(&wire).map_err(|_| {
            if wire.contains('\n') {
                NetError::Framing(
                    "this is an invite from an older build - mint a fresh one"
                        .into(),
                )
            } else {
                NetError::Framing("not an invite handover".into())
            }
        })?;
        if parsed.v != INVITE_HANDOVER_VERSION {
            return Err(NetError::Framing(format!(
                "unsupported invite handover version {} - this build reads v{INVITE_HANDOVER_VERSION}",
                parsed.v
            )));
        }
        if parsed.ticket.len() != 64 || !is_lower_hex(&parsed.ticket) {
            return Err(NetError::Framing("invite ticket is malformed".into()));
        }
        use nostr::nips::nip19::FromBech32;
        let pk = nostr::PublicKey::from_bech32(&parsed.npub)
            .map_err(|e| NetError::Framing(format!("invite npub: {e}")))?;
        // bech32 decoding does no curve validation either — canonicalize
        // through the ONE anchor gate (normalize-or-reject)
        let npub = crate::nostr::canonical_nostr_pk(&pk.to_hex())?;
        let relays = Self::check_relays(&parsed.relays)?;
        Ok(InviteHandoverV2 {
            seat: parsed.seat,
            ticket: parsed.ticket,
            npub,
            relays,
        })
    }

    /// 1..=MAX relays, each normalized through the WHATWG-parser gate.
    fn check_relays(relays: &[String]) -> Result<Vec<String>, NetError> {
        if relays.is_empty() {
            return Err(NetError::Framing("an invite must carry at least one relay".into()));
        }
        if relays.len() > crate::welcome::MAX_PAYLOAD_RELAYS {
            return Err(NetError::Framing(format!(
                "{} relays - more than the {} an invite may carry",
                relays.len(),
                crate::welcome::MAX_PAYLOAD_RELAYS
            )));
        }
        relays
            .iter()
            .map(|r| {
                molt_core::relay::normalize_relay_url(r)
                    .map_err(|e| NetError::Framing(format!("invite relay {r:?}: {e}")))
            })
            .collect()
    }
}

/// Where the founder sends the canonical table back: the reply queue the
/// joining member created and subscribed to. In SMP each party owns the
/// queue it *receives* on, so the reply queue belongs to the member and its
/// address travels here, inside the `JoinRequest`. All fields are strings so
/// the handover needs no serde on the transport address types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyHandover {
    /// The reply queue's server (`smp://fingerprint@host`; the loopback hub
    /// ignores it).
    pub server: String,
    /// The reply queue's send-side id, lowercase hex.
    pub queue_id: String,
    /// The reply queue's per-queue wrap key, lowercase hex.
    pub wrap: String,
}

/// One member's activation of a founding invite (transport concept §3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    /// Which invite this answers (0-based seat index).
    pub seat: u32,
    /// The member's self-chosen display name.
    pub name: String,
    /// The member's per-workspace identity public key, lowercase hex.
    pub identity_pk: String,
    /// The member's Nostr transport anchor (x-only BIP-340 key, lowercase
    /// hex), ticket-salted per seat (`molt_net::nostr_identity`). Additive:
    /// empty only from a pre-N1 sender — whose MAC then fails v2 anyway.
    #[serde(default)]
    pub nostr_pk: String,
    /// `join_mac(ticket, name, identity_pk, nostr_pk)` (v2).
    pub mac: String,
    /// The member's reply queue, so the founder can send the table back.
    /// `None` only on the legacy path where the founder pre-created it.
    #[serde(default)]
    pub reply: Option<ReplyHandover>,
    /// The member's MLS KeyPackage (hex of the wire bytes), so the founder can
    /// add it to the group and the same identity anchors both the genesis table
    /// and the MLS credential (concept §3.3). Empty on a pre-MLS path.
    #[serde(default)]
    pub key_package: String,
    /// The relays this joiner actually dials (its confirmed subset of the
    /// invite pool) — DISPLAY-grade, not MAC-bound: it lets the founder say
    /// "this member cannot reach relay X" in the ritual log instead of both
    /// sides staring at a partial mesh. Empty = no declaration (loopback,
    /// pre-declaration senders).
    #[serde(default)]
    pub relays: Vec<String>,
    /// The joiner's vault key (X25519, lowercase hex), always sent by a
    /// vault-capable build; not MAC-bound (the member's sign-what-you-see
    /// check binds it). Empty from an older joiner, and then absent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vault_pk: String,
    /// The joiner build's capabilities (not MAC-bound). Empty from an
    /// older joiner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
}

/// A total-loss member's activation of a recovery link (recovery_ritual.md §4):
/// it proves its seat with a signature by its RE-DERIVED identity key (the seat
/// proof), so a leaked link alone cannot answer the challenge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverRequest {
    /// The seat's member handle.
    pub member: String,
    /// The member's re-derived identity pk (must equal the anchored one), hex.
    pub identity_pk: String,
    /// The member's fresh MLS KeyPackage (hex of the wire bytes) to re-key its leaf.
    pub key_package: String,
    /// The single-use recovery ticket the seat proof is bound to.
    pub ticket: String,
    /// The seat proof: `sign(identity, ticket ‖ key_package ‖ republic_id ‖
    /// new_nostr_pk)` under `molt-seat-proof-v2`, hex.
    pub seat_proof: String,
    /// The rejoiner's NEW transport anchor (N4b §8.3). The founding anchor is
    /// ticket-salted and cannot be re-derived once the ticket is gone, so a
    /// recovered seat brings a fresh key — carried here, bound by the seat
    /// proof, and made authoritative by riding the threshold-signed
    /// `Restored` block. Empty on the loopback path, which has no transport
    /// anchor at all.
    #[serde(default)]
    pub new_nostr_pk: String,
    /// The relays the rejoiner declares it reaches (R5) — bound by the seat
    /// proof like `new_nostr_pk`, gated at the coordinator (a declaration
    /// sharing no relay with some member is refused, naming the relay), and
    /// made the seat's ledger entry by riding the `Restored` block (R3b).
    /// Empty = no declaration (pre-R5 requests, loopback).
    #[serde(default)]
    pub relays: Vec<String>,
    /// The rejoiner's own co-signature over the restore-consent bytes
    /// (`molt_core::chain::restore_consent_bytes`) — its automatic approval
    /// of its re-admission, counted as one distinct signer once it rides the
    /// `Restored` block. Empty on pre-consent requests (recovery approval
    /// design, 2026-08-08).
    #[serde(default)]
    pub consent: String,
    /// The member's reply queue, so the coordinator can send the Welcome back.
    #[serde(default)]
    pub reply: Option<ReplyHandover>,
    /// The rejoiner wants the chain anchor before anything is sealed
    /// (`RecoverAnchor` → `RecoverReady` → seal). An older coordinator
    /// ignores it and runs the seal-first order.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anchor_first: bool,
    /// The rejoiner's build version ("" = older than the anchor-first order).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// Unix second this run started (0 = an older rejoiner). Of two runs
    /// on one link the coordinator keeps the later; the rumor is sealed by
    /// the rejoiner's key, so a relay cannot change it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub started: u64,
    /// The rejoiner build's capabilities (not proof-bound). Empty from an
    /// older rejoiner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
}

/// A rejoiner that answers a sealed report's challenge (C.7): its
/// coordinator re-keys only after the answer.
pub const RECOVER_ALIVE_CAP: &str = "molt-recover-alive-v1";

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The id of one rejoin run: its fresh KeyPackage, hashed. Every frame of
/// the run names it, so an answer to another run on the same link (same
/// transport key) is told apart. Bound by the seat proof through the
/// KeyPackage, and derived, never trusted from the wire.
pub fn recover_attempt_id(key_package_hex: &str) -> String {
    use sha2::Digest;
    let mut h = Sha256::new();
    h.update(b"molt-recover-attempt-v1");
    h.update(key_package_hex.as_bytes());
    hex::encode(&h.finalize()[..16])
}

/// One member's seal signature over the final roster table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealSigned {
    /// Which invite this answers (0-based seat index).
    pub seat: u32,
    /// Ed25519 signature over `roster_canonical_bytes`, lowercase hex.
    pub sig: String,
}

/// The founding-ritual wire vocabulary. Founder→member carries the final
/// canonical table to sign; member→founder carries the join request then
/// the seal signature. One tagged enum so a queue can carry either leg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RitualMsg {
    /// member → founder: activate the invite link.
    Join(JoinRequest),
    /// returning member → coordinator: activate a recovery link (prove the seat
    /// with a re-derived-identity signature — recovery_ritual.md §4).
    Recover(RecoverRequest),
    /// founder → member: the proposed constitution to ratify — JSON of the
    /// transport's pre-attestation `SealedRoster` (name, republic id, m/n,
    /// roster, identities, agenda; attestations empty). The member **recomputes**
    /// the canonical table from these fields (so what it signs provably matches
    /// the name + agenda + roster it is shown), checks its own (name, key) is
    /// present, and — on the human's confirm — signs. Signing IS the
    /// ratification (concept §3.3). Opaque here — this layer keeps no core types.
    Seal {
        /// JSON of the pre-attestation sealed roster (the proposal).
        proposal: String,
    },
    /// founder → member: the founder **accepted** this activation — the ticket
    /// verified, the identity + KeyPackage are anchored, the seat is filled. Sent
    /// right after anchoring so the joiner gets immediate feedback ("you're in,
    /// waiting for the deliberation") instead of a silent wait until the charter.
    /// Advisory only: it carries no authority and the joiner still verifies the
    /// eventual `Seal`/`Genesis`.
    JoinAccepted {
        /// Which invite this answers (0-based seat index).
        seat: u32,
    },
    /// founder → member: this activation was REJECTED because the invite's
    /// single-use ticket was already spent by another member (the founder
    /// sent the same link twice by mistake). Sent on the second joiner's
    /// advertised reply queue so they fail fast with the reason instead of
    /// waiting forever; they need their own, unused link. Additive: an older
    /// joiner simply fails to parse it and keeps its (old) silent wait.
    LinkSpent {
        /// Which invite this answers (0-based seat index).
        seat: u32,
        /// WHY, in the founder's words. The founder distinguishes three very
        /// different situations that all end in this frame — a second person
        /// on one link, a retry after the group already formed, and a seat
        /// displaced by its own owner's re-activation — and only the first is
        /// fixed by asking for a fresh link. Additive: an older peer decodes
        /// it as absent and falls back to its old wording.
        #[serde(default)]
        reason: String,
    },
    /// founder → member: this founding is OVER — the founder cancelled, or it
    /// failed on the founder's side. Sent so a member stops waiting instead
    /// of sitting in an unbounded wait forever: before the group is born it
    /// travels as a gift-wrap to each anchored seat, after birth as a 445
    /// group frame.
    ///
    /// **Never authoritative for anything persisted** — it only ends a run.
    /// Additive: an older peer fails to parse it and keeps its old silent
    /// wait, exactly like `LinkSpent`.
    Aborted {
        /// Why, in the founder's words — shown to the member.
        reason: String,
    },
    /// member → founder: the signature over the table.
    Signed(SealSigned),
    /// member → founder: the member explicitly **declined** the proposed
    /// charter (as opposed to silently going away). Lets the founder mark the
    /// seat and decide (cancel + re-mint) instead of waiting forever.
    Declined {
        /// Which invite this answers (0-based seat index).
        seat: u32,
    },
    /// Either direction, after sealing: a node's runtime-mesh handover
    /// announcement, carried as **MLS ciphertext** (hex) over the founding star
    /// (T2 mesh bootstrap). The founder relays members' announcements to the
    /// other members; each node decrypts to the authenticated sender.
    MeshAnnounce {
        /// Hex of the MLS-encrypted `molt_net::mesh::MeshAnnounce`.
        ct: String,
    },
    /// founder → member: the complete sealed roster (JSON of the transport's
    /// `SealedRoster`), sent once every seat has signed, so the member writes
    /// its own genesis. Opaque here — this layer keeps no core types. Carries
    /// the MLS Welcome (hex) alongside it, so the member joins the group and
    /// finishes the ritual already inside it (concept §3.3).
    Genesis {
        /// JSON of the sealed roster (identities + all attestations + the
        /// republic id).
        sealed: String,
        /// The MLS Welcome for this founding (hex of the wire bytes). Empty on
        /// a pre-MLS path.
        #[serde(default)]
        welcome: String,
    },
    /// coordinator → returning member: where the re-admission vote stands
    /// (`recovery_auto_approval.md` §4) — sent after the verified request and
    /// again on every arriving approval, so the waiting rejoiner sees a live
    /// checklist instead of a silent wait. **Display data only**: it carries
    /// no authority (the `Welcome` finishes a rejoin), and an older rejoiner
    /// fails to parse it and keeps its silent wait (additive, like
    /// `LinkSpent`).
    RecoverProgress {
        /// The returning seat this vote is about.
        member: String,
        /// Approvals needed (the republic's threshold m).
        need: u32,
        /// The full roster, in roster order.
        roster: Vec<String>,
        /// Members whose voice is counted (approvals + the consent).
        approved: Vec<String>,
        /// The coordinator's build version ("" = a build before 0.0.18).
        #[serde(default)]
        version: String,
        /// The run this answers (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
        /// The report of the sealed block: nothing can be withdrawn now.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sealed: bool,
        /// C.7: on a sealed report, the nonce the run answers with a
        /// `RecoverAlive` before the re-key; "" = none asked.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        challenge: String,
    },
    /// coordinator → returning member: the recovery request was REFUSED
    /// (`recovery_auto_approval.md` WP6) — sent only to a sender that passed
    /// the ticket + proof-of-possession gates (an unknown ticket stays a
    /// silent drop), so a wrong phrase fails fast instead of looking like a
    /// dead coordinator for 15 minutes. The ticket is NOT spent: the same
    /// link with the right phrase still recovers the seat. Additive: an
    /// older rejoiner fails to parse it and keeps its bounded wait.
    RecoverRefused {
        /// The seat the request claimed.
        member: String,
        /// Why, verbatim from the coordinator's validation ladder.
        reason: String,
        /// The run this answers (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
    },
    /// coordinator -> returning member (anchor-first order): one piece of
    /// the chain anchor, sent before anything is proposed. `event` is the
    /// JSON of one anchor event (a checkpoint part, a whole checkpoint or
    /// the anchor block), opaque here. The rejoiner verifies the whole set
    /// standalone; the frame carries no authority.
    RecoverAnchor {
        /// The returning seat.
        member: String,
        /// Position in the anchor set, 0-based.
        index: u32,
        /// Size of the anchor set.
        total: u32,
        /// JSON of the anchor event.
        event: String,
        /// The run this answers (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
    },
    /// returning member -> coordinator: re-send these anchor pieces.
    RecoverWant {
        /// The returning seat.
        member: String,
        /// The link's ticket (the coordinator's key for the attempt).
        ticket: String,
        /// Indexes not received.
        missing: Vec<u32>,
        /// The run asking (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
    },
    /// returning member -> coordinator: the anchor verified - propose,
    /// seal and re-key now.
    RecoverReady {
        /// The returning seat.
        member: String,
        /// The link's ticket.
        ticket: String,
        /// The run that is ready (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
    },
    /// returning member -> coordinator (C.7): this run is still here,
    /// after its block sealed. The coordinator re-keys only on it, for a
    /// run that declared [`RECOVER_ALIVE_CAP`]. An older coordinator drops
    /// the unknown variant.
    RecoverAlive {
        /// The returning seat.
        member: String,
        /// The link's ticket.
        ticket: String,
        /// The run (`recover_attempt_id`).
        attempt: String,
        /// The sealed report's challenge.
        challenge: String,
        /// The seat's identity signature over the still-here bytes, hex.
        sig: String,
    },
    /// returning member -> coordinator: the rejoin failed or was
    /// cancelled. With an `attempt` it withdraws that run (its open
    /// attempt, or its card while unsealed); without one (an older
    /// rejoiner, after the re-admission) it is only logged. An older
    /// coordinator drops the unknown variant.
    RecoverFailed {
        /// The seat that failed to come back.
        member: String,
        /// Why, as the rejoiner saw it.
        reason: String,
        /// The rejoiner's build version.
        #[serde(default)]
        version: String,
        /// The run withdrawn (`recover_attempt_id`); "" from an older
        /// build.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        attempt: String,
    },
    /// coordinator → returning member: the MLS **Welcome** that re-admits a
    /// recovered seat (`recovery_ritual.md` §4 ❺–❻), sent on the rejoiner's reply
    /// queue once the `Membership{Restored}` block commits and the coordinator
    /// re-keys the group. It also carries the **persistent chain** (genesis →
    /// head) so the rejoiner catches its whole state up over this same recovery
    /// channel (recovery option A) — verified from block 0, no live mesh needed.
    Welcome {
        /// The MLS Welcome for the re-key (hex of the wire bytes).
        welcome: String,
        /// The full persistent chain as JSON of `Vec<ChainBlock>` — the
        /// coordinator's `chain.state`, for the rejoiner to verify + materialize.
        /// Opaque here (this layer keeps no core types). Empty on a chain-less
        /// republic.
        #[serde(default)]
        chain: String,
    },
    /// member → founder: the member confirmed its recovery-phrase BACKUP
    /// (`seed_backup_confirmation.md` ❻½) — an Ed25519 signature (hex)
    /// over the backup-attestation bytes of the RATIFIED table, verified
    /// against the seat's anchored identity key. The founder finalizes
    /// only at n-of-n confirmations. Additive: an older founder fails to
    /// parse it (a mixed-version founding is accepted-incompatible per
    /// the design doc) — like `LinkSpent`/`Aborted`.
    BackupConfirmed {
        /// Which invite this answers (0-based seat index).
        seat: u32,
        /// Signature hex over the attestation bytes.
        sig: String,
    },
    /// seat -> seat, outside the group: one part of an evidence bundle
    /// (`chain_rescue_plan.md` §5a). Opaque here; the receiver reassembles
    /// by `offer` and verifies every block against the roster.
    EvidencePart {
        /// The republic the blocks belong to.
        republic_id: String,
        /// sha256 (hex) of the whole payload.
        offer: String,
        /// Position, 0-based.
        index: u32,
        /// Parts in the payload.
        total: u32,
        /// This part of the payload.
        data: String,
    },
    /// seat -> seat: re-send these parts of an offer.
    EvidenceWant {
        /// The republic.
        republic_id: String,
        /// The offer asked about.
        offer: String,
        /// Indexes not received.
        missing: Vec<u32>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An older coordinator's progress frame has no version: it decodes,
    /// and reads as empty.
    #[test]
    fn a_progress_frame_without_version_decodes() {
        let old = r#"{"kind":"recover_progress","member":"petra","need":2,"roster":["petra"],"approved":[]}"#;
        let msg: RitualMsg = serde_json::from_str(old).expect("old frame");
        assert!(matches!(msg, RitualMsg::RecoverProgress { version, .. } if version.is_empty()));
    }

    /// B4 byte pins: the anchor-first vocabulary on the wire.
    #[test]
    fn the_anchor_first_frames_have_a_pinned_shape() {
        let ready = RitualMsg::RecoverReady { member: "petra".into(), ticket: "ab".into(), attempt: String::new() };
        assert_eq!(
            serde_json::to_string(&ready).expect("json"),
            r#"{"kind":"recover_ready","member":"petra","ticket":"ab"}"#
        );
        let want =
            RitualMsg::RecoverWant { member: "petra".into(), ticket: "ab".into(), missing: vec![1, 3], attempt: String::new() };
        assert_eq!(
            serde_json::to_string(&want).expect("json"),
            r#"{"kind":"recover_want","member":"petra","ticket":"ab","missing":[1,3]}"#
        );
        let part =
            RitualMsg::RecoverAnchor { member: "petra".into(), index: 0, total: 2, event: "{}".into(), attempt: String::new() };
        assert_eq!(
            serde_json::to_string(&part).expect("json"),
            r#"{"kind":"recover_anchor","member":"petra","index":0,"total":2,"event":"{}"}"#
        );
    }

    fn request(anchor_first: bool, version: &str) -> RecoverRequest {
        RecoverRequest {
            member: "petra".into(),
            identity_pk: "aa".into(),
            key_package: "bb".into(),
            ticket: "cc".into(),
            seat_proof: "dd".into(),
            new_nostr_pk: String::new(),
            relays: Vec::new(),
            consent: String::new(),
            reply: None,
            anchor_first,
            version: version.into(),
            started: 0,
            caps: Vec::new(),
        }
    }

    /// The new request fields are additive: absent when unset (the old
    /// shape byte for byte), present and named when set, and an old frame
    /// decodes as the seal-first order.
    #[test]
    fn the_request_fields_are_additive() {
        let old = r#"{"kind":"recover","member":"petra","identity_pk":"aa","key_package":"bb","ticket":"cc","seat_proof":"dd","new_nostr_pk":"","relays":[],"consent":"","reply":null}"#;
        assert_eq!(serde_json::to_string(&RitualMsg::Recover(request(false, ""))).expect("json"), old);
        let new = serde_json::to_string(&RitualMsg::Recover(request(true, "0.0.21"))).expect("json");
        assert!(new.ends_with(r#""reply":null,"anchor_first":true,"version":"0.0.21"}"#), "{new}");
        let parsed: RitualMsg = serde_json::from_str(old).expect("old frame");
        assert!(matches!(parsed, RitualMsg::Recover(r) if !r.anchor_first && r.version.is_empty()));
    }

    /// Review R1/R3: every frame of a run names it. The fields are absent
    /// when empty (the B4 pins above hold) and named when set.
    #[test]
    fn the_attempt_binding_is_additive() {
        let refused = RitualMsg::RecoverRefused { member: "petra".into(), reason: "x".into(), attempt: "a1".into() };
        assert_eq!(
            serde_json::to_string(&refused).expect("json"),
            r#"{"kind":"recover_refused","member":"petra","reason":"x","attempt":"a1"}"#
        );
        let bare = RitualMsg::RecoverRefused { member: "petra".into(), reason: "x".into(), attempt: String::new() };
        assert_eq!(
            serde_json::to_string(&bare).expect("json"),
            r#"{"kind":"recover_refused","member":"petra","reason":"x"}"#
        );
        let failed = RitualMsg::RecoverFailed {
            member: "petra".into(),
            reason: "cancelled".into(),
            version: "0.0.21".into(),
            attempt: "a1".into(),
        };
        assert_eq!(
            serde_json::to_string(&failed).expect("json"),
            r#"{"kind":"recover_failed","member":"petra","reason":"cancelled","version":"0.0.21","attempt":"a1"}"#
        );
        let progress = RitualMsg::RecoverProgress {
            member: "petra".into(),
            need: 2,
            roster: vec!["petra".into()],
            approved: Vec::new(),
            version: "0.0.21".into(),
            attempt: "a1".into(),
            sealed: true,
            challenge: String::new(),
        };
        assert!(
            serde_json::to_string(&progress).expect("json").ends_with(r#""version":"0.0.21","attempt":"a1","sealed":true}"#)
        );
        let mut r = request(true, "0.0.21");
        r.started = 1_700_000_000;
        let json = serde_json::to_string(&RitualMsg::Recover(r)).expect("json");
        assert!(json.ends_with(r#""version":"0.0.21","started":1700000000}"#), "{json}");
        // derived from the KeyPackage: two runs differ, one run is stable
        assert_eq!(recover_attempt_id("bb"), recover_attempt_id("bb"));
        assert_ne!(recover_attempt_id("bb"), recover_attempt_id("bc"));
        assert_eq!(recover_attempt_id("bb").len(), 32);
    }

    /// C.7 byte pins: the sealed report's challenge and the still-here
    /// answer; a report without a challenge keeps its old bytes.
    #[test]
    fn the_still_here_frames_have_a_pinned_shape() {
        let progress = RitualMsg::RecoverProgress {
            member: "petra".into(),
            need: 2,
            roster: vec!["petra".into()],
            approved: Vec::new(),
            version: "0.1.6".into(),
            attempt: "a1".into(),
            sealed: true,
            challenge: "c0".into(),
        };
        assert!(serde_json::to_string(&progress).expect("json").ends_with(r#""sealed":true,"challenge":"c0"}"#));
        let old = r#"{"kind":"recover_progress","member":"petra","need":2,"roster":[],"approved":[],"sealed":true}"#;
        let msg: RitualMsg = serde_json::from_str(old).expect("old frame");
        assert!(matches!(msg, RitualMsg::RecoverProgress { challenge, .. } if challenge.is_empty()));
        let alive = RitualMsg::RecoverAlive {
            member: "petra".into(),
            ticket: "ab".into(),
            attempt: "a1".into(),
            challenge: "c0".into(),
            sig: "5f".into(),
        };
        assert_eq!(
            serde_json::to_string(&alive).expect("json"),
            r#"{"kind":"recover_alive","member":"petra","ticket":"ab","attempt":"a1","challenge":"c0","sig":"5f"}"#
        );
        assert_eq!(RECOVER_ALIVE_CAP, "molt-recover-alive-v1");
    }

    /// An older build reads the attempt-bound refusal, failure and request
    /// as before (unknown fields ignored).
    #[test]
    fn an_older_parser_reads_the_attempt_bound_frames() {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum B4Msg {
            RecoverRefused { member: String, reason: String },
            RecoverFailed { member: String, reason: String },
        }
        let refused = RitualMsg::RecoverRefused { member: "petra".into(), reason: "x".into(), attempt: "a1".into() };
        let json = serde_json::to_string(&refused).expect("json");
        assert!(matches!(serde_json::from_str::<B4Msg>(&json), Ok(B4Msg::RecoverRefused { member, reason }) if member == "petra" && reason == "x"));
        let failed = RitualMsg::RecoverFailed {
            member: "petra".into(),
            reason: "cancelled".into(),
            version: String::new(),
            attempt: "a1".into(),
        };
        let json = serde_json::to_string(&failed).expect("json");
        assert!(matches!(serde_json::from_str::<B4Msg>(&json), Ok(B4Msg::RecoverFailed { member, reason }) if member == "petra" && reason == "cancelled"));
        let mut r = request(true, "0.0.21");
        r.started = 5;
        let json = serde_json::to_string(&RitualMsg::Recover(r)).expect("json");
        assert!(matches!(serde_json::from_str::<OlderRitualMsg>(&json), Ok(OlderRitualMsg::Recover(r)) if r.member == "petra"));
    }

    /// What an older build parses with: its `RitualMsg` lacks the new
    /// variants and its request lacks the new fields.
    #[derive(Debug, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum OlderRitualMsg {
        Recover(OlderRecoverRequest),
        #[allow(dead_code)]
        RecoverRefused { member: String, reason: String },
    }

    #[derive(Debug, Deserialize)]
    struct OlderRecoverRequest {
        member: String,
    }

    /// An older parser reads a new request (unknown fields ignored) and
    /// fails cleanly on the new variants - the inbox skips such a wrap.
    #[test]
    fn an_older_parser_drops_the_new_frames() {
        let new = serde_json::to_string(&RitualMsg::Recover(request(true, "0.0.21"))).expect("json");
        let old: OlderRitualMsg = serde_json::from_str(&new).expect("an old build reads the request");
        assert!(matches!(old, OlderRitualMsg::Recover(r) if r.member == "petra"));
        for msg in [
            RitualMsg::RecoverReady { member: "petra".into(), ticket: "ab".into(), attempt: "a1".into() },
            RitualMsg::RecoverWant { member: "petra".into(), ticket: "ab".into(), missing: vec![0], attempt: "a1".into() },
            RitualMsg::RecoverAnchor { member: "petra".into(), index: 0, total: 1, event: "{}".into(), attempt: "a1".into() },
            RitualMsg::EvidencePart { republic_id: "r".into(), offer: "ab".into(), index: 0, total: 1, data: "x".into() },
            RitualMsg::EvidenceWant { republic_id: "r".into(), offer: "ab".into(), missing: vec![0] },
        ] {
            let json = serde_json::to_string(&msg).expect("json");
            assert!(serde_json::from_str::<OlderRitualMsg>(&json).is_err(), "{json}");
        }
    }

    #[test]
    fn the_evidence_frames_have_a_pinned_shape() {
        let part = RitualMsg::EvidencePart { republic_id: "r".into(), offer: "ab".into(), index: 1, total: 2, data: "x".into() };
        assert_eq!(
            serde_json::to_string(&part).expect("json"),
            r#"{"kind":"evidence_part","republic_id":"r","offer":"ab","index":1,"total":2,"data":"x"}"#
        );
        let want = RitualMsg::EvidenceWant { republic_id: "r".into(), offer: "ab".into(), missing: vec![0] };
        assert_eq!(
            serde_json::to_string(&want).expect("json"),
            r#"{"kind":"evidence_want","republic_id":"r","offer":"ab","missing":[0]}"#
        );
    }

    // ---- invite handover v2 (N4a step 3, nostr_n4_plan.md §3) -------------

    /// bech32-encode an arbitrary x coordinate — `PublicKey::from_hex` does
    /// no curve validation (the N1 lesson), which is exactly what lets the
    /// test mint an npub for a non-point.
    fn nostr_bech32_for_test(hex_x: &str) -> String {
        use nostr::nips::nip19::ToBech32;
        nostr::PublicKey::from_hex(hex_x)
            .expect("from_hex is unvalidated")
            .to_bech32()
            .expect("bech32")
    }

    fn replace_npub(wire: &str, npub: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(wire).expect("json");
        v["npub"] = serde_json::Value::String(npub.to_string());
        serde_json::to_string(&v).expect("json")
    }

    fn handover() -> InviteHandoverV2 {
        InviteHandoverV2 {
            seat: 2,
            ticket: "ab".repeat(32),
            // a REAL x-only key — the decode side validates the curve point
            npub: nostr::Keys::generate().public_key().to_hex(),
            relays: vec!["wss://relay.example".to_string()],
        }
    }

    /// KEYSTONE — the v2 handover round-trips through one URL-safe hex
    /// segment; the npub travels as bech32 (the link/UI form, concept §3)
    /// and comes back as the canonical hex anchor.
    #[test]
    fn the_v2_handover_round_trips_with_a_bech32_npub_on_the_wire() {
        let h = handover();
        let blob = h.encode().expect("encode");
        assert!(
            blob.chars().all(|c| c.is_ascii_hexdigit()),
            "one URL-safe hex segment: {blob}"
        );
        let wire = String::from_utf8(hex::decode(&blob).expect("hex")).expect("utf8");
        assert!(wire.contains("npub1"), "bech32 in the link form: {wire}");
        assert!(!wire.contains(&h.npub), "never raw hex on the wire form");
        assert_eq!(InviteHandoverV2::decode(&blob).expect("decode"), h);
    }

    /// KEYSTONE — a v1 (queue-shaped) handover blob is refused with an
    /// error naming the older build; strict rejections for every malformed
    /// field: bad version, bad ticket shape, invalid npub (not a curve
    /// point), no relays, too many relays, an oversized/unnormalizable
    /// relay URL.
    #[test]
    fn the_v2_handover_decode_is_fail_closed() {
        // a genuine v1 blob: hex("server\nqueue\nwrap\nseat")
        let v1 = hex::encode("smp://x\naa\nbb\n2");
        let err = InviteHandoverV2::decode(&v1).expect_err("v1 must refuse");
        assert!(
            err.to_string().contains("older build"),
            "the v1 rejection names the reason: {err}"
        );

        let cases: Vec<(&str, String)> = vec![
            ("wrong version", {
                let mut w = handover().wire().expect("wire");
                w = w.replace("\"v\":2", "\"v\":3");
                w
            }),
            ("short ticket", {
                let mut h = handover();
                h.ticket = "abcd".to_string();
                h.wire().expect("wire")
            }),
            ("uppercase ticket", {
                let mut h = handover();
                h.ticket = "AB".repeat(32);
                h.wire().expect("wire")
            }),
            ("npub that is not a point", {
                // x = p-1 is not on the curve for even y in general; use an
                // obviously-invalid all-ff x
                let w = handover().wire().expect("wire");
                let bad = nostr_bech32_for_test(&"ff".repeat(32));
                replace_npub(&w, &bad)
            }),
            ("no relays", {
                let mut h = handover();
                h.relays.clear();
                h.wire().expect("wire")
            }),
            ("too many relays", {
                let mut h = handover();
                h.relays = (0..9).map(|i| format!("wss://r{i}.example")).collect();
                h.wire().expect("wire")
            }),
            ("unnormalizable relay", {
                let mut h = handover();
                h.relays = vec!["https://not-a-ws.example".to_string()];
                h.wire().expect("wire")
            }),
        ];
        for (what, wire) in cases {
            let blob = hex::encode(&wire);
            assert!(
                InviteHandoverV2::decode(&blob).is_err(),
                "{what} must refuse: {wire}"
            );
        }
    }

    /// The npub in a decoded handover is CANONICAL: bech32 for a valid
    /// x-only key decodes to the same lowercase-hex form
    /// `canonical_nostr_pk` mints — one key, one spelling, roster-wide.
    #[test]
    fn a_decoded_npub_is_the_canonical_anchor_form() {
        let h = handover();
        let blob = h.encode().expect("encode");
        let back = InviteHandoverV2::decode(&blob).expect("decode");
        assert_eq!(
            back.npub,
            crate::nostr::canonical_nostr_pk(&h.npub).expect("canonical"),
            "decode yields the canonical hex anchor"
        );
    }

    #[test]
    fn a_recover_request_round_trips_tagged() {
        let msg = RitualMsg::Recover(RecoverRequest {
            member: "walter".to_string(),
            identity_pk: "aa".to_string(),
            key_package: "bb".to_string(),
            ticket: "cc".to_string(),
            seat_proof: "dd".to_string(),
            new_nostr_pk: String::new(),
            relays: Vec::new(),
            consent: String::new(),
            reply: Some(ReplyHandover {
                server: "smp://f@h".to_string(),
                queue_id: "ee".to_string(),
                wrap: "ff".to_string(),
            }),
            anchor_first: false,
            version: String::new(),
            started: 0,
            caps: Vec::new(),
        });
        let json = serde_json::to_string(&msg).expect("serialize");
        assert!(json.contains("\"kind\":\"recover\""), "tagged as recover: {json}");
        assert_eq!(
            serde_json::from_str::<RitualMsg>(&json).expect("deserialize"),
            msg
        );
    }

    /// N1 PIN — invite MAC v2 binds the third anchor with an explicit
    /// version byte: `HMAC-SHA256(KDF(ticket), 0x02 ‖ name ‖ 0 ‖ identity_pk
    /// ‖ 0 ‖ nostr_pk)`. Fixture computed INDEPENDENTLY (python hmac). The
    /// legacy v1 formula (no version byte, no nostr anchor) must NOT verify —
    /// a v1 link cannot be replayed into a v2 seat.
    #[test]
    fn join_mac_v2_binds_the_nostr_anchor_and_rejects_v1() {
        let idpk = "aa".repeat(32);
        let npk = "cc".repeat(32);
        let mac = join_mac("deadbeef", "ada", &idpk, &npk);
        assert_eq!(
            mac, "bf2327b8aa78c7aabd037cd5dba20b5411f95acdd304f4c8f1a37ab59ddebc30",
            "independently computed v2 fixture"
        );
        assert!(verify_join_mac("deadbeef", "ada", &idpk, &npk, &mac));
        // the wire form is EXACTLY lowercase hex: a re-encoded spelling of
        // the same value is refused (pins the strictness across the
        // verify_slice refactor), as is anything not 64 hex chars
        assert!(!verify_join_mac("deadbeef", "ada", &idpk, &npk, &mac.to_uppercase()));
        assert!(!verify_join_mac("deadbeef", "ada", &idpk, &npk, &mac[..62]));
        assert!(!verify_join_mac("deadbeef", "ada", &idpk, &npk, "zz"));
        // every bound field matters — the nostr anchor included
        assert!(!verify_join_mac("deadbeef", "ada", &idpk, &"ee".repeat(32), &mac));
        assert!(!verify_join_mac("deadbeef", "eva", &idpk, &npk, &mac));
        assert!(!verify_join_mac("beefdead", "ada", &idpk, &npk, &mac));
        // the v1-formula MAC over the same ticket/name/identity_pk (computed
        // with the pre-N1 layout) is rejected
        assert!(!verify_join_mac(
            "deadbeef",
            "ada",
            &idpk,
            &npk,
            "19426eda32c712fc7e1b5d8ee2409ba80168aeb5bd09133298237c2f094e64a1"
        ));
    }

    #[test]
    fn tickets_are_fresh_and_hex() {
        let a = mint_ticket().expect("mint");
        assert_eq!(a.len(), TICKET_LEN * 2);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, mint_ticket().expect("mint2"));
    }

    #[test]
    fn ritual_msg_roundtrips_each_leg() {
        for msg in [
            RitualMsg::Join(JoinRequest {
                seat: 2,
                name: "juno".into(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "ee".repeat(32),
                mac: "bb".repeat(32),
                reply: None,
                key_package: "cc".repeat(20),
                relays: Vec::new(),
                vault_pk: String::new(),
                caps: Vec::new(),
            }),
            RitualMsg::Seal {
                proposal: "{\"name\":\"Guild\"}".into(),
            },
            RitualMsg::Signed(SealSigned {
                seat: 2,
                sig: "dd".repeat(64),
            }),
        ] {
            let wire = serde_json::to_vec(&msg).expect("encode");
            let back: RitualMsg = serde_json::from_slice(&wire).expect("decode");
            assert_eq!(back, msg);
        }
    }

    #[test]
    fn mac_binds_ticket_name_and_key() {
        let t = mint_ticket().expect("mint");
        let mac = join_mac(&t, "petra", "aa", "cc");
        assert!(verify_join_mac(&t, "petra", "aa", "cc", &mac));
        // wrong ticket, name or key all fail
        assert!(!verify_join_mac(&mint_ticket().expect("m"), "petra", "aa", "cc", &mac));
        assert!(!verify_join_mac(&t, "walter", "aa", "cc", &mac));
        assert!(!verify_join_mac(&t, "petra", "bb", "cc", &mac));
        // no boundary confusion between name and pk, or pk and nostr pk
        assert_ne!(join_mac(&t, "petraa", "a", "cc"), join_mac(&t, "petra", "aa", "cc"));
        assert_ne!(join_mac(&t, "petra", "aac", "c"), join_mac(&t, "petra", "aa", "cc"));
        // garbage / wrong-length mac is rejected, never panics
        assert!(!verify_join_mac(&t, "petra", "aa", "cc", "deadbeef"));
        assert!(!verify_join_mac(&t, "petra", "aa", "cc", ""));
    }
}
