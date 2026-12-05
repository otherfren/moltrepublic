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

fn e(mark: Mark, n: u64) -> MarkEntry {
    MarkEntry { mark, n }
}

fn mark_of(marks: &BoardMarks, task: &str, seat: &str) -> Option<Mark> {
    marks.get(task).and_then(|m| m.get(seat)).map(|e| e.mark)
}

#[test]
fn the_higher_n_wins_whatever_the_arrival_order() {
    let t = id(2);
    let sent = [e(Mark::Working, 10), e(Mark::Done, 20), e(Mark::None, 30), e(Mark::Problem, 40)];
    let orders: [[usize; 4]; 4] = [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1]];
    for order in orders {
        let mut marks = BoardMarks::new();
        for i in order {
            set_mark(&mut marks, &t, "a", sent[i]);
            assert!(!set_mark(&mut marks, &t, "a", sent[i]), "an equal n changes nothing: {order:?}");
        }
        assert_eq!(mark_of(&marks, &t, "a"), Some(Mark::Problem), "{order:?}");
    }
}

#[test]
fn a_removal_is_a_tombstone_an_older_mark_cannot_undo() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(set_mark(&mut marks, &t, "a", e(Mark::None, 2)));
    assert!(!set_mark(&mut marks, &t, "a", e(Mark::Done, 1)), "the older done arrived late");
    assert!(visible(&marks, &t).is_empty());
    assert!(!set_mark(&mut marks, &id(3), "a", e(Mark::Done, 0)), "n = 0 is no mark");
}

#[test]
fn red_beats_green_and_working_finishes_nothing() {
    let t = id(2);
    let mut marks = BoardMarks::new();
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "a", e(Mark::Working, 1));
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "b", e(Mark::Done, 1));
    assert!(finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", e(Mark::Problem, 1));
    assert!(!finished_by_marks(&marks, &t));
    set_mark(&mut marks, &t, "c", e(Mark::None, 2));
    assert!(finished_by_marks(&marks, &t));
}

#[test]
fn a_live_step_drops_a_removed_or_closed_task_never_an_unknown_one() {
    let before = fold(vec![vec![story_with_task(1, 2), story_with_task(3, 4), story_with_task(5, 6)]]);
    let mut marks = BoardMarks::new();
    for t in [2, 4, 6, 9] {
        set_mark(&mut marks, &id(t), "a", e(Mark::Done, 1));
    }
    let mut after = before.clone();
    let step = pkg(vec![
        json!({"act": "story_close", "id": id(1), "verdict": "done"}),
        json!({"act": "task_remove", "id": id(4)}),
    ]);
    board_fold_one(&mut after, &step, &seats());
    let mut gone = dropped_by_step(&marks, &before, &after);
    gone.sort();
    assert_eq!(gone, [id(2), id(4)], "task 6 stays open, task 9 may still arrive");
}

#[test]
fn a_refold_drops_closed_stories_only() {
    let st = fold(vec![
        vec![story_with_task(1, 2), story_with_task(3, 4)],
        vec![json!({"act": "story_close", "id": id(3), "verdict": "discarded"})],
    ]);
    let mut marks = BoardMarks::new();
    for t in [2, 4, 9] {
        set_mark(&mut marks, &id(t), "a", e(Mark::Done, 1));
    }
    assert_eq!(prune_terminal(&mut marks, &st), 1);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2), id(9)]);
}

#[test]
fn an_orphan_expires_after_14_days_a_known_task_never() {
    let st = fold(vec![vec![story_with_task(1, 2)]]);
    let now = 100 * DAY_MS;
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &id(2), "a", e(Mark::Done, 1));
    set_mark(&mut marks, &id(8), "a", e(Mark::Done, now - ORPHAN_TTL_MS - 1));
    set_mark(&mut marks, &id(9), "a", e(Mark::Done, now - ORPHAN_TTL_MS + 1));
    assert_eq!(expire_orphans(&mut marks, &st, now), 1);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2), id(9)]);
    assert!(orphan_expired(now - ORPHAN_TTL_MS - 1, now) && !orphan_expired(now - ORPHAN_TTL_MS + 1, now));
}

#[test]
fn a_seat_keeps_at_most_4096_orphans_the_newest() {
    let st = fold(vec![vec![story_with_task(1, 2)]]);
    let mut marks = BoardMarks::new();
    let over = u32::try_from(ORPHANS_PER_SEAT).expect("small") + 3;
    for i in 0..over {
        set_mark(&mut marks, &id(1000 + i), "a", e(Mark::Working, u64::from(i) + 1));
    }
    set_mark(&mut marks, &id(2), "a", e(Mark::Working, 1));
    set_mark(&mut marks, &id(99), "b", e(Mark::Working, 1));
    assert_eq!(cap_orphans(&mut marks, &st, "a"), 3);
    assert!(!marks.contains_key(&id(1002)) && marks.contains_key(&id(1003)), "the lowest n went");
    assert!(marks.contains_key(&id(2)), "a known task does not count");
    assert!(marks.contains_key(&id(99)), "another seat's orphan stays");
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
