// SPDX-License-Identifier: GPL-3.0-or-later

//! The begun replies whose next part waits for more seats, for the members.

use molt_core::consulate::door::Stop;
use molt_core::ext_store::bots::BotRecord;
use molt_core::wake::WhyHere;

use super::{delivery_of, drafts, reports};
use crate::State;

/// A begun reply too few seats know of.
pub(crate) struct Waits {
    pub(crate) version: String,
    /// The time its `begun` names; without one, the earliest report's, or when
    /// it came here.
    pub(crate) since: u64,
    pub(crate) have: usize,
    pub(crate) need: usize,
    pub(crate) why_here: Option<WhyHere>,
}

impl State {
    /// The longest waiting first.
    pub(crate) fn bots_waiting_for_seats(&self) -> Vec<Waits> {
        let Some(o) = self.bots_open().filter(|o| o.is_current()) else { return Vec::new() };
        let f = self.bots_facts(0, Default::default(), self.presence_now());
        let waits = |e: &super::Entry| {
            let (recs, _) = self.bots_fitting(&f, o, e);
            let recs: Vec<&BotRecord> = recs.into_iter().collect();
            let version = drafts(&recs).next()?.version.clone();
            let d = delivery_of(&recs, &f.seats);
            let since = d.begun.as_ref().map(|b| b.1).or_else(|| reports(&recs).map(|r| r.said.at).min()).unwrap_or(e.life.since);
            match self.act(o, &f, &version)?.seats? {
                Stop::Seats { have, need } => Some(Waits { why_here: self.bots_why_here(&version), version, since, have, need }),
                _ => None,
            }
        };
        let mut all: Vec<Waits> = o.shelf.roots().filter(|(_, e)| e.life.closed.is_none()).filter_map(|(_, e)| waits(e)).collect();
        all.sort_by(|a, b| (a.since, &a.version).cmp(&(b.since, &b.version)));
        all
    }
}
