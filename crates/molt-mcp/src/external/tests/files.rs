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
    out: Mutex<(Vec<u8>, String, usize)>,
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
        ExternalAsk::File { .. } => {
            let (bytes, name, cut) = at.store.out.lock().expect("lock").clone();
            let file = ExtFile { name: ExtText(name), mime: ExtText("text/html".into()), size: size_of(&bytes), sha256: SHA.into() };
            let (to, pieces) = mpsc::channel(2);
            tokio::spawn(async move {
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

/// One that does not read its file loses the connection.
#[tokio::test]
async fn a_reader_that_stops_is_cut_off() {
    let fast = Times { life: Duration::from_millis(300), drain: Duration::from_millis(300), slowest: 20_000_000, ..QUICK };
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
