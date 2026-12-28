// SPDX-License-Identifier: GPL-3.0-or-later

//! A quiet workspace must recover without another block.

use std::path::{Path, PathBuf};
use std::time::Duration;

use molt_core::chain::BLOCK_V2_FEATURE;

use super::hold_tests::shows;
use super::rank_tests::{note, SEATS};
use super::test_support::Builder;
use super::CHAIN_PERSISTS;
use crate::State;

fn stored() -> (State, tempfile::TempDir, PathBuf) {
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&b, "c", &SEATS);
    assert!(st.persist_chain_now());
    (st, tmp, dir)
}

fn miss_chain(st: &mut State) {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit(note(700), &["a", "b"]);
    st.chain.lock.fail_chain_writes = true;
    shows(st, "a", 10, &b);
    shows(st, "b", 10, &b);
    assert!(st.chain.unsaved);
    assert_eq!(st.final_height(), 1);
    assert!(st.final_unsaved.get());
}

fn miss_branch(st: &mut State) {
    st.chain.branch.file.imported_at = 7;
    st.chain.branch.fail_writes = true;
    assert!(!st.persist_branch());
}

// End the writer directly so a close cannot repair a missed beat.
fn end_writer(st: &mut State) {
    st.active.take().expect("active").handle.close(None);
}

fn check_chain(dir: &Path) {
    let (ws, _) = molt_storage::open_workspace(dir).expect("reopen");
    let blocks = ws.read_chain().expect("chain").1;
    assert_eq!(blocks.last().expect("tip").height, 1);
    assert_eq!(ws.read_transport_state().final_reached, 1);
}

fn check_branch(dir: &Path) {
    let (ws, _) = molt_storage::open_workspace(dir).expect("reopen");
    let bytes = ws.read_branch_state().expect("read").expect("branch file");
    let file: super::branch_run::BranchFile = serde_json::from_slice(&bytes).expect("branch");
    assert_eq!(file.imported_at, 7);
}

#[tokio::test]
async fn the_beat_writes_the_chain_then_f() {
    let (mut st, _tmp, dir) = stored();
    miss_chain(&mut st);
    st.chain.lock.fail_chain_writes = false;
    st.cmd_net_delivery_tick().expect("beat");
    end_writer(&mut st);
    check_chain(&dir);
    assert!(!st.chain.unsaved);
    assert_ne!(st.session.notice, "storage-failed");
}

#[tokio::test]
async fn the_close_writes_the_chain_then_f_without_a_beat() {
    let (mut st, _tmp, dir) = stored();
    miss_chain(&mut st);
    st.chain.lock.fail_chain_writes = false;
    st.close_active_storage();
    check_chain(&dir);
    assert_ne!(st.session.notice, "storage-failed");
}

#[tokio::test]
async fn the_close_reports_a_chain_still_missing() {
    let (mut st, _tmp, dir) = stored();
    miss_chain(&mut st);
    st.session.notice.clear();
    st.close_active_storage();
    assert_eq!(st.session.notice, "storage-failed");
    let (ws, _) = molt_storage::open_workspace(&dir).expect("reopen");
    assert_eq!(ws.read_transport_state().final_reached, 0);
}

#[tokio::test]
async fn the_beat_writes_the_branch_file() {
    let (mut st, _tmp, dir) = stored();
    miss_branch(&mut st);
    st.chain.branch.fail_writes = false;
    st.cmd_net_delivery_tick().expect("beat");
    end_writer(&mut st);
    check_branch(&dir);
    assert!(!st.chain.branch.unsaved);
    assert_ne!(st.session.notice, "storage-failed");
}

#[tokio::test]
async fn the_close_writes_the_branch_file_without_a_beat() {
    let (mut st, _tmp, dir) = stored();
    miss_branch(&mut st);
    st.chain.branch.fail_writes = false;
    st.close_active_storage();
    check_branch(&dir);
    assert_ne!(st.session.notice, "storage-failed");
}

#[tokio::test]
async fn the_close_reports_a_branch_file_still_missing() {
    let (mut st, _tmp, _dir) = stored();
    miss_branch(&mut st);
    st.session.notice.clear();
    st.close_active_storage();
    assert_eq!(st.session.notice, "storage-failed");
    assert!(!st.chain.branch.unsaved, "the next workspace owes nothing");
}

#[tokio::test(start_paused = true)]
async fn at_most_one_retry_a_second_and_none_after_recovery() {
    let (mut st, _tmp, dir) = stored();
    miss_chain(&mut st);
    miss_branch(&mut st);
    let before = CHAIN_PERSISTS.with(std::cell::Cell::get);
    st.cmd_net_delivery_tick().expect("still full");
    assert_eq!(CHAIN_PERSISTS.with(std::cell::Cell::get), before + 1);
    assert_eq!(st.session.notice, "storage-failed");
    st.chain.lock.fail_chain_writes = false;
    st.chain.branch.fail_writes = false;
    st.cmd_net_delivery_tick().expect("same instant");
    assert!(st.chain.unsaved && st.chain.branch.unsaved);
    tokio::time::advance(Duration::from_secs(1)).await;
    st.cmd_net_delivery_tick().expect("space again");
    assert!(!st.chain.unsaved && !st.chain.branch.unsaved);
    assert_ne!(st.session.notice, "storage-failed");
    let files = || ["chain.state", "branch.state"].map(|name| std::fs::read(dir.join(name)).expect("file"));
    let saved = files();
    tokio::time::advance(Duration::from_secs(1)).await;
    st.cmd_net_delivery_tick().expect("quiet");
    st.close_active_storage();
    assert_eq!(CHAIN_PERSISTS.with(std::cell::Cell::get), before + 2);
    assert_eq!(files(), saved, "neither sealed file was rewritten");
}

#[tokio::test]
async fn a_real_chain_write_error_clears_only_with_the_last_debt() {
    let (mut st, _tmp, dir) = stored();
    let path = dir.join("chain.state");
    std::fs::rename(&path, dir.join("previous")).expect("move aside");
    std::fs::create_dir(&path).expect("block the writer's rename");
    assert!(!st.persist_chain_now());
    std::fs::remove_dir(&path).expect("allow the rename");
    miss_branch(&mut st);
    st.cmd_net_delivery_tick().expect("only the chain recovers");
    assert!(!st.chain.unsaved && st.chain.branch.unsaved);
    assert_eq!(st.session.notice, "storage-failed");
    st.chain.branch.fail_writes = false;
    st.close_active_storage();
    assert_ne!(st.session.notice, "storage-failed");
}

#[tokio::test]
async fn a_successful_retry_keeps_an_unrelated_writer_failure() {
    let (mut st, _tmp, _dir) = stored();
    miss_chain(&mut st);
    let handle = st.active.as_ref().expect("stored").handle.clone();
    handle.set_avatar(String::new(), None);
    assert!(handle.flush_blocking() && handle.failed());
    st.chain.lock.fail_chain_writes = false;
    st.cmd_net_delivery_tick().expect("beat");
    assert!(!st.chain.unsaved);
    assert!(handle.failed());
    assert_eq!(st.session.notice, "storage-failed");
    st.close_active_storage();
}

#[tokio::test]
async fn refused_import_lock_keeps_the_flag_until_the_beat_or_close() {
    for beat in [false, true] {
        let (mut st, _tmp, dir) = stored();
        st.lock_force(true);
        st.chain.lock.enabled_override = Some(true);
        let active = st.active.as_mut().expect("open");
        active.prefs.lock_unknown = true;
        active.handle.set_prefs(active.prefs.clone());
        st.chain.lock.amnesia = Some(Some(0));
        st.chain.lock.fail_writes = true;
        st.lock_on_head_moved();
        assert!(st.active.as_ref().expect("open").prefs.lock_unknown);
        st.chain.lock.fail_writes = false;
        if beat {
            st.cmd_net_delivery_tick().expect("beat");
            assert!(!st.active.as_ref().expect("open").prefs.lock_unknown);
        }
        st.close_active_storage();
        let ws = molt_storage::open_workspace(&dir).expect("open").0;
        assert!(ws.read_chain_lock().expect("lock").is_some());
        assert!(!ws.prefs.lock_unknown);
    }
}

#[tokio::test]
async fn refused_draft_notice_lasts_until_the_close_repairs_it() {
    let (mut st, _tmp, dir) = stored();
    let path = dir.join("wiki_draft.json");
    std::fs::create_dir(&path).expect("block");
    let handle = st.active.as_ref().expect("open").handle.clone();
    handle.save_wiki_draft("one".into());
    assert!(handle.flush_blocking());
    st.cmd_net_delivery_tick().expect("beat");
    assert_eq!(st.session.notice, "storage-failed");
    std::fs::remove_dir(path).expect("recover");
    handle.save_wiki_draft("two".into());
    st.close_active_storage();
    assert_ne!(st.session.notice, "storage-failed");
    let ws = molt_storage::open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_wiki_draft().expect("draft"), "two");
}

#[tokio::test]
async fn a_refusal_seen_during_record_clears_even_if_repaired_before_the_beat() {
    let (mut st, _tmp, dir) = stored();
    let path = dir.join("logo.png");
    std::fs::create_dir(&path).expect("block");
    let handle = st.active.as_ref().expect("open").handle.clone();
    handle.set_logo(Some(("png".into(), vec![1])));
    assert!(handle.flush_blocking() && handle.failed());
    let line = molt_core::ChatMessage::text(molt_core::MessageId([3; 16]), "c", "one", 10);
    let env = st.make_env(st.member(), molt_core::WorkspaceEvent::Chat(line));
    st.record(env);
    assert_eq!(st.session.notice, "storage-failed");
    std::fs::remove_dir(path).expect("recover");
    assert!(handle.flush_blocking() && !handle.failed());
    st.cmd_net_delivery_tick().expect("beat");
    assert_ne!(st.session.notice, "storage-failed");
    st.close_active_storage();
}

#[tokio::test]
async fn review_import_waits_for_the_chain_on_disk_to_cover_the_floor() {
    let (mut st, _tmp, dir) = stored();
    st.lock_force(true);
    st.chain.lock.enabled_override = Some(true);
    let active = st.active.as_mut().expect("open");
    active.prefs.lock_unknown = true;
    active.handle.set_prefs(active.prefs.clone());
    st.chain.lock.amnesia = Some(Some(1));
    miss_chain(&mut st);
    st.lock_on_head_moved();
    st.cmd_net_delivery_tick().expect("still full");
    assert!(st.active.as_ref().expect("open").prefs.lock_unknown);
    assert_eq!(st.chain.lock.amnesia, Some(Some(1)));
    st.chain.lock.fail_chain_writes = false;
    st.close_active_storage();
    let ws = molt_storage::open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_chain().expect("chain").1.last().expect("tip").height, 1);
    assert!(!ws.prefs.lock_unknown);
}
