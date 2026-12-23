// SPDX-License-Identifier: GPL-3.0-or-later
//! The two signing rounds and the aggregation.

use std::collections::BTreeMap;

use frost_ed25519::keys::{KeyPackage, PublicKeyPackage, SigningShare, VerifyingShare};
use frost_ed25519::rand_core::{CryptoRng, RngCore};
use frost_ed25519::{round1, round2, CheaterDetection, Ed25519Sha512, Identifier, SigningPackage, VerifyingKey};
use molt_core::put_bytes;
use zeroize::{Zeroize, Zeroizing};

use crate::layout::{tagged_hash, Points, Reader, FIELD};
use crate::{Commitment, DaoKeyError, GroupPublic, Package, SecretBytes, SigShare, Signature};

type Nonce = frost_core::round1::Nonce<Ed25519Sha512>;
type NonceCommitment = round1::NonceCommitment;

const KEY_SHARE_TAG: &[u8] = b"molt-dao-keyshare-v1";
const DIGEST_TAG: &[u8] = b"molt-dao-digest-v1";

/// The longest message signed here; a statement is far shorter.
pub const MESSAGE_MAX: usize = 64 * 1024;

/// `SHA-256(L(tag) ‖ L(message))`: what a session names its message by.
/// [`DaoKeyError::TooLong`] over [`MESSAGE_MAX`].
pub fn digest(message: &[u8]) -> Result<[u8; 32], DaoKeyError> {
    if message.len() > MESSAGE_MAX {
        return Err(DaoKeyError::TooLong);
    }
    Ok(tagged_hash(DIGEST_TAG, message))
}

/// Strict Ed25519 verification, the rule of `molt_storage::identity_verify`.
#[must_use]
pub fn verify(key: &[u8; 32], message: &[u8], signature: &Signature) -> bool {
    strict(key, message, signature.as_bytes())
}

pub(crate) fn strict(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    ed25519_dalek::VerifyingKey::from_bytes(key)
        .and_then(|k| k.verify_strict(message, &ed25519_dalek::Signature::from_bytes(signature)))
        .is_ok()
}

// boxed: moving the owner must not leave a copy of the bytes behind
pub(crate) type Secret = Box<Zeroizing<[u8; 32]>>;

pub(crate) fn secret(bytes: &[u8]) -> Result<Secret, DaoKeyError> {
    let mut out: Secret = Box::default();
    if bytes.len() != out.len() {
        return Err(DaoKeyError::Share);
    }
    out.copy_from_slice(bytes);
    Ok(out)
}

/// One seat's signing share of a group. Wiped on drop.
pub struct KeyShare {
    group: GroupPublic,
    seat: u16,
    secret: Secret,
}

impl KeyShare {
    /// The share, only if it fits the seat's public share.
    pub fn new(group: GroupPublic, seat: u16, share: &[u8; 32]) -> Result<Self, DaoKeyError> {
        let public = *group.share(seat)?;
        let mut s = SigningShare::deserialize(share).map_err(|_| DaoKeyError::Share)?;
        let own = VerifyingShare::from(s).serialize();
        s.zeroize();
        if own.map_err(|_| DaoKeyError::Share)? != public {
            return Err(DaoKeyError::Share);
        }
        Ok(Self { group, seat, secret: secret(share)? })
    }

    /// The group.
    #[must_use]
    pub fn group(&self) -> &GroupPublic {
        &self.group
    }

    /// The seat.
    #[must_use]
    pub fn seat(&self) -> u16 {
        self.seat
    }

    pub(crate) fn secret(&self) -> &Secret {
        &self.secret
    }

    /// `L(tag) L(public) le16(seat) L(share)`: for this device's own store.
    #[must_use]
    pub fn encode(&self) -> SecretBytes {
        let mut head = Vec::new();
        put_bytes(&mut head, KEY_SHARE_TAG);
        put_bytes(&mut head, &self.group.encode());
        head.extend_from_slice(&self.seat.to_le_bytes());
        // full size at once: growing would leave a copy of the share
        let mut out = Zeroizing::new(Vec::with_capacity(head.len() + FIELD));
        out.extend_from_slice(&head);
        put_bytes(&mut out, self.secret.as_slice());
        SecretBytes(out)
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, KEY_SHARE_TAG)?;
        let group = GroupPublic::decode(r.any()?)?;
        let seat = r.u16()?;
        r.left(FIELD)?;
        Self::new(group, seat, &*secret(r.any()?)?)
    }

    fn library(&self) -> Result<KeyPackage, DaoKeyError> {
        let public = VerifyingShare::deserialize(self.group.share(self.seat)?)?;
        let key = VerifyingKey::deserialize(self.group.key())?;
        let id = Identifier::try_from(self.seat)?;
        let mut s = SigningShare::deserialize(self.secret.as_slice())?;
        let package = KeyPackage::new(id, s, public, key, self.group.t());
        s.zeroize();
        Ok(package)
    }
}

/// The nonces of one session, good for one [`sign`](Self::sign). RAM only:
/// they cannot be copied, printed or written out.
///
/// ```
/// use molt_daokey::{KeyShare, OnceNonce, Package};
/// fn once(nonce: OnceNonce, key: &KeyShare, message: &[u8], package: &Package) {
///     let _ = nonce.sign(key, message, package);
/// }
/// ```
///
/// A nonce signs once:
///
/// ```compile_fail,E0382
/// use molt_daokey::{KeyShare, OnceNonce, Package};
/// fn twice(nonce: OnceNonce, key: &KeyShare, message: &[u8], package: &Package) {
///     let _ = nonce.sign(key, message, package);
///     let _ = nonce.sign(key, message, package);
/// }
/// ```
///
/// ```compile_fail,E0277
/// fn clonable<T: Clone>() {}
/// clonable::<molt_daokey::OnceNonce>();
/// ```
///
/// ```compile_fail,E0277
/// fn printable<T: std::fmt::Debug>() {}
/// printable::<molt_daokey::OnceNonce>();
/// ```
pub struct OnceNonce {
    hiding: Secret,
    binding: Secret,
    own: Points,
    session: [u8; 32],
    digest: [u8; 32],
    group: GroupPublic,
    seat: u16,
}

/// Round 1: draws one nonce pair for this session and message. `rng` must be
/// the operating system's: a repeated or guessed nonce gives the share away.
pub fn commit<R: RngCore + CryptoRng>(
    key: &KeyShare,
    session: [u8; 32],
    message: &[u8],
    rng: &mut R,
) -> Result<(OnceNonce, Commitment), DaoKeyError> {
    let package = key.library()?;
    let (nonces, points) = round1::commit(package.signing_share(), rng);
    let own = Points { hiding: point_bytes(points.hiding())?, binding: point_bytes(points.binding())? };
    let digest = digest(message)?;
    let once = OnceNonce {
        hiding: secret(&Zeroizing::new(nonces.hiding().serialize()))?,
        binding: secret(&Zeroizing::new(nonces.binding().serialize()))?,
        own,
        session,
        digest,
        group: key.group.clone(),
        seat: key.seat,
    };
    Ok((once, Commitment { session, digest, points: own }))
}

impl OnceNonce {
    /// Round 2: this seat's share, only if the package is of this session and
    /// message and holds exactly this seat's commitment. The nonce is gone
    /// either way.
    pub fn sign(self, key: &KeyShare, message: &[u8], package: &Package) -> Result<SigShare, DaoKeyError> {
        // the seat's public share is in the group: another share is another key
        if self.group != key.group || self.seat != key.seat {
            return Err(DaoKeyError::Key);
        }
        if self.session != package.session {
            return Err(DaoKeyError::Session);
        }
        if self.digest != package.digest || self.digest != digest(message)? {
            return Err(DaoKeyError::Digest);
        }
        if package.signers.get(&self.seat) != Some(&self.own) {
            return Err(DaoKeyError::Commitment);
        }
        let signing = library_package(&key.group, message, package)?;
        let nonces = round1::SigningNonces::from_nonces(
            Nonce::deserialize(self.hiding.as_slice())?,
            Nonce::deserialize(self.binding.as_slice())?,
        );
        let share = round2::sign(&signing, &nonces, &key.library()?)?;
        Ok(SigShare { session: self.session, package: package.hash(), scalar: scalar_bytes(&share)? })
    }
}

/// The signature of these shares, keyed by the seat that sent each. If it is
/// bad, all seats with a bad share are named; bad shares that cancel out are not.
/// A share over another package is refused first and blames nobody.
pub fn aggregate(
    group: &GroupPublic,
    message: &[u8],
    package: &Package,
    shares: &BTreeMap<u16, SigShare>,
) -> Result<Signature, DaoKeyError> {
    let signing = library_package(group, message, package)?;
    if let Some(seat) = shares.keys().find(|s| !package.signers.contains_key(s)) {
        return Err(DaoKeyError::Seat(*seat));
    }
    let mut seats = BTreeMap::new();
    let mut public = BTreeMap::new();
    let mut parts = BTreeMap::new();
    for seat in package.seats() {
        let share = shares.get(&seat).ok_or(DaoKeyError::MissingShare(seat))?;
        let id = Identifier::try_from(seat)?;
        seats.insert(id, seat);
        public.insert(id, VerifyingShare::deserialize(group.share(seat)?)?);
        parts.insert(id, library_share(package, share)?);
    }
    let public = PublicKeyPackage::new(public, VerifyingKey::deserialize(group.key())?, Some(group.t()));
    let sum = match frost_ed25519::aggregate_custom(&signing, &parts, &public, CheaterDetection::AllCheaters) {
        Ok(sum) => sum,
        Err(frost_ed25519::Error::InvalidSignatureShare { culprits }) => {
            return Err(DaoKeyError::BadShares(culprits.iter().filter_map(|id| seats.get(id).copied()).collect()));
        }
        Err(frost_ed25519::Error::InvalidSignature) => return Err(DaoKeyError::Signature),
        Err(e) => return Err(e.into()),
    };
    let bytes = sum.serialize()?.try_into().map_err(|_| DaoKeyError::Signature)?;
    // the library's own check is not the strict one partners run
    let signature = Signature::from_bytes(bytes)?;
    if verify(group.key(), message, &signature) {
        Ok(signature)
    } else {
        Err(DaoKeyError::Signature)
    }
}

/// Whether one seat's share is good; needs no other share.
pub fn check_share(
    group: &GroupPublic,
    message: &[u8],
    package: &Package,
    seat: u16,
    share: &SigShare,
) -> Result<(), DaoKeyError> {
    let signing = library_package(group, message, package)?;
    if !package.signers.contains_key(&seat) {
        return Err(DaoKeyError::Seat(seat));
    }
    let checked = frost_core::verify_signature_share(
        Identifier::try_from(seat)?,
        &VerifyingShare::deserialize(group.share(seat)?)?,
        &library_share(package, share)?,
        &signing,
        &VerifyingKey::deserialize(group.key())?,
    );
    match checked {
        Err(frost_ed25519::Error::InvalidSignatureShare { .. }) => Err(DaoKeyError::BadShares(vec![seat])),
        other => Ok(other?),
    }
}

fn point_bytes(p: &NonceCommitment) -> Result<[u8; 32], DaoKeyError> {
    p.serialize()?.try_into().map_err(|_| DaoKeyError::Commitment)
}

fn scalar_bytes(s: &round2::SignatureShare) -> Result<[u8; 32], DaoKeyError> {
    s.serialize().try_into().map_err(|_| DaoKeyError::Share)
}

fn library_share(package: &Package, share: &SigShare) -> Result<round2::SignatureShare, DaoKeyError> {
    if share.session != package.session {
        return Err(DaoKeyError::Session);
    }
    if share.package != package.hash() {
        return Err(DaoKeyError::OtherPackage);
    }
    Ok(round2::SignatureShare::deserialize(&share.scalar)?)
}

/// The library's package, once the message fits and the signers are at least
/// `t` seats of the group.
fn library_package(group: &GroupPublic, message: &[u8], package: &Package) -> Result<SigningPackage, DaoKeyError> {
    if package.digest != digest(message)? {
        return Err(DaoKeyError::Digest);
    }
    if package.signers.len() < usize::from(group.t()) {
        return Err(DaoKeyError::TooFew);
    }
    let mut commitments = BTreeMap::new();
    for (seat, p) in &package.signers {
        group.share(*seat)?;
        let points = round1::SigningCommitments::new(
            NonceCommitment::deserialize(&p.hiding)?,
            NonceCommitment::deserialize(&p.binding)?,
        );
        commitments.insert(Identifier::try_from(*seat)?, points);
    }
    Ok(SigningPackage::new(commitments, message))
}

#[cfg(test)]
impl KeyShare {
    pub(crate) fn secret_bytes(&self) -> [u8; 32] {
        **self.secret
    }
}

#[cfg(test)]
impl OnceNonce {
    pub(crate) fn bytes(&self) -> [[u8; 32]; 2] {
        [**self.hiding, **self.binding]
    }
}
