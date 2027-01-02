// SPDX-License-Identifier: GPL-3.0-or-later

//! Task marks in the engine (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.5, D1): the
//! local command, the wire arm and the drop points.
//! Marks are indicators stored like chat; nodes may briefly differ (C§2.2).

use molt_core::board_marks::{
    arrived, cap_seat, expire_orphans, is_newer, prune_terminal, task_markable, task_open, valid_task_id, Mark, AHEAD_MS,
    TASK_MARKS_CAP,
};
use molt_core::{Event, MemberId, MoltError, Reply, SessionScope, WorkspaceEvent};

use crate::State;

/// Why `MarkTask` emits nothing while a seat moves to a new device.
pub(crate) const MARKS_WAIT_FOR_RESTORE: &str = "marks wait for the restore";

/// Why a new device marks nothing yet: its own restore is not known here.
pub(crate) const NOT_THE_SEATS_DEVICE: &str = "this device is not the seat's yet";

impl State {
    /// An open restore card, or a re-key merged before its block: the
    /// device behind it has not declared what it reads.
    fn restore_in_flight(&self) -> bool {
        self.restore_open() || !self.recovery.rekey_ahead.is_empty() || !self.recovery.rekey_ahead_for.is_empty()
    }

    /// A restore of `member` must bring a device that reads marks: they are
    /// live here, or every third seat announced them (with none, this
    /// node's own flag says it).
    pub(crate) fn restore_needs_marks(&self, member: &str) -> bool {
        let me = self.member();
        let third: Vec<MemberId> = self.roster().into_iter().filter(|m| *m != me && m != member).collect();
        self.marks_live
            || (!third.is_empty() && third.iter().all(|m| self.seat_announced(m, TASK_MARKS_CAP) == Some(true)))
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
        let cache = self.board_state();
        let open = (task_open(&cache.boards, &task), task_markable(&cache.boards, &task));
        drop(cache);
        if let Some((t, live)) = self.workflow_task(&task) {
            if !live
                || t["status"] == "done"
                || mark == Mark::Done
                || (mark.bits() & 1 != 0 && t["status"] != "in_progress")
            {
                return Err(MoltError::BadPayload("mark unavailable for task".into()));
            }
        } else {
            match open {
                (None, _) => return Err(MoltError::BadPayload(format!("unknown task {task}"))),
                (Some(false), _) => return Err(MoltError::BadPayload(format!("task closed: {task}"))),
                (_, Some(false)) => return Err(MoltError::BadPayload(format!("time conditional takes no mark: {task}"))),
                _ => {}
            }
        }
        if self.restore_in_flight() {
            return Err(MoltError::Engine(MARKS_WAIT_FOR_RESTORE.to_string()));
        }
        // A personal mark is authored by this seat alone. Offline members
        // receive the event through normal delivery when they return.
        let now = self.marks_now_ms();
        // a stamp from a clock that ran ahead and was corrected restarts here
        let last = if self.own_mark_n > now.saturating_add(AHEAD_MS) { 0 } else { self.own_mark_n };
        let n = now.max(last.saturating_add(1));
        self.record_mark(me, task, mark, n);
        Ok(Reply::Ack)
    }

    pub(crate) fn marks_due_after_restore(&self, peer: &str) -> bool {
        !self.board_marks.is_empty()
            && !self.delivery.marks_served.contains(peer)
            && self
                .delivery
                .accepted
                .get(peer)
                .is_some_and(|w| w.proof == molt_core::RestoreProof::Merge)
    }

    /// Re-send only this seat's active marks on catch-up. Preserve the
    /// original stamp so other peers discard the repeat without a wake.
    pub(crate) fn serve_restored_marks(&mut self, peer: &str, events: &mut Vec<WorkspaceEvent>) {
        if !self.marks_due_after_restore(peer) {
            return;
        }
        self.delivery.marks_served.insert(peer.to_owned());
        self.refresh_board_fold();
        let me = self.member();
        let now = self.presence_now();
        let Some(cache) = &self.board_cache else {
            return;
        };
        for (task, seats) in &self.board_marks {
            let Some(entry) = seats.get(&me).filter(|e| e.mark != Mark::None) else {
                continue;
            };
            let open = match &cache.workflows {
                Some(pool) => pool
                    .task(task, now, 0)
                    .is_some_and(|(_, live, state)| live && state != "done"),
                None => task_open(&cache.boards, task) == Some(true),
            };
            if open {
                events.push(WorkspaceEvent::TaskMarked {
                    task: task.clone(),
                    mark: entry.mark,
                    n: entry.n,
                });
            }
        }
    }

    /// A peer's mark: `from` is the authenticated sender, the only seat
    /// whose mark it can set. No fold is read here.
    pub(crate) fn wire_task_marked(&mut self, from: MemberId, task: String, mark: Mark, n: u64) {
        if !self.marks_live {
            self.marks_live = true;
            self.snapshot_to_disk();
        }
        if !valid_task_id(&task) || n == 0 {
            tracing::debug!(%from, %task, n, "task_mark=refused");
            return;
        }
        // the clamp `apply` will use: the envelope's own clock
        let e = arrived(mark, n, self.presence_now().saturating_mul(1000));
        if !is_newer(&self.board_marks, &task, &from, &e) {
            tracing::debug!(%from, %task, n, "task_mark=stale");
            return;
        }
        self.record_mark(from.clone(), task, mark, n);
        let gone = cap_seat(&mut self.board_marks, &from);
        if gone > 0 {
            tracing::debug!(%from, gone, "task_mark=capped");
            self.emit_session(SessionScope::Full);
        }
    }

    fn record_mark(&mut self, by: MemberId, task: String, mark: Mark, n: u64) {
        // stamped by the marks clock: `apply` clamps and dates by it
        let ts = self.presence_now();
        let env = self.make_env_at(by.clone(), ts, WorkspaceEvent::TaskMarked { task: task.clone(), mark, n });
        self.record(env);
        self.emit(Event::TaskMarked { task, by, mark });
    }

    /// The one place marks go besides the cap (compaction at `now`,
    /// seconds): closed tasks' marks once no applied block can still be
    /// swapped out, and orphans 14 days after they arrived here.
    pub(crate) fn compact_marks(&mut self, now: u64) -> usize {
        self.refresh_board_fold();
        let settled = self.chain.head.as_ref().map_or(true, |h| self.is_final(h.height));
        let gone = match self.board_cache.as_ref() {
            Some(c) => {
                if let Some(pool) = &c.workflows {
                    let before = self.board_marks.len();
                    if settled {
                        self.board_marks
                            .retain(|id, _| !matches!(pool.task(id, now, 0), Some((_, false, _) | (_, true, "done"))));
                    }
                    let closed = before - self.board_marks.len();
                    closed
                        + molt_core::board_marks::expire_unknown(
                            &mut self.board_marks,
                            now.saturating_mul(1000),
                            |id| pool.task(id, now, 0).is_some(),
                        )
                } else {
                    let closed = if settled { prune_terminal(&mut self.board_marks, &c.boards) } else { 0 };
                    closed + expire_orphans(&mut self.board_marks, &c.boards, now.saturating_mul(1000))
                }
            }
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
