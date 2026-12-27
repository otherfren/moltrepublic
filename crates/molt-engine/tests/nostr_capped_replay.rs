// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! A relay answers one REQ with 500 events at most, and the only seat that
//! could send the rest again is away: the reopened seat reads the whole
//! backlog from the relay (`delivery_guarantee.md` §23).

mod common;

use common::{adopt_relay, engine, found_pair, read_chat, read_session};
use std::time::{Duration, Instant};

use molt_core::Command;
use molt_engine::WalletHandle;
use nostr_relay_builder::prelude::*;
use nostr_relay_builder::{LocalRelay, RelayBuilder};

const MISSED: usize = 1_300;
const PAGE: usize = 500;

async fn say(w: &WalletHandle, body: &str) {
    w.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
}

async fn short(w: &WalletHandle, want: &[String]) -> usize {
    let have: std::collections::HashSet<String> =
        read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect();
    want.iter().filter(|m| !have.contains(*m)).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backlog_over_the_relays_page_lands_whole_with_the_sender_away() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let db = std::sync::Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let relay = LocalRelay::new(RelayBuilder::default().database(db.clone()).default_filter_limit(PAGE).rate_limit(
        nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
    ));
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(tmp.path(), &[&url], "Capped").await;
    // a sender never heard before starts its window at whatever comes first
    let warm = ["warm".to_string()];
    say(&a, &warm[0]).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while short(&b, &warm).await > 0 {
        assert!(Instant::now() < deadline, "warm never arrived");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let ws = read_session(&b).await.active_workspace.clone();
    b.execute(Command::CloseWorkspace).await.expect("close b");
    drop(b);

    let want: Vec<String> = (0..MISSED).map(|i| format!("m{i}")).collect();
    for (i, body) in want.iter().enumerate() {
        // no second may hold more than a page
        if i % 50 == 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        say(&a, body).await;
    }
    let frames = || async {
        db.query(Filter::new().kind(Kind::Custom(molt_net::kinds::KIND_GROUP))).await.expect("query").len()
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last = (0, Instant::now());
    while last.0 < MISSED || last.1.elapsed() < Duration::from_secs(3) {
        assert!(Instant::now() < deadline, "never published: {} frames", last.0);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let n = frames().await;
        if n != last.0 {
            last = (n, Instant::now());
        }
    }
    a.execute(Command::CloseWorkspace).await.expect("the sender goes");
    let mut per_second = std::collections::HashMap::<u64, usize>::new();
    for e in db.query(Filter::new().kind(Kind::Custom(molt_net::kinds::KIND_GROUP))).await.expect("query") {
        *per_second.entry(e.created_at.as_secs()).or_default() += 1;
    }
    assert!(per_second.values().all(|n| *n < PAGE), "the fixture's own density: {per_second:?}");

    let b = engine(&tmp.path().join("member"));
    adopt_relay(&b, &url).await;
    b.execute(Command::OpenWorkspace { id: ws }).await.expect("reopen");
    let reopened = Instant::now();
    loop {
        let left = short(&b, &want).await;
        if left == 0 {
            break;
        }
        assert!(reopened.elapsed() < Duration::from_secs(60), "{left} of {MISSED} short");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("whole_after={:?}", reopened.elapsed());
    b.execute(Command::CloseWorkspace).await.expect("close b");
}
