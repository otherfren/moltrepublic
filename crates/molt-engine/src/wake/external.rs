// SPDX-License-Identifier: GPL-3.0-or-later

//! The wake reason `external` (`docs_archive/consulate/consulate.md`, `docs_archive/diplomacy/diplomacy.md`): what comes from
//! outside the republic wakes a seat only where its member asked for it,
//! under an interval and a daily budget of its own.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::ConsulateRefusal;
use molt_core::wake::{is_external_vote, WakeAction, EXTERNAL_REASON};
use molt_core::{ProposalState, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use crate::State;

/// The key that carries the budget of `external` among the fired ones.
pub(super) const KEY: &str = "external:";
const DAY: u64 = 86_400;
/// A longer list helps nobody; the lists have the rest.
const PARTNER_ROWS: usize = 50;

/// What a kind of run has used up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Budget {
    /// The last one (unix seconds; 0 = none).
    last: u64,
    /// So many on that UTC day.
    count: u64,
}

impl Budget {
    /// Takes the budget out of the saved keys.
    pub(super) fn take_from(keys: &mut BTreeSet<String>, name: &str) -> Self {
        let read = |k: &String| {
            let (last, count) = k.strip_prefix(name)?.split_once(':')?;
            Some(Self { last: last.parse().ok()?, count: count.parse().ok()? })
        };
        let found = keys.iter().filter_map(read).max_by_key(|b| (b.last, b.count)).unwrap_or_default();
        keys.retain(|k| !k.starts_with(name));
        found
    }

    pub(crate) fn key(self, name: &str) -> Option<String> {
        (self.last > 0).then(|| format!("{name}{}:{}", self.last, self.count))
    }

    pub(crate) fn used(self, now: u64) -> u64 {
        if self.last / DAY == now / DAY { self.count } else { 0 }
    }

    /// The saved count did not read: nothing more on that UTC day.
    pub(crate) fn unreadable(now: u64) -> Self {
        Self { last: now, count: u64::MAX }
    }

    pub(crate) fn is_unreadable(self, now: u64) -> bool {
        self.used(now) == u64::MAX
    }

    /// Whether it counts that UTC day.
    pub(crate) fn is_of(self, now: u64) -> bool {
        self.used(now) > 0
    }

    pub(crate) fn admits(self, now: u64, rest: u64, max: u64) -> bool {
        // a clock set back does not hold the wake for longer than the day
        let rested = self.last == 0 || self.last > now || now - self.last >= rest;
        rested && self.used(now) < max
    }

    pub(crate) fn spend(self, now: u64) -> Self {
        Self { last: now, count: self.used(now) + 1 }
    }
}

impl State {
    /// Whether this seat's member wants to be woken by, and told of, what
    /// comes from outside.
    fn wants_external(&self) -> bool {
        self.session.settings.wake_on.iter().any(|r| r == EXTERNAL_REASON)
    }

    /// Whether card `id` is a vote from outside this seat can cast now.
    pub(crate) fn external_vote_waits(&self, id: u64) -> bool {
        self.proposals.get(&id).is_some_and(|p| {
            is_external_vote(p.surface, &p.payload)
                && self.waits_on(id, p, &self.member())
                && (p.surface == Surface::Diplomacy && self.diplomacy_moot(&p.payload).is_none() && self.partner_vote_passed(&p.payload)
                    || p.payload.get("request").and_then(Value::as_str).is_some_and(|r| self.ext_request_open(r) && self.quotes_passed(r))
                    || self.bots_vote_waits(p.surface, &p.payload))
        })
    }

    /// Whether a vote on a bot's customer may be shown: each message behind it
    /// is open and passed the check, and what it decides on is here.
    fn bots_vote_waits(&self, surface: Surface, payload: &Value) -> bool {
        if surface != Surface::Consulate || !self.bots_enabled() {
            return false;
        }
        let (events, open) = (crate::ext_store::bots::events_of(payload), self.bots_events_open());
        let reply = payload.get("op").and_then(Value::as_str) == Some("reply");
        (reply || !events.is_empty())
            && events.iter().all(|e| open.contains_key(e) && self.check_passed(e))
            && self.ext_sign_blocker(payload) != Some(ConsulateRefusal::ContentAwaited)
    }

    /// The customers' messages that wait and may be read, with their times:
    /// each customer's in their order, the customers by turns.
    fn events_waiting(&self) -> Vec<(String, String, u64)> {
        let mut open = self.bots_events_open();
        for p in self.proposals.values().filter(|p| p.state == ProposalState::Proposed && p.surface == Surface::Consulate) {
            for e in crate::ext_store::bots::events_of(&p.payload) {
                open.remove(&e);
            }
        }
        open.retain(|id, _| self.check_passed(id));
        let mut theirs: BTreeMap<String, Vec<(String, crate::ext_store::bots::OpenEvent)>> = BTreeMap::new();
        for (id, e) in open {
            theirs.entry(e.customer.clone()).or_default().push((id, e));
        }
        let mut turns = Vec::new();
        for (customer, mut all) in theirs {
            all.sort_by(|a, b| a.1.said.cmp(&b.1.said));
            let first = all.iter().map(|(_, e)| e.since).min();
            turns.extend(all.into_iter().enumerate().map(|(turn, (id, e))| ((turn, first, customer.clone()), (id, customer.clone(), e.since))));
        }
        turns.sort();
        turns.into_iter().map(|(_, e)| e).collect()
    }

    /// [`Self::external_news`] for the bots' store.
    pub(crate) fn external_events(&mut self, news: &BTreeSet<Hash>) {
        let came = |id: &str| news.contains(&crate::ext_store::shelf::hash_of(id));
        // a card may have come before what it decides on
        let about = |payload: &Value| {
            crate::ext_store::bots::events_of(payload).iter().any(|e| came(e))
                || payload.get("op").and_then(Value::as_str) == Some("reply") && payload.get("version").and_then(Value::as_str).is_some_and(came)
        };
        let mut cards = self.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate);
        if self.events_waiting().iter().any(|(id, ..)| came(id)) || cards.any(|(id, p)| about(&p.payload) && self.external_vote_waits(*id)) {
            self.wake_trigger(EXTERNAL_REASON, "");
        }
    }

    /// The `read_actions` entries for requests; none unless asked for.
    pub(crate) fn external_requests(&self) -> Vec<WakeAction> {
        if !self.wants_external() {
            return Vec::new();
        }
        let voted: BTreeSet<&str> = self
            .proposals
            .values()
            .filter(|p| p.state == ProposalState::Proposed && is_external_vote(p.surface, &p.payload))
            .filter_map(|p| p.payload.get("request").and_then(Value::as_str))
            .collect();
        let mut open = self.ext_requests_open();
        open.retain(|r| (r.cancel || !voted.contains(r.id.as_str())) && self.check_passed(&r.id));
        open.sort_by(|a, b| (a.since, &a.id).cmp(&(b.since, &b.id)));
        let mut out: Vec<WakeAction> = open.into_iter().map(|r| WakeAction::Request { request: r.id, customer: None, since: r.since }).collect();
        let events = self.events_waiting().into_iter().take(PARTNER_ROWS);
        out.extend(events.map(|(request, customer, since)| WakeAction::Request { request, customer: Some(customer), since }));
        out.extend(self.partner_news().into_iter().take(PARTNER_ROWS).map(|(_, a)| a));
        out
    }

    /// The `read_actions` entries for replies that wait for seats. They wake
    /// nobody: no vote helps them.
    pub(super) fn external_waits(&self) -> Vec<WakeAction> {
        if !self.wants_external() {
            return Vec::new();
        }
        let waits = self.bots_waiting_for_seats().into_iter().take(PARTNER_ROWS);
        waits.map(|w| WakeAction::WaitingForSeats { reply: w.version, have: w.have, need: w.need, since: w.since, why_here: w.why_here }).collect()
    }

    /// The store has something new of a partner: wake if it waits for this
    /// seat.
    pub(crate) fn partner_woke(&mut self, news: &BTreeSet<Hash>) {
        let news = self.partner_shown(news);
        if self.partner_news().iter().any(|(root, _)| news.contains(root)) {
            self.wake_trigger(EXTERNAL_REASON, "");
        }
    }

    /// Whether a vote is listed: one from outside only when asked for.
    pub(super) fn lists_vote(&self, id: u64, external: bool) -> bool {
        !external || (self.wants_external() && self.external_vote_waits(id))
    }

    /// The store has new requests or withdrawals, or one passed the check: wake
    /// if one is still open and may be read.
    pub(crate) fn external_news(&mut self, news: &BTreeSet<Hash>) {
        let open = self.ext_requests_open();
        if open.iter().any(|r| news.iter().any(|h| hex::encode(h) == r.id) && self.check_passed(&r.id)) {
            // no member is behind it: `MOLT_WAKE_BY` stays as it is
            self.wake_trigger(EXTERNAL_REASON, "");
        }
    }

    /// Whether a pending `external` may fire now; one with nothing left to
    /// act on is dropped.
    pub(super) fn external_due(&mut self, now: u64) -> bool {
        let s = &self.session.settings;
        let (rest, max) = (s.wake_external_min_interval_secs, s.wake_external_daily_max);
        if !self.wake.pending.contains(EXTERNAL_REASON) || now < self.wake.external_failed.1 || !self.wake.budget.admits(now, rest, max) {
            return false;
        }
        let ids: Vec<u64> = self.proposals.keys().copied().collect();
        let left = self.wants_external()
            && (ids.into_iter().any(|id| self.external_vote_waits(id)) || !self.external_requests().is_empty());
        if !left {
            self.wake.pending.remove(EXTERNAL_REASON);
            self.drop_owed();
        }
        left
    }

    /// Counts one `external` wake, saved before it runs.
    pub(super) fn external_spend(&mut self, now: u64) {
        self.wake.budget = self.wake.budget.spend(now);
        self.save_fired();
    }
}
