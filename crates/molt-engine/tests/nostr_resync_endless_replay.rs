// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **A history re-fetch under a replay that never ends**
//! (`delivery_guarantee.md` §10, field 2026-12-04): the resyncing seat's
//! stored replay never finishes, so it reads `replaying` throughout. The
//! named wants may wait for a replay only up to the order bound; the walk
//! must still reach the busy sender's position. A process-wide seam, so
//! this file holds only this test.

mod common;

use common::{found_pair, read_chat, status};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resync_walks_while_the_replay_never_ends() {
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
    while !bodies(&b).await.contains(&last) {
        assert!(Instant::now() < deadline, "the history never arrived");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;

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
    molt_net::group_runtime::__set_endless_replay("walter", true);
    tokio::time::sleep(Duration::from_secs(2)).await;
    b.execute(Command::ResyncSeat { member: "petra".to_string(), give_up: false }).await.expect("resync");
    let resynced = Instant::now();
    tokio::time::sleep(Duration::from_secs(3)).await;
    say(&a, "after").await;
    loop {
        let row = status(&b).await.inbound_held.into_iter().find(|r| r.member == "petra");
        if row.is_none() && bodies(&b).await.iter().any(|m| m == "after") {
            break;
        }
        assert!(
            resynced.elapsed() < Duration::from_secs(600),
            "the resync still holds the sender after {:?}: {row:?}",
            resynced.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("resync_done_after={:?} named_asks={}", resynced.elapsed(), molt_net::group_runtime::__gap_named_asked());
    molt_net::group_runtime::__set_endless_replay("walter", false);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    busy.await.expect("the sender");
    a.execute(Command::CloseWorkspace).await.expect("close a");
    b.execute(Command::CloseWorkspace).await.expect("close b");
}
