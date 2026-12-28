// SPDX-License-Identifier: GPL-3.0-or-later

//! The bridge's door (`docs_archive/consulate/bots_and_customers.md`, "Calls of a bridge").
//! `key` is an API key whose secret was checked.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{BotSet, BotState, CustomerSet, CustomerState};
use molt_core::consulate::bridge::{context_id, Contact, Event, Redemption};
use molt_core::consulate::desk::LastContact;
use molt_core::consulate::door::{
    AdmissionState, BotRow, BridgeBots, BridgeRefusal, ContactResult, CustomerRow, EventResult, InviteRow, AHEAD_MS, CHECKS_PER_MIN, EVENTS_MAX, PAGE_MAX,
};
use molt_core::consulate::{self, ModeValue};
use molt_core::ext_store::bots::{customer_root, event_order, held_until, redemption_root, BotRecord, ByMachine, EventRecord, Hold, Said};
use molt_core::ext_store::{ExtText, Intake, MemberSecret};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};

use super::files::event_files;
use super::ground::{Facts, Fate};
use super::lists::listed_context;
use super::release::Served;
use super::{contents, hash_of, intakes, kind_of, Bots, Kind, Told};
use crate::consulate::client::{wait_for, HOUR, MINUTE};
use crate::ext_store::files::whole_bytes;
use crate::ext_store::shelf::RootLife;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// When to try again while the store takes no more of a bot.
pub(super) const FULL_SECS: u64 = 60;

/// What the door remembers, in memory only.
#[derive(Default)]
pub(crate) struct Door {
    /// Redemptions that came in here: this seat drafts first.
    pub(super) took: BTreeSet<Hash>,
    /// The open imports by their ids.
    pub(super) imports: BTreeMap<String, super::lists::Seen>,
    /// When each bridge called here last, by its API key.
    called: BTreeMap<String, u64>,
    /// This seat reads lists as v0.2.2 does.
    #[cfg(test)]
    pub(crate) v022: bool,
}

/// A message that waits for the members.
pub(crate) struct OpenEvent {
    /// When it came here.
    pub(crate) since: u64,
    pub(crate) customer: String,
    /// Its place among the customer's, as the messenger has them.
    pub(crate) said: (u64, Vec<u64>, String),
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
        self.bridge_called(key);
        self.bridge_ready()?;
        Ok(bots)
    }

    pub(super) fn bridge_called(&mut self, key: &str) {
        self.bots_door.called.insert(key.to_string(), self.presence_now());
    }

    /// The time of the newest thing each machine signed, by its key.
    pub(super) fn bots_brought(o: &Open<Bots>) -> BTreeMap<String, u64> {
        let mut last: BTreeMap<String, u64> = BTreeMap::new();
        for (_, e) in o.shelf.roots() {
            let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
            // an event's own time is the messenger's
            let came = intakes(&recs).map(|i| i.at.min(e.life.since)).max();
            for r in recs {
                let (pk, at) = match r {
                    BotRecord::Contact(c) => (&c.pk, Some(c.said.at_ms / 1_000)),
                    BotRecord::Report(r) => (&r.pk, Some(r.said.at)),
                    BotRecord::Event(x) => (&x.event.pk, came),
                    _ => continue,
                };
                let last = last.entry(pk.clone()).or_default();
                *last = (*last).max(at.unwrap_or(0));
            }
        }
        last
    }

    /// When the present bridge of `b` was last heard of.
    pub(super) fn bots_last_contact(&self, b: &BotSet, brought: &BTreeMap<String, u64>, now: u64) -> Option<LastContact> {
        let m = b.machine.as_ref()?;
        let here = self.bots_door.called.get(&m.key).map(|at| LastContact { at: *at, here: true });
        let there = brought.get(&m.pk).filter(|at| **at > 0).map(|at| LastContact { at: (*at).min(now), here: false });
        [there, here].into_iter().flatten().max_by_key(|c| c.at)
    }

    pub(super) fn bridge_ready(&mut self) -> Told<()> {
        let now = self.presence_now();
        if !self.consulate_serves(now) || !self.bots_open().is_some_and(|o| o.shelf.meta.synced && o.level) {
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
    pub(crate) fn bridge_bots(&mut self, key: &str) -> Told<BridgeBots> {
        let bots = self.bridge_opens(key)?;
        let (o, f) = self.bridge_facts()?;
        let invites = |bot: &str| {
            let open = f.g.invites.values().filter(|i| i.bot == bot).filter_map(|i| if let Fate::Open(i) = &i.fate { Some(i) } else { None });
            open.filter(|i| f.now < i.until).map(|i| InviteRow { invite: i.invite.clone(), code: i.code.clone(), until: i.until }).collect()
        };
        let republic = self.republic_id();
        let group = &self.chain.consulate.group;
        let polls_per_min = consulate::limits_of_key(group, key).polls_per_min;
        let bots = bots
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
            .collect();
        Ok(BridgeBots { republic, polls_per_min, checks_per_min: CHECKS_PER_MIN, bots })
    }

    /// `GET /v1/bridge/customers?after=`: the customers of `bot` by id, from
    /// the one after `after` on.
    pub(crate) fn bridge_customers(&mut self, key: &str, bot: &str, after: &str) -> Told<Vec<CustomerRow>> {
        if !self.bridge_opens(key)?.iter().any(|b| b.bot == bot) {
            return Err(BridgeRefusal::NotYourBot);
        }
        let (o, f) = self.bridge_facts()?;
        let theirs = f.g.customers.iter().filter(|(id, (_, c))| c.bot == bot && id.as_str() > after);
        let lists = self.bots_all_lists(o, &f, &["email"]);
        let row = |(id, _): (&String, _)| {
            let Served::Is(c) = self.bots_served(o, &f, id) else { return None };
            let e = o.shelf.root(&hash_of(&customer_root(id)));
            let contact = e.and_then(|e| {
                e.records().filter(|h| !h.inert).find_map(|h| if let BotRecord::Contact(c) = &h.rec { Some(c.said.context.clone()) } else { None })
            });
            let context = contact.or_else(|| listed_context(&lists, id));
            Some(CustomerRow {
                context_id: self.bots_context(o, &f, c, context.as_ref()),
                context,
                customer: id.clone(),
                generation: c.gen,
                state: c.state,
                held_until: self.bots_held(o, &f, id),
            })
        };
        Ok(theirs.filter_map(row).take(PAGE_MAX).collect())
    }

    /// The context id of a customer, by their chat id, an event or the
    /// redemption that let them in.
    fn bots_context(&self, o: &Open<Bots>, f: &Facts, c: &CustomerSet, context: Option<&ExtText>) -> Option<String> {
        let secret = self.bots_secret(o, &c.bot)?;
        let (_, b) = f.g.bots.get(&c.bot)?;
        let of = |context: &str| context_id(&secret, &b.provider, &b.account, context);
        context.map(|c| of(&c.0)).or_else(|| {
            o.shelf.roots().filter(|(_, e)| e.group == c.customer || e.group == c.bot).find_map(|(_, e)| {
                self.bots_fitting(f, o, e).0.into_iter().find_map(|r| match r {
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
        let held = o.shelf.root(&id).map(|e| Self::redeemed(&self.bots_fitting(&f, o, e).0)).unwrap_or_default();
        let same = held.iter().any(|r| r.said == m.said);
        let other = held.iter().any(|r| r.said != m.said);
        let known = held.iter().any(|r| r.said == m.said && r.pk == m.pk);
        let (state, keeps) = self.bots_admission(o, &f, &m.said).map_or_else(|no| (Err(no), false), |(state, keeps)| (Ok(state), keeps));
        let reused = other && (!same || state == Ok(AdmissionState::Pending));
        if state == Ok(AdmissionState::Pending) {
            // a second content too: the members see both
            if known {
                self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
            } else if keeps {
                match self.ext_put::<Bots>(vec![BotRecord::Redemption(m)]) {
                    Ok(()) => drop(self.bots_door.took.insert(id)),
                    // older than its thirty days
                    Err(NotPut::Refused("deleted")) => return Ok(AdmissionState::Expired),
                    // as many as are kept
                    Err(NotPut::Refused("redemptions")) => {}
                    Err(why) => return Err(not_put(&why)),
                }
            }
        }
        if reused { Err(BridgeRefusal::OpReused) } else { state }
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
        let held = o.shelf.root(&hash_of(&customer_root(&m.said.customer))).map(|e| self.bots_fitting(&f, o, e).0).unwrap_or_default();
        let held = held.into_iter().find_map(|r| if let BotRecord::Contact(c) = r { Some(&c.said) } else { None });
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
            let result = if stuck.contains(&customer) {
                EventResult::AfterEarlier
            } else {
                let named = e.clone();
                let told = match self.bridge_event(e.clone(), &mut names)? {
                    EventResult::FileMissing => match self.bridge_takes_files(key, &e)? {
                        None => self.bridge_event(e, &mut names)?,
                        Some(no) => no,
                    },
                    told => told,
                };
                if matches!(told, EventResult::Stored | EventResult::Duplicate | EventResult::Conflict) {
                    // the machine had them already: the key's claim goes all the same
                    self.bridge_takes_files(key, &named)?;
                }
                told
            };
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
        let here = held.map(|e| self.bots_fitting(&f, o, e).0).unwrap_or_default();
        // before anything else: the answer to the first call may be lost
        if o.shelf.tomb(&id).is_some() || contents(&here).any(|c| c.digest == rec.digest) {
            return Ok(EventResult::Duplicate);
        }
        let conflict = contents(&here).next().is_some();
        let closed = held.is_some_and(|e| e.life.closed.is_some());
        let whole = |a| self.ext_files_unready().is_none() && o.files.as_ref().is_some_and(|b| b.holds(&a));
        let files = event_files(&rec).map_or(true, whole);
        if let Some(no) = self.bridge_event_waits(o, &f, &rec.event.said, (conflict, files)) {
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

    /// Why the event is not taken in now; `here`: with its files.
    fn bridge_event_waits(&self, o: &Open<Bots>, f: &Facts, e: &Event, (conflict, here): (bool, bool)) -> Option<EventResult> {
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
        // as the capabilities say and the upload took it
        let key = f.g.bots.get(&e.bot).and_then(|(_, b)| b.machine.as_ref()).map_or("", |m| m.key.as_str());
        let bytes = c.limits.bytes.unwrap_or_else(|| consulate::limits_of_key(&self.chain.consulate.group, key).bytes);
        if whole_bytes(e.text.as_ref(), None, &e.files) > u64::from(bytes) {
            return Some(EventResult::TooLarge);
        }
        if !here {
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
        self.note_held(molt_core::ext_store::Book::Bots);
        let behind = self.chain_behind();
        let seen = self.with_ext::<Bots, _>(|_, o| {
            let news = if behind { BTreeSet::new() } else { std::mem::take(&mut o.news) };
            (news, std::mem::take(&mut o.changed), std::mem::take(&mut o.gone))
        });
        let (news, changed, gone) = seen.unwrap_or_default();
        if gone {
            // a message's thread leaves the disk on the next round
            self.compacted_at = 0;
        }
        if !self.bots_door.took.is_empty() {
            let mut took = std::mem::take(&mut self.bots_door.took);
            took.retain(|id| self.bots_open().is_some_and(|o| o.shelf.root(id).is_some()));
            self.bots_door.took = took;
        }
        self.bots_forget_lists();
        let cards = self.settle_bot_cards();
        self.bots_admit(now);
        if changed || cards {
            self.emit_session(crate::SessionScope::Full);
        }
        if !news.is_empty() {
            self.external_events(&news);
        }
    }

    /// The open events by id.
    pub(crate) fn bots_events_open(&self) -> BTreeMap<String, OpenEvent> {
        let Some(o) = self.bots_open().filter(|o| o.is_current()) else { return BTreeMap::new() };
        let open = o.shelf.roots().filter(|(_, e)| e.life.counts());
        let event = |e: &super::Entry| {
            let recs: Vec<&BotRecord> = e.records().filter(|h| !h.inert).map(|h| &h.rec).collect();
            // where two contents contradict each other, the earlier place
            let first = contents(&recs).map(|c| &c.event.said).min_by(|a, b| event_order(a).cmp(&event_order(b)))?;
            let (at, ids, name) = event_order(first);
            let said = (at, ids, name.to_string());
            (kind_of(&recs) == Some(Kind::Event)).then(|| OpenEvent { since: e.life.since, customer: first.customer.clone(), said })
        };
        open.filter_map(|(id, e)| Some((hex::encode(id), event(e)?))).collect()
    }
}
