// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine's unit tests over the actor (`State`) and the public
//! `WalletHandle` surface, one file per concern (review E8); the shared
//! fixtures live in [`support`].

pub(crate) mod support;
pub(crate) use support::{plain_state, reopen_chain_signer, stored_chain_signer, tiny_bmp_header, with_log};

mod chat_tests;
mod download_tests;
mod dump_tests;
mod files_moot_tests;
mod files_gate_tests;
mod files_tests;
mod founding_tests;
mod governance_tests;
mod join_tests;
mod logo_tests;
mod proposal_store_tests;
mod recovery_tests;
mod relay_gate_tests;
mod session_tests;
mod thread_tests;
mod upload_refs_tests;
mod wiki_agent_tests;
mod wiki_meaning_tests;
mod workspace_tests;
