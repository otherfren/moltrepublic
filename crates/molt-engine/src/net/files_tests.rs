// SPDX-License-Identifier: GPL-3.0-or-later

//! The relay file plane: fetch tasks end at the workspace boundary.


/// FP3: a relay-plane fetch task holds a PRIVATE subscription (its own
/// relay runtime, which no net teardown reaches) — the close/switch
/// boundary must end the task instead of letting it live out its fetch
/// budget against a closed workspace.
#[test]
fn a_workspace_reset_aborts_the_running_file_fetches() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _hold = tx;
        std::future::pending::<()>().await;
    });
    st.files.fetches.push(task.abort_handle());
    st.reset_workspace_state();
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("the fetch task must be aborted at the workspace boundary")
            .expect_err("the sender drops with the aborted future, unused");
    });
    assert!(st.files.fetches.is_empty(), "the handle list is cleared");
}

/// An online lower-named seat that claims every share whole and stays
/// silent must not starve a want: the sharer answers the repeat, once.
#[test]
fn a_silent_elected_holder_does_not_starve_a_repeated_piece_want() {
    use super::test_support::{presence_fixture, T};
    let mut st = presence_fixture();
    if let Some(r) = st.replica.as_mut() {
        r.member = "cid".to_string();
    }
    for w in &mut st.session.workspaces {
        for m in &mut w.members {
            if m.name == "ada" {
                m.last_seen = T;
            }
        }
    }
    let tmp = tempfile::tempdir().expect("tmp");
    let path = tmp.path().join("a");
    std::fs::write(&path, b"minutes").expect("write the shared file");
    let id = molt_core::MessageId([5u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, "cid", "a share", crate::now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "a".to_string(),
        size: 7,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=".to_string(),
        pieces: 1,
        root: String::new(),
    });
    let env = st.make_env("cid".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    st.files.share_paths.insert(id, path.clone());
    st.files
        .mirror
        .status
        .insert("ada".to_string(), vec![molt_core::MirrorHold { id, held: 1, of: 1 }]);
    let (ident, _) = st.share_identity(&id).expect("the share");
    assert_eq!(st.mirror_holders().get(&id).cloned(), Some(vec!["ada".to_string(), "cid".to_string()]));

    assert!(st.piece_source_if_elected(&id, &ident).is_none(), "ada is elected first");
    if let Some(w) = st.files.piece_wants.get_mut(&id) {
        w.0 -= 20 * 60;
    }
    assert_eq!(
        st.piece_source_if_elected(&id, &ident),
        Some((path, false)),
        "a repeated want reaches the sharer"
    );
    assert!(st.piece_source_if_elected(&id, &ident).is_none(), "one fallback answer per window");
}

/// A seat's repeated want rests; another seat, another series and the other
/// kind of want do not wait for it.
#[test]
fn a_seats_want_for_one_series_rests_between_answers() {
    let mut st = crate::tests::plain_state();
    let (ada, bob) = ("ada".to_string(), "bob".to_string());
    let (a, b) = (molt_core::MessageId([1u8; 16]), molt_core::MessageId([2u8; 16]));
    assert!(st.want_heard(&ada, a, true));
    assert!(!st.want_heard(&ada, a, true), "asked again at once");
    assert!(st.want_heard(&bob, a, true) && st.want_heard(&ada, b, true) && st.want_heard(&ada, a, false));
    for at in st.files.wants_heard.values_mut() {
        *at -= 60;
    }
    assert!(st.want_heard(&ada, a, true), "the earliest honest repeat is taken up");
    assert_eq!(st.files.wants_heard.len(), 1, "what rested is forgotten");
}

/// Each piece of a want counts once, however its ranges lie.
#[test]
fn a_wants_ranges_are_sorted_and_merged() {
    assert_eq!(crate::net::files::bounded_want_ranges(&[(0, 9); 64], 9), [(0, 9)]);
    assert_eq!(crate::net::files::bounded_want_ranges(&[(7, 9), (0, 2), (2, 4), (5, 5), (3, 3), (8, 12), (6, 2)], 9), [(0, 5), (7, 9)]);
}

#[test]
fn a_share_that_vanished_after_hashing_is_not_a_hold() {
    let mut st = crate::tests::plain_state();
    let tmp = tempfile::tempdir().expect("tmp");
    for (n, path) in [tmp.path().join("gone"), tmp.path().to_path_buf()].into_iter().enumerate() {
        let id = molt_core::MessageId([u8::try_from(n + 1).expect("two cases"); 16]);
        let size = path.metadata().map_or(3, |m| m.len());
        st.cmd_net_file_shared("a".into(), size, "TXT".into(), 0, "ab".repeat(32), path.display().to_string(),
            molt_core::ChannelRef::Group, id, ("aa".repeat(22), 1, "cd".repeat(32))).expect("hashed");
    }
    assert!(st.own_mirror_holds().is_empty(), "{:?}", st.own_mirror_holds());
}

#[tokio::test]
async fn a_want_restarts_a_future_series_from_an_older_build() {
    restart_series(false).await;
}

#[tokio::test]
async fn a_future_publish_job_cannot_keep_its_old_progress() {
    restart_series(true).await;
}

async fn restart_series(queued: bool) {
    use molt_net::supervisor::StateStore as _;
    use molt_core::{ChannelRef, MessageId, WorkspaceEvent};
    let b = crate::chain::test_support::Builder::new(&["a", "b"], 2);
    let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &["a", "b"]);
    let id = MessageId([7; 16]);
    let path = tmp.path().join("a");
    std::fs::write(&path, b"abc").expect("source");
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [3; 32]);
    st.cmd_net_file_shared("a".into(), 3, "TXT".into(), 0, "ab".repeat(32), path.display().to_string(),
        ChannelRef::Group, id, (key, 1, "cd".repeat(32))).expect("shared");
    let future = crate::now_secs() + 3600;
    st.files.series.insert(id, future);
    let mut back = crate::tests::reopen_chain_signer(st, &dir, &b, "a", true);
    back.files.share_paths.insert(id, path);
    let layout = molt_net::file_plane::Manifest::layout_for(1).expect("layout");
    let ranges = molt_net::trickle::whole_series_ranges(layout);
    if queued {
        let job = molt_core::PublishJob {
            series: id.to_string(), key: vec![3; 32], path: tmp.path().join("a").display().to_string(),
            count: 1, size: 3, root: "cd".repeat(32), ranges: ranges.clone(), next: 1, started_at: future,
            stored: false, wiki_base: false, vault: None, ext: None, expires_at: None,
        };
        let store = back.file_store().expect("store");
        store.update(|s| molt_net::trickle::enqueue_publish(s, job)).await;
        back.files.series.clear();
        back.resume_file_jobs(&store.load().await);
    }
    let now = crate::now_secs();
    back.serve_file_wanted(id);
    let handle = &back.active.as_ref().expect("open").handle;
    let at = back.chain.lock.outbox.iter().find_map(|e| match e.body {
        WorkspaceEvent::FileServed { id: served, at } if served == id => Some(at),
        _ => None,
    }).expect("announcement");
    assert!((now..=crate::now_secs()).contains(&at), "announced {at}, old stamp {future}");
    tokio::task::yield_now().await;
    let gate = handle.transport_gate();
    let _held = gate.lock().await;
    let jobs = handle.load_transport_state().await.file_jobs.publish;
    let job = jobs.first().expect("queued again");
    assert_eq!(job.started_at, at);
    assert_eq!(job.next, 0);
    assert_eq!(job.ranges, ranges);
}
