// SPDX-License-Identifier: GPL-3.0-or-later
//! Another republic opens (an agent over MCP does it) while the old one's
//! cards are still on screen: a button there never acts in the new one.

use super::*;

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
    i_slint_backend_testing::init_no_event_loop();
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
    crate::actions::org::wire(&ui, &cx);
    crate::actions::chat::wire(&ui, &cx);
    let t = Two { _tmp: tmp, w, ui, cx, one, two, vote };
    t.show(rt);
    t
}

impl Two {
    /// What the mirror does after a change.
    fn show(&self, rt: &tokio::runtime::Runtime) {
        rt.block_on(mirror(&self.w, &self.ui, &self.cx.last_settings, &self.cx.chat_ui));
        self.session_lands(rt);
        let b = rt.block_on(gather_surfaces(&self.w, &self.cx.chat_ui)).expect("a bundle").1;
        apply_surfaces(&self.ui, &b);
    }

    /// Only the session has reached the window.
    fn session_lands(&self, rt: &tokio::runtime::Runtime) {
        let sv = rt.block_on(session(&self.w));
        self.cx.chat_ui.lock().expect("the chat state").enter_workspace(&sv.active_workspace);
        apply_session(&self.ui, &sv, false, &self.cx.chat_ui);
    }

    fn open(&self, rt: &tokio::runtime::Runtime, id: &str) {
        rt.block_on(self.w.execute(Command::OpenWorkspace { id: id.to_string() })).expect("opened");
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
