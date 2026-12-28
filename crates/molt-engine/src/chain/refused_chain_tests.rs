// SPDX-License-Identifier: GPL-3.0-or-later

//! A stored chain its own walk refuses: the open fails and the file stays.

use molt_core::{MoltError, SessionSettings, SessionView, TransportState};

use super::rank_tests::SEATS;
use super::test_support::*;
use super::*;

/// The chain as `dir` keeps it, byte for byte.
fn on_disk(dir: &std::path::Path) -> Vec<u8> {
    std::fs::read(dir.join("chain.state")).expect("chain.state")
}

/// Opens the one workspace under `root` in a fresh engine.
fn open(root: &std::path::Path) -> (crate::State, Result<TransportState, MoltError>) {
    let mut st = crate::tests::plain_state();
    st.persist = true;
    let workspaces: Vec<_> = molt_storage::scan_workspaces(root).iter().map(molt_storage::ScanEntry::info).collect();
    let id = workspaces.first().expect("one").id.clone();
    st.session = SessionView {
        workspaces,
        settings: SessionSettings { workspace_dir: root.display().to_string(), ..SessionSettings::default() },
        ..SessionView::default()
    };
    let opened = st.open_stored_workspace(&id).map(|(ts, _)| ts);
    (st, opened)
}

/// Stores `blob` and `blocks` as `a`'s workspace, with the wiki tree kept
/// for the blob.
fn stored(
    b: &Builder,
    blob: Option<molt_core::CheckpointState>,
    blocks: Vec<ChainBlock>,
    tree: Option<&WikiTree>,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let (mut st, tmp, dir) = crate::tests::stored_chain_signer(b, "a", &SEATS);
    assert!(tree.is_none() || st.persist_wiki_base(tree));
    let handle = st.active.as_ref().expect("active").handle.clone();
    assert!(handle.persist_chain_blocking(blob, blocks), "durable");
    handle.close(None);
    st.active = None;
    (tmp, dir)
}

/// No counted governance, no peer's genesis over the file.
#[test]
fn a_chain_its_walk_refuses_is_neither_opened_nor_overwritten() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&SEATS, 2, &[], false);
    for id in 1..6 {
        b.commit_applied(id, &["a", "b"]);
    }
    let mut bad = b.blocks.clone();
    bad[3].sigs.truncate(1);
    let (tmp, dir) = stored(&b, None, bad, None);
    let before = on_disk(&dir);
    let (mut st, opened) = open(tmp.path());
    let e = opened.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(e.contains("chain does not verify"), "{e}");
    assert!(st.active.is_none(), "nothing is open");
    for block in &b.blocks {
        st.receive_block(block.clone());
    }
    assert!(st.active.is_none());
    assert_eq!(on_disk(&dir), before, "the file stays as it was");
}

/// The seat's own branch choices are not forgotten for one failed read.
#[cfg(unix)]
#[test]
fn branch_choices_that_cannot_be_read_refuse_the_open() {
    use std::os::unix::fs::PermissionsExt;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&SEATS, 2, &[], false);
    b.commit_applied(1, &["a", "b"]);
    let (tmp, dir) = stored(&b, None, b.blocks.clone(), None);
    let (ws, _) = molt_storage::open_workspace(&dir).expect("opens");
    ws.write_branch_state(br#"{"imported_at":1}"#).expect("write");
    drop(ws);
    let mode = |mode| {
        let file = dir.join("branch.state");
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    mode(0o000);
    let (st, opened) = open(tmp.path());
    assert!(opened.is_err() && st.active.is_none());
    mode(0o600);
    let (st, opened) = open(tmp.path());
    opened.expect("opens");
    assert_eq!(st.chain.branch.file.imported_at, 1);
}

/// The check at the open knows what the seat holds on disk: a second folded
/// cut above the anchor needs the tree of the first.
#[test]
fn a_cut_kept_unpruned_opens_with_its_stored_base() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&SEATS, 2, &[], false);
    let mut st = genesis_seat("a", &b, b.blocks.clone());
    let cut = |b: &mut Builder, st: &mut crate::State| {
        let upto = b.blocks.last().expect("blocks").height;
        let kind = st.cut_kind(true);
        assert!(kind.wiki, "folded");
        let (blob, folded) = st.own_cut_state(upto, kind).expect("state");
        let block = b.seal(upto + 1, kind.change(upto, folded.hash), &SEATS);
        b.push(block.clone());
        st.receive_block(block);
        (blob, folded.tree)
    };
    b.commit_wiki(1, "a.md", "one", &["a", "b"]);
    st.receive_block(b.blocks[1].clone());
    let (blob, tree) = cut(&mut b, &mut st);
    b.commit_wiki(2, "b.md", "two", &["a", "b"]);
    st.receive_block(b.blocks[3].clone());
    cut(&mut b, &mut st);
    let (tmp, _dir) = stored(&b, Some(blob.clone()), b.blocks[2..].to_vec(), None);
    let e = open(tmp.path()).1.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(e.contains("the shared memory base on this device is missing or damaged"), "{e}");
    let (tmp, _dir) = stored(&b, Some(blob), b.blocks[2..].to_vec(), tree.as_ref());
    let (back, opened) = open(tmp.path());
    opened.expect("opens");
    assert_eq!(back.chain.head.as_ref().map(|h| h.height), Some(4));
}
