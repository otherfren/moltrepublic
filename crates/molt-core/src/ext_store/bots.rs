// SPDX-License-Identifier: GPL-3.0-or-later

//! What the store holds of bots and their customers
//! (`docs/17_bots_and_customers.md`), a book of its own: a bot that floods
//! takes no room from the API clients, and no list of requests has to know
//! these records. What a machine key signs is in [`crate::consulate::bridge`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    content_digest, gen_ok, hex_ok, parts_ok, put_all, put_parts, put_u64, seat_ok, sha256_hex, tagged, ExtFile, ExtText,
    Intake, Mark, MemberSecret, RECORD_MAX,
};
use crate::consulate::bots::{Closes, CLOSES_MAX};
use crate::consulate::bridge::{context_commitment, Contact, Event, Redemption, Report, Step};
use crate::{put_bytes, MemberId};

/// The longest a hold lasts, seconds.
pub const HOLD_MAX_SECS: u64 = 3 * 86_400;
/// How long a redemption is kept, seconds.
pub const REDEMPTION_SECS: u64 = 30 * 86_400;
/// The longest piece of a list, bytes; its JSON may double in a record.
pub const LIST_PART_BYTES: usize = 65_536;
/// Pieces of one list.
pub const LIST_PARTS_MAX: u32 = 32;
/// The longest description of a customer, bytes.
pub const NOTE_MAX: usize = 4_096;

/// What a machine key can sign.
pub trait Said {
    /// The bot it speaks for.
    fn bot(&self) -> &str;
    /// The bytes under the signature.
    fn bytes(&self, rid: &str) -> Vec<u8>;
}

macro_rules! said {
    ($($t:ty),*) => {$(
        impl Said for $t {
            fn bot(&self) -> &str {
                &self.bot
            }
            fn bytes(&self, rid: &str) -> Vec<u8> {
                self.signed_bytes(rid)
            }
        }
    )*};
}
said!(Contact, Event, Redemption, Report);

/// Something a bridge said, with the machine key that signed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByMachine<T> {
    /// What it said.
    pub said: T,
    /// Its public key, 64 hex.
    pub pk: String,
    /// The signature over [`Said::bytes`].
    pub sig: String,
}

/// A message or an edit with the digest that tells it from another content
/// under its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventRecord {
    /// [`Event::digest`].
    pub digest: String,
    /// The event.
    pub event: ByMachine<Event>,
}

/// A bot's context secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotSecret {
    /// The bot, 16 hex.
    pub bot: String,
    /// 32 random bytes, 64 hex.
    pub secret: MemberSecret,
    /// The seat that put it in.
    pub by: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// What a member wrote about a customer; an empty text takes it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    /// The customer, 16 hex.
    pub customer: String,
    /// The description.
    pub text: ExtText,
    /// The writing seat.
    pub by: MemberId,
    /// Its clock, unix seconds; its newest counts.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// One member stops a customer for a while; one per member and `rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    /// The customer, 16 hex.
    pub customer: String,
    /// The record it stands on; the next one ends it.
    pub rev: u32,
    /// Its begin, unix seconds.
    pub from: u64,
    /// Its end, unix seconds.
    pub until: u64,
    /// Taken back, for good.
    pub off: bool,
    /// The member.
    pub by: MemberId,
    /// The seat's signature.
    pub sig: String,
}

/// The text of a reply put to the vote; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyText {
    /// The version id, 64 hex.
    pub version: String,
    /// The bot, 16 hex.
    pub bot: String,
    /// The customer, 16 hex.
    pub customer: String,
    /// Their generation.
    pub gen: u32,
    /// The events it closes, as the vote on it names them: the link to them
    /// lasts as long as this record, whatever becomes of the block.
    pub closes: Vec<Closes>,
    /// The mode rev it was written under.
    pub epoch: u32,
    /// 32 random bytes, 64 hex.
    pub salt: String,
    /// The text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The files.
    pub files: Vec<ExtFile>,
    /// The writing seat.
    pub by: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// Of each seat the list of choices the writer knew, [`Memory::list`]: a
    /// seat whose list is another one may have forgotten what it named.
    pub lists: BTreeMap<MemberId, String>,
    /// The seat's signature.
    pub sig: String,
}

/// Which list of its choices a seat has now. One is drawn at random with each
/// new list, so nothing written before can name it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    /// The seat.
    pub by: MemberId,
    /// 16 random bytes, 32 hex.
    pub list: String,
    /// The highest counts; a new list goes above those the seat hears of.
    pub n: u64,
    /// The seat's signature.
    pub sig: String,
}

/// A piece of the list of customers a member takes over from a bridge: the
/// export as JSON, cut, as one record holds no 1,024 names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListPart {
    /// The bot, 16 hex.
    pub bot: String,
    /// The list's digest, 64 hex.
    pub digest: String,
    /// Which piece, from 0.
    pub part: u32,
    /// How many there are.
    pub parts: u32,
    /// The piece.
    pub json: ExtText,
    /// The seat that put it in.
    pub by: MemberId,
    /// The seat's signature.
    pub sig: String,
}

/// Any record of the bots' book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotRecord {
    /// A bot's context secret.
    Secret(BotSecret),
    /// What the messenger tells about a customer.
    Contact(ByMachine<Contact>),
    /// What a member wrote about them.
    Note(Note),
    /// A member's stop.
    Hold(Hold),
    /// A code somebody sent to the bot.
    Redemption(ByMachine<Redemption>),
    /// A message or an edit.
    Event(EventRecord),
    /// Through which seat it came in.
    Intake(Intake),
    /// The text of a reply.
    Reply(ReplyText),
    /// One step of its delivery.
    Report(ByMachine<Report>),
    /// A seat's own state of an event or a reply.
    Mark(Mark),
    /// A piece of a list of customers to take over.
    List(ListPart),
    /// Which list of its choices a seat has.
    Memory(Memory),
}

fn root(tag: &str, fields: &[&str]) -> String {
    let mut out = tagged(tag);
    put_all(&mut out, fields);
    sha256_hex(&out)
}

/// Where a bot's secret lies.
#[must_use]
pub fn bot_root(bot: &str) -> String {
    root("molt-ext-bot-v1", &[bot])
}

/// Where what is known of a customer lies.
#[must_use]
pub fn customer_root(customer: &str) -> String {
    root("molt-ext-customer-v1", &[customer])
}

/// Where a redemption lies.
#[must_use]
pub fn redemption_root(bot: &str, op: &str) -> String {
    root("molt-ext-redemption-v1", &[bot, op])
}

/// Where a list of customers to take over lies.
#[must_use]
pub fn list_root(bot: &str, digest: &str) -> String {
    root("molt-ext-customer-list-v1", &[bot, digest])
}

/// Where it lies which list of choices a seat has.
#[must_use]
pub fn memory_root(seat: &str) -> String {
    root("molt-ext-memory-v1", &[seat])
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

impl BotSecret {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-bot-secret-v1");
        put_all(&mut out, &[rid, &self.bot, &self.secret.0, &self.by]);
        put_u64(&mut out, self.at);
        out
    }

    /// What the bot's record says of this secret; `None`: it is no hex.
    #[must_use]
    pub fn commitment(&self) -> Option<String> {
        self.raw().map(|s| context_commitment(&s))
    }

    /// The secret itself.
    #[must_use]
    pub fn raw(&self) -> Option<zeroize::Zeroizing<[u8; 32]>> {
        let mut raw = zeroize::Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(&self.secret.0, raw.as_mut_slice()).ok()?;
        Some(raw)
    }
}

impl ListPart {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-customer-list-part-v1");
        put_all(&mut out, &[rid, &self.bot, &self.digest]);
        put_u32(&mut out, self.part);
        put_u32(&mut out, self.parts);
        put_all(&mut out, &[&self.json.0, &self.by]);
        out
    }

    fn check(&self) -> Result<(), String> {
        hex_ok("bot", &self.bot, 16)?;
        hex_ok("digest", &self.digest, 64)?;
        if !(1..=LIST_PARTS_MAX).contains(&self.parts) || self.part >= self.parts {
            return Err(format!("parts: 1 to {LIST_PARTS_MAX}"));
        }
        if !(1..=LIST_PART_BYTES).contains(&self.json.0.len()) {
            return Err(format!("json: 1 to {LIST_PART_BYTES} bytes"));
        }
        seat_ok("by", &self.by, &self.sig)
    }
}

impl Memory {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-seat-memory-v1");
        put_all(&mut out, &[rid, &self.by, &self.list]);
        put_u64(&mut out, self.n);
        out
    }
}

impl Note {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-note-v1");
        put_all(&mut out, &[rid, &self.customer, &self.text.0, &self.by]);
        put_u64(&mut out, self.at);
        out
    }
}

impl Hold {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-hold-v1");
        put_all(&mut out, &[rid, &self.customer]);
        put_u32(&mut out, self.rev);
        put_u64(&mut out, self.from);
        put_u64(&mut out, self.until);
        out.push(u8::from(self.off));
        put_bytes(&mut out, self.by.as_bytes());
        out
    }

    /// Whether it stops the customer now, whose record is at `rev`.
    #[must_use]
    pub fn stops(&self, rev: u32, now: u64) -> bool {
        self.rev == rev && !self.off && (self.from..self.until).contains(&now)
    }

    /// Whether it wins over `other` of the same member and `rev`: the end
    /// they gave, else the earliest, so that a second one adds no time.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |h: &Self| (!h.off, h.from, h.until, h.sig.clone());
        rank(self) < rank(other)
    }
}

/// Until when a customer whose record is at `rev` is stopped; `None`: they
/// are not.
#[must_use]
pub fn held_until<'a>(holds: impl Iterator<Item = &'a Hold>, rev: u32, now: u64) -> Option<u64> {
    holds.filter(|h| h.stops(rev, now)).map(|h| h.until).max()
}

fn put_closes(out: &mut Vec<u8>, closes: &[Closes]) {
    put_u32(out, u32::try_from(closes.len()).unwrap_or(u32::MAX));
    closes.iter().for_each(|c| put_all(out, &[&c.event, &c.digest]));
}

fn check_closes(closes: &[Closes]) -> Result<(), String> {
    if closes.len() > CLOSES_MAX {
        return Err(format!("closes: at most {CLOSES_MAX}"));
    }
    for c in closes {
        hex_ok("closes", &c.event, 64)?;
        hex_ok("closes", &c.digest, 64)?;
    }
    if closes.iter().map(|c| &c.event).collect::<BTreeSet<_>>().len() != closes.len() {
        return Err("closes: one twice".to_string());
    }
    Ok(())
}

impl ReplyText {
    /// The version id its fields give.
    #[must_use]
    pub fn derived_version(&self, rid: &str) -> String {
        let mut out = tagged("molt-ext-reply-v2");
        put_all(&mut out, &[rid, &self.bot, &self.customer]);
        put_u32(&mut out, self.gen);
        put_closes(&mut out, &self.closes);
        put_u32(&mut out, self.epoch);
        put_all(&mut out, &[&self.salt, &content_digest(self.text.as_ref(), None, &self.files)]);
        // seats go by both: one version, one time, the same lists
        put_u64(&mut out, self.at);
        put_u32(&mut out, u32::try_from(self.lists.len()).unwrap_or(u32::MAX));
        self.lists.iter().for_each(|(seat, list)| put_all(&mut out, &[seat, list]));
        sha256_hex(&out)
    }

    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-reply-text-v1");
        put_all(&mut out, &[rid, &self.version, &self.bot, &self.customer]);
        put_u32(&mut out, self.gen);
        put_closes(&mut out, &self.closes);
        put_u32(&mut out, self.epoch);
        put_bytes(&mut out, self.salt.as_bytes());
        put_parts(&mut out, self.text.as_ref(), None, &self.files);
        put_bytes(&mut out, self.by.as_bytes());
        put_u64(&mut out, self.at);
        out
    }

    /// Whether it wins over `other` of the same seat; see [`Intake::beats`].
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |m: &Self| (m.epoch, m.at, m.sig.clone());
        rank(self) < rank(other)
    }
}

impl<T: Said> ByMachine<T> {
    fn check(&self) -> Result<(), String> {
        hex_ok("bot", self.said.bot(), 16)?;
        hex_ok("pk", &self.pk, 64)?;
        hex_ok("sig", &self.sig, 128)
    }
}

impl BotRecord {
    /// The one byte form a record is stored, sent and hashed in.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a record is plain JSON")
    }

    /// Reads [`Self::to_bytes`] and nothing else.
    ///
    /// # Errors
    /// Too long, not a record, or another spelling of one.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > RECORD_MAX {
            return Err(format!("record: at most {RECORD_MAX} bytes"));
        }
        let r: Self = serde_json::from_slice(bytes).map_err(|_| "not a record".to_string())?;
        if r.to_bytes() != bytes {
            return Err("record: not canonical".to_string());
        }
        Ok(r)
    }

    /// What it belongs to: an event, a reply, a customer, a bot or a
    /// redemption, 64 hex.
    #[must_use]
    pub fn root(&self) -> String {
        match self {
            Self::Secret(s) => bot_root(&s.bot),
            Self::Contact(c) => customer_root(&c.said.customer),
            Self::Note(n) => customer_root(&n.customer),
            Self::Hold(h) => customer_root(&h.customer),
            Self::Redemption(r) => redemption_root(&r.said.bot, &r.said.op),
            Self::Event(e) => e.event.said.id(),
            Self::Intake(i) => i.request.clone(),
            Self::Reply(r) => r.version.clone(),
            Self::Report(r) => r.said.action.clone(),
            Self::Mark(m) => m.request.clone(),
            Self::List(l) => list_root(&l.bot, &l.digest),
            Self::Memory(m) => memory_root(&m.by),
        }
    }

    /// The shape, the sizes and the ids, but for what depends on the bot's
    /// messenger. Signatures are the caller's.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self, rid: &str) -> Result<(), String> {
        match self {
            Self::Secret(s) => {
                hex_ok("bot", &s.bot, 16)?;
                hex_ok("secret", &s.secret.0, 64)?;
                seat_ok("by", &s.by, &s.sig)?;
            }
            Self::Contact(c) => c.check()?,
            Self::Note(n) => {
                hex_ok("customer", &n.customer, 16)?;
                seat_ok("by", &n.by, &n.sig)?;
                if n.text.0.len() > NOTE_MAX {
                    return Err(format!("text: at most {NOTE_MAX} bytes"));
                }
            }
            Self::Hold(h) => {
                hex_ok("customer", &h.customer, 16)?;
                seat_ok("by", &h.by, &h.sig)?;
                if h.until <= h.from || h.until - h.from > HOLD_MAX_SECS {
                    return Err("until: at most three days after its begin".to_string());
                }
            }
            Self::Redemption(r) => r.check()?,
            Self::Event(e) => {
                e.event.check()?;
                if e.digest != e.event.said.digest(rid) {
                    return Err("digest: does not match the content".to_string());
                }
                if e.event.said.files.len() > super::FILES_MAX {
                    return Err("files: not supported".to_string());
                }
            }
            Self::Reply(r) => {
                hex_ok("bot", &r.bot, 16)?;
                hex_ok("customer", &r.customer, 16)?;
                gen_ok(r.gen)?;
                check_closes(&r.closes)?;
                hex_ok("salt", &r.salt, 64)?;
                seat_ok("by", &r.by, &r.sig)?;
                parts_ok(r.text.as_ref(), None, &r.files)?;
                r.lists.values().try_for_each(|l| hex_ok("lists", l, 32))?;
                if r.version != r.derived_version(rid) {
                    return Err("version: does not match the content".to_string());
                }
            }
            Self::Report(r) => {
                r.check()?;
                r.said.check()?;
            }
            Self::Intake(i) => super::ExtRecord::Intake(i.clone()).check(rid)?,
            Self::Mark(m) => super::ExtRecord::Mark(m.clone()).check(rid)?,
            Self::List(l) => l.check()?,
            Self::Memory(m) => {
                hex_ok("list", &m.list, 32)?;
                seat_ok("by", &m.by, &m.sig)?;
            }
        }
        if self.to_bytes().len() > RECORD_MAX {
            return Err(format!("record: at most {RECORD_MAX} bytes"));
        }
        Ok(())
    }

    /// Whether it replaces `other` in the same place: a total order.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Secret(a), Self::Secret(b)) => (a.at, &a.by, &a.sig) < (b.at, &b.by, &b.sig),
            (Self::Contact(a), Self::Contact(b)) => {
                let rank = |c: &ByMachine<Contact>| (c.said.at_ms, c.said.signed_bytes(""), c.pk.clone(), c.sig.clone());
                rank(a) > rank(b)
            }
            // not by the text: an index holds a cut one
            (Self::Note(a), Self::Note(b)) => (a.at, &a.sig) > (b.at, &b.sig),
            (Self::Hold(a), Self::Hold(b)) => a.beats(b),
            (Self::Redemption(a), Self::Redemption(b)) => {
                (a.said.signed_bytes(""), &a.pk, &a.sig) < (b.said.signed_bytes(""), &b.pk, &b.sig)
            }
            (Self::Event(a), Self::Event(b)) => (&a.event.pk, &a.event.sig) < (&b.event.pk, &b.event.sig),
            (Self::Intake(a), Self::Intake(b)) => a.beats(b),
            (Self::Reply(a), Self::Reply(b)) => a.beats(b),
            // a repeat after a lost answer: the first stays
            (Self::Report(a), Self::Report(b)) => (a.said.at, &a.pk, &a.sig) < (b.said.at, &b.pk, &b.sig),
            (Self::Mark(a), Self::Mark(b)) => a.beats(b),
            (Self::List(a), Self::List(b)) => a.sig < b.sig,
            (Self::Memory(a), Self::Memory(b)) => (a.n, &a.list, &a.sig) > (b.n, &b.list, &b.sig),
            _ => false,
        }
    }
}

/// What a report says without its time: two of the same are one.
#[must_use]
pub fn report_content(r: &Report) -> String {
    sha256_hex(&Report { at: 0, ..r.clone() }.signed_bytes(""))
}

/// What a mark names a report by. Of a beginning the time counts too: two
/// copies of one bridge begin at two.
#[must_use]
pub fn report_name(r: &ByMachine<Report>) -> String {
    let at = if matches!(r.said.step, Step::Begun { .. }) { r.said.at } else { 0 };
    let mut out = tagged("molt-ext-report-v1");
    put_all(&mut out, &[&r.pk]);
    put_bytes(&mut out, &Report { at, ..r.said.clone() }.signed_bytes(""));
    sha256_hex(&out)
}

/// More than half of `seats`.
#[must_use]
pub fn majority(seats: usize) -> usize {
    seats / 2 + 1
}

/// Where in its list a mark names the result of `part`; the beginning is at 0.
#[must_use]
pub fn place_of(part: u32) -> usize {
    usize::try_from(part).map_or(usize::MAX, |p| p.saturating_add(1))
}

const _: () = assert!(crate::consulate::bridge::PARTS_MAX < super::RELEASED_MAX);

/// The step's number, as a report has it, and the part it names.
#[must_use]
pub fn step_of(step: &Step) -> (u8, u32) {
    match step {
        Step::Begun { .. } => (1, 0),
        Step::Accepted { part, .. } => (2, *part),
        Step::Refused { part, .. } => (3, *part),
        Step::Uncertain { part, .. } => (4, *part),
        Step::Done => (5, 0),
        Step::Cancelled => (6, 0),
        Step::Expired => (7, 0),
        Step::CustomerLeft => (8, 0),
    }
}

/// What the messenger did with a part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PartResult {
    /// It took it, under this id.
    Accepted {
        /// The messenger's id of the message.
        reference: String,
    },
    /// It will not take it.
    Refused {
        /// Why; may be empty.
        reason: ExtText,
    },
    /// Nobody can tell.
    Uncertain {
        /// Why; may be empty.
        reason: ExtText,
    },
}

/// Where a delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Not begun.
    Waiting,
    /// Under way.
    Begun,
    /// A part, or its end, waits for a human.
    Uncertain,
    /// Every part has its result.
    Done,
    /// Stopped by the DAO.
    Cancelled,
    /// Its time was over before it began.
    Expired,
    /// The customer left the bot.
    CustomerLeft,
}

impl DeliveryState {
    /// Nothing more comes of it.
    #[must_use]
    pub fn is_ended(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Expired | Self::CustomerLeft)
    }
}

/// What all reports on a reply say together, in whatever order they came.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Delivery {
    /// The digests of its parts, once begun.
    pub parts: Option<Vec<String>>,
    /// The parts with a result. What a machine told that no longer runs the
    /// bot is a doubt where no majority names it.
    pub results: BTreeMap<u32, PartResult>,
    /// Two reports contradict each other: shown, and settled as here.
    pub contradicted: bool,
    /// The machine that began it, and when.
    pub begun: Option<(String, u64)>,
    /// Two began it, and no majority of the seats names one of them.
    pub begun_twice: bool,
    /// A majority of the seats names a beginning that is not among the
    /// reports.
    pub unseen: bool,
    /// The present machine told a result, or a majority names one.
    told: bool,
    ended: BTreeSet<u8>,
    /// The ends a machine told that no longer runs the bot, of a delivery it
    /// did not begin.
    ended_before: BTreeSet<u8>,
}

/// Puts the reports on one reply together. `accepted` wins over whatever else
/// is said of a part, and a refusal over a doubt. `named`: what a majority of
/// the seats names, by [`place_of`]. `present`: the machine that runs the bot.
/// Of another one the beginning and the results count that are named, and the
/// end where that beginning is its own.
#[must_use]
pub fn delivery<'a>(reports: impl Iterator<Item = &'a ByMachine<Report>>, named: &[Option<&str>], present: Option<&str>) -> Delivery {
    let counts = named.first().copied().flatten();
    let mut all: Vec<&ByMachine<Report>> = reports.collect();
    all.sort_by_cached_key(|r| (step_of(&r.said.step), r.said.at, report_content(&r.said), report_name(r)));
    let mut said: BTreeSet<String> = BTreeSet::new();
    let mut out = Delivery::default();
    let mut firm: BTreeSet<u32> = BTreeSet::new();
    let mut unnamed: Vec<(u32, String)> = Vec::new();
    let mut begun = false;
    for whole in all {
        let ByMachine { said: r, pk, .. } = whole;
        let mut say = |part: u32, result: PartResult, is_firm: bool| {
            let is_named = || named.get(place_of(part)).copied().flatten().is_some_and(|n| n == report_name(whole));
            if present != Some(pk) && !is_named() {
                return unnamed.push((part, report_content(r)));
            }
            out.told = true;
            // the best comes first; a doubt was settled, two results contradict
            let is_new = if is_firm { firm.insert(part) } else { true };
            // two machines may say the same
            out.contradicted |= said.insert(report_content(r)) && !is_new;
            out.results.entry(part).or_insert(result);
        };
        match &r.step {
            Step::Begun { parts } => {
                out.contradicted |= std::mem::replace(&mut begun, true);
                // without a majority it was no leave to send
                let is_own = present == Some(pk);
                out.begun_twice |= counts.is_none() && is_own && out.begun.is_some();
                if counts.map_or(is_own && out.begun.is_none(), |n| n == report_name(whole)) {
                    (out.begun, out.parts) = (Some((pk.clone(), r.at)), Some(parts.clone()));
                }
            }
            Step::Accepted { part, reference } => say(*part, PartResult::Accepted { reference: reference.clone() }, true),
            Step::Refused { part, reason } => say(*part, PartResult::Refused { reason: reason.clone() }, true),
            Step::Uncertain { part, reason } => say(*part, PartResult::Uncertain { reason: reason.clone() }, false),
            // sorted: the beginnings came before
            Step::Done | Step::Cancelled | Step::Expired | Step::CustomerLeft => {
                let by = out.begun.as_ref().filter(|_| counts.is_some()).map(|(pk, _)| pk.as_str());
                let end = step_of(&r.step).0;
                if present == Some(pk) || by == Some(pk) {
                    out.ended.insert(end);
                } else if r.step != Step::Expired && (by.is_none() || by != present) {
                    out.ended_before.insert(end);
                }
            }
        }
    }
    for (part, content) in unnamed {
        out.contradicted |= firm.contains(&part) && said.insert(content);
        out.results.entry(part).or_insert(PartResult::Uncertain { reason: ExtText(String::new()) });
    }
    out.unseen = counts.is_some() && out.begun.is_none();
    out.contradicted |= out.ended.len() > 1 || out.unseen && begun;
    if let Some(parts) = &out.parts {
        // a result of a part nobody declared settles nothing
        let all = out.results.len();
        out.results.retain(|part, _| usize::try_from(*part).is_ok_and(|p| p < parts.len()));
        out.contradicted |= out.results.len() != all;
    }
    out
}

impl Delivery {
    /// The bridge began it, or says it did something with a part.
    #[must_use]
    pub fn is_begun(&self) -> bool {
        // the report before `done` may still be on its way here
        self.parts.is_some() || self.unseen || self.told || self.ended.contains(&5)
    }

    /// A machine that no longer runs the bot told an end that settles nothing,
    /// or a result of what never began: a person looks.
    #[must_use]
    pub fn is_said_only(&self) -> bool {
        !self.is_begun() && !self.results.is_empty() || self.said_ended().is_some()
    }

    /// The end a machine told that no longer runs the bot, where nothing else
    /// settles it: a person decides.
    #[must_use]
    pub fn said_ended(&self) -> Option<DeliveryState> {
        if !self.ended.is_empty() || self.is_full() {
            return None;
        }
        let ends = [(8, DeliveryState::CustomerLeft), (6, DeliveryState::Cancelled), (5, DeliveryState::Done)];
        ends.into_iter().find(|(n, _)| self.ended_before.contains(n)).map(|(_, end)| end)
    }

    /// The parts with a result that is no doubt.
    fn firm(&self) -> usize {
        self.results.values().filter(|r| !matches!(r, PartResult::Uncertain { .. })).count()
    }

    fn is_full(&self) -> bool {
        // which parts there are nobody can tell where two were declared
        !self.begun_twice && self.parts.as_ref().is_some_and(|p| p.len() == self.firm())
    }

    /// Where it stands for a reply that may be begun up to `until`. A reported
    /// end is one, also over a part in doubt; that part still shows its doubt.
    #[must_use]
    pub fn state(&self, until: u64, now: u64) -> DeliveryState {
        if self.is_full() {
            return DeliveryState::Done;
        }
        // what the messenger took in part never expired
        let took = self.results.values().any(|r| matches!(r, PartResult::Accepted { .. }));
        let expired = if took { DeliveryState::Cancelled } else { DeliveryState::Expired };
        let ends = [
            (8, DeliveryState::CustomerLeft),
            (6, DeliveryState::Cancelled),
            (7, expired),
            (5, DeliveryState::Done),
        ];
        if let Some((_, end)) = ends.into_iter().find(|(n, _)| self.ended.contains(n)) {
            return end;
        }
        let in_doubt = self.is_said_only();
        match self.is_begun() {
            true if in_doubt || self.begun_twice || self.firm() < self.results.len() => DeliveryState::Uncertain,
            true => DeliveryState::Begun,
            false if now >= until => DeliveryState::Expired,
            false if in_doubt => DeliveryState::Uncertain,
            false => DeliveryState::Waiting,
        }
    }
}

/// The reply of a customer that may go out next: theirs in the order of their
/// blocks, and one in doubt holds the later ones.
#[must_use]
pub fn next_out<T>(in_order: impl IntoIterator<Item = (T, DeliveryState)>) -> Option<T> {
    let (next, state) = in_order.into_iter().find(|(_, s)| !s.is_ended())?;
    (state != DeliveryState::Uncertain).then_some(next)
}

/// Sorts events as the messenger has them: by its time, then by the numbers
/// of its ids.
#[must_use]
pub fn event_order(e: &Event) -> (u64, Vec<u64>, &str) {
    (e.at, e.provider_event.split(':').filter_map(|n| n.parse().ok()).collect(), &e.provider_event)
}

/// Which content of an event counts: the one the chain names, else the only
/// one; `None`: two contradict each other, or the named one is not here.
#[must_use]
pub fn content_that_counts<'a>(digests: &[&'a str], named: Option<&str>) -> Option<&'a str> {
    match named {
        Some(n) => digests.iter().find(|d| **d == n).copied(),
        None => if let [one] = digests { Some(one) } else { None },
    }
}

#[cfg(test)]
mod tests;
