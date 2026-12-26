// SPDX-License-Identifier: GPL-3.0-or-later

//! A bridge's routes against the calls both projects agreed on.

use molt_core::consulate::door::{BODY_MAX, EVENTS_BODY_MAX};

use super::*;

fn agreed() -> Value {
    serde_json::from_str(include_str!("../../../../molt-core/tests/bridge_calls_v1.json")).expect("json")
}

fn text(v: &Value) -> &str {
    v.as_str().expect("a text")
}

/// What reached the engine, as JSON.
fn asked(seen: &Seen) -> Value {
    let [ExternalAsk::Bridge(ask)] = &seen.asks()[..] else { panic!("one call of a bridge") };
    serde_json::to_value(ask).expect("json")
}

#[tokio::test]
async fn every_agreed_call_reaches_the_engine_as_sent() {
    let (at, seen) = up().await;
    let all = agreed();
    let mut names = std::collections::BTreeSet::new();
    for call in all["calls"].as_array().expect("calls") {
        let (method, path, query) = (text(&call["method"]), text(&call["path"]), text(&call["query"]));
        let target = if query.is_empty() { path.to_string() } else { format!("{path}?{query}") };
        let bodies: Vec<String> = call["requests"].as_array().expect("a list").iter().map(ToString::to_string).collect();
        assert_eq!(bodies.is_empty(), method == "GET", "{path}");
        for body in if bodies.is_empty() { vec![String::new()] } else { bodies } {
            let g = send(at, method, &target, &body).await;
            assert_eq!((g.status, &g.body), (409, &json!({ "n": 1 })), "{path}: the engine's word and status");
            assert!(g.head.contains("retry-after: 42") && g.head.contains("cache-control: no-store"), "{}", g.head);
            let mut ask = asked(&seen);
            names.insert(text(&ask["call"]).to_string());
            if let Ok(sent) = serde_json::from_str::<Value>(&body) {
                ask.as_object_mut().expect("an object").remove("call");
                assert_eq!(ask, sent, "{path}");
            } else if path.ends_with("customers") || path.ends_with("actions") {
                assert_eq!(format!("bot={}&after={}", text(&ask["bot"]), text(&ask["after"])), query);
            }
        }
        let other = if method == "GET" { "POST" } else { "GET" };
        assert_eq!(send(at, other, path, "").await.status, 405, "{path}");
    }
    assert_eq!(names.len(), 8, "{names:?}");
    for path in ["/v1/bridge", "/v1/bridge/", "/v1/bridge/keys", "/v1/bridge/actions/a/b", "/v1/bridge/actions/a/files"] {
        assert_eq!(send(at, "GET", path, "").await.status, 404, "{path}");
    }
}

#[tokio::test]
async fn a_page_names_its_bot_and_nothing_unknown() {
    let (at, seen) = up().await;
    for (query, after) in [("?bot=00b1", json!(null)), ("?after=0a&bot=00b1", json!("0a"))] {
        assert_eq!(send(at, "GET", &format!("/v1/bridge/actions{query}"), "").await.status, 409);
        assert_eq!(asked(&seen), json!({ "call": "actions", "bot": "00b1", "after": after }));
    }
    for query in ["", "?", "?after=0a", "?bot=", "?bot=00b1&bot=00b1", "?bot=00B1", "?bot=%30", "?bot=00b1&limit=5", "?bot=00b1&"] {
        for path in ["actions", "customers"] {
            assert_eq!(send(at, "GET", &format!("/v1/bridge/{path}{query}"), "").await.status, 400, "{path}{query}");
        }
    }
    assert_eq!(send(at, "GET", "/v1/bridge/bots?bot=00b1", "").await.status, 400);
    assert_eq!(send(at, "POST", "/v1/bridge/events?bot=00b1", r#"{"events":[]}"#).await.status, 400);
    assert!(seen.asks().is_empty());
}

#[tokio::test]
async fn a_body_is_bounded_and_its_refusal_shows_nothing_of_it() {
    let (at, seen) = up().await;
    for (path, most) in [("events", EVENTS_BODY_MAX), ("contacts", BODY_MAX), ("receipts", BODY_MAX), ("redemptions", BODY_MAX)] {
        let path = format!("/v1/bridge/{path}");
        let g = send(at, "POST", &path, &" ".repeat(most + 1)).await;
        assert_eq!((g.status, &g.body["error"]), (413, &json!("too_large")), "{path}");
        let g = send(at, "POST", &path, r#"{"said":{"private":1}}"#).await;
        assert_eq!((g.status, &g.body["error"]), (400, &json!("bad_request")), "{path}");
        assert!(!g.body.to_string().contains("private"), "{}", g.body);
    }
    let one = agreed()["calls"].as_array().expect("calls").iter().find(|c| c["path"] == "/v1/bridge/events").expect("events")["requests"][0].to_string();
    let large = format!("{one}{}", " ".repeat(EVENTS_BODY_MAX - one.len()));
    assert_eq!(send(at, "POST", "/v1/bridge/events", &large).await.status, 409, "as large as agreed");
    assert!(matches!(&seen.asks()[..], [ExternalAsk::Bridge(BridgeAsk::Events { .. })]));
}

/// The bytes come as every file does, and end the connection.
#[tokio::test]
async fn a_replys_file_is_an_attachment() {
    let (at, seen) = up().await;
    *seen.store.out.lock().expect("lock") = (b"some bytes".to_vec(), "x.txt".into(), 0);
    let all = raw(at, request("GET", "/v1/bridge/actions/00aa/files/00bb", "", "").as_bytes(), false).await;
    let g = got(&all);
    assert!(g.status == 200 && all.ends_with("\r\n\r\nsome bytes"), "{all}");
    assert!(g.head.contains("content-disposition: attachment; filename=\"x.txt\"") && g.head.contains("connection: close"), "{}", g.head);
    assert_eq!(asked(&seen), json!({ "call": "file", "action": "00aa", "sha256": "00bb" }));
    assert_eq!(send(at, "GET", "/v1/bridge/actions/00aa/files/00bb?a=b", "").await.status, 400);
}
