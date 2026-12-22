// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! JSON from a peer, a relay or an MCP client must not overflow the stack
//! (RUSTSEC-2026-0650). Lives here because `model2vec-rs` turns on
//! serde_json's `raw_value`, which molt-net's own test graph lacks.

use std::process::Command;

const CHILD: &str = "MOLT_JSON_DEPTH_CHILD";

fn nested(layers: usize) -> String {
    let mut inner = "1".to_string();
    for _ in 0..layers {
        let text = format!("{}{inner}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        inner = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    inner
}

#[test]
fn nested_raw_value_json_does_not_overflow_the_stack() {
    if std::env::var_os(CHILD).is_some() {
        let text = nested(60);
        eprintln!("bytes={}", text.len());
        // a tokio worker's stack
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || drop(serde_json::from_str::<serde_json::Value>(&text)))
            .expect("spawn")
            .join()
            .expect("parse returns");
        return;
    }
    // an overflow aborts the process, so the parse runs in a child
    let out = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "nested_raw_value_json_does_not_overflow_the_stack", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .expect("child");
    assert!(out.status.success(), "{}: {}", out.status, String::from_utf8_lossy(&out.stderr));
}
