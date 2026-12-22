// SPDX-License-Identifier: GPL-3.0-or-later
#![no_main]
//! Control frames, links, tags and endpoints: the first byte picks the tag.
use libfuzzer_sys::fuzz_target;
use molt_net::*;

const TAGS: [&[u8]; 23] = [
    ext_frames::EXT_SUMMARY_TAG,
    ext_frames::EXT_WANT_TAG,
    ext_frames::EXT_RECORD_TAG,
    gap::GAP_WANT_TAG,
    gap::GAP_ANSWER_TAG,
    group_ack::GROUP_ACK_TAG,
    mirror_gossip::MIRROR_DECL_TAG,
    mirror_gossip::MIRROR_STATUS_TAG,
    mirror_gossip::MIRROR_WHO_TAG,
    piece_want::PIECE_WANT_TAG,
    poke::POKE_TAG,
    vault_frames::VAULT_RECEIPT_TAG,
    vault_frames::VAULT_REVEAL_TAG,
    vault_frames::VAULT_RESP_TAG,
    vault_frames::VAULT_ASK_TAG,
    vault_frames::VAULT_ROTATION_TAG,
    wallet_frames::WALLET_START_TAG,
    wallet_frames::WALLET_HINT_TAG,
    wallet_frames::WALLET_READY_TAG,
    wallet_frames::WALLET_R1_TAG,
    wallet_frames::WALLET_R2_TAG,
    wallet_frames::WALLET_ATTEST_TAG,
    b"",
];

fuzz_target!(|data: &[u8]| {
    let Some((pick, rest)) = data.split_first() else { return };
    let frame = [TAGS[usize::from(*pick) % TAGS.len()], rest].concat();
    let _ = gap::GapFrame::from_frame(&frame);
    if let Ok(f) = ext_frames::ExtFrame::from_frame(&frame) {
        let mut a = ext_frames::Assembler::new("aa");
        let _ = a.accept(0, "a", f, |_| false);
    }
    let _ = group_ack::GroupAck::from_frame(&frame);
    let _ = poke::Poke::from_frame(&frame);
    let _ = piece_want::PieceWanted::from_frame(&frame);
    let _ = vault_frames::VaultFrame::from_frame(&frame);
    let _ = wallet_frames::WalletFrame::from_frame(&frame);
    let _ = mirror_gossip::MirrorDeclFrame::from_frame(&frame);
    let _ = mirror_gossip::MirrorStatusFrame::from_frame(&frame);
    let _ = mirror_gossip::MirrorWhoFrame::from_frame(&frame);
    let text = String::from_utf8_lossy(rest);
    let _ = invite::InviteHandoverV2::decode(&text);
    let _ = envelope::open_outer(&[[7; 32]], &text);
    let _ = molt_core::relay::parse_s3_endpoint(&text);
    let _ = canonical_nostr_pk(&text);
    let _ = molt_core::log_tail::entries(rest, false);
});
