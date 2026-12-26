// SPDX-License-Identifier: GPL-3.0-or-later

//! Two real nodes with a Consulate, and the client's side of it.
#![allow(dead_code)]

use std::future::Future;
use std::time::{Duration, Instant};

use molt_core::consulate::KeyLimits;
use molt_core::{Command, GroupConfig, ProposalState, Reply, SessionSettings, SessionView, Surface};
use molt_engine::WalletHandle;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub async fn session(w: &WalletHandle) -> Box<SessionView> {
    match w.execute(Command::ReadSession).await.expect("read session") {
        Reply::Session(s) => s,
        other => panic!("unexpected: {other:?}"),
    }
}

pub async fn eventually<F: Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    let since = Instant::now();
    while !check().await {
        assert!(since.elapsed() < Duration::from_secs(120), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn wait_for(w: &WalletHandle, what: &str, pred: impl Fn(&SessionView) -> bool) {
    eventually(what, || async { pred(&*session(w).await) }).await;
}

pub async fn node(root: &std::path::Path, url: &str) -> WalletHandle {
    let settings = SessionSettings { workspace_dir: root.display().to_string(), ..SessionSettings::default() };
    let w = molt_engine::spawn_with_storage(GroupConfig::demo(), SessionView { settings, log_dir: root.join("logs").display().to_string(), ..SessionView::default() });
    w.execute(Command::RelayAdd { url: url.to_string() }).await.expect("relay add");
    w.execute(Command::RelayConfirm { url: url.to_string(), accept_clearnet: true }).await.expect("confirm");
    wait_for(&w, "the relay", |s| s.settings.relays.iter().any(|r| r.confirmed)).await;
    w.execute(Command::RelayClearnetSession { unlock: true }).await.expect("unlock");
    w
}

/// A 2-of-2 over `url`.
pub async fn found(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle) {
    let (a, b) = (node(&root.join("a"), url).await, node(&root.join("b"), url).await);
    found_on(&a, &b).await;
    (a, b)
}

/// The two nodes found one more.
pub async fn found_on(a: &WalletHandle, b: &WalletHandle) {
    a.execute(Command::CreateStart { name: "R".into(), member: "a".into(), threshold: 2, members: 2, relays: Vec::new() })
        .await
        .expect("founding starts");
    wait_for(a, "the link", |s| s.create.seats.iter().any(|x| molt_engine::FoundingInvite::parse(&x.link).is_ok())).await;
    let invite = session(a).await.create.seats[0].link.clone();
    b.execute(Command::JoinStart { invite, member: "b".into(), relays: Vec::new() }).await.expect("join");
    wait_for(a, "the join", |s| s.create.can_propose).await;
    let features = vec!["memory".to_string(), "block-v2".to_string()];
    a.execute(Command::CreatePropose { name: "R".into(), agenda: "one".into(), features }).await.expect("charter");
    let seed = session(a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    wait_for(b, "the charter", |s| s.join.awaiting_ratify).await;
    b.execute(Command::JoinConfirmCharter).await.expect("ratify");
    let seed = session(b).await.join.seed.clone();
    b.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    wait_for(a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("finish");
    wait_for(b, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
    b.execute(Command::JoinFinish).await.expect("join finish");
    wait_for(b, "entered", |s| !s.workspaces.is_empty()).await;
}

/// `w` approves the open card with `op`.
pub async fn approve(w: &WalletHandle, op: &str) {
    eventually(op, || async {
        let Ok(Reply::Proposals { proposals, .. }) = w.execute(Command::LIST_ALL_PROPOSALS).await else { return false };
        let card = proposals.iter().find(|p| p.state == ProposalState::Proposed && p.payload["op"] == op);
        let Some(card) = card else { return false };
        w.execute(Command::Approve { proposal: card.id, note: None }).await.is_ok()
    })
    .await;
}

/// One call on a pipe, which carries no key and is the seat.
pub async fn piped(a: &WalletHandle, tool: &str, args: Value) -> Value {
    let (ours, theirs) = tokio::io::duplex(4 * 1024 * 1024);
    let (read, write) = tokio::io::split(theirs);
    let served = tokio::spawn(molt_mcp::serve_pipe(a.clone(), BufReader::new(read), write));
    let mut ours = BufReader::new(ours);
    let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    ours.write_all(format!("{msg}\n").as_bytes()).await.expect("write");
    let mut out = String::new();
    ours.read_line(&mut out).await.expect("read");
    served.abort();
    serde_json::from_str(&out).expect("json")
}

/// What the tool answered this seat's agent.
pub async fn tool(w: &WalletHandle, name: &str, args: Value) -> Result<Value, String> {
    let told = piped(w, name, args).await;
    let text = told["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no answer: {told}")).to_string();
    if told["result"]["isError"] != false {
        return Err(text);
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// Opens the listener of `w`; its port.
pub async fn door(w: &WalletHandle) -> u16 {
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr").port();
    tokio::spawn(molt_mcp::serve_external(w.clone()));
    let patch = json!({ "consulate_rest": true, "consulate_mcp": true, "consulate_port": free });
    w.execute(Command::PatchSettings { patch }).await.expect("on");
    eventually("the port", || async { TcpStream::connect(("127.0.0.1", free)).await.is_ok() }).await;
    free
}

pub async fn http(port: u16, key: &str, method: &str, path: &str, body: &str) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept: application/json, text/event-stream\r\n\
         Authorization: Bearer {key}\r\n{kind}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.expect("write");
    let mut all = String::new();
    s.read_to_string(&mut all).await.expect("read");
    let (head, body) = all.split_once("\r\n\r\n").expect("a reply");
    let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).expect("a status");
    (status, serde_json::from_str(body).expect("json"))
}

/// Waiting here is polling.
pub fn limits() -> KeyLimits {
    KeyLimits { polls_per_min: Some(6_000), ..KeyLimits::default() }
}

/// A Consulate over `url`: both nodes, one API key and its id.
pub async fn consulate(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle, String, String) {
    let (a, b) = found(root, url).await;
    let (key, key_id) = open_consulate(&a, &b).await;
    (a, b, key, key_id)
}

/// Votes the Consulate in; one API key and its id.
pub async fn open_consulate(a: &WalletHandle, b: &WalletHandle) -> (String, String) {
    let on = json!({ "op": "set_features", "value": "memory block-v2 consulate" });
    eventually("both announced", || async {
        a.execute(Command::Propose { surface: Surface::Organization, payload: on.clone() }).await.is_ok()
    })
    .await;
    approve(b, "set_features").await;
    eventually("the key", || async {
        a.execute(Command::ConsulateKeyCreate { desc: "one".into(), limits: limits() }).await.is_ok()
    })
    .await;
    approve(b, "key_set").await;
    let mut key = None;
    let mut key_id = String::new();
    eventually("the secret", || async {
        let Ok(Reply::ConsulateKeys(view)) = a.execute(Command::ConsulateKeys).await else { return false };
        view.keys.iter().any(|k| k.to_reveal)
    })
    .await;
    if let Ok(Reply::ConsulateKeys(view)) = a.execute(Command::ConsulateKeys).await {
        key_id.clone_from(&view.keys[0].key);
        let id = key_id.clone();
        if let Ok(Reply::ConsulateKey { secret, .. }) = a.execute(Command::ConsulateKeyReveal { key: id }).await {
            key = Some(secret.0.clone());
        }
    }
    let key = key.expect("shown once");
    (key, key_id)
}

/// `bytes` over the raw route; what it answers.
pub async fn upload(port: u16, key: &str, bytes: &[u8]) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let head = format!(
        "POST /v1/files HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    );
    s.write_all(head.as_bytes()).await.expect("write");
    // a refusal by the head closes the way in; its answer is still there
    for piece in bytes.chunks(64 * 1024) {
        if s.write_all(piece).await.is_err() {
            break;
        }
    }
    let (mut all, mut some) = (Vec::new(), [0; 4096]);
    while let Ok(n @ 1..) = s.read(&mut some).await {
        all.extend_from_slice(&some[..n]);
    }
    let all = String::from_utf8(all).expect("text");
    let (head, body) = all.split_once("\r\n\r\n").expect("a reply");
    let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).expect("a status");
    (status, serde_json::from_str(body).expect("json"))
}

/// Requests of up to `bytes`, by vote.
pub async fn size_limit(a: &WalletHandle, b: &WalletHandle, bytes: u32) {
    let limits = molt_core::consulate::Limits { bytes, ..molt_core::consulate::Limits::default() };
    eventually("the settings", || async {
        a.execute(Command::ConsulateSettings { limits: Some(limits), retention_secs: None }).await.is_ok()
    })
    .await;
    approve(b, "settings").await;
}

/// File `sha256` of the released answer `id`.
pub async fn download(port: u16, key: &str, id: &str, sha256: &str) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let head = format!("GET /v1/answers/{id}/files/{sha256} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {key}\r\n\r\n");
    s.write_all(head.as_bytes()).await.expect("write");
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.expect("read");
    assert!(all.starts_with(b"HTTP/1.1 200"), "{:?}", String::from_utf8_lossy(&all[..all.len().min(300)]));
    let at = all.windows(4).position(|w| w == b"\r\n\r\n").expect("a head");
    all.split_off(at + 4)
}
