use super::*;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::board_fold;
use serde_json::{json, Value};

fn fold(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

fn board() -> Value {
    json!({"act": "board_add", "id": id(1), "title": "b", "state": "execution"})
}

fn task(n: u32) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(1), "title": "t"})
}

fn e(mark: Mark, n: u64) -> MarkEntry {
    MarkEntry { mark, n, eff: n, at: 0 }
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
            assert!(!set_mark(&mut marks, &t, "a", sent[i]), "an equal stamp changes nothing: {order:?}");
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
fn a_future_stamp_is_clamped_and_the_sender_order_breaks_a_tie() {
    let now = 1_000 * DAY_MS;
    let far = arrived(Mark::Done, now + 365 * DAY_MS, now);
    assert_eq!((far.eff, far.at), (now + AHEAD_MS, now), "kept, but capped ten minutes ahead");
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &id(2), "a", far);
    // the corrected sender's next mark: behind the clamp now, ahead of it later
    assert!(!set_mark(&mut marks, &id(2), "a", arrived(Mark::Working, now, now)));
    assert!(set_mark(&mut marks, &id(2), "a", arrived(Mark::Working, now + AHEAD_MS + 1, now + AHEAD_MS + 1)));
    // a receiver whose clock is behind: two clamped stamps tie, the sender's order decides
    let mut slow = BoardMarks::new();
    set_mark(&mut slow, &id(2), "a", arrived(Mark::Working, now + 2 * DAY_MS, now));
    assert!(set_mark(&mut slow, &id(2), "a", arrived(Mark::Done, now + 2 * DAY_MS + 5, now)));
    assert_eq!(mark_of(&slow, &id(2), "a"), Some(Mark::Done));
}

#[test]
fn an_own_mark_replaces_an_own_stamp_far_ahead_of_the_clock() {
    let now = 1_000 * DAY_MS;
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &id(2), "a", arrived(Mark::Done, now + 365 * DAY_MS, now + 365 * DAY_MS));
    assert!(set_own_mark(&mut marks, &id(2), "a", arrived(Mark::Working, now, now), now));
    assert_eq!(mark_of(&marks, &id(2), "a"), Some(Mark::Working));
    assert!(!set_own_mark(&mut marks, &id(2), "a", arrived(Mark::Done, now - 1, now), now), "an older own stamp still loses");
}

#[test]
fn compaction_drops_closed_tasks_and_orphans_14_days_after_arrival() {
    let st = fold(vec![
        vec![board(), task(2), task(4)],
        vec![json!({"act": "task_close", "id": id(4), "verdict": "discarded"})],
    ]);
    let now = 100 * DAY_MS;
    let mut marks = BoardMarks::new();
    set_mark(&mut marks, &id(2), "a", arrived(Mark::Done, 1, 0));
    set_mark(&mut marks, &id(4), "a", arrived(Mark::Done, 1, now));
    // stamped long ago, but it arrived here only a day ago
    set_mark(&mut marks, &id(8), "a", arrived(Mark::Done, 1, now - DAY_MS));
    set_mark(&mut marks, &id(9), "a", arrived(Mark::Done, now, now - ORPHAN_TTL_MS - 1));
    assert_eq!(prune_terminal(&mut marks, &st), 1);
    assert_eq!(expire_orphans(&mut marks, &st, now), 1);
    assert_eq!(marks.keys().cloned().collect::<Vec<_>>(), [id(2), id(8)], "a known task never expires");
}

#[test]
fn a_seat_keeps_at_most_4096_marks_the_highest_stamps() {
    let mut marks = BoardMarks::new();
    let over = u32::try_from(MARKS_PER_SEAT).expect("small") + 3;
    for i in 0..over {
        set_mark(&mut marks, &id(1000 + i), "a", e(Mark::Working, u64::from(i) + 1));
    }
    set_mark(&mut marks, &id(99), "b", e(Mark::Working, 1));
    assert_eq!(cap_seat(&mut marks, "a"), 3);
    assert!(!marks.contains_key(&id(1002)) && marks.contains_key(&id(1003)), "the lowest stamps went");
    assert!(marks.contains_key(&id(99)), "another seat's mark stays");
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

#[test]
fn an_open_work_task_takes_a_mark_a_closed_task_or_a_time_conditional_does_not() {
    let st = fold(vec![
        vec![
            board(),
            task(2),
            task(3),
            json!({"act": "task_add", "id": id(4), "board": id(1), "title": "w", "at": "2026-12-01T00:00"}),
        ],
        vec![json!({"act": "task_close", "id": id(3), "verdict": "done"})],
    ]);
    assert_eq!((task_open(&st, &id(2)), task_markable(&st, &id(2))), (Some(true), Some(true)));
    assert_eq!((task_open(&st, &id(3)), task_markable(&st, &id(3))), (Some(false), Some(false)));
    assert_eq!((task_open(&st, &id(4)), task_markable(&st, &id(4))), (Some(true), Some(false)), "a time conditional");
    assert_eq!((task_open(&st, &id(9)), task_markable(&st, &id(9))), (None, None));
    assert_eq!(task_open(&st, &id(1)), None, "a board is no task");
}
