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

/// One call on a pipe, which carries no key and is the seat.
async fn piped(a: &molt_engine::WalletHandle, tool: &str, args: Value) -> Value {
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

/// How many rows the reply holds under this name.
type Rows = Option<(&'static str, usize)>;

/// The arguments of the reads that need some.
fn asked(id: &str, thread: &Value) -> Vec<(&'static str, Value, Rows)> {
    vec![
        ("consulate_list", json!({}), Some(("rows", 1))),
        ("consulate_list", json!({ "search": id }), Some(("rows", 1))),
        ("consulate_list", json!({ "search": MARK }), Some(("rows", 0))),
        ("consulate_read", json!({ "id": id }), None),
        ("consulate_thread", json!({ "request": id }), None),
        ("read_state", json!({ "surface": "chat" }), None),
        ("read_state", json!({ "surface": "chat", "channel": thread }), Some(("applied", 1))),
        ("read_proposal", json!({ "id": 1 }), None),
        ("wiki_read", json!({ "path": "notes.md" }), None),
        ("wiki_read_many", json!({ "items": [{ "path": "notes.md" }] }), None),
        ("wiki_links", json!({ "path": "notes.md" }), None),
        ("wiki_neighbors", json!({ "path": "notes.md" }), None),
        ("wiki_get", json!({ "path": "notes.md" }), None),
        ("wiki_resolve", json!({ "name": "a" }), None),
        ("wiki_search", json!({ "query": "marmalade" }), Some(("hits", 1))),
    ]
}

fn is_read(name: &str) -> bool {
    let writes = ["wiki_edit", "wiki_export", "wiki_draft_save"];
    ["read_", "list_", "wiki_", "consulate_list", "consulate_read", "consulate_thread", "consulate_keys", "status"].iter().any(|p| name.starts_with(p))
        && !writes.contains(&name)
}

/// Every read over every way in: the seat's, the read-only key's, the pipe's.
async fn sweep(a: &molt_engine::WalletHandle, at: SocketAddr, id: &str, thread: &Value) {
    let ways = [(Some(Via::Line), SEAT), (Some(Via::Http), SEAT), (Some(Via::Line), READ), (Some(Via::Http), READ), (None, SEAT)];
    for (via, key) in ways {
        let listed: Vec<String> = names(at, via.unwrap_or(Via::Line), key).await.into_iter().filter(|n| is_read(n)).collect();
        let table = asked(id, thread);
        let mut calls: Vec<(String, Value, Rows)> = Vec::new();
        for name in &listed {
            let given: Vec<_> = table.iter().filter(|(n, ..)| n == name).collect();
            if given.is_empty() {
                calls.push((name.clone(), json!({}), None));
            }
            calls.extend(given.into_iter().map(|(n, args, rows)| ((*n).to_string(), args.clone(), *rows)));
        }
        assert!(calls.len() > if key == SEAT { 30 } else { 8 }, "{key}: {}", calls.len());
        let mut wrong = Vec::new();
        for (tool, args, rows) in calls {
            let reply = match via {
                Some(via) => call(at, via, key, &tool, args.clone()).await,
                None => piped(a, &tool, args.clone()).await,
            };
            assert!(!reply.to_string().contains("zebra"), "{via:?} {key} {tool} {args}: {reply}");
            // an error proves nothing withheld
            if reply["result"]["isError"] != json!(false) {
                wrong.push(format!("{tool} {args}: {reply}"));
                continue;
            }
            if let Some((list, n)) = rows {
                assert_eq!(said(&reply)[list].as_array().map(Vec::len), Some(n), "{via:?} {key} {tool} {args}: {reply}");
            }
        }
        assert!(wrong.is_empty(), "{via:?} {key}\n{}", wrong.join("\n"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_key_reads_a_clients_text_before_the_checker_let_it_pass() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, client, _) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    let keys = json!({ "mcp_token": SEAT, "mcp_read_token": READ, "wiki_agent_search": true });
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
    // so that the wiki reads have something to answer
    let page = json!({ "summary": "one", "edits": [{ "op": "create", "path": "notes.md", "content": "# a\n\nbread and marmalade\n" }] });
    let edited = call(at, Via::Http, SEAT, "wiki_edit", page).await;
    assert_eq!(edited["result"]["isError"], false, "{edited}");
    common::approve(&b, "wiki_patch").await;
    eventually("the page", || async { call(at, Via::Http, READ, "wiki_get", json!({ "path": "notes.md" })).await["result"]["isError"] == json!(false) }).await;
    eventually("the wiki index", || async { call(at, Via::Http, READ, "wiki_props", json!({})).await["result"]["isError"] == json!(false) }).await;
    sweep(&a, at, &id, &thread).await;
    for via in [Via::Line, Via::Http] {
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

    // a run and a session of the workspace are nothing to what is opened next
    let pid = tmp.path().join("pid");
    let patch = json!({ "consulate_check_command": format!("sleep 60 & echo $! > {}; wait", pid.display()) });
    a.execute(Command::PatchSettings { patch }).await.expect("a slow checker");
    let mut session = BufReader::new(TcpStream::connect(at).await.expect("connect"));
    let mut ask = async |method: &str, params: Value| {
        let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        session.write_all(format!("{msg}\n").as_bytes()).await.expect("write");
        let mut out = String::new();
        session.read_line(&mut out).await.expect("read");
        serde_json::from_str::<Value>(&out).expect("json")
    };
    let next = json!({ "name": "check_next" });
    assert!(ask("initialize", json!({ "token": CHECK })).await["error"].is_null());
    assert!(said(&ask("tools/call", next.clone()).await)["id"].is_null(), "none waits");
    let body = json!({ "idempotency_key": "two", "text": "zebra-marker again" });
    // the vote on the page moved the chain
    eventually("the second request", || async { http(port, &client, "POST", "/v1/requests", &body.to_string()).await.0 / 100 == 2 }).await;
    let (_, two) = http(port, &client, "POST", "/v1/requests", &body.to_string()).await;
    let runs = || std::fs::read_to_string(&pid).ok().filter(|p| p.ends_with('\n')).map(|p| {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", p.trim())).unwrap_or_default();
        !stat.is_empty() && !stat.contains(") Z ")
    });
    eventually("the slow run", || async { runs() == Some(true) }).await;
    let ws = common::session(&a).await.active_workspace.clone();
    a.execute(Command::CloseWorkspace).await.expect("closed");
    eventually("its end", || async { runs() == Some(false) }).await;
    a.execute(Command::PatchSettings { patch: json!({ "consulate_check_command": "true" }) }).await.expect("a quick one");
    a.execute(Command::OpenWorkspace { id: ws }).await.expect("opened");
    let stale = ask("tools/call", next.clone()).await;
    assert_eq!(stale["error"]["code"], -32001, "{stale}");
    eventually("the store", || async {
        said(&call(at, Via::Http, SEAT, "consulate_list", json!({})).await)["rows"].as_array().is_some_and(|r| r.len() == 2)
    })
    .await;
    let row = |id: &Value| { let id = id.clone(); async move { said(&call(at, Via::Http, SEAT, "consulate_list", json!({ "search": id })).await)["rows"][0].clone() } };
    assert_eq!(row(&json!(id)).await["check"], "ok", "the word outlived the seat");
    assert_eq!(row(&two["id"]).await["withheld"], true);
}
