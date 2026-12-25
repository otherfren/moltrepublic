// SPDX-License-Identifier: GPL-3.0-or-later
//! Organization > MCP log (`docs_archive/wiki/wiki_search.md` §11).

use super::*;

use molt_core::{McpGroup, McpLogEntry, McpOutcome};

fn entry(group: McpGroup, tool: &str, outcome: McpOutcome) -> McpLogEntry {
    McpLogEntry {
        seq: 0,
        at_ms: 1_800_000_000_000,
        group,
        tool: tool.to_string(),
        short: "q=apfel".to_string(),
        args: r#"{"query":"apfel"}"#.to_string(),
        outcome,
        count: Some(2),
        bytes: 40,
        answer: Some(r#"{"hits":[1,2]}"#.to_string()),
        cut: false,
    }
}

fn window(w: &WalletHandle, rt: &tokio::runtime::Runtime) -> (AppWindow, Ctx, crate::mcp_log_view::Kept) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let cx = Ctx {
        rt: rt.handle().clone(),
        wallet: w.clone().into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    let kept = crate::mcp_log_view::wire(&ui, &cx);
    (ui, cx, kept)
}

#[test]
fn a_line_says_time_key_tool_question_and_outcome() {
    let line = crate::mcp_log_view::line(0, &entry(McpGroup::Read, "wiki_search", McpOutcome::Ok));
    assert!(line.ends_with("read-only  wiki_search  q=apfel  -> 2"), "{line}");
    let refused = crate::mcp_log_view::line(1, &entry(McpGroup::Read, "propose", McpOutcome::Refused));
    assert!(refused.ends_with("nur lesen  propose  q=apfel  -> abgelehnt"), "{refused}");
}

#[test]
fn the_details_toggle_between_raw_and_indented_json() {
    let e = entry(McpGroup::Seat, "wiki_search", McpOutcome::Ok);
    let raw = crate::mcp_log_view::detail(0, &e, false);
    assert!(raw.contains(r#"{"query":"apfel"}"#) && raw.contains(r#"{"hits":[1,2]}"#), "{raw}");
    let formatted = crate::mcp_log_view::detail(0, &e, true);
    assert!(formatted.contains("\"query\": \"apfel\"") && formatted.contains("\"hits\": [\n"), "{formatted}");
    let gone = McpLogEntry { answer: None, ..e };
    assert!(crate::mcp_log_view::detail(0, &gone, false).ends_with("(answer not kept)"));
}

#[test]
fn the_view_lists_the_engine_log_filters_it_and_opens_a_line() {
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    w.record_mcp(entry(McpGroup::Read, "wiki_search", McpOutcome::Ok));
    w.record_mcp(entry(McpGroup::Seat, "read_session", McpOutcome::Ok));
    w.record_mcp(entry(McpGroup::Read, "propose", McpOutcome::Refused));
    let (ui, _cx, kept) = window(&w, &rt);
    refresh(&ui, &kept, &w, &rt);
    assert_eq!(ui.get_ml_rows().row_count(), 3);
    ui.set_ml_group("read".into());
    ui.invoke_mcp_log_render();
    assert_eq!(ui.get_ml_rows().row_count(), 2);
    ui.set_ml_tool("wiki".into());
    ui.invoke_mcp_log_render();
    let rows = ui.get_ml_rows();
    assert_eq!(rows.row_count(), 1);
    let row = rows.row_data(0).expect("a row");
    assert_eq!(ui.get_ml_detail().as_str(), "");
    ui.set_ml_selected(row.seq);
    ui.invoke_mcp_log_render();
    assert!(ui.get_ml_detail().contains(r#"{"hits":[1,2]}"#), "{}", ui.get_ml_detail());
}

#[test]
fn the_view_is_listed_only_while_the_endpoint_is_on() {
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let (ui, cx, _) = window(&w, &rt);
    let mut sv = SessionView::default();
    crate::mirror::apply_session(&ui, &sv, false, &cx.chat_ui);
    assert!(!ui.get_mcp_on());
    sv.settings.mcp_token = "t".to_string();
    crate::mirror::apply_session(&ui, &sv, false, &cx.chat_ui);
    assert!(ui.get_mcp_on());
    assert!(molt_core::Surface::Organization.views().iter().any(|(k, _)| *k == "mcp_log"));
}

fn refresh(ui: &AppWindow, kept: &crate::mcp_log_view::Kept, w: &WalletHandle, rt: &tokio::runtime::Runtime) {
    let since = crate::mcp_log_view::since(kept);
    let fresh = rt.block_on(crate::mcp_log_view::read(w, since)).expect("a read");
    crate::mcp_log_view::land(ui, kept, fresh);
}

#[test]
fn a_refresh_patches_the_list_in_place_and_keeps_the_selection() {
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    w.record_mcp(entry(McpGroup::Read, "wiki_search", McpOutcome::Ok));
    w.record_mcp(entry(McpGroup::Seat, "read_session", McpOutcome::Ok));
    let (ui, _cx, kept) = window(&w, &rt);
    refresh(&ui, &kept, &w, &rt);
    let before = ui.get_ml_rows();
    let picked = before.row_data(1).expect("a row");
    ui.set_ml_selected(picked.seq);
    ui.invoke_mcp_log_render();
    let detail = ui.get_ml_detail();
    assert!(!detail.is_empty());
    ui.set_ml_scroll(-10.0);
    w.record_mcp(entry(McpGroup::Seat, "status", McpOutcome::Ok));
    refresh(&ui, &kept, &w, &rt);
    assert!((ui.get_ml_scroll() - (-10.0 - ui.get_ml_row_h())).abs() < 0.01, "the reader's place moved");
    let after = ui.get_ml_rows();
    assert!(before == after, "the list was swapped");
    assert_eq!(after.row_count(), 3);
    assert_eq!(after.row_data(2).expect("a row").seq, picked.seq);
    assert_eq!(ui.get_ml_selected(), picked.seq);
    assert_eq!(ui.get_ml_detail(), detail);
}

#[test]
fn the_list_is_paged_and_a_page_back_holds_still() {
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let page = crate::mcp_log_view::PAGE;
    for _ in 0..2 * page + 20 {
        w.record_mcp(entry(McpGroup::Read, "wiki_search", McpOutcome::Ok));
    }
    let (ui, _cx, kept) = window(&w, &rt);
    refresh(&ui, &kept, &w, &rt);
    let seqs = |ui: &AppWindow| ui.get_ml_rows().iter().map(|r| r.seq).collect::<Vec<i32>>();
    let total = i32::try_from(2 * page + 20).expect("small");
    let step = i32::try_from(page).expect("small");
    assert_eq!((ui.get_ml_rows().row_count(), ui.get_ml_pages()), (page, 3));
    assert_eq!(seqs(&ui)[0], total);
    ui.set_ml_page(1);
    ui.invoke_mcp_log_render();
    let second = seqs(&ui);
    assert_eq!((second[0], second.len()), (total - step, page));
    w.record_mcp(entry(McpGroup::Seat, "status", McpOutcome::Ok));
    refresh(&ui, &kept, &w, &rt);
    assert_eq!(seqs(&ui), second, "a new line moved the page being read");
    ui.set_ml_page(2);
    ui.invoke_mcp_log_render();
    assert_eq!(ui.get_ml_rows().row_count(), 20);
    ui.set_ml_page(9);
    ui.invoke_mcp_log_render();
    assert_eq!(ui.get_ml_page(), 2, "past the last page");
    ui.set_ml_page(0);
    ui.invoke_mcp_log_render();
    assert_eq!(seqs(&ui)[0], total + 1, "the first page follows the log");
    ui.set_ml_group("seat".into());
    ui.invoke_mcp_log_render();
    assert_eq!((ui.get_ml_rows().row_count(), ui.get_ml_pages()), (1, 1));
}
