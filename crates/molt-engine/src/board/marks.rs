// SPDX-License-Identifier: GPL-3.0-or-later

//! Task marks in the engine (`docs/06_robo_scrum.md` §4.5, D1): the
//! capability gate, the local command, the wire arm and the drop points.
//! Marks are indicators stored like chat; nodes may briefly differ (C§2.2).

use molt_core::board_marks::{
    cap_orphans, expire_orphans, is_newer, orphan_expired, prune_terminal, task_open, valid_task_id, Mark,
    MarkEntry, MAX_AHEAD_MS, TASK_MARKS_CAP,
};
use molt_core::{Event, MemberId, MoltError, Reply, SessionScope, WorkspaceEvent};

use crate::State;

/// Why `MarkTask` emits nothing: a seat may not decode the event.
pub(crate) const MARKS_NOT_EVERYWHERE: &str = "marks need every seat on this build";

/// Why a new device marks nothing yet: its own restore is not known here.
pub(crate) const NOT_THE_SEATS_DEVICE: &str = "this device is not the seat's yet";

impl State {
    /// Every roster seat but this one and `except` announced [`TASK_MARKS_CAP`].
    fn every_seat_announced_marks(&self, except: &str) -> bool {
        let me = self.member();
        self.roster()
            .into_iter()
            .filter(|m| *m != me && m != except)
            .all(|m| self.seat_announced(&m, TASK_MARKS_CAP) == Some(true))
    }

    /// D1: every other roster seat announced [`TASK_MARKS_CAP`], and no
    /// restore may hand a seat to a device that has not declared yet: an
    /// open card, or a re-key merged before its block.
    pub(crate) fn marks_capable(&self) -> bool {
        !self.restore_open()
            && self.recovery.rekey_ahead.is_empty()
            && self.recovery.rekey_ahead_for.is_empty()
            && self.every_seat_announced_marks("")
    }

    /// A restore of `member` must bring a device that reads marks: they are
    /// live here, or every third seat could send one (with none, this
    /// node's own flag already says it).
    pub(crate) fn restore_needs_marks(&self, member: &str) -> bool {
        let me = self.member();
        let third = self.roster().iter().any(|m| *m != me && m != member);
        self.marks_live || (third && self.every_seat_announced_marks(member))
    }

    /// The marks clock: ms since the epoch, the presence clock's source.
    pub(crate) fn marks_now_ms(&self) -> u64 {
        match self.presence.clock_override {
            Some(s) => s.saturating_mul(1000),
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    /// [`molt_core::Command::MarkTask`]. A repeat of the held mark is sent
    /// again: it repairs a peer that lost it.
    pub(crate) fn cmd_mark_task(&mut self, task: String, mark: Mark) -> Result<Reply, MoltError> {
        if let Some(e) = self.seat_stop_error() {
            return Err(e);
        }
        let me = self.member();
        if self.device_nostr_pk().is_some_and(|d| d != self.working_nostr_pk(&me)) {
            return Err(MoltError::Engine(NOT_THE_SEATS_DEVICE.to_string()));
        }
        self.refresh_board_cache();
        match task_open(&self.board_state().boards, &task) {
            None => return Err(MoltError::BadPayload(format!("unknown task {task}"))),
            Some(false) => return Err(MoltError::BadPayload(format!("story closed: task {task}"))),
            Some(true) => {}
        }
        if !self.marks_capable() {
            return Err(MoltError::Engine(MARKS_NOT_EVERYWHERE.to_string()));
        }
        let n = self.marks_now_ms().max(self.own_mark_n.saturating_add(1));
        self.record_mark(me, task, MarkEntry { mark, n });
        Ok(Reply::Ack)
    }

    /// A peer's mark: `from` is the authenticated sender, the only seat
    /// whose mark it can set.
    pub(crate) fn wire_task_marked(&mut self, from: MemberId, task: String, e: MarkEntry) {
        if !self.marks_live {
            self.marks_live = true;
            self.snapshot_to_disk();
        }
        let now = self.marks_now_ms();
        if !valid_task_id(&task) || e.n == 0 || e.n > now.saturating_add(MAX_AHEAD_MS) {
            tracing::debug!(%from, %task, n = e.n, now, "task_mark=refused");
            return;
        }
        self.refresh_board_fold();
        let open = self.board_cache.as_ref().and_then(|c| task_open(&c.boards, &task));
        if open == Some(false) || (open.is_none() && orphan_expired(e.n, now)) {
            tracing::debug!(%from, %task, n = e.n, "task_mark=dropped");
            return;
        }
        if !is_newer(&self.board_marks, &task, &from, e.n) {
            tracing::debug!(%from, %task, n = e.n, "task_mark=stale");
            return;
        }
        self.record_mark(from.clone(), task, e);
        if open.is_none() {
            let gone = match self.board_cache.as_ref() {
                Some(c) => cap_orphans(&mut self.board_marks, &c.boards, &from),
                None => 0,
            };
            if gone > 0 {
                tracing::debug!(%from, gone, "task_mark=orphans_capped");
                self.emit_session(SessionScope::Full);
            }
        }
    }

    fn record_mark(&mut self, by: MemberId, task: String, e: MarkEntry) {
        let env = self.make_env(by.clone(), WorkspaceEvent::TaskMarked { task: task.clone(), mark: e.mark, n: e.n });
        self.record(env);
        self.emit(Event::TaskMarked { task, by, mark: e.mark });
    }

    /// Compaction at `now` (seconds): closed stories' marks, and orphans
    /// past the TTL.
    pub(crate) fn compact_marks(&mut self, now: u64) -> usize {
        self.refresh_board_fold();
        let now = now.saturating_mul(1000);
        let gone = match self.board_cache.as_ref() {
            Some(c) => prune_terminal(&mut self.board_marks, &c.boards) + expire_orphans(&mut self.board_marks, &c.boards, now),
            None => 0,
        };
        if gone > 0 {
            self.emit_session(SessionScope::Full);
        }
        gone
    }
}

#[cfg(test)]
mod tests;
