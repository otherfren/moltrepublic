// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's part in the DAO key (`docs/12_dao_chat.md`): making it and
//! signing with it, as state machines without I/O, and the driver that runs the
//! first in the engine.

mod drive;
mod keyrun;
#[cfg_attr(not(test), expect(dead_code, reason = "nothing signs before the store holds its records"))]
mod sign;

pub(crate) use drive::DaoRt;

#[cfg(test)]
mod drive_tests;
#[cfg(test)]
mod keyrun_tests;
#[cfg(test)]
mod sign_tests;
