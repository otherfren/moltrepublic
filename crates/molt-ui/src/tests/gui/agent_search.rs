// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings, MCP: the wiki search switch for agents and the index row
//! (`docs_archive/wiki/wiki_search.md` §6).

use super::*;

#[test]
fn the_index_row_says_its_state_in_one_line() {
    let view = |state: &str, pages: u64, bytes: u64| molt_core::WikiSearchView {
        index_state: state.to_string(),
        index_pages: pages,
        index_bytes: bytes,
        ..molt_core::WikiSearchView::default()
    };
    assert_eq!(crate::settings::wiki_index_line(0, &view("ready", 1204, 10_400_000)), "ready - 1204 pages - 10.4 MB");
    assert_eq!(crate::settings::wiki_index_line(1, &view("ready", 3, 0)), "bereit - 3 Seiten - 0.0 MB");
    assert_eq!(crate::settings::wiki_index_line(0, &view("building", 0, 0)), "building");
    assert_eq!(crate::settings::wiki_index_line(1, &view("off", 0, 0)), "noch nicht gebaut");
}

#[test]
fn the_switch_reaches_the_engine_and_the_session_mirrors_it_back() {
    i_slint_backend_testing::init_no_event_loop();
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let cx = Ctx {
        rt: rt.handle().clone(),
        wallet: w.clone().into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    crate::actions::settings::wire(&ui, &cx);
    ui.invoke_agent_search_toggled(true);
    let mut sv = None;
    for _ in 0..200 {
        if let Ok(Reply::Session(s)) = rt.block_on(w.execute(Command::ReadSession)) {
            if s.settings.wiki_agent_search {
                sv = Some(s);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let sv = sv.expect("the switch never reached the engine");
    assert!(!ui.get_wiki_agent_search());
    crate::mirror::apply_session(&ui, &sv, false, &cx.chat_ui);
    assert!(ui.get_wiki_agent_search(), "the session's value is not mirrored");
    assert_eq!(ui.get_wiki_index_line().as_str(), "not built yet");
}
