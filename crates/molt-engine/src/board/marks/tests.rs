//! Robo-Scrum S5 (`docs/06_robo_scrum.md` §4.5, D1): the capability
//! gate, the higher `n` per `(task, seat)`, the sender's own seat, the
//! drop points, restart and compaction.

use molt_core::board_fold::GENERAL_BOARD_ID;
use molt_core::board_marks::{Mark, TASK_MARKS_CAP};
use molt_core::board_view::BoardView;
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

/// `from`'s link delivers a mark at wire seq `seq`; `by` is what the
/// envelope claims.
fn wire_mark(s: &mut crate::State, from: &str, by: &str, seq: u64, task: &str, mark: Mark, n: u64) {
    let env = EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 1,
        by: by.to_string(),
        body: WorkspaceEvent::TaskMarked { task: task.to_string(), mark, n },
    };
    s.cmd_net_delivered(from.to_string(), env, None).expect("a wire mark acks");
}

fn mark_of(s: &crate::State, task: &str, seat: &str) -> Option<Mark> {
    s.board_marks.get(task).and_then(|m| m.get(seat)).map(|e| e.mark).filter(|m| *m != Mark::None)
}

fn read(s: &mut crate::State) -> BoardView {
    s.refresh_board_cache();
    serde_json::from_value(s.snapshot(Surface::Quests, None, None).board.expect("board")).expect("a BoardView")
}

/// Every other seat announced the marks capability.
fn all_capable(s: &mut crate::State, seats: &[&str]) {
    let a = s.active.as_mut().expect("active");
    for m in seats {
        a.prefs.seat_caps.insert((*m).to_string(), vec![TASK_MARKS_CAP.to_string()]);
    }
}

fn mark(s: &mut crate::State, task: &str, m: Mark) -> Result<molt_core::Reply, MoltError> {
    s.handle(Command::MarkTask { task: task.to_string(), mark: m })
}

fn own_marks_in_log(s: &crate::State) -> usize {
    s.chain.lock.outbox.iter().filter(|e| matches!(e.body, WorkspaceEvent::TaskMarked { .. })).count()
}

#[test]
fn the_higher_n_wins_under_reordered_and_duplicated_delivery() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    for order in [[1u64, 2, 3], [3, 2, 1], [2, 3, 1]] {
        let mut s = genesis_seat("b", &b, b.blocks.clone());
        let marks = [(1, Mark::Working), (2, Mark::Problem), (3, Mark::Done)];
        for (i, n) in order.iter().enumerate() {
            let (_, m) = marks[usize::try_from(*n).expect("small") - 1];
            let seq = 10 + u64::try_from(i).expect("small");
            wire_mark(&mut s, "a", "a", seq, &t, m, *n);
            // the same frame again, and a re-recorded copy under a new seq
            wire_mark(&mut s, "a", "a", seq, &t, m, *n);
            wire_mark(&mut s, "a", "a", seq + 100, &t, m, *n);
        }
        assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done), "{order:?}");
    }
}

#[test]
fn a_mark_from_one_seat_never_sets_another_seats() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let mut s = genesis_seat("c", &b, b.blocks.clone());
    // an envelope claiming another author is not delivered at all
    wire_mark(&mut s, "a", "b", 1, &t, Mark::Problem, 9);
    assert!(s.board_marks.is_empty());
    // a body that names a seat: the field does not exist and is ignored
    let forged: EventEnvelope = serde_json::from_value(json!({
        "seq": 2, "ts": 1, "by": "a",
        "body": {"type": "task_marked", "task": t, "mark": "done", "n": 10, "by": "b"}
    }))
    .expect("an unknown body field parses");
    s.cmd_net_delivered("a".to_string(), forged, None).expect("acks");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));
    assert_eq!(mark_of(&s, &t, "b"), None);
}

#[test]
fn the_event_pins_its_wire_shape() {
    let body = WorkspaceEvent::TaskMarked { task: id(2), mark: Mark::Working, n: 3 };
    assert_eq!(
        serde_json::to_value(&body).expect("ser"),
        json!({"type": "task_marked", "task": id(2), "mark": "working", "n": 3})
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
        wire_mark(&mut s, "a", "a", 1 + u64::try_from(i).expect("small"), &id(*t), Mark::Done, 1);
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
        assert_eq!(mark_of(&s, &id(task), "a"), None, "task {task}");
        assert!(!s.board_marks.contains_key(&id(task)), "dropped at the block, not at a read");
    }
    assert_eq!(mark_of(&s, &id(10), "a"), Some(Mark::Done), "an untouched story keeps its mark");

    // a later package reuses the removed task's id: it starts clean
    let block = commit(
        &mut b,
        6,
        pkg(vec![json!({"act": "task_add", "id": id(4), "story": id(9), "title": "again"})]),
    );
    s.receive_block(block);
    let v = read(&mut s);
    let again = v.stories.iter().flat_map(|x| &x.tasks).find(|x| x.id == id(4)).expect("reused id");
    assert!(again.marks.is_empty());
}

#[test]
fn a_mark_on_a_closed_story_is_dropped_and_one_ahead_of_its_task_waits() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    commit(&mut b, 2, pkg(vec![json!({"act": "story_close", "id": id(1), "verdict": "discarded"})]));
    let mut s = genesis_seat("c", &b, b.blocks.clone());
    wire_mark(&mut s, "a", "a", 1, &id(2), Mark::Done, 1);
    assert!(s.board_marks.is_empty(), "a closed story takes no mark");
    // the sealer's block is late here: the mark waits for its task
    wire_mark(&mut s, "a", "a", 2, &id(4), Mark::Working, 2);
    s.receive_block(commit(&mut b, 3, pkg(vec![story(3, 4)])));
    let v = read(&mut s);
    let t = v.stories.iter().flat_map(|x| &x.tasks).find(|x| x.id == id(4)).expect("task 4");
    assert_eq!(t.marks.len(), 1);
}

#[test]
fn the_command_refuses_while_a_seat_lacks_the_capability_and_emits_nothing() {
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
    s.active.as_mut().expect("active").prefs.seat_caps.insert("c".to_string(), Vec::new());
    assert!(mark(&mut s, &t, Mark::Done).is_err());
    assert_eq!(s.next_seq, seq, "nothing was recorded");
    assert_eq!(own_marks_in_log(&s), 0);
    assert!(s.board_marks.is_empty());

    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &t, Mark::Done).expect("every seat can read it");
    assert_eq!(own_marks_in_log(&s), 1);
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));

    // a restore in flight may hand a seat to an older device
    s.recovery.rekey_ahead.insert("c".to_string());
    assert!(mark(&mut s, &t, Mark::Working).is_err());
    assert_eq!(own_marks_in_log(&s), 1);
}

#[test]
fn a_restored_seat_must_announce_the_capability_again() {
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
fn mark_none_removes_and_a_closed_or_unknown_task_is_refused() {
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
    assert_eq!(own_marks_in_log(&s), 2);
    mark(&mut s, &id(2), Mark::None).expect("already none");
    assert_eq!(own_marks_in_log(&s), 2, "an unchanged mark emits nothing");
    assert!(matches!(mark(&mut s, &id(4), Mark::Done), Err(MoltError::BadPayload(_))));
    assert!(matches!(mark(&mut s, &id(9), Mark::Done), Err(MoltError::BadPayload(_))));
}

#[test]
fn marks_and_the_own_counter_survive_a_restart() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &t, Mark::Working).expect("1");
    mark(&mut s, &t, Mark::Done).expect("2");
    wire_mark(&mut s, "b", "b", 1, &t, Mark::Problem, 4);
    let mut held = Mark::Done;
    for snapshot in [false, true] {
        s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", snapshot);
        all_capable(&mut s, &["b", "c"]);
        assert_eq!(mark_of(&s, &t, "a"), Some(held), "snapshot {snapshot}");
        assert_eq!(mark_of(&s, &t, "b"), Some(Mark::Problem), "snapshot {snapshot}");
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
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    wire_mark(&mut s, "b", "b", 1, &t, Mark::Done, 1);
    let gone = commit(&mut b, 2, pkg(vec![json!({"act": "task_remove", "id": t})]));
    s.receive_block(gone);
    assert!(s.board_marks.is_empty());
    // hard kill: the log replays the mark, the chain no longer holds its task
    s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", false);
    assert!(s.board_marks.is_empty(), "{:?}", s.board_marks);
}

#[test]
fn marks_survive_a_compaction_while_the_story_is_open() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    all_capable(&mut s, &["b", "c"]);
    let old = molt_core::ChatMessage::text(molt_core::MessageId([7u8; 16]), "a", "old", 20);
    let env = s.make_env_at("a".to_string(), 20, WorkspaceEvent::Chat(old));
    s.record(env);
    mark(&mut s, &t, Mark::Done).expect("marked");
    // a mark whose task never arrived
    wire_mark(&mut s, "b", "b", 1, &id(9), Mark::Working, 1);
    s.compact_now(2_000_000_000, true);
    assert!(s.chat_pruned, "the round ran");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));
    assert!(!s.board_marks.contains_key(&id(9)), "an unknown task's mark goes at compaction");
    s = crate::tests::reopen_chain_signer(s, &dir, &b, "a", false);
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done), "the compaction snapshot holds it");
    assert_eq!(s.own_mark_n, 1);
}

#[test]
fn a_new_device_of_a_seat_starts_its_counter_over() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b", "c"]);
    wire_mark(&mut s, "b", "b", 1, &t, Mark::Problem, 40);
    s.reset_after_rekey("b");
    assert_eq!(mark_of(&s, &t, "b"), None, "the old device's marks go with its window");
    wire_mark(&mut s, "b", "b", 1, &t, Mark::Done, 1);
    assert_eq!(mark_of(&s, &t, "b"), Some(Mark::Done), "the new device's first mark wins");
}
