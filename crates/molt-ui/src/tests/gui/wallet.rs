// SPDX-License-Identifier: GPL-3.0-or-later
//! The purse on screen (wallet plan §11): the warning beside the address,
//! the founding wizard's last step, the wizard checkbox (W9) and the
//! panel of a later enable (W10). Element lookups: live-preview only.

use molt_core::wallet::{RunStage, WalletPhase, WalletRunView, WalletView};

use super::*;

type Handle = i_slint_backend_testing::ElementHandle;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn backend() {
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

/// Does `e` carry a `Text` labelled `label` among its descendants?
fn has_text(e: &Handle, label: &str) -> bool {
    let want = label.to_string();
    e.query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == want))
        .find_first()
        .is_some()
}

fn shown(ui: &AppWindow, label: &str) -> bool {
    Handle::find_by_accessible_label(ui, label).next().is_some()
}

/// Is any element's label on screen one `pred` accepts?
fn any_text(ui: &AppWindow, pred: impl Fn(&str) -> bool + 'static) -> bool {
    i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| pred(l.as_str())))
        .find_first()
        .is_some()
}

fn one(ui: &AppWindow, label: &str) -> Handle {
    Handle::find_by_accessible_label(ui, label)
        .next()
        .unwrap_or_else(|| panic!("{label:?} on screen"))
}

const ADDRESS: &str = "44AFFq5kSiGBoZ4NMDwYtN18obc8AemS33DBLWs3H7otXft3XjrpDtQGv7SqSsaBYBb98uNbr2VBBEt7f2wfn3RVGQBEP3A";

fn ready() -> WalletView {
    WalletView {
        address: ADDRESS.to_string(),
        network: "mainnet".to_string(),
        balance: 1_250_000_000_000,
        threshold: 2,
        participants: 3,
        phase: WalletPhase::Ready,
        can_watch: true,
        scan_has_data: true,
        scan_current: true,
        connected: true,
        ..WalletView::default()
    }
}

fn readiness(needs_consent: bool) -> WalletRunView {
    WalletRunView {
        stage: RunStage::Ready,
        done: 1,
        of: 3,
        missing: vec!["b".to_string(), "c".to_string()],
        needs_consent,
        ..WalletRunView::default()
    }
}

/// The main window on Wallet › `view`, `v` applied.
fn wallet_screen(view: &str, v: &WalletView) -> (AppWindow, Shown) {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 900));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "wallet".into(),
        gated: true,
        ..SurfaceTab::default()
    }])));
    ui.set_selected_surface("wallet".into());
    ui.set_selected_view(view.into());
    crate::wallet::apply_wallet(&ui, 0, "w", Some(v));
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

/// W11: large, directly above the address, not dismissable.
#[test]
fn the_warning_sits_beside_the_address() {
    let (ui, _shown) = wallet_screen("receive", &ready());
    let warning = one(&ui, &ui.global::<Strings>().get_wl_warning());
    let address = one(&ui, ADDRESS);
    let (w, a) = (warning.absolute_position(), address.absolute_position());
    let w_bottom = w.y + warning.size().height;
    assert!(w_bottom <= a.y + 0.5, "the warning {w_bottom} above the address {}", a.y);
    assert!(a.y - w_bottom < 40.0, "directly above: gap {}", a.y - w_bottom);
    assert!((w.x - a.x).abs() < 20.0, "one column: {} vs {}", w.x, a.x);
    let s = ui.global::<Strings>();
    assert!(!shown(&ui, &s.get_set_close()), "nothing closes it");
}

/// E-W2: a committed purse not final yet reads pending on Receive, not
/// "No purse yet".
#[test]
fn the_receive_pane_says_pending_while_the_purse_is_not_final() {
    let pending = WalletView { address: String::new(), address_pending: true, ..ready() };
    let (ui, _shown) = wallet_screen("receive", &pending);
    assert!(shown(&ui, "Address pending - waits for all members"));
    assert!(!shown(&ui, "No purse yet"));
    let (ui, _shown) = wallet_screen("receive", &WalletView { address: String::new(), ..ready() });
    assert!(shown(&ui, "No purse yet"));
}

/// U1-U2: without a purse the balance offers the set-up, with one the
/// figure; pending only when > 0.
#[test]
fn the_balance_shows_the_figure_or_the_set_up() {
    let (ui, _shown) = wallet_screen("balance", &ready());
    assert!(shown(&ui, "1.25 XMR"));
    let pending = ui.global::<Strings>().get_wl_pending().to_string();
    assert!(!any_text(&ui, move |l| l.ends_with(&pending)), "nothing pending: no line");
    let (ui, _shown) = wallet_screen("balance", &WalletView { pending: 500_000_000_000, ..ready() });
    assert!(shown(&ui, "0.5 XMR pending"));
    let none = WalletView {
        phase: WalletPhase::NoPurse,
        address: String::new(),
        ..ready()
    };
    let (ui, _shown) = wallet_screen("balance", &none);
    let set_up = ui.global::<Strings>().get_wl_set_up().to_string();
    assert!(shown(&ui, &set_up), "the set-up button");
    assert!(!shown(&ui, "0 XMR"));
}

/// The dust row wraps inside its row: the whole sentence stays readable.
#[test]
fn the_dust_row_wraps_inside_its_row() {
    use molt_core::wallet::WalletTxView;
    let mut v = ready();
    v.history = vec![
        WalletTxView { txid: "aa".to_string(), incoming: true, amount: 1_000_000_000_000, height: 9, at: Some(0), confirmations: 30, pending_amount: Some(0), dust: 0 },
        WalletTxView { incoming: true, amount: 300_000_000, dust: 1204, ..WalletTxView::default() },
    ];
    let (ui, _shown) = wallet_screen("history", &v);
    ui.window().set_size(slint::PhysicalSize::new(700, 900));
    settle();
    let line = "Dust: 1,204 tiny payments (0.0003 XMR) - often sent to track a wallet, shown together";
    let rows: Vec<Handle> = Handle::find_by_accessible_label(&ui, line).collect();
    let row = rows
        .iter()
        .find(|h| h.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem))
        .expect("the dust row");
    let text = rows
        .iter()
        .find(|h| h.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text))
        .expect("the dust text");
    let (r, t) = (row.absolute_position(), text.absolute_position());
    assert!(t.y >= r.y - 0.5 && t.y + text.size().height <= r.y + row.size().height + 0.5, "the text inside its row");
    assert!(t.x + text.size().width <= r.x + row.size().width + 0.5, "no overflow to the right");
    let normal = Handle::find_by_accessible_label(&ui, "+ 1 XMR")
        .find(|h| h.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text))
        .expect("a plain amount");
    assert!(text.size().height > normal.size().height * 1.5, "wrapped: {}", text.size().height);
}

/// Send is locked with one line.
#[test]
fn send_is_one_locked_line() {
    let (ui, _shown) = wallet_screen("send", &ready());
    assert!(shown(&ui, &ui.global::<Strings>().get_wl_send_locked()));
}

/// The founder's sealed wizard of a founding with the purse.
fn sealed_wizard(v: &WalletView) -> (AppWindow, Shown) {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 1800));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Create);
    ui.set_cw_name("a".into());
    ui.set_cw_step(1);
    ui.set_cw_outcome(1);
    crate::wallet::apply_wallet(&ui, 0, "w", Some(v));
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

/// W9: after the seal the wizard moves on to the purse stage by itself:
/// the node first where none is set, then the bar; Enter stays open.
#[test]
fn the_wizard_ends_with_the_purse_stage() {
    let founding = WalletView {
        phase: WalletPhase::Init,
        founding: true,
        run: Some(WalletRunView {
            daemon_hint: "http://abc.onion:18081".to_string(),
            ..readiness(false)
        }),
        ..WalletView::default()
    };
    let (ui, _shown) = sealed_wizard(&founding);
    let s = ui.global::<Strings>();
    assert!(shown(&ui, &s.get_wl_stage_title()), "the purse stage");
    assert!(shown(&ui, &s.get_wl_choose_node()), "no node yet: choose one");
    assert_eq!(ui.global::<Purse>().get_node_draft(), "http://abc.onion:18081", "prefilled");
    assert!(shown(&ui, &s.get_enter_republic()), "Enter republic stays open");

    ui.global::<Purse>().set_node("http://abc.onion:18081".into());
    settle();
    assert!(!shown(&ui, &s.get_wl_choose_node()));
    assert!(shown(&ui, "Waiting for members 1/3"));
    assert!(shown(&ui, "Missing: b, c"));

    let done = WalletView { founding: true, ..ready() };
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&done));
    settle();
    assert!(shown(&ui, ADDRESS) && shown(&ui, &s.get_wl_warning()), "the address and its warning end it");

    let plain = WalletView { phase: WalletPhase::NoPurse, ..WalletView::default() };
    let (ui, _shown) = sealed_wizard(&plain);
    assert!(!shown(&ui, &ui.global::<Strings>().get_wl_stage_title()), "no purse in the charter: ends at the seal");
}

/// W10: a later enable shows the stage as a panel over the main window,
/// asks the consent, says everyone must be online, and Try again after
/// an abort.
#[test]
fn a_late_enable_shows_the_panel() {
    let view = WalletView {
        phase: WalletPhase::Init,
        run: Some(readiness(true)),
        threshold: 2,
        participants: 3,
        ..WalletView::default()
    };
    let (ui, _shown) = wallet_screen("history", &view);
    ui.global::<Purse>().set_node("http://abc.onion:18081".into());
    let said: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = said.clone();
    ui.global::<Purse>().on_consent(move |a| sink.borrow_mut().push(a));
    settle();
    let s = ui.global::<Strings>();
    let panel = Handle::find_by_element_type_name(&ui, "ConfirmModal")
        .next()
        .expect("the panel is up");
    assert!(has_text(&panel, &s.get_wl_online()), "everyone must be online");
    assert!(has_text(&panel, &s.get_wl_note_sees()), "what the consent covers");
    let agree = s.get_wl_agree().to_string();
    let button = panel
        .query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == agree))
        .find_first()
        .expect("Agree");
    click(&ui, &button);
    assert_eq!(*said.borrow(), vec![true]);

    // closed, it stays closed for this run, and comes back for the next
    ui.global::<Purse>().set_panel_dismissed(true);
    settle();
    assert!(Handle::find_by_element_type_name(&ui, "ConfirmModal").next().is_none());
    let mut aborted = view.clone();
    aborted.run = Some(WalletRunView {
        stage: RunStage::Aborted,
        reason: Some("declined".to_string()),
        missing: vec!["b".to_string()],
        of: 3,
        ..WalletRunView::default()
    });
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&aborted));
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&view));
    settle();
    assert!(Handle::find_by_element_type_name(&ui, "ConfirmModal").next().is_some(), "a new run reopens it");

    crate::wallet::apply_wallet(&ui, 0, "w", Some(&aborted));
    settle();
    assert!(shown(&ui, "b declined"));
    assert!(shown(&ui, &s.get_wl_try_again()));

    // the purse committed: the panel stays with the address until closed
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&view));
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&ready()));
    settle();
    let panel = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("still up");
    assert!(has_text(&panel, ADDRESS) && has_text(&panel, &s.get_wl_warning()));
    ui.global::<Purse>().set_panel_dismissed(true);
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&ready()));
    settle();
    assert!(Handle::find_by_element_type_name(&ui, "ConfirmModal").next().is_none(), "closed for good");
}

/// A voted set-up with no run in memory (every seat restarted) can be
/// started from the window, not only over MCP.
#[test]
fn a_voted_set_up_without_a_run_offers_the_start() {
    let view = WalletView {
        phase: WalletPhase::Init,
        can_start: true,
        threshold: 2,
        participants: 3,
        ..WalletView::default()
    };
    let (ui, _shown) = wallet_screen("balance", &view);
    ui.global::<Purse>().set_node("http://abc.onion:18081".into());
    let asked = Rc::new(RefCell::new(0));
    let sink = asked.clone();
    ui.global::<Purse>().on_retry(move || *sink.borrow_mut() += 1);
    settle();
    let s = ui.global::<Strings>();
    assert!(shown(&ui, &s.get_wl_not_running()));
    click(&ui, &one(&ui, &s.get_wl_try_again()));
    assert_eq!(*asked.borrow(), 1);

    let waiting = WalletView { can_start: false, ..view };
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&waiting));
    settle();
    assert!(!shown(&ui, &s.get_wl_try_again()), "a start is due: nothing to press");
}

fn setup_form(m: i32, n: i32) -> (AppWindow, Shown) {
    backend();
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

/// W9: unchecked by default; tickable where 2 <= m <= n-1, else locked
/// off with one line of reason; ticked, the three consent lines sit below.
#[test]
fn the_wallet_checkbox_is_opt_in_within_bounds() {
    for (m, n, allowed) in [(2, 3, true), (3, 4, true), (1, 3, false), (3, 3, false)] {
        let (ui, _shown) = setup_form(m, n);
        let s = ui.global::<Strings>();
        let wallet = || crate::actions::ritual::charter_features(&ui).contains(&"wallet".to_string());
        assert!(!wallet(), "{m}-of-{n}: off by default");
        assert!(!shown(&ui, &s.get_wl_note_lost()), "{m}-of-{n}: no consent lines yet");
        let label = s.get_feat_wallet().to_string();
        let row = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppCheck")
            .find(|c| {
                c.query_descendants()
                    .match_predicate({
                        let label = label.clone();
                        move |d| d.accessible_label().is_some_and(|l| l.as_str() == label)
                    })
                    .find_first()
                    .is_some()
            })
            .expect("the wallet row");
        click(&ui, &row);
        assert_eq!(wallet(), allowed, "{m}-of-{n}: a click ticks it iff allowed");
        assert_eq!(shown(&ui, &s.get_wl_note_lost()), allowed, "{m}-of-{n}: the consent lines");
        assert_eq!(shown(&ui, &s.get_wl_bounds_low()), !allowed && m < 2, "{m}-of-{n}: low");
        assert_eq!(shown(&ui, &s.get_wl_bounds_high()), !allowed && m >= 2, "{m}-of-{n}: high");
    }
}

/// The organization dialog's purse box proposes the set-up vote (W4),
/// never a set_features value; outside the bounds it names why.
#[test]
fn the_org_modal_proposes_the_set_up() {
    // a ratified `wallet` feature whose founding set-up never landed is no purse (W10)
    for (phase, ratified) in [(WalletPhase::NoPurse, false), (WalletPhase::NoPurse, true), (WalletPhase::Bounds, false)] {
        backend();
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, 0);
        ui.window().set_size(slint::PhysicalSize::new(1100, 800));
        ui.set_org_feat_memory(true);
        ui.set_org_feat_wallet(ratified);
        crate::wallet::apply_wallet(&ui, 0, "w", Some(&WalletView { phase, ..WalletView::default() }));
        ui.global::<Purse>().set_node("http://abc.onion:18081".into());
        let proposed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = proposed.clone();
        ui.on_org_propose(move |op, _| sink.borrow_mut().push(op.to_string()));
        let set_up = Rc::new(std::cell::Cell::new(0));
        let count = set_up.clone();
        ui.global::<Purse>().on_set_up(move || count.set(count.get() + 1));
        let _shown = show_headless(&ui);
        ui.set_org_features_modal_open(true);
        settle();
        let s = ui.global::<Strings>();
        let dlg = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("the dialog");
        let label = format!("{}{}", s.get_feat_wallet(), s.get_feat_wip());
        let boxes: Vec<Handle> = dlg
            .query_descendants()
            .match_type_name("AppCheck")
            .find_all()
            .into_iter()
            .filter(|c| has_text(c, &label))
            .collect();
        if phase == WalletPhase::Bounds {
            assert!(boxes.is_empty(), "no purse box outside the bounds");
            assert!(has_text(&dlg, &s.get_wl_bounds()), "the reason");
            continue;
        }
        assert_eq!(boxes.len(), 1, "one purse box (ratified={ratified})");
        click(&ui, &boxes[0]);
        let propose = s.get_oc_propose().to_string();
        let button = dlg
            .query_descendants()
            .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == propose))
            .find_first()
            .expect("the propose button");
        click(&ui, &button);
        settle();
        assert_eq!(set_up.get(), 1, "the set-up vote (ratified={ratified})");
        assert!(proposed.borrow().is_empty(), "no set_features: {:?}", proposed.borrow());
    }
}

/// W9: the joiner's wizard ends with the same purse stage after its seal.
#[test]
fn the_joiners_wizard_ends_with_the_purse_stage() {
    backend();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 1800));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Join);
    ui.set_jw_step(1);
    ui.set_jw_republic("a".into());
    ui.set_jw_feat_wallet(true);
    ui.set_jw_sealed(true);
    let founding = WalletView {
        phase: WalletPhase::Init,
        founding: true,
        run: Some(readiness(false)),
        ..WalletView::default()
    };
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&founding));
    let _shown = show_headless(&ui);
    settle();
    let s = ui.global::<Strings>();
    assert!(shown(&ui, &s.get_wl_stage_title()), "the purse stage");
    assert!(shown(&ui, &s.get_wl_choose_node()), "no node yet: choose one");
    assert!(shown(&ui, &s.get_enter_republic()), "Enter republic stays open");
    ui.global::<Purse>().set_node("http://abc.onion:18081".into());
    settle();
    assert!(shown(&ui, "Waiting for members 1/3"));
}

/// A seat asked for its consent can answer it before it has a node:
/// a decline needs none (W6).
#[test]
fn the_consent_is_asked_before_a_node_is_set() {
    let view = WalletView {
        phase: WalletPhase::Init,
        run: Some(readiness(true)),
        ..WalletView::default()
    };
    let (ui, _shown) = wallet_screen("history", &view);
    let said: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = said.clone();
    ui.global::<Purse>().on_consent(move |a| sink.borrow_mut().push(a));
    settle();
    let s = ui.global::<Strings>();
    let panel = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("the panel is up");
    assert!(has_text(&panel, &s.get_wl_choose_node()), "the node is asked");
    assert!(has_text(&panel, &s.get_wl_note_lost()), "what the consent covers");
    let decline = s.get_wl_decline().to_string();
    let button = panel
        .query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == decline))
        .find_first()
        .expect("Decline");
    click(&ui, &button);
    assert_eq!(*said.borrow(), vec![false]);
}

/// The organization dialog's purse box: ticked, it shows what it consents
/// to, and asks for the node first where none is set (U4).
#[test]
fn the_org_modal_asks_the_node_and_shows_the_consent() {
    backend();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1100, 900));
    ui.set_org_feat_memory(true);
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&WalletView { phase: WalletPhase::NoPurse, ..WalletView::default() }));
    let set_up = Rc::new(std::cell::Cell::new(0));
    let count = set_up.clone();
    ui.global::<Purse>().on_set_up(move || count.set(count.get() + 1));
    let _shown = show_headless(&ui);
    ui.set_org_features_modal_open(true);
    settle();
    let s = ui.global::<Strings>();
    let dlg = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("the dialog");
    assert!(!has_text(&dlg, &s.get_wl_note_sees()), "unticked: no lines");
    let label = format!("{}{}", s.get_feat_wallet(), s.get_feat_wip());
    let purse_box = dlg
        .query_descendants()
        .match_type_name("AppCheck")
        .find_all()
        .into_iter()
        .find(|c| has_text(c, &label))
        .expect("the purse box");
    click(&ui, &purse_box);
    settle();
    let dlg = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("the dialog");
    for line in [s.get_wl_note_sees(), s.get_wl_note_lost(), s.get_wl_note_spend()] {
        assert!(has_text(&dlg, &line), "{line}");
    }
    assert!(has_text(&dlg, &s.get_wl_choose_node()), "no node: asked first");
    let propose = s.get_oc_propose().to_string();
    let find_propose = |dlg: &Handle| {
        let propose = propose.clone();
        dlg.query_descendants()
            .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == propose))
            .find_first()
            .expect("the propose button")
    };
    click(&ui, &find_propose(&dlg));
    settle();
    assert_eq!(set_up.get(), 0, "no node: nothing proposed");
    ui.global::<Purse>().set_node("http://abc.onion:18081".into());
    settle();
    let dlg = Handle::find_by_element_type_name(&ui, "ConfirmModal").next().expect("the dialog");
    assert!(!has_text(&dlg, &s.get_wl_choose_node()));
    click(&ui, &find_propose(&dlg));
    settle();
    assert_eq!(set_up.get(), 1, "the set-up vote");
}

/// A clearnet node's acknowledgement gates its confirmation, and the
/// confirmation stores the very URL it showed; it sits above the
/// organization dialog that asked for it.
#[test]
fn a_clearnet_node_needs_the_acknowledgement() {
    backend();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    ui.window().set_size(slint::PhysicalSize::new(1100, 900));
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&WalletView { phase: WalletPhase::NoPurse, ..WalletView::default() }));
    let got: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = got.clone();
    ui.global::<Purse>().on_node_confirmed(move |u| sink.borrow_mut().push(u.to_string()));
    let _shown = show_headless(&ui);
    ui.set_org_features_modal_open(true);
    ui.global::<Purse>().set_confirm_url("https://n.example.org:18089".into());
    ui.global::<Purse>().set_confirm_kind(1);
    settle();
    let s = ui.global::<Strings>();
    let modals = Handle::find_by_element_type_name(&ui, "ConfirmModal").collect::<Vec<_>>();
    let top = modals
        .iter()
        .find(|m| has_text(m, &s.get_wl_cn_title()))
        .expect("the node warning");
    assert!(
        std::ptr::eq(top, modals.last().expect("modals")),
        "the warning draws above the dialog that asked"
    );
    let confirm = s.get_wl_cn_confirm().to_string();
    let button = top
        .query_descendants()
        .match_predicate(move |d| d.accessible_label().is_some_and(|l| l.as_str() == confirm))
        .find_first()
        .expect("Confirm node");
    click(&ui, &button);
    settle();
    assert!(got.borrow().is_empty(), "not without the acknowledgement");
    let ack = s.get_wl_cn_ack().to_string();
    let check = top
        .query_descendants()
        .match_type_name("AppCheck")
        .find_all()
        .into_iter()
        .find(|c| has_text(c, &ack))
        .expect("the acknowledgement");
    click(&ui, &check);
    settle();
    click(&ui, &button);
    settle();
    assert_eq!(*got.borrow(), vec!["https://n.example.org:18089".to_string()]);
    assert_eq!(ui.global::<Purse>().get_confirm_kind(), 0, "closed");
}

/// Plaintext to a clearnet node adds one warning line to its
/// acknowledgement (decided 2026-10-11); https keeps the dialog as it was.
#[test]
fn a_plaintext_node_warns_in_its_acknowledgement() {
    backend();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let _shown = show_headless(&ui);
    let warning = ui.global::<Strings>().get_wl_cn_plaintext().to_string();
    assert!(!warning.is_empty() && !warning.contains('\u{2014}'), "{warning}");
    let p = ui.global::<Purse>();
    p.set_confirm_url("https://n.example.org:18089".into());
    p.set_confirm_kind(1);
    settle();
    assert!(shown(&ui, &ui.global::<Strings>().get_wl_cn_title()));
    assert!(!shown(&ui, &warning), "https: no plaintext line");
    p.set_confirm_kind(0);
    p.set_confirm_url("http://n.example.org:18081".into());
    p.set_confirm_kind(3);
    settle();
    assert!(shown(&ui, &ui.global::<Strings>().get_wl_cn_title()));
    assert!(shown(&ui, &warning), "the plaintext line");
}

/// The node flow against a real engine: an onion node is stored confirmed
/// and leaves non-onion dialing off; a clearnet node is stored only once
/// acknowledged, and then switches non-onion dialing on.
#[test]
fn the_node_flow_reaches_the_engine() {
    backend();
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let (w, _) = node_with_chat(tmp.path());
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let cx = Ctx {
        rt: rt.handle().clone(),
        wallet: w.clone().into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    crate::actions::wallet::wire(&ui, &cx);
    let session = |w: &WalletHandle| match rt.block_on(w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s,
        other => panic!("a session: {other:?}"),
    };
    let wait = |pred: &dyn Fn(&SessionView) -> bool| {
        for _ in 0..200 {
            if pred(&session(&w)) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    let p = ui.global::<Purse>();
    let onion = "http://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion:18081";
    p.invoke_use_node(onion.into());
    assert!(
        wait(&|s| s.settings.wallet_daemon_url == onion && s.settings.wallet_daemon_confirmed),
        "the onion node, confirmed"
    );
    assert!(!session(&w).clearnet_session, "an onion node opens no clearnet dialing");
    assert_eq!(p.get_confirm_kind(), 0, "no acknowledgement for an onion");

    let clear = "https://n.example.org:18089";
    p.invoke_use_node(clear.into());
    assert_eq!(p.get_confirm_kind(), 1, "the acknowledgement first");
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(session(&w).settings.wallet_daemon_url, onion, "nothing stored yet");
    p.invoke_node_confirmed(clear.into());
    assert!(
        wait(&|s| s.settings.wallet_daemon_url == clear && s.settings.wallet_daemon_confirmed && s.clearnet_session),
        "the clearnet node, confirmed, dialing on"
    );
    let plain = "http://n.example.org:18081";
    p.invoke_use_node(plain.into());
    assert_eq!(p.get_confirm_kind(), 3, "the acknowledgement with its plaintext line");
    p.invoke_node_confirmed(plain.into());
    assert!(
        wait(&|s| s.settings.wallet_daemon_url == plain && s.settings.wallet_daemon_confirmed),
        "the plaintext node, confirmed"
    );
}

#[test]
fn wallet_visibility_and_sync_are_distinct_from_empty_history() {
    let v = WalletView { can_watch: false, ..ready() };
    let (ui, _shown) = wallet_screen("history", &v);
    assert!(shown(&ui, "History not visible yet"));
    assert!(!shown(&ui, "Nothing received yet"));
    ui.global::<Purse>().set_node("http://node.onion".into());
    let mut v = ready();
    v.balance = 0;
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&v));
    settle();
    assert!(shown(&ui, "Receive and watch only"));
    assert!(shown(&ui, "Nothing received yet"));
    v.scan_paused = Some("update needed".into());
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&v));
    settle();
    assert!(shown(&ui, "Scanning paused: update needed"));
    assert!(!shown(&ui, "Nothing received yet"));
    assert!(!ui.global::<Purse>().get_node_action());
    ui.set_selected_view("balance".into());
    settle();
    assert!(shown(&ui, "Last known balance"));
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&WalletView { phase: WalletPhase::Ready, can_watch: true, ..Default::default() }));
    settle();
    assert!(!shown(&ui, "0 XMR"));
}

#[test]
fn wallet_setup_is_visible_without_node_and_suggestion_is_local_to_run() {
    let mut r = readiness(true);
    r.daemon_hint = "http://suggestion.onion".into();
    let v = WalletView { phase: WalletPhase::Init, run: Some(r), ..Default::default() };
    let (ui, _shown) = wallet_screen("balance", &v);
    let p = ui.global::<Purse>();
    p.set_panel_dismissed(true);
    settle();
    assert!(shown(&ui, "Waiting for members 1/3"));
    assert!(shown(&ui, "Suggested by a member"));
    crate::wallet::apply_wallet(&ui, 0, "other", Some(&ready()));
    assert_eq!(p.get_node_draft(), "");
}

#[test]
fn wallet_vote_precedes_another_setup_and_send_is_last() {
    use crate::surfaces::{surface_data, SurfacesBundle};
    use std::collections::HashMap;
    let v = WalletView { phase: WalletPhase::NoPurse, participants: 3, ..Default::default() };
    let (ui, _shown) = wallet_screen("balance", &v);
    let snap = serde_json::from_value(serde_json::json!({
        "surface": "wallet", "gated": true, "applied": [],
        "pending": [{"id": 7, "surface": "wallet", "state": "proposed", "approvals": 1,
                     "threshold": 2, "payload": {"op": "wallet_init"}}]
    })).expect("snapshot");
    let mut tab = surface_data(0, molt_core::Surface::Wallet, &snap, "a", None, &HashMap::new(), &HashMap::new());
    let vote = tab.pending.pop().expect("setup vote");
    tab.pending.resize_with(LIST_PAGE_SIZE, ProposalRowData::default);
    tab.pending.push(vote);
    let mut bundle = SurfacesBundle {
        member: "a".into(), wallet: Some(v), surfaces: vec![tab], ..Default::default()
    };
    crate::mirror::apply_surfaces(&ui, &bundle);
    settle();
    let views = ui.get_surfaces().row_data(0).expect("wallet").views;
    let keys: Vec<_> = views.iter().map(|row| row.key.to_string()).collect();
    assert_eq!(keys, ["balance", "history", "receive", "status", "settings", "send"]);
    assert!(shown(&ui, "1 of 2 approvals"));
    assert!(!shown(&ui, "Propose setup"));
    let route = Rc::new(RefCell::new(String::new()));
    let sink = route.clone();
    ui.on_select_view(move |surface, key| *sink.borrow_mut() = format!("{surface}/{key}"));
    let page = Rc::new(std::cell::Cell::new(0));
    let delta = page.clone();
    ui.on_page_list(move |_, _, n| delta.set(n));
    click(&ui, &one(&ui, "Review vote"));
    assert_eq!(page.get(), 1);
    bundle.surfaces[0].pending[LIST_PAGE_SIZE].my_vote = 1;
    crate::mirror::apply_surfaces(&ui, &bundle);
    settle();
    assert!(shown(&ui, "View vote"));
    assert!(shown(&ui, "Waiting for approvals"));
    assert_eq!(route.borrow().as_str(), "wallet/status");
}

#[test]
fn wallet_locked_receipt_has_an_accessible_copy_action() {
    let tx = serde_json::from_value(serde_json::json!({
        "txid": "aa", "incoming": true, "amount": 1000000000000u64, "pending_amount": 500000000000u64, "confirmations": 23
    })).expect("receipt");
    let (ui, _shown) = wallet_screen("history", &WalletView { history: vec![tx], ..ready() });
    let copied = Rc::new(RefCell::new(String::new()));
    let sink = copied.clone();
    ui.global::<Purse>().on_copy(move |id| *sink.borrow_mut() = id.to_string());
    assert!(any_text(&ui, |label| label.contains("Waiting for unlock") && label.contains("0.5 XMR")));
    click(&ui, &one(&ui, "+ 1 XMR"));
    settle();
    assert!(shown(&ui, "Copy transaction ID"));
    press(&ui, slint::platform::Key::Return);
    assert_eq!(copied.borrow().as_str(), "aa");
}

#[test]
fn wallet_receive_reflows_and_the_warning_precedes_both_targets() {
    let (ui, _shown) = wallet_screen("receive", &ready());
    for (width, font, lang, theme, net) in [
        (1200, 14., 0, 0, "mainnet"),
        (700, 18., 1, 1, "stagenet"),
        (700, 14., 0, 2, "testnet"),
    ] {
        apply_strings(&ui, lang);
        ui.global::<Theme>().set_theme_index(theme);
        ui.global::<Theme>().set_fs_app(font);
        ui.window().set_size(slint::PhysicalSize::new(width, 900));
        let v = WalletView { network: net.to_string(), ..ready() };
        crate::wallet::apply_wallet(&ui, lang, "w", Some(&v));
        settle();
        let s = ui.global::<Strings>();
        let warning = one(&ui, &s.get_wl_warning());
        let addr = one(&ui, ADDRESS);
        let qr = one(&ui, &s.get_wl_qr());
        let copy = one(&ui, &s.get_wl_copy());
        for item in [&addr, &qr, &copy] {
            let at = item.absolute_position();
            assert!(at.y >= warning.absolute_position().y + warning.size().height - 0.5);
            assert!(item.size().width > 0. && at.x + item.size().width <= f32::from(u16::try_from(width).expect("fixture width")) + 0.5, "{net} {at:?} {:?}", item.size());
        }
        assert!(qr.size().width >= 150.);
        if width == 700 {
            assert!(qr.absolute_position().y > copy.absolute_position().y);
        }
    }
}

#[test]
fn wallet_view_only_is_independent_of_scanning_and_votes_survive_a_long_roster() {
    let (ui, _shown) = wallet_screen("balance", &ready());
    ui.set_node_member("a".into());
    let mut v = ready();
    v.balance = u64::MAX;
    v.shareholders = vec![("a".into(), molt_core::wallet::ShareStatus::WatchOnly)];
    for i in 0..50 {
        v.shareholders.push((format!("member-{i}"), molt_core::wallet::ShareStatus::Unknown));
    }
    v.scan_current = false;
    ui.global::<Purse>().set_node("http://node.onion".into());
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&v));
    settle();
    assert!(shown(&ui, "This device has no key part"));
    assert!(shown(&ui, "Catching up"));
    assert!(shown(&ui, &crate::wallet::xmr(0, v.balance)));
    ui.set_selected_view("status".into());
    settle();
    assert!(!shown(&ui, "member-49"));
    let pending = one(&ui, &ui.global::<Strings>().get_mv_pending());
    let toggle = one(&ui, "+ Technical details");
    assert!(toggle.absolute_position().y > pending.absolute_position().y);
    click(&ui, &toggle);
    settle();
    let first = one(&ui, "Height").absolute_position();
    for _ in 0..50 {
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(first.x + 5., first.y + 5.),
            delta_x: 0.,
            delta_y: -60.,
        });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }
    assert!(shown(&ui, "member-49"), "the last seat scrolls into view");
    assert!(pending.absolute_position().y < 900.);
}

fn receipt(txid: &str, xmr: u64) -> molt_core::wallet::WalletTxView {
    molt_core::wallet::WalletTxView {
        txid: txid.to_string(),
        incoming: true,
        amount: xmr * 1_000_000_000_000,
        confirmations: 23,
        pending_amount: Some(0),
        ..Default::default()
    }
}

fn received(txs: &[(&str, u64)]) -> WalletView {
    WalletView { history: txs.iter().map(|(id, n)| receipt(id, *n)).collect(), ..ready() }
}

/// History with receipt `aa` (1 XMR) alone, and what a copy hands over.
fn history_of_aa() -> (AppWindow, Shown, Rc<RefCell<Vec<String>>>) {
    let (ui, shown) = wallet_screen("history", &received(&[("aa", 1)]));
    let copied = Rc::new(RefCell::new(Vec::new()));
    let sink = copied.clone();
    ui.global::<Purse>().on_copy(move |id| sink.borrow_mut().push(id.to_string()));
    (ui, shown, copied)
}

const COPY: &str = "Copy transaction ID";

/// The rows are patched by index: a newer receipt in the selected row ends
/// the selection, and neither key nor button copies the newcomer.
#[test]
fn a_selected_receipt_lapses_when_its_row_shows_another() {
    let (ui, _shown, copied) = history_of_aa();
    click(&ui, &one(&ui, "+ 1 XMR"));
    settle();
    assert!(shown(&ui, COPY), "selected");
    crate::wallet::apply_wallet(&ui, 0, "w", Some(&received(&[("bb", 2), ("aa", 1)])));
    press(&ui, slint::platform::Key::Return);
    settle();
    press(&ui, slint::platform::Key::Space);
    assert!(copied.borrow().is_empty(), "{:?}", copied.borrow());
    assert!(!shown(&ui, COPY), "the button went with the selection");
    // back from another window the row takes the focus again, not the receipt
    for active in [false, true] {
        ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(active));
    }
    settle();
    press(&ui, slint::platform::Key::Return);
    assert!(copied.borrow().is_empty(), "{:?}", copied.borrow());
    // a new choice in the same row counts
    super::targets_settled();
    click(&ui, &one(&ui, "+ 2 XMR"));
    settle();
    assert!(shown(&ui, COPY));
    press(&ui, slint::platform::Key::Return);
    assert_eq!(*copied.borrow(), ["bb"]);
}

#[test]
fn a_selected_receipt_lapses_on_a_republic_switch() {
    let (ui, _shown, copied) = history_of_aa();
    click(&ui, &one(&ui, "+ 1 XMR"));
    settle();
    crate::wallet::apply_wallet(&ui, 0, "other", Some(&received(&[("cc", 3)])));
    settle();
    assert!(!shown(&ui, COPY));
    press(&ui, slint::platform::Key::Return);
    assert!(copied.borrow().is_empty(), "{:?}", copied.borrow());
}

/// The open menu keeps the receipt it was opened on.
#[test]
fn the_receipt_menu_copies_what_it_was_opened_on() {
    for (ws, next) in [("w", received(&[("bb", 2), ("aa", 1)])), ("other", received(&[("cc", 3)]))] {
        let (ui, _shown, copied) = history_of_aa();
        assert!(!shown(&ui, COPY), "no menu yet");
        right_click(&ui, &one(&ui, "+ 1 XMR"), 0.5);
        settle();
        assert!(shown(&ui, COPY), "the menu is open");
        crate::wallet::apply_wallet(&ui, 0, ws, Some(&next));
        settle();
        press(&ui, slint::platform::Key::DownArrow);
        press(&ui, slint::platform::Key::Return);
        settle();
        assert_eq!(*copied.borrow(), ["aa"], "{ws}");
    }
}

/// A node waiting for its acknowledgement belongs to the republic it was
/// asked in; so does the answer to one just stored.
#[test]
fn a_republic_switch_drops_the_open_node_confirmation() {
    let (ui, _shown) = wallet_screen("settings", &ready());
    let saved = Rc::new(RefCell::new(Vec::new()));
    let sink = saved.clone();
    let p = ui.global::<Purse>();
    p.on_node_confirmed(move |url| sink.borrow_mut().push(url.to_string()));
    let ask = |url: &str| {
        p.set_confirm_url(url.into());
        p.set_confirm_kind(1);
        settle();
    };
    let s = ui.global::<Strings>();
    let (title, confirm, ack) = (s.get_wl_cn_title(), s.get_wl_cn_confirm(), s.get_wl_cn_ack());
    let tick = || {
        let check = Handle::find_by_element_type_name(&ui, "AppCheck").find(|c| has_text(c, &ack)).expect("the acknowledgement");
        click(&ui, &check);
        settle();
    };
    ask("https://a.example.org:18089");
    tick();
    p.set_node_error("bad".into());
    crate::wallet::apply_wallet(&ui, 0, "other", Some(&ready()));
    settle();
    assert!(!shown(&ui, &title), "closed");
    assert_eq!((p.get_confirm_url().as_str(), p.get_node_error().as_str()), ("", ""));
    assert!(saved.borrow().is_empty());
    ask("https://b.example.org:18089");
    click(&ui, &one(&ui, &confirm));
    settle();
    assert!(saved.borrow().is_empty(), "the next one starts unticked");
    tick();
    crate::wallet::apply_wallet(&ui, 0, "other", Some(&ready()));
    click(&ui, &one(&ui, &confirm));
    assert_eq!(*saved.borrow(), ["https://b.example.org:18089"], "a refresh of the same republic keeps it");
}

#[test]
fn a_late_node_answer_stays_out_of_the_next_republic() {
    use crate::actions::wallet::node_stored;
    let (ui, _shown) = wallet_screen("settings", &ready());
    let p = ui.global::<Purse>();
    let refused = || Err(molt_core::MoltError::Settings("bad".into()));
    node_stored(&ui, "w", refused());
    assert_ne!(p.get_node_error(), "", "its own republic hears it");
    crate::wallet::apply_wallet(&ui, 0, "other", Some(&ready()));
    p.set_node_draft("http://draft.onion".into());
    node_stored(&ui, "w", refused());
    assert_eq!(p.get_node_error(), "");
    node_stored(&ui, "w", Ok(molt_core::Reply::Ack));
    assert_eq!(p.get_node_draft(), "http://draft.onion");
    node_stored(&ui, "other", Ok(molt_core::Reply::Ack));
    assert_eq!(p.get_node_draft(), "");
}

/// The first answer is out: neither failed nor scanning, on both pages.
#[test]
fn a_pending_first_answer_reads_connecting() {
    let waiting = WalletView { connected: false, connecting: true, scan_current: false, ..ready() };
    for view in ["balance", "history"] {
        for (lang, line, offline) in [
            (0, "Connecting ...", "Node not reachable"),
            (1, "Verbindung wird hergestellt ...", "Node nicht erreichbar"),
        ] {
            let (ui, _shown) = wallet_screen(view, &waiting);
            ui.global::<Purse>().set_node("http://node.onion".into());
            crate::wallet::apply_wallet(&ui, lang, "w", Some(&waiting));
            settle();
            assert!(shown(&ui, line), "{view} {lang}");
            assert!(!shown(&ui, offline) && !ui.global::<Purse>().get_node_action());
            let failed = WalletView { connecting: false, ..waiting.clone() };
            crate::wallet::apply_wallet(&ui, lang, "w", Some(&failed));
            settle();
            assert!(shown(&ui, offline) && !shown(&ui, line), "{view} {lang}");
        }
    }
}
