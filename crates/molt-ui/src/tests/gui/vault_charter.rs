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

/// The feature table's row `name` inside `scope`.
fn line_in(scope: &Handle, name: &str) -> Option<Handle> {
    let want = name.to_string();
    let all = scope.query_descendants().match_type_name("FeatureLine").find_all();
    all.into_iter().find(|l| l.accessible_label().is_some_and(|n| n.as_str() == want))
}

/// What the row's status column says.
fn status(line: &Handle) -> String {
    line.accessible_description().map(|d| d.to_string()).unwrap_or_default()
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
        let boxes = checks_in(&window_root(&ui), &s.get_feat_vault());
        assert_eq!(boxes.len(), usize::from(allowed), "{m}-of-{n}: a box only where there is a choice");
        if let Some(b) = boxes.first() {
            click(&ui, b);
        }
        let after = crate::actions::ritual::charter_features(&ui).contains(&"vault".to_string());
        assert!(!after, "{m}-of-{n}: a click unticks it");
        let shown = |t: &str| Handle::find_by_accessible_label(&ui, t).next().is_some();
        assert_eq!(shown(&low), !allowed && m < 2, "{m}-of-{n}: the low line");
        assert_eq!(shown(&few), !allowed && m >= 2 && n < 5, "{m}-of-{n}: the seats line");
        assert_eq!(shown(&high), !allowed && m >= 2 && n >= 5, "{m}-of-{n}: the high line");
    }
}

/// The reason sits in the vault's own row, not below the table.
#[test]
fn the_vault_reason_sits_beside_the_box() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(4, 5);
    let high = ui.global::<Strings>().get_feat_vault_high().to_string();
    let reason = Handle::find_by_accessible_label(&ui, &high).next().expect("reason shown");
    let row = line_in(&window_root(&ui), "Vault").expect("the row");
    assert_eq!(status(&row), "not possible");
    let (top, low) = (row.absolute_position().y, row.absolute_position().y + row.size().height);
    let at = reason.absolute_position();
    assert!(at.y >= top && at.y + reason.size().height <= low + 1.0, "{} in {top}..{low}", at.y);
    assert!(at.x > row.absolute_position().x + 20.0, "indented or right of the name");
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
    assert_eq!(status(&line_in(&view, &label).expect("the vault's row")), "active", "the proposed vault");
    assert_eq!(status(&line_in(&view, "Robo-Scrum").expect("the board's row")), "off");
    assert!(view.query_descendants().match_type_name("AppCheck").find_all().is_empty(), "nothing to choose here");
}

/// No founding ratifies them: their rows say so and offer no box.
#[test]
fn the_founding_table_names_what_a_later_vote_enables() {
    i_slint_backend_testing::init_no_event_loop();
    let (ui, _shown) = setup_form(3, 5);
    let s = ui.global::<Strings>();
    let names = [s.get_feat_consulate(), s.get_feat_diplomacy()];
    assert!(names.iter().all(|n| line_in(&window_root(&ui), n).is_none()), "not before the build offers it");
    ui.global::<crate::Consulate>().set_offered(true);
    ui.global::<crate::Diplomacy>().set_offered(true);
    settle();
    let before = crate::actions::ritual::charter_features(&ui);
    for name in names {
        let row = line_in(&window_root(&ui), &name).expect("the row");
        assert_eq!(status(&row), "off", "{name}");
        assert!(has_text(&row, &s.get_feat_later()), "{name}: how it is enabled");
        assert!(row.query_descendants().match_type_name("AppCheck").find_all().is_empty(), "{name}");
        click(&ui, &row);
        settle();
    }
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
            checks_in(&dlg, &s.get_feat_vault()).is_empty(),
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
    let vault = ui.global::<Strings>().get_feat_vault();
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
    let name = ui.global::<Strings>().get_feat_consulate();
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

/// Every row has its status; what is unfinished says so there, not in its
/// name, and the columns hold where a row has no box.
#[test]
fn the_feature_table_states_each_rows_status() {
    i_slint_backend_testing::init_no_event_loop();
    for (m, n) in [(3, 5), (1, 3)] {
        let (ui, _shown) = setup_form(m, n);
        let possible = m == 3;
        let s = ui.global::<Strings>();
        let root = window_root(&ui);
        let row = |name: slint::SharedString| line_in(&root, &name).expect("row");
        for locked in [s.get_feat_chat(), s.get_feat_files(), s.get_feat_block_v2()] {
            let row = row(locked);
            assert_eq!(status(&row), "active");
            assert!(has_text(&row, "✓"));
        }
        assert_eq!(status(&row(s.get_feat_memory())), "active", "ticked by default");
        assert_eq!(status(&row(s.get_feat_quests())), "off");
        assert_eq!(status(&row(s.get_feat_vault())), if possible { "active" } else { "not possible" });
        assert_eq!(status(&row(s.get_feat_wallet())), if possible { "off" } else { "not possible" });
        for name in [s.get_feat_quests(), s.get_feat_vault(), s.get_feat_wallet()] {
            assert!(has_text(&row(name), &s.get_feat_st_wip()));
        }
        assert!(!has_text(&row(s.get_feat_memory()), &s.get_feat_st_wip()));
        let words: Vec<f32> = Handle::find_by_element_id(&ui, "FeatureLine::fl-word").map(|e| e.absolute_position().x).collect();
        assert_eq!(words.len(), 7);
        assert!(words.iter().all(|x| (x - words[0]).abs() < 1.0), "{m}-of-{n}: one column: {words:?}");
    }
}

/// S4: the Organization modal votes Robo-Scrum in.
#[test]
fn the_org_modal_votes_the_board_in() {
    let (ui, _shown, got) = org_modal(NEWER);
    let board = ui.global::<Strings>().get_feat_quests();
    let mut boxes = checks_in(&modal(&ui), &board);
    assert_eq!(boxes.len(), 1, "one Robo-Scrum box");
    click(&ui, &boxes.remove(0));
    confirm(&ui);
    let got = got.borrow();
    assert_eq!(got.len(), 1, "one proposal");
    let keys: Vec<&str> = got[0].1.split_whitespace().collect();
    assert_eq!(keys, vec!["quests"]);
}

/// One row "Vault": on without the rotation it offers the update, with
/// what that costs, and says why where it has to wait.
#[test]
fn the_vault_row_offers_its_update() {
    let (ui, _shown, got) = org_modal(ON);
    let row = || line_in(&modal(&ui), "Vault").expect("row");
    assert_eq!(status(&row()), "active", "nothing to offer");
    ui.set_org_rotation_wait("waits: bob runs an older build".into());
    settle();
    assert_eq!(status(&row()), "update available");
    assert!(has_text(&row(), "waits: bob runs an older build"));
    assert!(checks_in(&modal(&ui), "Vault").is_empty(), "not yet");
    ui.set_org_rotation_wait("".into());
    ui.set_org_rotation_available(true);
    settle();
    let vaults = modal(&ui).query_descendants().match_type_name("FeatureLine").find_all();
    let vaults = vaults.iter().filter(|l| l.accessible_label().is_some_and(|n| n.to_lowercase().contains("vault"))).count();
    assert_eq!(vaults, 1, "the vault is named once");
    click(&ui, &checks_in(&modal(&ui), "Vault").remove(0));
    settle();
    assert!(has_text(&row(), "Recovery needs m surviving shares. Backups and phrases alone cannot restore new protected deposits."));
    confirm(&ui);
    assert_eq!(got.borrow()[0].1.trim(), "vault-rotation");
    ui.set_org_feat_votes(crate::FeatureVotes { rotation: true, ..Default::default() });
    ui.set_org_features_modal_open(true);
    settle();
    assert_eq!(status(&row()), "in a vote");
    assert!(checks_in(&modal(&ui), "Vault").is_empty(), "one vote is enough");
}

/// The vault's update is a vote of its own: it neither holds back the
/// Consulate nor goes out a second time.
#[test]
fn an_open_rotation_vote_stands_apart() {
    let (ui, _shown, got) = org_modal(ON);
    ui.global::<crate::Consulate>().set_offered(true);
    ui.set_org_rotation_available(true);
    settle();
    click(&ui, &checks_in(&modal(&ui), "Vault").remove(0));
    ui.set_org_feat_votes(crate::FeatureVotes { rotation: true, ..Default::default() });
    settle();
    assert_eq!(status(&line_in(&modal(&ui), "Vault").expect("row")), "in a vote");
    let consulate = checks_in(&modal(&ui), "Consulate");
    assert_eq!(consulate.len(), 1, "it can be proposed");
    click(&ui, &consulate[0]);
    settle();
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " consulate".to_string()));
}

/// Where a vault is possible the Consulate stands on it: ticking it ticks
/// the vault, unticking the vault takes it back.
#[test]
fn the_consulate_brings_the_vault_along() {
    let (ui, _shown, got) = org_modal(OFFER);
    ui.global::<crate::Consulate>().set_offered(true);
    ui.global::<crate::Diplomacy>().set_offered(true);
    settle();
    let row = |name: &str| line_in(&modal(&ui), name).expect("row");
    let tick = |name: &str| {
        click(&ui, &checks_in(&modal(&ui), name).remove(0));
        settle();
    };
    let on = |name: &str| has_text(&row(name), "✓");
    assert_eq!(status(&row("Consulate")), "needs the Vault");
    assert_eq!(status(&row("Diplomacy")), "off", "stands alone");
    let x = |name: &str| checks_in(&modal(&ui), name).remove(0).absolute_position().x;
    assert!(x("Consulate") > x("Vault") + 15.0 && (x("Diplomacy") - x("Vault")).abs() < 1.0, "indented");
    let gap = row("Consulate").absolute_position().y - row("Vault").absolute_position().y - row("Vault").size().height;
    assert!(gap.abs() < 1.0, "right below: {gap}");
    tick("Consulate");
    assert!(on("Consulate") && on("Vault"));
    assert!(has_text(&row("Consulate"), "The Vault is in the same vote"));
    tick("Vault");
    assert!(!on("Consulate") && !on("Vault"));
    tick("Vault");
    assert!(!on("Consulate") && on("Vault"), "the vault alone");
    tick("Consulate");
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " vault consulate".to_string()));
    // its own vote is under way: the Consulate waits for it
    ui.set_org_feat_votes(crate::FeatureVotes { vault: true, ..Default::default() });
    ui.set_org_features_modal_open(true);
    settle();
    assert_eq!((status(&row("Vault")).as_str(), status(&row("Consulate")).as_str()), ("in a vote", "needs the Vault"));
    assert!(checks_in(&modal(&ui), "Consulate").is_empty());
}

/// The bots stand on the Consulate: alone once it is on, else both go in
/// one vote, and the Vault where one is possible.
#[test]
fn the_bots_are_voted_in_with_or_after_the_consulate() {
    let (ui, _shown, got) = org_modal(FEW);
    let c = ui.global::<crate::Consulate>();
    c.set_offered(true);
    settle();
    let row = || line_in(&modal(&ui), "Bots");
    let tick = |name: &str| {
        click(&ui, &checks_in(&modal(&ui), name).remove(0));
        settle();
    };
    let on = |name: &str| has_text(&line_in(&modal(&ui), name).expect("row"), "✓");
    assert!(row().is_none(), "a build without them offers none");
    c.set_bots_offered(true);
    settle();
    assert_eq!(status(&row().expect("row")), "needs the Consulate");
    tick("Bots");
    assert!(on("Bots") && on("Consulate"));
    tick("Consulate");
    assert!(!on("Bots") && !on("Consulate"), "not without it");
    tick("Bots");
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " consulate consulate-bots".to_string()));

    // the Consulate's own vote goes first
    ui.set_org_feat_votes(crate::FeatureVotes { consulate: true, ..Default::default() });
    ui.set_org_features_modal_open(true);
    settle();
    assert!(checks_in(&modal(&ui), "Bots").is_empty());
    ui.set_org_feat_votes(crate::FeatureVotes::default());
    c.set_mode(1);
    settle();
    assert_eq!(status(&row().expect("row")), "off");
    assert!(on("Bots"), "still picked");
    confirm(&ui);
    assert_eq!(got.borrow()[1].1, " consulate consulate-bots");
    ui.set_org_feat_votes(crate::FeatureVotes { bots: true, ..Default::default() });
    ui.set_org_features_modal_open(true);
    settle();
    assert_eq!(status(&row().expect("row")), "in a vote");
    assert!(checks_in(&modal(&ui), "Bots").is_empty(), "one vote is enough");
    ui.set_org_feat_votes(crate::FeatureVotes::default());
    ui.set_org_feat_bots(true);
    settle();
    assert_eq!(status(&row().expect("row")), "active");

    let (ui, _shown, got) = org_modal(OFFER);
    let c = ui.global::<crate::Consulate>();
    c.set_offered(true);
    c.set_bots_offered(true);
    settle();
    let tick = |name: &str| {
        click(&ui, &checks_in(&modal(&ui), name).remove(0));
        settle();
    };
    tick("Bots");
    tick("Vault");
    assert!(!has_text(&line_in(&modal(&ui), "Bots").expect("row"), "✓"), "the Vault takes both back");
    tick("Bots");
    confirm(&ui);
    assert_eq!(got.borrow()[0].1, " vault consulate consulate-bots");
}

/// The row names what holds the bots back, in place of the box.
#[test]
fn the_bots_row_names_what_is_missing() {
    let (ui, _shown, _got) = org_modal(FEW);
    let c = ui.global::<crate::Consulate>();
    c.set_offered(true);
    c.set_bots_offered(true);
    c.set_mode(1);
    ui.set_org_bots_wait("waits: bob runs an older build".into());
    settle();
    let row = || line_in(&modal(&ui), "Bots").expect("row");
    assert!(has_text(&row(), "waits: bob runs an older build"));
    assert!(checks_in(&modal(&ui), "Bots").is_empty());
    ui.set_org_bots_wait("".into());
    settle();
    assert_eq!(checks_in(&modal(&ui), "Bots").len(), 1);
}

/// Without a possible vault it goes alone and says why; one that runs
/// without a possible one names the offer.
#[test]
fn the_consulate_goes_without_an_impossible_vault() {
    for (enable, why) in [(NEWER, "needs a newer republic"), (FEW, "needs 5 or more members")] {
        let (ui, _shown, got) = org_modal(enable);
        ui.global::<crate::Consulate>().set_offered(true);
        settle();
        let row = line_in(&modal(&ui), "Consulate").expect("row");
        assert_eq!(status(&row), "off");
        assert!(has_text(&row, &format!("without the Vault: {why}")));
        click(&ui, &checks_in(&modal(&ui), "Consulate").remove(0));
        confirm(&ui);
        assert_eq!(got.borrow()[0].1, " consulate");
    }
    let (ui, _shown, _got) = org_modal(OFFER);
    let g = ui.global::<crate::Consulate>();
    for (mode, word) in [(1, "active"), (2, "paused"), (3, "off")] {
        g.set_mode(mode);
        settle();
        let row = line_in(&modal(&ui), "Consulate").expect("row");
        assert_eq!(status(&row), word);
        assert_eq!(has_text(&row, "Switch on"), mode == 3);
        assert_eq!(checks_in(&modal(&ui), "Vault").len(), 1, "the vault is offered");
    }
}

/// The table under Organization: the dialog's rows without a box.
#[test]
fn the_organization_shows_the_same_table() {
    let (ui, _shown, _got) = org_modal(OFFER);
    ui.set_org_features_modal_open(false);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "organization".into(), ..SurfaceTab::default() }])));
    ui.set_selected_surface("organization".into());
    ui.set_selected_view("status".into());
    let c = ui.global::<crate::Consulate>();
    c.set_offered(true);
    c.set_mode(2);
    ui.set_org_feat_votes(crate::FeatureVotes { quests: true, ..Default::default() });
    let went: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = went.clone();
    ui.on_select_view(move |s, v| sink.borrow_mut().push(format!("{s} {v}")));
    // both languages, a large font, three themes, a narrow window
    for (width, font, lang, theme) in [(1440, 14.0, 0, 0), (1440, 21.0, 1, 1), (990, 14.0, 1, 2), (990, 21.0, 1, 0)] {
        ui.window().set_size(slint::PhysicalSize::new(width, 2400));
        apply_strings(&ui, lang);
        ui.global::<Theme>().set_fs_app(font);
        ui.global::<Theme>().set_theme_index(theme);
        settle();
        settle();
        let table = Handle::find_by_element_type_name(&ui, "OrgFeatures").next().expect("the table");
        let (left, right) = (table.absolute_position().x, table.absolute_position().x + table.size().width);
        let rows = table.query_descendants().match_type_name("FeatureLine").find_all();
        assert_eq!(rows.len(), 7, "chat, files, wiki, board, vault, consulate, wallet");
        let mut low = f32::MIN;
        for row in &rows {
            let (y, h) = (row.absolute_position().y, row.size().height);
            assert!(y >= low - 0.5, "{width} {font}: rows do not overlap");
            assert!(h >= 28.0 && h < 9.0 * font, "{width} {font}: {h}");
            low = y + h;
            for e in row.query_descendants().match_predicate(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text)).find_all() {
                let (at, size) = (e.absolute_position(), e.size());
                assert!(at.x >= left && at.x + size.width <= right + 0.5, "{width} {font}: {:?} {} + {} in {left}..{right}", e.accessible_label(), at.x, size.width);
                assert!(at.y >= y && at.y + size.height <= low + 0.5, "{width} {font}: {:?} in its row", e.accessible_label());
            }
        }
        assert!(table.query_descendants().match_type_name("AppCheck").find_all().is_empty(), "to read, not to pick");
    }
    apply_strings(&ui, 0);
    settle();
    let table = Handle::find_by_element_type_name(&ui, "OrgFeatures").next().expect("the table");
    assert_eq!(status(&line_in(&table, "Robo-Scrum").expect("row")), "in a vote");
    assert_eq!(status(&line_in(&table, "Consulate").expect("row")), "paused");
    let vote = Handle::find_by_accessible_label(&ui, "To the vote").next().expect("the way");
    click(&ui, &vote);
    assert_eq!(*went.borrow(), ["organization pending"]);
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
    let name = ui.global::<Strings>().get_feat_diplomacy();
    assert!(checks_in(&modal(&ui), &name).is_empty(), "not before");
    ui.global::<crate::Diplomacy>().set_offered(true);
    settle();
    click(&ui, &checks_in(&modal(&ui), &name).remove(0));
    confirm(&ui);
    assert_eq!(got.borrow()[0], ("set_features".to_string(), " diplomacy".to_string()));
}
