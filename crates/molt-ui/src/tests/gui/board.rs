// SPDX-License-Identifier: GPL-3.0-or-later
//! The board graph in the window (`docs_archive/robo_scrum/board_graph.md`): fed a
//! serialized `BoardView` at the pane's own seam, or a real engine.

use molt_core::board_fold::OP;
use molt_core::board_view::BoardView;
use serde_json::json;

use super::*;
use crate::tests::board::{after, board, close, fold, id, task};
use crate::Board;

/// Three boards: `run` (execution, `t2`, `t3` human, `t4` after `t2`),
/// `next` (planning, waits for `run`) and `old` (finished).
fn view_packages() -> Vec<Vec<serde_json::Value>> {
    vec![
        vec![
            board(10, "run", "execution"),
            board(20, "old", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning", "waits_for": [id(10)]}),
            task(2, 10, "t2"),
            json!({"act": "task_add", "id": id(3), "board": id(10), "title": "t3", "human": true}),
            after(4, 10, "t4", &[2]),
            task(5, 20, "t5"),
        ],
        vec![close(5, "done")],
        vec![json!({"act": "board_set", "id": id(20), "fields": {"state": "finished"}})],
    ]
}

fn view() -> BoardView {
    fold(view_packages())
}

/// The main screen on the Robo-Scrum surface, wired and fed `v` the way
/// the mirror feeds it (through the serialized snapshot value).
fn board_window(v: &BoardView) -> (AppWindow, Shown) {
    i_slint_backend_testing::init_no_event_loop();
    board_on_backend(v)
}

fn board_on_backend(v: &BoardView) -> (AppWindow, Shown) {
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    let views = ["board", "proposals"]
        .iter()
        .map(|k| ViewItem { key: (*k).into(), name: (*k).into(), ..ViewItem::default() })
        .collect::<Vec<_>>();
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "quests".into(),
        gated: true,
        views: ModelRc::new(VecModel::from(views)),
        ..SurfaceTab::default()
    }])));
    crate::actions::board::with(|st| *st = crate::board::BoardUi::default());
    crate::actions::board::wire(&ui);
    let wire = serde_json::to_value(v).expect("serialize");
    crate::actions::board::show(&ui, "w", 0, Some(crate::board::parse_view(Some(&wire))));
    let shown = show_headless(&ui);
    (ui, shown)
}

/// Land the engine's answer the latest render asked for: the core dry run
/// of the draft over `base`.
fn land_dry_run(ui: &AppWindow, base: &[Vec<serde_json::Value>]) {
    let (gen, rev, payload) = crate::actions::board::wanted().expect("a dry run is asked for");
    let acts = payload["acts"].as_array().cloned().unwrap_or_default();
    let p = (!acts.is_empty()).then(|| crate::tests::board::pkg(acts));
    let d = molt_core::board_fold::board_dry_run(&crate::tests::board::state_of(base), p.as_ref()).expect("canonical");
    let p = crate::board::Preview { view: molt_core::board_view::board_view_of(&d.state), offers: d.offers, ..Default::default() };
    crate::actions::board::land_preview(ui, gen, rev, Ok(p));
}

/// `board_window` on `run`, editing, the empty draft's offers in.
fn editing_window() -> (AppWindow, Shown) {
    let (ui, shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    g.invoke_edit();
    #[cfg(feature = "live-preview")]
    show_dependencies(&ui);
    land_dry_run(&ui, &view_packages());
    (ui, shown)
}

fn card_titles(ui: &AppWindow) -> Vec<String> {
    ui.global::<Board>().get_cards().iter().map(|c| c.title.to_string()).collect()
}

fn card_of(ui: &AppWindow, title: &str) -> crate::BoardCard {
    ui.global::<Board>().get_cards().iter().find(|c| c.title == title).unwrap_or_else(|| panic!("no card {title}"))
}

/// A render patches the graph's models in place: never a new model.
#[test]
fn a_render_patches_the_graph_in_place() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    let (cards, edges) = (g.get_cards(), g.get_edges());
    assert_eq!(card_titles(&ui), ["t2", "t3", "t4"]);
    assert_eq!(edges.row_count(), 1, "t2 -> t4");
    g.invoke_set_filter(3);
    assert!(cards == g.get_cards() && edges == g.get_edges(), "the same models");
    assert!(card_of(&ui, "t2").dim && !card_of(&ui, "t3").dim, "a set filter dims, removes nothing");
    assert_eq!(g.get_numbers().as_str(), "tasks 0/3");
    assert!(g.get_canvas_w() > 0.0 && g.get_canvas_h() > 0.0);
}

/// The nav patches in place too.
#[test]
fn the_nav_patches_in_place() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    let before = g.get_nav();
    g.invoke_toggle(crate::board::FINISHED_KEY.into());
    assert!(before == g.get_nav(), "the same model");
    assert!(g.get_nav().iter().any(|r| r.label == "old"), "unfolded");
}

/// A push without the selected board selects the first; a board that
/// changes its state group stays selected.
#[test]
fn render_reselects_when_the_board_vanishes_and_keeps_it_across_groups() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(30).into());
    let moved = fold(vec![
        vec![board(10, "run", "execution"), json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning"})],
        vec![json!({"act": "board_set", "id": id(30), "fields": {"state": "execution"}})],
    ]);
    crate::actions::board::show(&ui, "w", 0, Some(moved));
    assert_eq!(g.get_selected().as_str(), id(30));
    assert_eq!(g.get_state(), 1, "its new group");
    let gone = fold(vec![vec![board(10, "run", "execution")]]);
    crate::actions::board::show(&ui, "w", 0, Some(gone));
    assert_eq!(g.get_selected().as_str(), id(10));
    assert_eq!(g.get_title().as_str(), "run");
}

/// A snapshot board that does not deserialize shows no board at all.
#[test]
fn an_unreadable_board_shows_nothing() {
    let (ui, _shown) = board_window(&view());
    let bad = crate::board::parse_view(Some(&json!({"columns": []})));
    crate::actions::board::show(&ui, "w", 0, Some(bad));
    let g = ui.global::<Board>();
    assert_eq!(g.get_nav().row_count(), 0);
    assert!(!g.get_present() && g.get_none());
    assert_eq!(g.get_cards().row_count(), 0);
}

/// Review 5: a stored draft this build cannot read is never overwritten by
/// a switch; an empty or loaded one is the draft a switch may store.
#[test]
fn an_unreadable_stored_draft_is_never_overwritten_by_a_switch() {
    let (ui, _shown) = board_window(&view());
    assert!(!crate::actions::board::flush_due(), "nothing read yet");
    crate::actions::board::land_draft(&ui, "w", r#"{"v":3,"acts":[{"act":"x"}]}"#);
    assert!(!crate::actions::board::flush_due(), "a newer build's draft stays");
    crate::actions::board::land_draft(&ui, "w", r#"{"v":1,"acts":[{"act":"story_add"}]}"#);
    assert!(!crate::actions::board::flush_due(), "an older one too");
    crate::actions::board::land_draft(&ui, "w", "");
    assert!(crate::actions::board::flush_due(), "no stored draft: the switch may store");
}

/// The filter is offered only where an option would narrow the board.
#[test]
fn the_filter_shows_only_where_it_narrows() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    assert!(g.get_filter_shown(), "t3 needs a person, t2 not");
    g.invoke_select(id(30).into());
    assert!(!g.get_filter_shown(), "an empty board");
}

/// Connect mode: the handle starts it, a click adds, Escape ends it.
#[test]
fn connect_mode_stages_waits_for_and_escape_ends_it() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_connect(id(3).into());
    assert!(g.get_connecting());
    assert_eq!((card_of(&ui, "t3").target, card_of(&ui, "t2").target, card_of(&ui, "t4").target), (4, 1, 1));
    g.invoke_card_clicked(id(2).into());
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_set", "id": id(3), "fields": {"waits_for": [id(2)]}})]);
    assert!(g.get_connecting(), "the mode stays for the next pick");
    assert_eq!(card_of(&ui, "t2").target, 2, "now it lifts");
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: slint::platform::Key::Escape.into() });
    assert!(!g.get_connecting(), "Escape ends it");
    assert!(ui.global::<Board>().get_cards().iter().all(|c| c.target == 0));
}

/// A click on a card outside connect mode opens its editor where the
/// draft offers it.
#[test]
fn a_card_click_opens_the_editor() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_card_clicked(id(4).into());
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_title().as_str()), ("task", "t4"));
    let picks: Vec<(String, bool)> = g.get_ed_waits().iter().map(|p| (p.label.to_string(), p.on)).collect();
    assert_eq!(picks, [("#1 t2".to_string(), true), ("#2 t3".to_string(), false)], "rank and title");
    let chosen: Vec<String> = g.get_ed_chosen().iter().map(|p| p.label.to_string()).collect();
    assert_eq!(chosen, ["#1 t2"], "the pills");
    let adds: Vec<String> = g.get_ed_add_labels().iter().map(|l| l.to_string()).collect();
    assert_eq!(adds, ["+ Add", "#2 t3"], "the select: its prompt, then what may still be added");
    assert!(!g.get_ed_more(), "the optional fields start folded");
}

/// The board's own waits-for is edited in its modal.
#[test]
fn a_board_edits_its_waits_for_in_the_modal() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_open_edit(id(10).into());
    assert_eq!(g.get_ed_kind().as_str(), "board");
    let picks: Vec<String> = g.get_ed_waits().iter().map(|p| p.label.to_string()).collect();
    assert_eq!(picks, ["next", "old"]);
    g.invoke_add_wait(1);
    g.invoke_save_edit();
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "board_set", "id": id(10), "fields": {"waits_for": [id(30)]}})]);
}

/// A dropped card stages its new place.
#[test]
fn a_drop_stages_task_place() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    let t2 = card_of(&ui, "t2");
    g.invoke_dropped(id(3).into(), t2.x + 4.0, t2.y + 4.0);
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_place", "id": id(3), "before": id(2)})]);
}

/// Connect mode ends when another board is selected and when the draft
/// is discarded.
#[test]
fn connect_mode_ends_on_a_board_switch_and_on_discard() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_connect(id(3).into());
    assert!(g.get_connecting());
    g.invoke_select(id(30).into());
    assert!(!g.get_connecting(), "another board");
    g.invoke_select(id(10).into());
    g.invoke_connect(id(3).into());
    assert!(g.get_connecting());
    g.invoke_discard();
    assert!(!g.get_connecting(), "the draft is gone");
    assert!(g.get_cards().iter().all(|c| c.target == 0));
}

/// The menu was opened on a board a fold has since changed: its act
/// stages nothing.
#[test]
fn a_menu_act_after_a_fold_closed_the_task_stages_nothing() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_open_menu(id(2).into());
    assert!(g.get_menu_done());
    let mut closed = view_packages();
    closed.push(vec![close(2, "done")]);
    crate::actions::board::show(&ui, "w", 0, Some(fold(closed)));
    g.invoke_act(id(2).into(), "done".into());
    g.invoke_move_task(id(4).into(), id(30).into());
    assert!(crate::actions::board::with(|st| st.draft.is_empty()), "nothing staged");
}

/// A new font size re-lays the graph at once.
#[test]
fn a_new_font_size_re_lays_the_graph() {
    let (ui, _shown) = board_window(&view());
    ui.global::<Board>().invoke_select(id(10).into());
    let w = card_of(&ui, "t2").w;
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let mut sv = SessionView::default();
    sv.settings.font_app = 28;
    crate::mirror::apply_session(&ui, &sv, false, &chat_ui);
    assert!((card_of(&ui, "t2").w - 2.0 * w).abs() < 0.01, "{} vs {w}", card_of(&ui, "t2").w);
}

/// The conditional's modal confirms only with a time the fold takes.
#[test]
fn a_conditional_confirms_only_with_a_valid_time() {
    let (ui, _shown) = editing_window();
    let g = ui.global::<Board>();
    g.invoke_open_new("time".into(), id(10).into());
    g.set_ed_title("pause".into());
    g.invoke_form_edited();
    assert!(!g.get_ed_ok(), "no time");
    g.set_ed_a("soon".into());
    g.invoke_form_edited();
    assert!(!g.get_ed_ok());
    g.set_ed_a("2026-12-01 09:30".into());
    g.invoke_form_edited();
    assert!(g.get_ed_ok());
}

/// Press on `from`, move past the drag threshold to `via`.
#[cfg(feature = "live-preview")]
fn drag_start(ui: &AppWindow, from: slint::LogicalPosition, via: slint::LogicalPosition) {
    use slint::platform::{PointerEventButton, WindowEvent};
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: from });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: from, button: PointerEventButton::Left });
    for i in 1..=4 {
        let f = i as f32 / 4.0;
        let at = slint::LogicalPosition::new(from.x + (via.x - from.x) * f, from.y + (via.y - from.y) * f);
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    }
}

/// Move to `to` and release there.
#[cfg(feature = "live-preview")]
fn drag_end(ui: &AppWindow, to: slint::LogicalPosition) {
    use slint::platform::{PointerEventButton, WindowEvent};
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: to });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left });
}

#[cfg(feature = "live-preview")]
fn at_card(ui: &AppWindow, title: &str, fx: f32) -> slint::LogicalPosition {
    let e = of(ui, "TaskCard", title).into_iter().next().unwrap_or_else(|| panic!("no card {title}"));
    let (p, s) = (e.absolute_position(), e.size());
    slint::LogicalPosition::new(p.x + s.width * fx, p.y + 10.0)
}

/// The model is patched by row: a re-render mid-drag hands the dragged
/// row another task, and the drop still names the task picked up.
#[cfg(feature = "live-preview")]
#[test]
fn a_re_render_mid_drag_drops_the_task_picked_up() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let from = at_card(&ui, "t3", 0.3);
    drag_start(&ui, from, slint::LogicalPosition::new(from.x + 30.0, from.y + 20.0));
    assert!(ui.global::<crate::GraphDrag>().get_live());
    let mut moved = view_packages();
    moved.push(vec![json!({"act": "task_place", "id": id(3), "before": id(2)})]);
    crate::actions::board::show(&ui, "w", 0, Some(fold(moved)));
    assert_eq!(card_titles(&ui), ["t3", "t2", "t4"], "row 1 is t2 now");
    drag_end(&ui, at_card(&ui, "t4", 0.9));
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_place", "id": id(3)})]);
}

/// The dragged task leaves the board mid-drag: no ghost stays, the
/// release stages nothing.
#[cfg(feature = "live-preview")]
#[test]
fn a_dragged_task_that_leaves_takes_its_ghost() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let from = at_card(&ui, "t4", 0.3);
    drag_start(&ui, from, slint::LogicalPosition::new(from.x + 30.0, from.y - 30.0));
    let drag = ui.global::<crate::GraphDrag>();
    assert!(drag.get_live());
    let mut gone = view_packages();
    gone.push(vec![json!({"act": "task_remove", "id": id(4)})]);
    crate::actions::board::show(&ui, "w", 0, Some(fold(gone)));
    assert!(!drag.get_live(), "no ghost");
    drag_end(&ui, at_card(&ui, "t2", 0.1));
    assert!(crate::actions::board::with(|st| st.draft.is_empty()));
}

/// Escape cancels a drag: the ghost goes, the release stages nothing.
#[cfg(feature = "live-preview")]
#[test]
fn escape_cancels_a_drag() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let from = at_card(&ui, "t3", 0.3);
    let to = at_card(&ui, "t2", 0.1);
    drag_start(&ui, from, slint::LogicalPosition::new((from.x + to.x) / 2.0, from.y + 5.0));
    let drag = ui.global::<crate::GraphDrag>();
    assert!(drag.get_live());
    press(&ui, slint::platform::Key::Escape);
    assert!(!drag.get_live());
    drag_end(&ui, to);
    assert!(crate::actions::board::with(|st| st.draft.is_empty()), "cancelled");
    assert!(ui.global::<Board>().get_editing(), "the escape ended only the drag");
}

/// `g`: `p` and `q` both wait for `a` and `b`, whose direct edges cross.
fn crossing_view() -> BoardView {
    fold(vec![vec![board(10, "g", "execution"), task(1, 10, "a"), task(2, 10, "b"), after(3, 10, "p", &[1, 2]), after(4, 10, "q", &[1, 2])]])
}

/// A join reads "all of".
#[cfg(feature = "live-preview")]
#[test]
fn a_join_reads_all_of() {
    let (ui, _shown) = board_window(&crossing_view());
    rail_settled();
    show_dependencies(&ui);
    assert_eq!(ui.global::<Board>().get_joins().row_count(), 1);
    assert_eq!(of(&ui, "JoinNode", "all of").len(), 1);
    assert!(shown_text(&ui, "all of") >= 1, "the text, not only the label");
}

/// The filter control is its funnel and the word.
#[cfg(feature = "live-preview")]
#[test]
fn the_filter_carries_its_icon() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let icons = || i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "FilterIcon").filter(|e| e.size().width > 0.0).count();
    assert_eq!(icons(), 0, "an empty board: no filter");
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert_eq!(icons(), 1);
    assert_eq!(shown_text(&ui, "Filter"), 1);
}

/// Graph interactions on an execution board start by selecting its graph.
#[cfg(feature = "live-preview")]
fn show_dependencies(ui: &AppWindow) {
    click(ui, &buttons(ui, "Dependencies")[0]);
}

/// The elements of component `ty` labelled `label`.
#[cfg(feature = "live-preview")]
fn of(ui: &AppWindow, ty: &str, label: &str) -> Vec<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, ty)
        .filter(|e| e.accessible_label().is_some_and(|l| l == label))
        .collect()
}

/// The member takes a moment between two clicks.
#[cfg(feature = "live-preview")]
fn click(ui: &AppWindow, area: &i_slint_backend_testing::ElementHandle) {
    targets_settled();
    super::click(ui, area);
}

/// The AppButtons labelled `label`.
#[cfg(feature = "live-preview")]
fn buttons(ui: &AppWindow, label: &str) -> Vec<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "AppButton::abtn-label")
        .filter(|e| e.accessible_label().is_some_and(|l| l == label))
        .collect()
}

#[cfg(feature = "live-preview")]
fn shown_text(ui: &AppWindow, text: &str) -> usize {
    // the text itself: a button or check carries the same label once more
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, text)
        .filter(|e| e.size().width > 0.0 && e.type_name().is_some_and(|t| t == "Text"))
        .count()
}

#[cfg(feature = "live-preview")]
#[test]
fn the_nav_shows_the_boards_in_their_groups() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    for head in ["Planning", "Execution", "Finished (1)"] {
        assert_eq!(of(&ui, "BoardGroupHead", head).len(), 1, "{head}");
    }
    for row in ["next", "run"] {
        assert_eq!(of(&ui, "BoardRow", row).len(), 1, "{row}");
    }
    assert!(of(&ui, "BoardRow", "old").is_empty(), "the finished group starts folded");
    assert!(of(&ui, "BoardPlusRow", "Plan a new board").is_empty(), "no placeholder row");
    click(&ui, &of(&ui, "BoardGroupHead", "Finished (1)")[0]);
    assert_eq!(of(&ui, "BoardRow", "old").len(), 1, "unfolded");
}

#[cfg(feature = "live-preview")]
#[test]
fn selecting_a_board_shows_its_cards() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let g = ui.global::<Board>();
    assert_eq!(g.get_title().as_str(), "next", "the first board");
    assert!(g.get_empty());
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    show_dependencies(&ui);
    assert_eq!(g.get_selected().as_str(), id(10));
    for t in ["t2", "t3", "t4"] {
        assert_eq!(of(&ui, "TaskCard", t).len(), 1, "{t}");
    }
    let t2 = &of(&ui, "TaskCard", "t2")[0];
    let t4 = &of(&ui, "TaskCard", "t4")[0];
    assert!(t4.absolute_position().y > t2.absolute_position().y, "t4 waits for t2: a row below");
    assert_eq!(shown_text(&ui, "👤"), 0, "the human tag reads as its word");
    assert_eq!(of(&ui, "EmojiIcon", "human").len(), 1, "t3's tag");
}

/// No board: one sentence and the one way to make one.
#[cfg(feature = "live-preview")]
#[test]
fn without_a_board_one_sentence_and_new_board() {
    let (ui, _shown) = board_window(&fold(vec![]));
    rail_settled();
    assert_eq!(shown_text(&ui, "No board yet."), 1);
    let new = buttons(&ui, "New board");
    assert_eq!(new.len(), 1);
    click(&ui, &new[0]);
    assert_eq!(ui.global::<Board>().get_ed_kind().as_str(), "board");
}

/// An empty board: one sentence and "New task".
#[cfg(feature = "live-preview")]
#[test]
fn an_empty_board_offers_new_task() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    assert_eq!(shown_text(&ui, "No tasks yet."), 1);
    click(&ui, &buttons(&ui, "New task")[0]);
    let g = ui.global::<Board>();
    assert_eq!(g.get_ed_kind().as_str(), "task");
    g.set_ed_title("first".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    let act = crate::actions::board::with(|st| st.draft.first().cloned()).expect("staged");
    assert_eq!((act["act"].clone(), act["board"].clone()), (json!("task_add"), json!(id(30))));
}

/// In the draft the state badge shows it opens, and the board's menu
/// offers the same state changes.
#[cfg(feature = "live-preview")]
#[test]
fn the_draft_shows_where_the_state_changes() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    let g = ui.global::<Board>();
    let arrows = || i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "Text").filter(|e| e.accessible_label().is_some_and(|l| l.ends_with(" ▾"))).count();
    assert_eq!(arrows(), 0, "outside the draft the badge only shows");
    click(&ui, &buttons(&ui, "Edit")[0]);
    land_dry_run(&ui, &view_packages());
    assert!(g.get_steps().row_count() > 0);
    assert_eq!(arrows(), 1);
    click(&ui, &of(&ui, "BoardMenuButton", "More")[0]);
    let item = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "BoardMenuItem")
        .find(|e| e.accessible_label().is_some_and(|l| l.starts_with("State: ")))
        .expect("the menu's state change");
    item.invoke_accessible_default_action();
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert!(staged.iter().any(|a| a["act"] == "board_set" && a["fields"]["state"].is_string()), "{staged:?}");
}

/// The draft's controls, "New task" and "New time conditional" show only in the draft.
#[cfg(feature = "live-preview")]
#[test]
fn the_draft_controls_show_only_in_the_draft() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert_eq!(buttons(&ui, "Edit").len(), 1);
    assert!(buttons(&ui, "Propose").is_empty(), "no draft, no propose");
    assert!(of(&ui, "Rectangle", "Waits for").is_empty(), "no connect handle outside the draft");
    click(&ui, &buttons(&ui, "Edit")[0]);
    land_dry_run(&ui, &view_packages());
    for b in ["Undo", "Discard", "Propose", "New task", "New time conditional"] {
        assert_eq!(buttons(&ui, b).len(), 1, "{b}");
    }
    assert!(buttons(&ui, "New wait story").is_empty());
    assert_eq!(of(&ui, "BoardMenuButton", "More").len(), 1, "the board's menu");
    click(&ui, &buttons(&ui, "Discard")[0]);
    assert!(buttons(&ui, "Propose").is_empty(), "an empty draft just closes");
}

/// "New time conditional" asks for a title and a time and stages a time task.
#[cfg(feature = "live-preview")]
#[test]
fn a_new_conditional_is_a_title_and_a_time() {
    let (ui, _shown) = editing_window();
    rail_settled();
    click(&ui, &buttons(&ui, "New time conditional")[0]);
    let g = ui.global::<Board>();
    assert_eq!(g.get_ed_kind().as_str(), "time");
    assert_eq!(shown_text(&ui, "Not before (UTC, YYYY-MM-DD HH:MM)"), 1, "the label names the format");
    assert!(i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppArea").next().is_none(), "no details");
    g.set_ed_title("pause".into());
    g.set_ed_a("2026-12-01 09:30".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    let act = crate::actions::board::with(|st| st.draft.first().cloned()).expect("staged");
    assert_eq!((act["act"].clone(), act["at"].clone()), (json!("task_add"), json!("2026-12-01T09:30")));
    land_dry_run(&ui, &view_packages());
    let p = card_of(&ui, "pause");
    assert!(p.time && p.at == "2026-12-01 09:30");
    assert_eq!(of(&ui, "TaskCard", "pause").len(), 1);
}

#[cfg(feature = "live-preview")]
#[test]
fn tab_scrolls_the_last_task_field_into_view() {
    use i_slint_backend_testing::ElementHandle;
    let (ui, _shown) = editing_window();
    ui.window().set_size(slint::PhysicalSize::new(1000, 550));
    rail_settled();
    let g = ui.global::<Board>();
    g.invoke_open_edit(id(2).into());
    g.set_ed_more(true);
    rail_settled();
    let body = ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-body")
        .next()
        .expect("scroll body");
    for _ in 0..14 {
        press(&ui, slint::platform::Key::Tab);
        rail_settled();
        type_char(&ui, "X");
        if g.get_ed_d().contains('X') {
            let field = ElementHandle::find_by_element_type_name(&ui, "AppArea")
                .last()
                .expect("last field");
            let y = field.absolute_position().y - body.absolute_position().y;
            assert!(
                y >= -1. && y + field.size().height <= body.size().height + 1.,
                "field at {y}"
            );
            return;
        }
    }
    panic!("last input never received focus");
}

#[cfg(feature = "live-preview")]
#[test]
fn a_large_workflow_materializes_only_nearby_task_cards() {
    let (ui, _shown) = board_window(&view());
    let tasks: Vec<_> = (1..=300)
        .map(|i| {
            let after = if i == 1 {
                "start".to_string()
            } else {
                format!("t{}", i - 1)
            };
            json!({"key":format!("t{i}"),"title":format!("Item {i}"),"after":[after]})
        })
        .collect();
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[],"templates":[{"id":1,"design":{"title":"Trial","tasks":tasks,"end":["t300"]}}]}),
    );
    flow.invoke_act("open:0".into());
    rail_settled();
    assert_eq!(flow.get_nodes().row_count(), 302);
    assert!(shown_text(&ui, "Item 1") > 0);
    assert_eq!(shown_text(&ui, "Item 300"), 0);
    // Visibility alone is insufficient. Offscreen controls must be released.
    let first = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Item 1")
        .next()
        .expect("first task");
    let position = first.absolute_position();
    let position = slint::LogicalPosition::new(position.x + 5., position.y + 5.);
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position,
            delta_x: 0.,
            delta_y: -100000.,
        });
    super::keyboard::wait(600);
    assert!(shown_text(&ui, "Item 300") > 0);
    assert!(!first.is_valid(), "first card should have been released");
}

/// The task modal: 860 px, details resizable, the optional fields behind
/// one unfold button, unfolded from the start when one is filled.
#[cfg(feature = "live-preview")]
#[test]
fn the_task_modal_folds_the_optional_fields() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    let areas = || i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppArea").count();
    g.invoke_open_edit(id(2).into());
    assert_eq!(areas(), 1, "details only");
    let modal = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the dialog");
    assert_eq!(modal.size().width, 860.0);
    assert_eq!(shown_text(&ui, "Needs a human"), 1, "the human check");
    click(&ui, &buttons(&ui, "▸ Criteria and scope")[0]);
    assert!(g.get_ed_more());
    assert_eq!(areas(), 4);
    g.set_ed_b("it ships".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    g.set_ed_kind("".into());
    land_dry_run(&ui, &view_packages());
    g.invoke_open_edit(id(2).into());
    assert!(g.get_ed_more(), "a filled field: unfolded from the start");
    assert_eq!(areas(), 4);
    let grip = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "AppArea::grip").count();
    assert!(grip >= 1, "the areas resize");
}

/// The handle starts connect mode, the hint says what it does, a click
/// picks, a click on the background ends it.
#[cfg(feature = "live-preview")]
#[test]
fn the_handle_starts_connect_mode_and_the_background_ends_it() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    let handle = of(&ui, "Rectangle", "Waits for");
    assert_eq!(handle.len(), 3, "one per card");
    click(&ui, &handle[2]);
    assert!(g.get_connecting());
    assert_eq!(shown_text(&ui, "Waits for: click a task to add or lift. Esc ends."), 1);
    assert!(of(&ui, "Rectangle", "Waits for").is_empty(), "no handle while connecting");
    click(&ui, &of(&ui, "TaskCard", "t3")[0]);
    assert_eq!(crate::actions::board::with(|st| st.draft.len()), 1, "picked");
    let canvas = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "GraphCanvas").next().expect("the canvas");
    let p = canvas.absolute_position();
    let s = canvas.size();
    let at = slint::LogicalPosition::new(p.x + s.width - 20.0, p.y + s.height - 20.0);
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position: at, button: slint::platform::PointerEventButton::Left });
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position: at, button: slint::platform::PointerEventButton::Left });
    assert!(!g.get_connecting(), "the background ends it");
}

/// A real drag of one card onto another's left half stages its place.
#[cfg(feature = "live-preview")]
#[test]
fn dragging_a_card_stages_its_place() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let t2 = of(&ui, "TaskCard", "t2")[0].clone();
    let t3 = of(&ui, "TaskCard", "t3")[0].clone();
    let from = t3.absolute_position();
    let from = slint::LogicalPosition::new(from.x + 30.0, from.y + 10.0);
    let to = t2.absolute_position();
    let to = slint::LogicalPosition::new(to.x + 10.0, to.y + 10.0);
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: from });
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position: from, button: slint::platform::PointerEventButton::Left });
    for i in 1..=5 {
        let f = i as f32 / 5.0;
        let at = slint::LogicalPosition::new(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
    }
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position: to, button: slint::platform::PointerEventButton::Left });
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_place", "id": id(3), "before": id(2)})]);
    assert_eq!(ui.global::<Board>().get_ed_kind().as_str(), "", "a drag opens no modal");
}

/// A right press on a card opens its menu with what the draft offers.
#[cfg(feature = "live-preview")]
#[test]
fn a_right_press_opens_the_card_menu() {
    let (ui, _shown) = editing_window();
    rail_settled();
    right_click(&ui, &of(&ui, "TaskCard", "t4")[0], 0.5);
    let g = ui.global::<Board>();
    assert_eq!(g.get_menu_id().as_str(), id(4));
    assert!(g.get_menu_remove() && g.get_menu_markable() && g.get_menu_chat());
    let remove = of(&ui, "BoardMenuItem", "Remove");
    assert_eq!(remove.len(), 1, "the menu is open");
    remove[0].invoke_accessible_default_action();
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_remove", "id": id(4)})]);
}

/// The filter: an icon and the word, hidden on an empty board; a set
/// filter dims and offers to clear it.
#[cfg(feature = "live-preview")]
#[test]
fn the_filter_dims_and_clears() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    assert_eq!(shown_text(&ui, "Filter"), 0, "an empty board: no filter");
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    show_dependencies(&ui);
    assert_eq!(shown_text(&ui, "Filter"), 1);
    assert!(buttons(&ui, "Clear filter").is_empty());
    let g = ui.global::<Board>();
    g.invoke_set_filter(3);
    assert_eq!(of(&ui, "TaskCard", "t2").len(), 1, "dimmed, still there");
    assert!(card_of(&ui, "t2").dim);
    click(&ui, &buttons(&ui, "Clear filter")[0]);
    assert_eq!(g.get_filter(), 0);
    assert!(!card_of(&ui, "t2").dim);
}

/// One board shows no management view; two do.
#[cfg(feature = "live-preview")]
#[test]
fn one_board_shows_no_management_view() {
    let (ui, _shown) = board_window(&fold(vec![vec![board(10, "b", "planning")]]));
    rail_settled();
    assert!(!ui.global::<Board>().get_can_manage());
    assert!(of(&ui, "BoardPlusRow", "Manage boards").is_empty());
    let wire = serde_json::to_value(view()).expect("serialize");
    crate::actions::board::show(&ui, "w", 0, Some(crate::board::parse_view(Some(&wire))));
    assert_eq!(of(&ui, "BoardPlusRow", "Manage boards").len(), 1);
    click(&ui, &of(&ui, "BoardPlusRow", "Manage boards")[0]);
    assert!(ui.global::<Board>().get_managing());
    assert!(of(&ui, "BoardManageLine", "next").len() == 1, "the boards, with what they wait for");
}

/// The filter's label sits right against its select.
#[cfg(feature = "live-preview")]
#[test]
fn the_filter_label_sits_against_its_select() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    let label = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Filter")
        .find(|e| e.size().width > 0.0)
        .expect("the label");
    let select = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppDropdown")
        .find(|e| e.size().width > 0.0)
        .expect("the select");
    let gap = select.absolute_position().x - (label.absolute_position().x + label.size().width);
    assert!((0.0..=10.0).contains(&gap), "the gap is {gap}");
}

/// The centre of `e`.
#[cfg(feature = "live-preview")]
fn middle(e: &i_slint_backend_testing::ElementHandle) -> slint::LogicalPosition {
    let (p, s) = (e.absolute_position(), e.size());
    slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
}

/// Two real clicks at `at`, close enough to count as one double-click.
#[cfg(feature = "live-preview")]
fn double_click(ui: &AppWindow, at: slint::LogicalPosition) {
    use slint::platform::{PointerEventButton, WindowEvent};
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    for _ in 0..2 {
        ui.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
        ui.window().dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    }
}

/// The join halos drawn now.
#[cfg(feature = "live-preview")]
fn lit_halos(ui: &AppWindow) -> usize {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "JoinHalo").filter(|e| e.size().width > 0.0).count()
}

/// Hovering a join lights it, its edges and the cards it waits for; the
/// pointer leaving puts them back.
#[cfg(feature = "live-preview")]
#[test]
fn hovering_a_join_lights_what_it_waits_for() {
    let (ui, _shown) = board_window(&crossing_view());
    rail_settled();
    show_dependencies(&ui);
    let g = ui.global::<Board>();
    assert_eq!(g.get_joins().row_count(), 1);
    assert_eq!(g.get_edges().iter().filter(|e| e.join == 0).count(), 4, "two in, two out");
    assert_eq!((g.get_hot_join(), lit_halos(&ui)), (-1, 0));
    let join = of(&ui, "JoinNode", "all of").into_iter().next().expect("the join");
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: middle(&join) });
    assert_eq!(g.get_hot_join(), 0);
    assert_eq!(lit_halos(&ui), 2, "a and b");
    let far = slint::LogicalPosition::new(middle(&join).x + 600.0, middle(&join).y + 300.0);
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: far });
    assert_eq!((g.get_hot_join(), lit_halos(&ui)), (-1, 0));
}

/// Holding a card lights it, the edges into it and the cards it waits
/// for directly; the release puts them back.
#[cfg(feature = "live-preview")]
#[test]
fn holding_a_card_lights_what_it_waits_for() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let chain = fold(vec![vec![board(10, "g", "execution"), task(1, 10, "a"), task(2, 10, "b"), after(3, 10, "p", &[1, 2]), after(4, 10, "z", &[3])]]);
    let (ui, _shown) = board_window(&chain);
    rail_settled();
    show_dependencies(&ui);
    let g = ui.global::<Board>();
    assert_eq!(g.get_joins().row_count(), 0);
    assert_eq!((g.get_hot_card().as_str(), lit_halos(&ui)), ("", 0));
    let at = middle(&of(&ui, "TaskCard", "p")[0]);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    assert_eq!(g.get_hot_card().as_str(), id(3));
    assert_eq!(lit_halos(&ui), 2, "a and b, not z");
    assert_eq!(g.get_edges().iter().filter(|e| e.to.as_str() == id(3)).count(), 2);
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    assert_eq!((g.get_hot_card().as_str(), lit_halos(&ui)), ("", 0));
}

/// A held card behind a join lights the join and all it waits for.
#[cfg(feature = "live-preview")]
#[test]
fn holding_a_card_behind_a_join_lights_the_join() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (ui, _shown) = board_window(&crossing_view());
    rail_settled();
    show_dependencies(&ui);
    let g = ui.global::<Board>();
    let at = middle(&of(&ui, "TaskCard", "q")[0]);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    assert_eq!((g.get_hot_card().as_str(), g.get_hot_via()), (id(4).as_str(), 0));
    assert_eq!(lit_halos(&ui), 2, "a and b");
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    assert_eq!((g.get_hot_card().as_str(), g.get_hot_via(), lit_halos(&ui)), ("", -1, 0));
}

/// A hovered join that goes away, or a board select, leaves nothing lit.
#[cfg(feature = "live-preview")]
#[test]
fn the_hover_highlight_never_outlives_its_join() {
    let (ui, _shown) = board_window(&crossing_view());
    rail_settled();
    show_dependencies(&ui);
    let g = ui.global::<Board>();
    let hover = || {
        let join = of(&ui, "JoinNode", "all of").into_iter().next().expect("the join");
        let far = slint::LogicalPosition::new(middle(&join).x + 600.0, middle(&join).y + 300.0);
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: far });
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: middle(&join) });
        assert_eq!(g.get_hot_join(), 0);
    };
    hover();
    g.invoke_select(id(10).into());
    assert_eq!(g.get_hot_join(), -1, "a board select");
    hover();
    let fewer = fold(vec![vec![board(10, "g", "execution"), task(1, 10, "a"), task(2, 10, "b"), after(3, 10, "p", &[1, 2])]]);
    let wire = serde_json::to_value(&fewer).expect("serialize");
    crate::actions::board::show(&ui, "w", 0, Some(crate::board::parse_view(Some(&wire))));
    assert_eq!(g.get_joins().row_count(), 0);
    assert_eq!(g.get_hot_join(), -1, "the join went away");
}

/// A join lists what it waits for, cut at four lines; a click opens the
/// whole list with each task's status.
#[cfg(feature = "live-preview")]
#[test]
fn a_join_lists_its_tasks_and_opens_the_whole_list() {
    let mut acts = vec![board(10, "g", "execution")];
    for k in 1..=5u32 {
        acts.push(task(k, 10, &format!("w{k}")));
    }
    acts.push(after(6, 10, "x", &[1, 2, 3, 4, 5]));
    acts.push(after(7, 10, "y", &[1, 2, 3, 4, 5]));
    let (ui, _shown) = board_window(&fold(vec![acts, vec![close(2, "done")]]));
    rail_settled();
    show_dependencies(&ui);
    let g = ui.global::<Board>();
    let j = g.get_joins().row_data(0).expect("the join");
    let lines: Vec<String> = j.lines.iter().map(|l| l.to_string()).collect();
    assert_eq!(lines, ["w1", "w2", "w3", "..."]);
    for t in ["w1", "w3", "..."] {
        assert!(shown_text(&ui, t) >= 1, "{t} shows in the box");
    }
    let join = of(&ui, "JoinNode", "all of").into_iter().next().expect("the join");
    click(&ui, &join);
    assert!(g.get_join_open(), "one click opens the list");
    g.set_join_open(false);
    double_click(&ui, middle(&join));
    assert!(g.get_join_open());
    assert_eq!(open_dialogs(&ui), 1, "a double click opens it once");
    let rows: Vec<(String, String)> = g.get_join_rows().iter().map(|r| (r.title.to_string(), r.status.to_string())).collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[1], ("w2".to_string(), "done".to_string()));
    let modal = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the dialog");
    let listed = modal.query_descendants().match_predicate(|e| e.accessible_label().is_some_and(|l| l == "w5")).find_all();
    assert_eq!(listed.len(), 1, "the modal lists the fifth");
    assert!(buttons(&ui, "Save").is_empty() && buttons(&ui, "Cancel").is_empty(), "read-only");
    click(&ui, &buttons(&ui, "Close")[0]);
    assert!(!g.get_join_open());
}

/// A double-click on a closed task opens it read-only, once: every field,
/// no save, only close.
#[cfg(feature = "live-preview")]
#[test]
fn a_double_click_on_a_closed_task_opens_it_read_only() {
    let mut done = view_packages();
    done.push(vec![json!({"act": "task_set", "id": id(2), "fields": {"acceptance": "it ships"}})]);
    done.push(vec![close(2, "done")]);
    let (ui, _shown) = board_window(&fold(done));
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    show_dependencies(&ui);
    let t2 = of(&ui, "TaskCard", "t2").into_iter().next().expect("t2");
    double_click(&ui, middle(&t2));
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_title().as_str()), ("task", "t2"));
    assert!(g.get_ed_readonly());
    assert_eq!(shown_text(&ui, "Task"), 1, "a title that says no edit");
    assert_eq!(shown_text(&ui, "Acceptance criteria"), 1, "every field shown");
    assert_eq!(g.get_ed_b().as_str(), "it ships");
    assert_eq!(i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppArea").count(), 4);
    assert!(buttons(&ui, "Save").is_empty() && buttons(&ui, "Cancel").is_empty());
    assert!(buttons(&ui, "▸ Criteria and scope").is_empty() && buttons(&ui, "▾ Criteria and scope").is_empty());
    assert_eq!(open_dialogs(&ui), 1);
    assert!(of(&ui, "BoardMenuItem", "Close as done").is_empty(), "no menu");
    click(&ui, &buttons(&ui, "Close")[0]);
    assert_eq!(g.get_ed_kind().as_str(), "");
    assert!(crate::actions::board::with(|st| st.draft.is_empty()), "nothing staged");
}

/// Ctrl held around one key.
#[cfg(feature = "live-preview")]
fn ctrl(ui: &AppWindow, key: slint::platform::Key) {
    use slint::platform::{Key, WindowEvent};
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    type_char(ui, &slint::SharedString::from(key));
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
}

/// Enter and Ctrl+Enter close a read-only modal and stage nothing.
#[cfg(feature = "live-preview")]
#[test]
fn the_keyboard_closes_a_read_only_modal_without_staging() {
    let mut done = view_packages();
    done.push(vec![json!({"act": "task_set", "id": id(2), "fields": {"acceptance": "it ships"}})]);
    done.push(vec![close(2, "done")]);
    let (ui, _shown) = board_window(&fold(done));
    rail_settled();
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    g.invoke_card_opened(id(2).into());
    assert!(g.get_ed_readonly());
    press(&ui, slint::platform::Key::Return);
    assert_eq!(g.get_ed_kind().as_str(), "", "Enter closes");
    g.invoke_card_opened(id(2).into());
    let area = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppArea").next().expect("details");
    click(&ui, &area);
    ctrl(&ui, slint::platform::Key::Return);
    assert_eq!(g.get_ed_kind().as_str(), "", "Ctrl+Enter from a field closes");
    g.invoke_card_opened(id(2).into());
    ctrl(&ui, slint::platform::Key::Return);
    assert_eq!(g.get_ed_kind().as_str(), "", "Ctrl+Enter closes");
    assert!(crate::actions::board::with(|st| st.draft.is_empty()), "nothing staged");
}

/// In the draft a double-click opens an offered task for editing.
#[cfg(feature = "live-preview")]
#[test]
fn a_double_click_in_the_draft_edits() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    double_click(&ui, middle(&of(&ui, "TaskCard", "t4")[0]));
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_readonly()), ("task", false));
    assert_eq!(buttons(&ui, "Save").len(), 1);
    assert_eq!(open_dialogs(&ui), 1, "the second click did not dismiss it");
}

/// A click at the window's top left corner: the scrim of any open dialog.
#[cfg(feature = "live-preview")]
fn scrim_click(ui: &AppWindow) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let at = slint::LogicalPosition::new(5.0, 5.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
}

/// The dialogs open on screen.
#[cfg(feature = "live-preview")]
fn open_dialogs(ui: &AppWindow) -> usize {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "ConfirmModal").filter(|e| e.size().width > 0.0).count()
}

/// A board on a window so wide that its card `t2` (closed) sits beside the
/// dialog, under its scrim.
#[cfg(feature = "live-preview")]
fn wide_closed_window() -> (AppWindow, Shown, slint::LogicalPosition) {
    let mut done = view_packages();
    done.push(vec![close(2, "done")]);
    let (ui, shown) = board_window(&fold(done));
    ui.window().set_size(slint::PhysicalSize::new(2600, 800));
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    show_dependencies(&ui);
    let at = middle(&of(&ui, "TaskCard", "t2")[0]);
    assert!(at.x < (2600.0 - 860.0) / 2.0, "beside the dialog: {at:?}");
    (ui, shown, at)
}

/// A board dialog ignores the rest of the clicks that opened it until the
/// pointer moves away; then a scrim click closes it. Other dialogs close on
/// the first scrim click.
#[cfg(feature = "live-preview")]
#[test]
fn a_board_dialog_ignores_the_opening_spot_until_the_pointer_leaves() {
    let (ui, _shown, at) = wide_closed_window();
    let g = ui.global::<Board>();
    double_click(&ui, at);
    assert_eq!((g.get_ed_kind().as_str(), open_dialogs(&ui)), ("task", 1));
    scrim_click(&ui);
    assert_eq!(g.get_ed_kind().as_str(), "", "away from the spot a scrim click closes it");
    ui.set_confirm_quit_open(true);
    scrim_click(&ui);
    assert!(!ui.get_confirm_quit_open(), "another dialog closes on the first scrim click");
}

/// One click opens a card's modal at once, no timer; a closed card's is
/// read-only.
#[cfg(feature = "live-preview")]
#[test]
fn a_click_opens_the_modal_at_once() {
    let (ui, _shown, at) = wide_closed_window();
    let g = ui.global::<Board>();
    let shot = ui.window();
    shot.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
    shot.dispatch_event(slint::platform::WindowEvent::PointerPressed { position: at, button: slint::platform::PointerEventButton::Left });
    shot.dispatch_event(slint::platform::WindowEvent::PointerReleased { position: at, button: slint::platform::PointerEventButton::Left });
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_readonly(), open_dialogs(&ui)), ("task", true, 1));
}

/// The card's menu button opens the menu, not the modal; so does a right
/// click.
#[cfg(feature = "live-preview")]
#[test]
fn the_menu_button_opens_the_menu_and_not_the_modal() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    show_dependencies(&ui);
    let card = of(&ui, "TaskCard", "t2").into_iter().next().expect("t2");
    let button = card.query_descendants().match_predicate(|e| e.accessible_label().is_some_and(|l| l == "Menu")).find_first().expect("the button");
    click(&ui, &button);
    assert_eq!(g.get_ed_kind().as_str(), "", "no modal");
    assert_eq!(g.get_menu_id().as_str(), id(2));
    assert!(!of(&ui, "BoardMenuItem", "▶️ I am on it").is_empty(), "the menu is open");
}

/// In connect mode a click on a card picks it and opens nothing.
#[cfg(feature = "live-preview")]
#[test]
fn a_click_in_connect_mode_picks_and_opens_nothing() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    g.invoke_connect(id(3).into());
    click(&ui, &of(&ui, "TaskCard", "t2")[0]);
    assert_eq!(g.get_ed_kind().as_str(), "");
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_set", "id": id(3), "fields": {"waits_for": [id(2)]}})]);
}

/// In the draft one click on an editable card opens its editor at once.
#[cfg(feature = "live-preview")]
#[test]
fn a_click_on_an_editable_card_in_the_draft_acts_at_once() {
    let (ui, _shown) = editing_window();
    rail_settled();
    click(&ui, &of(&ui, "TaskCard", "t4")[0]);
    assert_eq!(ui.global::<Board>().get_ed_kind().as_str(), "task", "no double-click wait");
}

/// A triple click leaves one modal open and no menu.
#[cfg(feature = "live-preview")]
#[test]
fn a_triple_click_opens_the_modal_once() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (ui, _shown, at) = wide_closed_window();
    let g = ui.global::<Board>();
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    for n in 1..=3 {
        ui.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
        ui.window().dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
        assert_eq!(open_dialogs(&ui), 1, "after click {n} the one dialog stays");
    }
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_readonly()), ("task", true));
    assert!(of(&ui, "BoardMenuItem", "Close as done").is_empty() && of(&ui, "BoardMenuItem", "▶️ I am on it").is_empty(), "no menu");
}

/// Every field keeps its label above it, filled or not.
#[cfg(feature = "live-preview")]
#[test]
fn every_field_keeps_its_label() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    g.invoke_open_edit(id(4).into());
    click(&ui, &buttons(&ui, "▸ Criteria and scope")[0]);
    g.set_ed_title("x".into());
    g.set_ed_a("some".into());
    g.set_ed_b("some".into());
    g.set_ed_c("some".into());
    g.set_ed_d("some".into());
    for label in ["Title", "Details", "Acceptance criteria", "Out of scope", "Preconditions"] {
        assert_eq!(shown_text(&ui, label), 1, "{label} stays when filled");
    }
    assert_eq!(shown_text(&ui, "Waits for"), 1, "the label, beside the cards' handles");
}

/// The modal widens by its grip, never narrower than it opened.
#[cfg(feature = "live-preview")]
#[test]
fn the_modal_widens_by_its_grip() {
    let (ui, _shown) = editing_window();
    rail_settled();
    ui.global::<Board>().invoke_open_edit(id(2).into());
    let card = || i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the dialog").size().width;
    assert_eq!(card(), 860.0);
    let grip = || i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-wgrip").next().expect("the grip");
    let from = middle(&grip());
    drag_start(&ui, from, slint::LogicalPosition::new(from.x + 60.0, from.y));
    drag_end(&ui, slint::LogicalPosition::new(from.x + 60.0, from.y));
    assert!((card() - 980.0).abs() < 1.0, "{}", card());
    let from = middle(&grip());
    drag_start(&ui, from, slint::LogicalPosition::new(from.x - 400.0, from.y));
    drag_end(&ui, slint::LogicalPosition::new(from.x - 400.0, from.y));
    assert_eq!(card(), 860.0, "the default is the floor");
    let from = middle(&grip());
    drag_start(&ui, from, slint::LogicalPosition::new(from.x + 600.0, from.y));
    drag_end(&ui, slint::LogicalPosition::new(from.x + 600.0, from.y));
    assert_eq!(card(), 1200.0 - 48.0, "the window less its margin is the cap");
}

/// The waits-for select adds a pill, a pill's X removes it; the save
/// stages exactly the pills.
#[cfg(feature = "live-preview")]
#[test]
fn pills_add_and_remove_what_a_task_waits_for() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    g.invoke_open_edit(id(4).into());
    let modal = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the dialog");
    let select = modal.query_descendants().match_type_name("AppDropdown").find_first().expect("the select");
    click(&ui, &select);
    let entry = of(&ui, "Rectangle", "#2 t3");
    assert_eq!(entry.len(), 1, "t3 may be added");
    // a popup's elements report popup coordinates; it opens 2px below the select
    let (sp, ss, ep, es) = (select.absolute_position(), select.size(), entry[0].absolute_position(), entry[0].size());
    let at = slint::LogicalPosition::new(sp.x + ep.x + es.width / 2.0, sp.y + ss.height + 2.0 + ep.y + es.height / 2.0);
    for ev in [
        slint::platform::WindowEvent::PointerMoved { position: at },
        slint::platform::WindowEvent::PointerPressed { position: at, button: slint::platform::PointerEventButton::Left },
        slint::platform::WindowEvent::PointerReleased { position: at, button: slint::platform::PointerEventButton::Left },
    ] {
        ui.window().dispatch_event(ev);
    }
    let chosen: Vec<String> = g.get_ed_chosen().iter().map(|p| p.label.to_string()).collect();
    assert_eq!(chosen, ["#1 t2", "#2 t3"]);
    assert_eq!(g.get_ed_add_labels().row_count(), 1, "nothing left to add");
    let x = of(&ui, "Rectangle", "Remove #1 t2");
    assert_eq!(x.len(), 1);
    click(&ui, &x[0]);
    assert_eq!(g.get_ed_chosen().iter().map(|p| p.label.to_string()).collect::<Vec<_>>(), ["#2 t3"]);
    click(&ui, &buttons(&ui, "Save")[0]);
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_set", "id": id(4), "fields": {"waits_for": [id(3)]}})]);
}

/// "New time conditional" has the same waits-for select, and "Now" writes the
/// clock in the field's format.
#[cfg(feature = "live-preview")]
#[test]
fn a_conditional_picks_its_waits_and_now_fills_the_time() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &buttons(&ui, "New time conditional")[0]);
    assert_eq!(g.get_ed_add_labels().row_count(), 4, "the prompt and three tasks");
    let modal = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the dialog");
    assert!(modal.query_descendants().match_type_name("AppDropdown").find_first().is_some(), "the same select");
    let clock = molt_core::datetime::parse_datetime("2031-02-03T04:05").expect("a time") + chrono::Duration::seconds(59);
    crate::board::CLOCK.with(|c| c.set(Some(clock)));
    click(&ui, &buttons(&ui, "Now")[0]);
    crate::board::CLOCK.with(|c| c.set(None));
    let at = g.get_ed_a().to_string();
    assert_eq!(at, "2031-02-03 04:05", "the clock's minute: due at once");
    assert!(molt_core::datetime::parse_datetime(&at.replacen(' ', "T", 1)).is_some(), "{at}");
    g.set_ed_title("p".into());
    g.invoke_form_edited();
    assert!(g.get_ed_ok());
}

/// Type `text` one key at a time.
#[cfg(feature = "live-preview")]
fn type_text(ui: &AppWindow, text: &str) {
    for c in text.chars() {
        type_char(ui, &c.to_string());
    }
}

/// The labels shown in the problem colour.
#[cfg(feature = "live-preview")]
fn missing_labels(ui: &AppWindow) -> Vec<String> {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "FieldLabel")
        .filter(|e| e.size().width > 0.0)
        .filter_map(|e| e.query_descendants().match_type_name("Text").find_first())
        .filter_map(|t| t.accessible_label())
        .map(|l| l.to_string())
        .filter(|l| l.ends_with("(required)"))
        .collect()
}

/// A conditional typed key by key: each unmet field says so once the
/// form was touched, and Save enables when the time parses.
#[cfg(feature = "live-preview")]
#[test]
fn a_conditional_typed_by_key_names_what_is_missing_and_then_enables() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &buttons(&ui, "New time conditional")[0]);
    assert!(missing_labels(&ui).is_empty(), "nothing typed yet");
    type_text(&ui, "p");
    assert_eq!(missing_labels(&ui), ["Not before (UTC, YYYY-MM-DD HH:MM) (required)"]);
    assert!(!g.get_ed_ok());
    let field = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppField")
        .filter(|e| e.size().width > 0.0)
        .nth(1)
        .expect("the time field");
    click(&ui, &field);
    type_text(&ui, "2030-01-0");
    assert!(!g.get_ed_ok(), "half a time");
    assert_eq!(missing_labels(&ui).len(), 1, "does not parse yet");
    type_text(&ui, "1 10:00");
    assert_eq!(g.get_ed_a().as_str(), "2030-01-01 10:00");
    assert!(g.get_ed_ok());
    assert!(missing_labels(&ui).is_empty());
    let title = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppField").find(|e| e.size().width > 0.0).expect("the title");
    click(&ui, &title);
    press(&ui, slint::platform::Key::Backspace);
    assert_eq!(missing_labels(&ui), ["Title (required)"]);
    assert_eq!(buttons(&ui, "Add").len(), 1);
    assert!(!g.get_ed_ok(), "Add is disabled");
}

/// One typed character is a title: Add enables and stages it.
#[cfg(feature = "live-preview")]
#[test]
fn a_one_character_title_enables_add() {
    let (ui, _shown) = editing_window();
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &buttons(&ui, "New task")[0]);
    assert!(!g.get_ed_ok());
    type_char(&ui, "x");
    assert_eq!(g.get_ed_title().as_str(), "x", "the title field had the focus");
    assert!(g.get_ed_ok());
    let add = buttons(&ui, "Add");
    assert_eq!(add.len(), 1);
    click(&ui, &add[0]);
    let act = crate::actions::board::with(|st| st.draft.first().cloned()).expect("staged");
    assert_eq!((act["act"].clone(), act["title"].clone()), (json!("task_add"), json!("x")));
}

// ---- against a real engine ----

/// One seat `a` of an `a`/`b` republic with the board, against a real
/// engine: `rule_m` of two, `applied` committed before it opens.
struct Node {
    w: WalletHandle,
    ui: AppWindow,
    last: Arc<Mutex<Option<SessionSettings>>>,
    chat_ui: Arc<Mutex<ChatUiState>>,
}

impl Node {
    fn open(root: &std::path::Path, rt: &tokio::runtime::Runtime, rule_m: u8, applied: &[(Surface, serde_json::Value)], log: &[molt_core::WorkspaceEvent]) -> Node {
        Node::open_seats(root, rt, &["a", "b"], rule_m, applied, log)
    }

    /// [`Node::open`] for another roster.
    fn open_seats(root: &std::path::Path, rt: &tokio::runtime::Runtime, seats: &[&str], rule_m: u8, applied: &[(Surface, serde_json::Value)], log: &[molt_core::WorkspaceEvent]) -> Node {
        i_slint_backend_testing::init_no_event_loop();
        let (mut ws, now) = chain_workspace_applied(root, rule_m, seats, false, &["quests"], applied);
        for (seq, body) in (2u64..).zip(log.iter().cloned()) {
            ws.append(&molt_core::EventEnvelope { prev_seq: seq - 1, seq, ts: now, by: "b".to_string(), body })
                .expect("append");
        }
        ws.sync().expect("sync");
        drop(ws);
        Node::start(root, rt)
    }

    /// A fresh engine and window on the workspace already in `root`.
    fn start(root: &std::path::Path, rt: &tokio::runtime::Runtime) -> Node {
        let (w, _) = node_with_chat(root);
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, 0);
        crate::actions::board::with(|st| *st = crate::board::BoardUi::default());
        crate::actions::board::pump();
        crate::actions::board::wire(&ui);
        let node = Node { w, ui, last: Arc::new(Mutex::new(None)), chat_ui: Arc::new(Mutex::new(ChatUiState::default())) };
        crate::actions::board::wire_draft(&node.ui, &node.ctx(rt));
        rt.block_on(async {
            let id = molt_storage::scan_workspaces(root).first().map(|e| e.info().id).expect("on disk");
            node.w.execute(Command::OpenWorkspace { id }).await.expect("opens");
        });
        node.mirror(rt);
        node
    }

    fn mirror(&self, rt: &tokio::runtime::Runtime) {
        rt.block_on(mirror(&self.w, &self.ui, &self.last, &self.chat_ui));
    }

    fn head_hash(&self, rt: &tokio::runtime::Runtime) -> String {
        match rt.block_on(self.w.execute(Command::Status)) {
            Ok(Reply::Status(s)) => s.chain_sync.head_hash,
            other => panic!("status: {other:?}"),
        }
    }

    fn ctx(&self, rt: &tokio::runtime::Runtime) -> Ctx {
        Ctx { rt: rt.handle().clone(), wallet: self.w.clone().into(), weak: self.ui.as_weak(), last_settings: self.last.clone(), chat_ui: self.chat_ui.clone() }
    }

    fn nav(&self) -> Vec<String> {
        self.ui.global::<Board>().get_nav().iter().map(|r| r.label.to_string()).collect()
    }

    fn card(&self, title: &str) -> Option<crate::BoardCard> {
        self.ui.global::<Board>().get_cards().iter().find(|c| c.title == title)
    }

    /// Run the landings the engine round trips post, until `done` holds.
    fn until(&self, what: &str, done: impl Fn(&Node) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            crate::actions::board::pump();
            if done(self) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Wait until the chain head moves past `before`, then mirror.
    fn await_head_past(&self, rt: &tokio::runtime::Runtime, before: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.head_hash(rt) == before {
            assert!(std::time::Instant::now() < deadline, "the package never sealed");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        self.mirror(rt);
    }

    fn stored_draft(&self, rt: &tokio::runtime::Runtime) -> String {
        rt.block_on(crate::actions::board::load_draft(&self.w)).0
    }

    /// The editor, opened as the window opens it, given a title, saved.
    fn add(&self, kind: &str, target: &str, title: &str) {
        let g = self.ui.global::<Board>();
        g.invoke_open_new(kind.into(), target.into());
        assert_eq!(g.get_ed_kind().as_str(), kind);
        g.set_ed_title(title.into());
        g.invoke_form_edited();
        assert!(g.get_ed_ok());
        g.invoke_save_edit();
        g.set_ed_kind("".into());
    }

    fn marked(&self, title: &str) -> i32 {
        self.card(title).map_or(-1, |c| c.mark)
    }
}

/// An applied package: board 10 `b` in execution with task 1 `one`.
fn one_task() -> serde_json::Value {
    json!({"op": OP, "summary": "s", "base_rev": 0, "acts": [board(10, "b", "execution"), task(1, 10, "one")]})
}

/// A package proposed and approved through the engine shows in the nav
/// and as cards.
#[test]
fn a_voted_package_reaches_the_nav_and_the_graph() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[], &[]);
    assert!(node.nav().is_empty(), "no board by default");
    assert!(node.ui.global::<Board>().get_none());
    let before = node.head_hash(&rt);
    let payload = json!({"op": OP, "summary": "launch", "base_rev": 0, "acts": [
        {"act": "board_add", "ref": "l", "title": "launch", "state": "execution"},
        {"act": "task_add", "ref": "t", "board": "@l", "title": "ship it", "human": true},
        {"act": "task_add", "board": "@l", "title": "tag", "waits_for": ["@t"]}
    ]});
    let reply = rt.block_on(node.w.execute(Command::Propose { surface: Surface::Quests, payload })).expect("taken");
    assert!(matches!(reply, Reply::Proposed { .. }), "{reply:?}");
    node.await_head_past(&rt, &before);
    assert_eq!(node.nav(), ["Execution", "launch"]);
    let g = node.ui.global::<Board>();
    assert_eq!(g.get_numbers().as_str(), "tasks 0/2");
    assert_eq!(card_titles(&node.ui), ["ship it", "tag"]);
    assert_eq!(g.get_edges().row_count(), 1);
    assert!(node.card("ship it").expect("card").human);
}

/// Applied `board_ops` and Kanban blocks fold to no board.
#[test]
fn older_board_blocks_show_no_board() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    let old = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "board_add", "id": id(2), "title": "old", "state": "planning"}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, kanban), (Surface::Quests, old)], &[]);
    assert!(!node.head_hash(&rt).is_empty(), "the chain verified");
    assert!(node.nav().is_empty());
    let g = node.ui.global::<Board>();
    assert!(!g.get_present() && g.get_none());
}

/// A pending package's card carries the engine's act lines and its
/// would-be-void advisory.
#[test]
fn a_pending_package_card_carries_its_lines_and_the_void_note() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let pending = molt_core::WorkspaceEvent::Proposed {
        id: ProposalId(7),
        surface: Surface::Quests,
        payload: json!({"op": OP, "summary": "close", "base_rev": 1,
            "acts": [{"act": "task_close", "id": id(9), "verdict": "done"}]}),
    };
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, one_task())], &[pending]);
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    let card = tab.pending.iter().find(|p| p.id == 7).expect("the pending card");
    let short = molt_core::board_fold::short_id(&id(9));
    assert!(card.notes.starts_with(&format!("close task {short}: done\nwould be void: ")), "{}", card.notes);
    assert!(card.notes_bad && card.board_op);
}

/// The chat opens from a task: the engine names the channel, the chat
/// surface shows it titled by the task, a post lands in it.
#[test]
fn the_chat_opens_from_a_task() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let ctx = node.ctx(&rt);
    crate::actions::chat::wire(&node.ui, &ctx);
    crate::actions::workspace::wire(&node.ui, &ctx);
    let opened = rt.block_on(crate::actions::board::task_chat(&node.w, id(1)));
    crate::actions::board::land_task_chat(&node.ui, opened);
    let key = format!("topic:{}", molt_core::board_view::task_topic(&id(1)));
    assert_eq!(node.ui.get_selected_channel().as_str(), key);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.ui.get_selected_surface().as_str() != "chat" {
        assert!(std::time::Instant::now() < deadline, "the chat surface never came up");
        std::thread::sleep(std::time::Duration::from_millis(50));
        node.mirror(&rt);
    }
    assert_eq!(node.ui.get_selected_channel_label().as_str(), "one");
    let channel = ChannelRef::Topic { name: molt_core::board_view::task_topic(&id(1)) };
    rt.block_on(node.w.execute(Command::Chat { body: "on it".to_string(), quote: None, channel })).expect("posted");
    node.mirror(&rt);
    let log = surface_tab(&node.ui, "chat").expect("chat").log;
    assert!(log.iter().any(|l| l.text.as_str().contains("on it")), "the post shows in the task channel");
    let row = node.ui.get_chat_channels().iter().find(|c| c.key.as_str() == key).expect("listed");
    assert_eq!((row.label.as_str(), row.icon.as_str()), ("one", "📋"));
}

/// A closed task's chat is refused by the engine and surfaces as a toast.
#[test]
fn a_closed_tasks_chat_fault_is_told() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let closed = json!({"op": OP, "summary": "s", "base_rev": 1, "acts": [close(1, "discarded")]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task()), (Surface::Quests, closed)], &[]);
    let out = rt.block_on(crate::actions::board::task_chat(&node.w, id(1)));
    assert!(out.is_err(), "{out:?}");
    crate::actions::board::land_task_chat(&node.ui, out);
    assert!(!node.ui.get_toast_text().is_empty(), "the fault is told");
    assert!(!node.ui.get_selected_channel().as_str().contains("task:"), "no channel switch");
}

/// Two tasks go through the draft - staged, marked on the graph, dry-run
/// by the engine - into ONE vote.
#[test]
fn two_tasks_go_through_the_draft_into_one_vote() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, one_task())], &[]);
    let g = node.ui.global::<Board>();
    assert!(!g.get_editing());
    g.invoke_edit();
    node.until("the empty draft's offers", |n| n.ui.global::<Board>().get_can_task());
    assert!(g.get_editing() && !g.get_drafting(), "the draft opens empty");
    node.add("task", &id(10), "a");
    node.add("task", &id(10), "c");
    assert_eq!(g.get_counts().as_str(), "+2");
    node.until("the task shows, marked", |n| n.marked("a") == crate::board::MARK_ADDED);
    assert_eq!(g.get_void().as_str(), "");
    let row = g.get_nav().iter().find(|r| r.label == "b").expect("the board");
    assert_eq!(row.mark, crate::board::MARK_CHANGED, "the nav marks the board it touches");
    g.invoke_propose();
    assert!(g.get_proposing(), "one propose at a time");
    g.invoke_propose();
    node.until("the proposal carries it", |n| !n.ui.global::<Board>().get_drafting());
    assert!(!g.get_proposing() && !g.get_editing());
    node.mirror(&rt);
    let pending = surface_tab(&node.ui, "quests").expect("the surface").pending;
    assert_eq!(pending.row_count(), 1, "one vote, the second click sent nothing");
    let card = pending.row_data(0).expect("the card");
    assert!(card.notes.lines().next().is_some_and(|l| l.contains("add task") && l.contains('a')), "{}", card.notes);
    node.until("the stored draft is cleared", |n| n.stored_draft(&rt).is_empty());
}

/// The draft is stored as it changes and comes back after a restart,
/// asked for by the window itself when it enters the workspace.
#[test]
fn the_draft_survives_a_restart() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    node.add("task", &id(10), "a");
    let staged = crate::actions::board::with(|st| st.draft[0]["id"].clone());
    node.until("the draft is stored", |n| n.stored_draft(&rt).contains("task_add"));
    rt.block_on(node.w.execute(Command::CloseWorkspace)).expect("closes");
    drop(node);

    let again = Node::start(tmp.path(), &rt);
    let g = again.ui.global::<Board>();
    again.until("the stored draft is back", |n| n.ui.global::<Board>().get_drafting());
    assert!(g.get_editing());
    assert_eq!(g.get_counts().as_str(), "+1");
    again.until("its task shows, marked", |n| n.marked("a") == crate::board::MARK_ADDED);
    assert_eq!(crate::actions::board::with(|st| st.draft[0]["id"].clone()), staged);
}

/// A package accepted meanwhile voids the draft, and the board says so
/// before it is proposed.
#[test]
fn a_draft_voided_by_another_package_says_so() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_edit();
    node.until("the offers", |n| n.card("one").is_some_and(|c| c.link));
    g.invoke_open_edit(id(1).into());
    g.set_ed_title("two".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    node.until("the new title shows", |n| n.marked("two") == crate::board::MARK_CHANGED);
    assert_eq!(g.get_void().as_str(), "", "it applies");

    let before = node.head_hash(&rt);
    let theirs = json!({"op": OP, "summary": "drop", "base_rev": 1, "acts": [{"act": "task_remove", "id": id(1)}]});
    rt.block_on(node.w.execute(Command::Propose { surface: Surface::Quests, payload: theirs })).expect("taken");
    node.await_head_past(&rt, &before);
    node.until("the draft says it would be void", |n| n.ui.global::<Board>().get_void().starts_with("would be void: "));
    assert!(g.get_drafting(), "the draft stays to be undone or discarded");
    assert!(node.card("one").is_none() && node.card("two").is_none(), "the board as it now stands");
    assert!(!g.get_can_task() && !g.get_can_edit(), "nothing is offered behind the act that faults");
}

/// An existing task edited in the draft shows `~` and its new title;
/// undo restores it.
#[test]
fn an_edited_task_is_marked_and_undo_restores_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_edit();
    node.until("the offers", |n| n.card("one").is_some_and(|c| c.link));
    g.invoke_card_clicked(id(1).into());
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_title().as_str(), g.get_ed_new()), ("task", "one", false));
    g.set_ed_title("two".into());
    g.set_ed_b("it ships".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    node.until("the new title, marked", |n| n.marked("two") == crate::board::MARK_CHANGED);
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "task_set", "id": id(1), "fields": {"title": "two", "acceptance": "it ships"}})]);
    g.invoke_undo();
    assert_eq!(node.marked("one"), 0, "undo restores");
}

/// A pending package of seat b's, canonical: task 70 on board 10.
fn theirs() -> serde_json::Value {
    json!({"op": OP, "summary": "theirs", "base_rev": 1, "acts": [task(70, 10, "theirs")]})
}

/// Two versions - b's on the board, this seat takes it over and
/// proposes the next one, which names the first; one vote applies it.
#[test]
fn two_versions_the_second_names_the_first_and_one_vote_applies_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[first]);
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    assert!(tab.pending.iter().any(|p| p.id == 7 && p.board_op), "the card opens on the board");
    let g = node.ui.global::<Board>();
    g.invoke_show_proposal(7);
    assert_eq!(g.get_viewing(), 7);
    assert!(!g.get_editing(), "a proposal is read, not edited");
    node.until("the proposal shows, marked", |n| n.marked("theirs") == crate::board::MARK_ADDED);
    g.invoke_take_over(false);
    assert_eq!(g.get_viewing(), 0);
    assert!(g.get_drafting());
    assert_eq!(g.get_replaces().as_str(), "replaces #7");
    let before = node.head_hash(&rt);
    g.invoke_propose();
    node.await_head_past(&rt, &before);
    node.until("the second version is in", |n| !n.ui.global::<Board>().get_drafting());
    node.mirror(&rt);
    assert!(node.card("theirs").is_some(), "one vote applied the second");
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    let still = tab.pending.iter().find(|p| p.id == 7).expect("the first stays on the table");
    assert!(still.notes.contains("would be void: "), "{}", still.notes);
    let applied = tab.accepted.iter().find(|p| p.id != 7 && p.notes.contains("replaces")).expect("the second, applied");
    assert!(applied.notes.lines().next().is_some_and(|l| l == "replaces #7"), "{}", applied.notes);
}

/// A problem mark puts the red dot on the board's nav row and head, and
/// turns the card red.
#[test]
fn the_red_dot_appears_with_a_problem_mark() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let marked = molt_core::WorkspaceEvent::TaskMarked { task: id(1), mark: molt_core::board_marks::Mark::Problem, n: 1 };
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[marked]);
    let g = node.ui.global::<Board>();
    assert!(g.get_nav().iter().find(|r| r.label == "b").expect("b").problem, "the red dot on the nav row");
    assert!(g.get_problem(), "and in the head");
    let c = node.card("one").expect("the card");
    assert_eq!((c.marks_label.as_str(), c.tone), ("⚠️ b", 3));
}

/// A mark click reaches the engine; its refusal is told as it says it.
#[test]
fn a_mark_click_reaches_the_engine_and_its_refusal_is_told() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_open_menu(id(1).into());
    assert!(g.get_menu_markable());
    g.invoke_mark_task(id(99).into(), "working".into());
    node.until("the refusal is told", |n| !n.ui.get_toast_text().is_empty());
    assert_eq!(node.ui.get_toast_text().as_str(), format!("unknown task {}", id(99)));
}

/// No background task runs between the local edit and an external close.
#[test]
fn an_external_workspace_switch_keeps_the_last_queued_edit() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let ws = match rt
        .block_on(node.w.execute(Command::ReadSession))
        .expect("session")
    {
        Reply::Session(s) => s.active_workspace,
        _ => panic!("missing session"),
    };
    let board = node.ui.global::<Board>();
    // Fill the wallet mailbox before the switch gets a chance to run.
    for i in 0..160 {
        board.invoke_draft_save(format!("prior-{i}").into());
    }
    board.invoke_draft_save("last".into());
    rt.block_on(node.w.execute(Command::CloseWorkspace))
        .expect("close from outside the GUI");
    rt.block_on(node.w.execute(Command::OpenWorkspace { id: ws }))
        .expect("reopen");
    assert_eq!(node.stored_draft(&rt), "last");
}

#[test]
fn the_quit_flush_waits_for_the_latest_board_draft() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    node.ui.global::<Board>().on_draft_save(|_| {});
    node.add("task", &id(10), "final edit");
    let stored = crate::actions::workspace::drafts_stored(&node.ui.as_weak()).expect("quit flush");
    rt.block_on(stored);
    assert!(node.stored_draft(&rt).contains("final edit"));
}

/// A workspace switch stores the draft before it goes, even when no
/// per-change save has reached the engine yet.
#[test]
fn a_workspace_switch_stores_the_draft_first() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    crate::actions::workspace::wire(&node.ui, &node.ctx(&rt));
    // the per-change saves are held back: only the switch may store it
    node.ui.global::<Board>().on_draft_save(|_| {});
    node.add("task", &id(10), "a");
    let active = || match rt.block_on(node.w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s.active_workspace,
        other => panic!("session: {other:?}"),
    };
    let ws = active();
    node.ui.invoke_close_workspace();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !active().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the workspace never closed");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    rt.block_on(node.w.execute(Command::OpenWorkspace { id: ws })).expect("reopens");
    assert!(node.stored_draft(&rt).contains("task_add"), "the switch stored the draft first");
}

/// The proposal bar greys Approve and Decline where the card does.
#[test]
fn the_proposal_bar_greys_a_vote_already_cast() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, one_task())], &[first]);
    let g = node.ui.global::<Board>();
    g.invoke_show_proposal(7);
    assert_eq!(g.get_view_my_vote(), 0);
    rt.block_on(node.w.execute(Command::Approve { proposal: ProposalId(7), note: None })).expect("approved");
    node.mirror(&rt);
    assert_eq!(g.get_viewing(), 7, "still pending at 2 of 2");
    assert_eq!(g.get_view_my_vote(), 1, "Approve greys like the card's");
}

/// The card's "On the board" opens the package on the board.
#[cfg(feature = "live-preview")]
#[test]
fn the_cards_button_opens_the_package_on_the_board() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, one_task())], &[first]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("proposals".into());
    let _shown = show_headless(ui);
    rail_settled();
    let went = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let w = went.clone();
    ui.on_select_view(move |s, v| w.borrow_mut().push(format!("{s}/{v}")));
    let on = buttons(ui, "On the board");
    assert_eq!(on.len(), 1, "the pending board card offers it");
    click(ui, &on[0]);
    assert_eq!(ui.global::<Board>().get_viewing(), 7);
    assert_eq!(*went.borrow(), ["quests/board"]);
}

/// Taking over asks before a staged draft goes; cancel keeps it,
/// confirm replaces it.
#[cfg(feature = "live-preview")]
#[test]
fn taking_over_a_staged_draft_asks_first() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, one_task())], &[first]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    // Exercise the legacy card controls in isolation. Real workspaces open WorkflowPane.
    ui.global::<crate::Flow>().set_offered(false);
    let _shown = show_headless(ui);
    rail_settled();
    node.add("task", &id(10), "mine");
    let g = ui.global::<Board>();
    g.invoke_show_proposal(7);
    let modal = || i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "ConfirmModal").count();
    click(ui, &buttons(ui, "Take over and continue")[0]);
    assert_eq!(modal(), 1, "a staged draft: it asks");
    click(ui, &buttons(ui, "Cancel")[0]);
    assert_eq!(modal(), 0);
    assert_eq!(crate::actions::board::with(|st| st.draft.len()), 1, "cancel keeps the draft");
    assert_eq!(g.get_viewing(), 7);
    click(ui, &buttons(ui, "Take over and continue")[0]);
    let confirm = buttons(ui, "Take over and continue");
    assert_eq!(confirm.len(), 2, "the bar's and the modal's");
    let in_modal = confirm.into_iter().max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y)).expect("the modal's");
    click(ui, &in_modal);
    assert_eq!(modal(), 0);
    assert_eq!(g.get_viewing(), 0);
    assert_eq!(crate::actions::board::with(|st| (st.draft.len(), st.replaces)), (1, Some(7)), "the proposal's act, naming it");
    assert_eq!(crate::actions::board::with(|st| st.draft[0]["id"].clone()), json!(id(70)));
}

/// A mark set from the card menu reaches the engine and shows on the card.
#[cfg(feature = "live-preview")]
#[test]
fn a_mark_from_the_menu_shows_on_the_card() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, one_task())], &[]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    // Exercise the legacy card controls in isolation. Real workspaces open WorkflowPane.
    ui.global::<crate::Flow>().set_offered(false);
    let _shown = show_headless(ui);
    rail_settled();
    show_dependencies(ui);
    let card = of(ui, "TaskCard", "one").into_iter().next().expect("the card");
    let button = card.query_descendants().match_predicate(|e| e.accessible_label().is_some_and(|l| l == "Menu")).find_first().expect("the menu button");
    click(ui, &button);
    let working = of(ui, "BoardMenuItem", "▶️ I am on it");
    assert_eq!(working.len(), 1, "the menu button opens the menu");
    working[0].invoke_accessible_default_action();
    node.until("the mark shows on the card", |n| {
        n.mirror(&rt);
        assert_eq!(n.ui.get_toast_text().as_str(), "", "no refusal");
        n.card("one").is_some_and(|c| c.marks.iter().collect::<Vec<_>>() == ["▶️"] && c.marks_label == "▶️ a")
    });
}

#[cfg(feature = "live-preview")]
#[test]
fn overview_priority_opens_task_and_marks_without_drafting() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    click(&ui, &buttons(&ui, "Priority")[0]);
    let pane = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "PriorityPane")
        .next().expect("priority pane");
    assert!(pane.size().height > 320.0, "the hidden canvas leaves room for the list: {:?}", pane.size());
    let titles: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "PriorityRow")
        .filter_map(|row| row.accessible_label()).collect();
    assert_eq!(titles, ["t2", "t3", "t4"]);
    click(&ui, &of(&ui, "PriorityRow", "t4")[0]);
    assert_eq!(g.get_task_dependencies(), "t2");
    assert!(g.get_task_markable(), "waiting tasks still accept marks");
    click(&ui, &of(&ui, "PriorityRow", "t3")[0]);
    let called = std::rc::Rc::new(std::cell::RefCell::new(None));
    let out = called.clone();
    g.on_mark_task(move |key, mark| *out.borrow_mut() = Some((key.to_string(), mark.to_string())));
    click(&ui, &buttons(&ui, "I am on it")[0]);
    assert_eq!(*called.borrow(), Some((id(3), "working".to_string())));
    assert!(!g.get_editing());
    click(&ui, &buttons(&ui, "Dependencies")[0]);
    assert_eq!(of(&ui, "TaskCard", "t3").len(), 1);
}

#[cfg(feature = "live-preview")]
#[test]
fn execution_starts_in_priority_and_closure_needs_a_draft() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let g = ui.global::<Board>();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert_eq!(of(&ui, "PriorityRow", "t2").len(), 1);
    click(&ui, &of(&ui, "PriorityRow", "t2")[0]);
    assert!(buttons(&ui, "Close as done").is_empty());
    click(&ui, &buttons(&ui, "Edit")[0]);
    assert!(buttons(&ui, "Close as done").is_empty(), "await the engine's offer");
    land_dry_run(&ui, &view_packages());
    assert!(buttons(&ui, "I am on it").is_empty(), "no personal actions in a draft");
    click(&ui, &buttons(&ui, "Close as done")[0]);
    assert_eq!(crate::actions::board::with(|st| st.draft.clone()), [close(2, "done")]);
    assert!(g.get_drafting() && !g.get_proposing());
    land_dry_run(&ui, &view_packages());
    assert!(buttons(&ui, "Close as done").is_empty());
    click(&ui, &buttons(&ui, "Undo")[0]);
    assert!(!g.get_drafting());
}

#[cfg(feature = "live-preview")]
#[test]
fn priority_filter_keeps_matching_rows_and_focus() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    click(&ui, &buttons(&ui, "Priority")[0]);
    g.invoke_set_filter(3);
    assert!(of(&ui, "PriorityRow", "t2").is_empty());
    assert_eq!(of(&ui, "PriorityRow", "t3").len(), 1);
    assert_eq!(g.get_focused_task(), id(3));
    click(&ui, &buttons(&ui, "Clear filter")[0]);
    assert_eq!(of(&ui, "PriorityRow", "t2").len(), 1);
    assert_eq!(g.get_focused_task(), id(3));
}

#[cfg(feature = "live-preview")]
#[test]
fn seat_marks_follow_the_label_and_show_overflow() {
    use molt_core::board_marks::Mark;
    use molt_core::board_view::SeatMark;
    super::signs::software();
    let mut v = view();
    let t = v.tasks.iter_mut().find(|t| t.title == "t2").expect("task");
    t.marks = ('a'..='h').map(|seat| SeatMark {
        seat: seat.to_string(),
        mark: if seat == 'a' { Mark::Problem } else { Mark::Working },
    }).collect();
    let (ui, _shown) = board_on_backend(&v);
    ui.global::<Board>().invoke_select(id(10).into());
    rail_settled();
    for pane in ["Priority", "Dependencies"] {
        click(&ui, &buttons(&ui, pane)[0]);
        let label = "⚠️ a  ▶️ b  ▶️ c  ▶️ d  ▶️ e  ▶️ f  ▶️ g  ▶️ h";
        let marks = of(&ui, "SeatMarks", label).pop().expect("full seat label");
        let shot = ui.window().take_snapshot().expect("snapshot");
        let at = marks.absolute_position();
        let size = ui.global::<Theme>().get_fs_cap();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let px = |f: f32| f.round() as usize;
        let y = px(at.y + marks.size().height / 2.0) * shot.width() as usize;
        let colors = |i: f32| &shot.as_slice()[y + px(at.x + i * size)..y + px(at.x + (i + 1.0) * size)];
        assert!(colors(0.0).iter().any(|p| p.r > 210 && p.g > 150 && p.b < 120), "{pane}: warning first");
        assert!(colors(1.0).iter().any(|p| p.b > 160 && p.r < 110), "{pane}: work second");
        let more = marks.query_descendants().match_predicate(|e| e.accessible_label().is_some_and(|l| l == "…")).find_all();
        assert_eq!(more.len(), 1, "{pane}: overflow");
        assert!(more[0].absolute_position().x + more[0].size().width <= at.x + 60.0, "{pane}: fits");
    }
}

#[test]
fn workflow_designer_keeps_new_drafts_private_and_shows_dependencies() {
    let (ui, _shown) = board_window(&view());
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", "");
    flow.invoke_act("new".into());
    assert_eq!(flow.get_nodes().row_count(), 2);
    flow.invoke_act("add".into());
    assert_eq!(flow.get_nodes().row_count(), 3);
    flow.invoke_edit("title".into(), "Example".into());
    let saved = crate::actions::board::workflow::stored("sample").expect("draft preserved on quit");
    assert!(saved.contains("Example"));
    flow.invoke_act("back".into());
    assert_eq!(flow.get_rows().row_count(), 1);
    crate::actions::board::workflow::adopt(&ui, "another", 0, json!({"runs":[],"templates":[]}));
    assert!(crate::actions::board::workflow::stored("sample").is_none());
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", &saved);
    flow.invoke_act("templates".into());
    flow.invoke_act("filter:1".into());
    flow.invoke_act("open:0".into());
    assert_eq!(flow.get_nodes().row_count(), 3);
    assert!(flow.get_nodes().iter().any(|n| n.title == "Example"));
}

#[cfg(feature = "live-preview")]
fn workflow_snapshot(ui: &AppWindow, mode: &str) {
    if let Ok(dir) = std::env::var("MOLT_WORKFLOW_SHOTS") {
        let shot = ui.window().take_snapshot().expect("snapshot");
        image::save_buffer(
            format!("{dir}/{mode}.png"),
            shot.as_bytes(),
            shot.width(),
            shot.height(),
            image::ExtendedColorType::Rgba8,
        )
        .expect("save");
    }
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_catalogue_and_live_dashboard() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    let flow = ui.global::<crate::Flow>();
    rail_settled();
    let catalogue: Vec<_> = (1..=100)
        .map(|id| {
            json!({
                "id":id,"design":{
                    "title":format!("Research report {id}"),"goal":"Compare findings and publish the research.",
                    "tasks":[{"key":"a","title":"Research","after":["start"]}],"end":["a"],"tags":["Analysis"]
                },"total":4,"success":3,"failed":1,"rate":75.0
            })
        })
        .collect();
    let mut runs: Vec<_> = ["Research report", "Monthly review", "Editorial planning"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            json!({
                "id":i+1,"source":1,"rank":i+1,"title":name,"state":if i==2{"waiting"}else{"active"},
                "done":if i==2{0}else{1},"expired":i==1,"tasks":[
                    {"key":"a","title":"Collect sources","after":["start"],"status":"done"},
                    {"key":"b","title":"Write report","after":["a"],"status":"in_progress"}
                ],"end":["b"]
            })
        })
        .collect();
    for i in 0..28 {
        let mut closed = runs[0].clone();
        closed["id"] = json!(i + 4);
        closed["title"] = json!(format!("Archive report {i}"));
        closed["state"] = json!(if i % 3 == 0 { "failed" } else { "success" });
        closed["created"] = json!(1800000000 + i * 86400);
        closed["closure"] = json!({"at":1800006000+i*86400,"comment":"Reviewed","proposal":i+40});
        runs.push(closed);
    }
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":runs,"templates":catalogue}));
    assert_eq!(flow.get_rows().row_count(), 3);
    for mode in ["live", "archive", "templates", "open:0"] {
        flow.invoke_act(mode.into());
        workflow_snapshot(&ui, mode);
    }
    assert_eq!(flow.get_nodes().row_count(), 3);
    flow.invoke_act("back".into());
    flow.invoke_act("launch:0".into());
    assert_eq!(flow.get_primary(), "Propose start");
    for mode in ["back", "archive", "next", "open:0"] {
        flow.invoke_act(mode.into());
    }
    assert!(flow.get_fields().iter().all(|f| f.kind == "text" || f.kind == "markdown"));
    assert!(flow.get_fields().iter().any(|f| f.value == "Reviewed"));
    flow.invoke_act("back".into());
    assert_eq!(flow.get_pages(), "2 / 2");
    assert_eq!(flow.get_rows().row_count(), 4);
}

#[test]
fn workflow_vote_has_a_readable_title() {
    let v = json!({"op":"workflow","action":"close","run":2,"result":"failed","comment":"Late"});
    let title = crate::surfaces::display_title(1, &v);
    assert!(title.contains("abschließen") && title.contains("FAILED"), "{title}");
}

#[test]
fn workflow_mark_from_inspector_survives_engine_refresh() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open_seats(tmp.path(), &rt, &["a"], 1, &[], &[]);
    let propose = |payload| {
        let before = node.head_hash(&rt);
        let reply = rt
            .block_on(node.w.execute(Command::Propose {
                surface: Surface::Quests,
                payload,
            }))
            .expect("propose");
        let Reply::Proposed { id, .. } = reply else {
            panic!("proposal expected")
        };
        node.await_head_past(&rt, &before);
        id.0
    };
    let markdown = "## Sources\n\n- Read **both** reports.\n".repeat(150);
    let source = propose(json!({"op":"workflow","action":"publish","design":{
        "title":"Study","goal":"Compare",
        "tasks":[{"key":"a","after":["start"],"title":"Read","description":markdown,"criteria":markdown}],
        "end":["a"]
    }}));
    propose(json!({"op":"workflow","action":"start","source":source}));
    let flow = node.ui.global::<crate::Flow>();
    assert!(flow.get_offered());
    assert_eq!(flow.get_rows().row_count(), 1);
    flow.invoke_act("open:0".into());
    flow.invoke_act("node:a".into());
    assert_eq!(
        flow.get_fields()
            .iter()
            .filter(|f| f.value == markdown.as_str())
            .count(),
        2
    );
    flow.invoke_act("flag:1".into());
    node.until("working mark", |n| {
        n.mirror(&rt);
        flow.get_fields().iter().any(|f| f.kind == "marks" && f.chosen == 1)
    });
}

#[test]
fn workflow_vote_explains_the_design_without_json() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let pending = molt_core::WorkspaceEvent::Proposed {
        id: ProposalId(7),
        surface: Surface::Quests,
        payload: json!({"op":"workflow","action":"publish","design":{
            "title":"Study","goal":"Compare","tasks":[
                {"key":"a","after":["start"],"title":"Read","criteria":"List references"}
            ],"end":["a"]
        }}),
    };
    let node = Node::open(tmp.path(), &rt, 2, &[], &[pending]);
    let tab = surface_tab(&node.ui, "quests").expect("surface");
    let card = tab.pending.iter().find(|p| p.id == 7).expect("pending vote");
    assert!(
        card.notes.starts_with("Compare") && card.notes.contains("List references"),
        "{}",
        card.notes
    );
}

#[test]
fn workflow_search_uses_content_and_source_names() {
    let (ui, _shown) = board_window(&view());
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        1,
        json!({
            "templates":[{"id":15,"design":{"title":"Field study","goal":"Compare","tags":["Research"]}}],
            "runs":[{"id":17,"title":"Report","source":15,"state":"active","rank":1,"tasks":[{"status":"in_progress"}]}]
        }),
    );
    assert!(flow.get_filters().iter().any(|label| label.contains("Field study")));
    flow.invoke_act("templates".into());
    for (q, count) in [("research", 1), ("design", 0), ("study", 1)] {
        flow.set_query(q.into());
        flow.invoke_act("search".into());
        assert_eq!(flow.get_rows().row_count(), count);
    }
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_markdown_editors_keep_long_task_text_through_restore_and_publication() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let adopt = |ws| crate::actions::board::workflow::adopt(&ui, ws, 0, json!({"runs":[],"templates":[]}));
    adopt("sample");
    crate::actions::board::land_draft(&ui, "sample", "");
    flow.invoke_act("new".into());
    flow.invoke_edit("title".into(), "Review".into());
    flow.invoke_edit("goal".into(), "Compare".into());
    flow.invoke_act("add".into());
    let mut expected = json!({});
    for (key, label) in [("description", "Description"), ("criteria", "Success criteria")] {
        let areas = of(&ui, "AppArea", label);
        assert_eq!(areas.len(), 1, "{label} needs a multiline editor");
        assert!(areas[0].size().height > 90.);
        click(&ui, &areas[0]);
        type_char(&ui, &format!("## {label}"));
        press(&ui, slint::platform::Key::Return);
        let body = "\n- **Überprüfen**\n- [ ] Compare `x`\n\n".repeat(150);
        type_char(&ui, &body);
        expected[key] = json!(format!("## {label}\n{body}"));
    }
    let open = || click(&ui, &buttons(&ui, "Expand")[0]);
    let full = |label| {
        let area = of(&ui, "AppArea", label).into_iter().next().expect("full page field");
        assert!(area.size().height > 420. && area.size().width > 650., "full page editor");
        area
    };
    workflow_snapshot(&ui, "long-draft");
    open();
    workflow_snapshot(&ui, "long-editor");
    click(&ui, &full("Description"));
    type_char(&ui, "Appendix");
    press(&ui, slint::platform::Key::Escape);
    assert!(flow.get_document().is_empty());
    assert_eq!(flow.get_selected(), "t1");
    assert_eq!(buttons(&ui, "Expand").len(), 2);
    open();
    click(&ui, &buttons(&ui, "Success criteria")[0]);
    full("Success criteria");
    click(&ui, &buttons(&ui, "‹  Back to task")[0]);
    let edited = flow.get_fields().iter().find(|f| f.key == "description").expect("description");
    assert!(edited.value.contains("Appendix"));
    assert_eq!(edited.value.len(), expected["description"].as_str().expect("description").len() + 8);
    expected["description"] = json!(edited.value.as_str());
    let saved = crate::actions::board::workflow::stored("sample").expect("draft");
    adopt("other");
    adopt("sample");
    crate::actions::board::land_draft(&ui, "sample", &saved);
    for cmd in ["templates", "filter:1", "open:0", "node:t1"] {
        flow.invoke_act(cmd.into());
    }
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    flow.invoke_act("primary".into());
    let mut pool = molt_core::workflow::Pool::default();
    let vote = pool.prepare(sent.borrow().clone(), 1).expect("valid design");
    pool.apply(&vote, 1, 1).expect("publish");
    let run = pool.prepare(json!({"action":"start","source":1}), 2).expect("start");
    pool.apply(&run, 2, 2).expect("approve");
    let view = pool.view(2, 0);
    for key in ["description", "criteria"] {
        assert_eq!(view["runs"][0]["tasks"][0][key], expected[key], "{key}");
    }
    crate::actions::board::workflow::adopt(&ui, "sample", 0, view);
    for cmd in ["back", "live", "open:0", "node:t1"] {
        flow.invoke_act(cmd.into());
    }
    workflow_snapshot(&ui, "long-run");
    open();
    click(&ui, &full("Description"));
    type_char(&ui, "no edits on a live run");
    click(&ui, &buttons(&ui, "Success criteria")[0]);
    click(&ui, &full("Success criteria"));
    press(&ui, slint::platform::Key::Escape);
    assert!(flow.get_document().is_empty());
    assert_eq!(
        flow.get_fields()
            .iter()
            .filter(|f| f.kind == "markdown")
            .count(),
        4
    );
    assert_eq!(flow.get_selected(), "t1");
    assert!(flow.get_fields().iter().any(|f| f.value.as_str() == expected["description"]));
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_dependencies_group_marks_the_actual_predecessors() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", "");
    for cmd in ["new", "add", "add"] {
        flow.invoke_act(cmd.into());
    }
    let dependency = || of(&ui, "AppDropdown", "Dependencies").into_iter().next().expect("predecessor select");
    let group = || {
        flow.get_fields()
            .iter()
            .find(|f| f.kind == "dependencies")
            .expect("dependencies group")
    };
    let fields = flow.get_fields().iter().collect::<Vec<_>>();
    let criteria = fields.iter().position(|f| f.key == "criteria").expect("success criteria");
    assert_eq!(fields[criteria + 1].kind, "dependencies", "dependencies follow success criteria");
    assert_eq!(group().label, "Dependencies");
    assert_eq!(group().chosen, 1);
    let human = || {
        of(&ui, "AppCheck", "Needs a human")
            .into_iter()
            .next()
            .expect("human checkbox")
    };
    human().invoke_accessible_default_action();
    workflow_snapshot(&ui, "designer");
    let width = || of(&ui, "AppArea", "Description")[0].size().width;
    let narrow = width();
    click(&ui, &buttons(&ui, "Expand editor")[0]);
    assert!(width() > narrow * 1.5);
    click(&ui, &buttons(&ui, "Show graph")[0]);
    dependency().invoke_accessible_default_action();
    press(&ui, slint::platform::Key::Return);
    assert_eq!(group().chosen, 0);
    assert!(group().value.contains("Start"));
    dependency().invoke_accessible_default_action();
    press(&ui, slint::platform::Key::Return);
    assert_eq!(group().chosen, 1);
    flow.invoke_act("add".into());
    dependency().invoke_accessible_default_action();
    type_char(&ui, " ");
    assert_eq!(group().chosen, 2);
    assert!(flow.get_lines().iter().any(|e| (e.channel_x - e.sx).abs() > 90.));
    workflow_snapshot(&ui, "multiselect");
    press(&ui, slint::platform::Key::DownArrow);
    type_char(&ui, " ");
    assert_eq!(group().selections.iter().collect::<Vec<_>>(), [true, false]);
    press(&ui, slint::platform::Key::Escape);

    // The menu opens upwards near the window edge. A click must leave
    // it open for the next pick, just like toggling with the space bar.
    use slint::platform::{PointerEventButton, WindowEvent};
    click(&ui, &dependency());
    let mut position = dependency().absolute_position();
    position.x += 60.;
    position.y -= 20.;
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(group().chosen, 2);
    type_char(&ui, " ");
    assert_eq!(group().chosen, 1, "mouse selection keeps the list open");
    press(&ui, slint::platform::Key::Escape);
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_human_flag_stays_visible_on_the_task_card() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", "");
    for cmd in ["new", "add"] {
        flow.invoke_act(cmd.into());
    }
    let count = || of(&ui, "HumanBadge", "Needs a human").len();
    assert_eq!(count(), 0);
    flow.invoke_act("human".into());
    assert_eq!(count(), 1);
    flow.invoke_act("node:start".into());
    assert_eq!(count(), 1);
    flow.invoke_act("node:t1".into());
    flow.invoke_act("human".into());
    assert_eq!(count(), 0);
    crate::actions::board::workflow::adopt(
        &ui,
        "live",
        0,
        json!({
            "templates":[], "runs":[{"id":1,"rank":1,"state":"active","title":"Review","end":["a"],
                "tasks":[{"key":"a","after":["start"],"title":"Read","status":"in_progress","human":true}]}]
        }),
    );
    flow.invoke_act("open:0".into());
    assert_eq!(count(), 1);
    assert!(flow
        .get_nodes()
        .iter()
        .any(|n| n.key == "a" && n.meta.contains("IN PROGRESS")));
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_optional_goal_and_tag_pills() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let adopt = |ws, runs| {
        crate::actions::board::workflow::adopt(&ui, ws, 0, json!({"runs":runs,"templates":[]}))
    };
    adopt(
        "finished",
        json!([{"id":2,"tasks":[{"status":"done"}],"done":1}]),
    );
    assert_eq!(flow.get_tab(), "burnup");
    adopt("sample", json!([]));
    assert_eq!(flow.get_tab(), "templates");
    crate::actions::board::land_draft(&ui, "sample", "");
    flow.invoke_act("new".into());
    flow.invoke_edit("title".into(), "Review".into());
    for name in ["Design", "design", "Site plans", "Other"] {
        let input = of(&ui, "AppField", "Add tag").remove(0);
        click(&ui, &input);
        type_char(&ui, name);
        press(&ui, slint::platform::Key::Return);
    }
    flow.invoke_act("tag:Transkription und Qualitätskontrolle der Buchkapitel".into());
    rail_settled();
    workflow_snapshot(&ui, "tag-editor");
    let pill = |label| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .expect("removable tag")
    };
    let first = pill("Remove Design");
    let second = pill("Remove Site plans");
    let long = pill("Remove Transkription und Qualitätskontrolle der Buchkapitel");
    assert!(first.size().width > 30. && first.size().width < 110., "{:?}", first.size());
    assert_eq!(first.absolute_position().y, second.absolute_position().y);
    assert!(second.absolute_position().x > first.absolute_position().x + first.size().width);
    assert!(long.absolute_position().y > first.absolute_position().y);
    click(&ui, &long);
    click(&ui, &pill("Remove Other"));
    flow.invoke_act("add".into());
    let card = || flow.get_nodes().iter().find(|n| n.key == "t1").unwrap();
    let small = card().card_h;
    flow.invoke_edit("title".into(), "Transkription und Qualitätskontrolle der Buchkapitel mit Querverweisen".into());
    rail_settled();
    workflow_snapshot(&ui, "long-card");
    let tall = card();
    assert!(tall.card_h > small + 20., "{} vs {small}", tall.card_h);
    let end = flow.get_nodes().iter().find(|n| n.key == "end").unwrap();
    assert!(end.top > tall.top + tall.card_h);
    flow.invoke_act("node:start".into());
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    flow.invoke_act("primary".into());
    let design = sent.borrow()["design"].clone();
    assert_eq!(design["tags"], json!(["Design", "Site plans"]));
    assert!(design.get("parameters").is_none());
    flow.invoke_act("back".into());
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[],"templates":[{"id":5,"design":design}]}),
    );
    workflow_snapshot(&ui, "tags");
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Design")
            .any(|e| e.size().width > 0.)
    );
    assert_eq!(
        flow.get_rows()
            .row_data(0)
            .expect("tagged template")
            .tags
            .row_count(),
        2
    );
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_required_fields_flash_and_clear_individually_before_publication() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(&ui, "sample", 1, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", "");
    let proposals = std::rc::Rc::new(std::cell::Cell::new(0));
    let calls = proposals.clone();
    flow.on_propose(move |_| calls.set(calls.get() + 1));
    flow.invoke_act("new".into());
    assert!(flow.get_message().is_empty());
    flow.invoke_edit("title".into(), "   ".into());
    flow.invoke_act("primary".into());
    assert_eq!(proposals.get(), 0, "missing fields must block publication locally");
    for word in ["Titel", "Task"] {
        assert!(flow.get_message().contains(word), "{}", flow.get_message());
    }
    flow.invoke_act("add".into());
    flow.invoke_act("primary".into());
    assert_eq!(flow.get_selected(), "start");
    assert!(!flow.get_message().contains("Task"));
    let tick = || i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(240));
    let fill = |label| {
        let field = of(&ui, "AppField", label).into_iter().next().expect("required field");
        let p = field.absolute_position();
        let image = ui.window().take_snapshot().expect("validation");
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let px = |f: f32| f.round() as usize;
        image.as_slice()[px(p.y + 7.) * image.width() as usize + px(p.x + 7.)]
    };
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
    let first = fill("Titel *");
    assert!(first.r > first.g, "red flash");
    assert_eq!(of(&ui, "AppArea", "Ziel (optional)").len(), 1);
    workflow_snapshot(&ui, "validation");
    tick();
    assert_ne!(first, fill("Titel *"));
    tick();
    assert_eq!(of(&ui, "AppArea", "Ziel (optional)").len(), 1);
    tick();
    flow.invoke_edit("title".into(), "Bericht".into());
    assert!(flow.get_message().is_empty());
    assert_ne!(first, fill("Titel *"));
    flow.invoke_act("primary".into());
    assert_eq!(proposals.get(), 1);
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_local_draft_can_be_discarded_without_a_vote() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
    crate::actions::board::land_draft(&ui, "sample", "");
    flow.on_propose(|_| panic!("discard is local"));
    let persisted = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let disk = persisted.clone();
    ui.global::<crate::Board>().on_draft_save(move |value| *disk.borrow_mut() = value.to_string());
    for name in ["Keep", "Discard"] {
        flow.invoke_act("new".into());
        flow.invoke_edit("title".into(), name.into());
        flow.invoke_act("back".into());
    }
    assert!(flow.get_rows().iter().all(|r| r.badge == "Local draft"));
    let idx = flow
        .get_rows()
        .iter()
        .position(|r| r.title == "Discard")
        .expect("draft");
    flow.invoke_act(format!("open:{idx}").into());
    click(&ui, &buttons(&ui, "Delete draft")[0]);
    click(&ui, &buttons(&ui, "Cancel")[0]);
    assert!(flow.get_editing());
    click(&ui, &buttons(&ui, "Delete draft")[0]);
    click(&ui, &buttons(&ui, "Delete permanently")[0]);
    assert!(!flow.get_detail());
    let saved = crate::actions::board::workflow::stored("sample").expect("other draft");
    assert!(saved.contains("Keep") && !saved.contains("Discard"));
    assert_eq!(*persisted.borrow(), saved);
    click(&ui, &buttons(&ui, "Delete")[0]);
    click(&ui, &buttons(&ui, "Delete permanently")[0]);
    assert!(crate::actions::board::workflow::stored("sample").is_none());
    assert!(persisted.borrow().is_empty(), "clear the stored draft on the last deletion");
    assert_eq!(flow.get_rows().row_count(), 0);
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_schedule_uses_optional_calendar_and_utc_time() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let data = json!({"runs":[],"templates":[{"id":7,"design":{"title":"Study","goal":"Compare",
        "tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}}]});
    crate::actions::board::workflow::adopt(&ui, "sample", 1, data);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    for cmd in ["templates", "launch:0", "primary"] {
        flow.invoke_act(cmd.into());
    }
    assert!(sent.borrow().get("start").is_none() && sent.borrow().get("target").is_none());
    assert_eq!(flow.get_fields().iter().filter(|f| f.kind == "schedule").count(), 2);
    workflow_snapshot(&ui, "time-default");
    let toggle = |label| click(&ui, &of(&ui, "AppCheck", label)[0]);
    let start = || flow.get_fields().iter().find(|f| f.key == "start").expect("start");
    let now = chrono::Utc::now().timestamp();
    toggle("Start planen");
    toggle("Zielzeit festlegen");
    flow.invoke_act("primary".into());
    let first = sent.borrow()["start"].as_i64().expect("start");
    assert!(first > now && first <= now + 3601 && first % 3600 == 0);
    assert_eq!(sent.borrow()["target"], first + 86400);
    workflow_snapshot(&ui, "time-values");
    let date = start().value.to_string();
    click(&ui, &buttons(&ui, &date)[0]);
    click(&ui, &buttons(&ui, "›")[0]);
    workflow_snapshot(&ui, "time-calendar");
    click(&ui, &buttons(&ui, "15")[0]);
    assert_ne!(start().value, date);
    flow.invoke_act("primary".into());
    assert!(flow.get_message().contains("Zielzeit"));
    assert_eq!(sent.borrow()["start"], first);
    toggle("Zielzeit festlegen");
    let minutes = of(&ui, "AppDropdown", "Start · Minute");
    minutes[0].invoke_accessible_default_action();
    workflow_snapshot(&ui, "time-minutes");
    press(&ui, slint::platform::Key::DownArrow);
    press(&ui, slint::platform::Key::Return);
    flow.invoke_act("primary".into());
    assert!(sent.borrow().get("target").is_none());
    let chosen = sent.borrow()["start"].as_i64().expect("date");
    assert_eq!(chosen % 3600, 60);
    assert_eq!(
        chrono::DateTime::from_timestamp(chosen, 0)
            .expect("UTC")
            .format("%d")
            .to_string(),
        "15"
    );
    toggle("Start planen");
    flow.invoke_act("primary".into());
    assert!(sent.borrow().get("start").is_none());
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_burnup_counts_voted_tasks_across_live_runs() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let now = chrono::Utc::now().timestamp();
    let run = |id, title: &str, days: i64, total: usize, dates: &[i64]| {
        let tasks: Vec<_> = (0..total)
            .map(|i: usize| {
                let when = dates.get(i);
                json!({"key":format!("t{i}"),"status":if when.is_some() {"done"} else {"in_progress"},
                "completion":when.map(|d|json!({"at": now-d*86400}))})
            })
            .collect();
        json!({"id":id,"rank":id,"title":title,"created":now-days*86400,"tasks":tasks,
              "done":dates.len(),"state":"active"})
    };
    let a = run(1, "Release checklist", 14, 12, &[13, 12, 10, 9, 9, 7, 5, 4, 2]);
    let b = run(2, "Design review", 11, 6, &[8, 6, 3]);
    let mut closed = run(3, "Archived", 20, 10, &[15]);
    closed["closure"] = json!({"at":now-86400});
    let adopt = |runs| crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":runs,"templates":[]}));
    adopt(json!([a, b, closed]));
    assert!(
        of(&ui, "Burnup", "Progress").is_empty(),
        "Live starts with the list"
    );
    assert_eq!(
        flow.get_rows().row_data(0).expect("live row").title,
        "Release checklist"
    );
    assert!(shown_text(&ui, "75%") > 0);
    let nav_progress = || {
        of(&ui, "ViewRow", "Progress")[0]
            .accessible_value()
            .unwrap_or_default()
    };
    assert_eq!(nav_progress(), "67%");
    let show_chart = || click(&ui, &of(&ui, "ViewRow", "Progress")[0]);
    show_chart();
    assert_eq!(flow.get_tab(), "burnup");
    assert_eq!(flow.get_rows().row_count(), 0);
    assert_eq!(of(&ui, "Burnup", "Progress").len(), 1);
    let stats = || (flow.get_burn().total, flow.get_burn().done, flow.get_burn().index);
    assert_eq!(stats(), (18, 12, 0));
    let series = || {
        flow.get_burn()
            .steps
            .iter()
            .map(|s| s.done)
            .collect::<Vec<_>>()
    };
    assert_eq!(series(), [0, 1, 2, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(
        flow.get_burn()
            .steps
            .iter()
            .map(|s| s.total)
            .collect::<Vec<_>>(),
        [12, 12, 12, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18]
    );
    workflow_snapshot(&ui, "burnup");
    let chart = of(&ui, "Burnup", "Progress").remove(0);
    let mut position = middle(&chart);
    position.x = chart.absolute_position().x + chart.size().width - 30.;
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    let last = flow.get_burn().steps.iter().last().expect("last event");
    targets_settled();
    workflow_snapshot(&ui, "burnup-hover");
    let readout = format!("{} UTC   ·   12 / 18", last.stamp);
    assert!(i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, &readout).next().is_some());
    click(&ui, &of(&ui, "ViewRow", "Live  2")[0]);
    assert!(of(&ui, "Burnup", "Progress").is_empty());
    show_chart();
    let choose = || of(&ui, "AppDropdown", "Progress scope")[0].invoke_accessible_default_action();
    choose();
    press(&ui, slint::platform::Key::DownArrow);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(stats(), (12, 9, 1));
    assert_eq!(series(), [0, 1, 2, 3, 5, 6, 7, 8, 9]);
    assert_eq!(nav_progress(), "67%");
    workflow_snapshot(&ui, "burnup-single");
    adopt(json!([b, a]));
    assert_eq!(stats(), (12, 9, 2));
    let scope = || {
        of(&ui, "AppDropdown", "Progress scope")[0]
            .accessible_value()
            .expect("scope")
    };
    assert!(scope().contains("Release checklist"));
    adopt(json!([b]));
    assert_eq!(flow.get_tabs().row_count(), 3);
    assert_eq!(flow.get_tabs().row_data(2).unwrap().key, "burnup");
    assert!(of(&ui, "ViewRow", "Archive  0").is_empty());
    assert_eq!(nav_progress(), "50%");
    assert_eq!(stats(), (6, 3, 0));
    assert_eq!(scope(), "All live workflows");
    let finished = run(2, "Design review", 11, 6, &[8, 6, 3, 2, 1, 0]);
    adopt(json!([finished]));
    assert_eq!(stats(), (6, 6, 0));
    assert_eq!(nav_progress(), "100%");
    assert_eq!(series().last(), Some(&6));
    assert_eq!(of(&ui, "Burnup", "Progress").len(), 1);
    workflow_snapshot(&ui, "burnup-complete");
    crate::actions::board::workflow::adopt(&ui, "sample", 1, json!({"runs":[finished],"templates":[]}));
    assert_eq!(of(&ui, "ViewRow", "Fortschritt").len(), 1);
    assert_eq!(of(&ui, "Burnup", "Fortschritt").len(), 1);
    adopt(json!([closed]));
    assert_eq!(flow.get_tabs().row_count(), 3);
    assert!(of(&ui, "ViewRow", "Progress").is_empty());
    assert_eq!(flow.get_tab(), "templates");
    flow.invoke_act("burnup".into());
    assert_eq!(flow.get_tab(), "templates");
    assert!(of(&ui, "Burnup", "Progress").is_empty());
    flow.invoke_act("archive".into());
    assert_eq!(flow.get_tab(), "archive");
    adopt(json!([]));
    assert_eq!(flow.get_tabs().row_count(), 2);
    assert_eq!(flow.get_tab(), "templates");
    assert!(of(&ui, "ViewRow", "Archive  0").is_empty());
    adopt(json!([run(4, "New", 0, 3, &[])]));
    assert_eq!(nav_progress(), "0%");
    show_chart();
    assert_eq!(flow.get_tab(), "burnup");
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_task_discussion_returns_to_the_same_task_and_one_seat_can_toggle_all_marks() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let mut pool = molt_core::workflow::Pool::default();
    let publish = pool
        .prepare(
            json!({"action":"publish","design":{
                "title":"Study","goal":"Compare","tasks":[
                    {"key":"a","after":["start"],"title":"Read"},
                    {"key":"b","after":["start"],"title":"Review"}],"end":["a","b"]
            }}),
            1,
        )
        .expect("publication");
    pool.apply(&publish, 1, 1).expect("publish");
    let start = pool.prepare(json!({"action":"start","source":1}), 2).expect("start");
    let applied = [(Surface::Quests, publish), (Surface::Quests, start)];
    super::signs::software();
    let (mut ws, _) = chain_workspace_applied(tmp.path(), 3, &["a", "b", "c", "d", "e"], false, &["quests"], &applied);
    ws.sync().expect("sync");
    drop(ws);
    let node = Node::start(tmp.path(), &rt);
    let ui = &node.ui;
    let ctx = node.ctx(&rt);
    crate::actions::chat::wire(ui, &ctx);
    crate::actions::workspace::wire(ui, &ctx);
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    let _shown = show_headless(ui);
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    flow.invoke_act("open:0".into());
    flow.invoke_act("node:b".into());
    crate::actions::board::wire_task_chat(ui, &ctx);
    // The headless backend has no event loop to deliver push_session.
    let sync_session = |n: &Node| {
        let Reply::Session(session) = rt.block_on(n.w.execute(Command::ReadSession)).expect("session") else {
            panic!("session expected");
        };
        crate::mirror::apply_session(ui, &session, false, &n.chat_ui);
        n.mirror(&rt);
    };
    ui.invoke_select_view("quests".into(), "board".into());
    node.until("open board", |n| {
        sync_session(n);
        ui.get_selected_surface() == "quests" && ui.get_selected_view() == "board"
    });
    rail_settled();
    click(ui, &buttons(ui, "Task discussion")[0]);
    node.until("task chat", |n| {
        sync_session(n);
        ui.get_selected_surface() == "chat"
    });
    let back = || buttons(ui, "‹  Back to task");
    assert!(ui.get_selected_channel().starts_with("topic:task:"));
    assert_eq!(back().len(), 1);
    let key = ui.get_selected_channel();
    ui.invoke_select_channel("group".into());
    assert_eq!(back().len(), 1);
    ui.invoke_select_channel(key);
    node.mirror(&rt);
    rail_settled();
    workflow_snapshot(ui, "task-chat");
    assert!(shown_text(ui, "Review") > 0, "show the task name in the thread");
    click(ui, &back()[0]);
    node.until("back to board", |n| {
        sync_session(n);
        ui.get_selected_surface() == "quests" && ui.get_selected_view() == "board"
    });
    assert_eq!(flow.get_selected(), "b");
    assert_eq!(flow.get_title(), "Study");
    rail_settled();
    click(ui, &buttons(ui, "Task discussion")[0]);
    node.until("second jump", |n| {
        sync_session(n);
        ui.get_selected_surface() == "chat"
    });
    press(ui, slint::platform::Key::Escape);
    node.until("escape back to board", |n| {
        sync_session(n);
        ui.get_selected_surface() == "quests" && ui.get_selected_view() == "board"
    });
    assert_eq!(flow.get_selected(), "b");
    // A channel opened from the chat rail has no remembered origin.
    let channel = ui.get_selected_channel();
    flow.invoke_act("node:a".into());
    ui.invoke_select_view("chat".into(), "today".into());
    node.until("direct chat", |n| {
        sync_session(n);
        ui.get_selected_surface() == "chat"
    });
    ui.invoke_select_channel(channel);
    rail_settled();
    assert_eq!(back().len(), 1);
    press(ui, slint::platform::Key::Escape);
    node.until("direct discussion source", |n| {
        sync_session(n);
        ui.get_selected_surface() == "quests" && flow.get_selected() == "b"
    });
    let notice = ui.get_toast_text();
    for (flag, want) in [(1, 1), (2, 3), (4, 7), (1, 6), (4, 2), (2, 0)] {
        let label = match flag {
            1 => "Working on it",
            2 => "Request help",
            _ => "Problem",
        };
        click(ui, &of(ui, "MarkToggle", label)[0]);
        node.until("independent personal flags", |n| {
            n.mirror(&rt);
            assert_eq!(ui.get_toast_text(), notice);
            flow.get_fields().iter().any(|f| f.kind == "marks" && f.chosen == want)
        });
    }
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_sidebar_tracks_tabs_and_counts() {
    let (ui, _shown) = board_window(&view());
    let flow = ui.global::<crate::Flow>();
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[{"id":2},{"id":3,"closure":"success"}],"templates":[]}),
    );
    rail_settled();
    for (label, tab) in [
        ("Templates  0", "templates"),
        ("Archive  1", "archive"),
        ("Live  1", "live"),
    ] {
        let rows = of(&ui, "ViewRow", label);
        assert_eq!(rows.len(), 1, "{label}");
        click(&ui, &rows[0]);
        assert_eq!(flow.get_tab(), tab);
    }
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_live_tasks_follow_language_changes() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    let flow = ui.global::<crate::Flow>();
    let run = json!({"templates":[], "runs":[{"id":1,"rank":1,"state":"active",
        "title":"Buchprojekt","end":["c"],"tasks":[
            {"key":"a","after":["start"],"title":"Quelle prüfen","status":"done"},
            {"key":"b","after":["a"],"title":"Transkription der einzelnen Kapitel überprüfen","status":"in_progress"},
            {"key":"c","after":["b"],"title":"Wiki exportieren","status":"blocked"}
        ]}]});
    crate::actions::board::workflow::adopt(&ui, "sample", 0, run.clone());
    flow.invoke_act("open:0".into());
    assert!(flow.get_task_rows().iter().any(|r| r.meta.contains("DONE")));
    crate::actions::board::workflow::adopt(&ui, "sample", 1, run);
    for (state, tone) in [("Erledigt", 2), ("In Bearbeitung", 1), ("Blockiert", 0)] {
        assert!(flow.get_task_rows().iter().any(|r| r.meta.contains(state) && r.tone == tone));
        assert!(flow.get_nodes().iter().any(|n| n.meta.contains(state) && n.tone == tone));
    }
    rail_settled();
    workflow_snapshot(&ui, "task-colors");
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_graph_marks_follow_each_seat_without_moving_the_cards() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let update = |marks| {
        crate::actions::board::workflow::adopt(
            &ui,
            "sample",
            0,
            json!({
                "templates":[], "runs":[{"id":1,"rank":1,"state":"active","title":"Review","end":["a","b"],
                    "tasks":[{"key":"a","after":["start"],"title":"Read","status":"in_progress","human":true,"marks":marks},
                             {"key":"b","after":["start"],"title":"Compare","status":"in_progress"}]}]
            }),
        );
    };
    update(json!([]));
    flow.invoke_act("open:0".into());
    assert!(flow
        .get_fields()
        .iter()
        .all(|f| f.kind != "schedule" && f.key != "schedule"));
    flow.invoke_act("node:a".into());
    let height = flow.get_canvas_h();
    let badge = |name| of(&ui, "TaskMarkBadge", name).len();
    let mine = json!({"member":"a","working":true,"help_requested":true,"problem":true,"mine":true,"bits":7});
    let other = json!({"member":"b","working":true});
    update(json!([mine, other]));
    assert_eq!(badge("Working on it · 2"), 1);
    assert_eq!(badge("Help requested · 1"), 1);
    assert_eq!(badge("Problem · 1"), 1);
    assert_eq!(of(&ui, "HumanBadge", "Needs a human").len(), 1);
    assert_eq!(flow.get_canvas_h(), height);
    workflow_snapshot(&ui, "task-marks");
    flow.invoke_act("node:b".into());
    update(json!([other]));
    assert_eq!(badge("Working on it · 1"), 1);
    assert_eq!(badge("Help requested · 1"), 0);
    assert_eq!(badge("Problem · 1"), 0);
    workflow_snapshot(&ui, "task-mark");
    update(json!([]));
    assert_eq!(badge("Working on it · 1"), 0);
    assert_eq!(flow.get_canvas_h(), height);
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_priority_arrows_propose_one_place_without_guessing_a_rank() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let run = |id, rank, title: &str| {
        json!({"id":id, "rank":rank, "title":title,"state":"active",
        "tasks":[{"key":"a","after":["start"],"title":"Read","status":"in_progress","rank":1},
                 {"key":"b","after":["start"],"title":"Compare","status":"in_progress","rank":2}],
        "end":["a","b"]})
    };
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({
            "runs":[run(12,1,"Review"),run(23,2,"Study")],"templates":[]
        }),
    );
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    let arrow = |label| click(&ui, &of(&ui, "PriorityArrow", label)[0]);
    arrow("Move up · Review");
    assert!(sent.borrow().is_null());
    arrow("Move up · Study");
    assert_eq!(
        *sent.borrow(),
        json!({"op":"workflow","action":"rank","run":23,"rank":1})
    );
    assert!(!flow.get_detail());
    flow.invoke_act("open:0".into());
    click(&ui, &buttons(&ui, "Task list")[0]);
    workflow_snapshot(&ui, "priority-tasks");
    arrow("Move down · Read");
    assert_eq!(
        *sent.borrow(),
        json!({"op":"workflow","action":"rank","run":12,"key":"a","rank":2})
    );
    arrow("Move down · Compare");
    assert_eq!(sent.borrow()["key"], "a");
    arrow("Move up · Compare");
    assert_eq!(
        *sent.borrow(),
        json!({"op":"workflow","action":"rank","run":12,"key":"b","rank":1})
    );
    flow.invoke_act("node:a".into());
    assert!(flow.get_fields().iter().all(|f| f.key != "rank"));
    click(&ui, &buttons(&ui, "Graph")[0]);
    assert_eq!(flow.get_selected(), "a");
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_long_completion_notes() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let mut pool = molt_core::workflow::Pool::default();
    let publish = pool
        .prepare(
            json!({"action":"publish","design":{"title":"Study","goal":"Compare",
        "tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}}),
            1,
        )
        .expect("design");
    pool.apply(&publish, 1, 1).expect("published");
    let start = pool
        .prepare(json!({"action":"start","source":1}), 2)
        .expect("start");
    pool.apply(&start, 2, 2).expect("started");
    crate::actions::board::workflow::adopt(&ui, "sample", 0, pool.view(2, 0));
    flow.invoke_act("open:0".into());
    flow.invoke_act("node:a".into());
    for (key, label) in [
        ("comment", "Comment (optional)"),
        ("evidence", "Evidence (optional)"),
    ] {
        assert_eq!(of(&ui, "AppArea", label).len(), 1);
        flow.invoke_act(format!("document:{key}").into());
        let area = of(&ui, "AppArea", label).remove(0);
        assert!(area.size().height > 420.);
        click(&ui, &area);
        type_char(&ui, &format!("{key}\n").repeat(2048));
        press(&ui, slint::platform::Key::Escape);
        assert!(flow.get_document().is_empty());
    }
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    flow.invoke_act("done".into());
    for key in ["comment", "evidence"] {
        assert_eq!(
            sent.borrow()[key].as_str().map(str::len),
            Some((key.len() + 1) * 2048)
        );
    }
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_closing_comment_preserves_ten_kib_through_vote_and_archive() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    rail_settled();
    let flow = ui.global::<crate::Flow>();
    let mut pool = molt_core::workflow::Pool::default();
    let publish = pool
        .prepare(
            json!({"action":"publish","design":{"title":"Study","goal":"Compare",
        "tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}}),
            1,
        )
        .expect("design");
    pool.apply(&publish, 1, 1).expect("published");
    let start = pool.prepare(json!({"action":"start","source":1}), 2).expect("start");
    pool.apply(&start, 2, 2).expect("started");
    crate::actions::board::workflow::adopt(&ui, "sample", 0, pool.view(2, 0));
    flow.invoke_act("open:0".into());
    flow.invoke_act("node:end".into());
    for action in ["failed", "success"] {
        flow.invoke_act(action.into());
        assert_eq!(flow.get_message(), "Please enter a closing comment.");
        assert!(flow.get_flash() > 0);
    }
    workflow_snapshot(&ui, "closing-required");
    let label = "Closing comment *";
    let area = || of(&ui, "AppArea", label).remove(0);
    assert!(area().size().height > 90.);
    click(
        &ui,
        buttons(&ui, "Expand")
            .last()
            .expect("expand closing comment"),
    );
    assert!(area().size().height > 420.);
    click(&ui, &area());
    let body = "## Findings\n\n- **Überprüfung** completed.\n".repeat(256);
    assert!(body.len() >= 10240);
    type_char(&ui, &body);
    assert!(flow.get_message().is_empty());
    press(&ui, slint::platform::Key::Escape);
    assert_eq!(flow.get_selected(), "end");
    workflow_snapshot(&ui, "closing-comment");
    let sent = std::rc::Rc::new(std::cell::RefCell::new(serde_json::Value::Null));
    let out = sent.clone();
    flow.on_propose(move |v| *out.borrow_mut() = serde_json::from_str(&v).expect("proposal"));
    flow.invoke_act("failed".into());
    assert_eq!(sent.borrow()["comment"].as_str().map(str::len), Some(body.len()));
    let vote = pool.prepare(sent.borrow().clone(), 3).expect("close proposal");
    pool.apply(&vote, 3, 3).expect("closed");
    let view = pool.view(3, 0);
    assert_eq!(view["runs"][0]["closure"]["comment"], body);
    crate::actions::board::workflow::adopt(&ui, "sample", 0, view);
    for cmd in ["back", "archive", "open:0"] {
        flow.invoke_act(cmd.into());
    }
    click(
        &ui,
        buttons(&ui, "Expand")
            .last()
            .expect("expand closing comment"),
    );
    assert!(of(&ui, "AppArea", "Closing comment")[0].size().height > 420.);
}

#[test]
#[cfg(feature = "live-preview")]
fn discussion_jump_returns_to_the_originating_view_after_switching_channels() {
    let (ui, _shown) = board_window(&view());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![
        SurfaceTab {
            key: "quests".into(),
            gated: true,
            ..Default::default()
        },
        SurfaceTab {
            key: "chat".into(),
            ..Default::default()
        },
    ])));
    ui.set_selected_view("proposals".into());
    let weak = ui.as_weak();
    ui.on_select_view(move |surface, view| {
        let ui = weak.upgrade().expect("window");
        ui.set_selected_surface(surface);
        ui.set_selected_view(view);
    });
    rail_settled();
    ui.invoke_enter_chat("".into());
    ui.set_selected_channel("patch:7".into());
    ui.set_selected_channel_votable(true);
    rail_settled();
    let back = || buttons(&ui, "‹ Back to list");
    assert_eq!(back().len(), 1);
    ui.set_selected_channel("group".into());
    ui.set_selected_channel_votable(false);
    click(&ui, &back()[0]);
    assert_eq!(ui.get_selected_surface(), "quests");
    assert_eq!(ui.get_selected_view(), "proposals");
    rail_settled();
    ui.invoke_select_view("chat".into(), "today".into());
    rail_settled();
    assert!(back().is_empty());
}

#[test]
#[cfg(feature = "live-preview")]
fn workflow_wiki_links_open_current_page_and_return_to_task() {
    super::signs::software();
    let (ui, _shown) = board_on_backend(&view());
    let _wiki = crate::wiki_bridge::wire_wiki(&ui);
    let wiki = ui.global::<crate::WikiState>();
    wiki.set_base_docs(ModelRc::new(VecModel::from(vec![crate::WikiBase {
        path: "notes/b.md".into(),
        content: "# B".into(),
        loaded: true,
    }])));
    wiki.set_base_rev(1);
    wiki.invoke_base_arrived();
    let weak = ui.as_weak();
    ui.on_select_view(move |surface, view| {
        let ui = weak.upgrade().expect("window");
        ui.set_selected_surface(surface);
        ui.set_selected_view(view);
    });
    let flow = ui.global::<crate::Flow>();
    rail_settled();
    let body = "See [Guide](notes/b.md) and [[b|Checklist]]. Keep `[[Code]]` literal.";
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[{"id":1,"rank":1,"title":"Review","tasks":[
        {"key":"a","after":["start"],"title":"Read","status":"in_progress","description":body}],"end":["a"]}],"templates":[]}),
    );
    flow.invoke_act("open:0".into());
    flow.invoke_act("node:a".into());
    assert_eq!(
        flow.get_fields()
            .iter()
            .find(|f| f.key == "description")
            .expect("description")
            .blocks
            .row_count(),
        1
    );
    let resolve = |count: usize| molt_core::Reply::WikiResolve {
        name: "unresolved".into(),
        exact: None,
        index_rev: 1,
        wiki_rev: 1,
        candidates: (0..count)
            .map(|i| molt_core::WikiCandidate {
                path: format!("{i}/b.md"),
                via: "basename".into(),
            })
            .collect(),
    };
    for (count, message) in [(0, "Wiki page not found."), (2, "Ambiguous wiki link.")] {
        crate::wiki_bridge::workflow_link_result(&ui, Some(&resolve(count)));
        assert_eq!(ui.get_toast_text(), message);
        assert_eq!(ui.get_selected_surface(), "quests");
    }
    workflow_snapshot(&ui, "wiki-task");
    for name in ["Guide", "Checklist"] {
        if name == "Checklist" {
            flow.invoke_act("document:description".into());
        }
        rail_settled();
        let link = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, name)
            .find(|e| e.size().width > 0.)
            .expect("wiki link");
        click(&ui, &link);
        assert_eq!(wiki.get_doc_path(), "notes/b.md");
        assert_eq!(ui.get_selected_surface(), "memory");
        rail_settled();
        press(&ui, slint::platform::Key::Escape);
        assert_eq!(ui.get_selected_surface(), "quests");
        assert_eq!(flow.get_selected(), "a");
        assert!(flow.get_fields().iter().any(|f| f.value == body));
    }

    assert_eq!(flow.get_document(), "description");
    flow.invoke_act("document".into());
    let closed = json!({"id":1,"rank":1,"title":"Review","goal":body,"closure":{"comment":body},
        "tasks":[{"key":"a","after":["start"],"title":"Read","status":"done","description":body,"criteria":body,
        "completion":{"comment":body,"evidence":body}}],"end":["a"]});
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[closed],"templates":[]}),
    );
    for (node, count) in [("a", 4), ("start", 2)] {
        flow.invoke_act(format!("node:{node}").into());
        assert_eq!(
            flow.get_fields()
                .iter()
                .filter(|f| f.blocks.row_count() > 0 && !f.active)
                .count(),
            count
        );
    }
}

#[test]
fn workflow_drafts_reload_on_reopening_the_same_workspace() {
    let (ui, _shown) = board_window(&view());
    let flow = ui.global::<crate::Flow>();
    let sv = molt_core::SessionView {
        active_workspace: "sample".into(),
        ..Default::default()
    };
    let chat = Default::default();
    let open = |name| {
        crate::mirror::apply_session(&ui, &sv, false, &chat);
        crate::actions::board::workflow::adopt(&ui, "sample", 0, json!({"runs":[],"templates":[]}));
        crate::actions::board::land_draft(
            &ui,
            "sample",
            &json!({"workflow_drafts":[{"draft":1,"design":{"title":name}}]}).to_string(),
        );
        flow.invoke_act("templates".into());
        assert_eq!(flow.get_rows().row_count(), 1, "All includes local drafts");
        assert_eq!(flow.get_tabs().row_data(1).unwrap().label, "Templates  1");
        assert!(flow.get_rows().row_data(0).unwrap().draft);
        flow.invoke_act("filter:1".into());
        assert_eq!(
            flow.get_rows().row_data(0).expect("draft").title.as_str(),
            name
        );
    };
    open("First");
    crate::mirror::apply_session(&ui, &Default::default(), false, &chat);
    open("Second");
    crate::actions::board::workflow::adopt(
        &ui,
        "sample",
        0,
        json!({"runs":[],"templates":[{"id":1,"design":{"title":"Published"}}]}),
    );
    assert_eq!(flow.get_rows().row_count(), 1, "Local drafts excludes the pool");
    flow.invoke_act("filter:0".into());
    assert_eq!(flow.get_rows().row_count(), 2);
    assert_eq!(flow.get_tabs().row_data(1).unwrap().label, "Templates  2");
    flow.set_query("second".into());
    flow.invoke_act("search".into());
    assert_eq!(flow.get_rows().row_count(), 1);
    assert!(flow.get_rows().row_data(0).unwrap().draft);
}

#[test]
#[cfg(feature = "live-preview")]
fn discussion_escape_opens_the_single_existing_wiki_page_from_chat() {
    let (ui, _shown) = board_window(&view());
    let _wiki = crate::wiki_bridge::wire_wiki(&ui);
    let wiki = ui.global::<crate::WikiState>();
    wiki.set_base_docs(ModelRc::new(VecModel::from(vec![crate::WikiBase {
        path: "notes/b.md".into(),
        content: "# B".into(),
        loaded: true,
    }])));
    wiki.set_base_rev(1);
    wiki.invoke_base_arrived();
    crate::actions::chat::wire_discussion_source(&ui);
    let weak = ui.as_weak();
    ui.on_select_view(move |surface, view| {
        let ui = weak.upgrade().expect("window");
        ui.set_selected_surface(surface);
        ui.set_selected_view(view);
    });
    ui.set_selected_surface("chat".into());
    ui.set_selected_view("today".into());
    ui.set_selected_channel("patch:7".into());
    ui.set_selected_channel_votable(true);
    ui.set_selected_decision(crate::ProposalRow {
        id:7,patch_op:true,
        proposed:"diff --git a/notes/b.md b/notes/b.md\n--- a/notes/b.md\n+++ b/notes/b.md\n@@ -1 +1 @@\n-# B\n+# C\n".into(),
        ..Default::default()
    });
    rail_settled();
    press(&ui, slint::platform::Key::Escape);
    assert_eq!(wiki.get_doc_path(), "notes/b.md");
    assert_eq!(ui.get_selected_surface(), "memory");
    assert_eq!(ui.get_selected_view(), "brain");
}
