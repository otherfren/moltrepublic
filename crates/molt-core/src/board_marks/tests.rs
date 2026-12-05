use super::*;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::{board_fold, board_fold_one, GENERAL_BOARD_ID};
use serde_json::{json, Value};

fn fold(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

fn story_with_task(story: u32, task: u32) -> Value {
    json!({"act": "story_add", "id": id(story), "board": GENERAL_BOARD_ID, "title": "s",
           "tasks": [{"id": id(task), "title": "t"}]})
}

fn mark_of(marks: &BoardMarks, task: &str, seat: &str) -> Option<Mark> {
    marks.get(task).and_then(|m| m.get(seat)).map(|e| e.mark)
}

#[test]
fn the_higher_n_wins_whatever_the_arrival_order() {
    let t = id(2);
    let sent = [(Mark::Working, 1), (Mark::Done, 2), (Mark::None, 3), (Mark::Problem, 4)];
    let orders: [[usize; 4]; 4] = [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1]];
    for order in orders {
        let mut marks = BoardMarks::new();
        for i in order {
            let (m, n) = sent[i];
            set_mark(&mut marks, &t, "a", m, n);
            // a duplicate changes nothing
            assert!(!set_mark(&mut marks, &t, "a", m, n), "{order:?}");
        }
        assert_eq!(mark_of(&marks, &t, "a"), Some(Mark::Problem), "{order:?}");
    }
}

#[test]
fn a_removal_is_a_tombstone_an_older_mark_cannot_undo() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(set_mark(&mut marks, &t, "a", Mark::None, 2));
    assert!(!set_mark(&mut marks, &t, "a", Mark::Done, 1), "the older done arrived late");
    assert!(visible(&marks, &t).is_empty());
    assert!(!set_mark(&mut marks, &t, "a", Mark::Done, 0), "n starts at 1");
}

#[test]
fn seats_hold_their_marks_apart() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &t, "a", Mark::Done, 5);
    set_mark(&mut marks, &t, "b", Mark::Working, 1);
    assert_eq!(visible(&marks, &t), [("a".to_string(), Mark::Done), ("b".to_string(), Mark::Working)]);
    assert!(forget_seat(&mut marks, "a"));
    assert_eq!(visible(&marks, &t), [("b".to_string(), Mark::Working)]);
    assert!(forget_seat(&mut marks, "b"));
    assert!(marks.is_empty(), "an emptied task leaves no entry");
}

#[test]
fn red_beats_green_and_working_finishes_nothing() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "a", Mark::Working, 1);
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "b", Mark::Done, 1);
    assert!(finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", Mark::Problem, 1);
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", Mark::None, 2);
    assert!(finished_by_marks(&marks, &t));
}

#[test]
fn a_fold_step_drops_the_marks_of_a_closed_story_and_a_removed_task_only() {
    let mut before = fold(vec![vec![story_with_task(1, 2), story_with_task(3, 4), story_with_task(5, 6)]]);
    let mut marks = BoardMarks::new();
    for t in [2, 4, 6, 9] {
        set_mark(&mut marks, &id(t), "a", Mark::Done, 1);
    }
    let mut after = before.clone();
    let step = pkg(vec![
        json!({"act": "story_close", "id": id(1), "verdict": "done"}),
        json!({"act": "task_remove", "id": id(4)}),
    ]);
    board_fold_one(&mut after, &step, &seats());
    let mut gone = dropped_by_step(&marks, &before, &after);
    gone.sort();
    assert_eq!(gone, [id(2), id(4)], "task 6 stays open, task 9 was never on the board");

    before = after.clone();
    board_fold_one(&mut after, &pkg(vec![json!({"act": "board_remove", "id": GENERAL_BOARD_ID}),
        json!({"act": "board_add", "id": id(20), "title": "b", "state": "planning"})]), &seats());
    assert!(dropped_by_step(&marks, &before, &after).contains(&id(6)), "the board took its stories");
}

#[test]
fn prune_drops_terminal_always_and_unknown_on_request() {
    let st = fold(vec![
        vec![story_with_task(1, 2), story_with_task(3, 4)],
        vec![json!({"act": "story_close", "id": id(3), "verdict": "discarded"})],
    ]);
    let mut marks = BoardMarks::new();
    for t in [2, 4, 9] {
        set_mark(&mut marks, &id(t), "a", Mark::Done, 1);
    }
    assert_eq!(prune(&mut marks, &st, false), 1);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2), id(9)], "an unknown task may still arrive");
    assert_eq!(prune(&mut marks, &st, true), 1);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2)]);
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
