//! The JSON of every call of a bridge, as both projects test against it.

use std::collections::BTreeMap;

use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};

use super::tests::{caption, contact, edit, email_contact, email_event, teams_contact, teams_event, message, redemption, reports, t, BOT, EMAIL_BOT, MACHINE, RID, SECRET, TEAMS_BOT};
use super::*;
use crate::consulate::bots::{BotState, CustomerState};
use crate::consulate::client::{ExternalCode, ExternalError};
use crate::consulate::door::*;
use crate::ext_store::bots::{ByMachine, DeliveryState, PartResult, Said};
use crate::ext_store::MemberSecret;

const FILE: &str = include_str!("../../../tests/bridge_calls_v1.json");

fn signed<T: Said>(said: T) -> ByMachine<T> {
    let key = SigningKey::from_bytes(&MACHINE);
    let sig = hex::encode(key.sign(&said.bytes(RID)).to_bytes());
    ByMachine { said, pk: hex::encode(key.verifying_key().to_bytes()), sig }
}

fn call(method: &str, path: &str, query: &str, requests: Value, answers: Vec<(&str, BridgeAnswer)>, refusals: &[&str]) -> Value {
    let body = |a: BridgeAnswer| {
        let mut body = a.body();
        if let Some(rows) = body.get_mut("customers").and_then(Value::as_array_mut).filter(|r| r.len() == PAGE_MAX) {
            rows.truncate(1);
        }
        body
    };
    let answers: Vec<Value> = answers.into_iter().map(|(name, a)| json!({ "name": name, "status": 200, "body": body(a) })).collect();
    json!({ "method": method, "path": path, "query": query, "requests": requests, "answers": answers, "refusals": refusals })
}

fn bots() -> BridgeAnswer {
    let bot = |state, secret, invites| BotRow {
        bot: BOT.into(),
        provider: "telegram".into(),
        account: "110201543".into(),
        pk: signed(redemption()).pk,
        state,
        secret,
        invites,
    };
    let open = InviteRow { invite: "00000000000000e1".into(), code: redemption().code_hash().expect("a code"), until: 1_798_300_000 };
    let one = bot(BotState::On, Some(MemberSecret(hex::encode(SECRET))), vec![open]);
    let two = BotRow { bot: "00000000000000b2".into(), account: "110201544".into(), ..bot(BotState::Paused, None, vec![]) };
    BridgeAnswer::Bots(BridgeBots { republic: RID.into(), polls_per_min: 60, checks_per_min: CHECKS_PER_MIN, bots: vec![one, two] })
}

fn customers(next: usize) -> BridgeAnswer {
    let told = CustomerRow {
        customer: message().customer,
        context_id: Some(message().context_id),
        context: Some(contact(None, true).context),
        generation: 1,
        state: CustomerState::Active,
        held_until: Some(1_798_250_000),
    };
    let ended = CustomerRow {
        customer: "dd00000000000000".into(),
        context_id: None,
        context: None,
        generation: 3,
        state: CustomerState::Ended,
        held_until: None,
    };
    let blocked = CustomerRow { customer: "ee00000000000000".into(), state: CustomerState::Blocked, ..ended.clone() };
    BridgeAnswer::Customers(if next == 0 { vec![told, ended, blocked] } else { vec![ended; next] })
}

fn view() -> ActionView {
    ActionView {
        action: "55".repeat(32),
        bot: BOT.into(),
        customer: message().customer,
        gen: 1,
        answers: vec![message().provider_event],
        state: DeliveryState::Waiting,
        until: Some(1_798_300_000),
        stop: None,
        machine: Some(signed(message()).pk),
        next: None,
        begun: None,
        parts: None,
        results: BTreeMap::new(),
        contradicted: false,
        text: Some(t("Hello")),
        files: edit().files,
    }
}

fn views() -> Vec<(&'static str, BridgeAnswer)> {
    use DeliveryState as D;
    let parts = Some(vec!["77".repeat(32), "88".repeat(32)]);
    let by = Some(Begun { machine: signed(message()).pk, at: 1_798_200_000 });
    let begun = ActionView { state: D::Begun, begun: by, parts, next: Some(0), ..view() };
    let took = (0, PartResult::Accepted { reference: "4711".into() });
    let doubt = (1, PartResult::Uncertain { reason: t("") });
    let refused = (1, PartResult::Refused { reason: t("too long") });
    let stopped = |v: ActionView, stop| ActionView { stop: Some(stop), text: None, ..v };
    let one = ActionView { next: Some(1), results: [took.clone()].into(), ..begun.clone() };
    let open = ActionView { state: D::Uncertain, next: None, results: [(0, doubt.1.clone())].into(), ..begun.clone() };
    let unsure = ActionView { state: D::Uncertain, next: None, results: [took.clone(), doubt].into(), ..begun.clone() };
    let done = ActionView { state: D::Done, next: None, results: [took, refused].into(), ..begun.clone() };
    let twice = ActionView { state: D::Uncertain, next: None, contradicted: true, ..begun.clone() };
    let early = ActionView { state: D::Begun, results: one.results.clone(), ..view() };
    let taken_over = ActionView { machine: Some("99".repeat(32)), ..unsure.clone() };
    let said_ended = ActionView { state: D::Uncertain, machine: Some("99".repeat(32)), next: None, ..begun.clone() };
    let all = vec![
        ("not begun", view()),
        ("begun, and one of two seats has it: ask again, send nothing", stopped(begun.clone(), Stop::Seats { have: 1, need: 2 })),
        ("begun, and more than half of the seats have it", begun.clone()),
        ("one part has its result, and one of two seats knows", stopped(one.clone(), Stop::Seats { have: 1, need: 2 })),
        ("one part has its result", one.clone()),
        ("held between two parts", stopped(one.clone(), Stop::Held { until: 1_798_250_000 })),
        ("a part in doubt, also one an earlier machine may have sent", stopped(unsure, Stop::Uncertain)),
        ("a part in doubt, and the one after it has to wait", stopped(open, Stop::Uncertain)),
        ("two different `begun`, and the seats name neither", stopped(twice, Stop::Contradicts)),
        ("displaced after it began", ActionView { until: None, ..stopped(one, Stop::Displaced) }),
        ("a result is here and its `begun` is on its way", stopped(early, Stop::Seats { have: 0, need: 2 })),
        ("another machine runs the bot now: this one sends nothing more", stopped(taken_over, Stop::Uncertain)),
        ("not begun, and an earlier machine said it ended: a person decides", stopped(ActionView { state: D::Uncertain, ..view() }, Stop::Uncertain)),
        ("begun by one earlier machine, and another said it ended: a person decides", stopped(said_ended, Stop::Uncertain)),
        ("done", stopped(done, Stop::Ended)),
        ("an earlier reply first", stopped(view(), Stop::Earlier)),
        ("the bot or the Consulate rests", stopped(view(), Stop::Paused)),
        ("begun, and the customer was blocked, ended or came back", stopped(begun.clone(), Stop::GenerationOver)),
        ("begun, and its block is not released any more", stopped(begun.clone(), Stop::Waits)),
        ("past its time", ActionView { state: D::Expired, ..stopped(view(), Stop::Ended) }),
    ];
    all.into_iter().map(|(name, v)| (name, BridgeAnswer::Action(Box::new(v)))).collect()
}

fn calls() -> Vec<Value> {
    use AdmissionState as A;
    use EventResult as E;
    let row = |n: u8, state, stop| ActionRow { action: hex::encode([n; 32]), customer: message().customer, answers: vec![message().provider_event], state, stop, machine: Some(signed(message()).pk) };
    let events = [
        E::Stored,
        E::Duplicate,
        E::Conflict,
        E::Limit { retry_after: 42 },
        E::TooLarge,
        E::Held { until: 1_798_250_000 },
        E::Paused,
        E::UnknownCustomer,
        E::StaleGeneration,
        E::FileMissing,
        E::AfterEarlier,
    ];
    let admission = [
        ("ask again", A::Pending),
        ("a customer, now in this generation", A::Admitted { generation: 1 }),
        ("the invitation let somebody else in", A::Used),
        ("the members ended the invitation", A::Ended),
        ("its time is over", A::Expired),
        ("no invitation has this code", A::WrongCode),
        ("shut out", A::Blocked),
        ("voted down", A::Declined),
    ];
    let told = |result, stop| BridgeAnswer::Report(ReportTold { result, stop });
    let every = |r: &[Report]| r.iter().cloned().map(signed).collect::<Vec<_>>();
    vec![
        call("GET", "/v1/bridge/bots", "", json!([]), vec![("two bots, the second one without its secret yet", bots())], &[]),
        call(
            "GET",
            "/v1/bridge/customers",
            "bot=00000000000000b1&after=cc21c8124e299355",
            json!([]),
            vec![("the last page", customers(0)), ("a full page, here its last row alone: `next` is the `after` of the page that follows", customers(PAGE_MAX))],
            &["not_your_bot", "malformed"],
        ),
        call(
            "POST",
            "/v1/bridge/contacts",
            "",
            json!([signed(contact(Some("zoe_example"), true)), signed(contact(None, false)), signed(teams_contact()), signed(email_contact())]),
            vec![
                ("the newest", BridgeAnswer::Contact(ContactResult::Stored)),
                ("one as new or newer is here", BridgeAnswer::Contact(ContactResult::Outdated { at_ms: 1_798_200_000_123 })),
            ],
            &["not_your_bot", "machine", "malformed", "ahead", "unknown_customer"],
        ),
        call(
            "POST",
            "/v1/bridge/redemptions",
            "",
            json!([signed(redemption()), signed(Redemption { gen: 4, ..redemption() })]),
            admission.into_iter().map(|(name, a)| (name, BridgeAnswer::Admission(a))).collect(),
            &["not_your_bot", "machine", "malformed", "wrong_gen", "op_reused"],
        ),
        call(
            "POST",
            "/v1/bridge/events",
            "",
            json!([{ "events": [signed(message())] }, { "events": [signed(message()), signed(edit())] }, { "events": [signed(caption())] }, { "events": [signed(teams_event()), signed(email_event())] }]),
            vec![("every result there is, one for each event in its order", BridgeAnswer::Events(events.to_vec()))],
            &["not_your_bot", "machine", "malformed"],
        ),
        call(
            "GET",
            "/v1/bridge/actions",
            &format!("bot={BOT}&after={}", "54".repeat(32)),
            json!([]),
            vec![
                ("the last page", BridgeAnswer::Actions(vec![
                    row(0x55, DeliveryState::Begun, None),
                    ActionRow { answers: Vec::new(), ..row(0x56, DeliveryState::Waiting, Some(Stop::Earlier)) },
                    row(0x57, DeliveryState::Uncertain, Some(Stop::Uncertain)),
                    row(0x58, DeliveryState::Begun, Some(Stop::Held { until: 1_798_250_000 })),
                ])),
                ("nothing to do", BridgeAnswer::Actions(vec![])),
            ],
            &["not_your_bot", "malformed"],
        ),
        call("GET", &format!("/v1/bridge/actions/{}", "55".repeat(32)), "", json!([]), views(), &["not_found"]),
        call(
            "POST",
            "/v1/bridge/receipts",
            "",
            json!(every(&reports())),
            vec![
                ("kept", told(ReportResult::Stored, None)),
                ("kept, and nothing more may be sent: a `begun` in time by its own clock too", told(ReportResult::Stored, Some(Stop::GenerationOver))),
                ("a `begun` or a result kept, and not enough seats have it yet", told(ReportResult::Stored, Some(Stop::Seats { have: 1, need: 2 }))),
                ("told again meanwhile", told(ReportResult::Duplicate, Some(Stop::Seats { have: 1, need: 2 }))),
                ("a second `begun`: the seats name another", told(ReportResult::Contradicts, Some(Stop::Contradicts))),
                ("kept, and held", told(ReportResult::Stored, Some(Stop::Held { until: 1_798_250_000 }))),
                ("kept, and it was the last one", told(ReportResult::Stored, Some(Stop::Ended))),
                ("the same is here, whatever its time", told(ReportResult::Duplicate, None)),
                ("kept beside another it contradicts", told(ReportResult::Contradicts, None)),
            ],
            &["not_your_bot", "machine", "malformed", "not_found", "not_begun", "part_before", "stopped", "conflict", "ahead"],
        ),
    ]
}

fn refusals() -> Vec<Value> {
    use BridgeRefusal as No;
    let stops = [
        Stop::Waits,
        Stop::Displaced,
        Stop::Held { until: 1_798_250_000 },
        Stop::Paused,
        Stop::GenerationOver,
        Stop::Earlier,
        Stop::Uncertain,
        Stop::Contradicts,
        Stop::Ended,
    ];
    let mut own = vec![
        No::NoBridge,
        No::NotSynced,
        No::Busy,
        No::NotYourBot,
        No::Machine,
        No::Malformed { why: "events: 1 to 32".into() },
        No::NotFound,
        No::Conflict,
        No::Ahead,
        No::WrongGen { gen: 4 },
        No::OpReused,
        No::UnknownCustomer,
        No::NotBegun,
        No::PartBefore { part: 0 },
    ];
    own.extend(stops.map(|stop| No::Stopped { stop }));
    let entry = |status: u16, retry: Option<u64>, body: Value| json!({ "status": status, "retry_after": retry, "body": body });
    let own = own.iter().map(|r| entry(r.http(), r.retry_after(), r.body()));
    // the listener's own, on any call
    let first = [
        ExternalError::from(ExternalCode::InvalidKey),
        ExternalCode::Forbidden.into(),
        ExternalError::rate_limited(42),
        ExternalCode::TooLarge.into(),
        ExternalError::malformed("Content-Type: application/json"),
    ];
    let first = first.iter().map(|e| entry(e.code.http(), e.retry_after_seconds, serde_json::to_value(e).expect("json")));
    first.chain(own).collect()
}

/// The shared file as this build makes it.
fn made() -> Value {
    json!({
        "about": [
            "Every call of a bridge: requests, good answers and refusals, version 1. All values are invented.",
            "The same file, byte for byte, in both repositories; change both:",
            "https://github.com/otherfren/moltrepublic crates/molt-core/tests/bridge_calls_v1.json",
            "https://github.com/otherfren/moltbridge crates/molt-bridge/tests/bridge_calls_v1.json",
            "The signature is in the body: `sig` by the machine key `pk` over the bytes of `said`, laid out as in bridge_vectors_v1.json. No header is signed.",
            "Each entry of `requests` is one whole body. `query` is what the path carries after `?`; `after` may be left out.",
            "Any call may answer with a word of `any_call`. A refused call has changed nothing, but `op_reused` keeps the second content for the members. A client takes a word it does not know by its status.",
            "`retry_after` is the header Retry-After, in seconds; the body repeats it as `retry_after_seconds`.",
            "A GET of an action and a receipt count under `checks_per_min`, every other call under `polls_per_min`, both by the key.",
            "A file of an event is brought before it: POST /v1/files with the bytes as the body and Content-Length, answered 201 {\"sha256\", \"size\"}; it waits an hour for its event. Else the event reads `file_missing`.",
            "A caption whose file could not be brought goes with its text, `omitted` (the kind left out) and `omitted_why`. The why stands only beside `omitted`, and enters the signed bytes and the digest only where it stands.",
            "The examples of teams (bot ..b2) and email (bot ..b3) are for the bots of those messengers. `home` stands in a contact only where the messenger proves it, and enters the signed bytes only there. `deleted` in `omitted` is an edit without content.",
            "A messenger that sends a reply as one message names one part in `begun` for all of it: `whole_part` of the vectors.",
            "GET /v1/bridge/actions/{id}/files/{sha256} answers the bytes, while the action has no `stop`; else a body from here: not_found, stopped, not_synced. Fetch them before `begun`.",
            "Both count under a budget of their own, as many a minute as `polls_per_min`; the connection ends after a file.",
            "`machine` in an action is the key of the machine that runs the bot at that moment, null where it has none. A bridge with another key sends no part and begins nothing.",
            "An action that is `uncertain` with no part in doubt: an earlier machine said it ended. The bridge sends nothing on it and does not end it by itself; a person looks and has it report `cancelled` or `customer_left`. One not begun ends at `until` anyway."
        ],
        "protocol": BRIDGE_PROTOCOL,
        "republic_id": RID,
        "headers": {
            "every_call": { "Host": "127.0.0.1:4050", "Authorization": "Bearer <the bridge's API key>" },
            "with_a_body": { "Content-Type": "application/json" }
        },
        "limits": {
            "events_a_call": EVENTS_MAX,
            "rows_a_page": PAGE_MAX,
            "events_body_bytes": EVENTS_BODY_MAX,
            "other_body_bytes": BODY_MAX,
            "ahead_ms": AHEAD_MS
        },
        "any_call": ["invalid_key", "forbidden", "rate_limited", "too_large", "bad_request", "no_bridge", "not_synced", "busy"],
        "calls": calls(),
        "refusals": refusals(),
    })
}

#[test]
fn the_calls_are_as_both_projects_agreed_on() {
    let ours = made();
    let text = serde_json::to_string_pretty(&ours).expect("json") + "\n";
    assert_eq!(serde_json::from_str::<Value>(FILE).expect("json"), ours, "as this build makes it:\n{text}");
    assert_eq!(FILE, text, "byte for byte");
}

/// Every word a call may answer with has its example, and the reverse.
#[test]
fn every_refusal_has_an_example() {
    let all = made();
    let word = |v: &Value| v.as_str().expect("a word").to_string();
    let list = |v: &Value| v.as_array().expect("a list").iter().map(word).collect::<Vec<_>>();
    let told: std::collections::BTreeSet<String> =
        all["refusals"].as_array().expect("a list").iter().map(|r| word(&r["body"]["error"])).collect();
    let mut named: std::collections::BTreeSet<String> = list(&all["any_call"]).into_iter().collect();
    named.extend(all["calls"].as_array().expect("a list").iter().flat_map(|c| list(&c["refusals"])));
    assert_eq!(told, named);
}

/// What a bridge sends reads into the types the door checks.
#[test]
fn the_requests_read_and_fit() {
    fn reads<T: Said + serde::de::DeserializeOwned>(v: &Value) -> T {
        let m: ByMachine<T> = serde_json::from_value(v.clone()).expect("reads");
        assert_eq!(signed::<T>(serde_json::from_value(v["said"].clone()).expect("reads")).sig, m.sig);
        m.said
    }
    let provider = |bot: &str| match bot {
        TEAMS_BOT => "teams",
        EMAIL_BOT => "email",
        _ => "telegram",
    };
    let all = made();
    let of = |path: &str| {
        let calls = all["calls"].as_array().expect("calls");
        calls.iter().find(|c| c["path"] == path).expect("the call")["requests"].as_array().expect("a list").clone()
    };
    for v in of("/v1/bridge/contacts") {
        let c = reads::<Contact>(&v);
        c.check(provider(&c.bot)).expect("fits");
    }
    for v in of("/v1/bridge/redemptions") {
        reads::<Redemption>(&v).check("telegram").expect("fits");
    }
    for v in of("/v1/bridge/receipts") {
        reads::<Report>(&v).check().expect("fits");
    }
    for v in of("/v1/bridge/events") {
        for e in v["events"].as_array().expect("events") {
            let e = reads::<Event>(e);
            e.check(provider(&e.bot)).expect("fits");
        }
    }
}
