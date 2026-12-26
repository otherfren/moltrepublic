use super::*;
use serde_json::json;

type List = Vec<(u64, Value)>;

fn hex_of(n: u64, len: usize) -> String {
    format!("{n:0len$x}")
}

fn key_id(n: u64) -> String {
    hex_of(n, 16)
}

fn pk(n: u64) -> String {
    hex_of(n, 64)
}

fn new_key(k: u64, p: u64) -> KeySet {
    KeySet {
        key: key_id(k),
        rev: 1,
        gen: 1,
        pk: pk(p),
        past: vec![],
        overlap_secs: OVERLAP_DEFAULT_SECS,
        desc: "a".to_string(),
        limits: KeyLimits::default(),
    }
}

fn renewed(cur: &KeySet, p: u64) -> KeySet {
    let mut past = vec![cur.pk.clone()];
    past.extend(cur.past.iter().cloned());
    past.truncate(PAST_MAX);
    KeySet { rev: cur.rev + 1, gen: cur.gen + 1, pk: pk(p), past, ..cur.clone() }
}

fn val(op: ConsulateOp) -> Value {
    serde_json::to_value(op).expect("payload")
}

fn set(k: &KeySet) -> Value {
    val(ConsulateOp::KeySet(k.clone()))
}

fn revoke(k: u64) -> Value {
    json!({"op": "key_revoke", "key": key_id(k)})
}

fn mode(rev: u32, value: &str, off_rev: u32) -> Value {
    json!({"op": "mode", "rev": rev, "value": value, "off_rev": off_rev})
}

fn vote(op: &str, r: u64, k: u64, v: u64) -> Value {
    json!({"op": op, "request": pk(r), "key": key_id(k), "version": pk(v)})
}

fn discard(r: u64, k: u64) -> Value {
    json!({"op": "discard", "request": pk(r), "key": key_id(k)})
}

fn message(m: u64, k: u64) -> Value {
    json!({"op": "message", "id": pk(m), "key": key_id(k)})
}

/// A void op must leave the list untouched.
fn step(list: &mut List, id: u64, p: &Value) -> Effect {
    let before = list.clone();
    let e = fold(list, id, p).expect("a good shape");
    if e != Effect::Took {
        assert_eq!(*list, before);
    }
    e
}

fn with_key() -> List {
    let mut l = List::new();
    assert_eq!(step(&mut l, 1, &set(&new_key(1, 1))), Effect::Took);
    l
}

fn count(l: &List, op: &str) -> usize {
    l.iter().filter(|(_, p)| p["op"] == op).count()
}

#[test]
fn payload_bytes_are_pinned() {
    let mut k = renewed(&new_key(1, 2), 3);
    k.desc = "one\ntwo".to_string();
    k.limits.open = Some(7);
    let (z15, z63) = ("0".repeat(15), "0".repeat(63));
    assert_eq!(
        set(&k).to_string(),
        format!(
            "{{\"desc\":\"one\\ntwo\",\"gen\":2,\"key\":\"{z15}1\",\"limits\":{{\"bytes\":null,\"open\":7,\
             \"per_hour\":null,\"per_min\":null,\"polls_per_min\":null}},\"op\":\"key_set\",\"overlap_secs\":86400,\
             \"past\":[\"{z63}2\"],\"pk\":\"{z63}3\",\"rev\":2}}"
        )
    );
    let limits = Limits { bytes: 5_000_000, ..Limits::default() };
    assert_eq!(
        val(ConsulateOp::Settings(Settings { rev: 1, limits, ..Settings::default() })).to_string(),
        "{\"limits\":{\"bytes\":5000000,\"open\":5,\"per_hour\":20,\"per_min\":5,\"polls_per_min\":60},\
         \"op\":\"settings\",\"retention_secs\":259200,\"rev\":1}"
    );
    assert_eq!(
        val(ConsulateOp::Mode(Mode { rev: 1, value: ModeValue::Off, off_rev: 1 })).to_string(),
        "{\"off_rev\":1,\"op\":\"mode\",\"rev\":1,\"value\":\"off\"}"
    );
    for p in [
        vote("approach", 1, 2, 3),
        vote("answer", 1, 2, 3),
        discard(1, 2),
        message(1, 2),
        revoke(2),
        mode(3, "paused", 0),
        mode(3, "on", 1),
    ] {
        assert_eq!(val(check(&p).expect("good")), p);
    }
}

fn with(p: &Value, path: &str, v: Value) -> Value {
    let mut p = p.clone();
    *p.pointer_mut(path).expect("the path exists") = v;
    p
}

#[test]
fn a_bad_shape_is_rejected() {
    let k = set(&renewed(&new_key(1, 2), 3));
    let s = val(ConsulateOp::Settings(Settings { rev: 1, ..Settings::default() }));
    let nine: Vec<String> = (10..19).map(pk).collect();
    let bad = [
        Value::Null,
        json!([]),
        json!({}),
        json!({"op": 1}),
        json!({"op": "nope"}),
        with(&k, "/key", json!("000000000000000A")),
        with(&k, "/key", json!("0001")),
        with(&k, "/key", json!("é00000000000000")),
        with(&k, "/pk", json!(pk(0xabc).to_uppercase())),
        with(&k, "/rev", json!(0)),
        with(&k, "/rev", json!(-1)),
        with(&k, "/rev", json!(2.0)),
        with(&k, "/rev", json!("2")),
        with(&k, "/rev", json!(u64::from(u32::MAX) + 1)),
        with(&k, "/gen", json!(0)),
        with(&k, "/past", json!(nine)),
        with(&k, "/past", json!([pk(5), pk(5)])),
        with(&k, "/past", json!([pk(3)])),
        with(&k, "/past", json!(["x"])),
        with(&k, "/past", Value::Null),
        with(&k, "/overlap_secs", json!(604_801)),
        with(&k, "/desc", json!("é".repeat(257))),
        with(&k, "/desc", json!("\u{202e}one")),
        with(&k, "/desc", json!("on\u{200b}e")),
        with(&k, "/desc", json!("on\u{e0041}e")),
        with(&k, "/desc", json!("on\te")),
        with(&k, "/limits", Value::Null),
        with(&k, "/limits", json!({})),
        with(&k, "/limits/open", json!(0)),
        with(&k, "/limits/open", json!(101)),
        with(&k, "/limits/bytes", json!(1_023)),
        with(&k, "/limits/bytes", json!(50_000_001)),
        with(&k, "/limits/per_min", json!(1_001)),
        with(&k, "/limits/per_hour", json!(0)),
        with(&k, "/limits/polls_per_min", json!(6_001)),
        with(&s, "/limits/open", Value::Null),
        with(&s, "/rev", json!(0)),
        with(&s, "/retention_secs", json!(3_599)),
        with(&s, "/retention_secs", json!(7_776_001)),
        mode(0, "on", 0),
        mode(1, "On", 0),
        with(&vote("answer", 1, 1, 1), "/version", json!("")),
        with(&vote("approach", 1, 1, 1), "/request", json!(key_id(1))),
        with(&discard(1, 1), "/key", json!(pk(1))),
        with(&message(1, 1), "/key", json!(pk(1))),
        with(&message(1, 1), "/id", json!(key_id(1))),
    ];
    for p in &bad {
        let mut l = with_key();
        let before = l.clone();
        assert!(check(p).is_err(), "{p}");
        assert!(fold(&mut l, 9, p).is_err(), "{p}");
        assert_eq!(l, before);
    }
    for p in [&with(&k, "/desc", json!("é".repeat(256))), &with(&k, "/past", json!(nine[..8]))] {
        assert!(check(p).is_ok(), "{p}");
    }
}

#[test]
fn every_field_is_needed_and_no_other_is_taken() {
    let all = [
        set(&new_key(1, 1)),
        revoke(1),
        val(ConsulateOp::Settings(Settings { rev: 1, ..Settings::default() })),
        mode(1, "off", 1),
        vote("approach", 1, 1, 1),
        vote("answer", 1, 1, 1),
        discard(1, 1),
        message(1, 1),
    ];
    for p in &all {
        assert!(check(p).is_ok(), "{p}");
        let o = p.as_object().expect("object");
        for f in o.keys() {
            let mut less = o.clone();
            less.remove(f);
            assert!(check(&Value::Object(less)).is_err(), "{p} without {f}");
        }
        let mut more = o.clone();
        more.insert("x".to_string(), Value::Null);
        assert!(check(&Value::Object(more)).is_err(), "{p} with x");
        if o.contains_key("limits") {
            let mut more = p.clone();
            more["limits"]["x"] = Value::Null;
            assert!(check(&more).is_err());
            let mut less = p.clone();
            less["limits"].as_object_mut().expect("limits").remove("open");
            assert!(check(&less).is_err());
        }
    }
}

#[test]
fn first_terminal_wins_and_the_second_is_void() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &vote("approach", 7, 1, 1)), Effect::Took);
    assert_eq!(step(&mut l, 3, &vote("approach", 7, 1, 2)), Effect::Took);
    assert_eq!(count(&l, "approach"), 1, "last per request");
    assert_eq!(step(&mut l, 4, &vote("answer", 7, 1, 3)), Effect::Took);
    assert_eq!(count(&l, "approach"), 0, "a decision drops it");
    let decided = Effect::Void(VoidReason::Decided);
    assert_eq!(step(&mut l, 5, &vote("answer", 7, 1, 4)), decided);
    assert_eq!(step(&mut l, 6, &discard(7, 1)), decided);
    assert_eq!(step(&mut l, 7, &vote("approach", 7, 1, 4)), decided);
    assert_eq!(step(&mut l, 8, &discard(8, 1)), Effect::Took);
    assert_eq!(step(&mut l, 9, &vote("answer", 8, 1, 4)), decided);
}

#[test]
fn a_decision_needs_an_active_key() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &discard(7, 2)), Effect::Void(VoidReason::UnknownKey));
    assert_eq!(step(&mut l, 3, &revoke(1)), Effect::Took);
    for p in [vote("approach", 7, 1, 1), vote("answer", 7, 1, 1), discard(7, 1)] {
        assert_eq!(step(&mut l, 4, &p), Effect::Void(VoidReason::Revoked));
    }
}

#[test]
fn a_stale_key_edit_never_undoes_a_renewal() {
    let mut l = with_key();
    let first = new_key(1, 1);
    let edit = KeySet { rev: 2, desc: "b".to_string(), ..first.clone() };
    let second = renewed(&first, 2);
    assert_eq!(step(&mut l, 2, &set(&second)), Effect::Took);
    assert_eq!(step(&mut l, 3, &set(&edit)), Effect::Void(VoidReason::Stale));
    let sneaky = KeySet { rev: 3, ..edit };
    assert_eq!(step(&mut l, 4, &set(&sneaky)), Effect::Void(VoidReason::KeyChange));
    assert_eq!(l, vec![(2, set(&second))]);
    let good = KeySet { rev: 3, desc: "c".to_string(), ..second };
    assert_eq!(step(&mut l, 5, &set(&good)), Effect::Took);
    assert_eq!(l, vec![(5, set(&good))]);
}

#[test]
fn an_edit_never_lengthens_an_overlap() {
    let mut l = with_key();
    let cur = KeySet { overlap_secs: 60, ..renewed(&new_key(1, 1), 2) };
    assert_eq!(step(&mut l, 2, &set(&cur)), Effect::Took);
    let longer = KeySet { rev: 3, overlap_secs: 61, ..cur.clone() };
    assert_eq!(step(&mut l, 3, &set(&longer)), Effect::Void(VoidReason::KeyChange));
    let shorter = KeySet { rev: 3, overlap_secs: 0, ..cur };
    assert_eq!(step(&mut l, 4, &set(&shorter)), Effect::Took);
}

#[test]
fn a_new_key_starts_at_one() {
    for k in [
        KeySet { rev: 2, ..new_key(1, 1) },
        KeySet { gen: 2, ..new_key(1, 1) },
        KeySet { past: vec![pk(9)], ..new_key(1, 1) },
    ] {
        let mut l = List::new();
        assert_eq!(step(&mut l, 1, &set(&k)), Effect::Void(VoidReason::KeyChange));
    }
}

#[test]
fn past_must_be_the_real_history_in_order() {
    let mut l = with_key();
    let second = renewed(&new_key(1, 1), 2);
    let third = renewed(&second, 3);
    assert_eq!(step(&mut l, 2, &set(&second)), Effect::Took);
    let turned = KeySet { past: third.past.iter().rev().cloned().collect(), ..third.clone() };
    let short = KeySet { past: vec![pk(2)], ..third.clone() };
    let made_up = KeySet { past: vec![pk(2), pk(77)], ..third.clone() };
    let skipped = KeySet { gen: 4, ..third.clone() };
    for p in [turned, short, made_up, skipped] {
        assert_eq!(step(&mut l, 3, &set(&p)), Effect::Void(VoidReason::KeyChange));
    }
    assert_eq!(step(&mut l, 4, &set(&third)), Effect::Took);
}

#[test]
fn a_used_public_key_never_comes_back() {
    let reused = Effect::Void(VoidReason::KeyReused);
    let mut l = with_key();
    let mut cur = new_key(1, 1);
    for p in 2..=9 {
        cur = renewed(&cur, p);
        assert_eq!(step(&mut l, p, &set(&cur)), Effect::Took);
    }
    assert_eq!(cur.past.len(), PAST_MAX);
    // pk 1 is the entry this renewal cuts off, so the shape alone passes
    let back = renewed(&cur, 1);
    assert!(!back.past.contains(&pk(1)));
    assert_eq!(step(&mut l, 20, &set(&back)), reused);
    assert_eq!(step(&mut l, 21, &set(&new_key(2, 9))), reused, "another key's current");
    assert_eq!(step(&mut l, 22, &set(&new_key(2, 4))), reused, "another key's past");
    assert_eq!(step(&mut l, 23, &set(&new_key(2, 30))), Effect::Took);
    assert_eq!(step(&mut l, 24, &set(&renewed(&new_key(2, 30), 9))), reused);
}

#[test]
fn a_revoked_key_never_returns() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &revoke(2)), Effect::Void(VoidReason::UnknownKey));
    assert_eq!(step(&mut l, 3, &revoke(1)), Effect::Took);
    assert_eq!(l, vec![(3, revoke(1))]);
    let revoked = Effect::Void(VoidReason::Revoked);
    assert_eq!(step(&mut l, 4, &revoke(1)), revoked);
    assert_eq!(step(&mut l, 5, &set(&new_key(1, 5))), revoked);
    assert_eq!(step(&mut l, 6, &set(&renewed(&new_key(1, 1), 5))), revoked);
}

#[test]
fn at_most_32_keys_are_active() {
    let mut l = List::new();
    for n in 1..=32 {
        assert_eq!(step(&mut l, n, &set(&new_key(n, n))), Effect::Took);
    }
    assert_eq!(step(&mut l, 40, &set(&new_key(40, 40))), Effect::Void(VoidReason::TooManyKeys));
    assert_eq!(step(&mut l, 41, &set(&renewed(&new_key(1, 1), 41))), Effect::Took);
    assert_eq!(step(&mut l, 42, &revoke(2)), Effect::Took);
    assert_eq!(step(&mut l, 43, &set(&new_key(40, 40))), Effect::Took);
}

#[test]
fn counters_stop_at_their_limit() {
    let at_rev = KeySet { rev: u32::MAX, gen: 3, past: vec![pk(2), pk(3)], ..new_key(1, 1) };
    let at_gen = KeySet { gen: u32::MAX, rev: 5, ..at_rev.clone() };
    let s = Settings { rev: u32::MAX, ..Settings::default() };
    let mut l: List = vec![
        (1, set(&at_rev)),
        (2, val(ConsulateOp::Settings(s.clone()))),
        (3, mode(u32::MAX, "on", 0)),
    ];
    let stale = Effect::Void(VoidReason::Stale);
    for rev in [1, u32::MAX] {
        assert_eq!(step(&mut l, 4, &set(&KeySet { rev, ..at_rev.clone() })), stale);
        assert_eq!(step(&mut l, 4, &val(ConsulateOp::Settings(Settings { rev, ..s.clone() }))), stale);
        assert_eq!(step(&mut l, 4, &mode(rev, "on", 0)), stale);
    }
    let mut l: List = vec![(1, set(&at_gen))];
    for gen in [1, u32::MAX] {
        let k = KeySet { rev: 6, gen, pk: pk(9), past: vec![pk(1), pk(2), pk(3)], ..at_gen.clone() };
        assert_eq!(step(&mut l, 2, &set(&k)), Effect::Void(VoidReason::KeyChange));
    }
    assert_eq!(step(&mut l, 3, &set(&KeySet { rev: 6, ..at_gen })), Effect::Took, "an edit still works");
}

#[test]
fn decisions_keep_the_newest_128() {
    let mut l = with_key();
    for n in 1..=129 {
        let p = if n % 2 == 0 { discard(n, 1) } else { vote("answer", n, 1, 1) };
        assert_eq!(step(&mut l, 100 + n, &p), Effect::Took);
    }
    let kept: Vec<u64> = l.iter().filter(|(_, p)| p.get("request").is_some()).map(|(i, _)| *i).collect();
    assert_eq!(kept, (102..=229).collect::<Vec<u64>>());
    assert_eq!(count(&l, "key_set"), 1);
}

#[test]
fn a_message_is_decided_once() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &message(5, 1)), Effect::Took);
    assert_eq!(step(&mut l, 3, &message(5, 1)), Effect::Void(VoidReason::Decided));
    assert_eq!(message_of(&l, &pk(5)).map(|(id, _)| *id), Some(2));
    // a request of the same id is something else
    assert_eq!(decision_of(&l, &pk(5)), None);
    assert_eq!(step(&mut l, 4, &vote("answer", 5, 1, 1)), Effect::Took);
    assert_eq!(step(&mut l, 5, &message(6, 1)), Effect::Took);
    assert_eq!(count(&l, "message"), 2);
}

#[test]
fn a_message_needs_an_active_key() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &message(1, 2)), Effect::Void(VoidReason::UnknownKey));
    assert_eq!(step(&mut l, 3, &mode(1, "paused", 0)), Effect::Took);
    assert_eq!(step(&mut l, 4, &message(1, 1)), Effect::Took, "a pause holds the release only");
    assert_eq!(step(&mut l, 5, &mode(2, "off", 2)), Effect::Took);
    assert_eq!(step(&mut l, 6, &message(2, 1)), Effect::Void(VoidReason::Off));
    assert_eq!(step(&mut l, 7, &mode(3, "on", 2)), Effect::Took);
    assert_eq!(step(&mut l, 8, &revoke(1)), Effect::Took);
    assert_eq!(step(&mut l, 9, &message(2, 1)), Effect::Void(VoidReason::Revoked));
}

#[test]
fn messages_do_not_push_out_decisions() {
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &vote("answer", 1, 1, 1)), Effect::Took);
    let n = u64::try_from(MESSAGES_KEPT).expect("small");
    for i in 0..n + 1 {
        assert_eq!(step(&mut l, 10 + i, &message(1_000 + i, 1)), Effect::Took);
    }
    assert_eq!((count(&l, "message"), count(&l, "answer")), (MESSAGES_KEPT, 1));
    assert!(message_of(&l, &pk(1_000)).is_none() && message_of(&l, &pk(1_001)).is_some());
    for i in 0..u64::try_from(DECISIONS_KEPT).expect("small") {
        assert_eq!(step(&mut l, 1_000 + i, &discard(5_000 + i, 1)), Effect::Took);
    }
    assert_eq!((count(&l, "message"), count(&l, "answer")), (MESSAGES_KEPT, 0));
}

#[test]
fn approaches_keep_the_newest_64() {
    let mut l = with_key();
    for n in 1..=64 {
        assert_eq!(step(&mut l, 100 + n, &vote("approach", n, 1, 1)), Effect::Took);
    }
    // renewed, so request 2 is the oldest now
    assert_eq!(step(&mut l, 200, &vote("approach", 1, 1, 2)), Effect::Took);
    assert_eq!(step(&mut l, 201, &vote("approach", 65, 1, 1)), Effect::Took);
    assert_eq!(count(&l, "approach"), 64);
    let has = |r: u64| l.iter().any(|(_, p)| p["request"] == pk(r));
    assert!(has(1) && !has(2) && has(3) && has(65));
}

#[test]
fn off_moves_the_epoch() {
    let mut l = List::new();
    let bad = Effect::Void(VoidReason::ModeChange);
    assert!(!mode_of(&l).closes(0));
    assert!(mode_of(&l).releases());
    assert_eq!(step(&mut l, 1, &mode(1, "paused", 1)), bad);
    assert_eq!(step(&mut l, 2, &mode(1, "off", 0)), bad);
    assert_eq!(step(&mut l, 3, &mode(2, "off", 2)), Effect::Void(VoidReason::Stale));
    assert_eq!(step(&mut l, 4, &mode(1, "paused", 0)), Effect::Took);
    assert!(!mode_of(&l).releases());
    assert_eq!(step(&mut l, 5, &mode(2, "off", 2)), Effect::Took);
    assert_eq!(step(&mut l, 6, &mode(3, "on", 0)), bad);
    assert_eq!(step(&mut l, 7, &mode(3, "on", 2)), Effect::Took);
    assert_eq!(l, vec![(7, mode(3, "on", 2))]);
    let m = mode_of(&l);
    assert!(m.releases() && m.closes(1) && !m.closes(2) && !m.closes(3));
}

#[test]
fn off_leaves_only_the_switch_and_a_revoke() {
    let ops = [
        set(&new_key(2, 2)),
        set(&KeySet { rev: 2, ..new_key(1, 1) }),
        val(ConsulateOp::Settings(Settings { rev: 1, ..Settings::default() })),
        vote("approach", 7, 1, 1),
        vote("answer", 8, 1, 1),
        discard(9, 1),
        message(9, 1),
    ];
    let mut l = with_key();
    assert_eq!(step(&mut l, 2, &mode(1, "off", 1)), Effect::Took);
    for p in &ops {
        assert_eq!(step(&mut l, 3, p), Effect::Void(VoidReason::Off), "{p}");
    }
    let mut revoked = l.clone();
    assert_eq!(step(&mut revoked, 4, &revoke(1)), Effect::Took);
    for (rev, value) in [(2, "paused"), (3, "on")] {
        assert_eq!(step(&mut l, 5, &mode(rev, value, 1)), Effect::Took);
        let mut open = l.clone();
        for p in ops.iter().chain([&revoke(1)]) {
            assert_eq!(step(&mut open, 6, p), Effect::Took, "{value}: {p}");
        }
    }
}

#[test]
fn settings_follow_their_rev() {
    let mut l = with_key();
    assert_eq!(settings_of(&l), Settings::default());
    let one = Settings { rev: 1, retention_secs: 3_600, ..Settings::default() };
    let two = Settings { rev: 2, ..Settings::default() };
    let v = |s: &Settings| val(ConsulateOp::Settings(s.clone()));
    assert_eq!(step(&mut l, 2, &v(&two)), Effect::Void(VoidReason::Stale));
    assert_eq!(step(&mut l, 3, &v(&one)), Effect::Took);
    assert_eq!(settings_of(&l), one);
    assert_eq!(step(&mut l, 4, &v(&one)), Effect::Void(VoidReason::Stale));
    assert_eq!(step(&mut l, 5, &v(&two)), Effect::Took);
    assert_eq!(count(&l, "settings"), 1);
}

#[test]
fn a_key_without_its_own_limit_follows_the_dao() {
    let dao = Limits { per_hour: 33, ..Limits::default() };
    let own = KeyLimits { open: Some(9), ..KeyLimits::default() };
    assert_eq!(own.over(&dao), Limits { open: 9, bytes: crate::ext_store::CONTENT_MAX, ..dao });
    let small = KeyLimits { bytes: Some(2_000), ..own };
    assert_eq!(small.over(&dao).bytes, 2_000);
    // with room for files
    let large = KeyLimits { bytes: Some(BYTES_MAX), ..own };
    assert_eq!(large.over(&dao).bytes, BYTES_MAX);
    assert_eq!(u64::from(BYTES_MAX), crate::ext_store::FILES_BYTES_MAX);
}

/// xorshift64: a fixed run, no dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// The most the group can add to a cut's state, revoked keys aside.
#[test]
fn a_full_group_stays_under_100_kb() {
    let mut l = List::new();
    for k in 0..32 {
        let mut full = new_key(k, k * 16 + 1);
        full.desc = "x".repeat(DESC_MAX);
        full.past = (2..10).map(|i| pk(k * 16 + i)).collect();
        l.push((k, set(&full)));
    }
    l.extend((0..64).map(|r| (100 + r, vote("approach", r, 1, r))));
    l.extend((0..128).map(|r| (200 + r, vote("answer", 1_000 + r, 1, r))));
    l.extend((0..128).map(|r| (400 + r, message(2_000 + r, 1))));
    let bytes = serde_json::to_vec(&l).expect("json").len();
    assert!(bytes < 100_000, "{bytes}");
}

/// An op that often fits the state and often does not.
fn some_op(r: &mut Rng, l: &List) -> Value {
    let k = 1 + r.below(40);
    let slip = r.below(5) == 0;
    match r.below(13) {
        0..=3 => match key_of(l, &key_id(k)) {
            Some(cur) if r.below(2) == 0 => {
                set(&KeySet { rev: cur.rev + 1 + u32::from(slip), desc: "é\n".to_string(), ..cur })
            }
            Some(cur) => set(&renewed(&cur, 1 + r.below(400))),
            None => set(&new_key(k, 1 + r.below(400))),
        },
        4 if slip => revoke(k),
        4 => val(ConsulateOp::Settings(Settings { rev: settings_of(l).rev + 1, ..Settings::default() })),
        5 => {
            let m = mode_of(l);
            let rev = m.rev + 1;
            match r.below(3) {
                0 => mode(rev, "off", rev),
                1 => mode(rev, "on", m.off_rev),
                _ => mode(rev, "paused", if slip { rev } else { m.off_rev }),
            }
        }
        6..=8 => vote("approach", r.below(400), k, r.below(9)),
        9..=10 => vote("answer", r.below(400), k, r.below(9)),
        11 => discard(r.below(400), k),
        _ => message(r.below(400), k),
    }
}

#[test]
fn folding_in_two_halves_over_disk_is_folding_at_once() {
    for seed in 1..=20 {
        let mut r = Rng(seed * 0x9e37_79b9);
        let mut whole = List::new();
        let mut ops = Vec::new();
        let mut marks = Vec::new();
        for id in 0..600 {
            let p = some_op(&mut r, &whole);
            let said = verdict(&whole, &p);
            marks.push(fold(&mut whole, id, &p));
            assert_eq!(marks.last(), Some(&said), "the verdict is what the fold does");
            ops.push(p);
        }
        let took = marks.iter().filter(|m| **m == Ok(Effect::Took)).count();
        assert!(took > 100 && took < 600, "the run exercises both: {took}");
        assert!(count(&whole, "key_set") <= KEYS_MAX);
        assert!(count(&whole, "approach") <= APPROACHES_KEPT);
        assert!(count(&whole, "answer") + count(&whole, "discard") <= DECISIONS_KEPT);

        let cut = usize::try_from(r.below(600)).expect("small");
        let mut half = List::new();
        for (i, p) in ops.iter().enumerate() {
            if i == cut {
                let disk = serde_json::to_string(&half).expect("write");
                half = serde_json::from_str(&disk).expect("read");
            }
            let id = u64::try_from(i).expect("small");
            assert_eq!(fold(&mut half, id, p), marks[i]);
        }
        assert_eq!(half, whole);
        assert_eq!(serde_json::to_vec(&half).expect("json"), serde_json::to_vec(&whole).expect("json"));
    }
}

fn junk(r: &mut Rng, depth: u32) -> Value {
    const WORDS: [&str; 12] = [
        "op", "key_set", "mode", "off", "limits", "past", "key", "answer", "é", "", "0000000000000001", "rev",
    ];
    let word = |r: &mut Rng| WORDS[usize::try_from(r.below(12)).expect("small")];
    match r.below(if depth == 0 { 6 } else { 8 }) {
        0 => Value::Null,
        1 => json!(r.below(2) == 0),
        2 => json!(u64::MAX - r.below(3)),
        3 => json!(i64::MIN),
        4 => json!(1.5e300),
        5 => json!(word(r)),
        6 => Value::Array((0..r.below(4)).map(|_| junk(r, depth - 1)).collect()),
        _ => Value::Object((0..r.below(5)).map(|_| (word(r).to_string(), junk(r, depth - 1))).collect()),
    }
}

#[test]
fn no_json_makes_it_panic() {
    let mut r = Rng(42);
    let good = [set(&renewed(&new_key(1, 1), 2)), mode(1, "off", 1), vote("answer", 1, 1, 1), discard(2, 1)];
    for n in 0..20_000 {
        // a good payload with one field spoilt gets past the first checks
        let mut p = good[n % good.len()].clone();
        let o = p.as_object_mut().expect("object");
        let at = usize::try_from(r.below(8)).expect("small") % o.len();
        let f = o.keys().nth(at).expect("in range").clone();
        o.insert(f, junk(&mut r, 3));
        let bare = junk(&mut r, 4);
        // the stored list is as untrusted as the payload
        let mut l: List = vec![(1, junk(&mut r, 3)), (2, p.clone()), (3, set(&new_key(1, 1)))];
        for q in [&p, &bare, &good[n % good.len()]] {
            let _ = check(q);
            let _ = fold(&mut l, 9, q);
        }
        let _ = (mode_of(&l), settings_of(&l), key_of(&l, &key_id(1)));
    }
}

/// A revoke closes every request of its key, an `off` those from before it.
#[test]
fn a_revoke_and_an_off_close_requests() {
    let mut l = List::new();
    for (id, p) in [set(&new_key(1, 1)), set(&new_key(2, 2)), mode(1, "off", 1), mode(2, "on", 1)].iter().enumerate() {
        assert_eq!(fold(&mut l, u64::try_from(id).expect("small"), p), Ok(Effect::Took));
    }
    let closed = |l: &List, k: u64, epoch: u32| closed_by(l, &key_id(k), epoch);
    assert_eq!([0, 1, 2].map(|e| closed(&l, 1, e)), [Some(ClosedKind::Off), None, None]);
    assert_eq!(fold(&mut l, 9, &val(ConsulateOp::KeyRevoke(KeyRevoke { key: key_id(1) }))), Ok(Effect::Took));
    assert_eq!([0, 2].map(|e| closed(&l, 1, e)), [Some(ClosedKind::Revoked); 2]);
    assert_eq!(closed(&l, 2, 2), None, "another key's requests stay");
}

/// Whole, cut off, repeated or beside text: the secret goes, the id stays.
#[test]
fn a_key_in_a_text_loses_its_secret() {
    let (id, secret) = (key_id(7), format!("{}_-9x", "aB3".repeat(13)));
    let key = format!("mrk_{id}_{secret}");
    let gone = format!("mrk_{id}_[redacted]");
    assert_eq!(redact_keys(&key), Some(gone.clone()));
    assert_eq!(redact_keys(&format!("é {key}, {key}\"")), Some(format!("é {gone}, {gone}\"")));
    assert_eq!(redact_keys(&key[..30]), Some(gone.clone()));
    for plain in ["", "mrk_", "mrk_é", "a mrk_ in a text", &format!("mrk_{id}"), &format!("mrk_{id}_"), &gone[..21]] {
        assert_eq!(redact_keys(plain), None, "{plain}");
    }
    assert_eq!(format!("{:?}", KeyText(key)), "<64 bytes>");
}

/// The bodies both doors send, field by field.
#[test]
fn client_bodies_are_pinned() {
    use client::*;
    let status = RequestStatus {
        id: "a".to_string(),
        status: ExternalStatus::CancelRequested,
        intake: Some(IntakeState::Replicated),
        received_at: Some(7),
        poll_after_seconds: Some(60),
        revised: false,
        expired: false,
    };
    let bare = json!({ "id": "a", "status": "cancel_requested", "intake": "replicated", "received_at": 7, "poll_after_seconds": 60 });
    assert_eq!(ExternalAnswer::Request { status: status.clone(), created: true }.body(), bare);
    let open = RequestResult {
        status: status.clone(),
        answer_id: None,
        text: None,
        json: None,
        files: Vec::new(),
        replaces: vec![],
        available_until: None,
    };
    assert_eq!(ExternalAnswer::Result(Box::new(open.clone())).body(), bare, "nothing but the status before the release");
    let answered = RequestResult {
        status: RequestStatus { status: ExternalStatus::Answered, poll_after_seconds: None, ..status },
        answer_id: Some("v".to_string()),
        text: Some(crate::ext_store::ExtText("t".to_string())),
        json: Some(JsonPart("{\"n\":18446744073709551615}".to_string())),
        files: Vec::new(),
        replaces: vec!["w".to_string()],
        available_until: Some(9),
    };
    let body = json!({
        "id": "a", "status": "answered", "intake": "replicated", "received_at": 7, "answer_id": "v", "text": "t",
        "json": { "n": u64::MAX }, "replaces": ["w"], "available_until": 9,
    });
    assert_eq!(ExternalAnswer::Result(Box::new(answered.clone())).body(), body);
    // without files not a byte is new
    let bytes = r#"{"answer_id":"v","available_until":9,"id":"a","intake":"replicated","json":{"n":18446744073709551615},"received_at":7,"replaces":["w"],"status":"answered","text":"t"}"#;
    assert_eq!(ExternalAnswer::Result(Box::new(answered.clone())).body().to_string(), bytes);
    let message = ExternalAnswer::Message { id: "a".to_string(), about: None, text: Some(crate::ext_store::ExtText("t".to_string())), json: None, files: Vec::new(), available_until: 9 };
    assert_eq!(message.body().to_string(), r#"{"available_until":9,"id":"a","text":"t"}"#);
    assert!(!format!("{answered:?}").contains("18446744073709551615"));
    let entry = QueueEntry { kind: QueueKind::Answer, id: "a".to_string(), answer_id: Some("v".to_string()), about: None, available_until: 9 };
    assert_eq!(
        ExternalAnswer::Queue { entries: vec![entry], poll_after_seconds: 60 }.body(),
        json!({ "entries": [{ "type": "answer", "id": "a", "answer_id": "v", "available_until": 9 }], "poll_after_seconds": 60 })
    );
    assert_eq!(ExternalAnswer::Confirmed { id: "a".to_string() }.body(), json!({ "id": "a" }));
    let refused = |e: ExternalError| serde_json::to_value(e).expect("json");
    assert_eq!(refused(ExternalCode::NotFound.into()), json!({ "error": "not_found", "message": "not found" }));
    assert_eq!(
        refused(ExternalError::rate_limited(0)),
        json!({ "error": "rate_limited", "message": "too many calls", "retry_after_seconds": 1 })
    );
}

/// The examples MoltBridge tests against as well.
#[test]
fn a_report_has_the_shape_both_projects_agreed_on() {
    use super::client::{Capabilities, ExternalAnswer, CAPABILITIES_SCHEMA};
    let all: Value = serde_json::from_str(include_str!("../../tests/capabilities.json")).expect("json");
    let ours = |e: &&Value| e["from_this_version"] == true && e["status"] == 200;
    let reports: Vec<&Value> = all["examples"].as_array().expect("examples").iter().filter(ours).collect();
    assert!(reports.len() >= 6);
    for e in reports {
        let read: Capabilities = serde_json::from_value(e["body"].clone()).expect("reads");
        assert_eq!(read.schema_version, CAPABILITIES_SCHEMA);
        assert_eq!(ExternalAnswer::Capabilities(read).body(), e["body"], "{}", e["name"]);
    }
}

/// Everything a fold can keep passes, at every step on the way to the full
/// group, and one entry over any bound does not.
#[test]
fn a_group_a_fold_made_always_passes() {
    let hex = |n: u64, w: usize| format!("{n:0w$x}");
    let key = |n: u64| {
        json!({ "op": "key_set", "key": hex(n, 16), "rev": 1, "gen": 1, "pk": hex(n, 64), "past": [], "overlap_secs": 0, "desc": "",
            "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null } })
    };
    let on_request = |op: &str, n: u64| json!({ "op": op, "request": hex(n, 64), "key": hex(1, 16), "version": hex(n, 64) });
    let mut list = Vec::new();
    let mut id = 0;
    let mut put = |list: &mut Vec<(u64, Value)>, p: Value| {
        id += 1;
        let took = fold(list, id, &p).expect("well-formed") == Effect::Took;
        check_group(list).unwrap_or_else(|e| panic!("after {p}: {e}"));
        took
    };
    // revoked ones stay without a bound
    for n in 100..180 {
        assert!(put(&mut list, key(n)) && put(&mut list, json!({ "op": "key_revoke", "key": hex(n, 16) })));
    }
    for n in 1..=33 {
        assert_eq!(put(&mut list, key(n)), n <= 32);
    }
    let limits = serde_json::to_value(Limits::default()).expect("json");
    put(&mut list, json!({ "op": "settings", "rev": 1, "limits": limits, "retention_secs": RETENTION_DEFAULT_SECS }));
    put(&mut list, json!({ "op": "mode", "rev": 1, "value": "paused", "off_rev": 0 }));
    for n in 0..200 {
        put(&mut list, on_request("approach", n));
        put(&mut list, on_request("answer", 1000 + n));
        put(&mut list, json!({ "op": "discard", "request": hex(2000 + n, 64), "key": hex(1, 16) }));
        put(&mut list, json!({ "op": "message", "id": hex(n, 64), "key": hex(1, 16) }));
    }
    put(&mut list, json!({ "op": "mode", "rev": 2, "value": "off", "off_rev": 2 }));
    assert_eq!(list.len(), 80 + KEYS_MAX + 2 + APPROACHES_KEPT + DECISIONS_KEPT + MESSAGES_KEPT, "full");

    let over = [
        key(40),
        key(1),
        list.iter().find(|(_, p)| p["op"] == "settings").expect("settings").1.clone(),
        json!({ "op": "mode", "rev": 3, "value": "on", "off_rev": 2 }),
        on_request("approach", 5000),
        on_request("answer", 5000),
        json!({ "op": "message", "id": hex(5000, 64), "key": hex(1, 16) }),
        json!({ "op": "key_revoke", "key": hex(100, 16) }),
        json!({ "op": "nonsense" }),
        json!({ "op": "mode", "rev": "x" }),
    ];
    for p in over {
        let mut bad = list.clone();
        bad.push((9999, p.clone()));
        assert!(check_group(&bad).is_err(), "{p}");
    }
    assert!(check_group(&[]).is_err(), "a fold leaves no empty group");
}

/// An older engine refuses a field it does not know.
#[test]
fn a_query_without_a_category_reads_as_before() {
    use super::view::ListQuery;
    let q = serde_json::to_value(ListQuery::default()).expect("json");
    let old = ["filter", "key", "my_vote", "direction", "search", "sort", "ascending", "page", "page_size"];
    assert!(q.as_object().expect("an object").keys().all(|k| old.contains(&k.as_str())), "{q}");
}

/// An older caller names no category, an older engine counts none.
#[test]
fn categories_are_optional_on_both_sides() {
    use super::view::{ListQuery, ListView, Pick, Picks};
    let q: ListQuery = serde_json::from_value(json!({ "my_vote": true })).expect("an older query");
    assert_eq!(q, ListQuery { my_vote: true, ..ListQuery::default() });
    assert_eq!(q.pick, None);
    for (pick, name) in [(Pick::Mine, "mine"), (Pick::MyVote, "my_vote"), (Pick::Check, "check"), (Pick::NoAnswer, "no_answer"), (Pick::Closed, "closed")] {
        let q: ListQuery = serde_json::from_value(json!({ "pick": name })).expect("a query");
        assert_eq!(q.pick, Some(pick));
        assert_eq!(serde_json::to_value(&q).expect("json")["pick"], name);
    }
    let tiles = json!({ "waiting": 1, "discussion": 0, "done": 0, "discarded": 0 });
    let old = json!({ "mode": Mode::default(), "synced": true, "tiles": tiles, "total": 1, "page": 0, "pages": 1, "rows": [] });
    let mut v: ListView = serde_json::from_value(old.clone()).expect("an older view");
    assert_eq!(v.picks, None);
    assert!(serde_json::to_value(&v).expect("json").get("picks").is_none());
    v.picks = Some(Picks { mine: 2, my_vote: 1, ..Picks::default() });
    let json = serde_json::to_value(&v).expect("json");
    assert_eq!(json["picks"], json!({ "mine": 2, "my_vote": 1, "check": 0, "no_answer": 0, "closed": 0 }));
    assert_eq!(serde_json::from_value::<ListView>(json).expect("read back"), v);
}
