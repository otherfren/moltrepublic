// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate pane, headless. The engine's answers are handed in.

use molt_core::consulate::view::{Direction, ItemRow, ItemState, ListView, Tile};
use molt_core::consulate::{KeyText, KeyView, KeysView, ModeValue};
use molt_core::ext_store::Role;
use molt_core::Reply;

use super::super::consulate::{card, id, item, item_row, list, version, KEY};
use super::*;
use crate::actions::consulate as pane;
use crate::consulate::Views;
use crate::Consulate;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

fn bundle(lang: i32, workspace: &str) -> SurfacesBundle {
    let mut b = SurfacesBundle { lang, workspace: workspace.to_string(), member: "alice".to_string(), ..Default::default() };
    b.org_stats.consulate_mode = Some(ModeValue::On);
    b.org_stats.threshold = 2;
    b.surfaces = vec![SurfaceData {
        key: "consulate".to_string(),
        pending: vec![ProposalRowData { id: 5, text: "Answer".into(), threshold: 2, ..Default::default() }],
        ..Default::default()
    }];
    b
}

/// The headless backend, once per thread.
pub(super) fn backend() {
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
}

/// The window on Consulate › `view` in a fresh republic.
pub(super) fn screen(view: &str, lang: i32) -> (AppWindow, Shown) {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
    apply_strings(&ui, lang);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "consulate".into(),
        gated: true,
        ..SurfaceTab::default()
    }])));
    ui.set_selected_surface("consulate".into());
    ui.set_selected_view(view.into());
    pane::wire_local(&ui);
    // each test its own state, whichever thread it gets
    pane::apply(&ui, &bundle(lang, "other"));
    pane::apply(&ui, &bundle(lang, "w"));
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

pub(super) fn land(ui: &AppWindow, v: Views) {
    pane::land(ui, &pane::ask(), v);
    settle();
}

fn page(from: u32, page: u32) -> ListView {
    list((from..from + 50).map(|n| item_row(n, ItemState::Waiting, Tile::Waiting)).collect(), page, 3)
}

pub(super) fn only_list(v: ListView) -> Views {
    Views { list: Some(v), ..Views::default() }
}

pub(super) fn with_item(v: ListView, row: ItemRow) -> Views {
    let mut i = item(row);
    i.versions = vec![version("v1", Role::Answer, Some("the answer"))];
    i.cards = vec![card(5, Some("v1"))];
    Views { list: Some(v), item: Some(Ok(i)), keys: None }
}

fn keys() -> KeysView {
    KeysView {
        mode: molt_core::consulate::Mode { rev: 1, value: ModeValue::On, off_rev: 0 },
        settings: Default::default(),
        keys: vec![KeyView {
            key: KEY.to_string(),
            desc: "shop".to_string(),
            rev: 1,
            gen: 1,
            limits: Default::default(),
            effective: Default::default(),
            stopped: false,
            overlap_until: None,
            to_reveal: true,
            open: 1,
        }],
        revoked: Vec::new(),
    }
}

#[test]
fn the_ui_snapshot_counts_requests_and_keys() {
    let (ui, _shown) = screen("requests", 0);
    let counts = |ui: &AppWindow| {
        let s = crate::mirror::build_ui_snapshot(ui);
        (s.consulate_rows, s.consulate_keys)
    };
    assert_eq!(counts(&ui), (0, 0));
    land(&ui, Views { list: Some(page(0, 0)), item: None, keys: Some(keys()) });
    assert_eq!(counts(&ui), (50, 1));
}

#[test]
fn selection_survives_a_live_update() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, only_list(page(50, 1)));
    g.invoke_select(id(60).into());
    land(&ui, with_item(page(50, 1), item_row(60, ItemState::Vote, Tile::Discussion)));
    g.set_list_y(-200.0);
    g.set_detail_y(-3.0);
    settle();
    // two new requests push the rows down
    land(&ui, with_item(page(48, 1), item_row(60, ItemState::Vote, Tile::Discussion)));
    pane::apply(&ui, &bundle(0, "w"));
    settle();
    assert_eq!(g.get_selected().as_str(), id(60));
    assert!(g.get_present());
    assert_eq!((g.get_page(), g.get_list_y(), g.get_detail_y()), (2, -200.0, -3.0));
    assert_eq!(g.get_cards().row_count(), 1, "its vote is there");
}

#[test]
fn back_restores_page_and_scroll() {
    let (ui, _shown) = screen("requests", 0);
    let weak = ui.as_weak();
    ui.on_select_view(move |surface, view| {
        let ui = weak.upgrade().expect("window");
        ui.set_selected_surface(surface);
        ui.set_selected_view(view);
    });
    let weak = ui.as_weak();
    ui.on_select_channel(move |c| weak.upgrade().expect("window").set_selected_channel(c));
    let g = ui.global::<Consulate>();
    land(&ui, only_list(page(0, 0)));
    g.invoke_turn(1);
    land(&ui, only_list(page(50, 1)));
    g.invoke_select(id(60).into());
    land(&ui, with_item(page(50, 1), item_row(60, ItemState::Vote, Tile::Discussion)));
    g.set_list_y(-200.0);
    settle();
    g.invoke_discuss();
    settle();
    assert_eq!(ui.get_selected_surface().as_str(), "chat");
    assert_eq!(ui.get_selected_channel().as_str(), format!("topic:request:{}", &id(60)[..32]));
    g.invoke_back();
    settle();
    assert_eq!((ui.get_selected_surface().as_str(), ui.get_selected_view().as_str()), ("consulate", "requests"));
    assert_eq!((g.get_page(), g.get_list_y()), (2, -200.0));
    assert_eq!(g.get_selected().as_str(), id(60));
}

#[test]
fn a_republic_switch_clears_the_pane() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, only_list(page(0, 0)));
    g.set_search("x".into());
    g.invoke_asked();
    g.set_compose(3);
    g.set_compose_text("draft".into());
    pane::apply(&ui, &bundle(0, "w3"));
    assert_eq!(g.get_rows().row_count(), 0);
    assert_eq!((g.get_search().as_str(), g.get_compose(), g.get_compose_text().as_str()), ("", 0, ""));
}

#[test]
fn a_refusal_keeps_the_draft() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, with_item(page(0, 0), item_row(1, ItemState::Waiting, Tile::Waiting)));
    g.invoke_select(id(1).into());
    g.invoke_write(1);
    g.set_compose_text("yes".into());
    let refused = molt_core::MoltError::Consulate(molt_core::consulate::ConsulateRefusal::StoreBehind);
    pane::settled(&ui, "w", (1, 0), Err(refused));
    assert_eq!((g.get_compose(), g.get_compose_text().as_str()), (1, "yes"));
    pane::settled(&ui, "w", (1, 0), Ok(Reply::Ack));
    assert_eq!((g.get_compose(), g.get_compose_text().as_str()), (0, ""));
}

/// A follow-up cannot go out under another key.
#[test]
fn a_follow_up_is_bound_to_the_requests_key() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    g.invoke_select(id(1).into());
    land(&ui, Views { keys: Some(keys()), ..with_item(page(0, 0), item_row(1, ItemState::Answered, Tile::Done)) });
    g.invoke_follow_up();
    g.set_compose_text("more".into());
    match pane::compose_command(&g) {
        Some(molt_core::Command::ConsulateSend { key, about, text, json: None }) => {
            assert_eq!((key.as_str(), about, text.as_deref()), (KEY, Some(id(1)), Some("more")));
        }
        other => panic!("{other:?}"),
    }
    assert!(g.get_compose_key_fixed());
}

#[test]
fn a_secret_leaves_the_model_with_its_dialog() {
    let (ui, _shown) = screen("keys", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { list: Some(page(0, 0)), item: None, keys: Some(keys()) });
    pane::show_secret(&ui, Reply::ConsulateKey { key: KEY.to_string(), secret: KeyText("invented".into()) });
    settle();
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
    settle();
    assert_eq!(g.get_secret().as_str(), "invented", "Esc does not lose it");
    g.invoke_close_secret();
    assert_eq!(g.get_secret().as_str(), "");
}

#[cfg(feature = "live-preview")]
mod on_screen {
    use super::*;

    type Handle = i_slint_backend_testing::ElementHandle;

    fn any(ui: &AppWindow, pred: impl Fn(&str) -> bool + 'static) -> bool {
        i_slint_backend_testing::ElementQuery::from_root(ui)
            .match_descendants()
            .match_predicate(move |d| d.accessible_label().is_some_and(|l| pred(l.as_str())))
            .find_first()
            .is_some()
    }

    fn shown(ui: &AppWindow, label: &str) -> bool {
        Handle::find_by_accessible_label(ui, label).next().is_some()
    }

    fn click(ui: &AppWindow, label: &str) {
        let e = Handle::find_by_accessible_label(ui, label)
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
            .unwrap_or_else(|| panic!("{label:?} on screen"));
        e.invoke_accessible_default_action();
        settle();
    }

    #[test]
    fn tiles_count_all_pages() {
        let (ui, _shown) = screen("requests", 0);
        land(&ui, only_list(page(0, 0)));
        let tile = Handle::find_by_accessible_label(&ui, "Waiting")
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
            .expect("tile");
        assert_eq!(tile.accessible_value().as_deref(), Some("61"), "50 are on this page");
        let g = ui.global::<Consulate>();
        click(&ui, "Waiting");
        assert_eq!(g.get_filter(), 1);
        click(&ui, "Waiting");
        assert_eq!(g.get_filter(), 0, "a second click clears");
    }

    #[test]
    fn an_outgoing_row_shows_its_state() {
        let (ui, _shown) = screen("requests", 0);
        let mut out = item_row(9, ItemState::Fetched, Tile::Done);
        (out.direction, out.external, out.preview) = (Direction::Out, None, Some("our note".into()));
        land(&ui, only_list(list(vec![out], 0, 1)));
        assert!(shown(&ui, "Fetched") && shown(&ui, "our note") && shown(&ui, "Outgoing"));
        assert!(!any(&ui, |l| l == "From outside - not verified"));
    }

    #[test]
    fn a_request_is_marked_as_from_outside_and_stays_plain() {
        let (ui, _shown) = screen("requests", 0);
        let mut r = item_row(1, ItemState::Waiting, Tile::Waiting);
        let text = "[pay](https://example.invalid) **now**";
        if let Some(e) = r.external.as_mut() {
            e.text = Some(text.to_string());
        }
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, with_item(list(vec![r.clone()], 0, 1), r));
        assert_eq!(Handle::find_by_accessible_label(&ui, text).count(), 2, "list and details, as written");
        assert_eq!(Handle::find_by_accessible_label(&ui, "From outside - not verified").count(), 2, "row and details");
        assert!(any(&ui, |l| l == "came in through bob"));
    }

    #[test]
    fn every_text_read_in_full_says_what_it_leaves_out() {
        let (odd, clean) = ("may\u{200b} we?", "may we?");
        for (lang, warning) in [
            (0, "Contains invisible characters not shown here"),
            (1, "Enthält unsichtbare Zeichen, die hier fehlen"),
        ] {
            let (ui, _shown) = screen("requests", lang);
            let g = ui.global::<Consulate>();
            g.invoke_select(id(1).into());
            let count = || Handle::find_by_accessible_label(&ui, warning).count();
            for (asked, answered, want) in [(odd, clean, 1), (clean, odd, 1), (odd, odd, 2), (clean, clean, 0)] {
                let mut r = item_row(1, ItemState::Vote, Tile::Discussion);
                if let Some(e) = r.external.as_mut() {
                    e.text = Some(asked.to_string());
                }
                let mut i = item(r.clone());
                i.versions = vec![version("v1", Role::Answer, Some(answered))];
                land(&ui, Views { list: Some(list(vec![r], 0, 1)), item: Some(Ok(i)), keys: None });
                assert_eq!(count(), want, "{asked:?} {answered:?}");
            }
            // what the client is told
            g.set_preview(true);
            g.set_sees_hidden_chars(true);
            settle();
            assert_eq!(count(), 1);
            g.set_preview(false);
            // a message of ours
            let mut r = item_row(1, ItemState::Vote, Tile::Discussion);
            (r.direction, r.external) = (Direction::Out, None);
            for (text, want) in [(odd, 1), (clean, 0)] {
                let mut i = item(r.clone());
                i.text = Some(text.to_string());
                land(&ui, Views { list: Some(list(vec![r.clone()], 0, 1)), item: Some(Ok(i)), keys: None });
                assert!(shown(&ui, clean));
                assert_eq!(count(), want, "{text:?}");
            }
        }
    }

    #[test]
    fn the_german_pane_has_no_english_left() {
        let (ui, _shown) = screen("requests", 1);
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, with_item(page(0, 0), item_row(1, ItemState::Vote, Tile::Discussion)));
        for want in ["Anfragen", "Wartend", "Diskussion / Abstimmung", "Antwort vorschlagen", "Von außen - ungeprüft"] {
            assert!(shown(&ui, want), "{want}");
        }
        let english = ["Requests", "Waiting", "Propose answer", "Discard request", "External preview", "New message", "Received"];
        assert!(!any(&ui, move |l| english.contains(&l)));
    }

    /// Header cells start where their columns do.
    #[test]
    fn the_header_lines_up_with_the_rows() {
        let (ui, _shown) = screen("requests", 0);
        land(&ui, only_list(page(0, 0)));
        let x = |label: &str| Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}")).absolute_position().x;
        assert!((x("Key") - x("ab12")).abs() < 1.0, "{} {}", x("Key"), x("ab12"));
    }

    #[test]
    fn every_dialog_opens_and_offers_its_vote() {
        let (ui, _shown) = screen("keys", 0);
        let g = ui.global::<Consulate>();
        land(&ui, Views { list: Some(page(0, 0)), item: None, keys: Some(keys()) });
        for (form, title) in [
            (1, "New key"),
            (2, "ab12 · shop"),
            (3, "Renew key"),
            (4, "Revoke key - open requests close"),
            (5, "Limits"),
            (6, "Switch off - discards open requests"),
        ] {
            g.invoke_open_form(form, if form == 1 || form > 4 { "".into() } else { KEY.into() });
            settle();
            assert_eq!(g.get_form(), form);
            assert!(shown(&ui, title), "{title}");
            assert!(pane::form_command(&g).is_ok(), "{title}");
            g.invoke_close_form();
            settle();
        }
    }

    /// Nobody may take the feature for available before it is.
    #[test]
    fn the_feature_row_waits_for_the_build() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        g.set_offered(false);
        g.set_mode(0);
        ui.set_org_features_modal_open(true);
        settle();
        let row = |ui: &AppWindow| any(ui, |l| l.starts_with("Consulate"));
        assert!(!row(&ui));
        g.set_offered(true);
        settle();
        assert!(row(&ui));
    }

    #[test]
    fn every_action_fits_a_narrow_window() {
        let (ui, _shown) = screen("requests", 1);
        ui.window().set_size(slint::PhysicalSize::new(1000, 900));
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, with_item(page(0, 0), item_row(1, ItemState::Vote, Tile::Discussion)));
        for label in ["Antwort vorschlagen", "Vorgehen vorschlagen", "Anfrage verwerfen", "Nachtrag", "Außenansicht", "Meine Stimme fehlt"] {
            let e = Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}"));
            let right = e.absolute_position().x + e.size().width;
            assert!(right <= 1000.0, "{label} ends at {right}");
        }
    }

    /// Clicking a row selects it; the vote beside the details is the window's.
    #[test]
    fn a_vote_is_cast_from_the_details() {
        let (ui, _shown) = screen("requests", 0);
        let voted = std::rc::Rc::new(std::cell::Cell::new(0));
        let v = voted.clone();
        ui.on_approve(move |id| v.set(id));
        land(&ui, only_list(page(0, 0)));
        let row = Handle::find_by_accessible_label(&ui, "#00000001")
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem))
            .expect("row");
        super::super::click(&ui, &row);
        let g = ui.global::<Consulate>();
        assert_eq!(g.get_selected().as_str(), id(1));
        land(&ui, with_item(page(0, 0), item_row(1, ItemState::Vote, Tile::Discussion)));
        let approve = Handle::find_by_accessible_label(&ui, "Approve").next().expect("the vote");
        super::super::click(&ui, &approve);
        assert_eq!(voted.get(), 5);
    }

    /// The pane is hidden while off, so the vote that brings it back stands
    /// under Organization; what cannot pass while off does not.
    #[test]
    fn the_switch_on_vote_stands_under_organization_while_off() {
        let (ui, _shown) = screen("requests", 0);
        let snap = |surface: &str, pending: serde_json::Value| -> molt_core::SurfaceSnapshot {
            serde_json::from_value(serde_json::json!({
                "surface": surface, "gated": true, "applied": [], "pending": pending,
            }))
            .expect("snapshot")
        };
        let vote = |id: u64, payload: serde_json::Value| {
            if let Err(e) = molt_core::consulate::check(&payload) {
                panic!("fixture: {e}");
            }
            serde_json::json!({ "id": id, "surface": "consulate", "state": "proposed", "approvals": 1, "threshold": 2, "payload": payload })
        };
        let key = format!("{:016x}", 1);
        let off = snap("consulate", serde_json::json!([
            vote(5, serde_json::json!({ "op": "mode", "rev": 2, "value": "on", "off_rev": 1 })),
            vote(6, serde_json::json!({ "op": "key_revoke", "key": key })),
            vote(7, serde_json::json!({ "op": "discard", "request": id(1), "key": key })),
        ]));
        let mut snaps = vec![(Surface::Organization, snap("organization", serde_json::json!([])))];
        crate::surfaces::add_votes_while_off(&mut snaps, off);
        let tab = surface_data(0, Surface::Organization, &snaps[0].1, "a", None, &HashMap::new(), &HashMap::new());
        assert_eq!(tab.pending.iter().map(|p| p.id).collect::<Vec<_>>(), [5, 6]);

        let mut b = bundle(0, "w");
        b.org_stats.consulate_mode = Some(ModeValue::Off);
        b.surfaces = vec![tab];
        crate::mirror::apply_surfaces(&ui, &b);
        ui.set_selected_surface("organization".into());
        ui.set_selected_view("pending".into());
        settle();
        assert!(shown(&ui, "Consulate: switch on"));
        let voted = Rc::new(std::cell::Cell::new(0));
        let v = voted.clone();
        ui.on_approve(move |id| v.set(id));
        let approve = Handle::find_by_accessible_label(&ui, "Approve").next().expect("the vote");
        super::super::click(&ui, &approve);
        assert_eq!(voted.get(), 5);
    }
}
