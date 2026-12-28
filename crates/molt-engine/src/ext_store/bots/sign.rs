// SPDX-License-Identifier: GPL-3.0-or-later

//! What this seat signs, going by its store: read from the records and the
//! chain of now, never from the last sweep.

use molt_core::consulate::bots::{self, Reply};
use molt_core::consulate::{self, ConsulateRefusal};
use molt_core::ext_store::bots::{majority, BotRecord};

use super::ground::Facts;
use super::place::{has_content, is_active};
use super::{delivery_of, drafts, hash_of, kind_of, whose, Bots, Kind};
use crate::ext_store::Open;
use crate::State;

/// What a decision on an event goes by.
pub(crate) enum On<'a> {
    /// A discard names the key of the event's bot.
    Key(&'a str),
    /// A reply names its customer, their generation and the content it answers.
    Reply { customer: &'a str, gen: u32, digest: &'a str },
}

impl State {
    fn bots_current(&self) -> Result<(&Open<Bots>, Facts), ConsulateRefusal> {
        let o = self.bots_open().filter(|o| o.is_current()).ok_or(ConsulateRefusal::StoreBehind)?;
        let new = u64::from(consulate::settings_of(&self.chain.consulate.group).retention_secs);
        let retention = o.shelf.meta.retention.map_or(new, |r| new.max(r.into()));
        Ok((o, self.bots_facts(retention, Default::default(), self.presence_now())))
    }

    /// Why this seat signs nothing now that ends event `event`. What the store
    /// holds as closed, or not at all, stays closed.
    pub(crate) fn bots_event_blocker(&self, event: &str, on: &On) -> Option<ConsulateRefusal> {
        match self.bots_current() {
            Ok((o, f)) => self.event_blocker(o, &f, event, on),
            Err(why) => Some(why),
        }
    }

    fn event_blocker(&self, o: &Open<Bots>, f: &Facts, event: &str, on: &On) -> Option<ConsulateRefusal> {
        let id = hash_of(event);
        if o.shelf.tomb(&id).is_some() {
            return Some(ConsulateRefusal::RequestClosed);
        }
        let Some(e) = o.shelf.root(&id) else { return Some(ConsulateRefusal::ContentAwaited) };
        let (recs, _) = self.bots_fitting(f, o, e);
        let (Some(Kind::Event), Some((bot, customer, gen))) = (kind_of(&recs), whose(&recs)) else {
            return Some(ConsulateRefusal::ContentAwaited);
        };
        let proofs = self.bots_proofs(f, &recs, event, &e.life);
        if !is_active(f, customer, gen) || self.event_why(f, &recs, event, &proofs).is_some() {
            return Some(ConsulateRefusal::RequestClosed);
        }
        match on {
            On::Key(key) => {
                let runs = f.g.bots.get(bot).and_then(|(_, b)| b.machine.as_ref()).is_some_and(|m| m.key == *key);
                (!runs).then_some(ConsulateRefusal::RequestUnknown)
            }
            On::Reply { customer: c, gen: g, .. } if *c != customer || *g != gen => Some(ConsulateRefusal::RequestUnknown),
            On::Reply { digest, .. } => {
                let whole = has_content(&recs, digest) && e.records().all(|h| o.is_whole(e, &h.rec));
                (!whole).then_some(ConsulateRefusal::ContentAwaited)
            }
        }
    }

    /// The same of a reply.
    pub(crate) fn bots_reply_blocker(&self, r: &Reply) -> Option<ConsulateRefusal> {
        let (o, f) = match self.bots_current() {
            Ok(found) => found,
            Err(ConsulateRefusal::StoreBehind) => return Some(ConsulateRefusal::StoreComparing),
            Err(why) => return Some(why),
        };
        if let Some(why) = Self::bots_until_blocker(&f, r) {
            return Some(why);
        }
        let id = hash_of(&r.version);
        if o.shelf.tomb(&id).is_some() {
            return Some(ConsulateRefusal::MessageClosed);
        }
        let Some(e) = o.shelf.root(&id) else { return Some(ConsulateRefusal::ContentAwaited) };
        let (recs, _) = self.bots_fitting(&f, o, e);
        let Some(d) = drafts(&recs).find(|d| d.customer == r.customer && d.gen == r.gen && d.closes == r.closes) else {
            return Some(ConsulateRefusal::VersionUnknown);
        };
        // only a majority whose lists it names lets it go out
        let now = self.bots_lists(o);
        let is_named = |seat: &String| now.get(seat).is_some_and(|list| d.lists.get(seat) == Some(list));
        let need = majority(f.seats.len());
        if !is_named(&f.me) {
            return Some(ConsulateRefusal::DraftOutdated);
        }
        if f.seats.iter().filter(|seat| is_named(seat)).count() < need {
            // A peer's matching list may arrive later, even if we already have an older one.
            let named = f.seats.iter().filter(|seat| d.lists.contains_key(*seat)).count();
            return Some(if named < need { ConsulateRefusal::DraftOutdated } else { ConsulateRefusal::ListsMissing });
        }
        if !e.records().all(|h| o.is_whole(e, &h.rec)) {
            return Some(ConsulateRefusal::ContentAwaited);
        }
        let mut life = e.life.clone();
        life.since = f.now;
        let proofs = self.bots_proofs(&f, &recs, &r.version, &life);
        if !is_active(&f, &r.customer, r.gen) || self.reply_why(o, &f, &recs, &r.version, &life, &proofs).is_some() {
            return Some(ConsulateRefusal::MessageClosed);
        }
        let on = |digest| On::Reply { customer: &r.customer, gen: r.gen, digest };
        let events = r.closes.iter().find_map(|c| self.event_blocker(o, &f, &c.event, &on(&c.digest)));
        if events.is_some() {
            return events;
        }
        let events: Vec<&str> = r.closes.iter().map(|c| c.event.as_str()).collect();
        let before = self.begun_before(o, &f, &r.customer, &events);
        if before.iter().any(|v| *v != r.version && !r.after.contains(v)) {
            return Some(ConsulateRefusal::SentBefore);
        }
        let lost = bots::next_pushed_out(&self.chain.consulate.group).is_some_and(|(_, old)| !self.reply_ended(o, &f, &old));
        let open = f.g.replies.values().filter(|(_, x)| x.customer == r.customer && !self.reply_ended(o, &f, x)).count();
        (lost || open >= bots::REPLIES_OPEN).then_some(ConsulateRefusal::Undelivered)
    }

    /// The replies to one of `events` whose delivery began: what reached the
    /// customer is not undone by a displaced block. As long as the store has
    /// them, a new reply names them.
    pub(super) fn begun_before(&self, o: &Open<Bots>, f: &Facts, customer: &str, events: &[&str]) -> Vec<String> {
        let on = |recs: &[&BotRecord]| {
            let d = drafts(recs).next().filter(|d| d.closes.iter().any(|c| events.contains(&c.event.as_str())))?;
            delivery_of(recs, f).is_begun().then(|| d.version.clone())
        };
        let theirs = o.shelf.roots().filter(|(_, e)| e.group == customer);
        theirs.filter_map(|(_, e)| on(&self.bots_fitting(f, o, e).0)).collect()
    }

    /// Whether a reply on the chain is at its end, as far as another may push
    /// it out: by the store, by the end of its bot, or long past its time.
    fn reply_ended(&self, o: &Open<Bots>, f: &Facts, r: &Reply) -> bool {
        let id = hash_of(&r.version);
        if !f.g.customers.contains_key(&r.customer) || f.now >= r.until.saturating_add(f.retention) || o.shelf.tomb(&id).is_some() {
            return true;
        }
        o.shelf.root(&id).is_some_and(|e| {
            let (recs, _) = self.bots_fitting(f, o, e);
            let proofs = self.bots_proofs(f, &recs, &r.version, &e.life);
            self.reply_why(o, f, &recs, &r.version, &e.life, &proofs).is_some()
        })
    }
}
