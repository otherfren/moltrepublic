// SPDX-License-Identifier: GPL-3.0-or-later

//! What the records of a root and the chain mean together: whether it is
//! closed, and when it goes.

use std::collections::BTreeSet;

use molt_core::ext_store::bots::{report_name, BotRecord, REDEMPTION_SECS};
use molt_core::ext_store::{Closed, ClosedKind, Mark};
use molt_net::ext_frames::Hash;
use molt_storage::identity_sign;

use super::super::consulate::{CARDLESS_SECS, LATE_SECS};
use super::ground::Facts;
use super::{delivery_of, drafts, hash_of, intakes, is_off, kind_of, marks, reports, whose, Bots, End, Kind, Life, Proof};
use crate::ext_store::shelf::{Slot, StoreRecord, Tomb};
use crate::ext_store::Open;
use crate::State;

const DECISIONS: &[ClosedKind] = &[ClosedKind::Answer, ClosedKind::Discard];

/// Why a root is closed by what is known now.
#[derive(Clone, Copy)]
pub(super) struct Why {
    pub(super) kind: ClosedKind,
    /// The block that did it; `None`: no block, or on the word of others.
    pid: Option<u64>,
    /// This seat knows it by itself.
    own: bool,
    /// Nobody ever put it to the vote: it goes at once.
    cardless: bool,
}

impl Why {
    fn own(kind: ClosedKind, pid: Option<u64>) -> Self {
        Self { kind, pid, own: true, cardless: false }
    }

    fn word(kind: ClosedKind) -> Self {
        Self { own: false, ..Self::own(kind, None) }
    }
}

/// Puts a proof in the place of the one of its kind.
fn keep(proofs: &mut Vec<Proof>, p: Proof) {
    proofs.retain(|x| x.generation != p.generation);
    proofs.push(p);
}

impl State {
    /// The proofs of a root with what the chain shows now.
    pub(super) fn bots_proofs(&self, f: &Facts, recs: &[&BotRecord], name: &str, life: &Life) -> Vec<Proof> {
        let mut proofs = life.proofs.clone();
        let until = |version: &str| f.g.replies.get(version).map_or(0, |(_, r)| r.until);
        if let Some((pid, version)) = f.g.closings.get(name) {
            let until = version.as_ref().map_or(0, |v| until(v));
            keep(&mut proofs, Proof { pid: *pid, generation: false, version: version.clone(), until });
        }
        if let Some((pid, until)) = f.g.decided(name) {
            keep(&mut proofs, Proof { pid, generation: false, version: None, until });
        }
        if let Some(pid) = whose(recs).and_then(|w| f.g.over(w)) {
            keep(&mut proofs, Proof { pid, generation: true, version: None, until: 0 });
        }
        proofs
    }

    fn standing_proof<'a>(&self, f: &Facts, recs: &[&BotRecord], name: &str, proofs: &'a [Proof], generation: bool) -> Option<&'a Proof> {
        let whose = whose(recs)?;
        proofs.iter().find(|p| p.generation == generation && self.bots_stands(f, p, name, whose))
    }

    /// The proposal that decided a reply, and until when it may be begun. One
    /// the group forgot and a checkpoint took is decided at no seat: who came
    /// later could not tell.
    pub(super) fn decided_until(&self, f: &Facts, recs: &[&BotRecord], name: &str, proofs: &[Proof]) -> Option<(u64, u64)> {
        self.standing_proof(f, recs, name, proofs, false).filter(|_| f.g.decided(name).is_some()).map(|p| (p.pid, p.until))
    }

    /// Why an event is closed.
    pub(super) fn event_why(&self, f: &Facts, recs: &[&BotRecord], name: &str, proofs: &[Proof]) -> Option<Why> {
        if let Some(p) = self.standing_proof(f, recs, name, proofs, false) {
            let kind = if p.version.is_some() { ClosedKind::Answer } else { ClosedKind::Discard };
            return Some(Why::own(kind, Some(p.pid)));
        }
        if let Some(kind) = f.word(recs, DECISIONS) {
            return Some(Why::word(kind));
        }
        if is_off(&f.g.mode, recs) {
            return Some(Why::own(ClosedKind::Off, None));
        }
        let over = self.standing_proof(f, recs, name, proofs, true).map(|p| Why::own(ClosedKind::Revoked, Some(p.pid)));
        // later somebody new may count from 1 again under the same id
        over.or_else(|| f.word(recs, &[ClosedKind::Revoked]).map(Why::word))
    }

    /// The same of a reply. It ends with its delivery: once begun, no block
    /// about its customer ends it, whenever this seat hears of the beginning.
    pub(super) fn reply_why(&self, o: &Open<Bots>, f: &Facts, recs: &[&BotRecord], name: &str, life: &Life, proofs: &[Proof]) -> Option<Why> {
        let decided = self.standing_proof(f, recs, name, proofs, false);
        let d = delivery_of(recs, f);
        if d.state(decided.map_or(u64::MAX, |p| p.until), f.now).is_ended() {
            return Some(Why::own(ClosedKind::Sent, None));
        }
        let over = || self.standing_proof(f, recs, name, proofs, true).map(|p| Why::own(ClosedKind::Revoked, Some(p.pid)));
        if whose(recs).is_some_and(|(bot, ..)| f.g.has_ended(bot)) {
            // nobody is left who could tell
            return over();
        }
        if d.is_begun() {
            return None;
        }
        // whatever the clock says: it would come after what followed it
        if decided.is_some() && whose(recs).is_some_and(|(_, customer, _)| self.outrun(o, f, name, customer)) {
            return Some(Why::own(ClosedKind::Sent, None));
        }
        if is_off(&f.g.mode, recs) {
            return Some(Why::own(ClosedKind::Off, None));
        }
        let over = over();
        if over.is_some() || decided.is_some() {
            return over;
        }
        match f.cards.get(name) {
            Some(true) => None,
            Some(false) => Some(Why::own(ClosedKind::Dropped, None)),
            None => {
                let kinds = [ClosedKind::Sent, ClosedKind::Revoked, ClosedKind::Off, ClosedKind::Dropped];
                let cardless = f.now >= life.since.saturating_add(CARDLESS_SECS);
                let dropped = Why { cardless: true, ..Why::own(ClosedKind::Dropped, None) };
                f.word(recs, &kinds).map(Why::word).or(cardless.then_some(dropped))
            }
        }
    }

    /// Whether a later reply to `customer` has begun: this one never does.
    pub(super) fn outrun(&self, o: &Open<Bots>, f: &Facts, version: &str, customer: &str) -> bool {
        let Some(at) = f.g.order.get(version) else { return false };
        let begun = |v: &str| {
            let id = hash_of(v);
            let gone = o.shelf.tomb(&id).is_some_and(|t| matches!(t.kind, End::Reply { begun: true, .. }));
            gone || o.shelf.root(&id).is_some_and(|e| delivery_of(&self.bots_fitting(f, o, e).0, f).is_begun())
        };
        f.g.replies.iter().any(|(v, (_, r))| r.customer == customer && f.g.order.get(v).is_some_and(|n| n > at) && begun(v))
    }

    /// When the reply that closed an event came to its end, as far as this
    /// seat can tell; `None`: not yet.
    fn answer_ended(&self, o: &Open<Bots>, f: &Facts, recs: &[&BotRecord], p: &Proof) -> Option<u64> {
        let Some(version) = p.version.as_ref() else { return Some(0) };
        let id = hash_of(version);
        if let Some(e) = o.shelf.root(&id).filter(|e| e.life.aside.is_none()) {
            return e.life.closed.map(|c| c.at);
        }
        if let Some(t) = o.shelf.tomb(&id) {
            return Some(t.closed_at);
        }
        if whose(recs).is_some_and(|(bot, ..)| f.g.has_ended(bot)) {
            return Some(0);
        }
        // its text never came here: the last moment it may begin, and then some
        let at = p.until.saturating_add(f.retention);
        (f.now >= at).then_some(at)
    }

    /// Closes, reopens or deletes one root, then brings this seat's mark up
    /// to date.
    pub(super) fn bots_judge(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        let name = hex::encode(id);
        let mut life = e.life.clone();
        let (recs, never) = self.bots_fitting(f, o, e);
        let counts: Vec<Slot> = recs.iter().map(|r| r.slot()).collect();
        let Some(kind) = kind_of(&recs) else { return self.bots_put_aside(o, f, id, &never) };
        life.aside = None;
        let mut begun = false;
        let (gone, end) = match kind {
            Kind::Event => {
                life.proofs = self.bots_proofs(f, &recs, &name, &life);
                let why = self.event_why(f, &recs, &name, &life.proofs);
                let decision = life.proofs.iter().find(|p| Some(p.pid) == why.and_then(|w| w.pid) && !p.generation);
                // kept beside the reply that closed it
                let ended = decision.map_or(Some(0), |p| self.answer_ended(o, f, &recs, p));
                self.settle(&mut life, why, f, &recs);
                life.decided = why.filter(|w| DECISIONS.contains(&w.kind)).and_then(|w| w.pid);
                let at = |c: Closed| ended.is_some_and(|at| f.now >= at.max(c.at).saturating_add(f.retention));
                (life.closed.is_some_and(at), End::Event(life.closed.map_or(ClosedKind::Dropped, |c| c.kind)))
            }
            Kind::Reply => {
                life.proofs = self.bots_proofs(f, &recs, &name, &life);
                begun = delivery_of(&recs, f).is_begun();
                let why = self.reply_why(o, f, &recs, &name, &life, &life.proofs);
                life.decided = self.standing_proof(f, &recs, &name, &life.proofs, false).map(|p| p.pid);
                self.settle(&mut life, why, f, &recs);
                let at = |c: Closed| why.is_some_and(|w| w.cardless) || f.now >= c.at.saturating_add(f.retention);
                (life.closed.is_some_and(at), End::Reply { kind: life.closed.map_or(ClosedKind::Dropped, |c| c.kind), begun })
            }
            Kind::Customer | Kind::Bot => {
                let over = if kind == Kind::Bot { f.g.has_ended(&e.group) } else { !f.g.standing(&e.group) };
                life.closed = over.then(|| life.closed.unwrap_or(Closed { kind: ClosedKind::Revoked, at: f.now }));
                let at = |c: Closed| f.now >= c.at.saturating_add(f.retention);
                (life.closed.is_some_and(at), if kind == Kind::Bot { End::Bot } else { End::Customer })
            }
            Kind::List => {
                let needed = self.lists_named().contains(&name) || self.list_is_needed(o, f, id, &e.group);
                // a displaced block may need it again
                life.closed = (!needed).then(|| life.closed.unwrap_or(Closed { kind: ClosedKind::Dropped, at: f.now }));
                if !needed {
                    life.decided = None;
                }
                (life.closed.is_some_and(|c| f.now >= c.at.saturating_add(CARDLESS_SECS)), End::List)
            }
            // as long as the store
            Kind::Memory => return,
            Kind::Redemption => (f.now >= life.since.saturating_add(REDEMPTION_SECS), End::Redemption),
        };
        let waits = gone && !self.texts_may_go(e);
        if waits {
            o.touched.insert(*id);
        }
        let gone = gone && !waits;
        if gone {
            tracing::debug!(root = %&name[..8], ?end, begun, "bots_root=deleted");
            let tomb = Tomb {
                id: name,
                owner: e.owner.clone(),
                group: e.group.clone(),
                retry: String::new(),
                kind: end,
                closed_at: life.closed.map_or(f.now, |c| c.at),
                deleted_at: f.now,
            };
            o.shelf.bury(id, tomb);
            (o.changed, o.gone) = (true, true);
            return;
        }
        if life != e.life {
            o.shelf.edit(id, |l| *l = life);
            o.changed = true;
        }
        never.iter().for_each(|slot| o.shelf.take_out(id, slot));
        o.shelf.set_inert(id, |r, _| !counts.contains(&r.slot()));
        if kind == Kind::Reply {
            self.bots_choose(o, f, id);
        }
        if matches!(kind, Kind::Event | Kind::Reply) {
            self.bots_mark(o, f, id);
        }
    }

    /// The chain vouches for nothing in it: unseen until it does again, and
    /// gone without a trace after one retention period.
    fn bots_put_aside(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash, never: &[Slot]) {
        never.iter().for_each(|slot| o.shelf.take_out(id, slot));
        let Some(e) = o.shelf.root(id) else { return };
        let since = e.life.aside.unwrap_or(f.now);
        let over = e.records().next().is_none() || f.now >= since.saturating_add(f.retention);
        if over && !self.texts_may_go(e) {
            o.touched.insert(*id);
        } else if over {
            o.shelf.discard(id);
            (o.changed, o.gone) = (true, true);
            return;
        }
        if e.life.aside.is_none() {
            o.shelf.edit(id, |l| l.aside = Some(since));
            o.changed = true;
        }
        o.shelf.set_inert(id, |_, _| true);
    }

    /// Closes or reopens an event or a reply by why it is closed now.
    fn settle(&self, life: &mut Life, why: Option<Why>, f: &Facts, recs: &[&BotRecord]) {
        let late = *life.late.get_or_insert(why.is_some());
        let Some(why) = why else {
            (life.closed, life.told, life.late) = (None, false, Some(false));
            return;
        };
        // the others know since when, once their marks are here
        let waits = late && f.now < life.since.saturating_add(LATE_SECS);
        let at = match life.closed {
            _ if waits => f.closed_at(recs),
            // what a decision leaves is kept from the decision
            Some(c) if c.kind == why.kind || !DECISIONS.contains(&why.kind) => c.at,
            _ => f.now,
        };
        life.closed = Some(Closed { kind: why.kind, at });
        let fixed = || why.pid.map_or(true, |pid| self.bots_fixed(f, pid));
        life.told = why.own && !waits && fixed();
    }

    /// Signs this seat's mark anew when it says something else than before.
    fn bots_mark(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        let (Some(e), Some(sk)) = (o.shelf.root(id), self.identity_sk.as_ref()) else { return };
        let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
        let old = marks(&recs).find(|m| m.by == f.me);
        let named = old.map(|m| m.released.clone()).unwrap_or_default();
        let held: BTreeSet<String> = reports(&recs).map(report_name).collect();
        let names = o.shelf.meta.choices.as_ref().map(|c| c.list(&hex::encode(id), &held)).unwrap_or_default();
        if names.len() < named.len() {
            // what it said it said for good, and it signs for what is here
            return;
        }
        let synced = o.shelf.meta.synced;
        if !synced && (names.is_empty() || !self.bots_knows_list(o, &recs)) {
            // an older mark of its own may still come
            return;
        }
        let more = names != named;
        let sure = o.met || drafts(&recs).next().is_none();
        if !sure && !more {
            // it would pass by a later one of its own at the others; what its
            // list names holds whatever they have
            return;
        }
        let mut mark = Mark {
            request: hex::encode(id),
            by: f.me.clone(),
            n: old.map_or(0, |m| m.n),
            stored: true,
            ack: false,
            closed: e.life.closed.filter(|_| synced && sure && e.life.told),
            released: names,
            sig: old.map(|m| m.sig.clone()).unwrap_or_default(),
        };
        if old == Some(&mark) {
            return;
        }
        let first = old.is_none() && intakes(&recs).next().is_some() && !intakes(&recs).any(|i| i.via == f.me);
        mark.n = mark.n.saturating_add(1);
        mark.sig = identity_sign(sk, &mark.signed_bytes(&self.republic_id()));
        let rec = BotRecord::Mark(mark);
        let hash = o.shelf.name(&rec);
        match o.shelf.put(rec, false) {
            Ok(()) if first || more => o.broadcast_mark(hash),
            Ok(()) => o.broadcast(hash),
            Err(why) => tracing::debug!(why, "bots_mark=refused"),
        }
    }
}
