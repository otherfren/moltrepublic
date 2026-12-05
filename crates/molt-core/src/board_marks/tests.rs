use super::*;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::{board_fold, GENERAL_BOARD_ID};
use serde_json::{json, Value};

fn fold(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

fn story_with_task(story: u32, task: u32) -> Value {
    json!({"act": "story_add", "id": id(story), "board": GENERAL_BOARD_ID, "title": "s",
           "tasks": [{"id": id(task), "title": "t"}]})
}

fn e(mark: Mark, inc: u64, n: u64, rev: u64) -> MarkEntry {
    MarkEntry { mark, n, inc, rev }
}

fn mark_of(marks: &BoardMarks, task: &str, seat: &str) -> Option<Mark> {
    marks.get(task).and_then(|m| m.get(seat)).map(|e| e.mark)
}

#[test]
fn the_higher_inc_then_n_wins_whatever_the_arrival_order() {
    let t = id(2);
    let sent = [e(Mark::Working, 0, 1, 1), e(Mark::Done, 0, 2, 1), e(Mark::None, 0, 3, 1), e(Mark::Problem, 7, 1, 1)];
    let orders: [[usize; 4]; 4] = [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1]];
    for order in orders {
        let mut marks = BoardMarks::new();
        for i in order {
            set_mark(&mut marks, &t, "a", sent[i]);
            assert!(!set_mark(&mut marks, &t, "a", sent[i]), "a duplicate changes nothing: {order:?}");
        }
        assert_eq!(mark_of(&marks, &t, "a"), Some(Mark::Problem), "the new device's first mark: {order:?}");
    }
}

#[test]
fn a_removal_is_a_tombstone_an_older_mark_cannot_undo() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(set_mark(&mut marks, &t, "a", e(Mark::None, 0, 2, 1)));
    assert!(!set_mark(&mut marks, &t, "a", e(Mark::Done, 0, 1, 1)), "the older done arrived late");
    assert!(visible(&marks, &t).is_empty());
    assert!(!set_mark(&mut marks, &t, "a", e(Mark::Done, 9, 0, 1)), "n starts at 1");
}

#[test]
fn red_beats_green_and_working_finishes_nothing() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "a", e(Mark::Working, 0, 1, 1));
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "b", e(Mark::Done, 0, 1, 1));
    assert!(finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", e(Mark::Problem, 0, 1, 1));
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", e(Mark::None, 0, 2, 1));
    assert!(finished_by_marks(&marks, &t));
}

#[test]
fn one_predicate_keeps_an_orphan_while_the_board_is_behind_and_drops_a_removed_task() {
    // rev 1: stories 1, 3; rev 2: story 3 discarded
    let st = fold(vec![
        vec![story_with_task(1, 2), story_with_task(3, 4)],
        vec![json!({"act": "story_close", "id": id(3), "verdict": "discarded"})],
    ]);
    assert_eq!(st.rev, 2);
    assert!(keeps(&st, &id(2), 1), "an open story's task");
    assert!(!keeps(&st, &id(4), 1), "a closed story's task");
    assert!(keeps(&st, &id(9), 3), "the sender is ahead: the block is on its way");
    assert!(!keeps(&st, &id(9), 2), "this board is level: the task was removed");
    let mut marks = BoardMarks::new();
    for (t, rev) in [(2, 1), (4, 1), (9, 3), (8, 2)] {
        set_mark(&mut marks, &id(t), "a", e(Mark::Done, 0, 1, rev));
    }
    assert_eq!(prune(&mut marks, &st), 2);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2), id(9)]);
}

#[test]
fn a_seat_keeps_at_most_64_orphans_the_newest() {
    let st = BoardsState::default();
    let mut marks = BoardMarks::new();
    for i in 0..70u32 {
        set_mark(&mut marks, &id(100 + i), "a", e(Mark::Working, 0, u64::from(i) + 1, 9));
    }
    set_mark(&mut marks, &id(500), "b", e(Mark::Working, 0, 1, 9));
    assert_eq!(prune(&mut marks, &st), 6);
    assert_eq!(marks.len(), ORPHANS_PER_SEAT + 1, "b's one orphan stays");
    assert!(!marks.contains_key(&id(105)) && marks.contains_key(&id(106)), "the lowest n went");
}

#[test]
fn a_restored_block_drops_the_old_devices_marks_only() {
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &id(2), "a", e(Mark::Done, 0, 5, 1));
    set_mark(&mut marks, &id(3), "a", e(Mark::Done, 12, 1, 1));
    set_mark(&mut marks, &id(2), "b", e(Mark::Done, 0, 1, 1));
    assert_eq!(drop_below(&mut marks, "a", 12), 1);
    assert_eq!(mark_of(&marks, &id(2), "a"), None);
    assert_eq!(mark_of(&marks, &id(3), "a"), Some(Mark::Done), "the new device's mark");
    assert_eq!(mark_of(&marks, &id(2), "b"), Some(Mark::Done));
}

#[test]
fn the_mark_spellings_round_trip() {
    for m in [Mark::None, Mark::Working, Mark::Done, Mark::Problem] {
        assert_eq!(Mark::parse(m.as_str()), Some(m));
        assert_eq!(serde_json::to_value(m).expect("ser"), json!(m.as_str()));
    }
    assert_eq!(Mark::parse("green"), None);
    assert!(valid_task_id(&id(1)));
    assert!(!valid_task_id("ABCDEF0123456789abcdef0123456789"));
    assert!(!valid_task_id("abc"));
}
