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
        home: None,
    }
}

const TENANT: &str = "0a1b2c3d-0000-4000-8000-000000000001";
pub(super) const TEAMS_BOT: &str = "00000000000000b2";
pub(super) const EMAIL_BOT: &str = "00000000000000b3";

/// `v` with the bot, the customer and the context id of that messenger.
fn theirs(provider: &str) -> Event {
    let (bot, account, context) = match provider {
        "teams" => (TEAMS_BOT, format!("{TENANT}/0a1b2c3d-0000-4000-8000-0000000000aa"), teams_contact().context.0),
        _ => (EMAIL_BOT, "help@dao.example".to_string(), email_contact().context.0),
    };
    let context_id = context_id(&SECRET, provider, &account, &context);
    Event { bot: bot.into(), customer: customer_id(bot, &context_id), context_id, ..message() }
}

fn chat_contact(bot: &str, account: &str, provider: &str, context: &str) -> Contact {
    let customer = customer_id(bot, &context_id(&SECRET, provider, account, context));
    Contact { bot: bot.into(), customer, context: t(context), ..contact(None, true) }
}

pub(super) fn teams_contact() -> Contact {
    let account = format!("{TENANT}/0a1b2c3d-0000-4000-8000-0000000000aa");
    let context = format!("{TENANT}/0a1b2c3d-0000-4000-8000-0000000000bb");
    Contact { username: Some(t("zoe@firm.example")), home: Some(t(TENANT)), ..chat_contact(TEAMS_BOT, &account, "teams", &context) }
}

pub(super) fn email_contact() -> Contact {
    Contact { username: Some(t("zoe@firm.example")), ..chat_contact(EMAIL_BOT, "help@dao.example", "email", "zoe@firm.example") }
}

/// The customer deleted a message in Teams.
pub(super) fn teams_event() -> Event {
    let e = theirs("teams");
    let edits = Some(event_id(&e.bot, &e.context_id, 1, "m:1798200000123"));
    Event { provider_event: "e:1798200000123:1798200060456".into(), edits, text: None, omitted: Some(DELETED.into()), ..e }
}

pub(super) fn email_event() -> Event {
    Event { provider_event: format!("m:{}", "ab".repeat(32)), text: Some(t("Subject: hello\n\nGrüße")), ..theirs("email") }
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
    for c in [contact(Some("zoe_example"), true), contact(None, false), teams_contact(), email_contact()] {
        signed.push(entry("contact", val(serde_json::to_value(&c)), c.signed_bytes(RID), json!({})));
    }
    for e in [message(), answered(), edit(), caption(), teams_event(), email_event()] {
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
            "whole_part": { "text": "Grüße", "files": ["66".repeat(32), "77".repeat(32)], "digest": whole_part(Some("Grüße"), &[&"66".repeat(32), &"77".repeat(32)]) },
            "whole_part_of_files": { "text": null, "files": ["66".repeat(32)], "digest": whole_part(None, &[&"66".repeat(32)]) },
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
    teams_contact().check("teams").expect("contact");
    email_contact().check("email").expect("contact");
    teams_event().check("teams").expect("event");
    email_event().check("email").expect("event");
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
    each(&teams_contact(), Contact::signed_bytes);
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

/// The home is added at the end, and only where there is one.
#[test]
fn only_a_contact_with_a_home_has_more_bytes() {
    let without = Contact { home: None, ..teams_contact() };
    let mut want = without.signed_bytes(RID);
    put_all(&mut want, &["home", TENANT]);
    assert_eq!(teams_contact().signed_bytes(RID), want);
    let v = serde_json::to_value(&without).expect("json");
    assert!(v.get("home").is_none());
    assert_eq!(serde_json::from_value::<Contact>(v).expect("read"), without);
    for (home, ok) in [("", false), ("a", true), (&"a".repeat(HOME_MAX), true), (&"a".repeat(HOME_MAX + 1), false), ("ü", false), ("a\nb", false), ("a firm", true)] {
        assert_eq!(Contact { home: Some(t(home)), ..without.clone() }.check("teams").is_ok(), ok, "{home}");
    }
}

/// A chat of Teams or a mail address has one spelling.
#[test]
fn a_context_has_one_spelling() {
    let id = "0a1b2c3d-0000-4000-8000-000000000001";
    let two = |a: &str, b: &str| format!("{a}/{b}");
    for (context, ok) in [
        (two(id, id), true),
        (two(id, &id.to_uppercase()), false),
        (two(id, &id[1..]), false),
        (two(id, &id.replace('-', "")), false),
        (two(id, "0a1b2c3d0-000-4000-8000-000000000001"), false),
        (two(id, "0a1b2c3g-0000-4000-8000-000000000001"), false),
        (format!("{id}/{id}/{id}"), false),
        (id.to_string(), false),
    ] {
        assert_eq!(check_context("teams", &context).is_ok(), ok, "{context}");
    }
    let long = |n: usize| format!("{}@b.example", "a".repeat(n - 10));
    for (context, ok) in [
        ("zoe@firm.example".to_string(), true),
        ("Zoe@firm.example".to_string(), false),
        ("zoe".to_string(), false),
        ("@firm.example".to_string(), false),
        ("zoe@".to_string(), false),
        ("zoe@a@b".to_string(), false),
        ("zo\u{eb}@firm.example".to_string(), false),
        ("zo e@firm.example".to_string(), false),
        (long(254), true),
        (long(255), false),
    ] {
        assert_eq!(check_context("email", &context).is_ok(), ok, "{context}");
    }
    check_context("other", &"a".repeat(PROVIDER_ID_MAX)).expect("the longest id");
    assert!(check_context("other", &"a".repeat(PROVIDER_ID_MAX + 1)).is_err());
    assert!(Contact { username: Some(t(&"a".repeat(320))), ..contact(None, true) }.check("telegram").is_ok());
    assert!(Contact { username: Some(t(&"a".repeat(321))), ..contact(None, true) }.check("telegram").is_err());
}

/// What a messenger calls a message, and what an edit of it names.
#[test]
fn an_event_id_is_its_messengers() {
    let first = |e: &Event, id: &str| Some(event_id(&e.bot, &e.context_id, e.gen, id));
    let of = |e: Event, id: &str, edits: Option<String>| Event { provider_event: id.into(), edits, text: Some(t("x")), omitted: None, ..e };
    let teams = teams_event();
    let big = u64::MAX;
    let its = first(&teams, &format!("m:{big}"));
    for (id, edits, ok) in [
        (format!("m:{big}"), None, true),
        (format!("m:{big}"), its.clone(), false),
        (format!("e:{big}:5"), its.clone(), true),
        (format!("e:{big}:5"), None, false),
        ("e:17:5".to_string(), its.clone(), false),
        (format!("e:{big}"), its.clone(), false),
        (format!("e:{big}:5:6"), its.clone(), false),
        (format!("e:{big}:05"), its, false),
        ("m:0".to_string(), None, false),
        ("m:+7".to_string(), None, false),
        ("m:18446744073709551616".to_string(), None, false),
        ("ab".repeat(32), None, false),
    ] {
        assert_eq!(of(teams.clone(), &id, edits).check("teams").is_ok(), ok, "{id}");
    }
    assert!(of(message(), "m:4294967296", None).check("telegram").is_err(), "that one counts in 32 bits");
    let mail = email_event();
    let id = mail.provider_event.clone();
    for (id, edits, ok) in [
        (id.clone(), None, true),
        (id.clone(), first(&mail, &id), false),
        (id.to_uppercase(), None, false),
        ("m:17".to_string(), None, false),
        (format!("e{}", &id[1..]), first(&mail, &id), false),
    ] {
        assert_eq!(of(mail.clone(), &id, edits).check("email").is_ok(), ok, "{id}");
    }
}

/// `deleted` is an edit and says nothing else.
#[test]
fn a_deleted_message_is_an_edit_without_content() {
    let gone = teams_event();
    gone.check("teams").expect("deleted");
    let first = Event { provider_event: "m:1798200000123".into(), edits: None, ..gone.clone() };
    for bad in [first, Event { text: Some(t("x")), ..gone.clone() }, Event { files: edit().files, ..gone.clone() }, Event { omitted_why: Some(OMITTED_WHY[1].into()), ..gone }] {
        assert!(bad.check("teams").is_err(), "{bad:?}");
    }
}

/// Text and files of a whole part do not run together.
#[test]
fn a_whole_part_names_text_and_files() {
    let (a, b) = ("66".repeat(32), "77".repeat(32));
    let all = [whole_part(None, &[&a]), whole_part(Some(&a), &[]), whole_part(Some("x"), &[&a, &b]), whole_part(Some("x"), &[&b, &a]), whole_part(Some("x"), &[&a])];
    assert_eq!(all.iter().collect::<std::collections::BTreeSet<_>>().len(), all.len());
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

/// What a member types is held to a narrower rule than what a bridge brings.
#[test]
fn an_address_is_checked_as_typed() {
    for good in ["a@b.org", "ann.o'neil+news_1-x@mail.example.co", "a@xn--bcher-kva.example", &format!("{}@b.org", "a".repeat(64))] {
        assert!(is_typed_address(good) && is_address(good), "{good}");
    }
    let long = format!("a@{}.org", ["b".repeat(63), "c".repeat(63), "d".repeat(63), "e".repeat(56)].join("."));
    assert!(long.len() == 254 && is_typed_address(&long));
    let too_long = format!("a{long}");
    let (name, label) = (format!("{}@b.org", "a".repeat(65)), format!("a@{}.org", "b".repeat(64)));
    for bad in [
        "", "a", "@b.org", "a@", "a@b", "a@b@c.org", "A@b.org", "a,b@c.org", "a b@c.org", ".a@b.org", "a.@b.org", "a..b@c.org", "a@.org",
        "a@b..org", "a@b.org.", "a@-b.org", "a@b-.org", "a@b.1", "a@1.2.3.4", "a@b_c.org", "a@b\u{fc}cher.example", "\u{430}@b.org", "\"a\"@b.org",
        "a@[1.2.3.4]", "a@b.org\n", &too_long, &name, &label,
    ] {
        assert!(!is_typed_address(bad), "{bad}");
    }
    assert!(is_address("a,b@c"), "the bridge's rule stays wide");
}
