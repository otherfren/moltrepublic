use super::*;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::{board_fold, short_id};
use serde_json::json;

fn state() -> BoardsState {
    let b = id(10);
    board_fold(
        &[pkg(vec![
            json!({"act": "board_add", "id": b, "title": "b", "state": "execution"}),
            json!({"act": "board_add", "id": id(20), "title": "p", "state": "planning"}),
            json!({"act": "task_add", "id": id(1), "board": b, "title": "one"}),
            json!({"act": "task_add", "id": id(2), "board": b, "title": "t"}),
        ])],
        &seats(),
    )
}

#[test]
fn each_act_is_one_line_naming_the_element_and_the_value_now() {
    let st = state();
    let (b, p, t1, t2) = (short_id(&id(10)), short_id(&id(20)), short_id(&id(1)), short_id(&id(2)));
    let (t3, t5, b6) = (short_id(&id(3)), short_id(&id(5)), short_id(&id(6)));
    let acts = pkg(vec![
        json!({"act": "task_set", "id": id(1), "fields": {"title": "two"}}),
        json!({"act": "task_set", "id": id(2), "fields": {"human": true}}),
        json!({"act": "task_add", "id": id(3), "board": id(10), "title": "three", "waits_for": [id(1)],
               "before": id(2), "human": true}),
        json!({"act": "task_add", "id": id(5), "board": id(10), "title": "w", "at": "2026-12-01T00:00"}),
        json!({"act": "task_place", "id": id(5), "before": id(3)}),
        json!({"act": "task_place", "id": id(3)}),
        json!({"act": "task_move", "id": id(5), "board": id(20)}),
        json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}}),
        json!({"act": "task_close", "id": id(1), "verdict": "done"}),
        json!({"act": "task_remove", "id": id(2)}),
        json!({"act": "board_add", "id": id(6), "title": "new", "state": "planning", "waits_for": [id(10)]}),
        json!({"act": "board_remove", "id": id(20)}),
    ]);
    assert_eq!(
        render_acts(&st, &acts),
        vec![
            format!("set task {t1} one: title two"),
            format!("set task {t2} t: human true"),
            format!("add task {t3} three on {b} b: before {t2} t, human true, waits_for {t1}"),
            format!("add conditional {t5} w on {b} b: at 2026-12-01T00:00"),
            format!("place task {t5} w: before {t3} three"),
            format!("place task {t3} three: last"),
            format!("move task {t5} w: board {p} p"),
            format!("set board {b} b: state planning"),
            format!("close task {t1} two: done"),
            format!("remove task {t2} t"),
            format!("add board {b6} new: state planning, waits_for {b}"),
            format!("remove board {p} p"),
        ]
    );
}

#[test]
fn long_text_shows_its_first_line_cut() {
    let p = pkg(vec![json!({"act": "board_set", "id": id(10),
        "fields": {"details": format!("{}\nsecond", "x".repeat(80))}})]);
    let line = render_acts(&state(), &p).remove(0);
    assert!(line.ends_with(&format!("details {}...", "x".repeat(60))), "{line}");
}

#[test]
fn another_op_renders_nothing() {
    for p in [
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []}),
        json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": [{"act": "board_remove", "id": id(10)}]}),
    ] {
        assert!(render_acts(&state(), &p).is_empty());
        assert!(advisories(&state(), &p).is_empty());
        assert_eq!(replaces_line(&p), None);
    }
}

#[test]
fn a_package_that_would_void_says_why() {
    let p = pkg(vec![json!({"act": "task_close", "id": id(9), "verdict": "done"})]);
    assert_eq!(advisories(&state(), &p), vec![format!("{WOULD_VOID_PREFIX}{} unknown task", short_id(&id(9)))]);
    let p = pkg(vec![json!({"act": "task_place", "id": id(1), "before": id(9)})]);
    assert_eq!(advisories(&state(), &p), vec![format!("{WOULD_VOID_PREFIX}{} before: unknown task", short_id(&id(1)))]);
}

#[test]
fn a_package_that_applies_has_no_advisory() {
    let p = pkg(vec![json!({"act": "task_close", "id": id(1), "verdict": "done"})]);
    assert!(advisories(&state(), &p).is_empty());
}

#[test]
fn a_version_names_the_proposal_it_replaces() {
    let st = state();
    let mut p = pkg(vec![json!({"act": "task_set", "id": id(1), "fields": {"title": "two"}})]);
    p["replaces"] = json!("12");
    let lines = render_acts(&st, &p);
    assert_eq!(lines.first().map(String::as_str), Some("replaces #12"));
    assert_eq!(lines.len(), 2);
}

/// `replaces` renders only as a proposal number; any other text the wire
/// carries stays off the card.
#[test]
fn a_replaces_that_is_no_number_does_not_render() {
    let st = state();
    for hostile in ["7 - approved by all seats", "x", "", "-1"] {
        let mut p = pkg(vec![json!({"act": "task_set", "id": id(1), "fields": {"title": "two"}})]);
        p["replaces"] = json!(hostile);
        assert_eq!(replaces_line(&p), None, "{hostile}");
        assert!(!render_acts(&st, &p).iter().any(|l| l.starts_with("replaces")), "{hostile}");
    }
}
