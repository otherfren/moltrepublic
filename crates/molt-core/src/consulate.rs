// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate's chain operations (`docs_archive/consulate/consulate.md`): the payload
//! types, their pure shape check, and the fold every seat runs over them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ext_store::ClosedKind;

pub mod bots;
pub mod bridge;
pub mod client;
pub mod desk;
pub mod door;
pub mod export;
pub mod view;

/// The longest key description, bytes.
pub const DESC_MAX: usize = 512;
/// The most earlier public keys a key record carries.
pub const PAST_MAX: usize = 8;
/// The longest overlap after a renewal, seconds.
pub const OVERLAP_MAX_SECS: u32 = 604_800;
/// The overlap a renewal proposes unless told otherwise, seconds.
pub const OVERLAP_DEFAULT_SECS: u32 = 86_400;
/// The most keys that are not revoked.
pub const KEYS_MAX: usize = 32;
/// The most approaches the group keeps.
pub const APPROACHES_KEPT: usize = 64;
/// The most decisions the group keeps.
pub const DECISIONS_KEPT: usize = 128;
/// The most messages the group keeps, counted apart from the decisions.
pub const MESSAGES_KEPT: usize = 128;
/// How long a closed request stays, unless the DAO sets it, seconds.
pub const RETENTION_DEFAULT_SECS: u32 = 259_200;

const RETENTION_SECS: std::ops::RangeInclusive<u32> = 3_600..=7_776_000;
const OPEN: std::ops::RangeInclusive<u32> = 1..=100;
/// The smallest limit on a request's bytes.
pub const BYTES_MIN: u32 = 1_024;
// wider than a build can send: narrowing it later would split the chain
/// The highest one: [`crate::ext_store::FILES_BYTES_MAX`].
pub const BYTES_MAX: u32 = 50_000_000;
const BYTES: std::ops::RangeInclusive<u32> = BYTES_MIN..=BYTES_MAX;
const SUBMITS: std::ops::RangeInclusive<u32> = 1..=1_000;
const POLLS: std::ops::RangeInclusive<u32> = 1..=6_000;

/// The DAO's limits per key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Open requests.
    pub open: u32,
    /// Bytes per request.
    pub bytes: u32,
    /// New requests per 60 seconds.
    pub per_min: u32,
    /// New requests per 60 minutes.
    pub per_hour: u32,
    /// Status and result polls per 60 seconds.
    pub polls_per_min: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { open: 5, bytes: crate::ext_store::CONTENT_MAX, per_min: 5, per_hour: 20, polls_per_min: 60 }
    }
}

/// One key's own limits; `None` is the DAO's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyLimits {
    /// Open requests.
    pub open: Option<u32>,
    /// Bytes per request.
    pub bytes: Option<u32>,
    /// New requests per 60 seconds.
    pub per_min: Option<u32>,
    /// New requests per 60 minutes.
    pub per_hour: Option<u32>,
    /// Status and result polls per 60 seconds.
    pub polls_per_min: Option<u32>,
}

impl KeyLimits {
    /// The limits that hold for this key under the DAO's. Its bytes count text,
    /// JSON and files; text and JSON stay within
    /// [`crate::ext_store::CONTENT_MAX`] whatever they say.
    #[must_use]
    pub fn over(&self, dao: &Limits) -> Limits {
        Limits {
            open: self.open.unwrap_or(dao.open),
            bytes: self.bytes.unwrap_or(dao.bytes),
            per_min: self.per_min.unwrap_or(dao.per_min),
            per_hour: self.per_hour.unwrap_or(dao.per_hour),
            polls_per_min: self.polls_per_min.unwrap_or(dao.polls_per_min),
        }
    }
}

/// An API key's record: complete, never a delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeySet {
    /// The key id, 16 hex.
    pub key: String,
    /// Counts every change of this record, from 1.
    pub rev: u32,
    /// Counts the secrets, from 1.
    pub gen: u32,
    /// The Ed25519 public key derived from the secret, 64 hex.
    pub pk: String,
    /// Earlier public keys, newest first.
    pub past: Vec<String>,
    /// How long `past[0]` still works after the renewal.
    pub overlap_secs: u32,
    /// What the members call it.
    pub desc: String,
    /// Its own limits.
    pub limits: KeyLimits,
}

/// Revokes a key for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyRevoke {
    /// The key id.
    pub key: String,
}

/// The DAO-wide settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Counts the changes, from 1; 0 only in the default.
    pub rev: u32,
    /// The limits of a key without its own.
    pub limits: Limits,
    /// How long a closed request stays.
    pub retention_secs: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { rev: 0, limits: Limits::default(), retention_secs: RETENTION_DEFAULT_SECS }
    }
}

/// Whether the Consulate takes and releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeValue {
    /// Open.
    #[default]
    On,
    /// No new requests, no release.
    Paused,
    /// Closed; every open request is discarded.
    Off,
}

/// The switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode {
    /// Counts the changes, from 1; 0 only in the default.
    pub rev: u32,
    /// The new value.
    pub value: ModeValue,
    /// The `rev` of the latest `off`, 0 for never.
    pub off_rev: u32,
}

impl Mode {
    /// Whether a request accepted under mode rev `epoch` was closed by a
    /// later `off`.
    #[must_use]
    pub fn closes(&self, epoch: u32) -> bool {
        epoch < self.off_rev
    }

    /// Whether a decided answer may leave.
    #[must_use]
    pub fn releases(&self) -> bool {
        self.value == ModeValue::On
    }
}

/// A vote on one version of an approach or an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionVote {
    /// The request id, 64 hex.
    pub request: String,
    /// The key it came under.
    pub key: String,
    /// The version id, 64 hex.
    pub version: String,
}

/// Closes a request without an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discard {
    /// The request id, 64 hex.
    pub request: String,
    /// The key it came under.
    pub key: String,
}

/// Sends a message to a client that asked for nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Send {
    /// The message id, 64 hex.
    pub id: String,
    /// The key it goes to.
    pub key: String,
}

/// Every operation a Consulate block can carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ConsulateOp {
    /// Creates, edits or renews a key.
    KeySet(KeySet),
    /// Revokes a key.
    KeyRevoke(KeyRevoke),
    /// Sets the DAO-wide settings.
    Settings(Settings),
    /// Switches on, to paused, or off.
    Mode(Mode),
    /// The optional earlier vote; closes nothing.
    Approach(VersionVote),
    /// Decides the answer.
    Answer(VersionVote),
    /// Decides that there is none.
    Discard(Discard),
    /// Decides that a message goes out.
    Message(Send),
    /// Sets up or changes a bot.
    BotSet(bots::BotSet),
    /// Opens an invitation.
    InviteSet(bots::InviteSet),
    /// Ends one.
    InviteEnd(bots::InviteEnd),
    /// Admits or changes a customer.
    CustomerSet(bots::CustomerSet),
    /// Opens the import of a list of customers.
    ImportSet(bots::ImportSet),
    /// Admits a part of it.
    ImportAdmit(bots::ImportAdmit),
    /// Decides a reply to a customer.
    Reply(bots::Reply),
}

/// What a well-formed operation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// It holds.
    Took,
    /// It changed nothing.
    Void(VoidReason),
}

/// Why an operation is void.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VoidReason {
    /// Drafted against an older record.
    #[error("superseded")]
    Stale,
    /// Neither an edit nor a renewal of the current record.
    #[error("not a valid key change")]
    KeyChange,
    /// The public key was used before.
    #[error("key material reused")]
    KeyReused,
    /// [`KEYS_MAX`] keys are active.
    #[error("too many keys")]
    TooManyKeys,
    /// No such key.
    #[error("unknown key")]
    UnknownKey,
    /// The key is revoked.
    #[error("key revoked")]
    Revoked,
    /// `off_rev` does not follow from the mode before.
    #[error("not a valid mode change")]
    ModeChange,
    /// The Consulate is off.
    #[error("switched off")]
    Off,
    /// The request, message, event or import part has its decision.
    #[error("already decided")]
    Decided,
    /// The key serves a bridge and no client.
    #[error("key of a bridge")]
    BridgeKey,
    /// No such bot.
    #[error("unknown bot")]
    UnknownBot,
    /// The bot has ended.
    #[error("bot ended")]
    BotEnded,
    /// The record does not follow from the one before.
    #[error("not a valid bot change")]
    BotChange,
    /// The API key belonged to another machine of the bot.
    #[error("another machine had this API key")]
    MachineKeyUsed,
    /// The bot had [`bots::MACHINES_MAX`] machines.
    #[error("too many machines")]
    TooManyMachines,
    /// Another bot has the messenger account.
    #[error("account already has a bot")]
    AccountTaken,
    /// [`bots::BOTS_MAX`] bots have not ended.
    #[error("too many bots")]
    TooManyBots,
    /// The invitation's id or code was used before.
    #[error("invitation id or code used before")]
    InviteKnown,
    /// No such invitation is open.
    #[error("unknown invitation")]
    UnknownInvite,
    /// It let somebody in.
    #[error("invitation used")]
    InviteUsed,
    /// It was ended.
    #[error("invitation ended")]
    InviteEnded,
    /// [`bots::INVITES_MAX`] are open.
    #[error("too many invitations")]
    TooManyInvites,
    /// No such customer.
    #[error("unknown customer")]
    UnknownCustomer,
    /// The record does not follow from the one before or the invitation.
    #[error("not a valid customer change")]
    CustomerChange,
    /// An admission of somebody who is a customer.
    #[error("already a customer")]
    CustomerActive,
    /// An admission of somebody the DAO blocked.
    #[error("customer blocked")]
    CustomerBlocked,
    /// Only an invitation lets them in again.
    #[error("customer ended")]
    CustomerEnded,
    /// [`bots::CUSTOMERS_MAX`] customers have not ended.
    #[error("too many customers")]
    TooManyCustomers,
    /// The reply is for a generation that is not the present one.
    #[error("customer's generation over")]
    GenerationOver,
    /// The part names somebody who is or was a customer.
    #[error("names a known customer")]
    CustomerKnown,
    /// The reply is for a generation that has not begun.
    #[error("customer's generation not begun")]
    GenerationAhead,
    /// An open import has the id.
    #[error("import id in use")]
    ImportKnown,
    /// No such import of that bot is open.
    #[error("unknown import")]
    UnknownImport,
    /// The part does not fit the list's count.
    #[error("not a part of the import")]
    ImportPart,
}

/// Why this seat refuses a Consulate command or a signature.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsulateRefusal {
    /// The generic `propose` on the Consulate.
    #[error("use the consulate commands")]
    UseConsulate,
    /// The payload fails [`check`].
    #[error("{0}")]
    Malformed(String),
    /// The fold would void it now.
    #[error("{0}")]
    Void(VoidReason),
    /// The change equals what holds now.
    #[error("nothing to change")]
    NoChange,
    /// The new secret waits for its vote.
    #[error("vote still open")]
    VoteOpen,
    /// No unshown secret of that key on this seat.
    #[error("no secret here - renew the key")]
    NoSecret,
    /// No unshown code of that invitation on this seat.
    #[error("no code here - make a new invitation")]
    NoCode,
    /// The sealed secrets can be neither read nor written.
    #[error("keys file unavailable")]
    KeysFile,
    /// This seat does not hold yet what the others hold.
    #[error("waiting for the other members' data")]
    StoreBehind,
    /// The local store has yet to complete its comparison.
    #[error("comparing the store")]
    StoreComparing,
    /// Other members' lists could still confirm this draft.
    #[error("waiting for other members' lists")]
    ListsMissing,
    /// The signed draft cannot name the required lists any more.
    #[error("draft out of date - create a new draft")]
    DraftOutdated,
    /// No such request here, or another key's.
    #[error("request not held")]
    RequestUnknown,
    /// No such message here, or another key's.
    #[error("message not held")]
    MessageUnknown,
    /// The client withdraws it.
    #[error("withdrawal requested")]
    Withdrawing,
    /// It has an end already.
    #[error("request closed")]
    RequestClosed,
    /// The same of a message.
    #[error("message closed")]
    MessageClosed,
    /// The card came before what it names.
    #[error("content still on its way")]
    ContentAwaited,
    /// No such text to vote on, of that kind.
    #[error("version not held")]
    VersionUnknown,
    /// This seat approved the key's revocation.
    #[error("key stopped here")]
    KeyStopped,
    /// What it refers to is not here.
    #[error("about: not found")]
    AboutUnknown,
    /// This seat has put up as many as it may.
    #[error("too many open drafts")]
    TooManyDrafts,
    /// It would push out a reply that has not reached its end, or the customer
    /// has too many of them.
    #[error("earlier replies not delivered")]
    Undelivered,
    /// It does not name a delivery that already began for one of its events.
    #[error("names no earlier delivery")]
    SentBefore,
    /// The redemption it admits, or the list it takes over, is not here.
    #[error("nothing here asks for it")]
    NothingAsks,
    /// Its time is over on this seat's clock.
    #[error("out of time")]
    TooLate,
    /// The bot is not on.
    #[error("bot not on")]
    BotRests,
    /// A key with open requests or answers cannot run a bot.
    #[error("key still has requests")]
    KeyInUse,
    /// It is not what the exported list says.
    #[error("not the exported list")]
    NotTheList,
    /// The store is full.
    #[error("store full")]
    StoreFull,
    /// Seats whose build takes no files, by name.
    #[error("no files yet - older build: {0}")]
    FilesUnready(String),
    /// Not all of its files are here yet.
    #[error("files still on their way")]
    FilesAwaited,
    /// It names a file that did not come in here.
    #[error("file not uploaded")]
    FileMissing,
    /// The disk did not take it.
    #[error("store not written")]
    NotWritten,
}

/// Approval wraps a Consulate refusal in the plain text of `CannotSign`.
#[must_use]
pub fn reply_refusal(error: &str) -> Option<ConsulateRefusal> {
    use ConsulateRefusal::{DraftOutdated, ListsMissing, StoreComparing};
    let text = error.strip_prefix("vote not signed: ").unwrap_or(error).strip_prefix("consulate: ")?;
    [StoreComparing, ListsMissing, DraftOutdated].into_iter().find(|r| r.to_string() == text)
}

/// An API key as the client gets it. `Debug` prints only its length; wiped
/// on drop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
#[serde(transparent)]
pub struct KeyText(pub String);

impl std::fmt::Debug for KeyText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

/// `text` with the secret of every API key in it replaced, a cut-off one
/// included; `None` when there is none.
#[must_use]
pub fn redact_keys(text: &str) -> Option<String> {
    const PREFIX: &str = "mrk_";
    const HEAD: usize = PREFIX.len() + 16 + 1;
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let (before, key) = rest.split_at(at);
        out.push_str(before);
        let head = key.as_bytes().get(PREFIX.len()..HEAD);
        let is_key = head.is_some_and(|h| h[..16].iter().all(u8::is_ascii_hexdigit) && h[16] == b'_');
        let (kept, tail) = key.split_at(if is_key { HEAD } else { PREFIX.len() });
        out.push_str(kept);
        rest = tail;
        if is_key {
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(tail.len());
            if end > 0 {
                out.push_str("[redacted]");
            }
            rest = &tail[end..];
        }
    }
    out.push_str(rest);
    (out != text).then_some(out)
}

/// One API key as this seat sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyView {
    /// The key id.
    pub key: String,
    /// What the members call it.
    pub desc: String,
    /// Counts every change.
    pub rev: u32,
    /// Counts the secrets.
    pub gen: u32,
    /// Its own limits.
    pub limits: KeyLimits,
    /// The limits that hold.
    pub effective: Limits,
    /// This seat approved an open revoke and no longer serves it.
    pub stopped: bool,
    /// Until when the secret before the renewal works here, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_until: Option<u64>,
    /// Its new secret waits here to be shown once.
    pub to_reveal: bool,
    /// Its open requests, against `effective.open`.
    #[serde(default)]
    pub open: u32,
}

/// The keys, settings and switch as this seat sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysView {
    /// The switch.
    pub mode: Mode,
    /// The DAO-wide settings.
    pub settings: Settings,
    /// Every key not revoked.
    pub keys: Vec<KeyView>,
    /// The ids of the revoked ones.
    pub revoked: Vec<String>,
}

impl VoidReason {
    /// On the newest head: no later block makes the operation take effect,
    /// save by pushing its rival out of the group.
    #[must_use]
    pub fn is_lasting(self) -> bool {
        !matches!(
            self,
            Self::Off
                | Self::TooManyKeys
                | Self::UnknownKey
                | Self::BridgeKey
                | Self::UnknownBot
                | Self::AccountTaken
                | Self::TooManyBots
                | Self::UnknownInvite
                | Self::TooManyInvites
                | Self::UnknownCustomer
                | Self::TooManyCustomers
                | Self::UnknownImport
                | Self::ImportKnown
                | Self::CustomerKnown
                | Self::GenerationAhead
        )
    }
}

/// Whether `s` is exactly `len` lowercase hex digits.
pub(crate) fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn range(name: &str, v: u32, r: &std::ops::RangeInclusive<u32>) -> Result<(), String> {
    if r.contains(&v) {
        return Ok(());
    }
    Err(format!("{name}: {} to {}", r.start(), r.end()))
}

fn hex_field(name: &str, v: &str, len: usize) -> Result<(), String> {
    if is_lower_hex(v, len) {
        return Ok(());
    }
    Err(format!("{name}: {len} lowercase hex digits"))
}

fn check_limits(l: &KeyLimits) -> Result<(), String> {
    for (name, v, r) in [
        ("open", l.open, &OPEN),
        ("bytes", l.bytes, &BYTES),
        ("per_min", l.per_min, &SUBMITS),
        ("per_hour", l.per_hour, &SUBMITS),
        ("polls_per_min", l.polls_per_min, &POLLS),
    ] {
        v.map_or(Ok(()), |v| range(name, v, r))?;
    }
    Ok(())
}

fn check_key_set(k: &KeySet) -> Result<(), String> {
    hex_field("key", &k.key, 16)?;
    range("rev", k.rev, &(1..=u32::MAX))?;
    range("gen", k.gen, &(1..=u32::MAX))?;
    hex_field("pk", &k.pk, 64)?;
    if k.past.len() > PAST_MAX {
        return Err(format!("past: at most {PAST_MAX}"));
    }
    for (i, p) in k.past.iter().enumerate() {
        hex_field("past", p, 64)?;
        if *p == k.pk || k.past[..i].contains(p) {
            return Err("past: a key twice".to_string());
        }
    }
    range("overlap_secs", k.overlap_secs, &(0..=OVERLAP_MAX_SECS))?;
    if k.desc.len() > DESC_MAX {
        return Err(format!("desc: at most {DESC_MAX} bytes"));
    }
    if k.desc.chars().any(|c| c != '\n' && crate::operator::hidden(c)) {
        return Err("desc: no invisible characters".to_string());
    }
    check_limits(&k.limits)
}

/// The shape check: a pure function of the payload, so every seat rejects
/// the same ones.
///
/// # Errors
/// The first fault, one line.
pub fn check(payload: &Value) -> Result<ConsulateOp, String> {
    let op = ConsulateOp::deserialize(payload).map_err(|_| "not a consulate op".to_string())?;
    // serde fills in a missing optional field
    if serde_json::to_value(&op).ok().as_ref() != Some(payload) {
        return Err("not canonical".to_string());
    }
    match &op {
        ConsulateOp::KeySet(k) => check_key_set(k)?,
        ConsulateOp::KeyRevoke(r) => hex_field("key", &r.key, 16)?,
        ConsulateOp::Settings(s) => {
            range("rev", s.rev, &(1..=u32::MAX))?;
            let l = &s.limits;
            check_limits(&KeyLimits {
                open: Some(l.open),
                bytes: Some(l.bytes),
                per_min: Some(l.per_min),
                per_hour: Some(l.per_hour),
                polls_per_min: Some(l.polls_per_min),
            })?;
            range("retention_secs", s.retention_secs, &RETENTION_SECS)?;
        }
        ConsulateOp::Mode(m) => range("rev", m.rev, &(1..=u32::MAX))?,
        ConsulateOp::Approach(v) | ConsulateOp::Answer(v) => {
            hex_field("request", &v.request, 64)?;
            hex_field("key", &v.key, 16)?;
            hex_field("version", &v.version, 64)?;
        }
        ConsulateOp::Discard(d) => {
            hex_field("request", &d.request, 64)?;
            hex_field("key", &d.key, 16)?;
        }
        ConsulateOp::Message(m) => {
            hex_field("id", &m.id, 64)?;
            hex_field("key", &m.key, 16)?;
        }
        _ => bots::check(&op)?,
    }
    Ok(op)
}

pub(crate) fn text<'a>(p: &'a Value, field: &str) -> &'a str {
    p.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn is_decision(p: &Value) -> bool {
    matches!(text(p, "op"), "answer" | "discard")
}

/// The current mode.
#[must_use]
pub fn mode_of(list: &[(u64, Value)]) -> Mode {
    match list.iter().rev().find(|(_, p)| text(p, "op") == "mode").map(|(_, p)| ConsulateOp::deserialize(p)) {
        Some(Ok(ConsulateOp::Mode(m))) => m,
        _ => Mode::default(),
    }
}

/// The current DAO-wide settings.
#[must_use]
pub fn settings_of(list: &[(u64, Value)]) -> Settings {
    match list.iter().rev().find(|(_, p)| text(p, "op") == "settings").map(|(_, p)| ConsulateOp::deserialize(p)) {
        Some(Ok(ConsulateOp::Settings(s))) => s,
        _ => Settings::default(),
    }
}

/// The limits that hold for `key`: its own, else the DAO's. Whoever names or
/// checks a key's limit asks here.
#[must_use]
pub fn limits_of_key(list: &[(u64, Value)], key: &str) -> Limits {
    key_of(list, key).map(|k| k.limits).unwrap_or_default().over(&settings_of(list).limits)
}

/// The current record of a key that is not revoked.
#[must_use]
pub fn key_of(list: &[(u64, Value)], key: &str) -> Option<KeySet> {
    let (_, p) = list.iter().find(|(_, p)| text(p, "op") == "key_set" && text(p, "key") == key)?;
    match ConsulateOp::deserialize(p) {
        Ok(ConsulateOp::KeySet(k)) => Some(k),
        _ => None,
    }
}

/// Whether the key was revoked.
#[must_use]
pub fn is_revoked(list: &[(u64, Value)], key: &str) -> bool {
    list.iter().any(|(_, p)| text(p, "op") == "key_revoke" && text(p, "key") == key)
}

/// Whether there ever was an API key: neither an active one nor a revocation
/// leaves the group.
#[must_use]
pub fn had_key(list: &[(u64, Value)]) -> bool {
    list.iter().any(|(_, p)| matches!(text(p, "op"), "key_set" | "key_revoke"))
}

/// What the DAO's own votes closed a request with: its key was revoked, or an
/// `off` followed the mode rev `epoch` it was accepted under.
#[must_use]
pub fn closed_by(list: &[(u64, Value)], key: &str, epoch: u32) -> Option<ClosedKind> {
    if is_revoked(list, key) {
        return Some(ClosedKind::Revoked);
    }
    mode_of(list).closes(epoch).then_some(ClosedKind::Off)
}

/// The decision on a request, if the group still keeps it.
#[must_use]
pub fn decision_of<'a>(list: &'a [(u64, Value)], request: &str) -> Option<&'a (u64, Value)> {
    list.iter().find(|(_, p)| is_decision(p) && text(p, "request") == request)
}

/// The decision to send a message, if the group still keeps it.
#[must_use]
pub fn message_of<'a>(list: &'a [(u64, Value)], id: &str) -> Option<&'a (u64, Value)> {
    list.iter().find(|(_, p)| text(p, "op") == "message" && text(p, "id") == id)
}

fn follows(rev: u32, current: u32) -> Result<(), VoidReason> {
    if current.checked_add(1) == Some(rev) {
        return Ok(());
    }
    Err(VoidReason::Stale)
}

fn key_active(list: &[(u64, Value)], key: &str) -> Result<(), VoidReason> {
    if is_revoked(list, key) {
        return Err(VoidReason::Revoked);
    }
    key_of(list, key).map(|_| ()).ok_or(VoidReason::UnknownKey)
}

fn key_material_used(list: &[(u64, Value)], pk: &str) -> bool {
    list.iter().filter(|(_, p)| text(p, "op") == "key_set").any(|(_, p)| {
        text(p, "pk") == pk
            || p.get("past").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v.as_str() == Some(pk)))
    })
}

fn admit_key_set(list: &[(u64, Value)], k: &KeySet) -> Result<(), VoidReason> {
    if is_revoked(list, &k.key) {
        return Err(VoidReason::Revoked);
    }
    match key_of(list, &k.key) {
        None => {
            if k.rev != 1 || k.gen != 1 || !k.past.is_empty() {
                return Err(VoidReason::KeyChange);
            }
            if list.iter().filter(|(_, p)| text(p, "op") == "key_set").count() >= KEYS_MAX {
                return Err(VoidReason::TooManyKeys);
            }
        }
        Some(cur) => {
            follows(k.rev, cur.rev)?;
            if k.gen == cur.gen {
                // a longer overlap would revive an expired secret
                let same = k.pk == cur.pk && k.past == cur.past && k.overlap_secs <= cur.overlap_secs;
                return if same { Ok(()) } else { Err(VoidReason::KeyChange) };
            }
            let history = std::iter::once(&cur.pk).chain(&cur.past).take(PAST_MAX);
            if cur.gen.checked_add(1) != Some(k.gen) || !k.past.iter().eq(history) {
                return Err(VoidReason::KeyChange);
            }
        }
    }
    if key_material_used(list, &k.pk) {
        return Err(VoidReason::KeyReused);
    }
    Ok(())
}

fn admit(list: &[(u64, Value)], op: &ConsulateOp) -> Result<(), VoidReason> {
    let undecided = |request: &str, key: &str| {
        key_active(list, key)?;
        // an event stands where a request stands
        if decision_of(list, request).is_some() || bots::closed_event(list, request).is_some() {
            return Err(VoidReason::Decided);
        }
        Ok(())
    };
    let client_key = |key: &str| {
        key_active(list, key)?;
        if bots::bots_of_key(list, key).is_empty() { Ok(()) } else { Err(VoidReason::BridgeKey) }
    };
    let stays_open = matches!(op, ConsulateOp::Mode(_) | ConsulateOp::KeyRevoke(_));
    if !stays_open && mode_of(list).value == ModeValue::Off {
        return Err(VoidReason::Off);
    }
    match op {
        ConsulateOp::KeySet(k) => admit_key_set(list, k),
        ConsulateOp::KeyRevoke(r) => key_active(list, &r.key),
        ConsulateOp::Settings(s) => follows(s.rev, settings_of(list).rev),
        ConsulateOp::Mode(m) => {
            let cur = mode_of(list);
            follows(m.rev, cur.rev)?;
            let off_rev = if m.value == ModeValue::Off { m.rev } else { cur.off_rev };
            if m.off_rev == off_rev { Ok(()) } else { Err(VoidReason::ModeChange) }
        }
        ConsulateOp::Approach(v) | ConsulateOp::Answer(v) => {
            client_key(&v.key)?;
            undecided(&v.request, &v.key)
        }
        ConsulateOp::Discard(d) => undecided(&d.request, &d.key),
        ConsulateOp::Message(m) => {
            client_key(&m.key)?;
            if message_of(list, &m.id).is_some() { Err(VoidReason::Decided) } else { Ok(()) }
        }
        _ => bots::admit(list, op),
    }
}

/// Drops the oldest entries of a kind until `keep` are left.
pub(crate) fn keep_newest(list: &mut Vec<(u64, Value)>, keep: usize, kind: fn(&Value) -> bool) {
    let mut over = list.iter().filter(|(_, p)| kind(p)).count().saturating_sub(keep);
    list.retain(|(_, p)| {
        let drop = over > 0 && kind(p);
        over -= usize::from(drop);
        !drop
    });
}

/// What [`fold`] would do with `payload` now.
///
/// # Errors
/// A payload that fails [`check`].
pub fn verdict(list: &[(u64, Value)], payload: &Value) -> Result<Effect, String> {
    let op = check(payload)?;
    Ok(admit(list, &op).map_or_else(Effect::Void, |()| Effect::Took))
}

/// Folds one operation into the group's `(proposal id, payload)` list. A
/// void one leaves the list as it was.
///
/// # Errors
/// A payload that fails [`check`]: the chain is rejected.
pub fn fold(list: &mut Vec<(u64, Value)>, id: u64, payload: &Value) -> Result<Effect, String> {
    let op = check(payload)?;
    if let Err(why) = admit(list, &op) {
        return Ok(Effect::Void(why));
    }
    if bots::is_bot_op(payload) {
        bots::take(list, id, &op, payload);
        return Ok(Effect::Took);
    }
    list.retain(|(_, p)| match &op {
        ConsulateOp::KeySet(KeySet { key, .. }) | ConsulateOp::KeyRevoke(KeyRevoke { key }) => {
            text(p, "op") != "key_set" || text(p, "key") != key
        }
        ConsulateOp::Settings(_) => text(p, "op") != "settings",
        ConsulateOp::Mode(_) => text(p, "op") != "mode",
        ConsulateOp::Approach(VersionVote { request, .. })
        | ConsulateOp::Answer(VersionVote { request, .. })
        | ConsulateOp::Discard(Discard { request, .. }) => {
            text(p, "op") != "approach" || text(p, "request") != request
        }
        _ => true,
    });
    list.push((id, payload.clone()));
    match op {
        ConsulateOp::Approach(_) => keep_newest(list, APPROACHES_KEPT, |p| text(p, "op") == "approach"),
        ConsulateOp::Answer(_) | ConsulateOp::Discard(_) => keep_newest(list, DECISIONS_KEPT, is_decision),
        ConsulateOp::Message(_) => keep_newest(list, MESSAGES_KEPT, |p| text(p, "op") == "message"),
        _ => {}
    }
    Ok(Effect::Took)
}

/// Whether a fold can have made the group of a served cut: every entry is
/// well-formed, none stands beside its successor, and no bound is passed.
///
/// # Errors
/// The first fault, one line.
pub fn check_group(list: &[(u64, Value)]) -> Result<(), String> {
    if list.is_empty() {
        return Err("empty group".to_string());
    }
    let mut slots = std::collections::BTreeSet::new();
    let mut counts = [0; 4];
    for (_, p) in list {
        if bots::is_kept(p) {
            bots::check_kept(p)?;
            continue;
        }
        let (slot, kept) = match check(p)? {
            ConsulateOp::KeySet(k) => (("key", k.key), Some((0, KEYS_MAX))),
            // never dropped
            ConsulateOp::KeyRevoke(r) => (("revoke", r.key), None),
            ConsulateOp::Settings(_) => (("settings", String::new()), None),
            ConsulateOp::Mode(_) => (("mode", String::new()), None),
            ConsulateOp::Approach(v) => (("approach", v.request), Some((1, APPROACHES_KEPT))),
            ConsulateOp::Answer(VersionVote { request, .. }) | ConsulateOp::Discard(Discard { request, .. }) => {
                (("decision", request), Some((2, DECISIONS_KEPT)))
            }
            ConsulateOp::Message(m) => (("message", m.id), Some((3, MESSAGES_KEPT))),
            // `bots::check_group` below
            _ => continue,
        };
        if let Some((kind, most)) = kept {
            counts[kind] += 1;
            if counts[kind] > most {
                return Err(format!("{}: more than {most}", slot.0));
            }
        }
        if let Some((kind, _)) = slots.replace(slot) {
            return Err(format!("{kind}: held twice"));
        }
    }
    bots::check_group(list)
}

#[cfg(test)]
mod tests;
