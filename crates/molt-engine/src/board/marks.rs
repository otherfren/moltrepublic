// SPDX-License-Identifier: GPL-3.0-or-later

//! Task marks in the engine (`docs/06_robo_scrum.md` §4.5, D1): the
//! capability gate, the local command, the wire arm and the drop points.

use molt_core::board_marks::{forget_seat, is_newer, prune, task_open, valid_task_id, Mark, TASK_MARKS_CAP};
use molt_core::{Event, MemberId, MoltError, Reply, WorkspaceEvent};

use crate::State;

/// Why `MarkTask` emits nothing: a seat may not decode the event.
pub(crate) const MARKS_NOT_EVERYWHERE: &str = "marks need every seat on this build";

impl State {
    /// D1: every other roster seat announced [`TASK_MARKS_CAP`], and no
    /// restore may hand a seat to a device that has not declared yet.
    pub(crate) fn marks_capable(&self) -> bool {
        if self.restore_open() || !self.recovery.rekey_ahead.is_empty() {
            return false;
        }
        let me = self.member();
        self.roster()
            .into_iter()
            .filter(|m| *m != me)
            .all(|m| self.seat_announced(&m, TASK_MARKS_CAP) == Some(true))
    }

    /// [`molt_core::Command::MarkTask`].
    pub(crate) fn cmd_mark_task(&mut self, task: String, mark: Mark) -> Result<Reply, MoltError> {
        self.refresh_board_cache();
        match task_open(&self.board_state().boards, &task) {
            None => return Err(MoltError::BadPayload(format!("unknown task {task}"))),
            Some(false) => return Err(MoltError::BadPayload(format!("story closed: task {task}"))),
            Some(true) => {}
        }
        if !self.marks_capable() {
            return Err(MoltError::Engine(MARKS_NOT_EVERYWHERE.to_string()));
        }
        let me = self.member();
        let held = self.board_marks.get(&task).and_then(|m| m.get(&me)).map_or(Mark::None, |e| e.mark);
        if held == mark {
            return Ok(Reply::Ack);
        }
        let n = self.own_mark_n.saturating_add(1);
        self.record_mark(me, task, mark, n);
        Ok(Reply::Ack)
    }

    /// A peer's mark: `from` is the authenticated sender, the only seat
    /// whose mark it can set.
    pub(crate) fn wire_task_marked(&mut self, from: MemberId, task: String, mark: Mark, n: u64) {
        if !valid_task_id(&task) || n == 0 {
            tracing::warn!(%from, "dropping a malformed task mark");
            return;
        }
        // an unknown task may still arrive with a block; a closed one never reopens
        if task_open(&self.board_state().boards, &task) == Some(false) {
            tracing::debug!(%from, %task, "dropping a mark on a closed story");
            return;
        }
        if !is_newer(&self.board_marks, &task, &from, n) {
            tracing::debug!(%from, %task, n, "dropping a stale task mark");
            return;
        }
        self.record_mark(from, task, mark, n);
    }

    fn record_mark(&mut self, by: MemberId, task: String, mark: Mark, n: u64) {
        let env = self.make_env(by.clone(), WorkspaceEvent::TaskMarked { task: task.clone(), mark, n });
        self.record(env);
        self.emit(Event::TaskMarked { task, by, mark });
    }

    /// Drop the marks of closed stories, and with `unknown` those of tasks
    /// the board does not hold.
    pub(crate) fn prune_marks(&mut self, unknown: bool) -> usize {
        self.refresh_board_fold();
        match self.board_cache.as_ref() {
            Some(cache) => prune(&mut self.board_marks, &cache.boards, unknown),
            None => 0,
        }
    }

    /// A new device of `member` restarts its counter: its old marks go,
    /// like its accept window. On disk at once, or a restart would replay
    /// them over the new device's lower counter.
    pub(crate) fn forget_seat_marks(&mut self, member: &str) {
        if forget_seat(&mut self.board_marks, member) {
            self.snapshot_to_disk();
        }
    }
}

#[cfg(test)]
mod tests;
