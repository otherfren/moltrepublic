// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **The reopen tail** (gap 10, `delivery_guarantee.md` §15): a seat
//! hard-killed in a burst reopens; the burst's last frame was spent on its
//! ratchet but never accepted, so nothing above shows a gap. The sender's
//! report to the reopen's catch-up request is chained on its last own
//! envelope, and the open gaps of the burst are listed: each exposes the
//! tail and the seat asks for it. The sender's resend round is pinned at
//! 600 s process-wide and its beacon held.
//!
//! The seat reads chat through the burst, and every read sends receipts:
//! its own sends race ahead of its last ratchet persist, so the reopen
//! must not reuse their generations (§16) or every ask is dropped.

mod common;

use common::{adopt_relay, engine, found_pair, hard_kill, read_chat, read_session};
use std::time::{Duration, Instant};

use molt_core::Command;
use molt_engine::WalletHandle;
use nostr_relay_builder::prelude::*;
use nostr_relay_builder::{LocalRelay, RelayBuilder};

const BURST: usize = 2_000;
/// Accepted and saved before the kill: what is accepted but not saved comes
/// back by gap asks only, 64 per 10 s, and is not this test's subject.
/// Not covered here: a kill while the saved window is far behind.
const SAVED: u64 = 900;

/// The pinned first resend round; the tail must land well before it.
const ROUND: Duration = Duration::from_secs(600);

async fn store_relay() -> (LocalRelay, String) {
    let db = std::sync::Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let relay = LocalRelay::new(RelayBuilder::default().database(db).default_filter_limit(100_000).rate_limit(
        nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
    ));
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    (relay, url)
}

async fn say(w: &WalletHandle, body: &str) {
    w.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
}

async fn bodies(w: &WalletHandle) -> Vec<String> {
    read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seat_killed_in_a_burst_reopens_and_holds_it_all_without_a_resync() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    molt_net::group_runtime::__set_resend_backoff(ROUND, ROUND);
    let (_relay, url) = store_relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(tmp.path(), &[&url], "Tail").await;
    // its beacon, an own envelope above the lost one, would expose it
    a.__hold_beacon(true);
    say(&a, "warm").await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !bodies(&b).await.iter().any(|m| m == "warm") {
        assert!(Instant::now() < deadline, "warm never arrived");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await; // b's sheet lands

    let ws_a = read_session(&a).await.active_workspace.clone();
    let dir_a = molt_storage::find_workspace_dir(&tmp.path().join("founder"), &ws_a).expect("a's dir");
    let floor = || molt_storage::peek_transport_state(&dir_a).unwrap_or_default().outbound.get("walter").map_or(0, |c| c.acked_floor);
    let floor0 = floor();
    let want: Vec<String> = (0..BURST).map(|i| format!("t{i}")).collect();
    let sender = a.clone();
    // the second half waits for the kill, so its last frame cannot have
    // been accepted before
    let (killed, wait) = tokio::sync::oneshot::channel::<()>();
    let burst = {
        let want = want.clone();
        tokio::spawn(async move {
            let mut wait = Some(wait);
            for (i, body) in want.iter().enumerate() {
                if i == BURST / 2 {
                    wait.take().expect("once").await.expect("killed");
                }
                say(&sender, body).await;
            }
        })
    };
    let ws = read_session(&b).await.active_workspace.clone();
    let root_b = tmp.path().join("member");
    let dir_b = molt_storage::find_workspace_dir(&root_b, &ws).expect("b's dir");
    let saved = || molt_storage::peek_transport_state(&dir_b).unwrap_or_default().accepted.get("petra").map_or(0, |w| w.high);
    // killed with most of the first half saved, reading (and so receipting)
    // all the while
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let _ = bodies(&b).await;
        let f = floor();
        if f > floor0 && saved() >= SAVED {
            break;
        }
        assert!(Instant::now() < deadline, "the burst never reached the seat: floor {f}, saved {}", saved());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    hard_kill(b, &root_b, &ws).await;
    killed.send(()).expect("the burst waits");
    burst.await.expect("the burst");

    let b = engine(&root_b);
    adopt_relay(&b, &url).await;
    // the burst's last frame is spent on the ratchet and never accepted:
    // nothing above it shows a gap
    b.__drop_inbound_chat(&want[BURST - 1]);
    let reopened = Instant::now();
    b.execute(Command::OpenWorkspace { id: ws }).await.expect("reopen");

    // far below the pinned round, and below what asking for a burst takes
    let within = Duration::from_secs(60);
    loop {
        let have = bodies(&b).await;
        let missing: Vec<&String> = want.iter().filter(|m| !have.contains(m)).collect();
        if missing.is_empty() {
            for m in &want {
                assert_eq!(have.iter().filter(|h| *h == m).count(), 1, "{m} applied once");
            }
            break;
        }
        assert!(
            reopened.elapsed() < within,
            "{} short after {:?}, first {:?}",
            missing.len(),
            reopened.elapsed(),
            missing.first()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(b.__dropped_inbound(), 1, "the lost tail frame was real");
    let rounds = molt_storage::peek_transport_state(&dir_a).unwrap_or_default().group.map_or(0, |g| g.resend_rounds);
    assert_eq!(rounds, 0, "no resend round brought it");
    eprintln!("tail_after={:?}", reopened.elapsed());

    a.execute(Command::CloseWorkspace).await.expect("close a");
    b.execute(Command::CloseWorkspace).await.expect("close b");
}
