//! Robo-Scrum S5 (`docs/06_robo_scrum.md` §4.5, D1): the capability
//! gate, the higher `n` per `(task, seat)`, the sender's own seat, the
//! drop points, restart and compaction.

use molt_core::board_fold::GENERAL_BOARD_ID;
use molt_core::board_marks::{Mark, DAY_MS, ORPHAN_TTL_MS, TASK_MARKS_CAP};
use molt_core::board_view::BoardView;
use molt_core::{ChainChange, Command, EventEnvelope, MoltError, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use super::MARKS_NOT_EVERYWHERE;
use crate::chain::test_support::{genesis_seat, Builder};

/// The test clock, seconds; its stamps are in ms.
const T: u64 = 1_700_000_000;
const NOW: u64 = T * 1000;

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
            op: molt_core::chain::MembershipOp::Restored,
            member: member.to_string(),
            identity_pk: b.pk(member),
            nostr_pk: Some("ee".repeat(32)),
            relays: Vec::new(),
            consent: None,
        },
        &["a", "b", "c"],
    )
}

fn tm(task: &str, mark: Mark, n: u64) -> WorkspaceEvent {
    WorkspaceEvent::TaskMarked { task: task.to_string(), mark, n }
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

fn own_marks_sent(s: &crate::State) -> Vec<u64> {
    s.chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match e.body {
            WorkspaceEvent::TaskMarked { n, .. } => Some(n),
            _ => None,
        })
        .collect()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

fn seat_at(member: &str, b: &Builder) -> crate::State {
    let mut s = genesis_seat(member, b, b.blocks.clone());
    s.presence.clock_override = Some(T);
    s
}

fn stored_at(b: &Builder, member: &str) -> (crate::State, tempfile::TempDir, std::path::PathBuf) {
    let (mut s, tmp, dir) = crate::tests::stored_chain_signer(b, member, &["a", "b", "c"]);
    s.presence.clock_override = Some(T);
    (s, tmp, dir)
}

fn reopen(s: crate::State, dir: &std::path::Path, b: &Builder, member: &str, snapshot: bool) -> crate::State {
    let mut s = crate::tests::reopen_chain_signer(s, dir, b, member, snapshot);
    s.presence.clock_override = Some(T);
    s
}

#[test]
fn the_higher_n_wins_through_the_in_order_hold() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let w = molt_core::ACCEPT_WINDOW_BITS;
    let mut s = seat_at("b", &b);
    let (first, second, third) = (10, 10 + w, 11 + w);
    wire(&mut s, "a", first, 0, tm(&t, Mark::Working, NOW - 3));
    // the third outran the second: past the window and unlinked, it waits
    wire(&mut s, "a", third, second, tm(&t, Mark::Problem, NOW - 1));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Working), "held behind its predecessor");
    wire(&mut s, "a", second, first, tm(&t, Mark::Done, NOW - 2));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Problem), "released in order");
    // a duplicate, and a re-recorded copy of an older mark under a new seq
    wire(&mut s, "a", second, first, tm(&t, Mark::Done, NOW - 2));
    wire(&mut s, "a", third + 1, third, tm(&t, Mark::Done, NOW - 2));
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Problem), "n decides, not the arrival");
}

#[test]
fn a_mark_from_one_seat_never_sets_another_seats() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let mut s = seat_at("c", &b);
    // an envelope claiming another author is not delivered at all
    let env = EventEnvelope { prev_seq: 0, seq: 1, ts: 1, by: "b".to_string(), body: tm(&t, Mark::Problem, NOW) };
    s.cmd_net_delivered("a".to_string(), env, None).expect("acks");
    assert!(s.board_marks.is_empty());
    // a body that names a seat: the field does not exist and is ignored
    let forged: EventEnvelope = serde_json::from_value(json!({
        "seq": 2, "ts": 1, "by": "a",
        "body": {"type": "task_marked", "task": t, "mark": "done", "n": NOW, "by": "b"}
    }))
    .expect("an unknown body field parses");
    s.cmd_net_delivered("a".to_string(), forged, None).expect("acks");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done));
    assert_eq!(mark_of(&s, &t, "b"), None);
}

#[test]
fn the_event_pins_its_wire_shape() {
    let body = tm(&id(2), Mark::Working, 3);
    assert_eq!(
        serde_json::to_value(&body).expect("ser"),
        json!({"type": "task_marked", "task": id(2), "mark": "working", "n": 3})
    );
    assert!(crate::net::crosses_wire(&body));
    assert!(!molt_core::unowed_on_the_wire(&body), "it rides the delivery guarantee (D1)");
}

#[test]
fn a_zero_or_far_future_stamp_is_refused_at_ingest() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let mut s = seat_at("b", &b);
    wire(&mut s, "a", 1, 0, tm(&id(2), Mark::Done, 0));
    wire(&mut s, "a", 2, 1, tm(&id(2), Mark::Done, NOW + DAY_MS + 1));
    assert!(s.board_marks.is_empty(), "{:?}", s.board_marks);
    wire(&mut s, "a", 3, 2, tm(&id(2), Mark::Done, NOW + DAY_MS));
    assert_eq!(mark_of(&s, &id(2), "a"), Some(Mark::Done), "a day ahead is clock skew");
}

#[test]
fn a_live_removal_drops_the_mark_at_its_block_and_a_reused_id_starts_clean() {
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
    let mut s = seat_at("c", &b);
    s.refresh_board_fold();
    for (i, t) in [2, 4, 6, 8, 10].iter().enumerate() {
        let seq = 1 + u64::try_from(i).expect("small");
        wire(&mut s, "a", seq, seq - 1, tm(&id(*t), Mark::Done, NOW));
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
    let (mut s, _tmp, dir) = stored_at(&b, "b");
    // a marked task 4; its block has not reached b
    wire(&mut s, "a", 1, 0, tm(&id(4), Mark::Done, NOW));
    assert!(s.board_marks.contains_key(&id(4)));
    s.compact_now(T + 60, true);
    assert!(s.board_marks.contains_key(&id(4)), "compaction keeps a young orphan");
    for snapshot in [true, false] {
        s = reopen(s, &dir, &b, "b", snapshot);
        assert!(s.board_marks.contains_key(&id(4)), "close and adopt keep it (snapshot {snapshot})");
    }
    s.receive_block(commit(&mut b, 2, pkg(vec![story(3, 4)])));
    assert_eq!(task_marks(&mut s, &id(4)), [("a".to_string(), Mark::Done)]);
}

#[test]
fn an_orphan_older_than_14_days_goes_at_compaction_and_at_ingest() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "b");
    wire(&mut s, "a", 1, 0, tm(&id(4), Mark::Done, NOW));
    wire(&mut s, "a", 2, 1, tm(&id(5), Mark::Done, NOW + DAY_MS));
    wire(&mut s, "a", 3, 2, tm(&id(2), Mark::Done, NOW));
    // a stale orphan is refused at the door
    wire(&mut s, "a", 4, 3, tm(&id(6), Mark::Done, NOW - ORPHAN_TTL_MS - 1));
    assert!(!s.board_marks.contains_key(&id(6)));
    // fourteen and a half days on: task 4's mark expired, task 5's (a day
    // younger) not
    s.compact_now(T + 14 * 86_400 + 43_200, true);
    assert!(!s.board_marks.contains_key(&id(4)), "expired");
    assert!(s.board_marks.contains_key(&id(5)), "younger than 14 days");
    assert!(s.board_marks.contains_key(&id(2)), "a known task never expires");
}

#[test]
fn a_refold_of_many_packages_loses_no_mark_on_an_open_task() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    for p in 0..10u32 {
        let acts = (0..10u32).map(|i| story(1000 + p * 10 + i, 2000 + p * 10 + i)).collect();
        commit(&mut b, 1 + u64::from(p), pkg(acts));
    }
    let (mut s, _tmp, dir) = stored_at(&b, "a");
    for i in 0..100u32 {
        let seq = 1 + u64::from(i);
        wire(&mut s, "b", seq, seq - 1, tm(&id(2000 + i), Mark::Working, NOW + u64::from(i)));
    }
    assert_eq!(s.board_marks.len(), 100);
    for snapshot in [true, false] {
        s = reopen(s, &dir, &b, "a", snapshot);
        assert_eq!(s.board_marks.len(), 100, "snapshot {snapshot}");
    }
    s.bump_applied_epoch();
    s.refresh_board_fold();
    assert_eq!(s.board_marks.len(), 100, "a refold drops nothing on open tasks");
}

#[test]
fn the_command_refuses_while_a_seat_lacks_the_capability_and_emits_nothing() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    let t = id(2);
    let seq = s.next_seq;
    all_capable(&mut s, &["b"]);
    let e = mark(&mut s, &t, Mark::Done).expect_err("c may run an older build");
    assert!(matches!(&e, MoltError::Engine(m) if m == MARKS_NOT_EVERYWHERE), "{e}");
    declare(&mut s, &["c"], &[]);
    assert!(mark(&mut s, &t, Mark::Done).is_err());
    assert_eq!(s.next_seq, seq, "nothing was recorded");
    assert!(own_marks_sent(&s).is_empty());
    assert!(!s.marks_live, "nothing sent, nothing received");
    all_capable(&mut s, &["c"]);
    mark(&mut s, &t, Mark::Done).expect("every seat can read it");
    assert_eq!(own_marks_sent(&s), [NOW]);
    assert!(s.marks_live);
}

#[test]
fn the_re_key_before_its_block_emits_nothing_until_the_new_device_declares() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    assert!(s.marks_capable());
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
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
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
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &id(2), Mark::Problem).expect("marked");
    assert!(read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("removed");
    assert_eq!(mark_of(&s, &id(2), "a"), None);
    assert!(!read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("again");
    assert_eq!(own_marks_sent(&s), [NOW, NOW + 1, NOW + 2], "one clock second, still monotone; a repeat repairs a peer");
    assert!(matches!(mark(&mut s, &id(4), Mark::Done), Err(MoltError::BadPayload(_))));
    assert!(matches!(mark(&mut s, &id(9), Mark::Done), Err(MoltError::BadPayload(_))));
}

#[test]
fn the_own_stamp_stays_monotone_across_a_restart_and_a_clock_stepping_back() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &t, Mark::Working).expect("1");
    mark(&mut s, &t, Mark::Done).expect("2");
    wire(&mut s, "b", 1, 0, tm(&t, Mark::Problem, NOW + 5));
    let mut held = Mark::Done;
    for snapshot in [false, true] {
        s = reopen(s, &dir, &b, "a", snapshot);
        // the clock stepped back an hour
        s.presence.clock_override = Some(T - 3600);
        all_capable(&mut s, &["b", "c"]);
        assert_eq!(mark_of(&s, &t, "a"), Some(held), "snapshot {snapshot}");
        assert_eq!(mark_of(&s, &t, "b"), Some(Mark::Problem), "snapshot {snapshot}");
        assert!(s.marks_live, "snapshot {snapshot}");
        let before = s.own_mark_n;
        held = if snapshot { Mark::Done } else { Mark::Working };
        mark(&mut s, &t, held).expect("again");
        assert_eq!(s.own_mark_n, before + 1, "never back, whatever the clock");
    }
    assert_eq!(own_marks_sent(&s).last().copied(), Some(NOW + 3));
}

/// The old device of seat c marked first; its new device marks later by
/// the wall clock. Whatever order a node meets them in, the new one shows.
#[test]
fn the_new_devices_later_mark_wins_on_every_node_whatever_the_order() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let before = b.clone();
    let restored = restore(&mut b, "c");
    let old = tm(&id(2), Mark::Problem, NOW - 60_000);
    let new = tm(&id(2), Mark::Working, NOW);

    let mut x = seat_at("a", &before);
    wire(&mut x, "c", 1, 0, old.clone());
    x.rekey_reset("c");
    wire(&mut x, "c", 1, 0, new.clone());
    x.receive_block(restored.clone());

    let mut y = seat_at("b", &before);
    y.receive_block(restored);
    y.rekey_reset("c");
    wire(&mut y, "c", 1, 0, new);
    // the old device's frame is late, here as a frame of the new window
    wire(&mut y, "c", 2, 1, old);

    for s in [&mut x, &mut y] {
        assert_eq!(task_marks(s, &id(2)), [("c".to_string(), Mark::Working)]);
    }
}

#[test]
fn marks_survive_a_compaction_while_the_story_is_open() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![story(1, 2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    let old = molt_core::ChatMessage::text(molt_core::MessageId([7u8; 16]), "a", "old", 20);
    let env = s.make_env_at("a".to_string(), 20, WorkspaceEvent::Chat(old));
    s.record(env);
    mark(&mut s, &t, Mark::Done).expect("marked");
    s.compact_now(T + 400 * 86_400, true);
    assert!(s.chat_pruned, "the round ran");
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done), "a known task never expires");
    s = reopen(s, &dir, &b, "a", false);
    assert_eq!(mark_of(&s, &t, "a"), Some(Mark::Done), "the compaction snapshot holds it");
    assert_eq!(s.own_mark_n, NOW);
}
