// SPDX-License-Identifier: GPL-3.0-or-later
//! What is under the pointer or in a field is replaced meanwhile: a press
//! counts only for what it went down on, undo only for the text it belongs to.

use super::keyboard::{card, counter, surface, wait, window};
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Handle};
use slint::platform::Key;

fn labeled(ui: &AppWindow, label: &str) -> Handle {
    Handle::find_by_accessible_label(ui, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button)).expect(label)
}

#[test]
fn a_mouse_press_votes_only_on_the_proposal_it_went_down_on() {
    let (ui, _shown) = window(AppScreen::Main, (1200, 800));
    let rows = surface(&ui, "organization", "pending", vec![card(1)]);
    let (votes, v) = counter();
    let (a, d) = (v.clone(), v);
    ui.on_approve(move |id| a.set(id as u32));
    ui.on_decline(move |id| d.set(id as u32));
    for label in ["Approve", "Decline"] {
        rows.set_row_data(0, card(1));
        wait(40);
        let at = button(&ui, &labeled(&ui, label), true);
        rows.set_row_data(0, card(2));
        wait(40);
        button_at(&ui, at, false);
        assert_eq!(votes.get(), 0, "{label}");
        click(&ui, &labeled(&ui, label));
        assert_eq!(votes.replace(0), 2, "{label}: a whole press counts");
    }
}

/// Another entry comes under the pointer.
#[test]
fn a_mouse_press_picks_only_the_entry_it_went_down_on() {
    let (ui, _shown) = window(AppScreen::Settings, (1400, 1000));
    let keys = Rc::new(VecModel::from(vec!["All keys".into(), "a".into(), "b".into()]));
    ui.set_screen(AppScreen::Main);
    surface(&ui, "consulate", "requests", vec![]);
    let g = ui.global::<crate::Consulate>();
    g.set_key_names(ModelRc::from(keys.clone()));
    g.set_key_index(0);
    wait(300);
    let row = |l: &str| Handle::find_by_accessible_label(&ui, l).find(|e| e.accessible_role() == Some(AccessibleRole::ListItem)).expect(l);
    let drop = Handle::find_by_element_type_name(&ui, "AppDropdown").find(|e| e.accessible_value().as_deref() == Some("All keys")).expect("the keys");
    // a popup's elements say where they are in the popup
    let at = |l: &str| {
        let (d, r) = (drop.absolute_position(), row(l));
        slint::LogicalPosition::new(d.x + 20.0, d.y + drop.size().height + 2.0 + r.absolute_position().y + r.size().height / 2.0)
    };
    drop.invoke_accessible_expand_action();
    wait(40);
    let at_a = at("a");
    button_at(&ui, at_a, true);
    wait(150);
    keys.set_row_data(1, "new".into());
    keys.set_row_data(2, "a".into());
    wait(40);
    button_at(&ui, at_a, false);
    assert_eq!(g.get_key_index(), 0);
    // any click closes the list
    drop.invoke_accessible_expand_action();
    wait(40);
    let at_a = at("a");
    button_at(&ui, at_a, true);
    button_at(&ui, at_a, false);
    assert_eq!(g.get_key_index(), 2);
}

/// More entries than the window is high: they scroll, and the marked one
/// is in sight.
#[test]
fn a_long_list_scrolls_inside_the_window() {
    let (ui, _shown) = window(AppScreen::Main, (1000, 500));
    surface(&ui, "consulate", "requests", vec![]);
    let g = ui.global::<crate::Consulate>();
    let names: Vec<slint::SharedString> = std::iter::once("All keys".to_string()).chain((1..60).map(|n| format!("key {n}"))).map(Into::into).collect();
    g.set_key_names(ModelRc::new(VecModel::from(names)));
    wait(300);
    Handle::find_by_element_type_name(&ui, "AppDropdown").find(|e| e.accessible_value().as_deref() == Some("All keys")).expect("the keys").invoke_accessible_expand_action();
    wait(40);
    let seen = |l: &str| {
        Handle::find_by_accessible_label(&ui, l)
            .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
            .is_some_and(|e| e.absolute_position().y >= 0.0 && e.absolute_position().y + e.size().height <= 500.0)
    };
    assert!(seen("key 3"));
    (0..59).for_each(|_| press(&ui, Key::DownArrow));
    wait(40);
    assert!(seen("key 59"));
    press(&ui, Key::Return);
    wait(40);
    assert_eq!(g.get_key_index(), 59);
}

/// A row is patched in place: a TouchArea that acts on its id is a `Press`.
#[test]
fn every_click_on_an_id_is_a_press() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../molt-ui-window/ui");
    let mut bare = Vec::new();
    for f in std::fs::read_dir(dir).expect("ui").map(|f| f.expect("file").path()).filter(|p| p.extension().is_some_and(|e| e == "slint")) {
        let src = std::fs::read_to_string(&f).expect("read");
        let lines: Vec<&str> = src.lines().collect();
        for (i, l) in lines.iter().enumerate().filter(|(_, l)| l.contains("TouchArea {")) {
            let indent = |l: &str| l.len() - l.trim_start().len();
            let body = lines[i + 1..].iter().take_while(|x| x.trim().is_empty() || indent(x) > indent(l)).copied().collect::<Vec<_>>().join(" ");
            let Some(act) = body.split("clicked =>").nth(1) else { continue };
            if [".id)", ".id;", ".key)", ".path)", ".seq;", ".checksum)", ".txid", ".target)", ".name)"].iter().any(|k| act.contains(k)) {
                bare.push(format!("{}:{}", f.file_name().expect("name").to_string_lossy(), i + 1));
            }
        }
    }
    assert!(bare.is_empty(), "{bare:?}");
}

fn filter() -> (AppWindow, Shown) {
    let (ui, shown) = window(AppScreen::Main, (1200, 800));
    surface(&ui, "files", "uploads", vec![]);
    wait(300);
    let field = Handle::find_by_element_id(&ui, "AppWindow::ou-filter-in").find(|e| e.size().height > 0.0).expect("the filter");
    click(&ui, &field);
    wait(40);
    (ui, shown)
}

fn write(ui: &AppWindow, text: &str) {
    text.chars().for_each(|c| type_char(ui, &c.to_string()));
}

/// Slint keeps the undo steps and applies them to whatever stands there.
#[test]
fn undo_never_reaches_past_a_replaced_text() {
    let (ui, _shown) = filter();
    let draft = || ui.get_ou_filter().to_string();
    write(&ui, "first");
    assert_eq!(draft(), "first");
    for new in ["", "x", "another one"] {
        ui.set_ou_filter(new.into());
        // at once, and after the field had time
        chord(&ui, false, "z");
        assert_eq!(draft(), new);
        wait(60);
        chord(&ui, false, "z");
        chord(&ui, true, "Z");
        assert_eq!(draft(), new);
        press(&ui, Key::End);
        write(&ui, "!");
        assert_eq!(draft(), format!("{new}!"), "it still has the focus");
        chord(&ui, false, "z");
        assert_eq!(draft(), new, "its own step");
        chord(&ui, false, "z");
        assert_eq!(draft(), new);
        write(&ui, "again");
    }
}

#[test]
fn undo_and_redo_work_inside_one_text() {
    let (ui, _shown) = filter();
    let draft = || ui.get_ou_filter().to_string();
    write(&ui, "one");
    chord(&ui, false, "a");
    press(&ui, Key::Backspace);
    assert_eq!(draft(), "");
    chord(&ui, false, "z");
    assert_eq!(draft(), "one");
    chord(&ui, true, "Z");
    assert_eq!(draft(), "");
    chord(&ui, false, "z");
    wait(60);
    chord(&ui, false, "z");
    assert_eq!(draft(), "");
    // Slint keeps the redo steps over an edit
    write(&ui, "2");
    chord(&ui, true, "Z");
    assert_eq!(draft(), "2");
}

/// The fields built on it: a search the program clears, an editor that gets
/// another document.
#[test]
fn undo_stays_in_the_document_of_the_editor() {
    let (ui, _shown) = window(AppScreen::Main, (1200, 800));
    let g = ui.global::<WikiState>();
    surface(&ui, "memory", "brain", vec![]);
    g.set_doc_open(true);
    g.set_raw("page a".into());
    g.set_editing(true);
    wait(300);
    write(&ui, "secret");
    assert!(g.get_raw().contains("secret"), "{}", g.get_raw());
    g.set_raw("b".into());
    chord(&ui, false, "z");
    wait(60);
    chord(&ui, false, "z");
    assert_eq!(g.get_raw().as_str(), "b");
    write(&ui, "c");
    chord(&ui, false, "z");
    assert_eq!(g.get_raw().as_str(), "b");
}

/// Both drafts say the same, so the text never changes.
#[test]
fn undo_stays_in_the_channel_and_the_document() {
    let (ui, _shown) = window(AppScreen::Main, (1200, 800));
    surface(&ui, "chat", "today", vec![]);
    wait(300);
    let field = Handle::find_by_element_id(&ui, "AppWindow::chat-in").next().expect("the chat field");
    click(&ui, &field);
    wait(40);
    write(&ui, "a");
    press(&ui, Key::Backspace);
    ui.set_selected_channel("topic:x".into());
    chord(&ui, false, "z");
    assert_eq!(ui.get_chat_draft(), "");
    write(&ui, "b");
    assert_eq!(ui.get_chat_draft(), "b", "it still has the focus");

    let g = ui.global::<WikiState>();
    surface(&ui, "memory", "brain", vec![]);
    g.set_doc_open(true);
    g.set_doc_path("a.md".into());
    g.set_raw("same".into());
    g.set_editing(true);
    wait(300);
    write(&ui, "x");
    press(&ui, Key::Backspace);
    assert_eq!(g.get_raw(), "same");
    g.set_doc_path("b.md".into());
    chord(&ui, false, "z");
    assert_eq!(g.get_raw(), "same");
}
