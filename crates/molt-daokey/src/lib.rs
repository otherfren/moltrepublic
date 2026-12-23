// SPDX-License-Identifier: GPL-3.0-or-later
//! Key generation and threshold signing for the DAO key: FROST(Ed25519,
//! SHA-512), RFC 9591, over `frost-ed25519`; and the sealed mail between DAOs.
//! The engine only checks key records with it so far; no run, signature or
//! mail is reachable yet.
//!
//! Pure functions, no I/O; randomness comes from the caller. Every byte
//! layout is tagged and length-prefixed, and a decoder accepts exactly the
//! bytes its encoder writes.
//!
//! **What is wiped:** the signing share in [`KeyShare`], the nonces in
//! [`OnceNonce`], a run's seed and stored bytes in [`dkg`], X25519 private keys,
//! and opened mail in [`seal`] until [`seal::Envelope::decode`]. The libraries
//! copy secrets while they compute (stack, heap buffers) and do not wipe them
//! reliably; they may stay in process memory until reused.

pub mod dkg;
mod layout;
pub mod seal;
mod sign;
#[cfg(test)]
mod tests;

pub use layout::{Commitment, GroupPublic, Package, SigShare, Signature, MAX_SEATS};
pub use sign::{aggregate, check_share, commit, digest, verify, KeyShare, OnceNonce, MESSAGE_MAX};

/// Re-exported so callers pass the same `rand_core` (0.6) the library uses.
pub use frost_ed25519::rand_core;

/// Secret bytes, wiped on drop and never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretBytes(pub(crate) zeroize::Zeroizing<Vec<u8>>);

impl std::ops::Deref for SecretBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for SecretBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(zeroize::Zeroizing::new(bytes))
    }
}

impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretBytes({} bytes)", self.len())
    }
}

/// Why a signing primitive refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DaoKeyError {
    /// The bytes are not the one valid encoding.
    #[error("bad layout: {0}")]
    Layout(&'static str),
    /// Not `2 <= t <= n`, or over [`MAX_SEATS`].
    #[error("bad threshold")]
    Threshold,
    /// The group key is the identity, of mixed order or not canonical.
    #[error("bad group key")]
    GroupKey,
    /// Not a seat of this group.
    #[error("not a seat: {0}")]
    Seat(u16),
    /// The signing share does not fit the seat's public share.
    #[error("share does not fit")]
    Share,
    /// The nonce was drawn for another key or seat.
    #[error("other key")]
    Key,
    /// Another session.
    #[error("other session")]
    Session,
    /// The message is over [`MESSAGE_MAX`].
    #[error("message too long")]
    TooLong,
    /// Another message.
    #[error("other message")]
    Digest,
    /// The package does not hold exactly this seat's commitment.
    #[error("own commitment missing or changed")]
    Commitment,
    /// The share was made over another package. No seat's fault by itself:
    /// the coordinator may have sent two.
    #[error("other package")]
    OtherPackage,
    /// Fewer signers than the threshold.
    #[error("too few signers")]
    TooFew,
    /// A signer of the package sent no share.
    #[error("no share from seat {0}")]
    MissingShare(u16),
    /// The shares of these seats are bad.
    #[error("bad share from seats {0:?}")]
    BadShares(Vec<u16>),
    /// The result is no strictly valid Ed25519 signature.
    #[error("bad signature")]
    Signature,
    /// The frame is of another run. Blames nobody.
    #[error("other run")]
    OtherRun,
    /// The frame follows from other round-1 frames. Blames nobody.
    #[error("other transcript")]
    OtherTranscript,
    /// No frame from this seat yet.
    #[error("no frame from seat {0}")]
    MissingFrame(u16),
    /// The seat's round-1 frame has a bad signature or proof.
    #[error("bad round 1 from seat {0}")]
    BadRound1(u16),
    /// The key shares these seats dealt us are bad.
    #[error("bad key share from seats {0:?}")]
    BadDeals(Vec<u16>),
    /// The seat's attestation is not over this key.
    #[error("bad attestation from seat {0}")]
    BadAttestation(u16),
    /// The seed gives other frames than this seat sent.
    #[error("stored run does not recompute")]
    Recomputed,
    /// No inbox secret held here opens the event under its tag.
    #[error("does not open")]
    Unopened,
    /// The library refused.
    #[error("frost: {0}")]
    Library(String),
}

impl From<frost_ed25519::Error> for DaoKeyError {
    fn from(e: frost_ed25519::Error) -> Self {
        Self::Library(e.to_string())
    }
}
