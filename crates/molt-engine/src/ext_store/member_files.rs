// SPDX-License-Identifier: GPL-3.0-or-later

//! Files a member attaches or saves (`docs_archive/consulate/external_files.md`). The bytes
//! pass between two places on this disk, off the actor; nothing here looks at
//! what they say.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use molt_core::consulate::ConsulateRefusal;
use molt_core::diplomacy::DiplomacyRefusal;
use molt_core::ext_store::{clean_file_name, files_ok, Book, ExtFile, ExtText, FILES_BYTES_MAX};
use molt_core::{Command, MoltError, Reply, Surface};
use molt_net::ext_frames::Hash;
use molt_storage::ext_blobs::{ExtBlobs, StagedBlob, BLOB_PIECE};
use tokio::sync::{mpsc, oneshot};

use super::files::{BlobAt, Placed};
use super::shelf::StoreRecord;
use super::{Consulate, NotPut, Open, Rules};
use crate::check::verdict::FILE_NOT_PASSED;
use crate::consulate::files::{Beside, Slot};
use crate::diplomacy::Diplomacy;
use crate::{Envelope, State};

const NO_FILE: &str = "no such file";

fn bad(why: impl Into<String>) -> MoltError {
    MoltError::BadPayload(why.into())
}

/// The media type of a file of this name.
fn mime_of(name: &str) -> &'static str {
    let end = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match end.as_str() {
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "odt" => "application/vnd.oasis.opendocument.text",
        _ => "application/octet-stream",
    }
}

/// The plain file at `path`, open, and its size.
pub(super) fn plain_file(path: &Path) -> Result<(File, u64), MoltError> {
    let unread = |e: std::io::Error| bad(format!("file: not readable: {e}"));
    let none = || bad("file: no plain file");
    // before it is opened: a pipe would wait for its other end
    if !std::fs::metadata(path).map_err(unread)?.is_file() {
        return Err(none());
    }
    let file = File::open(path).map_err(unread)?;
    let found = file.metadata().map_err(unread)?;
    match found.len() {
        _ if !found.is_file() => Err(none()),
        0 => Err(bad("file: empty")),
        n if n > FILES_BYTES_MAX => Err(bad(format!("file: at most {FILES_BYTES_MAX} bytes"))),
        n => Ok((file, n)),
    }
}

fn copy_in(blobs: &ExtBlobs, mut from: File, size: u64) -> std::io::Result<StagedBlob> {
    let mut to = blobs.stage(size)?;
    let mut piece = vec![0; BLOB_PIECE];
    loop {
        match from.read(&mut piece)? {
            0 => return to.finish(),
            n => to.push(&piece[..n])?,
        }
    }
}

/// A file on its way in; the engine is asked between the steps.
struct Coming {
    engine: mpsc::Sender<Envelope>,
    workspace: molt_core::WorkspaceId,
    store: Book,
}

impl Coming {
    async fn say(&self, ticket: u64, slot: &Slot, kept: bool) -> Result<(), MoltError> {
        let (reply, hear) = oneshot::channel();
        let cmd = Command::NetExternalFile { store: self.store, ticket, kept };
        let env = Envelope { beside: Some(slot.clone()), ..Envelope::internal_in(self.workspace.clone(), cmd, reply) };
        let gone = || MoltError::Engine("the engine is gone".to_string());
        self.engine.send(env).await.map_err(|_| gone())?;
        hear.await.map_err(|_| gone())?.map(drop)
    }

    async fn run(self, to: String, path: PathBuf, mut file: ExtFile) -> Result<Reply, MoltError> {
        let gone = |e: tokio::task::JoinError| bad(format!("file: {e}"));
        let (from, size) = tokio::task::spawn_blocking(move || plain_file(&path)).await.map_err(gone)??;
        file.size = size;
        files_ok(std::slice::from_ref(&file), 0).map_err(bad)?;
        let slot = Slot::default();
        slot.put(Beside::Want(to, size));
        self.say(0, &slot, false).await?;
        let Some(Beside::Begun(ticket, blobs)) = slot.take() else { return Err(MoltError::Engine("no place for the file".to_string())) };
        let copied = tokio::task::spawn_blocking(move || copy_in(&blobs, from, size)).await;
        match copied.map_err(std::io::Error::other).and_then(|c| c) {
            Ok(blob) => {
                file.sha256.clone_from(&blob.sha256);
                slot.put(Beside::Whole(blob));
            }
            Err(e) => {
                // gives its room back
                let _ = self.say(ticket, &slot, false).await;
                return Err(bad(format!("file: {e}")));
            }
        }
        self.say(ticket, &slot, false).await?;
        let keep = move || match slot.take() {
            Some(Beside::Place(blob, scope)) => blob.keep(&scope).map(|_| true),
            // it was here
            _ => Ok(false),
        };
        match tokio::task::spawn_blocking(keep).await.map_err(std::io::Error::other).and_then(|k| k) {
            Ok(true) => self.say(ticket, &Slot::default(), true).await?,
            Ok(false) => {}
            Err(e) => {
                let _ = self.say(ticket, &Slot::default(), false).await;
                return Err(bad(format!("file: {e}")));
            }
        }
        Ok(Reply::ExternalFile { file })
    }
}

impl State {
    /// [`Command::ExternalFileAdd`].
    pub(crate) fn cmd_external_file_add(
        &mut self,
        store: Book,
        to: &str,
        path: &str,
        name: Option<String>,
        mime: Option<String>,
    ) -> Result<Reply, MoltError> {
        match store {
            Book::Consulate => self.takes_answers(to)?,
            Book::Diplomacy => self.takes_message_files(to)?,
        }
        let path = molt_storage::expand_tilde(&self.host_path(path)?);
        let own = || path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = clean_file_name(&name.unwrap_or_else(own));
        let mime = mime.unwrap_or_else(|| mime_of(&name).to_string());
        // size and hash once it was read
        let file = ExtFile { name: ExtText(name), mime: ExtText(mime), size: 1, sha256: "0".repeat(64) };
        files_ok(std::slice::from_ref(&file), 0).map_err(bad)?;
        if self.ext_files_unready().is_some() {
            return Err(self.not_attached(store, NotPut::FilesUnready));
        }
        let engine = self.cmd_tx.upgrade().ok_or_else(|| MoltError::Engine("the engine is shutting down".to_string()))?;
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("no reply channel".to_string()));
        };
        let coming = Coming { engine, workspace: self.session.active_workspace.clone(), store };
        let to = to.to_string();
        tokio::spawn(async move {
            let _ = reply.send(coming.run(to, path, file).await);
        });
        Ok(Reply::Ack)
    }

    /// The store's word for it.
    fn not_attached(&self, store: Book, why: NotPut) -> MoltError {
        match store {
            Book::Consulate => MoltError::Consulate(self.consulate_not_put(why)),
            Book::Diplomacy => self.not_put(why, DiplomacyRefusal::Full),
        }
    }

    /// [`Command::NetExternalFile`]: without bytes beside it none will come.
    pub(crate) fn cmd_net_external_file(&mut self, store: Book, ticket: u64, kept: bool) -> Result<Reply, MoltError> {
        let done = match store {
            Book::Consulate => self.attach::<Consulate>(ticket, kept),
            Book::Diplomacy => self.attach::<Diplomacy>(ticket, kept),
        };
        done.map(|()| Reply::Ack).map_err(|why| self.not_attached(store, why))
    }

    fn attach<B: Rules>(&mut self, ticket: u64, kept: bool) -> Result<(), NotPut> {
        let beside = self.beside.take();
        if kept {
            return self.ext_file_kept::<B>(ticket).map(drop);
        }
        let (slot, blob) = match beside.and_then(|s| s.take().map(|b| (s, b))) {
            Some((slot, Beside::Want(to, size))) => {
                let (ticket, blobs) = self.ext_file_begin::<B>(&to, true, size)?;
                slot.put(Beside::Begun(ticket, blobs));
                return Ok(());
            }
            Some((slot, Beside::Whole(blob))) => (slot, blob),
            _ => return self.ext_file_staged::<B>(ticket, None).map(drop),
        };
        let placed = self.ext_file_place::<B>(ticket, &blob);
        // one that is not to stay is removed off the actor
        slot.put(match &placed {
            Ok(Placed::At(scope)) => Beside::Place(blob, scope.clone()),
            _ => Beside::Whole(blob),
        });
        placed.map(drop)
    }

    /// [`Command::ExternalFileSave`].
    pub(crate) fn cmd_external_file_save(
        &mut self,
        store: Book,
        id: &str,
        version: Option<&str>,
        sha256: &str,
        dest: Option<String>,
    ) -> Result<Reply, MoltError> {
        let dest = dest.map(|d| self.host_path(&d)).transpose()?;
        let (file, from) = self.member_file(store, id, version, sha256)?;
        let dest = crate::transfer::DestSpec { explicit: dest, default_dir: self.session.settings.download_dir.clone() };
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("no reply channel".to_string()));
        };
        let write = move || {
            let mut from = from.open().map_err(|e| format!("reading: {e}"))?;
            crate::transfer::land(&dest, &clean_file_name(&file.name.0), |to| std::io::copy(&mut from, to))
        };
        drop(super::files::off_actor(move || {
            let saved = write().map(|(path, bytes)| Reply::ExternalFileSaved { path: path.display().to_string(), bytes });
            drop(reply.send(saved.map_err(|e| bad(format!("file: {e}")))));
        }));
        Ok(Reply::Ack)
    }

    /// [`Command::ReadExternalFile`].
    pub(crate) fn cmd_read_external_file(&mut self, store: Book, id: &str, version: Option<&str>, sha256: &str, cap: u64) -> Result<Reply, MoltError> {
        let (file, from) = self.member_file(store, id, version, sha256)?;
        if file.size > cap {
            return Err(bad("file: too large to show"));
        }
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("no reply channel".to_string()));
        };
        drop(super::files::off_actor(move || {
            let bytes = from.read_all(&file).map(|bytes| Reply::UploadBytes { bytes });
            drop(reply.send(bytes.ok_or_else(|| bad("file: not readable"))));
        }));
        Ok(Reply::Ack)
    }

    /// A file of a request, an answer or a message, if this caller may have it.
    fn member_file(&self, store: Book, id: &str, version: Option<&str>, sha256: &str) -> Result<(ExtFile, BlobAt), MoltError> {
        match store {
            Book::Consulate => {
                self.require_feature(Surface::Consulate)?;
                let o = self.ext.open.as_ref().ok_or(MoltError::Consulate(ConsulateRefusal::StoreBehind))?;
                self.consulate_file(o, id, version, sha256)
            }
            Book::Diplomacy => self.message_file(id, sha256),
        }
    }

    /// File `sha256` of the record of `root` that is `of` these, if this caller
    /// may have it; the text it belongs to passed.
    pub(crate) fn file_of<B: Rules>(
        &self,
        o: &Open<B>,
        root: &Hash,
        of: impl Fn(&B::Rec) -> bool,
        sha256: &str,
    ) -> Result<(ExtFile, BlobAt), MoltError> {
        let named = o.shelf.root(root).and_then(|e| {
            let h = e.records().find(|h| of(&h.rec))?;
            let a = h.rec.attached(&e.group)?;
            Some((h.hash, a.ours, a.files.iter().find(|f| f.sha256 == sha256)?))
        });
        let (rec, ours, f) = named.ok_or_else(|| bad(NO_FILE))?;
        if !ours {
            self.file_passes(B::BOOK, f)?;
        }
        let at = self.ext_file_at(o, root, &rec, sha256).ok_or_else(|| bad("file: not here yet"))?;
        Ok((f.clone(), at))
    }

    /// Whether the running command's caller may have the bytes of `f`, a file
    /// from outside whose text passed.
    fn file_passes(&self, store: Book, f: &ExtFile) -> Result<(), MoltError> {
        let shut = self.caller != crate::Caller::Window && self.session.settings.consulate_check;
        if shut && !self.file_state(store, f, true).passes() {
            return Err(MoltError::Check(FILE_NOT_PASSED));
        }
        Ok(())
    }
}
