use super::*;
use crate::consulate::bridge::{context_id, customer_id};

const RID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BOT: &str = "00000000000000b0";
const CUSTOMER: &str = "00000000000000c0";

fn h(c: &str) -> String {
    c.repeat(32)
}

/// The framing written out once more, so a change of the shared one shows.
fn l(s: &str) -> Vec<u8> {
    let mut v = u32::try_from(s.len()).expect("short").to_le_bytes().to_vec();
    v.extend_from_slice(s.as_bytes());
    v
}

fn ls(fields: &[&str]) -> Vec<u8> {
    fields.iter().flat_map(|f| l(f)).collect()
}

fn x(s: &str) -> ExtText {
    ExtText(s.to_string())
}

fn sig() -> String {
    h("ee").repeat(2)
}

fn by_machine<T>(said: T) -> ByMachine<T> {
    ByMachine { said, pk: h("0b"), sig: sig() }
}

fn event(provider_event: &str, text: &str) -> EventRecord {
    let context_id = context_id(&[7; 32], "telegram", "7", "42");
    let event = Event {
        bot: BOT.to_string(),
        customer: customer_id(BOT, &context_id),
        context_id,
        gen: 1,
        provider_event: provider_event.to_string(),
        at: 100,
        edits: None,
        reply_to: None,
        text: Some(x(text)),
        omitted: None,
        omitted_why: None,
        files: vec![],
    };
    EventRecord { digest: event.digest(RID), event: by_machine(event) }
}

fn report(at: u64, step: Step) -> Report {
    Report { bot: BOT.to_string(), action: h("0a"), at, step }
}

fn hold(from: u64, until: u64, off: bool) -> Hold {
    Hold { customer: CUSTOMER.to_string(), rev: 3, from, until, off, by: "alice".into(), sig: sig() }
}

fn closes(event: &str) -> Closes {
    Closes { event: h(event), digest: h("d1") }
}

fn reply() -> ReplyText {
    let mut r = ReplyText {
        version: String::new(),
        bot: BOT.to_string(),
        customer: CUSTOMER.to_string(),
        gen: 2,
        closes: vec![closes("e1")],
        epoch: 5,
        salt: h("bb"),
        text: Some(x("one")),
        files: vec![],
        by: "alice".into(),
        at: 9,
        lists: BTreeMap::from([("alice".into(), "0c".repeat(16)), ("bob".into(), "0d".repeat(16))]),
        sig: sig(),
    };
    r.version = r.derived_version(RID);
    r
}

fn all() -> Vec<BotRecord> {
    let secret = BotSecret { bot: BOT.into(), secret: MemberSecret(h("07")), by: "alice".into(), at: 9, sig: sig() };
    let contact = Contact {
        bot: BOT.into(),
        customer: CUSTOMER.into(),
        context: x("42"),
        at_ms: 5,
        reachable: true,
        name: x("one"),
        username: None,
        home: None,
    };
    let redemption =
        Redemption { bot: BOT.into(), op: h("0f"), invite: "00000000000000d0".into(), code: crate::consulate::KeyText(h("cc")), context: x("42"), gen: 1 };
    let mark = Mark { request: h("dd"), by: "alice".into(), n: 1, stored: true, ack: false, closed: None, released: vec![], sig: sig() };
    vec![
        BotRecord::Secret(secret),
        BotRecord::Contact(by_machine(contact)),
        BotRecord::Note(Note { customer: CUSTOMER.into(), text: x("one"), by: "alice".into(), at: 9, sig: sig() }),
        BotRecord::Hold(hold(9, 10, false)),
        BotRecord::Redemption(by_machine(redemption)),
        BotRecord::Event(event("m:1", "one")),
        BotRecord::Intake(Intake { request: h("dd"), via: "alice".into(), at: 9, epoch: 5, sig: sig() }),
        BotRecord::Reply(reply()),
        BotRecord::Report(by_machine(report(9, Step::Done))),
        BotRecord::Mark(mark),
    ]
}

#[test]
fn a_record_has_one_byte_form() {
    for r in all() {
        r.check(RID).expect("well formed");
        let bytes = r.to_bytes();
        assert_eq!(BotRecord::from_bytes(&bytes).expect("read"), r);
        let spaced = String::from_utf8(bytes).expect("text").replacen(':', ": ", 1);
        assert!(BotRecord::from_bytes(spaced.as_bytes()).is_err());
        assert!(crate::consulate::is_lower_hex(&r.root(), 64));
    }
}

#[test]
fn a_seat_signs_every_field() {
    let mut want = ls(&["molt-ext-hold-v1", RID, CUSTOMER]);
    want.extend(3u32.to_le_bytes());
    want.extend(9u64.to_le_bytes());
    want.extend(10u64.to_le_bytes());
    want.push(0);
    want.extend(l("alice"));
    assert_eq!(hold(9, 10, false).signed_bytes(RID), want);

    let mut want = ls(&["molt-ext-note-v1", RID, CUSTOMER, "one", "alice"]);
    want.extend(9u64.to_le_bytes());
    let note = Note { customer: CUSTOMER.into(), text: x("one"), by: "alice".into(), at: 9, sig: sig() };
    assert_eq!(note.signed_bytes(RID), want);

    let mut want = ls(&["molt-ext-bot-secret-v1", RID, BOT, &h("07"), "alice"]);
    want.extend(9u64.to_le_bytes());
    let secret = BotSecret { bot: BOT.into(), secret: MemberSecret(h("07")), by: "alice".into(), at: 9, sig: sig() };
    assert_eq!(secret.signed_bytes(RID), want);
    assert_eq!(secret.commitment(), Some(context_commitment(&[7; 32])));

    let r = reply();
    let mut want = ls(&["molt-ext-reply-v2", RID, BOT, CUSTOMER]);
    want.extend(2u32.to_le_bytes());
    want.extend(1u32.to_le_bytes());
    want.extend(ls(&[&h("e1"), &h("d1")]));
    want.extend(5u32.to_le_bytes());
    want.extend(ls(&[&h("bb"), &content_digest(r.text.as_ref(), None, &[])]));
    want.extend(9u64.to_le_bytes());
    want.extend(2u32.to_le_bytes());
    want.extend(ls(&["alice", &"0c".repeat(16), "bob", &"0d".repeat(16)]));
    assert_eq!(r.version, sha256_hex(&want));
    let mut want = ls(&["molt-ext-reply-text-v1", RID, &r.version, BOT, CUSTOMER]);
    want.extend(2u32.to_le_bytes());
    want.extend(1u32.to_le_bytes());
    want.extend(ls(&[&h("e1"), &h("d1")]));
    want.extend(5u32.to_le_bytes());
    want.extend(ls(&[&h("bb"), "one", ""]));
    want.extend(0u32.to_le_bytes());
    want.extend(l("alice"));
    want.extend(9u64.to_le_bytes());
    assert_eq!(r.signed_bytes(RID), want);

    let memory = Memory { by: "alice".into(), list: "0c".repeat(16), n: 9, sig: sig() };
    let mut want = ls(&["molt-ext-seat-memory-v1", RID, "alice", &memory.list]);
    want.extend(9u64.to_le_bytes());
    assert_eq!(memory.signed_bytes(RID), want);
    assert_eq!(memory_root("alice"), sha256_hex(&ls(&["molt-ext-memory-v1", "alice"])));

    let mut want = ls(&["molt-ext-customer-list-part-v1", RID, BOT, &h("d1")]);
    want.extend(1u32.to_le_bytes());
    want.extend(2u32.to_le_bytes());
    want.extend(ls(&["{}", "alice"]));
    let list = ListPart { bot: BOT.into(), digest: h("d1"), part: 1, parts: 2, json: x("{}"), by: "alice".into(), sig: sig() };
    assert_eq!(list.signed_bytes(RID), want);
    assert!(BotRecord::List(list.clone()).check(RID).is_ok());
    assert!(BotRecord::List(ListPart { part: 2, ..list }).check(RID).is_err());
}

#[test]
fn an_id_covers_what_it_stands_for() {
    let r = reply();
    let others = [
        ReplyText { gen: 3, ..r.clone() },
        ReplyText { closes: vec![], ..r.clone() },
        ReplyText { closes: vec![closes("e2")], ..r.clone() },
        ReplyText { text: Some(x("two")), ..r.clone() },
        ReplyText { salt: h("bc"), ..r.clone() },
        ReplyText { at: 10, ..r.clone() },
        ReplyText { epoch: r.epoch + 1, ..r.clone() },
        ReplyText { lists: BTreeMap::new(), ..r.clone() },
        ReplyText { lists: BTreeMap::from([("alice".into(), "0d".repeat(16)), ("bob".into(), "0d".repeat(16))]), ..r.clone() },
        ReplyText { customer: "00000000000000c1".into(), ..r.clone() },
        ReplyText { bot: "00000000000000b1".into(), ..r.clone() },
    ];
    for o in others {
        assert!(BotRecord::Reply(o).check(RID).is_err());
    }
    let mut e = event("m:1", "one");
    e.event.said.text = Some(x("two"));
    assert!(BotRecord::Event(e).check(RID).is_err());
    assert!(bot_root(BOT) != customer_root(BOT));
}

/// Two losses in a row, the first word still under way.
#[test]
fn of_two_lists_of_a_seat_the_same_one_counts_everywhere() {
    let one = |n: u64, list: &str| BotRecord::Memory(Memory { by: "alice".into(), list: list.repeat(16), n, sig: sig() });
    let (low, high, later) = (one(1, "0c"), one(1, "0d"), one(2, "0a"));
    assert!(low.check(RID).is_ok() && one(1, "zz").check(RID).is_err());
    assert_eq!(low.root(), later.root());
    assert!(high.beats(&low) && !low.beats(&high) && !low.beats(&low));
    assert!(later.beats(&high) && !high.beats(&later));
}

/// A large republic's lists take little of a record.
#[test]
fn a_reply_has_room_for_every_seats_list() {
    let lists = (0..255).map(|n| (format!("{n:064}"), format!("{n:032x}"))).collect();
    let mut r = ReplyText { lists, ..reply() };
    r.version = r.derived_version(RID);
    let rec = BotRecord::Reply(r);
    assert!(rec.check(RID).is_ok());
    assert!(rec.to_bytes().len() < RECORD_MAX / 8);
}

#[test]
fn a_hold_ends_after_three_days() {
    assert!(BotRecord::Hold(hold(10, 10 + HOLD_MAX_SECS, false)).check(RID).is_ok());
    assert!(BotRecord::Hold(hold(10, 11 + HOLD_MAX_SECS, false)).check(RID).is_err());
    assert!(BotRecord::Hold(hold(10, 10, false)).check(RID).is_err());
}

#[test]
fn a_member_holds_once_per_record() {
    let first = hold(10, 20, false);
    let again = hold(15, 40, false);
    let off = hold(10, 20, true);
    assert!(first.beats(&again) && !again.beats(&first));
    assert!(off.beats(&first) && off.beats(&again) && !first.beats(&off));
    assert_eq!(held_until([&first].into_iter(), 3, 19), Some(20));
    // first heard of after its end, or on another record
    assert_eq!(held_until([&first].into_iter(), 3, 20), None);
    assert_eq!(held_until([&first].into_iter(), 4, 15), None);
    assert_eq!(held_until([&off].into_iter(), 3, 15), None);
    let bob = Hold { by: "bob".into(), until: 30, ..first.clone() };
    assert_eq!(held_until([&first, &bob].into_iter(), 3, 15), Some(30));
}

#[test]
fn the_newest_contact_wins() {
    let of = |at_ms, name: &str| {
        let BotRecord::Contact(mut c) = all().remove(1) else { panic!("a contact") };
        (c.said.at_ms, c.said.name) = (at_ms, x(name));
        BotRecord::Contact(c)
    };
    assert!(of(6, "a").beats(&of(5, "z")) && !of(5, "z").beats(&of(6, "a")));
    assert!(of(5, "a").beats(&of(5, "z")) != of(5, "z").beats(&of(5, "a")), "a total order");
}

fn accepted(part: u32, id: &str) -> Step {
    Step::Accepted { part, reference: id.to_string() }
}

fn begun(parts: usize) -> Step {
    Step::Begun { parts: vec![h("01"); parts] }
}

/// Who said [`by_machine`]'s.
fn sender() -> String {
    by_machine(report(1, Step::Done)).pk
}

fn uncertain(part: u32) -> Step {
    Step::Uncertain { part, reason: x("") }
}

fn refused(part: u32) -> Step {
    Step::Refused { part, reason: x("too long") }
}

/// Where the steps lead, in whatever order they come.
fn state(steps: &[Step], now: u64) -> (DeliveryState, bool) {
    let reports: Vec<_> = steps.iter().enumerate().map(|(i, s)| by_machine(report(10 + u64::try_from(i).expect("few"), s.clone()))).collect();
    let one = delivery(reports.iter(), &[], Some(&sender()));
    assert_eq!(one, delivery(reports.iter().rev(), &[], Some(&sender())));
    (one.state(100, now), one.contradicted)
}

#[test]
fn a_delivery_goes_by_its_reports() {
    use DeliveryState as S;
    assert_eq!(state(&[], 99), (S::Waiting, false));
    assert_eq!(state(&[], 100), (S::Expired, false), "without the bridge");
    assert_eq!(state(&[begun(2)], 100), (S::Begun, false), "begun in time");
    assert_eq!(state(&[begun(2), accepted(0, "1")], 1), (S::Begun, false));
    assert_eq!(state(&[begun(2), accepted(0, "1"), refused(1)], 1), (S::Done, false));
    assert_eq!(state(&[begun(2), accepted(0, "1"), uncertain(1)], 1), (S::Uncertain, false));
    assert_eq!(state(&[begun(1), uncertain(0), accepted(0, "1")], 1), (S::Done, false), "a late yes");
    assert_eq!(state(&[begun(1), uncertain(0), refused(0)], 1), (S::Done, false), "settled by hand");
    assert_eq!(state(&[Step::Expired, begun(1), accepted(0, "1")], 1), (S::Done, false));
    assert_eq!(state(&[Step::Cancelled], 1), (S::Cancelled, false));
    assert_eq!(state(&[begun(2), accepted(0, "1"), Step::CustomerLeft], 1), (S::CustomerLeft, false));
    assert_eq!(state(&[Step::Done], 200), (S::Done, false), "the rest is on its way");
    for (end, is) in [(Step::Done, S::Done), (Step::Cancelled, S::Cancelled), (Step::Expired, S::Cancelled), (Step::CustomerLeft, S::CustomerLeft)] {
        assert_eq!(state(&[begun(2), accepted(0, "1"), uncertain(1), end], 1), (is, false), "an end over a doubt");
    }
}

/// Exactly the declared parts count; the doubt of a part outlives an end.
#[test]
fn a_part_nobody_declared_settles_nothing() {
    use DeliveryState as S;
    assert_eq!(state(&[begun(2), accepted(0, "1"), accepted(2, "3")], 1), (S::Begun, true));
    assert_eq!(state(&[begun(1), accepted(0, "1"), uncertain(1)], 1), (S::Done, true));
    let reports = [begun(2), accepted(0, "1"), uncertain(1), Step::Cancelled].map(|s| by_machine(report(1, s)));
    let d = delivery(reports.iter(), &[], Some(&sender()));
    assert!(matches!(d.results[&1], PartResult::Uncertain { .. }) && d.state(9, 1).is_ended());
}

/// An index holds the beginning of a note alone.
#[test]
fn of_two_notes_of_one_second_the_same_wins_everywhere() {
    let note = |text: &str, s: &str| BotRecord::Note(Note { customer: CUSTOMER.into(), text: x(text), by: "alice".into(), at: 9, sig: h(s) + &h(s) });
    let (one, two, cut) = (note("nnn one", "aa"), note("nnn two", "bb"), note("nnn…", "aa"));
    assert!(two.beats(&one) && two.beats(&cut) && !one.beats(&two));
}

#[test]
fn a_contradiction_is_shown_and_undoes_no_yes() {
    use DeliveryState as S;
    for (steps, is) in [
        (vec![begun(1), accepted(0, "1"), refused(0)], S::Done),
        (vec![begun(1), accepted(0, "1"), accepted(0, "2")], S::Done),
        // which parts there are nobody can tell
        (vec![begun(1), begun(2), accepted(0, "1"), accepted(1, "2")], S::Uncertain),
        (vec![begun(1), begun(2), accepted(0, "1"), Step::Cancelled], S::Cancelled),
    ] {
        assert_eq!(state(&steps, 1), (is, true));
        let reports: Vec<_> = steps.iter().map(|s| by_machine(report(1, s.clone()))).collect();
        assert!(matches!(&delivery(reports.iter(), &[], Some(&sender())).results[&0], PartResult::Accepted { reference } if reference == "1"));
    }
}

/// Of two beginnings the one a majority names is the one.
#[test]
fn a_beginning_counts_once_a_majority_names_it() {
    let (one, two) = (by_machine(report(1, begun(2))), by_machine(report(2, begun(2))));
    let all = [&one, &two];
    let d = delivery(all.into_iter(), &[], Some(&sender()));
    assert!(d.begun_twice && d.contradicted && d.state(9, 1) == DeliveryState::Uncertain);
    for r in all {
        let d = delivery(all.into_iter(), &[Some(&report_name(r))], None);
        assert_eq!((d.begun.clone(), d.begun_twice, d.contradicted), (Some((r.pk.clone(), r.said.at)), false, true));
        assert_eq!(d.state(9, 1), DeliveryState::Begun);
    }
    assert_eq!([2, 3, 4, 5, 15].map(majority), [2, 2, 3, 3, 8]);
}

/// The end a machine told that was replaced settles nothing, whoever began:
/// somebody has to look, unless every part has its result. The clock still ends
/// what never began.
#[test]
fn an_end_told_by_a_former_machine_is_looked_at() {
    use DeliveryState as S;
    let by = |pk: &str, step| ByMachine { pk: h(pk), ..by_machine(report(1, step)) };
    let now = h("a2");
    let of = |all: &[ByMachine<Report>], counts: Option<&ByMachine<Report>>| {
        let name = counts.map(report_name);
        let d = delivery(all.iter(), &[name.as_deref()], Some(&now));
        assert_eq!(d, delivery(all.iter().rev(), &[name.as_deref()], Some(&now)));
        d
    };
    for (end, is) in [(Step::Cancelled, S::Cancelled), (Step::CustomerLeft, S::CustomerLeft), (Step::Done, S::Done)] {
        let old = by("a1", end.clone());
        let d = of(std::slice::from_ref(&old), None);
        assert_eq!((d.said_ended(), d.is_begun(), d.state(9, 1), d.state(9, 9)), (Some(is), false, S::Uncertain, S::Expired), "{end:?}");
        // its own beginning, once a majority names it
        let (its, other, third) = (by("a1", begun(2)), by("a2", begun(2)), by("a3", begun(2)));
        let d = of(&[old.clone(), its.clone()], None);
        assert_eq!((&d.begun, d.is_begun(), d.state(9, 1), d.state(9, 9)), (&None, false, S::Uncertain, S::Expired), "{end:?}");
        let d = of(&[old.clone(), its.clone()], Some(&its));
        assert_eq!((d.said_ended(), d.state(9, 1), d.state(9, 9)), (Some(is), S::Uncertain, S::Uncertain), "{end:?}");
        assert_eq!((d.is_begun(), d.contradicted), (true, false), "{end:?}");
        let d = of(&[old.clone(), other.clone()], Some(&other));
        assert_eq!((d.said_ended(), d.state(9, 1)), (None, S::Begun), "{end:?}: the present one goes on");
        let d = of(&[old.clone(), third.clone()], Some(&third));
        assert_eq!((d.said_ended(), d.state(9, 9)), (Some(is), S::Uncertain), "{end:?}");
        // the present one settles it
        let d = of(&[old, by("a2", Step::Cancelled)], None);
        assert_eq!((d.said_ended(), d.state(9, 1)), (None, S::Cancelled));
    }
    // all its parts have a result a majority names
    let (its, took) = (by("a1", begun(1)), by("a1", accepted(0, "1")));
    let names = [&its, &took].map(report_name);
    let d = delivery([&its, &took, &by("a1", Step::Done)].into_iter(), &names.each_ref().map(|n| Some(n.as_str())), Some(&now));
    assert_eq!((d.said_ended(), d.state(9, 1)), (None, S::Done));
    let d = of(&[by("a1", Step::Expired)], None);
    assert_eq!((d.said_ended(), d.state(9, 1)), (None, S::Waiting), "the clock says that");
}

/// A result such a machine told is a doubt until a majority names it, whoever
/// began; the present one's word on the part settles it.
#[test]
fn a_result_told_by_a_former_machine_is_a_doubt_until_it_is_named() {
    use DeliveryState as S;
    let by = |pk: &str, step| ByMachine { pk: h(pk), ..by_machine(report(1, step)) };
    let now = h("a2");
    let of = |all: &[&ByMachine<Report>], named: &[Option<&ByMachine<Report>>]| {
        let names: Vec<Option<String>> = named.iter().map(|r| r.map(report_name)).collect();
        let names: Vec<Option<&str>> = names.iter().map(Option::as_deref).collect();
        let d = delivery(all.iter().copied(), &names, Some(&now));
        assert_eq!(d, delivery(all.iter().rev().copied(), &names, Some(&now)));
        d
    };
    let (old, yes) = (by("a1", begun(1)), by("a1", accepted(0, "1")));
    let (new, no) = (by("a2", begun(1)), by("a2", refused(0)));
    for (all, named, begun, is) in [
        (vec![&yes], vec![], false, S::Uncertain),
        (vec![&old, &yes], vec![], false, S::Uncertain),
        (vec![&old, &yes], vec![Some(&old)], true, S::Uncertain),
        (vec![&old, &yes], vec![Some(&old), Some(&yes)], true, S::Done),
        (vec![&new, &yes], vec![Some(&new)], true, S::Uncertain),
        (vec![&new, &yes], vec![Some(&new), Some(&yes)], true, S::Done),
        (vec![&new, &yes, &no], vec![Some(&new)], true, S::Done),
    ] {
        let d = of(&all, &named);
        assert_eq!((d.is_begun(), d.state(9, 1)), (begun, is), "{all:?} {named:?}");
        assert_eq!(d.contradicted, all.contains(&&no), "{all:?} {named:?}");
        assert_eq!(matches!(d.results[&0], PartResult::Uncertain { .. }), is != S::Done);
    }
    assert_eq!(of(&[&yes], &[]).state(9, 9), S::Expired, "nothing began");
    // its beginning beside one of the present machine is no second one
    let d = of(&[&old, &new], &[]);
    assert_eq!((d.begun.map(|b| b.0), d.begun_twice, d.contradicted), (Some(now.clone()), false, true));
}

#[test]
fn a_repeated_report_is_the_first() {
    let of = |at, step| BotRecord::Report(by_machine(report(at, step)));
    assert_eq!(report_content(&report(1, begun(2))), report_content(&report(9, begun(2))));
    assert!(report_content(&report(1, begun(2))) != report_content(&report(1, begun(3))));
    let name = |at, step| report_name(&by_machine(report(at, step)));
    assert_eq!(name(1, Step::Done), name(9, Step::Done));
    assert!(name(1, begun(2)) != name(9, begun(2)), "another run of the bridge");
    assert!(of(1, Step::Done).beats(&of(9, Step::Done)) && !of(9, Step::Done).beats(&of(1, Step::Done)));
}

#[test]
fn a_reply_in_doubt_holds_the_later_ones() {
    use DeliveryState as S;
    assert_eq!(next_out([(1, S::Done), (2, S::Waiting), (3, S::Waiting)]), Some(2));
    assert_eq!(next_out([(1, S::Uncertain), (2, S::Waiting)]), None);
    assert_eq!(next_out([(1, S::Expired), (2, S::Begun)]), Some(2));
    assert_eq!(next_out([(1, S::Done)]), None);
}

#[test]
fn events_stand_in_the_messengers_order() {
    let mut list: Vec<Event> = ["m:10", "m:9", "e:9:100:3"].iter().map(|p| event(p, "one").event.said).collect();
    list.push(Event { at: 99, ..event("m:11", "one").event.said });
    list.sort_by(|a, b| event_order(a).cmp(&event_order(b)));
    let ids: Vec<&str> = list.iter().map(|e| e.provider_event.as_str()).collect();
    assert_eq!(ids, ["m:11", "m:9", "e:9:100:3", "m:10"]);
}

/// Numbers over 32 bits sort by their value, ids without a number by
/// themselves: every seat has the same order.
#[test]
fn every_messengers_events_have_one_order() {
    let sorted = |ids: &[&str]| {
        let mut list: Vec<Event> = ids.iter().map(|p| event(p, "one").event.said).collect();
        list.sort_by(|a, b| event_order(a).cmp(&event_order(b)));
        list.into_iter().map(|e| e.provider_event).collect::<Vec<_>>()
    };
    let teams = ["m:999999999999", "e:999999999999:1798200060456", "m:1798200000123", "m:18446744073709551615"];
    let mails = [format!("m:{}", "0a".repeat(32)), format!("m:{}", "11".repeat(32)), format!("m:{}", "ab".repeat(32))];
    for want in [teams.to_vec(), mails.iter().map(String::as_str).collect()] {
        let back: Vec<&str> = want.iter().rev().copied().collect();
        assert_eq!((sorted(&want), sorted(&back)), (want.iter().map(ToString::to_string).collect(), want.iter().map(ToString::to_string).collect()));
    }
}

#[test]
fn two_contents_count_only_once_one_is_named() {
    assert_eq!(content_that_counts(&["a"], None), Some("a"));
    assert_eq!(content_that_counts(&["a", "b"], None), None);
    assert_eq!(content_that_counts(&["a", "b"], Some("b")), Some("b"));
    assert_eq!(content_that_counts(&["a"], Some("b")), None);
}

/// These hold a secret, a code or what somebody outside wrote.
#[test]
fn a_record_does_not_print_what_is_in_it() {
    for r in all() {
        let shown = format!("{r:?}");
        for hidden in [h("07"), h("cc")] {
            assert!(!shown.contains(&hidden), "{shown}");
        }
        assert!(!shown.contains("\"one\""), "{shown}");
    }
}
