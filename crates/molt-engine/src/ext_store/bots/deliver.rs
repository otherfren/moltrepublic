// SPDX-License-Identifier: GPL-3.0-or-later

//! The way of a decided reply to the customer, as the DAO sees it: what the
//! bridge may send now, and what it reports.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{BotState, Closes};
use molt_core::consulate::bridge::{Report, Step};
use molt_core::consulate::desk::SeatsHave;
use molt_core::consulate::door::{ActionRow, ActionView, Begun, BridgeRefusal, ReportResult, ReportTold, Stop, AHEAD_MS, PAGE_MAX};
use molt_core::consulate::ModeValue;
use molt_core::ext_store::ExtText;
use molt_core::ext_store::bots::{majority, next_out, place_of, report_content, report_name, step_of, BotRecord, ByMachine, Delivery, DeliveryState, PartResult, ReplyText};
use molt_net::ext_frames::Hash;
use molt_storage::identity_verify;

use super::door::not_put;
use super::ground::Facts;
use super::place::is_active;
use super::{agreed, contents, delivery_of, drafts, hash_of, most_named, named, reports, Bots, Told};
use crate::ext_store::{NotPut, Open};
use crate::State;

/// A reply with what is known of its delivery.
pub(super) struct Act<'a> {
    pub(super) draft: &'a ReplyText,
    /// The name of its record with the whole text.
    pub(super) hash: Hash,
    pub(super) delivery: Delivery,
    pub(super) state: DeliveryState,
    /// Until when it may be begun; `None`: no block decides it.
    pub(super) until: Option<u64>,
    /// Its block may be acted on.
    out: bool,
    /// The machines that told a `begun`, and those that told of a part: they
    /// may have gone on with it.
    began: BTreeSet<&'a str>,
    told: BTreeSet<&'a str>,
    /// The seats that have what comes before the next part, where too few do.
    pub(super) seats: Option<Stop>,
    /// How many have it, where one that is away may still help.
    pub(super) away: Option<SeatsHave>,
    /// The part a person has to settle: another machine than the present one
    /// may have sent it, or the seats never agree on the result before it.
    pub(super) doubt: Option<u32>,
    /// An end outside its delivery: the end of its bot, or an `off` before it
    /// began.
    closed: bool,
}

impl Act<'_> {
    fn is_ended(&self) -> bool {
        self.closed || self.state.is_ended()
    }

    fn missing(&self) -> Option<u32> {
        missing_of(&self.delivery)
    }
}

/// The first part without a result.
fn missing_of(d: &Delivery) -> Option<u32> {
    let parts = u32::try_from(d.parts.as_ref()?.len()).ok()?;
    (0..parts).find(|p| !d.results.contains_key(p))
}

/// What a majority names of the beginning, of the part before the next one or
/// of the next one, and no report here says: nothing is sent before it came.
/// `true`: the beginning.
fn awaited<'a>(recs: &'a [&'a BotRecord], seats: &'a BTreeSet<String>, d: &Delivery) -> Option<(bool, &'a String)> {
    let next = missing_of(d).or_else(|| u32::try_from(d.parts.as_ref()?.len()).ok());
    let parts = next.into_iter().flat_map(|next| next.checked_sub(1).into_iter().chain([next])).map(place_of);
    let is_here = |name: &String| reports(recs).any(|r| report_name(r) == *name);
    std::iter::once(0).chain(parts).find_map(|place| Some((place == 0, agreed(recs, seats, place).filter(|name| !is_here(name))?)))
}

/// Why the next part waits: too few seats name what comes before it, the
/// beginning or the result of the part before, or this one did not get it yet.
/// Where some name what a former machine told and others the word of the
/// `present` one, a person looks: whoever is away may have given leave.
/// Beside it how many have it, unless no seat that is away can help.
pub(in crate::ext_store) fn seats_stop(recs: &[&BotRecord], seats: &BTreeSet<String>, d: &Delivery, present: Option<&str>) -> Option<(Stop, Option<SeatsHave>)> {
    let need = majority(seats.len());
    // `None`: enough name one. Those that named another never name this one
    let stop = |place: usize, never: Stop| {
        let have = most_named(recs, seats, place).map_or(0, |(n, _)| n);
        let lost = seats.len() + have < need + named(recs, seats, place).count();
        let names: BTreeSet<&String> = named(recs, seats, place).collect();
        let split = names.len() > 1 && reports(recs).any(|r| present != Some(&r.pk) && names.contains(&report_name(r)));
        let away = (!lost).then_some(SeatsHave { have, need });
        (have < need).then_some((if lost || split { never } else { Stop::Seats { have, need } }, away))
    };
    if d.is_begun() {
        if let Some(why) = stop(0, Stop::Contradicts) {
            return Some(why);
        }
    }
    if awaited(recs, seats, d).is_some() {
        // short of this seat's own
        return Some((Stop::Seats { have: need - 1, need }, None));
    }
    let next = missing_of(d).or_else(|| u32::try_from(d.parts.as_ref()?.len()).ok())?;
    stop(place_of(next.checked_sub(1)?), Stop::Uncertain)
}

/// The machines that may have got leave for `part`: who told what comes before
/// it, as a majority names it, and while none does whoever told one.
fn senders<'a>(recs: &'a [&'a BotRecord], seats: &BTreeSet<String>, part: u32) -> BTreeSet<&'a str> {
    let before = part.checked_sub(1);
    let place = before.map_or(0, place_of);
    let is = |r: &ByMachine<Report>| match (step_of(&r.said.step), before) {
        ((1, _), None) => true,
        ((2 | 3, p), Some(before)) => p == before,
        _ => false,
    };
    let all: Vec<&ByMachine<Report>> = reports(recs).filter(|r| is(r)).collect();
    match agreed(recs, seats, place).and_then(|name| all.iter().find(|r| report_name(r) == *name)) {
        Some(one) => BTreeSet::from([one.pk.as_str()]),
        None => all.into_iter().map(|r| r.pk.as_str()).collect(),
    }
}

/// Why the time of a `begun` is none it may have, whatever is stored.
fn begun_at_odds(f: &Facts, a: &Act, said: &Report) -> Option<BridgeRefusal> {
    match said.step {
        Step::Begun { .. } if said.at > f.now.saturating_add(AHEAD_MS / 1_000) => Some(BridgeRefusal::Ahead),
        Step::Begun { .. } if a.until.is_some_and(|until| said.at >= until) => Some(BridgeRefusal::Stopped { stop: Stop::Ended }),
        _ => None,
    }
}

impl State {
    pub(super) fn act<'a>(&self, o: &'a Open<Bots>, f: &Facts, version: &str) -> Option<Act<'a>> {
        let e = o.shelf.root(&hash_of(version))?;
        let (recs, _) = self.bots_fitting(f, o, e);
        let draft = *recs.iter().find(|r| matches!(r, BotRecord::Reply(_)))?;
        let BotRecord::Reply(draft) = draft else { return None };
        let hash = e.records().find(|h| matches!(&h.rec, BotRecord::Reply(r) if r == draft))?.hash;
        let proofs = self.bots_proofs(f, &recs, version, &e.life);
        let (pid, until) = self.decided_until(f, &recs, version, &proofs).unzip();
        let delivery = delivery_of(&recs, f);
        let present = f.g.machine(&draft.bot);
        let (mut seats, away) = seats_stop(&recs, &f.seats, &delivery, present).unzip();
        let awaited = awaited(&recs, &f.seats, &delivery);
        let is_held = |name: &String| e.records().any(|h| matches!(&h.rec, BotRecord::Report(r) if report_name(r) == *name));
        if let Some((begins, _)) = awaited.filter(|(_, name)| is_held(name)) {
            // it is here, and the chain does not have its machine
            seats = Some(if begins { Stop::Contradicts } else { Stop::Uncertain });
        }
        // who may have sent it is known once that came
        let comes = awaited.is_some() && matches!(seats, Some(Stop::Seats { .. }));
        let by = |steps: std::ops::RangeInclusive<u8>| -> BTreeSet<&'a str> {
            let told = |r: &&'a BotRecord| if let BotRecord::Report(r) = *r { steps.contains(&step_of(&r.said.step).0).then_some(r.pk.as_str()) } else { None };
            recs.iter().filter_map(told).collect()
        };
        let doubt = missing_of(&delivery).filter(|_| !comes).filter(|part| {
            let may = senders(&recs, &f.seats, *part);
            // nobody can tell who had leave where the seats never agree on what comes before
            seats == Some(Stop::Uncertain) || !may.is_empty() && !present.is_some_and(|pk| may.contains(pk))
        });
        let mut state = delivery.state(until.unwrap_or(u64::MAX), f.now);
        if !delivery.is_begun() && self.outrun(o, f, version, &draft.customer) {
            state = DeliveryState::Expired;
        } else if doubt.is_some() && !state.is_ended() {
            state = DeliveryState::Uncertain;
        }
        Some(Act {
            draft,
            hash,
            state,
            doubt,
            delivery,
            until,
            out: pid.is_some_and(|pid| self.bots_out(o, f, pid)),
            began: by(1..=1),
            told: by(1..=4),
            seats,
            away: away.flatten(),
            closed: self.reply_why(o, f, &recs, version, &e.life, &proofs).is_some(),
        })
    }

    /// The versions of the replies to `customer` in the order they go out:
    /// begun ones whose block went, then by their blocks.
    fn replies_to(&self, o: &Open<Bots>, f: &Facts, customer: &str) -> Vec<String> {
        let mut decided: Vec<(usize, &String)> =
            f.g.replies.iter().filter(|(_, (_, r))| r.customer == customer).filter_map(|(v, _)| Some((*f.g.order.get(v)?, v))).collect();
        decided.sort_unstable();
        let theirs = o.shelf.roots().filter(|(_, e)| e.group == customer).filter_map(|(_, e)| {
            let (recs, _) = self.bots_fitting(f, o, e);
            let version = drafts(&recs).next()?.version.clone();
            (delivery_of(&recs, f).is_begun() && !f.g.replies.contains_key(&version)).then_some(version)
        });
        theirs.chain(decided.into_iter().map(|(_, v)| v.clone())).collect()
    }

    /// The replies to `customer` in their order, and where each stands. One
    /// whose text did not come yet holds the later ones too.
    fn turns(&self, o: &Open<Bots>, f: &Facts, customer: &str) -> Vec<(String, DeliveryState)> {
        let one = |v: String| {
            let state = match self.act(o, f, &v) {
                Some(a) if a.is_ended() => DeliveryState::Done,
                Some(a) => a.state,
                None if o.shelf.tomb(&hash_of(&v)).is_some() => DeliveryState::Done,
                None if f.g.replies.get(&v).is_some_and(|(_, r)| f.now >= r.until) => DeliveryState::Expired,
                None => DeliveryState::Waiting,
            };
            (v, state)
        };
        self.replies_to(o, f, customer).into_iter().map(one).collect()
    }

    /// Why nothing more of it may be sent now.
    pub(super) fn act_stops(&self, o: &Open<Bots>, f: &Facts, a: &Act) -> Option<Stop> {
        let d = a.draft;
        if a.is_ended() {
            return Some(Stop::Ended);
        }
        if a.until.is_none() {
            return Some(Stop::Displaced);
        }
        if !is_active(f, &d.customer, d.gen) {
            return Some(Stop::GenerationOver);
        }
        if a.delivery.begun_twice {
            return Some(Stop::Contradicts);
        }
        if a.state == DeliveryState::Uncertain {
            return Some(Stop::Uncertain);
        }
        if a.seats.is_some() {
            return a.seats;
        }
        let on = f.g.bots.get(&d.bot).is_some_and(|(_, b)| b.state == BotState::On);
        if f.g.mode.value != ModeValue::On || !on {
            return Some(Stop::Paused);
        }
        if let Some(until) = self.bots_held(o, f, &d.customer) {
            return Some(Stop::Held { until });
        }
        if !a.out {
            return Some(Stop::Waits);
        }
        (next_out(self.turns(o, f, &d.customer)).as_ref() != Some(&d.version)).then_some(Stop::Earlier)
    }

    /// What the messenger calls the messages it closes.
    fn answered(&self, o: &Open<Bots>, f: &Facts, r: &ReplyText) -> Vec<String> {
        let name = |c: &Closes| {
            let (recs, _) = self.bots_fitting(f, o, o.shelf.root(&hash_of(&c.event))?);
            let event = contents(&recs).find(|e| e.digest == c.digest)?;
            Some(event.event.said.provider_event.clone())
        };
        r.closes.iter().filter_map(name).collect()
    }

    /// `GET /v1/bridge/actions?bot=&after=`: what is not at its end, by
    /// customer and turn. `after` is the last id of the page before; one that
    /// is gone starts anew.
    pub(crate) fn bridge_actions(&mut self, key: &str, bot: &str, after: Option<&str>) -> Told<Vec<ActionRow>> {
        if !self.bridge_opens(key)?.iter().any(|b| b.bot == bot) {
            return Err(BridgeRefusal::NotYourBot);
        }
        let (o, f) = self.bridge_facts()?;
        let machine = f.g.machine(bot).map(str::to_string);
        let mut all: Vec<(ActionRow, Act)> = Vec::new();
        for customer in f.g.customers.iter().filter(|(_, (_, c))| c.bot == bot).map(|(id, _)| id) {
            for version in self.replies_to(o, &f, customer) {
                let Some(a) = self.act(o, &f, &version) else { continue };
                if a.delivery.is_begun() || a.out {
                    let state = if a.is_ended() { DeliveryState::Done } else { a.state };
                    all.push((ActionRow { action: version, customer: customer.clone(), answers: self.answered(o, &f, a.draft), state, stop: None, machine: machine.clone() }, a));
                }
            }
        }
        let from = after.and_then(|v| all.iter().position(|(row, _)| row.action == v)).map_or(0, |at| at + 1);
        let page = all.into_iter().skip(from).filter(|(row, _)| !row.state.is_ended()).take(PAGE_MAX);
        Ok(page.map(|(row, a)| ActionRow { stop: self.act_stops(o, &f, &a), ..row }).collect())
    }

    /// `GET /v1/bridge/actions/{id}`.
    pub(crate) fn bridge_action(&mut self, key: &str, id: &str) -> Told<ActionView> {
        let bots = self.bridge_opens(key)?;
        // a seat counts once its mark is on disk, this one too
        self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
        let (o, f) = self.bridge_facts()?;
        let id = Self::action_id(id)?;
        let a = self.act(o, &f, id).filter(|a| a.out || a.delivery.is_begun()).ok_or(BridgeRefusal::NotFound)?;
        if !bots.iter().any(|b| b.bot == a.draft.bot) {
            return Err(BridgeRefusal::NotFound);
        }
        let stop = self.act_stops(o, &f, &a);
        let text = if stop.is_none() { self.bots_full(o, &a.hash) } else { None };
        let text = if let Some(BotRecord::Reply(r)) = text { r.text } else { None };
        if stop.is_none() && text.is_none() && a.draft.text.is_some() {
            // its file does not read
            return Err(BridgeRefusal::Busy);
        }
        let told = a.delivery.results.values().any(|r| matches!(r, PartResult::Uncertain { .. }));
        let next = a.missing().filter(|_| !told && a.doubt.is_none() && !a.delivery.begun_twice && !a.delivery.is_said_only());
        // what never began has no parts
        let mut results = if a.delivery.is_begun() { a.delivery.results } else { BTreeMap::new() };
        if let Some(part) = a.doubt {
            results.insert(part, PartResult::Uncertain { reason: ExtText(String::new()) });
        }
        let view = ActionView {
            action: id.to_string(),
            bot: a.draft.bot.clone(),
            customer: a.draft.customer.clone(),
            gen: a.draft.gen,
            answers: self.answered(o, &f, a.draft),
            state: a.state,
            until: a.until,
            stop,
            machine: f.g.machine(&a.draft.bot).map(str::to_string),
            next,
            contradicted: a.delivery.contradicted,
            begun: a.delivery.begun.map(|(machine, at)| Begun { machine, at }),
            parts: a.delivery.parts,
            results,
            text,
            files: a.draft.files.clone(),
        };
        if matches!(view.stop, Some(Stop::Seats { .. })) {
            // a lost frame would hold it up to the next summary
            self.with_ext::<Bots, _>(|_, o| Self::ext_summary_soon(o));
        }
        Ok(view)
    }

    /// An id as a bridge gave it; any other text is one nobody has.
    fn action_id(id: &str) -> Told<&str> {
        let ok = id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then_some(id).ok_or(BridgeRefusal::NotFound)
    }

    /// A record with its whole text.
    pub(super) fn bots_full(&self, o: &Open<Bots>, hash: &Hash) -> Option<BotRecord> {
        BotRecord::from_bytes(&self.ext_bytes(o, hash)?).ok()
    }

    /// `POST /v1/bridge/receipts`. An earlier machine reports what it began or
    /// went on with, under whatever key.
    pub(crate) fn bridge_report(&mut self, key: &str, m: ByMachine<Report>) -> Told<ReportTold> {
        let id = m.said.action.clone();
        let begins = if let Step::Begun { parts } = &m.said.step { Some((Some((m.pk.clone(), m.said.at)), Some(parts.clone()))) } else { None };
        let mut result = self.bridge_reported(key, m)?;
        let now = self.presence_now();
        self.with_ext::<Bots, _>(|st, o| st.ext_sweep(o, now));
        self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
        let (o, f) = self.bridge_facts()?;
        let a = self.act(o, &f, &id);
        let mut stop = a.as_ref().map_or(Some(Stop::Ended), |a| self.act_stops(o, &f, a));
        let another = |a: &Act| begins.as_ref().is_some_and(|(begun, parts)| a.delivery.begun_twice || (&a.delivery.begun, &a.delivery.parts) != (begun, parts));
        if a.as_ref().is_some_and(another) {
            if !matches!(stop, Some(Stop::Ended | Stop::Displaced | Stop::GenerationOver)) {
                stop = Some(Stop::Contradicts);
            }
            if result == ReportResult::Duplicate {
                result = ReportResult::Contradicts;
            }
        }
        Ok(ReportTold { result, stop })
    }

    fn bridge_reported(&mut self, key: &str, m: ByMachine<Report>) -> Told<ReportResult> {
        let group = &self.chain.consulate.group;
        let runs = molt_core::consulate::bots::bots_of_key(group, key).iter().any(|b| b.bot == m.said.bot);
        if runs {
            self.bridge_called(key);
        }
        self.bridge_ready()?;
        // the same for a bot nobody knows
        m.said.check().map_err(|why| BridgeRefusal::Malformed { why })?;
        let (o, f) = self.bridge_facts()?;
        let (_, bot) = f.g.bots.get(&m.said.bot).filter(|(_, b)| b.state != BotState::Ended).ok_or(BridgeRefusal::NotYourBot)?;
        let present = runs && bot.machine.as_ref().is_some_and(|x| x.pk == m.pk);
        if !identity_verify(&m.pk, &m.said.signed_bytes(&self.republic_id()), &m.sig) {
            return Err(if runs { BridgeRefusal::Machine } else { BridgeRefusal::NotYourBot });
        }
        let a = self.act(o, &f, &m.said.action).filter(|a| a.draft.bot == m.said.bot && (a.out || a.delivery.is_begun()));
        let begins = matches!(m.said.step, Step::Begun { .. });
        let had = |a: &Act| if begins { a.began.contains(m.pk.as_str()) } else { a.told.contains(m.pk.as_str()) };
        let past = a.as_ref().is_some_and(had) && bot.past.contains(&m.pk);
        if !present && !past {
            return Err(if runs { BridgeRefusal::Machine } else { BridgeRefusal::NotYourBot });
        }
        let a = a.ok_or(BridgeRefusal::NotFound)?;
        let said = report_name(&m);
        let e = o.shelf.root(&hash_of(&m.said.action)).ok_or(BridgeRefusal::NotFound)?;
        // what the chain does not vouch for now settles nothing here
        let recs = self.bots_fitting(&f, o, e).0;
        if let Some(no) = begun_at_odds(&f, &a, &m.said) {
            return Err(no);
        }
        if reports(&recs).any(|r| report_name(r) == said) {
            self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
            return Ok(ReportResult::Duplicate);
        }
        if let Some(no) = self.report_refused(o, &f, &a, &m.said) {
            return Err(no);
        }
        let step = step_of(&m.said.step);
        // two machines may say the same
        let result = |r: &Report| {
            matches!(r.step, Step::Accepted { .. } | Step::Refused { .. }) && report_content(r) != report_content(&m.said)
        };
        // a doubt that gets its answer is no contradiction
        let in_doubt = a.delivery.is_said_only();
        let contradicts = reports(&recs).map(|r| &r.said).any(|r| match &m.said.step {
            Step::Accepted { part, .. } | Step::Refused { part, .. } => result(r) && step_of(&r.step).1 == *part,
            Step::Uncertain { part, .. } => result(r) && step_of(&r.step).1 == *part,
            // one of another machine without a majority is none
            Step::Begun { .. } => step_of(&r.step).0 == step.0 && (a.delivery.begun.is_some() || a.delivery.unseen),
            _ => step.0 > 4 && step_of(&r.step).0 > 4 && !in_doubt,
        });
        match self.ext_put::<Bots>(vec![BotRecord::Report(m)]) {
            Ok(()) if contradicts => Ok(ReportResult::Contradicts),
            Ok(()) => Ok(ReportResult::Stored),
            // as many as are kept of one step
            Err(NotPut::Refused("reports")) => Err(BridgeRefusal::Conflict),
            Err(why) => Err(not_put(&why)),
        }
    }

    /// Why a report does not follow from what is stored. `begun` comes before
    /// anything, and each part after those before it: so one part at most is
    /// in doubt when a machine is lost.
    fn report_refused(&self, o: &Open<Bots>, f: &Facts, a: &Act, said: &Report) -> Option<BridgeRefusal> {
        let before = |part: u32| a.missing().filter(|p| *p < part).map(|part| BridgeRefusal::PartBefore { part });
        match &said.step {
            // kept beside the first: nothing more is handed out
            Step::Begun { .. } if a.delivery.is_begun() => None,
            Step::Begun { .. } => self.begun_refused(o, f, a).map(|stop| BridgeRefusal::Stopped { stop }),
            Step::Accepted { part, .. } | Step::Refused { part, .. } | Step::Uncertain { part, .. } => {
                let Some(parts) = &a.delivery.parts else { return Some(BridgeRefusal::NotBegun) };
                if usize::try_from(*part).map_or(true, |p| p >= parts.len()) {
                    return Some(BridgeRefusal::Malformed { why: "part: not one of `begun`".to_string() });
                }
                before(*part)
            }
            Step::Done => {
                if a.delivery.parts.is_none() {
                    return Some(BridgeRefusal::NotBegun);
                }
                let doubt = a.delivery.results.iter().find(|(_, r)| matches!(r, PartResult::Uncertain { .. })).map(|(p, _)| *p);
                a.missing().or(doubt).map(|part| BridgeRefusal::PartBefore { part })
            }
            Step::Expired if a.delivery.is_begun() => Some(BridgeRefusal::Conflict),
            Step::Cancelled | Step::Expired | Step::CustomerLeft => None,
        }
    }

    /// Why a `begun` never was one. What was begun in time counts,
    /// whatever would stop it now: another door may have heard of it first.
    fn begun_refused(&self, o: &Open<Bots>, f: &Facts, a: &Act) -> Option<Stop> {
        let d = a.draft;
        if a.delivery.state(u64::MAX, f.now).is_ended() || self.outrun(o, f, &d.version, &d.customer) {
            return Some(Stop::Ended);
        }
        if a.delivery.is_said_only() {
            return Some(Stop::Uncertain);
        }
        // its own beginning would end one before it that has none yet
        let turns = self.turns(o, f, &d.customer);
        turns.iter().take_while(|(v, _)| *v != d.version).any(|(_, s)| !s.is_ended()).then_some(Stop::Earlier)
    }
}
