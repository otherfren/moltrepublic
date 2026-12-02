// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **D1 keystone - a lagging fallback waits for the turn-holder**
//! (`docs_archive/chain/persistent_chain.md` §7.7): three real seats of a
//! 2-of-3 republic over a relay. ada, first in the sealing line, seals
//! while every frame of hers (and, once ben holds the card sealable, of
//! cyd) is lost on ben for several grace periods. ben's turn comes; he asks
//! and waits, and once the frames arrive he holds her block: no fork
//! decision anywhere.

mod common;

use common::{eventually, found_seats, head, status, throughout};

use molt_core::{Command, ProposalId, Reply, Surface};
use molt_engine::WalletHandle;

const GRACE_SECS: u64 = 5;

async fn approvals(w: &WalletHandle, id: u64) -> usize {
    match w.execute(Command::ReadProposal { id }).await {
        Ok(Reply::Proposals { proposals, .. }) => proposals.first().map_or(0, |p| p.approvals),
        _ => 0,
    }
}

async fn sync_of(w: &WalletHandle) -> (String, u64) {
    let s = status(w).await;
    (s.chain_sync.head_hash, s.chain_sync.fork_decisions)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lagging_fallback_waits_for_the_turn_holder() {
    let (_relay, url) = common::relay().await;
    let root = tempfile::tempdir().expect("tmp");
    let (seats, _) = found_seats(root.path(), &url, &["ada", "ben", "cyd"], 2).await;
    let [ada, ben, cyd] = [&seats[0], &seats[1], &seats[2]];
    for w in &seats {
        w.__lock_timing(GRACE_SECS, 0);
    }
    let h0 = head(ben).await;
    ben.__cut_off(&["ada"]);
    let id = match ben
        .execute(Command::Propose { surface: Surface::Organization, payload: serde_json::json!({ "op": "set_name", "value": "Zwei" }) })
        .await
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected: {other:?}"),
    };
    eventually("cyd holds the card", 60, || async { cyd.execute(Command::ReadProposal { id: id.0 }).await.is_ok() }).await;
    cyd.execute(Command::Approve { proposal: ProposalId(id.0), note: None }).await.expect("cyd approves");
    // before cyd's head report could make ben behind
    eventually("ben holds the card sealable", 60, || async { approvals(ben, id.0).await >= 2 }).await;
    ben.__cut_off(&["ada", "cyd"]);
    eventually("ada seals", 60, || async { head(ada).await > h0 }).await;
    throughout("ben never seals beside ada", 6 * GRACE_SECS, || async { head(ben).await == h0 }).await;
    assert_eq!(status(ben).await.chain_sync.seal_waits_on, vec!["ada".to_string()], "ben waits for ada");

    ben.__cut_off(&[]);
    eventually("one head", 240, || async {
        let heads = [sync_of(ada).await.0, sync_of(ben).await.0, sync_of(cyd).await.0];
        head(ben).await > h0 && heads.iter().all(|h| *h == heads[0])
    })
    .await;
    let mut forks = 0;
    for w in &seats {
        forks += sync_of(w).await.1;
    }
    assert_eq!(forks, 0, "no fork decision");
}
