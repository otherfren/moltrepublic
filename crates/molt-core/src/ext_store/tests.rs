use super::*;
use serde_json::json;

const RID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY: &str = "00000000000000ab";
const IDEM: &str = "order 1";

fn h(c: &str) -> String {
    c.repeat(32)
}

fn t(s: &str) -> Option<ExtText> {
    Some(ExtText(s.to_string()))
}

fn x(s: &str) -> ExtText {
    ExtText(s.to_string())
}

fn file() -> ExtFile {
    ExtFile { name: x("a.txt"), mime: x("text/plain"), size: 3, sha256: h("cc") }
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

fn request() -> Request {
    let mut r = Request {
        id: String::new(),
        key: KEY.to_string(),
        gen: 2,
        idem: x(IDEM),
        about: None,
        salt: h("bb"),
        text: t("one"),
        json: None,
        files: vec![],
        key_sig: h("ee").repeat(2),
    };
    r.id = r.derived_id(RID);
    r
}

fn content() -> Content {
    let mut c = Content {
        version: String::new(),
        request: h("dd"),
        role: Role::Answer,
        salt: h("bb"),
        text: t("one"),
        json: None,
        files: vec![],
        by: "b".to_string(),
        at: 7,
        sig: h("ee").repeat(2),
    };
    c.version = c.derived_version(RID);
    c
}

fn intake() -> Intake {
    Intake { request: h("dd"), via: "b".to_string(), at: 7, epoch: 3, sig: h("ee").repeat(2) }
}

fn cancel() -> Cancel {
    Cancel {
        request: h("dd"),
        key: KEY.to_string(),
        gen: 2,
        key_sig: h("ff").repeat(2),
        via: "b".to_string(),
        at: 7,
        sig: h("ee").repeat(2),
    }
}

fn message() -> Message {
    let mut m = Message {
        id: String::new(),
        key: KEY.to_string(),
        epoch: 3,
        about: None,
        salt: h("bb"),
        text: t("one"),
        json: None,
        files: vec![],
        by: "b".to_string(),
        at: 7,
        sig: h("ee").repeat(2),
    };
    m.id = m.derived_id(RID);
    m
}

fn confirm() -> Confirm {
    Confirm {
        target: h("dd"),
        version: h("11"),
        key: KEY.to_string(),
        gen: 2,
        key_sig: h("ff").repeat(2),
        via: "b".to_string(),
        at: 7,
        sig: h("ee").repeat(2),
    }
}

fn mark() -> Mark {
    Mark {
        request: h("dd"),
        by: "b".to_string(),
        n: 9,
        stored: true,
        ack: false,
        closed: Some(Closed { kind: ClosedKind::Withdrawn, at: 7 }),
        released: vec![h("11"), h("22")],
        sig: h("ee").repeat(2),
    }
}

fn all() -> Vec<ExtRecord> {
    vec![
        ExtRecord::Request(request()),
        ExtRecord::Intake(intake()),
        ExtRecord::Cancel(cancel()),
        ExtRecord::Content(content()),
        ExtRecord::Mark(mark()),
        ExtRecord::Message(message()),
        ExtRecord::Confirm(confirm()),
    ]
}

#[test]
fn content_digest_bytes_are_pinned() {
    let mut want = ls(&["molt-ext-digest-v1", "one", "{\"a\":1}"]);
    want.extend_from_slice(&[1, 0, 0, 0]);
    want.extend(ls(&["a.txt", "text/plain"]));
    want.extend_from_slice(&[3, 0, 0, 0, 0, 0, 0, 0]);
    want.extend(l(&h("cc")));
    let json = t("{\"a\":1}");
    assert_eq!(content_digest_bytes(t("one").as_ref(), json.as_ref(), &[file()]), want);
    assert_eq!(
        content_digest(t("one").as_ref(), json.as_ref(), &[file()]),
        "d165b46fe2fb333fd3608f8846ae28f30fd8ddcab43a6a87457b3da94840eb12"
    );
    assert_eq!(
        content_digest(t("one").as_ref(), None, &[]),
        "2a4d2e2a74f1066ae007bd0de883625ba466460c04e62d6ef00fdc21f63b1042"
    );
    assert_ne!(
        content_digest(t("one").as_ref(), None, &[]),
        content_digest(None, t("one").as_ref(), &[])
    );
}

#[test]
fn request_id_bytes_are_pinned() {
    let digest = content_digest(t("one").as_ref(), None, &[]);
    assert_eq!(
        request_id_bytes(RID, KEY, IDEM, None, &h("bb"), &digest),
        ls(&["molt-ext-request-v1", RID, KEY, IDEM, "", &h("bb"), &digest])
    );
    assert_eq!(
        request_id_bytes(RID, KEY, IDEM, Some(&h("dd")), &h("bb"), &digest),
        ls(&["molt-ext-request-v1", RID, KEY, IDEM, &h("dd"), &h("bb"), &digest])
    );
    assert_eq!(request().id, "5eed8f84f2d92f1ecb6a461066d080f7ae2d8420cfca77bc89902ddbcae35a6a");
    assert_eq!(request_salt_bytes(RID, KEY, IDEM), ls(&[RID, KEY, IDEM]));
}

#[test]
fn about_moves_the_request_id() {
    let of = |about: Option<String>| {
        let mut r = Request { about, ..request() };
        r.id = r.derived_id(RID);
        assert_eq!(ExtRecord::Request(r.clone()).check(RID), Ok(()));
        r
    };
    assert_ne!(of(None).id, of(Some(h("dd"))).id);
    assert_ne!(of(Some(h("dd"))).id, of(Some(h("de"))).id);
    let text = String::from_utf8(ExtRecord::Request(of(Some(h("dd")))).to_bytes()).expect("json");
    assert!(text.contains(&format!("\"idem\":\"order 1\",\"about\":\"{}\",\"salt\"", h("dd"))), "{text}");
}

#[test]
fn message_bytes_are_pinned() {
    let u = |n: u64| n.to_le_bytes().to_vec();
    let digest = content_digest(t("one").as_ref(), None, &[]);
    let about = h("dd");
    for (given, bound) in [(None, ""), (Some(about.as_str()), about.as_str())] {
        assert_eq!(
            message_id_bytes(RID, KEY, given, &h("bb"), &digest),
            ls(&["molt-ext-message-id-v1", RID, KEY, bound, &h("bb"), &digest])
        );
    }
    assert_eq!(message().id, "018aea6bc2ca45e4b65e7bb7300525d273b682c168b8a6786d306bafac8a9048");
    let m = Message { about: Some(h("dd")), json: t("1"), files: vec![file()], ..message() };
    assert_eq!(
        m.signed_bytes(RID),
        [
            ls(&["molt-ext-message-v1", RID, &m.id, KEY]),
            u(3),
            ls(&[&h("dd"), &h("bb"), "one", "1"]),
            vec![1, 0, 0, 0],
            ls(&["a.txt", "text/plain"]),
            u(3),
            ls(&[&h("cc"), "b"]),
            u(7)
        ]
        .concat()
    );
    assert_eq!(
        key_confirm_bytes(RID, KEY, &h("dd"), &h("11")),
        ls(&["molt-ext-key-confirm-v1", RID, KEY, &h("dd"), &h("11")])
    );
    assert_eq!(
        confirm().signed_bytes(RID),
        [
            ls(&["molt-ext-confirm-v1", RID, &h("dd"), &h("11"), KEY]),
            u(2),
            ls(&[&h("ff").repeat(2), "b"]),
            u(7)
        ]
        .concat()
    );
    for (kind, name) in [(ClosedKind::Sent, "sent"), (ClosedKind::Dropped, "dropped")] {
        let m = Mark { closed: Some(Closed { kind, at: 7 }), ..mark() };
        let bytes = m.signed_bytes(RID);
        assert!(bytes.windows(l(name).len()).any(|w| w == l(name)));
        assert_eq!(serde_json::to_value(kind).expect("json"), name);
    }
}

#[test]
fn every_field_moves_the_message_id() {
    let other = |f: &dyn Fn(&mut Message)| {
        let mut m = message();
        f(&mut m);
        m.derived_id(RID)
    };
    let mut ids = vec![
        message().derived_id(RID),
        message().derived_id(&h("ab")),
        other(&|m| m.key = "00000000000000ac".to_string()),
        other(&|m| m.about = Some(h("dd"))),
        other(&|m| m.salt = h("bc")),
        other(&|m| m.text = t("two")),
        other(&|m| (m.text, m.json) = (None, t("1"))),
    ];
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n);
}

#[test]
fn version_id_bytes_are_pinned() {
    let digest = content_digest(t("one").as_ref(), None, &[]);
    assert_eq!(
        version_id_bytes(RID, &h("dd"), Role::Answer, &h("bb"), &digest),
        ls(&["molt-ext-answer-v1", RID, &h("dd"), "answer", &h("bb"), &digest])
    );
    assert_eq!(content().version, "ca599c135c98e8eadccc18ecc6d193a3baa342ef468b4db43c49cebe9364bb38");
    let approach = Content { role: Role::Approach, ..content() };
    assert_eq!(
        approach.derived_version(RID),
        "24b3c71bb93100511d68c198dcd88bdc171a99f9c9eca335d3ca7f3c7169f5d1"
    );
}

#[test]
fn every_field_moves_the_id() {
    let r = request();
    let other = |f: &dyn Fn(&mut Request)| {
        let mut r = request();
        f(&mut r);
        r.derived_id(RID)
    };
    let mut ids = vec![
        r.derived_id(RID),
        r.derived_id(&h("ab")),
        other(&|r| r.key = "00000000000000ac".to_string()),
        other(&|r| r.idem = x("order 11")),
        other(&|r| r.salt = h("bc")),
        other(&|r| r.text = t("two")),
        other(&|r| r.text = None),
        other(&|r| r.json = t("1")),
        other(&|r| r.files = vec![file()]),
        other(&|r| r.files = vec![file(), file()]),
        other(&|r| r.files = vec![ExtFile { name: x("b"), ..file() }]),
        other(&|r| r.files = vec![ExtFile { mime: x("b"), ..file() }]),
        other(&|r| r.files = vec![ExtFile { size: 4, ..file() }]),
        other(&|r| r.files = vec![ExtFile { sha256: h("cd"), ..file() }]),
    ];
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n);
    assert_eq!(other(&|r| r.gen = 5), r.id, "a retry after a renewal keeps the id");
}

#[test]
fn signed_bytes_are_pinned() {
    let u = |n: u64| n.to_le_bytes().to_vec();
    assert_eq!(key_request_bytes(RID, KEY, &h("dd")), ls(&["molt-ext-key-request-v1", RID, KEY, &h("dd")]));
    assert_eq!(key_cancel_bytes(RID, KEY, &h("dd")), ls(&["molt-ext-key-cancel-v1", RID, KEY, &h("dd")]));
    assert_eq!(
        intake().signed_bytes(RID),
        [ls(&["molt-ext-intake-v1", RID, &h("dd"), "b"]), u(7), u(3)].concat()
    );
    assert_eq!(
        cancel().signed_bytes(RID),
        [
            ls(&["molt-ext-cancel-v1", RID, &h("dd"), KEY]),
            u(2),
            ls(&[&h("ff").repeat(2), "b"]),
            u(7)
        ]
        .concat()
    );
    let c = Content { json: t("1"), files: vec![file()], ..content() };
    assert_eq!(
        c.signed_bytes(RID),
        [
            ls(&["molt-ext-content-v1", RID, &c.version, &h("dd"), "answer", &h("bb"), "one", "1"]),
            vec![1, 0, 0, 0],
            ls(&["a.txt", "text/plain"]),
            u(3),
            ls(&[&h("cc"), "b"]),
            u(7)
        ]
        .concat()
    );
    assert_eq!(
        mark().signed_bytes(RID),
        [
            ls(&["molt-ext-mark-v1", RID, &h("dd"), "b"]),
            u(9),
            vec![1, 0],
            vec![1, 0, 0, 0],
            l("withdrawn"),
            u(7),
            vec![2, 0, 0, 0],
            ls(&[&h("11"), &h("22")])
        ]
        .concat()
    );
    let open = Mark { closed: None, released: vec![], ..mark() };
    assert_eq!(
        open.signed_bytes(RID),
        [ls(&["molt-ext-mark-v1", RID, &h("dd"), "b"]), u(9), vec![1, 0], vec![0; 8]].concat()
    );
}

#[test]
fn records_read_back_and_take_no_other_field() {
    let want = [
        format!(
            "{{\"kind\":\"request\",\"id\":\"{}\",\"key\":\"{KEY}\",\"gen\":2,\"idem\":\"order 1\",\
             \"salt\":\"{}\",\"text\":\"one\",\"files\":[],\"key_sig\":\"{}\"}}",
            request().id,
            h("bb"),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"intake\",\"request\":\"{}\",\"via\":\"b\",\"at\":7,\"epoch\":3,\"sig\":\"{}\"}}",
            h("dd"),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"cancel\",\"request\":\"{}\",\"key\":\"{KEY}\",\"gen\":2,\"key_sig\":\"{}\",\
             \"via\":\"b\",\"at\":7,\"sig\":\"{}\"}}",
            h("dd"),
            h("ff").repeat(2),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"content\",\"version\":\"{}\",\"request\":\"{}\",\"role\":\"answer\",\
             \"salt\":\"{}\",\"text\":\"one\",\"files\":[],\"by\":\"b\",\"at\":7,\"sig\":\"{}\"}}",
            content().version,
            h("dd"),
            h("bb"),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"mark\",\"request\":\"{}\",\"by\":\"b\",\"n\":9,\"stored\":true,\"ack\":false,\
             \"closed\":{{\"kind\":\"withdrawn\",\"at\":7}},\"released\":[\"{}\",\"{}\"],\"sig\":\"{}\"}}",
            h("dd"),
            h("11"),
            h("22"),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"message\",\"id\":\"{}\",\"key\":\"{KEY}\",\"epoch\":3,\"salt\":\"{}\",\
             \"text\":\"one\",\"files\":[],\"by\":\"b\",\"at\":7,\"sig\":\"{}\"}}",
            message().id,
            h("bb"),
            h("ee").repeat(2)
        ),
        format!(
            "{{\"kind\":\"confirm\",\"target\":\"{}\",\"version\":\"{}\",\"key\":\"{KEY}\",\"gen\":2,\
             \"key_sig\":\"{}\",\"via\":\"b\",\"at\":7,\"sig\":\"{}\"}}",
            h("dd"),
            h("11"),
            h("ff").repeat(2),
            h("ee").repeat(2)
        ),
    ];
    assert_eq!(all().len(), want.len());
    for (r, want) in all().iter().zip(want) {
        assert_eq!(serde_json::to_string(r).expect("json"), want);
        assert_eq!(serde_json::from_str::<ExtRecord>(&want).expect("reads"), *r);
        assert_eq!(r.check(RID), Ok(()));
        let mut v: Value = serde_json::from_str(&want).expect("json");
        v["x"] = json!(1);
        assert!(serde_json::from_value::<ExtRecord>(v).is_err(), "{want}");
    }
}

#[test]
fn record_hash_is_pinned() {
    let r = ExtRecord::Intake(intake());
    let json = format!(
        "{{\"kind\":\"intake\",\"request\":\"{}\",\"via\":\"b\",\"at\":7,\"epoch\":3,\"sig\":\"{}\"}}",
        h("dd"),
        h("ee").repeat(2)
    );
    assert_eq!(r.to_bytes(), json.as_bytes());
    assert_eq!(record_hash_bytes(RID, json.as_bytes()), ls(&["molt-ext-record-v1", RID, &json]));
    assert_eq!(r.hash(RID), "dd939a19b1916324067add3a1491cfcc93aaf0eed95e59fba2a36422b9f160f1");
    let mut hashes: Vec<String> = all().iter().map(|r| r.hash(RID)).collect();
    hashes.push(r.hash(&h("ab")));
    hashes.push(ExtRecord::Intake(Intake { sig: h("00").repeat(2), ..intake() }).hash(RID));
    let n = hashes.len();
    hashes.sort();
    hashes.dedup();
    assert_eq!(hashes.len(), n);
}

#[test]
fn a_record_has_one_byte_form() {
    for r in all() {
        let bytes = r.to_bytes();
        assert_eq!(ExtRecord::from_bytes(&bytes), Ok(r));
        let text = String::from_utf8(bytes).expect("json");
        for other in [
            format!(" {text}"),
            format!("{text}\n"),
            text.replacen(':', ": ", 1),
            text.replacen("\"kind\"", "\"\\u006bind\"", 1),
            text.replacen('{', "{\"x\":1,", 1),
            text[..text.len() - 1].to_string(),
        ] {
            assert!(ExtRecord::from_bytes(other.as_bytes()).is_err(), "{other}");
        }
    }
    let null = String::from_utf8(ExtRecord::Request(request()).to_bytes())
        .expect("json")
        .replacen("\"files\"", "\"json\":null,\"files\"", 1);
    assert!(ExtRecord::from_bytes(null.as_bytes()).is_err(), "an absent part is left out");
    let swapped = "{\"request\":\"\",\"kind\":\"intake\",\"via\":\"b\",\"at\":7,\"epoch\":3,\"sig\":\"\"}";
    assert!(ExtRecord::from_bytes(swapped.as_bytes()).is_err());
    assert!(ExtRecord::from_bytes(&[0xff, 0xfe]).is_err());
    assert!(ExtRecord::from_bytes(&vec![b' '; RECORD_MAX + 1]).is_err());
}

/// Control characters grow sixfold in JSON: within [`CONTENT_MAX`], over
/// what the frames carry.
#[test]
fn a_record_too_long_to_send_is_refused() {
    let make = |n: usize| {
        let mut r = Request { text: t(&"\u{1}".repeat(n)), ..request() };
        r.id = r.derived_id(RID);
        ExtRecord::Request(r)
    };
    assert!(make(65_000).check(RID).is_err());
    assert_eq!(make(43_000).check(RID), Ok(()));
    assert!(make(43_000).to_bytes().len() <= RECORD_MAX);
}

#[test]
fn a_bad_record_is_refused() {
    let req = |f: &dyn Fn(&mut Request)| {
        let mut r = request();
        f(&mut r);
        r.id = r.derived_id(RID);
        ExtRecord::Request(r)
    };
    let con = |f: &dyn Fn(&mut Content)| {
        let mut c = content();
        f(&mut c);
        c.version = c.derived_version(RID);
        ExtRecord::Content(c)
    };
    let msg = |f: &dyn Fn(&mut Message)| {
        let mut m = message();
        f(&mut m);
        m.id = m.derived_id(RID);
        ExtRecord::Message(m)
    };
    let long = usize::try_from(CONTENT_MAX).expect("fits");
    let bad = [
        req(&|r| r.about = Some(String::new())),
        req(&|r| r.about = Some("dd".to_string())),
        ExtRecord::Message(Message { id: h("11"), ..message() }),
        ExtRecord::Message(Message { about: Some(h("11")), ..message() }),
        msg(&|m| m.about = Some(String::new())),
        msg(&|m| m.key = "AB".to_string()),
        msg(&|m| m.salt = h("BB")),
        msg(&|m| m.by = String::new()),
        msg(&|m| m.sig = String::new()),
        msg(&|m| m.text = None),
        msg(&|m| m.files = vec![file(); FILES_MAX + 1]),
        ExtRecord::Confirm(Confirm { target: String::new(), ..confirm() }),
        ExtRecord::Confirm(Confirm { version: "11".to_string(), ..confirm() }),
        ExtRecord::Confirm(Confirm { key: String::new(), ..confirm() }),
        ExtRecord::Confirm(Confirm { gen: 0, ..confirm() }),
        ExtRecord::Confirm(Confirm { key_sig: String::new(), ..confirm() }),
        ExtRecord::Confirm(Confirm { via: String::new(), ..confirm() }),
        ExtRecord::Request(Request { id: h("11"), ..request() }),
        ExtRecord::Content(Content { version: h("11"), ..content() }),
        ExtRecord::Content(Content { role: Role::Approach, ..content() }),
        req(&|r| r.key = "AB".to_string()),
        req(&|r| r.key = "00000000000000AB".to_string()),
        req(&|r| r.gen = 0),
        req(&|r| r.idem = x("")),
        req(&|r| r.idem = x(&"a".repeat(129))),
        req(&|r| r.idem = x("a\n")),
        req(&|r| r.idem = x("é")),
        req(&|r| r.salt = "bb".to_string()),
        req(&|r| r.key_sig = h("ee")),
        req(&|r| r.text = None),
        req(&|r| r.text = t("")),
        req(&|r| r.json = t("")),
        req(&|r| r.json = t("{\"a\": 1}")),
        req(&|r| r.json = t("{\"b\":1,\"a\":1}")),
        req(&|r| r.json = t("{")),
        req(&|r| r.text = t(&"a".repeat(long + 1))),
        req(&|r| {
            r.text = t(&"a".repeat(long));
            r.json = t("1");
        }),
        req(&|r| r.files = vec![file(); FILES_MAX + 1]),
        req(&|r| r.files = vec![ExtFile { size: 0, ..file() }]),
        req(&|r| r.files = vec![ExtFile { sha256: h("CC"), ..file() }]),
        req(&|r| r.files = vec![ExtFile { sha256: "../../a".to_string(), ..file() }]),
        req(&|r| r.files = vec![ExtFile { name: x(""), ..file() }]),
        req(&|r| r.files = vec![ExtFile { name: x(&"a".repeat(256)), ..file() }]),
        req(&|r| r.files = vec![ExtFile { mime: x("text/\n"), ..file() }]),
        req(&|r| r.files = vec![file(), ExtFile { size: 4, ..file() }]),
        // text and files count together
        req(&|r| r.files = vec![ExtFile { size: FILES_BYTES_MAX, ..file() }]),
        req(&|r| r.files = vec![ExtFile { size: u64::MAX, ..file() }, ExtFile { size: 9, sha256: h("dd"), ..file() }]),
        con(&|c| c.request = "dd".to_string()),
        con(&|c| c.salt = h("BB")),
        con(&|c| c.by = String::new()),
        con(&|c| c.sig = String::new()),
        con(&|c| c.text = None),
        ExtRecord::Intake(Intake { request: String::new(), ..intake() }),
        ExtRecord::Intake(Intake { via: String::new(), ..intake() }),
        ExtRecord::Intake(Intake { sig: h("EE").repeat(2), ..intake() }),
        ExtRecord::Cancel(Cancel { key: String::new(), ..cancel() }),
        ExtRecord::Cancel(Cancel { gen: 0, ..cancel() }),
        ExtRecord::Cancel(Cancel { key_sig: String::new(), ..cancel() }),
        ExtRecord::Mark(Mark { by: String::new(), ..mark() }),
        ExtRecord::Mark(Mark { released: vec![h("11"), h("11")], ..mark() }),
        ExtRecord::Mark(Mark { released: vec!["11".to_string()], ..mark() }),
        ExtRecord::Mark(Mark { released: (0..65).map(|n| format!("{n:064x}")).collect(), ..mark() }),
    ];
    for r in &bad {
        assert!(r.check(RID).is_err(), "{r:?}");
    }
    for r in [
        msg(&|m| m.about = Some(h("dd"))),
        ExtRecord::Confirm(Confirm { version: String::new(), ..confirm() }),
        req(&|r| r.text = t(&"a".repeat(long))),
        req(&|r| (r.text, r.files) = (None, vec![file(); FILES_MAX])),
        req(&|r| (r.text, r.files) = (None, vec![ExtFile { size: FILES_BYTES_MAX, ..file() }])),
        // kept as it was sent, cleaned before it reaches a disk
        req(&|r| r.files = vec![ExtFile { name: x("../\u{202e}a"), ..file() }]),
        msg(&|m| m.files = vec![file()]),
        con(&|c| c.files = vec![file()]),
        req(&|r| r.idem = x(&"~ ".repeat(64))),
        req(&|r| {
            r.text = None;
            r.json = t("null");
        }),
        ExtRecord::Mark(Mark { released: (0..64).map(|n| format!("{n:064x}")).collect(), ..mark() }),
    ] {
        assert_eq!(r.check(RID), Ok(()));
    }
}

#[test]
fn json_has_one_form() {
    let same = |raw: &str, want: &str| {
        let c = canonical_json(raw).expect("good");
        assert_eq!(c, want);
        assert_eq!(canonical_json(&c).expect("good"), c, "stable");
    };
    same(" { \"b\" : [ 1 , 2.50 ] , \"a\" : \"\\u00e9\" } ", "{\"a\":\"é\",\"b\":[1,2.5]}");
    same("18446744073709551615", "18446744073709551615");
    same("-9223372036854775808", "-9223372036854775808");
    same("\"18446744073709551616\"", "\"18446744073709551616\"");
    same("{\"a\\\"99999999999999999999\":1}", "{\"a\\\"99999999999999999999\":1}");
    for raw in ["1e22", "0.1", "-0", "1e-7", "1.7976931348623157e308", "5e-324", "1E5", "123456789012345680.0"] {
        let c = canonical_json(raw).expect("good");
        assert_eq!(canonical_json(&c).expect("good"), c, "{raw}");
    }
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    for raw in [
        "",
        "{",
        "1 2",
        "NaN",
        "1e999",
        "18446744073709551616",
        "-9223372036854775809",
        "[1,{\"a\":[99999999999999999999]}]",
        "[\"\\\\\",99999999999999999999]",
        &deep,
    ] {
        assert!(canonical_json(raw).is_err(), "{raw}");
    }
}

#[test]
fn merging_does_not_depend_on_the_order() {
    let i = intake();
    let intakes = [
        i.clone(),
        Intake { at: 6, via: "c".to_string(), ..i.clone() },
        Intake { via: "a".to_string(), ..i.clone() },
        Intake { epoch: 2, ..i.clone() },
        Intake { sig: h("00").repeat(2), ..i.clone() },
    ];
    for a in &intakes {
        for b in &intakes {
            assert_eq!(a.beats(b), a != b && !b.beats(a));
        }
    }
    assert!(intakes[1].beats(&i) && intakes[2].beats(&i));
    let c = cancel();
    let cancels = [
        c.clone(),
        Cancel { at: 6, via: "c".to_string(), ..c.clone() },
        Cancel { gen: 1, ..c.clone() },
        Cancel { key_sig: h("00").repeat(2), ..c.clone() },
        Cancel { sig: h("00").repeat(2), ..c.clone() },
    ];
    for a in &cancels {
        for b in &cancels {
            assert_eq!(a.beats(b), a != b && !b.beats(a));
        }
    }
    assert!(cancels[1].beats(&c));
    let c = confirm();
    let confirms = [
        c.clone(),
        Confirm { at: 6, via: "c".to_string(), ..c.clone() },
        Confirm { gen: 1, ..c.clone() },
        Confirm { key_sig: h("00").repeat(2), ..c.clone() },
        Confirm { sig: h("00").repeat(2), ..c.clone() },
    ];
    for a in &confirms {
        for b in &confirms {
            assert_eq!(a.beats(b), a != b && !b.beats(a));
        }
    }
    assert!(confirms[1].beats(&c));
    let m = mark();
    let marks = [
        m.clone(),
        Mark { n: 10, ..m.clone() },
        Mark { ack: true, ..m.clone() },
        Mark { closed: None, ..m.clone() },
        Mark { sig: h("00").repeat(2), ..m.clone() },
    ];
    for a in &marks {
        for b in &marks {
            assert_eq!(a.beats(b), a != b && !b.beats(a));
        }
    }
    assert!(marks[1].beats(&m) && marks[1].beats(&marks[2]));
}

#[test]
fn text_from_outside_stays_out_of_debug() {
    let r = Request { idem: x("sesame"), text: t("sesame"), json: t("\"sesame\""), ..request() };
    let c = Content { text: t("sesame"), json: t("\"sesame\""), ..content() };
    let m = Message { text: t("sesame"), json: t("\"sesame\""), ..message() };
    assert!(!format!("{r:?}{c:?}{m:?}").contains("sesame"));
}

#[test]
fn a_key_twice_is_refused_at_any_depth() {
    for raw in [r#"{"a":1,"a":2}"#, r#"[{"b":{"a":1,"\u0061":2}}]"#, r#"{"a":[{"x":null,"x":null}]}"#] {
        assert_eq!(canonical_json(raw), Err("a key twice in one object".to_string()), "{raw}");
    }
    let nested = r#"{"a":{"a":[true,-1,1.5,"s",{"a":null}]},"b":{"a":18446744073709551615}}"#;
    assert_eq!(canonical_json(nested).as_deref(), Ok(nested));
}

#[test]
fn canonical_json_stays_as_it_is() {
    let mut x = 88172645463325252u64;
    let mut n = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..5_000 {
        let f = f64::from_bits(n());
        if !f.is_finite() {
            continue;
        }
        for raw in [format!("[{f:e}]"), format!("{f}"), format!("{}.{:020}e{}", n() % 10, n(), n() % 40)] {
            let Ok(one) = canonical_json(&raw) else { continue };
            assert_eq!(canonical_json(&one).as_ref(), Ok(&one), "{raw}");
        }
    }
}

/// A build without files reads and writes these very bytes.
#[test]
fn a_record_without_files_keeps_its_bytes() {
    let records = [ExtRecord::Request(request()), ExtRecord::Content(content()), ExtRecord::Message(message())];
    let hashes = records.map(|r| {
        let text = String::from_utf8(r.to_bytes()).expect("json");
        assert!(text.contains("\"files\":[]"), "{text}");
        sha256_hex(text.as_bytes())
    });
    assert_eq!(hashes, [
        "bcaaa6301ea88639984c5a27e7279392269443c3402340f29b83e1222dfdfc08",
        "dd70686cab62cf3ad6c0226ce4c06ac8f479aa34c71d23a9eb0f123c18cd67c7",
        "b9ba1c112afe034a9c476d76f8a84e0403e8d017ce7d71c91b460847e2d88daa",
    ]);
}

#[test]
fn a_file_name_is_fit_for_a_disk() {
    for (name, clean) in [
        ("a.txt", "a.txt"),
        ("../../etc/passwd", "passwd"),
        ("C:\\a\\b.pdf", "b.pdf"),
        ("/", "file"),
        ("..", "file"),
        (".bashrc", "bashrc"),
        ("a\n\u{0}b.txt", "ab.txt"),
        ("fdp.\u{202e}exe", "fdp.exe"),
        ("\u{2066}\u{200f}\u{feff}", "file"),
        // what is taken out may not leave a path part behind
        (".\u{200b}./\u{202e}.\u{0}./x", "x"),
        ("a:b|c?.txt", "a_b_c_.txt"),
        ("NUL.txt", "_NUL.txt"),
        ("com1", "_com1"),
        ("common.txt", "common.txt"),
        ("a. ", "a"),
        ("\u{fc}ber uns.pdf", "\u{fc}ber uns.pdf"),
    ] {
        assert_eq!(clean_file_name(name), clean, "{name:?}");
        assert_eq!(clean_file_name(clean), clean, "{clean:?} stays");
    }
    let long = clean_file_name(&format!("{}.pdf", "\u{fc}".repeat(300)));
    assert!(long.len() <= FILE_NAME_MAX && long.ends_with(".pdf"), "{long}");
    let device = clean_file_name(&format!("con.{}", "a".repeat(300)));
    assert!(device.len() <= FILE_NAME_MAX && device.starts_with("_con."), "{}", device.len());
    let endless = clean_file_name(&"a.".repeat(400));
    assert!(!endless.is_empty() && endless.len() <= FILE_NAME_MAX);
}

/// A seat set back to an older copy may sign a mark that names less under a
/// number it used before. Such a mark tells no end, so the one before stays.
#[test]
fn of_two_marks_with_one_number_the_one_that_says_more_wins() {
    let names = |k: usize, c: &str| (0..k).map(|n| if n == 0 { h("11") } else { h(c) }).collect::<Vec<_>>();
    let ends = [
        None,
        Some(Closed { kind: ClosedKind::Answer, at: 0 }),
        Some(Closed { kind: ClosedKind::Sent, at: 1 }),
        Some(Closed { kind: ClosedKind::Withdrawn, at: u64::MAX }),
    ];
    let of = |k: usize, c: &str, closed: Option<Closed>| Mark { released: names(k, c), closed, ..mark() };
    for less in 0..=64 {
        let early = of(less, "ff", None);
        for more in less..=64 {
            for end in ends {
                let before = of(more, if more == less { "ff" } else { "00" }, end);
                assert!(!early.beats(&before), "{less} {more} {end:?}");
                assert_eq!(before.beats(&early), before != early, "{less} {more} {end:?}");
            }
        }
        for end in ends.into_iter().skip(1) {
            assert!(of(0, "00", end).beats(&early), "any end goes above {less} without one");
        }
    }
}
