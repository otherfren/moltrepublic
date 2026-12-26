use super::super::bridge::{context_commitment, customer_id};
use super::super::{check, check_group, fold, verdict, Effect, KeyLimits, KeySet};
use super::*;
use serde_json::json;

type Owned = Vec<(u64, Value)>;

fn hx(n: u64, width: usize) -> String {
    format!("{n:0width$x}")
}

fn val(op: ConsulateOp) -> Value {
    serde_json::to_value(op).expect("payload")
}

fn key_set(k: u64) -> Value {
    val(ConsulateOp::KeySet(KeySet {
        key: hx(k, 16),
        rev: 1,
        gen: 1,
        pk: hx(k, 64),
        past: vec![],
        overlap_secs: 0,
        desc: String::new(),
        limits: KeyLimits::default(),
    }))
}

fn revoke(k: u64) -> Value {
    json!({ "op": "key_revoke", "key": hx(k, 16) })
}

fn discard(event: &str) -> Value {
    json!({ "op": "discard", "request": event, "key": hx(1, 16) })
}

fn machine(key: u64, pk: u64) -> Option<Machine> {
    Some(Machine { key: hx(key, 16), pk: hx(pk, 64) })
}

fn new_bot(b: u64) -> BotSet {
    BotSet {
        bot: hx(b, 16),
        rev: 1,
        provider: "telegram".into(),
        account: (1_000 + b).to_string(),
        context: context_commitment(&[7; 32]),
        name: "Help".into(),
        state: BotState::On,
        machine: machine(1, 0x100 + b),
        past: vec![],
    }
}

fn after(cur: &BotSet, state: BotState, machine: Option<Machine>) -> BotSet {
    BotSet { rev: cur.rev + 1, state, past: cur.past_with(machine.as_ref()), machine, ..cur.clone() }
}

fn bot(b: &BotSet) -> Value {
    val(ConsulateOp::BotSet(b.clone()))
}

fn invite(i: u64, b: u64) -> Value {
    let limits = CustomerLimits { open: Some(3), ..CustomerLimits::default() };
    let (invite, bot, code) = (hx(i, 16), hx(b, 16), hx(0xc0de_0000 + i, 64));
    val(ConsulateOp::InviteSet(InviteSet { invite, bot, code, until: 1_800_000_000, second_vote: false, limits }))
}

fn invite_end(i: u64) -> Value {
    val(ConsulateOp::InviteEnd(InviteEnd { invite: hx(i, 16) }))
}

fn set(c: &CustomerSet) -> Value {
    val(ConsulateOp::CustomerSet(c.clone()))
}

fn turned(cur: &CustomerSet, state: CustomerState) -> CustomerSet {
    let back = cur.state != CustomerState::Active && state == CustomerState::Active;
    CustomerSet { rev: cur.rev + 1, gen: cur.gen + u32::from(back), state, ..cur.clone() }
}

fn import(i: u64, b: u64, count: u32) -> Value {
    val(ConsulateOp::ImportSet(ImportSet { import: hx(i, 16), bot: hx(b, 16), digest: hx(i, 64), count }))
}

fn part(i: u64, b: u64, part: u32, who: &[(String, ImportState)]) -> Value {
    let customers = who.iter().map(|(c, state)| Imported { customer: c.clone(), state: *state }).collect();
    val(ConsulateOp::ImportAdmit(ImportAdmit { import: hx(i, 16), bot: hx(b, 16), part, customers }))
}

fn reply(c: &str, gen: u32, version: u64, events: &[&str]) -> Value {
    let closes = events.iter().map(|e| Closes { event: (*e).to_string(), digest: hx(9, 64) }).collect();
    val(ConsulateOp::Reply(Reply {
        customer: c.to_string(),
        gen,
        version: hx(version, 64),
        closes,
        until: 1_800_000_000,
        after: vec![],
    }))
}

const TOOK: Effect = Effect::Took;

fn void(why: VoidReason) -> Effect {
    Effect::Void(why)
}

/// Folds with the next id; a void one leaves the list as it was, and every
/// state is one a cut may carry.
fn step(l: &mut Owned, p: &Value) -> Effect {
    let before = l.clone();
    let id = l.iter().map(|(i, _)| *i).max().unwrap_or(0) + 1;
    assert!(is_bot_op(p) || !matches!(text(p, "op"), "bot_set" | "reply"));
    let seen = verdict(l, p).expect("a good shape");
    let e = fold(l, id, p).expect("a good shape");
    assert_eq!(e, seen, "the verdict is the fold's");
    if e != TOOK {
        assert_eq!(*l, before);
    }
    check_group(l).expect("an honest group");
    e
}

/// A key 1, a bot 1 it runs.
fn with_bot() -> Owned {
    let mut l = Owned::new();
    assert_eq!(step(&mut l, &key_set(1)), TOOK);
    assert_eq!(step(&mut l, &bot(&new_bot(1))), TOOK);
    l
}

fn ctx(n: u64) -> String {
    hx(n, 64)
}

/// Opens invitation `i` and admits context `c` by it.
fn admit_by(l: &mut Owned, i: u64, c: u64) -> CustomerSet {
    assert_eq!(step(l, &invite(i, 1)), TOOK);
    let a = admission(l, &hx(i, 16), &ctx(c)).expect("the one admission");
    assert_eq!(step(l, &set(&a)), TOOK);
    a
}

fn count(l: &Owned, op: &str) -> usize {
    l.iter().filter(|(_, p)| p["op"] == op).count()
}

// --- the shape ------------------------------------------------------------------

fn samples() -> Vec<Value> {
    let c = CustomerSet {
        customer: hx(5, 16),
        bot: hx(1, 16),
        rev: 1,
        gen: 1,
        state: CustomerState::Active,
        limits: CustomerLimits { open: Some(3), ..CustomerLimits::default() },
        invite: Some(hx(2, 16)),
    };
    let mut r = reply(&hx(5, 16), 1, 6, &[&hx(7, 64)]);
    r["after"] = json!([hx(8, 64)]);
    vec![
        bot(&after(&new_bot(1), BotState::Paused, None)),
        bot(&new_bot(1)),
        invite(2, 1),
        invite_end(2),
        set(&c),
        import(3, 1, 65),
        part(3, 1, 1, &[(hx(5, 16), ImportState::Blocked)]),
        r,
    ]
}

/// The payloads members sign, as text.
/// The account of Teams or email has one spelling; of others any id goes.
#[test]
fn an_account_has_one_spelling() {
    let id = "0a1b2c3d-0000-4000-8000-000000000001";
    for (provider, account, ok) in [
        ("teams", format!("{id}/{id}"), true),
        ("teams", format!("{id}/{}", id.to_uppercase()), false),
        ("teams", id.to_string(), false),
        ("email", "help@dao.example".to_string(), true),
        ("email", "Help@dao.example".to_string(), false),
        ("email", "help".to_string(), false),
        ("other", "Help".to_string(), true),
    ] {
        assert_eq!(check_account(provider, &account).is_ok(), ok, "{provider} {account}");
    }
}

#[test]
fn payload_bytes_are_pinned() {
    let z = |n: usize| "0".repeat(n);
    let want = [
        format!(
            "{{\"account\":\"1001\",\"bot\":\"{z15}1\",\"context\":\"{ctx}\",\"machine\":null,\"name\":\"Help\",\"op\":\"bot_set\",\
             \"past\":[\"{z61}101\"],\"provider\":\"telegram\",\"rev\":2,\"state\":\"paused\"}}",
            z15 = z(15),
            z61 = z(61),
            ctx = context_commitment(&[7; 32])
        ),
        format!(
            "{{\"account\":\"1001\",\"bot\":\"{z15}1\",\"context\":\"{ctx}\",\"machine\":{{\"key\":\"{z15}1\",\"pk\":\"{z61}101\"}},\
             \"name\":\"Help\",\"op\":\"bot_set\",\"past\":[],\"provider\":\"telegram\",\"rev\":1,\"state\":\"on\"}}",
            z15 = z(15),
            z61 = z(61),
            ctx = context_commitment(&[7; 32])
        ),
        format!(
            "{{\"bot\":\"{z15}1\",\"code\":\"{z56}c0de0002\",\"invite\":\"{z15}2\",\"limits\":{{\"bytes\":null,\"open\":3,\
             \"per_hour\":null,\"per_min\":null}},\"op\":\"invite_set\",\"second_vote\":false,\"until\":1800000000}}",
            z15 = z(15),
            z56 = z(56)
        ),
        format!("{{\"invite\":\"{}2\",\"op\":\"invite_end\"}}", z(15)),
        format!(
            "{{\"bot\":\"{z15}1\",\"customer\":\"{z15}5\",\"gen\":1,\"invite\":\"{z15}2\",\"limits\":{{\"bytes\":null,\"open\":3,\
             \"per_hour\":null,\"per_min\":null}},\"op\":\"customer_set\",\"rev\":1,\"state\":\"active\"}}",
            z15 = z(15)
        ),
        format!(
            "{{\"bot\":\"{z15}1\",\"count\":65,\"digest\":\"{z63}3\",\"import\":\"{z15}3\",\"op\":\"import_set\"}}",
            z15 = z(15),
            z63 = z(63)
        ),
        format!(
            "{{\"bot\":\"{z15}1\",\"customers\":[{{\"customer\":\"{z15}5\",\"state\":\"blocked\"}}],\"import\":\"{z15}3\",\
             \"op\":\"import_admit\",\"part\":1}}",
            z15 = z(15)
        ),
        format!(
            "{{\"after\":[\"{z63}8\"],\"closes\":[{{\"digest\":\"{z63}9\",\"event\":\"{z63}7\"}}],\"customer\":\"{z15}5\",\"gen\":1,\
             \"op\":\"reply\",\"until\":1800000000,\"version\":\"{z63}6\"}}",
            z15 = z(15),
            z63 = z(63)
        ),
    ];
    for (p, want) in samples().iter().zip(want) {
        assert_eq!(p.to_string(), want);
        assert_eq!(val(check(p).expect("good")), *p);
        assert!(is_bot_op(p));
    }
    assert!(!is_bot_op(&key_set(1)) && !is_bot_op(&discard(&hx(1, 64))));
}

#[test]
fn every_field_is_needed_and_no_other_is_taken() {
    fn each(v: &Value, at: &str, root: &Value) {
        let Some(o) = v.as_object() else {
            if let Some(a) = v.as_array() {
                a.iter().enumerate().for_each(|(i, v)| each(v, &format!("{at}/{i}"), root));
            }
            return;
        };
        for (f, inner) in o {
            let mut less = root.clone();
            less.pointer_mut(at).and_then(Value::as_object_mut).expect("object").remove(f);
            assert!(check(&less).is_err(), "{root} without {at}/{f}");
            each(inner, &format!("{at}/{f}"), root);
        }
        let mut more = root.clone();
        more.pointer_mut(at).and_then(Value::as_object_mut).expect("object").insert("x".into(), Value::Null);
        assert!(check(&more).is_err(), "{root} with {at}/x");
    }
    for p in samples() {
        check(&p).expect("good");
        each(&p, "", &p);
    }
}

#[test]
fn a_bad_shape_is_rejected() {
    let s = samples();
    let with = |p: &Value, path: &str, v: Value| {
        let mut p = p.clone();
        *p.pointer_mut(path).expect("the path exists") = v;
        p
    };
    let (b, i, c, m, a, r) = (&s[1], &s[2], &s[4], &s[5], &s[6], &s[7]);
    let many = |n: u64, w: usize| (1..=n).map(|x| hx(0x5000 + x, w)).collect::<Vec<_>>();
    let imported = |n| many(n, 16).into_iter().map(|c| json!({ "customer": c, "state": "active" })).collect::<Vec<_>>();
    let closes = |n| many(n, 64).into_iter().map(|e| json!({ "event": e, "digest": hx(1, 64) })).collect::<Vec<_>>();
    let bad = [
        with(b, "/bot", json!("00000000000000AB")),
        with(b, "/rev", json!(0)),
        with(b, "/rev", json!(1.0)),
        with(b, "/provider", json!("Telegram")),
        with(b, "/provider", json!("")),
        with(b, "/account", json!("01001")),
        with(b, "/account", json!("@help")),
        with(b, "/account", json!("")),
        with(b, "/context", json!(hx(1, 16))),
        with(b, "/name", json!("")),
        with(b, "/name", json!(" a")),
        with(b, "/name", json!("a\nb")),
        with(b, "/name", json!("a\u{202e}b")),
        with(b, "/name", json!("é".repeat(33))),
        with(b, "/state", json!("off")),
        with(b, "/past", json!([hx(0x101, 64)])),
        with(b, "/past", json!([hx(1, 64), hx(1, 64)])),
        with(b, "/past", json!(many(32, 64))),
        with(i, "/until", json!(0)),
        with(i, "/until", json!(253_402_300_800u64)),
        with(i, "/second_vote", json!(0)),
        with(i, "/limits/open", json!(101)),
        with(i, "/limits/bytes", json!(1)),
        with(c, "/gen", json!(0)),
        with(c, "/state", json!("on")),
        with(c, "/invite", json!("")),
        with(m, "/count", json!(0)),
        with(m, "/count", json!(1_025)),
        with(a, "/customers", json!([])),
        with(a, "/customers", json!(imported(65))),
        with(a, "/customers", json!([{ "customer": hx(5, 16), "state": "active" }, { "customer": hx(5, 16), "state": "blocked" }])),
        with(a, "/customers/0/state", json!("ended")),
        with(r, "/version", json!(hx(8, 64))),
        with(r, "/until", json!(0)),
        with(r, "/closes", json!(closes(33))),
        with(r, "/closes", json!([{ "event": hx(1, 64), "digest": hx(1, 64) }, { "event": hx(1, 64), "digest": hx(2, 64) }])),
        with(r, "/after", json!(many(33, 64))),
        with(r, "/after", json!([hx(1, 64), hx(1, 64)])),
    ];
    for p in &bad {
        assert!(check(p).is_err(), "{p}");
    }
    let good = [
        with(b, "/past", json!(many(31, 64))),
        with(b, "/name", json!("é".repeat(32))),
        with(&with(b, "/provider", json!("other-1")), "/account", json!("@help:one")),
        with(a, "/customers", json!(imported(64))),
        with(r, "/closes", json!([])),
        with(r, "/closes", json!(closes(32))),
    ];
    for p in &good {
        check(p).unwrap_or_else(|e| panic!("{e}: {p}"));
    }
}

// --- bots -----------------------------------------------------------------------

#[test]
fn a_bot_keeps_what_never_changes() {
    let mut l = with_bot();
    let cur = new_bot(1);
    let next = after(&cur, BotState::Paused, cur.machine.clone());
    for (change, why) in [
        (BotSet { rev: 3, ..next.clone() }, VoidReason::Stale),
        (BotSet { rev: 1, ..next.clone() }, VoidReason::Stale),
        (BotSet { account: "5".into(), ..next.clone() }, VoidReason::BotChange),
        (BotSet { provider: "other".into(), ..next.clone() }, VoidReason::BotChange),
        (BotSet { context: hx(1, 64), ..next.clone() }, VoidReason::BotChange),
        (BotSet { past: vec![hx(3, 64)], ..next.clone() }, VoidReason::BotChange),
        (BotSet { machine: machine(1, 9), ..next.clone() }, VoidReason::BotChange),
    ] {
        assert_eq!(step(&mut l, &bot(&change)), void(why), "{change:?}");
    }
    let named = BotSet { name: "Other".into(), ..next };
    assert_eq!(step(&mut l, &bot(&named)), TOOK);
    assert_eq!(bots(&l), [named]);
    let twin = BotSet { account: new_bot(1).account, ..new_bot(2) };
    assert_eq!(step(&mut l, &bot(&twin)), void(VoidReason::AccountTaken));
    for first in [BotSet { rev: 2, ..new_bot(2) }, BotSet { past: vec![hx(9, 64)], ..new_bot(2) }, BotSet { state: BotState::Ended, ..new_bot(2) }] {
        assert_eq!(step(&mut l, &bot(&first)), void(VoidReason::BotChange));
    }
}

/// Whoever ran the bot stays known, also after a pause without a machine
/// and a return.
#[test]
fn every_machine_key_stays_on_the_record() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &key_set(2)), TOOK);
    let one = new_bot(1);
    let none = after(&one, BotState::On, None);
    let back = after(&none, BotState::On, one.machine.clone());
    let two = after(&back, BotState::On, machine(2, 7));
    let again = after(&two, BotState::On, machine(1, 0x101));
    assert_eq!((none.past.len(), back.past.len()), (1, 0));
    assert_eq!((two.past.clone(), again.past.clone()), (vec![hx(0x101, 64)], vec![hx(7, 64)]));
    for b in [&none, &back, &two, &again] {
        assert_eq!(step(&mut l, &bot(b)), TOOK);
    }
    assert!(again.had_machine(&hx(7, 64)) && again.had_machine(&hx(0x101, 64)) && !again.had_machine(&hx(8, 64)));
    let mut cur = again;
    assert_eq!(machines_left(&l).len(), 3, "each time one left");
    for n in 3..=30 {
        assert_eq!(step(&mut l, &key_set(n)), TOOK);
        cur = after(&cur, BotState::On, machine(n, 0x900 + n));
        assert_eq!(step(&mut l, &bot(&cur)), TOOK);
    }
    check_group(&l).expect("a fold made it");
    assert_eq!(step(&mut l, &key_set(40)), TOOK);
    for m in [machine(40, 0x999), machine(2, 7), None] {
        assert_eq!(step(&mut l, &bot(&after(&cur, BotState::On, m))), void(VoidReason::TooManyMachines));
    }
    let short = BotSet { past: cur.past.clone(), ..after(&cur, BotState::On, machine(40, 0x999)) };
    assert_eq!(step(&mut l, &bot(&short)), void(VoidReason::BotChange), "none is left out for it");
    let paused = after(&cur, BotState::Paused, cur.machine.clone());
    assert_eq!(step(&mut l, &bot(&paused)), TOOK, "it can still be stopped");
    assert_eq!(step(&mut l, &bot(&after(&paused, BotState::Ended, None))), TOOK);
    assert!(machines_left(&l).is_empty(), "nothing of an ended bot is needed");
}

/// Whoever had the machine before has its API key: also without a machine in
/// between, and also of one long gone.
#[test]
fn another_machine_needs_another_api_key() {
    let mut l = with_bot();
    for k in 2..=3 {
        assert_eq!(step(&mut l, &key_set(k)), TOOK);
    }
    let one = new_bot(1);
    let used = void(VoidReason::MachineKeyUsed);
    assert_eq!(step(&mut l, &bot(&after(&one, BotState::On, machine(1, 7)))), used);
    let none = after(&one, BotState::On, None);
    assert_eq!(step(&mut l, &bot(&none)), TOOK);
    assert_eq!(step(&mut l, &bot(&after(&none, BotState::On, machine(1, 7)))), used);
    let two = after(&none, BotState::On, machine(2, 7));
    let same = after(&two, BotState::On, machine(3, 7));
    for b in [&two, &same] {
        assert_eq!(step(&mut l, &bot(b)), TOOK, "the same machine may get another key");
    }
    for k in [1, 2, 3] {
        assert_eq!(step(&mut l, &bot(&after(&same, BotState::On, machine(k, 8)))), used);
    }
    assert_eq!(step(&mut l, &bot(&after(&same, BotState::On, one.machine.clone()))), TOOK, "the first with its own");
    check_group(&l).expect("a fold made it");
}

/// What was decided after a machine left stands behind its entry, also after
/// other votes on the bot.
#[test]
fn the_order_tells_when_a_machine_left() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &key_set(2)), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[])), TOOK);
    let one = new_bot(1);
    let two = after(&one, BotState::On, machine(2, 7));
    assert_eq!(step(&mut l, &bot(&two)), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 2, &[])), TOOK);
    assert_eq!(step(&mut l, &bot(&after(&two, BotState::Paused, two.machine.clone()))), TOOK);
    let left = machines_left(&l);
    let [(at, _, m)] = left.as_slice() else { panic!("one: {left:?}") };
    assert_eq!(Some(&m.pk), one.machine.as_ref().map(|m| &m.pk));
    let place = |v: u64| l.iter().position(|(_, p)| p["version"] == hx(v, 64)).expect("there");
    assert!(place(1) < *at && *at < place(2));
}

#[test]
fn a_machine_needs_an_active_key_only_when_it_is_named() {
    let mut l = with_bot();
    let one = new_bot(1);
    assert_eq!(step(&mut l, &bot(&after(&one, BotState::On, machine(3, 5)))), void(VoidReason::UnknownKey));
    assert_eq!(step(&mut l, &revoke(1)), TOOK);
    assert_eq!(step(&mut l, &bot(&new_bot(2))), void(VoidReason::Revoked));
    let paused = after(&one, BotState::Paused, one.machine.clone());
    assert_eq!(step(&mut l, &bot(&paused)), TOOK, "its key is gone, it can still be stopped");
    let gone = after(&paused, BotState::Ended, None);
    assert_eq!(step(&mut l, &bot(&gone)), TOOK);
    assert_eq!(step(&mut l, &bot(&after(&gone, BotState::On, None))), void(VoidReason::BotEnded));
}

/// A bridge's key asks for nothing and gets no message; its events can be
/// discarded.
#[test]
fn a_bridge_key_is_no_clients_key() {
    let mut l = with_bot();
    let vote = |op: &str| json!({ "op": op, "request": hx(3, 64), "key": hx(1, 16), "version": hx(4, 64) });
    let message = json!({ "op": "message", "id": hx(3, 64), "key": hx(1, 16) });
    for p in [vote("answer"), vote("approach"), message.clone()] {
        assert_eq!(step(&mut l, &p), void(VoidReason::BridgeKey));
    }
    assert_eq!(bots_of_key(&l, &hx(1, 16)).len(), 1);
    assert_eq!(step(&mut l, &discard(&hx(3, 64))), TOOK);
    let one = new_bot(1);
    assert_eq!(step(&mut l, &bot(&after(&one, BotState::On, None))), TOOK);
    assert!(bots_of_key(&l, &hx(1, 16)).is_empty());
    assert_eq!(step(&mut l, &message), TOOK);
}

/// Nothing of an ended bot is needed again but its own record.
#[test]
fn an_ended_bot_takes_its_customers_along() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &invite(2, 1)), TOOK);
    assert_eq!(step(&mut l, &import(3, 1, 65)), TOOK);
    assert_eq!(step(&mut l, &part(3, 1, 1, &[(hx(0xaa, 16), ImportState::Active)])), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[])), TOOK);
    let one = new_bot(1);
    assert_eq!(step(&mut l, &bot(&after(&one, BotState::Ended, one.machine.clone()))), TOOK);
    assert_eq!(l.iter().map(|(_, p)| text(p, "op")).collect::<Vec<_>>(), ["key_set", "invite_closed", "reply", "bot_set", "invite_closed"]);
    assert_eq!(invite_fate(&l, &hx(2, 16)), InviteFate::Ended, "the open one ended with it");
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 2, &[])), void(VoidReason::UnknownCustomer));
    assert_eq!(step(&mut l, &set(&turned(&a, CustomerState::Blocked))), void(VoidReason::BotEnded));
    assert_eq!(step(&mut l, &invite(4, 1)), void(VoidReason::BotEnded));
    assert_eq!(step(&mut l, &import(5, 1, 1)), void(VoidReason::BotEnded));
    let successor = BotSet { account: one.account, ..new_bot(2) };
    assert_eq!(step(&mut l, &bot(&successor)), TOOK, "the account is free again");
}

// --- invitations and customers -----------------------------------------------------

/// Two doors redeem one code: the second admission is void.
#[test]
fn one_code_lets_one_person_in() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &invite(1, 1)), TOOK);
    let (a, b) = (admission(&l, &hx(1, 16), &ctx(1)).expect("one"), admission(&l, &hx(1, 16), &ctx(2)).expect("other"));
    assert_eq!(step(&mut l, &set(&a)), TOOK);
    assert_eq!(step(&mut l, &set(&b)), void(VoidReason::InviteUsed));
    assert_eq!(step(&mut l, &set(&a)), void(VoidReason::Stale), "the same once more");
    assert_eq!(invite_fate(&l, &hx(1, 16)), InviteFate::Used(a.customer.clone()));
    assert_eq!(admission(&l, &hx(1, 16), &ctx(2)), Err(VoidReason::InviteUsed));
    // also after later changes of the customer
    assert_eq!(step(&mut l, &set(&turned(&a, CustomerState::Blocked))), TOOK);
    assert_eq!(invite_fate(&l, &hx(1, 16)), InviteFate::Used(a.customer));
    assert_eq!(step(&mut l, &invite(1, 1)), void(VoidReason::InviteKnown));
}

/// A used or ended code opens nothing again, also not under another id, and
/// also not once its customer came back by another invitation.
#[test]
fn a_code_serves_one_invitation() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    let again = |i: u64, of: u64| {
        let mut p = invite(i, 1);
        p["code"] = invite(of, 1)["code"].clone();
        p
    };
    assert_eq!(step(&mut l, &again(9, 1)), void(VoidReason::InviteKnown));
    assert_eq!(step(&mut l, &set(&turned(&a, CustomerState::Ended))), TOOK);
    admit_by(&mut l, 2, 1);
    for p in [again(9, 1), invite(1, 1), again(1, 9)] {
        assert_eq!(step(&mut l, &p), void(VoidReason::InviteKnown), "{p}");
    }
    assert_eq!(invite_fate(&l, &hx(1, 16)), InviteFate::Used(a.customer));
    // 64 closed later push it out
    for i in 10..=73 {
        assert_eq!(step(&mut l, &invite(i, 1)), TOOK);
        assert_eq!(step(&mut l, &invite_end(i)), TOOK);
    }
    assert_eq!(count(&l, "invite_closed"), INVITES_CLOSED_KEPT);
    assert_eq!(invite_fate(&l, &hx(1, 16)), InviteFate::Unknown);
    assert_eq!(step(&mut l, &invite(2, 1)), void(VoidReason::InviteKnown), "the customer still names it");
    assert_eq!(step(&mut l, &again(9, 1)), TOOK, "the bound of the promise");
}

/// One chat, two invitations: it stays one customer, and the second one
/// waits for somebody else.
#[test]
fn a_second_invitation_changes_no_customer() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &invite(2, 1)), TOOK);
    assert_eq!(admission(&l, &hx(2, 16), &ctx(1)), Err(VoidReason::CustomerActive));
    let forced = CustomerSet { rev: 2, gen: 2, invite: Some(hx(2, 16)), ..a.clone() };
    assert_eq!(step(&mut l, &set(&forced)), void(VoidReason::CustomerActive));
    let blocked = turned(&a, CustomerState::Blocked);
    assert_eq!(step(&mut l, &set(&blocked)), TOOK);
    assert_eq!(admission(&l, &hx(2, 16), &ctx(1)), Err(VoidReason::CustomerBlocked));
    assert_eq!(step(&mut l, &set(&CustomerSet { rev: 3, ..forced })), void(VoidReason::CustomerBlocked));
    assert!(matches!(invite_fate(&l, &hx(2, 16)), InviteFate::Open(_)));
}

#[test]
fn only_the_one_admission_takes() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &bot(&new_bot(2))), TOOK);
    assert_eq!(step(&mut l, &invite(1, 1)), TOOK);
    let a = admission(&l, &hx(1, 16), &ctx(1)).expect("the one");
    let change = VoidReason::CustomerChange;
    for (c, why) in [
        (CustomerSet { rev: 2, ..a.clone() }, VoidReason::Stale),
        (CustomerSet { gen: 2, ..a.clone() }, change),
        (CustomerSet { state: CustomerState::Blocked, ..a.clone() }, change),
        (CustomerSet { limits: CustomerLimits::default(), ..a.clone() }, change),
        (CustomerSet { bot: hx(2, 16), ..a.clone() }, change),
        (CustomerSet { bot: hx(3, 16), ..a.clone() }, VoidReason::UnknownBot),
        (CustomerSet { invite: Some(hx(9, 16)), ..a.clone() }, VoidReason::UnknownInvite),
        (CustomerSet { invite: None, ..a.clone() }, VoidReason::UnknownCustomer),
    ] {
        assert_eq!(step(&mut l, &set(&c)), void(why), "{c:?}");
    }
    assert_eq!(step(&mut l, &set(&a)), TOOK);
}

#[test]
fn generations_end_with_active() {
    use CustomerState::{Active, Blocked, Ended};
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    let slower = CustomerSet { limits: CustomerLimits::default(), ..turned(&a, Active) };
    assert_eq!((slower.rev, slower.gen), (2, 1));
    assert_eq!(step(&mut l, &set(&slower)), TOOK);
    let blocked = turned(&slower, Blocked);
    assert_eq!(step(&mut l, &set(&blocked)), TOOK);
    let back = turned(&blocked, Active);
    assert_eq!(back.gen, 2);
    assert_eq!(step(&mut l, &set(&CustomerSet { gen: 1, ..back.clone() })), void(VoidReason::CustomerChange));
    assert_eq!(step(&mut l, &set(&CustomerSet { invite: None, ..back.clone() })), void(VoidReason::CustomerChange));
    assert_eq!(step(&mut l, &set(&back)), TOOK);
    let ended = turned(&back, Ended);
    assert_eq!(step(&mut l, &set(&ended)), TOOK);
    for s in [Active, Blocked] {
        assert_eq!(step(&mut l, &set(&turned(&ended, s))), void(VoidReason::CustomerEnded));
    }
    let again = admit_by(&mut l, 2, 1);
    assert_eq!((again.rev, again.gen, again.customer), (6, 3, a.customer));
    assert_eq!(customer_of_context(&l, &hx(1, 16), &ctx(1)).map(|(_, c)| c.gen), Some(3));
    assert_eq!(customer_of_context(&l, &hx(1, 16), &ctx(2)), None);
}

#[test]
fn an_ended_invitation_lets_nobody_in() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &invite(1, 1)), TOOK);
    let a = admission(&l, &hx(1, 16), &ctx(1)).expect("the one");
    let same_code = {
        let mut p = invite(2, 1);
        p["code"] = invite(1, 1)["code"].clone();
        p
    };
    assert_eq!(step(&mut l, &same_code), void(VoidReason::InviteKnown));
    assert_eq!(step(&mut l, &invite_end(1)), TOOK);
    assert_eq!(step(&mut l, &invite_end(1)), void(VoidReason::InviteEnded));
    assert_eq!(step(&mut l, &invite_end(2)), void(VoidReason::UnknownInvite));
    assert_eq!(step(&mut l, &set(&a)), void(VoidReason::InviteEnded));
    assert_eq!(step(&mut l, &invite(1, 1)), void(VoidReason::InviteKnown));
    assert_eq!(invite_fate(&l, &hx(1, 16)), InviteFate::Ended);
}

// --- imports --------------------------------------------------------------------

fn row(from: u64, n: u64, state: ImportState) -> Vec<(String, ImportState)> {
    (from..from + n).map(|c| (customer_id(&hx(1, 16), &ctx(c)), state)).collect()
}

/// Parts come in any order, each once and whole.
#[test]
fn an_import_takes_every_part_once() {
    use ImportState::{Active, Blocked};
    let mut l = with_bot();
    assert_eq!(step(&mut l, &import(5, 1, 66)), TOOK);
    let tail = row(200, 2, Blocked);
    assert_eq!(step(&mut l, &part(5, 1, 0, &tail)), void(VoidReason::ImportPart), "too short");
    assert_eq!(step(&mut l, &part(5, 1, 2, &tail)), void(VoidReason::ImportPart), "beyond the end");
    assert_eq!(step(&mut l, &part(6, 1, 1, &tail)), void(VoidReason::UnknownImport));
    assert_eq!(step(&mut l, &part(5, 1, 1, &tail)), TOOK);
    assert_eq!(step(&mut l, &part(5, 1, 1, &tail)), void(VoidReason::Decided));
    assert_eq!(open_import(&l, &hx(1, 16)).map(|(_, p)| p.len()), Some(1));
    assert_eq!(step(&mut l, &part(5, 1, 0, &row(1, 64, Blocked))), TOOK);
    assert_eq!(open_import(&l, &hx(1, 16)), None);
    assert_eq!(step(&mut l, &part(5, 1, 0, &row(1, 64, Active))), void(VoidReason::UnknownImport));
    assert_eq!((count(&l, "import_set"), count(&l, "import_part"), count(&l, "customer_set")), (0, 0, 66));
    let imported = customer_of(&l, &tail[0].0).expect("imported").1;
    assert_eq!((imported.rev, imported.gen, imported.state), (1, 1, CustomerState::Blocked));
    let back = turned(&imported, CustomerState::Active);
    assert_eq!((back.gen, back.invite.clone()), (2, None));
    assert_eq!(step(&mut l, &set(&back)), TOOK);
    assert_eq!(customers(&l).len(), 66);
}

/// A part speaks for nobody the DAO knows, so no record comes back later.
#[test]
fn a_part_with_a_known_customer_is_void() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &bot(&new_bot(2))), TOOK);
    let gone = turned(&admit_by(&mut l, 1, 1), CustomerState::Ended);
    assert_eq!(step(&mut l, &set(&gone)), TOOK);
    for b in [1, 2] {
        assert_eq!(step(&mut l, &import(b, b, 2)), TOOK);
        let p = part(b, b, 0, &row(1, 2, ImportState::Active));
        assert_eq!(step(&mut l, &p), void(VoidReason::CustomerKnown), "bot {b}");
    }
    let one = new_bot(1);
    assert_eq!(step(&mut l, &bot(&after(&one, BotState::Ended, None))), TOOK);
    assert_eq!(step(&mut l, &part(2, 2, 0, &row(1, 2, ImportState::Active))), TOOK, "that bot took its customers along");
}

#[test]
fn a_new_import_replaces_the_open_one() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &import(5, 1, 128)), TOOK);
    assert_eq!(step(&mut l, &part(5, 1, 0, &row(1, 64, ImportState::Active))), TOOK);
    assert_eq!(step(&mut l, &import(5, 1, 64)), void(VoidReason::ImportKnown));
    assert_eq!(step(&mut l, &import(6, 1, 64)), TOOK);
    assert_eq!(count(&l, "import_part"), 0);
    assert_eq!(step(&mut l, &part(5, 1, 1, &row(65, 64, ImportState::Active))), void(VoidReason::UnknownImport));
    assert_eq!(customers(&l).len(), 64, "who came in stays");
    assert_eq!(step(&mut l, &part(6, 1, 0, &row(64, 64, ImportState::Blocked))), void(VoidReason::CustomerKnown));
    assert_eq!(step(&mut l, &part(6, 1, 0, &row(65, 64, ImportState::Blocked))), TOOK);
    assert_eq!((customers(&l).len(), count(&l, "import_set")), (128, 0));
}

// --- replies ----------------------------------------------------------------------

#[test]
fn the_first_reply_closes_an_event() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    let (e, f, g) = (hx(0xe1, 64), hx(0xe2, 64), hx(0xe3, 64));
    assert_eq!(step(&mut l, &discard(&g)), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[&e])), TOOK);
    let mut other = reply(&a.customer, 1, 2, &[&f, &e]);
    other["closes"][1]["digest"] = json!(hx(8, 64));
    assert_eq!(step(&mut l, &other), void(VoidReason::Decided));
    let nine = hx(9, 64);
    assert_eq!(closed_event(&l, &e), Some((replies(&l)[0].0, nine.as_str())));
    assert_eq!(closed_event(&l, &f), None, "all or nothing");
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[&f])), void(VoidReason::Decided), "one version, one reply");
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 3, &[&g])), void(VoidReason::Decided), "discarded");
    assert_eq!(step(&mut l, &discard(&e)), void(VoidReason::Decided));
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 3, &[])), TOOK, "a message of the DAO's own");
    assert_eq!(replies(&l).iter().map(|(_, r)| r.version.clone()).collect::<Vec<_>>(), [hx(1, 64), hx(3, 64)]);
    assert_eq!(reply_of(&l, &hx(3, 64)).map(|(_, r)| r.closes.len()), Some(0));
}

/// An old generation after a block, a return and a new invitation.
#[test]
fn a_reply_needs_the_present_generation() {
    let over = void(VoidReason::GenerationOver);
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &reply(&hx(0xbad, 16), 1, 1, &[])), void(VoidReason::UnknownCustomer));
    let ahead = VoidReason::GenerationAhead;
    assert_eq!(step(&mut l, &reply(&a.customer, 2, 1, &[])), void(ahead));
    assert!(!ahead.is_lasting() && VoidReason::GenerationOver.is_lasting());
    let blocked = turned(&a, CustomerState::Blocked);
    assert_eq!(step(&mut l, &set(&blocked)), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[])), over);
    let back = turned(&blocked, CustomerState::Active);
    assert_eq!(step(&mut l, &set(&back)), TOOK);
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[])), over);
    assert_eq!(step(&mut l, &reply(&a.customer, 2, 1, &[])), TOOK);
    assert_eq!(step(&mut l, &set(&turned(&back, CustomerState::Ended))), TOOK);
    let again = admit_by(&mut l, 2, 1);
    assert_eq!(again.gen, 3);
    assert_eq!(step(&mut l, &reply(&a.customer, 2, 2, &[])), over);
}

#[test]
fn nothing_passes_while_the_consulate_is_off() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &invite(2, 1)), TOOK);
    let one = new_bot(1);
    assert_eq!(step(&mut l, &json!({ "op": "mode", "rev": 1, "value": "off", "off_rev": 1 })), TOOK);
    for p in [
        bot(&after(&one, BotState::Paused, None)),
        invite(3, 1),
        invite_end(2),
        set(&turned(&a, CustomerState::Blocked)),
        import(4, 1, 1),
        reply(&a.customer, 1, 1, &[]),
    ] {
        assert_eq!(step(&mut l, &p), void(VoidReason::Off), "{p}");
    }
}

// --- bounds -----------------------------------------------------------------------

#[test]
fn the_bounds_hold() {
    let mut l = with_bot();
    for b in 2..=16 {
        assert_eq!(step(&mut l, &bot(&new_bot(b))), TOOK);
    }
    assert_eq!(step(&mut l, &bot(&new_bot(17))), void(VoidReason::TooManyBots));
    let two = new_bot(2);
    assert_eq!(step(&mut l, &bot(&after(&two, BotState::Ended, None))), TOOK);
    assert_eq!(step(&mut l, &bot(&new_bot(17))), TOOK, "an ended one does not count");

    for i in 1..=64 {
        assert_eq!(step(&mut l, &invite(i, 1)), TOOK);
    }
    assert_eq!(step(&mut l, &invite(65, 1)), void(VoidReason::TooManyInvites));
    for i in 1..=64 {
        assert_eq!(step(&mut l, &invite_end(i)), TOOK);
    }
    assert_eq!(step(&mut l, &invite(65, 1)), TOOK);
    assert_eq!(step(&mut l, &invite_end(65)), TOOK);
    assert_eq!((count(&l, "invite_closed"), count(&l, "invite_end")), (INVITES_CLOSED_KEPT, 0));
    assert_eq!((invite_fate(&l, &hx(1, 16)), invite_fate(&l, &hx(2, 16))), (InviteFate::Unknown, InviteFate::Ended));
}

#[test]
fn a_full_house_takes_nobody() {
    let mut l = with_bot();
    assert_eq!(step(&mut l, &import(5, 1, 1_024)), TOOK);
    for p in 0..15 {
        assert_eq!(step(&mut l, &part(5, 1, p, &row(u64::from(p) * 64 + 2, 64, ImportState::Blocked))), TOOK);
    }
    let known = admit_by(&mut l, 1, 1);
    let last = part(5, 1, 15, &row(962, 64, ImportState::Blocked));
    assert_eq!(step(&mut l, &last), void(VoidReason::TooManyCustomers));
    assert_eq!(step(&mut l, &set(&turned(&known, CustomerState::Ended))), TOOK);
    assert_eq!(step(&mut l, &last), TOOK, "an ended one does not count");
    assert_eq!(step(&mut l, &invite(2, 1)), TOOK);
    let a = admission(&l, &hx(2, 16), &ctx(5_000)).expect("drafted");
    assert_eq!(step(&mut l, &set(&a)), void(VoidReason::TooManyCustomers));
    assert_eq!(customers(&l).len(), CUSTOMERS_MAX + 1, "but stays known");
}

/// Whoever ended before 2,048 others comes back as somebody new, and their
/// kept replies still pass in a cut.
#[test]
fn the_newest_ended_customers_stay() {
    let mut l = with_bot();
    let first = admit_by(&mut l, 1, 1);
    assert_eq!(step(&mut l, &reply(&first.customer, 1, 1, &[])), TOOK);
    let ended = |c: u64| {
        let customer = customer_id(&hx(1, 16), &ctx(c));
        CustomerSet { customer, rev: 2, state: CustomerState::Ended, limits: CustomerLimits::default(), invite: None, ..first.clone() }
    };
    assert_eq!(step(&mut l, &set(&turned(&first, CustomerState::Ended))), TOOK);
    for c in 2..=2_048 {
        l.push((c + 100, set(&ended(c))));
    }
    assert_eq!(step(&mut l, &import(5, 1, 1)), TOOK);
    assert_eq!(step(&mut l, &part(5, 1, 0, &row(3_000, 1, ImportState::Active))), TOOK);
    assert_eq!(customers(&l).len(), CUSTOMERS_ENDED_KEPT + 1);
    let last = customer_of(&l, &customer_id(&hx(1, 16), &ctx(3_000))).expect("there").1;
    assert_eq!(step(&mut l, &set(&turned(&last, CustomerState::Ended))), TOOK);
    assert_eq!(customers(&l).len(), CUSTOMERS_ENDED_KEPT);
    assert_eq!(customer_of(&l, &first.customer), None);
    let new = admit_by(&mut l, 2, 1);
    assert_eq!((new.rev, new.gen), (1, 1));
    // one that comes back later still tells that somebody was dropped
    let second = admit_by(&mut l, 3, 2);
    assert_eq!(second.gen, 2);
}

#[test]
fn the_newest_ended_bots_stay() {
    let mut l = with_bot();
    for b in 2..=34 {
        assert_eq!(step(&mut l, &bot(&new_bot(b))), TOOK);
        assert_eq!(step(&mut l, &bot(&after(&new_bot(b), BotState::Ended, None))), TOOK);
    }
    assert_eq!(bots(&l).len(), BOTS_ENDED_KEPT + 1);
    assert_eq!((bot_of(&l, &hx(2, 16)), bot_of(&l, &hx(3, 16)).is_some()), (None, true));
}

#[test]
fn the_newest_replies_stay() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    for v in 1..=256 {
        assert_eq!(next_pushed_out(&l), None);
        assert_eq!(step(&mut l, &reply(&a.customer, 1, v, &[&hx(0xe000 + v, 64)])), TOOK);
    }
    assert_eq!(next_pushed_out(&l).map(|(_, r)| r.version), Some(hx(1, 64)));
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 257, &[])), TOOK);
    assert_eq!(count(&l, "reply"), REPLIES_KEPT);
    assert_eq!((reply_of(&l, &hx(1, 64)), closed_event(&l, &hx(0xe001, 64))), (None, None));
    assert!(reply_of(&l, &hx(2, 64)).is_some());
    let again = reply(&a.customer, 1, 258, &[&hx(0xe001, 64)]);
    assert_eq!(step(&mut l, &again), TOOK, "beyond the kept ones the store decides");
}

// --- a served cut -------------------------------------------------------------------

#[test]
fn a_group_no_fold_makes_is_refused() {
    let mut l = with_bot();
    let a = admit_by(&mut l, 1, 1);
    for p in [invite(2, 1), invite(3, 1), invite_end(3), import(5, 1, 128), part(5, 1, 0, &row(2, 64, ImportState::Active))] {
        assert_eq!(step(&mut l, &p), TOOK);
    }
    assert_eq!(step(&mut l, &reply(&a.customer, 1, 1, &[&hx(0xe1, 64)])), TOOK);
    let plus = |p: Value| {
        let mut l = l.clone();
        l.push((99, p));
        check_group(&l)
    };
    let without = |op: &str| check_group(&l.iter().filter(|(_, p)| p["op"] != op).cloned().collect::<Owned>());
    let one = new_bot(1);
    let closed = |i: u64, code: u64, customer: Option<&String>| {
        json!({ "op": "invite_closed", "invite": hx(i, 16), "bot": hx(1, 16), "code": invite(code, 1)["code"], "customer": customer })
    };
    let done = |i: u64, b: u64, part: u32| json!({ "op": "import_part", "import": hx(i, 16), "bot": hx(b, 16), "part": part });
    let other = CustomerSet { customer: hx(0xcc, 16), invite: Some(hx(8, 16)), ..a.clone() };
    let bad = [
        ("a bot twice", bot(&after(&one, BotState::On, None))),
        ("an account twice", bot(&BotSet { account: one.account.clone(), ..new_bot(2) })),
        ("a key nobody set", bot(&BotSet { machine: machine(9, 9), ..new_bot(2) })),
        ("a history without changes", bot(&BotSet { past: vec![hx(9, 64)], ..new_bot(2) })),
        ("ended at once", bot(&BotSet { state: BotState::Ended, ..new_bot(2) })),
        ("an invitation twice", invite(2, 1)),
        ("ended and open", closed(2, 2, None)),
        ("a machine left that never ran", json!({ "op": "machine_left", "bot": hx(1, 16), "pk": hx(9, 64), "key": hx(1, 16) })),
        ("a machine of no bot", json!({ "op": "machine_left", "bot": hx(7, 16), "pk": hx(9, 64), "key": hx(1, 16) })),
        ("closed twice", closed(1, 1, Some(&a.customer))),
        ("a code twice", closed(8, 2, None)),
        ("an entry a fold turns into another", invite_end(8)),
        ("a whole part", part(5, 1, 1, &row(300, 64, ImportState::Active))),
        ("used and open", invite(1, 1)),
        ("an invitation of no bot", invite(8, 7)),
        ("a customer twice", set(&CustomerSet { rev: 2, ..a.clone() })),
        ("one invitation, two customers", set(&CustomerSet { invite: a.invite.clone(), ..other.clone() })),
        ("a customer of no bot", set(&CustomerSet { bot: hx(7, 16), ..other.clone() })),
        ("too many generations", set(&CustomerSet { rev: 3, gen: 3, ..other.clone() })),
        ("back before gone", set(&CustomerSet { rev: 2, gen: 2, ..other.clone() })),
        ("imported with limits", set(&CustomerSet { invite: None, ..other.clone() })),
        ("used by another", set(&CustomerSet { invite: Some(hx(3, 16)), ..other })),
        ("two imports of a bot", import(6, 1, 1)),
        ("a part twice", done(5, 1, 0)),
        ("the last part, import still open", done(5, 1, 1)),
        ("a part beyond the end", done(5, 1, 2)),
        ("a part of a closed import", done(7, 1, 0)),
        ("a part of another bot", done(5, 2, 1)),
        ("a version twice", reply(&a.customer, 1, 1, &[])),
        ("an event twice", reply(&a.customer, 1, 2, &[&hx(0xe1, 64)])),
        ("an event with a discard", discard(&hx(0xe1, 64))),
        ("a reply to nobody", reply(&hx(0xcc, 16), 1, 2, &[])),
        ("a generation to come", reply(&a.customer, 2, 2, &[])),
    ];
    for (what, p) in bad {
        assert!(plus(p).is_err(), "{what}");
    }
    plus(reply(&a.customer, 1, 2, &[])).expect("a sound one");
    for op in ["key_set", "bot_set"] {
        assert!(without(op).is_err(), "without {op}");
    }
    // imported blocked: generation 1 never was active
    let shut = row(300, 1, ImportState::Blocked);
    assert_eq!(step(&mut l, &bot(&new_bot(2))), TOOK);
    assert_eq!(step(&mut l, &import(6, 2, 1)), TOOK);
    assert_eq!(step(&mut l, &part(6, 2, 0, &shut)), TOOK);
    let mut never = l.clone();
    never.push((99, reply(&shut[0].0, 1, 2, &[])));
    assert!(check_group(&never).is_err(), "a reply to a generation never active");
}

/// Every record the rules lead to passes, and no other: all roads of up to
/// nine changes.
#[test]
fn reachable_records_are_exactly_those() {
    use CustomerState::{Active, Blocked, Ended};
    let base = CustomerSet {
        customer: hx(5, 16),
        bot: hx(1, 16),
        rev: 1,
        gen: 1,
        state: Active,
        limits: CustomerLimits::default(),
        invite: None,
    };
    let by = Some(hx(2, 16));
    let mut now = vec![
        (true, CustomerSet { invite: by.clone(), ..base.clone() }),
        (true, base.clone()),
        (false, CustomerSet { state: Blocked, ..base.clone() }),
    ];
    // (rev, gen, state, invited) and whether generation 1 can have been active
    let mut seen: BTreeMap<(u32, u32, String, bool), bool> = BTreeMap::new();
    for _ in 1..=9 {
        let mut next = Vec::new();
        for (active, c) in now {
            let at = (c.rev, c.gen, format!("{:?}", c.state), c.invite.is_some());
            if seen.get(&at).is_some_and(|was| *was || !active) {
                continue;
            }
            seen.insert(at, active);
            if c.state == Ended {
                next.push((active, CustomerSet { invite: by.clone(), ..turned(&c, Active) }));
            } else {
                next.extend([Active, Blocked, Ended].map(|s| (active, turned(&c, s))));
            }
        }
        now = next;
    }
    for rev in 1..=9 {
        for gen in 1..=10 {
            for state in [Active, Blocked, Ended] {
                for invite in [None, by.clone()] {
                    let c = CustomerSet { rev, gen, state, invite, ..base.clone() };
                    let was = seen.get(&(rev, gen, format!("{state:?}"), c.invite.is_some()));
                    assert_eq!(c.reachable(), was.is_some(), "{c:?}");
                    if let Some(active) = was {
                        assert_eq!(c.can_have_begun_active(), *active, "{c:?}");
                    }
                }
            }
        }
    }
}

/// No block carries what only a group holds.
#[test]
fn a_kept_entry_is_no_operation() {
    let mut l = with_bot();
    admit_by(&mut l, 1, 1);
    let kept = l.iter().map(|(_, p)| p.clone()).find(is_kept).expect("closed");
    assert!(!is_bot_op(&kept) && check(&kept).is_err());
}

// --- at random --------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn n(&mut self, m: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % m.max(1)
    }

    fn of<T: Clone>(&mut self, all: &[T]) -> Option<T> {
        let at = usize::try_from(self.n(u64::try_from(all.len()).expect("small"))).expect("small");
        all.get(at).cloned()
    }

    fn near(&mut self, v: u32) -> u32 {
        match self.n(12) {
            0 => v.saturating_sub(1).max(1),
            1 => v + 1,
            _ => v,
        }
    }
}

struct Person {
    id: u64,
    bot: String,
    rev: u32,
    gen: u32,
    state: CustomerState,
    invite: Option<String>,
}

struct Import {
    id: u64,
    name: String,
    count: usize,
    done: BTreeMap<u32, u64>,
}

/// The rules written a second time: maps instead of a list of payloads.
#[derive(Default)]
struct Model {
    keys: BTreeMap<String, (u64, bool)>,
    off: Option<(u64, u32, bool)>,
    bots: BTreeMap<String, (u64, BotSet)>,
    invites: BTreeMap<String, (u64, InviteSet)>,
    /// Id, invitation, code.
    closed: Vec<(u64, String, String)>,
    people: BTreeMap<String, Person>,
    imports: BTreeMap<String, Import>,
    replies: Vec<(u64, String, Vec<String>)>,
    discards: BTreeMap<String, u64>,
    /// Id, bot, API key, machine.
    left: Vec<(u64, String, String, String)>,
}

impl Model {
    fn live(&self, bot: &str) -> bool {
        self.bots.get(bot).is_some_and(|(_, b)| b.state != BotState::Ended)
    }

    fn close(&mut self, id: u64, i: InviteSet) {
        self.closed.push((id, i.invite, i.code));
        if self.closed.len() > 64 {
            self.closed.remove(0);
        }
    }

    fn ids(&self) -> BTreeSet<u64> {
        let mut out: BTreeSet<u64> = self.imports.values().flat_map(|i| i.done.values().copied()).collect();
        out.extend(self.keys.values().map(|k| k.0));
        out.extend(self.off.iter().map(|m| m.0));
        out.extend(self.bots.values().map(|b| b.0));
        out.extend(self.invites.values().map(|i| i.0));
        out.extend(self.closed.iter().map(|c| c.0));
        out.extend(self.people.values().map(|p| p.id));
        out.extend(self.imports.values().map(|i| i.id));
        out.extend(self.replies.iter().map(|r| r.0));
        out.extend(self.discards.values());
        out.extend(self.left.iter().map(|l| l.0));
        out
    }

    fn ended_event(&self, e: &str) -> bool {
        self.discards.contains_key(e) || self.replies.iter().any(|r| r.2.iter().any(|x| x == e))
    }

    fn apply(&mut self, id: u64, op: &ConsulateOp) -> bool {
        let off = self.off.is_some_and(|m| m.2);
        match op {
            ConsulateOp::Mode(m) => {
                self.off = Some((id, m.rev, m.value == super::super::ModeValue::Off));
                true
            }
            ConsulateOp::KeyRevoke(k) => {
                let on = self.keys.get(&k.key).is_some_and(|k| k.1);
                if on {
                    self.keys.insert(k.key.clone(), (id, false));
                }
                on
            }
            _ if off => false,
            ConsulateOp::KeySet(k) => {
                let new = !self.keys.contains_key(&k.key);
                if new {
                    self.keys.insert(k.key.clone(), (id, true));
                }
                new
            }
            ConsulateOp::Discard(d) => {
                let fits = self.keys.get(&d.key).is_some_and(|k| k.1) && !self.ended_event(&d.request);
                if fits {
                    self.discards.insert(d.request.clone(), id);
                }
                fits
            }
            ConsulateOp::BotSet(b) => self.bot(id, b),
            ConsulateOp::InviteSet(i) => {
                let known = self.invites.contains_key(&i.invite)
                    || self.closed.iter().any(|c| c.1 == i.invite || c.2 == i.code)
                    || self.people.values().any(|p| p.invite.as_ref() == Some(&i.invite))
                    || self.invites.values().any(|(_, o)| o.code == i.code);
                let fits = self.live(&i.bot) && !known && self.invites.len() < 64;
                if fits {
                    self.invites.insert(i.invite.clone(), (id, i.clone()));
                }
                fits
            }
            ConsulateOp::InviteEnd(i) => {
                let open = self.invites.remove(&i.invite);
                open.map(|(_, i)| self.close(id, i)).is_some()
            }
            ConsulateOp::CustomerSet(c) => self.person(id, c),
            ConsulateOp::ImportSet(i) => {
                let fits = self.live(&i.bot) && self.imports.values().all(|o| o.name != i.import);
                if fits {
                    let count = usize::try_from(i.count).expect("small");
                    let done = BTreeMap::new();
                    self.imports.insert(i.bot.clone(), Import { id, name: i.import.clone(), count, done });
                }
                fits
            }
            ConsulateOp::ImportAdmit(a) => self.part(id, a),
            ConsulateOp::Reply(r) => {
                let there = self.people.get(&r.customer);
                let fits = there.is_some_and(|p| p.state == CustomerState::Active && p.gen == r.gen)
                    && self.replies.iter().all(|x| x.1 != r.version)
                    && r.closes.iter().all(|c| !self.ended_event(&c.event));
                if fits {
                    let events = r.closes.iter().map(|c| c.event.clone()).collect();
                    self.replies.push((id, r.version.clone(), events));
                    if self.replies.len() > 256 {
                        self.replies.remove(0);
                    }
                }
                fits
            }
            _ => panic!("not drawn"),
        }
    }

    fn bot(&mut self, id: u64, b: &BotSet) -> bool {
        let old = self.bots.get(&b.bot).map(|(_, b)| b);
        let active = |m: &Machine| self.keys.get(&m.key).is_some_and(|k| k.1);
        let fits = match old {
            None => {
                let twin = self.bots.values().any(|(_, o)| o.state != BotState::Ended && o.account == b.account);
                b.rev == 1 && b.past.is_empty() && b.state != BotState::Ended && !twin
            }
            Some(o) => {
                let mut had: Vec<String> = o.past.clone();
                if let Some(m) = &o.machine {
                    had.insert(0, m.pk.clone());
                }
                if let Some(m) = &b.machine {
                    had.retain(|p| *p != m.pk);
                }
                o.state != BotState::Ended && b.rev == o.rev + 1 && b.account == o.account && b.past == had
            }
        };
        let named = b.machine.as_ref().map_or(true, |m| old.is_some_and(|o| o.machine.as_ref() == Some(m)) || active(m));
        if !fits || !named {
            return false;
        }
        let was = old.and_then(|o| o.machine.clone());
        let mut all: Vec<(String, String)> = self.left.iter().filter(|l| l.1 == b.bot).map(|l| (l.2.clone(), l.3.clone())).collect();
        all.extend(was.iter().map(|m| (m.key.clone(), m.pk.clone())));
        if b.machine.as_ref().is_some_and(|m| all.iter().any(|(key, pk)| *key == m.key && *pk != m.pk)) {
            return false;
        }
        if was != b.machine && b.state != BotState::Ended {
            if all.len() == 32 && was.is_some() {
                return false;
            }
            self.left.extend(was.map(|m| (id, b.bot.clone(), m.key, m.pk)));
        }
        if b.state == BotState::Ended {
            self.left.retain(|l| l.1 != b.bot);
        }
        if b.state == BotState::Ended {
            let mut open: Vec<_> = self.invites.values().filter(|(_, i)| i.bot == b.bot).cloned().collect();
            open.sort_by_key(|(id, _)| *id);
            for (_, i) in open {
                self.invites.remove(&i.invite);
                self.close(id, i);
            }
            self.people.retain(|_, p| p.bot != b.bot);
            self.imports.remove(&b.bot);
        }
        self.bots.insert(b.bot.clone(), (id, b.clone()));
        true
    }

    fn person(&mut self, id: u64, c: &CustomerSet) -> bool {
        if !self.live(&c.bot) {
            return false;
        }
        let old = self.people.get(&c.customer);
        let by_new = c.invite.is_some() && old.and_then(|o| o.invite.clone()) != c.invite;
        let (rev, gen) = old.map_or((0, 0), |o| (o.rev, o.gen));
        let fits = if by_new {
            let invite = c.invite.as_ref().and_then(|i| self.invites.get(i)).map(|(_, i)| i);
            old.map_or(true, |o| o.state == CustomerState::Ended)
                && c.state == CustomerState::Active
                && c.gen == gen + 1
                && invite.is_some_and(|i| i.bot == c.bot && i.limits == c.limits)
        } else {
            old.is_some_and(|o| {
                let back = o.state == CustomerState::Blocked && c.state == CustomerState::Active;
                o.state != CustomerState::Ended && o.invite == c.invite && c.gen == gen + u32::from(back)
            })
        };
        if !fits || c.rev != rev + 1 {
            return false;
        }
        if let Some((_, i)) = c.invite.as_ref().filter(|_| by_new).and_then(|i| self.invites.remove(i)) {
            self.close(id, i);
        }
        let (bot, invite) = (c.bot.clone(), c.invite.clone());
        self.people.insert(c.customer.clone(), Person { id, bot, rev: c.rev, gen: c.gen, state: c.state, invite });
        true
    }

    fn part(&mut self, id: u64, a: &ImportAdmit) -> bool {
        let known = a.customers.iter().any(|c| self.people.contains_key(&c.customer));
        let Some(i) = self.imports.get_mut(&a.bot).filter(|i| i.name == a.import) else { return false };
        let cut: Vec<usize> = (0..i.count).step_by(64).map(|at| (i.count - at).min(64)).collect();
        let at = usize::try_from(a.part).expect("small");
        if known || cut.get(at) != Some(&a.customers.len()) || i.done.contains_key(&a.part) {
            return false;
        }
        i.done.insert(a.part, id);
        if i.done.len() == cut.len() {
            self.imports.remove(&a.bot);
        }
        for c in &a.customers {
            let state = if c.state == ImportState::Active { CustomerState::Active } else { CustomerState::Blocked };
            self.people.insert(c.customer.clone(), Person { id, bot: a.bot.clone(), rev: 1, gen: 1, state, invite: None });
        }
        true
    }
}

/// An operation that often fits the list and often does not.
fn draw(g: &mut Rng, l: &Owned, id: u64) -> Value {
    let b = g.n(3) + 1;
    let any = customers(l).into_values().map(|(_, c)| c).collect::<Vec<_>>();
    let states = [CustomerState::Active, CustomerState::Blocked, CustomerState::Ended];
    match g.n(40) {
        0 | 1 => key_set(g.n(3) + 1),
        2 if g.n(4) == 0 => revoke(g.n(3) + 1),
        3 if g.n(3) == 0 => {
            let m = super::super::mode_of(l);
            let off = m.value != super::super::ModeValue::Off;
            let off_rev = if off { m.rev + 1 } else { m.off_rev };
            json!({ "op": "mode", "rev": m.rev + 1, "value": if off { "off" } else { "on" }, "off_rev": off_rev })
        }
        2..=8 => {
            let pk = [machine(g.n(3) + 1, g.n(5) + 1), None, machine(1, g.n(5) + 1)];
            let m = g.of(&pk).flatten();
            let name = hx(g.n(5) + 1, 16);
            let Some(cur) = bot_of(l, &name) else {
                let new = BotSet { bot: name, account: (1_000 + b).to_string(), machine: m, ..new_bot(b) };
                return bot(&new);
            };
            let state = g.of(&[BotState::On, BotState::On, BotState::On, BotState::Paused, BotState::Paused, BotState::Ended]);
            let m = if g.n(2) == 0 { cur.machine.clone() } else { m };
            let mut next = after(&cur, state.expect("some"), m);
            next.rev = g.near(next.rev);
            if g.n(8) == 0 {
                next.past.pop();
            }
            bot(&next)
        }
        9..=13 => invite(g.n(30) + 1, b),
        14 => invite_end(g.n(30) + 1),
        15..=21 => {
            let c = ctx(g.n(80));
            match g.of(&open_invites(l)).map(|i| admission(l, &i.invite, &c)) {
                Some(Ok(mut a)) => {
                    a.gen = g.near(a.gen);
                    set(&a)
                }
                _ => {
                    let customer = customer_id(&hx(b, 16), &c);
                    let (invite, limits) = (Some(hx(g.n(30) + 1, 16)), CustomerLimits { open: Some(3), ..CustomerLimits::default() });
                    set(&CustomerSet { customer, bot: hx(b, 16), rev: 1, gen: 1, state: CustomerState::Active, limits, invite })
                }
            }
        }
        22..=27 => match g.of(&any) {
            Some(c) => {
                let mut next = turned(&c, g.of(&states).expect("some"));
                next.rev = g.near(next.rev);
                set(&next)
            }
            None => invite(1, b),
        },
        28 => import(g.n(6) + 1, b, u32::try_from(g.n(140) + 1).expect("small")),
        29..=31 => {
            let Some((open, done)) = open_import(l, &hx(b, 16)) else { return part(g.n(6) + 1, b, 0, &row(1, 3, ImportState::Active)) };
            let p = if g.n(6) == 0 { 0 } else { (0..3).find(|p| !done.contains(p)).unwrap_or(0) };
            let size = u64::from(open.count).saturating_sub(u64::from(p) * 64).clamp(1, 64);
            let from = if g.n(3) == 0 { g.n(90) } else { 100 + g.n(2_000) };
            let who: Vec<_> = (from..from + size)
                .map(|c| (customer_id(&open.bot, &ctx(c)), if c % 3 == 0 { ImportState::Blocked } else { ImportState::Active }))
                .collect();
            let i = u64::from_str_radix(&open.import, 16).expect("hex");
            part(i, b, p, &who)
        }
        32 => discard(&hx(0xe000 + g.n(200), 64)),
        _ => match g.of(&any) {
            Some(c) => {
                let events = [hx(0xe000 + g.n(200), 64), hx(0xe100 + g.n(200), 64)];
                let events: Vec<&str> = events.iter().map(String::as_str).take(usize::try_from(g.n(3)).expect("small")).collect();
                let v = if g.n(9) == 0 { id - 1 } else { id };
                reply(&c.customer, g.near(c.gen), v, &events)
            }
            None => discard(&hx(1, 64)),
        },
    }
}

fn against_the_model(rounds: u64, steps: u64) -> BTreeMap<String, [u32; 2]> {
    let mut seen: BTreeMap<String, [u32; 2]> = BTreeMap::new();
    for round in 0..rounds {
        let mut g = Rng(0x9e37_79b9_7f4a_7c15 ^ (round + 1).wrapping_mul(0x1234_5678_9abc_def1));
        let (mut l, mut m) = (Owned::new(), Model::default());
        for id in 1..=steps {
            let p = draw(&mut g, &l, id);
            let op = check(&p).unwrap_or_else(|e| panic!("{e}: {p}"));
            let took = fold(&mut l, id, &p).expect("a good shape") == TOOK;
            assert_eq!(took, m.apply(id, &op), "round {round} step {id}: {p}");
            assert_eq!(l.iter().map(|(i, _)| *i).collect::<BTreeSet<_>>(), m.ids(), "round {round} step {id}: {p}");
            let people = customers(&l);
            assert_eq!(people.len(), m.people.len());
            for (name, (by, c)) in &people {
                let x = &m.people[name];
                assert_eq!((*by, c.rev, c.gen, c.state, &c.invite, &c.bot), (x.id, x.rev, x.gen, x.state, &x.invite, &x.bot));
            }
            seen.entry(text(&p, "op").to_string()).or_default()[usize::from(took)] += 1;
            if g.n(5) == 0 && !l.is_empty() {
                // a cut: the list goes through JSON and the holder's check
                check_group(&l).unwrap_or_else(|e| panic!("round {round} step {id}: {e}"));
                l = serde_json::from_slice(&serde_json::to_vec(&l).expect("write")).expect("read");
            }
        }
    }
    seen
}

#[test]
fn random_folds_match_the_model() {
    let seen = against_the_model(12, 400);
    for op in ["bot_set", "invite_set", "invite_end", "customer_set", "import_set", "import_admit", "reply", "discard"] {
        assert!(seen.get(op).is_some_and(|n| n[0] > 0 && n[1] > 0), "{op}: {seen:?}");
    }
}

#[test]
#[ignore = "some minutes"]
fn many_random_folds_match_the_model() {
    against_the_model(600, 700);
}

/// Members can sign what no bridge would make, such as one customer under
/// two bots: every state it leads to must still pass as a cut.
#[test]
fn an_odd_but_signed_history_still_cuts() {
    for round in 1..=30u64 {
        let mut g = Rng(round.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut l = Owned::new();
        for id in 1..=250 {
            let mut p = draw(&mut g, &l, id);
            let few = |g: &mut Rng| json!(hx(g.n(70) + 1, 16));
            if g.n(3) == 0 && p.get("customer").is_some() {
                p["customer"] = few(&mut g);
            }
            if g.n(2) == 0 && p["op"] == "import_admit" {
                let n = p["customers"].as_array().expect("some").len();
                for i in 0..n {
                    p["customers"][i]["customer"] = json!(hx(u64::try_from(i).expect("small") + 1, 16));
                }
            }
            fold(&mut l, id, &p).unwrap_or_else(|e| panic!("{e}: {p}"));
            if !l.is_empty() {
                check_group(&l).unwrap_or_else(|e| panic!("round {round} step {id}: {e} after {p}"));
            }
        }
    }
}
