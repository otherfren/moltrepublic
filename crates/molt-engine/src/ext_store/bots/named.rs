// SPDX-License-Identifier: GPL-3.0-or-later

//! What this seat named of each reply, for good: the beginning and each
//! part's result it held first. Its marks are made from this list alone.
//! It stands apart from the reply's records and goes to the disk with the
//! report that caused a choice.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bridge::{Report, Step};
use molt_core::ext_store::bots::{report_name, BotRecord, ByMachine};
use molt_net::ext_frames::Hash;
use serde::{Deserialize, Serialize};

use super::ground::Facts;
use super::{hash_of, marks, reports, Bots};
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::TOMB_SECS;
use crate::ext_store::Open;
use crate::State;

/// With so much in the list no reply comes in anew. Those in it go on: the most
/// the group has under way need another 1.2 MB, and the store's index has 8 MB
/// to spare.
const FULL: usize = 3_000_000;
/// How often a full list is told of.
const SAY_SECS: u64 = 3_600;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Choices {
    /// The head as the list began: of what was decided up to there this seat
    /// may have forgotten what it named, wherever a branch moves it later.
    above: u64,
    /// By the reply.
    of: BTreeMap<String, Choice>,
    /// When it last said that it is full.
    #[serde(skip)]
    said: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Choice {
    /// The proposal that decided it, and the height of its block.
    decided: Option<(u64, u64)>,
    begun: Option<String>,
    /// By the part.
    results: BTreeMap<u32, String>,
    /// This seat may have named what the list does not know: the reply was
    /// decided before the list began, or a mark says so.
    lost: bool,
    /// Since when neither the store nor the chain's group has the reply.
    gone: Option<u64>,
}

impl Choice {
    /// All it names, in order: up to the first part it names nothing of.
    fn list(&self) -> Vec<String> {
        let results = (0..).map_while(|part| self.results.get(&part));
        self.begun.iter().flat_map(|b| std::iter::once(b).chain(results.clone())).cloned().collect()
    }

    /// Takes what a mark of this seat says, where the list does not know it.
    fn hear(&mut self, said: &[String]) {
        let list = self.list();
        if said.iter().enumerate().all(|(n, name)| list.get(n) == Some(name)) {
            return;
        }
        self.lost = true;
        self.begun = said.first().cloned();
        self.results.extend((0..).zip(said.iter().skip(1).cloned()));
    }

    fn choose<'a>(&mut self, held: impl Iterator<Item = &'a ByMachine<Report>>) {
        let mut held: Vec<_> = held.map(|r| (r.said.at, report_name(r), &r.said.step)).collect();
        // of those that came while it could name none
        held.sort_unstable_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        for (_, name, step) in held {
            match step {
                Step::Begun { .. } => drop(self.begun.get_or_insert(name)),
                Step::Accepted { part, .. } | Step::Refused { part, .. } => drop(self.results.entry(*part).or_insert(name)),
                _ => {}
            }
        }
    }
}

impl Choices {
    /// What the mark on `reply` may name: of its list what is among the
    /// reports `held`, up to the first that is not.
    pub(super) fn list(&self, reply: &str, held: &BTreeSet<String>) -> Vec<String> {
        let list = self.of.get(reply).map(Choice::list).unwrap_or_default();
        list.into_iter().take_while(|name| held.contains(name)).collect()
    }

    /// Every report chosen of `reply`.
    pub(super) fn names(&self, reply: &str) -> impl Iterator<Item = &String> {
        self.of.get(reply).into_iter().flat_map(|c| c.begun.iter().chain(c.results.values()))
    }

    /// What it takes in the index, bytes.
    fn size(&self) -> usize {
        self.of.values().map(|c| 240 + 72 * (1 + c.results.len())).sum()
    }

    fn is_full(&self) -> bool {
        self.size() >= FULL
    }

    #[cfg(test)]
    pub(crate) fn has(&self, reply: &str) -> bool {
        self.of.contains_key(reply)
    }

    #[cfg(test)]
    pub(crate) fn drop_one(&mut self, reply: &str) {
        self.of.remove(reply).expect("in the list");
    }

    #[cfg(test)]
    pub(crate) fn fill(&mut self) {
        for n in 0..=FULL / 240 {
            self.of.insert(format!("{n:064x}"), Choice::default());
        }
    }
}

impl State {
    /// Brings the list of a reply up to date: by this seat's own mark, then by
    /// the reports it holds.
    pub(super) fn bots_choose(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        if o.shelf.meta.choices.is_none() {
            self.bots_choices_beat(o, f);
        }
        let (Some(e), Some(all)) = (o.shelf.root(id), o.shelf.meta.choices.as_ref()) else { return };
        let name = hex::encode(id);
        let old = all.of.get(&name);
        let raw: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
        let said = marks(&raw).find(|m| m.by == f.me).map(|m| m.released.as_slice()).unwrap_or_default();
        let (recs, _) = self.bots_fitting(f, o, e);
        let decided = self.decided_until(f, &recs, &name, &self.bots_proofs(f, &recs, &name, &e.life)).map(|(pid, _)| pid);
        let block = decided.and_then(|pid| Some((pid, self.bots_height(f, pid)?)));
        if old.is_none() && said.is_empty() && (all.is_full() || !o.shelf.meta.synced || block.is_none()) {
            return;
        }
        let forgot = block.is_some_and(|(_, h)| h <= all.above);
        let mut new = old.cloned().unwrap_or(Choice { lost: forgot, ..Choice::default() });
        new.hear(said);
        new.decided = block.or(new.decided);
        // set back to an older state it hears first what it had named
        if decided.is_some() && o.shelf.meta.synced && o.level && !new.lost && !o.unsure.contains(id) {
            new.choose(reports(&recs));
        }
        if old == Some(&new) {
            return;
        }
        if let Some(all) = o.shelf.meta.choices.as_mut() {
            all.of.insert(name, new);
        }
        o.shelf.touch();
    }

    /// A new list, as the head was at `above`.
    fn choices_from(&self, f: &Facts, above: u64) -> Choices {
        let old = f.g.replies.iter().filter_map(|(name, (pid, _))| {
            let height = self.bots_height(f, *pid).filter(|h| *h <= above)?;
            Some((name.clone(), Choice { decided: Some((*pid, height)), lost: true, ..Choice::default() }))
        });
        Choices { above, of: old.collect(), said: 0 }
    }

    /// Begins the list of a new store, and drops what no block can bring back:
    /// the reply is gone here, the group has forgotten it, and its block is
    /// final, or the height it had is and a tombstone's time went by.
    pub(super) fn bots_choices_beat(&self, o: &mut Open<Bots>, f: &Facts) {
        let mut all = match o.shelf.meta.choices.take() {
            Some(all) => all,
            None if o.shelf.meta.synced => {
                o.shelf.touch();
                self.choices_from(f, o.shelf.meta.settle_above)
            }
            None => return,
        };
        let before = all.of.len();
        let mut changed = false;
        all.of.retain(|name, c| {
            let gone = o.shelf.root(&hash_of(name)).is_none() && f.g.decided(name).is_none();
            let since = gone.then(|| c.gone.unwrap_or(f.now));
            changed |= since != c.gone;
            c.gone = since;
            let Some(since) = since else { return true };
            let late = f.now >= since.saturating_add(TOMB_SECS);
            !match c.decided {
                Some((pid, _)) if self.bots_applied(f, pid) != AppliedAt::Absent => self.bots_fixed(f, pid),
                Some((_, height)) => late && height <= self.bots_fire(f),
                // its block may still come
                None => false,
            }
        });
        if all.is_full() && f.now >= all.said.saturating_add(SAY_SECS) {
            all.said = f.now;
            tracing::warn!(replies = all.of.len(), "bots_choices=full");
        }
        if changed || all.of.len() != before {
            o.shelf.touch();
        }
        o.shelf.meta.choices = Some(all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(c: &Choice) -> Vec<String> {
        c.list()
    }

    fn report(at: u64, step: Step) -> ByMachine<Report> {
        ByMachine { said: Report { bot: "b1".into(), action: "ac".into(), at, step }, pk: "aa".into(), sig: String::new() }
    }

    fn accepted(part: u32) -> Step {
        Step::Accepted { part, reference: "1".into() }
    }

    #[test]
    fn a_choice_stays_and_a_list_has_no_gap() {
        let (first, other) = (report(5, Step::Begun { parts: vec![] }), report(1, Step::Begun { parts: vec![] }));
        let (one, third) = (report(6, accepted(0)), report(7, accepted(2)));
        let mut c = Choice::default();
        c.choose([&one, &third].into_iter());
        assert!(list(&c).is_empty(), "nothing before the beginning");
        c.choose([&first].into_iter());
        c.choose([&other, &first].into_iter());
        assert_eq!(list(&c), [report_name(&first), report_name(&one)]);
        let second = report(8, accepted(1));
        c.choose([&second].into_iter());
        assert_eq!(list(&c), [&first, &one, &second, &third].map(report_name));
    }

    /// What the seat forgot it takes from its mark, and marks itself.
    #[test]
    fn a_mark_of_before_is_heard() {
        let mut c = Choice { begun: Some("x".into()), ..Choice::default() };
        c.hear(&[]);
        c.hear(&["x".into()]);
        assert!(!c.lost);
        c.hear(&["x".into(), "y".into()]);
        assert!(c.lost);
        assert_eq!(list(&c), ["x", "y"]);
    }
}
