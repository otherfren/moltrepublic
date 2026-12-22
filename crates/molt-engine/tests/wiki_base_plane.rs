// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **K6 keystone - a folded cut over a real 2-of-2 republic**
//! (`docs_archive/memory/knowledge_base_scale.md` §4.9): the cut collapses the
//! wiki's ratified patches into one commitment and drops them, the wiki
//! stays readable on both seats, and a holder that LOSES its copy of the
//! folded tree fetches it back over the file plane instead of reporting
//! an empty knowledge base.

mod common;
mod file_support;

use common::{read_session, wait_for};
use file_support::{engine, found_pair};
use std::time::Duration;

use molt_core::{Command, Reply};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;


const ADD_A: &str = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,2 @@\n+hello\n+world\n";
const ADD_B: &str = "diff --git a/notes/b.md b/notes/b.md\nnew file mode 100644\n--- /dev/null\n+++ b/notes/b.md\n@@ -0,0 +1,1 @@\n+second\n";

/// Ratify one wiki patch on the chain: petra proposes, walter approves,
/// the 2-of-2 threshold seals it.
async fn ratify_wiki(a: &WalletHandle, b: &WalletHandle, patch: &str) {
    let id = match a
        .execute(Command::Propose {
            surface: molt_core::Surface::Memory,
            payload: serde_json::json!({ "op": "wiki_patch", "value": patch, "summary": "x" }),
        })
        .await
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected: {other:?}"),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if b.execute(Command::Approve { proposal: id, note: None }).await.is_ok() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the proposal never reached walter"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The wiki as this seat serves it: the document count, or the pending
/// state when the folded base is not here.
async fn wiki_state(w: &WalletHandle) -> (u64, Option<molt_core::WikiBaseProgress>) {
    match w
        .execute(Command::ReadState {
            surface: molt_core::Surface::Memory,
            channel: None,
            view: None,
        })
        .await
        .expect("read memory")
    {
        Reply::State(s) => (s.wiki_docs, s.wiki_base_pending),
        other => panic!("unexpected: {other:?}"),
    }
}

async fn wait_wiki(w: &WalletHandle, what: &str, secs: u64, pred: impl Fn(u64, Option<molt_core::WikiBaseProgress>) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let (docs, pending) = wiki_state(w).await;
        if pred(docs, pending) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for: {what} (docs {docs}, pending {pending:?})"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Two ratified patches, then a folded cut both seats apply: the chain
/// keeps only the commitment, each seat holds the tree in `wiki_base.bin`.
async fn ratified_and_cut(a: &WalletHandle, b: &WalletHandle) {
    ratify_wiki(a, b, ADD_A).await;
    ratify_wiki(a, b, ADD_B).await;
    wait_wiki(a, "petra's two documents", 30, |docs, _| docs == 2).await;
    wait_wiki(b, "walter's two documents", 30, |docs, _| docs == 2).await;

    // the cut: petra proposes, walter co-signs it as correct
    a.execute(Command::ProposeCheckpoint).await.expect("cut proposed");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let folded = match a.execute(Command::ReadChain).await.expect("read chain") {
            Reply::Chain { blocks, .. } => blocks.iter().any(|v| v.kind == "checkpoint"),
            other => panic!("unexpected: {other:?}"),
        };
        if folded {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the cut never sealed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // the patches are gone from the chain; the documents are not. Walter's
    // OWN cut is what the base file below depends on - his document count
    // reads the same before and after it, so wait for the block, not for it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let cut = match b.execute(Command::ReadChain).await.expect("read chain") {
            Reply::Chain { blocks, .. } => blocks.iter().any(|v| v.kind == "checkpoint"),
            other => panic!("unexpected: {other:?}"),
        };
        if cut {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "walter never applied the cut");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    wait_wiki(a, "the wiki after the cut", 30, |docs, p| docs == 2 && p.is_none()).await;
    wait_wiki(b, "walter's wiki after the cut", 30, |docs, p| docs == 2 && p.is_none()).await;
}

/// The whole K6 round: two ratified patches, a folded cut that drops
/// them, and a seat that lost its copy of the tree getting it back off
/// the plane. Nothing here is a test double - a real relay, a real
/// threshold, the real trickle sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folded_cut_survives_a_lost_base_over_the_relay() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let (a, b) = found_pair(&root, &url).await;

    ratified_and_cut(&a, &b).await;

    // walter loses his copy of the folded tree (§4.9.9: a damaged cache,
    // not a refused workspace) and reopens
    let ws = match b.execute(Command::ReadSession).await.expect("session") {
        Reply::Session(s) => s.workspaces.first().expect("a workspace").id.clone(),
        other => panic!("unexpected: {other:?}"),
    };
    b.execute(Command::CloseWorkspace).await.expect("close");
    let dir = std::fs::read_dir(root.join("member"))
        .expect("workspace root")
        .filter_map(|e| Some(e.ok()?.path()))
        // the root holds dot-directories of its own beside the workspace
        .find(|p| p.join("manifest.toml").is_file())
        .expect("the joined workspace");
    let base = dir.join("wiki_base.bin");
    if !base.exists() {
        let listing: Vec<String> = std::fs::read_dir(&dir)
            .expect("workspace dir")
            .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().to_string()))
            .collect();
        panic!("no folded tree at {} - the workspace holds {listing:?}", base.display());
    }
    std::fs::remove_file(&base).expect("lose the base");
    b.execute(Command::OpenWorkspace { id: ws.clone() })
        .await
        .expect("reopen");

    // it is honest about it…
    wait_wiki(&b, "the base-pending state", 30, |docs, p| docs == 0 && p.is_some()).await;
    // …and its status names the wait (§4.9.9): which base, how many
    // pieces, and when the wait began
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let fetching = loop {
        match b.execute(Command::Status).await.expect("status") {
            Reply::Status(s) => {
                if let Some(f) = s.bases.fetch.iter().find(|f| f.kind == "wiki") {
                    if f.since > 0 && f.of >= 1 {
                        break f.clone();
                    }
                }
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(tokio::time::Instant::now() < deadline, "the status never named the pending base");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(fetching.have <= fetching.of, "pieces held exceed the series: {fetching:?}");
    // …and gets it back off the plane, from the seat that still holds it
    wait_wiki(&b, "the base to arrive over the relay", 120, |docs, p| docs == 2 && p.is_none()).await;
    // the wait is over, so the status stops naming it
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let named = match b.execute(Command::Status).await.expect("status") {
            Reply::Status(s) => s.bases.fetch.iter().any(|f| f.kind == "wiki"),
            other => panic!("unexpected: {other:?}"),
        };
        if !named {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the status still names a base it holds");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(base.exists(), "the fetched base is kept for the next open");
}

/// The catastrophe a backup exists for: after a folded cut, EVERY seat is
/// gone and one comes back from its backup alone. Below the cut the chain
/// holds only the tree's hash, so the backup must carry the tree itself -
/// with no holder left online, a base-pending seat would wait forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folded_wiki_survives_every_seat_restoring_from_backup() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let (a, b) = found_pair(&root, &url).await;
    ratified_and_cut(&a, &b).await;

    // walter backs up after the cut
    let ws = read_session(&b).await.workspaces.first().expect("a workspace").id.clone();
    let blob = tmp.path().join("walter.molt.enc");
    let pass = "correct horse battery";
    b.execute(Command::ExportWorkspace {
        id: ws.clone(),
        dest: blob.display().to_string(),
        passphrase: pass.to_string(),
    })
    .await
    .expect("export kickoff");
    let s = wait_for(&b, "the export", |s| !s.export.running && !s.export.result.is_empty()).await;
    assert_eq!(s.export.result, "ok", "the export succeeds");

    // every seat goes away: nobody is left to serve the tree
    a.execute(Command::CloseWorkspace).await.expect("petra closes");
    b.execute(Command::CloseWorkspace).await.expect("walter closes");
    drop((a, b));
    drop(relay);

    // walter restores on a new device from the backup alone
    let c = engine(&tmp.path().join("new-device"), &tmp.path().join("dl-c"));
    c.execute(Command::RestoreStart {
        way: "file".to_string(),
        target: blob.display().to_string(),
        secret: pass.to_string(),
        replace: false,
    })
    .await
    .expect("restore start");
    let s = wait_for(&c, "the restore", |s| s.restore.run.outcome != 0).await;
    assert_eq!(s.restore.run.outcome, 1, "the restore verifies: {:?}", s.restore.run.log);
    c.execute(Command::RestoreFinish).await.expect("restore finish");

    // the shared memory is there, not pending on a holder that cannot exist
    wait_wiki(&c, "the restored wiki", 30, |docs, p| docs == 2 && p.is_none()).await;
}
