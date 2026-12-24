// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Two real nodes with their external listeners: what a client hands in at
//! one it reads at the other, over REST and MCP.

mod common;

use common::{approve, consulate, door, eventually, http};
use molt_core::ext_store::Role;
use molt_core::Command;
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
