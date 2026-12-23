// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Two real nodes with their external listeners: what a client hands in at
//! one it reads at the other, over REST and MCP. The build's own switch is
//! still off; with it on: `cargo test -p molt-mcp --test consulate_door -- --ignored`.

use std::future::Future;
use std::time::{Duration, Instant};

use molt_core::consulate::KeyLimits;
use molt_core::ext_store::Role;
use molt_core::{Command, GroupConfig, ProposalState, Reply, SessionSettings, SessionView, Surface};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn session(w: &WalletHandle) -> Box<SessionView> {
    match w.execute(Command::ReadSession).await.expect("read session") {
        Reply::Session(s) => s,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn eventually<F: Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    let since = Instant::now();
    while !check().await {
        assert!(since.elapsed() < Duration::from_secs(120), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for(w: &WalletHandle, what: &str, pred: impl Fn(&SessionView) -> bool) {
    eventually(what, || async { pred(&*session(w).await) }).await;
}

async fn node(root: &std::path::Path, url: &str) -> WalletHandle {
    let settings = SessionSettings { workspace_dir: root.display().to_string(), ..SessionSettings::default() };
    let w = molt_engine::spawn_with_storage(GroupConfig::demo(), SessionView { settings, ..SessionView::default() });
    w.execute(Command::RelayAdd { url: url.to_string() }).await.expect("relay add");
    w.execute(Command::RelayConfirm { url: url.to_string(), accept_clearnet: true }).await.expect("confirm");
    wait_for(&w, "the relay", |s| s.settings.relays.iter().any(|r| r.confirmed)).await;
    w.execute(Command::RelayClearnetSession { unlock: true }).await.expect("unlock");
    w
}

/// A 2-of-2 over `url`.
async fn found(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle) {
    let (a, b) = (node(&root.join("a"), url).await, node(&root.join("b"), url).await);
    a.execute(Command::CreateStart { name: "R".into(), member: "a".into(), threshold: 2, members: 2, relays: Vec::new() })
        .await
        .expect("founding starts");
    wait_for(&a, "the link", |s| s.create.seats.iter().any(|x| molt_engine::FoundingInvite::parse(&x.link).is_ok())).await;
    let invite = session(&a).await.create.seats[0].link.clone();
    b.execute(Command::JoinStart { invite, member: "b".into(), relays: Vec::new() }).await.expect("join");
    wait_for(&a, "the join", |s| s.create.can_propose).await;
    let features = vec!["memory".to_string(), "block-v2".to_string()];
    a.execute(Command::CreatePropose { name: "R".into(), agenda: "one".into(), features }).await.expect("charter");
    let seed = session(&a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    wait_for(&b, "the charter", |s| s.join.awaiting_ratify).await;
    b.execute(Command::JoinConfirmCharter).await.expect("ratify");
    let seed = session(&b).await.join.seed.clone();
    b.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    wait_for(&a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("finish");
    wait_for(&b, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
    b.execute(Command::JoinFinish).await.expect("join finish");
    wait_for(&b, "entered", |s| !s.workspaces.is_empty()).await;
    (a, b)
}

/// `w` approves the open card with `op`.
async fn approve(w: &WalletHandle, op: &str) {
    eventually(op, || async {
        let Ok(Reply::Proposals { proposals, .. }) = w.execute(Command::LIST_ALL_PROPOSALS).await else { return false };
        let card = proposals.iter().find(|p| p.state == ProposalState::Proposed && p.payload["op"] == op);
        let Some(card) = card else { return false };
        w.execute(Command::Approve { proposal: card.id, note: None }).await.is_ok()
    })
    .await;
}

/// Opens the listener of `w`; its port.
async fn door(w: &WalletHandle) -> u16 {
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr").port();
    tokio::spawn(molt_mcp::serve_external(w.clone()));
    let patch = json!({ "consulate_rest": true, "consulate_mcp": true, "consulate_port": free });
    w.execute(Command::PatchSettings { patch }).await.expect("on");
    eventually("the port", || async { TcpStream::connect(("127.0.0.1", free)).await.is_ok() }).await;
    free
}

async fn http(port: u16, key: &str, method: &str, path: &str, body: &str) -> (u16, Value) {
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
fn limits() -> KeyLimits {
    KeyLimits { polls_per_min: Some(6_000), ..KeyLimits::default() }
}

#[ignore = "needs CONSULATE_READY"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_at_a_read_at_b_and_confirm() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found(tmp.path(), &relay.url().await.to_string()).await;
    let on = json!({ "op": "set_features", "value": "memory block-v2 consulate" });
    eventually("both announced", || async {
        a.execute(Command::Propose { surface: Surface::Organization, payload: on.clone() }).await.is_ok()
    })
    .await;
    approve(&b, "set_features").await;
    eventually("the key", || async {
        a.execute(Command::ConsulateKeyCreate { desc: "one".into(), limits: limits() }).await.is_ok()
    })
    .await;
    approve(&b, "key_set").await;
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
    let (at_a, at_b) = (door(&a).await, door(&b).await);

    let body = r#"{"idempotency_key":"one","text":"a question"}"#;
    eventually("a serves", || async { http(at_a, &key, "GET", "/v1/queue", "").await.0 == 200 }).await;
    let (status, taken) = http(at_a, &key, "POST", "/v1/requests", body).await;
    assert_eq!(status, 201, "{taken}");
    let id = taken["id"].as_str().expect("an id").to_string();
    let path = format!("/v1/requests/{id}/result");
    eventually("the request at b", || async { http(at_b, &key, "GET", &path, "").await.0 == 200 }).await;
    let answer = Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: Some("yes".into()), json: None };
    b.execute(answer).await.expect("put up");
    approve(&a, "answer").await;
    eventually("the answer at b", || async { http(at_b, &key, "GET", &path, "").await.1["status"] == "answered" }).await;
    let rest = http(at_b, &key, "GET", &path, "").await.1;
    assert_eq!(rest["text"], "yes");
    let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "request_result", "arguments": { "id": id } } });
    eventually("the answer at a", || async {
        let mcp = http(at_a, &key, "POST", "/mcp", &rpc.to_string()).await.1;
        let text = mcp["result"]["content"][0]["text"].as_str().unwrap_or("null");
        serde_json::from_str::<Value>(text).is_ok_and(|v| v["answer_id"] == rest["answer_id"])
    })
    .await;
    let answer_id = rest["answer_id"].as_str().expect("a released answer");
    assert_ne!(id, answer_id);
    assert_eq!(http(at_a, &key, "POST", &format!("/v1/queue/{id}/confirm"), "").await.0, 404);
    assert_eq!(http(at_a, &key, "GET", "/v1/queue", "").await.1["entries"][0]["answer_id"], answer_id);
    assert_eq!(http(at_a, &key, "POST", &format!("/v1/queue/{answer_id}/confirm"), "").await.0, 200);
    eventually("the queue at b", || async { http(at_b, &key, "GET", "/v1/queue", "").await.1["entries"] == json!([]) }).await;

    // a message without a request before it
    let send = Command::ConsulateSend { key: key_id, about: None, text: Some("a note".into()), json: None };
    b.execute(send).await.expect("send");
    approve(&a, "message").await;
    for at in [at_a, at_b] {
        eventually("the message in both queues", || async {
            http(at, &key, "GET", "/v1/queue", "").await.1["entries"][0]["type"] == "message"
        })
        .await;
    }
    let id = http(at_a, &key, "GET", "/v1/queue", "").await.1["entries"][0]["id"].as_str().expect("an id").to_string();
    for at in [at_a, at_b] {
        assert_eq!(http(at, &key, "GET", &format!("/v1/messages/{id}"), "").await.1["text"], "a note");
    }
    assert_eq!(http(at_a, &key, "POST", &format!("/v1/queue/{id}/confirm"), "").await.0, 200);
    eventually("the queue at b", || async { http(at_b, &key, "GET", "/v1/queue", "").await.1["entries"] == json!([]) }).await;

    b.execute(Command::CloseWorkspace).await.expect("close");
    eventually("the port closed", || async { TcpStream::connect(("127.0.0.1", at_b)).await.is_err() }).await;
}
