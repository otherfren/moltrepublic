//! What gives a part leave: which result comes before it, who told that, and
//! what each seat named, for good.

use std::collections::BTreeMap;

use molt_core::ext_store::bots::Memory;
use molt_core::wake::{WakeAction, WhyHere};
use molt_core::ChainBlock;
use molt_net::ext_frames::ExtFrame;

use super::*;
use crate::ext_store::bots::Choices;
use crate::ext_store::shelf::Tomb;

impl Town {
    fn on(&mut self, name: &str, blocks: &[ChainBlock]) {
        self.w.st(name).adopt_chain(blocks.to_vec());
    }

    fn chain_of(&mut self, name: &str) -> Vec<ChainBlock> {
        self.w.st(name).chain.blocks.clone()
    }

    /// A reply of a generation that the chain returned with it does not know.
    fn branched(&mut self) -> (String, Vec<ChainBlock>) {
        let without = self.chain_of("a");
        for state in [CustomerState::Blocked, CustomerState::Active] {
            self.change(1, state);
            self.live(2);
        }
        let id = self.decided(1, "hello", &[]);
        self.gate();
        (id, without)
    }

    pub(super) fn mark_of(&mut self, at: &str, by: &str, id: &str) -> BotRecord {
        let of = |r: &BotRecord| matches!(r, BotRecord::Mark(m) if m.by == by);
        self.records(at, id).into_iter().find(of).expect("a mark")
    }

    fn draft_of(&mut self, at: &str, id: &str) -> BotRecord {
        self.records(at, id).into_iter().find(|r| matches!(r, BotRecord::Reply(_))).expect("a draft")
    }

    /// Seconds in steps no seat takes for having been away.
    fn while_away(&mut self, secs: u64) {
        for _ in 0..=secs / 29 {
            self.w.now += 28;
            self.live(1);
        }
    }

    /// Writes seat `name`'s store, and starts it from the disk.
    fn crash(&mut self, name: &str, writes: bool) {
        let now = self.w.now;
        let st = self.w.st(name);
        if writes {
            assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
        }
        st.ext_bots.open = None;
    }
}

fn said(b: &Bridge, id: &str, at: u64, step: Step) -> BotRecord {
    BotRecord::Report(b.sign(Report { bot: BOT.into(), action: id.to_string(), at, step }))
}

fn name_of(r: &BotRecord) -> String {
    if let BotRecord::Report(r) = r { report_name(r) } else { panic!("a report") }
}

fn no(part: u32) -> Step {
    Step::Refused { part, reason: x("no") }
}

/// The second machine went on from the word it gave on the first one's part,
/// and is lost too: the third finds that part in doubt.
#[test]
fn whoever_told_the_result_before_may_have_sent_the_next() {
    let (mut t, mut one) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    one.mood = Mood::Silent;
    one.deliver(&mut t, "a", &id, 3).expect("the first part");
    let mut two = t.takes_over();
    assert_eq!(two.deliver(&mut t, "a", &id, 3), Err(No::Stopped { stop: Stop::Uncertain }));
    two.report(t.st("a"), &id, accepted(0)).expect("the operator found it");
    two.mood = Mood::Silent;
    two.deliver(&mut t, "a", &id, 3).expect("the second part");
    assert_eq!(two.sent, [(id.clone(), 1)]);
    let mut three = t.takes_over();
    for name in ABC {
        assert_eq!(three.deliver(&mut t, name, &id, 3), Err(No::Stopped { stop: Stop::Uncertain }), "{name}");
        let v = b_view(&three, &mut t, name, &id);
        assert!(matches!(v.results.get(&1), Some(PartResult::Uncertain { .. })), "{name}");
    }
    assert!(three.sent.is_empty());
    // it still may tell what it did, and nothing it had no part in
    assert_eq!(two.report(t.st("b"), &id, accepted(1)), Ok(ReportResult::Stored));
    let next = t.decided(1, "more", &[]);
    t.gate();
    assert_eq!(two.report(t.st("b"), &next, begun(1)), Err(No::NotYourBot));
    three.report(t.st("a"), &id, accepted(1)).expect("the operator found it");
    three.deliver(&mut t, "a", &id, 3).expect("the last part");
    three.deliver(&mut t, "a", &next, 1).expect("the next one");
    assert_eq!(three.sent, [(id, 2), (next, 0)]);
}

/// A branch comes and goes, and an older mark of the seat's own turns up
/// between: it names what it named.
#[test]
fn a_seats_choice_outlives_a_branch() {
    let (mut t, b) = Town::served();
    let (id, without) = t.branched();
    let old = t.mark_of("c", "b", &id);
    let main = t.chain_of("b");
    t.up("ab");
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "b", &id);
    assert_eq!(named.len(), 1);
    t.up("b");
    t.on("b", &without);
    t.live(1);
    assert!(t.life("b", &id).is_some_and(|l| l.aside.is_some()), "nothing vouches for it");
    let held = t.mark_of("b", "b", &id);
    t.send("c", "b", &[old, said(&b, &id, now - 50, begun(1))]);
    assert_eq!(t.mark_of("b", "b", &id), held, "an older mark replaces none");
    t.on("b", &main);
    t.live(3);
    assert_eq!(t.vouches("b", "b", &id), named);
}

/// The same where the reply was deleted while the branch was gone.
#[test]
fn a_seats_choice_outlives_the_reply() {
    let (mut t, b) = Town::served();
    let (id, without) = t.branched();
    let draft = t.draft_of("c", &id);
    let main = t.chain_of("b");
    t.up("ab");
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "b", &id);
    assert_eq!(named.len(), 1);
    t.up("bc");
    ["b", "c"].into_iter().for_each(|n| t.on(n, &without));
    t.live(62);
    t.w.now += RETENTION;
    t.live(62);
    for name in ["b", "c"] {
        assert_eq!((t.life(name, &id), t.tomb(name, &id)), (None, None), "{name}");
        t.on(name, &main);
    }
    t.live(1);
    let other = said(&b, &id, now - 50, begun(1));
    for (from, to) in [("b", "c"), ("c", "b")] {
        t.send(from, to, &[draft.clone(), other.clone()]);
    }
    t.live(200);
    assert_eq!(t.vouches("c", "c", &id), [name_of(&other)], "c never named another");
    assert!(t.vouches("b", "b", &id).is_empty(), "what it named is not here yet");
    t.up("abc");
    t.live(200);
    assert_eq!(t.vouches("a", "b", &id), named);
}

/// A seat that lost its memory hears one of its marks again, maybe not the
/// last: it keeps what that says, and names nothing more.
#[test]
fn a_seat_without_its_memory_adds_nothing_to_an_old_mark() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "b", &id);
    assert_eq!(named.len(), 1);
    t.forgets("b");
    assert_eq!(t.vouches("b", "b", &id), named);
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    t.live(200);
    assert_eq!(t.vouches("a", "a", &id).len(), 2);
    assert_eq!(t.vouches("b", "b", &id), named, "it may have named another result");
    t.crash("b", true);
    t.live(200);
    assert_eq!(t.vouches("b", "b", &id), named, "nor after a start");
    assert_eq!(view(&b, &mut t, &id).stop, None, "the two others do");
}

/// The first report a seat holds is the one it names, whatever comes before
/// its mark is made, a crash too.
#[test]
fn the_first_report_held_is_named() {
    for crash in [false, true] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        let now = t.w.now;
        let mut names = Vec::new();
        for (first, other) in [(begun(2), begun(1)), (accepted(0), no(0))] {
            let (first, other) = (said(&b, &id, now, first), said(&b, &id, now - 50, other));
            t.send("a", "c", std::slice::from_ref(&first));
            if crash {
                t.crash("c", true);
                t.live(1);
            }
            t.send("a", "c", &[other]);
            t.live(200);
            names.push(name_of(&first));
            assert_eq!(t.vouches("c", "c", &id), names, "crash: {crash}");
            assert_eq!(t.vouches("a", "c", &id), names, "crash: {crash}");
        }
    }
}

/// At its own door a crash before the mark is made changes nothing either.
#[test]
fn a_report_kept_is_named_without_its_mark() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let first = said(&b, &id, now, begun(2));
    // the first of the two writes of a report
    t.put("a", vec![first.clone()]).expect("kept");
    assert!(t.vouches("a", "a", &id).is_empty(), "no mark yet");
    t.crash("a", false);
    t.live(1);
    t.send("b", "a", &[said(&b, &id, now - 50, begun(1))]);
    t.live(200);
    assert_eq!(t.vouches("a", "a", &id), [name_of(&first)]);
}

/// What the seats named stays, however many others come.
#[test]
fn a_named_report_makes_no_way() {
    for late in [false, true] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        let now = t.w.now;
        let many: Vec<BotRecord> = (1..13).map(|i| said(&b, &id, now - i, begun(1))).collect();
        if late {
            t.up("ab");
        }
        assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
        t.live(3);
        assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
        t.live(3);
        for name in ABC {
            t.send(if name == "a" { "b" } else { "a" }, name, &many);
            let refusals: Vec<BotRecord> = (0..12).map(|i| said(&b, &id, now, Step::Refused { part: 0, reason: x(&i.to_string()) })).collect();
            t.send(if name == "a" { "b" } else { "a" }, name, &refusals);
        }
        t.up("abc");
        t.while_away(1_000);
        for name in ABC {
            let v = b_view(&b, &mut t, name, &id);
            assert_eq!((v.begun.map(|b| b.at), v.stop, v.next), (Some(now), None, Some(1)), "{name}, late: {late}");
            let held = t.records(name, &id).into_iter().filter(|r| matches!(r, BotRecord::Report(r) if matches!(r.said.step, Step::Begun { .. }))).count();
            assert_eq!(held, 4, "{name}, late: {late}");
        }
        assert!(t.same_rows(), "late: {late}");
    }
}

/// A seat that was cut off while it ran compares before it answers again.
#[test]
fn a_seat_that_was_cut_off_compares_first() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(view(&b, &mut t, &id).stop, None);
    t.up("ac");
    t.w.st("c").bots_hold(&person(1), Some(10_000)).expect("held");
    t.live(3);
    t.up("b");
    // until what it knows of their heads is old
    t.run(800);
    t.up("abc");
    assert_eq!(b.action(t.st("b"), &id), Err(No::NotSynced));
    t.live(120);
    assert!(matches!(b_view(&b, &mut t, "b", &id).stop, Some(Stop::Held { .. })));
}

/// The others list a reply of which nothing arrives: an older copy names
/// nothing of it before that is given up.
#[test]
fn what_is_on_its_way_is_waited_for() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let dir = t.w.seats.iter().find(|s| s.name == "c").expect("a seat").dir.join(Book::Bots.as_str());
    let copy = tempfile::tempdir().expect("a place");
    t.crash("c", true);
    copy_all(&dir, copy.path());
    t.live(200);
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "c", &id);
    assert_eq!(named.len(), 1);
    t.crash("c", true);
    std::fs::remove_dir_all(&dir).expect("gone");
    copy_all(copy.path(), &dir);
    // its lists come through, no record does
    let no_record = |_: &str, to: &str, f: &[u8]| to != "c" || !matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)));
    let other = said(&b, &id, now - 50, begun(1));
    for _ in 0..20 {
        t.beat_with(no_record);
        t.meet();
        t.send("b", "c", std::slice::from_ref(&other));
        assert!(t.vouches("c", "c", &id).is_empty());
    }
    for _ in 0..600 {
        t.w.now += 28;
        t.beat_with(no_record);
        t.meet();
    }
    assert!(t.open("c").level, "it was asked for in vain");
    assert_eq!(t.vouches("c", "c", &id), [name_of(&other)], "it goes on");
}

/// A begun reply of a generation the chain does not have now stands in
/// nobody's way.
#[test]
fn a_reply_set_aside_holds_no_later_one() {
    let (mut t, mut b) = Town::served();
    let (id, without) = t.branched();
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    t.displace(&without);
    // no seat shows the longer chain any more
    t.w.finalize();
    let next = t.decided(1, "more", &[]);
    t.gate();
    assert_eq!(b.action(t.st("a"), &id), Err(No::NotFound));
    b.deliver(&mut t, "a", &next, 1).expect("nothing is before it");
}

/// A result is here before the beginning it follows.
#[test]
fn a_result_without_its_beginning_waits() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.up("bc");
    t.send("b", "c", &[said(&b, &id, t.w.now, accepted(0))]);
    t.live(1);
    let v = b_view(&b, &mut t, "c", &id);
    assert_eq!((v.begun, v.next, v.text), (None, None, None));
    assert_eq!(v.stop, Some(Stop::Seats { have: 0, need: 2 }));
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("c"), &id, now + 700, begun(2)), Err(No::Ahead));
    assert_eq!(b.report_of(t.st("c"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(100);
    let v = b_view(&b, &mut t, "c", &id);
    assert_eq!((v.next, v.stop), (Some(1), None));
}

/// A beginning that does not count is told so each time, whatever else stops
/// the reply; one that never was one is not kept beside the first.
#[test]
fn a_beginning_that_does_not_count_is_told_so() {
    let (mut t, one) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let at = t.w.now;
    assert_eq!(one.report_of(t.st("a"), &id, at, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    assert_eq!(one.report_of(t.st("b"), &id, at + 900, begun(2)), Err(No::Ahead));
    let told = Ok(ReportTold { result: ReportResult::Contradicts, stop: Some(Stop::Contradicts) });
    for held in [false, true] {
        if held {
            t.w.st("b").bots_hold(&person(1), Some(1_000)).expect("held");
            t.live(3);
        }
        for _ in 0..2 {
            assert_eq!(one.report_told(t.st("b"), &id, at + 1, begun(2)), told, "held: {held}");
        }
    }
    let v = one.report_told(t.st("b"), &id, at, begun(2)).expect("told");
    assert!(v.result == ReportResult::Duplicate && matches!(v.stop, Some(Stop::Held { .. })), "{v:?}");
    let until = view(&one, &mut t, &id).until.expect("decided");
    t.w.now = until;
    t.live(200);
    assert_eq!(one.report_of(t.st("b"), &id, until, begun(2)), Err(No::Stopped { stop: Stop::Ended }));
}

/// What a machine of a branch that went brought is not shown.
#[test]
fn what_the_chain_does_not_have_is_not_told() {
    let (mut t, one) = Town::served();
    let without = t.chain_of("a");
    let two = t.takes_over();
    let e = two.event(1, 1, 1, "one");
    two.events(t.st("a"), vec![e.clone()]).expect("told");
    let c = Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms: t.w.now * 1_000, reachable: true, name: x("one"), username: None, home: None };
    two.contact(t.st("a"), c).expect("told");
    t.live(5);
    let id = t.decided(1, "hello", &[&e.id()]);
    t.gate();
    let first = said(&one, &id, t.w.now, begun(2));
    ABC.into_iter().for_each(|n| t.send(if n == "a" { "b" } else { "a" }, n, std::slice::from_ref(&first)));
    t.live(3);
    let look = |t: &mut Town, by: &Bridge| {
        let row = t.st("a").bridge_customers(&by.key, BOT, "").expect("told").remove(0);
        (by.actions(t.st("a"))[0].answers.clone(), view(by, t, &id).answers, row.context_id)
    };
    assert_eq!(look(&mut t, &two), (vec!["m:1".to_string()], vec!["m:1".to_string()], Some(chat(1))));
    t.displace(&without);
    t.w.finalize();
    assert_eq!(look(&mut t, &one), (vec![], vec![], None));
}

/// While an admission waits for its ten minutes a second invitation of the
/// same person is not kept: it would undo a later end.
#[test]
fn what_only_waits_is_not_kept() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    t.invite_by(3, T0 + 5 * DAY, false);
    assert_eq!(b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)), Ok(A::Pending));
    t.live(6);
    assert_eq!((t.set(2).gen, t.set(2).state), (1, CustomerState::Active));
    let before = t.open("a").shelf.roots().count();
    let second = Redemption { gen: 2, ..Bridge::redemption("0b", 3, 3, 2) };
    assert_eq!(b.redeem(t.st("a"), second.clone()), Ok(A::Pending));
    assert_eq!(t.open("a").shelf.roots().count(), before);
    t.change(2, CustomerState::Ended);
    t.live(200);
    t.gate();
    assert_eq!((t.set(2).gen, t.set(2).state), (1, CustomerState::Ended), "ended is ended");
    // asked for again after the end it lets them in
    assert_eq!(b.redeem(t.st("a"), second), Ok(A::Pending));
    t.live(6);
    assert_eq!((t.set(2).gen, t.set(2).state), (2, CustomerState::Active));
}

impl Town {
    fn list(&mut self, name: &str) -> &mut Choices {
        self.open(name).shelf.meta.choices.as_mut().expect("a list")
    }

    /// The lists seat `name` knows of.
    fn lists(&mut self, name: &str) -> BTreeMap<String, String> {
        let st = self.w.st(name);
        st.bots_lists(st.bots_open().expect("open"))
    }
}

/// Once the list let a reply go, its draft and another beginning may come
/// back from anywhere: nothing is chosen a second time.
#[test]
fn a_choice_that_went_opens_no_second_one() {
    let (mut t, mut b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let draft = t.draft_of("a", &id);
    b.deliver(&mut t, "a", &id, 1).expect("delivered");
    t.live(200);
    t.w.finalize();
    assert!(t.list("c").has(&id));
    t.while_away(RETENTION);
    t.live(200);
    assert_eq!(t.life("c", &id), None, "deleted");
    assert!(t.list("c").has(&id), "it could still begin");
    t.w.now += 30 * DAY;
    t.live(200);
    assert!(!t.list("c").has(&id));
    // the tombstone's time goes by too
    t.w.now += crate::ext_store::shelf::TOMB_SECS;
    t.live(200);
    assert_eq!(t.tomb("c", &id), None);
    let now = t.w.now;
    t.send("a", "c", &[draft, said(&b, &id, now - 50, begun(2))]);
    t.live(200);
    assert!(t.vouches("c", "c", &id).is_empty());
    assert!(!t.list("c").has(&id));
}

/// A seat's store was lost and began anew on a branch that never had the
/// reply; the reply is decided again above that. The seat may have named one.
#[test]
fn a_list_begun_on_another_branch_names_nothing_of_before() {
    let (mut t, b) = Town::served();
    let (id, without) = t.branched();
    let op = t.w.st("a").chain.consulate.group.iter().find(|(_, e)| e["op"] == "reply").expect("decided").1.clone();
    let draft = t.draft_of("a", &id);
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "a", &id);
    assert_eq!((named.len(), t.vouches("a", "c", &id)), (1, named.clone()));
    t.displace(&without);
    // no seat shows the longer chain any more
    t.w.finalize();
    // the others hold it no more by the time it comes back
    for name in ABC {
        t.w.now += if name == "a" { RETENTION } else { 0 };
        t.live(62);
    }
    for name in ABC {
        assert_eq!((t.life(name, &id), t.tomb(name, &id)), (None, None), "{name}");
    }
    t.meet();
    t.live(200);
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    // what the others still list and hand to nobody is asked for a few times
    for _ in 0..4 {
        t.meet();
        t.gate();
    }
    assert!(t.open("c").level && t.open("c").shelf.meta.synced);
    assert!(!t.list("c").has(&id));
    [CustomerState::Blocked, CustomerState::Active].into_iter().for_each(|state| t.change(1, state));
    t.w.commit(op);
    t.live(3);
    let other = said(&b, &id, now - 50, begun(1));
    for (from, to) in [("b", "a"), ("a", "b"), ("a", "c")] {
        t.send(from, to, &[draft.clone(), other.clone()]);
    }
    t.live(200);
    t.gate();
    assert!(t.vouches("c", "c", &id).is_empty(), "it may have named one before");
    for name in ["a", "b"] {
        assert!(t.vouches(name, name, &id).is_empty(), "{name}: what it named is not here");
    }
}

/// An older copy of the folder, one seat that has the same as it and one that
/// has more. The next machine's beginning comes before what that one has.
#[test]
fn one_seat_that_knows_no_more_proves_nothing() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let dir = t.w.seats[1].dir.join(Book::Bots.as_str());
    let copy = tempfile::tempdir().expect("a place");
    t.crash("b", true);
    copy_all(&dir, copy.path());
    t.up("ab");
    t.live(100);
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "b", &id);
    assert_eq!(named.len(), 1);
    t.crash("b", true);
    std::fs::remove_dir_all(&dir).expect("gone");
    copy_all(copy.path(), &dir);
    t.up("abc");
    // the lists come through, and nothing of what a has
    let no_record = |from: &str, _: &str, f: &[u8]| from != "a" || !matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)));
    let mut met = false;
    for _ in 0..40 {
        t.beat_with(no_record);
        t.meet();
        if t.open("b").level && !met {
            met = true;
            let other = said(&b, &id, now - 50, begun(1));
            t.send("c", "b", std::slice::from_ref(&other));
            t.send("b", "c", &[other]);
        }
        assert!(t.vouches("b", "b", &id).is_empty(), "met: {met}");
    }
    assert!(met, "c has what b has");
    t.live(200);
    assert_eq!(t.vouches("b", "b", &id), named);
}

/// Until it compared in this run a seat signs nothing about a reply: a mark
/// that says less would pass by the one the others have.
#[test]
fn a_seat_signs_nothing_before_it_compared() {
    let (mut t, _) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.crash("c", true);
    t.up("c");
    t.live(1);
    let was = t.mark_of("c", "c", &id);
    let i = t.w.at("c");
    for ahead in [6 * 86_400, 0] {
        t.w.seats[i].ahead = ahead;
        t.live(70);
        assert_eq!(t.mark_of("c", "c", &id), was, "{ahead}");
    }
    t.up("abc");
    t.while_away(1_000);
    assert_eq!(t.mark_of("a", "c", &id), t.mark_of("c", "c", &id));
}

/// The list and the mark are two writes. A seat that stopped between them says
/// what its list names before it compared, and of an end only after that.
#[test]
fn a_mark_before_the_comparison_tells_no_end() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let first = said(&b, &id, now, begun(2));
    t.put("c", vec![first.clone(), said(&b, &id, now + 1, Step::Cancelled)]).expect("kept");
    assert!(t.vouches("c", "c", &id).is_empty(), "no mark yet");
    t.crash("c", true);
    t.up("c");
    t.live(70);
    let of = |t: &mut Town| if let BotRecord::Mark(m) = t.mark_of("c", "c", &id) { (m.released, m.closed.is_some()) } else { panic!("a mark") };
    assert!(!t.open("c").met && t.life("c", &id).expect("here").closed.is_some());
    assert_eq!(of(&mut t), (vec![name_of(&first)], false));
    t.up("abc");
    t.while_away(1_000);
    assert_eq!(of(&mut t), (vec![name_of(&first)], true));
}

/// An older copy of the folder has a mark with a higher number, or let the
/// reply go. The mark the seat signed before comes back: it names nothing else.
#[test]
fn an_own_mark_counts_whatever_its_number() {
    for deleted in [false, true] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        let now = t.w.now;
        let dir = t.w.seats[2].dir.join(Book::Bots.as_str());
        let copy = tempfile::tempdir().expect("a place");
        t.crash("c", true);
        copy_all(&dir, copy.path());
        t.up("ac");
        t.live(100);
        assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
        t.live(3);
        let (own, draft, named) = (t.mark_of("a", "c", &id), t.draft_of("a", &id), t.vouches("a", "c", &id));
        assert_eq!(named.len(), 1);
        t.crash("c", true);
        std::fs::remove_dir_all(&dir).expect("gone");
        copy_all(copy.path(), &dir);
        t.up("c");
        t.live(1);
        let other = said(&b, &id, now - 50, begun(1));
        if deleted {
            let end = End::Reply { kind: ClosedKind::Dropped, begun: false };
            let tomb = Tomb { id: id.clone(), owner: "b".into(), group: person(1), retry: String::new(), kind: end, closed_at: now, deleted_at: now };
            t.open("c").shelf.bury(&hash_of(&id), tomb);
            t.send("a", "c", &[own]);
            t.send("b", "c", &[other.clone(), draft]);
        } else {
            let BotRecord::Mark(mut empty) = own.clone() else { panic!("a mark") };
            (empty.n, empty.released) = (9, vec![]);
            empty.sig = t.w.sign("c", &empty.signed_bytes(&t.w.rid()));
            t.open("c").shelf.put(BotRecord::Mark(empty), false).expect("room");
            t.send("a", "c", &[own]);
        }
        t.send("b", "c", std::slice::from_ref(&other));
        t.send("c", "b", std::slice::from_ref(&other));
        t.up("bc");
        t.while_away(1_000);
        assert!(t.open("c").met && t.records("c", &id).contains(&other), "deleted: {deleted}");
        assert_eq!(t.vouches("b", "b", &id), [name_of(&other)]);
        assert!(t.vouches("c", "c", &id).is_empty(), "deleted: {deleted}");
        t.up("abc");
        t.while_away(5_000);
        for name in ABC {
            assert_eq!(t.vouches(name, "c", &id), named, "{name}, deleted: {deleted}");
        }
    }
}

/// Four of five: one seat listed an earlier state of a reply and went for good,
/// another was never heard. The rebuilt store asks in vain, never catches up,
/// and names all the same.
#[test]
fn what_is_asked_for_in_vain_holds_no_name_up() {
    let (mut t, mut b) = Town::served_by(&["a", "b", "c", "d", "e"], 4);
    t.lead = 1;
    let is_record = |f: &[u8]| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)));
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    let unheard = |from: &str, to: &str| to != "c" || !["a", "e"].contains(&from);
    for _ in 0..200 {
        t.beat_with(|from, to, _| unheard(from, to));
        t.talk();
    }
    assert!(t.open("c").met && !t.open("c").shelf.meta.synced);
    let until = t.w.now + 5 * DAY;
    let put = t.w.st("b").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).expect("put up");
    let Told::Proposed { id: card, .. } = put else { panic!("a card") };
    for n in 0..=GATE / 29 + 5 {
        t.w.now += if n < 5 { 0 } else { 28 };
        t.beat_with(|from, to, f| unheard(from, to) && (to != "c" || !is_record(f)));
        t.talk();
        if n == 4 {
            for name in ["a", "d", "e"] {
                t.w.st(name).cmd_approve(card, None).expect("signs");
            }
            t.talk();
        }
    }
    let id = molt_core::consulate::bots::replies(&t.w.st("c").chain.consulate.group).pop().expect("a reply").1.version;
    t.up("abcd");
    let at = t.w.now;
    assert_eq!(b.report_of(t.st("b"), &id, at, begun(2)), Ok(ReportResult::Stored));
    b.own.insert(id.clone(), at);
    // a lists what it had before that
    for n in 0.. {
        assert!(n < 100, "a lists it");
        t.w.now += 28;
        t.beat_with(|_, to, f| to != "a" && (to != "c" || !is_record(f)));
        t.talk();
        if t.open("c").sync.lists(&hash_of(&id)) && t.open("c").sync.is_fetching("a", &hash_of(&id)) {
            break;
        }
    }
    let here: Vec<BotRecord> = t.records("c", &id);
    assert!(t.open("c").sync.is_fetching("a", &hash_of(&id)) && here.is_empty(), "{here:?}");
    t.up("bcd");
    t.while_away(5_000);
    assert!(t.open("c").met && !t.open("c").shelf.meta.synced);
    assert_eq!(t.vouches("c", "c", &id).len(), 1);
    b.deliver(&mut t, "b", &id, 2).expect("three are enough");
    assert_eq!(b.sent.len(), 2);
}

/// A seat that has more than an older copy is asked in vain and goes for good.
/// What nobody named yet the two others name.
#[test]
fn a_seat_gone_for_good_keeps_nobody_from_naming() {
    let (mut t, mut b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let dir = t.w.seats[1].dir.join(Book::Bots.as_str());
    let copy = tempfile::tempdir().expect("a place");
    t.crash("b", true);
    copy_all(&dir, copy.path());
    let at = t.w.now;
    t.up("c");
    assert_eq!(b.report_of(t.st("c"), &id, at, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    // c alone is heard first
    t.up("bc");
    let no_record = |from: &str, _: &str, f: &[u8]| from != "c" || !matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)));
    for _ in 0..600 {
        t.w.now += 28;
        t.beat_with(no_record);
        t.meet();
    }
    t.up("ab");
    t.live(100);
    assert!(t.records("b", &id).iter().all(|r| !matches!(r, BotRecord::Report(_))));
    assert_eq!(b.report_of(t.st("a"), &id, at, begun(2)), Ok(ReportResult::Stored));
    b.own.insert(id.clone(), at);
    b.deliver(&mut t, "a", &id, 2).expect("two are enough");
    assert_eq!(b.sent.len(), 2);
}

/// A draft that carries the list a seat has now was written after that began:
/// the seat names it. Of any other it may have forgotten what it named.
#[test]
fn a_new_list_names_what_was_written_with_it() {
    let (mut t, mut b) = Town::served();
    let old = t.decided(1, "before", &[]);
    t.gate();
    let was = t.list("c").id().to_string();
    t.forgets("c");
    let is = t.list("c").id().to_string();
    assert!(was != is && is.len() == 32);
    assert_eq!((t.st("a").bots_why_here(&old), t.st("c").bots_why_here(&old)), (None, Some(WhyHere::MemoryLost)));
    b.deliver(&mut t, "a", &old, 1).expect("the two others do");
    assert!(t.vouches("c", "c", &old).is_empty());
    let next = t.decided(1, "after", &[]);
    t.crash("c", true);
    t.live(100);
    t.gate();
    assert_eq!(t.list("c").id(), is, "it was written down");
    assert_eq!(t.st("c").bots_why_here(&next), None);
    b.deliver(&mut t, "a", &next, 1).expect("delivered");
    t.live(3);
    assert_eq!(t.vouches("c", "c", &next).len(), 2);
}

/// Whoever wrote a draft did not know yet that a seat lost its list, or knew
/// none of it at all.
#[test]
fn a_draft_with_an_older_list_or_none_is_not_named() {
    for known in [true, false] {
        let (mut t, b) = Town::served();
        let mut late = t.draft("b", 1, "late");
        if !known {
            late.lists.remove("c").expect("known");
        }
        late.version = late.derived_version(&t.w.rid());
        late.sig = t.w.sign("b", &late.signed_bytes(&t.w.rid()));
        if known {
            t.forgets("c");
        }
        t.put("b", vec![BotRecord::Reply(late.clone())]).expect("kept");
        t.live(3);
        let until = t.w.now + 5 * DAY;
        t.w.commit(val(ConsulateOp::Reply(t.reply(&late, &[], until))));
        t.gate();
        assert_eq!(b.report(t.st("a"), &late.version, begun(1)), Ok(ReportResult::Stored));
        t.live(70);
        assert_eq!(t.vouches("a", "b", &late.version).len(), 1, "known: {known}");
        assert!(t.vouches("c", "c", &late.version).is_empty(), "known: {known}");
        assert_eq!(t.st("c").bots_why_here(&late.version), Some(WhyHere::MemoryLost), "known: {known}");
    }
}

fn reply_card(t: &mut Town) -> ProposalId {
    let until = t.w.now + 5 * DAY;
    let put = t.w.st("b").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).expect("put up");
    t.live(5);
    let Told::Proposed { id, .. } = put else { panic!("a card") };
    id
}

#[test]
fn reply_approval_waits_for_store_comparison() {
    let (mut t, _) = Town::served();
    let card = reply_card(&mut t);
    let o = t.open("a");
    o.shelf.meta.synced = false;
    o.met = false;
    let err = t.w.st("a").cmd_approve(card, None).expect_err("not compared");
    assert_eq!(err.to_string(), "vote not signed: consulate: comparing the store");
    t.open("a").met = true;
    t.w.st("a").cmd_approve(card, None).expect("compared");
}

#[test]
fn reply_approval_waits_for_other_members_lists() {
    use molt_core::ext_store::bots::memory_root;
    let (mut t, _) = Town::served();
    let card = reply_card(&mut t);
    let list = t.records("b", &memory_root("b"));
    for seat in ["b", "c"] {
        t.open("a").shelf.discard(&hash_of(&memory_root(seat)));
    }
    let err = t.w.st("a").cmd_approve(card, None).expect_err("only one list");
    assert_eq!(err.to_string(), "vote not signed: consulate: waiting for other members' lists");
    t.send("b", "a", &list);
    t.w.st("a").cmd_approve(card, None).expect("same draft, enough lists");
}

#[test]
fn reply_approval_can_wait_for_a_newer_list_from_another_seat() {
    use molt_core::ext_store::bots::memory_root;
    let (mut t, _) = Town::served();
    let root = memory_root("b");
    let old = t.records("a", &root);
    t.forgets("b");
    let new = t.records("b", &root);
    assert_ne!(old, new);
    t.open("b").shelf.discard(&hash_of(&memory_root("c")));
    let card = reply_card(&mut t);
    // At a the draft came before b's new list.
    t.open("a").shelf.discard(&hash_of(&root));
    t.send("b", "a", &old);
    assert_ne!(t.lists("a")["b"], t.lists("b")["b"]);
    let err = t.w.st("a").cmd_approve(card, None).expect_err("the other list is late");
    assert_eq!(err.to_string(), "vote not signed: consulate: waiting for other members' lists");
    t.send("b", "a", &new);
    t.w.st("a").cmd_approve(card, None).expect("same draft with the matching list");
}

#[test]
fn reply_approval_needs_a_new_draft_without_our_list() {
    let (mut t, _) = Town::served();
    t.open("b").shelf.discard(&hash_of(&molt_core::ext_store::bots::memory_root("a")));
    let card = reply_card(&mut t);
    let err = t.w.st("a").cmd_approve(card, None).expect_err("our list was omitted");
    assert_eq!(err.to_string(), "vote not signed: consulate: draft out of date - create a new draft");
    t.w.st("c").cmd_approve(card, None).expect("the other seat can still sign");
}

/// A seat signs only what names its own present list, and those of a majority
/// as it knows them: nothing else is let go out later.
#[test]
fn a_draft_that_names_too_few_lists_is_not_signed() {
    let (mut t, _) = Town::served();
    let until = t.w.now + 5 * DAY;
    for (n, (wrong, signs)) in [("", "abc"), ("c", "ab"), ("bc", ""), ("abc", "")].into_iter().enumerate() {
        for gone in [false, true] {
            let mut d = t.draft("b", 1, &format!("{n} {gone}"));
            for seat in wrong.chars().map(String::from) {
                let was = if gone { d.lists.remove(&seat) } else { d.lists.insert(seat, "ab".repeat(16)) };
                assert!(was.is_some());
            }
            d.version = d.derived_version(&t.w.rid());
            d.sig = t.w.sign("b", &d.signed_bytes(&t.w.rid()));
            t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
            t.live(3);
            let vote = val(ConsulateOp::Reply(t.reply(&d, &[], until)));
            for name in ABC {
                let want = if signs.contains(name) {
                    None
                } else if gone || wrong.contains(name) {
                    Some(Why::DraftOutdated)
                } else {
                    Some(Why::ListsMissing)
                };
                assert_eq!(t.w.st(name).ext_sign_blocker(&vote), want, "{name}, wrong: {wrong}, gone: {gone}");
            }
        }
    }
}

/// What a seat said of a list it lost comes back late, as high as its present
/// word or higher: soon everybody has the present one.
#[test]
fn the_present_list_comes_out_above_the_old_ones() {
    let (mut t, _) = Town::served();
    for n in [1, 2, 7] {
        for list in ["00", "ff"] {
            let mut old = Memory { by: "c".into(), list: list.repeat(16), n, sig: String::new() };
            old.sig = t.w.sign("c", &old.signed_bytes(&t.w.rid()));
            t.send("c", "a", &[BotRecord::Memory(old)]);
            t.while_away(1_000);
            let is = t.list("c").id().to_string();
            for name in ABC {
                let lists = t.lists(name);
                assert_eq!((lists.len(), lists.get("c")), (3, Some(&is)), "{name}, {n} {list}");
            }
        }
    }
    // and a seat that lost its store hears of all of them again
    t.forgets("a");
    assert_eq!(t.lists("a"), t.lists("b"));
    assert!(t.lists("a").len() == 3);
}

/// Two losses in a row, the second with nobody up, and the words of both lists
/// come back late: one list counts everywhere, and its number rests.
#[test]
fn after_two_losses_one_list_counts() {
    let (mut t, _) = Town::served();
    let root = molt_core::ext_store::bots::memory_root("c");
    let first = t.records("a", &root);
    t.forgets("c");
    let second = t.records("a", &root);
    assert!(first.len() == 1 && second.len() == 1 && first != second);
    t.up("c");
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    t.live(5);
    t.up("abc");
    for late in [&first, &second, &first] {
        [("c", "a"), ("c", "b"), ("a", "c")].into_iter().for_each(|(from, to)| t.send(from, to, late));
        t.while_away(1_000);
    }
    let is = t.records("c", &root);
    assert!(is != first && is != second && t.lists("c")["c"] == t.list("c").id());
    t.while_away(2_000);
    for name in ABC {
        assert_eq!(t.records(name, &root), is, "{name}");
    }
}

/// Which list a seat has costs nobody: not as it comes, nor as another takes
/// its place, nor after a start.
#[test]
fn what_a_seat_says_of_its_list_is_free() {
    let (mut t, _) = Town::served();
    let root = molt_core::ext_store::bots::memory_root("c");
    let is = t.records("a", &root);
    let load = |t: &mut Town| {
        let s = &t.open("a").shelf;
        assert_eq!(s.meters(), s.recount());
        (s.total(), ABC.map(|n| s.load_of(n)))
    };
    let before = load(&mut t);
    t.open("a").shelf.discard(&hash_of(&root));
    assert_eq!(load(&mut t), before, "without it");
    t.send("c", "a", &is);
    assert_eq!(load(&mut t), before, "with it");
    let BotRecord::Memory(mut next) = is[0].clone() else { panic!("a list") };
    next.n += 1;
    next.sig = t.w.sign("c", &next.signed_bytes(&t.w.rid()));
    t.send("c", "a", &[BotRecord::Memory(next.clone())]);
    assert_eq!(t.records("a", &root), [BotRecord::Memory(next.clone())]);
    assert_eq!(load(&mut t), before, "another");
    t.crash("a", true);
    t.live(1);
    assert_eq!(t.records("a", &root), [BotRecord::Memory(next)]);
    assert_eq!(load(&mut t), before, "after a start");
}

/// Which list a seat has finds a place in a full store.
#[test]
fn a_full_store_still_hears_of_a_list() {
    let (mut t, _) = Town::served();
    let note = |t: &Town, n: u64, by: &str| {
        let mut n = Note { customer: person(n), text: x("a note"), by: by.into(), at: t.w.now, sig: String::new() };
        n.sig = t.w.sign("b", &n.signed_bytes(&t.w.rid()));
        BotRecord::Note(n)
    };
    let mut small = crate::ext_store::shelf::INDEX_MAX;
    for n in 0..4_000 {
        let rec = note(&t, 100 + n, &format!("s{n}"));
        if t.open("a").shelf.open_paid(rec, &format!("s{n}"), "", small, false).is_err() {
            small /= 2;
        }
    }
    let rec = note(&t, 5_000, "b");
    assert_eq!(t.open("a").shelf.open_paid(rec, "z", "", 0, false), Err("index"));
    let mut new = Memory { by: "c".into(), list: "ab".repeat(16), n: 9, sig: String::new() };
    new.sig = t.w.sign("c", &new.signed_bytes(&t.w.rid()));
    t.send("c", "a", &[BotRecord::Memory(new)]);
    assert_eq!(t.lists("a")["c"], "ab".repeat(16));
}

/// A reply no majority could let go is not put up.
#[test]
fn a_reply_needs_the_lists_of_a_majority() {
    let (mut t, _) = Town::served();
    let until = t.w.now + 5 * DAY;
    for name in ["b", "c"] {
        assert_eq!(t.lists("a").len(), if name == "b" { 3 } else { 2 });
        t.open("a").shelf.discard(&hash_of(&molt_core::ext_store::bots::memory_root(name)));
    }
    let no = t.st("a").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).expect_err("too few");
    assert_eq!(no.to_string(), "consulate: waiting for the other members' data");
    t.w.now += 900;
    t.meet();
    t.live(200);
    assert!(t.st("a").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).is_ok());
}

/// One seat is away for good and another loses its store, which never catches
/// up then. The two write, vote, let a customer in and deliver all the same.
#[test]
fn two_seats_are_enough_after_a_loss() {
    let (mut t, mut b) = Town::served();
    t.up("bc");
    t.lead = 1;
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    t.live(200);
    assert!(!t.open("c").shelf.meta.synced && t.open("c").met);
    let e = t.event(1, 7, "a question");
    t.take_in("b", &e);
    t.live(3);
    assert_eq!(t.w.st("c").bots_events_open().len(), 1, "it knows what waits");
    for (n, (by, other)) in [("b", "c"), ("c", "b")].into_iter().enumerate() {
        let until = t.w.now + 5 * DAY;
        let events = if n == 0 { vec![(e.event.said.id(), None)] } else { vec![] };
        let put = t.w.st(by).bots_answer(&person(1), &events, (Some("hello".into()), vec![]), until).expect("put up");
        let Told::Proposed { id: card, .. } = put else { panic!("a card") };
        t.live(5);
        t.w.st(other).cmd_approve(card, None).expect("signs");
        t.live(5);
        let id = molt_core::consulate::bots::replies(&t.w.st("b").chain.consulate.group).pop().expect("a reply").1.version;
        t.gate();
        assert_eq!(b_view(&b, &mut t, "b", &id).stop, None, "by {by}");
        b.deliver(&mut t, "b", &id, 2).expect("delivered");
        t.live(3);
        assert_eq!(b.sent.len(), 2 * (n + 1));
        assert!(b_view(&b, &mut t, "b", &id).state.is_ended());
        let BotRecord::Mark(mark) = t.mark_of("b", "c", &id) else { panic!("a mark") };
        assert_eq!((mark.released.len(), mark.closed), (3, None), "of an end it cannot tell yet");
    }
    let until = t.w.now + 5 * DAY;
    t.invite_by(2, until, false);
    b.redeem(t.st("b"), Bridge::redemption("aa", 2, 2, 2)).expect("it asks");
    t.live(200);
    assert!(molt_core::consulate::bots::customer_of(&t.w.st("b").chain.consulate.group, &person(2)).is_some());
}

/// The same seat compares before it names: its folder may be an older copy.
#[test]
fn a_store_that_met_nobody_names_nothing() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.crash("c", true);
    t.up("c");
    t.live(1);
    let (at, met) = (t.w.now, t.open("c").met);
    t.send("b", "c", &[said(&b, &id, at, begun(1))]);
    t.live(70);
    assert!(!met && t.vouches("c", "c", &id).is_empty());
    t.up("abc");
    t.while_away(1_000);
    assert_eq!(t.vouches("c", "c", &id).len(), 1);
}

/// A seat's own mark came back without the reports it names. The reply ends:
/// the seat signs nothing new about it before it has them.
#[test]
fn a_mark_is_not_signed_anew_without_its_reports() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let (own, draft) = (t.mark_of("a", "c", &id), t.draft_of("a", &id));
    // c has its mark and the draft, and hears nobody
    t.up("c");
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    t.live(1);
    (t.open("c").shelf.meta.synced, t.open("c").met) = (true, true);
    let secret = t.secret("c", SECRET);
    t.put("c", vec![secret]).expect("kept");
    t.send("a", "c", &[draft, own.clone()]);
    t.live(3);
    let cancelled = said(&b, &id, now + 1, Step::Cancelled);
    t.send("a", "c", &[cancelled]);
    t.live(130);
    assert!(t.life("c", &id).expect("here").closed.is_some());
    assert_eq!(t.mark_of("c", "c", &id), own, "as it was");
    t.send("a", "c", &[said(&b, &id, now, begun(2))]);
    t.live(130);
    let BotRecord::Mark(mark) = t.mark_of("c", "c", &id) else { panic!("a mark") };
    assert!(mark.closed.is_some(), "now it can tell");
}

/// The clock of a seat is set years ahead and back: what is judged each minute
/// still is.
#[test]
fn a_clock_set_back_holds_no_sweep_up() {
    let (mut t, _) = Town::served();
    let i = t.w.at("c");
    t.w.seats[i].ahead = 3 * 365 * 86_400;
    t.live(70);
    t.w.seats[i].ahead = 0;
    t.live(1);
    let before = t.open("c").swept_at;
    t.live(70);
    assert!(t.open("c").swept_at > before);
}

/// An entry goes by a clock that is far ahead; the clock is right again and
/// the reply comes back. It is not named anew.
#[test]
fn an_entry_that_went_too_early_opens_no_second_choice() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    t.up("ac");
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    assert_eq!(t.vouches("a", "c", &id).len(), 1);
    let draft = t.draft_of("a", &id);
    let BotRecord::Reply(ReplyText { at, .. }) = draft else { panic!("a draft") };
    t.up("c");
    let i = t.w.at("c");
    t.open("c").shelf.discard(&hash_of(&id));
    t.w.seats[i].ahead = 90 * 86_400;
    t.live(200);
    assert!(!t.list("c").has(&id) && t.list("c").floor() == at);
    t.w.seats[i].ahead = 0;
    t.up("bc");
    let other = said(&b, &id, now - 50, begun(1));
    t.send("b", "c", &[draft, other.clone()]);
    t.send("c", "b", std::slice::from_ref(&other));
    t.live(200);
    assert!(t.open("c").met && t.records("c", &id).contains(&other));
    assert_eq!(t.vouches("b", "b", &id), [name_of(&other)]);
    assert!(t.vouches("c", "c", &id).is_empty());
}

/// One seat is away for good: what was delivered leaves the lists all the
/// same, and nothing that comes back of it is named a second time.
#[test]
fn a_seat_away_does_not_fill_the_lists() {
    let (mut t, mut b) = Town::served();
    t.up("bc");
    t.lead = 1;
    let until = t.w.now + 5 * DAY;
    let put = t.w.st("b").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).expect("put up");
    t.live(5);
    let Told::Proposed { id: card, .. } = put else { panic!("a card") };
    t.w.st("c").cmd_approve(card, None).expect("signs");
    t.live(5);
    let id = molt_core::consulate::bots::replies(&t.w.st("b").chain.consulate.group).pop().expect("a reply").1.version;
    t.gate();
    let draft = t.draft_of("b", &id);
    let BotRecord::Reply(ReplyText { at, .. }) = draft else { panic!("a draft") };
    b.deliver(&mut t, "b", &id, 2).expect("two are enough");
    t.live(62);
    assert!(t.list("c").has(&id));
    let own = t.mark_of("b", "c", &id);
    t.w.now += RETENTION;
    t.live(200);
    assert_eq!(t.life("c", &id), None, "deleted");
    assert!(t.list("c").has(&id), "it could still begin");
    assert_eq!(t.list("c").names(&id).count(), 0, "a bare name");
    // its own word on it, however often it comes, writes nothing
    t.crash("c", true);
    t.live(100);
    let now = t.w.now;
    assert_eq!(t.w.st("c").with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
    t.send("b", "c", &[own]);
    assert!(!t.open("c").shelf.dirty() && t.list("c").names(&id).count() == 0);
    t.w.now = at + 30 * DAY + RETENTION;
    t.live(200);
    for name in ["b", "c"] {
        assert!(!t.list(name).has(&id), "{name}");
        assert_eq!(t.list(name).floor(), at, "{name}");
    }
    let now = t.w.now;
    t.send("b", "c", &[draft, said(&b, &id, now - 50, begun(2))]);
    t.live(100);
    assert!(t.vouches("c", "c", &id).is_empty());
}

/// A full list takes in no other reply; those in it go on.
#[test]
fn a_full_list_drops_nothing() {
    let (mut t, b) = Town::served();
    let one = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &one, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    t.list("c").fill();
    assert_eq!(b.report(t.st("a"), &one, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(b.report(t.st("a"), &one, accepted(1)), Ok(ReportResult::Stored));
    assert_eq!(b.report(t.st("a"), &one, Step::Done), Ok(ReportResult::Stored));
    t.live(3);
    assert_eq!(t.vouches("c", "c", &one).len(), 3);
    let two = t.decided(1, "more", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &two, begun(1)), Ok(ReportResult::Stored));
    t.live(100);
    assert_eq!(t.vouches("a", "a", &two).len(), 1);
    assert!(t.vouches("c", "c", &two).is_empty());
    assert!(t.list("c").has(&one) && !t.list("c").has(&two));
    assert_eq!((t.st("c").bots_why_here(&one), t.st("c").bots_why_here(&two)), (None, Some(WhyHere::Full)));
}

/// The member of a seat that names nothing reads why; another's does not.
#[test]
fn a_member_reads_why_their_own_seat_is_missing() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.list("c").fill();
    t.up("ac");
    assert_eq!(b.report(t.st("a"), &id, begun(1)), Ok(ReportResult::Stored));
    t.live(5);
    for (name, why) in [("a", None), ("c", Some(WhyHere::Full))] {
        t.w.arm(name, &["external"]);
        let all = t.st(name).read_actions();
        let waits = all.iter().find_map(|w| if let WakeAction::WaitingForSeats { have, why_here, .. } = w { Some((*have, *why_here)) } else { None });
        assert_eq!(waits, Some((1, why)), "{name}");
    }
}

/// What a seat chose stays before its mark is made, too.
#[test]
fn a_chosen_report_makes_no_way_before_its_mark() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let first = said(&b, &id, now, begun(2));
    t.put("a", vec![first.clone()]).expect("kept");
    assert!(t.vouches("a", "a", &id).is_empty(), "no mark yet");
    let many: Vec<BotRecord> = (1..13).map(|i| said(&b, &id, now - i, begun(1))).collect();
    t.send("b", "a", &many);
    t.live(200);
    assert!(t.records("a", &id).contains(&first));
    assert_eq!(t.vouches("a", "a", &id), [name_of(&first)]);
}

/// A seat that finds its own mark and no entry for it takes it into its list,
/// a full one too, and signs none that says less.
#[test]
fn an_own_mark_is_heard_by_a_full_list() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("c", "c", &id);
    assert_eq!(named.len(), 1);
    t.list("c").drop_one(&id);
    t.list("c").fill();
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    t.live(62);
    assert!(t.list("c").has(&id));
    for name in ABC {
        assert!(t.vouches(name, "c", &id).starts_with(&named), "{name}");
    }
}

/// Of two beginnings of one machine at one time the parts tell them apart.
#[test]
fn a_beginning_with_other_parts_is_another() {
    let (mut t, one) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let at = t.w.now;
    assert_eq!(one.report_of(t.st("a"), &id, at, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    for _ in 0..2 {
        let told = one.report_told(t.st("b"), &id, at, begun(1)).expect("told");
        assert_eq!(told, ReportTold { result: ReportResult::Contradicts, stop: Some(Stop::Contradicts) });
    }
    let told = one.report_told(t.st("b"), &id, at, begun(2)).expect("told");
    assert_eq!(told, ReportTold { result: ReportResult::Duplicate, stop: None });
}

/// A door that has the marks of a majority and not the report they name waits
/// for it: it hands out nothing, and calls nothing a contradiction.
#[test]
fn a_named_report_that_is_not_here_is_waited_for() {
    for other in [false, true] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        let now = t.w.now;
        t.up("ab");
        let waits = Some(Stop::Seats { have: 1, need: 2 });
        if other {
            t.up("abc");
            t.up("c");
            t.send("a", "c", &[said(&b, &id, now - 50, begun(1))]);
            t.live(1);
            t.up("ab");
        }
        let mut held = Vec::new();
        for step in [begun(2), accepted(0)] {
            assert_eq!(b.report_of(t.st("a"), &id, now, step.clone()), Ok(ReportResult::Stored));
            t.live(3);
            let marks = ["a", "b"].map(|n| t.mark_of("a", n, &id));
            t.up("c");
            t.send("a", "c", &marks);
            t.live(1);
            let v = b_view(&b, &mut t, "c", &id);
            assert_eq!((v.stop, v.text), (waits, None), "{step:?}, other: {other}");
            assert_ne!(v.state, DeliveryState::Waiting, "it was begun");
            held.push(said(&b, &id, now, step));
            t.send("a", "c", &held);
            t.live(1);
            let v = b_view(&b, &mut t, "c", &id);
            assert_eq!(v.stop, None, "other: {other}");
            t.up("ab");
        }
        t.up("abc");
        t.live(100);
        let v = b_view(&b, &mut t, "c", &id);
        assert_eq!((v.next, v.stop), (Some(1), None), "other: {other}");
    }
}

/// The group keeps 256 replies. One it forgot is decided by its block, for the
/// seat that saw it in the group and for the one that comes later.
#[test]
fn a_reply_the_group_forgot_is_the_same_at_every_door() {
    let (mut t, b) = Town::served();
    t.admit(2);
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let gen = t.set(2).gen;
    for n in 0..u64::try_from(molt_core::consulate::bots::REPLIES_KEPT).expect("small") {
        let r = Reply { customer: person(2), gen, version: format!("{n:064x}"), closes: vec![], until: 1, after: vec![] };
        t.w.commit(val(ConsulateOp::Reply(r)));
    }
    assert!(t.w.st("a").chain.consulate.group.iter().all(|(_, e)| e["version"] != id.as_str()), "forgotten");
    t.forgets("c");
    t.gate();
    for name in ABC {
        let v = b_view(&b, &mut t, name, &id);
        assert!(v.until.is_some(), "{name}: its block is here");
        assert_eq!((v.next, v.stop), (Some(0), None), "{name}");
    }
}
