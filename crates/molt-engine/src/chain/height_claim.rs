// SPDX-License-Identifier: GPL-3.0-or-later

//! A peer can report a height before its blocks arrive. Ask the group for
//! the suffix and use answers to that request only at this verified head.

use std::collections::{BTreeMap, VecDeque};

use tokio::time::{Duration, Instant};

use super::*;

const GRACE: Duration = Duration::from_secs(20);
const FRESH: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct HeightClaims {
    since: BTreeMap<String, Stamp>,
    // The highest signed gap outside the catch-up buffer until we reach it.
    pub(super) beyond_buffer: Option<(String, u64)>,
    // At most two overlapping requests. Age from the ask, even for a delayed answer.
    asks: VecDeque<Stamp>,
    matching: BTreeMap<String, Match>,
    pub(super) retry_votes: bool,
}

#[derive(Clone, Copy)]
struct Stamp {
    at: Instant,
    seq: u64,
}

struct Match {
    ask: Stamp,
    seq: u64,
}

pub(crate) enum HeadLag {
    Level,
    Discounted(String),
    Checking(String, u64),
    Behind(String, u64),
}

impl HeadLag {
    pub(crate) fn blocker(self) -> Option<(String, u64)> {
        match self {
            Self::Behind(peer, height) | Self::Checking(peer, height) => Some((peer, height)),
            Self::Level | Self::Discounted(_) => None,
        }
    }
}

impl State {
    /// A tip swap changes the predecessor even when the height stays put.
    pub(super) fn set_verified_head(&mut self, head: ChainHead) {
        if self.chain.head.as_ref().map(|h| (h.height, &h.hash)) != Some((head.height, &head.hash)) {
            let first = Stamp { at: Instant::now(), seq: self.next_seq };
            let since = self.chain.peer_heights.iter()
                .filter(|(_, height)| **height > head.height)
                .map(|(peer, _)| (peer.clone(), first))
                .collect();
            let beyond_buffer = self.chain.height_claims.beyond_buffer.take()
                .filter(|(_, height)| *height > head.height);
            self.chain.height_claims = HeightClaims { since, beyond_buffer, ..Default::default() };
        }
        self.chain.head = Some(head);
    }

    pub(super) fn forget_height_claim(&mut self, member: &str) {
        let claims = &mut self.chain.height_claims;
        claims.since.remove(member);
        claims.matching.remove(member);
        // No answer from a new device can refer to an ask sent to its predecessor.
        claims.asks.clear();
    }

    pub(super) fn start_height_claim(&mut self, from: &str, height: u64) {
        if self.chain.head.as_ref().is_some_and(|h| height > h.height) {
            let first = Stamp { at: Instant::now(), seq: self.next_seq };
            self.chain.height_claims.since.entry(from.to_owned()).or_insert(first);
            self.chain.height_claims.matching.remove(from);
        }
    }

    /// Called only for a current head sample. A newer matching beacon can
    /// confirm the answer, but cannot extend its lifetime.
    pub(crate) fn note_height_answer(
        &mut self,
        from: &str,
        seq: u64,
        top: &molt_core::HeightHash,
        ask: Option<(u64, u64)>,
    ) {
        let Some(head) = &self.chain.head else { return };
        let claims = &mut self.chain.height_claims;
        if top.height != head.height || top.hash != head.hash {
            claims.matching.remove(from);
            return;
        }
        if let Some(answer) = claims.matching.get_mut(from) {
            answer.seq = seq;
        }
        let Some((request, _)) = ask.filter(|(_, h)| *h == head.height + 1) else { return };
        let Some(&ask) = claims.asks.iter().find(|s| s.seq == request) else { return };
        if claims.matching.get(from).map_or(true, |m| m.ask.seq < ask.seq) {
            claims.matching.insert(from.to_owned(), Match { ask, seq });
        }
    }

    fn matching_majority(&self, claimant: &str, head: &ChainHead) -> bool {
        let Some(&since) = self.chain.height_claims.since.get(claimant) else { return false };
        let now = Instant::now();
        if now.duration_since(since.at) < GRACE {
            return false;
        }
        let me = self.member();
        let need = usize::from(head.rule_m).max(head.identities.len() / 2 + 1);
        let matching = head.identities.iter().filter(|i| {
            let peer = &i.member;
            peer != &me && peer != claimant && !self.chain.diverged.contains_key(peer)
                && self.chain.height_claims.matching.get(peer).is_some_and(|m| {
                    m.ask.seq >= since.seq && now.duration_since(m.ask.at) < FRESH
                        && self.current_chain_frame(peer, m.seq)
                        && self.chain.peer_on_branch.get(peer).is_some_and(|(seq, h, hash, _)| {
                            *seq == m.seq && *h == head.height && *hash == head.hash
                        })
                })
        });
        1 + matching.count() >= need
    }

    /// One judgement for ordinary votes, seals, the catch-up and record fetches.
    pub(crate) fn head_lag(&self) -> HeadLag {
        let Some(head) = &self.chain.head else { return HeadLag::Level };
        let raw = self.furthest_peer_ahead();
        // A threshold-signed block remains evidence across a newer, lower report.
        let gap = self.chain.height_claims.beyond_buffer.clone().or_else(|| {
            let (&height, _) = self.chain.pending_blocks.last_key_value()?;
            let peer = self.chain.pending_from.get(&height)?;
            (height > head.height).then(|| (peer.clone(), height))
        });
        if let Some((peer, height)) = gap {
            let (peer, height) = raw.filter(|(_, h)| *h > height).unwrap_or((peer, height));
            return HeadLag::Behind(peer, height);
        }
        let Some((peer, height)) = raw else { return HeadLag::Level };
        if self.lock_mode(head.height + 1) == LockMode::Lock || self.peers_ahead().nth(1).is_some() {
            HeadLag::Behind(peer, height)
        } else if self.matching_majority(&peer, head) {
            HeadLag::Discounted(peer)
        } else {
            HeadLag::Checking(peer, height)
        }
    }

    /// A locked height takes an unsigned intent even while catching up.
    pub(super) fn head_holds_signature(&self, height: u64) -> bool {
        self.lock_mode(height) == LockMode::Free && self.head_lag().blocker().is_some()
    }

    /// Keep fetching while discounted. These asks are never fallback asks.
    pub(super) fn poll_height_claim(&mut self, head: u64, wall_now: u64) {
        if self.seat_stopped() || self.branch_abandoned() {
            return;
        }
        let next = head + 1;
        let peer = match self.head_lag() {
            HeadLag::Level => return,
            HeadLag::Behind(..) => {
                if self.chain.catchup_from.is_none() {
                    self.request_catchup(next);
                }
                return;
            }
            HeadLag::Checking(peer, _) => {
                if self.chain.catchup_from.is_none() {
                    self.open_catchup(next, wall_now);
                }
                peer
            }
            HeadLag::Discounted(peer) => peer,
        };
        let now = Instant::now();
        let first = Stamp { at: now, seq: self.next_seq };
        let since = *self.chain.height_claims.since.entry(peer).or_insert(first);
        let asks = &mut self.chain.height_claims.asks;
        asks.retain(|s| now.duration_since(s.at) < FRESH && s.seq >= since.seq);
        if asks.back().is_some_and(|s| now.duration_since(s.at) < FRESH / 2) {
            return;
        }
        if let Some(seq) = self.ask_turn(next) {
            self.chain.height_claims.asks.push_back(Stamp { at: now, seq });
        }
    }
}
