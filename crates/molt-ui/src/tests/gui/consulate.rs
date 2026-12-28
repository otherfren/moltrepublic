// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate pane, headless. The engine's answers are handed in.

use molt_core::consulate::view::{Direction, ItemRow, ItemState, ListView, Tile};
use molt_core::consulate::{KeyText, KeyView, KeysView, ModeValue};
use molt_core::ext_store::Role;
use molt_core::Reply;

use super::super::consulate::{card, id, item, item_row, list, version, KEY};
use super::*;
use crate::actions::consulate as pane;
use crate::consulate::{Failed, Views};
use crate::Consulate;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

pub(super) fn bundle(lang: i32, workspace: &str) -> SurfacesBundle {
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
    pane::with(|st| st.session = None);
    pane::apply(&ui, &bundle(lang, "other"));
    pane::with(|st| (st.places, st.secrets) = Default::default());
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
    Views { list: Some(v), item: Some(Ok(i)), ..Views::default() }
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
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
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
    let out = pane::sending(&ui).expect("sent");
    assert!(g.get_busy() && pane::sending(&ui).is_none());
    pane::settled(&ui, &out, Err(refused), "".into());
    assert!(!g.get_busy());
    assert_eq!((g.get_compose(), g.get_compose_text().as_str()), (1, "yes"));
    let out = pane::sending(&ui).expect("sent");
    pane::settled(&ui, &out, Ok(Reply::Ack), "".into());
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
    match pane::compose_command(&ui) {
        Some(molt_core::Command::ConsulateSend { key, about, text, json: None, .. }) => {
            assert_eq!((key.as_str(), about, text.as_deref()), (KEY, Some(id(1)), Some("more")));
        }
        other => panic!("{other:?}"),
    }
    assert!(g.get_compose_key_fixed());
}

/// Nothing goes out under a key that was revoked while the dialog was open.
#[cfg(feature = "live-preview")]
#[test]
fn a_message_waits_for_a_key_that_still_stands() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
    pane::write(&ui, 3);
    g.set_compose_text("more".into());
    settle();
    let confirm = || {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Propose to the DAO")
            .filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
            .last()
            .and_then(|e| e.accessible_enabled())
    };
    assert_eq!(confirm(), Some(true));
    let mut gone = keys();
    gone.keys[0].stopped = true;
    land(&ui, Views { keys: Some(gone), ..Views::default() });
    assert_eq!(confirm(), Some(false));
    assert_eq!(g.get_compose_text(), "more");
}

/// Left Arrow between the dialog's buttons is no Escape.
#[cfg(feature = "live-preview")]
#[test]
fn left_arrow_leaves_an_answer_alone() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
    pane::write(&ui, 3);
    g.set_compose_text("more".into());
    settle();
    super::keyboard::tab_to(&ui, i_slint_backend_testing::AccessibleRole::Button, "Propose to the DAO");
    super::press(&ui, slint::platform::Key::LeftArrow);
    settle();
    assert_eq!((g.get_compose(), g.get_compose_text().as_str()), (3, "more"));
    super::press(&ui, slint::platform::Key::Escape);
    settle();
    assert_eq!(g.get_compose(), 0);
}

fn waiting(n: u32) -> Views {
    with_item(page(0, 0), item_row(n, ItemState::Waiting, Tile::Waiting))
}

/// The answer to A comes while B is being written.
#[test]
fn a_late_answer_leaves_the_dialog_opened_since_alone() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    g.invoke_select(id(1).into());
    land(&ui, waiting(1));
    g.invoke_write(1);
    g.set_compose_text("to A".into());
    let a = pane::sending(&ui).expect("sent");
    g.invoke_close_compose();
    g.invoke_select(id(2).into());
    land(&ui, waiting(2));
    g.invoke_write(1);
    assert!(!g.get_busy(), "B waits for nothing");
    g.set_compose_text("to A".into());
    let b = pane::sending(&ui).expect("sent");
    pane::settled(&ui, &a, Ok(Reply::Ack), "".into());
    assert_eq!((g.get_compose(), g.get_compose_text().as_str(), g.get_busy()), (1, "to A", true));
    pane::settled(&ui, &b, Ok(Reply::Ack), "".into());
    assert_eq!((g.get_compose(), g.get_compose_text().as_str(), g.get_busy()), (0, "", false));
}

#[test]
fn what_was_typed_after_sending_is_not_lost() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    g.invoke_write(3);
    g.set_compose_text("one".into());
    let out = pane::sending(&ui).expect("sent");
    g.set_compose_text("one more".into());
    pane::settled(&ui, &out, Ok(Reply::Ack), "".into());
    assert_eq!((g.get_compose(), g.get_compose_text().as_str(), g.get_busy()), (3, "one more", false));
}

/// The same for the question whether to release a text.
#[test]
fn a_late_release_answer_leaves_the_next_question_open() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    let held = |n| {
        let mut row = item_row(n, ItemState::Waiting, Tile::Waiting);
        row.check = Some(molt_core::check::CheckState::Rejected);
        with_item(page(0, 0), row)
    };
    g.invoke_select(id(1).into());
    land(&ui, held(1));
    g.invoke_ask_release();
    let a = pane::sending(&ui).expect("sent");
    g.invoke_close_release();
    g.invoke_select(id(2).into());
    land(&ui, held(2));
    g.invoke_ask_release();
    pane::settled(&ui, &a, Ok(Reply::Ack), "".into());
    assert_eq!(g.get_release_ask().as_str(), id(2));
}

fn give_out(ui: &AppWindow, workspace: &str, key: &str, secret: &str) {
    let reply = Reply::ConsulateKey { key: key.to_string(), secret: KeyText(secret.into()) };
    pane::show_secret(ui, workspace, (key, 1), Ok(reply));
}

/// The secret of one key comes while another is about to be revoked.
#[test]
fn a_late_secret_does_not_rename_what_is_revoked() {
    let (ui, _shown) = screen("keys", 0);
    let g = ui.global::<Consulate>();
    let mut two = keys();
    two.keys.push(KeyView { key: "cd".repeat(16), desc: "press".to_string(), ..two.keys[0].clone() });
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(two.clone()), ..Views::default() });
    assert_eq!(pane::revealing(KEY), Some(("w".to_string(), 1)));
    assert!(pane::revealing(&two.keys[1].key).is_none(), "one at a time");
    g.invoke_open_form(4, two.keys[1].key.as_str().into());
    let named = g.get_form_name();
    give_out(&ui, "w", KEY, "invented");
    assert!(g.get_secret_label().contains("shop"));
    g.invoke_close_secret();
    assert_eq!((g.get_form(), g.get_form_name()), (4, named));
    assert!(g.get_form_name().contains("press"));
}

#[test]
fn no_secret_is_lost_or_shown_in_another_republic() {
    let (ui, _shown) = screen("keys", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
    give_out(&ui, "w", KEY, "first");
    give_out(&ui, "w", &"cd".repeat(16), "second");
    assert_eq!(g.get_secret().as_str(), "first");
    assert!(pane::revealing(KEY).is_none(), "the one on screen first");
    pane::apply(&ui, &bundle(0, "w3"));
    assert_eq!((g.get_secret().as_str(), g.get_secret_label().as_str()), ("", ""));
    give_out(&ui, "w", &"ef".repeat(16), "third");
    assert_eq!(g.get_secret(), "");
    assert_eq!(ui.get_toast_text().as_str(), "A new API key waits in the republic it belongs to");
    pane::apply(&ui, &bundle(0, "w"));
    for secret in ["first", "second", "third"] {
        assert_eq!(g.get_secret().as_str(), secret);
        g.invoke_close_secret();
    }
    assert_eq!(g.get_secret(), "");
}

fn session(ui: &AppWindow, workspace: &str) {
    let sv = molt_core::SessionView { active_workspace: workspace.into(), ..Default::default() };
    crate::mirror::apply_session(ui, &sv, false, &Default::default());
}

/// The session names the new republic before its surfaces are here.
#[test]
fn between_session_and_surfaces_nothing_of_the_old_republic_shows() {
    let (ui, _shown) = screen("keys", 0);
    let g = ui.global::<Consulate>();
    session(&ui, "w");
    pane::apply(&ui, &bundle(0, "w"));
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
    give_out(&ui, "w", KEY, "first");
    g.invoke_open_form(4, KEY.into());
    let out = pane::sending(&ui).expect("sent");
    let old = pane::ask();
    session(&ui, "w3");
    assert_eq!((g.get_secret().as_str(), g.get_secret_label().as_str(), g.get_form()), ("", "", 0));
    assert_eq!((g.get_rows().row_count(), g.get_keys().row_count()), (0, 0));
    give_out(&ui, "w", &"cd".repeat(16), "second");
    pane::land(&ui, &old, only_list(page(0, 0)));
    ui.invoke_clear_toast();
    pane::settled(&ui, &out, Ok(Reply::Ack), "Proposed".into());
    assert_eq!((g.get_secret().as_str(), g.get_rows().row_count(), ui.get_toast_text().as_str()), ("", 0, ""));
    // surfaces of the old republic that were still on their way
    pane::apply(&ui, &bundle(0, "w"));
    assert_eq!(g.get_secret(), "");
    pane::apply(&ui, &bundle(0, "w3"));
    assert_eq!(g.get_secret(), "");
    session(&ui, "");
    assert_eq!(g.get_secret(), "");
    session(&ui, "w");
    for secret in ["first", "second"] {
        assert_eq!(g.get_secret().as_str(), secret);
        g.invoke_close_secret();
    }
}

/// While the release was on its way its reason went; it is refused.
#[test]
fn a_refused_release_does_not_come_back_once_its_reason_is_gone() {
    use molt_core::check::CheckState;
    let refused = || Err(molt_core::MoltError::Consulate(molt_core::consulate::ConsulateRefusal::StoreBehind));
    let held = |check| {
        let mut row = item_row(1, ItemState::Waiting, Tile::Waiting);
        row.check = Some(check);
        with_item(page(0, 0), row)
    };
    let not_read = || Views { failed: Failed { item: true, ..Failed::default() }, ..only_list(page(0, 0)) };
    for (meanwhile, stays) in [(held(CheckState::Ok), false), (not_read(), false), (held(CheckState::Rejected), true)] {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        g.invoke_select(id(1).into());
        land(&ui, held(CheckState::Rejected));
        g.invoke_ask_release();
        let out = pane::sending(&ui).expect("sent");
        land(&ui, meanwhile);
        assert_eq!(g.get_release_ask().as_str(), id(1), "its answer is still out");
        pane::settled(&ui, &out, refused(), "".into());
        assert_eq!(!g.get_release_ask().is_empty(), stays);
        if stays {
            assert_eq!(pane::to_release(&ui), Some(id(1)));
            // looked at once more right before sending
            pane::with(|st| st.failed.item = true);
            assert_eq!((pane::to_release(&ui), g.get_release_ask().as_str()), (None, ""));
        }
    }
}

#[test]
fn a_secret_leaves_the_model_with_its_dialog() {
    let (ui, _shown) = screen("keys", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
    give_out(&ui, "w", KEY, "invented");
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
        assert!(!any(&ui, |l| l == "External content"));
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
        assert_eq!(Handle::find_by_accessible_label(&ui, "External content").count(), 2, "row and details");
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
                land(&ui, Views { list: Some(list(vec![r], 0, 1)), item: Some(Ok(i)), ..Views::default() });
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
                land(&ui, Views { list: Some(list(vec![r.clone()], 0, 1)), item: Some(Ok(i)), ..Views::default() });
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
        for want in ["Anfragen", "Wartend", "Diskussion / Abstimmung", "Antwort vorschlagen…", "Externer Inhalt"] {
            assert!(shown(&ui, want), "{want}");
        }
        let english = ["Requests", "Waiting", "Propose answer…", "Propose discarding…", "External preview", "Propose message…", "Received"];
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
        land(&ui, Views { list: Some(page(0, 0)), keys: Some(keys()), ..Views::default() });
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
        click(&ui, "Weitere Aktionen");
        for label in ["Antwort vorschlagen…", "Vorgehen vorschlagen…", "Verwerfen vorschlagen…", "Nachtrag vorschlagen…", "Außenansicht", "Für mich 9", "Abgeschlossen 50", "Weitere Aktionen"] {
            let e = Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}"));
            let right = e.absolute_position().x + e.size().width;
            assert!(right <= 1000.0, "{label} ends at {right}");
        }
    }

    fn text(ui: &AppWindow, label: &str) -> bool {
        Handle::find_by_accessible_label(ui, label).any(|e| e.size().height > 0.0)
    }

    fn failed(list: bool, item: bool, keys: bool) -> Views {
        Views { failed: Failed { list, item, keys }, ..Views::default() }
    }

    /// What did not come is not nothing.
    #[test]
    fn missing_data_never_reads_as_an_empty_list() {
        for (lang, loading, failed_word, retry, none) in [
            (0, "Loading", "Could not be read", "Try again", "No requests have come in yet"),
            (1, "Wird geladen", "Abruf fehlgeschlagen", "Erneut versuchen", "Noch keine Anfragen eingegangen"),
        ] {
            let (ui, _shown) = screen("requests", lang);
            let g = ui.global::<Consulate>();
            let waiting = if lang == 1 { "Wartend" } else { "Waiting" };
            let count = || Handle::find_by_accessible_label(&ui, waiting).find_map(|e| e.accessible_value()).expect("tile");
            assert!(text(&ui, loading) && !text(&ui, none));
            assert_eq!(count(), "-");
            land(&ui, failed(true, false, true));
            assert!(text(&ui, failed_word) && !text(&ui, none) && !text(&ui, loading));
            let asked = Rc::new(std::cell::Cell::new(0));
            let n = asked.clone();
            g.on_refresh(move || n.set(n.get() + 1));
            super::super::click(&ui, &Handle::find_by_accessible_label(&ui, retry).next().expect("retry"));
            settle();
            assert!(asked.get() == 1 && text(&ui, loading));
            // a seat that has not caught up
            let mut behind = list(Vec::new(), 0, 1);
            (behind.synced, behind.total) = (false, 0);
            land(&ui, Views { keys: Some(keys()), ..only_list(behind) });
            assert!(g.get_empty() == 3 && !text(&ui, none));
            land(&ui, Views { keys: Some(keys()), ..only_list(list(Vec::new(), 0, 1)) });
            assert!(text(&ui, none));
            assert_eq!(count(), "61");
        }
    }

    /// Rows of an earlier read stay, and say so; rows of another question go.
    #[test]
    fn a_failed_refresh_keeps_the_rows_and_a_failed_question_does_not() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, only_list(page(0, 0)));
        land(&ui, failed(true, false, false));
        assert!(text(&ui, "Not up to date - reading failed"));
        assert_eq!(g.get_rows().row_count(), 50);
        g.invoke_tile(1);
        land(&ui, failed(true, false, false));
        assert!(text(&ui, "Could not be read"));
        assert_eq!(g.get_rows().row_count(), 0);
        land(&ui, only_list(page(0, 0)));
        assert!(g.get_rows().row_count() == 50 && !text(&ui, "Could not be read"));
    }

    #[test]
    fn an_entry_that_could_not_be_read_says_so() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, only_list(page(0, 0)));
        assert!(text(&ui, "Choose a request or message"));
        g.invoke_select(id(1).into());
        settle();
        assert!(text(&ui, "Loading") && !text(&ui, "Choose a request or message"));
        land(&ui, Views { list: Some(page(0, 0)), ..failed(false, true, false) });
        assert!(text(&ui, "Could not be read") && text(&ui, "Try again"));
        land(&ui, with_item(page(0, 0), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert!(!text(&ui, "Could not be read"));
    }

    #[test]
    fn a_reset_clears_the_filters_and_keeps_the_order() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, Views { keys: Some(keys()), ..only_list(page(0, 0)) });
        for _ in 0..2 {
            let header = Handle::find_by_accessible_label(&ui, "Key").find(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Combobox));
            super::super::click(&ui, &header.expect("the header"));
        }
        let order = (g.get_sort(), g.get_ascending());
        assert_eq!((order.0.as_str(), order.1), ("key", true));
        g.set_search("zzz".into());
        g.set_filter(3);
        g.set_way(2);
        g.set_key_index(1);
        g.invoke_asked();
        crate::actions::consulate::with(|st| st.query.page = 2);
        let none = || only_list(list(Vec::new(), 0, 1));
        land(&ui, none());
        assert!(text(&ui, "No matches") && !text(&ui, "Choose a request or message"));
        super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Reset filters").next().expect("reset"));
        assert_eq!((g.get_search().as_str(), g.get_filter(), g.get_way(), g.get_key_index()), ("", 0, 0, 0));
        assert_eq!((g.get_sort(), g.get_ascending()), order);
        let q = crate::actions::consulate::with(|st| st.query.clone());
        assert_eq!((q.page, q.key, q.filter, q.direction), (0, None, None, None));
        land(&ui, none());
        assert!(text(&ui, "No requests have come in yet") && !text(&ui, "Reset filters"));
    }

    #[test]
    fn without_a_usable_key_the_way_leads_to_the_keys() {
        let (ui, _shown) = screen("requests", 0);
        let mut k = keys();
        k.keys[0].stopped = true;
        land(&ui, Views { keys: Some(k), ..only_list(list(Vec::new(), 0, 1)) });
        assert!(text(&ui, "No usable API key"), "beside the message that cannot go");
        let went = Rc::new(RefCell::new(String::new()));
        let to = went.clone();
        ui.on_select_view(move |s, v| *to.borrow_mut() = format!("{s} {v}"));
        super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Manage API keys").next().expect("the way"));
        assert_eq!(*went.borrow(), "consulate keys");
    }

    #[test]
    fn what_rests_says_why_beside_the_action() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        g.invoke_select(id(1).into());
        let views = |synced| {
            let mut v = page(0, 0);
            v.synced = synced;
            Views { keys: Some(keys()), ..with_item(v, item_row(1, ItemState::Waiting, Tile::Waiting)) }
        };
        land(&ui, views(false));
        assert_eq!(Handle::find_by_accessible_label(&ui, "Not synchronised").filter(|e| e.size().height > 0.0).count(), 2, "at the request and at its vote");
        assert!(text(&ui, "Not synchronised - voting paused"), "under the title");
        land(&ui, views(true));
        assert!(g.get_send_note().is_empty() && g.get_act_note().is_empty());
        let mut b = bundle(0, "w");
        b.org_stats.consulate_mode = Some(ModeValue::Paused);
        pane::apply(&ui, &b);
        settle();
        assert_eq!((g.get_send_note().as_str(), g.get_act_note().as_str()), ("Paused", "Paused"));
    }

    fn middle(e: &Handle) -> slint::LogicalPosition {
        let (at, size) = (e.absolute_position(), e.size());
        slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0)
    }

    fn down(ui: &AppWindow, position: slint::LogicalPosition) {
        let button = slint::platform::PointerEventButton::Left;
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
        // a list hands a press on only after a moment
        settle();
    }

    fn up(ui: &AppWindow, position: slint::LogicalPosition) {
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button: slint::platform::PointerEventButton::Left });
    }

    /// Two open answers, this seat's vote missing on both; `decided`: the
    /// second one won.
    fn two(decided: bool) -> Views {
        let mut v = with_item(page(0, 0), item_row(1, ItemState::Vote, Tile::Discussion));
        let i = v.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item");
        i.versions.push(version("v2", Role::Answer, Some("another")));
        i.cards.push(card(6, Some("v2")));
        if decided {
            i.versions[1].decided = true;
        }
        v
    }

    fn voting(ui: &AppWindow) -> Rc<RefCell<Vec<i32>>> {
        let voted = Rc::new(RefCell::new(Vec::new()));
        let (a, b) = (voted.clone(), voted.clone());
        ui.on_approve(move |id| a.borrow_mut().push(id));
        ui.on_decline(move |id| b.borrow_mut().push(id));
        let mut b = bundle(pane::with(|st| st.lang), "w");
        let card = |id| ProposalRowData { id, text: "Answer".into(), threshold: 2, ..Default::default() };
        b.surfaces[0].pending = vec![card(5), card(6)];
        pane::apply(ui, &b);
        voted
    }

    #[test]
    fn a_version_is_chosen_from_the_list_and_brings_its_vote() {
        let (ui, _shown) = screen("requests", 0);
        let voted = voting(&ui);
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, two(false));
        let line = |name: &str| {
            let name = name.to_string();
            Handle::find_by_element_type_name(&ui, "VersionLine").find(|e| e.accessible_label().is_some_and(|l| l.starts_with(&name))).expect("the version")
        };
        assert!(line("Answer 2").accessible_label().is_some_and(|l| l.contains("My vote missing")));
        super::super::click(&ui, &line("Answer 2"));
        settle();
        assert_eq!(ui.global::<Consulate>().get_version_text().as_str(), "another");
        super::super::click(&ui, &to_the_vote(&ui, "Approve"));
        assert_eq!(*voted.borrow(), [6]);
        // it stays through an update
        land(&ui, two(false));
        assert_eq!(ui.global::<Consulate>().get_version_text().as_str(), "another");
    }

    #[test]
    fn a_comparison_offers_no_vote_and_leads_to_each_text() {
        let (ui, _shown) = screen("requests", 0);
        voting(&ui);
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, two(false));
        super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Compare").next().expect("compare"));
        settle();
        assert!(text(&ui, "- the answer") && text(&ui, "+ another"));
        let g = ui.global::<Consulate>();
        assert_eq!(g.get_cards().row_count() + g.get_own_cards().row_count(), 0, "also none out of view");
        super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Show: Answer 2").next().expect("the whole"));
        settle();
        assert!(text(&ui, "another"));
        to_the_vote(&ui, "Approve");
    }

    #[test]
    fn each_view_keeps_its_own_choice() {
        use molt_core::consulate::view::Pick;
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        let q = || pane::with(|st| (st.query.pick, st.query.filter, st.query.page));
        assert_eq!(q(), (None, None, 0), "everything at first");
        land(&ui, only_list(page(0, 0)));
        g.invoke_select(id(1).into());
        click(&ui, "Waiting");
        g.invoke_turn(1);
        click(&ui, "For me 9");
        assert_eq!(q(), (Some(Pick::Mine), None, 0));
        land(&ui, only_list(page(0, 0)));
        assert!(!text(&ui, "Discussion / vote"), "its own tiles");
        click(&ui, "My vote missing");
        assert_eq!(q().0, Some(Pick::MyVote));
        click(&ui, "Closed 50");
        assert_eq!(q(), (Some(Pick::Closed), None, 0));
        g.set_ended(2);
        g.invoke_asked();
        assert_eq!(q().1, Some(Tile::Discarded));
        click(&ui, "For me 9");
        assert_eq!(q().0, Some(Pick::MyVote), "as it was left");
        click(&ui, "My vote missing");
        assert_eq!(q().0, Some(Pick::Mine), "a second click clears");
        land(&ui, only_list(list(Vec::new(), 0, 1)));
        assert!(text(&ui, "Nothing needs you right now") && !text(&ui, "Reset filters"));
        click(&ui, "Closed 50");
        assert_eq!(q().1, Some(Tile::Discarded));
        click(&ui, "All 123");
        assert_eq!(q(), (None, Some(Tile::Waiting), 0));
        assert_eq!(g.get_selected().as_str(), id(1));
    }

    /// The entry a vote took out of the category stays open.
    #[test]
    fn a_vote_leaves_the_request_open_and_says_it_left_the_view() {
        let (ui, _shown) = screen("requests", 0);
        voting(&ui);
        let g = ui.global::<Consulate>();
        click(&ui, "For me -");
        g.invoke_to_task(1);
        g.invoke_select(id(1).into());
        let views = |missing: bool| {
            let mut v = two(false);
            let i = v.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item");
            i.row.my_vote_missing = missing;
            v
        };
        land(&ui, views(true));
        assert_eq!(g.get_left(), "");
        land(&ui, Views { list: Some(list(Vec::new(), 0, 1)), ..views(false) });
        assert_eq!(g.get_left().as_str(), "No longer in this filter: #00000001");
        assert!(g.get_present() && text(&ui, "the answer"));
    }

    fn two_keys() -> KeysView {
        let mut k = keys();
        // the same name and the same short id
        let other = KeyView { key: format!("ab12{}", "0".repeat(28)), to_reveal: false, stopped: true, ..k.keys[0].clone() };
        k.keys.push(other);
        k
    }

    #[test]
    fn a_key_leads_to_its_requests_and_back() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        let weak = ui.as_weak();
        ui.on_select_view(move |_, view| weak.upgrade().expect("window").set_selected_view(view));
        let rows = |p| Views { keys: Some(two_keys()), ..only_list(page(p * 50, p)) };
        land(&ui, rows(0));
        g.set_search("text".into());
        g.set_way(1);
        g.invoke_asked();
        land(&ui, rows(0));
        g.invoke_turn(1);
        g.invoke_select(id(60).into());
        land(&ui, Views { keys: Some(two_keys()), ..with_item(page(50, 1), item_row(60, ItemState::Vote, Tile::Discussion)) });
        g.set_list_y(-200.0);
        ui.set_selected_view("keys".into());
        settle();
        assert!(!any(&ui, |l| l.contains("invented")), "no secret on the way");
        g.invoke_pick_key(two_keys().keys[1].key.as_str().into());
        settle();
        let second = Handle::find_by_accessible_label(&ui, "Show requests")
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
            .expect("the open key");
        super::super::click(&ui, &second);
        settle();
        let q = pane::with(|st| st.query.clone());
        assert_eq!((q.key.as_deref(), q.page, q.search.as_str(), q.direction), (Some(two_keys().keys[1].key.as_str()), 0, "", None));
        assert_eq!((ui.get_selected_view().as_str(), g.get_selected().as_str(), g.get_key_index()), ("requests", "", 2));
        assert_eq!(g.get_secret(), "");
        land(&ui, rows(0));
        click(&ui, "Previous view");
        let q = pane::with(|st| st.query.clone());
        assert_eq!((q.key, q.page, q.search.as_str(), q.direction), (None, 1, "text", Some(Direction::In)));
        assert_eq!((g.get_search().as_str(), g.get_way(), g.get_selected().as_str()), ("text", 1, id(60).as_str()));
        land(&ui, Views { keys: Some(two_keys()), ..with_item(page(50, 1), item_row(60, ItemState::Vote, Tile::Discussion)) });
        assert_eq!(g.get_list_y(), -200.0);
        assert!(!shown(&ui, "Previous view"));
    }

    #[test]
    fn a_request_leads_to_its_key_in_the_table() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        let weak = ui.as_weak();
        ui.on_select_view(move |_, view| weak.upgrade().expect("window").set_selected_view(view));
        let mut many = keys();
        let first = many.keys.remove(0);
        many.keys = (0..60).map(|n| KeyView { key: format!("{n:032x}"), ..first.clone() }).collect();
        many.keys.push(first);
        g.invoke_select(id(1).into());
        land(&ui, Views { keys: Some(many), ..with_item(page(0, 0), item_row(1, ItemState::Vote, Tile::Discussion)) });
        click(&ui, "ab12 · shop");
        settle();
        assert_eq!(ui.get_selected_view().as_str(), "keys");
        assert_eq!((g.get_key_open().as_str(), g.get_key_page()), (KEY, 3), "on the page it stands on");
        let row = Handle::find_by_element_type_name(&ui, "KeyRow").last().expect("row");
        let y = row.absolute_position().y;
        assert!(y > 0.0 && y + row.size().height <= 1000.0, "in view: {y}");
        assert!(shown(&ui, "Show requests"), "its details are open");
        // a filter that would hide it goes
        g.set_key_search("nothing".into());
        g.invoke_asked_keys();
        settle();
        assert!(shown(&ui, "No matches"));
        g.invoke_key_of_item();
        settle();
        assert_eq!((g.get_key_search().as_str(), g.get_key_open().as_str()), ("", KEY));
        // a key revoked meanwhile has no card
        ui.set_selected_view("requests".into());
        land(&ui, Views { keys: Some(two_keys()), ..with_item(page(0, 0), ItemRow { key: "ff".repeat(16), ..item_row(1, ItemState::Revoked, Tile::Ended) }) });
        assert!(!g.get_key_here());
    }

    fn many(n: usize) -> KeysView {
        let mut k = keys();
        let one = KeyView { to_reveal: false, ..k.keys[0].clone() };
        k.keys = (0..n).map(|i| KeyView { key: format!("{i:04x}{}", "0".repeat(28)), desc: format!("client {i:04}"), open: (i % 7) as u32, ..one.clone() }).collect();
        k
    }

    fn with_keys(k: KeysView) -> Views {
        Views { list: Some(page(0, 0)), keys: Some(k), ..Views::default() }
    }

    fn names(ui: &AppWindow) -> Vec<String> {
        ui.global::<Consulate>().get_keys().iter().map(|k| k.name.to_string()).collect()
    }

    #[test]
    fn a_thousand_keys_are_sorted_searched_and_paged() {
        let (ui, _shown) = screen("keys", 0);
        let g = ui.global::<Consulate>();
        let mut all = many(1000);
        all.keys[700].to_reveal = true;
        all.keys[3].stopped = true;
        let started = std::time::Instant::now();
        land(&ui, with_keys(all.clone()));
        assert!(started.elapsed().as_secs() < 5);
        assert_eq!((g.get_keys().row_count(), g.get_key_pages(), g.get_key_range().as_str()), (25, 40, "1-25 / 1000"));
        assert_eq!(names(&ui)[..2], ["client 0700", "client 0000"], "the waiting secret first");
        assert!(shown(&ui, "Show key"));
        g.invoke_turn_keys(1);
        g.invoke_pick_key(all.keys[30].key.as_str().into());
        settle();
        let before = g.get_keys();
        assert_eq!(names(&ui)[0], "client 0024");
        // a refresh changes nothing of it, and patches the row in place
        all.keys[30].open = 1;
        g.set_keys_y(-40.0);
        land(&ui, with_keys(all.clone()));
        assert!(before == g.get_keys(), "the same model");
        assert_eq!((g.get_key_page(), g.get_key_open().as_str(), g.get_keys_y()), (2, all.keys[30].key.as_str(), -40.0));
        g.invoke_sort_keys("open".into());
        assert_eq!((g.get_key_page(), g.get_key_descending()), (1, false));
        g.invoke_sort_keys("open".into());
        assert!(g.get_key_descending());
        assert_eq!(names(&ui)[..2], ["client 0700", "client 0006"]);
        g.set_key_state(2);
        g.invoke_asked_keys();
        assert_eq!(names(&ui), ["client 0003"]);
        g.set_key_state(0);
        g.set_key_search(" CLIENT 099".into());
        g.invoke_asked_keys();
        assert_eq!((g.get_keys().row_count(), g.get_key_pages()), (10, 1));
        g.set_key_search("3e70".into());
        g.invoke_asked_keys();
        assert_eq!(names(&ui), ["client 0999"], "by a part of its id");
        // another republic starts over, this one comes back as it was
        pane::apply(&ui, &bundle(0, "w9"));
        assert_eq!((g.get_key_search().as_str(), g.get_keys().row_count()), ("", 0));
        pane::apply(&ui, &bundle(0, "w"));
        land(&ui, with_keys(all));
        assert_eq!((g.get_key_search().as_str(), names(&ui).len()), ("3e70", 1));
    }

    #[test]
    fn the_foot_stays_and_a_full_dao_says_why() {
        let (ui, _shown) = screen("keys", 0);
        let new_key = || {
            Handle::find_by_accessible_label(&ui, "New key…")
                .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
                .and_then(|e| e.accessible_enabled())
        };
        land(&ui, with_keys(many(31)));
        assert!(any(&ui, |l| l.starts_with("31 of 32 keys")));
        assert_eq!(new_key(), Some(true));
        land(&ui, with_keys(many(32)));
        assert!(any(&ui, |l| l == "All 32 keys are in use - revoke one first"));
        assert_eq!(new_key(), Some(false));
        let foot = || Handle::find_by_element_type_name(&ui, "KeysFoot").next().expect("foot").absolute_position().y;
        let y = foot();
        ui.global::<Consulate>().set_keys_y(-300.0);
        settle();
        assert_eq!(foot(), y);
        assert!(shown(&ui, "Propose pause") && shown(&ui, "Limits…") && shown(&ui, "Switch off…"));
    }

    /// Both languages, a large font, three themes, a narrow window: nothing
    /// sticks out and the header stands over its column.
    #[test]
    fn the_key_table_fits() {
        let (ui, _shown) = screen("keys", 0);
        let mut k = many(12);
        k.keys[0].to_reveal = true;
        k.keys[1].desc = format!("{}\nwhat it is for", "Regional union of community kitchens ".repeat(4));
        k.keys[1].stopped = true;
        ui.global::<Consulate>().invoke_pick_key(k.keys[1].key.as_str().into());
        for (width, font, lang, theme) in [(1440, 14.0, 0, 0), (1440, 21.0, 1, 1), (990, 14.0, 1, 2), (990, 21.0, 1, 0)] {
            ui.window().set_size(slint::PhysicalSize::new(width, 1400));
            crate::i18n::apply_strings(&ui, lang);
            ui.global::<crate::Theme>().set_fs_app(font);
            ui.global::<crate::Theme>().set_theme_index(theme);
            pane::apply(&ui, &bundle(lang, "w"));
            land(&ui, with_keys(k.clone()));
            settle();
            let pane = Handle::find_by_element_type_name(&ui, "KeysPane").next().expect("pane");
            let right = pane.absolute_position().x + pane.size().width + 0.5;
            let mut low = f32::MIN;
            for row in Handle::find_by_element_type_name(&ui, "KeyRow") {
                let y = row.absolute_position().y;
                assert!(y >= low - 0.5, "{width} {font}: {y} under {low}");
                low = y + row.size().height;
                for e in row.query_descendants().match_predicate(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text)).find_all() {
                    let (at, size) = (e.absolute_position(), e.size());
                    assert!(at.x + size.width <= right, "{width} {font}: {:?}", e.accessible_label());
                    assert!(at.y >= y - 0.5 && at.y + size.height <= low + 0.5, "{width} {font}: {:?}", e.accessible_label());
                }
            }
            let short = if lang == 0 { "Short" } else { "Kurz" };
            let x = |l: &str| Handle::find_by_accessible_label(&ui, l).next().unwrap_or_else(|| panic!("{l}")).absolute_position().x;
            assert!((x(short) - x("0002")).abs() < 1.0, "{width} {font}: {} {}", x(short), x("0002"));
        }
    }

    #[test]
    fn the_state_filter_stands_above_its_column() {
        let (ui, _shown) = screen("keys", 0);
        land(&ui, with_keys(many(3)));
        let header = Handle::find_by_element_type_name(&ui, "KeyHeader").find(|h| shown_in(h, "Status")).expect("header");
        let filter = Handle::find_by_element_type_name(&ui, "AppDropdown").next().expect("filter");
        let (h, f) = (header.absolute_position(), filter.absolute_position());
        assert!((h.x - f.x).abs() < 1.0 && (header.size().width - filter.size().width).abs() < 1.0, "{} {}", h.x, f.x);
        assert!(f.y < h.y);
    }

    fn shown_in(e: &Handle, label: &str) -> bool {
        let label = label.to_string();
        e.query_descendants().match_predicate(move |d| d.accessible_label().is_some_and(|l| l == label.as_str())).find_first().is_some()
    }

    /// The lowest window with a large font still shows three keys whole, the
    /// first with a secret to show.
    #[test]
    fn a_low_window_shows_three_keys() {
        for lang in [0, 1] {
            let (ui, _shown) = screen("keys", lang);
            ui.window().set_size(slint::PhysicalSize::new(990, 600));
            ui.global::<crate::Theme>().set_fs_app(21.0);
            let mut k = many(6);
            k.keys[0].to_reveal = true;
            land(&ui, with_keys(k));
            settle();
            let pane = Handle::find_by_element_type_name(&ui, "KeysPane").next().expect("pane");
            let foot = Handle::find_by_element_type_name(&ui, "KeysSwitch").next().expect("foot").absolute_position().y;
            assert!(foot < pane.absolute_position().y + pane.size().height);
            let whole = Handle::find_by_element_type_name(&ui, "KeyRow").filter(|r| r.absolute_position().y + r.size().height <= foot).count();
            assert!(whole >= 3, "{lang}: {whole}");
            assert!(any(&ui, |l| l.contains("32")), "the count stays in view");
            // the last key's actions can be reached and used
            let g = ui.global::<Consulate>();
            let last = g.get_keys().iter().last().expect("row").id;
            pane::with(|st| st.key_open.clear());
            g.invoke_pick_key(last.clone());
            settle();
            let revoke = if lang == 0 { "Revoke…" } else { "Sperren…" };
            let button = || Handle::find_by_accessible_label(&ui, revoke).find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button));
            let whole = |b: &Handle| b.absolute_position().y + b.size().height <= foot;
            for _ in 0..40 {
                if button().is_some_and(|b| whole(&b)) {
                    break;
                }
                g.set_keys_y(g.get_keys_y() - 30.0);
                settle();
            }
            super::super::click(&ui, &button().expect("in view"));
            settle();
            assert_eq!((g.get_form(), g.get_form_key()), (4, last));
        }
    }

    /// A narrow window has no header for every column; its list has them all.
    #[test]
    fn a_narrow_window_sorts_by_every_column() {
        let (ui, _shown) = screen("keys", 0);
        let g = ui.global::<Consulate>();
        let list = |ui: &AppWindow| Handle::find_by_element_type_name(ui, "KeySort").next();
        let mut k = many(3);
        k.keys[1].stopped = true;
        land(&ui, with_keys(k));
        assert!(list(&ui).is_none(), "the header has them");
        ui.window().set_size(slint::PhysicalSize::new(990, 600));
        settle();
        let value = || list(&ui).and_then(|l| l.accessible_value()).unwrap_or_default().to_string();
        assert_eq!(value(), "Name ▲");
        let pick = |down: usize| {
            super::super::click(&ui, &list(&ui).expect("list"));
            settle();
            for _ in 0..down {
                super::super::press(&ui, slint::platform::Key::DownArrow);
            }
            super::super::press(&ui, slint::platform::Key::Return);
            settle();
        };
        pick(2);
        assert_eq!((g.get_key_sort().as_str(), value().as_str(), names(&ui)[0].as_str()), ("state", "Status ▲", "client 0001"));
        pick(0);
        assert_eq!((value().as_str(), names(&ui)[2].as_str()), ("Status ▼", "client 0001"));
        g.invoke_sort_keys("open".into());
        settle();
        assert_eq!(value(), "Open requests ▲");
    }

    #[test]
    fn an_empty_key_table_is_as_high_as_its_word() {
        let (ui, _shown) = screen("keys", 0);
        let mut none = keys();
        none.keys.clear();
        land(&ui, with_keys(none));
        let empty = Handle::find_by_element_type_name(&ui, "KeysEmpty").next().expect("empty");
        assert!(empty.size().height > 20.0 && empty.size().height < 80.0, "{}", empty.size().height);
        let foot = Handle::find_by_element_type_name(&ui, "KeysFoot").next().expect("foot");
        assert!(foot.absolute_position().y - empty.absolute_position().y < 120.0, "right below");
        assert!(foot.size().height < 110.0, "{}", foot.size().height);
    }

    fn vaulted(entries: Vec<crate::consulate::keys::Entry>) -> SurfacesBundle {
        let mut b = bundle(0, "w");
        (b.key_facts.vault_on, b.key_facts.entries) = (true, entries);
        b
    }

    /// The engine as one deposit sees it: its keys, its answers, what it got.
    struct Engine {
        keys: KeysView,
        /// The proposal it makes of a deposit; `None` refuses.
        seal: Option<u64>,
        got: RefCell<Vec<Command>>,
    }

    impl Engine {
        fn carry_out(&self, ui: &AppWindow, d: &mut pane::Deposit) {
            let answer = |cmd: Command| {
                let res = match &cmd {
                    Command::ConsulateKeys => Ok(Reply::ConsulateKeys(Box::new(self.keys.clone()))),
                    _ => self.seal.map(proposed).ok_or(molt_core::MoltError::Engine("no".into())),
                };
                self.got.borrow_mut().push(cmd);
                std::future::ready(res)
            };
            let res = rt().block_on(d.run(answer));
            d.done(ui, res);
            settle();
        }
    }

    fn proposed(id: u64) -> Reply {
        Reply::Proposed { id: molt_core::ProposalId(id), warnings: Vec::new(), channel: Default::default(), repaired: Vec::new(), minted: Vec::new() }
    }

    /// The window with the secret of the shop's key on screen, and what its
    /// button sends off.
    fn with_secret() -> (AppWindow, Shown, Rc<RefCell<Vec<pane::Deposit>>>) {
        let (ui, shown) = screen("keys", 0);
        land(&ui, with_keys(keys()));
        let sent = Rc::new(RefCell::new(Vec::new()));
        let to = sent.clone();
        pane::wire_deposit(&ui, move |d| to.borrow_mut().push(d));
        give_out(&ui, "w", KEY, "invented");
        settle();
        (ui, shown, sent)
    }

    fn renewed() -> KeysView {
        let mut k = keys();
        (k.keys[0].rev, k.keys[0].gen) = (2, 2);
        k
    }

    #[test]
    fn a_new_secret_goes_into_the_vault_by_its_button_alone() {
        let (ui, _shown, sent) = with_secret();
        let g = ui.global::<Consulate>();
        let put = "Put into the Vault";
        assert!(!shown(&ui, put) && shown(&ui, "Copy"), "no vault, no button");
        g.invoke_put_secret();
        assert!(sent.borrow().is_empty());
        pane::apply(&ui, &vaulted(Vec::new()));
        settle();
        assert!(shown(&ui, "Name in the Vault: API key shop · ab12ab12ab12"));
        assert!(shown(&ui, "A vote of its own. Whoever reads it can act as this client."));
        click(&ui, put);
        g.invoke_put_secret();
        assert_eq!(sent.borrow().len(), 1, "once");
        let mut d = sent.borrow_mut().remove(0);
        assert_eq!(d.workspace, "w");
        let refuses = Engine { keys: keys(), seal: None, got: RefCell::default() };
        refuses.carry_out(&ui, &mut d);
        assert!(!ui.get_toast_text().is_empty());
        click(&ui, put);
        let mut d = sent.borrow_mut().remove(0);
        let takes = Engine { keys: keys(), seal: Some(7), got: RefCell::default() };
        takes.carry_out(&ui, &mut d);
        let got = takes.got.borrow();
        let [Command::ConsulateKeys, Command::VaultSeal { name, kind, text }] = &got[..] else { panic!("{got:?}") };
        assert_eq!((name.as_str(), kind.as_str(), text.0.as_str()), ("API key shop · ab12ab12ab12", "key", "invented"));
        assert!(!format!("{got:?}").contains("invented"), "no log names it");
        assert!(shown(&ui, "Up for a vote in the Vault") && !shown(&ui, put));
        // the vote ends
        let mut b = vaulted(Vec::new());
        b.key_facts.votes.insert(7, false);
        pane::apply(&ui, &b);
        settle();
        assert!(shown(&ui, "The vote ended without a deposit") && !shown(&ui, "Up for a vote in the Vault"));
        click(&ui, put);
        let mut d = sent.borrow_mut().remove(0);
        Engine { keys: keys(), seal: Some(8), got: RefCell::default() }.carry_out(&ui, &mut d);
        assert!(shown(&ui, "Up for a vote in the Vault"));
        b.key_facts.votes.insert(8, true);
        pane::apply(&ui, &b);
        settle();
        assert!(shown(&ui, "In the Vault") && !shown(&ui, put));
        g.invoke_close_secret();
        assert_eq!((g.get_secret().as_str(), g.get_secret_vault().as_str(), ui.get_vt_seal_text().as_str()), ("", "", ""));
    }

    /// Renewed or revoked while the secret stands on screen.
    #[test]
    fn an_outdated_secret_does_not_go_into_the_vault() {
        let mut gone = keys();
        gone.revoked = vec![gone.keys.remove(0).key];
        let old = "Out of date - the key was renewed or revoked";
        for after in [renewed(), gone] {
            let (ui, _shown, sent) = with_secret();
            pane::apply(&ui, &vaulted(Vec::new()));
            settle();
            // the window knows
            land(&ui, with_keys(after.clone()));
            assert!(!shown(&ui, "Put into the Vault") && shown(&ui, old) && shown(&ui, "Copy"));
            ui.global::<Consulate>().invoke_put_secret();
            assert!(sent.borrow().is_empty());
            // only the engine knows yet
            land(&ui, with_keys(keys()));
            click(&ui, "Put into the Vault");
            let mut d = sent.borrow_mut().remove(0);
            let e = Engine { keys: after, seal: Some(7), got: RefCell::default() };
            e.carry_out(&ui, &mut d);
            assert!(matches!(e.got.borrow()[..], [Command::ConsulateKeys]), "{:?}", e.got.borrow());
            assert!(!shown(&ui, "Put into the Vault") && shown(&ui, old));
        }
    }

    #[test]
    fn an_open_key_names_the_vault_entries_of_its_name() {
        use crate::consulate::keys::Entry;
        let (ui, _shown) = screen("keys", 0);
        let g = ui.global::<Consulate>();
        let entry = |id: &str, by: &str, name: &str, open| Entry { id: id.into(), name: name.into(), kind: "key".into(), by: by.into(), at: None, open, mine: false };
        pane::apply(&ui, &vaulted(vec![
            entry("s1", "alice", "API key shop · ab12ab12ab12", false),
            entry("s2", "bob", "API key shop · ab12ab12ab12", true),
            entry("s3", "bob", "other", false),
        ]));
        land(&ui, with_keys(keys()));
        assert!(!any(&ui, |l| l.contains("Vault entry")), "only in the details");
        g.invoke_pick_key(KEY.into());
        settle();
        let lines: Vec<_> = g.get_key_entries().iter().map(|e| (e.id.to_string(), e.text.to_string())).collect();
        assert_eq!(lines, [
            ("s2".to_string(), "Vault entry with this name: by bob, vote open".to_string()),
            ("s1".to_string(), "Vault entry with this name: by alice".to_string()),
        ]);
        let went = Rc::new(RefCell::new(String::new()));
        let to = went.clone();
        ui.on_select_view(move |s, v| *to.borrow_mut() = format!("{s} {v}"));
        g.invoke_vault_entry("s1".into());
        assert_eq!((went.borrow().as_str(), ui.get_vault_focus().as_str()), ("vault secrets", "s1"));
    }

    #[test]
    fn a_republic_comes_back_as_it_was_left() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, Views { keys: Some(keys()), ..only_list(page(0, 0)) });
        g.invoke_to_desk(2);
        g.set_search("text".into());
        g.set_key_index(1);
        g.invoke_asked();
        land(&ui, Views { keys: Some(keys()), ..only_list(page(0, 0)) });
        g.invoke_select(id(3).into());
        g.set_list_y(-90.0);
        pane::apply(&ui, &bundle(0, "w2"));
        assert_eq!((g.get_desk(), g.get_search().as_str(), g.get_selected().as_str(), g.get_list_y()), (0, "", "", 0.0));
        assert!(pane::with(|st| st.query.key.is_none()));
        pane::apply(&ui, &bundle(0, "w"));
        assert_eq!((g.get_desk(), g.get_search().as_str(), g.get_selected().as_str()), (2, "text", id(3).as_str()));
        assert_eq!(pane::with(|st| st.query.key.clone()).as_deref(), Some(KEY));
        land(&ui, Views { keys: Some(keys()), ..only_list(page(0, 0)) });
        assert_eq!(g.get_list_y(), -90.0);
    }

    #[test]
    fn the_steps_say_their_stand_in_words() {
        for (lang, want) in [(0, ["Received: done", "Decision: done", "Release: now", "Pickup: to come"]), (1, ["Eingang: erledigt", "Beschluss: erledigt", "Freigabe: jetzt", "Abholung: steht aus"])] {
            let (ui, _shown) = screen("requests", lang);
            ui.global::<Consulate>().invoke_select(id(1).into());
            land(&ui, with_item(page(0, 0), item_row(1, ItemState::Decided, Tile::Done)));
            for w in want {
                assert!(shown(&ui, w), "{w}");
            }
        }
    }

    /// By the way a member takes: the notice brings the vote into view.
    fn to_the_vote(ui: &AppWindow, label: &str) -> Handle {
        settle();
        if let Some(e) = Handle::find_by_accessible_label(ui, "Show").next().or_else(|| Handle::find_by_accessible_label(ui, "Anzeigen").next()) {
            super::super::click(ui, &e);
        }
        settle();
        settle();
        Handle::find_by_accessible_label(ui, label).next().expect("the vote")
    }

    fn buttons(ui: &AppWindow) -> Vec<Handle> {
        i_slint_backend_testing::ElementQuery::from_root(ui)
            .match_descendants()
            .match_accessible_role(i_slint_backend_testing::AccessibleRole::Button)
            .find_all()
            .into_iter()
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn sized(ui: &AppWindow, w: u32, h: u32, scale: f32) {
        let theme = ui.global::<Theme>();
        theme.set_fs_app(14.0 * scale);
        theme.set_fs_nav((13.0 * scale).round());
        ui.window().set_size(slint::PhysicalSize::new(w, h));
        settle();
    }

    fn of_type(ui: &AppWindow, name: &str) -> Vec<Handle> {
        Handle::find_by_element_type_name(ui, name).filter(|e| e.size().width > 0.0).collect()
    }

    /// A long request in German with three versions, one of them long JSON.
    fn full() -> Views {
        let mut v = two(false);
        let i = v.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item");
        i.row.check = Some(molt_core::check::CheckState::Rejected);
        i.text = Some("Donaudampfschifffahrtsgesellschaft ".repeat(40));
        i.versions[1].json = Some(format!("{{\"key\":\"{}\",\"n\":[1,2,3]}}", "x".repeat(400)));
        v
    }

    fn left_of_answer(ui: &AppWindow) -> f32 {
        of_type(ui, "VersionLine").first().map_or(0.0, |e| e.absolute_position().x)
    }

    /// Where the room for three columns ends, the split comes back, with the
    /// same request, version, draft and vote.
    #[test]
    fn the_columns_come_and_go_with_the_room_and_lose_nothing() {
        let (ui, _shown) = screen("requests", 1);
        let voted = voting(&ui);
        let g = ui.global::<Consulate>();
        g.set_three_columns(true);
        g.invoke_select(id(1).into());
        land(&ui, full());
        g.invoke_pick_version("v1".into());
        g.set_compose_text("half a sentence".into());
        for (n, (w, h, scale, three)) in [
            (1440, 900, 1.0, true),
            (1000, 900, 1.0, false),
            (1440, 900, 1.5, false),
            (990, 600, 1.5, false),
            (2100, 1000, 1.5, true),
            (1440, 900, 1.0, true),
        ].into_iter().enumerate() {
            sized(&ui, w, h, scale);
            let at = format!("{w}x{h} at {scale}");
            assert_eq!(of_type(&ui, "Grip").len(), if three { 2 } else { 1 }, "{at}");
            assert_eq!((g.get_selected().as_str(), g.get_version_text().as_str()), (id(1).as_str(), "the answer"), "{at}");
            assert_eq!(g.get_compose_text().as_str(), "half a sentence");
            // nothing to press ends outside its column or the window
            let grips = of_type(&ui, "Grip");
            let below = grips[0].absolute_position().y;
            let grips: Vec<f32> = grips.iter().map(|g| g.absolute_position().x).collect();
            for b in &buttons(&ui) {
                let (x, right) = (b.absolute_position().x, b.absolute_position().x + b.size().width);
                let edge = grips.iter().copied().filter(|g| three && *g > x).fold(w as f32, f32::min);
                let inside = b.absolute_position().y < below && three;
                assert!(right <= if inside { w as f32 } else { edge }, "{at}: {:?} ends at {right} of {edge}", b.accessible_label());
            }
            // the outside view opens and shuts by the mouse
            g.set_detail_y(0.0);
            g.set_answer_y(0.0);
            settle();
            click(&ui, "Außenansicht");
            assert!(g.get_preview(), "{at}");
            click(&ui, "Außenansicht");
            let column = if three { left_of_answer(&ui) } else { 0.0 };
            let approve = to_the_vote(&ui, "Zustimmen");
            let (at_x, bottom) = (approve.absolute_position().x, approve.absolute_position().y + approve.size().height);
            assert!(at_x >= column && bottom <= h as f32, "{at}: {bottom}");
            super::super::click(&ui, &approve);
            assert_eq!(*voted.borrow(), vec![5; n + 1], "{at}");
        }
    }

    #[test]
    fn a_row_and_a_version_are_chosen_in_the_columns() {
        let (ui, _shown) = screen("requests", 0);
        let voted = voting(&ui);
        let g = ui.global::<Consulate>();
        g.set_three_columns(true);
        sized(&ui, 1440, 900, 1.0);
        land(&ui, only_list(page(0, 0)));
        let row = Handle::find_by_accessible_label(&ui, "#00000001")
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem))
            .expect("row");
        super::super::click(&ui, &row);
        settle();
        assert_eq!(g.get_selected().as_str(), id(1));
        land(&ui, full());
        g.set_answer_y(0.0);
        settle();
        let second = of_type(&ui, "VersionLine").remove(1);
        super::super::click(&ui, &second);
        settle();
        assert_eq!(g.get_version_text().as_str(), "another");
        super::super::click(&ui, &to_the_vote(&ui, "Approve"));
        assert_eq!(*voted.borrow(), [6]);
        // what the DAO sent has no answer
        let mut out = with_item(page(0, 0), ItemRow { direction: Direction::Out, ..item_row(2, ItemState::Sent, Tile::Done) });
        out.keys = Some(keys());
        g.invoke_select(id(2).into());
        land(&ui, out);
        assert_eq!(of_type(&ui, "Grip").len(), 1);
        assert!(!shown(&ui, "Compare"));
    }

    #[test]
    fn the_dividers_move_by_keyboard_and_mouse() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        g.set_three_columns(true);
        let at = || (g.get_split(), g.get_split_list(), g.get_split_request());
        for (w, h, key) in [(1800, 900, slint::platform::Key::RightArrow), (1000, 900, slint::platform::Key::DownArrow)] {
            g.invoke_select(id(1).into());
            land(&ui, full());
            sized(&ui, w, h, 1.0);
            let start = at();
            for _ in 0..60 {
                super::super::press(&ui, slint::platform::Key::Tab);
                if super::super::keyboard::ringed(&ui, i_slint_backend_testing::AccessibleRole::Slider, "Divider") {
                    super::super::press(&ui, key);
                }
            }
            let now = at();
            if w == 1000 {
                assert!(now.0 > start.0, "the split");
            } else {
                assert!(now.1 > start.1 && now.2 > start.2, "both columns: {start:?} {now:?}");
            }
        }
        sized(&ui, 1800, 900, 1.0);
        let before = g.get_split_list();
        let grip = of_type(&ui, "Grip").remove(0);
        let from = middle(&grip);
        let button = slint::platform::PointerEventButton::Left;
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: from });
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position: from, button });
        for step in [10.0, 20.0, 30.0] {
            ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(from.x - step, from.y) });
        }
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position: slint::LogicalPosition::new(from.x - 30.0, from.y), button });
        assert!(g.get_split_list() < before);
    }

    /// Pressed on the card of one version, let go on that of another.
    #[test]
    fn a_vote_held_down_while_the_version_changes_is_none() {
        for label in ["Approve", "Decline"] {
            let (ui, _shown) = screen("requests", 0);
            let voted = voting(&ui);
            ui.global::<Consulate>().invoke_select(id(1).into());
            land(&ui, two(false));
            let at = middle(&to_the_vote(&ui, label));
            down(&ui, at);
            land(&ui, two(true));
            assert_eq!(ui.global::<Consulate>().get_cards().row_data(0).expect("card").id, 6, "the other one came up");
            // exactly where the first one was
            let g = ui.global::<Consulate>();
            let y = |ui: &AppWindow| middle(&Handle::find_by_accessible_label(ui, label).next().expect("the vote")).y;
            g.set_detail_y(g.get_detail_y() + at.y - y(&ui));
            settle();
            let there = Handle::find_by_accessible_label(&ui, label).next().expect("the vote");
            assert!((middle(&there).y - at.y).abs() < there.size().height / 2.0, "under the pointer");
            up(&ui, at);
            assert!(voted.borrow().is_empty(), "{label}: {:?}", voted.borrow());
        }
    }

    /// The second click of a pair meets what took the place of the first.
    #[test]
    fn a_second_click_does_not_vote_on_what_moved_up() {
        let (ui, _shown) = screen("requests", 0);
        let voted = voting(&ui);
        ui.global::<Consulate>().invoke_select(id(1).into());
        land(&ui, two(false));
        let approve = || Handle::find_by_accessible_label(&ui, "Approve").next().expect("the vote");
        super::super::click(&ui, &to_the_vote(&ui, "Approve"));
        assert_eq!(*voted.borrow(), [5]);
        pane::land(&ui, &pane::ask(), two(true));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(60));
        super::super::click(&ui, &approve());
        assert_eq!(*voted.borrow(), [5]);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(600));
        super::super::click(&ui, &approve());
        assert_eq!(*voted.borrow(), [5, 6], "read, then clicked");
    }

    /// What had the focus is gone with its card: Enter meets nothing.
    #[test]
    fn enter_does_not_act_on_what_took_the_place_of_the_focused_one() {
        use super::super::keyboard::tab_to;
        use i_slint_backend_testing::AccessibleRole;
        use slint::platform::Key;
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        let voted = voting(&ui);
        g.invoke_select(id(1).into());
        land(&ui, two(false));
        to_the_vote(&ui, "Decline");
        tab_to(&ui, AccessibleRole::Button, "Decline");
        land(&ui, two(true));
        settle();
        assert_eq!(g.get_cards().row_data(0).expect("card").id, 6);
        super::super::press(&ui, Key::Return);
        assert!(voted.borrow().is_empty(), "{:?}", voted.borrow());
        // the same for the versions and the keys
        g.invoke_pick_version("v1".into());
        settle();
        let line = of_type(&ui, "VersionLine").remove(1).accessible_label().expect("label");
        g.set_detail_y(0.0);
        settle();
        tab_to(&ui, AccessibleRole::ListItem, &line);
        let mut turned = two(false);
        turned.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item").versions.insert(1, version("v3", Role::Answer, Some("new")));
        land(&ui, turned);
        super::super::press(&ui, Key::Return);
        assert_eq!(pane::with(|st| st.version.clone()).as_deref(), Some("v1"));
        ui.set_selected_view("keys".into());
        land(&ui, Views { keys: Some(keys()), ..only_list(page(0, 0)) });
        g.invoke_pick_key(KEY.into());
        settle();
        tab_to(&ui, AccessibleRole::Button, "Revoke…");
        let opened = Rc::new(RefCell::new(Vec::new()));
        let o = opened.clone();
        g.on_open_form(move |form, key| o.borrow_mut().push((form, key.to_string())));
        let mut other = keys();
        other.keys[0].key = "cd".repeat(16);
        pane::with(|st| st.key_open = other.keys[0].key.clone());
        land(&ui, Views { keys: Some(other), ..only_list(page(0, 0)) });
        super::super::press(&ui, Key::Return);
        assert!(opened.borrow().is_empty(), "{:?}", opened.borrow());
    }

    /// The rows and counts of the question before are not the new one's.
    #[test]
    fn a_new_question_shows_nothing_of_the_one_before() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        g.invoke_turn(0);
        land(&ui, only_list(page(0, 0)));
        g.invoke_turn(1);
        land(&ui, only_list(page(50, 1)));
        assert_eq!(g.get_rows().row_count(), 50);
        g.invoke_to_desk(1);
        settle();
        assert_eq!((g.get_rows().row_count(), g.get_empty()), (0, 1), "loading");
        assert!(g.get_range() == "" && g.get_pages() == 1);
        assert_eq!((g.get_listed(), g.get_counted(), g.get_mine()), (true, true, 9), "no view changes the counts");
        g.invoke_turn(1);
        assert_eq!(pane::with(|st| st.query.page), 0, "no page is counted from the old one");
        land(&ui, only_list(page(0, 0)));
        assert_eq!(g.get_rows().row_count(), 50);
        // a search does
        g.set_search("shop".into());
        g.invoke_asked();
        assert!(!g.get_counted() && !g.get_listed());
    }

    #[test]
    fn an_answer_from_before_the_question_changed_twice_does_not_land() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, only_list(page(0, 0)));
        let old = pane::ask();
        g.set_search("shop".into());
        g.invoke_asked();
        let _ = pane::ask();
        g.set_search("".into());
        g.invoke_asked();
        let new = pane::ask();
        pane::land(&ui, &old, only_list(list(vec![item_row(7, ItemState::Waiting, Tile::Waiting)], 0, 1)));
        assert_ne!(g.get_rows().row_count(), 1);
        pane::land(&ui, &new, only_list(list(vec![item_row(8, ItemState::Waiting, Tile::Waiting)], 0, 1)));
        assert_eq!(g.get_rows().row_data(0).expect("row").id.as_str(), id(8));
    }

    #[test]
    fn an_empty_view_that_was_not_read_anew_says_so() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        for desk in [1, 2, 0] {
            g.invoke_to_desk(desk);
            land(&ui, Views { keys: Some(keys()), ..only_list(list(Vec::new(), 0, 1)) });
            assert!(g.get_empty() > 4);
            land(&ui, failed(true, false, false));
            assert!(text(&ui, "Could not be read") && g.get_empty() == 2, "{desk}");
            super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Try again").next().expect("retry"));
            settle();
            assert_eq!(g.get_empty(), 1, "asked again, not nothing");
        }
    }

    /// The failure stays with the list it happened to.
    #[test]
    fn a_failure_is_still_said_after_a_look_elsewhere() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        for rows in [Vec::new(), vec![item_row(1, ItemState::Waiting, Tile::Waiting)]] {
            let says = if rows.is_empty() { "Could not be read" } else { "Not up to date - reading failed" };
            g.invoke_to_desk(1);
            land(&ui, only_list(list(rows, 0, 1)));
            assert!(!text(&ui, says));
            land(&ui, failed(true, false, false));
            assert!(text(&ui, says));
            g.invoke_to_desk(0);
            settle();
            assert!(!text(&ui, says) && g.get_empty() == 1, "another question");
            g.invoke_to_desk(1);
            settle();
            assert!(text(&ui, says), "nothing newer is here");
            // the other one failing as well changes nothing
            g.invoke_to_desk(0);
            land(&ui, failed(true, false, false));
            g.invoke_to_desk(1);
            settle();
            assert!(text(&ui, says));
        }
        land(&ui, only_list(page(0, 0)));
        assert!(!text(&ui, "Not up to date - reading failed"));
    }

    #[test]
    fn an_open_request_the_search_does_not_find_says_so() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, only_list(page(0, 0)));
        g.invoke_select(id(1).into());
        land(&ui, with_item(page(0, 0), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert_eq!(g.get_left(), "");
        g.set_search("other".into());
        g.invoke_asked();
        let one = |n| list(vec![item_row(n, ItemState::Waiting, Tile::Waiting)], 0, 1);
        land(&ui, with_item(one(2), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert!(text(&ui, "Not in the current results: #00000001"), "{}", g.get_left());
        land(&ui, with_item(list(Vec::new(), 0, 1), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert!(text(&ui, "Not in the current results: #00000001"));
        land(&ui, with_item(one(1), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert_eq!(g.get_left(), "");
        // it may be on another page
        land(&ui, with_item(page(2, 0), item_row(1, ItemState::Waiting, Tile::Waiting)));
        assert_eq!(g.get_left(), "");
    }

    /// The list of a comparison is open while another version comes in.
    #[test]
    fn a_version_that_comes_in_takes_no_ones_place_in_the_open_list() {
        use slint::platform::Key;
        let (ui, _shown) = screen("requests", 0);
        voting(&ui);
        let g = ui.global::<Consulate>();
        let three = || {
            let mut v = two(false);
            v.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item").versions.push(version("v3", Role::Answer, Some("a third")));
            v
        };
        g.invoke_select(id(1).into());
        land(&ui, three());
        g.invoke_compare();
        settle();
        let pair = || pane::with(|st| st.pair.clone()).expect("a comparison");
        assert_eq!(pair(), ["v1", "v2"]);
        let open = || {
            of_type(&ui, "AppDropdown").pop().expect("the second choice").invoke_accessible_expand_action();
            settle();
        };
        open();
        super::super::press(&ui, Key::DownArrow);
        let mut more = three();
        more.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item").versions.insert(1, version("v4", Role::Answer, Some("in between")));
        land(&ui, more);
        super::super::press(&ui, Key::Return);
        settle();
        assert_eq!(pair(), ["v1", "v3"]);
        assert!(text(&ui, "+ a third") && !text(&ui, "+ in between"));
        // the new one can be chosen as well
        open();
        super::super::press(&ui, Key::DownArrow);
        super::super::press(&ui, Key::Return);
        settle();
        assert_eq!(pair(), ["v1", "v4"]);
        assert!(text(&ui, "+ in between"));
    }

    /// Nothing scrolls sideways: every control ends inside its column.
    #[test]
    fn a_comparison_fits_the_narrowest_column() {
        let (ui, _shown) = screen("requests", 1);
        voting(&ui);
        let g = ui.global::<Consulate>();
        g.invoke_select(id(1).into());
        let mut many = full();
        let i = many.item.as_mut().and_then(|i| i.as_mut().ok()).expect("item");
        i.versions.extend((3..15).map(|n| version(&format!("v{n}"), Role::Answer, Some("noch eine"))));
        land(&ui, many);
        g.invoke_pick_version("v14".into());
        g.invoke_compare();
        for (scale, from) in [(1.0, 1100), (1.5, 1650)] {
            let narrow = (from..from + 600).step_by(20).find(|w| {
                sized(&ui, *w, 900, scale);
                of_type(&ui, "Grip").len() == 2
            });
            let narrow = narrow.expect("three columns");
            // beside each other as soon as there is room
            let at = |label: &str| {
                let found = Handle::find_by_accessible_label(&ui, label).find(|e| e.size().width > 0.0);
                found.unwrap_or_else(|| panic!("{label} from {narrow}")).absolute_position()
            };
            let rows: Vec<bool> = (narrow..narrow + 1100).step_by(200).map(|w| {
                sized(&ui, w, 900, scale);
                let w = w as f32;
                let left = of_type(&ui, "Grip").iter().map(|g| g.absolute_position().x).fold(0.0, f32::max);
                for label in ["Vergleich beenden", "Anzeigen: Antwort 13", "Anzeigen: Antwort 14"] {
                    let e = Handle::find_by_accessible_label(&ui, label).find(|e| e.size().width > 0.0).unwrap_or_else(|| panic!("{label} at {w}"));
                    let (x, right) = (e.absolute_position().x, e.absolute_position().x + e.size().width);
                    assert!(x > left && right <= w, "{label} ends at {right} of {w}");
                }
                at("Vergleich beenden").y == at("Anzeigen: Antwort 14").y
            }).collect();
            assert!(!rows[0] && rows[5], "{rows:?}");
        }
    }

    /// The vote may come up right where "Show" was clicked.
    #[test]
    fn a_double_click_on_show_does_not_vote() {
        let (ui, _shown) = screen("requests", 0);
        let voted = voting(&ui);
        let g = ui.global::<Consulate>();
        g.invoke_select(id(1).into());
        land(&ui, two(false));
        super::super::click(&ui, &Handle::find_by_accessible_label(&ui, "Show").next().expect("show"));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(60));
        let approve = || Handle::find_by_accessible_label(&ui, "Approve").next().expect("the vote came into view");
        super::super::click(&ui, &approve());
        assert!(voted.borrow().is_empty());
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(600));
        super::super::click(&ui, &approve());
        assert_eq!(*voted.borrow(), [5]);
    }

    /// The row that was pressed is the one selected.
    #[test]
    fn a_row_that_moves_under_the_button_is_still_the_one_chosen() {
        let (ui, _shown) = screen("requests", 0);
        land(&ui, only_list(page(10, 0)));
        let at = middle(&Handle::find_by_accessible_label(&ui, "#0000000b").next().expect("row"));
        down(&ui, at);
        land(&ui, only_list(page(9, 0)));
        up(&ui, at);
        assert_eq!(ui.global::<Consulate>().get_selected().as_str(), id(11));
    }

    #[test]
    fn the_actions_are_reached_by_keyboard() {
        let (ui, _shown) = screen("requests", 0);
        let g = ui.global::<Consulate>();
        land(&ui, only_list(list(Vec::new(), 0, 1)));
        g.set_search("zzz".into());
        g.invoke_asked();
        land(&ui, only_list(list(Vec::new(), 0, 1)));
        super::super::keyboard::tab_to(&ui, i_slint_backend_testing::AccessibleRole::Button, "Reset filters");
        super::super::press(&ui, slint::platform::Key::Return);
        assert_eq!(g.get_search().as_str(), "");
        // the list is one stop; the arrows choose
        land(&ui, only_list(page(0, 0)));
        super::super::keyboard::tab_to(&ui, i_slint_backend_testing::AccessibleRole::List, "Requests");
        super::super::press(&ui, slint::platform::Key::DownArrow);
        assert_eq!(g.get_selected().as_str(), id(0));
        for _ in 0..30 {
            super::super::press(&ui, slint::platform::Key::DownArrow);
        }
        settle();
        assert_eq!(g.get_selected().as_str(), id(30));
        assert!(shown(&ui, "#0000001e"), "scrolled along");
        super::super::press(&ui, slint::platform::Key::UpArrow);
        assert_eq!(g.get_selected().as_str(), id(29));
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

#[test]
fn switch_keeps_an_answer_with_its_request_until_discarded() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    g.invoke_select(id(1).into());
    g.invoke_write(1);
    g.set_compose_text("first".into());
    g.set_compose_json("{}".into());
    pane::enter_workspace(&ui, "next");
    assert_eq!((g.get_compose(), g.get_compose_text().as_str(), g.get_compose_json().as_str()), (0, "", ""));
    g.invoke_select(id(2).into());
    g.invoke_write(1);
    g.set_compose_text("second".into());
    pane::enter_workspace(&ui, "w");
    assert_eq!(g.get_compose(), 1);
    assert!(matches!(pane::compose_command(&ui),
        Some(Command::ConsulateAnswer { request, text: Some(text), json: Some(json), .. })
        if request == id(1) && text == "first" && json == "{}"));
    g.invoke_close_compose();
    pane::enter_workspace(&ui, "next");
    assert_eq!(g.get_compose_text(), "second");
    pane::enter_workspace(&ui, "w");
    assert_eq!(g.get_compose(), 0);
}

#[test]
fn switch_a_late_success_closes_only_the_unchanged_writer() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    for kind in [1, 3] {
        for edited in [false, true] {
            land(&ui, Views { keys: Some(keys()), ..waiting(1) });
            g.invoke_select(id(1).into());
            g.invoke_write(kind);
            g.set_compose_text("first".into());
            let old = pane::sending(&ui).expect("sent");
            pane::enter_workspace(&ui, "next");
            pane::enter_workspace(&ui, "w");
            assert_eq!(g.get_compose_text(), "first");
            if edited {
                g.set_compose_text("second".into());
            }
            ui.invoke_clear_toast();
            assert!(!pane::settled(&ui, &old, Ok(Reply::Ack), "done".into()));
            assert_eq!(ui.get_toast_text(), "");
            assert_eq!(g.get_compose(), if edited { kind } else { 0 });
            if edited {
                assert_eq!(g.get_compose_text(), "second");
                let new = pane::sending(&ui).expect("sent again");
                assert!(pane::settled(&ui, &new, Ok(Reply::Ack), "done".into()));
            }
            pane::enter_workspace(&ui, "next");
            pane::enter_workspace(&ui, "w");
            assert_eq!(g.get_compose(), 0);
        }
    }
}

#[test]
fn switch_a_restored_message_requests_keys_over_chat() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    land(&ui, Views { keys: Some(keys()), ..Default::default() });
    g.invoke_write(3);
    g.set_compose_text("draft".into());
    pane::enter_workspace(&ui, "other");
    ui.set_selected_surface("chat".into());
    pane::enter_workspace(&ui, "w");
    let requested = Rc::new(std::cell::Cell::new(false));
    let seen = requested.clone();
    g.on_refresh(move || seen.set(true));
    pane::apply(&ui, &bundle(0, "w"));
    assert!(requested.get());
    land(&ui, Views { keys: Some(keys()), ..Default::default() });
    assert!(matches!(pane::compose_command(&ui), Some(Command::ConsulateSend { key, .. }) if key == KEY));
}

#[test]
fn switch_a_writer_waits_for_matching_cards() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    let cards = ui.global::<WikiState>();
    cards.set_ws_id("w".into());
    cards.set_shown_ws("other".into());
    g.invoke_write(3);
    assert_eq!(g.get_compose(), 0);
    cards.set_shown_ws("w".into());
    g.invoke_write(3);
    g.set_compose_text("draft".into());
    pane::enter_workspace(&ui, "other");
    cards.set_shown_ws("other".into());
    pane::enter_workspace(&ui, "w");
    assert_eq!(g.get_compose(), 0);
    cards.set_shown_ws("w".into());
    pane::apply(&ui, &bundle(0, "w"));
    assert_eq!(g.get_compose_text(), "draft");
}

#[test]
fn switch_forgets_only_the_answer_accepted_while_away() {
    let (ui, _shown) = screen("requests", 0);
    let g = ui.global::<Consulate>();
    for edited in [false, true] {
        g.invoke_select(id(1).into());
        g.invoke_write(1);
        g.set_compose_text("first".into());
        let sent = pane::sending(&ui).expect("sent");
        if edited {
            g.set_compose_text("second".into());
        }
        pane::enter_workspace(&ui, "next");
        assert!(!pane::settled(&ui, &sent, Ok(Reply::Ack), "done".into()));
        pane::enter_workspace(&ui, "w");
        assert_eq!(g.get_compose() == 1, edited);
        assert_eq!(g.get_compose_text(), if edited { "second" } else { "" });
    }
}

#[test]
fn switch_a_late_mode_reply_cannot_release_another_wait() {
    let (ui, _shown) = screen("requests", 0);
    let old = pane::sending(&ui).expect("mode change");
    pane::enter_workspace(&ui, "next");
    pane::enter_workspace(&ui, "w");
    ui.global::<WikiState>().set_ws_opening("2".into());
    let current = pane::sending(&ui).expect("new mode change");
    ui.invoke_clear_toast();
    assert!(!pane::settled(&ui, &old, Ok(Reply::Ack), "old".into()));
    assert!(ui.get_toast_text().is_empty() && ui.global::<Consulate>().get_busy());
    assert!(pane::settled(&ui, &current, Ok(Reply::Ack), "current".into()));
}
