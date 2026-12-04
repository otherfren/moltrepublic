// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **A resync of a seat that keeps sending** (`delivery_guarantee.md` §11,
//! field 2026-12-04): the operator resyncs a healthy, busy sender. The
//! history re-fetch must walk to the sender's position while its live
//! frames keep arriving; the sender's own resend round is pinned out of
//! reach, so only listings and named wants can bring it.

mod common;

use common::{adopt_relay, engine, found_pair, read_chat, read_session, status};
use std::time::{Duration, Instant};

use molt_core::Command;
use molt_engine::WalletHandle;

const HISTORY: usize = 300;
const ROUND: Duration = Duration::from_secs(3_600);

async fn say(w: &WalletHandle, body: &str) {
    w.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
}

async fn bodies(w: &WalletHandle) -> Vec<String> {
    read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

async fn held(w: &WalletHandle, member: &str) -> Option<molt_core::InboundHeld> {
    status(w).await.inbound_held.into_iter().find(|r| r.member == member)
}

async fn resync_then_hear(reopen: bool) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    molt_net::group_runtime::__set_resend_backoff(ROUND, ROUND);
    let (_relay, url) = common::relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(tmp.path(), &[&url], "Busy").await;
    for i in 0..HISTORY {
        say(&a, &format!("h{i}")).await;
    }
    let last = format!("h{}", HISTORY - 1);
    let deadline = Instant::now() + Duration::from_secs(120);
    while !bodies(&b).await.iter().any(|m| *m == last) {
        assert!(Instant::now() < deadline, "the history never arrived");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await; // b's sheet lands

    // the sender never goes quiet
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let busy = {
        let (sender, stop) = (a.clone(), stop.clone());
        tokio::spawn(async move {
            let mut i = 0u64;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                say(&sender, &format!("live{i}")).await;
                i += 1;
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        })
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    b.execute(Command::ResyncSeat { member: "petra".to_string(), give_up: false }).await.expect("resync");
    let b = if reopen {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let ws = read_session(&b).await.active_workspace.clone();
        b.execute(Command::CloseWorkspace).await.expect("close");
        drop(b);
        let b = engine(&tmp.path().join("member"));
        adopt_relay(&b, &url).await;
        b.execute(Command::OpenWorkspace { id: ws }).await.expect("reopen");
        b
    } else {
        b
    };
    let resynced = Instant::now();
    tokio::time::sleep(Duration::from_secs(3)).await;
    say(&a, "after").await;
    loop {
        let row = held(&b, "petra").await;
        if row.is_none() && bodies(&b).await.iter().any(|m| m == "after") {
            break;
        }
        assert!(
            resynced.elapsed() < Duration::from_secs(240),
            "the resync still holds the sender after {:?}: {row:?}",
            resynced.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("resync_done_after={:?} named_asks={}", resynced.elapsed(), molt_net::group_runtime::__gap_named_asked());
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    busy.await.expect("the sender");
    a.execute(Command::CloseWorkspace).await.expect("close a");
    b.execute(Command::CloseWorkspace).await.expect("close b");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resync_of_a_busy_seat_hears_it_again() {
    resync_then_hear(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resync_of_a_busy_seat_survives_a_reopen() {
    resync_then_hear(true).await;
}
