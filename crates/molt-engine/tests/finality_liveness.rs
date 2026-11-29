// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **F follows a block within seconds** (`docs/chain/effect_gate_plan.md`
//! §2): three online seats of a 2-of-3 republic seal a block, and every
//! seat's final height reaches it long before one beacon round (300 s);
//! a reopened seat gets it back the same way.

mod common;

use std::time::{Duration, Instant};

use common::{found_seats, read_session, wiki_docs};
use molt_core::{Command, ProposalState, Reply};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;

async fn final_height(w: &WalletHandle) -> u64 {
    match w.execute(Command::Status).await.expect("status") {
        Reply::Status(s) => s.chain_sync.final_height,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn head(w: &WalletHandle) -> u64 {
    let Reply::Chain { blocks, .. } = w.execute(Command::ReadChain).await.expect("read chain") else {
        panic!("read_chain answers Reply::Chain");
    };
    blocks.iter().map(|b| b.height).max().unwrap_or(0)
}

/// Found three seats and seal one block on all of them; its height.
async fn three_seats_and_a_block(root: &std::path::Path, url: &str) -> (Vec<WalletHandle>, u64) {
    let (seats, _) = found_seats(root, url, &["petra", "walter", "dora"], 2).await;
    let patch = common::wiki_add("a", "one");
    let payload = serde_json::json!({ "op": "wiki_patch", "value": patch, "summary": "+1" });
    seats[0]
        .execute(Command::Propose { surface: molt_core::Surface::Memory, payload })
        .await
        .expect("propose");
    let deadline = Instant::now() + Duration::from_secs(60);
    let id = loop {
        let Reply::Proposals { proposals, .. } = seats[1].execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
            panic!("list_proposals answers Reply::Proposals");
        };
        if let Some(p) = proposals.iter().find(|p| p.state == ProposalState::Proposed) {
            break p.id;
        }
        assert!(Instant::now() < deadline, "the card reaches walter");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    seats[1].execute(Command::Approve { proposal: id, note: None }).await.expect("approve");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut height = 0;
    for w in &seats {
        while wiki_docs(w).await < 1 {
            assert!(Instant::now() < deadline, "the block reaches every seat");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        height = height.max(head(w).await);
    }
    (seats, height)
}

/// Wait until every seat's F reaches `height`, at most 30 s; the time taken.
async fn final_everywhere(seats: &[&WalletHandle], height: u64) -> Duration {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(30);
    for w in seats {
        loop {
            let f = final_height(w).await;
            if f >= height {
                break;
            }
            assert!(Instant::now() < deadline, "F reaches {height} within seconds, stands at {f}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sealed_block_is_final_on_every_seat_within_seconds() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, height) = three_seats_and_a_block(tmp.path(), &url).await;
    let took = final_everywhere(&seats.iter().collect::<Vec<_>>(), height).await;
    eprintln!("time_to_final_ms={}", took.as_millis());
}

/// A reopened seat's F restarts at the anchor; its level peers answer its
/// catch-up request, so F is back within seconds while no head moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reopened_seat_is_final_again_within_seconds() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, height) = three_seats_and_a_block(tmp.path(), &url).await;
    final_everywhere(&seats.iter().collect::<Vec<_>>(), height).await;
    let dora = &seats[2];
    let id = read_session(dora).await.active_workspace.clone();
    dora.execute(Command::CloseWorkspace).await.expect("close");
    dora.execute(Command::OpenWorkspace { id }).await.expect("reopen");
    let took = final_everywhere(&[dora], height).await;
    assert_eq!(head(&seats[0]).await, height, "no head moved");
    // the close cleared every report: each level peer's is from after the open
    let Reply::Status(s) = dora.execute(Command::Status).await.expect("status") else {
        panic!("status");
    };
    for peer in ["petra", "walter"] {
        let seat = s.seats.iter().find(|x| x.member == peer).expect("a seat row");
        assert_eq!(seat.head_height, Some(height), "{peer} reported after the open");
    }
    eprintln!("time_to_final_after_reopen_ms={}", took.as_millis());
}
