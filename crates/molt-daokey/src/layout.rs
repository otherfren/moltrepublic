// SPDX-License-Identifier: GPL-3.0-or-later
//! The byte layouts. `L(x)` is `le32(len) ‖ x`:
//!
//! ```text
//! public     = L(tag) le16(t) le16(n) L(group key) n * L(public share)
//! commitment = L(tag) L(session) L(digest) L(hiding) L(binding)
//! package    = L(tag) L(session) L(digest) le32(k) k * (le16(seat) L(hiding) L(binding))
//! share      = L(tag) L(session) L(package hash) L(scalar)
//! signature  = L(tag) L(R ‖ s)
//! ```
//!
//! Commitments and shares carry no seat: it is the authenticated sender.

use std::collections::BTreeMap;

use frost_ed25519::keys::VerifyingShare;
use frost_ed25519::round2::SignatureShare;
use molt_core::{put_bytes, put_count};
use sha2::{Digest, Sha256};

use crate::DaoKeyError;

const PUBLIC_TAG: &[u8] = b"molt-dao-public-v1";
const COMMIT_TAG: &[u8] = b"molt-dao-commit-v1";
const PACKAGE_TAG: &[u8] = b"molt-dao-package-v1";
const PACKAGE_HASH_TAG: &[u8] = b"molt-dao-package-hash-v1";
const SHARE_TAG: &[u8] = b"molt-dao-share-v1";
const SIG_TAG: &[u8] = b"molt-dao-sig-v1";

/// The most seats a group has (`rule_n` is a `u8`).
pub const MAX_SEATS: u16 = 255;

/// `L(32 bytes)`.
pub(crate) const FIELD: usize = 4 + 32;

pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8], tag: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Self(bytes);
        r.tag(tag)?;
        Ok(r)
    }

    pub(crate) fn tag(&mut self, tag: &[u8]) -> Result<(), DaoKeyError> {
        if self.any()? == tag {
            Ok(())
        } else {
            Err(DaoKeyError::Layout("tag"))
        }
    }

    /// `L(any length)`.
    pub(crate) fn any(&mut self) -> Result<&'a [u8], DaoKeyError> {
        let len = usize::try_from(self.u32()?).map_err(|_| DaoKeyError::Layout("length"))?;
        self.take(len)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DaoKeyError> {
        if self.0.len() < n {
            return Err(DaoKeyError::Layout("length"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], DaoKeyError> {
        self.take(N)?.try_into().map_err(|_| DaoKeyError::Layout("length"))
    }

    pub(crate) fn u16(&mut self) -> Result<u16, DaoKeyError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, DaoKeyError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// `L(N bytes)`.
    pub(crate) fn field<const N: usize>(&mut self) -> Result<[u8; N], DaoKeyError> {
        if usize::try_from(self.u32()?).ok() != Some(N) {
            return Err(DaoKeyError::Layout("length"));
        }
        self.array()
    }

    /// Exactly `n` bytes are left.
    pub(crate) fn left(&self, n: usize) -> Result<(), DaoKeyError> {
        if self.0.len() == n {
            Ok(())
        } else {
            Err(DaoKeyError::Layout("length"))
        }
    }
}

/// `SHA-256(L(tag) L(bytes))`, without a copy of `bytes`. The caller bounds them.
pub(crate) fn tagged_hash(tag: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    for field in [tag, bytes] {
        h.update(u32::try_from(field.len()).expect("bounded").to_le_bytes());
        h.update(field);
    }
    h.finalize().into()
}

/// A canonical point of prime order, not the identity.
pub(crate) fn point(b: [u8; 32]) -> Result<[u8; 32], DaoKeyError> {
    match VerifyingShare::deserialize(&b).and_then(|p| p.serialize()) {
        Ok(back) if back == b => Ok(b),
        _ => Err(DaoKeyError::Layout("point")),
    }
}

/// A canonical scalar.
fn scalar(b: [u8; 32]) -> Result<[u8; 32], DaoKeyError> {
    match SignatureShare::deserialize(&b) {
        Ok(s) if s.serialize() == b => Ok(b),
        _ => Err(DaoKeyError::Layout("scalar")),
    }
}

/// A group's public side: threshold, group key, one public share per seat
/// (seats count from 1). [`Self::of_commitment`] gives shares of one polynomial
/// under the group key; [`Self::new`] and [`Self::decode`] do not check that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupPublic {
    t: u16,
    key: [u8; 32],
    shares: Vec<[u8; 32]>,
}

impl GroupPublic {
    /// `shares[i]` is seat `i + 1`'s public share.
    pub fn new(t: u16, key: [u8; 32], shares: Vec<[u8; 32]>) -> Result<Self, DaoKeyError> {
        check_threshold(t, u16::try_from(shares.len()).map_err(|_| DaoKeyError::Threshold)?)?;
        let key = point(key).map_err(|_| DaoKeyError::GroupKey)?;
        for s in &shares {
            point(*s)?;
        }
        Ok(Self { t, key, shares })
    }

    /// The threshold.
    #[must_use]
    pub fn t(&self) -> u16 {
        self.t
    }

    /// The seat count.
    #[must_use]
    pub fn n(&self) -> u16 {
        u16::try_from(self.shares.len()).expect("at most MAX_SEATS")
    }

    /// The Ed25519 public key.
    #[must_use]
    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    /// The seat's public share.
    pub fn share(&self, seat: u16) -> Result<&[u8; 32], DaoKeyError> {
        usize::from(seat)
            .checked_sub(1)
            .and_then(|i| self.shares.get(i))
            .ok_or(DaoKeyError::Seat(seat))
    }

    /// The layout.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, PUBLIC_TAG);
        out.extend_from_slice(&self.t.to_le_bytes());
        out.extend_from_slice(&self.n().to_le_bytes());
        put_bytes(&mut out, &self.key);
        for s in &self.shares {
            put_bytes(&mut out, s);
        }
        out
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, PUBLIC_TAG)?;
        let (t, n) = (r.u16()?, r.u16()?);
        check_threshold(t, n)?;
        let key = r.field()?;
        r.left(usize::from(n) * FIELD)?;
        let shares = (0..n).map(|_| r.field()).collect::<Result<_, _>>()?;
        Self::new(t, key, shares)
    }
}

pub(crate) fn check_threshold(t: u16, n: u16) -> Result<(), DaoKeyError> {
    if t >= 2 && t <= n && n <= MAX_SEATS {
        Ok(())
    } else {
        Err(DaoKeyError::Threshold)
    }
}

/// The two nonce points of one seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Points {
    pub(crate) hiding: [u8; 32],
    pub(crate) binding: [u8; 32],
}

impl Points {
    fn put(&self, out: &mut Vec<u8>) {
        put_bytes(out, &self.hiding);
        put_bytes(out, &self.binding);
    }

    fn take(r: &mut Reader<'_>) -> Result<Self, DaoKeyError> {
        Ok(Self { hiding: point(r.field()?)?, binding: point(r.field()?)? })
    }
}

/// Round 1: a seat's commitment for one session and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commitment {
    pub(crate) session: [u8; 32],
    pub(crate) digest: [u8; 32],
    pub(crate) points: Points,
}

impl Commitment {
    /// The session.
    #[must_use]
    pub fn session(&self) -> &[u8; 32] {
        &self.session
    }

    /// The message's [`digest`](crate::digest).
    #[must_use]
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// The layout.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, COMMIT_TAG);
        put_bytes(&mut out, &self.session);
        put_bytes(&mut out, &self.digest);
        self.points.put(&mut out);
        out
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, COMMIT_TAG)?;
        r.left(4 * FIELD)?;
        Ok(Self { session: r.field()?, digest: r.field()?, points: Points::take(&mut r)? })
    }
}

/// Round 2: the signers of a session and their commitments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub(crate) session: [u8; 32],
    pub(crate) digest: [u8; 32],
    pub(crate) signers: BTreeMap<u16, Points>,
}

impl Package {
    /// The package of these commitments, keyed by the seat that sent each.
    pub fn new(commitments: &BTreeMap<u16, Commitment>) -> Result<Self, DaoKeyError> {
        let first = commitments.values().next().ok_or(DaoKeyError::TooFew)?;
        let (session, digest) = (first.session, first.digest);
        let mut signers = BTreeMap::new();
        for (seat, c) in commitments {
            if !(1..=MAX_SEATS).contains(seat) {
                return Err(DaoKeyError::Seat(*seat));
            }
            if c.session != session {
                return Err(DaoKeyError::Session);
            }
            if c.digest != digest {
                return Err(DaoKeyError::Digest);
            }
            signers.insert(*seat, c.points);
        }
        if signers.len() < 2 {
            return Err(DaoKeyError::TooFew);
        }
        Ok(Self { session, digest, signers })
    }

    /// The session.
    #[must_use]
    pub fn session(&self) -> &[u8; 32] {
        &self.session
    }

    /// The message's [`digest`](crate::digest).
    #[must_use]
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Whether `seat` signs with exactly this commitment, session and message
    /// included.
    #[must_use]
    pub fn holds(&self, seat: u16, commitment: &Commitment) -> bool {
        (self.session, self.digest) == (commitment.session, commitment.digest)
            && self.signers.get(&seat) == Some(&commitment.points)
    }

    /// The signing seats, ascending.
    pub fn seats(&self) -> impl Iterator<Item = u16> + '_ {
        self.signers.keys().copied()
    }

    /// The layout.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, PACKAGE_TAG);
        put_bytes(&mut out, &self.session);
        put_bytes(&mut out, &self.digest);
        put_count(&mut out, self.signers.len());
        for (seat, points) in &self.signers {
            out.extend_from_slice(&seat.to_le_bytes());
            points.put(&mut out);
        }
        out
    }

    /// `SHA-256(L(tag) ‖ L(encoding))`: what a share names its package by.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        let mut pre = Vec::new();
        put_bytes(&mut pre, PACKAGE_HASH_TAG);
        put_bytes(&mut pre, &self.encode());
        Sha256::digest(&pre).into()
    }

    /// The strict inverse of [`Self::encode`]: seats strictly ascending.
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, PACKAGE_TAG)?;
        let (session, digest) = (r.field()?, r.field()?);
        let k = u16::try_from(r.u32()?).map_err(|_| DaoKeyError::Layout("count"))?;
        if !(2..=MAX_SEATS).contains(&k) {
            return Err(DaoKeyError::Layout("count"));
        }
        r.left(usize::from(k) * (2 + 2 * FIELD))?;
        let mut signers = BTreeMap::new();
        let mut last = 0;
        for _ in 0..k {
            let seat = r.u16()?;
            if seat <= last || seat > MAX_SEATS {
                return Err(DaoKeyError::Layout("seat"));
            }
            last = seat;
            signers.insert(seat, Points::take(&mut r)?);
        }
        Ok(Self { session, digest, signers })
    }
}

/// Round 2: a seat's signature share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigShare {
    pub(crate) session: [u8; 32],
    pub(crate) package: [u8; 32],
    pub(crate) scalar: [u8; 32],
}

impl SigShare {
    /// The session.
    #[must_use]
    pub fn session(&self) -> &[u8; 32] {
        &self.session
    }

    /// The [`hash`](Package::hash) of the package the seat signed over.
    #[must_use]
    pub fn package(&self) -> &[u8; 32] {
        &self.package
    }

    /// The layout.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, SHARE_TAG);
        put_bytes(&mut out, &self.session);
        put_bytes(&mut out, &self.package);
        put_bytes(&mut out, &self.scalar);
        out
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, SHARE_TAG)?;
        r.left(3 * FIELD)?;
        Ok(Self { session: r.field()?, package: r.field()?, scalar: scalar(r.field()?)? })
    }
}

/// A plain Ed25519 signature `R ‖ s`, both canonical, `R` of prime order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature([u8; 64]);

impl Signature {
    /// From the bare 64 bytes.
    pub fn from_bytes(bytes: [u8; 64]) -> Result<Self, DaoKeyError> {
        let (r, s) = bytes.split_at(32);
        point(r.try_into().map_err(|_| DaoKeyError::Layout("length"))?)?;
        scalar(s.try_into().map_err(|_| DaoKeyError::Layout("length"))?)?;
        Ok(Self(bytes))
    }

    /// The bare 64 bytes any Ed25519 verifier takes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    /// The layout.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, SIG_TAG);
        put_bytes(&mut out, &self.0);
        out
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, SIG_TAG)?;
        r.left(4 + 64)?;
        Self::from_bytes(r.field()?)
    }
}
