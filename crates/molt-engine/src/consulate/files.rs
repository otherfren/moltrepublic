// SPDX-License-Identifier: GPL-3.0-or-later

//! A client's files. A call and its answer go through the engine like any
//! other; the bytes go beside it, between the listener and the disk.

use std::io::ErrorKind;
use std::sync::{Arc, Mutex, PoisonError};

use molt_core::consulate::client::{ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError};
use molt_core::ext_store::ExtFile;
use molt_core::{Command, Reply};
use molt_storage::ext_blobs::{blob_pieces, BlobReader, ExtBlobs, StagedBlob};
use tokio::sync::{mpsc, oneshot};

use crate::WalletHandle;

type Answered = Result<ExternalAnswer, ExternalError>;

/// Pieces between the listener and the disk.
const AHEAD: usize = 2;

/// What a client's call gives.
pub enum Given {
    /// All of it.
    Answer(ExternalAnswer),
    /// To [`ExternalAsk::FileBegin`].
    Upload(Upload),
    /// To [`ExternalAsk::File`].
    Download(Download),
}

/// Takes the bytes of a file. Dropped before all are in, it leaves nothing.
pub struct Upload {
    /// Closed early: `done` says why.
    pub pieces: mpsc::Sender<Vec<u8>>,
    /// Once `pieces` is dropped.
    pub done: oneshot::Receiver<Answered>,
}

/// The bytes of a file.
pub struct Download {
    /// Which one.
    pub file: ExtFile,
    /// Ends early when the disk fails.
    pub pieces: mpsc::Receiver<Vec<u8>>,
}

/// What goes beside a call: no [`Command`] could carry it.
pub(crate) enum Beside {
    /// Where to write; the room is given back once the `Arc` is gone.
    Room(ExtBlobs, Arc<()>),
    Whole(StagedBlob),
    Bytes(BlobReader),
}

/// One call's; empty again once the other side took it.
#[derive(Clone, Default)]
pub(crate) struct Slot(Arc<Mutex<Option<Beside>>>);

impl Slot {
    pub(crate) fn put(&self, b: Beside) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(b);
    }

    pub(crate) fn take(&self) -> Option<Beside> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl WalletHandle {
    /// A client's call with the way for its bytes.
    ///
    /// # Errors
    /// What the client is told.
    pub async fn consulate_call(&self, call: ExternalCall) -> Result<Given, ExternalError> {
        let slot = Slot::default();
        let answer = self.beside(call.clone(), &slot).await?;
        match (answer, slot.take()) {
            (ExternalAnswer::Room { ticket }, Some(Beside::Room(blobs, alive))) => Ok(Given::Upload(self.receive(call, ticket, blobs, alive))),
            (ExternalAnswer::File(file), Some(Beside::Bytes(from))) => send(file, from).await.map(Given::Download),
            (ExternalAnswer::Room { .. } | ExternalAnswer::File(_), _) => Err(Code::Busy.into()),
            (answer, _) => Ok(Given::Answer(answer)),
        }
    }

    async fn beside(&self, call: ExternalCall, slot: &Slot) -> Answered {
        match self.send(Command::ConsulateExternal(call), Some(slot.clone())).await {
            Ok(Reply::ConsulateExternal { result }) => *result,
            _ => Err(Code::Busy.into()),
        }
    }

    fn receive(&self, call: ExternalCall, ticket: u64, blobs: ExtBlobs, alive: Arc<()>) -> Upload {
        let (pieces, mut from) = mpsc::channel::<Vec<u8>>(AHEAD);
        let (say, done) = oneshot::channel();
        let size = if let ExternalAsk::FileBegin { size } = call.ask { size } else { 0 };
        let handle = self.clone();
        tokio::spawn(async move {
            let wrote = tokio::task::spawn_blocking(move || {
                let mut to = blobs.stage(size)?;
                while let Some(bytes) = from.blocking_recv() {
                    to.push(&bytes)?;
                }
                to.finish()
            });
            let answer = match wrote.await {
                Ok(Ok(blob)) => {
                    let slot = Slot::default();
                    slot.put(Beside::Whole(blob));
                    // the key may be revoked by now
                    handle.beside(ExternalCall { ask: ExternalAsk::FileEnd { ticket }, ..call }, &slot).await
                }
                Ok(Err(e)) if e.kind() == ErrorKind::InvalidData => Err(ExternalError::malformed("incomplete body")),
                failed => {
                    if let Ok(Err(e)) = failed {
                        tracing::warn!(error = %e, "consulate_file=not_stored");
                    }
                    Err(Code::Busy.into())
                }
            };
            drop(alive);
            let _ = say.send(answer);
        });
        Upload { pieces, done }
    }
}

/// The first piece is read before the client is told that there is a file.
async fn send(file: ExtFile, mut from: BlobReader) -> Result<Download, ExternalError> {
    let first = tokio::task::spawn_blocking(move || from.piece(0).map(|p| (p, from))).await;
    let Ok(Ok((first, mut from))) = first else { return Err(Code::NotSynced.into()) };
    let (to, pieces) = mpsc::channel(AHEAD);
    let count = blob_pieces(file.size);
    tokio::task::spawn_blocking(move || {
        let mut next = Some(first);
        for i in 1..=count {
            let Some(piece) = next.take() else { return };
            if to.blocking_send(piece).is_err() {
                return;
            }
            // a damaged one is logged where it is read
            next = (i < count).then(|| from.piece(i).ok()).flatten();
        }
    });
    Ok(Download { file, pieces })
}
