// SPDX-License-Identifier: GPL-3.0-or-later

//! N3: an old device stops on its own seat's restore. Stopping is
//! immediate; lifting it after a displacement waits for finality.

use super::*;

/// N3: the notice of a seat the chain anchors on another device.
pub(crate) const SEAT_RESTORED_ELSEWHERE: &str = "seat-restored-elsewhere";

impl State {
    /// N3: the chain anchors this seat on another key while this device's
    /// key anchored it on this branch (or is latched final), or a
    /// displacement of that restore is not final yet. Never without a
    /// transport key (loopback).
    pub(crate) fn seat_restored_elsewhere(&self) -> bool {
        self.anchored_elsewhere() || self.stop_held()
    }

    /// The seat does not speak from this device: its leaf was removed
    /// (final), or the chain anchors it elsewhere (N3).
    pub(crate) fn seat_stopped(&self) -> bool {
        self.delivery.evicted || self.seat_restored_elsewhere()
    }

    /// The refusal of a command that needs the group, `None` = it may run.
    pub(crate) fn seat_stop_error(&self) -> Option<MoltError> {
        if self.delivery.evicted {
            Some(MoltError::SeatEvicted)
        } else if self.seat_restored_elsewhere() {
            Some(MoltError::SeatRestoredElsewhere)
        } else {
            None
        }
    }

    fn anchored_elsewhere(&self) -> bool {
        let Some(mine) = self.device_nostr_pk() else {
            return false;
        };
        let me = self.member();
        self.working_nostr_pk(&me) != mine
            && (self.delivery.anchor_final == mine || self.anchored_on_record(&me, &mine, u64::MAX))
    }

    fn stop_held(&self) -> bool {
        let at = self.delivery.stop_held_at;
        at > 0 && self.nostr.is_some() && !self.is_final(at)
    }

    /// `pk` anchored `member` on this branch at or below `upto`: the
    /// founding, a cut, or a held block (a displaced one is not held).
    fn anchored_on_record(&self, member: &str, pk: &str, upto: u64) -> bool {
        self.anchors_on_record()
            .into_iter()
            .any(|(m, a, at)| m == member && a == pk && at.map_or(true, |h| h <= upto))
    }

    /// The height of the block that anchors `member` on `pk`; the chain's
    /// anchor height when a cut pruned it.
    fn anchoring_height(&self, member: &str, pk: &str) -> u64 {
        self.anchors_on_record()
            .into_iter()
            .filter_map(|(m, a, at)| (m == member && a == pk).then_some(at).flatten())
            .max()
            .unwrap_or_else(|| self.chain.blocks.first().map_or(0, |b| b.height))
    }

    /// N3 bookkeeping wherever the projection or the final height moves:
    /// the latch, the hold, and the edges (notice, mute, side channels).
    pub(crate) fn note_seat_restored_elsewhere(&mut self) {
        let before = (self.delivery.anchor_final.clone(), self.delivery.stop_held_at);
        if let Some(mine) = self.device_nostr_pk() {
            let me = self.member();
            // the latch only takes what no fork can displace
            if self.delivery.anchor_final != mine && self.anchored_on_record(&me, &mine, self.fire_height()) {
                self.delivery.anchor_final = mine;
            }
            if self.anchored_elsewhere() {
                self.delivery.stop_held_at = self.anchoring_height(&me, &self.working_nostr_pk(&me));
            } else if self.delivery.stop_held_at > 0 && self.is_final(self.delivery.stop_held_at) {
                self.delivery.stop_held_at = 0;
            }
        }
        if before != (self.delivery.anchor_final.clone(), self.delivery.stop_held_at) {
            if let Some(a) = self.active.as_ref() {
                a.handle.save_seat_stop(self.delivery.anchor_final.clone(), self.delivery.stop_held_at);
            }
        }
        let now = self.seat_restored_elsewhere();
        if now == self.delivery.restored_elsewhere {
            return;
        }
        self.delivery.restored_elsewhere = now;
        if now {
            let anchor = self.working_nostr_pk(&self.member());
            tracing::warn!(anchor = %anchor.get(..8).unwrap_or(&anchor), "seat_restored_elsewhere");
            // the eviction is final and keeps its notice
            if !self.delivery.evicted {
                self.session.notice = SEAT_RESTORED_ELSEWHERE.to_string();
            }
            for d in &mut self.recovery.rekey_deliveries {
                if let Some(task) = d.task.take() {
                    task.abort();
                }
            }
            // a link minted here would restore a seat this device no longer holds
            let spent = self.recovery.tickets.len();
            self.recovery.tickets.clear();
            self.recovery.anchor_first.clear();
            if spent > 0 {
                tracing::info!(spent, "recovery_tickets=spent reason=seat_restored_elsewhere");
            }
        } else {
            tracing::info!("seat_restored_elsewhere=lifted");
            if self.session.notice == SEAT_RESTORED_ELSEWHERE {
                self.session.notice.clear();
            }
            self.restart_rekey_deliveries();
            self.resume_after_chain_write();
            self.resign_standing_approvals();
        }
        self.push_outbox_reach();
        self.emit_session(SessionScope::Full);
    }

    /// A cut is final: a block below it that anchored this seat on this
    /// device's key latches before the cut prunes it.
    pub(crate) fn latch_pruned_anchor(&mut self, below: u64) -> bool {
        let Some(mine) = self.device_nostr_pk() else {
            return self.anchor_saved_before_cut();
        };
        let me = self.member();
        let pruned = self
            .anchors_on_record()
            .into_iter()
            .any(|(m, a, at)| m == me && a == mine && at.is_some_and(|h| h < below));
        if pruned && self.delivery.anchor_final != mine {
            self.delivery.anchor_final = mine;
            if let Some(a) = self.active.as_ref() {
                a.handle.save_seat_stop(self.delivery.anchor_final.clone(), self.delivery.stop_held_at);
            }
        }
        self.anchor_saved_before_cut()
    }

    /// A latch from an earlier beat may still be waiting for the disk.
    pub(crate) fn anchor_saved_before_cut(&self) -> bool {
        self.delivery.anchor_final.is_empty() || self.active.as_ref().map_or(true, |a| {
            a.handle.confirm_anchor_blocking(self.delivery.anchor_final.clone())
        })
    }

    /// At open the stop is derived again from the chain and the latch.
    pub(crate) fn note_seat_restored_at_open(&mut self) {
        self.delivery.restored_elsewhere = false;
        self.note_seat_restored_elsewhere();
    }
}
