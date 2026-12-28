// SPDX-License-Identifier: GPL-3.0-or-later

//! What the chain says of the bots, and which records it vouches for now.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use molt_core::consulate::bots::{self, BotSet, BotState, CustomerSet, CustomerState, InviteSet, Reply};
use molt_core::consulate::bridge::{context_id, customer_id, Contact, Report, Step};
use molt_core::consulate::{self, ConsulateOp, Effect, Limits, Mode};
use molt_core::ext_store::bots::{list_root, BotRecord, ByMachine, ReplyText, Said};
use molt_core::ext_store::{Closed, ClosedKind};
use molt_core::{ChainChange, ProposalState, SupersededKind, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::super::consulate::vouchers;
use super::{hash_of, is_agreed, marks, reports, Bots, Entry, Fitting, Proof};
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::{Slot, StoreRecord};
use crate::ext_store::{Open, Rules};
use crate::State;

pub(super) type Secret = zeroize::Zeroizing<[u8; 32]>;

/// The bots' part of the Consulate's group by name, for one head.
pub(crate) struct Ground {
    of: (String, usize, usize),
    pub(super) mode: Mode,
    pub(super) bots: BTreeMap<String, (u64, BotSet)>,
    pub(super) customers: BTreeMap<String, (u64, CustomerSet)>,
    /// Customer to the list root of the import that admitted them, where still provable.
    pub(super) listed: BTreeMap<String, Hash>,
    /// Each invitation it knows.
    pub(super) invites: BTreeMap<String, Invite>,
    /// What closed an event: the proposal, and the reply if one did.
    pub(super) closings: BTreeMap<String, (u64, Option<String>)>,
    pub(super) replies: BTreeMap<String, (u64, Reply)>,
    /// Those the group forgot whose blocks are here: proposal and last moment.
    pub(super) past: BTreeMap<String, (u64, u64)>,
    /// The replies' places among them.
    pub(super) order: BTreeMap<String, usize>,
    /// Their places in the whole group.
    places: BTreeMap<String, usize>,
    /// The machines that ran a bot before, by the same places.
    left: Vec<(usize, u64, bots::MachineLeft)>,
    /// The Consulate's blocks above the anchor: proposal and height.
    pub(super) held: BTreeMap<u64, u64>,
    /// The proposals above the anchor that began a customer's generation.
    pub(super) began: BTreeMap<String, u64>,
    /// What holds for a customer without a limit of their own, but for the size.
    pub(super) limits: Limits,
}

/// See the fields of [`Ground`].
#[derive(Default)]
struct Above {
    listed: BTreeMap<String, Hash>,
    held: BTreeMap<u64, u64>,
    began: BTreeMap<String, u64>,
    past: BTreeMap<String, (u64, u64)>,
}

/// An invitation the chain knows.
pub(super) struct Invite {
    pub(super) bot: String,
    pub(super) code: String,
    pub(super) fate: Fate,
}

pub(super) enum Fate {
    Open(InviteSet),
    /// By this proposal, for that customer or for nobody.
    Closed(u64, Option<String>),
}

impl Ground {
    /// Which block ended generation `gen` of `customer`, or their bot. One
    /// ahead of the chain is not over.
    pub(super) fn over(&self, (bot, customer, gen): (&str, &str, u32)) -> Option<u64> {
        let ended = |(pid, b): &(u64, BotSet)| (b.state == BotState::Ended).then_some(*pid);
        match self.customers.get(customer) {
            Some((pid, c)) => (c.gen > gen || (c.gen == gen && c.state != CustomerState::Active)).then_some(*pid),
            None => self.bots.get(bot).and_then(ended),
        }
    }

    /// The proposal that decided reply `version`, and until when it may begin.
    pub(super) fn decided(&self, version: &str) -> Option<(u64, u64)> {
        self.replies.get(version).map(|(pid, r)| (*pid, r.until)).or_else(|| self.past.get(version).copied())
    }

    pub(super) fn has_ended(&self, bot: &str) -> bool {
        self.bots.get(bot).is_some_and(|(_, b)| b.state == BotState::Ended)
    }

    pub(super) fn standing(&self, customer: &str) -> bool {
        self.customers.get(customer).is_some_and(|(_, c)| c.state != CustomerState::Ended)
    }

    /// Whether `customer` of `bot` may be spoken of. With its bot a customer
    /// leaves the chain, and what the store has of them ends in order.
    fn knows(&self, bot: &str, customer: &str) -> Fit {
        match self.customers.get(customer) {
            Some((_, c)) if c.bot == bot => Fit::Yes,
            Some(_) => Fit::Never("another bot"),
            None if self.has_ended(bot) => Fit::Yes,
            None => Fit::Wait,
        }
    }

    /// The same up to generation `gen`.
    fn reaches(&self, (bot, customer, gen): (&str, &str, u32)) -> Fit {
        match self.knows(bot, customer) {
            Fit::Yes if self.customers.get(customer).is_some_and(|(_, c)| gen > c.gen) => Fit::Wait,
            fit => fit,
        }
    }

    /// Its bot's present machine said it.
    pub(super) fn runs<T: Said>(&self, m: &ByMachine<T>) -> bool {
        self.machine(m.said.bot()).is_some_and(|pk| pk == m.pk)
    }

    pub(super) fn machine(&self, bot: &str) -> Option<&str> {
        self.bots.get(bot).and_then(|(_, b)| b.machine.as_ref()).map(|m| m.pk.as_str())
    }

    /// The proposals that replaced the machine of `m` and decided its reply,
    /// where the second came later. One without a place, on a branch that went
    /// or long past, may be an old one.
    fn came_after(&self, m: &ByMachine<Report>) -> Option<(u64, u64)> {
        if self.runs(m) {
            return None;
        }
        let (at, left, _) = self.left.iter().rev().find(|(_, _, l)| l.pk == m.pk && l.bot == m.said.bot)?;
        let place = self.places.get(&m.said.action)?;
        let (reply, _) = self.replies.get(&m.said.action)?;
        (place > at).then_some((*left, *reply))
    }

    /// A former machine told it of a reply that has no place in the group.
    fn needs_a_name(&self, m: &ByMachine<Report>) -> bool {
        !self.runs(m) && !self.places.contains_key(&m.said.action)
    }

    /// Any key the bot ever had counts.
    fn hears<T: Said>(&self, m: &ByMachine<T>) -> bool {
        self.bots.get(m.said.bot()).is_some_and(|(_, b)| b.had_machine(&m.pk))
    }
}

/// Whether the chain vouches for a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    Yes,
    /// Not on this chain, not yet or no more.
    Wait,
    /// It never will.
    Never(&'static str),
}

/// What a record is held against beside the chain.
#[derive(Default)]
pub(super) struct Beside {
    /// The context secret of its bot.
    pub(super) secret: Option<Secret>,
    /// Its root has a contact, which tells whose customer it is about.
    pub(super) contact: bool,
    /// A majority names it, or the beginning its machine told.
    pub(super) named: bool,
}

/// The chain, the roster and the clock as one judgement needs them.
pub(crate) struct Facts {
    pub(super) g: Arc<Ground>,
    pub(super) now: u64,
    pub(super) me: String,
    pub(super) seats: BTreeSet<String>,
    m: usize,
    /// Replies with a card here; true while one may still pass.
    pub(super) cards: BTreeMap<String, bool>,
    pub(super) retention: u64,
    fire: OnceCell<u64>,
    at: RefCell<BTreeMap<u64, AppliedAt>>,
}

impl Facts {
    fn vouchers(&self) -> usize {
        vouchers(self.m, self.seats.len())
    }

    /// How the others say it ended.
    fn others<'a>(&'a self, recs: &'a [&'a BotRecord]) -> impl Iterator<Item = Closed> + 'a {
        marks(recs).filter(|m| m.by != self.me && self.seats.contains(&m.by)).filter_map(|m| m.closed)
    }

    /// The end enough others vouch for, among those of `kinds`. Each says only
    /// what it knows by itself, so no word is founded on another.
    pub(super) fn word(&self, recs: &[&BotRecord], kinds: &[ClosedKind]) -> Option<ClosedKind> {
        let quorum = (self.seats.len() + 1).saturating_sub(self.m).max(self.vouchers());
        let said: Vec<ClosedKind> = self.others(recs).map(|c| c.kind).filter(|k| kinds.contains(k)).collect();
        let count = |k: ClosedKind| said.iter().filter(|s| **s == k).count();
        // the first of those named most
        let most = kinds.iter().rev().copied().max_by_key(|k| count(*k))?;
        (said.len() >= quorum).then_some(most)
    }

    /// When it closed for the others: the latest they name, so one false mark
    /// never hastens the deletion.
    pub(super) fn closed_at(&self, recs: &[&BotRecord]) -> u64 {
        let at: Vec<u64> = self.others(recs).map(|c| c.at).collect();
        if at.len() < self.vouchers() {
            return self.now;
        }
        at.into_iter().max().unwrap_or(self.now).min(self.now)
    }
}

impl State {
    /// The chain's word on the bots, read once per head.
    pub(super) fn bots_ground(&self) -> Arc<Ground> {
        let group = &self.chain.consulate.group;
        let head = self.chain.head.as_ref().map(|h| h.hash.clone()).unwrap_or_default();
        let of = (head, group.len(), self.chain.blocks.len());
        if let Some(g) = self.bots_ground.borrow().as_ref().filter(|g| g.of == of) {
            return g.clone();
        }
        let text = |p: &Value, f: &str| p.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
        let replies = bots::replies(group);
        let mut closings: BTreeMap<_, _> =
            group.iter().filter(|(_, p)| text(p, "op") == "discard").map(|(id, p)| (text(p, "request"), (*id, None))).collect();
        for (id, r) in &replies {
            closings.extend(r.closes.iter().map(|c| (c.event.clone(), (*id, Some(r.version.clone())))));
        }
        let bot = |(id, p): &(u64, Value)| {
            let Ok(ConsulateOp::BotSet(b)) = consulate::check(p) else { return None };
            Some((b.bot.clone(), (*id, b)))
        };
        let invites = bots::open_invites(group).into_iter();
        let invites = invites.map(|i| (i.invite.clone(), Invite { bot: i.bot.clone(), code: i.code.clone(), fate: Fate::Open(i) }));
        let closed = bots::closed_invites_by(group).into_iter();
        let closed = closed.map(|(pid, i)| (i.invite, Invite { bot: i.bot, code: i.code, fate: Fate::Closed(pid, i.customer) }));
        let customers = bots::customers(group);
        let order = replies.iter().enumerate().map(|(n, (_, r))| (r.version.clone(), n)).collect();
        let at: BTreeMap<u64, usize> = group.iter().enumerate().map(|(n, (id, _))| (*id, n)).collect();
        let places = replies.iter().filter_map(|(id, r)| Some((r.version.clone(), *at.get(id)?))).collect();
        let replies: BTreeMap<_, _> = replies.into_iter().map(|(id, r)| (r.version.clone(), (id, r))).collect();
        let Above { listed, held, began, mut past } = self.bots_above(&customers);
        past.retain(|version, _| !replies.contains_key(version));
        let g = Arc::new(Ground {
            of,
            mode: self.consulate_mode(),
            bots: group.iter().filter_map(bot).collect(),
            customers,
            listed,
            invites: closed.chain(invites).collect(),
            closings,
            order,
            places,
            left: bots::machines_left(group),
            replies,
            past,
            held,
            began,
            limits: consulate::settings_of(group).limits,
        });
        *self.bots_ground.borrow_mut() = Some(g.clone());
        g
    }

    /// What the Consulate's blocks above the anchor say beside the group.
    fn bots_above(&self, customers: &BTreeMap<String, (u64, CustomerSet)>) -> Above {
        let seed = self.consulate_seed().group;
        let below = bots::customers(&seed);
        let mut imports = BTreeMap::new();
        let Above { mut listed, mut held, mut began, mut past } = Above::default();
        // A cut keeps only open imports. A surviving part and its customers share a proposal id.
        for set in bots::imports(&seed) {
            let root = hash_of(&list_root(&set.bot, &set.digest));
            let parts: BTreeSet<_> = seed.iter()
                .filter(|(_, p)| p["op"] == "import_part" && p["import"] == set.import)
                .map(|(id, _)| *id)
                .collect();
            for (customer, (id, c)) in &below {
                if c.bot == set.bot && parts.contains(id) {
                    listed.insert(customer.clone(), root);
                }
            }
            imports.insert(set.bot, root);
        }
        for b in &self.chain.blocks {
            let ChainChange::Applied { surface: Surface::Consulate, payload, proposal_id: pid } = &b.change else { continue };
            held.insert(*pid, b.height);
            if self.consulate_effect(*pid) != Some(Effect::Took) {
                continue;
            }
            let mut begins = |customer: &str, gen: u32| {
                let now = customers.get(customer).is_some_and(|(_, c)| c.gen == gen);
                if now && !below.get(customer).is_some_and(|(_, c)| c.gen == gen) {
                    began.entry(customer.to_string()).or_insert(*pid);
                }
            };
            match consulate::check(payload) {
                Ok(ConsulateOp::CustomerSet(c)) => begins(&c.customer, c.gen),
                Ok(ConsulateOp::ImportSet(i)) => {
                    imports.insert(i.bot.clone(), hash_of(&list_root(&i.bot, &i.digest)));
                }
                Ok(ConsulateOp::ImportAdmit(a)) => {
                    for c in a.customers {
                        begins(&c.customer, 1);
                        if let Some(root) = imports.get(&a.bot) {
                            listed.insert(c.customer, *root);
                        }
                    }
                }
                Ok(ConsulateOp::Reply(r)) => drop(past.insert(r.version, (*pid, r.until))),
                _ => {}
            }
        }
        listed.retain(|id, _| customers.get(id).is_some_and(|(_, c)| c.invite.is_none()));
        Above { listed, held, began, past }
    }

    pub(in crate::ext_store) fn bots_facts(&self, retention: u64, cards: BTreeMap<String, bool>, now: u64) -> Facts {
        Facts {
            g: self.bots_ground(),
            now,
            me: self.member(),
            seats: self.roster().into_iter().collect(),
            m: self.threshold(),
            cards,
            retention,
            fire: OnceCell::new(),
            at: RefCell::default(),
        }
    }

    /// The replies with a card here.
    pub(super) fn reply_cards(&self) -> BTreeMap<String, bool> {
        let mut out: BTreeMap<String, bool> = BTreeMap::new();
        for p in self.proposals.values().filter(|p| p.surface == Surface::Consulate) {
            if p.payload.get("op").and_then(Value::as_str) != Some("reply") {
                continue;
            }
            let displaced = p.superseded && p.superseded_kind == Some(SupersededKind::Conflict);
            let open = match p.state {
                ProposalState::Proposed => true,
                ProposalState::Rejected => displaced,
                // the group names it, or a block that stands made it void
                ProposalState::Applied => false,
            };
            if let Some(v) = p.payload.get("version").and_then(Value::as_str) {
                *out.entry(v.to_string()).or_default() |= open && self.consulate_moot(&p.payload).is_none();
            }
        }
        out
    }

    pub(super) fn bots_applied(&self, f: &Facts, pid: u64) -> AppliedAt {
        *f.at.borrow_mut().entry(pid).or_insert_with(|| self.applied_at(pid))
    }

    /// The highest block nothing displaces.
    pub(super) fn bots_fire(&self, f: &Facts) -> u64 {
        *f.fire.get_or_init(|| self.fire_height())
    }

    /// Nothing displaces the block of `pid` any more.
    pub(super) fn bots_fixed(&self, f: &Facts, pid: u64) -> bool {
        match self.bots_applied(f, pid) {
            AppliedAt::Held(h) => h <= self.bots_fire(f),
            AppliedAt::BelowAnchor => true,
            AppliedAt::Absent => false,
        }
    }

    /// Whether the chain still has the block a proof names, and that says it
    /// of `name`, of the customer and the generation in `whose`.
    pub(super) fn bots_stands(&self, f: &Facts, p: &Proof, name: &str, (bot, customer, gen): (&str, &str, u32)) -> bool {
        let h = match self.bots_applied(f, p.pid) {
            AppliedAt::BelowAnchor => return true,
            AppliedAt::Absent => return false,
            AppliedAt::Held(h) => h,
        };
        let at = self.chain.blocks.partition_point(|b| b.height < h);
        let Some(ChainChange::Applied { payload, .. }) = self.chain.blocks.get(at).map(|b| &b.change) else { return false };
        match consulate::check(payload) {
            Ok(ConsulateOp::Reply(r)) => !p.generation && (r.version == name || r.closes.iter().any(|c| c.event == name)),
            Ok(ConsulateOp::Discard(d)) => !p.generation && d.request == name,
            Ok(ConsulateOp::CustomerSet(c)) => {
                p.generation && c.customer == customer && (c.gen > gen || c.state != CustomerState::Active)
            }
            Ok(ConsulateOp::BotSet(b)) => p.generation && b.bot == bot && b.state == BotState::Ended,
            _ => false,
        }
    }

    /// Whether an open card names `commitment` for `bot`: the members hold the
    /// secret before they vote.
    fn bots_card_commits(&self, bot: &str, commitment: &str) -> bool {
        let names = |p: &Value| matches!(consulate::check(p), Ok(ConsulateOp::BotSet(b)) if b.bot == bot && b.context == commitment);
        let open = self.proposals.values().filter(|p| p.surface == Surface::Consulate && p.state == ProposalState::Proposed);
        open.map(|p| &p.payload).any(names)
    }

    /// The secret the applied bot names.
    pub(in crate::ext_store) fn bots_secret(&self, o: &Open<Bots>, bot: &str) -> Option<Secret> {
        let g = self.bots_ground();
        let (_, set) = g.bots.get(bot)?;
        let held = o.shelf.root(&hash_of(&molt_core::ext_store::bots::bot_root(bot)))?;
        held.records().find_map(|h| match &h.rec {
            BotRecord::Secret(s) if s.commitment().as_ref() == Some(&set.context) => s.raw(),
            _ => None,
        })
    }

    /// What `rec` is held against, in the root `held`.
    pub(super) fn bots_beside(&self, f: &Facts, o: &Open<Bots>, rec: &BotRecord, held: Option<&Entry>) -> Beside {
        match rec {
            BotRecord::Contact(c) => Beside { secret: self.bots_secret(o, &c.said.bot), ..Beside::default() },
            BotRecord::Note(_) => {
                let mut all = held.into_iter().flat_map(|e| e.records()).map(|h| &h.rec);
                let contact = |r: &BotRecord| matches!(r, BotRecord::Contact(_)) && self.bots_fit(f, r, &self.bots_beside(f, o, r, None)) == Fit::Yes;
                Beside { contact: all.any(contact), ..Beside::default() }
            }
            BotRecord::Report(r) if f.g.needs_a_name(r) => {
                let all: Vec<&BotRecord> = held.into_iter().flat_map(|e| e.records()).map(|h| &h.rec).collect();
                let begun = |x: &ByMachine<Report>| x.pk == r.pk && matches!(x.said.step, Step::Begun { .. });
                let its = reports(&all).filter(|x| begun(x)).chain([r]);
                let named = its.into_iter().any(|x| is_agreed(&all, &f.seats, x));
                Beside { named, ..Beside::default() }
            }
            _ => Beside::default(),
        }
    }

    /// Whether the chain vouches for `rec` now: the same at every seat with
    /// this chain. Shape and signature are the caller's.
    pub(super) fn bots_fit(&self, f: &Facts, rec: &BotRecord, beside: &Beside) -> Fit {
        let g = &f.g;
        let yes = |ok: bool| if ok { Fit::Yes } else { Fit::Wait };
        match rec {
            BotRecord::Secret(s) => {
                let commitment = s.commitment().unwrap_or_default();
                match g.bots.get(&s.bot) {
                    Some((_, b)) if b.context == commitment => Fit::Yes,
                    Some((pid, _)) if self.bots_fixed(f, *pid) => Fit::Never("another secret"),
                    Some(_) => Fit::Wait,
                    None => yes(self.bots_card_commits(&s.bot, &commitment)),
                }
            }
            BotRecord::Contact(c) if !g.hears(c) => Fit::Wait,
            BotRecord::Contact(c) => match (g.knows(&c.said.bot, &c.said.customer), &beside.secret) {
                (Fit::Yes, Some(s)) if !is_theirs(g, &c.said, s) => Fit::Never("another customer"),
                (fit, Some(_)) => fit,
                (_, None) => Fit::Wait,
            },
            BotRecord::Note(n) => yes(beside.contact || g.customers.contains_key(&n.customer)),
            BotRecord::Hold(h) => match g.customers.get(&h.customer) {
                // a displaced set gives the hold back
                Some((pid, c)) if h.rev < c.rev && self.bots_fixed(f, *pid) => Fit::Never("rev"),
                Some((_, c)) => yes(h.rev <= c.rev),
                None => Fit::Wait,
            },
            BotRecord::Redemption(r) if !g.hears(r) => Fit::Wait,
            BotRecord::Redemption(r) => match g.invites.get(&r.said.invite) {
                Some(i) if i.bot == r.said.bot && r.said.code_hash().as_ref() == Some(&i.code) => Fit::Yes,
                Some(_) => Fit::Never("code"),
                None => Fit::Wait,
            },
            BotRecord::Event(e) if !g.hears(&e.event) => Fit::Wait,
            BotRecord::Event(e) => g.reaches((&e.event.said.bot, &e.event.said.customer, e.event.said.gen)),
            BotRecord::Intake(i) => yes(i.epoch <= g.mode.rev),
            BotRecord::Reply(r) => fit_reply(g, r),
            BotRecord::Report(r) if !g.hears(r) => Fit::Wait,
            BotRecord::Report(r) => match g.came_after(r) {
                Some((left, reply)) if self.bots_fixed(f, left) && self.bots_fixed(f, reply) => Fit::Never("machine left"),
                Some(_) => Fit::Wait,
                None => yes(beside.named || !g.needs_a_name(r)),
            },
            BotRecord::List(l) if g.has_ended(&l.bot) => Fit::Never("bot ended"),
            BotRecord::List(l) => yes(g.bots.contains_key(&l.bot)),
            BotRecord::Mark(_) | BotRecord::Memory(_) => Fit::Yes,
        }
    }

    /// The records of a root that count now, and the places of those that
    /// never will again.
    pub(in crate::ext_store) fn bots_fitting<'a>(&self, f: &Facts, o: &Open<Bots>, e: &'a Entry) -> (Fitting<'a>, Vec<Slot>) {
        let (mut fitting, mut never) = (Vec::new(), Vec::new());
        for h in e.records() {
            match self.bots_fit(f, &h.rec, &self.bots_beside(f, o, &h.rec, Some(e))) {
                Fit::Yes => fitting.push(&h.rec),
                Fit::Wait => {}
                Fit::Never(_) => never.push(h.rec.slot()),
            }
        }
        (fitting, never)
    }

    pub(in crate::ext_store) fn bots_open(&self) -> Option<&Open<Bots>> {
        Bots::runtime(self).open.as_deref()
    }
}

fn fit_reply(g: &Ground, r: &ReplyText) -> Fit {
    match g.reaches((&r.bot, &r.customer, r.gen)) {
        Fit::Yes if r.epoch > g.mode.rev => Fit::Wait,
        fit => fit,
    }
}

fn is_theirs(g: &Ground, c: &Contact, secret: &Secret) -> bool {
    let of = |b: &BotSet| customer_id(&b.bot, &context_id(secret, &b.provider, &b.account, &c.context.0)) == c.customer;
    g.bots.get(&c.bot).is_some_and(|(_, b)| of(b))
}
