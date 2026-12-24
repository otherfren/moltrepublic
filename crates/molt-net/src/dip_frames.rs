// SPDX-License-Identifier: GPL-3.0-or-later

//! The control frames of the DAO key (`docs_archive/diplomacy/diplomacy.md`): its generation
//! and its signing sessions. Ephemeral and MLS-authenticated: the seat a frame
//! is from is the MLS sender, never a field.
//!
//! ```text
//! beat    = tag le64(init) le32(gen) opt(challenge) u8(k) k*closed opt(start) opt(seen)
//! start   = le16(starter) salt le16(k) k*(le16(seat) challenge)
//! seen    = run le16(n) n*(round1 16 ‖ transcript 16 ‖ attested u8)
//! round1  = tag run bytes          attest = tag run bytes
//! round2  = tag run le16(k) k*(le16(to) le16(len) bytes)
//! ask     = tag session kind u8 le32(gen) reference digest
//! commit, package, share = tag bytes
//! ```
//!
//! Hashes are 32 bytes, `opt` is a 0 or 1 byte before the value, sets ascend.
//! These bytes are live from v0.2.0 on: a change takes a new tag.
//! The byte strings are `molt-daokey`'s layouts, judged there.
//!
//! **Not wired in:** the control table does not parse these tags yet.

use std::collections::{BTreeMap, BTreeSet};

/// A hash, nonce or challenge.
pub type Hash = [u8; 32];

/// What a seat knows of a generation's runs.
pub const KEY_BEAT_TAG: &[u8] = b"\0molt-dkbeat-v1";
/// Round 1.
pub const KEY_ROUND1_TAG: &[u8] = b"\0molt-dkr1-v1";
/// Round 2.
pub const KEY_ROUND2_TAG: &[u8] = b"\0molt-dkr2-v1";
/// A seat's attestation.
pub const KEY_ATTEST_TAG: &[u8] = b"\0molt-dkatt-v1";
/// Opens a signing session.
pub const SIGN_ASK_TAG: &[u8] = b"\0molt-dsask-v1";
/// A seat's commitment.
pub const SIGN_COMMIT_TAG: &[u8] = b"\0molt-dscom-v1";
/// The session's signers.
pub const SIGN_PACKAGE_TAG: &[u8] = b"\0molt-dspkg-v1";
/// A seat's signature share.
pub const SIGN_SHARE_TAG: &[u8] = b"\0molt-dsshr-v1";
/// The eight tags, for the disjointness checks.
pub const DIP_TAGS: [&[u8]; 8] = [
    KEY_BEAT_TAG,
    KEY_ROUND1_TAG,
    KEY_ROUND2_TAG,
    KEY_ATTEST_TAG,
    SIGN_ASK_TAG,
    SIGN_COMMIT_TAG,
    SIGN_PACKAGE_TAG,
    SIGN_SHARE_TAG,
];

/// The most seats (`rule_n` is a `u8`).
pub const SEATS_MAX: usize = 255;
/// The most closed runs one vote counts.
pub const CLOSED_MAX: usize = 16;
/// The longest round-1 frame: 255 points and the rest.
pub const ROUND1_MAX: usize = 10 * 1024;
/// The longest sealed share.
pub const SEAL_MAX: usize = 256;
/// The longest attestation, commitment or signature share.
pub const SMALL_MAX: usize = 512;
/// The longest package: 255 signers of 74 bytes and the rest.
pub const PACKAGE_MAX: usize = 20 * 1024;

const ROW_LEN: usize = 33;

/// Why a plaintext is not a usable frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DipFrameError {
    /// None of the eight tags.
    #[error("not a DAO key frame")]
    NotThisFrame,
    /// Tagged, but not the frame.
    #[error("malformed DAO key frame")]
    Malformed,
    /// More than the frame can carry.
    #[error("too much for a DAO key frame")]
    TooMuch,
    /// Outside 1 to [`SEATS_MAX`].
    #[error("not a seat: {0}")]
    BadSeat(u16),
}

/// What a run's nonce is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStart {
    /// Who started it, as an order among runs. Proves nothing.
    pub starter: u16,
    /// 32 random bytes.
    pub salt: Hash,
    /// The challenges of seats that lost their store.
    pub fresh: BTreeMap<u16, Hash>,
}

/// What the sender has of one seat in a run; zeros: nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeenRow {
    /// Of the round-1 frame.
    pub round1: [u8; 16],
    /// The start of the transcript hash the seat dealt under.
    pub transcript: [u8; 16],
    /// Its attestation is here.
    pub attested: bool,
}

/// What the sender has of a run, one row per seat in founding order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The run's hash.
    pub run: Hash,
    /// The rows.
    pub rows: Vec<SeenRow>,
}

/// What a seat knows of a generation's runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBeat {
    /// The deciding proposal.
    pub init: u64,
    /// The generation.
    pub gen: u32,
    /// The sender lost its store: it joins only a run that holds this.
    pub challenge: Option<Hash>,
    /// Runs that cannot finish any more.
    pub closed: BTreeSet<Hash>,
    /// The run the sender is in.
    pub start: Option<KeyStart>,
    /// What it has of it.
    pub seen: Option<Seen>,
}

/// What a session signs. The signer rebuilds the statement itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignKind {
    /// The DAO's card.
    Card,
    /// Confirms a contact.
    Confirm,
    /// A message.
    Message,
    /// A size limit.
    Limit,
    /// The end of a connection.
    Separate,
    /// The handover to a new key.
    Rekey,
    /// Acknowledges a partner's statement.
    Receipt,
}

const KINDS: [SignKind; 7] = [
    SignKind::Card,
    SignKind::Confirm,
    SignKind::Message,
    SignKind::Limit,
    SignKind::Separate,
    SignKind::Rekey,
    SignKind::Receipt,
];

/// Asks for a signature; the sender coordinates the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignAsk {
    /// 30 random bytes and the coordinator's seat, le16: no other seat may
    /// open it.
    pub session: Hash,
    /// The statement's kind.
    pub kind: SignKind,
    /// The key generation that signs.
    pub gen: u32,
    /// The statement's reference.
    pub reference: Hash,
    /// `molt_daokey::digest` of the statement.
    pub digest: Hash,
}

/// One frame.
#[derive(Clone, PartialEq, Eq)]
pub enum DipFrame {
    /// What the sender knows of the runs.
    Beat(KeyBeat),
    /// Round 1 of a run.
    Round1(Hash, Vec<u8>),
    /// Round 2 of a run, by recipient.
    Round2(Hash, BTreeMap<u16, Vec<u8>>),
    /// An attestation of a run.
    Attest(Hash, Vec<u8>),
    /// Opens a session.
    Ask(SignAsk),
    /// A commitment.
    Commit(Vec<u8>),
    /// A package.
    Package(Vec<u8>),
    /// A signature share.
    Share(Vec<u8>),
}

impl std::fmt::Debug for DipFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, len) = match self {
            Self::Beat(b) => return b.fmt(f),
            Self::Ask(a) => return a.fmt(f),
            Self::Round1(_, b) => ("Round1", b.len()),
            Self::Round2(_, b) => ("Round2", b.len()),
            Self::Attest(_, b) => ("Attest", b.len()),
            Self::Commit(b) => ("Commit", b.len()),
            Self::Package(b) => ("Package", b.len()),
            Self::Share(b) => ("Share", b.len()),
        };
        write!(f, "{name}({len})")
    }
}

fn le16(n: usize) -> Result<[u8; 2], DipFrameError> {
    u16::try_from(n).map(u16::to_le_bytes).map_err(|_| DipFrameError::TooMuch)
}

fn within(n: usize, max: usize) -> Result<(), DipFrameError> {
    if (1..=max).contains(&n) {
        Ok(())
    } else {
        Err(DipFrameError::TooMuch)
    }
}

impl KeyStart {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), DipFrameError> {
        if self.fresh.len() > SEATS_MAX {
            return Err(DipFrameError::TooMuch);
        }
        out.extend_from_slice(&le_seat(self.starter)?);
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&le16(self.fresh.len())?);
        for (seat, challenge) in &self.fresh {
            out.extend_from_slice(&le_seat(*seat)?);
            out.extend_from_slice(challenge);
        }
        Ok(())
    }

    fn take(r: &mut &[u8]) -> Option<Self> {
        let (starter, salt, k) = (seat(r)?, take(r)?, count(r)?);
        let mut fresh = BTreeMap::new();
        for _ in 0..k {
            let at = ascending(seat(r)?, fresh.last_key_value().map(|(s, _)| *s))?;
            fresh.insert(at, take(r)?);
        }
        Some(Self { starter, salt, fresh })
    }

    /// The layout alone, for the seat's own store.
    ///
    /// # Errors
    /// More challenges than seats, or no seat's number.
    pub fn encode(&self) -> Result<Vec<u8>, DipFrameError> {
        let mut out = Vec::new();
        self.put(&mut out)?;
        Ok(out)
    }

    /// The strict inverse of [`Self::encode`].
    #[must_use]
    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        let start = Self::take(&mut bytes)?;
        bytes.is_empty().then_some(start)
    }
}

impl KeyBeat {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), DipFrameError> {
        out.extend_from_slice(&self.init.to_le_bytes());
        out.extend_from_slice(&self.gen.to_le_bytes());
        out.push(u8::from(self.challenge.is_some()));
        out.extend(self.challenge.iter().flatten());
        if self.closed.len() > CLOSED_MAX {
            return Err(DipFrameError::TooMuch);
        }
        out.push(u8::try_from(self.closed.len()).map_err(|_| DipFrameError::TooMuch)?);
        out.extend(self.closed.iter().flatten());
        out.push(u8::from(self.start.is_some()));
        if let Some(start) = &self.start {
            start.put(out)?;
        }
        out.push(u8::from(self.seen.is_some()));
        if let Some(seen) = &self.seen {
            within(seen.rows.len(), SEATS_MAX)?;
            out.extend_from_slice(&seen.run);
            out.extend_from_slice(&le16(seen.rows.len())?);
            for row in &seen.rows {
                out.extend_from_slice(&row.round1);
                out.extend_from_slice(&row.transcript);
                out.push(u8::from(row.attested));
            }
        }
        Ok(())
    }

    fn take(r: &mut &[u8]) -> Option<Self> {
        let init = u64::from_le_bytes(take(r)?);
        let gen = u32::from_le_bytes(take(r)?);
        let challenge = if flag(r)? { Some(take(r)?) } else { None };
        let [k] = take(r)?;
        if usize::from(k) > CLOSED_MAX {
            return None;
        }
        let mut closed = BTreeSet::new();
        for _ in 0..k {
            closed.insert(ascending(take(r)?, closed.last().copied())?);
        }
        let start = if flag(r)? { Some(KeyStart::take(r)?) } else { None };
        let seen = if flag(r)? { Some(take_seen(r)?) } else { None };
        Some(Self { init, gen, challenge, closed, start, seen })
    }
}

fn take_seen(r: &mut &[u8]) -> Option<Seen> {
    let (run, n) = (take(r)?, count(r)?);
    if n == 0 || r.len() != n * ROW_LEN {
        return None;
    }
    let row = |r: &mut &[u8]| Some(SeenRow { round1: take(r)?, transcript: take(r)?, attested: flag(r)? });
    Some(Seen { run, rows: (0..n).map(|_| row(r)).collect::<Option<_>>()? })
}

fn take<const N: usize>(r: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = r.split_first_chunk::<N>()?;
    *r = rest;
    Some(*head)
}

fn flag(r: &mut &[u8]) -> Option<bool> {
    match take(r)? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

/// A count of seats.
fn count(r: &mut &[u8]) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(take(r)?))).filter(|n| *n <= SEATS_MAX)
}

fn is_seat(seat: u16) -> bool {
    (1..=SEATS_MAX).contains(&usize::from(seat))
}

fn seat(r: &mut &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(take(r)?)).filter(|s| is_seat(*s))
}

fn le_seat(seat: u16) -> Result<[u8; 2], DipFrameError> {
    if is_seat(seat) {
        Ok(seat.to_le_bytes())
    } else {
        Err(DipFrameError::BadSeat(seat))
    }
}

/// One set has one encoding.
fn ascending<T: PartialOrd>(next: T, last: Option<T>) -> Option<T> {
    last.map_or(true, |l| l < next).then_some(next)
}

fn sized(bytes: &[u8], max: usize) -> Option<Vec<u8>> {
    within(bytes.len(), max).ok()?;
    Some(bytes.to_vec())
}

fn take_seals(r: &mut &[u8]) -> Option<BTreeMap<u16, Vec<u8>>> {
    let k = count(r).filter(|k| *k > 0)?;
    let mut out: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    for _ in 0..k {
        let to = ascending(seat(r)?, out.last_key_value().map(|(s, _)| *s))?;
        let len = usize::from(u16::from_le_bytes(take(r)?));
        let (seal, rest) = r.split_at_checked(len)?;
        *r = rest;
        out.insert(to, sized(seal, SEAL_MAX)?);
    }
    Some(out)
}

fn take_ask(r: &mut &[u8]) -> Option<SignAsk> {
    let session = take(r)?;
    let [kind] = take(r)?;
    Some(SignAsk {
        session,
        kind: *KINDS.get(usize::from(kind).checked_sub(1)?)?,
        gen: u32::from_le_bytes(take(r)?),
        reference: take(r)?,
        digest: take(r)?,
    })
}

impl DipFrame {
    /// The plaintext.
    ///
    /// # Errors
    /// [`DipFrameError::TooMuch`] or [`DipFrameError::BadSeat`]: the reader
    /// would refuse it.
    pub fn to_frame(&self) -> Result<Vec<u8>, DipFrameError> {
        let tagged = |tag: &[u8], run: &[u8], bytes: &[u8], max: usize| {
            within(bytes.len(), max)?;
            Ok([tag, run, bytes].concat())
        };
        match self {
            Self::Beat(b) => {
                let mut out = KEY_BEAT_TAG.to_vec();
                b.put(&mut out)?;
                Ok(out)
            }
            Self::Round1(run, b) => tagged(KEY_ROUND1_TAG, run, b, ROUND1_MAX),
            Self::Attest(run, b) => tagged(KEY_ATTEST_TAG, run, b, SMALL_MAX),
            Self::Commit(b) => tagged(SIGN_COMMIT_TAG, &[], b, SMALL_MAX),
            Self::Package(b) => tagged(SIGN_PACKAGE_TAG, &[], b, PACKAGE_MAX),
            Self::Share(b) => tagged(SIGN_SHARE_TAG, &[], b, SMALL_MAX),
            Self::Round2(run, seals) => {
                within(seals.len(), SEATS_MAX)?;
                let mut out = [KEY_ROUND2_TAG, run].concat();
                out.extend_from_slice(&le16(seals.len())?);
                for (to, seal) in seals {
                    within(seal.len(), SEAL_MAX)?;
                    out.extend_from_slice(&le_seat(*to)?);
                    out.extend_from_slice(&le16(seal.len())?);
                    out.extend_from_slice(seal);
                }
                Ok(out)
            }
            Self::Ask(a) => {
                let mut out = [SIGN_ASK_TAG, &a.session].concat();
                let code = KINDS.iter().position(|k| *k == a.kind).map_or(0, |i| i + 1);
                out.push(u8::try_from(code).map_err(|_| DipFrameError::TooMuch)?);
                out.extend_from_slice(&a.gen.to_le_bytes());
                out.extend_from_slice(&a.reference);
                out.extend_from_slice(&a.digest);
                Ok(out)
            }
        }
    }

    /// Parses a decrypted plaintext: exactly the bytes [`Self::to_frame`]
    /// writes, lengths judged before anything is copied.
    ///
    /// # Errors
    /// See [`DipFrameError`].
    pub fn from_frame(plaintext: &[u8]) -> Result<Self, DipFrameError> {
        let (tag, mut r) = DIP_TAGS
            .iter()
            .find_map(|t| Some((*t, plaintext.strip_prefix(*t)?)))
            .ok_or(DipFrameError::NotThisFrame)?;
        Self::body(tag, &mut r).filter(|_| r.is_empty()).ok_or(DipFrameError::Malformed)
    }

    fn body(tag: &[u8], r: &mut &[u8]) -> Option<Self> {
        let rest = |r: &mut &[u8], max| sized(std::mem::take(r), max);
        match tag {
            KEY_BEAT_TAG => KeyBeat::take(r).map(Self::Beat),
            KEY_ROUND1_TAG => Some(Self::Round1(take(r)?, rest(r, ROUND1_MAX)?)),
            KEY_ROUND2_TAG => Some(Self::Round2(take(r)?, take_seals(r)?)),
            KEY_ATTEST_TAG => Some(Self::Attest(take(r)?, rest(r, SMALL_MAX)?)),
            SIGN_ASK_TAG => take_ask(r).map(Self::Ask),
            SIGN_COMMIT_TAG => rest(r, SMALL_MAX).map(Self::Commit),
            SIGN_PACKAGE_TAG => rest(r, PACKAGE_MAX).map(Self::Package),
            SIGN_SHARE_TAG => rest(r, SMALL_MAX).map(Self::Share),
            _ => None,
        }
    }
}
