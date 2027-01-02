// SPDX-License-Identifier: GPL-3.0-or-later

//! The gated surfaces: propose → threshold approvals → apply.
//!
//! Two honest paths, no simulation: a **chain-governed** republic (every
//! ritual-founded workspace) runs real signed m-of-n threshold governance
//! over the mesh (`chain.rs`); every other context (the solo boot group,
//! legacy pre-chain workspaces, session-only tests) runs the
//! **single-operator** path — this node records at most its OWN approval,
//! and a proposal applies only when that one real vote meets the
//! threshold (the honest 1-of-1 case). Counting repeated local approvals
//! as invented peers — the pre-chain simulation — is gone: a repeat is
//! refused with [`MoltError::AlreadyApproved`].

use std::collections::HashMap;

use molt_core::{
    ChannelInfo, ChannelRef, Event, MemberView, MemberVote, MoltError, ProposalId,
    ProposalRecord, ProposalState, ProposalView, Reply, StatusView, Surface, SurfaceSnapshot,
    SurfaceStat, UploadView, VoteState, WorkspaceEvent,
};
use serde_json::Value;

use crate::consulate::thread::{hold, Hold};
use crate::wiki_index;
use crate::State;

/// Approvals and declines share this many unknown card ids.
pub(crate) const PARKED_DECLINE_IDS_MAX: usize = 1024;

/// Per-member ceiling on parked stance ids: a single member wedging the
/// park with invented ids must not evict or block the other members'
/// honest out-of-order voices (the frames are acked at the accept point,
/// so a shed voice would be gone for good — review 2026-08-09).
pub(crate) const PARKED_DECLINES_PER_MEMBER_MAX: usize = 64;

/// Distinct waiting payloads for one member on one card, including a legacy id-only vote.
const DECLINE_VARIANTS: usize = 4;

/// A full park gives up what waited here longer than this, by this seat's
/// clock and never the voter's stamp. The voter serves its decline of an
/// open card again.
pub(crate) const PARKED_DECLINE_MAX_SECS: u64 = 7 * 86_400;

#[derive(Debug, Clone, Copy)]
pub(crate) struct EarlyApproval {
    mark: (u64, u64),
    since: u64,
}

/// A decline whose card is not known yet.
#[derive(Debug, Clone)]
pub(crate) struct ParkedDecline {
    pub(crate) member: molt_core::MemberId,
    pub(crate) ts: u64,
    /// The wire seq (0 = this seat's own).
    pub(crate) seq: u64,
    /// The payload hash it names.
    pub(crate) hash: String,
    /// When this seat parked it.
    pub(crate) since: u64,
}

/// How far beyond the highest known proposal id a decline may point and
/// still park: a real decline references an id some proposer minted and
/// gossiped, so anything far past `next_id` is garbage — and bounding it
/// keeps a hostile id (u64::MAX) from poisoning the mint counter.
pub(crate) const PARKED_DECLINE_ID_WINDOW: u64 = 1024;
/// How many refused id collisions a holder remembers (A1 guard) - a
/// display list, bounded like every other ephemeral register.
pub(crate) const ID_COLLISIONS_MAX: usize = 64;

/// What registering a decline did. The wire ingest emits from this; the log
/// applier ignores it (replay must not ring frontends).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclineOutcome {
    /// A fresh voice against; the proposal stays open.
    Voice,
    /// A fresh voice, and it tipped the proposal terminal.
    Rejected,
    /// Nothing new (duplicate voice, or the proposal is already terminal).
    Known,
    /// A peer's standing voice against, served again with a newer stamp.
    Restated,
    /// The proposal is unknown here — the voice parked for its arrival.
    Parked,
}

/// What a park drain registered (D4): each drained voice by name, so the
/// LIVE wire arm can emit one `Event::Declined` per member (the applier
/// callers discard — replay must not ring frontends), plus whether the
/// drain tipped the card terminal.
pub(crate) struct ParkDrain {
    /// The members whose parked voices registered, in park order.
    pub(crate) voices: Vec<molt_core::MemberId>,
    /// The drain turned the card Rejected.
    pub(crate) rejected: bool,
}

/// What one withdraw registration did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WithdrawOutcome {
    /// The card turned terminal (withdrawn).
    Withdrawn,
    /// The proposal is unknown here — the verdict parked.
    Parked,
    /// Duplicate, terminal already, or not the proposer — nothing changed.
    Ignored,
}

/// The republic's EFFECTIVE display state: the ratified genesis folded
/// with the applied Organization ops (last write wins per op). This is
/// what every reader shows — the genesis itself stays immutable history,
/// it is only the fold's floor. Display/read state, never consensus input.
pub(crate) struct OrgEffective {
    /// Last applied `set_name`, founding name until one applies.
    pub name: String,
    /// Last applied `set_charter`, founding agenda until one applies.
    pub agenda: String,
    /// Last applied `set_chat_retention` in days (default 7): the "delete
    /// chat after" window the read contract filters on.
    pub retention_days: u64,
    /// Last applied `set_thread_retention` in days (default 7): a topic
    /// thread ends this long after its last activity
    /// (`docs_archive/chat/chat_threads_lifecycle.md` D6).
    pub thread_retention_days: u64,
    /// Last applied `set_image` reference, cleared by `remove_image`.
    pub image: String,
    /// The effective governed pool (R6), space-joined for display — the
    /// ratified founding pool until a `set_relays` edit applies.
    pub relays: String,
    /// The effective feature set (`charter_features.md`), space-joined for
    /// display — the ratified founding selection unioned with every applied
    /// `set_features` edit (enable-only by fold).
    pub features: String,
}

/// Parse a retention window ("14 days" or a bare "14") into days.
/// `None` when unparseable or outside 1..=365 — callers refuse, never guess.
pub(crate) fn parse_retention_days(value: &str) -> Option<u64> {
    let days: u64 = value.split_whitespace().next()?.parse().ok()?;
    (1..=365).contains(&days).then_some(days)
}

/// **What a proposal may cost on the wire — derived, never chosen.**
///
/// An applied proposal travels as a `Committed` block inside ONE kind-445
/// frame, and `RelayRuntime::publish` refuses an over-budget frame *locally
/// and deterministically*, before any relay is contacted. The outbox then
/// holds its cursor at that envelope on purpose — nothing recovers a skipped
/// one — so a payload that cannot be framed inside the budget wedges
/// everything the node writes after it, across restarts.
///
/// The gate therefore belongs HERE, at propose time, where a human can still
/// pick a smaller image or a shorter charter.
///
/// `DEFAULT_SIZE_BUDGET` rather than a probed pool value on purpose: every
/// member must reach the SAME verdict on the same proposal, and a per-node
/// probe would make one node's proposal another node's silent refusal. A
/// smaller LEARNED relay cap only warns (`relay_cap`, `relay_pool.md` §5.3).
pub(crate) fn transport_plaintext_ceiling() -> usize {
    molt_net::envelope::max_plaintext_for(molt_net::relay_runtime::DEFAULT_SIZE_BUDGET)
}

/// The plaintext an applied `payload` costs, in the WORST case this republic
/// can produce: the highest sequence numbers, and an attestation from every
/// seat. `n` and not the threshold `m` because a block may carry more than
/// `m` signatures, and the seat count is fixed at founding — so this is the
/// honest bound, not a pessimistic one.
pub(crate) fn applied_block_plaintext_len(
    surface: Surface,
    payload: &Value,
    roster: &[molt_core::MemberId],
) -> usize {
    let block = molt_core::ChainBlock {
        height: u64::MAX,
        prev: "f".repeat(64),
        change: molt_core::chain::ChainChange::Applied {
            proposal_id: u64::MAX,
            surface,
            payload: payload.clone(),
        },
        sigs: roster
            .iter()
            .map(|m| molt_core::RosterAttestation {
                member: m.clone(),
                sig: "f".repeat(128),
            })
            .collect(),
    };
    let by = roster.iter().max_by_key(|m| m.len()).cloned().unwrap_or_default();
    let env = molt_core::EventEnvelope {
        seq: u64::MAX,
        prev_seq: u64::MAX,
        ts: u64::MAX,
        by,
        body: WorkspaceEvent::Committed(block),
    };
    // a payload that will not even serialize cannot be published either
    serde_json::to_vec(&env).map_or(usize::MAX, |v| v.len())
}

/// The largest lock frame `payload` rides in under Strict Order Mode, in
/// the worst case: a forced Accept with the change and two evidence
/// signatures, or a promise with the change and one (item 3).
pub(crate) fn lock_frame_plaintext_len(surface: Surface, payload: &Value, roster: &[molt_core::MemberId]) -> usize {
    let change = molt_core::chain::ChainChange::Applied { proposal_id: u64::MAX, surface, payload: payload.clone() };
    let by = roster.iter().max_by_key(|m| m.len()).cloned().unwrap_or_default();
    let ev = molt_core::chain::LockEvidence { member: by.clone(), sig: "f".repeat(128) };
    let len = |body| {
        let env = molt_core::EventEnvelope { seq: u64::MAX, prev_seq: u64::MAX, ts: u64::MAX, by: by.clone(), body };
        serde_json::to_vec(&env).map_or(usize::MAX, |v| v.len())
    };
    let accept = len(WorkspaceEvent::LockAccept {
        height: u64::MAX,
        base: "f".repeat(64),
        round: u64::MAX,
        digest: "f".repeat(64),
        need: u64::MAX,
        id: molt_core::ProposalId(u64::MAX),
        change: Some(change.clone()),
        forced: true,
        evidence: vec![ev.clone(), ev],
    });
    let promise = len(WorkspaceEvent::LockPromise {
        height: u64::MAX,
        base: "f".repeat(64),
        round: u64::MAX,
        leader: by.clone(),
        accepted: Some(molt_core::chain::LockAcceptedValue {
            round: u64::MAX,
            leader: by.clone(),
            digest: "f".repeat(64),
            need: u64::MAX,
            id: u64::MAX,
            change: Some(change),
            sig: "f".repeat(128),
        }),
    });
    accept.max(promise)
}

/// The largest message `payload` rides in on the wire, framing included:
/// the bytes a relay's cap is compared with.
pub(crate) fn proposal_wire_bytes(surface: Surface, payload: &Value, roster: &[molt_core::MemberId], lock: bool) -> u64 {
    let mut plain = applied_block_plaintext_len(surface, payload, roster);
    if lock {
        plain = plain.max(lock_frame_plaintext_len(surface, payload, roster));
    }
    u64::try_from(molt_net::envelope::frame_cost(plain)).unwrap_or(u64::MAX)
}

/// Each open proposal's [`proposal_wire_bytes`], keyed by proposal id,
/// roster size and Strict Order Mode: a status poll must not serialize
/// every open payload again.
#[derive(Default)]
pub(crate) struct WireSizes(std::sync::Mutex<std::collections::HashMap<(u64, usize, bool), u64>>);

impl WireSizes {
    pub(crate) fn get(&self, key: (u64, usize, bool), measure: impl FnOnce() -> u64) -> u64 {
        let Ok(mut m) = self.0.lock() else { return measure() };
        *m.entry(key).or_insert_with(measure)
    }

    pub(crate) fn retain(&self, keep: impl Fn(u64) -> bool) {
        if let Ok(mut m) = self.0.lock() {
            m.retain(|(id, _, _), _| keep(*id));
        }
    }
}

/// [`payload_fits`], and under Strict Order Mode (`lock`, chain state, so
/// every seat agrees) its lock frames fit too.
pub(crate) fn payload_fits_mode(surface: Surface, payload: &Value, roster: &[molt_core::MemberId], lock: bool) -> bool {
    payload_fits(surface, payload, roster) && (!lock || lock_frame_plaintext_len(surface, payload, roster) <= transport_plaintext_ceiling())
}

/// Can this payload ever become a publishable block? The shared verdict —
/// the propose path refuses on it, and the wire guard drops on it.
pub(crate) fn payload_fits(
    surface: Surface,
    payload: &Value,
    roster: &[molt_core::MemberId],
) -> bool {
    applied_block_plaintext_len(surface, payload, roster) <= transport_plaintext_ceiling()
}

/// How many DECODED image bytes still fit beside the rest of `payload` —
/// what the refusal names, so "too large" arrives with the number to aim at.
fn image_headroom(
    surface: Surface,
    payload: &Value,
    roster: &[molt_core::MemberId],
) -> usize {
    let mut bare = payload.clone();
    if let Some(obj) = bare.as_object_mut() {
        obj.insert("bytes_b64".into(), Value::String(String::new()));
    }
    let base = applied_block_plaintext_len(surface, &bare, roster);
    // what is left is base64 capacity: 4 encoded bytes carry 3 decoded ones
    transport_plaintext_ceiling().saturating_sub(base) / 4 * 3
}

/// Default and maximum page size of a wiki listing (§4.3).
const WIKI_PAGE_DEFAULT: u32 = 100;
/// See [`WIKI_PAGE_DEFAULT`].
const WIKI_PAGE_MAX: u32 = 500;
/// The page size a caller's `limit` asks for: 0 is the default, the rest
/// is clamped to the maximum.
/// The offset an opaque page cursor (`r<rev>:<offset>`) names, refused
/// once the wiki moved past the revision it was cut at.
fn page_cursor_offset(cursor: &str, wiki_rev: u64) -> Result<usize, MoltError> {
    let bad = || MoltError::BadPayload("cursor: not one this search gave".to_string());
    let (rev, at) = cursor.strip_prefix('r').and_then(|c| c.split_once(':')).ok_or_else(bad)?;
    let rev: u64 = rev.parse().map_err(|_| bad())?;
    let at: usize = at.parse().map_err(|_| bad())?;
    if rev != wiki_rev {
        return Err(MoltError::BadPayload("cursor: the index moved - search again".to_string()));
    }
    Ok(at)
}

/// A meaning-only hit's snippet: its section's start, at most 160 chars
/// like the word search's.
fn meaning_snippet(section: &str) -> String {
    section.chars().take(160).collect()
}

/// Why a payload with a non-integer number is refused.
pub(crate) const WHOLE_NUMBERS: &str = "whole numbers only";

/// Whether every number in `v` is an integer: only those are certain to
/// read back from disk to the bytes that were signed.
pub(crate) fn whole_numbers(v: &Value) -> bool {
    match v {
        Value::Number(n) => !n.is_f64(),
        Value::Array(a) => a.iter().all(whole_numbers),
        Value::Object(o) => o.values().all(whole_numbers),
        _ => true,
    }
}

/// RRF and cosine scores are small; a ranking, never a percentage.
#[allow(clippy::as_conversions)] // f64 -> f32 has no From; the order is what counts
fn meaning_score(s: f64) -> f32 {
    s as f32
}

fn wiki_page_size(limit: u32) -> usize {
    usize::try_from(match limit {
        0 => WIKI_PAGE_DEFAULT,
        n => n.clamp(1, WIKI_PAGE_MAX),
    })
    .unwrap_or(100)
}
/// The neighbourhood walk's hard cap (§4.5).
const WIKI_NEIGHBOR_CAP: u32 = 500;

/// Refuse a proposal the transport could never carry. Names the ONE thing
/// the human can change — for an image proposal that is the image, for
/// anything else the overshoot.
pub(crate) fn validate_payload_fits(
    surface: Surface,
    payload: &Value,
    roster: &[molt_core::MemberId],
    lock: bool,
) -> Result<(), MoltError> {
    if payload_fits_mode(surface, payload, roster, lock) {
        return Ok(());
    }
    // the image wording belongs to a set_image and nothing else: any payload
    // may happen to carry a `bytes_b64`, and telling its author to shrink an
    // image they never proposed is a message that costs them the fix
    let is_set_image = surface == Surface::Organization
        && matches!(
            payload.get("op").and_then(Value::as_str),
            Some("set_image" | "set_member_image")
        );
    if let Some(bytes) = image_bytes(payload).filter(|_| is_set_image) {
        return Err(MoltError::BadPayload(format!(
            "the image is {} KiB - this republic's relays carry {} KiB",
            bytes.len() / 1024,
            image_headroom(surface, payload, roster) / 1024
        )));
    }
    let framed = applied_block_plaintext_len(surface, payload, roster);
    let framed = if lock { framed.max(lock_frame_plaintext_len(surface, payload, roster)) } else { framed };
    let over = framed.saturating_sub(transport_plaintext_ceiling());
    Err(MoltError::BadPayload(format!(
        "the proposal is {} KiB over what this republic's relays carry",
        over.div_ceil(1024)
    )))
}

/// The logo file extension for a proposed image: taken from the display
/// value's extension (lowercased, alphanumeric, short), "png" otherwise —
/// the fold and the writer must derive the SAME name.
pub(crate) fn logo_ext(value: &str) -> String {
    let ext = value.rsplit('.').next().unwrap_or_default().to_lowercase();
    if !ext.is_empty()
        && ext.len() <= 5
        && ext != value
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        ext
    } else {
        "png".to_string()
    }
}

/// The file-name room the served image budget reserves. A picture proposal
/// also carries its display name, and the budget is quoted BEFORE the name
/// is known — so the probe pays for a long one and the promise stays keepable
/// for any name up to this length. The propose gate remains the authority.
const AVATAR_NAME_ALLOWANCE: usize = 64;

/// Decoded picture bytes a `set_member_image` still fits in a republic of
/// this roster — what [`molt_core::StatusView::image_budget`] serves the
/// frontends as their downscale target (`member_profiles_plan.md` (a)).
/// Conservative by [`AVATAR_NAME_ALLOWANCE`]: what it promises is accepted.
pub(crate) fn member_image_budget(member: &str, roster: &[molt_core::MemberId]) -> usize {
    let probe = serde_json::json!({
        "op": "set_member_image",
        "member": member,
        "value": "x".repeat(AVATAR_NAME_ALLOWANCE),
    });
    image_headroom(Surface::Organization, &probe, roster)
}

/// The member description's character cap (`member_profiles_plan.md` (d)):
/// a table column, not a charter. The payload gate alone would allow tens
/// of thousands of characters.
pub(crate) const DESC_MAX: usize = 500;

/// The dimension ceiling of the decodability sniff — the same 8192² the
/// molt-ui preview decoder enforces, so the engine never accepts an image
/// the GUI could not render.
const IMAGE_MAX_DIM: u32 = 8192;
/// Payload key a fitted picture proposal carries back into the actor: the
/// workspace it was issued in. Removed before anything is recorded.
const FITTED_FOR: &str = "_fitted_for";

/// WP3: can these bytes become a picture on every member's screen? A cheap
/// sniff, never a full decode (decode bombs): `guess_format` reads magic
/// bytes, `into_dimensions` reads only the header, and the dimensions are
/// capped. An SVG (not an `image`-crate format) travels as source text and
/// is sniffed by prefix. Sign-what-you-see runs empty if a voter can only
/// ever get the "cannot decode" toast — so refuse at propose, drop on the
/// wire. (The GUI additionally runs its real preview decoder before
/// proposing — deliberate duplication: the UI really renders, this engine
/// gate is the co-equal contract every frontend and the wire fold share.)
pub(crate) fn image_decodable(bytes: &[u8]) -> Result<(), MoltError> {
    image_dimensions(bytes).map(|_| ())
}

/// [`image_decodable`]'s sniff, with the header dimensions it already read
/// handed back — so a caller that also judges the SHAPE (the square rule
/// for a member picture) reads them once, not twice.
pub(crate) fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), MoltError> {
    let refuse = || {
        MoltError::BadPayload(
            "the image cannot be decoded (png/jpeg/webp/gif/bmp)".into(),
        )
    };
    // L1 (decided 2026-08-16): SVG is REFUSED, not structurally vetted —
    // the prefix sniff accepted any <svg/<?xml text with no dimension or
    // nesting check, straight into every member's renderer (a 256 KiB
    // billion-laughs body passed). Already-applied SVG logos keep
    // rendering (the read path never re-validates); this gate is
    // propose/wire-only.
    let head = std::str::from_utf8(&bytes[..bytes.len().min(1024)]).unwrap_or("");
    let trimmed = head.trim_start();
    if trimmed.starts_with("<svg") || trimmed.starts_with("<?xml") {
        return Err(MoltError::BadPayload(
            "svg is not accepted - use a raster image (png/jpeg/webp/gif/bmp)".into(),
        ));
    }
    image::guess_format(bytes).map_err(|_| refuse())?;
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| refuse())?
        .into_dimensions()
        .map_err(|_| refuse())?;
    if w == 0 || h == 0 || w > IMAGE_MAX_DIM || h > IMAGE_MAX_DIM {
        return Err(MoltError::BadPayload(format!(
            "the image is {w}x{h} - the limit is {IMAGE_MAX_DIM}x{IMAGE_MAX_DIM}"
        )));
    }
    Ok((w, h))
}

/// One member's EFFECTIVE profile, folded from the applied log. The
/// description is BORROWED out of the log entry; the image is the reference
/// the frontends render (a materialized file path, or the display value on
/// a session-only open) — never the bytes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct MemberProfile<'a> {
    /// The applied picture's local file path ("" = none).
    pub image: String,
    /// The applied description ("" = none).
    pub desc: &'a str,
}

/// The per-member avatar file name: readable slug plus a stable hash of the
/// exact member name, so two seats whose slugs collide ("Anna B" / "anna-b")
/// still get their own file. A file name, never key material.
///
/// The slug is trimmed to the ASCII that `molt_storage`'s file-name guard
/// accepts. `slugify` keeps every UNICODE alphanumeric and lowercases it,
/// and some lowercase expansions add a combining mark - Turkish dotted I
/// becomes "i\u{307}" - which the guard refuses, so that seat's picture
/// would fail to materialize on every node, forever. A name with no ASCII at
/// all (CJK) keeps just the hash: the slug is readability, the hash is
/// identity.
pub(crate) fn avatar_stem(member: &str) -> String {
    let slug: String = molt_core::slugify(member)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    // sha256, not fnv1a64: the suffix is what keeps two seats apart, and
    // fnv is step-invertible - a member choosing their own handle at join
    // could meet-in-the-middle onto another seat's suffix and, with a
    // colliding slug, capture or destroy that member's picture file.
    let hash = &molt_storage::content_hash(member.as_bytes())[..24];
    match slug.trim_matches('-') {
        "" => hash.to_string(),
        s => format!("{s}-{hash}"),
    }
}

/// `avatar-<stem>.<ext>` — the fold and the writer must derive the SAME
/// name, so both go through here (the org twin is `logo.<ext>`).
pub(crate) fn avatar_file_name(member: &str, value: &str) -> String {
    format!("avatar-{}.{}", avatar_stem(member), logo_ext(value))
}

/// Is this an Organization payload editing ONE member's profile? The three
/// ops that carry a `member` and may only ever be proposed by that member
/// (`member_profiles_plan.md` §2) — the propose gate and the wire drop share
/// this one answer.
pub(crate) fn is_member_profile_op(payload: &Value) -> bool {
    matches!(
        payload.get("op").and_then(Value::as_str),
        Some("set_member_image" | "remove_member_image" | "set_member_desc")
    )
}

/// A member picture must also be SQUARE (`member_profiles_plan.md` (h)):
/// every frontend renders it in a square box, so a non-square one would be
/// cropped differently per client — the contract belongs in the engine, not
/// in one frontend. The org logo keeps taking any shape.
/// A description is a table column, not a charter. ONE rule for both doors:
/// the propose gate and the wire drop call this, so a peer can never post a
/// description the local gate would refuse (`member_profiles_plan.md` §2).
pub(crate) fn member_desc_ok(value: &str) -> Result<(), MoltError> {
    let len = value.trim().chars().count();
    if len > DESC_MAX {
        return Err(MoltError::BadPayload(format!(
            "the description is {len} characters - the limit is {DESC_MAX}"
        )));
    }
    Ok(())
}

pub(crate) fn member_image_ok(bytes: &[u8]) -> Result<(), MoltError> {
    let (w, h) = image_dimensions(bytes)?;
    if w != h {
        return Err(MoltError::BadPayload(format!(
            "the image is {w}x{h} - it must be square"
        )));
    }
    Ok(())
}

/// Decode a `set_image` payload's embedded bytes (`None` when absent,
/// empty or undecodable — the defensive twin of the propose validation).
pub(crate) fn image_bytes(payload: &Value) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let b64 = payload.get("bytes_b64").and_then(Value::as_str)?;
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// The "Ist-Stand / Soll-Stand" display pair of a proposal: what the
/// targeted state is now (the EFFECTIVE org state, for the Organization
/// edit ops) and what the change would make it (the payload's `value`).
/// Display data, never consensus input — "" when unknown.
pub(crate) fn change_summary(eff: &OrgEffective, p: &ProposalRecord) -> (String, String) {
    let proposed = p
        .payload
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if p.surface != Surface::Organization {
        return (String::new(), proposed);
    }
    let op = p.payload.get("op").and_then(Value::as_str).unwrap_or("");
    let current = match op {
        "set_charter" => eff.agenda.clone(),
        "set_name" => eff.name.clone(),
        // L10: a MACHINE value — the unit is rendered per-language by the
        // frontends (the op-placeholder title rule applied to the value)
        "set_chat_retention" => eff.retention_days.to_string(),
        "set_thread_retention" => eff.thread_retention_days.to_string(),
        // the image ops show what they change: the current image reference
        "set_image" | "remove_image" => eff.image.clone(),
        "set_relays" => eff.relays.clone(),
        "set_features" => eff.features.clone(),
        // an op this build doesn't know (ops are free-form wire strings, so
        // an older log may carry one) — tolerated, nothing to show
        _ => String::new(),
    };
    (current, proposed)
}

/// Refuse an Organization edit whose value could never become honest
/// effective state: an applied entry is forever (the log is append-only),
/// so a blank name or an unparseable retention window must not get in.
/// Local proposals only — the wire fold stays defensive on its own.
fn validate_org_payload(surface: Surface, payload: &Value) -> Result<(), MoltError> {
    if surface != Surface::Organization {
        return Ok(());
    }
    let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
    let value = payload.get("value").and_then(Value::as_str).unwrap_or("");
    match op {
        "set_name" if value.trim().is_empty() => Err(MoltError::BadPayload(
            "the republic needs a non-empty name".into(),
        )),
        "set_chat_retention" | "set_thread_retention" if parse_retention_days(value).is_none() => {
            Err(MoltError::BadPayload(
                "the retention window must be 1..=365 days (e.g. \"14 days\")".into(),
            ))
        }
        // an image proposal must carry the actual bytes (sign-what-you-see:
        // members vote on the image, not on a path only the proposer has).
        // Its SIZE is judged by `validate_payload_fits`, against the
        // transport budget — there is no second, independently chosen cap.
        "set_image" => match image_bytes(payload) {
            None => Err(MoltError::BadPayload(
                "a set_image proposal must embed the image (base64 `bytes_b64`)".into(),
            )),
            // WP3: the bytes must also decode as a picture
            Some(bytes) => image_decodable(&bytes),
        },
        // the same rule for a member picture, plus the square shape. The
        // seat this names is checked in `cmd_propose` (it needs the roster).
        "set_member_image" => match image_bytes(payload) {
            None => Err(MoltError::BadPayload(
                "a set_member_image proposal must embed the image (base64 `bytes_b64`)".into(),
            )),
            Some(bytes) => member_image_ok(&bytes),
        },
        // a table column, not a charter — the refusal names the limit; an
        // empty value clears the description
        "set_member_desc" => member_desc_ok(value),
        // a feature edit — space-separated optional-surface keys, every one
        // known (an applied entry is forever; the enable-only gate sits in
        // cmd_propose, the union fold makes it deterministic)
        "set_features" => {
            let tokens: Vec<String> =
                value.split_whitespace().map(str::to_string).collect();
            if tokens.is_empty() {
                return Err(MoltError::BadPayload("nothing to enable".into()));
            }
            // upgrade votes only, never founding keys
            let upgrades = [
                molt_core::chain::VAULT_ROTATION_FEATURE,
                molt_core::chain::CONSULATE_FEATURE,
                molt_core::diplomacy::DIPLOMACY_FEATURE,
                molt_core::chain::CONSULATE_BOTS_FEATURE,
            ];
            let tokens: Vec<_> = tokens.into_iter().filter(|k| !upgrades.contains(&k.as_str())).collect();
            molt_core::canonical_features(&tokens)
                .map(|_| ())
                .map_err(MoltError::BadPayload)
        }
        // R6: a pool edit — space-separated relay URLs, each one canonical
        // (an applied entry is forever)
        "set_relays" => {
            let tokens: Vec<&str> = value.split_whitespace().collect();
            if tokens.is_empty() {
                return Err(MoltError::BadPayload("the pool needs at least one relay".into()));
            }
            for t in tokens {
                molt_core::relay::normalize_relay_url(t)
                    .map_err(|e| MoltError::BadPayload(format!("{t}: {e}")))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl State {
    /// Mint the next proposal id for THIS seat. The id space is interleaved
    /// by roster position - seat k of n mints only ids ≡ k+1 (mod n) - so
    /// two seats minting inside one propagation window can never collide
    /// (A1, mcp_agent_friction_fixes.md: a local counter alone lost two
    /// proposals in one evening). `next_id` stays the lower bound every
    /// ingest bumps; the mint rounds it up into the seat's class. Outside a
    /// replica (the demo/solo path) the class is everything, as before.
    pub(crate) fn mint_proposal_id(&mut self) -> u64 {
        let (n, k) = self.seat_stride();
        let floor = self.next_id.max(1);
        let want = (k + 1) % n;
        let id = floor + (want + n - floor % n) % n;
        self.next_id = id.saturating_add(1);
        id
    }

    /// The seat whose stride `id` falls on (the inverse of
    /// [`Self::mint_proposal_id`]).
    pub(crate) fn minting_seat(&self, id: u64) -> Option<String> {
        let mut roster = self.replica.as_ref()?.roster.clone();
        roster.sort();
        let n = u64::try_from(roster.len()).ok().filter(|n| *n > 0)?;
        let k = usize::try_from((id % n + n - 1) % n).ok()?;
        roster.get(k).cloned()
    }

    /// `(n, k)`: roster size and this seat's position in the SORTED roster -
    /// deterministic on every node whatever order the Vec arrived in.
    fn seat_stride(&self) -> (u64, u64) {
        let Some(r) = self.replica.as_ref() else {
            return (1, 0);
        };
        let mut roster = r.roster.clone();
        roster.sort();
        let n = u64::try_from(roster.len()).unwrap_or(1).max(1);
        let k = roster
            .iter()
            .position(|m| *m == r.member)
            .and_then(|k| u64::try_from(k).ok())
            .unwrap_or(0);
        (n, k)
    }

    pub(crate) fn cmd_propose(
        &mut self,
        surface: Surface,
        mut payload: Value,
    ) -> Result<Reply, MoltError> {
        // plan 1.3.7: deposits and grants come only from the vault commands
        if surface == Surface::Vault && self.is_vault_prepared() {
            self.require_vault()?;
            if payload.get("op").and_then(Value::as_str) == Some("freeze") {
                return self.propose_vault_freeze(payload);
            }
            return Err(MoltError::Vault(molt_core::vault::VaultRefusal::UseVaultSeal));
        }
        // the purse's votes come only from its commands (W4)
        if surface == Surface::Wallet {
            return Err(MoltError::Wallet(molt_core::wallet::WalletRefusal::UseInit));
        }
        if surface == Surface::Consulate {
            self.require_op(surface, &payload)?;
            return Err(MoltError::Consulate(molt_core::consulate::ConsulateRefusal::UseConsulate));
        }
        if surface == Surface::Diplomacy {
            self.require_op(surface, &payload)?;
            return Err(MoltError::Diplomacy(molt_core::diplomacy::DiplomacyRefusal::UseDiplomacy));
        }
        if let Some(deferred) = self.prepare_image_proposal(surface, &mut payload)? {
            return Ok(deferred);
        }
        self.propose_payload(surface, payload)
    }

    /// A picture proposal names ONE source (`path` on this host, or
    /// `bytes_b64`) and always gets a display name. One that must be read
    /// or downscaled finishes off the actor and re-enters as a plain
    /// `Propose` carrying the fitted bytes; `Some` = deferred that way.
    fn prepare_image_proposal(
        &mut self,
        surface: Surface,
        payload: &mut Value,
    ) -> Result<Option<Reply>, MoltError> {
        let stem = match (surface, payload.get("op").and_then(Value::as_str)) {
            (Surface::Organization, Some("set_image")) => "logo",
            (Surface::Organization, Some("set_member_image")) => "avatar",
            _ => return Ok(None),
        };
        // a fitted proposal re-enters bound to the workspace it was issued
        // in: the fit runs off the actor, and the workspace may have changed
        if let Some(bound) = payload.as_object_mut().and_then(|o| o.remove(FITTED_FOR)) {
            if bound.as_str() != Some(self.session.active_workspace.as_str()) {
                return Err(MoltError::BadPayload(
                    "the workspace changed while the image was prepared - propose again".into(),
                ));
            }
        }
        // removed either way: a host path is never signed
        let path = payload
            .as_object_mut()
            .and_then(|o| o.remove("path"))
            .and_then(|p| p.as_str().map(|p| p.trim().to_string()))
            .filter(|p| !p.is_empty());
        let has_b64 = payload
            .get("bytes_b64")
            .and_then(Value::as_str)
            .is_some_and(|b| !b.is_empty());
        let file = match (path, has_b64) {
            (Some(_), true) => {
                return Err(MoltError::BadPayload(
                    "`path` and `bytes_b64` are alternatives - give one".into(),
                ))
            }
            (None, false) => {
                return Err(MoltError::BadPayload(
                    "the image is missing - give `path` or `bytes_b64`".into(),
                ))
            }
            (Some(p), false) => Some(molt_storage::expand_tilde(&self.host_path(&p)?)),
            (None, true) => None,
        };
        let bytes = if file.is_none() { image_bytes(payload) } else { None };
        let named = payload
            .get("value")
            .and_then(Value::as_str)
            .is_some_and(|v| !v.trim().is_empty());
        if !named {
            let name = match (&file, &bytes) {
                (Some(f), _) => f.file_name().map(|n| n.to_string_lossy().into_owned()),
                (None, Some(b)) => Some(format!("{stem}.{}", crate::image_fit::sniffed_ext(b))),
                (None, None) => None,
            };
            if let Some(name) = name {
                payload["value"] = Value::String(name);
            }
        }
        let roster = self.roster();
        // bytes that fit, or that are no base64 at all, take the plain path
        if file.is_none() && (bytes.is_none() || payload_fits_mode(surface, payload, &roster, self.lock_enabled())) {
            return Ok(None);
        }
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Err(MoltError::Engine("the engine is shutting down".into()));
        };
        let Some(reply) = self.deferred_reply.take() else {
            // no operator to answer later: the plain path refuses the size
            return match file {
                Some(_) => Err(MoltError::Engine("propose: no reply channel".into())),
                None => Ok(None),
            };
        };
        let budget = image_headroom(surface, payload, &roster);
        let mut payload = std::mem::take(payload);
        payload[FITTED_FOR] = Value::String(self.session.active_workspace.clone());
        tokio::spawn(async move {
            let fitted = tokio::task::spawn_blocking(move || {
                use base64::Engine as _;
                let source = match file {
                    Some(f) => crate::image_fit::read_source(&f)?,
                    None => bytes.unwrap_or_default(),
                };
                let out = crate::image_fit::fit_image(&source, budget)?;
                payload["bytes_b64"] =
                    Value::String(base64::engine::general_purpose::STANDARD.encode(out));
                Ok::<_, MoltError>(payload)
            })
            .await;
            let out = match fitted {
                Ok(Ok(payload)) => {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let cmd = molt_core::Command::Propose { surface, payload };
                    match cmd_tx.send(crate::Envelope::internal(cmd, tx)).await {
                        Ok(()) => rx.await.unwrap_or_else(|_| {
                            Err(MoltError::Engine("the engine is shutting down".into()))
                        }),
                        Err(_) => Err(MoltError::Engine("the engine is shutting down".into())),
                    }
                }
                Ok(Err(e)) => Err(e),
                Err(e) => Err(MoltError::Engine(format!("image fit task failed: {e}"))),
            };
            let _ = reply.send(out);
        });
        Ok(Some(Reply::Ack))
    }

    /// The propose path behind [`State::cmd_propose`] and the vault commands.
    pub(crate) fn propose_payload(&mut self, surface: Surface, payload: Value) -> Result<Reply, MoltError> {
        self.propose_checked(surface, payload, false, self.config.self_cosign)
    }

    /// Puts up what the engine drafted for a vote its member has not cast.
    pub(crate) fn propose_unsigned(&mut self, surface: Surface, payload: Value) -> Result<Reply, MoltError> {
        self.propose_checked(surface, payload, false, false)
    }

    /// `schema_checked`: the caller already reported the schema warnings.
    fn propose_checked(
        &mut self,
        surface: Surface,
        mut payload: Value,
        schema_checked: bool,
        cosign: bool,
    ) -> Result<Reply, MoltError> {
        if !surface.is_gated() {
            return Err(MoltError::NotGated(surface));
        }
        if !whole_numbers(&payload) {
            return Err(MoltError::BadPayload(WHOLE_NUMBERS.into()));
        }
        // D7: no governance on a surface the charter has not enabled
        // (Organization itself always passes — set_features rides it);
        // the purse's init is the door that turns `wallet` on (W4)
        if surface == Surface::Wallet {
            if !crate::wallet::purse_op_ok(&payload) {
                return Err(MoltError::Wallet(molt_core::wallet::WalletRefusal::UnknownOp));
            }
            if !crate::wallet::is_init(&payload) {
                self.require_feature(surface)?;
            }
        } else {
            self.require_op(surface, &payload)?;
        }
        if surface == Surface::Consulate {
            if let Some(r) = self.consulate_refusal(&payload).or_else(|| self.ext_sign_blocker(&payload)) {
                return Err(MoltError::Consulate(r));
            }
        }
        if surface == Surface::Diplomacy {
            if let Some(r) = self.diplomacy_refusal(&payload) {
                return Err(MoltError::Diplomacy(r));
            }
        }
        if surface == Surface::Vault {
            self.check_rotation_transition(&payload).map_err(MoltError::BadPayload)?;
            if matches!(payload.get("op").and_then(Value::as_str), Some("rotate" | "abort_rotation")) {
                self.vault_approve_check(&payload)?;
            }
        }
        // set_relays: store the CANONICAL spelling (review 2026-08-09). The
        // parser accepts-and-rewrites ":443", a trailing "/" and uppercase;
        // recording the raw token instead would poison every later
        // exact-string compare (the overlap gate refusing a legal
        // migration, relay_splits phantom splits, the diff card marking one
        // relay as remove+add). A token that does not parse stays as typed —
        // validate_org_payload names it in the refusal.
        if surface == Surface::Organization
            && payload.get("op").and_then(Value::as_str) == Some("set_relays")
        {
            let raw = payload.get("value").and_then(Value::as_str).unwrap_or_default();
            let canon: Result<Vec<String>, ()> = raw
                .split_whitespace()
                .map(|t| molt_core::relay::normalize_relay_url(t).map_err(|_| ()))
                .collect();
            if let Ok(tokens) = canon {
                payload["value"] = Value::String(tokens.join(" "));
            }
        }
        // set_features: store the CANONICAL set (sorted + deduped) — one
        // set, one spelling, so the diff card and the union fold never meet
        // two encodings of the same selection
        if surface == Surface::Organization
            && payload.get("op").and_then(Value::as_str) == Some("set_features")
        {
            let raw = payload.get("value").and_then(Value::as_str).unwrap_or_default();
            let canon: std::collections::BTreeSet<&str> = raw.split_whitespace().collect();
            payload["value"] =
                Value::String(canon.into_iter().collect::<Vec<_>>().join(" "));
        }
        // set_member_desc: store the TRIMMED value — one spelling per
        // description, so whitespace-only input clears the field instead of
        // rendering blanks (same canonicalize-at-propose rule as above)
        if surface == Surface::Organization
            && payload.get("op").and_then(Value::as_str) == Some("set_member_desc")
        {
            let raw = payload.get("value").and_then(Value::as_str).unwrap_or_default();
            payload["value"] = Value::String(raw.trim().to_string());
        }
        if !payload.is_object() {
            return Err(MoltError::BadPayload(
                "payload must be a JSON object".into(),
            ));
        }
        // reserved for the engine's membership machinery (recovery approval
        // design, 2026-08-08): a user proposal wearing one of these ops would
        // impersonate a membership record — `proposal_change`,
        // `id_free_for` and `settle_membership_records` key on them
        if matches!(
            payload.get("op").and_then(Value::as_str),
            Some("restore_member" | "add_member")
        ) || crate::chain::is_base_entry_op(&payload)
        {
            return Err(MoltError::BadPayload("reserved op".into()));
        }
        // a member profile belongs to its member (`member_profiles_plan.md`
        // §2): the seat must exist, and only its own node may propose the
        // edit. The roster read is why this sits here and not in the
        // stateless payload validation; the wire twin is the drop in
        // `cmd_net_delivered`, where the link identity is the proof.
        if surface == Surface::Organization && is_member_profile_op(&payload) {
            let member = payload.get("member").and_then(Value::as_str).unwrap_or_default();
            if member.is_empty() {
                return Err(MoltError::BadPayload("the profile op needs a member".into()));
            }
            if !self.roster().iter().any(|m| m == member) {
                return Err(MoltError::BadPayload(format!("{member}: not in the roster")));
            }
            if member != self.member() {
                return Err(MoltError::BadPayload(format!(
                    "only {member} can edit this profile"
                )));
            }
        }
        validate_org_payload(surface, &payload)?;
        if let Some(r) = self.vault_enable_refusal(surface, &payload) {
            return Err(MoltError::Vault(r));
        }
        if let Some(e) = self.wallet_feature_refusal(surface, &payload) {
            return Err(e);
        }
        if surface == Surface::Files {
            self.prepare_files_proposal(&mut payload)?;
        }
        let minted = if surface == Surface::Quests {
            self.prepare_board_proposal(&mut payload)?
        } else {
            Vec::new()
        };
        validate_payload_fits(surface, &payload, &self.roster(), self.lock_enabled())?;
        let mut warnings: Vec<String> = coded(WARN_HEADER, self.wiki_patch_check(surface, &payload)?)
            .map(|(c, m)| format!("{c}: {m}"))
            .collect();
        if surface == Surface::Memory && !schema_checked {
            warnings.extend(self.schema_warnings(&payload).into_iter().map(|m| format!("{WARN_SCHEMA}: {m}")));
        }
        warnings.extend(self.relay_cap_warning(surface, &payload));
        // R6: a pool edit that would strand a DECLARED member — sharing no
        // relay with what that seat is on record as reaching (R3b) — is the
        // R4 split as a proposal. Refuse it naming the member and its relay.
        // Undeclared members follow the governed pool and never gate.
        if surface == Surface::Organization
            && payload.get("op").and_then(Value::as_str) == Some("set_relays")
        {
            let new_pool: Vec<&str> = payload
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            for (m, reach) in &self.chain.member_relays {
                if reach.iter().any(|r| new_pool.contains(&r.as_str())) {
                    continue;
                }
                let named = reach.first().cloned().unwrap_or_default();
                return Err(MoltError::BadPayload(format!(
                    "{m} reaches only {named} - keep it or bridge it"
                )));
            }
            // make-before-break (found live 2026-08-09, AFTER the more
            // specific per-member check): the committing block travels over
            // the OLD pool, and members that applied it rebuild onto the
            // new pool only — zero overlap tears the republic at exactly
            // that commit (a member yet to apply keeps listening where
            // nobody publishes anymore). A full migration is two votes:
            // add the new relay, then drop the old.
            let current = self.effective_relays();
            if !current.is_empty() && !current.iter().any(|r| new_pool.contains(&r.as_str())) {
                return Err(MoltError::BadPayload(format!(
                    "no shared relay with the current pool - keep one (e.g. {}) and drop it in a second vote",
                    current[0]
                )));
            }
        }
        // enable-only (`charter_features.md` D5): the proposed set must keep
        // every effective feature this build KNOWS and add at least one new
        // key. The gate is local courtesy — the union fold is what makes the
        // rule deterministic. Unknown effective keys (a newer build enabled
        // them) are deliberately exempt from the keep-check: this build can
        // neither name them (validate refuses) nor lose them (the fold is a
        // union), and demanding them would brick feature governance on every
        // older build (review 2026-08-12).
        if surface == Surface::Organization
            && payload.get("op").and_then(Value::as_str) == Some("set_features")
        {
            let proposed: std::collections::BTreeSet<&str> = payload
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            let current = self.effective_features();
            for f in &current {
                // the vault is never proposed (D11), the wallet only by its
                // init (W4); the union keeps both
                let known = Surface::parse(f).is_some_and(Surface::is_charter_feature)
                    && f != crate::vault::VAULT
                    && f != Surface::Wallet.as_str();
                if known && !proposed.contains(f.as_str()) {
                    return Err(MoltError::BadPayload(format!("{f}: cannot be disabled")));
                }
            }
            if proposed.iter().all(|k| current.iter().any(|c| c == k)) {
                return Err(MoltError::BadPayload("already enabled".into()));
            }
            // B7: a card no seat could approve yet is not put up
            if proposed.contains(molt_core::chain::CHAIN_LOCK_FEATURE) {
                if let Some(why) = self.lock_not_capable() {
                    return Err(MoltError::BadPayload(why));
                }
            }
            if proposed.contains(molt_core::chain::BLOCK_V2_FEATURE) {
                if let Some(why) = self.block_v2_not_capable() {
                    return Err(MoltError::BadPayload(why));
                }
            }
            let rotation = molt_core::chain::VAULT_ROTATION_FEATURE;
            if proposed.contains(rotation) && !current.iter().any(|c| c == rotation) {
                if let Some(why) = self.vault_rotation_not_ready() {
                    return Err(MoltError::BadPayload(why));
                }
            }
            let rank = molt_core::chain::RANK_FEATURE;
            if proposed.contains(rank) && !current.iter().any(|c| c == rank) {
                if let Some(why) = self.rank_not_ready() {
                    return Err(MoltError::BadPayload(why));
                }
            }
            if proposed.contains(molt_core::chain::FINAL_HOLD_FEATURE) && !self.hold_enabled() {
                if let Some(why) = self.hold_not_ready() {
                    return Err(MoltError::BadPayload(why));
                }
            }
            if proposed.contains(molt_core::chain::CONSULATE_FEATURE) && !self.consulate_enabled() {
                if let Some(why) = self.consulate_not_ready() {
                    return Err(MoltError::BadPayload(why));
                }
                // a local gate like the ones above: the chain takes either order
                let offer = self.vault_enable() == molt_core::vault::VaultEnable::Offer;
                if offer && !proposed.contains(crate::vault::VAULT) {
                    return Err(MoltError::BadPayload("needs the Vault".into()));
                }
            }
            if proposed.contains(molt_core::chain::CONSULATE_BOTS_FEATURE) && !self.bots_enabled() {
                if let Some(why) = self.bots_not_ready(proposed.contains(molt_core::chain::CONSULATE_FEATURE)) {
                    return Err(MoltError::BadPayload(why));
                }
            }
            if proposed.contains(molt_core::diplomacy::DIPLOMACY_FEATURE) && !self.diplomacy_enabled() {
                if let Some(why) = self.diplomacy_not_ready() {
                    return Err(MoltError::BadPayload(why));
                }
            }
        }
        // the proposer co-signs below: a seat that cannot sign must not put
        // up a card that reads as its own vote while counting as nobody's
        // (field report v0.0.11, point 2)
        if self.is_chain_governed() && cosign {
            if self.identity_sk.is_none() {
                return Err(MoltError::CannotSign("no signing key on this seat".into()));
            }
            if self.chain.head.is_none() {
                return Err(MoltError::CannotSign("no chain yet".into()));
            }
        }
        self.open_cap_gate()?;
        let me = self.member();
        let id = ProposalId(self.mint_proposal_id());
        let external = molt_core::wake::is_external_vote(surface, &payload);
        let env = self.make_env(
            me.clone(),
            WorkspaceEvent::Proposed {
                id,
                surface,
                payload,
            },
        );
        self.record(env);
        self.emit(Event::Proposed { id, surface, external, by: me.clone() });
        if self.is_chain_governed() {
            // real threshold: the proposer co-signs their own proposal; the
            // other members' signatures arrive over the mesh
            if cosign {
                self.chain_sign_and_gossip_approval(id.0);
                if self.vote_waits_for_disk(id.0) {
                    warnings.push(crate::chain::DISK_WAIT.to_string());
                } else if self.approves(id.0) && !self.own_signature_stands(id.0) {
                    if let Err(wait) = self.refuse_a_lagging_vote(id.0) {
                        warnings.push(wait.to_string());
                    }
                    // An unsigned decision has no Approved in the log.
                    self.snapshot_to_disk();
                }
            }
        } else {
            if self.config.self_cosign {
                // single-operator path: the proposer's own co-signature is
                // this node's one real approval — recorded as an event, so
                // replay never depends on the config flag
                let env = self.make_env(
                    me.clone(),
                    WorkspaceEvent::Approved {
                        id,
                        by: me,
                        height: 0,
                        sig: String::new(),
                    },
                );
                self.record(env);
            }
            // the one real vote may already satisfy a threshold of 1 —
            // honest 1-of-1 governance (the solo boot group)
            self.try_apply(id);
        }
        Ok(Reply::Proposed {
            id,
            warnings,
            channel: molt_core::ChannelRef::Patch { id },
            repaired: Vec::new(),
            minted,
        })
    }

    /// A wiki patch, checked against the base it claims to apply to.
    ///
    /// It REFUSES a patch that does not apply (`wiki_semantic_gaps.md`
    /// §1.1): without this the vote is minted, members sign it, and the
    /// fold voids it - a feedback loop that closes after the vote is no
    /// feedback loop. And it WARNS about a document whose header stands
    /// outside the subset (§4.4): the fold never reads a header, so a bad
    /// one must not void a patch - it goes on the card and members decide.
    fn wiki_patch_check(
        &self,
        surface: Surface,
        payload: &Value,
    ) -> Result<Vec<String>, MoltError> {
        if surface != Surface::Memory {
            return Ok(Vec::new());
        }
        let Some(files) = Self::wiki_patch_files(payload) else {
            return Ok(Vec::new());
        };
        // a page keeps the name it has; a new or moved one needs a plain name
        if let Some(f) = files
            .iter()
            .find(|f| !f.deleted && (f.added || f.new_path != f.old_path) && !molt_core::wiki_fold::nameable(&f.new_path))
        {
            return Err(invalid_path(&f.new_path));
        }
        let refused = |reason: molt_core::wiki_fold::VoidReason| MoltError::BadPayload(format!("patch does not apply: {reason}"));
        molt_core::wiki_fold::votable_patch(&files).map_err(refused)?;
        let paths = molt_core::wiki_fold::touched_paths(&files);
        // base-pending: there is nothing to check against, and a fabricated
        // verdict would be worse than none
        let Ok((tree, _)) = self.wiki_base() else {
            return Ok(Vec::new());
        };
        let mut after: std::collections::BTreeMap<String, String> = paths
            .iter()
            .filter_map(|p| tree.get(p).map(|c| (p.clone(), c.clone())))
            .collect();
        molt_core::wiki_fold::apply_patch(&mut after, &files).map_err(refused)?;
        Ok(after
            .iter()
            .filter(|(path, _)| path.as_str() != ONTOLOGY)
            .filter_map(|(path, content)| {
                wiki_index::front_matter::properties(content)
                    .1
                    .map(|err| format!("{path}: {err}"))
            })
            .collect())
    }

    /// The single-operator invariant, stated ONCE: without chain governance
    /// the only approval this node can record is the local operator's own —
    /// [`State::cmd_approve`] refuses repeats, and the wire delivery drops
    /// governance frames for non-chain workspaces — and the pre-chain
    /// simulation's legacy logs share the shape (their every `Approved`
    /// frame was minted locally, the first always the operator's). So "any
    /// approval recorded" means "the operator already voted"; the approve
    /// guard, `approved_by_me`, the votes row and [`State::waits_on`] must
    /// all read it from here so they can never drift apart.
    fn operator_approved(p: &ProposalRecord) -> bool {
        p.approvals > 0
    }

    /// Refuse before recording a note or changing the operator's stance.
    fn refuse_a_lagging_vote(&self, id: u64) -> Result<(), MoltError> {
        let lag = if matches!(self.chain.proposal_changes.get(&id), Some(molt_core::ChainChange::Membership { .. })) {
            self.furthest_peer_ahead()
        } else {
            self.head_lag().blocker()
        };
        let Some((peer, peer_head)) = lag else {
            return Ok(());
        };
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let peers_ahead = peer_head.saturating_sub(head);
        tracing::warn!(%peer, peer_head, head, peers_ahead, "vote=refused_lagging");
        Err(MoltError::ChainLagging { peers_ahead, peer })
    }

    pub(crate) fn cmd_approve(
        &mut self,
        proposal: ProposalId,
        note: Option<String>,
    ) -> Result<Reply, MoltError> {
        self.refuse_a_lagging_vote(proposal.0)?;
        // Strict Order Mode's exit (item 3): a withdrawn card the status
        // names may already be decided; this approve completes it. Every
        // other approve of a withdrawn card stays refused below.
        if self.lock_approve_forced(proposal.0) {
            return Ok(self.vote_reply(proposal));
        }
        let mut wallet_refused = None;
        let (late, operator_already_voted) = {
            let p = self
                .proposals
                .get(&proposal.0)
                .ok_or(MoltError::UnknownProposal(proposal))?;
            if p.state == ProposalState::Applied {
                // B6: a late approval changes nothing - with three
                // reviewers it is the normal race, not an error. Its NOTE
                // still lands: the late reviewer's finding needs a room
                // (G6), and the discussion is open (A1).
                (true, false)
            } else {
                if p.state != ProposalState::Proposed {
                    return Err(MoltError::AlreadyTerminal(proposal, p.state));
                }
                // D7's approve half (review 2026-08-12): the propose gate is
                // local, a peer's proposal on a disabled surface still lands in
                // the pool — but no signature leaves this node for a surface the
                // charter has not enabled, so it can never reach m honest seats.
                // (The nav hides such a surface, so a GUI member could not even
                // SEE the card it would be co-signing.)
                if !(p.surface == Surface::Wallet && crate::wallet::is_init(&p.payload)) {
                    self.require_op(p.surface, &p.payload)?;
                }
                if let Some(r) = self.vault_enable_refusal(p.surface, &p.payload) {
                    return Err(MoltError::Vault(r));
                }
                if let Some(e) = self.wallet_feature_refusal(p.surface, &p.payload) {
                    return Err(e);
                }
                // a Files vote is checked against THIS seat's own view of the
                // share - the payload arrived over the wire with no such check
                if p.surface == Surface::Files {
                    self.check_files_vote(&p.payload)?;
                }
                // re-checked on every call: a card can reach the pool
                // without the wire check (a replay, a re-vote)
                if p.surface == Surface::Vault {
                    self.vault_approve_check(&p.payload)?;
                }
                if p.surface == Surface::Wallet {
                    if let Err(r) = self.wallet_approve_check(&p.payload) {
                        wallet_refused = Some(r);
                    }
                }
                // D2 (last vote counts, decided 2026-08-16): an approve over
                // the own standing decline RETRACTS the decline below — the
                // newest stance wins, mirroring the decline's signature
                // retraction in `register_decline`.
                (false, Self::operator_approved(p))
            }
        };
        if let Some(r) = wallet_refused {
            return Err(MoltError::Wallet(self.wallet_consent_waits(proposal.0, r)));
        }
        // a vote this seat cannot sign is refused, never answered like a
        // counted one - and before its note, or the reason would read as a
        // vote that never left (field report v0.0.11, point 2)
        if !late && self.is_chain_governed() {
            // B5: a relay change on a forked chain is decided now, signed
            // once the chain heals
            if let Some(why) = self.sign_blocker(proposal.0).filter(|w| w != crate::chain::RELAYS_WAIT) {
                return Err(MoltError::CannotSign(why));
            }
        } else if !late {
            let card = self.proposals.get(&proposal.0).filter(|p| p.surface == Surface::Quests);
            if let Some(why) = card.and_then(|p| self.wait_not_due(&p.payload)) {
                return Err(MoltError::CannotSign(why));
            }
        }
        // A2: the reason goes in FIRST — a tipping signature must never
        // leave its reasoning behind the decision
        self.post_vote_note(proposal, note)?;
        if late {
            return Ok(self.vote_reply(proposal));
        }
        {
            let me = self.member();
            if let Some(p) = self.proposals.get_mut(&proposal.0) {
                p.decliners.retain(|d| d != &me);
            }
        }
        if self.is_chain_governed() {
            // real threshold: sign + gossip; a block seals once m distinct
            // members have signed (here or over the mesh)
            self.chain_sign_and_gossip_approval(proposal.0);
            let have = self.chain_approval_count(proposal.0);
            self.emit(Event::Approved {
                id: proposal,
                have,
                need: self.threshold(),
            });
        } else {
            // single-operator path: this node contributes exactly ONE real
            // approval — its own. A repeat must not count as the next
            // member's co-signature (that was the pre-chain simulation);
            // the missing votes can only come from the members themselves,
            // which takes a chain-governed republic.
            if operator_already_voted {
                return Err(MoltError::AlreadyApproved(proposal));
            }
            let me = self.member();
            let env = self.make_env(
                me.clone(),
                WorkspaceEvent::Approved {
                    id: proposal,
                    by: me,
                    height: 0,
                    sig: String::new(),
                },
            );
            self.record(env);
            let have = self.proposals.get(&proposal.0).map(|p| p.approvals).unwrap_or(0);
            self.emit(Event::Approved {
                id: proposal,
                have,
                need: self.threshold(),
            });
            self.try_apply(proposal);
        }
        Ok(self.vote_reply(proposal))
    }

    /// B6: what a vote answers with - the record as it stands now.
    fn vote_reply(&self, id: ProposalId) -> Reply {
        match self.proposals.get(&id.0) {
            Some(p) => {
                let v = self.view(id.0, p);
                Reply::Vote {
                    id,
                    state: v.state,
                    approvals: v.approvals,
                    threshold: v.threshold,
                    channel: molt_core::ChannelRef::Patch { id },
                    held_for_secs: self.seal_hold_secs(id.0),
                    head: self.chain.head.as_ref().map_or(0, |h| h.height),
                    held: if self.chain.unsaved && v.state == ProposalState::Applied {
                        Some(crate::chain::DISK_WAIT.to_string())
                    } else {
                        self.approval_held(id.0)
                    },
                }
            }
            None => Reply::Ack,
        }
    }

    /// A2 (2026-09-06): the reasoning a seat votes WITH, posted into the
    /// proposal's discussion before the vote lands. Blank/absent posts
    /// nothing; a note that cannot be recorded fails the whole command
    /// rather than dropping the reason silently.
    fn post_vote_note(
        &mut self,
        proposal: ProposalId,
        note: Option<String>,
    ) -> Result<(), MoltError> {
        let Some(body) = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) else {
            return Ok(());
        };
        let me = self.member();
        self.post_message(me, body, None, molt_core::ChannelRef::Patch { id: proposal })?;
        Ok(())
    }

    // WITHDRAW ("pull back", not built yet — the ProposalCard shows the
    // disabled button on own proposals). The later implementation, so it
    // converges like decline does:
    // - `Command::Withdraw { proposal }`, a HUMAN decision → an MCP tool
    //   AND a GUI button (co-equality test will demand one of the two
    //   lists; this is a tool, not INTERNAL).
    // - Gate: only the proposer withdraws. `ProposalRecord.by` is a
    //   DISPLAY hint (a WP2 re-serve re-wraps envelopes under the serving
    //   peer, and env.by is a claim) — the executing node checks `by ==
    //   self.member()` locally, and every RECEIVER checks the withdraw's
    //   authenticated wire sender against its own record/first-sighting.
    //   A mismatch drops the event (log a warn, never apply).
    // - Wire: additive `WorkspaceEvent::Withdrawn { id, by }` in
    //   `crosses_wire` (like Declined). Old readers must ignore it safely
    //   (additive-only rule); an old node simply keeps the card open.
    // - State: terminal like Rejected but its OWN state (a withdrawn card
    //   must not render as "declined by"), cleared from `pending_sigs`,
    //   parked declines dropped, and REMEMBERED (tombstone) so a WP2
    //   re-serve of the withdrawn Proposed cannot resurrect the card —
    //   same class of guard as `chain_walk.seen` in `receive_proposed`.
    // - Chain: never a block (ephemeral governance gossip, like declines).
    //   Snapshot/dump: additive fields only.
    /// Pull an OWN pending proposal back (the ProposalCard's "pull back",
    /// designed above): terminal on every node, converging like a decline
    /// — but no vote is forged. Proposer-gated twice: here against the own
    /// record, and on every receiver against ITS record + link identity.
    pub(crate) fn cmd_withdraw(
        &mut self,
        proposal: ProposalId,
        note: Option<String>,
    ) -> Result<Reply, MoltError> {
        let me = self.member();
        {
            let p = self
                .proposals
                .get(&proposal.0)
                .ok_or(MoltError::UnknownProposal(proposal))?;
            if p.state != ProposalState::Proposed {
                return Err(MoltError::AlreadyTerminal(proposal, p.state));
            }
            if p.by != me {
                return Err(MoltError::NotTheProposer(proposal));
            }
        }
        // the reason goes in FIRST, like approve/decline (A2): a retraction
        // must not leave its reasoning behind the decision
        self.post_vote_note(proposal, note)?;
        let env = self.make_env(
            me.clone(),
            WorkspaceEvent::Withdrawn {
                id: proposal,
                by: me.clone(),
            },
        );
        self.record(env);
        self.emit(Event::Withdrawn { id: proposal });
        // the decided-vote summary, minted exactly once — on the proposer
        if let Some(payload) = self.proposals.get(&proposal.0).map(|p| p.payload.clone()) {
            let body = format!(
                "⚖ #{} ↩ {}",
                proposal.0,
                Self::decision_summary(proposal.0, &payload, None)
                    .split_once(' ')
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_default()
            );
            let who = me;
            if let Err(e) = self.post_message_with_kind(
                who,
                body,
                None,
                molt_core::ChannelRef::Patch { id: proposal },
                molt_core::ChatKind::System,
            ) {
                tracing::warn!(error = %e, id = proposal.0, "could not post the withdraw summary");
            }
        }
        // B3: the record as it stands now, like approve/decline — a bare
        // ack left the caller guessing which card it hit
        Ok(self.vote_reply(proposal))
    }

    /// The withdraw choke point (log applier, wire ingest, park drain) —
    /// emit-free like [`State::register_decline`]. Registers ONLY when
    /// `by` matches the record's proposer (first-sighting); a proposal
    /// this node does not know yet PARKS the verdict (bounded, one slot
    /// per id — a withdraw has exactly one legitimate author).
    pub(crate) fn register_withdraw(&mut self, id: u64, by: &str, ts: u64) -> WithdrawOutcome {
        if self.retired.contains(&id) {
            return WithdrawOutcome::Ignored;
        }
        let minter = self.minting_seat(id);
        let Some(p) = self.proposals.get_mut(&id) else {
            if id > self.next_id.saturating_add(PARKED_DECLINE_ID_WINDOW) {
                tracing::warn!(%id, %by, "dropping a withdraw for an implausible proposal id");
                return WithdrawOutcome::Ignored;
            }
            self.next_id = self.next_id.max(id.saturating_add(1));
            if !self.chain.pending_withdrawals.contains_key(&id)
                && self.chain.pending_withdrawals.len() >= PARKED_DECLINE_IDS_MAX
            {
                tracing::warn!(%id, %by, "withdraw park full - dropping");
                return WithdrawOutcome::Ignored;
            }
            self.chain.pending_withdrawals
                .entry(id)
                .or_insert((by.to_string(), ts));
            return WithdrawOutcome::Parked;
        };
        if p.state != ProposalState::Proposed {
            return WithdrawOutcome::Ignored;
        }
        // `p.by` is whoever delivered the card first (a re-serve included);
        // the id's minting seat is the proposer every node agrees on
        let proposer = minter.unwrap_or_else(|| p.by.clone());
        if proposer != by {
            tracing::warn!(%id, %by, %proposer, "dropping a withdraw not from the proposer");
            return WithdrawOutcome::Ignored;
        }
        p.state = ProposalState::Rejected;
        p.withdrawn = true;
        p.declined_at = ts; // retention + the "when" label; declined_by stays empty
        self.refuse_restore_consent(id);
        // G17: freeze the voters BEFORE the collection is dropped
        self.stash_voted(id);
        self.chain.pending_sigs.remove(&id);
        self.chain.own_approvals.remove(&id);
        self.chain.pending_declines.remove(&id);
        // D1: nothing left that a retry or a re-served card could sign
        self.chain.proposal_changes.remove(&id);
        self.chain.seal_held.remove(&id);
        self.recovery.held_approvals.remove(&id);
        self.recovery.held_seals.remove(&id);
        self.recovery.overrides.remove(&id);
        WithdrawOutcome::Withdrawn
    }

    /// Register a parked withdraw for a proposal that just became known.
    pub(crate) fn register_parked_withdrawal(&mut self, id: u64) -> WithdrawOutcome {
        let Some((by, ts)) = self.chain.pending_withdrawals.remove(&id) else {
            return WithdrawOutcome::Ignored;
        };
        self.register_withdraw(id, &by, ts)
    }

    pub(crate) fn cmd_decline(
        &mut self,
        proposal: ProposalId,
        note: Option<String>,
    ) -> Result<Reply, MoltError> {
        self.refuse_a_lagging_vote(proposal.0)?;
        let me = self.member();
        {
            let p = self
                .proposals
                .get(&proposal.0)
                .ok_or(MoltError::UnknownProposal(proposal))?;
            if p.state != ProposalState::Proposed {
                return Err(MoltError::AlreadyTerminal(proposal, p.state));
            }
            if p.decliners.contains(&me) {
                return Err(MoltError::AlreadyDeclined(proposal));
            }
            // deliberately NO mirror guard against an own collected
            // signature: decline-after-approve is how a proposer WITHDRAWS
            // (the auto-cosign would otherwise lock every proposal open),
            // and the sealed-summary test pins it. The signature itself
            // still stands — retraction semantics are the D2 follow-up
            // (docs_archive/reviews/decline_convergence_review_followups.md).
        }
        // A2: the reason goes in FIRST (see `cmd_approve`)
        self.post_vote_note(proposal, note)?;
        // D1: the voice binds the payload the decliner SAW — a receiver
        // registers it only against a record hashing identically
        let hash = self
            .proposals
            .get(&proposal.0)
            .map(|p| Self::decline_payload_hash(&p.payload))
            .unwrap_or_default();
        let env = self.make_env(
            me.clone(),
            WorkspaceEvent::Declined {
                id: proposal,
                by: me.clone(),
                hash,
            },
        );
        self.record(env);
        // terminal only when the applier says so (declines > n − m — approval
        // can no longer reach the threshold); otherwise this is ONE voice
        // against, mirrored to the peers like any vote
        if self
            .proposals
            .get(&proposal.0)
            .is_some_and(|p| p.state == ProposalState::Rejected)
        {
            self.emit(Event::Rejected { id: proposal });
            // the negative decision gets its summary too, minted exactly
            // once — on the node whose decline tipped the vote terminal
            // (wire-received declines flip the state elsewhere and stay
            // silent; they receive this message instead)
            if let Some(payload) = self.proposals.get(&proposal.0).map(|p| p.payload.clone()) {
                let who = me.to_string();
                self.post_decision_summary(proposal.0, &payload, Some(&who));
            }
        } else {
            self.emit(Event::Declined {
                id: proposal,
                by: me,
            });
        }
        Ok(self.vote_reply(proposal))
    }

    /// The content anchor a decline carries (D1, `WorkspaceEvent::Declined`):
    /// lowercase sha256 hex over a domain tag + the payload's canonical
    /// JSON bytes. A CROSS-NODE contract like `molt-chat-legacy-id`:
    /// deterministic because the workspace pins serde_json's sorted-keys
    /// map (`serde_json_object_serializes_with_sorted_keys`).
    pub(crate) fn decline_payload_hash(payload: &serde_json::Value) -> String {
        use sha2::Digest as _;
        let mut h = sha2::Sha256::new();
        h.update(b"molt-decline-payload-v1\0");
        h.update(serde_json::to_vec(payload).unwrap_or_default());
        hex::encode(h.finalize())
    }

    /// Before acceptance, leave a direct stance owed if its place is full.
    /// Implausible ids are still accepted and discarded.
    pub(crate) fn decline_would_shed(&self, id: u64, by: &str) -> bool {
        if !self.is_chain_governed() || self.proposals.contains_key(&id) || self.retired.contains(&id) {
            return false;
        }
        if id > self.next_id.saturating_add(PARKED_DECLINE_ID_WINDOW) {
            return false; // garbage — accept and drop
        }
        !self.gets_no_card(id) && self.stance_park_full(id, by, true)
    }

    fn stale_decline(&self, id: u64, by: &str, hash: &str, mark: (u64, u64)) -> bool {
        self.chain
            .early_approvals
            .get(&id)
            .and_then(|m| m.get(by))
            .is_some_and(|a| a.mark >= mark)
            || self
                .chain
                .pending_declines
                .get(&id)
                .into_iter()
                .flatten()
                .any(|d| {
                    d.member == by && (d.hash == hash || d.hash.is_empty()) && (d.ts, d.seq) >= mark
                })
    }

    pub(crate) fn variant_would_shed(
        &self,
        id: u64,
        by: &str,
        hash: &str,
        mark: (u64, u64),
    ) -> bool {
        self.is_chain_governed()
            && self.plausible_wire_id(id)
            && !self.gets_no_card(id)
            && !self.proposals.contains_key(&id)
            && !self.stale_decline(id, by, hash, mark)
            && self.decline_variants_full(id, by, hash, self.presence_now())
    }

    /// Reserve a slot before acknowledging a new variant. Re-serving an
    /// existing vote does not consume another slot.
    fn decline_variants_full(&self, id: u64, by: &str, hash: &str, now: u64) -> bool {
        let Some(list) = self.chain.pending_declines.get(&id) else {
            return false;
        };
        let mut count = 0;
        for d in list.iter().filter(|d| d.member == by) {
            if d.hash == hash {
                return false;
            }
            if now.saturating_sub(d.since) <= PARKED_DECLINE_MAX_SECS {
                count += 1;
            }
        }
        count >= DECLINE_VARIANTS
    }

    /// Count a card once, even when both marks wait for its payload.
    fn stance_park_full(&self, id: u64, by: &str, live_only: bool) -> bool {
        let now = self.presence_now();
        let mut ids = std::collections::HashSet::new();
        let mut mine = std::collections::HashSet::new();
        let approvals = self.chain.early_approvals.iter().flat_map(|(id, m)| {
            m.iter().map(|(by, a)| (*id, by, a.since))
        });
        let declines = self.chain.pending_declines.iter().flat_map(|(id, p)| {
            p.iter().map(|d| (*id, &d.member, d.since))
        });
        for (card, member, since) in approvals.chain(declines) {
            if live_only && (now.saturating_sub(since) > PARKED_DECLINE_MAX_SECS || self.gets_no_card(card)) {
                continue;
            }
            ids.insert(card);
            if member == by {
                if card == id {
                    return false;
                }
                mine.insert(card);
            }
        }
        mine.len() >= PARKED_DECLINES_PER_MEMBER_MAX || (!ids.contains(&id) && ids.len() >= PARKED_DECLINE_IDS_MAX)
    }

    fn stance_room(&mut self, id: u64, by: &str, now: u64) -> bool {
        if !self.stance_park_full(id, by, false) {
            return true;
        }
        let live = |since| now.saturating_sub(since) <= PARKED_DECLINE_MAX_SECS;
        let mut declines = std::mem::take(&mut self.chain.pending_declines);
        declines.retain(|id, p| {
            p.retain(|d| live(d.since));
            !p.is_empty() && !self.gets_no_card(*id)
        });
        self.chain.pending_declines = declines;
        let mut approvals = std::mem::take(&mut self.chain.early_approvals);
        approvals.retain(|id, m| {
            m.retain(|member, a| {
                if live(a.since) {
                    return true;
                }
                self.remove_waiting_signature(*id, member);
                false
            });
            !m.is_empty() && !self.gets_no_card(*id)
        });
        self.chain.early_approvals = approvals;
        !self.stance_park_full(id, by, false)
    }

    fn remove_waiting_signature(&mut self, id: u64, by: &str) {
        let key = (id, by.to_string());
        self.chain.parked_approvals.remove(&key);
        self.chain.future_approvals.remove(&key);
        self.chain.waiting_from_disk.retain(|(s, _)| s.vote.id != id || s.vote.member != by);
        if let Some(p) = self.chain.pending_sigs.get_mut(&id) {
            p.sigs.retain(|s| s.member != by);
            p.relayed_by.remove(by);
            p.verified.remove(by);
        }
    }

    /// Whether `by`'s stance on card `id` at `(ts, seq)` - its stamp and its
    /// wire seq - is newer than the last one applied from it, recording it
    /// if so. A re-delivered older
    /// stance (after a reset or a rewind) would otherwise be judged against
    /// the other seats' CURRENT stances. The own log keeps both (the kept
    /// event's stamp and `prev_seq`), so the replay rebuilds the same marks.
    pub(crate) fn newer_stance(&mut self, id: u64, by: &str, ts: u64, seq: u64) -> bool {
        if by == self.member() {
            return true;
        }
        let Some(p) = self.proposals.get_mut(&id) else {
            return !self.early_stance(id, by).is_some_and(|mark| (ts, seq) <= mark);
        };
        // (stamp, wire seq): the seq orders two stances of one second; an
        // equal pair is the same frame again
        if p.state != ProposalState::Proposed || p.stances.get(by).is_some_and(|mark| (ts, seq) <= *mark) {
            return false;
        }
        p.stances.insert(by.to_string(), (ts, seq));
        true
    }

    /// The mark [`Self::newer_stance`] compares with.
    pub(crate) fn stance_mark(&self, id: u64, by: &str) -> Option<(u64, u64)> {
        match self.proposals.get(&id) {
            Some(p) => p.stances.get(by).copied(),
            None => self.early_stance(id, by),
        }
    }

    /// Whether `by`'s stance at `mark` counts for a card open or to come.
    pub(crate) fn stance_stands(&self, id: u64, by: &str, mark: (u64, u64)) -> bool {
        !self.proposals.get(&id).is_some_and(|p| p.state != ProposalState::Proposed) && self.stance_mark(id, by) == Some(mark)
    }

    /// Take back the mark of an approval that was refused and had replaced
    /// no decline.
    pub(crate) fn restore_approval_mark(&mut self, id: u64, by: &str, mark: Option<(u64, u64)>) {
        if let Some(p) = self.proposals.get_mut(&id) {
            if let Some(mark) = mark {
                p.stances.insert(by.to_string(), mark);
            } else {
                p.stances.remove(by);
            }
        } else if let Some(m) = self.chain.early_approvals.get_mut(&id) {
            if let Some(mark) = mark {
                if let Some(a) = m.get_mut(by) {
                    a.mark = mark;
                }
            } else {
                m.remove(by);
                if m.is_empty() {
                    self.chain.early_approvals.remove(&id);
                }
            }
        }
    }

    /// The newest stance of `by` on a card not known yet.
    fn early_stance(&self, id: u64, by: &str) -> Option<(u64, u64)> {
        let declined = self
            .chain
            .pending_declines
            .get(&id)
            .into_iter()
            .flatten()
            .filter(|d| d.member == by)
            .map(|d| (d.ts, d.seq))
            .max();
        declined.max(
            self.chain
                .early_approvals
                .get(&id)
                .and_then(|m| m.get(by))
                .map(|a| a.mark),
        )
    }

    /// Until the card lands, a newer hashed decline may name a different payload.
    pub(crate) fn newer_approval(&mut self, id: u64, by: &str, ts: u64, seq: u64) -> bool {
        self.newer_approval_at(id, by, ts, seq, self.presence_now())
    }

    pub(crate) fn newer_approval_at(&mut self, id: u64, by: &str, ts: u64, seq: u64, since: u64) -> bool {
        if self.proposals.contains_key(&id) {
            return self.newer_stance(id, by, ts, seq);
        }
        if by == self.member() || !self.plausible_wire_id(id) || self.gets_no_card(id)
            || !self.roster().iter().any(|m| m == by)
        {
            return true;
        }
        let mark = (ts, seq);
        let old = self.chain.early_approvals.get(&id).and_then(|m| m.get(by)).copied();
        if old.is_some_and(|a| a.mark >= mark) || !self.stance_room(id, by, since) {
            return false;
        }
        if let Some(parked) = self.chain.pending_declines.get_mut(&id) {
            if parked.iter().any(|d| d.member == by && d.hash.is_empty() && (d.ts, d.seq) >= mark) {
                return false;
            }
            parked.retain(|d| d.member != by || (d.ts, d.seq) >= mark);
            if parked.is_empty() {
                self.chain.pending_declines.remove(&id);
            }
        }
        let since = old.map_or(since, |a| a.since);
        self.chain.early_approvals.entry(id).or_default().insert(by.to_string(), EarlyApproval { mark, since });
        true
    }

    /// Whether `by` stands as declining `id`, its card known or not.
    pub(crate) fn stands_declined(&self, id: u64, by: &str) -> bool {
        self.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Proposed && p.decliners.iter().any(|d| d == by))
            || self.chain.pending_declines.get(&id).is_some_and(|p| p.iter().any(|d| d.member == by))
    }

    pub(crate) fn local_vote(&self, env: &molt_core::EventEnvelope) -> Option<molt_storage::LocalVote> {
        use molt_storage::LocalVote;
        match &env.body {
            WorkspaceEvent::Declined { id, by, hash } => self
                .chain
                .pending_declines
                .get(&id.0)?
                .iter()
                .find(|d| d.member == *by && d.hash == *hash)
                .map(|d| LocalVote::ParkedAt(d.since)),
            WorkspaceEvent::Approved { id, by, .. } => {
                let since = self.chain.early_approvals.get(&id.0).and_then(|m| m.get(by)).map(|a| a.since);
                self.waiting_context(env, since).or_else(|| since.map(LocalVote::ParkedAt))
            }
            WorkspaceEvent::Proposed { id, surface: Surface::Memory, .. } if self.proposals.get(&id.0)?.superseded => {
                Some(LocalVote::WikiConflict)
            }
            _ => None,
        }
    }

    /// The stances on cards not known yet, for the snapshot.
    pub(crate) fn parked_stances(&self) -> Vec<molt_core::ParkedStance> {
        let declines = self.chain.pending_declines.iter().flat_map(|(id, p)| {
            p.iter().map(|d| (*id, &d.member, d.ts, d.seq, d.since, Some(d.hash.clone())))
        });
        let approvals = self.chain.early_approvals.iter().flat_map(|(id, m)| {
            m.iter().map(|(member, a)| (*id, member, a.mark.0, a.mark.1, a.since, None))
        });
        let mut all: Vec<_> = declines
            .chain(approvals)
            .map(|(id, member, ts, seq, since, declined)| {
                molt_core::ParkedStance { id, member: member.clone(), ts, seq, since, declined }
            })
            .collect();
        // stable: within a card the declines keep their order, the last one tips it
        all.sort_by_key(|s| s.id);
        all
    }

    /// The snapshot's twin of [`Self::parked_stances`].
    pub(crate) fn restore_parked_stances(&mut self, stances: Vec<molt_core::ParkedStance>) {
        for s in stances {
            if self.proposals.contains_key(&s.id) {
                continue;
            }
            let since = if s.since == 0 { self.presence_now() } else { s.since.min(self.presence_now()) };
            match s.declined {
                Some(hash) => {
                    self.register_decline_at(s.id, &s.member, s.ts, s.seq, &hash, since);
                }
                None => {
                    self.newer_approval_at(s.id, &s.member, s.ts, s.seq, since);
                }
            }
        }
    }

    pub(crate) fn register_decline(
        &mut self,
        id: u64,
        by: &str,
        ts: u64,
        seq: u64,
        hash: &str,
    ) -> DeclineOutcome {
        self.register_decline_at(id, by, ts, seq, hash, self.presence_now())
    }

    pub(crate) fn register_decline_at(
        &mut self,
        id: u64,
        by: &str,
        ts: u64,
        seq: u64,
        hash: &str,
        since: u64,
    ) -> DeclineOutcome {
        if self.retired.contains(&id) {
            return DeclineOutcome::Known;
        }
        // D1: a non-empty hash must match the record's payload — an empty
        // one (older sender) keeps the id-only semantics
        if self.proposals.get(&id).is_some_and(|p| !hash.is_empty() && Self::decline_payload_hash(&p.payload) != hash) {
            tracing::warn!(%id, %by, "dropping a decline whose payload hash does not match this record");
            return DeclineOutcome::Known;
        }
        // An unrelated hash is not a stance on this eventual proposal.
        let newer = if self.proposals.contains_key(&id) {
            self.newer_stance(id, by, ts, seq)
        } else {
            !self.stale_decline(id, by, hash, (ts, seq))
        };
        if !newer {
            tracing::debug!(%id, %by, ts, "dropping an older decline than the stance applied");
            return DeclineOutcome::Known;
        }
        let is_own = by == self.member();
        // W6: one decline kills the purse's init card where it lands
        let init_card = self
            .proposals
            .get(&id)
            .is_some_and(|p| p.surface == Surface::Wallet && crate::wallet::is_init(&p.payload));
        let veto_room = if init_card {
            0
        } else {
            self.replica
                .as_ref()
                .map(|r| r.roster.len().saturating_sub(usize::from(r.rule_m).max(1)))
                .unwrap_or(0)
        };
        let Some(p) = self.proposals.get_mut(&id) else {
            // a real decline references an id SOME proposer minted and
            // gossiped — one absurdly far past the mint counter is garbage,
            // and letting it bump `next_id` would poison every later local
            // mint (a u64::MAX decline froze proposing for good)
            if id > self.next_id.saturating_add(PARKED_DECLINE_ID_WINDOW) {
                tracing::warn!(%id, %by, "dropping a decline for an implausible proposal id");
                return DeclineOutcome::Known;
            }
            // treat the id as taken, or a later local mint could collide
            // with the parked voice
            self.next_id = self.next_id.max(id.saturating_add(1));
            if !self.stance_room(id, by, since) {
                tracing::warn!(%id, %by, "decline park full - dropping");
                return DeclineOutcome::Known;
            }
            if self.decline_variants_full(id, by, hash, since) {
                return DeclineOutcome::Known;
            }
            let parked = self.chain.pending_declines.entry(id).or_default();
            // the same stance served again only moves its stamp
            if let Some(d) = parked.iter_mut().find(|d| d.member == by && d.hash == hash) {
                let moved = (ts, seq) != (d.ts, d.seq);
                (d.ts, d.seq) = (ts, seq);
                return if moved && !is_own { DeclineOutcome::Restated } else { DeclineOutcome::Known };
            }
            parked.retain(|d| {
                d.member != by
                    || (since.saturating_sub(d.since) <= PARKED_DECLINE_MAX_SECS
                        && (!hash.is_empty() || (d.ts, d.seq) > (ts, seq)))
            });
            parked.push(ParkedDecline {
                member: by.to_string(),
                ts,
                seq,
                hash: hash.to_string(),
                since,
            });
            return DeclineOutcome::Parked;
        };
        if p.state != ProposalState::Proposed {
            return DeclineOutcome::Known;
        }
        if p.decliners.iter().any(|d| d == by) {
            return if is_own { DeclineOutcome::Known } else { DeclineOutcome::Restated };
        }
        // D2 (last vote counts, decided 2026-08-16): the decline RETRACTS
        // this member's collected signature — one member, one stance.
        // Deterministic on every caller (applier, wire, park drain, replay).
        self.remove_waiting_signature(id, by);
        let p = self.proposals.get_mut(&id).expect("known proposal");
        // …and the OWN decision register with it, or the next re-base would
        // put the retracted signature straight back (review 2026-08-25)
        if is_own {
            self.chain.own_approvals.remove(&id);
            self.chain.lock.intent_sent.remove(&id);
        }
        // B7: the intent goes with it (D2)
        if let Some(i) = self.chain.lock.intents.get_mut(&id) {
            i.remove(by);
        }
        p.decliners.push(by.to_string());
        let outcome = if p.decliners.len() > veto_room {
            p.state = ProposalState::Rejected;
            // envelope data only (replay determinism): when and by whom
            // (the TIPPING decliner) — the Declined read view renders both
            p.declined_at = ts;
            p.declined_by = by.to_string();
            DeclineOutcome::Rejected
        } else {
            DeclineOutcome::Voice
        };
        if matches!(outcome, DeclineOutcome::Rejected) {
            // G17: freeze the voters as they stood at the decision — the
            // next re-base sweeps the collected signatures away
            self.stash_voted(id);
        }
        if is_own || matches!(outcome, DeclineOutcome::Rejected) {
            self.refuse_restore_consent(id);
        }
        outcome
    }

    /// Register every parked decline for a proposal that just became known.
    /// Returns the strongest outcome (Rejected > Voice > Known) so a live
    /// caller can ring frontends; replay callers ignore it. Idempotent —
    /// the park entry is consumed.
    pub(crate) fn register_parked_declines(&mut self, id: u64) -> ParkDrain {
        let mut drain = ParkDrain { voices: Vec::new(), rejected: false };
        for (by, a) in self.chain.early_approvals.remove(&id).unwrap_or_default() {
            let _ = self.newer_stance(id, &by, a.mark.0, a.mark.1);
        }
        let Some(parked) = self.chain.pending_declines.remove(&id) else {
            return drain;
        };
        for ParkedDecline { member: by, ts, seq, hash, .. } in parked {
            match self.register_decline(id, &by, ts, seq, &hash) {
                DeclineOutcome::Rejected => {
                    drain.voices.push(by);
                    drain.rejected = true;
                }
                DeclineOutcome::Voice => drain.voices.push(by),
                _ => {}
            }
        }
        drain
    }

    /// The one-line summary a DECIDED vote posts into its own discussion
    /// (story 2026-08-09): outcome mark, human label, the decided content,
    /// and for the negative outcome the decliner — so "Discussion" on an
    /// accepted or declined vote says what exactly was decided. English
    /// like every engine-authored notice; NEVER the image bytes.
    pub(crate) fn decision_summary(
        id: u64,
        payload: &Value,
        decliner: Option<&str>,
    ) -> String {
        let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
        let label = match op {
            "set_name" => "Name",
            "set_charter" => "Social contract",
            "set_chat_retention" => "Chat retention",
            "set_thread_retention" => "Thread retention",
            "set_image" => "Logo",
            "remove_image" => "Logo removed",
            "set_relays" => "Relay pool",
            "set_features" => "Features",
            "wiki_patch" => "Wiki",
            "set_member_image" => "Member picture",
            "remove_member_image" => "Member picture removed",
            "set_member_desc" => "Member description",
            "key_set" => "API key",
            "key_revoke" => "API key revoked",
            other => other,
        };
        // the decided content, capped — a charter is long, the image ops
        // carry base64 and a wiki patch carries a raw diff; none of those
        // belongs in a chat line (the card's raw-patch button shows it)
        let member = payload.get("member").and_then(Value::as_str).unwrap_or("");
        let value = payload.get("value").and_then(Value::as_str).unwrap_or("");
        let capped = |v: &str| {
            let mut c: String = v.chars().take(160).collect();
            if v.chars().count() > 160 {
                c.push('…');
            }
            c
        };
        let content = match op {
            "set_image" | "remove_image" => String::new(),
            "key_set" | "key_revoke" => {
                payload.get("key").and_then(Value::as_str).unwrap_or("").chars().take(4).collect()
            }
            // the seat, never its picture bytes
            "set_member_image" | "remove_member_image" => member.to_string(),
            "set_member_desc" => format!("{member}: {}", capped(value)),
            "wiki_patch" => payload
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(160)
                .collect(),
            _ => capped(value),
        };
        let head = if decliner.is_none() {
            format!("⚖ #{id} ✓ {label}")
        } else {
            format!("⚖ #{id} ⊘ {label}")
        };
        let mut line = if content.is_empty() {
            head
        } else {
            format!("{head}: {content}")
        };
        if let Some(who) = decliner {
            line.push_str(&format!(" · declined by {who}"));
        }
        line
    }

    /// Post a decided vote's summary into its discussion — best-effort like
    /// all chat (a failed mint must never block the decision itself).
    pub(crate) fn post_decision_summary(
        &mut self,
        id: u64,
        payload: &Value,
        decliner: Option<&str>,
    ) {
        let me = self.member();
        let body = Self::decision_summary(id, payload, decliner);
        // D5: DETERMINISTIC id — whoever tips posts, and concurrent posters
        // collapse via the ordinary duplicate-id drop. Already holding the
        // line (the other tipper's copy landed first, or a replay) = done.
        let republic = self.replica.as_ref().map(|r| r.republic_id.clone()).unwrap_or_default();
        let sid = crate::chat::decision_summary_id(&republic, id, decliner.is_some());
        if self.chat_pos.contains_key(&sid) {
            return;
        }
        if let Err(e) = self.post_message_with_kind_id(
            me,
            body,
            None,
            molt_core::ChannelRef::Patch { id: ProposalId(id) },
            molt_core::ChatKind::System,
            sid,
        ) {
            tracing::warn!(error = %e, id, "could not post the decision summary");
        }
    }

    /// Record the `Applied` event once a proposal has reached the threshold.
    /// The threshold *decision* happens here, at event-creation time; the
    /// outcome is an event of its own, so replay never re-decides it.
    fn try_apply(&mut self, id: ProposalId) {
        let ready = matches!(
            self.proposals.get(&id.0),
            Some(p) if p.state == ProposalState::Proposed
                && p.approvals >= self.threshold()
        );
        if !ready {
            return;
        }
        let me = self.member();
        let env = self.make_env(me, WorkspaceEvent::Applied { id });
        self.record(env);
        if let Some(surface) = self.proposals.get(&id.0).map(|p| p.surface) {
            self.emit(Event::Applied { id, surface });
            if surface == Surface::Organization {
                self.after_org_applied();
            } else if surface == Surface::Files || surface == Surface::Vault {
                if let Some(payload) = self.proposals.get(&id.0).map(|p| p.payload.clone()) {
                    if surface == Surface::Files {
                        self.after_files_applied(&payload);
                    } else {
                        self.after_vault_applied(id.0, &payload);
                    }
                }
            }
        }
        // the decision's summary goes to ITS discussion, minted exactly
        // where the Applied event is born (the chain path posts at the
        // sealer instead — `adopt_committed_block`)
        if !self.is_chain_governed() {
            if let Some(payload) = self.proposals.get(&id.0).map(|p| p.payload.clone()) {
                self.post_decision_summary(id.0, &payload, None);
            }
        }
    }

    /// R12: re-check every signature the log replay collected. The tail
    /// replays BEFORE the chain is adopted (`open_stored_workspace`), so
    /// nothing was verifiable yet; called right after the adoption, this
    /// is what makes a restored vote count again.
    pub(crate) fn reverify_all_pending(&mut self) {
        self.restore_waiting_votes();
        let loaded: Vec<u64> = self.chain.own_approvals.keys().copied().collect();
        for id in loaded {
            self.prove_own_approval(id);
        }
        let ids: Vec<u64> = self.chain.pending_sigs.keys().copied().collect();
        for id in ids {
            self.reverify_pending(id);
        }
    }

    /// Re-decide thresholds after a replay: a crash between an `Approved`
    /// frame and its `Applied` frame must not leave a proposal stuck at
    /// `have >= need` forever. Called once per open, after the tail applied.
    ///
    /// Single-operator path only: a chain-governed workspace never applies by
    /// counting — the replayed `Approved` frames are real signatures the chain
    /// already consumed (or not), so re-counting them here would double-apply.
    pub(crate) fn recover_pending_applies(&mut self) {
        if self.is_chain_governed() {
            return;
        }
        // The honest re-decision is bounded by what the single-operator path
        // can legitimately produce: ONE real vote. A counted threshold above
        // that can only have been "met" by the removed pre-chain simulation
        // (a legacy log's invented peer approvals) — minting a fresh
        // `Applied` from such a count would fake a threshold decision no
        // member made, so those proposals stay pending (decline is the exit).
        if self.threshold() > 1 {
            return;
        }
        let ready: Vec<u64> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.state == ProposalState::Proposed && p.approvals >= self.threshold())
            .map(|(id, _)| *id)
            .collect();
        for id in ready {
            self.try_apply(ProposalId(id));
        }
    }

    pub(crate) fn view(&self, id: u64, p: &ProposalRecord) -> ProposalView {
        self.view_with_texts(id, p, true)
    }

    /// [`Command::ListProposals`]: one page of the cards `filter` admits,
    /// ids ascending, `cursor` = continue after that id.
    pub(crate) fn cmd_list_proposals(
        &self,
        filter: molt_core::ProposalFilter,
        limit: u32,
        cursor: Option<u64>,
        with_texts: bool,
        surface: Option<Surface>,
    ) -> Reply {
        use molt_core::ProposalFilter;
        let page = wiki_page_size(limit);
        let mut cards: Vec<(u64, &ProposalRecord)> = self
            .proposals
            .iter()
            .filter(|(_, p)| match filter {
                ProposalFilter::Open => p.state == ProposalState::Proposed,
                ProposalFilter::Decided => p.state != ProposalState::Proposed,
                ProposalFilter::All => true,
            })
            .filter(|(_, p)| surface.map_or(true, |s| p.surface == s))
            .map(|(id, p)| (*id, p))
            .collect();
        cards.sort_unstable_by_key(|(id, _)| *id);
        let total = u64::try_from(cards.len()).unwrap_or(u64::MAX);
        let rest = &cards[cards.partition_point(|(id, _)| cursor.is_some_and(|after| *id <= after))..];
        let next_cursor = (rest.len() > page).then(|| rest[page - 1].0);
        // ONE organization fold for the whole page, not one per card
        let eff = with_texts.then(|| self.org_effective());
        let proposals = rest
            .iter()
            .take(page)
            .map(|(id, p)| self.view_over(*id, p, eff.as_ref()))
            .collect();
        Reply::Proposals {
            proposals,
            total,
            next_cursor,
        }
    }

    /// [`Command::ReadProposal`]: the one card, texts included.
    ///
    /// # Errors
    /// An unknown id.
    pub(crate) fn cmd_read_proposal(&self, id: u64) -> Result<Reply, MoltError> {
        let p = self
            .proposals
            .get(&id)
            .ok_or_else(|| MoltError::Engine(format!("unknown proposal {id}")))?;
        Ok(Reply::Proposals {
            proposals: vec![self.view(id, p)],
            total: 1,
            next_cursor: None,
        })
    }

    /// [`Self::view`], with or without the before/after texts: the list
    /// never shows them, and the org fold plus the patch body of every
    /// decided card was most of what it used to answer.
    pub(crate) fn view_with_texts(&self, id: u64, p: &ProposalRecord, texts: bool) -> ProposalView {
        self.view_over(id, p, texts.then(|| self.org_effective()).as_ref())
    }

    /// [`Self::view_with_texts`] over an organization fold the caller made
    /// ONCE for all its cards (`None` = no before/after texts).
    fn view_over(&self, id: u64, p: &ProposalRecord, eff: Option<&OrgEffective>) -> ProposalView {
        // a chain-governed proposal's real progress is the count of distinct
        // collected signatures; the single-operator path counts the recorded
        // approval events (live: at most this node's own — a legacy log
        // replays what it recorded)
        let mut approvals = if self.is_chain_governed() {
            self.chain_approval_count(id)
        } else {
            p.approvals
        };
        // reader-relative: chain governance knows exactly who signed; on the
        // single-operator path the ONLY approval this node can ever record
        // is its own (self-cosign or the one explicit approve)
        // B7: at a locked height the standing voice is the intent
        let intents = self.chain.lock.intents.get(&id);
        let disk_wait = self.vote_waits_for_disk(id);
        let mut approved_by_me = disk_wait || if self.is_chain_governed() {
            let me = self.member();
            self.chain.pending_sigs
                .get(&id)
                .is_some_and(|s| s.verified.contains(&me))
                || intents.is_some_and(|i| i.contains(&me))
        } else {
            Self::operator_approved(p)
        };
        let (current, proposed) = if let Some(eff) = eff {
            let (mut current, proposed) = change_summary(eff, p);
            // a member-profile op's Ist-Stand comes from the per-member fold,
            // not from the org state (`member_profiles_plan.md` §4)
            if let Some(now) = self.member_profile_current(p) {
                current = now;
            }
            (current, proposed)
        } else {
            (String::new(), String::new())
        };
        // the voting row: one stance per roster member, roster order. Chain
        // governance knows exactly who signed; the single-operator path
        // claims only what it knows — this node's own vote. (A legacy log
        // whose counter simulated peers cannot attribute them to anyone, so
        // its extra count stays anonymous rather than pinned on a member.)
        let me = self.member();
        // L2: the pills show VERIFIED voices only — a raw collected
        // sig could paint a forged stance onto a named seat
        let chain = self.is_chain_governed();
        let signed = self.chain.pending_sigs.get(&id).map(|s| &s.verified);
        let mut votes: Vec<MemberVote> = self
            .roster()
            .into_iter()
            .map(|member| {
                let approved = if chain {
                    signed.is_some_and(|s| s.contains(&member)) || intents.is_some_and(|i| i.contains(&member))
                } else {
                    member == me && Self::operator_approved(p)
                };
                MemberVote {
                    vote: if approved {
                        VoteState::Approved
                    } else {
                        VoteState::Open
                    },
                    member,
                    held: false,
                }
            })
            .collect();
        // an APPLIED card's voters live in its sealed block — the ephemeral
        // signature collection is cleared at commit, the chain is the
        // durable record (live incident 2026-08-09, defect 7). A pruned
        // block (WP4) simply leaves the pills open: only chain-provable
        // votes are shown.
        if self.is_chain_governed() && p.state == ProposalState::Applied {
            // a Membership block carries no proposal id — match it by
            // content (op + member), like `settle_membership_records`; the
            // NEWEST matching block wins (a seat can be restored again)
            let op = p.payload.get("op").and_then(Value::as_str).unwrap_or("");
            let seat = p.payload.get("member").and_then(Value::as_str);
            // O(1) for Applied cards: the sealing sigs ride the chain
            // projection (`chain.applied_sigs`) — the per-card reverse
            // chain scan made every snapshot O(cards × chain) once ALL
            // applied history materializes cards. Only a Membership card
            // (its block carries no proposal id) still matches by content.
            let sealed = self.chain.applied_sigs.get(&id).or_else(|| {
                self.chain.blocks.iter().rev().find_map(|blk| match &blk.change {
                molt_core::ChainChange::Membership { op: bop, member, .. }
                    if seat == Some(member.as_str())
                        && matches!(
                            (op, bop),
                            ("restore_member", molt_core::MembershipOp::Restored)
                                | ("add_member", molt_core::MembershipOp::Joined)
                        ) =>
                {
                    Some(&blk.sigs)
                }
                _ => None,
                })
            });
            if let Some(sigs) = sealed {
                approvals = sigs.len();
                approved_by_me = sigs.iter().any(|a| a.member == me);
                for v in &mut votes {
                    if sigs.iter().any(|a| a.member == v.member) {
                        v.vote = VoteState::Approved;
                    }
                }
            }
        }
        // D6: the record's stashed voter set upgrades the pills — an
        // over-subscribed voter (truncated off the block's m sigs) still
        // reads Approved on the vote they cast, and a NEGATIVE end state
        // (declined, withdrawn, superseded) keeps the table it had at the
        // decision (G17). Display data, per holder; on an applied card
        // `approvals` stays the chain-proven count, on a terminal card
        // without a block the stash is all there is.
        if self.is_chain_governed() && p.state != ProposalState::Proposed {
            if p.voted.contains(&me) {
                approved_by_me = true;
            }
            for v in &mut votes {
                if p.voted.contains(&v.member) {
                    v.vote = VoteState::Approved;
                }
            }
            if p.state != ProposalState::Applied {
                approvals = p.voted.len();
            }
        }
        // every recorded decline shows on its roster row — on a PENDING
        // proposal too (a decline is a visible voice against, not a silent
        // wait); the terminal Rejected keeps naming its tipping decliner
        // via declined_by/declined_at below
        for v in &mut votes {
            if p.decliners.contains(&v.member) {
                v.vote = VoteState::Declined;
            }
        }
        if p.state == ProposalState::Rejected && !p.declined_by.is_empty() {
            for v in &mut votes {
                if v.member == p.declined_by {
                    v.vote = VoteState::Declined;
                }
            }
        }
        // an open vote may sit in this node's inbound hold (field 2026-12-04)
        if p.state == ProposalState::Proposed {
            let held = self.inbound_held_seats();
            for v in &mut votes {
                v.held = v.vote == VoteState::Open && (held.contains(&v.member) || (disk_wait && v.member == me));
            }
        }
        ProposalView {
            id: ProposalId(id),
            surface: p.surface,
            payload: p.payload.clone(),
            approvals,
            threshold: self.threshold(),
            state: p.state,
            approved_by_me,
            declined_by_me: p.decliners.iter().any(|d| d == &me),
            current,
            proposed,
            votes,
            applied_at: p.applied_at,
            declined_at: p.declined_at,
            declined_by: p.declined_by.clone(),
            by: p.by.clone(),
            // reader-relative ownership (the "pull back" visibility gate);
            // "" never matches — an unknown proposer is nobody's
            mine: !p.by.is_empty() && p.by == me,
            superseded: p.superseded,
            superseded_kind: p.superseded_kind,
            withdrawn: p.withdrawn,
            pending_completion: p.pending_completion,
            sealing: self.chain.seal_held.contains(&id) && !self.chain_behind(),
            void: match (p.surface, p.state) {
                (Surface::Quests, ProposalState::Applied) => self.board_void(id),
                (Surface::Consulate, ProposalState::Applied) => match self.consulate_effect(id) {
                    Some(molt_core::consulate::Effect::Void(why)) => Some(why.to_string()),
                    _ => None,
                },
                (Surface::Diplomacy, ProposalState::Applied) => match self.diplomacy_effect(id) {
                    Some(molt_core::diplomacy::Effect::Void(why)) => Some(why.to_string()),
                    _ => None,
                },
                _ => None,
            },
            advisories: if p.surface == Surface::Quests && p.state == ProposalState::Proposed {
                self.board_advisories(&p.payload)
            } else {
                Vec::new()
            },
            rendered: match (p.surface, p.state) {
                (Surface::Quests, ProposalState::Proposed) => self.board_rendered(&p.payload),
                // a decided version keeps the line naming the one it replaced
                (Surface::Quests, _) => molt_core::board_review::replaces_line(&p.payload).into_iter().collect(),
                _ => Vec::new(),
            },
            moot: (p.state == ProposalState::Proposed)
                .then(|| self.vote_moot(p.surface, &p.payload))
                .flatten(),
            precheck: self.dip_vote_checked(p),
            hold: if disk_wait {
                Some(crate::chain::DISK_WAIT.to_string())
            } else {
                (p.state == ProposalState::Proposed).then(|| self.restore_hold(id)).flatten().map(str::to_string)
            },
            hold_overridden: self.restore_overridden(id),
            hold_heard_secs: (p.state == ProposalState::Proposed).then(|| self.restore_hold_heard_secs(id)).flatten(),
            hold_locked: p.state == ProposalState::Proposed
                && self.restore_hold(id) == Some(crate::chain::SEAT_STILL_ACTIVE)
                && self.restore_override_locked(),
            sole_files: self.restore_sole_files(p),
        }
    }

    /// Why THIS seat can never approve an open card: the lasting refusals
    /// of the approve door. A card that cannot take effect at all is
    /// superseded instead (wiki, vault, wallet).
    fn vote_moot(&self, surface: Surface, payload: &Value) -> Option<String> {
        match surface {
            Surface::Files => self.files_vote_moot(payload).map(str::to_string),
            Surface::Organization => self.vault_enable_refusal(surface, payload).map(|_| "no_vault".to_string()),
            Surface::Consulate => self.consulate_moot(payload),
            Surface::Diplomacy => self.diplomacy_moot(payload),
            _ => None,
        }
    }

    /// Gap 6: why this seat holds open restore card `id` (`None` for its
    /// own seat's card: it never signs that one).
    fn restore_hold(&self, id: u64) -> Option<&'static str> {
        let change = self.chain.proposal_changes.get(&id)?;
        let molt_core::ChainChange::Membership { op: molt_core::MembershipOp::Restored, member, .. } = change else {
            return None;
        };
        if *member == self.member() {
            return None;
        }
        self.restore_gate_here(id, change, member)
    }

    /// Gap 6: while this seat holds card `id` for `seat still active`, how
    /// long ago it last heard that seat.
    fn restore_hold_heard_secs(&self, id: u64) -> Option<u64> {
        if self.restore_hold(id) != Some(crate::chain::SEAT_STILL_ACTIVE) {
            return None;
        }
        let Some(molt_core::ChainChange::Membership { member, .. }) = self.chain.proposal_changes.get(&id) else {
            return None;
        };
        Some(self.presence_now().saturating_sub(self.restore_heard_at(member)))
    }

    /// The republic's EFFECTIVE display state: fold the applied
    /// Organization log (the applied values ARE the raw proposal payloads,
    /// last write per op wins) over the ratified genesis. Wire arrivals are
    /// not re-validated here, so the fold is defensive: an unparseable
    /// retention keeps the previous window, an empty name keeps the
    /// previous name.
    pub(crate) fn org_effective(&self) -> OrgEffective {
        let mut eff = OrgEffective {
            name: self.replica.as_ref().map(|r| r.name.clone()).unwrap_or_default(),
            agenda: self.replica.as_ref().map(|r| r.agenda.clone()).unwrap_or_default(),
            retention_days: molt_core::default_chat_retention_days(),
            thread_retention_days: molt_core::default_thread_retention_days(),
            image: String::new(),
            relays: self.ratified_relays().join(" "),
            // the standalone union fold (baseline ∪ applied edits) — kept
            // out of the entry loop below so gates and readers share ONE rule
            features: self.effective_features().join(" "),
        };
        // fold over the BORROWED applied entries (never clone — a `set_image`
        // entry carries the base64 image, so cloning the log here would copy
        // hundreds of KB on every read; we only read a couple of fields)
        for v in self.applied_org_entries() {
            let value = v.get("value").and_then(Value::as_str).unwrap_or_default();
            match v.get("op").and_then(Value::as_str) {
                Some("set_name") => {
                    let name = value.trim();
                    if !name.is_empty() {
                        eff.name = name.to_string();
                    }
                }
                Some("set_charter") => eff.agenda = value.to_string(),
                Some("set_chat_retention") => {
                    if let Some(days) = parse_retention_days(value) {
                        eff.retention_days = days;
                    }
                }
                Some("set_thread_retention") => {
                    if let Some(days) = parse_retention_days(value) {
                        eff.thread_retention_days = days;
                    }
                }
                Some("set_image") => {
                    // an applied set_image ALWAYS carries decodable bytes ≤
                    // the cap (validate_org_payload gates local proposals;
                    // the cmd_net_delivered guard drops undecodable/oversized
                    // peer ones), so a cheap non-empty check suffices and
                    // matches sync_logo_file — with a storage dir the
                    // reference is the materialized logo file, else (session
                    // only) the display value
                    let has_bytes =
                        v.get("bytes_b64").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
                    eff.image = match (&self.active, has_bytes) {
                        (Some(active), true) => active
                            .dir
                            .join(format!("logo.{}", logo_ext(value)))
                            .display()
                            .to_string(),
                        _ => value.to_string(),
                    };
                }
                Some("remove_image") => eff.image.clear(),
                // the shared R6 fold rule: an empty OR zero-overlap edit
                // keeps the pool (make-before-break at the fold)
                Some("set_relays") => {
                    let mut pool: Vec<String> =
                        eff.relays.split_whitespace().map(str::to_string).collect();
                    Self::fold_pool_edit(&mut pool, value);
                    eff.relays = pool.join(" ");
                }
                _ => {}
            }
        }
        eff
    }

    /// E-R waiting: `(proposal id, height)` of each shorter window applied
    /// above `F` (a longer one applies at once).
    pub(crate) fn retention_waiting(&self) -> Vec<(u64, u64)> {
        let (f, head) = (self.final_height(), self.org_effective());
        let (chat, thread) = self.retention_at_final();
        [("set_chat_retention", head.retention_days < chat), ("set_thread_retention", head.thread_retention_days < thread)]
            .into_iter()
            .filter(|(_, shorter)| *shorter)
            .filter_map(|(op, _)| {
                self.chain.blocks.iter().rev().take_while(|b| b.height > f).find_map(|b| match &b.change {
                    molt_core::ChainChange::Applied { proposal_id, surface: Surface::Organization, payload }
                        if payload.get("op").and_then(Value::as_str) == Some(op) =>
                    {
                        Some((*proposal_id, b.height))
                    }
                    _ => None,
                })
            })
            .collect()
    }

    /// `(chat days, thread days)` folded at the status `F` (R included):
    /// what the listing compares against, so a window that took effect is
    /// not listed again (`docs_archive/chain/effect_gate_plan.md` E-R).
    pub(crate) fn retention_at_final(&self) -> (u64, u64) {
        self.retention_folded_at(self.final_height())
    }

    /// The same folded at the firing `F`: the physical cut, a recurring
    /// irreversible effect, never reads R.
    pub(crate) fn retention_at_fire(&self) -> (u64, u64) {
        self.retention_folded_at(self.fire_height())
    }

    fn retention_folded_at(&self, f: u64) -> (u64, u64) {
        let open: std::collections::HashSet<u64> = self
            .chain
            .blocks
            .iter()
            .rev()
            .take_while(|b| b.height > f)
            .filter_map(|b| match &b.change {
                molt_core::ChainChange::Applied { proposal_id, surface: Surface::Organization, .. } => Some(*proposal_id),
                _ => None,
            })
            .collect();
        let legacy = self.applied.get(&Surface::Organization).into_iter().flatten();
        let chain = self.chain.applied.get(&Surface::Organization).into_iter().flatten();
        let mut out = (molt_core::default_chat_retention_days(), molt_core::default_thread_retention_days());
        for (_, v) in legacy.chain(chain.filter(|(id, _)| !id.is_some_and(|id| open.contains(&id)))) {
            let days = v.get("value").and_then(Value::as_str).and_then(parse_retention_days);
            match (v.get("op").and_then(Value::as_str), days) {
                (Some("set_chat_retention"), Some(d)) => out.0 = d,
                (Some("set_thread_retention"), Some(d)) => out.1 = d,
                _ => {}
            }
        }
        out
    }

    /// The EFFECTIVE per-member profile state: fold the applied
    /// Organization log for the member-profile ops, last write per seat and
    /// field (`member_profiles_plan.md` §4). Only members with something
    /// applied appear.
    ///
    /// Borrowed like [`State::org_effective`]'s fold — a `set_member_image`
    /// entry carries the base64 picture, so nothing here clones a payload.
    pub(crate) fn member_profiles(&self) -> std::collections::BTreeMap<&str, MemberProfile<'_>> {
        let mut out: std::collections::BTreeMap<&str, MemberProfile<'_>> =
            std::collections::BTreeMap::new();
        for v in self.applied_org_entries() {
            let Some(member) = v.get("member").and_then(Value::as_str).filter(|m| !m.is_empty())
            else {
                continue;
            };
            let op = v.get("op").and_then(Value::as_str).unwrap_or_default();
            if !matches!(op, "set_member_image" | "remove_member_image" | "set_member_desc") {
                continue;
            }
            let value = v.get("value").and_then(Value::as_str).unwrap_or_default();
            let entry = out.entry(member).or_default();
            match op {
                // the org image rule, per seat: with a storage dir the
                // reference is the materialized avatar file (what
                // `sync_avatar_files` writes), else the display value
                "set_member_image" => {
                    let has_bytes = v
                        .get("bytes_b64")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                    entry.image = match (&self.active, has_bytes) {
                        (Some(active), true) => active
                            .dir
                            .join(avatar_file_name(member, value))
                            .display()
                            .to_string(),
                        _ => value.to_string(),
                    };
                }
                "remove_member_image" => entry.image.clear(),
                _ => entry.desc = value,
            }
        }
        out
    }

    /// The Ist-Stand of a member-profile proposal: the targeted seat's
    /// applied picture reference or description. `None` for every other op,
    /// so [`change_summary`]'s org rule stays the one rule.
    pub(crate) fn member_profile_current(
        &self,
        p: &molt_core::ProposalRecord,
    ) -> Option<String> {
        if p.surface != Surface::Organization || !is_member_profile_op(&p.payload) {
            return None;
        }
        let member = p.payload.get("member").and_then(Value::as_str)?;
        let profiles = self.member_profiles();
        let profile = profiles.get(member);
        Some(match p.payload.get("op").and_then(Value::as_str) {
            Some("set_member_desc") => {
                profile.map(|x| x.desc.to_string()).unwrap_or_default()
            }
            _ => profile.map(|x| x.image.clone()).unwrap_or_default(),
        })
    }

    /// The applied Organization entries, BORROWED (single-operator projection
    /// then the chain projection — one is always empty for a workspace). No
    /// clone: callers only read `op`/`value`/`bytes_b64` fields.
    pub(crate) fn applied_org_entries(&self) -> impl DoubleEndedIterator<Item = &Value> {
        self.applied
            .get(&Surface::Organization)
            .into_iter()
            .flatten()
            .chain(self.chain.applied.get(&Surface::Organization).into_iter().flatten())
            .map(|(_, v)| v)
    }

    /// The instant before which chat content ages out of the read contract:
    /// `now - effective retention`. A timestamp of 0 (legacy/unknown age)
    /// is always kept — unknown must not silently vanish.
    pub(crate) fn chat_retention_cutoff(&self) -> u64 {
        crate::now_secs().saturating_sub(self.org_effective().retention_days * 86_400)
    }

    /// THE retention predicate: has `ts` aged out of the read contract at
    /// `cutoff`? One definition for the bulk filter (the `None` arm of
    /// [`chat_view_admits`], behind [`State::chat_visible`]) and the point
    /// checks (download of a share, serving a fetch request), so they
    /// cannot drift. ts 0 = unknown age, never expires.
    pub(crate) fn aged_out_at(cutoff: u64, ts: u64) -> bool {
        ts != 0 && ts < cutoff
    }

}

/// The retention read-filter boundary, a pure function of the message
/// timestamp, `now` and the effective window (explicit `now` so tests pin
/// it, like the `*_label_at` helpers).
///
/// ONE window, no sub-split: everything inside the retention window is
/// visible, everything past it is gone ("deleted"), and a timestamp of 0
/// (legacy/unknown age) is always kept. The window used to be halved into a
/// General and an Archive view, which meant a conversation older than half a
/// window — 3.5 days by default — silently left the chat the user was
/// looking at. Delegates to [`State::aged_out_at`], the same predicate the
/// share-expiry point checks, so the two cannot drift.
pub(crate) fn chat_view_admits(ts: u64, now: u64, retention_days: u64) -> bool {
    let cutoff = now.saturating_sub(retention_days * 86_400);
    !State::aged_out_at(cutoff, ts)
}

impl State {
    /// The chat messages the read contract exposes: "delete chat after N
    /// days" is engine semantics (co-equality — GUI and MCP see the same),
    /// so a message older than the effective window is hidden from EVERY
    /// chat-derived view (the log, uploads, member upload counts, channel
    /// counts) — not just the chat pane. ts 0 (unknown age) is always kept;
    /// physical log pruning is a separate follow-up. One boundary source of
    /// truth: this is [`chat_view_admits`] with no view.
    pub(crate) fn chat_visible(&self) -> impl Iterator<Item = &molt_core::ChatMessage> {
        self.chat_visible_in(None)
    }

    /// [`State::chat_visible`] narrowed to one read slice — the contract
    /// behind `ReadState { view }`, shared by GUI and MCP (co-equality).
    ///
    /// The only slice is `"unread"` (`molt_core::CHAT_READ_SLICES`), and it
    /// is POSITION-scoped rather than time-scoped: the whole retention
    /// window, then only what sits after this channel's read cursor. Any
    /// other value — including the nav view `"today"` — is the plain window.
    pub(crate) fn chat_visible_in<'a>(
        &'a self,
        view: Option<&'a str>,
    ) -> impl Iterator<Item = &'a molt_core::ChatMessage> + 'a {
        let now = crate::now_secs();
        let eff = self.org_effective();
        let days = eff.retention_days;
        let lives = self.thread_lives_with(eff.thread_retention_days);
        let unread = view == Some("unread");
        let requests = self.request_chats();
        self.chat
            .iter()
            .filter(move |m| match hold(requests.as_ref(), &m.channel) {
                Hold::Keep => true,
                Hold::Gone => false,
                Hold::Ordinary => chat_view_admits(m.ts, now, days) && !self.thread_hides(&lives, m, now),
            })
            .filter(move |m| !unread || self.chat_msg_unread(m))
    }

    /// Compute display stamps in arrival order so undated rows stay with
    /// their predecessor, including when that predecessor is already read.
    pub(crate) fn stamped_chat<'a>(
        &'a self,
        channel: Option<&'a ChannelRef>,
    ) -> impl Iterator<Item = (u64, &'a molt_core::ChatMessage)> + 'a {
        self.chat_visible()
            .filter(move |m| channel.map_or(true, |c| &m.channel == c))
            .scan(0, |stamp, m| {
                if m.ts != 0 {
                    *stamp = m.ts;
                }
                Some((*stamp, m))
            })
    }

    /// THE Shared-Memory base (shared_memory_real.md): the deterministic
    /// fold of the applied wiki_patch payloads in chain order over the
    /// empty founding tree. Served through the fold CACHE
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.1): one code path still
    /// decides the tree — the cache only decides how often it is recomputed.
    ///
    /// # Errors
    /// Base-pending (K6): the republic committed to a folded base this
    /// node does not hold yet.
    pub(crate) fn wiki_tree(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, MoltError> {
        Ok(self.wiki_base()?.0.into_owned())
    }

    /// One surface's applied payloads BY REFERENCE, in fold order: the
    /// legacy log first, then the chain's — the concat
    /// [`State::applied_values`] builds, without its clone. Not for chat,
    /// whose log is synthesized rather than stored.
    pub(crate) fn applied_payloads(&self, surface: Surface) -> impl Iterator<Item = &Value> {
        self.applied_entries(surface).map(|(_, v)| v)
    }

    /// [`Self::applied_payloads`] with the proposal id each entry came from.
    pub(crate) fn applied_entries(&self, surface: Surface) -> impl Iterator<Item = (Option<u64>, &Value)> {
        debug_assert!(surface != Surface::Chat, "chat has no stored applied log");
        self.applied
            .get(&surface)
            .into_iter()
            .flatten()
            .chain(self.chain.applied.get(&surface).into_iter().flatten())
            .map(|(id, v)| (*id, v))
    }

    /// [`Command::WikiList`]: one page of the folded base, metadata only
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.3). Paths are sorted, so
    /// a prefix selects a contiguous run and the cursor is just the last
    /// path handed out.
    pub(crate) fn cmd_wiki_list(
        &mut self,
        prefix: Option<String>,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_cache();
        let page = wiki_page_size(limit);
        // a folder, not a string prefix: `people` must not also return
        // `peopleX/foo.md`, which is what the tool description promises
        let prefix = match prefix.unwrap_or_default() {
            p if p.is_empty() || p.ends_with('/') => p,
            p => format!("{p}/"),
        };
        let (tree, wiki_rev) = self.wiki_base()?;
        let total = u64::try_from(
            tree.range(prefix.clone()..)
                .take_while(|(p, _)| p.starts_with(&prefix))
                .count(),
        )
        .unwrap_or(u64::MAX);
        let lower = match &cursor {
            Some(c) => std::ops::Bound::Excluded(c.clone()),
            None => std::ops::Bound::Included(prefix.clone()),
        };
        let mut docs: Vec<molt_core::WikiDocMeta> = Vec::new();
        let mut next_cursor = None;
        for (path, content) in tree.range((lower, std::ops::Bound::Unbounded)) {
            if !path.starts_with(&prefix) {
                break;
            }
            if docs.len() == page {
                next_cursor = docs.last().map(|d| d.path.clone());
                break;
            }
            docs.push(molt_core::WikiDocMeta {
                path: path.clone(),
                bytes: u64::try_from(content.len()).unwrap_or(u64::MAX),
                title: (path != ONTOLOGY).then(|| wiki_index::front_matter::title(content)).flatten(),
                kind: (path != ONTOLOGY).then(|| wiki_index::front_matter::kind_of(content)).flatten(),
            });
        }
        Ok(Reply::WikiList {
            docs,
            next_cursor,
            total,
            wiki_rev,
        })
    }

    /// [`Command::WikiGet`]: one document, in full (§4.3). An unknown path
    /// is an error — an empty document would read like a real one.
    pub(crate) fn cmd_wiki_get(&mut self, path: String) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_cache();
        let (tree, wiki_rev) = self.wiki_base()?;
        let Some(content) = tree.get(&path) else {
            return Err(MoltError::BadPayload(format!("no such document: {path}")));
        };
        let props = match wiki_index::front_matter::properties(content).0 {
            Some(map) if path != ONTOLOGY => Value::Object(map),
            _ => Value::Null,
        };
        let count = |list: Option<&Vec<wiki_index::graph::Edge>>| {
            u32::try_from(list.map_or(0, Vec::len)).unwrap_or(u32::MAX)
        };
        // the DOCUMENT never waits on the index - only its link counts do,
        // and `None` says so rather than claiming zero
        let (links_out, links_in) = match self.wiki_graph.as_ref() {
            Some(g) => (
                Some(count(g.out.get(&path))),
                Some(count(g.inn.get(&path))),
            ),
            None => (None, None),
        };
        let files = self.wiki_file_refs(content);
        let (head, base) = self.measured_at();
        Ok(Reply::WikiDocument {
            path: path.clone(),
            content: content.clone(),
            wiki_rev,
            props,
            links_out,
            links_in,
            files,
            head,
            base,
        })
    }

    /// WHICH chain this read was measured on (R10): the head height and
    /// the folded base behind the tree. Two seats at different heights
    /// honestly answer different hygiene - without this the difference
    /// reads as a bug.
    fn measured_at(&self) -> (u64, Option<String>) {
        (
            self.chain.head.as_ref().map(|h| h.height).unwrap_or(0),
            self.wiki_cache.as_ref().and_then(|c| c.base.clone()),
        )
    }

    /// Every DISTINCT `upload:` reference of a page with what it names
    /// today (`wiki_files_and_images.md` §3.7), in document order. A page
    /// without one never builds the uploads table.
    fn wiki_file_refs(&self, content: &str) -> Vec<molt_core::WikiFileRef> {
        let refs = molt_core::wiki_refs::file_refs(content);
        if refs.is_empty() {
            return Vec::new();
        }
        let rows = self.uploads_shown();
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for r in refs {
            if !seen.insert(r.hex.clone()) {
                continue;
            }
            let (name, state) = self.upload_ref_state(&rows, &r.hex);
            out.push(molt_core::WikiFileRef {
                hex: r.hex,
                name,
                state: state.to_string(),
            });
        }
        out
    }

    /// The share's name (`""` when none) and the ONE word the agent reads
    /// give a reference. `rows` is one `uploads_view()` for the whole
    /// pass - a health run over 100 pages must not rebuild the table per
    /// reference. A malformed hex resolves to nothing, like a prefix no
    /// file carries.
    fn upload_ref_state(&self, rows: &[UploadView], hex: &str) -> (String, &'static str) {
        if !molt_core::wiki_refs::valid_hex(hex) {
            return (String::new(), "unknown");
        }
        let r = self.resolve_upload_in(rows, hex);
        let name = r.upload.as_ref().map(|u| u.name.clone()).unwrap_or_default();
        (name, upload_ref_state_word(&r))
    }

    /// [`Command::WikiLinks`] (§4.5): one document's edges, in either
    /// direction, optionally narrowed to one predicate.
    pub(crate) fn cmd_wiki_links(
        &mut self,
        path: String,
        direction: Option<String>,
        predicate: Option<String>,
        limit: u32,
        cursor: u32,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        let dir = direction.unwrap_or_else(|| "both".to_string());
        if !matches!(dir.as_str(), "out" | "in" | "both") {
            return Err(MoltError::BadPayload(format!(
                "direction is out, in or both - not `{dir}`"
            )));
        }
        self.refresh_wiki_graph();
        if self.wiki_graph.is_none() {
            self.spawn_wiki_index_build();
            return Err(self.index_building());
        }
        let page = wiki_page_size(limit);
        let wiki_rev = self.wiki_base()?.1;
        let graph = self.wiki_graph_held()?;
        if !graph.docs.contains_key(&path) {
            return Err(MoltError::BadPayload(format!("no such document: {path}")));
        }
        let mut edges: Vec<molt_core::WikiEdge> = Vec::new();
        let mut take = |side: &str, list: Option<&Vec<wiki_index::graph::Edge>>| {
            for e in list.into_iter().flatten() {
                if predicate
                    .as_ref()
                    .is_some_and(|p| e.predicate.as_deref() != Some(p.as_str()))
                {
                    continue;
                }
                edges.push(molt_core::WikiEdge {
                    path: e.to.clone(),
                    predicate: e.predicate.clone(),
                    header: e.header,
                    direction: side.to_string(),
                });
            }
        };
        if dir != "in" {
            take("out", graph.out.get(&path));
        }
        if dir != "out" {
            take("in", graph.inn.get(&path));
        }
        let start = usize::try_from(cursor).unwrap_or(0);
        let rest = edges.len().saturating_sub(start);
        let page = page.min(rest);
        let next_cursor = (start + page < edges.len())
            .then(|| u32::try_from(start + page).unwrap_or(u32::MAX));
        let edges = edges.into_iter().skip(start).take(page).collect();
        Ok(Reply::WikiLinks {
            edges,
            next_cursor,
            index_rev: wiki_rev,
            wiki_rev,
        })
    }

    /// [`Command::WikiNeighbors`] (§4.5): what is one or two hops away -
    /// or, under one predicate, everything it reaches.
    pub(crate) fn cmd_wiki_neighbors(
        &mut self,
        path: String,
        depth: u32,
        limit: u32,
        predicate: Option<String>,
        direction: Option<String>,
        transitive: bool,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        let dir = direction.unwrap_or_else(|| "both".to_string());
        if !matches!(dir.as_str(), "out" | "in" | "both") {
            return Err(MoltError::BadPayload(format!(
                "direction is out, in or both - not `{dir}`"
            )));
        }
        // a closure over "some relation" is not a question: the republic
        // declares no vocabulary, so the caller has to name the one
        if transitive && predicate.is_none() {
            return Err(MoltError::BadPayload(
                "transitive needs a predicate - name the relation to close".to_string(),
            ));
        }
        self.refresh_wiki_graph();
        if self.wiki_graph.is_none() {
            self.spawn_wiki_index_build();
            // E4 (R7): empty AND saying why, rather than a hard error
            let wiki_rev = self.wiki_base()?.1;
            return Ok(Reply::WikiNeighbors {
                docs: Vec::new(),
                capped: false,
                index_rev: 0,
                wiki_rev,
                index_building: true,
            });
        }
        let depth = match depth {
            0 => 1,
            n => n.min(2),
        };
        let cap = usize::try_from(match limit {
            0 => WIKI_NEIGHBOR_CAP,
            n => n.min(WIKI_NEIGHBOR_CAP),
        })
        .unwrap_or(500);
        let wiki_rev = self.wiki_base()?.1;
        let graph = self.wiki_graph_held()?;
        if !graph.docs.contains_key(&path) {
            return Err(MoltError::BadPayload(format!("no such document: {path}")));
        }
        let walk = wiki_index::graph::Walk {
            depth,
            out: dir != "in",
            inn: dir != "out",
            predicate: predicate.as_deref(),
            transitive,
            cap,
        };
        let (reached, capped) = graph.neighbors(&path, &walk);
        let docs = reached
            .into_iter()
            .map(|r| molt_core::WikiNeighbor {
                path: r.path,
                distance: r.distance,
                predicate: r.predicate,
                direction: r.direction.to_string(),
                via: r.via,
            })
            .collect();
        Ok(Reply::WikiNeighbors {
            docs,
            capped,
            index_rev: wiki_rev,
            wiki_rev,
            index_building: false,
        })
    }

    /// Note what an applied Memory entry changed, for the link graph:
    /// named paths are re-parsed on the next graph read, an unnamed change
    /// (a non-patch payload) drops the graph.
    pub(crate) fn note_wiki_change(
        &mut self,
        moved: Option<&std::collections::BTreeSet<String>>,
    ) {
        match moved {
            Some(paths) => {
                self.wiki_graph_dirty.extend(paths.iter().cloned());
                self.wiki_search_dirty.extend(paths.iter().cloned());
                self.meaning.dirty.extend(paths.iter().cloned());
            }
            None => {
                self.wiki_graph = None;
                self.wiki_graph_dirty.clear();
                self.wiki_search = None;
                self.wiki_search_dirty.clear();
                self.meaning.drop_vectors();
            }
        }
    }

    /// The search index's per-patch update, ON the actor - the full build
    /// is off-actor, like the graph's.
    pub(crate) fn refresh_wiki_search(&mut self) -> Result<(), MoltError> {
        self.refresh_wiki_cache();
        let epoch = self.applied_epoch;
        if self.wiki_search.is_some() && self.wiki_search_epoch != epoch {
            self.wiki_search = None;
        }
        let dirty = std::mem::take(&mut self.wiki_search_dirty);
        if self.wiki_search.is_none() || dirty.is_empty() {
            return Ok(());
        }
        let cache = self.wiki_cache.take();
        let tree = match cache.as_ref() {
            Some(c) => &c.tree,
            None => &std::collections::BTreeMap::new(),
        };
        let outcome = match self.wiki_search.as_mut() {
            Some(s) => s.update(tree, &dirty),
            None => Ok(()),
        };
        self.wiki_cache = cache;
        if outcome.is_err() {
            // a half-written index must not keep answering; the next read
            // starts a fresh build
            self.wiki_search = None;
        }
        outcome.map_err(|e| MoltError::Engine(format!("wiki index: {e}")))
    }

    /// [`Command::WikiProps`]: what this republic's documents actually
    /// say - usage. The answer a human needs before writing a relation;
    /// the schema it is compared against is `ontology.yaml`.
    ///
    /// Inline predicates ride the graph's own inventory rather than a
    /// second pass here: the pairs are collected where the body is parsed,
    /// so a header key and the same predicate written in prose land in ONE
    /// bucket and their counts add (`wiki_index::graph::reparse`).
    pub(crate) fn cmd_wiki_props(&mut self) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_graph();
        if self.wiki_graph.is_none() {
            self.spawn_wiki_index_build();
            return Err(self.index_building());
        }
        let index_rev = self.wiki_base()?.1;
        let graph = self.wiki_graph_held()?;
        let keys = graph
            .inventory
            .iter()
            .map(|(key, values)| {
                let mut values: Vec<molt_core::WikiPropValue> = values
                    .iter()
                    .map(|(value, count)| molt_core::WikiPropValue {
                        value: value.clone(),
                        count: u64::from(*count),
                    })
                    .collect();
                // most common first, then alphabetical - a stable order a
                // human can learn
                values.sort_by(|a, b| b.count.cmp(&a.count).then(a.value.cmp(&b.value)));
                molt_core::WikiPropKey {
                    key: key.clone(),
                    values,
                }
            })
            .collect();
        Ok(Reply::WikiProps { keys, index_rev })
    }

    /// [`molt_core::SessionView::wiki_search`].
    pub(crate) fn wiki_search_view(&self) -> molt_core::WikiSearchView {
        let settings = &self.session.settings;
        let (index_state, (index_pages, index_bytes)) = match self.wiki_search.as_ref() {
            Some(s) => ("ready", s.stats()),
            None if self.wiki_index_building.is_some() => ("building", (0, 0)),
            None => ("off", (0, 0)),
        };
        molt_core::WikiSearchView {
            agent_search: settings.wiki_agent_search,
            semantic: settings.wiki_semantic,
            index_state: index_state.to_string(),
            index_pages,
            index_bytes,
            model: self.wiki_model_view(),
            vectors_bytes: self.meaning.vectors.as_ref().map_or(0, wiki_index::semantic::Vectors::ram_bytes),
        }
    }

    /// The agent search tools and options need `[wiki] agent_search`
    /// (`wiki_search.md` §5).
    pub(crate) fn require_agent_search(&self) -> Result<(), MoltError> {
        if self.session.settings.wiki_agent_search {
            Ok(())
        } else {
            Err(MoltError::AgentSearchOff)
        }
    }

    /// [`Command::WikiSearch`] (§4.6); with `options` the agent search
    /// (`wiki_search.md` §7).
    #[allow(clippy::too_many_arguments)] // mirrors the Command's own field set
    pub(crate) fn cmd_wiki_search(
        &mut self,
        query: String,
        tags: Vec<String>,
        kind: Option<String>,
        folder: Option<String>,
        props: Vec<(String, String)>,
        limit: u32,
        cursor: u32,
        options: Option<molt_core::WikiSearchOptions>,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        let rich = options.is_some();
        let opts = options.unwrap_or_default();
        if rich {
            self.require_agent_search()?;
        }
        let meaning = match opts.mode.as_deref() {
            None | Some("lexical") => None,
            Some("semantic") => Some(wiki_index::semantic::Mode::Semantic),
            Some("hybrid") => Some(wiki_index::semantic::Mode::Hybrid),
            Some(m) => return Err(MoltError::BadPayload(format!("mode: lexical | semantic | hybrid, not {m}"))),
        };
        let model = match meaning {
            Some(_) => Some(self.meaning_model()?),
            None => None,
        };
        let lang = match opts.lang.as_deref() {
            None => None,
            Some("de") => Some(wiki_index::analysis::Lang::De),
            Some("en") => Some(wiki_index::analysis::Lang::En),
            Some(l) => return Err(MoltError::BadPayload(format!("lang: de | en, not {l}"))),
        };
        if let Some(f) = opts.fields.iter().find(|f| !wiki_index::search::FIELD_NAMES.contains(&f.as_str())) {
            return Err(MoltError::BadPayload(format!(
                "fields: {}, not {f}",
                wiki_index::search::FIELD_NAMES.join(" | ")
            )));
        }
        self.refresh_wiki_search()?;
        let paths = match &opts.relation {
            None => None,
            Some(rel) => {
                self.refresh_wiki_graph();
                if self.wiki_graph.is_none() {
                    self.spawn_wiki_index_build();
                    return Err(self.index_building());
                }
                let graph = self.wiki_graph_held()?;
                Some(
                    graph
                        .inn
                        .get(&rel.target)
                        .into_iter()
                        .flatten()
                        .filter(|e| rel.predicate.is_none() || e.predicate == rel.predicate)
                        .map(|e| e.to.clone())
                        .collect(),
                )
            }
        };
        if self.wiki_search.is_none() {
            self.spawn_wiki_index_build();
            // E4 (R7): empty AND saying why, rather than a hard error
            let wiki_rev = self.wiki_base()?.1;
            return Ok(Reply::WikiSearch {
                hits: Vec::new(),
                next_cursor: None,
                index_rev: 0,
                wiki_rev,
                index_building: true,
                page_cursor: None,
            });
        }
        let mut page = wiki_page_size(limit);
        let wiki_rev = self.wiki_base()?.1;
        let mut start = usize::try_from(cursor).unwrap_or(0);
        if rich {
            page = page.min(usize::try_from(molt_core::WIKI_AGENT_HITS_MAX).unwrap_or(50));
            if let Some(c) = &opts.cursor {
                start = page_cursor_offset(c, wiki_rev)?;
            }
        }
        let index = self
            .wiki_search
            .as_ref()
            .ok_or_else(|| MoltError::Engine("the wiki index is unavailable".to_string()))?;
        let filters = wiki_index::search::Filters {
            tags,
            kind,
            folder,
            props,
            paths,
            fields: opts.fields,
            lang,
        };
        let query_err = |e: tantivy::TantivyError| MoltError::BadPayload(format!("query: {e}"));
        let mut meaning_of: std::collections::BTreeMap<String, (Option<u32>, Option<wiki_index::semantic::Chunk>)> =
            std::collections::BTreeMap::new();
        let (hits, more) = match (meaning, model) {
            (Some(mode), Some(model)) => {
                wiki_index::search::check_query_shape(&query).map_err(query_err)?;
                let lexical = match mode {
                    wiki_index::semantic::Mode::Hybrid => {
                        index.search(&query, &filters, wiki_index::semantic::DEPTH, 0).map_err(query_err)?.0
                    }
                    wiki_index::semantic::Mode::Semantic => Vec::new(),
                };
                let allowed = index.paths_matching(&filters).map_err(query_err)?;
                let lex_paths: Vec<String> = lexical.iter().map(|h| h.path.clone()).collect();
                let Some(fused) = self.meaning_ranking(mode, model, &query, &lex_paths, allowed.as_ref()) else {
                    let wiki_rev = self.wiki_base()?.1;
                    return Ok(Reply::WikiSearch {
                        hits: Vec::new(),
                        next_cursor: None,
                        index_rev: wiki_rev,
                        wiki_rev,
                        index_building: true,
                        page_cursor: None,
                    });
                };
                let more = fused.len() > start.saturating_add(page);
                let tree = self.wiki_base()?.0;
                let mut lexical: std::collections::BTreeMap<String, wiki_index::search::Hit> =
                    lexical.into_iter().map(|h| (h.path.clone(), h)).collect();
                let hits = fused
                    .into_iter()
                    .skip(start)
                    .take(page)
                    .map(|f| {
                        let content = tree.get(&f.path).map(String::as_str).unwrap_or_default();
                        let lex = lexical.remove(&f.path);
                        let snippet = match (&lex, &f.chunk) {
                            (Some(h), _) if !h.snippet.is_empty() => h.snippet.clone(),
                            (_, Some(c)) => content.get(c.bytes.clone()).map(meaning_snippet).unwrap_or_default(),
                            _ => String::new(),
                        };
                        meaning_of.insert(f.path.clone(), (f.semantic_rank, f.chunk));
                        wiki_index::search::Hit {
                            title: lex.and_then(|h| h.title).or_else(|| wiki_index::front_matter::title(content)),
                            path: f.path,
                            score: meaning_score(f.score),
                            snippet,
                        }
                    })
                    .collect::<Vec<_>>();
                (hits, more)
            }
            _ => index.search(&query, &filters, page, start).map_err(query_err)?,
        };
        let next = start + hits.len();
        let next_cursor = more.then(|| u32::try_from(next).unwrap_or(u32::MAX));
        let terms = rich.then(|| wiki_index::detail::Terms::of(&query));
        let tree = match &terms {
            Some(_) => Some(self.wiki_base()?.0),
            None => None,
        };
        let hits = hits
            .into_iter()
            .map(|h| {
                let mut hit = molt_core::WikiHit {
                    path: h.path,
                    title: h.title,
                    score: h.score,
                    snippet: h.snippet,
                    section: None,
                    lang: None,
                    why: None,
                    snippets: Vec::new(),
                };
                let content = tree.as_ref().and_then(|t| t.get(&hit.path));
                if let (Some(terms), Some(content)) = (&terms, content) {
                    let d = wiki_index::detail::detail(content, terms, lang);
                    let n = |x: usize| u64::try_from(x).unwrap_or(u64::MAX);
                    hit.section = Some(molt_core::WikiHitSection {
                        heading: d.heading,
                        bytes: [n(d.bytes.start), n(d.bytes.end)],
                    });
                    hit.lang = d.lang.map(|l| wiki_index::detail::code(l).to_string());
                    let (semantic_rank, chunk) = meaning_of.remove(&hit.path).unwrap_or_default();
                    // a hit found by meaning alone shows the section that matched
                    if let (true, Some(c)) = (d.why.is_empty(), chunk) {
                        hit.section = Some(molt_core::WikiHitSection {
                            heading: c.heading,
                            bytes: [n(c.bytes.start), n(c.bytes.end)],
                        });
                    }
                    hit.why = Some(molt_core::WikiWhy { terms: d.why, semantic_rank });
                    hit.snippets = d
                        .snippets
                        .into_iter()
                        .map(|s| molt_core::WikiSnippet {
                            field: "body".to_string(),
                            text: s.text,
                            offsets: s.offsets.into_iter().map(|r| [n(r.start), n(r.end)]).collect(),
                        })
                        .collect();
                }
                hit
            })
            .collect();
        Ok(Reply::WikiSearch {
            hits,
            next_cursor,
            index_rev: wiki_rev,
            wiki_rev,
            index_building: false,
            page_cursor: (rich && more).then(|| format!("r{wiki_rev}:{next}")),
        })
    }

    /// [`Command::WikiRead`] and [`Command::WikiReadMany`]: sections under
    /// one byte cap shared in order. A single read fails on a bad item; of
    /// many, each item carries its own error.
    pub(crate) fn cmd_wiki_read(
        &mut self,
        items: Vec<molt_core::WikiReadItem>,
        max_bytes: u32,
        many: bool,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.require_agent_search()?;
        if items.len() > molt_core::WIKI_READ_MANY_ITEMS {
            return Err(MoltError::BadPayload(format!(
                "at most {} items",
                molt_core::WIKI_READ_MANY_ITEMS
            )));
        }
        self.refresh_wiki_cache();
        let (tree, wiki_rev) = self.wiki_base()?;
        let cap = match max_bytes {
            0 => molt_core::WIKI_READ_DEFAULT,
            // one character at least, so a read always advances
            n => n.clamp(4, molt_core::WIKI_READ_MAX),
        };
        let mut budget = usize::try_from(cap).unwrap_or(0);
        let mut sections = Vec::with_capacity(items.len());
        for item in items {
            let read = match tree.get(&item.path) {
                None => Err(format!("no such document: {}", item.path)),
                Some(content) => wiki_index::detail::read(content, &item.heading, item.bytes, budget),
            };
            match read {
                Ok(r) => {
                    budget -= r.text.len();
                    let n = |x: usize| u64::try_from(x).unwrap_or(u64::MAX);
                    sections.push(molt_core::WikiSectionText {
                        path: item.path,
                        heading: r.heading,
                        bytes: [n(r.bytes.start), n(r.bytes.end)],
                        text: r.text,
                        truncated: r.truncated,
                        error: String::new(),
                    });
                }
                Err(e) if many => sections.push(molt_core::WikiSectionText {
                    path: item.path,
                    error: e,
                    ..Default::default()
                }),
                Err(e) => return Err(MoltError::BadPayload(e)),
            }
        }
        Ok(Reply::WikiSections { sections, wiki_rev })
    }

    /// [`Command::WikiChanges`] (§4.11): what the documents did since a
    /// base revision, for an agent that maintains the wiki.
    ///
    /// The applied entries ARE the history and nothing is stored beside
    /// them - the per-revision record rides the FOLD CACHE (§4.1), so it
    /// is invalidated exactly when the tree is and the read costs
    /// O(entries since `since_rev`) rather than a refold per call.
    pub(crate) fn cmd_wiki_changes(
        &mut self,
        since_rev: u64,
        limit: u32,
        cursor: u32,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_cache();
        let page = wiki_page_size(limit);
        // the cache is empty exactly where the fold refuses, so the refusal
        // is the fold's own and names the missing base (§4.9.6)
        let Some(cache) = self.wiki_cache.as_ref() else {
            return Err(self.wiki_base().err().unwrap_or_else(|| {
                MoltError::Engine("the wiki fold cache is unavailable".to_string())
            }));
        };
        // below the cut the cards answer; above it the cache does. A
        // pre-A3 cut recorded no revision, so what it folded away is
        // unknowable: the floor sits right above it. A window above the
        // cut needs no card parsed; one below it is answered from a memo
        // the fold cache keeps
        let needs_cards = match (cache.base.is_some(), cache.rev_at_cut) {
            (true, Some(at)) if since_rev < at => Some(at),
            _ => None,
        };
        if let Some(at) = needs_cards {
            if cache.below_cut.is_none() {
                let below = self.wiki_history_below_the_cut(at);
                if let Some(c) = self.wiki_cache.as_mut() {
                    c.below_cut = Some(below);
                }
            }
        }
        let Some(cache) = self.wiki_cache.as_ref() else {
            return Err(MoltError::Engine("the wiki fold cache is unavailable".to_string()));
        };
        let wiki_rev = cache.rev;
        let base = cache.base.clone();
        let empty: Vec<crate::WikiRevChanges> = Vec::new();
        let (below, floor): (&[crate::WikiRevChanges], u64) = match (base.is_some(), cache.rev_at_cut) {
            (false, _) => (&empty, 0),
            (true, None) => (&empty, 1),
            (true, Some(_)) if needs_cards.is_none() => (&empty, 0),
            (true, Some(_)) => cache
                .below_cut
                .as_ref()
                .map_or((&empty[..], 0), |(b, f)| (b.as_slice(), *f)),
        };
        let mut changes = coalesce_wiki_changes(below.iter().chain(cache.history.iter()), since_rev);
        // revision first, then path: the order an agent replays them in
        changes.sort_by(|a, b| a.rev.cmp(&b.rev).then_with(|| a.path.cmp(&b.path)));
        let total = u64::try_from(changes.len()).unwrap_or(u64::MAX);
        let start = usize::try_from(cursor).unwrap_or(0);
        let page = page.min(changes.len().saturating_sub(start));
        let next_cursor = (start + page < changes.len())
            .then(|| u32::try_from(start + page).unwrap_or(u32::MAX));
        // below the floor there is a tree and no complete change list - a
        // caller asking from under it, or from a revision this base never
        // reached, is TOLD rather than handed a short answer that reads as
        // complete
        let truncated = since_rev < floor || since_rev > wiki_rev;
        Ok(Reply::WikiChanges {
            changes: changes.into_iter().skip(start).take(page).collect(),
            next_cursor,
            total,
            wiki_rev,
            base,
            truncated,
        })
    }

    /// [`Command::WikiHealth`] (§4.11): the graph's hygiene as ONE read -
    /// what this republic references and does not have, what nothing
    /// points at, and the keys that differ only in case or separator.
    /// Three questions in one call because they are asked together, and
    /// three tools would page three times over the same graph.
    pub(crate) fn cmd_wiki_health(&mut self, limit: u32) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_graph();
        let cap = wiki_page_size(limit);
        let wiki_rev = self.wiki_base()?.1;
        let schema = self.schema_health(cap)?;
        if self.wiki_graph.is_none() {
            self.spawn_wiki_index_build();
            // E4 (R7): a build in flight is a STATE, not a fault - the
            // caller reads `index_building` and asks again, instead of
            // handling an error on the one call that reports faults.
            let (head, base) = self.measured_at();
            return Ok(Reply::WikiHealth {
                dangling: Vec::new(),
                dangling_total: 0,
                orphans: Vec::new(),
                orphans_total: 0,
                key_drift: Vec::new(),
                key_drift_total: 0,
                files: molt_core::WikiFileHealth::default(),
                props_by_type: Vec::new(),
                props_by_type_total: 0,
                direction_outliers: Vec::new(),
                direction_outliers_total: 0,
                schema,
                index_rev: 0,
                wiki_rev,
                head,
                base,
                index_building: true,
            });
        }
        let graph = self.wiki_graph_held()?;
        let dangling = graph.dangling_targets();
        let orphans = graph.orphans();
        let drift = graph.key_drift();
        let by_type = graph.props_by_type();
        let outliers = graph.direction_outliers();
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let files = self.wiki_file_health(cap)?;
        let (head, base) = self.measured_at();
        Ok(Reply::WikiHealth {
            dangling_total: count(dangling.len()),
            dangling: dangling
                .into_iter()
                .take(cap)
                .map(|(name, from)| molt_core::WikiDangling {
                    name,
                    from_total: count(from.len()),
                    from: from.into_iter().take(cap).collect(),
                })
                .collect(),
            orphans_total: count(orphans.len()),
            orphans: orphans.into_iter().take(cap).collect(),
            key_drift_total: count(drift.len()),
            key_drift: drift.into_iter().take(cap).collect(),
            files,
            props_by_type_total: count(by_type.len()),
            props_by_type: by_type
                .into_iter()
                .take(cap)
                .map(|t| molt_core::WikiTypeProps {
                    kind: t.kind,
                    pages: t.pages,
                    keys_total: count(t.keys.len()),
                    keys: t
                        .keys
                        .into_iter()
                        .take(cap)
                        .map(|(key, pages)| molt_core::WikiKeyCount { key, pages })
                        .collect(),
                })
                .collect(),
            direction_outliers_total: count(outliers.len()),
            direction_outliers: outliers
                .into_iter()
                .take(cap)
                .map(|o| molt_core::WikiDirectionOutlier {
                    predicate: o.predicate,
                    subject_type: o.subject_type,
                    object_type: o.object_type,
                    count: o.count,
                    usual: format!("{} -> {}", o.usual.0, o.usual.1),
                    usual_count: o.usual_count,
                    from_total: count(o.from.len()),
                    from: o.from.into_iter().take(cap).collect(),
                })
                .collect(),
            schema,
            index_rev: wiki_rev,
            wiki_rev,
            head,
            base,
            index_building: false,
        })
    }

    /// `ontology.yaml` off the current base, parsed at most once per base.
    pub(crate) fn refresh_ontology(&mut self) -> Result<(), MoltError> {
        let (key, parsed) = {
            let (tree, rev) = self.wiki_base()?;
            let key = (self.applied_epoch, rev);
            if self.ontology.as_ref().is_some_and(|c| c.key == key) {
                return Ok(());
            }
            (key, wiki_index::ontology::of_tree(&tree))
        };
        self.ontology = Some(wiki_index::ontology::Cache { key, parsed, findings: None });
        Ok(())
    }

    /// What a wiki patch does to the schema, one fact per line, capped: the
    /// touched pages against the schema the patch leaves, or, when it edits
    /// `ontology.yaml`, that file's fault or the whole wiki's count under it.
    fn schema_warnings(&mut self, payload: &Value) -> Vec<String> {
        use wiki_index::ontology::{parse, validate, Parsed};
        const MAX_LINES: usize = 10;
        #[cfg(test)]
        SCHEMA_CHECKS.with(|n| n.set(n.get() + 1));
        let Some(files) = Self::wiki_patch_files(payload) else {
            return Vec::new();
        };
        let touched = molt_core::wiki_fold::touched_paths(&files);
        let (after, had_schema) = {
            let Ok((tree, _)) = self.wiki_base() else {
                return Vec::new();
            };
            let mut after: std::collections::BTreeMap<String, String> = touched
                .iter()
                .filter_map(|p| tree.get(p).map(|c| (p.clone(), c.clone())))
                .collect();
            if molt_core::wiki_fold::apply_patch(&mut after, &files).is_err() {
                return Vec::new();
            }
            (after, tree.contains_key(ONTOLOGY))
        };
        let edits_schema = touched.contains(ONTOLOGY);
        let schema = if edits_schema {
            match after.get(ONTOLOGY).map(|t| parse(t)) {
                None if had_schema => return vec![format!("{ONTOLOGY} removed")],
                None => return Vec::new(),
                Some(Parsed::Ok(s, _)) => s,
                Some(other) => return vec![format!("{ONTOLOGY}: {}", other.error())],
            }
        } else {
            if self.refresh_ontology().is_err() {
                return Vec::new();
            }
            match self.ontology.as_ref().map(|c| &c.parsed) {
                Some(Parsed::Ok(s, _)) => s.clone(),
                _ => return Vec::new(),
            }
        };
        self.refresh_wiki_graph();
        let held = self.wiki_graph.as_ref();
        if edits_schema {
            let n = match held {
                None => 0,
                Some(g) if touched.iter().all(|p| p == ONTOLOGY) => validate(&schema, g, None, true).len(),
                Some(g) => {
                    let mut g = g.clone();
                    g.update(&after, &touched);
                    validate(&schema, &g, None, true).len()
                }
            };
            let mut out = Vec::new();
            if schema.no_flags() {
                out.push(format!("{ONTOLOGY}: no predicate flags"));
            }
            if n > 0 {
                out.push(format!("{n} violations under the new schema"));
            }
            return out;
        }
        let (graph, endpoints) = match held {
            Some(g) => (g.overlay(&after, &touched), true),
            None => (wiki_index::graph::WikiGraph::build(&after), false),
        };
        let found = validate(&schema, &graph, Some(&touched), endpoints);
        let mut out: Vec<String> = found
            .iter()
            .take(MAX_LINES)
            .map(|v| format!("{}: {} {}", v.path, v.kind, v.detail))
            .collect();
        if found.len() > MAX_LINES {
            out.push(format!("+{} more", found.len() - MAX_LINES));
        }
        out
    }

    /// The schema finding of `wiki_health`; the kinds need the held graph.
    fn schema_health(&mut self, cap: usize) -> Result<molt_core::WikiSchemaHealth, MoltError> {
        use wiki_index::ontology::{validate, Findings, Parsed, KINDS};
        self.refresh_ontology()?;
        let Some(cache) = self.ontology.as_mut() else {
            return Ok(molt_core::WikiSchemaHealth::default());
        };
        let mut out = molt_core::WikiSchemaHealth {
            state: cache.parsed.state().to_string(),
            error: cache.parsed.error(),
            ..molt_core::WikiSchemaHealth::default()
        };
        let Parsed::Ok(schema, notes) = &cache.parsed else {
            return Ok(out);
        };
        out.notes = notes.clone();
        out.no_flags = schema.no_flags();
        let Some(graph) = self.wiki_graph.as_ref() else {
            return Ok(out);
        };
        let findings = cache
            .findings
            .get_or_insert_with(|| Findings::of(validate(schema, graph, None, true)));
        out.violations_total = findings.totals.iter().sum();
        out.kinds = KINDS
            .iter()
            .zip(findings.totals.iter().zip(findings.items.iter()))
            .map(|(kind, (total, items))| molt_core::WikiSchemaKind {
                kind: (*kind).to_string(),
                total: *total,
                items: items
                    .iter()
                    .take(cap)
                    .map(|(path, detail)| molt_core::WikiSchemaItem { path: path.clone(), detail: detail.clone() })
                    .collect(),
            })
            .collect();
        Ok(out)
    }

    /// The file references the whole base carries that rot (§3.7): the
    /// folded tree once, the uploads table once, and each distinct hex
    /// resolved once - the rest is bucketing.
    fn wiki_file_health(&self, cap: usize) -> Result<molt_core::WikiFileHealth, MoltError> {
        let (tree, _) = self.wiki_base()?;
        // hex -> the pages that carry it, path-ordered
        let mut seen: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for (path, content) in tree.iter() {
            let mut here: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            for r in molt_core::wiki_refs::file_refs(content) {
                if here.insert(r.hex.clone()) {
                    seen.entry(r.hex).or_default().push(path.clone());
                }
            }
        }
        let mut out = molt_core::WikiFileHealth::default();
        if seen.is_empty() {
            return Ok(out);
        }
        let rows = self.uploads_shown();
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        for (hex, paths) in seen {
            let (list, total) = match self.upload_ref_state(&rows, &hex).1 {
                "unknown" => (&mut out.dangling, &mut out.dangling_total),
                "temporary" => (&mut out.temporary, &mut out.temporary_total),
                "ambiguous" => (&mut out.ambiguous, &mut out.ambiguous_total),
                _ => continue,
            };
            *total = total.saturating_add(1);
            if list.len() < cap {
                list.push(molt_core::WikiFileIssue {
                    hex,
                    paths_total: count(paths.len()),
                    paths: paths.into_iter().take(cap).collect(),
                });
            }
        }
        Ok(out)
    }

    /// [`Command::WikiResolve`] (§4.5): what a `[[name]]` binds to, and
    /// what else it could mean. The check an agent needs before it writes
    /// a link, since resolution is case-exact and silent.
    pub(crate) fn cmd_wiki_resolve(&mut self, name: String) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        self.refresh_wiki_graph();
        if self.wiki_graph.is_none() {
            self.spawn_wiki_index_build();
            return Err(self.index_building());
        }
        let wiki_rev = self.wiki_base()?.1;
        let graph = self.wiki_graph_held()?;
        let (exact, candidates) = graph.resolve_name(&name);
        Ok(Reply::WikiResolve {
            name,
            exact,
            candidates: candidates
                .into_iter()
                .map(|(path, via)| molt_core::WikiCandidate {
                    path,
                    via: via.to_string(),
                })
                .collect(),
            index_rev: wiki_rev,
            wiki_rev,
        })
    }

    /// [`Command::WikiEdit`] (`wiki_semantic_gaps.md` §7 step 5): the
    /// STRUCTURED write path. The edits fold onto a working copy of the
    /// current base in order, the result is diffed by the ONE emitter and
    /// the patch goes through the SAME propose path the GUI's changeset
    /// vote uses - so threshold governance, the header warnings on the
    /// card and the wire broadcast stay one code path. Any edit that
    /// cannot land refuses the WHOLE call: a half-applied changeset would
    /// be a diff nobody asked for.
    pub(crate) fn cmd_wiki_edit(
        &mut self,
        edits: Vec<molt_core::WikiEdit>,
        dry_run: bool,
        allow_warnings: &molt_core::AllowWarnings,
        supersedes: Option<ProposalId>,
        repair_links: bool,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        if edits.is_empty() {
            return Err(MoltError::BadPayload("no edits".to_string()));
        }
        if edits.len() > 1 && edits.contains(&molt_core::WikiEdit::Schema) {
            return Err(MoltError::BadPayload("schema is a vote of its own".to_string()));
        }
        // B4: the proposal this one replaces must be OURS and still open -
        // checked before any work, refused with the reason, nothing moves
        if let Some(old) = supersedes {
            let p = self
                .proposals
                .get(&old.0)
                .ok_or(MoltError::UnknownProposal(old))?;
            if p.state != ProposalState::Proposed {
                return Err(MoltError::AlreadyTerminal(old, p.state));
            }
            if p.by != self.member() {
                return Err(MoltError::NotTheProposer(old));
            }
        }
        self.refresh_wiki_cache();
        // the base RESTRICTED to the paths the edits name: `apply_patch`
        // reads and writes no others, so the diff over these is the diff
        // over the whole base (§4.2's argument), and a 100 MiB tree is
        // never cloned to move one paragraph. It runs BEFORE the graph
        // branch so a base-pending node says THAT and not "index building".
        let mut touched: std::collections::BTreeSet<String> =
            edits.iter().flat_map(edit_paths).collect();
        let mut base: std::collections::BTreeMap<String, String> = {
            let (tree, _) = self.wiki_base()?;
            touched
                .iter()
                .filter_map(|p| tree.get(p).map(|c| (p.clone(), c.clone())))
                .collect()
        };
        // `add_relation` resolves its target, `schema` derives from usage
        if edits
            .iter()
            .any(|e| matches!(e, molt_core::WikiEdit::AddRelation { .. } | molt_core::WikiEdit::Schema))
        {
            self.refresh_wiki_graph();
            if self.wiki_graph.is_none() {
                self.spawn_wiki_index_build();
                return Err(self.index_building());
            }
        }
        let mut after = base.clone();
        let mut renames: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for edit in &edits {
            self.fold_wiki_edit(edit, &base, &mut after, &mut renames)?;
        }
        // a base path a rename freed and another edit claimed again names
        // ONE path twice, which the strict applier voids — refuse here,
        // where the reason can still be said
        for old in renames.values() {
            if after.contains_key(old) {
                return Err(MoltError::BadPayload(format!(
                    "{old}: moved and re-created - two votes"
                )));
            }
        }
        // E2: a rename strands every BASE link naming the old path. The
        // repair rides the SAME patch - the emitter diffs the whole
        // after-tree, so a rewritten page is one more entry in it.
        let (repaired, kept_link_warnings) = self.repair_rename_links(
            &mut touched,
            &mut base,
            &mut after,
            &renames,
            repair_links,
        )?;
        let patch = molt_core::wiki_patch::build_patch(&base, &after, &renames)
            .ok_or_else(|| MoltError::BadPayload("nothing to change".to_string()))?;
        let summary = molt_core::wiki_patch::count_changes(&base, &after, &renames).summary();
        let payload = serde_json::json!({ "op": "wiki_patch", "summary": summary, "value": patch });
        // ONE list, from every source the engine can see before the vote is
        // minted (`mcp_agent_friction_fixes_round_2.md` B2-B4): the header
        // check, the open-proposal queue, the name index and the applied
        // projection's authorship.
        // E1: every warning carries its CODE, so `allow_warnings` can take
        // a list and one stale warning no longer blinds the caller to the
        // rest.
        let mut found: Vec<(&'static str, String)> = Vec::new();
        found.extend(coded(WARN_HEADER, self.wiki_patch_check(Surface::Memory, &payload)?));
        found.extend(coded(
            WARN_OPEN_PATH,
            self.open_proposal_warnings(&touched, supersedes),
        ));
        found.extend(coded(WARN_RENAME_LINK, kept_link_warnings));
        found.extend(coded(
            WARN_RENAME_LINK,
            self.open_rename_warnings(&edits, supersedes),
        ));
        // the name check needs the index and is SKIPPED without one - a
        // write is never blocked on it, and no build is kicked off here:
        // a graph installed over a tree an append has since moved is the
        // stale-index race `refresh_wiki_graph` drops the dirty set into.
        found.extend(coded(
            WARN_NAME_COLLISION,
            self.name_collision_warnings(&base, &after, &renames),
        ));
        found.extend(coded(
            WARN_FOREIGN_REWRITE,
            self.foreign_rewrite_warnings(&edits, &base),
        ));
        found.extend(coded(WARN_FILE_REF, self.file_ref_warnings(&after)));
        let mut warnings: Vec<String> = found.iter().map(|(c, m)| format!("{c}: {m}")).collect();
        // D2: reported, never held
        warnings.extend(self.schema_warnings(&payload).into_iter().map(|m| format!("{WARN_SCHEMA}: {m}")));
        if dry_run {
            let mut warnings = warnings;
            warnings.extend(self.relay_cap_warning(Surface::Memory, &payload));
            return Ok(Reply::WikiPreview { patch, summary, warnings, repaired });
        }
        // B5: a warning is a refusal by default - it used to arrive once the
        // patch was already in the vote, and the only way out was withdraw
        // + refile
        let held: Vec<&(&str, String)> = found
            .iter()
            .filter(|(code, _)| !allow_warnings.admits(code))
            .collect();
        if !held.is_empty() {
            let mut codes: Vec<&str> = held.iter().map(|(c, _)| *c).collect();
            codes.sort_unstable();
            codes.dedup();
            // the faults, then the remedy ONCE - naming the codes it takes
            return Err(MoltError::BadPayload(format!(
                "{}; allow_warnings: [{}] proposes anyway",
                held.iter()
                    .map(|(c, m)| format!("{c}: {m}"))
                    .collect::<Vec<_>>()
                    .join("; "),
                codes
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if let Some(old) = supersedes {
            self.cmd_withdraw(old, None)?;
        }
        // the propose path recomputes the header half only; the sources
        // this call alone knows ride the reply from here
        match self.propose_checked(Surface::Memory, payload, true, self.config.self_cosign)? {
            Reply::Proposed { id, channel, warnings: sent, .. } => {
                let mut warnings = warnings;
                warnings.extend(sent.into_iter().filter(|w| w.starts_with(WARN_RELAY_CAP)));
                Ok(Reply::Proposed { id, warnings, channel, repaired, minted: Vec::new() })
            }
            other => Ok(other),
        }
    }

    /// A page may only reference a KNOWN, PERSISTENT file (round 3, D3):
    /// a malformed hex, a prefix nothing carries, a prefix more than one
    /// file carries, and a match that is only a temporary share each
    /// warn - and a warning refuses without `allow_warnings`. A page
    /// outlives the chat window; a temporary share does not.
    fn file_ref_warnings(
        &self,
        after: &std::collections::BTreeMap<String, String>,
    ) -> Vec<String> {
        let mut hexes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for content in after.values() {
            hexes.extend(molt_core::wiki_refs::file_refs(content).into_iter().map(|r| r.hex));
        }
        if hexes.is_empty() {
            return Vec::new();
        }
        let rows = self.uploads_shown();
        hexes
            .into_iter()
            .filter_map(|hex| {
                if !molt_core::wiki_refs::valid_hex(&hex) {
                    return Some(format!("file reference malformed: upload:{hex}"));
                }
                match self.upload_ref_state(&rows, &hex).1 {
                    "unknown" => Some(format!("file reference unresolved: upload:{hex}")),
                    "ambiguous" => Some(format!("file reference ambiguous: upload:{hex}")),
                    "temporary" => Some(format!("file reference not persistent: upload:{hex}")),
                    _ => None,
                }
            })
            .collect()
    }

    /// Every OPEN wiki proposal, id-ordered: its proposer and its patch.
    /// `except` drops the one this call supersedes - it is about to be
    /// withdrawn, so its paths are not contended.
    fn open_wiki_proposals(&self, except: Option<ProposalId>) -> Vec<(u64, String, &str)> {
        let me = self.member();
        let mut open: Vec<(u64, String, &str)> = self
            .proposals
            .iter()
            .filter(|(id, p)| {
                p.surface == Surface::Memory
                    && p.state == ProposalState::Proposed
                    && except != Some(ProposalId(**id))
                    // E1: the caller's own card the moved base already
                    // retired is dead, not contended - re-proposing over it
                    // must not need `allow_warnings` (R19)
                    && !(p.superseded && p.by == me)
                    && p.payload.get("op").and_then(Value::as_str) == Some("wiki_patch")
            })
            .filter_map(|(id, p)| {
                p.payload
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|patch| (*id, p.by.clone(), patch))
            })
            .collect();
        open.sort_by_key(|(id, _, _)| *id);
        open
    }

    /// B2 (G10/G19): the queue this call cannot see. A path an open
    /// proposal already touches collides once that card seals - the loser
    /// used to learn it as a phantom rejection - and a rename strands
    /// every link an open card still writes to the old path.
    fn open_proposal_warnings(
        &self,
        touched: &std::collections::BTreeSet<String>,
        except: Option<ProposalId>,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for (id, by, patch) in &self.open_wiki_proposals(except) {
            let paths = molt_core::wiki_fold::touched_paths(
                &molt_core::wiki_fold::parse_patch(patch),
            );
            for path in touched.intersection(&paths) {
                out.push(if by.is_empty() {
                    format!("{path} is in open proposal {id}")
                } else {
                    format!("{path} is in open proposal {id} by {by}")
                });
            }
        }
        out
    }

    /// The other half of B2: a rename this call makes leaves a link an
    /// open proposal still writes to the old path. The BASE half is E2's
    /// repair ([`Self::repair_rename_links`]) - a foreign proposal cannot
    /// be rewritten, so this one stays a warning.
    fn open_rename_warnings(
        &self,
        edits: &[molt_core::WikiEdit],
        except: Option<ProposalId>,
    ) -> Vec<String> {
        let open = self.open_wiki_proposals(except);
        if open.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for edit in edits {
            let molt_core::WikiEdit::Rename { from, .. } = edit else {
                continue;
            };
            let stem = from.strip_suffix(".md").unwrap_or(from);
            let needles = [format!("[[{stem}"), from.clone()];
            for (id, _, patch) in &open {
                if patch_writes_any(patch, &needles) {
                    out.push(format!("rename of {from} leaves a link in open proposal {id}"));
                }
            }
        }
        out
    }

    /// **E2**: every BASE page whose markdown link names a path this call
    /// renames, rewritten onto the new path IN THE SAME PATCH. It is no
    /// warning - a caller that renames a page with in-links asked for
    /// exactly this - but the vote carries pages it did not name, so the
    /// reply REPORTS them. `repair` off leaves the links and then their
    /// existence IS the warning: a rename that strands seven edges in
    /// silence is the round-3 finding.
    ///
    /// The rewritten pages join `base`/`after`/`touched`, so the one
    /// emitter diffs them like any other and the reply's `paths` names them.
    fn repair_rename_links(
        &self,
        touched: &mut std::collections::BTreeSet<String>,
        base: &mut std::collections::BTreeMap<String, String>,
        after: &mut std::collections::BTreeMap<String, String>,
        renames: &std::collections::BTreeMap<String, String>,
        repair: bool,
    ) -> Result<(Vec<molt_core::WikiRepairedLinks>, Vec<String>), MoltError> {
        let none = || (Vec::new(), Vec::new());
        if renames.is_empty() {
            return Ok(none());
        }
        let (tree, _) = self.wiki_base()?;
        // old path -> the pages linking to it
        let mut hits: std::collections::BTreeMap<&str, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut fixed: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for (path, held) in tree.iter() {
            // a page this call deletes or moves away is not repaired into
            // existence again
            if base.contains_key(path) && !after.contains_key(path) {
                continue;
            }
            let start = after.get(path).unwrap_or(held);
            let mut next = start.clone();
            for (to, from) in renames {
                if from == path {
                    continue;
                }
                if let Some(done) = wiki_index::graph::rewrite_link_target(&next, from, to) {
                    next = done;
                    hits.entry(from.as_str()).or_default().push(path.clone());
                }
            }
            if next != *start {
                fixed.insert(path.clone(), next);
            }
        }
        if hits.is_empty() {
            return Ok(none());
        }
        if !repair {
            return Ok((
                Vec::new(),
                hits.iter()
                    .map(|(from, pages)| {
                        format!("{from}: old path kept by {}", name_a_few(pages))
                    })
                    .collect(),
            ));
        }
        let repaired: Vec<molt_core::WikiRepairedLinks> = hits
            .iter()
            .map(|(from, pages)| molt_core::WikiRepairedLinks {
                from: (*from).to_string(),
                to: renames
                    .iter()
                    .find(|(_, o)| o.as_str() == *from)
                    .map_or_else(String::new, |(t, _)| t.clone()),
                pages: pages.clone(),
            })
            .collect();
        for (path, content) in fixed {
            if let Some(held) = tree.get(&path) {
                base.entry(path.clone()).or_insert_with(|| held.clone());
            }
            touched.insert(path.clone());
            after.insert(path, content);
        }
        Ok((repaired, Vec::new()))
    }

    /// B3 (G7): a title or alias this call newly claims that already names
    /// ANOTHER page - both pages lose the name, and `wiki_resolve` answers
    /// neither. Skipped while the name index is unavailable: a missing
    /// index is no verdict, and a fabricated one would be worse than none.
    fn name_collision_warnings(
        &self,
        base: &std::collections::BTreeMap<String, String>,
        after: &std::collections::BTreeMap<String, String>,
        renames: &std::collections::BTreeMap<String, String>,
    ) -> Vec<String> {
        let Some(graph) = self.wiki_graph.as_ref() else {
            return Vec::new();
        };
        // a renamed page keeps its names: they are measured against the
        // path it came FROM, and that path is not a foreign owner
        let mut claims: Vec<(&String, String, &'static str, String)> = Vec::new();
        for (path, content) in after {
            let origin = renames.get(path).unwrap_or(path).clone();
            let had = base
                .get(&origin)
                .map(String::as_str)
                .map(declared_wiki_names)
                .unwrap_or_default();
            for (kind, name) in declared_wiki_names(content) {
                if had.iter().any(|(_, n)| *n == name) {
                    continue;
                }
                claims.push((path, origin.clone(), kind, name));
            }
        }
        if claims.is_empty() {
            return Vec::new();
        }
        let names: std::collections::BTreeSet<String> =
            claims.iter().map(|(_, _, _, n)| n.clone()).collect();
        // E1 (R19): measured against the tree the WHOLE edit list leaves,
        // not the base - an alias one edit frees and a later one claims is
        // no collision, and a base-only check refused exactly that.
        let gone: std::collections::BTreeSet<String> = base
            .keys()
            .filter(|p| !after.contains_key(*p))
            .cloned()
            .collect();
        let owners = graph.name_owners_after(&names, after, &gone);
        let mut out = Vec::new();
        for (path, origin, kind, name) in claims {
            for owner in owners.get(&name).into_iter().flatten() {
                if owner == path || owner == &origin {
                    continue;
                }
                out.push(format!("{kind} \"{name}\" already names {owner} - both pages lose it"));
            }
        }
        out
    }

    /// B4 (G13): `content` over an EXISTING page another seat last wrote is
    /// a rewrite, and the tool used to be unable to tell one from a create.
    fn foreign_rewrite_warnings(
        &self,
        edits: &[molt_core::WikiEdit],
        base: &std::collections::BTreeMap<String, String>,
    ) -> Vec<String> {
        let rewritten: std::collections::BTreeSet<&str> = edits
            .iter()
            .filter_map(|e| match e {
                molt_core::WikiEdit::Content { path, .. } if base.contains_key(path) => {
                    Some(path.as_str())
                }
                _ => None,
            })
            .collect();
        if rewritten.is_empty() {
            return Vec::new();
        }
        let last = self.wiki_last_writers(&rewritten);
        let me = self.member();
        rewritten
            .iter()
            .filter_map(|path| {
                let (id, by) = last.get(*path)?;
                (!by.is_empty() && *by != me)
                    .then(|| format!("{path}: rewrites a page last written by {by} (#{id})"))
            })
            .collect()
    }

    /// For each wanted path the LAST applied proposal that touched it,
    /// with its proposer. The applied Memory log IS the fold order, so the
    /// walk runs backwards and stops once every path is answered; a card
    /// materialized from a block alone stays unattributed (empty), and an
    /// unattributed page is nobody's.
    fn wiki_last_writers(
        &self,
        want: &std::collections::BTreeSet<&str>,
    ) -> std::collections::BTreeMap<String, (u64, String)> {
        let entries: Vec<(Option<u64>, &Value)> = self.applied_entries(Surface::Memory).collect();
        let mut out: std::collections::BTreeMap<String, (u64, String)> =
            std::collections::BTreeMap::new();
        for (id, payload) in entries.iter().rev() {
            if out.len() == want.len() {
                break;
            }
            let Some(id) = id else { continue };
            let Some(paths) = Self::wiki_payload_paths(payload) else {
                continue;
            };
            for path in paths {
                if !want.contains(path.as_str()) || out.contains_key(&path) {
                    continue;
                }
                let by = self.proposals.get(id).map(|p| p.by.clone()).unwrap_or_default();
                out.insert(path, (*id, by));
            }
        }
        out
    }

    /// One edit onto the working copy. Every refusal names the fault and,
    /// where a remedy exists, says it once.
    fn fold_wiki_edit(
        &self,
        edit: &molt_core::WikiEdit,
        base: &std::collections::BTreeMap<String, String>,
        after: &mut std::collections::BTreeMap<String, String>,
        renames: &mut std::collections::BTreeMap<String, String>,
    ) -> Result<(), MoltError> {
        use molt_core::WikiEdit;
        let bad = |m: String| MoltError::BadPayload(m);
        let missing = |p: &str| MoltError::BadPayload(format!("no such document: {p}"));
        match edit {
            WikiEdit::Create { path, content } => {
                if !molt_core::wiki_fold::nameable(path) {
                    return Err(invalid_path(path));
                }
                // B1: the base AND the working copy - a create after this
                // call's own delete is the rewrite the op exists to refuse
                if base.contains_key(path) || after.contains_key(path) {
                    return Err(bad(format!("already exists: {path}")));
                }
                after.insert(path.clone(), content.clone());
            }
            WikiEdit::Content { path, content } => {
                // creates OR overwrites; `create` is the op that refuses
                // the second half
                if !after.contains_key(path) && !molt_core::wiki_fold::nameable(path) {
                    return Err(invalid_path(path));
                }
                after.insert(path.clone(), content.clone());
            }
            WikiEdit::Replace { path, old, new } => {
                let doc = after.get(path).ok_or_else(|| missing(path))?;
                if old.is_empty() {
                    return Err(bad("replace needs an old text".to_string()));
                }
                match doc.matches(old.as_str()).count() {
                    0 => return Err(bad(format!("old not found in {path}"))),
                    1 => {}
                    // G11: a one-line `old` names WHERE it hit - the
                    // section-anchor idiom (`## Quellen` also sits inside
                    // `### Quellen (Sitz B)`) leaves no other way to see it
                    n if !old.contains('\n') => {
                        return Err(bad(format!(
                            "old occurs {n} times in {path} ({}) - widen it",
                            match_lines(doc, old)
                        )))
                    }
                    n => return Err(bad(format!("old occurs {n} times in {path} - widen it"))),
                }
                let next = doc.replacen(old.as_str(), new, 1);
                after.insert(path.clone(), next);
            }
            WikiEdit::SetProps { path, props } => {
                let doc = after.get(path).ok_or_else(|| missing(path))?;
                let next = wiki_index::front_matter::with_props(doc, props)
                    .map_err(MoltError::BadPayload)?;
                after.insert(path.clone(), next);
            }
            WikiEdit::AddRelation {
                path,
                predicate,
                target,
                display,
            } => {
                let doc = after.get(path).ok_or_else(|| missing(path))?;
                if !wiki_index::front_matter::key_ok(predicate) {
                    return Err(bad(format!("not a relation key: {predicate}")));
                }
                let bound = self.bind_wiki_name(target, after)?;
                let shown = display.as_deref().map(str::trim).filter(|d| !d.is_empty());
                if shown.is_some_and(|d| d.contains(['[', ']', '|', '\n'])) {
                    return Err(bad("a link text carries no brackets or bar".to_string()));
                }
                let inner = match shown {
                    Some(d) => format!("{predicate}::{bound}|{d}"),
                    None => format!("{predicate}::{bound}"),
                };
                let mut next = doc.clone();
                if !next.is_empty() {
                    if !next.ends_with('\n') {
                        next.push('\n');
                    }
                    next.push('\n');
                }
                next.push_str(&format!("[[{inner}]]\n"));
                after.insert(path.clone(), next);
            }
            WikiEdit::Rename { from, to } => {
                if !molt_core::wiki_fold::nameable(to) {
                    return Err(invalid_path(to));
                }
                if after.contains_key(to) {
                    return Err(bad(format!("already exists: {to}")));
                }
                let content = after.remove(from).ok_or_else(|| missing(from))?;
                after.insert(to.clone(), content);
                // chained moves collapse onto the BASE path: the emitter
                // wants where a document came from, not every hop
                let origin = renames.remove(from).unwrap_or_else(|| from.clone());
                if base.contains_key(&origin) && origin != *to {
                    renames.insert(to.clone(), origin);
                }
            }
            WikiEdit::Delete { path } => {
                if after.remove(path).is_none() {
                    return Err(missing(path));
                }
                renames.remove(path);
            }
            WikiEdit::Schema => {
                if base.contains_key(ONTOLOGY) || after.contains_key(ONTOLOGY) {
                    return Err(bad(format!("already exists: {ONTOLOGY}")));
                }
                let draft = wiki_index::ontology::derive(self.wiki_graph_held()?);
                after.insert(ONTOLOGY.to_string(), draft);
            }
        }
        Ok(())
    }

    /// The document a relation target names. A page THIS call creates is a
    /// real target — the graph is built from the base and cannot know it
    /// yet — and everything else goes through the graph's own binding, so
    /// the write cannot land on a name `wiki_resolve` would not.
    fn bind_wiki_name(
        &self,
        name: &str,
        after: &std::collections::BTreeMap<String, String>,
    ) -> Result<String, MoltError> {
        if after.contains_key(name) {
            return Ok(name.to_string());
        }
        let graph = self.wiki_graph_held()?;
        let (exact, candidates) = graph.resolve_name(name);
        if let Some(path) = exact {
            return Ok(path);
        }
        if candidates.is_empty() {
            return Err(MoltError::BadPayload(format!("no document named {name}")));
        }
        let named: Vec<&str> = candidates.iter().map(|(p, _)| p.as_str()).collect();
        Err(MoltError::BadPayload(format!(
            "{name} is ambiguous: {}",
            named.join(", ")
        )))
    }

    /// Kick off an OFF-ACTOR build of both indexes over the current base
    /// (§4.5/§4.6). One at a time: N reads arriving while a build runs
    /// spawn nothing. The tree is snapshotted HERE, on the actor, so the
    /// task works on bytes that cannot move under it.
    pub(crate) fn spawn_wiki_index_build(&mut self) {
        if self.wiki_index_building.is_some() {
            return;
        }
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            // no actor to hand it to (shutting down, or a test harness):
            // inline is then not a stall, there is nothing to stall
            self.build_wiki_indexes_now();
            return;
        };
        self.refresh_wiki_cache();
        let epoch = self.applied_epoch;
        let Ok(tree) = self.wiki_tree() else {
            return; // base-pending: there is no tree to index yet
        };
        let staging = self.wiki_index_staging.clone();
        self.wiki_index_building = Some(epoch);
        tokio::spawn(async move {
            let built = tokio::task::spawn_blocking(move || {
                let graph = wiki_index::graph::WikiGraph::build(&tree);
                wiki_index::search::WikiSearch::build(&tree)
                    .map(|search| crate::WikiIndexes { graph, search })
            })
            .await;
            match built {
                Ok(Ok(indexes)) => {
                    if let Ok(mut slot) = staging.lock() {
                        *slot = Some(indexes);
                    }
                }
                Ok(Err(e)) => tracing::warn!(error = %e, "wiki index build failed"),
                Err(e) => tracing::warn!(error = %e, "wiki index task failed"),
            }
            // the command runs either way: a failed build must clear the
            // in-flight guard, or the next read waits forever
            crate::send_internal(&cmd_tx, molt_core::Command::NetWikiIndexReady { epoch }).await;
        });
    }

    /// Build both indexes INLINE and install them. Production goes off
    /// the actor; this is the path with no actor to go off to.
    pub(crate) fn build_wiki_indexes_now(&mut self) {
        self.refresh_wiki_cache();
        let epoch = self.applied_epoch;
        let Ok(tree) = self.wiki_tree() else {
            return; // base-pending: there is no tree to index yet
        };
        self.wiki_graph = Some(wiki_index::graph::WikiGraph::build(&tree));
        self.wiki_graph_epoch = epoch;
        match wiki_index::search::WikiSearch::build(&tree) {
            Ok(s) => {
                self.wiki_search = Some(s);
                self.wiki_search_epoch = epoch;
            }
            Err(e) => tracing::warn!(error = %e, "wiki index build failed"),
        }
        self.wiki_graph_dirty.clear();
        self.wiki_search_dirty.clear();
    }

    /// An off-actor build finished (engine-internal). Install it only if
    /// the base it describes is still the base; then drain whatever the
    /// actor accumulated while it ran.
    pub(crate) fn cmd_net_wiki_index_ready(&mut self, epoch: u64) -> Result<Reply, MoltError> {
        self.wiki_index_building = None;
        let built = self.wiki_index_staging.lock().ok().and_then(|mut s| s.take());
        let Some(indexes) = built else {
            return Ok(Reply::Ack); // it failed; the next read starts a new one
        };
        if epoch != self.applied_epoch {
            // a wholesale re-projection landed while it ran: there is no
            // delta from that tree to this one, so the work is discarded
            // rather than half-trusted
            return Ok(Reply::Ack);
        }
        self.wiki_graph = Some(indexes.graph);
        self.wiki_graph_epoch = epoch;
        self.wiki_search = Some(indexes.search);
        self.wiki_search_epoch = epoch;
        // the Settings index row
        self.emit_session(molt_core::SessionScope::Full);
        // …and the appends that arrived meanwhile are folded on now. The
        // dirty sets are taken HERE, never at kick-off: taking them early
        // and then discarding the result would lose the paths.
        self.refresh_wiki_graph();
        let _ = self.refresh_wiki_search();
        Ok(Reply::Ack)
    }

    /// The link graph, or the refusal when no index is installed.
    fn wiki_graph_held(&self) -> Result<&wiki_index::graph::WikiGraph, MoltError> {
        self.wiki_graph
            .as_ref()
            .ok_or_else(|| MoltError::Engine("the wiki index is unavailable".to_string()))
    }

    /// The honest refusal while a build runs: an empty page would read as
    /// "nothing matched", which is a different claim.
    fn index_building(&self) -> MoltError {
        let total = self.wiki_base().map_or(0, |(t, _)| u64::try_from(t.len()).unwrap_or(u64::MAX));
        MoltError::IndexBuilding { done: 0, total }
    }

    /// The per-patch update, ON the actor: a handful of documents. The
    /// FULL build is off-actor (`spawn_wiki_index_build`), so a missing or
    /// wholesale-stale index is dropped here and REPORTED by the reads,
    /// never built synchronously - that stall is what §4.5 deferred.
    pub(crate) fn refresh_wiki_graph(&mut self) {
        self.refresh_wiki_cache();
        let epoch = self.applied_epoch;
        if self.wiki_graph.is_some() && self.wiki_graph_epoch != epoch {
            // the base moved wholesale: this graph describes a tree that
            // no longer exists, and there is no delta to it
            self.wiki_graph = None;
        }
        // no graph yet: the dirty paths WAIT for the build that is under
        // way - taking them here lost every append that landed while the
        // build ran, and the installed graph stayed stale for good
        if self.wiki_graph.is_none() {
            return;
        }
        let dirty = std::mem::take(&mut self.wiki_graph_dirty);
        if dirty.is_empty() {
            return;
        }
        // taken, not cloned - `into_owned()` would copy the whole base
        let cache = self.wiki_cache.take();
        let tree = match cache.as_ref() {
            Some(c) => &c.tree,
            None => &std::collections::BTreeMap::new(),
        };
        if let Some(g) = self.wiki_graph.as_mut() {
            g.update(tree, &dirty);
        }
        self.wiki_cache = cache;
    }
    /// The Memory projection changed in a way an APPEND cannot describe (a
    /// wholesale rebuild, a blob swap, a restore, a close): the fold cache
    /// has to refold rather than extend (§4.1).
    pub(crate) fn bump_applied_epoch(&mut self) {
        self.applied_epoch = self.applied_epoch.wrapping_add(1);
    }

    /// The paths a Memory payload's patch names — `None` when the payload
    /// carries no wiki patch, which leaves the supersede walk unnarrowed.
    pub(crate) fn wiki_payload_paths(
        payload: &Value,
    ) -> Option<std::collections::BTreeSet<String>> {
        Some(molt_core::wiki_fold::touched_paths(&Self::wiki_patch_files(payload)?))
    }

    /// The parsed files of a `wiki_patch` payload; `None` for any other
    /// payload. THE extraction - the fold, the walk, the paths and the
    /// history below a cut all read the envelope through here.
    pub(crate) fn wiki_patch_files(payload: &Value) -> Option<Vec<molt_core::wiki_fold::PatchFile>> {
        if payload.get("op").and_then(Value::as_str) != Some("wiki_patch") {
            return None;
        }
        let patch = payload.get("value").and_then(Value::as_str)?;
        Some(molt_core::wiki_fold::parse_patch(patch))
    }

    /// How many Memory entries each half of the fold order holds.
    fn memory_lens(&self) -> (usize, usize) {
        (
            self.applied.get(&Surface::Memory).map_or(0, Vec::len),
            self.chain
                .applied
                .get(&Surface::Memory)
                .map_or(0, Vec::len),
        )
    }

    /// The folded base and its revision — from the cache while the cache
    /// still describes the current logs, else folded fresh. A stale cache
    /// costs a refold HERE and never a wrong tree, which is what lets
    /// `snapshot(&self)` read it without a mutable borrow.
    pub(crate) fn wiki_base(
        &self,
    ) -> Result<
        (
            std::borrow::Cow<'_, std::collections::BTreeMap<String, String>>,
            u64,
        ),
        MoltError,
    > {
        if let Some(c) = self.wiki_cache.as_ref() {
            if c.epoch == self.applied_epoch
                && (c.legacy, c.chain) == self.memory_lens()
                && self.wiki_cache_base_held(c)
            {
                return Ok((std::borrow::Cow::Borrowed(&c.tree), c.rev));
            }
        }
        let fresh = self.fold_wiki_from_base()?;
        Ok((std::borrow::Cow::Owned(fresh.tree), fresh.rev))
    }

    /// The fold itself, materialised as a FRESH cache. A folded cut (K6)
    /// replaced the patches below it with ONE commitment, so the fold
    /// STARTS at the tree that commitment names - and refuses outright
    /// where this holder does not hold it. Folding the rest onto nothing
    /// would produce a plausible, wrong tree, and the supersede walk would
    /// then retire every pending patch that touched a document the cut had
    /// folded away.
    fn fold_wiki_from_base(&self) -> Result<crate::WikiCache, MoltError> {
        let (legacy, chain) = self.memory_lens();
        let mut cache = crate::WikiCache {
            tree: std::collections::BTreeMap::new(),
            rev: 0,
            legacy,
            chain,
            epoch: self.applied_epoch,
            history: Vec::new(),
            base: None,
            rev_at_cut: None,
            below_cut: None,
        };
        for (id, payload) in self.applied_entries(Surface::Memory) {
            if let Some((want, size)) = crate::chain::base_commitment_of(payload) {
                let held = self
                    .chain
                    .wiki_base
                    .as_ref()
                    .filter(|held| crate::chain::wiki_base_commitment(held).0 == want);
                let Some(held) = held else {
                    return Err(MoltError::WikiBasePending {
                        have: 0,
                        size,
                        want,
                    });
                };
                // the commitment is a base, not a patch: the counter
                // RESUMES at the revision the cut recorded (A3) - a cut is
                // not a reset - while the revisions it folded away stop
                // being answerable
                cache.tree.clone_from(held);
                cache.history.clear();
                cache.rev_at_cut = crate::chain::rev_at_cut_of(payload);
                cache.rev = cache.rev_at_cut.unwrap_or(0);
                cache.base = Some(want);
                continue;
            }
            Self::fold_wiki_step(&mut cache, id, payload);
        }
        Ok(cache)
    }

    /// THE fold step, run by the full fold AND by the cache extension: one
    /// applied payload onto the tree, and where it applied one revision
    /// plus what that revision touched (§4.11). Two step implementations
    /// would let the cached history describe a different fold than the
    /// tree it rides on.
    fn fold_wiki_step(cache: &mut crate::WikiCache, id: Option<u64>, payload: &Value) {
        let Some(files) = Self::wiki_patch_files(payload) else {
            return;
        };
        if molt_core::wiki_fold::apply_patch(&mut cache.tree, &files).is_err() {
            return; // VOID: it moved nothing, so it is not a revision
        }
        cache.rev = cache.rev.saturating_add(1);
        cache.history.push(crate::WikiRevChanges {
            rev: cache.rev,
            proposal: id,
            items: files.iter().map(wiki_touch_of).collect(),
        });
    }

    /// Bring the fold cache up to the current logs: EXTEND it by the
    /// appended entries when the other half stood still (the append is
    /// then at the end of the fold order, so folding it on is exactly what
    /// a rebuild would reach), else refold from scratch.
    pub(crate) fn refresh_wiki_cache(&mut self) {
        let (legacy, chain) = self.memory_lens();
        let epoch = self.applied_epoch;
        let mut stamps: Vec<(u64, u64)> = Vec::new();
        let mut cache = self.wiki_cache.take().filter(|c| {
            c.epoch == epoch
                && ((c.chain == 0 && chain == 0 && c.legacy <= legacy)
                    || (c.legacy == legacy && c.chain <= chain))
                && self.wiki_cache_base_held(c)
        });
        if let Some(c) = cache.as_mut() {
            let tail = self
                .applied
                .get(&Surface::Memory)
                .into_iter()
                .flatten()
                .skip(c.legacy)
                .chain(
                    self.chain
                        .applied
                        .get(&Surface::Memory)
                        .into_iter()
                        .flatten()
                        .skip(c.chain),
                )
                .map(|(id, v)| (*id, v));
            // a folded cut (K6) appears in the tail exactly once: the
            // extension cannot verify it against the held base, so the
            // whole fold is redone through the checking path
            let mut folded = false;
            for (id, payload) in tail {
                if crate::chain::base_commitment_of(payload).is_some() {
                    folded = true;
                    break;
                }
                Self::fold_wiki_step(c, id, payload);
            }
            // what the extension folded is stamped even when a cut in the
            // same tail forces the refold below - those are exactly the
            // cards the refold no longer reaches
            stamps.extend(Self::wiki_stamps_of(c));
            if folded {
                cache = None;
            } else {
                c.legacy = legacy;
                c.chain = chain;
            }
        }
        if cache.is_none() {
            // base-pending answers no reads at all, so it caches nothing
            cache = self.fold_wiki_from_base().ok();
        }
        self.wiki_cache = cache;
        // the revision a patch produced outlives the cut that folds it away:
        // it rides the card, which the store keeps (§4.11). Per holder,
        // like `applied_at`: written when THIS holder folds the patch.
        stamps.extend(self.wiki_cache.as_ref().map(Self::wiki_stamps_of).unwrap_or_default());
        for (id, rev) in stamps {
            if let Some(p) = self.proposals.get_mut(&id) {
                p.wiki_rev = Some(rev);
            }
        }
    }

    /// (proposal, revision) for every entry a fold recorded with its card.
    fn wiki_stamps_of(cache: &crate::WikiCache) -> Vec<(u64, u64)> {
        cache
            .history
            .iter()
            .filter_map(|e| e.proposal.map(|p| (p, e.rev)))
            .collect()
    }

    /// The history a cut folded away, from the stamped cards this holder
    /// keeps (§4.11): the revisions at or below `rev_at_cut`, each with
    /// what its patch touched, and the FLOOR - the lowest revision a
    /// contiguous run of stamps reaches down from the cut (0 = the
    /// founding). A hole (a card a re-base dropped, a suffix holder's
    /// missing patch) ends the run, and a read below the floor is
    /// `truncated`.
    fn wiki_history_below_the_cut(&self, rev_at_cut: u64) -> (Vec<crate::WikiRevChanges>, u64) {
        let mut below: Vec<crate::WikiRevChanges> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == Surface::Memory && p.state == ProposalState::Applied)
            .filter_map(|(id, p)| {
                let rev = p.wiki_rev.filter(|r| *r <= rev_at_cut)?;
                let patch = p.payload.get("value").and_then(Value::as_str)?;
                let files = molt_core::wiki_fold::parse_patch(patch);
                Some(crate::WikiRevChanges {
                    rev,
                    proposal: Some(*id),
                    items: files.iter().map(wiki_touch_of).collect(),
                })
            })
            .collect();
        below.sort_by_key(|e| e.rev);
        // the run of stamps down from the cut: a missing rev ends it, and so
        // does a repeated one (two cards claiming one revision were stamped
        // under different folds - neither is trusted)
        let mut floor = rev_at_cut;
        for e in below.iter().rev() {
            if e.rev == floor && floor > 0 {
                floor -= 1;
            } else {
                floor = floor.max(e.rev);
                break;
            }
        }
        below.retain(|e| e.rev > floor);
        (below, floor)
    }

    /// Forget every stamp: the chain this holder folded them under is not
    /// the chain it holds any more (a blob re-anchor, a re-base onto the
    /// other branch), and a stamp from the dropped branch would make a
    /// wrong history read complete. The fresh fold re-stamps what it
    /// reaches; below a cut the read is truncated - honestly.
    pub(crate) fn forget_wiki_stamps(&mut self) {
        for p in self.proposals.values_mut().filter(|p| p.surface == Surface::Memory) {
            p.wiki_rev = None;
        }
        if let Some(c) = self.wiki_cache.as_mut() {
            c.below_cut = None;
        }
    }

    /// A fold cached on a base this holder no longer holds is not served:
    /// without the base every read refuses BY NAME (§4.9.6), whenever the
    /// cache was built.
    fn wiki_cache_base_held(&self, c: &crate::WikiCache) -> bool {
        c.base.is_none() || self.chain.wiki_base.is_some()
    }

    /// Whether a pending record's wiki patch still applies to `tree` —
    /// with THE fold's own strict apply (one function, walk == fold).
    /// One the door refuses ([`molt_core::wiki_fold::votable_patch`]) never
    /// does; a sealed block outranks both.
    /// Non-wiki payloads never supersede.
    fn wiki_patch_applies(
        tree: &std::collections::BTreeMap<String, String>,
        pending: &crate::PendingPatch,
    ) -> bool {
        if molt_core::wiki_fold::votable_patch(&pending.files).is_err() {
            return false;
        }
        // the apply reads and writes ONLY the paths the patch names, so its
        // verdict over a tree restricted to them is the verdict over the
        // whole tree (§4.2) — and the restriction is what keeps the walk
        // O(touched paths) instead of O(tree) per pending card
        let mut restricted: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for path in &pending.paths {
            if let Some(content) = tree.get(path) {
                restricted.insert(path.clone(), content.clone());
            }
        }
        molt_core::wiki_fold::apply_patch(&mut restricted, &pending.files).is_ok()
    }

    /// Retire a card the chain moved past: terminal, flagged a conflict,
    /// its voters frozen as they stood at the retirement (G17).
    pub(crate) fn supersede_as_conflict(&mut self, id: u64) {
        if let Some(p) = self.proposals.get_mut(&id) {
            p.state = ProposalState::Rejected;
            p.superseded = true;
            p.superseded_kind = Some(molt_core::SupersededKind::Conflict);
        }
        self.stash_voted(id);
    }

    /// The SUPERSEDE WALK (shared_memory_real.md §4): after the Memory
    /// applied projection moved — and when a proposal registers late —
    /// every pending wiki patch re-checks against the NEW base;
    /// incompatible ones transition to the terminal superseded outcome:
    /// mechanical, UNATTRIBUTED (no decline vote is forged), and
    /// deterministic on every node (a pure function of chain-ordered
    /// data), so live state, replay and snapshot+tail converge. Runs
    /// inside the deterministic apply paths; it never rings frontends —
    /// the mirror tick picks the change up.
    ///
    /// `moved` names the paths an applied patch just touched: pending
    /// patches disjoint from them kept their verdict and are skipped
    /// (§4.2). `None` = re-check everything (registration, rebuild).
    pub(crate) fn supersede_stale_wiki(
        &mut self,
        moved: Option<&std::collections::BTreeSet<String>>,
    ) {
        // no tree to judge against yet: the walk after the adoption
        // re-checks the tail's cards against the adopted tree
        if self.chain.adoption_pending {
            return;
        }
        // the candidates always come from `proposals`: the parsed map below
        // is a CACHE, so a miss costs a parse and can never hide a card
        let cands: Vec<u64> = self
            .proposals
            .iter()
            .filter(|(_, p)| {
                p.surface == Surface::Memory
                    && p.state == ProposalState::Proposed
                    && p.payload.get("op").and_then(Value::as_str) == Some("wiki_patch")
            })
            .map(|(id, _)| *id)
            .collect();
        if cands.is_empty() {
            self.wiki_pending.clear();
            self.chain.replay_held_at.clear();
            return;
        }
        for id in &cands {
            if self.wiki_pending.contains_key(id) {
                continue;
            }
            let Some(files) = self.proposals.get(id).and_then(|p| Self::wiki_patch_files(&p.payload))
            else {
                continue; // unparseable payloads are gated at ingest
            };
            let paths = molt_core::wiki_fold::touched_paths(&files);
            self.wiki_pending
                .insert(*id, crate::PendingPatch { files, paths });
        }
        let live: std::collections::HashSet<u64> = cands.iter().copied().collect();
        self.wiki_pending.retain(|id, _| live.contains(id));
        self.refresh_wiki_cache();
        // BASE-PENDING IS A NO-OP HERE, and this is the single most
        // important line of K6 (§4.9.6): run against a base this node does
        // not hold, every pending patch fails to apply and would be retired
        // as superseded - silent, unrecoverable data loss on a rejoiner.
        let replay_held_at = std::mem::take(&mut self.chain.replay_held_at);
        let Ok((tree, _)) = self.wiki_base() else {
            // kept for the walk that holds a base to judge against
            self.chain.replay_held_at = replay_held_at;
            return;
        };
        // A4: the base moving is TWO different pieces of news. A patch it
        // still applies to is only RE-BASED - open, votable, votes kept;
        // one it no longer applies to is dead. Round 3 read both as
        // "superseded" and left three seats counting votes on corpses.
        let mut stale: Vec<u64> = Vec::new();
        let mut rebased: Vec<u64> = Vec::new();
        for id in &cands {
            let Some(pending) = self.wiki_pending.get(id) else {
                continue;
            };
            // a patch naming none of the moved paths kept its verdict:
            // nothing it reads changed
            if moved.is_some_and(|m| pending.paths.is_disjoint(m)) {
                continue;
            }
            if Self::wiki_patch_applies(&tree, pending) {
                // only a REAL move re-bases: a full re-check (registration,
                // rebuild) names no moved paths and decides nothing
                let replayed_move = replay_held_at
                    .get(id)
                    .is_some_and(|at| Self::chain_moved_since(&self.chain.blocks, *at, &pending.paths));
                if moved.is_some() || replayed_move {
                    rebased.push(*id);
                }
            } else {
                stale.push(*id);
            }
        }
        for id in rebased {
            if let Some(p) = self.proposals.get_mut(&id) {
                p.superseded_kind = Some(molt_core::SupersededKind::Rebase);
            }
        }
        for id in stale {
            self.supersede_as_conflict(id);
            self.wiki_pending.remove(&id);
        }
    }

    /// Keep the lowest height `id` was provably held below.
    pub(crate) fn note_replay_held(&mut self, id: u64, height: u64) {
        let at = self.chain.replay_held_at.entry(id).or_insert(height);
        *at = (*at).min(height);
    }

    /// Did a block at `height` or above touch any of `paths`? A cut
    /// touches every path. The reopen's stand-in for the per-block walk a
    /// live seat ran (`supersede_verdict_survives_apply.md` §3).
    fn chain_moved_since(
        blocks: &[molt_core::ChainBlock],
        height: u64,
        paths: &std::collections::BTreeSet<String>,
    ) -> bool {
        blocks.iter().filter(|b| b.height >= height).any(|b| match &b.change {
            molt_core::ChainChange::Applied {
                surface: Surface::Memory,
                payload,
                ..
            } => Self::wiki_payload_paths(payload).is_some_and(|m| !m.is_disjoint(paths)),
            molt_core::ChainChange::Checkpoint { .. }
            | molt_core::ChainChange::CheckpointFolded { .. }
            | molt_core::ChainChange::CheckpointVault { .. } => true,
            _ => false,
        })
    }

    /// A4: a cut moved the base under every open wiki patch. None of them
    /// died of it (the tree is the same tree), so they are RE-BASED, not
    /// superseded - the flag says which, and the votes stay.
    pub(crate) fn mark_open_wiki_patches_rebased(&mut self) {
        for p in self.proposals.values_mut() {
            if p.surface == Surface::Memory
                && p.state == ProposalState::Proposed
                && p.payload.get("op").and_then(Value::as_str) == Some("wiki_patch")
            {
                p.superseded_kind = Some(molt_core::SupersededKind::Rebase);
            }
        }
    }

    /// Applied log of one surface, as wire values. Chat serializes its typed
    /// messages into the same JSON shape the log always had; a `channel`
    /// filter (chat only) keeps exactly the messages filing under that
    /// channel — exact [`ChannelRef`] equality, so Topic names match by
    /// exact string (pin P3) — and a `view` filter (chat only, orthogonal)
    /// narrows to one half of the retention window ([`chat_view_admits`]).
    /// Filtered rows keep their embedded ids; position-in-`applied` is not
    /// an addressing scheme. Each value rides with the proposal id it came
    /// from (`None` = no proposal origin: chat rows, pre-id dumps) — the
    /// snapshot splits the pairs into its `applied` / `applied_ids` tracks.
    pub(crate) fn applied_values(
        &self,
        surface: Surface,
        channel: Option<&ChannelRef>,
        view: Option<&str>,
    ) -> Vec<(Option<u64>, Value)> {
        if surface == Surface::Chat {
            // a deleted share reads unavailable on every frontend - a
            // read-time overlay from the fold, never a log write
            // (`delete_upload.md` D1)
            let deleted: std::collections::HashSet<molt_core::MessageId> = self
                .files_state()
                .into_iter()
                .filter(|(_, st)| matches!(st, crate::files_state::FileState::Deleted(_)))
                .map(|(id, _)| id)
                .collect();
            let mut rows: Vec<_> = self.stamped_chat(channel)
                .filter(|(_, m)| view != Some("unread") || self.chat_msg_unread(m))
                .collect();
            rows.sort_by_key(|(stamp, _)| *stamp);
            let logged = rows.into_iter().map(|(_, m)| m);
            let mut channels = crate::check::Channels::default();
            self.with_wake_lines(logged, channel, view)
                .map(|m| {
                    let mut v = serde_json::to_value(m).unwrap_or_default();
                    if deleted.contains(&m.id) {
                        if let Some(file) = v.get_mut("file").filter(|f| f.is_object()) {
                            file["available"] = Value::Bool(false);
                        }
                    }
                    let (quotes, withheld) = channels.of(self, &m.channel);
                    if let Some(row) = v.as_object_mut().filter(|_| quotes) {
                        // the MCP log keeps no such body
                        row.insert("external".to_string(), Value::Bool(true));
                        if withheld {
                            row.insert("body".to_string(), Value::String(String::new()));
                            row.remove("file");
                            row.insert("withheld".to_string(), Value::Bool(true));
                        }
                    }
                    (None, v)
                })
                .collect()
        } else {
            // the surface's applied log is the single-operator projection
            // plus the chain (real threshold) projection — one of the
            // two is always empty for a given workspace, so this is a concat
            let mut v = self.applied.get(&surface).cloned().unwrap_or_default();
            if let Some(chain) = self.chain.applied.get(&surface) {
                v.extend(chain.iter().cloned());
            }
            v
        }
    }

    /// `logged` with this node's wake lines filed in by time: group chat
    /// only, never unread, absent while `wake_chat_lines` is off. A
    /// read-time overlay - the lines are no log entries.
    fn with_wake_lines<'a>(
        &'a self,
        logged: impl Iterator<Item = &'a molt_core::ChatMessage> + 'a,
        channel: Option<&ChannelRef>,
        view: Option<&str>,
    ) -> impl Iterator<Item = &'a molt_core::ChatMessage> + 'a {
        let group = channel.map_or(true, |c| *c == ChannelRef::Group);
        let lines: &[molt_core::ChatMessage] = if group && view != Some("unread") {
            self.wake_lines()
        } else {
            &[]
        };
        let mut lines = lines.iter().peekable();
        let mut logged = logged.peekable();
        std::iter::from_fn(move || match (logged.peek(), lines.peek()) {
            (Some(m), Some(l)) if l.ts < m.ts => lines.next(),
            (Some(_), _) => logged.next(),
            (None, _) => lines.next(),
        })
    }

    /// Every distinct channel in the visible chat log, one pass (chat-bus
    /// pin P7): `Group` is always listed (even when empty); the rest follow
    /// in first-appearance order, which is deterministic because the log
    /// order is canonical. Deleted (tombstoned) messages still count for
    /// their channel — they are rows in the log. Messages past the chat
    /// retention window are filtered ([`State::chat_visible`]) so the
    /// sidebar counts agree with what the read exposes. Every open vote
    /// without a message yet follows, by id, with count 0.
    pub(crate) fn chat_channels(&self) -> Vec<ChannelInfo> {
        let mut infos = vec![ChannelInfo {
            channel: ChannelRef::Group,
            ..ChannelInfo::default()
        }];
        let mut pos: HashMap<ChannelRef, usize> = HashMap::from([(ChannelRef::Group, 0)]);
        for m in self.chat_visible() {
            let at = *pos.entry(m.channel.clone()).or_insert_with(|| {
                infos.push(ChannelInfo {
                    channel: m.channel.clone(),
                    ..ChannelInfo::default()
                });
                infos.len() - 1
            });
            infos[at].count += 1;
            infos[at].last_ts = infos[at].last_ts.max(m.ts);
            // B2: the engine-side unread count, so GUI and MCP agree
            if self.chat_msg_unread(m) {
                infos[at].unread += 1;
            }
        }
        // an open vote has its discussion before anyone posts in it
        let mut silent: Vec<u64> = self
            .proposals
            .iter()
            .filter(|(id, p)| {
                p.state == ProposalState::Proposed
                    && !pos.contains_key(&ChannelRef::Patch { id: ProposalId(**id) })
            })
            .map(|(id, _)| *id)
            .collect();
        silent.sort_unstable();
        infos.extend(silent.into_iter().map(|id| ChannelInfo {
            channel: ChannelRef::Patch { id: ProposalId(id) },
            ..ChannelInfo::default()
        }));
        // annotate each patch channel with its vote's lifecycle state, so
        // every frontend renders the decision from the same data. The
        // channel stays WRITABLE either way (2026-09-06); an unknown
        // referent stays `None` (Q4).
        // and each topic thread with its lifecycle (close state, end date)
        let lives = self.thread_lives();
        for i in &mut infos {
            match &i.channel {
                ChannelRef::Patch { id } => i.state = self.proposals.get(&id.0).map(|p| p.state),
                ChannelRef::Topic { name } => {
                    if let Some(life) = lives.get(name) {
                        i.closed_by = life.closed_by.clone().unwrap_or_default();
                        i.closed = life.closed_by.is_some();
                        i.expires_at = life.expires_at();
                    }
                }
                ChannelRef::Group => {}
            }
        }
        self.annotate_task_channels(&mut infos);
        self.annotate_request_channels(&mut infos);
        infos
    }

    /// The read contract: the (possibly channel- and view-filtered) applied
    /// log plus, on the chat surface, the always-unfiltered channel
    /// enumeration. `view` is the retention time axis ("today"/"archive",
    /// validated by the command handler); other surfaces ignore `channel`
    /// and `view` and keep `channels` empty.
    pub(crate) fn snapshot(
        &self,
        surface: Surface,
        channel: Option<ChannelRef>,
        view: Option<&str>,
    ) -> SurfaceSnapshot {
        // ONE organization fold for every card of the snapshot
        let eff = self.org_effective();
        let pending: Vec<ProposalView> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == surface && p.state == ProposalState::Proposed)
            .map(|(id, p)| self.view_over(*id, p, Some(&eff)))
            .collect();
        // the declined projection (Organization → Declined): newest decline
        // first, id as the deterministic tie-breaker (the proposals map is
        // a HashMap — never lean on its iteration order). A veto ages out
        // of the view on the chat-retention rhythm (0 = unknown, kept).
        let cutoff = self.chat_retention_cutoff();
        let mut declined: Vec<ProposalView> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == surface && p.state == ProposalState::Rejected)
            .filter(|(_, p)| !Self::aged_out_at(cutoff, p.declined_at))
            .map(|(id, p)| self.view_over(*id, p, Some(&eff)))
            .collect();
        declined.sort_by(|a, b| b.declined_at.cmp(&a.declined_at).then(b.id.0.cmp(&a.id.0)));
        // the applied projection (Organization → Accepted): each view names
        // the voters its sealed block proves — display data the raw applied
        // payloads cannot carry. Highest id first (blocks carry no time);
        // readers join to the log's order via `applied_ids` anyway.
        let mut accepted: Vec<ProposalView> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == surface && p.state == ProposalState::Applied)
            .map(|(id, p)| self.view_over(*id, p, Some(&eff)))
            .collect();
        accepted.sort_by_key(|v| std::cmp::Reverse(v.id.0));
        let (mut applied_ids, applied): (Vec<Option<u64>>, Vec<Value>) = self
            .applied_values(surface, channel.as_ref(), view)
            .into_iter()
            .unzip();
        // chat rows have no proposal origin: no track, not a row of nulls
        if surface == Surface::Chat {
            applied_ids.clear();
        }
        // Memory serves the folded BASE with every read — the one
        // projection GUI and MCP share (shared_memory_real.md WP-B)
        // the COUNT, not the tree (§4.10): the count is free off the
        // cached fold, the tree was a full copy per read
        let (wiki_docs, wiki_rev, wiki_base_pending) = if surface == Surface::Memory {
            match self.wiki_base() {
                Ok((tree, rev)) => (u64::try_from(tree.len()).unwrap_or(u64::MAX), rev, None),
                // K6: no tree yet, and the surface says so rather than
                // reporting an empty wiki
                Err(molt_core::MoltError::WikiBasePending { have, size, .. }) => (
                    0,
                    0,
                    Some(molt_core::WikiBaseProgress { have, size }),
                ),
                Err(_) => (0, 0, None),
            }
        } else {
            (0, 0, None)
        };
        SurfaceSnapshot {
            read_mark: (surface == Surface::Chat).then(|| applied.iter()
                .filter(|v| v["kind"] != "wake" && v["withheld"] != true)
                .filter_map(|v| v["id"].as_str()?.parse().ok())
                .collect()),
            surface,
            gated: surface.is_gated(),
            applied,
            applied_ids,
            pending,
            denied: declined.len(),
            declined,
            accepted,
            channels: if surface == Surface::Chat {
                self.chat_channels()
            } else {
                Vec::new()
            },
            wiki_docs,
            wiki_rev,
            wiki_base_pending,
            // E5: a prepared vault is invisible until enabled
            vault: (surface == Surface::Vault && (self.is_vault_republic() || !self.is_vault_prepared()))
                .then(|| self.vault_view()),
            // the chat is one window now — nothing is filed away, so there
            // is no second view to offer or hide. Kept on the wire (always
            // false) rather than removed, so an older reader that still asks
            // is told "no archive" instead of failing to decode.
            has_archive: false,
            board: (surface == Surface::Quests).then(|| self.board_view_json()),
            wallet: (surface == Surface::Wallet).then(|| Box::new(self.wallet_view())),
        }
    }

    /// Whether a pending proposal still awaits `member`'s approval. Chain
    /// governance knows exactly who signed; on the single-operator path
    /// the only recordable approval is the local member's own, so a peer's
    /// approval is honestly always still outstanding — nothing can ever
    /// deliver it in a context without chain governance.
    pub(crate) fn waits_on(&self, id: u64, p: &ProposalRecord, member: &str) -> bool {
        if p.state != ProposalState::Proposed {
            return false;
        }
        // a member who DECLINED has voted: the card stays open until the
        // declines can outvote the threshold, but it awaits nobody's voice
        // twice. Without this the members table counts a decided seat as
        // pending forever, and the wake hook nudges an agent on every open
        // for work it already answered.
        if p.decliners.iter().any(|d| d == member) {
            return false;
        }
        if self.is_chain_governed() {
            !self
                .chain.pending_sigs
                .get(&id)
                .is_some_and(|s| s.sigs.iter().any(|a| a.member == member))
        } else if member == self.member() {
            !Self::operator_approved(p)
        } else {
            true
        }
    }

    /// The Organization → Members table: one row per roster member. The
    /// identity anchor comes from the genesis (real on ritual-founded
    /// workspaces); presence is the REAL last-seen stamp, aged live at
    /// read time (a send-failure pin wins) — prose is rendered UI-side.
    pub(crate) fn members_view(&self) -> Vec<MemberView> {
        let uploads = self.uploads_shown();
        let now = self.presence_now();
        let splits = self.relay_splits();
        let dialable = self.dialable_group_relays();
        let me = self.member();
        let profiles = self.member_profiles();
        self.roster()
            .into_iter()
            .map(|member| {
                let identity_pk = self
                    .replica
                    .as_ref()
                    .and_then(|r| r.identities.iter().find(|i| i.member == member))
                    .map(|i| i.identity_pk.clone())
                    .unwrap_or_default();
                // a human-scale fingerprint: the key's leading 16 hex chars
                let id = identity_pk.get(..16).unwrap_or_default().to_string();
                let last_seen = self.member_last_seen(&member);
                let presence = self.presence_of(&member, last_seen, now);
                // R4: the split marker — one compact line naming the
                // counterpart(s) and this member's own first relay (the one
                // the others would have to add to bridge)
                let others: Vec<&str> = splits
                    .iter()
                    .filter_map(|(a, b)| match (&member == a, &member == b) {
                        (true, _) => Some(b.as_str()),
                        (_, true) => Some(a.as_str()),
                        _ => None,
                    })
                    .collect();
                // Q4: the ledger moves only by a membership block, so a
                // split this node already dials across needs a re-join
                let bridged = (member == me)
                    .then(|| {
                        others
                            .iter()
                            .flat_map(|o| self.member_relays(o))
                            .find(|r| dialable.contains(r))
                    })
                    .flatten();
                let split = if others.is_empty() {
                    String::new()
                } else if let Some(relay) = bridged {
                    format!("re-join to declare {relay}")
                } else {
                    let own = self.member_relays(&member).first().cloned().unwrap_or_default();
                    format!("no shared relay with {} ({own})", others.join(", "))
                };
                let profile = profiles.get(member.as_str());
                MemberView {
                    image: profile.map(|p| p.image.clone()).unwrap_or_default(),
                    description: profile.map(|p| p.desc.to_string()).unwrap_or_default(),
                    open_proposals: self
                        .proposals
                        .iter()
                        .filter(|(pid, p)| self.waits_on(**pid, p, &member))
                        .count(),
                    uploads: uploads.iter().filter(|u| u.member == member).count(),
                    split,
                    member,
                    id,
                    identity_pk,
                    last_seen,
                    presence,
                }
            })
            .collect()
    }

    /// The Shared Files → Temporary Uploads table: every file shared into the chat
    /// (within the retention window — [`State::chat_visible`]), in log order.
    /// Only metadata — the bytes move user-to-user over a dedicated encrypted
    /// queue, which is why a download needs the sharer online; the checksum
    /// is the real sha256. Uploads are ephemeral exactly like chat:
    /// `expires_ts` is the REAL retention deadline (`ts` + the org's
    /// `retention_days` — the one knob chat filters on; 0 = unknown age,
    /// no deadline), past which the share leaves every read surface.
    pub(crate) fn uploads_view(&self) -> Vec<UploadView> {
        use crate::files_state::{FileState, ShareIdentity};
        let retention_secs = self.org_effective().retention_days * 86_400;
        let me = self.member();
        let now = self.presence_now();
        // "sharer online?" from the REAL stamps, aged at read time (self is
        // always online, a send-failure pin wins) — a never-seen sharer is
        // honestly offline
        let presence = |member: &str| self.presence_of(member, self.member_last_seen(member), now);
        let holders = self.mirror_holders();
        // the open files vote per share; an older build's vote can sit
        // beside a current one, so the lowest id wins, not map order
        let mut open: Vec<(&u64, &ProposalRecord)> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == Surface::Files && p.state == ProposalState::Proposed)
            .collect();
        open.sort_unstable_by_key(|(pid, _)| **pid);
        let mut votes: HashMap<String, molt_core::UploadVote> = HashMap::new();
        for (pid, p) in open {
            let (Some(share), Some(op)) = (
                p.payload.get("id").and_then(Value::as_str),
                p.payload.get("op").and_then(Value::as_str),
            ) else {
                continue;
            };
            votes.entry(share.to_string()).or_insert_with(|| molt_core::UploadVote {
                op: op.to_string(),
                proposal: ProposalId(*pid),
                mine_open: self.waits_on(*pid, p, &me),
            });
        }
        let row = |id: molt_core::MessageId, ident: ShareIdentity, available: bool, expires_ts: u64, persistent: bool| {
            let mine = ident.by == me;
            let pieces = ident.pieces;
            // R21: my own share whose file was replaced on disk is no
            // longer the file the republic knows - it is not available
            // and it does not serve
            let changed = mine && self.share_file_changed(&id, ident.size);
            let available = available && !changed;
            // a holder OTHER than the sharer means the bytes survive the
            // sharer going offline; the sharer holding its own file does not
            let mirrored = holders
                .get(&id)
                .is_some_and(|h| h.iter().any(|m| *m != ident.by));
            let mut u = UploadView {
                id,
                member: ident.by.clone(),
                ts: ident.shared_ts,
                name: ident.name,
                kind: ident.kind,
                size: ident.size,
                available,
                expires_ts,
                online: ident.by == me || presence(&ident.by) != 2,
                // the sharer's log-anchored sha256 ("" = legacy share,
                // honestly unknown) — what a download must reproduce
                checksum: ident.checksum,
                download: self.download_view(&id, &ident.by).map(Box::new),
                // §5.5 + D4: ONE derived word, in the precedence
                // changed > gone > mirrored > relay-held > sharer-only
                // ("gone" is nowhere, so it cannot outrank a holder)
                availability: if changed {
                    "changed"
                } else if !available && !mirrored && !self.files.series.contains_key(&id) {
                    "gone"
                } else if mirrored {
                    "mirrored"
                } else if self.files.series.contains_key(&id) {
                    "relay-held"
                } else {
                    "sharer-only"
                }
                .to_string(),
                persistent,
                // mirroring §3.4: who holds the whole series (this seat's
                // own shares count), and this seat's own copy
                mirrors: u32::try_from(holders.get(&id).map_or(0, Vec::len)).unwrap_or(u32::MAX),
                mirror_held: self.mirror_held_of(&id, mine, pieces).0,
                mirror_of: self.mirror_held_of(&id, mine, pieces).1,
                only_on: match holders.get(&id).map(Vec::as_slice) {
                    Some([one]) if persistent => one.clone(),
                    _ => String::new(),
                },
                local: String::new(),
                vote: votes.get(&id.to_string()).cloned(),
                serving: self.serving_view(&id),
            };
            u.local = crate::upload_refs::local_word(&self.local_copy_of(&u)).to_string();
            u
        };
        // the plain shares: chat messages inside the window that no vote
        // touched (a voted share renders from its block below)
        let states = self.files_state();
        let mut rows: Vec<UploadView> = self
            .chat_visible()
            .filter(|m| !states.contains_key(&m.id))
            .filter_map(|m| {
                m.file.as_ref().map(|f| {
                    let ident = ShareIdentity {
                        by: m.from.clone(),
                        name: f.name.clone(),
                        kind: f.kind.clone(),
                        size: f.size,
                        checksum: f.checksum.clone(),
                        shared_ts: m.ts,
                        key_b64: f.key_b64.clone(),
                        pieces: f.pieces,
                        root: f.root.clone(),
                    };
                    let expires = if m.ts == 0 { 0 } else { m.ts.saturating_add(retention_secs) };
                    row(m.id, ident, f.available, expires, false)
                })
            })
            .collect();
        // the voted shares: identity from the block, availability from the
        // live message while it is still in the log
        let mut voted: Vec<(&molt_core::MessageId, &FileState)> = states.iter().collect();
        voted.sort_by_key(|(id, _)| **id);
        let clock = crate::now_secs();
        for (id, st) in voted {
            // the live message's word, else the block's (a foreign share is
            // what the vote said, an own one needs its path)
            let available = self
                .chat_by_id(id)
                .ok()
                .and_then(|(_, m)| crate::files_state::live_share(m))
                .filter(|(m, _)| st.identity().admits_live(m))
                .map(|(_, available)| available)
                .unwrap_or_else(|| {
                    st.identity().by != me || self.files.share_paths.contains_key(id)
                });
            match st {
                FileState::Persistent(meta) => rows.push(row(*id, meta.clone(), available, 0, true)),
                FileState::Unpersisted(meta, at) => {
                    let deadline = at.saturating_add(retention_secs);
                    if deadline >= clock {
                        rows.push(row(*id, meta.clone(), available, deadline, false));
                    }
                }
                // a delete vote: no row in either table
                FileState::Deleted(_) => {}
            }
        }
        rows
    }

    /// The group relays' learned event-size caps, in pool order
    /// (`relay_pool.md` §5.3).
    fn relay_caps(&self, misses: &molt_net::relay_size::SizeMissView) -> Vec<molt_core::RelayCap> {
        let caps = molt_net::relay_size::caps();
        self.dialable_group_relays()
            .into_iter()
            .filter_map(|url| {
                let c = caps.get(&url)?;
                Some(molt_core::RelayCap {
                    cap: c.bytes,
                    source: c.source.as_str().to_string(),
                    missed: misses.per_relay.get(&url).copied().unwrap_or(0),
                    url,
                })
            })
            .collect()
    }

    /// The group relay with the smallest known cap below `bytes`.
    fn relay_below(&self, bytes: u64) -> Option<(String, u64)> {
        let caps = molt_net::relay_size::caps();
        self.dialable_group_relays()
            .into_iter()
            .filter_map(|url| caps.get(&url).map(|c| (url, c.bytes)))
            .filter(|(_, cap)| *cap < bytes)
            .min_by_key(|(_, cap)| *cap)
    }

    /// The pre-send warning: a proposal larger than a group relay takes
    /// still goes, but its proposer hears which relay will miss it.
    fn relay_cap_warning(&self, surface: Surface, payload: &Value) -> Option<String> {
        if molt_net::relay_size::caps().is_empty() {
            return None;
        }
        let bytes = proposal_wire_bytes(surface, payload, &self.roster(), self.lock_enabled());
        let (url, cap) = self.relay_below(bytes)?;
        Some(format!("{WARN_RELAY_CAP}: {} KiB, {url} takes {} KiB", bytes.div_ceil(1024), cap / 1024))
    }

    /// This seat's open proposals larger than a group relay's known cap.
    fn oversize_proposals(&self) -> Vec<molt_core::OversizeProposal> {
        if molt_net::relay_size::caps().is_empty() {
            return Vec::new();
        }
        let (me, roster, lock) = (self.member(), self.roster(), self.lock_enabled());
        let open: Vec<(u64, &molt_core::ProposalRecord)> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.state == ProposalState::Proposed && p.by == me)
            .map(|(id, p)| (*id, p))
            .collect();
        self.wire_sizes.retain(|id| open.iter().any(|(o, _)| *o == id));
        let mut out: Vec<molt_core::OversizeProposal> = open
            .into_iter()
            .filter_map(|(id, p)| {
                let bytes = self
                    .wire_sizes
                    .get((id, roster.len(), lock), || proposal_wire_bytes(p.surface, &p.payload, &roster, lock));
                let (relay, cap) = self.relay_below(bytes)?;
                Some(molt_core::OversizeProposal { id, bytes, relay, cap })
            })
            .collect();
        out.sort_by_key(|o| o.id);
        out
    }

    /// The group relays' refusal tallies, in pool order, keyed as the
    /// publish path dials them.
    fn relay_refusals(&self) -> Vec<molt_core::RelayRefusals> {
        let seen = molt_net::relay_refusal::refusals();
        self.dialable_group_relays()
            .iter()
            .filter_map(|url| {
                let r = seen.get(url)?;
                Some(molt_core::RelayRefusals {
                    url: url.clone(),
                    busy: r.busy,
                    last_refusal: r.last_shape.to_string(),
                    last_refusal_at: r.last_at,
                })
            })
            .collect()
    }

    pub(crate) fn status(&self) -> StatusView {
        // the activity trio counts REAL last-seen stamps per window; the
        // local member always counts (it is the one asking), a never-seen
        // member counts nowhere
        let now = self.presence_now();
        let me = self.member();
        let active_within = |member: &str, window_secs: u64| {
            if member == me {
                return true;
            }
            let last_seen = self.member_last_seen(member);
            last_seen != molt_core::MemberInfo::NEVER
                && now.saturating_sub(last_seen) <= window_secs
        };
        let roster = self.roster();
        let active_1h = roster.iter().filter(|m| active_within(m, 3_600)).count();
        let active_24h = roster.iter().filter(|m| active_within(m, 86_400)).count();
        let active_7d = roster.iter().filter(|m| active_within(m, 604_800)).count();
        let surfaces = Surface::ALL
            .into_iter()
            .map(|s| {
                let pending = self
                    .proposals
                    .values()
                    .filter(|p| p.surface == s && p.state == ProposalState::Proposed)
                    .count();
                let applied = if s == Surface::Chat {
                    // count what the read contract shows (retention window)
                    self.chat_visible().count()
                } else {
                    self.applied.get(&s).map(|v| v.len()).unwrap_or(0)
                        + self.chain.applied.get(&s).map(|v| v.len()).unwrap_or(0)
                };
                SurfaceStat {
                    surface: s,
                    gated: s.is_gated(),
                    implemented: s.is_implemented(),
                    applied,
                    pending,
                }
            })
            .collect();
        let eff = self.org_effective();
        let persistent: std::collections::HashSet<molt_core::MessageId> = self
            .files_state()
            .into_iter()
            .filter(|(_, s)| matches!(s, crate::files_state::FileState::Persistent(_)))
            .map(|(id, _)| id)
            .collect();
        let (open_proposals, open_proposals_max) = self.own_open_cards();
        let size_misses = self.group_net.as_ref().map(|g| g.handle.size_misses()).unwrap_or_default();
        StatusView {
            member: self.member(),
            members: roster,
            threshold: self.threshold(),
            surfaces,
            founded_ts: self.replica.as_ref().map(|r| r.founded_ts).unwrap_or(0),
            active_1h,
            active_24h,
            active_7d,
            image: eff.image,
            name: eff.name,
            agenda: eff.agenda,
            chat_retention_days: eff.retention_days,
            thread_retention_days: eff.thread_retention_days,
            // the group's pool, from the live transport material — NOT this
            // node's own settings pool, which is a different list (what I can
            // dial vs. what the group agreed on)
            relays: self
                .nostr
                .as_ref()
                .map(|n| n.relays.clone())
                .unwrap_or_default(),
            missing_relays: self.missing_group_relays(),
            relay_refusals: self.relay_refusals(),
            relay_size: Box::new(molt_core::RelaySizeStatus {
            relay_caps: self.relay_caps(&size_misses),
            partial_frames: molt_core::PartialFrames {
                total: size_misses.total,
                recent: size_misses
                    .recent
                    .iter()
                    .map(|f| molt_core::PartialFrame {
                        bytes: f.bytes,
                        at: f.at,
                        landed: u32::try_from(f.landed.len()).unwrap_or(u32::MAX),
                        missed: f.missed.clone(),
                    })
                    .collect(),
            },
            oversize_proposals: self.oversize_proposals(),
            }),
            // recovery exists exactly here — the frontends key the per-member
            // "recovery link" action on this (never on the member's presence:
            // a recovery link is FOR an unreachable member)
            chain_governed: self.is_chain_governed(),
            below_majority: self.below_majority(),
            chain_diverged: self.chain.diverged.values().cloned().collect(),
            // the nav renders this list: a prepared vault only once enabled
            features: {
                let mut f: Vec<String> = self
                    .effective_features()
                    .into_iter()
                    .filter(|f| Surface::parse(f).map_or(true, |s| self.feature_on(s)))
                    .collect();
                let wallet = Surface::Wallet.as_str();
                if self.feature_on(Surface::Wallet) && !f.iter().any(|k| k == wallet) {
                    f.push(wallet.to_string());
                    f.sort();
                }
                f
            },
            vault_enable: self.vault_enable(),
            vault_rotation_wait: match self.is_vault_republic() && !self.vault_rotation_enabled() {
                true => self.vault_rotation_not_ready().unwrap_or_default(),
                false => String::new(),
            },
            consulate_bots_wait: match self.is_chain_governed() && !self.bots_enabled() {
                true => self.bots_not_ready(true).unwrap_or_default(),
                false => String::new(),
            },
            consulate_mode: self.consulate_enabled().then(|| self.consulate_mode().value),
            diplomacy_mode: self.diplomacy_enabled().then(|| self.diplomacy_mode().value),
            // the honest downscale target a frontend fits a picture to
            // before proposing — this republic's own derived headroom
            image_budget: u64::try_from(member_image_budget(&me, &self.roster())).unwrap_or(0),
            // A5: distance and silence, beside the contradiction detector
            chain_lag: self.chain_lag(),
            chain_sync: Box::new(self.chain_sync()),
            inbound_held: self.inbound_held_view(),
            before_this_device: self.delivery.before_join,
            seats: {
                let mut seats = self.seat_syncs(&persistent);
                self.fill_seat_reports(&mut seats);
                seats
            },
            mls_epoch: self.group_net.as_ref().and_then(|g| g.mls.lock().ok().map(|m| m.epoch())).unwrap_or(0),
            persistent_files: u32::try_from(persistent.len()).unwrap_or(u32::MAX),
            evicted: self.delivery.evicted,
            restored_elsewhere: self.seat_restored_elsewhere(),
            mls_behind: self.delivery.mls_behind,
            own_log_unreadable: self.own_log_unreadable(),
            open_proposals,
            open_proposals_max,
            behind: self.delivery.behind.clone(),
            bases: Box::new(molt_core::BaseStatus { serving: self.base_serving_view(), fetch: self.base_fetch_view() }),
            resend_held: self.delivery.resend_held.as_ref().map(|(o, _)| o.clone()).unwrap_or_default(),
            resend_held_since: self.delivery.resend_held.as_ref().map_or(0, |(_, s)| *s),
            effects_waiting: Box::new(self.effects_waiting()),
        }
    }
}

/// The warning codes `wiki_edit` answers with and `allow_warnings` takes
/// (E1). One per FAMILY: acknowledging a stale name collision must not
/// also wave through a foreign rewrite.
pub(crate) const WARN_HEADER: &str = "header";
/// A proposal larger than a group relay takes: a warning, never a refusal
/// (`relay_pool.md` §5.3).
pub(crate) const WARN_RELAY_CAP: &str = "relay_cap";
/// A touched path an open proposal already touches.
pub(crate) const WARN_OPEN_PATH: &str = "open_path";
/// A rename's incoming links - rewritten, kept, or left in an open card.
pub(crate) const WARN_RENAME_LINK: &str = "rename_link";
/// A title or alias that already names another page.
pub(crate) const WARN_NAME_COLLISION: &str = "name_collision";
/// `content` over a page another seat last wrote.
pub(crate) const WARN_FOREIGN_REWRITE: &str = "foreign_rewrite";
/// An `upload:` reference that does not resolve to one usable file.
pub(crate) const WARN_FILE_REF: &str = "file_ref";
/// A schema violation the patch would leave; reported, never refused.
pub(crate) const WARN_SCHEMA: &str = "schema";

/// The schema's path, read as YAML and never as a page.
const ONTOLOGY: &str = wiki_index::ontology::PATH;

#[cfg(test)]
thread_local! {
    /// `schema_warnings` runs on this thread (cost tests).
    pub(crate) static SCHEMA_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Tag one family's messages with its code.
fn coded(code: &'static str, msgs: Vec<String>) -> impl Iterator<Item = (&'static str, String)> {
    msgs.into_iter().map(move |m| (code, m))
}

/// The count always, the names while they still fit on a line.
fn name_a_few(paths: &[String]) -> String {
    /// Beyond this the list stops being scannable.
    const SHOW: usize = 5;
    let shown: Vec<&str> = paths.iter().take(SHOW).map(String::as_str).collect();
    let rest = paths.len().saturating_sub(shown.len());
    let tail = if rest == 0 {
        String::new()
    } else {
        format!(", +{rest}")
    };
    let n = paths.len();
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} page{plural} ({}{tail})", shown.join(", "))
}

/// One patch file as the change history records it (§4.11): the path the
/// change LEFT behind, what it did, and - on a rename - where it moved
/// from. Coalescing across revisions happens at read time, not here.
/// Every path one edit names — the restriction the working copy needs.
fn edit_paths(edit: &molt_core::WikiEdit) -> Vec<String> {
    use molt_core::WikiEdit;
    match edit {
        WikiEdit::Create { path, .. }
        | WikiEdit::Content { path, .. }
        | WikiEdit::Replace { path, .. }
        | WikiEdit::SetProps { path, .. }
        | WikiEdit::AddRelation { path, .. }
        | WikiEdit::Delete { path } => vec![path.clone()],
        WikiEdit::Rename { from, to } => vec![from.clone(), to.clone()],
        WikiEdit::Schema => vec![ONTOLOGY.to_string()],
    }
}

/// Does a patch WRITE any of these needles? Added and kept body lines
/// only, so the `+++ b/path` and `diff --git` headers of a patch that
/// merely touches the path are not read as a link to it.
fn patch_writes_any(patch: &str, needles: &[String]) -> bool {
    patch
        .lines()
        .filter(|l| !l.starts_with("+++"))
        .filter_map(|l| l.strip_prefix('+').or_else(|| l.strip_prefix(' ')))
        .any(|body| needles.iter().any(|n| body.contains(n.as_str())))
}

/// The names a document CLAIMS besides its path: the header `title` and
/// its aliases - the two routes the name index binds by (B3).
fn declared_wiki_names(doc: &str) -> Vec<(&'static str, String)> {
    let Some(props) = wiki_index::front_matter::properties(doc).0 else {
        return Vec::new();
    };
    let mut out: Vec<(&'static str, String)> = props
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| vec![("title", t.to_string())])
        .unwrap_or_default();
    out.extend(
        wiki_index::graph::string_list(props.get("aliases"))
            .into_iter()
            .map(|a| ("alias", a)),
    );
    out
}

/// Where a repeated `old` hit, as 1-based line numbers (G11). Non-empty
/// needle, non-overlapping like `str::matches`; ten are enough to widen it.
fn match_lines(doc: &str, needle: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut from = 0usize;
    let mut extra = 0usize;
    while let Some(at) = doc[from..].find(needle) {
        let abs = from + at;
        if lines.len() < 10 {
            lines.push((doc[..abs].matches('\n').count() + 1).to_string());
        } else {
            extra += 1;
        }
        from = abs + needle.len();
    }
    let shown = lines.join(", ");
    if extra > 0 {
        format!("lines {shown} +{extra} more")
    } else {
        format!("lines {shown}")
    }
}

fn invalid_path(path: &str) -> MoltError {
    MoltError::BadPayload(format!("invalid path: {}", path.escape_debug()))
}

fn wiki_touch_of(f: &molt_core::wiki_fold::PatchFile) -> crate::WikiTouch {
    let renamed = f.renamed && !f.deleted;
    crate::WikiTouch {
        path: f.display_path().to_string(),
        kind: if f.deleted {
            "deleted"
        } else if renamed {
            "renamed"
        } else if f.added {
            "added"
        } else {
            "modified"
        },
        from: renamed.then(|| f.old_path.clone()),
    }
}

/// The read-time half of [`Command::WikiChanges`]: the history above
/// `since_rev` coalesced to ONE entry per path.
///
/// A rename re-keys the entry onto the new path and carries two things
/// with it: `from`, so an agent holding the old path learns where it went,
/// and the window's FIRST kind. That first kind DECIDES the answer where
/// it is `added`: to a caller at `since_rev` such a document is simply NEW
/// at its final path, however it moved or was edited in between - and
/// where it was deleted again the entry is dropped, because telling a
/// caller to forget a path it never saw is a wrong answer and a
/// `wiki_get` on it fails. Every other path reads with its LATEST kind and
/// the revision it last moved at.
fn coalesce_wiki_changes<'a>(
    history: impl Iterator<Item = &'a crate::WikiRevChanges>,
    since_rev: u64,
) -> Vec<molt_core::WikiChange> {
    let mut seen: std::collections::BTreeMap<String, (&'static str, molt_core::WikiChange)> =
        std::collections::BTreeMap::new();
    for entry in history.filter(|e| e.rev > since_rev) {
        for item in &entry.items {
            let mut from = item.from.clone();
            let mut first = item.kind;
            if let Some(old) = item.from.as_ref() {
                // the old path leaves the list: its disappearance IS the
                // rename, which `from` already states
                if let Some((was, prev)) = seen.remove(old) {
                    first = was;
                    from = prev.from.or(from);
                }
            }
            if let Some((was, prev)) = seen.get(&item.path) {
                first = was;
                from = from.or_else(|| prev.from.clone());
            }
            seen.insert(
                item.path.clone(),
                (
                    first,
                    molt_core::WikiChange {
                        path: item.path.clone(),
                        kind: item.kind.to_string(),
                        rev: entry.rev,
                        from,
                    },
                ),
            );
        }
    }
    seen.into_values()
        .filter_map(|(first, mut c)| {
            if first != "added" {
                return Some(c);
            }
            if c.kind == "deleted" {
                return None;
            }
            c.kind = "added".to_string();
            c.from = None;
            Some(c)
        })
        .collect()
}

/// The ONE word `wiki_get`, `wiki_edit` and `wiki_health` give a resolved
/// file reference (`wiki_files_and_images.md` §3.7). `ambiguous` outranks
/// the rest: nothing was named, so there is nothing else to say.
fn upload_ref_state_word(r: &crate::upload_refs::UploadResolution) -> &'static str {
    if r.ambiguous {
        "ambiguous"
    } else if r.upload.is_none() {
        "unknown"
    } else if r.temporary {
        "temporary"
    } else if matches!(
        r.local,
        molt_core::LocalCopy::None | molt_core::LocalCopy::Partial { .. }
    ) {
        "remote"
    } else {
        "local"
    }
}

#[cfg(test)]
mod wire_size_tests {
    use super::WireSizes;

    /// A status poll measures each open proposal once per roster size and
    /// mode, and forgets proposals that left the vote.
    #[test]
    fn an_open_proposals_wire_size_is_measured_once() {
        let sizes = WireSizes::default();
        let calls = std::cell::Cell::new(0);
        let measure = || {
            calls.set(calls.get() + 1);
            70_000
        };
        assert_eq!(sizes.get((1, 3, false), measure), 70_000);
        assert_eq!(sizes.get((1, 3, false), measure), 70_000);
        assert_eq!(calls.get(), 1);
        sizes.get((1, 4, false), measure);
        assert_eq!(calls.get(), 2, "another roster measures again");
        sizes.retain(|id| id != 1);
        sizes.get((1, 3, false), measure);
        assert_eq!(calls.get(), 3, "a forgotten proposal measures again");
    }
}

#[cfg(test)]
mod upload_ref_state_tests {
    use molt_core::LocalCopy;

    use super::upload_ref_state_word;
    use crate::upload_refs::UploadResolution;

    fn view() -> molt_core::UploadView {
        molt_core::UploadView {
            id: molt_core::MessageId::default(),
            member: "me".to_string(),
            ts: 0,
            name: "netz.png".to_string(),
            kind: "Image".to_string(),
            size: 1,
            available: true,
            expires_ts: 0,
            online: true,
            checksum: "3f9a2c1b7e04".to_string(),
            download: None,
            availability: "sharer-only".to_string(),
            local: "own".to_string(),
            persistent: true,
            mirrors: 0,
            mirror_held: 0,
            mirror_of: 0,
            only_on: String::new(),
            serving: None,
            vote: None,
        }
    }

    fn res(upload: bool, ambiguous: bool, temporary: bool, local: LocalCopy) -> UploadResolution {
        UploadResolution {
            upload: upload.then(view),
            ambiguous,
            temporary,
            local,
        }
    }

    /// The five words, including the one no real share table can produce:
    /// two PERSISTENT files sharing a 12-hex prefix is a 48-bit collision,
    /// so the `ambiguous` branch is pinned here and nowhere else.
    #[test]
    fn every_resolution_gets_its_word() {
        assert_eq!(upload_ref_state_word(&res(false, false, false, LocalCopy::None)), "unknown");
        assert_eq!(upload_ref_state_word(&res(false, true, false, LocalCopy::None)), "ambiguous");
        assert_eq!(
            upload_ref_state_word(&res(true, true, false, LocalCopy::None)),
            "ambiguous",
            "an ambiguous prefix names nothing, whatever else is set"
        );
        assert_eq!(
            upload_ref_state_word(&res(true, false, true, LocalCopy::Own { path: "/x".into() })),
            "temporary",
            "the bytes being here does not make an expiring share embeddable"
        );
        assert_eq!(upload_ref_state_word(&res(true, false, false, LocalCopy::None)), "remote");
        assert_eq!(
            upload_ref_state_word(&res(true, false, false, LocalCopy::Partial { held: 1, of: 4 })),
            "remote",
            "half a mirror is not a local copy"
        );
        for local in [
            LocalCopy::Own { path: "/x".into() },
            LocalCopy::Downloaded { path: "/x".into() },
            LocalCopy::Mirrored,
        ] {
            assert_eq!(upload_ref_state_word(&res(true, false, false, local)), "local");
        }
    }
}

#[cfg(test)]
mod wiki_graph_dirty_tests {
    /// The dirty paths outlive a refresh that finds no graph: they are the
    /// delta the off-actor build's result still has to fold on (round 2,
    /// found by the Part B agent). Taking them early left the installed
    /// graph stale for good.
    #[test]
    fn a_refresh_without_a_graph_keeps_the_dirty_paths() {
        let mut st = crate::tests::plain_state();
        st.wiki_graph = None;
        st.wiki_graph_dirty.insert("people/anna.md".to_string());
        st.refresh_wiki_graph();
        assert!(
            st.wiki_graph_dirty.contains("people/anna.md"),
            "the delta waits for the build"
        );
    }
}

#[cfg(test)]
mod size_gate_tests {
    use super::*;
    use base64::Engine as _;
    use serde_json::json;

    /// L10: the retention pair carries MACHINE values — the unit renders
    /// in the frontends, per language ("7 days → 30 days" leaked English
    /// into the German card, and the value string is display-only).
    #[test]
    fn the_retention_pair_carries_machine_values_not_english() {
        let eff = OrgEffective {
            name: String::new(),
            agenda: String::new(),
            retention_days: 7,
            thread_retention_days: 7,
            image: String::new(),
            relays: String::new(),
            features: String::new(),
        };
        let rec = molt_core::ProposalRecord::new(molt_core::Surface::Organization, json!({ "op": "set_chat_retention", "value": "30" }), String::new());
        let (current, proposed) = change_summary(&eff, &rec);
        assert_eq!((current.as_str(), proposed.as_str()), ("7", "30"));
    }

    fn roster() -> Vec<molt_core::MemberId> {
        ["walter", "petra", "hannelore-von-und-zu"]
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// A decodable image of exactly `len` bytes: a 2x2 BMP header padded out.
    /// The sniff reads only the header, so the padding rides free — which is
    /// what makes an arbitrary SIZE testable without shipping a fixture.
    fn padded_bmp(len: usize) -> Vec<u8> {
        let mut b = crate::tests::tiny_bmp_header(2, 2);
        b.resize(len.max(b.len()), 0x00);
        b
    }

    fn image_payload(bytes: &[u8]) -> Value {
        json!({
            "op": "set_image",
            "title": "t",
            "value": "logo.png",
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    /// **The keystone: the gate and the transport agree.**
    ///
    /// The largest payload the propose path accepts must frame inside the
    /// budget `RelayRuntime::publish` enforces — measured through the same
    /// cost model `molt-net/tests/group_frame_budget.rs` pins against the
    /// real pipeline. This is the assertion whose absence let a 256 KiB cap
    /// sit in front of a 128 KiB transport for as long as it did.
    #[test]
    fn the_largest_accepted_payload_frames_inside_the_transport_budget() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &image_payload(&[]), &roster);
        let payload = image_payload(&padded_bmp(headroom));

        assert!(
            payload_fits(Surface::Organization, &payload, &roster),
            "the advertised headroom of {headroom} B is not itself accepted"
        );
        let plaintext = applied_block_plaintext_len(Surface::Organization, &payload, &roster);
        let cost = u64::try_from(molt_net::envelope::frame_cost(plaintext)).expect("cost fits");
        assert!(
            cost <= molt_net::relay_runtime::DEFAULT_SIZE_BUDGET,
            "a payload at the accepted ceiling frames to {cost} B, over the \
             {} B publish budget - every proposal at the cap would wedge the outbox",
            molt_net::relay_runtime::DEFAULT_SIZE_BUDGET
        );
    }

    /// …and the headroom is the REAL edge, not a number with slack behind it:
    /// three more decoded bytes are one base64 quantum too many.
    #[test]
    fn one_quantum_above_the_headroom_is_refused() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &image_payload(&[]), &roster);
        let payload = image_payload(&padded_bmp(headroom + 3));
        assert!(
            !payload_fits(Surface::Organization, &payload, &roster),
            "the headroom leaves slack, so it is not the derived edge"
        );
    }

    /// The refusal names the number to aim at, and names it in the unit the
    /// human picked the file in.
    #[test]
    fn the_refusal_names_the_size_that_would_fit() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &image_payload(&[]), &roster);
        let payload = image_payload(&padded_bmp(headroom * 2));
        let err = validate_payload_fits(Surface::Organization, &payload, &roster, false)
            .expect_err("an oversized image is refused");
        let MoltError::BadPayload(msg) = err else {
            panic!("expected BadPayload");
        };
        assert!(
            msg.contains(&format!("{} KiB", headroom / 1024)),
            "the refusal does not say what fits: {msg}"
        );
    }

    /// **The gate is not about images.** A charter long enough to blow the
    /// same budget is refused by the same rule, with a message that does not
    /// mislead the reader into looking for a picture.
    #[test]
    fn an_over_long_charter_is_refused_by_the_same_rule() {
        let roster = roster();
        let payload = json!({
            "op": "set_charter",
            "value": "x".repeat(transport_plaintext_ceiling() + 1),
        });
        let err = validate_payload_fits(Surface::Organization, &payload, &roster, false)
            .expect_err("an over-long charter is refused");
        let MoltError::BadPayload(msg) = err else {
            panic!("expected BadPayload");
        };
        assert!(
            !msg.contains("image"),
            "a charter refusal must not send the reader hunting for an image: {msg}"
        );
    }

    /// The regression this whole change exists for: the accepted ceiling is
    /// FAR below the 256 KiB that used to be allowed, and still large enough
    /// for a real logo — so the answer was "derive the cap", not "images
    /// cannot ride the chain".
    #[test]
    fn the_derived_ceiling_replaces_the_chosen_one() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &image_payload(&[]), &roster);
        eprintln!("MEASURED image headroom: {} KiB", headroom / 1024);
        assert!(
            headroom < 256 * 1024 / 2,
            "the derived headroom {headroom} B is not meaningfully below the 256 KiB \
             that was there before - nothing was reconciled"
        );
        assert!(
            headroom >= 32 * 1024,
            "only {headroom} B fits - too small for a logo; the answer would have to \
             be structural (a hash in the block, bytes elsewhere)"
        );
    }

    /// A bigger republic pays for its own seats: every seat's attestation
    /// rides the block, so the headroom shrinks as `n` grows. It must shrink
    /// — a ceiling blind to the roster is the same class of mistake again.
    #[test]
    fn a_larger_roster_leaves_less_room() {
        let small = image_headroom(Surface::Organization, &image_payload(&[]), &roster());
        let big: Vec<molt_core::MemberId> =
            (0..50).map(|i| format!("member-number-{i:03}")).collect();
        let large = image_headroom(Surface::Organization, &image_payload(&[]), &big);
        assert!(
            large < small,
            "50 seats ({large} B) left as much room as 3 ({small} B) - the block's \
             own signatures are not being counted"
        );
    }

    // ---- member profiles (`member_profiles_plan.md` §2) ----------------

    fn member_image_payload(bytes: &[u8]) -> Value {
        json!({
            "op": "set_member_image",
            "member": "walter",
            "value": "face.png",
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    /// A profile picture is gated by the SAME derived ceiling as the org
    /// logo — no second, chosen cap — and the headroom is the real edge.
    #[test]
    fn a_member_image_rides_the_same_derived_ceiling() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &member_image_payload(&[]), &roster);
        assert!(
            payload_fits(
                Surface::Organization,
                &member_image_payload(&padded_bmp(headroom)),
                &roster
            ),
            "the advertised headroom of {headroom} B is not itself accepted"
        );
        assert!(
            !payload_fits(
                Surface::Organization,
                &member_image_payload(&padded_bmp(headroom + 3)),
                &roster
            ),
            "the headroom leaves slack, so it is not the derived edge"
        );
    }

    /// …and an oversized avatar's refusal names the IMAGE and the size that
    /// would fit, like the org logo's does.
    #[test]
    fn the_member_image_refusal_names_the_size_that_would_fit() {
        let roster = roster();
        let headroom = image_headroom(Surface::Organization, &member_image_payload(&[]), &roster);
        let payload = member_image_payload(&padded_bmp(headroom * 2));
        let err = validate_payload_fits(Surface::Organization, &payload, &roster, false)
            .expect_err("an oversized avatar is refused");
        let MoltError::BadPayload(msg) = err else {
            panic!("expected BadPayload");
        };
        assert!(msg.contains("image"), "the refusal must name the image: {msg}");
        assert!(
            msg.contains(&format!("{} KiB", headroom / 1024)),
            "the refusal does not say what fits: {msg}"
        );
    }

    /// A profile picture is rendered in a square box on every frontend, so
    /// the engine refuses a non-square one (h) — naming the dimensions it
    /// actually got. The org logo stays unconstrained.
    #[test]
    fn a_member_image_must_be_square() {
        let mut wide = crate::tests::tiny_bmp_header(4, 2);
        wide.resize(wide.len() + 8, 0);
        let err = validate_org_payload(Surface::Organization, &member_image_payload(&wide))
            .expect_err("a non-square avatar is refused");
        let MoltError::BadPayload(msg) = err else {
            panic!("expected BadPayload");
        };
        assert!(msg.contains("4x2"), "the refusal must name the dimensions: {msg}");
        // …the square twin passes, and the org logo keeps taking any shape
        validate_org_payload(Surface::Organization, &member_image_payload(&padded_bmp(64)))
            .expect("a square avatar is accepted");
        let org = json!({
            "op": "set_image",
            "value": "logo.png",
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(&wide),
        });
        validate_org_payload(Surface::Organization, &org)
            .expect("the org logo has no square rule");
    }

    /// Sign-what-you-see: an avatar proposal without the bytes is refused.
    #[test]
    fn a_member_image_must_embed_its_bytes() {
        let payload = json!({ "op": "set_member_image", "member": "walter", "value": "face.png" });
        validate_org_payload(Surface::Organization, &payload)
            .expect_err("an avatar proposal without bytes is refused");
    }

    /// A table column is not a charter: the description is capped, and the
    /// refusal names the limit. An empty value clears it.
    #[test]
    fn a_long_description_is_refused_naming_the_limit() {
        let desc = |v: String| json!({ "op": "set_member_desc", "member": "walter", "value": v });
        validate_org_payload(Surface::Organization, &desc("x".repeat(DESC_MAX)))
            .expect("the limit itself is accepted");
        validate_org_payload(Surface::Organization, &desc(String::new()))
            .expect("an empty description clears it");
        let err = validate_org_payload(Surface::Organization, &desc("x".repeat(DESC_MAX + 1)))
            .expect_err("one character over the limit is refused");
        let MoltError::BadPayload(msg) = err else {
            panic!("expected BadPayload");
        };
        assert!(
            msg.contains(&DESC_MAX.to_string()),
            "the refusal does not name the limit: {msg}"
        );
        // the cap counts CHARACTERS, not bytes
        validate_org_payload(Surface::Organization, &desc("ä".repeat(DESC_MAX)))
            .expect("a multi-byte description is measured in characters");
    }

    /// The avatar file name is derived from a member-controlled string, so
    /// it must stay a NAME: no separator, no traversal, and two seats whose
    /// slugs collide still get their own file.
    #[test]
    fn the_avatar_file_name_stays_a_path_safe_name() {
        let name = avatar_file_name("../../etc/pas swd", "x.PNG");
        assert!(!name.contains('/'), "{name}");
        assert!(!name.contains(".."), "{name}");
        assert!(name.starts_with("avatar-") && name.ends_with(".png"), "{name}");
        assert_ne!(
            avatar_stem("Anna B"),
            avatar_stem("anna-b"),
            "colliding slugs must not share a file"
        );
        // The stem has to satisfy molt-storage's file-name guard for EVERY
        // roster name, or that seat's picture fails to materialize on every
        // node, forever. Turkish dotted I is the trap: `to_lowercase()`
        // expands U+0130 into "i" + U+0307, a combining MARK that the guard
        // refuses - and the slug happily carried it.
        for member in ["İhsan", "北京", "Anna B", "../../etc/pas swd", "-- --"] {
            let stem = avatar_stem(member);
            assert!(
                !stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                "storage refuses this avatar name for {member:?}: {stem:?}"
            );
        }
    }

    /// The served budget is a PROMISE: an image fitted to it is accepted,
    /// file name included — that is what the reserved name allowance buys.
    #[test]
    fn what_the_served_image_budget_promises_is_accepted() {
        let roster = roster();
        let budget = member_image_budget("hannelore-von-und-zu", &roster);
        assert!(budget >= 32 * 1024, "the served budget is unusably small: {budget} B");
        let payload = json!({
            "op": "set_member_image",
            "member": "hannelore-von-und-zu",
            "value": "x".repeat(AVATAR_NAME_ALLOWANCE),
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(padded_bmp(budget)),
        });
        assert!(
            payload_fits(Surface::Organization, &payload, &roster),
            "the served budget of {budget} B is not itself accepted"
        );
    }

    /// The decided-vote chat line names the seat, never the picture bytes
    /// (the 987 rule: base64 does not belong in a chat line).
    #[test]
    fn the_decision_line_names_the_seat_never_the_bytes() {
        let img = json!({
            "op": "set_member_image",
            "member": "walter",
            "value": "face.png",
            "bytes_b64": "QUJDREVGRw==",
        });
        let line = State::decision_summary(7, &img, None);
        assert!(line.contains("Member picture"), "{line}");
        assert!(line.contains("walter"), "{line}");
        assert!(!line.contains("QUJD"), "the image bytes leaked into a chat line: {line}");

        let removed = json!({ "op": "remove_member_image", "member": "walter" });
        let line = State::decision_summary(8, &removed, None);
        assert!(line.contains("Member picture removed"), "{line}");
        assert!(line.contains("walter"), "{line}");

        let desc = json!({ "op": "set_member_desc", "member": "walter", "value": "keeps the bees" });
        let line = State::decision_summary(9, &desc, None);
        assert!(line.contains("Member description"), "{line}");
        assert!(line.contains("walter: keeps the bees"), "{line}");
    }

    /// **Self-edit, local**: a profile op is refused unless it names THIS
    /// node's own seat, and the seat must be in the roster.
    #[test]
    fn a_profile_op_for_another_member_is_refused() {
        let mut st = crate::tests::plain_state();
        let op = |m: &str| json!({ "op": "set_member_desc", "member": m, "value": "hi" });
        let err = st
            .cmd_propose(Surface::Organization, op("peer-1"))
            .expect_err("editing another member's profile is refused");
        assert_eq!(format!("{err}"), "bad payload: only peer-1 can edit this profile");
        let err = st
            .cmd_propose(Surface::Organization, op("ghost"))
            .expect_err("a profile op for a non-seat is refused");
        assert_eq!(format!("{err}"), "bad payload: ghost: not in the roster");
        let err = st
            .cmd_propose(
                Surface::Organization,
                json!({ "op": "set_member_desc", "value": "hi" }),
            )
            .expect_err("a profile op without a member is refused");
        assert_eq!(format!("{err}"), "bad payload: the profile op needs a member");
        st.cmd_propose(Surface::Organization, op("me"))
            .expect("a member may edit its own profile");
    }

    /// One spelling per description: the stored value is trimmed, so
    /// whitespace-only input clears instead of rendering blanks (the
    /// set_relays/set_features canonicalization precedent).
    #[test]
    fn a_proposed_description_is_stored_trimmed() {
        let mut st = crate::tests::plain_state();
        let Reply::Proposed { id, .. } = st
            .cmd_propose(
                Surface::Organization,
                json!({ "op": "set_member_desc", "member": "me", "value": "  keeps the bees \n" }),
            )
            .expect("propose")
        else {
            panic!("expected Proposed");
        };
        let stored = st.proposals.get(&id.0).expect("recorded");
        assert_eq!(
            stored.payload.get("value").and_then(Value::as_str),
            Some("keeps the bees")
        );
    }
}

#[cfg(test)]
mod wiki_maintenance_tests {
    use super::*;
    use serde_json::json;

    // fixture paths carry a folder so `scripts/check-doc-refs.py` keeps
    // scanning this file's real doc references instead of being exempted
    const ADD_A: &str = "diff --git a/notes/a.md b/notes/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/notes/a.md\n@@ -0,0 +1,1 @@\n+A\n";
    const ADD_B: &str = "diff --git a/notes/b.md b/notes/b.md\nnew file mode 100644\n--- /dev/null\n+++ b/notes/b.md\n@@ -0,0 +1,1 @@\n+B\n";
    const ADD_C: &str = "diff --git a/notes/c.md b/notes/c.md\nnew file mode 100644\n--- /dev/null\n+++ b/notes/c.md\n@@ -0,0 +1,1 @@\n+C\n";
    const MOVE_A_B: &str = "diff --git a/notes/a.md b/notes/b.md\nsimilarity index 100%\nrename from notes/a.md\nrename to notes/b.md\n";
    const MOVE_B_C: &str = "diff --git a/notes/b.md b/notes/c.md\nsimilarity index 100%\nrename from notes/b.md\nrename to notes/c.md\n";
    const DEL_A: &str = "diff --git a/notes/a.md b/notes/a.md\ndeleted file mode 100644\n--- a/notes/a.md\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-A\n";
    const DEL_B: &str = "diff --git a/notes/b.md b/notes/b.md\ndeleted file mode 100644\n--- a/notes/b.md\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-A\n";

    /// Push applied Memory entries the way a sealed block does.
    fn apply(st: &mut crate::State, patches: &[&str]) {
        let entries = st.chain.applied.entry(Surface::Memory).or_default();
        for patch in patches {
            entries.push((None, json!({ "op": "wiki_patch", "value": *patch })));
        }
        st.bump_applied_epoch();
    }

    fn changes(
        st: &mut crate::State,
        since_rev: u64,
    ) -> (Vec<molt_core::WikiChange>, u64, Option<String>, bool) {
        match st.cmd_wiki_changes(since_rev, 0, 0).expect("changes") {
            Reply::WikiChanges {
                changes,
                wiki_rev,
                base,
                truncated,
                ..
            } => (changes, wiki_rev, base, truncated),
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// **A PRE-A3 cut (no `rev_at_cut`) re-bases the revision counter.**
    /// What it folded away is unknowable - no stamp can name a revision
    /// under a counter that restarted - so post-cut revisions start from 1
    /// and a window reaching under the cut says `truncated` rather than
    /// looking complete. (A3 cuts answer from the stamped cards:
    /// `a_full_holder_answers_below_its_cut_from_the_stamped_cards`.)
    #[test]
    fn a_folded_cut_answers_what_it_can_and_flags_the_rest() {
        let mut st = crate::tests::plain_state();
        let base = molt_core::wiki_fold::wiki_fold(&[
            json!({ "op": "wiki_patch", "value": ADD_A }),
            json!({ "op": "wiki_patch", "value": ADD_B }),
        ]);
        assert_eq!(base.len(), 2);
        let (hash, size) = crate::chain::wiki_base_commitment(&base);
        st.chain.wiki_base = Some(base);
        st.chain
            .applied
            .entry(Surface::Memory)
            .or_default()
            .push((
                None,
                json!({ "op": "wiki_base", "hash": hash.clone(), "size": size }),
            ));
        apply(&mut st, &[ADD_C]);

        let (list, wiki_rev, base_hash, truncated) = changes(&mut st, 0);
        assert_eq!(wiki_rev, 1, "the cut re-based the counter");
        assert_eq!(
            wiki_rev,
            st.wiki_base().expect("the base is held").1,
            "this read must stamp the revision every other wiki read stamps"
        );
        assert_eq!(
            list.iter()
                .map(|c| (c.path.as_str(), c.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![("notes/c.md", "added")],
            "only what happened above the cut is a change"
        );
        assert_eq!(
            base_hash.as_deref(),
            Some(hash.as_str()),
            "…and the answer names the base its revisions count from"
        );
        assert!(truncated, "below the cut there is a tree, not a change list");

        // the cached history and a fresh fold cannot disagree about what a
        // revision touched - not even across a cut
        st.wiki_cache = None;
        assert_eq!(changes(&mut st, 0).0, list);

        // a revision this base really reached is a complete, unflagged page
        let (list, _, _, truncated) = changes(&mut st, 1);
        assert!(list.is_empty() && !truncated);
        // one it never reached was minted under another base: flagged, not
        // silently empty
        let (list, _, _, truncated) = changes(&mut st, 7);
        assert!(list.is_empty() && truncated);

        // and with the tree gone the read refuses BY NAME like every other
        // wiki read (§4.9.6), never with an empty change list
        st.chain.wiki_base = None;
        st.bump_applied_epoch();
        assert!(matches!(
            st.cmd_wiki_changes(0, 0, 0).expect_err("no base, no answer"),
            MoltError::WikiBasePending { .. }
        ));
    }

    /// A full holder keeps the patches a cut folds away, stamped with the
    /// revision each produced: below the cut the change list comes from the
    /// cards, and `truncated` marks a real hole, not the cut.
    #[test]
    fn a_full_holder_answers_below_its_cut_from_the_stamped_cards() {
        let mut st = crate::tests::plain_state();
        let card = |patch: &str| ProposalRecord { state: ProposalState::Applied, ..ProposalRecord::new(Surface::Memory, json!({ "op": "wiki_patch", "value": patch }), String::new()) };
        for (id, patch) in [(1, ADD_A), (2, MOVE_A_B), (3, ADD_C)] {
            st.proposals.insert(id, card(patch));
            st.chain
                .applied
                .entry(Surface::Memory)
                .or_default()
                .push((Some(id), json!({ "op": "wiki_patch", "value": patch })));
        }
        st.bump_applied_epoch();
        let kinds = |list: &[molt_core::WikiChange]| {
            list.iter()
                .map(|c| (c.path.clone(), c.kind.clone(), c.rev, c.from.clone()))
                .collect::<Vec<_>>()
        };
        // a read stamps every card with the revision its patch produced
        let (list, _, _, truncated) = changes(&mut st, 0);
        assert!(!truncated);
        assert_eq!(list.len(), 2);
        for (id, rev) in [(1, 1), (2, 2), (3, 3)] {
            assert_eq!(st.proposals.get(&id).and_then(|p| p.wiki_rev), Some(rev), "card {id}");
        }

        // the cut folds 1 and 2 away at revision 2; 3 stays above it
        let base = molt_core::wiki_fold::wiki_fold(&[
            json!({ "op": "wiki_patch", "value": ADD_A }),
            json!({ "op": "wiki_patch", "value": MOVE_A_B }),
        ]);
        let (hash, size) = crate::chain::wiki_base_commitment(&base);
        st.chain.wiki_base = Some(base);
        st.chain.applied.insert(
            Surface::Memory,
            vec![
                (None, json!({ "op": "wiki_base", "hash": hash, "size": size, "rev_at_cut": 2 })),
                (Some(3), json!({ "op": "wiki_patch", "value": ADD_C })),
            ],
        );
        st.bump_applied_epoch();

        let (list, wiki_rev, _, truncated) = changes(&mut st, 1);
        assert_eq!(wiki_rev, 3);
        assert!(!truncated, "the card answers for the revision the cut folded away");
        assert_eq!(
            kinds(&list),
            vec![
                ("notes/b.md".to_string(), "renamed".to_string(), 2, Some("notes/a.md".to_string())),
                ("notes/c.md".to_string(), "added".to_string(), 3, None),
            ]
        );
        let (list, _, _, truncated) = changes(&mut st, 0);
        assert!(!truncated, "the stamps reach the founding");
        assert_eq!(
            kinds(&list),
            vec![
                ("notes/b.md".to_string(), "added".to_string(), 2, None),
                ("notes/c.md".to_string(), "added".to_string(), 3, None),
            ],
            "added then renamed is simply new at its final path"
        );

        // the cached answer is the fresh fold's answer, across the cut
        let cached = changes(&mut st, 0).0;
        st.wiki_cache = None;
        assert_eq!(changes(&mut st, 0).0, cached);

        // a hole: the card of revision 1 is gone (a re-base dropped it) -
        // below 2 nothing is complete, and nothing under the hole is listed
        st.proposals.remove(&1);
        st.forget_wiki_stamps();
        let _ = changes(&mut st, 0);
        st.proposals.get_mut(&2).expect("card").wiki_rev = Some(2);
        if let Some(c) = st.wiki_cache.as_mut() {
            c.below_cut = None;
        }
        let (list, _, _, truncated) = changes(&mut st, 0);
        assert!(truncated, "a read under the hole is truncated");
        assert_eq!(
            kinds(&list),
            vec![
                ("notes/b.md".to_string(), "renamed".to_string(), 2, Some("notes/a.md".to_string())),
                ("notes/c.md".to_string(), "added".to_string(), 3, None),
            ],
            "…and lists only what the run of stamps reaches"
        );
        let (list, _, _, truncated) = changes(&mut st, 1);
        assert!(!truncated && list.len() == 2, "a read above it is complete");

        // two cards claiming one revision were stamped under different
        // folds: neither is trusted, the run ends above them
        st.proposals.insert(1, card(ADD_A));
        st.proposals.get_mut(&1).expect("card").wiki_rev = Some(2);
        if let Some(c) = st.wiki_cache.as_mut() {
            c.below_cut = None;
        }
        assert!(changes(&mut st, 1).3, "a duplicate stamp is a hole");
        assert!(!changes(&mut st, 2).3);

        // no stamps at all (a suffix holder): the cut is the floor, as before
        st.forget_wiki_stamps();
        let (list, _, _, truncated) = changes(&mut st, 1);
        assert!(truncated);
        assert_eq!(list.len(), 1, "only what happened above the cut");
        assert!(!changes(&mut st, 2).3, "at the cut the cache answers alone");
    }

    /// The stamp is a function of the chain: a block's apply extends the
    /// fold and stamps the card, with no read in between and nothing open.
    #[test]
    fn a_block_stamps_its_card_without_a_read() {
        let mut b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let mut walter = crate::chain::test_support::chain_signer("walter", &b, b.blocks.clone());
        b.commit_wiki(1, "notes/a.md", "A", &["petra", "walter"]);
        walter.receive_block(b.blocks[1].clone());
        b.commit_wiki(2, "notes/b.md", "B", &["petra", "walter"]);
        walter.receive_block(b.blocks[2].clone());
        assert_eq!(walter.proposals.get(&1).and_then(|p| p.wiki_rev), Some(1));
        assert_eq!(walter.proposals.get(&2).and_then(|p| p.wiki_rev), Some(2));
        // a branch change forgets them; the next fold re-stamps what it reaches
        walter.forget_wiki_stamps();
        assert!(walter.proposals.values().all(|p| p.wiki_rev.is_none()));
        walter.refresh_wiki_cache();
        assert_eq!(walter.proposals.get(&2).and_then(|p| p.wiki_rev), Some(2));
    }

    /// An A3 cut that folded only void patches records `rev_at_cut: 0`
    /// explicitly: nothing was folded away, so a read from the founding is
    /// complete - unlike a pre-A3 cut, which records nothing.
    #[test]
    fn an_explicit_zero_cut_folded_nothing_away() {
        let mut st = crate::tests::plain_state();
        let base = std::collections::BTreeMap::new();
        let (hash, size) = crate::chain::wiki_base_commitment(&base);
        st.chain.wiki_base = Some(base);
        st.chain.applied.insert(
            Surface::Memory,
            vec![(None, json!({ "op": "wiki_base", "hash": hash, "size": size, "rev_at_cut": 0 }))],
        );
        apply(&mut st, &[ADD_C]);
        let (list, wiki_rev, _, truncated) = changes(&mut st, 0);
        assert_eq!((list.len(), wiki_rev), (1, 1));
        assert!(!truncated, "an explicit 0 is not a pre-A3 cut");
    }


    /// A cut that arrives in the SAME tail as the patches it folds away:
    /// the extension folds them before it meets the base entry, and their
    /// stamps must survive the refold the cut then forces.
    #[test]
    fn a_cut_in_the_same_tail_still_stamps_the_patches_before_it() {
        let mut st = crate::tests::plain_state();
        let card = |patch: &str| ProposalRecord { state: ProposalState::Applied, ..ProposalRecord::new(Surface::Memory, json!({ "op": "wiki_patch", "value": patch }), String::new()) };
        for (id, patch) in [(1, ADD_A), (2, ADD_B), (3, ADD_C)] {
            st.proposals.insert(id, card(patch));
        }
        for (id, patch) in [(1, ADD_A), (2, ADD_B)] {
            st.chain
                .applied
                .entry(Surface::Memory)
                .or_default()
                .push((Some(id), json!({ "op": "wiki_patch", "value": patch })));
        }
        st.bump_applied_epoch();
        assert!(!changes(&mut st, 0).3, "two patches, no cut: complete");

        // the tail grows by the third patch AND the cut folding all three,
        // in one extension (no epoch bump: an append, not a rebuild)
        let base = molt_core::wiki_fold::wiki_fold(&[
            json!({ "op": "wiki_patch", "value": ADD_A }),
            json!({ "op": "wiki_patch", "value": ADD_B }),
            json!({ "op": "wiki_patch", "value": ADD_C }),
        ]);
        let (hash, size) = crate::chain::wiki_base_commitment(&base);
        st.chain.wiki_base = Some(base);
        let entries = st.chain.applied.entry(Surface::Memory).or_default();
        entries.push((Some(3), json!({ "op": "wiki_patch", "value": ADD_C })));
        entries.push((None, json!({ "op": "wiki_base", "hash": hash, "size": size, "rev_at_cut": 3 })));

        let (list, wiki_rev, _, truncated) = changes(&mut st, 2);
        assert_eq!(wiki_rev, 3);
        assert_eq!(st.proposals.get(&3).and_then(|p| p.wiki_rev), Some(3), "stamped before the refold");
        assert!(!truncated, "the third patch answers from its card");
        assert_eq!(list.len(), 1);
        assert!(!changes(&mut st, 0).3, "and the run of stamps reaches the founding");
    }

    /// A rename CHAIN keeps its origin: an agent holding `notes/a.md`
    /// learns where it went even when the path moved twice inside one
    /// window - and one that never held it is simply told it is new.
    #[test]
    fn a_rename_chain_reports_the_path_it_started_from() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A, MOVE_A_B, MOVE_B_C]);

        // the window starts AFTER the add, so the caller holds notes/a.md
        let (list, wiki_rev, _, _) = changes(&mut st, 1);
        assert_eq!(wiki_rev, 3);
        assert_eq!(list.len(), 1, "one entry per path, not one per hop");
        assert_eq!(
            (list[0].path.as_str(), list[0].kind.as_str(), list[0].from.as_deref()),
            ("notes/c.md", "renamed", Some("notes/a.md"))
        );

        // …and from the start of the window the document is simply NEW at
        // the path it ended up on: there is no old path to forget
        let (list, _, _, _) = changes(&mut st, 0);
        assert_eq!(
            (list[0].path.as_str(), list[0].kind.as_str(), list[0].from.as_deref()),
            ("notes/c.md", "added", None)
        );
    }

    /// A path ADDED and deleted inside one window never existed for the
    /// caller: telling it to forget the path is a wrong answer, and a
    /// `wiki_get` on it fails. One that existed at `since_rev` still reads
    /// as deleted - that is real news.
    #[test]
    fn a_path_added_and_deleted_inside_the_window_is_elided() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A, ADD_B, DEL_A]);

        assert_eq!(
            changes(&mut st, 0)
                .0
                .iter()
                .map(|c| (c.path.as_str(), c.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![("notes/b.md", "added")],
            "notes/a.md came and went inside the window"
        );
        assert_eq!(
            changes(&mut st, 1)
                .0
                .iter()
                .map(|c| (c.path.as_str(), c.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![("notes/b.md", "added"), ("notes/a.md", "deleted")],
            "from revision 1 the caller HAD notes/a.md"
        );

        // …and the first kind travels through a rename, so an add that
        // moved and was then deleted is elided too
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A, MOVE_A_B, DEL_B]);
        assert!(changes(&mut st, 0).0.is_empty());
        // …while without the delete the same window reads it as NEW
        let mut fresh = crate::tests::plain_state();
        apply(&mut fresh, &[ADD_A, MOVE_A_B]);
        assert_eq!(
            changes(&mut fresh, 0)
                .0
                .iter()
                .map(|c| (c.path.as_str(), c.kind.as_str(), c.from.as_deref()))
                .collect::<Vec<_>>(),
            vec![("notes/b.md", "added", None)]
        );
        assert_eq!(
            changes(&mut st, 1)
                .0
                .iter()
                .map(|c| (c.path.as_str(), c.kind.as_str(), c.from.as_deref()))
                .collect::<Vec<_>>(),
            vec![("notes/b.md", "deleted", Some("notes/a.md"))],
            "a caller that HELD notes/a.md is told where it went and that it is gone"
        );
    }

    /// The per-revision history rides the fold CACHE, so the read costs
    /// O(entries since `since_rev`) and never a refold. The proof: a
    /// rewrite of the applied payloads the cache cannot notice - same
    /// entry count, same epoch - does not move the answer, while the epoch
    /// bump that invalidates the cache does.
    #[test]
    fn the_change_history_is_answered_from_the_cache() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A, ADD_B]);
        let before = changes(&mut st, 0).0;
        assert_eq!(before.len(), 2);

        if let Some(entries) = st.chain.applied.get_mut(&Surface::Memory) {
            entries[1] = (None, json!({ "op": "wiki_patch", "value": ADD_C }));
        }
        assert_eq!(
            changes(&mut st, 0).0,
            before,
            "the read went back to the applied log instead of the cache"
        );

        st.bump_applied_epoch();
        let after = changes(&mut st, 0).0;
        assert_ne!(after, before);
        assert!(
            after.iter().any(|c| c.path == "notes/c.md"),
            "the epoch bump is what makes it look again"
        );
    }

    /// A VOID patch moves nothing, so it is not a revision and it names no
    /// change - the same verdict the fold reaches.
    #[test]
    fn a_void_patch_is_not_a_revision() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A, ADD_A]);
        let (list, wiki_rev, _, _) = changes(&mut st, 0);
        assert_eq!(wiki_rev, 1, "the second add cannot apply");
        assert_eq!(wiki_rev, st.wiki_base().expect("a tree").1);
        assert_eq!(list.len(), 1);
    }

    /// **E4 (R7)**: a build in flight is a STATE, not a fault. The three
    /// reads a maintainer runs right after a multi-page apply answer
    /// empty AND say why - a hard error on the one call that reports
    /// faults cost every seat a retry loop it had to learn from a
    /// refusal.
    #[test]
    fn the_graph_reads_answer_while_the_index_builds() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A]);
        st.wiki_graph = None;
        st.wiki_search = None;
        // the guard a running build holds: nothing is built inline here
        st.wiki_index_building = Some(st.applied_epoch);

        let Reply::WikiHealth { index_building, dangling_total, wiki_rev, .. } =
            st.cmd_wiki_health(0).expect("health answers")
        else {
            panic!("not a health reply");
        };
        assert!(index_building && dangling_total == 0 && wiki_rev == 1);

        let Reply::WikiSearch { index_building, hits, .. } = st
            .cmd_wiki_search("A".to_string(), vec![], None, None, vec![], 0, 0, None)
            .expect("search answers")
        else {
            panic!("not a search reply");
        };
        assert!(index_building && hits.is_empty());

        let Reply::WikiNeighbors { index_building, docs, .. } = st
            .cmd_wiki_neighbors("notes/a.md".to_string(), 1, 0, None, None, false)
            .expect("neighbors answers")
        else {
            panic!("not a neighbors reply");
        };
        assert!(index_building && docs.is_empty());
    }

    /// **E1 (R19's second half)**: a card the moved base already retired
    /// is DEAD, not contended. It stays in `proposals` for the record, and
    /// re-proposing over its paths must not need an acknowledgement -
    /// round 3 measured the opposite, on a base-pending node where the
    /// supersede walk is a no-op and the retired card still reads open.
    #[test]
    fn the_callers_own_retired_card_is_not_an_open_proposal() {
        let mut st = crate::tests::plain_state();
        apply(&mut st, &[ADD_A]);
        let me = st.member();
        let mut dead = molt_core::ProposalRecord::new(Surface::Memory, json!({ "op": "wiki_patch", "value": ADD_B }), me.clone());
        st.proposals.insert(9, dead.clone());
        assert_eq!(
            st.open_wiki_proposals(None).len(),
            1,
            "an open card of ours is contended"
        );

        dead.superseded = true;
        st.proposals.insert(9, dead.clone());
        assert!(
            st.open_wiki_proposals(None).is_empty(),
            "our own retired card is not"
        );

        // …but a FOREIGN retired card still is: its proposer may re-file it
        dead.by = "petra".to_string();
        st.proposals.insert(9, dead);
        assert_eq!(st.open_wiki_proposals(None).len(), 1);
    }
}
