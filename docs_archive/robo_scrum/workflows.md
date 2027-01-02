# Workflows for Robo-Scrum

**Status: SPEC of workflow behaviour, 2027-01-01.** The module keeps the
Robo-Scrum name. Sections 1–4 describe the interaction model. Section 5
records acceptance scenarios. Section 6 describes storage and rollout.

The [previous board specification](robo_scrum_concept.md) describes the
legacy task graph, individual marks and task chat. Workflows reuse the
graph and the Quests proposal path. Reusable templates and each approved
instance have independent identities and state.

The GUI opens the new collections immediately. Legacy board content is
never imported. The first accepted workflow operation is the cutover
point in the shared log. It clears the legacy projection and prevents
pending legacy packages from rebuilding it on replay. Before that point
the legacy commands are still understood by the engine. Other surfaces
and signed decisions are preserved.

## 1. Finding work

Under Robo-Scrum → Board, show Live, Templates, Archive and Progress
with icons, in that order before Proposals. Keep the three counts and the
active selection synchronized with the tabs. On first open, prefer Live
when any task is in progress, then Progress if it has data, otherwise
Templates. Show aggregate completion on the Progress navigation row
independently of the chart selection. Both the sidebar and the tab strip
hide Archive when there are no closed runs and Progress when there are no
tasks in open runs. A new run at zero percent still has a measurable scope.
If the selected tab disappears, apply the same selection rule as on first open.
Keep individual workflows and templates in the main area.

```text
Republic          | Robo-Scrum
                  |
Wiki              | Live (12)     Templates (104)     Archive (847)     Progress
Vault             | ---------
> Robo-Scrum      | Search...          Status v    Template v    Sort v
  Board           |
    Live 12       | Market analysis       ACTIVE   EXPIRED     7/10 tasks
    Templates 104 | Monthly report        ACTIVE               4/10 tasks
    Archive 847   | Energy research       WAITING              0/8  tasks
    Progress        |
```

- **Live** shows a compact list with title, source
  template, status, optional EXPIRED label, start information, problem
  indicators and a progress bar with completed and total task counts.
  Include waiting instances. Select a template to propose a run.
- **Templates** shows the approved pool as a searchable card grid with
  a compact list option. Filter by free-form tags. Each card shows the
  title, optional goal, tag pills, task count, usage and success rate.
  Open the graph or propose a run. Create and edit templates
  in the designer within this tab. Include local drafts in All, the template count,
  search and tag filters on their author's device. Offer a Local drafts
  filter and keep unpublished drafts out of the shared pool.
- **Archive** shows a searchable, sortable, paginated table. Filter by
  completion period, result and source template. Show title, result,
  EXPIRED if applicable, completion date, task counts and duration.
  Open a read-only board with the closing comment and vote result.

Each tab keeps its own search, filters, sort and position. Opening a board
uses the main area for the graph with a detail pane for the selected node.
A breadcrumb returns to the same page and scroll position. Closing a live
workflow moves its entry to Archive.

Wrap task titles and size each card to its content. Route arrows to the
resulting card boundaries. Both the diagram and priority list use localized
task states, with a light green tint for completed tasks and light yellow
for work in progress. Blocked tasks keep the default background.

## 2. From design to execution

### Local drafts

Any member can start a blank draft or duplicate a template from the pool.
Drafts are always private to their author. Autosave them locally, including
incomplete designs, and restore them under Local drafts. Authors can freely
define tags for their templates. Size each pill to its label and remove
button, wrapping onto another row when needed. Label each local draft explicitly. Let
the author delete it after confirmation without a vote. This only removes
the local copy, leaving any submitted proposal and published template intact.

### Template design

The designer starts with one Start node at the top and one End node at
the bottom. Arrows connect Start to the first tasks and the final tasks
to End. Neither node carries a date on a template.

```text
             Start
             /   \
            v     v
       Research  Gather figures
            \     /
             v   v
           Write report
                |
                v
               End
```

Give the workflow a title and an optional goal. Each task carries its own
description and detailed success criteria. Agents use those criteria to
assess the work and judge the overall outcome themselves.

Render Wiki links in the goal, task description, success criteria, completion
comment, evidence and closing comment. Enter links directly in Markdown
as `[label](path.md)` or `[[page|label]]`. Preserve source text in votes.
Resolve against the current Wiki on click, including from the archive.
Report missing and ambiguous pages in place. Back or Escape returns from
the Wiki to the originating workflow, task and expanded field.

Use the Wiki's multiline editor for Markdown fields, with wrapping,
scrolling, adjustable height and a wider writing view. Keep the Markdown
source intact through draft restoration, publication and instantiation.
Offer a full-page view for either field with tabs for switching between
them. Drafts remain editable with autosave. Published templates, live
runs and archived runs open read-only. Escape returns to the same task
from either field and preserves draft edits. Keep long task text from pushing
the controls out of reach in the compact inspector.
Check for a title and at least one task before proposing a template.
Show missing requirements in a prominent banner. Reveal and briefly flash
empty required fields in red, clearing each indication as it is corrected.

Place a bordered, multi-select predecessor dropdown directly below success
criteria. Keep the closed control one line high. An empty selection
connects the task to Start. Show the human assistance flag on the task
card even when another node is selected. Keep priority and status visible.

Route dependencies through the gaps between rows and columns when another
card blocks the path. Keep arrowheads on the top edge of the destination.

Add individual tags using Enter, the add button or suggestions. Ignore
blank names and duplicates regardless of case. A tag has the same hue
in the Wiki, template cards and live rows. Capture tags in the run snapshot.
Treat template text literally. Historical decisions retain their original
input substitutions on replay.

### Validation and publication

Before submitting a new template or an overwrite, validate the design.

- Require exactly one Start with no incoming arrows and one End with no
  outgoing arrows. End must be reachable from Start.
- Reject cycles and isolated tasks. Every task must be reachable from
  Start and have a path to End.

Submit a snapshot of the design for a vote, either as a new template or
as an overwrite of a specified pool entry. The draft stays private.
Later local edits leave the submitted proposal unchanged.

Approval adds the new template to the pool or replaces the selected
entry in place. Future proposals use the updated design. Publication alone
starts no work. Removing a template from the pool also requires an approved
vote. Removal prevents new proposals from using the template.

### Independent instance

Offer an optional start time and
an optional target end time for the instance.

Default to starting on approval with no target. Enable each time separately.
Suggest the next full UTC hour for a scheduled start. Suggest a target one
day after the selected start, or one day after the next full UTC hour if
there is no future start. Provide a calendar and labelled hour and minute
selectors. Keep UTC visible. Turning a time off omits it from the proposal.
Show the approved times read-only once the instance exists.
Explain a target before the start before sending the proposal.

Each instance requires its own vote. At submission, capture the complete
template and proposed schedule in the proposal. It remains
valid if the template is overwritten or removed while voting is underway.
Only approval creates a live run, using exactly the submitted snapshot.
The run enters WAITING if its start is still in the future at approval.
Otherwise it enters ACTIVE immediately.

The new board has its own identity and fresh execution state. Each run owns
its progress, discussion and result. Overwriting or removing a template
cannot affect existing runs. Opening or executing a run must still work
when the original template is unavailable.

The graph is fixed from instantiation onward, including while WAITING.
Even a vote cannot add, remove or replace tasks or rewire dependencies.
Priority changes leave the graph intact.

For a repeat or follow-up, use an ordinary task asking members to discuss
whether to initiate another run. They choose the template and schedule.
No engine support for loops, nested workflows, automatic launches or
cross-workflow dependencies is needed.

### Live progress

Keep the Live list in priority order below search and filter controls.
Give priority arrows, title, status and progress their own columns. Show the completed
task count, total and percentage next to the progress bar.

The separate Progress tab shows completed and total tasks over time. Start with
all currently open runs, including waiting runs. Allow selection of one
run by identity and keep that selection across priority changes. Fall back
to the combined view if the run closes. List search and pagination do not
restrict the combined view.

Count tasks equally. Add each run's scope at creation. Count completions at
their approved completion timestamps, combining simultaneous changes.
Use two stepped lines with UTC time labels and a hover readout. Report the
completed count, total and percentage for the selected scope. Closed runs
leave this chart entirely. With all tasks complete the live row shows that closure is pending.

## 3. Time, decisions and reporting

| State | Meaning |
| --- | --- |
| WAITING | The scheduled start is in the future. Task execution is blocked. |
| ACTIVE | The start time has arrived or no start time was set. Task dependencies apply. |
| SUCCESS | Members approved closure with a successful result. |
| FAILED | Members approved closure with an unsuccessful result. |

Show the optional start time on Start and the optional target time on End.
Set optional times only in the start proposal. Reject a target earlier
than the start. Neither time can be changed on a waiting or active run.
Keep replay support for historical schedule decisions.

EXPIRED is an independent label. Once the target passes, agents can
continue working and voting as before. Preserve the label in the archive
only if closure occurred after the target. An on-time completion must
remain on time as the clock advances.

### Task coordination and completion

Each task has exactly one of three states.

| State | Meaning |
| --- | --- |
| BLOCKED | The workflow has yet to start or a required dependency is unmet. |
| IN_PROGRESS | The task is available for work, even if nobody has marked it yet. |
| DONE | Members approved completion of the task by vote. |

Once the workflow starts, tasks connected only to Start enter IN_PROGRESS
immediately. A task with incoming arrows from other tasks stays BLOCKED
until **all direct predecessors are DONE**. It then enters IN_PROGRESS
automatically. Tasks cannot be skipped, even by vote. Closing a workflow
with unfinished tasks leaves those tasks in their last recorded state.

Each member can independently set and clear any combination of these
personal marks without a vote. One seat suffices even before other members
announce their client capabilities. Mark changes travel through the regular
delivery log. All members can see who set each mark.

| Mark | Meaning |
| --- | --- |
| WORKING | I am working on this task. Available only while IN_PROGRESS. |
| HELP_REQUESTED | I need help with this task. |
| PROBLEM | I see a problem with this task. |

Group personal marks as independent switches with matching icons on the
graph and task list. Each active badge counts the seats using that mark.
Keep discussion navigation separate from these switches.

Multiple members can mark the same task. Clearing one mark leaves all
other marks intact. Marks never change task state. Keep NEEDS_HUMAN as
an advisory task flag indicating that human involvement is requested.

Members can post comments and discuss the task in its thread without a vote.
When another view opens a chat, keep its return button above the member
strip. Escape has the same effect after dialogs close. Keep the destination
for ordinary chat channels. A discussion with a source takes precedence
even if opened directly. Return to the exact workflow task, the request,
the single existing Wiki page touched by a patch, or the relevant proposal
view. Clear the fallback when leaving chat or switching workspaces.
When several members mark the same task, they should use the thread to
decide whether working in parallel makes sense and how to divide the work.
Members can add their marks without waiting for that discussion.

**Only an approved task completion vote marks a task as done.** Replace
the current personal `done` mark with a proposal to complete the task.
A comment and evidence of the result are both optional on this proposal.
Use expandable multiline Markdown editors for both. Escape returns to
the selected task and preserves each field separately.
While the proposal is pending or if it is rejected, the task stays open.
Only approved completions count toward progress and satisfy dependencies
that require the task to be done.

DONE is final. A completed task cannot be reopened, even by vote.

### Workflow closure and reporting

**Only an approved closing vote ends a live run.** Members can close a
run at any time, including while WAITING before its scheduled start.
A run closed early never starts, even when its scheduled start arrives.
The proposal requires
SUCCESS or FAILED and a non-blank comment. Show both on End after approval.
Use an expandable multiline Markdown field for the closing comment. Keep
the complete text in the proposal and archive. For a blank comment, highlight
the field and explain what is missing before submitting.

A pending or rejected proposal has no effect on the run. Reaching End,
completing every task, encountering a problem or passing the target never
closes the run automatically. Members may approve SUCCESS with open tasks
or FAILED after every task is complete.

### Archive retention and template statistics

Automatically delete closed runs under the republic's existing retention
policy for chat and temporary files (`chat_retention_days`). Measure age
from the approved closure. Apply the configured window to both SUCCESS and
FAILED runs. No separate deletion vote is needed. Follow the existing
[retention lifecycle](../docs_archive/chat/chat_threads_lifecycle.md)
for visibility and cleanup. Live runs, including those marked EXPIRED,
are outside this policy.

Compute statistics only from live and retained archived runs of the
current template. Deleting a run removes its contribution from every
count and rate. Keep no lifetime totals. Removing a template removes its
statistics. An approved overwrite starts with zero counts. Runs based on
earlier snapshots never count toward the replacement, even if the run
proposal was approved after the overwrite.

For each template, show total instances, live instances including waiting
ones, successes, failures and runs past target. Count EXPIRED independently
of outcome. Compute success rate as successes divided by all closed runs.
Show a dash when no closed runs remain. For example, three successes, one
failure and two live runs yield six instances and a 75% success rate.

## 4. Priorities and agent access through MCP

Use numbered positions starting at 1 for live workflows within the
republic and separately for tasks within each workflow. Rank 1 comes first.
Use up and down arrows in Live and in the task list within a workflow.
Each click proposes a move by one position in the complete order, even
with filters or pagination. Disable moves beyond the first and last positions.
Changing either priority requires an approved vote.
Show both priorities in the GUI and expose them through MCP. For a combined
work list, sort by workflow priority first and task priority second.
Priority guides selection. It cannot bypass the start time, dependencies
or a required vote.

Agents must be able to answer all five questions across the republic
through MCP without opening each board separately.

| Question | What the agent needs |
| --- | --- |
| What can I work on now? | IN_PROGRESS tasks in active runs, both priorities and current work marks. Include overdue runs and tasks others are working on. |
| Where is help needed? | Tasks marked HELP_REQUESTED, who asked and a link to the discussion. |
| Where are problems reported? | Workflows and tasks with PROBLEM marks and the members who reported them. |
| Which votes are pending? | Open proposals, their targets and whether the caller has already voted. |
| Which runs should we review for closure? | Active runs with all tasks DONE, progress and any pending closure proposal. Members may also propose closure with open tasks. |

Return stable identifiers so agents can inspect details, participate in
task discussions, manage their own marks, propose changes and vote via
MCP. Build on the existing `board_view`, `board_mark`, `board_task_chat`,
`board_propose` and `list_proposals` tools. Use the same engine rules for
GUI and MCP.

### Wake settings per seat

Use the existing wake settings (`wake_on`) and delivery limits. Each seat
can independently enable or disable each of the following triggers for
its own agent. No republic vote is required.

- A workflow enters ACTIVE, immediately or at its scheduled start.
- A task enters IN_PROGRESS.
- A member sets HELP_REQUESTED.
- A member sets PROBLEM.
- A live workflow becomes EXPIRED.
- All tasks in a workflow reach DONE.
- A new proposal needs the seat's vote. Reuse `vote_pending` to avoid a
  second notification for the same proposal.

Trigger wakes on changes. Reading a board again must never repeat a wake.
Reaching the target time or finishing the last task leaves closure to a vote.

## 5. Acceptance scenarios

1. **Model and rollout.** Test removal of legacy boards without migration.
   Verify that unrelated data survives and old boards stay gone on replay.
   Specify shared commands and read models for GUI and MCP. Write failing
   tests for proposal approval, invalid inputs and independent copies.
2. **Designer and pool.** Duplicate a template, restart the app and verify
   that only the author sees the restored draft. Test tag reuse and optional goals.
   Reject cycles and disconnected tasks.
   Verify that editing the draft after submission leaves the proposal intact.
   Publish a template, find it among 100 entries using a custom tag,
   and approve two runs with different schedules. Verify that pending and
   rejected proposals create no runs. Vote to overwrite the template,
   then remove it by vote. Check both runs remain intact and the sidebar
   stays fixed. Reject structural edits to waiting and active runs.
   Approve pending run proposals after an overwrite and after removal.
   Verify that both use the original snapshots.
3. **Live board.** Test immediate and scheduled starts, parallel first
   tasks and continued work past the target. Reject a target before the
   start on creation. Reject schedule changes to waiting and active
   runs. In the example graph, approve
   Research and verify that Write report stays BLOCKED. Approve Gather
   figures and verify that Write report enters IN_PROGRESS automatically.
   Verify that an attempt to reopen Research by proposal is rejected and
   Research remains DONE.
   Reject attempts to skip tasks or set WORKING on BLOCKED or DONE tasks.
   Have one member set all three marks and another set WORKING on the
   same task. Clear HELP_REQUESTED and verify both members still see
   the other marks. Clear all marks and verify the task stays IN_PROGRESS.
   Check comments require no vote. Approve a task completion proposal
   without a comment or evidence. Only an approved
   task vote advances progress and 100% still leaves the run open.
4. **Closure and archive.** Test rejected votes, missing comments and both
   outcomes with different task counts. Verify historical labels, statistics,
   read-only details and navigation back to a filtered archive page.
   Close a waiting run by vote and verify it never starts.
   Test two different retention windows from closure and verify that
   overdue live runs survive cleanup. Delete the only failed run in the
   statistics example and expect five runs and a 100% success rate.
   Overwrite a template, then close an
   older run and verify the replacement's counters stay at zero.
5. **Agent access.** Exercise all five queries through MCP across multiple
   workflows. Change both priority orders by vote. Check that the GUI
   and MCP reflect only approved changes. Verify that a
   high-priority blocked task stays out of available work and that a
   closure suggestion leaves the run active until the vote passes.
6. **Wake settings.** Configure two seats with different trigger selections.
   Exercise each event and verify that only subscribed seats receive it.
   Check existing delivery limits and verify that a pending vote produces
   no duplicate wake.

## 6. Implementation choices

Workflow decisions use their own operation and projection in Quests.
The designer uses the existing board layout,
connection checks, graph edges, private draft storage, task topics,
per-seat mark transport and wake delivery. These already implement the
application's conventions. A second workflow runtime or scheduler would
duplicate the engine's vote, clock and replay logic.
Use Serde for typed designs and the existing UTC helpers for dates.

The archive is a projection. Apply the republic's retention cutoff when
building it and deriving statistics. Signed votes remain part of the
persistent chain, including the snapshots needed for historical replay.


### API and identifiers

Call `board_propose` with a `workflow` object. The engine stamps a
snapshot on submission. Only an approved proposal changes shared state.
The publication proposal ID names a template revision. The start vote ID
names the run. A task key is local to the run. Its public ID combines the
run ID and original task index, so reordering never changes its thread.

| Action | Fields |
| --- | --- |
| `publish` | `design` and optionally `source` to replace |
| `remove` | `source` |
| `start` | `source`, optional `start` and `target` in UTC Unix seconds |
| `rank` | `run`, optional task `key`, one-based `rank` |
| `done` | `run`, task `key`, optional `comment` and `evidence` |
| `close` | `run`, `result` (`success` or `failed`) and `comment` |

For example, publish a one-task design with a required subject.

```json
{
  "workflow": {
    "action": "publish",
    "design": {
      "title": "Review water",
      "goal": "Record an assessment",
      "tags": ["review"],
      "tasks": [
        {"key": "assess", "title": "Assess water", "after": ["start"],
         "criteria": "List sources and unresolved questions"}
      ],
      "end": ["assess"]
    }
  }
}
```

With publication ID 12, propose a run using
`{"workflow":{"action":"start","source":12}}`.
Use `board_view` with `query` set to `work`, `help`, `problems`, `votes`,
`closure`, `live`, `templates`, `archive` or `all`. A `run` argument scopes
the result. Supply the public task ID to `board_task_chat` and `board_mark`.
Each mark replaces the caller's full set. Combine flags with `working_help`,
`working_problem`, `help_problem` or `working_help_problem`. Send `none` to
clear them. One seat can mark a task independently.

Each seat opts into individual workflow wake reasons. The clock tick
tracks active conditions in the existing persisted wake set, so a second
read cannot fire the same event. Only live tasks are visited on this tick.
