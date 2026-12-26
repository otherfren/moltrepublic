// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Two real nodes with their external listeners: what a client hands in at
//! one it reads at the other, over REST and MCP.

mod common;

use common::{approve, consulate, door, download, eventually, http, size_limit, upload};
use molt_core::ext_store::{Book, FileState, Role};
use molt_core::{Command, ProposalState, Reply};
use nostr_relay_builder::MockRelay;
use serde_json::{json, Value};
use tokio::net::TcpStream;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_at_a_read_at_b_and_confirm() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, key, key_id) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    let (at_a, at_b) = (door(&a).await, door(&b).await);

    let body = r#"{"idempotency_key":"one","text":"a question"}"#;
    eventually("a serves", || async { http(at_a, &key, "GET", "/v1/queue", "").await.0 == 200 }).await;
    let (status, taken) = http(at_a, &key, "POST", "/v1/requests", body).await;
    assert_eq!(status, 201, "{taken}");
    let id = taken["id"].as_str().expect("an id").to_string();
    let path = format!("/v1/requests/{id}/result");
    eventually("the request at b", || async { http(at_b, &key, "GET", &path, "").await.0 == 200 }).await;
    let answer = Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: Some("yes".into()), json: None, files: vec![] };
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
    let send = Command::ConsulateSend { key: key_id, about: None, text: Some("a note".into()), json: None, files: vec![] };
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

fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| u8::try_from((i / 251 + i) % 256).expect("a byte")).collect()
}

/// A file handed in at one door is whole at the other seat, and the same
/// request passes there without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_takes_its_file_along() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, key, key_id) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    let (at_a, at_b) = (door(&a).await, door(&b).await);
    size_limit(&a, &b, 200_000).await;
    for at in [at_a, at_b] {
        eventually("the size, and every seat takes files", || async {
            http(at, &key, "GET", "/v1/capabilities", "").await.1["files"] == json!({ "accepted": true, "max_bytes": 200_000, "max_files": 8 })
        })
        .await;
    }
    let file = bytes(100_000);
    let (status, brought) = upload(at_a, &key, &file).await;
    assert_eq!((status, &brought["size"]), (201, &json!(100_000)));
    assert_eq!(upload(at_a, &key, &bytes(200_001)).await.0, 413);
    let body = json!({ "idempotency_key": "one", "files": [
        { "name": "a.bin", "mime": "application/pdf", "size": 100_000, "sha256": brought["sha256"] }] })
    .to_string();
    assert_eq!(http(at_b, &key, "POST", "/v1/requests", &body).await.1["error"], "file_missing", "it is at the other door");
    // b has no room for the file yet
    let room = |bytes: u64| Command::PatchSettings { patch: json!({ "external_files_bytes": bytes }) };
    b.execute(room(1)).await.expect("no room");
    let (status, taken) = http(at_a, &key, "POST", "/v1/requests", &body).await;
    assert_eq!(status, 201, "{taken}");
    assert_eq!(taken["intake"], "stored");
    let id = taken["id"].as_str().expect("an id").to_string();
    let state = || async {
        let Ok(Reply::ConsulateItem(v)) = b.execute(Command::ConsulateRead { id: id.clone() }).await else { return None };
        v.row.external.and_then(|e| e.files.first().map(|f| f.state))
    };
    // the request comes first: b takes it again, and counts itself once it has the file
    eventually("the request at b", || async { state().await == Some(FileState::NoRoom) }).await;
    let (status, again) = http(at_b, &key, "POST", "/v1/requests", &body).await;
    assert_eq!((status, again["id"].as_str(), &again["intake"]), (200, Some(id.as_str()), &json!("stored")));
    b.execute(room(2_000_000_000)).await.expect("room");
    eventually("the file at b", || async { state().await == Some(FileState::Here) }).await;
    for at in [at_a, at_b] {
        eventually("two hold it", || async { http(at, &key, "POST", "/v1/requests", &body).await.1["intake"] == "replicated" }).await;
    }

    // the answer's file: from a's disk, by a's vote and b's, to both doors
    let seat = a.for_caller(molt_engine::Caller::Seat);
    let (from, reply) = (tmp.path().join("reply.pdf"), bytes(120_000));
    std::fs::write(&from, &reply).expect("write");
    let add = |path: &std::path::Path| Command::ExternalFileAdd { store: Book::Consulate, to: key_id.clone(), path: path.to_string_lossy().into_owned(), name: None, mime: None };
    std::fs::write(tmp.path().join("empty"), b"").expect("write");
    for (name, why) in [("none", "not readable"), (".", "no plain file"), ("empty", "empty")] {
        let got = seat.execute(add(&tmp.path().join(name))).await.expect_err(name).to_string();
        assert!(got.contains(why), "{name}: {got}");
    }
    let Reply::ExternalFile { file } = seat.execute(add(&from)).await.expect("taken in") else { panic!("no file") };
    assert_eq!((file.name.0.as_str(), file.mime.0.as_str(), file.size), ("reply.pdf", "application/pdf", 120_000));
    let answer = Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: None, json: None, files: vec![file.clone()] };
    b.execute(room(1)).await.expect("no room");
    seat.execute(answer).await.expect("put up");
    // b has the answer but not its file: no vote on it
    let draft = || async {
        let Ok(Reply::ConsulateItem(v)) = b.execute(Command::ConsulateRead { id: id.clone() }).await else { return None };
        v.versions.first().and_then(|v| v.files.first().map(|f| f.state))
    };
    eventually("the answer at b", || async { draft().await == Some(FileState::NoRoom) }).await;
    let card = || async {
        let Ok(Reply::Proposals { proposals, .. }) = b.execute(Command::LIST_ALL_PROPOSALS).await else { return None };
        proposals.iter().find(|p| p.state == ProposalState::Proposed && p.payload["op"] == "answer").map(|p| p.id)
    };
    eventually("its card at b", || async { card().await.is_some() }).await;
    let vote = Command::Approve { proposal: card().await.expect("a card"), note: None };
    let refused = b.execute(vote.clone()).await.expect_err("a file is missing").to_string();
    assert!(refused.contains("files still on their way"), "{refused}");
    b.execute(room(2_000_000_000)).await.expect("room");
    eventually("the file at b", || async { draft().await == Some(FileState::Here) }).await;
    b.execute(vote).await.expect("now it can");
    let path = format!("/v1/requests/{id}/result");
    for at in [at_a, at_b] {
        eventually("the answer", || async { http(at, &key, "GET", &path, "").await.1["status"] == "answered" }).await;
        let told = http(at, &key, "GET", &path, "").await.1;
        let answer_id = told["answer_id"].as_str().expect("an id");
        assert_eq!(told["files"][0]["sha256"], file.sha256);
        assert_eq!(download(at, &key, answer_id, &file.sha256).await, reply);
    }
    // the client's own file, to a folder at b
    let out = tmp.path().join("out");
    std::fs::create_dir(&out).expect("a folder");
    let save = Command::ExternalFileSave { store: Book::Consulate, id, version: None, sha256: brought["sha256"].as_str().expect("a hash").into(), dest: Some(out.to_string_lossy().into_owned()) };
    let agent = b.for_caller(molt_engine::Caller::Seat);
    let refused = agent.execute(save.clone()).await.expect_err("unchecked").to_string();
    assert!(refused.contains("check_release"), "{refused}");
    let window = b.for_caller(molt_engine::Caller::Window);
    let Reply::ExternalFileSaved { path, .. } = window.execute(save).await.expect("saved") else { panic!("not saved") };
    assert_eq!(std::fs::read(path).expect("written"), bytes(100_000));
}

/// Of this process, client included, KiB.
#[cfg(target_os = "linux")]
fn memory(line: &str) -> u64 {
    let all = std::fs::read_to_string("/proc/self/status").expect("status");
    let found = all.lines().find_map(|l| l.strip_prefix(line)).expect("the line");
    found.trim_matches(|c: char| !c.is_ascii_digit()).parse().expect("a number")
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn what_a_large_upload_costs() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, key, _) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    let at = door(&a).await;
    size_limit(&a, &b, 50_000_000).await;
    eventually("the size", || async { http(at, &key, "GET", "/v1/capabilities", "").await.1["files"]["max_bytes"] == 50_000_000 }).await;
    let file = bytes(50_000_000);
    for _ in 0..3 {
        std::fs::write("/proc/self/clear_refs", "5").expect("reset the peak");
        let (before, since) = (memory("VmRSS:"), std::time::Instant::now());
        assert_eq!(upload(at, &key, &file).await.0, 201);
        let peak = memory("VmHWM:");
        println!("before {before} KiB, peak {peak} KiB, {:?}", since.elapsed());
        assert!(peak < before + 8 * 1_024, "the file does not lie in memory");
    }
}
