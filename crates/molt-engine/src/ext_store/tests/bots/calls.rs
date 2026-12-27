// SPDX-License-Identifier: GPL-3.0-or-later

//! A bridge's calls as they come through the client door.

use molt_core::consulate::client::{ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError};
use molt_core::consulate::door::{BridgeAsk, BridgeTold, BRIDGE_PROTOCOL, CHECKS_PER_MIN};
use molt_core::ext_store::bots::DeliveryState;
use molt_core::Reply as Told;

use super::*;

pub(super) fn call(t: &mut Town, key: &ConsulateKey, ask: ExternalAsk) -> Result<ExternalAnswer, ExternalError> {
    let call = ExternalCall { key: KeyText(key.to_text().to_string()), ask, scope: None };
    match t.st("a").cmd_consulate_external(&call).expect("a reply") {
        Told::ConsulateExternal { result } => *result,
        other => panic!("{other:?}"),
    }
}

fn told(t: &mut Town, key: &ConsulateKey, ask: BridgeAsk) -> Result<(u16, Value), ExternalError> {
    match call(t, key, ExternalAsk::Bridge(ask))? {
        ExternalAnswer::Bridge(BridgeTold { status, body, .. }) => Ok((status, serde_json::from_str(&body.0).expect("json"))),
        other => panic!("{other:?}"),
    }
}

fn own_key(t: &Town) -> ConsulateKey {
    ConsulateKey::parse(&t.w.key.to_text()).expect("a key")
}

/// A bridge's key opens a bridge's calls and none of a client's, an ordinary
/// key the reverse; both read the capabilities.
#[test]
fn a_bridges_key_and_a_clients_open_different_calls() {
    let (mut t, b) = Town::served();
    let key = own_key(&t);
    let client = ConsulateKey::draw().expect("random");
    t.w.commit(key_set(&client));
    t.w.finalize();
    t.run(5);

    let (status, bots) = told(&mut t, &key, BridgeAsk::Bots).expect("an answer");
    assert_eq!((status, &bots["bots"][0]["bot"], &bots["republic"]), (200, &BOT.into(), &t.w.rid().into()));
    let (status, no) = told(&mut t, &client, BridgeAsk::Bots).expect("a refusal of the bridge's own");
    assert_eq!((status, &no["error"]), (403, &"no_bridge".into()));

    let id = || x(&"ab".repeat(32));
    let submit = || ExternalAsk::Submit { idempotency_key: x("one"), text: Some(x("text")), json: None, about: None, files: vec![] };
    let asks = || {
        [
            submit(),
            ExternalAsk::Cancel { id: id() },
            ExternalAsk::Status { id: id() },
            ExternalAsk::Result { id: id() },
            ExternalAsk::Queue,
            ExternalAsk::Message { id: id() },
            ExternalAsk::Confirm { id: id() },
            ExternalAsk::File { id: id(), of: None, sha256: id() },
        ]
    };
    for ask in asks() {
        assert_eq!(call(&mut t, &key, ask).expect_err("not a bridge's").code, Code::Forbidden);
    }
    for ask in asks() {
        assert!(call(&mut t, &client, ask).map_or_else(|e| e.code == Code::NotFound, |_| true));
    }
    for k in [&key, &client] {
        let Ok(ExternalAnswer::Capabilities(c)) = call(&mut t, k, ExternalAsk::Capabilities) else { panic!("capabilities") };
        assert_eq!(c.bridge_protocols, [BRIDGE_PROTOCOL]);
    }

    let event = b.sign(b.event(1, 1, 1, "one"));
    let (status, taken) = told(&mut t, &key, BridgeAsk::Events { events: vec![event] }).expect("an answer");
    assert_eq!((status, taken), (200, serde_json::json!({ "results": [{ "result": "stored" }] })));
}

/// Looks at one reply and reports have a budget of their own, so a full list
/// does not stop a delivery.
#[test]
fn a_bridges_budgets_are_apart() {
    let (mut t, _) = Town::served();
    let key = own_key(&t);
    let limited = |r: Result<(u16, Value), ExternalError>| r.is_err_and(|e| e.code == Code::RateLimited && e.retry_after_seconds.is_some());
    let polls = told(&mut t, &key, BridgeAsk::Bots).expect("the first").1["polls_per_min"].as_u64().expect("a number");
    for _ in 1..polls {
        assert!(!limited(told(&mut t, &key, BridgeAsk::Actions { bot: BOT.into(), after: None })));
    }
    assert!(limited(told(&mut t, &key, BridgeAsk::Bots)));
    for _ in 0..CHECKS_PER_MIN {
        assert_eq!(told(&mut t, &key, BridgeAsk::Action { id: "ab".repeat(32) }).expect("counted apart").0, 404);
    }
    assert!(limited(told(&mut t, &key, BridgeAsk::Action { id: "ab".repeat(32) })));
}

/// The members renew the key between two parts of a reply: the same machine
/// goes on with the new secret where it stood. The old one ends at once, or
/// with its overlap.
#[test]
fn a_renewed_key_goes_on_with_what_was_begun() {
    for overlap in [0, 86_400] {
        let (mut t, b, old) = Town::filed(Town::served());
        let rt = t.w._rt.handle().clone();
        let _on = rt.enter();
        let data = b"a file".to_vec();
        t.bring(&old, "a", &data).expect("brought");
        let id = t.decided(1, "hello", &[]);
        t.gate();
        let at = t.w.now;
        let report = |t: &mut Town, key: &ConsulateKey, step: Step| {
            let said = b.sign(Report { bot: BOT.into(), action: id.clone(), at, step });
            told(t, key, BridgeAsk::Report(Box::new(said)))
        };
        let stored = |stop: Value| Ok((200, serde_json::json!({ "result": "stored", "stop": stop })));
        assert_eq!(report(&mut t, &old, begun(2)).map(|r| r.0), Ok(200));
        t.live(3);
        assert_eq!(report(&mut t, &old, accepted(0)).map(|r| r.0), Ok(200));
        t.live(3);

        let new = ConsulateKey::draw_for(old.id()).expect("random");
        let mut set = key_set(&new);
        (set["rev"], set["gen"], set["past"], set["overlap_secs"]) = (2.into(), 2.into(), serde_json::json!([old.pk()]), overlap.into());
        t.w.commit(set);
        t.w.finalize();
        t.live(3);
        let ended = told(&mut t, &old, BridgeAsk::Bots).map_err(|e| e.code);
        assert_eq!(ended.map(|r| r.0), if overlap == 0 { Err(Code::InvalidKey) } else { Ok(200) });
        let (_, bots) = told(&mut t, &new, BridgeAsk::Bots).expect("no vote on the bot");
        assert_eq!((&bots["bots"][0]["bot"], &bots["bots"][0]["pk"]), (&BOT.into(), &b.machine.1.clone().into()));

        let (_, v) = told(&mut t, &new, BridgeAsk::Action { id: id.clone() }).expect("the reply");
        assert_eq!((&v["next"], &v["stop"], &v["contradicted"]), (&1.into(), &Value::Null, &false.into()), "{v}");
        let again = report(&mut t, &new, accepted(0)).expect("told again");
        assert_eq!(again.1["result"], "duplicate");
        assert_eq!(report(&mut t, &new, accepted(1)), stored(serde_json::json!({ "why": "ended" })));
        t.live(3);
        for name in ABC {
            let v = b.action(t.st(name), &id).expect("an action");
            assert_eq!((v.state, v.contradicted), (DeliveryState::Done, false), "{name}");
        }

        let event = b.sign(super::files::with(&b, 1, vec![super::super::files::file("n.txt", &data)]));
        let (_, taken) = told(&mut t, &new, BridgeAsk::Events { events: vec![event] }).expect("an answer");
        assert_eq!(taken["results"][0]["result"], "stored", "what the old secret brought");
    }
}
