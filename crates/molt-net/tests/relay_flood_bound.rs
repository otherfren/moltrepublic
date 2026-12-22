// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **buzz B3 step 2 + chain divergence S2** — the stored-replay bound.
//!
//! A relay that replays forever costs a signature verification and a
//! dedup-ring slot per event, so one REQ may replay at most the bound. But a
//! healthy relay of an active group legitimately holds more than that, so
//! the bound ends the SESSION and the replay continues in pages backwards
//! with `until` (`docs_archive/chain/chain_divergence_plan.md` S2, C6/C7). Only a
//! relay whose pages do not move back is backed off - and even then its
//! supervisor keeps running.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use molt_net::dial::Dialer;
use molt_net::relay_runtime::{RelayDownReason, RelayHealth, RelayRuntime, WalkBook};
use nostr::{Alphabet, EventBuilder, Filter, Keys, Kind, SingleLetterTag, Tag, Timestamp};
use nostr_relay_builder::MockRelay;

mod common;

const H: &str = "6d6f6c74";

fn dialer() -> Dialer {
    Dialer::resolve("none", "local", 0).expect("direct dialer")
}

fn filter() -> Filter {
    Filter::new()
        .kind(Kind::Custom(445))
        .custom_tag(SingleLetterTag::lowercase(Alphabet::H), H)
}

/// `n` events, one per `step` seconds back from `newest`.
fn events(n: u64, newest: u64, step: u64) -> Vec<nostr::Event> {
    let keys = Keys::generate();
    (0..n)
        .map(|i| {
            EventBuilder::new(Kind::Custom(445), format!("e{i}"))
                .tag(Tag::parse(["h", H]).expect("h tag"))
                .custom_created_at(Timestamp::from_secs(newest - i * step))
                .sign_with_keys(&keys)
                .expect("sign")
        })
        .collect()
}

/// How a [`scripted_relay`] answers a REQ (newest first).
#[derive(Clone, Copy)]
enum Script {
    /// NIP-01: honours `since`/`until`, then EOSE.
    Honest,
    /// Ignores `until`: the same newest page on every REQ, never EOSE.
    SamePage,
    /// The FIRST connection sends this many events and drops; later ones
    /// are honest.
    CutAfter(usize),
}

struct Scripted {
    url: String,
    /// The filter of every REQ, in arrival order.
    reqs: Arc<Mutex<Vec<serde_json::Value>>>,
}

/// A hand-scripted relay over a fixed store (sorted newest first).
async fn scripted_relay(mut store: Vec<nostr::Event>, script: Script) -> Scripted {
    store.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    let store = Arc::new(store);
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!(
        "ws://127.0.0.1:{}",
        listener.local_addr().expect("addr").port()
    );
    let log = reqs.clone();
    tokio::spawn(async move {
        let mut conn = 0usize;
        while let Ok((stream, _)) = listener.accept().await {
            conn += 1;
            let first = conn == 1;
            let store = store.clone();
            let log = log.clone();
            tokio::spawn(async move {
                use futures_util::{SinkExt, StreamExt};
                use tokio_tungstenite::tungstenite::Message;
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    let Ok(text) = msg.into_text() else { continue };
                    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
                        continue;
                    };
                    if parsed.get(0).and_then(|v| v.as_str()) != Some("REQ") {
                        continue;
                    }
                    let sub = parsed
                        .get(1)
                        .and_then(|v| v.as_str())
                        .unwrap_or("s")
                        .to_string();
                    let f = parsed.get(2).cloned().unwrap_or_default();
                    log.lock().expect("log").push(f.clone());
                    let since = f.get("since").and_then(|v| v.as_u64()).unwrap_or(0);
                    let until = f.get("until").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                    let honest = |e: &&nostr::Event| {
                        let t = e.created_at.as_secs();
                        t >= since && t <= until
                    };
                    let (page, eose): (Vec<&nostr::Event>, bool) = match script {
                        Script::Honest => (store.iter().filter(honest).collect(), true),
                        Script::SamePage => (store.iter().collect(), false),
                        Script::CutAfter(k) if first => {
                            (store.iter().filter(honest).take(k).collect(), false)
                        }
                        Script::CutAfter(_) => (store.iter().filter(honest).collect(), true),
                    };
                    for e in page {
                        let frame = serde_json::json!(["EVENT", sub, e]).to_string();
                        if ws.send(Message::text(frame)).await.is_err() {
                            return;
                        }
                    }
                    if eose {
                        let frame = serde_json::json!(["EOSE", sub]).to_string();
                        let _ = ws.send(Message::text(frame)).await;
                    } else if matches!(script, Script::CutAfter(_)) {
                        return; // drop the connection mid-replay
                    }
                }
            });
        }
    });
    Scripted { url, reqs }
}

async fn drain(sub: &mut molt_net::relay_runtime::Subscription) -> Vec<nostr::EventId> {
    let mut got = Vec::new();
    while let Some(ev) = sub.recv(Duration::from_millis(800)).await {
        got.push(ev.id);
    }
    got
}

/// C6: a relay holding three times the bound is READ, in pages, and stays
/// up; its cursor lands on the newest event once the replay completed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_relay_is_paged_through_not_dropped() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let now = Timestamp::now().as_secs();
    let store = events(60, now - 10, 10);
    let rt = RelayRuntime::new(dialer(), vec![url.clone()])
        .with_history_bound(20)
        .with_backoff(Duration::from_millis(20), Duration::from_millis(200));
    for e in &store {
        rt.publish(e).await.expect("seed");
    }

    let mut sub = rt.clone().subscribe(filter()).await.expect("subscribe");
    let got = drain(&mut sub).await;
    for e in &store {
        assert!(
            got.contains(&e.id),
            "missing {} of {} delivered",
            e.created_at.as_secs(),
            got.len()
        );
    }
    assert!(
        sub.synced(Duration::from_secs(2)).await,
        "a completed paged replay syncs"
    );
    assert_eq!(rt.health().await.get(&url), Some(&RelayHealth::Up));
    assert_eq!(
        rt.down_reasons().await.get(&url),
        None,
        "a completed replay clears the reason"
    );
    assert_eq!(rt.cursors().await.get(&url), Some(&(now - 10)));
}

/// A relay whose page never moves back is backed off with the long
/// backoff - and the subscription survives: it is retried later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_stuck_on_one_page_is_backed_off_not_dropped() {
    let now = Timestamp::now().as_secs();
    let relay = scripted_relay(events(30, now - 10, 10), Script::SamePage).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()])
        .with_history_bound(10)
        .with_backoff(Duration::from_millis(20), Duration::from_secs(2));
    let mut sub = rt.clone().subscribe(filter()).await.expect("subscribe");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while rt.down_reasons().await.get(&relay.url) != Some(&RelayDownReason::ReplayStuck) {
        assert!(tokio::time::Instant::now() < deadline, "never marked stuck");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rt.health().await.get(&relay.url), Some(&RelayHealth::Down));
    let stuck_at = relay.reqs.lock().expect("log").len();
    // page one; page two does not move back, so one second is skipped;
    // the next page brings events past its `until`: the relay ignores it
    assert_eq!(stuck_at, 4, "{:?}", relay.reqs.lock().expect("log"));

    // backed off: nothing during most of the cap...
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        relay.reqs.lock().expect("log").len(),
        stuck_at,
        "hammered while backed off"
    );
    // ...and retried after it: the supervisor is alive
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while relay.reqs.lock().expect("log").len() == stuck_at {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the supervisor died"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        rt.cursors().await.get(&relay.url),
        None,
        "no EOSE, no cursor"
    );
    assert_eq!(drain(&mut sub).await.len(), 10, "exactly the bound, once");
}

/// C7: a session cut mid-replay (newest first) must not move the cursor,
/// or the resumed REQ starts past the part it never read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replay_cut_midway_resumes_without_a_gap() {
    let now = Timestamp::now().as_secs();
    // spans five days: wider than the 48 h resubscribe overlap
    let store = events(10, now - 10, 12 * 3600);
    let relay = scripted_relay(store.clone(), Script::CutAfter(3)).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()])
        .with_backoff(Duration::from_millis(20), Duration::from_millis(200));
    let mut sub = rt.clone().subscribe(filter()).await.expect("subscribe");
    let got = drain(&mut sub).await;
    let reqs = relay.reqs.lock().expect("log").clone();
    assert!(reqs.len() >= 2, "the cut session was resumed: {reqs:?}");
    assert_eq!(
        reqs[1].get("since"),
        None,
        "the cursor moved before EOSE: {reqs:?}"
    );
    for e in &store {
        assert!(got.contains(&e.id), "gap at {}", e.created_at.as_secs());
    }
    assert_eq!(rt.cursors().await.get(&relay.url), Some(&(now - 10)));
}

/// Findings R11: a replay of more pages than the fan-in channel holds parks
/// the relay task on a full channel before its EOSE. The readability gate
/// must not need a consumer; the end of the replay does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replay_larger_than_the_channel_is_readable_before_anyone_drains_it() {
    let now = Timestamp::now().as_secs();
    let store = events(300, now - 10, 1);
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()])
        .with_history_bound(50)
        .with_backoff(Duration::from_millis(20), Duration::from_millis(200));
    assert!(rt.channel_capacity() < store.len());
    let mut sub = rt.clone().subscribe(filter()).await.expect("subscribe");

    let st = sub.read_state(Duration::from_secs(5)).await;
    assert!(st.full(), "the relay answered, nothing drained yet: {st:?}");
    assert!(
        !sub.synced(Duration::from_secs(1)).await,
        "the end of a multi-page replay sits behind a full channel"
    );

    let got: std::collections::HashSet<_> = drain(&mut sub).await.into_iter().collect();
    assert!(store.iter().all(|e| got.contains(&e.id)), "{} of 300", got.len());
    assert!(sub.synced(Duration::from_secs(2)).await, "drained, the replay ends");
}

/// A connected relay that never answers keeps the gate shut, and the
/// first-answer wait returns on the one that does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_answer_opens_the_gate_a_silent_relay_does_not() {
    let now = Timestamp::now().as_secs();
    let answering = scripted_relay(events(5, now - 10, 1), Script::Honest).await;
    // accepts the REQ, then neither events nor EOSE
    let silent = scripted_relay(Vec::new(), Script::SamePage).await;
    let rt = RelayRuntime::new(dialer(), vec![answering.url.clone(), silent.url.clone()]);
    let mut sub = rt.subscribe(filter()).await.expect("subscribe");

    let began = tokio::time::Instant::now();
    let st = sub.first_read(Duration::from_secs(20)).await;
    assert_eq!((st.answered, st.connected), (1, 2));
    assert!(began.elapsed() < Duration::from_secs(5), "returned at the first answer");
    let st = sub.read_state(Duration::from_millis(500)).await;
    assert!(st.any() && !st.full(), "the silent relay never answered: {st:?}");
}

/// Review R7: a relay down at subscribe that comes up later is outside
/// the gate's denominator, but its answer still opens `first_read` - a
/// rejoiner whose only other relay never answers must not wait forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_comes_up_late_opens_the_first_read() {
    let now = Timestamp::now().as_secs();
    let silent = scripted_relay(Vec::new(), Script::SamePage).await;
    let late = scripted_relay(events(3, now - 10, 1), Script::Honest).await;
    let target = late.url.trim_start_matches("ws://").trim_end_matches('/').to_string();
    let proxy = common::proxy::Cuttable::run(target).await;
    proxy.cut().await;
    let rt = RelayRuntime::new(dialer(), vec![silent.url.clone(), format!("ws://127.0.0.1:{}", proxy.port)])
        .with_backoff(Duration::from_millis(50), Duration::from_millis(200));
    let mut sub = rt.subscribe(filter()).await.expect("the silent relay accepts the REQ");
    assert!(!sub.first_read(Duration::from_millis(500)).await.any(), "nothing answered yet");
    proxy.restore();
    let st = sub.first_read(Duration::from_secs(10)).await;
    assert!(st.any(), "the late relay answered: {st:?}");
    assert!(!st.full(), "the silent relay still has not: {st:?}");
}

/// The plan's scale: 12 000 stored events against the production bound
/// (MockRelay answers at most 500 per REQ, so this one is scripted).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twelve_thousand_events_page_through_the_production_bound() {
    let now = Timestamp::now().as_secs();
    let store = events(12_000, now - 10, 1);
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()])
        .with_history_bound(5_000)
        .with_backoff(Duration::from_millis(20), Duration::from_millis(200));
    let mut sub = rt.clone().subscribe(filter()).await.expect("subscribe");
    let got: std::collections::HashSet<_> = drain(&mut sub).await.into_iter().collect();
    assert_eq!(got.len(), 12_000);
    assert!(store.iter().all(|e| got.contains(&e.id)));
    let reqs = relay.reqs.lock().expect("log").clone();
    assert_eq!(reqs.len(), 4, "three pages, then the live tail: {reqs:?}");
    assert_eq!(reqs[3].get("until"), None, "the tail is live");
    // the tail keeps the 48 h overlap: back-dated wraps and resent
    // commits still arrive
    assert_eq!(
        reqs[3].get("since").and_then(|v| v.as_u64()),
        Some((now - 10).saturating_sub(48 * 3600))
    );
    assert_eq!(rt.health().await.get(&relay.url), Some(&RelayHealth::Up));
}

/// Read `sub` until `book` holds a walk for `url` whose `until` is not
/// `past`; that walk's `until`, and what was read.
async fn walk_until(
    sub: &mut molt_net::relay_runtime::Subscription,
    book: &WalkBook,
    url: &str,
    past: Option<u64>,
) -> (u64, Vec<nostr::EventId>) {
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(w) = book.snapshot().get(url).filter(|w| Some(w.until) != past) {
            return (w.until, got);
        }
        assert!(tokio::time::Instant::now() < deadline, "no new walk stored past {past:?}");
        if let Some(ev) = sub.recv(Duration::from_millis(20)).await {
            got.push(ev.id);
        }
    }
}

fn walking_runtime(url: &str, book: &WalkBook) -> RelayRuntime {
    RelayRuntime::new(dialer(), vec![url.to_string()])
        .with_history_bound(10)
        .with_channel_capacity(4)
        // the pause after a page: the resubscribe lands inside it
        .with_backoff(Duration::from_millis(600), Duration::from_secs(2))
        .with_walks(book.clone(), "k")
}

/// §23 keystone: a walk cut by a resubscribe, and once more by a restart
/// through the persisted transport state, resumes where it stood - every
/// page is asked for once, page 1 never again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuilt_subscription_resumes_the_page_walk() {
    let now = Timestamp::now().as_secs();
    let store = events(50, now - 10, 10);
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let book = WalkBook::new();
    let mut got = std::collections::HashSet::new();

    let mut sub = walking_runtime(&relay.url, &book).subscribe(filter()).await.expect("subscribe");
    let (u2, read) = walk_until(&mut sub, &book, &relay.url, None).await;
    got.extend(read);
    drop(sub);

    let mut sub = walking_runtime(&relay.url, &book).subscribe(filter()).await.expect("resubscribe");
    let (_, read) = walk_until(&mut sub, &book, &relay.url, Some(u2)).await;
    got.extend(read);
    drop(sub);

    let persisted = molt_core::TransportState { relay_walks: book.snapshot(), ..Default::default() };
    let json = serde_json::to_string(&persisted).expect("encode");
    let reopened: molt_core::TransportState = serde_json::from_str(&json).expect("decode");
    let book = WalkBook::new();
    book.seed(reopened.relay_walks);
    let mut sub = walking_runtime(&relay.url, &book).subscribe(filter()).await.expect("after restart");
    got.extend(drain(&mut sub).await);
    assert!(sub.synced(Duration::from_secs(2)).await, "the walk finished");

    assert!(store.iter().all(|e| got.contains(&e.id)), "{} of 50", got.len());
    let reqs = relay.reqs.lock().expect("log").clone();
    let page_one = reqs.iter().filter(|f| f.get("until").is_none() && f.get("since").is_none()).count();
    assert_eq!(page_one, 1, "page 1 asked again: {reqs:?}");
    let untils: Vec<u64> = reqs.iter().filter_map(|f| f.get("until").and_then(|v| v.as_u64())).collect();
    assert!(untils.windows(2).all(|w| w[1] < w[0]), "a page asked twice: {untils:?}");
    assert_eq!(untils.first(), Some(&u2));
    assert!(book.snapshot().is_empty(), "a finished walk is dropped");
}

/// §23: pages read off the relay but still unread in the channel are not
/// walked past. A rebuild drops them; the next subscription reads them
/// again, even where they lie beyond the tail's 48 h reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_left_unread_in_the_channel_is_read_again_after_a_rebuild() {
    let now = Timestamp::now().as_secs();
    let store = events(40, now - 10, 6 * 3600);
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let book = WalkBook::new();
    let runtime = |book: &WalkBook| {
        RelayRuntime::new(dialer(), vec![relay.url.clone()])
            .with_history_bound(10)
            .with_backoff(Duration::from_millis(20), Duration::from_secs(2))
            .with_walks(book.clone(), "k")
    };
    let sub = runtime(&book).subscribe(filter()).await.expect("subscribe");
    // nothing consumed: the supervisor reads pages into the channel
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while relay.reqs.lock().expect("log").len() < 3 {
        assert!(tokio::time::Instant::now() < deadline, "the walk never paged");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(sub);
    assert!(book.snapshot().is_empty(), "an unconsumed page moved the walk: {:?}", book.snapshot());

    let mut sub = runtime(&book).subscribe(filter()).await.expect("rebuild");
    let got = drain(&mut sub).await;
    let missing: Vec<u64> = store.iter().filter(|e| !got.contains(&e.id)).map(|e| e.created_at.as_secs()).collect();
    assert!(missing.is_empty(), "skipped {} of 40: {missing:?}", missing.len());
}

/// §23: the walk stands at the last page the consumer took, not at the
/// one the supervisor read: a rebuild with part of a page unread re-reads
/// that page and no page before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuild_resumes_at_the_last_consumed_page() {
    let now = Timestamp::now().as_secs();
    let store = events(40, now - 10, 6 * 3600);
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let book = WalkBook::new();
    let runtime = |book: &WalkBook| {
        RelayRuntime::new(dialer(), vec![relay.url.clone()])
            .with_history_bound(10)
            .with_backoff(Duration::from_millis(20), Duration::from_secs(2))
            .with_walks(book.clone(), "k")
    };
    let mut sub = runtime(&book).subscribe(filter()).await.expect("subscribe");
    let mut got = Vec::new();
    // page 1 and three events of page 2
    for _ in 0..13 {
        got.push(sub.recv(Duration::from_secs(5)).await.expect("an event").id);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while relay.reqs.lock().expect("log").len() < 3 {
        assert!(tokio::time::Instant::now() < deadline, "the walk never paged");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(sub);
    let page_two = book.snapshot().get(&relay.url).map(|w| w.until).expect("page 1 was consumed");
    let reqs = relay.reqs.lock().expect("log").clone();
    assert_eq!(reqs[1].get("until").and_then(|v| v.as_u64()), Some(page_two), "{reqs:?}");

    let mut sub = runtime(&book).subscribe(filter()).await.expect("rebuild");
    got.extend(drain(&mut sub).await);
    let missing: Vec<u64> = store.iter().filter(|e| !got.contains(&e.id)).map(|e| e.created_at.as_secs()).collect();
    assert!(missing.is_empty(), "skipped {} of 40: {missing:?}", missing.len());
    let resumed = relay.reqs.lock().expect("log")[reqs.len()].clone();
    assert_eq!(resumed.get("until").and_then(|v| v.as_u64()), Some(page_two), "{resumed:?}");
}

/// relay_pool §5.4: a lone relay between two replay pages is not "no
/// relay up" - the subscription does not read deaf at every page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_relay_between_replay_pages_does_not_read_deaf() {
    let now = Timestamp::now().as_secs();
    let relay = scripted_relay(events(30, now - 10, 10), Script::Honest).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()])
        .with_history_bound(10)
        .with_backoff(Duration::from_millis(1500), Duration::from_secs(3));
    let sub = rt.clone().subscribe(filter()).await.expect("subscribe");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while rt.down_reasons().await.get(&relay.url) != Some(&RelayDownReason::ReplayBound) {
        assert!(tokio::time::Instant::now() < deadline, "never paged");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rt.health().await.get(&relay.url), Some(&RelayHealth::Down));
    assert_eq!(sub.deaf().await, None, "deaf between two pages");
}

/// A stored walk under another key, another cursor, or for a relay no
/// longer in the pool is discarded: the replay starts at page 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mismatching_stored_walk_is_discarded() {
    let now = Timestamp::now().as_secs();
    let store = events(5, now - 10, 10);
    let walk = |key: &str, since: Option<u64>| molt_core::RelayWalk {
        key: key.to_string(),
        since,
        until: now - 30,
        newest: Some(now - 10),
    };
    for stale in [walk("other", None), walk("k", Some(now - 100))] {
        let relay = scripted_relay(store.clone(), Script::Honest).await;
        let book = WalkBook::new();
        let mut seeded = std::collections::BTreeMap::new();
        seeded.insert(relay.url.clone(), stale.clone());
        seeded.insert("ws://withdrawn.example".to_string(), walk("k", None));
        book.seed(seeded);
        let mut sub = walking_runtime(&relay.url, &book).subscribe(filter()).await.expect("subscribe");
        let got = drain(&mut sub).await;
        assert_eq!(got.len(), 5, "{stale:?}");
        let reqs = relay.reqs.lock().expect("log").clone();
        assert_eq!(reqs[0].get("until"), None, "resumed a misfit {stale:?}: {reqs:?}");
        assert!(book.snapshot().is_empty(), "kept a misfit {stale:?}: {:?}", book.snapshot());
    }
}

/// Only what the REQ asked for reaches the consumer: another kind or a
/// foreign `h` is dropped, whatever the relay sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_outside_the_filter_are_not_queued() {
    let now = Timestamp::now().as_secs();
    let event = |kind: u16, tag: &str, at: u64| {
        EventBuilder::new(Kind::Custom(kind), "x")
            .tag(Tag::parse(["h", tag]).expect("h tag"))
            .custom_created_at(Timestamp::from_secs(at))
            .sign_with_keys(&Keys::generate())
            .expect("sign")
    };
    let asked = [event(445, H, now - 30), event(445, H, now - 10)];
    let mut store = asked.to_vec();
    store.extend([event(447, H, now - 20), event(445, "00", now - 15), event(1, "00", now - 5)]);
    let relay = scripted_relay(store, Script::Honest).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()]);
    let mut sub = rt.subscribe(filter()).await.expect("subscribe");
    assert_eq!(drain(&mut sub).await, [asked[1].id, asked[0].id]);
}

/// The queue is bounded in bytes too: past the budget the reader waits for
/// the consumer, and nothing is lost by waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replay_past_the_byte_budget_waits_for_the_consumer() {
    let now = Timestamp::now().as_secs();
    let store: Vec<_> = (0..40)
        .map(|i| {
            EventBuilder::new(Kind::Custom(445), "x".repeat(10_000))
                .tag(Tag::parse(["h", H]).expect("h tag"))
                .custom_created_at(Timestamp::from_secs(now - 10 - i))
                .sign_with_keys(&Keys::generate())
                .expect("sign")
        })
        .collect();
    let relay = scripted_relay(store.clone(), Script::Honest).await;
    let rt = RelayRuntime::new(dialer(), vec![relay.url.clone()]).with_fan_in_bytes(100_000);
    let mut sub = rt.subscribe(filter()).await.expect("subscribe");
    assert!(sub.read_state(Duration::from_secs(5)).await.full(), "readable before anyone drains");
    assert!(!sub.synced(Duration::from_secs(1)).await, "the rest waits behind the budget");
    let got = drain(&mut sub).await;
    assert_eq!(got, store.iter().map(|e| e.id).collect::<Vec<_>>());
    assert!(sub.synced(Duration::from_secs(2)).await, "drained, the replay ends");
    // one event above the whole budget still passes alone
    let tight = RelayRuntime::new(dialer(), vec![relay.url.clone()]).with_fan_in_bytes(1_000);
    let mut sub = tight.subscribe(filter()).await.expect("subscribe");
    assert_eq!(drain(&mut sub).await.len(), 40);
}
