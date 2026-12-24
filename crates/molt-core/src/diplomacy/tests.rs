use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

type List = Vec<Entry>;

const M: u8 = 2;
const N: u8 = 3;

fn hex_of(n: u64, len: usize) -> String {
    format!("{n:0len$x}")
}

fn peer(n: u64) -> String {
    hex_of(n, 16)
}

fn h(n: u64) -> String {
    hex_of(n, 64)
}

fn val(op: DiplomacyOp) -> Value {
    serde_json::to_value(op).expect("payload")
}

/// Stands in for a seat's signature over everything the attestation covers.
fn seal(p: &KeyProof, seat: usize) -> [u8; 64] {
    let mut d = Sha256::new();
    d.update(p.gen.to_le_bytes());
    d.update(p.init.to_le_bytes());
    d.update(p.run);
    d.update(p.transcript);
    for c in &p.commitment {
        d.update(c);
    }
    d.update(seat.to_le_bytes());
    let half: [u8; 32] = d.finalize().into();
    let mut out = [0; 64];
    out[..32].copy_from_slice(&half);
    out[32..].copy_from_slice(&half);
    out
}

fn proven(p: &KeyProof) -> bool {
    p.attestations.iter().enumerate().all(|(i, a)| *a == seal(p, i))
}

fn rule() -> KeyRule<'static> {
    KeyRule::new(M, N, &proven)
}

fn key_record(gen: u32, init: u64, pk: u64, t: usize, n: usize) -> DaoKeySet {
    let mut k = DaoKeySet {
        gen,
        init,
        run: h(init + 7),
        transcript: h(pk + 9),
        dao: (0..t).map(|i| if i == 0 { h(pk) } else { h(pk * 1_000 + u64::try_from(i).expect("small")) }).collect(),
        attest: vec![],
    };
    let p = k.proof().expect("hex");
    k.attest = (0..n).map(|i| hex::encode(seal(&p, i))).collect();
    k
}

fn set(k: &DaoKeySet) -> Value {
    val(DiplomacyOp::KeySet(k.clone()))
}

fn key_set_of(gen: u32, init: u64, pk: u64) -> Value {
    set(&key_record(gen, init, pk, 2, 3))
}

fn init(gen: u32, reason: &str) -> Value {
    json!({"op": "key_init", "gen": gen, "reason": reason})
}

fn mode(rev: u32, value: &str, off_rev: u32) -> Value {
    json!({"op": "mode", "rev": rev, "value": value, "off_rev": off_rev})
}

fn profile(rev: u32, name: &str) -> Value {
    json!({"op": "profile", "rev": rev, "name": name, "desc": "", "logo": false})
}

fn contact_op(p: u64, rev: u32, pk: u64, nonce: u64) -> Value {
    json!({"op": "contact", "peer": peer(p), "rev": rev, "pk": h(pk), "name": "a", "nonce": h(nonce),
           "relays": ["wss://a.example"]})
}

/// Contact `p` with a key and a nonce of its own.
fn new_contact(p: u64) -> Value {
    contact_op(p, 1, 10_000 + p, 20_000 + p)
}

fn limit(p: u64, rev: u32, bytes: u32) -> Value {
    json!({"op": "limit", "peer": peer(p), "rev": rev, "bytes": bytes, "was": 5_000_000, "saw": 0})
}

fn message(id: u64, p: u64, epoch: u32) -> Value {
    json!({"op": "message", "id": h(id), "peer": peer(p), "reply_to": null, "version": h(3), "epoch": epoch})
}

fn cancel(id: u64) -> Value {
    json!({"op": "cancel", "id": h(id)})
}

fn separate(p: u64, history: &str) -> Value {
    json!({"op": "separate", "peer": peer(p), "history": history})
}

fn purge(p: u64) -> Value {
    json!({"op": "purge", "peer": peer(p)})
}

/// A void op must leave the list untouched.
fn step(list: &mut List, id: u64, p: &Value) -> Effect {
    let before = list.clone();
    let e = fold(list, &rule(), id, p).expect("a good shape");
    if e != Effect::Took {
        assert_eq!(*list, before);
    }
    e
}

fn took(list: &mut List, id: u64, p: &Value) {
    assert_eq!(step(list, id, p), Effect::Took, "{p}");
}

fn void(list: &mut List, id: u64, p: &Value, why: VoidReason) {
    assert_eq!(step(list, id, p), Effect::Void(why), "{p}");
}

fn with_contact() -> List {
    let mut l = List::new();
    took(&mut l, 1, &new_contact(1));
    l
}

fn count(l: &List, op: &str) -> usize {
    l.iter().filter(|(_, p)| p["op"] == op).count()
}

fn with(p: &Value, path: &str, v: Value) -> Value {
    let mut p = p.clone();
    *p.pointer_mut(path).expect("the path exists") = v;
    p
}

fn one_of_each() -> Vec<Value> {
    vec![
        init(1, "first"),
        key_set_of(1, 1, 5),
        profile(1, "a"),
        mode(1, "off", 1),
        new_contact(1),
        limit(1, 1, 5_000_000),
        message(1, 1, 0),
        cancel(1),
        separate(1, "keep"),
        purge(1),
    ]
}

#[test]
fn payload_bytes_are_pinned() {
    let z = |n: usize| "0".repeat(n);
    let want = [
        "{\"gen\":1,\"op\":\"key_init\",\"reason\":\"first\"}".to_string(),
        format!(
            "{{\"attest\":[\"{a}\"],\"dao\":[\"{}5\"],\"gen\":1,\"init\":9,\"op\":\"key_set\",\"run\":\"{}6\",\
             \"transcript\":\"{}7\"}}",
            z(63),
            z(63),
            z(63),
            a = z(128)
        ),
        "{\"desc\":\"two\",\"logo\":true,\"name\":\"one\",\"op\":\"profile\",\"rev\":1}".to_string(),
        "{\"off_rev\":1,\"op\":\"mode\",\"rev\":1,\"value\":\"off\"}".to_string(),
        format!(
            "{{\"name\":\"a\",\"nonce\":\"{}2\",\"op\":\"contact\",\"peer\":\"{}1\",\"pk\":\"{}3\",\
             \"relays\":[\"wss://a.example\"],\"rev\":1}}",
            z(63),
            z(15),
            z(63)
        ),
        format!("{{\"bytes\":5000000,\"op\":\"limit\",\"peer\":\"{}1\",\"rev\":1,\"saw\":0,\"was\":5000000}}", z(15)),
        format!(
            "{{\"epoch\":0,\"id\":\"{}1\",\"op\":\"message\",\"peer\":\"{}1\",\"reply_to\":null,\"version\":\"{}3\"}}",
            z(63),
            z(15),
            z(63)
        ),
        format!("{{\"id\":\"{}1\",\"op\":\"cancel\"}}", z(63)),
        format!("{{\"history\":\"keep\",\"op\":\"separate\",\"peer\":\"{}1\"}}", z(15)),
        format!("{{\"op\":\"purge\",\"peer\":\"{}1\"}}", z(15)),
    ];
    for w in want {
        let p: Value = serde_json::from_str(&w).expect("json");
        assert_eq!(val(check(&p).expect("good")).to_string(), w);
    }
}

#[test]
fn every_field_is_needed_and_no_other_is_taken() {
    for p in &one_of_each() {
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
    }
}

#[test]
fn a_bad_shape_is_rejected() {
    let k = key_set_of(1, 1, 5);
    let c = new_contact(1);
    let m = message(1, 1, 0);
    let p = profile(1, "a");
    let relay = |len: usize| json!([format!("ws://{}", "a".repeat(len - 5))]);
    let bad = [
        Value::Null,
        json!({"op": "nope"}),
        init(0, "first"),
        init(2, "first"),
        init(1, "planned"),
        init(1, "compromise"),
        init(2, "Planned"),
        with(&k, "/gen", json!(0)),
        with(&k, "/init", json!(-1)),
        with(&k, "/init", json!(1.0)),
        with(&k, "/run", json!("")),
        with(&k, "/transcript", json!(h(0xab).to_uppercase())),
        with(&k, "/dao", json!([])),
        with(&k, "/dao", json!([peer(1)])),
        with(&k, "/dao", json!(vec![h(1); 256])),
        with(&k, "/attest", json!([])),
        with(&k, "/attest", json!([h(1)])),
        with(&k, "/attest", json!(vec![hex_of(1, 128); 256])),
        with(&p, "/rev", json!(0)),
        with(&p, "/name", json!("")),
        with(&p, "/name", json!("é".repeat(33))),
        with(&p, "/name", json!("a\nb")),
        with(&p, "/name", json!("  ")),
        with(&p, "/name", json!("\u{202e}one")),
        with(&c, "/name", json!("on\u{2066}e")),
        with(&c, "/name", json!("on\u{200b}e")),
        with(&p, "/desc", json!("a".repeat(513))),
        with(&p, "/logo", json!(1)),
        mode(0, "on", 0),
        with(&c, "/peer", json!(h(1))),
        with(&c, "/rev", json!(0)),
        with(&c, "/pk", json!("")),
        with(&c, "/name", json!("")),
        with(&c, "/nonce", json!(peer(1))),
        with(&c, "/relays", json!([])),
        with(&c, "/relays", json!(["wss://a", "wss://b", "wss://c", "wss://d", "wss://e"])),
        with(&c, "/relays", json!(["wss://a", "wss://a"])),
        with(&c, "/relays", json!(["https://a"])),
        with(&c, "/relays", json!(["wss://a b"])),
        with(&c, "/relays", relay(129)),
        limit(1, 0, 5_000),
        limit(1, 1, 1_023),
        limit(1, 1, 50_000_001),
        with(&m, "/id", json!(peer(1))),
        with(&m, "/reply_to", json!("")),
        with(&m, "/reply_to", json!(h(1))),
        with(&m, "/version", json!("x")),
        with(&m, "/epoch", json!(-1)),
        cancel_of("1"),
        separate(1, "burn"),
        with(&purge(1), "/peer", json!("1")),
    ];
    for p in &bad {
        let mut l = with_contact();
        let before = l.clone();
        assert!(check(p).is_err(), "{p}");
        assert!(fold(&mut l, &rule(), 9, p).is_err(), "{p}");
        assert_eq!(l, before);
    }
    for p in [
        with(&k, "/dao", json!(vec![h(1); 255])),
        with(&p, "/name", json!("é".repeat(32))),
        with(&p, "/desc", json!("a".repeat(512))),
        with(&c, "/relays", relay(128)),
        with(&m, "/reply_to", json!(h(2))),
    ] {
        assert!(check(&p).is_ok(), "{p}");
    }
}

fn cancel_of(id: &str) -> Value {
    json!({"op": "cancel", "id": id})
}

fn with_key() -> List {
    let mut l = List::new();
    took(&mut l, 1, &init(1, "first"));
    took(&mut l, 2, &key_set_of(1, 1, 5));
    l
}

#[test]
fn a_key_set_with_one_bad_attestation_is_void() {
    let mut l = List::new();
    took(&mut l, 1, &init(1, "first"));
    let good = key_record(1, 1, 5, 2, 3);
    for seat in 0..3 {
        let mut k = good.clone();
        k.attest[seat] = good.attest[(seat + 1) % 3].clone();
        void(&mut l, 2, &set(&k), VoidReason::KeyProof);
    }
    let moved = DaoKeySet { transcript: h(77), ..good.clone() };
    void(&mut l, 2, &set(&moved), VoidReason::KeyProof);
    // every attestation fits, the sizes do not
    for (t, n) in [(1, 3), (3, 3), (2, 2), (2, 4)] {
        void(&mut l, 2, &set(&key_record(1, 1, 5, t, n)), VoidReason::KeyProof);
    }
    took(&mut l, 2, &set(&good));
    assert_eq!(key_of(&l).expect("a key").key(), h(5));
}

#[test]
fn the_key_threshold_is_at_least_two() {
    assert_eq!([0, 1, 2, 3, 255].map(threshold), [2, 2, 2, 3, 255]);
    let start = vec![(1, init(1, "first"))];
    let says = |m, n, t, a| {
        fold(&mut start.clone(), &KeyRule::new(m, n, &proven), 2, &set(&key_record(1, 1, 5, t, a))).expect("shape")
    };
    let unproven = Effect::Void(VoidReason::KeyProof);
    assert_eq!(says(1, 2, 2, 2), Effect::Took);
    assert_eq!(says(1, 2, 1, 2), unproven);
    assert_eq!(says(1, 1, 2, 1), unproven, "one seat has no key");
    assert_eq!(says(3, 3, 3, 3), Effect::Took);
}

#[test]
fn a_record_void_anyway_costs_no_signature_check() {
    let never = |_: &KeyProof| -> bool { panic!("asked") };
    let rule = KeyRule::new(M, N, &never);
    let mut l = with_key();
    for p in [key_set_of(1, 1, 6), key_set_of(2, 1, 6), key_set_of(3, 1, 6)] {
        assert!(matches!(fold(&mut l, &rule, 9, &p), Ok(Effect::Void(_))));
    }
    took(&mut l, 3, &init(2, "planned"));
    let long = set(&key_record(2, 3, 6, 3, 3));
    assert_eq!(fold(&mut l, &rule, 9, &long), Ok(Effect::Void(VoidReason::KeyProof)));
}

#[test]
fn a_key_belongs_to_the_last_vote() {
    let mut l = List::new();
    void(&mut l, 1, &key_set_of(1, 1, 5), VoidReason::OtherRun);
    void(&mut l, 1, &init(2, "planned"), VoidReason::Early);
    took(&mut l, 2, &init(1, "first"));
    took(&mut l, 3, &init(1, "first"));
    assert_eq!(count(&l, "key_init"), 1);
    void(&mut l, 4, &key_set_of(1, 2, 5), VoidReason::OtherRun);
    took(&mut l, 5, &key_set_of(1, 3, 5));
    void(&mut l, 6, &key_set_of(1, 3, 6), VoidReason::Stale);
    void(&mut l, 7, &init(1, "first"), VoidReason::Stale);
    void(&mut l, 8, &key_set_of(2, 3, 6), VoidReason::OtherRun);
    took(&mut l, 9, &init(2, "planned"));
    void(&mut l, 10, &key_set_of(2, 9, 5), VoidReason::KeyReused);
}

#[test]
fn the_group_keeps_the_last_two_keys() {
    let gens = |l: &List| signing_keys(l).iter().map(|k| k.gen).collect::<Vec<_>>();
    let mut l = with_key();
    for g in 2..=4_u32 {
        let id = u64::from(g) * 10;
        took(&mut l, id, &init(g, "planned"));
        took(&mut l, id + 1, &key_set_of(g, id, id));
        assert_eq!(gens(&l), [g, g - 1]);
    }
    assert_eq!((count(&l, "key_set"), count(&l, "key_init")), (2, 1));
}

#[test]
fn a_compromised_key_signs_nothing_again() {
    let mut l = with_key();
    took(&mut l, 3, &init(2, "planned"));
    assert_eq!(signing_keys(&l).len(), 1);
    took(&mut l, 4, &init(2, "compromise"));
    assert!(is_compromised(&l) && signing_keys(&l).is_empty());
    void(&mut l, 5, &init(2, "planned"), VoidReason::Compromised);
    took(&mut l, 6, &init(2, "compromise"));
    took(&mut l, 7, &key_set_of(2, 6, 8));
    assert!(!is_compromised(&l));
    // the next vote drops the reason, so the old key must be gone by then
    took(&mut l, 8, &init(3, "planned"));
    assert_eq!(signing_keys(&l).iter().map(DaoKeySet::key).collect::<Vec<_>>(), [h(8)]);
    assert_eq!(count(&l, "key_set"), 1);
}

/// The next key landed before the vote that calls the one below it stolen.
#[test]
fn a_late_compromise_vote_drops_the_older_key() {
    let keys = |l: &List| signing_keys(l).iter().map(DaoKeySet::key).map(str::to_string).collect::<Vec<_>>();
    let mut l = with_key();
    took(&mut l, 3, &init(2, "planned"));
    took(&mut l, 4, &key_set_of(2, 3, 6));
    took(&mut l, 5, &init(3, "planned"));
    void(&mut l, 6, &init(2, "planned"), VoidReason::Stale);
    took(&mut l, 6, &mode(1, "off", 1));
    let mut given_up = l.clone();
    took(&mut l, 7, &init(2, "compromise"));
    assert_eq!((keys(&l), is_compromised(&l)), (vec![h(6)], false));
    assert_eq!(key_init_of(&l).expect("the open vote").0, 5, "it starts no run and ends none");
    void(&mut l, 8, &init(2, "compromise"), VoidReason::Stale);
    took(&mut l, 9, &mode(2, "on", 1));
    took(&mut l, 10, &key_set_of(3, 5, 8));
    assert_eq!(keys(&l), [h(8), h(6)]);
    void(&mut l, 11, &init(2, "compromise"), VoidReason::Stale);

    // both keys are given up already
    took(&mut given_up, 7, &init(3, "compromise"));
    void(&mut given_up, 8, &init(2, "compromise"), VoidReason::Stale);
}

#[test]
fn a_group_no_fold_makes_is_refused() {
    let mut full = with_key();
    took(&mut full, 3, &init(2, "planned"));
    took(&mut full, 4, &key_set_of(2, 3, 6));
    took(&mut full, 5, &init(3, "planned"));
    took(&mut full, 6, &profile(1, "Ada"));
    took(&mut full, 7, &mode(1, "on", 0));
    let mut id = 10;
    let mut next = |l: &mut List, p: &Value| {
        id += 1;
        took(l, id, p);
        assert_eq!(check_group(l), Ok(()), "{p}");
    };
    let bound = |n: usize| u64::try_from(n).expect("small");
    // five more than fit displace the oldest, with their messages
    for p in 0..bound(SEPARATED_KEPT) + 5 {
        next(&mut full, &new_contact(p));
        next(&mut full, &message(p, p, 0));
        next(&mut full, &cancel(p));
        next(&mut full, &separate(p, "keep"));
        if p % 2 == 0 {
            next(&mut full, &purge(p));
        }
    }
    for p in 100..100 + bound(CONTACTS_MAX) {
        next(&mut full, &new_contact(p));
        next(&mut full, &limit(p, 1, 2_000));
    }
    for m in 1_000..1_010 + bound(MESSAGES_KEPT) {
        next(&mut full, &message(m, 100 + m % 64, 0));
        next(&mut full, &cancel(m));
    }
    assert_eq!(["message", "cancel", "contact", "limit"].map(|op| count(&full, op)), [128, 128, 128, 64]);

    assert!(check_group(&[]).is_err(), "a fold never leaves one empty");
    let over = [
        key_set_of(3, 5, 8),
        key_set_of(2, 3, 6),
        init(3, "planned"),
        profile(2, "Ben"),
        mode(2, "on", 0),
        new_contact(300),
        new_contact(100),
        limit(100, 2, 2_000),
        limit(300, 1, 2_000),
        message(5_000, 100, 0),
        cancel(1_137),
        cancel(9_999),
        separate(300, "keep"),
        purge(68),
        json!({"op": "profile"}),
        json!({"op": "nonsense"}),
    ];
    for p in over {
        let mut l = full.clone();
        l.push((9_999, p.clone()));
        assert!(check_group(&l).is_err(), "{p}");
    }
    // a group that is not full takes no second entry either
    for p in one_of_each() {
        let twice = [(1, p.clone()), (2, p.clone())];
        assert!(check_group(&twice).is_err(), "{p}");
    }
}

#[test]
fn profile_and_mode_follow_their_rev() {
    let mut l = List::new();
    void(&mut l, 1, &profile(2, "b"), VoidReason::Early);
    took(&mut l, 1, &profile(1, "a"));
    void(&mut l, 2, &profile(1, "b"), VoidReason::Stale);
    took(&mut l, 3, &profile(2, "b"));
    assert_eq!(profile_of(&l).expect("one").name, "b");
    void(&mut l, 4, &mode(1, "off", 0), VoidReason::ModeChange);
    void(&mut l, 4, &mode(1, "paused", 1), VoidReason::ModeChange);
    took(&mut l, 4, &mode(1, "off", 1));
    took(&mut l, 5, &mode(2, "on", 1));
    void(&mut l, 6, &mode(2, "on", 1), VoidReason::Stale);
    assert_eq!(l.len(), 2);
}

#[test]
fn counters_stop_at_their_limit() {
    let max = u32::MAX;
    let mut l: List = vec![(1, profile(max, "a")), (2, mode(max, "on", 0)), (3, contact_op(1, max, 2, 3))];
    l.push((4, limit(1, max, 5_000)));
    l.push((5, set(&key_record(max, 4, 5, 2, 3))));
    for rev in [1, max] {
        for p in [profile(rev, "b"), mode(rev, "on", 0), contact_op(1, rev, 2, 3), limit(1, rev, 5_000)] {
            void(&mut l, 9, &p, VoidReason::Stale);
        }
    }
    void(&mut l, 9, &init(max, "planned"), VoidReason::Stale);
}

#[test]
fn an_edit_keeps_the_nonce() {
    let mut l = with_contact();
    void(&mut l, 2, &new_contact(1), VoidReason::Stale);
    void(&mut l, 2, &contact_op(1, 3, 10_001, 20_001), VoidReason::Early);
    void(&mut l, 2, &contact_op(1, 2, 10_001, 9), VoidReason::ContactChange);
    void(&mut l, 2, &contact_op(2, 2, 9, 9), VoidReason::Early);
    void(&mut l, 2, &contact_op(2, 1, 9, 20_001), VoidReason::ContactChange);
    took(&mut l, 2, &contact_op(1, 2, 7, 20_001));
    assert_eq!((contact_of(&l, &peer(1)).expect("one").pk, l.len()), (h(7), 1));
}

#[test]
fn a_pk_is_in_one_contact_only() {
    let mut l = with_contact();
    void(&mut l, 2, &contact_op(2, 1, 10_001, 9), VoidReason::KeyTaken);
    took(&mut l, 3, &new_contact(2));
    void(&mut l, 4, &contact_op(2, 2, 10_001, 20_002), VoidReason::KeyTaken);
    took(&mut l, 5, &separate(1, "keep"));
    took(&mut l, 6, &contact_op(3, 1, 10_001, 9));
    void(&mut l, 7, &contact_op(2, 2, 10_001, 20_002), VoidReason::KeyTaken);

    let mut l = with_key();
    void(&mut l, 3, &contact_op(1, 1, 5, 9), VoidReason::KeyTaken);
}

#[test]
fn at_most_64_contacts_are_active() {
    let mut l = List::new();
    for p in 1..=64 {
        took(&mut l, p, &new_contact(p));
    }
    void(&mut l, 100, &new_contact(65), VoidReason::TooManyContacts);
    took(&mut l, 101, &contact_op(1, 2, 10_001, 20_001));
    took(&mut l, 102, &separate(1, "keep"));
    took(&mut l, 103, &new_contact(65));
}

#[test]
fn separation_is_final() {
    let ops = [
        new_contact(1),
        contact_op(1, 2, 10_001, 20_001),
        limit(1, 2, 5_000),
        message(8, 1, 0),
        separate(1, "delete"),
    ];
    let mut l = with_contact();
    took(&mut l, 2, &limit(1, 1, 5_000));
    took(&mut l, 3, &message(7, 1, 0));
    assert!(message_stands(&l, &h(7)));
    took(&mut l, 4, &separate(1, "keep"));
    for p in &ops {
        void(&mut l, 5, p, VoidReason::Separated);
    }
    assert!(!message_stands(&l, &h(7)));
    assert_eq!((separation_of(&l, &peer(1)), count(&l, "limit")), (Some(History::Keep), 0));
    assert_eq!(contact_of(&l, &peer(1)).expect("the notice needs it").nonce, h(20_001));
    // the same partner returns as a new connection only
    void(&mut l, 6, &contact_op(2, 1, 10_001, 20_001), VoidReason::ContactChange);
    took(&mut l, 6, &contact_op(2, 1, 10_001, 9));
    assert!(!message_stands(&l, &h(7)));
}

#[test]
fn the_newest_64_separations_stay() {
    let mut l = List::new();
    took(&mut l, 1, &new_contact(1));
    took(&mut l, 2, &message(1, 1, 0));
    took(&mut l, 3, &cancel(1));
    took(&mut l, 4, &message(2, 1, 0));
    took(&mut l, 5, &separate(1, "keep"));
    for p in 2..=65 {
        assert!(contact_of(&l, &peer(1)).is_some());
        took(&mut l, p * 10, &new_contact(p));
        took(&mut l, p * 10 + 1, &separate(p, "keep"));
    }
    assert_eq!((count(&l, "separate"), count(&l, "contact")), (SEPARATED_KEPT, SEPARATED_KEPT));
    assert!(!l.iter().any(|(_, p)| p["peer"] == peer(1)) && count(&l, "cancel") == 0);
    // nothing of the first connection is left to come back with its id
    took(&mut l, 900, &contact_op(1, 1, 3, 4));
    assert!(!message_stands(&l, &h(2)));
}

#[test]
fn purge_deletes_an_ended_conversation() {
    let mut l = with_contact();
    void(&mut l, 2, &purge(1), VoidReason::NotSeparated);
    void(&mut l, 2, &purge(2), VoidReason::UnknownContact);
    took(&mut l, 3, &separate(1, "keep"));
    took(&mut l, 4, &purge(1));
    assert_eq!(separation_of(&l, &peer(1)), Some(History::Delete));
    void(&mut l, 5, &purge(1), VoidReason::Deleted);
    void(&mut l, 5, &new_contact(1), VoidReason::Separated);
    took(&mut l, 6, &new_contact(2));
    took(&mut l, 7, &separate(2, "delete"));
    void(&mut l, 8, &purge(2), VoidReason::Deleted);
    assert_eq!(l.len(), 4);
}

#[test]
fn a_limit_follows_its_rev_per_contact() {
    let mut l = with_contact();
    took(&mut l, 2, &new_contact(2));
    void(&mut l, 3, &limit(3, 1, 5_000), VoidReason::UnknownContact);
    took(&mut l, 3, &limit(1, 1, 5_000));
    took(&mut l, 4, &limit(2, 1, 6_000));
    void(&mut l, 5, &limit(1, 1, 7_000), VoidReason::Stale);
    took(&mut l, 6, &limit(1, 2, 7_000));
    assert_eq!([1, 2].map(|p| limit_of(&l, &peer(p)).expect("one").bytes), [7_000, 6_000]);
}

#[test]
fn a_message_from_before_off_is_void() {
    let mut l = with_contact();
    took(&mut l, 2, &message(1, 1, 0));
    took(&mut l, 3, &mode(1, "paused", 0));
    took(&mut l, 4, &message(2, 1, 0));
    assert!(message_stands(&l, &h(1)), "a pause only holds it");
    took(&mut l, 5, &mode(2, "off", 2));
    void(&mut l, 6, &message(3, 1, 0), VoidReason::Off);
    void(&mut l, 6, &message(3, 1, 2), VoidReason::Off);
    took(&mut l, 7, &mode(3, "on", 2));
    void(&mut l, 8, &message(3, 1, 0), VoidReason::BeforeOff);
    void(&mut l, 8, &message(3, 1, 3), VoidReason::Early);
    took(&mut l, 8, &message(3, 1, 2));
    assert_eq!([1, 2, 3].map(|i| message_stands(&l, &h(i))), [false, false, true]);
}

#[test]
fn a_message_needs_a_contact_and_a_new_id() {
    let mut l = with_contact();
    void(&mut l, 2, &message(1, 2, 0), VoidReason::UnknownContact);
    void(&mut l, 2, &cancel(1), VoidReason::UnknownMessage);
    took(&mut l, 2, &message(1, 1, 0));
    void(&mut l, 3, &message(1, 1, 0), VoidReason::Decided);
    took(&mut l, 4, &cancel(1));
    void(&mut l, 5, &cancel(1), VoidReason::Cancelled);
    void(&mut l, 5, &message(1, 1, 0), VoidReason::Decided);
    assert!(!message_stands(&l, &h(1)) && message_of(&l, &h(1)).is_some());
}

#[test]
fn messages_keep_the_newest_128() {
    let mut l = with_contact();
    for n in 1..=128 {
        took(&mut l, n * 10, &message(n, 1, 0));
        took(&mut l, n * 10 + 1, &cancel(n));
    }
    assert_eq!((count(&l, "message"), count(&l, "cancel")), (128, 128));
    took(&mut l, 9_000, &message(129, 1, 0));
    assert_eq!((count(&l, "message"), count(&l, "cancel")), (128, 127));
    assert!(message_of(&l, &h(1)).is_none() && message_of(&l, &h(2)).is_some());
    assert_eq!(count(&l, "contact"), 1);
}

#[test]
fn off_leaves_only_the_switch_and_a_separation() {
    let mut l = with_key();
    took(&mut l, 3, &new_contact(1));
    took(&mut l, 4, &new_contact(2));
    took(&mut l, 5, &separate(2, "keep"));
    took(&mut l, 6, &message(1, 1, 0));
    let ops = [
        init(2, "planned"),
        key_set_of(2, 1, 6),
        profile(1, "a"),
        new_contact(3),
        limit(1, 1, 5_000),
        message(2, 1, 1),
        cancel(1),
        purge(2),
    ];
    took(&mut l, 7, &mode(1, "off", 1));
    for p in &ops {
        void(&mut l, 8, p, VoidReason::Off);
    }
    took(&mut l.clone(), 9, &separate(1, "keep"));
    took(&mut l, 9, &mode(2, "paused", 1));
    for p in ops.iter().filter(|p| p["op"] != "key_set") {
        took(&mut l.clone(), 10, p);
    }
}

#[test]
fn a_lasting_reason_is_never_lifted_by_the_missing_block() {
    use VoidReason as V;
    for why in [V::Early, V::Off, V::OtherRun, V::UnknownContact, V::KeyTaken, V::TooManyContacts, V::UnknownMessage, V::NotSeparated] {
        assert!(!why.is_lasting(), "{why}");
    }
    for why in [V::Stale, V::BeforeOff, V::Compromised, V::KeyProof, V::Separated, V::Decided, V::Cancelled, V::Deleted] {
        assert!(why.is_lasting(), "{why}");
    }
}

#[test]
fn a_key_is_given_up_while_off() {
    let mut l = with_key();
    took(&mut l, 3, &mode(1, "off", 1));
    void(&mut l, 4, &init(3, "compromise"), VoidReason::Early);
    took(&mut l, 5, &init(2, "compromise"));
    assert!(is_compromised(&l) && signing_keys(&l).is_empty());
    void(&mut l, 6, &init(2, "planned"), VoidReason::Off);
    void(&mut l, 6, &key_set_of(2, 5, 6), VoidReason::Off);
    took(&mut l, 7, &mode(2, "paused", 1));
    took(&mut l, 8, &key_set_of(2, 5, 6));
}

/// Every bound reached at once, at n = 20.
#[test]
fn a_full_group_stays_under_250_kb() {
    let long = |p: u64| {
        let relays: Vec<String> = (0..4).map(|i| format!("wss://{i}{}", "a".repeat(RELAY_LEN_MAX - 7))).collect();
        with(&with(&new_contact(p), "/relays", json!(relays)), "/name", json!("\"".repeat(NAME_MAX)))
    };
    let rule = KeyRule::new(20, 20, &proven);
    let mut l = List::new();
    let mut id = 1_u64 << 60;
    let mut put = |l: &mut List, p: &Value| {
        id += 1;
        assert_eq!(fold(l, &rule, id, p), Ok(Effect::Took), "{p}");
        id
    };
    put(&mut l, &with(&profile(1, "a"), "/desc", json!("\u{1}".repeat(DESC_MAX))));
    for g in 1..=3 {
        let i = put(&mut l, &init(g, if g == 1 { "first" } else { "planned" }));
        put(&mut l, &set(&key_record(g, i, u64::from(g), 20, 20)));
    }
    for p in 1..=64 {
        put(&mut l, &long(p));
        put(&mut l, &separate(p, "delete"));
    }
    for p in 101..=164 {
        put(&mut l, &long(p));
        put(&mut l, &limit(p, 1, 50_000_000));
    }
    for m in 1..=128 {
        put(&mut l, &with(&message(m, 101, 0), "/reply_to", json!(h(999))));
        put(&mut l, &cancel(m));
    }
    let bytes = serde_json::to_vec(&l).expect("json").len();
    assert!((150_000..250_000).contains(&bytes), "{bytes}");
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

    fn small(&mut self, n: u32) -> u32 {
        u32::try_from(self.below(u64::from(n))).expect("small")
    }
}

/// An op that often fits the state and often does not.
fn some_op(r: &mut Rng, l: &List, id: u64) -> Value {
    let p = 1 + r.below(150);
    let slip = u32::from(r.below(6) == 0);
    let m = mode_of(l);
    let gen = key_of(l).map_or(0, |k| k.gen);
    match r.below(40) {
        0 if gen > 1 && r.below(4) == 0 => init(gen, "compromise"),
        0 => init(gen + 1 + slip, if gen + slip == 0 { "first" } else { ["planned", "compromise"][usize::from(r.below(3) == 0)] }),
        1..=2 => {
            let run = key_init_of(l).map_or(3, |(i, _)| i);
            let mut k = key_record(gen + 1, run + u64::from(slip), 50_000 + r.below(400), 2, 3);
            if r.below(5) == 0 {
                k.attest.swap(0, 2);
            }
            set(&k)
        }
        3 => profile(profile_of(l).map_or(0, |p| p.rev) + 1 + slip, "é\""),
        4 => match r.below(5) {
            0 => mode(m.rev + 1, "off", m.rev + 1),
            1 => mode(m.rev + 1, "paused", m.off_rev + slip),
            _ => mode(m.rev + 1 + slip, "on", m.off_rev),
        },
        5..=12 => match contact_of(l, &peer(p)) {
            Some(c) => {
                let edit = Contact { rev: c.rev + 1 + slip, pk: h(10_000 + r.below(200)), ..c };
                val(DiplomacyOp::Contact(edit))
            }
            None => contact_op(p, 1 + slip, 10_000 + r.below(200), 20_000 + id),
        },
        13..=15 => limit(p, limit_of(l, &peer(p)).map_or(0, |l| l.rev) + 1 + slip, 1_024 + r.small(9_000)),
        16..=30 => message(r.below(900), p, m.off_rev + slip),
        31..=35 => cancel(r.below(900)),
        36..=37 => separate(p, ["keep", "delete"][usize::from(r.below(2) == 0)]),
        _ => purge(p),
    }
}

/// A cut hands on the group alone; a seat that starts from it and one that
/// folded every block must agree on every later block.
#[test]
fn a_cut_and_the_rest_reach_the_state_of_the_full_chain() {
    let mut reached = std::collections::BTreeSet::new();
    for seed in 1..=6 {
        let mut r = Rng(seed * 0x9e37_79b9);
        let mut whole = List::new();
        let mut ops = Vec::new();
        let mut said = Vec::new();
        for id in 0..1_200 {
            let p = some_op(&mut r, &whole, id);
            let v = verdict(&whole, &rule(), &p);
            let e = fold(&mut whole, &rule(), id, &p);
            assert!(whole.is_empty() || check_group(&whole) == Ok(()), "{:?}", check_group(&whole));
            assert_eq!(e, v, "the verdict is what the fold does");
            reached.insert(format!("{} {:?}", p["op"], e.as_ref().expect("a good shape")));
            said.push(e);
            ops.push(p);
            let live = whole.iter().filter(|(_, p)| p["op"] == "contact").count() - count(&whole, "separate") - count(&whole, "purge");
            assert!(live <= CONTACTS_MAX && count(&whole, "separate") + count(&whole, "purge") <= SEPARATED_KEPT);
            assert!(count(&whole, "message") <= MESSAGES_KEPT && count(&whole, "cancel") <= count(&whole, "message"));
            assert!(count(&whole, "key_set") <= 2 && count(&whole, "limit") <= live);
        }
        for _ in 0..3 {
            let cut = usize::try_from(r.below(1_200)).expect("small");
            let mut half = List::new();
            for (i, p) in ops.iter().enumerate() {
                if i == cut {
                    let disk = serde_json::to_string(&half).expect("write");
                    half = serde_json::from_str(&disk).expect("read");
                }
                assert_eq!(fold(&mut half, &rule(), u64::try_from(i).expect("small"), p), said[i]);
            }
            assert_eq!(serde_json::to_vec(&half).expect("json"), serde_json::to_vec(&whole).expect("json"));
        }
    }
    for op in ["key_init", "key_set", "profile", "mode", "contact", "limit", "message", "cancel", "separate", "purge"] {
        assert!(reached.contains(&format!("\"{op}\" Took")), "{op}");
    }
    assert!(reached.len() > 35, "{reached:#?}");
}

fn junk(r: &mut Rng, depth: u32) -> Value {
    const WORDS: [&str; 12] =
        ["op", "key_set", "mode", "off", "peer", "dao", "contact", "message", "é", "", "0000000000000001", "rev"];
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
    let good = one_of_each();
    for n in 0..20_000 {
        let mut p = good[n % good.len()].clone();
        let o = p.as_object_mut().expect("object");
        let at = usize::try_from(r.below(8)).expect("small") % o.len();
        let f = o.keys().nth(at).expect("in range").clone();
        o.insert(f, junk(&mut r, 3));
        // the stored list is as untrusted as the payload
        let mut l: List = vec![(1, junk(&mut r, 3)), (2, p.clone()), (3, new_contact(1))];
        for q in [&p, &junk(&mut r, 4), &good[n % good.len()]] {
            let _ = check(q);
            let _ = fold(&mut l, &rule(), 9, q);
        }
        let _ = (signing_keys(&l), is_compromised(&l), profile_of(&l), contact_of(&l, &peer(1)));
        let _ = (limit_of(&l, &peer(1)), message_stands(&l, &h(1)), separation_of(&l, &peer(1)));
    }
}

// --- statements ---

/// The framing written out once more, so a change of the shared one shows.
fn l(s: &str) -> Vec<u8> {
    let mut v = u32::try_from(s.len()).expect("short").to_le_bytes().to_vec();
    v.extend_from_slice(s.as_bytes());
    v
}

fn ls(fields: &[&str]) -> Vec<u8> {
    fields.iter().flat_map(|f| l(f)).collect()
}

fn le(n: u32) -> Vec<u8> {
    n.to_le_bytes().to_vec()
}

const FROM: u64 = 0xa;
const TO: u64 = 0xb;

fn conn() -> String {
    connection(&h(1), &h(2))
}

fn card() -> Card {
    Card {
        rev: 3,
        name: "one".to_string(),
        desc: "two".to_string(),
        logo: Some(h(4)),
        inbox_epoch: 5,
        inbox_pk: h(6),
        inbox_not_after: 7,
        relays: vec!["wss://a.example".to_string(), "ws://b.example".to_string()],
    }
}

fn stmt(said: Said) -> Statement {
    let (to, c) = match &said {
        Said::Card(_) => (None, None),
        Said::Confirm { peer_nonce: None, .. } => (Some(h(TO)), None),
        _ => (Some(h(TO)), Some(conn())),
    };
    Statement::new(&h(FROM), to.as_deref(), c.as_deref(), said).expect("good")
}

fn confirm(peer_nonce: Option<u64>) -> Said {
    Said::Confirm { rev: 7, nonce: h(1), peer_nonce: peer_nonce.map(h), card: h(8) }
}

fn told(reply_to: Option<u64>) -> Said {
    Said::Message { id: h(1), reply_to: reply_to.map(h), content: h(3) }
}

fn all_statements() -> Vec<Statement> {
    vec![
        stmt(Said::Card(card())),
        stmt(Said::Card(Card { logo: None, desc: String::new(), ..card() })),
        stmt(confirm(None)),
        stmt(confirm(Some(2))),
        stmt(told(None)),
        stmt(told(Some(2))),
        stmt(Said::Limit { rev: 1, bytes: 5_000_000, was: 5_000_000, saw: 0 }),
        stmt(Said::Separate),
        stmt(Said::Rekey { gen: 2, key: h(0xc) }),
        stmt(Said::Receipt { digest: h(9) }),
    ]
}

#[test]
fn statement_bytes_are_pinned() {
    let framed = |tag: &str, to: &str, conn: &str, body: Vec<u8>| {
        let mut v = ls(&[tag, &h(FROM), to, conn]);
        v.extend(u32::try_from(body.len()).expect("short").to_le_bytes());
        v.extend(body);
        v
    };
    let (to, c) = (h(TO), conn());
    let card_body = |desc: &str, logo: &str| {
        [
            le(3),
            ls(&["one", desc, logo, &h(FROM)]),
            le(5),
            l(&h(6)),
            7_u64.to_le_bytes().to_vec(),
            vec![2, 0],
            ls(&["wss://a.example", "ws://b.example"]),
        ]
        .concat()
    };
    let want = [
        framed("molt-dip-card-v1", "", "", card_body("two", &h(4))),
        framed("molt-dip-card-v1", "", "", card_body("", "")),
        framed("molt-dip-confirm-v1", &to, "", [le(7), ls(&[&h(1), "", &h(8)])].concat()),
        framed("molt-dip-confirm-v1", &to, &c, [le(7), ls(&[&h(1), &h(2), &h(8)])].concat()),
        framed("molt-dip-message-v1", &to, &c, ls(&[&h(1), "", &h(3)])),
        framed("molt-dip-message-v1", &to, &c, ls(&[&h(1), &h(2), &h(3)])),
        framed("molt-dip-limit-v1", &to, &c, [le(1), le(5_000_000), le(5_000_000), le(0)].concat()),
        framed("molt-dip-separate-v1", &to, &c, vec![]),
        framed("molt-dip-rekey-v1", &to, &c, [le(2), l(&h(0xc))].concat()),
        framed("molt-dip-receipt-v1", &to, &c, l(&h(9))),
    ];
    for (s, want) in all_statements().iter().zip(&want) {
        assert_eq!(s.to_bytes(), *want, "{s:?}");
    }
    let sha = |b: &[u8]| hex::encode(Sha256::digest(b));
    assert_eq!(conn(), sha(&ls(&["molt-dip-conn-v1", &h(1), &h(2)])));
    assert_eq!(conn(), connection(&h(2), &h(1)));
    let digest_pre = [l("molt-dip-digest-v1"), le(u32::try_from(want[4].len()).expect("short")), want[4].clone()].concat();
    assert_eq!(all_statements()[4].digest(), sha(&digest_pre));
    assert_eq!(all_statements()[4].reference(), sha(&ls(&["molt-dip-ref-v1", "molt-dip-message-v1", &h(FROM), &to, &c, &h(1)])));
}

#[test]
fn every_kind_has_its_own_tag() {
    let tags: BTreeSet<&str> = TAGS.into_iter().collect();
    assert_eq!(tags.len(), TAGS.len());
    // no tag of the other hashes either, so no statement reads as their preimage
    for t in ["molt-dip-conn-v1", "molt-dip-digest-v1", "molt-dip-ref-v1", "molt-dip-version-v2", "molt-dip-table-v1"] {
        assert!(!tags.contains(t));
    }
}

#[test]
fn a_statement_has_one_byte_form() {
    for s in all_statements() {
        let b = s.to_bytes();
        assert_eq!(Statement::from_bytes(&b), Ok(s));
        for cut in 0..b.len() {
            assert!(Statement::from_bytes(&b[..cut]).is_err());
        }
        assert!(Statement::from_bytes(&[b.as_slice(), &[0]].concat()).is_err());
        // whatever else a changed byte yields, it is no second form of a statement
        for i in 0..b.len() {
            let mut c = b.clone();
            c[i] ^= 1;
            if let Ok(other) = Statement::from_bytes(&c) {
                assert_eq!(other.to_bytes(), c);
            }
        }
    }
    assert!(Statement::from_bytes(&vec![0; STATEMENT_MAX + 1]).is_err());
    let full = Card {
        name: "a".repeat(NAME_MAX),
        desc: "a".repeat(DESC_MAX),
        relays: (0..4).map(|i| format!("ws://{i}{}", "a".repeat(RELAY_LEN_MAX - 6))).collect(),
        ..card()
    };
    assert!(Statement::from_bytes(&stmt(Said::Card(full)).to_bytes()).is_ok());
    let mut r = Rng(7);
    let good = all_statements();
    for n in 0..20_000 {
        let mut b = good[n % good.len()].to_bytes();
        for _ in 0..=r.below(3) {
            let at = usize::try_from(r.below(u64::try_from(b.len()).expect("short"))).expect("short");
            b[at] = u8::try_from(r.below(256)).expect("byte");
        }
        let _ = Statement::from_bytes(&b);
    }
}

#[test]
fn every_part_moves_the_bytes() {
    let new = |from: u64, to: u64, c: &str, said: Said| Statement::new(&h(from), Some(&h(to)), Some(c), said).expect("good");
    let mut seen: Vec<Vec<u8>> = all_statements().iter().map(Statement::to_bytes).collect();
    seen.extend(
        [
            new(0xd, TO, &conn(), told(None)),
            new(FROM, 0xd, &conn(), told(None)),
            new(TO, FROM, &conn(), told(None)),
            new(FROM, TO, &h(5), told(None)),
            new(FROM, TO, &h(5), Said::Separate),
            new(TO, FROM, &conn(), Said::Separate),
            stmt(Said::Message { id: h(1), reply_to: None, content: h(4) }),
            stmt(Said::Confirm { rev: 8, nonce: h(1), peer_nonce: None, card: h(8) }),
            stmt(Said::Limit { rev: 2, bytes: 5_000_000, was: 5_000_000, saw: 0 }),
            stmt(Said::Limit { rev: 1, bytes: 5_000_001, was: 5_000_000, saw: 0 }),
            stmt(Said::Card(Card { name: "onet".to_string(), desc: "wo".to_string(), ..card() })),
            stmt(Said::Card(Card { inbox_epoch: 6, ..card() })),
            stmt(Said::Card(Card { inbox_not_after: 8, ..card() })),
            stmt(Said::Card(Card { relays: vec!["wss://a.example".to_string()], ..card() })),
        ]
        .iter()
        .map(Statement::to_bytes),
    );
    let n = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), n);
}

#[test]
fn a_statement_that_binds_too_little_is_refused() {
    let (a, b, c) = (h(FROM), h(TO), conn());
    let bad = [
        (&a, None, Some(&c), told(None)),
        (&a, Some(&b), None, told(None)),
        (&a, Some(&a), Some(&c), told(None)),
        (&a, Some(&b), None, Said::Separate),
        (&a, Some(&b), None, Said::Limit { rev: 1, bytes: 5_000, was: 5_000_000, saw: 0 }),
        (&a, Some(&b), None, Said::Rekey { gen: 2, key: h(9) }),
        (&a, None, None, Said::Receipt { digest: h(9) }),
        (&a, Some(&b), None, Said::Card(card())),
        (&a, None, Some(&c), Said::Card(card())),
        (&a, Some(&b), None, confirm(Some(2))),
        (&a, Some(&b), Some(&c), confirm(None)),
        (&a, Some(&b), Some(&c), confirm(Some(3))),
        (&a, Some(&b), Some(&connection(&h(1), &h(1))), confirm(Some(1))),
        (&a, Some(&b), None, Said::Confirm { rev: 0, nonce: h(1), peer_nonce: None, card: h(8) }),
        (&a, Some(&b), Some(&c), told(Some(1))),
        (&a, Some(&b), Some(&c), Said::Rekey { gen: 2, key: a.clone() }),
        (&a, Some(&b), Some(&c), Said::Rekey { gen: 2, key: b.clone() }),
        (&a, Some(&b), Some(&c), Said::Limit { rev: 0, bytes: 5_000, was: 5_000_000, saw: 0 }),
        (&a, None, None, Said::Card(Card { rev: 0, ..card() })),
        (&a, None, None, Said::Card(Card { name: String::new(), ..card() })),
        (&a, None, None, Said::Card(Card { name: "\u{61c}one".to_string(), ..card() })),
        (&a, None, None, Said::Card(Card { relays: vec![], ..card() })),
    ];
    for (from, to, c, said) in bad {
        let s = Statement::new(from, to.map(String::as_str), c.map(String::as_str), said);
        assert!(s.is_err(), "{s:?}");
    }
    // a card's body names the key it is signed with
    let mut other = stmt(Said::Card(card())).to_bytes();
    let at = other.windows(64).rposition(|w| w == h(FROM).as_bytes()).expect("in the body");
    other[at + 63] = b'c';
    assert!(Statement::from_bytes(&other).is_err());
}

#[test]
fn a_statement_has_one_receipt() {
    let s = stmt(told(None));
    let r = s.receipt().expect("a message has one");
    assert_eq!((r.from(), r.to(), r.conn()), (h(TO).as_str(), Some(h(FROM).as_str()), s.conn()));
    assert_eq!(*r.said(), Said::Receipt { digest: s.digest() });
    assert!(r.receipt().is_none() && stmt(Said::Card(card())).receipt().is_none());
    assert_eq!(stmt(confirm(None)).receipt().expect("one").conn(), None);
}

#[test]
fn a_reference_is_what_is_said_once() {
    let same = |a: Said, b: Said| stmt(a).reference() == stmt(b).reference();
    assert!(same(told(None), Said::Message { id: h(1), reply_to: Some(h(2)), content: h(4) }));
    assert!(same(Said::Limit { rev: 1, bytes: 5_000, was: 5_000_000, saw: 0 }, Said::Limit { rev: 1, bytes: 6_000, was: 5_000_000, saw: 0 }));
    assert!(same(Said::Rekey { gen: 2, key: h(5) }, Said::Rekey { gen: 2, key: h(6) }));
    assert!(same(Said::Card(card()), Said::Card(Card { inbox_pk: h(9), ..card() })));
    assert!(!same(Said::Limit { rev: 1, bytes: 5_000, was: 5_000_000, saw: 0 }, Said::Limit { rev: 2, bytes: 5_000, was: 5_000_000, saw: 0 }));
    assert!(!same(confirm(Some(2)), Said::Confirm { rev: 7, nonce: h(1), peer_nonce: Some(h(2)), card: h(9) }));
    assert!(!same(confirm(Some(2)), Said::Confirm { rev: 8, nonce: h(1), peer_nonce: Some(h(2)), card: h(8) }));
    let refs: BTreeSet<String> = all_statements().iter().map(Statement::reference).collect();
    // the two cards and the two messages share theirs
    assert_eq!(refs.len(), all_statements().len() - 2);
}

/// The table every run and every key record names, and nothing in it that a
/// restore may change.
#[test]
fn the_founding_table_hash_is_pinned() {
    let seat = |m: &str, pk: u64, nostr: u64| crate::MemberIdentity {
        member: m.to_string(),
        identity_pk: h(pk),
        nostr_pk: h(nostr),
        vault_pk: String::new(),
    };
    let table = [seat("one", 1, 8), seat("two", 2, 9)];
    let pre = [l("molt-dip-table-v1"), le(2), ls(&["one", &h(1), "two", &h(2)])].concat();
    let want: [u8; 32] = Sha256::digest(&pre).into();
    assert_eq!(founding_table_hash(&table), want);
    assert_eq!(founding_table_hash(&[seat("one", 1, 7), seat("two", 2, 7)]), want, "a device key is no part of it");
    let swapped = [table[1].clone(), table[0].clone()];
    assert_ne!(founding_table_hash(&swapped), want, "seats are counted in this order");
}

/// What a served state must not smuggle in: every kept key record proves
/// itself, a replaced one too.
#[test]
fn a_kept_key_that_proves_nothing_is_seen() {
    let mut l = List::new();
    took(&mut l, 1, &init(1, "first"));
    assert!(keys_proven(&l, &rule()), "no key, nothing to prove");
    took(&mut l, 2, &key_set_of(1, 1, 5));
    took(&mut l, 3, &init(2, "planned"));
    took(&mut l, 4, &key_set_of(2, 3, 6));
    assert!(keys_proven(&l, &rule()));
    let keys: Vec<usize> = (0..l.len()).filter(|i| l[*i].1["op"] == "key_set").collect();
    assert_eq!(keys.len(), 2);
    for at in keys {
        for bad in [h(77), "zz".to_string()] {
            let mut forged = l.clone();
            forged[at].1["dao"][0] = json!(bad);
            assert!(!keys_proven(&forged, &rule()), "{at} {bad}");
        }
        let mut short = l.clone();
        short[at].1["attest"].as_array_mut().expect("a list").pop();
        assert!(!keys_proven(&short, &rule()), "{at}: a seat is missing");
    }
}

/// Two DAOs vote in any order, and each hears of the other at once: the limit
/// is the last number both stood behind, and both compute it.
#[test]
fn the_limit_is_the_last_one_agreed() {
    let mut r = 7_u64;
    let mut roll = |n: u64| {
        r = r.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (r >> 33) % n
    };
    for _ in 0..400 {
        let mut said: [Option<LimitTerms>; 2] = [None, None];
        let mut agreed = LIMIT_DEFAULT;
        for _ in 0..12 {
            let me = usize::from(roll(2) == 0);
            let bytes = 1_024 + u32::try_from(roll(3)).expect("small");
            let rev = |t: Option<LimitTerms>| t.map_or(0, |t| t.rev);
            said[me] = Some(LimitTerms { rev: rev(said[me]) + 1, bytes, was: agreed, saw: rev(said[1 - me]) });
            if said[1 - me].is_some_and(|t| t.bytes == bytes) {
                agreed = bytes;
            }
            assert_eq!([agreed_limit(said[0], said[1]), agreed_limit(said[1], said[0])], [agreed; 2], "{said:?}");
        }
    }
}

/// Mail in any order, votes that cross any number of times: once all is there
/// both sides say the same, and never more than each voted for.
#[test]
fn both_sides_end_with_one_limit_in_any_order() {
    let mut r = 11_u64;
    let mut roll = |n: usize| {
        r = r.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(r >> 33).expect("fits") % n
    };
    for _ in 0..2_000 {
        let mut said: [Option<LimitTerms>; 2] = [None, None];
        // what each has of the other, and what is under way to it
        let mut seen: [Option<LimitTerms>; 2] = [None, None];
        let mut mail: [Vec<LimitTerms>; 2] = [Vec::new(), Vec::new()];
        let hear = |seen: &mut Option<LimitTerms>, t: LimitTerms| {
            if seen.map_or(true, |old| old.rev < t.rev) {
                *seen = Some(t);
            }
        };
        for _ in 0..16 {
            let me = roll(2);
            if roll(2) == 0 {
                let bytes = 1_024 + u32::try_from(roll(3)).expect("small");
                let rev = |t: Option<LimitTerms>| t.map_or(0, |t| t.rev);
                let t = LimitTerms { rev: rev(said[me]) + 1, bytes, was: agreed_limit(said[me], seen[me]), saw: rev(seen[me]) };
                said[me] = Some(t);
                mail[1 - me].push(t);
            } else if !mail[me].is_empty() {
                let i = roll(mail[me].len());
                let t = mail[me].swap_remove(i);
                hear(&mut seen[me], t);
            }
            for me in [0, 1] {
                let own = said[me].map_or(LIMIT_DEFAULT, |t| t.bytes.max(t.was));
                assert!(agreed_limit(said[me], seen[me]) <= own, "{said:?} {seen:?}");
            }
        }
        for me in [0, 1] {
            mail[me].drain(..).for_each(|t| hear(&mut seen[me], t));
        }
        let ends = [0, 1].map(|me| agreed_limit(said[me], seen[me]));
        assert_eq!(ends[0], ends[1], "{said:?}");
    }
}

/// Both vote for one number, and each goes on before it knows that.
#[test]
fn with_nothing_in_common_the_smallest_number_holds() {
    let t = |rev, bytes, was, saw| Some(LimitTerms { rev, bytes, was, saw });
    let first = t(1, 3_000, LIMIT_DEFAULT, 0);
    let b = t(2, 2_000, agreed_limit(first, first), 1);
    let a = t(2, 4_000, agreed_limit(first, None), 0);
    assert_eq!((a, b), (t(2, 4_000, LIMIT_DEFAULT, 0), t(2, 2_000, 3_000, 1)));
    assert_eq!([agreed_limit(a, b), agreed_limit(b, a)], [2_000; 2]);
    // the default of old lifts nothing
    let (ours, theirs) = (t(2, 2_000, 3_000, 1), t(9, 7_777, LIMIT_DEFAULT, 9));
    assert_eq!([agreed_limit(ours, theirs), agreed_limit(theirs, ours)], [2_000; 2]);
}

/// Nobody lifts a limit by saying what it was.
#[test]
fn a_false_past_lifts_no_limit() {
    let t = |rev, bytes, was, saw| Some(LimitTerms { rev, bytes, was, saw });
    for was in [1_024, 50_000_000] {
        assert!(agreed_limit(None, t(1, 1_025, was, 0)) <= LIMIT_DEFAULT);
        let ours = t(2, 3_000, 2_000, 1);
        for saw in [0, 1, 2] {
            let limit = agreed_limit(ours, t(9, 1_025, was, saw));
            assert!(limit <= 3_000, "{limit}");
        }
    }
}

/// Two votes that cross change nothing.
#[test]
fn crossing_limits_change_nothing() {
    let t = |rev, bytes, was, saw| Some(LimitTerms { rev, bytes, was, saw });
    let (a, b) = (t(1, 2_000, LIMIT_DEFAULT, 0), t(1, 3_000, LIMIT_DEFAULT, 0));
    assert_eq!([agreed_limit(a, b), agreed_limit(b, a)], [LIMIT_DEFAULT; 2]);
    let (a, b) = (t(3, 2_000, 9_000, 1), t(3, 3_000, 9_000, 1));
    assert_eq!([agreed_limit(a, b), agreed_limit(b, a)], [9_000; 2]);
}
