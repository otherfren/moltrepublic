// SPDX-License-Identifier: GPL-3.0-or-later
#![no_main]
//! Peer JSON: parse, then the canonical bytes and the board fold over it.
use libfuzzer_sys::fuzz_target;
use molt_core::{board_fold, chain};

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<molt_core::EventEnvelope>(data);
    let _ = serde_json::from_slice::<molt_net::invite::RitualMsg>(data);
    if let Ok(b) = serde_json::from_slice::<molt_core::ChainBlock>(data) {
        let _ = chain::approval_bytes("r", b.height, &b.change);
        let _ = chain::approval_bytes_v3("r", b.height, &b.prev, &b.change);
        let _ = chain::block_id_bytes("r", &b);
        let _ = chain::block_link_bytes("r", &b);
    }
    if let Ok(c) = serde_json::from_slice::<molt_core::CheckpointState>(data) {
        let _ = chain::checkpoint_canonical_bytes(&c);
    }
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
        let _ = board_fold::validate_board_wire(&v);
        let _ = board_fold::derive(&board_fold::board_fold(&[v], &Default::default()));
    }
});
