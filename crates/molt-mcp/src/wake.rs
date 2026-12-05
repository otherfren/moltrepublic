// SPDX-License-Identifier: GPL-3.0-or-later

//! The wake tools (`docs_archive/kanban/kanban_workflows.md` §6): the
//! `read_actions` list and the wake skill.

use molt_core::Command;
use serde_json::{json, Value};

use crate::{Scope, ToolDef, WAKE_SKILL};

/// The skill's `name` (its front matter), as read_session names it.
pub(crate) const WAKE_SKILL_NAME: &str = "moltrepublic-wake-script";

/// The wake skill as a reply, the node's port and config path filled in.
pub(crate) fn present_skill(mcp_port: u16, config_path: &str) -> Value {
    json!({
        "reply": "wake_skill",
        "name": WAKE_SKILL_NAME,
        "skill": crate::fill_wake_skill(WAKE_SKILL, mcp_port, config_path),
    })
}

/// The wake tools, in catalogue order.
pub(crate) fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_actions",
            command: "read_actions",
            scope: Scope::Seat,
            description: "What your seat can act on now - the entry point on every wake. `actions`: vote {proposal, surface, since}, task_start {task, occurrence?, begins, late}, task_wip {task}, task_startable {task}, poke {by, since}. Blocked or stuck work never appears. Ids only: read the text with quests_view. Empty = nothing to do.",
            schema: || json!({ "type": "object", "properties": {} }),
            build: |_| Ok(Command::ReadActions),
        },
        ToolDef {
            name: "wake_skill",
            command: "read_session",
            scope: Scope::Seat,
            description: "The agent skill for this node's wake command: a step-by-step guide to build and check a safe wake script (prompt, script, tool allow and deny lists), with this node's MCP port filled in. The same text the GUI's Show agent skill shows; save it as SKILL.md for a harness that loads skills from disk.",
            schema: || json!({ "type": "object", "properties": {} }),
            // never executed: `call_tool` answers first
            build: |_| Ok(Command::ReadSession),
        },
    ]
}
