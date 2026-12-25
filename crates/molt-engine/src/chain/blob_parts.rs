// SPDX-License-Identifier: GPL-3.0-or-later

//! S3 (`docs_archive/chain/chain_divergence_plan.md`): a checkpoint blob too large
//! for one frame travels as [`WorkspaceEvent::CheckpointServedPart`]s and is
//! reassembled, hash-checked, then handled like a `CheckpointServed`.

use std::collections::BTreeMap;

use base64::Engine as _;
use molt_core::{CheckpointState, WorkspaceEvent};

/// The most parts one blob may have (a blob past this is not served).
pub(crate) const MAX_BLOB_PARTS: u32 = 128;

/// The most one served blob event may serialize to, whatever the frame
/// allows: small frames get through slow Tor circuits and strict relays.
pub(crate) const MAX_SERVED_EVENT: usize = 48 * 1024;

/// Room for the event fields around a part's data.
const PART_RESERVE: usize = 512;

/// The most bytes of data one part carries within `cap`: base64 grows them
/// by 4/3.
fn chunk_of(cap: usize) -> usize {
    cap.min(MAX_SERVED_EVENT).saturating_sub(PART_RESERVE).saturating_mul(3) / 4
}

/// Whether [`blob_events`] can carry `blob` within `cap`.
pub(crate) fn fits(blob: &CheckpointState, cap: usize) -> bool {
    let most = chunk_of(cap).saturating_mul(usize::try_from(MAX_BLOB_PARTS).unwrap_or(usize::MAX));
    serde_json::to_vec(blob).is_ok_and(|b| b.len() <= most)
}

/// The events that carry `blob` within `cap` bytes per event: one
/// `CheckpointServed` when it fits, else its parts. `None` = too large even
/// in parts.
pub(crate) fn blob_events(blob: &CheckpointState, cap: usize) -> Option<Vec<WorkspaceEvent>> {
    let cap = cap.min(MAX_SERVED_EVENT);
    let whole = WorkspaceEvent::CheckpointServed { blob: blob.clone() };
    let whole_len = serde_json::to_vec(&whole).map_or(usize::MAX, |b| b.len());
    if whole_len <= cap {
        return Some(vec![whole]);
    }
    let bytes = serde_json::to_vec(blob).ok()?;
    let chunk = chunk_of(cap);
    if chunk == 0 {
        return None;
    }
    let total = u32::try_from(bytes.len().div_ceil(chunk)).ok()?;
    if total > MAX_BLOB_PARTS {
        tracing::warn!(bytes = bytes.len(), parts = total, max = MAX_BLOB_PARTS, "checkpoint_blob=too_large");
        return None;
    }
    let blob_hash = molt_storage::content_hash(&bytes);
    Some(
        bytes
            .chunks(chunk)
            .zip(0u32..)
            .map(|(data, index)| WorkspaceEvent::CheckpointServedPart {
                blob_hash: blob_hash.clone(),
                index,
                total,
                data: base64::engine::general_purpose::STANDARD.encode(data),
            })
            .collect(),
    )
}

/// How many blobs of one sender are reassembled side by side (parts of an
/// older cut may arrive late).
const MAX_PER_SENDER: usize = 2;

/// One blob being reassembled.
#[derive(Debug)]
struct Slot {
    from: String,
    hash: String,
    total: u32,
    parts: BTreeMap<u32, Vec<u8>>,
}

/// The blobs being reassembled, by sender and hash; a sender's oldest goes
/// when it starts one too many. The caller names authenticated senders.
#[derive(Debug, Default)]
pub(crate) struct BlobAssembly {
    slots: Vec<Slot>,
}

impl BlobAssembly {
    /// Take one part; the whole blob once the last part makes it complete
    /// and its bytes match `blob_hash`.
    pub(crate) fn accept(
        &mut self,
        from: &str,
        blob_hash: &str,
        index: u32,
        total: u32,
        data: &str,
    ) -> Option<CheckpointState> {
        if total == 0 || total > MAX_BLOB_PARTS || index >= total {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        let held = |s: &Slot| s.from == from && s.hash == blob_hash && s.total == total;
        let slot = match self.slots.iter().position(held) {
            Some(i) => i,
            None => {
                if self.slots.iter().filter(|s| s.from == from).count() >= MAX_PER_SENDER {
                    if let Some(oldest) = self.slots.iter().position(|s| s.from == from) {
                        self.slots.remove(oldest);
                    }
                }
                let (from, hash) = (from.to_string(), blob_hash.to_string());
                self.slots.push(Slot { from, hash, total, parts: BTreeMap::new() });
                self.slots.len() - 1
            }
        };
        self.slots[slot].parts.insert(index, bytes);
        if self.slots[slot].parts.len() < usize::try_from(total).unwrap_or(usize::MAX) {
            return None;
        }
        let Slot { hash, parts, .. } = self.slots.remove(slot);
        let whole: Vec<u8> = parts.into_values().flatten().collect();
        if molt_storage::content_hash(&whole) != hash {
            tracing::warn!(blob_hash, "checkpoint_blob=hash_mismatch");
            return None;
        }
        serde_json::from_slice(&whole).ok()
    }
}
