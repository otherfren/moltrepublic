// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes to a partner's mailbox: the envelope, its sealed parts, the
//! mailbox's daily tag and the reassembly.
//!
//! ```text
//! envelope = L(statement) L(signature) L(text) L(json) [L(second signature)]
//! hash     = SHA-256(L("molt-dip-env-v1") L(envelope))
//! part     = hash ‖ index u8 ‖ total u8 ‖ le32(len) ‖ bytes ‖ zeros, to 4, 16 or 40 KiB
//! event    = version 1 ‖ encapsulated key ‖ ciphertext of one part
//! info     = L("molt-dip-hpke-v1") L(inbox key) le32(epoch)      aad = the day's tag
//! seed     = HKDF(mailbox nonce, L("molt-dip-mbox-v1"))
//! tag      = SHA-256(L("molt-dip-tag-v1") L(seed) le64(day))
//! mac key  = HKDF(seed, L("molt-dip-mac-v1"))
//! proof    = HMAC-SHA256(mac key, L(tag) L(author key) L(event))
//! ```
//!
//! The proof travels behind the event and says only that its author knows the
//! mailbox's nonce. The relay event's author key is in it, so captured bytes
//! prove nothing under another one.
//!
//! HPKE base mode names no sender: whoever knows the inbox key can seal. Only
//! the signature inside the envelope says who speaks; the caller checks it.

use frost_ed25519::rand_core::{CryptoRng, RngCore};
use hkdf::hmac::{Hmac, Mac};
use hkdf::Hkdf;
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use molt_core::put_bytes;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::layout::{tagged_hash, Reader};
use crate::{DaoKeyError, SecretBytes};

const ENVELOPE_TAG: &[u8] = b"molt-dip-env-v1";
const INFO_TAG: &[u8] = b"molt-dip-hpke-v1";
const MAILBOX_TAG: &[u8] = b"molt-dip-mbox-v1";
const DAY_TAG: &[u8] = b"molt-dip-tag-v1";
const MAC_TAG: &[u8] = b"molt-dip-mac-v1";

const VERSION: u8 = 1;
/// Hash, index, total, length.
const PART_HEAD: usize = 32 + 1 + 1 + 4;
/// Version, encapsulated key, AEAD tag.
const EVENT_EXTRA: usize = 1 + 32 + 16;
const PLAIN_LEN: [usize; 3] = [4 * 1024, 16 * 1024, 40 * 1024];
const PART_MAX: usize = PLAIN_LEN[2] - PART_HEAD;

/// The only lengths a sealed event has.
pub const EVENT_LEN: [usize; 3] =
    [PLAIN_LEN[0] + EVENT_EXTRA, PLAIN_LEN[1] + EVENT_EXTRA, PLAIN_LEN[2] + EVENT_EXTRA];
/// The most parts of one envelope.
pub const MAX_PARTS: u8 = 8;
/// The longest envelope.
pub const MAX_ENVELOPE: usize = PART_MAX * 8;
/// The most inbox secrets tried on one event.
pub const MAX_SECRETS: usize = 3;
/// How long relays keep an event, and how far back a listener asks.
pub const EXPIRY_SECS: u64 = 14 * DAY;
/// The clock difference at which two honest seats still meet at a day change.
pub const SKEW_SECS: u64 = 3_600;

const DAY: u64 = 86_400;
/// Unfinished envelopes kept per mailbox: the partner's burst of 128 events
/// may be 64 envelopes, all first parts first.
const MAX_OPEN: usize = 64;
/// Bytes kept for them, enough for 16 of the longest.
const MAX_HELD: usize = 16 * MAX_ENVELOPE;
/// A sender's longest retry interval is 6 h; its parts add up across retries.
const OPEN_SECS: u64 = DAY;

pub(crate) type PrivateKey = <X25519HkdfSha256 as Kem>::PrivateKey;
// wiped on drop
const _: () = assert!(std::mem::needs_drop::<PrivateKey>());
type PublicKey = <X25519HkdfSha256 as Kem>::PublicKey;
type EncappedKey = <X25519HkdfSha256 as Kem>::EncappedKey;

/// One key pair from 32 secret bytes.
pub(crate) fn box_pair(ikm: &[u8; 32]) -> (PrivateKey, [u8; 32]) {
    let (private, public) = X25519HkdfSha256::derive_keypair(ikm);
    (private, public.to_bytes().into())
}

/// A canonical X25519 key of no low order.
pub(crate) fn box_key(b: [u8; 32]) -> Result<[u8; 32], DaoKeyError> {
    const P: [u8; 32] = {
        let mut p = [0xff; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        p
    };
    if b.iter().rev().cmp(P.iter().rev()) != std::cmp::Ordering::Less {
        return Err(DaoKeyError::Layout("box key"));
    }
    // HPKE refuses the all-zero shared secret of a low-order key; the sealed
    // nothing is dropped
    seal_raw(&b, b"", b"", &[], &Zeroizing::new([0; 32])).map_err(|_| DaoKeyError::Layout("box key"))?;
    Ok(b)
}

/// hpke draws one 32-byte ephemeral seed; anything else is an error.
struct Once<'a> {
    ikm: &'a [u8; 32],
    draws: u32,
    odd: bool,
}

impl hpke::rand_core::RngCore for Once<'_> {
    fn next_u32(&mut self) -> u32 {
        self.odd = true;
        0
    }

    fn next_u64(&mut self) -> u64 {
        self.odd = true;
        0
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        self.draws = self.draws.saturating_add(1);
        if dst.len() == self.ikm.len() {
            dst.copy_from_slice(self.ikm);
        } else {
            self.odd = true;
        }
    }
}

impl hpke::rand_core::CryptoRng for Once<'_> {}

/// `encapsulated key ‖ ciphertext`. One `ikm` seals one content only.
pub(crate) fn seal_raw(
    to: &[u8; 32],
    info: &[u8],
    aad: &[u8],
    plain: &[u8],
    ikm: &Zeroizing<[u8; 32]>,
) -> Result<Vec<u8>, DaoKeyError> {
    let to = PublicKey::from_bytes(to).map_err(|_| DaoKeyError::Layout("box key"))?;
    let mut rng = Once { ikm, draws: 0, odd: false };
    let (enc, ct) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256, _>(
        &OpModeS::Base,
        &to,
        info,
        plain,
        aad,
        &mut rng,
    )
    .map_err(|e| DaoKeyError::Library(e.to_string()))?;
    if rng.odd || rng.draws != 1 {
        return Err(DaoKeyError::Library("unexpected random draws".into()));
    }
    Ok([enc.to_bytes().as_slice(), &ct].concat())
}

pub(crate) fn open_raw(key: &PrivateKey, info: &[u8], aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (enc, ct) = sealed.split_at_checked(32)?;
    let enc = EncappedKey::from_bytes(enc).ok()?;
    hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &OpModeR::Base,
        key,
        &enc,
        info,
        ct,
        aad,
    )
    .ok()
    .map(Zeroizing::new)
}

/// What a statement travels in. The statement and the texts are opaque here,
/// and not wiped: they go on as the message.
#[derive(Clone, PartialEq, Eq)]
pub struct Envelope {
    /// The signed bytes.
    pub statement: Vec<u8>,
    /// Their signature by the sender's DAO key.
    pub signature: [u8; 64],
    /// The message text.
    pub text: Vec<u8>,
    /// The message's structured half.
    pub json: Vec<u8>,
    /// The new key's signature, for a `rekey` only.
    pub second: Option<[u8; 64]>,
}

impl std::fmt::Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (s, t, j) = (self.statement.len(), self.text.len(), self.json.len());
        write!(f, "Envelope(statement {s}, text {t}, json {j} bytes, second {})", self.second.is_some())
    }
}

impl Envelope {
    /// The bytes, unless they are over [`MAX_ENVELOPE`].
    pub fn encode(&self) -> Result<SecretBytes, DaoKeyError> {
        let second = self.second.as_ref().map(<[u8; 64]>::as_slice);
        let fields = [self.statement.as_slice(), &self.signature, &self.text, &self.json].into_iter().chain(second);
        let len = fields.clone().fold(0_usize, |n, f| n.saturating_add(4).saturating_add(f.len()));
        if len > MAX_ENVELOPE {
            return Err(DaoKeyError::Layout("envelope size"));
        }
        // full size at once: growing would leave copies
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        fields.for_each(|f| put_bytes(&mut out, f));
        Ok(SecretBytes(out))
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        if bytes.len() > MAX_ENVELOPE {
            return Err(DaoKeyError::Layout("envelope size"));
        }
        let mut r = Reader(bytes);
        let (statement, signature, text, json) = (r.any()?, r.field()?, r.any()?, r.any()?);
        let second = if r.0.is_empty() { None } else { Some(r.field()?) };
        r.left(0)?;
        Ok(Self { statement: statement.to_vec(), signature, text: text.to_vec(), json: json.to_vec(), second })
    }
}

mod enclosure;
pub use enclosure::{Enclosure, Range, MAX_ABILITIES, MAX_LOGO, MAX_PIECES, MAX_RANGES};

/// A partner's inbox key of one epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxPublic {
    epoch: u32,
    key: [u8; 32],
}

impl InboxPublic {
    /// Refuses a key that is not canonical or of low order.
    pub fn new(epoch: u32, key: [u8; 32]) -> Result<Self, DaoKeyError> {
        Ok(Self { epoch, key: box_key(key)? })
    }

    /// The epoch.
    #[must_use]
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// The bare key.
    #[must_use]
    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    fn info(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, INFO_TAG);
        put_bytes(&mut out, &self.key);
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out
    }
}

/// Our own inbox key of one epoch.
pub struct InboxSecret {
    private: PrivateKey,
    public: InboxPublic,
}

impl InboxSecret {
    /// From the epoch's 32 random bytes.
    #[must_use]
    pub fn new(epoch: u32, secret: &[u8; 32]) -> Self {
        let (private, key) = box_pair(secret);
        Self { private, public: InboxPublic { epoch, key } }
    }

    /// The public half, for the card.
    #[must_use]
    pub fn public(&self) -> &InboxPublic {
        &self.public
    }
}

/// One part of an envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    hash: [u8; 32],
    index: u8,
    total: u8,
    bytes: SecretBytes,
}

fn envelope_hash(envelope: &[u8]) -> [u8; 32] {
    tagged_hash(ENVELOPE_TAG, envelope)
}

/// The padded length a part of `len` bytes has: an envelope of several parts
/// is all in the largest.
fn plain_len(total: u8, len: usize) -> Option<usize> {
    if total > 1 {
        return Some(PLAIN_LEN[2]);
    }
    PLAIN_LEN.into_iter().find(|p| len <= p - PART_HEAD)
}

impl Part {
    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, DaoKeyError> {
        let bad = || DaoKeyError::Layout("part");
        let len = u32::try_from(self.bytes.len()).map_err(|_| bad())?;
        let mut out = Zeroizing::new(Vec::with_capacity(PLAIN_LEN[2]));
        out.extend_from_slice(&self.hash);
        out.extend_from_slice(&[self.index, self.total]);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        out.resize(plain_len(self.total, self.bytes.len()).ok_or_else(bad)?, 0);
        Ok(out)
    }

    fn decode(plain: &[u8]) -> Result<Self, DaoKeyError> {
        let bad = || DaoKeyError::Layout("part");
        let mut r = Reader(plain);
        let hash = r.array()?;
        let [index, total] = r.array()?;
        let len = usize::try_from(r.u32()?).map_err(|_| bad())?;
        let (bytes, padding) = r.0.split_at_checked(len).ok_or_else(bad)?;
        let last = index.checked_add(1) == Some(total);
        let fits = (1..=MAX_PARTS).contains(&total)
            && index < total
            && len > 0
            && (last || len == PART_MAX)
            && plain_len(total, len) == Some(plain.len())
            && padding.iter().all(|b| *b == 0);
        if !fits {
            return Err(bad());
        }
        Ok(Self { hash, index, total, bytes: bytes.to_vec().into() })
    }
}

/// Seals an encoded envelope for one day's tag: 1 to [`MAX_PARTS`] events of
/// an [`EVENT_LEN`] each. Every call gives new bytes. `rng` must be the
/// operating system's.
pub fn seal<R: RngCore + CryptoRng>(
    to: &InboxPublic,
    tag: &[u8; 32],
    envelope: &[u8],
    rng: &mut R,
) -> Result<Vec<Vec<u8>>, DaoKeyError> {
    if envelope.is_empty() || envelope.len() > MAX_ENVELOPE {
        return Err(DaoKeyError::Layout("envelope size"));
    }
    let hash = envelope_hash(envelope);
    let chunks = envelope.chunks(PART_MAX);
    let total = u8::try_from(chunks.len()).map_err(|_| DaoKeyError::Layout("envelope size"))?;
    let info = to.info();
    (0..total)
        .zip(chunks)
        .map(|(index, bytes)| {
            let plain = Part { hash, index, total, bytes: bytes.to_vec().into() }.encode()?;
            let mut ikm = Zeroizing::new([0; 32]);
            rng.fill_bytes(ikm.as_mut());
            let mut event = vec![VERSION];
            event.extend_from_slice(&seal_raw(&to.key, &info, tag, &plain, &ikm)?);
            Ok(event)
        })
        .collect()
}

/// Opens an event that came under `tag` with the first of `held` that fits;
/// only the first [`MAX_SECRETS`] are tried, so the newest go first.
/// [`DaoKeyError::Unopened`]: not for us, or for another tag.
pub fn open(held: &[InboxSecret], tag: &[u8; 32], event: &[u8]) -> Result<Part, DaoKeyError> {
    if !EVENT_LEN.contains(&event.len()) {
        return Err(DaoKeyError::Layout("event size"));
    }
    let sealed = match event.split_first() {
        Some((&VERSION, rest)) => rest,
        _ => return Err(DaoKeyError::Layout("version")),
    };
    let plain = held
        .iter()
        .take(MAX_SECRETS)
        .find_map(|s| open_raw(&s.private, &s.public.info(), tag, sealed))
        .ok_or(DaoKeyError::Unopened)?;
    Part::decode(&plain)
}

/// Where one side of a contact listens. The partner derives the same tags
/// from the nonce this side gave it; each direction has its own. Neither
/// secret is stored: both come back from the nonce.
pub struct Mailbox {
    seed: Zeroizing<[u8; 32]>,
    mac: Zeroizing<[u8; 32]>,
}

fn derive(secret: &[u8; 32], label: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut info = Vec::new();
    put_bytes(&mut info, label);
    let mut out = Zeroizing::new([0; 32]);
    // 32 bytes are always a valid HKDF-SHA256 length
    let filled = Hkdf::<Sha256>::new(None, secret).expand(&info, out.as_mut());
    debug_assert!(filled.is_ok());
    out
}

impl Mailbox {
    /// From the contact's nonce, or the link's token before there is one.
    #[must_use]
    pub fn new(nonce: &[u8; 32]) -> Self {
        let seed = derive(nonce, MAILBOX_TAG);
        let mac = derive(&seed, MAC_TAG);
        Self { seed, mac }
    }

    fn hmac(&self, tag: &[u8; 32], author: &[u8; 32], event: &[u8]) -> Option<Hmac<Sha256>> {
        // an HMAC key may have any length
        let mut h = <Hmac<Sha256> as Mac>::new_from_slice(self.mac.as_slice()).ok()?;
        for field in [tag.as_slice(), author, event] {
            h.update(&u32::try_from(field.len()).ok()?.to_le_bytes());
            h.update(field);
        }
        Some(h)
    }

    /// Proves to the mailbox's owner that whoever signs the relay event with
    /// `author` knows its nonce. `event` is one of [`seal`]'s.
    pub fn prove(&self, tag: &[u8; 32], author: &[u8; 32], event: &[u8]) -> Result<[u8; 32], DaoKeyError> {
        if !EVENT_LEN.contains(&event.len()) {
            return Err(DaoKeyError::Layout("event size"));
        }
        let h = self.hmac(tag, author, event).ok_or(DaoKeyError::Layout("event size"))?;
        Ok(h.finalize().into_bytes().into())
    }

    /// Whether `proof` is the one of [`Self::prove`].
    #[must_use]
    pub fn proves(&self, tag: &[u8; 32], author: &[u8; 32], event: &[u8], proof: &[u8; 32]) -> bool {
        self.hmac(tag, author, event).is_some_and(|h| h.verify_slice(proof).is_ok())
    }

    fn day(&self, day: u64) -> [u8; 32] {
        let mut pre = Zeroizing::new(Vec::with_capacity(4 + DAY_TAG.len() + 4 + 32 + 8));
        put_bytes(&mut pre, DAY_TAG);
        put_bytes(&mut pre, self.seed.as_slice());
        pre.extend_from_slice(&day.to_le_bytes());
        Sha256::digest(&pre).into()
    }

    /// The tag to send under at `now` (unix seconds, UTC days).
    #[must_use]
    pub fn tag(&self, now: u64) -> [u8; 32] {
        self.day(now / DAY)
    }

    /// The tags to listen on at `now`, oldest first, for everything sent
    /// since `since`: at most [`EXPIRY_SECS`] back, and [`SKEW_SECS`] more on
    /// both sides. The set gains a tag that long before each day change.
    #[must_use]
    pub fn tags(&self, since: u64, now: u64) -> Vec<[u8; 32]> {
        let since = since.clamp(now.saturating_sub(EXPIRY_SECS), now);
        let first = since.saturating_sub(SKEW_SECS) / DAY;
        let last = now.saturating_add(SKEW_SECS) / DAY;
        (first..=last).map(|d| self.day(d)).collect()
    }
}

struct Open {
    hash: [u8; 32],
    touched: u64,
    parts: Vec<Option<SecretBytes>>,
}

impl Open {
    fn held(&self) -> usize {
        self.parts.iter().flatten().map(|p| p.len()).sum()
    }
}

/// One mailbox's unfinished envelopes: bounded in number and bytes, in RAM.
/// A stranger who fills it pushes out only this mailbox's.
#[derive(Default)]
pub struct Assembly {
    open: Vec<Open>,
}

impl Assembly {
    /// Takes one part; the envelope's bytes once it is whole and its hash
    /// fits. Parts of different sendings of one envelope add up.
    pub fn add(&mut self, part: Part, now: u64) -> Result<Option<SecretBytes>, DaoKeyError> {
        // also drops what a clock set back would keep for ever
        self.open.retain(|o| now.abs_diff(o.touched) < OPEN_SECS);
        let total = usize::from(part.total);
        let at = self.open.iter().position(|o| o.hash == part.hash && o.parts.len() == total);
        let mut entry = match at {
            Some(at) => self.open.remove(at),
            None => Open { hash: part.hash, touched: now, parts: vec![None; total] },
        };
        entry.touched = now;
        let slot = entry.parts.get_mut(usize::from(part.index)).ok_or(DaoKeyError::Layout("part"))?;
        slot.get_or_insert(part.bytes);
        if entry.parts.iter().any(Option::is_none) {
            // the last touched is last: the first is the one to give up
            let len = entry.held();
            while self.open.len() >= MAX_OPEN || (!self.open.is_empty() && self.held() + len > MAX_HELD) {
                self.open.remove(0);
            }
            self.open.push(entry);
            return Ok(None);
        }
        let mut envelope = Zeroizing::new(Vec::with_capacity(entry.held()));
        entry.parts.iter().flatten().for_each(|p| envelope.extend_from_slice(p));
        if envelope_hash(&envelope) == entry.hash {
            Ok(Some(SecretBytes(envelope)))
        } else {
            Err(DaoKeyError::Layout("envelope hash"))
        }
    }

    /// Bytes held for unfinished envelopes.
    #[must_use]
    pub fn held(&self) -> usize {
        self.open.iter().map(Open::held).sum()
    }
}

#[cfg(test)]
mod tests;
