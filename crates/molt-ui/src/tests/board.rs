// SPDX-License-Identifier: GPL-3.0-or-later
//! The read-only board (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7, C§7): the nav rows
//! and the table rows built from a `BoardView`.

use std::collections::BTreeSet;

use molt_core::board_fold::{board_fold_one, BoardsState, FoldStep, GENERAL_BOARD_ID};
use molt_core::board_view::{board_view_of, BoardView};
use serde_json::{json, Value};

use crate::board::{head, nav_rows, parse_view, resolve_selected, table_rows, BoardUi};
use crate::i18n::Lexicon;
use crate::{BoardNavRow, BoardTableRow};

pub(crate) fn id(n: u32) -> String {
    format!("{n:08x}{:024}", 0)
}

/// The boards after each package applies, in order.
pub(crate) fn fold(packages: Vec<Vec<Value>>) -> BoardView {
    let seats: BTreeSet<String> = ["a", "b"].into_iter().map(String::from).collect();
    let mut st = BoardsState::default();
    for acts in packages {
        let p = json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts});
        assert_eq!(board_fold_one(&mut st, &p, &seats), FoldStep::Applied, "the fixture applies");
    }
    board_view_of(&st)
}

pub(crate) fn board(n: u32, title: &str, state: &str) -> Value {
    json!({"act": "board_add", "id": id(n), "title": title, "state": state})
}

pub(crate) fn story(n: u32, board: &str, title: &str, tasks: Vec<Value>) -> Value {
    json!({"act": "story_add", "id": id(n), "board": board, "title": title, "tasks": tasks})
}

pub(crate) fn task(n: u32, title: &str, human: bool) -> Value {
    json!({"id": id(n), "title": title, "human": human})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "story_close", "id": id(n), "verdict": verdict})
}

fn labels(rows: &[BoardNavRow]) -> Vec<String> {
    rows.iter().map(|r| r.label.to_string()).collect()
}

fn table_labels(rows: &[BoardTableRow]) -> Vec<String> {
    rows.iter().map(|r| r.label.to_string()).collect()
}

/// Three boards: one finished, one running with two tasks, one planning
/// that waits for the running one.
fn three_boards() -> BoardView {
    fold(vec![
        vec![
            board(10, "run", "execution"),
            board(20, "old", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning", "waits_for": [id(10)]}),
            story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
            story(4, &id(20), "s4", vec![]),
        ],
        vec![close(4, "done")],
        vec![json!({"act": "board_set", "id": id(20), "fields": {"state": "finished"}})],
    ])
}

#[test]
fn the_nav_groups_boards_by_state_and_the_finished_group_folds_with_its_count() {
    let l = Lexicon::en();
    let v = three_boards();
    let folded = nav_rows(&v, &l, false);
    assert_eq!(labels(&folded), ["Planning", "General", "next", "Execution", "run", "Finished (1)"]);
    let heads: Vec<bool> = folded.iter().map(|r| r.header).collect();
    assert_eq!(heads, [true, false, false, true, false, true]);
    assert!(!folded[5].open, "the finished group starts folded");
    let open = nav_rows(&v, &l, true);
    assert_eq!(labels(&open).last().map(String::as_str), Some("old"));
    assert!(open[5].open);
    assert_eq!(open[6].group, 2);
}

#[test]
fn a_group_without_a_board_shows_no_heading() {
    let l = Lexicon::en();
    let v = board_view_of(&BoardsState::default());
    assert_eq!(labels(&nav_rows(&v, &l, false)), ["Planning", "General"]);
    let de = Lexicon::de();
    assert_eq!(labels(&nav_rows(&v, &de, false)), ["Planung", "Allgemein"], "the general board is localized");
}

#[test]
fn a_waiting_board_names_its_open_prerequisite_boards() {
    let l = Lexicon::en();
    let rows = nav_rows(&three_boards(), &l, true);
    let next = rows.iter().find(|r| r.label == "next").expect("next");
    assert_eq!(next.waits, "waits for: run");
    let run = rows.iter().find(|r| r.label == "run").expect("run");
    assert_eq!(run.waits, "", "nothing open to wait for");
}

#[test]
fn nav_progress_counts_tasks_or_the_stories_of_a_board_without_tasks() {
    let l = Lexicon::en();
    let rows = nav_rows(&three_boards(), &l, true);
    let run = rows.iter().find(|r| r.label == "run").expect("run");
    assert_eq!((run.done, run.total, run.number.as_str()), (0, 2, "0/2"));
    let old = rows.iter().find(|r| r.label == "old").expect("old");
    assert_eq!((old.done, old.total, old.number.as_str()), (1, 1, "1/1"), "no tasks: the story number");
    let general = rows.iter().find(|r| r.label == "General").expect("general");
    assert_eq!((general.done, general.total, general.number.as_str()), (0, 0, "0/0"));
}

#[test]
fn the_head_carries_both_numbers_or_the_stories_only() {
    let l = Lexicon::en();
    let v = three_boards();
    let h = head(&v, &id(10), &l).expect("run");
    assert_eq!((h.title.as_str(), h.state, h.done, h.total), ("run", 1, 0, 2));
    assert_eq!(h.numbers, "tasks 0/2 · stories 0/1");
    let h = head(&v, &id(20), &l).expect("old");
    assert_eq!((h.state, h.done, h.total, h.numbers.as_str()), (2, 1, 1, "stories 1/1"));
    let h = head(&v, &id(30), &l).expect("next");
    assert_eq!(h.waits, "waits for: run");
    let h = head(&v, GENERAL_BOARD_ID, &Lexicon::de()).expect("general");
    assert_eq!((h.title.as_str(), h.empty), ("Allgemein", true));
}

#[test]
fn the_selection_survives_and_falls_back_to_the_first_board() {
    let v = three_boards();
    assert_eq!(resolve_selected(&v, &id(10)), id(10));
    assert_eq!(resolve_selected(&v, &id(99)), GENERAL_BOARD_ID, "a vanished board");
    assert_eq!(resolve_selected(&v, ""), GENERAL_BOARD_ID);
}

/// One board with a story in each group: done, discarded, in progress,
/// waiting on a story, plus a wait story.
fn grouped() -> BoardView {
    let b = id(10);
    fold(vec![
        vec![
            board(10, "b", "execution"),
            story(1, &b, "alpha", vec![task(2, "t-a", false), task(3, "t-b", true)]),
            story(4, &b, "done one", vec![task(5, "t-c", false)]),
            story(6, &b, "dropped", vec![]),
            json!({"act": "story_add", "id": id(7), "board": b, "title": "later", "waits_for": [id(1)]}),
            json!({"act": "wait_add", "id": id(8), "board": b, "title": "pause", "at": "2026-12-01T09:30"}),
        ],
        vec![close(4, "done"), close(6, "discarded")],
    ])
}

#[test]
fn the_table_groups_stories_by_status_and_folds_the_finished_group() {
    let l = Lexicon::en();
    let ui = BoardUi::default();
    let rows = table_rows(&grouped(), &id(10), &ui.open, &l);
    assert_eq!(
        table_labels(&rows),
        ["In progress (2)", "alpha", "pause", "Waiting (1)", "later", "Finished (2)"]
    );
    let kinds: Vec<i32> = rows.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [0, 1, 1, 0, 1, 0]);
    let mut open = ui.open.clone();
    open.insert(format!("g:{}:2", id(10)));
    let rows = table_rows(&grouped(), &id(10), &open, &l);
    let tail: Vec<(String, i32)> = rows[5..].iter().map(|r| (r.label.to_string(), r.status)).collect();
    assert_eq!(
        tail,
        [("Finished (2)".to_string(), 2), ("done one".to_string(), 2), ("dropped".to_string(), 3)]
    );
}

#[test]
fn a_story_unfolds_to_its_tasks_and_stays_open_across_a_refresh() {
    let l = Lexicon::en();
    let mut ui = BoardUi::default();
    ui.adopt("w", grouped());
    let alpha = |rows: &[BoardTableRow]| rows.iter().find(|r| r.label == "alpha").cloned().expect("alpha");
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert!(alpha(&rows).foldable && !alpha(&rows).open);
    ui.toggle(&id(1));
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert!(alpha(&rows).open);
    assert_eq!(table_labels(&rows)[1..4], ["alpha", "t-a", "t-b"]);
    assert!(rows[3].human && !rows[2].human, "the human tag rides the task");
    assert_eq!(rows[2].kind, 2);
    // a refresh with a new task keeps the fold
    let v = fold(vec![
        vec![
            board(10, "b", "execution"),
            story(1, &id(10), "alpha", vec![task(2, "t-a", false), task(3, "t-b", true), task(9, "t-c", false)]),
        ],
    ]);
    ui.adopt("w", v);
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert_eq!(table_labels(&rows), ["In progress (1)", "alpha", "t-a", "t-b", "t-c"]);
    ui.toggle(&id(1));
    assert_eq!(table_rows(&ui.view, &id(10), &ui.open, &l).len(), 2);
    ui.toggle(&format!("g:{}:0", id(10)));
    assert_eq!(table_labels(&table_rows(&ui.view, &id(10), &ui.open, &l)), ["In progress (1)"]);
}

#[test]
fn a_workspace_switch_resets_the_folds_and_the_selection() {
    let mut ui = BoardUi::default();
    ui.adopt("w1", grouped());
    ui.toggle(&id(1));
    ui.selected = id(10);
    ui.adopt("w1", grouped());
    assert!(ui.open.contains(&id(1)) && ui.selected == id(10));
    ui.adopt("w2", grouped());
    assert!(!ui.open.contains(&id(1)));
    assert_eq!(ui.selected, "");
}

/// The table groups fold per board.
#[test]
fn a_group_fold_belongs_to_its_board() {
    let l = Lexicon::en();
    let v = fold(vec![vec![
        board(10, "a", "execution"),
        board(20, "b", "execution"),
        story(1, &id(10), "s-a", vec![]),
        story(2, &id(20), "s-b", vec![]),
    ]]);
    let mut ui = BoardUi::default();
    ui.adopt("w", v);
    ui.toggle(&format!("g:{}:0", id(10)));
    assert_eq!(table_labels(&table_rows(&ui.view, &id(10), &ui.open, &l)), ["In progress (1)"]);
    assert_eq!(table_labels(&table_rows(&ui.view, &id(20), &ui.open, &l)), ["In progress (1)", "s-b"]);
}

/// Only what folds enters the fold set: a task or a task-less story
/// never does.
#[test]
fn only_a_foldable_key_toggles() {
    let mut ui = BoardUi::default();
    ui.adopt("w", grouped());
    let before = ui.open.clone();
    for key in [id(2), id(7), "junk".to_string()] {
        ui.toggle(&key);
        assert_eq!(ui.open, before, "{key}");
    }
    for key in [id(1), format!("g:{}:1", id(10)), crate::board::FINISHED_KEY.to_string()] {
        ui.toggle(&key);
        assert!(ui.open.contains(&key), "{key}");
    }
}

#[test]
fn a_story_without_tasks_does_not_fold() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let later = rows.iter().find(|r| r.label == "later").expect("later");
    assert!(!later.foldable);
}

#[test]
fn a_waiting_story_names_planning_its_stories_and_the_boards() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let later = rows.iter().find(|r| r.label == "later").expect("later");
    assert_eq!(later.note, "waits for: alpha");
    let b = id(10);
    let v = fold(vec![vec![
        board(20, "first", "execution"),
        json!({"act": "board_add", "id": b, "title": "b", "state": "planning", "waits_for": [id(20)]}),
        story(1, &b, "s", vec![]),
    ]]);
    let rows = table_rows(&v, &b, &BoardUi::default().open, &l);
    let s = rows.iter().find(|r| r.label == "s").expect("s");
    assert_eq!(s.note, "waits for: board in planning, first");
    let rows = table_rows(&v, &b, &BoardUi::default().open, &Lexicon::de());
    let s = rows.iter().find(|r| r.label == "s").expect("s");
    assert_eq!(s.note, "wartet auf: Board in Planung, first");
}

#[test]
fn a_wait_story_shows_its_time() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let pause = rows.iter().find(|r| r.label == "pause").expect("pause");
    assert!(pause.wait);
    assert_eq!(pause.note, "not before 2026-12-01 09:30 UTC");
}

#[test]
fn the_rows_of_one_board_only() {
    let l = Lexicon::en();
    let v = three_boards();
    let rows = table_rows(&v, &id(10), &BoardUi::default().open, &l);
    assert_eq!(table_labels(&rows), ["In progress (1)", "s1"]);
    assert!(table_rows(&v, GENERAL_BOARD_ID, &BoardUi::default().open, &l).is_empty());
}

/// An absent board is the empty default; one that does not deserialize
/// shows no board at all rather than pass for a real empty one.
#[test]
fn a_board_that_does_not_deserialize_shows_no_board() {
    let l = Lexicon::en();
    assert_eq!(parse_view(None), board_view_of(&BoardsState::default()));
    let bad = parse_view(Some(&json!({"columns": []})));
    assert!(bad.boards.is_empty() && bad.stories.is_empty());
    assert!(nav_rows(&bad, &l, true).is_empty());
    assert_eq!(resolve_selected(&bad, ""), "");
    assert!(head(&bad, "", &l).is_none());
    let v = three_boards();
    let wire = serde_json::to_value(&v).expect("serialize");
    assert_eq!(parse_view(Some(&wire)), v);
}

/// A waits reference outside the view falls back to the short id.
#[test]
fn a_missing_waits_reference_reads_as_its_short_id() {
    let l = Lexicon::en();
    let mut v = grouped();
    let later = v.stories.iter_mut().find(|s| s.title == "later").expect("later");
    later.waits.stories = vec![id(77)];
    later.waits.boards = vec![id(88)];
    let rows = table_rows(&v, &id(10), &BoardUi::default().open, &l);
    let note = rows.iter().find(|r| r.label == "later").expect("later").note.to_string();
    let short = molt_core::board_fold::short_id;
    assert_eq!(note, format!("waits for: {}, {}", short(&id(77)), short(&id(88))));
    let mut v = three_boards();
    let next = v.boards.iter_mut().find(|b| b.title == "next").expect("next");
    next.waits_for_open = vec![id(99)];
    let row = nav_rows(&v, &l, false).into_iter().find(|r| r.label == "next").expect("next");
    assert_eq!(row.waits.as_str(), format!("waits for: {}", short(&id(99))));
}

/// Every board and notice string, in both languages.
#[test]
fn ui_strings_carry_no_em_dash() {
    let lex = include_str!("../i18n.rs");
    let lines: Vec<&str> = lex.lines().filter(|l| l.starts_with("    bd_") || l.starts_with("    nt_")).collect();
    assert!(lines.len() >= 16, "{} lines", lines.len());
    for line in lines {
        assert!(!line.contains('\u{2014}') && !line.contains("&mdash;"), "{line}");
    }
}

/// The chat entry: on every open story, on a closed one only while its
/// thread is alive; a live thread reads as such.
#[test]
fn a_story_offers_its_chat_while_open_or_alive() {
    let l = Lexicon::en();
    let mut open = BoardUi::default().open;
    open.insert(format!("g:{}:2", id(10)));
    let chat = |v: &BoardView, title: &str| {
        table_rows(v, &id(10), &open, &l).into_iter().find(|r| r.label == title).expect(title).chat
    };
    let mut v = grouped();
    assert_eq!((chat(&v, "alpha"), chat(&v, "done one"), chat(&v, "dropped")), (1, 0, 0));
    for s in v.stories.iter_mut().filter(|s| s.title == "alpha" || s.title == "done one") {
        s.chat = Some(format!("topic:story:{}", s.id));
    }
    assert_eq!((chat(&v, "alpha"), chat(&v, "done one")), (2, 2));
}

// ---- S7: the draft ----

use crate::board::{Form, Preview, MARK_ADDED, MARK_CHANGED, MARK_MOVED, MARK_REMOVED};
use molt_core::board_fold::{board_dry_run, board_fold};
use molt_core::board_review::WOULD_VOID_PREFIX;

/// The board the draft tests start from: `run` in execution with story
/// `s1` (tasks `t2`, `t3`) and `s4` waiting for it, `plan` in planning
/// with `s5`, and the General board.
fn before_acts() -> Vec<Value> {
    vec![
        board(10, "run", "execution"),
        board(20, "plan", "planning"),
        story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
        json!({"act": "story_add", "id": id(4), "board": id(10), "title": "s4", "waits_for": [id(1)]}),
        story(5, &id(20), "s5", vec![]),
    ]
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

pub(crate) fn state_of(base: &[Vec<Value>]) -> BoardsState {
    let applied: Vec<Value> = base.iter().cloned().map(pkg).collect();
    board_fold(&applied, &BTreeSet::new())
}

/// What the engine's preview answers: the core dry run over `base`.
fn dry(ui: &mut BoardUi, base: &[Vec<Value>]) {
    let (gen, rev, payload) = ui.preview_due().expect("the draft wants a dry run");
    let acts = payload["acts"].as_array().cloned().unwrap_or_default();
    let p = (!acts.is_empty()).then(|| pkg(acts));
    let d = board_dry_run(&state_of(base), p.as_ref()).expect("canonical");
    let advisories = d.void.iter().map(|f| format!("{WOULD_VOID_PREFIX}{}", f.reason.0)).collect();
    ui.adopt_preview(gen, rev, Preview { view: board_view_of(&d.state), advisories, refusals: Vec::new(), offers: d.offers });
}

fn preview_of(ui: &mut BoardUi) {
    dry(ui, &[before_acts()]);
}

/// A `BoardUi` editing [`before_acts`] with `run` selected, `s1` unfolded
/// and the empty draft's offers in.
fn drafting() -> BoardUi {
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(vec![before_acts()]));
    ui.selected = id(10);
    ui.toggle(&id(1));
    ui.editing = true;
    preview_of(&mut ui);
    ui
}

fn row<'a>(rows: &'a [BoardTableRow], label: &str) -> &'a BoardTableRow {
    rows.iter().find(|r| r.label == label).unwrap_or_else(|| panic!("no row {label}: {:?}", table_labels(rows)))
}

#[test]
fn staging_collects_acts_in_order_and_undo_takes_back_the_latest() {
    let mut ui = drafting();
    assert!(ui.draft.is_empty());
    let s = ui.stage_story(&id(10), "one");
    let t = ui.stage_task(&s, "a");
    ui.stage_task(&s, "b");
    let acts: Vec<&str> = ui.draft.iter().map(|a| a["act"].as_str().expect("act")).collect();
    assert_eq!(acts, ["story_add", "task_add", "task_add"]);
    assert_eq!(ui.draft[0]["board"], json!(id(10)));
    assert_eq!(ui.draft[1]["story"], json!(s));
    assert!(s.len() == 32 && t.len() == 32 && s != t, "ids minted here: {s} {t}");
    let gen = ui.gen;
    assert!(ui.undo());
    assert_eq!(ui.draft.len(), 2);
    assert!(ui.gen > gen, "an undo is a new draft");
    ui.discard();
    assert!(ui.draft.is_empty() && !ui.editing);
    assert!(!ui.undo(), "nothing to undo");
}

#[test]
fn the_package_carries_the_acts_and_a_count_summary() {
    let mut ui = drafting();
    assert!(ui.package().is_none(), "no draft, no package");
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    ui.stage_close(&id(1), "done");
    ui.stage_remove(&id(2));
    ui.stage_move(&id(4), molt_core::board_fold::GENERAL_BOARD_ID);
    let p = ui.package().expect("a package");
    assert_eq!(p["op"], json!("board_ops"));
    assert_eq!(p["acts"].as_array().map(Vec::len), Some(5));
    assert_eq!(p["summary"], json!("+2 ~1 -1 →1"));
    assert!(molt_core::board_fold::validate_board_payload(&p).is_ok(), "{p}");
    assert_eq!(p["acts"][3], json!({"act": "task_remove", "id": id(2)}));
}

/// Review 5: `base_rev` is the board the draft was started on, stored with it.
#[test]
fn base_rev_is_the_board_the_draft_started_on() {
    let mut ui = drafting();
    let started = ui.view.rev;
    ui.stage_story(&id(10), "one");
    ui.adopt("w", fold(vec![before_acts(), vec![story(9, &id(10), "theirs", vec![])]]));
    assert_ne!(ui.view.rev, started);
    assert_eq!(ui.package().expect("a package")["base_rev"], json!(started));
    let stored = ui.draft_json();
    let mut again = drafting();
    assert!(again.load_draft("w", &stored));
    assert_eq!(again.package().expect("restored")["base_rev"], json!(started));
    ui.discard();
    ui.stage_story(&id(10), "two");
    assert_eq!(ui.package().expect("a package")["base_rev"], json!(ui.view.rev), "a new draft, a new start");
}

#[test]
fn the_state_badge_and_the_plus_stage_board_acts() {
    let mut ui = drafting();
    ui.stage_state(&id(10), 2);
    assert_eq!(ui.draft[0], json!({"act": "board_set", "id": id(10), "fields": {"state": "finished"}}));
    let b = ui.stage_board("next");
    assert_eq!(ui.draft[1], json!({"act": "board_add", "id": b, "title": "next", "state": "planning"}));
    assert_eq!(ui.selected, b, "the new board is selected");
    ui.stage_remove(&b);
    assert_eq!(ui.draft[2], json!({"act": "board_remove", "id": b}));
}

#[test]
fn the_draft_round_trips_through_its_stored_form() {
    let mut ui = drafting();
    assert_eq!(ui.draft_json(), "", "an empty draft stores nothing");
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    let stored = ui.draft_json();
    let mut again = drafting();
    assert!(again.load_draft("w", &stored));
    assert_eq!(again.draft, ui.draft);
    assert!(again.editing);
    let mut other = drafting();
    assert!(!other.load_draft("other", &stored), "another workspace's answer");
    let mut bad = drafting();
    assert!(!bad.load_draft("w", "{not json"));
    assert!(bad.draft.is_empty());
}

/// Review 7: an unknown version or a non-object act starts empty.
#[test]
fn a_stored_draft_of_another_version_or_shape_is_not_loaded() {
    for stored in [
        json!({"v": 2, "acts": [{"act": "story_add"}]}).to_string(),
        json!({"acts": [{"act": "story_add"}]}).to_string(),
        json!({"v": 1, "acts": ["story_add", 3]}).to_string(),
    ] {
        let mut ui = drafting();
        assert!(!ui.load_draft("w", &stored), "{stored}");
        assert!(ui.draft.is_empty());
    }
}

#[test]
fn a_preview_is_asked_once_per_draft_and_board() {
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(vec![before_acts()]));
    assert!(ui.preview_due().is_none(), "not editing, no draft");
    ui.editing = true;
    assert!(ui.preview_due().is_some(), "editing wants the offers");
    assert!(ui.preview_due().is_none(), "asked already");
    ui.stage_story(&id(10), "one");
    assert!(ui.preview_due().is_some(), "a new draft");
    ui.adopt("w", fold(vec![before_acts(), vec![story(9, &id(10), "theirs", vec![])]]));
    assert!(ui.preview_due().is_some(), "a new board");
}

/// Review 6: an answer for another draft or another board is dropped.
#[test]
fn a_dry_run_of_another_draft_or_board_is_dropped() {
    let mut ui = drafting();
    ui.stage_close(&id(1), "done");
    let (gen, rev, _) = ui.preview_due().expect("due");
    let stale = || Preview { advisories: vec!["would be void: x".into()], ..Preview::default() };
    ui.adopt_preview(gen - 1, rev, stale());
    ui.adopt_preview(gen, rev + 1, stale());
    assert_eq!(ui.void_line(&Lexicon::en()), "", "neither answer is taken");
    ui.adopt_preview(gen, rev, stale());
    assert_eq!(ui.void_line(&Lexicon::en()), "would be void: x");
}

#[test]
fn the_table_shows_the_draft_marked() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    ui.stage_close(&id(1), "done");
    ui.stage_remove(&id(4));
    preview_of(&mut ui);
    ui.toggle(&s);
    ui.open.insert(format!("g:{}:2", id(10)));
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "one").mark, MARK_ADDED);
    assert_eq!(row(&rows, "a").mark, MARK_ADDED);
    assert_eq!(row(&rows, "s1").mark, MARK_CHANGED);
    assert_eq!(row(&rows, "s1").status, 2, "shown after the package: done");
    assert_eq!(row(&rows, "s4").mark, MARK_REMOVED, "a removed story stays visible, marked");
    assert_eq!(row(&rows, "t2").mark, 0);
    let nav = ui.nav(&l);
    assert_eq!(nav.iter().find(|r| r.label == "run").expect("run").mark, MARK_CHANGED, "the nav marks every board the draft touches");
    assert_eq!(nav.iter().find(|r| r.label == "General").expect("general").mark, 0);
}

/// Review 4: what a row offers is the dry run's, not a rule of the GUI.
#[test]
fn a_row_offers_what_the_dry_run_offers() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let rows = ui.rows(&l);
    let ids = |r: &BoardTableRow| slint::Model::iter(&r.move_ids).map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(row(&rows, "s4").can_move, "a waiting story, another board exists");
    assert_eq!(ids(row(&rows, "s4")), [molt_core::board_fold::GENERAL_BOARD_ID.to_string(), id(20)]);
    assert!(!row(&rows, "s1").can_move, "in progress does not move");
    assert!(row(&rows, "s1").can_task && row(&rows, "s1").can_done && row(&rows, "s1").can_remove && row(&rows, "s1").can_edit);
    assert!(row(&rows, "t2").can_remove && row(&rows, "t2").can_edit && !row(&rows, "t2").can_task);
    // scenario A: the board goes back to planning in the draft; s1 met it running
    ui.stage_state(&id(10), 0);
    preview_of(&mut ui);
    assert!(!row(&ui.rows(&l), "s1").can_move, "the fold judges the state the package met");
    // scenario B: a story the draft adds on a running board moves
    let s = ui.stage_story(&id(10), "fresh");
    preview_of(&mut ui);
    assert!(row(&ui.rows(&l), "fresh").can_move, "{s} counts as waiting");
    let mut ui = drafting();
    ui.stage_move(&id(5), &id(10));
    ui.stage_remove(&id(20));
    ui.stage_remove(&id(4));
    preview_of(&mut ui);
    let nav = ui.nav(&l);
    assert_eq!(nav.iter().find(|r| r.label == "plan").expect("plan").mark, MARK_REMOVED, "a removed board stays listed");
    assert_eq!(nav.iter().find(|r| r.label == "run").expect("run").mark, MARK_CHANGED, "it receives a story");
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "s5").mark, MARK_MOVED);
    let gone = row(&rows, "s4");
    assert_eq!(gone.mark, MARK_REMOVED);
    assert!(!gone.can_task && !gone.can_remove && !gone.can_done && !gone.can_edit, "a removed row offers nothing");
}

/// Without a dry run in, nothing is offered.
#[test]
fn no_dry_run_offers_nothing() {
    let l = Lexicon::en();
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(vec![before_acts()]));
    ui.selected = id(10);
    let rows = ui.rows(&l);
    assert!(rows.iter().all(|r| !(r.can_edit || r.can_remove || r.can_done || r.can_task || r.can_move)));
}

#[test]
fn a_void_draft_says_why_in_the_ui_language() {
    let mut ui = drafting();
    ui.stage_close(&id(1), "done");
    let (gen, rev, payload) = ui.preview_due().expect("due");
    assert!(payload["acts"].is_array());
    let p = Preview { advisories: vec!["would be void: 00000001 unknown story".to_string()], ..Preview::default() };
    ui.adopt_preview(gen, rev, p);
    assert_eq!(ui.void_line(&Lexicon::en()), "would be void: 00000001 unknown story");
    assert_eq!(ui.void_line(&Lexicon::de()), "wäre nichtig: 00000001 unknown story");
    ui.discard();
    assert_eq!(ui.void_line(&Lexicon::en()), "", "no draft, no void");
}

/// Review 3: what propose would refuse is its own line, not a void.
#[test]
fn a_refusal_is_its_own_line() {
    let mut ui = drafting();
    ui.stage_close(&id(1), "done");
    let (gen, rev, _) = ui.preview_due().expect("due");
    ui.adopt_preview(gen, rev, Preview { refusals: vec!["wait story not due: x".into()], ..Preview::default() });
    assert_eq!(ui.void_line(&Lexicon::en()), "cannot propose: wait story not due: x");
    assert_eq!(ui.void_line(&Lexicon::de()), "nicht vorschlagbar: wait story not due: x");
}

/// Review 1 and 2: one propose at a time; what was staged meanwhile stays.
#[test]
fn a_propose_in_flight_takes_its_acts_and_leaves_the_later_ones() {
    let mut ui = drafting();
    ui.stage_story(&id(10), "one");
    ui.stage_story(&id(10), "two");
    let sent = ui.send().expect("a package");
    assert_eq!(sent["acts"].as_array().map(Vec::len), Some(2));
    assert!(ui.send().is_none(), "a second click sends nothing");
    let late = ui.stage_story(&id(10), "three");
    ui.sent(true);
    assert_eq!(ui.draft.len(), 1, "the sent acts leave");
    assert_eq!(ui.draft[0]["id"], json!(late));
    assert!(ui.send().is_some(), "free again");
    ui.sent(false);
    assert_eq!(ui.draft.len(), 1, "a refusal keeps the draft");
    ui.send();
    ui.sent(true);
    assert!(ui.draft.is_empty() && !ui.editing);
}

/// Review 10: one render builds the board after the draft once.
#[test]
fn a_render_builds_one_frame() {
    let l = Lexicon::en();
    let mut ui = drafting();
    ui.stage_close(&id(1), "done");
    preview_of(&mut ui);
    let before = crate::board::draft_frames();
    let f = ui.frame();
    ui.resolve(&f);
    let rows = ui.rows_in(&f, &l);
    let _ = (ui.nav_in(&f, &l), ui.head_in(&f, &l), ui.manage_rows(&f, &l), ui.nothing_in(&f, &rows), ui.void_line(&l));
    assert_eq!(crate::board::draft_frames() - before, 1);
}

// ---- S7 round 2: editing in the draft ----

/// Stage `f` and dry-run the result.
fn staged(ui: &mut BoardUi, f: &Form) -> bool {
    let did = ui.stage_form(f);
    if did {
        preview_of(ui);
    }
    did
}

#[test]
fn editing_a_story_stages_only_the_changed_fields_and_undo_restores() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_edit(&id(1), &l).expect("s1 edits");
    assert_eq!((f.kind.as_str(), f.title.as_str(), f.a.as_str()), ("story", "s1", ""));
    assert!(!ui.stage_form(&f), "nothing changed, nothing staged");
    f.title = "one".into();
    f.c = "ready".into();
    assert!(staged(&mut ui, &f));
    assert_eq!(ui.draft, [json!({"act": "story_set", "id": id(1), "fields": {"title": "one", "preconditions": "ready"}})]);
    assert_eq!(row(&ui.rows(&l), "one").mark, MARK_CHANGED);
    assert!(ui.undo());
    assert_eq!(row(&ui.rows(&l), "s1").mark, 0, "undo restores");
}

#[test]
fn waits_for_is_edited_as_a_pick_from_the_boards_other_stories() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_edit(&id(4), &l).expect("s4 edits");
    assert_eq!(f.waits, [(id(1), "s1".to_string(), true)]);
    f.waits[0].2 = false;
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "story_set", "id": id(4), "fields": {"waits_for": []}}));
}

#[test]
fn a_new_story_carries_its_fields_and_a_new_wait_story_its_time() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_new("story", &id(10), &l);
    assert_eq!(f.waits.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["s1", "s4"]);
    f.title = "one".into();
    f.a = "it ships".into();
    f.waits[0].2 = true;
    assert!(ui.stage_form(&f));
    let s = ui.draft[0]["id"].as_str().expect("minted").to_string();
    assert_eq!(ui.draft[0], json!({"act": "story_add", "id": s, "board": id(10), "title": "one", "acceptance": "it ships", "waits_for": [id(1)]}));
    let mut w = ui.form_new("wait", &id(10), &l);
    w.title = "pause".into();
    w.a = "2026-12-01 09:30".into();
    assert!(staged(&mut ui, &w));
    let wid = ui.draft[1]["id"].as_str().expect("minted").to_string();
    assert_eq!(ui.draft[1], json!({"act": "wait_add", "id": wid, "board": id(10), "title": "pause", "at": "2026-12-01T09:30"}));
    let mut e = ui.form_edit(&wid, &l).expect("the staged wait story edits");
    assert_eq!((e.kind.as_str(), e.a.as_str()), ("wait", "2026-12-01 09:30"));
    e.a = "2026-12-02 10:00".into();
    assert!(ui.stage_form(&e));
    assert_eq!(ui.draft[2], json!({"act": "story_set", "id": wid, "fields": {"at": "2026-12-02T10:00"}}));
}

/// Review 9: a title of blanks is no title.
#[test]
fn a_blank_title_neither_enables_nor_stages() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_new("story", &id(10), &l);
    f.title = "  ".into();
    assert!(!f.ok());
    assert!(!ui.stage_form(&f));
    f.title = " one ".into();
    assert!(f.ok());
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0]["title"], json!("one"));
}

#[test]
fn a_task_edits_its_title_and_details_and_toggles_the_human_tag() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_edit(&id(2), &l).expect("t2 edits");
    assert_eq!(f.kind, "task");
    f.a = "the details".into();
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "task_set", "id": id(2), "fields": {"details": "the details"}}));
    ui.stage_human(&id(3));
    assert_eq!(ui.draft[1], json!({"act": "task_set", "id": id(3), "fields": {"human": false}}));
    let mut t = ui.form_new("task", &id(1), &l);
    t.title = "t9".into();
    t.a = "d".into();
    assert!(staged(&mut ui, &t));
    let tid = ui.draft[2]["id"].as_str().expect("minted").to_string();
    assert_eq!(ui.draft[2], json!({"act": "task_add", "id": tid, "story": id(1), "title": "t9", "details": "d"}));
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "t3").mark, MARK_CHANGED);
    assert!(!row(&rows, "t3").human, "shown after the package");
}

#[test]
fn a_board_edits_its_title_and_details_and_its_badge_offers_the_folds_steps() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let h = ui.head(&l).expect("run");
    assert_eq!(h.steps, [0], "open stories: back to planning only");
    assert!(h.can_edit && h.can_remove && h.can_story);
    let mut f = ui.form_edit(&id(10), &l).expect("run edits");
    assert_eq!(f.kind, "board");
    f.title = "go".into();
    f.a = "why".into();
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "board_set", "id": id(10), "fields": {"title": "go", "details": "why"}}));
    let mut b = ui.form_new("board", "", &l);
    b.title = "next".into();
    b.a = "later".into();
    assert!(ui.stage_form(&b));
    let bid = ui.draft[1]["id"].as_str().expect("minted").to_string();
    assert_eq!(ui.draft[1], json!({"act": "board_add", "id": bid, "title": "next", "details": "later", "state": "planning"}));
    assert_eq!(ui.selected, bid, "the new board is selected");
}

/// A closed story and a wait story offer what the fold takes of them.
#[test]
fn a_closed_story_and_a_wait_story_offer_what_the_fold_takes() {
    let l = Lexicon::en();
    let base = vec![
        before_acts(),
        vec![json!({"act": "wait_add", "id": id(6), "board": id(10), "title": "pause", "at": "2026-12-01T09:30"})],
        vec![close(4, "done")],
    ];
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(base.clone()));
    ui.selected = id(10);
    ui.editing = true;
    ui.open.insert(format!("g:{}:2", id(10)));
    dry(&mut ui, &base);
    let rows = ui.rows(&l);
    let done = row(&rows, "s4");
    assert!(!done.can_remove && !done.can_done && !done.can_discard && !done.can_edit && !done.can_task, "a done story stays as it is");
    let wait = row(&rows, "pause");
    assert!(wait.can_edit && wait.can_done && !wait.can_discard && !wait.can_task, "a wait story: done only, no tasks");
}

// ---- S8: the proposal view and versions ----

use crate::board::TakeOver;
use molt_core::board_view::Show;

/// A pending package of seat b's: story 7 with a task on `run`.
fn pending_pkg() -> Value {
    json!({"op": "board_ops", "summary": "theirs", "base_rev": 1, "acts": [
        {"act": "story_add", "id": id(70), "board": id(10), "title": "theirs", "tasks": [{"id": id(71), "title": "tt"}]},
        {"act": "story_close", "id": id(1), "verdict": "done"}
    ]})
}

fn with_pending() -> BoardUi {
    let mut ui = drafting();
    ui.adopt_pending([(7, pending_pkg())].into_iter().collect());
    ui
}

#[test]
fn a_pending_package_shows_as_the_board_with_its_acts_marked() {
    let l = Lexicon::en();
    let mut ui = with_pending();
    let s = ui.stage_story(&id(10), "mine");
    ui.show_proposal(7);
    let (_, _, payload) = ui.preview_due().expect("the proposal is dry-run");
    assert_eq!(payload["acts"], pending_pkg()["acts"], "its own acts, not the draft");
    let (gen, rev) = (ui.gen, ui.view.rev);
    let st = state_of(&[before_acts()]);
    let d = board_dry_run(&st, Some(&pkg(pending_pkg()["acts"].as_array().cloned().unwrap_or_default()))).expect("canonical");
    ui.adopt_preview(gen, rev, Preview { view: board_view_of(&d.state), offers: d.offers, ..Preview::default() });
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "theirs").mark, MARK_ADDED);
    assert!(!rows.iter().any(|r| r.label == "mine"), "the draft stays out of it");
    assert!(rows.iter().all(|r| !(r.can_edit || r.can_remove || r.can_move)), "a proposal is read, not edited");
    assert_eq!(ui.draft.len(), 1, "the draft is kept");
    ui.close_proposal();
    assert!(ui.preview_due().is_some(), "back to the draft");
    assert_eq!(ui.draft[0]["id"], json!(s));
}

#[test]
fn taking_over_loads_the_acts_and_names_the_version_replaced() {
    let mut ui = with_pending();
    ui.show_proposal(7);
    assert_eq!(ui.take_over(false), TakeOver::Done);
    assert_eq!(ui.viewing, None);
    assert_eq!(Value::from(ui.draft.clone()), pending_pkg()["acts"]);
    let p = ui.package().expect("a package");
    assert_eq!((p["replaces"].clone(), p["base_rev"].clone()), (json!("7"), json!(1)));
    let stored = ui.draft_json();
    let mut again = with_pending();
    assert!(again.load_draft("w", &stored));
    assert_eq!(again.package().expect("restored")["replaces"], json!("7"));
    ui.discard();
    ui.stage_story(&id(10), "fresh");
    assert!(ui.package().expect("a package").get("replaces").is_none(), "a new draft replaces nothing");
}

#[test]
fn taking_over_asks_before_it_replaces_a_draft() {
    let mut ui = with_pending();
    ui.stage_story(&id(10), "mine");
    ui.show_proposal(7);
    assert_eq!(ui.take_over(false), TakeOver::AskFirst);
    assert_eq!(ui.draft.len(), 1, "nothing replaced yet");
    assert_eq!(ui.take_over(true), TakeOver::Done);
    assert_eq!(ui.draft.len(), 2);
}

#[test]
fn a_decided_proposal_leaves_the_view() {
    let mut ui = with_pending();
    ui.show_proposal(7);
    ui.adopt_pending(std::collections::BTreeMap::new());
    assert_eq!(ui.viewing, None);
    assert_eq!(ui.take_over(false), TakeOver::Gone);
}

// ---- S9: filter, placeholder, management, marks ----

#[test]
fn the_filter_narrows_the_table_and_says_when_nothing_matches() {
    let l = Lexicon::en();
    let mut ui = drafting();
    ui.show = Show::Human;
    let rows = ui.rows(&l);
    assert!(rows.iter().any(|r| r.label == "t3") && !rows.iter().any(|r| r.label == "t2"), "{:?}", table_labels(&rows));
    assert!(!ui.nothing_matches(&l));
    ui.show = Show::Problem;
    assert!(ui.rows(&l).is_empty());
    assert!(ui.nothing_matches(&l), "a set filter that leaves nothing says so");
    ui.show = Show::Everything;
    assert!(!ui.nothing_matches(&l));
    ui.selected = molt_core::board_fold::GENERAL_BOARD_ID.to_string();
    ui.show = Show::Problem;
    assert!(!ui.nothing_matches(&l), "an empty board is no filter result");
}

#[test]
fn with_no_board_in_planning_the_group_offers_a_placeholder() {
    let l = Lexicon::en();
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(vec![vec![
        board(10, "run", "execution"),
        json!({"act": "board_set", "id": molt_core::board_fold::GENERAL_BOARD_ID, "fields": {"state": "execution"}}),
    ]]));
    let nav = ui.nav(&l);
    assert_eq!(nav[0].label, "Planning");
    assert!(nav[1].placeholder, "{:?}", labels(&nav));
    assert_eq!(nav[1].label, "Plan a new board");
    let with = drafting().nav(&l);
    assert!(!with.iter().any(|r| r.placeholder), "a board in planning: no placeholder");
}

#[test]
fn several_boards_are_managed_with_their_waits_for() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let rows = ui.manage_rows(&ui.frame(), &l);
    assert_eq!(rows.iter().map(|r| r.label.to_string()).collect::<Vec<_>>(), ["General", "plan", "run"]);
    assert!(rows.iter().all(|r| r.can_edit), "the dry run offers each its set");
    let mut f = ui.form_edit(&id(20), &l).expect("plan edits");
    assert_eq!(f.waits.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["General", "run"]);
    f.waits[1].2 = true;
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "board_set", "id": id(20), "fields": {"waits_for": [id(10)]}}));
    let mut one = BoardUi::default();
    one.adopt("w", fold(vec![]));
    assert!(one.manage_rows(&one.frame(), &l).is_empty(), "one board shows no management");
}

#[test]
fn a_task_row_shows_the_seats_marks_and_mine() {
    let l = Lexicon::en();
    let mut v = fold(vec![before_acts()]);
    for s in &mut v.stories {
        for t in &mut s.tasks {
            t.markable = true;
            if t.title == "t2" {
                t.marks = vec![
                    molt_core::board_view::SeatMark { seat: "a".into(), mark: molt_core::board_marks::Mark::Working },
                    molt_core::board_view::SeatMark { seat: "b".into(), mark: molt_core::board_marks::Mark::Problem },
                ];
                t.mine = true;
            }
        }
    }
    for b in &mut v.boards {
        b.problem = b.id == id(10);
    }
    let mut ui = BoardUi::default();
    ui.adopt("w", v);
    ui.me = "a".into();
    ui.selected = id(10);
    ui.toggle(&id(1));
    let rows = ui.rows(&l);
    let t2 = row(&rows, "t2");
    assert_eq!(t2.marks.as_str(), "▶️ a  ⚠️ b");
    assert_eq!(t2.my_mark, 1, "working");
    assert!(t2.markable);
    assert_eq!(row(&rows, "t3").my_mark, 0);
    let nav = ui.nav(&l);
    assert!(nav.iter().find(|r| r.label == "run").expect("run").problem, "the red dot");
    assert!(!nav.iter().find(|r| r.label == "plan").expect("plan").problem);
    assert!(ui.head(&l).expect("run").problem);
}

// ---- S8/S9 review ----

/// Review 2: a task takes a mark by the committed board: none for one the
/// draft only adds, still for one whose story the draft closes.
#[test]
fn markable_follows_the_committed_board() {
    let l = Lexicon::en();
    let mut v = fold(vec![before_acts()]);
    for t in v.stories.iter_mut().flat_map(|s| &mut s.tasks) {
        t.markable = true;
    }
    let mut ui = BoardUi::default();
    ui.adopt("w", v);
    ui.selected = id(10);
    ui.editing = true;
    ui.toggle(&id(1));
    ui.stage_task(&id(1), "fresh");
    ui.stage_close(&id(1), "done");
    preview_of(&mut ui);
    ui.open.insert(format!("g:{}:2", id(10)));
    let rows = ui.rows(&l);
    assert!(!row(&rows, "fresh").markable, "a task only the draft adds takes no mark");
    assert!(row(&rows, "t2").markable, "the engine still takes a mark on the committed task");
}

/// Review 3: nothing is staged while a proposal is shown.
#[test]
fn nothing_stages_while_a_proposal_is_shown() {
    let l = Lexicon::en();
    let mut ui = with_pending();
    ui.show_proposal(7);
    let gen = ui.gen;
    let mut f = ui.form_new("board", "", &l);
    f.title = "next".into();
    assert!(!ui.stage_form(&f));
    ui.stage_story(&id(10), "x");
    ui.stage_remove(&id(1));
    assert!(ui.draft.is_empty() && ui.gen == gen, "the hidden draft takes nothing");
}

/// Review 8: rows the draft marks stay under any filter; showing or
/// taking over a proposal clears the filter.
#[test]
fn the_filter_keeps_what_the_draft_marks() {
    let l = Lexicon::en();
    let mut ui = drafting();
    ui.stage_task(&id(1), "fresh");
    preview_of(&mut ui);
    ui.show = Show::Problem;
    let rows = ui.rows(&l);
    assert!(rows.iter().any(|r| r.label == "fresh"), "{:?}", table_labels(&rows));
    assert!(!rows.iter().any(|r| r.label == "t2"), "unmarked rows still filtered");
    let mut p = with_pending();
    p.show = Show::Mine;
    p.show_proposal(7);
    assert_eq!(p.show, Show::Everything);
    p.show = Show::Mine;
    assert_eq!(p.take_over(false), TakeOver::Done);
    assert_eq!(p.show, Show::Everything);
}

#[test]
fn a_row_the_draft_keeps_under_a_filter_stays_in_place() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let mut f = ui.form_edit(&id(2), &l).expect("t2 edits");
    f.title = "t2x".into();
    assert!(ui.stage_form(&f));
    preview_of(&mut ui);
    ui.show = Show::Human;
    let labels = table_labels(&ui.rows(&l));
    let at = |t: &str| labels.iter().position(|x| x == t).unwrap_or_else(|| panic!("no {t}: {labels:?}"));
    assert!(at("t2x") < at("t3"), "{labels:?}");
}
