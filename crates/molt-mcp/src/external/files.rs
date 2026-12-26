// SPDX-License-Identifier: GPL-3.0-or-later

//! Files through the door: a raw body in, an attachment out. The bytes pass
//! in small pieces and never lie here whole.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::request::Parts;
use http::{header, HeaderValue, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use molt_core::consulate::client::{ExternalAnswer, ExternalAsk, ExternalCode as Code, ExternalError};
use molt_core::consulate::KeyText;
use molt_core::ext_store::ExtFile;
use molt_engine::{Download, Given, Upload};
use tokio::sync::mpsc;
use tokio::time::timeout_at;

use super::conns::{Carrying, Conn, Pace};
use super::{refusal, reply, Body, Face, Slot, Times};

/// Files of one key under way at the same time, both directions together.
pub(super) const FILES_PER_KEY: usize = 4;
/// Once so many are under way, a key has [`FILES_THEN`] at most.
pub(super) const FILES_MANY: usize = 8;
pub(super) const FILES_THEN: usize = 2;
/// Files of all keys: half of the connections stay for calls.
pub(super) const FILES_AT_ONCE: usize = 16;

/// How long the engine and the client may take over a small file.
pub(super) fn at_most(times: &Times, size: u64) -> Duration {
    times.body + Duration::from_secs(size / times.slowest.max(1))
}

/// Takes the body as one file, piece by piece.
pub(super) async fn take(face: &Face, key: &KeyText, head: &Parts, mut body: Incoming, conn: &Conn, slot: Slot) -> Result<Response<Body>, ExternalError> {
    let named = head.headers.contains_key(header::CONTENT_LENGTH);
    let Some(size) = body.size_hint().exact().filter(|_| named) else {
        let mut r = refusal(&ExternalError::malformed("Content-Length is required"));
        *r.status_mut() = StatusCode::LENGTH_REQUIRED;
        return Ok(r);
    };
    let Given::Upload(to) = face.given(key, ExternalAsk::FileBegin { size }).await? else { return Err(Code::Busy.into()) };
    let mut pace = Pace::new(&face.times);
    // the refusal of a slow one still has to leave
    let _on = conn.carry(pace, face.times.body, slot);
    let Upload { pieces, done } = to;
    while let Some(bytes) = next(&mut body, &mut pace).await? {
        if pieces.send(bytes.into()).await.is_err() {
            break;
        }
    }
    drop(pieces);
    let answer = done.await.map_err(|_| Code::Busy)??;
    Ok(reply(StatusCode::CREATED, &answer.body()))
}

/// The next bytes of a body; `None`: that was all.
async fn next(body: &mut Incoming, pace: &mut Pace) -> Result<Option<Bytes>, ExternalError> {
    loop {
        match timeout_at(pace.until(), body.frame()).await {
            Ok(None) => return Ok(None),
            Ok(Some(Ok(frame))) => {
                let Ok(bytes) = frame.into_data() else { continue };
                pace.moved(bytes.len());
                return Ok(Some(bytes));
            }
            _ => return Err(ExternalError::malformed("incomplete body")),
        }
    }
}

/// A body of at most `most` bytes that brings a file.
pub(super) async fn read(mut body: Incoming, most: usize, mut pace: Pace) -> Result<Bytes, ExternalError> {
    let mut all = Vec::new();
    while let Some(bytes) = next(&mut body, &mut pace).await? {
        if all.len() + bytes.len() > most {
            return Err(Code::TooLarge.into());
        }
        all.extend_from_slice(&bytes);
    }
    Ok(all.into())
}

/// Takes a file that is here whole.
pub(super) async fn store(to: Upload, bytes: Vec<u8>) -> Result<ExternalAnswer, ExternalError> {
    // closed early: `done` says why
    let _ = to.pieces.send(bytes).await;
    drop(to.pieces);
    to.done.await.map_err(|_| Code::Busy)?
}

/// All of a small file.
pub(super) async fn collect(mut from: Download) -> Result<(ExtFile, Vec<u8>), ExternalError> {
    let mut all = Vec::new();
    while let Some(piece) = from.pieces.recv().await {
        all.extend(piece);
    }
    if u64::try_from(all.len()) != Ok(from.file.size) {
        return Err(Code::NotSynced.into());
    }
    Ok((from.file, all))
}

/// The bytes on their way to the client.
struct Sending {
    pieces: mpsc::Receiver<Vec<u8>>,
    left: u64,
    _on: Carrying,
}

impl HttpBody for Sending {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.pieces.poll_recv(cx).map(|piece| {
            let piece = piece?;
            self.left = self.left.saturating_sub(u64::try_from(piece.len()).unwrap_or(u64::MAX));
            Some(Ok(Frame::data(piece.into())))
        })
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    /// Names the length: one that ends early is seen to.
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// `from` as an attachment. Its type stays its sender's word: nothing here
/// says how to show it.
pub(super) fn give(times: &Times, from: Download, conn: &Conn, slot: Slot) -> Response<Body> {
    let Download { file, pieces } = from;
    let on = conn.carry(Pace::new(times), Duration::ZERO, slot);
    let mut r = Response::new(Sending { pieces, left: file.size, _on: on }.boxed());
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CONTENT_DISPOSITION, attachment(&file.name.0));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

/// RFC 6266: a plain name, and the whole one beside it.
fn attachment(name: &str) -> HeaderValue {
    let plain: String = name.chars().map(|c| if matches!(c, ' '..='~') && !matches!(c, '"' | '\\' | '%') { c } else { '_' }).collect();
    let mut whole = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            whole.push(char::from(b));
        } else {
            whole.push_str(&format!("%{b:02X}"));
        }
    }
    let line = format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{whole}");
    HeaderValue::from_str(&line).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}
