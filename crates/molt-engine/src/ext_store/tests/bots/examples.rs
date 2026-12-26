//! What an answer on a reply can look like: the same rules hold for the
//! shared examples and for every answer the other tests get.

use serde_json::Value;

const ENDED: [&str; 4] = ["done", "cancelled", "expired", "customer_left"];
/// Told only of a reply that was begun, or may have been: of any other nothing
/// is shown then.
const AFTER_BEGUN: [&str; 6] = ["displaced", "generation_over", "waits", "seats", "contradicts", "uncertain"];

fn stop_of(v: &Value) -> Option<&str> {
    v["stop"].as_str().or_else(|| v["stop"]["why"].as_str())
}

/// The rules for the state and the reason alone.
fn possible_state(v: &Value, begun: bool) {
    assert!(v.get("machine").is_some_and(|m| m.is_null() || m.is_string()), "always told: {v}");
    let (state, stop) = (v["state"].as_str().expect("a state"), stop_of(v));
    assert!(v["stop"].is_null() || stop.is_some(), "{v}");
    assert!(!ENDED.contains(&state) || stop == Some("ended"), "an end is told: {v}");
    assert!(state != "uncertain" || stop.is_some(), "nothing goes on in doubt: {v}");
    assert!(begun || !stop.is_some_and(|s| AFTER_BEGUN.contains(&s)), "{v}");
}

/// One entry of `GET /v1/bridge/actions`.
pub(super) fn possible_rows(rows: &Value) {
    let rows = rows.as_array().expect("rows");
    let ids: std::collections::BTreeSet<&str> = rows.iter().filter_map(|r| r["action"].as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "each once");
    for r in rows {
        assert!(!ENDED.contains(&r["state"].as_str().expect("a state")), "nothing at its end: {r}");
        possible_state(r, r["state"] != "waiting");
    }
}

/// The body of `GET /v1/bridge/actions/{id}`.
pub(super) fn possible(v: &Value) {
    let (state, stop) = (v["state"].as_str().expect("a state"), stop_of(v));
    let results = v["results"].as_object().expect("results");
    let begun = !v["begun"].is_null();
    // a result may be heard of before its beginning, and the seats' names before either
    // or a machine before said it ended, and somebody has to look
    let on_its_way = begun || !results.is_empty() || stop == Some("seats") || state == "uncertain";
    possible_state(v, on_its_way);
    assert_eq!(begun, !v["parts"].is_null(), "{v}");
    assert!(if on_its_way { state != "waiting" } else { state == "waiting" || ENDED.contains(&state) && state != "done" }, "{v}");
    let files_alone = v["text"].is_null() && v["files"].as_array().is_some_and(|f| !f.is_empty());
    assert!(v["text"].is_null() == stop.is_some() || files_alone, "a text exactly while something may go: {v}");
    assert!(stop == Some("ended") || v["until"].is_null() == (stop == Some("displaced")), "{v}");

    let parts = v["parts"].as_array().map_or(0, Vec::len);
    let missing = (0..parts).find(|p| !results.contains_key(&p.to_string()));
    let doubt = results.values().any(|r| r["result"] == "uncertain");
    match v["next"].as_u64() {
        Some(_) if doubt => panic!("nothing is next: {v}"),
        Some(next) => assert_eq!(missing, usize::try_from(next).ok(), "the first without a result: {v}"),
        None => {
            assert!(missing.is_none() || doubt || v["contradicted"] == true || state == "uncertain", "{v}");
            assert!(!on_its_way || stop.is_some(), "a part or a reason: {v}");
        }
    }
    assert!(!begun || results.keys().all(|p| p.parse::<usize>().is_ok_and(|p| p < parts)), "{v}");
}

#[test]
fn the_shared_examples_are_possible() {
    let all: Value = serde_json::from_str(include_str!("../../../../../molt-core/tests/bridge_calls_v1.json")).expect("json");
    let mut seen = 0;
    for call in all["calls"].as_array().expect("calls") {
        let path = call["path"].as_str().expect("a path");
        for a in call["answers"].as_array().expect("answers") {
            if path == "/v1/bridge/actions" {
                possible_rows(&a["body"]["actions"]);
            } else if path.starts_with("/v1/bridge/actions/") {
                possible(&a["body"]);
                seen += 1;
            }
        }
    }
    assert!(seen > 10);
}
