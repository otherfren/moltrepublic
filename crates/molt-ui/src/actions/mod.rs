// SPDX-License-Identifier: GPL-3.0-or-later
//! The window's callback wiring, grouped by screen/surface. Every handler
//! turns a click into a [`molt_core::Command`] on the shared engine (or a
//! UI-local change followed by a surfaces re-read) - the GUI drives the
//! same command set an MCP agent does, co-equal.

pub(crate) mod board;
pub(crate) mod consulate;
pub(crate) mod customers;
pub(crate) mod diplomacy;
pub(crate) mod bots;
pub(crate) mod ext_files;
pub(crate) mod chat;
pub(crate) mod org;
pub(crate) mod relays;
pub(crate) mod ritual;
pub(crate) mod settings;
pub(crate) mod vault;
pub(crate) mod wake;
pub(crate) mod wallet;
pub(crate) mod workspace;

#[cfg(test)]
pub(crate) use ritual::seed_word_rows;
