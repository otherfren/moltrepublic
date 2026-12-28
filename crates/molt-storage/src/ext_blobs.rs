// SPDX-License-Identifier: GPL-3.0-or-later

//! The files that came with records from outside (`docs_archive/consulate/external_files.md`),
//! beside their store: sealed in pieces, so that one is read, written and
//! resumed a piece at a time and never lies in memory whole.
//!
//! `<name>.part` is unfinished, `<name>.whole` matched its hash. A file starts
//! with a sealed head (its own key, hash and size); piece `i` has its fixed place
//! behind it. A torn piece does not open and counts as missing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use molt_core::ext_store::Book;
use molt_core::put_bytes;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{create_child, decrypt_state_file, encode_frame, hkdf32, is_secret_id, OpenedWorkspace, StorageHandle, FRAME_HEADER_LEN, NONCE_LEN};

/// AAD segment marker of a file's head and of its pieces.
pub(crate) const HEAD_SEGMENT: u64 = u64::MAX - 20;
pub(crate) const PIECE_SEGMENT: u64 = u64::MAX - 21;

/// Plain bytes per piece: what one piece of a series carries.
pub const BLOB_PIECE: usize = 44_000;
#[allow(clippy::as_conversions)] // usize -> u64 in const context is lossless
const PIECE_LEN: u64 = BLOB_PIECE as u64;
const SEAL: usize = FRAME_HEADER_LEN + NONCE_LEN + 16;
const HEAD_PLAIN: usize = 32 + 32 + 8;
#[allow(clippy::as_conversions)]
const HEAD_LEN: u64 = (SEAL + HEAD_PLAIN) as u64;
#[allow(clippy::as_conversions)]
const SLOT_LEN: u64 = (SEAL + BLOB_PIECE) as u64;
const FOLDER: &str = "files";

/// Pieces of a file of `size` bytes.
#[must_use]
pub fn blob_pieces(size: u64) -> u32 {
    u32::try_from(size.div_ceil(PIECE_LEN)).unwrap_or(u32::MAX)
}

/// What a whole file of `size` bytes takes on the disk.
#[must_use]
pub fn blob_disk_len(size: u64) -> u64 {
    let seals = u64::from(blob_pieces(size)).saturating_mul(SLOT_LEN - PIECE_LEN);
    size.saturating_add(HEAD_LEN).saturating_add(seals)
}

fn piece_len(size: u64, index: u32) -> Option<usize> {
    let at = u64::from(index).checked_mul(PIECE_LEN)?;
    let left = size.checked_sub(at).filter(|n| *n > 0)?;
    usize::try_from(left.min(PIECE_LEN)).ok()
}

/// Where the files of a workspace lie and what seals them.
#[derive(Default)]
pub(crate) struct BlobRoot {
    dir: PathBuf,
    id: [u8; 32],
    key: Zeroizing<[u8; 32]>,
    /// Unfinished files somebody writes.
    busy: Mutex<BTreeMap<PathBuf, Busy>>,
    /// Test seam: bytes the disk still takes, plus one; 0: no bound.
    room: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    /// A file with a name of its own.
    Part,
    /// One that comes in; nobody else knows of it.
    Staged,
    /// Removed meanwhile.
    Gone,
}

impl OpenedWorkspace {
    pub(crate) fn blob_root(&self) -> BlobRoot {
        BlobRoot {
            dir: self.dir.clone(),
            id: self.id,
            key: Zeroizing::new(hkdf32(&self.key[..], "molt-ext-blobs", b"")),
            ..BlobRoot::default()
        }
    }
}

impl BlobRoot {
    fn busy(&self) -> MutexGuard<'_, BTreeMap<PathBuf, Busy>> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn takes(&self, bytes: usize) -> io::Result<()> {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        let took = self.room.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |room| match room {
            0 => Some(0),
            n => (n > bytes).then(|| n - bytes),
        });
        took.map(drop).map_err(|_| io::Error::other("no space left on device"))
    }
}

/// A file as found on the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobFound {
    /// It matched its hash.
    pub whole: bool,
    /// Its bytes on the disk.
    pub disk: u64,
}

/// The room given to one file that comes in. Its writer takes nothing more
/// once it has [ended](Self::end).
#[derive(Clone, Default)]
pub struct Lease(Arc<AtomicBool>);

impl Lease {
    /// The room is given back.
    pub fn end(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Somebody else may still write.
    #[must_use]
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }

    fn is_over(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The files of one store. Every call blocks on the disk.
#[derive(Clone)]
pub struct ExtBlobs {
    root: Arc<BlobRoot>,
    book: Book,
    lease: Lease,
}

struct Head {
    key: Zeroizing<[u8; 32]>,
    sha: [u8; 32],
    size: u64,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("store file: {why}"))
}

fn sha_of(sha256: &str) -> io::Result<[u8; 32]> {
    let mut raw = [0u8; 32];
    hex::decode_to_slice(sha256, &mut raw).map_err(|_| bad("not a hash"))?;
    Ok(raw)
}

impl StorageHandle {
    /// The files of `book`.
    #[must_use]
    pub fn ext_blobs(&self, book: Book) -> ExtBlobs {
        ExtBlobs { root: self.blobs.clone(), book, lease: Lease::default() }
    }
}

impl ExtBlobs {
    /// The same, for the file `lease` is about.
    #[must_use]
    pub fn leased(&self, lease: &Lease) -> Self {
        Self { lease: lease.clone(), ..self.clone() }
    }

    fn dir(&self) -> PathBuf {
        self.root.dir.join(self.book.as_str()).join(FOLDER)
    }

    fn part(&self, name: &str) -> PathBuf {
        self.dir().join(format!("{name}.part"))
    }

    fn whole(&self, name: &str) -> PathBuf {
        self.dir().join(format!("{name}.whole"))
    }

    /// The name of the file `sha256` of `size` bytes that `group` pays for. Says
    /// nothing of either without this workspace's key.
    #[must_use]
    pub fn name(&self, group: &str, sha256: &str, size: u64) -> String {
        let mut of = Vec::new();
        for part in [self.book.as_str(), group, sha256] {
            put_bytes(&mut of, part.as_bytes());
        }
        of.extend_from_slice(&size.to_le_bytes());
        hex::encode(hkdf32(&self.root.key[..], "molt-ext-blob-name", &of))
    }

    /// Every file but those coming in, by name. What is left unfinished beside
    /// a whole one goes.
    ///
    /// # Errors
    /// The folder cannot be read.
    pub fn list(&self) -> io::Result<BTreeMap<String, BlobFound>> {
        let mut out: BTreeMap<String, BlobFound> = BTreeMap::new();
        let mut parts = BTreeSet::new();
        let entries = match fs::read_dir(self.dir()) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some((name, kind)) = file.rsplit_once('.').filter(|(n, k)| is_secret_id(n) && matches!(*k, "part" | "whole")) else {
                continue;
            };
            let whole = kind == "whole";
            if !whole && self.root.busy().get(&entry.path()) == Some(&Busy::Staged) {
                continue;
            }
            let disk = match entry.metadata() {
                Ok(m) => m.len(),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if !whole {
                parts.insert(name.to_string());
            }
            let found = out.entry(name.to_string()).or_insert(BlobFound { whole, disk });
            if whole {
                *found = BlobFound { whole, disk };
            }
        }
        for name in parts.iter().filter(|n| out.get(*n).is_some_and(|f| f.whole)) {
            let (busy, part) = (self.root.busy(), self.part(name));
            if !busy.contains_key(&part) && self.whole(name).exists() {
                if let Err(e) = fs::remove_file(&part) {
                    tracing::warn!(file = %name, error = %e, "store_blob=left");
                }
            }
        }
        Ok(out)
    }

    /// Removes a file, whole or not; who still writes it cannot finish it.
    ///
    /// # Errors
    /// It is still there.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        self.remove_at(name, &[self.part(name), self.whole(name)])
    }

    /// The same for what is not whole: a whole one of that name may have come
    /// another way.
    ///
    /// # Errors
    /// It is still there.
    fn remove_part(&self, name: &str) -> io::Result<()> {
        self.remove_at(name, &[self.part(name)])
    }

    fn remove_at(&self, name: &str, paths: &[PathBuf]) -> io::Result<()> {
        if !is_secret_id(name) {
            return Err(bad("name"));
        }
        let mut busy = self.root.busy();
        if let Some(gone) = busy.get_mut(&self.part(name)) {
            *gone = Busy::Gone;
        }
        for path in paths {
            match fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Removes every file but those in `keep`.
    ///
    /// # Errors
    /// The folder cannot be read. A file that stays is left to the next call.
    pub fn sweep(&self, keep: &BTreeSet<String>) -> io::Result<()> {
        for name in self.list()?.into_keys().filter(|n| !keep.contains(n)) {
            match self.remove(&name) {
                Ok(()) => tracing::debug!(file = %name, "store_blob=swept"),
                Err(e) => tracing::warn!(file = %name, error = %e, "store_blob=left"),
            }
        }
        Ok(())
    }

    fn seal_head(&self, head: &Head) -> io::Result<Vec<u8>> {
        let mut plain = Zeroizing::new(Vec::with_capacity(HEAD_PLAIN));
        plain.extend_from_slice(&head.key[..]);
        plain.extend_from_slice(&head.sha);
        plain.extend_from_slice(&head.size.to_le_bytes());
        encode_frame(&self.root.key, &self.root.id, HEAD_SEGMENT, 0, &plain).map_err(io::Error::other)
    }

    fn read_head(&self, file: &mut File) -> io::Result<Head> {
        let mut raw = vec![0u8; usize::try_from(HEAD_LEN).map_err(io::Error::other)?];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut raw).map_err(|e| if e.kind() == ErrorKind::UnexpectedEof { bad("head") } else { e })?;
        let plain = decrypt_state_file(&self.root.key, &self.root.id, HEAD_SEGMENT, &raw).map_err(|_| bad("head"))?;
        let plain = Zeroizing::new(plain);
        let (Some(key), Some(sha), Some(size)) = (plain.get(..32), plain.get(32..64), plain.get(64..72)) else {
            return Err(bad("head"));
        };
        let mut head = Head { key: Zeroizing::new([0; 32]), sha: [0; 32], size: 0 };
        head.key.copy_from_slice(key);
        head.sha.copy_from_slice(sha);
        head.size = u64::from_le_bytes(size.try_into().map_err(|_| bad("head"))?);
        Ok(head)
    }

    /// The unfinished file `name`, begun or resumed. One writer at a time.
    ///
    /// # Errors
    /// `WouldBlock`: somebody writes it; or the disk fails.
    pub fn resume(&self, name: &str, sha256: &str, size: u64) -> io::Result<BlobPart> {
        self.start(name, sha_of(sha256)?, size, Busy::Part)
    }

    /// A new file whose hash is not known yet, `size` bytes at most.
    ///
    /// # Errors
    /// The disk fails.
    pub fn stage(&self, size: u64) -> io::Result<BlobWriter> {
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).map_err(|e| io::Error::other(e.to_string()))?;
        let part = self.start(&hex::encode(raw), [0; 32], size, Busy::Staged)?;
        Ok(BlobWriter { part: Drops(Some(part)), piece: Zeroizing::new(Vec::new()), hash: Sha256::new(), next: 0 })
    }

    fn start(&self, name: &str, sha: [u8; 32], size: u64, kind: Busy) -> io::Result<BlobPart> {
        if !is_secret_id(name) || size == 0 {
            return Err(bad("name or size"));
        }
        let path = self.part(name);
        // the only one of its name from here on
        let claim = {
            let mut busy = self.root.busy();
            if busy.contains_key(&path) {
                return Err(ErrorKind::WouldBlock.into());
            }
            busy.insert(path.clone(), kind);
            Claim { root: self.root.clone(), path: path.clone() }
        };
        for dir in [self.root.dir.join(self.book.as_str()), self.dir()] {
            create_child(&dir)?;
            crate::restrict_dir(&dir)?;
        }
        if let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&path) {
            match self.read_head(&mut file) {
                Ok(head) if head.sha == sha && head.size == size => {
                    return Ok(BlobPart { blobs: self.clone(), name: name.to_string(), file, head, claim });
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::InvalidData => {}
                Err(e) => return Err(e),
            }
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        let mut head = Head { key: Zeroizing::new([0; 32]), sha, size };
        getrandom::getrandom(&mut head.key[..]).map_err(|e| io::Error::other(e.to_string()))?;
        let sealed = self.seal_head(&head)?;
        if let Err(e) = self.root.takes(sealed.len()).and_then(|()| file.write_all(&sealed)) {
            drop(fs::remove_file(&path));
            return Err(e);
        }
        Ok(BlobPart { blobs: self.clone(), name: name.to_string(), file, head, claim })
    }

    fn read_slot(&self, file: &mut File, head: &Head, index: u32) -> io::Result<Vec<u8>> {
        let len = piece_len(head.size, index).ok_or_else(|| bad("piece number"))?;
        let mut raw = vec![0u8; len + SEAL];
        file.seek(SeekFrom::Start(HEAD_LEN + u64::from(index) * SLOT_LEN))?;
        file.read_exact(&mut raw).map_err(|e| if e.kind() == ErrorKind::UnexpectedEof { bad("piece") } else { e })?;
        let frame = crate::single_frame(&raw).ok_or_else(|| bad("piece"))?;
        let plain = crate::decrypt_frame(&head.key, &self.root.id, PIECE_SEGMENT, u64::from(index), frame.nonce, frame.ciphertext)
            .map_err(|_| bad("piece"))?;
        if plain.len() == len { Ok(plain) } else { Err(bad("piece")) }
    }

    /// Opens the whole file `name`. One that is damaged is removed.
    ///
    /// # Errors
    /// `NotFound`: it is not here whole; `InvalidData`: it was damaged.
    pub fn read(&self, name: &str, sha256: &str, size: u64) -> io::Result<BlobReader> {
        if !is_secret_id(name) {
            return Err(bad("name"));
        }
        let mut file = File::open(self.whole(name))?;
        let head = self.read_head(&mut file).and_then(|h| {
            if h.sha == sha_of(sha256)? && h.size == size { Ok(h) } else { Err(bad("another file")) }
        });
        let head = head.inspect_err(|e| self.drop_damaged(name, e))?;
        Ok(BlobReader { blobs: self.clone(), name: name.to_string(), file, head, next: 0, plain: Vec::new(), at: 0 })
    }

    /// Piece `index` of the file `name`, whole or not.
    ///
    /// # Errors
    /// `NotFound`, `InvalidData`: that piece is not here.
    pub fn read_some(&self, name: &str, sha256: &str, size: u64, index: u32) -> io::Result<Vec<u8>> {
        match self.read(name, sha256, size) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            whole => return whole?.piece(index),
        }
        let mut file = File::open(self.part(name))?;
        let head = self.read_head(&mut file)?;
        if head.sha != sha_of(sha256)? || head.size != size {
            return Err(bad("another file"));
        }
        self.read_slot(&mut file, &head, index)
    }

    /// Whether the whole file `name` still is what its hash says; one that is
    /// not is removed.
    ///
    /// # Errors
    /// The disk fails.
    pub fn verify(&self, name: &str, sha256: &str, size: u64) -> io::Result<bool> {
        let is_gone = |e: &io::Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData);
        let mut hash = Sha256::new();
        let read = self.read(name, sha256, size).and_then(|mut r| {
            (0..blob_pieces(size)).try_for_each(|i| {
                hash.update(Zeroizing::new(r.piece(i)?).as_slice());
                Ok(())
            })
        });
        match read {
            Ok(()) if hash.finalize().as_slice() == sha_of(sha256)? => Ok(true),
            Ok(()) => {
                self.drop_damaged(name, &bad("another content"));
                Ok(false)
            }
            Err(e) if is_gone(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn drop_damaged(&self, name: &str, why: &io::Error) {
        if why.kind() == ErrorKind::InvalidData {
            tracing::error!(file = %name, error = %why, "store_blob=damaged");
            if let Err(e) = self.remove(name) {
                tracing::warn!(file = %name, error = %e, "store_blob=left");
            }
        }
    }

    /// Test seam: the disk takes `bytes` more.
    #[doc(hidden)]
    pub fn __room(&self, bytes: Option<u64>) {
        self.root.room.store(bytes.map_or(0, |b| b.saturating_add(1)), Ordering::SeqCst);
    }
}

/// The right to write one unfinished file.
struct Claim {
    root: Arc<BlobRoot>,
    path: PathBuf,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.root.busy().remove(&self.path);
    }
}

/// An unfinished file; what it holds stays when this is dropped.
pub struct BlobPart {
    blobs: ExtBlobs,
    name: String,
    file: File,
    head: Head,
    claim: Claim,
}

impl BlobPart {
    /// The pieces that are here and open.
    ///
    /// # Errors
    /// The disk fails.
    pub fn held(&mut self) -> io::Result<Vec<u32>> {
        let mut out = Vec::new();
        for i in 0..blob_pieces(self.head.size) {
            match self.read(i) {
                Ok(_) => out.push(i),
                Err(e) if e.kind() == ErrorKind::InvalidData => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Seals piece `index` into its place, over what was there.
    ///
    /// # Errors
    /// It has another length than its place, or the disk takes it not.
    pub fn put(&mut self, index: u32, plain: &[u8]) -> io::Result<()> {
        if piece_len(self.head.size, index) != Some(plain.len()) {
            return Err(bad("piece length"));
        }
        let sealed = encode_frame(&self.head.key, &self.blobs.root.id, PIECE_SEGMENT, u64::from(index), plain).map_err(io::Error::other)?;
        self.blobs.root.takes(sealed.len())?;
        self.file.seek(SeekFrom::Start(HEAD_LEN + u64::from(index) * SLOT_LEN))?;
        self.file.write_all(&sealed)
    }

    /// Piece `index`.
    ///
    /// # Errors
    /// `InvalidData`: it is not here.
    pub fn read(&mut self, index: u32) -> io::Result<Vec<u8>> {
        self.blobs.read_slot(&mut self.file, &self.head, index)
    }

    /// SHA-256 over all pieces.
    ///
    /// # Errors
    /// One is missing, or the disk fails.
    pub fn digest(&mut self) -> io::Result<[u8; 32]> {
        let mut hash = Sha256::new();
        for i in 0..blob_pieces(self.head.size) {
            hash.update(Zeroizing::new(self.read(i)?).as_slice());
        }
        Ok(hash.finalize().into())
    }

    /// Removes it. Nobody can begin it anew before it is gone.
    ///
    /// # Errors
    /// It is still there.
    pub fn discard(self) -> io::Result<()> {
        self.blobs.remove_part(&self.name)
    }

    /// Makes it whole and durable; what does not match its hash is removed.
    ///
    /// # Errors
    /// `InvalidData`: another content; or the disk fails, or it was removed.
    pub fn finish(mut self) -> io::Result<()> {
        if self.digest()? != self.head.sha {
            self.blobs.remove_part(&self.name)?;
            return Err(bad("another content"));
        }
        self.file.sync_all()?;
        let name = self.name.clone();
        self.settle(&name)
    }

    /// Takes the place of the whole file `name`.
    fn settle(&self, name: &str) -> io::Result<()> {
        let busy = self.blobs.root.busy();
        if busy.get(&self.claim.path).map_or(true, |b| *b == Busy::Gone) {
            return Err(ErrorKind::NotFound.into());
        }
        fs::rename(&self.claim.path, self.blobs.whole(name))?;
        drop(busy);
        #[cfg(unix)]
        File::open(self.blobs.dir())?.sync_all()?;
        Ok(())
    }
}

/// Removed when dropped.
struct Drops(Option<BlobPart>);

impl Drops {
    fn part(&mut self) -> io::Result<&mut BlobPart> {
        self.0.as_mut().ok_or_else(|| bad("gone"))
    }
}

impl Drop for Drops {
    fn drop(&mut self) {
        if let Some(part) = self.0.take() {
            if let Err(e) = part.blobs.remove(&part.name) {
                tracing::warn!(error = %e, "store_blob=left");
            }
        }
    }
}

/// A file as it comes in, hashed on the way; removed unless it is
/// [finished](Self::finish) and [kept](StagedBlob::keep).
pub struct BlobWriter {
    part: Drops,
    piece: Zeroizing<Vec<u8>>,
    hash: Sha256,
    next: u32,
}

impl BlobWriter {
    /// Takes the next bytes.
    ///
    /// # Errors
    /// `InvalidData`: more than announced; `TimedOut`: its room is gone; or the
    /// disk fails.
    pub fn push(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let part = self.part.part()?;
        if part.blobs.lease.is_over() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.hash.update(bytes);
        while !bytes.is_empty() {
            let len = piece_len(part.head.size, self.next).ok_or_else(|| bad("longer than announced"))?;
            let (now, rest) = bytes.split_at(bytes.len().min(len - self.piece.len()));
            self.piece.extend_from_slice(now);
            bytes = rest;
            if self.piece.len() == len {
                part.put(self.next, &self.piece)?;
                self.piece.clear();
                self.next += 1;
            }
        }
        Ok(())
    }

    /// All of it is in and durable.
    ///
    /// # Errors
    /// `InvalidData`: shorter than announced; or the disk fails.
    pub fn finish(mut self) -> io::Result<StagedBlob> {
        let part = self.part.part()?;
        if !self.piece.is_empty() || self.next != blob_pieces(part.head.size) {
            return Err(bad("shorter than announced"));
        }
        part.head.sha = self.hash.finalize().into();
        let sealed = part.blobs.seal_head(&part.head)?;
        part.file.seek(SeekFrom::Start(0))?;
        part.file.write_all(&sealed)?;
        part.file.sync_all()?;
        let (sha256, size) = (hex::encode(part.head.sha), part.head.size);
        Ok(StagedBlob { part: self.part, sha256, size })
    }
}

/// A file that came in whole and nobody pays for yet; removed when dropped.
pub struct StagedBlob {
    part: Drops,
    /// SHA-256 of its bytes, 64 hex.
    pub sha256: String,
    /// Its bytes.
    pub size: u64,
}

impl StagedBlob {
    /// Keeps it as a file of `group`; its name.
    ///
    /// # Errors
    /// The disk fails.
    pub fn keep(mut self, group: &str) -> io::Result<String> {
        let part = self.part.part()?;
        let name = part.blobs.name(group, &self.sha256, self.size);
        part.settle(&name)?;
        self.part.0 = None;
        Ok(name)
    }
}

/// A whole file, read a piece at a time.
pub struct BlobReader {
    blobs: ExtBlobs,
    name: String,
    file: File,
    head: Head,
    next: u32,
    plain: Vec<u8>,
    at: usize,
}

impl BlobReader {
    /// Piece `index`.
    ///
    /// # Errors
    /// `InvalidData`: it was damaged, and the file is removed.
    pub fn piece(&mut self, index: u32) -> io::Result<Vec<u8>> {
        let read = self.blobs.read_slot(&mut self.file, &self.head, index);
        read.inspect_err(|e| self.blobs.drop_damaged(&self.name, e))
    }
}

impl Read for BlobReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.plain.len() {
            if self.next == blob_pieces(self.head.size) {
                return Ok(0);
            }
            self.plain = self.piece(self.next)?;
            (self.next, self.at) = (self.next + 1, 0);
        }
        let n = out.len().min(self.plain.len() - self.at);
        out[..n].copy_from_slice(&self.plain[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests;
