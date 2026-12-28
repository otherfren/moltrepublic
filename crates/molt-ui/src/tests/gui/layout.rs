// SPDX-License-Identifier: GPL-3.0-or-later
//! Geometry and scaling invariants, measured headless.

use super::*;

/// **Organization → Accepted: the Value column must never overrun its
/// cell.** A description change carries a whole sentence as its value;
/// an unwrapped `Text` reports that whole line as its PREFERRED width,
/// which pushes the row past the table instead of eliding inside it.
#[cfg(feature = "live-preview")]
#[test]
fn a_long_accepted_value_elides_inside_its_cell() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("organization".into());
    ui.set_selected_view("accepted".into());
    // a seat description is typed into a multi-line box, so its value
    // can carry NEWLINES — a table cell that renders them is three
    // lines tall inside a 40px row and paints over its neighbours
    let long = "Baut an der Autistenzentrale\nund schreibt die Protokolle,\n\
         erreichbar meistens nachts, Zeitzone egal, und noch ein Satz \
         damit die Zelle ganz sicher zu schmal wird";
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "organization".into(),
        applied_count: 1,
        accepted: ModelRc::new(VecModel::from(vec![ProposalRow {
            id: 1,
            text: "Member description".into(),
            proposed: long.into(),
            ..ProposalRow::default()
        }])),
        ..SurfaceTab::default()
    }])));
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);

    let table = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
        &ui,
        "DecisionTable",
    )
    .next()
    .expect("the decided-votes table must render");
    let cell = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "DecisionTable::dt-value",
    )
    .next()
    .expect("the value cell must render");
    let right = cell.absolute_position().x + cell.size().width;
    let edge = table.absolute_position().x + table.size().width;
    eprintln!(
        "value cell {:?} w={} right={right} table right={edge}",
        cell.absolute_position(),
        cell.size().width
    );
    assert!(
        right <= edge,
        "the value ran {}px past the table",
        right - edge
    );
}

/// **The chat presence strip: the pill follows the name, and the
/// last-seen label never leaves it.** A seat name is free text, and an
/// unelided `Text` reports the WHOLE name as its preferred width - so a
/// long name pushed itself and the last-seen label straight out of the
/// fixed 150px pill (reported 2026-08-22). Two things are pinned: the
/// column follows the longest name, and inside a pill the NAME is what
/// gives way - the last-seen label stays visible.
#[cfg(feature = "live-preview")]
#[test]
fn a_long_member_name_grows_its_pill_and_keeps_the_last_seen_label() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("chat".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "chat".into(),
        ..SurfaceTab::default()
    }])));
    apply_strings(&ui, 0);

    let seat = |name: &str, last: &str| MemberSync {
        name: name.into(),
        last: last.into(),
        state: 0,
        ..Default::default()
    };
    let measure = |ui: &AppWindow| -> Vec<(f32, f32, f32)> {
        let pills: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
            ui,
            "MemberPill",
        )
        .collect();
        let names: Vec<_> =
            i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "MemberPill::mp-name")
                .collect();
        let lasts: Vec<_> =
            i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "MemberPill::mp-last")
                .collect();
        assert_eq!(pills.len(), names.len(), "every pill renders its name");
        assert_eq!(pills.len(), lasts.len(), "every pill renders its last-seen");
        pills
            .iter()
            .zip(names.iter())
            .zip(lasts.iter())
            .map(|((p, n), l)| {
                let edge = p.absolute_position().x + p.size().width;
                let name_right = n.absolute_position().x + n.size().width;
                let last_right = l.absolute_position().x + l.size().width;
                eprintln!(
                    "pill w={} right={edge} | name w={} right={name_right} | last w={} right={last_right}",
                    p.size().width,
                    n.size().width,
                    l.size().width
                );
                assert!(
                    name_right <= edge,
                    "the name ran {}px past its pill",
                    name_right - edge
                );
                assert!(
                    l.size().width > 1.0 && last_right <= edge,
                    "the last-seen label is {}px wide and ends {}px past the pill",
                    l.size().width,
                    last_right - edge
                );
                // and it is PARKED at the right edge, so the labels line
                // up down the grid instead of drifting with the name
                assert!(
                    last_right >= edge - 12.0,
                    "the last-seen label floats {}px short of the pill edge",
                    edge - last_right
                );
                (p.size().width, n.size().width, l.size().width)
            })
            .collect()
    };

    ui.set_active_members(ModelRc::new(VecModel::from(vec![
        seat("ada", "2 min ago"),
        seat("bob", "just now"),
    ])));
    let _shown = show_headless(&ui);
    let short = measure(&ui);

    // a name of ordinary length still fits, but the pill has to GROW for
    // it instead of cutting it off at the 150px column
    ui.set_active_members(ModelRc::new(VecModel::from(vec![
        seat("bartholomaeus-von-habsburg", "2 min ago"),
        seat("bob", "just now"),
    ])));
    let grown = measure(&ui);
    assert!(
        grown[0].0 > short[0].0 + 10.0,
        "the pill did not follow the name: {}px vs {}px",
        grown[0].0,
        short[0].0
    );

    // past every sane cap the NAME elides - the last-seen label stays
    // (measure() asserts it for every pill)
    ui.set_active_members(ModelRc::new(VecModel::from(vec![
        seat(&"x".repeat(300), "2 min ago"),
        seat("bob", "just now"),
    ])));
    let huge = measure(&ui);
    assert!(
        huge[0].1 < 2000.0,
        "the name was not elided: {}px",
        huge[0].1
    );

    // a cut name is not a lost name: hovering the pill spells it out in
    // the window-topmost hint overlay
    let pill = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
        &ui,
        "MemberPill",
    )
    .next()
    .expect("the strip renders its pills");
    let at = slint::LogicalPosition::new(
        pill.absolute_position().x + pill.size().width / 2.0,
        pill.absolute_position().y + pill.size().height / 2.0,
    );
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
    assert_eq!(
        ui.global::<HintTip>().get_label().to_string(),
        "x".repeat(300),
        "the elided name must read in full on hover"
    );
}

/// **Every button must survive a bigger font.** The app font is a
/// setting (9-28px); a button whose height or width is a hardcoded
/// pixel count keeps the box of the 14px default while its label grows
/// inside it - which is how the operator met a cut-off "Entschlüsseln"
/// on the Open screen. Two invariants, measured on the real layout:
/// a button's label stays INSIDE the button, and no two buttons
/// overlap (a button taller than its fixed row lands on its neighbour).
/// The Open screen's phrase is a PULL: the reveal button asks the engine
/// (`reveal-seed` with the selected id), the answer lands in `open-seed`,
/// and hiding drops the phrase from the window again.
#[cfg(feature = "live-preview")]
#[test]
fn the_details_panel_pulls_the_phrase_and_drops_it_on_hide() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Open);
    ui.set_ws_list(ModelRc::new(VecModel::from(vec![WorkspaceItem {
        id: "a".into(),
        name: "First".into(),
        has_seed: true,
        ..WorkspaceItem::default()
    }])));
    ui.set_open_selected(0);
    ui.set_open_id("a".into());
    ui.set_open_has_seed(true);
    let asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let a = asked.clone();
        ui.on_reveal_seed(move |id| a.borrow_mut().push(id.to_string()));
    }
    let _shown = show_headless(&ui);
    let click = |label: String| {
        let h = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label.as_str())
            .next()
            .expect("the button renders");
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
    click(ui.global::<Strings>().get_ow_seed_show().to_string());
    assert_eq!(asked.borrow().as_slice(), ["a"], "the panel asks for the selected id");
    assert_eq!(ui.get_open_seed(), "", "nothing shown before the answer");
    // the engine's answer
    ui.set_open_seed("word1 word2".into());
    ui.set_seed_shown(true);
    click(ui.global::<Strings>().get_ow_seed_hide().to_string());
    assert!(!ui.get_seed_shown());
    assert_eq!(ui.get_open_seed(), "", "hiding drops the phrase");
    assert_eq!(asked.borrow().len(), 1, "hiding asks nothing");
}

/// A phrase that comes late stays out of a panel chosen since, and off
/// another screen.
#[cfg(feature = "live-preview")]
#[test]
fn a_late_phrase_shows_only_in_the_panel_that_asked() {
    use crate::actions::workspace::{land_seed, seed_asked};
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Open);
    ui.set_ws_list(ModelRc::new(VecModel::from(vec![WorkspaceItem {
        id: "a".into(),
        name: "First".into(),
        has_seed: true,
        ..WorkspaceItem::default()
    }])));
    let _shown = show_headless(&ui);
    let choose = || {
        let row = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "First").next().expect("the row");
        super::click(&ui, &row);
    };
    let seed = || Ok(molt_core::Reply::Seed { seed: "word1 word2".into() });
    choose();
    assert_eq!(ui.get_open_id(), "a");
    let there = seed_asked(&ui);
    // a click on the chosen row lets it go
    choose();
    choose();
    assert_eq!(ui.get_open_id(), "a");
    land_seed(&ui, &there, seed());
    assert_eq!((ui.get_open_seed().as_str(), ui.get_seed_shown()), ("", false), "chosen again");

    let there = seed_asked(&ui);
    ui.set_screen(AppScreen::Settings);
    land_seed(&ui, &there, seed());
    assert_eq!(ui.get_open_seed(), "", "another screen");
    ui.set_screen(AppScreen::Open);
    land_seed(&ui, &there, seed());
    assert_eq!(ui.get_open_seed(), "word1 word2");
}

#[cfg(feature = "live-preview")]
#[test]
fn every_button_keeps_its_label_at_the_largest_font() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    apply_strings(&ui, 1); // German: the longest labels in the app
    // the biggest size the stepper offers
    ui.global::<Theme>().set_fs_app(28.0);
    ui.set_screen(AppScreen::Open);
    ui.set_ws_list(ModelRc::new(VecModel::from(vec![
        WorkspaceItem {
            id: "a".into(),
            name: "Erste Republik".into(),
            detail: "2-of-3".into(),
            status: "Synchronisiert".into(),
            synced: true,
            backup: "vor 30 Min.".into(),
            ..WorkspaceItem::default()
        },
        WorkspaceItem {
            id: "b".into(),
            name: "Zweite Republik".into(),
            detail: "3-of-5".into(),
            status: "Offline".into(),
            encrypted: true,
            backup: "nie".into(),
            ..WorkspaceItem::default()
        },
    ])));
    let _shown = show_headless(&ui);
    let mut checked = assert_buttons_scale(&ui, "open");
    assert!(checked > 3, "the Open screen must render its buttons");

    // the choice screen and the three wizards, step by step
    ui.set_screen(AppScreen::Choice);
    checked += assert_buttons_scale(&ui, "choice");
    for (screen, steps, set) in [
        (AppScreen::Create, 4, 0),
        (AppScreen::Join, 3, 1),
        (AppScreen::Restore, 4, 2),
    ] {
        ui.set_screen(screen);
        for step in 0..steps {
            match set {
                0 => ui.set_cw_step(step),
                1 => ui.set_jw_step(step),
                _ => ui.set_rw_step(step),
            }
            checked += assert_buttons_scale(&ui, &format!("{screen:?} step {step}"));
        }
    }

    // the main screen, one pass per surface - WITH rows in them: the
    // buttons that sit inside chat rows, proposal cards and the members
    // table are exactly the ones a fixed row height would squash
    let log = ModelRc::new(VecModel::from(vec![
        LogLine {
            id: "aa".repeat(16).into(),
            lead: "bartholomaeus".into(),
            text: "Erste Nachricht in der Republik".into(),
            when: "2026-08-22 13:37 (gerade eben)".into(),
            first: true,
            quote: -1,
            patch_id: -1,
            ..LogLine::default()
        },
        LogLine {
            id: "bb".repeat(16).into(),
            lead: "petra".into(),
            text: "Zweite Nachricht".into(),
            when: "2026-08-22 13:38 (gerade eben)".into(),
            first: true,
            own: true,
            quote: -1,
            patch_id: -1,
            ..LogLine::default()
        },
    ]));
    let votes = ModelRc::new(VecModel::from(vec![
        ProposalRow {
            id: 1,
            text: "Mitgliedsbeschreibung ändern".into(),
            proposed: "ein neuer Satz".into(),
            ..ProposalRow::default()
        },
        ProposalRow {
            id: 2,
            text: "Relais aufnehmen".into(),
            proposed: "wss://relay.example".into(),
            ..ProposalRow::default()
        },
    ]));
    let surfaces: Vec<SurfaceTab> = ["chat", "organization", "memory", "vault", "quests"]
        .iter()
        .map(|k| SurfaceTab {
            key: (*k).into(),
            log: log.clone(),
            pending: votes.clone(),
            accepted: votes.clone(),
            pending_count: 2,
            applied_count: 2,
            ..SurfaceTab::default()
        })
        .collect();
    ui.set_surfaces(ModelRc::new(VecModel::from(surfaces.clone())));
    ui.set_org_members(ModelRc::new(VecModel::from(vec![
        MemberRow {
            name: "bartholomaeus".into(),
            last: "vor 2 Min.".into(),
            ..MemberRow::default()
        },
        MemberRow {
            name: "petra".into(),
            last: "22.07.2026".into(),
            ..MemberRow::default()
        },
    ])));
    // the tables whose rows carry buttons - uploads, backups, the relay
    // pickers - are exactly the fixed-height rows a bigger font bursts
    ui.set_org_uploads(ModelRc::new(VecModel::from(vec![UploadRow {
        id: "cc".repeat(16).into(),
        name: "protokoll.pdf".into(),
        user: "bartholomaeus".into(),
        date: "2026-08-22".into(),
        kind: "PDF".into(),
        size: "1.2 MiB".into(),
        available: true,
        online: true,
        expires: "in 13 Tagen".into(),
        ..UploadRow::default()
    }])));
    ui.set_bk_rows(ModelRc::new(VecModel::from(vec![BackupRow {
        id: "a".into(),
        local: "Erste Republik".into(),
        remote: "erste.molt.enc".into(),
        has_local: true,
        size: "1.8 MiB".into(),
        ..BackupRow::default()
    }])));
    ui.set_cw_relay_picks(ModelRc::new(VecModel::from(vec![RelayPick {
        url: "wss://relay.example".into(),
        picked: true,
    }])));
    ui.set_screen(AppScreen::Main);
    for s in &surfaces {
        ui.set_selected_surface(s.key.clone());
        for view in ["", "members", "pending", "accepted", "today"] {
            ui.set_selected_view(view.into());
            checked += assert_buttons_scale(&ui, &format!("main/{}/{view}", s.key));
        }
    }

    // and the settings screen
    ui.set_screen(AppScreen::Settings);
    checked += assert_buttons_scale(&ui, "settings");
    // a sweep that silently stopped finding buttons proves nothing
    assert!(checked > 40, "only {checked} buttons were measured");
}

/// The measured invariants, so every screen can be checked the same
/// way: a label inside its button, and no two buttons overlapping.
#[cfg(feature = "live-preview")]
fn assert_buttons_scale(ui: &AppWindow, screen: &str) -> usize {
    let buttons: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "AppButton")
            .filter(|b| b.size().width > 0.0 && b.size().height > 0.0)
            .collect();
    // the other controls sit in the SAME rows and scale by the same
    // token: a field that outgrows its row lands on the button next to
    // it, so they all go into the overlap check
    let controls: Vec<_> = ["AppField", "AppDropdown", "AppStepper", "AppCheck"]
        .iter()
        .flat_map(|t| {
            i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, t)
                .filter(|c| c.size().width > 0.0 && c.size().height > 0.0)
                .collect::<Vec<_>>()
        })
        .chain(buttons.iter().cloned())
        .collect();
    let labels: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "AppButton::abtn-label")
            .filter(|l| l.size().width > 0.0)
            .collect();
    let rect = |e: &i_slint_backend_testing::ElementHandle| {
        let p = e.absolute_position();
        let s = e.size();
        (p.x, p.y, p.x + s.width, p.y + s.height)
    };
    for l in &labels {
        let (lx0, ly0, lx1, ly1) = rect(l);
        // the button this label belongs to: the label sits on its
        // line, so take the button whose vertical span holds the
        // label's middle and whose left edge is the nearest one left
        // of the label (an overflowing label still STARTS inside)
        let mid = (ly0 + ly1) / 2.0;
        let owner = buttons
            .iter()
            .filter(|b| {
                let (bx0, by0, _, by1) = rect(b);
                bx0 <= lx0 + 0.5 && by0 <= mid && mid <= by1
            })
            .max_by(|a, b| {
                rect(a)
                    .0
                    .partial_cmp(&rect(b).0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some(owner) = owner else { continue };
        let (bx0, by0, bx1, by1) = rect(owner);
        assert!(
            lx1 <= bx1 + 0.5 && ly1 <= by1 + 0.5 && lx0 >= bx0 - 0.5 && ly0 >= by0 - 0.5,
            "{screen}: the label \"{}\" ({lx0},{ly0})-({lx1},{ly1}) breaks out of its \
             button ({bx0},{by0})-({bx1},{by1})",
            l.accessible_label().unwrap_or_default()
        );
    }
    for (i, a) in controls.iter().enumerate() {
        for b in controls.iter().skip(i + 1) {
            let (ax0, ay0, ax1, ay1) = rect(a);
            let (bx0, by0, bx1, by1) = rect(b);
            let overlap = ax0 < bx1 - 0.5
                && bx0 < ax1 - 0.5
                && ay0 < by1 - 0.5
                && by0 < ay1 - 0.5;
            assert!(
                !overlap,
                "{screen}: two controls overlap - {} ({ax0},{ay0})-({ax1},{ay1}) and \
                 {} ({bx0},{by0})-({bx1},{by1})",
                a.type_name().unwrap_or_default(),
                b.type_name().unwrap_or_default()
            );
        }
    }
    buttons.len()
}

/// **A hint must not outlive the pointer.** The nav rows write the
/// window-topmost `HintTip` overlay on hover and clear it on leave -
/// but the clear was guarded by comparing the tip's ANCHOR to the
/// row's current position, so a row that moved while hovered (the nav
/// expands its sub-views on a click, a list scrolls) could never
/// recognize its own tip again and the bubble stayed on screen for
/// good. Pinned here: leaving the row clears it, and so does leaving
/// the window - even after the row moved underneath the pointer.
#[cfg(feature = "live-preview")]
#[test]
fn a_nav_hint_disappears_when_the_pointer_leaves_the_row() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1000, 700));
    apply_strings(&ui, 1);
    // big font + long names: the nav label elides, which is what makes
    // the expanded row write a hint at all
    ui.global::<Theme>().set_fs_app(24.0);
    let views = ModelRc::new(VecModel::from(vec![
        ViewItem {
            key: "status".into(),
            name: "Status".into(),
            ..ViewItem::default()
        },
        ViewItem {
            key: "members".into(),
            name: "Mitglieder".into(),
            ..ViewItem::default()
        },
    ]));
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![
        SurfaceTab {
            key: "organization".into(),
            name: "Organisation der Republik".into(),
            views: views.clone(),
            ..SurfaceTab::default()
        },
        SurfaceTab {
            key: "chat".into(),
            name: "Unterhaltung und Beschlüsse".into(),
            views: views.clone(),
            ..SurfaceTab::default()
        },
    ])));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("organization".into());
    let _shown = show_headless(&ui);

    let rows: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SurfaceRow")
            .filter(|r| r.size().width > 0.0)
            .collect();
    assert!(rows.len() >= 2, "the nav must render its rows");
    // a hover change reaches the `changed` handlers on the next frame -
    // headless, that frame is `mock_elapsed_time` (it runs the change
    // trackers), which the real app gets for free from its render loop
    let frame = || {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    };
    let hover = |ui: &AppWindow, e: &i_slint_backend_testing::ElementHandle| {
        let p = e.absolute_position();
        let s = e.size();
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(
                    p.x + s.width / 2.0,
                    p.y + s.height / 2.0,
                ),
            });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    };
    let leave = |ui: &AppWindow| {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(900.0, 400.0),
            });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    };
    let tip = |ui: &AppWindow| ui.global::<HintTip>().get_label().to_string();

    // 1. plain enter/leave
    hover(&ui, &rows[1]);
    assert!(!tip(&ui).is_empty(), "hovering a cut nav label shows its hint");
    leave(&ui);
    assert_eq!(tip(&ui), "", "the hint must go when the pointer leaves");

    // 2. the row MOVES while hovered - a bigger font resizes every nav
    //    row, so the hovered one is somewhere else by the time the
    //    pointer leaves. This is the case the old anchor-guard could
    //    not clear (it compared the tip's anchor to the row's CURRENT
    //    position), and it is deliberately not one of the navigations
    //    that drop the hint outright.
    let before = rows[1].absolute_position().y;
    hover(&ui, &rows[1]);
    assert!(!tip(&ui).is_empty(), "hint is up again");
    ui.global::<Theme>().set_fs_app(20.0);
    frame();
    let moved: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SurfaceRow")
            .filter(|r| r.size().width > 0.0)
            .collect();
    assert_ne!(
        moved[1].absolute_position().y,
        before,
        "the fixture must actually move the row"
    );
    leave(&ui);
    assert_eq!(tip(&ui), "", "a hint whose row moved must still clear");

    // 3. the pointer leaves the WINDOW (the nav sits at the left edge,
    //    so this is the ordinary way out of it)
    hover(&ui, &moved[1]);
    assert!(!tip(&ui).is_empty(), "hint is up again");
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerExited);
    frame();
    assert_eq!(tip(&ui), "", "leaving the window must clear the hint");
}

/// **Organization -> Status: the gated-settings card.** Its rows are
/// label + value + pencil inside a 300px card; an unelided label
/// reports its whole line as the row's preferred width and shoves the
/// pencil through the card's border (reported 2026-08-23). The label
/// is what gives way, and the pencils line up on one right edge.
#[cfg(feature = "live-preview")]
#[test]
fn the_org_settings_pencils_stay_inside_the_card_and_line_up() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    apply_strings(&ui, 1); // German: the long "Chat löschen nach" line
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("organization".into());
    ui.set_selected_view("status".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "organization".into(),
        name: "Organisation".into(),
        ..SurfaceTab::default()
    }])));
    ui.set_org_chat_retention(30);
    ui.set_org_relays(ModelRc::new(VecModel::from(vec![
        slint::SharedString::from("wss://relay.example"),
    ])));
    let _shown = show_headless(&ui);

    for font in [14.0_f32, 24.0] {
        ui.global::<Theme>().set_fs_app(font);
        let card = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
            &ui,
            "OrgSettingsCard",
        )
        .find(|c| c.size().width > 0.0)
        .expect("the gated-settings card must render");
        let edge = card.absolute_position().x + card.size().width;
        let pencils: Vec<_> =
            i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppButton")
                .filter(|b| {
                    let p = b.absolute_position();
                    b.size().width > 0.0
                        && p.x >= card.absolute_position().x - 1.0
                        && p.y >= card.absolute_position().y - 1.0
                        && p.y <= card.absolute_position().y + card.size().height + 1.0
                })
                .collect();
        assert_eq!(pencils.len(), 3, "font {font}: relays + chat + thread retention pencil");
        let mut rights = Vec::new();
        for b in &pencils {
            let right = b.absolute_position().x + b.size().width;
            assert!(
                right <= edge,
                "font {font}: the pencil ran {}px through the card border",
                right - edge
            );
            rights.push(right);
        }
        assert!(
            rights.iter().all(|r| (r - rights[0]).abs() < 1.0),
            "font {font}: the pencils are not aligned: {rights:?}"
        );

        // and EVERY pencil in the pane's right-hand column shares that
        // edge - they read as one column, so a panel with its own
        // padding staggers visibly against its neighbours
        let column: Vec<f32> =
            i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppButton")
                .filter(|b| {
                    let (w, h) = (b.size().width, b.size().height);
                    let right = b.absolute_position().x + w;
                    // square = one of the ✎ pencils, not a labelled button
                    w > 0.0 && (w - h).abs() < 1.0 && (edge - right).abs() < 60.0
                })
                .map(|b| b.absolute_position().x + b.size().width)
                .collect();
        assert!(column.len() >= 4, "font {font}: found {} pencils", column.len());
        let (lo, hi) = column.iter().fold((f32::MAX, f32::MIN), |(lo, hi), r| {
            (lo.min(*r), hi.max(*r))
        });
        assert!(
            hi - lo < 1.0,
            "font {font}: the pencil column staggers by {}px: {column:?}",
            hi - lo
        );
    }
}

/// The decided-votes table is an INDEX: one line per decision. A seat
/// description is typed into a multi-line box (`Ich bin der Peter\n!`
/// is what the operator's node actually holds), and rendering that
/// newline made the 40px row two lines tall. The CARD keeps the real
/// shape — sign-what-you-see reads the value as it will be applied.
#[test]
fn a_decided_rows_value_reads_as_one_line_while_the_card_keeps_the_shape() {
    let data = ProposalRowData {
        current: "Ich bin der Peter\n!".to_string(),
        proposed: "erste\n\nzweite   dritte".to_string(),
        ..ProposalRowData::default()
    };
    let row = to_decided_row(&data);
    assert_eq!(row.current.as_str(), "Ich bin der Peter !");
    assert_eq!(row.proposed.as_str(), "erste zweite dritte");
    let card = to_proposal_row(&data);
    assert!(
        card.proposed.as_str().contains('\n'),
        "the vote card must show the value as it will be applied"
    );
}

/// **The settings tab bar wraps, the titles do not.** A tab title must
/// never break inside its own tab; when the row cannot hold them all,
/// the BAR takes a second row instead. Measured on the real geometry at
/// two window widths.
#[cfg(feature = "live-preview")]
#[test]
fn the_settings_tabs_stay_one_line_and_the_bar_wraps_when_it_must() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    ui.set_active_workspace("w".into());
    apply_strings(&ui, 1); // German — the widest titles
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    let _shown = show_headless(&ui);

    let rows_at = |ui: &AppWindow| -> Vec<f32> {
        let mut ys: Vec<f32> =
            i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "SettingsTab")
                .map(|t| t.absolute_position().y)
                .collect();
        ys.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
        ys.dedup_by(|a, b| (*a - *b).abs() < 1.0);
        ys
    };
    let tabs: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SettingsTab")
            .collect();
    assert_eq!(tabs.len(), 11, "eleven tabs with a workspace open");
    for t in &tabs {
        assert!(
            t.size().height <= 30.0,
            "a tab grew to {}px - its title wrapped inside the tab",
            t.size().height
        );
    }
    assert_eq!(rows_at(&ui).len(), 1, "1600px holds every tab in one row");
    let gap = tabs[1].absolute_position().x - tabs[0].absolute_position().x - tabs[0].size().width;

    // …and narrow enough, the BAR breaks instead of the titles
    ui.window().set_size(slint::PhysicalSize::new(700, 900));
    let narrow: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SettingsTab")
            .collect();
    assert_eq!(narrow.len(), 11, "no tab may disappear when the bar wraps");
    for t in &narrow {
        assert!(
            t.size().height <= 30.0,
            "a tab grew to {}px in the narrow bar",
            t.size().height
        );
    }
    let width = geometry(&ui, "AppWindow::set-tabs").2;
    let (mut rows, mut used) = (1, 0.0);
    for tab in &narrow {
        if used + tab.size().width > width {
            rows += 1;
            used = 0.0;
        }
        used += tab.size().width + gap;
    }
    assert!(rows > 1, "700px needs further rows");
    assert_eq!(rows_at(&ui).len(), rows, "use the fewest rows in tab order");
}

/// **Settings: the S3 credentials have their own tab.** "Backup" used
/// to carry two errands at once - WHEN/WHICH workspace is backed up,
/// and WHERE the bucket is. The endpoint, keys and bucket moved to
/// "S3 config"; the schedule stayed. Driven by real clicks on the real
/// bar (the tabs are found by type and ordered left to right - the
/// bar's transparent measuring texts carry the same titles, so looking
/// tabs up by their label would hit those instead).
#[cfg(feature = "live-preview")]
#[test]
fn the_s3_endpoint_moved_out_of_the_backup_tab_onto_its_own() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    let _shown = show_headless(&ui);

    let shown = |ui: &AppWindow, label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label)
            .next()
            .is_some()
    };
    let click_tab = |ui: &AppWindow, index: usize| {
        let mut tabs: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
            ui,
            "SettingsTab",
        )
        .collect();
        tabs.sort_by(|a, b| {
            a.absolute_position()
                .x
                .partial_cmp(&b.absolute_position().x)
                .expect("no NaN")
        });
        let tab = tabs.get(index).expect("the tab must render");
        let pos = tab.absolute_position();
        let size = tab.size();
        let at = slint::LogicalPosition::new(
            pos.x + size.width / 2.0,
            pos.y + size.height / 2.0,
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

    click_tab(&ui, 2); // Backup
    assert!(shown(&ui, "Automatic S3 backup"), "the schedule stays on Backup");
    assert!(!shown(&ui, "S3 endpoint"), "the endpoint left the Backup tab");
    assert!(!shown(&ui, "Access key"), "so did the keys");

    click_tab(&ui, 3); // S3 config
    assert!(shown(&ui, "S3 endpoint"), "the endpoint lives on the S3 tab");
    assert!(shown(&ui, "Access key"), "and so do the keys");
    assert!(shown(&ui, "Bucket"), "and the bucket");
    assert!(!shown(&ui, "Automatic S3 backup"), "the schedule did not follow");
}

/// The Vault pane, headless: a real vault's cards render, and a click on
/// "Seal a secret" opens its dialog.
#[cfg(feature = "live-preview")]
#[test]
fn the_vault_seal_button_opens_its_dialog() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("vault".into());
    ui.set_selected_view("secrets".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "vault".into(),
        ..SurfaceTab::default()
    }])));
    ui.set_vault_real(true);
    ui.set_vault_m(2);
    ui.set_vault_deposits(ModelRc::new(VecModel::from(
        ["one", "two"]
            .iter()
            .map(|n| VaultDepositRow {
                secret_id: (*n).into(),
                name: (*n).into(),
                state: 2,
                can_grant: true,
                ..VaultDepositRow::default()
            })
            .collect::<Vec<_>>(),
    )));
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);

    let cards = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "DepositCard")
        .count();
    assert_eq!(cards, 2, "the deposits render");
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "ConfirmModal")
            .next()
            .is_none(),
        "no dialog before the click"
    );

    let button = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "VaultPane::vt-seal-btn",
    )
    .next()
    .expect("the seal button must render");
    click(&ui, &button);
    assert!(ui.get_vt_seal_open(), "the seal dialog must open");
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "ConfirmModal")
            .next()
            .is_some(),
        "the seal dialog renders"
    );
    assert_eq!(ui.get_vt_seal_kind().as_str(), "text", "the kind starts at the first preset");
}

/// **Organization → Members: every row cell starts where its header
/// starts** - at every font (the header's spacers stayed 56/22/70/180px
/// while the rows scaled: "2 min ago" under "public key") and with long,
/// short and empty content (a content-sized stretch column drifts the
/// columns behind it).
#[cfg(feature = "live-preview")]
#[test]
fn the_members_table_header_lines_up_with_its_rows() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = members_window(false);
    ui.set_org_chain_governed(true);
    let seat = |name: &str, last: &str, uploads: i32| MemberRow {
        name: name.into(),
        id: "9f".repeat(8).into(),
        pk: "3c".repeat(32).into(),
        last: last.into(),
        uploads,
        desc: "Gründungsmitglied, Kassenwart und Protokoll.".into(),
        ..MemberRow::default()
    };
    ui.set_org_members(ModelRc::new(VecModel::from(vec![
        seat("walter", "2 min ago", 3),
        seat("bartholomaeus-von-habsburg", "22.07.2026", 0),
        seat("bo", "", 0),
    ])));

    let x_of = |id: &str| -> Vec<f32> {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, id)
            .filter(|e| e.size().width > 0.0)
            .map(|e| e.absolute_position().x)
            .collect()
    };
    for font in [14.0_f32, 20.0, 28.0] {
        ui.global::<Theme>().set_fs_app(font);
        for col in ["name", "desc", "id", "pk", "last", "uploads", "recover"] {
            let header = x_of(&format!("AppWindow::om-h-{col}"));
            let rows = x_of(&format!("AppWindow::om-r-{col}"));
            assert_eq!(header.len(), 1, "font {font}: one {col} header");
            assert_eq!(rows.len(), 3, "font {font}: three {col} cells");
            for (i, x) in rows.iter().enumerate() {
                assert!(
                    (x - header[0]).abs() < 1.0,
                    "font {font}: column {col} row {i} starts at {x}, its header at {}",
                    header[0]
                );
            }
        }
    }
}

/// **Settings → MCP: the read-only key sits under the seat key.**
/// `knowledge_base_scale.md` §4.7 - one block, Issue while there is none,
/// Rotate once there is, and Revoke that only bites on a live key. The
/// two keys must never share a control: revoking the read key while the
/// seat key is what got rotated is exactly the confusion this guards.
#[cfg(feature = "live-preview")]
#[test]
fn the_mcp_tab_carries_its_own_read_only_key() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    ui.set_set_tab(6);
    ui.set_cfg_mcp_token("seatkey".into());
    ui.set_cfg_mcp_read_token("".into());
    let _shown = show_headless(&ui);

    let shown = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .is_some()
    };
    assert!(shown("API token"), "the seat key stays");
    assert!(shown("Read-only token"), "…and the read key sits with it");

    let revoke = || {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "OptionalKey::revoke-btn")
            .next()
            .expect("the revoke button renders")
    };
    let count = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .filter(|e| e.type_name().is_some_and(|t| t == "Text"))
            .count()
    };
    let revoked = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let seen = revoked.clone();
    ui.on_revoke_read_token(move || seen.set(seen.get() + 1));
    let rotated = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let seen = rotated.clone();
    ui.on_rotate_token(move || seen.set(seen.get() + 1));

    // no key yet: the block OFFERS one, and only the seat key can rotate
    assert_eq!(count("Issue"), 1, "the read block offers a key");
    assert_eq!(count("Rotate"), 1, "…and only the seat key rotates");
    click(&ui, &revoke());
    assert_eq!(revoked.get(), 0, "there is nothing to revoke yet");

    // issued: the same button rotates it, and revoke bites
    ui.set_cfg_mcp_read_token("0ddba11f".into());
    assert_eq!(count("Issue"), 0);
    assert_eq!(count("Rotate"), 2, "both keys rotate now");
    click(&ui, &revoke());
    assert_eq!(revoked.get(), 1, "the click revoked the read key");
    assert_eq!(rotated.get(), 0, "…and left the seat key alone");
}

/// The clearnet card says what its button does and, once in use, how
/// the relay is reached: "Switch on/off" told a newcomer nothing.
#[cfg(feature = "live-preview")]
#[test]
fn the_clearnet_card_names_its_action_and_route() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    ui.set_set_tab(5);
    ui.set_relay_clearnet_confirmed(true);
    ui.set_cfg_clearnet_session(false);
    let _shown = show_headless(&ui);
    let shown = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .is_some()
    };
    let s = ui.global::<Strings>();

    assert!(shown("Use clearnet relays"));
    assert!(shown(&s.get_rp_cn_session_off()));

    ui.set_cfg_clearnet_session(true);
    ui.set_cfg_network_index(0); // tor
    assert!(shown("Stop using clearnet relays"));
    assert!(shown(&s.get_rp_cn_session_on()));
    ui.set_cfg_network_index(1); // none
    assert!(shown(&s.get_rp_cn_session_on_direct()));
    assert!(!shown(&s.get_rp_cn_session_on()));
}

/// **The settings tab bar keeps its distance from the panel, wrapped or
/// not.** The bar used to state a FIXED 30/66px height while a tab scales
/// with `Theme.ui-scale`: at a larger font the second row grew out of the
/// bar and sat straight on the content panel.
#[cfg(feature = "live-preview")]
#[test]
fn the_settings_tabs_keep_a_gap_to_the_panel_when_they_wrap() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    apply_strings(&ui, 1); // the German titles are the wide ones
    ui.window().set_size(slint::PhysicalSize::new(900, 900));
    let _shown = show_headless(&ui);

    let bottom_of = |id: &str| -> Option<f32> {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, id)
            .find(|e| e.size().height > 0.0)
            .map(|e| e.absolute_position().y + e.size().height)
    };
    let top_of = |id: &str| -> Option<f32> {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, id)
            .find(|e| e.size().height > 0.0)
            .map(|e| e.absolute_position().y)
    };
    let rows_bottom = || -> f32 {
        // the LOWEST tab, whatever row it ended up in
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SettingsTab")
            .filter(|e| e.size().height > 0.0)
            .map(|e| e.absolute_position().y + e.size().height)
            .fold(f32::MIN, f32::max)
    };
    for font in [14.0_f32, 20.0, 26.0] {
        ui.global::<Theme>().set_fs_app(font);
        let bar = bottom_of("AppWindow::set-tabs").expect("the tab bar renders");
        let last_tab = rows_bottom();
        assert!(
            last_tab <= bar + 0.5,
            "font {font}: the lowest tab ends at {last_tab}, past the bar at {bar}"
        );
        let pane = top_of("AppWindow::set-pane").expect("the settings panel renders");
        assert!(
            pane - last_tab >= 6.0,
            "font {font}: only {} px between the tabs and the panel",
            pane - last_tab
        );
    }
}

/// At the smallest window every tab stays inside the bar, whatever the font.
#[cfg(feature = "live-preview")]
#[test]
fn the_settings_tabs_fit_the_bar_at_every_font() {
    use i_slint_backend_testing::ElementHandle as Handle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Settings);
    ui.set_active_workspace("w".into());
    ui.window().set_size(slint::PhysicalSize::new(990, 600));
    let _shown = show_headless(&ui);
    for lang in [0, 1] {
        apply_strings(&ui, lang);
        for font in [14.0_f32, 18.0, 21.0, 26.0] {
            ui.global::<Theme>().set_fs_app(font);
            let bar = Handle::find_by_element_id(&ui, "AppWindow::set-tabs").next().expect("the bar");
            let end = bar.absolute_position().x + bar.size().width;
            let tabs: Vec<Handle> = Handle::find_by_element_type_name(&ui, "SettingsTab").collect();
            assert_eq!(tabs.len(), 11, "font {font}, language {lang}");
            for t in &tabs {
                let right = t.absolute_position().x + t.size().width;
                assert!(right <= end + 0.5, "font {font}, language {lang}: a tab ends at {right}, the bar at {end}");
            }
        }
    }
}

/// The chat pane's compose row: the box the user types in is exactly the
/// box its neighbours are. It used to be a hardcoded 38px while every
/// button beside it scaled with the app font — so at any font above the
/// default the box hung at the TOP of the row, glued to the banner above
/// it (reported 2026-09-05).
#[cfg(feature = "live-preview")]
#[test]
fn the_chat_compose_box_is_as_tall_as_the_buttons_beside_it() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = chat_pane_window(true);
    for font in [14.0_f32, 18.0, 26.0] {
        ui.global::<Theme>().set_fs_app(font);
        let box_ = geometry(&ui, "AppWindow::ch-compose");
        for id in ["AppWindow::ch-btn-file", "AppWindow::ch-btn-emoji"] {
            let b = geometry(&ui, id);
            assert!(
                (b.3 - box_.3).abs() < 0.5 && (b.1 - box_.1).abs() < 0.5,
                "font {font}: {id} is {}x at y={} while the box is {}x at y={}",
                b.3,
                b.1,
                box_.3,
                box_.1
            );
        }
    }
}

/// Both the draft and its placeholder sit centred in the compose box —
/// they used to be pinned 9px/10px below its top edge, which drifted
/// apart the moment the app font grew.
#[cfg(feature = "live-preview")]
#[test]
fn the_chat_draft_and_its_placeholder_are_centred_in_the_box() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = chat_pane_window(true);
    for font in [14.0_f32, 18.0, 26.0] {
        ui.global::<Theme>().set_fs_app(font);
        let (_, y, _, h) = geometry(&ui, "AppWindow::ch-compose");
        let mid = y + h / 2.0;
        for id in ["AppWindow::ch-ph", "AppWindow::chat-in"] {
            let (_, ty, _, th) = geometry(&ui, id);
            assert!(
                (ty + th / 2.0 - mid).abs() < 1.0,
                "font {font}: {id} centres at {}, the box at {mid}",
                ty + th / 2.0
            );
        }
    }
}

/// Every seam between two panels of the chat pane is ONE `Theme.pane-gap`
/// — including the diff/chat splitter, whose grab handle IS that gap
/// rather than an extra layout row on top of it.
#[cfg(feature = "live-preview")]
#[test]
fn every_chat_panel_gap_is_one_pane_gap() {
    i_slint_backend_testing::init_no_event_loop();
    for patch in [true, false] {
        let (ui, _shown) = chat_pane_window(patch);
        for font in [14.0_f32, 22.0] {
            ui.global::<Theme>().set_fs_app(font);
            let gap = ui.global::<Theme>().get_pane_gap();
            let mut stack: Vec<(&str, Geometry)> = Vec::new();
            if patch {
                let card = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
                    &ui,
                    "ProposalCard",
                )
                .next()
                .expect("the decision card renders");
                stack.push((
                    "card",
                    (
                        card.absolute_position().x,
                        card.absolute_position().y,
                        card.size().width,
                        card.size().height,
                    ),
                ));
                let diff = i_slint_backend_testing::ElementHandle::find_by_element_type_name(
                    &ui,
                    "DiffViewer",
                )
                .next()
                .expect("the diff renders");
                stack.push((
                    "diff",
                    (
                        diff.absolute_position().x,
                        diff.absolute_position().y,
                        diff.size().width,
                        diff.size().height,
                    ),
                ));
            }
            stack.push(("list", geometry(&ui, "AppWindow::ch-list")));
            if patch {
                stack.push(("banner", geometry(&ui, "AppWindow::ch-banner")));
            }
            stack.push(("compose", geometry(&ui, "AppWindow::ch-compose")));
            for pair in stack.windows(2) {
                let (a, ga) = pair[0];
                let (b, gb) = pair[1];
                let seam = gb.1 - (ga.1 + ga.3);
                assert!(
                    (seam - gap).abs() < 0.6,
                    "patch={patch} font={font}: {a}→{b} is {seam}px, not the {gap}px every other panel keeps"
                );
            }
        }
    }
}

/// The chat pane with a wiki-patch decision selected (`patch`) or the
/// plain group chat, rendered headless.
#[cfg(feature = "live-preview")]
fn chat_pane_window(patch: bool) -> (AppWindow, Shown) {
    chat_pane_window_with(patch, 1)
}

/// [`chat_pane_window`] with `messages` rows in the channel.
#[cfg(feature = "live-preview")]
fn chat_pane_window_with(patch: bool, messages: usize) -> (AppWindow, Shown) {
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("chat".into());
    ui.set_selected_view("today".into());
    ui.set_selected_channel(if patch { "patch:3" } else { "group" }.into());
    ui.set_selected_channel_label("Wiki patch (~3)".into());
    ui.set_selected_channel_votable(patch);
    if patch {
        ui.set_selected_decision(ProposalRow {
            id: 3,
            text: "Wiki patch (~3)".into(),
            approvals: 1,
            threshold: 2,
            patch_op: true,
            proposed: "diff --git a/a b/a\n@@ -1 +1 @@\n-a\n+b\n".into(),
            ..ProposalRow::default()
        });
    }
    ui.set_surfaces(chat_tab_with(messages));
    apply_strings(&ui, 0);
    let shown = show_headless(&ui);
    (ui, shown)
}

/// The chat surface with `messages` rows.
#[cfg(feature = "live-preview")]
fn chat_tab_with(messages: usize) -> ModelRc<SurfaceTab> {
    let rows: Vec<LogLine> = (0..messages)
        .map(|i| LogLine {
            id: format!("{i:032x}").into(),
            lead: "petra".into(),
            text: "a word on this".into(),
            first: true,
            quote: -1,
            patch_id: -1,
            ..LogLine::default()
        })
        .collect();
    ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "chat".into(),
        applied_count: i32::try_from(messages).expect("small"),
        log: ModelRc::new(VecModel::from(rows)),
        ..SurfaceTab::default()
    }]))
}

/// The one rendered element of a type, as [`Geometry`].
#[cfg(feature = "live-preview")]
fn typed(ui: &AppWindow, type_name: &str) -> Geometry {
    let mut found = i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, type_name)
        .filter(|e| e.size().height > 0.0);
    let e = found.next().unwrap_or_else(|| panic!("{type_name} renders"));
    assert!(found.next().is_none(), "one {type_name} at a time");
    (e.absolute_position().x, e.absolute_position().y, e.size().width, e.size().height)
}

/// **A decision nobody discussed yet shows its diff on the whole body.**
/// No message list and no grab handle; the banner follows one pane gap
/// below the viewer. The first message brings the 35 % split back. The
/// governance line every real log carries does not count as discussion.
#[cfg(feature = "live-preview")]
#[test]
fn an_undiscussed_decision_gives_the_diff_the_whole_body() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = chat_pane_window_with(true, 0);
    let undiscussed = |ui: &AppWindow| {
        ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
            key: "chat".into(),
            log: ModelRc::new(VecModel::from(vec![LogLine {
                text: "⚖ #3 · Wiki patch (~3) - 1/2".into(),
                system: true,
                quote: -1,
                patch_id: -1,
                ..LogLine::default()
            }])),
            ..SurfaceTab::default()
        }])));
        ui.set_selected_channel_undiscussed(true);
    };
    undiscussed(&ui);
    let gap = ui.global::<Theme>().get_pane_gap();
    for height in [900_u32, 640] {
        ui.window().set_size(slint::PhysicalSize::new(1400, height));
        let card = typed(&ui, "ProposalCard");
        let diff = typed(&ui, "DiffViewer");
        let banner = geometry(&ui, "AppWindow::ch-banner");
        assert!((diff.1 - (card.1 + card.3) - gap).abs() < 0.6, "{height}: card to diff");
        assert!(
            (banner.1 - (diff.1 + diff.3) - gap).abs() < 0.6,
            "{height}: the diff ends at {}, the banner starts at {}",
            diff.1 + diff.3,
            banner.1
        );
        assert!(diff.3 > height as f32 * 0.5, "{height}: the diff is only {}px high", diff.3);
        let list = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "AppWindow::ch-list")
            .map(|e| e.size().height)
            .fold(0.0, f32::max);
        assert!(list < 0.5, "{height}: an empty list still takes {list}px");
    }

    // the first message: the split and its handle are back
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    ui.set_surfaces(chat_tab_with(1));
    ui.set_selected_channel_undiscussed(false);
    let surface = 900.0 - 2.0 * gap;
    let diff = typed(&ui, "DiffViewer");
    let list = geometry(&ui, "AppWindow::ch-list");
    assert!(
        (diff.3 - 0.35 * surface).abs() < 24.0,
        "the diff takes {}px of a {surface}px surface, not about 35 %",
        diff.3
    );
    assert!((list.1 - (diff.1 + diff.3) - gap).abs() < 0.6, "the handle is the gap");
    assert!(list.3 > 100.0, "the messages have room: {}px", list.3);

    // and back: the last message gone, the diff takes the body again
    undiscussed(&ui);
    assert!(typed(&ui, "DiffViewer").3 > 540.0);
}

/// **The proposals list sizes its inline diff by the pane, not by a
/// fixed 320 px:** it grows with the window, keeps a floor, and never
/// outgrows the visible list.
#[cfg(feature = "live-preview")]
#[test]
fn the_inline_diff_in_the_proposals_list_follows_the_pane_height() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("memory".into());
    ui.set_selected_view("proposals".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "memory".into(),
        gated: true,
        pending_count: 1,
        pending: ModelRc::new(VecModel::from(vec![ProposalRow {
            id: 3,
            text: "Wiki patch (~3)".into(),
            approvals: 1,
            threshold: 2,
            patch_op: true,
            proposed: "diff --git a/a b/a\n@@ -1 +1 @@\n-a\n+b\n".into(),
            ..ProposalRow::default()
        }])),
        ..SurfaceTab::default()
    }])));
    ui.global::<PatchView>().set_for_id(3);
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
    let _shown = show_headless(&ui);

    let mut heights = Vec::new();
    for height in [1000_u32, 700, 420] {
        ui.window().set_size(slint::PhysicalSize::new(1400, height));
        let diff = typed(&ui, "DiffViewer");
        let visible = geometry(&ui, "AppWindow::gp-fl").3;
        assert!(diff.3 <= visible + 0.5, "{height}: {}px diff in a {visible}px list", diff.3);
        assert!(diff.3 >= visible.min(240.0) - 0.5, "{height}: the diff shrank to {}px", diff.3);
        heights.push(diff.3);
    }
    assert!(heights[0] > 500.0, "a tall window shows a tall diff: {heights:?}");
    assert!(heights[0] > heights[1] && heights[1] > heights[2], "it follows the pane: {heights:?}");
}

/// `(x, y, width, height)` of one element.
#[cfg(feature = "live-preview")]
type Geometry = (f32, f32, f32, f32);

/// The [`Geometry`] of the single element with `id`.
#[cfg(feature = "live-preview")]
fn geometry(ui: &AppWindow, id: &str) -> Geometry {
    let e = i_slint_backend_testing::ElementHandle::find_by_element_id(ui, id)
        .next()
        .unwrap_or_else(|| panic!("{id} renders"));
    (e.absolute_position().x, e.absolute_position().y, e.size().width, e.size().height)
}

/// Put one surface pane on one sub-view, with every paged list `pages`
/// long. Only the page COUNTS decide whether a pager row renders, so the
/// row models stay one entry each.
#[cfg(feature = "live-preview")]
fn set_paged_surface(ui: &AppWindow, key: &str, view: &str, pages: i32) {
    ui.set_selected_surface(key.into());
    ui.set_selected_view(view.into());
    let row = |id: i32| ProposalRow { id, text: "Charter".into(), ..ProposalRow::default() };
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: key.into(),
        gated: true,
        applied_count: 16,
        pending_count: 16,
        declined_count: 16,
        accepted: ModelRc::new(VecModel::from(vec![row(1)])),
        pending: ModelRc::new(VecModel::from(vec![row(2)])),
        declined: ModelRc::new(VecModel::from(vec![row(3)])),
        applied_page: 1,
        applied_pages: pages,
        pending_page: 1,
        pending_pages: pages,
        declined_page: 1,
        declined_pages: pages,
        ..SurfaceTab::default()
    }])));
}

/// The pager rows currently on screen.
#[cfg(feature = "live-preview")]
fn pager_rows(ui: &AppWindow) -> Vec<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "PagerRow").collect()
}

/// The pager's › button: the rightmost of the two inside `row` (the
/// row is centred in the pane, so its own right edge is empty space).
#[cfg(feature = "live-preview")]
fn pager_next(
    ui: &AppWindow,
    row: &i_slint_backend_testing::ElementHandle,
) -> i_slint_backend_testing::ElementHandle {
    let left = row.absolute_position().x;
    let right = left + row.size().width;
    let top = row.absolute_position().y;
    let bottom = top + row.size().height;
    let mut inside: Vec<i_slint_backend_testing::ElementHandle> =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "AppButton")
            .filter(|b| {
                let p = b.absolute_position();
                p.x >= left
                    && p.x + b.size().width <= right
                    && p.y >= top
                    && p.y + b.size().height <= bottom
            })
            .collect();
    inside.sort_by(|a, b| {
        a.absolute_position()
            .x
            .partial_cmp(&b.absolute_position().x)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    inside.pop().expect("the pager's two step buttons render")
}

/// **Every proposal-outcome panel carries its pager, and steps its own
/// list.** The slicing runs in Rust (15 rows a page), so a panel that
/// renders the slice without the row strands every page but the first -
/// and a pager copied into a neighbouring panel would step the wrong
/// list. Each panel is pinned by the lists it pages, top to bottom; the
/// rows appear only above one page.
#[cfg(feature = "live-preview")]
#[test]
fn every_outcome_panel_pages_its_own_list() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);
    let stepped: Rc<RefCell<Vec<(String, String, i32)>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = stepped.clone();
    ui.on_page_list(move |surface, list, delta| {
        sink.borrow_mut().push((surface.to_string(), list.to_string(), delta));
    });
    for (key, view, lists) in [
        ("organization", "pending", &["pending"][..]),
        ("organization", "accepted", &["applied"]),
        ("organization", "declined", &["declined"]),
        ("files", "pending", &["pending"]),
        ("files", "accepted", &["applied"]),
        ("files", "declined", &["declined"]),
        ("memory", "proposals", &["pending"]),
        ("memory", "accepted", &["applied"]),
        ("memory", "denied", &["declined"]),
        // the other gated surfaces put both lists on one panel: the
        // proposal cards, then the applied log under them
        ("quests", "proposals", &["pending", "applied"]),
        ("vault", "proposals", &["pending", "applied"]),
        ("wallet", "status", &["pending", "applied"]),
    ] {
        set_paged_surface(&ui, key, view, 2);
        let mut rows = pager_rows(&ui);
        assert_eq!(
            rows.len(),
            lists.len(),
            "{key}/{view}: one pager per paged list, over two pages"
        );
        rows.sort_by(|a, b| {
            a.absolute_position()
                .y
                .partial_cmp(&b.absolute_position().y)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (row, list) in rows.iter().zip(lists) {
            stepped.borrow_mut().clear();
            click(&ui, &pager_next(&ui, row));
            assert_eq!(
                stepped.borrow().as_slice(),
                [(key.to_string(), (*list).to_string(), 1)],
                "{key}/{view}: the step must address this panel's own list"
            );
        }
        set_paged_surface(&ui, key, view, 1);
        assert!(
            pager_rows(&ui).is_empty(),
            "{key}/{view}: a single page must show no pager"
        );
    }
}

/// The decided-votes table of `key`/`view`, with one row stamped `when`.
#[cfg(feature = "live-preview")]
fn set_decided_surface(ui: &AppWindow, key: &str, view: &str, when: &str) {
    ui.set_selected_surface(key.into());
    ui.set_selected_view(view.into());
    let row = ProposalRow {
        id: 1,
        text: "Charter".into(),
        decided_when: when.into(),
        ..ProposalRow::default()
    };
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: key.into(),
        gated: true,
        applied_count: 1,
        declined_count: 1,
        accepted: ModelRc::new(VecModel::from(vec![row.clone()])),
        declined: ModelRc::new(VecModel::from(vec![row])),
        ..SurfaceTab::default()
    }])));
}

/// With nothing pending, the applied table starts near the top, not at
/// half height.
#[cfg(feature = "live-preview")]
#[test]
fn an_empty_pending_list_leaves_the_page_to_the_applied_table() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);
    for (key, view) in [("quests", "proposals"), ("vault", "proposals")] {
        set_decided_surface(&ui, key, view, "2026-06-02 13:37");
        let table = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "DecisionTable").next().expect("the table");
        let y = table.absolute_position().y;
        assert!(y < 250.0, "{key}: the table starts at {y}");
    }
}

/// **Every decided-votes table names WHEN the vote was decided.** The
/// Accepted panels carried no date at all - a decision without its date
/// is not a record. The column is fixed-width, so the cell shows the
/// absolute stamp and must be wide enough to hold all 16 of its
/// characters at ui-scale 1 (a date eliding to "2026-06-0…" is a bug).
#[cfg(feature = "live-preview")]
#[test]
fn every_decided_votes_table_shows_the_decision_date() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);
    let stamp = "2026-06-02 13:37";
    let text = |id: &str| {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, id)
            .next()
            .map(|e| (e.accessible_label().unwrap_or_default().to_string(), e.size().width))
    };
    for (key, view) in [
        ("organization", "accepted"),
        ("organization", "declined"),
        ("files", "accepted"),
        ("files", "declined"),
        ("memory", "accepted"),
        ("memory", "denied"),
        // the surfaces that used to list their accepted votes as gray
        // prose lines, with no date anywhere
        ("quests", "proposals"),
        ("vault", "proposals"),
        ("wallet", "status"),
    ] {
        set_decided_surface(&ui, key, view, stamp);
        assert_eq!(
            text("DecisionTable::dt-when-head")
                .map(|(t, _)| t)
                .as_deref(),
            Some("When"),
            "{key}/{view}: the table must carry the When column"
        );
        let (cell, width) = text("DecisionTable::dt-when")
            .unwrap_or_else(|| panic!("{key}/{view}: the When cell must render"));
        assert_eq!(cell, stamp, "{key}/{view}: the row shows its decision date");
        // 16 chars at fs-cap (12px at the default app font) measure ~106px
        assert!(
            width >= 120.0,
            "{key}/{view}: a {width}px When column elides the date"
        );
    }
}

/// **A nav taller than the window scrolls.** With many surfaces and an
/// expanded one, the rows below the window's bottom edge were out of
/// reach (field feedback 2026-11-13); the footer stays in the window and
/// the wheel brings the last sub-view up.
#[cfg(feature = "live-preview")]
#[test]
fn a_nav_taller_than_the_window_scrolls_to_its_last_row() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1000, 400));
    apply_strings(&ui, 1);
    let views = ModelRc::new(VecModel::from(
        (0..6)
            .map(|i| ViewItem {
                key: format!("v{i}").into(),
                name: format!("View {i}").into(),
                ..ViewItem::default()
            })
            .collect::<Vec<_>>(),
    ));
    ui.set_surfaces(ModelRc::new(VecModel::from(
        (0..12)
            .map(|i| SurfaceTab {
                key: format!("s{i}").into(),
                name: format!("Surface {i}").into(),
                views: views.clone(),
                ..SurfaceTab::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_screen(AppScreen::Main);
    // the LAST surface is the open one: its sub-views are what fell off
    ui.set_selected_surface("s11".into());
    let _shown = show_headless(&ui);
    rail_settled();

    let win_h = ui.window().size().to_logical(ui.window().scale_factor()).height;
    // the element query sees only what is on screen: a clipped row is absent
    let last_view = || {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "View 5")
            .find(|e| e.size().width > 0.0)
    };
    let close = i_slint_backend_testing::ElementHandle::find_by_accessible_label(
        &ui,
        ui.global::<Strings>().get_mv_close_ws().as_str(),
    )
    .find(|e| e.size().width > 0.0)
    .expect("close-workspace button");
    let cb = close.absolute_position().y + close.size().height;
    assert!(cb <= win_h, "the footer stays in the window: {cb} > {win_h}");
    assert!(last_view().is_none(), "the fixture must push the last view out of sight");

    let first = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "SurfaceRow")
        .find(|r| r.size().width > 0.0)
        .expect("a surface row");
    let p = first.absolute_position();
    for _ in 0..40 {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(p.x + 20.0, p.y + 10.0),
                delta_x: 0.0,
                delta_y: -60.0,
            });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }
    let last = last_view().expect("the wheel brings the last view into sight");
    let lb = last.absolute_position().y + last.size().height;
    assert!(
        lb <= close.absolute_position().y,
        "the last view sits above the footer: {lb}"
    );
}

/// The main screen over an empty chat, the state the banners sit above.
#[cfg(feature = "live-preview")]
fn banner_window() -> (AppWindow, Shown) {
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Main);
    ui.set_active_workspace("a".into());
    ui.set_selected_surface("chat".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "chat".into(),
        ..SurfaceTab::default()
    }])));
    apply_strings(&ui, 0);
    let shown = show_headless(&ui);
    (ui, shown)
}

/// `id`'s height at scales 1.0 and 1.5, windows 600 and 1200 high; a
/// finding for every growth with the window, every height over `cap`
/// body lines, and every content area under 85 % beside it.
#[cfg(feature = "live-preview")]
fn banner_sweep(ui: &AppWindow, id: &str, cap: f32, content_id: Option<&str>) -> Vec<String> {
    let size = |id: &str| {
        i_slint_backend_testing::ElementHandle::find_by_element_id(ui, id)
            .find(|e| e.size().height > 0.0)
            .map(|e| e.size().height)
            .unwrap_or_else(|| panic!("{id} renders"))
    };
    let mut bad = Vec::new();
    for font in [14.0_f32, 21.0] {
        ui.global::<Theme>().set_fs_app(font);
        // a generous body line height at this font
        let line = font * 1.4;
        let mut seen = Vec::new();
        for h in [600_u32, 1200] {
            ui.window().set_size(slint::PhysicalSize::new(1200, h));
            rail_settled();
            let bar = size(id);
            let content = content_id.map(size);
            eprintln!("{id} font={font} h={h} height={bar} content={content:?}");
            if bar > cap * line {
                bad.push(format!("{id} font={font} h={h}: {bar} over {cap} lines of {line}"));
            }
            if let Some(c) = content.filter(|c| *c < 0.85 * (c + bar)) {
                bad.push(format!("{id} font={font} h={h}: content {c} beside {bar}"));
            }
            seen.push(bar);
        }
        if (seen[0] - seen[1]).abs() > 0.5 {
            bad.push(format!("{id} font={font}: grows with the window {seen:?}"));
        }
    }
    bad
}

/// **The catch-up bar is one slim row, at any window height and scale.**
/// It took about half the content area (reported 2026-11-22).
#[cfg(feature = "live-preview")]
#[test]
fn the_catch_up_bar_is_one_slim_row() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = banner_window();
    ui.set_catchup_show(true);
    ui.set_catchup_title("Catching up: block 412 of 936".into());
    ui.set_catchup_detail("524 to go · 120 blocks/min · asking peers".into());
    ui.set_catchup_progress(0.44);
    let bad = banner_sweep(&ui, "AppWindow::cu-bar", 2.5, Some("AppWindow::surf-area"));
    assert!(bad.is_empty(), "{bad:#?}");
}

/// **The connection-health banner is as tall as its content**, amber and
/// red, and never grows with the window.
#[cfg(feature = "live-preview")]
#[test]
fn the_health_banner_keeps_its_content_height() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = banner_window();
    ui.set_net_health_reason("b unreachable".into());
    let mut bad = Vec::new();
    for tone in [1, 2] {
        ui.set_net_health_tone(tone);
        bad.extend(banner_sweep(&ui, "AppWindow::nh-bar", 5.0, Some("AppWindow::surf-area")));
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// **A two-line rejoin log stays two lines tall.** It may grow with its
/// lines, never with the window.
#[cfg(feature = "live-preview")]
#[test]
fn a_two_line_rejoin_log_keeps_its_content_height() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.set_screen(AppScreen::Restore);
    ui.set_rv_running(true);
    ui.set_rv_member("b".into());
    ui.set_rv_log(ModelRc::new(VecModel::from(vec![
        slint::SharedString::from("version 1"),
        slint::SharedString::from("block 3 received"),
    ])));
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let _shown = show_headless(&ui);
    let goto = ui.global::<Strings>().get_rw_join_goto();
    let button = i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "AppButton::abtn-label")
        .find(|e| e.accessible_label().is_some_and(|l| l == goto))
        .expect("the run's goto button");
    click(&ui, &button);
    let bad = banner_sweep(&ui, "AppWindow::rv-log-box", 3.5, None);
    assert!(bad.is_empty(), "{bad:#?}");
}
