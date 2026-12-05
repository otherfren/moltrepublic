// SPDX-License-Identifier: GPL-3.0-or-later
//! The board pane's wiring (`docs/06_robo_scrum.md` §4.7): the UI-local
//! state (selection, folds) lives here on the UI thread; every push and
//! every click re-renders the `Board` global from it.

use std::cell::RefCell;

use molt_core::board_view::BoardView;
use slint::ComponentHandle;

use crate::board::{head, nav_rows, parse_view, resolve_selected, table_rows, BoardUi, FINISHED_KEY};
use crate::i18n::Lexicon;
use crate::models::sync_rows;
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, Board};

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

/// Adopt `view` for `workspace` (`None`: no board surface) and render.
pub(crate) fn show(ui: &AppWindow, workspace: &str, lang: i32, view: Option<BoardView>) {
    with(|st| {
        st.adopt(workspace, view.unwrap_or_else(|| parse_view(None)));
        st.lang = lang;
    });
    render(ui);
}

/// Re-render the `Board` global from the state.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Board>();
    with(|st| {
        let l = Lexicon::of(st.lang);
        st.selected = resolve_selected(&st.view, &st.selected);
        let nav = nav_rows(&st.view, &l, st.open.contains(FINISHED_KEY));
        sync_rows(&g.get_nav(), nav, |m| g.set_nav(m));
        let h = head(&st.view, &st.selected, &l);
        g.set_present(h.is_some());
        let h = h.unwrap_or_default();
        g.set_selected(st.selected.as_str().into());
        g.set_title(h.title.into());
        g.set_state(h.state);
        g.set_waits(h.waits.into());
        g.set_done(h.done);
        g.set_total(h.total);
        g.set_numbers(h.numbers.into());
        g.set_empty(h.empty);
        let rows = table_rows(&st.view, &st.selected, &st.open, &l);
        sync_rows(&g.get_rows(), rows, |m| g.set_rows(m));
    });
}

/// Wire the `Board` global's callbacks.
pub(crate) fn wire(ui: &AppWindow) {
    let g = ui.global::<Board>();
    let weak = ui.as_weak();
    g.on_select(move |id| {
        with(|st| st.selected = id.to_string());
        if let Some(ui) = weak.upgrade() {
            render(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_toggle(move |key| {
        with(|st| st.toggle(&key));
        if let Some(ui) = weak.upgrade() {
            render(&ui);
        }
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
