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

fn screen() -> (AppWindow, Shown) {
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
