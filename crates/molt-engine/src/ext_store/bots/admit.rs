// SPDX-License-Identifier: GPL-3.0-or-later

//! Admission without a vote per customer: seats sign by themselves the one
//! operation an invitation, a redemption and the chain allow.

use std::collections::BTreeSet;

use molt_core::consulate::bots::{self, BotState, CustomerSet, CustomerState, Reply};
use molt_core::consulate::bridge::{context_id, customer_id, Redemption};
use molt_core::consulate::door::{AdmissionState, BridgeRefusal, REPLY_WAIT_MAX};
use molt_core::consulate::export::Export;
use molt_core::consulate::{self, ConsulateOp, ConsulateRefusal, ModeValue};
use molt_core::ext_store::bots::{list_root, redemption_root, BotRecord, ByMachine};
use molt_core::{ProposalRecord, ProposalState, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::ground::{Facts, Fate};
use super::release::Served;
use super::{hash_of, Bots, Told};
use crate::ext_store::Open;
use crate::State;

/// A seat drafts after so many seconds for each one before it.
const TURN_SECS: u64 = 60;

/// What a card on an admission came to.
enum Card {
    Open(u64),
    /// The members voted it down.
    Down(u64),
    None,
}

/// The admission a card asks for: a set that names another invitation than
/// the record before.
fn admission_of(f: &Facts, payload: &Value) -> Option<CustomerSet> {
    let Ok(ConsulateOp::CustomerSet(c)) = consulate::check(payload) else { return None };
    let before = f.g.customers.get(&c.customer).and_then(|(_, b)| b.invite.as_ref());
    (c.invite.is_some() && c.invite.as_ref() != before).then_some(c)
}

impl State {
    /// The context id and the customer a redemption is about.
    pub(super) fn bots_person(&self, o: &Open<Bots>, f: &Facts, r: &Redemption) -> Option<(String, String)> {
        let (secret, (_, b)) = (self.bots_secret(o, &r.bot)?, f.g.bots.get(&r.bot)?);
        let context = context_id(&secret, &b.provider, &b.account, &r.context.0);
        let customer = customer_id(&r.bot, &context);
        Some((context, customer))
    }

    /// The one admission `r` allows now.
    fn admissible(&self, o: &Open<Bots>, f: &Facts, r: &Redemption) -> Result<CustomerSet, ConsulateRefusal> {
        let i = f.g.invites.get(&r.invite).filter(|i| i.bot == r.bot && r.code_hash().as_ref() == Some(&i.code));
        let Some(Fate::Open(i)) = i.map(|i| &i.fate) else { return Err(ConsulateRefusal::NothingAsks) };
        if f.now >= i.until {
            return Err(ConsulateRefusal::TooLate);
        }
        if f.g.mode.value != ModeValue::On || !f.g.bots.get(&r.bot).is_some_and(|(_, b)| b.state == BotState::On) {
            return Err(ConsulateRefusal::BotRests);
        }
        let (context, _) = self.bots_person(o, f, r).ok_or(ConsulateRefusal::ContentAwaited)?;
        let one = bots::admission(&self.chain.consulate.group, &r.invite, &context).map_err(ConsulateRefusal::Void)?;
        // one left over from before an end brings nobody back
        (one.gen == r.gen).then_some(one).ok_or(ConsulateRefusal::NothingAsks)
    }

    /// What was redeemed: under each operation id one content, said by the
    /// machine that runs the bot now.
    fn redemptions<'a>(&'a self, o: &'a Open<Bots>, f: &'a Facts) -> impl Iterator<Item = (&'a Hash, &'a super::Entry, &'a Redemption)> + 'a {
        o.shelf.roots().filter_map(move |(id, e)| {
            let all = Self::redeemed(&self.bots_fitting(f, o, e).0);
            let one = all.iter().find(|r| f.g.runs(r))?;
            all.iter().all(|r| r.said == one.said).then_some((id, e, &one.said))
        })
    }

    /// Two accounts of the messenger showed the code of `invite`: who may come
    /// in is the members' to say.
    fn is_contested(&self, o: &Open<Bots>, f: &Facts, invite: &str) -> bool {
        let who: BTreeSet<&str> = self.redemptions(o, f).filter(|(_, _, r)| r.invite == invite).map(|(_, _, r)| r.context.0.as_str()).collect();
        who.len() > 1
    }

    pub(super) fn redeemed<'a>(recs: &[&'a BotRecord]) -> Vec<&'a ByMachine<Redemption>> {
        recs.iter().filter_map(|r| if let BotRecord::Redemption(r) = r { Some(r) } else { None }).collect()
    }

    /// Why this seat does not sign one of the bots' operations, beside a reply
    /// and a discard.
    pub(crate) fn bots_op_blocker(&self, payload: &Value) -> Option<ConsulateRefusal> {
        let f = self.bots_facts(0, Default::default(), self.presence_now());
        let store = || self.bots_open().filter(|o| o.is_current()).ok_or(ConsulateRefusal::StoreBehind);
        if let Some(c) = admission_of(&f, payload) {
            let o = match store().and_then(|o| o.met.then_some(o).ok_or(ConsulateRefusal::StoreBehind)) {
                Ok(o) => o,
                Err(why) => return Some(why),
            };
            let mut why = ConsulateRefusal::NothingAsks;
            for (_, _, r) in self.redemptions(o, &f).filter(|(_, _, r)| Some(&r.invite) == c.invite.as_ref()) {
                match self.admissible(o, &f, r) {
                    Ok(one) if one == c => return None,
                    Ok(_) => {}
                    Err(e) => why = e,
                }
            }
            return Some(why);
        }
        match consulate::check(payload).ok()? {
            ConsulateOp::BotSet(b) => {
                let key = &b.machine.as_ref()?.key;
                let had = f.g.bots.get(&b.bot).and_then(|(_, b)| b.machine.as_ref()).is_some_and(|m| m.key == *key);
                (!had && self.consulate_key_in_use(key)).then_some(ConsulateRefusal::KeyInUse)
            }
            ConsulateOp::InviteSet(i) => (f.now >= i.until).then_some(ConsulateRefusal::TooLate),
            ConsulateOp::ImportSet(i) => store().and_then(|o| self.bots_listed(o, &f, &i.bot, &i.digest)).map_or_else(Some, |all| {
                (all.len() != usize::try_from(i.count).unwrap_or(usize::MAX)).then_some(ConsulateRefusal::NotTheList)
            }),
            ConsulateOp::ImportAdmit(a) => {
                let (set, _) = bots::open_import(&self.chain.consulate.group, &a.bot).filter(|(s, _)| s.import == a.import)?;
                store().and_then(|o| self.bots_listed(o, &f, &a.bot, &set.digest)).map_or_else(Some, |all| {
                    let part = usize::try_from(a.part).unwrap_or(usize::MAX);
                    (all.chunks(bots::IMPORT_PART).nth(part) != Some(a.customers.as_slice())).then_some(ConsulateRefusal::NotTheList)
                })
            }
            _ => None,
        }
    }

    /// Whether the time of a reply is one this seat signs.
    pub(super) fn bots_until_blocker(f: &Facts, r: &Reply) -> Option<ConsulateRefusal> {
        if f.now >= r.until {
            return Some(ConsulateRefusal::TooLate);
        }
        let far = r.until > f.now.saturating_add(REPLY_WAIT_MAX);
        far.then(|| ConsulateRefusal::Malformed("until: at most 30 days ahead".to_string()))
    }

    /// The list with `digest`, put together from the pieces one member gave.
    pub(super) fn bots_export(&self, o: &Open<Bots>, bot: &str, digest: &str) -> Option<Export> {
        let e = o.shelf.root(&hash_of(&list_root(bot, digest)))?;
        let pieces: Vec<_> = e.records().filter_map(|h| if let BotRecord::List(l) = &h.rec { Some((l, h.hash)) } else { None }).collect();
        let mut seats: Vec<&str> = pieces.iter().map(|(l, _)| l.by.as_str()).collect();
        seats.dedup();
        seats.sort_unstable();
        seats.dedup();
        seats.into_iter().find_map(|by| {
            let mut theirs: Vec<_> = pieces.iter().filter(|(l, _)| l.by == by).collect();
            theirs.sort_by_key(|(l, _)| l.part);
            let whole = theirs.iter().enumerate().all(|(n, (l, _))| {
                usize::try_from(l.part) == Ok(n) && usize::try_from(l.parts) == Ok(theirs.len())
            });
            let mut json = String::new();
            for (_, hash) in theirs.iter().filter(|_| whole) {
                // the index has a cut one
                let BotRecord::List(l) = self.bots_full(o, hash)? else { return None };
                json.push_str(&l.json.0);
            }
            Export::read(json.as_bytes()).ok().filter(|x| x.digest == digest)
        })
    }

    /// The customers of a list as the chain names them, in its order.
    pub(super) fn bots_listed(&self, o: &Open<Bots>, f: &Facts, bot: &str, digest: &str) -> Result<Vec<bots::Imported>, ConsulateRefusal> {
        let list = self.bots_export(o, bot, digest).ok_or(ConsulateRefusal::ContentAwaited)?;
        let secret = self.bots_secret(o, bot).ok_or(ConsulateRefusal::ContentAwaited)?;
        let (_, b) = f.g.bots.get(bot).ok_or(ConsulateRefusal::NothingAsks)?;
        if list.provider != b.provider || list.account != b.account {
            return Err(ConsulateRefusal::NotTheList);
        }
        let one = |c: &molt_core::consulate::export::Exported| bots::Imported {
            customer: customer_id(bot, &context_id(&secret, &b.provider, &b.account, &c.context.0)),
            state: c.state,
        };
        Ok(list.customers.iter().map(one).collect())
    }

    /// The lists an open import or an open card names, by their roots.
    pub(super) fn lists_named(&self) -> BTreeSet<String> {
        let group = &self.chain.consulate.group;
        let cards = self.proposals.values().filter(|p| p.surface == Surface::Consulate && p.state == ProposalState::Proposed);
        let set = |p: &Value| if let Ok(ConsulateOp::ImportSet(i)) = consulate::check(p) { Some(i) } else { None };
        let of = |p: &Value| p.get("op").and_then(Value::as_str) == Some("import_set");
        group.iter().map(|(_, p)| p).chain(cards.map(|p| &p.payload)).filter(|p| of(p)).filter_map(set).map(|i| list_root(&i.bot, &i.digest)).collect()
    }

    /// Where `r` stands. Everything but a refusal by vote follows from the
    /// chain and the clock. Asked for a generation that is not the next, it is
    /// refused only where asking again can help. Beside it, whether it is one to
    /// keep: what waits for another block may ask for nothing after that.
    pub(super) fn bots_admission(&self, o: &Open<Bots>, f: &Facts, r: &Redemption) -> Told<(AdmissionState, bool)> {
        use AdmissionState as A;
        let (_, customer) = self.bots_person(o, f, r).ok_or(BridgeRefusal::NotSynced)?;
        match self.bots_served(o, f, &customer) {
            Served::Is(c) if c.state == CustomerState::Active => return Ok((A::Admitted { generation: c.gen }, false)),
            Served::Is(c) if c.state == CustomerState::Blocked => return Ok((A::Blocked, false)),
            Served::Waits if f.g.standing(&customer) => return Ok((A::Pending, false)),
            _ => {}
        }
        let Some(i) = f.g.invites.get(&r.invite) else {
            // the group forgets a used one last where a customer names it
            let used = f.g.customers.values().any(|(_, c)| c.invite.as_ref() == Some(&r.invite));
            return Ok((if used { A::Used } else { A::WrongCode }, false));
        };
        if i.bot != r.bot || r.code_hash().as_ref() != Some(&i.code) {
            return Ok((A::WrongCode, false));
        }
        let declined = || o.shelf.root(&hash_of(&redemption_root(&r.bot, &r.op))).is_some_and(|e| e.life.decided.is_some());
        let next = f.g.customers.get(&customer).map_or(1, |(_, c)| c.gen.saturating_add(1));
        let state = match &i.fate {
            Fate::Closed(pid, _) if !self.bots_out(o, f, *pid) => A::Pending,
            Fate::Closed(_, Some(_)) => A::Used,
            Fate::Closed(_, None) => A::Ended,
            Fate::Open(i) if f.now >= i.until => A::Expired,
            Fate::Open(_) if r.gen != next => return Err(BridgeRefusal::WrongGen { gen: next }),
            Fate::Open(_) if declined() => A::Declined,
            Fate::Open(_) => return Ok((A::Pending, true)),
        };
        Ok((state, false))
    }

    fn admission_card(&self, c: &Value) -> Card {
        let same = |p: &&ProposalRecord| p.surface == Surface::Consulate && p.payload == *c;
        let all = || self.proposals.iter().filter(|(_, p)| same(p));
        if let Some((id, _)) = all().find(|(_, p)| p.state == ProposalState::Proposed) {
            return Card::Open(*id);
        }
        all().find(|(_, p)| p.state == ProposalState::Rejected && !p.superseded && !p.withdrawn).map_or(Card::None, |(id, _)| Card::Down(*id))
    }

    /// Whether seats sign the card by themselves: it asks nobody.
    pub(crate) fn admits_by_itself(&self, payload: &Value) -> bool {
        if !self.bots_enabled() || payload.get("op").and_then(Value::as_str) != Some("customer_set") {
            return false;
        }
        let f = self.bots_facts(0, Default::default(), self.presence_now());
        let Some(invite) = admission_of(&f, payload).and_then(|c| c.invite) else { return false };
        let is_open = matches!(f.g.invites.get(&invite).map(|i| &i.fate), Some(Fate::Open(i)) if !i.second_vote);
        is_open && !self.bots_open().is_some_and(|o| self.is_contested(o, &f, &invite))
    }

    /// How long this seat leaves drafting to others: the door drafts at once,
    /// the others in an order each redemption gives anew.
    fn admission_turn(&self, id: &Hash) -> u64 {
        if self.bots_door.took.contains(id) {
            return 0;
        }
        let name = hex::encode(id);
        let mut order: Vec<(String, String)> =
            self.roster().into_iter().map(|m| (molt_core::ext_store::sha256_hex(format!("{name}{m}").as_bytes()), m)).collect();
        order.sort_unstable();
        let me = self.member();
        let place = order.iter().position(|(_, m)| *m == me).unwrap_or(order.len());
        TURN_SECS.saturating_mul(u64::try_from(place).unwrap_or(u64::MAX).saturating_add(1))
    }

    /// Drafts and signs the admissions that are due.
    pub(crate) fn bots_admit(&mut self, now: u64) {
        if self.chain_behind() || self.furthest_peer_ahead().is_some() || self.identity_sk.is_none() {
            return;
        }
        let mut due: Vec<(Hash, u64, CustomerSet, bool)> = Vec::new();
        if let Some(o) = self.bots_open().filter(|o| o.met) {
            let f = self.bots_facts(0, Default::default(), now);
            if !f.g.invites.values().any(|i| matches!(i.fate, Fate::Open(_))) {
                return;
            }
            for (id, e, r) in self.redemptions(o, &f).filter(|(_, e, _)| e.life.decided.is_none()) {
                let Ok(c) = self.admissible(o, &f, r) else { continue };
                let second = matches!(f.g.invites.get(&r.invite).map(|i| &i.fate), Some(Fate::Open(i)) if i.second_vote) || self.is_contested(o, &f, &r.invite);
                due.push((*id, e.life.since, c, second));
            }
        }
        for (id, since, c, second) in due {
            let Ok(payload) = serde_json::to_value(ConsulateOp::CustomerSet(c)) else { continue };
            match self.admission_card(&payload) {
                Card::Open(_) if second => {}
                Card::Open(card) => self.admission_sign(card),
                Card::Down(card) => {
                    self.with_ext::<Bots, _>(|_, o| o.shelf.edit(&id, |life| life.decided = Some(card)));
                }
                // half of what a member may have open stays theirs
                Card::None if now >= since.saturating_add(self.admission_turn(&id)) && self.own_open_cards().0 * 2 < self.own_open_cards().1 => {
                    let put = if second { self.propose_unsigned(Surface::Consulate, payload) } else { self.propose_payload(Surface::Consulate, payload) };
                    match put {
                        Ok(_) => tracing::info!(second, "bots_admission=drafted"),
                        Err(e) => tracing::debug!(error = %e, "bots_admission=not_drafted"),
                    }
                }
                Card::None => {}
            }
        }
    }

    fn admission_sign(&mut self, id: u64) {
        let me = self.member();
        let declined = self.proposals.get(&id).is_some_and(|p| p.decliners.contains(&me));
        if declined || self.own_signature_stands(id) || self.sign_blocker(id).is_some() {
            return;
        }
        tracing::info!(id, "bots_admission=signed");
        self.chain_sign_and_gossip_approval(id);
    }
}
