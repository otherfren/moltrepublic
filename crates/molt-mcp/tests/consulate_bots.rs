// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Two real nodes and a bridge at the listener of one: a bot set up by the
//! members' tools, a customer let in, heard, answered and held.

mod common;

use common::{approve, consulate, door, eventually, http, tool};
use molt_core::consulate::bridge::{context_id, customer_id, Event, Redemption, Report, Step};
use molt_core::ext_store::bots::{ByMachine, Said};
use molt_core::consulate::KeyText;
use molt_core::ext_store::ExtText;
use molt_core::{Command, Surface};
use molt_engine::WalletHandle;
use molt_storage::{derive_identity_key, identity_sign};
use nostr_relay_builder::MockRelay;
use serde_json::{json, Value};

/// The bridge's side.
struct Bridge {
    at: u16,
    key: String,
    rid: String,
    bot: String,
}

impl Bridge {
    fn signed<T: Said + serde::Serialize>(&self, said: T) -> Value {
        let (sk, pk) = derive_identity_key(&[1; 32], "machine");
        let sig = identity_sign(&sk, &said.bytes(&self.rid));
        serde_json::to_value(ByMachine { said, pk, sig }).expect("json")
    }

    async fn get(&self, path: &str) -> Value {
        http(self.at, &self.key, "GET", &format!("/v1/bridge/{path}"), "").await.1
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        http(self.at, &self.key, "POST", &format!("/v1/bridge/{path}"), &body.to_string()).await
    }

    async fn report(&self, action: &str, step: Step) -> Value {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("a clock").as_secs();
        let said = Report { bot: self.bot.clone(), action: action.into(), at, step };
        let (status, told) = self.post("receipts", &self.signed(said)).await;
        assert_eq!(status, 200, "{told}");
        told
    }
}

/// A customer as an agent reads them.
async fn customer(w: &WalletHandle, customer: &str) -> Value {
    tool(w, "consulate_customer", json!({ "customer": customer })).await.unwrap_or(Value::Null)
}

fn any(rows: &Value, is: impl Fn(&Value) -> bool) -> bool {
    rows.as_array().is_some_and(|r| r.iter().any(is))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "CONSULATE_BOTS_READY is off: no build votes the bots in yet"]
async fn a_customer_is_let_in_and_answered() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, key, key_id) = consulate(tmp.path(), &relay.url().await.to_string()).await;
    a.execute(Command::PatchSettings { patch: json!({ "consulate_check": false }) }).await.expect("read as it came");
    let on = json!({ "op": "set_features", "value": "memory block-v2 consulate consulate-bots" });
    eventually("the bots", || async {
        a.execute(Command::Propose { surface: Surface::Organization, payload: on.clone() }).await.is_ok()
    })
    .await;
    approve(&b, "set_features").await;

    let (_, pk) = derive_identity_key(&[1; 32], "machine");
    let make = json!({ "account": "1001", "name": "Help", "machine": { "key": key_id, "pk": pk } });
    eventually("the bot", || async { tool(&a, "consulate_bot_create", make.clone()).await.is_ok() }).await;
    approve(&b, "bot_set").await;
    // b's door: a gave the secret
    let at = door(&b).await;
    let mut bridge = Bridge { at, key, rid: String::new(), bot: String::new() };
    eventually("the secret at b", || async { bridge.get("bots").await["bots"][0]["secret"].is_string() }).await;
    let told = bridge.get("bots").await;
    let text = |v: &Value| v.as_str().expect("text").to_string();
    (bridge.rid, bridge.bot) = (text(&told["republic"]), text(&told["bots"][0]["bot"]));
    let mut secret = [0u8; 32];
    hex::decode_to_slice(text(&told["bots"][0]["secret"]), &mut secret).expect("hex");

    tool(&a, "consulate_invite_create", json!({ "bot": bridge.bot, "limits": { "open": 3 } })).await.expect("put up");
    approve(&b, "invite_set").await;
    eventually("the invitation", || async {
        let v = tool(&a, "consulate_bots", json!({})).await.expect("the bots");
        any(&v["invites"], |i| i["to_reveal"] == true)
    })
    .await;
    let v = tool(&a, "consulate_bots", json!({})).await.expect("the bots");
    let invite = text(&v["invites"][0]["invite"]);
    let shown = tool(&a, "consulate_invite_reveal", json!({ "invitation": invite })).await.expect("the code");
    let code = KeyText(text(&shown["secret"]));
    tool(&a, "consulate_invite_reveal", json!({ "invitation": invite })).await.expect_err("shown once");
    let context = context_id(&secret, "telegram", "1001", "7");
    let who = customer_id(&bridge.bot, &context);
    let r = Redemption { bot: bridge.bot.clone(), op: "0a".repeat(32), invite, code, context: ExtText("7".into()), gen: 1 };
    let r = bridge.signed(r);
    eventually("the admission", || async { bridge.post("redemptions", &r).await.1["state"] == "admitted" }).await;

    let one = Event {
        bot: bridge.bot.clone(),
        customer: who.clone(),
        context_id: context,
        gen: 1,
        provider_event: "m:1".into(),
        at: 1_700_000_000,
        edits: None,
        reply_to: None,
        text: Some(ExtText("a question".into())),
        omitted: None,
        omitted_why: None,
        files: Vec::new(),
    };
    let sent = json!({ "events": [bridge.signed(one.clone())] });
    let (status, told) = bridge.post("events", &sent).await;
    assert_eq!((status, &told["results"][0]["result"]), (200, &json!("stored")), "{told}");
    eventually("the message at a", || async {
        any(&customer(&a, &who).await["events"], |e| e["contents"][0]["external"]["text"] == "a question")
    })
    .await;
    let rows = tool(&a, "consulate_customers", json!({ "bot": bridge.bot })).await.expect("the customers");
    assert_eq!((&rows["rows"][0]["customer"], &rows["rows"][0]["open"]), (&json!(who), &json!(1)), "{rows}");

    let reply = json!({ "customer": who, "closes": [{ "event": one.id() }], "text": "an answer" });
    tool(&a, "consulate_reply", reply).await.expect("put up");
    approve(&b, "reply").await;
    let actions = format!("actions?bot={}", bridge.bot);
    eventually("the reply", || async { bridge.get(&actions).await["actions"][0]["stop"].is_null() && bridge.get(&actions).await["actions"][0]["action"].is_string() }).await;
    let id = text(&bridge.get(&actions).await["actions"][0]["action"]);
    assert_eq!(bridge.get(&format!("actions/{id}")).await["text"], "an answer");
    bridge.report(&id, Step::Begun { parts: vec!["0b".repeat(32)] }).await;
    eventually("both seats know", || async { bridge.get(&format!("actions/{id}")).await["stop"].is_null() }).await;
    bridge.report(&id, Step::Accepted { part: 0, reference: "41".into() }).await;
    eventually("its end at a", || async {
        any(&customer(&a, &who).await["replies"], |r| r["state"] == "done")
    })
    .await;

    let two = Event { provider_event: "m:2".into(), ..one.clone() };
    let sent = json!({ "events": [bridge.signed(two.clone())] });
    assert_eq!(bridge.post("events", &sent).await.1["results"][0]["result"], "stored");
    eventually("the second message at a", || async { any(&customer(&a, &who).await["events"], |e| e["event"] == two.id()) }).await;
    tool(&a, "consulate_discard", json!({ "request": two.id() })).await.expect("put up");
    approve(&b, "discard").await;
    eventually("nothing is open", || async { customer(&a, &who).await["open"] == 0 }).await;

    tool(&a, "consulate_hold", json!({ "customer": who, "secs": 600 })).await.expect("held");
    let two = Event { provider_event: "m:3".into(), ..one };
    let two = json!({ "events": [bridge.signed(two)] });
    eventually("the hold at b", || async { customer(&b, &who).await["held_until"].is_number() }).await;
    assert_eq!(bridge.post("events", &two).await.1["results"][0]["result"], "held");

    tool(&a, "consulate_customer_set", json!({ "customer": who, "state": "ended" })).await.expect("put up");
    approve(&b, "customer_set").await;
    eventually("the end at the bridge", || async {
        let told = bridge.get(&format!("customers?bot={}", bridge.bot)).await;
        told["customers"][0]["state"] == "ended"
    })
    .await;
}
