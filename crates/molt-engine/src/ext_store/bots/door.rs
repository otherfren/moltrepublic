// SPDX-License-Identifier: GPL-3.0-or-later

//! The bridge's door (`docs/17_bots_and_customers.md`, "Calls of a bridge").
//! `key` is an API key whose secret was checked.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{BotSet, BotState, CustomerSet, CustomerState};
use molt_core::consulate::bridge::{context_id, Contact, Event, Redemption};
use molt_core::consulate::door::{
    AdmissionState, BotRow, BridgeRefusal, ContactResult, CustomerRow, EventResult, InviteRow, AHEAD_MS, EVENTS_MAX, PAGE_MAX,
};
use molt_core::consulate::{self, ModeValue};
use molt_core::ext_store::bots::{customer_root, held_until, redemption_root, BotRecord, ByMachine, EventRecord, Hold, Said};
use molt_core::ext_store::{Intake, MemberSecret};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};

use super::ground::{Facts, Fate};
use super::release::Served;
use super::{contents, hash_of, intakes, kind_of, Bots, Kind};
use crate::consulate::client::{wait_for, HOUR, MINUTE};
use crate::ext_store::shelf::RootLife;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// When to try again while the store takes no more of a bot.
const FULL_SECS: u64 = 60;

type Told<T> = Result<T, BridgeRefusal>;

/// What the door remembers, in memory only.
#[derive(Default)]
pub(crate) struct Door {
    /// Redemptions that came in here: this seat drafts first.
    pub(super) took: BTreeSet<Hash>,
}

fn malformed(why: String) -> BridgeRefusal {
    BridgeRefusal::Malformed { why }
}

/// What a store that does not take something means to a bridge.
pub(super) fn not_put(why: &NotPut) -> BridgeRefusal {
    tracing::warn!(?why, "bridge_call=not_stored");
    match why {
        NotPut::NotOpen => BridgeRefusal::NotSynced,
        _ => BridgeRefusal::Busy,
    }
}

impl State {
    /// The bots `key` runs. Refuses while this seat cannot speak for the DAO.
    pub(super) fn bridge_opens(&mut self, key: &str) -> Told<Vec<BotSet>> {
        let bots = consulate::bots::bots_of_key(&self.chain.consulate.group, key);
        if bots.is_empty() {
            return Err(BridgeRefusal::NoBridge);
        }
        self.bridge_ready()?;
        Ok(bots)
    }

    pub(super) fn bridge_ready(&mut self) -> Told<()> {
        let now = self.presence_now();
        if !self.consulate_serves(now) || !self.bots_open().is_some_and(|o| o.shelf.meta.synced) {
            return Err(BridgeRefusal::NotSynced);
        }
        if !self.ext_ready::<Bots>(now) {
            return Err(BridgeRefusal::Busy);
        }
        Ok(())
    }

    /// Signed by the machine that runs the bot now, and that by this bridge.
    pub(super) fn bridge_said<'a, T: Said>(&self, bots: &'a [BotSet], m: &ByMachine<T>) -> Told<&'a BotSet> {
        let bot = bots.iter().find(|b| b.bot == m.said.bot()).ok_or(BridgeRefusal::NotYourBot)?;
        let now = bot.machine.as_ref().is_some_and(|x| x.pk == m.pk);
        if !now || !identity_verify(&m.pk, &m.said.bytes(&self.republic_id()), &m.sig) {
            return Err(BridgeRefusal::Machine);
        }
        Ok(bot)
    }

    pub(super) fn bridge_facts(&self) -> Told<(&Open<Bots>, Facts)> {
        let o = self.bots_open().ok_or(BridgeRefusal::NotSynced)?;
        let new = u64::from(consulate::settings_of(&self.chain.consulate.group).retention_secs);
        let retention = o.shelf.meta.retention.map_or(new, |r| new.max(r.into()));
        Ok((o, self.bots_facts(retention, self.reply_cards(), self.presence_now())))
    }

    /// Whether nothing of `bot` is taken in or begun.
    pub(super) fn bots_rest(f: &Facts, bot: &str) -> bool {
        f.g.mode.value != ModeValue::On || !f.g.bots.get(bot).is_some_and(|(_, b)| b.state == BotState::On)
    }

    /// Until when a member holds this customer.
    pub(super) fn bots_held(&self, o: &Open<Bots>, f: &Facts, customer: &str) -> Option<u64> {
        let (_, c) = f.g.customers.get(customer)?;
        let e = o.shelf.root(&hash_of(&customer_root(customer)))?;
        let hold = |r: &molt_core::ext_store::bots::BotRecord| if let BotRecord::Hold(h) = r { Some(h.clone()) } else { None };
        let holds: Vec<Hold> = e.records().filter_map(|h| hold(&h.rec)).collect();
        held_until(holds.iter(), c.rev, f.now)
    }

    // --- what a bridge reads ----------------------------------------------------

    /// `GET /v1/bridge/bots`.
    pub(crate) fn bridge_bots(&mut self, key: &str) -> Told<Vec<BotRow>> {
        let bots = self.bridge_opens(key)?;
        let (o, f) = self.bridge_facts()?;
        let invites = |bot: &str| {
            let open = f.g.invites.values().filter(|i| i.bot == bot).filter_map(|i| if let Fate::Open(i) = &i.fate { Some(i) } else { None });
            open.filter(|i| f.now < i.until).map(|i| InviteRow { invite: i.invite.clone(), code: i.code.clone(), until: i.until }).collect()
        };
        Ok(bots
            .into_iter()
            .map(|b| BotRow {
                state: if Self::bots_rest(&f, &b.bot) { BotState::Paused } else { b.state },
                secret: self.bots_secret(o, &b.bot).map(|s| MemberSecret(hex::encode(*s))),
                invites: invites(&b.bot),
                pk: b.machine.map(|m| m.pk).unwrap_or_default(),
                bot: b.bot,
                provider: b.provider,
                account: b.account,
            })
            .collect())
    }

    /// `GET /v1/bridge/customers?after=`: the customers of `bot` by id, from
    /// the one after `after` on.
    pub(crate) fn bridge_customers(&mut self, key: &str, bot: &str, after: &str) -> Told<Vec<CustomerRow>> {
        if !self.bridge_opens(key)?.iter().any(|b| b.bot == bot) {
            return Err(BridgeRefusal::NotYourBot);
        }
        let (o, f) = self.bridge_facts()?;
        let theirs = f.g.customers.iter().filter(|(id, (_, c))| c.bot == bot && id.as_str() > after);
        let row = |(id, _): (&String, _)| {
            let Served::Is(c) = self.bots_served(o, &f, id) else { return None };
            Some(CustomerRow {
                customer: id.clone(),
                context_id: self.bots_context(o, &f, c),
                gen: c.gen,
                state: c.state,
                held_until: self.bots_held(o, &f, id),
            })
        };
        Ok(theirs.filter_map(row).take(PAGE_MAX).collect())
    }

    /// The context id of a customer, by their contact, an event or the
    /// redemption that let them in.
    fn bots_context(&self, o: &Open<Bots>, f: &Facts, c: &CustomerSet) -> Option<String> {
        let secret = self.bots_secret(o, &c.bot)?;
        let (_, b) = f.g.bots.get(&c.bot)?;
        let of = |context: &str| context_id(&secret, &b.provider, &b.account, context);
        let contact = o.shelf.root(&hash_of(&customer_root(&c.customer))).and_then(|e| {
            e.records().find_map(|h| if let BotRecord::Contact(c) = &h.rec { Some(of(&c.said.context.0)) } else { None })
        });
        contact.or_else(|| {
            o.shelf.roots().filter(|(_, e)| e.group == c.customer || e.group == c.bot).find_map(|(_, e)| {
                e.records().find_map(|h| match &h.rec {
                    BotRecord::Event(x) if x.event.said.customer == c.customer => Some(x.event.said.context_id.clone()),
                    BotRecord::Redemption(r) if Some(&r.said.invite) == c.invite.as_ref() => {
                        Some(of(&r.said.context.0)).filter(|id| consulate::bridge::customer_id(&c.bot, id) == c.customer)
                    }
                    _ => None,
                })
            })
        })
    }

    // --- what it brings ---------------------------------------------------------

    /// `POST /v1/bridge/redemptions`.
    pub(crate) fn bridge_redeem(&mut self, key: &str, m: ByMachine<Redemption>) -> Told<AdmissionState> {
        let bots = self.bridge_opens(key)?;
        let bot = self.bridge_said(&bots, &m)?;
        m.said.check(&bot.provider).map_err(malformed)?;
        let (o, f) = self.bridge_facts()?;
        let id = hash_of(&redemption_root(&m.said.bot, &m.said.op));
        let held = o.shelf.root(&id).and_then(|e| e.records().find_map(|h| if let BotRecord::Redemption(r) = &h.rec { Some(&r.said) } else { None }));
        if held.is_some_and(|r| *r != m.said) {
            return Err(BridgeRefusal::Conflict);
        }
        let state = self.bots_admission(o, &f, &m.said).ok_or(BridgeRefusal::NotSynced)?;
        let is_new = held.is_none();
        if state != AdmissionState::Pending {
            return Ok(state);
        }
        if is_new {
            match self.ext_put::<Bots>(vec![BotRecord::Redemption(m)]) {
                Ok(()) => drop(self.bots_door.took.insert(id)),
                // older than its thirty days
                Err(NotPut::Refused("deleted")) => return Ok(AdmissionState::Expired),
                Err(why) => return Err(not_put(&why)),
            }
        } else {
            self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
        }
        Ok(state)
    }

    /// `POST /v1/bridge/contacts`.
    pub(crate) fn bridge_contact(&mut self, key: &str, m: ByMachine<Contact>) -> Told<ContactResult> {
        let bots = self.bridge_opens(key)?;
        let bot = self.bridge_said(&bots, &m)?;
        m.said.check(&bot.provider).map_err(malformed)?;
        let (o, f) = self.bridge_facts()?;
        if m.said.at_ms > f.now.saturating_mul(1_000).saturating_add(AHEAD_MS) {
            return Err(BridgeRefusal::Ahead);
        }
        if !f.g.standing(&m.said.customer) {
            return Err(BridgeRefusal::UnknownCustomer);
        }
        let held = o.shelf.root(&hash_of(&customer_root(&m.said.customer)));
        let held = held.and_then(|e| e.records().find_map(|h| if let BotRecord::Contact(c) = &h.rec { Some(&c.said) } else { None }));
        let result = match held {
            Some(c) if *c == m.said => ContactResult::Stored,
            Some(c) if c.at_ms >= m.said.at_ms => ContactResult::Outdated { at_ms: c.at_ms },
            _ => {
                return match self.ext_put::<Bots>(vec![BotRecord::Contact(m)]) {
                    Ok(()) => Ok(ContactResult::Stored),
                    Err(NotPut::Refused("another customer" | "another bot")) => Err(malformed("customer: not of this context".into())),
                    Err(why) => Err(not_put(&why)),
                };
            }
        };
        self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
        Ok(result)
    }

    /// `POST /v1/bridge/events`: one result each, in their order. Refused as a
    /// whole if one is not this bridge's or wrong.
    pub(crate) fn bridge_events(&mut self, key: &str, events: Vec<ByMachine<Event>>) -> Told<Vec<EventResult>> {
        let bots = self.bridge_opens(key)?;
        if !(1..=EVENTS_MAX).contains(&events.len()) {
            return Err(malformed(format!("events: 1 to {EVENTS_MAX}")));
        }
        for e in &events {
            let bot = self.bridge_said(&bots, e)?;
            e.said.check(&bot.provider).map_err(malformed)?;
        }
        let mut out = Vec::with_capacity(events.len());
        let mut names = Vec::new();
        let mut stuck: BTreeSet<String> = BTreeSet::new();
        for e in events {
            let customer = e.said.customer.clone();
            let result = if stuck.contains(&customer) { EventResult::AfterEarlier } else { self.bridge_event(e, &mut names)? };
            if result.holds_later() {
                stuck.insert(customer);
            }
            out.push(result);
        }
        self.ext_keep_own::<Bots>(names).map_err(|e| not_put(&e))?;
        Ok(out)
    }

    fn bridge_event(&mut self, e: ByMachine<Event>, names: &mut Vec<Hash>) -> Told<EventResult> {
        let rid = self.republic_id();
        let rec = EventRecord { digest: e.said.digest(&rid), event: e };
        let id = hash_of(&rec.event.said.id());
        let (o, f) = self.bridge_facts()?;
        let held = o.shelf.root(&id).filter(|e| e.life.aside.is_none());
        let here: Vec<&BotRecord> = held.into_iter().flat_map(|e| e.records()).map(|h| &h.rec).collect();
        // before anything else: the answer to the first call may be lost
        if o.shelf.tomb(&id).is_some() || contents(&here).any(|c| c.digest == rec.digest) {
            return Ok(EventResult::Duplicate);
        }
        let conflict = contents(&here).next().is_some();
        let closed = held.is_some_and(|e| e.life.closed.is_some());
        if let Some(no) = self.bridge_event_waits(o, &f, &rec.event.said, conflict) {
            return Ok(no);
        }
        if closed {
            // the DAO is done with it, whatever it said
            return Ok(EventResult::Conflict);
        }
        let mut intake =
            Intake { request: rec.event.said.id(), via: f.me.clone(), at: f.now, epoch: f.g.mode.rev, sig: String::new() };
        let sk = self.identity_sk.as_ref().ok_or(BridgeRefusal::NotSynced)?;
        intake.sig = identity_sign(sk, &intake.signed_bytes(&rid));
        let known = intakes(&here).any(|i| i.via == f.me);
        let mut records = vec![BotRecord::Event(rec)];
        records.extend((!known).then_some(BotRecord::Intake(intake)));
        match self.ext_take_own::<Bots>(records) {
            Ok(new) => names.extend(new),
            Err(NotPut::Full(_)) => return Ok(EventResult::Limit { retry_after: FULL_SECS }),
            // as many contents under one id as are kept
            Err(NotPut::Refused("contents")) => return Ok(EventResult::Conflict),
            Err(why) => return Err(not_put(&why)),
        }
        Ok(if conflict { EventResult::Conflict } else { EventResult::Stored })
    }

    /// Why the event is not taken in now.
    fn bridge_event_waits(&self, o: &Open<Bots>, f: &Facts, e: &Event, conflict: bool) -> Option<EventResult> {
        let Served::Is(c) = self.bots_served(o, f, &e.customer) else { return Some(EventResult::UnknownCustomer) };
        if c.bot != e.bot || e.gen > c.gen || c.state == CustomerState::Ended {
            return Some(EventResult::UnknownCustomer);
        }
        if e.gen < c.gen || c.state != CustomerState::Active {
            return Some(EventResult::StaleGeneration);
        }
        if Self::bots_rest(f, &e.bot) {
            return Some(EventResult::Paused);
        }
        if let Some(until) = self.bots_held(o, f, &e.customer) {
            return Some(EventResult::Held { until });
        }
        let limits = &f.g.limits;
        let bytes = c.limits.bytes.unwrap_or(limits.bytes);
        if e.text.as_ref().is_some_and(|t| t.0.len() > usize::try_from(bytes).unwrap_or(usize::MAX)) {
            return Some(EventResult::TooLarge);
        }
        // the store has no files yet
        if !e.files.is_empty() {
            return Some(EventResult::FileMissing);
        }
        if conflict {
            return None;
        }
        let theirs = || {
            o.shelf.roots().filter(|(_, x)| x.group == e.customer && x.life.aside.is_none()).filter_map(|(_, x)| {
                let recs: Vec<&BotRecord> = x.records().map(|h| &h.rec).collect();
                (kind_of(&recs) == Some(Kind::Event)).then(|| (x, intakes(&recs).map(|i| i.at.min(x.life.since)).max().unwrap_or(0)))
            })
        };
        let open = theirs().filter(|(x, _)| x.life.counts()).count();
        if open >= usize::try_from(c.limits.open.unwrap_or(limits.open)).unwrap_or(usize::MAX) {
            return Some(EventResult::Limit { retry_after: FULL_SECS });
        }
        let times: Vec<u64> = theirs().map(|(_, at)| at).collect();
        let minute = wait_for(times.clone(), c.limits.per_min.unwrap_or(limits.per_min), MINUTE, f.now);
        let hour = wait_for(times, c.limits.per_hour.unwrap_or(limits.per_hour), HOUR, f.now);
        let later = [minute, hour].into_iter().filter_map(Result::err).filter_map(|e| e.retry_after_seconds).max();
        later.map(|retry_after| EventResult::Limit { retry_after })
    }

    /// The bots' beat after the store's: cards, admissions, the wake.
    pub(crate) fn bots_tick(&mut self, now: u64) {
        if !self.ext_beat::<Bots>(now) {
            return;
        }
        let behind = self.chain_behind();
        let seen = self.with_ext::<Bots, _>(|_, o| {
            let news = if behind { BTreeSet::new() } else { std::mem::take(&mut o.news) };
            (news, std::mem::take(&mut o.changed))
        });
        let (news, changed) = seen.unwrap_or_default();
        if !self.bots_door.took.is_empty() {
            let mut took = std::mem::take(&mut self.bots_door.took);
            took.retain(|id| self.bots_open().is_some_and(|o| o.shelf.root(id).is_some()));
            self.bots_door.took = took;
        }
        let cards = self.settle_bot_cards();
        self.bots_admit(now);
        if changed || cards {
            self.emit_session(crate::SessionScope::Full);
        }
        if !news.is_empty() {
            self.external_events(&news);
        }
    }

    /// The open events, by id with the time they came.
    pub(crate) fn bots_events_open(&self) -> BTreeMap<String, u64> {
        let Some(o) = self.bots_open().filter(|o| o.shelf.meta.synced) else { return BTreeMap::new() };
        let is_event = |e: &super::Entry| {
            let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
            kind_of(&recs) == Some(Kind::Event)
        };
        o.shelf.roots().filter(|(_, e)| e.life.counts() && is_event(e)).map(|(id, e)| (hex::encode(id), e.life.since)).collect()
    }
}
