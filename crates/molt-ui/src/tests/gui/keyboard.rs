// SPDX-License-Identifier: GPL-3.0-or-later
//! **The shared controls from the keyboard.** Tab stops at buttons,
//! checks, dropdowns and grips and shows it; what the keys did before
//! (text fields, dialogs, Escape) stays.

use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Handle};
use slint::platform::Key;

pub(super) fn window(screen: AppScreen, size: (u32, u32)) -> (AppWindow, Shown) {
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
pub(super) fn wait(ms: u64) {
    for _ in 0..ms / 20 {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }
}

/// The box of the one visible focus ring.
pub(super) fn ring(ui: &AppWindow) -> Option<(f32, f32, f32, f32)> {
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

/// The pixels of each element `id`, as the software renderer draws them.
fn painted(ui: &AppWindow, id: &str) -> Vec<Vec<[u8; 3]>> {
    let shot = ui.window().take_snapshot().expect("snapshot");
    let (wide, high) = (shot.width() as usize, shot.height() as usize);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f32| v.max(0.0) as usize;
    Handle::find_by_element_id(ui, id)
        .map(|e| {
            let (at, size) = (e.absolute_position(), e.size());
            // inside the box's border and round corners
            let (dx, dy) = (size.width / 7.0, size.height / 7.0);
            let (x, y) = (px(at.x + dx)..px(at.x + size.width - dx).min(wide), px(at.y + dy)..px(at.y + size.height - dy).min(high));
            y.flat_map(|y| x.clone().map(move |x| y * wide + x)).map(|i| shot.as_slice()[i]).map(|p| [p.r, p.g, p.b]).collect()
        })
        .collect()
}

/// An empty box is one flat colour; some icons are a quiet grey-blue.
fn coloured(icon: &[[u8; 3]]) -> bool {
    let hue = |p: &[u8; 3]| p.iter().max().zip(p.iter().min()).is_some_and(|(a, b)| a - b >= 12);
    icon.iter().any(hue) && icon.iter().collect::<std::collections::BTreeSet<_>>().len() >= 5
}

/// Slint's software renderer draws no colour font, so an icon that stands
/// for its row is an image: both renderers show it.
#[test]
fn the_software_renderer_draws_every_navigation_icon() {
    // the platform belongs to the thread
    std::thread::spawn(navigation_icons).join().expect("every icon is drawn");
}

fn navigation_icons() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions { mock_time: true, renderer_name: Some("software".into()), ..Default::default() },
    )))
    .expect("platform");
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1440, 1200));
    ui.set_screen(AppScreen::Main);
    let _shown = show_headless(&ui);
    let mut blank = Vec::new();
    let mut check = |what: &str, id: &str, n: usize| {
        let icons = painted(&ui, id);
        assert_eq!(icons.len(), n, "{what}: {id}");
        blank.extend(icons.iter().enumerate().filter(|(_, i)| !coloured(i)).map(|(i, _)| format!("{what} {i}")));
        icons
    };
    let all = molt_core::Surface::ALL;
    ui.set_surfaces(ModelRc::new(VecModel::from(
        all.iter()
            .map(|s| SurfaceTab {
                key: s.as_str().into(),
                name: s.as_str().into(),
                applied_count: 1,
                pending_count: 1,
                declined_count: 1,
                views: ModelRc::new(VecModel::from(
                    s.views().iter().map(|(k, _)| ViewItem { key: (*k).into(), name: (*k).into(), icon: crate::labels::nav_icon(*s, k).into() }).collect::<Vec<_>>(),
                )),
                ..SurfaceTab::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.global::<crate::Board>().set_nav(ModelRc::new(VecModel::from(
        (0..3).map(|group| crate::BoardNavRow { group, id: format!("b{group}").into(), label: "board".into(), ..Default::default() }).collect::<Vec<_>>(),
    )));
    ui.set_mcp_on(true);
    let channels = ["🏷️", "📋", "🔒", "🗳️", "🗳"];
    ui.set_chat_channels(ModelRc::new(VecModel::from(
        channels.map(|icon| crate::ChannelItem { key: icon.into(), label: "topic".into(), icon: icon.into(), ..Default::default() }).to_vec(),
    )));
    for s in all {
        ui.set_selected_surface(s.as_str().into());
        ui.set_selected_view(s.views()[0].0.into());
        wait(400);
        let shown = check("surface", "SurfaceRow::sr-emoji", all.len());
        let pairs = (0..shown.len()).flat_map(|a| (0..a).map(move |b| (a, b)));
        for (a, b) in pairs {
            assert!(shown[a] != shown[b] || !coloured(&shown[a]), "{} looks like {}", all[a].as_str(), all[b].as_str());
        }
        let views = s.views().iter().filter(|(k, _)| *k != "board").count();
        check(s.as_str(), "ViewRow::vr-icon", views + if s == molt_core::Surface::Chat { channels.len() } else { 0 });
        if s == molt_core::Surface::Quests {
            check("board", "BoardRow::br-icon", 3);
        }
        if s == molt_core::Surface::Consulate {
            check("pane title", "PaneHeader::ph-icon", 1);
        }
    }
    check("gear", "ChromeControls::cc-gear-icon", 1);
    // the start screen folds the bar to its rail
    ui.set_screen(AppScreen::Choice);
    wait(400);
    check("rail gear", "AppWindow::rail-gear", 1);
    check("way in", "ChoiceCard::cc-icon", 4);
    blank.sort();
    blank.dedup();
    assert!(blank.is_empty(), "drawn blank: {blank:?}");
}

/// A pane title takes its icon from the same images.
#[test]
fn every_pane_title_icon_has_its_image() {
    let icons = include_str!("../../../../molt-ui-window/ui/icons.slint");
    let mut seen = 0;
    for pane in [
        include_str!("../../../../molt-ui-window/ui/surfaces.slint"),
        include_str!("../../../../molt-ui-window/ui/consulate.slint"),
        include_str!("../../../../molt-ui-window/ui/customers.slint"),
        include_str!("../../../../molt-ui-window/ui/bots.slint"),
        include_str!("../../../../molt-ui-window/ui/diplomacy.slint"),
    ] {
        for head in pane.split("PaneHeader {").skip(1) {
            let glyph = head.split_once("glyph:").and_then(|(_, g)| g.split(';').next()).expect("a pane title has a glyph");
            for g in glyph.split('"').skip(1).step_by(2).filter(|g| !g.is_ascii()) {
                assert!(icons.contains(&format!("glyph == \"{g}\"")), "{g} has no image");
                seen += 1;
            }
        }
    }
    assert!(seen > 10, "{seen}");
}

/// No view shows the icon of the surface above it.
#[test]
fn a_view_never_shows_its_surfaces_icon() {
    let parts = include_str!("../../../../molt-ui-window/ui/parts.slint");
    for s in molt_core::Surface::ALL {
        let (_, rest) = parts.split_once(&format!("key == \"{}\" ? \"", s.as_str())).expect("the surface has an icon");
        let icon = rest.split('"').next().expect("glyph");
        for (v, _) in s.views().iter().filter(|(key, _)| *key != "board") {
            assert_ne!(crate::labels::nav_icon(s, v), icon, "{v} below {}", s.as_str());
        }
    }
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

/// One key held: the press and `n` repeats, in frames; still down after.
fn hold(ui: &AppWindow, key: &str, n: usize) {
    let text: slint::SharedString = key.into();
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    wait(20);
    for _ in 0..n {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: text.clone() });
        wait(20);
    }
}

fn release(ui: &AppWindow, key: &str) {
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: key.into() });
}

fn enter() -> slint::SharedString {
    Key::Return.into()
}

fn control() -> slint::SharedString {
    Key::Control.into()
}

pub(super) fn surface(ui: &AppWindow, key: &str, view: &str, pending: Vec<ProposalRow>) -> Rc<VecModel<ProposalRow>> {
    let rows = Rc::new(VecModel::from(pending));
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: key.into(),
        name: key.into(),
        gated: true,
        pending_count: rows.row_count() as i32,
        pending: rows.clone().into(),
        ..SurfaceTab::default()
    }])));
    ui.set_selected_surface(key.into());
    ui.set_selected_view(view.into());
    wait(300);
    rows
}

pub(super) fn counter() -> (Rc<std::cell::Cell<u32>>, Rc<std::cell::Cell<u32>>) {
    let c = Rc::new(std::cell::Cell::new(0));
    (c.clone(), c)
}

pub(super) fn card(id: i32) -> ProposalRow {
    ProposalRow { id, text: format!("proposal {id}").into(), threshold: 2, ..ProposalRow::default() }
}

/// Rows are patched by index: the button that had the focus for one
/// proposal must not vote on the next one that slides under it.
#[test]
fn a_press_votes_only_on_the_proposal_that_had_the_focus() {
    let (ui, _shown) = main_nav();
    let voted = Rc::new(RefCell::new(Vec::new()));
    let v = voted.clone();
    ui.on_approve(move |id| v.borrow_mut().push(id));
    let rows = surface(&ui, "organization", "pending", vec![card(1), card(2)]);
    let focus = || {
        press(&ui, Key::Escape);
        tab_to(&ui, AccessibleRole::Button, "Approve");
    };

    focus();
    rows.set_row_data(0, ProposalRow { unread: 3, ..card(1) });
    wait(500);
    assert!(ring(&ui).is_some(), "the same proposal, patched, keeps the focus");
    press(&ui, Key::Return);
    assert_eq!(*voted.borrow(), [1]);

    // settled elsewhere: 2 moves into the row, the key comes at once…
    rows.remove(1);
    rows.set_row_data(0, card(2));
    press(&ui, Key::Return);
    type_char(&ui, " ");
    assert_eq!(*voted.borrow(), [1], "not the vote it was given for");
    // …or later
    wait(300);
    assert!(ring(&ui).is_none(), "the focus went away");
    press(&ui, Key::Return);
    assert_eq!(*voted.borrow(), [1]);

    focus();
    press(&ui, Key::Return);
    assert_eq!(*voted.borrow(), [1, 2], "a new choice counts");
}

#[test]
fn a_press_revokes_only_the_key_that_had_the_focus() {
    let (ui, _shown) = main_nav();
    let c = ui.global::<Consulate>();
    let opened = Rc::new(RefCell::new(Vec::new()));
    let o = opened.clone();
    c.on_open_form(move |form, id| o.borrow_mut().push((form, id.to_string())));
    let key = |id: &str| ConsulateKeyRow { id: id.into(), short: id.into(), name: format!("key {id}").into(), ..Default::default() };
    let keys = Rc::new(VecModel::from(vec![key("a")]));
    c.set_mode(1);
    c.set_keyed(true);
    c.set_keys(keys.clone().into());
    c.set_key_total(1);
    c.set_key_open("a".into());
    surface(&ui, "consulate", "keys", vec![]);
    tab_to(&ui, AccessibleRole::Button, "Revoke…");
    c.set_key_open("b".into());
    keys.set_row_data(0, key("b"));
    press(&ui, Key::Return);
    wait(300);
    press(&ui, Key::Return);
    assert!(opened.borrow().is_empty(), "{:?}", opened.borrow());
    assert!(ring(&ui).is_none());
}

/// The source: a button whose action names a row's id says so (`target`).
#[test]
fn every_button_that_acts_on_an_id_names_its_target() {
    let id = |body: &str| {
        let act = body.split_once("clicked =>").map_or("", |(_, a)| a);
        [".id", ".url", ".pk", ".member)", ".proposal)", ".secret-id", "ref-hex", ".proposed)", "Board.viewing"].iter().any(|w| {
            act.match_indices(w).any(|(i, _)| !act[i + w.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '-'))
        })
    };
    let mut bad = Vec::new();
    let mut seen = 0;
    for (file, src) in slint_sources() {
        for (line, head, body) in blocks(&src) {
            if head.ends_with("AppButton") && id(&body) {
                seen += 1;
                if !body.contains("target:") {
                    bad.push(format!("{file}:{line}"));
                }
            }
        }
    }
    assert!(seen > 30, "the scan finds them: {seen}");
    assert!(bad.is_empty(), "no `target`: {bad:?}");
}

/// The Consulate and Diplomacy panes act on what is chosen, mostly behind a
/// callback without an id: every button there names its target, or acts on
/// nothing that could change under the focus.
#[test]
fn every_button_of_the_two_panes_names_its_target() {
    const FREE: [&str; 28] = [
        "Bots.new-key()",
        "Bots.pick-list()",
        "Bots.open-form(1, \"\")",
        "Customers.go()",
        "Customers.select(\"\")",
        "root.chosen()",
        "Consulate.to-desk(root.desk)",
        "Consulate.write(3)",
        "Consulate.jump-back()",
        "Consulate.manage-keys()",
        "Consulate.close-compare()",
        "Consulate.open-form(1, \"\")",
        "Consulate.open-form(5, \"\")",
        "Consulate.open-form(6, \"\")",
        "Consulate.preview = !Consulate.preview",
        "Consulate.more-hints = !Consulate.more-hints",
        "Diplomacy.hints-open = !Diplomacy.hints-open",
        "Diplomacy.select(\"\")",
        "Diplomacy.pick(\"\")",
        "Diplomacy.open-talk(\"\")",
        "Diplomacy.step(\"retry\")",
        "Diplomacy.step(\"link\")",
        "Diplomacy.close-history()",
        "Diplomacy.make-link()",
        "Diplomacy.tab = 0",
        "Diplomacy.tab = 1",
        "Diplomacy.oldest-first = !Diplomacy.oldest-first",
        "Diplomacy.asked()",
    ];
    // a vote on the DAO's own key or profile: there is only one
    let own = |act: &str| ["1", "7", "9", "10", "11", "12"].iter().any(|n| act == format!("Diplomacy.open-form({n}, \"\")"));
    let (mut bad, mut seen) = (Vec::new(), 0);
    for (file, src) in slint_sources() {
        if !["bots.slint", "consulate.slint", "customers.slint", "diplomacy.slint", "communication.slint"].contains(&file.as_str()) {
            continue;
        }
        for (line, head, body) in blocks(&src) {
            let button = ["AppButton", "KeyStop"].iter().any(|b| head.ends_with(b));
            let act: String = blocks(&body).into_iter().filter(|(_, h, _)| h == "clicked =>" || h == "pressed =>").map(|(_, _, b)| b).collect();
            if !button || act.is_empty() {
                continue;
            }
            seen += 1;
            let free = act.split(';').map(str::trim).filter(|a| !a.is_empty()).all(|a| FREE.contains(&a) || own(a));
            if !free && !body.contains("target:") {
                bad.push(format!("{file}:{line} {}", act.trim()));
            }
        }
    }
    assert!(seen > 60, "the scan finds them: {seen}");
    assert!(bad.is_empty(), "no `target`:\n{}", bad.join("\n"));
}

/// What a screen reader calls it: a dropdown shows its value only.
#[test]
fn every_dropdown_has_a_name() {
    let mut seen = 0;
    let mut bad = Vec::new();
    for (file, src) in slint_sources() {
        for (line, head, body) in blocks(&src) {
            if head.ends_with("AppDropdown") && !head.contains("component") {
                seen += 1;
                if !body.contains("name:") {
                    bad.push(format!("{file}:{line}"));
                }
            }
        }
    }
    assert!(seen > 15, "the scan finds them: {seen}");
    assert!(bad.is_empty(), "no `name`: {bad:?}");
}

/// One set of keyboard parts: a scope of its own would lose Escape when the
/// focused element goes away.
#[test]
fn the_panes_have_no_key_scope_of_their_own() {
    for (file, src) in slint_sources().iter().filter(|(f, _)| f != "components.slint" && f != "app.slint") {
        for (line, head, _) in blocks(src) {
            assert!(!head.ends_with("FocusScope") && !head.ends_with("KeyButton"), "{file}:{line}");
        }
    }
}

pub(super) fn slint_sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../molt-ui-window/ui");
    std::fs::read_dir(dir)
        .expect("the window sources")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "slint"))
        .map(|p| (p.file_name().expect("name").to_string_lossy().into_owned(), std::fs::read_to_string(&p).expect("read")))
        .collect()
}

/// Every `head { body }` of a source, comments left out: line, head, body.
fn blocks(src: &str) -> Vec<(usize, String, String)> {
    let code: String = src.lines().map(|l| l.split_once("//").map_or(l, |(c, _)| if c.contains('"') { l } else { c }).to_string() + "\n").collect();
    let (mut open, mut out) = (Vec::new(), Vec::new());
    let mut head = 0;
    for (i, c) in code.char_indices() {
        match c {
            '{' => {
                open.push((head, i));
                head = i + 1;
            }
            '}' => {
                if let Some((h, b)) = open.pop() {
                    out.push((code[..b].matches('\n').count() + 1, code[h..b].trim().to_string(), code[b + 1..i].to_string()));
                }
                head = i + 1;
            }
            ';' => head = i + 1,
            _ => {}
        }
    }
    out
}

/// Every dialog's condition is part of `any-modal-open`, or the screen
/// below keeps hearing its shortcuts.
#[test]
fn every_dialog_counts_as_an_open_one() {
    let src = slint_sources().into_iter().find(|(f, _)| f == "app.slint").expect("app.slint").1;
    let gate = |name: &str| src.split_once(&format!("property <{name}")).and_then(|(_, r)| r.split_once(';')).expect("the property").0.to_string();
    let gates = gate("bool> any-modal-open:") + &gate("int> modal-level:");
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let gates = flat(&gates);
    let mut seen = 0;
    for l in src.lines().filter(|l| l.starts_with("    if ") && (l.contains("ConfirmModal {") || l.contains("BusyModal {") || l.contains("SkillModal {") || l.contains("Dialogs {"))) {
        let cond = l.trim().trim_start_matches("if ").split(": ").next().expect("condition");
        for part in cond.split(" || ") {
            seen += 1;
            assert!(gates.contains(part), "{part}");
        }
    }
    assert!(seen > 50, "the scan finds them: {seen}");
    // the panes' dialogs: what opens one is what keeps the pane quiet
    let mut seen = 0;
    for (file, src) in slint_sources().iter().filter(|(f, _)| ["bots.slint", "consulate.slint", "customers.slint", "diplomacy.slint"].contains(&f.as_str())) {
        for (line, head, _) in blocks(src).iter().filter(|(_, h, _)| h.ends_with("ConfirmModal") || h.ends_with("BusyModal")) {
            seen += 1;
            let cond = head.strip_prefix("if ").and_then(|h| h.rsplit_once(": ")).expect("a condition").0;
            for part in cond.split([' ', '(', ')']).filter(|w| w.starts_with("Consulate.") || w.starts_with("Customers.") || w.starts_with("Bots.") || w.starts_with("Diplomacy.")) {
                assert!(gates.contains(&format!("{part} != ")), "{file}:{line} {part}");
            }
        }
    }
    assert!(seen > 8, "the scan finds them: {seen}");
}

#[test]
fn a_held_key_does_not_confirm_a_prefilled_dialog() {
    let (ui, _shown) = main_nav();
    let (ran, r) = counter();
    ui.on_files_export(move |_| r.set(r.get() + 1));
    surface(&ui, "files", "uploads", vec![]);
    let button = |ui: &AppWindow| tab_to(ui, AccessibleRole::Button, "Export all");
    for key in [enter(), " ".into()] {
        ui.set_files_export_dir("/tmp/x".into());
        button(&ui);
        hold(&ui, &key, 5);
        assert!(asking(&ui), "still open");
        assert_eq!(ran.get(), 0, "not confirmed by the key that opened it");
        assert_eq!(ui.get_files_export_dir(), "/tmp/x", "nor typed into its field");
        release(&ui, &key);
        press(&ui, Key::Escape);
        wait(20);
        assert!(!asking(&ui));
    }
    button(&ui);
    press(&ui, Key::Return);
    wait(20);
    press(&ui, Key::Return);
    assert_eq!(ran.get(), 1, "a new press confirms");
}

#[test]
fn held_ctrl_enter_confirms_once_and_held_enter_goes_on_typing() {
    let (ui, _shown) = main_nav();
    let (ran, r) = counter();
    ui.on_org_propose(move |_, _| r.set(r.get() + 1));
    let lines = || {
        Handle::find_by_element_type_name(&ui, "TextInput").filter_map(|t| t.accessible_value()).map(|v| v.matches('\n').count()).max()
    };
    ui.set_org_charter_modal_open(true);
    wait(40);
    type_char(&ui, "a");
    hold(&ui, &enter(), 4);
    release(&ui, &enter());
    assert_eq!(lines(), Some(5), "text takes every repeat");
    // the press was given elsewhere: its repeats confirm nothing
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: control() });
    press(&ui, Key::Return);
    wait(20);
    assert_eq!(ran.get(), 1);
    ui.set_org_charter_modal_open(true);
    wait(40);
    type_char(&ui, "b");
    for _ in 0..3 {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: enter() });
        wait(20);
    }
    release(&ui, &control());
    assert_eq!(ran.get(), 1, "a held key confirms no second dialog");
}

#[test]
fn no_wiki_shortcut_acts_behind_a_dialog() {
    let (ui, _shown) = main_nav();
    let g = ui.global::<WikiState>();
    let (hit, h) = counter();
    let bump = move || h.set(h.get() + 1);
    let (a, b, c) = (bump.clone(), bump.clone(), bump);
    g.on_delete_marked(a);
    g.on_close_active(b);
    g.on_open_marked(c);
    surface(&ui, "memory", "brain", vec![]);
    g.set_has_marked(true);
    let keys = || {
        press(&ui, Key::Delete);
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: control() });
        type_char(&ui, "w");
        release(&ui, &control());
    };
    ui.set_confirm_forget_open(true);
    wait(20);
    keys();
    press(&ui, Key::Tab);
    assert!(ring(&ui).is_some());
    keys();
    assert_eq!(hit.get(), 0);
    press(&ui, Key::Escape);
    wait(20);
    keys();
    assert_eq!(hit.get(), 2, "without a dialog they work");
}

/// The quit question over a dialog declared after it: on top for the
/// pointer and for the keys, and what it interrupted stays.
#[test]
fn a_quit_question_lies_on_top_of_what_it_interrupts() {
    let (ui, _shown) = main_nav();
    let (quit, q) = counter();
    ui.on_quit(move || q.set(q.get() + 1));
    let (ran, r) = counter();
    ui.on_files_export(move |_| r.set(r.get() + 1));
    ui.set_files_export_dir("/tmp/x".into());
    ui.set_files_export_open(true);
    wait(40);
    let raise = || {
        ui.set_confirm_quit_open(true);
        wait(40);
    };
    let confirm = || Handle::find_by_accessible_label(&ui, "Quit").filter(|e| e.accessible_role() == Some(AccessibleRole::Button)).last().expect("Quit");
    raise();
    let near = |a: f32, b: f32| (a - b).abs() < 200.0;
    for back in [false, true] {
        for _ in 0..8 {
            if back { back_tab(&ui) } else { press(&ui, Key::Tab) }
            type_char(&ui, "z");
            if let Some((_, y, _, _)) = ring(&ui) {
                assert!(near(y, confirm().absolute_position().y));
            }
        }
    }
    assert_eq!(ui.get_files_export_dir(), "/tmp/x", "the covered field hears nothing");
    press(&ui, Key::Escape);
    wait(40);
    assert!(!ui.get_confirm_quit_open() && ui.get_files_export_open(), "Escape takes the top one");
    raise();
    click(&ui, &confirm());
    assert_eq!((quit.get(), ran.get()), (1, 0), "the pointer meets it first");
    raise();
    press(&ui, Key::Return);
    assert_eq!((quit.get(), ran.get()), (2, 0));
    wait(40);
    press(&ui, Key::Escape);
    wait(40);
    assert!(!ui.get_files_export_open(), "the keys went back to the dialog below");
}

#[test]
fn a_leave_question_lies_on_top_of_the_busy_join() {
    let (ui, _shown) = window(AppScreen::Join, (1200, 800));
    let (left, l) = counter();
    ui.on_join_cancel(move || l.set(l.get() + 1));
    ui.set_jw_step(1);
    wait(40);
    press(&ui, Key::Escape);
    wait(40);
    assert!(ui.get_confirm_leave_join_open());
    let back = || Handle::find_by_accessible_label(&ui, "Cancel").filter(|e| e.accessible_role() == Some(AccessibleRole::Button)).last().expect("Cancel");
    click(&ui, &back());
    wait(40);
    assert!(!ui.get_confirm_leave_join_open(), "the pointer meets the question first");
    assert_eq!(left.get(), 0);
    press(&ui, Key::Escape);
    wait(40);
    press(&ui, Key::Tab);
    assert!(ringed(&ui, AccessibleRole::Button, "Cancel"));
    // its first button is the way back
    press(&ui, Key::Return);
    wait(40);
    assert!(!ui.get_confirm_leave_join_open());
    assert_eq!(left.get(), 0);
}

/// Escape from a control inside, in every dialog the window's own list
/// had left out: it closes, the screen below stays.
#[test]
fn escape_closes_a_dialog_from_any_control_in_it() {
    let (ui, _shown) = window(AppScreen::Settings, (1200, 900));
    let (left, l) = counter();
    ui.on_close_settings(move || l.set(l.get() + 1));
    type Raise = fn(&AppWindow);
    let all: [(&str, Raise); 6] = [
        ("folder", |ui| ui.set_wiki_model_modal_open(true)),
        ("forget", |ui| ui.set_confirm_forget_open(true)),
        ("checksum", |ui| ui.set_checksum_modal_open(true)),
        ("plain http", |ui| ui.set_cfg_s3_pt_url("http://x".into())),
        ("loss", |ui| ui.global::<Purse>().set_loss_open(true)),
        ("node", |ui| ui.global::<Purse>().set_confirm_kind(1)),
    ];
    for (what, raise) in all {
        for tabs in 0..3 {
            raise(&ui);
            wait(40);
            assert!(asking(&ui), "{what}");
            for _ in 0..tabs {
                press(&ui, Key::Tab);
            }
            press(&ui, Key::Escape);
            wait(40);
            assert!(!asking(&ui), "{what}, {tabs} Tabs in");
        }
    }
    assert_eq!(left.get(), 0, "the settings stay");
    press(&ui, Key::Escape);
    assert_eq!(left.get(), 1);
}

#[test]
fn a_field_that_goes_away_with_the_focus_leaves_escape_working() {
    let (ui, _shown) = window(AppScreen::Settings, (1400, 900));
    let (left, l) = counter();
    ui.on_close_settings(move || l.set(l.get() + 1));
    let field = (0..11).find_map(|t| {
        ui.set_set_tab(t);
        wait(20);
        Handle::find_by_element_type_name(&ui, "AppField").next()
    });
    let field = field.expect("a tab with a field");
    click(&ui, &field);
    type_char(&ui, "qz");
    wait(40);
    let typed = Handle::find_by_element_type_name(&ui, "TextInput").filter_map(|t| t.accessible_value()).any(|v| v.contains("qz"));
    assert!(typed, "the field has the focus");
    ui.set_set_tab(10);
    wait(600);
    press(&ui, Key::Escape);
    assert_eq!(left.get(), 1);
}

#[test]
fn shift_tab_leads_out_of_a_wiki_document() {
    let (ui, _shown) = main_nav();
    let g = ui.global::<WikiState>();
    let (flips, f) = counter();
    let weak = ui.as_weak();
    g.on_edit_toggle(move || {
        f.set(f.get() + 1);
        let ui = weak.upgrade().expect("ui");
        let g = ui.global::<WikiState>();
        g.set_editing(!g.get_editing());
    });
    surface(&ui, "memory", "brain", vec![]);
    g.set_doc_open(true);
    wait(40);
    press(&ui, Key::Tab);
    assert_eq!(flips.get(), 1, "Tab stays the switch");
    wait(40);
    type_char(&ui, "qz");
    let typed = Handle::find_by_element_type_name(&ui, "TextInput").filter_map(|t| t.accessible_value()).any(|v| v.contains("qz"));
    assert!(typed, "the raw editor has the focus");
    let shift = slint::SharedString::from(Key::Shift);
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: shift.clone() });
    let out = (0..20).any(|_| {
        press(&ui, Key::Tab);
        ring(&ui).is_some()
    });
    release(&ui, &shift);
    assert!(out, "a control outside the document");
    assert_eq!(flips.get(), 1);
}

/// The engine's word stands: a press asks, the box follows the mirror.
#[test]
fn a_check_over_engine_state_keeps_following_it() {
    let (ui, _shown) = main_nav();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let a = asked.clone();
    ui.on_set_mirror(move |on, _| a.borrow_mut().push(on));
    ui.set_org_mirror_on(true);
    surface(&ui, "files", "persistent", vec![]);
    let check = || Handle::find_by_element_type_name(&ui, "AppCheck").next().expect("the mirror check");
    let label = check().accessible_label().expect("label");
    tab_to(&ui, AccessibleRole::Checkbox, &label);
    type_char(&ui, " ");
    assert_eq!(*asked.borrow(), [false]);
    assert_eq!(check().accessible_checked(), Some(true), "refused so far");
    for on in [false, true] {
        ui.set_org_mirror_on(on);
        assert_eq!(check().accessible_checked(), Some(on));
    }
}

#[test]
fn the_sidebar_foot_holds_its_controls_at_the_largest_font() {
    let (ui, _shown) = nav_at(28.0, (1440, 900), "inbox");
    let row = Handle::find_by_element_type_name(&ui, "ChromeControls").next().expect("the row");
    assert!(row.absolute_position().x >= 0.0 && row.absolute_position().x + row.size().width <= 252.0, "{}", row.size().width);
    let all: Vec<_> = ["cc-theme", "cc-lang", "cc-gear"]
        .iter()
        .map(|id| Handle::find_by_element_id(&ui, &format!("ChromeControls::{id}")).next().expect("control"))
        .map(|e| (e.absolute_position().x, e.size().width))
        .collect();
    assert!(all.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "side by side: {all:?}");
    assert!(all[0].0 >= 10.0 && all[2].0 + all[2].1 <= 243.0, "{all:?}");
}

/// Where the focus really is: letters typed at every stop reach no field
/// below, whatever is open.
#[test]
fn nothing_typed_in_front_reaches_the_field_below() {
    let (ui, _shown) = main_nav();
    let below = || Handle::find_by_element_type_name(&ui, "TextInput").find_map(|t| t.accessible_value().filter(|v| v.contains("mine")));
    type_char(&ui, "mine");
    wait(40);
    assert_eq!(below().as_deref(), Some("mine"), "the chat field had it");
    type Raise = fn(&AppWindow, bool);
    let all: [(&str, Raise); 4] = [
        ("busy", AppWindow::set_closing),
        ("quit", AppWindow::set_confirm_quit_open),
        ("forget", AppWindow::set_confirm_forget_open),
        ("skill", AppWindow::set_skill_open),
    ];
    for (what, set) in all {
        set(&ui, true);
        wait(40);
        for back in [false, true] {
            for _ in 0..8 {
                if back { back_tab(&ui) } else { press(&ui, Key::Tab) }
                type_char(&ui, "x");
            }
        }
        assert_eq!(below().as_deref(), Some("mine"), "{what}");
        set(&ui, false);
        wait(40);
    }
}

#[test]
fn a_click_on_a_live_button_leaves_the_field_its_focus() {
    let (ui, _shown) = window(AppScreen::Settings, (1200, 900));
    let (picked, p) = counter();
    ui.on_ws_dir_pick(move || p.set(p.get() + 1));
    ui.set_ws_dir_modal_open(true);
    wait(40);
    type_char(&ui, "a");
    let browse = Handle::find_by_accessible_label(&ui, "Browse…").filter(|e| e.accessible_role() == Some(AccessibleRole::Button)).last();
    click(&ui, &browse.expect("the browse button"));
    assert_eq!(picked.get(), 1);
    type_char(&ui, "b");
    assert_eq!(ui.get_ws_dir_draft(), "ab");
}

/// The press itself takes the row away: no crash, and Escape still works.
#[test]
fn a_row_may_go_away_under_its_own_press() {
    let (ui, _shown) = main_nav();
    let rows = surface(&ui, "organization", "pending", vec![card(1), card(2)]);
    let r = rows.clone();
    ui.on_approve(move |_| while r.row_count() > 0 { r.remove(0); });
    tab_to(&ui, AccessibleRole::Button, "Approve");
    press(&ui, Key::Return);
    wait(600);
    assert_eq!(rows.row_count(), 0);
    assert!(escape_heard(&ui), "nobody else took the focus meanwhile");
    tab_to(&ui, AccessibleRole::Button, "Close workspace");
}

/// Escape on the settings screen or in the main window reaches the window.
fn escape_heard(ui: &AppWindow) -> bool {
    let (left, l) = counter();
    let c = l.clone();
    ui.on_close_settings(move || l.set(l.get() + 1));
    let board = ui.global::<Board>();
    board.on_connect_end(move || c.set(c.get() + 1));
    board.set_connecting(true);
    press(ui, Key::Escape);
    wait(40);
    board.set_connecting(false);
    left.get() == 1
}

/// Every stop of the walk is a control of the dialog or the dialog itself.
#[test]
fn a_walk_through_a_dialog_meets_its_buttons_and_itself_only() {
    let (ui, _shown) = main_nav();
    let (quit, q) = counter();
    ui.on_quit(move || q.set(q.get() + 1));
    for back in [false, true] {
        for steps in 1..8 {
            ui.set_confirm_quit_open(true);
            wait(40);
            for _ in 0..steps {
                if back { back_tab(&ui) } else { press(&ui, Key::Tab) }
            }
            let before = quit.get();
            let at = ["Cancel", "Quit"].into_iter().find(|b| ringed(&ui, AccessibleRole::Button, b));
            assert_eq!(at.is_some(), ring(&ui).is_some(), "no ring but on its own buttons");
            press(&ui, Key::Return);
            wait(40);
            assert!(!ui.get_confirm_quit_open(), "{steps} back={back}: Enter was heard in the dialog, at {at:?}");
            assert_eq!(quit.get() - before, u32::from(at != Some("Cancel")), "{steps} back={back} {at:?}");
        }
    }
}

/// Ctrl pressed while Enter still repeats, or a question that comes up
/// under the finger: only a new press confirms.
#[test]
fn a_repeated_enter_never_confirms() {
    let (ui, _shown) = main_nav();
    let (ran, r) = counter();
    ui.on_org_propose(move |_, _| r.set(r.get() + 1));
    ui.set_org_charter_modal_open(true);
    wait(40);
    type_char(&ui, "a");
    hold(&ui, &enter(), 3);
    let again = |n: usize| {
        for _ in 0..n {
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: enter() });
            wait(20);
        }
    };
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: control() });
    again(3);
    assert_eq!(ran.get(), 0, "Ctrl makes no new press of it");
    release(&ui, &control());
    again(3);
    assert!(ui.get_org_charter_modal_open());
    release(&ui, &enter());
}

/// A question comes up under the finger that holds Enter in the chat.
#[test]
fn an_enter_held_in_the_chat_answers_no_question() {
    let (ui, _shown) = main_nav();
    let (quit, q) = counter();
    ui.on_quit(move || q.set(q.get() + 1));
    let (sent, n) = counter();
    ui.on_send_chat(move |_, _| n.set(n.get() + 1));
    type_char(&ui, "m");
    hold(&ui, &enter(), 3);
    assert_eq!(sent.get(), 1, "one press, one message");
    ui.set_confirm_quit_open(true);
    wait(40);
    for _ in 0..5 {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressRepeated { text: enter() });
        wait(20);
    }
    assert_eq!(quit.get(), 0);
    release(&ui, &enter());
    press(&ui, Key::Return);
    assert_eq!(quit.get(), 1);
}

/// Slint leaves `has-focus` on a scope that was disabled with the focus.
#[test]
fn a_control_disabled_with_the_focus_gives_it_up_for_good() {
    let (ui, _shown) = main_nav();
    let rows = surface(&ui, "organization", "pending", vec![card(1), card(2)]);
    let (quit, q) = counter();
    ui.on_quit(move || q.set(q.get() + 1));
    tab_to(&ui, AccessibleRole::Button, "Approve");
    rows.set_row_data(0, ProposalRow { my_vote: 1, ..card(1) });
    wait(40);
    press(&ui, Key::Tab);
    ui.set_confirm_quit_open(true);
    wait(40);
    press(&ui, Key::Tab);
    assert!(ringed(&ui, AccessibleRole::Button, "Cancel"));
    rows.set_row_data(0, card(2));
    wait(1000);
    assert!(ringed(&ui, AccessibleRole::Button, "Cancel"), "nobody pulls the focus away");
    press(&ui, Key::Return);
    wait(40);
    assert_eq!((quit.get(), ui.get_confirm_quit_open()), (0, false));

    tab_to(&ui, AccessibleRole::Button, "Approve");
    let id = rows.row_data(0).expect("a row").id;
    rows.set_row_data(0, ProposalRow { my_vote: 1, ..card(id) });
    wait(600);
    assert!(escape_heard(&ui), "the window has it");
    rows.set_row_data(0, card(id));
    wait(600);
    assert!(!ringed(&ui, AccessibleRole::Button, "Approve"), "enabled again, it has no focus of old");
}

fn scroll(ui: &AppWindow, at: (f32, f32), dy: f32) {
    let position = slint::LogicalPosition::new(at.0, at.1);
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: dy });
    wait(600);
}

/// Slint scrolls to what Tab reaches.
#[test]
fn tab_brings_the_focused_control_into_view() {
    let (ui, _shown) = window(AppScreen::Settings, (1000, 420));
    let mut scrolled = false;
    for tab in 0..11 {
        ui.set_set_tab(tab);
        wait(100);
        let field = Handle::find_by_element_type_name(&ui, "AppField").next();
        let top = |f: &Handle| f.absolute_position().y;
        let before = field.as_ref().map(top);
        for _ in 0..40 {
            press(&ui, Key::Tab);
            if let Some((_, y, _, h)) = ring(&ui) {
                assert!(y >= 0.0 && y + h <= 421.0, "tab {tab}: {y} {h}");
            }
            scrolled |= field.as_ref().map(top) != before;
        }
    }
    assert!(scrolled, "a tab longer than the window");
}

/// Slint drops the focus of an element out of view, and the key with it.
#[test]
fn what_scrolls_away_with_the_focus_leaves_escape_working() {
    let (ui, _shown) = window(AppScreen::Settings, (1000, 420));
    let gone = (0..11).any(|t| {
        ui.set_set_tab(t);
        wait(100);
        let Some(first) = Handle::find_by_element_type_name(&ui, "AppField").next() else { return false };
        if first.absolute_position().y > 380.0 {
            return false;
        }
        click(&ui, &first);
        wait(400);
        scroll(&ui, (600.0, 300.0), -700.0);
        first.absolute_position().y + first.size().height < 40.0
    });
    assert!(gone, "a field out of view");
    assert!(escape_heard(&ui), "a field");
}

#[test]
fn a_dialog_field_that_scrolls_away_leaves_escape_working() {
    let (ui, _shown) = window(AppScreen::Main, (900, 300));
    let g = ui.global::<Consulate>();
    let weak = ui.as_weak();
    g.on_close_form(move || weak.upgrade().expect("ui").global::<Consulate>().set_form(0));
    g.set_form(1);
    wait(400);
    type_char(&ui, "a");
    assert_eq!(g.get_form_desc(), "a", "the first field has the focus");
    let area = Handle::find_by_element_type_name(&ui, "TextInput").find(|t| t.accessible_value().as_deref() == Some("a")).expect("the field");
    let (p, s) = (area.absolute_position(), area.size());
    scroll(&ui, (p.x + s.width / 2.0, 150.0), -400.0);
    let body = Handle::find_by_element_id(&ui, "ConfirmModal::cm-body").next().expect("the body");
    assert!(area.absolute_position().y + s.height < body.absolute_position().y, "out of view");
    press(&ui, Key::Escape);
    wait(40);
    assert_eq!(g.get_form(), 0);
}

/// The window or a menu has the focus for a while: the field keeps its place.
#[test]
fn a_field_has_the_focus_again_after_another_window_and_a_menu() {
    let (ui, _shown) = main_nav();
    ui.set_org_charter_modal_open(true);
    wait(40);
    type_char(&ui, "a");
    let has = |t: &str| Handle::find_by_element_type_name(&ui, "TextInput").filter_map(|i| i.accessible_value()).any(|v| v == t);
    ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(false));
    wait(1000);
    ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    wait(40);
    type_char(&ui, "b");
    assert!(has("ab"));
    let area = Handle::find_by_element_type_name(&ui, "AppArea").next().expect("the field");
    right_click(&ui, &area, 0.5);
    wait(1000);
    press(&ui, Key::Escape);
    wait(40);
    assert!(ui.get_org_charter_modal_open(), "Escape closed the menu only");
    type_char(&ui, "c");
    assert!(has("abc"));

    // a button too
    press(&ui, Key::Tab);
    let at = ring(&ui);
    assert!(at.is_some());
    ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(false));
    wait(1000);
    ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    wait(40);
    assert_eq!(ring(&ui), at);
}

/// The last button of a vote goes below where the row is full.
#[test]
fn a_votes_buttons_stay_inside_a_narrow_card() {
    let (ui, _shown) = window(AppScreen::Main, (760, 800));
    apply_strings(&ui, 1);
    let row = ProposalRow { blocked: "noch nicht synchron".into(), mine: true, ..card(1) };
    let rows = surface(&ui, "organization", "pending", vec![row.clone()]);
    let card = Handle::find_by_element_type_name(&ui, "ProposalCard").next().expect("the card");
    let right = card.absolute_position().x + card.size().width;
    assert!(card.size().width < 560.0, "{}", card.size().width);
    for blocked in ["noch nicht synchron", "wartet auf die Freigabe des vorigen Blocks und auf den Abgleich mit allen Sitzen"] {
        rows.set_row_data(0, ProposalRow { blocked: blocked.into(), ..row.clone() });
        wait(100);
        for label in ["Zustimmen", "Ablehnen", "Zurückziehen", "Diskussion"] {
            let b = Handle::find_by_accessible_label(&ui, label).find(|e| e.accessible_role() == Some(AccessibleRole::Button)).expect(label);
            assert!(b.absolute_position().x + b.size().width <= right, "{label}");
        }
    }
}
