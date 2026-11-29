// SPDX-License-Identifier: GPL-3.0-or-later
//! The recovery checklist and the backup/restore modals, headless.

use super::*;

/// The rejoiner's checklist (recovery_auto_approval.md §5): the session's
/// `RecoverState` becomes per-seat rows plus the have/need counters, and
/// an empty state clears the rows again.
#[test]
fn the_recover_checklist_maps_seats_and_counts() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let sv = SessionView {
        recover: molt_core::RecoverState {
            member: "petra".to_string(),
            need: 3,
            seats: vec![
                molt_core::RecoverSeat { member: "walter".to_string(), approved: true },
                molt_core::RecoverSeat { member: "petra".to_string(), approved: true },
                molt_core::RecoverSeat { member: "vera".to_string(), approved: false },
            ],
            replaces: String::new(),
            log: Vec::new(),
        },
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert_eq!((ui.get_rv_have(), ui.get_rv_need()), (2, 3));
    let rows = ui.get_rv_seats();
    let got: Vec<(String, bool)> = (0..rows.row_count())
        .filter_map(|i| rows.row_data(i))
        .map(|r| (r.member.to_string(), r.approved))
        .collect();
    assert_eq!(
        got,
        vec![
            ("walter".to_string(), true),
            ("petra".to_string(), true),
            ("vera".to_string(), false)
        ],
        "roster order, per-seat approval"
    );

    // a fresh recovery clears the list (RecoverStart resets the state)
    apply_session(&ui, &SessionView::default(), true, &chat_ui);
    assert_eq!(ui.get_rv_seats().row_count(), 0);
    assert_eq!((ui.get_rv_have(), ui.get_rv_need()), (0, 0));
}

/// Restore-from-backup (recovery_auto_approval.md §7): the Settings ›
/// Backup modal's state machine — a confirm without a phrase starts
/// nothing; with one it hands ("s3", the orphan's id, the phrase) to the
/// real restore pipeline, leads to the Restore screen, and drops the
/// phrase. Runs on the dev-ui chain (`ElementHandle` needs the
/// interpreter's debug info).
#[cfg(feature = "live-preview")]
#[test]
fn the_backup_restore_modal_drives_the_s3_pipeline() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let calls: Rc<RefCell<Vec<(String, String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let c = calls.clone();
        ui.on_restore_start(move |way, target, secret| {
            c.borrow_mut().push((way.to_string(), target.to_string(), secret.to_string()));
        });
    }
    let navs: Rc<RefCell<Vec<AppScreen>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let n = navs.clone();
        ui.on_navigate(move |s| n.borrow_mut().push(s));
    }
    let label = ui.global::<Strings>().get_bk_restore().to_string();
    assert!(!label.is_empty(), "the label must be applied before searching");
    let _shown = show_headless(&ui);
    // control BEFORE the modal: nothing wears the label on this screen
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label.as_str())
            .next()
            .is_none(),
        "no restore affordance before the modal opens"
    );
    // an orphan row opened the modal
    ui.set_bk_restore_id("cafe01".into());
    ui.set_bk_restore_open(true);
    let click = |ui: &AppWindow| {
        let h = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            ui,
            label.as_str(),
        )
        .next()
        .expect("the modal's confirm button renders");
        let at = slint::LogicalPosition::new(
            h.absolute_position().x + h.size().width / 2.0,
            h.absolute_position().y + h.size().height / 2.0,
        );
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: at,
            button: slint::platform::PointerEventButton::Left,
        });
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: at,
            button: slint::platform::PointerEventButton::Left,
        });
    };
    // no phrase yet: the confirm is disarmed
    click(&ui);
    assert!(calls.borrow().is_empty(), "no phrase, no pipeline");
    assert!(ui.get_bk_restore_open(), "the modal stays up");
    // with the phrase: the REAL pipeline is asked, the modal closes,
    // the phrase is dropped, and the run view is next
    ui.set_bk_restore_seed("brave mole over the hills".into());
    click(&ui);
    assert_eq!(
        calls.borrow().as_slice(),
        &[(
            "s3".to_string(),
            "cafe01".to_string(),
            "brave mole over the hills".to_string()
        )],
        "confirm hands way/target/phrase to restore-start"
    );
    assert!(!ui.get_bk_restore_open(), "confirm closes the modal");
    assert_eq!(ui.get_bk_restore_seed().as_str(), "", "every way out drops the phrase");
    assert_eq!(navs.borrow().last(), Some(&AppScreen::Restore), "the run view is next");
}

/// The orphan row's restore affordance lives IN the local column (user
/// decision 2026-08-24) and must FIT the row — the old trailing button
/// sat beyond the table's column budget and was clipped invisible on
/// every build (the "kein Knopf zu sehen" field report), worse under
/// ui-scale. Measured at a scaled app font, dev-ui chain.
#[cfg(feature = "live-preview")]
#[test]
fn the_orphan_restore_button_sits_in_the_local_column_and_fits() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.global::<Theme>().set_fs_app(20.0); // ui-scale ≈ 1.43, the field setup
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let (sv, _id) = sv_backup_orphan();
    apply_session(&ui, &sv, true, &chat_ui);
    ui.set_screen(AppScreen::Settings);
    ui.set_set_tab(2);
    let _shown = show_headless(&ui);
    let btn = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "AppWindow::bkr-btn",
    )
    .next()
    .expect("the orphan row renders its restore button");
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "AppWindow::bk-row",
    )
    .collect();
    assert_eq!(rows.len(), 2, "orphan + foreign row render");
    let row = &rows[0];
    let btn_right = btn.absolute_position().x + btn.size().width;
    let row_right = row.absolute_position().x + row.size().width;
    assert!(
        btn.size().width > 0.0 && btn_right <= row_right + 0.5,
        "the restore button must fit inside its row: button right {btn_right} vs row right {row_right}"
    );
    // …and the last COLUMN stays inside too (the pre-fix budget ignored
    // the ui-scale of the fixed columns, clipping the row's tail)
    for r in &rows {
        assert!(
            r.absolute_position().x + r.size().width <= 1200.0,
            "a row never overflows the window"
        );
    }
}

/// A double-click anywhere on an orphan row arms the same restore modal
/// as the button (user decision 2026-08-24); a foreign-key row (no
/// workspace id) stays inert.
#[cfg(feature = "live-preview")]
#[test]
fn a_double_click_on_an_orphan_row_arms_the_restore_modal() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let (sv, id) = sv_backup_orphan();
    apply_session(&ui, &sv, true, &chat_ui);
    ui.set_screen(AppScreen::Settings);
    ui.set_set_tab(2);
    let _shown = show_headless(&ui);
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "AppWindow::bk-row",
    )
    .collect();
    let dclick = |row: &i_slint_backend_testing::ElementHandle| {
        let at = slint::LogicalPosition::new(
            // between the columns, not on the button
            row.absolute_position().x + row.size().width * 0.6,
            row.absolute_position().y + row.size().height / 2.0,
        );
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
        for _ in 0..2 {
            ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed {
                position: at,
                button: slint::platform::PointerEventButton::Left,
            });
            ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: at,
                button: slint::platform::PointerEventButton::Left,
            });
        }
    };
    // the foreign-key row (sorted last) stays inert
    dclick(&rows[1]);
    assert!(!ui.get_bk_restore_open(), "a foreign key has nothing to restore");
    // the orphan row arms the modal with ITS id
    dclick(&rows[0]);
    assert!(ui.get_bk_restore_open(), "double-click arms the restore modal");
    assert_eq!(ui.get_bk_restore_id().as_str(), id, "the row's own id");
}

/// A running rejoin can be aborted: the callback reaches its handler and
/// the cancel notice clears the run.
#[test]
fn a_running_rejoin_has_an_abort_button() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    ui.set_rv_running(true);
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    let c = cancelled.clone();
    ui.on_recover_cancel(move || c.set(true));
    ui.invoke_recover_cancel();
    assert!(cancelled.get(), "the button's callback reaches the handler");
    let sv = SessionView { notice: "recover-cancelled".to_string(), ..SessionView::default() };
    apply_session(&ui, &sv, true, &chat_ui);
    assert!(!ui.get_rv_running(), "the cancel notice ends the run");
}

/// A rejoin says whether it replaces a local copy, and a phrase that does
/// not fit the link names whose seat the link is for.
#[test]
fn a_rejoin_names_its_workspace_and_a_foreign_link() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let sv = SessionView {
        recover: molt_core::RecoverState {
            replaces: "Drei".to_string(),
            log: vec!["checkpoint part 1/3".to_string()],
            ..Default::default()
        },
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert_eq!(ui.get_rv_replaces().as_str(), "Drei");
    assert_eq!(ui.get_rv_log().row_count(), 1, "the step log shows");
    ui.set_rv_member("petra".into());
    let sv = SessionView {
        notice: "recover-failed:the phrase does not derive this seat's identity key".to_string(),
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert!(ui.get_rv_error().contains("petra"), "{}", ui.get_rv_error());
}

/// A refused request whose consent was spent or is stale says the link is
/// outdated, not the coordinator's internal words.
#[test]
fn an_outdated_link_says_so() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let sv = SessionView {
        language: "de".to_string(),
        notice: "recover-failed:the coordinator refused the request: restore consent is spent for petra".to_string(),
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert!(ui.get_rv_error().contains("Link veraltet"), "{}", ui.get_rv_error());
}

/// B4: a coordinator that lost the attempt (restart) answers `link
/// outdated`; the rejoiner reads one fact.
#[test]
fn a_lost_attempt_reads_as_an_outdated_link() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let sv = SessionView {
        notice: "recover-failed:the coordinator refused the request: link outdated".to_string(),
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert_eq!(ui.get_rv_error().as_str(), "Link outdated - ask for a new link.");
}

/// Review R2: a cancel after the re-admission sealed reads as one fact.
#[test]
fn a_cancel_after_the_seal_reads_as_new_link_needed() {
    i_slint_backend_testing::init_no_event_loop();
    for (lang, want) in [
        ("en", "Already re-admitted - ask for a new link."),
        ("de", "Bereits wieder aufgenommen - neuen Link anfordern."),
    ] {
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, i32::from(lang == "de"));
        let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
        let sv = SessionView {
            language: lang.to_string(),
            notice: "recover-failed:already re-admitted - a new link is needed".to_string(),
            ..SessionView::default()
        };
        apply_session(&ui, &sv, true, &chat_ui);
        assert_eq!(ui.get_rv_error().as_str(), want);
    }
}

/// F2 (v0.1.1): a cancel after Ready, before the seal was seen, does not
/// read as a clean cancel.
#[test]
fn a_cancel_after_ready_reads_as_maybe_readmitted() {
    i_slint_backend_testing::init_no_event_loop();
    for (lang, want) in [
        ("en", "Cancelled - the seat may already be re-admitted."),
        ("de", "Abgebrochen - der Sitz ist vielleicht schon wieder aufgenommen."),
    ] {
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, i32::from(lang == "de"));
        let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
        let sv = SessionView {
            language: lang.to_string(),
            notice: "recover-failed:cancelled - the seat may already be re-admitted".to_string(),
            ..SessionView::default()
        };
        apply_session(&ui, &sv, true, &chat_ui);
        assert_eq!(ui.get_rv_error().as_str(), want);
    }
}

/// B2/B3 notices reach the GUI as one compact fact each, in both languages.
#[test]
fn an_evicted_or_locked_out_seat_says_so() {
    i_slint_backend_testing::init_no_event_loop();
    for (lang, notice, want) in [
        ("en", "seat-evicted", "Seat restored elsewhere - rejoin with a link."),
        ("de", "seat-evicted", "Sitz anderswo wiederhergestellt - mit Link neu beitreten."),
        ("en", "seat-locked-out", "Locked out of the group - rejoin with a link."),
        ("de", "seat-locked-out", "Aus der Gruppe ausgesperrt - mit Link neu beitreten."),
        ("en", "seat-restored-elsewhere", "Seat restored on another device - this one is read-only."),
        ("de", "seat-restored-elsewhere", "Sitz auf anderem Gerät wiederhergestellt - dieses ist schreibgeschützt."),
    ] {
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, i32::from(lang == "de"));
        let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
        let sv = SessionView { language: lang.to_string(), notice: notice.to_string(), ..SessionView::default() };
        apply_session(&ui, &sv, true, &chat_ui);
        assert_eq!(ui.get_toast_text().as_str(), want);
    }
}
