// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! A client's text on its way to the MCP keys: over both protocols no key
//! but the checker's reads it before the checker let it pass.

mod common;

use std::net::SocketAddr;

use common::{consulate, door, eventually, http};
use molt_core::Command;
use nostr_relay_builder::MockRelay;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const SEAT: &str = "seat-secret";
const READ: &str = "read-secret";
const CHECK: &str = "check-secret";
const MARK: &str = "zebra-marker";

#[derive(Debug, Clone, Copy)]
enum Via {
    Line,
    Http,
}

/// One JSON-RPC exchange on a connection of its own.
async fn rpc(at: SocketAddr, via: Via, key: &str, method: &str, params: Value) -> Value {
    let msg = json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params }).to_string();
    let sock = TcpStream::connect(at).await.expect("connect");
    match via {
        Via::Line => {
            let mut s = BufReader::new(sock);
            let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "token": key } });
            s.write_all(format!("{hello}\n{msg}\n").as_bytes()).await.expect("write");
            let mut out = String::new();
            s.read_line(&mut out).await.expect("read");
            if method != "initialize" {
                out.clear();
                s.read_line(&mut out).await.expect("read");
            }
            serde_json::from_str(&out).expect("json")
        }
        Via::Http => {
            let mut s = sock;
            let msg = if method == "initialize" {
                json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": { "protocolVersion": "2025-03-26", "capabilities": {},
                    "clientInfo": { "name": "test", "version": "0" } } }).to_string()
            } else {
                msg
            };
            let req = format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAccept: application/json, text/event-stream\r\n\
                 Content-Type: application/json\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\n\r\n{msg}",
                msg.len()
            );
            s.write_all(req.as_bytes()).await.expect("write");
            let mut all = String::new();
            s.read_to_string(&mut all).await.expect("read");
            serde_json::from_str(all.split_once("\r\n\r\n").expect("a reply").1).unwrap_or(Value::Null)
        }
    }
}

async fn call(at: SocketAddr, via: Via, key: &str, tool: &str, args: Value) -> Value {
    rpc(at, via, key, "tools/call", json!({ "name": tool, "arguments": args })).await
}

/// The JSON a tool answered.
fn said(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| panic!("no answer: {reply}"))
}

async fn names(at: SocketAddr, via: Via, key: &str) -> Vec<String> {
    let got = rpc(at, via, key, "tools/list", json!({})).await;
    let list = got["result"]["tools"].as_array().unwrap_or_else(|| panic!("no list: {got}"));
    list.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect()
}

/// Every read a key has that needs no argument, and the ones that take the
/// request.
async fn sweep(at: SocketAddr, via: Via, key: &str, id: &str, thread: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for name in names(at, via, key).await {
        if name.starts_with("read_") || name.starts_with("list_") || name.starts_with("consulate_") || name == "status" {
            out.push((name.clone(), call(at, via, key, &name, json!({})).await));
        }
    }
    for (name, args) in [
        ("consulate_read", json!({ "id": id })),
        ("consulate_thread", json!({ "request": id })),
        ("consulate_list", json!({ "search": id })),
        ("consulate_list", json!({ "search": MARK })),
        ("read_state", json!({ "surface": "chat" })),
        ("read_state", json!({ "surface": "chat", "channel": thread })),
    ] {
        out.push((name.to_string(), call(at, via, key, name, args).await));
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_key_reads_a_clients_text_before_the_checker_let_it_pass() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, _b, client, _) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    let keys = json!({ "mcp_token": SEAT, "mcp_read_token": READ });
    a.execute(Command::PatchSettings { patch: keys }).await.expect("keys");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let at = listener.local_addr().expect("addr");
    let allow = vec!["127.0.0.1".parse().expect("ip")];
    tokio::spawn(molt_mcp::serve_listener(a.clone(), listener, false, allow, SEAT.to_string()));

    let port = door(&a).await;
    eventually("a serves", || async { http(port, &client, "GET", "/v1/queue", "").await.0 == 200 }).await;
    let body = json!({ "idempotency_key": "zebra-marker-key", "text": "zebra-marker text", "json": { "a": "zebra-marker json" } });
    let (status, taken) = http(port, &client, "POST", "/v1/requests", &body.to_string()).await;
    assert_eq!(status, 201, "{taken}");
    let id = taken["id"].as_str().expect("an id").to_string();
    let thread = said(&call(at, Via::Line, SEAT, "consulate_thread", json!({ "request": id })).await)["channel"]["channel"].clone();
    let post = json!({ "body": "it says: zebra-marker text", "channel": thread });
    let posted = call(at, Via::Line, SEAT, "chat_send", post).await;
    assert_eq!(posted["result"]["isError"], false, "{posted}");

    // not set up: withheld all the same
    let row = said(&call(at, Via::Http, SEAT, "consulate_list", json!({})).await)["rows"][0].clone();
    assert_eq!((&row["check"], &row["withheld"]), (&json!("not_set_up"), &json!(true)), "{row}");
    for via in [Via::Line, Via::Http] {
        for key in [SEAT, READ] {
            for (tool, reply) in sweep(at, via, key, &id, &thread).await {
                assert!(!reply.to_string().contains("zebra"), "{via:?} {key} {tool}: {reply}");
            }
        }
        let closed = rpc(at, via, "", "tools/list", json!({})).await;
        assert!(closed["result"].is_null(), "no key, no checker: {closed}");
    }

    let ran = tmp.path().join("ran");
    let patch = json!({ "mcp_check_token": CHECK, "consulate_check_command": format!("env > {}", ran.display()) });
    let set = call(at, Via::Http, SEAT, "patch_settings", patch).await;
    assert_eq!(set["result"]["isError"], false, "{set}");
    eventually("a run", || async { std::fs::read_to_string(&ran).is_ok_and(|env| !env.is_empty()) }).await;
    let env = std::fs::read_to_string(&ran).expect("the run's environment");
    assert!(!env.contains("zebra") && !env.contains(CHECK) && !env.contains(&id) && !env.contains("MOLT_WAKE"));
    for via in [Via::Line, Via::Http] {
        assert_eq!(names(at, via, CHECK).await, ["check_next", "check_submit"]);
        let hello = rpc(at, via, CHECK, "initialize", json!({ "token": CHECK })).await;
        let guide = hello["result"]["instructions"].as_str().unwrap_or_default();
        assert!(guide.contains("check_next") && !guide.contains("chat_send"), "{hello}");
        for tool in ["read_session", "consulate_read", "wiki_search", "chat_send"] {
            let refused = call(at, via, CHECK, tool, json!({ "id": id })).await;
            assert_eq!(refused["error"]["code"], -32001, "{tool} {refused}");
        }
        for key in [SEAT, READ] {
            let list = names(at, via, key).await;
            assert!(!list.iter().any(|t| t.starts_with("check_")), "{list:?}");
            for tool in ["check_next", "check_submit"] {
                let refused = call(at, via, key, tool, json!({})).await;
                assert_eq!(refused["error"]["code"], -32001, "{refused}");
            }
        }
    }

    let item = said(&call(at, Via::Http, CHECK, "check_next", json!({})).await);
    assert_eq!((&item["store"], &item["id"]), (&json!("consulate"), &json!(id)), "{item}");
    assert!(item["text"].as_str().is_some_and(|t| t.contains(MARK)));
    let verdict = |digest: &Value, result: &str| json!({ "store": "consulate", "id": id, "digest": digest, "result": result });
    for bad in [
        verdict(&json!("0".repeat(64)), "OK"),
        verdict(&item["digest"], "ok - zebra-marker"),
        verdict(&item["digest"], "zebra-marker"),
        verdict(&json!("zebra-marker"), "OK"),
        json!({ "store": "zebra-marker", "id": id, "digest": item["digest"], "result": "OK" }),
        json!({ "zebra-marker": 1 }),
    ] {
        let got = call(at, Via::Line, CHECK, "check_submit", bad).await;
        assert!(got["result"]["isError"] == true && !got.to_string().contains("zebra"), "{got}");
    }
    call(at, Via::Line, CHECK, "zebra-marker", json!({})).await;
    let row = said(&call(at, Via::Http, SEAT, "consulate_list", json!({})).await)["rows"][0].clone();
    assert_eq!(row["withheld"], true, "nothing of that was a word: {row}");
    let done = call(at, Via::Line, CHECK, "check_submit", verdict(&item["digest"], "OK")).await;
    assert_eq!(done["result"]["isError"], false, "{done}");

    let read = call(at, Via::Http, SEAT, "consulate_read", json!({ "id": id })).await;
    assert!(read.to_string().contains("zebra-marker text"), "{read}");
    let chat = call(at, Via::Line, SEAT, "read_state", json!({ "surface": "chat", "channel": thread })).await;
    assert!(chat.to_string().contains("zebra-marker text"), "{chat}");
    let log = call(at, Via::Http, SEAT, "read_mcp_log", json!({})).await;
    let checks = said(&call(at, Via::Http, SEAT, "read_mcp_log", json!({ "group": "checker" })).await);
    assert!(checks["entries"].as_array().is_some_and(|e| e.len() > 5), "{checks}");
    assert!(!log.to_string().contains("zebra") && !log.to_string().contains(CHECK), "{log}");
}
