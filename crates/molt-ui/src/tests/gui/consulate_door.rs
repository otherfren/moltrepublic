// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings › MCP: the listener for the Consulate's external clients.

use super::*;
use crate::settings::{apply_settings_fields, loaded, read_settings_draft, save_draft, settings_draft_differs};

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    ui.set_set_tab(6);
    ui.window().set_size(slint::PhysicalSize::new(1200, 1000));
    ui
}

fn settings(rt: &tokio::runtime::Runtime, w: &WalletHandle) -> SessionSettings {
    match rt.block_on(w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s.settings,
        other => panic!("a session: {other:?}"),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime")
}

#[test]
fn the_listeners_fields_are_part_of_the_draft() {
    let ui = window();
    let stored = SessionSettings {
        consulate_mcp: true,
        consulate_bind: "::1".to_string(),
        consulate_port: 5_000,
        ..SessionSettings::default()
    };
    apply_settings_fields(&ui, &stored);
    assert!(!settings_draft_differs(&stored, &ui));
    ui.set_cfg_consulate_rest(true);
    ui.set_cfg_consulate_bind_index(0);
    assert!(settings_draft_differs(&stored, &ui));
    let d = read_settings_draft(&ui, &stored);
    assert_eq!((d.consulate_rest, d.consulate_mcp, d.consulate_bind.as_str(), d.consulate_port), (true, true, "127.0.0.1", 5_000));
}

/// A wholesale save leaves the listener alone, so Save has to patch it.
#[test]
fn save_reaches_the_listener() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = runtime();
    let _guard = rt.enter();
    let (w, _) = node_with_chat(tmp.path());
    let ui = window();
    let stored = settings(&rt, &w);
    apply_settings_fields(&ui, &stored);
    ui.set_cfg_consulate_rest(true);
    ui.set_cfg_consulate_bind_index(1);
    // both ports trade places in one save
    ui.set_cfg_consulate_port(i32::from(stored.mcp_port));
    ui.set_cfg_mcp_port(i32::from(stored.consulate_port));
    rt.block_on(save_draft(&w, String::new(), &loaded(&ui), read_settings_draft(&ui, &stored))).expect("saved");
    let now = settings(&rt, &w);
    assert_eq!((now.consulate_rest, now.consulate_mcp, now.consulate_bind.as_str()), (true, false, "::1"));
    assert_eq!((now.consulate_port, now.mcp_port), (stored.mcp_port, stored.consulate_port));
}

/// The engine's refusal is what the operator reads, and nothing is half saved.
#[test]
fn a_refused_port_saves_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = runtime();
    let _guard = rt.enter();
    let (w, _) = node_with_chat(tmp.path());
    let ui = window();
    let stored = settings(&rt, &w);
    apply_settings_fields(&ui, &stored);
    ui.set_cfg_consulate_rest(true);
    ui.set_cfg_consulate_port(i32::from(stored.mcp_port));
    ui.set_cfg_s3_bucket("other".into());
    let refused = rt
        .block_on(save_draft(&w, "x".to_string(), &loaded(&ui), read_settings_draft(&ui, &stored)))
        .expect_err("the port is taken");
    assert!(crate::i18n::localize_error(0, &refused).contains("consulate.port: taken by mcp.port"));
    assert!(crate::i18n::localize_error(1, &refused).ends_with("consulate.port: von mcp.port belegt"));
    assert!(settings(&rt, &w) == stored, "nothing changed");
}

#[cfg(feature = "live-preview")]
#[test]
fn the_listeners_fields_wait_for_the_build() {
    let ui = window();
    let _shown = show_headless(&ui);
    let shown = |label: &str| i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label).next().is_some();
    for (lang, labels) in [
        (0, ["Consulate for external clients", "Over REST", "Over MCP", "Consulate port", "Consulate address"]),
        (1, ["Konsulat für externe Clients", "Über REST", "Über MCP", "Konsulat-Port", "Konsulat-Adresse"]),
    ] {
        apply_strings(&ui, lang);
        ui.global::<crate::Consulate>().set_offered(false);
        assert!(labels.iter().all(|l| !shown(l)), "not before the build offers it");
        ui.global::<crate::Consulate>().set_offered(true);
        for l in labels {
            assert!(shown(l), "{l}");
        }
    }
}
