// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold ([`molt_core::chain::FINAL_HOLD_FEATURE`]): a seat never
//! replaces a block that is final here. On once the enabling block itself
//! is final, i.e. every seat showed it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_core::MemberId;

use super::sync::short_hash;
use super::*;

/// Ids remembered before the oldest is shed, two for each block.
const REFUSED_KEPT: usize = 8192;

/// The ids of blocks that rival a final one, each with m valid
/// signatures: what builds on them is refused without a question back.
/// Runtime only.
#[derive(Default)]
pub(crate) struct FinalRefused {
    ids: BTreeSet<String>,
    order: VecDeque<String>,
    /// Who was told our heads over which height: a block below `block-v2`
    /// has any number of ids.
    told: BTreeSet<(MemberId, u64)>,
}

impl FinalRefused {
    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// This seat took the branch after all.
    pub(super) fn forget(&mut self, id: &str) {
        if self.ids.remove(id) {
            self.order.retain(|o| o != id);
        }
    }

    /// Whether `id` is new.
    fn insert(&mut self, id: String) -> bool {
        if !self.ids.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > REFUSED_KEPT {
            if let Some(old) = self.order.pop_front() {
                self.ids.remove(&old);
            }
        }
        true
    }
}

impl State {
    /// The height of the block that enables the hold on this chain: 0 for
    /// a founding with it, the anchor for a cut state that names it.
    pub(crate) fn hold_from(&self) -> Option<u64> {
        let key = molt_core::chain::FINAL_HOLD_FEATURE;
        if self.chain.checkpoint_blob.as_ref().is_some_and(|c| rank::blob_enables(c, key)) {
            return self.chain.blocks.first().map(|a| a.height);
        }
        self.chain.blocks.iter().find(|b| rank::block_enables(b, key)).map(|b| b.height)
    }

    /// The hold protects every block at or below the final height.
    pub(crate) fn hold_on(&self) -> bool {
        self.hold_from().is_some_and(|k| self.final_height() >= k)
    }

    /// The chain enabled the key (on or not yet).
    pub(crate) fn hold_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == molt_core::chain::FINAL_HOLD_FEATURE)
    }

    /// Why the key cannot be enabled now; the rank's gates.
    pub(crate) fn hold_not_ready(&self) -> Option<String> {
        self.upgrade_not_ready(molt_core::chain::FINAL_HOLD_CAP)
    }

    /// Why this seat does not sign `change` now: it enables the hold while
    /// a gate is shut.
    pub(crate) fn hold_enable_blocker(&self, change: &ChainChange) -> Option<String> {
        if !sets_feature(change, molt_core::chain::FINAL_HOLD_FEATURE) || self.hold_enabled() {
            return None;
        }
        self.hold_not_ready()
    }

    /// Whether the served cut state `blob` leaves out what is final here: a
    /// decision, or the hold itself.
    pub(super) fn cut_lacks_final(&self, blob: &molt_core::CheckpointState) -> bool {
        if !self.hold_on() {
            return false;
        }
        if !rank::blob_enables(blob, molt_core::chain::FINAL_HOLD_FEATURE) {
            return true;
        }
        let consumed: BTreeSet<u64> = blob.consumed_ids.iter().copied().collect();
        let mut below = self.chain.checkpoint_blob.iter().flat_map(|own| own.consumed_ids.iter());
        if below.any(|id| !consumed.contains(id)) {
            return true;
        }
        let listed: BTreeMap<u64, (Surface, &serde_json::Value)> =
            blob.applied.iter().flat_map(|(s, list)| list.iter().map(|(id, p)| (*id, (*s, p)))).collect();
        let f = self.final_height();
        self.chain.blocks.iter().take_while(|b| b.height <= f).any(|b| match &b.change {
            ChainChange::Applied { proposal_id, surface, payload } => {
                let same = consumed.contains(proposal_id)
                    && listed.get(proposal_id).map_or(true, |(s, p)| s == surface && *p == payload);
                !same
            }
            _ => false,
        })
    }

    /// Whether the held block at `height` stays whatever the wire brings.
    pub(super) fn holds_final(&self, height: u64) -> bool {
        self.hold_on() && height <= self.final_height()
    }

    /// Whether `peer` parted from this branch at or below the final
    /// height: no exchange heals that, it comes back only by itself.
    pub(super) fn parted_below_final(&self, peer: &str) -> bool {
        self.chain.diverged.get(peer).is_some_and(|d| self.holds_final(d.since_height))
    }

    /// Refuse `block`, a rival of the final block at its height; `since` is
    /// the lowest height `from` is known to differ at.
    pub(super) fn refuse_final(&mut self, from: &str, seq: Option<u64>, block: &ChainBlock, since: u64) {
        let hash = self.note_refused(from, block, "final");
        tracing::warn!(rule = "final", %from, height = block.height, final_height = self.final_height(), %hash, "fork=refused");
        self.remember_refused(block);
        self.mark_parted(from, seq, block, since);
    }

    /// `block` was refused as a rival of a final one before, or builds on
    /// one that was: nothing is kept, counted or asked for.
    pub(super) fn rivals_final(&mut self, from: &str, seq: Option<u64>, block: &ChainBlock) -> bool {
        let refused = &self.chain.final_refused;
        if refused.ids.is_empty() || !(refused.contains(&block.prev) || refused.contains(&self.block_id_of(block))) {
            return false;
        }
        let hash = self.block_id_of(block);
        tracing::debug!(rule = "final", %from, height = block.height, hash = short_hash(&hash), "fork=refused_again");
        self.remember_refused(block);
        self.mark_parted(from, seq, block, block.height.min(self.final_height()));
        true
    }

    /// Mark `from` as parted at `since` and state our heads to it, once per
    /// height; a request it answers with is served as ever.
    fn mark_parted(&mut self, from: &str, seq: Option<u64>, block: &ChainBlock, since: u64) {
        if from.is_empty() || self.left_that_branch(from, seq, block.height) {
            return;
        }
        let before = self.chain.diverged.get(from).map(|d| d.since_height);
        let known = before.is_some_and(|at| at <= since);
        if !known {
            self.note_divergence(from, since, block);
        }
        if before.is_none() || !self.chain.final_kept.contains_key(from) {
            self.note_final_kept(from, block.height);
        }
        if known {
            return;
        }
        if self.chain.final_refused.told.insert((from.to_string(), block.height)) {
            self.send_head_statement();
        }
    }

    /// Tell the operator once that our final block at `height` stays although
    /// `from` is on another branch.
    fn note_final_kept(&mut self, from: &str, height: u64) {
        let height = height.min(self.final_height());
        let ours = self.chain.blocks.iter().find(|b| b.height == height).map(|b| self.block_id_of(b));
        let hash = short_hash(&ours.unwrap_or_default()).to_string();
        let kept = molt_core::FinalKept { peer: from.to_string(), height, hash, at: self.presence_now() };
        self.chain.final_kept.insert(from.to_string(), kept);
        self.session.notice = format!("final-kept:{from}:{height}");
        self.emit_session(crate::SessionScope::Full);
    }

    /// The lowest final block kept against a seat still on another branch.
    pub(super) fn final_kept(&self) -> Option<molt_core::FinalKept> {
        let parted = self.chain.final_kept.values().filter(|k| self.parted_below_final(&k.peer));
        parted.min_by_key(|k| k.height).cloned()
    }

    /// The claims took `run`: what this seat once refused of it is its own now.
    pub(super) fn forget_refused(&mut self, run: &[ChainBlock]) {
        let rid = self.republic_id();
        for b in run {
            for v2 in [Some(0), None] {
                self.chain.final_refused.forget(&block_id(&rid, b, v2));
            }
            self.chain.final_refused.told.retain(|(_, h)| *h != b.height);
        }
    }

    /// Remember `block` under both identities - its branch may run another
    /// layout - and drop what is held of it or builds on it.
    fn remember_refused(&mut self, block: &ChainBlock) {
        let rid = self.republic_id();
        let refused = &mut self.chain.final_refused;
        let ids = |b: &ChainBlock| [Some(0), None].map(|v2| block_id(&rid, b, v2));
        // `|`: both go in
        if !ids(block).into_iter().fold(false, |new, id| refused.insert(id) | new) {
            return;
        }
        self.chain.fork_spares.sort_by_key(|b| b.height);
        self.chain.fork_spares.retain(|b| {
            let gone = refused.contains(&b.prev) || b == block;
            if gone {
                for id in ids(b) {
                    refused.insert(id);
                }
            }
            !gone
        });
        let mut branch_of = |held: &mut BTreeMap<u64, ChainBlock>| {
            let before = held.len();
            // ascending, so a run falls from its lowest block up
            held.retain(|_, b| {
                let gone = refused.contains(&b.prev) || b == block;
                if gone {
                    for id in ids(b) {
                        refused.insert(id);
                    }
                }
                !gone
            });
            before != held.len()
        };
        branch_of(&mut self.chain.fork_candidates);
        if branch_of(&mut self.chain.pending_blocks) {
            let held = &self.chain.pending_blocks;
            self.chain.pending_from.retain(|h, _| held.contains_key(h));
            // the gap below it was only asked for because of it
            if held.is_empty() {
                self.chain.catchup_from = None;
            }
        }
    }
}
