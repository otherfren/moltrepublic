// SPDX-License-Identifier: GPL-3.0-or-later

//! The three control frames of the store for content from outside
//! (`docs_archive/consulate/consulate.md`): what a seat holds, what it wants, and one part
//! of a record; and the bounded assembly of parts.
//!
//! Binary, not JSON: a summary row is 48 bytes instead of about 105, and an
//! unwanted frame is judged from its first bytes. Each tag is its own version.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::ext_store::{record_hash_bytes, Book, RECORD_MAX};
use molt_core::MemberId;
use sha2::{Digest as _, Sha256};

/// Tag of a summary page.
pub const EXT_SUMMARY_TAG: &[u8] = b"\x00molt-xsum-v1";
/// Tag of a want.
pub const EXT_WANT_TAG: &[u8] = b"\x00molt-xwant-v1";
/// Tag of a record part.
pub const EXT_RECORD_TAG: &[u8] = b"\x00molt-xrec-v1";
/// The three tags, for the disjointness checks.
pub const EXT_TAGS: [&[u8]; 3] = [EXT_SUMMARY_TAG, EXT_WANT_TAG, EXT_RECORD_TAG];

/// A request id or a record hash.
pub type Hash = [u8; 32];
/// What a seat holds of one request, see [`row_digest`].
pub type RowDigest = [u8; 16];

const ROW_LEN: usize = 48;
/// Rows on every page but the last: the event stays under 64 KiB, the
/// common relay cap.
pub const PAGE_ROWS: usize = 900;
/// Pages of one summary.
pub const PAGES_MAX: usize = 16;
/// Rows of one summary.
pub const SUMMARY_ROWS_MAX: usize = PAGE_ROWS * PAGES_MAX;
/// Request ids in one want.
pub const WANT_IDS_MAX: usize = 32;
/// Record hashes a want can name as held.
pub const WANT_HELD_MAX: usize = 1024;
/// Bytes of a record in every part but the last.
pub const PART_LEN: usize = 32 * 1024;
/// Parts of one record.
pub const PARTS_MAX: usize = 8;
const _: () = assert!(PART_LEN * PARTS_MAX == RECORD_MAX);

/// Seconds after its first part an unfinished assembly is dropped.
pub const ASSEMBLY_TTL_SECS: u64 = 300;
/// Bytes one sender's unfinished assemblies may hold.
pub const SENDER_BYTES_MAX: usize = 1_572_864;
/// Bytes all unfinished assemblies may hold.
pub const ALL_BYTES_MAX: usize = 8 * 1024 * 1024;
/// Unfinished assemblies per sender.
pub const SENDER_OPEN_MAX: usize = 16;

/// Why a plaintext is not a usable store frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExtFrameError {
    /// None of the three tags.
    #[error("not a store frame")]
    NotThisFrame,
    /// A book this build does not know.
    #[error("unknown book")]
    UnknownBook,
    /// Tagged, but not the frame.
    #[error("malformed store frame")]
    Malformed,
    /// More than the frames can carry.
    #[error("too much for the store frames")]
    TooMuch,
}

/// One frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtFrame {
    /// One page of what the sender holds.
    Summary(SummaryPage),
    /// What the sender wants.
    Want(Want),
    /// One part of a record.
    Part(RecordPart),
}

/// One page of a summary; rows ascend by request id across the pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryPage {
    /// Which store.
    pub book: Book,
    /// Tells one summary's pages from the next one's; grows.
    pub gen: u64,
    /// This page, from 0.
    pub page: u8,
    /// How many there are.
    pub pages: u8,
    /// Request id and what is held of it.
    pub rows: Vec<(Hash, RowDigest)>,
}

/// The records a seat misses: everything of `ids` but `held`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    /// Which store.
    pub book: Book,
    /// Request ids.
    pub ids: BTreeSet<Hash>,
    /// Record hashes it has already.
    pub held: BTreeSet<Hash>,
}

/// One part of a serialised record.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordPart {
    /// Which store.
    pub book: Book,
    /// The record's hash.
    pub hash: Hash,
    /// This part, from 0.
    pub index: u8,
    /// How many there are.
    pub total: u8,
    /// Its bytes.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for RecordPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hash = hex::encode(self.hash);
        write!(f, "RecordPart({hash} {}/{} <{} bytes>)", self.index, self.total, self.bytes.len())
    }
}

fn book_code(book: Book) -> u8 {
    match book {
        Book::Consulate => 1,
        Book::Diplomacy => 2,
    }
}

fn book_from(code: u8) -> Option<Book> {
    [Book::Consulate, Book::Diplomacy].into_iter().find(|b| book_code(*b) == code)
}

fn small(n: usize) -> Result<u8, ExtFrameError> {
    u8::try_from(n).map_err(|_| ExtFrameError::TooMuch)
}

fn start(tag: &[u8], book: Book) -> Vec<u8> {
    let mut out = tag.to_vec();
    out.push(book_code(book));
    out
}

/// What a seat holds of one request: over the hashes of all its records,
/// marks included.
#[must_use]
pub fn row_digest(records: &BTreeSet<Hash>) -> RowDigest {
    let mut pre = Vec::with_capacity(records.len() * 32 + 32);
    molt_core::put_bytes(&mut pre, b"molt-ext-row-v1");
    molt_core::put_count(&mut pre, records.len());
    for r in records {
        pre.extend_from_slice(r);
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&Sha256::digest(&pre)[..16]);
    out
}

/// The pages of a summary; an empty store sends one empty page.
///
/// # Errors
/// More than [`SUMMARY_ROWS_MAX`] rows.
pub fn summary_frames(book: Book, gen: u64, rows: &BTreeMap<Hash, RowDigest>) -> Result<Vec<Vec<u8>>, ExtFrameError> {
    if rows.len() > SUMMARY_ROWS_MAX {
        return Err(ExtFrameError::TooMuch);
    }
    let pages = small(rows.len().div_ceil(PAGE_ROWS).max(1))?;
    let mut rows = rows.iter();
    Ok((0..pages)
        .map(|page| {
            let rows = rows.by_ref().take(PAGE_ROWS).map(|(id, digest)| (*id, *digest)).collect();
            ExtFrame::Summary(SummaryPage { book, gen, page, pages, rows }).to_frame()
        })
        .collect())
}

/// A want.
///
/// # Errors
/// No id, or more ids or held hashes than one frame takes.
pub fn want_frame(book: Book, ids: &BTreeSet<Hash>, held: &BTreeSet<Hash>) -> Result<Vec<u8>, ExtFrameError> {
    if ids.is_empty() || ids.len() > WANT_IDS_MAX || held.len() > WANT_HELD_MAX {
        return Err(ExtFrameError::TooMuch);
    }
    Ok(ExtFrame::Want(Want { book, ids: ids.clone(), held: held.clone() }).to_frame())
}

/// The parts of a serialised record.
///
/// # Errors
/// Empty, or over [`RECORD_MAX`].
pub fn record_frames(book: Book, hash: Hash, record: &[u8]) -> Result<Vec<Vec<u8>>, ExtFrameError> {
    if record.is_empty() || record.len() > RECORD_MAX {
        return Err(ExtFrameError::TooMuch);
    }
    let total = small(record.len().div_ceil(PART_LEN))?;
    Ok((0..total)
        .zip(record.chunks(PART_LEN))
        .map(|(index, part)| {
            ExtFrame::Part(RecordPart { book, hash, index, total, bytes: part.to_vec() }).to_frame()
        })
        .collect())
}

/// The hashes in `bytes`, strictly ascending: one set has one frame.
fn hash_set(bytes: &[u8]) -> Option<BTreeSet<Hash>> {
    if bytes.len() % 32 != 0 {
        return None;
    }
    let mut out = BTreeSet::new();
    for h in bytes.chunks_exact(32) {
        let h = *h.first_chunk::<32>()?;
        if out.last().is_some_and(|last| *last >= h) {
            return None;
        }
        out.insert(h);
    }
    Some(out)
}

fn read_row(row: &[u8]) -> Option<(Hash, RowDigest)> {
    let (id, digest) = row.split_first_chunk::<32>()?;
    Some((*id, *digest.first_chunk::<16>()?))
}

fn parse_summary(book: Book, body: &[u8]) -> Option<ExtFrame> {
    let (gen, body) = body.split_first_chunk::<8>()?;
    let ([page, pages], body) = body.split_first_chunk::<2>()?;
    let (n, page_no, count) = (body.len() / ROW_LEN, usize::from(*page), usize::from(*pages));
    let last = page_no + 1 == count;
    let full = n == PAGE_ROWS || last && n <= PAGE_ROWS && (n > 0 || count == 1);
    if body.len() % ROW_LEN != 0 || page_no >= count || count > PAGES_MAX || !full {
        return None;
    }
    let rows = body.chunks_exact(ROW_LEN).map(read_row).collect::<Option<Vec<_>>>()?;
    if !rows.windows(2).all(|w| w[0].0 < w[1].0) {
        return None;
    }
    Some(ExtFrame::Summary(SummaryPage { book, gen: u64::from_le_bytes(*gen), page: *page, pages: *pages, rows }))
}

fn parse_want(book: Book, body: &[u8]) -> Option<ExtFrame> {
    let (count, body) = body.split_first()?;
    let count = usize::from(*count);
    if count == 0 || count > WANT_IDS_MAX || body.len() > (count + WANT_HELD_MAX) * 32 {
        return None;
    }
    let (ids, held) = body.split_at_checked(count * 32)?;
    Some(ExtFrame::Want(Want { book, ids: hash_set(ids)?, held: hash_set(held)? }))
}

fn parse_part(book: Book, body: &[u8]) -> Option<ExtFrame> {
    let (hash, body) = body.split_first_chunk::<32>()?;
    let ([index, total], bytes) = body.split_first_chunk::<2>()?;
    let last = usize::from(*index) + 1 == usize::from(*total);
    let sized = bytes.len() == PART_LEN || last && !bytes.is_empty() && bytes.len() < PART_LEN;
    if index >= total || usize::from(*total) > PARTS_MAX || !sized {
        return None;
    }
    Some(ExtFrame::Part(RecordPart { book, hash: *hash, index: *index, total: *total, bytes: bytes.to_vec() }))
}

impl ExtFrame {
    /// The plaintext [`Self::from_frame`] reads.
    #[must_use]
    pub fn to_frame(&self) -> Vec<u8> {
        match self {
            Self::Summary(s) => {
                let mut out = start(EXT_SUMMARY_TAG, s.book);
                out.extend_from_slice(&s.gen.to_le_bytes());
                out.extend_from_slice(&[s.page, s.pages]);
                for (id, digest) in &s.rows {
                    out.extend_from_slice(id);
                    out.extend_from_slice(digest);
                }
                out
            }
            Self::Want(w) => {
                let mut out = start(EXT_WANT_TAG, w.book);
                out.push(u8::try_from(w.ids.len()).unwrap_or(u8::MAX));
                for h in w.ids.iter().chain(&w.held) {
                    out.extend_from_slice(h);
                }
                out
            }
            Self::Part(p) => {
                let mut out = start(EXT_RECORD_TAG, p.book);
                out.extend_from_slice(&p.hash);
                out.extend_from_slice(&[p.index, p.total]);
                out.extend_from_slice(&p.bytes);
                out
            }
        }
    }

    /// The store a plaintext is for, if this build knows it.
    #[must_use]
    pub fn book_of(plaintext: &[u8]) -> Option<Book> {
        let tags: [&[u8]; 3] = [EXT_SUMMARY_TAG, EXT_WANT_TAG, EXT_RECORD_TAG];
        let body = tags.iter().find_map(|tag| plaintext.strip_prefix(*tag))?;
        book_from(*body.first()?)
    }

    /// Parses a decrypted plaintext. Lengths are judged before anything is
    /// copied.
    ///
    /// # Errors
    /// See [`ExtFrameError`].
    pub fn from_frame(plaintext: &[u8]) -> Result<Self, ExtFrameError> {
        type Parser = fn(Book, &[u8]) -> Option<ExtFrame>;
        let table: [(&[u8], Parser); 3] =
            [(EXT_SUMMARY_TAG, parse_summary), (EXT_WANT_TAG, parse_want), (EXT_RECORD_TAG, parse_part)];
        let (body, parse) = table
            .iter()
            .find_map(|(tag, parse)| Some((plaintext.strip_prefix(*tag)?, parse)))
            .ok_or(ExtFrameError::NotThisFrame)?;
        let (code, body) = body.split_first().ok_or(ExtFrameError::Malformed)?;
        let book = book_from(*code).ok_or(ExtFrameError::UnknownBook)?;
        parse(book, body).ok_or(ExtFrameError::Malformed)
    }
}

/// What an accepted frame led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// Kept, or not needed; nothing to do.
    Nothing,
    /// A want, as it came.
    Want(Want),
    /// Whole bytes that match their hash; nothing else is checked. The book
    /// knows its record type.
    Record {
        /// Which store.
        book: Book,
        /// Their hash.
        hash: Hash,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// All that the sender holds.
    Summary {
        /// Which store.
        book: Book,
        /// Its number.
        gen: u64,
        /// Request id and what is held of it.
        rows: BTreeMap<Hash, RowDigest>,
    },
    /// The sender's parts do not make what they claim; they are dropped.
    Bad(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Record(Book, Hash),
    Summary(Book),
}

struct Open {
    since: u64,
    /// The summary's `gen`; 0 for a record.
    gen: u64,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

/// What an unfinished assembly costs beside its bytes.
const OPEN_COST: usize = 512;

/// Assembles records and summaries from their frames. Parts of two senders
/// never meet, so nobody can spoil another's; a sender over its bound loses
/// its own oldest, and over the common one the sender holding most does.
pub struct Assembler {
    rid: String,
    open: BTreeMap<MemberId, BTreeMap<Key, Open>>,
}

impl Assembler {
    /// For the republic `rid`, which every record hash covers.
    #[must_use]
    pub fn new(rid: &str) -> Self {
        Self { rid: rid.to_string(), open: BTreeMap::new() }
    }

    /// Bytes held in unfinished assemblies.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.open.keys().map(|from| self.sender_bytes(from)).sum()
    }

    fn sender_bytes(&self, from: &str) -> usize {
        self.open.get(from).map_or(0, |o| o.values().map(|a| a.bytes + OPEN_COST).sum())
    }

    /// Drops what has waited too long.
    pub fn expire(&mut self, now: u64) {
        self.open.retain(|_, open| {
            open.retain(|_, a| now.saturating_sub(a.since) < ASSEMBLY_TTL_SECS);
            !open.is_empty()
        });
    }

    /// Takes one frame of the authenticated sender `from`. `held` says
    /// whether a record is here already: its parts cost nothing more.
    pub fn accept(&mut self, now: u64, from: &str, frame: ExtFrame, held: impl Fn(&Hash) -> bool) -> Accepted {
        self.expire(now);
        match frame {
            ExtFrame::Want(w) => Accepted::Want(w),
            ExtFrame::Part(p) => {
                if held(&p.hash) {
                    return Accepted::Nothing;
                }
                let key = Key::Record(p.book, p.hash);
                match self.add(now, from, key, 0, (p.index, p.total), p.bytes) {
                    Ok(Some(parts)) => self.record(p.book, p.hash, &parts),
                    Ok(None) => Accepted::Nothing,
                    Err(why) => Accepted::Bad(why),
                }
            }
            ExtFrame::Summary(s) => {
                let rows = s.rows.iter().flat_map(|(id, digest)| id.iter().chain(digest)).copied().collect();
                match self.add(now, from, Key::Summary(s.book), s.gen, (s.page, s.pages), rows) {
                    Ok(Some(pages)) => summary(s.book, s.gen, &pages),
                    Ok(None) => Accepted::Nothing,
                    Err(why) => Accepted::Bad(why),
                }
            }
        }
    }

    fn record(&self, book: Book, hash: Hash, parts: &[Vec<u8>]) -> Accepted {
        let bytes = parts.concat();
        if Sha256::digest(record_hash_bytes(&self.rid, &bytes))[..] != hash {
            return Accepted::Bad("record hash");
        }
        Accepted::Record { book, hash, bytes }
    }

    /// Keeps one part; the parts once all are there.
    fn add(
        &mut self,
        now: u64,
        from: &str,
        key: Key,
        gen: u64,
        (index, total): (u8, u8),
        bytes: Vec<u8>,
    ) -> Result<Option<Vec<Vec<u8>>>, &'static str> {
        let (index, total) = (usize::from(index), usize::from(total));
        if index >= total || total > PARTS_MAX.max(PAGES_MAX) {
            return Err("part number");
        }
        if total == 1 {
            // a one-page summary replaces an unfinished older one
            self.forget(from, key, |a| a.gen <= gen);
            return Ok(Some(vec![bytes]));
        }
        self.forget(from, key, |a| a.gen < gen);
        let open = self.open.entry(from.to_string()).or_default();
        let a = open
            .entry(key)
            .or_insert_with(|| Open { since: now, gen, parts: vec![None; total], bytes: 0 });
        if a.gen > gen {
            return Ok(None);
        }
        if a.parts.len() != total {
            self.forget(from, key, |_| true);
            return Err("part count");
        }
        if a.parts[index].is_none() {
            a.bytes += bytes.len();
            a.parts[index] = Some(bytes);
        }
        if a.parts.iter().all(Option::is_some) {
            let done = open.remove(&key).map(|a| a.parts.into_iter().flatten().collect());
            self.open.retain(|_, o| !o.is_empty());
            return Ok(done);
        }
        self.bound(from);
        Ok(None)
    }

    fn forget(&mut self, from: &str, key: Key, when: impl Fn(&Open) -> bool) {
        if let Some(open) = self.open.get_mut(from) {
            if open.get(&key).is_some_and(when) {
                open.remove(&key);
            }
            if open.is_empty() {
                self.open.remove(from);
            }
        }
    }

    fn drop_oldest(&mut self, from: &str) {
        let oldest = self.open.get(from).and_then(|o| o.iter().min_by_key(|(_, a)| a.since)).map(|(k, _)| *k);
        if let Some(key) = oldest {
            tracing::debug!(%from, "ext_assembly=dropped");
            self.forget(from, key, |_| true);
        }
    }

    fn bound(&mut self, from: &str) {
        while self.open.get(from).is_some_and(|o| o.len() > SENDER_OPEN_MAX) || self.sender_bytes(from) > SENDER_BYTES_MAX {
            self.drop_oldest(from);
        }
        while self.bytes() > ALL_BYTES_MAX {
            let Some(most) = self.open.keys().max_by_key(|m| self.sender_bytes(m)).cloned() else { return };
            self.drop_oldest(&most);
        }
    }
}

fn summary(book: Book, gen: u64, pages: &[Vec<u8>]) -> Accepted {
    let mut rows = BTreeMap::new();
    for (id, digest) in pages.iter().flat_map(|p| p.chunks_exact(ROW_LEN)).filter_map(read_row) {
        if rows.last_key_value().is_some_and(|(last, _)| *last >= id) {
            return Accepted::Bad("summary order");
        }
        rows.insert(id, digest);
    }
    Accepted::Summary { book, gen, rows }
}

#[cfg(test)]
mod tests;
