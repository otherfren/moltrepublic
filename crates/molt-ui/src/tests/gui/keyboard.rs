// SPDX-License-Identifier: GPL-3.0-or-later
//! **The shared controls from the keyboard.** Tab stops at buttons,
//! checks, dropdowns and grips and shows it; what the keys did before
//! (text fields, dialogs, Escape) stays.

use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Handle};
use slint::platform::Key;

fn window(screen: AppScreen, size: (u32, u32)) -> (AppWindow, Shown) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(size.0, size.1));
    ui.set_screen(screen);
    let shown = show_headless(&ui);
    wait(300);
    (ui, shown)
}

/// In frames: a timer and what it changes need more than one.
fn wait(ms: u64) {
    for _ in 0..ms / 20 {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }
}

/// The box of the one visible focus ring.
fn ring(ui: &AppWindow) -> Option<(f32, f32, f32, f32)> {
    let all: Vec<_> = Handle::find_by_element_id(ui, "KeyStop::key-ring").collect();
    assert!(all.len() <= 1, "one focus, one ring");
    all.first().map(|r| (r.absolute_position().x, r.absolute_position().y, r.size().width, r.size().height))
}

/// The control of `role` called `label` that carries the ring.
pub(super) fn ringed(ui: &AppWindow, role: AccessibleRole, label: &str) -> bool {
    let Some((x, y, w, h)) = ring(ui) else { return false };
    Handle::find_by_accessible_label(ui, label).any(|e| {
        let (p, s) = (e.absolute_position(), e.size());
        e.accessible_role() == Some(role) && x >= p.x - 1.0 && y >= p.y - 1.0 && x + w <= p.x + s.width + 1.0 && y + h <= p.y + s.height + 1.0
    })
}

pub(super) fn tab_to(ui: &AppWindow, role: AccessibleRole, label: &str) {
    for _ in 0..80 {
        press(ui, Key::Tab);
        if ringed(ui, role, label) {
            return;
        }
    }
    panic!("Tab never reaches {role:?} {label}");
}

fn asking(ui: &AppWindow) -> bool {
    Handle::find_by_element_id(ui, "ConfirmModal::cm-card").next().is_some()
}

fn held_key(ui: &AppWindow, key: Key) {
    let text = slint::SharedString::from(key);
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: text.clone() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
}

fn main_nav() -> (AppWindow, Shown) {
    let (ui, shown) = window(AppScreen::Main, (1200, 800));
    ui.set_selected_surface("chat".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "chat".into(), name: "Chat".into(), ..SurfaceTab::default() }])));
    wait(300);
    (ui, shown)
}

#[test]
fn a_button_takes_the_focus_by_tab_and_acts_on_enter_and_space() {
    let (ui, _shown) = main_nav();
    assert!(ring(&ui).is_none(), "no ring before the keyboard is used");
    for key in [slint::SharedString::from(Key::Return), " ".into()] {
        tab_to(&ui, AccessibleRole::Button, "Close workspace");
        type_char(&ui, &key);
        wait(20);
        assert!(asking(&ui));
        wait(20);
        press(&ui, Key::Escape);
        wait(20);
        assert!(!asking(&ui));
    }
}

#[test]
fn a_held_enter_opens_a_dialog_and_does_not_confirm_it() {
    let (ui, _shown) = main_nav();
    let closed = Rc::new(RefCell::new(0));
    let c = closed.clone();
    ui.on_close_workspace(move || *c.borrow_mut() += 1);
    tab_to(&ui, AccessibleRole::Button, "Close workspace");
    let text = slint::SharedString::from(Key::Return);
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    wait(20);
    for _ in 0..5 {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: text.clone() });
        wait(20);
    }
    assert!(asking(&ui), "still asking");
    assert_eq!(*closed.borrow(), 0);
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    press(&ui, Key::Return);
    assert_eq!(*closed.borrow(), 1, "a new Enter confirms");
}

#[test]
fn a_disabled_button_is_skipped() {
    let (ui, _shown) = window(AppScreen::Main, (1200, 800));
    ui.set_backup_modal_open(true);
    wait(20);
    let dead: Vec<_> = Handle::find_by_element_type_name(&ui, "AppButton")
        .filter(|b| b.accessible_enabled() == Some(false))
        .filter_map(|b| b.accessible_label())
        .collect();
    assert!(!dead.is_empty(), "nothing typed: the confirm rests");
    for _ in 0..12 {
        press(&ui, Key::Tab);
        for label in &dead {
            assert!(!ringed(&ui, AccessibleRole::Button, label), "{label}");
        }
    }
}

/// Both directions, more steps than any dialog has stops.
#[test]
fn tab_never_leaves_an_open_dialog() {
    let (ui, _shown) = main_nav();
    type Raise = fn(&AppWindow, bool);
    let open: [(&str, Raise); 4] = [
        ("quit", AppWindow::set_confirm_quit_open),
        ("backup", AppWindow::set_backup_modal_open),
        ("export", AppWindow::set_mem_export_open),
        ("skill", AppWindow::set_skill_open),
    ];
    for (what, set) in open {
        // the button behind held the focus
        tab_to(&ui, AccessibleRole::Button, "Close workspace");
        set(&ui, true);
        wait(20);
        let card = Handle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().expect("the card");
        let (p, s) = (card.absolute_position(), card.size());
        for back in [false, true] {
            let mut rings = 0;
            for _ in 0..12 {
                if back { back_tab(&ui) } else { press(&ui, Key::Tab) }
                if let Some((x, y, w, h)) = ring(&ui) {
                    rings += 1;
                    assert!(x >= p.x && y >= p.y && x + w <= p.x + s.width && y + h <= p.y + s.height, "{what}: focus behind the dialog");
                }
            }
            assert!(rings >= 2, "{what} back={back}: the buttons take turns, {rings}");
        }
        press(&ui, Key::Escape);
        wait(20);
        assert!(Handle::find_by_element_id(&ui, "ConfirmModal::cm-card").next().is_none(), "{what}: Escape from a button closes");
    }
}

#[test]
fn a_busy_card_keeps_tab_in_front_too() {
    let (ui, _shown) = main_nav();
    ui.set_closing(true);
    wait(20);
    for _ in 0..12 {
        press(&ui, Key::Tab);
        assert!(ring(&ui).is_none(), "it has no button, so nothing takes the focus");
    }
}

#[test]
fn a_dropdown_opens_steps_picks_and_closes_on_keys() {
    let (ui, _shown) = window(AppScreen::Settings, (1400, 900));
    let before = ui.global::<Theme>().get_theme_index();
    tab_to(&ui, AccessibleRole::Combobox, "Theme");
    let rows = || Handle::find_by_accessible_label(&ui, "Brutalism").filter(|e| e.accessible_role() == Some(AccessibleRole::ListItem)).count();
    press(&ui, Key::Return);
    wait(20);
    assert_eq!(rows(), 1, "open");
    press(&ui, Key::DownArrow);
    press(&ui, Key::Escape);
    wait(20);
    assert_eq!(rows(), 0, "Escape closes the list");
    assert_eq!(ui.get_screen(), AppScreen::Settings, "and nothing else");
    assert_eq!(ui.global::<Theme>().get_theme_index(), before, "a marked row is not a choice");
    assert!(ringed(&ui, AccessibleRole::Combobox, "Theme"), "the focus comes back");
    press(&ui, Key::DownArrow);
    wait(20);
    for _ in 0..5 {
        press(&ui, Key::UpArrow);
    }
    press(&ui, Key::DownArrow);
    press(&ui, Key::Return);
    wait(20);
    assert_eq!(rows(), 0);
    assert_eq!(ui.global::<Theme>().get_theme_index(), 1, "the second row");
}

#[test]
fn a_check_flips_on_space_and_says_so() {
    let (ui, _shown) = window(AppScreen::Settings, (1400, 1000));
    let checks = || Handle::find_by_element_type_name(&ui, "AppCheck").filter(|c| c.accessible_enabled() == Some(true)).collect::<Vec<_>>();
    let tab = (0..12).find(|t| {
        ui.set_set_tab(*t);
        wait(20);
        !checks().is_empty()
    });
    assert!(tab.is_some(), "a settings tab with a check");
    let label = checks()[0].accessible_label().expect("label");
    tab_to(&ui, AccessibleRole::Checkbox, &label);
    let on = checks()[0].accessible_checked();
    type_char(&ui, " ");
    assert_ne!(checks()[0].accessible_checked(), on);
    held_key(&ui, Key::Return);
    assert_eq!(checks()[0].accessible_checked(), on, "a held key flips once");
}

#[test]
fn the_sidebar_grip_folds_on_the_keys() {
    let (ui, _shown) = main_nav();
    let open = || Handle::find_by_accessible_label(&ui, "Sidebar").next().expect("the grip").accessible_expanded();
    tab_to(&ui, AccessibleRole::Button, "Sidebar");
    assert_eq!(open(), Some(true));
    press(&ui, Key::LeftArrow);
    assert_eq!(open(), Some(false));
    press(&ui, Key::Return);
    assert_eq!(open(), Some(true));
}

/// Slint drops the focus with the element that held it; Escape must still
/// be heard, and a field somebody took since keeps it.
#[test]
fn a_focused_button_that_goes_away_leaves_escape_working() {
    let (ui, _shown) = main_nav();
    let left = Rc::new(RefCell::new(0));
    let l = left.clone();
    ui.on_navigate(move |_| *l.borrow_mut() += 1);
    tab_to(&ui, AccessibleRole::Button, "Close workspace");
    ui.set_screen(AppScreen::Open);
    wait(500);
    press(&ui, Key::Escape);
    assert_eq!(*left.borrow(), 1, "Escape goes back");

    ui.set_screen(AppScreen::Main);
    wait(300);
    tab_to(&ui, AccessibleRole::Button, "Close workspace");
    ui.set_nt_open(true);
    wait(1000);
    type_char(&ui, "p");
    wait(1000);
    type_char(&ui, "q");
    let field = Handle::find_by_element_type_name(&ui, "TextInput").find(|t| t.accessible_value().is_some_and(|v| v == "pq"));
    assert!(field.is_some(), "the field kept the focus");
}

#[test]
fn a_click_on_a_button_leaves_the_field_its_focus() {
    let (ui, _shown) = window(AppScreen::Main, (1100, 800));
    ui.set_backup_modal_open(true);
    wait(20);
    type_char(&ui, "a");
    let off = Handle::find_by_element_type_name(&ui, "AppButton").find(|b| b.accessible_enabled() == Some(false)).expect("the resting confirm");
    click(&ui, &off);
    type_char(&ui, "b");
    let field = Handle::find_by_element_type_name(&ui, "TextInput").find(|t| t.accessible_value().is_some_and(|v| v == "ab"));
    assert!(field.is_some());
}

fn nav_at(scale_font: f32, size: (u32, u32), view: &str) -> (AppWindow, Shown) {
    let (ui, shown) = window(AppScreen::Main, size);
    apply_strings(&ui, 1);
    ui.global::<Theme>().set_fs_app(scale_font);
    let views = |keys: &[&str]| ModelRc::new(VecModel::from(keys.iter().map(|k| ViewItem { key: (*k).into(), name: format!("view {k}").into(), icon: "📥".into() }).collect::<Vec<_>>()));
    ui.set_surfaces(ModelRc::new(VecModel::from(
        ["organization", "chat", "memory", "quests", "consulate", "diplomacy"]
            .map(|k| SurfaceTab { key: k.into(), name: k.into(), views: views(&["inbox", "outbox", "proposals", "book"]), ..SurfaceTab::default() })
            .to_vec(),
    )));
    ui.set_selected_surface("diplomacy".into());
    ui.set_selected_view(view.into());
    wait(400);
    (ui, shown)
}

#[test]
fn the_active_nav_row_scrolls_into_sight_at_a_large_font() {
    let (ui, _shown) = nav_at(21.0, (990, 600), "book");
    let foot = || Handle::find_by_accessible_label(&ui, "Workspace schließen").find(|e| e.accessible_role() == Some(AccessibleRole::Button)).expect("close").absolute_position().y;
    let row = |name: &str| Handle::find_by_accessible_label(&ui, name).find(|e| e.size().height > 0.0).map(|e| (e.absolute_position().y, e.absolute_position().y + e.size().height));
    let (_, low) = row("view book").expect("the last row is in sight");
    assert!(low <= foot(), "{low}");
    ui.set_selected_surface("organization".into());
    ui.set_selected_view("inbox".into());
    wait(400);
    let (top, _) = row("view inbox").expect("and back up");
    let head = Handle::find_by_element_type_name(&ui, "SurfaceRow").map(|r| r.absolute_position().y).fold(f32::MAX, f32::min);
    assert!(head >= 97.0 && top > head, "with its surface above it: {head} {top}");
}

#[test]
fn the_close_button_holds_its_label_at_every_font() {
    let (ui, _shown) = nav_at(14.0, (1440, 900), "inbox");
    let holds = |font: f32| {
        ui.global::<Theme>().set_fs_app(font);
        wait(100);
        let label = Handle::find_by_element_id(&ui, "AppButton::abtn-label").find(|l| l.accessible_label().is_some_and(|t| t == "Workspace schließen")).expect("label");
        let button = Handle::find_by_accessible_label(&ui, "Workspace schließen").find(|e| e.accessible_role() == Some(AccessibleRole::Button)).expect("close");
        let (l, b) = (label.absolute_position(), button.absolute_position());
        assert!(l.x >= b.x && l.x + label.size().width <= b.x + button.size().width, "{font}: inside sideways");
        assert!(l.y >= b.y && l.y + label.size().height <= b.y + button.size().height, "{font}: and in height");
    };
    for font in [14.0, 21.0, 28.0] {
        holds(font);
    }
}

#[test]
fn consulate_and_diplomacy_have_their_own_icons() {
    let (ui, _shown) = nav_at(14.0, (1440, 900), "inbox");
    let icons: Vec<_> = Handle::find_by_element_id(&ui, "SurfaceRow::sr-emoji").filter_map(|e| e.accessible_label()).collect();
    assert_eq!(icons, ["🏛", "🤝"]);
    assert_eq!(Handle::find_by_element_id(&ui, "SurfaceRow::sr-icon").count(), 4);
}

/// The Consulate's title beside its filter check and button.
#[test]
fn a_pane_title_stands_level_with_the_controls_beside_it() {
    let (ui, _shown) = nav_at(14.0, (1440, 900), "requests");
    ui.set_selected_surface("consulate".into());
    wait(300);
    let mid = |e: &Handle| e.absolute_position().y + e.size().height / 2.0;
    let title = Handle::find_by_element_id(&ui, "PaneHeader::ph-title").next().expect("the title");
    let label = format!("{}…", ui.global::<Strings>().get_cs_new_message());
    let button = Handle::find_by_accessible_label(&ui, &label).next().expect("the button");
    assert!((mid(&title) - mid(&button)).abs() <= 1.0, "{} {}", mid(&title), mid(&button));
}
