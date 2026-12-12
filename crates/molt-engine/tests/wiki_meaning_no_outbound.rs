// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! D1 (`docs_archive/wiki/wiki_search.md` §0, §7) through the public
//! engine: a refused folder's check and the real model's load (ignored)
//! open no socket; `/proc/self/fd` is sampled throughout. The proof is the
//! embedding closure's pin (`embedding_c_free_guard.rs`); the fixture
//! model's load and meaning search are watched the same way in the lib
//! test `loading_a_model_and_searching_by_meaning_opens_no_socket`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use molt_core::{Command, GroupConfig, Reply, SessionView, WikiModelState};
use serde_json::json;

fn sockets() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("procfs")
        .flatten()
        .filter(|e| std::fs::read_link(e.path()).is_ok_and(|t| t.to_string_lossy().starts_with("socket:")))
        .count()
}

async fn model(w: &molt_engine::WalletHandle) -> WikiModelState {
    match w.execute(Command::ReadSession).await.expect("session") {
        Reply::Session(v) => v.wiki_search.model,
        other => panic!("unexpected: {other:?}"),
    }
}

/// The most sockets seen while `dir` is chosen and checked to its end.
async fn check_folder(dir: &std::path::Path) -> (usize, usize, WikiModelState) {
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let _ = model(&w).await;
    let before = sockets();
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicUsize::new(before));
    let sampler = {
        let (stop, peak) = (stop.clone(), peak.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                peak.fetch_max(sockets(), Ordering::SeqCst);
                std::thread::sleep(Duration::from_micros(200));
            }
        })
    };
    w.execute(Command::PatchSettings {
        patch: json!({ "wiki_agent_search": true, "wiki_semantic": true, "wiki_model_dir": dir.display().to_string() }),
    })
    .await
    .expect("patch");
    let mut state = model(&w).await;
    for _ in 0..1200 {
        if state.state == "ready" || state.state == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        state = model(&w).await;
    }
    stop.store(true, Ordering::SeqCst);
    sampler.join().expect("sampler");
    (before, peak.load(Ordering::SeqCst), state)
}

#[tokio::test]
async fn checking_a_model_folder_opens_no_socket() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("tokenizer.json"), b"{}").expect("write");
    std::fs::write(dir.path().join("model.safetensors"), vec![0u8; 1 << 20]).expect("write");
    let (before, peak, state) = check_folder(dir.path()).await;
    assert_eq!(state.state, "failed", "{state:?}");
    assert!(state.reason.starts_with("not a supported model: model.safetensors "), "{state:?}");
    assert_eq!(peak, before, "a socket opened during the check");
}

// MOLT_WIKI_MODEL_DIR=<folder with blink's two files> cargo test -p molt-engine --test wiki_meaning_no_outbound -- --ignored
#[tokio::test]
#[ignore = "needs the real model folder in MOLT_WIKI_MODEL_DIR"]
async fn loading_the_real_model_opens_no_socket() {
    let dir = std::env::var("MOLT_WIKI_MODEL_DIR").expect("MOLT_WIKI_MODEL_DIR");
    let (before, peak, state) = check_folder(std::path::Path::new(&dir)).await;
    assert_eq!((state.state.as_str(), state.name.as_str()), ("ready", "blink-multilingual-64M"), "{state:?}");
    assert_eq!(peak, before, "a socket opened during the load");
}
