use super::*;
use serde_json::{json, Value};

const DIGEST: &str = "1a6133e49b30142c14ce2d29e955fa8f2f9bd9a91063f4862039ed786553f6b3";
const BYTES: &str = "170000006d6f6c742d637573746f6d65722d6578706f72742d763120000000000102030405060708090a0b0c0d0e0f10\
1112131415161718191a1b1c1d1e1f0800000074656c656772616d0900000031313032303135343308000000c05a2e6b\
0000000004000000030000000a000000313030303030303030370100000001010000000003000000416e6e000000000a\
00000035303030303030303031010000000101000000010d0000005a6fc3ab20426569737069656c0b0000007a6f655f\
6578616d706c65020000003939010000000201000000010000000000000000";

fn vector() -> Value {
    json!({
        "format": FORMAT,
        "salt": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        "provider": "telegram",
        "account": "110201543",
        "made_at": 1_798_200_000u64,
        "customers": [
            { "context": "1000000007", "state": "active", "reachable": false, "name": "Ann", "username": null },
            { "context": "5000000001", "state": "active", "reachable": true, "name": "Zoë Beispiel", "username": "zoe_example" },
            { "context": "99", "state": "blocked", "reachable": true, "name": "", "username": null },
        ],
        "digest": DIGEST,
    })
}

fn read(v: &Value) -> Result<Export, String> {
    Export::read(&serde_json::to_vec(v).expect("json"))
}

#[test]
fn the_agreed_vector_holds() {
    let list = read(&vector()).expect("the agreed file");
    assert_eq!(hex::encode(list.digest_bytes()), BYTES);
    assert_eq!(list.computed_digest(), DIGEST);
    assert_eq!(serde_json::to_value(&list).expect("json"), vector());
}

/// `change`d, with the digest it then has, so only the rule itself refuses it.
fn redone(change: impl Fn(&mut Export)) -> Result<Export, String> {
    let mut list = read(&vector()).expect("good");
    change(&mut list);
    list.digest = list.computed_digest();
    read(&serde_json::to_value(&list).expect("json"))
}

#[test]
fn a_broken_rule_is_refused() {
    let mut other = vector();
    other["made_at"] = json!(1);
    assert_eq!(read(&other).expect_err("another content"), "digest: does not fit");
    assert_eq!(redone(|l| l.customers.swap(0, 1)).expect_err("order"), "customer 2: order");
    assert_eq!(redone(|l| l.customers[1] = l.customers[0].clone()).expect_err("twice"), "customer 2: order");
    for context in ["", "0", "-0", "+5", "007", "1.0", " 1", "9223372036854775808", "one"] {
        assert_eq!(redone(|l| l.customers[0].context.0 = context.into()).expect_err(context), "customer 1: context");
    }
    redone(|l| l.customers[0].context.0 = "-100".into()).expect("a sign may stand");
    redone(|l| l.customers[0].name.0 = "é".repeat(512)).expect("1,024 bytes");
    assert_eq!(redone(|l| l.customers[0].name.0 = "é".repeat(513)).expect_err("name"), "customer 1: name");
    for u in [String::new(), "a".repeat(65), "@ann".to_string()] {
        assert_eq!(redone(|l| l.customers[0].username = Some(ExtText(u.clone()))).expect_err(&u), "customer 1: username");
    }
    assert!(redone(|l| l.salt = "00".into()).is_err());
    assert!(redone(|l| l.salt = "AB".repeat(32)).is_err());
    assert!(redone(|l| l.provider = "other".into()).is_err());
    assert!(redone(|l| l.account = "0110201543".into()).is_err());
    assert!(redone(|l| l.format = "molt-customer-export-v2".into()).is_err());
    let many = |n: u64| {
        redone(|l| {
            let one = l.customers[0].clone();
            l.customers = (0..n).map(|i| Exported { context: ExtText((10_000 + i).to_string()), ..one.clone() }).collect();
        })
    };
    many(1_024).expect("the most");
    assert_eq!(many(1_025).expect_err("one more"), "customers: at most 1024");
}

#[test]
fn an_unknown_or_missing_field_is_refused() {
    for at in ["", "/customers/0"] {
        let fields: Vec<String> = vector().pointer(at).and_then(Value::as_object).expect("object").keys().cloned().collect();
        for f in fields {
            let mut less = vector();
            less.pointer_mut(at).and_then(Value::as_object_mut).expect("object").remove(&f);
            assert!(read(&less).is_err(), "without {f}");
        }
        let mut more = vector();
        more.pointer_mut(at).and_then(Value::as_object_mut).expect("object").insert("x".into(), json!(1));
        assert!(read(&more).is_err());
    }
    let mut left = vector();
    left["customers"][0]["state"] = json!("ended");
    assert_eq!(read(&left).expect_err("state"), "line 1: not a customer export");
}

fn typed(all: &[&str]) -> Result<Export, String> {
    let all: Vec<String> = all.iter().map(|a| (*a).to_string()).collect();
    Export::of_addresses("noreply@example.org", &all, &[7; 32], 1_798_200_000)
}

/// A member's addresses make a list every seat reads like a bridge's.
#[test]
fn a_list_of_addresses_is_an_export() {
    let list = typed(&["zoe@example.org", " Ann@Example.org ", "ann@example.org"]).expect("a list");
    let who: Vec<&str> = list.customers.iter().map(|c| c.context.0.as_str()).collect();
    assert_eq!(who, ["ann@example.org", "zoe@example.org"], "small, sorted, each once");
    assert!(list.customers.iter().all(|c| c.reachable && c.name.0.is_empty() && c.username.is_none() && c.state == ImportState::Active));
    assert_eq!(Export::read(&serde_json::to_vec(&list).expect("json")), Ok(list));
    assert_eq!(typed(&["noreply@example.org"]).expect_err("itself"), "address 1: the bot's own");
    assert_eq!(typed(&["a@b.org", "a b@c.org"]).expect_err("a blank"), "address 2: no plain mail address");
    assert!(typed(&[]).is_err());
    let many: Vec<String> = (0..65).map(|n| format!("a{n}@b.org")).collect();
    assert!(typed(&many.iter().map(String::as_str).collect::<Vec<_>>()).is_err(), "one part at most");
    assert!(redone(|l| l.provider = "teams".into()).is_err(), "another messenger's ids");
}

const TENANT: &str = "0a0a0a0a-0000-4000-8000-000000000001";
const ANN: &str = "0c0c0c0c-0000-4000-8000-00000000000a";
const BEA: &str = "0c0c0c0c-0000-4000-8000-00000000000b";

fn people(lines: &[&str]) -> Result<Export, String> {
    let lines: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
    Export::of_people(&format!("{TENANT}/0b0b0b0b-0000-4000-8000-000000000002"), &lines, &[7; 32], 1_798_200_000)
}

/// Colleagues a member typed: the id, then the name, as a table gives them.
#[test]
fn a_list_of_people_is_an_export() {
    let list = people(&[&format!("{BEA},\"Bea Example\""), "", &format!(" {} \tAnn, Example ", ANN.to_uppercase())]).expect("a list");
    let who: Vec<_> = list.customers.iter().map(|c| (c.context.0.clone(), c.name.0.as_str())).collect();
    assert_eq!(who, [(format!("{TENANT}/{ANN}"), "Ann, Example"), (format!("{TENANT}/{BEA}"), "Bea Example")]);
    assert_eq!((list.provider.as_str(), list.customers.iter().all(|c| c.state == ImportState::Active)), ("teams", true));
    assert_eq!(Export::read(&serde_json::to_vec(&list).expect("json")), Ok(list));
    assert_eq!(people(&[&format!("{TENANT}/{ANN} Ann")]).expect("the long form").customers[0].context.0, format!("{TENANT}/{ANN}"));
}

/// One wrong line refuses the whole list and is named.
#[test]
fn a_wrong_line_is_named() {
    let ann = format!("{ANN} Ann");
    let other = "0d0d0d0d-0000-4000-8000-000000000003";
    for (line, why) in [
        (format!("{other}/{BEA} Bea"), "of another organisation than the bot"),
        ("Bea Example".to_string(), "begins with no user object id"),
        (BEA.to_string(), "no name"),
        (format!("{BEA} B\u{7}a"), "no plain name"),
        (format!("{BEA} {}", "é".repeat(513)), "no plain name"),
        (format!("{ANN} Another"), "the same person twice"),
    ] {
        assert_eq!(people(&[&ann, "", &line]).expect_err(&line), format!("line 3: {why}"));
    }
    assert_eq!(people(&["", " "]).expect_err("nobody"), "people: 1 to 1024");
    let many = |n: u32| (0..n).map(|i| format!("0c0c0c0c-0000-4000-8000-{i:012x} P{i}")).collect::<Vec<_>>();
    let of = |n| people(&many(n).iter().map(String::as_str).collect::<Vec<_>>());
    assert!(of(1_024).is_ok());
    assert_eq!(of(1_025).expect_err("one more"), "people: 1 to 1024");
    // whoever made the file
    let mut list = people(&[&ann]).expect("a list");
    list.customers[0].context.0 = format!("{other}/{ANN}");
    list.digest = list.computed_digest();
    assert_eq!(list.check().expect_err("another"), "customer 1: of another organisation than the bot");
}

/// Teams ids go into the digest as every other does.
#[test]
fn the_digest_of_a_teams_list_is_pinned() {
    assert_eq!(people(&[&format!("{ANN} Ann")]).expect("a list").digest, "e760405c03b6661258be4ffc554a7d65aa8a534549ff5e973aebf9966f1ba77a");
}
