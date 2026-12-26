// SPDX-License-Identifier: GPL-3.0-or-later

//! The external listener (`docs_archive/consulate/consulate.md`): REST and MCP for clients
//! that are no members, on localhost and a port of its own. Nothing here
//! reaches a member tool; the one command it sends is
//! [`molt_core::Command::ConsulateExternal`].

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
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
use molt_engine::{Given, WalletHandle};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::log_throttle::LogThrottle;
use conns::{Conn, Conns, Pace, Socket};

mod bridge;
mod conns;
mod files;
mod rest;
#[cfg(test)]
mod tests;
mod tools;

/// Calls of one key at the same time.
const CALLS_PER_KEY: usize = 4;
const HEADERS_MAX: usize = 16 * 1024;
/// A body on the wire: 64 KiB of content, escaped.
const BODY_MAX: usize = 512 * 1024;
/// The same at the MCP door, where a small file comes as base64.
const MCP_BODY_MAX: usize = BODY_MAX + tools::FILE_MAX.div_ceil(3) * 4;
/// Bodies of calls that keep this side waiting: with the files they leave a
/// quarter of the connections to calls that come whole.
const SLOW_BODIES: usize = 8;
const SLOW_BODIES_PER_KEY: usize = 2;
/// Files and slow bodies of a key together: one of its connections stays for a
/// short call.
const LONG_PER_KEY: usize = conns::CONNECTIONS_PER_KEY - 1;
/// A header value longer than this holds no key.
const KEY_MAX: usize = 256;

type Body = BoxBody<Bytes, Infallible>;
type Answered = Result<Given, ExternalError>;
/// The engine as a client reaches it.
type Ask = Arc<dyn Fn(ExternalCall) -> Pin<Box<dyn Future<Output = Answered> + Send>> + Send + Sync>;

#[derive(Debug, Clone, Copy)]
struct Times {
    /// A connection ends this long after its last good key, or its opening.
    stranger: Duration,
    /// Until a request's headers are here, waiting for them included.
    headers: Duration,
    /// A connection that says nothing keeps its place at least this long.
    quiet: Duration,
    body: Duration,
    /// A connection takes no new request after this.
    life: Duration,
    /// What its last answer then gets.
    drain: Duration,
    /// A file moves at least so many bytes a second, `body` aside.
    slowest: u64,
    /// A port that did not open is tried again after this.
    retry: Duration,
}

const TIMES: Times = Times {
    stranger: Duration::from_secs(10),
    headers: Duration::from_secs(10),
    quiet: Duration::from_millis(50),
    body: Duration::from_secs(30),
    life: Duration::from_secs(300),
    drain: Duration::from_secs(40),
    slowest: 32 * 1024,
    retry: Duration::from_secs(5),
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
        Box::pin(async move { handle.consulate_call(call).await })
    })
}

async fn serve_door(mut door: watch::Receiver<Door>, ask: Ask, times: Times) {
    let mut noted = false;
    loop {
        let now = door.borrow_and_update().clone();
        let opened = match listener(&now).await {
            Ok(None) => Ok(None),
            Ok(Some((ports, scope))) => Acceptor::new(ports, &now, scope, ask.clone(), times).map(Some),
            Err(e) => Err(e),
        };
        let failed = opened.is_err();
        let mut up = opened.unwrap_or_else(|e| {
            if !noted {
                tracing::warn!(port = now.port, error = %e, "consulate_door=closed");
            }
            None
        });
        noted = failed;
        let was_up = up.is_some();
        if let Some(up) = &up {
            let both = up.ports.second.is_some();
            tracing::info!(bind = %now.bind, both, port = now.port, rest = now.rest, mcp = now.mcp, "consulate_door=open");
        }
        let again = tokio::time::sleep(times.retry);
        tokio::pin!(again);
        loop {
            tokio::select! {
                changed = door.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    noted = false;
                    break;
                }
                () = &mut again, if failed => break,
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

/// The port on both loopbacks: a client that says `localhost` may reach
/// either.
struct Ports {
    first: TcpListener,
    /// `None`: this machine has only one.
    second: Option<TcpListener>,
}

impl Ports {
    /// `at` must be there; the other one only where the machine has it.
    async fn bind(at: SocketAddr) -> std::io::Result<Self> {
        let first = bind(at).await?;
        let other: IpAddr = if at.is_ipv4() { Ipv6Addr::LOCALHOST.into() } else { Ipv4Addr::LOCALHOST.into() };
        let second = match bind(SocketAddr::new(other, first.local_addr()?.port())).await {
            Ok(second) => Some(second),
            Err(e) if not_here(&e) => None,
            Err(e) => return Err(e),
        };
        Ok(Self { first, second })
    }

    /// Cancel-safe.
    async fn accept(&self) -> std::io::Result<TcpStream> {
        let second = async {
            match &self.second {
                Some(l) => l.accept().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            one = self.first.accept() => one,
            one = second => one,
        }
        .map(|(sock, _)| sock)
    }
}

/// Binds `at` and nothing else; an error names it.
async fn bind(at: SocketAddr) -> std::io::Result<TcpListener> {
    let named = |e: std::io::Error| Unbound { at, why: e };
    let listener = TcpListener::bind(at).await.map_err(|e| std::io::Error::new(e.kind(), named(e)))?;
    let is = listener.local_addr()?;
    if is.ip() != at.ip() || (at.port() != 0 && is != at) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "bound elsewhere"));
    }
    Ok(listener)
}

#[derive(Debug)]
struct Unbound {
    at: SocketAddr,
    why: std::io::Error,
}

impl std::fmt::Display for Unbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.at, self.why)
    }
}

impl std::error::Error for Unbound {}

/// EAFNOSUPPORT, which has no [`std::io::ErrorKind`].
const NO_FAMILY: i32 = if cfg!(windows) {
    10_047
} else if cfg!(target_os = "linux") {
    97
} else {
    47
};

/// Whether the machine lacks the address or its whole family; anything else
/// keeps the door closed.
fn not_here(e: &std::io::Error) -> bool {
    let os = e.get_ref().and_then(|e| e.downcast_ref::<Unbound>()).and_then(|u| u.why.raw_os_error());
    e.kind() == std::io::ErrorKind::AddrNotAvailable || os == Some(NO_FAMILY)
}

/// The bound ports and the republic they serve; `None`: nothing to serve.
async fn listener(door: &Door) -> std::io::Result<Option<(Ports, u64)>> {
    let Some(scope) = door.open.filter(|_| door.rest || door.mcp) else { return Ok(None) };
    let at = door_addr(&door.bind, door.port).map_err(|why| std::io::Error::new(std::io::ErrorKind::InvalidInput, why))?;
    Ok(Some((Ports::bind(at).await?, scope)))
}

/// The bound ports and their connections. Dropping it closes all of them.
struct Acceptor {
    ports: Ports,
    face: Face,
    conns: Arc<Conns>,
    tasks: JoinSet<()>,
}

impl Acceptor {
    fn new(ports: Ports, door: &Door, scope: u64, ask: Ask, times: Times) -> std::io::Result<Self> {
        let face = Face {
            port: ports.first.local_addr()?.port(),
            rest: door.rest,
            mcp: door.mcp.then(|| tools::service(ask.clone(), scope)),
            scope,
            ask,
            calls: Arc::default(),
            files: Arc::default(),
            long: Arc::default(),
            slow: Arc::default(),
            throttle: Arc::new(LogThrottle::default()),
            times,
        };
        Ok(Self { ports, face, conns: Conns::new(times.stranger, times.quiet), tasks: JoinSet::new() })
    }

    /// Dropped while it waits for a place, it closes the connection it holds:
    /// only the end of the acceptor does that.
    async fn accept_one(&mut self) {
        while let Some(ended) = self.tasks.try_join_next() {
            if ended.is_err_and(|e| e.is_panic()) {
                tracing::error!("consulate_client=panicked");
            }
        }
        let sock = match self.ports.accept().await {
            Ok(sock) => sock,
            Err(e) => {
                tracing::warn!(error = %e, "consulate_accept=failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                return;
            }
        };
        let (face, tasks) = (self.face.clone(), &mut self.tasks);
        if self.conns.room().await {
            self.conns.open(|conn| tasks.spawn(face.serve(sock, conn)));
        } else {
            face.note("external_full");
        }
    }
}

/// Calls or files under way, per key id.
#[derive(Default)]
struct Calls(Mutex<HashMap<String, usize>>);

struct Slot {
    calls: Arc<Calls>,
    key: String,
    /// Its place among [`LONG_PER_KEY`].
    _long: Option<Box<Slot>>,
}

impl Calls {
    /// `None`: all keys together have `most` of them, or `key` as many as `each`
    /// gives it beside so many.
    fn take(self: &Arc<Self>, key: &str, each: impl Fn(usize) -> usize, most: usize) -> Option<Slot> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = all.values().sum();
        if taken >= most || all.get(key).is_some_and(|n| *n >= each(taken)) {
            return None;
        }
        *all.entry(key.to_string()).or_default() += 1;
        Some(Slot { calls: self.clone(), key: key.to_string(), _long: None })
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
    Upload,
    /// An [`ExternalAsk::File`].
    Download(ExternalAsk),
    Mcp,
    Bridge(bridge::Call),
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
    files: Arc<Calls>,
    /// See [`SLOW_BODIES`].
    slow: Arc<Calls>,
    long: Arc<Calls>,
    throttle: Arc<LogThrottle>,
    times: Times,
}

impl Face {
    async fn serve(self, sock: TcpStream, place: Conn) {
        let times = self.times;
        let (face, held) = (&self, &place);
        let svc = service_fn(move |req: Request<Incoming>| async move { Ok::<_, Infallible>(face.answer(req, held).await) });
        let io = TokioIo::new(Socket { tcp: sock, conn: place.clone() });
        let conn = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(times.headers)
            .max_buf_size(HEADERS_MAX)
            .serve_connection(io, svc);
        tokio::pin!(conn);
        // how a client's connection breaks is no news of this node
        tokio::select! {
            _ = conn.as_mut() => return,
            () = place.strange() => return,
            () = place.overdue() => return,
            () = tokio::time::sleep(times.life) => {}
        }
        conn.as_mut().graceful_shutdown();
        loop {
            tokio::select! {
                _ = conn.as_mut() => return,
                () = place.overdue() => return,
                () = tokio::time::sleep(times.drain) => {}
            }
            // a file has its own time
            if !place.carries() {
                return;
            }
        }
    }

    async fn answer(&self, req: Request<Incoming>, conn: &Conn) -> Response<Body> {
        let mut r = self.admit(req, conn).await.unwrap_or_else(|e| refusal(&e));
        // one that brought or took a file takes no more requests
        if !conn.answered() || conn.carries() {
            r.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        r
    }

    /// The order is part of the contract: nothing of a body is read before
    /// the key is good.
    async fn admit(&self, req: Request<Incoming>, conn: &Conn) -> Result<Response<Body>, ExternalError> {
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
        conn.asked();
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
        if !conn.good(&id) {
            return Err(Code::Busy.into());
        }
        // no other call is as long as a file over MCP may be
        let long = matches!(route, Route::Mcp) && body.size_hint().lower() > len64(BODY_MAX);
        let slot = match route {
            Route::Upload | Route::Download(_) | Route::Bridge(bridge::Call::File { .. }) => self.file_slot(&id),
            _ if long => self.file_slot(&id),
            _ => self.calls.take(&id, |_| CALLS_PER_KEY, usize::MAX).ok_or(Code::Busy.into()),
        }?;
        if head.uri.query().is_some() && !matches!(route, Route::Bridge(_)) {
            return Err(ExternalError::malformed("no query here"));
        }
        let ask = match route {
            Route::Ask(ask) | Route::Download(ask) if body.is_end_stream() => ask,
            Route::Ask(_) | Route::Download(_) => return Err(ExternalError::malformed("no body here")),
            Route::Submit => rest::submission(&self.read(&head, body, &id, BODY_MAX).await?)?,
            Route::Bridge(call) => {
                let body = match call.body_max() {
                    Some(max) => self.read(&head, body, &id, max).await?,
                    None if body.is_end_stream() => Bytes::new(),
                    None => return Err(ExternalError::malformed("no body here")),
                };
                ExternalAsk::Bridge(call.ask(head.uri.query(), &body)?)
            }
            Route::Upload => return files::take(self, &key, &head, body, conn, slot).await,
            Route::Mcp => {
                let Some(mcp) = self.mcp.as_ref() else { return Err(Code::NotFound.into()) };
                let time = files::at_most(&self.times, len64(tools::FILE_MAX));
                // the refusal of a slow one still has to leave
                let spare = time + self.times.body;
                let (bytes, on) = if long {
                    json_only(&head)?;
                    if body.size_hint().lower() > len64(MCP_BODY_MAX) {
                        return Err(Code::TooLarge.into());
                    }
                    let pace = Pace::new(&self.times);
                    let on = conn.carry(pace, spare, slot);
                    let bytes = files::read(body, MCP_BODY_MAX, pace).await?;
                    if !tools::moves_a_file(&bytes) {
                        return Err(Code::TooLarge.into());
                    }
                    (bytes, Some(on))
                } else {
                    let bytes = self.read(&head, body, &id, BODY_MAX).await?;
                    let mut on = None;
                    if tools::moves_a_file(&bytes) {
                        on = Some(conn.carry(Pace::new(&self.times), spare, self.file_slot(&id)?));
                        drop(slot);
                    }
                    (bytes, on)
                };
                let until = on.is_some().then(|| Instant::now() + time);
                return Ok(tools::answer(mcp, head, bytes, key, until).await);
            }
        };
        let answer = match self.given(&key, ask).await? {
            Given::Answer(ExternalAnswer::Bridge(told)) => return Ok(bridge::reply(told)),
            Given::Answer(answer) => answer,
            Given::Download(from) => return Ok(files::give(&self.times, from, conn, slot)),
            Given::Upload(_) => return Err(Code::Busy.into()),
        };
        let created = matches!(answer, ExternalAnswer::Request { created: true, .. });
        Ok(reply(if created { StatusCode::CREATED } else { StatusCode::OK }, &answer.body()))
    }

    fn file_slot(&self, key: &str) -> Result<Slot, ExternalError> {
        let each = |taken| if taken >= files::FILES_MANY { files::FILES_THEN } else { files::FILES_PER_KEY };
        self.long_slot(&self.files, key, each, files::FILES_AT_ONCE)
    }

    fn long_slot(&self, of: &Arc<Calls>, key: &str, each: impl Fn(usize) -> usize, most: usize) -> Result<Slot, ExternalError> {
        let long = self.long.take(key, |_| LONG_PER_KEY, usize::MAX).ok_or(Code::Busy)?;
        let mut slot = of.take(key, each, most).ok_or(Code::Busy)?;
        slot._long = Some(Box::new(long));
        Ok(slot)
    }

    fn route(&self, head: &Parts) -> Result<Route, Miss> {
        let path = head.uri.path();
        if path == "/mcp" && self.mcp.is_some() {
            return if head.method == http::Method::POST { Ok(Route::Mcp) } else { Err(Miss::Method("POST")) };
        }
        if self.rest { rest::route(&head.method, path) } else { Err(Miss::Path) }
    }

    /// A call without bytes beside it.
    async fn call(&self, key: &KeyText, ask: ExternalAsk) -> Result<ExternalAnswer, ExternalError> {
        match self.given(key, ask).await? {
            Given::Answer(answer) => Ok(answer),
            _ => Err(Code::Busy.into()),
        }
    }

    async fn given(&self, key: &KeyText, ask: ExternalAsk) -> Answered {
        (self.ask)(ExternalCall { key: key.clone(), ask, scope: Some(self.scope) }).await
    }

    /// A whole JSON body of the key `id`, at most `max` bytes, bounded in time.
    async fn read(&self, head: &Parts, body: Incoming, id: &str, max: usize) -> Result<Bytes, ExternalError> {
        json_only(head)?;
        if body.size_hint().lower() > len64(max) {
            return Err(Code::TooLarge.into());
        }
        let all = tokio::time::timeout(self.times.body, Limited::new(body, max).collect());
        tokio::pin!(all);
        let all = match tokio::time::timeout(self.times.quiet, all.as_mut()).await {
            Ok(all) => all,
            Err(_) => {
                let _slot = self.long_slot(&self.slow, id, |_| SLOW_BODIES_PER_KEY, SLOW_BODIES)?;
                all.await
            }
        };
        match all {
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

fn json_only(head: &Parts) -> Result<(), ExternalError> {
    let kind = head.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let json = kind.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json");
    if json { Ok(()) } else { Err(ExternalError::malformed("Content-Type: application/json")) }
}

fn len64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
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
    reply_bytes(status, Bytes::from(body.to_string()))
}

/// `body`: JSON.
fn reply_bytes(status: StatusCode, body: Bytes) -> Response<Body> {
    let mut r = Response::new(Full::new(body).boxed());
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
fn addr_of(a: &Acceptor) -> SocketAddr {
    a.ports.first.local_addr().expect("bound")
}
