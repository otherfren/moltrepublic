// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate's view model: no window.

use molt_core::consulate::client::{ExternalAnswer, ExternalStatus, RequestResult, RequestStatus};
use molt_core::consulate::view::*;
use molt_core::consulate::{KeyLimits, Limits, ModeValue};
use molt_core::ext_store::Role;
use molt_core::ProposalState;
use serde_json::json;

use crate::consulate::*;
use crate::i18n::Lexicon;
use crate::surfaces::ProposalRowData;

pub(super) const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12";

pub(super) fn id(n: u32) -> String {
    format!("{n:08x}{:056x}", 7)
}

/// A request from outside in `state`.
pub(super) fn item_row(n: u32, state: ItemState, tile: Tile) -> ItemRow {
    ItemRow {
        id: id(n),
        direction: Direction::In,
        key: KEY.to_string(),
        key_desc: "shop\nthe order desk".to_string(),
        state,
        tile,
        withdrawal: false,
        revised: false,
        received_at: 1_700_000_000,
        active_at: 1_700_000_060,
        messages: 1,
        approvals: None,
        my_vote_missing: false,
        about: None,
        files: vec![],
        by: None,
        preview: None,
        check: None,
        withheld: false,
        check_stopped: false,
        external: Some(External {
            untrusted: true,
            via_key: KEY[..4].to_string(),
            via_seat: "bob".to_string(),
            idempotency_key: None,
            text: Some(format!("text {n}")),
            json: None,
            files: vec![],
        }),
    }
}

pub(super) fn version(v: &str, role: Role, text: Option<&str>) -> VersionView {
    VersionView {
        version: v.to_string(),
        role,
        by: "carol".to_string(),
        at: 1_700_000_100,
        text: text.map(str::to_string),
        json: None,
        files: vec![],
        awaited: false,
        decided: false,
        fetched: false,
        withheld: false,
    }
}

pub(super) fn card(n: u64, v: Option<&str>) -> CardView {
    CardView {
        id: n,
        op: "answer".to_string(),
        version: v.map(str::to_string),
        state: ProposalState::Proposed,
        my_vote_missing: true,
    }
}

pub(super) fn item(row: ItemRow) -> ItemView {
    ItemView {
        row,
        about_missing: false,
        closed: None,
        deleted_at: None,
        text: None,
        json: None,
        versions: Vec::new(),
        cards: Vec::new(),
        seats: Vec::new(),
        release: None,
        client_sees: None,
    }
}

pub(super) fn list(rows: Vec<ItemRow>, page: u32, pages: u32) -> ListView {
    ListView {
        mode: molt_core::consulate::Mode { rev: 1, value: ModeValue::On, off_rev: 0 },
        synced: true,
        tiles: Tiles { waiting: 61, discussion: 12, done: 40, discarded: 7, ended: 3 },
        picks: Some(Picks { mine: 9, my_vote: 4, check: 2, no_answer: 5, closed: 50 }),
        total: 120,
        page,
        pages,
        rows,
    }
}

fn state_with(item: ItemView) -> ConsulateUi {
    let mut st = ConsulateUi { selected: item.row.id.clone(), ..ConsulateUi::default() };
    let (q, sel) = (st.query.clone(), st.selected.clone());
    assert!(st.land(1, &q, &sel, Views { item: Some(Ok(item)), ..Views::default() }));
    st
}

#[test]
fn text_from_outside_loses_what_hides_or_reorders_it() {
    assert_eq!(plain("a\u{202E}b\u{200B}c\u{0007}d\r\ne\tf\u{E0041}\u{2066}"), "abcd\ne\tf");
    let mut r = item_row(1, ItemState::Waiting, Tile::Waiting);
    if let Some(e) = r.external.as_mut() {
        e.text = Some("one\u{202E}\n  two".to_string());
    }
    let l = Lexicon::of(0);
    assert_eq!(row(&l, &r, 2).text.as_str(), "one two", "one line in the list");
}

#[test]
fn line_ends_and_joined_emoji_are_no_hidden_text() {
    use crate::consulate::hides;
    for fine in [
        "one\r\ntwo\r\n",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        "\u{1F469}\u{1F3FD}\u{200D}\u{1F4BB}",
        "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}",
        "\u{2764}\u{FE0F}\u{200D}\u{1F525}",
        "\u{1F43B}\u{200D}\u{2744}\u{FE0F}",
        "\u{1F642}\u{200D}\u{2194}\u{FE0F}",
        "tab\tand\nline",
    ] {
        assert!(!hides(fine), "{fine:?}");
    }
    for hidden in [
        "a\rb",
        "a\r\r\nb",
        "a\r",
        "a\u{200D}b",
        "1\u{200D}2",
        "\u{1F468}\u{200D}b",
        "b\u{200D}\u{1F468}",
        "\u{1F468}\u{200D}",
        "\u{200D}\u{1F468}",
        "\u{1F468}\u{200D}\u{200D}\u{1F469}",
        "\u{1F468} \u{200D}\u{1F469}",
        "b\u{FE0F}\u{200D}\u{1F469}",
        "b\u{1F3FD}\u{200D}\u{1F469}",
        "\u{1F1E9}\u{200D}\u{1F1EA}",
        "\u{1F468}\u{200B}\u{1F469}",
        "\u{1F468}\u{200D}\u{1F469}\u{200B}",
        "a\u{202E}b",
        "a\u{2066}b",
        "\u{1F3F4}\u{E0067}\u{E007F}",
        "\u{FEFF}a",
        "a\u{0}b",
    ] {
        assert!(hides(hidden), "{hidden:?}");
    }
}

#[test]
fn a_variation_selector_stays_only_where_it_picks_a_form() {
    use crate::consulate::hides;
    for fine in [
        "\u{2764}\u{FE0F}",
        "\u{1F3F3}\u{FE0F}",
        "\u{A9}\u{FE0F} \u{2122}\u{FE0F}",
        "1\u{FE0F}\u{20E3} #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3}",
        "\u{1F17F}\u{FE0F}",
        "\u{2714}\u{FE0E} \u{21A9}\u{FE0E}",
    ] {
        assert_eq!((plain(fine).as_str(), hides(fine)), (fine, false));
    }
    for (hidden, left) in [
        ("a\u{FE0F}b", "ab"),
        ("a\u{FE0E}b", "ab"),
        ("\u{FE0F}a", "a"),
        ("1\u{FE0F}2", "12"),
        ("1\u{FE0F}", "1"),
        ("\u{2764}\u{FE0F}\u{FE0F}", "\u{2764}\u{FE0F}"),
        ("\u{2764}\u{FE0F}\u{FE0E}", "\u{2764}\u{FE0F}"),
        ("\u{2764}\u{FE00}", "\u{2764}"),
        ("\u{2764}\u{FE0D}", "\u{2764}"),
        ("\u{2764}\u{E0100}", "\u{2764}"),
        ("a\u{E01EF}", "a"),
        ("\u{1F1E9}\u{FE0F}", "\u{1F1E9}"),
    ] {
        assert_eq!((plain(hidden).as_str(), hides(hidden)), (left, true), "{hidden:?}");
    }
}

#[test]
fn an_older_answer_or_one_to_another_question_does_not_land() {
    let mut st = ConsulateUi::default();
    let q = st.query.clone();
    let views = |n| Views { list: Some(list(vec![item_row(n, ItemState::Waiting, Tile::Waiting)], 0, 1)), ..Views::default() };
    assert!(st.land(2, &q, "", views(2)));
    assert!(!st.land(1, &q, "", views(1)), "older");
    st.query.my_vote = true;
    assert!(!st.land(3, &q, "", views(3)), "the filter changed");
    assert_eq!(st.list.expect("list").rows[0].id, id(2));
}

/// An answer about the entry selected before must not fill the new one.
#[test]
fn details_of_another_selection_do_not_land() {
    let mut st = ConsulateUi::default();
    st.select(&id(2));
    let q = st.query.clone();
    let v = Views { item: Some(Ok(item(item_row(1, ItemState::Waiting, Tile::Waiting)))), ..Views::default() };
    st.land(1, &q, &id(1), v);
    assert!(st.item.is_none());
}

#[test]
fn a_new_proposal_does_not_replace_the_version_being_read() {
    let mut i = item(item_row(1, ItemState::Vote, Tile::Discussion));
    i.versions = vec![version("v1", Role::Answer, Some("one"))];
    i.cards = vec![card(5, Some("v1"))];
    let mut st = state_with(i.clone());
    assert_eq!(st.version.as_deref(), Some("v1"));
    i.versions.push(version("v2", Role::Answer, Some("two")));
    // this seat has voted on the first, so the second is what it owes
    i.cards[0].my_vote_missing = false;
    i.cards.push(card(6, Some("v2")));
    let (q, sel) = (st.query.clone(), st.selected.clone());
    assert!(st.land(2, &q, &sel, Views { item: Some(Ok(i)), ..Views::default() }));
    assert_eq!(st.shown().text, "one");
    st.item.as_mut().expect("item").cards[0].my_vote_missing = false;
    let hint = st.hints().remove(0);
    assert_eq!((hint.text.as_str(), hint.version.as_str(), hint.vote), ("Your vote is missing: Answer 2", "v2", true), "the new one is a click away");
    st.pick_version("v2");
    assert_eq!(st.shown().text, "two");
}

/// A vote stands only beside the version it is about.
#[test]
fn the_cards_are_those_of_the_shown_version() {
    let mut i = item(item_row(1, ItemState::Vote, Tile::Discussion));
    i.versions = vec![version("v1", Role::Answer, Some("one")), version("v2", Role::Answer, None)];
    i.cards = vec![card(5, Some("v1")), card(6, Some("v2")), card(7, None)];
    let mut st = state_with(i);
    st.pending = [5, 6, 7].map(|id| ProposalRowData { id, ..ProposalRowData::default() }).to_vec();
    let ids = |cards: Vec<ProposalRowData>| cards.into_iter().map(|c| (c.id, c.blocked)).collect::<Vec<_>>();
    assert_eq!(ids(st.cards()), [(5, String::new())]);
    st.pick_version("v2");
    assert_eq!(ids(st.cards()), [(6, "Content still loading".to_string())]);
    assert_eq!(ids(st.own_cards()), [(7, String::new())], "one on no version stands apart");
    st.open_compare();
    assert!(st.cards().is_empty() && st.own_cards().is_empty(), "a comparison is for reading");
    assert!(!st.compared().expect("two").whole, "one text is not here");
    st.pick_version("v2");
    let mut behind = list(Vec::new(), 0, 1);
    behind.synced = false;
    st.list = Some(behind);
    assert!(st.cards().iter().chain(&st.own_cards()).all(|c| c.blocked == "Not synchronised"));
}

#[test]
fn the_preview_shows_only_what_the_client_is_told() {
    let mut i = item(item_row(1, ItemState::Decided, Tile::Discussion));
    let mut v = version("v1", Role::Answer, Some("yes"));
    v.decided = true;
    i.versions = vec![v];
    let status = |status| RequestStatus {
        id: id(1), status, intake: None, received_at: None, poll_after_seconds: None, revised: false, expired: false,
    };
    let sees = |answer: Option<&str>, s| {
        Some(ExternalAnswer::Result(Box::new(RequestResult {
            status: status(s),
            answer_id: answer.map(str::to_string),
            text: None,
            json: None,
            files: Vec::new(),
            replaces: Vec::new(),
            available_until: None,
        })))
    };
    assert_eq!(state_with(i.clone()).sees().0, "Not synchronised", "this seat sends the client on");
    i.client_sees = sees(None, ExternalStatus::Open);
    let st = state_with(i.clone());
    assert_eq!(st.sees(), ("Open".to_string(), String::new(), String::new()), "decided, not released");
    i.versions[0].json = Some("\"\u{200b}\"".into());
    let st = state_with(i.clone());
    assert!(!st.sees_hides() && st.shown().hidden, "not released");
    i.client_sees = sees(Some("v1"), ExternalStatus::Answered);
    assert!(state_with(i.clone()).sees_hides());
    i.versions[0].json = None;
    let st = state_with(i);
    assert_eq!(st.sees(), ("Answered".to_string(), "yes".to_string(), String::new()));
    assert!(!st.sees_hides() && !st.shown().hidden);
}

#[test]
fn an_entry_that_left_the_filter_says_so() {
    let mut st = state_with(item(item_row(1, ItemState::Answered, Tile::Done)));
    assert_eq!(st.left(), "");
    st.query.filter = Some(Tile::Waiting);
    assert_eq!(st.left(), "No longer in this filter: #00000001");
}

/// The categories as the engine cuts them, for the entry that stays open.
#[test]
fn an_entry_leaves_its_category_once_the_task_is_done() {
    let fits = |i: &ItemView| {
        let all = [Pick::Mine, Pick::MyVote, Pick::Check, Pick::NoAnswer, Pick::Closed];
        all.map(|p| in_filter(&ListQuery { pick: Some(p), ..ListQuery::default() }, i))
    };
    let mut i = item(item_row(1, ItemState::Waiting, Tile::Waiting));
    assert_eq!(fits(&i), [true, false, false, true, false]);
    i.row.check = Some(molt_core::check::CheckState::Rejected);
    assert_eq!(fits(&i), [true, false, true, true, false]);
    i.row.state = ItemState::Vote;
    let mut approach = card(4, Some("v0"));
    approach.op = "approach".to_string();
    i.cards = vec![approach];
    assert!(fits(&i)[3], "an approach is no answer");
    i.cards.push(card(5, Some("v1")));
    i.row.my_vote_missing = true;
    assert_eq!(fits(&i), [true, true, true, false, false]);
    i.row.my_vote_missing = false;
    i.row.check = None;
    assert_eq!(fits(&i), [false; 5], "voted: nothing left to do");
    i.cards[1].state = ProposalState::Rejected;
    assert!(fits(&i)[3], "a declined answer is none");
    i.row.withdrawal = true;
    assert!(!fits(&i)[3]);
    i.row.direction = Direction::Out;
    i.row.withdrawal = false;
    assert_eq!(fits(&i), [false; 5]);
    for tile in [Tile::Done, Tile::Discarded, Tile::Ended] {
        let i = item(item_row(1, ItemState::Answered, tile));
        assert_eq!(fits(&i), [false, false, false, false, true]);
    }
}

#[test]
fn every_state_has_its_steps() {
    use crate::consulate::steps::{steps, Stand, Step};
    use ItemState::*;
    let read = |i: &ItemView, lang| -> Vec<(String, Stand)> {
        steps(&Lexicon::of(lang), i).into_iter().map(|Step { label, stand }| (label, stand)).collect()
    };
    let (done, now, next, ended) = (Stand::Done, Stand::Now, Stand::ToCome, Stand::Ended);
    let way = |a, b, c| vec![("Received", done), ("Decision", a), ("Release", b), ("Pickup", c)];
    for (state, tile, want) in [
        (Waiting, Tile::Waiting, way(now, next, next)),
        (Discussion, Tile::Discussion, way(now, next, next)),
        (Vote, Tile::Discussion, way(now, next, next)),
        (Decided, Tile::Done, way(done, now, next)),
        (Decided, Tile::Discarded, way(done, now, next)[..3].to_vec()),
        (Answered, Tile::Done, way(done, done, now)),
        (Fetched, Tile::Done, way(done, done, done)),
        (Discarded, Tile::Discarded, vec![("Received", done), ("Discarded", done)]),
        (Withdrawn, Tile::Ended, vec![("Received", done), ("Withdrawn", ended)]),
        (Revoked, Tile::Ended, vec![("Received", done), ("Key revoked", ended)]),
    ] {
        let got = read(&item(item_row(1, state, tile)), 0);
        assert_eq!(got.iter().map(|(l, s)| (l.as_str(), *s)).collect::<Vec<_>>(), want, "{state:?}");
    }
    let mut out = item(item_row(1, Sent, Tile::Done));
    out.row.direction = Direction::Out;
    assert_eq!(read(&out, 1).iter().map(|(l, s)| (l.as_str(), *s)).collect::<Vec<_>>(), [("Beschluss", done), ("Freigabe", done), ("Abholung", now)]);
    out.row.state = Dropped;
    assert_eq!(read(&out, 0), [("Not sent".to_string(), ended)]);
    // taken back: nothing of the release is left standing
    let mut back = item(item_row(1, Vote, Tile::Discussion));
    back.row.revised = true;
    assert!(read(&back, 0)[2..].iter().all(|(_, s)| *s == next));
    // decided and never to leave
    let mut lost = item(item_row(1, Decided, Tile::Done));
    lost.release = Some(ReleaseView { secs: 0, held: Some("no longer on record".to_string()) });
    assert_eq!(read(&lost, 0)[2].1, ended);
    // the client is not told yet
    let mut early = item(item_row(1, Answered, Tile::Done));
    early.client_sees = Some(ExternalAnswer::Result(Box::new(RequestResult {
        status: RequestStatus {
            id: id(1), status: ExternalStatus::Open, intake: None, received_at: None, poll_after_seconds: None, revised: false, expired: false,
        },
        answer_id: None,
        text: None,
        json: None,
        files: Vec::new(),
        replaces: Vec::new(),
        available_until: None,
    })));
    assert_eq!(read(&early, 0)[2..].iter().map(|(_, s)| *s).collect::<Vec<_>>(), [now, next]);
}

#[test]
fn the_most_urgent_hint_comes_first() {
    let mut i = item(item_row(1, ItemState::Decided, Tile::Discussion));
    i.versions = vec![version("v1", Role::Answer, Some("one")), version("v2", Role::Answer, Some("two"))];
    i.cards = vec![card(5, Some("v1")), card(6, Some("v2"))];
    i.release = Some(ReleaseView { secs: 61, held: Some("paused".to_string()) });
    let mut st = state_with(i);
    (st.reachable, st.threshold) = (2, 3);
    st.pick_version("v1");
    st.item.as_mut().expect("item").cards[0].my_vote_missing = false;
    let texts = |st: &ConsulateUi| st.hints().into_iter().map(|h| h.text).collect::<Vec<_>>();
    assert_eq!(texts(&st), ["Your vote is missing: Answer 2", "Release waits: paused", "2 seats online, 3 needed"]);
    st.lang = 1;
    assert_eq!(texts(&st)[2], "2 Sitze online, 3 benötigt", "who can be reached, not who signed");
}

/// Chosen by hand it stays, also when another one wins.
#[test]
fn a_version_chosen_by_hand_stays() {
    let mut i = item(item_row(1, ItemState::Vote, Tile::Discussion));
    i.versions = ["v1", "v2", "v3"].map(|v| version(v, Role::Answer, Some(v))).to_vec();
    i.cards = vec![card(5, Some("v1")), card(6, Some("v2")), card(7, Some("v3"))];
    for (by_hand, want) in [(false, "v3"), (true, "v2")] {
        let mut st = state_with(i.clone());
        st.pick_version("v2");
        st.picked = by_hand;
        let mut won = i.clone();
        won.versions[2].decided = true;
        let (q, sel) = (st.query.clone(), st.selected.clone());
        assert!(st.land(2, &q, &sel, Views { item: Some(Ok(won)), ..Views::default() }));
        assert_eq!(st.version.as_deref(), Some(want));
    }
}

#[test]
fn every_version_says_how_it_stands() {
    let mut i = item(item_row(1, ItemState::Vote, Tile::Discussion));
    i.versions = vec![
        version("v1", Role::Approach, Some("a")),
        version("v2", Role::Answer, Some("b")),
        version("v3", Role::Answer, Some("c")),
        version("v4", Role::Answer, None),
    ];
    let mut cards = vec![card(5, Some("v1")), card(6, Some("v2")), card(7, Some("v3")), card(8, None)];
    (cards[0].state, cards[0].my_vote_missing) = (ProposalState::Applied, false);
    cards[1].state = ProposalState::Rejected;
    i.cards = cards;
    let mut st = state_with(i);
    st.pending = vec![ProposalRowData { id: 7, approvals: 1, threshold: 2, ..ProposalRowData::default() }];
    let rows: Vec<_> = st.version_rows().into_iter().map(|v| (v.name.to_string(), v.state.to_string(), v.owed, v.shown)).collect();
    let want = [
        ("Approach 1", "Decided", false, false),
        ("Answer 2", "Not accepted", false, false),
        ("Answer 3", "Vote 1/2", true, true),
        ("Answer 4", "No vote", false, false),
    ];
    assert_eq!(rows, want.map(|(a, b, c, d)| (a.to_string(), b.to_string(), c, d)));
}

/// A text that comes later is compared then.
#[test]
fn a_comparison_waits_for_both_texts() {
    let mut i = item(item_row(1, ItemState::Vote, Tile::Discussion));
    i.versions = vec![version("v1", Role::Answer, Some("one\ntwo")), version("v2", Role::Answer, None)];
    i.versions[0].json = Some("[1]".to_string());
    let mut st = state_with(i.clone());
    st.pick_version("v2");
    st.open_compare();
    assert_eq!(st.pair_at(), Some([0, 1]));
    let c = st.compared().expect("two");
    assert!(!c.whole && c.text.lines.is_empty());
    i.versions[1].text = Some("one\n2".to_string());
    let (q, sel) = (st.query.clone(), st.selected.clone());
    assert!(st.land(2, &q, &sel, Views { item: Some(Ok(i)), ..Views::default() }));
    let c = st.compared().expect("two");
    assert!(c.whole && !c.json.same);
    assert_eq!(c.text.lines.iter().map(|l| l.tone).collect::<Vec<_>>(), [0, 2, 1]);
    st.compare_with(1, 0);
    assert!(st.compared().is_some_and(|c| c.text.same && c.json.same));
}

#[test]
fn an_entry_deleted_here_reads_expired() {
    let mut st = state_with(item(item_row(1, ItemState::Answered, Tile::Done)));
    let (q, sel) = (st.query.clone(), st.selected.clone());
    assert!(st.land(2, &q, &sel, Views { item: Some(Err(())), ..Views::default() }));
    assert!(st.gone && st.item.is_none());
}

#[test]
fn another_republic_starts_over() {
    let mut st = state_with(item(item_row(1, ItemState::Waiting, Tile::Waiting)));
    st.asked = 4;
    assert!(st.enter("w2"));
    assert!(st.selected.is_empty() && st.item.is_none() && st.list.is_none());
    let q = st.query.clone();
    assert!(!st.land(4, &q, "", Views { list: Some(list(Vec::new(), 0, 1)), ..Views::default() }), "asked before the switch");
    assert!(!st.enter("w2"));
}

#[test]
fn a_release_names_its_time_or_what_holds_it() {
    let mut i = item(item_row(1, ItemState::Decided, Tile::Discussion));
    i.release = Some(ReleaseView { secs: 61, held: None });
    assert_eq!(state_with(i.clone()).release(), "Released at the latest in 2 min");
    i.release = Some(ReleaseView { secs: 61, held: Some("paused".to_string()) });
    let mut st = state_with(i.clone());
    st.lang = 1;
    assert_eq!(st.release(), "Freigabe wartet: pausiert");
    i.release = Some(ReleaseView { secs: 0, held: Some("no longer on record".to_string()) });
    assert_eq!(state_with(i.clone()).release(), "Never released: no longer on record");
    assert_eq!(state_with(i).sees().0, "Not synchronised");
}

#[test]
fn a_number_field_is_empty_or_a_number() {
    assert_eq!(number(" "), Ok(None));
    assert_eq!(number("5"), Ok(Some(5)));
    assert_eq!(number("5x"), Err(()));
    assert_eq!(number("-1"), Err(()));
}

/// The titles and notes carry what a voter must know, in both languages.
#[test]
fn votes_have_titles_in_both_languages() {
    let off = json!({"op": "mode", "rev": 2, "value": "off", "off_rev": 1});
    if let Err(e) = molt_core::consulate::check(&off) {
        panic!("fixture: {e}");
    }
    assert_eq!(op_title(0, &off).as_deref(), Some("Consulate: switch off"));
    assert_eq!(op_title(1, &off).as_deref(), Some("Konsulat: abschalten"));
    assert_eq!(op_notes(1, &off, &[]), ("Abschalten - verwirft offene Anfragen".to_string(), true));
    assert_eq!(op_title(0, &json!({"op": "add_note"})), None);
}

#[test]
fn an_unvoted_limit_reads_as_the_dao_default() {
    let k = molt_core::consulate::KeyView {
        key: KEY.to_string(),
        desc: "shop\nthe order desk".to_string(),
        rev: 1,
        gen: 1,
        limits: KeyLimits::default(),
        effective: Limits::default(),
        stopped: false,
        overlap_until: None,
        to_reveal: false,
        open: 5,
    };
    let r = key_row(&Lexicon::of(0), &k, 100, String::new());
    assert!(!r.own && r.full);
    let note = |stopped, until| {
        let k = molt_core::consulate::KeyView { stopped, overlap_until: until, ..k.clone() };
        key_row(&Lexicon::of(0), &k, 100, String::new()).note.to_string()
    };
    assert_eq!((note(false, None).as_str(), note(true, Some(200)).as_str()), ("Valid", "Revocation up for a vote - stopped on this seat"));
    assert!(note(false, Some(101)).starts_with("Old key works until"));
    assert_eq!(note(false, Some(100)), "Valid", "over");
    assert_eq!((r.name.as_str(), r.desc.as_str(), r.open.as_str()), ("shop", "the order desk", "5 of 5 open"));
    let own = molt_core::consulate::KeyView { limits: KeyLimits { open: Some(9), ..KeyLimits::default() }, ..k };
    assert!(key_row(&Lexicon::of(0), &own, 0, String::new()).own);
}

#[test]
fn why_a_vote_can_no_longer_pass_is_localized() {
    let why = molt_core::consulate::ConsulateRefusal::Void(molt_core::consulate::VoidReason::Decided).to_string();
    assert_eq!(crate::i18n::localize_consulate_moot(1, &why), "schon entschieden");
    assert_eq!(crate::i18n::localize_consulate_moot(0, &why), why);
}

/// A seat still catching up does not know the key's current secret: the
/// voter keeps the hint.
#[test]
fn a_new_secret_is_named_even_where_the_earlier_one_is_unknown() {
    let key = |rev: u32, gen: u32| {
        let past: Vec<String> = (1..gen).rev().map(|g| format!("{g:064x}")).collect();
        json!({
            "op": "key_set", "key": format!("{:016x}", 1), "rev": rev, "gen": gen, "pk": format!("{gen:064x}"),
            "past": past, "overlap_secs": 7200, "desc": "shop",
            "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
        })
    };
    let hint = |card: &serde_json::Value, applied: &[serde_json::Value]| {
        if let Err(e) = molt_core::consulate::check(card) {
            panic!("fixture: {e}");
        }
        op_notes(0, card, applied).0.contains("New secret - the old one works for 2 h")
    };
    assert!(hint(&key(2, 2), &[key(1, 1)]), "a renewal");
    assert!(hint(&key(2, 2), &[]), "a renewal, the earlier one unknown");
    assert!(hint(&key(4, 3), &[key(1, 1)]), "a renewal, an older one known");
    assert!(!hint(&key(3, 2), &[key(2, 2)]), "an edit after a renewal");
    assert!(!hint(&key(2, 1), &[]), "an edit, never renewed");
    assert!(!hint(&key(1, 1), &[]), "a new key");
}

#[test]
fn a_threads_refusals_read_german() {
    let e = |t: &str| crate::i18n::localize_error(1, &molt_core::MoltError::BadPayload(t.into()));
    assert!(e("unknown request").ends_with("unbekannte Anfrage"), "{}", e("unknown request"));
    assert!(e("request deleted").ends_with("Anfrage gelöscht"), "{}", e("request deleted"));
}
