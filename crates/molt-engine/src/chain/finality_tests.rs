// SPDX-License-Identifier: GPL-3.0-or-later

//! G1: the final height `F` (`docs_archive/chain/effect_gate_plan.md` §2, §7).

use super::finality::AppliedAt;
use super::*;
use crate::chain::test_support::*;
use molt_core::{HeightHash, Surface, WorkspaceEvent};
use molt_storage::identity_sign;
use serde_json::json;

const SEATS: [&str; 3] = ["petra", "walter", "dora"];

/// A 2-of-3 chain of genesis + three applied blocks, held by walter.
fn walter_at_three() -> (crate::State, Builder) {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let walter = chain_peer_3("walter", &b);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    (walter, b)
}

/// A 2-of-2 holder after a sealed cut at 2 (upto 1) and one block above it.
fn walter_after_a_cut() -> (crate::State, Builder) {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 2, &change));
    walter.receive_approval(40, "petra", 2, &sig);
    let payload = json!({"op": "add_note", "title": "after the cut"});
    walter.receive_proposed(41, Surface::Memory, payload.clone(), "peer");
    let post = ChainChange::Applied { proposal_id: 41, surface: Surface::Memory, payload };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 3, &post));
    walter.receive_approval(41, "petra", 3, &sig);
    walter.chain_sign_and_gossip_approval(41);
    assert_eq!(walter.chain.blocks.first().expect("anchor").height, 2, "the cut is the anchor");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    (walter, b)
}

/// A catch-up request whose top sample is the block at `height` of `b`.
fn report(b: &Builder, height: u64) -> WorkspaceEvent {
    let block = b.blocks.iter().find(|x| x.height == height).expect("a block");
    request(&[(height, block_hash(&b.republic_id, block))])
}

/// A catch-up request carrying exactly these samples.
fn request(samples: &[(u64, String)]) -> WorkspaceEvent {
    let top = samples.iter().map(|(h, _)| *h).max().unwrap_or(0);
    WorkspaceEvent::ChainRequest {
        from_height: top + 1,
        known: samples.iter().map(|(height, hash)| HeightHash { height: *height, hash: hash.clone() }).collect(),
    }
}

fn note(id: u64, title: &str) -> ChainChange {
    applied(id, json!({ "op": "add_note", "title": title }))
}

#[test]
fn f_is_the_anchor_when_no_seat_has_reported() {
    let (walter, _) = walter_at_three();
    assert_eq!(walter.final_height(), 0, "the genesis is the anchor");
    assert_eq!(walter.final_wait(), vec!["dora", "petra"]);
    assert!(walter.is_final(0));
    assert!(!walter.is_final(1));
}

/// After a cut the anchor is the cut block; a report of a pruned block
/// is no evidence and never pulls F below it.
#[test]
fn f_is_the_cut_after_a_checkpoint() {
    let (mut walter, b) = walter_after_a_cut();
    assert_eq!(walter.final_height(), 2);
    assert_eq!(walter.final_wait(), vec!["petra"]);
    wire(&mut walter, "petra", 1, report(&b, 1));
    assert_eq!(walter.final_height(), 2, "a pruned block proves nothing");
}

#[test]
fn f_rises_to_the_lowest_reported_on_branch_height() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 0, "dora has not reported");
    assert_eq!(walter.final_wait(), vec!["dora"]);
    wire(&mut walter, "dora", 1, report(&b, 2));
    assert_eq!(walter.final_height(), 2, "the lowest report");
    assert_eq!(walter.final_wait(), vec!["dora"]);
    assert!(walter.is_final(2));
    assert!(!walter.is_final(3));
    wire(&mut walter, "dora", 2, report(&b, 3));
    assert_eq!(walter.final_height(), 3, "everyone at my head");
    assert!(walter.final_wait().is_empty());
}

/// With no other seat, F is my own head: the head bounds F.
#[test]
fn a_lone_seat_finalizes_up_to_its_own_head() {
    let (mut walter, _) = walter_at_three();
    if let Some(r) = walter.replica.as_mut() {
        r.roster = vec!["walter".to_string()];
    }
    assert_eq!(walter.final_height(), 3);
    assert!(walter.final_wait().is_empty());
    assert!(!walter.is_final(4));
}

/// A report of a block this seat lacks is no evidence.
#[test]
fn a_report_above_my_head_is_not_recorded() {
    let (mut walter, mut b) = walter_at_three();
    b.commit_applied(4, &["petra", "dora"]);
    wire(&mut walter, "petra", 1, report(&b, 4));
    wire(&mut walter, "dora", 1, report(&b, 4));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3, "walter lags");
    assert_eq!(walter.final_height(), 0);
    wire(&mut walter, "petra", 2, report(&b, 3));
    wire(&mut walter, "dora", 2, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
}

/// A block a seat sent that applied here is its report.
#[test]
fn an_applied_block_records_its_sender() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=2 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let mut walter = chain_peer_3("walter", &b);
    b.commit_applied(3, &["petra", "dora"]);
    wire(&mut walter, "dora", 1, WorkspaceEvent::Committed(b.blocks[3].clone()));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    wire(&mut walter, "petra", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
}

/// A duplicate of a held block is its sender's report.
#[test]
fn a_duplicate_block_records_its_sender() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "dora", 1, WorkspaceEvent::Committed(b.blocks[3].clone()));
    wire(&mut walter, "petra", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert_eq!(walter.final_height(), 2);
}

/// A tip swap displaces the reported block: F falls to the shared prefix.
#[test]
fn a_tip_swap_lowers_f_to_the_shared_prefix() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=2 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (x, y) = (b.seal(3, note(3, "x"), &["petra", "walter"]), b.seal(3, note(4, "y"), &["petra", "dora"]));
    let rid = b.republic_id.clone();
    let (win, lose) = if block_hash(&rid, &x) < block_hash(&rid, &y) { (x, y) } else { (y, x) };
    let mut held = b.clone();
    held.push(lose);
    let mut walter = chain_peer_3("walter", &held);
    wire(&mut walter, "petra", 1, report(&held, 3));
    wire(&mut walter, "dora", 1, report(&held, 3));
    assert_eq!(walter.final_height(), 3);
    walter.receive_block_from("petra", win.clone());
    assert_eq!(walter.chain.blocks.last().map(|t| block_hash(&rid, t)), Some(block_hash(&rid, &win)), "swapped");
    assert_eq!(walter.final_height(), 2);
    assert_eq!(walter.final_wait(), vec!["dora", "petra"]);
}

/// The premise broken: a tip swap displaces the final block itself. The
/// reached F falls to the shared prefix, no lower, though no report holds it.
#[test]
fn a_displaced_final_block_lowers_the_reached_f_to_the_fork() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=2 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (x, y) = (b.seal(3, note(3, "x"), &["petra", "walter"]), b.seal(3, note(4, "y"), &["petra", "dora"]));
    let rid = b.republic_id.clone();
    let (win, lose) = if block_hash(&rid, &x) < block_hash(&rid, &y) { (x, y) } else { (y, x) };
    let mut held = b.clone();
    held.push(lose);
    let mut walter = chain_peer_3("walter", &held);
    wire(&mut walter, "petra", 1, report(&held, 3));
    wire(&mut walter, "dora", 1, report(&held, 3));
    assert_eq!(walter.final_height(), 3);
    walter.reset_peer_accept_window(&"petra".to_string());
    walter.reset_peer_accept_window(&"dora".to_string());
    walter.receive_block_from("petra", win);
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(3), "swapped");
    assert_eq!(walter.final_height(), 2, "the shared prefix stays final");
    assert_eq!(walter.final_wait(), vec!["dora", "petra"]);
}

/// A report naming a block never held is not promoted by a tip swap.
#[test]
fn a_tip_swap_drops_a_report_of_an_unheld_block() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=2 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (x, y) = (b.seal(3, note(3, "x"), &["petra", "walter"]), b.seal(3, note(4, "y"), &["petra", "dora"]));
    let rid = b.republic_id.clone();
    let (win, lose) = if block_hash(&rid, &x) < block_hash(&rid, &y) { (x, y) } else { (y, x) };
    let mut held = b.clone();
    held.push(lose);
    let mut walter = chain_peer_3("walter", &held);
    wire(&mut walter, "petra", 1, report(&held, 3));
    walter.chain.peer_on_branch.insert("dora".to_string(), (1, 3, "ef".repeat(32), 0));
    assert_eq!(walter.final_height(), 0);
    walter.receive_block_from("petra", win.clone());
    assert_eq!(walter.chain.blocks.last().map(|t| block_hash(&rid, t)), Some(block_hash(&rid, &win)), "swapped");
    assert_eq!(walter.final_height(), 0, "dora's report counts as none");
    assert!(!walter.chain.peer_on_branch.contains_key("dora"));
}

/// A report naming a block never held is not promoted by a replace.
#[test]
fn a_replace_drops_a_report_of_an_unheld_block() {
    let mut base = Builder::new(&SEATS, 2);
    base.commit_applied(1, &["petra", "walter"]);
    let (mut a, mut c) = (base.clone(), base.clone());
    for id in [2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    for id in [12, 13] {
        c.commit_applied(id, &["petra", "dora"]);
    }
    let mut walter = chain_peer_3("walter", &a);
    wire(&mut walter, "petra", 1, report(&a, 3));
    walter.chain.peer_on_branch.insert("dora".to_string(), (1, 3, "ef".repeat(32), 0));
    assert_eq!(walter.final_height(), 0);
    walter.adopt_chain(c.blocks.clone());
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(3), "replaced");
    assert_eq!(walter.final_height(), 0, "dora's report counts as none");
    assert!(!walter.chain.peer_on_branch.contains_key("dora"));
}

/// A deep re-base displaces the reported blocks: F falls below the fork.
#[test]
fn a_deep_rebase_lowers_f_below_the_fork() {
    let mut base = Builder::new(&SEATS, 2);
    base.commit_applied(1, &["petra", "walter"]);
    let (mut a, mut c) = (base.clone(), base.clone());
    for id in [2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    for id in [12, 13] {
        c.commit_applied(id, &["petra", "dora"]);
    }
    let rid = base.republic_id.clone();
    let (win, lose) = if block_hash(&rid, &a.blocks[2]) < block_hash(&rid, &c.blocks[2]) { (a, c) } else { (c, a) };
    let mut walter = chain_peer_3("walter", &lose);
    wire(&mut walter, "petra", 1, report(&lose, 3));
    wire(&mut walter, "dora", 1, report(&lose, 3));
    assert_eq!(walter.final_height(), 3);
    for blk in [&win.blocks[3], &win.blocks[2]] {
        walter.receive_block_from("petra", blk.clone());
    }
    assert_eq!(walter.chain.head.as_ref().map(|h| h.hash.clone()), Some(block_hash(&rid, &win.blocks[3])), "re-based");
    assert_eq!(walter.final_height(), 1);
}

/// A beacon whose sample at a held height is foreign lowers the seat's
/// report to its highest held sample below it.
#[test]
fn a_foreign_sample_in_a_beacon_lowers_the_report() {
    let (mut walter, b) = walter_at_three();
    let held = |h: u64| (h, block_hash(&b.republic_id, &b.blocks[usize::try_from(h).expect("small")]));
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    wire(&mut walter, "dora", 2, request(&[held(1), held(2), (3, "ab".repeat(32))]));
    assert_eq!(walter.on_branch_height("dora"), Some(2), "dora holds 2, not my 3");
    wire(&mut walter, "dora", 3, request(&[(2, "cd".repeat(32))]));
    assert_eq!(walter.on_branch_height("dora"), None, "no held sample below the foreign one");
    assert_eq!(walter.final_height(), 3, "the reached F stays");
}

/// L1: a removed report keeps its seq floor: a late, older `Committed`
/// frame does not re-create a report for a branch the seat has left.
#[test]
fn a_late_older_frame_does_not_revive_a_removed_report() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    wire(&mut walter, "dora", 3, request(&[(2, "cd".repeat(32))]));
    assert!(!walter.chain.peer_on_branch.contains_key("dora"), "removed by the cap");
    wire(&mut walter, "dora", 2, WorkspaceEvent::Committed(b.blocks[3].clone()));
    assert!(!walter.chain.peer_on_branch.contains_key("dora"), "an older frame revives nothing");
    assert_eq!(walter.final_height(), 0);
}

/// A recorded report naming a block no longer held (a path that replaced
/// blocks without capping, e.g. a blob re-anchor) counts as none.
#[test]
fn a_report_of_a_block_no_longer_held_counts_as_none() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    walter.chain.peer_on_branch.insert("dora".to_string(), (1, 2, "ef".repeat(32), 0));
    assert_eq!(walter.final_height(), 0);
    assert_eq!(walter.final_wait(), vec!["dora"]);
}

/// A seat merely ahead of me on my branch is not capped.
#[test]
fn a_seat_ahead_on_my_branch_keeps_its_report() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    let top = (3, block_hash(&b.republic_id, &b.blocks[3]));
    wire(&mut walter, "dora", 2, request(&[top, (5, "ab".repeat(32))]));
    assert_eq!(walter.final_height(), 3);
}

#[test]
fn a_seat_on_another_branch_stops_f_and_freezes_firing() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, request(&[(3, "ab".repeat(32))]));
    assert_eq!(walter.final_height(), 0, "a foreign head is no report");
    assert_eq!(walter.final_wait(), vec!["dora"]);

    // an on-branch report, then a newer block of another branch
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    let other = b.seal_on(4, &"cd".repeat(32), note(9, "other"), &["petra", "dora"]);
    wire(&mut walter, "dora", 2, WorkspaceEvent::Committed(other));
    assert!(walter.chain.diverged.contains_key("dora"));
    assert_eq!(walter.final_height(), 3, "a diverged seat takes back nothing reached");
    assert_eq!(walter.fire_height(), 0, "but nothing new fires while it is diverged");
    let mut b = b;
    b.commit_applied(4, &["petra", "walter"]);
    wire(&mut walter, "petra", 2, WorkspaceEvent::Committed(b.blocks[4].clone()));
    assert_eq!(walter.final_height(), 3, "a diverged seat holds F where it was");
    assert_eq!(walter.final_wait(), vec!["dora"]);
}

/// Field run v0.1.6: a restored device's new incarnation and its open
/// request from the genesis do not pull F below what this seat reached;
/// a block above it waits for the new device, whose fresh seq space counts.
#[test]
fn a_new_incarnation_keeps_f_and_holds_only_what_lies_above() {
    let (mut walter, mut b) = walter_at_three();
    wire(&mut walter, "petra", 5, report(&b, 3));
    wire(&mut walter, "dora", 5, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    walter.reset_peer_accept_window(&"dora".to_string());
    assert_eq!(walter.final_height(), 3, "the new incarnation takes nothing back");
    assert!(walter.final_wait().is_empty());
    assert_eq!(walter.fire_height(), 0, "firing waits for the new device's report");
    wire(&mut walter, "dora", 1, report(&b, 0));
    assert_eq!(walter.final_height(), 3, "an open from the genesis takes nothing back");
    b.commit_applied(4, &["petra", "walter"]);
    wire(&mut walter, "petra", 6, WorkspaceEvent::Committed(b.blocks[4].clone()));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 4);
    assert_eq!(walter.final_height(), 3, "the block above waits for the new device");
    assert_eq!(walter.final_wait(), vec!["dora"]);
    wire(&mut walter, "dora", 2, report(&b, 4));
    assert_eq!(walter.final_height(), 4, "the new device's seq 2 counts below the old device's 5");
}

/// A foreign sample or a diverged seat refuses to advance F; neither
/// takes back what F reached.
#[test]
fn another_branch_stops_f_but_does_not_lower_it() {
    let (mut walter, mut b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    wire(&mut walter, "dora", 2, request(&[(2, "cd".repeat(32))]));
    assert!(walter.on_branch_height("dora").is_none(), "the report is capped");
    assert_eq!(walter.final_height(), 3);
    b.commit_applied(4, &["petra", "walter"]);
    wire(&mut walter, "petra", 2, WorkspaceEvent::Committed(b.blocks[4].clone()));
    assert_eq!(walter.final_height(), 3, "no advance past the seat on another branch");
    assert_eq!(walter.final_wait(), vec!["dora"]);
}

/// The reached F is persisted: a reopen with every peer silent neither
/// lowers it nor lists an effect below it again.
#[test]
fn a_reopen_keeps_the_reached_f() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &SEATS);
    wire(&mut walter, "petra", 1, report(&b, 2));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 2);
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    assert_eq!(back.chain.head.as_ref().expect("head").height, 3);
    assert_eq!(back.final_height(), 2, "kept across the restart");
    assert_eq!(back.final_wait(), vec!["dora", "petra"], "above it, both are owed again");
}

#[test]
fn status_carries_f_and_its_wait() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 2));
    let sync = walter.chain_sync();
    assert_eq!(sync.final_height, 0);
    assert_eq!(sync.final_wait, vec!["dora"]);
    wire(&mut walter, "dora", 1, report(&b, 3));
    let sync = walter.chain_sync();
    assert_eq!(sync.final_height, 2);
    assert_eq!(sync.final_wait, vec!["petra"]);
}

/// Across a real cut: a decision below the anchor is final and pruned,
/// one above it is held at its height, an unknown one is absent.
#[test]
fn an_applied_decision_is_found_across_a_cut() {
    let (walter, _) = walter_after_a_cut();
    assert_eq!(walter.applied_at(1), AppliedAt::BelowAnchor);
    assert_eq!(walter.applied_at(41), AppliedAt::Held(3));
    assert_eq!(walter.applied_at(999), AppliedAt::Absent);
}

/// The reached F on disk after a reopen: read before the stored one was
/// loaded, F must not write over it.
#[test]
fn a_reopen_leaves_the_stored_reached_f_on_disk() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &SEATS);
    wire(&mut walter, "petra", 1, report(&b, 2));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 2);
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    assert_eq!(back.final_height(), 2);
    back.final_loaded.set(false);
    back.final_reached.borrow_mut().take();
    assert_eq!(back.final_height(), 0, "an early reader sees no reports");
    if let Some(active) = &back.active {
        active.handle.clone().close(None);
    }
    drop(back);
    let (opened, _) = molt_storage::open_workspace(&dir).expect("reopen");
    assert_eq!(opened.read_transport_state().final_reached, 2, "the stored F stays on disk");
}

/// The head reports this seat recorded for the wire, by top sample.
fn head_reports(st: &crate::State) -> Vec<u64> {
    st.chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match &e.body {
            WorkspaceEvent::ChainRequest { known, .. } => known.iter().map(|k| k.height).max(),
            _ => None,
        })
        .collect()
}

/// Walter at three, its clock at `t`, the beacon armed, the outbox empty.
fn walter_ticking(t: u64) -> (crate::State, Builder) {
    let (mut walter, b) = walter_at_three();
    walter.presence.clock_override = Some(t);
    walter.chain_heal_tick();
    walter.chain.lock.outbox.clear();
    (walter, b)
}

fn tick_at(st: &mut crate::State, t: u64) {
    st.presence.clock_override = Some(t);
    st.chain_heal_tick();
}

/// A peer's block moves the head: this seat states it within seconds,
/// not a beacon round later.
#[test]
fn a_head_moved_by_a_peer_block_is_reported_within_seconds() {
    let (mut walter, mut b) = walter_ticking(1_000);
    b.commit_applied(4, &["petra", "dora"]);
    wire(&mut walter, "petra", 1, WorkspaceEvent::Committed(b.blocks[4].clone()));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 4);
    tick_at(&mut walter, 1_001);
    assert!(head_reports(&walter).is_empty(), "debounced");
    for t in 1_002..=1_010 {
        tick_at(&mut walter, t);
    }
    assert_eq!(head_reports(&walter), vec![4], "one report of the new head");
    assert_eq!(report_froms(&walter), vec![6], "a statement, not a request");
}

/// A burst of blocks yields one report, naming the last head.
#[test]
fn a_burst_of_blocks_is_reported_once() {
    let (mut walter, mut b) = walter_ticking(1_000);
    for id in 4..=8u64 {
        b.commit_applied(id, &["petra", "dora"]);
        let t = 1_000 + (id - 4) / 2;
        walter.presence.clock_override = Some(t);
        let block = b.blocks.last().expect("sealed").clone();
        wire(&mut walter, "petra", id, WorkspaceEvent::Committed(block));
        tick_at(&mut walter, t);
    }
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 8);
    for t in 1_003..=1_020 {
        tick_at(&mut walter, t);
    }
    assert_eq!(head_reports(&walter), vec![8]);
}

/// A head report as a seat states it: its samples, asking from top+2.
fn statement(b: &Builder, height: u64) -> WorkspaceEvent {
    let block = b.blocks.iter().find(|x| x.height == height).expect("a block");
    WorkspaceEvent::ChainRequest {
        from_height: height + 2,
        known: vec![HeightHash { height, hash: block_hash(&b.republic_id, block) }],
    }
}

/// A report received moves no head and is answered by none.
#[test]
fn a_received_report_triggers_no_report() {
    let (mut walter, b) = walter_ticking(1_000);
    wire(&mut walter, "petra", 1, statement(&b, 3));
    wire(&mut walter, "dora", 1, statement(&b, 3));
    for t in 1_001..=1_020 {
        tick_at(&mut walter, t);
    }
    assert!(head_reports(&walter).is_empty());
}

/// An evicted seat states nothing early.
#[test]
fn an_evicted_seat_sends_no_early_report() {
    let (mut walter, mut b) = walter_ticking(1_000);
    walter.delivery.evicted = true;
    b.commit_applied(4, &["petra", "dora"]);
    wire(&mut walter, "petra", 1, WorkspaceEvent::Committed(b.blocks[4].clone()));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 4);
    for t in 1_001..=1_020 {
        tick_at(&mut walter, t);
    }
    assert!(head_reports(&walter).is_empty());
}

/// A seat that sealed and broadcast the block has stated its head.
#[test]
fn an_own_seal_needs_no_report() {
    let (mut walter, b) = walter_after_a_cut();
    walter.presence.clock_override = Some(5_000);
    walter.chain_heal_tick();
    walter.chain.lock.outbox.clear();
    let payload = json!({"op": "add_note", "title": "sealed here"});
    walter.receive_proposed(42, Surface::Memory, payload.clone(), "peer");
    let change = ChainChange::Applied { proposal_id: 42, surface: Surface::Memory, payload };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 4, &change));
    walter.receive_approval(42, "petra", 4, &sig);
    walter.chain_sign_and_gossip_approval(42);
    for t in 5_001..=5_020 {
        tick_at(&mut walter, t);
    }
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 4, "sealed");
    assert!(head_reports(&walter).is_empty());
}

/// The `from_height` of every head report this seat recorded.
fn report_froms(st: &crate::State) -> Vec<u64> {
    st.chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match &e.body {
            WorkspaceEvent::ChainRequest { from_height, .. } => Some(*from_height),
            _ => None,
        })
        .collect()
}

fn committed_sent(st: &crate::State) -> usize {
    st.chain.lock.outbox.iter().filter(|e| matches!(e.body, WorkspaceEvent::Committed(_))).count()
}

/// An open's catch-up request: its samples, asking from its top.
fn open_request(b: &Builder, height: u64) -> WorkspaceEvent {
    let block = b.blocks.iter().find(|x| x.height == height).expect("a block");
    WorkspaceEvent::ChainRequest {
        from_height: height,
        known: vec![HeightHash { height, hash: block_hash(&b.republic_id, block) }],
    }
}

/// A level peer answers an open's request at once, a second one when the
/// ten-second window ends - never dropped, never faster.
#[test]
fn an_open_request_is_answered_and_never_dropped() {
    let (mut walter, b) = walter_ticking(1_000);
    wire(&mut walter, "petra", 1, open_request(&b, 3));
    assert_eq!(report_froms(&walter), vec![5], "answered with its head");
    walter.presence.clock_override = Some(1_004);
    wire(&mut walter, "dora", 1, open_request(&b, 3));
    wire(&mut walter, "petra", 2, open_request(&b, 3));
    for t in 1_005..1_010 {
        tick_at(&mut walter, t);
    }
    assert_eq!(report_froms(&walter), vec![5], "inside the window");
    tick_at(&mut walter, 1_010);
    assert_eq!(report_froms(&walter), vec![5, 5], "one answer covers both");
    for t in 1_011..1_040 {
        tick_at(&mut walter, t);
    }
    assert_eq!(report_froms(&walter), vec![5, 5]);
}

/// Beacons and statements are not the open's form: answered by none.
#[test]
fn a_beacon_or_a_statement_is_not_answered() {
    let (mut walter, b) = walter_ticking(1_000);
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, statement(&b, 3));
    for t in 1_001..1_030 {
        tick_at(&mut walter, t);
    }
    assert!(head_reports(&walter).is_empty());
    assert!(walter.final_wait().is_empty(), "both still count as reports");
}

/// Two level seats over a simulated minute: the open request, one answer.
#[test]
fn two_level_seats_exchange_one_request_and_one_answer() {
    let (mut walter, b) = walter_ticking(1_000);
    let mut petra = chain_peer_3("petra", &b);
    petra.presence.clock_override = Some(1_000);
    petra.chain_heal_tick();
    petra.chain.lock.outbox.clear();
    petra.request_catchup_on_open();
    let (mut seq_w, mut seq_p, mut frames) = (0u64, 0u64, 0usize);
    for t in 1_000..1_060 {
        let out_p: Vec<_> = std::mem::take(&mut petra.chain.lock.outbox);
        let out_w: Vec<_> = std::mem::take(&mut walter.chain.lock.outbox);
        for e in out_p.into_iter().filter(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. })) {
            frames += 1;
            seq_p += 1;
            wire(&mut walter, "petra", seq_p, e.body);
        }
        for e in out_w.into_iter().filter(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. })) {
            frames += 1;
            seq_w += 1;
            wire(&mut petra, "walter", seq_w, e.body);
        }
        tick_at(&mut walter, t);
        tick_at(&mut petra, t);
    }
    assert_eq!(frames, 2, "petra's request and walter's answer");
    assert!(!petra.final_wait().iter().any(|s| s == "walter"), "the answer counts at petra");
}

/// An evicted seat answers nothing, now or when the window ends.
#[test]
fn an_evicted_seat_does_not_answer() {
    let (mut walter, b) = walter_ticking(1_000);
    walter.delivery.evicted = true;
    wire(&mut walter, "petra", 1, open_request(&b, 3));
    for t in 1_001..1_030 {
        tick_at(&mut walter, t);
    }
    assert!(head_reports(&walter).is_empty());
}

/// A server holding none of the samples serves a statement like a
/// request: from the top sample's next height, not two past it.
#[test]
fn a_statement_with_no_held_sample_is_served_from_the_next_height() {
    let (mut walter, _) = walter_ticking(1_000);
    let foreign = WorkspaceEvent::ChainRequest {
        from_height: 4,
        known: vec![HeightHash { height: 2, hash: "ab".repeat(32) }],
    };
    wire(&mut walter, "petra", 1, foreign);
    assert_eq!(committed_sent(&walter), 1, "block 3 served");
}

/// What an older build serves an open's request it holds no sample of is
/// its block at the top; a duplicate of a held block is dropped quietly.
#[test]
fn a_served_duplicate_of_the_head_is_dropped_quietly() {
    let (mut walter, b) = walter_ticking(1_000);
    wire(&mut walter, "petra", 1, WorkspaceEvent::Committed(b.blocks[3].clone()));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    assert!(walter.chain.diverged.is_empty());
    assert!(walter.chain.fork_candidates.is_empty());
    assert!(walter.session.notice.is_empty(), "{}", walter.session.notice);
    assert_eq!(walter.chain_sync().fork_decisions, 0);
}

/// A head that moves while the chain is not settled is stated only once
/// it settles: a catch-up open, a buffered block, a fork candidate.
type Unsettle = fn(&mut crate::State, &Builder);

#[test]
fn no_early_report_while_catching_up() {
    let cases: [(&str, Unsettle); 3] = [
        ("catchup", |st, _| st.chain.catchup_from = Some(10)),
        ("pending", |st, b| {
            st.chain.pending_blocks.insert(9, b.blocks[1].clone());
        }),
        ("unsettled", |st, b| {
            st.chain.fork_candidates.insert(9, b.blocks[1].clone());
        }),
    ];
    for (name, unsettle) in cases {
        let (mut walter, mut b) = walter_ticking(1_000);
        b.commit_applied(4, &["petra", "dora"]);
        wire(&mut walter, "petra", 1, WorkspaceEvent::Committed(b.blocks[4].clone()));
        unsettle(&mut walter, &b);
        for t in 1_001..=1_020 {
            tick_at(&mut walter, t);
        }
        assert!(report_froms(&walter).is_empty(), "{name}: held back");
        walter.chain.catchup_from = None;
        walter.chain.pending_blocks.clear();
        walter.chain.fork_candidates.clear();
        tick_at(&mut walter, 1_021);
        assert_eq!(report_froms(&walter), vec![6], "{name}: stated once it settles");
    }
}

/// A peer that serves blocks states its head with them, nothing extra.
#[test]
fn a_serving_peer_sends_no_extra_report() {
    let (mut walter, b) = walter_ticking(1_000);
    wire(&mut walter, "petra", 1, report(&b, 2));
    assert_eq!(committed_sent(&walter), 1, "block 3 served");
    assert!(report_froms(&walter).is_empty());
}

/// A seat ahead of an early reporter re-serves the gap at most once per
/// 30 s per peer: a minute of reports every 3 s costs two serves.
#[test]
fn early_reports_to_a_seat_ahead_are_served_once_per_debounce() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=8 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let mut petra = chain_peer_3("petra", &b);
    petra.presence.clock_override = Some(1_000);
    petra.chain_heal_tick();
    petra.chain.lock.outbox.clear();
    for (i, t) in (1_000..1_060).step_by(3).enumerate() {
        petra.presence.clock_override = Some(t);
        wire(&mut petra, "walter", u64::try_from(i + 1).expect("small"), report(&b, 6));
    }
    assert_eq!(committed_sent(&petra), 4, "blocks 7 and 8, twice");
    assert!(report_froms(&petra).is_empty(), "a serving seat adds no report");
}

/// `st`'s held block at `height` as a sample.
fn held_sample(st: &crate::State, height: u64) -> HeightHash {
    let block = st.chain.blocks.iter().find(|x| x.height == height).expect("a held block");
    HeightHash { height, hash: st.block_id_of(block) }
}

/// The responder's own seal states only a `Holds` claim: an owed answer
/// still goes out when its window ends.
#[test]
fn an_own_seal_does_not_cancel_an_owed_answer() {
    let (mut walter, b) = walter_after_a_cut();
    walter.presence.clock_override = Some(5_000);
    walter.chain_heal_tick();
    walter.chain.lock.outbox.clear();
    let ask = WorkspaceEvent::ChainRequest { from_height: 3, known: vec![held_sample(&walter, 3)] };
    wire(&mut walter, "petra", 1, ask.clone());
    assert_eq!(report_froms(&walter), vec![5], "answered at once");
    walter.presence.clock_override = Some(5_004);
    wire(&mut walter, "petra", 2, ask);
    let payload = json!({"op": "add_note", "title": "sealed here"});
    walter.receive_proposed(42, Surface::Memory, payload.clone(), "peer");
    let change = ChainChange::Applied { proposal_id: 42, surface: Surface::Memory, payload };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 4, &change));
    walter.receive_approval(42, "petra", 4, &sig);
    walter.chain_sign_and_gossip_approval(42);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 4, "sealed");
    for t in 5_005..=5_012 {
        tick_at(&mut walter, t);
    }
    assert_eq!(report_froms(&walter), vec![5, 6], "the owed answer, naming the new head");
}

/// A heal retry from a candidate at head+1 would ask from the head - the
/// open's form; it asks one lower, still covering the head's block.
#[test]
fn a_heal_retry_is_never_in_the_open_form() {
    let (mut walter, b) = walter_ticking(1_000);
    let cand = b.seal(4, note(9, "other"), &["petra", "dora"]);
    walter.chain.fork_candidates.insert(4, cand);
    for t in 1_001..=1_070 {
        tick_at(&mut walter, t);
    }
    let asks: Vec<(u64, u64)> = walter
        .chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match &e.body {
            WorkspaceEvent::ChainRequest { from_height, known } => known.iter().map(|k| k.height).max().map(|t| (*from_height, t)),
            _ => None,
        })
        .collect();
    assert_eq!(asks, vec![(2, 3)], "the retry from below the head");
}

/// The open's form asking from the anchor - 1 with no held sample is
/// served like a request: the suffix from the anchor, no blob.
#[test]
fn an_open_request_below_the_anchor_gets_no_blob() {
    let (mut walter, _) = walter_after_a_cut();
    walter.presence.clock_override = Some(5_000);
    walter.chain.lock.outbox.clear();
    let ask = WorkspaceEvent::ChainRequest { from_height: 1, known: vec![HeightHash { height: 1, hash: "ab".repeat(32) }] };
    wire(&mut walter, "petra", 1, ask);
    let blob = walter
        .chain
        .lock
        .outbox
        .iter()
        .filter(|e| matches!(e.body, WorkspaceEvent::CheckpointServed { .. } | WorkspaceEvent::CheckpointServedPart { .. }))
        .count();
    assert_eq!(blob, 0, "no blob fan-out");
    assert_eq!(committed_sent(&walter), 2, "the anchor and the block above it");
}

/// A rejoin whose catch-up mark already stands still sends the open's
/// request, so level peers answer.
#[test]
fn the_open_request_goes_out_with_a_catch_up_mark_standing() {
    let (mut walter, _) = walter_ticking(1_000);
    walter.chain.catchup_from = Some(4);
    walter.request_catchup_on_open();
    assert_eq!(report_froms(&walter), vec![3]);
}

/// M3: with `F` at the head nothing can wait; the list is empty without
/// entering the vault part.
#[test]
fn with_f_at_the_head_no_effect_part_runs() {
    use crate::effects::test_hooks::VAULT_PART;
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    VAULT_PART.with(|c| c.set(0));
    assert!(walter.effects_waiting().is_empty());
    assert!(walter.effects_wait().is_none());
    walter.effects_tick();
    assert_eq!(VAULT_PART.with(std::cell::Cell::get), 0, "the vault part never ran");
}

/// M3: one session read computes `F` once, however many parts ask for it.
#[test]
fn a_session_read_computes_f_once() {
    use crate::effects::test_hooks::FINALITY_RUNS;
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 0, "dora silent");
    FINALITY_RUNS.with(|c| c.set(0));
    let _ = walter.effects_wait();
    assert_eq!(FINALITY_RUNS.with(std::cell::Cell::get), 1);
}

/// M3 timing (not a pin): the 1 s tick and a session read over ~300
/// applied blocks with a ~70 KB image block at the head. Run with
/// `--ignored --nocapture`.
#[test]
#[ignore = "timing only"]
fn effects_tick_cost_over_a_long_chain() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=300 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let change = ChainChange::Applied {
        proposal_id: 301,
        surface: Surface::Organization,
        payload: json!({"op": "set_image", "bytes_b64": "QUJD".repeat(17_500)}),
    };
    b.commit(change, &["petra", "walter"]);
    let mut walter = chain_peer_3("walter", &b);
    let head = u64::try_from(b.blocks.len() - 1).expect("small");
    wire(&mut walter, "petra", 1, report(&b, head));
    let time = |walter: &mut crate::State, label: &str| {
        let start = std::time::Instant::now();
        for _ in 0..200 {
            walter.effects_seen = (u64::MAX, 0, false);
            walter.effects_tick();
            let _ = walter.effects_wait();
        }
        println!("{label}: {:?} per tick+read", start.elapsed() / 200);
    };
    time(&mut walter, "F < head (dora silent)");
    wire(&mut walter, "dora", 1, report(&b, head));
    assert_eq!(walter.final_height(), head);
    time(&mut walter, "F == head");
}
