// SPDX-License-Identifier: GPL-3.0-or-later

//! Bots, customers and replies on the chain (`docs/17_bots_and_customers.md`):
//! payload types, their shape check, their part of the Consulate's fold, and
//! what the engine asks the folded group. All of it takes effect only where
//! [`crate::chain::CONSULATE_BOTS_FEATURE`] is enabled.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::bridge::{customer_id, provider_id};
use super::{
    decision_of, follows, hex_field, is_revoked, keep_newest, key_active, key_of, range, text, ConsulateOp, VoidReason,
    BYTES, OPEN, SUBMITS,
};

type List = [(u64, Value)];

/// The most bots that have not ended.
pub const BOTS_MAX: usize = 16;
/// The most machine keys a bot can have had, the present one included.
pub const MACHINES_MAX: usize = 64;
/// The longest name of a bot, bytes.
pub const BOT_NAME_MAX: usize = 64;
/// The most open invitations.
pub const INVITES_MAX: usize = 64;
/// The most ended invitations the group keeps.
pub const INVITES_ENDED_KEPT: usize = 64;
/// The most customers that have not ended.
pub const CUSTOMERS_MAX: usize = 1_024;
/// The most customers of one [`ImportAdmit`].
pub const IMPORT_PART: usize = 64;
/// The most events a reply closes, and the most replies it knows of.
pub const CLOSES_MAX: usize = 32;
/// The most replies the group keeps.
pub const REPLIES_KEPT: usize = 512;

/// A time a block may name, unix seconds; to the year 9999.
const TIME: std::ops::RangeInclusive<u64> = 1..=253_402_300_799;

/// A bot's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotState {
    /// It takes and sends.
    On,
    /// It rests.
    Paused,
    /// For good.
    Ended,
}

/// The bridge that runs a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    /// Its API key's id, 16 hex.
    pub key: String,
    /// Its own Ed25519 public key, 64 hex.
    pub pk: String,
}

/// A bot's record: complete, never a delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotSet {
    /// The bot, 16 hex.
    pub bot: String,
    /// Counts every change, from 1.
    pub rev: u32,
    /// The messenger; never changes.
    pub provider: String,
    /// Its account there; never changes.
    pub account: String,
    /// [`super::bridge::context_commitment`]; never changes.
    pub context: String,
    /// What the members call it.
    pub name: String,
    /// Its state.
    pub state: BotState,
    /// The bridge that runs it.
    pub machine: Option<Machine>,
    /// Every other machine key it had, the last one first.
    pub past: Vec<String>,
}

impl BotSet {
    /// `past` of the record that follows this one with `machine`.
    #[must_use]
    pub fn past_with(&self, machine: Option<&Machine>) -> Vec<String> {
        let now = machine.map(|m| m.pk.as_str());
        let had = self.machine.iter().map(|m| &m.pk).chain(&self.past);
        had.filter(|pk| Some(pk.as_str()) != now).cloned().collect()
    }

    /// Whether `pk` is or was a machine of this bot.
    #[must_use]
    pub fn had_machine(&self, pk: &str) -> bool {
        self.machine.iter().map(|m| &m.pk).chain(&self.past).any(|p| p == pk)
    }
}

/// A customer's own limits; `None` is the DAO's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomerLimits {
    /// Open events.
    pub open: Option<u32>,
    /// Bytes per event.
    pub bytes: Option<u32>,
    /// New events per 60 seconds.
    pub per_min: Option<u32>,
    /// New events per 60 minutes.
    pub per_hour: Option<u32>,
}

/// Opens an invitation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteSet {
    /// The invitation, 16 hex.
    pub invite: String,
    /// The bot it is for.
    pub bot: String,
    /// SHA-256 of the code, 64 hex.
    pub code: String,
    /// Until when seats admit by it, unix seconds. The chain has no clock.
    pub until: u64,
    /// Whether the admission takes a vote of its own.
    pub second_vote: bool,
    /// What the customer gets.
    pub limits: CustomerLimits,
}

/// Ends an open invitation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteEnd {
    /// The invitation.
    pub invite: String,
}

/// A customer's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomerState {
    /// Served.
    Active,
    /// Shut out; no invitation passes it.
    Blocked,
    /// Gone until a new invitation.
    Ended,
}

/// A customer's record: complete, never a delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomerSet {
    /// The customer, 16 hex.
    pub customer: String,
    /// The bot they are a customer of.
    pub bot: String,
    /// Counts every change, from 1.
    pub rev: u32,
    /// Counts the times they became active, from 1.
    pub gen: u32,
    /// Their state.
    pub state: CustomerState,
    /// Their own limits.
    pub limits: CustomerLimits,
    /// The invitation that let them in last; one the record before does not
    /// name makes this an admission. `None`: taken over by an import.
    pub invite: Option<String>,
}

/// Opens the import of a bridge's customers; replaces an open one of the bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportSet {
    /// The import, 16 hex.
    pub import: String,
    /// The bot.
    pub bot: String,
    /// The list's digest ([`super::export`]), 64 hex.
    pub digest: String,
    /// How many customers it holds.
    pub count: u32,
}

impl ImportSet {
    fn count(&self) -> usize {
        usize::try_from(self.count).unwrap_or(usize::MAX)
    }

    /// Into how many parts the list is cut.
    #[must_use]
    pub fn parts(&self) -> usize {
        self.count().div_ceil(IMPORT_PART)
    }

    fn fits(&self, a: &ImportAdmit) -> bool {
        let before = usize::try_from(a.part).unwrap_or(usize::MAX).saturating_mul(IMPORT_PART);
        self.import == a.import
            && self.bot == a.bot
            && before < self.count()
            && a.customers.len() == (self.count() - before).min(IMPORT_PART)
    }
}

/// A customer's state in a list that is taken over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportState {
    /// Served.
    Active,
    /// Shut out.
    Blocked,
}

/// One customer of an [`ImportAdmit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Imported {
    /// The customer.
    pub customer: String,
    /// Their state.
    pub state: ImportState,
}

/// Admits a part of the list, in any order. Somebody the DAO knows already
/// keeps the record they have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportAdmit {
    /// The import.
    pub import: String,
    /// The bot.
    pub bot: String,
    /// Which part, from 0: the entries from `part * 64` on.
    pub part: u32,
    /// The customers, in the list's order.
    pub customers: Vec<Imported>,
}

/// An event a reply closes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closes {
    /// The event, 64 hex.
    pub event: String,
    /// The digest of the content that counts, 64 hex.
    pub digest: String,
}

/// Decides a reply to a customer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    /// The customer.
    pub customer: String,
    /// Their generation.
    pub gen: u32,
    /// The version id, 64 hex; also the reply's own id.
    pub version: String,
    /// The events it closes.
    pub closes: Vec<Closes>,
    /// Until when it may be begun, unix seconds.
    pub until: u64,
    /// The version ids of deliveries begun for a reply no longer on the chain.
    pub after: Vec<String>,
}

/// Whether `payload` is one of the operations this module adds.
#[must_use]
pub fn is_bot_op(payload: &Value) -> bool {
    matches!(
        text(payload, "op"),
        "bot_set" | "invite_set" | "invite_end" | "customer_set" | "import_set" | "import_admit" | "reply"
    )
}

// --- the shape ------------------------------------------------------------------

pub(super) fn check_account(provider: &str, account: &str) -> Result<(), String> {
    provider_id("account", account)?;
    // another spelling of the number would be another context
    if provider == "telegram" && !account.parse::<u64>().is_ok_and(|n| n != 0 && n.to_string() == account) {
        return Err("account: the numeric bot id".to_string());
    }
    Ok(())
}

fn distinct<'a>(name: &str, mut all: impl Iterator<Item = &'a String>) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    if all.all(|x| seen.insert(x)) {
        return Ok(());
    }
    Err(format!("{name}: one twice"))
}

fn time(name: &str, v: u64) -> Result<(), String> {
    if TIME.contains(&v) {
        return Ok(());
    }
    Err(format!("{name}: {} to {}", TIME.start(), TIME.end()))
}

fn check_limits(l: &CustomerLimits) -> Result<(), String> {
    for (name, v, r) in
        [("open", l.open, &OPEN), ("bytes", l.bytes, &BYTES), ("per_min", l.per_min, &SUBMITS), ("per_hour", l.per_hour, &SUBMITS)]
    {
        v.map_or(Ok(()), |v| range(name, v, r))?;
    }
    Ok(())
}

fn check_bot(b: &BotSet) -> Result<(), String> {
    hex_field("bot", &b.bot, 16)?;
    range("rev", b.rev, &(1..=u32::MAX))?;
    let slug = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-');
    if !(1..=32).contains(&b.provider.len()) || !b.provider.bytes().all(slug) {
        return Err("provider: 1 to 32 of a-z, 0-9 and -".to_string());
    }
    check_account(&b.provider, &b.account)?;
    hex_field("context", &b.context, 64)?;
    if !(1..=BOT_NAME_MAX).contains(&b.name.len()) || b.name.trim() != b.name {
        return Err(format!("name: 1 to {BOT_NAME_MAX} bytes, no blank around it"));
    }
    if b.name.chars().any(crate::operator::hidden) {
        return Err("name: no invisible characters".to_string());
    }
    if let Some(m) = &b.machine {
        hex_field("key", &m.key, 16)?;
        hex_field("pk", &m.pk, 64)?;
    }
    b.past.iter().try_for_each(|p| hex_field("past", p, 64))?;
    let now = b.machine.iter().map(|m| &m.pk);
    distinct("past", now.clone().chain(&b.past))?;
    if now.chain(&b.past).count() > MACHINES_MAX {
        return Err(format!("past: at most {MACHINES_MAX} machines"));
    }
    Ok(())
}

/// The bot operations' part of [`super::check`].
pub(super) fn check(op: &ConsulateOp) -> Result<(), String> {
    match op {
        ConsulateOp::BotSet(b) => check_bot(b),
        ConsulateOp::InviteSet(i) => {
            hex_field("invite", &i.invite, 16)?;
            hex_field("bot", &i.bot, 16)?;
            hex_field("code", &i.code, 64)?;
            time("until", i.until)?;
            check_limits(&i.limits)
        }
        ConsulateOp::InviteEnd(i) => hex_field("invite", &i.invite, 16),
        ConsulateOp::CustomerSet(c) => {
            hex_field("customer", &c.customer, 16)?;
            hex_field("bot", &c.bot, 16)?;
            range("rev", c.rev, &(1..=u32::MAX))?;
            range("gen", c.gen, &(1..=u32::MAX))?;
            check_limits(&c.limits)?;
            c.invite.as_ref().map_or(Ok(()), |i| hex_field("invite", i, 16))
        }
        ConsulateOp::ImportSet(i) => {
            hex_field("import", &i.import, 16)?;
            hex_field("bot", &i.bot, 16)?;
            hex_field("digest", &i.digest, 64)?;
            if !(1..=CUSTOMERS_MAX).contains(&i.count()) {
                return Err(format!("count: 1 to {CUSTOMERS_MAX}"));
            }
            Ok(())
        }
        ConsulateOp::ImportAdmit(a) => {
            hex_field("import", &a.import, 16)?;
            hex_field("bot", &a.bot, 16)?;
            if !(1..=IMPORT_PART).contains(&a.customers.len()) {
                return Err(format!("customers: 1 to {IMPORT_PART}"));
            }
            a.customers.iter().try_for_each(|c| hex_field("customer", &c.customer, 16))?;
            distinct("customers", a.customers.iter().map(|c| &c.customer))
        }
        ConsulateOp::Reply(r) => {
            hex_field("customer", &r.customer, 16)?;
            range("gen", r.gen, &(1..=u32::MAX))?;
            hex_field("version", &r.version, 64)?;
            time("until", r.until)?;
            if r.closes.len() > CLOSES_MAX || r.after.len() > CLOSES_MAX {
                return Err(format!("closes, after: at most {CLOSES_MAX}"));
            }
            for c in &r.closes {
                hex_field("event", &c.event, 64)?;
                hex_field("digest", &c.digest, 64)?;
            }
            distinct("closes", r.closes.iter().map(|c| &c.event))?;
            r.after.iter().try_for_each(|a| hex_field("after", a, 64))?;
            distinct("after", std::iter::once(&r.version).chain(&r.after))
        }
        _ => Ok(()),
    }
}

// --- what the group says --------------------------------------------------------

fn ops<'a>(list: &'a List, op: &'a str) -> impl Iterator<Item = (u64, ConsulateOp)> + 'a {
    let fits = move |p: &Value| text(p, "op") == op;
    list.iter().filter(move |(_, p)| fits(p)).filter_map(|(id, p)| Some((*id, ConsulateOp::deserialize(p).ok()?)))
}

/// Every bot, the ended ones too, by its last vote.
#[must_use]
pub fn bots(list: &List) -> Vec<BotSet> {
    let bot = |(_, op)| if let ConsulateOp::BotSet(b) = op { Some(b) } else { None };
    ops(list, "bot_set").filter_map(bot).collect()
}

/// A bot's record.
#[must_use]
pub fn bot_of(list: &List, bot: &str) -> Option<BotSet> {
    bots(list).into_iter().find(|b| b.bot == bot)
}

/// The bots a key runs: what makes it a bridge's.
#[must_use]
pub fn bots_of_key(list: &List, key: &str) -> Vec<BotSet> {
    let runs = |b: &BotSet| b.state != BotState::Ended && b.machine.as_ref().is_some_and(|m| m.key == key);
    bots(list).into_iter().filter(runs).collect()
}

/// The open invitations.
#[must_use]
pub fn open_invites(list: &List) -> Vec<InviteSet> {
    let invite = |(_, op)| if let ConsulateOp::InviteSet(i) = op { Some(i) } else { None };
    ops(list, "invite_set").filter_map(invite).collect()
}

/// What became of an invitation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteFate {
    /// It waits for somebody.
    Open(InviteSet),
    /// It let this customer in.
    Used(String),
    /// Ended by a vote.
    Ended,
    /// Not applied here, or closed longer ago than the group tells: ended
    /// before [`INVITES_ENDED_KEPT`] others, of an ended bot, or of a
    /// customer another one let in since.
    Unknown,
}

/// What became of `invite`.
#[must_use]
pub fn invite_fate(list: &List, invite: &str) -> InviteFate {
    if let Some(i) = open_invites(list).into_iter().find(|i| i.invite == invite) {
        return InviteFate::Open(i);
    }
    let used = list.iter().find(|(_, p)| text(p, "op") == "customer_set" && text(p, "invite") == invite);
    if let Some((_, p)) = used {
        return InviteFate::Used(text(p, "customer").to_string());
    }
    let ended = list.iter().any(|(_, p)| text(p, "op") == "invite_end" && text(p, "invite") == invite);
    if ended { InviteFate::Ended } else { InviteFate::Unknown }
}

/// Every customer of a bot that has not ended, with the proposal that set
/// them last. The customers of an ended bot are gone.
#[must_use]
pub fn customers(list: &List) -> BTreeMap<String, (u64, CustomerSet)> {
    let mut out = BTreeMap::new();
    for (id, op) in ops(list, "import_admit") {
        let ConsulateOp::ImportAdmit(a) = op else { continue };
        for c in a.customers {
            let state = match c.state {
                ImportState::Active => CustomerState::Active,
                ImportState::Blocked => CustomerState::Blocked,
            };
            let (customer, bot, limits) = (c.customer, a.bot.clone(), CustomerLimits::default());
            let set = CustomerSet { customer: customer.clone(), bot, rev: 1, gen: 1, state, limits, invite: None };
            out.entry(customer).or_insert((id, set));
        }
    }
    for (id, op) in ops(list, "customer_set") {
        if let ConsulateOp::CustomerSet(c) = op {
            out.insert(c.customer.clone(), (id, c));
        }
    }
    out
}

/// A customer's record, with the proposal that set it.
#[must_use]
pub fn customer_of(list: &List, customer: &str) -> Option<(u64, CustomerSet)> {
    customers(list).remove(customer)
}

/// The customer a context id is.
#[must_use]
pub fn customer_of_context(list: &List, bot: &str, context_id: &str) -> Option<(u64, CustomerSet)> {
    customer_of(list, &customer_id(bot, context_id)).filter(|(_, c)| c.bot == bot)
}

/// A bot's open import and the parts it has.
#[must_use]
pub fn open_import(list: &List, bot: &str) -> Option<(ImportSet, BTreeSet<u32>)> {
    let import = |(_, op)| if let ConsulateOp::ImportSet(i) = op { Some(i) } else { None };
    let set = ops(list, "import_set").filter_map(import).find(|i| i.bot == bot)?;
    let parts = parts_of(list, &set.import);
    Some((set, parts))
}

fn parts_of(list: &List, import: &str) -> BTreeSet<u32> {
    let of = list.iter().filter(|(_, p)| text(p, "op") == "import_admit" && text(p, "import") == import);
    of.filter_map(|(_, p)| p.get("part").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())).collect()
}

/// The replies the group keeps, in the order of their blocks, with their
/// proposals. One whose customer the group no longer has went with its bot.
#[must_use]
pub fn replies(list: &List) -> Vec<(u64, Reply)> {
    let reply = |(id, op)| if let ConsulateOp::Reply(r) = op { Some((id, r)) } else { None };
    ops(list, "reply").filter_map(reply).collect()
}

/// A reply by its version id.
#[must_use]
pub fn reply_of(list: &List, version: &str) -> Option<(u64, Reply)> {
    replies(list).into_iter().find(|(_, r)| r.version == version)
}

/// The reply that closed an event, and the digest of the content that counts.
#[must_use]
pub fn closed_event<'a>(list: &'a List, event: &str) -> Option<(u64, &'a str)> {
    list.iter().filter(|(_, p)| text(p, "op") == "reply").find_map(|(id, p)| {
        let closes = p.get("closes")?.as_array()?;
        closes.iter().find(|c| text(c, "event") == event).map(|c| (*id, text(c, "digest")))
    })
}

/// The one admission that `invite` allows for a context: everything in it
/// follows from the two and the chain.
///
/// # Errors
/// Why there is none.
pub fn admission(list: &List, invite: &str, context_id: &str) -> Result<CustomerSet, VoidReason> {
    let i = open_invite(list, invite)?;
    let customer = customer_id(&i.bot, context_id);
    let (rev, gen) = match customer_of(list, &customer) {
        None => (0, 0),
        Some((_, c)) => match c.state {
            CustomerState::Ended => (c.rev, c.gen),
            CustomerState::Active => return Err(VoidReason::CustomerActive),
            CustomerState::Blocked => return Err(VoidReason::CustomerBlocked),
        },
    };
    let next = |n: u32| n.checked_add(1).ok_or(VoidReason::Stale);
    let (rev, gen, invite) = (next(rev)?, next(gen)?, Some(i.invite));
    Ok(CustomerSet { customer, bot: i.bot, rev, gen, state: CustomerState::Active, limits: i.limits, invite })
}

// --- the fold -------------------------------------------------------------------

fn open_invite(list: &List, invite: &str) -> Result<InviteSet, VoidReason> {
    match invite_fate(list, invite) {
        InviteFate::Open(i) => Ok(i),
        InviteFate::Used(_) => Err(VoidReason::InviteUsed),
        InviteFate::Ended => Err(VoidReason::InviteEnded),
        InviteFate::Unknown => Err(VoidReason::UnknownInvite),
    }
}

fn live_bot(list: &List, bot: &str) -> Result<BotSet, VoidReason> {
    match bot_of(list, bot) {
        None => Err(VoidReason::UnknownBot),
        Some(b) if b.state == BotState::Ended => Err(VoidReason::BotEnded),
        Some(b) => Ok(b),
    }
}

fn room(all: &BTreeMap<String, (u64, CustomerSet)>, more: usize) -> Result<(), VoidReason> {
    let there = all.values().filter(|(_, c)| c.state != CustomerState::Ended).count();
    if there + more > CUSTOMERS_MAX {
        return Err(VoidReason::TooManyCustomers);
    }
    Ok(())
}

fn admit_bot(list: &List, b: &BotSet) -> Result<(), VoidReason> {
    let all = bots(list);
    let cur = all.iter().find(|c| c.bot == b.bot);
    match cur {
        None => {
            if b.rev != 1 || !b.past.is_empty() || b.state == BotState::Ended {
                return Err(VoidReason::BotChange);
            }
            let live = || all.iter().filter(|c| c.state != BotState::Ended);
            if live().any(|c| c.provider == b.provider && c.account == b.account) {
                return Err(VoidReason::AccountTaken);
            }
            if live().count() >= BOTS_MAX {
                return Err(VoidReason::TooManyBots);
            }
        }
        Some(cur) => {
            if cur.state == BotState::Ended {
                return Err(VoidReason::BotEnded);
            }
            follows(b.rev, cur.rev)?;
            let same = b.provider == cur.provider && b.account == cur.account && b.context == cur.context;
            if !same || b.past != cur.past_with(b.machine.as_ref()) {
                return Err(VoidReason::BotChange);
            }
        }
    }
    // a bot whose key was revoked can still be paused and ended
    let kept = cur.is_some_and(|c| c.machine == b.machine);
    match &b.machine {
        Some(m) if !kept => key_active(list, &m.key),
        _ => Ok(()),
    }
}

fn admit_customer(list: &List, c: &CustomerSet) -> Result<(), VoidReason> {
    live_bot(list, &c.bot)?;
    let all = customers(list);
    let cur = all.get(&c.customer).map(|(_, c)| c);
    if cur.is_some_and(|cur| cur.bot != c.bot) {
        return Err(VoidReason::CustomerChange);
    }
    let before = cur.and_then(|c| c.invite.as_ref());
    if let Some(invite) = c.invite.as_ref().filter(|i| Some(*i) != before) {
        let i = open_invite(list, invite)?;
        let (rev, gen) = cur.map_or((0, 0), |c| (c.rev, c.gen));
        follows(c.rev, rev)?;
        match cur.map(|c| c.state) {
            Some(CustomerState::Active) => return Err(VoidReason::CustomerActive),
            Some(CustomerState::Blocked) => return Err(VoidReason::CustomerBlocked),
            Some(CustomerState::Ended) | None => {}
        }
        let fits = c.bot == i.bot && c.state == CustomerState::Active && c.limits == i.limits;
        if !fits || gen.checked_add(1) != Some(c.gen) {
            return Err(VoidReason::CustomerChange);
        }
        return room(&all, 1);
    }
    let cur = cur.ok_or(VoidReason::UnknownCustomer)?;
    follows(c.rev, cur.rev)?;
    if cur.state == CustomerState::Ended {
        return Err(VoidReason::CustomerEnded);
    }
    let back = cur.state == CustomerState::Blocked && c.state == CustomerState::Active;
    let gen = if back { cur.gen.checked_add(1) } else { Some(cur.gen) };
    if c.invite != cur.invite || gen != Some(c.gen) {
        return Err(VoidReason::CustomerChange);
    }
    Ok(())
}

fn admit_part(list: &List, a: &ImportAdmit) -> Result<(), VoidReason> {
    live_bot(list, &a.bot)?;
    let (set, parts) = open_import(list, &a.bot).filter(|(s, _)| s.import == a.import).ok_or(VoidReason::UnknownImport)?;
    if parts.contains(&a.part) {
        return Err(VoidReason::Decided);
    }
    if !set.fits(a) {
        return Err(VoidReason::ImportPart);
    }
    let all = customers(list);
    room(&all, a.customers.iter().filter(|c| !all.contains_key(&c.customer)).count())
}

fn admit_reply(list: &List, r: &Reply) -> Result<(), VoidReason> {
    let (_, c) = customer_of(list, &r.customer).ok_or(VoidReason::UnknownCustomer)?;
    if c.state != CustomerState::Active || c.gen != r.gen {
        return Err(VoidReason::GenerationOver);
    }
    let ended = |c: &Closes| closed_event(list, &c.event).is_some() || decision_of(list, &c.event).is_some();
    if reply_of(list, &r.version).is_some() || r.closes.iter().any(ended) {
        return Err(VoidReason::Decided);
    }
    Ok(())
}

/// The bot operations' part of the fold's verdict.
pub(super) fn admit(list: &List, op: &ConsulateOp) -> Result<(), VoidReason> {
    match op {
        ConsulateOp::BotSet(b) => admit_bot(list, b),
        ConsulateOp::InviteSet(i) => {
            live_bot(list, &i.bot)?;
            let open = open_invites(list);
            if invite_fate(list, &i.invite) != InviteFate::Unknown || open.iter().any(|o| o.code == i.code) {
                return Err(VoidReason::InviteKnown);
            }
            if open.len() >= INVITES_MAX { Err(VoidReason::TooManyInvites) } else { Ok(()) }
        }
        ConsulateOp::InviteEnd(i) => open_invite(list, &i.invite).map(|_| ()),
        ConsulateOp::CustomerSet(c) => admit_customer(list, c),
        ConsulateOp::ImportSet(i) => {
            live_bot(list, &i.bot)?;
            let known = |p: &Value| matches!(text(p, "op"), "import_set" | "import_admit") && text(p, "import") == i.import;
            if list.iter().any(|(_, p)| known(p)) { Err(VoidReason::ImportKnown) } else { Ok(()) }
        }
        ConsulateOp::ImportAdmit(a) => admit_part(list, a),
        ConsulateOp::Reply(r) => admit_reply(list, r),
        _ => Ok(()),
    }
}

/// Drops the parts of closed imports whose every customer has a later record.
fn prune(list: &mut Vec<(u64, Value)>) {
    if !list.iter().any(|(_, p)| text(p, "op") == "import_admit") {
        return;
    }
    let all = customers(list);
    let open: BTreeSet<String> =
        list.iter().filter(|(_, p)| text(p, "op") == "import_set").map(|(_, p)| text(p, "import").to_string()).collect();
    let says = |id: u64, p: &Value| {
        let theirs = p.get("customers").and_then(Value::as_array).into_iter().flatten();
        theirs.into_iter().any(|c| all.get(text(c, "customer")).is_some_and(|(by, _)| *by == id))
    };
    list.retain(|(id, p)| text(p, "op") != "import_admit" || open.contains(text(p, "import")) || says(*id, p));
}

/// Takes an admitted bot operation into the group.
pub(super) fn take(list: &mut Vec<(u64, Value)>, id: u64, op: &ConsulateOp, payload: &Value) {
    let is = |p: &Value, op: &str, field: &str, v: &str| text(p, "op") == op && text(p, field) == v;
    match op {
        ConsulateOp::BotSet(b) => {
            let ended = b.state == BotState::Ended;
            let theirs = |p: &Value| {
                matches!(text(p, "op"), "invite_set" | "customer_set" | "import_set" | "import_admit") && text(p, "bot") == b.bot
            };
            list.retain(|(_, p)| !is(p, "bot_set", "bot", &b.bot) && !(ended && theirs(p)));
        }
        ConsulateOp::InviteEnd(i) => list.retain(|(_, p)| !is(p, "invite_set", "invite", &i.invite)),
        ConsulateOp::CustomerSet(c) => {
            let invite = c.invite.as_deref().unwrap_or_default();
            list.retain(|(_, p)| !is(p, "customer_set", "customer", &c.customer) && !is(p, "invite_set", "invite", invite));
        }
        ConsulateOp::ImportSet(i) => list.retain(|(_, p)| !is(p, "import_set", "bot", &i.bot)),
        _ => {}
    }
    list.push((id, payload.clone()));
    match op {
        ConsulateOp::InviteEnd(_) => keep_newest(list, INVITES_ENDED_KEPT, |p| text(p, "op") == "invite_end"),
        ConsulateOp::Reply(_) => keep_newest(list, REPLIES_KEPT, |p| text(p, "op") == "reply"),
        ConsulateOp::ImportAdmit(a) => {
            if open_import(list, &a.bot).is_some_and(|(set, parts)| parts.len() == set.parts()) {
                list.retain(|(_, p)| !is(p, "import_set", "import", &a.import));
            }
        }
        _ => {}
    }
    if matches!(op, ConsulateOp::CustomerSet(_) | ConsulateOp::ImportSet(_) | ConsulateOp::ImportAdmit(_)) {
        prune(list);
    }
}

// --- a served cut ---------------------------------------------------------------

fn need(ok: bool, why: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why.to_string()) }
}

/// Whether a fold can have made the bot entries of a group whose payloads
/// all passed [`super::check`].
pub(super) fn check_group(list: &[(u64, Value)]) -> Result<(), String> {
    if !list.iter().any(|(_, p)| is_bot_op(p)) {
        return Ok(());
    }
    let all_bots = bots(list);
    distinct("bot", all_bots.iter().map(|b| &b.bot))?;
    let live: BTreeMap<&str, &BotSet> =
        all_bots.iter().filter(|b| b.state != BotState::Ended).map(|b| (b.bot.as_str(), b)).collect();
    need(live.len() <= BOTS_MAX, "bot: too many")?;
    let accounts: BTreeSet<_> = live.values().map(|b| (&b.provider, &b.account)).collect();
    need(accounts.len() == live.len(), "bot: an account twice")?;
    for b in &all_bots {
        let changes = usize::try_from(b.rev - 1).unwrap_or(usize::MAX);
        need(b.past.len() <= changes && (b.state != BotState::Ended || changes > 0), "bot: rev too low")?;
        let known = |m: &Machine| key_of(list, &m.key).is_some() || is_revoked(list, &m.key);
        need(b.machine.as_ref().map_or(true, known), "bot: key never set")?;
    }
    let of_live = |bot: &str| need(live.contains_key(bot), "an entry of no bot");

    let open = open_invites(list);
    need(open.len() <= INVITES_MAX, "invite: too many")?;
    distinct("invite code", open.iter().map(|i| &i.code))?;
    open.iter().try_for_each(|i| of_live(&i.bot))?;
    let ended: Vec<String> =
        list.iter().filter(|(_, p)| text(p, "op") == "invite_end").map(|(_, p)| text(p, "invite").to_string()).collect();
    need(ended.len() <= INVITES_ENDED_KEPT, "invite: too many ended")?;

    let all = customers(list);
    let mut sets = Vec::new();
    for (_, op) in ops(list, "customer_set") {
        let ConsulateOp::CustomerSet(c) = op else { continue };
        of_live(&c.bot)?;
        need(c.gen <= c.rev && 2 * u64::from(c.gen - 1) <= u64::from(c.rev), "customer: rev too low")?;
        let admitted = c.invite.is_some() && c.state == CustomerState::Active;
        need(c.rev > 1 || admitted, "customer: never admitted")?;
        sets.push(c);
    }
    distinct("customer", sets.iter().map(|c| &c.customer))?;
    let used = sets.iter().filter_map(|c| c.invite.as_ref());
    distinct("invite", open.iter().map(|i| &i.invite).chain(&ended).chain(used))?;
    room(&all, 0).map_err(|e| e.to_string())?;

    let imports: Vec<ImportSet> =
        ops(list, "import_set").filter_map(|(_, op)| if let ConsulateOp::ImportSet(i) = op { Some(i) } else { None }).collect();
    distinct("import", imports.iter().map(|i| &i.import))?;
    distinct("import bot", imports.iter().map(|i| &i.bot))?;
    for i in &imports {
        of_live(&i.bot)?;
        need(parts_of(list, &i.import).len() < i.parts(), "import: complete and still open")?;
    }
    let mut parts = BTreeSet::new();
    for (_, op) in ops(list, "import_admit") {
        let ConsulateOp::ImportAdmit(a) = op else { continue };
        of_live(&a.bot)?;
        need(imports.iter().find(|i| i.import == a.import).map_or(true, |i| i.fits(&a)), "import: a part that does not fit")?;
        need(parts.insert((a.import, a.part)), "import: a part twice")?;
    }
    let mut pruned = list.to_vec();
    prune(&mut pruned);
    need(pruned.len() == list.len(), "import: a part nobody needs")?;

    let replies = replies(list);
    need(replies.len() <= REPLIES_KEPT, "reply: too many")?;
    distinct("reply", replies.iter().map(|(_, r)| &r.version))?;
    distinct("event", replies.iter().flat_map(|(_, r)| r.closes.iter().map(|c| &c.event)))?;
    for (_, r) in &replies {
        need(r.closes.iter().all(|c| decision_of(list, &c.event).is_none()), "event: closed twice")?;
        match all.get(&r.customer) {
            // a customer goes only with their bot
            _ if live.len() < all_bots.len() => {}
            Some((_, c)) => need(r.gen <= c.gen, "reply: a generation to come")?,
            None => need(false, "reply: to nobody")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
