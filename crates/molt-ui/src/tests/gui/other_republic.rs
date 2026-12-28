// SPDX-License-Identifier: GPL-3.0-or-later
//! Another republic opens (an agent over MCP does it) while the old one's
//! cards are still on screen: a button there never acts in the new one.

use super::*;

thread_local! {
    static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

async fn session(w: &WalletHandle) -> SessionView {
    match w.execute(Command::ReadSession).await.expect("a session") {
        Reply::Session(s) => *s,
        other => panic!("{other:?}"),
    }
}

async fn until(w: &WalletHandle, what: &str, done: impl Fn(&SessionView) -> bool) {
    for _ in 0..1000 {
        if done(&session(w).await) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

/// Found a republic with one open proposal; its id.
async fn found(w: &WalletHandle, name: &str) -> (String, molt_core::ProposalId) {
    let start = Command::CreateStart { name: name.into(), member: "a".into(), threshold: 2, members: 3, relays: Vec::new() };
    w.execute(start).await.expect("started");
    let phrase = session(w).await.create.seed.clone();
    w.execute(Command::ConfirmSeedBackup { phrase }).await.expect("confirmed");
    until(w, "founded", |s| s.create.run.outcome == 1).await;
    w.execute(Command::CreateFinish).await.expect("entered");
    let payload = serde_json::json!({ "op": "set_charter", "value": "one" });
    match w.execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("proposed") {
        Reply::Proposed { id, .. } => (session(w).await.active_workspace, id),
        other => panic!("{other:?}"),
    }
}

async fn open_votes(w: &WalletHandle) -> usize {
    let read = Command::ReadState { surface: Surface::Organization, channel: None, view: None };
    match w.execute(read).await.expect("a state") {
        Reply::State(s) => s.pending.len(),
        other => panic!("{other:?}"),
    }
}

struct Two {
    _tmp: tempfile::TempDir,
    w: WalletHandle,
    ui: AppWindow,
    cx: Ctx,
    one: String,
    two: String,
    vote: i32,
}

/// Two republics with the same proposal number, `one` open and on screen.
fn two(rt: &tokio::runtime::Runtime) -> Two {
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
    let tmp = tempfile::tempdir().expect("tmp");
    let start = SessionView {
        settings: SessionSettings { workspace_dir: tmp.path().join("w").display().to_string(), ..SessionSettings::default() },
        config_path: tmp.path().join("node.toml").display().to_string(),
        ..SessionView::default()
    };
    let w = molt_engine::__spawn_sim_founding(GroupConfig::demo(), start, true);
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let cx = Ctx {
        rt: rt.handle().clone(),
        wallet: w.clone().into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    let (one, two, vote) = rt.block_on(async {
        let (one, id) = found(&w, "one").await;
        let (two, same) = found(&w, "two").await;
        assert_eq!(id, same, "the same number in both");
        w.execute(Command::OpenWorkspace { id: one.clone() }).await.expect("opened");
        (one, two, i32::try_from(id.0).expect("small"))
    });
    crate::actions::workspace::wire(&ui, &cx);
    crate::actions::org::wire(&ui, &cx);
    crate::actions::chat::wire(&ui, &cx);
    let t = Two { _tmp: tmp, w, ui, cx, one, two, vote };
    t.show(rt);
    t
}

impl Two {
    /// What the mirror does after a change.
    fn show(&self, rt: &tokio::runtime::Runtime) {
        // The headless backend does not run push_session's queued callback.
        self.session_lands(rt);
        rt.block_on(mirror(&self.w, &self.ui, &self.cx.last_settings, &self.cx.chat_ui));
    }

    /// Only the session has reached the window.
    fn session_lands(&self, rt: &tokio::runtime::Runtime) {
        let sv = rt.block_on(session(&self.w));
        self.cx.chat_ui.lock().expect("the chat state").enter_workspace(&sv.active_workspace, sv.workspace_opening);
        apply_session(&self.ui, &sv, false, &self.cx.chat_ui);
    }

    fn open(&self, rt: &tokio::runtime::Runtime, id: &str) {
        rt.block_on(self.w.execute(Command::OpenWorkspace { id: id.to_string() })).expect("opened");
    }

    /// The member's own switch (`by_member`) or another operator's.
    fn switch(&self, rt: &tokio::runtime::Runtime, id: &str, by_member: bool) {
        if by_member {
            self.ui.invoke_open_workspace(id.into());
            rt.block_on(until(&self.w, "opened", |s| s.active_workspace == id));
        } else {
            self.open(rt, id);
        }
        self.show(rt);
    }

    /// Long enough for a command that would run.
    fn wait_votes(&self, rt: &tokio::runtime::Runtime, want: usize) -> usize {
        rt.block_on(async {
            for _ in 0..50 {
                if open_votes(&self.w).await == want {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            open_votes(&self.w).await
        })
    }
}

#[test]
fn a_vote_on_the_old_card_never_lands_in_the_republic_opened_since() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    t.open(&rt, &t.two);
    t.ui.invoke_withdraw(t.vote);
    assert_eq!(t.wait_votes(&rt, 0), 1, "nothing of the switch on screen yet");
    // the session is here, the cards are still the old ones
    t.session_lands(&rt);
    assert_eq!(crate::node::shown(&t.ui), t.one);
    t.ui.invoke_withdraw(t.vote);
    assert_eq!(t.wait_votes(&rt, 0), 1, "the old cards are still on screen");
    // its own cards
    t.show(&rt);
    assert_eq!(crate::node::shown(&t.ui), t.two);
    t.ui.invoke_withdraw(t.vote);
    assert_eq!(t.wait_votes(&rt, 0), 0, "the card on screen is the one meant");
    t.open(&rt, &t.one);
    assert_eq!(rt.block_on(open_votes(&t.w)), 1, "the other one's stands");
}

#[test]
fn a_chat_line_typed_in_one_republic_is_never_said_in_another() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let said = || {
        rt.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let read = Command::ReadState { surface: Surface::Chat, channel: None, view: None };
            format!("{:?}", t.w.execute(read).await.expect("the chat"))
        })
    };
    t.open(&rt, &t.two);
    t.ui.invoke_send_chat("meant for one".into(), "".into());
    assert!(!said().contains("meant for one"));
    t.show(&rt);
    t.ui.invoke_send_chat("meant for two".into(), "".into());
    assert!(said().contains("meant for two"));
}

/// One line in the toast, and the window reads the republic that is open.
#[test]
fn a_refusal_says_so_and_reads_anew() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let read = Rc::new(std::cell::Cell::new(0));
    let r = read.clone();
    ui.global::<WikiState>().on_republic_moved(move || r.set(r.get() + 1));
    for (lang, text) in [(0, "⚠ another republic is open"), (1, "⚠ Eine andere Republik ist offen")] {
        ui.set_lang_index(lang);
        apply_strings(&ui, lang);
        assert_eq!(crate::i18n::error_toast(&ui, &molt_core::MoltError::OtherWorkspace), text);
    }
    assert_eq!(read.get(), 2);
    let _ = crate::i18n::error_toast(&ui, &molt_core::MoltError::ShareGone);
    assert_eq!(read.get(), 2, "no other refusal does");
}

/// The answer about one republic's wiki never lands in another's.
#[test]
fn a_late_wiki_answer_finds_its_own_wiki_only() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let weak = ui.as_weak();
    ui.global::<WikiState>().set_ws_id("a".into());
    let asked = crate::wiki_bridge::wiki_of(&weak);
    assert!(crate::wiki_bridge::still(&weak, &asked).is_some());
    ui.global::<WikiState>().set_ws_id("b".into());
    assert!(crate::wiki_bridge::still(&weak, &asked).is_none());
}

/// Every dialog about a republic closes when another is on screen.
#[test]
fn a_dialog_never_outlives_its_republic() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    for (to, by_member) in [(&t.two, false), (&t.one, true)] {
        t.ui.set_org_charter_modal_open(true);
        t.ui.set_files_export_open(true);
        t.ui.set_files_export_dir("~/shared-with-one".into());
        t.ui.set_mem_export_open(true);
        t.ui.set_mem_export_dir("~/shared-with-one".into());
        t.ui.set_mp_desc_open(true);
        t.ui.set_mp_desc_draft("begun".into());
        let picker = t.ui.get_pick_seq();
        assert!(crate::app::picked_for(&t.ui.as_weak(), picker).is_some());
        // the same republic read again closes nothing
        t.show(&rt);
        assert!(t.ui.get_org_charter_modal_open() && t.ui.get_files_export_open());
        t.switch(&rt, to, by_member);
        assert_eq!(t.ui.get_toast_text(), t.ui.global::<Strings>().get_toast_republic_changed());
        assert_eq!(t.ui.get_org_charter_modal_open(), to == &t.one, "only on return");
        assert!(!t.ui.get_mp_desc_open());
        assert!(!t.ui.get_files_export_open() && !t.ui.get_mem_export_open());
        assert_eq!((t.ui.get_files_export_dir().as_str(), t.ui.get_mem_export_dir().as_str()), ("", ""));
        assert!(crate::app::picked_for(&t.ui.as_weak(), picker).is_none(), "a late folder finds no dialog");
        assert!(!t.ui.invoke_leave_republic(), "nothing typed is left");
    }
    t.ui.set_mp_desc_open(true);
    t.ui.set_mp_desc_draft("begun".into());
    assert!(t.ui.invoke_leave_republic(), "typed text is told");
}

/// A dialog added to the window says which it is: about a republic, closed
/// by `leave-republic`, or named here.
#[test]
fn every_dialog_is_closed_or_named_as_the_nodes_own() {
    let src = include_str!("../../../../molt-ui-window/ui/app.slint");
    let cut = |from: &str, to: &str| {
        let s = &src[src.find(from).expect(from)..];
        s[..s.find(to).expect(to)].to_string()
    };
    let open = cut("any-modal-open: ", ";");
    let leave = cut("public function leave-republic()", "return root.left-text;");
    // the node's own, the start screens', or closed by their pane's own switch
    let others = [
        "confirm-quit-open", "confirm-leave-open", "confirm-leave-join-open", "confirm-abort-ritual-open", "confirm-delete-open",
        "tor-reset-confirm-open", "backup-modal-open", "bk-restore-open", "ws-dir-modal-open", "decrypt-modal-open",
        "relay-clearnet-modal-open", "skill-open", "wiki-model-modal-open", "cfg-s3-pt-url", "wizard-log-open", "purse-stage",
        "Consulate.", "Customers.", "Bots.", "Diplomacy.", "ExtFiles.", "vt-seal-open", "vt-grant-open", "modal-level",
    ];
    let mut seen = 0;
    for line in open.split("||") {
        let line = line.split("any-modal-open: ").last().expect("a term").trim().trim_start_matches('(');
        let name = line.split([' ', ')', ';']).next().expect("a name");
        let bare = name.trim_start_matches("root.");
        seen += 1;
        if others.iter().any(|o| bare.starts_with(o)) {
            continue;
        }
        let closes = leave.contains(&format!("        {name} = ")) || (bare == "recover-link-open" && leave.contains("close-recover-link()"));
        assert!(closes, "{name} stays open over a switch");
    }
    assert!(seen > 40, "the scan found {seen}");
}

#[test]
fn a_chat_line_and_its_quote_wait_in_their_own_channel() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let field = |ui: &AppWindow| (ui.get_chat_draft().to_string(), ui.get_chat_quote().to_string());
    let begun = ("for one".to_string(), "0a".to_string());
    for by_member in [false, true] {
        t.ui.set_chat_draft("for one".into());
        t.ui.set_chat_quote("0a".into());
        // a push of the same republic leaves it alone
        t.show(&rt);
        assert_eq!(field(&t.ui), begun);
        t.switch(&rt, &t.two, by_member);
        assert_eq!(field(&t.ui), Default::default(), "by the member: {by_member}");
        t.ui.set_chat_draft("for two".into());
        t.switch(&rt, &t.one, by_member);
        assert_eq!(field(&t.ui), begun, "back again");
        t.switch(&rt, &t.two, by_member);
        assert_eq!(t.ui.get_chat_draft(), "for two");
        t.ui.set_chat_draft("".into());
        t.switch(&rt, &t.one, by_member);
    }
    t.ui.invoke_select_channel("topic:plan".into());
    assert_eq!(field(&t.ui), Default::default(), "another channel");
    t.ui.invoke_select_channel("group".into());
    assert_eq!(field(&t.ui), begun);
}

#[test]
fn a_refused_line_goes_back_to_its_own_field() {
    use crate::actions::chat::{give_back, take_place, typed};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let at = (t.one.clone(), t.ui.get_selected_channel().to_string());
    t.ui.set_chat_draft("sent".into());
    let sent = typed(&t.ui);
    t.ui.set_chat_draft("".into());
    give_back(&t.ui, &t.cx.chat_ui, at.clone(), sent.clone());
    assert_eq!(t.ui.get_chat_draft(), "sent");
    t.ui.set_chat_draft("typed since".into());
    give_back(&t.ui, &t.cx.chat_ui, at.clone(), sent.clone());
    assert_eq!(t.ui.get_chat_draft(), "sent\ntyped since");
    // the answer comes after the switch
    t.ui.set_chat_draft("".into());
    t.switch(&rt, &t.two, false);
    give_back(&t.ui, &t.cx.chat_ui, at, sent);
    assert_eq!(t.ui.get_chat_draft(), "", "nothing of it here");
    t.switch(&rt, &t.one, false);
    take_place(&t.ui, &t.cx.chat_ui);
    assert_eq!(t.ui.get_chat_draft(), "sent");
}

/// Shared, it leaves for the republic's members.
#[test]
fn a_shared_support_dump_belongs_to_the_republic_on_screen() {
    let dump = |share| Command::SupportDump { days: 2, share };
    assert!(crate::node::of_node(&dump(false)));
    assert!(!crate::node::of_node(&dump(true)));
}

type Wiki = (Rc<RefCell<crate::wiki::Wiki>>, Rc<RefCell<crate::wiki_bridge::FaceState>>);

impl Two {
    fn stored(&self, rt: &tokio::runtime::Runtime) -> String {
        match rt.block_on(self.w.execute(Command::WikiDraftLoad)).expect("a draft") {
            Reply::WikiDraft { draft } => draft,
            other => panic!("{other:?}"),
        }
    }

    /// What the load does on the event loop, which no test drains.
    fn draft_lands(&self, rt: &tokio::runtime::Runtime) {
        // a save on its way would run first
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(200)));
        let stored = self.stored(rt);
        self.ui.global::<WikiState>().invoke_draft_loaded(stored.into());
    }

    /// The approved page `a.md`, the same in both.
    fn base_lands(&self) {
        let g = self.ui.global::<WikiState>();
        g.set_base_docs(ModelRc::new(VecModel::from(vec![WikiBase { path: "a.md".into(), content: "# A\n".into(), loaded: true }])));
        g.set_base_rev(1);
        g.set_base_count(1);
        g.invoke_base_arrived();
    }

    fn edit(&self, wiki: &Wiki, text: &str) {
        let g = self.ui.global::<WikiState>();
        let id = g.get_nav_rows().iter().find(|r| r.label == "a.md").expect("the page").id;
        g.invoke_nav_open(id);
        if !g.get_editing() {
            g.invoke_edit_toggle();
        }
        g.invoke_edited(text.into());
        assert!(wiki.0.borrow().to_draft().contains(text));
    }
}

/// Entering a republic saves nothing over its stored wiki draft, and what was
/// typed last in the one left is there again.
#[test]
fn a_switch_never_costs_a_wiki_draft() {
    for by_member in [false, true] {
        let rt = rt();
        let _guard = rt.enter();
        let t = two(&rt);
        t.open(&rt, &t.two);
        rt.block_on(t.w.execute(Command::WikiDraftSave { draft: "two's own".into() })).expect("stored");
        t.open(&rt, &t.one);
        let wiki = wire_wiki(&t.ui);
        crate::wiki_bridge::wire_wiki_draft(&t.ui, &t.cx);
        t.ui.global::<WikiState>().set_ws_id("".into());
        t.show(&rt);
        t.draft_lands(&rt);
        t.base_lands();
        t.edit(&wiki, "saved text");
        t.ui.global::<WikiState>().invoke_flush_draft();
        // the window of the autosave is over, as after two seconds of rest
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        t.switch(&rt, &t.two, by_member);
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(300)));
        assert_eq!(t.stored(&rt), "two's own", "by the member: {by_member}");
        t.draft_lands(&rt);

        t.switch(&rt, &t.one, by_member);
        t.draft_lands(&rt);
        t.base_lands();
        t.edit(&wiki, "typed last");
        t.switch(&rt, &t.two, by_member);
        t.draft_lands(&rt);
        assert!(!wiki.0.borrow().to_draft().contains("typed last"));
        assert_eq!(t.stored(&rt), "two's own");
        t.switch(&rt, &t.one, by_member);
        // before the base is read: the edit stays one, no new page
        t.draft_lands(&rt);
        t.base_lands();
        let model = wiki.0.borrow();
        assert!(model.to_draft().contains("typed last"), "by the member: {by_member}");
        assert_eq!(model.changeset_counts().added, 0);
    }
}

/// An edit brought back after another operator's switch is on the disk once
/// the member leaves, whatever the other wiki saved in between.
#[test]
fn a_wiki_edit_brought_back_is_stored_when_the_member_leaves() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let wiki = wire_wiki(&t.ui);
    crate::wiki_bridge::wire_wiki_draft(&t.ui, &t.cx);
    t.ui.global::<WikiState>().set_ws_id("".into());
    t.show(&rt);
    t.draft_lands(&rt);
    t.base_lands();
    t.edit(&wiki, "typed last");

    t.switch(&rt, &t.two, false);
    t.draft_lands(&rt);
    t.base_lands();
    for n in 0..20 {
        t.edit(&wiki, &format!("two's edit {n}"));
    }
    t.ui.global::<WikiState>().invoke_flush_draft();
    let saved_at = wiki.0.borrow().generation();

    t.switch(&rt, &t.one, false);
    t.draft_lands(&rt);
    t.base_lands();
    assert!(!t.stored(&rt).contains("typed last"), "in memory alone so far");
    // clicks that change no text
    assert!(wiki.0.borrow().generation() < saved_at);
    while wiki.0.borrow().generation() < saved_at {
        wiki.0.borrow_mut().touch();
    }
    t.switch(&rt, &t.two, true);
    t.open(&rt, &t.one);
    assert!(t.stored(&rt).contains("typed last"));
}

/// What the engine has not confirmed stays in memory; what it has does not.
#[test]
fn a_wiki_draft_is_kept_until_its_own_save_is_confirmed() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let wiki = wire_wiki(&t.ui);
    let g = t.ui.global::<WikiState>();
    let back = |stored: &str| {
        g.set_ws_id("b".into());
        g.invoke_workspace_changed();
        g.invoke_draft_loaded("".into());
        g.set_ws_id("a".into());
        g.invoke_workspace_changed();
        g.invoke_draft_loaded(stored.into());
        t.base_lands();
        wiki.0.borrow().to_draft()
    };
    back("");
    t.edit(&wiki, "first");
    g.invoke_flush_draft();
    let first = wiki.0.borrow().to_draft();
    t.edit(&wiki, "second");
    g.invoke_flush_draft();
    let second = wiki.0.borrow().to_draft();
    // the older save's answer says nothing about the newer
    g.invoke_draft_stored("a".into(), first.as_str().into());
    assert!(back(&first).contains("second"));
    g.invoke_flush_draft();
    g.invoke_draft_stored("a".into(), wiki.0.borrow().to_draft().into());
    g.invoke_draft_stored("a".into(), second.into());
    assert!(!back(&first).contains("second"), "stored: the store has the word");
}

/// Two wikis with the same revision and number of pages.
#[test]
fn a_republic_entered_reads_its_own_wiki_base() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let _wiki = wire_wiki(&t.ui);
    let g = t.ui.global::<WikiState>();
    let asked = Rc::new(std::cell::Cell::new(0));
    let n = asked.clone();
    g.on_base_changed(move || n.set(n.get() + 1));
    for (to, by_member) in [(&t.two, false), (&t.one, true)] {
        g.set_base_docs(ModelRc::new(VecModel::from(vec![WikiBase { path: "left.md".into(), ..Default::default() }])));
        asked.set(0);
        t.show(&rt);
        assert_eq!(asked.get(), 0, "the same revision is not read again");
        t.switch(&rt, to, by_member);
        assert_eq!(asked.get(), 1);
        assert_eq!(g.get_base_docs().row_count(), 0, "no page of the one left");
    }
}

#[test]
fn switch_keeps_the_seal_only_until_discard_or_success() {
    use crate::actions::vault::{seal_opened, seal_issued, seal_settled};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let ui = &t.ui;
    ui.set_vt_seal_open(true);
    seal_opened(ui);
    ui.set_vt_seal_name("first".into());
    ui.set_vt_seal_kind("note".into());
    ui.set_vt_seal_text("draft one".into());
    t.switch(&rt, &t.two, false);
    assert!(!ui.get_vt_seal_open() && ui.get_vt_seal_text().is_empty());
    assert_eq!(ui.get_vt_seal_kind(), "text");
    ui.set_vt_seal_open(true);
    seal_opened(ui);
    ui.set_vt_seal_name("second".into());
    ui.set_vt_seal_text("draft two".into());
    t.switch(&rt, &t.one, false);
    assert!(ui.get_vt_seal_open() && ui.get_vt_seal_text() == "draft one");
    assert_eq!((ui.get_vt_seal_name().as_str(), ui.get_vt_seal_kind().as_str()), ("first", "note"));
    let out = seal_issued(ui).expect("sent");
    seal_settled(ui, &out, Ok(Reply::Ack));
    t.switch(&rt, &t.two, true);
    assert!(ui.get_vt_seal_open() && ui.get_vt_seal_text() == "draft two");
    ui.set_vt_seal_text("".into());
    ui.set_vt_seal_open(false);
    for id in [&t.one, &t.two] {
        t.switch(&rt, id, false);
        assert!(!ui.get_vt_seal_open() && ui.get_vt_seal_text().is_empty());
    }
}

#[test]
fn switch_keeps_the_member_description_with_its_republic() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    t.ui.set_mp_desc_open(true);
    t.ui.set_mp_desc_draft("first".into());
    t.ui.set_mp_member("seat".into());
    t.ui.set_mp_desc_was("before".into());
    t.switch(&rt, &t.two, false);
    assert!(!t.ui.get_mp_desc_open() && t.ui.get_mp_desc_draft().is_empty());
    t.ui.set_mp_desc_open(true);
    t.ui.set_mp_desc_draft("second".into());
    t.switch(&rt, &t.one, false);
    assert!(t.ui.get_mp_desc_open());
    assert_eq!(t.ui.get_mp_desc_draft(), "first");
    assert_eq!(t.ui.get_mp_member(), "seat");
    assert_eq!(t.ui.get_mp_desc_was(), "before");
    t.ui.set_mp_desc_open(false);
    t.switch(&rt, &t.two, false);
    assert_eq!(t.ui.get_mp_desc_draft(), "second");
    t.switch(&rt, &t.one, false);
    assert!(!t.ui.get_mp_desc_open());
}

#[test]
fn switch_keeps_relay_rows_and_the_unfinished_address() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    crate::actions::relays::wire(&t.ui, &t.cx);
    t.ui.invoke_relays_draft_seed();
    t.ui.set_org_relays_modal_open(true);
    t.ui.invoke_relays_draft_add("ws://127.0.0.1:9201".into());
    let rows = t.ui.get_org_relays_draft();
    assert!(rows.contains("9201"));
    t.ui.set_org_relay_add_draft("ws://127.".into());
    t.switch(&rt, &t.two, false);
    assert!(!t.ui.get_org_relays_modal_open());
    t.ui.invoke_relays_draft_seed();
    t.switch(&rt, &t.one, false);
    assert!(t.ui.get_org_relays_modal_open());
    assert_eq!(t.ui.get_org_relays_draft(), rows);
    assert!(t.ui.get_org_relays_draft_rows().iter().any(|r| r.contains("9201")));
    assert_eq!(t.ui.get_org_relay_add_draft(), "ws://127.");
}

impl Two {
    fn reopen_unseen(&self, rt: &tokio::runtime::Runtime) {
        rt.block_on(self.w.execute(Command::CloseWorkspace)).expect("closed");
        self.open(rt, &self.one);
        self.show(rt);
    }
}

#[test]
fn switch_rejects_an_old_wiki_answer_after_an_unseen_close() {
    use crate::wiki_bridge::{wiki_of, still};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let weak = t.ui.as_weak();
    let old = wiki_of(&weak);
    t.show(&rt);
    assert!(still(&weak, &old).is_some());
    t.reopen_unseen(&rt);
    assert!(still(&weak, &old).is_none());
    assert!(still(&weak, &wiki_of(&weak)).is_some());
}

#[test]
fn switch_rejects_an_old_vault_answer_after_an_unseen_close() {
    use crate::actions::vault::{asked, land_read};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let old = asked(&t.ui);
    t.reopen_unseen(&rt);
    let answer = || Ok(Reply::VaultPending { secret_id: "s".into(), have: 1, need: 2 });
    land_read(&t.ui, &old, answer());
    assert_eq!(t.ui.get_vault_unsealed().row_count(), 0);
    land_read(&t.ui, &asked(&t.ui), answer());
    assert_eq!(t.ui.get_vault_unsealed().row_count(), 1);
}

#[test]
fn switch_rejects_an_old_bundle_after_an_unseen_close() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let (old, _) = rt.block_on(gather_surfaces(&t.w, &t.cx.chat_ui)).expect("a bundle");
    t.reopen_unseen(&rt);
    assert!(!t.cx.chat_ui.lock().expect("state").is_current(old));
}

#[test]
fn switch_rejects_an_old_consulate_read_after_an_unseen_close() {
    use crate::actions::consulate as pane;
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let old = pane::ask();
    t.reopen_unseen(&rt);
    let view = || crate::consulate::Views { list: Some(super::super::consulate::list(vec![], 0, 1)), ..Default::default() };
    pane::land(&t.ui, &old, view());
    assert!(pane::with(|st| st.list.is_none()));
    pane::land(&t.ui, &pane::ask(), view());
    assert!(pane::with(|st| st.list.is_some()));
}

#[test]
fn switch_restores_the_name_and_charter_only_over_their_own_cards() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    t.ui.set_org_name_modal_open(true);
    t.ui.set_org_name_draft("new name".into());
    t.switch(&rt, &t.two, false);
    assert!(!t.ui.get_org_name_modal_open());
    t.ui.set_org_charter_modal_open(true);
    t.ui.set_org_charter_draft("new charter".into());
    t.open(&rt, &t.one);
    t.session_lands(&rt);
    assert!(!t.ui.get_org_name_modal_open() && !t.ui.get_org_charter_modal_open());
    t.show(&rt);
    assert!(t.ui.get_org_name_modal_open());
    assert_eq!(t.ui.get_org_name_draft(), "new name");
    t.switch(&rt, &t.two, false);
    assert!(t.ui.get_org_charter_modal_open());
    assert_eq!(t.ui.get_org_charter_draft(), "new charter");
}

#[test]
fn switch_a_late_success_closes_only_the_restored_unchanged_seal() {
    use crate::actions::vault::{seal_opened, seal_issued, seal_result};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    for edited in [false, true] {
        t.ui.set_vt_seal_open(true);
        seal_opened(&t.ui);
        t.ui.set_vt_seal_name("label".into());
        t.ui.set_vt_seal_text("draft".into());
        let old = seal_issued(&t.ui).expect("sent");
        t.reopen_unseen(&rt);
        assert!(t.ui.get_vt_seal_open() && !t.ui.get_vt_seal_busy());
        if edited {
            t.ui.set_vt_seal_text("changed".into());
        }
        t.ui.invoke_clear_toast();
        seal_result(&t.ui, &t.cx, &old, Ok(Reply::Ack));
        assert_eq!(t.ui.get_vt_seal_open(), edited);
        assert!(t.ui.get_toast_text().is_empty());
        t.reopen_unseen(&rt);
        assert!(t.ui.get_vt_seal_text() == if edited { "changed" } else { "" });
    }
}

#[test]
fn switch_releases_waits_when_their_answers_can_no_longer_land() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let old = t.cx.reply_target();
    let purse = t.ui.global::<crate::Purse>();
    purse.set_submitting(true);
    crate::actions::board::with(|st| st.sending = Some(Vec::new()));
    t.show(&rt);
    assert!(old.upgrade().is_some() && purse.get_submitting());
    t.reopen_unseen(&rt);
    assert!(old.upgrade().is_none());
    assert!(!purse.get_submitting());
    assert!(crate::actions::board::with(|st| st.sending.is_none()));
}

#[test]
fn switch_does_not_let_an_older_session_roll_back_the_opening() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let old = rt.block_on(session(&t.w));
    t.reopen_unseen(&rt);
    let current = t.cx.reply_target();
    apply_session(&t.ui, &old, false, &t.cx.chat_ui);
    assert!(current.upgrade().is_some());
}

#[test]
fn switch_forgets_only_the_seal_accepted_while_away() {
    use crate::actions::vault::{seal_opened, seal_issued, seal_result};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    for edited in [false, true] {
        t.ui.set_vt_seal_open(true);
        seal_opened(&t.ui);
        t.ui.set_vt_seal_name("label".into());
        t.ui.set_vt_seal_text("first".into());
        let out = seal_issued(&t.ui).expect("sent");
        if edited {
            t.ui.set_vt_seal_text("second".into());
        }
        t.switch(&rt, &t.two, false);
        seal_result(&t.ui, &t.cx, &out, Ok(Reply::Ack));
        t.switch(&rt, &t.one, false);
        assert_eq!(t.ui.get_vt_seal_open(), edited);
        assert!(t.ui.get_vt_seal_text() == if edited { "second" } else { "" });
    }
}

#[test]
fn review_a_refused_chat_line_returns_after_reopening_without_an_old_toast() {
    use crate::actions::chat::{refused, typed};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let at = (t.one.clone(), t.ui.get_selected_channel().to_string());
    let target = crate::node::Opening::of(&t.ui);
    t.ui.set_chat_draft("first".into());
    t.ui.set_chat_quote("quoted".into());
    let sent = typed(&t.ui);
    t.ui.set_chat_draft("".into());
    t.ui.set_chat_quote("".into());
    t.reopen_unseen(&rt);
    t.ui.set_chat_draft("next".into());
    t.ui.invoke_clear_toast();
    refused(&t.ui, &target, &t.cx.chat_ui, at, sent, &molt_core::MoltError::OtherWorkspace);
    assert_eq!(t.ui.get_chat_draft(), "first\nnext");
    assert_eq!(t.ui.get_chat_quote(), "quoted");
    assert!(t.ui.get_toast_text().is_empty());
}

#[test]
fn review_an_older_read_cannot_reopen_a_closed_republic() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let old = rt.block_on(session(&t.w));
    rt.block_on(t.w.execute(Command::CloseWorkspace)).expect("closed");
    t.session_lands(&rt);
    apply_session(&t.ui, &old, false, &t.cx.chat_ui);
    assert!(t.ui.global::<WikiState>().get_ws_id().is_empty());
}

#[cfg(feature = "live-preview")]
#[test]
fn switch_old_cards_cannot_replace_the_kept_seal() {
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let ui = &t.ui;
    ui.set_vt_seal_open(true);
    crate::actions::vault::seal_opened(ui);
    ui.set_vt_seal_text("first".into());
    t.open(&rt, &t.two);
    t.session_lands(&rt);
    assert_eq!(crate::node::shown(ui), t.one);
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    ui.set_selected_surface("vault".into());
    ui.set_selected_view("secrets".into());
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "vault".into(), ..Default::default() }])));
    ui.set_vault_real(true);
    let _shown = show_headless(ui);
    targets_settled();
    let button = i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "VaultPane::vt-seal-btn")
        .next().expect("seal button");
    click(ui, &button);
    assert!(!ui.get_vt_seal_open());
    t.show(&rt);
    t.switch(&rt, &t.one, false);
    assert!(ui.get_vt_seal_open() && ui.get_vt_seal_text() == "first");
}

#[test]
fn review_a_seal_accepted_before_the_cards_return_stays_gone() {
    use crate::actions::vault::{seal_opened, seal_issued, seal_result};
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    t.ui.set_vt_seal_open(true);
    seal_opened(&t.ui);
    t.ui.set_vt_seal_text("first".into());
    let sent = seal_issued(&t.ui).expect("sent");
    t.switch(&rt, &t.two, false);
    t.open(&rt, &t.one);
    t.session_lands(&rt);
    seal_result(&t.ui, &t.cx, &sent, Ok(Reply::Ack));
    t.show(&rt);
    assert!(!t.ui.get_vt_seal_open() && t.ui.get_vt_seal_text().is_empty());
}

#[test]
fn review_relay_edits_apply_to_the_present_pool() {
    use crate::actions::workspace::Draft;
    let rt = rt();
    let _guard = rt.enter();
    let t = two(&rt);
    let ui = &t.ui;
    crate::actions::relays::wire(ui, &t.cx);
    let pool = |ports: &[u16]| {
        let rows: Vec<_> = ports.iter().map(|p| format!("ws://127.0.0.1:{p}")).collect();
        ui.set_org_relays_joined(rows.join(" ").into());
        ui.set_org_relays(ModelRc::new(VecModel::from(rows.into_iter().map(slint::SharedString::from).collect::<Vec<_>>())));
    };
    pool(&[9101, 9102, 9105]);
    ui.invoke_relays_draft_seed();
    ui.set_org_relays_modal_open(true);
    ui.invoke_relays_draft_remove(0);
    ui.invoke_relays_draft_add("ws://127.0.0.1:9103".into());
    let draft = Draft::capture(ui).expect("pool");
    ui.invoke_leave_republic();
    pool(&[9101, 9102, 9104]);
    draft.restore(ui);
    let rows = ui.get_org_relays_draft();
    assert!(rows.contains("9104") && rows.contains("9102") && rows.contains("9103"));
    assert!(!rows.contains("9101") && !rows.contains("9105"));
    assert!(ui.get_org_relays_draft_overlap());
}
