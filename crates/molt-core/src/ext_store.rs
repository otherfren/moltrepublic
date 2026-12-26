// SPDX-License-Identifier: GPL-3.0-or-later

//! The replicated store for content from outside (`docs_archive/consulate/consulate.md`):
//! ids, record types and the bytes their signatures cover.
//!
//! Every id, hash, key and signature enters a preimage as its lowercase hex
//! text, like the anchors in [`crate::roster_canonical_bytes`].

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::consulate::is_lower_hex;
use crate::{put_bytes, put_count, MemberId};

pub mod bots;
mod dip;
pub use dip::*;

/// Text and JSON of one request or answer together, bytes.
pub const CONTENT_MAX: u32 = 65_536;
/// Files per record: none until the file plane carries them.
pub const FILES_MAX: usize = 0;
/// The longest idempotency key, characters.
pub const IDEM_MAX: usize = 128;
/// The most released versions one mark names.
pub const RELEASED_MAX: usize = 64;

/// The longest serialised record, bytes: what eight frames carry.
pub const RECORD_MAX: usize = 262_144;

/// Which store a file or a frame belongs to. A build drops the frames of a
/// book it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Book {
    /// Requests from external clients.
    Consulate,
    /// Contacts and messages with partner DAOs.
    Diplomacy,
    /// Customers of the bots, their messages and the replies.
    Bots,
}

impl Book {
    /// Every book.
    pub const ALL: [Self; 3] = [Self::Consulate, Self::Diplomacy, Self::Bots];

    /// Its name: on the wire, as a folder, and in the key derivation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Consulate => "consulate",
            Self::Diplomacy => "diplomacy",
            Self::Bots => "bots",
        }
    }
}

/// Text from outside. `Debug` prints only its length: it never enters a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExtText(pub String);

impl std::fmt::Debug for ExtText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

/// A file beside the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtFile {
    /// Its name.
    pub name: ExtText,
    /// Its media type.
    pub mime: ExtText,
    /// Its size, bytes.
    pub size: u64,
    /// SHA-256 of its bytes, 64 hex.
    pub sha256: String,
}

/// What a `content` record is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The answer.
    Answer,
    /// The optional earlier vote.
    Approach,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Approach => "approach",
        }
    }
}

/// What closed a request or a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedKind {
    /// An `answer` block.
    Answer,
    /// A `discard` block.
    Discard,
    /// The withdrawal quorum.
    Withdrawn,
    /// Its key was revoked, or its customer's generation is over.
    Revoked,
    /// The surface was switched off.
    Off,
    /// The message left.
    Sent,
    /// The message lost its vote.
    Dropped,
}

impl ClosedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Discard => "discard",
            Self::Withdrawn => "withdrawn",
            Self::Revoked => "revoked",
            Self::Off => "off",
            Self::Sent => "sent",
            Self::Dropped => "dropped",
        }
    }
}

/// When and why a seat closed a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closed {
    /// Why.
    pub kind: ClosedKind,
    /// The seat's clock, unix seconds.
    pub at: u64,
}

/// A client's request; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// The request id.
    pub id: String,
    /// The key it came under.
    pub key: String,
    /// The key's generation.
    pub gen: u32,
    /// The client's idempotency key.
    pub idem: ExtText,
    /// The message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Derived from the API key, 64 hex.
    pub salt: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part, as [`canonical_json`] writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// The files.
    pub files: Vec<ExtFile>,
    /// The API key's signature over [`key_request_bytes`].
    pub key_sig: String,
}

/// Through which seat a request came in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intake {
    /// The request id.
    pub request: String,
    /// The receiving seat.
    pub via: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The mode rev it was accepted under.
    pub epoch: u32,
    /// The seat's signature.
    pub sig: String,
}

/// The client's withdrawal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    /// The request id.
    pub request: String,
    /// The key it came under.
    pub key: String,
    /// The key's generation.
    pub gen: u32,
    /// The API key's signature over [`key_cancel_bytes`].
    pub key_sig: String,
    /// The receiving seat.
    pub via: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// One version of an answer or an approach; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    /// The version id.
    pub version: String,
    /// The request it belongs to.
    pub request: String,
    /// Answer or approach.
    pub role: Role,
    /// 32 random bytes, 64 hex.
    pub salt: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part, as [`canonical_json`] writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// The files.
    pub files: Vec<ExtFile>,
    /// The writing seat.
    pub by: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// A message from the DAO to a client; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// The message id.
    pub id: String,
    /// The key it goes to.
    pub key: String,
    /// The mode rev it was written under.
    pub epoch: u32,
    /// The request it follows up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// 32 random bytes, 64 hex.
    pub salt: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part, as [`canonical_json`] writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// The files.
    pub files: Vec<ExtFile>,
    /// The writing seat.
    pub by: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// The client has fetched an answer or a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirm {
    /// The request or message id.
    pub target: String,
    /// The version of the answer; empty for a message.
    pub version: String,
    /// The key it came under.
    pub key: String,
    /// The key's generation.
    pub gen: u32,
    /// The API key's signature over [`key_confirm_bytes`].
    pub key_sig: String,
    /// The receiving seat.
    pub via: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// What one seat holds, agreed to, closed and released of a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    /// The request id.
    pub request: String,
    /// The seat.
    pub by: MemberId,
    /// Counts this seat's marks on the request.
    pub n: u64,
    /// It holds everything.
    pub stored: bool,
    /// It confirms the withdrawal.
    pub ack: bool,
    /// It closed the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    /// The versions it released; on a bot's reply the reports it vouches for,
    /// see [`bots::place_of`].
    pub released: Vec<String>,
    /// The seat's signature.
    pub sig: String,
}

/// Any record of the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtRecord {
    /// A client's request.
    Request(Request),
    /// Through which seat it came in.
    Intake(Intake),
    /// The client's withdrawal.
    Cancel(Cancel),
    /// A version of an answer or an approach.
    Content(Content),
    /// A seat's own state of a request or message.
    Mark(Mark),
    /// A message to a client.
    Message(Message),
    /// The client has fetched one.
    Confirm(Confirm),
}

pub(crate) fn tagged(tag: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, tag.as_bytes());
    out
}

pub(crate) fn put_all(out: &mut Vec<u8>, fields: &[&str]) {
    for f in fields {
        put_bytes(out, f.as_bytes());
    }
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// SHA-256, hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// An absent part has length 0; [`ExtRecord::check`] refuses an empty one.
fn put_parts(out: &mut Vec<u8>, text: Option<&ExtText>, json: Option<&ExtText>, files: &[ExtFile]) {
    for part in [text, json] {
        put_bytes(out, part.map_or("", |p| p.0.as_str()).as_bytes());
    }
    put_count(out, files.len());
    for f in files {
        put_all(out, &[&f.name.0, &f.mime.0]);
        put_u64(out, f.size);
        put_bytes(out, f.sha256.as_bytes());
    }
}

/// The preimage of [`content_digest`].
#[must_use]
pub fn content_digest_bytes(text: Option<&ExtText>, json: Option<&ExtText>, files: &[ExtFile]) -> Vec<u8> {
    // not `content`: that tag opens the bytes a seat signs
    let mut out = tagged("molt-ext-digest-v1");
    put_parts(&mut out, text, json, files);
    out
}

/// The digest both ids carry of their content.
#[must_use]
pub fn content_digest(text: Option<&ExtText>, json: Option<&ExtText>, files: &[ExtFile]) -> String {
    sha256_hex(&content_digest_bytes(text, json, files))
}

/// What a request's salt is keyed over: the same on every instance that
/// sees the same API key.
#[must_use]
pub fn request_salt_bytes(rid: &str, key: &str, idem: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_all(&mut out, &[rid, key, idem]);
    out
}

/// The preimage of a record's hash, over [`ExtRecord::to_bytes`].
#[must_use]
pub fn record_hash_bytes(rid: &str, record: &[u8]) -> Vec<u8> {
    let mut out = tagged("molt-ext-record-v1");
    put_bytes(&mut out, rid.as_bytes());
    put_bytes(&mut out, record);
    out
}

/// The preimage of [`request_id`].
#[must_use]
pub fn request_id_bytes(rid: &str, key: &str, idem: &str, about: Option<&str>, salt: &str, digest: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-request-v1");
    put_all(&mut out, &[rid, key, idem, about.unwrap_or(""), salt, digest]);
    out
}

/// A request's id.
#[must_use]
pub fn request_id(rid: &str, key: &str, idem: &str, about: Option<&str>, salt: &str, digest: &str) -> String {
    sha256_hex(&request_id_bytes(rid, key, idem, about, salt, digest))
}

/// The preimage of [`message_id`].
#[must_use]
pub fn message_id_bytes(rid: &str, key: &str, about: Option<&str>, salt: &str, digest: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-message-id-v1");
    put_all(&mut out, &[rid, key, about.unwrap_or(""), salt, digest]);
    out
}

/// A message's id.
#[must_use]
pub fn message_id(rid: &str, key: &str, about: Option<&str>, salt: &str, digest: &str) -> String {
    sha256_hex(&message_id_bytes(rid, key, about, salt, digest))
}

/// The preimage of [`version_id`].
#[must_use]
pub fn version_id_bytes(rid: &str, request: &str, role: Role, salt: &str, digest: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-answer-v1");
    put_all(&mut out, &[rid, request, role.as_str(), salt, digest]);
    out
}

/// The id of one version of an answer or an approach.
#[must_use]
pub fn version_id(rid: &str, request: &str, role: Role, salt: &str, digest: &str) -> String {
    sha256_hex(&version_id_bytes(rid, request, role, salt, digest))
}

/// What the API key signs on a request.
#[must_use]
pub fn key_request_bytes(rid: &str, key: &str, id: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-key-request-v1");
    put_all(&mut out, &[rid, key, id]);
    out
}

/// What the API key signs on a withdrawal.
#[must_use]
pub fn key_cancel_bytes(rid: &str, key: &str, id: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-key-cancel-v1");
    put_all(&mut out, &[rid, key, id]);
    out
}

/// What the API key signs on a confirmation.
#[must_use]
pub fn key_confirm_bytes(rid: &str, key: &str, target: &str, version: &str) -> Vec<u8> {
    let mut out = tagged("molt-ext-key-confirm-v1");
    put_all(&mut out, &[rid, key, target, version]);
    out
}

impl Request {
    /// The id its fields give.
    #[must_use]
    pub fn derived_id(&self, rid: &str) -> String {
        let digest = content_digest(self.text.as_ref(), self.json.as_ref(), &self.files);
        request_id(rid, &self.key, &self.idem.0, self.about.as_deref(), &self.salt, &digest)
    }
}

impl Intake {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-intake-v1");
        put_all(&mut out, &[rid, &self.request, &self.via]);
        put_u64(&mut out, self.at);
        put_u64(&mut out, u64::from(self.epoch));
        out
    }

    /// Whether it wins over `other` for the same request. The lowest epoch
    /// does, so no seat raises its own; the later terms settle two records
    /// of one epoch.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |i: &Self| (i.epoch, i.at, i.via.clone(), i.sig.clone());
        rank(self) < rank(other)
    }
}

impl Cancel {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-cancel-v1");
        put_all(&mut out, &[rid, &self.request, &self.key]);
        put_u64(&mut out, u64::from(self.gen));
        put_all(&mut out, &[&self.key_sig, &self.via]);
        put_u64(&mut out, self.at);
        out
    }

    /// Whether it wins over `other` for the same request; see
    /// [`Intake::beats`].
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |c: &Self| (c.at, c.via.clone(), c.gen, c.key_sig.clone(), c.key.clone(), c.sig.clone());
        rank(self) < rank(other)
    }
}

impl Content {
    /// The version id its fields give.
    #[must_use]
    pub fn derived_version(&self, rid: &str) -> String {
        let digest = content_digest(self.text.as_ref(), self.json.as_ref(), &self.files);
        version_id(rid, &self.request, self.role, &self.salt, &digest)
    }

    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-content-v1");
        put_all(&mut out, &[rid, &self.version, &self.request, self.role.as_str(), &self.salt]);
        put_parts(&mut out, self.text.as_ref(), self.json.as_ref(), &self.files);
        put_bytes(&mut out, self.by.as_bytes());
        put_u64(&mut out, self.at);
        out
    }
}

impl Message {
    /// The id its fields give.
    #[must_use]
    pub fn derived_id(&self, rid: &str) -> String {
        let digest = content_digest(self.text.as_ref(), self.json.as_ref(), &self.files);
        message_id(rid, &self.key, self.about.as_deref(), &self.salt, &digest)
    }

    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-message-v1");
        put_all(&mut out, &[rid, &self.id, &self.key]);
        put_u64(&mut out, u64::from(self.epoch));
        put_all(&mut out, &[self.about.as_deref().unwrap_or(""), &self.salt]);
        put_parts(&mut out, self.text.as_ref(), self.json.as_ref(), &self.files);
        put_bytes(&mut out, self.by.as_bytes());
        put_u64(&mut out, self.at);
        out
    }
}

impl Message {
    /// Whether it wins over `other` of the same seat; see [`Intake::beats`].
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |m: &Self| (m.epoch, m.at, m.sig.clone());
        rank(self) < rank(other)
    }
}

impl Confirm {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-confirm-v1");
        put_all(&mut out, &[rid, &self.target, &self.version, &self.key]);
        put_u64(&mut out, u64::from(self.gen));
        put_all(&mut out, &[&self.key_sig, &self.via]);
        put_u64(&mut out, self.at);
        out
    }

    /// Whether it wins over `other` for the same version; see
    /// [`Intake::beats`].
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |c: &Self| (c.at, c.via.clone(), c.gen, c.key_sig.clone(), c.sig.clone());
        rank(self) < rank(other)
    }
}

impl Mark {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-ext-mark-v1");
        put_all(&mut out, &[rid, &self.request, &self.by]);
        put_u64(&mut out, self.n);
        out.extend_from_slice(&[u8::from(self.stored), u8::from(self.ack)]);
        put_count(&mut out, usize::from(self.closed.is_some()));
        if let Some(c) = &self.closed {
            put_bytes(&mut out, c.kind.as_str().as_bytes());
            put_u64(&mut out, c.at);
        }
        put_count(&mut out, self.released.len());
        for v in &self.released {
            put_bytes(&mut out, v.as_bytes());
        }
        out
    }

    /// Whether it replaces `other` of the same seat and request; see
    /// [`Intake::beats`].
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |m: &Self| (m.n, m.signed_bytes(""), m.sig.clone());
        rank(self) > rank(other)
    }
}

/// Whether valid JSON `raw` holds an integer literal beyond 64 bits: serde
/// reads one as a float, indistinguishable from a written one.
fn rounds_a_whole_number(raw: &str) -> bool {
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        i += 1;
        match b[start] {
            b'"' => {
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                while i < b.len() && matches!(b[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    i += 1;
                }
                let n = &raw[start..i];
                let whole = !n.contains(['.', 'e', 'E']);
                if whole && n.parse::<u64>().is_err() && n.parse::<i64>().is_err() {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// JSON in which no object names a key twice: serde keeps the last one, so
/// the members would vote on less than the client sent.
struct UniqueKeys;

impl<'de> serde::de::Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        let mut keys = std::collections::BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("a key twice"));
            }
            map.next_value::<Self>()?;
        }
        Ok(self)
    }
}

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self)
    }
}

/// The one form JSON is hashed in: sorted keys, no spaces. The caller
/// bounds the length first.
///
/// # Errors
/// Not JSON, an object with a key twice, or a whole number that would be
/// rounded.
pub fn canonical_json(raw: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(raw).map_err(|_| "not valid JSON".to_string())?;
    if serde_json::from_str::<UniqueKeys>(raw).is_err() {
        return Err("a key twice in one object".to_string());
    }
    if rounds_a_whole_number(raw) {
        return Err("a whole number beyond 64 bits".to_string());
    }
    Ok(v.to_string())
}

fn hex_ok(name: &str, v: &str, len: usize) -> Result<(), String> {
    if is_lower_hex(v, len) {
        return Ok(());
    }
    Err(format!("{name}: {len} lowercase hex digits"))
}

fn seat_ok(name: &str, seat: &str, sig: &str) -> Result<(), String> {
    if seat.is_empty() {
        return Err(format!("{name}: empty"));
    }
    hex_ok("sig", sig, 128)
}

fn about_ok(about: Option<&String>) -> Result<(), String> {
    about.map_or(Ok(()), |a| hex_ok("about", a, 64))
}

fn gen_ok(gen: u32) -> Result<(), String> {
    if gen == 0 {
        return Err("gen: from 1".to_string());
    }
    Ok(())
}

fn parts_ok(text: Option<&ExtText>, json: Option<&ExtText>, files: &[ExtFile]) -> Result<(), String> {
    let len = |p: Option<&ExtText>| p.map_or(0, |p| p.0.len());
    let max = usize::try_from(CONTENT_MAX).unwrap_or(usize::MAX);
    if len(text).saturating_add(len(json)) > max {
        return Err(format!("content: at most {CONTENT_MAX} bytes"));
    }
    if files.len() > FILES_MAX {
        return Err("files: not supported".to_string());
    }
    if text.is_none() && json.is_none() && files.is_empty() {
        return Err("content: empty".to_string());
    }
    if text.is_some_and(|t| t.0.is_empty()) {
        return Err("text: empty".to_string());
    }
    if let Some(j) = json {
        if canonical_json(&j.0)? != j.0 {
            return Err("json: not canonical".to_string());
        }
    }
    Ok(())
}

impl ExtRecord {
    /// The one byte form a record is stored, sent and hashed in.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a record is plain JSON")
    }

    /// Reads [`Self::to_bytes`] and nothing else, so one record has one hash.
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

    /// The record's hash, 64 hex: its name in summaries, wants and files.
    #[must_use]
    pub fn hash(&self, rid: &str) -> String {
        sha256_hex(&record_hash_bytes(rid, &self.to_bytes()))
    }

    /// The shape, the sizes and the ids. Signatures are the caller's.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self, rid: &str) -> Result<(), String> {
        match self {
            Self::Request(r) => {
                hex_ok("key", &r.key, 16)?;
                gen_ok(r.gen)?;
                if !idem_ok(&r.idem.0) {
                    return Err(format!("idempotency key: 1 to {IDEM_MAX} printable ASCII characters"));
                }
                about_ok(r.about.as_ref())?;
                hex_ok("salt", &r.salt, 64)?;
                hex_ok("key_sig", &r.key_sig, 128)?;
                parts_ok(r.text.as_ref(), r.json.as_ref(), &r.files)?;
                if r.id != r.derived_id(rid) {
                    return Err("id: does not match the content".to_string());
                }
            }
            Self::Intake(i) => {
                hex_ok("request", &i.request, 64)?;
                seat_ok("via", &i.via, &i.sig)?;
            }
            Self::Cancel(c) => {
                hex_ok("request", &c.request, 64)?;
                hex_ok("key", &c.key, 16)?;
                gen_ok(c.gen)?;
                hex_ok("key_sig", &c.key_sig, 128)?;
                seat_ok("via", &c.via, &c.sig)?;
            }
            Self::Content(c) => {
                hex_ok("request", &c.request, 64)?;
                hex_ok("salt", &c.salt, 64)?;
                seat_ok("by", &c.by, &c.sig)?;
                parts_ok(c.text.as_ref(), c.json.as_ref(), &c.files)?;
                if c.version != c.derived_version(rid) {
                    return Err("version: does not match the content".to_string());
                }
            }
            Self::Message(m) => {
                hex_ok("key", &m.key, 16)?;
                about_ok(m.about.as_ref())?;
                hex_ok("salt", &m.salt, 64)?;
                seat_ok("by", &m.by, &m.sig)?;
                parts_ok(m.text.as_ref(), m.json.as_ref(), &m.files)?;
                if m.id != m.derived_id(rid) {
                    return Err("id: does not match the content".to_string());
                }
            }
            Self::Confirm(c) => {
                hex_ok("target", &c.target, 64)?;
                if !c.version.is_empty() {
                    hex_ok("version", &c.version, 64)?;
                }
                hex_ok("key", &c.key, 16)?;
                gen_ok(c.gen)?;
                hex_ok("key_sig", &c.key_sig, 128)?;
                seat_ok("via", &c.via, &c.sig)?;
            }
            Self::Mark(m) => {
                hex_ok("request", &m.request, 64)?;
                seat_ok("by", &m.by, &m.sig)?;
                if m.released.len() > RELEASED_MAX {
                    return Err(format!("released: at most {RELEASED_MAX}"));
                }
                for (i, v) in m.released.iter().enumerate() {
                    hex_ok("released", v, 64)?;
                    if m.released[..i].contains(v) {
                        return Err("released: a version twice".to_string());
                    }
                }
            }
        }
        if self.to_bytes().len() > RECORD_MAX {
            return Err(format!("record: at most {RECORD_MAX} bytes"));
        }
        Ok(())
    }
}

/// Whether `s` can be an idempotency key.
#[must_use]
pub fn idem_ok(s: &str) -> bool {
    (1..=IDEM_MAX).contains(&s.len()) && s.bytes().all(|b| matches!(b, 0x20..=0x7e))
}

#[cfg(test)]
mod tests;
