// SPDX-License-Identifier: GPL-3.0-or-later
//! The chat log's projection: lines, quotes, receipts, system lines.

use super::*;

#[test]
fn chat_messages_keep_legacy_defaults_and_skip_malformed_rows() {
    let mut current = ChatMessage::text(MessageId([1; 16]), "two", "new", 7)
        .with_kind(molt_core::ChatKind::System);
    current.channel = ChannelRef::Topic { name: "topic".into() };
    current.quote_id = Some(MessageId([2; 16]));
    current.reactions.insert("+".into(), vec!["one".into()]);
    current.read_by.insert("one".into());
    let snap: molt_core::SurfaceSnapshot = serde_json::from_value(serde_json::json!({
        "surface": "chat", "gated": false, "pending": [], "applied": [
            { "from": "one", "body": "old", "quote": 0, "extra": { "ignored": [1, 2] } },
            null,
            { "from": false, "body": "invalid" },
            current,
            { "from": "three", "body": "invalid", "channel": { "kind": "unknown" } }
        ]
    })).expect("snapshot");
    let mut legacy = ChatMessage::text(MessageId::NIL, "one", "old", 0);
    legacy.quote = Some(0);
    assert_eq!(chat_messages(&snap), vec![legacy, current]);
}

fn line(lead: &str, text: &str) -> LogLineData {
    LogLineData {
        id: String::new(),
        lead: lead.to_string(),
        text: text.to_string(),
        when: String::new(),
        quote: -1,
        quote_id: String::new(),
        system: false,
        wake: false,
        quote_label: String::new(),
        quote_indent: 0,
        deleted_by: String::new(),
        first: true,
        own: false,
        alt: false,
        mine_emoji: String::new(),
        reactions: Vec::new(),
        receipts: Vec::new(),
        has_file: false,
        file_name: String::new(),
        file_meta: String::new(),
        file_available: false,
        proposal_id: None,
        op: String::new(),
        op_agent: false,
        segs: Vec::new(),
    }
}

/// A deterministic 32-char hex id for tests.
fn hex_id(b: u8) -> String {
    MessageId([b; 16]).to_string()
}

fn qsrc(lead: &str, text: &str, deleted: bool) -> QuoteSrc {
    QuoteSrc {
        lead: lead.to_string(),
        text: text.to_string(),
        deleted,
    }
}

/// An engine-authored System-kind message maps onto the same per-line
/// `system` flag the governance rows use — one quiet rendering path,
/// never a second style; a User message stays a normal card.
#[test]
fn a_system_kind_message_maps_onto_the_quiet_line_flag() {
    let user = ChatMessage::text(MessageId([1; 16]), "petra", "gm", 100);
    assert!(!chat_line(0, &user, "me", &[]).system);
    let notice = ChatMessage::text(MessageId([2; 16]), "petra", "🔑 back", 101)
        .with_kind(molt_core::ChatKind::System);
    assert!(chat_line(0, &notice, "me", &[]).system);
}

/// A system line has no author header, so one a PEER sent names its
/// author inline: a member cannot pass a notice off as the engine's.
#[test]
fn a_peers_system_line_names_its_author() {
    let peer = ChatMessage::text(MessageId([2; 16]), "petra", "dora rejoined", 101)
        .with_kind(molt_core::ChatKind::System);
    assert_eq!(chat_line(0, &peer, "me", &[]).text, "petra · dora rejoined");
    let own = ChatMessage::text(MessageId([3; 16]), "me", "dora rejoined", 101)
        .with_kind(molt_core::ChatKind::System);
    assert_eq!(chat_line(0, &own, "me", &[]).text, "dora rejoined");
    let local = ChatMessage::text(MessageId([4; 16]), "", "⚠ genesis reached no relay", 101)
        .with_kind(molt_core::ChatKind::System);
    assert_eq!(chat_line(0, &local, "me", &[]).text, "⚠ genesis reached no relay");
}

/// Read receipts show ONLY on the local member's own messages (the sender
/// wants delivery confirmation) — one dot per OTHER member, green once in
/// read_by; an incoming message carries no receipt row at all.
#[test]
fn read_receipts_render_only_on_own_messages() {
    let roster = vec!["me".to_string(), "ada".to_string(), "bo".to_string()];

    // my own message: a dot per OTHER member, ada green (read), bo yellow
    let mut mine = ChatMessage::text(MessageId([3; 16]), "me", "hi", 100);
    mine.read_by.insert("ada".to_string());
    let r = chat_line(0, &mine, "me", &roster).receipts;
    assert_eq!(r.len(), 2, "one dot per other member");
    assert_eq!(r.iter().find(|x| x.name == "ada").map(|x| x.read), Some(true));
    assert_eq!(r.iter().find(|x| x.name == "bo").map(|x| x.read), Some(false));
    assert!(r.iter().all(|x| x.name != "me"), "the author gets no self-dot");

    // an incoming message (not mine): NO receipt row
    let mut theirs = ChatMessage::text(MessageId([4; 16]), "ada", "yo", 101);
    theirs.read_by.insert("me".to_string());
    assert!(
        chat_line(0, &theirs, "me", &roster).receipts.is_empty(),
        "a received message shows no receipts"
    );
}

/// Rewrite of the pre-chat-bus author-block/teaser tests, meaning
/// preserved: header once per block, zebra flips on author change,
/// quotes tease "author: body", dangling quotes are dropped — but the
/// quotes are now id-addressed, resolve their teaser through the
/// full-log map (so a cross-channel quote teases without a jump row)
/// and deleted targets tease with an ellipsis.
#[test]
fn annotate_chat_log_resolves_quotes_by_id() {
    let mut log = vec![
        line("me", "first"),
        line("me", "second"),
        line("ashi", "answer"),
        line("me", "back"),
    ];
    for (i, l) in log.iter_mut().enumerate() {
        l.id = hex_id(u8::try_from(i).expect("tiny") + 1);
    }
    log[2].quote_id = hex_id(1); // in view → teaser + jump row
    log[3].quote_id = hex_id(99); // dangling id → dropped
    let quotes = HashMap::from([(hex_id(1), qsrc("me", "first", false))]);
    annotate_chat_log(&mut log, &quotes);
    // every card names its author - a long run of one member must not
    // hide who wrote it above the viewport (field report 2026-11-14) …
    assert_eq!(
        log.iter().map(|l| l.first).collect::<Vec<_>>(),
        [true, true, true, true]
    );
    // … and the zebra flips exactly on author changes
    assert_eq!(
        log.iter().map(|l| l.alt).collect::<Vec<_>>(),
        [false, false, true, false]
    );
    assert_eq!(log[2].quote_label, "me: first");
    assert_eq!(log[2].quote, 0, "the jump target is the quoted row");
    assert_eq!(log[3].quote, -1, "dangling quotes are dropped");
    assert_eq!(log[3].quote_label, "");

    // a deleted target teases with an ellipsis; a target OUTSIDE the
    // displayed log (cross-channel quote — the sanctioned cross-post)
    // teases from the full-log map but offers no jump row
    let mut log = vec![line("ashi", "reply")];
    log[0].id = hex_id(2);
    log[0].quote_id = hex_id(1);
    let quotes = HashMap::from([(hex_id(1), qsrc("me", "", true))]);
    annotate_chat_log(&mut log, &quotes);
    assert_eq!(log[0].quote_label, "me: …");
    assert_eq!(log[0].quote, -1, "not in view: teaser without a jump");

    // legacy numeric quotes (pre-chat-bus rows) still resolve by row
    let mut log = vec![line("me", "first"), line("ashi", "answer"), line("me", "back")];
    log[1].quote = 0;
    log[2].quote = 99; // out of range
    annotate_chat_log(&mut log, &HashMap::new());
    assert_eq!(log[1].quote_label, "me: first");
    assert_eq!(log[2].quote, -1, "out-of-range legacy quotes are dropped");
}

#[test]
fn system_lines_interleave_by_time_and_tolerate_unknown_proposals() {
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
    let first_seen = HashMap::from([(4u64, 150u64)]);
    let sys = patch_system_lines(0, 4, &[pv], &HashMap::new(), &first_seen);
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0].0, 150, "stamped with the UI-side first-seen time");
    assert!(sys[0].1.system, "system lines carry the quiet-style flag");
    assert!(sys[0].1.lead.is_empty(), "system lines have no author");
    assert!(sys[0].1.id.is_empty(), "no id → no id-requiring actions");
    let text = &sys[0].1.text;
    assert!(
        text.contains("#4") && text.contains("budget") && text.contains("2/3"),
        "{text}"
    );

    // an unknown/already-materialized proposal renders as a bare
    // handle, never an error (concept Q4)
    let sys_unknown = patch_system_lines(0, 9, &[], &HashMap::new(), &first_seen);
    assert!(sys_unknown[0].1.text.contains("#9"), "{}", sys_unknown[0].1.text);
    assert_eq!(sys_unknown[0].0, 0, "never seen → sorts to the top");

    // merged by time into the chat lines; the chat order itself is
    // never disturbed and a tie puts the system line first
    let chat = vec![
        (100u64, line("me", "a")),
        (200, line("me", "b")),
        (300, line("me", "c")),
    ];
    let system = vec![
        (200u64, system_line_data("s2".into())),
        (150, system_line_data("s1".into())),
    ];
    let merged = merge_by_time(chat, system);
    assert_eq!(
        merged.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
        ["a", "s1", "s2", "b", "c"]
    );
}

/// `n` rows, each replying to the one before it.
pub(super) fn reply_chain(n: u8) -> Vec<LogLineData> {
    let mut log: Vec<LogLineData> = (0..n)
        .map(|i| {
            let mut l = line(&format!("m{i}"), &format!("level {i}"));
            l.id = hex_id(i + 1);
            if i > 0 {
                l.quote_id = hex_id(i);
            }
            l
        })
        .collect();
    let quotes: HashMap<String, QuoteSrc> =
        (0..n).map(|i| (hex_id(i + 1), qsrc(&format!("m{i}"), &format!("level {i}"), false))).collect();
    annotate_chat_log(&mut log, &quotes);
    log
}

/// Issue #14: a reply sits one level deeper than what it answers, up to
/// three levels, and never shallower than its parent.
#[test]
fn a_reply_chain_indents_by_depth_and_caps_at_three() {
    let depths: Vec<i32> = reply_chain(7).iter().map(|l| l.quote_indent).collect();
    assert_eq!(depths, [0, 1, 2, 3, 3, 3, 3]);
}

#[test]
fn replies_to_one_target_share_a_depth_and_an_unseen_target_counts_as_one() {
    let mut log = vec![
        line("a", "question 1"),
        line("b", "reply 1"),
        line("c", "reply 2"),
        line("d", "reply to something not in view"),
        line("e", "plain"),
    ];
    log[0].id = hex_id(1);
    log[1].quote_id = hex_id(1);
    log[2].quote_id = hex_id(1);
    log[3].quote_id = hex_id(9);
    let quotes = HashMap::from([
        (hex_id(1), qsrc("a", "question 1", false)),
        (hex_id(9), qsrc("x", "elsewhere", false)),
    ]);
    annotate_chat_log(&mut log, &quotes);
    let depths: Vec<i32> = log.iter().map(|l| l.quote_indent).collect();
    assert_eq!(depths, [0, 1, 1, 1, 0], "siblings share a depth; a target out of view still renders as a reply");
}

/// A post in vote `vote`'s discussion.
fn post(id: u8, from: &str, body: &str, vote: u64) -> ChatMessage {
    ChatMessage::text(MessageId([id; 16]), from, body, u64::from(id))
        .with_channel(ChannelRef::Patch { id: ProposalId(vote) })
}

/// **A vote card previews the last three member posts of its own
/// discussion** - no system line, no wake notice, no deleted post, and
/// nothing from another channel.
#[test]
fn a_vote_card_previews_the_last_three_member_posts() {
    let mut deleted = post(6, "mara", "", 7);
    deleted.deleted_by = Some("mara".into());
    let msgs = vec![
        post(1, "mara", "one", 7),
        post(2, "walter", "two", 7),
        ChatMessage::text(MessageId([3; 16]), "mara", "in the group", 3),
        post(4, "mara", "three\n\n  spread   out", 7),
        post(5, "walter", "⚖ #7 summary", 7).with_kind(molt_core::ChatKind::System),
        deleted,
        post(8, "walter", "woke", 7).with_kind(molt_core::ChatKind::Wake),
        post(9, "walter", "four", 7),
        post(10, "mara", "elsewhere", 8),
    ];
    let talk = talk_previews(0, &msgs);
    let seven: Vec<(&str, &str)> =
        talk[&7].iter().map(|t| (t.who.as_str(), t.text.as_str())).collect();
    assert_eq!(
        seven,
        vec![("walter", "two"), ("mara", "three spread out"), ("walter", "four")]
    );
    assert!(talk[&7].iter().all(|t| !t.when.is_empty()), "each line carries its when label");
    assert_eq!(talk[&8].len(), 1);
    assert_eq!(talk.len(), 2, "a vote without posts has no preview");
}

/// One pass over `msgs`, landed on `seen`: the toast it raises.
fn land(
    seen: &mut Option<std::collections::HashSet<MessageId>>,
    msgs: &[ChatMessage],
    on_screen: Option<&ChannelRef>,
    pending: &[ProposalView],
) -> Option<String> {
    talk_feed(0, msgs, on_screen, pending, "walter").land(seen)
}

/// [`land`] with the first pass already behind it.
fn toast_for(
    msgs: &[ChatMessage],
    on_screen: Option<&ChannelRef>,
    pending: &[ProposalView],
) -> Option<String> {
    land(&mut Some(std::collections::HashSet::new()), msgs, on_screen, pending)
}

fn open_vote(id: u64) -> ProposalView {
    super::channels::view_of(id, "a", ProposalState::Proposed)
}

/// **Another member's post in an open vote this seat has not voted on
/// raises one toast naming the author and the vote.**
#[test]
fn a_post_on_a_vote_still_missing_the_own_vote_toasts() {
    let msgs = [post(1, "mara", "one", 7)];
    assert_eq!(toast_for(&msgs, None, &[open_vote(7)]), Some("mara on a".to_string()));
    let de = talk_feed(1, &msgs, None, &[open_vote(7)], "walter").land(&mut Some(Default::default()));
    assert_eq!(de, Some("mara zu a".to_string()));
}

#[test]
fn the_own_post_does_not_toast() {
    assert_eq!(toast_for(&[post(1, "walter", "one", 7)], None, &[open_vote(7)]), None);
}

#[test]
fn a_post_on_a_decided_vote_does_not_toast() {
    // a decided vote is not in the Proposed-only pending read
    assert_eq!(toast_for(&[post(1, "mara", "one", 7)], None, &[open_vote(8)]), None);
}

#[test]
fn a_post_on_a_vote_already_voted_on_does_not_toast() {
    let msgs = [post(1, "mara", "one", 7)];
    let mut approved = open_vote(7);
    approved.approved_by_me = true;
    assert_eq!(toast_for(&msgs, None, &[approved]), None);
    let mut declined = open_vote(7);
    declined.declined_by_me = true;
    assert_eq!(toast_for(&msgs, None, &[declined]), None);
}

#[test]
fn a_post_in_the_discussion_on_screen_does_not_toast() {
    let msgs = [post(1, "mara", "one", 7)];
    let here = ChannelRef::Patch { id: ProposalId(7) };
    assert_eq!(toast_for(&msgs, Some(&here), &[open_vote(7)]), None);
    let other = ChannelRef::Patch { id: ProposalId(8) };
    assert!(toast_for(&msgs, Some(&other), &[open_vote(7)]).is_some());
}

#[test]
fn system_lines_and_deleted_posts_do_not_toast() {
    let mut deleted = post(2, "mara", "", 7);
    deleted.deleted_by = Some("mara".into());
    let msgs = [post(1, "mara", "⚖", 7).with_kind(molt_core::ChatKind::System), deleted];
    assert_eq!(toast_for(&msgs, None, &[open_vote(7)]), None);
}

/// **The backlog of a freshly opened workspace is recorded, not
/// announced** - and no post is ever announced twice.
#[test]
fn the_first_pass_and_a_repeated_post_do_not_toast() {
    let pending = [open_vote(7)];
    let mut seen = None;
    let backlog = [post(1, "mara", "one", 7)];
    assert!(land(&mut seen, &backlog, None, &pending).is_none());
    assert!(seen.is_some(), "the first landing arms the next one");

    let grown = [post(1, "mara", "one", 7), post(2, "mara", "two", 7), post(3, "ingrid", "three", 7)];
    let hit = land(&mut seen, &grown, None, &pending);
    assert_eq!(hit, Some("ingrid on a".to_string()), "one toast per pass: the newest post");
    assert!(land(&mut seen, &grown, None, &pending).is_none());
}

/// A post weighed while it could not toast (the vote was on screen) stays
/// weighed: leaving the discussion does not announce it afterwards.
#[test]
fn a_post_read_on_screen_is_not_announced_after_leaving() {
    let pending = [open_vote(7)];
    let msgs = [post(1, "mara", "one", 7)];
    let here = ChannelRef::Patch { id: ProposalId(7) };
    let mut seen = Some(std::collections::HashSet::new());
    assert!(land(&mut seen, &msgs, Some(&here), &pending).is_none());
    assert!(land(&mut seen, &msgs, None, &pending).is_none());
}

/// **Only a landing weighs a post.** A pass that never lands changes
/// nothing; two passes over the same post landing one after the other
/// toast once; a late older pass landing last forgets nothing.
#[test]
fn a_pass_that_never_lands_leaves_the_post_for_the_next_one() {
    let pending = [open_vote(7)];
    let old = [post(1, "mara", "one", 7)];
    let new = [post(1, "mara", "one", 7), post(2, "mara", "two", 7)];
    let mut seen = Some(std::collections::HashSet::new());
    let _dropped = talk_feed(0, &new, None, &pending, "walter");
    assert_eq!(seen.as_ref().map(|s| s.len()), Some(0));

    let (first, second) = (talk_feed(0, &new, None, &pending, "walter"), talk_feed(0, &new, None, &pending, "walter"));
    assert!(first.land(&mut seen).is_some());
    assert!(second.land(&mut seen).is_none(), "the overlapping pass does not repeat it");

    assert!(talk_feed(0, &old, None, &pending, "walter").land(&mut seen).is_none());
    assert!(talk_feed(0, &new, None, &pending, "walter").land(&mut seen).is_none(), "nothing was forgotten");
}

/// **A fenced block in a chat body renders as a code segment** (issue #4):
/// a body without one keeps the plain path (no segments), the fence line
/// and its language tag are not shown.
#[test]
fn fenced_blocks_split_a_chat_body_into_code_segments() {
    assert!(chat_segments("plain\n    indented stays text").is_empty());
    let segs = chat_segments("look:\n```text\n /\\_/\\\n( o.o )\n```\nnice `inline`");
    let got: Vec<(&str, bool)> = segs.iter().map(|s| (s.text.as_str(), s.code)).collect();
    assert_eq!(got, vec![("look:", false), (" /\\_/\\\n( o.o )", true), ("nice `inline`", false)]);
    let open: Vec<(String, bool)> =
        chat_segments("```\nunclosed\n  runs on").into_iter().map(|s| (s.text, s.code)).collect();
    assert_eq!(open, vec![("unclosed\n  runs on".to_string(), true)]);
    let quoted: Vec<bool> = chat_segments("> ```\n> x\n> ```").into_iter().map(|s| s.code).collect();
    assert_eq!(quoted, vec![true], "no stray quote marker");
    let tabbed = chat_segments("```\na\tbc\td\n\tä\te\n```");
    assert_eq!(tabbed[0].text, "a   bc  d\n    ä   e", "a tab runs to the next fourth column");
}

/// A wiki code block lines its tabs up the same way.
#[test]
fn a_wiki_code_block_expands_its_tabs() {
    let blocks = crate::wiki::parse_blocks("```\nab\tc\n```\n");
    let code: Vec<&str> = blocks.iter().filter(|b| b.kind == 4).map(|b| b.text.as_str()).collect();
    assert_eq!(code, ["ab  c"]);
}

/// **The operator rides the line** (issue #5): the label as a peer may
/// show it, the agent flag for the colour, "AI" for an unnamed agent.
#[test]
fn the_operator_label_rides_the_chat_line() {
    let mut m = ChatMessage::text(MessageId([1; 16]), "mara", "hi", 1);
    assert_eq!((chat_line(0, &m, "me", &[]).op.as_str(), chat_line(0, &m, "me", &[]).op_agent), ("", false));
    m.operator = Some(molt_core::ChatOperator { label: "Claude\u{7}".into(), agent: true });
    let l = chat_line(0, &m, "me", &[]);
    assert_eq!((l.op.as_str(), l.op_agent), ("Claude", true));
    m.operator = Some(molt_core::ChatOperator { label: String::new(), agent: true });
    assert_eq!(chat_line(0, &m, "me", &[]).op, "AI");
    assert_eq!(chat_line(1, &m, "me", &[]).op, "KI");
    m.operator = Some(molt_core::ChatOperator { label: "Ana".into(), agent: false });
    let l = chat_line(0, &m, "me", &[]);
    assert_eq!((l.op.as_str(), l.op_agent), ("Ana", false));
    m.kind = molt_core::ChatKind::System;
    assert_eq!(chat_line(0, &m, "me", &[]).op, "", "a system line names no operator");
}

const CODE_FONT: &[u8] = include_bytes!("../../../molt-ui-window/ui/assets/fonts/DejaVuSansMono.ttf");

/// ASCII art and tables need one advance for every glyph a code block may
/// carry - a system "monospace" alias falls back to a proportional face.
#[test]
fn the_code_font_gives_every_glyph_one_width() {
    let face = ttf_parser::Face::parse(CODE_FONT, 0).expect("font");
    let wanted = (0x20u32..0x7f)
        .chain(0x2500..=0x259f)
        .chain(0xa0..=0xff)
        .chain("€←↑→↓↔•…√∞≈≠≤≥".chars().map(u32::from));
    let mut widths = std::collections::BTreeMap::new();
    for c in wanted.filter_map(char::from_u32) {
        let glyph = face.glyph_index(c).unwrap_or_else(|| panic!("no glyph for {c:?}"));
        let w = face.glyph_hor_advance(glyph).expect("advance");
        widths.entry(w).or_insert_with(Vec::new).push(c);
    }
    assert_eq!(widths.len(), 1, "advances: {widths:?}");
}

#[test]
fn every_monospace_text_names_the_bundled_font() {
    let ui = concat!(
        include_str!("../../../molt-ui-window/ui/app.slint"),
        include_str!("../../../molt-ui-window/ui/components.slint"),
        include_str!("../../../molt-ui-window/ui/parts.slint"),
        include_str!("../../../molt-ui-window/ui/surfaces.slint"),
    );
    assert!(ui.contains(r#"import "assets/fonts/DejaVuSansMono.ttf";"#), "the font is registered");
    assert!(!ui.contains(r#"font-family: "monospace""#), "the alias resolves per machine");
    assert!(ui.contains(r#"font-family: "DejaVu Sans Mono""#));
}
