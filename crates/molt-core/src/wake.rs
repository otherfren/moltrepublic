//! The wake contract (`docs_archive/kanban/kanban_workflows.md` §6.1): the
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
    /// A timed task of this seat reached its start (minus the lead).
    TaskStart {
        /// The task.
        task: String,
        /// The occurrence's original date, for a series.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurrence: Option<String>,
        /// When it begins (`YYYY-MM-DDTHH:MM` UTC); with `task` the key a
        /// moved start fires anew under.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        begins: String,
        /// The start has passed.
        late: bool,
    },
    /// This seat's task in progress.
    TaskWip {
        /// The task.
        task: String,
    },
    /// This seat's `todo` task that is not blocked.
    TaskStartable {
        /// The task.
        task: String,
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
            WakeAction::TaskStart {
                task: id(7),
                occurrence: None,
                begins: "2026-10-12T14:00".into(),
                late: false,
            },
            WakeAction::TaskStart {
                task: id(9),
                occurrence: Some("2026-10-26".into()),
                begins: "2026-10-26T09:00".into(),
                late: true,
            },
            WakeAction::Vote { proposal: 3, surface: Surface::Quests, since: 5 },
            WakeAction::Poke { by: "walter".into(), since: 6 },
        ])
        .expect("json");
        assert_eq!(
            v,
            json!([
                {"kind": "task_start", "task": id(7), "begins": "2026-10-12T14:00", "late": false},
                {"kind": "task_start", "task": id(9), "occurrence": "2026-10-26", "begins": "2026-10-26T09:00", "late": true},
                {"kind": "vote", "proposal": 3, "surface": "quests", "since": 5},
                {"kind": "poke", "by": "walter", "since": 6}
            ])
        );
    }
}
