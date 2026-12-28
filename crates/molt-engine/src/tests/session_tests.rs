// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared session state: navigation, settings, view selection and
//! the GUI's published rendering claim.

use super::support::*;
use crate::*;
use molt_core::{Screen, SessionSettings};

/// `gui_over_mcp.md` steps 1+4, the engine half: the window's publish
/// is readable back verbatim, an action without a window is REFUSED
/// (nothing could perform it — a silent ack would read as "clicked"),
/// and with a window it is announced on the event stream the live
/// mirror consumes.
#[test]
fn the_ui_snapshot_roundtrips_and_actions_are_announced() {
    let mut st = plain_state();
    let mut ev = st.subscribe_events();
    // no window yet: read answers None, an action refuses honestly
    assert!(matches!(
        st.handle(Command::ReadUiState),
        Ok(Reply::UiState { snapshot: None })
    ));
    assert!(st
        .cmd_ui_action(molt_core::UiAction {
            verb: "select_view".to_string(),
            args: serde_json::json!({ "surface": "chat", "view": "today" }),
        })
        .is_err());
    // the window publishes; the claim reads back verbatim
    let snap = molt_core::UiSnapshot {
        screen: "main".to_string(),
        surface: "chat".to_string(),
        view: "today".to_string(),
        chat_rows: 3,
        chat_in_view: true,
        generation: 7,
        ..molt_core::UiSnapshot::default()
    };
    st.handle(Command::UiPublish { snapshot: snap.clone() })
        .expect("publish acks");
    match st.handle(Command::ReadUiState) {
        Ok(Reply::UiState { snapshot: Some(got) }) => assert_eq!(got, snap),
        other => panic!("unexpected: {other:?}"),
    }
    // …and the action is announced for the mirror
    st.cmd_ui_action(molt_core::UiAction {
        verb: "chat_send".to_string(),
        args: serde_json::json!({ "body": "hi" }),
    })
    .expect("a live window performs it");
    let mut seen = false;
    while let Ok(e) = ev.try_recv() {
        if let Event::UiActionRequested { action } = e {
            assert_eq!(action.verb, "chat_send");
            seen = true;
        }
    }
    assert!(seen, "the mirror's event carries the verb");
}

#[test]
fn select_view_is_validated_shared_state() {
    rt().block_on(async {
        // Memory: enabled by the legacy feature baseline, so navigation
        // reaches the view validation (a disabled surface is refused a
        // step earlier — pinned in the D7 gate test)
        let w = spawn(GroupConfig::demo(), SessionView::default());
        w.execute(Command::SelectView {
            surface: Surface::Memory,
            // "archive" left the memory vocabulary with the design
            // mock (shared_memory_real.md WP-E) — denied is real
            view: "denied".to_string(),
        })
        .await
        .expect("select");
        match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => {
                assert_eq!(s.surface, Surface::Memory);
                assert_eq!(s.view, "denied");
            }
            other => panic!("unexpected: {other:?}"),
        }
        // a view that belongs to another surface is rejected
        assert!(matches!(
            w.execute(Command::SelectView {
                surface: Surface::Chat,
                view: "balance".to_string(),
            })
            .await,
            Err(MoltError::UnknownView(..))
        ));
        // a plain surface select falls back to that surface's default view
        w.execute(Command::SelectSurface {
            surface: Surface::Memory,
        })
        .await
        .expect("select2");
        match w.execute(Command::ReadSession).await.expect("read2") {
            Reply::Session(s) => assert_eq!(s.view, "brain"),
            other => panic!("unexpected: {other:?}"),
        }
    });
}

#[test]
fn session_navigate_and_save_are_co_equal_state() {
    rt().block_on(async {
        let w = spawn(GroupConfig::demo(), SessionView::default());
        let mut ev = w.subscribe();

        // Initial session is the choice screen.
        match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => assert_eq!(s.screen, Screen::Choice),
            other => panic!("unexpected: {other:?}"),
        }

        // Navigating emits SessionChanged and moves the shared screen.
        w.execute(Command::Navigate {
            screen: Screen::Settings,
        })
        .await
        .expect("navigate");
        assert!(matches!(
            ev.recv().await,
            Ok(Event::SessionChanged {
                scope: SessionScope::Full
            })
        ));

        // A mock save records the values and raises the "saved" notice.
        let settings = SessionSettings {
            anonymity: "tor".to_string(),
            ..SessionSettings::default()
        };
        w.execute(Command::SetNodePosture {
            posture: molt_core::NodePosture::of(&settings),
        })
        .await
        .expect("posture");
        w.execute(Command::SaveSettings {
            settings: settings.clone(),
        })
        .await
        .expect("save");

        match w.execute(Command::ReadSession).await.expect("read2") {
            Reply::Session(s) => {
                assert_eq!(s.screen, Screen::Settings);
                assert_eq!(s.settings.anonymity, "tor");
                assert_eq!(s.notice, "saved");
            }
            other => panic!("unexpected: {other:?}"),
        }
    });
}

/// A run start drops the GUI's transient notice: a headless client never
/// navigates, so a stale `saved` sat there for a whole join (field
/// report v0.0.2, F4).
#[test]
fn a_run_start_clears_the_stale_notice() {
    rt().block_on(async {
        let w = __spawn_sim_founding(GroupConfig::demo(), SessionView::default(), false);
        w.execute(Command::SaveSettings {
            settings: SessionSettings::default(),
        })
        .await
        .expect("save");
        assert_eq!(read_session(&w).await.notice, "saved");
        w.execute(Command::CreateStart {
            name: "Quiet".to_string(),
            member: "petra".to_string(),
            threshold: 2,
            members: 3,
            relays: Vec::new(),
        })
        .await
        .expect("create start");
        assert_eq!(read_session(&w).await.notice, "");
    });
}

/// `relay_pool.md` §3 rule 3: a dialer handed out BEFORE the withdrawal
/// refuses the relay once the command returned (revoke and the non-onion
/// switch alike), consent given again re-admits it, the probe of a relay
/// being decided on runs ungated, and a second engine shares nothing.
#[test]
fn every_dialer_carries_its_engines_consent_at_once() {
    let url = "wss://relay.example.org".to_string();
    let consented = |st: &mut State| {
        st.session.settings.relays =
            vec![molt_core::relay::RelayEntry { url: url.clone(), confirmed: true }];
        st.clearnet_session = true;
    };
    let mut a = plain_state();
    consented(&mut a);
    let b = plain_state();
    let held = a.dialer_for().expect("dialer");
    assert!(held.check_gate(&url).is_ok());
    assert!(b.dialer_for().expect("dialer").check_gate(&url).is_err(), "b consented to nothing");

    a.cmd_relay_clearnet_session(false).expect("switch off");
    assert!(held.check_gate(&url).is_err(), "switched off, yet still dialable");
    a.cmd_relay_clearnet_session(true).expect("switch on");
    assert!(held.check_gate(&url).is_ok(), "switched on again");

    a.cmd_relay_revoke(url.clone()).expect("revoke");
    assert!(held.check_gate(&url).is_err(), "revoked, yet still dialable");
    assert!(a.resolve_dialer().expect("dialer").ungated().check_gate(&url).is_ok());
}

#[test]
fn session_counts_openings_even_between_reads() {
    rt().block_on(async {
        let session = demo_session();
        let open = |i: usize| Command::OpenWorkspace { id: session.workspaces[i].id.clone() };
        let w = spawn(GroupConfig::demo(), session.clone());
        let count = || async { read_session(&w).await.workspace_opening };
        assert_eq!(count().await, 0);
        w.execute(open(0)).await.expect("open");
        assert_eq!(count().await, 1);
        w.execute(open(0)).await.expect("already open");
        assert!(w.execute(Command::OpenWorkspace { id: "absent".into() }).await.is_err());
        w.execute(Command::CloseWorkspace).await.expect("close");
        assert_eq!(count().await, 2);
        w.execute(open(0)).await.expect("reopen");
        w.execute(open(1)).await.expect("switch");
        w.execute(open(0)).await.expect("return");
        assert_eq!(count().await, 5);
    });
}

#[test]
fn session_shows_a_stalled_writer_until_it_catches_up() {
    let roster = ["a", "b", "c"];
    let b = crate::chain::test_support::Builder::new(&roster, 2);
    let (mut st, _tmp, _) = stored_chain_signer(&b, "a", &roster);
    let handle = st.active.as_ref().expect("active").handle.clone();
    let held = handle.__hold_writer();
    let mut events = st.subscribe_events();
    let delayed = |st: &mut State| {
        let Reply::Session(view) = st.handle(Command::ReadSession).expect("session") else {
            panic!("session reply");
        };
        serde_json::to_value(view).expect("session JSON")["storage_delayed"].clone()
    };
    assert_eq!(delayed(&mut st), false);
    std::thread::sleep(std::time::Duration::from_secs(2));
    st.note_log_state();
    assert_eq!(delayed(&mut st), true);
    assert!(matches!(events.try_recv(), Ok(Event::SessionChanged { scope: SessionScope::Full })));
    assert!(st.handle(Command::SelectSurface { surface: Surface::Chat }).is_ok());
    drop(held);
    assert!(handle.flush_blocking());
    let mut events = st.subscribe_events();
    st.note_log_state();
    assert_eq!(delayed(&mut st), false);
    assert!(matches!(events.try_recv(), Ok(Event::SessionChanged { scope: SessionScope::Full })));
    handle.close(None);
}
