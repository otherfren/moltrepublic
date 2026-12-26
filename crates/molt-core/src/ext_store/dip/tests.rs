use serde_json::{json, Value};

use super::super::ExtRecord;
use super::*;
use crate::diplomacy::connection;

const RID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PEER: &str = "00000000000000ab";

fn h(c: &str) -> String {
    c.repeat(32)
}

fn sig(c: &str) -> String {
    c.repeat(64)
}

fn t(s: &str) -> Option<ExtText> {
    Some(ExtText(s.to_string()))
}

fn b() -> MemberId {
    "b".to_string()
}

fn l(s: &str) -> Vec<u8> {
    let mut v = u32::try_from(s.len()).expect("short").to_le_bytes().to_vec();
    v.extend_from_slice(s.as_bytes());
    v
}

fn ls(fields: &[&str]) -> Vec<u8> {
    fields.iter().flat_map(|f| l(f)).collect()
}

fn u(n: u64) -> Vec<u8> {
    n.to_le_bytes().to_vec()
}

fn content() -> DipContent {
    DipContent {
        id: h("dd"),
        peer: PEER.to_string(),
        reply_to: None,
        salt: h("bb"),
        text: t("one"),
        json: None,
        files: vec![],
        by: b(),
        at: 7,
        sig: sig("ee"),
    }
}

fn said(s: Said) -> Statement {
    let conn = connection(&h("01"), &h("02"));
    Statement::new(&h("0a"), Some(&h("0b")), Some(&conn), s).expect("good")
}

fn told() -> Statement {
    said(Said::Message { id: h("dd"), reply_to: None, content: content_digest(t("one").as_ref(), None, &[]) })
}

fn rekey() -> Statement {
    said(Said::Rekey { gen: 2, key: h("0c") })
}

fn stmt_hex(s: &Statement) -> String {
    hex::encode(s.to_bytes())
}

fn statement() -> DipStatement {
    DipStatement { stmt: stmt_hex(&told()), key: h("0a"), sig: sig("ee") }
}

fn inbound() -> Inbound {
    Inbound { text: t("one"), ..Inbound::bare(stmt_hex(&told()), sig("ee")) }
}

fn arrival() -> Arrival {
    Arrival { digest: told().digest(), via: b(), at: 7, invite: None, sig: sig("ee") }
}

fn receipt() -> Receipt {
    Receipt { digest: told().digest(), side: Side::Theirs, sig: sig("ee") }
}

fn inbox_key() -> InboxKey {
    InboxKey { epoch: 3, secret: MemberSecret(h("5e")), basis: h("ba"), by: b(), sig: sig("ee") }
}

fn invite() -> Invite {
    Invite { token: MemberSecret(h("5e")), card: None, key: Some(h("4e")), by: b(), at: 7, sig: sig("ee") }
}

fn mark() -> DipMark {
    DipMark {
        root: h("dd"),
        by: b(),
        n: 9,
        stored: true,
        sent: Some(Sent { k: 2, at: 7 }),
        released: false,
        held_gen: 4,
        sig: sig("ee"),
    }
}

fn all() -> Vec<DipRecord> {
    vec![
        DipRecord::Content(content()),
        DipRecord::Statement(statement()),
        DipRecord::Inbound(inbound()),
        DipRecord::Arrival(arrival()),
        DipRecord::Receipt(receipt()),
        DipRecord::InboxKey(inbox_key()),
        DipRecord::Invite(invite()),
        DipRecord::Mark(mark()),
    ]
}

/// The Consulate's records as they were before this file existed.
#[test]
fn consulate_record_bytes_do_not_move() {
    let (d, e, z) = (h("dd"), sig("ee"), h("bb"));
    let id = "5eed8f84f2d92f1ecb6a461066d080f7ae2d8420cfca77bc89902ddbcae35a6a";
    let version = "ca599c135c98e8eadccc18ecc6d193a3baa342ef468b4db43c49cebe9364bb38";
    let old = [
        format!(
            "{{\"kind\":\"request\",\"id\":\"{id}\",\"key\":\"{PEER}\",\"gen\":2,\"idem\":\"order 1\",\
             \"salt\":\"{z}\",\"text\":\"one\",\"files\":[],\"key_sig\":\"{e}\"}}"
        ),
        format!("{{\"kind\":\"intake\",\"request\":\"{d}\",\"via\":\"b\",\"at\":7,\"epoch\":3,\"sig\":\"{e}\"}}"),
        format!(
            "{{\"kind\":\"cancel\",\"request\":\"{d}\",\"key\":\"{PEER}\",\"gen\":2,\"key_sig\":\"{e}\",\
             \"via\":\"b\",\"at\":7,\"sig\":\"{e}\"}}"
        ),
        format!(
            "{{\"kind\":\"content\",\"version\":\"{version}\",\"request\":\"{d}\",\"role\":\"answer\",\
             \"salt\":\"{z}\",\"text\":\"one\",\"files\":[],\"by\":\"b\",\"at\":7,\"sig\":\"{e}\"}}"
        ),
        format!(
            "{{\"kind\":\"mark\",\"request\":\"{d}\",\"by\":\"b\",\"n\":9,\"stored\":true,\"ack\":false,\
             \"released\":[],\"sig\":\"{e}\"}}"
        ),
    ];
    for text in &old {
        let r = ExtRecord::from_bytes(text.as_bytes()).expect("a record");
        assert_eq!(r.check(RID), Ok(()));
        assert_eq!(r.to_bytes(), text.as_bytes());
        assert!(DipRecord::from_bytes(text.as_bytes()).is_err(), "{text}");
    }
    let intake = ExtRecord::from_bytes(old[1].as_bytes()).expect("a record");
    assert_eq!(intake.hash(RID), "dd939a19b1916324067add3a1491cfcc93aaf0eed95e59fba2a36422b9f160f1");
    for r in all() {
        assert!(ExtRecord::from_bytes(&r.to_bytes()).is_err(), "{r:?}");
    }
}

#[test]
fn diplomacy_record_bytes_are_pinned() {
    let (d, e, s, dig, secret) = (h("dd"), sig("ee"), stmt_hex(&told()), told().digest(), h("5e"));
    let want = [
        format!(
            "{{\"kind\":\"content\",\"id\":\"{d}\",\"peer\":\"{PEER}\",\"salt\":\"{}\",\"text\":\"one\",\
             \"files\":[],\"by\":\"b\",\"at\":7,\"sig\":\"{e}\"}}",
            h("bb")
        ),
        format!("{{\"kind\":\"statement\",\"stmt\":\"{s}\",\"key\":\"{}\",\"sig\":\"{e}\"}}", h("0a")),
        format!("{{\"kind\":\"inbound\",\"stmt\":\"{s}\",\"sig\":\"{e}\",\"text\":\"one\"}}"),
        format!("{{\"kind\":\"arrival\",\"digest\":\"{dig}\",\"via\":\"b\",\"at\":7,\"sig\":\"{e}\"}}"),
        format!("{{\"kind\":\"receipt\",\"digest\":\"{dig}\",\"side\":\"theirs\",\"sig\":\"{e}\"}}"),
        format!("{{\"kind\":\"inbox_key\",\"epoch\":3,\"secret\":\"{secret}\",\"basis\":\"{}\",\"by\":\"b\",\"sig\":\"{e}\"}}", h("ba")),
        format!("{{\"kind\":\"invite\",\"token\":\"{secret}\",\"key\":\"{}\",\"by\":\"b\",\"at\":7,\"sig\":\"{e}\"}}", h("4e")),
        format!(
            "{{\"kind\":\"mark\",\"root\":\"{d}\",\"by\":\"b\",\"n\":9,\"stored\":true,\"sent\":{{\"k\":2,\"at\":7}},\
             \"released\":false,\"held_gen\":4,\"sig\":\"{e}\"}}"
        ),
    ];
    for (r, want) in all().iter().zip(want) {
        assert_eq!(String::from_utf8(r.to_bytes()).expect("json"), want);
        assert_eq!(DipRecord::from_bytes(want.as_bytes()).as_ref(), Ok(r));
        assert_eq!(r.check(), Ok(()));
        let mut v: Value = serde_json::from_str(&want).expect("json");
        v["x"] = json!(1);
        assert!(serde_json::from_value::<DipRecord>(v).is_err(), "{want}");
        assert!(DipRecord::from_bytes(format!(" {want}").as_bytes()).is_err());
    }
}

#[test]
fn diplomacy_signed_bytes_are_pinned() {
    let c = DipContent { reply_to: Some(h("cc")), json: t("1"), ..content() };
    assert_eq!(
        c.signed_bytes(RID),
        [
            ls(&["molt-dip-rec-content-v1", RID, &h("dd"), PEER, &h("cc"), &h("bb"), "one", "1"]),
            vec![0; 4],
            l("b"),
            u(7)
        ]
        .concat()
    );
    assert_eq!(
        arrival().signed_bytes(RID),
        [ls(&["molt-dip-rec-arrival-v1", RID, &told().digest(), "b"]), u(7), l("")].concat()
    );
    assert_eq!(
        inbox_key().signed_bytes(RID),
        [ls(&["molt-dip-rec-inbox-key-v1", RID]), u(3), ls(&[&h("5e"), &h("ba"), "b"])].concat()
    );
    assert_eq!(
        invite().signed_bytes(RID),
        [ls(&["molt-dip-rec-invite-v1", RID, &h("5e"), "", &h("4e"), "b"]), u(7)].concat()
    );
    let by_link = Arrival { invite: Some(h("ab")), ..arrival() };
    assert!(by_link.signed_bytes(RID).ends_with(&[u(7), l(&h("ab"))].concat()));
    let theirs = Invite { card: Some(h("ca")), key: None, ..invite() };
    assert_eq!(theirs.signed_bytes(RID), [ls(&["molt-dip-rec-invite-v1", RID, &h("5e"), &h("ca"), "", "b"]), u(7)].concat());
    let head = |n: u8| [ls(&["molt-dip-rec-mark-v1", RID, &h("dd"), "b"]), u(9), vec![1], vec![n, 0, 0, 0]].concat();
    assert_eq!(mark().signed_bytes(RID), [head(1), u(2), u(7), vec![0], u(4)].concat());
    let unsent = DipMark { sent: None, ..mark() };
    assert_eq!(unsent.signed_bytes(RID), [head(0), vec![0], u(4)].concat());
    let digest = content_digest(t("one").as_ref(), None, &[]);
    assert_eq!(
        message_version_bytes(RID, &content(), &digest),
        [ls(&["molt-dip-version-v2", RID, PEER, &h("dd"), "", &h("bb"), &digest, "b"]), u(7)].concat()
    );
    assert_eq!(content().derived_version(RID), message_version(RID, &content(), &digest));
    for other in [DipContent { by: "c".to_string(), ..content() }, DipContent { at: 8, ..content() }] {
        assert_ne!(other.derived_version(RID), content().derived_version(RID));
    }
}

#[test]
fn every_record_has_a_32_byte_root() {
    let want = [
        h("dd"),
        told().reference(),
        told().digest(),
        told().digest(),
        told().digest(),
        inbox_root(3),
        invite_root(&MemberSecret(h("5e"))),
        h("dd"),
    ];
    for (r, want) in all().iter().zip(&want) {
        assert_eq!(r.root().as_ref(), Ok(want));
        assert_eq!(hex::decode(want).map(|b| b.len()), Ok(32));
    }
    assert_ne!(inbox_root(3), inbox_root(4));
}

#[test]
fn a_bad_diplomacy_record_is_refused() {
    let s = |f: &dyn Fn(&mut DipStatement)| {
        let mut x = statement();
        f(&mut x);
        DipRecord::Statement(x)
    };
    let i = |f: &dyn Fn(&mut Inbound)| {
        let mut x = inbound();
        f(&mut x);
        DipRecord::Inbound(x)
    };
    let plain = |f: &dyn Fn(&mut Inbound)| {
        i(&|x| {
            x.stmt = stmt_hex(&said(Said::Separate));
            x.text = None;
            f(x);
        })
    };
    let bad = [
        DipRecord::Content(DipContent { id: String::new(), ..content() }),
        DipRecord::Content(DipContent { peer: h("ab"), ..content() }),
        DipRecord::Content(DipContent { reply_to: Some(h("dd")), ..content() }),
        DipRecord::Content(DipContent { salt: String::new(), ..content() }),
        DipRecord::Content(DipContent { text: None, ..content() }),
        DipRecord::Content(DipContent { json: t("{ }"), ..content() }),
        DipRecord::Content(DipContent { by: String::new(), ..content() }),
        s(&|x| x.stmt = "00".to_string()),
        s(&|x| x.stmt = x.stmt.to_uppercase()),
        s(&|x| x.key = h("0b")),
        s(&|x| x.sig = String::new()),
        i(&|x| x.text = t("two")),
        i(&|x| x.text = None),
        i(&|x| x.new_sig = Some(sig("ee"))),
        i(&|x| x.stmt = stmt_hex(&told().receipt().expect("one"))),
        plain(&|x| x.text = t("one")),
        plain(&|x| x.stmt = stmt_hex(&rekey())),
        DipRecord::Arrival(Arrival { digest: String::new(), ..arrival() }),
        DipRecord::Arrival(Arrival { via: String::new(), ..arrival() }),
        DipRecord::Receipt(Receipt { sig: String::new(), ..receipt() }),
        DipRecord::InboxKey(InboxKey { secret: MemberSecret(String::new()), ..inbox_key() }),
        DipRecord::InboxKey(InboxKey { basis: String::new(), ..inbox_key() }),
        DipRecord::Arrival(Arrival { invite: Some(String::new()), ..arrival() }),
        DipRecord::Invite(Invite { card: Some(String::new()), key: None, ..invite() }),
        DipRecord::Invite(Invite { card: Some(h("ca")), ..invite() }),
        DipRecord::Invite(Invite { key: None, ..invite() }),
        DipRecord::Invite(Invite { key: Some(String::new()), ..invite() }),
        DipRecord::Invite(Invite { token: MemberSecret(h("5E")), ..invite() }),
        DipRecord::Mark(DipMark { root: String::new(), ..mark() }),
    ];
    for r in &bad {
        assert!(r.check().is_err(), "{r:?}");
    }
    for r in [
        plain(&|_| {}),
        plain(&|x| {
            x.stmt = stmt_hex(&rekey());
            x.new_sig = Some(sig("ee"));
        }),
        s(&|x| {
            x.stmt = stmt_hex(&rekey());
            x.key = h("0c");
        }),
    ] {
        assert_eq!(r.check(), Ok(()), "{r:?}");
    }
}

fn one_wins<T: PartialEq>(all: &[T], beats: impl Fn(&T, &T) -> bool) {
    for a in all {
        for b in all {
            assert_eq!(beats(a, b), a != b && !beats(b, a));
        }
    }
}

#[test]
fn diplomacy_merging_does_not_depend_on_the_order() {
    let low = || sig("00");
    one_wins(&[statement(), DipStatement { sig: low(), ..statement() }], DipStatement::beats);
    let r = Inbound { new_sig: Some(sig("ee")), ..inbound() };
    one_wins(&[r.clone(), Inbound { sig: low(), ..r.clone() }, Inbound { new_sig: Some(low()), ..r }], Inbound::beats);
    let a = [
        arrival(),
        Arrival { at: 6, via: "c".to_string(), ..arrival() },
        Arrival { via: "a".to_string(), ..arrival() },
        Arrival { sig: low(), ..arrival() },
    ];
    one_wins(&a, Arrival::beats);
    assert!(a[0].beats(&a[1]) && a[0].beats(&a[2]));
    one_wins(&[receipt(), Receipt { sig: low(), ..receipt() }], Receipt::beats);
    let k = [
        inbox_key(),
        InboxKey { basis: h("ff"), secret: MemberSecret(h("ff")), ..inbox_key() },
        InboxKey { secret: MemberSecret(h("00")), ..inbox_key() },
        InboxKey { sig: low(), ..inbox_key() },
    ];
    one_wins(&k, InboxKey::beats);
    assert!(k[0].beats(&k[1]) && k[2].beats(&k[0]));
    let m = [
        mark(),
        DipMark { n: 10, sent: None, ..mark() },
        DipMark { released: true, ..mark() },
        DipMark { sig: low(), ..mark() },
    ];
    one_wins(&m, DipMark::beats);
    assert!(m[1].beats(&m[0]) && m[1].beats(&m[2]));
}

#[test]
fn secrets_and_outside_text_stay_out_of_debug() {
    let shown = format!("{:?}{:?}{:?}", inbox_key(), invite(), Inbound { text: t("sesame"), ..inbound() });
    assert!(!shown.contains("5e5e") && !shown.contains("sesame"));
}

fn file(size: u64) -> ExtFile {
    ExtFile { name: ExtText("a.txt".into()), mime: ExtText("text/plain".into()), size, sha256: h("f1") }
}

const KEY: [u8; 32] = [0x5e; 32];

fn with_files(files: Vec<ExtFile>, signed: &[u8; 32]) -> Inbound {
    let content = files_digest(&content_digest(t("one").as_ref(), None, &files), signed);
    let s = said(Said::Message { id: h("dd"), reply_to: None, content });
    Inbound { text: t("one"), files, key: Some(MemberSecret(h("5e"))), ..Inbound::bare(stmt_hex(&s), sig("ee")) }
}

#[test]
fn files_come_in_only_as_the_partner_signed_them() {
    let ok = |i: Inbound| DipRecord::Inbound(i).check().is_ok();
    let good = with_files(vec![file(9)], &KEY);
    assert!(ok(good.clone()));
    let rec = DipRecord::Inbound(good.clone());
    assert_eq!(DipRecord::from_bytes(&rec.to_bytes()), Ok(rec));
    assert!(!ok(with_files(vec![file(9)], &[1; 32])), "another key");
    assert!(!ok(Inbound { files: vec![file(8)], ..good.clone() }), "another size");
    assert!(!ok(Inbound { files: vec![ExtFile { name: ExtText("b.txt".into()), ..file(9) }], ..good.clone() }), "another name");
    assert!(!ok(Inbound { key: None, ..good.clone() }), "files without a key");
    assert!(!ok(Inbound { key: Some(MemberSecret(h("5E"))), ..good.clone() }), "another spelling of the key");
    assert!(!ok(Inbound { key: good.key.clone(), ..inbound() }), "a key without files");
    // the plain digest names no key: two receivers could be given two
    let plain = said(Said::Message { id: h("dd"), reply_to: None, content: content_digest(t("one").as_ref(), None, &[file(9)]) });
    assert!(!ok(Inbound { stmt: stmt_hex(&plain), ..good.clone() }), "signed without the key");
    let other = Inbound { files: good.files.clone(), key: good.key.clone(), ..Inbound::bare(stmt_hex(&said(Said::Separate)), sig("ee")) };
    assert!(!ok(other), "on a message only");
    assert!(!format!("{good:?}").contains(&h("5e")), "the key stays out of Debug");
}

fn abilities() -> PartnerAbilities {
    PartnerAbilities { peer: PEER.into(), card: 3, at: 7, names: vec!["a".into(), "b".into()], via: b(), sig: sig("ee") }
}

fn logo() -> PartnerLogo {
    let file = ExtFile { name: ExtText(LOGO_NAME.into()), mime: ExtText(LOGO_MIME.into()), size: LOGO_MAX, sha256: h("f1") };
    PartnerLogo { peer: PEER.into(), card: h("ca"), file, via: b(), sig: sig("ee") }
}

#[test]
fn what_a_partner_can_and_its_logo_keep_their_bounds() {
    let a = |a: PartnerAbilities| DipRecord::Abilities(a).check().is_ok();
    assert!(a(abilities()) && a(PartnerAbilities { names: vec![], ..abilities() }));
    let name = |n: usize| "x".repeat(n);
    for (what, names) in [
        ("not in order", vec!["b".into(), "a".into()]),
        ("twice", vec!["a".into(), "a".into()]),
        ("empty", vec![String::new()]),
        ("too long", vec![name(ABILITY_LEN_MAX + 1)]),
        ("a line break", vec!["a\nb".into()]),
        ("too many", (0..=ABILITIES_MAX).map(|i| i.to_string()).collect::<Vec<String>>()),
    ] {
        assert!(!a(PartnerAbilities { names, ..abilities() }), "{what}");
    }
    assert!(!a(PartnerAbilities { peer: "zz".into(), ..abilities() }) && !a(PartnerAbilities { sig: String::new(), ..abilities() }));

    let l = |l: PartnerLogo| DipRecord::Logo(l).check().is_ok();
    assert!(l(logo()));
    assert!(!l(PartnerLogo { file: ExtFile { size: LOGO_MAX + 1, ..logo().file }, ..logo() }), "too large");
    assert!(!l(PartnerLogo { file: ExtFile { name: ExtText("x".into()), ..logo().file }, ..logo() }), "a name of its own");
    assert!(!l(PartnerLogo { file: ExtFile { mime: ExtText("image/svg+xml".into()), ..logo().file }, ..logo() }), "a type of its own");
    assert!(!l(PartnerLogo { card: "ca".into(), ..logo() }));
}

#[test]
fn the_newest_abilities_win_by_what_the_partner_said() {
    let old = abilities();
    for newer in [
        PartnerAbilities { card: 4, at: 1, ..abilities() },
        PartnerAbilities { at: 8, names: vec![], ..abilities() },
    ] {
        assert!(newer.beats(&old) && !old.beats(&newer), "{newer:?}");
    }
    let via = |v: &str| PartnerAbilities { via: v.into(), ..abilities() };
    one_wins(&[abilities(), via("c"), PartnerAbilities { names: vec![], ..abilities() }], PartnerAbilities::beats);
    let of = |v: &str| PartnerLogo { via: v.into(), ..logo() };
    one_wins(&[logo(), of("c"), of("a")], PartnerLogo::beats);
    let both = [DipRecord::Abilities(abilities()), DipRecord::Logo(logo())].map(|r| r.root());
    assert_eq!(both, [Ok(beside_root(PEER)), Ok(beside_root(PEER))]);
}
