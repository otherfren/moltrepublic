// SPDX-License-Identifier: GPL-3.0-or-later

//! The final height `F` (`docs/chain/effect_gate_plan.md` §2): the anchor
//! cut, or the lowest height every other roster seat last showed on this
//! branch, whichever is higher.

use molt_core::{ChainChange, MemberId};

use crate::State;

impl State {
    /// `F`: no block at or below it can be displaced here.
    pub(crate) fn final_height(&self) -> u64 {
        self.finality().0
    }

    /// The seats whose report holds [`Self::final_height`] back, sorted.
    pub(crate) fn final_wait(&self) -> Vec<MemberId> {
        self.finality().1
    }

    /// Whether the block at `height` is final.
    #[cfg_attr(not(test), expect(dead_code, reason = "the effect gate lanes G2-G5 call it"))]
    pub(crate) fn is_final(&self, height: u64) -> bool {
        height <= self.final_height()
    }

    /// The height of the newest held block whose change matches; `None`
    /// when no held block does (never applied, displaced, or below the
    /// anchor).
    #[cfg_attr(not(test), expect(dead_code, reason = "the effect gate lanes G2-G5 call it"))]
    pub(crate) fn block_height_where(&self, matches: impl Fn(&ChainChange) -> bool) -> Option<u64> {
        self.chain.blocks.iter().rev().find(|b| matches(&b.change)).map(|b| b.height)
    }

    fn finality(&self) -> (u64, Vec<MemberId>) {
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let me = self.member();
        let mut seats: Vec<(MemberId, u64)> = self
            .roster()
            .into_iter()
            .filter(|seat| *seat != me)
            .map(|seat| {
                let shown = self.on_branch_height(&seat).unwrap_or(anchor);
                (seat, shown)
            })
            .collect();
        let f = seats.iter().map(|(_, h)| *h).fold(head, u64::min).max(anchor);
        if f >= head {
            return (f, Vec::new());
        }
        seats.retain(|(_, h)| *h <= f);
        let mut wait: Vec<MemberId> = seats.into_iter().map(|(s, _)| s).collect();
        wait.sort();
        wait.dedup();
        (f, wait)
    }

    /// The height `seat` last showed on this branch; a seat seen on
    /// another branch since, or whose report names a block no longer held,
    /// shows nothing.
    fn on_branch_height(&self, seat: &str) -> Option<u64> {
        if self.chain.diverged.contains_key(seat) {
            return None;
        }
        let (_, height, hash) = self.chain.peer_on_branch.get(seat)?;
        self.holds_block(*height, hash).then_some(*height)
    }
}
