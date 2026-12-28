// SPDX-License-Identifier: GPL-3.0-or-later

//! N3: an old device stops on a sealed restore of its own seat that it
//! learns by catch-up; a displacement lifts the stop once it is final.

use crate::chain::test_support::{genesis_seat, propose, wire, Builder};
use molt_core::{
    ChainBlock, ChainChange, ChannelRef, Command, HeightHash, MembershipOp, MoltError, ProposalId, Surface,
    WorkspaceEvent,
};
use serde_json::json;

/// Dora's founding device key (seat index 2 of the keyed builder).
fn old_device() -> zeroize::Zeroizing<Vec<u8>> {
    let (entropy, npk, _) = Builder::seat_keys(2);
    let (sk, pk) = molt_net::nostr_identity(&entropy, "t");
    assert_eq!(pk, npk, "the founding anchor is this device's key");
    zeroize::Zeroizing::new(sk.to_vec())
}

/// A device key from `seed`: `(secret, anchor)`.
fn device(seed: u8) -> (zeroize::Zeroizing<Vec<u8>>, String) {
    let (sk, pk) = molt_net::nostr_identity(&[seed; 32], "t");
    (zeroize::Zeroizing::new(sk.to_vec()), pk)
}

/// The key a restore by link brings.
fn new_device() -> (zeroize::Zeroizing<Vec<u8>>, String) {
    device(9)
}

fn on_device(st: &mut crate::State, sk: zeroize::Zeroizing<Vec<u8>>) {
    st.nostr = Some(crate::NostrTransport { sk, relays: vec!["ws://relay.example".to_string()], rotation_seed: [0u8; 32] });
}

fn restore_of_dora(b: &Builder, npk: &str) -> ChainChange {
    ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk.to_string()),
        relays: Vec::new(),
        consent: None,
    }
}

/// Dora's old device with its own card open (its signature stands at 1);
/// the founding builder, and the builder with dora's restore sealed at 1.
fn old_device_with_open_card() -> (Builder, Builder, crate::State, u64) {
    let base = Builder::new_with_features(&["petra", "walter", "dora"], 2, &["memory"], true);
    let mut st = genesis_seat("dora", &base, base.blocks.clone());
    on_device(&mut st, old_device());
    let id = propose(&mut st, Surface::Memory, json!({ "op": "add_note", "title": "one" }));
    assert!(st.own_signature_stands(id), "dora co-signed its own card at 1");
    let mut restored = base.clone();
    restored.commit(restore_of_dora(&base, &new_device().1), &["petra", "walter"]);
    (base, restored, st, id)
}

/// The restore reaches the old device by catch-up, not by a re-key merge.
fn learn_restore(st: &mut crate::State, restored: &Builder) {
    wire(st, "petra", 10, WorkspaceEvent::Committed(restored.blocks[1].clone()));
    assert_eq!(st.chain.head.as_ref().expect("head").height, 1, "the restore applied");
}

fn chat() -> Command {
    Command::Chat { body: "hi".to_string(), quote: None, channel: ChannelRef::Group }
}

/// A decision at `height` sealed by petra and walter that beats `than`.
fn lower_contender(base: &Builder, height: u64, than: &ChainBlock) -> ChainBlock {
    let than = crate::chain::block_hash(&base.republic_id, than);
    (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied {
                proposal_id: 900 + i,
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "id": i }),
            };
            base.seal(height, change, &["petra", "walter"])
        })
        .find(|c| crate::chain::block_hash(&base.republic_id, c) < than)
        .expect("a lower contender")
}

/// `from` reports this seat's head as its own: the head becomes final
/// once both peers did, then the beat runs.
fn report_head(st: &mut crate::State, from: &str, seq: u64) {
    let head = st.chain.head.clone().expect("head");
    let known = vec![HeightHash { height: head.height, hash: head.hash.clone() }];
    wire(st, from, seq, WorkspaceEvent::chain_request(head.height + 1, known));
}

fn finalize_head(st: &mut crate::State, seq: u64) {
    report_head(st, "petra", seq);
    report_head(st, "walter", seq + 1);
    assert_eq!(st.final_height(), st.chain.head.as_ref().expect("head").height, "the head is final");
    st.cmd_net_delivery_tick().expect("beat");
}

/// **N3:** a restore of its own seat that the old device learns by
/// catch-up stops it: notice, status, no command that publishes, its
/// standing approval is not re-signed, and peers' signatures do not make
/// it seal.
#[test]
fn an_old_device_stops_on_its_own_restore_learned_by_catch_up() {
    let (_, restored, mut st, id) = old_device_with_open_card();
    assert!(!st.seat_restored_elsewhere());
    learn_restore(&mut st, &restored);
    assert!(st.seat_restored_elsewhere());
    assert_eq!(st.session.notice, "seat-restored-elsewhere");
    assert!(st.status().restored_elsewhere, "status names it");
    assert!(!st.status().evicted, "not the final eviction");
    assert!(!st.own_signature_stands(id), "the standing approval is not re-signed at 2");
    let mine_at_2 = st
        .chain
        .pending_sigs
        .get(&id)
        .is_some_and(|p| p.height == 2 && p.sigs.iter().any(|a| a.member == "dora"));
    assert!(!mine_at_2, "no signature of dora at 2");
    assert!(st.sign_blocker(id).is_some(), "the signing gate is closed");
    for cmd in [chat(), Command::Approve { proposal: ProposalId(id), note: None }, Command::ProposeCheckpoint] {
        let what = format!("{cmd:?}");
        assert!(matches!(st.handle(cmd), Err(MoltError::SeatRestoredElsewhere)), "{what} refused");
    }
    assert_eq!(MoltError::SeatRestoredElsewhere.to_string(), "seat restored on another device");
    // the peers' signatures at 2 complete the card: this device seals nothing
    let change = ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload: st.proposals[&id].payload.clone() };
    let bytes = st.signing_bytes_at(2, &change);
    // no seal pacing round in the way
    st.presence.clock_override = Some(10_000);
    st.chain.head_moved_at = 0;
    for m in ["petra", "walter"] {
        st.receive_approval(id, m, 2, &molt_storage::identity_sign(restored.key(m), &bytes));
    }
    assert_eq!(st.chain.head.as_ref().expect("head").height, 1, "no seal from a stopped device");
}

/// The restored device holds the working anchor: it does not stop.
#[test]
fn the_restored_device_does_not_stop() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut st = genesis_seat("dora", &restored, restored.blocks.clone());
    on_device(&mut st, new_device().0);
    assert!(!st.seat_restored_elsewhere());
    assert!(!st.seat_stopped());
    let id = propose(&mut st, Surface::Memory, json!({ "op": "add_note", "title": "two" }));
    assert!(st.own_signature_stands(id), "it signs at 2");
}

/// A restore displaced by a fork gives the old device its seat back -
/// once the displacing block is final, not before.
#[test]
fn a_displaced_restore_lets_the_old_device_act_again_once_final() {
    let (base, restored, mut st, id) = old_device_with_open_card();
    learn_restore(&mut st, &restored);
    let other = lower_contender(&base, 1, &restored.blocks[1]);
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(other.clone()));
    assert_eq!(st.chain.blocks[1].change, other.change, "the restore lost its height");
    st.cmd_net_delivery_tick().expect("beat");
    assert!(st.seat_stopped(), "not final yet: still stopped");
    assert!(!st.own_signature_stands(id));
    assert!(matches!(st.handle(chat()), Err(MoltError::SeatRestoredElsewhere)));
    finalize_head(&mut st, 20);
    assert!(!st.seat_restored_elsewhere());
    assert!(!st.seat_stopped());
    assert!(st.session.notice.is_empty(), "notice cleared: {:?}", st.session.notice);
    assert!(!st.status().restored_elsewhere);
    assert!(st.own_signature_stands(id), "the standing approval signs at 2");
    assert!(!matches!(st.handle(chat()), Err(MoltError::SeatRestoredElsewhere)));
}

/// Displaced, then sealed again before the displacement is final: the old
/// device never comes back, and says so once.
#[test]
fn a_restore_resealed_before_final_never_lifts_the_stop() {
    let (base, restored, mut st, id) = old_device_with_open_card();
    learn_restore(&mut st, &restored);
    st.session.notice.clear();
    let other = lower_contender(&base, 1, &restored.blocks[1]);
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(other.clone()));
    st.cmd_net_delivery_tick().expect("beat");
    assert!(st.seat_stopped());
    let mut resealed = base.clone();
    resealed.push(other);
    let again = resealed.commit(restore_of_dora(&base, &new_device().1), &["petra", "walter"]);
    wire(&mut st, "petra", 12, WorkspaceEvent::Committed(again));
    assert_eq!(st.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2");
    finalize_head(&mut st, 20);
    assert!(st.seat_stopped(), "never lifted");
    assert!(st.delivery.restored_elsewhere, "no exit edge");
    assert!(st.session.notice.is_empty(), "no second notice: {:?}", st.session.notice);
    assert!(!st.own_signature_stands(id));
}

/// The C.10 shape: an earlier restore holds the anchor and this device's
/// own restore is displaced. It never was final here: it does not stop.
#[test]
fn a_restored_device_whose_restore_is_displaced_does_not_stop() {
    let base = Builder::new_with_features(&["petra", "walter", "dora"], 2, &["memory"], true);
    let mut earlier = base.clone();
    earlier.commit(restore_of_dora(&base, &device(8).1), &["petra", "walter"]);
    let mut mine = earlier.clone();
    mine.commit(restore_of_dora(&base, &new_device().1), &["petra", "walter"]);
    let mut st = genesis_seat("dora", &mine, mine.blocks.clone());
    on_device(&mut st, new_device().0);
    assert!(!st.seat_stopped(), "this device holds the anchor");
    let other = lower_contender(&earlier, 2, &mine.blocks[2]);
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(other.clone()));
    assert_eq!(st.chain.blocks[2].change, other.change, "its restore lost its height");
    st.cmd_net_delivery_tick().expect("beat");
    assert_ne!(st.working_nostr_pk("dora"), new_device().1, "the earlier device holds the anchor");
    assert!(!st.seat_restored_elsewhere(), "never final here: no stop");
}

/// Nothing but the latch is stored: a restart derives the stop again.
#[test]
fn a_restart_derives_the_stop_again() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut back = genesis_seat("dora", &restored, restored.blocks.clone());
    on_device(&mut back, old_device());
    back.note_seat_restored_at_open();
    assert!(back.seat_stopped());
    assert_eq!(back.session.notice, "seat-restored-elsewhere");
    assert!(matches!(back.handle(chat()), Err(MoltError::SeatRestoredElsewhere)));
}

/// A seat without a Nostr transport has no device anchor: N3 does not
/// apply, only the MLS eviction stops it.
#[test]
fn a_seat_without_a_transport_key_never_stops_by_the_chain() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut st = genesis_seat("dora", &restored, restored.blocks.clone());
    st.note_seat_restored_at_open();
    assert!(!st.seat_restored_elsewhere());
    assert!(st.session.notice.is_empty());
}

/// A device whose MLS leaf was removed stays evicted when the restore is
/// displaced, even once final: that eviction is final.
#[test]
fn a_removed_leaf_stays_evicted_after_a_displacement() {
    let (base, restored, mut st, id) = old_device_with_open_card();
    learn_restore(&mut st, &restored);
    st.delivery.evicted = true;
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(lower_contender(&base, 1, &restored.blocks[1])));
    finalize_head(&mut st, 20);
    assert!(!st.seat_restored_elsewhere(), "the chain anchors this device again");
    assert!(st.seat_stopped(), "the leaf is gone");
    assert!(st.sign_blocker(id).is_some());
    assert!(!st.own_signature_stands(id));
    assert!(matches!(st.handle(chat()), Err(MoltError::SeatEvicted)));
}

/// The final eviction keeps its notice when the restore is noticed later.
#[test]
fn a_restore_learned_after_the_eviction_keeps_its_notice() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let _guard = rt.enter();
    let (_, restored, mut st, _) = old_device_with_open_card();
    st.enter_evicted("petra");
    assert_eq!(st.session.notice, "seat-evicted");
    learn_restore(&mut st, &restored);
    assert!(st.delivery.restored_elsewhere);
    assert_eq!(st.session.notice, "seat-evicted");
}

/// The old device seals its own restore: it stops before the block or
/// anything else goes out.
#[test]
fn an_old_device_that_seals_its_own_restore_stops_at_once() {
    let (_, restored, mut st, _) = old_device_with_open_card();
    st.adopt_committed_block(restored.blocks[1].clone(), 0);
    assert_eq!(st.chain.head.as_ref().expect("head").height, 1);
    assert!(st.delivery.restored_elsewhere, "the edge fired with the seal");
    assert_eq!(st.session.notice, "seat-restored-elsewhere");
}

/// A stopped device spends the links it minted and answers a rejoiner
/// with no restore of its own.
#[test]
fn a_stopped_device_spends_its_links_and_restores_nobody() {
    let (_, restored, mut st, _) = old_device_with_open_card();
    st.recovery.tickets.insert("t1".to_string(), "petra".to_string());
    learn_restore(&mut st, &restored);
    assert!(st.recovery.tickets.is_empty(), "the minted link is spent");
    let cards = st.proposals.len();
    st.cmd_net_recover_requested(
        "petra".to_string(),
        restored.pk("petra"),
        "00".to_string(),
        "t1".to_string(),
        String::new(),
        String::new(),
        Vec::new(),
        String::new(),
        String::new(),
        String::new(),
        (false, 0, Vec::new()),
        None,
    )
    .expect("ack");
    assert!(st.recovery.pending.is_empty(), "nothing to re-key");
    assert_eq!(st.proposals.len(), cards, "nothing proposed");
}

/// D1 restored, then restored again to D2, then a cut prunes both
/// blocks: D1 stays stopped (the latch), here and on a fresh copy that
/// catches up from the blob.
#[test]
fn a_cut_keeps_an_old_restored_device_stopped() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (d1_sk, d1) = device(5);
    b.commit(restore_of_dora(&b, &d1), &["petra", "walter"]);
    let mut st = genesis_seat("dora", &b, b.blocks.clone());
    on_device(&mut st, d1_sk.clone());
    finalize_head(&mut st, 10);
    assert!(!st.seat_stopped(), "D1 holds the anchor");
    assert_eq!(st.delivery.anchor_final, d1, "its restore is final here: latched");
    let r2 = b.commit(restore_of_dora(&b, &device(6).1), &["petra", "walter"]);
    wire(&mut st, "petra", 20, WorkspaceEvent::Committed(r2));
    assert!(st.seat_stopped(), "restored again: D1 stops");
    let state = crate::chain::checkpoint_state(&b.blocks, 2).expect("state");
    let cut = ChainChange::Checkpoint { upto: 2, state_hash: crate::chain::checkpoint_state_hash(&state) };
    let cut = b.commit(cut, &["petra", "walter"]);
    wire(&mut st, "petra", 21, WorkspaceEvent::Committed(cut));
    assert_eq!(st.chain.blocks.first().expect("anchor").height, 3, "the cut pruned both restores");
    st.cmd_net_delivery_tick().expect("beat");
    assert!(st.seat_stopped(), "the cut does not un-stop D1");
    // a fresh copy from the blob: the persisted latch holds the stop
    let (blob, suffix) = (st.chain.checkpoint_blob.clone(), st.chain.blocks.clone());
    let fresh = |latch: &str| {
        let mut c = genesis_seat("dora", &b, b.blocks[..1].to_vec());
        c.set_checkpoint_blob(blob.clone());
        c.adopt_chain(suffix.clone());
        on_device(&mut c, d1_sk.clone());
        c.delivery.anchor_final = latch.to_string();
        c.note_seat_restored_at_open();
        c
    };
    assert!(fresh(&d1).seat_stopped(), "caught up from the blob: still stopped");
    assert!(!fresh("").seat_stopped(), "without the latch the blob cannot tell");
}

/// The latch is set before the cut prunes the evidence, even where the
/// restore was not yet final here.
#[test]
fn a_cut_latches_the_restore_it_prunes() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (d1_sk, d1) = device(5);
    b.commit(restore_of_dora(&b, &d1), &["petra", "walter"]);
    b.commit(restore_of_dora(&b, &device(6).1), &["petra", "walter"]);
    let mut st = genesis_seat("dora", &b, b.blocks.clone());
    on_device(&mut st, d1_sk);
    st.note_seat_restored_at_open();
    assert!(st.seat_stopped(), "restored again on this branch: stopped before any finality");
    assert!(st.delivery.anchor_final.is_empty(), "not final yet: nothing latched");
    let state = crate::chain::checkpoint_state(&b.blocks, 2).expect("state");
    let cut = ChainChange::Checkpoint { upto: 2, state_hash: crate::chain::checkpoint_state_hash(&state) };
    let cut = b.commit(cut, &["petra", "walter"]);
    wire(&mut st, "petra", 21, WorkspaceEvent::Committed(cut));
    assert_eq!(st.chain.blocks.first().expect("anchor").height, 3, "pruned");
    assert_eq!(st.delivery.anchor_final, d1, "latched at the cut");
    assert!(st.seat_stopped());
}

/// Dora on a quests republic with one task; the builder with her restore
/// sealed after it.
fn dora_with_a_task(sk: zeroize::Zeroizing<Vec<u8>>) -> (Builder, Builder, crate::State) {
    let mut base = Builder::new_with_features(&["petra", "walter", "dora"], 2, &["quests"], true);
    let task = format!("{:032x}", 2);
    let board = format!("{:032x}", 1);
    let add = json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": [
        {"act": "board_add", "id": board, "title": "b", "state": "planning"},
        {"act": "task_add", "id": task, "board": board, "title": "t"}]});
    base.commit(ChainChange::Applied { proposal_id: 1, surface: Surface::Quests, payload: add }, &["petra", "walter"]);
    let mut st = genesis_seat("dora", &base, base.blocks.clone());
    on_device(&mut st, sk);
    let mut restored = base.clone();
    restored.commit(restore_of_dora(&base, &new_device().1), &["petra", "walter"]);
    (base, restored, st)
}

fn mark_task(st: &mut crate::State) -> Result<molt_core::Reply, MoltError> {
    st.handle(Command::MarkTask { task: format!("{:032x}", 2), mark: molt_core::board_marks::Mark::Done })
}

/// Robo-Scrum S5: the old device marks nothing once its seat lives on
/// another device.
#[test]
fn an_old_device_marks_nothing_after_its_restore() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (base, restored, mut st) = dora_with_a_task(old_device());
    let (mut stored, _tmp, _dir) = crate::tests::support::stored_chain_signer(&base, "dora", &["petra", "walter", "dora"]);
    st.active = stored.active.take();
    st.next_seq = stored.next_seq;
    for m in ["petra", "walter"] {
        let caps = vec![molt_core::board_marks::TASK_MARKS_CAP.to_string()];
        st.cmd_net_mirror_decl(&m.to_string(), true, 0, 1_700_000_000, caps, 0, "").expect("declared");
    }
    mark_task(&mut st).expect("the seat's device marks");
    wire(&mut st, "petra", 10, WorkspaceEvent::Committed(restored.blocks[2].clone()));
    let e = mark_task(&mut st).expect_err("restored elsewhere");
    assert_eq!(e.to_string(), "seat restored on another device");
}

/// ...and the new device marks nothing before its own restore is known:
/// until then the seat's working key is another device's.
#[test]
fn a_new_device_marks_nothing_before_its_restore_is_known() {
    let (_, restored, mut st) = dora_with_a_task(new_device().0);
    let e = mark_task(&mut st).expect_err("not the seat's key yet");
    assert!(e.to_string().contains(crate::board::NOT_THE_SEATS_DEVICE), "{e}");
    wire(&mut st, "petra", 10, WorkspaceEvent::Committed(restored.blocks[2].clone()));
    let e = mark_task(&mut st).expect_err("no seat announced the capability here");
    assert!(!e.to_string().contains(crate::board::NOT_THE_SEATS_DEVICE), "the key check passed: {e}");
}

#[tokio::test]
async fn second_cut_keeps_history_until_the_old_anchor_is_durable() {
    let seats = ["a", "b", "c"];
    let mut b = Builder::new(&seats, 2);
    let (sk, first) = device(5);
    for pk in [first.clone(), device(6).1] {
        b.commit(ChainChange::Membership {
            op: MembershipOp::Restored, member: "c".into(), identity_pk: b.pk("c"),
            nostr_pk: Some(pk), relays: Vec::new(), consent: None,
        }, &seats[..2]);
    }
    let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "c", &seats);
    on_device(&mut st, sk);
    st.note_seat_restored_at_open();
    assert!(st.seat_stopped());
    let handle = st.active.as_ref().expect("active").handle.clone();
    assert!(handle.flush_blocking());
    handle.__seam().state_fails.store(1000, std::sync::atomic::Ordering::SeqCst);
    st.delivery.anchor_final.clone_from(&first);
    handle.save_seat_stop(first.clone(), st.delivery.stop_held_at);
    let state = crate::chain::checkpoint_state(&b.blocks, 2).expect("state");
    let cut = ChainChange::Checkpoint { upto: 2, state_hash: crate::chain::checkpoint_state_hash(&state) };
    let cut = b.commit(cut, &seats[..2]);
    wire(&mut st, "a", 21, WorkspaceEvent::Committed(cut));
    assert_eq!(st.chain.blocks.last().expect("tip").height, 3);
    assert_eq!(st.chain.blocks.first().expect("old anchor").height, 0);
    handle.__seam().state_fails.store(0, std::sync::atomic::Ordering::SeqCst);
    let state = crate::chain::checkpoint_state(&b.blocks, 3).expect("state");
    let cut = ChainChange::Checkpoint { upto: 3, state_hash: crate::chain::checkpoint_state_hash(&state) };
    wire(&mut st, "a", 22, WorkspaceEvent::Committed(b.commit(cut, &seats[..2])));
    assert_eq!(st.chain.blocks.first().expect("new anchor").height, 4);
    st.close_active_storage();
    let ws = molt_storage::open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_transport_state().anchor_final, first);
}

#[tokio::test]
async fn second_served_cut_waits_for_the_already_latched_anchor() {
    let seats = ["a", "b", "c"];
    let mut b = Builder::new(&seats, 2);
    let (sk, first) = device(5);
    let restore = |pk| ChainChange::Membership {
        op: MembershipOp::Restored, member: "c".into(), identity_pk: b.pk("c"),
        nostr_pk: Some(pk), relays: Vec::new(), consent: None,
    };
    let changes = [restore(first.clone()), restore(device(6).1)];
    b.commit(changes[0].clone(), &seats[..2]);
    let (mut st, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "c", &seats);
    on_device(&mut st, sk);
    let handle = st.active.as_ref().expect("active").handle.clone();
    handle.__seam().state_fails.store(1000, std::sync::atomic::Ordering::SeqCst);
    st.delivery.anchor_final.clone_from(&first);
    handle.save_seat_stop(first, 0);
    b.commit(changes[1].clone(), &seats[..2]);
    let blob = crate::chain::checkpoint_state(&b.blocks, 2).expect("state");
    let cut = ChainChange::Checkpoint { upto: 2, state_hash: crate::chain::checkpoint_state_hash(&blob) };
    st.receive_checkpoint_blob("a", blob);
    st.receive_block_from("a", b.commit(cut, &seats[..2]));
    assert_eq!(st.chain.blocks.last().expect("held").height, 1);
    handle.__seam().state_fails.store(0, std::sync::atomic::Ordering::SeqCst);
    st.try_adopt_from_blob();
    assert_eq!(st.chain.blocks.first().expect("anchor").height, 3);
    st.close_active_storage();
}

#[tokio::test]
async fn meet_served_cut_saves_the_unfinalized_device_anchor() {
    let seats = ["a", "b", "c"];
    let mut b = Builder::new(&seats, 2);
    let (sk, first) = device(5);
    b.commit_restored("c", &first, &seats[..2]);
    let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "c", &seats);
    on_device(&mut st, sk);
    let handle = st.active.as_ref().expect("active").handle.clone();
    handle.__seam().state_fails.store(1000, std::sync::atomic::Ordering::SeqCst);
    assert!(st.delivery.anchor_final.is_empty());
    b.commit_restored("c", &device(6).1, &seats[..2]);
    let blob = crate::chain::checkpoint_state(&b.blocks, 2).expect("state");
    let cut = ChainChange::Checkpoint { upto: 2, state_hash: crate::chain::checkpoint_state_hash(&blob) };
    st.receive_checkpoint_blob("a", blob);
    st.receive_block_from("a", b.commit(cut, &seats[..2]));
    assert_eq!(st.chain.blocks.last().expect("held").height, 1);
    handle.__seam().state_fails.store(0, std::sync::atomic::Ordering::SeqCst);
    st.try_adopt_from_blob();
    assert_eq!(st.chain.blocks.first().expect("anchor").height, 3);
    assert!(st.seat_stopped());
    st.active.take().expect("active").handle.close(None);
    let ws = molt_storage::open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_transport_state().anchor_final, first);
}
