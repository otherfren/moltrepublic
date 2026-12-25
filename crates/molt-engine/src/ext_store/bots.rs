// SPDX-License-Identifier: GPL-3.0-or-later

//! The bots' book (`docs/17_bots_and_customers.md`): what may come in of
//! customers, their messages, the replies and their delivery, and when it
//! closes and goes.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{self, BotSet, BotState, CustomerSet, CustomerState, InviteFate, Reply};
use molt_core::consulate::bridge::{context_id, customer_id, Contact, Redemption, Report};
use molt_core::consulate::{self, ConsulateOp, ConsulateRefusal, Mode, DECISIONS_KEPT};
use molt_core::ext_store::bots::{
    delivery, report_content, step_of, BotRecord, BotSecret, ByMachine, Delivery, EventRecord, Hold, ReplyText, Said,
    REDEMPTION_SECS,
};
use molt_core::ext_store::{Book, Closed, ClosedKind, Intake, Mark};
use molt_core::{ChainChange, ProposalState, SupersededKind, Surface};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::consulate::{intake_cost, is_decision, mark_cost, preview, seats_cost, vouchers, CARDLESS_SECS, LATE_SECS};
use super::shelf::{hash_of, json_len, RootEntry, RootLife, Slot, StoreRecord, Tomb, PARTNER};
use super::{ExtRuntime, Open, Rules, Verdict};
use crate::chain::finality::AppliedAt;
use crate::State;

/// Contents kept under one event id: an honest machine makes one.
const CONTENTS_MAX: usize = 4;
/// Reports kept that say another thing of the same step.
const REPORTS_MAX: usize = 4;
/// Undecided replies one seat may have to one customer; twice as many are
/// taken from a peer.
const DRAFTS_PER_SEAT: usize = 8;
/// A time further ahead than this is no clock's fault.
const AHEAD_SECS: u64 = 86_400;

const CLOSED: &str = "closed";

const EVENT_KIND: u8 = 0;
const REPLY_KIND: u8 = 1;
const SECRET_KIND: u8 = 2;
const CONTACT_KIND: u8 = 3;
const NOTE_KIND: u8 = 4;
const HOLD_KIND: u8 = 5;
const REDEMPTION_KIND: u8 = 6;
const INTAKE_KIND: u8 = 7;
const MARK_KIND: u8 = 8;
const REPORT_KIND: u8 = 9;

/// Who pays for what a bridge brings in: no seat has such a name, and the
/// rule between the seats holds between the bots.
fn account_of(bot: &str) -> String {
    format!("{PARTNER}{bot}")
}

impl StoreRecord for BotRecord {
    type Index = ();

    fn read(bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes(bytes)
    }

    fn write(&self) -> Vec<u8> {
        self.to_bytes()
    }

    fn root(&self) -> Hash {
        hash_of(&Self::root(self))
    }

    fn slot(&self) -> Slot {
        match self {
            Self::Event(e) => Slot(EVENT_KIND, e.digest.clone()),
            Self::Reply(r) => Slot(REPLY_KIND, r.by.clone()),
            Self::Secret(_) => Slot(SECRET_KIND, String::new()),
            Self::Contact(_) => Slot(CONTACT_KIND, String::new()),
            Self::Note(n) => Slot(NOTE_KIND, n.by.clone()),
            Self::Hold(h) => Slot(HOLD_KIND, format!("{} {}", h.rev, h.by)),
            Self::Redemption(_) => Slot(REDEMPTION_KIND, String::new()),
            Self::Intake(i) => Slot(INTAKE_KIND, i.via.clone()),
            Self::Mark(m) => Slot(MARK_KIND, m.by.clone()),
            Self::Report(r) => {
                let (step, part) = step_of(&r.said.step);
                Slot(REPORT_KIND, format!("{step} {part:05} {}", report_content(&r.said)))
            }
        }
    }

    fn beats(&self, other: &Self) -> bool {
        Self::beats(self, other)
    }

    fn stub(&self) -> Option<Self> {
        let mut stub = self.clone();
        match &mut stub {
            Self::Event(e) => e.event.said.text = preview(e.event.said.text.take(), None).0,
            Self::Reply(r) => r.text = preview(r.text.take(), None).0,
            Self::Note(n) => n.text = preview(Some(n.text.clone()), None).0.unwrap_or_else(|| n.text.clone()),
            _ => return None,
        }
        Some(stub)
    }

    fn payer(&self) -> Option<&str> {
        match self {
            Self::Event(_) | Self::Contact(_) | Self::Redemption(_) | Self::Report(_) => None,
            Self::Reply(r) => Some(&r.by),
            Self::Secret(s) => Some(&s.by),
            Self::Note(n) => Some(&n.by),
            Self::Hold(h) => Some(&h.by),
            Self::Intake(i) => Some(&i.via),
            Self::Mark(m) => Some(&m.by),
        }
    }

    fn account(&self, owner: &str) -> String {
        match self {
            // under a reply the owner is the seat that wrote it
            Self::Report(r) => account_of(&r.said.bot),
            _ => self.payer().unwrap_or(owner).to_string(),
        }
    }

    fn prepaid(&self) -> u64 {
        match self {
            Self::Intake(i) => intake_cost(json_len(&i.via)),
            Self::Mark(m) => mark_cost(json_len(&m.by)),
            _ => 0,
        }
    }

    fn is_a_clients(&self) -> bool {
        matches!(self, Self::Event(_) | Self::Intake(_))
    }

    fn opener(&self) -> Option<&str> {
        match self {
            Self::Intake(i) => Some(&i.via),
            Self::Reply(r) => Some(&r.by),
            _ => None,
        }
    }
}

/// What this seat knows of a root beside its records.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Life {
    /// When it came, this seat's clock.
    pub(crate) since: u64,
    /// This seat did not see which intake was first.
    missed: bool,
    /// Whether it was closed when it came; `None`: not judged yet.
    late: Option<bool>,
    /// Closed here.
    pub(crate) closed: Option<Closed>,
    /// What closed it is final: nothing opens it again.
    sure: bool,
    /// The proposal that closed an event or decided a reply.
    decided: Option<u64>,
    /// The reply that closed an event.
    version: Option<String>,
}

#[cfg(test)]
impl Life {
    pub(super) fn longest() -> Self {
        Self {
            since: 9_999_999_999, missed: false, late: Some(false), closed: Some(Closed { kind: ClosedKind::Withdrawn, at: 9_999_999_999 }),
            sure: false, decided: Some(u64::MAX), version: Some("f".repeat(64)),
        }
    }

    pub(super) fn is_sure(&self) -> bool {
        self.closed.is_some() && self.sure
    }
}

impl RootLife for Life {
    const LONGEST: u64 = 288;

    /// An event or a draft that waits for the members.
    fn counts(&self) -> bool {
        self.closed.is_none() && self.decided.is_none() && self.late != Some(true)
    }
}

/// What a tombstone was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    Event(ClosedKind),
    Reply(ClosedKind),
    Redemption,
    /// Lifted when they come back; `group` names them.
    Customer,
    /// The same of a bot whose end was displaced.
    Bot,
}

pub(crate) type Entry = RootEntry<BotRecord, Life>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Event,
    Reply,
    Customer,
    Bot,
    Redemption,
}

fn kind_of(e: &Entry) -> Option<Kind> {
    e.records().find_map(|h| match &h.rec {
        BotRecord::Event(_) => Some(Kind::Event),
        BotRecord::Reply(_) => Some(Kind::Reply),
        BotRecord::Contact(_) | BotRecord::Note(_) | BotRecord::Hold(_) => Some(Kind::Customer),
        BotRecord::Secret(_) => Some(Kind::Bot),
        BotRecord::Redemption(_) => Some(Kind::Redemption),
        BotRecord::Intake(_) | BotRecord::Report(_) | BotRecord::Mark(_) => None,
    })
}

/// The contents under an event's id; their texts are cut.
fn contents(e: &Entry) -> impl Iterator<Item = &EventRecord> {
    e.records().filter_map(|h| if let BotRecord::Event(r) = &h.rec { Some(r) } else { None })
}

fn drafts(e: &Entry) -> impl Iterator<Item = &ReplyText> {
    e.records().filter_map(|h| if let BotRecord::Reply(r) = &h.rec { Some(r) } else { None })
}

fn intakes(e: &Entry) -> impl Iterator<Item = &Intake> {
    e.records().filter(|h| !h.inert).filter_map(|h| if let BotRecord::Intake(i) = &h.rec { Some(i) } else { None })
}

fn marks(e: &Entry) -> impl Iterator<Item = &Mark> {
    e.records().filter_map(|h| if let BotRecord::Mark(m) = &h.rec { Some(m) } else { None })
}

fn holds(e: &Entry) -> impl Iterator<Item = &Hold> {
    e.records().filter_map(|h| if let BotRecord::Hold(r) = &h.rec { Some(r) } else { None })
}

fn delivery_of(e: &Entry) -> Delivery {
    delivery(e.records().filter_map(|h| if let BotRecord::Report(r) = &h.rec { Some(&r.said) } else { None }))
}

/// The customer and generation of an event or a reply.
fn whose(e: &Entry) -> Option<(&str, u32)> {
    let event = contents(e).next().map(|r| (r.event.said.customer.as_str(), r.event.said.gen));
    event.or_else(|| drafts(e).next().map(|r| (r.customer.as_str(), r.gen)))
}

fn epochs(e: &Entry) -> impl Iterator<Item = u32> + '_ {
    intakes(e).map(|i| i.epoch).chain(drafts(e).map(|r| r.epoch))
}

fn all_before_off(mode: &Mode, e: &Entry) -> bool {
    epochs(e).max().is_some_and(|epoch| mode.closes(epoch))
}

fn while_off(mode: &Mode, epoch: u32) -> bool {
    mode.off_rev > 0 && epoch == mode.off_rev
}

/// Of two ends the one that holds.
fn rank(kind: ClosedKind) -> u8 {
    match kind {
        ClosedKind::Answer | ClosedKind::Discard | ClosedKind::Sent => 3,
        ClosedKind::Off => 2,
        ClosedKind::Revoked => 1,
        ClosedKind::Withdrawn | ClosedKind::Dropped => 0,
    }
}

/// Why a root is closed by what is known now.
struct Why {
    kind: ClosedKind,
    pid: Option<u64>,
    version: Option<String>,
    sure: bool,
}

impl Why {
    fn just(kind: ClosedKind) -> Self {
        Self { kind, pid: None, version: None, sure: false }
    }
}

/// The chain and the roster as one sweep needs them.
pub(crate) struct Facts {
    now: u64,
    me: String,
    seats: BTreeSet<String>,
    m: usize,
    mode: Mode,
    bots: BTreeMap<String, (u64, BotSet)>,
    customers: BTreeMap<String, (u64, CustomerSet)>,
    /// What closed an event: the proposal, and the reply if one did.
    closings: BTreeMap<String, (u64, Option<String>)>,
    replies: BTreeMap<String, (u64, Reply)>,
    /// The group may have dropped a closing or a reply.
    forgets: bool,
    /// Replies with a card here; true while one may still pass.
    cards: BTreeMap<String, bool>,
    retention: u64,
}

impl Facts {
    fn vouchers(&self) -> usize {
        vouchers(self.m, self.seats.len())
    }

    /// Seats that settle what no block settles.
    fn quorum(&self) -> usize {
        (self.seats.len() + 1).saturating_sub(self.m).max(1)
    }

    fn others<'a>(&'a self, e: &'a Entry) -> impl Iterator<Item = Closed> + 'a {
        marks(e).filter(|m| m.by != self.me && self.seats.contains(&m.by)).filter_map(|m| m.closed)
    }

    fn off(&self, e: &Entry) -> bool {
        let any = || epochs(e).any(|epoch| self.mode.closes(epoch));
        let said = || self.others(e).filter(|c| c.kind == ClosedKind::Off).count() >= self.vouchers();
        all_before_off(&self.mode, e) || (any() && said())
    }

    fn standing(&self, customer: &str) -> Option<&(u64, CustomerSet)> {
        self.customers.get(customer).filter(|(_, c)| c.state != CustomerState::Ended)
    }

    fn bot_runs(&self, bot: &str) -> bool {
        self.bots.get(bot).is_some_and(|(_, b)| b.state != BotState::Ended)
    }

    /// The generation of an event or a reply is over; one ahead of the chain
    /// is not.
    fn over(&self, e: &Entry) -> bool {
        let Some((customer, gen)) = whose(e) else { return false };
        self.customers.get(customer).map_or(true, |(_, c)| c.gen > gen || (c.gen == gen && c.state != CustomerState::Active))
    }

    /// The latest the others name, so one false mark never hastens the
    /// deletion.
    fn closed_at(&self, e: &Entry) -> u64 {
        let at: Vec<u64> = self.others(e).map(|c| c.at).collect();
        if at.len() < self.vouchers() {
            return self.now;
        }
        at.into_iter().max().unwrap_or(self.now).min(self.now)
    }
}

/// The bots' book.
pub(crate) struct Bots;

impl Rules for Bots {
    const BOOK: Book = Book::Bots;
    type Rec = BotRecord;
    type Life = Life;
    type End = End;
    type Facts = Facts;

    fn enabled(st: &State) -> bool {
        st.consulate_enabled() && st.bots_enabled()
    }

    fn runtime(st: &State) -> &ExtRuntime<Self> {
        &st.ext_bots
    }

    fn runtime_mut(st: &mut State) -> &mut ExtRuntime<Self> {
        &mut st.ext_bots
    }

    fn facts(st: &State, o: &mut Open<Self>, now: u64) -> Facts {
        st.bots_facts(o, now)
    }

    fn judge(st: &State, o: &mut Open<Self>, facts: &Facts, id: &Hash) {
        st.bots_judge(o, facts, id);
    }

    fn place(st: &State, o: &mut Open<Self>, rec: &BotRecord, now: u64, local: bool) -> Verdict {
        st.bots_place(o, rec, now, local).unwrap_or_else(|v| v)
    }

    /// Who came back, or never went, is taken in again.
    fn swept(st: &State, o: &mut Open<Self>, now: u64) {
        if o.swept_at != now {
            return;
        }
        let group = &st.chain.consulate.group;
        let back = |t: &Tomb<End>| match t.kind {
            End::Customer => bots::customer_of(group, &t.group).is_some_and(|(_, c)| c.state != CustomerState::Ended),
            End::Bot => bots::bot_of(group, &t.group).is_some_and(|b| b.state != BotState::Ended),
            End::Event(_) | End::Reply(_) | End::Redemption => false,
        };
        let lifted: Vec<Hash> = o.shelf.tombs().filter(|t| back(t)).map(|t| hash_of(&t.id)).collect();
        for id in lifted {
            o.shelf.unbury(&id);
        }
    }
}

impl State {
    fn bots_facts(&self, o: &mut Open<Bots>, now: u64) -> Facts {
        let group = &self.chain.consulate.group;
        let text = |p: &Value, f: &str| p.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
        let replies = bots::replies(group);
        let mut closings = BTreeMap::new();
        let mut decisions = 0;
        for (id, p) in group {
            match p.get("op").and_then(Value::as_str) {
                Some("discard") => {
                    closings.insert(text(p, "request"), (*id, None));
                    decisions += 1;
                }
                Some("answer") => decisions += 1,
                _ => {}
            }
        }
        for (id, r) in &replies {
            closings.extend(r.closes.iter().map(|c| (c.event.clone(), (*id, Some(r.version.clone())))));
        }
        let bot = |(id, p): &(u64, Value)| {
            let Ok(ConsulateOp::BotSet(b)) = consulate::check(p) else { return None };
            Some((b.bot.clone(), (*id, b)))
        };
        Facts {
            now,
            me: self.member(),
            seats: self.roster().into_iter().collect(),
            m: self.threshold(),
            mode: self.consulate_mode(),
            bots: group.iter().filter_map(bot).collect(),
            customers: bots::customers(group),
            closings,
            forgets: replies.len() >= bots::REPLIES_KEPT || decisions >= DECISIONS_KEPT,
            replies: replies.into_iter().map(|(id, r)| (r.version.clone(), (id, r))).collect(),
            cards: self.reply_cards(),
            retention: self.consulate_retention(&mut o.shelf),
        }
    }

    fn reply_cards(&self) -> BTreeMap<String, bool> {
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

    /// Nothing displaces the block of `pid` any more.
    fn bots_fixed(&self, pid: u64) -> bool {
        match self.applied_at(pid) {
            AppliedAt::Held(h) => self.is_final(h),
            AppliedAt::BelowAnchor => true,
            AppliedAt::Absent => false,
        }
    }

    /// The held block of `pid` closes event or decides reply `name`, or there
    /// is none any more.
    fn bots_block_names(&self, pid: u64, name: &str) -> bool {
        let AppliedAt::Held(h) = self.applied_at(pid) else { return self.applied_at(pid) == AppliedAt::BelowAnchor };
        let Some(ChainChange::Applied { payload, .. }) = self.chain.blocks.iter().find(|b| b.height == h).map(|b| &b.change) else {
            return false;
        };
        match consulate::check(payload) {
            Ok(ConsulateOp::Reply(r)) => r.version == name || r.closes.iter().any(|c| c.event == name),
            Ok(ConsulateOp::Discard(d)) => d.request == name,
            _ => false,
        }
    }

    fn bots_seat_signed(&self, seat: &str, bytes: &[u8], sig: &str) -> Result<(), Verdict> {
        let known = self.anchored_identity(seat).is_some_and(|pk| identity_verify(&pk, bytes, sig));
        known.then_some(()).ok_or(Verdict::No("seat signature"))
    }

    /// The bot a machine speaks for; any key it ever had counts.
    fn bots_machine_signed<T: Said>(&self, m: &ByMachine<T>, rid: &str) -> Result<BotSet, Verdict> {
        let bot = bots::bot_of(&self.chain.consulate.group, m.said.bot()).ok_or(Verdict::Wait)?;
        if !bot.had_machine(&m.pk) {
            // the vote on it may still be on its way
            return Err(Verdict::Wait);
        }
        if !identity_verify(&m.pk, &m.said.bytes(rid), &m.sig) {
            return Err(Verdict::No("machine signature"));
        }
        Ok(bot)
    }

    fn bots_customer(&self, customer: &str) -> Result<(u64, CustomerSet), Verdict> {
        bots::customer_of(&self.chain.consulate.group, customer).ok_or(Verdict::Wait)
    }

    /// Why this seat signs nothing now that ends event `event`, going by its
    /// store. The chain knows the newest closings alone: what the store holds
    /// as closed, or not at all, stays closed. `with`: the customer of a reply
    /// and the content it answers.
    pub(crate) fn bots_event_blocker(&self, event: &str, with: Option<(&str, &str)>) -> Option<ConsulateRefusal> {
        let Some(shelf) = self.ext_bots.open.as_ref().map(|o| &o.shelf).filter(|s| s.meta.synced) else {
            return Some(ConsulateRefusal::StoreBehind);
        };
        let id = hash_of(event);
        if shelf.tomb(&id).is_some() {
            return Some(ConsulateRefusal::RequestClosed);
        }
        let Some(e) = shelf.root(&id).filter(|e| kind_of(e) == Some(Kind::Event)) else {
            return Some(ConsulateRefusal::ContentAwaited);
        };
        if e.life.closed.is_some() || e.life.late == Some(true) || all_before_off(&self.consulate_mode(), e) {
            return Some(ConsulateRefusal::RequestClosed);
        }
        let (customer, digest) = with?;
        if e.group != customer {
            return Some(ConsulateRefusal::RequestUnknown);
        }
        (!contents(e).any(|c| c.digest == digest)).then_some(ConsulateRefusal::ContentAwaited)
    }

    /// The same of a reply.
    pub(crate) fn bots_reply_blocker(&self, r: &Reply) -> Option<ConsulateRefusal> {
        let Some(shelf) = self.ext_bots.open.as_ref().map(|o| &o.shelf).filter(|s| s.meta.synced) else {
            return Some(ConsulateRefusal::StoreBehind);
        };
        let id = hash_of(&r.version);
        if shelf.tomb(&id).is_some() {
            return Some(ConsulateRefusal::MessageClosed);
        }
        let Some(e) = shelf.root(&id) else { return Some(ConsulateRefusal::ContentAwaited) };
        if !drafts(e).any(|d| d.customer == r.customer && d.gen == r.gen) {
            return Some(ConsulateRefusal::VersionUnknown);
        }
        if e.life.closed.is_some() || all_before_off(&self.consulate_mode(), e) {
            return Some(ConsulateRefusal::MessageClosed);
        }
        let events = r.closes.iter().find_map(|c| self.bots_event_blocker(&c.event, Some((&r.customer, &c.digest))));
        if events.is_some() {
            return events;
        }
        let group = &self.chain.consulate.group;
        let ended = |version: &str| {
            let id = hash_of(version);
            shelf.tomb(&id).is_some() || shelf.root(&id).is_some_and(|e| e.life.closed.is_some())
        };
        let lost = bots::next_pushed_out(group).is_some_and(|(_, old)| !ended(&old.version));
        let open = bots::replies(group).iter().filter(|(_, o)| o.customer == r.customer && !ended(&o.version)).count();
        (lost || open >= bots::REPLIES_OPEN).then_some(ConsulateRefusal::Undelivered)
    }

    /// Judges one record and stores it if it may stay; `Err`: it does not.
    fn bots_place(&self, o: &mut Open<Bots>, rec: &BotRecord, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let id = StoreRecord::root(rec);
        if o.shelf.tomb(&id).is_some() {
            return Err(Verdict::Never("deleted"));
        }
        let rid = self.republic_id();
        rec.check(&rid).map_err(|_| Verdict::No("shape"))?;
        match rec {
            BotRecord::Secret(s) => self.place_secret(o, s, now, local),
            BotRecord::Contact(c) => self.place_contact(o, c, now, local),
            BotRecord::Note(n) => {
                self.bots_seat_signed(&n.by, &n.signed_bytes(&rid), &n.sig)?;
                self.place_of_customer(o, rec, &n.customer, now, local)
            }
            BotRecord::Hold(h) => {
                self.bots_seat_signed(&h.by, &h.signed_bytes(&rid), &h.sig)?;
                self.place_hold(o, h, now, local)
            }
            BotRecord::Redemption(r) => self.place_redemption(o, r, now, local),
            BotRecord::Event(e) => self.place_event(o, e, None, now, local),
            BotRecord::Intake(i) => {
                self.bots_seat_signed(&i.via, &i.signed_bytes(&rid), &i.sig)?;
                self.place_intake(o, i, now, local)
            }
            BotRecord::Reply(r) => {
                self.bots_seat_signed(&r.by, &r.signed_bytes(&rid), &r.sig)?;
                self.place_reply(o, r, now, local)
            }
            BotRecord::Report(r) => self.place_report(o, r, local),
            BotRecord::Mark(m) => {
                self.bots_seat_signed(&m.by, &m.signed_bytes(&rid), &m.sig)?;
                let kind = o.shelf.root(&id).ok_or(Verdict::Wait).map(kind_of)?;
                if !matches!(kind, Some(Kind::Event | Kind::Reply)) {
                    return Err(Verdict::No("nothing to mark"));
                }
                Self::bots_add(o, rec, local)
            }
        }
    }

    /// Adds a record to a root that is here.
    fn bots_add(o: &mut Open<Bots>, rec: &BotRecord, local: bool) -> Result<Verdict, Verdict> {
        let id = StoreRecord::root(rec);
        let old = o.shelf.root(&id).ok_or(Verdict::Wait)?.at(&rec.slot());
        if old.is_some_and(|h| h.hash == o.shelf.name(rec) || !rec.beats(&h.rec)) {
            return Ok(Verdict::Known);
        }
        o.shelf.put(rec.clone(), local).map_err(Verdict::Full)?;
        o.touched.insert(id);
        Ok(Verdict::Took)
    }

    /// Adds it, or opens its root for `owner`.
    fn bots_open_or_add(
        o: &mut Open<Bots>,
        rec: &BotRecord,
        (owner, group, small): (&str, &str, u64),
        now: u64,
        local: bool,
    ) -> Result<Verdict, Verdict> {
        let id = StoreRecord::root(rec);
        if o.shelf.root(&id).is_some() {
            return Self::bots_add(o, rec, local);
        }
        o.shelf.open_paid(rec.clone(), owner, group, small, local).map_err(Verdict::Full)?;
        let missed = !o.shelf.meta.synced || o.sync.lists(&id);
        o.shelf.edit(&id, |life| (life.since, life.missed) = (now, missed));
        o.touched.insert(id);
        Ok(Verdict::Took)
    }

    /// Whether a bot or a card on one names `commitment`: the members hold
    /// the secret before they vote.
    fn bots_commits(&self, bot: &str, commitment: &str) -> bool {
        let names = |p: &Value| matches!(consulate::check(p), Ok(ConsulateOp::BotSet(b)) if b.bot == bot && b.context == commitment);
        if let Some(b) = bots::bot_of(&self.chain.consulate.group, bot) {
            return b.context == commitment && b.state != BotState::Ended;
        }
        let open = self.proposals.values().filter(|p| p.surface == Surface::Consulate && p.state == ProposalState::Proposed);
        open.map(|p| &p.payload).any(names)
    }

    fn place_secret(&self, o: &mut Open<Bots>, s: &BotSecret, now: u64, local: bool) -> Result<Verdict, Verdict> {
        self.bots_seat_signed(&s.by, &s.signed_bytes(&self.republic_id()), &s.sig)?;
        let commitment = s.commitment().ok_or(Verdict::No("shape"))?;
        if !self.bots_commits(&s.bot, &commitment) {
            let known = bots::bot_of(&self.chain.consulate.group, &s.bot).is_some();
            return Err(if known { Verdict::No("another secret") } else { Verdict::Wait });
        }
        let account = account_of(&s.bot);
        Self::bots_open_or_add(o, &BotRecord::Secret(s.clone()), (&account, &s.bot, 0), now, local)
    }

    fn place_of_customer(&self, o: &mut Open<Bots>, rec: &BotRecord, customer: &str, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let (_, c) = self.bots_customer(customer)?;
        if local && c.state == CustomerState::Ended {
            return Err(Verdict::No("customer ended"));
        }
        Self::bots_open_or_add(o, rec, (&account_of(&c.bot), customer, 0), now, local)
    }

    fn place_contact(&self, o: &mut Open<Bots>, c: &ByMachine<Contact>, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let bot = self.bots_machine_signed(c, &self.republic_id())?;
        c.said.check(&bot.provider).map_err(|_| Verdict::No("shape"))?;
        let (_, set) = self.bots_customer(&c.said.customer)?;
        let secret = self.bots_secret(o, &bot.bot);
        let is_theirs = |s| customer_id(&bot.bot, &context_id(&s, &bot.provider, &bot.account, &c.said.context.0)) == c.said.customer;
        if set.bot != bot.bot || secret.is_some_and(|s| !is_theirs(*s)) {
            return Err(Verdict::No("another customer"));
        }
        // the newest wins: one from far ahead would stay for good
        if c.said.at_ms / 1_000 > now.saturating_add(AHEAD_SECS) {
            return Err(Verdict::No("clock"));
        }
        self.place_of_customer(o, &BotRecord::Contact(c.clone()), &c.said.customer, now, local)
    }

    fn bots_secret(&self, o: &Open<Bots>, bot: &str) -> Option<zeroize::Zeroizing<[u8; 32]>> {
        let root = hash_of(&molt_core::ext_store::bots::bot_root(bot));
        o.shelf.root(&root)?.records().find_map(|h| if let BotRecord::Secret(s) = &h.rec { s.raw() } else { None })
    }

    fn place_hold(&self, o: &mut Open<Bots>, h: &Hold, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let (pid, c) = self.bots_customer(&h.customer)?;
        if h.rev > c.rev {
            return Err(Verdict::Wait);
        }
        // a displaced set gives the hold back
        if h.rev < c.rev && (local || self.bots_fixed(pid)) {
            return Err(Verdict::No("rev"));
        }
        self.place_of_customer(o, &BotRecord::Hold(h.clone()), &h.customer, now, local)
    }

    fn place_redemption(&self, o: &mut Open<Bots>, r: &ByMachine<Redemption>, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let bot = self.bots_machine_signed(r, &self.republic_id())?;
        r.said.check(&bot.provider).map_err(|_| Verdict::No("shape"))?;
        let group = &self.chain.consulate.group;
        let closed = || bots::closed_invites(group).into_iter().find(|i| i.invite == r.said.invite).map(|i| (i.bot, i.code));
        let of = match bots::invite_fate(group, &r.said.invite) {
            InviteFate::Open(i) => Some((i.bot, i.code)),
            InviteFate::Used(_) | InviteFate::Ended | InviteFate::Unknown => closed(),
        };
        let (of_bot, code) = of.ok_or(Verdict::Wait)?;
        if of_bot != bot.bot || r.said.code_hash() != Some(code) {
            return Err(Verdict::No("code"));
        }
        Self::bots_open_or_add(o, &BotRecord::Redemption(r.clone()), (&account_of(&bot.bot), &bot.bot, 0), now, local)
    }

    fn place_event(&self, o: &mut Open<Bots>, e: &EventRecord, by: Option<&Intake>, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let bot = self.bots_machine_signed(&e.event, &self.republic_id())?;
        let said = &e.event.said;
        said.check(&bot.provider).map_err(|_| Verdict::No("shape"))?;
        let (_, c) = self.bots_customer(&said.customer)?;
        if c.bot != bot.bot {
            return Err(Verdict::No("another bot"));
        }
        if said.gen > c.gen {
            return Err(Verdict::Wait);
        }
        if local && (said.gen < c.gen || c.state != CustomerState::Active) {
            return Err(Verdict::No("generation"));
        }
        let rec = BotRecord::Event(e.clone());
        let id = StoreRecord::root(&rec);
        let Some(held) = o.shelf.root(&id) else {
            let waiting = o.waiting.of(&id).filter_map(|w| if let BotRecord::Intake(i) = w { Some(i) } else { None });
            let found = waiting.chain(by).cloned().collect();
            return self.open_event(o, e, &c, found, now, local);
        };
        let named = || bots::closed_event(&self.chain.consulate.group, &hex::encode(id)).is_some_and(|(_, d)| d == e.digest);
        let is_new = held.at(&rec.slot()).is_none();
        if is_new && local && held.life.closed.is_some() {
            return Err(Verdict::No(CLOSED));
        }
        if is_new && contents(held).count() >= CONTENTS_MAX && !named() {
            return Err(Verdict::No("contents"));
        }
        Self::bots_add(o, &rec, local)
    }

    /// Opens an event a seat vouches for having received.
    fn open_event(&self, o: &mut Open<Bots>, e: &EventRecord, c: &CustomerSet, mut found: Vec<Intake>, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let mode = self.consulate_mode();
        found.retain(|i| i.epoch <= mode.rev && !while_off(&mode, i.epoch));
        found.sort_by(|a, b| if a.beats(b) { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater });
        let group = &self.chain.consulate.group;
        let open = c.limits.open.unwrap_or(consulate::settings_of(group).limits.open);
        let limit = usize::try_from(open).unwrap_or(usize::MAX).saturating_mul(2);
        let small = seats_cost(false, self.roster().len(), self.longest_name());
        let rec = BotRecord::Event(e.clone());
        let id = StoreRecord::root(&rec);
        let is_over = e.event.said.gen < c.gen || c.state != CustomerState::Active;
        if found.is_empty() {
            return Err(Verdict::Wait);
        }
        if !is_over && found.iter().all(|i| o.shelf.open_of(&c.customer, Slot(INTAKE_KIND, i.via.clone())) >= limit) {
            return Err(Verdict::Full("open events"));
        }
        Self::bots_open_or_add(o, &rec, (&account_of(&c.bot), &c.customer, small), now, local)?;
        // before it is counted
        if is_over || bots::closed_event(group, &hex::encode(id)).is_some() {
            o.shelf.edit(&id, |life| life.late = Some(true));
        }
        for i in found {
            if let Err(why) = o.shelf.put(BotRecord::Intake(i), local) {
                tracing::debug!(why, "bots_intake=refused");
            }
        }
        if o.shelf.root(&id).is_some_and(|e| all_before_off(&mode, e)) {
            o.shelf.edit(&id, |life| life.late = Some(true));
        }
        Ok(Verdict::Took)
    }

    fn place_intake(&self, o: &mut Open<Bots>, i: &Intake, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let rec = BotRecord::Intake(i.clone());
        let id = StoreRecord::root(&rec);
        let mode = self.consulate_mode();
        let Some(held) = o.shelf.root(&id) else {
            let event = o.waiting.of(&id).find_map(|w| if let BotRecord::Event(e) = w { Some(e.clone()) } else { None });
            // it waited unchecked
            return self.place_event(o, &event.ok_or(Verdict::Wait)?, Some(i), now, local);
        };
        if kind_of(held) != Some(Kind::Event) {
            return Err(Verdict::No("no event"));
        }
        if i.epoch > mode.rev {
            return Err(Verdict::Wait);
        }
        if while_off(&mode, i.epoch) {
            return Err(Verdict::No("switched off"));
        }
        // it would reopen what an off had closed
        let inert = held.at(&rec.slot()).is_none() && (held.life.closed.is_some() || all_before_off(&mode, held));
        if inert && local {
            return Err(Verdict::No(CLOSED));
        }
        let verdict = Self::bots_add(o, &rec, local)?;
        if inert {
            o.shelf.set_inert(&id, |r, was| was || r.slot() == rec.slot());
        }
        Ok(verdict)
    }

    fn place_reply(&self, o: &mut Open<Bots>, r: &ReplyText, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let rec = BotRecord::Reply(r.clone());
        let id = StoreRecord::root(&rec);
        let mode = self.consulate_mode();
        let (_, c) = self.bots_customer(&r.customer)?;
        if c.bot != r.bot {
            return Err(Verdict::No("another bot"));
        }
        if r.epoch > mode.rev || r.gen > c.gen {
            return Err(Verdict::Wait);
        }
        if while_off(&mode, r.epoch) {
            return Err(Verdict::No("switched off"));
        }
        if local && (r.gen < c.gen || c.state != CustomerState::Active) {
            return Err(Verdict::No("generation"));
        }
        if let Some(held) = o.shelf.root(&id) {
            let ended = held.at(&rec.slot()).is_none() && (held.life.closed.is_some() || all_before_off(&mode, held));
            let verdict = Self::bots_add(o, &rec, local)?;
            if ended {
                o.shelf.set_inert(&id, |r, was| was || r.slot() == rec.slot());
            }
            return Ok(verdict);
        }
        let decided = bots::reply_of(&self.chain.consulate.group, &r.version).is_some();
        let drafts = o.shelf.open_of(&c.customer, Slot(REPLY_KIND, r.by.clone()));
        if !decided && drafts >= if local { DRAFTS_PER_SEAT } else { 2 * DRAFTS_PER_SEAT } {
            return Err(Verdict::Full("undecided replies"));
        }
        let small = seats_cost(true, self.roster().len(), self.longest_name());
        Self::bots_open_or_add(o, &rec, (&r.by, &c.customer, small), now, local)
    }

    fn place_report(&self, o: &mut Open<Bots>, r: &ByMachine<Report>, local: bool) -> Result<Verdict, Verdict> {
        self.bots_machine_signed(r, &self.republic_id())?;
        let rec = BotRecord::Report(r.clone());
        let held = o.shelf.root(&StoreRecord::root(&rec)).ok_or(Verdict::Wait)?;
        if !drafts(held).any(|d| d.bot == r.said.bot) {
            return Err(Verdict::No("no reply of this bot"));
        }
        let step = step_of(&r.said.step);
        let same = |h: &BotRecord| matches!(h, BotRecord::Report(x) if step_of(&x.said.step) == step);
        if held.at(&rec.slot()).is_none() && held.records().filter(|h| same(&h.rec)).count() >= REPORTS_MAX {
            return Err(Verdict::No("reports"));
        }
        Self::bots_add(o, &rec, local)
    }

    /// Why an event is closed by what is known now.
    fn event_why(&self, f: &Facts, e: &Entry, name: &str) -> Option<Why> {
        let kind = |version: &Option<String>| if version.is_some() { ClosedKind::Answer } else { ClosedKind::Discard };
        if let Some((pid, version)) = f.closings.get(name) {
            let sure = (e.life.sure && e.life.decided == Some(*pid)) || self.bots_fixed(*pid);
            return Some(Why { kind: kind(version), pid: Some(*pid), version: version.clone(), sure });
        }
        // the group may have dropped it: this seat's note counts, else the others'
        let noted = e.life.closed.filter(|c| is_decision(c.kind)).and(e.life.decided);
        if let Some(pid) = noted.filter(|pid| f.forgets && self.bots_block_names(*pid, name)) {
            return Some(Why { kind: kind(&e.life.version), pid: Some(pid), version: e.life.version.clone(), sure: self.bots_fixed(pid) });
        }
        let known = || f.others(e).filter(|c| is_decision(c.kind));
        if f.forgets && known().count() >= f.quorum().max(f.vouchers()) {
            return known().max_by_key(|c| c.at).map(|c| Why::just(c.kind));
        }
        if f.off(e) || (e.life.missed && epochs(e).any(|epoch| f.mode.closes(epoch))) {
            return Some(Why::just(ClosedKind::Off));
        }
        f.over(e).then(|| self.over_why(f, e))
    }

    /// A generation that is over for good: later somebody new may count from
    /// 1 again under the same id.
    fn over_why(&self, f: &Facts, e: &Entry) -> Why {
        let set = whose(e).and_then(|(c, _)| f.customers.get(c)).map(|(pid, _)| *pid);
        Why { sure: set.is_some_and(|pid| self.bots_fixed(pid)), ..Why::just(ClosedKind::Revoked) }
    }

    /// The same of a reply: it ends with its delivery.
    fn reply_why(&self, f: &Facts, e: &Entry, name: &str) -> (Option<Why>, Option<u64>) {
        let named = f.replies.get(name).map(|(pid, r)| (*pid, r.until));
        let noted = || e.life.decided.filter(|pid| f.forgets && self.bots_block_names(*pid, name)).map(|pid| (pid, 0));
        let decided = named.or_else(noted);
        let d = delivery_of(e);
        let (until, pid) = decided.map_or((u64::MAX, None), |(pid, until)| (until, Some(pid)));
        let bot_runs = drafts(e).next().is_some_and(|r| f.bot_runs(&r.bot));
        let why = if d.state(until, f.now).is_ended() {
            Some(Why::just(ClosedKind::Sent))
        } else if d.is_begun() {
            // nobody is left who could tell
            (!bot_runs).then(|| self.over_why(f, e))
        } else if f.off(e) {
            Some(Why::just(ClosedKind::Off))
        } else if f.over(e) {
            Some(self.over_why(f, e))
        } else {
            let lost = f.cards.get(name).map_or(f.now >= e.life.since.saturating_add(CARDLESS_SECS), |open| !open);
            (decided.is_none() && lost).then(|| Why::just(ClosedKind::Dropped))
        };
        (why.map(|w| Why { pid, ..w }), pid)
    }

    /// Closes, reopens or deletes one root, then brings this seat's mark up
    /// to date.
    fn bots_judge(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        let name = hex::encode(id);
        let mut life = e.life.clone();
        let Some(kind) = kind_of(e) else { return };
        let (gone, end) = match kind {
            Kind::Event => {
                settle(&mut life, self.event_why(f, e, &name), f, e);
                // kept beside the reply that closed it
                let reply = life.version.as_ref().and_then(|v| o.shelf.root(&hash_of(v)));
                let ended = reply.map_or(Some(0), |r| r.life.closed.map(|c| c.at));
                let at = |c: Closed| ended.is_some_and(|at| f.now >= at.max(c.at).saturating_add(f.retention));
                (life.closed.is_some_and(at), End::Event(life.closed.map_or(ClosedKind::Dropped, |c| c.kind)))
            }
            Kind::Reply => {
                let (why, decided) = self.reply_why(f, e, &name);
                settle(&mut life, why, f, e);
                life.decided = decided;
                let at = |c: Closed| f.now >= c.at.saturating_add(f.retention);
                (life.closed.is_some_and(at), End::Reply(life.closed.map_or(ClosedKind::Dropped, |c| c.kind)))
            }
            Kind::Customer => {
                let stands = f.standing(&e.group).is_some();
                let c = (!stands).then(|| life.closed.unwrap_or(Closed { kind: ClosedKind::Revoked, at: f.now }));
                life.closed = c;
                (c.is_some_and(|c| f.now >= c.at.saturating_add(f.retention)), End::Customer)
            }
            Kind::Bot => {
                let c = (!f.bot_runs(&e.group)).then(|| life.closed.unwrap_or(Closed { kind: ClosedKind::Revoked, at: f.now }));
                life.closed = c;
                let ended = f.bots.get(&e.group).is_some_and(|(pid, _)| self.bots_fixed(*pid));
                (c.is_some_and(|c| ended || f.now >= c.at.saturating_add(f.retention)), End::Bot)
            }
            Kind::Redemption => (f.now >= life.since.saturating_add(REDEMPTION_SECS), End::Redemption),
        };
        if gone {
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
        let reopened = e.life.closed.is_some() && life.closed.is_none();
        let old_holds: Vec<Slot> = match f.standing(&e.group).filter(|_| kind == Kind::Customer) {
            Some((pid, c)) if holds(e).any(|h| h.rev < c.rev) && self.bots_fixed(*pid) => {
                holds(e).filter(|h| h.rev < c.rev).map(|h| BotRecord::Hold(h.clone()).slot()).collect()
            }
            _ => Vec::new(),
        };
        if life != e.life {
            o.shelf.edit(id, |l| *l = life);
            o.changed = true;
        }
        if reopened {
            o.shelf.set_inert(id, |_, _| false);
        }
        for slot in old_holds {
            o.shelf.take_out(id, &slot);
        }
        if matches!(kind, Kind::Event | Kind::Reply) {
            self.bots_mark(o, f, id);
        }
    }

    /// Signs this seat's mark anew when it says something else than before.
    fn bots_mark(&self, o: &mut Open<Bots>, f: &Facts, id: &Hash) {
        let (Some(e), Some(sk)) = (o.shelf.root(id), self.identity_sk.as_ref()) else { return };
        if !o.shelf.meta.synced {
            return;
        }
        let old = marks(e).find(|m| m.by == f.me);
        let mut mark = Mark {
            request: hex::encode(id),
            by: f.me.clone(),
            n: old.map_or(0, |m| m.n),
            stored: true,
            ack: false,
            closed: e.life.closed,
            released: Vec::new(),
            sig: old.map(|m| m.sig.clone()).unwrap_or_default(),
        };
        if old == Some(&mark) {
            return;
        }
        let first = old.is_none() && intakes(e).next().is_some() && !intakes(e).any(|i| i.via == f.me);
        mark.n = mark.n.saturating_add(1);
        mark.sig = identity_sign(sk, &mark.signed_bytes(&self.republic_id()));
        let rec = BotRecord::Mark(mark);
        let hash = o.shelf.name(&rec);
        match o.shelf.put(rec, false) {
            Ok(()) if first => o.broadcast_mark(hash),
            Ok(()) => o.broadcast(hash),
            Err(why) => tracing::debug!(why, "bots_mark=refused"),
        }
    }
}

/// Closes or reopens an event or a reply by why it is closed now.
fn settle(life: &mut Life, why: Option<Why>, f: &Facts, e: &Entry) {
    let late = *life.late.get_or_insert(why.is_some());
    let Some(why) = why else {
        if life.closed.is_some() && !life.sure {
            (life.closed, life.decided, life.version) = (None, None, None);
        } else if late && life.closed.is_none() {
            life.late = Some(false);
        }
        return;
    };
    let waits = late && f.now < life.since.saturating_add(LATE_SECS);
    let other = life.closed.is_some_and(|c| c.kind != why.kind && (!life.sure || rank(why.kind) > rank(c.kind)));
    if (life.closed.is_none() && !waits) || other {
        let at = if late && life.closed.is_none() { f.closed_at(e) } else { f.now };
        life.closed = Some(Closed { kind: why.kind, at });
    }
    if life.closed.is_some_and(|c| c.kind == why.kind) {
        (life.decided, life.version, life.sure) = (why.pid, why.version, why.sure);
    }
}
