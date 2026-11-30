// SPDX-License-Identifier: GPL-3.0-or-later

//! The final height `F` (`docs_archive/chain/effect_gate_plan.md` §2): the anchor
//! cut, or the lowest of my own head and the height every other roster
//! seat last showed on this branch, whichever is higher.

use std::collections::BTreeMap;

use molt_core::{ChainChange, HeightHash, MemberId};

use crate::State;

/// Where an applied decision stands on this seat's chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppliedAt {
    /// In a held block at this height.
    Held(u64),
    /// Consumed below the anchor cut: final, its block pruned.
    BelowAnchor,
    /// Not applied on this branch (never, or displaced).
    Absent,
}

impl State {
    /// `F`: no honest seat can displace a block at or below it here.
    pub(crate) fn final_height(&self) -> u64 {
        self.finality().0
    }

    /// The seats whose report holds [`Self::final_height`] back, sorted.
    pub(crate) fn final_wait(&self) -> Vec<MemberId> {
        self.finality().1
    }

    /// Whether the block at `height` is final.
    pub(crate) fn is_final(&self, height: u64) -> bool {
        height <= self.final_height()
    }

    /// Where proposal `proposal_id`'s decision stands.
    pub(crate) fn applied_at(&self, proposal_id: u64) -> AppliedAt {
        let held = self.chain.blocks.iter().rev().find(|b| {
            matches!(&b.change, ChainChange::Applied { proposal_id: id, .. } if *id == proposal_id)
        });
        if let Some(b) = held {
            return AppliedAt::Held(b.height);
        }
        if self.chain.checkpoint_blob.as_ref().is_some_and(|s| s.consumed_ids.contains(&proposal_id)) {
            return AppliedAt::BelowAnchor;
        }
        AppliedAt::Absent
    }

    /// `(F, the seats holding it back)`: the reports' `F`, never below
    /// the `F` this seat reached on this branch (§7.5).
    pub(crate) fn finality(&self) -> (u64, Vec<MemberId>) {
        if let Some(memo) = self.finality_memo.borrow().as_ref() {
            return memo.clone();
        }
        #[cfg(test)]
        crate::effects::test_hooks::FINALITY_RUNS.with(|c| c.set(c.get() + 1));
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let (shown, seats) = self.shown_by_all();
        let f = shown.max(self.ratchet_final(shown));
        if f >= head {
            return (f, Vec::new());
        }
        let mut wait: Vec<MemberId> = seats.into_iter().filter(|(_, h)| *h <= f).map(|(s, _)| s).collect();
        wait.sort();
        (f, wait)
    }

    /// The height every seat showed on this branch now (the reports alone)
    /// and each other seat's on-branch height.
    fn shown_by_all(&self) -> (u64, Vec<(MemberId, u64)>) {
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let me = self.member();
        let seats: Vec<(MemberId, u64)> = self
            .roster()
            .into_iter()
            .filter(|seat| *seat != me)
            .map(|seat| {
                let shown = self.on_branch_height(&seat).unwrap_or(anchor);
                (seat, shown)
            })
            .collect();
        (seats.iter().map(|(_, h)| *h).fold(head, u64::min).max(anchor), seats)
    }

    /// Whether every other seat shows `height` now: a cut needs their
    /// signatures, a reached `F` does not stand in for them.
    pub(crate) fn shown_by_all_at(&self, height: u64) -> bool {
        self.shown_by_all().0 >= height
    }

    /// Raise the reached `F` to `shown` and return it; a reached block no
    /// longer held counts as nothing.
    fn ratchet_final(&self, shown: u64) -> u64 {
        let stored = self.final_reached.borrow().clone();
        let held = stored.as_ref().filter(|(h, id)| self.holds_block(*h, id)).map_or(0, |(h, _)| *h);
        // one not held waits for its cap on the replace, never overwritten lower
        if stored.is_some_and(|(h, _)| h >= shown) {
            return held;
        }
        let Some(id) = self.chain.blocks.iter().find(|b| b.height == shown).map(|b| self.block_id_of(b)) else {
            return held;
        };
        self.store_final_reached(Some((shown, id)));
        shown
    }

    fn store_final_reached(&self, reached: Option<(u64, String)>) {
        if *self.final_reached.borrow() == reached {
            return;
        }
        if let Some(active) = self.active.as_ref() {
            let (h, id) = reached.clone().unwrap_or_default();
            active.handle.save_final_reached(h, id);
        }
        *self.final_reached.borrow_mut() = reached;
    }

    /// The reached `F` a reopen keeps.
    pub(crate) fn load_final_reached(&self, ts: &molt_core::TransportState) {
        let reached = (ts.final_reached > 0 && !ts.final_reached_id.is_empty())
            .then(|| (ts.final_reached, ts.final_reached_id.clone()));
        *self.final_reached.borrow_mut() = reached;
    }

    /// The height `seat` last showed on this branch: nothing when diverged
    /// or its block is no longer held (a foreign sample caps it on arrival).
    pub(crate) fn on_branch_height(&self, seat: &str) -> Option<u64> {
        if self.chain.diverged.contains_key(seat) {
            return None;
        }
        let (_, height, hash, _) = self.chain.peer_on_branch.get(seat)?;
        self.holds_block(*height, hash).then_some(*height)
    }

    /// Every held block's identity, taken before the chain is replaced;
    /// `None` when no report could need a cap.
    pub(crate) fn branch_ids(&self) -> Option<BTreeMap<u64, String>> {
        if self.chain.peer_on_branch.is_empty() && self.final_reached.borrow().is_none() {
            return None;
        }
        Some(self.chain.blocks.iter().map(|b| (b.height, self.block_id_of(b))).collect())
    }

    /// After the chain was replaced: reports on a displaced block fall to
    /// the shared prefix below the first height that changed.
    pub(crate) fn cap_reports_after_replace(&mut self, old: &BTreeMap<u64, String>) {
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        let new: BTreeMap<u64, String> = self.chain.blocks.iter().map(|b| (b.height, self.block_id_of(b))).collect();
        let changed = old.iter().filter(|(h, _)| **h >= anchor).find(|(h, id)| new.get(h) != Some(id));
        if let Some((f, _)) = changed {
            self.cap_reports_from(*f, old);
        }
    }

    /// Reports at or above `fork` on the replaced chain `old` fall to the
    /// held block at `fork - 1`; the rest named no held block and go.
    pub(crate) fn cap_reports_from(&mut self, fork: u64, old: &BTreeMap<u64, String>) {
        let below = fork.checked_sub(1).and_then(|h| self.chain.blocks.iter().find(|b| b.height == h));
        let below = below.map(|b| (b.height, self.block_id_of(b)));
        let reached = self.final_reached.borrow().clone();
        if let Some((height, hash)) = reached.filter(|(h, _)| *h >= fork) {
            // the effect gate's premise broke: a block at or below F displaced
            tracing::warn!(final_height = height, fork, "final=displaced");
            let capped = below.clone().filter(|_| old.get(&height) == Some(&hash));
            self.store_final_reached(capped);
        }
        self.chain.peer_on_branch.retain(|_, (_, height, hash, _)| {
            if *height < fork {
                return true;
            }
            if old.get(height) != Some(hash) {
                return false;
            }
            match &below {
                Some((h, id)) => {
                    (*height, *hash) = (*h, id.clone());
                    true
                }
                None => false,
            }
        });
    }

    /// A fresh catch-up request: a sample above the anchor naming a block
    /// not held here caps `from`'s report, if at or above it, at the
    /// highest held sample below it (a sample above my head never caps:
    /// a report is never above my head). Returns whether one was unheld.
    pub(crate) fn cap_report_by_samples(&mut self, from: &str, seq: u64, known: &[HeightHash]) -> bool {
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        let foreign = known
            .iter()
            .filter(|k| k.height > anchor && !self.holds_block(k.height, &k.hash))
            .map(|k| k.height)
            .min();
        let Some(g) = foreign else {
            return false;
        };
        if self.chain.peer_on_branch.get(from).is_some_and(|(_, h, _, _)| *h >= g) {
            let best = known
                .iter()
                .filter(|k| k.height < g && self.holds_block(k.height, &k.hash))
                .max_by_key(|k| k.height);
            match best {
                Some(k) => {
                    let (at, t) = self.chain.peer_on_branch.get(from).map_or((seq, 0), |(s, _, _, t)| (seq.max(*s), *t));
                    self.chain.peer_on_branch.insert(from.to_string(), (at, k.height, k.hash.clone(), t));
                }
                None => {
                    self.chain.peer_on_branch.remove(from);
                }
            }
        }
        let floor = self.chain.peer_on_branch_floor.entry(from.to_string()).or_insert(seq);
        *floor = (*floor).max(seq);
        true
    }
}
