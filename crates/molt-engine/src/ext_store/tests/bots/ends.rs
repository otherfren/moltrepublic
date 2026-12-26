//! Ends that come late, are displaced, or that the chain forgets.

use molt_core::consulate::bots::REPLIES_KEPT;

use super::*;

const SECOND: &str = "00000000000000b2";

impl Town {
    /// An event at every seat and a reply to it, on the table and signed.
    fn answered(&mut self, m: u32, text: &str) -> (EventRecord, ReplyText) {
        let e = self.event(1, m, "one");
        self.take_in("a", &e);
        let d = self.write(text, &[&e]);
        (e, d)
    }

    fn write(&mut self, text: &str, events: &[&EventRecord]) -> ReplyText {
        let d = self.draft_on("b", 1, text, events);
        self.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
        self.run(8);
        d
    }

    fn reports(&mut self, at: &str, action: &str, steps: Vec<Step>) {
        for step in steps {
            let r = self.report(action, T0, step);
            self.put(at, vec![r]).expect("kept");
        }
        self.run(4);
    }

    /// A long pause with every sweep it takes.
    fn pause(&mut self, secs: u64) {
        self.skip(secs);
        self.run(62);
    }

    fn restart(&mut self, name: &str) {
        let now = self.w.now;
        let st = self.w.st(name);
        assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
        st.ext_bots.open = None;
        self.run(1);
    }
}

/// What reached the customer is not undone by a block that goes: as long as
/// the store has that reply, a new one to the same message names it.
#[test]
fn a_reply_after_a_displaced_one_that_began_names_it() {
    let mut t = Town::new();
    let (e, first) = t.answered(1, "first");
    let without = t.w.b.clone();
    t.w.commit(val(ConsulateOp::Reply(t.reply(&first, &[&e], NEVER))));
    t.run(3);
    t.reports("a", &first.version, vec![begun(2), accepted(0)]);
    for name in ABC {
        t.w.st(name).adopt_chain(without.blocks.clone());
    }
    t.w.b = without;
    t.run(3);
    let second = t.write("second", &[&e]);
    let blind = t.reply(&second, &[&e], NEVER);
    let seeing = Reply { after: vec![first.version.clone()], ..blind.clone() };
    for _ in 0..2 {
        assert_eq!(t.blocker(val(ConsulateOp::Reply(blind.clone()))), Some(Why::SentBefore));
        assert_eq!(t.blocker(val(ConsulateOp::Reply(seeing.clone()))), None);
        t.restart("a");
    }
    // ended or not, it went out
    t.reports("a", &first.version, vec![accepted(1)]);
    assert_eq!(t.blocker(val(ConsulateOp::Reply(blind))), Some(Why::SentBefore));
    let again = t.reply(&first, &[&e], NEVER);
    assert_eq!(t.blocker(val(ConsulateOp::Reply(again))), Some(Why::MessageClosed), "delivered");
}

/// The block of a customer ends what had not begun, and hearing late that
/// something had is no difference.
#[test]
fn a_beginning_heard_after_a_final_block_counts() {
    let mut t = Town::new();
    let (e, d) = t.answered(1, "one");
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))));
    t.run(3);
    t.change(1, CustomerState::Blocked);
    t.w.finalize();
    t.run(62);
    assert_eq!(t.closed("c", &d.version), Some(ClosedKind::Revoked));
    t.reports("a", &d.version, vec![begun(1)]);
    for name in ABC {
        assert_eq!(t.closed(name, &d.version), None, "{name}");
    }
    assert!(t.same_rows());
}

/// The same where the reply was deleted meanwhile.
#[test]
fn a_beginning_brings_a_deleted_reply_back() {
    let mut t = Town::new();
    let (e, d) = t.answered(1, "one");
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))));
    t.run(3);
    t.w.seats[2].up = false;
    let r = t.report(&d.version, T0, begun(1));
    t.put("a", vec![r.clone()]).expect("kept");
    t.run(4);
    t.w.seats[2].up = true;
    // c alone does not know: it hears nobody
    let deaf = |_: &str, to: &str, _: &[u8]| to != "c";
    t.change(1, CustomerState::Blocked);
    for _ in 0..4 {
        t.w.now += RETENTION / 3;
        (0..3).for_each(|_| t.beat_with(deaf));
    }
    assert!(matches!(t.tomb("c", &d.version), Some(End::Reply { begun: false, .. })));
    t.send("a", "c", &[r]);
    for _ in 0..4 {
        t.skip(901);
        t.run(20);
    }
    assert_eq!(t.records("c", &d.version).iter().filter(|r| !matches!(r, BotRecord::Mark(_))).count(), 2);
    assert_eq!(t.closed("c", &d.version), None);
}

/// Between two sweeps a customer was blocked and came back: what they wrote
/// before is over all the same.
#[test]
fn nothing_is_signed_on_a_generation_that_is_over() {
    let mut t = Town::new();
    let old = t.event(1, 1, "one");
    let id = t.take_in("a", &old);
    t.run(8);
    assert_eq!(t.blocker(discard(&t.w, &id)), None);
    t.change(1, CustomerState::Blocked);
    assert_eq!(t.blocker(discard(&t.w, &id)), Some(Why::RequestClosed), "blocked");
    t.change(1, CustomerState::Active);
    assert_eq!(t.closed("a", &id), None, "not swept yet");
    assert_eq!(t.blocker(discard(&t.w, &id)), Some(Why::RequestClosed));
    let d = t.draft_on("b", 1, "to the old one", &[&old]);
    t.put("a", vec![BotRecord::Reply(d.clone())]).expect("kept");
    let vote = val(ConsulateOp::Reply(t.reply(&d, &[&old], NEVER)));
    assert!(matches!(t.blocker(vote), Some(Why::RequestClosed | Why::RequestUnknown)));
}

/// The text of a reply may be the last thing to arrive.
#[test]
fn an_event_waits_for_a_reply_that_is_not_here() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    t.run(8);
    let d = t.draft_on("b", 1, "hello", &[&e]);
    let until = t.w.now + 5 * RETENTION;
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], until))));
    t.pause(RETENTION + 100);
    t.pause(RETENTION + 100);
    for name in ABC {
        assert_eq!(t.closed(name, &id), Some(ClosedKind::Answer), "{name}: nobody knows its end");
    }
    t.pause(5 * RETENTION);
    t.pause(RETENTION);
    assert_eq!(t.tomb("a", &id), Some(End::Event(ClosedKind::Answer)), "not for ever");
}

/// Two cards on one bot: the one that passes says which secret is right.
#[test]
fn the_applied_bot_names_its_secret() {
    let mut t = Town::new();
    let raws = [[21; 32], [22; 32]];
    let bots = raws.map(|raw| BotSet {
        bot: SECOND.into(),
        account: "1002".into(),
        context: context_commitment(&raw),
        ..t.bot()
    });
    let root = molt_core::ext_store::bots::bot_root(SECOND);
    for (i, raw) in (0..).zip(raws) {
        t.w.card("a", 90 + i, &val(ConsulateOp::BotSet(bots[usize::try_from(i).expect("small")].clone())));
        let mut s = BotSecret { bot: SECOND.into(), secret: MemberSecret(hex::encode(raw)), by: "a".into(), at: T0 + i, sig: String::new() };
        s.sig = t.w.sign("a", &s.signed_bytes(&t.w.rid()));
        t.put("a", vec![BotRecord::Secret(s)]).expect("kept");
    }
    t.pause(RETENTION + 100);
    assert_eq!(t.records("a", &root).len(), 2, "both votes are open");
    t.w.commit(val(ConsulateOp::BotSet(bots[1].clone())));
    let of = |t: &mut Town| t.w.st("a").with_ext::<Bots, _>(|st, o| st.bots_secret(o, SECOND)).flatten().map(|s| *s);
    assert_eq!(of(&mut t), Some(raws[1]), "at once");
    t.w.finalize();
    t.run(62);
    assert_eq!(t.records("a", &root).len(), 1);
    assert_eq!(of(&mut t), Some(raws[1]));
}

/// A root whose last record went leaves nothing: no row, no room taken.
#[test]
fn the_last_hold_takes_its_root_with_it() {
    let mut t = Town::new();
    let (rows, load) = (t.open("a").shelf.rows(), t.open("a").shelf.total());
    let h = t.hold("b", 1, (t.w.now, t.w.now + 1_000), false);
    t.put("a", vec![h]).expect("kept");
    let root = customer_root(&person(1));
    assert!(t.open("a").shelf.rows().len() > rows.len() && t.open("a").shelf.total() != load);
    t.change(1, CustomerState::Ended);
    t.w.finalize();
    t.run(62);
    assert!(t.life("a", &root).is_none() && t.tomb("a", &root).is_none());
    assert_eq!((t.open("a").shelf.rows(), t.open("a").shelf.total()), (rows, load));
}

/// The key that discards a message runs the bot it was written to.
#[test]
fn another_bots_key_discards_nothing_here() {
    let mut t = Town::new();
    let other = ConsulateKey::draw().expect("random");
    t.w.commit(key_set(&other));
    let machine = Machine { key: other.id().to_string(), pk: derive_identity_key(&[4; 32], "machine").1 };
    let bot = BotSet { bot: SECOND.into(), account: "1002".into(), machine: Some(machine), ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    t.run(2);
    let discard = discard(&t.w, &id);
    let mut wrong = discard.clone();
    wrong["key"] = json!(other.id());
    assert_eq!(t.blocker(wrong), Some(Why::RequestUnknown));
    assert_eq!(t.blocker(discard), None);
}

/// A seat that never had the texts is not held up for good by replies nobody
/// will deliver any more.
#[test]
fn replies_long_over_hold_no_new_one_back() {
    let mut t = Town::new();
    let d = t.write("new", &[]);
    let vote = val(ConsulateOp::Reply(t.reply(&d, &[], NEVER)));
    let clean = t.w.st("a").chain.consulate.group.clone();
    let now = t.w.now;
    for (customer, until, waits) in [
        (person(1), now - 100, true),
        (person(1), now - RETENTION - 100, false),
        ("00000000000000ff".into(), NEVER, false),
    ] {
        let more = (0..32).map(|n| {
            let r = Reply { customer: customer.clone(), gen: 1, version: format!("{n:064x}"), closes: vec![], until, after: vec![] };
            (1_000 + n, val(ConsulateOp::Reply(r)))
        });
        let group = &mut t.w.st("a").chain.consulate.group;
        group.clone_from(&clean);
        group.extend(more);
        // the group was changed behind the chain's back
        t.w.st("a").bots_ground.take();
        assert_eq!(t.blocker(vote.clone()).is_some(), waits, "{customer} {until}");
    }
}

/// 256 newer replies later the chain names the first no more; the store does.
#[test]
fn an_event_the_chain_forgot_gets_no_second_reply() {
    let mut t = Town::new();
    t.admit(2);
    let (e, first) = t.answered(1, "first");
    let id = e.event.said.id();
    let second = t.write("second", &[&e]);
    t.w.commit(val(ConsulateOp::Reply(t.reply(&first, &[&e], NEVER))));
    t.run(3);
    t.reports("a", &first.version, vec![begun(1), accepted(0)]);
    let gen = t.set(2).gen;
    for n in 0..u64::try_from(REPLIES_KEPT).expect("small") {
        let r = Reply { customer: person(2), gen, version: format!("{n:064x}"), closes: vec![], until: 1, after: vec![] };
        t.w.commit(val(ConsulateOp::Reply(r)));
    }
    let group = &t.w.st("a").chain.consulate.group;
    assert!(molt_core::consulate::bots::closed_event(group, &id).is_none(), "forgotten");
    let vote = val(ConsulateOp::Reply(t.reply(&second, &[&e], NEVER)));
    for _ in 0..2 {
        t.run(62);
        assert_eq!(t.blocker(vote.clone()), Some(Why::RequestClosed));
        assert_eq!(t.blocker(discard(&t.w, &id)), Some(Why::RequestClosed));
        for name in ABC {
            assert_eq!(t.closed(name, &id), Some(ClosedKind::Answer), "{name}");
        }
        t.restart("a");
    }
    // who lost the store learns it from what the others say of a final end
    t.w.finalize();
    t.run(62);
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    t.run(200);
    assert_eq!(t.closed("c", &id), Some(ClosedKind::Answer));
}

/// What the chain vouches for no more stays on the account that paid for it,
/// so a branch that went takes no room from anybody else, and one retention
/// period later it is gone.
#[test]
fn what_is_put_aside_is_still_paid_for() {
    let mut t = Town::new();
    let payer = format!("\0{BOT}");
    let without = t.w.b.clone();
    let before = ["a", "b"].map(|n| t.open(n).shelf.load_of(&payer).roots);
    t.admit(2);
    let ids: Vec<String> = (1..=3).map(|m| {
        let e = t.event(2, m, "one");
        t.take_in("a", &e)
    }).collect();
    t.run(5);
    for s in &mut t.w.seats {
        s.st.adopt_chain(without.blocks.clone());
    }
    t.w.b = without;
    for _ in 0..3 {
        t.w.commit(key_set(&ConsulateKey::draw().expect("random")));
    }
    t.run(62);
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        assert!(ids.iter().all(|id| t.life(name, id).is_some_and(|l| l.aside.is_some())), "{name}");
        assert_eq!(t.open(name).shelf.load_of(&payer).roots, before[i] + 3, "{name}");
    }
    let one = t.event(1, 1, "one");
    let shelf = &mut t.open("a").shelf;
    let mut more = |payer: &str, n: u64| {
        let mut e = one.clone();
        e.event.said.provider_event = format!("m:{payer:?}{n}");
        shelf.open_paid(BotRecord::Event(e), payer, payer, 0, false).is_ok()
    };
    let taken = (0..ROOTS_MAX).take_while(|n| more(&payer, *n)).count();
    assert!(more("c", 0), "a member has room");
    let all = t.open("a").shelf.load_of(&payer).roots;
    assert_eq!(all, before[0] + 3 + u64::try_from(taken).expect("fits"));
    assert!(all <= ROOTS_MAX / 2, "{all}");
    t.skip(RETENTION + 100);
    t.run(62);
    assert!(ids.iter().all(|id| t.life("b", id).is_none() && t.tomb("b", id).is_none()));
    assert_eq!(t.open("b").shelf.load_of(&payer).roots, before[1]);
}
