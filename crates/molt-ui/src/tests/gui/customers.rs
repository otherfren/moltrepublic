// SPDX-License-Identifier: GPL-3.0-or-later
//! The Customers pane, headless. The engine's answers are handed in.

use super::super::customers::{bots, customer, event, landed, reply, view};
use super::consulate::backend;
use super::*;
use crate::actions::customers as pane;
use crate::Customers;

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

pub(super) fn screen() -> (AppWindow, Shown) {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "consulate".into(), gated: true, ..SurfaceTab::default() }])));
    ui.set_selected_surface("consulate".into());
    ui.set_selected_view("customers".into());
    pane::wire_local(&ui);
    // each test its own state, whichever thread it gets
    pane::enter_workspace(&ui, "other");
    pane::enter_workspace(&ui, "w");
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

#[test]
fn a_chosen_customer_stays_through_an_update() {
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    let list = || vec![customer(1, "Ann"), customer(2, "Bea")];
    pane::land(&ui, &pane::ask(), landed(list(), None));
    assert_eq!((g.get_empty(), g.get_rows().row_count(), g.get_present()), (0, 2, false));
    let id = customer(1, "").customer;
    g.invoke_select(id.as_str().into());
    let one = |text: &str| view(vec![event(1, 10, Some(text))], vec![reply(1, 20, "hello")]);
    pane::land(&ui, &pane::ask(), landed(list(), Some(one("a question"))));
    g.set_talk_y(-3.0);
    let was = g.get_entries().row_data(0).expect("the message").bodies;
    pane::land(&ui, &pane::ask(), landed(list(), Some(one("asked again"))));
    settle();
    let now = g.get_entries().row_data(0).expect("the message").bodies;
    assert_eq!(now, was, "patched in place");
    assert_eq!(now.row_data(0).expect("a content").text.as_str(), "asked again");
    assert_eq!((g.get_selected().as_str(), g.get_talk_y()), (id.as_str(), -3.0));
}

#[test]
fn another_republic_sees_none_of_it() {
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    pane::land(&ui, &pane::ask(), landed(vec![customer(1, "Ann")], None));
    g.invoke_select(customer(1, "").customer.as_str().into());
    g.set_search("ann".into());
    let late = pane::ask();
    pane::enter_workspace(&ui, "next");
    assert_eq!((g.get_rows().row_count(), g.get_selected().as_str(), g.get_search().as_str()), (0, "", ""));
    pane::land(&ui, &late, landed(vec![customer(1, "Ann")], None));
    assert_eq!(g.get_rows().row_count(), 0, "a late answer of the one before");
}

#[test]
fn one_bot_needs_no_filter() {
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    let two = crate::customers::Views { bots: Some(bots(&["Desk", "Shop"])), list: Some(vec![customer(1, "Ann")]), synced: true, one: None };
    pane::land(&ui, &pane::ask(), two);
    assert_eq!(g.get_bot_names().iter().map(|n| n.to_string()).collect::<Vec<_>>(), ["All bots", "Desk", "Shop"]);
    g.set_bot_index(2);
    g.invoke_asked();
    assert_eq!(pane::with(|st| st.question.bot.clone()), Some(format!("{:016x}", 0xb2)));
    assert_eq!((g.get_bot_index(), g.get_empty()), (2, 1), "it is read anew");
}

/// One customer with a question that waits, chosen.
pub(super) fn chosen(ui: &AppWindow) -> String {
    let id = customer(1, "").customer;
    let list = || vec![customer(1, "Ann")];
    pane::land(ui, &pane::ask(), landed(list(), None));
    ui.global::<Customers>().invoke_select(id.as_str().into());
    pane::land(ui, &pane::ask(), landed(list(), Some(view(vec![event(1, 10, Some("a question"))], Vec::new()))));
    settle();
    id
}

#[test]
fn reply_approval_only_points_to_reply_for_an_outdated_draft() {
    let (ui, _shown) = screen();
    chosen(&ui);
    let cases = [
        ("comparing the store", "Speicher wird abgeglichen"),
        ("waiting for other members' lists", "Listen anderer Mitglieder fehlen noch"),
        ("draft out of date - create a new draft", "Entwurf veraltet - neuen Entwurf erstellen"),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (lang, prefix, route) in [(0, "vote not signed", "Customers › Reply"), (1, "Stimme nicht signiert", "Kunden › Antworten")] {
        ui.set_lang_index(lang);
        apply_strings(&ui, lang);
        for (i, (en, de)) in cases.iter().enumerate() {
            let error = molt_core::MoltError::CannotSign(format!("consulate: {en}"));
            crate::actions::org::refusal_toast(&ui, Err(error));
            got.push(ui.get_toast_text().to_string());
            let hint = if i == 2 { format!(" ({route})") } else { String::new() };
            let why = if lang == 1 { de } else { en };
            want.push(format!("⚠ {prefix}: {why}{hint}"));
        }
    }
    assert_eq!(got, want);
}

/// Each dialog becomes the command an agent would send.
#[test]
fn a_dialog_is_the_command() {
    use molt_core::consulate::bots::{CustomerLimits, CustomerState};
    use molt_core::consulate::desk::Answers;
    use molt_core::Command as C;
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    let customer = chosen(&ui);
    g.invoke_tick("e1".into(), "d1".into());
    assert_eq!(g.get_ticked(), 1);
    let set = |state| C::ConsulateCustomerSet { customer: customer.clone(), state: Some(state), limits: None };
    let limits = CustomerLimits { bytes: Some(2_000), ..CustomerLimits::default() };
    let closes = vec![Answers { event: "e1".into(), digest: Some("d1".into()) }];
    let want = [
        (1, C::ConsulateReply { customer: customer.clone(), closes, text: Some("said".into()), files: vec![], valid_secs: Some(604_800) }),
        (2, C::ConsulateNote { customer: customer.clone(), text: "said".into() }),
        (3, C::ConsulateHold { customer: customer.clone(), secs: 86_400 }),
        (4, set(CustomerState::Blocked)),
        (5, set(CustomerState::Active)),
        (6, set(CustomerState::Ended)),
        (7, C::ConsulateCustomerSet { customer: customer.clone(), state: None, limits: Some(limits) }),
        (8, C::ConsulateDiscard { request: "e1".into() }),
        (10, C::ConsulateHold { customer: customer.clone(), secs: 0 }),
    ];
    for (form, cmd) in want {
        g.invoke_open_form(form, "e1".into());
        assert_eq!(g.get_form(), form);
        if form <= 2 {
            g.set_form_text("said".into());
        } else if form == 7 {
            g.set_form_bytes("2000".into());
        }
        assert_eq!(format!("{:?}", pane::form_command(&ui)), format!("{:?}", Ok::<_, ()>(cmd)));
        g.invoke_close_form();
        assert_eq!((g.get_form(), g.get_form_text().as_str()), (0, ""));
    }
    for (form, number) in [(1, "0"), (3, ""), (3, "x")] {
        g.invoke_open_form(form, "".into());
        g.set_form_text("said".into());
        g.set_form_number(number.into());
        assert!(pane::form_command(&ui).is_err(), "{form} {number}");
        g.invoke_close_form();
    }
}

/// A refusal keeps what was typed, a success closes and forgets the ticks, and
/// another republic closes all of it.
#[test]
fn an_answer_closes_only_what_asked() {
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    chosen(&ui);
    g.invoke_tick("e1".into(), "d1".into());
    g.invoke_open_form(1, "".into());
    g.set_form_text("said".into());
    let cmd = pane::form_command(&ui).expect("a command");
    let out = pane::sending(&ui).expect("out");
    assert!(g.get_busy() && pane::sending(&ui).is_none(), "one at a time");
    pane::settled(&ui, &out, &cmd, Err(molt_core::MoltError::BadPayload("no".into())));
    assert_eq!((g.get_form(), g.get_form_text().as_str(), g.get_busy(), g.get_ticked()), (1, "said", false, 1));
    let out = pane::sending(&ui).expect("out");
    pane::settled(&ui, &out, &cmd, Ok(molt_core::Reply::Ack));
    assert_eq!((g.get_form(), g.get_ticked()), (0, 0));
    g.invoke_open_form(2, "".into());
    let out = pane::sending(&ui).expect("out");
    pane::enter_workspace(&ui, "next");
    assert_eq!((g.get_form(), g.get_busy()), (0, false));
    pane::settled(&ui, &out, &cmd, Ok(molt_core::Reply::Ack));
    assert_eq!(g.get_form(), 0);
}

/// What a customer wrote is marked as from outside; what a member wrote is not.
#[cfg(feature = "live-preview")]
#[test]
fn a_message_is_marked_as_from_outside() {
    use i_slint_backend_testing::ElementHandle as Handle;
    let (ui, _shown) = screen();
    let g = ui.global::<Customers>();
    let list = || vec![customer(1, "Ann"), customer(2, "Bea")];
    pane::land(&ui, &pane::ask(), landed(list(), None));
    settle();
    let row = Handle::find_by_accessible_label(&ui, "Ann").next().expect("in the list");
    row.invoke_accessible_default_action();
    assert_eq!(g.get_selected().as_str(), customer(1, "").customer);
    pane::land(&ui, &pane::ask(), landed(list(), Some(view(vec![event(1, 10, Some("a question"))], vec![reply(1, 20, "an answer")]))));
    settle();
    let left = |text: &str| Handle::find_by_accessible_label(&ui, text).next().unwrap_or_else(|| panic!("{text}")).absolute_position().x;
    assert!(left("a question") < left("an answer"));
    // two rows, the head and the message
    assert_eq!(Handle::find_by_accessible_label(&ui, "External content").count(), 4);
}
