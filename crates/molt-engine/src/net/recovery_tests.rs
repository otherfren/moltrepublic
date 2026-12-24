// SPDX-License-Identifier: GPL-3.0-or-later

//! Coordinator-side recovery: the link-mint failure report and the
//! announce cooldown.

use super::test_support::*;

/// The provisioning task's failure report lands as the calm
/// `recovery-link-failed:` session notice (the same channel the minted
/// link rides), and the dead mint's ticket is unregistered — nothing of
/// the failed attempt stays armed.
#[test]
fn a_recover_link_failure_report_sets_the_notice_and_kills_the_ticket() {
    let mut st = crate::tests::plain_state();
    st.recovery.tickets.insert("t-1".to_string(), "bob".to_string());
    st.cmd_net_recover_link_failed(
        "bob".to_string(),
        "boom".to_string(),
        "t-1".to_string(),
        None,
    )
    .expect("the report acks");
    assert_eq!(st.session.notice, "recovery-link-failed:boom");
    assert!(
        st.recovery.tickets.is_empty(),
        "the failed mint's ticket must not stay armed"
    );
}

/// V1 (delivery_guarantee.md): an announce that carries no queue for THIS
/// node must not burn the announcer's extension cooldown — the follow-up
/// announce that IS for us (moments later) must still adopt. A repeated
/// VALID announce inside the window stays capped as before.
#[test]
fn an_announce_without_our_queue_does_not_burn_the_cooldown() {
    let mut st = presence_fixture();
    st.presence.clock_override = Some(T);
    let handover = |queue: &str| molt_net::mesh::QueueHandover {
        server: String::new(),
        queue: queue.to_string(),
        wrap: hex::encode([7u8; 32]),
    };
    // bob's announce reaches ada without any queue for ada
    let mut queues = std::collections::BTreeMap::new();
    queues.insert("cid".to_string(), handover("aa"));
    let for_cid = molt_net::mesh::MeshAnnounce { queues };
    st.spawn_mesh_extension("bob".to_string(), &for_cid);
    assert!(
        !st.recovery.mesh_extension_at.contains_key("bob"),
        "an announce carrying nothing for us must not stamp the cooldown"
    );
    // moments later bob's announce FOR ada arrives — it must pass the gate
    st.presence.clock_override = Some(T + 5);
    let mut queues = std::collections::BTreeMap::new();
    queues.insert("ada".to_string(), handover("bb"));
    let for_ada = molt_net::mesh::MeshAnnounce { queues };
    st.spawn_mesh_extension("bob".to_string(), &for_ada);
    assert_eq!(
        st.recovery.mesh_extension_at.get("bob"),
        Some(&(T + 5)),
        "the announce for us passes the cooldown gate and stamps it"
    );
    // a REPEATED valid announce inside the window is still ignored (churn cap)
    st.presence.clock_override = Some(T + 10);
    st.spawn_mesh_extension("bob".to_string(), &for_ada);
    assert_eq!(
        st.recovery.mesh_extension_at.get("bob"),
        Some(&(T + 5)),
        "a rapid repeat stays capped - the stamp is not refreshed"
    );
}

fn attempt(member: &str, touched: tokio::time::Instant) -> crate::chain::AnchorFirst {
    crate::chain::AnchorFirst {
        member: member.to_string(),
        attempt: String::new(),
        started: 0,
        identity_pk: String::new(),
        key_package: String::new(),
        seat_proof: String::new(),
        new_nostr_pk: "ab".repeat(32),
        relays: Vec::new(),
        consent: String::new(),
        reply: String::new(),
        frames: vec!["{}".to_string()],
        resent_at: None,
        tasks: Vec::new(),
        opened: touched,
        touched,
        logged_at: None,
        counts: std::sync::Arc::default(),
        relink: false,
    }
}

/// An attempt that goes silent is bounded in memory, not in time: past
/// the cap the least recently heard rejoiner's attempt goes, and its
/// next Ready is answered `link outdated`.
#[test]
fn open_anchor_attempts_are_bounded_by_count() {
    let mut st = crate::tests::plain_state();
    let t0 = tokio::time::Instant::now();
    let cap = super::recovery::MAX_ANCHOR_ATTEMPTS;
    for i in 0..=cap {
        let at = t0 + std::time::Duration::from_secs(u64::try_from(i).expect("small"));
        st.recovery.attempts.note_minted(&format!("t{i}"));
        st.admit_anchor_attempt(&format!("t{i}"), attempt(&format!("m{i}"), at));
    }
    assert_eq!(st.recovery.anchor_first.len(), cap);
    assert!(!st.recovery.anchor_first.contains_key("t0"), "the least recently heard went");
    st.cmd_net_recover_ready("m0", "t0", "", &"ab".repeat(32), None).expect("ready");
    assert_eq!(st.recovery.anchor_first.len(), cap, "an evicted attempt proposes nothing");
    assert!(
        st.recovery.unsolicited_cooldown.keys().any(|(k, _)| k.starts_with("outdated:m0:")),
        "answered link outdated"
    );
}

/// The coordinator says once a minute what an open attempt waits for.
#[test]
fn an_open_attempt_logs_its_wait_every_minute() {
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(mut b) = self.0.lock() {
                b.extend_from_slice(buf);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Captured::default();
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || sink.clone()).finish();
    tracing::subscriber::with_default(subscriber, || {
        let mut st = crate::tests::plain_state();
        let t0 = tokio::time::Instant::now();
        let a = attempt("petra", t0);
        a.counts.sent.store(3, std::sync::atomic::Ordering::Relaxed);
        a.counts.accepted.store(2, std::sync::atomic::Ordering::Relaxed);
        st.admit_anchor_attempt("t", a);
        st.recover_wait_tick(t0 + std::time::Duration::from_secs(61));
        st.recover_wait_tick(t0 + std::time::Duration::from_secs(91));
        st.recover_wait_tick(t0 + std::time::Duration::from_secs(121));
    });
    let logs = String::from_utf8(captured.0.lock().expect("lock").clone()).expect("utf8");
    let lines: Vec<&str> = logs.lines().filter(|l| l.contains("recover_wait")).collect();
    assert_eq!(lines.len(), 2, "{logs}");
    assert!(
        lines[0].contains("for=\"ready\" member=petra since_s=61 sent=3 accepted=2"),
        "{}",
        lines[0]
    );
}

/// A seat restored anchor-first holds its anchor: a coordinator restart,
/// even a hard kill, must not turn on the group re-push for it.
#[test]
fn an_anchor_first_seat_survives_a_restart() {
    for with_snapshot in [false, true] {
        let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
        let seat = ("petra".to_string(), "ab".repeat(32));
        walter.note_anchor_first_seat(seat.clone());
        let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        assert!(back.recovery.anchor_first_seats.contains(&seat), "with_snapshot={with_snapshot}");
    }
}

/// Review R4: a Want/Ready for a ticket this node never minted is a
/// prober or a replay - dropped, no answer, no cooldown entry.
#[test]
fn a_want_for_a_ticket_never_minted_is_not_answered() {
    let mut st = crate::tests::plain_state();
    let sender = "ab".repeat(32);
    st.cmd_net_recover_want("petra", "never-minted", &[0], "a1", &sender, None).expect("want");
    st.cmd_net_recover_ready("petra", "never-minted", "a1", &sender, None).expect("ready");
    assert!(st.recovery.unsolicited_cooldown.is_empty(), "nothing answered");
    st.recovery.attempts.note_minted("minted-here");
    st.cmd_net_recover_ready("petra", "minted-here", "a1", &sender, None).expect("ready");
    assert_eq!(st.recovery.unsolicited_cooldown.len(), 1, "a ticket minted here is answered");
}

/// Review R4: the answer map is capped on every insert.
#[test]
fn the_answer_map_is_capped() {
    let mut st = crate::tests::plain_state();
    for i in 0..1_000 {
        assert!(st.answer_once((format!("k{i}"), "s".to_string())));
    }
    assert!(st.recovery.unsolicited_cooldown.len() <= 256, "{}", st.recovery.unsolicited_cooldown.len());
    assert!(!st.answer_once(("k999".to_string(), "s".to_string())), "the newest is still remembered");
}

/// Review R4: a minted ticket's fingerprint - never the ticket - survives
/// a restart, so its Want/Ready still earns `link outdated`.
#[test]
fn a_minted_ticket_survives_a_restart() {
    for with_snapshot in [false, true] {
        let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
        walter.recovery.attempts.note_minted("t-secret");
        walter.snapshot_to_disk();
        let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        assert!(back.recovery.attempts.minted("t-secret"), "with_snapshot={with_snapshot}");
        assert!(!back.recovery.attempts.minted.iter().any(|p| p.contains("t-secret")));
    }
}

/// F1: a link is a bearer secret - the notice drops it once its ticket is
/// spent and when the workspace closes (its ticket dies there), and keeps
/// any other notice.
#[test]
fn a_dead_link_leaves_the_session_notice() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let link = |ticket: &str| {
        crate::recovery::RecoveryInvite {
            republic: "Chess Club".to_string(),
            member: "petra".to_string(),
            ticket: ticket.to_string(),
            server: "s".to_string(),
            queue_id: "q".to_string(),
            wrap: "w".to_string(),
            republic_id: "r".to_string(),
            handover: None,
            consent_anchor: None,
        }
        .render()
    };
    st.session.notice = format!("recovery-link:{}", link(&"ab".repeat(32)));
    st.clear_link_notice(&"cd".repeat(32));
    assert!(st.session.notice.starts_with("recovery-link:"), "another link's ticket leaves it");
    st.clear_link_notice(&"ab".repeat(32));
    assert!(st.session.notice.is_empty(), "a spent link is gone");
    st.session.notice = format!("recovery-link:{}", link(&"ab".repeat(32)));
    st.reset_workspace_state();
    assert!(st.session.notice.is_empty(), "a closed workspace's link is gone");
    st.session.notice = "recover-note:x".to_string();
    st.reset_workspace_state();
    assert_eq!(st.session.notice, "recover-note:x");
}

/// Review R8: a mint whose inbox never becomes readable keeps retrying;
/// the pending notice names why. Any other notice stays as it is.
#[test]
fn a_mint_that_waits_for_a_relay_says_why() {
    let mut st = crate::tests::plain_state();
    let scope = Some(st.net_scope);
    st.session.notice = "recovery-link-pending:petra".to_string();
    st.cmd_net_recover_link_waiting("petra", "no relay answers", scope).expect("waiting");
    assert_eq!(st.session.notice, "recovery-link-pending:petra:no relay answers");
    st.cmd_net_recover_link_waiting("petra", "no relay reachable", scope).expect("waiting");
    assert_eq!(st.session.notice, "recovery-link-pending:petra:no relay reachable");
    st.session.notice = "recover-note:x".to_string();
    st.cmd_net_recover_link_waiting("petra", "no relay answers", scope).expect("waiting");
    assert_eq!(st.session.notice, "recover-note:x");
}

/// Review R10: right after an open the catch-up decodes the lost device's
/// last backlog frames - heard "now" by receipt, but stamped long ago. The
/// restore gate's reading takes the frame's own stamp (bounded by now);
/// a receipt counts again once the catch-up grace after the open passed.
#[test]
fn a_backlog_frame_after_an_open_is_not_heard_now() {
    let mut st = presence_fixture();
    st.recovery.opened_at = T;
    st.note_frame_heard("bob", T - 3_600);
    st.cmd_net_peer_seen("bob".to_string(), None).expect("seen");
    assert_eq!(st.restore_heard_at("bob"), T - 3_600, "the backlog is an hour old");
    st.presence.clock_override = Some(T + 30);
    st.note_frame_heard("bob", T + 29);
    assert_eq!(st.restore_heard_at("bob"), T + 29, "a live frame is heard");
    st.note_frame_heard("bob", T + 9_999);
    assert_eq!(st.restore_heard_at("bob"), T + 30, "a future stamp is bounded by now");
    st.presence.clock_override = Some(T + 500);
    st.cmd_net_peer_seen("bob".to_string(), None).expect("seen");
    assert_eq!(st.restore_heard_at("bob"), T + 500, "past the grace a receipt counts");
}

/// A live seat's stamped declaration right after an open is a live frame:
/// uncounted, a link was minted for it and its request refused a moment
/// later, once an envelope of the seat landed.
#[test]
fn a_live_declaration_after_an_open_is_heard() {
    let mut st = presence_fixture();
    st.recovery.opened_at = T;
    st.presence.clock_override = Some(T + 5);
    let declares = |st: &mut crate::State, at: u64| {
        st.cmd_net_peer_seen("bob".to_string(), None).expect("seen");
        st.cmd_net_mirror_decl(&"bob".to_string(), false, 0, 0, Vec::new(), at, "").expect("declared");
    };
    declares(&mut st, 0);
    assert_eq!(st.restore_gate("bob"), None, "an unstamped one may be backlog");
    declares(&mut st, T - 3_600);
    assert_eq!(st.restore_gate("bob"), None, "an hour old");
    declares(&mut st, T + 4);
    assert_eq!(st.restore_heard_at("bob"), T + 4);
    assert_eq!(st.restore_gate("bob"), Some(crate::chain::SEAT_STILL_ACTIVE));
}

/// A dead seat's declaration holds its restore for one window at most: an old
/// one sent again never, one from a clock ahead from when it came.
#[test]
fn a_dead_seats_declaration_holds_its_restore_one_window_at_most() {
    const WINDOW: u64 = crate::chain::SILENT_AFTER_SECS;
    let mut st = presence_fixture();
    st.recovery.opened_at = T;
    let declares = |st: &mut crate::State, now: u64, at: u64| {
        st.presence.clock_override = Some(now);
        st.cmd_net_mirror_decl(&"bob".to_string(), false, 0, 0, Vec::new(), at, "").expect("declared");
    };
    for sent in 0..5 {
        declares(&mut st, T + sent, T - WINDOW);
        assert_eq!(st.restore_gate("bob"), None, "an old one");
    }
    declares(&mut st, T + 5, T + 86_400);
    assert_eq!(st.restore_heard_at("bob"), T + 5, "bounded by now");
    st.presence.clock_override = Some(T + 4 + WINDOW);
    assert_eq!(st.restore_gate("bob"), Some(crate::chain::SEAT_STILL_ACTIVE));
    st.presence.clock_override = Some(T + 5 + WINDOW);
    assert_eq!(st.restore_gate("bob"), None, "a window later");
}

/// Records every line a subscriber writes.
#[derive(Clone, Default)]
struct LogLines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogLines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut b) = self.0.lock() {
            b.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The lines `f` logs at DEBUG and above that name a refusal.
fn refusal_lines(f: impl FnOnce()) -> Vec<String> {
    let captured = LogLines::default();
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || sink.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = captured.0.lock().expect("lock").clone();
    String::from_utf8(bytes).expect("utf8").lines().filter(|l| l.contains("recover_refused")).map(str::to_string).collect()
}

/// A run id as `recover_attempt_id` makes it.
fn run_id(i: u32) -> String {
    molt_net::invite::recover_attempt_id(&format!("kp-{i}"))
}

/// A state whose recovery frames have a relay endpoint to go out on.
fn with_recover_net(st: &mut crate::State) {
    let url = "ws://127.0.0.1:9".to_string();
    st.transport_kind = Some(molt_core::TransportKind::Nostr);
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![1u8; 32]),
        relays: vec![url.clone()],
        rotation_seed: [7u8; 32],
    });
    st.session.settings.relays = vec![molt_core::relay::RelayEntry { url, confirmed: true }];
    st.clearnet_session = true;
    assert!(st.recover_net().is_some(), "a recovery endpoint");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

/// Delivery hardening (b): a run that proposed stays silent when a relay
/// replays its Want/Ready after a restart, a hard kill too.
#[test]
fn a_proposed_run_stays_silent_after_a_restart() {
    let rt = runtime();
    let _guard = rt.enter();
    let sender = "ab".repeat(32);
    for with_snapshot in [false, true] {
        let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
        walter.recovery.attempts.note_minted("t");
        walter.note_spent_run(&run_id(1));
        let mut back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        with_recover_net(&mut back);
        let lines = refusal_lines(|| {
            back.cmd_net_recover_want("petra", "t", &[0], &run_id(1), &sender, None).expect("want");
            back.cmd_net_recover_ready("petra", "t", &run_id(1), &sender, None).expect("ready");
        });
        assert!(lines.is_empty(), "with_snapshot={with_snapshot}: {lines:?}");
        assert!(back.recovery.unsolicited_cooldown.is_empty(), "with_snapshot={with_snapshot}: nothing sent");
    }
}

/// Delivery hardening (b): a run refused `link outdated` before a restart
/// is answered again (its answer may have been lost), once per window and
/// at debug; a new run is answered at warn.
#[test]
fn a_refused_run_is_answered_again_quietly_after_a_restart() {
    let rt = runtime();
    let _guard = rt.enter();
    let sender = "ab".repeat(32);
    for with_snapshot in [false, true] {
        let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
        with_recover_net(&mut walter);
        walter.recovery.attempts.note_minted("t");
        let lines = refusal_lines(|| {
            walter.cmd_net_recover_ready("petra", "t", &run_id(2), &sender, None).expect("ready");
        });
        assert!(lines.len() == 1 && lines[0].contains("WARN"), "{lines:?}");
        let mut back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        with_recover_net(&mut back);
        let ready = |st: &mut crate::State, run: &str| {
            refusal_lines(|| {
                st.cmd_net_recover_ready("petra", "t", run, &sender, None).expect("ready");
            })
        };
        let lines = ready(&mut back, &run_id(2));
        assert!(lines.len() == 1 && lines[0].contains("DEBUG"), "with_snapshot={with_snapshot}: {lines:?}");
        assert!(ready(&mut back, &run_id(2)).is_empty(), "with_snapshot={with_snapshot}: once per window");
        for t in back.recovery.unsolicited_cooldown.values_mut() {
            *t = t.saturating_sub(1_801);
        }
        let lines = ready(&mut back, &run_id(2));
        assert!(lines.len() == 1 && lines[0].contains("DEBUG"), "with_snapshot={with_snapshot}: {lines:?}");
        let lines = ready(&mut back, &run_id(3));
        assert!(lines.len() == 1 && lines[0].contains("WARN"), "with_snapshot={with_snapshot}: {lines:?}");
    }
}

/// Refusals write to disk at most once a minute: the first at once, the
/// rest with the next write.
#[test]
fn a_burst_of_refusals_writes_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let sender = "ab".repeat(32);
    for (later, on_disk) in [(0, 1), (59, 1), (60, 21)] {
        let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
        with_recover_net(&mut walter);
        walter.recovery.attempts.note_minted("t");
        for n in 0..21 {
            walter.presence.clock_override = Some(if n < 20 { 10_000 } else { 10_000 + later });
            walter.cmd_net_recover_want("petra", "t", &[0], &run_id(n), &sender, None).expect("want");
        }
        assert_eq!(walter.recovery.attempts.answered.len(), 21, "each remembered");
        let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
        assert_eq!(back.recovery.attempts.answered.len(), on_disk, "later={later}");
    }
}

/// Delivery hardening (b): with no relay endpoint nothing went out, so
/// the run is not noted as answered.
#[test]
fn a_refusal_that_never_went_out_is_not_noted() {
    let mut st = crate::tests::plain_state();
    st.recovery.attempts.note_minted("t");
    st.cmd_net_recover_ready("petra", "t", &run_id(4), &"ab".repeat(32), None).expect("ready");
    assert!(!st.recovery.attempts.is_answered(&run_id(4)));
}

/// Delivery hardening (b): a stopped device refuses every request before
/// any proof check, so it notes nothing.
#[test]
fn a_stopped_device_refuses_without_noting_the_run() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    with_recover_net(&mut st);
    st.delivery.stop_held_at = 99;
    assert!(st.seat_restored_elsewhere(), "stopped");
    st.cmd_net_recover_requested(
        "petra".to_string(),
        String::new(),
        "kp-anything".to_string(),
        "t".to_string(),
        String::new(),
        String::new(),
        Vec::new(),
        String::new(),
        String::new(),
        "ab".repeat(32),
        (true, 0, Vec::new()),
        None,
    )
    .expect("request");
    assert_eq!(st.recovery.unsolicited_cooldown.len(), 1, "refused");
    assert!(st.recovery.attempts.answered.is_empty() && st.recovery.attempts.spent.is_empty(), "nothing noted");
}

/// Delivery hardening (b): a frame's claimed id is kept only in the
/// shape `recover_attempt_id` makes.
#[test]
fn a_malformed_or_oversized_attempt_is_not_noted() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    with_recover_net(&mut st);
    st.recovery.attempts.note_minted("t");
    for bad in ["a".repeat(100_000), "AB".repeat(16), "zz".repeat(16), "ab".repeat(15)] {
        st.cmd_net_recover_ready("petra", "t", &bad, &"ab".repeat(32), None).expect("ready");
    }
    assert_eq!(st.recovery.unsolicited_cooldown.len(), 4, "each answered");
    assert!(st.recovery.attempts.answered.is_empty(), "none noted");
}

/// Delivery hardening (b): both rings keep the newest `SPENT_ATTEMPTS`,
/// at runtime and when a larger dump is restored.
#[test]
fn the_kept_runs_are_bounded() {
    let b = crate::chain::test_support::Builder::new(&["petra", "walter"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
    for i in 0..200 {
        walter.note_spent_run(&run_id(i));
        walter.recovery.attempts.note_answered(&run_id(1_000 + i));
    }
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    let cap = crate::chain::SPENT_ATTEMPTS;
    assert_eq!((back.recovery.attempts.spent.len(), back.recovery.attempts.answered.len()), (cap, cap));
    assert!(back.recovery.attempts.is_spent(&run_id(199)), "the newest stays");
    assert!(!back.recovery.attempts.is_spent(&run_id(0)), "the oldest went");
    let mut dump = back.dump();
    dump.spent_attempts = (0..200).map(run_id).collect();
    dump.answered_attempts = (1_000..1_200).map(run_id).collect();
    let mut st = crate::tests::plain_state();
    st.restore_dump(dump);
    assert_eq!((st.recovery.attempts.spent.len(), st.recovery.attempts.answered.len()), (cap, cap));
    assert!(st.recovery.attempts.is_spent(&run_id(199)) && st.recovery.attempts.is_answered(&run_id(1_199)));
}

/// Delivery hardening (b): a snapshot written before the answered runs
/// were kept loads with none; one carrying a field this build does not
/// know loads too.
#[test]
fn a_snapshot_without_answered_runs_loads() {
    let dump = molt_core::EngineStateDump {
        name: "Chess Club".to_string(),
        minted_tickets: vec!["print".to_string()],
        spent_attempts: vec!["run".to_string()],
        answered_attempts: vec!["refused".to_string()],
        ..molt_core::EngineStateDump::default()
    };
    let mut json = serde_json::to_value(&dump).expect("json");
    for field in ["spent_attempts", "answered_attempts"] {
        assert!(json.as_object_mut().expect("an object").remove(field).is_some(), "{field} written when non-empty");
    }
    let older: molt_core::EngineStateDump = serde_json::from_value(json.clone()).expect("an older snapshot loads");
    assert!(older.spent_attempts.is_empty() && older.answered_attempts.is_empty());
    assert_eq!(older.minted_tickets, dump.minted_tickets);
    json.as_object_mut().expect("an object").insert("a_later_field".to_string(), serde_json::json!([1]));
    serde_json::from_value::<molt_core::EngineStateDump>(json).expect("an unknown field is ignored");
}

/// One anchor-first request for dora's seat on `ticket`; `key` signs its
/// seat proof. Returns the run id.
fn request_run(
    st: &mut crate::State,
    b: &crate::chain::test_support::Builder,
    ticket: &str,
    key: &str,
    n: u32,
    anchor_first: bool,
) -> String {
    // one device key per run: the frame is sealed by the anchor it claims
    let mut sk = [3u8; 32];
    sk[..4].copy_from_slice(&(n + 1).to_be_bytes());
    let npk = molt_net::nostr_pk_for_sk(&sk).expect("npk");
    let kp = if key == "dora" { crate::chain::test_support::kp_hex_for(b, "dora") } else { format!("{n:08x}") };
    let proof = crate::make_seat_proof(b.key(key), ticket, &kp, &b.republic_id, &npk, &[]);
    let consent = crate::chain::test_support::consent_v2_for(b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let attempt = molt_net::invite::recover_attempt_id(&kp);
    st.cmd_net_recover_requested(
        "dora".to_string(),
        b.pk("dora"),
        kp,
        ticket.to_string(),
        proof,
        npk.clone(),
        Vec::new(),
        consent,
        String::new(),
        npk,
        (anchor_first, u64::from(n) + 1, vec![format!("cap-{n}")]),
        None,
    )
    .expect("ack");
    attempt
}

/// What a run states about its device is kept only once its seat proof
/// verified: unproven requests, however many, leave a proven run's
/// capabilities and start stamp in place and claim no place of a run.
#[test]
fn an_unproven_request_leaves_no_trace_of_its_run() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = crate::chain::test_support::Builder::new(&["petra", "walter", "dora"], 2);
    for anchor_first in [true, false] {
        let mut coord = crate::chain::test_support::genesis_seat("petra", &b, b.blocks.clone());
        with_recover_net(&mut coord);
        coord.recovery.tickets.insert("t".to_string(), "dora".to_string());
        coord.recovery.tickets.insert("u".to_string(), "dora".to_string());
        let run = request_run(&mut coord, &b, "t", "dora", 0, true);
        assert_eq!(coord.recovery.rejoiner_caps.len(), 1, "the proven run is kept: {}", coord.session.notice);
        for n in 1..=70 {
            request_run(&mut coord, &b, "u", "walter", n, anchor_first);
        }
        let kept: Vec<&String> = coord.recovery.rejoiner_caps.iter().map(|(a, _)| a).collect();
        assert_eq!(kept, [&run], "anchor_first={anchor_first}: only the proven run's capabilities");
        assert_eq!(coord.run_started(&run), 1, "anchor_first={anchor_first}: its start stamp");
        assert!(coord.recovery.attempts.was_seen("t", &run));
        assert!(!coord.recovery.attempts.seen.contains_key("u"), "anchor_first={anchor_first}: no unproven run counts as seen");
        assert!(coord.recovery.anchor_first.contains_key("t"), "anchor_first={anchor_first}: the open run stands: {}", coord.session.notice);
    }
}

/// A relay's replay of an unproven request is refused once, not per replay.
#[test]
fn a_replayed_unproven_request_is_refused_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = crate::chain::test_support::Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = crate::chain::test_support::genesis_seat("petra", &b, b.blocks.clone());
    with_recover_net(&mut coord);
    coord.recovery.tickets.insert("t".to_string(), "dora".to_string());
    request_run(&mut coord, &b, "t", "walter", 1, true);
    assert!(coord.session.notice.starts_with("recover-refused:dora:"), "{}", coord.session.notice);
    coord.session.notice.clear();
    request_run(&mut coord, &b, "t", "walter", 1, true);
    assert!(coord.session.notice.is_empty(), "{}", coord.session.notice);
}
