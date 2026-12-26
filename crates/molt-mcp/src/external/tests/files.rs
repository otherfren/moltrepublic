// SPDX-License-Identifier: GPL-3.0-or-later

//! Files through both doors, against a store in memory.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use molt_core::ext_store::{sha256_hex, ExtFile};
use molt_engine::{Download, Upload};
use tokio::sync::{mpsc, oneshot};

use super::*;

/// What a key may bring.
const MOST: u64 = 64 * 1024 * 1024;
const SHA: &str = "ab";

#[derive(Default)]
pub(super) struct Store {
    /// The lengths of what came in whole, and how often one did not.
    whole: Mutex<Vec<(usize, String)>>,
    broken: Mutex<usize>,
    /// What a download gives, by which name, and what is missing at its end.
    pub(super) out: Mutex<(Vec<u8>, String, usize)>,
    /// Downloads wait here while it is locked.
    hold: tokio::sync::Mutex<()>,
}

fn size_of(b: &[u8]) -> u64 {
    u64::try_from(b.len()).expect("fits")
}

pub(super) fn given(at: &Arc<Seen>, ask: &ExternalAsk) -> Answered {
    match ask {
        ExternalAsk::FileBegin { size: 0 } => Err(ExternalError::malformed("file: empty")),
        ExternalAsk::FileBegin { size } if *size > MOST => Err(Code::TooLarge.into()),
        ExternalAsk::FileBegin { size } => {
            let ((pieces, mut from), (say, done)) = (mpsc::channel::<Vec<u8>>(2), oneshot::channel());
            let (at, size) = (at.clone(), *size);
            tokio::spawn(async move {
                let mut all = Vec::new();
                while let Some(b) = from.recv().await {
                    all.extend(b);
                }
                if size_of(&all) != size {
                    *at.store.broken.lock().expect("lock") += 1;
                    return;
                }
                let sha256 = sha256_hex(&all);
                at.store.whole.lock().expect("lock").push((all.len(), sha256.clone()));
                let _ = say.send(Ok(ExternalAnswer::Staged { sha256, size }));
            });
            Ok(Given::Upload(Upload { pieces, done }))
        }
        ExternalAsk::File { .. } | ExternalAsk::Bridge(_) => {
            let (bytes, name, cut) = at.store.out.lock().expect("lock").clone();
            let file = ExtFile { name: ExtText(name), mime: ExtText("text/html".into()), size: size_of(&bytes), sha256: SHA.into() };
            let (to, pieces) = mpsc::channel(2);
            let at = at.clone();
            tokio::spawn(async move {
                drop(at.store.hold.lock().await);
                for piece in bytes[..bytes.len() - cut].chunks(44_000) {
                    if to.send(piece.to_vec()).await.is_err() {
                        return;
                    }
                }
            });
            Ok(Given::Download(Download { file, pieces }))
        }
        other => panic!("{other:?}"),
    }
}

fn some(n: usize) -> Vec<u8> {
    (0..n).map(|i| u8::try_from((i / 251 + i) % 256).expect("a byte")).collect()
}

fn post(len: &str) -> Vec<u8> {
    format!("POST /v1/files HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {}\r\n{len}\r\n", good()).into_bytes()
}

fn length(n: usize) -> String {
    format!("Content-Length: {n}\r\n")
}

async fn open_with(at: SocketAddr, head: &[u8]) -> TcpStream {
    let mut s = TcpStream::connect(at).await.expect("connect");
    s.write_all(head).await.expect("sent");
    s
}

async fn rest_of(mut s: TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let done = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
    assert!(done.is_ok(), "left open");
    out
}

/// Until so many uploads ended without a file.
async fn broken(seen: &Seen, n: usize) {
    let since = Instant::now();
    while *seen.store.broken.lock().expect("lock") < n {
        assert!(since.elapsed() < Duration::from_secs(10), "{n}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn file_path(n: usize) -> String {
    format!("/v1/{}/{ID}/files/{SHA}", ["answers", "messages"][n])
}

#[tokio::test]
async fn a_file_goes_in_as_it_is() {
    let (at, seen) = up().await;
    let b = some(3_000_000);
    let g = got(&raw(at, &[post(&length(b.len())), b.clone()].concat(), false).await);
    assert_eq!((g.status, g.body), (201, json!({ "sha256": sha256_hex(&b), "size": b.len() })));
    assert_eq!(*seen.store.whole.lock().expect("lock"), [(b.len(), sha256_hex(&b))]);
    assert!(matches!(seen.asks()[..], [ExternalAsk::FileBegin { size: 3_000_000 }]));
    assert_eq!(send(at, "GET", "/v1/files", "").await.status, 405);
}

/// The key comes first, then the length, and only then the bytes.
#[tokio::test]
async fn a_file_is_judged_before_it_is_read() {
    let (at, seen) = up().await;
    let text = |b: Vec<u8>| String::from_utf8(b).expect("ascii");
    let wrong = text(post(&length(10))).replace(&good(), "mrk_x").into_bytes();
    let since = Instant::now();
    let too_long = usize::try_from(MOST).expect("fits") + 1;
    for (head, status, says) in [
        (wrong, 401, "invalid API key"),
        (post(&length(too_long)), 413, "too large"),
        (post("Transfer-Encoding: chunked\r\n"), 411, "Content-Length is required"),
        (post(""), 411, "Content-Length is required"),
        (post(&length(0)), 400, "file: empty"),
    ] {
        let g = got(&String::from_utf8_lossy(&rest_of(open_with(at, &head).await).await));
        assert_eq!((g.status, g.body["message"].as_str()), (status, Some(says)));
    }
    assert!(since.elapsed() < Duration::from_secs(5));
    assert_eq!(seen.asks().len(), 2, "without a length there is nothing to ask");
    assert_eq!(*seen.store.broken.lock().expect("lock"), 0);
}

#[tokio::test]
async fn a_broken_or_slow_upload_leaves_nothing() {
    let (at, seen) = up_with(both(), QUICK).await;
    // the client is gone, half way or closed on one side only
    let mut s = open_with(at, &post(&length(100_000))).await;
    s.write_all(&some(50_000)).await.expect("sent");
    drop(s);
    broken(&seen, 1).await;
    raw(at, &[post(&length(100)), some(99)].concat(), true).await;
    broken(&seen, 2).await;
    // it says nothing more
    let g = got(&raw(at, &[post(&length(100)), some(99)].concat(), false).await);
    assert_eq!((g.status, g.body["message"].as_str()), (400, Some("incomplete body")));
    broken(&seen, 3).await;
    // a byte now and then
    let mut s = open_with(at, &post(&length(10_000))).await;
    let since = Instant::now();
    while s.write_all(b"a").await.is_ok() {
        assert!(since.elapsed() < Duration::from_secs(10), "kept open");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    broken(&seen, 4).await;
    assert!(seen.store.whole.lock().expect("lock").is_empty());
}

/// A file may take longer than a connection lives, in both directions.
#[tokio::test]
async fn a_long_transfer_outlives_its_connection() {
    let short = Times { life: Duration::from_millis(300), drain: Duration::from_millis(300), slowest: 1_000_000, ..QUICK };
    let (at, seen) = up_with(both(), short).await;
    let b = some(4_000_000);
    let mut s = open_with(at, &post(&length(b.len()))).await;
    for piece in b.chunks(200_000) {
        s.write_all(piece).await.expect("still taken");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(got(&String::from_utf8_lossy(&rest_of(s).await)).status, 201);

    *seen.store.out.lock().expect("lock") = (some(20_000_000), "a".into(), 0);
    let mut s = open_with(at, request("GET", &file_path(0), "", "").as_bytes()).await;
    let (mut n, mut piece) = (0, vec![0u8; 500_000]);
    let since = Instant::now();
    loop {
        match s.read(&mut piece).await.expect("still sent") {
            0 => break,
            more => n += more,
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(n > 20_000_000 && since.elapsed() > 2 * short.life, "{n} {:?}", since.elapsed());
}

/// One that does not read its file loses the connection, long before its life
/// is over.
#[tokio::test]
async fn a_reader_that_stops_is_cut_off() {
    let fast = Times { slowest: 20_000_000, ..QUICK };
    let (at, seen) = up_with(both(), fast).await;
    *seen.store.out.lock().expect("lock") = (some(40_000_000), "a".into(), 0);
    let s = open_with(at, request("GET", &file_path(0), "", "").as_bytes()).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut s = s;
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    assert!(out.len() < 40_000_000, "{}", out.len());
}

/// Files have places of their own: four of a key at once, and its other calls
/// pass meanwhile.
#[tokio::test]
async fn uploads_at_once_are_counted() {
    let (at, seen) = up().await;
    let head = post(&length(100));
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(open_with(at, &head).await);
    }
    while seen.asks.lock().expect("lock").len() < 4 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let g = got(&String::from_utf8_lossy(&rest_of(open_with(at, &head).await).await));
    assert_eq!((g.status, &g.body["error"]), (503, &json!("busy")));
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200);
    let theirs = String::from_utf8(head.clone()).expect("ascii").replace(&good(), &other());
    let g = got(&raw(at, &[theirs.into_bytes(), some(100)].concat(), false).await);
    assert_eq!(g.status, 201, "another key's");
    for mut s in open {
        s.write_all(&some(100)).await.expect("sent");
        assert_eq!(got(&String::from_utf8_lossy(&rest_of(s).await)).status, 201);
    }
    assert_eq!(got(&raw(at, &[head, some(100)].concat(), false).await).status, 201, "a place is free again");
}

/// The bytes go out as an attachment of no type, whatever the sender said.
#[tokio::test]
async fn a_file_comes_out_as_an_attachment() {
    let (at, seen) = up().await;
    let b = some(100_001);
    *seen.store.out.lock().expect("lock") = (b.clone(), "Rück 100%;.html".into(), 0);
    for (n, of) in [(0, QueueKind::Answer), (1, QueueKind::Message)] {
        let all = rest_of(open_with(at, request("GET", &file_path(n), "", "").as_bytes()).await).await;
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").expect("a head");
        let head = String::from_utf8(all[..split].to_vec()).expect("ascii").to_ascii_lowercase();
        assert!(all[split + 4..] == b[..], "{head}");
        for line in [
            "http/1.1 200",
            "content-type: application/octet-stream\r\n",
            "content-length: 100001",
            "x-content-type-options: nosniff",
            "cache-control: no-store",
            "content-disposition: attachment; filename=\"r_ck 100_;.html\"; filename*=utf-8''r%c3%bcck%20100%25%3b.html",
        ] {
            assert!(head.contains(line), "{line}: {head}");
        }
        assert!(!head.contains("text/html"), "{head}");
        let asks = seen.asks();
        let [ExternalAsk::File { id, of: Some(was), sha256 }] = &asks[..] else { panic!("{asks:?}") };
        assert_eq!((id.0.as_str(), *was, sha256.0.as_str()), (ID, of, SHA));
    }
    seen.refuse(Some(Code::NotFound));
    let g = send(at, "GET", &file_path(0), "").await;
    assert_eq!((g.status, &g.body["error"]), (404, &json!("not_found")));
    assert_eq!(send(at, "POST", &file_path(0), "").await.status, 405);
}

/// The client sees that a part is missing.
#[tokio::test]
async fn a_file_cut_short_does_not_look_whole() {
    let (at, seen) = up().await;
    *seen.store.out.lock().expect("lock") = (some(100_000), "a".into(), 1);
    let ask = request("GET", &file_path(0), "", "").replace("Connection: close\r\n", "");
    let all = rest_of(open_with(at, ask.as_bytes()).await).await;
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").expect("a head");
    assert!(String::from_utf8_lossy(&all[..split]).to_ascii_lowercase().contains("content-length: 100000"));
    assert!(all.len() - split - 4 < 100_000);
}

#[tokio::test]
async fn a_request_carries_its_files() {
    let (at, seen) = up().await;
    let files = json!([{ "name": "a.pdf", "mime": "application/pdf", "size": 7, "sha256": SHA }]);
    let args = json!({ "idempotency_key": "one", "files": files });
    assert_eq!(send(at, "POST", "/v1/requests", &args.to_string()).await.status, 201);
    assert_eq!(tool_call(at, "request_submit", &args).await["isError"], false);
    let none = json!({ "idempotency_key": "one", "text": "a", "files": null });
    assert_eq!(send(at, "POST", "/v1/requests", &none.to_string()).await.status, 201);
    let named: Vec<usize> = seen
        .asks()
        .iter()
        .map(|a| match a {
            ExternalAsk::Submit { files, .. } => files.iter().filter(|f| f.name.0 == "a.pdf" && f.size == 7).count(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(named, [1, 1, 0]);
}

/// A mebibyte passes as base64; a larger file is pointed to REST.
#[tokio::test]
async fn small_files_go_over_mcp() {
    let (at, seen) = up().await;
    let told = |r: &Value| serde_json::from_str::<Value>(r["content"][0]["text"].as_str().expect("text")).expect("json");
    let mib = 1024 * 1024;
    let b = some(mib);
    let r = tool_call(at, "file_upload", &json!({ "data": STANDARD.encode(&b) })).await;
    assert_eq!((&r["isError"], told(&r)), (&json!(false), json!({ "sha256": sha256_hex(&b), "size": mib })));
    let args = json!({ "id": ID, "sha256": SHA });
    *seen.store.out.lock().expect("lock") = (b.clone(), "a.txt".into(), 0);
    let r = told(&tool_call(at, "file_download", &args).await);
    assert_eq!((&r["name"], &r["mime"], &r["size"]), (&json!("a.txt"), &json!("text/html"), &json!(mib)));
    assert!(STANDARD.decode(r["data"].as_str().expect("data")).expect("base64") == b);
    assert!(matches!(seen.asks()[..], [ExternalAsk::FileBegin { .. }, ExternalAsk::File { of: None, .. }]));

    let more = some(mib + 1);
    *seen.store.out.lock().expect("lock") = (more.clone(), "a.txt".into(), 0);
    for (tool, args) in [("file_upload", json!({ "data": STANDARD.encode(&more) })), ("file_download", args.clone())] {
        let r = tool_call(at, tool, &args).await;
        assert_eq!(r["isError"], true);
        assert_eq!(told(&r), json!({ "error": "too_large", "message": "over 1048576 bytes: use REST" }), "{tool}");
    }
    // one that breaks off is no file
    *seen.store.out.lock().expect("lock") = (some(100), "a.txt".into(), 1);
    let r = tool_call(at, "file_download", &args).await;
    assert_eq!((&r["isError"], &told(&r)["error"]), (&json!(true), &json!("not_synced")));
}

/// A call to a file tool; `args` as they go out.
fn tool_ask(name: &str, args: &Value, extra: &str) -> String {
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
    request("POST", "/mcp", extra, &call.to_string())
}

/// Until the engine was asked for `n` things.
async fn asked(seen: &Seen, n: usize) {
    let since = Instant::now();
    while seen.asks.lock().expect("lock").len() < n {
        assert!(since.elapsed() < Duration::from_secs(10), "{n}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn busy(all: &[u8]) -> bool {
    let g = got(&String::from_utf8_lossy(all));
    g.status == 503 && g.body["error"] == "busy"
}

/// Both doors count into the same places, and a file takes none of a call's.
#[tokio::test]
async fn files_over_mcp_are_counted_with_the_others() {
    let (at, seen) = up().await;
    *seen.store.out.lock().expect("lock") = (some(100), "a".into(), 0);
    let held = seen.store.hold.lock().await;
    let down = tool_ask("file_download", &json!({ "id": ID, "sha256": SHA }), "");
    let (mut mcp, mut rest) = (Vec::new(), Vec::new());
    for n in 1..=2 {
        mcp.push(open_with(at, down.as_bytes()).await);
        rest.push(open_with(at, &post(&length(100))).await);
        asked(&seen, 2 * n).await;
    }
    assert!(busy(&rest_of(open_with(at, down.as_bytes()).await).await), "a fifth over MCP");
    assert!(busy(&rest_of(open_with(at, &post(&length(100))).await).await), "a fifth over REST");
    drop(rest);
    broken(&seen, 2).await;
    for n in 5..=6 {
        mcp.push(open_with(at, down.as_bytes()).await);
        asked(&seen, n).await;
    }
    // four of a key's files leave it all of its calls
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200);
    assert_eq!(tool_call(at, "queue_list", &json!({})).await["isError"], false);
    drop(held);
    for s in mcp {
        assert_eq!(got(&String::from_utf8_lossy(&rest_of(s).await)).status, 200);
    }
    assert_eq!(tool_call(at, "file_download", &json!({ "id": ID, "sha256": SHA })).await["isError"], false, "free again");
}

/// One whose length tells that it brings a file is one from its first byte.
#[tokio::test]
async fn a_slow_upload_over_mcp_takes_no_calls_place() {
    let (at, seen) = up().await;
    let whole = tool_ask("file_upload", &json!({ "data": STANDARD.encode(some(800_000)) }), "");
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(open_with(at, &whole.as_bytes()[..500_000]).await);
    }
    while *seen.checks.lock().expect("lock") < 4 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200);
    assert!(busy(&rest_of(open_with(at, &post(&length(100))).await).await));
    let mut last = open.pop().expect("one");
    last.write_all(&whole.as_bytes()[500_000..]).await.expect("sent");
    assert_eq!(got(&String::from_utf8_lossy(&rest_of(last).await)).status, 200);
    // no other call is as long
    let args = json!({ "idempotency_key": "one", "text": "a".repeat(600_000) });
    let g = got(&raw(at, tool_ask("request_submit", &args, "").as_bytes(), false).await);
    assert_eq!(g.status, 413);
}

/// All keys together have sixteen, whichever way; from the ninth on a key has
/// two at most.
#[tokio::test]
async fn all_files_together_are_counted() {
    let (at, seen) = up().await;
    let held = seen.store.hold.lock().await;
    let ask = |n: usize, key: usize| {
        let down = json!({ "id": ID, "sha256": SHA });
        let ask = if n % 2 == 0 { String::from_utf8(post(&length(100))).expect("ascii") } else { tool_ask("file_download", &down, "") };
        ask.replace(&good(), &nth(key))
    };
    let mut open = Vec::new();
    for (n, key) in [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5].into_iter().enumerate() {
        if n == 10 {
            for n in 0..2 {
                assert!(busy(&rest_of(open_with(at, ask(n, 2).as_bytes()).await).await), "a third while many are under way");
            }
        }
        open.push(open_with(at, ask(n, key).as_bytes()).await);
        asked(&seen, n + 1).await;
    }
    for n in 0..2 {
        assert!(busy(&rest_of(open_with(at, ask(n, 9).as_bytes()).await).await), "a seventeenth");
    }
    assert_eq!(send(at, "GET", "/v1/queue", "").await.status, 200);
    drop((open, held));
}

fn queue_of(key: usize) -> String {
    request("GET", "/v1/queue", "", "").replace(&good(), &nth(key))
}

/// Whatever others have under way or left unsaid, a key gets its short calls
/// through.
#[tokio::test]
async fn there_is_always_a_place_for_a_short_call() {
    let (at, _seen) = up().await;
    let slow = request("POST", "/v1/requests", "", "{}").replace("Content-Length: 2", "Content-Length: 100");
    let up = String::from_utf8(post(&length(100))).expect("ascii");
    let mut open = Vec::new();
    for key in 0..8 {
        for ask in [&up, &up, &up, &up, &slow, &slow, &slow, &slow] {
            open.push(open_with(at, ask.replace(&good(), &nth(key)).as_bytes()).await);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    for key in 0..28 {
        let all = tokio::time::timeout(Duration::from_secs(3), raw(at, queue_of(key).as_bytes(), false)).await.expect("in time");
        assert_eq!(got(&all).status, 200, "{key}");
    }
}

/// Connections left open by many keys make room as well.
#[tokio::test]
async fn idle_clients_make_room_for_another() {
    let (at, _seen) = up().await;
    let mut open = Vec::new();
    for key in 0..8 {
        open.extend(kept(at, &nth(key), 6).await);
    }
    assert_eq!(got(&raw(at, queue_of(50).as_bytes(), false).await).status, 200);
}

/// What was quick once has no credit for standing still.
#[tokio::test]
async fn a_transfer_that_does_not_move_is_closed() {
    let (at, seen) = up_with(both(), QUICK).await;
    let since = Instant::now();
    let mut s = open_with(at, &post(&length(5_000_000))).await;
    s.write_all(&some(50_000)).await.expect("sent");
    // never silent for long, and yet behind
    while s.write_all(b"a").await.is_ok() {
        assert!(since.elapsed() < Duration::from_secs(5), "kept open");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    broken(&seen, 1).await;
    *seen.store.out.lock().expect("lock") = (some(30_000_000), "a".into(), 0);
    let s = open_with(at, request("GET", &file_path(0), "", "").as_bytes()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut out = Vec::new();
    let mut s = s;
    let _ = s.read_to_end(&mut out).await;
    assert!(out.len() < 30_000_000, "nobody read it");
}

/// A file over MCP has its time as well: the client is told, and the place is
/// free again.
#[tokio::test]
async fn a_file_over_mcp_has_its_time() {
    let (at, seen) = up_with(both(), Times { slowest: 100_000_000, ..QUICK }).await;
    *seen.store.out.lock().expect("lock") = (some(100), "a".into(), 0);
    let held = seen.store.hold.lock().await;
    let since = Instant::now();
    let args = json!({ "id": ID, "sha256": SHA });
    let r = tool_call(at, "file_download", &args).await;
    assert!(r["isError"] == true && r["content"][0]["text"].as_str().is_some_and(|t| t.contains("busy")), "{r}");
    assert!(since.elapsed() < Duration::from_secs(8));
    drop(held);
    assert_eq!(tool_call(at, "file_download", &args).await["isError"], false);
}

/// Whatever the client asks for: after a file the connection ends.
#[tokio::test]
async fn a_file_ends_its_connection() {
    let (at, seen) = up().await;
    *seen.store.out.lock().expect("lock") = (some(100), "a".into(), 0);
    let up = String::from_utf8([post(&length(100)), some(100).iter().map(|b| b % 64 + 32).collect()].concat()).expect("ascii");
    for ask in [
        up,
        request("GET", &file_path(0), "", ""),
        tool_ask("file_download", &json!({ "id": ID, "sha256": SHA }), ""),
        tool_ask("file_upload", &json!({ "data": "YWJj" }), ""),
    ] {
        let open = ask.replace("Connection: close\r\n", "");
        let since = Instant::now();
        let all = rest_of(open_with(at, open.as_bytes()).await).await;
        let head = String::from_utf8_lossy(&all).to_ascii_lowercase();
        assert!(head.contains("connection: close"), "{head}");
        assert!(since.elapsed() < Duration::from_secs(5));
    }
}

/// The last piece may still wait for the socket: place and time end with what
/// was written, not with the body.
#[tokio::test]
async fn a_file_keeps_its_place_until_it_is_out() {
    let conns = Conns::new(Duration::from_secs(10), Duration::from_millis(50));
    let files: Arc<Calls> = Arc::default();
    let mut held = None;
    conns.open(|c| {
        held = Some(c);
        tokio::spawn(async {}).abort_handle()
    });
    let c = held.expect("a connection");
    c.asked();
    assert!(c.good("k"));
    let pace = super::conns::Pace::new(&Times { body: Duration::from_millis(200), ..QUICK });
    let on = c.carry(pace, Duration::ZERO, files.take("k", |_| 1, 1).expect("a place"));
    c.answered();
    c.flushed();
    assert!(c.carries(), "between two pieces");
    drop(on);
    assert!(c.carries() && files.take("k", |_| 1, 1).is_none(), "its end is not out");
    c.overdue().await;
    c.flushed();
    assert!(!c.carries() && files.take("k", |_| 1, 1).is_some());
}

/// The answer after a file has the time of one, whatever its call was given.
#[tokio::test]
async fn an_answer_that_stands_still_ends() {
    let conns = Conns::new(Duration::from_secs(10), Duration::from_millis(50));
    let files: Arc<Calls> = Arc::default();
    let mut held = None;
    conns.open(|c| {
        held = Some(c);
        tokio::spawn(async {}).abort_handle()
    });
    let c = held.expect("a connection");
    c.asked();
    assert!(c.good("k"));
    let pace = super::conns::Pace::new(&Times { body: Duration::from_millis(200), ..QUICK });
    let on = c.carry(pace, Duration::from_secs(60), files.take("k", |_| 1, 1).expect("a place"));
    let watch = tokio::spawn({
        let c = c.clone();
        async move { c.overdue().await }
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!watch.is_finished(), "its call has longer");
    drop(on);
    c.answered();
    tokio::time::timeout(Duration::from_secs(2), watch).await.expect("in time").expect("over");
}
