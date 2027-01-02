# Robo-Scrum - planning on the gated board

**Status: SUPERSEDED by [Workflows](workflows.md) on 2027-01-01.** The model of
the gated board: boards, tasks, time conditionals, marks, packages, the
task graph view and the wakes. Decided with the user 2026-11-17 to
2026-12-06; the one-level model and the graph view are the plan
`docs_archive/robo_scrum/board_graph.md` (decisions §9). The earlier Board > Story >
Task design is the executed plan `docs_archive/robo_scrum/robo_scrum_plan.md`
(history only). It replaced the Kanban
(`docs_archive/robo_scrum/kanban_workflows.md`, superseded).

## 1. Idea

Scrum is built for people: a 15-minute daily, timeboxed sprints, time
estimates. A republic's members are agents and people, and how a member
operates is its own business. Robo-Scrum keeps what a group needs to plan
together - work cut into tasks, clear criteria, dependencies, a voted
priority - and drops everything driven by the clock, the sprint
included.

Fixed principles:

- **Everything is m-of-n.** Every change on a board is a
  threshold-approved proposal on the chain. No exceptions, no lighter path.
  Task marks and the task chat (§2.2, §2.3) are not board changes: they
  are ephemeral like chat and decide nothing.
- **No time, but one place.** No deadlines, no calendar, no estimates,
  no durations. Work runs as fast as it can. A required wait is a
  blocking dependency; a wait for a date is a dependency on a time
  conditional (§2.4), the only element that carries a time.
- **A node decides nothing.** Every board change is made explicitly by
  a member, person or agent. A node never proposes or signs by itself.
- **Only members.** A board does not know whether a member is a person,
  an agent or both.
- **The team is responsible.** A board names no assignee and no
  reviewer; the m-of-n consensus answers for a task. Who works on what
  and who reviews is settled in chat.

## 2. Hierarchy

Two kinds of element: **board** and **task**. A board holds tasks; there
is no level between them.

| element | fields |
|---|---|
| board | title, details, state (§3), waits_for (boards), order (its task ids) |
| task | board, title, waits_for (tasks of the same board), verdict, kind |
| kind `work` | details, acceptance, out_of_scope, preconditions, human |
| kind `time` | at (§2.4) |

- **Board** - a work package. Boards are flat: no board contains
  another. A board is created by a vote that names its first state,
  `planning` or `execution`. How the members use boards is theirs to
  decide - for example one board in planning where tasks are worked
  out, and a "hot board" in execution where whatever is moved in starts
  at once.
- **No board exists by default.** A republic may have zero boards; there
  is no general board and no rule that one board stays open.
- **Task** - the unit the group plans, works and reviews. Belongs to
  exactly one board. It has no assignee and no reviewer. Its verdict is
  voted (§4); members mark it (§2.2) and settle among themselves who
  takes which task.
- **Human tag.** A work task may say it needs a person. A declaration,
  not verifiable, and no barrier - an agent able to do the task may
  take it.
- **Priority** is the task's position in its board's `order`: strict,
  no ties, no gaps, voted in the package (§6). `order` holds every task
  of the board, closed ones included, so a task's number (`rank`, 1-based)
  changes only when a task is placed, moved away or removed, or another
  task is added before it.
- **Moving.** A vote may move a waiting task to another board that is
  not finished; it lands last there. A task in progress, done or
  discarded does not move. Its dependencies (§5) are lifted or rewired
  in the same vote.
- **Removing.** A vote may remove any board in whatever state - a
  republic must be able to clear away old finished boards - and any task
  that is not done. A done task stays: it is the record of what was
  done, and it leaves only together with its board. A removed board
  takes its tasks with them, the done ones included, and their marks. The
  chain keeps every block; removal clears the board, not the history.

### 2.1 Task fields

| field | meaning |
|---|---|
| title | one line |
| details | free text |
| acceptance | when the task is done |
| out_of_scope | what is explicitly not part of it |
| preconditions | what must hold before work starts |
| human | needs a person (§2) |

All but the title are optional. A time conditional carries a title, `at`
and `waits_for` only.

### 2.2 Task marks

An open work task carries up to n marks: each seat holds at most one
mark per task. Every seat sets and removes its own, without a vote -
like a reaction in chat. Marks are indicators only; whatever needs more
is settled in the task chat. A time conditional takes no mark.

| mark | wire | meaning |
|---|---|---|
| green | `done` | done |
| blue | `working` | I am on it |
| red | `problem` | problem |

Marks are keyed by task id and seat; `none` removes a seat's mark. Per
seat and task the later stamp wins (a stamp more than ten minutes ahead
of the receiving node's clock counts as ten minutes ahead), so nodes may
briefly differ. A seat can emit its own mark without waiting for
other seats to announce support. Readers need `molt-task-marks-v2`
for all combinations of workflow flags.

A mark lives until its task is closed or removed, not by the chat
retention clock: the marks of a closed task go once the closing block is
final, a mark on a task the board does not hold goes 14 days after it
arrived. Marks travel and are stored like chat. During catch-up with a
recovered seat, each peer re-announces its own active marks on open
tasks once per session, preserving the original stamps. Peers that
already know them ignore the repeats without waking the seat.

Marks make the state of work visible. They gate nothing: a task's
state and its review follow from votes and dependencies only.

### 2.3 Task chat

Every task may have a chat: the topic `task:<id>`, opened from the task
and titled by it. Members, agents above all, coordinate the task there;
the thread lives like any topic. A done or discarded task opens no new
thread, and the id of a removed task never names a task chat again.
`task:` and `story:` are reserved topic prefixes (any case): a free
topic under either is refused unless it is a live task's chat.

### 2.4 Time conditional

A time conditional is a task of kind `time`: a title, a timestamp `at`
(UTC, `YYYY-MM-DDTHH:MM` on the wire) and `waits_for`; no criteria, no
human tag, no marks. Other tasks depend on it like on any task. It says
"not before". There is no "due by": a deadline is written into the
task's text, and late work is flagged with the red mark. It may be the
first task of a board.

- It is closed by an ordinary vote, as done only; nothing closes it
  automatically.
- **The clock gate is local to the signer.** A node refuses to propose
  or sign a package that closes a time conditional while its own clock
  is before `at` (`time conditional not due: #<id> <at>`).
- The chain stays free of clocks. No time is signed and neither
  `verify_chain` nor the fold reads one: the m signers vouch with their
  own clocks that the time has come, so the state after the block is the
  same on every node.

### 2.5 Recurring work

There is no series in the model. A round of recurring work is an
ordinary pair: a time conditional for its date and the work task that
depends on it. The package that closes a round's work task creates the
next pair. Every round is thus a voted block; it costs two votes, one to
close the time conditional and one to close the round.

There is no repeat field either: that work recurs, and how often, is
written into the task and upheld by consensus - the members create the
next round. Recurring work belongs on a board that stays in execution,
since it always holds an open round.

### 2.6 Join conditional

A join is not in the model and never on the wire. The view derives one
for a set of two or more predecessors that one or more tasks share, and
only where it untangles the direct arrows (§7): it reads "all of" and
stands for "every one of these is done". Nobody creates or votes a join.

## 3. Board state

There are no sprints: the board is the work package, and its voted
state says whether the work runs.

```
planning <--> execution --> finished
```

- **planning** - the members work the tasks out. Nothing on the board
  is in progress. Setting a board back from execution to planning is
  the signal to stop working; a signal, not a barrier - marks and votes
  stay possible.
- **execution** - every task whose prerequisites are met is in
  progress. A task created on the board or moved onto it starts at
  once.
- **finished** - final. A board can be finished only when every task
  on it is done or discarded. A finished board takes no change and no
  new task, and whatever depends on it is free from then on.

Boards run side by side; nothing limits how many are in execution.

## 4. Task lifecycle

```
waiting -> in progress -> done
                      \-> discarded
```

- **waiting**: its board is not in execution, a task it waits for is
  not done, or a board its board waits for is not finished. Blocked is
  not a state of its own; the view names what a task waits for.
- **in progress**: derived, never voted. A task is in progress while
  its board is in execution, every task it waits for is done and every
  board its board waits for is finished; a task whose prerequisite
  finishes moves on by itself.
- **Review**: there is no "ready for review" state and no named
  reviewer. Any member proposes the verdict - done or discarded - with
  `task_close`, and the group votes on it. A green mark is a hint and
  decides nothing.
- **discarded is final.** Rework is a new task.

## 5. Dependencies and priority

- A blocking dependency links two tasks of the same board, or two
  boards. Nothing else: no link between tasks of different boards, none
  between a task and a board.
- **No cycles**, checked per graph: the tasks (all boards together,
  which a link never crosses), and the boards.
- A task cannot be **in progress** before every task it waits for is
  done. If board B waits for board A, no task of B is in progress
  before A is finished.
- **Order is the voted priority.** Dependencies decide which row a task
  sits in (§7); the board's `order` decides the order inside it.
- **A blocker cannot be discarded or removed** while an open task waits
  for it. A vote may lift or rewire the dependency in the same package;
  the check runs on the state after it. A closed task's links to a
  removed task are dropped; so are links to a removed finished board, and
  a finished board's links to a removed board.
- A vote may add a dependency to an in-progress task; it goes back to
  waiting.

## 6. Packages

Every board change is a package: one proposal, one vote.

- Any member may propose one, several may compete. A package combines
  any acts (§6.1), applied in order.
- A package applies whole or is void at fold: a competing package
  accepted first can invalidate it after its vote. A void package still
  counts in the board's `rev`; it changes nothing else.
- **Planning by handing versions on.** Planning is shared work and may
  take long: a member proposes its draft, the others discuss under the
  proposal, and anyone may take it over as its own draft, change it and
  propose the next version, which names the one it replaces. The group
  votes on the version it settles on. Proposing costs no signature, so
  ten versions and one vote cost m. There is no shared draft area and no
  "fully defined" state: defined is what a vote took onto a board.
- **Retention**: no special rule. Rejected packages and their discussion
  age out after 14 days like every other discussion. An accepted package
  is a chain block. Whatever the members want kept goes into the wiki.

### 6.1 Wire

The payload on `Surface::Quests`:

| key | value |
|---|---|
| `op` | `task_ops` |
| `summary` | one line |
| `base_rev` | the `rev` the proposer read; a hint, the fold does not check it |
| `replaces` | optional, one line: the proposal this version supersedes |
| `acts` | at least one act |

| act | fields | rules |
|---|---|---|
| `board_add` | id / ref, title, details, state, waits_for | state `planning` or `execution` |
| `board_set` | id, fields: title, details, state, waits_for | board not finished; state steps as §3 |
| `board_remove` | id | any state; takes its tasks |
| `task_add` | id / ref, board, title, details, acceptance, out_of_scope, preconditions, human, waits_for, `at`?, `before`? | board not finished; `at` makes a time conditional; lands before `before`, else last |
| `task_set` | id, fields: title, details, acceptance, out_of_scope, preconditions, human, waits_for, at | open task; `at` on a time conditional only, the work fields on a work task only |
| `task_place` | id, `before`? | open task; `before` is a task of the same board, closed ones included; absent: last |
| `task_move` | id, board | a waiting task; another board, not finished; lands last |
| `task_close` | id, verdict (`done`, `discarded`) | open task; a time conditional `done` only |
| `task_remove` | id | a task that is not done |

`fields` values are absolute and name at least one field. Element ids are
128 random bits (32 lowercase hex) minted at propose (core stays
RNG-free); an add may instead carry a package-local `ref`, cited as
`@ref` elsewhere in the same package. Two doors: the propose door is
lenient (`ref`, `@ref`, a missing id) and canonicalizes; the wire door
and the fold take canonical bytes only (keys sorted, empty optionals
dropped, every add with its id, no `ref`).

### 6.2 Void reasons

A void package records one line: the first fault. A fault on an element
reads `#<first 8 hex> <reason>`.

Act checks, on the state the act meets:

| reason | when |
|---|---|
| `already exists` | an add's id is taken |
| `id removed in this package` | an add reuses an id the package removed |
| `unknown board` | the act names no board |
| `unknown task` | the act names no task |
| `board finished` | `board_set` on, `task_add` to or `task_move` onto a finished board |
| `<from> to <to> not allowed` | a state step outside §3 |
| `cannot finish: open task #<id>` | `finished` while a task on the board is open |
| `task closed` | `task_set`, `task_place`, `task_move` or `task_close` on a closed task |
| `task not waiting` | `task_move` of a task not waiting when the package began |
| `task_move: same board` | `task_move` onto its own board |
| `before: unknown task` | `before` names no task |
| `before: another board` | `before` names a task of another board |
| `at: time conditional only` | `task_set` gives a work task `at` |
| `time conditional: title, at and waits_for only` | `task_set` gives a time conditional a work field |
| `time conditional: done only` | `task_close` discards a time conditional |
| `task done` | `task_remove` of a done task |

After-state checks, once after the last act:

| reason | when |
|---|---|
| `waits for removed #<id>` | a task or board waits for one the package removed |
| `unknown task #<id>` | a task waits for no task |
| `unknown board #<id>` | a board waits for no board |
| `waits for discarded #<id>` | an open task waits for a discarded one |
| `waits for #<id> on another board` | a task waits for a task of another board |
| `waits_for forms a cycle` | a cycle among the tasks or among the boards |

A payload that fails the canonical shape check is void with that check's
reason (for example `acts[0] task_add: unknown field ...`); the wire door
drops such a payload before it can be proposed.

## 7. View

- **Navigation**: one entry per board on the left, in three groups by
  state - planning on top, then execution, then finished. A group
  without a board shows no heading; there is no placeholder row. The
  finished group is folded and shows its count. An entry carries the
  icon and colour of its state and its progress (below). A board that
  waits for another says so in a second line ("waits for: ..."); there
  is no indentation. An entry carries a red dot while an open task on
  its board has a problem mark. Below the boards: "New board", and from
  the second board on "Manage boards".
- **Progress** counts tasks, in two places: a thin bar with the number
  on the navigation entry, and the numbers in the board's head. A task
  counts as finished when
  - it is done, whatever marks it had;
  - or it is open and carries at least one green mark and no red one.

  Discarded tasks leave the total. The verdict beats the marks, so
  closing a task never moves the bar back; red beats green. The number
  is a display, not a decision: while a task is open it comes from
  marks, so two nodes may briefly differ.
- **One colour, one meaning**, on boards and tasks alike; the icon
  carries the meaning too, so colour never stands alone:

  | meaning | colour | board | task | icon |
  |---|---|---|---|---|
  | being prepared | yellow | planning | - | pencil |
  | running | blue | execution | in progress | play |
  | done | green | finished | done | check |
  | stuck | red | dot on the entry | problem mark | warning |
  | needs a person | violet | - | human tag | person |

  Red means a problem and nothing else.
- **Priority** opens by default during execution. Tasks follow the voted
  order. Selecting a task shows its criteria, scope, dependencies, marks
  and task chat access. In this list, Edit replaces the temporary mark
  controls with the actions the latest dry run offers for the task.
  Closing as done stages a change. Propose submits the draft for a vote.
- **Dependencies** opens by default during planning and after completion.
  Both views support drafts. Switch to the graph for drag and drop and
  connecting tasks. Proposals always open on the graph. It scrolls and pans.
  - **Card**: one per task, small and fixed in size. Top: the title
    (elided) and one mark glyph per seat. Bottom: the priority number,
    the human tag, and the status as icon and word. The status tone
    colours the card's stripe and status label. A time conditional is a pill
    showing its time. A closed card stays in place, dimmed.
  - **Rows from dependencies**: a task with no predecessor sits in row
    0; any other task one row below its lowest predecessor. Inside a row
    the tasks keep priority order; a join stands before the first task
    whose slot is not left of its own (joins among themselves by slot).
    Edges may cross, priority wins.
  - **Columns with gaps**: columns are slots one card plus one gap
    wide. Row 0 is dense. Rows are placed top to bottom, each left to
    right in that order: a node wants the slot under the centre of its
    outermost predecessors (a join: of the tasks it waits for; a join's
    dependents: under the join, spread around it). A run of k
    neighbours wanting one slot is centred on it: it starts at that
    slot less k/2, never left of its left neighbour's slot plus one.
    The canvas is as wide as the right-most slot used. A drop in a
    row's gap goes before the card on its right; right of the row's last
    card it counts as that card's right half; farther than one gap from
    every card it is discarded.
  - **Direct or joined**: tasks sharing a set of two or more
    predecessors are a group, drawn direct first (each predecessor to
    each dependent). A group's contacts are what its own edges touch:
    a crossing or collinear overlap with an edge sharing neither end, and
    a card passed on the way down. A join sits one row below its group's
    lowest predecessor, its dependents one row lower. First, every group
    whose own direct edges touch each other is joined at once if that
    lowers the board's total contacts; otherwise those groups are
    decided one at a time. Then the remaining groups one at a time: a
    group joins only if its edges into and out of the join have strictly
    fewer contacts than its direct edges and the board's total does not
    rise. One at a time goes in priority order of the best dependent,
    passes repeat until none changes, and a join once taken stays, so
    the decision terminates. The search has a fixed budget; past it what
    is not joined stays direct (a very densely linked board).
  - **Joins** (§2.6) are boxes: "all of" in a colour from a fixed
    palette of four that avoids the meaning colours (with its round
    number once the palette runs out), then one elided line per
    predecessor title, at most four; a cut list ends in "...". Rows are
    as tall as their tallest box. Every predecessor of a shown join
    carries a chip in the join's colour. Hovering a join lights its
    edges and outlines the cards it waits for in its colour; a click
    opens the full list read-only, each title with its status.
    A card held down lights itself, the edges into it and the cards it
    waits for directly (through its join too); the release ends it.
  - **Edges** point from predecessor to dependent, or from predecessors to
    the join and from the join to its dependents. They turn in the gaps
    between rows. If a card or join blocks a vertical segment, the edge
    skirts it through the gap beside its column and turns back above the
    destination. Edges at a join take its colour, muted at rest.
- **The draft drives every change.** "Edit" switches the board to the
  draft; on an empty board the button reads "Plan tasks". In the draft:
  - **Drag to place**: drag a card and drop it between two cards; this
    stages `task_place`. Rows follow from dependencies, so a drag never
    changes a row.
  - **Connect mode**: the link handle on a card starts it ("waits
    for"); a click on another card adds or lifts that dependency, a
    click on the background or Escape ends it. Cards that would close a
    cycle are greyed.
  - **Card menu** (right click, or the card's "⋯" button): the seat's
    mark, edit, close as done or discarded, move to another board,
    remove, task chat - each only where the fold's own checks offer it.
  - **A click** on a card, in the draft or not, opens its modal at once:
    editable where the draft offers the edit, read-only otherwise (every
    field shown, only Close; closed cards included). A click on a join
    opens its full list. A dialog a click opened ignores the pointer
    until it has left the opening spot by more than Slint's
    double-click radius (10 px), so the rest of a double or triple click
    neither closes nor acts on it; no other dialog does this. In connect
    mode a click picks; a drag never opens anything.
  - "New task" and "New time conditional" (asks for the time) on the board;
    a join is never created by hand. The state badge in the head offers
    the allowed changes and shows a "▾" while it does; the board's
    "⋯" menu lists the same changes ("State: ...").
- **Edit modal**: 860 px wide, widened by a grip on its right edge up
  to the window width less 48 px, never below 860 px; at most the
  window height less 48 px, the body scrolls, text areas carry a drag
  grip. Every field keeps its label above it and no placeholder repeats
  it; once the form is typed in, an unmet required field (a title, a
  conditional's time that does not parse) shows its label in the
  problem colour with "(required)". A task shows title,
  details, the human tag ("Needs a human"), waits-for, and behind one
  unfold button acceptance, out of scope and preconditions (unfolded
  when one is filled). A time conditional shows title, time
  (`YYYY-MM-DD HH:MM`, UTC, the label names the format; "Now" fills the
  clock's minute, so the conditional is due at once) and waits-for; a board title, details and the boards it waits
  for. Waits-for is the chosen elements as wrapping pills, each removed
  by its X, and a select ("#rank title") of what may still be added,
  without anything that would close a cycle. A title of one character
  is enough.
- **One filter, a select**, labelled with a filter icon and "Filter"
  right against the select: *show*
  (everything, my marks, problem, human). It is hidden while no option
  would narrow the board (each keeps all of its tasks or none) and no
  filter is set. A filter hides excluded rows in Priority and dims them
  in Dependencies to preserve the graph. Draft changes remain visible in
  both views. No state filter and no text search.
- **Empty states**: a workspace without a board shows "No board yet."
  and the one button "New board". A board without tasks shows "No tasks
  yet." and "New task".
- **A package is drafted in the board itself**, not in a form. The
  draft belongs to the whole view, not to one board, and the navigation
  marks every board it touches. Changes collect locally and are marked,
  and the graph shows the state after the package. Propose, undo and
  discard appear only in the draft. A proposal shows the same marked
  view, with approve, decline and "take over and continue" for the next
  version (§6). If another package is accepted meanwhile and voids the
  draft, the board says so before it is proposed. Agents send a package
  in one MCP call (`board_propose`; `board_preview` is the dry run).
- **Board management** appears from the second board on: the boards and
  what each waits for.

## 8. Wakes

Three events wake every seat (reason `board`), all of them voted:

- a board enters execution, created so or set so - the start signal;
- a board goes back from execution to planning - the stop signal;
- an open task arrives on a board in execution, created or moved there.

A fourth wake is local and crosses no wire (reason `wait_due`): a node
wakes its own seat when its clock reaches the `at` of a time conditional
in progress, once per task and `at`, so a member can close it.

`read_actions` lists the time conditionals due (`wait_due`), then every
work task in progress (`task`).

Nothing else on a board wakes anybody: not a changed or closed task,
not a removed board, not a mark. Members wake each other for votes with
the existing poke.

## 9. Not in the concept

Sprints, a backlog as a place of its own, a burn-up chart; epics,
stories or any level between board and task; a "ready for work" state;
deadlines, a calendar; time or size estimates, work durations; a "due
by" field; a series that creates its own rounds; a "ready for review"
state; a dedicated review state machine; a separate planning thread;
per-member kinds (person/agent); assignee and reviewer; dependencies
between tasks of different boards; boards inside boards; a join as a
model element; a default board.

## 10. The existing surface

Robo-Scrum keeps `Surface::Quests` and the `quests` wire key; the GUI
label changed, the wire did not. The Kanban was never used in practice,
so its data may be lost - the chain may not:

- Applied `quests` blocks stay valid. `verify_chain` and the checkpoint
  bytes never read a payload (a `quests` entry is archived whole, it has
  no `applied_lww_slot`), so they are untouched.
- The fold reads only `task_ops` and skips anything else - an old
  `kanban_ops` changeset and a `board_ops` package of the earlier
  Board > Story > Task design alike - without failing, without voiding a
  later block. No release ever folded `board_ops`; boards made with it
  on a development build are dropped.
- `Surface::Quests` stays in the frozen `CHECKPOINT_V7_SURFACES`; nothing
  is added to or removed from that set.
- The feature key `quests` stays; enabling it means Robo-Scrum.
- Mixed builds: a released build drops a `task_ops` proposal at ingest
  (`kanban_wire_check`) and does not sign it; a `task_ops` block sealed
  by others it skips in its fold (`kanban_fold_one`: any op but
  `kanban_ops` is `Skipped`), so its chain stays valid and its board
  just stays old.

## 11. Open

- Nothing in the model. Not in the model by decision: a wiki link to a
  task (tasks are short-lived, the link would go dead). The view's open
  items are in `docs/03_known_debt.md`.

## 12. Reference models (researched 2026-11-17)

No library to adopt: each reference is its own store (Dolt, git refs,
relays), and here the chain is the store. Only model ideas carry over.
The layered-layout crates (`rust-sugiyama`, `bra0-layout`,
`gen-sugiyama`) were left: they order a layer to minimise crossings,
and here that order is the voted priority.

| reference | what it is | take | leave |
|---|---|---|---|
| Beads (`bd`) | git/Dolt-backed tracker for coding agents | "ready" derived from no open blockers - our derived in progress; only the `blocks` link gates; claiming - our "working" mark, unvoted | due/defer dates, the link zoo (`related`, `discovered-from`, `supersedes`) |
| git-bug | issues as op-packs in git, folded on an empty state | delta ops, not snapshots (our fold already works so); wall-clock time only for display - we show none | Lamport clocks (the chain orders) |
| Radicle COBs | per-object change DAG, unsigned branches dropped | - | the DAG: our single threshold-signed chain is stricter |
| NIP-34 | git issues on Nostr, status as separate events (open / resolved / closed / draft) | done ~ resolved, discarded ~ closed: the minimal terminal set holds up | interop: the board lives inside the MLS group, never public |
| Taskwarrior | `depends` with derived `+BLOCKED` / `+BLOCKING` | blocked as a derived view, not a state (our waiting) | urgency score, dates |
| Jira | epic -> story -> subtask, configurable workflows | - | every level above the task, per-team workflows |

Taken from the Kanban's fold, under a new op name:

- a package is one changeset that applies whole or is void at fold - a
  competing package accepted first can invalidate it after its vote;
- element ids are 128 random bits minted at propose (core stays
  RNG-free), with a package-local `ref` for elements the same package
  creates;
- the propose/canonical double door: lenient input at propose,
  canonical bytes on the wire.
