// SPDX-License-Identifier: GPL-3.0-or-later

//! What the chain decided about bots leaves the DAO by the rule for answers
//! (`consulate/release.rs`): its block is final, or stood ten minutes without
//! an open fork. This holds for replies and for who is a customer.

use molt_core::consulate::bots::CustomerSet;
use molt_core::ChainBlock;

use super::ground::{Facts, Fate, Invite};
use super::Bots;
use crate::consulate::release::{BEAT_MAX_SECS, RELEASE_WAIT_SECS, SAVE_SECS};
use crate::ext_store::consulate::Waited;
use crate::ext_store::Open;
use crate::State;

/// A customer as far as the bridge may know.
pub(super) enum Served<'a> {
    Unknown,
    /// Their admission does not count yet.
    Waits,
    Is(&'a CustomerSet),
}

impl State {
    fn bots_block_at(&self, height: u64) -> Option<&ChainBlock> {
        let at = self.chain.blocks.partition_point(|b| b.height < height);
        self.chain.blocks.get(at).filter(|b| b.height == height)
    }

    /// Whether what proposal `pid` of the group decided may leave. Without a
    /// held block it is below the anchor.
    pub(super) fn bots_out(&self, o: &Open<Bots>, f: &Facts, pid: u64) -> bool {
        let Some(h) = f.g.held.get(&pid).filter(|h| **h > self.bots_fire(f)) else { return true };
        let waited = o.shelf.meta.waited.get(&pid).filter(|w| w.secs >= RELEASE_WAIT_SECS);
        waited.is_some_and(|w| self.bots_block_at(*h).is_some_and(|b| self.block_id_of(b) == w.block))
    }

    /// Whether `customer` may be named to the bridge. What came after their
    /// admission, a block too, holds at once.
    pub(super) fn bots_served<'a>(&self, o: &Open<Bots>, f: &'a Facts, customer: &str) -> Served<'a> {
        let Some((_, c)) = f.g.customers.get(customer) else { return Served::Unknown };
        match f.g.began.get(customer) {
            Some(pid) if !self.bots_out(o, f, *pid) => Served::Waits,
            _ => Served::Is(c),
        }
    }

    /// Counts how long each block that is not final has stood.
    pub(super) fn bots_release_beat(&self, o: &mut Open<Bots>, now: u64) {
        let passed = self.passed_secs();
        let step = o.release.step(passed).min(BEAT_MAX_SECS);
        if self.release_held().is_some() {
            return;
        }
        let f = self.bots_facts(0, Default::default(), now);
        let closed = |i: &Invite| if let Fate::Closed(pid, _) = i.fate { Some(pid) } else { None };
        let replies = f.g.replies.values().map(|(pid, _)| *pid).chain(f.g.past.values().map(|(pid, _)| *pid));
        let waits = replies.chain(f.g.began.values().copied()).chain(f.g.invites.values().filter_map(closed));
        let fire = if f.g.held.is_empty() { 0 } else { self.bots_fire(&f) };
        let waits: Vec<(u64, u64)> = waits.filter_map(|pid| Some((pid, *f.g.held.get(&pid)?))).filter(|(_, h)| *h > fire).collect();
        let before = std::mem::take(&mut o.shelf.meta.waited);
        let mut save = before.keys().any(|pid| !waits.iter().any(|(p, _)| p == pid));
        for (pid, h) in waits {
            let Some(block) = self.bots_block_at(h).map(|b| self.block_id_of(b)) else { continue };
            let secs = match before.get(&pid).filter(|w| w.block == block) {
                Some(w) => w.secs.saturating_add(step).min(RELEASE_WAIT_SECS),
                None => 0,
            };
            let was = before.get(&pid).map_or(0, |w| w.secs);
            save |= secs / SAVE_SECS != was / SAVE_SECS;
            o.shelf.meta.waited.insert(pid, Waited { block, secs });
        }
        if save {
            o.shelf.touch();
        }
    }
}
