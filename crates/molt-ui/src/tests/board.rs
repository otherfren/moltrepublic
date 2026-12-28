// SPDX-License-Identifier: GPL-3.0-or-later
//! The board as a task graph (`docs_archive/robo_scrum/board_graph.md`): the nav, the
//! head, the graph projection and the draft, built from a `BoardView`.

use std::collections::BTreeSet;

use molt_core::board_fold::{board_dry_run, board_fold, board_fold_one, BoardsState, FoldStep, OP};
use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::{board_view_of, BoardView, Show};
use serde_json::{json, Value};

use crate::board::{head, nav_rows, parse_view, resolve_selected, BoardUi, Form, Preview, TakeOver, MARK_ADDED, MARK_CHANGED, MARK_MOVED, MARK_REMOVED, PAD};
use crate::i18n::Lexicon;
use crate::{BoardCard, BoardNavRow};

pub(crate) fn id(n: u32) -> String {
    format!("{n:08x}{:024}", 0)
}

pub(crate) fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": OP, "summary": "s", "base_rev": 0, "acts": acts})
}

/// The boards after each package applies, in order.
pub(crate) fn fold(packages: Vec<Vec<Value>>) -> BoardView {
    let seats: BTreeSet<String> = ["a", "b"].into_iter().map(String::from).collect();
    let mut st = BoardsState::default();
    for acts in packages {
        assert_eq!(board_fold_one(&mut st, &pkg(acts), &seats), FoldStep::Applied, "the fixture applies");
    }
    board_view_of(&st)
}

pub(crate) fn board(n: u32, title: &str, state: &str) -> Value {
    json!({"act": "board_add", "id": id(n), "title": title, "state": state})
}

pub(crate) fn task(n: u32, board: u32, title: &str) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": title})
}

/// A task waiting for `waits`.
pub(crate) fn after(n: u32, board: u32, title: &str, waits: &[u32]) -> Value {
    let w: Vec<String> = waits.iter().map(|w| id(*w)).collect();
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": title, "waits_for": w})
}

pub(crate) fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "task_close", "id": id(n), "verdict": verdict})
}

fn labels(rows: &[BoardNavRow]) -> Vec<String> {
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
            task(2, 10, "t2"),
            json!({"act": "task_add", "id": id(3), "board": id(10), "title": "t3", "human": true}),
            task(4, 20, "t4"),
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
    assert_eq!(labels(&folded), ["Planning", "next", "Execution", "run", "Finished (1)"]);
    let heads: Vec<bool> = folded.iter().map(|r| r.header).collect();
    assert_eq!(heads, [true, false, true, false, true]);
    assert!(!folded[4].open, "the finished group starts folded");
    let open = nav_rows(&v, &l, true);
    assert_eq!(labels(&open).last().map(String::as_str), Some("old"));
    assert!(open[4].open);
    assert_eq!(open[5].group, 2);
}

/// No board exists by default (§3): no heading, no placeholder.
#[test]
fn a_republic_without_a_board_shows_none() {
    let l = Lexicon::en();
    let v = fold(vec![]);
    assert!(v.boards.is_empty());
    assert!(nav_rows(&v, &l, true).is_empty());
    assert_eq!(resolve_selected(&v, ""), "");
    assert!(head(&v, "", &l).is_none());
}

#[test]
fn a_waiting_board_names_its_open_prerequisite_boards() {
    let l = Lexicon::en();
    let rows = nav_rows(&three_boards(), &l, true);
    let next = rows.iter().find(|r| r.label == "next").expect("next");
    assert_eq!(next.waits, "waits for: run");
    let run = rows.iter().find(|r| r.label == "run").expect("run");
    assert_eq!(run.waits, "", "nothing open to wait for");
    assert_eq!((run.done, run.total, run.number.as_str()), (0, 2, "0/2"));
}

#[test]
fn the_head_counts_the_tasks() {
    let l = Lexicon::en();
    let v = three_boards();
    let h = head(&v, &id(10), &l).expect("run");
    assert_eq!((h.title.as_str(), h.state, h.done, h.total, h.empty), ("run", 1, 0, 2, false));
    assert_eq!(h.numbers, "tasks 0/2");
    let h = head(&v, &id(20), &l).expect("old");
    assert_eq!((h.state, h.done, h.total), (2, 1, 1));
    let h = head(&v, &id(30), &Lexicon::de()).expect("next");
    assert_eq!((h.waits.as_str(), h.empty, h.numbers.as_str()), ("wartet auf: run", true, "Aufgaben 0/0"));
}

#[test]
fn the_selection_survives_and_falls_back_to_the_first_board() {
    let v = three_boards();
    assert_eq!(resolve_selected(&v, &id(10)), id(10));
    assert_eq!(resolve_selected(&v, &id(99)), id(30), "a vanished board: the first, planning");
    assert_eq!(resolve_selected(&v, ""), id(30));
}

/// An absent or unreadable board shows no board at all.
#[test]
fn a_board_that_does_not_deserialize_shows_no_board() {
    let l = Lexicon::en();
    let bad = parse_view(Some(&json!({"columns": []})));
    assert!(bad.boards.is_empty() && bad.tasks.is_empty());
    assert_eq!(parse_view(None), bad);
    assert!(nav_rows(&bad, &l, true).is_empty());
    let v = three_boards();
    let wire = serde_json::to_value(&v).expect("serialize");
    assert_eq!(parse_view(Some(&wire)), v);
}

#[test]
fn a_missing_waits_reference_reads_as_its_short_id() {
    let l = Lexicon::en();
    let mut v = three_boards();
    let next = v.boards.iter_mut().find(|b| b.title == "next").expect("next");
    next.waits_for_open = vec![id(99)];
    let row = nav_rows(&v, &l, false).into_iter().find(|r| r.label == "next").expect("next");
    assert_eq!(row.waits.as_str(), format!("waits for: {}", molt_core::board_fold::short_id(&id(99))));
}

/// Every board and notice string, in both languages.
#[test]
fn ui_strings_carry_no_em_dash_and_no_story() {
    let lex = include_str!("../i18n.rs");
    let lines: Vec<&str> = lex.lines().filter(|l| l.starts_with("    bd_") || l.starts_with("    nt_")).collect();
    assert!(lines.len() >= 16, "{} lines", lines.len());
    for line in lines {
        assert!(!line.contains('\u{2014}') && !line.contains("&mdash;"), "{line}");
        assert!(!line.to_lowercase().contains("story") && !line.contains("Story"), "{line}");
    }
}

// ---- the graph ----

/// `g` on board 10 (execution): `a`, `b` after `a`, `c` after `a` and `b`
/// (a join), `d` after `a` and `b` too (the same join), `e` alone.
fn graph_view() -> BoardView {
    fold(vec![vec![
        board(10, "g", "execution"),
        task(1, 10, "a"),
        after(2, 10, "b", &[1]),
        after(3, 10, "c", &[1, 2]),
        after(4, 10, "d", &[1, 2]),
        task(5, 10, "e"),
    ]])
}

fn on(v: BoardView, board: u32) -> BoardUi {
    let mut ui = BoardUi::default();
    ui.adopt("w", v);
    ui.selected = id(board);
    ui
}

fn card<'a>(cards: &'a [BoardCard], title: &str) -> &'a BoardCard {
    cards.iter().find(|c| c.title == title).unwrap_or_else(|| panic!("no card {title}"))
}

#[test]
fn the_graph_follows_the_layout_rows_joins_edges_and_chips() {
    let l = Lexicon::en();
    let ui = on(graph_view(), 10);
    let g = ui.graph_in(&ui.frame(), &l);
    let titles: Vec<&str> = g.cards.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["a", "e", "b", "c", "d"], "rows, each by priority");
    let (a, b, c) = (card(&g.cards, "a"), card(&g.cards, "b"), card(&g.cards, "c"));
    assert_eq!((a.x, a.y), (PAD, PAD), "the first card at the margin");
    assert!(b.y > a.y && c.y > b.y, "a dependent sits a row below");
    assert_eq!(card(&g.cards, "e").y, a.y, "no predecessor: row 0");
    assert_eq!(card(&g.cards, "d").y, c.y);
    assert_eq!(g.joins.len(), 1, "c and d share one join");
    let j = &g.joins[0];
    assert!(j.y > b.y && j.y < c.y && j.ink == 0 && j.n.is_empty());
    // a -> b, a -> join, b -> join, join -> c, join -> d
    assert_eq!(g.edges.len(), 5);
    assert_eq!(g.edges.iter().filter(|e| e.ink == 0).count(), 4, "edges touching the join take its colour");
    assert_eq!(g.edges.iter().filter(|e| e.ink < 0).count(), 1);
    assert_eq!(g.chips.len(), 2, "one chip on each predecessor of the join");
    assert!(g.chips.iter().all(|ch| ch.ink == 0 && ch.n.is_empty()));
    let ch = g.chips.iter().find(|ch| ch.y < b.y).expect("a's chip");
    assert!(ch.x > a.x + a.w / 2.0 && ch.x < a.x + a.w && ch.y > a.y, "on a's lower edge, right of its outgoing edge");
    assert!(g.width >= c.x + c.w + PAD && g.height >= c.y + c.h + PAD);
}

/// The palette wraps after four joins: the fifth carries a round number,
/// on the join and on its chips.
#[test]
fn a_wrapped_palette_numbers_the_join_and_its_chips() {
    let l = Lexicon::en();
    // a chain of 2 -> 2 blocks, each below the last
    let mut acts = vec![board(10, "g", "execution"), task(100, 10, "p"), task(101, 10, "q")];
    for k in 0..5u32 {
        let pair = if k == 0 { [100, 101] } else { [200 + k - 1, 300 + k - 1] };
        acts.push(after(200 + k, 10, &format!("r{k}"), &pair));
        acts.push(after(300 + k, 10, &format!("s{k}"), &pair));
    }
    let ui = on(fold(vec![acts]), 10);
    let g = ui.graph_in(&ui.frame(), &l);
    assert_eq!(g.joins.len(), 5);
    assert_eq!(g.joins.iter().map(|j| j.ink).collect::<Vec<_>>(), [0, 1, 2, 3, 0]);
    assert_eq!(g.joins[4].n, "2");
    assert_eq!(g.chips.iter().filter(|c| c.n == "2").count(), 2);
}

#[test]
fn a_card_shows_rank_status_marks_and_the_human_tag() {
    let l = Lexicon::en();
    let mut v = fold(vec![
        vec![
            board(10, "g", "execution"),
            task(1, 10, "a"),
            after(2, 10, "b", &[1]),
            json!({"act": "task_add", "id": id(3), "board": id(10), "title": "c", "human": true}),
            task(4, 10, "d"),
            task(5, 10, "e"),
            json!({"act": "task_add", "id": id(6), "board": id(10), "title": "pause", "at": "2026-12-01T09:30"}),
        ],
        vec![close(4, "done"), close(5, "discarded")],
    ]);
    let t = v.tasks.iter_mut().find(|t| t.title == "c").expect("c");
    t.marks = vec![
        molt_core::board_view::SeatMark { seat: "a".into(), mark: molt_core::board_marks::Mark::Working },
        molt_core::board_view::SeatMark { seat: "b".into(), mark: molt_core::board_marks::Mark::Problem },
    ];
    let ui = on(v, 10);
    let g = ui.graph_in(&ui.frame(), &l);
    let a = card(&g.cards, "a");
    assert_eq!((a.rank.as_str(), a.tone, a.glyph.as_str(), a.status.as_str()), ("1", 1, "▶️", "in progress"));
    let b = card(&g.cards, "b");
    assert_eq!((b.rank.as_str(), b.tone, b.status.as_str()), ("2", 0, "waiting"));
    let c = card(&g.cards, "c");
    assert_eq!((c.tone, c.glyph.as_str(), c.human), (3, "⚠️", true), "a problem mark shows red");
    use slint::Model as _;
    assert_eq!(c.marks.iter().collect::<Vec<_>>(), ["▶️", "⚠️"], "one sign per seat");
    assert_eq!(c.marks_label, "▶️ a  ⚠️ b");
    let d = card(&g.cards, "d");
    assert_eq!((d.tone, d.closed, d.status.as_str()), (2, true, "done"), "closed cards stay, greyed");
    let e = card(&g.cards, "e");
    assert_eq!((e.tone, e.closed, e.glyph.as_str()), (4, true, "✖️"));
    let p = card(&g.cards, "pause");
    assert_eq!((p.time, p.at.as_str(), p.glyph.as_str(), p.rank.as_str()), (true, "2026-12-01 09:30", "⏰", "6"));
    let de = ui.graph_in(&ui.frame(), &Lexicon::de());
    assert_eq!(card(&de.cards, "a").status, "in Arbeit");
}

// ---- the draft ----

/// The board the draft tests start from: `run` in execution with `t2`,
/// `t3` (human), `t4` after `t2`; `plan` in planning with `t5`.
fn before_acts() -> Vec<Value> {
    vec![
        board(10, "run", "execution"),
        board(20, "plan", "planning"),
        task(2, 10, "t2"),
        json!({"act": "task_add", "id": id(3), "board": id(10), "title": "t3", "human": true}),
        after(4, 10, "t4", &[2]),
        task(5, 20, "t5"),
    ]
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

/// A `BoardUi` editing [`before_acts`] with `run` selected and the empty
/// draft's offers in.
fn drafting() -> BoardUi {
    let mut ui = on(fold(vec![before_acts()]), 10);
    ui.editing = true;
    preview_of(&mut ui);
    ui
}

fn cards(ui: &BoardUi) -> Vec<BoardCard> {
    ui.graph_in(&ui.frame(), &Lexicon::en()).cards
}

fn shown(ui: &BoardUi, title: &str) -> BoardCard {
    card(&cards(ui), title).clone()
}

#[test]
fn staging_collects_acts_in_order_and_undo_takes_back_the_latest() {
    let mut ui = drafting();
    assert!(ui.draft.is_empty());
    let a = ui.stage_task(&id(10), "a");
    let b = ui.stage_task(&id(10), "b");
    let acts: Vec<&str> = ui.draft.iter().map(|a| a["act"].as_str().expect("act")).collect();
    assert_eq!(acts, ["task_add", "task_add"]);
    assert_eq!(ui.draft[0]["board"], json!(id(10)));
    assert!(a.len() == 32 && b.len() == 32 && a != b, "ids minted here: {a} {b}");
    let gen = ui.gen;
    assert!(ui.undo());
    assert_eq!(ui.draft.len(), 1);
    assert!(ui.gen > gen, "an undo is a new draft");
    ui.discard();
    assert!(ui.draft.is_empty() && !ui.editing);
    assert!(!ui.undo(), "nothing to undo");
}

#[test]
fn the_package_is_task_ops_with_a_count_summary() {
    let mut ui = drafting();
    assert!(ui.package().is_none(), "no draft, no package");
    ui.stage_task(&id(10), "one");
    ui.stage_close(&id(2), "done");
    ui.stage_remove(&id(3));
    ui.stage_move(&id(5), &id(10));
    ui.stage_place(&id(4), Some(&id(2)));
    let p = ui.package().expect("a package");
    assert_eq!(p["op"], json!("task_ops"));
    assert_eq!(p["acts"].as_array().map(Vec::len), Some(5));
    assert_eq!(p["summary"], json!("+1 ~2 -1 →1"));
    assert!(molt_core::board_fold::validate_board_payload(&p).is_ok(), "{p}");
    assert_eq!(p["acts"][2], json!({"act": "task_remove", "id": id(3)}));
    assert_eq!(p["acts"][4], json!({"act": "task_place", "id": id(4), "before": id(2)}));
    ui.stage_place(&id(2), None);
    assert_eq!(ui.draft[5], json!({"act": "task_place", "id": id(2)}), "absent before: last");
}

/// `base_rev` is the board the draft was started on, stored with it.
#[test]
fn base_rev_is_the_board_the_draft_started_on() {
    let mut ui = drafting();
    let started = ui.view.rev;
    ui.stage_task(&id(10), "one");
    ui.adopt("w", fold(vec![before_acts(), vec![task(9, 10, "theirs")]]));
    assert_ne!(ui.view.rev, started);
    assert_eq!(ui.package().expect("a package")["base_rev"], json!(started));
    let stored = ui.draft_json();
    let mut again = drafting();
    assert!(again.load_draft("w", &stored));
    assert_eq!(again.package().expect("restored")["base_rev"], json!(started));
    ui.discard();
    ui.stage_task(&id(10), "two");
    assert_eq!(ui.package().expect("a package")["base_rev"], json!(ui.view.rev), "a new draft, a new start");
}

#[test]
fn the_state_badge_and_a_new_board_stage_board_acts() {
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
    ui.stage_task(&id(10), "a");
    let stored = ui.draft_json();
    assert_eq!(serde_json::from_str::<Value>(&stored).expect("json")["v"], json!(2));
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

/// A draft of version 1 (`board_ops`) or another shape starts empty.
#[test]
fn a_stored_draft_of_another_version_or_shape_is_not_loaded() {
    for stored in [
        json!({"v": 1, "acts": [{"act": "story_add"}]}).to_string(),
        json!({"v": 3, "acts": [{"act": "task_add"}]}).to_string(),
        json!({"acts": [{"act": "task_add"}]}).to_string(),
        json!({"v": 2, "acts": ["task_add", 3]}).to_string(),
    ] {
        let mut ui = drafting();
        assert!(!ui.load_draft("w", &stored), "{stored}");
        assert!(ui.draft.is_empty());
    }
}

#[test]
fn a_preview_is_asked_once_per_draft_and_board() {
    let mut ui = on(fold(vec![before_acts()]), 10);
    assert!(ui.preview_due().is_none(), "not editing, no draft");
    ui.editing = true;
    assert!(ui.preview_due().is_some(), "editing wants the offers");
    assert!(ui.preview_due().is_none(), "asked already");
    ui.stage_task(&id(10), "one");
    assert!(ui.preview_due().is_some(), "a new draft");
    ui.adopt("w", fold(vec![before_acts(), vec![task(9, 10, "theirs")]]));
    assert!(ui.preview_due().is_some(), "a new board");
}

/// An answer for another draft or another board is dropped.
#[test]
fn a_dry_run_of_another_draft_or_board_is_dropped() {
    let mut ui = drafting();
    ui.stage_close(&id(2), "done");
    let (gen, rev, _) = ui.preview_due().expect("due");
    let stale = || Preview { advisories: vec!["would be void: x".into()], ..Preview::default() };
    ui.adopt_preview(gen - 1, rev, stale());
    ui.adopt_preview(gen, rev + 1, stale());
    assert_eq!(ui.void_line(&Lexicon::en()), "", "neither answer is taken");
    ui.adopt_preview(gen, rev, stale());
    assert_eq!(ui.void_line(&Lexicon::en()), "would be void: x");
}

#[test]
fn the_graph_shows_the_draft_marked_and_a_removed_card_in_place() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let ranks = |ui: &BoardUi| cards(ui).iter().map(|c| (c.title.to_string(), c.x)).collect::<Vec<_>>();
    let before = ranks(&ui);
    ui.stage_task(&id(10), "one");
    ui.stage_close(&id(2), "done");
    ui.stage_remove(&id(3));
    preview_of(&mut ui);
    assert_eq!(shown(&ui, "one").mark, MARK_ADDED);
    let t2 = shown(&ui, "t2");
    assert_eq!((t2.mark, t2.tone, t2.closed), (MARK_CHANGED, 2, true), "shown after the package: done");
    let t3 = shown(&ui, "t3");
    assert_eq!((t3.mark, t3.closed), (MARK_REMOVED, true), "a removed task stays visible, marked");
    let x3 = before.iter().find(|(t, _)| t == "t3").map(|p| p.1);
    assert_eq!(Some(t3.x), x3, "at its former place");
    assert_eq!(shown(&ui, "t4").mark, 0);
    let nav = ui.nav(&l);
    assert_eq!(nav.iter().find(|r| r.label == "run").expect("run").mark, MARK_CHANGED, "the nav marks the board the draft touches");
    assert_eq!(nav.iter().find(|r| r.label == "plan").expect("plan").mark, 0);
}

/// What a card offers is the dry run's, not a rule of the GUI.
#[test]
fn a_card_offers_what_the_dry_run_offers() {
    let mut ui = drafting();
    let t2 = shown(&ui, "t2");
    assert!(t2.drag && t2.link, "an open task places and sets");
    let m = ui.menu_in(&ui.frame(), &id(4));
    assert!(m.edit && m.remove && m.discard, "{m:?}");
    assert_eq!(m.moves.iter().map(|b| b.label.to_string()).collect::<Vec<_>>(), ["plan"], "a waiting task moves");
    assert!(ui.menu_in(&ui.frame(), &id(2)).moves.is_empty(), "in progress does not move");
    ui.stage_remove(&id(4));
    ui.stage_move(&id(5), &id(10));
    preview_of(&mut ui);
    let gone = shown(&ui, "t4");
    assert!(!gone.drag && !gone.link, "a removed card offers nothing");
    let m = ui.menu_in(&ui.frame(), &id(4));
    assert!(!m.edit && !m.remove && !m.done && m.moves.is_empty());
    assert_eq!(shown(&ui, "t5").mark, MARK_MOVED, "the moved task on its new board");
    assert_eq!(ui.nav(&Lexicon::en()).iter().find(|r| r.label == "plan").expect("plan").mark, MARK_CHANGED, "it left plan");
}

/// Without a dry run in, nothing is offered.
#[test]
fn no_dry_run_offers_nothing() {
    let ui = on(fold(vec![before_acts()]), 10);
    assert!(cards(&ui).iter().all(|c| !(c.drag || c.link)));
    let m = ui.menu_in(&ui.frame(), &id(2));
    assert!(!m.edit && !m.remove && !m.done && m.moves.is_empty());
    assert!(m.markable && m.chat, "marks and the chat need no draft");
}

#[test]
fn a_void_draft_says_why_in_the_ui_language() {
    let mut ui = drafting();
    ui.stage_close(&id(2), "done");
    let (gen, rev, payload) = ui.preview_due().expect("due");
    assert!(payload["acts"].is_array());
    let p = Preview { advisories: vec!["would be void: 00000001 unknown task".to_string()], ..Preview::default() };
    ui.adopt_preview(gen, rev, p);
    assert_eq!(ui.void_line(&Lexicon::en()), "would be void: 00000001 unknown task");
    assert_eq!(ui.void_line(&Lexicon::de()), "wäre nichtig: 00000001 unknown task");
    ui.discard();
    assert_eq!(ui.void_line(&Lexicon::en()), "", "no draft, no void");
}

/// What propose would refuse is its own line, not a void.
#[test]
fn a_refusal_is_its_own_line() {
    let mut ui = drafting();
    ui.stage_close(&id(2), "done");
    let (gen, rev, _) = ui.preview_due().expect("due");
    ui.adopt_preview(gen, rev, Preview { refusals: vec!["not due: x".into()], ..Preview::default() });
    assert_eq!(ui.void_line(&Lexicon::en()), "cannot propose: not due: x");
    assert_eq!(ui.void_line(&Lexicon::de()), "nicht vorschlagbar: not due: x");
}

/// One propose at a time; what was staged meanwhile stays.
#[test]
fn a_propose_in_flight_takes_its_acts_and_leaves_the_later_ones() {
    let mut ui = drafting();
    ui.stage_task(&id(10), "one");
    ui.stage_task(&id(10), "two");
    let sent = ui.send().expect("a package");
    assert_eq!(sent["acts"].as_array().map(Vec::len), Some(2));
    assert!(ui.send().is_none(), "a second click sends nothing");
    let late = ui.stage_task(&id(10), "three");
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

/// One render builds the board after the draft once.
#[test]
fn a_render_builds_one_frame() {
    let l = Lexicon::en();
    let mut ui = drafting();
    ui.stage_close(&id(2), "done");
    preview_of(&mut ui);
    let before = crate::board::draft_frames();
    let f = ui.frame();
    ui.resolve(&f);
    let _ = (ui.nav_in(&f, &l), ui.head_in(&f, &l), ui.manage_rows(&f, &l), ui.graph_in(&f, &l), ui.filter_shown(&f), ui.void_line(&l));
    assert_eq!(crate::board::draft_frames() - before, 1);
}

// ---- the editor ----

/// Stage `f` and dry-run the result.
fn staged(ui: &mut BoardUi, f: &Form) -> bool {
    let did = ui.stage_form(f);
    if did {
        preview_of(ui);
    }
    did
}

#[test]
fn editing_a_task_stages_only_the_changed_fields_and_undo_restores() {
    let mut ui = drafting();
    let mut f = ui.form_edit(&id(2)).expect("t2 edits");
    assert_eq!((f.kind.as_str(), f.title.as_str(), f.a.as_str(), f.human), ("task", "t2", "", false));
    assert!(!f.more(), "no optional field filled: folded");
    assert!(!ui.stage_form(&f), "nothing changed, nothing staged");
    f.title = "one".into();
    f.d = "ready".into();
    f.human = true;
    assert!(staged(&mut ui, &f));
    assert_eq!(ui.draft, [json!({"act": "task_set", "id": id(2), "fields": {"title": "one", "preconditions": "ready", "human": true}})]);
    assert_eq!(shown(&ui, "one").mark, MARK_CHANGED);
    assert!(ui.form_edit(&id(2)).expect("edits").more(), "a filled optional field: unfolded from the start");
    assert!(ui.undo());
    assert_eq!(shown(&ui, "t2").mark, 0, "undo restores");
}

/// The waits-for pick offers the board's other tasks that close no cycle.
#[test]
fn waits_for_is_a_pick_without_the_tasks_that_close_a_cycle() {
    let mut ui = drafting();
    let f = ui.form_edit(&id(2)).expect("t2 edits");
    assert_eq!(f.waits.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["#2 t3"], "t4 waits for t2: a cycle");
    let mut f = ui.form_edit(&id(4)).expect("t4 edits");
    assert_eq!(f.waits, [(id(2), "#1 t2".to_string(), true), (id(3), "#2 t3".to_string(), false)], "rank and title");
    f.waits[0].2 = false;
    f.waits[1].2 = true;
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "task_set", "id": id(4), "fields": {"waits_for": [id(3)]}}));
}

#[test]
fn a_new_task_carries_its_fields_and_a_new_conditional_its_time() {
    let mut ui = drafting();
    let mut f = ui.form_new("task", &id(10));
    assert_eq!(f.waits.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["#1 t2", "#2 t3", "#3 t4"]);
    f.title = "one".into();
    f.a = "the details".into();
    f.b = "it ships".into();
    f.human = true;
    f.waits[0].2 = true;
    assert!(ui.stage_form(&f));
    let t = ui.draft[0]["id"].as_str().expect("minted").to_string();
    assert_eq!(
        ui.draft[0],
        json!({"act": "task_add", "id": t, "board": id(10), "title": "one", "details": "the details", "acceptance": "it ships", "human": true, "waits_for": [id(2)]})
    );
    let mut w = ui.form_new("time", &id(10));
    w.title = "pause".into();
    w.a = "2026-12-01 09:30".into();
    assert!(staged(&mut ui, &w));
    let wid = ui.draft[1]["id"].as_str().expect("minted").to_string();
    assert_eq!(ui.draft[1], json!({"act": "task_add", "id": wid, "board": id(10), "title": "pause", "at": "2026-12-01T09:30"}));
    assert_eq!(ui.void_line(&Lexicon::en()), "", "the fold takes it");
    let p = shown(&ui, "pause");
    assert!(p.time && p.mark == MARK_ADDED);
    let mut e = ui.form_edit(&wid).expect("the staged conditional edits");
    assert_eq!((e.kind.as_str(), e.a.as_str()), ("time", "2026-12-01 09:30"));
    e.a = "2026-12-02 10:00".into();
    assert!(ui.stage_form(&e));
    assert_eq!(ui.draft[2], json!({"act": "task_set", "id": wid, "fields": {"at": "2026-12-02T10:00"}}));
}

/// A title of blanks is no title.
#[test]
fn a_blank_title_neither_enables_nor_stages() {
    let mut ui = drafting();
    let mut f = ui.form_new("task", &id(10));
    f.title = "  ".into();
    assert!(!f.ok());
    assert!(!ui.stage_form(&f));
    f.title = "x".into();
    assert!(f.ok(), "one character is a title");
    f.title = " one ".into();
    assert!(f.ok());
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0]["title"], json!("one"));
}

#[test]
fn a_board_edits_its_title_details_and_waits_for() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let h = ui.head(&l).expect("run");
    assert_eq!(h.steps, [0], "open tasks: back to planning only");
    assert!(h.can_edit && h.can_remove && h.can_task);
    let mut f = ui.form_edit(&id(20)).expect("plan edits");
    assert_eq!(f.kind, "board");
    assert_eq!(f.waits, [(id(10), "run".to_string(), false)], "the board's waits-for pick");
    f.title = "go".into();
    f.a = "why".into();
    f.waits[0].2 = true;
    assert!(ui.stage_form(&f));
    assert_eq!(ui.draft[0], json!({"act": "board_set", "id": id(20), "fields": {"title": "go", "details": "why", "waits_for": [id(10)]}}));
    let mut b = ui.form_new("board", "");
    assert_eq!(b.waits.len(), 2);
    b.title = "next".into();
    b.a = "later".into();
    b.waits[0].2 = true;
    assert!(ui.stage_form(&b));
    let bid = ui.draft[1]["id"].as_str().expect("minted").to_string();
    let first = b.waits[0].0.clone();
    assert_eq!(ui.draft[1], json!({"act": "board_add", "id": bid, "title": "next", "waits_for": [first], "details": "later", "state": "planning"}));
    assert_eq!(ui.selected, bid, "the new board is selected");
}

// ---- connect mode and the drag ----

#[test]
fn connect_mode_offers_add_and_lift_and_greys_a_cycle() {
    let mut ui = drafting();
    ui.connect = Some(id(2));
    let c = cards(&ui);
    assert_eq!(card(&c, "t2").target, 4, "the source");
    assert_eq!(card(&c, "t3").target, 1, "may add");
    assert_eq!(card(&c, "t4").target, 3, "t4 waits for t2: a cycle, greyed");
    assert!(c.iter().all(|c| !c.drag), "no drag while connecting");
    assert!(ui.connect_click(&id(3)));
    assert_eq!(ui.draft[0], json!({"act": "task_set", "id": id(2), "fields": {"waits_for": [id(3)]}}));
    assert_eq!(card(&cards(&ui), "t3").target, 2, "before the dry run lands: may lift");
    assert!(!ui.connect_click(&id(4)), "a cycle is not offered");
    assert!(ui.connect_click(&id(3)));
    assert_eq!(ui.draft[1], json!({"act": "task_set", "id": id(2), "fields": {"waits_for": []}}));
    preview_of(&mut ui);
    assert_eq!(card(&cards(&ui), "t3").target, 1);
    ui.connect = None;
    assert!(cards(&ui).iter().all(|c| c.target == 0));
}

/// The latest render's graph, as the window would hold it.
fn regraph(ui: &mut BoardUi) {
    ui.graph = Some(ui.graph_in(&ui.frame(), &Lexicon::en()));
}

#[test]
fn a_drop_stages_a_place_between_two_cards() {
    let mut ui = drafting();
    regraph(&mut ui);
    let t2 = shown(&ui, "t2");
    // t3 dropped on t2's left half: before t2
    assert!(ui.drop_at(&id(3), t2.x + 4.0, t2.y + 4.0));
    assert_eq!(ui.draft[0], json!({"act": "task_place", "id": id(3), "before": id(2)}));
    preview_of(&mut ui);
    regraph(&mut ui);
    let (t2, t3) = (shown(&ui, "t2"), shown(&ui, "t3"));
    assert!(t3.x < t2.x, "the re-render shows t3 first");
    // t2 dropped on its own place: nothing
    assert!(!ui.drop_at(&id(2), t2.x + 4.0, t2.y + 4.0));
    // t3 dropped right of t2: after t2, before t4
    assert!(ui.drop_at(&id(3), t2.x + t2.w - 4.0, t2.y + 4.0));
    assert_eq!(ui.draft[1], json!({"act": "task_place", "id": id(3), "before": id(4)}));
    let mut viewer = on(fold(vec![before_acts()]), 10);
    regraph(&mut viewer);
    assert!(!viewer.drop_at(&id(3), t2.x + 4.0, t2.y + 4.0), "no dry run: place not offered");
}

/// Right of the last card is the end: a place without `before`.
#[test]
fn a_drop_after_the_last_card_places_last() {
    let mut ui = drafting();
    regraph(&mut ui);
    let t4 = shown(&ui, "t4");
    assert!(ui.drop_at(&id(2), t4.x + t4.w - 4.0, t4.y + 4.0));
    assert_eq!(ui.draft[0], json!({"act": "task_place", "id": id(2)}));
}

/// A drop changes the priority, never the row: the row is what a task
/// waits for.
#[test]
fn a_drop_across_rows_keeps_the_row() {
    let mut ui = drafting();
    regraph(&mut ui);
    let (t3, t4) = (shown(&ui, "t3"), shown(&ui, "t4"));
    assert!(t4.y > t3.y);
    // right of t4 in row 1: after t4, the end
    assert!(ui.drop_at(&id(3), t4.x + t4.w - 4.0, t4.y + 4.0));
    assert_eq!(ui.draft[0], json!({"act": "task_place", "id": id(3)}));
    preview_of(&mut ui);
    assert_eq!(shown(&ui, "t3").y, t3.y, "still in row 0");
}

/// A drop farther than one gap from every card stages nothing.
#[test]
fn a_drop_far_from_every_card_stages_nothing() {
    let mut ui = drafting();
    regraph(&mut ui);
    let g = ui.graph.as_ref().expect("graph");
    let (w, h) = (g.width, g.height);
    assert!(!ui.drop_at(&id(2), w + 400.0, h + 400.0));
    assert!(ui.draft.is_empty());
}

fn graph_acts() -> Vec<Value> {
    vec![
        board(10, "g", "execution"),
        task(1, 10, "a"),
        after(2, 10, "b", &[1]),
        after(3, 10, "c", &[1, 2]),
        after(4, 10, "d", &[1, 2]),
        task(5, 10, "e"),
    ]
}

/// A removed task keeps its card as a ghost; a drop before it lands
/// before the next live task, here the end.
#[test]
fn a_drop_on_a_removed_ghost_lands_past_it() {
    let mut ui = on(fold(vec![graph_acts()]), 10);
    ui.editing = true;
    dry(&mut ui, &[graph_acts()]);
    ui.stage_remove(&id(5));
    dry(&mut ui, &[graph_acts()]);
    regraph(&mut ui);
    let e = shown(&ui, "e");
    assert_eq!(e.mark, MARK_REMOVED);
    assert!(ui.drop_at(&id(1), e.x + 4.0, e.y + 4.0));
    assert_eq!(ui.draft[1], json!({"act": "task_place", "id": id(1)}));
}

/// A board may open with a time conditional.
#[test]
fn a_time_conditional_can_be_a_boards_first_element() {
    let ui = on(
        fold(vec![vec![
            board(10, "g", "execution"),
            json!({"act": "task_add", "id": id(1), "board": id(10), "title": "pause", "at": "2026-12-01T09:30"}),
            after(2, 10, "after", &[1]),
        ]]),
        10,
    );
    let g = ui.graph_in(&ui.frame(), &Lexicon::en());
    let p = card(&g.cards, "pause");
    assert!(p.time && p.rank == "1" && (p.x, p.y) == (PAD, PAD), "{p:?}");
    assert!(card(&g.cards, "after").y > p.y);
    assert_eq!(g.edges.len(), 1);
}

/// A render without a model change does no layout work.
#[test]
fn two_renders_of_one_state_lay_out_once() {
    let mut v = fold(vec![vec![board(10, "g", "execution"), task(1, 10, "a"), after(2, 10, "b", &[1])]]);
    v.tasks[0].marks.push(molt_core::board_view::SeatMark { seat: "a".into(), mark: molt_core::board_marks::Mark::Working });
    let ui = on(v, 10);
    let before = crate::board::layouts();
    let one = ui.graph_in(&ui.frame(), &Lexicon::en());
    let two = ui.graph_in(&ui.frame(), &Lexicon::en());
    assert_eq!(crate::board::layouts() - before, 1);
    assert_eq!(one.cards.len(), two.cards.len());
    for (a, b) in one.cards.iter().zip(&two.cards) {
        assert!(crate::actions::board::card_eq(a, b), "{a:?} differs from {b:?}");
    }
    let marked = card(&one.cards, "a");
    let empty = crate::BoardCard { marks: Default::default(), ..marked.clone() };
    assert!(!crate::actions::board::card_eq(marked, &empty));
}

/// With gaps in a row the canvas still holds every card, so a scroll
/// reaches each one.
#[test]
fn a_gapped_board_keeps_every_card_on_the_canvas() {
    let ui = on(
        fold(vec![vec![board(10, "g", "execution"), task(1, 10, "a"), task(2, 10, "b"), task(3, 10, "c"), after(4, 10, "d", &[3]), after(5, 10, "e", &[4])]]),
        10,
    );
    let g = ui.graph_in(&ui.frame(), &Lexicon::en());
    let (c, d) = (card(&g.cards, "c"), card(&g.cards, "d"));
    assert_eq!(d.x, c.x, "d sits under c, a gap left of it");
    for k in &g.cards {
        assert!(k.x >= 0.0 && k.x + k.w <= g.width && k.y + k.h <= g.height, "{} outside the canvas", k.title);
    }
    assert_eq!(g.width, c.x + c.w + PAD);
}

/// A predecessor of many joins shows as many chips as fit on its card
/// and counts the rest.
#[test]
fn chips_beyond_the_card_width_are_counted() {
    let mut acts = vec![board(10, "g", "execution"), task(1, 10, "p")];
    for k in 0..12u32 {
        acts.push(task(100 + k, 10, &format!("q{k}")));
        acts.push(after(200 + k, 10, &format!("r{k}"), &[1, 100 + k]));
        acts.push(after(300 + k, 10, &format!("s{k}"), &[1, 100 + k]));
    }
    let ui = on(fold(vec![acts]), 10);
    let g = ui.graph_in(&ui.frame(), &Lexicon::en());
    let joins = g.joins.len();
    assert!(joins >= 5, "{joins} joins");
    let p = card(&g.cards, "p");
    let on_p: Vec<_> = g.chips.iter().filter(|c| c.y > p.y && c.y < p.y + p.h && c.x >= p.x && c.x < p.x + p.w).collect();
    assert_eq!(on_p.len(), 4, "{on_p:?}");
    let last = on_p.last().expect("chips");
    assert_eq!((last.n.to_string(), last.ink), (format!("+{}", joins - 3), -1));
    assert!(on_p.iter().all(|c| c.x + c.size + 6.0 <= p.x + p.w), "inside the card");
}

/// A time conditional needs a time the fold takes.
#[test]
fn a_time_conditional_needs_a_valid_time() {
    let ui = drafting();
    let mut f = ui.form_new("time", &id(10));
    f.title = "pause".into();
    assert!(!f.ok(), "no time");
    f.a = "tomorrow".into();
    assert!(!f.ok());
    f.a = "2026-13-01 09:30".into();
    assert!(!f.ok());
    f.a = " 2026-12-01 09:30 ".into();
    assert!(f.ok());
    f.a = "2026-12-01T09:30".into();
    assert!(f.ok());
}

/// A menu act stages only what a dry run of the current board offers.
#[test]
fn a_menu_act_on_a_stale_offer_stages_nothing() {
    let mut fresh = drafting();
    assert!(fresh.menu_act(&id(3), "remove"));
    assert_eq!(fresh.draft, [json!({"act": "task_remove", "id": id(3)})]);
    assert!(!fresh.menu_act(&id(4), "remove"), "the dry run of that draft is not in yet");

    let mut ui = drafting();
    assert!(ui.menu_in(&ui.frame(), &id(2)).done, "the menu offered Done");
    let closed = vec![before_acts(), vec![close(2, "done")]];
    ui.adopt("w", fold(closed.clone()));
    assert!(!ui.menu_act(&id(2), "done"));
    assert!(!ui.menu_move(&id(5), &id(10)), "a stale dry run offers nothing");
    assert!(ui.draft.is_empty());
    dry(&mut ui, &closed);
    assert!(!ui.menu_act(&id(2), "done"), "closed: not offered");
    assert!(!ui.menu_act(&id(4), "bogus"));
    assert!(!ui.menu_move(&id(5), &id(99)));
    assert!(ui.menu_move(&id(5), &id(10)), "t5 waits, it moves");
    assert_eq!(ui.draft, [json!({"act": "task_move", "id": id(5), "board": id(10)})]);
}

// ---- the proposal view and versions ----

/// A pending package of seat b's: task 70 on `run`, t2 closed.
fn pending_pkg() -> Value {
    json!({"op": OP, "summary": "theirs", "base_rev": 1, "acts": [
        {"act": "task_add", "id": id(70), "board": id(10), "title": "theirs"},
        {"act": "task_close", "id": id(2), "verdict": "done"}
    ]})
}

fn with_pending() -> BoardUi {
    let mut ui = drafting();
    ui.adopt_pending([(7, pending_pkg())].into_iter().collect());
    ui
}

#[test]
fn a_pending_package_shows_as_the_board_with_its_acts_marked() {
    let mut ui = with_pending();
    let s = ui.stage_task(&id(10), "mine");
    ui.show_proposal(7);
    let (_, _, payload) = ui.preview_due().expect("the proposal is dry-run");
    assert_eq!(payload["acts"], pending_pkg()["acts"], "its own acts, not the draft");
    let (gen, rev) = (ui.gen, ui.view.rev);
    let d = board_dry_run(&state_of(&[before_acts()]), Some(&pkg(pending_pkg()["acts"].as_array().cloned().unwrap_or_default()))).expect("canonical");
    ui.adopt_preview(gen, rev, Preview { view: board_view_of(&d.state), offers: d.offers, ..Preview::default() });
    let c = cards(&ui);
    assert_eq!(card(&c, "theirs").mark, MARK_ADDED);
    assert!(!c.iter().any(|c| c.title == "mine"), "the draft stays out of it");
    assert!(c.iter().all(|c| !(c.drag || c.link)), "a proposal is read, not edited");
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
    ui.stage_task(&id(10), "fresh");
    assert!(ui.package().expect("a package").get("replaces").is_none(), "a new draft replaces nothing");
}

#[test]
fn taking_over_asks_before_it_replaces_a_draft() {
    let mut ui = with_pending();
    ui.stage_task(&id(10), "mine");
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

/// Nothing is staged while a proposal is shown.
#[test]
fn nothing_stages_while_a_proposal_is_shown() {
    let mut ui = with_pending();
    ui.show_proposal(7);
    let gen = ui.gen;
    let mut f = ui.form_new("board", "");
    f.title = "next".into();
    assert!(!ui.stage_form(&f));
    ui.stage_task(&id(10), "x");
    ui.stage_remove(&id(2));
    ui.stage_place(&id(2), None);
    assert!(ui.draft.is_empty() && ui.gen == gen, "the hidden draft takes nothing");
}

// ---- filter, management, marks ----

/// The filter shows only where some option keeps a part of the board,
/// and a set one dims what it leaves out instead of removing it.
#[test]
fn the_filter_shows_when_it_would_narrow_and_dims_what_it_leaves_out() {
    let mut ui = drafting();
    let f = ui.frame();
    assert!(ui.filter_shown(&f), "t3 needs a person, t2 not: Human narrows");
    let only_human = on(fold(vec![vec![board(10, "b", "execution"), json!({"act": "task_add", "id": id(1), "board": id(10), "title": "x", "human": true})]]), 10);
    assert!(!only_human.filter_shown(&only_human.frame()), "every task kept: nothing to narrow");
    let plain = on(fold(vec![vec![board(10, "b", "execution"), task(1, 10, "x")]]), 10);
    assert!(!plain.filter_shown(&plain.frame()), "no task kept: nothing to narrow");
    ui.show = Show::Human;
    let c = cards(&ui);
    assert_eq!(c.len(), 3, "nothing removed");
    assert!(!card(&c, "t3").dim && card(&c, "t2").dim && card(&c, "t4").dim);
    let mut set = plain;
    set.show = Show::Human;
    assert!(set.filter_shown(&set.frame()), "a set filter stays shown");
    // what the draft marks is never dimmed
    ui.stage_task(&id(10), "fresh");
    preview_of(&mut ui);
    assert!(!shown(&ui, "fresh").dim);
}

#[test]
fn showing_or_taking_over_a_proposal_clears_the_filter() {
    let mut p = with_pending();
    p.show = Show::Mine;
    p.show_proposal(7);
    assert_eq!(p.show, Show::Everything);
    p.show = Show::Mine;
    assert_eq!(p.take_over(false), TakeOver::Done);
    assert_eq!(p.show, Show::Everything);
}

#[test]
fn several_boards_are_managed_with_their_waits_for() {
    let l = Lexicon::en();
    let ui = drafting();
    let rows = ui.manage_rows(&ui.frame(), &l);
    assert_eq!(rows.iter().map(|r| r.label.to_string()).collect::<Vec<_>>(), ["plan", "run"]);
    assert!(rows.iter().all(|r| r.can_edit), "the dry run offers each its set");
    let mut one = BoardUi::default();
    one.adopt("w", fold(vec![vec![board(10, "b", "planning")]]));
    assert!(one.manage_rows(&one.frame(), &l).is_empty(), "one board shows no management");
}

#[test]
fn the_menu_offers_marks_and_the_red_dot_shows() {
    let l = Lexicon::en();
    let mut v = fold(vec![before_acts()]);
    let t2 = v.tasks.iter_mut().find(|t| t.title == "t2").expect("t2");
    t2.marks = vec![molt_core::board_view::SeatMark { seat: "a".into(), mark: molt_core::board_marks::Mark::Working }];
    t2.mine = true;
    for b in &mut v.boards {
        b.problem = b.id == id(10);
    }
    let mut ui = on(v, 10);
    ui.me = "a".into();
    let m = ui.menu_in(&ui.frame(), &id(2));
    assert!(m.markable);
    assert_eq!(m.my_mark, 1, "working");
    assert_eq!(ui.menu_in(&ui.frame(), &id(3)).my_mark, 0);
    let nav = ui.nav(&l);
    assert!(nav.iter().find(|r| r.label == "run").expect("run").problem, "the red dot");
    assert!(!nav.iter().find(|r| r.label == "plan").expect("plan").problem);
    assert!(ui.head(&l).expect("run").problem);
    ui.show = Show::Mine;
    assert!(!shown(&ui, "t2").dim && shown(&ui, "t3").dim);
}

/// A task takes a mark by the committed board: none for one the draft
/// only adds, still for one the draft closes.
#[test]
fn markable_follows_the_committed_board() {
    let mut ui = drafting();
    let fresh = ui.stage_task(&id(10), "fresh");
    ui.stage_close(&id(2), "done");
    preview_of(&mut ui);
    assert!(!ui.menu_in(&ui.frame(), &fresh).markable, "a task only the draft adds takes no mark");
    assert!(!ui.menu_in(&ui.frame(), &fresh).chat, "nor a chat");
    assert!(ui.menu_in(&ui.frame(), &id(2)).markable, "the engine still takes a mark on the committed task");
}
