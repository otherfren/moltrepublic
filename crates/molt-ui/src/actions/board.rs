// SPDX-License-Identifier: GPL-3.0-or-later
//! The board pane's wiring (`docs/06_robo_scrum.md` §4.7): the UI-local
//! state (selection, folds) lives here on the UI thread; every push and
//! every click re-renders the `Board` global from it.

use std::cell::RefCell;

use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::BoardView;
use molt_core::{Command, MoltError, Reply, Surface};
use serde_json::Value;
use slint::{ComponentHandle, SharedString};

use crate::board::{parse_view, BoardUi};
use crate::i18n::Lexicon;
use crate::models::sync_rows;
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, Board, Strings};

thread_local! {
    static STATE: RefCell<BoardUi> = RefCell::new(BoardUi::default());
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut BoardUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// The mirror's entry.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    show(ui, &b.workspace, b.lang, b.board.clone());
}

/// Adopt `view` for `workspace` (`None`: no board surface) and render; a
/// workspace entered asks for its stored draft.
pub(crate) fn show(ui: &AppWindow, workspace: &str, lang: i32, view: Option<BoardView>) {
    let entered = with(|st| {
        let entered = st.workspace != workspace && !workspace.is_empty();
        st.adopt(workspace, view.unwrap_or_else(|| parse_view(None)));
        st.lang = lang;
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
        st.resolve();
        let due = st.preview_due().is_some();
        sync_rows(&g.get_nav(), st.nav(&l), |m| g.set_nav(m));
        let h = st.head(&l);
        g.set_present(h.is_some());
        let (h, mark) = h.unwrap_or_default();
        g.set_selected(st.selected.as_str().into());
        g.set_title(h.title.into());
        g.set_state(h.state);
        g.set_waits(h.waits.into());
        g.set_done(h.done);
        g.set_total(h.total);
        g.set_numbers(h.numbers.into());
        g.set_empty(h.empty);
        g.set_mark(mark);
        sync_rows(&g.get_rows(), st.rows(&l), |m| g.set_rows(m));
        g.set_editing(st.editing || !st.draft.is_empty());
        g.set_drafting(!st.draft.is_empty());
        g.set_counts(st.summary().into());
        g.set_void(st.void_line(&l).into());
        let (ids, labels) = st.targets(&l);
        let shared = |v: Vec<String>| v.into_iter().map(SharedString::from).collect::<Vec<_>>();
        sync_rows(&g.get_target_ids(), shared(ids), |m| g.set_target_ids(m));
        sync_rows(&g.get_target_labels(), shared(labels), |m| g.set_target_labels(m));
        due
    });
    if due {
        g.invoke_preview_wanted();
    }
}

/// A draft change: store it, then render.
fn changed(ui: &AppWindow) {
    let stored = with(|st| st.draft_json());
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

/// Wire the `Board` global's UI-local callbacks.
pub(crate) fn wire(ui: &AppWindow) {
    let g = ui.global::<Board>();
    let weak = ui.as_weak();
    g.on_select(move |id| then_render(&weak, |st| st.selected = id.to_string()));
    let weak = ui.as_weak();
    g.on_toggle(move |key| then_render(&weak, |st| st.toggle(&key)));
    let weak = ui.as_weak();
    g.on_edit(move || then_render(&weak, |st| st.editing = true));
    let weak = ui.as_weak();
    g.on_stage_new(move |kind, target, title| {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        then_store(&weak, |st| match kind.as_str() {
            "board" => {
                st.stage_board(&title);
            }
            "story" => {
                st.stage_story(&target, &title);
            }
            _ => {
                st.stage_task(&target, &title);
            }
        });
    });
    let weak = ui.as_weak();
    g.on_stage_state(move |state| then_store(&weak, |st| {
        let board = st.selected.clone();
        st.stage_state(&board, state);
    }));
    let weak = ui.as_weak();
    g.on_row_act(move |key, act| then_store(&weak, |st| match act.as_str() {
        "remove" => st.stage_remove(&key),
        verdict => st.stage_close(&key, verdict),
    }));
    let weak = ui.as_weak();
    g.on_move_story(move |story, board| then_store(&weak, |st| st.stage_move(&story, &board)));
    let weak = ui.as_weak();
    g.on_undo(move || then_store(&weak, |st| {
        st.undo();
    }));
    let weak = ui.as_weak();
    g.on_discard(move || then_store(&weak, BoardUi::discard));
}

/// The engine's dry run of `payload`: the boards after it and its advisories.
pub(crate) async fn preview(w: &molt_engine::WalletHandle, payload: Value) -> Result<(BoardView, Vec<String>), MoltError> {
    match w.execute(Command::BoardPreview { payload }).await? {
        Reply::BoardPreview { view, advisories } => Ok((view, advisories)),
        other => Err(MoltError::BadPayload(format!("unexpected reply: {other:?}"))),
    }
}

/// Take the dry run of the draft at `gen`; a refused shape reads as void.
pub(crate) fn land_preview(ui: &AppWindow, gen: u64, outcome: Result<(BoardView, Vec<String>), MoltError>) {
    with(|st| match outcome {
        Ok((view, advisories)) => st.adopt_preview(gen, view, advisories),
        Err(e) => {
            let view = st.view.clone();
            st.adopt_preview(gen, view, vec![format!("{WOULD_VOID_PREFIX}{e}")]);
        }
    });
    render(ui);
}

/// The stored draft ("" = none).
pub(crate) async fn load_draft(w: &molt_engine::WalletHandle) -> String {
    match w.execute(Command::BoardDraftLoad).await {
        Ok(Reply::BoardDraft { draft }) => draft,
        _ => String::new(),
    }
}

/// Restore the stored draft of `workspace`.
pub(crate) fn land_draft(ui: &AppWindow, workspace: &str, stored: &str) {
    if with(|st| st.load_draft(workspace, stored)) {
        render(ui);
    }
}

/// Propose the draft at `gen` as one package.
pub(crate) async fn propose(w: &molt_engine::WalletHandle, payload: Value) -> Result<Reply, MoltError> {
    w.execute(Command::Propose { surface: Surface::Quests, payload }).await
}

/// A proposed draft leaves the view; a refusal is told and the draft stays.
pub(crate) fn land_proposed(ui: &AppWindow, gen: u64, outcome: Result<Reply, MoltError>) {
    match outcome {
        Ok(_) => {
            if with(|st| st.gen == gen) {
                with(BoardUi::discard);
                changed(ui);
            }
            ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed());
        }
        Err(e) => ui.invoke_show_toast_error(crate::i18n::error_toast(ui, &e)),
    }
}

/// Wire the draft's engine half: dry run, store, restore, propose.
pub(crate) fn wire_draft(ui: &AppWindow, ctx: &crate::app::Ctx) {
    let g = ui.global::<Board>();
    let cx = ctx.clone();
    g.on_preview_wanted(move || {
        let Some((gen, payload)) = with(|st| st.package().map(|p| (st.gen, p))) else { return };
        let (w, weak) = (cx.wallet.clone(), cx.weak.clone());
        cx.rt.spawn(async move {
            let outcome = preview(&w, payload).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    land_preview(&ui, gen, outcome);
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_draft_save(move |draft| cx.issue(Command::BoardDraftSave { draft: draft.to_string() }));
    let cx = ctx.clone();
    g.on_draft_load(move || {
        let workspace = with(|st| st.workspace.clone());
        let (w, weak) = (cx.wallet.clone(), cx.weak.clone());
        cx.rt.spawn(async move {
            let stored = load_draft(&w).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    land_draft(&ui, &workspace, &stored);
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_propose(move || {
        let Some((gen, payload)) = with(|st| st.package().map(|p| (st.gen, p))) else { return };
        let (w, weak) = (cx.wallet.clone(), cx.weak.clone());
        cx.rt.spawn(async move {
            let outcome = propose(&w, payload).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    land_proposed(&ui, gen, outcome);
                }
            });
        });
    });
}

/// Ask the engine for `story`'s chat channel: its select key and title.
pub(crate) async fn story_chat(w: &molt_engine::WalletHandle, story: String) -> Result<(String, String), molt_core::MoltError> {
    match w.execute(molt_core::Command::BoardStoryChat { story }).await? {
        molt_core::Reply::StoryChat { channel } => Ok((crate::channels::channel_key(&channel.channel), channel.title)),
        other => Err(molt_core::MoltError::BadPayload(format!("unexpected reply: {other:?}"))),
    }
}

/// The chat surface on the story's channel, or the fault as a toast.
pub(crate) fn land_story_chat(ui: &AppWindow, outcome: Result<(String, String), molt_core::MoltError>) {
    match outcome {
        Ok((key, title)) => {
            ui.invoke_select_view("chat".into(), "today".into());
            ui.invoke_select_channel(key.into());
            ui.set_selected_channel_label(title.into());
        }
        Err(e) => ui.invoke_show_toast_error(crate::i18n::error_toast(ui, &e)),
    }
}

/// Wire the story chat entry (the engine round trip needs the context).
pub(crate) fn wire_story_chat(ui: &AppWindow, ctx: &crate::app::Ctx) {
    let cx = ctx.clone();
    ui.global::<Board>().on_story_chat(move |story| {
        let (w, weak, story) = (cx.wallet.clone(), cx.weak.clone(), story.to_string());
        cx.rt.spawn(async move {
            let outcome = story_chat(&w, story).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    land_story_chat(&ui, outcome);
                }
            });
        });
    });
}
