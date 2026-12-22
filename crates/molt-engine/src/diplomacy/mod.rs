// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's part in the DAO key (`docs/12_dao_chat.md`): making it and
//! signing with it, as state machines without I/O. The engine does not drive
//! them yet.

#![cfg_attr(not(test), expect(dead_code, reason = "the engine does not drive them yet"))]

mod keyrun;
mod sign;

#[cfg(test)]
mod keyrun_tests;
#[cfg(test)]
mod sign_tests;
