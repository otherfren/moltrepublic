// SPDX-License-Identifier: GPL-3.0-or-later

//! What other seats say they hold as final (`ChainRequest::held_final`):
//! enough of them raise F here, or bring this seat back to the branch they
//! name. A claim is unsigned and never fires an effect.

use molt_core::{HeightHash, MemberId};

use super::*;

/// What the claims say about a run of another branch.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Claimed {
    /// Nothing: the rule at one height decides.
    No,
    /// The run may still reach the claimed block: no decision yet.
    Wait,
    /// The run holds the claimed block, cut off above it: take it.
    Take(Vec<ChainBlock>),
}

/// A claim that names a block not held here.
struct Unheld {
    at: HeightHash,
    /// It counts by itself: the link's coordinator, or this seat's own.
    alone: bool,
}

impl State {
    /// How many other seats have to claim a block: with one hostile seat
    /// less than m, one of them is honest.
    fn claims_needed(&self) -> usize {
        self.threshold().min(self.roster().len().saturating_sub(1)).max(1)
    }

    fn enough<'a>(&self, claims: impl Iterator<Item = &'a Unheld>) -> bool {
        let mut seats = 0;
        for c in claims {
            seats += 1;
            if c.alone || seats >= self.claims_needed() {
                return true;
            }
        }
        false
    }

    /// The claim this seat's own requests carry while the hold is on.
    pub(super) fn held_final(&self) -> Option<HeightHash> {
        if !self.hold_on() {
            return None;
        }
        let height = self.final_height();
        let block = self.chain.blocks.iter().find(|b| b.height == height)?;
        Some(HeightHash { height, hash: self.block_id_of(block) })
    }

    /// `from`'s newest request (the caller checked it is) carries `claim`;
    /// one without a claim takes the older one back.
    pub(crate) fn note_final_claim(&mut self, from: &str, claim: Option<HeightHash>) {
        if from == self.member() || !self.roster().iter().any(|m| m == from) {
            return;
        }
        let Some(claim) = claim else {
            self.chain.final_claims.remove(from);
            return;
        };
        self.chain.final_claims.insert(from.to_string(), claim);
        self.record_final();
        self.end_coordinator_word();
        self.judge_stashed_run();
    }

    /// The highest held block enough other seats claim.
    fn claimed_by_seats(&self) -> Option<u64> {
        let claims = self.chain.final_claims.values();
        let mut held: Vec<u64> = claims.filter(|c| self.holds_block(c.height, &c.hash)).map(|c| c.height).collect();
        held.sort_unstable_by(|a, b| b.cmp(a));
        held.get(self.claims_needed() - 1).copied()
    }

    /// The highest held block the claims show as final.
    pub(super) fn claimed_final(&self) -> Option<u64> {
        let coordinator = self
            .coordinator(&[])
            .and_then(|m| self.chain.final_claims.get(&m))
            .filter(|c| self.holds_block(c.height, &c.hash))
            .map(|c| c.height);
        self.claimed_by_seats().max(coordinator)
    }

    /// The seat whose link restored this device, while its claim counts
    /// alone; `run` may hold the block that anchored its key.
    fn coordinator(&self, run: &[ChainBlock]) -> Option<MemberId> {
        let key = &self.delivery.link_coordinator;
        if key.is_empty() {
            return None;
        }
        let anchored = run.iter().rev().find_map(|b| match &b.change {
            ChainChange::Membership { member, nostr_pk: Some(pk), .. } if pk == key => Some(member.clone()),
            _ => None,
        });
        anchored.or_else(|| self.roster().into_iter().find(|m| self.working_nostr_pk(m) == *key))
    }

    /// The link's coordinator decided for a device without a past; once its
    /// own restore block is final by others, it counts like any seat.
    pub(super) fn end_coordinator_word(&mut self) {
        if self.delivery.link_coordinator.is_empty() {
            return;
        }
        let me = self.member();
        let Some(key) = self.device_nostr_pk() else {
            return;
        };
        let shown = self.reported_final().max(self.claimed_by_seats().unwrap_or(0));
        let own = self.chain.blocks.iter().rev().find(
            |b| matches!(&b.change, ChainChange::Membership { member, nostr_pk: Some(pk), .. } if *member == me && *pk == key),
        );
        // no such block but the key in place: a cut stands above it
        let ended = own.map_or_else(|| self.working_nostr_pk(&me) == key, |b| b.height <= shown);
        if ended {
            self.set_link_coordinator(String::new());
        }
    }

    /// Keep (and persist) whose claim counts alone; "" = nobody's.
    pub(crate) fn set_link_coordinator(&mut self, key: String) {
        if self.delivery.link_coordinator == key {
            return;
        }
        self.delivery.link_coordinator = key;
        self.delivery.link_coordinator_unsaved = self.active.is_some();
        self.save_link_coordinator_if_owed();
    }

    pub(crate) fn save_link_coordinator_if_owed(&mut self) {
        if !self.delivery.link_coordinator_unsaved || self.drop_seam.refuses_window_saves() {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let queued = active.handle.save_link_coordinator(self.delivery.link_coordinator.clone());
        self.delivery.link_coordinator_unsaved = !queued;
    }

    /// The claims at or above `from` that name no block held here. A final
    /// block of its own this seat lost to a crash is one of them.
    fn unheld_claims(&self, from: u64, run: &[ChainBlock]) -> Vec<Unheld> {
        let coordinator = self.coordinator(run);
        let mut out: Vec<Unheld> = self
            .chain
            .final_claims
            .iter()
            .filter(|(_, c)| c.height >= from && !self.holds_block(c.height, &c.hash))
            .map(|(seat, c)| Unheld { at: c.clone(), alone: coordinator.as_ref() == Some(seat) })
            .collect();
        let own = self.final_reached.borrow().clone().filter(|_| self.hold_from().is_some());
        if let Some((height, hash)) = own.filter(|(h, id)| *h >= from && !self.holds_block(*h, id)) {
            out.push(Unheld { at: HeightHash { height, hash }, alone: true });
        }
        out
    }

    /// Enough claims name another block at or above `height`.
    pub(super) fn claims_another(&self, height: u64) -> bool {
        self.enough(self.unheld_claims(height, &[]).iter())
    }

    /// Whether the claims take `run`, which leaves our chain at `f`. A
    /// final block here outranks every claim.
    pub(super) fn claimed_run(&self, f: u64, run: &[ChainBlock]) -> Claimed {
        let claims = self.unheld_claims(f, run);
        if claims.is_empty() || self.holds_final(f) || !self.enough(claims.iter()) {
            return Claimed::No;
        }
        let rid = self.republic_id();
        let mut v2 = self.block_v2_from().filter(|from| *from <= f);
        let mut ids: Vec<(u64, String)> = Vec::new();
        let mut out: Vec<ChainBlock> = Vec::new();
        let mut next = f;
        // what lies above our head waits in the catch-up buffer
        while let Some(b) = run.get(out.len()).or_else(|| self.chain.pending_blocks.get(&next)) {
            if ids.last().is_some_and(|(_, id)| *id != b.prev) {
                break;
            }
            ids.push((b.height, block_id(&rid, b, v2)));
            v2 = block_v2_after(v2, b);
            out.push(b.clone());
            next = next.saturating_add(1);
        }
        let inside = |c: &&Unheld| ids.iter().any(|(h, id)| *h == c.at.height && *id == c.at.hash);
        if self.enough(claims.iter().filter(inside)) {
            let top = claims.iter().filter(inside).map(|c| c.at.height).max().unwrap_or(f);
            out.retain(|b| b.height <= top);
            let key = molt_core::chain::FINAL_HOLD_FEATURE;
            let on = self.hold_from().is_some_and(|k| k < f) || out.iter().any(|b| rank::block_enables(b, key));
            return if on { Claimed::Take(out) } else { Claimed::No };
        }
        if self.enough(claims.iter().filter(|c| inside(c) || c.at.height >= next)) {
            return Claimed::Wait;
        }
        Claimed::No
    }
}
