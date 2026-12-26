// SPDX-License-Identifier: GPL-3.0-or-later

//! What went without having passed may be quoted in the votes there were then.

use molt_core::check::CheckResult;
use molt_core::ext_store::Book;
use molt_core::{ProposalState, Surface};
use serde_json::json;

use super::check_tests::*;
use super::contact_tests::{connected, Dao};
use super::drive_tests::runtime;
use super::message_tests::{peer, talk};

/// A vote on the partner's limit, with a word said there.
fn limit(b: &mut Dao, n: u8, bytes: u32, text: &str) -> u64 {
    let to = peer(b);
    b.seat().cmd_diplomacy_limit(to, bytes).expect("put up");
    let vote = newest(b);
    discuss(b, n, patch(vote), text);
    vote
}

/// The node's beats, with the check's own.
fn beats(b: &mut Dao, secs: u64) {
    for _ in 0..3 {
        b.pass(secs.div_ceil(3));
        b.seat().check_tick();
        b.seat().check_settle(true);
        // its command says nothing
        b.seat().check.runner.retry_now();
    }
}

/// Two partners whose texts all passed at `b`.
fn passed() -> (Dao, Dao) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    judge_all(&mut b, CheckResult::Ok);
    beats(&mut b, 3);
    (a, b)
}

/// A name that was voted down or replaced may be quoted; what is put to the
/// vote later cannot do so.
#[test]
fn a_name_that_went_stays_quoted() {
    for adopted in [false, true] {
        let rt = runtime();
        let _guard = rt.enter();
        let (_a, mut b) = passed();
        limit(&mut b, 20, 2_000, "of-the-limit");
        assert!(read_by_agents(&mut b, "of-the-limit"));
        rename(&mut b, MARK);
        let vote = newest(&mut b);
        beats(&mut b, 3);
        assert_eq!(judge_all(&mut b, CheckResult::Rejected), 1);
        assert!(!read_by_agents(&mut b, "of-the-limit"));
        if adopted {
            let payload = b.seat().proposals[&vote].payload.clone();
            b.decide(payload);
            beats(&mut b, 3);
            rename(&mut b, "Harbour");
            let id_new = newest(&mut b);
            let next = b.seat().proposals[&id_new].payload.clone();
            b.decide(next);
        }
        b.seat().proposals.get_mut(&vote).expect("the vote").state = ProposalState::Rejected;
        assert!(!read_by_agents(&mut b, "of-the-limit"), "at once");
        beats(&mut b, 3);
        judge_all(&mut b, CheckResult::Ok);
        assert!(!read_by_agents(&mut b, "of-the-limit"), "adopted {adopted}");
        limit(&mut b, 21, 3_000, "said-later");
        assert!(read_by_agents(&mut b, "said-later"));
    }
}

/// One that came and went between two beats too.
#[test]
fn a_name_nobody_here_saw_open_stays_quoted() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = passed();
    limit(&mut b, 20, 2_000, "of-the-limit");
    rename(&mut b, MARK);
    let vote = newest(&mut b);
    b.seat().proposals.get_mut(&vote).expect("the vote").state = ProposalState::Rejected;
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    beats(&mut b, 3);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
}

/// The node stops after the store let a text go and before anything else.
#[test]
fn a_stop_after_the_deletion_opens_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    limit(&mut b, 20, 2_000, "of-the-limit");
    while let Some(i) = next(&mut b) {
        judge(&mut b, &i, if i.id == id { CheckResult::Rejected } else { CheckResult::Ok });
    }
    beats(&mut b, 3);
    let to = peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "delete" }));
    b.pass(600);
    assert!(b.seat().dip.ext.open.as_ref().is_some_and(|o| o.shelf.root(&crate::ext_store::shelf::hash_of(&id)).is_none()));
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    reopen(&mut b);
    discuss(&mut b, 21, patch(20_000), "as another build");
    let vote = b.seat().proposals.iter().find(|(_, p)| p.payload["op"] == "limit").map(|(id, _)| *id).expect("the vote");
    discuss(&mut b, 22, patch(vote), "of-the-limit");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    beats(&mut b, 3);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
}

/// Opened from a backup, which brings the votes and the chat and no checks.
#[test]
fn a_restore_does_not_open_what_was_withheld() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    limit(&mut b, 20, 2_000, "of-the-limit");
    while let Some(i) = next(&mut b) {
        judge(&mut b, &i, if i.id == id { CheckResult::Rejected } else { CheckResult::Ok });
    }
    beats(&mut b, 3);
    b.seat().dip.ext.open.as_mut().expect("open").shelf.discard(&crate::ext_store::shelf::hash_of(&id));
    beats(&mut b, 3);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    reopen_with(&mut b, |dir| std::fs::remove_file(dir.join("consulate").join("checks.state")).expect("it was there"));
    let vote = b.seat().proposals.iter().find(|(_, p)| p.payload["op"] == "limit").map(|(id, _)| *id).expect("the vote");
    discuss(&mut b, 21, patch(vote), "of-the-limit");
    judge_all(&mut b, CheckResult::Ok);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    beats(&mut b, 3);
    judge_all(&mut b, CheckResult::Ok);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    let later = b.seat().proposals[&vote].payload.clone();
    b.seat().proposals.insert(vote + 1_000, crate::ProposalRecord::new(Surface::Diplomacy, later, "a".into()));
    discuss(&mut b, 22, patch(vote + 1_000), "said-later");
    assert!(read_by_agents(&mut b, "said-later"));
}

/// A card that goes with no other in its place.
#[test]
fn a_card_that_went_stays_quoted() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = connected();
    set_up(&mut b);
    limit(&mut b, 20, 2_000, "of-the-limit");
    while let Some(i) = next(&mut b) {
        let card = i.json.as_ref().is_some_and(|j| j.0.contains("relays"));
        judge(&mut b, &i, if card { CheckResult::Rejected } else { CheckResult::Ok });
    }
    beats(&mut b, 3);
    let o = b.seat().dip.ext.open.as_mut().expect("open");
    let cards: Vec<_> = o.shelf.index().carded().flat_map(|pk| o.shelf.index().cards_of(pk)).collect();
    assert!(!cards.is_empty());
    cards.iter().for_each(|id| o.shelf.discard(id));
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    beats(&mut b, 3);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
}

/// A card another one took the place of counts until it is gone.
#[test]
fn a_card_that_waits_to_go_still_counts() {
    use crate::check::kept::{Judged, Word};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    limit(&mut b, 20, 2_000, "of-the-limit");
    // no note can be written, so nothing goes
    let file = b.seat().active.as_ref().expect("open").dir.join("consulate").join("checks.state");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir_all(file.join("in-the-way")).expect("dir");
    b.seat().check.file.adopt(Ok(None));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada II", "desc": "", "logo": false }));
    talk(&mut a, &mut b, 3);
    let pass = |b: &mut Dao, ids: Vec<molt_net::ext_frames::Hash>| {
        for id in ids {
            let judged = Judged { digest: String::new(), word: Word::Ok, at: 1 };
            b.seat().check.file.edit_text(&(Book::Diplomacy, id), |t| t.judged = Some(judged));
        }
    };
    let asked: Vec<_> = b.seat().dip_texts().into_keys().collect();
    pass(&mut b, asked);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    let all: Vec<_> = b.seat().dip_texts_held().expect("caught up").into_iter().collect();
    pass(&mut b, all);
    assert!(read_by_agents(&mut b, "of-the-limit"));
}

/// The key was renewed before anything looked at the old card: the checker
/// gets both, and then the votes on the partner are read.
#[test]
fn the_card_of_the_key_before_is_checked_too() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    super::rekey_tests::renew(&mut a, 2);
    talk(&mut a, &mut b, 6);
    super::rekey_tests::verify(&mut b);
    set_up(&mut b);
    talk(&mut a, &mut b, 3);
    limit(&mut b, 20, 2_000, "of-the-limit");
    beats(&mut b, 3);
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    let clients: std::collections::BTreeSet<String> = b.seat().dip_texts().into_values().map(|t| t.client).collect();
    assert_eq!(clients.len(), 1, "one partner: {clients:?}");
    judge_all(&mut b, CheckResult::Ok);
    assert!(read_by_agents(&mut b, "of-the-limit"));
    // the store's own rounds, with nobody's hand in them
    for _ in 0..4 {
        talk(&mut a, &mut b, 2);
        beats(&mut b, 120);
    }
    judge_all(&mut b, CheckResult::Ok);
    assert!(read_by_agents(&mut b, "of-the-limit"));
}

/// While the store asks the others for what it lacks, nothing is lost.
#[test]
fn a_store_that_catches_up_lost_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    super::rekey_tests::renew(&mut a, 2);
    talk(&mut a, &mut b, 6);
    super::rekey_tests::verify(&mut b);
    set_up(&mut b);
    talk(&mut a, &mut b, 3);
    limit(&mut b, 20, 2_000, "of-the-limit");
    beats(&mut b, 3);
    b.seat().dip.ext.open.as_mut().expect("open").shelf.meta.synced = false;
    b.seat().check_tick();
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    b.seat().dip.ext.open.as_mut().expect("open").shelf.meta.synced = true;
    beats(&mut b, 3);
    judge_all(&mut b, CheckResult::Ok);
    assert!(read_by_agents(&mut b, "of-the-limit"));
}

/// Both texts are there and rejected, in two rows by now: a pair that was
/// shown together once is none.
#[test]
fn a_pair_from_two_rows_is_not_released() {
    use crate::Caller;
    use molt_core::Command;
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = renamed(&format!("{MARK} one"));
    judge_all(&mut b, CheckResult::Rejected);
    let seen = contact(&mut b, Caller::Window).precheck;
    let (id, beside) = (seen.check_id.expect("an id"), seen.check_beside.expect("two"));
    rename(&mut b, &format!("{MARK} two"));
    let id_new = newest(&mut b);
    let two = b.seat().proposals[&id_new].payload.clone();
    b.decide(two);
    b.pass(10);
    rename(&mut b, &format!("{MARK} one"));
    b.pass(10);
    judge_all(&mut b, CheckResult::Rejected);
    let one = |id: &str, beside: Option<&str>| Command::CheckRelease { store: Book::Diplomacy, id: id.to_string(), beside: beside.map(str::to_string) };
    let got = body(ask(&mut b, Caller::Window, one(&id, Some(&beside))));
    assert!(got.contains("what was shown has changed"), "{got}");
    for id in [&id, &beside] {
        ask(&mut b, Caller::Window, one(id, None)).expect("there, each for itself");
    }
    assert!(b.seat().proposals.values().any(|p| p.surface == Surface::Diplomacy));
}

/// A noted vote is let go of once nothing of it can be read here: it is
/// decided, its discussion is gone, and what is under way would be too old.
#[test]
fn a_noted_vote_goes_with_its_discussion() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = passed();
    let vote = limit(&mut b, 20, 2_000, "of-the-limit");
    rename(&mut b, MARK);
    let named = newest(&mut b);
    beats(&mut b, 3);
    b.seat().proposals.get_mut(&named).expect("the vote").state = ProposalState::Rejected;
    beats(&mut b, 3);
    let noted = |b: &mut Dao, vote: u64| {
        let at = b.d.now;
        let st = b.seat();
        st.check.quoting_at = 0;
        st.prune_quoting(at);
        st.check.file.kept.quoting.contains_key(&vote)
    };
    assert!(noted(&mut b, vote) && noted(&mut b, named));
    let now = b.d.now;
    let window = now - b.seat().compaction_cutoff(now);
    b.seat().proposals.get_mut(&vote).expect("the vote").state = ProposalState::Rejected;
    let said = b.seat().chat.clone();
    b.seat().chat.retain(|m| m.channel != patch(vote));
    assert!(noted(&mut b, vote), "a late word may still come");
    b.d.now += window + 10;
    b.seat().chat = said;
    assert!(noted(&mut b, vote), "its discussion is here");
    assert!(!noted(&mut b, named), "nobody said a word there");
    b.seat().chat.retain(|m| m.channel != patch(vote));
    b.seat().proposals.get_mut(&vote).expect("the vote").state = ProposalState::Proposed;
    assert!(noted(&mut b, vote), "open");
    b.seat().proposals.get_mut(&vote).expect("the vote").state = ProposalState::Rejected;
    assert!(!noted(&mut b, vote));
}
