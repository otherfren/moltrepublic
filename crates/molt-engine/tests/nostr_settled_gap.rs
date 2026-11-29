// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **A gap settled at the order bound with the open probe off**
//! (`delivery_guarantee.md` §13): a slow sender cannot serve every named
//! seq inside the 60 s bound, so some are settled for order and never
//! named again. The frontier never passes them, so the sender's acked
//! floor stays below them and its resend round brings them. The
//! process-wide seams make this file hold only this test.

mod common;

use common::{found_pair, read_chat, CapturedLog};
use std::sync::Arc;
use std::time::{Duration, Instant};

use molt_core::Command;

fn fallbacks(log: &CapturedLog) -> usize {
    log.count(&["inbound_gap_skipped", "via=\"fallback\""])
}

async fn bodies(w: &molt_engine::WalletHandle) -> Vec<String> {
    read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seq_settled_at_the_order_bound_is_still_delivered_with_the_probe_off() {
    let log = CapturedLog::install("warn");
    // only gap answers for the first 90 s, past the 60 s order bound
    molt_net::group_runtime::__set_resend_backoff(Duration::from_secs(90), Duration::from_secs(90));
    let db = Arc::new(nostr_relay_builder::prelude::MemoryDatabase::with_opts(
        nostr_relay_builder::prelude::MemoryDatabaseOptions { events: true, max_events: None },
    ));
    let relay = nostr_relay_builder::LocalRelay::new(nostr_relay_builder::RelayBuilder::default().database(db).rate_limit(
        nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
    ));
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(tmp.path(), &[&url], "Gap").await;
    a.execute(Command::Chat { body: "warm".to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !bodies(&b).await.iter().any(|s| s == "warm") {
        assert!(Instant::now() < deadline, "warm never arrived");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // a slow sender: about ten named seqs per 10 s, a hundred missing
    const SPAN: usize = 200;
    molt_net::group_runtime::__set_gap_delays(Duration::ZERO, Duration::from_secs(1));
    b.__drop_inbound_every(2);
    let sent = Instant::now();
    for i in 0..SPAN {
        a.execute(Command::Chat { body: format!("t{i}"), quote: None, channel: molt_core::ChannelRef::Group })
            .await
            .expect("chat");
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while b.__dropped_inbound() < 90 {
        assert!(Instant::now() < deadline, "the drops never came: {}", b.__dropped_inbound());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    b.__drop_inbound_every(0);

    let want: Vec<String> = (0..SPAN).map(|i| format!("t{i}")).collect();
    let deadline = Instant::now() + Duration::from_secs(400);
    loop {
        let have = bodies(&b).await;
        let missing = want.iter().filter(|w| !have.contains(w)).count();
        if missing == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "{missing} chats never arrived, fallbacks={}", fallbacks(&log));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let skipped = fallbacks(&log);
    let took = sent.elapsed();
    eprintln!("tail_after={took:?} fallbacks={skipped}");
    assert!(skipped > 0, "the order bound settled no named seq: the scenario did not happen");
    // nothing names a settled seq again: only the 90 s round brings it
    assert!(took >= Duration::from_secs(90), "a settled seq came before the round: {took:?}");

    a.execute(Command::CloseWorkspace).await.expect("close a");
    b.execute(Command::CloseWorkspace).await.expect("close b");
}
