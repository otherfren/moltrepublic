// SPDX-License-Identifier: GPL-3.0-or-later

//! The way of a decided reply to the customer, as the DAO sees it: what the
//! bridge may send now, and what it reports.

use molt_core::consulate::bots::BotState;
use molt_core::consulate::bridge::{Report, Step};
use molt_core::consulate::door::{ActionRow, ActionView, BridgeRefusal, ReportResult, Stop, PAGE_MAX};
use molt_core::consulate::ModeValue;
use molt_core::ext_store::bots::{next_out, report_content, step_of, BotRecord, ByMachine, Delivery, DeliveryState, PartResult, ReplyText};
use molt_net::ext_frames::Hash;
use molt_storage::identity_verify;

use super::door::not_put;
use super::ground::Facts;
use super::place::is_active;
use super::{delivery_of, drafts, hash_of, Bots};
use crate::ext_store::{NotPut, Open};
use crate::State;

type Told<T> = Result<T, BridgeRefusal>;

/// A reply with what is known of its delivery.
struct Act<'a> {
    draft: &'a ReplyText,
    /// The name of its record with the whole text.
    hash: Hash,
    delivery: Delivery,
    state: DeliveryState,
    /// Until when it may be begun; `None`: no block decides it.
    until: Option<u64>,
    /// Its block may be acted on.
    out: bool,
    /// The machine that began it.
    began: Option<&'a str>,
    /// An end outside its delivery: the end of its bot, or an `off` before it
    /// began.
    closed: bool,
}

impl Act<'_> {
    fn is_ended(&self) -> bool {
        self.closed || self.state.is_ended()
    }

    fn missing(&self) -> Option<u32> {
        let parts = u32::try_from(self.delivery.parts.as_ref()?.len()).ok()?;
        (0..parts).find(|p| !self.delivery.results.contains_key(p))
    }
}

impl State {
    fn act<'a>(&self, o: &'a Open<Bots>, f: &Facts, version: &str) -> Option<Act<'a>> {
        let e = o.shelf.root(&hash_of(version))?;
        let (recs, _) = self.bots_fitting(f, o, e);
        let draft = *recs.iter().find(|r| matches!(r, BotRecord::Reply(_)))?;
        let BotRecord::Reply(draft) = draft else { return None };
        let hash = e.records().find(|h| matches!(&h.rec, BotRecord::Reply(r) if r == draft))?.hash;
        let proofs = self.bots_proofs(f, &recs, version, &e.life);
        let (pid, until) = self.decided_until(f, &recs, version, &proofs).unzip();
        let delivery = delivery_of(&recs);
        let began = recs.iter().find_map(|r| match r {
            BotRecord::Report(r) if matches!(r.said.step, Step::Begun { .. }) => Some(r.pk.as_str()),
            _ => None,
        });
        Some(Act {
            draft,
            hash,
            state: delivery.state(until.unwrap_or(u64::MAX), f.now),
            delivery,
            until,
            out: pid.is_some_and(|pid| self.bots_out(o, f, pid)),
            began,
            closed: self.reply_why(f, &recs, version, &e.life, &proofs).is_some(),
        })
    }

    /// The versions of the replies to `customer` in the order they go out:
    /// begun ones whose block went, then by their blocks.
    fn replies_to(&self, o: &Open<Bots>, f: &Facts, customer: &str) -> Vec<String> {
        let mut decided: Vec<(usize, &String)> =
            f.g.replies.iter().filter(|(_, (_, r))| r.customer == customer).filter_map(|(v, _)| Some((*f.g.order.get(v)?, v))).collect();
        decided.sort_unstable();
        let theirs = o.shelf.roots().filter(|(_, e)| e.group == customer).filter_map(|(_, e)| {
            let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
            let version = drafts(&recs).next()?.version.clone();
            (delivery_of(&recs).is_begun() && !f.g.replies.contains_key(&version)).then_some(version)
        });
        theirs.chain(decided.into_iter().map(|(_, v)| v.clone())).collect()
    }

    /// The reply to `customer` that is at its turn. One whose text did not
    /// come yet holds the later ones too.
    fn at_its_turn(&self, o: &Open<Bots>, f: &Facts, customer: &str) -> Option<String> {
        next_out(self.replies_to(o, f, customer).into_iter().map(|v| {
            let state = match self.act(o, f, &v) {
                Some(a) if a.is_ended() => DeliveryState::Done,
                Some(a) => a.state,
                None if o.shelf.tomb(&hash_of(&v)).is_some() => DeliveryState::Done,
                None if f.g.replies.get(&v).is_some_and(|(_, r)| f.now >= r.until) => DeliveryState::Expired,
                None => DeliveryState::Waiting,
            };
            (v, state)
        }))
    }

    /// Why nothing more of it may be sent now.
    fn act_stops(&self, o: &Open<Bots>, f: &Facts, a: &Act) -> Option<Stop> {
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
        if a.state == DeliveryState::Uncertain {
            return Some(Stop::Uncertain);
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
        (self.at_its_turn(o, f, &d.customer).as_ref() != Some(&d.version)).then_some(Stop::Earlier)
    }

    /// `GET /v1/bridge/actions?bot=&after=`: what is not at its end, by
    /// customer and turn. `after` is the last id of the page before; one that
    /// is gone starts anew.
    pub(crate) fn bridge_actions(&mut self, key: &str, bot: &str, after: Option<&str>) -> Told<Vec<ActionRow>> {
        if !self.bridge_opens(key)?.iter().any(|b| b.bot == bot) {
            return Err(BridgeRefusal::NotYourBot);
        }
        let (o, f) = self.bridge_facts()?;
        let mut all: Vec<ActionRow> = Vec::new();
        for customer in f.g.customers.iter().filter(|(_, (_, c))| c.bot == bot).map(|(id, _)| id) {
            for version in self.replies_to(o, &f, customer) {
                let Some(a) = self.act(o, &f, &version) else { continue };
                if a.delivery.is_begun() || a.out {
                    let state = if a.is_ended() { DeliveryState::Done } else { a.state };
                    all.push(ActionRow { action: version, customer: customer.clone(), state });
                }
            }
        }
        let from = after.and_then(|v| all.iter().position(|a| a.action == v)).map_or(0, |at| at + 1);
        Ok(all.into_iter().skip(from).filter(|a| !a.state.is_ended()).take(PAGE_MAX).collect())
    }

    /// `GET /v1/bridge/actions/{id}`.
    pub(crate) fn bridge_action(&mut self, key: &str, id: &str) -> Told<ActionView> {
        let bots = self.bridge_opens(key)?;
        let (o, f) = self.bridge_facts()?;
        let id = Self::action_id(id)?;
        let a = self.act(o, &f, id).filter(|a| a.out || a.delivery.is_begun()).ok_or(BridgeRefusal::NotFound)?;
        if !bots.iter().any(|b| b.bot == a.draft.bot) {
            return Err(BridgeRefusal::NotFound);
        }
        let mut stop = self.act_stops(o, &f, &a);
        let text = if stop.is_none() { self.bots_full(o, &a.hash) } else { None };
        let text = if let Some(BotRecord::Reply(r)) = text { r.text } else { None };
        if stop.is_none() && text.is_none() && a.draft.text.is_some() {
            // its file does not read
            return Err(BridgeRefusal::Busy);
        }
        let next = a.missing();
        if stop.is_none() && a.delivery.is_begun() && next.is_none() {
            stop = Some(Stop::Uncertain);
        }
        Ok(ActionView {
            action: id.to_string(),
            bot: a.draft.bot.clone(),
            customer: a.draft.customer.clone(),
            gen: a.draft.gen,
            state: a.state,
            until: a.until,
            stop,
            next,
            contradicted: a.delivery.contradicted,
            parts: a.delivery.parts,
            results: a.delivery.results,
            text,
            files: a.draft.files.clone(),
        })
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

    /// `POST /v1/bridge/receipts`. An earlier machine reports what it began,
    /// under whatever key.
    pub(crate) fn bridge_report(&mut self, key: &str, m: ByMachine<Report>) -> Told<ReportResult> {
        let group = &self.chain.consulate.group;
        let runs = molt_core::consulate::bots::bots_of_key(group, key).iter().any(|b| b.bot == m.said.bot);
        self.bridge_ready()?;
        let (o, f) = self.bridge_facts()?;
        let (_, bot) = f.g.bots.get(&m.said.bot).filter(|(_, b)| b.state != BotState::Ended).ok_or(BridgeRefusal::NotYourBot)?;
        let present = runs && bot.machine.as_ref().is_some_and(|x| x.pk == m.pk);
        if !identity_verify(&m.pk, &m.said.signed_bytes(&self.republic_id()), &m.sig) {
            return Err(BridgeRefusal::Machine);
        }
        m.said.check().map_err(|why| BridgeRefusal::Malformed { why })?;
        let a = self.act(o, &f, &m.said.action).filter(|a| a.draft.bot == m.said.bot && (a.out || a.delivery.is_begun()));
        let past = a.as_ref().is_some_and(|a| a.began == Some(m.pk.as_str())) && bot.past.contains(&m.pk);
        if !present && !past {
            return Err(if runs { BridgeRefusal::Machine } else { BridgeRefusal::NotYourBot });
        }
        let a = a.ok_or(BridgeRefusal::NotFound)?;
        let said = report_content(&m.said);
        let e = o.shelf.root(&hash_of(&m.said.action)).ok_or(BridgeRefusal::NotFound)?;
        let reports = || e.records().filter_map(|h| if let BotRecord::Report(r) = &h.rec { Some(&r.said) } else { None });
        if reports().any(|r| report_content(r) == said) {
            self.ext_keep_own::<Bots>(Vec::new()).map_err(|e| not_put(&e))?;
            return Ok(ReportResult::Duplicate);
        }
        if let Some(no) = self.report_refused(o, &f, &a, &m.said.step) {
            return Err(no);
        }
        let step = step_of(&m.said.step);
        let result = |r: &Report| matches!(r.step, Step::Accepted { .. } | Step::Refused { .. });
        // a doubt that gets its answer is no contradiction
        let contradicts = reports().any(|r| match &m.said.step {
            Step::Accepted { part, .. } | Step::Refused { part, .. } => result(r) && step_of(&r.step).1 == *part,
            Step::Uncertain { part, .. } => result(r) && step_of(&r.step).1 == *part,
            _ => step.0 > 4 && step_of(&r.step).0 > 4,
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
    fn report_refused(&self, o: &Open<Bots>, f: &Facts, a: &Act, step: &Step) -> Option<BridgeRefusal> {
        let before = |part: u32| a.missing().filter(|p| *p < part).map(|part| BridgeRefusal::PartBefore { part });
        match step {
            Step::Begun { .. } if a.delivery.is_begun() => Some(BridgeRefusal::Conflict),
            Step::Begun { .. } => self.act_stops(o, f, a).map(|stop| BridgeRefusal::Stopped { stop }),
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
}
