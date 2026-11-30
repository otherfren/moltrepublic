// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **Fresh frames first** (`delivery_guarantee.md` §18): a sender re-offers
//! a long tail to a seat that missed it; a chat it records meanwhile reaches
//! the healthy seat without waiting for the tail, and the lagging seat ends
//! complete. The process-wide seams make this file hold only this test.

mod common;

use common::{found_seats, read_chat, relay};
use std::time::{Duration, Instant};

use molt_core::Command;

async fn bodies(w: &molt_engine::WalletHandle) -> Vec<String> {
    read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

async fn chat(w: &molt_engine::WalletHandle, body: &str) {
    w.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
}

async fn until(w: &molt_engine::WalletHandle, what: &str, secs: u64, done: impl Fn(&[String]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done(&bodies(w).await) {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_recorded_during_a_long_re_offer_reaches_a_healthy_seat_at_once() {
    const TAIL: usize = 120;
    // one round 3 s after the tail is owed, the next far off
    molt_net::group_runtime::__set_resend_backoff(Duration::from_secs(3), Duration::from_secs(600));
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = found_seats(tmp.path(), &url, &["petra", "walter", "zoe"], 2).await;
    let (a, lagging, healthy) = (&seats[0], &seats[1], &seats[2]);
    chat(a, "warm").await;
    for w in [lagging, healthy] {
        until(w, "warm never arrived", 30, |b| b.iter().any(|s| s == "warm")).await;
    }

    // the lagging seat misses a tail the healthy one holds
    lagging.__cut_off(&["petra"]);
    for i in 0..TAIL {
        chat(a, &format!("t{i}")).await;
    }
    until(healthy, "the tail never reached the healthy seat", 60, |b| b.iter().filter(|s| s.starts_with('t')).count() == TAIL)
        .await;
    // every publish now takes 50 ms: the re-offer walks the tail for ~6 s
    molt_net::group_runtime::__set_outbox_delay("petra", 50);
    let asked = molt_net::group_runtime::__gap_asked();
    lagging.__cut_off(&[]);
    let published = molt_net::group_runtime::__outbox_published("petra");
    let deadline = Instant::now() + Duration::from_secs(60);
    while molt_net::group_runtime::__outbox_published("petra") < published + 10 {
        assert!(Instant::now() < deadline, "the re-offer never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sent = Instant::now();
    chat(a, "fresh").await;
    until(healthy, "fresh never reached the healthy seat", 120, |b| b.iter().any(|s| s == "fresh")).await;
    let fresh_after = sent.elapsed();
    let reoffered = molt_net::group_runtime::__outbox_published("petra") - published;

    molt_net::group_runtime::__set_outbox_delay("petra", 0);
    until(lagging, "the lagging seat never completed", 300, |b| {
        b.iter().any(|s| s == "fresh") && (0..TAIL).all(|i| b.contains(&format!("t{i}")))
    })
    .await;
    let asks = molt_net::group_runtime::__gap_asked() - asked;
    eprintln!("fresh_after_ms={} publishes_until_fresh={reoffered} tail={TAIL} gap_asks={asks}", fresh_after.as_millis());
    // one publish in flight plus the fresh frame itself, at 50 ms each
    assert!(fresh_after < Duration::from_secs(2), "the fresh chat waited {fresh_after:?} behind the tail");
    // the most the tail-first pass drew here (measured 0..4 over runs)
    assert!(asks <= 4, "the lagging seat asked {asks} times");

    for w in &seats {
        w.execute(Command::CloseWorkspace).await.expect("close");
    }
}
