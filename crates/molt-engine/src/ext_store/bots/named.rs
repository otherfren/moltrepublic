// SPDX-License-Identifier: GPL-3.0-or-later

//! What this seat named of each reply, for good: the beginning and each
//! part's result it held first. Its marks are made from this list alone.
//! It stands apart from the reply's records and goes to the disk with the
//! report that caused a choice. Each list has an id drawn at random, and a
//! draft carries those its writer knew: one that carries this list's id was
//! written after the list began, so nothing named of it was forgotten.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bridge::{Report, Step};
use molt_core::consulate::door::REPLY_WAIT_MAX;
use molt_core::ext_store::bots::{memory_root, report_name, step_of, BotRecord, ByMachine, Memory, ReplyText};
use molt_core::ext_store::{ClosedKind, Mark};
use molt_core::wake::WhyHere;
use molt_core::MemberId;
use molt_storage::identity_sign;
use molt_net::ext_frames::Hash;
use serde::{Deserialize, Serialize};

use super::ground::Facts;
use super::{drafts, hash_of, is_agreed, marks, reports, Bots};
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
    /// Its id, 32 hex, drawn as it was made. Never empty but in a list that
    /// was not made yet.
    id: String,
    /// The latest writing time among the entries that went: a reply up to it
    /// that is not in the list may have been.
    floor: u64,
    /// By the reply.
    of: BTreeMap<String, Choice>,
    /// When it last said that it is full.
    #[serde(skip)]
    said: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Choice {
    /// When the reply was written.
    at: u64,
    begun: Option<String>,
    /// By the part.
    results: BTreeMap<u32, String>,
    /// It names nothing more: a mark says that this seat named what the list
    /// does not know, or its names were dropped.
    lost: bool,
    /// The reply was delivered.
    over: bool,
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

    /// Whether it has a name for the place of each of `held`.
    fn knows_all<'a>(&self, mut held: impl Iterator<Item = &'a ByMachine<Report>>) -> bool {
        held.all(|r| match step_of(&r.said.step) {
            (1, _) => self.begun.is_some(),
            (2 | 3, part) => self.results.contains_key(&part),
            _ => true,
        })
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
    pub(crate) fn names(&self, reply: &str) -> impl Iterator<Item = &String> {
        self.of.get(reply).into_iter().flat_map(|c| c.begun.iter().chain(c.results.values()))
    }

    /// Whether seat `me` wrote nothing of `draft` into a list it lost.
    fn is_after(&self, draft: &ReplyText, me: &str) -> bool {
        !self.id.is_empty() && draft.lists.get(me) == Some(&self.id)
    }

    /// Why the reply `draft` that is not in the list stays out of it.
    fn shut(&self, draft: &ReplyText, me: &str) -> Option<WhyHere> {
        if !self.is_after(draft, me) || draft.at <= self.floor {
            return Some(WhyHere::MemoryLost);
        }
        self.is_full().then_some(WhyHere::Full)
    }

    /// What it takes in the index, bytes.
    fn size(&self) -> usize {
        self.of.values().map(|c| 240 + 72 * (usize::from(c.begun.is_some()) + c.results.len())).sum()
    }

    fn is_full(&self) -> bool {
        self.size() >= FULL
    }

    #[cfg(test)]
    pub(crate) fn has(&self, reply: &str) -> bool {
        self.of.contains_key(reply)
    }

    #[cfg(test)]
    pub(crate) fn floor(&self) -> u64 {
        self.floor
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub(crate) fn drop_one(&mut self, reply: &str) {
        self.of.remove(reply).expect("in the list");
    }

    #[cfg(test)]
    pub(crate) fn fill(&mut self) {
        for n in 0..=FULL / 240 {
            self.of.insert(format!("{n:064x}"), Choice { at: u64::MAX, ..Choice::default() });
        }
    }
}

impl State {
    /// Brings the list of a reply up to date: by this seat's own mark, then by
    /// the reports it holds.
    pub(super) fn bots_choose(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        let raw: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
        let Some(draft) = drafts(&raw).next() else { return };
        let name = hex::encode(id);
        let none = Choices::default();
        let all = o.shelf.meta.choices.as_ref().unwrap_or(&none);
        let old = all.of.get(&name);
        let mut new = old.cloned().unwrap_or(Choice { at: draft.at, ..Choice::default() });
        new.hear(marks(&raw).find(|m| m.by == f.me).map(|m| m.released.as_slice()).unwrap_or_default());
        let (recs, _) = self.bots_fitting(f, o, e);
        let is_decided = || self.decided_until(f, &recs, &name, &self.bots_proofs(f, &recs, &name, &e.life)).is_some();
        let is_open = old.is_some() || all.shut(draft, &f.me).is_none();
        if is_open && !new.lost && o.met && !o.is_fetching(id) && is_decided() {
            // of another machine only what a majority vouches for already
            new.choose(reports(&recs).filter(|r| f.g.runs(r) || is_agreed(&recs, &f.seats, r)));
        }
        new.over = new.begun.is_some() && e.life.closed.is_some_and(|c| c.kind == ClosedKind::Sent);
        if old == Some(&new) || old.is_none() && new.begun.is_none() && new.results.is_empty() {
            return;
        }
        o.shelf.meta.choices.get_or_insert_with(Choices::default).of.insert(name, new);
        o.shelf.touch();
    }

    /// A mark this seat signed once says what it named, also where a later one
    /// or none has its place.
    pub(super) fn bots_heard(&self, o: &mut Open<Bots>, m: &Mark, now: u64) {
        if m.by != self.member() || m.released.is_empty() {
            return;
        }
        let id = hash_of(&m.request);
        let written = |h: &BotRecord| if let BotRecord::Reply(r) = h { Some(r.at) } else { None };
        let here = o.shelf.root(&id).is_some();
        let at = o.shelf.root(&id).and_then(|e| e.records().find_map(|h| written(&h.rec))).unwrap_or(now);
        let all = o.shelf.meta.choices.get_or_insert_with(Choices::default);
        let c = all.of.entry(hex::encode(id)).or_insert(Choice { at, ..Choice::default() });
        if c.over && c.lost && !here {
            // delivered and gone: its names were dropped, and it takes no other
            return;
        }
        let was = c.clone();
        c.hear(&m.released);
        if *c != was {
            o.shelf.touch();
        }
    }

    /// Why this seat names nothing of reply `version`, where something keeps
    /// it from that.
    pub(crate) fn bots_why_here(&self, version: &str) -> Option<WhyHere> {
        let o = self.bots_open()?;
        let e = o.shelf.root(&hash_of(version))?;
        let raw: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
        let draft = drafts(&raw).next()?;
        let none = Choices::default();
        let all = o.shelf.meta.choices.as_ref().unwrap_or(&none);
        match all.of.get(version) {
            Some(c) => (c.lost && !c.knows_all(reports(&raw))).then_some(WhyHere::MemoryLost),
            None => all.shut(draft, &self.member()),
        }
    }

    /// Whether a reply of `recs` was written after this seat's list began.
    pub(super) fn bots_knows_list(&self, o: &Open<Bots>, recs: &[&BotRecord]) -> bool {
        let me = self.member();
        o.shelf.meta.choices.as_ref().is_some_and(|c| drafts(recs).next().is_some_and(|d| c.is_after(d, &me)))
    }

    /// The list each seat has now, as far as they are known here.
    pub(in crate::ext_store) fn bots_lists(&self, o: &Open<Bots>) -> BTreeMap<MemberId, String> {
        let said = |seat: &String| memory_of(o, seat).map(|m| m.list.clone());
        let mut all: BTreeMap<_, _> = self.roster().into_iter().filter_map(|m| said(&m).map(|l| (m, l))).collect();
        if let Some(own) = o.shelf.meta.choices.as_ref().filter(|c| !c.id.is_empty()) {
            all.insert(self.member(), own.id.clone());
        }
        all
    }

    /// Makes the list of a store that has none, and tells the others its id:
    /// above any other they may still have of this seat.
    pub(super) fn bots_list_begins(&self, o: &mut Open<Bots>) {
        let Some(sk) = self.identity_sk.as_ref() else { return };
        if o.shelf.meta.choices.as_ref().map_or(true, |c| c.id.is_empty()) {
            let mut id = [0; 16];
            if getrandom::getrandom(&mut id).is_err() {
                return;
            }
            o.shelf.meta.choices.get_or_insert_with(Choices::default).id = hex::encode(id);
            o.shelf.touch();
            tracing::info!("bots_choices=begun");
        }
        let (me, list) = (self.member(), o.shelf.meta.choices.as_ref().map(|c| c.id.clone()).unwrap_or_default());
        let said = memory_of(o, &me);
        if said.is_some_and(|m| m.list == list) {
            return;
        }
        let n = said.map_or(1, |m| m.n.saturating_add(1));
        let mut m = Memory { by: me, list, n, sig: String::new() };
        m.sig = identity_sign(sk, &m.signed_bytes(&self.republic_id()));
        let rec = BotRecord::Memory(m);
        let hash = o.shelf.name(&rec);
        match self.bots_place(o, &rec, self.presence_now(), false) {
            Ok(_) => o.broadcast_mark(hash),
            Err(why) => tracing::warn!(?why, "bots_memory=refused"),
        }
    }

    /// Lets go what can begin no more. Whatever comes back of it later was
    /// written before the floor.
    pub(super) fn bots_choices_beat(&self, o: &mut Open<Bots>, now: u64) {
        let retention = self.consulate_retention(&mut o.shelf);
        let Some(mut all) = o.shelf.meta.choices.take() else { return };
        let mut changed = false;
        let Choices { floor, of, .. } = &mut all;
        of.retain(|name, c| {
            if o.shelf.root(&hash_of(name)).is_some() {
                return true;
            }
            if c.over && c.begun.is_some() {
                *c = Choice { at: c.at, lost: true, over: true, ..Choice::default() };
                changed = true;
            }
            let stays = now < c.at.saturating_add(REPLY_WAIT_MAX).saturating_add(retention);
            if !stays {
                *floor = (*floor).max(c.at);
                changed = true;
            }
            stays
        });
        if all.is_full() && now >= all.said.saturating_add(SAY_SECS) {
            all.said = now;
            tracing::warn!(replies = all.of.len(), "bots_choices=full");
        }
        if changed {
            o.shelf.touch();
        }
        o.shelf.meta.choices = Some(all);
    }
}

/// What a seat last said of its list.
fn memory_of<'a>(o: &'a Open<Bots>, seat: &str) -> Option<&'a Memory> {
    let e = o.shelf.root(&hash_of(&memory_root(seat)))?;
    e.records().find_map(|h| if let BotRecord::Memory(m) = &h.rec { Some(m) } else { None })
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
