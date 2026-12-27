// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy's records in the store (`docs_archive/diplomacy/diplomacy.md`). A type of its
//! own: `content` and `mark` mean other fields here than in [`ExtRecord`],
//! and a frame of the Consulate's book never yields one of these.
//!
//! [`ExtRecord`]: super::ExtRecord

use serde::{Deserialize, Serialize};

use super::{
    files_ok,
    content_digest, hex_ok, parts_ok, put_all, put_bytes, put_count, put_parts, put_u64, record_hash_bytes, seat_ok,
    sha256_hex, tagged, ExtFile, ExtText, MemberId, RECORD_MAX,
};
use crate::diplomacy::{message_ids_ok, Said, Statement};

/// A secret among the members. `Debug` hides it: it never enters a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MemberSecret(pub String);

impl std::fmt::Debug for MemberSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<secret>")
    }
}

/// The parts of a message put to the vote; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DipContent {
    /// The message id, 64 hex.
    pub id: String,
    /// The connection.
    pub peer: String,
    /// The message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// 32 random bytes, 64 hex.
    pub salt: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part, as [`super::canonical_json`] writes it.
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

/// A statement of our DAO with one signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DipStatement {
    /// The [`Statement::to_bytes`], hex.
    pub stmt: String,
    /// The key that signed: a rekey needs two records.
    pub key: String,
    /// The DAO key's signature.
    pub sig: String,
}

/// A partner's statement as it arrived.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inbound {
    /// The [`Statement::to_bytes`], hex.
    pub stmt: String,
    /// The partner's signature.
    pub sig: String,
    /// The new key's signature on a rekey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_sig: Option<String>,
    /// A message's text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// A message's JSON part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// A message's files. A build before `molt-ext-files-v1` reads no record
    /// that has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExtFile>,
    /// What their keys come from, 64 hex; with files only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<MemberSecret>,
}

impl Inbound {
    /// A statement without parts.
    #[must_use]
    pub fn bare(stmt: String, sig: String) -> Self {
        Self { stmt, sig, new_sig: None, text: None, json: None, files: Vec::new(), key: None }
    }
}

impl std::fmt::Debug for Inbound {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbound").field("sig", &self.sig).field("text", &self.text).field("json", &self.json).finish_non_exhaustive()
    }
}

/// Through which seat a statement arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrival {
    /// The statement's digest.
    pub digest: String,
    /// The receiving seat.
    pub via: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The [`invite_root`] of the token it came by, before there is a contact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<String>,
    /// The seat's signature.
    pub sig: String,
}

/// What a partner's builds can take, as it said itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerAbilities {
    /// The connection.
    pub peer: String,
    /// The number of the partner's card it goes with.
    pub card: u32,
    /// The partner's clock, unix seconds: a later one is newer.
    pub at: u32,
    /// The names, ascending; empty for none.
    pub names: Vec<String>,
    /// The seat that took it in.
    pub via: MemberId,
    /// The seat's signature.
    pub sig: String,
}

/// The image a partner's card names; its bytes are the record's file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerLogo {
    /// The connection.
    pub peer: String,
    /// The digest of the partner's card, 64 hex; the file's keys come from it.
    pub card: String,
    /// Named [`LOGO_NAME`], of type [`LOGO_MIME`]: neither says anything.
    pub file: ExtFile,
    /// The seat that took it in.
    pub via: MemberId,
    /// The seat's signature.
    pub sig: String,
}

/// The name of every logo's file.
pub const LOGO_NAME: &str = "logo";
/// The type of every logo's file.
pub const LOGO_MIME: &str = "image";
/// The longest logo, bytes.
pub const LOGO_MAX: u64 = 200_000;
/// Abilities one partner names.
pub const ABILITIES_MAX: usize = 8;
/// The longest name of one, bytes.
pub const ABILITY_LEN_MAX: usize = 63;
/// Named beside its abilities by a DAO whose switch is not on. The DAO key does
/// not sign it: shown, and nothing rests on it.
pub const SAYS_PAUSED: &str = "molt-dip-paused-v1";
/// The same of one that is switched off.
pub const SAYS_OFF: &str = "molt-dip-off-v1";

/// Whose DAO key signed a receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// Ours, for what arrived.
    Ours,
    /// The partner's, for what we sent.
    Theirs,
}

/// The signature under a statement's one [`Statement::receipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// The digest of the statement it acknowledges.
    pub digest: String,
    /// Who signed.
    pub side: Side,
    /// The DAO key's signature.
    pub sig: String,
}

/// An epoch's inbox secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxKey {
    /// The epoch.
    pub epoch: u32,
    /// 32 random bytes, 64 hex.
    pub secret: MemberSecret,
    /// What the republic looked like, 64 hex: another one needs a new secret.
    pub basis: String,
    /// The seat that drew it.
    pub by: MemberId,
    /// The seat's signature.
    pub sig: String,
}

/// The token of an invitation link, ours or an imported one; immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invite {
    /// 32 random bytes, 64 hex.
    pub token: MemberSecret,
    /// The digest of the partner's card; `None` on a link of ours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// On a link of ours: the DAO key its card names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The seat that made or imported it.
    pub by: MemberId,
    /// Its clock, unix seconds.
    pub at: u64,
    /// The seat's signature.
    pub sig: String,
}

/// A seat's latest attempt to deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    /// The attempt.
    pub k: u32,
    /// The seat's clock, unix seconds.
    pub at: u64,
}

/// What one seat holds and did under a root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DipMark {
    /// The [`DipRecord::root`] it is about.
    pub root: String,
    /// The seat.
    pub by: MemberId,
    /// Counts this seat's marks on the root.
    pub n: u64,
    /// It holds everything.
    pub stored: bool,
    /// Its latest attempt to deliver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<Sent>,
    /// It released the message.
    pub released: bool,
    /// The newest generation it holds a key share of, 0 for none.
    pub held_gen: u32,
    /// The seat's signature.
    pub sig: String,
}

/// Any record of Diplomacy's store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DipRecord {
    /// The parts of a message put to the vote.
    Content(DipContent),
    /// A signed statement of ours.
    Statement(DipStatement),
    /// A partner's statement.
    Inbound(Inbound),
    /// Through which seat it arrived.
    Arrival(Arrival),
    /// A receipt.
    Receipt(Receipt),
    /// An inbox secret.
    InboxKey(InboxKey),
    /// An invitation's token.
    Invite(Invite),
    /// A seat's own state of a root.
    Mark(DipMark),
    /// What a partner's builds can take.
    Abilities(PartnerAbilities),
    /// A partner's logo.
    Logo(PartnerLogo),
}

/// The preimage of [`message_version`].
#[must_use]
pub fn message_version_bytes(rid: &str, c: &DipContent, digest: &str) -> Vec<u8> {
    let mut out = tagged("molt-dip-version-v2");
    put_all(&mut out, &[rid, &c.peer, &c.id, c.reply_to.as_deref().unwrap_or_default(), &c.salt, digest, &c.by]);
    put_u64(&mut out, c.at);
    out
}

/// What a message block names its content by: all of it but the seat's
/// signature, or two seats could hold it under two names.
#[must_use]
pub fn message_version(rid: &str, c: &DipContent, digest: &str) -> String {
    sha256_hex(&message_version_bytes(rid, c, digest))
}

/// The root of an epoch's inbox secret: a summary row takes 32 bytes.
#[must_use]
pub fn inbox_root(epoch: u32) -> String {
    let mut out = tagged("molt-dip-inbox-root-v1");
    put_u64(&mut out, u64::from(epoch));
    sha256_hex(&out)
}

/// The root of an invitation; it does not give the token away.
#[must_use]
pub fn invite_root(token: &MemberSecret) -> String {
    let mut out = tagged("molt-dip-invite-root-v1");
    put_bytes(&mut out, token.0.as_bytes());
    sha256_hex(&out)
}

/// The root of what is known of a partner beside its statements.
#[must_use]
pub fn beside_root(peer: &str) -> String {
    let mut out = tagged("molt-dip-beside-root-v1");
    put_bytes(&mut out, peer.as_bytes());
    sha256_hex(&out)
}

/// What a message with files is signed as: the digest of its parts and the
/// key of its files, so that nobody hands two receivers different keys.
#[must_use]
pub fn files_digest(content: &str, key: &[u8; 32]) -> String {
    let mut out = tagged("molt-dip-files-v1");
    put_all(&mut out, &[content, &sha256_hex(key)]);
    sha256_hex(&out)
}

fn statement_of(stmt: &str) -> Result<Statement, String> {
    let bytes = hex::decode(stmt).map_err(|_| "stmt: not hex".to_string())?;
    let s = Statement::from_bytes(&bytes)?;
    if hex::encode(&bytes) != stmt {
        return Err("stmt: not lowercase hex".to_string());
    }
    Ok(s)
}

impl DipContent {
    /// The version its fields give; the message block names it.
    #[must_use]
    pub fn derived_version(&self, rid: &str) -> String {
        self.derived_version_of(rid, &content_digest(self.text.as_ref(), self.json.as_ref(), &self.files))
    }

    /// Whether it wins over `other` of the same version: its seat can sign one
    /// text in more than one way. Both must be verified first.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        self.sig < other.sig
    }

    /// The same for a cut copy, whose parts have this [`content_digest`].
    #[must_use]
    pub fn derived_version_of(&self, rid: &str, digest: &str) -> String {
        message_version(rid, self, digest)
    }

    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-content-v1");
        put_all(&mut out, &[rid, &self.id, &self.peer, self.reply_to.as_deref().unwrap_or_default(), &self.salt]);
        put_parts(&mut out, self.text.as_ref(), self.json.as_ref(), &self.files);
        put_bytes(&mut out, self.by.as_bytes());
        put_u64(&mut out, self.at);
        out
    }
}

impl DipStatement {
    /// The statement.
    ///
    /// # Errors
    /// The bytes are none.
    pub fn statement(&self) -> Result<Statement, String> {
        statement_of(&self.stmt)
    }

    /// Whether it wins over `other` with the same statement and key. Both
    /// must be verified first.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        self.sig < other.sig
    }
}

impl Inbound {
    /// The statement.
    ///
    /// # Errors
    /// The bytes are none.
    pub fn statement(&self) -> Result<Statement, String> {
        statement_of(&self.stmt)
    }

    /// Whether it wins over `other` with the same statement: one statement
    /// can carry several valid signatures. Both must be verified first.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        (&self.sig, &self.new_sig) < (&other.sig, &other.new_sig)
    }
}

impl Arrival {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-arrival-v1");
        put_all(&mut out, &[rid, &self.digest, &self.via]);
        put_u64(&mut out, self.at);
        put_bytes(&mut out, self.invite.as_deref().unwrap_or_default().as_bytes());
        out
    }

    /// Which of them stay where not all have room: the latest, so that nobody
    /// ends a statement's time early, and those by a link first.
    #[must_use]
    pub fn rank(&self) -> impl Ord + '_ {
        (self.invite.is_some(), self.at, &self.via, &self.sig)
    }

    /// Whether it wins over `other` for the same statement.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        self.rank() > other.rank()
    }
}

impl Receipt {
    /// Whether it wins over `other` for the same statement and side. Both
    /// must be verified first.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        self.sig < other.sig
    }
}

impl InboxKey {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-inbox-key-v1");
        put_bytes(&mut out, rid.as_bytes());
        put_u64(&mut out, u64::from(self.epoch));
        put_all(&mut out, &[&self.secret.0, &self.basis, &self.by]);
        out
    }

    /// Whether it wins over `other` of the same epoch and seat.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        (&self.secret.0, &self.sig) < (&other.secret.0, &other.sig)
    }
}

impl Invite {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-invite-v1");
        let of = |s: &Option<String>| s.clone().unwrap_or_default();
        put_all(&mut out, &[rid, &self.token.0, &of(&self.card), &of(&self.key), &self.by]);
        put_u64(&mut out, self.at);
        out
    }
}

impl PartnerAbilities {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-abilities-v1");
        put_all(&mut out, &[rid, &self.peer, &self.via]);
        put_u64(&mut out, u64::from(self.card));
        put_u64(&mut out, u64::from(self.at));
        put_count(&mut out, self.names.len());
        self.names.iter().for_each(|n| put_bytes(&mut out, n.as_bytes()));
        out
    }

    /// Whether it replaces `other` of the same partner: the partner's card
    /// says which is newer, then its clock. Never the arrival.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let said = |a: &Self| (a.card, a.at, a.names.clone());
        // the same said twice is one record: the lowest seat's
        said(self).cmp(&said(other)).then_with(|| (&other.via, &other.sig).cmp(&(&self.via, &self.sig))).is_gt()
    }
}

impl PartnerLogo {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-logo-v1");
        put_all(&mut out, &[rid, &self.peer, &self.card, &self.via]);
        put_parts(&mut out, None, None, std::slice::from_ref(&self.file));
        out
    }

    /// Whether it wins over `other` of the same seat for the same card.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        (&self.via, &self.sig) < (&other.via, &other.sig)
    }
}

impl DipMark {
    /// What the seat signs.
    #[must_use]
    pub fn signed_bytes(&self, rid: &str) -> Vec<u8> {
        let mut out = tagged("molt-dip-rec-mark-v1");
        put_all(&mut out, &[rid, &self.root, &self.by]);
        put_u64(&mut out, self.n);
        out.push(u8::from(self.stored));
        put_count(&mut out, usize::from(self.sent.is_some()));
        if let Some(s) = &self.sent {
            put_u64(&mut out, u64::from(s.k));
            put_u64(&mut out, s.at);
        }
        out.push(u8::from(self.released));
        put_u64(&mut out, u64::from(self.held_gen));
        out
    }

    /// Which of them stay where not all have room: the latest attempts.
    #[must_use]
    pub fn rank(&self) -> impl Ord + '_ {
        (self.sent.map(|s| s.at), &self.by)
    }

    /// Whether it replaces `other` of the same seat and root.
    #[must_use]
    pub fn beats(&self, other: &Self) -> bool {
        let rank = |m: &Self| (m.n, m.signed_bytes(""), m.sig.clone());
        rank(self) > rank(other)
    }
}

impl DipRecord {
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

    /// The record's hash, 64 hex.
    #[must_use]
    pub fn hash(&self, rid: &str) -> String {
        sha256_hex(&record_hash_bytes(rid, &self.to_bytes()))
    }

    /// What the record belongs to, 64 hex: its row in a summary.
    ///
    /// # Errors
    /// The record holds no statement.
    pub fn root(&self) -> Result<String, String> {
        Ok(match self {
            Self::Content(c) => c.id.clone(),
            Self::Statement(s) => s.statement()?.reference(),
            Self::Inbound(i) => i.statement()?.digest(),
            Self::Arrival(Arrival { digest, .. }) | Self::Receipt(Receipt { digest, .. }) => digest.clone(),
            Self::InboxKey(k) => inbox_root(k.epoch),
            Self::Invite(i) => invite_root(&i.token),
            Self::Mark(m) => m.root.clone(),
            Self::Abilities(PartnerAbilities { peer, .. }) | Self::Logo(PartnerLogo { peer, .. }) => beside_root(peer),
        })
    }

    /// The shape, the sizes and what the record derives from itself.
    /// Signatures are the caller's.
    ///
    /// # Errors
    /// The first fault, one line.
    pub fn check(&self) -> Result<(), String> {
        match self {
            Self::Content(c) => {
                message_ids_ok(&c.id, c.reply_to.as_deref())?;
                hex_ok("peer", &c.peer, 16)?;
                hex_ok("salt", &c.salt, 64)?;
                seat_ok("by", &c.by, &c.sig)?;
                parts_ok(c.text.as_ref(), c.json.as_ref(), &c.files)?;
            }
            Self::Statement(s) => {
                if !s.statement()?.signers().contains(&s.key.as_str()) {
                    return Err("key: not a signer".to_string());
                }
                hex_ok("sig", &s.sig, 128)?;
            }
            Self::Inbound(i) => check_inbound(i)?,
            Self::Arrival(a) => {
                hex_ok("digest", &a.digest, 64)?;
                a.invite.as_ref().map_or(Ok(()), |i| hex_ok("invite", i, 64))?;
                seat_ok("via", &a.via, &a.sig)?;
            }
            Self::Receipt(r) => {
                hex_ok("digest", &r.digest, 64)?;
                hex_ok("sig", &r.sig, 128)?;
            }
            Self::InboxKey(k) => {
                hex_ok("secret", &k.secret.0, 64)?;
                hex_ok("basis", &k.basis, 64)?;
                seat_ok("by", &k.by, &k.sig)?;
            }
            Self::Invite(i) => {
                hex_ok("token", &i.token.0, 64)?;
                match (&i.card, &i.key) {
                    (Some(c), None) => hex_ok("card", c, 64)?,
                    (None, Some(k)) => hex_ok("key", k, 64)?,
                    _ => return Err("invite: a card or a key".to_string()),
                }
                seat_ok("by", &i.by, &i.sig)?;
            }
            Self::Mark(m) => {
                hex_ok("root", &m.root, 64)?;
                seat_ok("by", &m.by, &m.sig)?;
            }
            Self::Abilities(a) => {
                hex_ok("peer", &a.peer, 16)?;
                abilities_ok(&a.names)?;
                seat_ok("via", &a.via, &a.sig)?;
            }
            Self::Logo(l) => {
                hex_ok("peer", &l.peer, 16)?;
                hex_ok("card", &l.card, 64)?;
                if l.file.name.0 != LOGO_NAME || l.file.mime.0 != LOGO_MIME || l.file.size > LOGO_MAX {
                    return Err(format!("logo: at most {LOGO_MAX} bytes, unnamed"));
                }
                files_ok(std::slice::from_ref(&l.file), 0)?;
                seat_ok("via", &l.via, &l.sig)?;
            }
        }
        if self.to_bytes().len() > RECORD_MAX {
            return Err(format!("record: at most {RECORD_MAX} bytes"));
        }
        Ok(())
    }
}

/// # Errors
/// Too many names, one of a wrong form, or not ascending.
pub fn abilities_ok(names: &[String]) -> Result<(), String> {
    let ok = |n: &String| (1..=ABILITY_LEN_MAX).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_graphic());
    if names.len() > ABILITIES_MAX || !names.iter().all(ok) || !names.windows(2).all(|w| w[0] < w[1]) {
        return Err("abilities: malformed".to_string());
    }
    Ok(())
}

fn check_inbound(i: &Inbound) -> Result<(), String> {
    let stmt = i.statement()?;
    hex_ok("sig", &i.sig, 128)?;
    i.new_sig.as_ref().map_or(Ok(()), |s| hex_ok("new_sig", s, 128))?;
    if i.new_sig.is_some() != matches!(stmt.said(), Said::Rekey { .. }) {
        return Err("new_sig: on a rekey only".to_string());
    }
    match stmt.said() {
        Said::Message { content, .. } => {
            parts_ok(i.text.as_ref(), i.json.as_ref(), &i.files)?;
            let parts = content_digest(i.text.as_ref(), i.json.as_ref(), &i.files);
            let signed = match &i.key {
                None if i.files.is_empty() => parts,
                Some(k) if !i.files.is_empty() => {
                    hex_ok("key", &k.0, 64)?;
                    let mut key = [0; 32];
                    hex::decode_to_slice(&k.0, &mut key).map_err(|_| "key: not hex".to_string())?;
                    files_digest(&parts, &key)
                }
                _ => return Err("key: with files, and only then".to_string()),
            };
            if signed != *content {
                return Err("content: does not match the statement".to_string());
            }
        }
        // it is a `receipt` record
        Said::Receipt { .. } => return Err("stmt: a receipt".to_string()),
        _ if i.text.is_some() || i.json.is_some() || !i.files.is_empty() || i.key.is_some() => return Err("content: on a message only".to_string()),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;
