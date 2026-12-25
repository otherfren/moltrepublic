// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! A command given for one republic never runs in another that was opened
//! while it lay in the queue.

mod common;

use common::read_session;
use std::time::Duration;

use molt_core::{Command, MoltError, ProposalId, Reply, SessionSettings, SessionView, Surface};
use molt_engine::WalletHandle;
use serde_json::json;

async fn found(w: &WalletHandle, name: &str) -> String {
    let start = Command::CreateStart { name: name.into(), member: "a".into(), threshold: 2, members: 3, relays: Vec::new() };
    w.execute(start).await.expect("create start");
    let phrase = read_session(w).await.create.seed.clone();
    w.execute(Command::ConfirmSeedBackup { phrase }).await.expect("backup confirm");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while read_session(w).await.create.run.outcome != 1 {
        assert!(tokio::time::Instant::now() < deadline, "founding did not seal");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    w.execute(Command::CreateFinish).await.expect("enter");
    read_session(w).await.active_workspace.clone()
}

async fn propose(w: &WalletHandle) -> ProposalId {
    let payload = json!({ "op": "set_charter", "value": "one" });
    match w.execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("proposed") {
        Reply::Proposed { id, .. } => id,
        other => panic!("{other:?}"),
    }
}

async fn card(w: &WalletHandle, id: ProposalId) -> String {
    format!("{:?}", w.execute(Command::ReadProposal { id: id.0 }).await.expect("card"))
}

async fn open(w: &WalletHandle, id: &str) {
    w.execute(Command::OpenWorkspace { id: id.to_string() }).await.expect("opened");
}

async fn two() -> (tempfile::TempDir, WalletHandle, [String; 2], ProposalId) {
    let tmp = tempfile::tempdir().expect("tmp");
    let settings = SessionSettings { workspace_dir: tmp.path().join("w").display().to_string(), ..SessionSettings::default() };
    let session = SessionView {
        settings,
        config_path: tmp.path().join("node.toml").display().to_string(),
        ..SessionView::default()
    };
    let w = molt_engine::__spawn_sim_founding(molt_core::GroupConfig::demo(), session, true);
    let one = found(&w, "one").await;
    let first = propose(&w).await;
    let two = found(&w, "two").await;
    assert_eq!(propose(&w).await, first, "the same number in both");
    open(&w, &one).await;
    (tmp, w, [one, two], first)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vote_behind_a_switch_is_refused() {
    let (_tmp, w, [one, two], id) = two().await;
    let bound = w.for_workspace(one.as_str());
    let switch = Command::OpenWorkspace { id: two.clone() };
    // the switch is queued first
    let (opened, vote) = tokio::join!(w.execute(switch), bound.execute(Command::Decline { proposal: id, note: None }));
    opened.expect("opened");
    assert!(matches!(vote, Err(MoltError::OtherWorkspace)), "{vote:?}");
    let before = card(&w, id).await;
    assert!(before.contains("Proposed"), "untouched: {before}");

    // what is meant for the open one runs, also after a way round
    open(&w, &one).await;
    bound.execute(Command::Decline { proposal: id, note: None }).await.expect("its own republic");
    open(&w, &two).await;
    assert_eq!(card(&w, id).await, before);

    let none = w.for_workspace("");
    assert!(matches!(none.execute(Command::Status).await, Err(MoltError::OtherWorkspace)), "one is open");
    w.execute(Command::CloseWorkspace).await.expect("closed");
    none.execute(Command::Status).await.expect("none is open");
    assert!(matches!(bound.execute(Command::Status).await, Err(MoltError::OtherWorkspace)));
}

/// The archive is written off the actor and shared after that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dump_is_shared_in_its_own_republic_alone() {
    let (_tmp, w, [_, two], _) = two().await;
    let switch = Command::OpenWorkspace { id: two };
    let (dump, opened) = tokio::join!(w.execute(Command::SupportDump { days: 1, share: true }), w.execute(switch));
    opened.expect("opened");
    match dump.expect("written") {
        Reply::SupportDump { shared, share_error, .. } => {
            assert_eq!((shared, share_error.as_str()), (None, "another republic is open"));
        }
        other => panic!("{other:?}"),
    }
}
