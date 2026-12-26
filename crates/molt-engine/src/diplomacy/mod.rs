// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's part in the DAO key (`docs_archive/diplomacy/diplomacy.md`): making it and
//! signing with it, as state machines without I/O, and the driver that runs
//! them in the engine. And the partners: the store's rules, card, links and
//! contacts, and the post.

mod beside;
pub use logo_check::outside_image;
pub(crate) use beside::PIECES_EVERY;
mod book;
pub(crate) mod check;
mod contact;
mod drive;
mod group;
mod inbox_key;
mod index;
mod keyrun;
mod logo_check;
mod message;
mod news;
mod post;
mod sign;
mod waits;

pub(crate) use book::Diplomacy;
pub use contact::link_fingerprint;
pub(crate) use drive::DaoRt;

pub(crate) use message::Listing;

/// The partners' place in the engine.
#[derive(Default)]
pub(crate) struct DipRt {
    /// The open workspace's store of Diplomacy's records.
    pub(crate) ext: crate::ext_store::ExtRuntime<Diplomacy>,
    drawing: inbox_key::Drawing,
    post: post::Post,
    group: group::Read,
}

/// The most `t * n` a key is made for. The dearest step grows with it and runs
/// on the actor: 0.16 s at 40 of 40 (`crates/molt-daokey/tests/cost.rs`). Not a
/// rule of the chain: a walk checks a record of any size.
const KEY_WORK_MAX: u32 = 1_600;

pub(crate) fn key_fits(t: u16, n: u8) -> bool {
    u32::from(t) * u32::from(n) <= KEY_WORK_MAX
}

#[cfg(test)]
mod beside_tests;
#[cfg(test)]
mod check_gone_tests;
#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod contact_tests;
#[cfg(test)]
mod drive_tests;
#[cfg(test)]
mod keyrun_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod line_tests;
#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod rekey_tests;
#[cfg(test)]
mod restored_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod hostile_tests;
#[cfg(test)]
mod sign_tests;
#[cfg(test)]
mod waits_tests;
