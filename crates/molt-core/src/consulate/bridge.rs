// SPDX-License-Identifier: GPL-3.0-or-later

//! What a bridge and a DAO derive alike, and what a machine key signs
//! (`docs_archive/consulate/bots_and_customers.md`). Shared vectors:
//! `crates/molt-core/tests/bridge_vectors_v1.json`.
//!
//! ```text
//! context id   = HMAC-SHA-256(context secret, L(provider) L(account) L(context))
//! commitment   = SHA-256(L("molt-bridge-context-secret-v1") L(context secret))
//! customer id  = first 16 hex of SHA-256(L("molt-bridge-customer-v1") L(bot) L(context id))
//! event id     = SHA-256(L("molt-bridge-event-id-v1") L(bot) L(context id) L(le32 gen) L(provider event))
//! event digest = SHA-256(what the machine key signs on the event)
//! code hash    = SHA-256(code)
//!
//! redemption = L("molt-bridge-redemption-v1") L(rid) L(bot) L(op) L(invite) L(code) L(context) L(le32 gen)
//! contact    = L("molt-bridge-contact-v1") L(rid) L(bot) L(customer) L(context) L(le64 at_ms) L(reachable)
//!              L(name) L(username or "")
//!              and only where the messenger says one: L("home") L(home)
//! event      = L("molt-bridge-event-v1") L(rid) L(bot) L(customer) L(context id) L(le32 gen) L(provider event)
//!              L(le64 at) L(edits or "") L(target) L(names or "") L(text or "") L(omitted or "")
//!              L(le32 files) files * (L(name) L(mime) L(le64 size) L(sha256))
//!              and only where it says why: L("omitted_why") L(omitted_why)
//! report     = L("molt-bridge-report-v1") L(rid) L(bot) L(action) L(le64 at) L(step) body
//!     body of 1 begun      = L(le32 parts) parts * L(digest)
//!     body of 2 accepted   = L(le32 part) L(reference)
//!     body of 3 refused    = L(le32 part) L(reason)
//!     body of 4 uncertain  = L(le32 part) L(reason)
//!     5 done, 6 cancelled, 7 expired, 8 customer_left: no body
//! whole part = SHA-256(L("molt-bridge-whole-part-v1") L(text or "") L(le32 files) files * L(sha256))
//! ```
//!
//! `L(x)` is `le32(len) ‖ x`, numbers included. Ids, hashes, keys and the
//! code enter as their lowercase hex text; only the context secret and the
//! code under its hash are raw bytes. `context` is the messenger's chat id
//! as text. `reachable`, `target` and `step` are one byte: 0 or 1; 0 none,
//! 1 an event, 2 a message of the bot; the numbers above. `names` is the
//! event id, or the reference as the `accepted` report has it. Parts count
//! from 0.
//!
//! An event holds only what the messenger says, so every machine builds the
//! same bytes. A target nobody here knows is accepted and shown as unknown.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{hex_field, KeyText};
use crate::ext_store::{put_all, sha256_hex, tagged, ExtFile, ExtText};
use crate::put_bytes;

/// The longest context, provider event id and provider reference, bytes.
pub const PROVIDER_ID_MAX: usize = 256;
/// The longest name of a customer, bytes.
pub const NAME_MAX: usize = 1_024;
/// The longest username, bytes: a mail address fits.
pub const USERNAME_MAX: usize = 320;
/// The longest [`Contact::home`], bytes.
pub const HOME_MAX: usize = 128;
/// The longest mail address, bytes.
const ADDRESS_MAX: usize = 254;
/// The longest text of an event, bytes.
pub const TEXT_MAX: usize = 65_536;
/// The longest reason why a part failed, and the longest name and type of a
/// file, bytes.
pub const REASON_MAX: usize = 256;
/// What an event can say of a content it leaves out; `other` for the rest.
/// [`DELETED`] stands alone.
pub const OMITTED: [&str; 26] = [
    "animation", "audio", "card", "checklist", "contact", "deleted", "dice", "document", "game", "giveaway", "giveaway_winners", "invoice",
    "live_photo", "location", "other", "paid_media", "photo", "poll", "rich_message", "sticker", "story", "venue", "video",
    "video_note", "voice", "widget",
];
/// An edit that says the customer deleted the message; what they wrote before
/// stays.
pub const DELETED: &str = "deleted";
/// Why the bridge left it out: over a limit, not at the messenger any more,
/// not taken by the messenger or the DAO.
pub const OMITTED_WHY: [&str; 3] = ["too_large", "gone", "refused"];
/// The most files of an event.
pub const FILES_MAX: usize = 8;
/// The most parts of a reply: a seat's mark names the beginning and each
/// part's result, 64 ids in all.
pub const PARTS_MAX: usize = 63;

pub(super) fn put_u32(out: &mut Vec<u8>, v: u32) {
    put_bytes(out, &v.to_le_bytes());
}

pub(super) fn put_u64(out: &mut Vec<u8>, v: u64) {
    put_bytes(out, &v.to_le_bytes());
}

pub(super) fn put_len(out: &mut Vec<u8>, n: usize) {
    put_u32(out, u32::try_from(n).expect("ambiguous signed bytes are never written"));
}

/// The context id: the chat of an account, unknown without the secret.
#[must_use]
pub fn context_id(secret: &[u8; 32], provider: &str, account: &str, context: &str) -> String {
    let mut over = Vec::new();
    put_all(&mut over, &[provider, account, context]);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("any key length");
    mac.update(&over);
    hex::encode(mac.finalize().into_bytes())
}

/// What a bot's record says of its context secret.
#[must_use]
pub fn context_commitment(secret: &[u8; 32]) -> String {
    let mut out = tagged("molt-bridge-context-secret-v1");
    put_bytes(&mut out, secret);
    sha256_hex(&out)
}

/// The customer a chat is, for good.
#[must_use]
pub fn customer_id(bot: &str, context_id: &str) -> String {
    let mut out = tagged("molt-bridge-customer-v1");
    put_all(&mut out, &[bot, context_id]);
    let mut id = sha256_hex(&out);
    id.truncate(16);
    id
}

/// An event's id, the same at every door and from every machine.
#[must_use]
pub fn event_id(bot: &str, context_id: &str, gen: u32, provider_event: &str) -> String {
    let mut out = tagged("molt-bridge-event-id-v1");
    put_all(&mut out, &[bot, context_id]);
    put_u32(&mut out, gen);
    put_bytes(&mut out, provider_event.as_bytes());
    sha256_hex(&out)
}

/// What an invitation's record says of its code.
#[must_use]
pub fn code_hash(code: &[u8; 32]) -> String {
    hex::encode(Sha256::digest(code))
}

/// The digest of a part that is a whole reply, for a messenger that sends text
/// and files as one message.
#[must_use]
pub fn whole_part(text: Option<&str>, files: &[&str]) -> String {
    let mut out = tagged("molt-bridge-whole-part-v1");
    put_bytes(&mut out, text.unwrap_or("").as_bytes());
    put_len(&mut out, files.len());
    put_all(&mut out, files);
    sha256_hex(&out)
}

/// A code somebody sent to the bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redemption {
    /// The bot, 16 hex.
    pub bot: String,
    /// The operation id, 64 hex: a repeat carries the same.
    pub op: String,
    /// The invitation, 16 hex.
    pub invite: String,
    /// The code, 64 hex.
    pub code: KeyText,
    /// The chat id as text.
    pub context: ExtText,
    /// The generation it asks for: 1 for a chat the DAO does not know, else
    /// one more than the last. It lets nobody in for another.
    pub gen: u32,
}

/// What the messenger tells about a customer; the newest `at_ms` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    /// The bot, 16 hex.
    pub bot: String,
    /// The customer, 16 hex.
    pub customer: String,
    /// The chat id as text.
    pub context: ExtText,
    /// The bridge's clock, unix milliseconds; rises with every change.
    pub at_ms: u64,
    /// Whether the bot can still write to them.
    pub reachable: bool,
    /// First and last name; may be empty.
    pub name: ExtText,
    /// Without `@` in front; a mail address or a sign-in name too.
    pub username: Option<ExtText>,
    /// The organisation they belong to, as the messenger proves it. Teams: the
    /// tenant id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ExtText>,
}

/// What a customer answered to, as the messenger says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// A message of their own.
    Event {
        /// The event id of its first version.
        event: String,
    },
    /// A message of the bot.
    Message {
        /// The messenger's id of it, as in [`Step::Accepted`].
        reference: String,
    },
}

/// A message or an edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// The bot, 16 hex.
    pub bot: String,
    /// The customer, 16 hex.
    pub customer: String,
    /// The context id, 64 hex.
    pub context_id: String,
    /// The customer's generation.
    pub gen: u32,
    /// The messenger's id of it. Telegram: `m:<message id>`,
    /// `e:<message id>:<edit date>:<update id>`. Teams: `m:<message id>`,
    /// `e:<message id>:<time of the edit, ms>`. Email: `m:<64 hex>`, a hash of
    /// the mail.
    pub provider_event: String,
    /// The messenger's time of it, unix seconds; never the bridge's own.
    pub at: u64,
    /// The event id of the message it edits, in this generation.
    pub edits: Option<String>,
    /// What it answers to.
    pub reply_to: Option<Target>,
    /// The text.
    pub text: Option<ExtText>,
    /// What the bridge could not take along, of [`OMITTED`].
    pub omitted: Option<String>,
    /// Why, of [`OMITTED_WHY`]; the bridge's word, only beside `omitted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_why: Option<String>,
    /// The files.
    pub files: Vec<ExtFile>,
}

/// One step of a delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// The parts are cut; fixed for good.
    Begun {
        /// SHA-256 of each part: of the text's UTF-8 bytes, or of the file's. A
        /// messenger that sends a reply as one message names one part for all
        /// of it, files included: [`whole_part`].
        parts: Vec<String>,
    },
    /// The messenger took a part.
    Accepted {
        /// Which, from 0.
        part: u32,
        /// The messenger's id of the message.
        reference: String,
    },
    /// It will not take it.
    Refused {
        /// Which, from 0.
        part: u32,
        /// Why; may be empty.
        reason: ExtText,
    },
    /// Nobody can tell.
    Uncertain {
        /// Which, from 0.
        part: u32,
        /// Why; may be empty.
        reason: ExtText,
    },
    /// Every part has a result.
    Done,
    /// Stopped by the DAO.
    Cancelled,
    /// Its time was over.
    Expired,
    /// The customer left the bot.
    CustomerLeft,
}

/// A bridge's report on a reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// The bot, 16 hex.
    pub bot: String,
    /// The reply's version id, 64 hex.
    pub action: String,
    /// The bridge's clock, unix seconds; a repeat carries the same.
    pub at: u64,
    /// What happened.
    pub step: Step,
}

fn long(name: &str, v: &str, min: usize, max: usize) -> Result<(), String> {
    if (min..=max).contains(&v.len()) {
        return Ok(());
    }
    Err(format!("{name}: {min} to {max} bytes"))
}

/// An id the messenger made: printable ASCII without blanks.
pub(super) fn provider_id(name: &str, v: &str) -> Result<(), String> {
    long(name, v, 1, PROVIDER_ID_MAX)?;
    if v.bytes().all(|b| b.is_ascii_graphic()) {
        return Ok(());
    }
    Err(format!("{name}: printable ASCII only"))
}

/// `<GUID>/<GUID>`, lowercase.
pub(super) fn is_guid_pair(v: &str) -> bool {
    let hex = |s: &str| s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let guid = |v: &str| v.split('-').map(str::len).eq([8, 4, 4, 4, 12]) && v.split('-').all(hex);
    v.split_once('/').is_some_and(|(a, b)| guid(a) && guid(b))
}

/// A mail address in its one spelling.
pub(super) fn is_address(v: &str) -> bool {
    let plain = v.len() <= ADDRESS_MAX && v.bytes().all(|b| b.is_ascii_graphic() && !b.is_ascii_uppercase());
    plain && v.split_once('@').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
}

/// The same as a member may type it: plain letters alone, so that the card shows
/// what is meant.
#[must_use]
pub fn is_typed_address(v: &str) -> bool {
    let Some((name, domain)) = v.split_once('@') else { return false };
    let named = |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'+' | b'-' | b'\'');
    let label = |l: &str| {
        (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    };
    let labels: Vec<&str> = domain.split('.').collect();
    v.len() <= ADDRESS_MAX
        && (1..=64).contains(&name.len())
        && name.bytes().all(named)
        && name.split('.').all(|p| !p.is_empty())
        && labels.len() >= 2
        && labels.iter().all(|l| label(l))
        && labels.last().is_some_and(|l| !l.bytes().all(|b| b.is_ascii_digit()))
}

/// A chat id in its one spelling, as another would be another context.
pub(super) fn check_context(provider: &str, v: &str) -> Result<(), String> {
    provider_id("context", v)?;
    match provider {
        "telegram" if !v.parse::<i64>().is_ok_and(|n| n != 0 && n.to_string() == v) => Err("context: a plain decimal".to_string()),
        "teams" if !is_guid_pair(v) => Err("context: <tenant id>/<user object id>, lowercase".to_string()),
        "email" if !is_address(v) => Err("context: one mail address, lowercase".to_string()),
        _ => Ok(()),
    }
}

impl Redemption {
    /// The shape, for the bot's messenger.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self, provider: &str) -> Result<(), String> {
        hex_field("bot", &self.bot, 16)?;
        hex_field("op", &self.op, 64)?;
        hex_field("invite", &self.invite, 16)?;
        hex_field("code", &self.code.0, 64)?;
        if self.gen == 0 {
            return Err("gen: from 1".to_string());
        }
        check_context(provider, &self.context.0)
    }

    /// What the machine key signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-bridge-redemption-v1");
        put_all(&mut out, &[rid, &self.bot, &self.op, &self.invite, &self.code.0, &self.context.0]);
        put_bytes(&mut out, &self.gen.to_le_bytes());
        out
    }

    /// The hash its invitation must name; `None` for a code that is no hex.
    #[must_use]
    pub fn code_hash(&self) -> Option<String> {
        let mut raw = zeroize::Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(&self.code.0, raw.as_mut_slice()).ok()?;
        Some(code_hash(&raw))
    }
}

impl Contact {
    /// The shape, for the bot's messenger.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self, provider: &str) -> Result<(), String> {
        hex_field("bot", &self.bot, 16)?;
        hex_field("customer", &self.customer, 16)?;
        check_context(provider, &self.context.0)?;
        long("name", &self.name.0, 0, NAME_MAX)?;
        self.username.as_ref().map_or(Ok(()), |u| long("username", &u.0, 1, USERNAME_MAX))?;
        let Some(home) = &self.home else { return Ok(()) };
        long("home", &home.0, 1, HOME_MAX)?;
        if home.0.bytes().all(|b| b == b' ' || b.is_ascii_graphic()) {
            return Ok(());
        }
        Err("home: printable ASCII only".to_string())
    }

    /// What the machine key signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-bridge-contact-v1");
        put_all(&mut out, &[rid, &self.bot, &self.customer, &self.context.0]);
        put_u64(&mut out, self.at_ms);
        put_bytes(&mut out, &[u8::from(self.reachable)]);
        put_all(&mut out, &[&self.name.0, self.username.as_ref().map_or("", |u| &u.0)]);
        if let Some(home) = &self.home {
            put_all(&mut out, &["home", &home.0]);
        }
        out
    }
}

/// The message `provider_event` edits, `None` where it is one itself or the
/// messenger has no rule here. `Err`: no event id of this messenger's.
fn first_version(provider: &str, provider_event: &str) -> Result<Option<Option<String>>, String> {
    let small = |v: &str| v.parse::<u32>().is_ok_and(|n| n != 0 && n.to_string() == v);
    let number = |v: &str| v.parse::<u64>().is_ok_and(|n| n != 0 && n.to_string() == v);
    let parts: Vec<&str> = provider_event.split(':').collect();
    let edit = |id: &str| Ok(Some(Some(format!("m:{id}"))));
    let wrong = |form: &str| Err(format!("provider_event: {form}"));
    match (provider, parts.as_slice()) {
        ("telegram", ["m", id]) if small(id) => Ok(Some(None)),
        ("telegram", ["e", id, date, update]) if small(id) && small(date) && small(update) => edit(id),
        ("telegram", _) => wrong("m:<message> or e:<message>:<date>:<update>"),
        ("teams", ["m", id]) if number(id) => Ok(Some(None)),
        ("teams", ["e", id, time]) if number(id) && number(time) => edit(id),
        ("teams", _) => wrong("m:<message> or e:<message>:<time>"),
        ("email", ["m", hash]) if hex_field("", hash, 64).is_ok() => Ok(Some(None)),
        ("email", _) => wrong("m:<64 hex>"),
        _ => Ok(None),
    }
}

impl Event {
    /// The shape, for the bot's messenger, and that the customer is the
    /// context's.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self, provider: &str) -> Result<(), String> {
        hex_field("bot", &self.bot, 16)?;
        hex_field("context_id", &self.context_id, 64)?;
        if self.customer != customer_id(&self.bot, &self.context_id) {
            return Err("customer: not of this context".to_string());
        }
        if self.gen == 0 {
            return Err("gen: from 1".to_string());
        }
        provider_id("provider_event", &self.provider_event)?;
        self.edits.as_ref().map_or(Ok(()), |e| hex_field("edits", e, 64))?;
        if let Some(first) = first_version(provider, &self.provider_event)? {
            if self.edits != first.map(|m| event_id(&self.bot, &self.context_id, self.gen, &m)) {
                return Err("edits: the first version of the message".to_string());
            }
        }
        match &self.reply_to {
            None => {}
            Some(Target::Event { event }) => hex_field("reply_to", event, 64)?,
            Some(Target::Message { reference }) => provider_id("reply_to", reference)?,
        }
        self.text.as_ref().map_or(Ok(()), |t| long("text", &t.0, 1, TEXT_MAX))?;
        if self.omitted.as_ref().is_some_and(|o| !OMITTED.contains(&o.as_str())) {
            return Err("omitted: unknown word".to_string());
        }
        if self.omitted.as_deref() == Some(DELETED) && (self.edits.is_none() || self.text.is_some() || !self.files.is_empty() || self.omitted_why.is_some()) {
            return Err("omitted: deleted is an edit without content".to_string());
        }
        if self.omitted_why.as_ref().is_some_and(|w| self.omitted.is_none() || !OMITTED_WHY.contains(&w.as_str())) {
            return Err("omitted_why: unknown word, or nothing omitted".to_string());
        }
        if self.files.len() > FILES_MAX {
            return Err(format!("files: at most {FILES_MAX}"));
        }
        for f in &self.files {
            hex_field("sha256", &f.sha256, 64)?;
            long("name", &f.name.0, 1, REASON_MAX)?;
            long("mime", &f.mime.0, 1, REASON_MAX)?;
        }
        if self.text.is_none() && self.omitted.is_none() && self.files.is_empty() {
            return Err("nothing in it".to_string());
        }
        Ok(())
    }

    /// Its id.
    #[must_use]
    pub fn id(&self) -> String {
        event_id(&self.bot, &self.context_id, self.gen, &self.provider_event)
    }

    /// Tells two contents under one id apart. The context id in it does what
    /// a salt would: from the chain alone nobody can try a text against it.
    #[must_use]
    pub fn digest(&self, rid: &str) -> String {
        sha256_hex(&self.signed_bytes(rid))
    }

    /// What the machine key signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-bridge-event-v1");
        put_all(&mut out, &[rid, &self.bot, &self.customer, &self.context_id]);
        put_u32(&mut out, self.gen);
        put_bytes(&mut out, self.provider_event.as_bytes());
        put_u64(&mut out, self.at);
        put_bytes(&mut out, self.edits.as_deref().unwrap_or("").as_bytes());
        let (kind, names) = match &self.reply_to {
            None => (0, ""),
            Some(Target::Event { event }) => (1, event.as_str()),
            Some(Target::Message { reference }) => (2, reference.as_str()),
        };
        put_bytes(&mut out, &[kind]);
        put_bytes(&mut out, names.as_bytes());
        put_all(&mut out, &[self.text.as_ref().map_or("", |t| &t.0), self.omitted.as_deref().unwrap_or("")]);
        put_len(&mut out, self.files.len());
        for f in &self.files {
            put_all(&mut out, &[&f.name.0, &f.mime.0]);
            put_u64(&mut out, f.size);
            put_bytes(&mut out, f.sha256.as_bytes());
        }
        // by its name: what else may stand here one day has another
        if let Some(why) = &self.omitted_why {
            put_all(&mut out, &["omitted_why", why]);
        }
        out
    }
}

impl Report {
    /// The shape alone.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self) -> Result<(), String> {
        let numbered = |part: u32| {
            if usize::try_from(part).is_ok_and(|p| p < PARTS_MAX) {
                return Ok(());
            }
            Err(format!("part: below {PARTS_MAX}"))
        };
        hex_field("bot", &self.bot, 16)?;
        hex_field("action", &self.action, 64)?;
        match &self.step {
            Step::Begun { parts } => {
                if !(1..=PARTS_MAX).contains(&parts.len()) {
                    return Err(format!("parts: 1 to {PARTS_MAX}"));
                }
                parts.iter().try_for_each(|p| hex_field("parts", p, 64))
            }
            Step::Accepted { part, reference } => numbered(*part).and_then(|()| provider_id("reference", reference)),
            Step::Refused { part, reason } | Step::Uncertain { part, reason } => {
                numbered(*part).and_then(|()| long("reason", &reason.0, 0, REASON_MAX))
            }
            Step::Done | Step::Cancelled | Step::Expired | Step::CustomerLeft => Ok(()),
        }
    }

    /// What the machine key signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-bridge-report-v1");
        put_all(&mut out, &[rid, &self.bot, &self.action]);
        put_u64(&mut out, self.at);
        let step: u8 = match &self.step {
            Step::Begun { .. } => 1,
            Step::Accepted { .. } => 2,
            Step::Refused { .. } => 3,
            Step::Uncertain { .. } => 4,
            Step::Done => 5,
            Step::Cancelled => 6,
            Step::Expired => 7,
            Step::CustomerLeft => 8,
        };
        put_bytes(&mut out, &[step]);
        match &self.step {
            Step::Begun { parts } => {
                put_len(&mut out, parts.len());
                parts.iter().for_each(|p| put_bytes(&mut out, p.as_bytes()));
            }
            Step::Accepted { part, reference: said } => {
                put_u32(&mut out, *part);
                put_bytes(&mut out, said.as_bytes());
            }
            Step::Refused { part, reason } | Step::Uncertain { part, reason } => {
                put_u32(&mut out, *part);
                put_bytes(&mut out, reason.0.as_bytes());
            }
            Step::Done | Step::Cancelled | Step::Expired | Step::CustomerLeft => {}
        }
        out
    }
}

#[cfg(test)]
mod calls_tests;
#[cfg(test)]
mod tests;
