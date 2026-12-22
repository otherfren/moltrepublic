// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold ([`molt_core::chain::FINAL_HOLD_FEATURE`]): a seat never
//! replaces a block that is final here. On once the enabling block itself
//! is final, i.e. every seat showed it.

use super::*;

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
    #[cfg_attr(not(test), expect(dead_code, reason = "the fork rule reads it next"))]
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
}
