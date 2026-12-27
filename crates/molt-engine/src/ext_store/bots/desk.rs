// SPDX-License-Identifier: GPL-3.0-or-later

//! The members' side of the bots' book: a hold, a reply put to the vote, a
//! list to take over, and the cards that follow what became of an event.

use molt_core::consulate::bots::{BotSet, Closes, CustomerState, ImportSet, Imported, Reply as ReplyVote, CUSTOMERS_MAX};
use molt_core::consulate::bridge::{context_id, customer_id};
use molt_core::consulate::export::{Export, Exported};
use molt_core::consulate::{self, ConsulateOp, ConsulateRefusal};
use molt_core::ext_store::bots::{
    content_that_counts, customer_root, majority, BotRecord, BotSecret, Hold, ListPart, Note, PartResult, ReplyText, HOLD_MAX_SECS,
    LIST_PART_BYTES,
};
use molt_core::ext_store::{ExtFile, ExtText, MemberSecret};
use molt_core::{MoltError, ProposalState, Reply, SupersededKind, Surface};
use molt_storage::identity_sign;
use serde_json::Value;

use super::{contents, hash_of, Bots, Entry};
use crate::consulate::members::salt;
use crate::ext_store::{NotPut, Open};
use crate::State;

fn refused(r: ConsulateRefusal) -> MoltError {
    MoltError::Consulate(r)
}

fn not_kept(why: NotPut) -> MoltError {
    refused(match why {
        NotPut::Full("undecided replies") => ConsulateRefusal::TooManyDrafts,
        NotPut::Full(_) => ConsulateRefusal::StoreFull,
        NotPut::Disk => ConsulateRefusal::NotWritten,
        NotPut::NotOpen => ConsulateRefusal::StoreBehind,
        NotPut::Incomplete => ConsulateRefusal::ContentAwaited,
        NotPut::FilesUnready => ConsulateRefusal::FilesUnready(String::new()),
        NotPut::FileMissing => ConsulateRefusal::FileMissing,
        NotPut::Refused(why) => ConsulateRefusal::Malformed(why.to_string()),
    })
}

impl State {
    pub(crate) fn desk(&self) -> Result<&molt_storage::SigningKey, MoltError> {
        if !self.bots_open().is_some_and(Open::is_current) {
            return Err(refused(ConsulateRefusal::StoreBehind));
        }
        self.identity_sk.as_ref().ok_or_else(|| MoltError::CannotSign("no signing key on this seat".into()))
    }

    /// A new bot's secret, for the members; its card is open.
    pub(crate) fn bots_give_secret(&mut self, bot: &str, secret: &[u8; 32]) -> Result<(), MoltError> {
        let sk = self.desk()?;
        let secret = MemberSecret(hex::encode(secret));
        let mut s = BotSecret { bot: bot.to_string(), secret, by: self.member(), at: self.presence_now(), sig: String::new() };
        s.sig = identity_sign(sk, &s.signed_bytes(&self.republic_id()));
        self.ext_put::<Bots>(vec![BotRecord::Secret(s)]).map_err(not_kept)
    }

    /// The key a discard of event `id` names; `None`: no event here.
    pub(crate) fn bots_key_of_event(&self, id: &str) -> Option<String> {
        let e = self.bots_open()?.shelf.root(&hash_of(id))?;
        let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
        let bot = &contents(&recs).next()?.event.said.bot;
        consulate::bots::bot_of(&self.chain.consulate.group, bot)?.machine.map(|m| m.key)
    }

    /// This member holds a customer for `secs`, or ends their hold.
    pub(crate) fn bots_hold(&mut self, customer: &str, secs: Option<u64>) -> Result<Reply, MoltError> {
        let sk = self.desk()?;
        let (_, c) = consulate::bots::customer_of(&self.chain.consulate.group, customer)
            .ok_or(refused(ConsulateRefusal::Void(consulate::VoidReason::UnknownCustomer)))?;
        let (me, now) = (self.member(), self.presence_now());
        let own = self.bots_open().and_then(|o| o.shelf.root(&hash_of(&customer_root(customer)))).and_then(|e| {
            e.records().find_map(|h| match &h.rec {
                BotRecord::Hold(h) if h.by == me && h.rev == c.rev => Some(h.clone()),
                _ => None,
            })
        });
        let mut h = match (own, secs) {
            // one per member and record: the first stays, and an end is for good
            (Some(_), Some(_)) | (None, None) => return Err(refused(ConsulateRefusal::NoChange)),
            (Some(h), None) if h.off || now >= h.until => return Err(refused(ConsulateRefusal::NoChange)),
            (Some(h), None) => Hold { off: true, ..h },
            (None, Some(secs)) => {
                let until = now.saturating_add(secs.min(HOLD_MAX_SECS));
                Hold { customer: customer.to_string(), rev: c.rev, from: now, until, off: false, by: me, sig: String::new() }
            }
        };
        h.sig = identity_sign(sk, &h.signed_bytes(&self.republic_id()));
        self.ext_put::<Bots>(vec![BotRecord::Hold(h)]).map_err(not_kept)?;
        Ok(Reply::Ack)
    }

    /// This member's note on a customer; the newest of each member counts.
    pub(crate) fn bots_note(&mut self, customer: &str, text: &str) -> Result<Reply, MoltError> {
        let sk = self.desk()?;
        let (_, c) = consulate::bots::customer_of(&self.chain.consulate.group, customer)
            .ok_or(refused(ConsulateRefusal::Void(consulate::VoidReason::UnknownCustomer)))?;
        if c.state == consulate::bots::CustomerState::Ended {
            return Err(refused(ConsulateRefusal::Void(consulate::VoidReason::CustomerEnded)));
        }
        let me = self.member();
        let e = self.bots_open().and_then(|o| Some((o, o.shelf.root(&hash_of(&customer_root(customer)))?)));
        let own = e.and_then(|(o, e)| {
            let own = e.records().find(|h| matches!(&h.rec, BotRecord::Note(n) if n.by == me))?;
            if let Some(BotRecord::Note(n)) = self.bots_full(o, &own.hash) { Some(n) } else { None }
        });
        if own.as_ref().map_or("", |n| n.text.0.as_str()) == text {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        // a clock set back does not keep the older one
        let at = own.map_or(0, |n| n.at.saturating_add(1)).max(self.presence_now());
        let mut n = Note { customer: customer.to_string(), text: ExtText(text.to_string()), by: me, at, sig: String::new() };
        n.sig = identity_sign(sk, &n.signed_bytes(&self.republic_id()));
        self.ext_put::<Bots>(vec![BotRecord::Note(n)]).map_err(not_kept)?;
        Ok(Reply::Ack)
    }

    /// Writes a reply and puts it to the vote. An event with contents that
    /// contradict each other needs the digest of the one that counts. What was
    /// already sent on one of the events is named by itself. A majority of the
    /// seats has to let it go out: each needs its list named in it.
    pub(crate) fn bots_answer(
        &mut self,
        customer: &str,
        events: &[(String, Option<String>)],
        (text, files): (Option<String>, Vec<ExtFile>),
        until: u64,
    ) -> Result<Reply, MoltError> {
        self.desk()?;
        self.open_cap_gate()?;
        let (_, c) = consulate::bots::customer_of(&self.chain.consulate.group, customer)
            .ok_or(refused(ConsulateRefusal::Void(consulate::VoidReason::UnknownCustomer)))?;
        let f = self.bots_facts(0, Default::default(), self.presence_now());
        let o = self.bots_open().ok_or(refused(ConsulateRefusal::StoreBehind))?;
        let mut closes = Vec::new();
        for (event, named) in events {
            let e = o.shelf.root(&hash_of(event)).ok_or(refused(ConsulateRefusal::RequestUnknown))?;
            let (recs, _) = self.bots_fitting(&f, o, e);
            let all: Vec<&str> = contents(&recs).map(|c| c.digest.as_str()).collect();
            let digest = content_that_counts(&all, named.as_deref()).ok_or(refused(ConsulateRefusal::VersionUnknown))?;
            closes.push(Closes { event: event.clone(), digest: digest.to_string() });
        }
        let names: Vec<&str> = closes.iter().map(|c| c.event.as_str()).collect();
        let after = self.begun_before(o, &f, customer, &names);
        let lists = self.bots_lists(o);
        if lists.len() < majority(f.seats.len()) {
            return Err(refused(ConsulateRefusal::StoreBehind));
        }
        let rid = self.republic_id();
        let mut r = ReplyText {
            version: String::new(),
            bot: c.bot,
            customer: c.customer,
            gen: c.gen,
            closes: closes.clone(),
            epoch: f.g.mode.rev,
            salt: salt()?,
            text: text.map(ExtText),
            files,
            by: self.member(),
            at: f.now,
            lists,
            sig: String::new(),
        };
        r.version = r.derived_version(&rid);
        r.sig = identity_sign(self.desk()?, &r.signed_bytes(&rid));
        let vote = ReplyVote { customer: r.customer.clone(), gen: r.gen, version: r.version.clone(), closes, until, after };
        let why = Self::bots_until_blocker(&f, &vote);
        let id = hash_of(&vote.version);
        let op = ConsulateOp::Reply(vote);
        if let Some(why) = why.map_or_else(|| self.consulate_voids(&op), |why| Ok(Some(why)))? {
            return Err(refused(why));
        }
        let put = self.bots_put_draft(r, &op);
        if put.is_err() {
            self.with_ext::<Bots, _>(|_, o| o.shelf.discard(&id));
        }
        put
    }

    /// Whether a bridge can write to `customer`: into a Teams chat only once
    /// they wrote or it told of them.
    pub(crate) fn bots_reaches(&self, customer: &str) -> bool {
        let g = &self.chain.consulate.group;
        let teams = consulate::bots::customer_of(g, customer).and_then(|(_, c)| consulate::bots::bot_of(g, &c.bot)).is_some_and(|b| b.provider == "teams");
        let told = |e: &Entry| e.records().any(|h| !h.inert && matches!(h.rec, BotRecord::Contact(_) | BotRecord::Event(_)));
        !teams || self.bots_open().is_some_and(|o| o.shelf.roots().any(|(_, e)| e.group == customer && told(e)))
    }

    /// Whether a reply of the same text and files is on its way to `customer`
    /// or went out: with no message behind it nothing else tells that two
    /// members had the same thought.
    pub(crate) fn bots_said_before(&self, customer: &str, text: Option<&str>, files: &[ExtFile]) -> Option<ConsulateRefusal> {
        let o = self.bots_open()?;
        let f = &self.bots_facts(0, Default::default(), self.presence_now());
        let sums = |files: &[ExtFile]| files.iter().map(|f| f.sha256.clone()).collect::<Vec<_>>();
        let cards = self.reply_cards();
        let mut found = None;
        for (id, _) in o.shelf.roots().filter(|(_, e)| e.group == customer && e.life.aside.is_none()) {
            let version = hex::encode(id);
            let Some(a) = self.act(o, f, &version).filter(|a| sums(&a.draft.files) == sums(files)) else { continue };
            let open = a.until.is_none() && cards.get(&version) == Some(&true);
            let took = a.delivery.results.values().any(|r| !matches!(r, PartResult::Refused { .. }));
            let went = a.delivery.is_begun() && (took || a.delivery.results.is_empty());
            let same = || matches!(self.bots_full(o, &a.hash), Some(BotRecord::Reply(r)) if r.text.as_ref().map(|t| t.0.as_str()) == text);
            if !(open || went || a.until.is_some() && !a.state.is_ended()) || !same() {
                continue;
            }
            if open {
                return Some(ConsulateRefusal::VoteOpen);
            }
            found = Some(ConsulateRefusal::NoChange);
        }
        found
    }

    /// Nobody hears of a draft this seat itself would not sign.
    fn bots_put_draft(&mut self, r: ReplyText, op: &ConsulateOp) -> Result<Reply, MoltError> {
        let names = self.ext_take_own::<Bots>(vec![BotRecord::Reply(r)]).map_err(not_kept)?;
        if let Some(why) = self.consulate_blocks(op)? {
            return Err(refused(why));
        }
        self.ext_keep_own::<Bots>(names).map_err(not_kept)?;
        self.propose_consulate(op)
    }

    /// Which of `contexts` the DAO has already, ended ones too.
    pub(crate) fn bots_known(&self, b: &BotSet, contexts: &[Option<String>]) -> Result<Vec<usize>, MoltError> {
        let o = self.bots_open().ok_or(refused(ConsulateRefusal::StoreBehind))?;
        let secret = self.bots_secret(o, &b.bot).ok_or(refused(ConsulateRefusal::ContentAwaited))?;
        let known = |c: &String| {
            let id = customer_id(&b.bot, &context_id(&secret, &b.provider, &b.account, c));
            consulate::bots::customer_of(&self.chain.consulate.group, &id).is_some()
        };
        Ok(contexts.iter().enumerate().filter(|(_, c)| c.as_ref().is_some_and(known)).map(|(n, _)| n).collect())
    }

    /// Puts a list of customers to the vote. What it says goes to the members
    /// alone, the chain gets the digest.
    pub(crate) fn bots_put_up_list(&mut self, b: &BotSet, import: String, list: &Export) -> Result<Reply, MoltError> {
        self.desk()?;
        self.open_cap_gate()?;
        let count = u32::try_from(list.customers.len()).unwrap_or(u32::MAX);
        let op = ConsulateOp::ImportSet(ImportSet { import, bot: b.bot.clone(), digest: list.digest.clone(), count });
        if let Some(why) = self.consulate_voids(&op)? {
            return Err(refused(why));
        }
        let o = self.bots_open().ok_or(refused(ConsulateRefusal::StoreBehind))?;
        let f = self.bots_facts(0, Default::default(), self.presence_now());
        let secret = self.bots_secret(o, &b.bot).ok_or(refused(ConsulateRefusal::ContentAwaited))?;
        let one = |c: &Exported| Imported {
            customer: customer_id(&b.bot, &context_id(&secret, &b.provider, &b.account, &c.context.0)),
            state: c.state,
        };
        let customers: Vec<Imported> = list.customers.iter().map(one).collect();
        if let Some(why) = self.bots_import_blocker(o, &f, &b.bot, &customers) {
            return Err(refused(why));
        }
        // the chain would leave the last ones out without a word
        let there = f.g.customers.values().filter(|(_, c)| c.state != CustomerState::Ended).count();
        if there + customers.len() > CUSTOMERS_MAX {
            return Err(refused(ConsulateRefusal::Void(consulate::VoidReason::TooManyCustomers)));
        }
        self.bots_keep_list(&b.bot, list)?;
        self.propose_consulate(&op)
    }

    /// Gives the members the list `file` a bridge exported, so that they can
    /// compare the votes on it. Its digest.
    #[cfg(test)]
    pub(crate) fn bots_put_list(&mut self, bot: &str, file: &[u8]) -> Result<String, MoltError> {
        let list = Export::read(file).map_err(|why| refused(ConsulateRefusal::Malformed(why)))?;
        self.bots_keep_list(bot, &list)?;
        Ok(list.digest)
    }

    fn bots_keep_list(&mut self, bot: &str, list: &Export) -> Result<(), MoltError> {
        let sk = self.desk()?.clone();
        let json = serde_json::to_string(list).map_err(|e| MoltError::Engine(e.to_string()))?;
        let mut pieces: Vec<String> = Vec::new();
        for c in json.chars() {
            match pieces.last_mut().filter(|p| p.len() + c.len_utf8() <= LIST_PART_BYTES) {
                Some(p) => p.push(c),
                None => pieces.push(c.to_string()),
            }
        }
        let parts = u32::try_from(pieces.len()).unwrap_or(u32::MAX);
        let (rid, me) = (self.republic_id(), self.member());
        let records = (0..).zip(pieces).map(|(part, json)| {
            let mut l = ListPart {
                bot: bot.to_string(),
                digest: list.digest.clone(),
                part,
                parts,
                json: ExtText(json),
                by: me.clone(),
                sig: String::new(),
            };
            l.sig = identity_sign(&sk, &l.signed_bytes(&rid));
            BotRecord::List(l)
        });
        self.ext_put::<Bots>(records.collect()).map_err(not_kept)
    }

    /// Closes the open cards on what has its end, and opens them again when
    /// that end was displaced. Whether one changed.
    pub(super) fn settle_bot_cards(&mut self) -> bool {
        let Some(o) = self.bots_open().filter(|o| o.is_current()) else { return false };
        let now = self.presence_now();
        let ended = |id: &str| {
            let id = hash_of(id);
            o.shelf.tomb(&id).is_some() || o.shelf.root(&id).is_some_and(|e| e.life.closed.is_some())
        };
        let group = &self.chain.consulate.group;
        let (mut stale, mut revived) = (Vec::new(), Vec::new());
        for (id, p) in self.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate) {
            let displaced = p.state == ProposalState::Rejected && p.superseded && p.superseded_kind == Some(SupersededKind::Conflict);
            if p.state != ProposalState::Proposed && !displaced {
                continue;
            }
            let (over, here) = match consulate::check(&p.payload) {
                Ok(ConsulateOp::Reply(r)) => {
                    (ended(&r.version) || r.closes.iter().any(|c| ended(&c.event)) || now >= r.until, o.shelf.root(&hash_of(&r.version)).is_some())
                }
                Ok(ConsulateOp::Discard(d)) if o.shelf.root(&hash_of(&d.request)).is_some() || o.shelf.tomb(&hash_of(&d.request)).is_some() => {
                    (ended(&d.request), true)
                }
                Ok(ConsulateOp::CustomerSet(c)) => {
                    let i = consulate::bots::open_invites(group).into_iter().find(|i| Some(&i.invite) == c.invite.as_ref());
                    let asks = || p.state == ProposalState::Rejected && self.bots_op_blocker(&p.payload).is_none();
                    (i.is_some_and(|i| now >= i.until), asks())
                }
                // displaced, it is drafted anew
                Ok(ConsulateOp::ImportAdmit(a)) => (self.part_is_over(&a), false),
                _ => continue,
            };
            let over = over || self.consulate_moot(&p.payload).is_some();
            match (p.state, over) {
                (ProposalState::Proposed, true) => stale.push(*id),
                (ProposalState::Rejected, false) if here => revived.push(*id),
                _ => {}
            }
        }
        for id in &stale {
            self.supersede_as_conflict(*id);
            tracing::info!(id, "bots_card=superseded");
        }
        for id in &revived {
            if let Some(p) = self.proposals.get_mut(id) {
                p.state = ProposalState::Proposed;
                (p.superseded, p.superseded_kind) = (false, None);
            }
            tracing::info!(id, "bots_card=open_again");
        }
        if !stale.is_empty() || !revived.is_empty() {
            if let Some(o) = self.ext_bots.open.as_mut() {
                // a reply whose card just ended is judged on the next beat
                o.swept_at = 0;
            }
            return true;
        }
        false
    }
}

/// The events a card on a bot's customer decides.
pub(crate) fn events_of(payload: &Value) -> Vec<String> {
    match consulate::check(payload) {
        Ok(ConsulateOp::Reply(r)) => r.closes.into_iter().map(|c| c.event).collect(),
        Ok(ConsulateOp::Discard(d)) => vec![d.request],
        _ => Vec::new(),
    }
}
