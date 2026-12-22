// SPDX-License-Identifier: GPL-3.0-or-later
//! Key generation among all n seats, resumable over days.
//!
//! ```text
//! ctx         = L("molt-dao-dkg-v1") L(republic) le64(init) le32(gen) L(nonce) le16(t) le16(n) L(founding table)
//! run hash    = SHA-256(L("molt-dao-dkg-run-v1") ctx)
//! round1      = L(tag) L(run hash) L(body) L(sig)      body = L(X25519 key) L(R ‖ z) t * L(commitment)
//! round1 sig  over L("molt-dao-dkg-r1-v1") ctx le16(seat) L(body)
//! transcript  = SHA-256(L("molt-dao-dkg-tr-v1") ctx, per seat: L(body) L(sig))
//! round2      = L(tag) L(run hash) L(transcript) le16(to) L(sealed share)
//! round2 aad  = L("molt-dao-dkg-r2-v1") L(transcript) le16(from) le16(to)
//! attestation = L(tag) L(run hash) L(transcript) L(sig)
//! its sig     over L("molt-dao-key-v1") ctx L(transcript) t * L(commitment sum)
//! state       = L(tag) ctx le16(seat) frames L(seed) [L(share)]
//! ```
//!
//! A seat goes [`Dealing`] → [`Fixed`] → [`Held`] → [`KeyShare`]. Each step
//! consumes the last and comes as [`Unstored`]: its frames exist only once the
//! caller says the bytes are on disk. **One slot per run, overwritten by each
//! step, in no backup:** a caller that brings an old state back can send round 2
//! for a second transcript.
//!
//! All secrets of a run are HKDF outputs of one seed, labelled by purpose, run,
//! seat, transcript and recipient where they apply, and draw number. The same
//! input gives the same bytes; no other input shares a nonce or an ephemeral key.
//!
//! The seat a frame is from is its authenticated sender. Seats' signatures are
//! made and checked by the caller, with the roster's identity keys.

use std::collections::{BTreeMap, BTreeSet};

use frost_ed25519::keys::{dkg, PublicKeyPackage, SecretShare, SigningShare, VerifiableSecretSharingCommitment};
use frost_ed25519::rand_core::{CryptoRng, Error as RngError, RngCore};
use frost_ed25519::{Ed25519Group, Group, Identifier};
use hkdf::Hkdf;
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use molt_core::{diplomacy_tag, put_bytes};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::layout::{check_threshold, point, Reader, FIELD};
use crate::sign::{secret, Secret};
use crate::{DaoKeyError, GroupPublic, KeyShare};

const CTX_TAG: &[u8] = diplomacy_tag!("dao-dkg-v1").as_bytes();
const RUN_TAG: &[u8] = diplomacy_tag!("dao-dkg-run-v1").as_bytes();
const R1_TAG: &[u8] = diplomacy_tag!("dao-round1-v1").as_bytes();
const R1_SIG_TAG: &[u8] = diplomacy_tag!("dao-dkg-r1-v1").as_bytes();
const TRANSCRIPT_TAG: &[u8] = diplomacy_tag!("dao-dkg-tr-v1").as_bytes();
const R2_TAG: &[u8] = diplomacy_tag!("dao-round2-v1").as_bytes();
const R2_AAD_TAG: &[u8] = diplomacy_tag!("dao-dkg-r2-v1").as_bytes();
const ATTEST_TAG: &[u8] = diplomacy_tag!("dao-attest-v1").as_bytes();
const KEY_TAG: &[u8] = diplomacy_tag!("dao-key-v1").as_bytes();
const DEALING_TAG: &[u8] = diplomacy_tag!("dao-dealing-v1").as_bytes();
const FIXED_TAG: &[u8] = diplomacy_tag!("dao-fixed-v1").as_bytes();
const HELD_TAG: &[u8] = diplomacy_tag!("dao-held-v1").as_bytes();

const DEAL: &[u8] = diplomacy_tag!("dao-dkg-deal-v1").as_bytes();
const BOX: &[u8] = diplomacy_tag!("dao-dkg-box-v1").as_bytes();
const SEAL: &[u8] = diplomacy_tag!("dao-dkg-seal-v1").as_bytes();

type PrivateKey = <X25519HkdfSha256 as Kem>::PrivateKey;
type PublicKey = <X25519HkdfSha256 as Kem>::PublicKey;
type EncappedKey = <X25519HkdfSha256 as Kem>::EncappedKey;

/// Encapsulated key (32) + share (32) + tag (16).
const SEALED: usize = 80;

/// Whether `sig` is the seat's signature over the message, by the roster.
pub type VerifySeat<'a> = &'a dyn Fn(u16, &[u8], &[u8; 64]) -> bool;

/// One run: everything its key depends on besides the seats' secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    republic: [u8; 32],
    init: u64,
    generation: u32,
    nonce: [u8; 32],
    t: u16,
    n: u16,
    table: [u8; 32],
}

impl Run {
    /// `init` is the deciding proposal, `nonce` random per run, `table` the
    /// hash of the founding table the seats count in.
    pub fn new(
        republic: [u8; 32],
        init: u64,
        generation: u32,
        nonce: [u8; 32],
        t: u16,
        n: u16,
        table: [u8; 32],
    ) -> Result<Self, DaoKeyError> {
        check_threshold(t, n)?;
        Ok(Self { republic, init, generation, nonce, t, n, table })
    }

    /// The threshold.
    #[must_use]
    pub fn t(&self) -> u16 {
        self.t
    }

    /// The seat count.
    #[must_use]
    pub fn n(&self) -> u16 {
        self.n
    }

    /// What every frame of the run names it by.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        let mut pre = Vec::new();
        put_bytes(&mut pre, RUN_TAG);
        self.put(&mut pre);
        Sha256::digest(&pre).into()
    }

    fn put(&self, out: &mut Vec<u8>) {
        put_bytes(out, CTX_TAG);
        put_bytes(out, &self.republic);
        out.extend_from_slice(&self.init.to_le_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        put_bytes(out, &self.nonce);
        out.extend_from_slice(&self.t.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        put_bytes(out, &self.table);
    }

    fn take(r: &mut Reader<'_>) -> Result<Self, DaoKeyError> {
        r.tag(CTX_TAG)?;
        Self::new(
            r.field()?,
            u64::from_le_bytes(r.array()?),
            r.u32()?,
            r.field()?,
            r.u16()?,
            r.u16()?,
            r.field()?,
        )
    }

    fn seat(&self, seat: u16) -> Result<(), DaoKeyError> {
        if (1..=self.n).contains(&seat) {
            Ok(())
        } else {
            Err(DaoKeyError::Seat(seat))
        }
    }

    fn others(&self, seat: u16) -> impl Iterator<Item = u16> {
        (1..=self.n).filter(move |s| *s != seat)
    }

    fn body_len(&self) -> usize {
        FIELD + 68 + usize::from(self.t) * FIELD
    }

    fn round1_len(&self) -> usize {
        4 + R1_TAG.len() + FIELD + 4 + self.body_len() + 68
    }
}

/// The run's random source: draw `k` is
/// `HKDF(seed, L(purpose) ctx le16(seat) L(extra) le32(k))`.
struct Draws {
    hkdf: Hkdf<Sha256>,
    info: Vec<u8>,
    size: usize,
    count: u32,
    odd: bool,
}

impl Draws {
    fn new(seed: &Secret, purpose: &[u8], run: &Run, seat: u16, extra: &[u8], size: usize) -> Self {
        let mut info = Vec::new();
        put_bytes(&mut info, purpose);
        run.put(&mut info);
        info.extend_from_slice(&seat.to_le_bytes());
        put_bytes(&mut info, extra);
        Self { hkdf: Hkdf::new(None, seed.as_slice()), info, size, count: 0, odd: false }
    }

    fn fill(&mut self, dst: &mut [u8]) {
        let info = [self.info.as_slice(), &self.count.to_le_bytes()];
        self.odd |= dst.len() != self.size || self.hkdf.expand_multi_info(&info, dst).is_err();
        self.count = self.count.saturating_add(1);
    }

    fn word<const N: usize>(&mut self) -> [u8; N] {
        let mut b = [0; N];
        self.fill(&mut b);
        b
    }

    /// The library took exactly `n` draws of the expected size: a version
    /// that draws otherwise must fail before anything it made is sent.
    fn took(&self, n: u32) -> Result<(), DaoKeyError> {
        if self.odd || self.count != n {
            return Err(DaoKeyError::Library("unexpected random draws".into()));
        }
        Ok(())
    }
}

impl RngCore for Draws {
    fn next_u32(&mut self) -> u32 {
        u32::from_le_bytes(self.word())
    }

    fn next_u64(&mut self) -> u64 {
        u64::from_le_bytes(self.word())
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        self.fill(dst);
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), RngError> {
        self.fill(dst);
        Ok(())
    }
}

impl CryptoRng for Draws {}

// hpke is on the next rand_core
impl hpke::rand_core::RngCore for Draws {
    fn next_u32(&mut self) -> u32 {
        u32::from_le_bytes(self.word())
    }

    fn next_u64(&mut self) -> u64 {
        u64::from_le_bytes(self.word())
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        self.fill(dst);
    }
}

impl hpke::rand_core::CryptoRng for Draws {}

/// A seat's checked round-1 frame. Two different ones of one seat in one run
/// prove that it equivocated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round1 {
    run: [u8; 32],
    box_key: [u8; 32],
    proof: [u8; 64],
    commitment: Vec<[u8; 32]>,
    sig: [u8; 64],
}

impl Round1 {
    fn body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, &self.box_key);
        put_bytes(&mut out, &self.proof);
        for c in &self.commitment {
            put_bytes(&mut out, c);
        }
        out
    }

    fn message(&self, run: &Run, seat: u16) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, R1_SIG_TAG);
        run.put(&mut out);
        out.extend_from_slice(&seat.to_le_bytes());
        put_bytes(&mut out, &self.body());
        out
    }

    /// The frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, R1_TAG);
        put_bytes(&mut out, &self.run);
        put_bytes(&mut out, &self.body());
        put_bytes(&mut out, &self.sig);
        out
    }

    fn parse(run: &Run, bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader::new(bytes, R1_TAG)?;
        if r.field()? != run.hash() {
            return Err(DaoKeyError::OtherRun);
        }
        r.left(4 + run.body_len() + 68)?;
        if usize::try_from(r.u32()?).ok() != Some(run.body_len()) {
            return Err(DaoKeyError::Layout("length"));
        }
        let box_key = box_key(r.field()?)?;
        let proof: [u8; 64] = r.field()?;
        crate::Signature::from_bytes(proof)?;
        let commitment = (0..run.t).map(|_| point(r.field()?)).collect::<Result<_, _>>()?;
        Ok(Self { run: run.hash(), box_key, proof, commitment, sig: r.field()? })
    }

    /// The frame `seat` sent, checked but for the proof, which
    /// [`Dealing::fix`] checks. [`DaoKeyError::OtherRun`] blames nobody.
    pub fn check(run: &Run, seat: u16, bytes: &[u8], verify: VerifySeat<'_>) -> Result<Self, DaoKeyError> {
        run.seat(seat)?;
        let frame = Self::parse(run, bytes)?;
        if verify(seat, &frame.message(run, seat), &frame.sig) {
            Ok(frame)
        } else {
            Err(DaoKeyError::BadRound1(seat))
        }
    }

    fn vss(&self) -> Result<VerifiableSecretSharingCommitment, DaoKeyError> {
        Ok(VerifiableSecretSharingCommitment::deserialize(&self.commitment)?)
    }

    fn library(&self) -> Result<dkg::round1::Package, DaoKeyError> {
        Ok(dkg::round1::Package::new(self.vss()?, frost_ed25519::Signature::deserialize(&self.proof)?))
    }
}

/// A canonical X25519 key of no low order.
fn box_key(b: [u8; 32]) -> Result<[u8; 32], DaoKeyError> {
    const P: [u8; 32] = {
        let mut p = [0xff; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        p
    };
    if b.iter().rev().cmp(P.iter().rev()) != std::cmp::Ordering::Less {
        return Err(DaoKeyError::Layout("box key"));
    }
    // HPKE refuses the all-zero shared secret of a low-order key
    let mut fixed = Draws::new(&Box::default(), BOX, &PROBE, 0, b"probe", 32);
    seal(&b, &[0; 32], b"", &mut fixed).map_err(|_| DaoKeyError::Layout("box key"))?;
    Ok(b)
}

/// Stands in for a run where a seal is only tried.
const PROBE: Run = Run { republic: [0; 32], init: 0, generation: 0, nonce: [0; 32], t: 2, n: 2, table: [0; 32] };

fn seal(to: &[u8; 32], share: &[u8; 32], aad: &[u8], rng: &mut Draws) -> Result<[u8; SEALED], DaoKeyError> {
    let to = PublicKey::from_bytes(to).map_err(|_| DaoKeyError::Layout("box key"))?;
    let (enc, ct) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256, _>(
        &OpModeS::Base,
        &to,
        b"",
        share,
        aad,
        rng,
    )
    .map_err(|e| DaoKeyError::Library(e.to_string()))?;
    rng.took(1)?;
    [enc.to_bytes().as_slice(), &ct].concat().try_into().map_err(|_| DaoKeyError::Layout("sealed"))
}

fn open(key: &PrivateKey, sealed: &[u8; SEALED], aad: &[u8]) -> Option<Secret> {
    let (enc, ct) = sealed.split_at(32);
    let enc = EncappedKey::from_bytes(enc).ok()?;
    let plain = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &OpModeR::Base,
        key,
        &enc,
        b"",
        ct,
        aad,
    )
    .ok()?;
    secret(&Zeroizing::new(plain)).ok()
}

/// A step whose bytes are not on disk yet.
#[must_use]
pub struct Unstored<S> {
    state: S,
    bytes: Zeroizing<Vec<u8>>,
}

impl<S> Unstored<S> {
    pub(crate) fn new(state: S, bytes: Zeroizing<Vec<u8>>) -> Self {
        Self { state, bytes }
    }

    /// The secret bytes to store, in place of the step before.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The step itself. Call this only once the bytes are durable.
    pub fn stored(self) -> S {
        self.state
    }
}

/// A step that did not happen: the state is as before.
pub struct Refused<S> {
    /// The unchanged state.
    pub state: S,
    /// Why.
    pub error: DaoKeyError,
}

struct Seat {
    run: Run,
    seat: u16,
    seed: Secret,
}

impl Seat {
    fn draws(&self, purpose: &[u8], extra: &[u8], size: usize) -> Draws {
        Draws::new(&self.seed, purpose, &self.run, self.seat, extra, size)
    }

    fn box_pair(&self) -> Result<(PrivateKey, [u8; 32]), DaoKeyError> {
        let mut draws = self.draws(BOX, b"", 32);
        let mut ikm = Zeroizing::new([0u8; 32]);
        draws.fill(ikm.as_mut());
        draws.took(1)?;
        let (private, public) = X25519HkdfSha256::derive_keypair(ikm.as_slice());
        Ok((private, public.to_bytes().into()))
    }

    /// This seat's polynomial and its round-1 frame, still unsigned.
    fn deal(&self) -> Result<(dkg::round1::SecretPackage, Round1), DaoKeyError> {
        let mut draws = self.draws(DEAL, b"", 64);
        let (polynomial, package) = dkg::part1(Identifier::try_from(self.seat)?, self.run.n, self.run.t, &mut draws)?;
        // t coefficients and the proof nonce
        draws.took(u32::from(self.run.t) + 1)?;
        let array = |b: Vec<u8>| <[u8; 32]>::try_from(b).map_err(|_| DaoKeyError::Layout("point"));
        let frame = Round1 {
            run: self.run.hash(),
            box_key: self.box_pair()?.1,
            proof: package
                .proof_of_knowledge()
                .serialize()?
                .try_into()
                .map_err(|_| DaoKeyError::Layout("proof"))?,
            commitment: package.commitment().serialize()?.into_iter().map(array).collect::<Result<_, _>>()?,
            sig: [0; 64],
        };
        Ok((polynomial, frame))
    }

    /// The stored frame is what this build computes from the seed.
    fn recomputes(&self, own: &Round1) -> Result<(), DaoKeyError> {
        if self.deal()?.1.body() == own.body() {
            Ok(())
        } else {
            Err(DaoKeyError::Recomputed)
        }
    }

    fn encode<'a>(&self, tag: &[u8], frames: impl Iterator<Item = &'a Round1>, share: Option<&Secret>) -> Zeroizing<Vec<u8>> {
        let mut head = Vec::new();
        put_bytes(&mut head, tag);
        self.run.put(&mut head);
        head.extend_from_slice(&self.seat.to_le_bytes());
        for f in frames {
            put_bytes(&mut head, &f.encode());
        }
        // full size at once: growing would leave copies of the secrets
        let mut out = Zeroizing::new(Vec::with_capacity(head.len() + 2 * FIELD));
        out.extend_from_slice(&head);
        put_bytes(&mut out, self.seed.as_slice());
        if let Some(s) = share {
            put_bytes(&mut out, s.as_slice());
        }
        out
    }
}

/// Step 1: this seat's polynomial is fixed by the seed; round 1 goes out.
///
/// A run is fixed once, and only a stored step has frames:
///
/// ```
/// use molt_daokey::dkg::{Dealing, Fixed, Round1, Unstored};
/// fn once(d: Dealing, a: &std::collections::BTreeMap<u16, Round1>) {
///     let _ = d.fix(a);
/// }
/// fn frames(f: Unstored<Fixed>) {
///     let _ = f.stored().round2();
/// }
/// ```
///
/// ```compile_fail,E0382
/// use molt_daokey::dkg::{Dealing, Round1};
/// type Frames = std::collections::BTreeMap<u16, Round1>;
/// fn twice(d: Dealing, a: &Frames, b: &Frames) {
///     let _ = d.fix(a);
///     let _ = d.fix(b);
/// }
/// ```
///
/// ```compile_fail,E0599
/// use molt_daokey::dkg::{Fixed, Unstored};
/// fn too_early(f: Unstored<Fixed>) {
///     let _ = f.round2();
/// }
/// ```
pub struct Dealing {
    me: Seat,
    own: Round1,
}

impl Dealing {
    /// Starts the run with a fresh seed. `rng` must be the operating system's,
    /// `sign` signs with the seat's roster key.
    pub fn start<R: RngCore + CryptoRng>(
        run: Run,
        seat: u16,
        rng: &mut R,
        sign: impl FnOnce(&[u8]) -> [u8; 64],
    ) -> Result<Unstored<Self>, DaoKeyError> {
        run.seat(seat)?;
        let mut seed: Secret = Box::default();
        rng.fill_bytes(seed.as_mut_slice());
        let me = Seat { run, seat, seed };
        let mut own = me.deal()?.1;
        own.sig = sign(&own.message(&me.run, seat));
        let bytes = me.encode(DEALING_TAG, std::iter::once(&own), None);
        Ok(Unstored::new(Self { me, own }, bytes))
    }

    /// The run.
    #[must_use]
    pub fn run(&self) -> &Run {
        &self.me.run
    }

    /// This seat.
    #[must_use]
    pub fn seat(&self) -> u16 {
        self.me.seat
    }

    /// This seat's round-1 frame, always the same.
    #[must_use]
    pub fn round1(&self) -> Vec<u8> {
        self.own.encode()
    }

    /// Fixes the run to these round-1 frames, one of each other seat. Refuses
    /// a bad proof, naming its seat, and a group key that is the identity.
    pub fn fix(self, others: &BTreeMap<u16, Round1>) -> Result<Unstored<Fixed>, Box<Refused<Self>>> {
        match self.joined(others) {
            Ok((frames, facts)) => {
                let bytes = self.me.encode(FIXED_TAG, frames.values(), None);
                Ok(Unstored::new(Fixed { me: self.me, frames, facts }, bytes))
            }
            Err(error) => Err(Box::new(Refused { state: self, error })),
        }
    }

    fn joined(&self, others: &BTreeMap<u16, Round1>) -> Result<(BTreeMap<u16, Round1>, Facts), DaoKeyError> {
        let run = &self.me.run;
        complete(run, self.me.seat, others)?;
        if others.values().any(|f| f.run != self.own.run) {
            return Err(DaoKeyError::OtherRun);
        }
        let mut frames = others.clone();
        frames.insert(self.me.seat, self.own.clone());
        round2_packages(&self.me, &frames)?;
        let facts = Facts::of(run, &frames)?;
        Ok((frames, facts))
    }
}

/// Exactly one entry of each other seat.
fn complete<T>(run: &Run, me: u16, others: &BTreeMap<u16, T>) -> Result<(), DaoKeyError> {
    if let Some(seat) = others.keys().find(|s| **s == me || run.seat(**s).is_err()) {
        return Err(DaoKeyError::Seat(*seat));
    }
    match run.others(me).find(|s| !others.contains_key(s)) {
        Some(seat) => Err(DaoKeyError::MissingFrame(seat)),
        None => Ok(()),
    }
}

type Round2Packages = (dkg::round2::SecretPackage, BTreeMap<Identifier, dkg::round2::Package>);

fn library_round1(me: u16, frames: &BTreeMap<u16, Round1>) -> Result<BTreeMap<Identifier, dkg::round1::Package>, DaoKeyError> {
    frames
        .iter()
        .filter(|(s, _)| **s != me)
        .map(|(s, f)| Ok((Identifier::try_from(*s)?, f.library()?)))
        .collect()
}

/// Checks the others' proofs and evaluates this seat's polynomial for them.
fn round2_packages(me: &Seat, frames: &BTreeMap<u16, Round1>) -> Result<Round2Packages, DaoKeyError> {
    dkg::part2(me.deal()?.0, &library_round1(me.seat, frames)?).map_err(|e| match e {
        frost_ed25519::Error::InvalidProofOfKnowledge { culprit } => {
            let named = me.run.others(me.seat).find(|s| Identifier::try_from(*s) == Ok(culprit));
            named.map_or_else(|| e.into(), DaoKeyError::BadRound1)
        }
        e => e.into(),
    })
}

/// What all seats derive alike from the round-1 frames.
struct Facts {
    transcript: [u8; 32],
    commitment: Vec<[u8; 32]>,
    group: GroupPublic,
}

impl Facts {
    fn of(run: &Run, frames: &BTreeMap<u16, Round1>) -> Result<Self, DaoKeyError> {
        let mut pre = Vec::new();
        put_bytes(&mut pre, TRANSCRIPT_TAG);
        run.put(&mut pre);
        for f in frames.values() {
            put_bytes(&mut pre, &f.body());
            put_bytes(&mut pre, &f.sig);
        }
        let mut commitment = Vec::new();
        for k in 0..usize::from(run.t) {
            let mut sum = Ed25519Group::identity();
            for f in frames.values() {
                let c = f.commitment.get(k).ok_or(DaoKeyError::Layout("length"))?;
                sum += Ed25519Group::deserialize(c).map_err(|_| DaoKeyError::Layout("point"))?;
            }
            // the identity has no encoding
            commitment.push(Ed25519Group::serialize(&sum).map_err(|_| DaoKeyError::GroupKey)?);
        }
        let group = GroupPublic::of_commitment(run.n, &commitment)?;
        Ok(Self { transcript: Sha256::digest(&pre).into(), commitment, group })
    }
}

impl GroupPublic {
    /// The group of a summed commitment: `t` points, `n` seats. Its public
    /// shares are of one polynomial by construction.
    pub fn of_commitment(n: u16, commitment: &[[u8; 32]]) -> Result<Self, DaoKeyError> {
        let t = u16::try_from(commitment.len()).map_err(|_| DaoKeyError::Threshold)?;
        check_threshold(t, n)?;
        for c in commitment {
            point(*c).map_err(|_| DaoKeyError::GroupKey)?;
        }
        let ids = (1..=n).map(Identifier::try_from).collect::<Result<BTreeSet<_>, _>>()?;
        let vss = VerifiableSecretSharingCommitment::deserialize(commitment)?;
        let public = PublicKeyPackage::from_commitment(&ids, &vss)?;
        let bytes = |b: Vec<u8>| <[u8; 32]>::try_from(b).map_err(|_| DaoKeyError::Layout("point"));
        // identifiers sort as numbers, so this is seat order
        let shares = public
            .verifying_shares()
            .values()
            .map(|s| bytes(s.serialize()?))
            .collect::<Result<_, DaoKeyError>>()?;
        Self::new(t, bytes(public.verifying_key().serialize()?)?, shares)
    }
}

/// A checked round-2 frame to this seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round2 {
    transcript: [u8; 32],
    sealed: [u8; SEALED],
}

fn round2_aad(transcript: &[u8; 32], from: u16, to: u16) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, R2_AAD_TAG);
    put_bytes(&mut out, transcript);
    out.extend_from_slice(&from.to_le_bytes());
    out.extend_from_slice(&to.to_le_bytes());
    out
}

/// Step 2: the transcript is fixed; round 2 goes out.
pub struct Fixed {
    me: Seat,
    frames: BTreeMap<u16, Round1>,
    facts: Facts,
}

impl Fixed {
    /// The run.
    #[must_use]
    pub fn run(&self) -> &Run {
        &self.me.run
    }

    /// This seat.
    #[must_use]
    pub fn seat(&self) -> u16 {
        self.me.seat
    }

    /// The transcript hash.
    #[must_use]
    pub fn transcript(&self) -> &[u8; 32] {
        &self.facts.transcript
    }

    /// This seat's round-1 frame, for seats that still miss it.
    #[must_use]
    pub fn round1(&self) -> Vec<u8> {
        self.frames.get(&self.me.seat).map(Round1::encode).unwrap_or_default()
    }

    /// This seat's round-2 frame to each other seat, always the same.
    pub fn round2(&self) -> Result<BTreeMap<u16, Vec<u8>>, DaoKeyError> {
        let (_, packages) = round2_packages(&self.me, &self.frames)?;
        let mut out = BTreeMap::new();
        for to in self.me.run.others(self.me.seat) {
            let package = packages.get(&Identifier::try_from(to)?).ok_or(DaoKeyError::MissingFrame(to))?;
            let share = secret(&Zeroizing::new(package.signing_share().serialize()))?;
            let key = &self.frames.get(&to).ok_or(DaoKeyError::MissingFrame(to))?.box_key;
            let extra = [self.facts.transcript.as_slice(), &to.to_le_bytes()].concat();
            let mut draws = self.me.draws(SEAL, &extra, 32);
            let sealed = seal(key, &share, &round2_aad(&self.facts.transcript, self.me.seat, to), &mut draws)?;
            let mut frame = Vec::new();
            put_bytes(&mut frame, R2_TAG);
            put_bytes(&mut frame, &self.me.run.hash());
            put_bytes(&mut frame, &self.facts.transcript);
            frame.extend_from_slice(&to.to_le_bytes());
            put_bytes(&mut frame, &sealed);
            out.insert(to, frame);
        }
        Ok(out)
    }

    /// The round-2 frame `from` sent. [`DaoKeyError::BadDeals`] names it for
    /// this seat's own log; nobody else can tell who lies.
    /// [`DaoKeyError::OtherTranscript`] blames nobody: a third seat may have
    /// sent two round-1 frames.
    pub fn check_round2(&self, from: u16, bytes: &[u8]) -> Result<Round2, DaoKeyError> {
        let mut r = Reader::new(bytes, R2_TAG)?;
        r.left(2 * FIELD + 2 + 4 + SEALED)?;
        if r.field()? != self.me.run.hash() {
            return Err(DaoKeyError::OtherRun);
        }
        let transcript = r.field()?;
        if transcript != self.facts.transcript {
            return Err(DaoKeyError::OtherTranscript);
        }
        let to = r.u16()?;
        if to != self.me.seat {
            return Err(DaoKeyError::Seat(to));
        }
        let frame = Round2 { transcript, sealed: r.field()? };
        self.opened(&self.me.box_pair()?.0, from, &frame)?;
        Ok(frame)
    }

    /// The share `from` dealt this seat, if it fits its commitment.
    fn opened(&self, key: &PrivateKey, from: u16, frame: &Round2) -> Result<dkg::round2::Package, DaoKeyError> {
        let bad = || DaoKeyError::BadDeals(vec![from]);
        let sender = self.frames.get(&from).filter(|_| from != self.me.seat).ok_or(DaoKeyError::Seat(from))?;
        if frame.transcript != self.facts.transcript {
            return Err(DaoKeyError::OtherTranscript);
        }
        let aad = round2_aad(&self.facts.transcript, from, self.me.seat);
        let plain = open(key, &frame.sealed, &aad).ok_or_else(bad)?;
        let mut share = SigningShare::deserialize(plain.as_slice()).map_err(|_| bad())?;
        let fits = SecretShare::new(Identifier::try_from(self.me.seat)?, share, sender.vss()?).verify();
        let package = dkg::round2::Package::new(share);
        share.zeroize();
        fits.map_err(|_| bad())?;
        Ok(package)
    }

    /// Takes the shares, one of each other seat, and checks the sum against
    /// this seat's public share. All seats with a bad one are named.
    pub fn hold(self, others: &BTreeMap<u16, Round2>) -> Result<Unstored<Held>, Box<Refused<Self>>> {
        match self.summed(others) {
            Ok(key) => {
                let bytes = self.me.encode(HELD_TAG, self.frames.values(), Some(key.secret()));
                Ok(Unstored::new(Held { fixed: self, key }, bytes))
            }
            Err(error) => Err(Box::new(Refused { state: self, error })),
        }
    }

    fn summed(&self, others: &BTreeMap<u16, Round2>) -> Result<KeyShare, DaoKeyError> {
        complete(&self.me.run, self.me.seat, others)?;
        let private = self.me.box_pair()?.0;
        let mut packages = BTreeMap::new();
        let mut bad = Vec::new();
        for (from, frame) in others {
            match self.opened(&private, *from, frame) {
                Ok(p) => {
                    packages.insert(Identifier::try_from(*from)?, p);
                }
                Err(DaoKeyError::BadDeals(_)) => bad.push(*from),
                Err(e) => return Err(e),
            }
        }
        if !bad.is_empty() {
            return Err(DaoKeyError::BadDeals(bad));
        }
        let own = round2_packages(&self.me, &self.frames)?.0;
        let (key, _) = dkg::part3(&own, &library_round1(self.me.seat, &self.frames)?, &packages)?;
        let share = secret(&Zeroizing::new(key.signing_share().serialize()))?;
        KeyShare::new(self.facts.group.clone(), self.me.seat, &share)
    }
}

/// Step 3: this seat holds its checked share and may attest. The seed stays,
/// for seats that still miss a frame, until the key is final.
pub struct Held {
    fixed: Fixed,
    key: KeyShare,
}

impl Held {
    /// The run.
    #[must_use]
    pub fn run(&self) -> &Run {
        self.fixed.run()
    }

    /// This seat.
    #[must_use]
    pub fn seat(&self) -> u16 {
        self.fixed.seat()
    }

    /// The transcript hash.
    #[must_use]
    pub fn transcript(&self) -> &[u8; 32] {
        self.fixed.transcript()
    }

    /// The summed commitment, `t` points: what the key's record holds.
    #[must_use]
    pub fn commitment(&self) -> &[[u8; 32]] {
        &self.fixed.facts.commitment
    }

    /// The group.
    #[must_use]
    pub fn group(&self) -> &GroupPublic {
        self.key.group()
    }

    /// As [`Fixed::round1`].
    #[must_use]
    pub fn round1(&self) -> Vec<u8> {
        self.fixed.round1()
    }

    /// As [`Fixed::round2`].
    pub fn round2(&self) -> Result<BTreeMap<u16, Vec<u8>>, DaoKeyError> {
        self.fixed.round2()
    }

    /// This seat's attestation frame; `sign` signs with its roster key.
    pub fn attest(&self, sign: impl FnOnce(&[u8]) -> [u8; 64]) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, ATTEST_TAG);
        put_bytes(&mut out, &self.run().hash());
        put_bytes(&mut out, self.transcript());
        put_bytes(&mut out, &sign(&attestation_message(self.run(), self.transcript(), self.commitment())));
        out
    }

    /// The signature in the attestation frame `seat` sent.
    pub fn check_attestation(&self, seat: u16, bytes: &[u8], verify: VerifySeat<'_>) -> Result<[u8; 64], DaoKeyError> {
        self.run().seat(seat)?;
        let mut r = Reader::new(bytes, ATTEST_TAG)?;
        r.left(2 * FIELD + 68)?;
        if r.field()? != self.run().hash() {
            return Err(DaoKeyError::OtherRun);
        }
        if r.field()? != *self.transcript() {
            return Err(DaoKeyError::OtherTranscript);
        }
        let sig = r.field()?;
        if verify(seat, &attestation_message(self.run(), self.transcript(), self.commitment()), &sig) {
            Ok(sig)
        } else {
            Err(DaoKeyError::BadAttestation(seat))
        }
    }

    /// The key alone, without the seed: once the key's record is final.
    pub fn finish(self) -> Unstored<KeyShare> {
        let bytes = self.key.encode();
        Unstored::new(self.key, bytes)
    }
}

/// What every seat signs once it holds its share.
#[must_use]
pub fn attestation_message(run: &Run, transcript: &[u8; 32], commitment: &[[u8; 32]]) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, KEY_TAG);
    run.put(&mut out);
    put_bytes(&mut out, transcript);
    for c in commitment {
        put_bytes(&mut out, c);
    }
    out
}

/// The group of a finished run's record: `t` points and one attestation per
/// seat, in seat order.
pub fn check_key_set(
    run: &Run,
    transcript: &[u8; 32],
    commitment: &[[u8; 32]],
    attestations: &[[u8; 64]],
    verify: VerifySeat<'_>,
) -> Result<GroupPublic, DaoKeyError> {
    if commitment.len() != usize::from(run.t) {
        return Err(DaoKeyError::Threshold);
    }
    if attestations.len() != usize::from(run.n) {
        return Err(DaoKeyError::Layout("count"));
    }
    let message = attestation_message(run, transcript, commitment);
    for (seat, sig) in (1..=run.n).zip(attestations) {
        if !verify(seat, &message, sig) {
            return Err(DaoKeyError::BadAttestation(seat));
        }
    }
    GroupPublic::of_commitment(run.n, commitment)
}

/// A stored step, read back after a restart.
pub enum Stage {
    /// Step 1.
    Dealing(Dealing),
    /// Step 2.
    Fixed(Fixed),
    /// Step 3.
    Held(Held),
}

impl Stage {
    /// From [`Unstored::bytes`]. [`DaoKeyError::Recomputed`] when this build
    /// computes other frames from the seed than were sent. The seats'
    /// signatures are not checked again.
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        let mut r = Reader(bytes);
        let tag = r.any()?;
        let (all, extra) = match tag {
            DEALING_TAG => (false, 0),
            FIXED_TAG => (true, 0),
            HELD_TAG => (true, FIELD),
            _ => return Err(DaoKeyError::Layout("tag")),
        };
        let run = Run::take(&mut r)?;
        let seat = r.u16()?;
        run.seat(seat)?;
        let seats = if all { 1..=run.n } else { seat..=seat };
        r.left(seats.clone().count() * (4 + run.round1_len()) + FIELD + extra)?;
        let mut frames = BTreeMap::new();
        for s in seats {
            frames.insert(s, Round1::parse(&run, r.any()?)?);
        }
        let me = Seat { run, seat, seed: secret(r.any()?)? };
        let own = frames.get(&seat).ok_or(DaoKeyError::MissingFrame(seat))?;
        me.recomputes(own)?;
        if !all {
            return Ok(Self::Dealing(Dealing { own: own.clone(), me }));
        }
        let facts = Facts::of(&me.run, &frames)?;
        let fixed = Fixed { me, frames, facts };
        if tag == FIXED_TAG {
            return Ok(Self::Fixed(fixed));
        }
        let share = secret(r.any()?)?;
        let key = KeyShare::new(fixed.facts.group.clone(), seat, &share)?;
        Ok(Self::Held(Held { fixed, key }))
    }
}

#[cfg(test)]
mod tests;
