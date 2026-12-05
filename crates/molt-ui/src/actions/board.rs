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
