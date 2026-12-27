// SPDX-License-Identifier: GPL-3.0-or-later
//! The Bots pane, headless. The engine's answers are handed in.

use molt_core::consulate::bots::{BotState, CustomerLimits, Machine};
use molt_core::consulate::KeyText;
use molt_core::{Command as C, MoltError, Reply};

use super::super::bots::{views, INVITE, KEY};
use super::super::customers::BOT;
use super::consulate::backend;
use super::*;
use crate::actions::bots as pane;
use crate::Bots;

fn screen() -> (AppWindow, Shown) {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "consulate".into(), gated: true, ..SurfaceTab::default() }])));
    ui.set_selected_surface("consulate".into());
    ui.set_selected_view("bots".into());
    pane::wire_local(&ui);
    // each test its own state, whichever thread it gets
    pane::with(|st| st.codes.clear());
    pane::enter_workspace(&ui, "other");
    pane::enter_workspace(&ui, "w");
    let shown = show_headless(&ui);
    pane::land(&ui, &pane::ask(), views());
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
    (ui, shown)
}

/// Each dialog becomes the command an agent would send.
#[test]
fn a_dialog_is_the_command() {
    let (ui, _shown) = screen();
    let g = ui.global::<Bots>();
    let pk = "0b".repeat(32);
    let machine = Some(Machine { key: KEY.into(), pk: pk.clone() });
    let edit = |name: Option<&str>, state, machine| C::ConsulateBotEdit { bot: BOT.into(), name: name.map(Into::into), state, machine };
    let limits = CustomerLimits { bytes: Some(5_000_000), ..CustomerLimits::default() };
    let want = [
        (1, C::ConsulateBotCreate { provider: "telegram".into(), account: "1234567890".into(), name: "Post".into(), machine: machine.clone() }),
        (2, edit(Some("Post"), None, None)),
        (3, edit(None, None, machine)),
        (4, edit(None, Some(BotState::Paused), None)),
        (5, edit(None, Some(BotState::On), None)),
        (6, edit(None, Some(BotState::Ended), None)),
        (7, C::ConsulateInviteCreate { bot: BOT.into(), valid_secs: Some(604_800), second_vote: true, limits }),
        (8, C::ConsulateInviteEnd { invite: INVITE.into() }),
        (9, C::ConsulateCustomersAdd { bot: BOT.into(), addresses: vec!["ann@example.org".into(), "bea@example.org".into(), "cleo@example.org".into()], people: vec![] }),
        (10, C::ConsulateCustomersAdd { bot: BOT.into(), addresses: vec![], people: vec!["0c Ann, Example".into(), "".into(), "0d Bea".into()] }),
        (11, C::ConsulateCustomersImport { bot: BOT.into(), path: "/tmp/customers.json".into() }),
    ];
    for (form, cmd) in want {
        g.invoke_open_form(form, match form { 1 => "", 8 => INVITE, _ => BOT }.into());
        assert_eq!(g.get_form(), form);
        if form <= 2 {
            g.set_form_name("Post".into());
        }
        if form == 1 {
            assert_eq!(g.get_form_providers().iter().collect::<Vec<_>>(), ["Telegram"], "what a released bridge runs");
            g.set_form_account(" 1234567890".into());
            g.set_form_key(1);
        }
        if matches!(form, 1 | 3) {
            g.set_form_pk(pk.as_str().into());
        }
        if form == 9 {
            g.set_form_addresses(" ann@example.org\r\nbea@example.org; cleo@example.org,\n".into());
        }
        if form == 10 {
            g.set_form_addresses("0c Ann, Example\r\n\n0d Bea\n".into());
        }
        if form == 11 {
            g.set_form_path(" /tmp/customers.json".into());
        }
        if form == 7 {
            g.set_form_second(true);
            g.set_form_bytes("5000000".into());
        }
        assert_eq!(format!("{:?}", pane::form_command(&g)), format!("{:?}", Ok::<_, ()>(cmd)));
        g.invoke_close_form();
        assert_eq!((g.get_form(), g.get_form_name().as_str(), g.get_form_addresses().as_str(), g.get_form_path().as_str()), (0, "", "", ""));
    }
    g.invoke_open_form(1, "".into());
    g.set_form_name("Post".into());
    g.set_form_account("1".into());
    assert!(matches!(pane::form_command(&g), Ok(C::ConsulateBotCreate { machine: None, .. })), "the bridge can follow later");
}

/// A Teams bot is named by its organisation and its app; every seat knows the
/// messenger, the dialog offers it once a bridge runs it.
#[test]
fn a_teams_bot_is_its_tenant_and_its_app() {
    let (ui, _shown) = screen();
    let g = ui.global::<Bots>();
    g.invoke_open_form(1, "".into());
    let all: Vec<slint::SharedString> = crate::bots::PROVIDERS.iter().map(|p| p.1.into()).collect();
    g.set_form_providers(ModelRc::new(VecModel::from(all)));
    g.set_form_name("Desk".into());
    let fields = |n: usize| {
        #[cfg(feature = "live-preview")]
        {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            assert_eq!(i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppField").count(), n);
        }
        #[cfg(not(feature = "live-preview"))]
        let _ = n;
    };
    fields(2);
    g.set_form_provider(2);
    fields(3);
    let (tenant, app) = ("0a0a0a0a-0000-4000-8000-000000000001", "0b0b0b0b-0000-4000-8000-000000000002");
    g.set_form_tenant(format!(" {}\n", tenant.to_uppercase()).into());
    g.set_form_account(format!("{app} ").into());
    let Ok(C::ConsulateBotCreate { provider, account, .. }) = pane::form_command(&g) else { panic!("a command") };
    assert_eq!((provider.as_str(), account), ("teams", format!("{tenant}/{app}")));
    g.invoke_close_form();
    assert_eq!(g.get_form_tenant().as_str(), "");
}

/// A code is shown until its dialog is closed, one at a time, and in its own
/// republic only.
#[test]
fn a_code_waits_for_its_republic() {
    let (ui, _shown) = screen();
    let g = ui.global::<Bots>();
    assert_eq!(pane::revealing(INVITE).as_deref(), Some("w"));
    assert!(pane::revealing(INVITE).is_none(), "one is on its way");
    pane::show_code(&ui, "w", Err(MoltError::BadPayload("no".into())));
    assert!(pane::revealing(INVITE).is_some(), "a refusal lets one ask again");
    pane::enter_workspace(&ui, "next");
    pane::show_code(&ui, "w", Ok(Reply::ConsulateInvite { bot: BOT.into(), secret: KeyText("invented-code".into()) }));
    assert_eq!(g.get_code().as_str(), "");
    pane::enter_workspace(&ui, "w");
    assert_eq!(g.get_code().as_str(), "invented-code");
    assert!(pane::revealing(INVITE).is_none(), "one to copy first");
    g.invoke_close_code();
    assert_eq!(g.get_code().as_str(), "");
}

/// The key dialog a bridge needs suggests room for files.
#[test]
fn a_bridges_key_has_room_for_files() {
    let (ui, _shown) = screen();
    crate::actions::consulate::wire_local(&ui);
    ui.global::<Bots>().invoke_new_key();
    let c = ui.global::<crate::Consulate>();
    assert_eq!((c.get_form(), c.get_form_bytes().as_str(), c.get_form_desc().as_str()), (1, "5000000", "Bot bridge"));
    c.invoke_close_form();
    // the same for a key that has too little
    ui.global::<Bots>().invoke_raise(KEY.into());
    assert_eq!((c.get_form(), c.get_form_key().as_str(), c.get_form_bytes().as_str()), (2, KEY, "5000000"));
    c.invoke_close_form();
}

/// Without the voted feature there is neither view.
#[test]
fn the_views_come_with_the_feature() {
    let (ui, _shown) = screen();
    let mut b = super::consulate::bundle(0, "w");
    let views = |b: &SurfacesBundle| {
        crate::mirror::apply_surfaces(&ui, b);
        let tab = ui.get_surfaces().iter().find(|s| s.key == "consulate").expect("a tab");
        tab.views.iter().map(|v| v.key.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(views(&b), ["requests", "keys", "proposals"]);
    b.org_stats.features = vec![molt_core::chain::CONSULATE_BOTS_FEATURE.into()];
    b.customers_open = 3;
    assert_eq!(views(&b), ["requests", "customers", "bots", "keys", "proposals"]);
    let g = ui.global::<crate::Customers>();
    assert_eq!((g.get_open(), g.get_open_line().as_str()), (3, "Customers: 3 open"));
}

/// Who cannot read the list is named before the vote on it.
#[test]
fn the_dialog_names_the_seats_that_are_too_old() {
    let (ui, _shown) = screen();
    let g = ui.global::<Bots>();
    let mut v = views();
    let b = &mut v.bots.as_mut().expect("bots").bots[0];
    (b.provider, b.too_old_for_lists) = ("teams".into(), vec!["bea".into(), "cy".into()]);
    pane::land(&ui, &pane::ask(), v);
    g.invoke_open_form(10, BOT.into());
    assert_eq!(g.get_form_warning(), "Too old to read the list, no vote from: bea, cy");
    g.invoke_close_form();
    g.invoke_open_form(2, BOT.into());
    assert_eq!(g.get_form_warning(), "");
}
