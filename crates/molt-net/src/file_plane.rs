// SPDX-License-Identifier: GPL-3.0-or-later

//! The file data plane over relays (F2 of
//! `docs_archive/transport/file_transfer_nostr.md`): a shared file travels as a
//! series of kind-447 chunk events, each sealed exactly like a 445 group
//! frame (exporter-secret AEAD, h-tag of the series' one publish stamp).
//! The share's chat message stays metadata-only; the bytes never touch the
//! workspace log. Publishing is LAZY (the first download request triggers
//! it — engine wiring, F3); while the relays hold the events every further
//! download needs no live sharer.
//!
//! The series id is derived from the share's stable chat message id, so a
//! re-publish after relay retention pruning dedups against a partial fetch
//! and two files never collide. Every chunk of a series is one uniform
//! size ([`FILE_CHUNK_PLAIN_LEN`], zero-padded) — the relay sees blocks,
//! not file-size fingerprints (beyond the count).

use std::time::Duration;

use sha2::{Digest, Sha256};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

use crate::chunk::{chunk_message_sized, MsgId, PushOutcome, Reassembler, MSG_ID_LEN};
use crate::envelope::{open_outer, seal_outer};
use crate::ritual_net::{GroupChannel, GroupRecv};
use crate::NetError;

/// One chunk's plaintext size: sealed (+16 AEAD tag +12 nonce) and
/// base64'd it stays under the ~64 KiB event budget the strictest common
/// relays enforce (44_000 → ≈58.7 KiB event content).
pub const FILE_CHUNK_PLAIN_LEN: usize = 44_000;

/// How long a fetch waits for the next chunk before giving up — relays
/// replay history fast; a gap this long means the series is not there.
pub const FETCH_QUIET: Duration = Duration::from_secs(10);

/// The fetch's OVERALL deadline: a hostile relay trickling matching
/// events must not reset the quiet window forever (review 2026-08-10) —
/// past this budget the fetch ends honestly, whatever arrived.
const FETCH_TOTAL: Duration = Duration::from_secs(300);

/// The v2 fetch's ceiling: its subscription replays every file's pieces
/// under the day's tags (no stored-event cut-off), so the QUIET window is
/// what ends an honest fetch; the ceiling only stops a hostile trickle.
/// M2's resumable job removes the ceiling altogether.
const FETCH_CEILING: Duration = Duration::from_secs(3_600);

/// The chunk-series message id for a share: derived from the share's
/// STABLE chat message id (32-char hex), domain-tagged — deterministic, so
/// a re-publish dedups and two shares never collide.
pub fn series_id(share_id: &str) -> MsgId {
    let mut h = Sha256::new();
    h.update(b"molt-file-v1");
    h.update(share_id.as_bytes());
    let digest = h.finalize();
    let mut id = [0u8; MSG_ID_LEN];
    id.copy_from_slice(&digest[..MSG_ID_LEN]);
    MsgId(id)
}

/// [`publish_series`], gated on the hour's SHARED publish budget (§5.4):
/// one series consumes one round of the same persisted allowance the
/// resend rounds draw from — a spent budget HOLDS the upload with a named
/// refusal instead of loading the pool. The consumption is written back
/// through the same [`StateStore`] the group runtime persists through, so
/// a crash loop cannot buy itself fresh rounds.
pub async fn publish_series_metered<S: crate::supervisor::StateStore>(
    chan: &GroupChannel,
    exporter: &[u8; 32],
    share_id: &str,
    bytes: &[u8],
    cap: Option<u64>,
    store: &S,
    now: u64,
) -> Result<(u64, u16), NetError> {
    take_publish_round(store, now).await?;
    publish_series(chan, exporter, share_id, bytes, cap).await
}

/// Publish `bytes` as `share_id`'s chunk series: every chunk under ONE
/// stamp (`created_at` = now), so the whole series sits under one window's
/// h tag and a fetcher only needs that stamp. Returns `(stamp, chunks)`.
///
/// The cap is enforced HERE as well as engine-side (defense in depth): a
/// series that would exceed it never reaches the relays.
pub async fn publish_series(
    chan: &GroupChannel,
    exporter: &[u8; 32],
    share_id: &str,
    bytes: &[u8],
    cap: Option<u64>,
) -> Result<(u64, u16), NetError> {
    if let Some(cap) = cap.filter(|cap| u64::try_from(bytes.len()).unwrap_or(u64::MAX) > *cap) {
        return Err(NetError::Framing(format!(
            "file of {} bytes exceeds the {cap}-byte cap",
            bytes.len()
        )));
    }
    let chunks = chunk_message_sized(series_id(share_id), bytes, FILE_CHUNK_PLAIN_LEN)?;
    let count = u16::try_from(chunks.len())
        .map_err(|_| NetError::Framing("series chunk count overflow".to_string()))?;
    let stamp = crate::ritual_net::now_secs();
    for chunk in &chunks {
        chan.publish_file_chunk_at(exporter, chunk, stamp).await?;
    }
    Ok((stamp, count))
}

/// Fetch `share_id`'s series published at `published_at`: subscribe the
/// stamp's window tags (kind 447), open every frame against `exporters`
/// (the ring — a re-key between publish and fetch must not orphan the
/// series), reassemble, and verify the bytes against the LOG-ANCHORED
/// share checksum — a series of different bytes is refused, never
/// returned. `Idle` past the quiet window means the relays no longer hold
/// the series (retention) or it was never published: the honest miss, the
/// caller falls back to a `FileRequested` round (F3).
pub async fn fetch_series(
    chan: &GroupChannel,
    exporters: &[[u8; 32]],
    share_id: &str,
    sha256_hex: &str,
    published_at: u64,
    cap: u64,
    quiet: Option<Duration>,
) -> Result<Vec<u8>, NetError> {
    let quiet = quiet.unwrap_or(FETCH_QUIET);
    let want = series_id(share_id);
    let mut sub = chan.subscribe_files_at(published_at).await?;
    let mut reassembler = Reassembler::new_sized(FILE_CHUNK_PLAIN_LEN);
    let cap_usize = usize::try_from(cap).unwrap_or(usize::MAX);
    // the per-chunk payload budget bounds what a claimed `count` may total —
    // rejected on the FIRST chunk, so a forged count=65535 header cannot
    // make this fetcher buffer gigabytes before the cap fires
    let chunk_budget = FILE_CHUNK_PLAIN_LEN - crate::chunk::CHUNK_HEADER_LEN;
    let deadline = tokio::time::Instant::now() + FETCH_TOTAL;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(NetError::Framing(
                "the fetch budget is spent - the series did not complete".to_string(),
            ));
        }
        match sub.recv(quiet).await {
            GroupRecv::Frame { content, .. } => {
                let Ok(plain) = open_outer(exporters, &content) else {
                    // a foreign group's chunk under a colliding tag, or an
                    // epoch outside the ring — not ours to read
                    continue;
                };
                // the header names its series — foreign series just pass by
                if plain.len() < MSG_ID_LEN || plain[..MSG_ID_LEN] != want.0 {
                    continue;
                }
                // header peek: a series whose claimed chunk count could not
                // fit the cap is refused before anything buffers
                if plain.len() >= MSG_ID_LEN + 4 {
                    let count =
                        u16::from_le_bytes([plain[MSG_ID_LEN + 2], plain[MSG_ID_LEN + 3]]);
                    if usize::from(count).saturating_mul(chunk_budget)
                        > cap_usize.saturating_add(chunk_budget)
                    {
                        return Err(NetError::Framing(format!(
                            "series claims {count} chunks - beyond the {cap}-byte cap"
                        )));
                    }
                }
                match reassembler.push(&plain) {
                    Ok(PushOutcome::Complete(_, bytes)) => {
                        if bytes.len() > cap_usize {
                            return Err(NetError::Framing(format!(
                                "series of {} bytes exceeds the {cap}-byte cap",
                                bytes.len()
                            )));
                        }
                        let got = hex::encode(Sha256::digest(&bytes));
                        if got != sha256_hex.to_lowercase() {
                            return Err(NetError::Crypto(
                                "series bytes do not match the share checksum".to_string(),
                            ));
                        }
                        return Ok(bytes);
                    }
                    Ok(PushOutcome::Buffered(_) | PushOutcome::Duplicate(_)) => {}
                    Err(e) => {
                        // a malformed chunk claiming our series id — skip
                        // it; honest chunks can still complete the series
                        tracing::debug!(error = %e, "file plane: dropping a malformed chunk");
                    }
                }
            }
            GroupRecv::Idle => {
                // Idle now guarantees a live relay connection answered the
                // whole quiet window (a dead pool is Deaf, below) — this is
                // the honest MISS: retention pruned it, or never published
                return Err(NetError::Framing(
                    "no chunk of this series arrived - the relays do not hold it".to_string(),
                ));
            }
            GroupRecv::Deaf(why) => {
                return Err(NetError::Framing(format!("file subscription is deaf: {why}")));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Series v2 (`docs_archive/files/mirroring.md` §3.1): sealed under the FILE's key
// ---------------------------------------------------------------------------
//
// A v2 piece is a 447 event exactly like a v1 chunk, but its outer layer is
// keyed by `outer_key(K)` (K = the share's content key, members-only via the
// chat) instead of the epoch's exporter secret — so it stays readable across
// every re-key and by every later joiner, for as long as the share is
// pinned. The plaintext is `index u32le | count u32le | len u32le | payload`,
// the payload the index-th 44 000-byte slice of the file, zero-padded (the
// relay sees uniform blocks). Above the data: the slice-hash list, chunked
// at indices `count..count+k`, and ONE top-level record at `count+k` that
// names the chunks by hash; the share's `root` = sha256(top record) is what
// every holder verifies against - each level by the one above it, so a
// forged chunk of either level is dropped like a forged slice.

/// The piece header: `index u32le | count u32le | len u32le`.
pub const PIECE_HEADER_LEN: usize = 12;

/// One piece's payload slice (the same block size as a v1 chunk).
pub const PIECE_PAYLOAD_LEN: usize = FILE_CHUNK_PLAIN_LEN;

/// The top-level record's fixed head: `count u32le | size u64le`.
pub const MANIFEST_HEADER_LEN: usize = 12;

/// Slice hashes one manifest chunk carries.
pub const HASHES_PER_CHUNK: usize = PIECE_PAYLOAD_LEN / 32;

/// The largest series: its top record (one chunk hash per manifest chunk)
/// must fit one piece - `1_374 chunks × 1_375 slices` ≈ 83 GB (the unit
/// test pins the product to the block geometry).
pub const MAX_SERIES_PIECES: u32 = 1_374 * 1_375;

/// The catch-up horizon one fetch subscribes at once (§3.1): 60 day windows.
pub const MAX_CATCHUP_WINDOWS: usize = 60;

/// Manifest-chunk candidates per slot while the top record is missing,
/// and how much of them may wait - RAM for a path-less sink, a spill file
/// beside a `.part` otherwise. A forger can publish chunks faster than
/// the honest one replays; the honest one must never be the evicted one,
/// so the bound is generous and the record decides.
const MANIFEST_CANDIDATES_PER_SLOT: usize = 64;
const SPILL_DISK_MAX: usize = 512 * 1024 * 1024;
const SPILL_MEMORY_MAX: usize = 64 * 1024 * 1024;
/// A landed-but-unverified slice is never overwritten: a differing
/// candidate for the same index waits here until its chunk decides.
const SLICE_CANDIDATES_PER_INDEX: usize = 4;
/// What a rootless fetch keeps of the top records it saw ([`TopTurns`]).
const TOPS_KEPT_MAX: usize = 4_096;
const TOPS_KEPT_BYTES: usize = 1 << 20;
const TOPS_DISOWNED_MAX: usize = 4_096;
/// So often a turn goes to a record that had one: its pieces may have come late.
const TOP_AGAIN_EVERY: u32 = 4;
/// Quiet slices without progress before a rootless fetch doubts its top.
const TOP_STALL_QUIETS: u32 = 12;

/// The per-file OUTER key: `HKDF-SHA256(ikm = K, info = "molt-piece-outer-v2")`.
/// One derivation step away from K so the chat's key never seals bytes
/// directly.
pub fn outer_key(key: &[u8; 32]) -> [u8; 32] {
    hkdf32(key, b"molt-piece-outer-v2")
}

/// A run of concatenated sha256 hashes, split.
fn hashes32(bytes: &[u8]) -> Vec<[u8; 32]> {
    bytes
        .chunks_exact(32)
        .map(|h| {
            let mut a = [0u8; 32];
            a.copy_from_slice(h);
            a
        })
        .collect()
}

/// `HKDF-SHA256(salt = none, ikm, info)` expanded to 32 bytes.
fn hkdf32(ikm: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let hk = hkdf::Hkdf::<Sha256>::new(None, ikm);
    let mut out = [0u8; 32];
    hk.expand(info, &mut out)
        .expect("32 bytes is within the HKDF-SHA256 expand limit");
    out
}

/// **The folded wiki base's series key** (K6,
/// `docs_archive/memory/knowledge_base_scale.md` §8.4): `HKDF-SHA256(ikm = the
/// rotation seed, info = "molt-wiki-base-v1" ‖ commitment)`.
///
/// DERIVED, never minted, and that is the whole argument: the series is
/// addressed by its content commitment, so every holder must seal the
/// same pieces or a fetcher could not take them from whoever happens to
/// be online. An MLS-exporter key would be epoch-bound and would make
/// holders unusable to each other. The rotation seed is also the one
/// shared secret a rejoiner holds before it holds any chain - which is
/// exactly the node that needs the base. The cost, stated plainly: the
/// base tree has the rotation seed's lifetime, so no forward secrecy
/// against a relay that recorded the ciphertext and later obtains the
/// seed - a member-compromise scenario in which the wiki is already in
/// the attacker's hands.
pub fn wiki_base_key(rotation_seed: &[u8; 32], commitment: &str) -> [u8; 32] {
    let mut info = Vec::with_capacity(18 + commitment.len());
    info.extend_from_slice(b"molt-wiki-base-v1");
    info.extend_from_slice(commitment.as_bytes());
    hkdf32(rotation_seed, &info)
}

/// The series id the folded base travels as: the first 16 bytes of its own
/// commitment. Content-addressed on purpose - two holders publish into ONE
/// series, and a fetcher takes pieces from all of them.
#[must_use]
pub fn wiki_base_series(commitment: &str) -> Option<[u8; MSG_ID_LEN]> {
    let raw = hex::decode(commitment).ok()?;
    let head = raw.get(..MSG_ID_LEN)?;
    let mut id = [0u8; MSG_ID_LEN];
    id.copy_from_slice(head);
    Some(id)
}

/// **A vault payload's series key** (spec §9.2): `HKDF-SHA256(ikm = the
/// rotation seed, info = molt_core::vault::payload_series_info(hash))`.
/// Derived from the payload hash for the reason [`wiki_base_key`] is:
/// every seat holds the payload and must seal the same pieces.
pub fn vault_payload_key(rotation_seed: &[u8; 32], payload_hash: &str) -> [u8; 32] {
    hkdf32(rotation_seed, &molt_core::vault::payload_series_info(payload_hash))
}

/// The series id a vault payload travels as: the head of
/// `sha256(payload_series_info(hash))`, so it never meets a wiki base
/// series (the head of a commitment) or a minted share id.
#[must_use]
pub fn vault_payload_series(payload_hash: &str) -> [u8; MSG_ID_LEN] {
    let digest = Sha256::digest(molt_core::vault::payload_series_info(payload_hash));
    let mut id = [0u8; MSG_ID_LEN];
    id.copy_from_slice(&digest[..MSG_ID_LEN]);
    id
}

/// **The folded vault base's series key** (vault S5): `HKDF-SHA256(ikm =
/// the rotation seed, info = molt_core::vault::base_series_info(commitment))`,
/// derived for the reason [`wiki_base_key`] is.
pub fn vault_base_key(rotation_seed: &[u8; 32], commitment: &str) -> [u8; 32] {
    hkdf32(rotation_seed, &molt_core::vault::base_series_info(commitment))
}

/// The series id the folded vault base travels as: the head of
/// `sha256(base_series_info(commitment))`.
#[must_use]
pub fn vault_base_series(commitment: &str) -> [u8; MSG_ID_LEN] {
    let digest = Sha256::digest(molt_core::vault::base_series_info(commitment));
    let mut id = [0u8; MSG_ID_LEN];
    id.copy_from_slice(&digest[..MSG_ID_LEN]);
    id
}

/// **The key of a record's files** (`docs_archive/consulate/external_files.md`):
/// `R = HKDF-SHA256(ikm = the record's salt, info = "molt-ext-files-v1")`. Who has
/// `R` opens the files and learns nothing of the salt.
#[must_use]
pub fn ext_files_key(salt: &[u8; 32]) -> [u8; 32] {
    hkdf32(salt, b"molt-ext-files-v1")
}

/// A file's content key: `K = HKDF-SHA256(ikm = R, info = its SHA-256)`.
#[must_use]
pub fn ext_file_key(files_key: &[u8; 32], sha256: &[u8; 32]) -> [u8; 32] {
    hkdf32(files_key, sha256)
}

/// The series a file travels as between the seats of one DAO: the head of
/// `HKDF-SHA256(ikm = R, info = "molt-ext-series-v1" ‖ its SHA-256 ‖ le64(size))`.
/// Two records may name one hash with different sizes, and one of them is wrong.
#[must_use]
pub fn ext_file_series(files_key: &[u8; 32], sha256: &[u8; 32], size: u64) -> [u8; MSG_ID_LEN] {
    let whole = hkdf32(files_key, &[b"molt-ext-series-v1".as_slice(), sha256, &size.to_le_bytes()].concat());
    let mut id = [0u8; MSG_ID_LEN];
    id.copy_from_slice(&whole[..MSG_ID_LEN]);
    id
}

/// Frame one piece: header + payload, zero-padded to the uniform block.
pub fn frame_piece(index: u32, count: u32, payload: &[u8]) -> Result<Vec<u8>, NetError> {
    if payload.len() > PIECE_PAYLOAD_LEN {
        return Err(NetError::Framing(format!(
            "piece payload of {} bytes exceeds {PIECE_PAYLOAD_LEN}",
            payload.len()
        )));
    }
    let len = u32::try_from(payload.len()).map_err(|_| NetError::Framing("piece len".into()))?;
    let mut out = Vec::with_capacity(PIECE_HEADER_LEN + PIECE_PAYLOAD_LEN);
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out.resize(PIECE_HEADER_LEN + PIECE_PAYLOAD_LEN, 0);
    Ok(out)
}

/// Parse a framed piece: `(index, count, payload)`. Untrusted input —
/// every field is bounds-checked.
pub fn parse_piece(plain: &[u8]) -> Result<(u32, u32, &[u8]), NetError> {
    if plain.len() != PIECE_HEADER_LEN + PIECE_PAYLOAD_LEN {
        return Err(NetError::Framing(format!(
            "piece of {} bytes is not one uniform block",
            plain.len()
        )));
    }
    let word = |at: usize| {
        let mut b = [0u8; 4];
        b.copy_from_slice(&plain[at..at + 4]);
        u32::from_le_bytes(b)
    };
    let (index, count, len) = (word(0), word(4), word(8));
    let len = usize::try_from(len).map_err(|_| NetError::Framing("piece len".into()))?;
    if len > PIECE_PAYLOAD_LEN {
        return Err(NetError::Framing(format!("piece claims {len} payload bytes")));
    }
    Ok((index, count, &plain[PIECE_HEADER_LEN..PIECE_HEADER_LEN + len]))
}

/// Seal one piece for a holder's store or a publish: base64 of
/// `nonce ‖ AEAD(outer_key(K), frame)` — the 447 content.
pub fn seal_piece(key: &[u8; 32], index: u32, count: u32, payload: &[u8]) -> Result<String, NetError> {
    let framed = frame_piece(index, count, payload)?;
    seal_outer(&outer_key(key), &framed).map_err(|e| NetError::Crypto(e.to_string()))
}

/// Open one 447 content under the file's key: `(index, count, payload)`.
/// A foreign key (another file, another group) fails the AEAD - the key IS
/// the series filter.
pub fn open_piece(key: &[u8; 32], content: &str) -> Result<(u32, u32, Vec<u8>), NetError> {
    let plain = open_outer(&[outer_key(key)], content).map_err(|e| NetError::Crypto(e.to_string()))?;
    let (index, count, payload) = parse_piece(&plain)?;
    Ok((index, count, payload.to_vec()))
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The manifest: the sha256 of every UNPADDED plaintext slice, in order,
/// plus the geometry. On the wire it is two levels: the hash list chunked
/// into pieces of [`HASHES_PER_CHUNK`], and the top record naming those
/// chunks by hash; `root` = sha256(top record) is what the share (and the
/// persist block) carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Data pieces (`ceil(size / PIECE_PAYLOAD_LEN)`).
    pub count: u32,
    /// The file's byte length.
    pub size: u64,
    /// sha256 of every unpadded slice, in order.
    pub hashes: Vec<[u8; 32]>,
}

/// The top-level record as parsed off the wire: `count u32le | size u64le |
/// sha256(chunk_0) ‖ …`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopRecord {
    /// Data pieces.
    pub count: u32,
    /// The file's byte length.
    pub size: u64,
    /// sha256 of every manifest chunk, in slot order.
    pub chunk_hashes: Vec<[u8; 32]>,
}

impl TopRecord {
    /// The inverse of [`Manifest::top_bytes`]; the geometry must add up
    /// and fit one piece.
    pub fn parse(bytes: &[u8]) -> Result<TopRecord, NetError> {
        if bytes.len() < MANIFEST_HEADER_LEN || bytes.len() > PIECE_PAYLOAD_LEN {
            return Err(NetError::Framing("top record size".into()));
        }
        let mut c = [0u8; 4];
        c.copy_from_slice(&bytes[..4]);
        let count = u32::from_le_bytes(c);
        let mut z = [0u8; 8];
        z.copy_from_slice(&bytes[4..12]);
        let size = u64::from_le_bytes(z);
        let chunks = usize::try_from(Manifest::chunk_count_for(count)).unwrap_or(usize::MAX);
        let want = MANIFEST_HEADER_LEN.saturating_add(chunks.saturating_mul(32));
        if bytes.len() != want || count != Manifest::piece_count_for(size) || count > MAX_SERIES_PIECES {
            return Err(NetError::Framing("top record geometry does not add up".into()));
        }
        let chunk_hashes = hashes32(&bytes[MANIFEST_HEADER_LEN..]);
        Ok(TopRecord { count, size, chunk_hashes })
    }
}

impl Manifest {
    /// How many data pieces `size` bytes take.
    pub fn piece_count_for(size: u64) -> u32 {
        let block = u64::try_from(PIECE_PAYLOAD_LEN).unwrap_or(u64::MAX);
        u32::try_from(size.div_ceil(block)).unwrap_or(u32::MAX)
    }

    /// How many manifest chunks `count` slices take (0 for an empty file).
    pub fn chunk_count_for(count: u32) -> u32 {
        let per = u32::try_from(HASHES_PER_CHUNK).unwrap_or(u32::MAX);
        count.div_ceil(per)
    }

    /// The series' piece indices: data `0..count`, chunks `count..count+k`,
    /// the top record at `count+k`. `None` beyond [`MAX_SERIES_PIECES`].
    pub fn layout_for(count: u32) -> Option<SeriesLayout> {
        if count > MAX_SERIES_PIECES {
            return None;
        }
        let chunks = Manifest::chunk_count_for(count);
        let top = count.checked_add(chunks)?;
        Some(SeriesLayout { count, chunks, top })
    }

    /// The slot-th chunk of the hash list.
    pub fn chunk(&self, slot: u32) -> Vec<u8> {
        let from = usize::try_from(slot).unwrap_or(usize::MAX).saturating_mul(HASHES_PER_CHUNK);
        let to = from.saturating_add(HASHES_PER_CHUNK).min(self.hashes.len());
        self.hashes
            .get(from.min(self.hashes.len())..to)
            .unwrap_or(&[])
            .iter()
            .flat_map(|h| h.iter().copied())
            .collect()
    }

    /// `count u32le | size u64le | sha256(chunk_0) ‖ …` - the top record.
    pub fn top_bytes(&self) -> Vec<u8> {
        let chunks = Manifest::chunk_count_for(self.count);
        let mut out = Vec::with_capacity(MANIFEST_HEADER_LEN + 32 * usize::try_from(chunks).unwrap_or(0));
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        for slot in 0..chunks {
            out.extend_from_slice(&sha(&self.chunk(slot)));
        }
        out
    }

    /// Lowercase hex sha256 of [`Manifest::top_bytes`].
    pub fn root(&self) -> String {
        hex::encode(sha(&self.top_bytes()))
    }

    /// Rebuild the manifest from a verified top record and its chunks (the
    /// caller verified each chunk against the record).
    pub fn from_parts(top: &TopRecord, chunks: &[Vec<u8>]) -> Result<Manifest, NetError> {
        let bytes: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
        let want = usize::try_from(top.count).unwrap_or(usize::MAX).saturating_mul(32);
        if bytes.len() != want {
            return Err(NetError::Framing("manifest chunks do not add up to the count".into()));
        }
        let hashes = hashes32(&bytes);
        Ok(Manifest { count: top.count, size: top.size, hashes })
    }
}

/// Where a series' pieces sit: `0..count` data, `count..top` manifest
/// chunks, `top` the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeriesLayout {
    /// Data pieces.
    pub count: u32,
    /// Manifest chunks (indices `count..top`).
    pub chunks: u32,
    /// The top record's index.
    pub top: u32,
}

impl SeriesLayout {
    /// Every piece of the series, the top record included.
    pub fn pieces(self) -> u64 {
        u64::from(self.top) + 1
    }
}

/// Build the manifest by reading `reader` slice by slice (a 1 GB file
/// costs one block of memory); also the whole file's sha256 hex, the
/// share checksum, in the same pass.
pub fn manifest_of_reader<R: Read>(mut reader: R) -> std::io::Result<(Manifest, String)> {
    let mut whole = Sha256::new();
    let mut hashes = Vec::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; PIECE_PAYLOAD_LEN];
    loop {
        let n = read_full(&mut reader, &mut buf)?;
        if n == 0 {
            break;
        }
        whole.update(&buf[..n]);
        hashes.push(sha(&buf[..n]));
        size = size.saturating_add(u64::try_from(n).unwrap_or(0));
        if hashes.len() > usize::try_from(MAX_SERIES_PIECES).unwrap_or(usize::MAX) {
            return Err(std::io::Error::other("the file exceeds the largest series (~83 GB)"));
        }
        if n < PIECE_PAYLOAD_LEN {
            break;
        }
    }
    let count = u32::try_from(hashes.len())
        .map_err(|_| std::io::Error::other("more pieces than a u32 counts"))?;
    Ok((Manifest { count, size, hashes }, hex::encode(whole.finalize())))
}

/// Read until `buf` is full or the reader ends; the number of bytes read.
pub(crate) fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// What a fetch expects of a series, straight from the share message the
/// members hold (`FileMeta`): the ratified geometry and root.
#[derive(Clone, Debug)]
pub struct SeriesExpect {
    /// The share's data piece count.
    pub count: u32,
    /// The share's byte length.
    pub size: u64,
    /// The share's manifest root, hex - `None` where the caller verifies
    /// the assembled content itself against a stronger commitment (K6:
    /// the chain's threshold-signed content hash). Without it a lying
    /// holder can waste a transfer, never place wrong bytes.
    pub root: Option<String>,
    /// SHA-256 of the assembled content, hex: lets a rootless fetch
    /// disown a top record whose series assembles to other bytes.
    pub content: Option<String>,
}

/// Where fetched slices land: memory for tests and small files, a `.part`
/// file on the engine side (write-at, never pre-sized). A slice lands as
/// it ARRIVES - AEAD-authenticated under the members' key - and is
/// verified against its manifest chunk once that is known; a slice that
/// then fails is re-marked missing and the honest one overwrites it, so
/// the sink must tolerate a second write at the same index.
pub trait PieceSink {
    /// Land one slice at `index * PIECE_PAYLOAD_LEN`.
    fn put(&mut self, index: u32, payload: &[u8]) -> std::io::Result<()>;
    /// Where manifest-chunk candidates may spill while the top record is
    /// missing; `None` keeps them in (bounded) memory.
    fn spill_path(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// The data indices a resumed job already holds verified - skipped,
    /// never re-landed.
    fn held(&self) -> Vec<u32> {
        Vec::new()
    }
    /// A data slice at `index` verified against its manifest chunk (the
    /// resumable job's bookkeeping hook).
    fn verified(&mut self, index: u32) {
        let _ = index;
    }
    /// SHA-256 of the first `size` landed bytes; `None` = this sink
    /// cannot tell, and [`SeriesExpect::content`] goes unchecked.
    fn digest(&self, size: u64) -> Option<[u8; 32]> {
        let _ = size;
        None
    }
}

impl PieceSink for Vec<u8> {
    fn put(&mut self, index: u32, payload: &[u8]) -> std::io::Result<()> {
        let at = usize::try_from(index)
            .ok()
            .and_then(|i| i.checked_mul(PIECE_PAYLOAD_LEN))
            .ok_or_else(|| std::io::Error::other("piece offset overflow"))?;
        let end = at.saturating_add(payload.len());
        if self.len() < end {
            self.resize(end, 0);
        }
        self[at..end].copy_from_slice(payload);
        Ok(())
    }

    fn digest(&self, size: u64) -> Option<[u8; 32]> {
        let size = usize::try_from(size).ok()?;
        Some(self.get(..size).map_or([0u8; 32], sha))
    }
}

/// Take one round of the hour's SHARED publish budget (§5.4 - the same
/// persisted allowance the resend rounds draw from): `Err` = spent, the
/// upload is held until the hour rolls. Taken BEFORE any work the
/// publish would do, so a spent budget costs nothing.
pub async fn take_publish_round<S: crate::supervisor::StateStore>(
    store: &S,
    now: u64,
) -> Result<(), NetError> {
    let mut granted = false;
    store
        .update(|state| {
            let mut cur = state.group.unwrap_or_default();
            granted = crate::group_runtime::consume_resend_round(&mut cur, now);
            if granted {
                state.group = Some(cur);
            }
            granted
        })
        .await;
    if granted {
        Ok(())
    } else {
        Err(NetError::Framing(
            "publish budget spent - upload held until the hour rolls".to_string(),
        ))
    }
}

/// How long one piece's publish keeps retrying transient refusals before
/// the series gives up - longer than the pool's breaker window (up to
/// 60 s), so a relay back within a minute still gets the series. (M1
/// publishes a series whole; M2's trickle paces it instead.)
const PUBLISH_PIECE_PATIENCE: Duration = Duration::from_secs(120);

/// Whether a publish refusal is worth another attempt: a relay's "slow
/// down", a timeout, a dropped socket, the pool's own breaker ("backing
/// off") - yes; a local Framing/Crypto refusal, an empty or gated pool,
/// a relay's verdict (auth-required, blocked, restricted, invalid) - the
/// same answer in a second and in an hour - no.
pub(crate) fn transient_publish_error(e: &NetError) -> bool {
    match e {
        NetError::Framing(_) | NetError::Crypto(_) | NetError::Withdrawn => false,
        NetError::Refused { transient, .. } => *transient,
        NetError::Unreachable(text) => {
            let text = text.to_ascii_lowercase();
            !["no dialable relay", "auth-required", "requires auth", "blocked", "restricted", "invalid"]
                .iter()
                .any(|k| text.contains(k))
        }
        _ => true,
    }
}

/// Publish one sealed piece, retrying every transient refusal on a
/// backoff (`min(250 ms × 2^n, 10 s)`) within [`PUBLISH_PIECE_PATIENCE`];
/// a permanent refusal ends the series on the spot.
pub(crate) async fn publish_piece_paced(
    chan: &GroupChannel,
    outer: &[u8; 32],
    framed: &[u8],
    stamp: u64,
) -> Result<u64, NetError> {
    let started = tokio::time::Instant::now();
    let mut attempt = 0u32;
    loop {
        let err = match chan.publish_file_chunk_at(outer, framed, stamp).await {
            Ok((at, report)) if !report.accepted.is_empty() => return Ok(at),
            Ok(_) => NetError::Unreachable("no relay accepted the piece".into()),
            Err(e) => e,
        };
        if !transient_publish_error(&err) || started.elapsed() >= PUBLISH_PIECE_PATIENCE {
            return Err(err);
        }
        tracing::debug!(error = %err, attempt, "file plane: piece publish failed - retrying");
        let delay = Duration::from_millis(250u64 << attempt.min(6)).min(Duration::from_secs(10));
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(delay).await;
    }
}

/// [`publish_piece_paced`] for a piece sealed elsewhere (a mirror's
/// stored one): the same patience, the same verdicts.
pub(crate) async fn publish_content_paced(
    chan: &GroupChannel,
    content: &str,
    stamp: u64,
) -> Result<u64, NetError> {
    let started = tokio::time::Instant::now();
    let mut attempt = 0u32;
    loop {
        let err = match chan.publish_file_content_at(content, stamp).await {
            Ok((at, report)) if !report.accepted.is_empty() => return Ok(at),
            Ok(_) => NetError::Unreachable("no relay accepted the piece".into()),
            Err(e) => e,
        };
        if !transient_publish_error(&err) || started.elapsed() >= PUBLISH_PIECE_PATIENCE {
            return Err(err);
        }
        let delay = Duration::from_millis(250u64 << attempt.min(6)).min(Duration::from_secs(10));
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(delay).await;
    }
}

/// Publish a v2 series from `source`: the top record, then the manifest
/// chunks (so a replay serves them early), then every data slice in
/// order, each verified against `manifest` as it is read - a slice that
/// changed since the share aborts the publish (the round is spent; the
/// requester's watchdog fails it honestly). `stamp_for(index)` names each
/// piece's `created_at` (its window tag) - `None` = now. Returns `(first
/// stamp, data piece count)`; the first stamp is the series start.
pub async fn publish_series_v2(
    chan: &GroupChannel,
    key: &[u8; 32],
    source: &std::path::Path,
    manifest: &Manifest,
    stamp_for: Option<&(dyn Fn(u32) -> u64 + Sync)>,
) -> Result<(u64, u32), NetError> {
    let outer = outer_key(key);
    let count = manifest.count;
    let layout = Manifest::layout_for(count)
        .ok_or_else(|| NetError::Framing("the file exceeds the largest series".into()))?;
    let stamp = |index: u32| stamp_for.map_or_else(crate::ritual_net::now_secs, |f| f(index));
    let mut first: Option<u64> = None;
    let mut note = |at: u64| first = Some(first.map_or(at, |f| f.min(at)));
    let framed = frame_piece(layout.top, count, &manifest.top_bytes())?;
    note(publish_piece_paced(chan, &outer, &framed, stamp(layout.top)).await?);
    for slot in 0..layout.chunks {
        let index = count.saturating_add(slot);
        let framed = frame_piece(index, count, &manifest.chunk(slot))?;
        note(publish_piece_paced(chan, &outer, &framed, stamp(index)).await?);
    }
    // slice by slice: the file never sits in memory whole (a 1 GB share
    // is 24 000 pieces, one block at a time)
    let mut file = std::fs::File::open(source)
        .map_err(|e| NetError::Framing(format!("opening the shared file: {e}")))?;
    let mut buf = vec![0u8; PIECE_PAYLOAD_LEN];
    for index in 0..count {
        let n = read_full(&mut file, &mut buf)
            .map_err(|e| NetError::Framing(format!("reading the shared file: {e}")))?;
        let slice = &buf[..n];
        let want = manifest
            .hashes
            .get(usize::try_from(index).unwrap_or(usize::MAX))
            .ok_or_else(|| NetError::Framing("manifest shorter than its count".into()))?;
        if sha(slice) != *want {
            return Err(NetError::Framing(format!(
                "slice {index} no longer matches the share - the file changed"
            )));
        }
        let framed = frame_piece(index, count, slice)?;
        note(publish_piece_paced(chan, &outer, &framed, stamp(index)).await?);
    }
    Ok((first.unwrap_or_else(crate::ritual_net::now_secs), count))
}

/// Where manifest-chunk candidates wait for the top record: an append-only
/// spill file beside the `.part` when the sink has one, bounded memory
/// otherwise. Dedups by hash, bounded per slot and in total; the spill
/// file goes with the store.
struct CandidateStore {
    spill_path: Option<std::path::PathBuf>,
    file: Option<std::fs::File>,
    memory: Vec<Vec<u8>>,
    /// slot → (hash, spill offset or memory index, len)
    slots: BTreeMap<u32, Vec<([u8; 32], u64, usize)>>,
    total: usize,
}

impl CandidateStore {
    fn new(spill_path: Option<std::path::PathBuf>) -> Self {
        CandidateStore {
            spill_path,
            file: None,
            memory: Vec::new(),
            slots: BTreeMap::new(),
            total: 0,
        }
    }

    fn capacity(&self) -> usize {
        if self.spill_path.is_some() {
            SPILL_DISK_MAX
        } else {
            SPILL_MEMORY_MAX
        }
    }

    /// Remember a candidate; `false` = the bounds refused it.
    fn push(&mut self, slot: u32, payload: &[u8]) -> bool {
        use std::io::{Seek as _, Write as _};
        let hash = sha(payload);
        let known = self.slots.get(&slot).map_or(0, Vec::len);
        if self
            .slots
            .get(&slot)
            .is_some_and(|e| e.iter().any(|(h, _, _)| *h == hash))
        {
            return true;
        }
        if known >= MANIFEST_CANDIDATES_PER_SLOT
            || self.total.saturating_add(payload.len()) > self.capacity()
        {
            return false;
        }
        if self.file.is_none() {
            if let Some(path) = &self.spill_path {
                match std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .read(true)
                    .write(true)
                    .open(path)
                {
                    Ok(f) => self.file = Some(f),
                    Err(e) => {
                        tracing::warn!(error = %e, "file plane: no spill file - candidates stay in memory");
                        self.spill_path = None;
                    }
                }
            }
        }
        let at = match self.file.as_mut() {
            Some(file) => {
                let Ok(end) = file.seek(std::io::SeekFrom::End(0)) else {
                    return false;
                };
                if file.write_all(payload).is_err() {
                    return false;
                }
                end
            }
            None => {
                self.memory.push(payload.to_vec());
                u64::try_from(self.memory.len() - 1).unwrap_or(u64::MAX)
            }
        };
        self.slots.entry(slot).or_default().push((hash, at, payload.len()));
        self.total = self.total.saturating_add(payload.len());
        true
    }

    /// Every candidate of `slot`, in arrival order (a slot settles at
    /// most once, so the entries leave the store).
    fn take(&mut self, slot: u32) -> Vec<Vec<u8>> {
        use std::io::{Read as _, Seek as _};
        let Some(entries) = self.slots.remove(&slot) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(entries.len());
        for (_, at, len) in entries {
            match self.file.as_mut() {
                Some(file) => {
                    let mut buf = vec![0u8; len];
                    if file.seek(std::io::SeekFrom::Start(at)).is_ok()
                        && file.read_exact(&mut buf).is_ok()
                    {
                        out.push(buf);
                    }
                }
                None => {
                    if let Some(c) = usize::try_from(at).ok().and_then(|i| self.memory.get(i)) {
                        out.push(c.clone());
                    }
                }
            }
        }
        out
    }
}

impl Drop for CandidateStore {
    fn drop(&mut self) {
        if let (Some(path), Some(_)) = (&self.spill_path, self.file.take()) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// What a data slice at `index` must be long: a full block, the last one
/// the file's remainder. `None` = no such data index.
pub(crate) fn expected_slice_len(index: u32, count: u32, size: u64) -> Option<usize> {
    if index >= count {
        return None;
    }
    if index + 1 < count {
        return Some(PIECE_PAYLOAD_LEN);
    }
    let block = u64::try_from(PIECE_PAYLOAD_LEN).ok()?;
    let head = u64::from(count - 1).checked_mul(block)?;
    usize::try_from(size.checked_sub(head)?).ok()
}

/// The hash a manifest chunk names for `index` (`per` hashes per chunk).
fn hash_in(chunk: &[u8], index: u32, per: u32) -> Option<[u8; 32]> {
    let at = usize::try_from(index % per).ok()?.checked_mul(32)?;
    chunk.get(at..at + 32).map(|h| {
        let mut a = [0u8; 32];
        a.copy_from_slice(h);
        a
    })
}

/// The slices a fetch holds before their chunk is known: what sits in the
/// sink (its hash) and the bounded alternatives that arrived for the same
/// index - a landed slice is never overwritten, the chunk picks.
struct Unverified {
    landed: HashMap<u32, [u8; 32]>,
    side: HashMap<u32, Vec<Vec<u8>>>,
    side_bytes: usize,
    side_max: usize,
}

impl Unverified {
    fn new(side_max: usize) -> Self {
        Self { landed: HashMap::new(), side: HashMap::new(), side_bytes: 0, side_max }
    }

    fn offer_side(&mut self, index: u32, payload: &[u8]) {
        let cands = self.side.entry(index).or_default();
        if cands.len() >= SLICE_CANDIDATES_PER_INDEX
            || self.side_bytes.saturating_add(payload.len()) > self.side_max
            || cands.iter().any(|c| c == payload)
        {
            return;
        }
        cands.push(payload.to_vec());
        self.side_bytes = self.side_bytes.saturating_add(payload.len());
    }

    fn forget_side(&mut self, index: u32) {
        if let Some(cands) = self.side.remove(&index) {
            let bytes: usize = cands.iter().map(Vec::len).sum();
            self.side_bytes = self.side_bytes.saturating_sub(bytes);
        }
    }

    /// A chunk arrived and verified: every index it covers settles - the
    /// landed slice if the chunk names it, else a side candidate it names
    /// (written over the impostor), else nothing (missing again).
    fn settle(
        &mut self,
        slot: u32,
        chunk: &[u8],
        count: u32,
        per: u32,
        verified: &mut HashSet<u32>,
        sink: &mut (dyn PieceSink + Send),
    ) -> Result<(), NetError> {
        let from = slot.saturating_mul(per);
        let to = from.saturating_add(per).min(count);
        for index in from..to {
            let want = hash_in(chunk, index, per);
            let landed = self.landed.remove(&index);
            if landed.is_some() && landed == want {
                verified.insert(index);
                sink.verified(index);
                self.forget_side(index);
                continue;
            }
            let good = self
                .side
                .get(&index)
                .and_then(|cands| cands.iter().find(|c| Some(sha(c)) == want).cloned());
            self.forget_side(index);
            if let Some(payload) = good {
                sink.put(index, &payload)
                    .map_err(|e| NetError::Framing(format!("landing piece {index}: {e}")))?;
                verified.insert(index);
                sink.verified(index);
            } else if landed.is_some() {
                tracing::debug!(index, "file plane: a landed slice fails its manifest hash - waiting for another");
            }
        }
        Ok(())
    }
}

type Top = (TopRecord, [u8; 32]);

/// The top records a rootless fetch (no manifest root to check one against)
/// saw: each gets its turn in the order it was first seen, so later ones hold
/// none up. A clone given to the next run of the same fetch goes on from here.
#[derive(Clone, Default)]
pub struct TopTurns(std::sync::Arc<std::sync::Mutex<Tops>>);

#[derive(Default)]
struct Tops {
    untried: std::collections::VecDeque<Top>,
    /// Longest ago first; the one in use is the last.
    tried: std::collections::VecDeque<Top>,
    /// Their series are another content.
    disowned: HashSet<[u8; 32]>,
    turns: u32,
}

impl TopTurns {
    fn with<T>(&self, f: impl FnOnce(&mut Tops) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// `true`: a new one, which now waits for its turn. Without room it comes
    /// again with the next replay.
    fn offer(&self, top: Top) -> bool {
        self.with(|t| {
            let known = t.disowned.contains(&top.1) || t.untried.iter().chain(&t.tried).any(|(_, h)| *h == top.1);
            let each = std::mem::size_of::<Top>() + 32 * top.0.chunk_hashes.len();
            let most = TOPS_KEPT_MAX.min(TOPS_KEPT_BYTES / each).max(2);
            if !known && t.untried.len() + t.tried.len() >= most && t.tried.len() > 1 {
                t.tried.pop_front();
            }
            let takes = !known && t.untried.len() + t.tried.len() < most;
            if takes {
                t.untried.push_back(top);
            }
            takes
        })
    }

    /// The one whose turn it is after `now`; `None`: there is no other.
    fn next(&self, now: Option<&[u8; 32]>) -> Option<Top> {
        self.with(|t| {
            let others = t.tried.front().is_some_and(|(_, h)| Some(h) != now);
            let again = others && (t.untried.is_empty() || t.turns % TOP_AGAIN_EVERY == TOP_AGAIN_EVERY - 1);
            let top = if again { t.tried.pop_front() } else { t.untried.pop_front() }?;
            t.turns = t.turns.wrapping_add(1);
            t.tried.push_back(top.clone());
            Some(top)
        })
    }

    /// The series of `hash` is another content. `sure`: no piece of an earlier
    /// run was in it, else it is the first to be tried again.
    fn disown(&self, hash: &[u8; 32], sure: bool) {
        self.with(|t| {
            let at = t.tried.iter().position(|(_, h)| h == hash);
            let top = at.and_then(|at| t.tried.remove(at));
            if !sure {
                t.untried.extend(top);
                t.untried.rotate_right(usize::from(!t.untried.is_empty()));
            } else if t.disowned.len() < TOPS_DISOWNED_MAX {
                t.disowned.insert(*hash);
            }
        });
    }
}

/// How a v2 fetch runs: the one-shot (a quiet window ends it, a ceiling
/// stops a hostile trickle) or the resumable job of §3.2 (`on_quiet`
/// decides after every quiet slice, the subscription re-places itself at
/// the day roll, no ceiling).
pub struct FetchOpts<'a> {
    /// The quiet slice.
    pub quiet: Duration,
    /// A total deadline; `None` = none.
    pub ceiling: Option<Duration>,
    /// Called with the missing ranges after every quiet slice: `true`
    /// keeps waiting, `false` ends the fetch. `None` = the one-shot.
    pub on_quiet: Option<&'a mut QuietHook>,
    /// Bytes held in memory for slices that arrived beside a landed one.
    pub side_max: usize,
    /// What earlier runs of this fetch learned of its top records.
    pub tops: TopTurns,
}

/// [`FetchOpts::side_max`] unless a fetch needs a lower bound.
pub const SIDE_MAX: usize = 32 * 1024 * 1024;

/// What a resumable fetch does after a quiet slice, given the missing
/// ranges: `true` keeps waiting.
pub type QuietHook = dyn FnMut(Vec<(u32, u32)>) -> bool + Send;

/// The one-shot v2 fetch: [`fetch_series_v2_with`] where a quiet window
/// is the honest miss and [`FETCH_CEILING`] the hostile-trickle stop.
pub async fn fetch_series_v2(
    chan: &GroupChannel,
    key: &[u8; 32],
    start_stamp: u64,
    expect: &SeriesExpect,
    sink: &mut (dyn PieceSink + Send),
    quiet: Option<Duration>,
) -> Result<Manifest, NetError> {
    let opts = FetchOpts {
        quiet: quiet.unwrap_or(FETCH_QUIET),
        ceiling: Some(FETCH_CEILING),
        on_quiet: None,
        side_max: SIDE_MAX,
        tops: TopTurns::default(),
    };
    fetch_series_v2_with(chan, key, start_stamp, expect, sink, opts).await
}

/// The pieces of a series a fetch still misses, as inclusive ranges
/// (data first, then the manifest chunks, then the top record; at most
/// [`PIECE_WANT_MAX_RANGES`]).
#[must_use]
pub fn missing_ranges(
    verified: &HashSet<u32>,
    chunks_known: &[bool],
    have_top: bool,
    layout: SeriesLayout,
) -> Vec<(u32, u32)> {
    let mut missing: Vec<u32> = (0..layout.count).filter(|i| !verified.contains(i)).collect();
    for (slot, known) in chunks_known.iter().enumerate() {
        if !known {
            if let Ok(slot) = u32::try_from(slot) {
                missing.push(layout.count.saturating_add(slot));
            }
        }
    }
    if !have_top {
        missing.push(layout.top);
    }
    let mut out: Vec<(u32, u32)> = Vec::new();
    for index in missing {
        match out.last_mut() {
            Some((_, hi)) if *hi + 1 == index => *hi = index,
            _ => out.push((index, index)),
        }
    }
    out.truncate(crate::piece_want::PIECE_WANT_MAX_RANGES);
    out
}

/// The first retry of a resumable fetch's subscription; doubling to [`FETCH_SUB_RETRY_CAP`].
const FETCH_SUB_RETRY: Duration = Duration::from_secs(1);
const FETCH_SUB_RETRY_CAP: Duration = Duration::from_secs(60);

/// A fetch's first subscription. The resumable job waits out an
/// unreachable pool (a relay not up yet) on a backoff, within its ceiling;
/// the one-shot and a withdrawn pool fail at once.
async fn first_fetch_sub(
    chan: &GroupChannel,
    start_stamp: u64,
    resumable: bool,
    deadline: Option<tokio::time::Instant>,
) -> Result<crate::ritual_net::CatchupSub, NetError> {
    let mut wait = FETCH_SUB_RETRY;
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        let err = match chan.subscribe_files_from(start_stamp, MAX_CATCHUP_WINDOWS).await {
            Ok(sub) => return Ok(sub),
            Err(e @ NetError::Unreachable(_)) if resumable => e,
            Err(e) => return Err(e),
        };
        if deadline.is_some_and(|d| tokio::time::Instant::now() + wait >= d) {
            return Err(err);
        }
        if attempt.is_power_of_two() {
            tracing::info!(attempt, retry_in_ms = wait.as_millis(), error = %err, "file_fetch=no_relay");
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(FETCH_SUB_RETRY_CAP);
    }
}

/// Fetch a v2 series that started at `start_stamp`: subscribe the windows
/// from there to now (at most [`MAX_CATCHUP_WINDOWS`]; no stored-event
/// cut-off, a backpressured channel), open every piece under the file's
/// key, land data slices as they arrive (geometry-checked, never
/// overwritten), verify the top record by root, each chunk by the record,
/// each slice by its chunk (relays replay newest first, so the manifest
/// tends to come LAST - nothing waits for it, nothing is dropped for lack
/// of it). A slice still missing after the relays went quiet is the
/// honest miss - the one-shot ends there, the resumable job asks
/// (`FetchOpts::on_quiet`).
pub async fn fetch_series_v2_with(
    chan: &GroupChannel,
    key: &[u8; 32],
    start_stamp: u64,
    expect: &SeriesExpect,
    sink: &mut (dyn PieceSink + Send),
    mut opts: FetchOpts<'_>,
) -> Result<Manifest, NetError> {
    if expect.count != Manifest::piece_count_for(expect.size) {
        return Err(NetError::Framing(
            "the share's piece count does not match its size".to_string(),
        ));
    }
    let layout = Manifest::layout_for(expect.count)
        .ok_or_else(|| NetError::Framing("the share exceeds the largest series".into()))?;
    let root = expect.root.as_ref().map(|r| r.to_lowercase());
    let outer = outer_key(key);
    let count = layout.count;
    let chunk_slots = usize::try_from(layout.chunks).unwrap_or(usize::MAX);
    let deadline = opts.ceiling.map(|c| tokio::time::Instant::now() + c);
    let mut sub = first_fetch_sub(chan, start_stamp, opts.on_quiet.is_some(), deadline).await?;
    let mut top: Option<TopRecord> = None;
    let mut top_hash = [0u8; 32];
    if let Some((record, hash)) = root.is_none().then(|| opts.tops.next(None)).flatten() {
        (top, top_hash) = (Some(record), hash);
    }
    let content = expect.content.as_ref().map(|c| c.to_lowercase());
    let stall_after = opts.quiet.saturating_mul(TOP_STALL_QUIETS);
    let mut mark = (usize::MAX, 0usize);
    let mut moved = tokio::time::Instant::now();
    let mut doubt = false;
    let mut ask_top = false;
    // no other record is left to try: the next new one is tried at once
    let mut alone = false;
    let mut chunks: Vec<Option<Vec<u8>>> = vec![None; chunk_slots];
    let mut candidates = CandidateStore::new(sink.spill_path());
    let mut pending = Unverified::new(opts.side_max);
    // a resumed job skips what it verified before
    let mut verified: HashSet<u32> = sink.held().into_iter().filter(|i| *i < count).collect();
    let mut resumed = !verified.is_empty();
    let per = u32::try_from(HASHES_PER_CHUNK).unwrap_or(u32::MAX);
    // the last piece that brought something: other files' pieces on the
    // channel hold no question up
    let mut had = tokio::time::Instant::now();
    loop {
        let done = top.is_some()
            && chunks.iter().all(Option::is_some)
            && verified.len() == usize::try_from(count).unwrap_or(usize::MAX);
        let wrong = done
            && root.is_none()
            && content.as_ref().is_some_and(|want| {
                sink.digest(expect.size).is_some_and(|have| &hex::encode(have) != want)
            });
        if wrong {
            tracing::debug!("file plane: a top record's series is not the committed content - disowned");
            opts.tops.disown(&top_hash, !resumed);
            if resumed {
                return Err(NetError::Framing("pieces of an earlier run are another content".to_string()));
            }
            top = None;
            doubt = true;
        } else if done {
            let top = top.take().ok_or_else(|| NetError::Framing("no top record".into()))?;
            let parts: Vec<Vec<u8>> = chunks.into_iter().flatten().collect();
            return Manifest::from_parts(&top, &parts);
        }
        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            return Err(NetError::Framing(
                "the fetch budget is spent - the series did not complete".to_string(),
            ));
        }
        if root.is_none() {
            let progress = (verified.len(), chunks.iter().filter(|c| c.is_some()).count());
            if progress != mark {
                mark = progress;
                moved = tokio::time::Instant::now();
                alone = false;
            } else if top.is_some() && moved.elapsed() >= stall_after {
                doubt = true;
            }
        }
        if doubt {
            doubt = false;
            moved = tokio::time::Instant::now();
            // the holders may have the right one still to send
            ask_top = true;
            let next = opts.tops.next(top.as_ref().map(|_| &top_hash));
            alone = next.is_none();
            if next.is_some() || top.is_none() {
                top = None;
                if let Some((record, hash)) = next {
                    (top, top_hash) = (Some(record), hash);
                }
                tracing::debug!("file plane: rootless fetch restarts on another top record");
                chunks = vec![None; chunk_slots];
                verified.clear();
                pending = Unverified::new(opts.side_max);
                candidates = CandidateStore::new(sink.spill_path());
                mark = (0, 0);
                resumed = false;
                match chan.subscribe_files_from(start_stamp, MAX_CATCHUP_WINDOWS).await {
                    Ok(fresh) => sub = fresh,
                    Err(e) => tracing::debug!(error = %e, "file plane: re-placing the fetch subscription failed"),
                }
            }
            continue;
        }
        let wait = match opts.on_quiet {
            Some(_) => opts.quiet.saturating_sub(had.elapsed()),
            None => opts.quiet,
        };
        let heard = if wait.is_zero() { GroupRecv::Idle } else { sub.recv(wait).await };
        match heard {
            GroupRecv::Frame { content, .. } => {
                // another file's piece, or a foreign group's: not ours to read
                let Ok(plain) = open_outer(&[outer], &content) else {
                    continue;
                };
                let Ok((index, claimed, payload)) = parse_piece(&plain) else {
                    continue;
                };
                if claimed != count || index > layout.top {
                    continue; // a re-share under the same key cannot happen; refuse the geometry anyway
                }
                if index == layout.top {
                    let hash = sha(payload);
                    if (top.is_some() && root.is_some())
                        || root.as_ref().is_some_and(|r| &hex::encode(hash) != r)
                    {
                        continue; // a record the root disowns is a forgery
                    }
                    let Ok(record) = TopRecord::parse(payload) else {
                        continue;
                    };
                    if record.count != count || record.size != expect.size {
                        continue;
                    }
                    let mut mine = Some((record, hash));
                    if root.is_none() {
                        let new = mine.take().is_some_and(|m| opts.tops.offer(m));
                        if top.is_some() {
                            // tried once ours stalls
                            doubt |= new && alone;
                            continue;
                        }
                        mine = opts.tops.next(None);
                    }
                    let Some((record, hash)) = mine else {
                        continue;
                    };
                    top_hash = hash;
                    had = tokio::time::Instant::now();
                    // the chunks that waited for the record: the one whose
                    // hash it names wins, the rest were forgeries
                    for slot in 0..layout.chunks {
                        let at = usize::try_from(slot).unwrap_or(usize::MAX);
                        let want = record.chunk_hashes.get(at);
                        let good = candidates.take(slot).into_iter().find(|c| Some(&sha(c)) == want);
                        if let Some(good) = good {
                            pending.settle(slot, &good, count, per, &mut verified, sink)?;
                            if let Some(entry) = chunks.get_mut(at) {
                                *entry = Some(good);
                            }
                        }
                    }
                    top = Some(record);
                    continue;
                }
                if index >= count {
                    let slot = index - count;
                    let at = usize::try_from(slot).unwrap_or(usize::MAX);
                    if chunks.get(at).is_some_and(Option::is_some) {
                        continue;
                    }
                    match &top {
                        Some(record) => {
                            if record.chunk_hashes.get(at) == Some(&sha(payload)) {
                                pending.settle(slot, payload, count, per, &mut verified, sink)?;
                                if let Some(entry) = chunks.get_mut(at) {
                                    *entry = Some(payload.to_vec());
                                }
                                had = tokio::time::Instant::now();
                            }
                        }
                        None => {
                            let before = candidates.total;
                            if candidates.push(slot, payload) {
                                if candidates.total != before {
                                    had = tokio::time::Instant::now();
                                }
                            } else {
                                tracing::debug!(slot, "file plane: manifest candidates full - dropping one");
                            }
                        }
                    }
                    continue;
                }
                if verified.contains(&index) {
                    continue;
                }
                // geometry first: a slice of the wrong length can never be
                // the honest one, and a full-length impostor at the tail
                // would grow the file past its size
                if expected_slice_len(index, count, expect.size) != Some(payload.len()) {
                    continue;
                }
                let have = sha(payload);
                match chunks.get(usize::try_from(index / per).unwrap_or(usize::MAX)).and_then(Option::as_ref) {
                    Some(chunk) => {
                        if hash_in(chunk, index, per) == Some(have) {
                            sink.put(index, payload)
                                .map_err(|e| NetError::Framing(format!("landing piece {index}: {e}")))?;
                            verified.insert(index);
                            sink.verified(index);
                            had = tokio::time::Instant::now();
                        } else {
                            tracing::debug!(index, "file plane: dropping a slice that fails its manifest hash");
                        }
                    }
                    None => match pending.landed.get(&index) {
                        Some(landed) if *landed == have => {}
                        // never over the landed one: the chunk decides
                        Some(_) => pending.offer_side(index, payload),
                        None => {
                            sink.put(index, payload)
                                .map_err(|e| NetError::Framing(format!("landing piece {index}: {e}")))?;
                            pending.landed.insert(index, have);
                            had = tokio::time::Instant::now();
                        }
                    },
                }
            }
            quiet @ (GroupRecv::Idle | GroupRecv::Deaf(_)) => {
                let Some(on_quiet) = opts.on_quiet.as_mut() else {
                    return Err(match (quiet, &top) {
                        (GroupRecv::Deaf(why), _) => {
                            NetError::Framing(format!("file subscription is deaf: {why}"))
                        }
                        (_, None) => NetError::Framing(
                            "no manifest of this series arrived - the relays do not hold it".to_string(),
                        ),
                        (_, Some(_)) => NetError::Framing(format!(
                            "{} of {count} pieces missing after the relays went quiet",
                            usize::try_from(count).unwrap_or(usize::MAX).saturating_sub(verified.len())
                        )),
                    });
                };
                // the resumable job: re-place the subscription once the day
                // rolled past its windows, then let the caller ask
                if !sub.covers(&chan.current_window_tags()) {
                    match chan.subscribe_files_from(start_stamp, MAX_CATCHUP_WINDOWS).await {
                        Ok(fresh) => sub = fresh,
                        Err(e) => tracing::debug!(error = %e, "file plane: re-placing the fetch subscription failed"),
                    }
                }
                let chunks_known: Vec<bool> = chunks.iter().map(Option::is_some).collect();
                let missing = missing_ranges(&verified, &chunks_known, top.is_some() && !ask_top, layout);
                had = tokio::time::Instant::now();
                if !on_quiet(missing) {
                    return Err(NetError::Framing("the fetch was cancelled".to_string()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relay's verdict and an empty pool are the same answer in an
    /// hour; a limit, a timeout or the pool's own breaker are not.
    #[test]
    fn publish_refusals_sort_into_transient_and_permanent() {
        let u = |t: &str| NetError::Unreachable(t.to_string());
        assert!(transient_publish_error(&u("relay refused: rate-limited: slow down")));
        assert!(transient_publish_error(&u("connect timed out")));
        assert!(transient_publish_error(&u("ws recv: timed out")));
        assert!(transient_publish_error(&u("backing off")));
        assert!(transient_publish_error(&u("no relay accepted the event (1 tried): connection reset")));
        assert!(!transient_publish_error(&u("no dialable relay - the pool is empty or gated")));
        assert!(!transient_publish_error(&u("relay refused: blocked: no files")));
        assert!(!transient_publish_error(&u("relay requires AUTH to publish - refused to link the publish key: auth-required: x")));
        assert!(!transient_publish_error(&u("relay refused: invalid: bad sig")));
        assert!(!transient_publish_error(&NetError::Framing("x".into())));
        assert!(!transient_publish_error(&NetError::Crypto("x".into())));
        let refused = |transient| NetError::Refused { reason: "x".into(), shape: "busy", transient };
        assert!(transient_publish_error(&refused(true)));
        assert!(!transient_publish_error(&refused(false)));
    }

    /// Top records take turns in the order they came: new ones that never end
    /// hold none up, one that had a turn gets another, and the room is bounded.
    #[test]
    fn top_records_take_turns() {
        let top = |n: u32| (TopRecord { count: 1, size: 1, chunk_hashes: vec![[0; 32]] }, sha(&n.to_le_bytes()));
        let turns = TopTurns::default();
        assert!(turns.next(None).is_none());
        for n in 0..5 {
            assert!(turns.offer(top(n)) && !turns.offer(top(n)));
        }
        let (mut now, mut seen) = (None, Vec::new());
        for n in 0..20 {
            turns.offer(top(100 + n));
            now = turns.next(now.as_ref()).map(|(_, h)| h);
            seen.extend(now);
        }
        let had = |n: u32| seen.iter().filter(|h| **h == top(n).1).count();
        assert!((0..5).all(|n| had(n) > 0) && had(0) > 1, "{:?}", (0..5).map(had).collect::<Vec<_>>());
        // another run goes on, a disowned one stays away
        let last = now.expect("a turn");
        let next = turns.clone();
        next.disown(&last, true);
        assert!(next.next(None).is_some_and(|(_, h)| h != last));
        for n in 0..2 * u32::try_from(TOPS_KEPT_MAX).expect("fits") {
            turns.offer(top(1_000 + n));
        }
        assert!(turns.with(|t| t.untried.len() + t.tried.len()) <= TOPS_KEPT_MAX);
        // the only one keeps its place, and one spoiled by an earlier run comes first
        let one = TopTurns::default();
        one.offer(top(1));
        let (_, h) = one.next(None).expect("the one");
        assert!(one.next(Some(&h)).is_none() && one.next(None).is_some());
        one.offer(top(2));
        one.disown(&h, false);
        assert_eq!(one.next(None).map(|(_, h)| h), Some(h));
    }

    /// The id is deterministic (a re-publish dedups) and share-distinct.
    #[test]
    fn series_ids_are_deterministic_and_distinct() {
        let a = series_id("aa11");
        assert_eq!(a, series_id("aa11"));
        assert_ne!(a, series_id("aa12"));
    }

    /// One sealed+base64'd chunk stays under the strict relay event budget.
    #[test]
    fn a_sealed_chunk_fits_the_relay_budget() {
        // seal_outer: 12-byte nonce + AEAD tag 16, then base64 (4/3)
        let sealed = (FILE_CHUNK_PLAIN_LEN + 12 + 16).div_ceil(3) * 4;
        assert!(sealed < 64 * 1024, "sealed chunk is {sealed} bytes");
    }

    /// A v2 piece (header + block) sealed and base64'd stays under the
    /// relay budget too.
    #[test]
    fn a_sealed_v2_piece_fits_the_relay_budget() {
        let sealed = (PIECE_HEADER_LEN + PIECE_PAYLOAD_LEN + 12 + 16).div_ceil(3) * 4;
        assert!(sealed < 64 * 1024, "sealed piece is {sealed} bytes");
    }

    /// Frame → seal → open → parse round-trips; the payload length is real,
    /// the block uniform; a foreign key does not open it.
    #[test]
    fn a_piece_round_trips_under_its_key_and_not_under_another() {
        let key = [3u8; 32];
        let content = seal_piece(&key, 7, 9, b"short slice").expect("seal");
        let (index, count, payload) = open_piece(&key, &content).expect("open");
        assert_eq!((index, count), (7, 9));
        assert_eq!(payload, b"short slice");
        assert!(open_piece(&[4u8; 32], &content).is_err(), "another key is another series");
        assert!(frame_piece(0, 1, &vec![0u8; PIECE_PAYLOAD_LEN + 1]).is_err());
    }

    /// The manifest of a reader: three slices (two full, one short), the
    /// geometry pinned, the whole-file sha256 alongside, the root stable,
    /// and the two wire levels round-trip through the top record.
    #[test]
    fn the_manifest_reads_slice_by_slice() {
        let bytes: Vec<u8> = (0..(2 * PIECE_PAYLOAD_LEN + 100)).map(|i| u8::try_from(i % 251).unwrap_or(0)).collect();
        let (m, sha) = manifest_of_reader(bytes.as_slice()).expect("manifest");
        assert_eq!(m.count, 3);
        assert_eq!(m.size, u64::try_from(bytes.len()).expect("fits"));
        assert_eq!(m.hashes.len(), 3);
        assert_eq!(m.hashes[2], <[u8; 32]>::from(Sha256::digest(&bytes[2 * PIECE_PAYLOAD_LEN..])));
        assert_eq!(sha, hex::encode(Sha256::digest(&bytes)));
        assert_eq!(m.root().len(), 64);
        assert_eq!(Manifest::piece_count_for(0), 0);
        assert_eq!(Manifest::piece_count_for(1), 1);
        let layout = Manifest::layout_for(m.count).expect("layout");
        assert_eq!((layout.chunks, layout.top, layout.pieces()), (1, 4, 5));
        let top = TopRecord::parse(&m.top_bytes()).expect("top parses");
        assert_eq!((top.count, top.size), (m.count, m.size));
        assert_eq!(top.chunk_hashes, vec![sha256_of(&m.chunk(0))]);
        assert_eq!(Manifest::from_parts(&top, &[m.chunk(0)]).expect("rebuild"), m);
        // a record whose count disagrees with its size is refused
        let mut bad = m.top_bytes();
        bad[0] = 9;
        assert!(TopRecord::parse(&bad).is_err());
        assert!(Manifest::from_parts(&top, &[m.chunk(0)[..32].to_vec()]).is_err());
    }

    fn sha256_of(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    /// A manifest past one chunk (1 375 slices) splits into chunks the top
    /// record names by hash; the largest series is the one whose record
    /// still fits a piece.
    #[test]
    fn a_large_manifest_chunks_and_the_series_is_bounded() {
        let count = 3_000u32;
        let hashes: Vec<[u8; 32]> = (0..count).map(|i| [u8::try_from(i % 251).unwrap_or(0); 32]).collect();
        let m = Manifest {
            count,
            size: u64::from(count) * u64::try_from(PIECE_PAYLOAD_LEN).expect("fits"),
            hashes,
        };
        let layout = Manifest::layout_for(count).expect("layout");
        assert_eq!(layout.chunks, 3);
        assert_eq!(layout.top, 3_003);
        let top = TopRecord::parse(&m.top_bytes()).expect("top");
        assert_eq!(top.chunk_hashes.len(), 3);
        let chunks: Vec<Vec<u8>> = (0..3).map(|s| m.chunk(s)).collect();
        assert_eq!(chunks[2].len(), (3_000 - 2 * HASHES_PER_CHUNK) * 32);
        assert_eq!(Manifest::from_parts(&top, &chunks).expect("rebuild"), m);
        assert_eq!(
            usize::try_from(MAX_SERIES_PIECES).expect("fits"),
            (PIECE_PAYLOAD_LEN - MANIFEST_HEADER_LEN) / 32 * HASHES_PER_CHUNK,
            "the top record of the largest series fills exactly one piece"
        );
        assert_eq!(Manifest::layout_for(MAX_SERIES_PIECES).map(|l| l.chunks), Some(1_374));
        assert!(Manifest::layout_for(MAX_SERIES_PIECES + 1).is_none());
        assert_eq!(Manifest::layout_for(0).expect("empty file").pieces(), 1);
    }

    /// Missing pieces compress to inclusive ranges: data, chunks, then the
    /// top record.
    #[test]
    fn missing_pieces_compress_to_ranges() {
        let layout = Manifest::layout_for(6).expect("layout");
        let verified: HashSet<u32> = [0, 1, 4].into_iter().collect();
        assert_eq!(
            missing_ranges(&verified, &[false], false, layout),
            vec![(2, 3), (5, 7)]
        );
        let all: HashSet<u32> = (0..6).collect();
        assert!(missing_ranges(&all, &[true], true, layout).is_empty());
    }

    /// The outer key is one HKDF step from K - pinned to its value so a
    /// silent change of the derivation cannot orphan every published series.
    #[test]
    fn the_outer_key_derivation_is_pinned() {
        assert_eq!(
            hex::encode(outer_key(&[0u8; 32])),
            "6c911e70bba42849427e78e7a3eca17573df92b2c5f19b378c12cda2fcddf679"
        );
        assert_ne!(outer_key(&[0u8; 32]), outer_key(&[1u8; 32]));
    }

    /// A vault payload's series is its own family: derived from the hash,
    /// stable, and never the wiki base's id or key for the same hex.
    #[test]
    fn a_vault_payload_series_is_its_own_family() {
        let hash = "ab".repeat(32);
        let seed = [9u8; 32];
        assert_eq!(vault_payload_series(&hash), vault_payload_series(&hash));
        assert_ne!(vault_payload_series(&hash), vault_payload_series(&"cd".repeat(32)));
        assert_ne!(Some(vault_payload_series(&hash)), wiki_base_series(&hash));
        assert_ne!(vault_payload_key(&seed, &hash), wiki_base_key(&seed, &hash));
        assert_ne!(vault_payload_key(&seed, &hash), vault_payload_key(&[8u8; 32], &hash));
    }

    /// Every seat derives the same from the record; pinned against a second
    /// implementation (Python `hmac`).
    #[test]
    fn the_keys_of_a_records_files_are_pinned() {
        let (salt, sha) = ([7u8; 32], [9u8; 32]);
        let r = ext_files_key(&salt);
        assert_eq!(hex::encode(r), "67be93a06e0798b17452ee07923a08cef10944c7659b71b5e1190441adca539d");
        assert_eq!(hex::encode(ext_file_key(&r, &sha)), "cbd215280fbb09ea0784726f560d06b17ce9c290c1ae56361066a551dd92bdc4");
        assert_eq!(hex::encode(ext_file_series(&r, &sha, 5)), "9b8bda362ecc61d6c80959a2051d1410");
        assert_ne!(ext_file_series(&r, &sha, 5), ext_file_series(&r, &[8u8; 32], 5));
        assert_ne!(ext_file_series(&r, &sha, 5), ext_file_series(&r, &sha, 6));
        assert_ne!(ext_file_key(&ext_files_key(&[6u8; 32]), &sha), ext_file_key(&r, &sha));
    }

    /// The folded vault base is a third family: never a payload's or the
    /// wiki base's id or key for the same hex (vault S5).
    #[test]
    fn a_vault_base_series_is_its_own_family() {
        let hash = "ab".repeat(32);
        let seed = [9u8; 32];
        assert_eq!(vault_base_series(&hash), vault_base_series(&hash));
        assert_ne!(vault_base_series(&hash), vault_base_series(&"cd".repeat(32)));
        assert_ne!(vault_base_series(&hash), vault_payload_series(&hash));
        assert_ne!(Some(vault_base_series(&hash)), wiki_base_series(&hash));
        assert_ne!(vault_base_key(&seed, &hash), vault_payload_key(&seed, &hash));
        assert_ne!(vault_base_key(&seed, &hash), wiki_base_key(&seed, &hash));
        assert_ne!(vault_base_key(&seed, &hash), vault_base_key(&[8u8; 32], &hash));
    }
}
