//! What gives a part leave: which result comes before it, who told that, and
//! what each seat named, for good.

use molt_core::ChainBlock;
use molt_net::ext_frames::ExtFrame;

use super::*;
use crate::ext_store::bots::Choices;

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

    fn mark_of(&mut self, at: &str, by: &str, id: &str) -> BotRecord {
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
    let mut two = t.takes_over(&one);
    assert_eq!(two.deliver(&mut t, "a", &id, 3), Err(No::Stopped { stop: Stop::Uncertain }));
    two.report(t.st("a"), &id, accepted(0)).expect("the operator found it");
    two.mood = Mood::Silent;
    two.deliver(&mut t, "a", &id, 3).expect("the second part");
    assert_eq!(two.sent, [(id.clone(), 1)]);
    let mut three = t.takes_over(&two);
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
    assert_eq!(two.report(t.st("b"), &next, begun(1)), Err(No::Machine));
    three.report(t.st("a"), &id, no(2)).expect("not there");
    three.deliver(&mut t, "a", &id, 3).expect("at its end");
    three.deliver(&mut t, "a", &next, 1).expect("the next one");
    assert_eq!(three.sent, [(next, 0)]);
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
        t.live(200);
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

/// The others list a reply of which nothing arrives, until it is given up:
/// what this seat named of it may be among that.
#[test]
fn what_never_came_is_no_proof_of_having_named_nothing() {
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
    for _ in 0..600 {
        t.w.now += 28;
        t.beat_with(no_record);
        t.meet();
    }
    assert!(t.open("c").level, "it was asked for in vain");
    t.send("b", "c", &[said(&b, &id, now - 50, begun(1))]);
    (0..5).for_each(|_| t.beat_with(no_record));
    assert!(t.vouches("c", "c", &id).is_empty());
    for _ in 0..200 {
        t.w.now += 28;
        t.live(1);
    }
    assert_eq!(t.vouches("c", "c", &id), named);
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
    let two = t.takes_over(&one);
    let e = two.event(1, 1, 1, "one");
    two.events(t.st("a"), vec![e.clone()]).expect("told");
    let c = Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms: t.w.now * 1_000, reachable: true, name: x("one"), username: None };
    two.contact(t.st("a"), c).expect("told");
    t.live(5);
    let id = t.decided(1, "hello", &[&e.id()]);
    t.gate();
    let first = said(&one, &id, t.w.now, begun(2));
    ABC.into_iter().for_each(|n| t.send(if n == "a" { "b" } else { "a" }, n, std::slice::from_ref(&first)));
    t.live(3);
    let look = |t: &mut Town| {
        let row = t.st("a").bridge_customers(&one.key, BOT, "").expect("told").remove(0);
        (one.actions(t.st("a"))[0].answers.clone(), view(&one, t, &id).answers, row.context_id)
    };
    assert_eq!(look(&mut t), (vec!["m:1".to_string()], vec!["m:1".to_string()], Some(chat(1))));
    t.displace(&without);
    t.w.finalize();
    assert_eq!(look(&mut t), (vec![], vec![], None));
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
    assert!(t.list("c").has(&id), "the group still knows it");
    for s in &mut t.w.seats {
        s.st.chain.consulate.group.retain(|(_, e)| e["op"] != "reply");
    }
    t.live(200);
    assert!(t.list("c").has(&id), "its block is here");
    // the tombstone's time goes by too
    t.w.now += crate::ext_store::shelf::TOMB_SECS;
    t.live(200);
    assert_eq!(t.tomb("c", &id), None);
    let now = t.w.now;
    t.send("a", "c", &[draft, said(&b, &id, now - 50, begun(2))]);
    t.live(200);
    assert!(t.vouches("c", "c", &id).is_empty());
}

/// A branch may decide the same reply at another height: who chose keeps the
/// choice, and who may have forgotten one still names nothing.
#[test]
fn a_reply_decided_at_another_height_is_the_same() {
    let (mut t, b) = Town::served();
    let without = t.chain_of("a");
    let id = t.decided(1, "hello", &[]);
    let op = t.w.st("a").chain.consulate.group.iter().find(|(_, e)| e["op"] == "reply").expect("decided").1.clone();
    t.gate();
    t.up("ab");
    let now = t.w.now;
    assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "a", &id);
    assert_eq!(named.len(), 1);
    t.up("abc");
    // of this one no mark is left anywhere
    let st = t.w.st("c");
    let head = st.chain.head.as_ref().expect("a head").height;
    st.ext_bots.open.as_mut().expect("open").shelf.meta.settle_above = head;
    st.ext_bots.open.as_mut().expect("open").shelf.meta.choices = None;
    t.live(61);
    assert!(t.list("c").has(&id));
    t.displace(&without);
    t.w.commit(op);
    t.live(3);
    assert!(t.w.st("c").chain.head.as_ref().expect("a head").height > head);
    let other = said(&b, &id, now - 50, begun(1));
    for (from, to) in [("b", "a"), ("a", "b"), ("a", "c")] {
        t.send(from, to, std::slice::from_ref(&other));
    }
    t.live(200);
    t.gate();
    assert_eq!((t.vouches("a", "a", &id), t.vouches("b", "b", &id)), (named.clone(), named));
    assert!(t.vouches("c", "c", &id).is_empty(), "it may have named one below");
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
