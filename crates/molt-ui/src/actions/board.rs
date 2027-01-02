// SPDX-License-Identifier: GPL-3.0-or-later
//! The board pane's wiring (`docs_archive/robo_scrum/board_graph.md` §6): the UI-local
//! state (selection, the draft, connect mode) lives here on the UI thread;
//! every push and every click re-renders the `Board` global from it.

use std::cell::RefCell;

use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::{BoardView, Show};
use molt_core::{Command, MoltError, Reply, Surface};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::board::{parse_view, BoardUi, Form, Preview, TakeOver};
use crate::i18n::Lexicon;
use crate::models::{models_eq, patch_nested, sync_model, sync_rows};
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, Board, BoardPick, GraphDrag, Strings, Theme};

pub(crate) mod workflow;

fn show_index(s: Show) -> i32 {
    match s {
        Show::Everything => 0,
        Show::Mine => 1,
        Show::Problem => 2,
        Show::Human => 3,
    }
}

fn show_of(i: i32) -> Show {
    match i {
        1 => Show::Mine,
        2 => Show::Problem,
        3 => Show::Human,
        _ => Show::Everything,
    }
}

thread_local! {
    static STATE: RefCell<BoardUi> = RefCell::new(BoardUi::default());
    /// The dry run a render asked for: gen, rev, package.
    static WANTED: RefCell<Option<(u64, u64, Value)>> = const { RefCell::new(None) };
    static SAVER: RefCell<Option<Saver>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct Saver {
    wallet: crate::node::Node,
    rt: tokio::runtime::Handle,
}

impl Saver {
    /// Enter the same FIFO as MCP before returning to the UI. The first
    /// poll either enqueues the edit or reserves its place in Tokio's
    /// FIFO admission lock. The runtime handles backpressure and the reply.
    fn save(&self, workspace: String, draft: String) -> tokio::sync::oneshot::Receiver<()> {
        use std::future::Future;
        struct Initial;
        impl std::task::Wake for Initial {
            fn wake(self: std::sync::Arc<Self>) {}
        }
        let wallet = self.wallet.at(&workspace);
        let mut job = Box::pin(async move {
            if let Err(e) = wallet
                .execute(Command::BoardDraftSave { draft, workspace })
                .await
            {
                tracing::warn!(board_draft = "unsaved", error = %e);
            }
        });
        let (done, reply) = tokio::sync::oneshot::channel();
        let wake = std::task::Waker::from(std::sync::Arc::new(Initial));
        if job
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&wake))
            .is_pending()
        {
            self.rt.spawn(async move {
                job.await;
                let _ = done.send(());
            });
        } else {
            let _ = done.send(());
        }
        reply
    }
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut BoardUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// The mirror's entry.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    workflow::adopt(ui, &b.workspace, b.lang, b.workflow.clone());
    let votes = crate::surfaces::board_votes(b);
    adopt_and_render(ui, &b.workspace, b.lang, b.board.clone(), |st| {
        st.me.clone_from(&b.member);
        st.adopt_pending(b.board_pending.clone());
        st.votes = votes;
    });
}

/// Adopt `view` for `workspace` (`None`: no board surface) and render; a
/// workspace entered asks for its stored draft.
#[cfg(test)]
pub(crate) fn show(ui: &AppWindow, workspace: &str, lang: i32, view: Option<BoardView>) {
    adopt_and_render(ui, workspace, lang, view, |_| {});
}

/// One push: adopt, then `more`, then ONE render.
fn adopt_and_render(ui: &AppWindow, workspace: &str, lang: i32, view: Option<BoardView>, more: impl FnOnce(&mut BoardUi)) {
    let entered = with(|st| {
        let entered = st.workspace != workspace && !workspace.is_empty();
        st.adopt(workspace, view.unwrap_or_else(|| parse_view(None)));
        st.lang = lang;
        more(st);
        entered
    });
    render(ui);
    if entered {
        ui.global::<Board>().invoke_draft_load();
    }
}

/// Re-render the `Board` global from the state; a draft the engine has
/// not dry-run yet asks for it.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Board>();
    let due = with(|st| {
        let l = Lexicon::of(st.lang);
        st.scale = ui.global::<Theme>().get_ui_scale();
        let f = st.frame();
        st.resolve(&f);
        // connect mode ends with its source's board, its offer, or the draft view
        if st.connect.as_ref().is_some_and(|c| st.viewing.is_some() || !f.shown.tasks.iter().any(|t| &t.id == c && t.board == st.selected) || !crate::board::BoardUi::offered(&f, c, "set")) {
            st.connect = None;
        }
        let due = st.preview_due();
        sync_rows(&g.get_nav(), st.nav_in(&f, &l), |m| g.set_nav(m));
        let h = st.head_in(&f, &l);
        g.set_present(h.is_some());
        g.set_none(f.shown.boards.is_empty());
        let h = h.unwrap_or_default();
        g.set_selected(st.selected.as_str().into());
        g.set_title(h.title.into());
        g.set_state(h.state);
        g.set_waits(h.waits.into());
        g.set_done(h.done);
        g.set_total(h.total);
        g.set_numbers(h.numbers.into());
        g.set_empty(h.empty);
        g.set_mark(h.mark);
        sync_rows(&g.get_steps(), h.steps, |m| g.set_steps(m));
        g.set_can_edit(h.can_edit);
        g.set_can_remove(h.can_remove);
        g.set_can_task(h.can_task);
        g.set_problem(h.problem);
        let graph = st.graph_in(&f, &l);
        sync_model(&g.get_cards(), graph.cards.clone(), card_eq, |m| g.set_cards(m));
        let selected = g.get_focused_task();
        // The list can omit filtered tasks. The graph needs their positions.
        let mut order = Vec::new();
        let mut focus = None;
        for &i in &graph.priority {
            let Some(card) = usize::try_from(i).ok().and_then(|n| graph.cards.get(n)) else { continue };
            if !card.dim {
                order.push(i);
                if focus.is_none() || card.id == selected {
                    focus = Some(card.id.clone());
                }
            }
        }
        g.set_focused_task(focus.unwrap_or_default());
        sync_rows(&g.get_priority_order(), order, |m| g.set_priority_order(m));
        focus_details(&g, st, &f);
        let cur = g.get_joins();
        let joins: Vec<crate::BoardJoin> = graph
            .joins
            .iter()
            .enumerate()
            .map(|(i, j)| {
                let was = cur.row_data(i);
                crate::BoardJoin { lines: patch_nested(was.as_ref().map(|w| &w.lines), j.lines.iter().collect(), PartialEq::eq), ..j.clone() }
            })
            .collect();
        if cur.row_count() != joins.len() || cur.iter().zip(&joins).any(|(a, b)| !join_eq(&a, b)) {
            g.set_hot_join(-1);
        }
        sync_model(&cur, joins, join_eq, |m| g.set_joins(m));
        sync_rows(&g.get_chips(), graph.chips.clone(), |m| g.set_chips(m));
        sync_rows(&g.get_edges(), graph.edges.clone(), |m| g.set_edges(m));
        sync_rows(&g.get_halos(), graph.halos.clone(), |m| g.set_halos(m));
        let held = g.get_hot_card();
        if !held.is_empty() && !graph.cards.iter().any(|c| c.id == held && c.via == g.get_hot_via()) {
            g.set_hot_card("".into());
            g.set_hot_via(-1);
        }
        let drag = ui.global::<GraphDrag>();
        if drag.get_live() && !graph.cards.iter().any(|c| c.id == drag.get_key()) {
            drag.set_live(false);
            drag.set_key("".into());
        }
        g.set_canvas_w(graph.width);
        g.set_canvas_h(graph.height);
        st.graph = Some(graph);
        g.set_filter(show_index(st.show));
        g.set_filter_shown(st.filter_shown(&f));
        g.set_connecting(st.connect.is_some());
        let manage = st.manage_rows(&f, &l);
        st.managing &= !manage.is_empty();
        g.set_can_manage(!manage.is_empty());
        g.set_managing(st.managing);
        sync_rows(&g.get_manage_rows(), manage, |m| g.set_manage_rows(m));
        let viewing = st.viewing.unwrap_or(0);
        g.set_viewing(i32::try_from(viewing).unwrap_or(0));
        g.set_view_title(l.bd_proposal.replace("{id}", &viewing.to_string()).into());
        // the wire takes any one line: only a proposal number is shown
        let replaces = match st.viewing {
            Some(id) => st
                .pending
                .get(&id)
                .and_then(|p| p.get("replaces"))
                .and_then(Value::as_str)
                .and_then(|r| r.parse::<u64>().ok()),
            None => st.replaces,
        };
        let (my_vote, blocked) = st.viewing.and_then(|id| st.votes.get(&id).cloned()).unwrap_or_default();
        g.set_view_my_vote(my_vote);
        g.set_view_blocked(blocked.into());
        g.set_replaces(replaces.map(|r| l.bd_replaces.replace("{id}", &r.to_string())).unwrap_or_default().into());
        g.set_editing(st.viewing.is_none() && (st.editing || !st.draft.is_empty()));
        g.set_drafting(!st.draft.is_empty());
        g.set_proposing(st.sending.is_some());
        g.set_counts(st.summary().into());
        g.set_void(st.void_line(&l).into());
        due
    });
    if let Some(want) = due {
        WANTED.with_borrow_mut(|w| *w = Some(want));
        g.invoke_preview_wanted();
    }
}

/// ModelRc compares pointers. Identical seat marks need no redraw.
pub(crate) fn card_eq(a: &crate::BoardCard, b: &crate::BoardCard) -> bool {
    models_eq(&a.marks, &b.marks) && crate::BoardCard { marks: a.marks.clone(), ..b.clone() } == *a
}

/// Joins compare their lines by content.
fn join_eq(a: &crate::BoardJoin, b: &crate::BoardJoin) -> bool {
    models_eq(&a.lines, &b.lines) && crate::BoardJoin { lines: a.lines.clone(), ..b.clone() } == *a
}

/// A draft change: store it, then render.
fn changed(ui: &AppWindow) {
    let stored = with(|st| {
        st.draft_known = true;
        st.draft_json()
    });
    ui.global::<Board>().invoke_draft_save(stored.into());
    render(ui);
}

/// Run `f` on the state, then render.
fn then_render(weak: &slint::Weak<AppWindow>, f: impl FnOnce(&mut BoardUi)) {
    with(f);
    if let Some(ui) = weak.upgrade() {
        render(&ui);
    }
}

/// Run `f` on the draft, then store and render.
fn then_store(weak: &slint::Weak<AppWindow>, f: impl FnOnce(&mut BoardUi)) {
    with(f);
    if let Some(ui) = weak.upgrade() {
        changed(&ui);
    }
}

/// The pills and the select's entries from the picks as they stand.
fn sync_picks(ui: &AppWindow) {
    let g = ui.global::<Board>();
    let picks = g.get_ed_waits();
    let chosen: Vec<BoardPick> = picks.iter().filter(|p| p.on).collect();
    let prompt = ui.global::<Strings>().get_bd_wait_add();
    let adds: Vec<slint::SharedString> = std::iter::once(prompt).chain(picks.iter().filter(|p| !p.on).map(|p| p.label)).collect();
    g.set_ed_chosen(ModelRc::new(VecModel::from(chosen)));
    g.set_ed_add_labels(ModelRc::new(VecModel::from(adds)));
}

/// Fill the editor from `f` and open it.
fn open_form(ui: &AppWindow, f: Form, new: bool) {
    let g = ui.global::<Board>();
    g.set_ed_new(new);
    g.set_ed_title(f.title.as_str().into());
    g.set_ed_a(f.a.as_str().into());
    g.set_ed_b(f.b.as_str().into());
    g.set_ed_c(f.c.as_str().into());
    g.set_ed_d(f.d.as_str().into());
    g.set_ed_human(f.human);
    g.set_ed_more(f.more() || f.readonly);
    g.set_ed_readonly(f.readonly);
    let picks: Vec<BoardPick> =
        f.waits.iter().map(|(id, label, on)| BoardPick { id: id.as_str().into(), label: label.as_str().into(), on: *on }).collect();
    g.set_ed_waits(ModelRc::new(VecModel::from(picks)));
    sync_picks(ui);
    g.set_ed_ok(f.ok());
    g.set_ed_title_missing(false);
    g.set_ed_at_missing(false);
    g.set_ed_kind(f.kind.as_str().into());
    with(|st| st.form = Some(f));
}

/// The editor's fields over the form it was opened with.
fn read_form(ui: &AppWindow) -> Option<Form> {
    let g = ui.global::<Board>();
    let base = with(|st| st.form.clone())?;
    Some(Form {
        title: g.get_ed_title().to_string(),
        a: g.get_ed_a().to_string(),
        b: g.get_ed_b().to_string(),
        c: g.get_ed_c().to_string(),
        d: g.get_ed_d().to_string(),
        human: g.get_ed_human(),
        waits: g.get_ed_waits().iter().map(|p| (p.id.to_string(), p.label.to_string(), p.on)).collect(),
        ..base
    })
}

/// Re-evaluate the same permissions as the graph's menu on every push.
fn focus_details(g: &Board<'_>, st: &BoardUi, f: &crate::board::Frame) {
    use molt_core::board_view::TaskKindView;
    let key = g.get_focused_task();
    let task = f.shown.tasks.iter().find(|t| t.id == key.as_str());
    let (details, criteria, scope, preconditions) = match task.map(|t| &t.kind) {
        Some(TaskKindView::Work { details, acceptance, out_of_scope, preconditions, .. }) =>
            (details.as_str(), acceptance.as_str(), out_of_scope.as_str(), preconditions.as_str()),
        _ => ("", "", "", ""),
    };
    g.set_task_details(details.into());
    g.set_task_criteria(criteria.into());
    g.set_task_scope(scope.into());
    g.set_task_preconditions(preconditions.into());
    let dependencies = task.into_iter().flat_map(|t| &t.waits_for)
        .filter_map(|id| f.shown.tasks.iter().find(|t| &t.id == id))
        .map(|t| t.title.as_str()).collect::<Vec<_>>().join(" · ");
    g.set_task_dependencies(dependencies.into());
    let menu = st.menu_in(f, &key);
    g.set_task_can_close(st.fresh() && menu.done);
    g.set_task_can_edit(st.fresh() && menu.edit);
    g.set_task_markable(menu.markable);
    g.set_task_my_mark(menu.my_mark);
    g.set_task_has_chat(menu.chat);
}

/// Fill the card menu for task `id`.
fn open_menu(ui: &AppWindow, id: &str) {
    let m = with(|st| st.menu_in(&st.frame(), id));
    let g = ui.global::<Board>();
    g.set_menu_id(id.into());
    g.set_menu_markable(m.markable);
    g.set_menu_my_mark(m.my_mark);
    g.set_menu_edit(m.edit);
    g.set_menu_done(m.done);
    g.set_menu_discard(m.discard);
    g.set_menu_remove(m.remove);
    g.set_menu_chat(m.chat);
    g.set_menu_moves(ModelRc::new(VecModel::from(m.moves)));
}

/// A card click: in connect mode it adds or lifts the dependency, else it
/// opens the editor where the draft offers it.
fn card_clicked(ui: &AppWindow, id: &str) {
    if with(|st| st.connect.is_some()) {
        if with(|st| st.connect_click(id)) {
            changed(ui);
        }
        return;
    }
    let editable = with(|st| crate::board::BoardUi::offered(&st.frame(), id, "set"));
    if editable {
        if let Some(f) = with(|st| st.form_edit(id)) {
            open_form(ui, f, false);
        }
    }
}

/// Wire the `Board` global's UI-local callbacks.
pub(crate) fn wire(ui: &AppWindow) {
    workflow::wire(ui);
    let g = ui.global::<Board>();
    let weak = ui.as_weak();
    g.on_focus_task(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<Board>();
        g.set_focused_task(id);
        with(|st| focus_details(&g, st, &st.frame()));
    });
    let weak = ui.as_weak();
    g.on_select(move |id| {
        if let Some(ui) = weak.upgrade() {
            let g = ui.global::<Board>();
            g.set_hot_join(-1);
            g.set_hot_card("".into());
            g.set_hot_via(-1);
        }
        then_render(&weak, |st| {
            st.selected = id.to_string();
            st.connect = None;
        });
    });
    let weak = ui.as_weak();
    g.on_toggle(move |key| then_render(&weak, |st| st.toggle(&key)));
    let weak = ui.as_weak();
    g.on_edit(move || then_render(&weak, |st| st.editing = true));
    let weak = ui.as_weak();
    g.on_open_new(move |kind, target| {
        let Some(ui) = weak.upgrade() else { return };
        let f = with(|st| {
            st.connect = None;
            st.form_new(&kind, &target)
        });
        open_form(&ui, f, true);
    });
    let weak = ui.as_weak();
    g.on_open_edit(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(f) = with(|st| st.form_edit(&id)) {
            open_form(&ui, f, false);
        }
    });
    let weak = ui.as_weak();
    g.on_form_edited(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(f) = read_form(&ui) else { return };
        let g = ui.global::<Board>();
        g.set_ed_ok(f.ok());
        g.set_ed_title_missing(f.title_missing());
        g.set_ed_at_missing(f.at_missing());
    });
    let weak = ui.as_weak();
    g.on_add_wait(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let picks = ui.global::<Board>().get_ed_waits();
        let Some(nth) = usize::try_from(i).ok().and_then(|i| i.checked_sub(1)) else { return };
        let Some(row) = (0..picks.row_count()).filter(|r| picks.row_data(*r).is_some_and(|p| !p.on)).nth(nth) else { return };
        if let Some(mut p) = picks.row_data(row) {
            p.on = true;
            picks.set_row_data(row, p);
        }
        sync_picks(&ui);
    });
    let weak = ui.as_weak();
    g.on_drop_wait(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let picks = ui.global::<Board>().get_ed_waits();
        for row in 0..picks.row_count() {
            if let Some(mut p) = picks.row_data(row).filter(|p| p.id == id && p.on) {
                p.on = false;
                picks.set_row_data(row, p);
            }
        }
        sync_picks(&ui);
    });
    g.on_now_utc(|| crate::board::now_utc().into());
    let weak = ui.as_weak();
    g.on_save_edit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(f) = read_form(&ui) else { return };
        let staged = with(|st| {
            st.form = None;
            st.stage_form(&f)
        });
        if staged {
            changed(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_stage_state(move |state| then_store(&weak, |st| {
        let board = st.selected.clone();
        st.stage_state(&board, state);
    }));
    let weak = ui.as_weak();
    g.on_act(move |key, act| then_store(&weak, |st| {
        st.menu_act(&key, &act);
    }));
    let weak = ui.as_weak();
    g.on_move_task(move |task, board| then_store(&weak, |st| {
        st.menu_move(&task, &board);
    }));
    let weak = ui.as_weak();
    g.on_connect(move |task| then_render(&weak, |st| st.connect = Some(task.to_string())));
    let weak = ui.as_weak();
    g.on_connect_end(move || then_render(&weak, |st| st.connect = None));
    let weak = ui.as_weak();
    g.on_card_clicked(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        card_clicked(&ui, &id);
    });
    let weak = ui.as_weak();
    g.on_card_opened(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let f = with(|st| {
            st.connect = None;
            st.form_open(&id)
        });
        match f {
            Some(f) => open_form(&ui, f, false),
            None => ui.global::<Board>().set_guard_on(false),
        }
    });
    let weak = ui.as_weak();
    g.on_open_join(move |k| {
        let Some(ui) = weak.upgrade() else { return };
        let rows = with(|st| st.join_rows(usize::try_from(k).unwrap_or(usize::MAX), &Lexicon::of(st.lang)));
        if rows.is_empty() {
            ui.global::<Board>().set_guard_on(false);
            return;
        }
        let g = ui.global::<Board>();
        g.set_join_rows(ModelRc::new(VecModel::from(rows)));
        g.set_join_open(true);
    });
    let weak = ui.as_weak();
    g.on_open_menu(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        open_menu(&ui, &id);
    });
    let weak = ui.as_weak();
    g.on_dropped(move |id, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        if with(|st| st.drop_at(&id, x, y)) {
            changed(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_undo(move || then_store(&weak, |st| {
        st.undo();
    }));
    let weak = ui.as_weak();
    g.on_discard(move || then_store(&weak, |st| {
        st.connect = None;
        st.discard();
    }));
    let weak = ui.as_weak();
    g.on_show_proposal(move |id| then_render(&weak, |st| st.show_proposal(u64::try_from(id).unwrap_or(0))));
    let weak = ui.as_weak();
    g.on_close_proposal(move || then_render(&weak, BoardUi::close_proposal));
    let weak = ui.as_weak();
    g.on_take_over(move |replace| {
        let Some(ui) = weak.upgrade() else { return };
        match with(|st| st.take_over(replace)) {
            TakeOver::Done => changed(&ui),
            TakeOver::AskFirst => ui.global::<Board>().set_take_over_ask(true),
            TakeOver::Gone => render(&ui),
        }
    });
    let weak = ui.as_weak();
    g.on_set_filter(move |i| then_render(&weak, |st| st.show = show_of(i)));
    let weak = ui.as_weak();
    g.on_manage(move |on| then_render(&weak, |st| st.managing = on));
    let weak = ui.as_weak();
    g.on_approve_proposal(move |id| {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_approve(id);
        }
    });
    let weak = ui.as_weak();
    g.on_decline_proposal(move |id| {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_decline(id);
        }
    });
}

/// Set this seat's mark on a task.
pub(crate) async fn mark_task(w: &molt_engine::WalletHandle, task: String, mark: &str) -> Result<Reply, MoltError> {
    let mark = molt_core::board_marks::Mark::parse(mark).ok_or_else(|| MoltError::BadPayload(format!("mark {mark}")))?;
    w.execute(Command::MarkTask { task, mark }).await
}

/// A mark set shows on the next read; a refusal is told as the engine says it.
pub(crate) fn land_mark(ui: &AppWindow, outcome: Result<Reply, MoltError>) {
    if let Err(e) = outcome {
        let said = match e {
            MoltError::Engine(m) | MoltError::BadPayload(m) => m,
            MoltError::OtherWorkspace => crate::i18n::error_toast(ui, &e).to_string(),
            other => other.to_string(),
        };
        ui.invoke_show_toast_error(said.into());
    }
}

/// Whether a switch would store the draft now.
pub(crate) fn flush_due() -> bool {
    with(|st| !st.workspace.is_empty() && st.draft_known)
}

/// Queue the staged draft's save behind every earlier one; the receiver
/// answers once it is stored. A workspace switch or a quit awaits it.
/// `None`: nothing to store, or no saver wired.
pub(crate) fn flush() -> Option<tokio::sync::oneshot::Receiver<()>> {
    if !flush_due() {
        return None;
    }
    let (workspace, draft) = with(|st| {
        (
            st.workspace.clone(),
            workflow::stored(&st.workspace).unwrap_or_else(|| st.draft_json()),
        )
    });
    SAVER.with_borrow(|s| Some(s.as_ref()?.save(workspace, draft)))
}

/// The engine's dry run of `payload`.
pub(crate) async fn preview(w: &molt_engine::WalletHandle, payload: Value) -> Result<Preview, MoltError> {
    match w.execute(Command::BoardPreview { payload }).await? {
        Reply::BoardPreview { view, advisories, refusals, offers } => Ok(Preview { view, advisories, refusals, offers }),
        other => Err(MoltError::BadPayload(format!("unexpected reply: {other:?}"))),
    }
}

/// Take the dry run of the draft at `gen` on board `rev`. A refused shape
/// reads as void; any other fault is logged and changes nothing.
pub(crate) fn land_preview(ui: &AppWindow, gen: u64, rev: u64, outcome: Result<Preview, MoltError>) {
    match outcome {
        Ok(p) => with(|st| st.adopt_preview(gen, rev, p)),
        Err(MoltError::BadPayload(why)) => with(|st| {
            let p = Preview { view: st.view.clone(), advisories: vec![format!("{WOULD_VOID_PREFIX}{why}")], ..Preview::default() };
            st.adopt_preview(gen, rev, p);
        }),
        Err(e) => {
            tracing::warn!(board_preview = "failed", error = %e);
            return;
        }
    }
    render(ui);
}

/// The stored draft and the workspace it belongs to.
pub(crate) async fn load_draft(w: &molt_engine::WalletHandle) -> (String, String) {
    match w.execute(Command::BoardDraftLoad).await {
        Ok(Reply::BoardDraft { draft, workspace }) => (draft, workspace),
        _ => (String::new(), String::new()),
    }
}

/// Restore the stored draft of `workspace`.
pub(crate) fn land_draft(ui: &AppWindow, workspace: &str, stored: &str) {
    workflow::restore(ui, workspace, stored);
    let loaded = with(|st| {
        if workflow::stored(workspace).is_some() && st.workspace == workspace {
            st.draft_known = true;
            return false;
        }
        let loaded = st.load_draft(workspace, stored);
        // a foreign-version draft is not loaded and no switch overwrites it; the first staged change does
        if st.workspace == workspace && (loaded || stored.is_empty()) {
            st.draft_known = true;
        }
        loaded
    });
    if loaded {
        render(ui);
    }
}

/// Propose a package.
pub(crate) async fn propose(w: &molt_engine::WalletHandle, payload: Value) -> Result<Reply, MoltError> {
    w.execute(Command::Propose { surface: Surface::Quests, payload }).await
}

/// A propose came back: the acts it carried leave the draft, or the
/// refusal is told and the draft stays.
pub(crate) fn land_proposed(ui: &AppWindow, outcome: Result<Reply, MoltError>) {
    with(|st| st.sent(outcome.is_ok()));
    match outcome {
        Ok(_) => {
            changed(ui);
            ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed());
        }
        Err(e) => {
            render(ui);
            ui.invoke_show_toast_error(crate::i18n::error_toast(ui, &e));
        }
    }
}

#[cfg(test)]
type Landing = (std::thread::ThreadId, Box<dyn FnOnce() + Send>);

#[cfg(test)]
static LANDINGS: std::sync::Mutex<Vec<Landing>> = std::sync::Mutex::new(Vec::new());

/// Hand `f` to the UI thread `ui` runs on. The headless test backend
/// never drains Slint's queue, so tests hold it for [`pump`].
fn post(ui: std::thread::ThreadId, f: impl FnOnce() + Send + 'static) {
    #[cfg(test)]
    {
        LANDINGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((ui, Box::new(f)));
    }
    #[cfg(not(test))]
    {
        let _ = ui;
        let _ = slint::invoke_from_event_loop(f);
    }
}

/// Take the dry run the latest render asked for.
#[cfg(test)]
pub(crate) fn wanted() -> Option<(u64, u64, Value)> {
    WANTED.with_borrow_mut(Option::take)
}

/// Run the landings posted for this thread; how many ran.
#[cfg(test)]
pub(crate) fn pump() -> usize {
    let me = std::thread::current().id();
    let mine: Vec<Landing> = {
        let mut all = LANDINGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mine, rest) = std::mem::take(&mut *all).into_iter().partition(|(t, _)| *t == me);
        *all = rest;
        mine
    };
    let n = mine.len();
    for (_, f) in mine {
        f();
    }
    n
}

/// Wire the draft's engine half: dry run, store, restore, propose.
pub(crate) fn wire_draft(ui: &AppWindow, ctx: &crate::app::Ctx) {
    workflow::wire_proposal(ui, ctx);
    let g = ui.global::<Board>();
    let cx = ctx.clone();
    g.on_preview_wanted(move || {
        let Some((gen, rev, payload)) = WANTED.with_borrow_mut(Option::take) else { return };
        let (w, weak, me) = (cx.here(), cx.reply_target(), std::thread::current().id());
        cx.rt.spawn(async move {
            let outcome = preview(&w, payload).await;
            post(me, move || {
                if let Some(ui) = weak.upgrade() {
                    land_preview(&ui, gen, rev, outcome);
                }
            });
        });
    });
    let cx = ctx.clone();
    // Hand the edit to the actor before returning to the UI event loop.
    let saver = Saver {
        wallet: cx.wallet.clone(),
        rt: cx.rt.clone(),
    };
    SAVER.with_borrow_mut(|s| *s = Some(saver.clone()));
    g.on_draft_save(move |draft| {
        let workspace = with(|st| st.workspace.clone());
        drop(saver.save(workspace, draft.to_string()));
    });
    let cx = ctx.clone();
    g.on_draft_load(move || {
        let (w, weak, me) = (cx.here(), cx.reply_target(), std::thread::current().id());
        cx.rt.spawn(async move {
            let (stored, workspace) = load_draft(&w).await;
            post(me, move || {
                if let Some(ui) = weak.upgrade() {
                    land_draft(&ui, &workspace, &stored);
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_mark_task(move |task, mark| {
        let (w, weak, me, cx2) = (cx.here(), cx.reply_target(), std::thread::current().id(), cx.clone());
        let (task, mark) = (task.to_string(), mark.to_string());
        cx.rt.spawn(async move {
            let outcome = mark_task(&w, task, &mark).await;
            let ok = outcome.is_ok();
            post(me, move || {
                if let Some(ui) = weak.upgrade() {
                    land_mark(&ui, outcome);
                }
            });
            if ok {
                cx2.refresh_surfaces();
            }
        });
    });
    let cx = ctx.clone();
    let weak = ui.as_weak();
    g.on_propose(move || {
        let Some(payload) = with(BoardUi::send) else { return };
        if let Some(ui) = weak.upgrade() {
            render(&ui);
        }
        let (w, weak, me) = (cx.here(), cx.reply_target(), std::thread::current().id());
        let of = with(|st| st.workspace.clone());
        cx.rt.spawn(async move {
            let outcome = propose(&w, payload).await;
            post(me, move || {
                // another republic's draft waits for its own answer
                if let Some(ui) = weak.upgrade().filter(|_| with(|st| st.workspace == of)) {
                    land_proposed(&ui, outcome);
                }
            });
        });
    });
}

/// Ask the engine for `task`'s chat channel: its select key and title.
pub(crate) async fn task_chat(w: &molt_engine::WalletHandle, task: String) -> Result<(String, String), molt_core::MoltError> {
    match w.execute(molt_core::Command::BoardTaskChat { task }).await? {
        molt_core::Reply::TaskChat { channel } => Ok((crate::channels::channel_key(&channel.channel), channel.title)),
        other => Err(molt_core::MoltError::BadPayload(format!("unexpected reply: {other:?}"))),
    }
}

/// The chat surface on the task's channel, or the fault as a toast.
pub(crate) fn land_task_chat(ui: &AppWindow, outcome: Result<(String, String), molt_core::MoltError>) {
    match outcome {
        Ok((key, title)) => {
            ui.invoke_enter_chat("task".into());
            ui.invoke_select_channel(key.into());
            ui.set_selected_channel_label(title.into());
        }
        Err(e) => ui.invoke_show_toast_error(crate::i18n::error_toast(ui, &e)),
    }
}

/// Wire the task chat entry (the engine round trip needs the context).
pub(crate) fn wire_task_chat(ui: &AppWindow, ctx: &crate::app::Ctx) {
    let cx = ctx.clone();
    ui.global::<Board>().on_task_chat(move |task| {
        let (w, weak, task) = (cx.here(), cx.reply_target(), task.to_string());
        let me = std::thread::current().id();
        cx.rt.spawn(async move {
            let outcome = task_chat(&w, task).await;
            post(me, move || {
                if let Some(ui) = weak.upgrade() {
                    land_task_chat(&ui, outcome);
                }
            });
        });
    });
}
