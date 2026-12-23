// SPDX-License-Identifier: GPL-3.0-or-later

//! The external listener (`docs/11_consulate.md`): REST and MCP for clients
//! that are no members, on localhost and a port of its own. Nothing here
//! reaches a member tool; the one command it sends is
//! [`Command::ConsulateExternal`].

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::request::Parts;
use http::{header, HeaderMap, HeaderValue, Request, Response, StatusCode};
use http_body_util::{combinators::BoxBody, BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use molt_core::consulate::client::{
    door_addr, Door, ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError,
};
use molt_core::consulate::KeyText;
use molt_core::{Command, Reply};
use molt_engine::WalletHandle;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;

use crate::log_throttle::LogThrottle;

mod rest;
#[cfg(test)]
mod tests;
mod tools;

/// Open connections.
const CONNECTIONS: usize = 32;
/// Calls of one key at the same time.
const CALLS_PER_KEY: usize = 4;
const HEADERS_MAX: usize = 16 * 1024;
/// A body on the wire: 64 KiB of content, escaped.
const BODY_MAX: usize = 512 * 1024;
/// A header value longer than this holds no key.
const KEY_MAX: usize = 256;

type Body = BoxBody<Bytes, Infallible>;
type Answered = Result<ExternalAnswer, ExternalError>;
/// The engine as a client reaches it.
type Ask = Arc<dyn Fn(ExternalCall) -> Pin<Box<dyn Future<Output = Answered> + Send>> + Send + Sync>;

#[derive(Debug, Clone, Copy)]
struct Times {
    /// A connection without a valid key ends after this.
    stranger: Duration,
    /// Until a request's headers are here, waiting for them included.
    headers: Duration,
    body: Duration,
    /// A connection takes no new request after this.
    life: Duration,
    /// What its last answer then gets.
    drain: Duration,
}

const TIMES: Times = Times {
    stranger: Duration::from_secs(10),
    headers: Duration::from_secs(10),
    body: Duration::from_secs(30),
    life: Duration::from_secs(300),
    drain: Duration::from_secs(40),
};

/// Serves the clients while the settings, the open republic and its charter
/// say so.
pub async fn serve_external(handle: WalletHandle) {
    let door = handle.consulate_door();
    serve_door(door, engine(handle), TIMES).await;
}

fn engine(handle: WalletHandle) -> Ask {
    Arc::new(move |call| {
        let handle = handle.clone();
        Box::pin(async move {
            match handle.execute(Command::ConsulateExternal(call)).await {
                Ok(Reply::ConsulateExternal { result }) => *result,
                _ => Err(Code::Busy.into()),
            }
        })
    })
}

async fn serve_door(mut door: watch::Receiver<Door>, ask: Ask, times: Times) {
    loop {
        let now = door.borrow_and_update().clone();
        let mut up = match listener(&now).await {
            Ok(None) => None,
            Ok(Some((listener, scope))) => match Acceptor::new(listener, &now, scope, ask.clone(), times) {
                Ok(up) => {
                    tracing::info!(bind = %now.bind, port = now.port, rest = now.rest, mcp = now.mcp, "consulate_door=open");
                    Some(up)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "consulate_door=closed");
                    None
                }
            },
            Err(why) => {
                tracing::warn!(port = now.port, error = %why, "consulate_door=closed");
                None
            }
        };
        let was_up = up.is_some();
        loop {
            tokio::select! {
                changed = door.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                () = async {
                    match up.as_mut() {
                        Some(up) => up.accept_one().await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
        // the port and every connection close before it opens for another republic
        drop(up);
        if was_up {
            tracing::info!("consulate_door=closed");
        }
    }
}

/// The bound port and the republic it serves; `None`: nothing to serve.
async fn listener(door: &Door) -> std::io::Result<Option<(TcpListener, u64)>> {
    let Some(scope) = door.open.filter(|_| door.rest || door.mcp) else { return Ok(None) };
    let refused = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, why.to_string());
    let at = door_addr(&door.bind, door.port).map_err(refused)?;
    let listener = TcpListener::bind(at).await?;
    if listener.local_addr()? != at {
        return Err(refused("bound elsewhere"));
    }
    Ok(Some((listener, scope)))
}

/// The bound port and its connections. Dropping it closes all of them.
struct Acceptor {
    listener: TcpListener,
    face: Face,
    slots: Arc<Semaphore>,
    conns: JoinSet<()>,
}

impl Acceptor {
    fn new(listener: TcpListener, door: &Door, scope: u64, ask: Ask, times: Times) -> std::io::Result<Self> {
        let face = Face {
            port: listener.local_addr()?.port(),
            rest: door.rest,
            mcp: door.mcp.then(|| tools::service(ask.clone(), scope)),
            scope,
            ask,
            calls: Arc::default(),
            throttle: Arc::new(LogThrottle::default()),
            times,
        };
        Ok(Self { listener, face, slots: Arc::new(Semaphore::new(CONNECTIONS)), conns: JoinSet::new() })
    }

    /// Cancel-safe: its only awaits before the spawn are the accept and a pause.
    async fn accept_one(&mut self) {
        while let Some(ended) = self.conns.try_join_next() {
            if ended.is_err_and(|e| e.is_panic()) {
                tracing::error!("consulate_client=panicked");
            }
        }
        let (sock, _) = match self.listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!(error = %e, "consulate_accept=failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                return;
            }
        };
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            self.face.note("external_full");
            return;
        };
        let face = self.face.clone();
        self.conns.spawn(async move {
            let _slot = slot;
            face.serve(sock).await;
        });
    }
}

/// Calls under way, per key id.
#[derive(Default)]
struct Calls(Mutex<HashMap<String, usize>>);

struct Slot {
    calls: Arc<Calls>,
    key: String,
}

impl Calls {
    fn take(self: &Arc<Self>, key: &str) -> Option<Slot> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let n = all.entry(key.to_string()).or_default();
        if *n >= CALLS_PER_KEY {
            return None;
        }
        *n += 1;
        Some(Slot { calls: self.clone(), key: key.to_string() })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut all = self.calls.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = all.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.key);
            }
        }
    }
}

/// What a request goes to.
enum Route {
    Submit,
    Ask(ExternalAsk),
    Mcp,
}

/// What a connection needs.
#[derive(Clone)]
struct Face {
    port: u16,
    rest: bool,
    mcp: Option<tools::Service>,
    scope: u64,
    ask: Ask,
    calls: Arc<Calls>,
    throttle: Arc<LogThrottle>,
    times: Times,
}

impl Face {
    async fn serve(self, sock: TcpStream) {
        let known = AtomicBool::new(false);
        let times = self.times;
        let (face, seen) = (&self, &known);
        let svc = service_fn(move |req: Request<Incoming>| async move { Ok::<_, Infallible>(face.answer(req, seen).await) });
        let conn = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(times.headers)
            .max_buf_size(HEADERS_MAX)
            .serve_connection(TokioIo::new(sock), svc);
        tokio::pin!(conn);
        // how a client's connection breaks is no news of this node
        tokio::select! {
            _ = conn.as_mut() => return,
            () = tokio::time::sleep(times.stranger) => {}
        }
        if !known.load(Ordering::Acquire) {
            return;
        }
        tokio::select! {
            _ = conn.as_mut() => return,
            () = tokio::time::sleep(times.life) => {}
        }
        conn.as_mut().graceful_shutdown();
        let _ = tokio::time::timeout(times.drain, conn).await;
    }

    async fn answer(&self, req: Request<Incoming>, known: &AtomicBool) -> Response<Body> {
        self.admit(req, known).await.unwrap_or_else(|e| refusal(&e))
    }

    /// The order is part of the contract: nothing of a body is read before
    /// the key is good.
    async fn admit(&self, req: Request<Incoming>, known: &AtomicBool) -> Result<Response<Body>, ExternalError> {
        let (mut head, body) = req.into_parts();
        let key = take_key(&mut head.headers);
        if head.method == http::Method::OPTIONS {
            return Ok(wrong_method("GET, POST"));
        }
        if !from_here(&head, self.port) {
            return Err(Code::Forbidden.into());
        }
        let route = match self.route(&head) {
            Ok(route) => route,
            Err(Miss::Path) => return Err(Code::NotFound.into()),
            Err(Miss::Method(allow)) => return Ok(wrong_method(allow)),
        };
        let id = match self.call(&key, ExternalAsk::Check).await {
            Ok(ExternalAnswer::Checked { key, .. }) => key,
            Ok(_) => return Err(Code::Busy.into()),
            Err(e) => {
                if e.code == Code::InvalidKey {
                    self.note("external_key");
                }
                return Err(e);
            }
        };
        known.store(true, Ordering::Release);
        let _slot = self.calls.take(&id).ok_or(Code::Busy)?;
        if head.uri.query().is_some() {
            return Err(ExternalError::malformed("no query here"));
        }
        let ask = match route {
            Route::Ask(ask) if body.is_end_stream() => ask,
            Route::Ask(_) => return Err(ExternalError::malformed("no body here")),
            Route::Submit => rest::submission(&self.read(&head, body).await?)?,
            Route::Mcp => {
                let bytes = self.read(&head, body).await?;
                let Some(mcp) = self.mcp.as_ref() else { return Err(Code::NotFound.into()) };
                return Ok(tools::answer(mcp, head, bytes, key).await);
            }
        };
        let answer = self.call(&key, ask).await?;
        let created = matches!(answer, ExternalAnswer::Request { created: true, .. });
        Ok(reply(if created { StatusCode::CREATED } else { StatusCode::OK }, &answer.body()))
    }

    fn route(&self, head: &Parts) -> Result<Route, Miss> {
        let path = head.uri.path();
        if path == "/mcp" && self.mcp.is_some() {
            return if head.method == http::Method::POST { Ok(Route::Mcp) } else { Err(Miss::Method("POST")) };
        }
        if self.rest { rest::route(&head.method, path) } else { Err(Miss::Path) }
    }

    async fn call(&self, key: &KeyText, ask: ExternalAsk) -> Answered {
        (self.ask)(ExternalCall { key: key.clone(), ask, scope: Some(self.scope) }).await
    }

    /// A whole JSON body, bounded in size and time.
    async fn read(&self, head: &Parts, body: Incoming) -> Result<Bytes, ExternalError> {
        let kind = head.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
        if !kind.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json") {
            return Err(ExternalError::malformed("Content-Type: application/json"));
        }
        if body.size_hint().lower() > u64::try_from(BODY_MAX).unwrap_or(u64::MAX) {
            return Err(Code::TooLarge.into());
        }
        match tokio::time::timeout(self.times.body, Limited::new(body, BODY_MAX).collect()).await {
            Ok(Ok(all)) => Ok(all.to_bytes()),
            Ok(Err(e)) if e.is::<LengthLimitError>() => Err(Code::TooLarge.into()),
            _ => Err(ExternalError::malformed("incomplete body")),
        }
    }

    /// A line a minute at most, with the count; it names no key.
    fn note(&self, what: &'static str) {
        if let Some(d) = self.throttle.hit(what, None) {
            tracing::warn!(count = d.count, window_s = d.window_s, "consulate_refused={what}");
        }
    }
}

enum Miss {
    Path,
    /// What is allowed there.
    Method(&'static str),
}

/// Takes the key out of the headers: nothing after this sees it there.
fn take_key(headers: &mut HeaderMap) -> KeyText {
    let mut all = headers.get_all(header::AUTHORIZATION).iter();
    let one = all.next().filter(|_| all.next().is_none()).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let key = one.split_once(' ').filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer")).map_or("", |(_, key)| key.trim());
    let key = KeyText(if key.len() > KEY_MAX { String::new() } else { key.to_string() });
    headers.remove(header::AUTHORIZATION);
    key
}

/// No browser, and addressed to this port under a name of this machine: a
/// page elsewhere, or a name rebound to localhost, must not get through.
fn from_here(head: &Parts, port: u16) -> bool {
    let port = port.to_string();
    let ours = |name: &str| {
        ["127.0.0.1", "localhost", "[::1]"].iter().any(|own| {
            let (host, rest) = name.split_at_checked(own.len()).unwrap_or(("", name));
            host.eq_ignore_ascii_case(own) && (rest.is_empty() || rest.strip_prefix(':') == Some(port.as_str()))
        })
    };
    let mut hosts = head.headers.get_all(header::HOST).iter();
    let host = hosts.next().filter(|_| hosts.next().is_none()).and_then(|v| v.to_str().ok());
    host.is_some_and(ours)
        && head.uri.authority().map_or(true, |a| ours(a.as_str()))
        && !head.headers.contains_key(header::ORIGIN)
        && head.headers.get_all("sec-fetch-site").iter().all(|v| v.as_bytes() == b"none")
}

fn reply(status: StatusCode, body: &Value) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::from(body.to_string())).boxed());
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

fn refusal(e: &ExternalError) -> Response<Body> {
    let status = StatusCode::from_u16(e.code.http()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut r = reply(status, &serde_json::to_value(e).unwrap_or_default());
    if let Some(secs) = e.retry_after_seconds {
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    if e.code == Code::InvalidKey {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    r
}

fn wrong_method(allow: &'static str) -> Response<Body> {
    let mut r = refusal(&ExternalError::malformed("method not allowed"));
    *r.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    r.headers_mut().insert(header::ALLOW, HeaderValue::from_static(allow));
    r
}

/// The bound address, for tests.
#[cfg(test)]
fn addr_of(a: &Acceptor) -> std::net::SocketAddr {
    a.listener.local_addr().expect("bound")
}
