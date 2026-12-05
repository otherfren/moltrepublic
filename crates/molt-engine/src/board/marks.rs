// SPDX-License-Identifier: GPL-3.0-or-later

//! Task marks in the engine (`docs/06_robo_scrum.md` §4.5, D1): the
//! capability gate, the local command, the wire arm and the drop points.

use molt_core::board_marks::{
    drop_below, is_newer, keeps, prune, task_open, valid_task_id, Mark, MarkEntry, TASK_MARKS_CAP,
};
use molt_core::chain::MembershipOp;
use molt_core::{ChainChange, Event, MemberId, MoltError, Reply, SessionScope, WorkspaceEvent};

use crate::State;

/// Why `MarkTask` emits nothing: a seat may not decode the event.
pub(crate) const MARKS_NOT_EVERYWHERE: &str = "marks need every seat on this build";

impl State {
    /// D1: every other roster seat announced [`TASK_MARKS_CAP`], and no
    /// restore may hand a seat to a device that has not declared yet: an
    /// open card, or a re-key merged before its block.
    pub(crate) fn marks_capable(&self) -> bool {
        if self.restore_open() || !self.recovery.rekey_ahead.is_empty() || !self.recovery.rekey_ahead_for.is_empty() {
            return false;
        }
        let me = self.member();
        self.roster()
            .into_iter()
            .filter(|m| *m != me)
            .all(|m| self.seat_announced(&m, TASK_MARKS_CAP) == Some(true))
    }

    /// This seat's incarnation: its latest `Restored` height, or the cut's
    /// when a cut pruned that block.
    fn own_incarnation(&self) -> u64 {
        let me = self.member();
        let floor = self.mark_floors.get(&me).copied().unwrap_or(0);
        let founding = self
            .replica
            .as_ref()
            .and_then(|r| r.identities.iter().find(|i| i.member == me))
            .map(|i| i.nostr_pk.clone())
            .unwrap_or_default();
        let working = self.working_nostr_pk(&me);
        let anchored = if !working.is_empty() && working != founding { self.anchoring_height(&me, &working) } else { 0 };
        floor.max(anchored).max(self.own_mark_inc)
    }

    /// [`molt_core::Command::MarkTask`]. A repeat of the held mark is sent
    /// again: it repairs a peer that lost it.
    pub(crate) fn cmd_mark_task(&mut self, task: String, mark: Mark) -> Result<Reply, MoltError> {
        if let Some(e) = self.seat_stop_error() {
            return Err(e);
        }
        self.refresh_board_cache();
        let rev = self.board_state().boards.rev;
        match task_open(&self.board_state().boards, &task) {
            None => return Err(MoltError::BadPayload(format!("unknown task {task}"))),
            Some(false) => return Err(MoltError::BadPayload(format!("story closed: task {task}"))),
            Some(true) => {}
        }
        if !self.marks_capable() {
            return Err(MoltError::Engine(MARKS_NOT_EVERYWHERE.to_string()));
        }
        let inc = self.own_incarnation();
        let n = if inc > self.own_mark_inc { 1 } else { self.own_mark_n.saturating_add(1) };
        let me = self.member();
        self.record_mark(me, task, MarkEntry { mark, n, inc, rev });
        Ok(Reply::Ack)
    }

    /// A peer's mark: `from` is the authenticated sender, the only seat
    /// whose mark it can set.
    pub(crate) fn wire_task_marked(&mut self, from: MemberId, task: String, e: MarkEntry) {
        if !self.marks_live {
            self.marks_live = true;
            self.snapshot_to_disk();
        }
        if !valid_task_id(&task) || e.n == 0 || e.rev == 0 {
            tracing::warn!(%from, "dropping a malformed task mark");
            return;
        }
        if e.inc < self.mark_floors.get(&from).copied().unwrap_or(0) {
            tracing::debug!(%from, %task, inc = e.inc, "dropping an old device's task mark");
            return;
        }
        self.refresh_board_fold();
        let known = match self.board_cache.as_ref() {
            Some(c) if !keeps(&c.boards, &task, e.rev) => {
                tracing::debug!(%from, %task, rev = e.rev, "dropping a mark on a closed or removed task");
                return;
            }
            Some(c) => c.boards.tasks.contains_key(&task),
            None => false,
        };
        if !is_newer(&self.board_marks, &task, &from, e.inc, e.n) {
            tracing::debug!(%from, %task, n = e.n, "dropping a stale task mark");
            return;
        }
        self.record_mark(from, task, e);
        // an orphan counts against the seat's cap
        if !known {
            self.prune_marks();
        }
    }

    fn record_mark(&mut self, by: MemberId, task: String, e: MarkEntry) {
        let body = WorkspaceEvent::TaskMarked { task: task.clone(), mark: e.mark, n: e.n, rev: e.rev, inc: e.inc };
        let env = self.make_env(by.clone(), body);
        self.record(env);
        self.emit(Event::TaskMarked { task, by, mark: e.mark });
    }

    /// The one drop predicate over every mark; the readers hear of a drop.
    pub(crate) fn prune_marks(&mut self) -> usize {
        self.refresh_board_fold();
        let gone = match self.board_cache.as_ref() {
            Some(cache) => prune(&mut self.board_marks, &cache.boards),
            None => 0,
        };
        if gone > 0 {
            self.emit_session(SessionScope::Full);
        }
        gone
    }

    /// A `Restored` block at `height` gave `member` a new device: marks
    /// from below it are the old device's, here and on every later arrival.
    pub(crate) fn marks_seat_restored(&mut self, member: &str, height: u64) {
        let floor = self.mark_floors.entry(member.to_string()).or_insert(0);
        *floor = (*floor).max(height);
        if drop_below(&mut self.board_marks, member, height) > 0 {
            self.emit_session(SessionScope::Full);
        }
    }

    /// [`Self::marks_seat_restored`] for every `Restored` block held: an
    /// adopted chain, or a restart that replayed the old device's marks.
    pub(crate) fn marks_restored_on_chain(&mut self) {
        let restored: Vec<(String, u64)> = self
            .chain
            .blocks
            .iter()
            .filter_map(|b| match &b.change {
                ChainChange::Membership { op: MembershipOp::Restored, member, .. } => Some((member.clone(), b.height)),
                _ => None,
            })
            .collect();
        for (member, height) in restored {
            self.marks_seat_restored(&member, height);
        }
    }
}

#[cfg(test)]
mod tests;
