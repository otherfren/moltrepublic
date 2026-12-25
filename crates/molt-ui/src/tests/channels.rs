// SPDX-License-Identifier: GPL-3.0-or-later
//! The chat bus's channel projection and the proposal cache.

use super::*;

#[test]
fn derive_channels_lists_only_open_vote_discussions() {
    let known_of = |title: &str, fate: KnownFate| KnownProposal {
        payload: serde_json::json!({"op": "add_note", "title": title}),
        surface: Surface::Memory,
        approvals: 1,
        threshold: 2,
        fate,
    };
    let infos = vec![
        ChannelInfo {
            channel: ChannelRef::Topic { name: "zeta".into() },
            count: 4,
            last_ts: 40,
            state: None,
            unread: 0,
            ..ChannelInfo::default()
        },
        ChannelInfo {
            channel: ChannelRef::Patch { id: ProposalId(7) },
            count: 1,
            last_ts: 30,
            state: None,
            unread: 0,
            ..ChannelInfo::default()
        },
        ChannelInfo {
            channel: ChannelRef::Patch { id: ProposalId(5) },
            count: 2,
            last_ts: 20,
            state: Some(ProposalState::Applied),
            unread: 0,
            ..ChannelInfo::default()
        },
        ChannelInfo {
            channel: ChannelRef::Patch { id: ProposalId(3) },
            count: 5,
            last_ts: 10,
            state: Some(ProposalState::Proposed),
            unread: 0,
            ..ChannelInfo::default()
        },
        ChannelInfo {
            channel: ChannelRef::Group,
            count: 9,
            last_ts: 50,
            state: None,
            unread: 0,
            ..ChannelInfo::default()
        },
    ];
    let known = HashMap::from([
        (3u64, known_of("raise budget", KnownFate::Pending)),
        (5u64, known_of("sealed one", KnownFate::Applied)),
    ]);
    let unread = HashMap::from([("patch:3".to_string(), 2usize), ("group".to_string(), 1)]);
    let rows = derive_channels(0, &infos, &known, &unread, 0);
    // topics first (a human named them), then the discussions of OPEN
    // votes. No group row - the Gruppe nav view covers it - and no
    // sealed/closed votes or unknown proposals: a discussion is
    // vote-bound and dies with its vote.
    //
    // The TOPIC row is the one this list lost once, and losing it made
    // the New-topic button a trapdoor: the channel existed and held
    // messages with nowhere to click back to.
    assert_eq!(
        rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["topic:zeta", "patch:3"],
        "the topic keeps its row; only the open vote's discussion survives"
    );
    assert_eq!(rows[0].label, "zeta", "a topic is labelled by its name");
    assert_eq!(rows[1].label, "raise budget", "patch title from proposal state");
    assert_eq!(rows[1].unread, 2);
    // nothing open → no rows (the sidebar hides the whole section)
    let rows = derive_channels(0, &[], &HashMap::new(), &HashMap::new(), 0);
    assert!(rows.is_empty());
}

#[test]
fn vote_jump_targets_the_hosting_surface_and_fate_view() {
    let known_of = |surface: Surface, fate: KnownFate| KnownProposal {
        payload: serde_json::json!({"op": "add_note", "title": "t"}),
        surface,
        approvals: 0,
        threshold: 2,
        fate,
    };
    let known = HashMap::from([
        (5u64, known_of(Surface::Organization, KnownFate::Pending)),
        (6u64, known_of(Surface::Organization, KnownFate::Closed)),
        (7u64, known_of(Surface::Memory, KnownFate::Pending)),
        (8u64, known_of(Surface::Organization, KnownFate::Applied)),
        (9u64, known_of(Surface::Files, KnownFate::Pending)),
        (10u64, known_of(Surface::Files, KnownFate::Closed)),
        (11u64, known_of(Surface::Files, KnownFate::Applied)),
        (12u64, known_of(Surface::Memory, KnownFate::Closed)),
        (13u64, known_of(Surface::Memory, KnownFate::Applied)),
        (14u64, known_of(Surface::Quests, KnownFate::Pending)),
        (15u64, known_of(Surface::Quests, KnownFate::Closed)),
    ]);
    let jump = |id: u64| vote_jump_command(&ChannelRef::Patch { id: ProposalId(id) }, &known);
    let view_of = |id: u64| match jump(id) {
        Some(Command::SelectView { surface, view }) => Some((surface, view)),
        _ => None,
    };
    // only a patch channel has a vote to jump back to
    assert!(vote_jump_command(&ChannelRef::Group, &known).is_none());
    let topic = ChannelRef::Topic { name: "zeta".to_string() };
    assert!(vote_jump_command(&topic, &known).is_none());
    // Organization: pending / declined / accepted (WP1: an applied vote's
    // row lives in the accepted view)
    assert_eq!(view_of(5), Some((Surface::Organization, "pending".to_string())));
    assert_eq!(view_of(6), Some((Surface::Organization, "declined".to_string())));
    assert_eq!(view_of(8), Some((Surface::Organization, "accepted".to_string())));
    // Shared Files hosts its cards in the SAME three outcome views —
    // a plain surface selection would land on Temporary Uploads, where
    // there is no ballot (reported 2026-09-04)
    assert_eq!(view_of(9), Some((Surface::Files, "pending".to_string())));
    assert_eq!(view_of(10), Some((Surface::Files, "declined".to_string())));
    assert_eq!(view_of(11), Some((Surface::Files, "accepted".to_string())));
    // Memory: its cards sit in "proposals", its outcomes in accepted/denied
    // (the main view is the wiki, no ballot there either)
    assert_eq!(view_of(7), Some((Surface::Memory, "proposals".to_string())));
    assert_eq!(view_of(12), Some((Surface::Memory, "denied".to_string())));
    assert_eq!(view_of(13), Some((Surface::Memory, "accepted".to_string())));
    // a surface without split outcome views shows every fate in "proposals"
    assert_eq!(view_of(14), Some((Surface::Quests, "proposals".to_string())));
    assert_eq!(view_of(15), Some((Surface::Quests, "proposals".to_string())));
    // a cache miss (this UI never saw the proposal) falls back to the
    // Organization pending view — never a dead button
    assert_eq!(view_of(99), Some((Surface::Organization, "pending".to_string())));
}

/// Review finding: the read contract's `pending` is Proposed-only, so
/// the moment a proposal seals (or closes) it vanishes from every read
/// and the patch channel degraded to "#id" with no state line. The
/// UI-side cache must keep the title and resolve the fate from the
/// applied log the UI already reads.
#[test]
fn patch_title_and_state_survive_the_proposal_leaving_pending() {
    let pv = ProposalView {
        id: ProposalId(4),
        surface: Surface::Memory,
        payload: serde_json::json!({ "op": "add_note", "title": "budget" }),
        approvals: 2,
        threshold: 3,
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
    };
    let mut known = HashMap::new();
    // while pending: cached with title + progress
    update_known_proposals(&mut known, std::slice::from_ref(&pv), &[], &HashMap::new());
    assert_eq!(display_title(0, &known[&4].payload), "budget", "human title, no op-code prefix");
    assert_eq!(known[&4].fate, KnownFate::Pending);

    // the proposal leaves the Proposed-only window and its payload
    // shows up in the surface's applied log → Applied
    let vals = [pv.payload.clone()];
    let applied = HashMap::from([(Surface::Memory, &vals[..])]);
    update_known_proposals(&mut known, &[], &[], &applied);
    assert_eq!(known[&4].fate, KnownFate::Applied);

    // the system line keeps the title and renders the sealed state
    let first_seen = HashMap::from([(4u64, 150u64)]);
    let sys = patch_system_lines(0, 4, &[], &known, &first_seen);
    let text = &sys[0].1.text;
    assert!(text.contains("budget") && text.contains('✓'), "{text}");
    assert!(text.contains("3/3"), "sealed at the threshold: {text}");

    // a sealed vote's discussion leaves the sidebar (discussions exist
    // to decide something — once decided there is nothing to vote on)
    let infos = vec![ChannelInfo {
        channel: ChannelRef::Patch { id: ProposalId(4) },
        count: 1,
        last_ts: 10,
        state: None,
        unread: 0,
        ..ChannelInfo::default()
    }];
    let rows = derive_channels(0, &infos, &known, &HashMap::new(), 0);
    assert!(rows.is_empty(), "an Applied vote's discussion is hidden");

    // vanished WITHOUT an applied trace: the read contract cannot tell
    // Rejected from expired — neutral closed marker, title kept, no
    // fabricated verdict
    let pv9 = ProposalView {
        id: ProposalId(9),
        payload: serde_json::json!({ "title": "drop the fee" }),
        ..pv.clone()
    };
    update_known_proposals(&mut known, std::slice::from_ref(&pv9), &[], &applied);
    update_known_proposals(&mut known, &[], &[], &applied);
    assert_eq!(known[&9].fate, KnownFate::Closed);
    let sys = patch_system_lines(0, 9, &[], &known, &first_seen);
    let text = &sys[0].1.text;
    assert!(text.contains("drop the fee") && text.contains('⊘'), "{text}");
    assert!(!text.contains('✓') && !text.contains('✗'), "{text}");

    // an id never seen anywhere still tolerates (concept Q4)
    let sys = patch_system_lines(0, 77, &[], &known, &first_seen);
    assert_eq!(sys[0].1.text, "⚖ #77");

    // a Closed verdict corrects itself when the applied value shows up
    // in a later read (an out-of-order pass must not stick a wrong fate)
    let vals9 = [serde_json::json!({ "title": "drop the fee" })];
    let applied9 = HashMap::from([(Surface::Memory, &vals9[..])]);
    update_known_proposals(&mut known, &[], &[], &applied9);
    assert_eq!(known[&9].fate, KnownFate::Applied);
    // … while an already-Applied fate is sticky even if the surface
    // read is missing this pass
    update_known_proposals(&mut known, &[], &[], &HashMap::new());
    assert_eq!(known[&4].fate, KnownFate::Applied);
    assert_eq!(known[&9].fate, KnownFate::Applied);
}

/// One `ProposalView` for the cache tests, minimal noise.
pub(super) fn view_of(id: u64, title: &str, state: ProposalState) -> ProposalView {
    ProposalView {
        id: ProposalId(id),
        surface: Surface::Memory,
        payload: serde_json::json!({ "op": "add_note", "title": title }),
        approvals: 0,
        threshold: 3,
        state,
        approved_by_me: false,
        declined_by_me: false,
        current: String::new(),
        proposed: String::new(),
        votes: Vec::new(),
        applied_at: 0,
        declined_at: if state == ProposalState::Rejected { 100 } else { 0 },
        declined_by: if state == ProposalState::Rejected {
            "ashi".to_string()
        } else {
            String::new()
        },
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
    }
}

/// The snapshots' `declined` lists fold into the proposal cache: a veto
/// this UI never saw pending (fresh open, another member's decline)
/// still titles its discussion channel and flags it closed — and an
/// Applied fate is never downgraded by the fold.
#[test]
fn declined_votes_fold_into_the_cache_as_closed() {
    let mut known = HashMap::new();
    // never seen pending: the decline inserts a Closed entry, titled
    let dv7 = view_of(7, "vetoed", ProposalState::Rejected);
    update_known_proposals(&mut known, &[], std::slice::from_ref(&dv7), &HashMap::new());
    assert_eq!(known[&7].fate, KnownFate::Closed);
    assert_eq!(display_title(0, &known[&7].payload), "vetoed", "human title from the summary");

    // a cached Pending refreshes to Closed when its decline shows up
    let pv8 = view_of(8, "late veto", ProposalState::Proposed);
    update_known_proposals(&mut known, std::slice::from_ref(&pv8), &[], &HashMap::new());
    assert_eq!(known[&8].fate, KnownFate::Pending);
    let dv8 = view_of(8, "late veto", ProposalState::Rejected);
    update_known_proposals(&mut known, &[], std::slice::from_ref(&dv8), &HashMap::new());
    assert_eq!(known[&8].fate, KnownFate::Closed);

    // an Applied fate is sticky against the fold (the applied-log probe
    // proved the seal; byte-identical-twin ambiguity must not un-seal)
    let pv9 = view_of(9, "sealed", ProposalState::Proposed);
    update_known_proposals(&mut known, std::slice::from_ref(&pv9), &[], &HashMap::new());
    let vals = [pv9.payload.clone()];
    let applied = HashMap::from([(Surface::Memory, &vals[..])]);
    update_known_proposals(&mut known, &[], &[], &applied);
    assert_eq!(known[&9].fate, KnownFate::Applied);
    let dv9 = view_of(9, "sealed", ProposalState::Rejected);
    update_known_proposals(&mut known, &[], std::slice::from_ref(&dv9), &applied);
    assert_eq!(known[&9].fate, KnownFate::Applied, "never downgraded");

    // …and the derive_channels contract holds over the folded cache:
    // the closed discussion stays OFF the sidebar
    let infos = vec![ChannelInfo {
        channel: ChannelRef::Patch { id: ProposalId(7) },
        count: 2,
        last_ts: 20,
        state: Some(ProposalState::Rejected),
        unread: 0,
        ..ChannelInfo::default()
    }];
    assert!(
        derive_channels(0, &infos, &known, &HashMap::new(), 0).is_empty(),
        "a declined vote's discussion is not a sidebar row"
    );
}

/// The decision-panel flag: only an ORGANIZATION decision's discussion.
///
/// The ask is explicit that other surfaces' decisions are handled
/// differently, so the panel must not appear for them. And it must not
/// appear for the group chat or a free topic either — there is no
/// decision to head those with.
#[test]
fn selected_channel_org_flags_only_organization_decisions() {
    let known_of = |surface: Surface| KnownProposal {
        payload: serde_json::json!({"op": "set_name", "value": "x"}),
        surface,
        approvals: 1,
        threshold: 2,
        fate: KnownFate::Pending,
    };
    let known = HashMap::from([
        (1u64, known_of(Surface::Organization)),
        (2u64, known_of(Surface::Memory)),
    ]);
    let patch = |id: u64| ChannelRef::Patch { id: ProposalId(id) };

    assert!(selected_channel_org(&patch(1), &known), "an Organization decision");
    assert!(
        !selected_channel_org(&patch(2), &known),
        "another surface's decision is handled differently - no panel"
    );
    assert!(
        !selected_channel_org(&patch(9), &known),
        "an unknown referent heads nothing"
    );
    assert!(!selected_channel_org(&ChannelRef::Group, &known));
    assert!(!selected_channel_org(
        &ChannelRef::Topic { name: "budget".into() },
        &known
    ));
}

/// The decided-vote flag (ballot buttons off, compose row stays): only a
/// DECIDED vote's patch channel sets it. The engine's enumeration
/// annotation is authoritative when
/// present; otherwise the proposal cache decides; group/topic, open
/// votes and unknown referents (Q4) stay writable.
#[test]
fn selected_channel_closed_flags_only_decided_patch_votes() {
    let known_of = |fate: KnownFate| KnownProposal {
        payload: serde_json::json!({"op": "add_note", "title": "t"}),
        surface: Surface::Memory,
        approvals: 1,
        threshold: 2,
        fate,
    };
    let info = |id: u64, state: Option<ProposalState>| ChannelInfo {
        channel: ChannelRef::Patch { id: ProposalId(id) },
        count: 1,
        last_ts: 10,
        state,
        unread: 0,
        ..ChannelInfo::default()
    };
    let patch = |id: u64| ChannelRef::Patch { id: ProposalId(id) };
    let known = HashMap::from([
        (1u64, known_of(KnownFate::Pending)),
        (2u64, known_of(KnownFate::Closed)),
        (3u64, known_of(KnownFate::Applied)),
    ]);

    // group/topic are never closed
    assert!(!selected_channel_closed(&ChannelRef::Group, &[], &known));
    assert!(!selected_channel_closed(
        &ChannelRef::Topic { name: "x".into() },
        &[],
        &known
    ));

    // the engine annotation decides when present …
    let infos = vec![
        info(1, Some(ProposalState::Proposed)),
        info(2, Some(ProposalState::Rejected)),
        info(3, Some(ProposalState::Applied)),
    ];
    assert!(!selected_channel_closed(&patch(1), &infos, &HashMap::new()));
    assert!(selected_channel_closed(&patch(2), &infos, &HashMap::new()));
    assert!(selected_channel_closed(&patch(3), &infos, &HashMap::new()));
    // … and wins over a stale cache
    let stale = HashMap::from([(2u64, known_of(KnownFate::Pending))]);
    assert!(selected_channel_closed(&patch(2), &infos, &stale));

    // no (or unannotated) enumeration entry → the cache decides — the
    // instant-feedback path on selection passes no infos at all
    assert!(!selected_channel_closed(&patch(1), &[], &known));
    assert!(selected_channel_closed(&patch(2), &[], &known));
    assert!(selected_channel_closed(&patch(3), &[], &known));
    assert!(selected_channel_closed(&patch(2), &[info(2, None)], &known));

    // unknown everywhere stays writable (chat-bus Q4)
    assert!(!selected_channel_closed(&patch(99), &infos, &known));
}

#[test]
fn channel_keys_round_trip() {
    for c in [
        ChannelRef::Group,
        ChannelRef::Patch { id: ProposalId(42) },
        ChannelRef::Topic { name: "Budget 2026".into() },
    ] {
        assert_eq!(parse_channel_key(&channel_key(&c)), Some(c));
    }
    assert_eq!(parse_channel_key("patch:xyz"), None, "junk never panics");
    assert_eq!(parse_channel_key(""), None);
}

/// A thread's time left reads in whole days, then hours, then minutes;
/// a thread without an end reads nothing.
#[test]
fn a_threads_time_left_is_short() {
    use crate::channels::thread_ends_label;
    assert_eq!(thread_ends_label(0, 0, 100), "");
    assert_eq!(thread_ends_label(0, 100 + 3 * 86_400 + 5, 100), "3 d");
    assert_eq!(thread_ends_label(1, 100 + 3 * 86_400 + 5, 100), "3 T");
    assert_eq!(thread_ends_label(0, 100 + 5 * 3_600, 100), "5 h");
    assert_eq!(thread_ends_label(0, 100 + 125, 100), "3 min");
    assert_eq!(thread_ends_label(0, 100 + 7 * 86_400 - 1, 100), "7 d", "a second short is still a week");
    assert_eq!(thread_ends_label(0, 100 + 86_400 + 1, 100), "1 d");
    assert_eq!(thread_ends_label(0, 100, 100), "1 min", "never a zero");
}

/// A topic plus `memory` wiki-patch discussions with ids `1..=memory`
/// and `org` organization ones after them, as `derive_channels` lists them.
fn discussion_rows(memory: u64, org: u64) -> Vec<ChannelRowData> {
    let mut rows = vec![ChannelRowData {
        key: "topic:plan".to_string(),
        label: "plan".to_string(),
        ..ChannelRowData::default()
    }];
    rows.extend((1..=memory).map(|id| patch_row(id, "memory")));
    rows.extend((memory + 1..=memory + org).map(|id| patch_row(id, "organization")));
    rows
}

fn patch_row(id: u64, kind: &str) -> ChannelRowData {
    ChannelRowData {
        key: format!("patch:{id}"),
        label: format!("#{id}"),
        icon: "🗳️".to_string(),
        kind: kind.to_string(),
        ..ChannelRowData::default()
    }
}

fn keys(rows: &[ChannelRowData]) -> Vec<&str> {
    rows.iter().map(|r| r.key.as_str()).collect()
}

#[test]
fn three_of_a_kind_stay_plain_rows() {
    let rows = discussion_rows(3, 0);
    assert_eq!(group_channels(0, rows.clone(), &[], ""), rows);
}

#[test]
fn four_of_a_kind_fold_into_one_collapsed_header_with_their_unread() {
    let mut rows = discussion_rows(4, 2);
    rows[2].unread = 3;
    rows[4].unread = 1;
    let grouped = group_channels(0, rows, &[], "");
    assert_eq!(keys(&grouped), ["topic:plan", "group:memory", "patch:5", "patch:6"]);
    let h = &grouped[1];
    assert!(h.header && !h.open);
    assert_eq!((h.label.as_str(), h.unread, h.group.as_str()), ("Wiki patches (4)", 4, "memory"));
    assert_eq!(h.members, "patch:1 patch:2 patch:3 patch:4");
    assert_eq!(group_channels(1, discussion_rows(4, 0), &[], "")[1].label, "Wiki-Patches (4)");
}

#[test]
fn an_expanded_group_lists_its_members_under_the_header() {
    let grouped = group_channels(0, discussion_rows(4, 0), &["memory".to_string()], "");
    assert_eq!(keys(&grouped), ["topic:plan", "group:memory", "patch:1", "patch:2", "patch:3", "patch:4"]);
    assert!(grouped[1].open);
    assert!(grouped[2..].iter().all(|r| r.group == "memory" && !r.header));
}

#[test]
fn the_selected_discussion_keeps_its_collapsed_group_expanded() {
    let grouped = group_channels(0, discussion_rows(4, 0), &[], "patch:2");
    assert!(grouped[1].open);
    assert_eq!(grouped.len(), 6);
}

#[test]
fn a_group_sits_where_its_newest_member_sat() {
    let rows = vec![
        patch_row(1, "memory"),
        patch_row(2, "memory"),
        patch_row(3, "organization"),
        patch_row(4, "memory"),
        patch_row(5, "memory"),
        patch_row(6, "organization"),
    ];
    assert_eq!(keys(&group_channels(0, rows, &[], "")), ["patch:3", "group:memory", "patch:6"]);
}

#[test]
fn each_kind_with_four_gets_its_own_header() {
    let grouped = group_channels(0, discussion_rows(4, 4), &[], "");
    assert_eq!(keys(&grouped), ["topic:plan", "group:memory", "group:organization"]);
    assert_eq!(grouped[2].label, "Organization (4)");
}

/// A task topic lists under its task's title, marked as a task chat;
/// an ordinary topic keeps its name and tag.
#[test]
fn a_task_topic_lists_under_its_title_with_a_task_mark() {
    let hex = "ab".repeat(16);
    let task = ChannelInfo {
        channel: ChannelRef::Topic { name: molt_core::board_view::task_topic(&hex) },
        count: 1,
        task: Some(hex.clone()),
        title: "ship it".to_string(),
        ..ChannelInfo::default()
    };
    let plain = ChannelInfo {
        channel: ChannelRef::Topic { name: "plan".to_string() },
        count: 1,
        ..ChannelInfo::default()
    };
    let request = ChannelInfo {
        channel: ChannelRef::Topic { name: molt_core::board_view::request_topic(&hex) },
        title: "#abababab".to_string(),
        ..ChannelInfo::default()
    };
    let rows = derive_channels(0, &[request], &HashMap::new(), &HashMap::new(), 0);
    assert_eq!(rows[0].label, "#abababab");
    let rows = derive_channels(0, &[task, plain], &HashMap::new(), &HashMap::new(), 0);
    let got: Vec<(String, String, String)> =
        rows.iter().map(|r| (r.key.clone(), r.label.clone(), r.icon.clone())).collect();
    assert_eq!(
        got,
        [
            ("topic:plan".to_string(), "plan".to_string(), "🏷️".to_string()),
            (format!("topic:{}", molt_core::board_view::task_topic(&hex)), "ship it".to_string(), "📋".to_string()),
        ]
    );
}

#[test]
fn a_request_thread_says_what_this_seat_lacks() {
    let i = ChannelInfo { complete_since: 1_700_000_000, ..ChannelInfo::default() };
    let note = crate::channels::thread_note(1, &i, 0);
    assert!(note.starts_with("Diskussion vor 2023-11-14") && note.ends_with("liegt hier nicht vor"), "{note}");
    assert_eq!(crate::channels::thread_note(1, &ChannelInfo::default(), 0), "");
}
