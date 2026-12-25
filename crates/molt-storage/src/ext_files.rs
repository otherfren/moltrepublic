// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of the replicated store for content from outside
//! (`docs_archive/consulate/consulate.md`): an index, one file per record, and the API keys
//! not shown yet. Sealed under the workspace key, never exported.
//!
//! The index is the only list. A record is written before the index that
//! lists it and removed after the one that does not, so a crash can leave
//! only files nobody lists, and the next load removes those.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use molt_core::ext_store::{Book, RECORD_MAX};
use molt_core::{put_bytes, put_count};
use zeroize::Zeroizing;

use crate::{
    create_private_dir, decrypt_state_file, encode_frame, hkdf32, is_secret_id, read_capped, remove_state_file,
    writable_state_frame, write_atomic, writer_gone, OpenedWorkspace, StorageError, StorageHandle, WriterMsg,
    FRAME_HEADER_LEN, NONCE_LEN,
};

/// AAD segment marker of an index.
pub(crate) const INDEX_SEGMENT: u64 = u64::MAX - 15;
/// AAD segment marker of a record.
pub(crate) const RECORD_SEGMENT: u64 = u64::MAX - 16;
/// AAD segment marker of the keys file.
pub(crate) const KEYS_SEGMENT: u64 = u64::MAX - 17;

/// AAD segment marker of the checks file.
pub(crate) const CHECKS_SEGMENT: u64 = u64::MAX - 19;

const INDEX_FILE: &str = "index.state";
const CHECKS_FILE: &str = "checks.state";
const KEYS_FILE: &str = "keys.state";
const INDEX_TAG: &[u8] = b"molt-ext-index-v1";
/// Header, nonce and AEAD tag around one frame's plaintext.
const FRAME_EXTRA: usize = FRAME_HEADER_LEN + NONCE_LEN + 16;

/// The largest index file.
pub const INDEX_CAP: u64 = 32 * 1024 * 1024;
/// The largest keys file.
pub const KEYS_CAP: u64 = 64 * 1024;
static SLOW_CHECKS_MS: AtomicU64 = AtomicU64::new(0);

/// Test seam: every write of a checks file takes this long.
#[doc(hidden)]
pub fn __slow_checks(ms: u64) {
    SLOW_CHECKS_MS.store(ms, Ordering::Relaxed);
}

/// The largest checks file.
pub const CHECKS_CAP: u64 = 8 * 1024 * 1024;
#[allow(clippy::as_conversions)] // usize -> u64 in const context is lossless
const RECORD_CAP: u64 = (RECORD_MAX + FRAME_EXTRA) as u64;

/// What the store holds: the names of its records, and what the engine
/// keeps about them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtIndex {
    /// The hash of every record with a file.
    pub records: BTreeSet<String>,
    /// The engine's part, opaque here.
    pub body: Vec<u8>,
}

/// One step of the store, durable as a whole or not at all.
#[derive(Debug, Clone, Default)]
pub struct ExtChange {
    /// New records: hash and bytes. The index lists each.
    pub put: Vec<(String, Vec<u8>)>,
    /// The index after the step.
    pub index: ExtIndex,
    /// Records the index no longer lists.
    pub drop: Vec<String>,
}

/// An index as loaded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtLoaded {
    /// `None`: this seat has no store yet, or lost it.
    pub index: Option<ExtIndex>,
    /// Listed records whose file is gone.
    pub missing: Vec<String>,
}

/// Whether `name` is a store's folder.
pub(crate) fn is_store_dir(name: &str) -> bool {
    [Book::Consulate, Book::Diplomacy].iter().any(|b| b.as_str() == name)
}

fn rel(book: Book, file: &str) -> String {
    format!("{}/{file}", book.as_str())
}

fn record_rel(book: Book, hash: &str) -> Result<String, StorageError> {
    if !is_secret_id(hash) {
        return Err(StorageError::Corrupt("a record name is not a hash".to_string()));
    }
    Ok(rel(book, &format!("{hash}.bin")))
}

/// One sub-key per file: a file moved to another name does not open.
fn file_key(ws_key: &[u8; 32], rel: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(hkdf32(ws_key, "molt-ext-file", rel.as_bytes()))
}

fn encode_index(index: &ExtIndex) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::with_capacity(index.records.len() * 32 + index.body.len() + 64);
    put_bytes(&mut out, INDEX_TAG);
    put_count(&mut out, index.records.len());
    for hash in &index.records {
        let mut raw = [0u8; 32];
        hex::decode_to_slice(hash, &mut raw)
            .map_err(|_| StorageError::Corrupt("a record name is not a hash".to_string()))?;
        out.extend_from_slice(&raw);
    }
    out.extend_from_slice(&index.body);
    Ok(out)
}

fn decode_index(plain: &[u8]) -> Option<ExtIndex> {
    let mut tag = Vec::new();
    put_bytes(&mut tag, INDEX_TAG);
    let (count, rest) = plain.strip_prefix(tag.as_slice())?.split_first_chunk::<4>()?;
    let len = usize::try_from(u32::from_le_bytes(*count)).ok()?.checked_mul(32)?;
    let (names, body) = rest.split_at_checked(len)?;
    Some(ExtIndex { records: names.chunks_exact(32).map(hex::encode).collect(), body: body.to_vec() })
}

impl OpenedWorkspace {
    pub(crate) fn mark_key(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(hkdf32(&self.key[..], "molt-mark-key", b""))
    }

    fn write_ext(&self, rel: &str, what: &'static str, segment: u64, cap: u64, plain: &[u8]) -> Result<(), StorageError> {
        let frame = encode_frame(&file_key(&self.key, rel), &self.id, segment, 0, plain)?;
        writable_state_frame(what, &frame, cap)?;
        if let Some(dir) = Path::new(rel).parent() {
            create_private_dir(&self.dir.join(dir))?;
        }
        write_atomic(&self.dir, rel, &frame, true)
    }

    fn read_ext(&self, rel: &str, segment: u64, cap: u64) -> Result<Option<Vec<u8>>, StorageError> {
        let data = match read_capped(&self.dir.join(rel), cap, rel) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == ErrorKind::InvalidData => return Err(StorageError::Corrupt(e.to_string())),
            Err(e) => return Err(e.into()),
        };
        decrypt_state_file(&file_key(&self.key, rel), &self.id, segment, &data).map(Some)
    }

    fn put_ext_record(&self, book: Book, hash: &str, bytes: &[u8]) -> Result<(), StorageError> {
        self.write_ext(&record_rel(book, hash)?, "store record", RECORD_SEGMENT, RECORD_CAP, bytes)
    }

    fn put_ext_index(&self, book: Book, plain: &[u8]) -> Result<(), StorageError> {
        self.write_ext(&rel(book, INDEX_FILE), "store index", INDEX_SEGMENT, INDEX_CAP, plain)
    }

    /// Runs one step: records, then the index, then the removals.
    ///
    /// # Errors
    /// A malformed step or one over a bound, before anything is written; or
    /// a failed write, which leaves the old index standing. A removal that
    /// fails is left to the next load.
    pub fn apply_ext(&self, book: Book, change: &ExtChange) -> Result<(), StorageError> {
        let listed = &change.index.records;
        let bad = |why: &str| Err(StorageError::Corrupt(format!("store step: {why}")));
        if change.put.iter().any(|(hash, _)| !listed.contains(hash)) {
            return bad("a new record is not listed");
        }
        if change.put.iter().any(|(_, bytes)| bytes.len() > RECORD_MAX) {
            return bad("a record is too large");
        }
        if change.drop.iter().any(|hash| !is_secret_id(hash) || listed.contains(hash)) {
            return bad("a dropped record is listed");
        }
        if listed.iter().any(|hash| !is_secret_id(hash)) {
            return bad("a record name is not a hash");
        }
        let index = encode_index(&change.index)?;
        let bytes = u64::try_from(index.len().saturating_add(FRAME_EXTRA)).unwrap_or(u64::MAX);
        if bytes > INDEX_CAP {
            return Err(StorageError::TooLarge { what: "store index", bytes, cap: INDEX_CAP });
        }
        for (hash, bytes) in &change.put {
            self.put_ext_record(book, hash, bytes)?;
        }
        self.put_ext_index(book, &index)?;
        for hash in &change.drop {
            let rel = record_rel(book, hash)?;
            if let Err(e) = remove_state_file(&self.dir.join(&rel), &rel) {
                tracing::warn!(file = %rel, error = %e, "store_file=left");
            }
        }
        Ok(())
    }

    /// Loads the index and removes every file it does not list.
    ///
    /// # Errors
    /// The index does not read or does not authenticate; nothing is removed
    /// then, see [`Self::reset_ext`].
    pub fn load_ext(&self, book: Book) -> Result<ExtLoaded, StorageError> {
        let index = self
            .read_ext(&rel(book, INDEX_FILE), INDEX_SEGMENT, INDEX_CAP)?
            .map(|plain| decode_index(&plain).ok_or_else(|| StorageError::Corrupt("store index".to_string())))
            .transpose()?;
        let none = BTreeSet::new();
        let listed = index.as_ref().map_or(&none, |i| &i.records);
        let held = self.sweep_ext(book, listed)?;
        let missing = listed.difference(&held).cloned().collect();
        Ok(ExtLoaded { index, missing })
    }

    /// Removes the index and every record: the answer to a damaged index,
    /// whose records no retention would reach. The keys stay.
    ///
    /// # Errors
    /// A file cannot be removed.
    pub fn reset_ext(&self, book: Book) -> Result<(), StorageError> {
        let rel = rel(book, INDEX_FILE);
        remove_state_file(&self.dir.join(&rel), &rel)?;
        self.sweep_ext(book, &BTreeSet::new()).map(drop)
    }

    /// Removes the unlisted records and unfinished writes; the listed ones
    /// that are there.
    fn sweep_ext(&self, book: Book, listed: &BTreeSet<String>) -> Result<BTreeSet<String>, StorageError> {
        let mut held = BTreeSet::new();
        let mut left = Vec::new();
        for (dir, prefix) in [(book.as_str(), String::new()), ("tmp", format!("{}_", book.as_str()))] {
            let path = self.dir.join(dir);
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(StorageError::Corrupt(format!("{dir} is not a folder"))),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            }
            for entry in fs::read_dir(&path)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let hash = name.strip_suffix(".bin").filter(|h| is_secret_id(h));
                match hash {
                    Some(h) if prefix.is_empty() && listed.contains(h) => {
                        held.insert(h.to_string());
                    }
                    Some(_) if prefix.is_empty() => left.push(entry.path()),
                    _ if !prefix.is_empty() && name.starts_with(&prefix) => left.push(entry.path()),
                    _ => {}
                }
            }
        }
        for path in left {
            match fs::remove_file(&path) {
                Ok(()) => tracing::debug!(file = %path.display(), "store_file=swept"),
                Err(e) => tracing::warn!(file = %path.display(), error = %e, "store_file=left"),
            }
        }
        Ok(held)
    }

    /// One record's bytes; `None` when not held.
    ///
    /// # Errors
    /// Over its bound, unreadable, or it does not authenticate.
    pub fn read_ext_record(&self, book: Book, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.read_ext(&record_rel(book, hash)?, RECORD_SEGMENT, RECORD_CAP)
    }

    /// The keys not shown yet, opaque here; `None` when there are none.
    ///
    /// # Errors
    /// Over its bound, unreadable, or it does not authenticate.
    pub fn read_ext_keys(&self, book: Book) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        Ok(self.read_ext(&rel(book, KEYS_FILE), KEYS_SEGMENT, KEYS_CAP)?.map(Zeroizing::new))
    }

    /// Rewrites the keys file; empty removes it.
    ///
    /// # Errors
    /// Over its bound, or the write failed.
    pub fn write_ext_keys(&self, book: Book, keys: &[u8]) -> Result<(), StorageError> {
        let rel = rel(book, KEYS_FILE);
        if keys.is_empty() {
            return remove_state_file(&self.dir.join(&rel), &rel);
        }
        self.write_ext(&rel, "store keys", KEYS_SEGMENT, KEYS_CAP, keys)
    }

    /// What this seat's check of text from outside keeps, opaque here; `None` when
    /// there is none. Beside the index: neither its size nor an older build
    /// knows of it.
    ///
    /// # Errors
    /// Over its bound, unreadable, or it does not authenticate.
    pub fn read_ext_checks(&self, book: Book) -> Result<Option<Vec<u8>>, StorageError> {
        self.read_ext(&rel(book, CHECKS_FILE), CHECKS_SEGMENT, CHECKS_CAP)
    }

    /// Rewrites the checks file.
    ///
    /// # Errors
    /// The old one still stands. A fault after the new one took its place is
    /// none: a restart reads the new one.
    pub fn write_ext_checks(&self, book: Book, plain: &[u8]) -> Result<(), StorageError> {
        let rel = rel(book, CHECKS_FILE);
        std::thread::sleep(Duration::from_millis(SLOW_CHECKS_MS.load(Ordering::Relaxed)));
        self.write_ext(&rel, "store checks", CHECKS_SEGMENT, CHECKS_CAP, plain).or_else(|e| {
            if self.read_ext_checks(book).is_ok_and(|now| now.as_deref() == Some(plain)) {
                tracing::warn!(file = %rel, error = %e, "store_file=unsynced");
                return Ok(());
            }
            Err(e)
        })
    }
}

/// One job for the writer thread.
pub(super) struct Request(Box<dyn FnOnce(&mut OpenedWorkspace) + Send>);

impl Request {
    pub(super) fn run(self, ws: &mut OpenedWorkspace) {
        (self.0)(ws);
    }
}

impl StorageHandle {
    pub(super) fn ext_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&OpenedWorkspace) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(f(ws));
        }));
        self.tx.send(WriterMsg::ExtFiles(req)).map_err(|_| writer_gone())?;
        rx.recv().map_err(|_| writer_gone())?
    }

    /// [`OpenedWorkspace::apply_ext`]; returns when durable.
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn apply_ext_blocking(&self, book: Book, change: ExtChange) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.apply_ext(book, &change))
    }

    /// The same with a step that is put together on the writer thread.
    /// `None` when the writer is gone; otherwise what comes of it.
    pub fn apply_ext_later(
        &self,
        book: Book,
        step: impl FnOnce() -> Result<ExtChange, StorageError> + Send + 'static,
    ) -> Option<Receiver<Result<(), StorageError>>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(step().and_then(|change| ws.apply_ext(book, &change)));
        }));
        self.tx.send(WriterMsg::ExtFiles(req)).ok()?;
        Some(rx)
    }

    /// [`OpenedWorkspace::load_ext`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn load_ext_blocking(&self, book: Book) -> Result<ExtLoaded, StorageError> {
        self.ext_blocking(move |ws| ws.load_ext(book))
    }

    /// [`OpenedWorkspace::reset_ext`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn reset_ext_blocking(&self, book: Book) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.reset_ext(book))
    }

    /// A hash of `parts` that says nothing without this workspace's key.
    #[must_use]
    pub fn keyed_mark(&self, parts: &[&[u8]]) -> String {
        let mut all = Vec::new();
        parts.iter().for_each(|p| put_bytes(&mut all, p));
        hex::encode(hkdf32(&self.mark_key[..], "molt-mark", &all))
    }

    /// [`OpenedWorkspace::write_ext_checks`] without waiting; `done` is called
    /// on the writer thread once the outcome is there. `None`: not queued.
    pub fn save_ext_checks(
        &self,
        book: Book,
        plain: Vec<u8>,
        done: impl FnOnce() + Send + 'static,
    ) -> Option<Receiver<Result<(), StorageError>>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(ws.write_ext_checks(book, &plain));
            done();
        }));
        self.try_queue(WriterMsg::ExtFiles(req), "store checks save").then_some(rx)
    }

    /// Test seam: the checks file after the queued writes.
    #[doc(hidden)]
    pub fn __ext_checks_on_disk(&self, book: Book) -> Result<Option<Vec<u8>>, StorageError> {
        self.ext_blocking(move |ws| ws.read_ext_checks(book))
    }

    /// Test seam: the writer stops until the returned end is dropped.
    #[doc(hidden)]
    pub fn __hold_writer(&self) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let _ = self.tx.send(WriterMsg::ExtFiles(Request(Box::new(move |_| {
            let _ = rx.recv();
        }))));
        tx
    }

    /// Test seam: the next write takes its place and then fails.
    #[doc(hidden)]
    pub fn __fail_next_sync(&self) {
        let _ = self.tx.send(WriterMsg::ExtFiles(Request(Box::new(|_| crate::FAIL_SYNC.with(|f| f.set(true))))));
    }

    /// Test seam: the wake keys as they are on the disk after the queued
    /// writes.
    #[doc(hidden)]
    pub fn __board_wakes_on_disk(&self) -> Result<Vec<String>, StorageError> {
        self.ext_blocking(OpenedWorkspace::read_board_wakes)
    }

    /// [`OpenedWorkspace::read_ext_keys`].
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn load_ext_keys_blocking(&self, book: Book) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        self.ext_blocking(move |ws| ws.read_ext_keys(book))
    }

    /// [`OpenedWorkspace::write_ext_keys`]; returns when durable.
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn persist_ext_keys_blocking(&self, book: Book, keys: Zeroizing<Vec<u8>>) -> Result<(), StorageError> {
        self.ext_blocking(move |ws| ws.write_ext_keys(book, &keys))
    }

    /// [`OpenedWorkspace::read_ext_record`], after the queued writes.
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub fn load_ext_record_blocking(&self, book: Book, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let hash = hash.to_string();
        self.ext_blocking(move |ws| ws.read_ext_record(book, &hash))
    }

    /// [`OpenedWorkspace::read_ext_record`], off the actor.
    ///
    /// # Errors
    /// As there, or the writer is gone.
    pub async fn load_ext_record(&self, book: Book, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let hash = hash.to_string();
        let req = Request(Box::new(move |ws| {
            let _ = tx.send(ws.read_ext_record(book, &hash));
        }));
        if !self.send_from_async(WriterMsg::ExtFiles(req)).await {
            return Err(writer_gone());
        }
        rx.await.map_err(|_| writer_gone())?
    }
}

#[cfg(test)]
pub(crate) mod tests;
