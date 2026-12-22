use super::*;
use crate::identity_verify;
use molt_core::ext_store::{content_digest, key_confirm_bytes, request_id, ExtText};

const RID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ID: &str = "00000000000000ab";
const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

fn text() -> String {
    format!("mrk_{ID}_{SECRET}")
}

fn key() -> ConsulateKey {
    ConsulateKey::parse(&text()).expect("a good key")
}

fn accepts(pk: &str, previous: Option<&str>) -> Option<AcceptedKeys> {
    Some(AcceptedKeys { pk: pk.to_string(), previous: previous.map(str::to_string) })
}

/// Vectors computed outside this code (Python `hmac`, `cryptography`).
#[test]
fn derivation_is_pinned() {
    let k = key();
    assert_eq!(k.id(), ID);
    assert_eq!(k.pk(), "9325e8d7869340d8350d5d580a714735f2ce05990b02956b4f0137fc4bda4801");
    assert_eq!(
        k.request_salt(RID, "order 1"),
        "123d7eec0f3ee7bbfe1f7435cb5d34b68327e365a67879634ee5f3fd308ca900"
    );
    let id = "dd".repeat(32);
    assert_eq!(
        k.sign_request(RID, &id),
        "77a65448fb7ff78ce650610e4318a1e835a53a45e901e8625cfd86f42787d2d1\
         3f4260a4373834fbda5d517405c64d5167a76d206fb997682ac4ae73199d2604"
    );
    assert_eq!(
        k.sign_cancel(RID, &id),
        "a8f60d283975839629d2333fa236970ae910c3e4dc8988be278e78492b285010\
         a81f2f7b031ee6fb84836dbf3aa7a0144c7a69e854746f31353612e8875de408"
    );
    assert!(identity_verify(&k.pk(), &key_request_bytes(RID, ID, &id), &k.sign_request(RID, &id)));
    assert!(!identity_verify(&k.pk(), &key_cancel_bytes(RID, ID, &id), &k.sign_request(RID, &id)));
    let confirm = k.sign_confirm(RID, &id, "");
    assert!(identity_verify(&k.pk(), &key_confirm_bytes(RID, ID, &id, ""), &confirm));
    assert!(!identity_verify(&k.pk(), &key_confirm_bytes(RID, ID, &id, &id), &confirm));
}

#[test]
fn two_instances_derive_one_id() {
    let digest = content_digest(Some(&ExtText("one".to_string())), None, &[]);
    let at = |k: &ConsulateKey| request_id(RID, k.id(), "order 1", None, &k.request_salt(RID, "order 1"), &digest);
    assert_eq!(at(&key()), "99e80fd958de761b065173ca8e8cd5b63d0fb3d42dfe53ffa17cfb48dbbad10b");
    assert_eq!(at(&key()), at(&key()));
    assert_ne!(at(&ConsulateKey::draw_for(ID).expect("draw")), at(&key()));
}

#[test]
fn the_salt_moves_with_every_input() {
    let k = key();
    let base = k.request_salt(RID, "order 1");
    assert_ne!(k.request_salt(RID, "order 2"), base);
    assert_ne!(k.request_salt(&"ab".repeat(32), "order 1"), base);
    let other = ConsulateKey::parse(&format!("mrk_00000000000000ac_{SECRET}")).expect("good");
    assert_ne!(other.request_salt(RID, "order 1"), base);
}

#[test]
fn the_text_form_is_strict() {
    assert_eq!(*key().to_text(), text());
    let drawn = ConsulateKey::draw().expect("draw");
    let back = ConsulateKey::parse(&drawn.to_text()).expect("reads its own");
    assert_eq!((back.id(), back.pk()), (drawn.id(), drawn.pk()));
    assert_ne!(ConsulateKey::draw().expect("draw").pk(), drawn.pk());
    let bad = [
        String::new(),
        "mrk_".to_string(),
        format!("mrk_{ID}"),
        format!("MRK_{ID}_{SECRET}"),
        format!(" {}", text()),
        format!("{} ", text()),
        format!("{}=", text()),
        format!("mrk_00000000000000AB_{SECRET}"),
        format!("mrk_0000000000000ab_{SECRET}"),
        format!("mrk_{ID}-{SECRET}"),
        format!("mrk_{ID}_{}", &SECRET[1..]),
        format!("mrk_{ID}_{}+", &SECRET[1..]),
        // the unused bits of the last character are set
        format!("mrk_{ID}_{}9", &SECRET[..42]),
        format!("mrk_{ID}_{}é", &SECRET[2..]),
        format!("mrk_é00000000000000_{SECRET}"),
        format!("mrk_00000000000000é_{SECRET}"),
        format!("mrk_000000000000000é_{SECRET}"),
    ];
    for t in &bad {
        assert!(ConsulateKey::parse(t).is_none(), "{t}");
    }
    assert!(ConsulateKey::draw_for("AB").is_err());
}

#[test]
fn key_check_is_by_id_and_constant_time_eq() {
    let pk = key().pk();
    let other = ConsulateKey::draw().expect("draw").pk();
    let check = |a: Option<AcceptedKeys>| {
        let mut asked = Vec::new();
        let m = check_key(&text(), |id| {
            asked.push(id.to_string());
            a
        });
        assert_eq!(asked, [ID], "one lookup, by id");
        m.map(|(k, m)| {
            assert_eq!(k.id(), ID);
            m
        })
    };
    assert_eq!(check(accepts(&pk, None)), Some(KeyMatch::Current));
    assert_eq!(check(accepts(&other, Some(&pk))), Some(KeyMatch::Previous));
    assert_eq!(check(accepts(&pk, Some(&other))), Some(KeyMatch::Current));
    assert_eq!(check(accepts(&other, None)), None);
    assert_eq!(check(accepts(&other, Some(&other))), None);
    assert_eq!(check(accepts("", Some("zz"))), None);
    assert_eq!(check(None), None);
    assert!(check_key("mrk_", |_| panic!("no lookup without a key")).is_none());
    // the same secret under another id is another key
    let moved = format!("mrk_00000000000000ac_{SECRET}");
    assert!(check_key(&moved, |_| accepts(&pk, None)).is_none());
}

#[test]
fn an_absent_record_matches_no_key_not_even_zero() {
    assert!(!bool::from(matches_pk(&[0; 32], None)));
    assert!(!bool::from(matches_pk(&[0; 32], Some("0"))));
    assert!(bool::from(matches_pk(&[0; 32], Some(&"00".repeat(32)))));
}

#[test]
fn the_secret_stays_out_of_debug_and_is_wiped() {
    let shown = format!("{:?}", check_key(&text(), |_| accepts(&key().pk(), None)));
    assert_eq!(shown, format!("Some((ConsulateKey({ID}), Current))"));
    fn wiped<T: zeroize::ZeroizeOnDrop>(_: &T) {}
    let k = key();
    wiped(&k.secret);
    wiped(&k.signing_key());
    wiped(&k.to_text());
}
