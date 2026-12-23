// SPDX-License-Identifier: GPL-3.0-or-later

//! The release gate: a decision leaves once its block is final, or after ten
//! minutes this seat saw it stand. No time counts, and nothing leaves, while
//! a fork is open, or while the DAO has paused the Consulate or switched it
//! off.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::view::ReleaseView;
use molt_core::consulate::ModeValue;
use molt_core::ext_store::Role;
use molt_core::{ProposalState, SupersededKind, Surface};
use molt_net::ext_frames::Hash;

use crate::chain::finality::AppliedAt;
use crate::ext_store::consulate::{closed_by_off, holds_version, is_decision, is_message, Entry, Waited};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// A decision that is not final leaves after this.
pub(crate) const RELEASE_WAIT_SECS: u64 = 600;
/// One beat counts at most this much.
const BEAT_MAX_SECS: u64 = 60;
/// The waiting reaches the disk every so often: the index is written whole.
const SAVE_SECS: u64 = 60;

/// What waits to leave.
#[derive(Default)]
pub(crate) struct Release {
    beat: Option<u64>,
    waits: BTreeMap<Hash, Waited>,
    /// Open cards on requests and messages.
    cards: usize,
}

#[cfg(test)]
impl Release {
    /// Ten minutes went by for everything that waits.
    pub(crate) fn wait_over(&mut self) {
        self.waits.values_mut().for_each(|w| w.secs = RELEASE_WAIT_SECS);
    }
}

/// Where a decision stands.
enum Gate {
    Due,
    /// Its block at this height is not final.
    Wait(u64),
    Gone,
}

impl State {
    /// Why nothing leaves now.
    fn release_held(&self) -> Option<&'static str> {
        match self.consulate_mode().value {
            ModeValue::Paused => return Some("paused"),
            ModeValue::Off => return Some("switched off"),
            ModeValue::On => {}
        }
        if self.branch_abandoned() {
            return Some(crate::chain::branch::ABANDONED);
        }
        self.effects_fork_open(&self.fire_wait()).then_some(crate::effects::FORK_OPEN)
    }

    /// The decided proposal of `e`, while it has not left and still may.
    fn unreleased(&self, e: &Entry) -> Option<u64> {
        let pid = e.life.decided.filter(|_| !e.life.let_out)?;
        let group = &self.chain.consulate.group;
        if molt_core::consulate::is_revoked(group, &e.group) {
            return None;
        }
        if is_message(e) {
            return (e.life.closed.is_none() && !closed_by_off(&self.consulate_mode(), e)).then_some(pid);
        }
        e.life.closed.filter(|c| is_decision(c.kind)).map(|_| pid)
    }

    fn release_gate(&self, pid: u64, fire: u64) -> Gate {
        match self.applied_at(pid) {
            AppliedAt::Absent => Gate::Gone,
            AppliedAt::BelowAnchor => Gate::Due,
            AppliedAt::Held(h) if h <= fire => Gate::Due,
            AppliedAt::Held(h) => Gate::Wait(h),
        }
    }

    /// The content that would leave is here.
    fn can_leave(e: &Entry) -> bool {
        is_message(e) || e.life.version.as_ref().map_or(true, |v| holds_version(e, Role::Answer, v))
    }

    /// The gate's beat.
    pub(crate) fn ext_release(&self, o: &mut Open, now: u64) {
        if !o.shelf.meta.synced {
            return;
        }
        let found: Vec<(Hash, u64)> = o.shelf.roots().filter_map(|(id, e)| Some((*id, self.unreleased(e)?))).collect();
        let ids: BTreeSet<Hash> = found.iter().map(|(id, _)| *id).collect();
        o.release.waits.retain(|id, _| ids.contains(id));
        let step = o.release.beat.replace(now).map_or(0, |at| now.saturating_sub(at).min(BEAT_MAX_SECS));
        if found.is_empty() || self.release_held().is_some() {
            return;
        }
        let fire = self.fire_height();
        let mut due = Vec::new();
        for (id, pid) in found {
            match self.release_gate(pid, fire) {
                Gate::Due => due.push(id),
                Gate::Gone => {}
                Gate::Wait(h) => {
                    if self.count_wait(o, id, h, step) >= RELEASE_WAIT_SECS {
                        due.push(id);
                    }
                }
            }
        }
        self.let_out(o, due, now);
    }

    /// Adds `step` to the waiting of `id` in the block at `h`; another block
    /// starts it again.
    fn count_wait(&self, o: &mut Open, id: Hash, h: u64, step: u64) -> u64 {
        let Some(block) = self.chain.blocks.iter().find(|b| b.height == h).map(|b| self.block_id_of(b)) else { return 0 };
        let saved = o.shelf.root(&id).and_then(|e| e.life.waited.clone()).filter(|w| w.block == block);
        let now = match o.release.waits.remove(&id).filter(|w| w.block == block) {
            Some(w) => Waited { secs: w.secs.saturating_add(step), ..w },
            // the beat before did not see it
            None => saved.clone().unwrap_or(Waited { block, secs: 0 }),
        };
        let secs = now.secs;
        if saved.map_or(true, |s| secs >= s.secs.saturating_add(SAVE_SECS)) {
            if let Some(life) = o.shelf.life_mut(&id) {
                life.waited = Some(now.clone());
            }
        }
        o.release.waits.insert(id, now);
        secs
    }

    /// Lets out what is due and here, durably before anybody reads it.
    fn let_out(&self, o: &mut Open, due: Vec<Hash>, now: u64) -> usize {
        let mut before = Vec::new();
        for id in due {
            let Some(e) = o.shelf.root(&id).filter(|e| Self::can_leave(e)) else { continue };
            let version = if is_message(e) { Some(hex::encode(id)) } else { e.life.version.clone() };
            before.push((id, e.life.clone()));
            Self::ext_note_released(o, id, version.as_deref(), now);
        }
        if before.is_empty() {
            return 0;
        }
        if !self.ext_write(o, now) {
            for (id, was) in before {
                if let Some(life) = o.shelf.life_mut(&id) {
                    *life = was;
                }
            }
            return 0;
        }
        for (id, _) in &before {
            tracing::info!(id = %hex::encode(id), "consulate=released");
        }
        o.changed = true;
        before.len()
    }

    /// `(id, height)` of every decision waiting for its block to be final.
    pub(crate) fn consulate_waiting(&self) -> Vec<(String, u64)> {
        let Some(shelf) = self.ext_caught_up() else { return Vec::new() };
        let found: Vec<(Hash, u64)> = shelf.roots().filter_map(|(id, e)| Some((*id, self.unreleased(e)?))).collect();
        if found.is_empty() || self.consulate_mode().value != ModeValue::On {
            return Vec::new();
        }
        let fire = self.fire_height();
        let wait = |pid| if let Gate::Wait(h) = self.release_gate(pid, fire) { Some(h) } else { None };
        found.into_iter().filter_map(|(id, pid)| Some((hex::encode(id), wait(pid)?))).collect()
    }

    /// The operator lets every waiting decision out now, at this seat's
    /// risk; a pause of the DAO still holds. The caller checked for forks.
    pub(crate) fn consulate_release(&mut self) -> usize {
        let due: Vec<Hash> = self.consulate_waiting().iter().map(|(id, _)| hash_of(id)).collect();
        let now = self.presence_now();
        self.with_ext(|st, o| st.let_out(o, due, now)).unwrap_or(0)
    }

    /// What holds the decision on `id`, for the members.
    pub(crate) fn release_view(&self, id: &Hash) -> Option<ReleaseView> {
        let o = self.ext.open.as_ref()?;
        let pid = self.unreleased(o.shelf.root(id)?)?;
        let waited = o.release.waits.get(id).map_or(0, |w| w.secs);
        let secs = match self.release_gate(pid, self.fire_height()) {
            Gate::Wait(_) => RELEASE_WAIT_SECS.saturating_sub(waited),
            _ => 0,
        };
        Some(ReleaseView { secs, held: self.release_held().map(str::to_string) })
    }

    /// Closes the open cards of what has an end, and opens them again when
    /// that end was displaced. Whether one changed.
    pub(crate) fn settle_request_cards(&mut self) -> bool {
        let Some(shelf) = self.ext_caught_up() else { return false };
        let mut stale = Vec::new();
        let mut revived = Vec::new();
        let mut open = 0;
        for (id, p) in self.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate) {
            let superseded = p.state == ProposalState::Rejected
                && p.superseded
                && p.superseded_kind == Some(SupersededKind::Conflict);
            if p.state != ProposalState::Proposed && !superseded {
                continue;
            }
            let Some(root) = super::root_of(&p.payload).map(hash_of) else { continue };
            open += usize::from(p.state == ProposalState::Proposed);
            let ended = shelf.tomb(&root).is_some()
                || shelf.root(&root).is_some_and(|e| e.life.closed.is_some())
                || self.consulate_moot(&p.payload).is_some();
            match (p.state, ended) {
                (ProposalState::Proposed, true) => stale.push(*id),
                (ProposalState::Rejected, false) if shelf.root(&root).is_some() => revived.push(*id),
                _ => {}
            }
        }
        for id in &stale {
            self.supersede_as_conflict(*id);
            tracing::info!(id, "consulate_card=superseded");
        }
        for id in &revived {
            if let Some(p) = self.proposals.get_mut(id) {
                p.state = ProposalState::Proposed;
                (p.superseded, p.superseded_kind) = (false, None);
            }
            tracing::info!(id, "consulate_card=open_again");
        }
        if let Some(o) = self.ext.open.as_mut().filter(|o| o.release.cards != open) {
            // a message whose card just ended is judged on the next beat
            (o.release.cards, o.swept_at) = (open, 0);
        }
        !stale.is_empty() || !revived.is_empty()
    }
}
