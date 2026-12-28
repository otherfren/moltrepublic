// SPDX-License-Identifier: GPL-3.0-or-later
//! The Diplomacy pane, headless. The engine's answers are handed in.

use molt_core::check::{CheckState, Checked};
use molt_core::diplomacy::*;
use molt_core::ext_store::{Book, MemberSecret};
use molt_core::{Command, Reply};

use super::super::diplomacy::*;
use super::*;
use crate::actions::diplomacy as pane;
use crate::diplomacy::{Facts, Views};
use crate::Diplomacy;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
}

fn bundle(lang: i32, workspace: &str, diplomacy: Facts) -> SurfacesBundle {
    let mut b = SurfacesBundle { lang, workspace: workspace.to_string(), member: "alice".to_string(), diplomacy, ..Default::default() };
    b.org_stats.diplomacy_mode = b.diplomacy.mode;
    b.org_stats.threshold = 2;
    let seat = |name: &str, state| crate::surfaces::MemberRowData { name: name.into(), state, ..Default::default() };
    b.members = vec![seat("alice", 0), seat("bob", 2)];
    b.surfaces = vec![SurfaceData { key: "diplomacy".to_string(), gated: true, ..Default::default() }];
    b
}

fn known() -> Facts {
    facts(
        vec![contact(PEER, "Harbour", ContactState::Active), contact(OTHER, "Mill", ContactState::WaitingPartner)],
        vec![draft("d1", "Lighthouse")],
        vec![contact_op(PEER, 1, 2, "Harbour"), contact_op(OTHER, 1, 4, "Mill"), profile()],
    )
}

fn profile() -> serde_json::Value {
    value(DiplomacyOp::Profile(Profile { rev: 1, name: "Our port".into(), desc: "we load".into(), logo: false }))
}

/// The window on Diplomacy › `view` in a fresh republic.
pub(super) fn screen_with(view: &str, lang: i32, f: Facts) -> (AppWindow, Shown) {
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
    apply_strings(&ui, lang);
    ui.set_screen(AppScreen::Main);
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "diplomacy".into(),
        gated: true,
        ..SurfaceTab::default()
    }])));
    pane::with(|st| *st = Default::default());
    pane::wire_local(&ui);
    let weak = ui.as_weak();
    ui.on_select_view(move |surface, view| {
        let ui = weak.upgrade().expect("window");
        ui.set_selected_surface(surface);
        ui.set_selected_view(view);
    });
    let weak = ui.as_weak();
    ui.on_select_channel(move |c| weak.upgrade().expect("window").set_selected_channel(c));
    ui.set_selected_surface("diplomacy".into());
    ui.set_selected_view(view.into());
    // each test its own state, whichever thread it gets
    pane::apply(&ui, &bundle(lang, "other", Facts::default()));
    pane::apply(&ui, &bundle(lang, "w", f));
    let shown = show_headless(&ui);
    settle();
    (ui, shown)
}

fn screen(view: &str, lang: i32) -> (AppWindow, Shown) {
    screen_with(view, lang, known())
}

fn land(ui: &AppWindow, v: Views) {
    pane::land(ui, &pane::ask(ui), v);
    settle();
}

/// Fifty messages from `from` on, as page `at` of three.
fn mail(from: u32, at: usize) -> Views {
    Views { list: Some(page((from..from + 50).map(|n| inbound(n, &format!("text {n}"))).collect(), at, 3)), ..Views::default() }
}

fn with_item(v: Views, m: MessageView) -> Views {
    Views { item: Some(Ok(m)), ..v }
}

#[test]
fn the_selection_and_the_scroll_survive_a_live_update() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    land(&ui, mail(50, 1));
    g.invoke_select(hex(60).into());
    land(&ui, with_item(mail(50, 1), inbound(60, "text 60")));
    g.set_list_y(-200.0);
    g.set_detail_y(-3.0);
    settle();
    // two new messages push the rows down
    land(&ui, with_item(mail(48, 1), inbound(60, "text 60")));
    pane::apply(&ui, &bundle(0, "w", known()));
    settle();
    assert_eq!(g.get_selected().as_str(), hex(60));
    assert!(g.get_present());
    assert_eq!((g.get_page(), g.get_list_y(), g.get_detail_y()), (2, -200.0, -3.0));
}

#[test]
fn back_returns_to_message_and_page() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    land(&ui, mail(0, 0));
    g.invoke_turn(1);
    land(&ui, mail(50, 1));
    g.invoke_select(hex(60).into());
    land(&ui, with_item(mail(50, 1), inbound(60, "text 60")));
    g.set_list_y(-200.0);
    settle();
    let there = |g: &Diplomacy| (g.get_page(), g.get_list_y(), g.get_selected().to_string());
    let left = (2, -200.0, hex(60));

    // the vote's chat
    g.invoke_discuss_card(5);
    settle();
    assert_eq!((ui.get_selected_surface().as_str(), ui.get_selected_channel().as_str()), ("chat", "patch:5"));
    pane::apply(&ui, &bundle(0, "w", known()));
    g.invoke_back();
    settle();
    assert_eq!((ui.get_selected_surface().as_str(), ui.get_selected_view().as_str()), ("diplomacy", "inbox"));
    assert_eq!(there(&g), left);

    // the history, and the other folder
    g.invoke_open_history("".into(), hex(60).into());
    assert!(g.get_history());
    assert_eq!(g.get_history_title().as_str(), "History with Harbour");
    land(&ui, with_item(mail(20, 0), inbound(60, "text 60")));
    g.invoke_close_history();
    settle();
    assert_eq!(there(&g), left);
    ui.invoke_select_view("diplomacy".into(), "outbox".into());
    pane::apply(&ui, &bundle(0, "w", known()));
    settle();
    assert_eq!((g.get_rows().row_count(), g.get_selected().as_str()), (0, ""));
    ui.invoke_select_view("diplomacy".into(), "inbox".into());
    settle();
    assert_eq!(there(&g), left);
}

/// The history opens with the message in view.
#[test]
fn a_history_opens_at_its_message() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    land(&ui, mail(0, 0));
    g.invoke_select(hex(3).into());
    land(&ui, with_item(mail(0, 0), inbound(3, "text 3")));
    g.invoke_open_history("".into(), hex(140).into());
    assert_eq!(pane::with(|st| st.spot().and_then(|s| s.query.around.clone())), Some(hex(140)));
    land(&ui, with_item(mail(100, 2), inbound(140, "text 140")));
    assert_eq!((g.get_page(), g.get_selected().as_str()), (3, hex(140).as_str()));
    let (top, room) = (-g.get_list_y(), g.get_list_room());
    let h = g.get_row_h();
    let row = 40.0 * h;
    assert!(room > 0.0 && top <= row && row + h <= top + room, "row at {row}, on screen {top} to {}", top + room);
    assert!(top <= 50.0 * h - room + 1.0, "not past the end");
}

#[test]
fn a_republic_switch_clears_the_pane() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    land(&ui, mail(0, 0));
    g.set_search("x".into());
    g.invoke_asked();
    g.invoke_open_form(13, "".into());
    g.set_form_text("draft".into());
    pane::apply(&ui, &bundle(0, "w3", Facts::default()));
    assert_ne!(g.get_write_why().as_str(), "");
    assert_eq!((g.get_rows().row_count(), g.get_contacts().row_count()), (0, 0));
    assert_eq!((g.get_search().as_str(), g.get_form(), g.get_form_text().as_str()), ("", 0, ""));
}

#[test]
fn a_refusal_keeps_what_was_typed() {
    let (ui, _shown) = screen("contacts", 0);
    let g = ui.global::<Diplomacy>();
    g.invoke_open_form(2, "d1".into());
    assert_eq!(g.get_form_name().as_str(), "", "its own name is no suggestion");
    assert_eq!(g.get_form_claims().as_str(), "Calls itself Lighthouse");
    g.set_form_name("Tower".into());
    g.set_form_print("123".into());
    match pane::form_command(&ui) {
        Ok(Command::DiplomacyContactPropose { draft, fingerprint, name, relays, rev }) => {
            assert_eq!(rev, Some(0));
            assert_eq!((draft.as_str(), fingerprint.as_str(), name.as_deref()), ("d1", "123", Some("Tower")));
            assert_eq!(relays, ["wss://relay.example"]);
        }
        other => panic!("{other:?}"),
    }
    let s = pane::confirm(&ui).expect("ready");
    pane::answered(&ui, &s, Some(Err(molt_core::MoltError::Diplomacy(DiplomacyRefusal::Fingerprint))));
    assert_eq!((g.get_form(), g.get_form_print().as_str()), (2, "123"));
    let s = pane::confirm(&ui).expect("ready");
    pane::answered(&ui, &s, Some(Ok(Reply::Ack)));
    assert_eq!((g.get_form(), g.get_form_print().as_str()), (0, ""));
}

#[test]
fn a_reply_goes_to_its_sender_and_names_the_message() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    g.invoke_select(hex(3).into());
    land(&ui, with_item(mail(0, 0), inbound(3, "may we?")));
    assert_eq!(g.get_reply_why().as_str(), "");
    g.invoke_open_form(13, hex(3).into());
    assert_eq!(g.get_form_claims().as_str(), "Partner wrote: may we?");
    g.set_form_text("yes".into());
    match pane::form_command(&ui) {
        Ok(Command::DiplomacyMessage { peer, text, json: None, reply_to, .. }) => {
            assert_eq!((peer.as_str(), text.map(|t| t.0).as_deref(), reply_to), (PEER, Some("yes"), Some(hex(3))));
        }
        other => panic!("{other:?}"),
    }
    g.invoke_close_form();
    // a new one names nothing, and only partners that take one are offered
    assert_eq!(g.get_write_why().as_str(), "");
    g.invoke_open_form(13, "".into());
    assert_eq!(g.get_form_names().iter().map(|n| n.to_string()).collect::<Vec<_>>(), ["Harbour"]);
    g.set_form_text("hello".into());
    assert!(matches!(pane::form_command(&ui), Ok(Command::DiplomacyMessage { reply_to: None, .. })));
}

#[test]
fn a_limit_is_a_number_in_range() {
    let (ui, _shown) = screen("contacts", 0);
    let g = ui.global::<Diplomacy>();
    g.invoke_open_form(4, PEER.into());
    for (typed, want) in [("2000", Some(2_000_000)), ("1", None), ("50001", None), ("x", None), ("", None), ("9999999", None)] {
        g.set_form_number(typed.into());
        let got = pane::form_command(&ui).ok().map(|c| match c {
            Command::DiplomacyLimit { peer, bytes } if peer == PEER => bytes,
            other => panic!("{other:?}"),
        });
        assert_eq!(got, want, "{typed:?}");
    }
}

#[test]
fn a_link_leaves_the_model_with_its_dialog() {
    let (ui, _shown) = screen("contacts", 0);
    let g = ui.global::<Diplomacy>();
    pane::issue(&ui, "w", &MemberSecret("invented".into()), &fingerprint(&hex(1)));
    settle();
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
    settle();
    assert_eq!(g.get_link().as_str(), "invented", "Esc does not lose it");
    g.invoke_close_link();
    assert_eq!(g.get_link().as_str(), "");
}

#[test]
fn an_imported_link_opens_its_draft() {
    let (ui, _shown) = screen("contacts", 0);
    let g = ui.global::<Diplomacy>();
    g.invoke_open_form(1, "".into());
    g.set_form_text("invented".into());
    let s = pane::confirm(&ui).expect("ready");
    pane::answered(&ui, &s, Some(Ok(Reply::DiplomacyDraft(Box::new(draft("d1", "Lighthouse"))))));
    assert_eq!((g.get_form(), g.get_form_text().as_str(), g.get_chosen().as_str()), (0, "", "d1"));
    assert!(g.get_chosen_present());
}

#[test]
fn the_ui_snapshot_counts_partners_and_messages() {
    let (ui, _shown) = screen("inbox", 0);
    let counts = |ui: &AppWindow| {
        let s = crate::mirror::build_ui_snapshot(ui);
        (s.diplomacy_contacts, s.diplomacy_messages)
    };
    assert_eq!(counts(&ui), (3, 0));
    land(&ui, mail(0, 0));
    assert_eq!(counts(&ui), (3, 50));
}

#[cfg(feature = "live-preview")]
mod on_screen {
    use super::*;
    use i_slint_backend_testing::{AccessibleRole as Role, ElementHandle as Handle, ElementQuery};

    fn any(ui: &AppWindow, pred: impl Fn(&str) -> bool + 'static) -> bool {
        ElementQuery::from_root(ui)
            .match_descendants()
            .match_predicate(move |d| d.accessible_label().is_some_and(|l| pred(l.as_str())))
            .find_first()
            .is_some()
    }

    fn shown(ui: &AppWindow, label: &str) -> bool {
        Handle::find_by_accessible_label(ui, label).next().is_some()
    }

    /// A row by its name, a button (which has no role) by its label.
    fn press(ui: &AppWindow, row: bool, label: &str) {
        let e = Handle::find_by_accessible_label(ui, label)
            .filter(|e| !row || e.accessible_role() == Some(Role::ListItem))
            .last()
            .unwrap_or_else(|| panic!("{label:?} on screen"));
        super::super::targets_settled();
        super::super::click(ui, &e);
        settle();
    }

    /// The bundle with these open votes, dressed as the mirror does.
    fn voting(lang: i32, f: Facts, votes: Vec<molt_core::ProposalView>) -> SurfacesBundle {
        let snap: molt_core::SurfaceSnapshot = serde_json::from_value(serde_json::json!({
            "surface": "diplomacy", "gated": true, "applied": [], "pending": votes,
        }))
        .expect("snapshot");
        let mut tab = surface_data(lang, Surface::Diplomacy, &snap, "alice", None, &HashMap::new(), &HashMap::new());
        crate::diplomacy::dress_tab(lang, &mut tab, &snap, &f);
        SurfacesBundle { surfaces: vec![tab], ..bundle(lang, "w", f) }
    }

    #[test]
    fn a_click_selects_a_message_and_its_text_stays_plain() {
        let (ui, _shown) = screen("inbox", 0);
        let text = "[pay](https://example.invalid) **now**";
        let m = inbound(1, text);
        land(&ui, Views { list: Some(page(vec![m.clone()], 0, 1)), unread: Some([hex(1)].into()), ..Views::default() });
        assert!(shown(&ui, "1 unread") && shown(&ui, "Unread"));
        let row = ElementQuery::from_root(&ui)
            .match_descendants()
            .match_accessible_role(Role::ListItem)
            .find_first()
            .expect("row");
        super::super::click(&ui, &row);
        let g = ui.global::<Diplomacy>();
        assert_eq!(g.get_selected().as_str(), hex(1));
        land(&ui, Views { list: Some(page(vec![m.clone()], 0, 1)), item: Some(Ok(m)), unread: Some(Default::default()), ..Views::default() });
        assert_eq!(Handle::find_by_accessible_label(&ui, text).count(), 2, "list and details, as written");
        assert_eq!(Handle::find_by_accessible_label(&ui, "External content").count(), 2, "row and details");
        assert_eq!(g.get_unread().as_str(), "");
    }

    /// D12: every approver sees the number, and what to do with it.
    #[test]
    fn a_contact_vote_shows_the_fingerprint_and_takes_the_vote() {
        for (lang, hint, approve) in [
            (0, "Compare with the number the partner sees under Our DAO", "Approve"),
            (1, "Mit der Nummer vergleichen, die der Partner unter Unsere DAO sieht", "Zustimmen"),
        ] {
            let (ui, _shown) = screen("proposals", lang);
            let b = voting(lang, known(), vec![vote(5, contact_op("cccccccccccccccc", 1, 3, "Tower"))]);
            crate::mirror::apply_surfaces(&ui, &b);
            ui.set_selected_surface("diplomacy".into());
            ui.set_selected_view("proposals".into());
            settle();
            assert!(shown(&ui, &fingerprint(&hex(3))), "the number");
            assert!(shown(&ui, hint), "{hint}");
            let voted = Rc::new(std::cell::Cell::new(0));
            let v = voted.clone();
            ui.on_approve(move |id| v.set(id));
            press(&ui, false, approve);
            assert_eq!(voted.get(), 5);
        }
    }

    #[test]
    fn a_message_vote_without_its_text_cannot_be_approved() {
        let (ui, _shown) = screen("proposals", 0);
        let voted = Rc::new(std::cell::Cell::new(0));
        let v = voted.clone();
        ui.on_approve(move |id| v.set(id));
        let mut f = known();
        let show = |f: &Facts| {
            crate::mirror::apply_surfaces(&ui, &voting(0, f.clone(), vec![vote(6, message_op(1, None))]));
            ui.set_selected_surface("diplomacy".into());
            ui.set_selected_view("proposals".into());
            settle();
        };
        show(&f);
        assert!(shown(&ui, "Message to Harbour") && shown(&ui, "Text not here yet"));
        press(&ui, false, "Approve");
        assert_eq!(voted.get(), 0);
        f.said.insert(6, crate::diplomacy::Said { text: "we agree".into(), ..Default::default() });
        show(&f);
        assert!(shown(&ui, "we agree"));
        press(&ui, false, "Approve");
        assert_eq!(voted.get(), 6);
        assert!(!shown(&ui, "Open"), "the card is all there is");
    }

    /// The dialog of a recovery link, once the DAO has a key.
    #[test]
    fn the_link_dialog_says_what_a_restore_costs() {
        for (lang, [lost, all]) in [0, 1].into_iter().zip(LOSS) {
            for (key, m, want) in [(false, 2, None), (true, 1, None), (true, 2, Some(all))] {
                let mut f = known();
                f.group.extend(key.then(|| (90, key_set())));
                let (ui, _shown) = screen("proposals", lang);
                let mut b = bundle(lang, "w", f);
                b.org_stats.threshold = m;
                b.members.extend((m == 1).then(|| crate::surfaces::MemberRowData { name: "carol".into(), ..Default::default() }));
                pane::apply(&ui, &b);
                ui.set_recover_link_member("bob".into());
                ui.set_recover_link_open(true);
                settle();
                let text = want.map_or_else(|| lost.to_string(), |w| format!("{lost}\n{w}"));
                assert_eq!(shown(&ui, &text), key, "{lang} {m}");
                assert_eq!(any(&ui, move |l| l.starts_with(lost)), key);
            }
        }
    }

    /// The dialog that deletes a workspace, open or not.
    #[test]
    fn the_delete_dialog_says_what_goes_with_the_folder() {
        for (lang, [lost, all]) in [0, 1].into_iter().zip(LOSS) {
            for (dao_key, detail, want) in [(false, "3-of-3", None), (true, "2-of-3", Some(lost.to_string())), (true, "3-of-3", Some(format!("{lost}\n{all}")))] {
                let (ui, _shown) = screen("proposals", lang);
                let w = molt_core::WorkspaceInfo { dao_key, detail: detail.into(), ..molt_core::WorkspaceInfo::demo_set().remove(0) };
                let language = ["en", "de"][usize::from(lang == 1)].to_string();
                let sv = molt_core::SessionView { language, workspaces: vec![w], ..Default::default() };
                let chat_ui = std::sync::Arc::new(std::sync::Mutex::new(ChatUiState::default()));
                crate::mirror::apply_session(&ui, &sv, false, &chat_ui);
                ui.set_screen(AppScreen::Open);
                settle();
                press(&ui, false, ["Delete", "Löschen"][usize::from(lang == 1)]);
                assert!(ui.get_confirm_delete_open());
                assert_eq!(any(&ui, move |l| l.starts_with(lost)), dao_key);
                if let Some(want) = want {
                    assert!(shown(&ui, &want), "{want}");
                }
            }
        }
    }

    /// A name up for a vote has its own check, on the card.
    #[test]
    fn a_proposed_name_is_released_on_its_vote() {
        for (state, open) in [(CheckState::Rejected, true), (CheckState::Ok, false)] {
            let (ui, _shown) = screen("proposals", 0);
            let mut p = vote(7, contact_op(PEER, 2, 2, "Harbour Two"));
            p.precheck = Checked { check_again: open, ..checked(state, &hex(79)) };
            let f = Facts { names: vec![p.precheck.clone()], open: vec![p.payload.clone()], ..known() };
            crate::mirror::apply_surfaces(&ui, &voting(0, f, vec![p]));
            ui.set_selected_surface("diplomacy".into());
            ui.set_selected_view("proposals".into());
            settle();
            assert!(shown(&ui, "Approve"));
            assert_eq!((shown(&ui, "Release for my agent"), shown(&ui, "Check again")), (open, open));
            let g = ui.global::<Diplomacy>();
            if open {
                press(&ui, false, "Release for my agent");
                let sent = pane::form_command(&ui);
                assert_eq!(g.get_form(), 17);
                assert!(matches!(sent, Ok(Command::CheckRelease { store: Book::Diplomacy, ref id, beside: None }) if *id == hex(79)), "{sent:?}");
            } else {
                g.invoke_open_form(17, hex(79).into());
                assert_eq!(g.get_form(), 0);
            }
        }
    }

    /// A take-back vote stands with its message, which keeps its text.
    #[test]
    fn a_take_back_vote_opens_its_message() {
        let (ui, _shown) = screen("proposals", 0);
        let mut f = known();
        f.group.push((9, message_op(1, None)));
        let cancel = value(DiplomacyOp::Cancel(CancelMessage { id: hex(1) }));
        f.open = vec![cancel.clone()];
        crate::mirror::apply_surfaces(&ui, &voting(0, f, vec![vote(7, cancel)]));
        ui.set_selected_surface("diplomacy".into());
        ui.set_selected_view("proposals".into());
        settle();
        press(&ui, false, "Open");
        let g = ui.global::<Diplomacy>();
        assert_eq!((ui.get_selected_view().as_str(), g.get_selected().as_str()), ("outbox", hex(1).as_str()));
        let m = ours(1, MessageState::Signing, "we agree");
        land(&ui, with_item(Views { list: Some(page(vec![m.clone()], 0, 1)), ..Views::default() }, m));
        assert_eq!(Handle::find_by_accessible_label(&ui, "we agree").count(), 2, "list and details");
        assert!(shown(&ui, "Take back the message to Harbour") && shown(&ui, "Approve"));
        assert!(!shown(&ui, "Propose taking back…"), "asked already");
    }

    #[test]
    fn text_with_invisible_characters_says_so() {
        use crate::diplomacy::Said;
        for (lang, warning) in [
            (0, "Contains invisible characters not shown here"),
            (1, "Enthält unsichtbare Zeichen, die hier fehlen"),
        ] {
            let (ui, _shown) = screen("proposals", lang);
            let (yes, asked) = (ours(1, MessageState::Proposed, "y\u{200b}es"), inbound(8, "may we\u{200b}?"));
            let clean = ours(1, MessageState::Proposed, "yes");
            for (said, want) in [(Said::of(&crate::i18n::Lexicon::en(), &yes, None), 1), (Said::of(&crate::i18n::Lexicon::en(), &clean, Some(&asked)), 1), (Said::of(&crate::i18n::Lexicon::en(), &yes, Some(&asked)), 2), (Said::of(&crate::i18n::Lexicon::en(), &clean, None), 0)] {
                let mut f = known();
                f.said.insert(6, said);
                crate::mirror::apply_surfaces(&ui, &voting(lang, f, vec![vote(6, message_op(1, Some(8)))]));
                ui.set_selected_surface("diplomacy".into());
                ui.set_selected_view("proposals".into());
                settle();
                assert!(shown(&ui, "yes"));
                assert_eq!(Handle::find_by_accessible_label(&ui, warning).count(), want);
            }
            // a partner's message in the inbox
            ui.invoke_select_view("diplomacy".into(), "inbox".into());
            pane::apply(&ui, &bundle(lang, "w", known()));
            settle();
            ui.global::<Diplomacy>().invoke_select(hex(3).into());
            for (text, want) in [("may we\u{200b}?", true), ("may we?", false)] {
                land(&ui, with_item(mail(0, 0), inbound(3, text)));
                assert!(shown(&ui, "may we?"));
                assert_eq!(shown(&ui, warning), want);
            }
        }
    }

    #[test]
    fn a_profile_vote_warns_of_characters_it_leaves_out() {
        let (ui, _shown) = screen("proposals", 0);
        for (desc, want) in [("we lo\u{200b}ad", true), ("we load", false)] {
            let p = value(DiplomacyOp::Profile(Profile { rev: 2, name: "Port".into(), desc: desc.into(), logo: false }));
            crate::mirror::apply_surfaces(&ui, &voting(0, known(), vec![vote(6, p)]));
            ui.set_selected_surface("diplomacy".into());
            ui.set_selected_view("proposals".into());
            settle();
            assert!(shown(&ui, "Port\nwe load"));
            assert_eq!(shown(&ui, "Contains invisible characters not shown here"), want);
        }
    }

    #[test]
    fn a_description_says_what_it_leaves_out() {
        for (lang, warning, ours) in [
            (0, "Contains invisible characters not shown here", "Our DAO"),
            (1, "Enthält unsichtbare Zeichen, die hier fehlen", "Unsere DAO"),
        ] {
            for odd in [true, false] {
                let desc = if odd { "we lo\u{200b}ad" } else { "we load" };
                let (mut c, mut d) = (contact(PEER, "Harbour", ContactState::Active), draft("d1", "Lighthouse"));
                d.external.desc = desc.into();
                c.external = Some(d.external.clone());
                let profile = Profile { rev: 1, name: "Our port".into(), desc: desc.into(), logo: false };
                let group = vec![contact_op(PEER, 1, 2, "Harbour"), value(DiplomacyOp::Profile(profile))];
                let (ui, _shown) = screen_with("contacts", lang, facts(vec![c], vec![d], group));
                for row in ["Harbour", "Lighthouse"] {
                    press(&ui, true, row);
                    assert_eq!(shown(&ui, warning), odd, "{row}");
                }
                press(&ui, false, ours);
                assert!(shown(&ui, "we load"));
                assert_eq!(shown(&ui, warning), odd, "{ours}");
            }
        }
    }

    #[test]
    fn what_is_not_final_is_named_beside_the_votes_and_the_partners() {
        for view in ["proposals", "contacts"] {
            let mut f = known();
            f.settling = vec!["Contact Harbour".into()];
            let (ui, _shown) = screen_with(view, 0, f);
            assert!(shown(&ui, "Decided - not final yet") && shown(&ui, "Contact Harbour"), "{view}");
        }
    }

    #[test]
    fn the_address_book_holds_many_partners_with_long_names() {
        let long = "W".repeat(64);
        let mut all: Vec<_> = (0..60).map(|n| contact(&format!("{n:016x}"), &format!("{long}{n}"), ContactState::Active)).collect();
        all[0].name = "First".into();
        let f = facts(all, vec![], vec![]);
        let (ui, _shown) = screen_with("contacts", 1, f.clone());
        ui.window().set_size(slint::PhysicalSize::new(1000, 900));
        settle();
        press(&ui, true, "First");
        let g = ui.global::<Diplomacy>();
        assert_eq!(g.get_chosen().as_str(), "0000000000000000");
        assert!(shown(&ui, &fingerprint(&hex(2))));
        g.set_book_y(-300.0);
        pane::apply(&ui, &bundle(1, "w", f));
        settle();
        assert_eq!((g.get_book_y(), g.get_chosen().as_str()), (-300.0, "0000000000000000"));
        g.invoke_pick("0000000000000005".into());
        settle();
        for label in ["Nachricht vorschlagen…", "Verlauf", "Größenlimit…", "Verbindung beenden…", "Link einlesen", "Unsere DAO"] {
            let e = Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}"));
            let right = e.absolute_position().x + e.size().width;
            assert!(right <= 1000.0, "{label} ends at {right}");
        }
    }

    /// The partner is told the number before it knows us, and before we know it.
    #[test]
    fn our_number_stands_under_our_dao_and_beside_the_link() {
        for (lang, tab, how, copy) in [
            (0, "Our DAO", "Tell the partner this number over another channel than the link", "Copy number"),
            (1, "Unsere DAO", "Dem Partner diese Nummer über einen anderen Kanal als den Link nennen", "Nummer kopieren"),
        ] {
            let (ui, _shown) = screen_with("contacts", lang, facts(vec![], vec![], vec![]));
            let copied = Rc::new(std::cell::RefCell::new(Vec::new()));
            let c = copied.clone();
            ui.on_copy_text(move |t| c.borrow_mut().push(t.to_string()));
            let number = fingerprint(&hex(1));
            assert!(!shown(&ui, &number));
            press(&ui, false, tab);
            assert!(shown(&ui, &number) && shown(&ui, how));
            press(&ui, false, copy);
            ui.global::<Diplomacy>().set_tab(0);
            settle();
            assert!(!shown(&ui, &number));
            pane::issue(&ui, "w", &MemberSecret("invented".into()), &fingerprint(&hex(1)));
            settle();
            assert!(shown(&ui, &number) && shown(&ui, how));
            press(&ui, false, copy);
            assert_eq!(*copied.borrow(), [number.clone(), number.clone()]);
            ui.global::<Diplomacy>().invoke_close_link();
        }
        let mut f = facts(vec![], vec![], vec![]);
        if let Some(b) = f.book.as_mut() {
            (b.key, b.own_fingerprint) = (None, None);
        }
        let (ui, _shown) = screen_with("contacts", 0, f);
        press(&ui, false, "Our DAO");
        assert!(!shown(&ui, "Copy number"), "no key, no number");
    }

    #[test]
    fn a_partner_that_lost_our_key_says_the_way_out() {
        for (lang, word, why, end) in [
            (0, "Partner does not know our new key", "End this connection, then connect anew", "End connection…"),
            (1, "Partner kennt unseren neuen Schlüssel nicht", "Diese Verbindung beenden, dann neu verbinden", "Verbindung beenden…"),
        ] {
            let (ui, _shown) = screen_with("contacts", lang, facts(vec![contact(PEER, "Harbour", ContactState::Relink)], vec![], vec![]));
            press(&ui, true, "Harbour");
            assert_eq!(Handle::find_by_accessible_label(&ui, word).count(), 2, "row and details");
            assert!(shown(&ui, why));
            assert!(ui.global::<Diplomacy>().get_dead());
            press(&ui, false, end);
            assert_eq!(ui.global::<Diplomacy>().get_form(), 5);
        }
        let (ui, _shown) = screen("contacts", 0);
        press(&ui, true, "Harbour");
        assert!(!ui.global::<Diplomacy>().get_dead());
    }

    fn standing(state: ContactState, checked: StateCheck) -> Facts {
        let c = ContactView { checked, ..contact(PEER, "Harbour", state) };
        facts(vec![c], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), profile()])
    }

    #[test]
    fn a_restored_seat_goes_from_checked_to_active_by_itself() {
        for (lang, checking, active, ends) in [
            (0, "Connection is being checked", "Active", ["End connection…", "Check connection…"]),
            (1, "Verbindung wird überprüft", "Aktiv", ["Verbindung beenden…", "Verbindung prüfen…"]),
        ] {
            {
                let (ui, _shown) = screen_with("contacts", lang, standing(ContactState::Relink, StateCheck::Running));
                press(&ui, true, "Harbour");
                assert_eq!(Handle::find_by_accessible_label(&ui, checking).count(), 2, "row and details");
                assert!(ends.iter().all(|e| !shown(&ui, e)));
                // nor by any other way to that dialog
                ui.global::<Diplomacy>().invoke_open_form(5, PEER.into());
                assert_eq!(ui.global::<Diplomacy>().get_form(), 0);
                // a message to it says the same
                ui.invoke_select_view("diplomacy".into(), "outbox".into());
                settle();
                let m = ours(1, MessageState::Signing, "a");
                ui.global::<Diplomacy>().invoke_select(hex(1).into());
                land(&ui, with_item(Views { list: Some(page(vec![m.clone()], 0, 1)), ..Views::default() }, m));
                assert_eq!(Handle::find_by_accessible_label(&ui, checking).count(), 2, "row and details");
                assert!(ends.iter().all(|e| !shown(&ui, e)));
                pane::apply(&ui, &bundle(lang, "w", standing(ContactState::Active, StateCheck::Done)));
                settle();
                assert!(!shown(&ui, checking));
                ui.invoke_select_view("diplomacy".into(), "contacts".into());
                settle();
                assert_eq!(Handle::find_by_accessible_label(&ui, active).count(), 2);
            }
        }
    }

    #[test]
    fn an_uncertain_connection_can_be_ended_but_nothing_says_to() {
        use {ContactState as C, StateCheck as K};
        for (lang, word, why, end, check, body) in [
            (0, "Connection uncertain", "This seat cannot tell whether the connection still works.", "End connection…", "Check connection…", "Final. Unsent messages are cancelled."),
            (1, "Verbindung unklar", "Dieser Sitz kann nicht sagen, ob die Verbindung noch funktioniert.", "Verbindung beenden…", "Verbindung prüfen…", "Endgültig. Nicht gesendete Nachrichten werden abgebrochen."),
        ] {
            for at in [C::Relink, C::WaitingPartner] {
                let (ui, _shown) = screen_with("contacts", lang, standing(at, K::Unknown));
                press(&ui, true, "Harbour");
                assert!(shown(&ui, word) && shown(&ui, why) && !shown(&ui, check));
                press(&ui, false, end);
                let g = ui.global::<Diplomacy>();
                assert_eq!((g.get_form(), g.get_form_body().as_str(), g.get_dead()), (5, body, false));
                // a message to it advises nothing either
                g.invoke_close_form();
                ui.invoke_select_view("diplomacy".into(), "outbox".into());
                settle();
                let m = ours(1, MessageState::Signing, "a");
                ui.global::<Diplomacy>().invoke_select(hex(1).into());
                land(&ui, with_item(Views { list: Some(page(vec![m.clone()], 0, 1)), ..Views::default() }, m));
                assert!(shown(&ui, word) && shown(&ui, why) && !shown(&ui, check) && !shown(&ui, end));
            }
        }
        for (now, stands) in [(K::Unknown, true), (K::Running, false), (K::Done, false)] {
            let (ui, _shown) = screen_with("contacts", 0, standing(C::Relink, K::Unknown));
            press(&ui, true, "Harbour");
            press(&ui, false, "End connection…");
            let want: &[&str] = if stands { &["diplomacy_contacts", "diplomacy_separate"] } else { &["diplomacy_contacts"] };
            assert_eq!(propose_end(&ui, standing(C::Relink, now)), want, "{now:?}");
        }
    }

    /// Presses the dialog's `button`. The engine answers with `fresh`; what it
    /// was asked to do comes back.
    fn proposed(ui: &AppWindow, button: &str, fresh: Facts) -> Vec<Command> {
        let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (weak, log) = (ui.as_weak(), asked.clone());
        ui.global::<Diplomacy>().on_confirm_form(move || {
            let ui = weak.upgrade().expect("window");
            let Some(s) = pane::confirm(&ui) else { return };
            let book = fresh.book.clone().expect("book");
            let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
            let res = rt.block_on(pane::run(&s, |cmd| {
                let reads = matches!(cmd, Command::DiplomacyContacts);
                log.borrow_mut().push(cmd);
                let book = Box::new(book.clone());
                async move { Ok(if reads { Reply::DiplomacyContacts(book) } else { Reply::Ack }) }
            }));
            pane::answered(&ui, &s, res);
        });
        press(ui, false, button);
        asked.take()
    }

    fn propose_end(ui: &AppWindow, fresh: Facts) -> Vec<String> {
        proposed(ui, "Propose to end it", fresh).iter().map(|c| <&'static str>::from(c).to_string()).collect()
    }

    #[test]
    fn an_outdated_dialog_proposes_no_end() {
        use {ContactState as C, StateCheck as K};
        let gone = || facts(vec![], vec![], vec![profile()]);
        for (at, button) in [(C::Relink, "Check connection…"), (C::Active, "End connection…")] {
            let open = || {
                let (ui, shown) = screen_with("contacts", 0, standing(at, K::Done));
                let errors = Rc::new(std::cell::RefCell::new(Vec::new()));
                let e = errors.clone();
                ui.on_toast_error_shown(move |t| e.borrow_mut().push(t.to_string()));
                press(&ui, true, "Harbour");
                press(&ui, false, button);
                assert_eq!(ui.global::<Diplomacy>().get_form(), 5);
                (ui, shown, errors)
            };
            let (ui, _shown, errors) = open();
            assert_eq!(propose_end(&ui, standing(at, K::Done)), ["diplomacy_contacts", "diplomacy_separate"]);
            assert!(errors.borrow().is_empty() && ui.global::<Diplomacy>().get_form() == 0);
            let other = if at == C::Relink { C::Active } else { C::Relink };
            let mut changed = vec![standing(other, K::Done), standing(C::EndedByPartner, K::Done), standing(C::Separated, K::Done), gone()];
            changed.extend((at == C::Relink).then(|| standing(at, K::Running)));
            for now in changed {
                // the engine knows it first
                let (ui, _shown, errors) = open();
                assert_eq!(propose_end(&ui, now.clone()), ["diplomacy_contacts"], "{:?}", now.book);
                let told = "Changed meanwhile - nothing proposed";
                assert_eq!(errors.borrow().as_slice(), [told]);
                let g = ui.global::<Diplomacy>();
                assert_eq!((g.get_form(), g.get_busy()), (0, false));
                // the window knows it first: the dialog is gone
                let (ui, _shown, errors) = open();
                pane::apply(&ui, &bundle(0, "w", now));
                settle();
                assert_eq!((ui.global::<Diplomacy>().get_form(), errors.borrow().as_slice()), (0, [told.to_string()].as_slice()));
                assert!(!shown(&ui, "Propose to end it"));
            }
        }
    }

    /// The state may stay while what it rests on does not.
    #[test]
    fn an_end_is_proposed_only_on_what_the_dialog_showed() {
        let with = |voted: u32, new: &[u32], checked| {
            let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
            (c.fingerprint, c.checked) = (fingerprint(&hex(voted)), checked);
            c.new_fingerprints = new.iter().map(|k| fingerprint(&hex(*k))).collect();
            facts(vec![c], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), profile()])
        };
        let was = || with(2, &[3, 4], StateCheck::Done);
        for (now, stands) in [
            (was(), true),
            (with(2, &[3, 5], StateCheck::Done), false),
            (with(2, &[3], StateCheck::Done), false),
            (with(6, &[3, 4], StateCheck::Done), false),
            (with(2, &[3, 4], StateCheck::Running), false),
        ] {
            let open = || {
                let (ui, shown) = screen_with("contacts", 0, was());
                ui.global::<Diplomacy>().invoke_open_form(5, PEER.into());
                settle();
                (ui, shown)
            };
            let (ui, _shown) = open();
            let want: &[&str] = if stands { &["diplomacy_contacts", "diplomacy_separate"] } else { &["diplomacy_contacts"] };
            assert_eq!(propose_end(&ui, now.clone()), want);
            let (ui, _shown) = open();
            pane::apply(&ui, &bundle(0, "w", now));
            settle();
            assert_eq!(ui.global::<Diplomacy>().get_form(), if stands { 5 } else { 0 });
        }
    }

    /// The relays in the dialog are the ones that go into the vote.
    #[test]
    fn a_contact_is_proposed_with_the_relays_shown() {
        let with = |relays: &[&str]| {
            let d = DraftView { common: relays.iter().map(|r| r.to_string()).collect(), ..draft("d1", "Lighthouse") };
            facts(vec![], vec![d], vec![profile()])
        };
        let (one, two) = ("wss://one.example", "wss://two.example");
        let open = || {
            let (ui, shown) = screen_with("contacts", 0, with(&[one]));
            let g = ui.global::<Diplomacy>();
            g.invoke_open_form(2, "d1".into());
            g.set_form_name("Tower".into());
            g.set_form_print(fingerprint(&hex(3)).into());
            settle();
            (ui, shown)
        };
        let (ui, _shown) = open();
        assert!(shown(&ui, one));
        let sent = proposed(&ui, PROPOSE, with(&[one]));
        assert!(matches!(sent.last(), Some(Command::DiplomacyContactPropose { relays, .. }) if *relays == [one]), "{sent:?}");
        // the engine knows it first
        let (ui, _shown) = open();
        assert!(matches!(proposed(&ui, PROPOSE, with(&[two])).as_slice(), [Command::DiplomacyContacts]));
        // the window knows it first: the dialog shows it, and starts over
        let (ui, _shown) = open();
        let g = ui.global::<Diplomacy>();
        pane::apply(&ui, &bundle(0, "w", with(&[one, two])));
        settle();
        assert_eq!((g.get_form(), g.get_form_print().as_str(), g.get_form_name().as_str()), (2, "", "Tower"));
        assert!(shown(&ui, "Changed meanwhile - check it again") && shown(&ui, one) && shown(&ui, two));
        g.set_form_print(fingerprint(&hex(3)).into());
        settle();
        let sent = proposed(&ui, PROPOSE, with(&[one, two]));
        assert!(matches!(sent.last(), Some(Command::DiplomacyContactPropose { relays, .. }) if *relays == [one, two]), "{sent:?}");
    }

    #[test]
    fn a_message_that_cannot_leave_leads_to_the_check_and_an_end_to_a_new_link() {
        let (ui, _shown) = screen_with("outbox", 0, standing(ContactState::Relink, StateCheck::Done));
        let g = ui.global::<Diplomacy>();
        let m = ours(1, MessageState::Signing, "a");
        g.invoke_select(hex(1).into());
        land(&ui, with_item(Views { list: Some(page(vec![m.clone()], 0, 1)), ..Views::default() }, m));
        assert_eq!(Handle::find_by_accessible_label(&ui, "Cannot be sent - connect anew").count(), 2);
        press(&ui, false, "Check connection…");
        assert!(shown(&ui, "Check connection - Harbour") && any(&ui, |l| l.contains("Unsent messages are cancelled")));
        assert!(matches!(pane::form_command(&ui), Ok(Command::DiplomacySeparate { peer, history: History::Keep }) if peer == PEER));
        g.invoke_close_form();
        pane::apply(&ui, &bundle(0, "w", standing(ContactState::Separated, StateCheck::Done)));
        ui.invoke_select_view("diplomacy".into(), "contacts".into());
        settle();
        let made = Rc::new(std::cell::Cell::new(0));
        let n = made.clone();
        g.on_make_link(move || n.set(n.get() + 1));
        press(&ui, true, "Harbour");
        press(&ui, false, "Connect anew with a new link");
        assert_eq!(made.get(), 1);
    }

    /// False keys can hide the true one, so the way out stands with the list.
    #[test]
    fn several_new_numbers_are_listed_with_the_way_out() {
        for (lang, many, unlisted, end) in [
            (
                0,
                "Several new numbers - the partner must read out its own, enter only a matching one",
                "Number not listed? End this connection, then connect anew.",
                "End connection…",
            ),
            (
                1,
                "Mehrere neue Nummern - der Partner muss seine vorlesen, nur eine gleiche eingeben",
                "Nummer nicht dabei? Diese Verbindung beenden, dann neu verbinden.",
                "Verbindung beenden…",
            ),
        ] {
            for n in [1, 2, 4] {
                let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
                c.new_fingerprints = (3..3 + n).map(|k| fingerprint(&hex(k))).collect();
                let all = c.new_fingerprints.clone();
                let (ui, _shown) = screen_with("contacts", lang, facts(vec![c], vec![], vec![]));
                ui.window().set_size(slint::PhysicalSize::new(1400, 1800));
                settle();
                press(&ui, true, "Harbour");
                assert!(all.iter().all(|f| shown(&ui, f)));
                assert_eq!((shown(&ui, many), shown(&ui, unlisted)), (n > 1, n > 1), "{n}");
                assert_eq!(Handle::find_by_accessible_label(&ui, end).filter(|e| e.type_name().is_some_and(|t| t == "Text")).count(), 1);
                if n > 1 {
                    let y = |l: &str| Handle::find_by_accessible_label(&ui, l).next().expect("shown").absolute_position().y;
                    assert!(y(&all[1]) < y(unlisted) && y(unlisted) < y(end), "at hand below the list");
                }
                press(&ui, false, end);
                assert_eq!(ui.global::<Diplomacy>().get_form(), 5);
            }
        }
    }

    /// Each partner is told the number it can use: the one of the key it met
    /// us by, or of the new one it has yet to compare.
    #[test]
    fn a_partner_is_told_the_number_it_asks_for() {
        use ContactState as C;
        let (now, old) = (fingerprint(&hex(1)), fingerprint(&hex(9)));
        let texts = [
            ("Read this number out to this partner, not the current one", "Partner still has to compare our new number", "Copy number"),
            ("Diesem Partner diese Nummer nennen, nicht die aktuelle", "Partner muss unsere neue Nummer noch vergleichen", "Nummer kopieren"),
        ];
        for (lang, (older, newer, copy)) in [0, 1].into_iter().zip(texts) {
            for (state, knows_old, ours, want) in [
                (C::WaitingPartner, false, true, Some((&old, older))),
                (C::WaitingPartner, true, true, Some((&old, older))),
                (C::Active, true, true, Some((&now, newer))),
                (C::VerifyAgain, true, true, Some((&now, newer))),
                (C::Active, true, false, Some((&now, newer))),
                (C::Active, false, false, None),
                (C::Relink, true, false, None),
                (C::EndedByPartner, true, true, None),
                (C::Separated, true, true, None),
            ] {
                let mut c = contact(PEER, "Harbour", state);
                (c.knows_old_key, c.our_fingerprint) = (knows_old, ours.then(|| old.clone()));
                let (ui, _shown) = screen_with("contacts", lang, facts(vec![c], vec![], vec![]));
                let copied = Rc::new(std::cell::RefCell::new(Vec::new()));
                let into = copied.clone();
                ui.on_copy_text(move |t| into.borrow_mut().push(t.to_string()));
                press(&ui, true, "Harbour");
                let seen = [(&old, older), (&now, newer)].map(|(n, hint)| (shown(&ui, n), shown(&ui, hint)));
                let is = |hint| want.is_some_and(|(_, h)| h == hint);
                assert_eq!(seen, [(is(older), is(older)), (is(newer), is(newer))], "{state:?}");
                assert_eq!(shown(&ui, copy), want.is_some());
                if let Some((number, _)) = want {
                    press(&ui, false, copy);
                    assert_eq!(copied.borrow().as_slice(), std::slice::from_ref(number));
                }
            }
            let mut d = draft("d1", "Lighthouse");
            d.our_fingerprint = Some(old.clone());
            let (ui, _shown) = screen_with("contacts", lang, facts(vec![], vec![d], vec![]));
            press(&ui, true, "Lighthouse");
            assert!(shown(&ui, &old) && shown(&ui, older) && shown(&ui, copy));
        }
    }

    #[test]
    fn the_older_number_stands_beside_ours_while_its_link_is_open() {
        let (now, old) = (fingerprint(&hex(1)), fingerprint(&hex(9)));
        for (lang, tab, label, hint) in [
            (0, "Our DAO", "Number of our key before", "Only for links made before the new key"),
            (1, "Unsere DAO", "Nummer unseres vorigen Schlüssels", "Nur für Links von vor dem neuen Schlüssel"),
        ] {
            let mut f = facts(vec![], vec![], vec![]);
            if let Some(b) = f.book.as_mut() {
                b.old_fingerprint = Some(old.clone());
            }
            let (ui, _shown) = screen_with("contacts", lang, f.clone());
            press(&ui, false, tab);
            assert!([&*now, &*old, label, hint].iter().all(|l| shown(&ui, l)));
            pane::issue(&ui, "w", &MemberSecret("invented".into()), &fingerprint(&hex(1)));
            ui.global::<Diplomacy>().set_tab(0);
            settle();
            assert!(shown(&ui, &now) && !shown(&ui, &old), "a new link is of the new key");
            ui.global::<Diplomacy>().invoke_close_link();
            if let Some(b) = f.book.as_mut() {
                b.old_fingerprint = None;
            }
            pane::apply(&ui, &bundle(lang, "w", f));
            ui.global::<Diplomacy>().set_tab(1);
            settle();
            assert!(shown(&ui, &now) && !shown(&ui, label));
        }
    }

    /// Key, profile and switch: as high as their content, side by side where
    /// there is room, one below the other where not.
    #[test]
    fn our_dao_is_as_high_as_what_it_holds() {
        let (ui, _shown) = screen_with("contacts", 0, facts(vec![], vec![], vec![]));
        ui.global::<Diplomacy>().set_tab(1);
        for (width, font, lang, theme, beside) in [(1440, 14.0, 0, 0, true), (1440, 14.0, 1, 1, true), (900, 14.0, 1, 2, false), (900, 21.0, 0, 0, false)] {
            ui.window().set_size(slint::PhysicalSize::new(width, 1600));
            crate::i18n::apply_strings(&ui, lang);
            ui.global::<crate::Theme>().set_fs_app(font);
            ui.global::<crate::Theme>().set_theme_index(theme);
            settle();
            settle();
            let one = |id: &str| Handle::find_by_element_id(&ui, id).next().unwrap_or_else(|| panic!("{id}"));
            let kind = |name: &str| Handle::find_by_element_type_name(&ui, name).next().unwrap_or_else(|| panic!("{name}"));
            let card = one("OurPane::op-card");
            let (key, profile, switch) = (kind("OurKey"), kind("OurProfile"), kind("OurSwitch"));
            let end = |e: &Handle| e.absolute_position().y + e.size().height;
            let last = [&key, &profile, &switch].iter().map(|e| end(e)).fold(0.0, f32::max);
            assert!((end(&card) - last - 14.0).abs() < 2.0, "{width} {font}: {} for {last}", end(&card));
            assert_eq!(profile.absolute_position().x > key.absolute_position().x + 200.0, beside, "{width} {font}");
            assert!(switch.absolute_position().y >= end(&profile), "{width} {font}");
            if !beside {
                assert!(profile.absolute_position().y >= end(&key));
            }
            let right = card.absolute_position().x + card.size().width;
            for e in [&key, &profile, &switch] {
                assert!(e.absolute_position().x + e.size().width <= right + 0.5, "{width} {font}");
            }
        }
        // lower than its content: it scrolls
        ui.window().set_size(slint::PhysicalSize::new(900, 420));
        settle();
        let card = Handle::find_by_element_id(&ui, "OurPane::op-card").next().expect("card");
        assert!(card.absolute_position().y + card.size().height <= 420.0);
    }

    #[test]
    fn an_empty_book_is_as_high_as_its_word() {
        let (ui, _shown) = screen_with("contacts", 0, facts(vec![], vec![], vec![]));
        let snug = Handle::find_by_element_type_name(&ui, "Snug").next().expect("card");
        let state = Handle::find_by_element_type_name(&ui, "BookState").next().expect("words");
        assert!((snug.size().height - state.size().height).abs() < 1.0 && state.size().height > 20.0);
        assert!(Handle::find_by_element_type_name(&ui, "Grip").next().is_none(), "no empty details below");
    }

    /// Selecting, typing and clicking as a member does.
    fn type_text(ui: &AppWindow, text: &str) {
        for c in text.chars() {
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: c.into() });
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: c.into() });
        }
        settle();
    }

    /// The step changes under the finger: Enter does not press what it became.
    #[test]
    fn a_changed_step_under_the_focus_takes_no_key() {
        let mut f = facts(vec![], vec![], vec![]);
        if let Some(b) = f.book.as_mut() {
            (b.key, b.own_fingerprint, b.card) = (None, None, false);
        }
        let (ui, _shown) = screen_with("inbox", 0, f);
        land(&ui, Views { list: Some(page(vec![], 0, 1)), ..Views::default() });
        let g = ui.global::<Diplomacy>();
        let taken = Rc::new(std::cell::RefCell::new(Vec::new()));
        let t = taken.clone();
        g.on_step(move |act| t.borrow_mut().push(act.to_string()));
        super::super::keyboard::tab_to(&ui, i_slint_backend_testing::AccessibleRole::Button, "Create key…");
        super::super::press(&ui, slint::platform::Key::Return);
        assert_eq!(taken.borrow().len(), 1, "the button works");
        let steps = g.get_steps();
        let row = steps.row_data(0).expect("a step");
        steps.set_row_data(0, crate::DiplomacyStep { act: "other".into(), ..row });
        super::super::press(&ui, slint::platform::Key::Return);
        settle();
        super::super::press(&ui, slint::platform::Key::Return);
        assert_eq!(taken.borrow().len(), 1, "{:?}", taken.borrow());
    }

    #[test]
    fn an_empty_dao_is_led_to_its_first_partner() {
        let mut f = facts(vec![], vec![], vec![]);
        if let Some(b) = f.book.as_mut() {
            (b.key, b.own_fingerprint, b.card) = (None, None, false);
        }
        for view in ["inbox", "contacts"] {
            let (ui, _shown) = screen_with(view, 0, f.clone());
            let g = ui.global::<Diplomacy>();
            land(&ui, Views { list: Some(page(vec![], 0, 1)), ..Views::default() });
            for want in ["DAO key: Next", "Profile for partners: Later", "Signed contact card: Later", "First active partner: Later"] {
                assert!(shown(&ui, want), "{view} {want}");
            }
            press(&ui, false, "Create key…");
            assert_eq!(g.get_form(), 8);
            g.invoke_close_form();
            // the vote is open: to its card
            let mut voted = f.clone();
            voted.open = vec![key_init(1, KeyReason::First)];
            pane::apply(&ui, &bundle(0, "w", voted));
            settle();
            press(&ui, false, "To the vote");
            assert_eq!(ui.get_selected_view().as_str(), "proposals");
        }
        // a seat is missing: to the key's progress
        let mut making = f.clone();
        making.group = vec![(1, key_init(1, KeyReason::First))];
        let (ui, _shown) = screen_with("inbox", 0, making);
        land(&ui, Views { list: Some(page(vec![], 0, 1)), ..Views::default() });
        assert!(shown(&ui, "Key being created - missing: bob"));
        press(&ui, false, "Show progress");
        assert_eq!((ui.get_selected_view().as_str(), ui.global::<Diplomacy>().get_tab()), ("contacts", 1));
        assert!(shown(&ui, "bob · offline"));
        // a link either way; the address book has the buttons of its own
        let ready = facts(vec![], vec![], vec![profile()]);
        for view in ["inbox", "contacts"] {
            let (ui, _shown) = screen_with(view, 0, ready.clone());
            land(&ui, Views { list: Some(page(vec![], 0, 1)), ..Views::default() });
            for b in ["Create link - works once", "Import link"] {
                assert_eq!(Handle::find_by_accessible_label(&ui, b).filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)).count(), 1, "{view} {b}");
            }
            press(&ui, false, "Import link");
            let g = ui.global::<Diplomacy>();
            assert_eq!(g.get_form(), 1);
            let s = pane::confirm(&ui).expect("ready");
            pane::answered(&ui, &s, Some(Ok(Reply::DiplomacyDraft(Box::new(draft("d1", "Lighthouse"))))));
            pane::apply(&ui, &bundle(0, "w", facts(vec![], vec![draft("d1", "Lighthouse")], vec![profile()])));
            settle();
            assert_eq!((ui.get_selected_view().as_str(), g.get_chosen().as_str(), g.get_chosen_present()), ("contacts", "d1", true));
            assert!(shown(&ui, "Compare the number and propose: Lighthouse"));
        }
        // met: the list is gone
        let (ui, _shown) = screen_with("contacts", 0, facts(vec![contact(PEER, "Harbour", ContactState::Active)], vec![], vec![profile()]));
        assert!(!any(&ui, |l| l.starts_with("First active partner")));
    }

    /// What was reached falls away again when the state goes back.
    #[test]
    fn an_unconfirmed_message_is_never_shown_as_delivered() {
        for (lang, done, none, late) in [
            (0, "Delivered: Done", "Delivered: Later", "Unconfirmed since "),
            (1, "Zugestellt: Erledigt", "Zugestellt: Später", "Unbestätigt seit "),
        ] {
            let (ui, _shown) = screen("outbox", lang);
            let g = ui.global::<Diplomacy>();
            let show = |m: MessageView| {
                g.invoke_select(m.id.as_str().into());
                land(&ui, with_item(Views { list: Some(page(vec![m.clone()], 0, 1)), ..Views::default() }, m));
            };
            show(ours(1, MessageState::Delivered, "a"));
            assert!(shown(&ui, done));
            let mut m = ours(1, MessageState::Sending, "a");
            m.unconfirmed_since = Some(1_700_000_000);
            show(m);
            assert!(shown(&ui, none) && !shown(&ui, done));
let word = g.get_item().state;
            assert!(word.starts_with(late), "{word}");
            assert_eq!(Handle::find_by_accessible_label(&ui, &word).count(), 2, "row and details");
            assert!(!any(&ui, |l| l == "Delivered" || l == "Zugestellt" || l.starts_with('✓') && l.contains("elivered")));
            show(ours(1, MessageState::Cancelled, "a"));
            assert!(!shown(&ui, done) && !shown(&ui, none));
        }
    }

    #[test]
    fn the_first_reason_stands_and_the_others_open() {
        let mut f = known();
        f.mode = Some(ModeValue::Paused);
        if let Some(b) = f.book.as_mut() {
            b.waits = vec![WaitView { why: WaitReason::Relay, seats: vec![], secs: None }];
        }
        for view in ["inbox", "contacts"] {
            let (ui, _shown) = screen_with(view, 0, f.clone());
            let other = "No relay connected - nothing is signed";
            assert!(shown(&ui, "Paused - no message goes out") && !shown(&ui, other));
            press(&ui, false, "More reasons: 1");
            assert!(shown(&ui, other));
            press(&ui, false, "Fewer");
            assert!(!shown(&ui, other));
        }
    }

    /// To whom, what, in answer to which.
    type Message = (String, String, Option<String>);

    /// The messages the dialog's button would send.
    fn sent(ui: &AppWindow) -> Rc<std::cell::RefCell<Vec<Message>>> {
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (weak, to) = (ui.as_weak(), log.clone());
        ui.global::<Diplomacy>().on_confirm_form(move || {
            let ui = weak.upgrade().expect("window");
            let Some(s) = pane::confirm(&ui) else { return };
            match &s.cmd {
                Command::DiplomacyMessage { peer, text, reply_to, .. } => {
                    to.borrow_mut().push((peer.clone(), text.as_ref().map(|t| t.0.clone()).unwrap_or_default(), reply_to.clone()));
                }
                other => panic!("{other:?}"),
            }
            pane::answered(&ui, &s, Some(Ok(Reply::Ack)));
        });
        log
    }

    const PROPOSE: &str = "Propose to the DAO";
    const WRITE: &str = "Propose message…";

    fn escape(ui: &AppWindow) {
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        settle();
    }

    /// Two partners of one name.
    fn twins() -> Facts {
        let talk = |peer: &str, n: u32, text: &str| {
            let m = MessageView { peer: peer.into(), at: 1_700_000_000 + u64::from(n), ..inbound(n, text) };
            ContactView { talk: Some(TalkView { last: Some(m), unread: 0 }), ..contact(peer, "Harbour", ContactState::Active) }
        };
        let group = vec![contact_op(PEER, 1, 2, "Harbour"), contact_op(OTHER, 1, 4, "Harbour"), profile()];
        facts(vec![talk(PEER, 1, "from a"), talk(OTHER, 2, "from b")], vec![], group)
    }

    const A: &str = "Harbour #aaaaaaaa";
    const B: &str = "Harbour #bbbbbbbb";

    fn listed(rows: Vec<MessageView>, at: usize, pages: usize, total: usize) -> Views {
        Views { list: Some(MessagesView { total, ..page(rows, at, pages) }), ..Views::default() }
    }

    #[test]
    fn a_draft_goes_to_its_partner_only() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        let log = sent(&ui);
        assert_eq!(g.get_talks().iter().map(|t| t.name.to_string()).collect::<Vec<_>>(), [B, A], "the last one spoken in first");
        press(&ui, true, A);
        press(&ui, false, WRITE);
        type_text(&ui, "for a");
        escape(&ui);
        assert!(shown(&ui, "Draft"));
        press(&ui, true, B);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "", "nothing of the other partner's");
        assert!(shown(&ui, B) && g.get_form_fixed());
        type_text(&ui, "for b");
        press(&ui, false, PROPOSE);
        assert_eq!(log.take(), [(OTHER.to_string(), "for b".to_string(), None)]);
        // a reply is a draft of its own
        let m = MessageView { peer: OTHER.into(), ..inbound(2, "from b") };
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "", "sent, so it is gone");
        type_text(&ui, "more");
        escape(&ui);
        g.invoke_select(hex(2).into());
        land(&ui, with_item(listed(vec![m.clone()], 0, 1, 1), m));
        press(&ui, false, "Propose reply…");
        assert_eq!(g.get_form_text().as_str(), "");
        type_text(&ui, "yes");
        // another republic opens under the dialog
        pane::apply(&ui, &bundle(0, "w2", twins()));
        settle();
        assert_eq!((g.get_form(), g.get_talk().as_str()), (0, ""));
        press(&ui, true, B);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "");
        escape(&ui);
        pane::apply(&ui, &bundle(0, "w", twins()));
        settle();
        assert_eq!(g.get_talk().as_str(), OTHER, "as it was left");
        press(&ui, false, "Propose reply…");
        assert_eq!(g.get_form_text().as_str(), "yes");
        press(&ui, false, PROPOSE);
        press(&ui, true, A);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "for a");
        press(&ui, false, PROPOSE);
        assert_eq!(log.take(), [(OTHER.to_string(), "yes".to_string(), Some(hex(2))), (PEER.to_string(), "for a".to_string(), None)]);
        press(&ui, true, B);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "more");
    }

    /// From a list of all partners nobody is chosen for the member.
    #[test]
    fn a_message_to_one_of_several_partners_needs_a_choice() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let log = sent(&ui);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_names().iter().map(|n| n.to_string()).collect::<Vec<_>>(), ["Choose a partner", A, B]);
        type_text(&ui, "hello");
        press(&ui, false, PROPOSE);
        assert!(log.borrow().is_empty() && g.get_form() == 13);
        assert!(pane::form_command(&ui).is_err());
        to(&ui, 2);
        press(&ui, false, PROPOSE);
        assert_eq!(log.take(), [(OTHER.to_string(), "hello".to_string(), None)]);
    }

    /// The partner chosen is lost while the dialog is open: the text stays,
    /// nothing goes out, and another one can be chosen.
    #[test]
    fn a_message_waits_for_a_partner_that_can_be_written_to() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let log = sent(&ui);
        press(&ui, false, WRITE);
        to(&ui, 2);
        type_text(&ui, "hello");
        let lost = facts(
            vec![contact(PEER, "Harbour", ContactState::Active), contact(OTHER, "Harbour", ContactState::Relink)],
            vec![],
            vec![contact_op(PEER, 1, 2, "Harbour"), contact_op(OTHER, 1, 4, "Harbour"), profile()],
        );
        pane::apply(&ui, &bundle(0, "w", lost));
        settle();
        press(&ui, false, PROPOSE);
        assert!(log.borrow().is_empty());
        assert_eq!((g.get_form(), g.get_form_text().as_str()), (13, "hello"));
        to(&ui, 1);
        type_text(&ui, "you");
        press(&ui, false, PROPOSE);
        assert_eq!(log.borrow().len(), 1);
        assert_eq!(log.borrow()[0].0, PEER);
    }

    /// The recipient's list, as its entry `i` is chosen.
    fn to(ui: &AppWindow, i: i32) {
        let g = ui.global::<Diplomacy>();
        g.set_form_pick(i);
        g.invoke_recipient_picked();
        settle();
    }

    /// A text belongs to the partner chosen while it was written.
    #[test]
    fn a_draft_changes_with_its_recipient() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let text = || g.get_form_text().to_string();
        press(&ui, false, WRITE);
        to(&ui, 2);
        type_text(&ui, "for b");
        g.set_form_json("{}".into());
        to(&ui, 1);
        assert_eq!((text(), g.get_form_json().as_str()), (String::new(), ""));
        type_text(&ui, "for a");
        to(&ui, 2);
        assert_eq!((text(), g.get_form_json().as_str()), ("for b".to_string(), "{}"));
        to(&ui, 0);
        assert_eq!(text(), "");
        to(&ui, 2);
        escape(&ui);
        // opened anew it is nobody's
        press(&ui, false, WRITE);
        assert_eq!((g.get_form_pick(), text()), (0, String::new()));
        let log = sent(&ui);
        to(&ui, 1);
        press(&ui, false, PROPOSE);
        assert_eq!(log.take(), [(PEER.to_string(), "for a".to_string(), None)]);
        press(&ui, false, WRITE);
        to(&ui, 2);
        assert_eq!(text(), "for b");
    }

    /// Undo in the message of one partner never brings back another's.
    #[test]
    fn undo_stays_in_the_draft_of_its_recipient() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let text = || g.get_form_text().to_string();
        let undo = || super::super::chord(&ui, false, "z");
        press(&ui, false, WRITE);
        to(&ui, 1);
        type_text(&ui, "for a");
        undo();
        assert_eq!(text(), "");
        type_text(&ui, "x");
        super::super::press(&ui, slint::platform::Key::Backspace);
        to(&ui, 2);
        undo();
        assert_eq!(text(), "", "nor where both are empty");
        to(&ui, 1);
        type_text(&ui, "for a");
        to(&ui, 2);
        undo();
        settle();
        undo();
        assert_eq!(text(), "");
        type_text(&ui, "for b");
        undo();
        undo();
        assert_eq!(text(), "");
        to(&ui, 1);
        assert_eq!(text(), "for a");
        undo();
        assert_eq!(text(), "for a");
    }

    #[test]
    fn a_mouse_press_opens_only_the_message_it_went_down_on() {
        let (ui, _shown) = screen("inbox", 0);
        let g = ui.global::<Diplomacy>();
        land(&ui, mail(0, 0));
        let row = || Handle::find_by_element_type_name(&ui, "Pick").next().expect("a row");
        let at = super::super::button(&ui, &row(), true);
        land(&ui, mail(100, 0));
        super::super::button_at(&ui, at, false);
        settle();
        assert_eq!(g.get_selected().as_str(), "");
        super::super::targets_settled();
        super::super::click(&ui, &row());
        assert_eq!(g.get_selected().as_str(), hex(100));
    }

    /// Written before anybody was chosen it goes along with the first choice.
    #[test]
    fn a_draft_for_nobody_yet_goes_to_the_first_choice() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let text = || g.get_form_text().to_string();
        press(&ui, false, WRITE);
        to(&ui, 1);
        type_text(&ui, "old");
        escape(&ui);
        press(&ui, false, WRITE);
        type_text(&ui, "new");
        escape(&ui);
        // the filter names the partner: that is no choice in the dialog
        g.set_partner_index(2);
        g.invoke_asked();
        press(&ui, false, WRITE);
        assert_eq!((g.get_form_fixed(), text()), (true, String::new()));
        escape(&ui);
        g.set_partner_index(0);
        g.invoke_asked();
        press(&ui, false, WRITE);
        assert_eq!((g.get_form_pick(), text()), (0, "new".to_string()), "kept, and asks for the partner");
        to(&ui, 1);
        assert_eq!(text(), "old\n\nnew", "neither is lost");
        to(&ui, 2);
        assert_eq!(text(), "", "it went along once");
        escape(&ui);
        press(&ui, false, WRITE);
        assert_eq!(text(), "");
    }

    /// A late answer finds only the dialog it came from.
    #[test]
    fn a_late_answer_leaves_a_newer_dialog_alone() {
        let refused = || molt_core::MoltError::Diplomacy(DiplomacyRefusal::NotActive);
        for (res, kept) in [(Some(Ok(Reply::Ack)), false), (Some(Err(refused())), true), (None, true)] {
            let (ui, _shown) = screen_with("talks", 0, twins());
            let g = ui.global::<Diplomacy>();
            press(&ui, true, A);
            press(&ui, false, WRITE);
            type_text(&ui, "for a");
            let first = pane::confirm(&ui).expect("ready");
            escape(&ui);
            press(&ui, true, B);
            press(&ui, false, WRITE);
            type_text(&ui, "for b");
            assert!(!g.get_busy(), "the new one waits for nothing");
            let second = pane::confirm(&ui).expect("ready");
            pane::answered(&ui, &first, res);
            settle();
            assert_eq!((g.get_form(), g.get_form_text().as_str(), g.get_busy()), (13, "for b", true));
            pane::answered(&ui, &second, Some(Ok(Reply::Ack)));
            settle();
            assert_eq!((g.get_form(), g.get_busy()), (0, false));
            press(&ui, true, A);
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text().as_str(), if kept { "for a" } else { "" });
        }
    }

    /// The import of a dialog put away leads nowhere.
    #[test]
    fn a_late_import_does_not_leave_the_message_being_written() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        g.invoke_open_form(1, "".into());
        g.set_form_text("a link".into());
        let import = pane::confirm(&ui).expect("ready");
        escape(&ui);
        press(&ui, true, A);
        press(&ui, false, WRITE);
        type_text(&ui, "for a");
        pane::answered(&ui, &import, Some(Ok(Reply::DiplomacyDraft(Box::new(draft("d1", "Lighthouse"))))));
        settle();
        assert_eq!((g.get_form(), g.get_form_text().as_str(), ui.get_selected_view().as_str()), (13, "for a", "talks"));
    }

    /// An older version of what was sent is no draft either; what was typed
    /// after that is one.
    #[test]
    fn a_sent_draft_takes_its_older_version_along() {
        for later in [false, true] {
            let (ui, _shown) = screen_with("talks", 0, twins());
            let g = ui.global::<Diplomacy>();
            press(&ui, true, A);
            press(&ui, false, WRITE);
            type_text(&ui, "one");
            escape(&ui);
            press(&ui, false, WRITE);
            g.set_form_text("two".into());
            let s = pane::confirm(&ui).expect("ready");
            if later {
                g.set_form_text("three".into());
            }
            pane::answered(&ui, &s, Some(Ok(Reply::Ack)));
            settle();
            assert_eq!(g.get_form(), if later { 13 } else { 0 });
            if later {
                assert_eq!(g.get_form_text().as_str(), "three");
                escape(&ui);
            }
            assert_eq!(shown(&ui, "Draft"), later);
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text().as_str(), if later { "three" } else { "" });
        }
    }

    /// Opened again while it was under way: once accepted it is no draft.
    #[test]
    fn a_sent_draft_does_not_come_back_from_a_dialog_opened_since() {
        for edited in [false, true] {
            let (ui, _shown) = screen_with("talks", 0, twins());
            let g = ui.global::<Diplomacy>();
            press(&ui, true, A);
            press(&ui, false, WRITE);
            type_text(&ui, "once");
            let s = pane::confirm(&ui).expect("ready");
            escape(&ui);
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text().as_str(), "once");
            pane::answered(&ui, &s, Some(Ok(Reply::Ack)));
            settle();
            assert_eq!(g.get_form(), 13);
            if edited {
                type_text(&ui, "more");
            }
            escape(&ui);
            assert_eq!(shown(&ui, "Draft"), edited);
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text().is_empty(), !edited);
        }
    }

    /// Two JSON documents are not one: the member decides.
    #[test]
    fn two_json_drafts_stay_two() {
        const APART: &str = "This partner has a JSON draft - the new one waits under \"Choose a partner\"";
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        let json = || g.get_form_json().to_string();
        press(&ui, false, WRITE);
        to(&ui, 1);
        g.set_form_json("{\"old\":1}".into());
        escape(&ui);
        press(&ui, false, WRITE);
        type_text(&ui, "words");
        g.set_form_json("{\"new\":2}".into());
        to(&ui, 1);
        assert_eq!((g.get_form_text().as_str(), json().as_str()), ("words", "{\"old\":1}"), "only one text: nothing to join");
        assert!(shown(&ui, APART));
        to(&ui, 0);
        assert_eq!((g.get_form_text().as_str(), json().as_str()), ("", "{\"new\":2}"));
        assert!(!shown(&ui, APART));
        // the one without any takes it
        to(&ui, 2);
        assert_eq!(json(), "{\"new\":2}");
        assert!(!shown(&ui, APART));
        to(&ui, 0);
        assert_eq!(json(), "");
        to(&ui, 1);
        assert_eq!(json(), "{\"old\":1}");
        // the same twice is one
        to(&ui, 0);
        g.set_form_json("{\"old\":1}".into());
        to(&ui, 1);
        assert_eq!(json(), "{\"old\":1}");
        assert!(!shown(&ui, APART));
    }

    fn session(ui: &AppWindow, workspace: &str) {
        let chat = std::sync::Arc::new(std::sync::Mutex::new(ChatUiState::default()));
        let sv = molt_core::SessionView { active_workspace: workspace.into(), ..Default::default() };
        crate::mirror::apply_session(ui, &sv, false, &chat);
        ui.set_screen(AppScreen::Main);
        ui.set_selected_surface("diplomacy".into());
        ui.set_selected_view("talks".into());
        settle();
    }

    #[test]
    fn review_a_switch_releases_a_diplomacy_action_without_a_dialog() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        pane::with(|st| st.dialogs.send(Vec::<String>::new()).expect("action"));
        pane::enter_workspace(&ui, "other");
        pane::enter_workspace(&ui, "w");
        assert!(!pane::with(|st| st.dialogs.busy()));
        assert!(!ui.global::<Diplomacy>().get_busy());
    }

    #[test]
    fn review_a_late_success_retires_only_the_diplomacy_draft_it_sent() {
        for replaced in [false, true] {
            let (ui, _shown) = screen_with("talks", 0, twins());
            session(&ui, "w");
            ui.global::<WikiState>().set_shown_ws("w".into());
            press(&ui, true, A);
            press(&ui, false, WRITE);
            type_text(&ui, "same");
            let out = pane::confirm(&ui).expect("ready");
            session(&ui, "other");
            session(&ui, "w");
            ui.global::<WikiState>().set_ws_opening("2".into());
            pane::apply(&ui, &bundle(0, "w", twins()));
            settle();
            let g = ui.global::<Diplomacy>();
            if replaced {
                press(&ui, false, WRITE);
                g.set_form_text("".into());
                escape(&ui);
                press(&ui, false, WRITE);
                type_text(&ui, "same");
                escape(&ui);
            }
            ui.invoke_clear_toast();
            pane::answered(&ui, &out, Some(Ok(Reply::Ack)));
            assert!(ui.get_toast_text().is_empty());
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text(), if replaced { "same" } else { "" });
        }
    }

    /// The session changes first, the surfaces are read after it.
    #[test]
    fn between_session_and_surfaces_nothing_of_the_old_republic_shows() {
        let (ui, _shown) = screen_with("talks", 0, keyed(twins(), 1));
        let g = ui.global::<Diplomacy>();
        let link = |w: &str, l: &str, n: u32| pane::issue(&ui, w, &MemberSecret(l.into()), &fingerprint(&hex(n)));
        session(&ui, "w");
        ui.global::<WikiState>().set_shown_ws("w".into());
        assert_eq!(g.get_talks().row_count(), 2);
        press(&ui, true, A);
        press(&ui, false, WRITE);
        type_text(&ui, "for a");
        let out = pane::confirm(&ui).expect("ready");
        let late = pane::ask(&ui);
        link("w", "link one", 1);
        session(&ui, "w2");
        assert_eq!((g.get_form(), g.get_link().as_str(), g.get_talks().row_count(), g.get_talk().as_str()), (0, "", 0, ""));
        // all of it still on its way
        link("w", "link two", 1);
        ui.invoke_clear_toast();
        pane::land(&ui, &late, talk_page(50..90, 1, 2, 90));
        pane::answered(&ui, &out, Some(Ok(Reply::Ack)));
        pane::apply(&ui, &bundle(0, "w", keyed(twins(), 1)));
        settle();
        assert_eq!((g.get_link().as_str(), g.get_talks().row_count(), g.get_rows().row_count(), ui.get_toast_text().as_str()), ("", 0, 0, ""));
        pane::apply(&ui, &bundle(0, "w2", keyed(twins(), 3)));
        settle();
        assert!(g.get_link() == "" && g.get_talks().row_count() == 2);
        // none is open
        session(&ui, "");
        assert_eq!((g.get_link().as_str(), g.get_talks().row_count()), ("", 0));
        session(&ui, "w");
        pane::apply(&ui, &bundle(0, "w", keyed(twins(), 1)));
        settle();
        for l in ["link one", "link two"] {
            assert_eq!(g.get_link().as_str(), l);
            g.invoke_close_link();
        }
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "", "sent");
    }

    /// While the end was under way its reason went; it is refused.
    #[test]
    fn a_refused_end_does_not_come_back_once_its_reason_is_gone() {
        for (now, open) in [(standing(ContactState::Active, StateCheck::Done), false), (standing(ContactState::Relink, StateCheck::Done), true)] {
            let (ui, _shown) = screen_with("contacts", 0, standing(ContactState::Relink, StateCheck::Done));
            let g = ui.global::<Diplomacy>();
            g.invoke_open_form(5, PEER.into());
            let s = pane::confirm(&ui).expect("ready");
            pane::apply(&ui, &bundle(0, "w", now));
            assert_eq!(g.get_form(), 5);
            pane::answered(&ui, &s, Some(Err(molt_core::MoltError::Diplomacy(DiplomacyRefusal::StoreBehind))));
            assert_eq!((g.get_form() == 5, g.get_busy()), (open, false));
        }
    }

    /// Away and back before anything new was read.
    #[test]
    fn a_failure_is_still_said_after_leaving_and_coming_back() {
        const FAILED: &str = "Could not be read";
        let (ui, _shown) = screen("outbox", 0);
        land(&ui, listed(vec![], 0, 1, 0));
        land(&ui, Views { failed: true, ..Views::default() });
        assert!(shown(&ui, FAILED));
        for view in ["inbox", "outbox"] {
            ui.invoke_select_view("diplomacy".into(), view.into());
            settle();
        }
        assert!(shown(&ui, FAILED));
        // a push without the address book is a failed read of it
        let none = || Facts { book: None, ..known() };
        for w in ["w2", "w"] {
            pane::apply(&ui, &bundle(0, w, none()));
            settle();
            assert_eq!(ui.global::<Diplomacy>().get_write_why().as_str(), FAILED);
        }
    }

    /// Whoever comes in later: what was read later stands.
    #[test]
    fn an_older_address_book_never_replaces_a_newer_one() {
        let at = |read_at, state| Facts { read_at, ..standing(state, StateCheck::Done) };
        let word = |ui: &AppWindow| ui.global::<Diplomacy>().get_contacts().row_data(0).expect("a partner").state.to_string();
        let (ui, _shown) = screen_with("contacts", 0, at(5, ContactState::Active));
        let active = word(&ui);
        let read = |read_at, state| Views { book: at(0, state).book, unread: Some([hex(read_at)].into()), read_at: u64::from(read_at), ..Views::default() };
        land(&ui, read(4, ContactState::Separated));
        assert_eq!(word(&ui), active);
        land(&ui, Views { book_failed: true, read_at: 4, ..Views::default() });
        assert!(!shown(&ui, STALE));
        land(&ui, read(7, ContactState::Separated));
        let ended = word(&ui);
        assert_ne!(ended, active);
        // the mirror read it before
        pane::apply(&ui, &bundle(0, "w", at(6, ContactState::Active)));
        settle();
        assert_eq!(word(&ui), ended);
        land(&ui, read(3, ContactState::Active));
        assert_eq!((word(&ui), pane::with(|st| st.unread.contains(&hex(7)))), (ended, true));
        pane::apply(&ui, &bundle(0, "w", at(8, ContactState::Active)));
        settle();
        assert_eq!(word(&ui), active);
    }

    /// `f` with a key of number `n`.
    fn keyed(mut f: Facts, n: u32) -> Facts {
        f.book.as_mut().expect("book").own_fingerprint = Some(fingerprint(&hex(n)));
        f
    }

    /// The link and the number beside it are of one key of one republic.
    #[test]
    fn a_link_stands_only_beside_its_own_number() {
        const RENEWED: &str = "Our key was renewed - this number belongs to the link";
        let (ui, _shown) = screen_with("talks", 0, keyed(twins(), 1));
        let g = ui.global::<Diplomacy>();
        let (first, second, other) = (fingerprint(&hex(1)), fingerprint(&hex(2)), fingerprint(&hex(3)));
        pane::issue(&ui, "w", &MemberSecret("link one".into()), &first);
        settle();
        assert!(shown(&ui, &first) && !shown(&ui, RENEWED));
        // our key is renewed under the dialog
        pane::apply(&ui, &bundle(0, "w", keyed(twins(), 2)));
        settle();
        assert!(shown(&ui, &first) && !shown(&ui, &second) && shown(&ui, RENEWED));
        // another republic: the dialog is gone, the link is not
        pane::apply(&ui, &bundle(0, "w2", keyed(twins(), 3)));
        settle();
        assert_eq!(g.get_link().as_str(), "");
        // one that was still on its way
        pane::issue(&ui, "w", &MemberSecret("link two".into()), &second);
        settle();
        assert_eq!(g.get_link().as_str(), "");
        assert_eq!(ui.get_toast_text().as_str(), "Invitation link ready in the other DAO - open it there");
        pane::issue(&ui, "w2", &MemberSecret("link three".into()), &other);
        settle();
        assert!(g.get_link() == "link three" && shown(&ui, &other));
        pane::apply(&ui, &bundle(0, "w", keyed(twins(), 2)));
        settle();
        assert!(g.get_link() == "link one" && shown(&ui, &first) && shown(&ui, RENEWED));
        g.invoke_close_link();
        settle();
        assert!(g.get_link() == "link two" && shown(&ui, &second) && !shown(&ui, RENEWED));
        g.invoke_close_link();
        assert_eq!(g.get_link().as_str(), "");
        pane::apply(&ui, &bundle(0, "w2", keyed(twins(), 3)));
        settle();
        assert_eq!(g.get_link().as_str(), "link three");
    }

    /// Beside the messages of a partner that takes none, no other is written to.
    #[test]
    fn a_partner_that_takes_no_message_is_not_swapped_for_another() {
        let mut f = twins();
        f.book.as_mut().expect("book").contacts[0].state = ContactState::Separated;
        let (ui, _shown) = screen_with("inbox", 0, f);
        let g = ui.global::<Diplomacy>();
        g.set_partner_index(1);
        g.invoke_asked();
        assert_eq!(g.get_write_why().as_str(), "Ended by us");
        press(&ui, false, WRITE);
        g.invoke_open_form(13, "".into());
        assert_eq!(g.get_form(), 0);
        g.set_partner_index(0);
        g.invoke_asked();
        g.invoke_open_history(PEER.into(), "".into());
        settle();
        assert_eq!(g.get_write_why().as_str(), "Ended by us");
        g.invoke_open_form(13, "".into());
        assert_eq!(g.get_form(), 0);
    }

    /// Closed while it is under way: what was sent is not offered again.
    #[test]
    fn a_sent_message_leaves_no_draft_behind() {
        for switch in [false, true] {
            let (ui, _shown) = screen_with("talks", 0, twins());
            let g = ui.global::<Diplomacy>();
            press(&ui, true, A);
            press(&ui, false, WRITE);
            type_text(&ui, "once");
            let s = pane::confirm(&ui).expect("ready");
            assert!(pane::confirm(&ui).is_none(), "one at a time");
            escape(&ui);
            assert!(shown(&ui, "Draft"));
            if switch {
                pane::apply(&ui, &bundle(0, "w2", twins()));
            }
            pane::answered(&ui, &s, Some(Ok(Reply::Ack)));
            pane::apply(&ui, &bundle(0, "w", twins()));
            settle();
            assert!(!shown(&ui, "Draft"));
            press(&ui, false, WRITE);
            assert_eq!(g.get_form_text().as_str(), "");
        }
    }

    #[test]
    fn a_refused_message_keeps_its_draft() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        press(&ui, true, A);
        press(&ui, false, WRITE);
        type_text(&ui, "hello");
        let s = pane::confirm(&ui).expect("ready");
        pane::answered(&ui, &s, Some(Err(molt_core::MoltError::Diplomacy(DiplomacyRefusal::NotActive))));
        assert_eq!((g.get_form(), g.get_form_text().as_str()), (13, "hello"));
    }

    fn talk_page(range: std::ops::Range<u32>, at: usize, pages: usize, total: usize) -> Views {
        listed(range.map(|n| inbound(n, &format!("text {n}"))).collect(), at, pages, total)
    }

    #[test]
    fn a_conversation_follows_at_its_end_and_stands_still_elsewhere() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        press(&ui, true, A);
        let q = |ui: &AppWindow| { let _ = pane::ask(ui); pane::with(|st| st.spot().map(|s| s.query.clone()).expect("open")) };
        assert_eq!((q(&ui).page, q(&ui).oldest_first, q(&ui).peer.as_deref()), (usize::MAX, true, Some(PEER)));
        land(&ui, talk_page(50..90, 1, 2, 90));
        let end = |n: f32| -(n * g.get_row_h() - g.get_list_room());
        assert!((g.get_list_y() - end(40.0)).abs() < 1.0, "{} {}", g.get_list_y(), end(40.0));
        land(&ui, talk_page(50..91, 1, 2, 91));
        assert!((g.get_list_y() - end(41.0)).abs() < 1.0 && !g.get_news());
        // reading further up
        g.set_list_y(-64.0);
        settle();
        assert_eq!(q(&ui).page, 1);
        land(&ui, talk_page(50..92, 1, 2, 92));
        assert_eq!((g.get_list_y(), g.get_news()), (-64.0, true));
        // left and come back to
        press(&ui, true, B);
        land(&ui, Views { list: Some(page(vec![], 0, 1)), ..Views::default() });
        assert!(!g.get_news());
        press(&ui, true, A);
        assert_eq!((g.get_list_y(), g.get_page()), (-64.0, 2));
        press(&ui, false, "New messages");
        assert_eq!(q(&ui).page, usize::MAX);
        land(&ui, talk_page(50..92, 1, 2, 92));
        assert!((g.get_list_y() - end(42.0)).abs() < 1.0 && !g.get_news());
        // an older page
        press(&ui, false, "‹");
        assert_eq!(q(&ui).page, 0);
        land(&ui, talk_page(0..50, 0, 2, 92));
        assert_eq!((g.get_page(), g.get_news()), (1, false));
        // also from a last page that fits the window
        press(&ui, true, B);
        land(&ui, talk_page(50..52, 1, 2, 52));
        press(&ui, false, "‹");
        assert_eq!(q(&ui).page, 0);
    }

    #[test]
    fn an_original_opens_and_back_returns_to_the_place() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        press(&ui, true, A);
        let m = MessageView { reply_to: Some(hex(3)), ..ours(80, MessageState::Delivered, "yes") };
        g.invoke_select(hex(80).into());
        land(&ui, with_item(talk_page(50..90, 1, 2, 90), m));
        g.set_list_y(-320.0);
        settle();
        press(&ui, false, "Show original");
        assert!(g.get_history());
        assert_eq!(pane::with(|st| st.spot().and_then(|s| s.query.around.clone())), Some(hex(3)));
        land(&ui, with_item(talk_page(0..50, 0, 2, 90), inbound(3, "may we?")));
        assert_eq!(g.get_selected().as_str(), hex(3));
        press(&ui, false, "‹ Back to list");
        assert_eq!((g.get_history(), g.get_talk().as_str(), g.get_selected().as_str(), g.get_list_y(), g.get_page()), (false, PEER, hex(80).as_str(), -320.0, 2));
    }

    /// Two questions under way: the first answer leaves the second one its own.
    #[test]
    fn an_earlier_answer_does_not_keep_a_later_one_out() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        press(&ui, true, A);
        let first = pane::ask(&ui);
        g.invoke_select(hex(60).into());
        let second = pane::ask(&ui);
        pane::land(&ui, &first, talk_page(50..90, 1, 2, 90));
        settle();
        assert!(g.get_page() == 2 && !g.get_present());
        pane::land(&ui, &second, with_item(talk_page(50..90, 1, 2, 90), inbound(60, "text 60")));
        settle();
        assert!(g.get_present(), "it would load for ever");
        // the page is turned meanwhile: the message is still the one asked for
        g.invoke_select(hex(61).into());
        let third = pane::ask(&ui);
        g.invoke_turn(-1);
        pane::land(&ui, &third, with_item(talk_page(50..90, 1, 2, 90), inbound(61, "text 61")));
        settle();
        assert_eq!((g.get_present(), g.get_item().id.as_str()), (true, hex(61).as_str()));
        assert_eq!(pane::with(|st| st.spot().map(|s| s.query.page)), Some(0), "the turned page is still to come");
        land(&ui, talk_page(0..50, 0, 2, 90));
        assert_eq!(g.get_page(), 1);
    }

    const STALE: &str = "Not up to date - reading failed";

    #[test]
    fn a_failed_read_is_said_beside_what_is_still_shown() {
        let (ui, _shown) = screen("inbox", 0);
        let g = ui.global::<Diplomacy>();
        let asked = Rc::new(std::cell::Cell::new(0));
        let n = asked.clone();
        g.on_refresh(move || n.set(n.get() + 1));
        g.invoke_select(hex(1).into());
        let list = || listed(vec![inbound(1, "may we?")], 0, 1, 1);
        land(&ui, with_item(list(), inbound(1, "may we?")));
        assert!(!shown(&ui, STALE));
        let lost = || Some(Err(molt_core::MoltError::Engine("lost".into())));
        land(&ui, Views { item: lost(), ..list() });
        assert!(g.get_present() && shown(&ui, STALE));
        asked.set(0);
        press(&ui, false, "Try again");
        assert_eq!(asked.get(), 1);
        land(&ui, with_item(list(), inbound(1, "may we?")));
        assert!(!shown(&ui, STALE));
        // the address book by itself
        land(&ui, Views { book_failed: true, ..with_item(list(), inbound(1, "may we?")) });
        assert!(shown(&ui, STALE) && g.get_write_why() == "", "beside the button that rests on it");
        asked.set(0);
        press(&ui, false, "Try again");
        assert_eq!(asked.get(), 1);
        for (width, wide) in [(1400, true), (1000, false)] {
            ui.window().set_size(slint::PhysicalSize::new(width, 1000));
            ui.invoke_select_view("diplomacy".into(), "talks".into());
            g.invoke_open_talk(PEER.into());
            land(&ui, Views { book_failed: true, ..listed(vec![inbound(1, "may we?")], 0, 1, 1) });
            assert_eq!(Handle::find_by_accessible_label(&ui, STALE).count(), 1, "wide: {wide}");
        }
        ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
        ui.invoke_select_view("diplomacy".into(), "contacts".into());
        settle();
        land(&ui, Views { book_failed: true, ..Views::default() });
        assert!(shown(&ui, STALE) && shown(&ui, "Harbour"));
        // a push that could not read it either
        pane::apply(&ui, &bundle(0, "w", Facts { book: None, ..known() }));
        settle();
        assert!(shown(&ui, STALE) && shown(&ui, "Harbour"));
        pane::apply(&ui, &bundle(0, "w", known()));
        settle();
        assert!(!shown(&ui, STALE));
    }

    /// Without the address book nobody can say why nothing is there.
    #[test]
    fn an_unread_address_book_is_said_before_an_empty_list() {
        for view in ["inbox", "outbox"] {
            let (ui, _shown) = screen_with(view, 0, Facts { book: None, ..known() });
            let g = ui.global::<Diplomacy>();
            land(&ui, Views { book_failed: true, ..listed(vec![], 0, 1, 0) });
            assert_eq!(g.get_write_why().as_str(), "Could not be read");
            assert!(!shown(&ui, "Loading") && !shown(&ui, "No message sent yet") && !shown(&ui, "No message received yet"));
            press(&ui, false, "Try again");
            assert_eq!(g.get_write_why().as_str(), "Loading");
            land(&ui, Views { book: known().book, ..listed(vec![], 0, 1, 0) });
            assert_eq!(g.get_write_why().as_str(), "");
        }
        // with messages listed the way back is beside the button it blocks
        let (ui, _shown) = screen_with("inbox", 0, Facts { book: None, ..known() });
        land(&ui, Views { book_failed: true, ..listed(vec![inbound(1, "may we?")], 0, 1, 1) });
        press(&ui, false, "Try again");
        assert_eq!(ui.global::<Diplomacy>().get_write_why().as_str(), "Loading");
    }

    #[test]
    fn another_partner_starts_without_the_last_ones_messages() {
        let (ui, _shown) = screen_with("inbox", 0, twins());
        let g = ui.global::<Diplomacy>();
        g.invoke_select(hex(1).into());
        land(&ui, with_item(listed(vec![inbound(1, "from a")], 0, 1, 1), inbound(1, "from a")));
        assert!(g.get_present());
        g.set_partner_index(2);
        g.invoke_asked();
        settle();
        assert_eq!((g.get_selected().as_str(), g.get_present(), g.get_rows().row_count()), ("", false, 0));
        assert!(shown(&ui, "Loading") && !shown(&ui, "from a") && !shown(&ui, "Propose reply…"));
        assert_eq!(pane::ask(&ui).selected(), "", "nor is it read again");
        // the order alone keeps it
        land(&ui, listed(vec![inbound(2, "from b")], 0, 1, 1));
        g.invoke_select(hex(2).into());
        g.set_oldest_first(true);
        g.invoke_asked();
        assert_eq!((g.get_selected().as_str(), g.get_rows().row_count()), (hex(2).as_str(), 1));
    }

    /// Scrolled away while the answer was under way.
    #[test]
    fn what_arrives_does_not_pull_a_reader_down() {
        let (ui, _shown) = screen_with("talks", 0, twins());
        let g = ui.global::<Diplomacy>();
        let at_its_end = || {
            press(&ui, true, B);
            press(&ui, true, A);
            g.invoke_to_end();
            land(&ui, talk_page(50..90, 1, 2, 90));
            assert!(!g.get_news());
        };
        press(&ui, true, A);
        at_its_end();
        let a = pane::ask(&ui);
        g.set_list_y(-64.0);
        settle();
        pane::land(&ui, &a, talk_page(50..91, 1, 2, 91));
        settle();
        assert_eq!((g.get_list_y(), g.get_news(), g.get_rows().row_count()), (-64.0, true, 41));
        // the new message begins a page: the one being read stays
        at_its_end();
        let asked = Rc::new(std::cell::Cell::new(0));
        let a = pane::ask(&ui);
        let n = asked.clone();
        g.on_refresh(move || n.set(n.get() + 1));
        g.set_list_y(-64.0);
        settle();
        pane::land(&ui, &a, talk_page(100..101, 2, 3, 101));
        settle();
        assert_eq!((g.get_list_y(), g.get_news(), g.get_page(), g.get_pages(), g.get_rows().row_count()), (-64.0, true, 2, 3, 40));
        assert_eq!(asked.get(), 1, "the page being read has grown too");
        let a = pane::ask(&ui);
        assert_eq!(pane::with(|st| st.spot().map(|s| s.query.page)), Some(1));
        pane::land(&ui, &a, talk_page(50..100, 1, 3, 101));
        settle();
        assert_eq!((g.get_list_y(), g.get_news(), g.get_page(), g.get_rows().row_count()), (-64.0, true, 2, 50));
        // a history deleted meanwhile: what is left of it
        at_its_end();
        let a = pane::ask(&ui);
        g.set_list_y(-64.0);
        settle();
        pane::land(&ui, &a, talk_page(0..5, 0, 1, 5));
        settle();
        assert_eq!((g.get_page(), g.get_pages(), g.get_rows().row_count()), (1, 1, 5));
        at_its_end();
        // asked for in so many words it goes there
        g.invoke_to_end();
        let a = pane::ask(&ui);
        g.set_list_y(-32.0);
        settle();
        pane::land(&ui, &a, talk_page(50..92, 1, 2, 92));
        settle();
        assert!(!g.get_news() && g.get_list_y() < -64.0);
    }

    /// The nav marks what is shown, and leads back out of it.
    #[test]
    fn a_history_is_marked_as_a_conversation() {
        let (ui, _shown) = screen("inbox", 0);
        let g = ui.global::<Diplomacy>();
        assert_eq!(ui.get_nav_view().as_str(), "inbox");
        g.invoke_open_history(PEER.into(), "".into());
        settle();
        assert_eq!(ui.get_nav_view().as_str(), "talks");
        ui.invoke_select_view("diplomacy".into(), "proposals".into());
        assert_eq!(ui.get_nav_view().as_str(), "proposals");
        ui.invoke_select_view("diplomacy".into(), "inbox".into());
        settle();
        g.invoke_close_history();
        assert_eq!(ui.get_nav_view().as_str(), "inbox");
    }

    /// Ended and connected anew: nothing of the old connection is in the new one.
    #[test]
    fn a_renewed_connection_starts_with_nothing_of_the_old_one() {
        let talk = |m: Option<MessageView>, unread| Some(TalkView { last: m, unread });
        let old = |state| ContactView { talk: talk(Some(inbound(1, "from a")), 0), ..contact(PEER, "Harbour", state) };
        let (ui, _shown) = screen_with("talks", 0, facts(vec![old(ContactState::Active)], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), profile()]));
        let g = ui.global::<Diplomacy>();
        press(&ui, true, "Harbour");
        land(&ui, talk_page(50..90, 1, 2, 90));
        g.invoke_turn(-1);
        let m = inbound(1, "text 1");
        g.invoke_select(hex(1).into());
        land(&ui, with_item(talk_page(0..50, 0, 2, 90), m.clone()));
        press(&ui, false, WRITE);
        type_text(&ui, "draft of old");
        escape(&ui);
        press(&ui, false, "Propose reply…");
        type_text(&ui, "reply of old");
        escape(&ui);
        g.set_list_y(-96.0);
        settle();
        let late = pane::ask(&ui);
        // both DAOs decided anew
        let mut new = ContactView { talk: talk(None, 0), ..contact(OTHER, "Harbour", ContactState::Active) };
        let book = |new: &ContactView| {
            let group = vec![contact_op(PEER, 1, 2, "Harbour"), contact_op(OTHER, 1, 2, "Harbour"), profile()];
            Facts { read_at: 2, ..facts(vec![old(ContactState::Separated), new.clone()], vec![], group) }
        };
        pane::apply(&ui, &bundle(0, "w", book(&new)));
        settle();
        press(&ui, true, B);
        // the old connection's answer comes only now
        let before = facts(vec![old(ContactState::Active)], vec![], vec![]).book;
        pane::land(&ui, &late, Views { book: before, read_at: 1, ..with_item(talk_page(0..50, 0, 2, 90), m) });
        settle();
        assert_eq!((g.get_write_why().as_str(), g.get_talks().row_count()), ("", 2));
        assert_eq!((g.get_talk().as_str(), g.get_selected().as_str(), g.get_present(), g.get_rows().row_count()), (OTHER, "", false, 0));
        assert_eq!(pane::with(|st| st.spot().map(|s| (s.query.page, s.query.peer.clone()))), Some((0, Some(OTHER.to_string()))));
        let first = MessageView { peer: OTHER.into(), ..inbound(200, "from new") };
        new.talk = talk(Some(first.clone()), 1);
        pane::apply(&ui, &bundle(0, "w", book(&new)));
        g.invoke_select(hex(200).into());
        land(&ui, with_item(listed(vec![first.clone()], 0, 1, 1), first));
        let rows: Vec<_> = g.get_talks().iter().map(|t| (t.id.to_string(), t.unread.to_string(), t.draft)).collect();
        assert_eq!(rows, [(OTHER.to_string(), "1".to_string(), false), (PEER.to_string(), String::new(), true)]);
        for b in [WRITE, "Propose reply…"] {
            press(&ui, false, b);
            assert_eq!((g.get_form(), g.get_form_text().as_str()), (13, ""), "{b}");
            escape(&ui);
        }
        g.invoke_open_history(OTHER.into(), "".into());
        settle();
        assert_eq!(pane::with(|st| st.spot().and_then(|s| s.query.peer.clone())).as_deref(), Some(OTHER));
        g.invoke_close_history();
        // and the old one is as it was left, only that nothing goes there
        press(&ui, true, A);
        assert_eq!((g.get_page(), g.get_list_y(), g.get_selected().as_str()), (1, -96.0, hex(1).as_str()));
        assert_eq!(g.get_write_why().as_str(), "Ended by us");
    }

    /// The old connection and the new one are two conversations.
    #[test]
    fn a_deleted_history_and_a_new_connection_are_told_apart() {
        let mut f = twins();
        let (ui, _shown) = screen_with("talks", 0, f.clone());
        let g = ui.global::<Diplomacy>();
        press(&ui, true, A);
        let m = inbound(1, "from a");
        g.invoke_select(hex(1).into());
        land(&ui, with_item(listed(vec![m.clone()], 0, 1, 1), m));
        press(&ui, false, WRITE);
        type_text(&ui, "late");
        escape(&ui);
        let c = &mut f.book.as_mut().expect("book").contacts[0];
        (c.state, c.talk) = (ContactState::Separated, Some(TalkView { last: None, unread: 0 }));
        pane::apply(&ui, &bundle(0, "w", f.clone()));
        let gone = Err(molt_core::MoltError::Diplomacy(DiplomacyRefusal::Void(VoidReason::UnknownMessage)));
        land(&ui, Views { item: Some(gone), ..listed(vec![], 0, 1, 0) });
        assert!(shown(&ui, "No messages here") && shown(&ui, "No longer here") && !shown(&ui, "from a"));
        assert!(shown(&ui, "Ended by us"), "why nothing can be written");
        press(&ui, false, WRITE);
        assert_eq!(g.get_form(), 0);
        press(&ui, true, B);
        press(&ui, false, WRITE);
        assert_eq!(g.get_form_text().as_str(), "");
        assert!(!shown(&ui, A), "without messages and not open");
    }

    #[test]
    fn a_narrow_window_shows_list_and_conversation_in_turn() {
        for (lang, back) in [(0, "‹ Conversations"), (1, "‹ Gespräche")] {
            let (ui, _shown) = screen_with("talks", lang, twins());
            let g = ui.global::<Diplomacy>();
            ui.window().set_size(slint::PhysicalSize::new(1000, 700));
            settle();
            let row = |l: &str| Handle::find_by_accessible_label(&ui, l).any(|e| e.accessible_role() == Some(Role::ListItem));
            assert!(row(A) && row(B) && !shown(&ui, back));
            press(&ui, true, A);
            land(&ui, talk_page(0..30, 0, 1, 30));
            assert!(!row(A) && !row(B) && shown(&ui, "text 29"));
            for e in ["Show partner", "Partner zeigen", WRITE, "Nachricht vorschlagen…"].iter().filter_map(|l| Handle::find_by_accessible_label(&ui, l).last()) {
                assert!(e.absolute_position().x + e.size().width <= 1000.0);
            }
            press(&ui, false, back);
            assert!(row(A) && row(B) && g.get_talk().is_empty());
            ui.window().set_size(slint::PhysicalSize::new(1400, 1000));
            settle();
            press(&ui, true, B);
            assert!(row(A) && row(B) && !shown(&ui, back), "side by side");
        }
    }

    #[test]
    fn nothing_listed_says_why_and_leads_on() {
        let none = |synced| Views { list: Some(MessagesView { synced, total: 0, ..page(vec![], 0, 1) }), ..Views::default() };
        for (lang, [loading, failed, retry, behind, hits, reset, got, sent, write]) in [
            (0, ["Loading", "Could not be read", "Try again", "Still catching up - entries can be missing", "No matches", "Reset filters", "No message received yet", "No message sent yet", WRITE]),
            (1, ["Wird geladen", "Abruf fehlgeschlagen", "Erneut versuchen", "Wird noch abgeglichen - Einträge können fehlen", "Keine Treffer", "Filter zurücksetzen", "Noch keine Nachricht eingegangen", "Noch keine Nachricht gesendet", "Nachricht vorschlagen…"]),
        ] {
            let (ui, _shown) = screen("inbox", lang);
            let g = ui.global::<Diplomacy>();
            let asked = Rc::new(std::cell::Cell::new(0));
            let n = asked.clone();
            g.on_refresh(move || n.set(n.get() + 1));
            assert!(shown(&ui, loading));
            land(&ui, Views { failed: true, ..Views::default() });
            assert!(shown(&ui, failed) && !shown(&ui, got));
            press(&ui, false, retry);
            assert_eq!(asked.get(), 1);
            assert!(shown(&ui, loading));
            land(&ui, none(false));
            assert!(shown(&ui, behind) && !shown(&ui, got));
            land(&ui, none(true));
            assert!(shown(&ui, got));
            assert!(!any(&ui, |l| ["Choose a message", "Nachricht wählen"].contains(&l)), "nothing to choose from");
            g.set_oldest_first(true);
            g.set_search("x".into());
            g.set_partner_index(1);
            g.invoke_asked();
            pane::with(|st| st.spot_mut().expect("inbox").query.page = 2);
            land(&ui, none(true));
            assert!(shown(&ui, hits));
            press(&ui, false, reset);
            assert_eq!((g.get_search().as_str(), g.get_partner_index(), g.get_oldest_first()), ("", 0, true));
            assert_eq!(pane::with(|st| st.spot().expect("inbox").query.clone()), crate::diplomacy::Query { oldest_first: true, ..Default::default() });
            ui.invoke_select_view("diplomacy".into(), "outbox".into());
            settle();
            land(&ui, none(true));
            assert!(shown(&ui, sent));
            press(&ui, false, write);
            assert_eq!(g.get_form(), 13);
        }
    }

    #[test]
    fn what_cannot_be_done_says_why_beside_it() {
        let mut paused = known();
        paused.mode = Some(ModeValue::Paused);
        let alone = facts(vec![contact(PEER, "Harbour", ContactState::Separated)], vec![], vec![profile()]);
        for (f, why) in [(paused, "Paused - no message goes out"), (alone, "No active partner")] {
            let (ui, _shown) = screen_with("outbox", 0, f);
            let g = ui.global::<Diplomacy>();
            land(&ui, Views { list: Some(MessagesView { total: 0, ..page(vec![], 0, 1) }), ..Views::default() });
            assert_eq!(g.get_write_why().as_str(), why);
            assert!(shown(&ui, why));
            press(&ui, false, WRITE);
            assert_eq!(g.get_form(), 0);
        }
        let (ui, _shown) = screen_with("inbox", 0, facts(vec![contact(PEER, "Harbour", ContactState::EndedByPartner)], vec![], vec![profile()]));
        let g = ui.global::<Diplomacy>();
        g.invoke_select(hex(3).into());
        land(&ui, with_item(mail(0, 0), inbound(3, "may we?")));
        assert!(shown(&ui, "Ended by the partner"));
        press(&ui, false, "Propose reply…");
        assert_eq!(g.get_form(), 0);
    }

    /// The number is typed by hand, compared, and typed again when the
    /// partner's numbers change under the dialog.
    #[test]
    fn a_new_number_is_compared_and_compared_again_when_it_changes() {
        let with = |keys: &[u32]| {
            let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
            c.new_fingerprints = keys.iter().map(|k| fingerprint(&hex(*k))).collect();
            c.cards = c.new_fingerprints.iter().map(|f| CardRelays { fingerprint: f.clone(), ..c.cards[0].clone() }).collect();
            facts(vec![c], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), profile()])
        };
        let (ui, _shown) = screen_with("contacts", 0, with(&[3]));
        let g = ui.global::<Diplomacy>();
        let sent = Rc::new(std::cell::Cell::new(0));
        let n = sent.clone();
        g.on_confirm_form(move || n.set(n.get() + 1));
        press(&ui, true, "Harbour");
        press(&ui, false, "Verify new key…");
        assert_eq!((g.get_form(), g.get_form_print().as_str()), (3, ""), "no number is taken over");
        press(&ui, false, "Propose to the DAO");
        assert_eq!(sent.get(), 0, "nothing was compared");
        type_text(&ui, &fingerprint(&hex(2)));
        assert!(shown(&ui, "✕ That is the number of its previous key"));
        g.set_form_print("".into());
        settle();
        type_text(&ui, &fingerprint(&hex(3)));
        assert!(shown(&ui, "✓ Matches the partner's key"));
        // a push that changes nothing keeps it
        pane::apply(&ui, &bundle(0, "w", with(&[3])));
        settle();
        assert_eq!(g.get_form_print().as_str(), fingerprint(&hex(3)));
        pane::apply(&ui, &bundle(0, "w", with(&[3, 4])));
        settle();
        assert_eq!(g.get_form_print().as_str(), "");
        assert!(shown(&ui, "Its numbers changed - ask the partner again"));
        press(&ui, false, "Propose to the DAO");
        assert_eq!(sent.get(), 0);
        type_text(&ui, &fingerprint(&hex(4)));
        press(&ui, false, "Propose to the DAO");
        assert_eq!(sent.get(), 1);
    }

    #[test]
    fn a_partners_details_are_in_three_parts() {
        for (lang, parts) in [
            (0, ["Propose message…", "Identity and connection", "Number of its key", "Administration", "End connection…"]),
            (1, ["Nachricht vorschlagen…", "Identität und Verbindung", "Nummer seines Schlüssels", "Verwaltung", "Verbindung beenden…"]),
        ] {
            let (ui, _shown) = screen("contacts", lang);
            press(&ui, true, "Harbour");
            let y = parts.map(|l| Handle::find_by_accessible_label(&ui, l).last().unwrap_or_else(|| panic!("{l}")).absolute_position().y);
            assert!(y.is_sorted(), "{y:?}");
        }
    }

    #[test]
    fn a_draft_is_marked_as_from_outside() {
        let (ui, _shown) = screen("contacts", 0);
        press(&ui, true, "Lighthouse");
        assert_eq!(Handle::find_by_accessible_label(&ui, "External content").count(), 2, "row and details");
        assert!(any(&ui, |l| l == "Calls itself Lighthouse\nwe trade"));
        press(&ui, false, "Propose contact…");
        assert_eq!(ui.global::<Diplomacy>().get_form(), 2);
        assert!(shown(&ui, "Ask the partner for the number of its key"));
    }

    #[test]
    fn a_key_run_names_the_missing_seats_and_keeps_the_app_open() {
        let mut f = facts(vec![], vec![], vec![key_init(1, KeyReason::First)]);
        if let Some(b) = f.book.as_mut() {
            b.key = None;
        }
        let (ui, _shown) = screen_with("contacts", 0, f);
        assert!(shown(&ui, "DAO key: Next"));
        press(&ui, false, "Our DAO");
        for want in [
            "Key being created - missing: bob",
            "Keep the app open - every seat must be online",
            "alice · online",
            "bob · offline",
        ] {
            assert!(shown(&ui, want), "{want}");
        }
        assert!(!shown(&ui, "New attempt by vote"), "not known to be stuck");
    }

    /// A seat that waits by design is not broken, and says so on every page.
    #[test]
    fn a_wait_is_said_with_whom_and_how_long() {
        let wait = |why, seats: &[&str], secs| WaitView { why, seats: seats.iter().map(|s| s.to_string()).collect(), secs };
        let heads = || wait(WaitReason::Heads, &["bob", "carol"], Some(481));
        for (lang, line) in [
            (0, "This seat signs nothing yet - waiting for: bob, carol - at most 9 min"),
            (1, "Dieser Sitz signiert noch nichts - wartet auf: bob, carol - höchstens 9 min"),
        ] {
            for view in ["contacts", "outbox"] {
                let mut f = facts(vec![], vec![], vec![]);
                if let Some(b) = f.book.as_mut() {
                    b.waits = vec![heads()];
                }
                let (ui, _shown) = screen_with(view, lang, f.clone());
                assert!(shown(&ui, line), "{view} {line}");
                if let Some(b) = f.book.as_mut() {
                    b.waits.clear();
                }
                pane::apply(&ui, &bundle(lang, "w", f));
                settle();
                assert!(!shown(&ui, line));
            }
        }
        // the key's own waits stand with the key, whose line names the missing seats
        let mut f = facts(vec![], vec![], vec![key_init(1, KeyReason::First)]);
        for (w, want, by_line) in [
            (wait(WaitReason::KeyFinal, &["bob"], None), "Key decision not final yet - waiting for: bob", false),
            (wait(WaitReason::KeyStart, &["bob"], Some(300)), "Asking the others about the key - waiting for: bob - at most 5 min", false),
            (wait(WaitReason::KeySeats, &["bob"], None), "Key being created - missing: bob", true),
        ] {
            if let Some(b) = f.book.as_mut() {
                (b.key, b.waits) = (None, vec![w]);
            }
            let (ui, _shown) = screen_with("contacts", 0, f.clone());
            assert_eq!(shown(&ui, want), by_line, "the setup says how far the key is");
            press(&ui, false, "Our DAO");
            assert!(shown(&ui, want), "{want}");
            assert_eq!(any(&ui, |l| l.contains("waiting for: bob")), !by_line, "{want}");
        }
    }

    #[test]
    fn a_stuck_key_says_why_and_offers_a_new_vote() {
        use KeyRunFault::BadShare;
        let (ui, _shown) = screen_with("contacts", 0, making(run(&["alice"], &[], Some((BadShare, &["bob"])), false)));
        press(&ui, false, "Our DAO");
        for want in [
            "Key being created - missing: bob",
            "Last attempt failed: invalid share - bob",
            "alice · online · joined",
            "bob · offline · missing",
        ] {
            assert!(shown(&ui, want), "{want}");
        }
        assert!(!shown(&ui, "New attempt by vote"));
        let mut f = making(run(&[], &[], Some((BadShare, &["bob"])), true));
        if let Some(b) = f.book.as_mut() {
            b.key_shares = Some(KeyShares { own: false, known: 1, needed: 2 });
        }
        pane::apply(&ui, &bundle(0, "w", f));
        settle();
        assert!(shown(&ui, "Key not created"));
        assert!(shown(&ui, "This seat holds no share\n1 of 2 seats known to hold a share - 2 needed"));
        press(&ui, false, "New attempt by vote…");
        assert!(matches!(pane::form_command(&ui), Ok(Command::DiplomacyKeyInit { reason: KeyReason::First })));
    }

    #[test]
    fn a_reply_to_an_answered_message_is_warned_about() {
        let (ui, _shown) = screen("inbox", 0);
        let g = ui.global::<Diplomacy>();
        let warning = "Another reply is already approved";
        g.invoke_select(hex(3).into());
        let asked = |answered| MessageView { answered, ..inbound(3, "may we?") };
        land(&ui, with_item(mail(0, 0), asked(true)));
        g.invoke_open_form(13, hex(3).into());
        settle();
        assert!(shown(&ui, warning));
        g.invoke_close_form();
        g.invoke_open_form(13, "".into());
        settle();
        assert!(!shown(&ui, warning), "a new message");
        g.invoke_close_form();
        land(&ui, with_item(mail(0, 0), asked(false)));
        g.invoke_open_form(13, hex(3).into());
        settle();
        assert!(!shown(&ui, warning));
        land(&ui, with_item(mail(0, 0), asked(true)));
        assert!(shown(&ui, warning), "decided while it is written");
    }

    #[test]
    fn every_dialog_opens_and_makes_its_command() {
        let (ui, _shown) = screen("contacts", 0);
        let g = ui.global::<Diplomacy>();
        for (form, about, title) in [
            (1, "", "Import link"),
            (2, "d1", "Propose contact"),
            (3, PEER, "Verify new key"),
            (4, PEER, "Size limit"),
            (5, PEER, "End connection - Harbour"),
            (6, PEER, "Delete history - Harbour"),
            (7, "", "Profile for partners"),
            (9, "", "Renew key"),
            (10, "", "Key stolen"),
            (11, "", "Start over"),
            (12, "", "Diplomacy: switch off"),
            (13, PEER, "Propose message"),
            (15, PEER, "Propose name - Harbour"),
            (16, PEER, "Propose relays - Harbour"),
        ] {
            g.invoke_open_form(form, about.into());
            settle();
            assert_eq!(g.get_form(), form);
            assert!(shown(&ui, title), "{title}");
            g.set_form_number("2000".into());
            assert!(pane::form_command(&ui).is_ok(), "{title}");
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
            settle();
            assert_eq!(g.get_form(), 0, "Esc closes {title}");
        }
        g.invoke_open_form(5, PEER.into());
        g.set_form_pick(1);
        assert!(matches!(pane::form_command(&ui), Ok(Command::DiplomacySeparate { history: History::Delete, .. })));
    }

    const ONE: &str = "wss://one.example";
    const TWO: &str = "wss://two.example";
    const FEW: &str = "wss://few.example";
    const GONE: &str = "wss://gone.example";

    /// A partner met at `used`; two of our seats reach `common`, not `few`.
    fn partner(used: &[&str], common: &[&str], few: &[&str]) -> ContactView {
        let own = |r: &[&str]| r.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let mut c = contact(PEER, "Harbour", ContactState::Active);
        c.relays = own(used);
        c.cards[0].common = own(common);
        c.cards[0].others = OtherRelays { count: few.len(), urls: own(few), untrusted: true };
        c
    }

    fn with_partner(c: ContactView) -> Facts {
        facts(vec![c], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), profile()])
    }

    /// The dialog on what `f` says, in the same window: each one costs.
    fn reopened(ui: &AppWindow, f: Facts, form: i32) {
        let g = ui.global::<Diplomacy>();
        g.invoke_close_form();
        pane::apply(ui, &bundle(0, "w", f));
        g.invoke_open_form(form, PEER.into());
        settle();
    }

    fn tick(ui: &AppWindow, relay: &str) -> Handle {
        Handle::find_by_accessible_label(ui, relay)
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Checkbox))
            .unwrap_or_else(|| panic!("{relay} is no choice"))
    }

    fn ticked(ui: &AppWindow, relay: &str) -> Option<bool> {
        tick(ui, relay).accessible_checked()
    }

    fn proposal(sent: &[Command]) -> (Option<&str>, Vec<&str>) {
        match sent {
            [Command::DiplomacyContacts, Command::DiplomacyContactPropose { draft, fingerprint: key, name, relays, rev }] => {
                assert_eq!(*rev, Some(1), "the one shown");
                assert_eq!((draft.as_str(), key.as_str()), (PEER, fingerprint(&hex(2)).as_str()));
                (name.as_deref(), relays.iter().map(String::as_str).collect())
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_new_name_goes_to_the_vote_and_the_relays_stay() {
        let now = || with_partner(partner(&[ONE], &[ONE, TWO], &[]));
        let (ui, _shown) = screen_with("contacts", 0, now());
        let g = ui.global::<Diplomacy>();
        ui.window().set_size(slint::PhysicalSize::new(1400, 1500));
        press(&ui, true, "Harbour");
        press(&ui, false, "Propose name…");
        assert_eq!((g.get_form(), g.get_form_name().as_str()), (15, "Harbour"));
        assert!(shown(&ui, "Only our members see this name. Proposing it starts a vote.") && shown(&ui, "Nothing changed yet"));
        assert!(proposed(&ui, PROPOSE, now()).is_empty(), "the same name");
        type_text(&ui, "Old ");
        assert!(!shown(&ui, "Nothing changed yet"));
        assert_eq!(proposal(&proposed(&ui, PROPOSE, now())), (Some("Old Harbour"), vec![ONE]));
        assert_eq!(g.get_form(), 0);
        for bad in ["\u{200b}".to_string(), "x".repeat(60)] {
            reopened(&ui, now(), 15);
            type_text(&ui, &bad);
            assert!(shown(&ui, "1 to 64 bytes, no invisible characters"), "{bad:?}");
            assert!(proposed(&ui, PROPOSE, now()).is_empty(), "{bad:?}");
        }
        reopened(&ui, now(), 15);
        g.set_form_name("   ".into());
        g.invoke_form_edited();
        settle();
        assert!(shown(&ui, "1 to 64 bytes, no invisible characters"), "blanks are no name");
        assert!(proposed(&ui, PROPOSE, now()).is_empty());
    }

    #[test]
    fn relays_are_chosen_and_the_rest_say_why_not() {
        let now = || with_partner(partner(&[ONE, GONE], &[ONE, TWO], &[FEW]));
        let (ui, _shown) = screen_with("contacts", 0, now());
        let g = ui.global::<Diplomacy>();
        ui.window().set_size(slint::PhysicalSize::new(1400, 1500));
        press(&ui, true, "Harbour");
        assert!(shown(&ui, "A relay in use can no longer be voted on - propose relays first"));
        press(&ui, false, "Propose name…");
        assert_eq!(g.get_form(), 0, "the name alone would name a relay that is gone");
        press(&ui, false, "Propose relays…");
        assert_eq!(g.get_form(), 16);
        for (relay, note, on) in [
            (ONE, "In use now · Declared by at least two of our seats", true),
            (TWO, "Declared by at least two of our seats", false),
            (FEW, "Declared by fewer than two of our seats", false),
            (GONE, "In use now · No longer on the partner's card", false),
        ] {
            assert_eq!(ticked(&ui, relay), Some(on), "{relay}");
            assert!(shown(&ui, note), "{note}");
        }
        press(&ui, false, FEW);
        press(&ui, false, GONE);
        assert_eq!((ticked(&ui, FEW), ticked(&ui, GONE)), (Some(false), Some(false)));
        press(&ui, false, ONE);
        assert!(shown(&ui, "Choose at least one relay"));
        assert!(proposed(&ui, PROPOSE, now()).is_empty(), "none would stand for all");
        press(&ui, false, TWO);
        assert_eq!(proposal(&proposed(&ui, PROPOSE, now())), (None, vec![TWO]));
    }

    #[test]
    fn relays_in_use_alone_are_no_change() {
        let now = || with_partner(partner(&[TWO, ONE], &[ONE, TWO], &[]));
        let (ui, _shown) = screen_with("contacts", 0, now());
        ui.global::<Diplomacy>().invoke_open_form(16, PEER.into());
        settle();
        assert!(shown(&ui, "Nothing changed yet"));
        assert!(proposed(&ui, PROPOSE, now()).is_empty());
        press(&ui, false, ONE);
        assert_eq!(proposal(&proposed(&ui, PROPOSE, now())), (None, vec![TWO]));
        // the next one starts from what is in use
        reopened(&ui, now(), 16);
        assert_eq!((ticked(&ui, ONE), ticked(&ui, TWO)), (Some(true), Some(true)));
    }

    /// Two numbers, two cards: the relays are those of the key compared.
    #[test]
    fn a_new_key_is_proposed_with_the_relays_of_its_card() {
        let card = |k: u32, r: &str| CardRelays { fingerprint: fingerprint(&hex(k)), common: vec![r.into()], others: OtherRelays::default() };
        let now = |cards: Vec<CardRelays>| {
            let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
            c.new_fingerprints = [3, 4].map(|k| fingerprint(&hex(k))).to_vec();
            c.cards = cards;
            with_partner(c)
        };
        let both = || now(vec![card(3, ONE), card(4, TWO)]);
        let (ui, _shown) = screen_with("contacts", 0, both());
        let g = ui.global::<Diplomacy>();
        g.invoke_open_form(15, PEER.into());
        assert_eq!(g.get_form(), 0, "a vote on the name would take a new key along");
        g.invoke_open_form(3, PEER.into());
        settle();
        assert!(!shown(&ui, ONE) && !shown(&ui, TWO));
        type_text(&ui, &fingerprint(&hex(4)));
        assert_eq!(ticked(&ui, TWO), Some(true));
        assert!(!shown(&ui, ONE));
        let sent = proposed(&ui, PROPOSE, both());
        assert!(matches!(sent.last(), Some(Command::DiplomacyContactPropose { relays, name: None, .. }) if *relays == [TWO]), "{sent:?}");
        // announced, but its card is still on the way
        reopened(&ui, now(vec![card(3, ONE)]), 3);
        type_text(&ui, &fingerprint(&hex(4)));
        assert!(shown(&ui, "The partner's card is not here yet") && !shown(&ui, ONE));
        assert!(proposed(&ui, PROPOSE, now(vec![card(3, ONE)])).is_empty());
    }

    #[test]
    fn what_the_engine_refuses_is_blocked_with_its_reason() {
        let base = || with_partner(partner(&[ONE], &[ONE, TWO], &[]));
        let book = |change: fn(&mut ContactsView)| {
            let mut f = base();
            change(f.book.as_mut().expect("book"));
            f
        };
        let mut paused = book(|b| b.mode = ModeValue::Paused);
        paused.mode = Some(ModeValue::Paused);
        let (ui, _shown) = screen_with("contacts", 0, base());
        let g = ui.global::<Diplomacy>();
        ui.window().set_size(slint::PhysicalSize::new(1400, 1500));
        press(&ui, true, "Harbour");
        for (f, why, name) in [
            (paused, "Paused - no message goes out", false),
            (book(|b| b.synced = false), "Still catching up - entries can be missing", false),
            (book(|b| b.contacts[0].cards.clear()), "The partner's card is not here yet", false),
            (book(|b| b.contacts[0].state = ContactState::Separated), "Ended by us", false),
            (book(|b| b.contacts[0].cards[0].common.clear()), "", false),
            (book(|b| b.contacts[0].state = ContactState::EndedByPartner), "", true),
        ] {
            pane::apply(&ui, &bundle(0, "w", f.clone()));
            settle();
            assert!(why.is_empty() || shown(&ui, why), "{why}: {}", g.get_name_why());
            for form in [15, 16] {
                g.invoke_open_form(form, PEER.into());
                assert_eq!(g.get_form(), if name { form } else { 0 }, "{why}");
                g.invoke_close_form();
            }
            // it comes about under the open dialog
            reopened(&ui, base(), 15);
            type_text(&ui, "Old ");
            pane::apply(&ui, &bundle(0, "w", f));
            settle();
            assert_eq!(pane::confirm(&ui).is_some(), name && g.get_form() == 15 && g.get_form_block().is_empty(), "{why}");
            pane::with(|st| st.dialogs.close());
            g.invoke_close_form();
        }
    }

    /// Two votes on one contact are no fault, but only one of them can win.
    #[test]
    fn an_open_vote_is_named_and_leads_there() {
        let voted = |n: Option<u64>| {
            let mut c = partner(&[ONE], &[ONE, TWO], &[]);
            c.vote = n;
            with_partner(c)
        };
        let told = "A vote on this partner is open - only the first one accepted counts";
        let (ui, _shown) = screen_with("contacts", 0, voted(None));
        let g = ui.global::<Diplomacy>();
        ui.window().set_size(slint::PhysicalSize::new(1400, 1500));
        press(&ui, true, "Harbour");
        assert!(!shown(&ui, told));
        press(&ui, false, "Propose name…");
        type_text(&ui, "Old ");
        // the engine knows of it first
        assert!(matches!(proposed(&ui, PROPOSE, voted(Some(7))).as_slice(), [Command::DiplomacyContacts]));
        // the window does: what was typed stays, and it can still be proposed
        g.invoke_open_form(15, PEER.into());
        settle();
        type_text(&ui, "Old ");
        pane::apply(&ui, &bundle(0, "w", voted(Some(7))));
        settle();
        assert_eq!((g.get_form(), g.get_form_name().as_str(), g.get_form_note().as_str()), (15, "Old Harbour", ""));
        assert!(shown(&ui, told));
        assert_eq!(proposal(&proposed(&ui, PROPOSE, voted(Some(7)))).0, Some("Old Harbour"));
        g.invoke_open_form(16, PEER.into());
        settle();
        assert!(!shown(&ui, "To the vote"), "it opens all of them");
        press(&ui, false, "Open proposals");
        assert_eq!((g.get_form(), ui.get_selected_view().as_str()), (0, "proposals"));
        // a draft's too
        let d = DraftView { vote: Some(8), ..draft("d1", "Lighthouse") };
        pane::apply(&ui, &bundle(0, "w", facts(vec![], vec![d], vec![profile()])));
        g.invoke_open_form(2, "d1".into());
        settle();
        assert!(shown(&ui, told));
        type_text(&ui, "  ");
        g.set_form_print(fingerprint(&hex(3)).into());
        settle();
        assert!(shown(&ui, "1 to 64 bytes, no invisible characters") && pane::confirm(&ui).is_none());
    }

    #[test]
    fn a_name_or_relay_is_proposed_only_on_what_the_dialog_showed() {
        let was = || partner(&[ONE], &[ONE, TWO], &[FEW]);
        let mut renamed = was();
        renamed.name = "Mill".into();
        let mut ended = was();
        ended.state = ContactState::EndedByPartner;
        let mut keyed = was();
        keyed.fingerprint = fingerprint(&hex(5));
        let mut voted = was();
        voted.rev = 2;
        // what the title or the field still says would become a vote back
        let changed = [
            (renamed, false), (partner(&[TWO], &[ONE, TWO], &[FEW]), false), (keyed, false), (voted, false), (ended, false),
            (partner(&[ONE], &[ONE, TWO, FEW], &[]), true),
        ];
        let (ui, _shown) = screen_with("contacts", 0, with_partner(was()));
        let g = ui.global::<Diplomacy>();
        for form in [15, 16] {
            let open = || {
                reopened(&ui, with_partner(was()), form);
                if form == 15 { type_text(&ui, "Old ") } else { press(&ui, false, TWO) }
            };
            for (now, stays) in changed.clone() {
                open();
                assert!(matches!(proposed(&ui, PROPOSE, with_partner(now.clone())).as_slice(), [Command::DiplomacyContacts]), "{form} {now:?}");
                open();
                pane::apply(&ui, &bundle(0, "w", with_partner(now)));
                settle();
                assert_eq!(g.get_form(), if stays { form } else { 0 });
                assert_eq!(shown(&ui, "Changed meanwhile - check it again"), stays);
                assert!(stays || pane::confirm(&ui).is_none());
            }
            // whether the connection still works is no matter here
            let mut checked = was();
            checked.checked = StateCheck::Running;
            open();
            assert_eq!(proposed(&ui, PROPOSE, with_partner(checked)).len(), 2);
        }
    }

    #[test]
    fn a_republic_switch_closes_the_choice_and_keeps_nothing_of_it() {
        let (ui, _shown) = screen_with("contacts", 0, with_partner(partner(&[ONE], &[ONE, TWO], &[])));
        let g = ui.global::<Diplomacy>();
        for form in [15, 16] {
            reopened(&ui, with_partner(partner(&[ONE], &[ONE, TWO], &[])), form);
            g.invoke_pick_relay(TWO.into());
            pane::apply(&ui, &bundle(0, "w9", with_partner(partner(&[ONE], &[ONE, TWO], &[]))));
            settle();
            assert_eq!((g.get_form(), g.get_form_name().as_str(), g.get_form_relays().row_count()), (0, "", 0));
            assert!(pane::confirm(&ui).is_none());
            g.invoke_open_form(16, PEER.into());
            settle();
            assert_eq!((ticked(&ui, ONE), ticked(&ui, TWO)), (Some(true), Some(false)));
        }
    }

    #[test]
    fn relays_are_chosen_by_keyboard() {
        use super::super::keyboard::{tab_to, ringed};
        use i_slint_backend_testing::AccessibleRole;
        let (ui, _shown) = screen_with("contacts", 0, with_partner(partner(&[ONE], &[ONE, TWO], &[FEW])));
        ui.global::<Diplomacy>().invoke_open_form(16, PEER.into());
        settle();
        tab_to(&ui, AccessibleRole::Checkbox, TWO);
        super::super::press(&ui, slint::platform::Key::Space);
        settle();
        assert_eq!(ticked(&ui, TWO), Some(true));
        assert!(ringed(&ui, AccessibleRole::Checkbox, TWO), "the focus stays");
        super::super::press(&ui, slint::platform::Key::Tab);
        settle();
        assert!(!ringed(&ui, AccessibleRole::Checkbox, FEW), "what cannot be chosen is no stop");
    }

    /// Four relays of the longest addresses: Tab brings each on screen, and
    /// the buttons stay.
    #[test]
    fn a_long_choice_fits_the_smallest_window() {
        use super::super::keyboard::tab_to;
        use i_slint_backend_testing::AccessibleRole;
        let urls: Vec<String> = (0..4).map(|n| format!("wss://{n}{}.example", "w".repeat(113))).collect();
        let all: Vec<&str> = urls.iter().map(String::as_str).collect();
        let mut c = partner(&all[..1], &all[..3], &all[3..]);
        c.vote = Some(7);
        let (ui, _shown) = screen_with("contacts", 1, with_partner(c));
        ui.global::<crate::Theme>().set_fs_app(21.0);
        ui.window().set_size(slint::PhysicalSize::new(990, 600));
        settle();
        press(&ui, true, "Harbour");
        for l in ["Namen vorschlagen…", "Relays vorschlagen…"] {
            tab_to(&ui, AccessibleRole::Button, l);
            settle();
            let e = Handle::find_by_accessible_label(&ui, l).last().expect("a button");
            let (p, s) = (e.absolute_position(), e.size());
            assert!(p.x + s.width <= 990.0 && p.y >= 0.0 && p.y + s.height <= 600.0, "{l} at {p:?}");
        }
        ui.global::<Diplomacy>().invoke_open_form(16, PEER.into());
        settle();
        let body = Handle::find_by_element_id(&ui, "ConfirmModal::cm-view").next().expect("a dialog");
        let (top, room) = (body.absolute_position().y, body.size().height);
        for url in &all[..3] {
            tab_to(&ui, AccessibleRole::Checkbox, url);
            settle();
            let e = tick(&ui, url);
            let (p, s) = (e.absolute_position(), e.size());
            assert!(p.x + s.width <= 990.0, "ends at {}", p.x + s.width);
            assert!(p.y < top + room && p.y + s.height > top, "{} high at {}, on screen {top} + {room}", s.height, p.y);
        }
        let b = Handle::find_by_accessible_label(&ui, "Der DAO vorschlagen").last().expect("the button");
        assert!(b.absolute_position().y + b.size().height <= 600.0);
    }

    #[test]
    fn german_is_complete() {
        let english = [
            "Inbox", "Propose message", "Newest first", "All partners", "Date", "Message", "Received", "Propose reply", "History",
            "Unread", "Partners", "Our DAO", "Create link - works once", "Import link", "Active", "Number of its key", "Size limit",
            "End connection", "Propose name…", "Propose relays…", "DAO key", "Renew key", "Key stolen", "Edit profile", "Pause", "Switch off", "Address book",
        ];
        let (ui, _shown) = screen("inbox", 1);
        ui.global::<Diplomacy>().invoke_select(hex(1).into());
        land(&ui, with_item(mail(0, 0), inbound(1, "a")));
        for want in ["Eingang", "Nachricht vorschlagen…", "Empfangen", "Antwort vorschlagen…", "Verlauf", "Externer Inhalt"] {
            assert!(shown(&ui, want), "{want}");
        }
        assert!(!any(&ui, move |l| english.contains(&l)));
        ui.invoke_select_view("diplomacy".into(), "contacts".into());
        settle();
        press(&ui, true, "Harbour");
        assert!(shown(&ui, "Verbindung beenden…") && shown(&ui, "Nummer seines Schlüssels"));
        assert!(!any(&ui, move |l| english.contains(&l)));
        press(&ui, false, "Unsere DAO");
        assert!(shown(&ui, "Schlüssel gestohlen…") || shown(&ui, "Schlüssel erstellen…"));
        assert!(!any(&ui, move |l| english.contains(&l)));
    }

    #[test]
    fn every_action_fits_a_narrow_window() {
        let (ui, _shown) = screen("inbox", 1);
        ui.window().set_size(slint::PhysicalSize::new(1000, 900));
        let mut m = inbound(1, &"W".repeat(400));
        m.reply_to = Some(hex(2));
        ui.global::<Diplomacy>().invoke_select(hex(1).into());
        land(&ui, with_item(mail(0, 0), m));
        for label in ["Antwort vorschlagen…", "Verlauf", "Original zeigen", "Nachricht vorschlagen…", "Neueste zuerst"] {
            let e = Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}"));
            let right = e.absolute_position().x + e.size().width;
            assert!(right <= 1000.0, "{label} ends at {right}");
        }
    }

    /// The smallest window with large type: list and details in turn, and
    /// nothing right of the edge or under another button.
    #[test]
    fn the_smallest_window_reaches_everything() {
        let at = |ui: &AppWindow, l: &str| {
            let e = Handle::find_by_accessible_label(ui, l).last().unwrap_or_else(|| panic!("{l}"));
            let (p, s) = (e.absolute_position(), e.size());
            assert!(p.x + s.width <= 990.0, "{l} ends at {}", p.x + s.width);
            (p.y, p.y + s.height)
        };
        let small = |view: &str, f: Facts| {
            let (ui, shown) = screen_with(view, 1, f);
            ui.global::<crate::Theme>().set_fs_app(21.0);
            ui.window().set_size(slint::PhysicalSize::new(990, 600));
            settle();
            (ui, shown)
        };
        let (ui, _shown) = small("inbox", known());
        let g = ui.global::<Diplomacy>();
        let mut m = inbound(1, "text 1");
        m.reply_to = Some(hex(2));
        land(&ui, mail(0, 0));
        g.invoke_select(hex(1).into());
        land(&ui, with_item(mail(0, 0), m));
        for l in ["Antwort vorschlagen…", "Verlauf", "Original zeigen", "Nachricht vorschlagen…", "Neueste zuerst"] {
            at(&ui, l);
        }
        assert!(!shown(&ui, "text 0"));
        press(&ui, false, "‹ Nachrichten");
        assert_eq!(g.get_selected().as_str(), "");
        assert!(shown(&ui, "text 0"));
        let mut f = known();
        f.group = facts(vec![], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), key_set(), profile()]).group;
        let (ui, _shown) = small("contacts", f);
        press(&ui, true, "Harbour");
        at(&ui, "Nachricht vorschlagen…");
        ui.global::<Diplomacy>().set_partner_y(-450.0);
        settle();
        for l in ["Verbindung beenden…", "Größenlimit…"] {
            at(&ui, l);
        }
        press(&ui, false, "‹ Partner");
        assert!(ui.global::<Diplomacy>().get_chosen().is_empty());
        ui.global::<Diplomacy>().set_tab(1);
        settle();
        assert!(at(&ui, "Nummer kopieren").1 <= at(&ui, "Schlüssel erneuern…").0);
        let (ui, _shown) = small("inbox", facts(vec![], vec![], vec![profile()]));
        land(&ui, Views { list: Some(MessagesView { total: 0, ..page(vec![], 0, 1) }), ..Views::default() });
        at(&ui, "Link einlesen");
    }

    /// Tab reaches a row and Return opens it, but only the one the focus was
    /// given to: a push can put another in its place.
    #[test]
    fn a_row_is_opened_by_keyboard() {
        let (ui, _shown) = screen("inbox", 0);
        let g = ui.global::<Diplomacy>();
        let key = |k: slint::platform::Key| {
            super::super::press(&ui, k);
            settle();
        };
        land(&ui, mail(0, 0));
        // the search field stands before the list
        press(&ui, false, "Search");
        let row = Handle::find_by_element_type_name(&ui, "Pick").next().expect("a row").absolute_position();
        let mut tabs = 0;
        while !super::super::keyboard::ring(&ui).is_some_and(|(x, y, ..)| (x, y) == (row.x, row.y)) {
            assert!(tabs < 20, "Tab never reaches the list");
            key(slint::platform::Key::Tab);
            tabs += 1;
        }
        key(slint::platform::Key::Return);
        assert_eq!(g.get_selected().as_str(), hex(0));
        g.invoke_select("".into());
        press(&ui, false, "Search");
        (0..tabs).for_each(|_| key(slint::platform::Key::Tab));
        land(&ui, mail(100, 0));
        key(slint::platform::Key::Return);
        assert_eq!(g.get_selected().as_str(), "");
    }

    /// Header cells start where their columns do.
    #[test]
    fn the_header_lines_up_with_the_rows() {
        let (ui, _shown) = screen("inbox", 0);
        land(&ui, mail(0, 0));
        let x = |label: &str| Handle::find_by_accessible_label(&ui, label).last().unwrap_or_else(|| panic!("{label}")).absolute_position().x;
        assert!((x("Partner") - x("Harbour")).abs() < 1.0, "{} {}", x("Partner"), x("Harbour"));
        assert!((x("Message") - x("text 0")).abs() < 1.0, "{} {}", x("Message"), x("text 0"));
    }

    /// The pane is hidden while off, so what can pass then stands under
    /// Organization; a message's vote cannot.
    #[test]
    fn the_votes_that_pass_while_off_stand_under_organization() {
        let (ui, _shown) = screen("inbox", 0);
        let snap = |surface: &str, pending: Vec<molt_core::ProposalView>| -> molt_core::SurfaceSnapshot {
            serde_json::from_value(serde_json::json!({ "surface": surface, "gated": true, "applied": [], "pending": pending })).expect("snapshot")
        };
        let on = value(DiplomacyOp::Mode(Mode { rev: 3, value: ModeValue::On, off_rev: 2 }));
        let end = value(DiplomacyOp::Separate(Separate { peer: PEER.into(), history: History::Keep }));
        let off = snap("diplomacy", vec![
            vote(5, on), vote(6, end), vote(7, key_init(2, KeyReason::Compromise)),
            vote(8, message_op(1, None)), vote(9, key_init(2, KeyReason::Planned)),
        ]);
        let mut snaps = vec![(Surface::Organization, snap("organization", vec![]))];
        crate::surfaces::add_votes_while_off(&mut snaps, off);
        let mut tab = surface_data(0, Surface::Organization, &snaps[0].1, "a", None, &HashMap::new(), &HashMap::new());
        let mut f = known();
        f.mode = Some(ModeValue::Off);
        crate::diplomacy::dress_tab(0, &mut tab, &snaps[0].1, &f);
        assert_eq!(tab.pending.iter().map(|p| p.id).collect::<Vec<_>>(), [5, 6, 7]);
        crate::mirror::apply_surfaces(&ui, &SurfacesBundle { surfaces: vec![tab], ..bundle(0, "w", f) });
        ui.set_selected_surface("organization".into());
        ui.set_selected_view("pending".into());
        settle();
        assert!(shown(&ui, "Diplomacy: switch on") && shown(&ui, "End the connection with Harbour"));
    }
}

fn checked(state: CheckState, id: &str) -> Checked {
    let asks = matches!(state, CheckState::Rejected | CheckState::Failed);
    Checked { check: Some(state), check_again: asks, check_id: (!id.is_empty()).then(|| id.to_string()), ..Checked::default() }
}

/// A partner's message says how it stands with the check; members read it in
/// any case.
#[cfg(feature = "live-preview")]
#[test]
fn a_message_says_what_agents_see_of_it() {
    let (ui, _shown) = screen("inbox", 0);
    let g = ui.global::<Diplomacy>();
    let shown = |state| {
        let m = MessageView { precheck: checked(state, ""), ..inbound(60, "text 60") };
        let list = Some(page(vec![m.clone()], 0, 1));
        land(&ui, Views { list: list.clone(), ..Views::default() });
        g.invoke_select(hex(60).into());
        land(&ui, Views { list, item: Some(Ok(m)), ..Views::default() });
        let button = |name: &str| i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, name).next().is_some();
        assert_eq!(g.get_text().as_str(), "text 60");
        (g.get_item().check.line.to_string(), g.get_item().check.unseen, button("Release for my agent"), button("Check again"))
    };
    assert_eq!(shown(CheckState::Ok), ("Automatic check passed - agents see it".into(), false, false, false));
    assert_eq!(shown(CheckState::NotSetUp), ("Check: not set up - agents do not see it".into(), true, false, false));
    assert_eq!(shown(CheckState::Rejected), ("Check: rejected - agents do not see it".into(), true, true, true));
}

/// Release asks first, and closes once there is nothing to release.
#[test]
fn a_partners_text_is_released_by_a_dialog() {
    let mut f = known();
    f.book.as_mut().expect("a book").contacts[0].precheck = Checked { check_beside: Some(hex(78)), ..checked(CheckState::Rejected, &hex(77)) };
    let (ui, _shown) = screen_with("contacts", 0, f.clone());
    let g = ui.global::<Diplomacy>();
    g.invoke_open_form(17, hex(77).into());
    assert_eq!(g.get_form(), 0, "of no text on screen");
    g.invoke_pick(PEER.into());
    settle();
    assert!(g.get_partner().check.may_release && g.get_partner().check.may_check_again);
    g.invoke_open_form(17, hex(77).into());
    assert_eq!(g.get_form(), 0, "two stand there");
    let both = g.get_partner().check.id;
    g.invoke_open_form(17, both);
    assert_eq!(g.get_form(), 17);
    let sent = pane::form_command(&ui);
    assert!(matches!(sent, Ok(Command::CheckRelease { store: Book::Diplomacy, ref id, beside: Some(ref b) }) if (id, b) == (&hex(77), &hex(78))), "{sent:?}");
    f.book.as_mut().expect("a book").contacts[0].precheck = checked(CheckState::Released, &hex(77));
    pane::apply(&ui, &bundle(0, "w", f));
    settle();
    assert_eq!((g.get_form(), g.get_partner().check.line.as_str()), (0, "Released for this seat's agent"));
}

#[test]
fn switch_a_diplomacy_writer_waits_for_matching_cards() {
    let (ui, _shown) = screen("inbox", 0);
    let cards = ui.global::<WikiState>();
    cards.set_ws_id("w".into());
    cards.set_shown_ws("other".into());
    pane::open_form(&ui, 13, PEER);
    assert_eq!(ui.global::<Diplomacy>().get_form(), 0);
    cards.set_shown_ws("w".into());
    pane::open_form(&ui, 13, PEER);
    assert_eq!(ui.global::<Diplomacy>().get_form(), 13);
}
