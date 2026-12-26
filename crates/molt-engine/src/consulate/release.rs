// SPDX-License-Identifier: GPL-3.0-or-later

//! The release gate: a decision leaves once its block is final, or after ten
//! minutes this seat saw it stand. No time counts, and nothing leaves, while
//! a fork is open, or while the DAO has paused the Consulate or switched it
//! off.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::view::ReleaseView;
use molt_core::consulate::{decision_of, message_of, ModeValue};
use molt_core::ext_store::{ClosedKind, Mark, Role};
use molt_core::{ChainBlock, ChainChange, ProposalState, SupersededKind, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use crate::ext_store::consulate::{closed_by_off, has_version, holds_version, is_held, is_decision, is_message, marks, vouchers, Entry, Waited};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// A decision that is not final leaves after this.
pub(crate) const RELEASE_WAIT_SECS: u64 = 600;
/// One beat counts at most this much.
pub(crate) const BEAT_MAX_SECS: u64 = 60;
/// The others' release, or a text missing here, is no delay after this.
const BEHIND_SECS: u64 = 60;
/// A text missing this long, past the retention, is gone everywhere.
pub(crate) const TEXTLESS_SECS: u64 = 3_600;
/// The waiting reaches the disk every so often: the index is written whole.
pub(crate) const SAVE_SECS: u64 = 60;

/// Why a decision never leaves here: the group keeps the newest only, so
/// nothing says any more that this block decided it.
const FORGOTTEN: &str = "no longer on record";

/// What waits to leave.
#[derive(Default)]
pub(crate) struct Release {
    /// The last beat, on the running clock.
    beat: Option<u64>,
    waits: BTreeMap<Hash, Waited>,
    /// Due, but the text is not here: since when, on the running clock.
    textless: BTreeMap<Hash, u64>,
    /// Open cards on requests and messages.
    cards: usize,
}

impl Release {
    /// The seconds since the last call, on the running clock.
    pub(crate) fn step(&mut self, passed: u64) -> u64 {
        self.beat.replace(passed).map_or(0, |at| passed.saturating_sub(at))
    }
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
}

impl State {
    /// Why nothing leaves now.
    pub(crate) fn release_held(&self) -> Option<&'static str> {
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

    /// The proposal the group names for what is noted as decided on `id`; a
    /// proposal's number alone says nothing, another branch gives it to
    /// another vote.
    fn deciding(&self, id: &Hash, e: &Entry) -> Option<u64> {
        let (group, name) = (&self.chain.consulate.group, hex::encode(id));
        if is_message(e) {
            return message_of(group, &name).map(|(pid, _)| *pid).filter(|pid| e.life.decided == Some(*pid));
        }
        let (pid, p) = decision_of(group, &name)?;
        let text = |f: &str| p.get(f).and_then(Value::as_str);
        let kind = if text("op") == Some("answer") { ClosedKind::Answer } else { ClosedKind::Discard };
        let same = e.life.closed.is_some_and(|c| c.kind == kind) && e.life.version.as_deref() == text("version");
        (same && e.life.decided == Some(*pid)).then_some(*pid)
    }

    /// The proposal that decided `id`, while it has not left and still may.
    fn unreleased(&self, id: &Hash, e: &Entry) -> Option<u64> {
        let pid = self.deciding(id, e).filter(|_| !e.life.let_out)?;
        let group = &self.chain.consulate.group;
        if molt_core::consulate::is_revoked(group, &e.group) {
            return None;
        }
        if is_message(e) {
            return (e.life.closed.is_none() && !closed_by_off(&self.consulate_mode(), e)).then_some(pid);
        }
        e.life.closed.filter(|c| is_decision(c.kind)).map(|_| pid)
    }

    /// The height of each held block that applied one of `pids`, in one pass.
    pub(super) fn heights(&self, pids: BTreeSet<u64>) -> BTreeMap<u64, u64> {
        if pids.is_empty() {
            return BTreeMap::new();
        }
        let of = |b: &ChainBlock| match &b.change {
            ChainChange::Applied { proposal_id, .. } => pids.contains(proposal_id).then_some((*proposal_id, b.height)),
            _ => None,
        };
        self.chain.blocks.iter().filter_map(of).collect()
    }

    /// `pid` is one the group names, so without a held block it is below the
    /// anchor.
    fn release_gate(pid: u64, heights: &BTreeMap<u64, u64>, fire: u64) -> Gate {
        match heights.get(&pid) {
            Some(h) if *h > fire => Gate::Wait(*h),
            _ => Gate::Due,
        }
    }

    /// The content that would leave is here, with its files.
    fn can_leave(o: &Open, e: &Entry) -> bool {
        if is_message(e) {
            return is_held(o, e);
        }
        e.life.version.as_ref().map_or(true, |v| holds_version(e, Role::Answer, v) && has_version(o, e, v))
    }

    /// Due for `secs`, but its text did not come.
    pub(crate) fn lacks_its_text(&self, o: &Open, id: &Hash, secs: u64) -> bool {
        o.release.textless.get(id).is_some_and(|at| self.passed_secs().saturating_sub(*at) >= secs)
    }

    fn is_due(&self, pid: u64) -> bool {
        matches!(Self::release_gate(pid, &self.heights(BTreeSet::from([pid])), self.fire_height()), Gate::Due)
    }

    /// Whether the DAO has let out a decision on this request that this seat
    /// has not: another seat can tell more. A decision that merely waits is
    /// none, it waits everywhere.
    pub(super) fn behind(&self, o: &Open, id: &Hash, e: &Entry) -> bool {
        if is_message(e) || e.life.let_out || e.life.closed.is_some_and(|c| !is_decision(c.kind)) {
            return false;
        }
        let (now, group) = (self.presence_now(), &self.chain.consulate.group);
        let Some((pid, p)) = decision_of(group, &hex::encode(id)) else { return false };
        let version = p.get("version").and_then(Value::as_str);
        let (me, roster) = (self.member(), self.roster());
        // a mark does not tell that a discard left
        let let_out = |m: &&Mark| {
            let this = version.is_some_and(|v| m.released.iter().any(|r| r == v));
            let long_ago = m.closed.is_some_and(|c| is_decision(c.kind) && now >= c.at.saturating_add(BEHIND_SECS));
            m.by != me && roster.contains(&m.by) && this && long_ago
        };
        if marks(e).filter(let_out).count() >= vouchers(self.threshold(), roster.len()) {
            return true;
        }
        e.life.late == Some(true) && self.release_held().is_none() && self.is_due(*pid)
            || self.lacks_its_text(o, id, BEHIND_SECS)
    }

    /// The gate's beat.
    pub(crate) fn ext_release(&self, o: &mut Open, now: u64) {
        if !o.shelf.meta.synced {
            return;
        }
        let found: Vec<(Hash, u64)> = o.shelf.roots().filter_map(|(id, e)| Some((*id, self.unreleased(id, e)?))).collect();
        let ids: BTreeSet<Hash> = found.iter().map(|(id, _)| *id).collect();
        o.release.waits.retain(|id, _| ids.contains(id));
        let passed = self.passed_secs();
        let step = o.release.step(passed).min(BEAT_MAX_SECS);
        if found.is_empty() || self.release_held().is_some() {
            o.release.textless.clear();
            return;
        }
        let (fire, heights) = (self.fire_height(), self.heights(found.iter().map(|(_, pid)| *pid).collect()));
        let mut due = Vec::new();
        for (id, pid) in found {
            match Self::release_gate(pid, &heights, fire) {
                Gate::Due => due.push(id),
                Gate::Wait(h) => {
                    if self.count_wait(o, id, h, step) >= RELEASE_WAIT_SECS {
                        due.push(id);
                    }
                }
            }
        }
        let lacking = due.iter().filter(|id| o.shelf.root(id).is_some_and(|e| !Self::can_leave(o, e)));
        let since = |id: &Hash| o.release.textless.get(id).copied().unwrap_or(passed);
        o.release.textless = lacking.map(|id| (*id, since(id))).collect();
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
            o.shelf.edit(&id, |life| life.waited = Some(now.clone()));
        }
        o.release.waits.insert(id, now);
        secs
    }

    /// When it left the DAO: a seat that comes later goes by the others, or
    /// it would keep it longer than they do.
    fn left_at(&self, e: &Entry, version: Option<&str>, now: u64) -> u64 {
        let (me, roster) = (self.member(), self.roster());
        let says = |m: &&Mark| match version {
            Some(v) => m.released.iter().any(|r| r == v),
            // a mark does not tell that a discard left
            None => e.life.late == Some(true),
        };
        let others = marks(e).filter(|m| m.by != me && roster.contains(&m.by)).filter(says);
        let at: Vec<u64> = others.filter_map(|m| m.closed).map(|c| c.at).collect();
        if at.len() < vouchers(self.threshold(), roster.len()) {
            return now;
        }
        at.into_iter().max().unwrap_or(now).min(now)
    }

    /// Lets out what is due and here, durably before anybody reads it.
    fn let_out(&self, o: &mut Open, due: Vec<Hash>, now: u64) {
        let mut before = Vec::new();
        for id in due {
            let Some(e) = o.shelf.root(&id).filter(|e| Self::can_leave(o, e)) else { continue };
            let version = if is_message(e) { Some(hex::encode(id)) } else { e.life.version.clone() };
            let at = self.left_at(e, version.as_deref(), now);
            before.push((id, e.life.clone()));
            Self::ext_note_released(o, id, version.as_deref(), at);
        }
        if before.is_empty() {
            return;
        }
        if !self.ext_write(o, now) {
            for (id, was) in before {
                o.shelf.edit(&id, |life| *life = was);
            }
            return;
        }
        for (id, _) in &before {
            tracing::info!(id = %hex::encode(id), "consulate=released");
        }
        o.changed = true;
    }

    /// `(id, height)` of every decision waiting for its block to be final.
    pub(crate) fn consulate_waiting(&self) -> Vec<(String, u64)> {
        let Some(shelf) = self.ext_caught_up() else { return Vec::new() };
        let found: Vec<(Hash, u64)> = shelf.roots().filter_map(|(id, e)| Some((*id, self.unreleased(id, e)?))).collect();
        if found.is_empty() || self.consulate_mode().value != ModeValue::On {
            return Vec::new();
        }
        let (fire, heights) = (self.fire_height(), self.heights(found.iter().map(|(_, pid)| *pid).collect()));
        let wait = |pid| if let Gate::Wait(h) = Self::release_gate(pid, &heights, fire) { Some(h) } else { None };
        found.into_iter().filter_map(|(id, pid)| Some((hex::encode(id), wait(pid)?))).collect()
    }

    /// What holds the decision on `id`, for the members.
    pub(crate) fn release_view(&self, id: &Hash) -> Option<ReleaseView> {
        let o = self.ext.open.as_ref()?;
        let e = o.shelf.root(id)?;
        if e.life.forgotten() {
            return Some(ReleaseView { secs: 0, held: Some(FORGOTTEN.to_string()) });
        }
        let pid = self.unreleased(id, e)?;
        let waited = o.release.waits.get(id).map_or(0, |w| w.secs);
        let secs = match Self::release_gate(pid, &self.heights(BTreeSet::from([pid])), self.fire_height()) {
            Gate::Wait(_) => RELEASE_WAIT_SECS.saturating_sub(waited),
            Gate::Due => 0,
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
