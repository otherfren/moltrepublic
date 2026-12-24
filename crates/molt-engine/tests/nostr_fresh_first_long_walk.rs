// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **Fresh frames first on a long walk** (`delivery_guarantee.md` §18): a
//! re-offer of a 1,500-chat tail at 50 ms per publish (a walk past the 10 s
//! re-ask and the 60 s order bound) to a seat that missed it, a chat every
//! 2 s meanwhile. The same run with the tail-first order
//! (`__set_fresh_run_max(Some(0))`) is the baseline: the lagging seat must
//! not draw materially more gap traffic or out-of-order releases. The
//! process-wide seams make this file hold only this test.

mod common;

use common::{found_pair, read_chat, read_session, relay, CapturedLog};
use std::time::{Duration, Instant};

use molt_core::Command;

const TAIL: usize = 1_500;
const PUBLISH_MS: u64 = 50;

async fn bodies(w: &molt_engine::WalletHandle) -> Vec<String> {
    read_chat(w).await.iter().filter_map(|r| r.get("body").and_then(|v| v.as_str()).map(str::to_string)).collect()
}

async fn chat(w: &molt_engine::WalletHandle, body: &str) {
    w.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::Group })
        .await
        .expect("chat");
}

#[derive(Debug)]
struct Walk {
    republished: u64,
    named_asks: u64,
    fallbacks: usize,
    out_of_order: usize,
    missing: Vec<String>,
    fresh: usize,
    secs: u64,
}

async fn walk(fresh_run: Option<usize>, unbounded: bool, log: &CapturedLog) -> Walk {
    molt_net::group_runtime::__set_fresh_run_max(fresh_run);
    molt_net::group_runtime::__set_fresh_ahead_off(unbounded);
    molt_net::group_runtime::__set_resend_backoff(Duration::from_secs(600), Duration::from_secs(600));
    molt_net::group_runtime::__set_outbox_delay("petra", 0);
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(tmp.path(), &[&url], "Walk").await;
    chat(&a, "warm").await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !bodies(&b).await.iter().any(|s| s == "warm") {
        assert!(Instant::now() < deadline, "warm never arrived");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // walter misses the tail
    b.__cut_off(&["petra"]);
    let published = molt_net::group_runtime::__outbox_published("petra");
    for i in 0..TAIL {
        chat(&a, &format!("t{i}")).await;
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    while molt_net::group_runtime::__outbox_published("petra") < published + u64::try_from(TAIL).expect("small") {
        assert!(Instant::now() < deadline, "the tail was never published");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // a reopened sender runs its first round 3 s in, walking the tail slowly
    let id = read_session(&a).await.active_workspace.clone();
    a.execute(Command::CloseWorkspace).await.expect("close");
    b.__cut_off(&[]);
    molt_net::group_runtime::__set_resend_backoff(Duration::from_secs(3), Duration::from_secs(600));
    molt_net::group_runtime::__set_outbox_delay("petra", PUBLISH_MS);
    let (republished, named, fallbacks) = (
        molt_net::group_runtime::__gap_republished(),
        molt_net::group_runtime::__gap_named_asked(),
        log.count(&["inbound_gap_skipped", "via=\"fallback\""]),
    );
    a.execute(Command::OpenWorkspace { id }).await.expect("reopen");
    let started = Instant::now();
    let walk_for = Duration::from_millis(PUBLISH_MS * u64::try_from(TAIL).expect("small"));
    let mut fresh = 0;
    while started.elapsed() < walk_for {
        tokio::time::sleep(Duration::from_secs(2)).await;
        chat(&a, &format!("f{fresh}")).await;
        fresh += 1;
    }
    let want: Vec<String> = (0..TAIL).map(|i| format!("t{i}")).chain((0..fresh).map(|i| format!("f{i}"))).collect();
    let deadline = Instant::now() + Duration::from_secs(300);
    let (have, missing) = loop {
        let have = bodies(&b).await;
        let missing: Vec<String> = want.iter().filter(|w| !have.contains(w)).cloned().collect();
        if missing.is_empty() || Instant::now() > deadline {
            break (have, missing);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let last_tail = have.iter().rposition(|s| s.starts_with('t')).unwrap_or(0);
    let out_of_order = have[..last_tail].iter().filter(|s| s.starts_with('f')).count();
    let result = Walk {
        republished: molt_net::group_runtime::__gap_republished() - republished,
        named_asks: molt_net::group_runtime::__gap_named_asked() - named,
        fallbacks: log.count(&["inbound_gap_skipped", "via=\"fallback\""]) - fallbacks,
        out_of_order,
        missing,
        fresh,
        secs: started.elapsed().as_secs(),
    };
    eprintln!("walk fresh_run={fresh_run:?} unbounded={unbounded} {result:?} status_b={:?}", common::status(&b).await.inbound_held);
    molt_net::group_runtime::__set_outbox_delay("petra", 0);
    a.execute(Command::CloseWorkspace).await.expect("close a");
    b.execute(Command::CloseWorkspace).await.expect("close b");
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_walk_draws_no_more_from_a_lagging_seat_than_the_tail_first_order() {
    let log = CapturedLog::install("info");
    let before = walk(Some(0), false, &log).await;
    let after = walk(None, false, &log).await;
    // the receiver alone (§20): fresh frames as far ahead as they come;
    // before the receiver fix this seat lost 15 chats
    let unbounded = walk(None, true, &log).await;
    molt_net::group_runtime::__set_fresh_ahead_off(false);
    eprintln!("unbounded={unbounded:?}");
    assert!(unbounded.missing.is_empty(), "{unbounded:?}");
    eprintln!("tail_first={before:?}");
    eprintln!("fresh_first={after:?}");
    assert!(before.missing.is_empty() && after.missing.is_empty(), "{before:?} {after:?}");
    assert!(after.republished <= before.republished + 64, "{after:?} vs {before:?}");
    assert!(after.named_asks <= before.named_asks + 8, "{after:?} vs {before:?}");
    // a loaded machine can reach the order bound, which releases out of order
    assert!(after.fallbacks > 0 || after.out_of_order <= before.out_of_order, "{after:?} vs {before:?}");
    assert!(after.fallbacks <= before.fallbacks, "{after:?} vs {before:?}");
    assert!(after.secs <= before.secs + 30, "{after:?} vs {before:?}");
    // a chat every 2 s over the walk
    let walk_secs = PUBLISH_MS * u64::try_from(TAIL).expect("small") / 1_000;
    assert!(before.fresh.min(after.fresh) >= usize::try_from(walk_secs / 2).expect("small") - 1, "{after:?} vs {before:?}");
}
