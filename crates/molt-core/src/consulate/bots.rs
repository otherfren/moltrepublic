// SPDX-License-Identifier: GPL-3.0-or-later

//! Bots, customers and replies on the chain (`docs_archive/consulate/bots_and_customers.md`):
//! payload types, their shape check, their part of the Consulate's fold, and
//! what the engine asks the folded group. All of it takes effect only where
//! [`crate::chain::CONSULATE_BOTS_FEATURE`] is enabled.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::bridge::{customer_id, is_address, is_guid_pair, provider_id};
use super::{
    decision_of, follows, hex_field, is_revoked, keep_newest, key_active, key_of, range, text, ConsulateOp, VoidReason,
    BYTES, OPEN, SUBMITS,
};

type List = [(u64, Value)];

/// The most bots that have not ended.
pub const BOTS_MAX: usize = 16;
/// The most machines a bot can have one after the other: each time it is given
/// to another one or taken from one counts.
pub const MACHINES_MAX: usize = 32;
/// The longest name of a bot, bytes.
pub const BOT_NAME_MAX: usize = 64;
/// The most open invitations.
pub const INVITES_MAX: usize = 64;
/// The most used and ended invitations the group keeps.
pub const INVITES_CLOSED_KEPT: usize = 64;
/// The most ended bots the group keeps.
pub const BOTS_ENDED_KEPT: usize = 32;
/// The most customers that have not ended.
pub const CUSTOMERS_MAX: usize = 1_024;
/// The most ended customers the group keeps. Whoever is dropped comes back
/// as somebody new, with generation 1.
pub const CUSTOMERS_ENDED_KEPT: usize = 2_048;
/// The most customers of one [`ImportAdmit`].
pub const IMPORT_PART: usize = 64;
/// The most events a reply closes, and the most replies it knows of.
pub const CLOSES_MAX: usize = 32;
/// The most replies to one customer that have not reached their end.
pub const REPLIES_OPEN: usize = 32;
/// The most replies the group keeps: the largest group has to fit a served
/// cut.
pub const REPLIES_KEPT: usize = 256;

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

/// A customer's own limits; `None` is the DAO's, for `bytes` the one of the
/// bot's key.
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

impl CustomerSet {
    /// The lowest `rev` that reaches this generation and state. An invited
    /// customer began active, and one an import brought in can have begun
    /// blocked; an import and a later invitation leave `invite` set too.
    fn least_rev(&self, began_blocked: bool) -> u64 {
        let (gen, active) = (u64::from(self.gen), self.state == CustomerState::Active);
        if !began_blocked {
            return 2 * gen - u64::from(active);
        }
        match (gen, self.state) {
            (1, CustomerState::Blocked) => 1,
            (1, _) => 2,
            // the invitation takes an end first
            (2, _) if self.invite.is_some() => 4 - u64::from(active),
            _ => 2 * gen - 1 - u64::from(active),
        }
    }

    /// Whether generation 1 can have been active.
    fn can_have_begun_active(&self) -> bool {
        u64::from(self.rev) >= self.least_rev(false)
    }

    /// Whether the rules lead to this record.
    fn reachable(&self) -> bool {
        // an invited one in generation 1 never was blocked at first
        let blocked_first = !(self.gen == 1 && (self.invite.is_some() || self.state == CustomerState::Active));
        let least = if blocked_first { self.least_rev(true) } else { self.least_rev(false) };
        let as_imported = self.invite.is_some() || self.rev > 1 || self.limits == CustomerLimits::default();
        as_imported && u64::from(self.rev) >= least
    }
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

impl Imported {
    fn record(&self, bot: &str) -> CustomerSet {
        let state = match self.state {
            ImportState::Active => CustomerState::Active,
            ImportState::Blocked => CustomerState::Blocked,
        };
        let (customer, bot) = (self.customer.clone(), bot.to_string());
        CustomerSet { customer, bot, rev: 1, gen: 1, state, limits: CustomerLimits::default(), invite: None }
    }
}

/// Admits a part of the list, in any order. Void if the DAO knows one of
/// them, of whatever bot.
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

/// What the group remembers of a used or ended invitation, under the proposal
/// that closed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteClosed {
    /// The invitation.
    pub invite: String,
    /// The bot it was for.
    pub bot: String,
    /// The hash of its code.
    pub code: String,
    /// Whom it let in; `None`: ended.
    pub customer: Option<String>,
}

/// A part an open import has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportPart {
    import: String,
    bot: String,
    part: u32,
}

/// A machine that ran a bot no more from this place in the group's order on.
/// Each stays until its bot ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineLeft {
    /// The bot.
    pub bot: String,
    /// The machine's key.
    pub pk: String,
    /// The API key it used.
    pub key: String,
}

/// The entries of the group that no member signs: a block with one is
/// refused as an unknown operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Kept {
    InviteClosed(InviteClosed),
    ImportPart(ImportPart),
    MachineLeft(MachineLeft),
}

fn entry_of(op: &ConsulateOp) -> Value {
    serde_json::to_value(op).expect("plain fields")
}

impl Kept {
    fn entry(&self) -> Value {
        serde_json::to_value(self).expect("plain fields")
    }
}

/// Whether `entry` is one only a group holds.
#[must_use]
pub fn is_kept(entry: &Value) -> bool {
    matches!(text(entry, "op"), "invite_closed" | "import_part" | "machine_left")
}

pub(super) fn check_kept(entry: &Value) -> Result<(), String> {
    match Kept::deserialize(entry).map_err(|e| e.to_string())? {
        Kept::InviteClosed(i) => {
            hex_field("invite", &i.invite, 16)?;
            hex_field("bot", &i.bot, 16)?;
            hex_field("code", &i.code, 64)?;
            i.customer.as_ref().map_or(Ok(()), |c| hex_field("customer", c, 16))
        }
        Kept::ImportPart(p) => {
            hex_field("import", &p.import, 16)?;
            hex_field("bot", &p.bot, 16)
        }
        Kept::MachineLeft(m) => {
            hex_field("bot", &m.bot, 16)?;
            hex_field("pk", &m.pk, 64)?;
            hex_field("key", &m.key, 16)
        }
    }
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
    // another spelling would be another context
    match provider {
        "telegram" if !account.parse::<u64>().is_ok_and(|n| n != 0 && n.to_string() == account) => Err("account: the numeric bot id".to_string()),
        "teams" if !is_guid_pair(account) => Err("account: <tenant id>/<app id>, lowercase".to_string()),
        "email" if !is_address(account) => Err("account: one mail address, lowercase".to_string()),
        _ => Ok(()),
    }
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

/// Every bot and the newest ended ones, by their last votes.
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

/// The machines that ran a bot before, in the group's order, each with its
/// place there: what stands behind it was decided later.
#[must_use]
pub fn machines_left(list: &List) -> Vec<(usize, u64, MachineLeft)> {
    let left = |(at, (id, p)): (usize, &(u64, Value))| match Kept::deserialize(p) {
        Ok(Kept::MachineLeft(m)) => Some((at, *id, m)),
        _ => None,
    };
    list.iter().enumerate().filter(|(_, (_, p))| text(p, "op") == "machine_left").filter_map(left).collect()
}

fn left_by(list: &List, bot: &str) -> Vec<MachineLeft> {
    machines_left(list).into_iter().map(|(_, _, m)| m).filter(|m| m.bot == bot).collect()
}

/// The machine `cur` had that `b` has no more.
fn leaves(cur: &BotSet, b: &BotSet) -> Option<MachineLeft> {
    let m = cur.machine.as_ref().filter(|_| cur.machine != b.machine)?;
    Some(MachineLeft { bot: cur.bot.clone(), pk: m.pk.clone(), key: m.key.clone() })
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
    /// Not applied here, or closed before [`INVITES_CLOSED_KEPT`] others.
    Unknown,
}

/// The newest used and ended invitations, the oldest first.
#[must_use]
pub fn closed_invites(list: &List) -> Vec<InviteClosed> {
    closed_invites_by(list).into_iter().map(|(_, i)| i).collect()
}

/// The same with the proposals that closed them.
#[must_use]
pub fn closed_invites_by(list: &List) -> Vec<(u64, InviteClosed)> {
    let closed = |(id, p): &(u64, Value)| match Kept::deserialize(p) {
        Ok(Kept::InviteClosed(i)) => Some((*id, i)),
        _ => None,
    };
    list.iter().filter(|(_, p)| text(p, "op") == "invite_closed").filter_map(closed).collect()
}

/// What became of `invite`.
#[must_use]
pub fn invite_fate(list: &List, invite: &str) -> InviteFate {
    if let Some(i) = open_invites(list).into_iter().find(|i| i.invite == invite) {
        return InviteFate::Open(i);
    }
    if let Some(i) = closed_invites(list).into_iter().find(|i| i.invite == invite) {
        return i.customer.map_or(InviteFate::Ended, InviteFate::Used);
    }
    let by = list.iter().find(|(_, p)| text(p, "op") == "customer_set" && text(p, "invite") == invite);
    by.map_or(InviteFate::Unknown, |(_, p)| InviteFate::Used(text(p, "customer").to_string()))
}

/// Every customer of a bot that has not ended and the newest ended ones,
/// with the proposal that set them last. The customers of an ended bot are
/// gone.
#[must_use]
pub fn customers(list: &List) -> BTreeMap<String, (u64, CustomerSet)> {
    let set = |(id, op)| if let ConsulateOp::CustomerSet(c) = op { Some((c.customer.clone(), (id, c))) } else { None };
    ops(list, "customer_set").filter_map(set).collect()
}

/// A customer's record, with the proposal that set it.
#[must_use]
pub fn customer_of(list: &List, customer: &str) -> Option<(u64, CustomerSet)> {
    let theirs = |p: &Value| text(p, "op") == "customer_set" && text(p, "customer") == customer;
    let (id, p) = list.iter().find(|(_, p)| theirs(p))?;
    match ConsulateOp::deserialize(p) {
        Ok(ConsulateOp::CustomerSet(c)) => Some((*id, c)),
        _ => None,
    }
}

/// The customer a context id is.
#[must_use]
pub fn customer_of_context(list: &List, bot: &str, context_id: &str) -> Option<(u64, CustomerSet)> {
    customer_of(list, &customer_id(bot, context_id)).filter(|(_, c)| c.bot == bot)
}

/// The open imports, one of a bot at most.
#[must_use]
pub fn imports(list: &List) -> Vec<ImportSet> {
    ops(list, "import_set").filter_map(|(_, op)| if let ConsulateOp::ImportSet(i) = op { Some(i) } else { None }).collect()
}

/// A bot's open import and the parts it has.
#[must_use]
pub fn open_import(list: &List, bot: &str) -> Option<(ImportSet, BTreeSet<u32>)> {
    let set = imports(list).into_iter().find(|i| i.bot == bot)?;
    let parts = parts_of(list, &set.import);
    Some((set, parts))
}

fn parts_of(list: &List, import: &str) -> BTreeSet<u32> {
    let of = list.iter().filter(|(_, p)| text(p, "op") == "import_part" && text(p, "import") == import);
    of.filter_map(|(_, p)| p.get("part").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())).collect()
}

/// The replies the group keeps, in the order of their blocks, with their
/// proposals. A customer the group no longer has went with their bot or ended
/// before [`CUSTOMERS_ENDED_KEPT`] others.
#[must_use]
pub fn replies(list: &List) -> Vec<(u64, Reply)> {
    let reply = |(id, op)| if let ConsulateOp::Reply(r) = op { Some((id, r)) } else { None };
    ops(list, "reply").filter_map(reply).collect()
}

/// The reply the next one pushes out. No seat proposes or signs a new one
/// while this one has not reached its end.
#[must_use]
pub fn next_pushed_out(list: &List) -> Option<(u64, Reply)> {
    let all = replies(list);
    if all.len() < REPLIES_KEPT { None } else { all.into_iter().next() }
}

/// A reply by its version id.
#[must_use]
pub fn reply_of(list: &List, version: &str) -> Option<(u64, Reply)> {
    replies(list).into_iter().find(|(_, r)| r.version == version)
}

/// The reply that closed an event, and the digest of the content that counts;
/// `None` too when [`REPLIES_KEPT`] newer replies stand.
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

fn is_ended(p: &Value, op: &str) -> bool {
    text(p, "op") == op && text(p, "state") == "ended"
}

fn room(list: &List, more: usize) -> Result<(), VoidReason> {
    let there = list.iter().filter(|(_, p)| text(p, "op") == "customer_set" && text(p, "state") != "ended").count();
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
            let left = left_by(list, &b.bot);
            let now = cur.machine.iter().map(|m| (&m.key, &m.pk));
            let mut had = now.chain(left.iter().map(|m| (&m.key, &m.pk)));
            // whoever held the old machine holds its API key too
            if b.machine.as_ref().is_some_and(|m| had.any(|(key, pk)| *key == m.key && *pk != m.pk)) {
                return Err(VoidReason::MachineKeyUsed);
            }
            if b.state != BotState::Ended && leaves(cur, b).is_some() && left.len() + 1 >= MACHINES_MAX {
                return Err(VoidReason::TooManyMachines);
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
    let cur = customer_of(list, &c.customer).map(|(_, c)| c);
    if cur.as_ref().is_some_and(|cur| cur.bot != c.bot) {
        return Err(VoidReason::CustomerChange);
    }
    let before = cur.as_ref().and_then(|c| c.invite.as_ref());
    if let Some(invite) = c.invite.as_ref().filter(|i| Some(*i) != before) {
        let i = open_invite(list, invite)?;
        let (rev, gen) = cur.as_ref().map_or((0, 0), |c| (c.rev, c.gen));
        follows(c.rev, rev)?;
        match cur.as_ref().map(|c| c.state) {
            Some(CustomerState::Active) => return Err(VoidReason::CustomerActive),
            Some(CustomerState::Blocked) => return Err(VoidReason::CustomerBlocked),
            Some(CustomerState::Ended) | None => {}
        }
        let fits = c.bot == i.bot && c.state == CustomerState::Active && c.limits == i.limits;
        if !fits || gen.checked_add(1) != Some(c.gen) {
            return Err(VoidReason::CustomerChange);
        }
        return room(list, 1);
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
    // else a part would speak for somebody whose record another vote holds
    let known: BTreeSet<&str> =
        list.iter().filter(|(_, p)| text(p, "op") == "customer_set").map(|(_, p)| text(p, "customer")).collect();
    if a.customers.iter().any(|c| known.contains(c.customer.as_str())) {
        return Err(VoidReason::CustomerKnown);
    }
    room(list, a.customers.len())
}

fn admit_reply(list: &List, r: &Reply) -> Result<(), VoidReason> {
    let (_, c) = customer_of(list, &r.customer).ok_or(VoidReason::UnknownCustomer)?;
    if r.gen > c.gen {
        return Err(VoidReason::GenerationAhead);
    }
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
            let code = |p: &Value| matches!(text(p, "op"), "invite_set" | "invite_closed") && text(p, "code") == i.code;
            if invite_fate(list, &i.invite) != InviteFate::Unknown || list.iter().any(|(_, p)| code(p)) {
                return Err(VoidReason::InviteKnown);
            }
            if open.len() >= INVITES_MAX { Err(VoidReason::TooManyInvites) } else { Ok(()) }
        }
        ConsulateOp::InviteEnd(i) => open_invite(list, &i.invite).map(|_| ()),
        ConsulateOp::CustomerSet(c) => admit_customer(list, c),
        ConsulateOp::ImportSet(i) => {
            live_bot(list, &i.bot)?;
            let known = |p: &Value| text(p, "op") == "import_set" && text(p, "import") == i.import;
            if list.iter().any(|(_, p)| known(p)) { Err(VoidReason::ImportKnown) } else { Ok(()) }
        }
        ConsulateOp::ImportAdmit(a) => admit_part(list, a),
        ConsulateOp::Reply(r) => admit_reply(list, r),
        _ => Ok(()),
    }
}

/// Takes an admitted bot operation into the group.
pub(super) fn take(list: &mut Vec<(u64, Value)>, id: u64, op: &ConsulateOp, payload: &Value) {
    let is = |p: &Value, op: &str, field: &str, v: &str| text(p, "op") == op && text(p, field) == v;
    let closed = |i: InviteSet, customer: Option<&String>| {
        let InviteSet { invite, bot, code, .. } = i;
        (id, Kept::InviteClosed(InviteClosed { invite, bot, code, customer: customer.cloned() }).entry())
    };
    match op {
        ConsulateOp::BotSet(b) => {
            let ended = b.state == BotState::Ended;
            let open: Vec<_> = open_invites(list).into_iter().filter(|i| ended && i.bot == b.bot).collect();
            let theirs = |p: &Value| {
                matches!(text(p, "op"), "invite_set" | "customer_set" | "import_set" | "import_part" | "machine_left") && text(p, "bot") == b.bot
            };
            let left = bot_of(list, &b.bot).filter(|_| !ended).and_then(|cur| leaves(&cur, b));
            list.retain(|(_, p)| !(is(p, "bot_set", "bot", &b.bot) || (ended && theirs(p))));
            list.extend(left.map(|m| (id, Kept::MachineLeft(m).entry())));
            list.push((id, payload.clone()));
            list.extend(open.into_iter().map(|i| closed(i, None)));
            keep_newest(list, BOTS_ENDED_KEPT, |p| is_ended(p, "bot_set"));
        }
        ConsulateOp::InviteEnd(e) => {
            let open = open_invites(list).into_iter().find(|i| i.invite == e.invite);
            list.retain(|(_, p)| !is(p, "invite_set", "invite", &e.invite));
            list.extend(open.map(|i| closed(i, None)));
        }
        ConsulateOp::CustomerSet(c) => {
            let by = open_invites(list).into_iter().find(|i| Some(&i.invite) == c.invite.as_ref());
            let invite = c.invite.as_deref().unwrap_or_default();
            list.retain(|(_, p)| !is(p, "customer_set", "customer", &c.customer) && !is(p, "invite_set", "invite", invite));
            list.push((id, payload.clone()));
            list.extend(by.map(|i| closed(i, Some(&c.customer))));
            keep_newest(list, CUSTOMERS_ENDED_KEPT, |p| is_ended(p, "customer_set"));
        }
        ConsulateOp::ImportSet(i) => {
            list.retain(|(_, p)| !(is(p, "import_set", "bot", &i.bot) || is(p, "import_part", "bot", &i.bot)));
            list.push((id, payload.clone()));
        }
        ConsulateOp::ImportAdmit(a) => {
            // one record each, so nobody comes back from a part later
            list.extend(a.customers.iter().map(|c| (id, entry_of(&ConsulateOp::CustomerSet(c.record(&a.bot))))));
            let part = ImportPart { import: a.import.clone(), bot: a.bot.clone(), part: a.part };
            list.push((id, Kept::ImportPart(part).entry()));
            if open_import(list, &a.bot).is_some_and(|(set, parts)| parts.len() == set.parts()) {
                list.retain(|(_, p)| !(is(p, "import_set", "import", &a.import) || is(p, "import_part", "import", &a.import)));
            }
        }
        _ => list.push((id, payload.clone())),
    }
    match op {
        ConsulateOp::Reply(_) => keep_newest(list, REPLIES_KEPT, |p| text(p, "op") == "reply"),
        _ => keep_newest(list, INVITES_CLOSED_KEPT, |p| text(p, "op") == "invite_closed"),
    }
}

// --- a served cut ---------------------------------------------------------------

fn need(ok: bool, why: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why.to_string()) }
}

/// Whether a fold can have made the bot entries of a group whose entries all
/// passed [`super::check`] or [`check_kept`].
pub(super) fn check_group(list: &[(u64, Value)]) -> Result<(), String> {
    if !list.iter().any(|(_, p)| is_bot_op(p) || is_kept(p)) {
        return Ok(());
    }
    let transient = |p: &Value| matches!(text(p, "op"), "invite_end" | "import_admit");
    need(!list.iter().any(|(_, p)| transient(p)), "an entry no group keeps")?;
    let all_bots = bots(list);
    distinct("bot", all_bots.iter().map(|b| &b.bot))?;
    let live: BTreeMap<&str, &BotSet> =
        all_bots.iter().filter(|b| b.state != BotState::Ended).map(|b| (b.bot.as_str(), b)).collect();
    need(live.len() <= BOTS_MAX, "bot: too many")?;
    need(all_bots.len() - live.len() <= BOTS_ENDED_KEPT, "bot: too many ended")?;
    let accounts: BTreeSet<_> = live.values().map(|b| (&b.provider, &b.account)).collect();
    need(accounts.len() == live.len(), "bot: an account twice")?;
    for b in &all_bots {
        let changes = usize::try_from(b.rev - 1).unwrap_or(usize::MAX);
        need(b.past.len() <= changes && (b.state != BotState::Ended || changes > 0), "bot: rev too low")?;
        let known = |m: &Machine| key_of(list, &m.key).is_some() || is_revoked(list, &m.key);
        need(b.machine.as_ref().map_or(true, known), "bot: key never set")?;
        let left = left_by(list, &b.bot);
        if b.state == BotState::Ended {
            need(left.is_empty(), "machine: of an ended bot")?;
            continue;
        }
        need(left.len() <= changes && left.len() < MACHINES_MAX, "machine: too many left")?;
        let mut had: Vec<&String> = Vec::new();
        for m in left.iter().rev() {
            if !had.contains(&&m.pk) && b.machine.as_ref().map_or(true, |now| now.pk != m.pk) {
                had.push(&m.pk);
            }
        }
        need(had.into_iter().eq(&b.past), "machine: not the ones of the bot")?;
        let mut of_key: BTreeMap<&str, &str> = BTreeMap::new();
        let all = left.iter().map(|m| (&m.key, &m.pk)).chain(b.machine.iter().map(|m| (&m.key, &m.pk)));
        for (key, pk) in all {
            need(*of_key.entry(key).or_insert(pk) == pk, "machine: two with one key")?;
        }
    }
    let of_live = |bot: &str| need(live.contains_key(bot), "an entry of no bot");
    machines_left(list).iter().try_for_each(|(_, _, m)| of_live(&m.bot))?;

    let all = customers(list);
    let sets: Vec<&CustomerSet> = all.values().map(|(_, c)| c).collect();
    need(sets.len() == list.iter().filter(|(_, p)| text(p, "op") == "customer_set").count(), "customer: one twice")?;
    for c in &sets {
        of_live(&c.bot)?;
        need(c.reachable(), "customer: rev too low")?;
    }
    room(list, 0).map_err(|e| e.to_string())?;
    let ended = sets.iter().filter(|c| c.state == CustomerState::Ended).count();
    need(ended <= CUSTOMERS_ENDED_KEPT, "customer: too many ended")?;

    let open = open_invites(list);
    need(open.len() <= INVITES_MAX, "invite: too many")?;
    open.iter().try_for_each(|i| of_live(&i.bot))?;
    let closed = closed_invites(list);
    need(closed.len() <= INVITES_CLOSED_KEPT, "invite: too many closed")?;
    distinct("invite", open.iter().map(|i| &i.invite).chain(closed.iter().map(|i| &i.invite)))?;
    distinct("invite code", open.iter().map(|i| &i.code).chain(closed.iter().map(|i| &i.code)))?;
    distinct("invite", open.iter().map(|i| &i.invite).chain(sets.iter().filter_map(|c| c.invite.as_ref())))?;
    for i in &closed {
        let by = sets.iter().find(|c| c.invite.as_ref() == Some(&i.invite));
        need(by.map_or(true, |c| i.customer.as_ref() == Some(&c.customer) && i.bot == c.bot), "invite: used by another")?;
    }

    let imports = imports(list);
    distinct("import", imports.iter().map(|i| &i.import))?;
    distinct("import bot", imports.iter().map(|i| &i.bot))?;
    for i in &imports {
        of_live(&i.bot)?;
        need(parts_of(list, &i.import).len() < i.parts(), "import: complete and still open")?;
    }
    let mut parts = BTreeSet::new();
    for (_, p) in list.iter().filter(|(_, p)| text(p, "op") == "import_part") {
        let Ok(Kept::ImportPart(p)) = Kept::deserialize(p) else { continue };
        let of = imports.iter().find(|i| i.import == p.import && i.bot == p.bot);
        let fits = of.is_some_and(|i| usize::try_from(p.part).is_ok_and(|n| n < i.parts()));
        need(fits, "import: a part of no open one")?;
        need(parts.insert((p.import, p.part)), "import: a part twice")?;
    }

    let replies = replies(list);
    need(replies.len() <= REPLIES_KEPT, "reply: too many")?;
    distinct("reply", replies.iter().map(|(_, r)| &r.version))?;
    distinct("event", replies.iter().flat_map(|(_, r)| r.closes.iter().map(|c| &c.event)))?;
    // A customer goes only with their bot, which leaves an ended one behind,
    // or past the newest ended ones. Of those each stays ended or came back,
    // so their number tells.
    let returned = sets.iter().filter(|c| c.state != CustomerState::Ended && c.gen > 1).count();
    let forgot = live.len() < all_bots.len() || ended + returned >= CUSTOMERS_ENDED_KEPT;
    for (_, r) in &replies {
        need(r.closes.iter().all(|c| decision_of(list, &c.event).is_none()), "event: closed twice")?;
        match all.get(&r.customer) {
            _ if forgot => {}
            Some((_, c)) => {
                need(r.gen <= c.gen, "reply: a generation to come")?;
                need(r.gen > 1 || c.can_have_begun_active(), "reply: a generation never active")?;
            }
            None => need(false, "reply: to nobody")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
