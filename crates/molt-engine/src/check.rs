// SPDX-License-Identifier: GPL-3.0-or-later

//! The pre-check of client text (`docs/13_client_text_precheck.md`): who
//! asks, and what is kept from them.

use molt_core::check::CheckState;
use molt_net::ext_frames::Hash;

use crate::ext_store::consulate::{messages, request_of};
use crate::ext_store::shelf::hash_of;
use crate::State;

/// How far a message's `about` is followed.
const ABOUT_DEPTH: usize = 8;

/// Who gave a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Caller {
    /// The engine, or a handle nobody named: no window.
    #[default]
    Internal,
    /// This node's window.
    Window,
    /// An MCP client with the seat key, or on stdio.
    Seat,
    /// One with the read-only key.
    Read,
    /// The checker of client text.
    Checker,
}

impl State {
    /// How the client text behind request or message `id` stands. `None`:
    /// the check is off, or no client's text is behind it.
    pub(crate) fn check_of(&self, id: &Hash) -> Option<CheckState> {
        if !self.session.settings.consulate_check {
            return None;
        }
        let shelf = self.ext.open.as_ref().map(|o| &o.shelf);
        let mut id = *id;
        for _ in 0..ABOUT_DEPTH {
            // nothing says it was checked
            let Some(e) = shelf.and_then(|s| s.root(&id)) else { break };
            if request_of(e).is_some() {
                return Some(CheckState::NotSetUp);
            }
            let Some(m) = messages(e).next() else { break };
            id = hash_of(m.about.as_ref()?);
        }
        Some(CheckState::NotChecked)
    }

    /// Whether the running command must leave out the client text behind
    /// `id` and all that may quote it.
    pub(crate) fn withholds(&self, id: &Hash) -> bool {
        self.caller != Caller::Window && self.check_of(id).is_some_and(|c| !c.passes())
    }
}
