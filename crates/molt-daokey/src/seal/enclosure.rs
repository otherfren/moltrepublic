// SPDX-License-Identifier: GPL-3.0-or-later

//! What travels beside the signed statements (`docs_archive/consulate/external_files.md`,
//! "Between DAOs"). None of it but [`Enclosure::Letter`] is signed: the
//! mailbox's proof says only that its author knows the connection.
//!
//! ```text
//! enclosure = L("molt-dip-encl-v1") L(kind u8) fields
//! letter    = L(statement) L(signature) L(text) L(json) L(files) L(files key)
//! pieces    = L(message) L(file u8) k * L(sealed piece)
//! want      = L(message) L(k * (file u8 le32(first) le32(end)))
//! abilities = L(connection) le32(card rev) le32(at) L(names)
//! logo      = L(image)
//! ```
//!
//! An [`Envelope`] has 64 bytes in its second field: a build that knows only
//! those reads none of these.

use zeroize::Zeroizing;

use super::{put_bytes, DaoKeyError, Envelope, Reader, SecretBytes, MAX_ENVELOPE};

const ENCLOSURE_TAG: &[u8] = b"molt-dip-encl-v1";

/// The most pieces in one enclosure: seven of a file's 44,000 bytes fill the
/// eight events of a sending. One alone takes two events.
pub const MAX_PIECES: usize = 7;
/// The most ranges one want names.
pub const MAX_RANGES: usize = 64;
/// The longest logo.
pub const MAX_LOGO: usize = 200_000;
/// The longest list of abilities.
pub const MAX_ABILITIES: usize = 512;

const RANGE_LEN: usize = 1 + 4 + 4;

/// Pieces of one file: from `first` up to, not with, `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// The file's place in the message's list.
    pub file: u8,
    /// The first piece.
    pub first: u32,
    /// The one after the last.
    pub end: u32,
}

/// Anything in a mailbox that is no plain [`Envelope`].
#[derive(Clone, PartialEq, Eq)]
pub enum Enclosure {
    /// A message with files.
    Letter {
        /// As without files; it has no second signature.
        envelope: Envelope,
        /// The list of the files, opaque here.
        files: Vec<u8>,
        /// What the files' keys come from.
        key: [u8; 32],
    },
    /// Pieces of one file.
    Pieces {
        /// The digest of the message's statement.
        message: [u8; 32],
        /// The file's place in its list.
        file: u8,
        /// 1 to [`MAX_PIECES`] under the file's key; each says itself which one it is.
        sealed: Vec<Vec<u8>>,
    },
    /// What the receiver of a message lacks.
    Want {
        /// The digest of the message's statement.
        message: [u8; 32],
        /// At most [`MAX_RANGES`], none empty.
        ranges: Vec<Range>,
    },
    /// What the sender's builds can take.
    Abilities {
        /// The connection.
        conn: [u8; 32],
        /// The sender's card it goes with.
        card: u32,
        /// The sender's clock, unix seconds: an older one never replaces a newer.
        at: u32,
        /// The names, one per line; empty for none.
        names: String,
    },
    /// The image a card names by its hash.
    Logo(Vec<u8>),
}

impl std::fmt::Debug for Enclosure {
    /// Sizes only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Letter { envelope, files, .. } => write!(f, "Letter({envelope:?}, files {} bytes)", files.len()),
            Self::Pieces { file, sealed, .. } => write!(f, "Pieces(file {file}, {})", sealed.len()),
            Self::Want { ranges, .. } => write!(f, "Want({} ranges)", ranges.len()),
            Self::Abilities { card, at, .. } => write!(f, "Abilities(card {card}, at {at})"),
            Self::Logo(image) => write!(f, "Logo({} bytes)", image.len()),
        }
    }
}

fn put_u32(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_le_bytes());
}

fn bound(ok: bool) -> Result<(), DaoKeyError> {
    ok.then_some(()).ok_or(DaoKeyError::Layout("enclosure"))
}

impl Enclosure {
    fn kind(&self) -> u8 {
        match self {
            Self::Letter { .. } => 0,
            Self::Pieces { .. } => 1,
            Self::Want { .. } => 2,
            Self::Abilities { .. } => 3,
            Self::Logo(_) => 4,
        }
    }

    fn check(&self) -> Result<(), DaoKeyError> {
        bound(match self {
            Self::Letter { envelope, .. } => envelope.second.is_none(),
            Self::Pieces { sealed, .. } => (1..=MAX_PIECES).contains(&sealed.len()) && sealed.iter().all(|p| !p.is_empty()),
            Self::Want { ranges, .. } => (1..=MAX_RANGES).contains(&ranges.len()) && ranges.iter().all(|r| r.first < r.end),
            Self::Abilities { names, .. } => names.len() <= MAX_ABILITIES,
            Self::Logo(image) => (1..=MAX_LOGO).contains(&image.len()),
        })
    }

    /// The bytes, unless something is over its bound.
    pub fn encode(&self) -> Result<SecretBytes, DaoKeyError> {
        self.check()?;
        // full size at once: growing would leave copies
        let mut out = Zeroizing::new(Vec::with_capacity(match self {
            Self::Letter { envelope: e, files, .. } => 256 + e.statement.len() + e.text.len() + e.json.len() + files.len(),
            Self::Pieces { sealed, .. } => 128 + sealed.iter().map(|p| 4 + p.len()).sum::<usize>(),
            Self::Want { ranges, .. } => 128 + ranges.len() * RANGE_LEN,
            Self::Abilities { names, .. } => 128 + names.len(),
            Self::Logo(image) => 64 + image.len(),
        }));
        put_bytes(&mut out, ENCLOSURE_TAG);
        put_bytes(&mut out, &[self.kind()]);
        match self {
            Self::Letter { envelope: e, files, key } => {
                for field in [e.statement.as_slice(), &e.signature, &e.text, &e.json, files, key] {
                    put_bytes(&mut out, field);
                }
            }
            Self::Pieces { message, file, sealed } => {
                put_bytes(&mut out, message);
                put_bytes(&mut out, &[*file]);
                sealed.iter().for_each(|p| put_bytes(&mut out, p));
            }
            Self::Want { message, ranges } => {
                put_bytes(&mut out, message);
                put_u32(&mut out, u32::try_from(ranges.len() * RANGE_LEN).map_err(|_| DaoKeyError::Layout("enclosure"))?);
                for r in ranges {
                    out.push(r.file);
                    put_u32(&mut out, r.first);
                    put_u32(&mut out, r.end);
                }
            }
            Self::Abilities { conn, card, at, names } => {
                put_bytes(&mut out, conn);
                put_u32(&mut out, *card);
                put_u32(&mut out, *at);
                put_bytes(&mut out, names.as_bytes());
            }
            Self::Logo(image) => put_bytes(&mut out, image),
        }
        bound(out.len() <= MAX_ENVELOPE)?;
        Ok(SecretBytes(out))
    }

    /// The strict inverse of [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DaoKeyError> {
        bound(bytes.len() <= MAX_ENVELOPE)?;
        let mut r = Reader::new(bytes, ENCLOSURE_TAG)?;
        let [kind] = r.field()?;
        let out = match kind {
            0 => {
                let (statement, signature, text, json) = (r.any()?.to_vec(), r.field()?, r.any()?.to_vec(), r.any()?.to_vec());
                let envelope = Envelope { statement, signature, text, json, second: None };
                Self::Letter { envelope, files: r.any()?.to_vec(), key: r.field()? }
            }
            1 => {
                let (message, [file]) = (r.field()?, r.field()?);
                let mut sealed = Vec::new();
                while !r.0.is_empty() && sealed.len() < MAX_PIECES {
                    sealed.push(r.any()?.to_vec());
                }
                Self::Pieces { message, file, sealed }
            }
            2 => {
                let (message, all) = (r.field()?, r.any()?);
                bound(all.len() % RANGE_LEN == 0 && all.len() <= MAX_RANGES * RANGE_LEN)?;
                let range = |b: &[u8]| {
                    let mut r = Reader(b);
                    let [file] = r.array()?;
                    Ok(Range { file, first: r.u32()?, end: r.u32()? })
                };
                Self::Want { message, ranges: all.chunks(RANGE_LEN).map(range).collect::<Result<_, DaoKeyError>>()? }
            }
            3 => {
                let (conn, card, at) = (r.field()?, r.u32()?, r.u32()?);
                let names = String::from_utf8(r.any()?.to_vec()).map_err(|_| DaoKeyError::Layout("enclosure"))?;
                Self::Abilities { conn, card, at, names }
            }
            4 => Self::Logo(r.any()?.to_vec()),
            _ => return Err(DaoKeyError::Layout("enclosure")),
        };
        r.left(0)?;
        out.check()?;
        Ok(out)
    }
}
