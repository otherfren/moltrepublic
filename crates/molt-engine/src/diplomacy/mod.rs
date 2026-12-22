// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's part in the DAO key (`docs/12_dao_chat.md`): making it and
//! signing with it, as state machines without I/O, and the driver that runs the
//! first in the engine.

mod drive;
mod keyrun;
#[cfg_attr(not(test), expect(dead_code, reason = "nothing signs before the store holds its records"))]
mod sign;

pub(crate) use drive::DaoRt;

/// The most `t * n` a key is made for. The dearest step grows with it and runs
/// on the actor: 0.16 s at 40 of 40 (`crates/molt-daokey/tests/cost.rs`). Not a
/// rule of the chain: a walk checks a record of any size.
const KEY_WORK_MAX: u32 = 1_600;

pub(crate) fn key_fits(t: u16, n: u8) -> bool {
    u32::from(t) * u32::from(n) <= KEY_WORK_MAX
}

#[cfg(test)]
mod drive_tests;
#[cfg(test)]
mod keyrun_tests;
#[cfg(test)]
mod sign_tests;
