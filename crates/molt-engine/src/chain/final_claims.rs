// SPDX-License-Identifier: GPL-3.0-or-later

//! What other seats say they hold as final (`ChainRequest::held_final`):
//! enough of them raise F here, or bring this seat back to the branch they
//! name. A claim is unsigned and never fires an effect.

use std::collections::BTreeMap;

use molt_core::{HeightHash, MemberId};

use super::sync::short_hash;
use super::*;

/// What the claims read of one stashed block, computed at most once.
type Ids = std::cell::OnceCell<[String; 2]>;

/// Displaced blocks kept beside the fork candidates.
const FORK_SPARES_MAX: usize = 256;

/// What the claims say about the stashed blocks of another branch.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Claimed {
    /// Nothing: the rule at one height decides.
    No,
    /// The path to a claimed block has a gap: no decision yet.
    Wait,
    /// The run from the fork up to the claimed block: take it.
    Take(Vec<ChainBlock>),
}

/// Another seat's claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalClaim {
    pub(crate) at: HeightHash,
    /// It rests on the word of the seat whose link restored the claimant.
    by_link: bool,
}

/// The fork candidates that link into our chain at `f`, with what the
/// catch-up buffer holds above them.
pub(super) struct Run {
    pub(super) f: u64,
    pub(super) blocks: Vec<ChainBlock>,
    ids: Vec<String>,
    /// The leading blocks the rule at one height decides on.
    pub(super) stashed: usize,
}

/// Every block held beside our chain, by height, each hashed once.
struct Stash<'a> {
    at: BTreeMap<u64, Vec<(&'a ChainBlock, Ids)>>,
}

/// The blocks from a claimed one down to the fork, or to the first gap.
struct Path<'a> {
    /// The attestations held of each block, never none, and its identity.
    blocks: Vec<(Vec<&'a ChainBlock>, String)>,
    whole: bool,
}

impl<'a> Path<'a> {
    fn blocks(&self) -> impl Iterator<Item = &'a ChainBlock> + '_ {
        self.blocks.iter().map(|(same, _)| same[0])
    }

    fn holds(&self, at: &HeightHash) -> bool {
        self.blocks.iter().any(|(same, id)| same[0].height == at.height && *id == at.hash)
    }
}

/// A claim that names a block not held here.
struct Unheld {
    at: HeightHash,
    /// It counts by itself: the link's coordinator, or this seat's own.
    alone: bool,
    by_link: bool,
}

impl State {
    /// How many other seats have to claim a block: with one hostile seat
    /// less than m, one of them is honest.
    fn claims_needed(&self) -> usize {
        self.threshold().min(self.roster().len().saturating_sub(1)).max(1)
    }

    /// Claims by a link's word count only once every other seat claims: then
    /// no seat is left to disagree.
    fn enough<'a>(&self, claims: impl Iterator<Item = &'a Unheld>) -> bool {
        let (mut seats, mut own) = (0, 0);
        let others = self.roster().len().saturating_sub(1).max(1);
        for c in claims {
            seats += 1;
            own += usize::from(!c.by_link);
            if c.alone || own >= self.claims_needed() || seats >= others {
                return true;
            }
        }
        false
    }

    /// Whether this seat's own claims rest on its link's word.
    pub(super) fn final_by_link(&self) -> bool {
        !self.delivery.link_coordinator.is_empty()
    }

    /// The claim this seat's own requests carry while the hold is on.
    pub(super) fn held_final(&mut self) -> Option<HeightHash> {
        if !self.hold_on() {
            return None;
        }
        if self.chain.unsaved {
            self.chain.disk_wait.claim = true;
            return None;
        }
        let height = self.final_height();
        let block = self.chain.blocks.iter().find(|b| b.height == height)?;
        Some(HeightHash { height, hash: self.block_id_of(block) })
    }

    /// `from`'s newest request (the caller checked it is) carries `claim`;
    /// one without a claim takes the older one back.
    pub(crate) fn note_final_claim(&mut self, from: &str, claim: Option<HeightHash>, by_link: bool) {
        if from == self.member() || !self.roster().iter().any(|m| m == from) {
            return;
        }
        let Some(at) = claim else {
            self.chain.final_claims.remove(from);
            return;
        };
        self.chain.final_claims.insert(from.to_string(), FinalClaim { at, by_link });
        self.record_final();
        self.end_coordinator_word();
        self.judge_stashed_run();
    }

    /// The highest held block enough other seats claim.
    fn claimed_by_seats(&self) -> Option<u64> {
        let claims = self.chain.final_claims.values();
        let mut held: Vec<(u64, bool)> =
            claims.filter(|c| self.holds_block(c.at.height, &c.at.hash)).map(|c| (c.at.height, c.by_link)).collect();
        held.sort_unstable_by(|a, b| b.cmp(a));
        let by_all = held.last().filter(|_| held.len() + 1 >= self.roster().len()).map(|(h, _)| *h);
        by_all.max(held.iter().filter(|(_, by_link)| !by_link).nth(self.claims_needed() - 1).map(|(h, _)| *h))
    }

    /// The highest held block the claims show as final.
    pub(super) fn claimed_final(&self) -> Option<u64> {
        let coordinator = self
            .coordinator(&[])
            .and_then(|m| self.chain.final_claims.get(&m))
            .filter(|c| self.holds_block(c.at.height, &c.at.hash))
            .map(|c| c.at.height);
        self.claimed_by_seats().max(coordinator)
    }

    /// The seat whose link restored this device, while its claim counts
    /// alone; `run` may hold the block that anchored its key.
    fn coordinator(&self, run: &[&ChainBlock]) -> Option<MemberId> {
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
    /// block of its own this seat lost to a crash is one of them. One seat's
    /// word counts alone only on a branch that enables the hold.
    fn unheld_claims(&self, from: u64, run: &[&ChainBlock]) -> Vec<Unheld> {
        let key = molt_core::chain::FINAL_HOLD_FEATURE;
        let enabled = self.hold_from().is_some() || run.iter().any(|b| rank::block_enables(b, key));
        let coordinator = self.coordinator(run).filter(|_| enabled);
        let mut out: Vec<Unheld> = self
            .chain
            .final_claims
            .iter()
            .filter(|(_, c)| c.at.height >= from && !self.holds_block(c.at.height, &c.at.hash))
            .map(|(seat, c)| Unheld { at: c.at.clone(), alone: coordinator.as_ref() == Some(seat), by_link: c.by_link })
            .collect();
        if let Some(at) = self.lost_final().filter(|at| at.height >= from) {
            out.push(Unheld { at, alone: true, by_link: false });
        }
        out
    }

    /// The final block this seat reached and does not hold (a crash).
    fn lost_final(&self) -> Option<HeightHash> {
        let (height, hash) = self.final_reached.borrow().clone().filter(|_| self.hold_from().is_some())?;
        (!self.holds_block(height, &hash)).then_some(HeightHash { height, hash })
    }

    /// Enough claims name another block at or above `height`.
    pub(super) fn claims_another(&self, height: u64) -> bool {
        self.enough(self.unheld_claims(height, &[]).iter())
    }

    /// Our block at `height`.
    fn ours_at(&self, height: u64) -> Option<&ChainBlock> {
        let first = self.chain.blocks.first()?.height;
        let at = usize::try_from(height.checked_sub(first)?).ok()?;
        self.chain.blocks.get(at).filter(|b| b.height == height)
    }

    /// Whether `block` stands beside ours on the same predecessor.
    fn forks_here(&self, block: &ChainBlock) -> bool {
        let anchor = self.chain.blocks.first().map_or(0, |b| b.height);
        // ours names the block below it
        block.height > anchor
            && self.ours_at(block.height).is_some_and(|o| o.prev == block.prev && !self.same_block(o, block))
    }

    /// One identity here, however each is attested.
    fn same_block(&self, a: &ChainBlock, b: &ChainBlock) -> bool {
        a == b || self.block_id_of(a) == self.block_id_of(b)
    }

    /// `block` is one this chain holds.
    pub(super) fn is_ours(&self, block: &ChainBlock) -> bool {
        self.ours_at(block.height).is_some_and(|o| self.same_block(o, block))
    }

    /// Our own block at `height` waits beside the chain no longer.
    pub(super) fn unstash_own(&mut self, height: u64) {
        let waits = self.chain.fork_candidates.contains_key(&height) || self.chain.fork_spares.iter().any(|b| b.height == height);
        let Some(ours) = self.ours_at(height).filter(|_| waits).map(|o| self.block_id_of(o)) else {
            return;
        };
        let (rid, v2) = (self.republic_id(), self.block_v2_from());
        let own = |b: &ChainBlock| b.height == height && block_id(&rid, b, v2) == ours;
        if self.chain.fork_candidates.get(&height).is_some_and(own) {
            self.chain.fork_candidates.remove(&height);
        }
        self.chain.fork_spares.retain(|b| !own(b));
    }

    pub(super) fn beside(&self) -> impl Iterator<Item = &ChainBlock> {
        let held = self.chain.fork_candidates.values().chain(self.chain.pending_blocks.values());
        held.chain(&self.chain.fork_spares)
    }

    /// The stashed blocks that part from our chain at a final height.
    pub(super) fn passed_forks(&self) -> Vec<ChainBlock> {
        let Some(f) = self.final_floor() else { return Vec::new() };
        self.beside().filter(|b| b.height <= f && self.forks_here(b)).cloned().collect()
    }

    /// The lowest fork candidate that links into our chain and what
    /// follows it: the run the rule at one height decides on.
    pub(super) fn linked_run(&self) -> Option<Run> {
        let first = self.chain.fork_candidates.values().find(|b| self.forks_here(b))?;
        let (rid, f) = (self.republic_id(), first.height);
        // the run's own activation: its branch may enable it above f
        let mut v2 = self.block_v2_from().filter(|from| *from <= f);
        let mut run = Run { f, blocks: Vec::new(), ids: Vec::new(), stashed: 0 };
        let mut next = Some((first, true));
        while let Some((b, stashed)) = next {
            let id = block_id(&rid, b, v2);
            v2 = block_v2_after(v2, b);
            run.stashed += usize::from(stashed && run.stashed == run.blocks.len());
            run.blocks.push(b.clone());
            let above = b.height.saturating_add(1);
            let candidate = self.chain.fork_candidates.get(&above).map(|b| (b, true));
            let buffered = self.chain.pending_blocks.get(&above).map(|b| (b, false));
            next = [candidate, buffered].into_iter().flatten().find(|(b, _)| b.prev == id);
            run.ids.push(id);
        }
        Some(run)
    }

    /// Whether `run` passes the final block this seat lost without it.
    pub(super) fn passes_lost_final(&self, run: &Run) -> bool {
        self.lost_final().is_some_and(|at| (run.f..).zip(&run.ids).any(|(h, id)| h == at.height && *id != at.hash))
    }

    /// Whether `block` would extend this chain past the final block this seat
    /// lost, without it: asks for the lost one instead.
    pub(super) fn refuses_beside_lost_final(&mut self, from: &str, block: &ChainBlock) -> bool {
        if !self.waits_for_lost_final(block) {
            return false;
        }
        let hash = self.note_refused(from, block, "final");
        tracing::warn!(rule = "final", %from, height = block.height, %hash, "block=refused_beside_lost_final");
        true
    }

    /// `block` has the height of the final block this seat lost and is not
    /// that one: it waits, and the lost one is asked for.
    pub(super) fn waits_for_lost_final(&mut self, block: &ChainBlock) -> bool {
        let Some(at) = self.lost_final().filter(|at| at.height == block.height) else {
            return false;
        };
        if at.hash == self.block_id_of(block) {
            return false;
        }
        if self.carries_threshold(block) {
            self.await_lost_final();
        }
        self.request_catchup(block.height);
        true
    }

    /// The lost final block is missed from now on.
    pub(super) fn await_lost_final(&mut self) {
        if self.chain.lost_final_since == 0 {
            self.chain.lost_final_since = self.presence_now().max(1);
        }
    }

    /// Give the lost final block up once nobody served it for `ttl` seconds
    /// after it first held another one back. What was shown as final below it
    /// stays; the rest may be of a branch this seat left for the lost one.
    pub(super) fn expire_lost_final(&mut self, ttl: u64) {
        let since = self.chain.lost_final_since;
        if since == 0 {
            return;
        }
        let lost = self.lost_final();
        if lost.is_some() && self.presence_now().saturating_sub(since) < ttl {
            return;
        }
        self.chain.lost_final_since = 0;
        if let Some(at) = lost {
            tracing::warn!(height = at.height, hash = short_hash(&at.hash), "lost_final=given_up");
            self.lower_final_reached();
            let next = self.chain.head.as_ref().map_or(0, |h| h.height).saturating_add(1);
            self.chain.catchup_from = None;
            self.request_catchup(next);
        }
    }

    fn stash(&self) -> Stash<'_> {
        let mut at: BTreeMap<u64, Vec<_>> = BTreeMap::new();
        for b in self.beside() {
            at.entry(b.height).or_default().push((b, Ids::new()));
        }
        Stash { at }
    }

    #[cfg(test)]
    pub(super) fn count_stash_work(&self) {
        if let Some(left) = self.chain.stash_work.get() {
            self.chain.stash_work.set(Some(left.checked_sub(1).expect("too much work for the blocks held")));
        }
    }

    /// Both identities of `block`: its branch may run either layout.
    pub(super) fn both_ids(&self, block: &ChainBlock) -> [String; 2] {
        #[cfg(test)]
        self.count_stash_work();
        let rid = self.republic_id();
        [Some(0), None].map(|v2| block_id(&rid, block, v2))
    }

    /// How many seats signed `block` under the layout that binds its `prev`:
    /// only there one identity has several attestations.
    fn bound_signers(&self, block: &ChainBlock) -> usize {
        #[cfg(test)]
        self.count_stash_work();
        let Some(head) = self.chain.head.as_ref() else { return 0 };
        block_signers(&head.republic_id, &head.identities, block, Some(block.height)).map_or(0, |s| s.len())
    }

    /// The attestation with the most signers: a cut may need more than m.
    fn fullest<'a>(&self, same: &[&'a ChainBlock]) -> &'a ChainBlock {
        let one = same.len() == 1;
        same.iter().copied().max_by_key(|b| if one { 0 } else { self.bound_signers(b) }).unwrap_or(same[0])
    }

    /// Follow `prev` from the claimed block down to our chain: one path,
    /// however many blocks wait beside it.
    fn claimed_path<'a>(&self, claimed: &HeightHash, stash: &Stash<'a>) -> Path<'a> {
        let mut path = Path { blocks: Vec::new(), whole: false };
        let (mut height, mut id) = (claimed.height, claimed.hash.clone());
        loop {
            let waiting = stash.at.get(&height).into_iter().flatten();
            let same: Vec<&'a ChainBlock> =
                waiting.filter(|(b, ids)| ids.get_or_init(|| self.both_ids(b)).contains(&id)).map(|(b, _)| *b).collect();
            // one identity, one `prev`
            let Some(block) = same.first().copied() else { return path };
            path.blocks.push((same, std::mem::replace(&mut id, block.prev.clone())));
            if self.forks_here(block) {
                path.whole = true;
                return path;
            }
            let Some(below) = height.checked_sub(1) else { return path };
            height = below;
        }
    }

    /// Keep `old`, which another block took the place of, where claims may
    /// name the branch it belongs to.
    pub(super) fn keep_spare(&mut self, old: ChainBlock) {
        let at = [self.chain.fork_candidates.get(&old.height), self.chain.pending_blocks.get(&old.height)];
        if at.contains(&Some(&old)) || (self.chain.final_claims.is_empty() && self.hold_from().is_none()) {
            return;
        }
        // attested otherwise it is the same block: the fuller one stays
        let signers = self.bound_signers(&old);
        if signers >= self.threshold() {
            let [id, _] = self.both_ids(&old);
            let same = |b: &ChainBlock| b.height == old.height && self.both_ids(b)[0] == id;
            if at.into_iter().flatten().any(|b| same(b) && self.bound_signers(b) >= signers) {
                return;
            }
            if let Some(i) = self.chain.fork_spares.iter().position(same) {
                if self.bound_signers(&self.chain.fork_spares[i]) < signers {
                    self.chain.fork_spares[i] = old;
                }
                return;
            }
        }
        self.chain.fork_spares.push(old);
        if self.chain.fork_spares.len() > FORK_SPARES_MAX {
            let gone = self.idle_spare();
            self.chain.fork_spares.remove(gone);
        }
    }

    /// The oldest spare on no path from a claimed block.
    fn idle_spare(&self) -> usize {
        let stash = self.stash();
        let claims = self.unheld_claims(0, &[]);
        let paths: Vec<Path<'_>> = claims.iter().map(|c| self.claimed_path(&c.at, &stash)).collect();
        let used: std::collections::HashSet<*const ChainBlock> =
            paths.iter().flat_map(|p| &p.blocks).flat_map(|(same, _)| same).map(|b| std::ptr::from_ref(*b)).collect();
        self.chain.fork_spares.iter().position(|b| !used.contains(&std::ptr::from_ref(b))).unwrap_or(0)
    }

    /// What the claims say while `run` is the one the rule at one height
    /// would decide on. A final block here outranks every claim.
    pub(super) fn claimed_run(&self, run: Option<&Run>) -> Claimed {
        let beside: Vec<&ChainBlock> = self.beside().collect();
        let mut claims = self.unheld_claims(0, &beside);
        let (floor, hold) = (self.final_floor(), self.hold_from());
        claims.retain(|c| floor.map_or(true, |f| c.at.height > f));
        if !self.enough(claims.iter()) {
            return Claimed::No;
        }
        claims.sort_by_key(|c| std::cmp::Reverse(c.at.height));
        let stash = self.stash();
        let mut paths: Vec<Path<'_>> = Vec::new();
        let mut open: Vec<&Unheld> = Vec::new();
        for c in &claims {
            // a higher claim's path may pass this one
            if paths.iter().any(|p| p.holds(&c.at)) {
                continue;
            }
            let path = self.claimed_path(&c.at, &stash);
            if path.whole {
                paths.push(path);
            } else if run.is_some_and(|r| c.at.height >= r.f) {
                open.push(c);
            }
        }
        let lost = self.lost_final();
        let key = molt_core::chain::FINAL_HOLD_FEATURE;
        let mut waits = self.enough(open.iter().copied());
        for path in &paths {
            let Some(f) = path.blocks().last().map(|b| b.height) else { continue };
            let passes = |at: &HeightHash| path.blocks().any(|b| b.height == at.height) && !path.holds(at);
            if floor.is_some_and(|at| f <= at) || lost.as_ref().is_some_and(passes) {
                continue;
            }
            let inside = || claims.iter().filter(|c| path.holds(&c.at));
            if self.enough(inside()) {
                let on = hold.is_some_and(|k| k < f) || path.blocks().any(|b| rank::block_enables(b, key));
                if on {
                    return Claimed::Take(path.blocks.iter().rev().map(|(same, _)| self.fullest(same).clone()).collect());
                }
                continue;
            }
            waits |= !open.is_empty() && self.enough(inside().chain(open.iter().copied()));
        }
        if waits { Claimed::Wait } else { Claimed::No }
    }
}
