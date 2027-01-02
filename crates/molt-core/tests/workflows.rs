//! Workflow voting, projections and independent instances.
use molt_core::workflow::*;
use serde_json::{json, Value};

fn template() -> Value {
    json!({"title":"Study","goal":"Compare","tags":["research"],
"tasks":[{"key":"a","title":"A","after":["start"]},{"key":"b","title":"B","after":["start"]},{"key":"c","title":"Ice","after":["a","b"]}],"end":["c"]})
}
fn vote(s: &mut Pool, id: u64, v: Value) -> Result<(), String> {
    let p = s.prepare(v, id)?;
    s.apply(&p, id, id)
}
#[test]
fn snapshots_order_closure_and_retention() {
    let mut s = Pool::default();
    vote(&mut s, 1, json!({"action":"publish","design":template()})).expect("publish");
    let run = s
        .prepare(
            json!({"action":"start","source":1,"start":5,"target":10}),
            2,
        )
        .expect("run");
    vote(&mut s, 3, json!({"action":"remove","source":1})).expect("remove");
    s.apply(&run, 4, 4).expect("pending snapshot");
    assert!(vote(&mut s, 4, json!({"action":"done","run":4,"key":"a"})).is_err());
    for (i, key) in [(5, "a"), (6, "b")] {
        assert!(vote(&mut s, i, json!({"action":"done","run":4,"key":"c"})).is_err());
        vote(&mut s, i, json!({"action":"done","run":4,"key":key})).expect("done");
    }
    for at in [4, 7] {
        assert!(s.prepare(json!({"action":"schedule","run":4,"start":9,"target":10}), at).is_err());
    }
    assert_eq!(s.view(7, 0)["runs"][0]["start"], 5);
    // Historical decisions must still replay deterministically.
    let mut historical = s.clone();
    historical.apply(&json!({"action":"schedule","run":4,"start":9,"target":10}), 7, 7).expect("replay");
    assert_eq!(historical.view(7, 0)["runs"][0]["start"], 9);
    vote(&mut s, 8, json!({"action":"done","run":4,"key":"c"})).expect("active");
    for result in ["success", "failed"] {
        let missing = json!({"action":"close","run":4,"result":result,"comment":" "});
        assert_eq!(s.prepare(missing, 9).expect_err("missing comment"), "closing comment required");
    }
    let missing = json!({"action":"close","run":4,"comment":"report"});
    assert_eq!(s.prepare(missing, 9).expect_err("missing result"), "result must be success or failed");
    vote(
        &mut s,
        11,
        json!({"action":"close","run":4,"result":"failed","comment":"late"}),
    )
    .expect("close");
    assert_eq!(s.view(15, 0)["runs"][0]["expired"], true);
    assert_eq!(s.view(15, 12)["runs"], json!([]));
}
#[test]
fn invalid_graphs_and_titles() {
    for (field, value) in [
        ("after", json!(["c"])),
        ("title", json!(" ")),
        ("after", json!([])),
    ] {
        let mut d = template();
        d["tasks"][0][field] = value;
        assert!(Pool::default()
            .prepare(json!({"action":"publish","design":d}), 1)
            .is_err());
    }
}

#[test]
fn no_counters_survive_retention_or_overwrite() {
    let mut s = Pool::default();
    vote(&mut s, 1, json!({"action":"publish","design":template()})).expect("publish");
    let start = json!({"action":"start","source":1});
    vote(&mut s, 2, start.clone()).expect("first");
    vote(&mut s, 3, start.clone()).expect("second");
    vote(&mut s, 4, json!({"action":"rank","run":3,"rank":1})).expect("rank");
    assert_eq!(s.view(4, 0)["runs"][0]["id"], 3);
    vote(
        &mut s,
        5,
        json!({"action":"close","run":2,"result":"success","comment":"early"}),
    )
    .expect("early");
    assert_eq!(s.view(6, 0)["templates"][0]["success"], 1);
    assert_eq!(s.view(6, 6)["templates"][0]["success"], 0);
    let pending = s.prepare(start, 6).expect("pending");
    vote(
        &mut s,
        7,
        json!({"action":"publish","source":1,"design":template()}),
    )
    .expect("overwrite");
    s.apply(&pending, 8, 8).expect("pending");
    assert_eq!(s.view(8, 0)["templates"][0]["total"], 0);
}

#[test]
fn optional_goal_literal_text_and_tag_snapshot() {
    let mut s = Pool::default();
    let mut d = template();
    d.as_object_mut().expect("design").remove("goal");
    d["tags"] = json!([" research ", "Research", "", "Second tag"]);
    d["tasks"][0]["description"] = json!("{{literal}}");
    vote(&mut s, 1, json!({"action":"publish","design":d})).expect("publish");
    vote(&mut s, 2, json!({"action":"start","source":1})).expect("start");
    let run = &s.view(2, 0)["runs"][0];
    assert_eq!(run["tags"], json!(["research", "Second tag"]));
    assert_eq!(run["tasks"][0]["description"], "{{literal}}");
    assert!(s
        .prepare(
            json!({"action":"start","source":1,"values":{"name":"x"}}),
            3
        )
        .is_err());
    d["parameters"] = json!([{"name":"name","kind":"text","description":"x"}]);
    assert!(s
        .prepare(json!({"action":"publish","design":d}), 3)
        .is_err());
}

#[test]
fn graph_rejects_repeated_edges() {
    let mut d = template();
    d["tasks"][2]["after"] = json!(["a", "b", "a"]);
    assert!(Pool::default()
        .prepare(json!({"action":"publish","design":d}), 1)
        .is_err());
}

#[test]
fn workflow_wakes_are_independent() {
    for reason in [
        "workflow_active",
        "workflow_task",
        "workflow_help",
        "workflow_problem",
        "workflow_expired",
        "workflow_complete",
    ] {
        assert!(molt_core::wake::WAKE_REASONS.contains(&reason), "{reason}");
    }
}

#[test]
fn fixed_graph_cannot_be_edited_by_schedule_and_closed_runs_never_restart() {
    let mut s = Pool::default();
    vote(&mut s, 1, json!({"action":"publish","design":template()})).expect("publish");
    vote(&mut s, 2, json!({"action":"start","source":1,"start":100})).expect("start");
    assert!(s
        .prepare(json!({"action":"schedule","run":2,"design":template()}), 3)
        .is_err());
    assert!(s
        .prepare(
            json!({"action":"schedule","run":2,"start":100,"target":99}),
            3
        )
        .is_err());
    vote(
        &mut s,
        4,
        json!({"action":"close","run":2,"result":"failed","comment":"early"}),
    )
    .expect("closed");
    assert_eq!(s.view(120, 0)["runs"][0]["tasks"][0]["status"], "blocked");
    assert!(s
        .prepare(json!({"action":"done","run":2,"key":"a"}), 150)
        .is_err());
}

#[test]
fn combined_flags_require_a_reader_that_understands_them() {
    use molt_core::board_marks::{Mark, TASK_MARKS_CAP};
    assert_ne!(TASK_MARKS_CAP, "molt-task-marks-v1");
    for (bits, mark) in Mark::FLAGS.iter().enumerate() {
        assert_eq!(Mark::parse(mark.as_str()), Some(*mark));
        assert_eq!(mark.bits(), bits);
    }
}

#[test]
fn old_starts_replay_but_new_runs_need_no_parameters() {
    let mut pool = Pool::default();
    let mut d = template();
    d["title"] = json!("Study {{topic}}");
    d["parameters"] = json!([{"name":"topic","kind":"text","description":"Subject"}]);
    pool.apply(&json!({"action":"publish","design":d}), 1, 1)
        .expect("old design");
    let mut snapshot = pool.view(1, 0)["templates"][0]["design"].clone();
    assert!(snapshot.get("parameters").is_none());
    snapshot["parameters"] = d["parameters"].clone();
    snapshot["parameters"][0]["choices"] = json!([]);
    pool.apply(
        &json!({"action":"start","source":1,"values":{"topic":"Water"},"design":snapshot}),
        2,
        2,
    )
    .expect("old start");
    assert_eq!(pool.view(2, 0)["runs"][0]["title"], "Study Water");
    let new = pool
        .prepare(json!({"action":"start","source":1}), 3)
        .expect("start without input");
    assert!(new["design"].get("parameters").is_none());
    pool.apply(&new, 3, 3).expect("literal start");
    assert_eq!(pool.view(3, 0)["runs"][1]["title"], "Study {{topic}}");
}
