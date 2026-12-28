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

pub(super) fn reopen(root: &Path, dir: &Path) -> State {
    let mut back = crate::tests::plain_state();
    back.persist = true;
    back.session.settings.workspace_dir = root.display().to_string();
    back.session.workspaces = molt_storage::scan_workspaces(root).iter().map(molt_storage::ScanEntry::info).collect();
    back.cmd_open_workspace(molt_storage::read_manifest(dir).expect("manifest").workspace.id).expect("open");
    back
}

mod disk_wait {
    use super::*;
    use crate::chain::test_support::{propose, wire};
    use molt_core::chain::FINAL_HOLD_FEATURE;
    use molt_core::{ProposalId, Reply, Surface, WorkspaceEvent};
    use serde_json::json;

    fn behind(hold: bool) -> (State, Builder, tempfile::TempDir, PathBuf) {
        let mut features = vec![BLOCK_V2_FEATURE, "memory"];
        if hold {
            features.push(FINAL_HOLD_FEATURE);
        }
        let mut b = Builder::new_with_features(&SEATS, 2, &features, false);
        let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&b, "c", &SEATS);
        assert!(st.persist_chain_now());
        st.chain.lock.fail_chain_writes = true;
        b.commit(note(700), &["a", "b"]);
        shows(&mut st, "a", 10, &b);
        shows(&mut st, "b", 10, &b);
        assert!(st.chain.unsaved);
        assert_eq!(st.final_height(), 1);
        (st, b, tmp, dir)
    }

    fn approve(st: &mut State, id: u64) -> Reply {
        let id = ProposalId(id);
        let payload = json!({"op":"add_note", "id":id.0});
        wire(st, "a", 11, WorkspaceEvent::Proposed { id, surface: Surface::Memory, payload });
        st.cmd_approve(id, None).expect("vote taken")
    }

    fn signed(st: &State, card: u64) -> Vec<u64> {
        st.chain.lock.outbox.iter().filter_map(|e| match &e.body {
            WorkspaceEvent::Approved { id, by, height, sig } if id.0 == card && by == "c" && !sig.is_empty() => Some(*height),
            _ => None,
        }).collect()
    }

    fn recover(st: &mut State) {
        st.chain.lock.fail_chain_writes = false;
        st.cmd_net_delivery_tick().expect("disk back");
        st.cmd_net_delivery_tick().expect("quiet");
        assert!(!st.chain.unsaved);
    }

    fn waiting(reply: Reply) -> u64 {
        let Reply::Proposed { id, warnings, .. } = reply else { panic!("no card") };
        assert!(warnings.iter().any(|w| w.contains("disk")));
        id.0
    }

    #[tokio::test]
    async fn meet_evicted_group_does_not_sign_while_opening() {
        let (mut st, b, tmp, dir) = behind(false);
        approve(&mut st, 701);
        st.chain.lock.fail_chain_writes = false;
        st.close_active_storage();

        store_group(&b, &dir, true);
        let mut back = reopen(tmp.path(), &dir);
        assert!(back.delivery.evicted && back.approves(701));
        assert!(signed(&back, 701).is_empty(), "evicted seat signed during open");
        back.close_active_storage();
    }

    fn store_group(b: &Builder, dir: &Path, evicted: bool) {
        let mut a = molt_net::MlsMember::new(b.key("a"), "a").expect("a");
        let mut c = molt_net::MlsMember::new(b.key("c"), "c").expect("c");
        let next = molt_net::MlsMember::new(b.key("c"), "c").expect("replacement");
        a.create_group().expect("group");
        let welcome = a.add_members(&[c.key_package().expect("kp")]).expect("add").expect("welcome");
        c.join_from_welcome(&welcome).expect("join");
        let (commit, _) = a.restore_member("c", &next.key_package().expect("kp")).expect("replace");
        if evicted {
            c.decrypt(&commit).expect("merge");
        }
        assert_eq!(c.is_evicted(), evicted);
        let (ws, _) = molt_storage::open_workspace(dir).expect("workspace");
        let mut ts = ws.read_transport_state();
        ts.identity_sk = Some(b.key("c").to_bytes().to_vec());
        ts.kind = Some(molt_core::TransportKind::Nostr);
        ts.mls = Some(c.snapshot().expect("group snapshot"));
        ws.write_transport_state(&ts).expect("transport");
        drop(ws);
    }

    #[tokio::test]
    async fn meet_wallet_review_waits_for_the_group() {
        let b = crate::wallet_run::tests::with_init();
        let (purse, records) = crate::wallet_run::tests::purse_run(&b, 17, 3000, molt_treasury::Network::Mainnet);
        for evicted in [false, true] {
            let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&b, "c", &SEATS);
            assert!(st.persist_chain_now());
            assert!(st.active.as_ref().expect("active").handle.persist_wallet_keys_blocking(records[2].encode()));
            let env = st.make_env("a".into(), WorkspaceEvent::Proposed {
                id: ProposalId(9), surface: Surface::Wallet, payload: crate::wallet_run::created_value(&purse),
            });
            st.record(env);
            st.close_active_storage();
            store_group(&b, &dir, evicted);
            let mut back = reopen(tmp.path(), &dir);
            assert_eq!(back.delivery.evicted, evicted);
            assert_eq!(signed(&back, 9).len(), usize::from(!evicted), "evicted={evicted}");
            back.close_active_storage();
        }
    }

    #[tokio::test]
    async fn meet_snapshot_ahead_of_chain_reopens_the_vote() {
        let (mut st, tmp, dir) = stored();
        let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        let block = b.seal(1, note(701), &["a"]);
        approve(&mut st, 701);
        st.chain.lock.fail_chain_writes = true;
        st.receive_approval(701, "a", 1, &block.sigs[0].sig);
        assert!(st.chain.unsaved);
        assert_eq!(st.proposals[&701].state, molt_core::ProposalState::Applied);
        st.close_active_storage();
        let (ws, loaded) = molt_storage::open_workspace(&dir).expect("workspace");
        assert_eq!(ws.read_chain().expect("chain").1.len(), 1);
        assert!(loaded.snapshot.is_some());
        let mut ts = ws.read_transport_state();
        ts.identity_sk = Some(b.key("c").to_bytes().to_vec());
        ws.write_transport_state(&ts).expect("seat key");
        drop(ws);
        let mut back = reopen(tmp.path(), &dir);
        assert_eq!(back.proposals[&701].state, molt_core::ProposalState::Proposed);
        assert!(back.approves(701) && back.own_signature_stands(701));
        assert_eq!(back.chain_approval_count(701), 1);
        back.receive_approval(701, "a", 1, &block.sigs[0].sig);
        assert_eq!(back.chain_approval_count(701), 2);
        // The open request holds a seal until the other seats report their heads.
        let report = WorkspaceEvent::chain_request(1, back.known_heads());
        for peer in ["a", "b"] {
            back.cmd_net_peer_seen(peer.into(), None).expect("heard");
            wire(&mut back, peer, 20, report.clone());
        }
        back.drain_held_seals();
        assert_eq!(back.chain.blocks.last().expect("tip").change, note(701));
        assert_eq!(back.proposals[&701].state, molt_core::ProposalState::Applied);
    }

    #[tokio::test]
    async fn meet_snapshot_ahead_of_chain_reopens_the_recorded_restore() {
        let (mut st, tmp, dir) = stored();
        let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        let id = st.propose_membership(molt_core::MembershipOp::Restored, "b", &b.pk("b"), Some("dd".repeat(32)), vec![], None);
        let change = st.proposal_change(id).expect("restore");
        st.chain.lock.fail_chain_writes = true;
        st.adopt_committed_block(b.seal(1, change.clone(), &["a", "c"]), id);
        assert!(st.chain.unsaved && st.chain.sealed_restores.contains(&(id, change.clone())));
        assert_eq!(st.proposals[&id].state, molt_core::ProposalState::Applied);
        st.close_active_storage();
        let back = reopen(tmp.path(), &dir);
        assert_eq!(back.proposals[&id].state, molt_core::ProposalState::Proposed);
        assert_eq!(back.proposal_change(id), Some(change));
    }

    #[tokio::test]
    async fn review_disk_membership_survives_close() {
        let (mut st, b, tmp, dir) = behind(false);
        let id = st.propose_membership(molt_core::MembershipOp::Joined, "d", &"dd".repeat(32), None, vec![], None);
        let change = st.proposal_change(id).expect("membership");
        assert!(st.approves(id) && signed(&st, id).is_empty());
        st.chain.lock.fail_chain_writes = false;
        st.close_active_storage();
        let (ws, _) = molt_storage::open_workspace(&dir).expect("workspace");
        let mut ts = ws.read_transport_state();
        ts.identity_sk = Some(b.key("c").to_bytes().to_vec());
        ws.write_transport_state(&ts).expect("seat key");
        drop(ws);
        let back = reopen(tmp.path(), &dir);
        assert_eq!(back.chain.head.as_ref().expect("head").height, 1);
        assert_eq!(back.proposal_change(id), Some(change));
        assert_eq!(signed(&back, id), [2]);
    }

    #[tokio::test]
    async fn review_disk_nested_seal_signs_the_next_card_once() {
        let (mut st, b, _tmp, _) = behind(false);
        approve(&mut st, 701);
        let id = propose(&mut st, Surface::Memory, json!({"op":"add_note","id":702}));
        assert!(id > 701);
        let block = b.seal(2, note(701), &["a"]);
        st.receive_approval(701, "a", 2, &block.sigs[0].sig);
        assert!(st.chain.pending_sigs[&701].verified.contains("a"));
        assert!(signed(&st, id).is_empty());
        recover(&mut st);
        assert_eq!(st.chain.blocks[2].change, note(701));
        assert_eq!(signed(&st, 701), [2]);
        assert_eq!(signed(&st, id), [3]);
    }

    #[tokio::test]
    async fn review_disk_applied_vote_names_the_wait() {
        let (mut st, _tmp, _) = stored();
        let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        let block = b.seal(1, note(701), &["a"]);
        wire(&mut st, "a", 11, WorkspaceEvent::Proposed {
            id: ProposalId(701), surface: Surface::Memory, payload: json!({"op":"add_note","id":701}),
        });
        st.receive_approval(701, "a", 1, &block.sigs[0].sig);
        assert!(st.chain.pending_sigs[&701].verified.contains("a"));
        st.chain.lock.fail_chain_writes = true;
        let reply = st.cmd_approve(ProposalId(701), None).expect("vote");
        assert!(st.chain.unsaved && st.active.as_ref().expect("writer").handle.flush_blocking());
        assert!(matches!(reply, Reply::Vote { state: molt_core::ProposalState::Applied, held: Some(ref s), .. }
            if s.contains("disk")), "{reply:?}");
    }

    #[tokio::test]
    async fn review_disk_switch_keeps_the_close_failure() {
        let (mut st, _tmp, _) = stored();
        miss_chain(&mut st);
        let (mut other, root, dir) = stored();
        end_writer(&mut other);
        let id = molt_storage::read_manifest(&dir).expect("manifest").workspace.id;
        st.persist = true;
        st.session.settings.workspace_dir = root.path().display().to_string();
        st.session.workspaces = molt_storage::scan_workspaces(root.path()).iter().map(molt_storage::ScanEntry::info).collect();
        st.cmd_open_workspace(id.clone()).expect("switch");
        assert_eq!(st.session.active_workspace, id);
        assert!(!st.chain.unsaved);
        assert_eq!(st.session.notice, "storage-failed");
    }

    #[tokio::test]
    async fn manual_and_automatic_votes_and_cuts_resume_once() {
        for hold in [false, true] {
            let (mut st, _, _tmp, _) = behind(hold);
            let vote = approve(&mut st, 701);
            assert!(matches!(vote, Reply::Vote { held: Some(s), approvals: 0, .. } if s.contains("disk")));
            let view = st.view(701, &st.proposals[&701]);
            assert!(view.approved_by_me && view.hold.is_some_and(|s| s.contains("disk")));
            assert!(st.approves(701) && !st.own_signature_stands(701));
            let id = waiting(st.cmd_propose(Surface::Memory, json!({"op":"add_note","id":702})).expect("card"));
            let cut = waiting(st.cmd_propose_checkpoint().expect("cut"));
            assert!(!st.approves(cut));
            let signatures = |s: &State| [701, id, cut].map(|card| signed(s, card));
            assert!(signatures(&st).iter().all(Vec::is_empty));
            recover(&mut st);
            assert!(signatures(&st).iter().all(|heights| heights == &[2]));
            assert!(st.view(701, &st.proposals[&701]).hold.is_none());
        }
    }

    #[tokio::test]
    async fn a_standing_vote_waits_for_the_batch_write_and_follows_the_latest_head() {
        let (mut st, _tmp, _) = stored();
        let _ = approve(&mut st, 701);
        assert_eq!(signed(&st, 701), [1]);
        miss_chain(&mut st);
        assert_eq!(signed(&st, 701), [1]);
        let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        b.commit(note(700), &["a", "b"]);
        b.commit(note(703), &["a", "b"]);
        shows(&mut st, "a", 12, &b);
        assert_eq!(st.chain.head.as_ref().expect("head").height, 2);
        assert_eq!(signed(&st, 701), [1]);
        recover(&mut st);
        assert_eq!(signed(&st, 701), [1, 3]);
    }

    #[tokio::test]
    async fn another_seats_block_can_decide_the_card_while_it_waits() {
        let (mut st, mut b, _tmp, _) = behind(false);
        let _ = approve(&mut st, 701);
        b.commit(note(701), &["a", "b"]);
        st.chain.lock.fail_chain_writes = false;
        shows(&mut st, "b", 12, &b);
        assert_eq!(st.proposals[&701].state, molt_core::ProposalState::Applied);
        assert!(signed(&st, 701).is_empty());
    }

    #[tokio::test]
    async fn restart_signs_standing_decisions_only_above_the_saved_chain() {
        for (hold, saved) in [(false, false), (true, false), (false, true), (true, true)] {
            let (mut st, mut b, tmp, dir) = behind(hold);
            approve(&mut st, 701);
            let id = propose(&mut st, Surface::Memory, json!({"op":"add_note","id":702}));
            b.commit(note(703), &["a", "b"]);
            shows(&mut st, "a", 12, &b);
            assert_eq!(st.chain.head.as_ref().expect("head").height, 2);
            st.chain.lock.fail_chain_writes = !saved;
            st.close_active_storage();
            let (ws, loaded) = molt_storage::open_workspace(&dir).expect("workspace");
            let height = if saved { 2 } else { 0 };
            assert_eq!(ws.read_chain().expect("chain").1.last().expect("head").height, height);
            let votes = loaded.snapshot.expect("snapshot").state.own_approvals;
            assert!(votes.contains(&701) && votes.contains(&id));
            assert!(!ws.read_log_from(1).expect("log").iter().any(|e| matches!(e.body, WorkspaceEvent::Approved { .. })));
            let mut ts = ws.read_transport_state();
            ts.identity_sk = Some(b.key("c").to_bytes().to_vec());
            ws.write_transport_state(&ts).expect("seat key");
            drop(ws);
            let back = reopen(tmp.path(), &dir);
            assert_eq!(back.chain.head.as_ref().expect("head").height, height);
            assert!(back.chain.pending_sigs.values().all(|p| p.height <= height + 1 || !p.verified.contains("c")));
            if saved {
                assert_eq!(signed(&back, 701), [3]);
                assert_eq!(signed(&back, id), [3]);
            }
        }
    }

    #[tokio::test]
    async fn both_head_reports_keep_the_head_and_resume_one_final_claim() {
        let (mut st, _, _tmp, _) = behind(true);
        st.chain.lock.outbox.clear();
        st.send_head_statement();
        st.ask_turn(2).expect("request");
        let reports = |s: &State| s.chain.lock.outbox.iter().filter_map(|e| match &e.body {
            WorkspaceEvent::ChainRequest { known, held_final, .. } => Some((known[0].height, held_final.as_ref().map(|h| h.height))),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(reports(&st), [(1, None), (1, None)]);
        recover(&mut st);
        assert_eq!(reports(&st), [(1, None), (1, None), (1, Some(1))]);
    }

    #[tokio::test]
    async fn an_existing_signature_can_be_resent() {
        let (mut st, _tmp, _) = stored();
        let _ = approve(&mut st, 701);
        st.chain.lock.fail_chain_writes = true;
        assert!(!st.persist_chain_now());
        st.serve_open_governance("b");
        assert_eq!(signed(&st, 701), [1, 1]);
        st.resend_standing_approvals();
        assert_eq!(signed(&st, 701), [1, 1, 1]);
    }

    #[tokio::test]
    async fn a_full_log_still_answers_that_the_decision_waits() {
        use std::sync::atomic::Ordering::SeqCst;
        let (mut st, _, _tmp, _) = behind(false);
        let handle = st.active.as_ref().expect("active").handle.clone();
        handle.__seam().disk_full.store(true, SeqCst);
        let vote = approve(&mut st, 701);
        assert!(!handle.flush_blocking());
        let (tx, rx) = tokio::sync::oneshot::channel();
        st.deferred_reply = Some(tx);
        let reply = match st.sync_votes(Ok(vote)) {
            Some(r) => r,
            None => rx.await.expect("reply"),
        };
        assert!(matches!(reply, Ok(Reply::Vote { held: Some(ref s), .. }) if s.contains("disk")), "{reply:?}");
        handle.__seam().disk_full.store(false, SeqCst);
        recover(&mut st);
        assert_eq!(signed(&st, 701), [2]);
    }

    #[tokio::test]
    async fn a_failed_seal_is_not_broadcast_by_a_retry() {
        let (mut st, _tmp, _) = stored();
        let _ = approve(&mut st, 701);
        let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        let block = b.commit(note(701), &["a", "c"]);
        st.chain.lock.fail_chain_writes = true;
        st.adopt_committed_block(block, 701);
        assert!(st.chain.unsaved);
        let seals = |s: &State| s.chain.lock.outbox.iter().filter(|e| matches!(e.body, WorkspaceEvent::Committed(_))).count();
        assert_eq!(seals(&st), 0);
        recover(&mut st);
        assert_eq!(seals(&st), 0);
    }

    #[tokio::test]
    async fn a_cut_survives_a_passing_stop() {
        let (mut st, _, _tmp, _) = behind(false);
        let Reply::Proposed { id, .. } = st.cmd_propose_checkpoint().expect("cut") else { panic!("no cut") };
        st.nostr = Some(crate::NostrTransport { sk: zeroize::Zeroizing::new(vec![7; 32]), relays: vec![], rotation_seed: [0; 32] });
        st.delivery.stop_held_at = 2;
        st.note_seat_restored_elsewhere();
        assert!(st.seat_stopped());
        recover(&mut st);
        assert!(signed(&st, id.0).is_empty());
        st.delivery.stop_held_at = 0;
        st.note_seat_restored_elsewhere();
        assert_eq!(signed(&st, id.0), [2]);
    }

    #[tokio::test]
    async fn the_beat_restores_the_notice_and_saves_one_snapshot_for_a_burst() {
        let (mut st, _, _tmp, dir) = behind(false);
        for id in 701..706 {
            propose(&mut st, Surface::Memory, json!({"op":"add_note","id":id}));
        }
        st.session.notice = "other".into();
        st.cmd_net_delivery_tick().expect("beat");
        assert_eq!(st.session.notice, "storage-failed");
        assert!(st.active.as_ref().expect("active").handle.flush_blocking());
        assert_eq!(std::fs::read_dir(dir.join("snapshots")).expect("snapshots").count(), 1);
    }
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
