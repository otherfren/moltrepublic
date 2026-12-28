// SPDX-License-Identifier: GPL-3.0-or-later
//! The surfaces bundle: proposal cards, tables, the push epoch, paging.

use super::*;

/// G6, M2: the waiting line for one and several seats, some or all on
/// another branch, in both languages; the English one is the engine's
/// `read_session` line.
#[test]
fn the_effects_line_reads_for_one_and_several_seats() {
    use crate::surfaces::effects_line;
    let seats = |v: &[&str]| v.iter().map(|m| (*m).to_string()).collect::<Vec<_>>();
    type Case<'a> = (usize, &'a [&'a str], &'a [&'a str], &'a str, &'a str);
    let cases: [Case; 6] = [
        (0, &["c"], &[], "", ""),
        (3, &[], &[], "", ""),
        (1, &["c"], &[], "1 effect waits for c", "1 Aktion wartet auf c"),
        (3, &["b", "c"], &[], "3 effects wait for b, c", "3 Aktionen warten auf b, c"),
        (3, &["c"], &["c"], "3 effects wait for c - other branch", "3 Aktionen warten auf c - anderer Zweig"),
        (2, &["b", "c"], &["c"], "2 effects wait for b, c - other branch: c", "2 Aktionen warten auf b, c - anderer Zweig: c"),
    ];
    for (n, s, o, en, de) in cases {
        assert_eq!(effects_line(0, n, &seats(s), &seats(o)), en);
        assert_eq!(effects_line(1, n, &seats(s), &seats(o)), de);
        assert_eq!(molt_core::effects_wait_line(n, &seats(s), &seats(o)), en, "the engine's line");
    }
}

#[test]
fn the_final_kept_line_names_the_block_and_the_seat() {
    use crate::surfaces::final_kept_line;
    assert_eq!(final_kept_line(0, "c", "8"), "Final block 8 kept - c is on another branch");
    assert_eq!(final_kept_line(1, "c", "8"), "Finaler Block 8 bleibt - c ist auf einem anderen Zweig");
}

/// 5c: the open cut's waiting line names each seat that has a reason;
/// a seat without one is a signature still on its way (every cut has
/// those for a round trip), and the own seat reads as this seat.
#[test]
fn the_cut_line_names_each_seat_and_why() {
    use crate::surfaces::cut_line;
    let wait = |v: &[(&str, &str)]| {
        v.iter()
            .map(|(s, r)| molt_core::CutWait { seat: (*s).to_string(), reason: (*r).to_string() })
            .collect::<Vec<_>>()
    };
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str);
    let cases: [Case; 5] = [
        (&[], "", ""),
        (&[("b", "unknown"), ("a", "unknown")], "", ""),
        (
            &[("b", "base loading"), ("c", "offline"), ("d", "unknown")],
            "Checkpoint waits for b (base loading), c (offline)",
            "Checkpoint wartet auf b (Basis lädt), c (offline)",
        ),
        (
            &[("a", "base loading")],
            "Checkpoint waits for this seat (base loading)",
            "Checkpoint wartet auf diesen Sitz (Basis lädt)",
        ),
        (
            &[("b", "state differs"), ("c", "unknown")],
            "Checkpoint waits for b (state differs)",
            "Checkpoint wartet auf b (Zustand weicht ab)",
        ),
    ];
    for (w, en, de) in cases {
        assert_eq!(cut_line(0, "a", &wait(w)), en);
        assert_eq!(cut_line(1, "a", &wait(w)), de);
    }
}

/// 24: a persisted share on one seat names it; otherwise nothing.
#[test]
fn the_only_holder_line_names_the_seat() {
    use crate::surfaces::only_on_label;
    assert_eq!(only_on_label(0, ""), "");
    assert_eq!(only_on_label(0, "walter"), "only on walter");
    assert_eq!(only_on_label(1, "walter"), "nur auf walter");
}

/// M2: an open fork refuses the release like an evicted seat, so the
/// button hides; its refusal reads in German.
#[test]
fn an_open_fork_hides_the_release() {
    let mut s = molt_core::ChainSync::default();
    assert!(!crate::surfaces::release_refused(false, &s));
    s.fork_open = true;
    assert!(crate::surfaces::release_refused(false, &s));
    let e = molt_core::MoltError::Branch("a fork is open".into());
    assert_eq!(crate::i18n::localize_error(1, &e), "Zweig: eine Gabelung ist offen");
    assert_eq!(crate::i18n::localize_error(0, &e), "branch: a fork is open");
}

/// G6: only a retention waiting, or a seat that would be refused, offers
/// no release; anything else does.
#[test]
fn a_release_is_offered_unless_only_a_retention_waits() {
    use molt_core::{EffectWaiting, GatedEffect as E};
    let row = |effect| EffectWaiting { effect, id: "1".into(), height: 3 };
    let offered = |w: &[EffectWaiting]| crate::surfaces::effects_releasable(w, false);
    assert!(!offered(&[]));
    assert!(!offered(&[row(E::Retention), row(E::VaultErase), row(E::ConsulateRelease)]));
    assert!(offered(&[row(E::Retention), row(E::FileForget)]));
    assert!(offered(&[row(E::Purse)]));
    assert!(!crate::surfaces::effects_releasable(&[row(E::FileForget)], true), "a refused release is not offered");
}

/// G6: a reader's committed grant whose block is not final says whom its
/// answers wait for.
#[test]
fn a_grant_card_says_whom_its_answers_wait_for() {
    use molt_core::vault::{VaultGrantState, VaultGrantView};
    let g = VaultGrantView {
        name: "one".into(),
        reader: "b".into(),
        state: VaultGrantState::Committed,
        mine: true,
        need: 2,
        answers_wait: vec!["c".into(), "d".into()],
        ..VaultGrantView::default()
    };
    let row = crate::surfaces::vault_grant_row(0, &crate::i18n::Lexicon::en(), &g, &[]);
    assert_eq!(row.waiting.as_str(), "answers wait for c, d");
    let row = crate::surfaces::vault_grant_row(1, &crate::i18n::Lexicon::de(), &g, &[]);
    assert_eq!(row.waiting.as_str(), "Antworten warten auf c, d");
    let row = crate::surfaces::vault_grant_row(0, &crate::i18n::Lexicon::en(), &VaultGrantView { answers_wait: Vec::new(), ..g }, &[]);
    assert_eq!(row.waiting.as_str(), "", "nothing waits");
}

#[test]
fn board_notes_join_rendered_lines_then_advisories_without_changing_empty_lines() {
    for (rendered, advisories, expected) in [
        (vec![], vec![], ""),
        (vec!["one"], vec![], "one"),
        (vec![], vec!["two"], "two"),
        (vec!["one", ""], vec!["two", ""], "one\n\ntwo\n"),
    ] {
        let mut card = super::channels::view_of(1, "", ProposalState::Proposed);
        card.surface = Surface::Quests;
        card.rendered = rendered.into_iter().map(str::to_string).collect();
        card.advisories = advisories.into_iter().map(str::to_string).collect();
        let row = proposal_row(0, &card);
        assert_eq!(row.notes, expected);
        assert!(!row.notes_bad);
    }
}

/// A would-void advisory and an applied void mark the card's notes bad.
#[test]
fn board_notes_flag_a_would_be_void_package_and_a_void_one() {
    let mut card = super::channels::view_of(1, "", ProposalState::Proposed);
    card.surface = Surface::Quests;
    card.rendered = vec!["add board 1a2b c".to_string()];
    card.advisories = vec![format!("{}task gone", molt_core::board_review::WOULD_VOID_PREFIX)];
    let row = proposal_row(0, &card);
    assert_eq!(row.notes, "add board 1a2b c\nwould be void: task gone");
    assert!(row.notes_bad);
    card.void = Some("task gone".to_string());
    let row = proposal_row(1, &card);
    assert_eq!((row.notes.as_str(), row.notes_bad), ("nichtig: task gone", true));
}

/// The set_relays vote card shows the CHANGES: every pool member of the
/// union, marked kept / added / removed, in current-then-added order.
/// Review 2026-08-12: a set_features card must never paint a red
/// "removed" row - the union fold cannot remove, and `current` is
/// recomputed live, so a racing enable would otherwise show an
/// impossible removal on a governance card. Keys render as display
/// labels (one vocabulary with nav and wizard).
#[test]
fn a_feature_diff_never_shows_a_removal_and_renders_labels() {
    let pv = ProposalView {
        id: ProposalId(7),
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_features", "value": "memory quests" }),
        approvals: 1,
        threshold: 2,
        state: ProposalState::Proposed,
        approved_by_me: false,
        declined_by_me: false,
        // a racing enable made "vault" effective AFTER this was proposed
        current: "memory vault".to_string(),
        proposed: "memory quests".to_string(),
        votes: Vec::new(),
        applied_at: 0,
        declined_at: 0,
        declined_by: String::new(),
        by: String::new(),
        mine: false,
        superseded: false,
        superseded_kind: None,
        pending_completion: false,
        withdrawn: false,
        sealing: false,
        void: None,
        advisories: Vec::new(),
        rendered: Vec::new(),
        moot: None,
        hold: None,
        hold_overridden: false,
        hold_heard_secs: None,
        hold_locked: false,
        precheck: Default::default(),
        sole_files: 0,
    };
    let row = proposal_row(0, &pv);
    assert!(
        row.relay_changes.iter().all(|(sign, _)| *sign != RELAY_ROW_REMOVED),
        "a feature diff row claimed a removal: {:?}",
        row.relay_changes
    );
    assert!(
        row.relay_changes
            .iter()
            .any(|(sign, label)| *sign == RELAY_ROW_KEPT && label == "Vault"),
        "the racing enable renders as kept, labelled: {:?}",
        row.relay_changes
    );
    assert!(
        row.relay_changes
            .iter()
            .any(|(sign, label)| *sign == RELAY_ROW_ADDED && label == "Robo-Scrum"),
        "the addition renders with its display label: {:?}",
        row.relay_changes
    );

    let upgrade = ProposalView {
        payload: serde_json::json!({ "op": "set_features", "value": "memory vault-rotation" }),
        proposed: "memory vault-rotation".into(),
        ..pv
    };
    for (lang, warning) in [(0, "m surviving shares"), (1, "m erhaltene Anteile")] {
        let row = proposal_row(lang, &upgrade);
        assert!(row.notes_bad && row.notes.contains(warning), "recovery warning in the wrapping card notes");
    }
}

#[test]
fn open_feature_votes_name_what_they_add() {
    let vote = |state: &str, op: &str, value: &str| -> ProposalView {
        serde_json::from_value(serde_json::json!({
            "id": 1, "surface": "organization", "payload": { "op": op, "value": value }, "approvals": 1, "threshold": 2, "state": state
        }))
        .expect("card")
    };
    let open = [vote("proposed", "set_features", "memory vault consulate"), vote("proposed", "set_name", "wallet"), vote("applied", "set_features", "quests")];
    assert_eq!(crate::surfaces::feature_votes(&open, &["memory".to_string()]), ["consulate", "vault"]);
}

#[test]
fn relay_pool_diff_marks_added_removed_kept() {
    let rows = relay_pool_diff("wss://a wss://b", "wss://b wss://c");
    assert_eq!(
        rows,
        vec![
            (RELAY_ROW_REMOVED, "wss://a".to_string()),
            (RELAY_ROW_KEPT, "wss://b".to_string()),
            (RELAY_ROW_ADDED, "wss://c".to_string()),
        ]
    );
    // identical pools: everything kept, nothing invented
    assert_eq!(
        relay_pool_diff("wss://a", "wss://a"),
        vec![(RELAY_ROW_KEPT, "wss://a".to_string())]
    );
    // duplicates in a hand-written proposal collapse
    assert_eq!(
        relay_pool_diff("", "wss://x wss://x"),
        vec![(RELAY_ROW_ADDED, "wss://x".to_string())]
    );
    // an empty proposed pool folds as a no-op engine-side, so the card
    // must NOT promise removals — no rows, generic fallback
    assert_eq!(relay_pool_diff("wss://a", ""), Vec::<(i32, String)>::new());
}

/// A profile change is about ONE seat - the card says whose.
#[test]
fn member_profile_titles_name_the_seat_in_both_languages() {
    for (op, en, de) in [
        ("set_member_image", "Picture: walter", "Bild: walter"),
        (
            "set_member_desc",
            "Description: walter",
            "Beschreibung: walter",
        ),
        (
            "remove_member_image",
            "Remove picture: walter",
            "Bild entfernen: walter",
        ),
    ] {
        let payload = serde_json::json!({ "op": op, "member": "walter" });
        assert_eq!(display_title(0, &payload), en);
        assert_eq!(display_title(1, &payload), de);
    }
    // a profile payload without a seat cannot claim one
    let anon = serde_json::json!({ "op": "set_member_desc", "value": "hi" });
    assert!(!display_title(0, &anon).contains("Description:"));
}

/// Discussion/card titles must never mix languages: an org governance
/// payload carries the machine `op` as its placeholder and the UI
/// translates it AT RENDER TIME in the active language — never a
/// pre-rendered string frozen in whatever language the proposer's UI
/// happened to be in. User content (note titles) passes through.
#[test]
fn org_titles_render_in_the_active_language_from_the_op_placeholder() {
    let payload = serde_json::json!({"op": "set_name", "value": "Neu"});
    assert_eq!(display_title(0, &payload), "Rename");
    assert_eq!(display_title(1, &payload), "Name ändern");
    // a legacy payload with a baked, possibly foreign-language title:
    // the op placeholder still wins for governance ops
    let legacy =
        serde_json::json!({"op": "set_image", "title": "Logo ändern", "value": "x.png"});
    // short noun labels: the sidebar channel list elides long titles,
    // and a leading "Change …" verb is redundant on a proposal anyway
    assert_eq!(display_title(0, &legacy), "Logo");
    // user content is the title — untouched, in any language
    let note = serde_json::json!({"op": "add_note", "title": "budget"});
    assert_eq!(display_title(0, &note), "budget");
    assert_eq!(display_title(1, &note), "budget");
    // the two ops that carry no user title at all must not leak their
    // op code (user report 2026-08-28: "set_features" on the card)
    let features = serde_json::json!({"op": "set_features", "value": "memory vault"});
    assert_eq!(display_title(0, &features), "Features");
    assert_eq!(display_title(1, &features), "Features");
    let relays = serde_json::json!({"op": "set_relays", "value": "wss://a"});
    assert_eq!(display_title(0, &relays), "Relay pool");
    assert_eq!(display_title(1, &relays), "Relay-Pool");
}

/// WP1: an applied log line carries the id of the proposal that produced
/// it (the snapshot's parallel id track), so the row can offer the 💬
/// jump into the vote's discussion. A row with no known origin (legacy
/// dump, pre-id peer) carries none and must offer no jump.
#[test]
fn applied_log_lines_carry_their_patch_id() {
    let snap = molt_core::SurfaceSnapshot {
        surface: Surface::Memory,
        gated: true,
        applied: vec![
            serde_json::json!({"op": "add_note", "title": "a"}),
            serde_json::json!({"op": "add_note", "title": "b"}),
        ],
        read_mark: None,
        applied_ids: vec![Some(7), None],
        pending: Vec::new(),
        denied: 0,
        declined: Vec::new(),
        accepted: vec![ProposalView {
            id: ProposalId(7),
            surface: Surface::Memory,
            payload: serde_json::json!({"op": "add_note", "title": "a"}),
            approvals: 2,
            threshold: 2,
            state: molt_core::ProposalState::Applied,
            approved_by_me: true,
            declined_by_me: false,
            current: String::new(),
            proposed: String::new(),
            votes: vec![
                molt_core::MemberVote {
                    member: "petra".to_string(),
                    vote: molt_core::VoteState::Approved,
                    held: false,
                },
                molt_core::MemberVote {
                    member: "walter".to_string(),
                    vote: molt_core::VoteState::Approved,
                    held: false,
                },
            ],
            applied_at: 0,
            declined_at: 0,
            declined_by: String::new(),
            by: String::new(),
            mine: false,
            superseded: false,
            superseded_kind: None,
            pending_completion: false,
        withdrawn: false,
            sealing: false,
            void: None,
            advisories: Vec::new(),
            rendered: Vec::new(),
            moot: None,
            hold: None,
            hold_overridden: false,
            hold_heard_secs: None,
            hold_locked: false,
            precheck: Default::default(),
            sole_files: 0,
        }],
        channels: Vec::new(),
        has_archive: false,
        wiki_docs: 0,
        wiki_rev: 0,
        wiki_base_pending: None,
        vault: None,
        wallet: None,
        board: None,
    };
    let data = surface_data(0, Surface::Memory, &snap, "petra", None, &HashMap::new(), &HashMap::new());
    assert_eq!(data.log.len(), 2);
    assert_eq!(data.log[0].proposal_id, Some(7));
    assert_eq!(data.log[1].proposal_id, None);
    // the Accepted table: newest first, the proposal-backed row carries
    // its voters, the legacy row (unknown origin) only its title
    assert_eq!(data.accepted.len(), 2);
    assert_eq!(data.accepted[0].id, -1, "legacy row, no discussion jump");
    assert_eq!(
        data.accepted[0].decided_when, "-",
        "a row of unknown origin says its date is unknown"
    );
    assert_eq!(data.accepted[1].id, 7);
    assert_eq!(data.accepted[1].votes.len(), 2, "the block-proven voters");
}

/// The epoch invalidates a bundle read for a selection the user has
/// LEFT — that is the whole job. It used to invalidate on every newer
/// push start as well, which starved the pane (see
/// `an_overlapping_push_does_not_starve_the_one_it_overlaps`): a stale
/// bundle landing is a cosmetic revert one push later, an empty pane is
/// the user losing their chat.
#[test]
fn push_generation_guard_invalidates_stale_pushes() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-1", 0);
    let g1 = st.begin_push("ws-1").expect("current");
    assert!(st.is_current(g1), "a push for the current selection lands");
    // a selection change invalidates every in-flight push …
    st.select(ChannelRef::Topic {
        name: "budget".into(),
    });
    assert!(!st.is_current(g1));
    assert_eq!(
        st.selected,
        ChannelRef::Topic {
            name: "budget".into()
        }
    );
    // … and the counter moves across the workspace-switch reset, so an
    // old push can never match a freshly reset state
    let g2 = st.begin_push("ws-1").expect("current");
    st.enter_workspace("ws-2", 0);
    let g3 = st.begin_push("ws-2").expect("current");
    assert!(g3 > g2, "monotonic across enter_workspace resets");
    assert!(st.is_current(g3));
    assert!(!st.is_current(g2));
}

/// A workspace switch must not leak the previous workspace's channel
/// state into the next one: a stale Patch/Topic selection would filter
/// the new workspace's log until manually cleared, and the first-seen
/// stamps would misplace system lines. Same workspace → everything is
/// kept. (Unread counts live engine-side since B2 and reset with the
/// workspace there.)
#[test]
fn chat_ui_state_resets_on_workspace_switch() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-1", 0);
    st.selected = ChannelRef::Topic {
        name: "budget".to_string(),
    };
    st.first_seen.insert(4, 100);

    // the same workspace: selection and stamps survive
    st.enter_workspace("ws-1", 0);
    assert_eq!(
        st.selected,
        ChannelRef::Topic {
            name: "budget".to_string()
        }
    );
    assert_eq!(st.first_seen.get(&4), Some(&100));

    // a switch: back to Group, stamps gone, and the new identity sticks
    st.enter_workspace("ws-2", 0);
    assert_eq!(st.selected, ChannelRef::Group);
    assert!(st.first_seen.is_empty());
    st.selected = ChannelRef::Group;
    st.enter_workspace("ws-2", 0);
    assert!(st.first_seen.is_empty(), "no reset without a switch");
}

// ---- the chat pane's push epoch -----------------------------------

/// **Two overlapping pushes must BOTH be able to land.**
///
/// `push_surfaces` issues `MarkChannelRead` whenever the channel on
/// screen has unread messages; the engine event that causes starts the
/// next push while the current one is still reading. While `begin_push`
/// bumped the epoch, that made the reading push stale and it threw its
/// finished bundle away — so opening a chat with anything unread left
/// the pane EMPTY until some later burst happened to leave one push
/// unoverlapped. That is the bug this pins, and it is invisible to any
/// test that pushes one at a time.
#[test]
fn an_overlapping_push_does_not_starve_the_one_it_overlaps() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-1", 0);
    let a = st.begin_push("ws-1").expect("the active workspace");
    let b = st.begin_push("ws-1").expect("the MarkChannelRead echo");
    assert!(st.is_current(b), "the newer push lands");
    assert!(
        st.is_current(a),
        "…and so does the one it overlapped: both read the same selection, \
         so dropping either renders nothing at all"
    );
}

/// **THE first-open bug, from the user's own log.**
///
/// ```text
/// ui: workspace switch from= to=752… gen=2
/// ui: bundle gathered ws=752… gen=2 channel=group chat_rows=9
/// ui: bundle DROPPED as stale gen=2
/// ```
///
/// The bundle was RIGHT — nine rows — and was thrown away 38 ms later
/// because the epoch had moved. What moved it was the session mirror
/// refreshing the CREATE WIZARD's relay picker: opening a workspace
/// changes the dialable pool, `set_create_relays` bumped, and the
/// surfaces bundle in flight died of it. Only on the first open,
/// because the pool only changes once — which is exactly the reported
/// symptom.
///
/// The epoch is the SELECTION epoch. It exists so a bundle read for a
/// channel or workspace the user has left cannot land. A relay picker
/// the bundle does not even carry must not be able to invalidate it.
#[test]
fn unrelated_ui_state_cannot_stale_a_surfaces_bundle() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-1", 0);
    let in_flight = st.begin_push("ws-1").expect("current");

    // the session mirror refreshes the create wizard's relay picker —
    // which the surfaces bundle does not carry at all
    st.set_create_relays(vec!["wss://relay.example".to_string()]);
    assert!(
        st.is_current(in_flight),
        "the relay picker is not part of the bundle - it must not stale it"
    );

    // …and the things the bundle DOES carry still do
    let in_flight = st.begin_push("ws-1").expect("current");
    st.sort_members_by("name");
    assert!(
        !st.is_current(in_flight),
        "the members order IS in the bundle - a stale one would revert it"
    );
}

/// **A push reading for a workspace that is no longer open must not
/// land, and must not drag the state back to it.**
///
/// This is the empty chat on a first open. The workspace switch used to
/// ride `begin_push`, keyed on whatever session copy that push had read
/// — so a push that read the session BEFORE the open re-entered the
/// state as "no workspace" AFTER it, bumped the epoch past the good
/// push (whose bundle was then discarded) and landed its own empty one.
/// Switching surfaces forced a fresh push, which is why it looked like
/// the chat needed a nudge.
#[test]
fn a_push_that_read_the_session_before_an_open_cannot_land_after_it() {
    let mut st = ChatUiState::default();
    // …a push that read the session while nothing was open
    let stale = st.begin_push("").expect("nothing open is a state too");
    // …then the open lands, through the SESSION mirror
    st.enter_workspace("ws-1", 0);
    let fresh = st.begin_push("ws-1").expect("the open workspace");

    assert!(st.is_current(fresh), "the push that read the open workspace lands");
    assert!(!st.is_current(stale), "…and the one from before it does not");
    // the decisive part: the stale push cannot re-enter the old state
    assert_eq!(
        st.begin_push(""),
        None,
        "a push for a workspace that is not open renders nothing at all"
    );
    assert_eq!(st.workspace, "ws-1", "…and it did not drag the state back");
}

/// The epoch exists for ONE thing: a bundle read for a selection the
/// user has left must never land on the one they are looking at (it
/// would also mark the wrong channel read).
#[test]
fn a_push_read_for_another_selection_never_lands() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-1", 0);
    let in_flight = st.begin_push("ws-1").expect("current");
    st.select(ChannelRef::Topic { name: "budget".into() });
    assert!(
        !st.is_current(in_flight),
        "a bundle read for the previous channel must not land"
    );
    // …and a workspace switch is the same rule one level up
    let in_flight = st.begin_push("ws-1").expect("current");
    st.enter_workspace("ws-2", 0);
    assert!(
        !st.is_current(in_flight),
        "a bundle read against another workspace's log must not land"
    );
}

/// The chat offers exactly ONE view, and it is writable. The nav used
/// to carry two more: an Archive (the older half of the retention
/// window - an invisible cliff a conversation fell over at 3.5 days)
/// and the agent-facing "unread" slice, which broke the pane outright:
/// the GUI marks the on-screen channel read on every refresh, so it
/// emptied itself on sight, and the compose row is gated on the general
/// view, so there was nothing to write into either.
#[test]
fn the_chat_offers_one_writable_view() {
    assert_eq!(
        Surface::Chat.views().iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        ["today"],
        "a second chat view is a place a user can get stranded in"
    );
    assert_eq!(Surface::Chat.default_view(), "today");
    // …and the read slice stays available to an agent, off the nav
    assert!(molt_core::CHAT_READ_SLICES.contains(&"unread"));
}

/// Uploads-table row for the presentation tests. The DISPLAY strings
/// are deliberately misleading (they would sort the other way round),
/// pinning that date/size/expiry sort by the underlying numeric keys
/// and never the rendered labels.
fn upload(user: &str, name: &str, checksum: &str, ts: u64, bytes: u64) -> UploadRowData {
    UploadRowData {
        persistent: false,
        vote: String::new(),
        delete_vote: String::new(),
        mirrors: 1,
        mirror_held: 0,
        mirror_of: 0,
        only_on: String::new(),
        id: String::new(),
        user: user.to_string(),
        date: format!("{}", u64::MAX - ts),
        name: name.to_string(),
        kind: String::new(),
        size: format!("{} KiB", u64::MAX - bytes),
        available: true,
        online: true,
        // the cell shows a shortened prefix — the filter must still
        // match on the full value
        checksum: checksum.get(..4).unwrap_or(checksum).to_string(),
        expires: String::new(),
        status: String::new(),
        status_kind: 0,
        dl_own: -1.0,
        dl_sharer: -1.0,
        status_tip: String::new(),
        availability: String::new(),
        ts,
        bytes,
        expires_ts: ts,
        checksum_full: checksum.to_string(),
    }
}

#[test]
fn sort_uploads_text_columns_case_insensitive() {
    let mut rows = vec![
        upload("bob", "zeta.pdf", "CC99", 1, 1),
        upload("Alice", "Alpha.PDF", "0b11", 2, 2),
        upload("carol", "beta.txt", "aa22", 3, 3),
    ];
    rows[0].kind = "PDF".to_string();
    rows[1].kind = "zip".to_string();
    rows[2].kind = "Txt".to_string();
    rows[0].status = "\u{2713}".to_string();
    rows[1].status = "42 %".to_string();
    let users = |rows: &[UploadRowData]| -> Vec<String> {
        rows.iter().map(|r| r.user.clone()).collect()
    };
    sort_uploads(&mut rows, "user", true);
    assert_eq!(users(&rows), ["Alice", "bob", "carol"], "case-insensitive");
    sort_uploads(&mut rows, "user", false);
    assert_eq!(users(&rows), ["carol", "bob", "Alice"], "descending flips");
    sort_uploads(&mut rows, "file", true);
    assert_eq!(users(&rows), ["Alice", "carol", "bob"], "Alpha < beta < zeta");
    sort_uploads(&mut rows, "type", true);
    assert_eq!(users(&rows), ["bob", "carol", "Alice"], "pdf < txt < zip");
    sort_uploads(&mut rows, "checksum", true);
    assert_eq!(users(&rows), ["Alice", "carol", "bob"], "0b < aa < cc");
    sort_uploads(&mut rows, "download", true);
    assert_eq!(users(&rows), ["carol", "Alice", "bob"], "idle < 42 % < ✓");
}

#[test]
fn sort_uploads_numeric_columns_use_underlying_values() {
    // the rendered date/size labels would sort exactly the other way
    // round (see `upload`) — only the numeric keys give this order
    let mut rows = vec![
        upload("a", "x", "", 30, 10_240),
        upload("b", "y", "", 10, 2_048),
        upload("c", "z", "", 20, 900),
    ];
    let users = |rows: &[UploadRowData]| -> Vec<String> {
        rows.iter().map(|r| r.user.clone()).collect()
    };
    sort_uploads(&mut rows, "date", true);
    assert_eq!(users(&rows), ["b", "c", "a"], "oldest share first");
    sort_uploads(&mut rows, "date", false);
    assert_eq!(users(&rows), ["a", "c", "b"], "newest share first");
    sort_uploads(&mut rows, "size", true);
    assert_eq!(users(&rows), ["c", "b", "a"], "900 B < 2 KiB < 10 KiB");
    sort_uploads(&mut rows, "expires", true);
    assert_eq!(users(&rows), ["b", "c", "a"], "soonest expiry first");
    // an unknown/empty column keeps the current order
    sort_uploads(&mut rows, "", false);
    assert_eq!(users(&rows), ["b", "c", "a"]);
}

#[test]
fn filter_uploads_matches_user_name_or_checksum_case_insensitively() {
    let all = || {
        vec![
            upload("Alice", "report.pdf", "aabb1122", 1, 1),
            upload("bob", "photo.png", "ccdd3344", 2, 2),
        ]
    };
    assert_eq!(filter_uploads(all(), "").len(), 2, "empty needle = all");
    let f = filter_uploads(all(), "LICE");
    assert_eq!(f.len(), 1, "user match, case-insensitive");
    assert_eq!(f[0].user, "Alice");
    let f = filter_uploads(all(), "PHOTO");
    assert_eq!(f.len(), 1, "filename match");
    assert_eq!(f[0].user, "bob");
    // beyond the 4-char display prefix — must match the FULL checksum
    let f = filter_uploads(all(), "DD33");
    assert_eq!(f.len(), 1, "full-checksum match");
    assert_eq!(f[0].user, "bob");
    assert!(filter_uploads(all(), "zzz").is_empty(), "no match = empty");
}

/// Members-table row for the sort tests.
fn member(name: &str, id: &str, last_ts: u64, state: i32, uploads: i32) -> MemberRowData {
    MemberRowData {
        name: name.to_string(),
        id: id.to_string(),
        pk: id.to_string(),
        last: String::new(),
        last_ts,
        state,
        uploads,
        split: String::new(),
        image: String::new(),
        image_key: String::new(),
        desc: String::new(),
    }
}

#[test]
fn sort_members_by_name_uploads_and_presence() {
    let mut rows = vec![
        member("bob", "0b", 10_000, 0, 3),
        member("Alice", "aa", 9_700, 1, 10),
        member("carol", "", 0, 2, 2),
    ];
    let names = |rows: &[MemberRowData]| -> Vec<String> {
        rows.iter().map(|r| r.name.clone()).collect()
    };
    sort_members(&mut rows, "name", true);
    assert_eq!(names(&rows), ["Alice", "bob", "carol"], "case-insensitive");
    sort_members(&mut rows, "uploads", true);
    assert_eq!(names(&rows), ["carol", "bob", "Alice"], "2 < 3 < 10 numeric");
    sort_members(&mut rows, "uploads", false);
    assert_eq!(names(&rows), ["Alice", "bob", "carol"]);
    // "last" is the REAL stamp: most recent first, never-seen (0) at
    // the end — regardless of pill state
    sort_members(&mut rows, "last", true);
    assert_eq!(names(&rows), ["bob", "Alice", "carol"]);
    // unanchored (empty) identity cells sort last ascending
    sort_members(&mut rows, "id", true);
    assert_eq!(names(&rows), ["bob", "Alice", "carol"], "0b < aa < empty");
    sort_members(&mut rows, "", true);
    assert_eq!(names(&rows), ["bob", "Alice", "carol"], "unknown = keep");
}

/// The Members/Uploads tables' view state: clicking the active column
/// flips the direction, a new column starts ascending, and every
/// change bumps the push generation (stales in-flight bundles).
#[test]
fn org_sort_state_toggles_and_bumps_generation() {
    let mut st = ChatUiState::default();
    let g = st.generation;
    st.sort_uploads_by("size");
    assert_eq!(st.uploads_sort, "size");
    assert!(st.uploads_asc, "a fresh column starts ascending");
    st.sort_uploads_by("size");
    assert!(!st.uploads_asc, "the same column flips the direction");
    st.sort_uploads_by("user");
    assert_eq!(st.uploads_sort, "user");
    assert!(st.uploads_asc, "switching columns resets to ascending");
    st.sort_members_by("uploads");
    assert_eq!(st.members_sort, "uploads");
    assert!(st.members_asc);
    st.set_uploads_filter("alice".to_string());
    assert_eq!(st.uploads_filter, "alice");
    assert_eq!(st.generation, g + 5, "every change stales in-flight pushes");
}

/// The pure paging window behind the proposal-outcome lists (pending /
/// applied / declined): the page clamps into range (a shrunk list must
/// never show an empty page), and a list of at most one page reports
/// `page_count == 1` — the pager row hides on that.
#[test]
fn page_slice_windows_and_clamps() {
    // empty list: one (empty) page, never a panic range
    assert_eq!(page_slice(0, 0, 20), (0, 0, 0, 1));
    // exactly one page: untouched
    assert_eq!(page_slice(20, 0, 20), (0, 20, 0, 1));
    // one entry over: a second page holding the remainder
    assert_eq!(page_slice(21, 0, 20), (0, 20, 0, 2));
    assert_eq!(page_slice(21, 1, 20), (20, 21, 1, 2));
    // an out-of-range page clamps to the last one (the list shrank)
    assert_eq!(page_slice(21, 9, 20), (20, 21, 1, 2));
    // a full second page ends at the list end
    assert_eq!(page_slice(40, 1, 20), (20, 40, 1, 2));
    assert_eq!(page_slice(61, 3, 20), (60, 61, 3, 4));
}

/// The pager's UI-local state (ChatUiState, like the table sorts):
/// prev/next step per (surface, list) independently, below-zero
/// clamps at the first page, the push-time clamp re-bases a stored
/// page against the list's current length (and writes it back, so
/// the next step moves from the visible page), every step bumps the
/// push generation, and a workspace switch resets everything.
#[test]
fn list_page_state_steps_clamps_and_resets() {
    let mut st = ChatUiState::default();
    st.enter_workspace("ws-a", 0);
    let g = st.generation;
    st.page_list_by("organization", "declined", 1);
    st.page_list_by("organization", "declined", 1);
    assert_eq!(st.clamp_list_page("organization", "declined", 100), 2);
    assert_eq!(st.generation, g + 2, "every step stales in-flight pushes");
    // stepping below the first page clamps at zero
    st.page_list_by("organization", "declined", -9);
    assert_eq!(st.clamp_list_page("organization", "declined", 100), 0);
    // the clamp writes back: page 3 on a 2-page list re-bases to the
    // last page, and the next "prev" moves from THERE
    st.page_list_by("organization", "declined", 3);
    assert_eq!(st.clamp_list_page("organization", "declined", 30), 1);
    st.page_list_by("organization", "declined", -1);
    assert_eq!(st.clamp_list_page("organization", "declined", 30), 0);
    // per-(surface, list) independence
    st.page_list_by("memory", "applied", 1);
    assert_eq!(st.clamp_list_page("memory", "applied", 100), 1);
    assert_eq!(st.clamp_list_page("organization", "declined", 30), 0);
    // a workspace switch resets the pages with the rest of the state
    st.enter_workspace("ws-b", 0);
    assert_eq!(st.clamp_list_page("memory", "applied", 100), 0);
}

/// A gated surface's snapshot with `n` rows per paged list — only the
/// LENGTHS drive the paging, so the rows stay content-free.
fn outcome_snapshot(pending: usize, applied: usize, declined: usize) -> molt_core::SurfaceSnapshot {
    let votes = |n: usize| -> Vec<ProposalView> {
        (0..n)
            .map(|i| ProposalView {
                id: ProposalId(u64::try_from(i).unwrap_or(0)),
                surface: Surface::Organization,
                payload: serde_json::json!({"op": "add_note", "title": "n"}),
                approvals: 0,
                threshold: 2,
                state: ProposalState::Proposed,
                approved_by_me: false,
                declined_by_me: false,
                current: String::new(),
                proposed: String::new(),
                votes: Vec::new(),
                applied_at: 0,
                declined_at: 0,
                declined_by: String::new(),
                by: String::new(),
                mine: false,
                superseded: false,
                superseded_kind: None,
                pending_completion: false,
        withdrawn: false,
                sealing: false,
                void: None,
                advisories: Vec::new(),
                rendered: Vec::new(),
                moot: None,
                hold: None,
                hold_overridden: false,
                hold_heard_secs: None,
                hold_locked: false,
                precheck: Default::default(),
                sole_files: 0,
            })
            .collect()
    };
    molt_core::SurfaceSnapshot {
        surface: Surface::Organization,
        gated: true,
        applied: vec![serde_json::json!({"op": "add_note", "title": "a"}); applied],
        read_mark: None,
        applied_ids: vec![None; applied],
        pending: votes(pending),
        denied: 0,
        declined: votes(declined),
        accepted: Vec::new(),
        channels: Vec::new(),
        has_archive: false,
        wiki_docs: 0,
        wiki_rev: 0,
        wiki_base_pending: None,
        vault: None,
        wallet: None,
        board: None,
    }
}

/// **Every paged list re-bases on a push — Pending included.**
/// `mirror.rs` slices all three (pending / applied / declined), so all
/// three must clamp here too: a list the display clamps but the state
/// does not keeps stepping from a page the user cannot see, and the
/// pager reads as dead for as many clicks as the list shrank.
#[test]
fn a_push_re_bases_every_paged_list() {
    let mut st = ChatUiState::default();
    for list in ["pending", "applied", "declined"] {
        st.page_list_by("organization", list, 3);
    }
    let mut pages = HashMap::new();
    st.clamp_surface_pages("organization", &outcome_snapshot(60, 60, 60), &mut pages);
    for list in ["pending", "applied", "declined"] {
        assert_eq!(
            pages.get(&format!("organization:{list}")).copied(),
            Some(3),
            "{list}: page 4 of a 4-page list is in range"
        );
    }
    // the votes are decided, every list is down to one page
    let mut pages = HashMap::new();
    st.clamp_surface_pages("organization", &outcome_snapshot(2, 2, 2), &mut pages);
    for list in ["pending", "applied", "declined"] {
        assert_eq!(
            pages.get(&format!("organization:{list}")).copied(),
            Some(0),
            "{list}: a shrunk list re-bases onto its last page"
        );
        // …and the clamp wrote back: the next › steps from the page on
        // screen, not from the stale one
        st.page_list_by("organization", list, 1);
        assert_eq!(
            st.clamp_list_page("organization", list, 60),
            1,
            "{list}: the step moved from the visible page"
        );
    }
}

/// `temporary` + `persistent` uploads-table rows, mixed the way the
/// engine's read hands them over — only the LENGTHS drive the paging, so
/// the rows stay content-free.
fn upload_rows(temporary: usize, persistent: usize) -> Vec<UploadRowData> {
    (0..temporary + persistent)
        .map(|i| {
            let ts = u64::try_from(i).unwrap_or(0);
            UploadRowData {
                persistent: i >= temporary,
                ..upload("u", "f.pdf", "", ts, ts)
            }
        })
        .collect()
}

/// **The two Shared Files tables page independently.** 16 temporary and
/// 16 persistent shares are a 2-page table each (15 rows a page), and a
/// step on one leaves the other on its first page.
#[test]
fn the_two_upload_tables_page_independently() {
    let mut st = ChatUiState::default();
    let rows = || upload_rows(16, 16);
    let mut pages = HashMap::new();
    let (temporary, persistent) = st.split_uploads(rows(), &mut pages);
    assert_eq!(temporary.len(), 16, "the persist vote decides the table");
    assert_eq!(persistent.len(), 16);
    assert_eq!(pages.get("files:uploads").copied(), Some(0));
    assert_eq!(pages.get("files:persistent").copied(), Some(0));
    assert_eq!(
        page_slice(temporary.len(), 0, LIST_PAGE_SIZE),
        (0, 15, 0, 2),
        "16 rows are page 1 of 2 - the pager row shows"
    );
    st.page_list_by("files", "uploads", 1);
    let mut pages = HashMap::new();
    let _ = st.split_uploads(rows(), &mut pages);
    assert_eq!(pages.get("files:uploads").copied(), Some(1), "the step landed");
    assert_eq!(pages.get("files:persistent").copied(), Some(0), "…on that table only");
}

/// A push re-bases BOTH tables against their own filtered length: a
/// needle that narrows the list to three rows kills page 2, and the clamp
/// writes back, so the next › steps from the page on screen.
#[test]
fn a_push_re_bases_both_upload_tables_against_the_filtered_length() {
    let mut st = ChatUiState::default();
    st.page_list_by("files", "uploads", 1);
    st.page_list_by("files", "persistent", 1);
    let mut pages = HashMap::new();
    let _ = st.split_uploads(upload_rows(3, 3), &mut pages);
    assert_eq!(pages.get("files:uploads").copied(), Some(0));
    assert_eq!(pages.get("files:persistent").copied(), Some(0));
    st.page_list_by("files", "uploads", 1);
    let mut pages = HashMap::new();
    let _ = st.split_uploads(upload_rows(16, 16), &mut pages);
    assert_eq!(
        pages.get("files:uploads").copied(),
        Some(1),
        "the step moved from the visible page"
    );
}

/// A new needle or a new sort is a NEW list: both file tables snap back to
/// page 1. The members table's uploads-jump goes through the filter, so it
/// lands there too.
#[test]
fn a_filter_or_sort_change_resets_both_upload_pages() {
    let mut st = ChatUiState::default();
    let g = st.generation;
    for change in ["filter", "sort"] {
        st.page_list_by("files", "uploads", 2);
        st.page_list_by("files", "persistent", 2);
        if change == "filter" {
            st.set_uploads_filter("alice".to_string());
        } else {
            st.sort_uploads_by("size");
        }
        assert_eq!(st.clamp_list_page("files", "uploads", 100), 0, "{change}");
        assert_eq!(st.clamp_list_page("files", "persistent", 100), 0, "{change}");
    }
    assert_eq!(st.generation, g + 6, "the reset rides the change's own bump");
}

/// The Shared Files nav row: shares, the screen, or a vote on record keep
/// it - an open persist on a share that just aged out stays reachable.
#[test]
fn the_files_row_stays_for_votes_on_record() {
    use crate::surfaces::files_row_visible;
    assert!(!files_row_visible(0, false, false));
    assert!(files_row_visible(1, false, false));
    assert!(files_row_visible(0, true, false));
    assert!(files_row_visible(0, false, true));
}

/// **Every decided vote row says WHEN it was decided.** An accepted row
/// takes the apply stamp, a declined one its decline stamp, and a record
/// without either says so instead of showing an empty cell.
#[test]
fn a_decided_row_carries_its_decision_date() {
    let view = |state: ProposalState, applied_at: u64, declined_at: u64| ProposalView {
        id: ProposalId(1),
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_name", "value": "Chess Club" }),
        approvals: 2,
        threshold: 2,
        state,
        approved_by_me: false,
        declined_by_me: false,
        current: String::new(),
        proposed: String::new(),
        votes: Vec::new(),
        applied_at,
        declined_at,
        declined_by: String::new(),
        by: String::new(),
        mine: false,
        superseded: false,
        superseded_kind: None,
        pending_completion: false,
        withdrawn: false,
        sealing: false,
        void: None,
        advisories: Vec::new(),
        rendered: Vec::new(),
        moot: None,
        hold: None,
        hold_overridden: false,
        hold_heard_secs: None,
        hold_locked: false,
        precheck: Default::default(),
        sole_files: 0,
    };
    let ts = 1_750_000_000;
    let applied = proposal_row(0, &view(ProposalState::Applied, ts, 0));
    assert_eq!(applied.decided_when, stamp_label(ts), "the apply stamp");
    let declined = proposal_row(0, &view(ProposalState::Rejected, 0, ts - 60));
    assert_eq!(
        declined.decided_when,
        stamp_label(ts - 60),
        "the decline stamp"
    );
    assert_eq!(
        declined.declined_when,
        when_label(0, ts - 60),
        "the vote card keeps the relative label"
    );
    let unknown = proposal_row(0, &view(ProposalState::Applied, 0, 0));
    assert_eq!(unknown.decided_when, "-", "an unknown stamp says so");
}

/// The (re)join relay panel: the LINK's relays with this node's verdict on
/// each; only a usable one can be picked, a deselection survives a pool
/// refresh, a relay that becomes usable comes in picked, and a new link
/// starts over.
#[test]
fn the_link_relay_panel_picks_among_the_links_own_relays() {
    use molt_core::relay::RelayEntry;
    let s = |u: &str| u.to_string();
    let (onion, clear, gone) = (
        s("ws://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion"),
        s("wss://clear.example"),
        s("wss://gone.example"),
    );
    let mut st = crate::surfaces::ChatUiState::default();
    st.set_link("molt://a", vec![onion.clone(), clear.clone(), gone.clone()]);
    st.set_link_pool(
        vec![RelayEntry { url: onion.clone(), confirmed: true }, RelayEntry { url: clear.clone(), confirmed: true }],
        false,
    );
    let rows = |st: &crate::surfaces::ChatUiState| {
        st.link_rows().into_iter().map(|r| (r.url, r.picked, r.block, r.kind)).collect::<Vec<_>>()
    };
    assert_eq!(
        rows(&st),
        vec![(onion.clone(), true, 0, 0), (clear.clone(), false, 3, 1), (gone.clone(), false, 1, 1)]
    );
    assert_eq!(st.link_pick("molt://a"), Some(vec![]), "nothing deselected = no explicit pick");

    // clearnet goes on: the clearnet relay becomes usable AND picked
    st.set_link_pool(
        vec![RelayEntry { url: onion.clone(), confirmed: true }, RelayEntry { url: clear.clone(), confirmed: true }],
        true,
    );
    st.toggle_link_relay(&onion);
    assert_eq!(rows(&st)[1], (clear.clone(), true, 0, 1));
    assert_eq!(st.link_pick("molt://a"), Some(vec![clear.clone()]));
    // a blocked relay cannot be picked by a toggle
    st.toggle_link_relay(&gone);
    assert_eq!(st.link_pick("molt://a"), Some(vec![clear.clone()]));
    // the remaining pick goes dark: nothing to send, never "dial all"
    st.set_link_pool(
        vec![RelayEntry { url: onion.clone(), confirmed: true }, RelayEntry { url: clear.clone(), confirmed: true }],
        false,
    );
    assert_eq!(st.link_pick("molt://a"), None);
    // a workspace switch keeps the restore screen's panel
    st.enter_workspace("w", 0);
    assert_eq!(st.link_pick("molt://a"), None);
    // another link (the join wizard's own field) never inherits this pick
    assert_eq!(st.link_pick("molt://b"), Some(vec![]));
    st.set_link("molt://b", vec![onion.clone()]);
    assert_eq!(rows(&st), vec![(onion, true, 0, 0)]);
}

/// Adopting blocked relays: an onion one confirms outright, a clearnet or
/// local one waits for ONE exposure warning naming all of them; a usable
/// row is left alone.
#[test]
fn an_adopt_plan_confirms_onion_and_gathers_the_rest_for_one_warning() {
    use crate::surfaces::{AdoptPlan, LinkRelayRow};
    let row = |url: &str, block, kind| LinkRelayRow { url: url.into(), picked: block == 0, block, kind };
    let rows = [
        row("ws://a.onion", 1, 0),
        row("wss://b.example", 1, 1),
        row("wss://c.example", 0, 1),
        row("ws://192.168.1.2:7777", 2, 2),
        row("wss://d.example", 3, 1),
    ];
    assert_eq!(
        AdoptPlan::of(&rows),
        AdoptPlan {
            onion: vec!["ws://a.onion".into()],
            exposed: vec!["wss://b.example".into(), "ws://192.168.1.2:7777".into(), "wss://d.example".into()],
            clearnet: true,
            local: true,
        }
    );
    let onion_only = AdoptPlan::of(&rows[..1]);
    assert!(onion_only.exposed.is_empty() && !onion_only.clearnet && !onion_only.local);
}

/// **A discussion post refreshes its vote card.** The preview is a nested
/// model: compared by pointer every row would differ on every push, left
/// out of the comparison a new post would never reach the card.
#[test]
fn a_vote_cards_row_equality_follows_its_discussion_preview() {
    let line = |text: &str| TalkLineData {
        who: "mara".to_string(),
        text: text.to_string(),
        when: "now".to_string(),
    };
    let data = |talk: Vec<TalkLineData>| ProposalRowData { id: 7, talk, ..ProposalRowData::default() };
    let row = to_proposal_row(&data(vec![line("one")]));
    assert_eq!(row.talk.row_count(), 1);
    assert!(crate::models::proposal_row_eq(&row, &to_proposal_row(&data(vec![line("one")]))));
    assert!(!crate::models::proposal_row_eq(&row, &to_proposal_row(&data(vec![line("two")]))));
    assert!(!crate::models::proposal_row_eq(&row, &to_proposal_row(&data(Vec::new()))));
}

/// A pending row carries its vote's preview; a decided one does not.
#[test]
fn only_a_pending_row_carries_the_discussion_preview() {
    let snap = outcome_snapshot(1, 0, 1);
    let talk = HashMap::from_iter(snap.pending.iter().chain(&snap.declined).map(|p| {
        (p.id.0, vec![TalkLineData { who: "mara".into(), text: "one".into(), when: String::new() }])
    }));
    let data = surface_data(0, Surface::Organization, &snap, "walter", None, &HashMap::new(), &talk);
    assert_eq!(data.pending[0].talk.len(), 1);
    assert!(data.declined[0].talk.is_empty());
}

/// The Organization overview's seat table: where each seat stands.
#[test]
fn the_seat_table_reads_heights_files_and_presence() {
    use crate::surfaces::{seat_rows, SeatRowData};
    use molt_core::SeatSync;
    let now = 1_800_000_000;
    let seat = |member: &str, last_seen: u64, height: Option<u64>, signed: Option<u64>, files: u32| SeatSync {
        member: member.into(),
        last_seen,
        height,
        signed,
        files,
        ..SeatSync::default()
    };
    let seats = vec![
        seat("ana", now, Some(303), Some(300), 2),
        seat("bo", now - 7_200, Some(305), None, 0),
        seat("cy", 0, None, None, 1),
    ];
    let rows = seat_rows(&seats, 3, "ana", 0, now, &HashMap::new());
    let row = |m: &str| rows.iter().find(|r| r.member == m).expect("a row").clone();
    assert_eq!(
        row("ana"),
        SeatRowData {
            member: "ana".into(),
            me: true,
            active: true,
            seen: "just now".into(),
            height: "303".into(),
            ahead: false,
            signed: "300".into(),
            files: "2 / 3".into(),
            build: "?".into(),
            ..SeatRowData::default()
        }
    );
    let bo = row("bo");
    assert_eq!((bo.active, bo.seen.as_str(), bo.height.as_str(), bo.ahead), (false, "2 h ago", "305", true));
    assert_eq!((bo.signed.as_str(), bo.files.as_str()), ("-", "0 / 3"));
    let cy = row("cy");
    assert_eq!((cy.active, cy.height.as_str(), cy.files.as_str()), (false, "-", "1 / 3"));
    assert_eq!(seat_rows(&seats, 0, "ana", 0, now, &HashMap::new())[0].files, "-", "no persistent file, nothing to count");
}

/// Build, reported head and the two faults an operator must see: a head
/// on another branch (only where this node has that height) and a seat
/// whose messages this node drops as already seen.
#[test]
fn the_seat_table_shows_build_head_and_faults() {
    use crate::surfaces::seat_rows;
    use molt_core::SeatSync;
    let now = 1_800_000_000;
    let seat = |member: &str, height: u64, head: Option<(u64, &str)>| SeatSync {
        member: member.into(),
        last_seen: now,
        height: Some(height),
        build: Some("0.1.2".to_string()),
        head_height: head.map(|h| h.0),
        head_hash: head.map(|h| h.1.to_string()),
        ..SeatSync::default()
    };
    let local = HashMap::from([(5u64, "aaaaaaaaaaaa77".to_string()), (4, "bbbbbbbbbbbb00".to_string())]);
    let seats = vec![
        seat("ana", 5, Some((5, "aaaaaaaaaaaa"))),
        seat("bo", 5, Some((5, "cccccccccccc"))),
        seat("cy", 6, Some((6, "dddddddddddd"))),
        seat("di", 5, Some((4, "bbbbbbbbbbbb"))),
        SeatSync { build: None, dup_streak: 3, ..seat("ed", 5, None) },
        SeatSync { diverged: true, ..seat("fa", 5, None) },
        SeatSync { acked_floor: Some(40), pins_floor: true, ..seat("go", 5, None) },
    ];
    let rows = seat_rows(&seats, 0, "ana", 0, now, &local);
    let row = |m: &str| rows.iter().find(|r| r.member == m).expect("a row").clone();
    let ana = row("ana");
    assert_eq!((ana.build.as_str(), ana.hash.as_str(), ana.fork, ana.note.as_str()), ("0.1.2", "aaaaaa", false, ""));
    let bo = row("bo");
    assert_eq!((bo.hash.as_str(), bo.fork, bo.note.as_str()), ("cccccc", true, "other branch at 5"));
    let cy = row("cy");
    assert_eq!((cy.hash.as_str(), cy.fork), ("dddddd", false), "a height this node lacks proves nothing");
    let di = row("di");
    assert_eq!((di.height.as_str(), di.hash.as_str(), di.fork), ("5", "", false), "the hash names its own height only");
    let ed = row("ed");
    assert_eq!((ed.build.as_str(), ed.hash.as_str()), ("?", ""));
    assert_eq!(ed.note, "many repeats from this seat - fetch its history again if messages are missing");
    assert!(ed.note_tip == "Likely a restore this node missed", "{}", ed.note_tip);
    let fa = row("fa");
    assert_eq!((fa.fork, fa.note.as_str()), (true, "other branch"));
    assert_eq!(row("go").note, "not acknowledging", "the seat this node's tail waits for");
    let de = seat_rows(&seats, 0, "ana", 1, now, &local);
    assert_eq!(de[1].note, "anderer Zweig bei 5");
    assert_eq!(de[4].note, "viele Wiederholungen von diesem Sitz - Verlauf neu holen, wenn Nachrichten fehlen");
    assert_eq!(de[6].note, "bestätigt nicht");
}

/// A seat counts as fetching while this node holds its inbound stream.
#[test]
fn a_held_seat_reads_as_fetching_and_a_dropped_one_as_dropped() {
    use crate::surfaces::{mark_held, seat_rows};
    use molt_core::{InboundHeld, SeatSync};
    let seats = vec![
        SeatSync { member: "ana".into(), ..SeatSync::default() },
        SeatSync { member: "bo".into(), dup_streak: 2, ..SeatSync::default() },
    ];
    let mut rows = seat_rows(&seats, 0, "ana", 0, 0, &HashMap::new());
    assert_eq!((rows[0].dropped, rows[1].dropped), (false, true));
    mark_held(&mut rows, 0, &[InboundHeld { member: "bo".into(), from_start: true, ..InboundHeld::default() }]);
    assert_eq!((rows[0].fetching, rows[1].fetching), (false, true));
    mark_held(&mut rows, 0, &[InboundHeld { member: "bo".into(), ..InboundHeld::default() }]);
    assert!(!rows[1].fetching, "an ordinary gap is no resync");
    assert!(!rows[1].held, "nor a hold that needs the operator");
}

/// A hold whose row names a remedy says so on the seat's row, once, in
/// both languages; a re-fetch that stalls says fetching instead.
#[test]
fn a_hold_that_names_its_remedy_marks_the_row() {
    use crate::surfaces::{mark_held, seat_rows};
    use molt_core::{InboundHeld, SeatSync};
    let seats: Vec<SeatSync> =
        ["ana", "bo", "cy"].iter().map(|m| SeatSync { member: (*m).into(), ..SeatSync::default() }).collect();
    let stalled = |m: &str, from_start| InboundHeld {
        member: m.into(),
        remedy: "resync_seat".into(),
        from_start,
        ..InboundHeld::default()
    };
    let held = [stalled("bo", false), stalled("cy", true)];
    let mut rows = seat_rows(&seats, 0, "ana", 0, 0, &HashMap::new());
    mark_held(&mut rows, 0, &held);
    assert_eq!(
        rows.iter().map(|r| (r.held, r.fetching, r.note.as_str())).collect::<Vec<_>>(),
        [(false, false, ""), (true, false, "messages held here"), (true, true, "messages held here")]
    );
    let mut de = seat_rows(&seats, 0, "ana", 1, 0, &HashMap::new());
    mark_held(&mut de, 1, &held);
    assert_eq!(de[1].note, "Nachrichten hier zurückgehalten");
}

/// An open vote of a seat whose frames this node holds back reads as its
/// own pill state.
#[test]
fn an_open_vote_held_here_is_its_own_state() {
    use molt_core::{MemberVote, VoteState};
    let vote = |member: &str, vote, held| MemberVote { member: member.into(), vote, held };
    let view = molt_core::ProposalView {
        votes: vec![
            vote("a", VoteState::Approved, false),
            vote("b", VoteState::Open, false),
            vote("c", VoteState::Open, true),
            vote("d", VoteState::Declined, false),
        ],
        ..super::channels::view_of(4, "a", ProposalState::Proposed)
    };
    let row = proposal_row(0, &view);
    let stances: Vec<i32> = row.votes.iter().map(|(_, s)| *s).collect();
    assert_eq!(stances, [1, 0, 3, 2]);
}

#[test]
fn mixed_builds_need_two_known_versions_or_an_unknown_beside_a_known_one() {
    use crate::surfaces::builds_mixed;
    use molt_core::SeatSync;
    let with = |b: &[Option<&str>]| -> Vec<SeatSync> {
        b.iter().map(|b| SeatSync { build: b.map(str::to_string), ..SeatSync::default() }).collect()
    };
    assert!(!builds_mixed(&with(&[Some("0.1.2"), Some("0.1.2")])));
    assert!(builds_mixed(&with(&[Some("0.1.2"), Some("0.1.3")])));
    assert!(builds_mixed(&with(&[Some("0.1.2"), None])));
    assert!(!builds_mixed(&with(&[None, None])), "nothing known, nothing to compare");
}

/// The block format row: new from its height on, else waiting for the one
/// seat the engine names, else ready; hidden outside a chain republic.
#[test]
fn the_block_format_row_names_its_state_and_who_holds_it_back() {
    use crate::surfaces::{block_format_row, builds_note};
    assert_eq!(block_format_row(0, true, true, 12, ""), (1, "v2 (since block 12)".to_string(), String::new()));
    assert_eq!(block_format_row(1, true, true, 12, ""), (1, "v2 (seit Block 12)".to_string(), String::new()));
    assert_eq!(
        block_format_row(0, true, false, 0, "bo runs an older build"),
        (2, "v1 - waiting for bo".to_string(), "bo runs an older build".to_string())
    );
    assert_eq!(
        block_format_row(1, true, false, 0, "bo has not announced"),
        (2, "v1 - wartet auf bo".to_string(), "bo hat sich noch nicht gemeldet".to_string())
    );
    assert_eq!(block_format_row(0, true, false, 0, "").0, 3);
    assert_eq!(block_format_row(0, false, false, 0, "").0, 0);
    assert_eq!(
        builds_note(0, &[], true, 0, "bo runs an older build"),
        "Seats run different versions - bo holds back block format v2"
    );
    assert_eq!(builds_note(0, &[], true, 5, ""), "", "on: the plain line");
    assert_eq!(builds_note(0, &[], false, 0, "bo runs an older build"), "", "no mixed builds, no line");
    let seats = |s: &[&str]| s.iter().map(ToString::to_string).collect::<Vec<_>>();
    // on, and a seat that went back: it is named whatever else holds
    assert_eq!(builds_note(0, &seats(&["bo"]), true, 5, ""), "bo runs an older build and can no longer follow");
    assert_eq!(builds_note(1, &seats(&["bo", "cy"]), false, 5, ""), "bo, cy laufen mit älterem Build und können nicht mehr folgen");
    // an open restore names no seat
    assert_eq!(
        block_format_row(1, true, false, 0, "a restore is open"),
        (2, "v1 - wartet".to_string(), "eine Wiederherstellung ist offen".to_string())
    );
    assert_eq!(block_format_row(0, true, false, 0, "a restore is open").1, "v1 - waiting");
    assert_eq!(builds_note(0, &[], true, 0, "a restore is open"), "", "the plain line");
}

/// On but the enabling block cut away: plain "new"; off: old, whatever
/// the height says.
#[test]
fn the_block_format_row_reads_the_on_flag() {
    use crate::surfaces::block_format_row;
    assert_eq!(block_format_row(0, true, true, 0, ""), (1, "v2".to_string(), String::new()));
    assert_eq!(block_format_row(1, true, true, 0, ""), (1, "v2".to_string(), String::new()));
    assert_eq!(block_format_row(0, true, true, 1, "").1, "v2 (since block 1)");
    assert_eq!(block_format_row(0, true, false, 0, "bo runs an older build").1, "v1 - waiting for bo");
}

/// A seat whose restore stays unfinished past the normal few seconds is
/// marked; a flag that just came on is not.
#[test]
fn an_unfinished_restore_is_marked_once_it_lasts() {
    use crate::surfaces::{mark_unfinished, seat_rows, settle_unfinished};
    let mut since = HashMap::new();
    let flagged = vec!["bo".to_string()];
    assert!(settle_unfinished(&mut since, &flagged, 100).is_empty(), "just on: quiet");
    assert!(settle_unfinished(&mut since, &flagged, 105).is_empty());
    assert_eq!(settle_unfinished(&mut since, &flagged, 111), ["bo".to_string()].into_iter().collect());
    assert!(settle_unfinished(&mut since, &[], 112).is_empty(), "cleared: gone");
    assert!(settle_unfinished(&mut since, &flagged, 113).is_empty(), "a new episode waits again");

    let seats = vec![
        molt_core::SeatSync { member: "ana".into(), ..molt_core::SeatSync::default() },
        molt_core::SeatSync { member: "bo".into(), dup_streak: 2, ..molt_core::SeatSync::default() },
    ];
    let shown = ["bo".to_string()].into_iter().collect();
    let mut rows = seat_rows(&seats, 0, "ana", 0, 0, &HashMap::new());
    mark_unfinished(&mut rows, 0, &shown);
    assert_eq!(rows[0].note, "");
    assert_eq!(
        rows[1].note,
        "restore unfinished - create a new link\nmany repeats from this seat - fetch its history again if messages are missing",
        "the restore before the repeats"
    );
    let mut de = seat_rows(&seats[..1], 0, "ana", 1, 0, &HashMap::new());
    mark_unfinished(&mut de, 1, &["ana".to_string()].into_iter().collect());
    assert_eq!(de[0].note, "Wiederherstellung unvollständig - neuen Link erstellen");
}

/// A seat this node is behind on says so, unless its history is already
/// being fetched.
#[test]
fn a_seat_this_node_is_behind_on_is_marked() {
    use crate::surfaces::{mark_behind, seat_rows};
    let seats: Vec<molt_core::SeatSync> = ["ana", "bo", "cy"]
        .iter()
        .map(|m| molt_core::SeatSync { member: (*m).into(), ..molt_core::SeatSync::default() })
        .collect();
    let mut rows = seat_rows(&seats, 0, "ana", 0, 0, &HashMap::new());
    rows[2].fetching = true;
    mark_behind(&mut rows, 0, &["bo".to_string(), "cy".to_string()]);
    assert_eq!(rows[0].note, "");
    assert_eq!(rows[1].note, "behind");
    assert_eq!(rows[2].note, "", "fetching already says it");
    let mut de = seat_rows(&seats[1..2], 0, "ana", 1, 0, &HashMap::new());
    mark_behind(&mut de, 1, &["bo".to_string()]);
    assert_eq!(de[0].note, "liegt zurück");
}

/// A catch-up reads as progress on its seat's row, in place of `behind`;
/// a seat asking this node for its seqs is marked for a minute.
#[test]
fn a_long_catch_up_reads_on_the_seat_row_both_ways() {
    use crate::surfaces::{mark_behind, mark_catch_up, seat_rows};
    use molt_core::{InboundHeld, SeatSync};
    let seat = |m: &str, asked: Option<u64>| SeatSync { member: m.into(), gap_asked_at: asked, ..SeatSync::default() };
    let seats = vec![seat("ana", None), seat("bo", None), seat("cy", Some(1_000)), seat("di", Some(900))];
    let held = [
        InboundHeld { member: "bo".into(), frontier: 412, known: 1000, owed_since: 50, ..InboundHeld::default() },
        InboundHeld { member: "di".into(), frontier: 7, known: 9, ..InboundHeld::default() },
    ];
    let mut rows = seat_rows(&seats, 0, "ana", 0, 1_030, &HashMap::new());
    mark_behind(&mut rows, 0, &["bo".to_string()]);
    mark_catch_up(&mut rows, 0, &held, &seats, 1_030);
    assert_eq!(
        rows.iter().map(|r| r.note.as_str()).collect::<Vec<_>>(),
        ["", "catching up 412/1000", "catching up on this node", ""],
        "nothing owed and an ask older than a minute say nothing"
    );
    let mut de = seat_rows(&seats, 0, "ana", 1, 1_030, &HashMap::new());
    mark_catch_up(&mut de, 1, &held, &seats, 1_030);
    assert_eq!((de[1].note.as_str(), de[2].note.as_str()), ("holt nach 412/1000", "holt bei diesem Knoten nach"));
}

/// A files vote this seat can never approve: approve greys with the
/// mark, the reason rides as the tooltip, the list knows it.
#[test]
fn a_moot_files_vote_is_marked_with_its_reason() {
    let view = |moot: Option<&str>| molt_core::ProposalView {
        surface: Surface::Files,
        payload: serde_json::json!({ "op": "persist", "name": "a.pdf", "id": "00" }),
        moot: moot.map(str::to_string),
        ..super::channels::view_of(4, "a", ProposalState::Proposed)
    };
    let row = proposal_row(0, &view(Some("expired")));
    assert!(row.moot);
    assert_eq!(row.blocked, "moot here - decline or withdraw");
    assert_eq!(row.blocked_tip, "the share expired here");
    let de = proposal_row(1, &view(Some("persistent")));
    assert_eq!((de.blocked.as_str(), de.blocked_tip.as_str()), ("hier gegenstandslos - ablehnen oder zurückziehen", "hier schon dauerhaft"));
    for (code, en) in [("gone", "the shared file is gone here"), ("deleted", "the share was deleted by a vote")] {
        assert_eq!(proposal_row(0, &view(Some(code))).blocked_tip, en);
    }
    let fine = proposal_row(0, &view(None));
    assert!(!fine.moot && fine.blocked.is_empty());
}

/// 24: a restore card renders the engine's count of files only its seat
/// holds, in both languages; `proposal_row` is the one renderer the
/// Organization table and the decision header share.
#[test]
fn a_restore_card_renders_the_files_only_its_seat_holds() {
    let view = |sole_files: u32| molt_core::ProposalView {
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "restore_member", "member": "b" }),
        sole_files,
        ..super::channels::view_of(4, "a", ProposalState::Proposed)
    };
    for (lang, n, note) in [
        (0, 2, "2 persistent files only on b"),
        (1, 2, "2 dauerhafte Dateien nur auf b"),
        (0, 1, "1 persistent file only on b"),
        (1, 1, "1 dauerhafte Datei nur auf b"),
    ] {
        let row = proposal_row(lang, &view(n));
        assert_eq!((row.notes.as_str(), row.notes_bad), (note, true));
    }
    let none = proposal_row(0, &view(0));
    assert_eq!((none.notes.as_str(), none.notes_bad), ("", false));
}

/// Gap 13: a features vote no seat here can sign reads like a moot files vote.
#[test]
fn a_moot_vault_enable_is_marked_with_its_reason() {
    let view = molt_core::ProposalView {
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_features", "value": "memory vault" }),
        moot: Some("no_vault".to_string()),
        ..super::channels::view_of(4, "a", ProposalState::Proposed)
    };
    let row = proposal_row(0, &view);
    assert!(row.moot);
    assert_eq!((row.blocked.as_str(), row.blocked_tip.as_str()), ("moot here - decline or withdraw", "this republic cannot hold a vault"));
    let de = proposal_row(1, &view);
    assert_eq!(de.blocked_tip, "diese Republik kann keinen Vault haben");
}

/// "Who decides" names the republic's own rule.
#[test]
fn the_switch_names_the_republic_s_rule() {
    assert_eq!(crate::surfaces::who_decides(0, 2, 3), "2 of 3 members must agree.");
    assert_eq!(crate::surfaces::who_decides(1, 2, 3), "2 von 3 Mitgliedern müssen zustimmen.");
    assert_eq!(crate::surfaces::who_decides(0, 0, 0), "", "no rule known: the generic line");
}

/// The vote that turns the format on is titled and explained as such.
#[test]
fn the_block_format_vote_reads_as_what_it_does() {
    let payload = serde_json::json!({ "op": "set_features", "value": " memory block-v2" });
    assert_eq!(display_title(0, &payload), "Block format v2");
    assert_eq!(display_title(1, &payload), "Blockformat v2");
    assert_eq!(display_title(0, &serde_json::json!({ "op": "set_features", "value": " memory" })), "Features");
    assert_eq!(crate::labels::feature_name(0, "block-v2"), "One block per decision (v2)");
    assert_eq!(crate::labels::feature_name(1, "block-v2"), "Ein Block pro Entscheidung (v2)");
    assert_eq!(crate::labels::feature_name(0, molt_core::chain::RANK_FEATURE), "Checkpoints and restores win ties");
    assert_eq!(
        crate::labels::feature_name(1, molt_core::chain::RANK_FEATURE),
        "Checkpoints und Wiederherstellungen gewinnen Gleichstände"
    );
    assert_eq!(crate::labels::feature_name(0, molt_core::chain::FINAL_HOLD_FEATURE), "Final blocks stay");
    assert_eq!(crate::labels::feature_name(1, molt_core::chain::FINAL_HOLD_FEATURE), "Finale Blöcke bleiben");
}

/// The branch diagnostics: one line per fork, ours named, the tables
/// flag what cannot be undone.
#[test]
fn fork_lines_and_rows_render_both_languages() {
    use molt_core::branch::{BranchBlockRow, BranchStatusView, BranchView, ForkView};
    let status = BranchStatusView {
        forks: vec![ForkView {
            base_height: 7,
            branches: vec![
                BranchView {
                    head_height: 9,
                    head_hash: "abcdef12".to_string(),
                    own: true,
                    blocks: vec![BranchBlockRow {
                        height: 8,
                        kind: "membership".to_string(),
                        op: "restore".to_string(),
                        risk: "flagged".to_string(),
                        ..BranchBlockRow::default()
                    }],
                    ..BranchView::default()
                },
                BranchView { head_height: 8, head_hash: "123456ab".to_string(), ..BranchView::default() },
            ],
            ..ForkView::default()
        }],
        ..BranchStatusView::default()
    };
    assert_eq!(crate::branches::fork_lines(0, &status), ["At block 7: ours 9 · abcdef, other 8 · 123456"]);
    assert_eq!(crate::branches::fork_lines(1, &status), ["Bei Block 7: unser 9 · abcdef, anderer 8 · 123456"]);
    let rows = crate::branches::branch_rows(1, &status);
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[1].text.as_str(), rows[1].flag.as_str()), ("8 · Mitgliedschaft restore", "prüfen"));
    assert!(rows[0].heading && rows[2].heading);
}

/// Several hints for one seat stack, most severe first: another branch,
/// an unfinished restore, repeats, behind.
#[test]
fn a_seats_hints_stack_most_severe_first() {
    use crate::surfaces::{mark_behind, mark_unfinished, seat_rows};
    let seats = vec![
        molt_core::SeatSync { member: "ana".into(), ..molt_core::SeatSync::default() },
        molt_core::SeatSync { member: "bo".into(), dup_streak: 2, diverged: true, ..molt_core::SeatSync::default() },
    ];
    let mut rows = seat_rows(&seats, 0, "ana", 0, 0, &HashMap::new());
    mark_unfinished(&mut rows, 0, &["bo".to_string()].into_iter().collect());
    mark_behind(&mut rows, 0, &["bo".to_string()]);
    let lines: Vec<&str> = rows[1].note.lines().collect();
    assert_eq!(
        lines,
        [
            "other branch",
            "restore unfinished - create a new link",
            "many repeats from this seat - fetch its history again if messages are missing",
            "behind",
        ]
    );
}

#[test]
fn the_chat_mark_names_the_last_displayed_message_and_only_the_shown_ids() {
    use molt_core::{ChannelRef, ChatKind, ChatMessage, Command, MessageId};
    let mut snap = outcome_snapshot(0, 0, 0);
    snap.surface = Surface::Chat;
    let group = ChannelRef::Group;
    for n in [2, 1, 3] {
        let mut m = ChatMessage::text(MessageId([n; 16]), "peer", "row", 7);
        if n == 3 {
            m.kind = ChatKind::Wake;
        }
        snap.applied.push(serde_json::to_value(m).expect("line"));
    }
    snap.read_mark = Some(vec![MessageId([2; 16]), MessageId([1; 16])]);
    let cmd = crate::surfaces::shown_mark(&group, &snap).expect("mark");
    let Command::MarkChannelRead { channel, up_to, read_mark: Some(ids) } = cmd else { panic!("mark") };
    assert_eq!(channel, group);
    assert_eq!(up_to, MessageId([1; 16]).to_string());
    assert_eq!(ids, [MessageId([2; 16]), MessageId([1; 16])]);
    snap.applied.drain(..2);
    snap.read_mark = Some(Vec::new());
    assert!(crate::surfaces::shown_mark(&group, &snap).is_none());
}
