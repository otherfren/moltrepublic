//! What a machine still says once another one runs the bot.

use super::*;
use crate::check::Caller;
use molt_core::Command;

fn said(b: &Bridge, id: &str, at: u64, step: Step) -> BotRecord {
    BotRecord::Report(b.sign(Report { bot: BOT.into(), action: id.to_string(), at, step }))
}

fn reports_at(t: &mut Town, name: &str, id: &str) -> usize {
    t.records(name, id).iter().filter(|r| matches!(r, BotRecord::Report(_))).count()
}

/// What came through a peer, at every seat.
fn heard(t: &mut Town, r: &BotRecord) {
    for name in ABC {
        t.send(if name == "a" { "b" } else { "a" }, name, std::slice::from_ref(r));
    }
    t.live(3);
}

/// Nothing it says of a reply decided after it was replaced is taken, at the
/// door or from a peer.
#[test]
fn of_a_later_reply_it_says_nothing() {
    let (mut t, old) = Town::served();
    let before = t.decided(1, "hello", &[]);
    let mut new = t.takes_over();
    let after = t.decided(1, "more", &[]);
    t.gate();
    t.w.finalize();
    for step in [begun(1), accepted(0), Step::Cancelled, Step::CustomerLeft, Step::Done] {
        assert_eq!(old.report(t.st("a"), &after, step.clone()), Err(No::NotYourBot));
        let r = said(&old, &after, t.w.now, step);
        assert_eq!(t.put("a", vec![r.clone()]), Err(NotPut::Refused("machine left")));
        heard(&mut t, &r);
        assert!(ABC.into_iter().all(|name| reports_at(&mut t, name, &after) == 0));
    }
    // of the one before it is kept, and had no leave to begin
    let r = said(&old, &before, t.w.now, begun(1));
    heard(&mut t, &r);
    assert!(ABC.into_iter().all(|name| reports_at(&mut t, name, &before) == 1));
    new.deliver(&mut t, "a", &before, 1).expect("the present one begins");
    new.deliver(&mut t, "a", &after, 1).expect("sent");
}

/// It came back with the key it had and left again: the last time counts.
#[test]
fn of_a_machine_that_left_twice_the_last_time_counts() {
    let (mut t, old) = Town::served();
    let first = t.bot().machine.expect("a machine");
    t.takes_over();
    let between = t.decided(1, "hello", &[]);
    t.runs(first);
    let its = t.decided(1, "hello", &[]);
    t.takes_over();
    let after = t.decided(1, "more", &[]);
    t.gate();
    t.w.finalize();
    t.live(3);
    for (id, taken) in [(&between, 1), (&its, 1), (&after, 0)] {
        let r = said(&old, id, t.w.now, begun(1));
        heard(&mut t, &r);
        assert_eq!(ABC.map(|name| reports_at(&mut t, name, id)), [taken; 3]);
    }
}

/// One that runs the bot again is heard on what was decided while it did not.
#[test]
fn a_machine_that_came_back_is_heard_on_all() {
    let (mut t, old) = Town::served();
    let first = t.bot().machine.expect("a machine");
    t.takes_over();
    let between = t.decided(1, "hello", &[]);
    t.runs(first);
    t.gate();
    t.w.finalize();
    t.live(3);
    heard(&mut t, &said(&old, &between, T0, begun(1)));
    assert_eq!(ABC.map(|name| reports_at(&mut t, name, &between)), [1; 3]);
}

/// While the order of the blocks may still change it is kept and counts for
/// nothing.
#[test]
fn a_report_waits_while_the_order_may_change() {
    let (mut t, old) = Town::served();
    t.takes_over();
    let id = t.decided(1, "hello", &[]);
    let of = |t: &mut Town| ABC.map(|name| b_view_of(t, name, &id));
    heard(&mut t, &said(&old, &id, T0, Step::Cancelled));
    assert_eq!(of(&mut t), [Some(DeliveryState::Waiting); 3], "it counts for nothing");
    t.w.finalize();
    t.live(62);
    assert!(ABC.into_iter().all(|name| reports_at(&mut t, name, &id) == 0));
}

fn b_view_of(t: &mut Town, name: &str, id: &str) -> Option<DeliveryState> {
    let ask = Command::ConsulateCustomer { customer: person(1) };
    t.meet();
    let Ok(Told::ConsulateCustomer(v)) = t.w.st(name).ask(Caller::Window, ask) else { panic!("a customer") };
    v.replies.into_iter().find(|r| r.reply == id).map(|r| r.state)
}

/// An end it told of a reply it never began, as far as the seats know, is
/// looked at: nothing is sent, the members see why, and the clock or the
/// present machine ends it.
#[test]
fn an_end_it_told_is_put_to_a_person() {
    for (step, is) in [(Step::Cancelled, DeliveryState::Cancelled), (Step::CustomerLeft, DeliveryState::CustomerLeft)] {
        for by_hand in [true, false] {
            let (mut t, old) = Town::served();
            let (id, next) = (t.decided(1, "hello", &[]), t.decided(1, "more", &[]));
            let mut new = t.takes_over();
            t.gate();
            heard(&mut t, &said(&old, &id, T0, step.clone()));
            for name in ABC {
                let v = b_view(&new, &mut t, name, &id);
                assert_eq!((v.state, v.stop, v.next, &v.begun, &v.text), (DeliveryState::Uncertain, Some(Stop::Uncertain), None, &None, &None), "{name}");
                assert!(v.results.is_empty() && v.parts.is_none());
                assert_eq!(new.report(t.st(name), &id, begun(1)), Err(No::Stopped { stop: Stop::Uncertain }), "{name}");
                assert_eq!(new.report(t.st(name), &next, begun(1)), Err(No::Stopped { stop: Stop::Earlier }), "{name}");
                t.meet();
                let ask = Command::ConsulateCustomer { customer: person(1) };
                let Ok(Told::ConsulateCustomer(v)) = t.w.st(name).ask(Caller::Seat, ask) else { panic!("a customer") };
                let row = |id: &str| v.replies.iter().find(|r| r.reply == id).expect("listed").said_ended;
                assert_eq!((row(&id), row(&next)), (Some(is), None), "{name}: the reason is told");
            }
            if by_hand {
                assert_eq!(new.report(t.st("b"), &id, Step::Cancelled), Ok(ReportResult::Stored));
                t.live(3);
                new.deliver(&mut t, "a", &next, 1).expect("the later one is free");
                assert_eq!(new.sent, [(next, 0)]);
            } else {
                t.skip(5 * DAY);
                t.live(62);
                assert!(ABC.into_iter().all(|name| t.closed(name, &id) == Some(ClosedKind::Sent)), "its time is over");
            }
        }
    }
}

/// The same where a third machine began it: nothing more is sent, and none of
/// its parts is in doubt.
#[test]
fn an_end_told_by_another_than_who_began_is_put_to_a_person() {
    let (mut t, first) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let second = t.takes_over();
    second.report(t.st("a"), &id, begun(3)).expect("begun");
    t.live(3);
    second.report(t.st("a"), &id, accepted(0)).expect("the first part");
    t.live(3);
    assert_eq!(first.report(t.st("a"), &id, Step::Cancelled), Err(No::NotYourBot), "it had no part in it");
    heard(&mut t, &said(&first, &id, T0, Step::Cancelled));
    assert_eq!(b_view(&second, &mut t, "a", &id).next, Some(1), "the present one goes on");
    let third = t.takes_over();
    third.report(t.st("a"), &id, Step::Refused { part: 1, reason: x("not there") }).expect("somebody looked");
    t.live(3);
    for name in ABC {
        let v = b_view(&third, &mut t, name, &id);
        assert_eq!((v.state, v.stop, v.next), (DeliveryState::Uncertain, Some(Stop::Uncertain), None), "{name}");
        assert!(!v.results.values().any(|r| matches!(r, PartResult::Uncertain { .. })), "{name}");
    }
    assert_eq!(third.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored));
    assert_eq!(view(&third, &mut t, &id).state, DeliveryState::Cancelled);
}

/// What it began stands, and the end it tells of that is looked at: a part is
/// missing. Where none is, the results end it.
#[test]
fn it_does_not_end_what_it_began() {
    for step in [Step::Cancelled, Step::CustomerLeft, Step::Done] {
        let (mut t, old) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        old.report(t.st("a"), &id, begun(2)).expect("begun");
        t.live(3);
        old.report(t.st("a"), &id, accepted(0)).expect("one part out");
        t.live(3);
        let new = t.takes_over();
        heard(&mut t, &said(&old, &id, T0, step.clone()));
        t.live(62);
        for name in ABC {
            let v = b_view(&new, &mut t, name, &id);
            assert_eq!((v.state, v.stop, v.next), (DeliveryState::Uncertain, Some(Stop::Uncertain), None), "{name}: {step:?}");
            assert_eq!(t.closed(name, &id), None, "{name}: {step:?}");
        }
        assert_eq!(new.report(t.st("b"), &id, Step::Refused { part: 1, reason: x("not there") }), Ok(ReportResult::Stored));
        t.live(3);
        assert!(ABC.into_iter().all(|name| view_at(&new, &mut t, name, &id) == DeliveryState::Done), "{step:?}");
    }
}

fn view_at(b: &Bridge, t: &mut Town, name: &str, id: &str) -> DeliveryState {
    b_view(b, t, name, id).state
}

/// A report that waits for the marks that name it is there within minutes after
/// they came, without a new block.
#[test]
fn a_report_that_waits_for_names_comes_again() {
    let (mut t, old) = Town::served();
    let without = t.w.st("a").chain.blocks.clone();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.up("ab");
    let r = said(&old, &id, t.w.now, begun(2));
    old.report(t.st("a"), &id, begun(2)).expect("begun");
    t.live(3);
    let marks = ["a", "b"].map(|by| t.mark_of("a", by, &id));
    t.up("abc");
    t.displace(&without);
    t.takes_over();
    let had = reports_at(&mut t, "c", &id);
    t.up("c");
    t.send("a", "c", std::slice::from_ref(&r));
    let early = reports_at(&mut t, "c", &id);
    t.send("a", "c", &marks);
    t.up("abc");
    let head = t.w.st("c").chain.head.clone();
    let mut secs = 0;
    while reports_at(&mut t, "c", &id) == 0 && secs < 600 {
        t.live(10);
        secs += 10;
    }
    assert_eq!((had, early), (0, 0), "it waits first");
    assert!(secs < 600, "{secs}");
    assert_eq!(t.w.st("c").chain.head, head);
}

/// Many words of a former machine leave no less room for the present one's.
#[test]
fn the_present_machine_is_heard_beside_a_former_one() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let new = t.takes_over();
    t.gate();
    t.up("c");
    for n in 0..8 {
        t.send("b", "c", &[said(&old, &id, T0 + n, begun(1))]);
    }
    let full = reports_at(&mut t, "c", &id);
    let of_now = said(&new, &id, t.w.now, begun(3));
    t.send("b", "c", std::slice::from_ref(&of_now));
    assert!(t.records("c", &id).contains(&of_now));
    assert_eq!(reports_at(&mut t, "c", &id), full, "it took the place of one");
}

/// A mark of somebody who is no member keeps nothing.
#[test]
fn only_a_members_mark_keeps_a_report() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let new = t.takes_over();
    t.gate();
    t.up("c");
    let many: Vec<BotRecord> = (0..4).map(|n| said(&old, &id, T0 + n, begun(1))).collect();
    t.send("b", "c", &many);
    let names: Vec<String> = many.iter().map(|r| if let BotRecord::Report(r) = r { report_name(r) } else { panic!("a report") }).collect();
    let m = Mark { request: id.clone(), by: "z".into(), n: 1, stored: true, ack: false, closed: None, released: names, sig: "ee".repeat(64) };
    t.open("c").shelf.put(BotRecord::Mark(m), false).expect("as from a book of before");
    let of_now = said(&new, &id, t.w.now, begun(3));
    t.send("b", "c", std::slice::from_ref(&of_now));
    assert!(t.records("c", &id).contains(&of_now));
}

/// A malformed report reads the same whether the bot it names is known or not.
#[test]
fn a_malformed_report_tells_nothing_of_a_bot() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let mut told = |bot: &str| {
        let m = b.sign(Report { bot: bot.into(), action: id.clone(), at: T0, step: begun(PARTS_MAX + 1) });
        t.st("a").bridge_report("0123456789abcdef", m).expect_err("malformed")
    };
    let known = told(BOT);
    assert!(matches!(known, No::Malformed { .. }), "{known:?}");
    assert_eq!(told("00000000000000aa"), known);
}

/// A wrong signature tells no more to who runs nothing here.
#[test]
fn a_key_that_runs_no_bot_learns_nothing_of_a_machine() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let forged = |b: &Bridge, st: &mut State| {
        let mut m = b.sign(Report { bot: BOT.into(), action: id.clone(), at: T0, step: begun(1) });
        m.sig = "ee".repeat(64);
        st.bridge_report(&b.key, m)
    };
    assert_eq!(forged(&old, t.st("a")), Err(No::Machine));
    let new = t.takes_over();
    assert_eq!(forged(&old, t.st("a")), Err(No::NotYourBot));
    assert_eq!(forged(&new, t.st("a")), Err(No::Machine));
}

/// What it tells through a peer of a reply that was decided and not begun is
/// named by no seat and ends nothing. Its beginning had no leave: the present
/// machine begins. A result or an end is looked at.
#[test]
fn its_word_on_what_nobody_began_ends_nothing() {
    let ends = [None, Some(Step::Cancelled), Some(accepted(0)), Some(Step::Refused { part: 0, reason: x("no") })];
    for told in ends {
        let (mut t, old) = Town::served();
        let (id, next) = (t.decided(1, "hello", &[]), t.decided(1, "more", &[]));
        let mut new = t.takes_over();
        t.gate();
        heard(&mut t, &said(&old, &id, T0, begun(1)));
        if let Some(step) = &told {
            heard(&mut t, &said(&old, &id, T0, step.clone()));
        }
        t.live(62);
        for name in ABC {
            assert_eq!(t.closed(name, &id), None, "{name}: {told:?}");
            assert!(ABC.into_iter().all(|by| t.vouches(name, by, &id).is_empty()), "{name}: {told:?}");
            let v = b_view(&new, &mut t, name, &id);
            let is = if told.is_some() { DeliveryState::Uncertain } else { DeliveryState::Waiting };
            assert_eq!((v.state, &v.begun, &v.parts, v.results.len()), (is, &None, &None, 0), "{name}: {told:?}");
        }
        if told.is_some() {
            assert_eq!(new.report(t.st("a"), &id, begun(1)), Err(No::Stopped { stop: Stop::Uncertain }));
            assert_eq!(new.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored), "a person looked");
        } else {
            new.deliver(&mut t, "a", &id, 1).expect("it begins");
        }
        t.live(3);
        new.deliver(&mut t, "b", &next, 1).expect("the later one");
        assert_eq!(new.sent.len(), if told.is_some() { 1 } else { 2 });
    }
}

/// A result it tells of what the present machine began is a doubt, never the
/// end of the delivery; the present one's word settles it.
#[test]
fn its_result_in_a_delivery_of_the_present_one_is_a_doubt() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let new = t.takes_over();
    t.gate();
    new.report(t.st("a"), &id, begun(2)).expect("begun");
    t.live(3);
    for part in 0..2 {
        heard(&mut t, &said(&old, &id, T0, accepted(part)));
    }
    t.live(62);
    for name in ABC {
        assert_eq!(t.closed(name, &id), None, "{name}");
        let v = b_view(&new, &mut t, name, &id);
        assert_eq!((v.state, v.stop, v.next), (DeliveryState::Uncertain, Some(Stop::Uncertain), None), "{name}");
        assert!(v.results.len() == 2 && v.results.values().all(|r| matches!(r, PartResult::Uncertain { .. })), "{name}");
        assert_eq!(t.vouches(name, name, &id).len(), 1, "{name}: the beginning alone");
    }
    for part in 0..2 {
        assert_eq!(new.report(t.st("a"), &id, Step::Refused { part, reason: x("not there") }), Ok(ReportResult::Contradicts));
    }
    t.live(3);
    for name in ABC {
        let v = b_view(&new, &mut t, name, &id);
        assert_eq!((v.state, v.contradicted), (DeliveryState::Done, true), "{name}");
        assert!(v.results.values().all(|r| matches!(r, PartResult::Refused { .. })), "{name}");
    }
}

/// A draft nobody decided has no delivery: what it tells of one counts for
/// nothing, and the customer's replies go out.
#[test]
fn of_a_draft_nobody_decided_it_says_nothing() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let card = t.propose(1, "not yet", &[]);
    let draft = t.w.st("b").proposals[&card].payload["version"].as_str().expect("a version").to_string();
    let mut new = t.takes_over();
    t.gate();
    for step in [begun(1), accepted(0), Step::Cancelled] {
        heard(&mut t, &said(&old, &draft, T0, step));
    }
    t.live(62);
    for name in ABC {
        assert_eq!(new.action(t.st(name), &draft), Err(No::NotFound), "{name}");
        assert_eq!(b_view_of(&mut t, name, &draft), Some(DeliveryState::Waiting), "{name}");
    }
    new.deliver(&mut t, "a", &id, 1).expect("nothing is before it");
}

/// A reply it began with leave and a branch took away stands as it was: a
/// person looks at the part it may have sent.
#[test]
fn what_it_began_with_leave_is_in_doubt_without_its_block_too() {
    let (mut t, mut old) = Town::served();
    let without = t.w.st("a").chain.blocks.clone();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    old.mood = Mood::Silent;
    old.deliver(&mut t, "a", &id, 2).expect("one part out");
    t.live(5);
    t.displace(&without);
    let new = t.takes_over();
    t.live(62);
    for name in ABC {
        let v = b_view(&new, &mut t, name, &id);
        assert_eq!((v.state, v.stop, v.next), (DeliveryState::Uncertain, Some(Stop::Displaced), None), "{name}");
        assert_eq!(v.begun.map(|b| b.machine), Some(old.machine.1.clone()), "{name}");
    }
    // what it tells of that is heard
    assert_eq!(old.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(old.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored));
    t.live(3);
    for name in ABC {
        assert_eq!((t.closed(name, &id), b_view(&new, &mut t, name, &id).state), (None, DeliveryState::Uncertain), "{name}: one part is missing");
    }
    assert_eq!(new.report(t.st("b"), &id, Step::Cancelled), Ok(ReportResult::Stored), "a person looked");
    t.live(3);
    assert!(ABC.into_iter().all(|name| t.closed(name, &id) == Some(ClosedKind::Sent)));
}

/// A seat that hears of its beginning after the change names it once a
/// majority does: the rest may go on without one of those.
#[test]
fn what_a_majority_names_the_others_name_too() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.up("ab");
    old.report(t.st("a"), &id, begun(2)).expect("begun");
    t.live(3);
    t.up("abc");
    let mut new = t.takes_over();
    (0..2).for_each(|_| t.gate());
    let first = t.vouches("c", "a", &id);
    assert_eq!((first.len(), t.vouches("c", "c", &id)), (1, first.clone()));
    t.up("bc");
    new.report(t.st("b"), &id, Step::Refused { part: 0, reason: x("not there") }).expect("somebody looked");
    new.deliver(&mut t, "b", &id, 2).expect("the rest");
    assert_eq!(new.sent, [(id, 1)]);
}
