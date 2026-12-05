//! Robo-Scrum S5 (`docs/06_robo_scrum.md` §4.5, D1): the capability
//! gate, the higher `(inc, n)` per `(task, seat)`, the sender's own seat,
//! the one drop predicate, restores, restart and compaction.

use molt_core::board_fold::GENERAL_BOARD_ID;
use molt_core::board_marks::{Mark, TASK_MARKS_CAP};
use molt_core::board_view::BoardView;
use molt_core::chain::MembershipOp;
use molt_core::{ChainChange, Command, EventEnvelope, MoltError, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use super::MARKS_NOT_EVERYWHERE;
use crate::chain::test_support::{genesis_seat, Builder};

fn id(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

/// Story `s` with one task `t` on the general board.
fn story(s: u32, t: u32) -> Value {
    json!({"act": "story_add", "id": id(s), "board": GENERAL_BOARD_ID, "title": "s",
           "tasks": [{"id": id(t), "title": "t"}]})
}

fn republic() -> Builder {
    Builder::new_with_features(&["a", "b", "c"], 2, &["quests"], false)
}

fn commit(b: &mut Builder, pid: u64, payload: Value) -> molt_core::ChainBlock {
    b.commit(ChainChange::Applied { proposal_id: pid, surface: Surface::Quests, payload }, &["a", "b"])
}

/// `member`'s seat moves to a new device.
fn restore(b: &mut Builder, member: &str) -> molt_core::ChainBlock {
    b.commit(
        ChainChange::Membership {
            op: MembershipOp::Restored,
            member: member.to_string(),
            identity_pk: b.pk(member),
            nostr_pk: Some("ee".repeat(32)),
            relays: Vec::new(),
            consent: None,
        },
        &["a", "b", "c"],
    )
}

fn tm(task: &str, mark: Mark, n: u64, rev: u64, inc: u64) -> WorkspaceEvent {
    WorkspaceEvent::TaskMarked { task: task.to_string(), mark, n, rev, inc }
}

/// `from`'s link delivers `body` at wire seq `seq` after `prev`.
fn wire(s: &mut crate::State, from: &str, seq: u64, prev: u64, body: WorkspaceEvent) {
    let env = EventEnvelope { prev_seq: prev, seq, ts: 1, by: from.to_string(), body };
    s.cmd_net_delivered(from.to_string(), env, None).expect("a wire frame acks");
}

fn mark_of(s: &crate::State, task: &str, seat: &str) -> Option<Mark> {
    s.board_marks.get(task).and_then(|m| m.get(seat)).map(|e| e.mark).filter(|m| *m != Mark::None)
}

fn read(s: &mut crate::State) -> BoardView {
    s.refresh_board_cache();
    serde_json::from_value(s.snapshot(Surface::Quests, None, None).board.expect("board")).expect("a BoardView")
}

fn task_marks(s: &mut crate::State, task: &str) -> Vec<(String, Mark)> {
    read(s)
        .stories
        .iter()
        .flat_map(|x| &x.tasks)
        .filter(|t| t.id == task)
        .flat_map(|t| t.marks.iter().map(|m| (m.seat.clone(), m.mark)))
        .collect()
}

/// `seats` declare their capabilities the way a status frame does.
fn declare(s: &mut crate::State, seats: &[&str], caps: &[&str]) {
    for m in seats {
        let caps = caps.iter().map(|c| (*c).to_string()).collect();
        s.cmd_net_mirror_decl(&(*m).to_string(), true, 0, 1_700_000_000, caps, 0, "").expect("declaration");
    }
}

fn all_capable(s: &mut crate::State, seats: &[&str]) {
    declare(s, seats, &[TASK_MARKS_CAP]);
}

fn mark(s: &mut crate::State, task: &str, m: Mark) -> Result<molt_core::Reply, MoltError> {
    s.handle(Command::MarkTask { task: task.to_string(), mark: m })
}

fn own_marks_sent(s: &crate::State) -> Vec<(u64, u64)> {
    s.chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match e.body {
            WorkspaceEvent::TaskMarked { n, inc, .. } => Some((inc, n)),
            _ => None,
        })
        .collect()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

#[test]
fn the_higher_n_wins_through_the_in_order_hold() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let w = molt_core::ACCEPT_WINDOW_BITS;
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    let (first, second, third) = (10, 10 + w, 11 + w);
    wire(&mut s, "a", first, 0, tm(&t, Mark::Working, 1, 1, 0));
    // the third outran the second: past the window and unlinked, it waits
    wire(&mut s, "a", third, second, tm(&t, Mark::Problem, 3, 1, 0));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Working), "held behind its predecessor");
    wire(&mut s, "a", second, first, tm(&t, Mark::Done, 2, 1, 0));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Problem), "released in order");
    // a duplicate, and a re-recorded copy of an older mark under a new seq
    wire(&mut s, "a", second, first, tm(&t, Mark::Done, 2, 1, 0));
    wire(&mut s, "a", third + 1, third, tm(&t, Mark::Done, 2, 1, 0));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Problem), "n decides, not the arrival");
}

#[test]
fn a_mark_from_one_seat_never_sets_another_seats() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let mut s = genesis_seat("c", &b, b.blocks.clone());
    // an envelope claiming another author is not delivered at all
    let env = EventEnvelope { prev_seq: 0, seq: 1, ts: 1, by: "b".to_string(), body: tm(&t, Mark::Problem, 9, 1, 0) };
    s.cmd_net_delivered("a".to_string(), env, None).expect("acks");
    assert!(s.board_marks.is_empty());
    // a body that names a seat: the field does not exist and is ignored
    let forged: EventEnvelope = serde_json::from_value(json!({
        "seq": 2, "ts": 1, "by": "a",
        "body": {"type": "task_marked", "task": t, "mark": "done", "n": 10, "rev": 1, "inc": 0, "by": "b"}
    }))
    .expect("an unknown body field parses");
    s.cmd_net_delivered("a".to_string(), forged, None).expect("acks");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));
    assert_eq!(mark_of(&s, &t, "b"), None);
}

#[test]
fn the_event_pins_its_wire_shape() {
    let body = tm(&id(2), Mark::Working, 3, 7, 12);
    assert_eq!(
        serde_json::to_value(&body).expect("ser"),
        json!({"type": "task_marked", "task": id(2), "mark": "working", "n": 3, "rev": 7, "inc": 12})
    );
    assert!(crate::net::crosses_wire(&body));
    assert!(!molt_core::unowed_on_the_wire(&body), "it rides the delivery guarantee (D1)");
}

#[test]
fn marks_drop_when_the_story_closes_or_its_task_story_or_board_goes() {
    let mut b = republic();
    let other = id(30);
    commit(
        &mut b,
        1,
        pkg(vec![
            story(1, 2),
            story(3, 4),
            story(5, 6),
            json!({"act": "board_add", "id": other, "title": "b", "state": "planning"}),
            json!({"act": "story_add", "id": id(7), "board": other, "title": "s", "tasks": [{"id": id(8), "title": "t"}]}),
            story(9, 10),
        ]),
    );
    let mut s = genesis_seat("c", &b, b.blocks.clone());
    for (i, t) in [2, 4, 6, 8, 10].iter().enumerate() {
        wire(&mut s, "a", 1 + u64::try_from(i).expect("small"), 0, tm(&id(*t), Mark::Done, 1, 1, 0));
    }
    let steps: [(Value, u32); 4] = [
        (json!({"act": "story_close", "id": id(1), "verdict": "done"}), 2),
        (json!({"act": "task_remove", "id": id(4)}), 4),
        (json!({"act": "story_remove", "id": id(5)}), 6),
        (json!({"act": "board_remove", "id": other}), 8),
    ];
    for (i, (act, task)) in steps.into_iter().enumerate() {
        let block = commit(&mut b, 2 + u64::try_from(i).expect("small"), pkg(vec![act]));
        s.receive_block(block);
        assert!(!s.board_marks.contains_key(&id(task)), "task {task}: dropped at the block, not at a read");
    }
    assert_eq!(mark_of(&s, &id(10), "a"), Some(Mark::Done), "an untouched story keeps its mark");

    // a later package reuses the removed task's id: it starts clean
    let block = commit(&mut b, 6, pkg(vec![json!({"act": "task_add", "id": id(4), "story": id(9), "title": "again"})]));
    s.receive_block(block);
    assert!(task_marks(&mut s, &id(4)).is_empty());
}

#[test]
fn an_orphan_survives_close_compaction_and_adopt_until_its_block_lands() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &["a", "b", "c"]);
    // a marked task 4 at rev 2; its block has not reached b
    wire(&mut s, "a", 1, 0, tm(&id(4), Mark::Done, 1, 2, 0));
    // a's mark on a task b's board passed already: removed, dropped at ingest
    wire(&mut s, "a", 2, 1, tm(&id(9), Mark::Done, 2, 1, 0));
    assert!(s.board_marks.contains_key(&id(4)));
    assert!(!s.board_marks.contains_key(&id(9)));
    s.compact_now(2_000_000_000, true);
    assert!(s.board_marks.contains_key(&id(4)), "compaction keeps it");
    for snapshot in [true, false] {
        s = crate::tests::reopen_chain_signer(s, &dir, &b, "b", snapshot);
        assert!(s.board_marks.contains_key(&id(4)), "close and adopt keep it (snapshot {snapshot})");
    }
    s.receive_block(commit(&mut b, 2, pkg(vec![story(3, 4)])));
    assert_eq!(task_marks(&mut s, &id(4)), [("a".to_string(), Mark::Done)]);
}

#[test]
fn the_command_refuses_while_a_seat_lacks_the_capability_and_emits_nothing() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    let t = id(2);
    let seq = s.next_seq;
    // c never announced
    all_capable(&mut s, &["b"]);
    let e = mark(&mut s, &t, Mark::Done).expect_err("c may run an older build");
    assert!(matches!(&e, MoltError::Engine(m) if m == MARKS_NOT_EVERYWHERE), "{e}");
    // c announced without it
    declare(&mut s, &["c"], &[]);
    assert!(mark(&mut s, &t, Mark::Done).is_err());
    assert_eq!(s.next_seq, seq, "nothing was recorded");
    assert!(own_marks_sent(&s).is_empty());
    assert!(s.board_marks.is_empty());
    assert!(!s.marks_live, "nothing sent, nothing received");

    all_capable(&mut s, &["c"]);
    mark(&mut s, &t, Mark::Done).expect("every seat can read it");
    assert_eq!(own_marks_sent(&s), [(0, 1)]);
    assert!(s.marks_live);
}

#[test]
fn the_re_key_before_its_block_emits_nothing_until_the_new_device_declares() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    assert!(s.marks_capable());
    // the re-key merges here before the Restored block arrives
    s.rekey_reset("c");
    assert!(mark(&mut s, &id(2), Mark::Done).is_err(), "the device behind the re-key is unknown");
    s.receive_block(restore(&mut b, "c"));
    assert!(mark(&mut s, &id(2), Mark::Done).is_err(), "the new device has not declared");
    assert!(own_marks_sent(&s).is_empty());
    all_capable(&mut s, &["c"]);
    mark(&mut s, &id(2), Mark::Done).expect("the new device declared");
}

#[test]
fn a_restored_seat_must_announce_the_capability_again() {
    let _rt = runtime();
    let _g = _rt.enter();
    assert!(crate::net::mirror::own_caps(false).contains(&TASK_MARKS_CAP.to_string()), "this build announces it");
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    assert!(s.marks_capable());
    s.forget_seat_caps("c", "new-anchor");
    assert!(!s.marks_capable(), "the new device has not declared");
}

#[test]
fn mark_none_removes_a_repeat_emits_again_and_a_closed_or_unknown_task_is_refused() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2), story(3, 4)]));
    commit(&mut b, 2, pkg(vec![json!({"act": "story_close", "id": id(3), "verdict": "done"})]));
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &id(2), Mark::Problem).expect("marked");
    assert!(read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("removed");
    assert_eq!(mark_of(&s, &id(2), "a"), None);
    assert!(!read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("again");
    assert_eq!(own_marks_sent(&s), [(0, 1), (0, 2), (0, 3)], "a repeat repairs a peer that lost it");
    let rev = |s: &crate::State| match s.chain.lock.outbox.last().map(|e| &e.body) {
        Some(WorkspaceEvent::TaskMarked { rev, .. }) => *rev,
        other => panic!("{other:?}"),
    };
    assert_eq!(rev(&s), 2, "the board revision it marked at");
    assert!(matches!(mark(&mut s, &id(4), Mark::Done), Err(MoltError::BadPayload(_))));
    assert!(matches!(mark(&mut s, &id(9), Mark::Done), Err(MoltError::BadPayload(_))));
}

#[test]
fn marks_and_the_own_counter_survive_a_restart() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &t, Mark::Working).expect("1");
    mark(&mut s, &t, Mark::Done).expect("2");
    wire(&mut s, "b", 1, 0, tm(&t, Mark::Problem, 4, 1, 0));
    let mut held = Mark::Done;
    for snapshot in [false, true] {
        s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", snapshot);
        all_capable(&mut s, &["b", "c"]);
        assert_eq!(mark_of(&s, &t, "a"), Some(held), "snapshot {snapshot}");
        assert_eq!(mark_of(&s, &t, "b"), Some(Mark::Problem), "snapshot {snapshot}");
        assert!(s.marks_live, "snapshot {snapshot}");
        let before = s.own_mark_n;
        assert!(before >= 2, "snapshot {snapshot}: {before}");
        held = if snapshot { Mark::Done } else { Mark::Working };
        mark(&mut s, &t, held).expect("again");
        assert_eq!(s.own_mark_n, before + 1, "the counter never goes back");
    }
    assert_eq!(s.own_mark_n, 4);
}

#[test]
fn a_restart_does_not_bring_back_a_mark_whose_task_went_in_the_tail() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    wire(&mut s, "b", 1, 0, tm(&t, Mark::Done, 1, 1, 0));
    s.receive_block(commit(&mut b, 2, pkg(vec![json!({"act": "task_remove", "id": t})])));
    assert!(s.board_marks.is_empty());
    // hard kill: the log replays the mark, the chain no longer holds its task
    s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", false);
    assert!(s.board_marks.is_empty(), "{:?}", s.board_marks);
}

/// The old device's last marks (seat c) and the new device's first one,
/// in the two orders a node can meet them; the re-key merge resets c's
/// window between the devices, as on the wire.
#[test]
fn an_old_devices_mark_loses_on_every_node_whatever_the_order() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2), story(3, 4)]));
    let before = b.clone();
    let restored = restore(&mut b, "c");
    let r = restored.height;
    let old = |t: u32, n: u64| tm(&id(t), Mark::Problem, n, 1, 0);
    let new = tm(&id(2), Mark::Working, 1, 1, r);

    // x: the old frames, the re-key, the new device's mark, then the block
    let mut x = genesis_seat("a", &before, before.blocks.clone());
    wire(&mut x, "c", 1, 0, old(2, 5));
    wire(&mut x, "c", 2, 1, old(4, 6));
    x.rekey_reset("c");
    wire(&mut x, "c", 1, 0, new.clone());
    assert_eq!(mark_of(&x, &id(2), "c"), Some(Mark::Working), "the new device wins before its block");
    x.receive_block(restored.clone());

    // y: the block, a late old frame, the re-key, the new device's mark
    let mut y = genesis_seat("b", &before, before.blocks.clone());
    y.receive_block(restored);
    wire(&mut y, "c", 1, 0, old(2, 5));
    wire(&mut y, "c", 2, 1, old(4, 6));
    assert!(y.board_marks.is_empty(), "below the seat's restore");
    y.rekey_reset("c");
    wire(&mut y, "c", 1, 0, new);

    for s in [&mut x, &mut y] {
        assert_eq!(task_marks(s, &id(2)), [("c".to_string(), Mark::Working)]);
        assert!(task_marks(s, &id(4)).is_empty(), "the old device's mark went at the block");
    }
}

#[test]
fn a_restart_replaying_the_old_devices_marks_does_not_bring_them_back() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2), story(3, 4)]));
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    wire(&mut s, "c", 1, 0, tm(&id(2), Mark::Problem, 5, 1, 0));
    wire(&mut s, "c", 2, 1, tm(&id(4), Mark::Problem, 6, 1, 0));
    let restored = restore(&mut b, "c");
    let r = restored.height;
    s.receive_block(restored);
    s.rekey_reset("c");
    wire(&mut s, "c", 1, 0, tm(&id(2), Mark::Working, 1, 1, r));
    // hard kill: the whole tail replays, the old device's marks first
    s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", false);
    assert_eq!(task_marks(&mut s, &id(2)), [("c".to_string(), Mark::Working)]);
    assert!(task_marks(&mut s, &id(4)).is_empty());

    // a replay with no snapshot at all (a fresh open of that log): the
    // seat's floor comes from the adopted chain
    let mut fresh = genesis_seat("a", &republic(), Vec::new());
    for (seq, body) in [(1, tm(&id(2), Mark::Problem, 5, 1, 0)), (2, tm(&id(4), Mark::Problem, 6, 1, 0))] {
        fresh.apply(&EventEnvelope { prev_seq: 0, seq, ts: 1, by: "c".to_string(), body });
    }
    assert_eq!(fresh.board_marks.len(), 2, "the replay knows no floor");
    fresh.adopt_chain(b.blocks.clone());
    assert!(fresh.board_marks.is_empty(), "{:?}", fresh.board_marks);
}

#[test]
fn the_own_counter_restarts_with_the_seats_incarnation() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "c", &["a", "b", "c"]);
    all_capable(&mut s, &["a", "b"]);
    mark(&mut s, &id(2), Mark::Working).expect("1");
    mark(&mut s, &id(2), Mark::Done).expect("2");
    let restored = restore(&mut b, "c");
    let r = restored.height;
    s.receive_block(restored);
    all_capable(&mut s, &["a", "b"]);
    mark(&mut s, &id(2), Mark::Problem).expect("the new incarnation");
    assert_eq!(own_marks_sent(&s), [(0, 1), (0, 2), (r, 1)]);
    assert_eq!(mark_of(&s, &id(2), "c"), Some(Mark::Problem));
}

#[test]
fn marks_survive_a_compaction_while_the_story_is_open() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    let old = molt_core::ChatMessage::text(molt_core::MessageId([7u8; 16]), "a", "old", 20);
    let env = s.make_env_at("a".to_string(), 20, WorkspaceEvent::Chat(old));
    s.record(env);
    mark(&mut s, &t, Mark::Done).expect("marked");
    s.compact_now(2_000_000_000, true);
    assert!(s.chat_pruned, "the round ran");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));
    s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", false);
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done), "the compaction snapshot holds it");
    assert_eq!(s.own_mark_n, 1);
}
