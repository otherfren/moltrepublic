//! Task marks (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.5, D1): the
//! single-seat command, the higher `n` per `(task, seat)`, the sender's own
//! seat, the drop points, restart and compaction.

use molt_core::board_marks::{Mark, DAY_MS, TASK_MARKS_CAP};
use molt_core::board_view::BoardView;
use molt_core::{ChainChange, Command, EventEnvelope, MoltError, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use crate::chain::test_support::{genesis_seat, Builder};

/// The test clock, seconds; its stamps are in ms.
const T: u64 = 1_700_000_000;
const NOW: u64 = T * 1000;

fn id(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

const G: u32 = 0xb0;

/// The board every test's tasks sit on; no board exists by default.
fn board() -> Value {
    json!({"act": "board_add", "id": id(G), "title": "g", "state": "planning"})
}

/// Task `t` on the board.
fn task(t: u32) -> Value {
    json!({"act": "task_add", "id": id(t), "board": id(G), "title": "t"})
}

fn close(t: u32) -> Value {
    json!({"act": "task_close", "id": id(t), "verdict": "done"})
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
        .tasks
        .iter()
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
fn rejoining_seat_gets_only_the_senders_open_marks_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2), task(3)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &id(2), Mark::Working).expect("working");
    wire(&mut s, "c", 1, 0, tm(&id(3), Mark::Working, NOW));
    let n = s.board_marks[&id(2)]["a"].n;
    let before = own_marks_sent(&s).len();
    s.reset_after_rekey("b");
    s.chain.heard_since.insert("b".into(), 98);
    s.chain.governance_broadcast = Some((99, Default::default()));
    assert!(s.governance_reached("b", 100));
    s.serve_open_governance("b");
    s.serve_open_governance("b");
    assert_eq!(&own_marks_sent(&s)[before..], &[n]);
    let mut back = seat_at("b", &b);
    let frame = s
        .chain
        .lock
        .outbox
        .iter()
        .rev()
        .find(|e| matches!(e.body, WorkspaceEvent::TaskMarked { .. }))
        .expect("mark");
    wire(&mut back, "a", 1, 0, frame.body.clone());
    assert_eq!(mark_of(&back, &id(2), "a"), Some(Mark::Working));
    assert_eq!(mark_of(&back, &id(3), "c"), None);
}

#[test]
fn the_higher_n_wins_through_the_in_order_hold() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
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
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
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
fn an_orphan_survives_close_compaction_and_adopt_until_its_block_lands() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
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
    s.receive_block(commit(&mut b, 2, pkg(vec![task(4)])));
    assert_eq!(task_marks(&mut s, &id(4)), [("a".to_string(), Mark::Done)]);
}

#[test]
fn a_refold_of_many_packages_loses_no_mark_on_an_open_task() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    for p in 0..10u32 {
        let mut acts: Vec<Value> = if p == 0 { vec![board()] } else { Vec::new() };
        acts.extend((0..10u32).map(|i| task(2000 + p * 10 + i)));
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
fn one_seat_marks_workflow_tasks_without_any_peer_announcements() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    let design = json!({"title":"Study","goal":"Compare","tasks":[
        {"key":"a","after":["start"],"title":"Read"},
        {"key":"b","after":["a"],"title":"Report"}],"end":["b"]});
    let mut publish = json!({"op":"workflow","action":"publish","design":design});
    seat_at("a", &b).prepare_board_proposal(&mut publish).expect("publication");
    commit(&mut b, 1, publish);
    let mut start = json!({"op":"workflow","action":"start","source":1});
    seat_at("a", &b).prepare_board_proposal(&mut start).expect("instance");
    commit(&mut b, 2, start);
    let (mut s, _tmp, dir) = stored_at(&b, "a");
    let view = s.workflow_view();
    let tasks = &view["runs"][0]["tasks"];
    let t = tasks[0]["id"].as_str().expect("ready task");
    let blocked = tasks[1]["id"].as_str().expect("blocked task");
    mark(&mut s, t, Mark::Working).expect("only this seat is present");
    assert_eq!(own_marks_sent(&s), [NOW]);
    assert!(s.marks_live);
    assert_eq!(s.workflow_view()["runs"][0]["tasks"][0]["marks"][0]["mine"], true);
    assert!(mark(&mut s, blocked, Mark::Working).is_err());
    assert!(mark(&mut s, t, Mark::Done).is_err(), "completion still needs a vote");
    s = reopen(s, &dir, &b, "a", true);
    assert_eq!(mark_of(&s, t, "a"), Some(Mark::Working));
    declare(&mut s, &["c"], &[]);
    mark(&mut s, t, Mark::WorkingHelpProblem).expect("replace my flags");
    mark(&mut s, t, Mark::None).expect("clear my flags");
    assert!(mark_of(&s, t, "a").is_none());
    assert_eq!(own_marks_sent(&s).last(), Some(&(NOW + 2)));
}

#[test]
fn the_re_key_only_pauses_marks_until_its_block_arrives() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    s.rekey_reset("c");
    let e = mark(&mut s, &id(2), Mark::Working).expect_err("restore in flight");
    assert!(e.to_string().contains("marks wait for the restore"), "{e}");
    assert!(own_marks_sent(&s).is_empty());
    s.receive_block(restore(&mut b, "c"));
    mark(&mut s, &id(2), Mark::Working).expect("no new announcement needed");
    assert!(crate::net::mirror::own_caps(false).contains(&TASK_MARKS_CAP.to_string()));
    assert!(s.restore_needs_marks("c"), "a replacement must still read the stored marks");
}

#[test]
fn mark_none_removes_a_repeat_emits_again_and_a_closed_or_unknown_task_is_refused() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2), task(4)]));
    commit(&mut b, 2, pkg(vec![close(4)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &id(2), Mark::Problem).expect("marked");
    assert!(read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("removed");
    assert_eq!(mark_of(&s, &id(2), "a"), None);
    assert!(!read(&mut s).boards[0].problem);
    mark(&mut s, &id(2), Mark::None).expect("again");
    assert_eq!(own_marks_sent(&s), [NOW, NOW + 1, NOW + 2], "one clock second, still monotone; a repeat repairs a peer");
    let closed = mark(&mut s, &id(4), Mark::Done).expect_err("closed");
    assert!(matches!(&closed, MoltError::BadPayload(m) if m.starts_with("task closed")), "{closed}");
    assert!(matches!(mark(&mut s, &id(9), Mark::Done), Err(MoltError::BadPayload(_))));
}

/// A time conditional takes no mark: refused by `task_markable`, nothing sent.
#[test]
fn a_time_conditional_takes_no_mark() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    let at = json!({"act": "task_add", "id": id(5), "board": id(G), "title": "w", "at": "2026-12-05T12:00"});
    commit(&mut b, 1, pkg(vec![board(), task(2), at]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    let seq = s.next_seq;
    let e = mark(&mut s, &id(5), Mark::Working).expect_err("a time conditional");
    assert!(matches!(&e, MoltError::BadPayload(m) if m.starts_with("time conditional takes no mark")), "{e}");
    assert_eq!(s.next_seq, seq, "nothing was recorded");
    // a peer's mark on it is stored, never shown
    wire(&mut s, "b", 1, 0, tm(&id(5), Mark::Done, NOW));
    assert!(s.board_marks.contains_key(&id(5)));
    assert!(task_marks(&mut s, &id(5)).is_empty());
    mark(&mut s, &id(2), Mark::Working).expect("a work task takes one");
}

#[test]
fn the_own_stamp_stays_monotone_across_a_restart_and_a_clock_stepping_back() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let t = id(2);
    let (mut s, _tmp, dir) = stored_at(&b, "a");
    all_capable(&mut s, &["b", "c"]);
    mark(&mut s, &t, Mark::Working).expect("1");
    mark(&mut s, &t, Mark::Done).expect("2");
    wire(&mut s, "b", 1, 0, tm(&t, Mark::Problem, NOW + 5));
    let mut held = Mark::Done;
    for snapshot in [false, true] {
        s = reopen(s, &dir, &b, "a", snapshot);
        // the clock stepped back five minutes (beyond ten it restarts)
        s.presence.clock_override = Some(T - 300);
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
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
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
fn marks_survive_a_compaction_while_the_task_is_open() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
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

#[test]
fn a_zero_stamp_is_refused_and_a_future_one_clamped() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let mut s = seat_at("b", &b);
    wire(&mut s, "a", 1, 0, tm(&id(2), Mark::Done, 0));
    assert!(s.board_marks.is_empty(), "n = 0 is no mark");
    wire(&mut s, "a", 2, 1, tm(&id(2), Mark::Done, NOW + 365 * DAY_MS));
    assert_eq!(mark_of(&s, &id(2), "a"), Some(Mark::Done), "a year ahead is kept, clamped");
}

/// The view hides a closed task's marks and a removed task's; the fold
/// drops none of them (a block may still be swapped out).
#[test]
fn the_fold_drops_no_mark() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2), task(4)]));
    let mut s = seat_at("c", &b);
    wire(&mut s, "a", 1, 0, tm(&id(2), Mark::Done, NOW));
    wire(&mut s, "a", 2, 1, tm(&id(4), Mark::Done, NOW));
    s.receive_block(commit(&mut b, 2, pkg(vec![close(2)])));
    s.receive_block(commit(&mut b, 3, pkg(vec![json!({"act": "task_remove", "id": id(4)})])));
    assert!(s.board_marks.contains_key(&id(2)) && s.board_marks.contains_key(&id(4)), "{:?}", s.board_marks);
    assert!(task_marks(&mut s, &id(2)).is_empty(), "a closed task shows no marks");
    s.bump_applied_epoch();
    s.refresh_board_fold();
    assert_eq!(s.board_marks.len(), 2, "a refold drops nothing either");
}

/// A block closed the task; a lower contender at its height replaces it
/// and the task is open again - with its marks.
#[test]
fn a_tip_swap_that_reopens_a_closed_task_keeps_its_marks() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let base = b.clone();
    let close = commit(&mut b, 2, pkg(vec![close(2)]));
    let mut s = seat_at("c", &base);
    wire(&mut s, "a", 1, 0, tm(&id(2), Mark::Working, NOW));
    s.receive_block(close.clone());
    assert!(task_marks(&mut s, &id(2)).is_empty(), "closed");
    let than = crate::chain::block_hash(&base.republic_id, &close);
    let rename = (0..40u64)
        .map(|i| {
            let p = pkg(vec![json!({"act": "task_set", "id": id(2), "fields": {"title": format!("t{i}")}})]);
            base.seal(2, ChainChange::Applied { proposal_id: 50 + i, surface: Surface::Quests, payload: p }, &["a", "b"])
        })
        .find(|c| crate::chain::block_hash(&base.republic_id, c) < than)
        .expect("a lower contender");
    s.receive_block(rename);
    assert!(read(&mut s).tasks.iter().any(|x| x.id == id(2) && x.verdict.is_none()), "the task is open again");
    assert_eq!(task_marks(&mut s, &id(2)), [("a".to_string(), Mark::Working)]);
}

#[test]
fn a_mark_stamped_15_days_ago_waits_for_its_task() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let mut s = seat_at("b", &b);
    wire(&mut s, "a", 1, 0, tm(&id(4), Mark::Done, NOW - 15 * DAY_MS));
    assert!(s.board_marks.contains_key(&id(4)), "it arrived just now");
    s.receive_block(commit(&mut b, 2, pkg(vec![task(4)])));
    assert_eq!(task_marks(&mut s, &id(4)), [("a".to_string(), Mark::Done)]);
}

/// Both peers report this seat's head as theirs: the head is final.
fn finalize(s: &mut crate::State, seq: u64) {
    let head = s.chain.head.clone().expect("head");
    let known = vec![molt_core::HeightHash { height: head.height, hash: head.hash.clone() }];
    for from in ["b", "c"] {
        let env = EventEnvelope { prev_seq: 0, seq, ts: 1, by: from.to_string(), body: WorkspaceEvent::chain_request(head.height + 1, known.clone()) };
        s.cmd_net_delivered(from.to_string(), env, None).expect("acks");
    }
    assert!(s.is_final(head.height), "the head is final");
}

#[test]
fn compaction_drops_an_orphan_14_days_after_arrival_and_a_closed_tasks_marks_once_final() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2), task(4)]));
    let (mut s, _tmp, _dir) = stored_at(&b, "a");
    wire(&mut s, "b", 1, 0, tm(&id(8), Mark::Done, NOW));
    s.presence.clock_override = Some(T + 86_400);
    wire(&mut s, "b", 2, 1, tm(&id(9), Mark::Done, NOW));
    wire(&mut s, "b", 3, 2, tm(&id(2), Mark::Done, NOW));
    wire(&mut s, "b", 4, 3, tm(&id(4), Mark::Done, NOW));
    s.receive_block(commit(&mut b, 2, pkg(vec![close(4)])));
    // fourteen and a half days after the first arrival
    let later = T + 14 * 86_400 + 43_200;
    s.presence.clock_override = Some(later);
    s.compact_now(later, true);
    assert!(!s.board_marks.contains_key(&id(8)), "expired");
    assert!(s.board_marks.contains_key(&id(9)), "arrived a day later");
    assert!(s.board_marks.contains_key(&id(4)), "its closing block is not final");
    finalize(&mut s, 10);
    s.compact_now(later, true);
    assert!(!s.board_marks.contains_key(&id(4)), "final now");
    assert!(s.board_marks.contains_key(&id(2)), "an open task's mark never goes");
}

#[test]
fn a_seat_keeps_at_most_4096_marks_through_the_engine() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let mut s = seat_at("b", &b);
    // the lowest stamp sits on a known task
    wire(&mut s, "a", 1, 0, tm(&id(2), Mark::Done, NOW));
    for i in 0..4096u32 {
        let seq = 2 + u64::from(i);
        wire(&mut s, "a", seq, seq - 1, tm(&id(10_000 + i), Mark::Working, NOW + 1 + u64::from(i)));
    }
    let held = s.board_marks.values().filter(|by| by.contains_key("a")).count();
    assert_eq!(held, 4096);
    assert!(!s.board_marks.contains_key(&id(2)), "the lowest stamp went, known task or not");
}

/// Seat a's clock ran a year ahead when it marked; corrected, its next
/// mark wins at once on its own node and within ten minutes on a peer.
#[test]
fn a_corrected_clock_wins_again_at_once_here_and_within_ten_minutes_there() {
    let _rt = runtime();
    let _g = _rt.enter();
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let (mut a, _tmp, _dir) = stored_at(&b, "a");
    all_capable(&mut a, &["b", "c"]);
    let mut peer = seat_at("b", &b);
    a.presence.clock_override = Some(T + 365 * 86_400);
    mark(&mut a, &id(2), Mark::Done).expect("ahead");
    let ahead = *own_marks_sent(&a).last().expect("sent");
    wire(&mut peer, "a", 1, 0, tm(&id(2), Mark::Done, ahead));
    a.presence.clock_override = Some(T);
    mark(&mut a, &id(2), Mark::Working).expect("corrected");
    assert_eq!(mark_of(&a, &id(2), "a"), Some(Mark::Working), "at once on its own node");
    let now = *own_marks_sent(&a).last().expect("sent");
    assert!(now < ahead && now >= NOW, "{now}: the stamp restarted from the clock");
    wire(&mut peer, "a", 2, 1, tm(&id(2), Mark::Working, now));
    assert_eq!(mark_of(&peer, &id(2), "a"), Some(Mark::Done), "within ten minutes the clamp still holds");
    a.presence.clock_override = Some(T + 601);
    peer.presence.clock_override = Some(T + 601);
    mark(&mut a, &id(2), Mark::Problem).expect("later");
    let later = *own_marks_sent(&a).last().expect("sent");
    wire(&mut peer, "a", 3, 2, tm(&id(2), Mark::Problem, later));
    assert_eq!(mark_of(&peer, &id(2), "a"), Some(Mark::Problem), "past ten minutes it wins");
}

#[test]
fn a_receiver_two_days_behind_keeps_a_peers_marks_in_order() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), task(2)]));
    let mut slow = seat_at("b", &b);
    let theirs = NOW + 2 * DAY_MS;
    wire(&mut slow, "a", 1, 0, tm(&id(2), Mark::Working, theirs));
    assert_eq!(mark_of(&slow, &id(2), "a"), Some(Mark::Working));
    wire(&mut slow, "a", 2, 1, tm(&id(2), Mark::Done, theirs + 5_000));
    assert_eq!(mark_of(&slow, &id(2), "a"), Some(Mark::Done), "the peer's later mark wins");
}

