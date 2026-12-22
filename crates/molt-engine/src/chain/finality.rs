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

/// The two readings of finality (`persistent_chain.md` §7.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Finality {
    /// `F` for status and listing: never below the reached `F`.
    pub(crate) f: u64,
    /// The seats holding `f` below the head, sorted.
    pub(crate) wait: Vec<MemberId>,
    /// Where an effect not fired yet may fire: the reports alone, the
    /// anchor while a fork is open.
    pub(crate) fire: u64,
    /// The seats holding `fire` below the head, sorted.
    pub(crate) fire_wait: Vec<MemberId>,
}

impl State {
    /// `F` for status and listing: what was once final here stays final.
    pub(crate) fn final_height(&self) -> u64 {
        self.finality().0
    }

    /// The seats whose report holds [`Self::final_height`] back, sorted.
    #[cfg(test)]
    pub(crate) fn final_wait(&self) -> Vec<MemberId> {
        self.finality().1
    }

    /// Where an effect not fired yet may fire: final by the reports, no
    /// fork open.
    pub(crate) fn fire_height(&self) -> u64 {
        self.finality_all().fire
    }

    /// The seats [`Self::fire_height`] waits for, sorted.
    pub(crate) fn fire_wait(&self) -> Vec<MemberId> {
        self.finality_all().fire_wait
    }

    /// Whether an effect of the block at `height` may fire.
    pub(crate) fn is_final(&self, height: u64) -> bool {
        height <= self.fire_height()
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

    /// `(F, the seats holding it back)` for status and listing.
    pub(crate) fn finality(&self) -> (u64, Vec<MemberId>) {
        let all = self.finality_all();
        (all.f, all.wait)
    }

    /// Both readings, computed once per effects pass (the memo).
    pub(crate) fn finality_all(&self) -> Finality {
        if let Some(memo) = self.finality_memo.borrow().as_ref() {
            return memo.clone();
        }
        #[cfg(test)]
        crate::effects::test_hooks::FINALITY_RUNS.with(|c| c.set(c.get() + 1));
        #[cfg(test)]
        self.count_stash_work();
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        let (shown, seats) = self.shown_by_all();
        let f = shown.max(self.ratchet_final(shown));
        let below = |at: u64| -> Vec<MemberId> {
            if at >= head {
                return Vec::new();
            }
            let mut w: Vec<MemberId> = seats.iter().filter(|(_, h)| *h <= at).map(|(s, _)| s.clone()).collect();
            w.sort();
            w
        };
        let fire_wait = below(shown);
        let fire = if self.effects_fork_open(&fire_wait) { anchor } else { shown };
        Finality { f, wait: below(f), fire, fire_wait }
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

    /// Raise the reached `F` as a report or a claim arrives, on a chain that
    /// enabled the hold: the next frame may mark its sender diverged, and a
    /// diverged seat shows nothing. A claim never moves [`Self::fire_height`].
    pub(crate) fn record_final(&self) {
        if self.hold_from().is_some() {
            self.ratchet_final(self.reported_final().max(self.claimed_final().unwrap_or(0)));
        }
    }

    /// What the reports alone show as final.
    pub(super) fn reported_final(&self) -> u64 {
        self.shown_by_all().0
    }

    /// Raise the reached `F` to `shown` and return it; a reached block no
    /// longer held counts as nothing.
    fn ratchet_final(&self, shown: u64) -> u64 {
        let stored = self.final_reached.borrow().clone();
        let held = match &stored {
            Some((h, id)) if self.holds_block(*h, id) => *h,
            Some((h, _)) if shown < *h => return self.final_below_lost(shown),
            _ => 0,
        };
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

    /// `F` while the reached block is lost: the highest held block shown as
    /// final since, `shown` or an earlier one.
    fn final_below_lost(&self, shown: u64) -> u64 {
        let before = self.final_below.borrow().clone().filter(|(h, id)| self.holds_block(*h, id));
        if let Some((h, _)) = before.filter(|(h, _)| *h >= shown) {
            return h;
        }
        let block = self.chain.blocks.iter().find(|b| b.height == shown);
        *self.final_below.borrow_mut() = block.map(|b| (b.height, self.block_id_of(b)));
        shown
    }

    /// Nobody holds the reached block any more: what was shown as final
    /// below it takes its place.
    pub(super) fn lower_final_reached(&self) {
        let below = self.final_below.borrow().clone().filter(|(h, id)| self.holds_block(*h, id));
        self.store_final_reached(below);
    }

    fn store_final_reached(&self, reached: Option<(u64, String)>) {
        if *self.final_reached.borrow() == reached {
            return;
        }
        // before the stored one is loaded, a write would overwrite it
        self.final_unsaved.set(self.active.is_some() && self.final_loaded.get());
        *self.final_reached.borrow_mut() = reached;
        self.final_below.borrow_mut().take();
        self.save_final_if_owed();
    }

    /// Hand `R` to the writer unless it took it already: never before the
    /// block it names is on disk.
    pub(crate) fn save_final_if_owed(&self) {
        if !self.final_unsaved.get() || self.chain.unsaved || self.drop_seam.refuses_window_saves() {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let (h, id) = self.final_reached.borrow().clone().unwrap_or_default();
        self.final_unsaved.set(!active.handle.save_final_reached(h, id));
    }

    /// The reached `F` a reopen keeps; a new workspace loads the default.
    pub(crate) fn load_final_reached(&self, ts: &molt_core::TransportState) {
        let reached = (ts.final_reached > 0 && !ts.final_reached_id.is_empty())
            .then(|| (ts.final_reached, ts.final_reached_id.clone()));
        *self.final_reached.borrow_mut() = reached;
        self.final_below.borrow_mut().take();
        self.final_loaded.set(true);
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
        // a reached block a crash lost is no displaced one once it is back
        let regained = |h: u64, id: &str| self.hold_from().is_some() && self.holds_block(h, id);
        if let Some((height, hash)) = reached.filter(|(h, id)| *h >= fork && !regained(*h, id)) {
            // refused only because F stood there
            self.chain.final_refused = Default::default();
            // the effect gate's premise broke: a block at or below F displaced
            if self.hold_from().is_some_and(|k| k <= height) {
                tracing::error!(final_height = height, fork, "final=displaced");
            } else {
                tracing::warn!(final_height = height, fork, "final=displaced");
            }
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
