// SPDX-License-Identifier: GPL-3.0-or-later

//! The activation gate of block identity v2 (`block_identity_plan.md` §4):
//! a `set_features` vote naming [`molt_core::chain::BLOCK_V2_FEATURE`] is
//! proposed and signed only once every seat announced
//! [`molt_core::chain::BLOCK_V2_CAP`].

use super::*;

/// Why an enabling vote waits: the open card's device may run an older build.
pub(crate) const RESTORE_OPEN: &str = "a restore is open";

/// Why a device on a build without the v2 identity is not let in.
pub(crate) fn older_device(member: &str) -> String {
    format!("{member}'s device runs an older build")
}

impl State {
    /// The seats whose last word on their build lacks what the DAO switched
    /// on. One never heard is not named.
    pub(crate) fn seats_too_old(&self) -> Vec<molt_core::MemberId> {
        let me = self.member();
        let old = |m: &molt_core::MemberId| self.build_too_old(|cap| self.seat_announced(m, cap) != Some(false));
        self.roster().into_iter().filter(|m| *m != me && old(m)).collect()
    }

    /// Whether a build with only these capabilities cannot follow this chain.
    pub(crate) fn build_too_old(&self, has: impl Fn(&str) -> bool) -> bool {
        use molt_core::chain::{BLOCK_V2_CAP, CONSULATE_BOTS_CAP, CONSULATE_CAP, FINAL_HOLD_CAP, RANK_CAP, VAULT_ROTATION_CAP};
        (self.block_v2_from().is_some() && !has(BLOCK_V2_CAP))
            || (self.rank_enabled() && !has(RANK_CAP))
            || (self.hold_enabled() && !has(FINAL_HOLD_CAP))
            || (self.vault_rotation_enabled() && !has(VAULT_ROTATION_CAP))
            || (self.consulate_enabled() && !has(CONSULATE_CAP))
            || (self.diplomacy_enabled() && !has(molt_core::diplomacy::DIPLOMACY_CAP))
            || (self.bots_enabled() && !has(CONSULATE_BOTS_CAP))
    }

    /// A `Restored` card is open: its device's build is known only to the
    /// coordinator until the seal. A change with no card record holds
    /// nothing: nobody could see or decline it.
    pub(crate) fn restore_open(&self) -> bool {
        self.chain.proposal_changes.iter().any(|(id, c)| {
            matches!(c, ChainChange::Membership { op: MembershipOp::Restored, .. })
                && self.proposals.get(id).is_some_and(|p| p.state == ProposalState::Proposed && !p.withdrawn)
        })
    }

    /// The first seat that keeps `block-v2` off, and why; `None` when every
    /// other seat announced the capability.
    pub(crate) fn block_v2_not_capable(&self) -> Option<String> {
        if self.restore_open() {
            return Some(RESTORE_OPEN.to_string());
        }
        #[cfg(test)]
        if let Some(all) = self.chain.block_v2_caps_override {
            return (!all).then(|| "a seat runs an older build".to_string());
        }
        let me = self.member();
        let cap = molt_core::chain::BLOCK_V2_CAP;
        self.roster().into_iter().filter(|m| *m != me).find_map(|m| match self.seat_announced(&m, cap) {
            None => Some(format!("{m} has not announced")),
            Some(false) => Some(format!("{m} runs an older build")),
            Some(true) => None,
        })
    }

    /// Why this seat neither proposes nor signs `change` now: it enables
    /// `block-v2` while a seat cannot follow.
    pub(crate) fn block_v2_enable_blocker(&self, change: &ChainChange) -> Option<String> {
        let key = molt_core::chain::BLOCK_V2_FEATURE;
        if !sets_feature(change, key) || self.block_v2_from().is_some() {
            return None;
        }
        self.block_v2_not_capable()
    }

    /// `status.chain_sync`: the activation, and what holds it back.
    pub(crate) fn block_v2_status(&self) -> (u64, String) {
        match self.block_v2_from() {
            // the height only while the block that enabled it is held: a
            // pruned holder knows the format is on, not since when
            Some(h) => {
                let held = self.chain.blocks.iter().any(|b| block_v2_after(None, b) == Some(h));
                (if held { h } else { 0 }, String::new())
            }
            None if self.is_chain_governed() => (0, self.block_v2_not_capable().unwrap_or_default()),
            None => (0, String::new()),
        }
    }
}
