// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! A relay's event-size cap, learned node-locally, and the large frame only
//! part of the pool took (`docs_archive/transport/relay_pool.md` §5.3).
//! One accepting relay still counts as delivered.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use molt_net::dial::Dialer;
use molt_net::relay_runtime::PublishPool;
use molt_net::relay_size::{self, CapSource};
use molt_net::timeouts::RelayTimeouts;
use nostr::{EventBuilder, JsonUtil, Keys, Kind};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn dialer() -> Dialer {
    Dialer::resolve("none", "local", 0).expect("direct dialer")
}

fn event(content_len: usize) -> nostr::Event {
    EventBuilder::new(Kind::Custom(445), "x".repeat(content_len))
        .sign_with_keys(&Keys::generate())
        .expect("sign")
}

#[derive(Clone, Copy)]
enum OnLarge {
    /// strfry's `events.maxEventSize`.
    Refuse,
    /// nostr-rs-relay: a NOTICE, no OK.
    Notice,
    /// khatru, strfry's frame limit: the socket goes.
    Close,
}

/// A relay that takes every EVENT whose text frame is at most `cap` bytes
/// and answers a larger one the way `on_large` says. It serves no NIP-11.
async fn capped(cap: usize, on_large: OnLarge) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
                while let Some(Ok(msg)) = ws.next().await {
                    let Message::Text(t) = msg else { continue };
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
                    if v.get(0).and_then(|s| s.as_str()) != Some("EVENT") {
                        continue;
                    }
                    let id = v[1].get("id").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let frame = if t.len() <= cap {
                        serde_json::json!(["OK", id, true, ""])
                    } else {
                        match on_large {
                            OnLarge::Refuse => serde_json::json!(["OK", id, false, format!("invalid: event too large: {}", t.len())]),
                            OnLarge::Notice => serde_json::json!(["NOTICE", "event exceeded max size"]),
                            OnLarge::Close => return,
                        }
                    };
                    let _ = ws.send(Message::text(frame.to_string())).await;
                }
            });
        }
    });
    format!("ws://{addr}")
}

/// A relay that takes everything.
async fn open_relay() -> String {
    capped(usize::MAX, OnLarge::Refuse).await
}

fn pool(urls: Vec<String>) -> PublishPool {
    PublishPool::new(dialer(), urls)
        .with_timeouts(RelayTimeouts { connect: Duration::from_secs(5), publish: Duration::from_secs(5) })
}

fn wire(ev: &nostr::Event) -> u64 {
    u64::try_from(nostr::ClientMessage::event(ev.clone()).as_json().len()).expect("fits")
}

/// The capped relay refused `large` for its size, the other one took it,
/// and the frame is flagged as partial.
fn assert_flagged(p: &PublishPool, small_cap: &str, big: &str, large: &nostr::Event, source: CapSource) {
    let cap = relay_size::cap(small_cap).expect("cap learned");
    assert_eq!(cap.source, source);
    assert!(cap.bytes < wire(large), "{}", cap.bytes);
    assert!(relay_size::cap(big).is_none(), "the taker has no cap");
    let misses = p.size_misses();
    assert_eq!(misses.total, 1);
    let frame = misses.recent.first().expect("listed");
    assert_eq!(frame.bytes, wire(large));
    assert_eq!(frame.landed, vec![big.to_string()]);
    assert_eq!(frame.missed, vec![small_cap.to_string()]);
    assert_eq!(misses.per_relay.get(small_cap), Some(&1));
}

/// A relay's verdict in words (OK or NOTICE) teaches its cap, never counts
/// as an outage, and the frame that only the other relay took is flagged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_size_refusal_teaches_the_cap_and_flags_the_partial_frame() {
    for on_large in [OnLarge::Refuse, OnLarge::Notice] {
        let small_cap = capped(40 * 1024, on_large).await;
        let big = open_relay().await;
        let p = pool(vec![small_cap.clone(), big.clone()]);
        // a small frame passes both first: what the relay takes is known
        p.publish(&event(1_000)).await.expect("small lands");
        let large = event(60 * 1024);
        let began = tokio::time::Instant::now();
        let report = p.publish(&large).await.expect("one relay took it");
        assert_eq!(report.accepted, vec![big.clone()], "one accepting relay = delivered");
        assert!(began.elapsed() < Duration::from_secs(4), "no OK deadline waited out");
        let (_, reason) = report.failed.first().expect("the capped relay failed");
        assert!(reason.contains("too large") || reason.contains("exceeded"), "{reason}");
        assert_flagged(&p, &small_cap, &big, &large, CapSource::Refused);

        // the relay is live: the next small frame lands there at once
        let report = p.publish(&event(1_000)).await.expect("small lands");
        assert!(report.accepted.contains(&small_cap), "{report:?}");
    }
}

/// A socket that dies once on a large frame may be a collapsed circuit or
/// a restart: it trips the breaker as before and teaches nothing. A second
/// such death teaches the cap under its own tag.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_on_a_large_frame_counts_only_the_second_time() {
    let small_cap = capped(40 * 1024, OnLarge::Close).await;
    let big = open_relay().await;
    let p = pool(vec![small_cap.clone(), big.clone()]);
    p.publish(&event(1_000)).await.expect("small lands");

    let first = event(60 * 1024);
    let report = p.publish(&first).await.expect("one relay took it");
    let (_, reason) = report.failed.first().expect("the capped relay failed");
    assert!(!reason.contains("too large"), "one death is no verdict: {reason}");
    assert!(relay_size::cap(&small_cap).is_none(), "no cap from one death");
    assert_eq!(p.size_misses().total, 0, "not flagged");
    // the breaker is open, as before
    let skipped = p.publish(&event(1_000)).await.expect("the other relay takes it");
    assert!(skipped.failed.iter().any(|(u, r)| *u == small_cap && r.contains("backing off")), "{skipped:?}");

    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let second = event(60 * 1024);
    let report = p.publish(&second).await.expect("one relay took it");
    let (_, reason) = report.failed.first().expect("the capped relay failed");
    assert!(reason.contains("too large"), "{reason}");
    assert_flagged(&p, &small_cap, &big, &second, CapSource::Closed);
}

/// A NOTICE naming the size, read while a SMALL frame waits for its OK,
/// is not that frame's verdict: the frame lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stray_size_notice_does_not_refuse_a_small_frame() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
                while let Some(Ok(msg)) = ws.next().await {
                    let Message::Text(t) = msg else { continue };
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
                    let id = v[1].get("id").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let notice = serde_json::json!(["NOTICE", "event exceeded max size"]);
                    let _ = ws.send(Message::text(notice.to_string())).await;
                    let _ = ws.send(Message::text(serde_json::json!(["OK", id, true, ""]).to_string())).await;
                }
            });
        }
    });
    let url = format!("ws://{addr}");
    let p = pool(vec![url.clone()]);
    for _ in 0..2 {
        let report = p.publish(&event(1_000)).await.expect("lands");
        assert_eq!(report.accepted, vec![url.clone()]);
    }
    assert!(relay_size::cap(&url).is_none());
}

/// The admission probe still refuses a relay advertising a cap below the
/// budget when another `limitation` field is out of range for nostr's type.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_probe_reads_the_cap_past_a_bad_sibling_field() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut peek = [0u8; 2048];
                let n = s.peek(&mut peek).await.unwrap_or(0);
                if String::from_utf8_lossy(&peek[..n]).to_ascii_lowercase().contains("upgrade: websocket") {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(s).await else { return };
                    while let Some(Ok(_)) = ws.next().await {}
                    return;
                }
                let mut s = s;
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let body = r#"{"name":"t","limitation":{"max_message_length":65536,"max_subscriptions":99999999999}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/nostr+json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    let url = format!("ws://{addr}");
    let verdict = molt_net::relay_runtime::probe_relay(&dialer(), &url).await;
    let molt_net::relay_runtime::ProbeVerdict::Unusable(reason) = verdict else {
        panic!("a 64 KiB cap is unusable: {verdict:?}");
    };
    assert!(reason.contains("65536"), "{reason}");
}

/// A frame no relay took is not "partial", and a later landing of a
/// larger frame clears a cap that was wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_larger_landing_clears_a_learned_cap() {
    let url = open_relay().await;
    relay_size::record_too_large(&url, 30 * 1024);
    assert!(relay_size::cap(&url).is_some());
    let p = pool(vec![url.clone()]);
    p.publish(&event(40 * 1024)).await.expect("lands");
    assert!(relay_size::cap(&url).is_none(), "{:?}", relay_size::cap(&url));
    assert_eq!(p.size_misses().total, 0);
}

/// NIP-11 `max_message_length` is learned through nostr's own type; a
/// claim the relay's own landings contradict does not stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nip11_teaches_the_cap() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let body = r#"{"name":"t","supported_nips":["x"],"limitation":{"max_message_length":65536,"max_content_length":32000}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/nostr+json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    let url = format!("ws://{addr}");
    relay_size::__forget(&url);
    let got = molt_net::relay_runtime::probe_nip11_max_message(&dialer(), &url).await.expect("answered");
    assert_eq!(got, Some(65_536));
    let cap = relay_size::cap(&url).expect("learned");
    assert_eq!(cap.source, CapSource::Nip11);
    assert!(cap.bytes < 65_536, "the content cap is the smaller: {}", cap.bytes);
    relay_size::record_landed(&url, 70_000);
    assert!(relay_size::cap(&url).is_none(), "a larger landing outranks the claim");
}
