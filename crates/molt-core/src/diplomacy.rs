// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy's chain operations and the statements a DAO makes to a partner
//! (`docs_archive/diplomacy/diplomacy.md`): payload types, their pure shape check, the fold
//! every seat runs over them, and the bytes the DAO key signs.
//!
//! **Off until complete:** no republic can enable it while
//! [`DIPLOMACY_READY`] is false.
//!
//! ```text
//! statement  = L(tag) L(from key) L(to key or "") L(connection or "") L(body)
//! card       = le32(rev) L(name) L(desc) L(logo or "") L(from key) le32(inbox epoch) L(inbox key)
//!              le64(inbox not_after) le16(count) count * L(relay)
//! confirm    = le32(rev) L(nonce) L(peer's nonce or "") L(card statement's digest)
//! message    = L(id) L(reply_to or "") L(content digest)
//! limit      = le32(rev) le32(bytes) le32(bytes in force) le32(peer's rev)
//! separate   = nothing
//! rekey      = le32(generation) L(new key)
//! receipt    = L(statement digest)
//! table hash = SHA-256(L("molt-dip-table-v1") le32(seats) per founding seat: L(name) L(identity key))
//! connection = SHA-256(L("molt-dip-conn-v1") L(lower nonce) L(higher nonce))
//! ```
//!
//! `L(x)` is `le32(len) ‖ x`; keys, ids, nonces and hashes enter as their
//! lowercase hex text.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::consulate::{is_lower_hex, keep_newest, text};
pub use crate::consulate::{Mode, ModeValue};
use crate::ext_store::{put_all, sha256_hex, tagged};
use crate::put_bytes;

mod view;
pub use view::*;

/// The feature key, its surface's name.
pub const DIPLOMACY_FEATURE: &str = "diplomacy";
/// The capability a seat announces when its build folds Diplomacy's blocks;
/// enabling it needs every seat's.
pub const DIPLOMACY_CAP: &str = "molt-diplomacy-v1";
/// Until set, no seat announces the capability, proposes or signs the
/// enabling vote, or follows a chain that holds it. Set once key, contact,
/// messages, agents and window work end to end, in a commit of its own.
pub const DIPLOMACY_READY: bool = true;

/// The longest DAO name, bytes.
pub const NAME_MAX: usize = 64;
/// The longest description for partners, bytes.
pub const DESC_MAX: usize = 512;
/// The most relays of a contact or a card.
pub const RELAYS_MAX: usize = 4;
/// The longest relay address, bytes.
pub const RELAY_LEN_MAX: usize = 128;
/// The most contacts that are not separated.
pub const CONTACTS_MAX: usize = 64;
/// The most separated contacts the group keeps.
pub const SEPARATED_KEPT: usize = 64;
/// The most messages the group keeps.
pub const MESSAGES_KEPT: usize = 128;
/// The size limit until both DAOs agree another, bytes.
pub const LIMIT_DEFAULT: u32 = 5_000_000;
/// The longest statement, bytes.
pub const STATEMENT_MAX: usize = 2_048;

/// Bytes per message a limit may name.
pub const LIMIT_BYTES: std::ops::RangeInclusive<u32> = 1_024..=50_000_000;
/// `rule_n` is a `u8`.
const SEATS_MAX: usize = 255;

/// Why a DAO key is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyReason {
    /// There is none yet; generation 1 and only it.
    First,
    /// A renewal the old key hands over.
    Planned,
    /// The old key may be known to others: it signs nothing from here on.
    Compromise,
}

/// Opens the runs for one generation of the DAO key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyInit {
    /// The generation, from 1.
    pub gen: u32,
    /// Why.
    pub reason: KeyReason,
}

/// The record of a finished run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaoKeySet {
    /// The generation.
    pub gen: u32,
    /// The proposal id of its [`KeyInit`].
    pub init: u64,
    /// The run's nonce, 64 hex.
    pub run: String,
    /// The run's transcript hash, 64 hex.
    pub transcript: String,
    /// The summed commitment, t points of 64 hex; the first is the DAO key.
    pub dao: Vec<String>,
    /// One attestation per founding seat, in founding order, 128 hex each.
    pub attest: Vec<String>,
}

impl DaoKeySet {
    /// The DAO's public key.
    #[must_use]
    pub fn key(&self) -> &str {
        self.dao.first().map_or("", String::as_str)
    }

    fn proof(&self) -> Option<KeyProof> {
        Some(KeyProof {
            gen: self.gen,
            init: self.init,
            run: bytes_of(&self.run)?,
            transcript: bytes_of(&self.transcript)?,
            commitment: self.dao.iter().map(|c| bytes_of(c)).collect::<Option<_>>()?,
            attestations: self.attest.iter().map(|a| bytes_of(a)).collect::<Option<_>>()?,
        })
    }
}

fn bytes_of<const N: usize>(hex_text: &str) -> Option<[u8; N]> {
    hex::decode(hex_text).ok()?.try_into().ok()
}

/// A [`DaoKeySet`] as `molt_daokey::dkg::check_key_set` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyProof {
    /// The generation.
    pub gen: u32,
    /// The proposal id of its [`KeyInit`].
    pub init: u64,
    /// The run's nonce.
    pub run: [u8; 32],
    /// The run's transcript hash.
    pub transcript: [u8; 32],
    /// The summed commitment.
    pub commitment: Vec<[u8; 32]>,
    /// The attestations in founding order.
    pub attestations: Vec<[u8; 64]>,
}

/// The republic's fixed facts a key record is checked under.
///
/// `proves` must be a pure function of the proof and of block 0 (republic id,
/// m, n, founding identities): no clock, no live roster, no local state.
/// Seats that answer differently for one record fork.
#[derive(Clone, Copy)]
pub struct KeyRule<'a> {
    t: u16,
    n: u16,
    proves: &'a dyn Fn(&KeyProof) -> bool,
}

impl<'a> KeyRule<'a> {
    /// For an m-of-n republic.
    #[must_use]
    pub fn new(m: u8, n: u8, proves: &'a dyn Fn(&KeyProof) -> bool) -> Self {
        Self { t: threshold(m), n: u16::from(n), proves }
    }
}

/// The DAO key's threshold in a republic that decides with `m`: no seat
/// alone ever holds the key.
#[must_use]
pub fn threshold(m: u8) -> u16 {
    u16::from(m).max(2)
}

/// What partners see of the DAO.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Counts the changes, from 1.
    pub rev: u32,
    /// The name.
    pub name: String,
    /// The description for partners.
    pub desc: String,
    /// Whether the logo is shown.
    pub logo: bool,
}

impl std::fmt::Debug for Profile {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Profile").field("rev", &self.rev).field("logo", &self.logo).finish_non_exhaustive()
    }
}

/// A partner, as this DAO voted on it: complete, never a delta.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    /// Our id for the connection, 16 random hex.
    pub peer: String,
    /// Counts the changes, from 1.
    pub rev: u32,
    /// The partner's DAO key, 64 hex.
    pub pk: String,
    /// The name we voted on.
    pub name: String,
    /// Our nonce of the connection, 64 random hex; never changes.
    pub nonce: String,
    /// Where the partner is met.
    pub relays: Vec<String>,
}

impl std::fmt::Debug for Contact {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contact").field("peer", &self.peer).field("rev", &self.rev).field("pk", &self.pk).finish_non_exhaustive()
    }
}

/// Our vote for a common size limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    /// The connection.
    pub peer: String,
    /// Counts the changes, from 1.
    pub rev: u32,
    /// Bytes per message.
    pub bytes: u32,
    /// What was in force when this was put up.
    pub was: u32,
    /// The partner's `rev` seen then, 0 for none: with it both DAOs know who
    /// voted last.
    pub saw: u32,
}

/// What one DAO says about the common limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitTerms {
    /// [`Limit::rev`].
    pub rev: u32,
    /// [`Limit::bytes`].
    pub bytes: u32,
    /// [`Limit::was`].
    pub was: u32,
    /// [`Limit::saw`].
    pub saw: u32,
}

/// The limit in force, the same from either side: the number both last agreed
/// on, which each voted for or rested a vote on. With no such number, after votes
/// that crossed or a false word, the smallest of all: never above our own votes.
#[must_use]
pub fn agreed_limit(ours: Option<LimitTerms>, theirs: Option<LimitTerms>) -> u32 {
    let numbers = |t: Option<LimitTerms>| t.map_or([LIMIT_DEFAULT; 2], |t| [t.bytes, t.was]);
    let (own, other) = (numbers(ours), numbers(theirs));
    let both = |n: &u32| own.contains(n) && other.contains(n);
    let last = last_agreed(ours, theirs);
    if both(&last) {
        return last;
    }
    // votes that crossed more than once
    let all = || own.into_iter().chain(other);
    all().filter(both).min().or_else(|| all().min()).unwrap_or(LIMIT_DEFAULT)
}

fn last_agreed(ours: Option<LimitTerms>, theirs: Option<LimitTerms>) -> u32 {
    let rev = |t: Option<LimitTerms>| t.map_or(0, |t| t.rev);
    if let (Some(a), Some(b)) = (ours, theirs) {
        if a.bytes == b.bytes {
            return a.bytes;
        }
    }
    // who saw the other's last vote knows what was in force after it
    let last = [(ours, theirs), (theirs, ours)].map(|(t, other)| t.filter(|t| t.saw == rev(other)));
    let was = |t: Option<LimitTerms>| t.map(|t| t.was);
    match last {
        [Some(t), None] | [None, Some(t)] => t.was,
        _ => was(ours).into_iter().chain(was(theirs)).min().unwrap_or(LIMIT_DEFAULT),
    }
}

/// The decision to send one message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// The message id, 64 random hex.
    pub id: String,
    /// The connection.
    pub peer: String,
    /// The message it answers.
    pub reply_to: Option<String>,
    /// The content's [`crate::ext_store::message_version`].
    pub version: String,
    /// The mode's `off_rev` it was put up under.
    pub epoch: u32,
}

/// Takes a message back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelMessage {
    /// The message id.
    pub id: String,
}

/// What becomes of the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum History {
    /// It follows the chat retention.
    Keep,
    /// It is deleted.
    Delete,
}

/// Ends a connection for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Separate {
    /// The connection.
    pub peer: String,
    /// What becomes of the conversation.
    pub history: History,
}

/// Deletes the conversation of an ended connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Purge {
    /// The connection.
    pub peer: String,
}

/// Every operation a Diplomacy block can carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DiplomacyOp {
    /// Opens the runs for a new DAO key.
    KeyInit(KeyInit),
    /// Sets the DAO key.
    KeySet(DaoKeySet),
    /// Sets what partners see.
    Profile(Profile),
    /// Switches on, to paused, or off.
    Mode(Mode),
    /// Confirms or edits a contact.
    Contact(Contact),
    /// Votes for a size limit.
    Limit(Limit),
    /// Decides a message.
    Message(Message),
    /// Takes a message back.
    Cancel(CancelMessage),
    /// Ends a connection.
    Separate(Separate),
    /// Deletes an ended conversation.
    Purge(Purge),
}

impl DiplomacyOp {
    /// Takes effect while Diplomacy is off: the switch, a separation, and
    /// giving up a key others may know.
    #[must_use]
    pub fn passes_off(&self) -> bool {
        matches!(
            self,
            Self::Mode(_) | Self::Separate(_) | Self::KeyInit(KeyInit { reason: KeyReason::Compromise, .. })
        )
    }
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
    /// Drafted against a record not on this chain.
    #[error("too early")]
    Early,
    /// Diplomacy is off.
    #[error("switched off")]
    Off,
    /// Put up before the latest `off`.
    #[error("cancelled by a switch-off")]
    BeforeOff,
    /// `off_rev` does not follow from the mode before.
    #[error("not a valid mode change")]
    ModeChange,
    /// The key was given up as compromised; only that reason renews it.
    #[error("key compromised")]
    Compromised,
    /// Not of the current key vote.
    #[error("other key run")]
    OtherRun,
    /// The record does not prove the key.
    #[error("key not proven")]
    KeyProof,
    /// The DAO had this key before.
    #[error("key reused")]
    KeyReused,
    /// No such connection.
    #[error("unknown contact")]
    UnknownContact,
    /// The connection has ended.
    #[error("connection ended")]
    Separated,
    /// The connection's nonce is not its own.
    #[error("not a valid contact change")]
    ContactChange,
    /// The partner's key is in another contact, or is ours.
    #[error("key already in use")]
    KeyTaken,
    /// [`CONTACTS_MAX`] contacts are active.
    #[error("too many contacts")]
    TooManyContacts,
    /// The message id was used.
    #[error("already decided")]
    Decided,
    /// No such message.
    #[error("unknown message")]
    UnknownMessage,
    /// The message was taken back.
    #[error("already cancelled")]
    Cancelled,
    /// The connection has not ended.
    #[error("connection not ended")]
    NotSeparated,
    /// The conversation is deleted.
    #[error("already deleted")]
    Deleted,
}

/// Why this seat refuses to put up or sign an operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiplomacyRefusal {
    /// The generic `propose` on Diplomacy.
    #[error("use the diplomacy commands")]
    UseDiplomacy,
    /// The payload fails [`check`].
    #[error("{0}")]
    Malformed(String),
    /// The fold would void it now.
    #[error("{0}")]
    Void(VoidReason),
    /// This build makes no key for so many seats.
    #[error("too many seats for a key")]
    TooManySeats,
    /// The DAO is paused or off.
    #[error("paused or switched off")]
    NotOn,
    /// The DAO key is not final here.
    #[error("no DAO key yet")]
    NoKey,
    /// The vote on what partners see is missing.
    #[error("no profile yet")]
    NoProfile,
    /// Too few seats have signed the card.
    #[error("the card is not signed yet")]
    NoCard,
    /// This seat's store lacks what the others hold.
    #[error("still catching up")]
    StoreBehind,
    /// The disk did not take it.
    #[error("not written to disk")]
    NotWritten,
    /// The store has no room.
    #[error("too many open")]
    Full,
    /// Not a link, or one that fails its checks.
    #[error("not a valid link")]
    BadLink,
    /// Our own link.
    #[error("our own link")]
    OwnLink,
    /// No such draft.
    #[error("unknown draft")]
    UnknownDraft,
    /// A new partner without a name of ours.
    #[error("name the partner")]
    NameNeeded,
    /// Not the number of the partner's key.
    #[error("not the number of the partner's key")]
    Fingerprint,
    /// Fewer than two seats reach any relay of the partner.
    #[error("no common relay")]
    NoCommonRelay,
    /// It is so already.
    #[error("no change")]
    NoChange,
    /// The contact is no longer the one the proposer saw.
    #[error("the contact changed meanwhile")]
    Changed,
    /// The partner has not decided yet.
    #[error("the partner has not confirmed yet")]
    NotActive,
    /// The partner ended the connection.
    #[error("ended by the partner")]
    EndedByPartner,
    /// A new link of a partner that ended the connection, which still stands
    /// here.
    #[error("the partner ended this connection: end it here first, then import the link")]
    EndFirst,
    /// The partner cannot learn our new key.
    #[error("the partner does not know our new key: end this connection, then connect anew")]
    Relink,
    /// The text of the message is not on this seat.
    #[error("the text is not here yet")]
    NoContent,
    /// Seats whose build takes no files, by name.
    #[error("no files yet - older build: {0}")]
    FilesUnready(String),
    /// Not all of its files are here yet.
    #[error("files still on their way")]
    FilesAwaited,
    /// The partner did not say that its build takes files.
    #[error("partner cannot take files yet")]
    PartnerTakesNoFiles,
    /// It names a file that did not come in here.
    #[error("file not uploaded")]
    FileMissing,
    /// Too many undelivered ones for this partner.
    #[error("too many undelivered messages")]
    Undelivered,
    /// More than both DAOs agreed on.
    #[error("over the agreed {0} bytes")]
    OverLimit(u32),
    /// A limit vote that rests on numbers no longer in force.
    #[error("the limit has moved: propose again")]
    LimitMoved,
    /// Starting over without the word that says what it costs.
    #[error("a key made of the shares given up can never be used: confirm")]
    ConfirmRestart,
}

impl VoidReason {
    /// On the newest head: no later block makes the operation take effect.
    #[must_use]
    pub fn is_lasting(self) -> bool {
        !matches!(
            self,
            Self::Early
                | Self::Off
                | Self::OtherRun
                | Self::UnknownContact
                | Self::KeyTaken
                | Self::TooManyContacts
                | Self::UnknownMessage
                | Self::NotSeparated
        )
    }
}

fn hex_field(name: &str, v: &str, len: usize) -> Result<(), String> {
    if is_lower_hex(v, len) {
        return Ok(());
    }
    Err(format!("{name}: {len} lowercase hex digits"))
}

fn from_one(name: &str, v: u32) -> Result<(), String> {
    if v == 0 {
        return Err(format!("{name}: from 1"));
    }
    Ok(())
}

/// Whether the members can call a partner so.
#[must_use]
pub fn is_name(name: &str) -> bool {
    name_ok(name).is_ok()
}

fn name_ok(name: &str) -> Result<(), String> {
    if name.len() <= NAME_MAX && !name.trim().is_empty() && !name.chars().any(crate::operator::hidden) {
        return Ok(());
    }
    Err(format!("name: 1 to {NAME_MAX} bytes, no invisible characters"))
}

fn desc_ok(desc: &str) -> Result<(), String> {
    if desc.len() > DESC_MAX {
        return Err(format!("desc: at most {DESC_MAX} bytes"));
    }
    Ok(())
}

/// Only the outer form: a URL parser's verdict may change with its version.
fn relays_ok(relays: &[String]) -> Result<(), String> {
    if !(1..=RELAYS_MAX).contains(&relays.len()) {
        return Err(format!("relays: 1 to {RELAYS_MAX}"));
    }
    for (i, r) in relays.iter().enumerate() {
        let scheme = r.starts_with("ws://") || r.starts_with("wss://");
        if !scheme || r.len() > RELAY_LEN_MAX || !r.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!("relays: a ws address of at most {RELAY_LEN_MAX} bytes"));
        }
        if relays[..i].contains(r) {
            return Err("relays: one twice".to_string());
        }
    }
    Ok(())
}

fn limit_ok(bytes: u32) -> Result<(), String> {
    if LIMIT_BYTES.contains(&bytes) {
        return Ok(());
    }
    Err(format!("bytes: {} to {}", LIMIT_BYTES.start(), LIMIT_BYTES.end()))
}

fn list_ok(name: &str, list: &[String], len: usize) -> Result<(), String> {
    if !(1..=SEATS_MAX).contains(&list.len()) {
        return Err(format!("{name}: 1 to {SEATS_MAX}"));
    }
    list.iter().try_for_each(|v| hex_field(name, v, len))
}

/// The shape check: a pure function of the payload, so every seat rejects
/// the same ones.
///
/// # Errors
/// The first fault, one line.
pub fn check(payload: &Value) -> Result<DiplomacyOp, String> {
    let op = DiplomacyOp::deserialize(payload).map_err(|_| "not a diplomacy op".to_string())?;
    // serde fills in a missing optional field
    if serde_json::to_value(&op).ok().as_ref() != Some(payload) {
        return Err("not canonical".to_string());
    }
    match &op {
        DiplomacyOp::KeyInit(k) => {
            from_one("gen", k.gen)?;
            if (k.gen == 1) != (k.reason == KeyReason::First) {
                return Err("reason: first for generation 1 only".to_string());
            }
        }
        DiplomacyOp::KeySet(k) => {
            from_one("gen", k.gen)?;
            hex_field("run", &k.run, 64)?;
            hex_field("transcript", &k.transcript, 64)?;
            list_ok("dao", &k.dao, 64)?;
            list_ok("attest", &k.attest, 128)?;
        }
        DiplomacyOp::Profile(p) => {
            from_one("rev", p.rev)?;
            name_ok(&p.name)?;
            desc_ok(&p.desc)?;
        }
        DiplomacyOp::Mode(m) => from_one("rev", m.rev)?,
        DiplomacyOp::Contact(c) => {
            hex_field("peer", &c.peer, 16)?;
            from_one("rev", c.rev)?;
            hex_field("pk", &c.pk, 64)?;
            name_ok(&c.name)?;
            hex_field("nonce", &c.nonce, 64)?;
            relays_ok(&c.relays)?;
        }
        DiplomacyOp::Limit(l) => {
            hex_field("peer", &l.peer, 16)?;
            from_one("rev", l.rev)?;
            limit_ok(l.bytes)?;
            limit_ok(l.was)?;
        }
        DiplomacyOp::Message(m) => {
            hex_field("peer", &m.peer, 16)?;
            hex_field("version", &m.version, 64)?;
            message_ids_ok(&m.id, m.reply_to.as_deref())?;
        }
        DiplomacyOp::Cancel(c) => hex_field("id", &c.id, 64)?,
        DiplomacyOp::Separate(Separate { peer, .. }) | DiplomacyOp::Purge(Purge { peer }) => {
            hex_field("peer", peer, 16)?;
        }
    }
    Ok(op)
}

pub(crate) fn message_ids_ok(id: &str, reply_to: Option<&str>) -> Result<(), String> {
    hex_field("id", id, 64)?;
    if let Some(r) = reply_to {
        hex_field("reply_to", r, 64)?;
        if r == id {
            return Err("reply_to: the message itself".to_string());
        }
    }
    Ok(())
}

type Entry = (u64, Value);

fn is_op(p: &Value, op: &str) -> bool {
    text(p, "op") == op
}

fn is_separation(p: &Value) -> bool {
    is_op(p, "separate") || is_op(p, "purge")
}

fn last<'a>(list: &'a [Entry], op: &'a str) -> impl DoubleEndedIterator<Item = &'a Entry> {
    list.iter().filter(move |(_, p)| is_op(p, op)).rev()
}

fn entry_of<'a>(list: &'a [Entry], op: &str, field: &str, id: &str) -> Option<&'a Entry> {
    list.iter().find(|(_, p)| is_op(p, op) && text(p, field) == id)
}

/// The current mode.
#[must_use]
pub fn mode_of(list: &[Entry]) -> Mode {
    crate::consulate::mode_of(list)
}

/// The latest key vote and its proposal id; its runs are open while the
/// generation has no key.
#[must_use]
pub fn key_init_of(list: &[Entry]) -> Option<(u64, KeyInit)> {
    let (id, p) = last(list, "key_init").next()?;
    match DiplomacyOp::deserialize(p) {
        Ok(DiplomacyOp::KeyInit(k)) => Some((*id, k)),
        _ => None,
    }
}

/// Whether the DAO ever had a key: without one no partner writes to it.
#[must_use]
pub fn had_dao_key(list: &[Entry]) -> bool {
    last(list, "key_set").next().is_some()
}

/// The newest key record, whether or not it may still sign.
#[must_use]
pub fn key_of(list: &[Entry]) -> Option<DaoKeySet> {
    last(list, "key_set").next().and_then(|(_, p)| key_set(p))
}

fn key_set(p: &Value) -> Option<DaoKeySet> {
    match DiplomacyOp::deserialize(p) {
        Ok(DiplomacyOp::KeySet(k)) => Some(k),
        _ => None,
    }
}

/// The current key was given up and has no successor yet.
#[must_use]
pub fn is_compromised(list: &[Entry]) -> bool {
    let gen = key_of(list).map_or(0, |k| k.gen);
    key_init_of(list).is_some_and(|(_, i)| i.reason == KeyReason::Compromise && i.gen > gen)
}

/// The keys that may sign, newest first: none once compromised, else the
/// current one and the one it replaced.
#[must_use]
pub fn signing_keys(list: &[Entry]) -> Vec<DaoKeySet> {
    if is_compromised(list) {
        return Vec::new();
    }
    last(list, "key_set").filter_map(|(_, p)| key_set(p)).collect()
}

/// What partners see.
#[must_use]
pub fn profile_of(list: &[Entry]) -> Option<Profile> {
    match DiplomacyOp::deserialize(&last(list, "profile").next()?.1) {
        Ok(DiplomacyOp::Profile(p)) => Some(p),
        _ => None,
    }
}

/// The latest record of a contact, separated ones included: the notice is
/// built from it.
#[must_use]
pub fn contact_of(list: &[Entry], peer: &str) -> Option<Contact> {
    match DiplomacyOp::deserialize(&entry_of(list, "contact", "peer", peer)?.1) {
        Ok(DiplomacyOp::Contact(c)) => Some(c),
        _ => None,
    }
}

/// `Some` once our DAO ended the connection.
#[must_use]
pub fn separation_of(list: &[Entry], peer: &str) -> Option<History> {
    let (_, p) = list.iter().find(|(_, p)| is_separation(p) && text(p, "peer") == peer)?;
    Some(if text(p, "history") == "keep" { History::Keep } else { History::Delete })
}

/// Our latest vote for a size limit with this partner.
#[must_use]
pub fn limit_of(list: &[Entry], peer: &str) -> Option<Limit> {
    match DiplomacyOp::deserialize(&entry_of(list, "limit", "peer", peer)?.1) {
        Ok(DiplomacyOp::Limit(l)) => Some(l),
        _ => None,
    }
}

/// The decision on a message, if the group still keeps it.
#[must_use]
pub fn message_of(list: &[Entry], id: &str) -> Option<Message> {
    match DiplomacyOp::deserialize(&entry_of(list, "message", "id", id)?.1) {
        Ok(DiplomacyOp::Message(m)) => Some(m),
        _ => None,
    }
}

/// Whether the chain still wants this message sent: decided, and neither
/// taken back nor closed by a separation or an `off`. A pause only holds it.
#[must_use]
pub fn message_stands(list: &[Entry], id: &str) -> bool {
    message_of(list, id).is_some_and(|m| {
        entry_of(list, "cancel", "id", id).is_none()
            && active(list, &m.peer).is_ok()
            && !mode_of(list).closes(m.epoch)
    })
}

fn separated(list: &[Entry]) -> BTreeSet<&str> {
    list.iter().filter(|(_, p)| is_separation(p)).map(|(_, p)| text(p, "peer")).collect()
}

fn active(list: &[Entry], peer: &str) -> Result<Contact, VoidReason> {
    if separation_of(list, peer).is_some() {
        return Err(VoidReason::Separated);
    }
    contact_of(list, peer).ok_or(VoidReason::UnknownContact)
}

fn follows(rev: u32, current: u32) -> Result<(), VoidReason> {
    if current.checked_add(1) == Some(rev) {
        return Ok(());
    }
    Err(if rev <= current { VoidReason::Stale } else { VoidReason::Early })
}

/// A compromise vote that a new key overtook: made for its generation, it
/// still names the keys below as stolen. The key's own vote changes nothing
/// here, as no older key is left then.
fn gives_up_older(list: &[Entry], k: &KeyInit) -> bool {
    let keys = signing_keys(list);
    k.reason == KeyReason::Compromise && keys.len() > 1 && keys[0].gen == k.gen
}

fn admit_key_init(list: &[Entry], k: &KeyInit) -> Result<(), VoidReason> {
    if gives_up_older(list, k) {
        return Ok(());
    }
    follows(k.gen, key_of(list).map_or(0, |k| k.gen))?;
    // a later vote must not bring a given-up key back
    if is_compromised(list) && k.reason != KeyReason::Compromise {
        return Err(VoidReason::Compromised);
    }
    Ok(())
}

fn admit_key_set(list: &[Entry], rule: &KeyRule<'_>, k: &DaoKeySet) -> Result<(), VoidReason> {
    follows(k.gen, key_of(list).map_or(0, |k| k.gen))?;
    let (init, vote) = key_init_of(list).ok_or(VoidReason::OtherRun)?;
    if (k.init, k.gen) != (init, vote.gen) {
        return Err(VoidReason::OtherRun);
    }
    if last(list, "key_set").filter_map(|(_, p)| key_set(p)).any(|old| old.key() == k.key()) {
        return Err(VoidReason::KeyReused);
    }
    // the signatures last: a record void anyway costs none
    if proven(rule, k) { Ok(()) } else { Err(VoidReason::KeyProof) }
}

fn proven(rule: &KeyRule<'_>, k: &DaoKeySet) -> bool {
    let sized = k.dao.len() == usize::from(rule.t) && k.attest.len() == usize::from(rule.n) && rule.t <= rule.n;
    sized && k.proof().is_some_and(|p| (rule.proves)(&p))
}

fn admit_contact(list: &[Entry], c: &Contact) -> Result<(), VoidReason> {
    let separated = separated(list);
    let live = |p: &Value| is_op(p, "contact") && !separated.contains(text(p, "peer"));
    match active(list, &c.peer) {
        Ok(cur) => {
            follows(c.rev, cur.rev)?;
            if c.nonce != cur.nonce {
                return Err(VoidReason::ContactChange);
            }
        }
        Err(VoidReason::UnknownContact) => {
            follows(c.rev, 0)?;
            if entry_of(list, "contact", "nonce", &c.nonce).is_some() {
                return Err(VoidReason::ContactChange);
            }
            if list.iter().filter(|(_, p)| live(p)).count() >= CONTACTS_MAX {
                return Err(VoidReason::TooManyContacts);
            }
        }
        Err(why) => return Err(why),
    }
    let elsewhere = list.iter().any(|(_, p)| live(p) && text(p, "peer") != c.peer && text(p, "pk") == c.pk);
    let ours = last(list, "key_set").filter_map(|(_, p)| key_set(p)).any(|k| k.key() == c.pk);
    if elsewhere || ours {
        return Err(VoidReason::KeyTaken);
    }
    Ok(())
}

fn admit_message(list: &[Entry], m: &Message) -> Result<(), VoidReason> {
    active(list, &m.peer)?;
    let off_rev = mode_of(list).off_rev;
    if m.epoch != off_rev {
        return Err(if m.epoch < off_rev { VoidReason::BeforeOff } else { VoidReason::Early });
    }
    if entry_of(list, "message", "id", &m.id).is_some() {
        return Err(VoidReason::Decided);
    }
    Ok(())
}

fn admit(list: &[Entry], rule: &KeyRule<'_>, op: &DiplomacyOp) -> Result<(), VoidReason> {
    if !op.passes_off() && mode_of(list).value == ModeValue::Off {
        return Err(VoidReason::Off);
    }
    match op {
        DiplomacyOp::KeyInit(k) => admit_key_init(list, k),
        DiplomacyOp::KeySet(k) => admit_key_set(list, rule, k),
        DiplomacyOp::Profile(p) => follows(p.rev, profile_of(list).map_or(0, |p| p.rev)),
        DiplomacyOp::Mode(m) => {
            let cur = mode_of(list);
            follows(m.rev, cur.rev)?;
            let off_rev = if m.value == ModeValue::Off { m.rev } else { cur.off_rev };
            if m.off_rev == off_rev { Ok(()) } else { Err(VoidReason::ModeChange) }
        }
        DiplomacyOp::Contact(c) => admit_contact(list, c),
        DiplomacyOp::Limit(l) => {
            active(list, &l.peer)?;
            follows(l.rev, limit_of(list, &l.peer).map_or(0, |l| l.rev))
        }
        DiplomacyOp::Message(m) => admit_message(list, m),
        DiplomacyOp::Cancel(c) => {
            message_of(list, &c.id).ok_or(VoidReason::UnknownMessage)?;
            match entry_of(list, "cancel", "id", &c.id) {
                Some(_) => Err(VoidReason::Cancelled),
                None => Ok(()),
            }
        }
        DiplomacyOp::Separate(s) => active(list, &s.peer).map(|_| ()),
        DiplomacyOp::Purge(p) => match separation_of(list, &p.peer) {
            Some(History::Keep) => Ok(()),
            Some(History::Delete) => Err(VoidReason::Deleted),
            None => Err(active(list, &p.peer).map_or_else(|why| why, |_| VoidReason::NotSeparated)),
        },
    }
}

/// What [`fold`] would do with `payload` now.
///
/// # Errors
/// A payload that fails [`check`].
pub fn verdict(list: &[Entry], rule: &KeyRule<'_>, payload: &Value) -> Result<Effect, String> {
    let op = check(payload)?;
    Ok(admit(list, rule, &op).map_or_else(Effect::Void, |()| Effect::Took))
}

/// Folds one operation into the group's `(proposal id, payload)` list. A
/// void one leaves the list as it was.
///
/// # Errors
/// A payload that fails [`check`]: the chain is rejected.
pub fn fold(list: &mut Vec<Entry>, rule: &KeyRule<'_>, id: u64, payload: &Value) -> Result<Effect, String> {
    let op = check(payload)?;
    if let Err(why) = admit(list, rule, &op) {
        return Ok(Effect::Void(why));
    }
    if matches!(&op, DiplomacyOp::KeyInit(k) if gives_up_older(list, k)) {
        // no entry: it starts no run, and the vote for the next key stays
        keep_newest(list, 1, |p| is_op(p, "key_set"));
        return Ok(Effect::Took);
    }
    let after_compromise = is_compromised(list);
    list.retain(|(_, p)| match &op {
        DiplomacyOp::KeyInit(_) => !is_op(p, "key_init"),
        DiplomacyOp::KeySet(_) => !(after_compromise && is_op(p, "key_set")),
        DiplomacyOp::Profile(_) => !is_op(p, "profile"),
        DiplomacyOp::Mode(_) => !is_op(p, "mode"),
        DiplomacyOp::Contact(c) => !is_op(p, "contact") || text(p, "peer") != c.peer,
        DiplomacyOp::Limit(Limit { peer, .. }) | DiplomacyOp::Separate(Separate { peer, .. }) => {
            !is_op(p, "limit") || text(p, "peer") != peer
        }
        DiplomacyOp::Purge(g) => !is_op(p, "separate") || text(p, "peer") != g.peer,
        DiplomacyOp::Message(_) | DiplomacyOp::Cancel(_) => true,
    });
    list.push((id, payload.clone()));
    match op {
        DiplomacyOp::KeySet(_) => keep_newest(list, 2, |p| is_op(p, "key_set")),
        DiplomacyOp::Message(_) => {
            keep_newest(list, MESSAGES_KEPT, |p| is_op(p, "message"));
            drop_lone_cancels(list);
        }
        DiplomacyOp::Separate(_) => {
            let mut old: Vec<String> =
                list.iter().filter(|(_, p)| is_separation(p)).map(|(_, p)| text(p, "peer").to_string()).collect();
            old.truncate(old.len().saturating_sub(SEPARATED_KEPT));
            // all of it, or its messages would stand again under a reused id
            list.retain(|(_, p)| !old.iter().any(|o| o == text(p, "peer")));
            drop_lone_cancels(list);
        }
        _ => {}
    }
    Ok(Effect::Took)
}

fn drop_lone_cancels(list: &mut Vec<Entry>) {
    let ids: BTreeSet<String> =
        list.iter().filter(|(_, p)| is_op(p, "message")).map(|(_, p)| text(p, "id").to_string()).collect();
    list.retain(|(_, p)| !is_op(p, "cancel") || ids.contains(text(p, "id")));
}

/// Whether a fold can have made the group of a served cut: every entry is
/// well-formed, none stands beside its successor, and no bound is passed.
/// The keys' proofs are [`keys_proven`]'s.
///
/// # Errors
/// The first fault, one line.
pub fn check_group(list: &[Entry]) -> Result<(), String> {
    if list.is_empty() {
        return Err("empty group".to_string());
    }
    let separated = separated(list);
    let mut slots = BTreeSet::new();
    let mut counts = [0; 5];
    for (_, p) in list {
        let (slot, kept) = match check(p)? {
            DiplomacyOp::KeyInit(_) => (("key vote", String::new()), None),
            DiplomacyOp::KeySet(k) => (("key", k.gen.to_string()), Some((0, 2))),
            DiplomacyOp::Profile(_) => (("profile", String::new()), None),
            DiplomacyOp::Mode(_) => (("mode", String::new()), None),
            // a separated one is counted by its separation
            DiplomacyOp::Contact(c) if separated.contains(c.peer.as_str()) => (("contact", c.peer), None),
            DiplomacyOp::Contact(c) => (("contact", c.peer), Some((1, CONTACTS_MAX))),
            DiplomacyOp::Limit(l) => (("limit", l.peer), Some((2, CONTACTS_MAX))),
            DiplomacyOp::Separate(Separate { peer, .. }) | DiplomacyOp::Purge(Purge { peer }) => {
                (("separation", peer), Some((3, SEPARATED_KEPT)))
            }
            DiplomacyOp::Message(m) => (("message", m.id), Some((4, MESSAGES_KEPT))),
            DiplomacyOp::Cancel(c) if entry_of(list, "message", "id", &c.id).is_some() => (("cancel", c.id), None),
            DiplomacyOp::Cancel(_) => return Err("cancel: without its message".to_string()),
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
    Ok(())
}

/// Whether every key record of a group proves itself: a fold leaves no other.
#[must_use]
pub fn keys_proven(list: &[Entry], rule: &KeyRule<'_>) -> bool {
    last(list, "key_set").all(|(_, p)| key_set(p).is_some_and(|k| proven(rule, &k)))
}

/// The hash of the founding table the seats are counted in. A restore changes
/// a seat's device key, so that is no part of it.
#[must_use]
pub fn founding_table_hash(table: &[crate::MemberIdentity]) -> [u8; 32] {
    let mut out = tagged("molt-dip-table-v1");
    crate::put_count(&mut out, table.len());
    for seat in table {
        put_all(&mut out, &[&seat.member, &seat.identity_pk]);
    }
    Sha256::digest(&out).into()
}

/// The id of the connection two nonces make, the same from either side.
#[must_use]
pub fn connection(a: &str, b: &str) -> String {
    let mut out = tagged("molt-dip-conn-v1");
    put_all(&mut out, &[a.min(b), a.max(b)]);
    sha256_hex(&out)
}

/// What a DAO says of itself; it names no recipient.
#[derive(Clone, PartialEq, Eq)]
pub struct Card {
    /// Counts the cards, from 1.
    pub rev: u32,
    /// The name.
    pub name: String,
    /// The description for partners.
    pub desc: String,
    /// SHA-256 of the logo, 64 hex.
    pub logo: Option<String>,
    /// The inbox key's epoch.
    pub inbox_epoch: u32,
    /// The inbox key, 64 hex.
    pub inbox_pk: String,
    /// When the inbox key ends, unix seconds.
    pub inbox_not_after: u64,
    /// Where the DAO can be met.
    pub relays: Vec<String>,
}

impl std::fmt::Debug for Card {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card").field("rev", &self.rev).field("inbox_epoch", &self.inbox_epoch).field("inbox_pk", &self.inbox_pk).field("inbox_not_after", &self.inbox_not_after).finish_non_exhaustive()
    }
}

/// What one DAO says to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// Name, inbox key and relays.
    Card(Card),
    /// It accepts the connection.
    Confirm {
        /// Counts the confirms for this recipient: a higher one is newer,
        /// whenever it arrives.
        rev: u32,
        /// Its own nonce.
        nonce: String,
        /// The recipient's, once known.
        peer_nonce: Option<String>,
        /// The [`Statement::digest`] of its card.
        card: String,
    },
    /// A message.
    Message {
        /// Its id.
        id: String,
        /// The message it answers.
        reply_to: Option<String>,
        /// The [`crate::ext_store::content_digest`].
        content: String,
    },
    /// The size limit it voted for.
    Limit {
        /// Counts its votes.
        rev: u32,
        /// Bytes per message.
        bytes: u32,
        /// [`Limit::was`].
        was: u32,
        /// [`Limit::saw`].
        saw: u32,
    },
    /// It ended the connection.
    Separate,
    /// Its new key; signed by the old and the new one.
    Rekey {
        /// The new key's generation.
        gen: u32,
        /// The new key, 64 hex.
        key: String,
    },
    /// It stored a statement of the recipient.
    Receipt {
        /// That [`Statement::digest`].
        digest: String,
    },
}

const TAGS: [&str; 7] = [
    "molt-dip-card-v1",
    "molt-dip-confirm-v1",
    "molt-dip-message-v1",
    "molt-dip-limit-v1",
    "molt-dip-separate-v1",
    "molt-dip-rekey-v1",
    "molt-dip-receipt-v1",
];

impl Said {
    /// Each kind signs under its own tag.
    #[must_use]
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Card(_) => TAGS[0],
            Self::Confirm { .. } => TAGS[1],
            Self::Message { .. } => TAGS[2],
            Self::Limit { .. } => TAGS[3],
            Self::Separate => TAGS[4],
            Self::Rekey { .. } => TAGS[5],
            Self::Receipt { .. } => TAGS[6],
        }
    }
}

/// A checked statement: one value, one byte form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    from: String,
    to: Option<String>,
    conn: Option<String>,
    said: Said,
}

fn put_opt(out: &mut Vec<u8>, v: Option<&str>) {
    put_bytes(out, v.unwrap_or_default().as_bytes());
}

impl Statement {
    /// `from` and `to` are DAO keys. Only a card goes without `to`; only a
    /// card, a first confirm and the receipt for one go without `conn`.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn new(from: &str, to: Option<&str>, conn: Option<&str>, said: Said) -> Result<Self, String> {
        hex_field("from", from, 64)?;
        to.map_or(Ok(()), |k| hex_field("to", k, 64))?;
        conn.map_or(Ok(()), |c| hex_field("conn", c, 64))?;
        if to == Some(from) {
            return Err("to: the sender itself".to_string());
        }
        if to.is_none() != matches!(said, Said::Card(_)) {
            return Err("to: missing, or on a card".to_string());
        }
        let conn_fits = match &said {
            Said::Card(_) => conn.is_none(),
            Said::Confirm { nonce, peer_nonce, .. } => {
                conn.map(str::to_string) == peer_nonce.as_ref().map(|p| connection(nonce, p))
            }
            Said::Receipt { .. } => true,
            _ => conn.is_some(),
        };
        if !conn_fits {
            return Err("conn: does not fit".to_string());
        }
        match &said {
            Said::Card(c) => {
                from_one("rev", c.rev)?;
                name_ok(&c.name)?;
                desc_ok(&c.desc)?;
                c.logo.as_ref().map_or(Ok(()), |l| hex_field("logo", l, 64))?;
                hex_field("inbox_pk", &c.inbox_pk, 64)?;
                relays_ok(&c.relays)?;
            }
            Said::Confirm { rev, nonce, peer_nonce, card } => {
                from_one("rev", *rev)?;
                hex_field("nonce", nonce, 64)?;
                peer_nonce.as_ref().map_or(Ok(()), |n| hex_field("peer_nonce", n, 64))?;
                if peer_nonce.as_ref() == Some(nonce) {
                    return Err("peer_nonce: our own".to_string());
                }
                hex_field("card", card, 64)?;
            }
            Said::Message { id, reply_to, content } => {
                message_ids_ok(id, reply_to.as_deref())?;
                hex_field("content", content, 64)?;
            }
            Said::Limit { rev, bytes, was, .. } => {
                from_one("rev", *rev)?;
                limit_ok(*bytes)?;
                limit_ok(*was)?;
            }
            Said::Separate => {}
            Said::Rekey { gen, key } => {
                from_one("gen", *gen)?;
                hex_field("key", key, 64)?;
                if key == from || to == Some(key.as_str()) {
                    return Err("key: not a new one".to_string());
                }
            }
            Said::Receipt { digest } => hex_field("digest", digest, 64)?,
        }
        Ok(Self { from: from.to_string(), to: to.map(str::to_string), conn: conn.map(str::to_string), said })
    }

    /// The speaking DAO's key.
    #[must_use]
    pub fn from(&self) -> &str {
        &self.from
    }

    /// The key of the DAO spoken to.
    #[must_use]
    pub fn to(&self) -> Option<&str> {
        self.to.as_deref()
    }

    /// The connection.
    #[must_use]
    pub fn conn(&self) -> Option<&str> {
        self.conn.as_deref()
    }

    /// What is said.
    #[must_use]
    pub fn said(&self) -> &Said {
        &self.said
    }

    /// The keys that must sign it: `from`, and the new key of a rekey.
    #[must_use]
    pub fn signers(&self) -> Vec<&str> {
        match &self.said {
            Said::Rekey { key, .. } => vec![&self.from, key],
            _ => vec![&self.from],
        }
    }

    fn body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match &self.said {
            Said::Card(c) => {
                out.extend_from_slice(&c.rev.to_le_bytes());
                put_all(&mut out, &[&c.name, &c.desc]);
                put_opt(&mut out, c.logo.as_deref());
                put_bytes(&mut out, self.from.as_bytes());
                out.extend_from_slice(&c.inbox_epoch.to_le_bytes());
                put_bytes(&mut out, c.inbox_pk.as_bytes());
                out.extend_from_slice(&c.inbox_not_after.to_le_bytes());
                out.extend_from_slice(&u16::try_from(c.relays.len()).expect("at most RELAYS_MAX").to_le_bytes());
                for r in &c.relays {
                    put_bytes(&mut out, r.as_bytes());
                }
            }
            Said::Confirm { rev, nonce, peer_nonce, card } => {
                out.extend_from_slice(&rev.to_le_bytes());
                put_bytes(&mut out, nonce.as_bytes());
                put_opt(&mut out, peer_nonce.as_deref());
                put_bytes(&mut out, card.as_bytes());
            }
            Said::Message { id, reply_to, content } => {
                put_bytes(&mut out, id.as_bytes());
                put_opt(&mut out, reply_to.as_deref());
                put_bytes(&mut out, content.as_bytes());
            }
            Said::Limit { rev, bytes, was, saw } => {
                for n in [rev, bytes, was, saw] {
                    out.extend_from_slice(&n.to_le_bytes());
                }
            }
            Said::Separate => {}
            Said::Rekey { gen, key } => {
                out.extend_from_slice(&gen.to_le_bytes());
                put_bytes(&mut out, key.as_bytes());
            }
            Said::Receipt { digest } => put_bytes(&mut out, digest.as_bytes()),
        }
        out
    }

    /// What the DAO key signs and a partner verifies.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = tagged(self.said.tag());
        put_bytes(&mut out, self.from.as_bytes());
        put_opt(&mut out, self.to());
        put_opt(&mut out, self.conn());
        put_bytes(&mut out, &self.body());
        out
    }

    /// Reads [`Self::to_bytes`] and nothing else.
    ///
    /// # Errors
    /// Too long, or not a statement.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > STATEMENT_MAX {
            return Err(format!("statement: at most {STATEMENT_MAX} bytes"));
        }
        let (from, to, conn, said) = Reader(bytes).statement().ok_or("not a statement")?;
        let s = Self::new(from, to, conn, said)?;
        if s.to_bytes() != bytes {
            return Err("statement: not canonical".to_string());
        }
        Ok(s)
    }

    /// `SHA-256(L("molt-dip-digest-v1") L(statement))`, 64 hex: its name in
    /// receipts, confirms and the store.
    #[must_use]
    pub fn digest(&self) -> String {
        let mut out = tagged("molt-dip-digest-v1");
        put_bytes(&mut out, &self.to_bytes());
        sha256_hex(&out)
    }

    /// The one receipt that acknowledges this statement. A card and a
    /// receipt get none.
    #[must_use]
    pub fn receipt(&self) -> Option<Self> {
        if matches!(self.said, Said::Receipt { .. }) {
            return None;
        }
        Self::new(self.to()?, Some(&self.from), self.conn(), Said::Receipt { digest: self.digest() }).ok()
    }

    /// `SHA-256(L("molt-dip-ref-v1") L(tag) L(from) L(to) L(connection) L(slot))`:
    /// what the DAO says only once. Two statements with one reference
    /// contradict each other, so a seat signs the first only.
    #[must_use]
    pub fn reference(&self) -> String {
        let slot = match &self.said {
            Said::Card(c) => c.rev.to_le_bytes().to_vec(),
            Said::Message { id, .. } => id.as_bytes().to_vec(),
            Said::Limit { rev, .. } => rev.to_le_bytes().to_vec(),
            Said::Rekey { gen, .. } => gen.to_le_bytes().to_vec(),
            // these may be said again with another content
            Said::Confirm { .. } | Said::Separate | Said::Receipt { .. } => self.body(),
        };
        let mut out = tagged("molt-dip-ref-v1");
        put_all(&mut out, &[self.said.tag(), &self.from]);
        put_opt(&mut out, self.to());
        put_opt(&mut out, self.conn());
        put_bytes(&mut out, &slot);
        sha256_hex(&out)
    }
}

struct Reader<'a>(&'a [u8]);

type Parts<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Said);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn field(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u32()?).ok()?;
        self.take(len)
    }

    fn str(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.field()?).ok()
    }

    fn string(&mut self) -> Option<String> {
        self.str().map(str::to_string)
    }

    fn opt(&mut self) -> Option<Option<&'a str>> {
        self.str().map(|s| (!s.is_empty()).then_some(s))
    }

    /// What it leaves unchecked, encoding the result again shows.
    fn statement(mut self) -> Option<Parts<'a>> {
        let tag = self.str()?;
        let (from, to, conn) = (self.str()?, self.opt()?, self.opt()?);
        let mut body = Reader(self.field()?);
        let said = body.said(tag)?;
        (self.0.is_empty() && body.0.is_empty()).then_some((from, to, conn, said))
    }

    fn said(&mut self, tag: &str) -> Option<Said> {
        let owned = |s: Option<&str>| s.map(str::to_string);
        Some(match TAGS.iter().position(|t| *t == tag)? {
            0 => {
                let (rev, name, desc, logo) = (self.u32()?, self.string()?, self.string()?, owned(self.opt()?));
                self.str()?;
                Said::Card(Card {
                    rev,
                    name,
                    desc,
                    logo,
                    inbox_epoch: self.u32()?,
                    inbox_pk: self.string()?,
                    inbox_not_after: self.array().map(u64::from_le_bytes)?,
                    relays: (0..u16::from_le_bytes(self.array()?)).map(|_| self.string()).collect::<Option<_>>()?,
                })
            }
            1 => Said::Confirm { rev: self.u32()?, nonce: self.string()?, peer_nonce: owned(self.opt()?), card: self.string()? },
            2 => Said::Message { id: self.string()?, reply_to: owned(self.opt()?), content: self.string()? },
            3 => Said::Limit { rev: self.u32()?, bytes: self.u32()?, was: self.u32()?, saw: self.u32()? },
            4 => Said::Separate,
            5 => Said::Rekey { gen: self.u32()?, key: self.string()? },
            6 => Said::Receipt { digest: self.string()? },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests;
