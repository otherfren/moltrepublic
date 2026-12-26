// SPDX-License-Identifier: GPL-3.0-or-later

//! The listener against an engine that notes what reached it.

use std::time::Instant;

use molt_core::consulate::client::{
    ExternalStatus, IntakeState, JsonPart, QueueEntry, QueueKind, RequestResult, RequestStatus, POLL_AFTER_SECS,
};
use molt_core::consulate::door::{BridgeAsk, BridgeTold};
use molt_core::ext_store::ExtText;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::conns::{CONNECTIONS, CONNECTIONS_PER_KEY};
use super::*;

mod bridge;
mod files;

const SECRET: &str = "S3cretS3cretS3cretS3cretS3cretS3cretS3cretS3";
const ID: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

fn good() -> String {
    format!("mrk_0123456789abcdef_{SECRET}")
}

/// Another client's.
/// Any number of keys more.
fn nth(n: usize) -> String {
    format!("mrk_{n:016x}_{SECRET}")
}

fn other() -> String {
    format!("mrk_fedcba9876543210_{SECRET}")
}

/// Short, and still longer than a busy machine needs to answer.
const QUICK: Times = Times {
    stranger: Duration::from_millis(1_500),
    headers: Duration::from_millis(1_000),
    quiet: Duration::from_millis(50),
    body: Duration::from_millis(600),
    life: Duration::from_secs(300),
    drain: Duration::from_secs(40),
    slowest: 100_000,
    retry: Duration::from_millis(200),
};

#[derive(Default)]
struct Seen {
    asks: Mutex<Vec<ExternalAsk>>,
    checks: Mutex<usize>,
    /// What the next calls meet instead of an answer.
    refuse: Mutex<Option<ExternalError>>,
    /// Calls wait here while it is locked.
    hold: tokio::sync::Mutex<()>,
    /// So do the checks here.
    hold_checks: tokio::sync::Mutex<()>,
    /// The length of an answer's text, if not a short one.
    long: Mutex<usize>,
    store: files::Store,
}

impl Seen {
    fn asks(&self) -> Vec<ExternalAsk> {
        std::mem::take(&mut *self.asks.lock().expect("lock"))
    }

    fn refuse(&self, code: Option<Code>) {
        *self.refuse.lock().expect("lock") = code.map(Into::into);
    }
}

fn status(s: ExternalStatus) -> RequestStatus {
    RequestStatus {
        id: ID.into(),
        status: s,
        intake: Some(IntakeState::Stored),
        received_at: Some(7),
        poll_after_seconds: Some(POLL_AFTER_SECS),
        revised: false,
        expired: false,
    }
}

fn answered(ask: &ExternalAsk) -> ExternalAnswer {
    match ask {
        ExternalAsk::Check => ExternalAnswer::Checked { max_bytes: 65_536, key: "0123456789abcdef".into() },
        ExternalAsk::Submit { idempotency_key, .. } => {
            ExternalAnswer::Request { status: status(ExternalStatus::Open), created: idempotency_key.0 != "again" }
        }
        ExternalAsk::Cancel { .. } | ExternalAsk::Status { .. } => {
            ExternalAnswer::Request { status: status(ExternalStatus::Open), created: false }
        }
        ExternalAsk::Result { .. } => ExternalAnswer::Result(Box::new(RequestResult {
            status: status(ExternalStatus::Answered),
            answer_id: Some("v".into()),
            text: Some(ExtText("yes".into())),
            json: Some(JsonPart("{\"n\":1}".into())),
            files: Vec::new(),
            replaces: vec![],
            available_until: Some(9),
        })),
        ExternalAsk::Queue => ExternalAnswer::Queue {
            entries: vec![QueueEntry { kind: QueueKind::Message, id: ID.into(), answer_id: None, about: None, available_until: 9 }],
            poll_after_seconds: POLL_AFTER_SECS,
        },
        ExternalAsk::Message { .. } => {
            ExternalAnswer::Message { id: ID.into(), about: None, text: Some(ExtText("news".into())), json: None, files: Vec::new(), available_until: 9 }
        }
        ExternalAsk::Confirm { .. } => ExternalAnswer::Confirmed { id: ID.into() },
        ExternalAsk::FileBegin { .. } | ExternalAsk::FileEnd { .. } | ExternalAsk::FileKept { .. } | ExternalAsk::File { .. } => panic!("not by itself"),
        ExternalAsk::Bridge(_) => ExternalAnswer::Bridge(BridgeTold { status: 409, retry_after: Some(42), body: JsonPart("{\"n\":1}".into()) }),
        ExternalAsk::Capabilities => serde_json::from_value(example("protection active")).map(ExternalAnswer::Capabilities).expect("an example"),
    }
}

/// The body both projects agreed on.
fn example(name: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../../../molt-core/tests/capabilities.json")).expect("json");
    let one = all["examples"].as_array().expect("examples").iter().find(|e| e["name"] == name).expect("an example");
    one["body"].clone()
}

fn fake() -> (Ask, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let at = seen.clone();
    let ask: Ask = Arc::new(move |call: ExternalCall| {
        let at = at.clone();
        Box::pin(async move {
            assert_eq!(call.scope, Some(3), "every call names its republic");
            if matches!(call.ask, ExternalAsk::Check) {
                drop(at.hold_checks.lock().await);
            }
            let known = call.key.0 == good() || call.key.0 == other() || (0..100).any(|n| call.key.0 == nth(n));
            if !known {
                return Err(Code::InvalidKey.into());
            }
            if matches!(call.ask, ExternalAsk::Check) {
                *at.checks.lock().expect("lock") += 1;
                let key = call.key.0[4..20].to_string();
                return Ok(Given::Answer(ExternalAnswer::Checked { max_bytes: 65_536, key }));
            }
            drop(at.hold.lock().await);
            if let Some(e) = at.refuse.lock().expect("lock").clone() {
                return Err(e);
            }
            at.asks.lock().expect("lock").push(call.ask.clone());
            let long = *at.long.lock().expect("lock");
            if matches!(call.ask, ExternalAsk::FileBegin { .. } | ExternalAsk::File { .. } | ExternalAsk::Bridge(BridgeAsk::File { .. })) {
                return files::given(&at, &call.ask);
            }
            Ok(Given::Answer(match answered(&call.ask) {
                ExternalAnswer::Result(mut r) if long > 0 => {
                    r.text = Some(ExtText("a".repeat(long)));
                    ExternalAnswer::Result(r)
                }
                short => short,
            }))
        })
    });
    (ask, seen)
}

fn both() -> Door {
    Door { rest: true, mcp: true, open: Some(3), ..Door::default() }
}

async fn up_with(door: Door, times: Times) -> (SocketAddr, Arc<Seen>) {
    let (ask, seen) = fake();
    let ports = Ports::bind("127.0.0.1:0".parse().expect("an address")).await.expect("bind");
    let mut up = Acceptor::new(ports, &door, 3, ask, times).expect("up");
    let at = addr_of(&up);
    tokio::spawn(async move {
        loop {
            up.accept_one().await;
        }
    });
    (at, seen)
}

async fn up() -> (SocketAddr, Arc<Seen>) {
    up_with(both(), TIMES).await
}

struct Got {
    status: u16,
    head: String,
    body: Value,
}

/// Sends `raw`, half-closes when `end`, and reads all there is.
async fn raw(at: SocketAddr, bytes: &[u8], end: bool) -> String {
    let mut s = TcpStream::connect(at).await.expect("connect");
    // it may close before it has read everything
    let _ = s.write_all(bytes).await;
    if end {
        let _ = s.shutdown().await;
    }
    let mut out = Vec::new();
    let done = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
    assert!(done.is_ok(), "left open: {}", String::from_utf8_lossy(&out));
    String::from_utf8_lossy(&out).into_owned()
}

fn got(all: &str) -> Got {
    let (head, body) = all.split_once("\r\n\r\n").unwrap_or((all, ""));
    let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or_else(|| panic!("no status: {all:?}"));
    Got { status, head: head.to_ascii_lowercase(), body: serde_json::from_str(body).unwrap_or(Value::Null) }
}

/// A request with a good key; `extra` goes before the blank line.
fn request(method: &str, path: &str, extra: &str, body: &str) -> String {
    let len = if body.is_empty() { String::new() } else { format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()) };
    format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json, text/event-stream\r\n\
         Authorization: Bearer {}\r\n{len}{extra}\r\n{body}",
        good()
    )
}

async fn send(at: SocketAddr, method: &str, path: &str, body: &str) -> Got {
    got(&raw(at, request(method, path, "", body).as_bytes(), false).await)
}

const SUBMIT: &str = r#"{"idempotency_key":"one","text":"hello"}"#;

#[tokio::test]
async fn every_route_leads_to_its_call() {
    let (at, seen) = up().await;
    let r = |tail: &str| format!("/v1/requests/{ID}/{tail}");
    for (method, path, ask) in [
        ("POST", r("cancel"), "Cancel"),
        ("GET", r("status"), "Status"),
        ("GET", r("result"), "Result"),
        ("GET", "/v1/queue".to_string(), "Queue"),
        ("POST", format!("/v1/queue/{ID}/confirm"), "Confirm"),
        ("GET", format!("/v1/messages/{ID}"), "Message"),
        ("GET", "/v1/capabilities".to_string(), "Capabilities"),
    ] {
        let g = send(at, method, &path, "").await;
        assert_eq!(g.status, 200, "{path}");
        assert!(g.head.contains("cache-control: no-store") && !g.head.contains("access-control"), "{}", g.head);
        let [asked] = &seen.asks()[..] else { panic!("one call: {path}") };
        assert!(format!("{asked:?}").starts_with(ask), "{path}: {asked:?}");
        assert_eq!(g.body, answered(asked).body());
        let other = if method == "GET" { "POST" } else { "GET" };
        assert_eq!(send(at, other, &path, "").await.status, 405, "{path}");
    }
    let g = send(at, "POST", "/v1/requests", SUBMIT).await;
    assert_eq!((g.status, &g.body["status"], &g.body["poll_after_seconds"]), (201, &json!("open"), &json!(60)));
    assert_eq!(send(at, "POST", "/v1/requests", &SUBMIT.replace("one", "again")).await.status, 200, "a repeat");
    for path in ["/", "/v1", "/v1/requests/", "/v1/requests/a/b/c", "/v1/queue/", "/v2/queue", "//v1/queue", "/v1/keys", "/v1/queue%2f"] {
        assert_eq!(send(at, "GET", path, "").await.status, 404, "{path}");
    }
    seen.asks();
    // the key has no business in a URL
    assert_eq!(send(at, "GET", "/v1/queue?key=a", "").await.status, 400);
    assert_eq!(send(at, "GET", "/v1/queue", "{}").await.status, 400, "no body here");
    assert!(seen.asks().is_empty());
}

/// What an older build says to the route is what this one says to any unknown.
#[tokio::test]
async fn the_refusals_are_those_of_the_shared_examples() {
    let (at, seen) = up().await;
    assert_eq!(send(at, "GET", "/v1/unknown", "").await.body, example("older node without the route"));
    let bad = request("GET", "/v1/capabilities", "", "").replace(&good(), "mrk_wrong");
    let g = got(&raw(at, bad.as_bytes(), false).await);
    assert_eq!((g.status, g.body), (401, example("bad key")));
    for (code, http, name) in [
        (Code::Paused, 503, "switched off by the DAO"),
        (Code::NotSynced, 503, "catching up"),
        (Code::RateLimited, 429, "too many calls"),
    ] {
        seen.refuse(Some(code));
        let g = send(at, "GET", "/v1/capabilities", "").await;
        assert_eq!((g.status, g.body), (http, example(name)));
    }
}

#[tokio::test]
async fn a_refusal_keeps_its_code() {
    let (at, seen) = up().await;
    for (code, http, name, retry) in [
        (Code::NotFound, 404, "not_found", None),
        (Code::Conflict, 409, "conflict", None),
        (Code::LimitOpen, 429, "limit_open", None),
        (Code::RateLimited, 429, "rate_limited", Some(60)),
        (Code::NotSynced, 503, "not_synced", Some(60)),
        (Code::Paused, 503, "paused", Some(3_600)),
    ] {
        seen.refuse(Some(code));
        let g = send(at, "GET", "/v1/queue", "").await;
        assert_eq!((g.status, &g.body["error"], g.body["retry_after_seconds"].as_u64()), (http, &json!(name), retry));
        assert_eq!(g.head.contains("retry-after: "), retry.is_some(), "{}", g.head);
    }
}

#[tokio::test]
async fn an_origin_is_refused() {
    let (at, seen) = up().await;
    let port = at.port();
    let ask = |lines: &str, target: &str| {
        format!("GET {target} HTTP/1.1\r\nConnection: close\r\nAuthorization: Bearer {}\r\n{lines}\r\n", good())
    };
    let ok = [
        "Host: localhost\r\n".to_string(),
        format!("Host: LocalHost:{port}\r\n"),
        format!("Host: 127.0.0.1:{port}\r\n"),
        format!("Host: [::1]:{port}\r\nSec-Fetch-Site: none\r\n"),
    ];
    for lines in &ok {
        assert_eq!(got(&raw(at, ask(lines, "/v1/queue").as_bytes(), false).await).status, 200, "{lines}");
    }
    seen.asks();
    let bad = [
        String::new(),
        "Host: evil.example\r\n".to_string(),
        "Host: localhost.evil.example\r\n".to_string(),
        "Host: evil@localhost\r\n".to_string(),
        "Host: localhost:\r\n".to_string(),
        format!("Host: localhost:0{port}\r\n"),
        format!("Host: localhost:{}\r\n", port.wrapping_add(1)),
        "Host: localhost\r\nHost: evil.example\r\n".to_string(),
        "Host: localhost\r\nOrigin: http://localhost\r\n".to_string(),
        "Host: localhost\r\nOrigin: null\r\n".to_string(),
        "Host: localhost\r\nSec-Fetch-Site: same-origin\r\n".to_string(),
        "Host: localhost\r\nSec-Fetch-Site: none\r\nSec-Fetch-Site: cross-site\r\n".to_string(),
    ];
    for lines in &bad {
        for path in ["/v1/queue", "/mcp"] {
            let g = got(&raw(at, ask(lines, path).as_bytes(), false).await);
            // hyper answers a missing Host itself
            assert!(g.status == 403 || (lines.is_empty() && g.status == 400), "{lines}: {}", g.status);
        }
    }
    let g = got(&raw(at, ask("Host: localhost\r\n", "http://evil.example/v1/queue").as_bytes(), false).await);
    assert_eq!(g.status, 403, "the target names another host");
    let preflight = "OPTIONS /v1/requests HTTP/1.1\r\nHost: localhost\r\nOrigin: http://a.example\r\nConnection: close\r\n\r\n";
    let g = got(&raw(at, preflight.as_bytes(), false).await);
    assert!(g.status == 405 && !g.head.contains("access-control"), "{}", g.head);
    assert_eq!((seen.asks().len(), *seen.checks.lock().expect("lock")), (0, ok.len()), "refused before the key");
}

#[tokio::test]
async fn a_public_bind_is_refused() {
    for bind in ["0.0.0.0", "::", "192.168.1.2", "localhost", "127.0.0.2", "", "[::1]", " 127.0.0.1", "127.0.0.1:1"] {
        assert!(listener(&Door { bind: bind.into(), port: 4_051, ..both() }).await.is_err(), "{bind}");
    }
    assert!(listener(&Door { port: 0, ..both() }).await.is_err());
    for closed in [Door { open: None, ..both() }, Door { rest: false, mcp: false, ..both() }, Door::default()] {
        assert!(listener(&closed).await.expect("nothing to do").is_none());
    }
}

/// Nothing of a body is waited for before the key and the size are judged.
#[tokio::test]
async fn a_large_body_is_refused_before_it_is_read() {
    let (at, seen) = up().await;
    let head = |key: &str, len: usize| {
        format!(
            "POST /v1/requests HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\n\
             Content-Type: application/json\r\nContent-Length: {len}\r\n\r\n"
        )
    };
    let since = Instant::now();
    for (key, len, status) in [("mrk_x".to_string(), 10, 401), (good(), BODY_MAX + 1, 413)] {
        let mut s = TcpStream::connect(at).await.expect("connect");
        s.write_all(head(&key, len).as_bytes()).await.expect("write");
        let mut line = [0u8; 12];
        s.read_exact(&mut line).await.expect("answered");
        assert_eq!(&line[..], format!("HTTP/1.1 {status}").as_bytes());
    }
    assert!(since.elapsed() < Duration::from_secs(5));
    // chunked names no length
    let chunk = "a".repeat(64 * 1024);
    let mut all = head(&good(), 0).replace("Content-Length: 0", "Transfer-Encoding: chunked");
    for _ in 0..9 {
        all.push_str(&format!("{:x}\r\n{chunk}\r\n", chunk.len()));
    }
    let g = raw(at, all.as_bytes(), true).await;
    assert!(g.is_empty() || got(&g).status == 413, "{g}");
    // the bound itself passes
    let text = "a".repeat(BODY_MAX - r#"{"idempotency_key":"a","text":""}"#.len());
    let g = send(at, "POST", "/v1/requests", &format!(r#"{{"idempotency_key":"a","text":"{text}"}}"#)).await;
    assert_eq!((g.status, seen.asks().len()), (201, 1));
    // and a header past its own
    let g = raw(at, request("GET", "/v1/queue", &format!("X-A: {}\r\n", "a".repeat(HEADERS_MAX)), "").as_bytes(), false).await;
    assert!(g.is_empty() || got(&g).status == 431, "{g}");
}

#[tokio::test]
async fn the_slow_and_the_silent_are_cut_off() {
    let (at, seen) = up_with(both(), QUICK).await;
    let full = request("POST", "/v1/requests", "", SUBMIT);
    let whole = full.len();
    // (sent, answered with)
    for (sent, status) in [(0, None), (20, None), (whole - SUBMIT.len() - 2, None), (whole - 5, Some(400))] {
        let since = Instant::now();
        let g = raw(at, &full.as_bytes()[..sent], false).await;
        match status {
            Some(status) => assert_eq!(got(&g).status, status),
            None => assert!(g.is_empty() || got(&g).status == 408, "{sent}: {g}"),
        }
        assert!(since.elapsed() < Duration::from_secs(10), "{sent}");
    }
    // a byte now and then keeps nothing open
    let mut s = TcpStream::connect(at).await.expect("connect");
    let since = Instant::now();
    for b in full.as_bytes() {
        if s.write_all(&[*b]).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(since.elapsed() < Duration::from_secs(12));
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest).await;
    assert!(seen.asks().is_empty());
    // without a good key it ends though it keeps asking, and a refused one
    // ends it at once
    let g = raw(at, b"GET /v1/queue HTTP/1.1\r\nHost: localhost\r\n\r\n", false).await;
    assert!(got(&g).status == 401 && got(&g).head.contains("connection: close"), "{g}");
    let mut s = TcpStream::connect(at).await.expect("connect");
    let since = Instant::now();
    let ask = "GET /v1/nowhere HTTP/1.1\r\nHost: localhost\r\n\r\n";
    while s.write_all(ask.as_bytes()).await.is_ok() {
        let mut some = [0u8; 4096];
        if !matches!(s.read(&mut some).await, Ok(n) if n > 0) {
            break;
        }
        assert!(since.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(since.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn a_good_key_keeps_its_connection() {
    let (at, _seen) = up_with(both(), QUICK).await;
    let mut s = TcpStream::connect(at).await.expect("connect");
    let ask = request("GET", "/v1/queue", "", "").replace("Connection: close\r\n", "");
    let since = Instant::now();
    while since.elapsed() < 2 * QUICK.stranger {
        s.write_all(ask.as_bytes()).await.expect("open");
        let mut some = [0u8; 4096];
        assert!(s.read(&mut some).await.expect("open") > 0, "after {:?}", since.elapsed());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
fn the_key_goes_no_further_than_its_check() {
    let mut headers = http::HeaderMap::new();
    headers.insert(header::AUTHORIZATION, format!("Bearer {}", good()).parse().expect("a header"));
    assert_eq!(take_key(&mut headers).0, good());
    assert!(headers.is_empty());
}

#[tokio::test]
async fn pipelined_requests_are_answered_in_order() {
    let (at, seen) = up().await;
    let keep = |r: String| r.replace("Connection: close\r\n", "");
    let mut all = keep(request("POST", "/v1/requests", "", SUBMIT));
    all += &keep(request("GET", "/v1/nowhere", "", ""));
    all += &keep(request("POST", "/v1/requests", "", "{"));
    all += &keep(request("GET", "/v1/queue", "", "")).replace(&good(), "mrk_wrong");
    all += &request("GET", "/v1/queue", "", "");
    let g = raw(at, all.as_bytes(), false).await;
    let codes: Vec<&str> = g.match_indices("HTTP/1.1 ").map(|(i, _)| &g[i + 9..i + 12]).collect();
    assert_eq!(codes, ["201", "404", "400", "401", "200"], "{g}");
    assert!(matches!(seen.asks()[..], [ExternalAsk::Submit { .. }, ExternalAsk::Queue]), "each under its own key");
    // two lengths that disagree, and a length beside chunks
    let smuggled = "GET /v1/queue HTTP/1.1\r\n";
    let twice = request("POST", "/v1/requests", "Content-Length: 3\r\n", SUBMIT);
    let chunks = request("POST", "/v1/requests", "Transfer-Encoding: chunked\r\n", &format!("0\r\n\r\n{smuggled}"));
    for bad in [twice, chunks] {
        let g = raw(at, bad.as_bytes(), true).await;
        assert!(g.matches("HTTP/1.1 ").count() <= 1 && !g.contains("HTTP/1.1 2"), "{g}");
    }
    assert!(seen.asks().is_empty());
}

/// The engine judges the JSON part, so it gets it as it was written.
#[tokio::test]
async fn a_json_part_passes_as_it_was_written() {
    let (at, seen) = up().await;
    let part = r#"{"a":1, "a" : 2,"n":123456789012345678901234567890,"e":1e999}"#;
    let body = format!(r#"{{"idempotency_key":"one","json": {part} }}"#);
    send(at, "POST", "/v1/requests", &body).await;
    let rpc = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"request_submit","arguments":{body}}}}}"#
    );
    send(at, "POST", "/mcp", &rpc).await;
    let asks = seen.asks();
    assert_eq!(asks.len(), 2);
    for ask in asks {
        let ExternalAsk::Submit { json: Some(json), .. } = ask else { panic!("{ask:?}") };
        assert_eq!(json.0, part);
    }
    for bad in [
        "", "null", "[]", "\"a\"", "{}", r#"{"text":"a"}"#,
        r#"{"idempotency_key":"a","idempotency_key":"b","text":"a"}"#,
        r#"{"idempotency_key":"a","text":"a","text":"b"}"#,
        r#"{"idempotency_key":"a","json":1,"json":2}"#,
        r#"{"idempotency_key":1,"text":"a"}"#,
        r#"{"idempotency_key":"a","text":"a","key":"MARK"}"#,
        r#"{"idempotency_key":"a","text":"\ud800"}"#,
        r#"{"idempotency_key":"a","text":"a"} {}"#,
    ] {
        // an empty body has no Content-Type here, which is refused as well
        let g = send(at, "POST", "/v1/requests", bad).await;
        assert_eq!((g.status, &g.body["error"]), (400, &json!("bad_request")), "{bad}");
        assert!(!g.body.to_string().contains("MARK"), "{bad}");
        if bad.is_empty() {
            continue;
        }
        let rpc = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"request_submit","arguments":{bad}}}}}"#);
        let g = send(at, "POST", "/mcp", &rpc).await;
        assert!(g.status != 200 || g.body["result"]["isError"] == true || !g.body["error"].is_null(), "{bad}: {}", g.body);
    }
    let odd = request("POST", "/v1/requests", "", SUBMIT).replace("application/json\r\nContent-L", "text/plain\r\nContent-L");
    assert_eq!(got(&raw(at, odd.as_bytes(), false).await).status, 400);
    assert!(seen.asks().is_empty());
}

#[tokio::test]
async fn both_doors_give_one_body() {
    let (at, seen) = up().await;
    let id = json!({ "id": ID });
    let r = |tail: &str| format!("/v1/requests/{ID}/{tail}");
    let pairs = [
        ("POST", "/v1/requests".to_string(), SUBMIT, "request_submit", serde_json::from_str(SUBMIT).expect("json")),
        ("POST", r("cancel"), "", "request_cancel", id.clone()),
        ("GET", r("status"), "", "request_status", id.clone()),
        ("GET", r("result"), "", "request_result", id.clone()),
        ("GET", "/v1/queue".to_string(), "", "queue_list", json!({})),
        ("GET", format!("/v1/messages/{ID}"), "", "message_read", id.clone()),
        ("POST", format!("/v1/queue/{ID}/confirm"), "", "queue_confirm", id),
        ("GET", "/v1/capabilities".to_string(), "", "capabilities_read", json!({})),
    ];
    for refuse in [None, Some(Code::NotFound), Some(Code::RateLimited)] {
        seen.refuse(refuse);
        for (method, path, body, tool, args) in &pairs {
            let rest = send(at, method, path, body).await;
            let mcp = tool_call(at, tool, args).await;
            assert_eq!(mcp["isError"], refuse.is_some(), "{tool}: {mcp}");
            let text: Value = serde_json::from_str(mcp["content"][0]["text"].as_str().expect("text")).expect("json");
            assert_eq!(text, rest.body, "{tool}");
        }
        let asks: Vec<String> = seen.asks().iter().map(|a| format!("{a:?}")).collect();
        assert!(asks.chunks(2).all(|two| two[0] == two[1]), "{asks:?}");
    }
}

async fn tool_call(at: SocketAddr, tool: &str, args: &Value) -> Value {
    let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let g = send(at, "POST", "/mcp", &msg.to_string()).await;
    assert_eq!(g.status, 200, "{tool}: {}", g.body);
    g.body["result"].clone()
}

#[tokio::test]
async fn no_member_tool_is_listed() {
    let (at, seen) = up().await;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    let g = send(at, "POST", "/mcp", &list).await;
    let names: Vec<&str> = g.body["result"]["tools"].as_array().expect("tools").iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        ["request_submit", "request_cancel", "request_status", "request_result", "queue_list", "message_read", "queue_confirm", "capabilities_read",
         "file_upload", "file_download"]
    );
    let confirm = names.iter().position(|name| *name == "queue_confirm").expect("queue_confirm");
    let schema = &g.body["result"]["tools"][confirm]["inputSchema"];
    assert!(schema["properties"]["id"]["description"].as_str().expect("id help").contains("answer_id"));
    for t in crate::tools() {
        assert!(!names.contains(&t.name), "{}", t.name);
        let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": t.name, "arguments": {} } });
        let g = send(at, "POST", "/mcp", &msg.to_string()).await;
        assert!(g.body["result"].is_null() && !g.body["error"].is_null(), "{}: {}", t.name, g.body);
    }
    assert!(seen.asks().is_empty());
    // not even the list without a key
    let g = got(&raw(at, request("POST", "/mcp", "", &list).replace(&good(), "mrk_wrong").as_bytes(), false).await);
    assert_eq!((g.status, &g.body["error"]), (401, &json!("invalid_key")));
    let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "a", "version": "0" } } });
    let g = send(at, "POST", "/mcp", &hello.to_string()).await;
    let told = g.body["result"]["instructions"].as_str().expect("told");
    assert!(told.contains("request_submit") && g.body["result"]["serverInfo"]["name"] == "consulate");
    for tool in names {
        assert!(!told.contains(&format!("{tool}s")));
    }
}

#[tokio::test]
async fn each_door_has_its_own_switch() {
    let (at, _) = up_with(Door { mcp: false, ..both() }, TIMES).await;
    assert_eq!(send(at, "POST", "/mcp", "{}").await.status, 404);
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200);
    let (at, _) = up_with(Door { rest: false, ..both() }, TIMES).await;
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 404);
    assert_eq!(tool_call(at, "queue_list", &json!({})).await["isError"], false);
}

#[tokio::test]
async fn connections_and_calls_are_counted() {
    let (at, seen) = up().await;
    let held = seen.hold.lock().await;
    let ask = request("GET", "/v1/queue", "", "");
    let under_way: Vec<_> = (0..CALLS_PER_KEY)
        .map(|_| {
            let ask = ask.clone();
            tokio::spawn(async move { got(&raw(at, ask.as_bytes(), false).await).status })
        })
        .collect();
    while *seen.checks.lock().expect("lock") < CALLS_PER_KEY {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let g = got(&raw(at, ask.as_bytes(), false).await);
    assert_eq!((g.status, &g.body["error"]), (503, &json!("busy")));
    drop(held);
    for one in under_way {
        assert_eq!(one.await.expect("ran"), 200);
    }
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200, "the places are free again");

    let mut open = Vec::new();
    for _ in 0..CONNECTIONS {
        open.push(TcpStream::connect(at).await.expect("connect"));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..3 {
        assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200, "the silent make room");
    }
    let mut some = [0u8; 1];
    assert!(!matches!(open[0].read(&mut some).await, Ok(n) if n > 0), "the oldest first");
    let last = tokio::time::timeout(Duration::from_millis(100), open[CONNECTIONS - 1].read(&mut some)).await;
    assert!(last.is_err(), "the newest stays");
}

/// `n` connections that asked under `key`, had their answer and stay open.
async fn kept(at: SocketAddr, key: &str, n: usize) -> Vec<TcpStream> {
    let ask = request("GET", "/v1/queue", "", "").replace("Connection: close\r\n", "").replace(&good(), key);
    let mut all = Vec::new();
    for _ in 0..n {
        let mut s = TcpStream::connect(at).await.expect("connect");
        s.write_all(ask.as_bytes()).await.expect("sent");
        let mut some = [0u8; 4096];
        let n = s.read(&mut some).await.expect("answered");
        assert!(some[..n].starts_with(b"HTTP/1.1 200"), "{}", String::from_utf8_lossy(&some[..n]));
        all.push(s);
    }
    all
}

async fn is_open(s: &mut TcpStream) -> bool {
    let mut some = [0u8; 1];
    tokio::time::timeout(Duration::from_millis(100), s.read(&mut some)).await.is_err()
}

#[tokio::test]
async fn one_key_has_its_number_of_connections() {
    let (at, seen) = up().await;
    let mut mine = kept(at, &good(), CONNECTIONS_PER_KEY).await;
    let mut theirs = kept(at, &other(), 2).await;
    for s in mine.iter_mut().chain(&mut theirs) {
        assert!(is_open(s).await);
    }
    mine.extend(kept(at, &good(), 1).await);
    assert!(!is_open(&mut mine[0]).await, "the oldest idle one goes");
    for s in mine[1..].iter_mut().chain(&mut theirs) {
        assert!(is_open(s).await);
    }
    // no answer under way is cut off
    let held = seen.hold.lock().await;
    let ask = request("GET", "/v1/queue", "", "");
    for s in &mut mine[1..=CALLS_PER_KEY] {
        s.write_all(ask.as_bytes()).await.expect("sent");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..CONNECTIONS_PER_KEY {
        assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 503, "its calls are under way");
    }
    drop(held);
    for s in &mut mine[1..=CALLS_PER_KEY] {
        let mut out = String::new();
        s.read_to_string(&mut out).await.expect("read");
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    }
}

/// Those who come after a client take its place only once it had the time
/// to ask.
#[tokio::test]
async fn a_client_just_in_keeps_its_place() {
    let (at, _seen) = up_with(both(), Times { quiet: Duration::from_secs(3), ..TIMES }).await;
    let mut client = TcpStream::connect(at).await.expect("connect");
    let mut strangers = Vec::new();
    for _ in 0..2 * CONNECTIONS {
        strangers.push(TcpStream::connect(at).await.expect("connect"));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    client.write_all(request("GET", "/v1/queue", "", "").as_bytes()).await.expect("sent");
    let mut out = String::new();
    client.read_to_string(&mut out).await.expect("read");
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    // they lose theirs in turn, and one with a key gets in behind them
    assert_eq!(got(&raw(at, request("GET", "/v1/queue", "", "").as_bytes(), false).await).status, 200);
}

/// Whoever keeps coming without a key, one with a key is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_shut_nobody_out() {
    let (at, _seen) = up().await;
    let wrong = request("GET", "/v1/queue", "", "").replace(&good(), "mrk_wrong");
    let strangers: Vec<_> = (0..2 * CONNECTIONS)
        .map(|n| {
            let wrong = wrong.clone();
            tokio::spawn(async move {
                loop {
                    let Ok(mut s) = TcpStream::connect(at).await else { continue };
                    if n % 2 == 0 {
                        let _ = s.write_all(wrong.as_bytes()).await;
                    }
                    let _ = s.read_to_end(&mut Vec::new()).await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut served = 0;
    for _ in 0..100 {
        served += usize::from(raw(at, request("GET", "/v1/queue", "", "").as_bytes(), false).await.starts_with("HTTP/1.1 200"));
    }
    strangers.iter().for_each(tokio::task::JoinHandle::abort);
    assert!(served >= 95, "{served} of 100");
}

#[tokio::test]
async fn a_good_key_is_no_lifetime_pass() {
    let (at, _seen) = up_with(both(), QUICK).await;
    let mut s = kept(at, &good(), 1).await.remove(0);
    let since = Instant::now();
    while s.write_all(b"OPTIONS / HTTP/1.1\r\nHost: localhost\r\n\r\n").await.is_ok() {
        let mut some = [0u8; 4096];
        if !matches!(s.read(&mut some).await, Ok(n) if n > 0) {
            break;
        }
        assert!(since.elapsed() < Duration::from_secs(8), "still open");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(since.elapsed() >= Duration::from_secs(1));
}

/// A busy engine and a slow reader both take longer than a stranger may.
#[tokio::test]
async fn an_answer_under_way_is_not_cut_off() {
    let (at, seen) = up_with(both(), QUICK).await;
    let held = seen.hold_checks.lock().await;
    let ask = request("GET", "/v1/queue", "", "");
    let waits = tokio::spawn(async move { got(&raw(at, ask.as_bytes(), false).await).status });
    tokio::time::sleep(2 * QUICK.stranger).await;
    drop(held);
    assert_eq!(waits.await.expect("ran"), 200);

    let long = 16 * 1024 * 1024;
    *seen.long.lock().expect("lock") = long;
    let mut s = TcpStream::connect(at).await.expect("connect");
    s.write_all(request("GET", &format!("/v1/requests/{ID}/result"), "", "").as_bytes()).await.expect("sent");
    tokio::time::sleep(2 * QUICK.stranger).await;
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.expect("all of it");
    assert!(out.len() > long, "{}", out.len());
}

fn ipv6() -> bool {
    match std::net::TcpListener::bind("[::1]:0") {
        Ok(_) => true,
        Err(e) => {
            eprintln!("no ::1 here: {e}");
            false
        }
    }
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr").port()
}

#[tokio::test]
async fn both_loopbacks_are_served_under_one_limit() {
    if !ipv6() {
        return;
    }
    for bind in ["127.0.0.1", "::1"] {
        let port = free_port().await;
        let (_tx, rx) = watch::channel(Door { port, bind: bind.into(), ..both() });
        let (ask, _seen) = fake();
        let served = tokio::spawn(serve_door(rx, ask, TIMES));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (v4, v6) = (SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port), SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port));
        for at in [v4, v6] {
            assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200, "{at}");
        }
        let mut old = kept(v4, &good(), CONNECTIONS_PER_KEY).await;
        kept(v6, &good(), 1).await;
        assert!(!is_open(&mut old[0]).await, "counted over both");
        served.abort();
    }
}

/// Somebody else on the other address: closed, tried again, told once.
#[tokio::test]
async fn a_taken_port_is_tried_again() {
    if !ipv6() {
        return;
    }
    let log: Arc<Mutex<Vec<u8>>> = Arc::default();
    let to = log.clone();
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).with_writer(move || Lines(to.clone())).finish();
    let _on = tracing::subscriber::set_default(sub);
    for taken in ["127.0.0.1", "::1"] {
        log.lock().expect("lock").clear();
        let port = free_port().await;
        let theirs = TcpListener::bind((taken, port)).await.expect("bind");
        let (_tx, rx) = watch::channel(Door { port, ..both() });
        let (ask, _seen) = fake();
        let served = tokio::spawn(serve_door(rx, ask, QUICK));
        tokio::time::sleep(5 * QUICK.retry).await;
        let free = if taken == "::1" { "127.0.0.1" } else { "::1" };
        assert!(TcpStream::connect((free, port)).await.is_err(), "closed on both");
        drop(theirs);
        tokio::time::sleep(5 * QUICK.retry).await;
        for at in ["127.0.0.1", "::1"] {
            assert!(TcpStream::connect((at, port)).await.is_ok(), "{at} once {taken} is free");
        }
        served.abort();
        let log = String::from_utf8_lossy(&log.lock().expect("lock")).into_owned();
        assert_eq!((log.matches("consulate_door=closed").count(), log.matches("consulate_door=open").count()), (1, 1), "{log}");
        assert!(log.contains(&SocketAddr::new(taken.parse().expect("an ip"), port).to_string()), "which one: {log}");
    }
}

#[test]
fn only_a_missing_address_is_done_without() {
    let at = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 4_050);
    let of = |why: std::io::Error| std::io::Error::new(why.kind(), Unbound { at, why });
    assert!(not_here(&of(std::io::ErrorKind::AddrNotAvailable.into())));
    assert!(not_here(&of(std::io::Error::from_raw_os_error(NO_FAMILY))));
    for no in [std::io::ErrorKind::AddrInUse, std::io::ErrorKind::PermissionDenied] {
        assert!(!not_here(&of(no.into())));
    }
}

/// The refusal names the field and shows nothing of its value; broken syntax
/// names the place.
#[tokio::test]
async fn a_refusal_names_the_field() {
    let (at, seen) = up().await;
    let long = format!(r#"{{"\u00e9\n{}":"MARK","idempotency_key":"a"}}"#, "x".repeat(200));
    let cut = format!("unknown field: ??{}", "x".repeat(30));
    let submit = "request_submit";
    for (tool, args, want) in [
        (submit, r#"{"text":"a"}"#, "missing field: idempotency_key"),
        (submit, r#"{"idempotency_key":"a","text":"a","txt":"MARK"}"#, "unknown field: txt"),
        (submit, &long, &cut),
        (submit, r#"{"idempotency_key":71077345,"text":"a"}"#, "idempotency_key: must be a string"),
        (submit, r#"{"idempotency_key":null,"text":"a"}"#, "idempotency_key: must be a string"),
        (submit, r#"{"idempotency_key":"a","text":["MARK"]}"#, "text: must be a string"),
        (submit, r#"{"idempotency_key":"a","text":"a","about":{"MARK":1}}"#, "about: must be a string"),
        (submit, r#"{"idempotency_key":"a","text":"a","text":"MARK"}"#, "field given twice: text"),
        (submit, "[1]", "not a JSON object"),
        (submit, r#"{"text":}"#, "malformed at line 1 column 9"),
        (submit, r#"{"txt":1,"text":}"#, "malformed at line 1 column 17"),
        ("request_status", "{}", "missing field: id"),
        ("queue_confirm", r#"{"id":7}"#, "id: must be a string"),
        ("message_read", r#"{"id":"a","ID":"MARK"}"#, "unknown field: ID"),
        ("queue_list", r#"{"page":1}"#, "unknown field: page"),
        (submit, r#"{"idempotency_key":"a","files":{"MARK":1}}"#, "files: must be a list"),
        (submit, r#"{"idempotency_key":"a","files":[{"name":"MARK"}]}"#, "files: each with name, mime, size and sha256"),
        (submit, r#"{"idempotency_key":"a","files":[{"name":"a","mime":"b","size":1,"sha256":"c","MARK":2}]}"#, "files: each with name, mime, size and sha256"),
        ("file_upload", "{}", "missing field: data"),
        ("file_upload", r#"{"data":"MARK!"}"#, "data: not base64"),
        ("file_download", r#"{"id":"a"}"#, "missing field: sha256"),
    ] {
        let mut told = Vec::new();
        if tool == submit {
            let g = send(at, "POST", "/v1/requests", args).await;
            assert_eq!(g.status, 400, "{args}");
            told.push(g.body);
        }
        // broken syntax breaks the envelope around it too
        if !want.starts_with("malformed") {
            let rpc = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#);
            let g = send(at, "POST", "/mcp", &rpc).await;
            assert_eq!(g.body["result"]["isError"], true, "{args}: {}", g.body);
            told.push(serde_json::from_str(g.body["result"]["content"][0]["text"].as_str().expect("text")).expect("json"));
        }
        for t in told {
            assert_eq!(t, json!({ "error": "bad_request", "message": want }), "{args}");
        }
    }
    assert!(seen.asks().is_empty());
}

#[tokio::test]
async fn a_json_null_is_nothing_sent() {
    let (at, seen) = up().await;
    let body = json!({ "idempotency_key": "one", "text": "hello", "json": null });
    assert_eq!(send(at, "POST", "/v1/requests", &body.to_string()).await.status, 201);
    tool_call(at, "request_submit", &body).await;
    let asks = seen.asks();
    assert_eq!(asks.len(), 2);
    for ask in asks {
        assert!(matches!(&ask, ExternalAsk::Submit { json: None, .. }), "{ask:?}");
    }
}

/// Another republic, another switch or none: what was open closes.
#[tokio::test]
async fn a_change_of_the_door_drops_every_connection() {
    let free = TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr");
    let (tx, rx) = watch::channel(Door::default());
    let (ask, seen) = fake();
    let served = tokio::spawn(serve_door(rx, ask, TIMES));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(TcpStream::connect(free).await.is_err(), "closed until something is to be served");
    let door = Door { port: free.port(), ..both() };
    let connected = || async {
        for _ in 0..200 {
            if let Ok(s) = TcpStream::connect(free).await {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never opened");
    };
    tx.send_replace(door.clone());
    let mut idle = connected().await;
    assert_eq!(send(free, "GET", "/v1/queue", "").await.status, 200);
    // under way while the republic changes
    let held = seen.hold.lock().await;
    let ask = request("GET", "/v1/queue", "", "");
    let under_way = tokio::spawn(async move { raw(free, ask.as_bytes(), false).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    tx.send_replace(Door { open: None, ..door.clone() });
    assert!(under_way.await.expect("ran").is_empty(), "dropped, not answered");
    let mut some = [0u8; 1];
    assert!(!matches!(idle.read(&mut some).await, Ok(n) if n > 0));
    drop(held);
    assert!(TcpStream::connect(free).await.is_err());
    tx.send_replace(door);
    connected().await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), served).await.expect("ends with the engine").expect("ran");
    assert!(TcpStream::connect(free).await.is_err());
}

/// Requests cut off, bent and repeated at random: none is answered for
/// without the key, nothing panics, and the next one is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bent_requests_break_nothing() {
    let (at, seen) = up_with(both(), QUICK).await;
    let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "request_submit", "arguments": { "idempotency_key": "one", "text": "hello" } } });
    let whole = [
        request("POST", "/v1/requests", "", SUBMIT),
        request("GET", &format!("/v1/requests/{ID}/status"), "", ""),
        request("POST", "/mcp", "", &rpc.to_string()),
    ];
    // every request cut off anywhere
    for one in &whole {
        for cut in (0..one.len()).step_by(3) {
            let g = raw(at, &one.as_bytes()[..cut], true).await;
            assert!(!g.contains("HTTP/1.1 2"), "cut at {cut}: {g}");
            assert!(!g.contains(SECRET));
        }
    }
    assert!(seen.asks().is_empty());
    // a port of their own: rmcp may still send a call after its connection ended
    let (unkeyed_at, unkeyed) = up_with(both(), QUICK).await;
    let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move |below: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        usize::try_from(rng % u64::try_from(below.max(1)).expect("small")).expect("small")
    };
    let bits: [&[u8]; 12] = [
        b"\r\n", b"\n", b"\0", b"\xff\xfe", b": ", b"{", b"\"", b"Content-Length: 5\r\n", b"Transfer-Encoding: chunked\r\n",
        b"%00", b"HTTP/1.1", b"18446744073709551616",
    ];
    for round in 0..600 {
        let mut bytes = whole[next(whole.len())].clone().into_bytes();
        for _ in 0..=next(4) {
            let at = next(bytes.len());
            match next(4) {
                0 => bytes[at] = u8::try_from(next(256)).expect("a byte"),
                1 => {
                    let until = (at + next(40)).min(bytes.len());
                    bytes.drain(at..until);
                }
                2 => {
                    let bit = bits[next(bits.len())];
                    bytes.splice(at..at, bit.iter().copied());
                }
                _ => bytes.extend_from_within(at..),
            }
            if bytes.is_empty() {
                bytes.push(b'x');
            }
        }
        let keyed = String::from_utf8_lossy(&bytes).contains(&good());
        let g = raw(if keyed { at } else { unkeyed_at }, &bytes, true).await;
        assert!(!g.contains(SECRET), "round {round}: {g}");
        if !keyed {
            assert!(!g.contains("HTTP/1.1 2"), "round {round}: {g}");
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(unkeyed.asks().is_empty(), "nothing without the key");
    for at in [at, unkeyed_at] {
        assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200, "still there");
    }
}

struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// At the finest level, good key or bad, well formed or not.
#[tokio::test]
async fn the_key_reaches_no_log() {
    let log: Arc<Mutex<Vec<u8>>> = Arc::default();
    let to = log.clone();
    // with one subscriber alone, a line first met on another test's thread
    // is switched off for good
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || Lines(to.clone())).finish();
    let _on = tracing::subscriber::set_default(sub);
    let (at, seen) = up().await;
    let wrong = |r: String| r.replace("mrk_0123456789abcdef_", "mrk_0123456789abcdee_");
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    for r in [
        request("POST", "/v1/requests", "", SUBMIT),
        request("POST", "/v1/requests", "", "{"),
        request("POST", "/mcp", "", &list),
        request("POST", "/mcp", "", "{"),
        wrong(request("GET", "/v1/queue", "", "")),
        wrong(request("POST", "/mcp", "", &list)),
        request("GET", "/v1/queue", "bad header\r\n", ""),
        request("GET", "/v1/queue", &format!("Authorization: Bearer {}\r\n", good()), ""),
        request("GET", "/v1/queue", "Origin: http://a.example\r\n", ""),
    ] {
        assert!(!raw(at, r.as_bytes(), false).await.contains(SECRET));
    }
    seen.refuse(Some(Code::Busy));
    send(at, "GET", "/v1/queue", "").await;
    let call = ExternalCall { key: KeyText(good()), ask: ExternalAsk::Queue, scope: None };
    tracing::error!(?call, "as a panic would show it");
    let log = String::from_utf8_lossy(&log.lock().expect("lock")).into_owned();
    assert!(log.contains("external_key"), "the wrong ones were noted: {log}");
    assert!(!log.contains(SECRET), "{log}");
}
