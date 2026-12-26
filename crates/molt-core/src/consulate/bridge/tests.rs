use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};

const FILE: &str = include_str!("../../../tests/bridge_vectors_v1.json");
pub(super) const RID: &str = "5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";
pub(super) const BOT: &str = "00000000000000b1";
pub(super) const SECRET: [u8; 32] = [0x11; 32];
const CODE: [u8; 32] = [0x22; 32];
pub(super) const MACHINE: [u8; 32] = [0x33; 32];
const CHAT: &str = "5000000001";

pub(super) fn t(s: &str) -> ExtText {
    ExtText(s.to_string())
}

fn chat_id() -> String {
    context_id(&SECRET, "telegram", "110201543", CHAT)
}

fn customer() -> String {
    customer_id(BOT, &chat_id())
}

pub(super) fn redemption() -> Redemption {
    Redemption {
        bot: BOT.into(),
        op: "44".repeat(32),
        invite: "00000000000000e1".into(),
        code: KeyText(hex::encode(CODE)),
        context: t(CHAT),
        gen: 1,
    }
}

pub(super) fn contact(username: Option<&str>, reachable: bool) -> Contact {
    Contact {
        bot: BOT.into(),
        customer: customer(),
        context: t(CHAT),
        at_ms: 1_798_200_000_123,
        reachable,
        name: t("Zoë Beispiel"),
        username: username.map(t),
    }
}

pub(super) fn message() -> Event {
    Event {
        bot: BOT.into(),
        customer: customer(),
        context_id: chat_id(),
        gen: 1,
        provider_event: "m:17".into(),
        at: 1_798_200_000,
        edits: None,
        reply_to: None,
        text: Some(t("Grüße")),
        omitted: None,
        omitted_why: None,
        files: vec![],
    }
}

pub(super) fn edit() -> Event {
    let file = ExtFile { name: t("a.pdf"), mime: t("application/pdf"), size: 70_000, sha256: "66".repeat(32) };
    Event {
        gen: 2,
        provider_event: "e:17:1798200060:900".into(),
        at: 1_798_200_060,
        edits: Some(event_id(BOT, &chat_id(), 2, "m:17")),
        reply_to: Some(Target::Message { reference: "4711".into() }),
        text: None,
        omitted: Some("sticker".into()),
        files: vec![file],
        ..message()
    }
}

fn answered() -> Event {
    Event { provider_event: "m:18".into(), reply_to: Some(Target::Event { event: message().id() }), ..message() }
}

/// A caption whose file was too large to bring.
pub(super) fn caption() -> Event {
    Event { provider_event: "m:19".into(), omitted: Some("document".into()), omitted_why: Some("too_large".into()), ..message() }
}

pub(super) fn reports() -> Vec<Report> {
    let steps = [
        Step::Begun { parts: vec!["77".repeat(32), "88".repeat(32)] },
        Step::Accepted { part: 0, reference: "4711".into() },
        Step::Refused { part: 1, reason: t("too long") },
        Step::Uncertain { part: 1, reason: t("") },
        Step::Done,
        Step::Cancelled,
        Step::Expired,
        Step::CustomerLeft,
    ];
    steps.into_iter().map(|step| Report { bot: BOT.into(), action: "55".repeat(32), at: 1_798_200_100, step }).collect()
}

/// The shared file as this build makes it.
fn made() -> Value {
    let key = SigningKey::from_bytes(&MACHINE);
    let entry = |kind: &str, record: Value, bytes: Vec<u8>, more: Value| {
        let mut e = json!({
            "kind": kind,
            "record": record,
            "bytes": hex::encode(&bytes),
            "sha256": sha256_hex(&bytes),
            "sig": hex::encode(key.sign(&bytes).to_bytes()),
        });
        let more = more.as_object().expect("object").clone();
        e.as_object_mut().expect("object").extend(more);
        e
    };
    let val = |v: Result<Value, serde_json::Error>| v.expect("json");
    let mut signed = Vec::new();
    // a chat the DAO does not know, and one whose third generation ended
    for r in [redemption(), Redemption { gen: 4, ..redemption() }] {
        signed.push(entry("redemption", val(serde_json::to_value(&r)), r.signed_bytes(RID), json!({})));
    }
    for c in [contact(Some("zoe_example"), true), contact(None, false)] {
        signed.push(entry("contact", val(serde_json::to_value(&c)), c.signed_bytes(RID), json!({})));
    }
    for e in [message(), answered(), edit(), caption()] {
        let more = json!({ "event_id": e.id(), "event_digest": e.digest(RID) });
        signed.push(entry("event", val(serde_json::to_value(&e)), e.signed_bytes(RID), more));
    }
    for r in reports() {
        signed.push(entry("report", val(serde_json::to_value(&r)), r.signed_bytes(RID), json!({})));
    }
    json!({
        "about": "What a bridge and a DAO derive alike and what the machine key signs, version 1. Layouts: crates/molt-core/src/consulate/bridge.rs. All values are invented.",
        "republic_id": RID,
        "machine_secret": hex::encode(MACHINE),
        "machine_key": hex::encode(key.verifying_key().to_bytes()),
        "derived": {
            "bot": BOT,
            "context_secret": hex::encode(SECRET),
            "context_commitment": context_commitment(&SECRET),
            "provider": "telegram",
            "account": "110201543",
            "context": CHAT,
            "context_id": chat_id(),
            "customer": customer(),
            "code": hex::encode(CODE),
            "code_hash": code_hash(&CODE),
        },
        "omitted_words": OMITTED,
        "omitted_why_words": OMITTED_WHY,
        "signed": signed,
    })
}

/// A change here breaks every bridge: a new layout takes a new tag.
#[test]
fn the_shared_vectors_hold() {
    let made = made();
    let file: Value = serde_json::from_str(FILE).unwrap_or_default();
    assert!(made == file, "expected file:\n{}", serde_json::to_string_pretty(&made).expect("json"));
}

#[test]
fn the_vectors_pass_their_own_checks() {
    redemption().check("telegram").expect("redemption");
    assert_eq!(redemption().code_hash(), Some(code_hash(&CODE)));
    contact(Some("zoe_example"), true).check("telegram").expect("contact");
    contact(None, false).check("telegram").expect("contact");
    for e in [message(), answered(), edit(), caption()] {
        e.check("telegram").expect("event");
    }
    for r in reports() {
        r.check().expect("report");
    }
}

/// Every field, the republic included, reaches the signed bytes.
#[test]
fn no_field_stays_unsigned() {
    fn leaves(v: &Value, at: String, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => o.iter().for_each(|(k, v)| leaves(v, format!("{at}/{k}"), out)),
            Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| leaves(v, format!("{at}/{i}"), out)),
            _ => out.push(at),
        }
    }
    fn each<T: Serialize + serde::de::DeserializeOwned>(one: &T, bytes: impl Fn(&T, &str) -> Vec<u8>) {
        let good = bytes(one, RID);
        assert_ne!(good, bytes(one, "x"), "the republic");
        let v = serde_json::to_value(one).expect("json");
        let mut all = Vec::new();
        leaves(&v, String::new(), &mut all);
        for at in all {
            if at.ends_with("/step") || at.ends_with("/to") {
                continue;
            }
            let mut other = v.clone();
            let x = other.pointer_mut(&at).expect("there");
            *x = match &*x {
                Value::Bool(b) => json!(!b),
                Value::Number(n) => json!(n.as_u64().expect("whole") + 1),
                Value::String(s) => json!(format!("{s}1")),
                _ => continue,
            };
            let other: T = serde_json::from_value(other).expect("still a record");
            assert_ne!(bytes(&other, RID), good, "{at}");
        }
    }
    each(&redemption(), Redemption::signed_bytes);
    each(&contact(Some("zoe_example"), true), Contact::signed_bytes);
    each(&edit(), Event::signed_bytes);
    each(&answered(), Event::signed_bytes);
    each(&caption(), Event::signed_bytes);
    reports().iter().for_each(|r| each(r, Report::signed_bytes));
    let kinds: std::collections::BTreeSet<_> = reports().iter().map(|r| r.signed_bytes(RID)).collect();
    assert_eq!(kinds.len(), 8);
}

/// The why is added at the end, and only where there is one: every other event
/// keeps its bytes and its JSON.
#[test]
fn only_an_event_with_a_why_has_more_bytes() {
    let without = Event { omitted_why: None, ..caption() };
    let mut want = without.signed_bytes(RID);
    put_all(&mut want, &["omitted_why", "too_large"]);
    assert_eq!(caption().signed_bytes(RID), want);
    let digests: std::collections::BTreeSet<_> = OMITTED_WHY.map(|w| Event { omitted_why: Some(w.into()), ..caption() }.digest(RID)).into_iter().chain([without.digest(RID)]).collect();
    assert_eq!(digests.len(), 4, "each is another content");
    let v = serde_json::to_value(&without).expect("json");
    assert!(v.get("omitted_why").is_none());
    assert_eq!(serde_json::from_value::<Event>(v).expect("read"), without);
}

#[test]
fn a_bad_record_is_refused() {
    let e = message();
    let files = |n| vec![edit().files[0].clone(); n];
    let bad = [
        Event { customer: "00000000000000c1".into(), ..e.clone() },
        Event { gen: 0, ..e.clone() },
        Event { provider_event: "m 17".into(), ..e.clone() },
        Event { provider_event: String::new(), ..e.clone() },
        Event { edits: Some("m:17".into()), ..e.clone() },
        Event { text: Some(t("")), ..e.clone() },
        Event { text: Some(t(&"a".repeat(TEXT_MAX + 1))), ..e.clone() },
        Event { text: None, ..e.clone() },
        Event { omitted: Some("a cat".into()), ..e.clone() },
        Event { omitted_why: Some("lost".into()), ..caption() },
        Event { omitted_why: Some(String::new()), ..caption() },
        Event { omitted: None, ..caption() },
        Event { edits: Some(e.id()), ..e.clone() },
        Event { edits: None, ..edit() },
        Event { gen: 1, ..edit() },
        Event { provider_event: "m:017".into(), ..e.clone() },
        Event { provider_event: "x:17".into(), ..e.clone() },
        Event { reply_to: Some(Target::Message { reference: String::new() }), ..e.clone() },
        Event { files: files(9), ..e.clone() },
    ];
    for b in bad {
        assert!(b.check("telegram").is_err(), "{b:?}");
    }
    Event { text: None, files: files(8), ..e }.check("telegram").expect("files alone");
    assert!(Contact { name: t(&"a".repeat(1_025)), ..contact(None, true) }.check("telegram").is_err());
    for context in ["007", "+7", "0", "7.0", "one"] {
        assert!(Contact { context: t(context), ..contact(None, true) }.check("telegram").is_err(), "{context}");
        assert!(Redemption { context: t(context), ..redemption() }.check("telegram").is_err(), "{context}");
        Contact { context: t(context), ..contact(None, true) }.check("other").expect("another messenger's");
    }
    Contact { context: t("-100"), ..contact(None, true) }.check("telegram").expect("a sign may stand");
    assert!(contact(Some(""), true).check("telegram").is_err());
    assert!(Redemption { gen: 0, ..redemption() }.check("telegram").is_err());
    assert!(Redemption { code: KeyText("22".into()), ..redemption() }.check("telegram").is_err());
    let r = reports().remove(0);
    for step in [
        Step::Begun { parts: vec![] },
        Step::Begun { parts: vec!["77".repeat(32); 64] },
        Step::Accepted { part: 63, reference: "1".into() },
        Step::Accepted { part: 0, reference: String::new() },
        Step::Refused { part: 0, reason: t(&"a".repeat(257)) },
    ] {
        assert!(Report { step, ..r.clone() }.check().is_err());
    }
    for step in [Step::Begun { parts: vec!["77".repeat(32); 63] }, Step::Accepted { part: 62, reference: "1".into() }] {
        Report { step, ..r.clone() }.check().expect("as many as a mark names");
    }
}

#[test]
fn a_target_nobody_knows_is_accepted() {
    let elsewhere = Target::Event { event: "99".repeat(32) };
    for to in [elsewhere, Target::Message { reference: "1".into() }] {
        Event { reply_to: Some(to), ..message() }.check("telegram").expect("shown as unknown");
    }
}

/// The fields part where they part, whatever stands in them.
#[test]
fn contexts_do_not_run_together() {
    assert_ne!(context_id(&SECRET, "a", "bc", "d"), context_id(&SECRET, "ab", "c", "d"));
    assert_ne!(context_id(&SECRET, "a", "b", "cd"), context_id(&SECRET, "a", "bc", "d"));
    assert_ne!(event_id(BOT, &chat_id(), 1, "m:1"), event_id(BOT, &chat_id(), 2, "m:1"));
}
