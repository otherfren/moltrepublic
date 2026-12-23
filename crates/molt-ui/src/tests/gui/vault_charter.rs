// SPDX-License-Identifier: GPL-3.0-or-later
//! The vault (vault spec §3, D11): the wizard box is on by default where
//! `2 <= m <= n-2` and the majority rule allow it, disabled elsewhere, the charter echo shows the signed selection,
//! and the Organization modal offers it only where a vote can enable it.

use super::*;

type Handle = i_slint_backend_testing::ElementHandle;

/// Does `e` carry a `Text` labelled `label` among its descendants?
fn has_text(e: &Handle, label: &str) -> bool {
    let want = label.to_string();
    e.query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == want))
        .find_first()
        .is_some()
}

/// The `AppCheck` rows labelled `label` inside `scope`.
fn checks_in(scope: &Handle, label: &str) -> Vec<Handle> {
    scope
        .query_descendants()
        .match_type_name("AppCheck")
        .find_all()
        .into_iter()
        .filter(|c| has_text(c, label))
        .collect()
}

fn window_root(ui: &AppWindow) -> Handle {
    i_slint_backend_testing::ElementRoot::root_element(ui)
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

/// The founder's setup form of an `m`-of-`n` founding, where the charter
/// and its features are chosen. The caller initializes the backend (once
/// per test thread).
fn setup_form(m: i32, n: i32) -> (AppWindow, Shown) {
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 1800));
    ui.set_screen(AppScreen::Create);
    ui.set_cw_name("a".into());
    ui.set_cw_member("a".into());
    ui.set_cw_threshold(m);
    ui.set_cw_members(n);
    ui.set_cw_step(0);
    apply_strings(&ui, 0);
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

fn wizard_vault_box(ui: &AppWindow) -> Handle {
    let label = ui.global::<Strings>().get_feat_vault().to_string();
    let mut found = checks_in(&window_root(ui), &label);
    assert_eq!(found.len(), 1, "one vault box on the setup form");
    found.remove(0)
}

#[test]
fn the_vault_box_is_disabled_outside_2_to_n_minus_2() {
    i_slint_backend_testing::init_no_event_loop();
    let cases = [(2, 3, false), (2, 4, false), (3, 4, false), (1, 4, false), (3, 5, true), (4, 6, true), (5, 6, false)];
    for (m, n, allowed) in cases {
        let (ui, _shown) = setup_form(m, n);
        let s = ui.global::<Strings>();
        let low = s.get_feat_vault_low().to_string();
        let high = s.get_feat_vault_high().to_string();
        let few = s.get_feat_vault_members().to_string();
        let before = crate::actions::ritual::charter_features(&ui).contains(&"vault".to_string());
        assert_eq!(before, allowed, "{m}-of-{n}: ticked by default iff allowed");
        click(&ui, &wizard_vault_box(&ui));
        let after = crate::actions::ritual::charter_features(&ui).contains(&"vault".to_string());
        assert!(!after, "{m}-of-{n}: a click unticks an allowed box, a disabled one stays off");
        let shown = |t: &str| Handle::find_by_accessible_label(&ui, t).next().is_some();
        assert_eq!(shown(&low), !allowed && m < 2, "{m}-of-{n}: the low line");
        assert_eq!(shown(&few), !allowed && m >= 2 && n < 5, "{m}-of-{n}: the seats line");
        assert_eq!(shown(&high), !allowed && m >= 2 && n >= 5, "{m}-of-{n}: the high line");
    }
}

/// The reason sits on the vault box's own line, not below the grid.
#[test]
fn the_vault_reason_sits_beside_the_box() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(4, 5);
    let high = ui.global::<Strings>().get_feat_vault_high().to_string();
    let reason = Handle::find_by_accessible_label(&ui, &high).next().expect("reason shown");
    let check = wizard_vault_box(&ui);
    let (cy, ch) = (check.absolute_position().y, check.size().height);
    let (ry, rh) = (reason.absolute_position().y, reason.size().height);
    let mid = ry + rh / 2.0;
    assert!(mid > cy && mid < cy + ch, "reason centre {mid} within the box row {cy}..{}", cy + ch);
    assert!(reason.absolute_position().x > check.absolute_position().x, "right of the box");
}

/// Where the bounds allow it the vault is ticked; elsewhere it never
/// reaches the charter, whatever the form holds.
#[test]
fn the_vault_box_is_on_by_default_where_allowed() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    assert_eq!(crate::actions::ritual::charter_features(&ui), vec!["memory".to_string(), "vault".to_string()]);
    drop(_shown);
    let (ui, _shown) = setup_form(2, 3);
    assert_eq!(crate::actions::ritual::charter_features(&ui), vec!["memory".to_string()]);
}

#[test]
fn an_unticked_vault_leaves_create_propose() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    click(&ui, &wizard_vault_box(&ui));
    assert_eq!(crate::actions::ritual::charter_features(&ui), vec!["memory".to_string()]);
}

#[test]
fn the_charter_echo_shows_the_vault() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 1800));
    ui.set_screen(AppScreen::Create);
    apply_strings(&ui, 0);
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let sv = SessionView {
        screen: molt_core::Screen::Create,
        create: molt_core::CreateState {
            run: molt_core::RunCore { step: 1, ..molt_core::RunCore::default() },
            name: "a".to_string(),
            features: vec!["memory".to_string(), "vault".to_string()],
            can_propose: true,
            ..molt_core::CreateState::default()
        },
        join: molt_core::JoinState {
            proposed_features: Some(vec!["vault".to_string()]),
            ..molt_core::JoinState::default()
        },
        ..SessionView::default()
    };
    apply_session(&ui, &sv, true, &chat_ui);
    assert!(ui.get_jw_feat_vault(), "the joiner echo reads the proposed list");
    // the echo reads the proposed list, not the form
    ui.set_cw_feat_vault(false);
    let _shown = show_headless(&ui);
    ui.set_cw_proposed(true);
    settle();
    ui.set_cw_fold(2);
    settle();
    let view = Handle::find_by_element_type_name(&ui, "CharterView")
        .next()
        .expect("the charter fold renders its CharterView");
    let label = ui.global::<Strings>().get_feat_vault().to_string();
    let vault = checks_in(&view, &label);
    assert_eq!(vault.len(), 1, "the echo has one vault row");
    assert!(has_text(&vault[0], "✓"), "the founder echo shows the proposed vault");
}

/// No founding ratifies the Consulate: its row says so and takes no click.
#[test]
fn the_founding_table_names_the_consulate_but_never_picks_it() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    let s = ui.global::<Strings>();
    let boxes = |ui: &AppWindow| checks_in(&window_root(ui), &ui.global::<Strings>().get_feat_consulate());
    assert!(boxes(&ui).is_empty(), "not before the build offers it");
    ui.global::<crate::Consulate>().set_offered(true);
    settle();
    let row = boxes(&ui);
    assert_eq!(row.len(), 1);
    assert!(has_text(&window_root(&ui), &s.get_feat_d_consulate()), "how it is enabled");
    let before = crate::actions::ritual::charter_features(&ui);
    click(&ui, &row[0]);
    settle();
    assert!(!has_text(&boxes(&ui)[0], "✓"), "the box stays empty");
    assert_eq!(crate::actions::ritual::charter_features(&ui), before);
}

type Proposed = Rc<RefCell<Vec<(String, String)>>>;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `StatusView.vault_enable` as the window carries it.
const ON: i32 = 0;
const OFFER: i32 = 1;
const NEWER: i32 = 2;
const BOUNDS: i32 = 3;
/// `Bounds` in a majority republic under five seats.
const FEW: i32 = 4;

/// The Organization features modal over a republic whose vault switch
/// reads `enable` (on: the vault is in the effective selection).
fn org_modal(enable: i32) -> (AppWindow, Shown, Proposed) {
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1100, 800));
    ui.set_org_feat_vault(enable == ON);
    ui.set_org_vault_enable(enable);
    let got: Proposed = Rc::new(RefCell::new(Vec::new()));
    let sink = got.clone();
    ui.on_org_propose(move |op, value| {
        sink.borrow_mut().push((op.to_string(), value.to_string()));
    });
    let shown = show_headless(&ui);
    ui.set_org_features_modal_open(true);
    settle();
    (ui, shown, got)
}

fn modal(ui: &AppWindow) -> Handle {
    Handle::find_by_element_type_name(ui, "ConfirmModal")
        .next()
        .expect("the features dialog is up")
}

/// Click the dialog's propose button (its label, inside the button).
fn confirm(ui: &AppWindow) {
    let label = ui.global::<Strings>().get_oc_propose().to_string();
    let button = modal(ui)
        .query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == label))
        .find_first()
        .expect("the propose button");
    click(ui, &button);
    settle();
}

/// E4: where the vault cannot be voted in, the row names why - and
/// offers no box.
#[test]
fn the_org_modal_names_why_the_vault_is_locked() {
    for enable in [NEWER, BOUNDS, FEW] {
        let (ui, _shown, got) = org_modal(enable);
        let s = ui.global::<Strings>();
        let dlg = modal(&ui);
        assert!(
            checks_in(&dlg, &format!("{}{}", s.get_feat_vault(), s.get_feat_wip())).is_empty()
                && checks_in(&dlg, &format!("{}{}{}", s.get_feat_vault(), s.get_feat_wip(), s.get_feat_mock())).is_empty(),
            "no vault checkbox in the dialog"
        );
        let why = match enable {
            NEWER => s.get_vault_newer_republic(),
            FEW => s.get_feat_vault_members(),
            _ => s.get_feat_vault_bounds(),
        };
        assert!(has_text(&dlg, &why), "the vault row says {why}");
        confirm(&ui);
        assert!(got.borrow().is_empty(), "nothing to propose");
    }
}

/// E4: a prepared republic within the bounds votes the vault in from the
/// modal.
#[test]
fn the_org_modal_offers_the_vault_when_it_can_be_enabled() {
    let (ui, _shown, got) = org_modal(OFFER);
    let vault = format!("{}{}", ui.global::<Strings>().get_feat_vault(), ui.global::<Strings>().get_feat_wip());
    let mut boxes = checks_in(&modal(&ui), &vault);
    assert_eq!(boxes.len(), 1, "one vault box");
    click(&ui, &boxes.remove(0));
    confirm(&ui);
    let got = got.borrow();
    assert_eq!(got.len(), 1, "one proposal");
    assert_eq!(got[0].0, "set_features");
    assert!(got[0].1.split_whitespace().any(|k| k == "vault"), "{}", got[0].1);
}

#[test]
fn an_org_proposal_in_a_vault_republic_carries_no_vault() {
    let (ui, _shown, got) = org_modal(ON);
    let memory = ui.global::<Strings>().get_feat_memory().to_string();
    let mut boxes = checks_in(&modal(&ui), &memory);
    assert_eq!(boxes.len(), 1, "one memory box");
    click(&ui, &boxes.remove(0));
    confirm(&ui);
    let got = got.borrow();
    assert_eq!(got.len(), 1, "one proposal");
    assert_eq!(got[0].0, "set_features");
    let keys: Vec<&str> = got[0].1.split_whitespace().collect();
    assert_eq!(keys, vec!["memory"], "the vault never rides a set_features value");
}

/// The engine refuses a feature vote that leaves out what is enabled; a
/// Consulate that is off still is.
#[test]
fn an_enabled_consulate_rides_every_feature_vote() {
    for mode in [1, 2, 3] {
        let (ui, _shown, got) = org_modal(ON);
        ui.global::<crate::Consulate>().set_mode(mode);
        settle();
        let memory = ui.global::<Strings>().get_feat_memory().to_string();
        click(&ui, &checks_in(&modal(&ui), &memory).remove(0));
        confirm(&ui);
        let keys: Vec<String> = got.borrow()[0].1.split_whitespace().map(str::to_string).collect();
        assert_eq!(keys, ["memory", "consulate"], "mode {mode}");
    }
}

#[test]
fn the_org_modal_votes_the_consulate_in_once_the_build_offers_it() {
    let (ui, _shown, got) = org_modal(ON);
    let name = format!("{}{}", ui.global::<Strings>().get_feat_consulate(), ui.global::<Strings>().get_feat_wip());
    assert!(checks_in(&modal(&ui), &name).is_empty(), "not before");
    ui.global::<crate::Consulate>().set_offered(true);
    settle();
    click(&ui, &checks_in(&modal(&ui), &name).remove(0));
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " consulate".to_string()));
}

/// S4: Robo-Scrum is real - the wizard box is opt-in and reaches
/// `CreatePropose`.
#[test]
fn a_ticked_board_reaches_create_propose() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    let label = ui.global::<Strings>().get_feat_quests().to_string();
    let mut found = checks_in(&window_root(&ui), &label);
    assert_eq!(found.len(), 1, "one Robo-Scrum box on the setup form");
    assert!(!ui.get_cw_feat_quests(), "off by default");
    click(&ui, &found.remove(0));
    assert_eq!(
        crate::actions::ritual::charter_features(&ui),
        vec!["memory".to_string(), "quests".to_string(), "vault".to_string()]
    );
}

/// The setup form's features are a table: chat and file sharing locked
/// on, every row with a status - active for the finished ones, in
/// progress for the unfinished, inactive where the bounds rule it out.
#[test]
fn the_feature_table_states_each_rows_status() {
    i_slint_backend_testing::init_no_event_loop();
    let count = |ui: &AppWindow, t: &str| Handle::find_by_accessible_label(ui, t).count();
    let (ui, _shown) = setup_form(3, 5);
    let s = ui.global::<Strings>();
    for locked in [s.get_feat_chat(), s.get_feat_files(), s.get_feat_block_v2()] {
        let row = checks_in(&window_root(&ui), &locked);
        assert_eq!(row.len(), 1, "{locked}: one row");
        assert!(has_text(&row[0], "✓"), "{locked}: always on");
    }
    assert_eq!(count(&ui, &s.get_feat_st_active()), 4, "chat, file sharing, block format, shared memory");
    assert_eq!(count(&ui, &s.get_feat_st_wip()), 3, "Robo-Scrum, vault, wallet");
    assert_eq!(count(&ui, &s.get_feat_st_off()), 0);
    for name in [s.get_feat_quests(), s.get_feat_vault(), s.get_feat_wallet()] {
        assert!(checks_in(&window_root(&ui), &format!("{name}{}", s.get_feat_wip())).is_empty(), "{name}: no suffix");
    }
    drop(_shown);
    // 1-of-3: neither the vault nor the purse is possible
    for (m, n) in [(3, 5), (1, 3)] {
        let (ui, _shown) = setup_form(m, n);
        let s = ui.global::<Strings>();
        if m == 1 {
            assert_eq!(count(&ui, &s.get_feat_st_off()), 2);
        }
        // the conditional vault/wallet rows keep their columns
        let xs = |t: &str| -> Vec<f32> {
            Handle::find_by_accessible_label(&ui, t).map(|e| e.absolute_position().x).collect()
        };
        let col = |label: slint::SharedString| checks_in(&window_root(&ui), &label)[0].absolute_position().x;
        let x0 = col(s.get_feat_memory());
        for name in [s.get_feat_vault(), s.get_feat_wallet()] {
            assert!((col(name.clone()) - x0).abs() < 1.0, "{m}-of-{n}: {name} box in column 1");
        }
        let status: Vec<f32> = [s.get_feat_st_active(), s.get_feat_st_wip(), s.get_feat_st_off()]
            .iter()
            .flat_map(|t| xs(t))
            .collect();
        assert_eq!(status.len(), 7, "{m}-of-{n}: one status per row");
        assert!(status.iter().all(|x| (x - status[0]).abs() < 1.0), "{m}-of-{n}: status in one column: {status:?}");
    }
}

/// S4: the Organization modal votes Robo-Scrum in.
#[test]
fn the_org_modal_votes_the_board_in() {
    let (ui, _shown, got) = org_modal(NEWER);
    let board = format!("{}{}", ui.global::<Strings>().get_feat_quests(), ui.global::<Strings>().get_feat_wip());
    let mut boxes = checks_in(&modal(&ui), &board);
    assert_eq!(boxes.len(), 1, "one Robo-Scrum box");
    click(&ui, &boxes.remove(0));
    confirm(&ui);
    let got = got.borrow();
    assert_eq!(got.len(), 1, "one proposal");
    let keys: Vec<&str> = got[0].1.split_whitespace().collect();
    assert_eq!(keys, vec!["quests"]);
}

#[test]
fn vault_rotation_vote_warns_about_recovery() {
    let (ui, _shown, got) = org_modal(ON);
    ui.set_org_rotation_available(true);
    settle();
    let mut boxes = checks_in(&modal(&ui), "Vault key rotation");
    assert_eq!(boxes.len(), 1);
    click(&ui, &boxes.remove(0));
    settle();
    assert!(has_text(&modal(&ui), "Recovery needs m surviving shares. Backups and phrases alone cannot restore new protected deposits."));
    confirm(&ui);
    assert_eq!(got.borrow()[0].1.trim(), "vault-rotation");
}

/// Diplomacy is named at the founding too, and picked by no click there.
#[test]
fn the_founding_table_names_diplomacy_but_never_picks_it() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    let boxes = |ui: &AppWindow| checks_in(&window_root(ui), &ui.global::<Strings>().get_feat_diplomacy());
    assert!(boxes(&ui).is_empty(), "not before the build offers it");
    ui.global::<crate::Diplomacy>().set_offered(true);
    settle();
    let row = boxes(&ui);
    assert_eq!(row.len(), 1);
    let before = crate::actions::ritual::charter_features(&ui);
    click(&ui, &row[0]);
    settle();
    assert!(!has_text(&boxes(&ui)[0], "✓"), "the box stays empty");
    assert_eq!(crate::actions::ritual::charter_features(&ui), before);
}

/// An enabled Diplomacy rides like the Consulate, off or not.
#[test]
fn an_enabled_diplomacy_rides_every_feature_vote() {
    for mode in [1, 2, 3] {
        let (ui, _shown, got) = org_modal(ON);
        ui.global::<crate::Diplomacy>().set_mode(mode);
        ui.global::<crate::Consulate>().set_mode(1);
        settle();
        let memory = ui.global::<Strings>().get_feat_memory().to_string();
        click(&ui, &checks_in(&modal(&ui), &memory).remove(0));
        confirm(&ui);
        let keys: Vec<String> = got.borrow()[0].1.split_whitespace().map(str::to_string).collect();
        assert_eq!(keys, ["memory", "consulate", "diplomacy"], "mode {mode}");
    }
}

#[test]
fn the_org_modal_votes_diplomacy_in_once_the_build_offers_it() {
    let (ui, _shown, got) = org_modal(ON);
    let name = format!("{}{}", ui.global::<Strings>().get_feat_diplomacy(), ui.global::<Strings>().get_feat_wip());
    assert_eq!(name, "Diplomacy (Work in Progress)");
    assert!(checks_in(&modal(&ui), &name).is_empty(), "not before");
    ui.global::<crate::Diplomacy>().set_offered(true);
    settle();
    click(&ui, &checks_in(&modal(&ui), &name).remove(0));
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " diplomacy".to_string()));
}
