// SPDX-License-Identifier: GPL-3.0-or-later

//! What comes in, from a peer or from this seat's own door.

use std::collections::BTreeSet;

use molt_core::consulate::bots::CustomerState;
use molt_core::ext_store::bots::{report_name, step_of, BotRecord, ByMachine, EventRecord, ReplyText, Said};
use molt_core::ext_store::{Closed, ClosedKind, Intake};
use molt_net::ext_frames::Hash;
use molt_storage::identity_verify;

use super::super::consulate::seats_cost;
use super::ground::{Facts, Fit};
use super::{
    account_of, contents, marks, stopped, Bots, End, AHEAD_SECS, CLOSED, CONTENTS_MAX, DRAFTS_PER_SEAT, INTAKE_KIND,
    REDEMPTIONS_MAX, REPLY_KIND, REPORTS_MAX,
};
use crate::ext_store::shelf::{Slot, StoreRecord};
use crate::ext_store::{Open, Verdict};
use crate::State;

type Placed = Result<Verdict, Verdict>;

/// Whose event or reply it is, and the generation.
type Whose<'a> = (&'a str, &'a str, u32);

impl State {
    fn bots_seat_signed(&self, seat: &str, bytes: &[u8], sig: &str) -> Result<(), Verdict> {
        let known = self.anchored_identity(seat).is_some_and(|pk| identity_verify(&pk, bytes, sig));
        known.then_some(()).ok_or(Verdict::No("seat signature"))
    }

    /// Whether whoever it names signed it. Whether that machine speaks for the
    /// bot is the chain's to say.
    fn bots_signed(&self, rec: &BotRecord) -> Result<(), Verdict> {
        fn machine<T: Said>(m: &ByMachine<T>, rid: &str) -> Result<(), Verdict> {
            identity_verify(&m.pk, &m.said.bytes(rid), &m.sig).then_some(()).ok_or(Verdict::No("machine signature"))
        }
        let rid = &self.republic_id();
        match rec {
            BotRecord::Secret(s) => self.bots_seat_signed(&s.by, &s.signed_bytes(rid), &s.sig),
            BotRecord::Note(n) => self.bots_seat_signed(&n.by, &n.signed_bytes(rid), &n.sig),
            BotRecord::Hold(h) => self.bots_seat_signed(&h.by, &h.signed_bytes(rid), &h.sig),
            BotRecord::Intake(i) => self.bots_seat_signed(&i.via, &i.signed_bytes(rid), &i.sig),
            BotRecord::Reply(r) => self.bots_seat_signed(&r.by, &r.signed_bytes(rid), &r.sig),
            BotRecord::Mark(m) => self.bots_seat_signed(&m.by, &m.signed_bytes(rid), &m.sig),
            BotRecord::List(l) => self.bots_seat_signed(&l.by, &l.signed_bytes(rid), &l.sig),
            BotRecord::Memory(m) => self.bots_seat_signed(&m.by, &m.signed_bytes(rid), &m.sig),
            BotRecord::Contact(c) => machine(c, rid),
            BotRecord::Redemption(r) => machine(r, rid),
            BotRecord::Event(e) => machine(&e.event, rid),
            BotRecord::Report(r) => machine(r, rid),
        }
    }

    /// The shape its messenger gives it.
    fn bots_shaped(f: &Facts, rec: &BotRecord) -> Result<(), Verdict> {
        let provider = |bot: &str| f.g.bots.get(bot).map(|(_, b)| b.provider.as_str()).ok_or(Verdict::Wait);
        let shape = match rec {
            BotRecord::Contact(c) => c.said.check(provider(&c.said.bot)?),
            BotRecord::Redemption(r) => r.said.check(provider(&r.said.bot)?),
            BotRecord::Event(e) => e.event.said.check(provider(&e.event.said.bot)?),
            _ => Ok(()),
        };
        shape.map_err(|_| Verdict::No("shape"))
    }

    /// Judges one record and stores it if it may stay; `Err`: it does not.
    pub(super) fn bots_place(&self, o: &mut Open<Bots>, rec: &BotRecord, now: u64, local: bool) -> Placed {
        let id = StoreRecord::root(rec);
        rec.check(&self.republic_id()).map_err(|_| Verdict::No("shape"))?;
        self.bots_signed(rec)?;
        if let BotRecord::Mark(m) = rec {
            self.bots_heard(o, m, now);
        }
        let f = self.bots_facts(0, Default::default(), now);
        if o.shelf.tomb(&id).is_some() && !self.bots_revives(o, &f, rec, &id) {
            return Err(Verdict::Never("deleted"));
        }
        Self::bots_shaped(&f, rec)?;
        if let BotRecord::Contact(c) = rec {
            // the newest wins: one from far ahead would stay for good
            if c.said.at_ms / 1_000 > now.saturating_add(AHEAD_SECS) {
                return Err(Verdict::No("clock"));
            }
        }
        match self.bots_fit(&f, rec, &self.bots_beside(&f, o, rec, o.shelf.root(&id))) {
            Fit::Yes => {}
            Fit::Wait if local && matches!(rec, BotRecord::Secret(s) if f.g.bots.contains_key(&s.bot)) => {
                return Err(Verdict::No("another secret"));
            }
            Fit::Wait => return Err(Verdict::Wait),
            Fit::Never(why) => return Err(Verdict::No(why)),
        }
        if local {
            Self::bots_door(o, &f, rec, &id)?;
        }
        match rec {
            BotRecord::Secret(s) => Self::bots_open_or_add(o, &f, rec, (&account_of(&s.bot), &s.bot, 0), local),
            BotRecord::Contact(c) => {
                Self::bots_open_or_add(o, &f, rec, (&account_of(&c.said.bot), &c.said.customer, 0), local)
            }
            BotRecord::Note(n) => self.place_of_customer(o, &f, rec, &n.customer, local),
            BotRecord::Hold(h) => self.place_of_customer(o, &f, rec, &h.customer, local),
            BotRecord::Redemption(r) => {
                Self::bots_open_or_add(o, &f, rec, (&account_of(&r.said.bot), &r.said.bot, 0), local)
            }
            BotRecord::Event(e) if o.shelf.root(&id).is_none() => self.open_event(o, &f, e, None, local),
            BotRecord::Intake(i) if o.shelf.root(&id).is_none() => {
                let event = o.waiting.of(&id).find_map(|w| if let BotRecord::Event(e) = w { Some(e.clone()) } else { None });
                let event = event.ok_or(Verdict::Wait)?;
                // it waited unchecked
                let rec = BotRecord::Event(event.clone());
                self.bots_signed(&rec)?;
                Self::bots_shaped(&f, &rec)?;
                match self.bots_fit(&f, &rec, &self.bots_beside(&f, o, &rec, None)) {
                    Fit::Yes => self.open_event(o, &f, &event, Some(i), local),
                    Fit::Wait => Err(Verdict::Wait),
                    Fit::Never(why) => Err(Verdict::No(why)),
                }
            }
            BotRecord::Reply(r) => self.place_reply(o, &f, r, local),
            BotRecord::List(l) if !o.shelf.holds(&o.shelf.name(rec)) && !self.list_has_room(o, l, local) => Err(Verdict::Full("lists")),
            BotRecord::List(l) => Self::bots_open_or_add(o, &f, rec, (&l.by, &l.bot, 0), local),
            BotRecord::Memory(m) => Self::bots_open_or_add(o, &f, rec, (&m.by, "", 0), local),
            BotRecord::Event(_) | BotRecord::Intake(_) | BotRecord::Report(_) | BotRecord::Mark(_) => {
                let held = o.shelf.root(&id).ok_or(Verdict::Wait)?;
                let here = |is: &dyn Fn(&BotRecord) -> bool| held.records().any(|h| is(&h.rec));
                let fits = match rec {
                    BotRecord::Report(r) => here(&|h| matches!(h, BotRecord::Reply(d) if d.bot == r.said.bot)),
                    BotRecord::Mark(_) => here(&|h| matches!(h, BotRecord::Event(_) | BotRecord::Reply(_))),
                    _ => here(&|h| matches!(h, BotRecord::Event(_))),
                };
                match rec {
                    _ if fits => {
                        let placed = Self::bots_add(o, &f, rec, local)?;
                        if matches!(rec, BotRecord::Report(_) | BotRecord::Mark(_)) {
                            self.bots_choose(o, &f, &id);
                        }
                        Ok(placed)
                    }
                    BotRecord::Report(_) => Err(Verdict::No("no reply of this bot")),
                    _ => Err(Verdict::No("another root")),
                }
            }
        }
    }

    /// A delivery that had begun when this seat, not knowing it, let its reply
    /// go: the peers may bring it back.
    fn bots_revives(&self, o: &mut Open<Bots>, f: &Facts, rec: &BotRecord, id: &Hash) -> bool {
        let BotRecord::Report(r) = rec else { return false };
        let unknown = o.shelf.tomb(id).is_some_and(|t| matches!(t.kind, End::Reply { begun: false, .. }));
        let begins = matches!(step_of(&r.said.step).0, 1..=5);
        let revives = unknown && begins && !f.g.has_ended(&r.said.bot) && self.bots_fit(f, rec, &Default::default()) == Fit::Yes;
        if revives {
            o.shelf.unbury(id);
        }
        revives
    }

    /// What this seat's own door does not take, though a peer's word for it
    /// would do.
    fn bots_door(o: &Open<Bots>, f: &Facts, rec: &BotRecord, id: &Hash) -> Result<(), Verdict> {
        let is_now = |(bot, customer, gen): Whose| {
            let now = f.g.customers.get(customer).is_some_and(|(_, c)| c.gen == gen) && f.g.over((bot, customer, gen)).is_none();
            now.then_some(()).ok_or(Verdict::No("generation"))
        };
        let stands = |customer: &str| f.g.standing(customer).then_some(()).ok_or(Verdict::No("customer ended"));
        let held = o.shelf.root(id);
        let is_new = held.is_some_and(|e| e.at(&rec.slot()).is_none());
        let closed = held.is_some_and(|e| e.life.closed.is_some());
        match rec {
            BotRecord::Event(e) => is_now((&e.event.said.bot, &e.event.said.customer, e.event.said.gen))?,
            BotRecord::Reply(r) => is_now((&r.bot, &r.customer, r.gen))?,
            BotRecord::Contact(c) => stands(&c.said.customer)?,
            BotRecord::Note(n) => stands(&n.customer)?,
            BotRecord::Hold(h) => {
                stands(&h.customer)?;
                if f.g.customers.get(&h.customer).is_some_and(|(_, c)| h.rev < c.rev) {
                    return Err(Verdict::No("rev"));
                }
            }
            _ => {}
        }
        match rec {
            BotRecord::Event(_) | BotRecord::Intake(_) if is_new && closed => Err(Verdict::No(CLOSED)),
            BotRecord::Intake(Intake { epoch, .. }) | BotRecord::Reply(ReplyText { epoch, .. }) if stopped(&f.g.mode, *epoch) => {
                Err(Verdict::No("switched off"))
            }
            _ => Ok(()),
        }
    }

    /// Adds a record to a root that is here. What the chain does not vouch
    /// for now gives way, but for a mark: a seat's newest one stays.
    fn bots_add(o: &mut Open<Bots>, f: &Facts, rec: &BotRecord, local: bool) -> Placed {
        let id = StoreRecord::root(rec);
        let slot = rec.slot();
        let root = o.shelf.root(&id).ok_or(Verdict::Wait)?;
        let old = root.at(&slot);
        let stays = |inert: bool| !inert || matches!(rec, BotRecord::Mark(_));
        if old.is_some_and(|h| h.hash == o.shelf.name(rec) || (stays(h.inert) && !rec.beats(&h.rec))) {
            o.touched.insert(id);
            return Ok(Verdict::Known);
        }
        let out = if old.is_none() { Self::bots_makes_way(o, f, rec, &id, local)? } else { None };
        o.shelf.put(rec.clone(), local).map_err(Verdict::Full)?;
        o.shelf.set_inert(&id, |r, was| was && r.slot() != slot);
        if let Some(out) = out {
            o.shelf.take_out(&id, &out);
        }
        o.touched.insert(id);
        Ok(Verdict::Took)
    }

    /// Which few of many contents, of many redemptions, or of many reports on one step, stay
    /// follows from their digests; the one the chain names and the present
    /// machine's come first, and
    /// what a seat named is none of the few.
    /// `Err`: not this one.
    fn bots_makes_way(o: &Open<Bots>, f: &Facts, rec: &BotRecord, id: &Hash, local: bool) -> Result<Option<Slot>, Verdict> {
        let (max, what) = match rec {
            BotRecord::Event(_) => (CONTENTS_MAX, "contents"),
            BotRecord::Report(_) => (REPORTS_MAX, "reports"),
            BotRecord::Redemption(_) => (REDEMPTIONS_MAX, "redemptions"),
            _ => return Ok(None),
        };
        let same = |h: &BotRecord| match (h, rec) {
            (BotRecord::Event(_), BotRecord::Event(_)) | (BotRecord::Redemption(_), BotRecord::Redemption(_)) => true,
            (BotRecord::Report(a), BotRecord::Report(b)) => step_of(&a.said.step) == step_of(&b.said.step),
            _ => false,
        };
        let name = hex::encode(id);
        let by = f.g.closings.get(&name).and_then(|(_, version)| f.g.replies.get(version.as_ref()?));
        let named = by.and_then(|(_, r)| r.closes.iter().find(|c| c.event == name)).map(|c| c.digest.as_str());
        let rank = |r: &BotRecord, inert: bool| {
            let is_named = match r {
                BotRecord::Event(e) => Some(e.digest.as_str()) == named,
                // the present machine's word is the one that settles something
                BotRecord::Redemption(r) => f.g.runs(r),
                BotRecord::Report(r) => f.g.runs(r),
                _ => false,
            };
            (inert, !is_named, r.slot())
        };
        let all: Vec<_> = o.shelf.root(id).into_iter().flat_map(|e| e.records()).collect();
        let recs: Vec<&BotRecord> = all.iter().map(|h| &h.rec).collect();
        let own = o.shelf.meta.choices.iter().flat_map(|c| c.names(&name));
        let names: BTreeSet<&String> = marks(&recs).filter(|m| f.seats.contains(&m.by)).flat_map(|m| &m.released).chain(own).collect();
        let vouched = |r: &BotRecord| matches!(r, BotRecord::Report(r) if names.contains(&report_name(r)));
        let held: Vec<_> = all.into_iter().filter(|h| same(&h.rec)).collect();
        if held.len() < max {
            return Ok(None);
        }
        let last = held.into_iter().filter(|h| !vouched(&h.rec)).map(|h| rank(&h.rec, h.inert)).max();
        if vouched(rec) {
            return Ok(last.map(|l| l.2));
        }
        match last {
            Some(last) if last > rank(rec, false) => Ok(Some(last.2)),
            _ if local => Err(Verdict::No(what)),
            _ => Err(Verdict::Known),
        }
    }

    /// Adds it, or opens its root for `owner`.
    fn bots_open_or_add(o: &mut Open<Bots>, f: &Facts, rec: &BotRecord, (owner, group, small): (&str, &str, u64), local: bool) -> Placed {
        let id = StoreRecord::root(rec);
        if o.shelf.root(&id).is_some() {
            return Self::bots_add(o, f, rec, local);
        }
        o.shelf.open_paid(rec.clone(), owner, group, small, local).map_err(Verdict::Full)?;
        o.shelf.edit(&id, |life| life.since = f.now);
        o.touched.insert(id);
        Ok(Verdict::Took)
    }

    fn place_of_customer(&self, o: &mut Open<Bots>, f: &Facts, rec: &BotRecord, customer: &str, local: bool) -> Placed {
        let of = f.g.customers.get(customer).map(|(_, c)| account_of(&c.bot));
        // without a record on the chain it came in beside a contact
        let owner = of.or_else(|| o.shelf.root(&StoreRecord::root(rec)).map(|e| e.owner.clone())).ok_or(Verdict::Wait)?;
        Self::bots_open_or_add(o, f, rec, (&owner, customer, 0), local)
    }

    /// Opens an event some seat vouches for having received.
    fn open_event(&self, o: &mut Open<Bots>, f: &Facts, e: &EventRecord, by: Option<&Intake>, local: bool) -> Placed {
        let said = &e.event.said;
        let rec = BotRecord::Event(e.clone());
        let id = StoreRecord::root(&rec);
        let waiting = o.waiting.of(&id).filter_map(|w| if let BotRecord::Intake(i) = w { Some(i) } else { None });
        let found: Vec<BotRecord> = waiting.chain(by).cloned().map(BotRecord::Intake).collect();
        let found: Vec<BotRecord> = found.into_iter().filter(|i| self.bots_fit(f, i, &Default::default()) == Fit::Yes && self.bots_signed(i).is_ok()).collect();
        if found.is_empty() {
            return Err(Verdict::Wait);
        }
        let epochs = found.iter().filter_map(|r| if let BotRecord::Intake(i) = r { Some(i.epoch) } else { None });
        let closed = match f.g.closings.get(&hex::encode(id)) {
            Some((_, Some(_))) => Some(ClosedKind::Answer),
            Some((_, None)) => Some(ClosedKind::Discard),
            None if epochs.max().is_some_and(|epoch| stopped(&f.g.mode, epoch)) => Some(ClosedKind::Off),
            None => f.g.over((&said.bot, &said.customer, said.gen)).map(|_| ClosedKind::Revoked),
        };
        let open = f.g.customers.get(&said.customer).and_then(|(_, c)| c.limits.open).unwrap_or(f.g.limits.open);
        let limit = usize::try_from(open).unwrap_or(usize::MAX).saturating_mul(2);
        // only what is open takes a place
        let full = |r: &BotRecord| o.shelf.open_of(&said.customer, Slot(INTAKE_KIND, r.slot().1)) >= limit;
        if closed.is_none() && found.iter().all(full) {
            return Err(Verdict::Full("open events"));
        }
        let small = seats_cost(false, self.roster().len(), self.longest_name());
        Self::bots_open_or_add(o, f, &rec, (&account_of(&said.bot), &said.customer, small), local)?;
        Self::bots_came_closed(o, f, &id, closed);
        for i in &found {
            if let Err(why) = Self::bots_add(o, f, i, local) {
                tracing::debug!(?why, "bots_intake=refused");
            }
        }
        Ok(Verdict::Took)
    }

    /// It takes none of the places for what is open, not even until it is
    /// judged.
    fn bots_came_closed(o: &mut Open<Bots>, f: &Facts, id: &Hash, closed: Option<ClosedKind>) {
        if let Some(kind) = closed {
            o.shelf.edit(id, |life| (life.late, life.closed) = (Some(true), Some(Closed { kind, at: f.now })));
        }
    }

    fn place_reply(&self, o: &mut Open<Bots>, f: &Facts, r: &ReplyText, local: bool) -> Placed {
        let rec = BotRecord::Reply(r.clone());
        let id = StoreRecord::root(&rec);
        if o.shelf.root(&id).is_some() {
            return Self::bots_add(o, f, &rec, local);
        }
        let closed = if stopped(&f.g.mode, r.epoch) {
            Some(ClosedKind::Off)
        } else {
            f.g.over((&r.bot, &r.customer, r.gen)).map(|_| ClosedKind::Revoked)
        };
        let drafts = o.shelf.open_of(&r.customer, Slot(REPLY_KIND, r.by.clone()));
        let max = if local { DRAFTS_PER_SEAT } else { 2 * DRAFTS_PER_SEAT };
        if closed.is_none() && !f.g.replies.contains_key(&r.version) && drafts >= max {
            return Err(Verdict::Full("undecided replies"));
        }
        let small = seats_cost(true, self.roster().len(), self.longest_name());
        Self::bots_open_or_add(o, f, &rec, (&r.by, &r.customer, small), local)?;
        Self::bots_came_closed(o, f, &id, closed);
        Ok(Verdict::Took)
    }
}

/// Whether a customer is spoken to at all.
pub(super) fn is_active(f: &Facts, customer: &str, gen: u32) -> bool {
    f.g.customers.get(customer).is_some_and(|(_, c)| c.gen == gen && c.state == CustomerState::Active)
}

/// Whether one of the records that count is this content.
pub(super) fn has_content(recs: &[&BotRecord], digest: &str) -> bool {
    contents(recs).any(|c| c.digest == digest)
}
