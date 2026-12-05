//! The wake contract (`docs/06_robo_scrum.md` §4.4, §4.6): the
//! reasons a trigger may wake a seat, the environment its command runs
//! with, and the `read_actions` entries it finds.

use serde::{Deserialize, Serialize};

use crate::{MemberId, Surface};

/// Every reason a trigger may wake a seat, in `[node] wake_on` spelling.
pub const WAKE_REASONS: [&str; 4] = ["poked", "vote_pending", "kanban", "task_start"];

/// The reason a chain divergence that did not heal carries
/// (`chain_divergence_plan.md` S4); never switched off by `wake_on`.
pub const CHAIN_STUCK_REASON: &str = "chain_stuck";

/// The reason a test wake carries; never switched off by `wake_on`.
pub const TEST_REASON: &str = "test";

/// The environment a wake command runs with: why, who poked, the
/// workspace, pending votes and the `read_actions` length.
pub const WAKE_ENV: [&str; 5] = [
    "MOLT_WAKE_REASON",
    "MOLT_WAKE_BY",
    "MOLT_WAKE_WORKSPACE",
    "MOLT_WAKE_PENDING",
    "MOLT_WAKE_ACTIONS",
];

/// One entry of the `read_actions` list: only what the seat can act on now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeAction {
    /// A proposal waits for this seat's vote.
    Vote {
        /// The proposal.
        proposal: u64,
        /// Its surface.
        surface: Surface,
        /// When it was proposed (unix seconds; 0 = unknown).
        since: u64,
    },
    /// A story in progress on a board in execution.
    Story {
        /// The story.
        story: String,
        /// Its board.
        board: String,
        /// Its title.
        title: String,
    },
    /// A member poked this seat and the chat was not read since.
    Poke {
        /// The poker.
        by: MemberId,
        /// When the first unread poke arrived (unix seconds).
        since: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(n: u32) -> String {
        format!("{n:032x}")
    }

    #[test]
    fn the_list_entries_serialize_by_kind() {
        let v = serde_json::to_value(vec![
            WakeAction::Story { story: id(7), board: id(1), title: "a".into() },
            WakeAction::Vote { proposal: 3, surface: Surface::Quests, since: 5 },
            WakeAction::Poke { by: "b".into(), since: 6 },
        ])
        .expect("json");
        assert_eq!(
            v,
            json!([
                {"kind": "story", "story": id(7), "board": id(1), "title": "a"},
                {"kind": "vote", "proposal": 3, "surface": "quests", "since": 5},
                {"kind": "poke", "by": "b", "since": 6}
            ])
        );
    }
}
