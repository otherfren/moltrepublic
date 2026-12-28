// SPDX-License-Identifier: GPL-3.0-or-later
//! The check of client texts in the window: its settings, how a text stands,
//! and the member's word, which no MCP key can give.

use serde_json::json;

use molt_core::check::CheckState;
use molt_core::consulate::view::{Direction, ItemState, Tile};

use super::super::consulate::{id, item_row, list};
use super::consulate::{land, only_list, screen, with_item};
use super::wake::wake_node;
use super::*;
use crate::settings::{apply_settings_fields, check_warning, form_draft, save_draft, settings_draft_differs};
use crate::consulate::{Failed, Views};
use crate::Consulate;

type Handle = i_slint_backend_testing::ElementHandle;

fn texts(ui: &AppWindow) -> Vec<String> {
    let all = Handle::find_by_element_type_name(ui, "Text").filter(|t| t.size().height > 0.0);
    all.filter_map(|t| t.accessible_label()).map(|l| l.to_string()).collect()
}

fn button(ui: &AppWindow, label: &str) -> Option<Handle> {
    Handle::find_by_element_id(ui, "AppButton::abtn-label").find(|e| e.accessible_label().is_some_and(|l| l == label))
}

/// The pane with one request that stands so.
fn stands(lang: i32, check: Option<CheckState>, stopped: bool) -> (AppWindow, Shown) {
    stands_in(lang, check, stopped, ItemState::Waiting)
}

fn stands_in(lang: i32, check: Option<CheckState>, stopped: bool, state: ItemState) -> (AppWindow, Shown) {
    let (ui, shown) = screen("requests", lang);
    put(&ui, check, stopped, state);
    (ui, shown)
}

fn put(ui: &AppWindow, check: Option<CheckState>, stopped: bool, state: ItemState) {
    let mut row = item_row(1, state, Tile::Waiting);
    (row.check, row.check_stopped) = (check, stopped);
    land(ui, only_list(list(vec![row.clone()], 0, 1)));
    ui.global::<Consulate>().invoke_select(id(1).into());
    land(ui, with_item(list(vec![row.clone()], 0, 1), row));
}

#[test]
fn a_request_says_how_it_stands_and_what_agents_see() {
    let cases = [
        (None, false, ["Check is off - agents see it", "Prüfung ist aus - Agenten sehen ihn"], false),
        (Some(CheckState::Ok), false, ["Automatic check passed - agents see it", "Automatische Prüfung bestanden - Agenten sehen ihn"], false),
        (Some(CheckState::Released), false, ["Released for this seat's agent", "Für den Agenten dieses Sitzes freigegeben"], false),
        (Some(CheckState::Waiting), false, ["Check pending - agents do not see it", "Prüfung steht aus - Agenten sehen ihn nicht"], false),
        (Some(CheckState::NotSetUp), false, ["Check: not set up - agents do not see it", "Prüfung: nicht eingerichtet - Agenten sehen ihn nicht"], false),
        (Some(CheckState::NotChecked), false, ["Not checked - agents do not see it", "Nicht geprüft - Agenten sehen ihn nicht"], false),
        (Some(CheckState::Rejected), false, ["Check: rejected - agents do not see it", "Prüfung: abgelehnt - Agenten sehen ihn nicht"], true),
        (Some(CheckState::Failed), false, ["Check: failed - agents do not see it", "Prüfung: fehlgeschlagen - Agenten sehen ihn nicht"], true),
        (Some(CheckState::Failed), true, [
            "Check: failed three times, no more tries - agents do not see it",
            "Prüfung: dreimal fehlgeschlagen, kein weiterer Versuch - Agenten sehen ihn nicht",
        ], true),
    ];
    let words = [
        ("Hidden from agents", "External content", ["Check again", "Release for my agent"]),
        ("Für Agenten verborgen", "Externer Inhalt", ["Erneut prüfen", "Für meinen Agenten freigeben"]),
    ];
    for (lang, (pill, origin, buttons)) in (0..).zip(words) {
        let (ui, _shown) = screen("requests", lang);
        for (check, stopped, line, asks) in &cases {
            put(&ui, *check, *stopped, ItemState::Waiting);
            let got = texts(&ui);
            let line = line[usize::from(lang == 1)];
            assert!(got.iter().any(|t| t == line), "{check:?}: {got:?}");
            let hidden = check.is_some_and(|c| !c.passes());
            assert_eq!(got.iter().any(|t| t == pill), hidden, "{check:?}");
            let sign = Handle::find_by_element_type_name(&ui, "Way").filter(|w| w.accessible_label().is_some_and(|l| l == origin)).count();
            let word = got.iter().filter(|t| *t == origin).count();
            assert_eq!((sign, word), (1, 1), "where it is from says nothing of the check");
            assert!(!got.iter().any(|t| t.contains("not verified") || t.contains("ungeprüft")), "{got:?}");
            for label in buttons {
                assert_eq!(button(&ui, label).is_some(), *asks, "{check:?} {label}");
            }
        }
    }
}

/// The answer to the dialog is about the request as it stood then.
#[test]
fn a_release_asked_for_a_request_that_changed_is_not_sent() {
    let (ui, _shown) = stands(0, Some(CheckState::Rejected), false);
    let g = ui.global::<Consulate>();
    let done = Rc::new(std::cell::Cell::new(0));
    let seen = done.clone();
    g.on_confirm_release(move || seen.set(seen.get() + 1));
    click(&ui, &button(&ui, "Release for my agent").expect("the button"));
    let still = |check| {
        let mut row = item_row(1, ItemState::Waiting, Tile::Waiting);
        row.check = Some(check);
        with_item(list(vec![row.clone()], 0, 1), row)
    };
    land(&ui, still(CheckState::Rejected));
    assert_eq!(g.get_release_ask().as_str(), id(1), "nothing changed");
    land(&ui, still(CheckState::Ok));
    assert_eq!(g.get_release_ask(), "");
    assert_eq!(ui.get_toast_text().as_str(), "Changed meanwhile - nothing was sent");
    press(&ui, slint::platform::Key::Return);
    assert_eq!(done.get(), 0);
}

/// Details that were not read anew say nothing of the check, and nothing is
/// decided on them.
#[test]
fn outdated_details_never_count_as_passed_and_release_nothing() {
    let not_read = |check| {
        let mut row = item_row(1, ItemState::Waiting, Tile::Waiting);
        row.check = Some(check);
        Views { failed: Failed { item: true, ..Failed::default() }, ..only_list(list(vec![row], 0, 1)) }
    };
    for (lang, passed, unknown, stale, release) in [
        (0, "Automatic check passed", "Check not known - counts as hidden from agents", "Not up to date - reading failed", "Release for my agent"),
        (1, "Automatische Prüfung bestanden", "Prüfung nicht bekannt - gilt als für Agenten verborgen", "Nicht aktuell - Abruf fehlgeschlagen", "Für meinen Agenten freigeben"),
    ] {
        let (ui, _shown) = stands(lang, Some(CheckState::Ok), false);
        let g = ui.global::<Consulate>();
        land(&ui, not_read(CheckState::Waiting));
        let got = texts(&ui);
        assert!(!got.iter().any(|t| t.contains(passed)), "{got:?}");
        assert!(got.iter().any(|t| t == unknown) && got.iter().any(|t| t == stale), "{got:?}");
        // asked again: still not known
        g.invoke_retry();
        assert!(!texts(&ui).iter().any(|t| t.contains(passed)));

        put(&ui, Some(CheckState::Rejected), false, ItemState::Waiting);
        click(&ui, &button(&ui, release).expect("the button"));
        assert_eq!(g.get_release_ask().as_str(), id(1));
        land(&ui, not_read(CheckState::Ok));
        assert_eq!(g.get_release_ask(), "");
        assert!(button(&ui, release).is_none());
        g.invoke_ask_release();
        assert_eq!(g.get_release_ask(), "");
        put(&ui, Some(CheckState::Rejected), false, ItemState::Waiting);
        assert!(button(&ui, release).is_some() && !texts(&ui).iter().any(|t| t == stale));
    }
}

/// A message of the DAO about such a request is no client's text itself.
#[test]
fn only_a_clients_text_is_released() {
    let (ui, _shown) = screen("requests", 0);
    let mut row = item_row(1, ItemState::Waiting, Tile::Waiting);
    (row.check, row.direction) = (Some(CheckState::Rejected), Direction::Out);
    land(&ui, only_list(list(vec![row.clone()], 0, 1)));
    ui.global::<Consulate>().invoke_select(id(1).into());
    land(&ui, with_item(list(vec![row.clone()], 0, 1), row));
    assert!(button(&ui, "Release for my agent").is_none());
    ui.global::<Consulate>().invoke_ask_release();
    assert_eq!(ui.global::<Consulate>().get_release_ask(), "");
}

#[test]
fn a_release_is_confirmed_and_says_whom_it_holds_for() {
    let (ui, _shown) = stands(0, Some(CheckState::Rejected), false);
    let g = ui.global::<Consulate>();
    let done = Rc::new(std::cell::Cell::new(0));
    let seen = done.clone();
    g.on_confirm_release(move || seen.set(seen.get() + 1));
    click(&ui, &button(&ui, "Release for my agent").expect("the button"));
    assert_eq!((g.get_release_ask().as_str(), done.get()), (id(1).as_str(), 0), "asked first");
    assert!(texts(&ui).iter().any(|t| t.contains("this seat's agent only")));
    press(&ui, slint::platform::Key::Escape);
    assert_eq!((g.get_release_ask().as_str(), done.get()), ("", 0), "Escape is no");
    g.invoke_ask_release();
    press(&ui, slint::platform::Key::Return);
    assert_eq!(done.get(), 1);
}

/// Whatever a key asks of the window, with the dialog closed or open.
#[test]
fn no_ui_action_releases_a_text_or_has_it_checked_again() {
    assert_eq!(
        molt_core::UI_ACTION_VERBS,
        ["select_view", "select_channel", "open_workspace", "close_workspace", "chat_send"],
        "a new verb: can it reach the release?"
    );
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = wake_node(tmp.path(), &rt);
    let (ui, _shown) = stands(0, Some(CheckState::Rejected), false);
    let ctx = Ctx { weak: ui.as_weak(), ..node.ctx(&rt) };
    crate::actions::chat::wire(&ui, &ctx);
    crate::actions::workspace::wire(&ui, &ctx);
    let g = ui.global::<Consulate>();
    let said = Rc::new(std::cell::Cell::new(0));
    let (a, b) = (said.clone(), said.clone());
    g.on_confirm_release(move || a.set(a.get() + 1));
    g.on_check_again(move || b.set(b.get() + 1));
    let args = serde_json::json!({
        "surface": "consulate", "view": "requests", "channel": "group", "id": id(1), "body": "Release",
        "store": "consulate", "label": "Release", "key": "Return",
    });
    let invented = ["click", "press", "key", "select", "check_release", "check_again", "ask_release", "confirm_release", "confirm", "release"];
    for open in ["", id(1).as_str()] {
        for verb in molt_core::UI_ACTION_VERBS.into_iter().chain(invented) {
            g.set_release_ask(open.into());
            crate::mirror::perform_ui_action(&ui, &molt_core::UiAction { verb: verb.to_string(), args: args.clone() });
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
            assert_eq!(said.get(), 0, "{verb}");
            assert!(g.get_release_ask() == open || g.get_release_ask() == "", "{verb} opens no dialog");
        }
    }
    // and the engine takes neither from a key that only reads or checks
    for cmd in [
        Command::CheckRelease { store: molt_core::ext_store::Book::Consulate, id: id(1), beside: None },
        Command::CheckAgain { store: molt_core::ext_store::Book::Consulate, id: id(1), beside: None },
    ] {
        for caller in [molt_engine::Caller::Read, molt_engine::Caller::Checker, molt_engine::Caller::Internal] {
            let refused = rt.block_on(node.w.for_caller(caller).execute(cmd.clone())).expect_err("refused");
            assert!(refused.to_string().contains("only the window or the seat key"), "{caller:?}: {refused}");
        }
    }
}

fn settings_tab(tab: i32) -> (AppWindow, Shown) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1600, 1400));
    ui.set_set_tab(tab);
    let shown = show_headless(&ui);
    (ui, shown)
}

#[test]
fn the_checkers_key_stands_beside_the_others() {
    let (ui, _shown) = settings_tab(6);
    assert!(!texts(&ui).contains(&"Checker key".to_string()), "it waits for the Consulate");
    ui.global::<Consulate>().set_offered(true);
    assert!(texts(&ui).contains(&"Checker key".to_string()));
    let said = Rc::new(RefCell::new(Vec::new()));
    let (a, b, c) = (said.clone(), said.clone(), said.clone());
    ui.on_rotate_check_token(move || a.borrow_mut().push("mint".to_string()));
    ui.on_revoke_check_token(move || b.borrow_mut().push("revoke".to_string()));
    ui.on_copy_text(move |t| c.borrow_mut().push(t.to_string()));
    let last = |label: &str| Handle::find_by_element_id(&ui, "AppButton::abtn-label").filter(|e| e.accessible_label().is_some_and(|l| l == label)).last().expect("a button");
    click(&ui, &last("Issue"));
    click(&ui, &last("Revoke"));
    assert_eq!(*said.borrow(), ["mint"], "nothing to revoke yet");
    ui.set_cfg_mcp_check_token("0ddba11f".into());
    assert!(!texts(&ui).iter().any(|t| t.contains("0ddba11f")), "masked");
    for label in ["Rotate", "Revoke", "Copy"] {
        click(&ui, &last(label));
    }
    assert_eq!(*said.borrow(), ["mint", "mint", "revoke", "0ddba11f"]);
}

#[test]
fn the_agent_tab_says_what_the_check_is_and_what_is_missing() {
    let (ui, _shown) = settings_tab(9);
    assert!(!texts(&ui).contains(&"Check command".to_string()));
    ui.global::<Consulate>().set_offered(true);
    let all = texts(&ui).join("\n");
    for part in ["until the check says OK", "its own key and no tools", "never the agent itself", "no guarantee", "partners' messages"] {
        assert!(all.contains(part), "{part}");
    }
    let mut sv = SessionView { check_status: "not_set_up".to_string(), check_test: "OK".to_string(), ..SessionView::default() };
    let chat_ui = Arc::new(Mutex::new(ChatUiState::default()));
    apply_session(&ui, &sv, true, &chat_ui);
    ui.set_screen(AppScreen::Settings);
    ui.global::<Consulate>().set_offered(true);
    let all = texts(&ui).join("\n");
    assert!(all.contains("Not set up: agents see no text from outside") && all.contains("Last test: OK"), "{all}");
    sv.check_status = "ready".to_string();
    apply_session(&ui, &sv, true, &chat_ui);
    ui.set_screen(AppScreen::Settings);
    assert!(!texts(&ui).join("\n").contains("Not set up"));
    for status in ["not_set_up", "no_port", "daily_cap", "count_unreadable", "count_unsaved", "silent"] {
        assert!(!check_warning(0, status).is_empty() && check_warning(0, status) != check_warning(1, status), "{status}");
    }
    let got = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = got.clone();
    ui.on_check_test(move |c| seen.borrow_mut().push(c.to_string()));
    click(&ui, &button(&ui, "Test check").expect("the test"));
    assert!(got.borrow().is_empty(), "no command");
    ui.set_cfg_consulate_check_command("/srv/check.sh".into());
    click(&ui, &button(&ui, "Test check").expect("the test"));
    assert_eq!(*got.borrow(), ["/srv/check.sh"]);
}

/// The switch, the command and the key reach the engine with one save.
#[test]
fn a_save_carries_the_check() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = wake_node(tmp.path(), &rt);
    let settings = || match rt.block_on(node.w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s.settings,
        other => panic!("a session: {other:?}"),
    };
    let stored = settings();
    assert!(stored.consulate_check, "on by default");
    let ui = &node.ui;
    apply_settings_fields(ui, &stored);
    assert!(!settings_draft_differs(&stored, ui));
    ui.set_cfg_consulate_check(false);
    ui.set_cfg_consulate_check_command("/srv/check.sh".into());
    ui.set_cfg_mcp_check_token("a-key-of-its-own".into());
    assert!(settings_draft_differs(&stored, ui));
    rt.block_on(save_draft(&node.w, &form_draft(ui))).expect("saved");
    let now = settings();
    assert_eq!(
        (now.consulate_check, now.consulate_check_command.as_str(), now.mcp_check_token.as_str()),
        (false, "/srv/check.sh", "a-key-of-its-own")
    );
}

/// One part that does not hold keeps the whole draft out.
#[test]
fn a_refused_save_leaves_the_check_as_it_was() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = wake_node(tmp.path(), &rt);
    let settings = || match rt.block_on(node.w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s.settings,
        other => panic!("a session: {other:?}"),
    };
    let stored = settings();
    let ui = &node.ui;
    apply_settings_fields(ui, &stored);
    ui.set_cfg_consulate_check(false);
    ui.set_cfg_mcp_token("a-new-key".into());
    ui.set_cfg_poke_enabled(!stored.poke_enabled);
    ui.set_cfg_poke_wake("one\ntwo".into());
    rt.block_on(save_draft(&node.w, &form_draft(ui))).expect_err("no command");
    assert_eq!(settings(), stored);
    ui.set_cfg_poke_wake("".into());
    ui.set_cfg_mcp_check_token("a-new-key".into());
    rt.block_on(save_draft(&node.w, &form_draft(ui))).expect_err("no key of its own");
    assert_eq!(settings(), stored);
}

/// A field of the settings the patch does not take would fail every save.
#[test]
fn the_save_takes_every_field_of_the_form() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = wake_node(tmp.path(), &rt);
    let Ok(Reply::Session(s)) = rt.block_on(node.w.execute(Command::ReadSession)) else { panic!("a session") };
    let Ok(serde_json::Value::Object(all)) = serde_json::to_value(&s.settings) else { panic!("an object") };
    for (name, value) in all.into_iter().filter(|(name, _)| !crate::settings::NOT_OF_THE_FORM.contains(&name.as_str())) {
        let mut patch = serde_json::Map::new();
        patch.insert(name.clone(), value);
        let got = rt.block_on(node.w.execute(Command::PatchSettings { patch: patch.into() }));
        assert!(got.is_ok(), "{name}: {got:?}");
    }
}

/// The checker is given open requests only; a release is for the member's eyes.
#[test]
fn a_closed_request_is_released_and_not_checked_again() {
    for (lang, again, release) in [(0, "Check again", "Release for my agent"), (1, "Erneut prüfen", "Für meinen Agenten freigeben")] {
        for (check, state, open) in [
            (CheckState::Rejected, ItemState::Answered, false),
            (CheckState::Failed, ItemState::Withdrawn, false),
            (CheckState::Failed, ItemState::Vote, true),
        ] {
            let (ui, _shown) = stands_in(lang, Some(check), false, state);
            assert!(button(&ui, release).is_some(), "{state:?} {check:?}");
            assert_eq!(button(&ui, again).is_some(), open, "{state:?} {check:?}");
        }
    }
}

/// A republic with the Consulate in which `b` said something in a request's
/// thread since this seat last read it.
fn discussed_request(root: &std::path::Path) {
    let on = (Surface::Organization, serde_json::json!({ "op": "set_features", "value": "memory block-v2 consulate" }));
    let (mut ws, now) = chain_workspace_applied(root, 1, &["a", "b"], false, &["memory", "block-v2"], &[on]);
    let said = [("a", ChannelRef::Group, 6), ("b", thread_of_a_request(), 7)];
    for (seq, (by, channel, id)) in (2u64..).zip(said) {
        let body = molt_core::WorkspaceEvent::Chat(ChatMessage::text(MessageId([id; 16]), by, "one", now).with_channel(channel));
        ws.append(&molt_core::EventEnvelope { prev_seq: seq - 1, seq, ts: now, by: by.to_string(), body }).expect("append");
    }
    ws.sync().expect("sync");
    let mut prefs = ws.prefs.clone();
    prefs.read_cursors.insert(ChannelRef::Group.storage_key(), MessageId([6; 16]).to_string());
    ws.set_prefs(prefs).expect("prefs");
}

fn thread_of_a_request() -> ChannelRef {
    ChannelRef::Topic { name: format!("request:{}", "f".repeat(32)) }
}

/// What an agent has the window show, no person has seen.
#[test]
fn only_a_click_marks_a_withheld_discussion_read() {
    let mut o = super::discussion::Opened::new(discussed_request);
    o.w = o.w.for_caller(molt_engine::Caller::Window);
    let ctx = Ctx {
        rt: o.rt.handle().clone(),
        wallet: o.w.clone().into(),
        weak: o.ui.as_weak(),
        last_settings: o.last.clone(),
        chat_ui: o.chat_ui.clone(),
    };
    crate::actions::chat::wire(&o.ui, &ctx);
    crate::actions::workspace::wire(&o.ui, &ctx);
    let key = crate::channels::channel_key(&thread_of_a_request());
    let act = |verb: &str, args: serde_json::Value| {
        crate::mirror::perform_ui_action(&o.ui, &molt_core::UiAction { verb: verb.to_string(), args });
    };
    // the callbacks hand their commands to the runtime
    let on = |surface: Surface| {
        for _ in 0..200 {
            let Ok(Reply::Session(s)) = o.rt.block_on(o.w.execute(Command::ReadSession)) else { panic!("a session") };
            if s.surface == surface {
                o.mirror();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{surface:?} never came up");
    };
    let read = || {
        let cmd = Command::ReadState { surface: Surface::Chat, channel: None, view: None };
        let Ok(Reply::State(s)) = o.rt.block_on(o.w.execute(cmd)) else { panic!("a snapshot") };
        let unread = s.channels.iter().find(|c| c.channel == thread_of_a_request()).expect("the thread").unread;
        let receipt = chat_messages(&s).iter().any(|m| m.id == MessageId([7; 16]) && m.read_by.contains("a"));
        (unread, receipt)
    };
    assert_eq!(read(), (1, false), "the window's own read is no look at it");
    act("select_view", serde_json::json!({ "surface": "chat", "view": "today" }));
    act("select_channel", serde_json::json!({ "channel": key }));
    on(Surface::Chat);
    assert_eq!(read(), (1, false), "an agent's");
    let shown = |key: &str| o.ui.get_chat_channels().iter().find(|c| c.key == key).map(|c| c.unread);
    assert_eq!(shown(&key), Some(1), "and the list says so");
    o.ui.invoke_select_channel(key.as_str().into());
    on(Surface::Chat);
    assert_eq!(read(), (0, true), "a member's");
}

/// Nor need they choose it once more when they come back to it.
#[test]
fn a_member_who_opens_the_chat_looks_at_what_is_in_it() {
    let o = super::discussion::Opened::new(discussed_request);
    let ctx = Ctx {
        rt: o.rt.handle().clone(),
        wallet: o.w.clone().into(),
        weak: o.ui.as_weak(),
        last_settings: o.last.clone(),
        chat_ui: o.chat_ui.clone(),
    };
    crate::actions::workspace::wire(&o.ui, &ctx);
    let seen = || o.chat_ui.lock().expect("state").on_screen(true);
    let act = |surface: &str| {
        let args = serde_json::json!({ "surface": surface, "view": "today" });
        crate::mirror::perform_ui_action(&o.ui, &molt_core::UiAction { verb: "select_view".to_string(), args });
    };
    act("chat");
    assert!(!seen());
    o.ui.invoke_select_surface("memory".into());
    assert!(!seen());
    o.ui.invoke_select_surface("chat".into());
    assert!(seen());
    o.chat_ui.lock().expect("state").on_screen(false);
    assert!(!seen());
    o.ui.invoke_select_view("chat".into(), "today".into());
    assert!(seen());
}

/// It was a member who chose the channel, and an agent who came back to it.
#[test]
fn a_channel_chosen_earlier_is_not_looked_at_again() {
    let mut st = ChatUiState::default();
    st.select(thread_of_a_request());
    assert!(!st.on_screen(false) && st.on_screen(true), "the click comes before the surface");
    st.select_for_agent(thread_of_a_request());
    assert!(st.on_screen(true), "the same again changes nothing");
    assert!(!st.on_screen(false) && !st.on_screen(true), "left and shown again");
    st.select(thread_of_a_request());
    assert!(st.on_screen(true));
    st.select_for_agent(ChannelRef::Group);
    assert!(!st.on_screen(true));
}

/// The engine shows an agent the fixed texts only.
#[test]
fn a_toast_says_whether_it_is_a_fixed_text_and_goes_with_its_workspace() {
    let o = super::discussion::Opened::new(discussed_request);
    let toast = || {
        let s = crate::mirror::build_ui_snapshot(&o.ui);
        (s.toast.clone(), s.toast_plain)
    };
    let show = || {
        let Ok(Reply::Session(sv)) = o.rt.block_on(o.w.execute(Command::ReadSession)) else { panic!("a session") };
        crate::mirror::apply_session(&o.ui, &sv, true, &o.chat_ui);
    };
    show();
    let copied = o.ui.global::<Strings>().get_toast_copied();
    o.ui.invoke_show_toast(copied.clone());
    assert_eq!(toast(), (copied.to_string(), true));
    o.ui.invoke_show_toast("Saved: notes (1).pdf".into());
    assert_eq!(toast(), ("Saved: notes (1).pdf".to_string(), false));
    show();
    assert!(!toast().0.is_empty());
    o.rt.block_on(o.w.execute(Command::CloseWorkspace)).expect("closed");
    show();
    assert_eq!(toast().0, "");
}

/// The settings form in front of a real node, saved with its button.
struct Form {
    rt: tokio::runtime::Runtime,
    node: super::wake::Node,
    _tmp: tempfile::TempDir,
}

impl Form {
    fn open(first: serde_json::Value) -> Self {
        let tmp = tempfile::tempdir().expect("tmp");
        let rt = rt();
        let guard = rt.enter();
        let node = wake_node(tmp.path(), &rt);
        crate::actions::settings::wire(&node.ui, &node.ctx(&rt));
        node.ui.set_screen(AppScreen::Settings);
        drop(guard);
        let form = Self { rt, node, _tmp: tmp };
        form.patch(first);
        apply_settings_fields(&form.node.ui, &form.live());
        form
    }

    fn live(&self) -> SessionSettings {
        match self.rt.block_on(self.node.w.execute(Command::ReadSession)) {
            Ok(Reply::Session(s)) => s.settings,
            other => panic!("a session: {other:?}"),
        }
    }

    /// From elsewhere: MCP or the file.
    fn patch(&self, patch: serde_json::Value) {
        self.rt.block_on(self.node.w.execute(Command::PatchSettings { patch })).expect("taken");
        self.node.mirror(&self.rt);
    }

    fn save(&self, landed: impl Fn(&SessionSettings) -> bool) -> SessionSettings {
        self.node.ui.invoke_save_settings();
        let live = self.settled();
        assert!(landed(&live), "the save did not land");
        live
    }

    /// The settings once no save is under way any more.
    fn settled(&self) -> SessionSettings {
        for _ in 0..500 {
            if crate::settings::saves_out(&self.node.ui) == 0 {
                return self.live();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("a save does not end");
    }

    /// What the form does once it hears of the settings.
    fn follow(&self) {
        crate::settings::form_follow(&self.node.ui, &self.live());
    }

    fn end(&self, draft: crate::settings::Draft) -> Result<(), molt_core::MoltError> {
        self.rt.block_on(save_draft(&self.node.w, &draft))
    }
}

/// What was changed elsewhere while the form was open stays, whichever
/// field it is.
#[test]
fn a_save_sends_only_what_was_edited_in_the_form() {
    let form = Form::open(json!({ "consulate_check": false }));
    let old = form.live();
    form.node.ui.set_cfg_s3_bucket("mine".into());
    form.patch(json!({
        "consulate_check": true, "consulate_check_command": "/srv/check.sh", "mcp_check_token": "a-key-of-its-own",
        "mcp_port": old.mcp_port + 7, "poke_wake_command": "/srv/wake.sh", "s3_max_bytes": 500_000_000,
        "wake_on": ["poked"], "s3_secret_key": "other",
    }));
    let there = form.live();
    let now = form.save(|s| s.s3_bucket == "mine");
    assert!(now.consulate_check);
    assert_eq!(now, SessionSettings { s3_bucket: "mine".to_string(), ..there });
}

/// A list written by hand in another order is not an edit of the form.
#[test]
fn a_field_the_form_shows_its_own_way_is_not_edited() {
    let form = Form::open(json!({ "wake_on": ["board", "poked"] }));
    form.node.ui.set_cfg_s3_bucket("mine".into());
    form.patch(json!({ "wake_on": ["wait_due"] }));
    assert_eq!(form.save(|s| s.s3_bucket == "mine").wake_on, ["wait_due"]);
}

/// Once the edits are saved the form shows what else changed meanwhile;
/// until then it keeps what was typed.
#[test]
fn the_form_follows_once_its_edits_are_saved() {
    let form = Form::open(json!({ "consulate_check": false }));
    let ui = &form.node.ui;
    let follow = || {
        let live = form.live();
        let due = crate::settings::form_is_due(ui, &live);
        if due {
            apply_settings_fields(ui, &live);
        }
        due
    };
    assert!(!follow(), "nothing new");
    ui.set_cfg_s3_bucket("mine".into());
    form.patch(json!({ "consulate_check": true }));
    assert!(!follow() && !ui.get_cfg_consulate_check());
    form.save(|s| s.s3_bucket == "mine");
    // typed while the save ran, and the saved field changed elsewhere since
    ui.set_cfg_s3_access("AK".into());
    assert!(!follow());
    form.patch(json!({ "s3_bucket": "theirs" }));
    assert!(!follow());
    let now = form.save(|s| s.s3_access_key == "AK");
    assert_eq!((now.s3_bucket.as_str(), now.consulate_check), ("theirs", true));
    assert!(follow());
    assert_eq!((ui.get_cfg_s3_bucket().as_str(), ui.get_cfg_consulate_check()), ("theirs", true));
    assert!(!follow());
}

/// Save without an edit is answered like any other.
#[test]
fn a_save_without_an_edit_changes_nothing() {
    let form = Form::open(json!({ "consulate_check": false }));
    form.patch(json!({ "consulate_check": true, "mcp_port": 4_711 }));
    let there = form.live();
    form.rt.block_on(save_draft(&form.node.w, &form_draft(&form.node.ui))).expect("saved");
    assert_eq!(form.live(), there);
}

/// Neither side wins unseen: a key revoked elsewhere stays revoked.
#[test]
fn a_field_changed_on_both_sides_refuses_the_save() {
    let form = Form::open(json!({ "mcp_check_token": "a-key-of-its-own" }));
    let ui = &form.node.ui;
    ui.set_cfg_mcp_check_token("mine".into());
    ui.set_cfg_s3_bucket("mine".into());
    form.patch(json!({ "mcp_check_token": "" }));
    let there = form.live();
    let save = || form.rt.block_on(save_draft(&form.node.w, &form_draft(ui)));
    let refused = save().expect_err("both changed it");
    assert_eq!(form.live(), there, "nothing is saved");
    for (lang, word) in [(0, "changed elsewhere"), (1, "anderswo geändert")] {
        let said = crate::i18n::localize_error(lang, &refused);
        assert!(said.contains(word) && said.contains("mcp_check_token") && !said.contains("mine"), "{said}");
    }
    // the same on both sides is no conflict
    ui.set_cfg_mcp_check_token("".into());
    save().expect("saved");
    assert_eq!(form.live(), SessionSettings { s3_bucket: "mine".to_string(), ..there });
}

/// The window is never in conflict with its own save, whichever comes first:
/// the reply, the mirror or the next save.
#[test]
fn a_field_typed_again_during_its_save_is_saved_too() {
    let form = Form::open(json!({ "s3_bucket": "a" }));
    let ui = &form.node.ui;
    let bucket = |to: &'static str| move |s: &SessionSettings| s.s3_bucket == to;
    ui.set_cfg_s3_bucket("b".into());
    form.save(bucket("b"));
    // the mirror after the reply
    ui.set_cfg_s3_bucket("c".into());
    form.follow();
    form.save(bucket("c"));
    // before it; then the old value again
    for (saved, typed) in [("d", "e"), ("x", "e")] {
        ui.set_cfg_s3_bucket(saved.into());
        let first = form_draft(ui);
        form.patch(json!({ "s3_bucket": saved }));
        ui.set_cfg_s3_bucket(typed.into());
        form.follow();
        assert_eq!(ui.get_cfg_s3_bucket(), typed);
        form.end(first).expect("it stands");
        form.follow();
        form.save(bucket(typed));
    }
    // the second overtakes the first
    ui.set_cfg_s3_bucket("f".into());
    let first = form_draft(ui);
    ui.set_cfg_s3_bucket("g".into());
    form.end(form_draft(ui)).expect("saved");
    form.end(first).expect("nothing left to do");
    assert_eq!(form.live().s3_bucket, "g");
    assert!(!crate::settings::form_edited(ui));
    // at once
    for to in ["h", "i", "j"] {
        ui.set_cfg_s3_bucket(to.into());
        ui.invoke_save_settings();
    }
    assert_eq!(form.settled().s3_bucket, "j");
}

/// What is changed elsewhere during a save comes into the form after it, and
/// the save stays the window's own.
#[test]
fn a_reload_during_a_save_waits_for_its_end() {
    let form = Form::open(json!({ "s3_bucket": "a", "s3_access_key": "one" }));
    let ui = &form.node.ui;
    ui.set_cfg_s3_bucket("b".into());
    let first = form_draft(ui);
    ui.set_cfg_s3_bucket("a".into());
    form.patch(json!({ "s3_access_key": "two" }));
    form.follow();
    ui.set_cfg_s3_bucket("c".into());
    form.end(first).expect("saved");
    form.follow();
    form.save(|s| s.s3_bucket == "c" && s.s3_access_key == "two");
    form.follow();
    assert_eq!(ui.get_cfg_s3_access(), "two");
    // also after one that fails
    let port = ui.get_cfg_mcp_port();
    ui.set_cfg_mcp_port(0);
    let bad = form_draft(ui);
    ui.set_cfg_mcp_port(port);
    form.patch(json!({ "s3_access_key": "three" }));
    form.follow();
    form.end(bad).expect_err("no port");
    form.follow();
    assert_eq!(ui.get_cfg_s3_access(), "three");
}

/// Discarding does not stop a save that is out: the form shows it afterwards.
#[test]
fn a_form_discarded_during_a_save_shows_what_was_saved() {
    let form = Form::open(json!({ "s3_bucket": "a" }));
    let ui = &form.node.ui;
    for typed in [None, Some("c")] {
        let old = form.live();
        ui.set_cfg_s3_bucket("b".into());
        let first = form_draft(ui);
        apply_settings_fields(ui, &old);
        if let Some(typed) = typed {
            ui.set_cfg_s3_bucket(typed.into());
        }
        form.end(first).expect("saved");
        form.follow();
        assert_eq!(ui.get_cfg_s3_bucket(), typed.unwrap_or("b"));
        form.save(|s| s.s3_bucket == typed.unwrap_or("b"));
        form.patch(json!({ "s3_bucket": "a" }));
        form.follow();
        assert_eq!(ui.get_cfg_s3_bucket(), "a");
    }
}

/// The save behind the plaintext question is one like the others.
#[test]
fn a_save_behind_the_plaintext_question_ends_too() {
    let form = Form::open(json!({ "s3_bucket": "a" }));
    let ui = &form.node.ui;
    let url = "http://s3.example.org:9000";
    ui.set_cfg_s3_endpoint(url.into());
    ui.invoke_save_settings();
    assert_eq!(ui.get_cfg_s3_pt_url(), url, "it asks");
    ui.invoke_s3_plaintext_confirmed("no address".into(), 1);
    assert_ne!(form.settled().s3_endpoint, url, "refused");
    ui.invoke_s3_plaintext_confirmed(url.into(), 1);
    ui.set_cfg_s3_bucket("b".into());
    assert_eq!(form.settled().s3_endpoint, url);
    form.follow();
    form.save(|s| s.s3_bucket == "b");
}

#[test]
fn a_save_that_fails_moves_nothing() {
    let form = Form::open(json!({ "consulate_rest": true, "s3_bucket": "a" }));
    let ui = &form.node.ui;
    ui.set_cfg_s3_bucket("b".into());
    let port = ui.get_cfg_mcp_port();
    ui.set_cfg_mcp_port(ui.get_cfg_consulate_port());
    form.rt.block_on(save_draft(&form.node.w, &form_draft(ui))).expect_err("the port is taken");
    ui.set_cfg_mcp_port(port);
    assert!(crate::settings::form_edited(ui));
    form.patch(json!({ "s3_bucket": "theirs" }));
    form.rt.block_on(save_draft(&form.node.w, &form_draft(ui))).expect_err("both changed it");
    assert_eq!(form.live().s3_bucket, "theirs");
}

/// The spaces around a wake command are no edit.
#[test]
fn a_command_typed_with_spaces_is_saved_and_done() {
    let form = Form::open(json!({ "consulate_check": false }));
    let ui = &form.node.ui;
    ui.set_cfg_poke_wake(" /srv/wake.sh ".into());
    form.save(|s| s.poke_wake_command == "/srv/wake.sh");
    crate::settings::form_is_due(ui, &form.live());
    assert!(!crate::settings::form_edited(ui));
    form.patch(json!({ "consulate_check": true, "poke_wake_command": " stored so " }));
    assert!(crate::settings::form_is_due(ui, &form.live()));
    apply_settings_fields(ui, &form.live());
    assert!(!crate::settings::form_edited(ui));
}
