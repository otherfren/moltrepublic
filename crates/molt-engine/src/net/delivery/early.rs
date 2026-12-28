// SPDX-License-Identifier: GPL-3.0-or-later

//! Local evidence of applied, still owed frames. Only a chain of own
//! predecessors proves the spaces between its endpoints contain no debt.

use super::*;
use crate::net::decision_line::Verdict;
use std::collections::BTreeMap;

const RANGE_LIMIT: usize = 1024;
const REACTION_LIMIT: usize = 256;

pub(in crate::net) struct EarlyPlan {
    replace: std::ops::Range<usize>,
    range: (u64, u64, u64),
}

#[derive(Default, Debug, Clone)]
pub(in crate::net) struct EarlyRanges(pub(super) Vec<(u64, u64, u64)>);

fn contains(ranges: &[(u64, u64, u64)], seq: u64) -> bool {
    let i = ranges.partition_point(|&(_, _, last)| last < seq);
    ranges.get(i).is_some_and(|&(_, first, _)| first <= seq)
}

pub(in crate::net) fn here(w: &molt_core::AcceptedWindow, seq: u64) -> bool {
    w.is_accepted(seq) || contains(&w.early, seq)
}

impl EarlyRanges {
    pub(super) fn contains(&self, seq: u64) -> bool {
        contains(&self.0, seq)
    }

    fn connected(mut end: u64, prev: u64, ahead: &BTreeMap<u64, u64>) -> bool {
        while end < prev {
            let Some(&next) = ahead.get(&end) else { break };
            if next <= end {
                break;
            }
            end = next;
        }
        end == prev
    }

    // An accepted link can complete a chain between two early ranges.
    pub(super) fn merge(&mut self, ahead: &BTreeMap<u64, u64>) {
        self.0.dedup_by(|right, left| {
            if !Self::connected(left.2, right.0, ahead) {
                return false;
            }
            left.2 = right.2;
            true
        });
    }

    // Plan just the two neighbours. At capacity the beat may have to
    // check many held frames before finding one that fits.
    fn adding(&self, prev: u64, seq: u64, ahead: &BTreeMap<u64, u64>, limit: usize) -> Option<EarlyPlan> {
        if prev == 0 || prev >= seq {
            return None;
        }
        let i = self.0.partition_point(|&(_, _, last)| last <= prev);
        let mut replace = i..i;
        let mut range = (prev, seq, seq);
        if i > 0 && Self::connected(self.0[i - 1].2, prev, ahead) {
            replace.start -= 1;
            range = (self.0[i - 1].0, self.0[i - 1].1, seq);
        }
        if let Some(&(next_prev, _, last)) = self.0.get(i) {
            if next_prev < seq {
                return None;
            }
            if Self::connected(seq, next_prev, ahead) {
                replace.end += 1;
                range.2 = last;
            }
        }
        if replace.is_empty() && self.0.len() >= limit {
            return None;
        }
        Some(EarlyPlan { replace, range })
    }
}

impl SenderHold {
    pub(super) fn waiting(&self) -> bool {
        !self.held.is_empty() || !self.early.0.is_empty()
    }

    pub(super) fn predecessors(&self) -> impl Iterator<Item = u64> + '_ {
        self.ahead.keys().copied().chain(self.early.0.iter().map(|r| r.0))
    }
}

impl State {
    // An id-only park would be lost on restart. A pending decision line
    // also lives only in memory until its decision arrives.
    fn may_apply_early(&self, env: &EventEnvelope) -> bool {
        use WorkspaceEvent::*;
        let open = |id: &molt_core::ProposalId| {
            self.is_chain_governed() && self.proposals.get(&id.0).is_some_and(|p| p.state == molt_core::ProposalState::Proposed)
        };
        match &env.body {
            Chat(m) => {
                !m.id.is_nil() && !self.chat_squats_voted_share(m)
                    && self.decision_summary_owner(m).map_or(true, |(proposal, declined)| {
                        matches!(self.decision_line_verdict(m, proposal, declined), Verdict::Genuine)
                    })
            }
            ChatRead { .. } => true,
            ChatReacted { id: Some(id), op: Some(_), emoji, .. } => {
                self.chat_pos.contains_key(id) && crate::chat::sanitize_emoji(emoji).is_some()
                    && self.delivery.accepted.get(&env.by).is_some_and(|w| {
                        w.early_reactions.len() < REACTION_LIMIT || w.early_reactions.iter().any(|(m, _)| m == id)
                    })
            }
            ChatDeleted { id: Some(id), .. } | FileRemoved { id: Some(id), .. } => self.chat_pos.contains_key(id),
            Approved { id, height, sig, .. } => open(id) && !sig.is_empty()
                && self.chain.head.as_ref().is_some_and(|h| h.height.checked_add(1) == Some(*height)),
            Declined { id, by, .. } => open(id) && !self.decline_would_shed(id.0, by),
            _ => false,
        }
    }

    pub(super) fn early_plan(&self, hold: &SenderHold, env: &EventEnvelope) -> Option<EarlyPlan> {
        if env.seq <= hold.frontier || env.prev_seq == 0 || !order_sensitive(&env.body) {
            return None;
        }
        let limit = self.drop_seam.early_limit.load(std::sync::atomic::Ordering::Relaxed)
            .checked_sub(1).unwrap_or(RANGE_LIMIT).min(RANGE_LIMIT);
        let plan = hold.early.adding(env.prev_seq, env.seq, &hold.ahead, limit)?;
        self.may_apply_early(env).then_some(plan)
    }

    pub(in crate::net) fn note_early(&mut self, from: &MemberId, plan: EarlyPlan) {
        let now = self.presence_now();
        let Some(h) = self.delivery.inbound.get_mut(from) else { return };
        h.early.0.splice(plan.replace, [plan.range]);
        h.since.get_or_insert(now);
        if plan.range.0 <= h.frontier {
            h.raise(h.frontier);
        }
        self.store_frontier(from);
    }

    // The target or card may have arrived from another seat, or a range
    // may have joined. Recheck each held frame at most once on this beat.
    pub(super) fn retry_early(&mut self, from: &MemberId) {
        let mut after = 0;
        while let Some(h) = self.delivery.inbound.get(from) {
            let Some((seq, plan)) = h.held.range(after + 1..).find_map(|(&seq, (env, _))| {
                self.early_plan(h, env).map(|plan| (seq, plan))
            }) else { break };
            if self.active.as_ref().is_some_and(|a| a.handle.log_full()) {
                break;
            }
            let Some(h) = self.delivery.inbound.get_mut(from) else { break };
            let Some((env, bytes)) = h.held.remove(&seq) else { break };
            h.bytes -= bytes;
            let _ = self.deliver_with_range(from.clone(), env, Some(plan));
            after = seq;
        }
    }

    // Any unowed frames inside the range must run before it marks their bits.
    pub(super) fn join_early(&mut self, from: &MemberId) {
        let now = self.presence_now();
        let Some(h) = self.delivery.inbound.get_mut(from) else { return };
        let n = h.early.0.partition_point(|&(_, _, last)| last <= h.frontier);
        if n == 0 {
            return;
        }
        let Some(w) = self.delivery.accepted.get_mut(from) else { return };
        for (_, first, last) in h.early.0.drain(..n) {
            w.accept_range(first, last);
        }
        self.delivery.ack_due.entry(from.clone()).or_insert(now + ACK_DEBOUNCE_SECS);
        self.store_frontier(from);
    }
}
