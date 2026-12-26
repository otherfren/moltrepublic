// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Two real nodes and a bridge at the listener of one: a bot set up by the
//! members' commands, a customer let in, heard, answered and held. It runs
//! once the build switches the bots on.

mod common;

use common::{approve, consulate, door, eventually, http};
use molt_core::chain::CONSULATE_BOTS_READY;
use molt_core::consulate::bots::Machine;
use molt_core::consulate::bridge::{context_id, customer_id, Event, Redemption, Report, Step};
use molt_core::consulate::desk::{Answers, CustomerView};
use molt_core::ext_store::bots::{ByMachine, DeliveryState, Said};
use molt_core::ext_store::ExtText;
use molt_core::{Command, Reply, Surface};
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

async fn customer(w: &WalletHandle, customer: &str) -> Option<CustomerView> {
    match w.execute(Command::ConsulateCustomer { customer: customer.into() }).await {
        Ok(Reply::ConsulateCustomer(v)) => Some(*v),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_customer_is_let_in_and_answered() {
    if !CONSULATE_BOTS_READY {
        return;
    }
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
    let make = Command::ConsulateBotCreate {
        provider: "telegram".into(),
        account: "1001".into(),
        name: "Help".into(),
        machine: Some(Machine { key: key_id, pk }),
    };
    eventually("the bot", || async { a.execute(make.clone()).await.is_ok() }).await;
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

    let invite = Command::ConsulateInviteCreate { bot: bridge.bot.clone(), valid_secs: None, second_vote: false, limits: Default::default() };
    a.execute(invite).await.expect("put up");
    approve(&b, "invite_set").await;
    let mut shown = None;
    for _ in 0..600 {
        let Ok(Reply::ConsulateBots(v)) = a.execute(Command::ConsulateBots).await else { panic!("the bots") };
        if let Some(i) = v.invites.iter().find(|i| i.to_reveal) {
            let Ok(Reply::ConsulateInvite { secret, .. }) = a.execute(Command::ConsulateInviteReveal { invite: i.invite.clone() }).await else {
                panic!("the code")
            };
            shown = Some((i.invite.clone(), secret));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (invite, code) = shown.expect("shown once");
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
        files: Vec::new(),
    };
    let sent = json!({ "events": [bridge.signed(one.clone())] });
    let (status, told) = bridge.post("events", &sent).await;
    assert_eq!((status, &told["results"][0]["result"]), (200, &json!("stored")), "{told}");
    eventually("the message at a", || async {
        let v = customer(&a, &who).await;
        v.is_some_and(|v| v.events.iter().any(|e| e.contents[0].external.as_ref().and_then(|x| x.text.as_deref()) == Some("a question")))
    })
    .await;

    let closes = vec![Answers { event: one.id(), digest: None }];
    let reply = Command::ConsulateReply { customer: who.clone(), closes, text: "an answer".into(), valid_secs: None };
    a.execute(reply).await.expect("put up");
    approve(&b, "reply").await;
    let actions = format!("actions?bot={}", bridge.bot);
    eventually("the reply", || async { bridge.get(&actions).await["actions"][0]["stop"].is_null() && bridge.get(&actions).await["actions"][0]["action"].is_string() }).await;
    let id = text(&bridge.get(&actions).await["actions"][0]["action"]);
    assert_eq!(bridge.get(&format!("actions/{id}")).await["text"], "an answer");
    bridge.report(&id, Step::Begun { parts: vec!["0b".repeat(32)] }).await;
    eventually("both seats know", || async { bridge.get(&format!("actions/{id}")).await["stop"].is_null() }).await;
    bridge.report(&id, Step::Accepted { part: 0, reference: "41".into() }).await;
    eventually("its end at a", || async {
        customer(&a, &who).await.is_some_and(|v| v.replies.iter().any(|r| r.state == DeliveryState::Done))
    })
    .await;

    a.execute(Command::ConsulateHold { customer: who.clone(), secs: 600 }).await.expect("held");
    let two = Event { provider_event: "m:2".into(), ..one };
    let two = json!({ "events": [bridge.signed(two)] });
    eventually("the hold at b", || async { customer(&b, &who).await.is_some_and(|v| v.row.held_until.is_some()) }).await;
    assert_eq!(bridge.post("events", &two).await.1["results"][0]["result"], "held");
}
