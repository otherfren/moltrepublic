// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings: the Agent tab (wake command, its test, its outcome), the
//! screen's one close control, and the chat's wake lines.

use super::*;

type Handle = i_slint_backend_testing::ElementHandle;

fn labelled(ui: &AppWindow, wanted: &str) -> Vec<Handle> {
    Handle::find_by_element_type_name(ui, "Text")
        .filter(|t| t.size().height > 0.0 && t.accessible_label().is_some_and(|l| l == wanted))
        .collect()
}

fn settings_window() -> (AppWindow, Shown) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    let shown = show_headless(&ui);
    (ui, shown)
}

/// The header × is the screen's only close control: the footer carries
/// the version, the config path and Save. Escape still leaves.
#[test]
fn the_settings_screen_has_exactly_one_close_control() {
    let (ui, _shown) = settings_window();
    let closed = Rc::new(std::cell::Cell::new(0));
    let seen = closed.clone();
    ui.on_close_settings(move || seen.set(seen.get() + 1));
    for tab in 0..11 {
        ui.set_set_tab(tab);
        assert_eq!(labelled(&ui, "×").len(), 1, "tab {tab}: one ×");
        assert!(labelled(&ui, "Close").is_empty(), "tab {tab}: a second close control");
    }
    assert_eq!(labelled(&ui, "Save").len(), 1, "the footer keeps Save");
    click(&ui, &labelled(&ui, "×")[0]);
    assert_eq!(closed.get(), 1, "the × closes");
    press(&ui, slint::platform::Key::Escape);
    assert_eq!(closed.get(), 2, "Escape closes");
}

/// The wake group left General for a tab of its own.
#[test]
fn the_agent_hooks_have_their_own_tab() {
    let (ui, _shown) = settings_window();
    let tabs = Handle::find_by_element_type_name(&ui, "SettingsTab").count();
    assert_eq!(tabs, 10, "ten tabs without a workspace");
    assert_eq!(ui.get_set_tab(), 0);
    assert!(labelled(&ui, "Wake command").is_empty(), "General lost the wake group");
    assert!(!labelled(&ui, "Enable poking").is_empty(), "poking stays on General");

    let agent = Handle::find_by_element_id(&ui, "AppButton::abtn-label")
        .find(|e| e.accessible_label().is_some_and(|l| l == "Agent"))
        .expect("the Agent tab");
    click(&ui, &agent);
    assert_eq!(ui.get_set_tab(), 9);
    for label in [
        "Wake command",
        "Test wake",
        "Show agent skill...",
        "Timeout, seconds",
        "Show poke and test wakes in the chat",
        "Pending vote",
    ] {
        assert!(!labelled(&ui, label).is_empty(), "the Agent tab lacks `{label}`");
    }
    assert!(labelled(&ui, "Enable poking").is_empty());
}

/// The check is on by default: its command and its test are within reach in
/// the smallest window at the largest font.
#[test]
fn the_check_command_can_be_scrolled_to() {
    let (ui, _shown) = settings_window();
    let theme = ui.global::<Theme>();
    theme.set_fs_app(21.0);
    theme.set_fs_nav(20.0);
    ui.global::<Consulate>().set_offered(true);
    ui.set_set_tab(9);
    for size in [(990, 600), (1440, 900)] {
        ui.window().set_size(slint::PhysicalSize::new(size.0, size.1));
        for (lang, command, test) in [(0, "Check command", "Test check"), (1, "Prüfbefehl", "Prüfung testen")] {
            apply_strings(&ui, lang);
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
            let ends = |e: &Handle| (e.absolute_position().y, e.absolute_position().y + e.size().height);
            let pane = Handle::find_by_element_id(&ui, "AppWindow::set-fl").next().expect("the pane");
            let (top, bottom) = ends(&pane);
            let position = slint::LogicalPosition::new(size.0 as f32 / 2.0, (top + bottom) / 2.0);
            ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -10_000.0 });
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
            let boxed = ends(&Handle::find_by_element_type_name(&ui, "DetailGroup").last().expect("the box")).1;
            for label in [command, test] {
                let at = labelled(&ui, label).first().map(ends);
                let seen = at.is_some_and(|(from, to)| from >= top && to <= bottom && to <= boxed);
                assert!(seen, "{size:?} {label}: {at:?} in {top}..{bottom}, box to {boxed}");
            }
        }
    }
}

/// The box and its two limits wait for the Consulate.
#[test]
fn waking_on_requests_from_outside_waits_for_the_build() {
    let (ui, _shown) = settings_window();
    ui.set_set_tab(9);
    ui.set_cfg_wake_on_external(true);
    let labels = ["Request from outside", "Rest between requests from outside, seconds", "Wakes per day by requests from outside"];
    for label in labels {
        assert!(labelled(&ui, label).is_empty(), "{label}");
    }
    ui.global::<crate::Consulate>().set_offered(true);
    for label in labels {
        assert_eq!(labelled(&ui, label).len(), 1, "{label}");
    }
}

/// One button: it hands the engine the text in the field, saved or not,
/// and the outcome reads as one line each.
#[test]
fn test_wake_takes_the_field_and_shows_the_outcome() {
    let (ui, _shown) = settings_window();
    ui.set_set_tab(9);
    let got = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = got.clone();
    ui.on_wake_test(move |draft| seen.borrow_mut().push(draft.to_string()));
    assert_eq!(labelled(&ui, "Test wake").len(), 1, "one test button");
    click(&ui, &labelled(&ui, "Test wake")[0]);
    assert!(got.borrow().is_empty(), "an empty field tests nothing");

    ui.set_cfg_poke_wake("/srv/draft.sh --once".into());
    click(&ui, &labelled(&ui, "Test wake")[0]);
    assert_eq!(*got.borrow(), ["/srv/draft.sh --once"]);

    assert!(labelled(&ui, "Last wake: exit 127").is_empty());
    ui.set_wake_test_result("check failed".into());
    ui.set_wake_test_check("not found on PATH".into());
    assert_eq!(labelled(&ui, "Last test: check failed - not found on PATH").len(), 1);
    ui.set_wake_test_result("exit 3".into());
    ui.set_wake_test_check("".into());
    ui.set_wake_test_stderr("boom\nagain".into());
    assert_eq!(labelled(&ui, "Last test: exit 3").len(), 1);
    assert_eq!(labelled(&ui, "boom\nagain").len(), 1, "the stderr tail");
    ui.set_wake_last("exit 127".into());
    assert_eq!(labelled(&ui, "Last wake: exit 127").len(), 1);
}

/// A wake line offers to switch its kind off; no other system line does.
#[test]
fn a_wake_line_in_the_chat_offers_to_hide_its_kind() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("chat".into());
    ui.set_selected_view("today".into());
    ui.set_selected_channel("group".into());
    apply_strings(&ui, 0);
    let row = |text: &str, wake: bool| LogLine {
        text: text.into(),
        system: true,
        wake,
        quote: -1,
        patch_id: -1,
        ..LogLine::default()
    };
    let log = |rows: Vec<LogLine>| {
        ModelRc::new(VecModel::from(vec![SurfaceTab {
            key: "chat".into(),
            applied_count: i32::try_from(rows.len()).expect("small"),
            log: ModelRc::new(VecModel::from(rows)),
            ..SurfaceTab::default()
        }]))
    };
    ui.set_surfaces(log(vec![row("a rejoined", false)]));
    let _shown = show_headless(&ui);
    assert!(labelled(&ui, "Do not show again").is_empty(), "a plain system line");

    ui.set_surfaces(log(vec![row("a rejoined", false), row("wake: test", true)]));
    let hidden = Rc::new(std::cell::Cell::new(0));
    let seen = hidden.clone();
    ui.on_wake_lines_hide(move || seen.set(seen.get() + 1));
    let links = labelled(&ui, "Do not show again");
    assert_eq!(links.len(), 1, "beside the wake line only");
    click(&ui, &links[0]);
    assert_eq!(hidden.get(), 1);
}
