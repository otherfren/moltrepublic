// SPDX-License-Identifier: GPL-3.0-or-later

//! The rank at one height (`docs_archive/rejoin/rejoin_completion_plan.md` §C.4c,
//! `docs_archive/chain/merge_chain_design.md` §4.4): a cut with every roster
//! signature, then a `Restored`, then any other block; one class falls
//! through to the lower identity. Active from the height after the block
//! that enables [`molt_core::chain::RANK_FEATURE`].

use std::cmp::Ordering;

use super::*;

/// What the rank compares before the identity, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RankClass {
    Cut,
    Restored,
    Other,
}

/// A cut's state enables `key`: the founding set or a `set_features`.
pub(super) fn blob_enables(blob: &molt_core::CheckpointState, key: &str) -> bool {
    blob.founding_features.as_ref().is_some_and(|f| f.iter().any(|k| k == key))
        || blob
            .applied
            .iter()
            .filter(|(s, _)| *s == Surface::Organization)
            .any(|(_, list)| list.iter().any(|(_, p)| payload_sets_feature(p, key)))
}

/// H as a holder anchored at `anchor` on `blob` starts it. A cut state
/// that enables the key by a vote places H at the anchor: H lies at or
/// below it, and nothing below it is seen.
pub(crate) fn rank_seed(blob: &molt_core::CheckpointState, anchor: Option<u64>) -> Option<u64> {
    let key = molt_core::chain::RANK_FEATURE;
    if !blob_enables(blob, key) {
        return None;
    }
    if blob.founding_features.as_ref().is_some_and(|f| f.iter().any(|k| k == key)) {
        return Some(1);
    }
    debug_assert_ne!(anchor, Some(0), "a cut state beside a held genesis would rank from 0");
    anchor
}

/// H after `block` on a chain where it was `from`: the height after the
/// enabling block, 1 for a founding with the key.
pub(crate) fn rank_after(from: Option<u64>, block: &ChainBlock) -> Option<u64> {
    if from.is_some() {
        return from;
    }
    block_enables(block, molt_core::chain::RANK_FEATURE).then(|| block.height.saturating_add(1))
}

/// `block` enables `key`: a founding with it or a `set_features`.
pub(super) fn block_enables(block: &ChainBlock, key: &str) -> bool {
    match &block.change {
        ChainChange::Genesis { features, .. } => features.as_ref().is_some_and(|f| f.iter().any(|k| k == key)),
        change => sets_feature(change, key),
    }
}

impl State {
    /// The first height the rank applies at on this chain (`rank_seed`,
    /// then `rank_after` over the held blocks - the walk's fold).
    pub(crate) fn rank_from(&self) -> Option<u64> {
        let seed = self
            .chain
            .checkpoint_blob
            .as_ref()
            .and_then(|c| rank_seed(c, self.chain.blocks.first().map(|a| a.height)));
        self.chain.blocks.iter().fold(seed, rank_after)
    }

    /// The chain enabled the key (active or not yet).
    pub(crate) fn rank_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == molt_core::chain::RANK_FEATURE)
    }

    /// `block`'s class at its height on this chain's prefix. The head
    /// roster is the prefix roster: a `Restored` never moves an identity key.
    pub(crate) fn rank_class(&self, block: &ChainBlock) -> RankClass {
        match &block.change {
            ChainChange::Membership { op: MembershipOp::Restored, .. } => RankClass::Restored,
            change if CutKind::of(change).is_some() && self.signed_by_every_seat(block) => RankClass::Cut,
            _ => RankClass::Other,
        }
    }

    /// `block` is a cut that needs the signature of every seat and lacks
    /// one: the walk refuses it (`cuts_need_every_seat`).
    pub(super) fn cut_lacks_a_seat(&self, block: &ChainBlock) -> bool {
        let enabled = |key: &str| {
            self.chain.checkpoint_blob.as_ref().is_some_and(|c| blob_enables(c, key))
                || self.chain.blocks.iter().take_while(|b| b.height < block.height).any(|b| block_enables(b, key))
        };
        CutKind::of(&block.change).is_some()
            && !self.signed_by_every_seat(block)
            && [molt_core::chain::FINAL_HOLD_FEATURE, molt_core::chain::VAULT_ROTATION_FEATURE].into_iter().any(enabled)
    }

    fn signed_by_every_seat(&self, block: &ChainBlock) -> bool {
        self.chain.head.as_ref().is_some_and(|h| {
            block_signers(&self.republic_id(), &h.identities, block, h.block_v2_from)
                .is_ok_and(|s| s.len() >= h.identities.len())
        })
    }

    /// How `ours` ranks against `theirs` at `height` when the class
    /// decides (`Less` = ours wins); `None` below H or within one class.
    pub(crate) fn rank_decides(&self, height: u64, ours: &ChainBlock, theirs: &ChainBlock) -> Option<Ordering> {
        if !self.rank_from().is_some_and(|h| height >= h) {
            return None;
        }
        let ord = self.rank_class(ours).cmp(&self.rank_class(theirs));
        (ord != Ordering::Equal).then_some(ord)
    }

    /// This seat's anchor is a cut of a ranking chain and `theirs` is not:
    /// the anchor holds (R2); H lies at or below it.
    pub(crate) fn anchor_cut_holds(&self, theirs: &ChainBlock) -> bool {
        let key = molt_core::chain::RANK_FEATURE;
        self.chain.checkpoint_blob.as_ref().is_some_and(|c| blob_enables(c, key))
            && self.chain.blocks.first().is_some_and(|a| {
                a.height == theirs.height
                    && self.rank_class(a) == RankClass::Cut
                    && self.rank_class(theirs) != RankClass::Cut
            })
    }

    /// Why the key cannot be enabled now, `None` when it can: every seat
    /// announced the capability, `block-v2` is on, no cut or restore is open.
    pub(crate) fn rank_not_ready(&self) -> Option<String> {
        self.upgrade_not_ready(molt_core::chain::RANK_CAP)
    }

    pub(super) fn upgrade_not_ready(&self, cap: &str) -> Option<String> {
        if self.block_v2_from().is_none() {
            return Some("needs block-v2".to_string());
        }
        let cut_open = self.chain.proposal_changes.iter().any(|(id, c)| {
            CutKind::of(c).is_some() && self.proposals.get(id).map_or(true, |p| p.state == ProposalState::Proposed && !p.withdrawn)
        });
        if cut_open {
            return Some("a cut is open".to_string());
        }
        if self.restore_open() {
            return Some(super::RESTORE_OPEN.to_string());
        }
        #[cfg(test)]
        if let Some(all) = self.chain.rank_caps_override.filter(|_| cap == molt_core::chain::RANK_CAP) {
            return (!all).then(|| "a seat runs an older build".to_string());
        }
        let me = self.member();
        let (mut silent, mut older) = (Vec::new(), Vec::new());
        for m in self.roster().into_iter().filter(|m| *m != me) {
            match self.seat_announced(&m, cap) {
                None => silent.push(m),
                Some(false) => older.push(m),
                Some(true) => {}
            }
        }
        match (older.as_slice(), silent.as_slice()) {
            ([], []) => None,
            ([], [one]) => Some(format!("{one} has not announced")),
            ([], _) => Some(format!("{} have not announced", silent.join(", "))),
            ([one], _) => Some(format!("{one} runs an older build")),
            _ => Some(format!("{} run an older build", older.join(", "))),
        }
    }

    /// Only effective on an already enabled Vault.
    pub(crate) fn vault_rotation_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == molt_core::chain::VAULT_ROTATION_FEATURE)
    }

    pub(crate) fn vault_rotation_not_ready(&self) -> Option<String> {
        if !self.is_vault_republic() {
            return Some("needs an enabled vault".into());
        }
        if !crate::VAULT_ROTATION_READY {
            return Some("vault rotation unavailable".into());
        }
        if !self.vault_ctx().is_some_and(|ctx| crate::vault::rotation::proof_fits(&self.roster(), ctx.m)) {
            return Some("vault rotation proof exceeds relay budget".into());
        }
        self.upgrade_not_ready(molt_core::chain::VAULT_ROTATION_CAP)
    }

    /// Why this seat neither proposes nor signs `change` now: it enables
    /// the rank while a gate is shut.
    pub(crate) fn rank_enable_blocker(&self, change: &ChainChange) -> Option<String> {
        if !sets_feature(change, molt_core::chain::RANK_FEATURE) || self.rank_enabled() {
            return None;
        }
        self.rank_not_ready()
    }
}
