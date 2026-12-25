// SPDX-License-Identifier: GPL-3.0-or-later
//! The wake's window wiring: toasts under the applied `wake_on`, the
//! Agent tab (settings, test wake, wake lines), the skill.

use super::*;
use crate::actions::wake::{with_notices, NoticeUi};

pub(super) struct Node {
    pub(super) w: WalletHandle,
    pub(super) ui: AppWindow,
    last: Arc<Mutex<Option<SessionSettings>>>,
    chat_ui: Arc<Mutex<ChatUiState>>,
}

impl Node {
    pub(super) fn mirror(&self, rt: &tokio::runtime::Runtime) {
        rt.block_on(mirror(&self.w, &self.ui, &self.last, &self.chat_ui));
    }

    pub(super) fn ctx(&self, rt: &tokio::runtime::Runtime) -> Ctx {
        Ctx {
            rt: rt.handle().clone(),
            wallet: self.w.clone().into(),
            weak: self.ui.as_weak(),
            last_settings: self.last.clone(),
            chat_ui: self.chat_ui.clone(),
        }
    }
}

/// A 1-of-2 republic as seat `a`, opened and mirrored once.
pub(super) fn wake_node(root: &std::path::Path, rt: &tokio::runtime::Runtime) -> Node {
    super::consulate::backend();
    drop(chain_workspace_with(root, 1, &["a", "b"], false, &[], false).0);
    let (w, _) = node_with_chat(root);
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let node = Node {
        w,
        ui,
        last: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    rt.block_on(async {
        let id = molt_storage::scan_workspaces(root)
            .first()
            .map(|e| e.info().id)
            .expect("the workspace is on disk");
        node.w.execute(Command::OpenWorkspace { id }).await.expect("opens");
    });
    node.mirror(rt);
    node
}

/// Toasts follow the APPLIED `wake_on` from the session push.
#[test]
fn notices_follow_the_applied_wake_on() {
    i_slint_backend_testing::init_no_event_loop();
    with_notices(|st| *st = NoticeUi::default());
    let ui = AppWindow::new().expect("headless window");
    let chat_ui = Arc::new(Mutex::new(ChatUiState::default()));
    let mut sv = SessionView::default();
    sv.settings.wake_on = vec!["vote_pending".to_string()];
    apply_session(&ui, &sv, true, &chat_ui);
    ui.set_node_member("a".into());
    let applied = molt_core::Event::Applied { id: molt_core::ProposalId(1), surface: Surface::Quests };
    crate::actions::wake::notice_event(&ui, &applied);
    let take = || with_notices(|st| st.notices.take(&crate::i18n::Lexicon::en(), "poked"));
    assert_eq!(take(), None, "board is switched off");
    let proposed = molt_core::Event::Proposed { id: molt_core::ProposalId(2), surface: Surface::Quests, external: false, by: "b".into() };
    crate::actions::wake::notice_event(&ui, &proposed);
    assert_eq!(take().as_deref(), Some("Vote waiting"));
    let all = molt_core::wake::WAKE_REASONS.iter().map(|r| (*r).to_string()).collect();
    sv.settings.wake_on = all;
    apply_session(&ui, &sv, true, &chat_ui);
}

/// The skill modal shows the one MCP text (§6.2).
#[test]
fn the_skill_modal_shows_the_mcp_skill() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    i_slint_backend_testing::init_no_event_loop();
    let (w, _) = node_with_chat(tmp.path());
    let ui = AppWindow::new().expect("headless window");
    let ctx = Ctx {
        rt: rt.handle().clone(),
        wallet: w.into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    };
    crate::actions::wake::wire(&ui, &ctx);
    let shown = ui.get_skill_text().to_string();
    assert_eq!(shown, molt_mcp::fill_wake_skill(molt_mcp::WAKE_SKILL, 0, ""));
    assert!(!shown.contains("{{"), "no placeholder reaches the modal");

    // the UI language picks the text, the live config fills it
    let mut sv = molt_core::SessionView::default();
    sv.settings.mcp_port = 4711;
    sv.config_path = "/srv/molt/config.toml".to_string();
    let en = crate::actions::wake::skill_text(0, &sv);
    let de = crate::actions::wake::skill_text(1, &sv);
    assert!(en.starts_with("---\nname: moltrepublic-wake-script\n") && en.contains("# Build a wake script"));
    assert!(de.contains("# Weckskript für MoltRepublic bauen"));
    for text in [&en, &de] {
        assert!(text.contains("http://localhost:4711/mcp") && text.contains("/srv/molt/config.toml"));
        assert!(!text.contains("{{") && !text.contains('\u{2014}'));
    }
}

#[test]
fn the_wake_group_reads_into_the_settings_draft() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let stored = SessionSettings::default();
    apply_settings_fields(&ui, &stored);
    assert!(ui.get_cfg_wake_on_board() && ui.get_cfg_wake_on_wait());
    assert_eq!(read_settings_draft(&ui, &stored).wake_on, molt_core::default_wake_on(), "a save keeps all four");
    let outside = SessionSettings {
        wake_on: molt_core::wake::WAKE_REASONS.map(str::to_string).to_vec(),
        wake_external_min_interval_secs: 60,
        wake_external_daily_max: 3,
        ..SessionSettings::default()
    };
    let d = read_settings_draft(&ui, &outside);
    assert_ne!(d.wake_on, outside.wake_on, "the box is what counts");
    apply_settings_fields(&ui, &outside);
    let d = read_settings_draft(&ui, &stored);
    assert_eq!(d.wake_on, outside.wake_on);
    assert_eq!((d.wake_external_min_interval_secs, d.wake_external_daily_max), (60, 3));
    ui.set_cfg_wake_external_rest("999999".into());
    ui.set_cfg_wake_external_daily("x".into());
    let d = read_settings_draft(&ui, &stored);
    assert_eq!((d.wake_external_min_interval_secs, d.wake_external_daily_max), (molt_core::WAKE_MIN_INTERVAL_MAX, 24), "clamped, and not a number keeps it");
    apply_settings_fields(&ui, &stored);
    assert!(!ui.get_cfg_wake_on_external(), "off by default");
    assert_eq!(ui.get_cfg_wake_rest().as_str(), "300");
    ui.set_cfg_wake_on_board(false);
    ui.set_cfg_wake_rest("90".into());
    let d = read_settings_draft(&ui, &stored);
    assert_eq!(d.wake_on, ["poked", "vote_pending", "wait_due"]);
    assert_eq!(d.wake_min_interval_secs, 90);
    let only = SessionSettings { wake_on: vec!["wait_due".to_string()], ..SessionSettings::default() };
    apply_settings_fields(&ui, &only);
    assert!(!ui.get_cfg_wake_on_board() && ui.get_cfg_wake_on_wait());
    ui.set_cfg_wake_rest("x".into());
    assert_eq!(read_settings_draft(&ui, &stored).wake_min_interval_secs, 300, "not a number keeps it");
    assert_eq!(ui.get_cfg_wake_timeout().as_str(), "600");
    assert!(ui.get_cfg_wake_chat_lines());
    ui.set_cfg_wake_timeout("45".into());
    ui.set_cfg_wake_chat_lines(false);
    let d = read_settings_draft(&ui, &stored);
    assert_eq!((d.wake_timeout_secs, d.wake_chat_lines), (45, false));
    ui.set_cfg_wake_timeout("0".into());
    assert_eq!(read_settings_draft(&ui, &stored).wake_timeout_secs, 1, "clamped");
}

/// A test wake's two lines reach the group chat through the real mirror;
/// the control beside them switches both off, past lines included.
#[test]
fn a_test_wake_shows_in_the_chat_until_it_is_switched_off() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = wake_node(tmp.path(), &rt);
    crate::actions::wake::wire(&node.ui, &node.ctx(&rt));
    let wake_rows = |node: &Node| -> Vec<String> {
        surface_tab(&node.ui, "chat")
            .map(|s| s.log.iter().filter(|l| l.wake).map(|l| l.text.to_string()).collect())
            .unwrap_or_default()
    };
    let until = |what: &str, done: &dyn Fn(&Node) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            // the session apply rides the event loop the headless backend
            // never drains: run it directly, like `mirror` does the surfaces
            let sv = rt.block_on(async {
                match node.w.execute(Command::ReadSession).await.expect("session") {
                    Reply::Session(s) => *s,
                    other => panic!("{other:?}"),
                }
            });
            apply_session(&node.ui, &sv, true, &node.chat_ui);
            node.mirror(&rt);
            if done(&node) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    assert!(wake_rows(&node).is_empty());
    // the draft, never saved
    node.ui.invoke_wake_test("exit 4".into());
    until("the test wake ends", &|n| n.ui.get_wake_test_result().as_str() == "exit 4");
    assert_eq!(wake_rows(&node), ["wake: test", "wake: exit 4"]);
    assert!(node.ui.get_cfg_wake_chat_lines());

    node.ui.invoke_wake_lines_hide();
    until("the switch lands", &|n| !n.ui.get_cfg_wake_chat_lines());
    assert!(wake_rows(&node).is_empty(), "past lines are hidden too");
    let stored = rt.block_on(async {
        match node.w.execute(Command::ReadSession).await.expect("session") {
            Reply::Session(s) => s.settings,
            other => panic!("{other:?}"),
        }
    });
    assert!(!stored.wake_chat_lines);
    assert_eq!(stored.poke_wake_command, "", "the test stored no command");
}

/// English and German carry the same script: same lists, same limits.
#[test]
fn the_german_skill_carries_the_same_script() {
    let lists = |text: &str| -> Vec<String> {
        ["READ_TOOLS=(", "WRITE_TOOLS=(", "TIMEOUT=\"", "flock -w "]
            .iter()
            .map(|key| {
                let at = text.find(key).expect("in the script");
                let rest = &text[at..];
                // a list spans lines up to its `)`
                let end = if key.ends_with('(') { rest.find(')') } else { rest.find(['|', '#', '\n']) }.expect("ends");
                rest[..end].split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect()
    };
    let (en, de) = (crate::i18n::wake_skill(0), crate::i18n::wake_skill(1));
    let (en, de) = (lists(en), lists(de));
    assert_eq!(en, de, "the tool lists, the timeout, the lock wait");
    assert_eq!((en[2].as_str(), en[3].as_str()), ("TIMEOUT=\"8m\"", "flock -w 60 9"));
}
