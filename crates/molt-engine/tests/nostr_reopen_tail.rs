// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **The reopen tail** (gap 10, `delivery_guarantee.md` §15): a seat
//! hard-killed in a burst reopens; the burst's last frame was spent on its
//! ratchet but never accepted, so nothing above shows a gap. The sender's
//! sheet carries its own log end and the seat asks for the tail. The
//! sender's resend round is pinned at 600 s process-wide and its first
//! chain beacon is due 300 s after its open, so only the ask can bring the
//! tail inside this test.
//!
//! The seat sends no read receipts: a chat read receipts what it returns,
//! and a receipt flood before the kill regresses the seat's sender ratchet
//! so far that its asks are dropped as spent generations for minutes after
//! the reopen (a separate residual, `docs/01_rejoin_v016.md`).

mod common;

use common::{adopt_relay, engine, found_pair, hard_kill, read_chat, read_session};
use std::time::{Duration, Instant};

use molt_core::Command;
use molt_engine::WalletHandle;
use nostr_relay_builder::prelude::*;
use nostr_relay_builder::{LocalRelay, RelayBuilder};

const BURST: usize = 2_000;
const QUARTER: u64 = 500;

/// The pinned first resend round; the tail must land well before it.
const ROUND: Duration = Duration::from_secs(600);

/// The sender's first chain beacon after its open (`CHAIN_BEACON_SECS`):
/// an own envelope above the lost one would expose it without the end.
const BEACON: Duration = Duration::from_secs(300);

async fn store_relay() -> (LocalRelay, String) {
    let db = std::sync::Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let relay = LocalRelay::new(RelayBuilder::default().database(db).rate_limit(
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
    let opened = Instant::now();
    let (a, b) = found_pair(tmp.path(), &[&url], "Tail").await;
    b.execute(Command::SetReadReceipts { enabled: false }).await.expect("receipts off");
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
    let burst = {
        let want = want.clone();
        tokio::spawn(async move {
            for body in &want {
                say(&sender, body).await;
            }
        })
    };
    // killed once the seat acked a quarter of the burst (no chat read: it
    // would receipt)
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let f = floor();
        if f >= floor0 + QUARTER {
            break;
        }
        assert!(Instant::now() < deadline, "the burst never reached the seat: floor {f}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ws = read_session(&b).await.active_workspace.clone();
    let root_b = tmp.path().join("member");
    hard_kill(b, &root_b, &ws).await;
    burst.await.expect("the burst");

    let b = engine(&root_b);
    b.execute(Command::SetReadReceipts { enabled: false }).await.expect("receipts off");
    adopt_relay(&b, &url).await;
    // the burst's last frame is spent on the ratchet and never accepted:
    // nothing above it shows a gap
    b.__drop_inbound_chat(&want[BURST - 1]);
    let reopened = Instant::now();
    b.execute(Command::OpenWorkspace { id: ws }).await.expect("reopen");

    // before the sender's first beacon and its pinned round
    let within = BEACON.saturating_sub(opened.elapsed()).min(ROUND);
    assert!(within >= Duration::from_secs(120), "the setup ate the beacon margin: {within:?}");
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
