# The board as a task graph

**Status: EXECUTED 2026-12-06 (S0-S7). The shipping spec is
`robo_scrum_concept.md`; this plan is history.** It replaced the tabular
board view and collapsed the model to one level (tasks only); the join
conditional is derived by the view, priority is voted in the package.
Open remainder: `docs/10_known_debt.md`, "Board graph remainder".

Superseded these parts of
`docs_archive/robo_scrum/robo_scrum_concept.md`: §2 (hierarchy, the
general board, "one open board always exists"), §2.4 (wait story), §5
("no ranking or priority"), §7 (table, filter, placeholder row).
Unchanged: m-of-n packages, the draft and its versions, marks as
unvoted indicators, board phases, the clock-free chain, wakes.

## 1. What exists

- Model `Board > Story > Task` in `molt-core/src/board_fold.rs`: op
  `board_ops`, twelve acts; dependencies and verdicts on stories, marks
  on tasks, a wait story as a story kind, the general board seeded by
  `BoardsState::default()`, a "no open board" check after every package.
- Robo-Scrum is in no release tag (v0.1.8 predates it), so no released
  build folds `board_ops`.
- View: a windowed table (`BoardPane`, `surfaces.slint:2757`), one
  shared 480 px edit modal (`app.slint:10542`), `AppArea` with fixed
  line heights. No `.slint` file uses `Path`, a model-driven x/y, or a
  2D canvas. Drag and drop exists only as the hand-built gesture of the
  wiki navigator (`surfaces.slint:1241`); `DragArea`/`DropArea` were
  avoided there because Slint 1.17 puts them behind
  `private_unstable_api`.
- About 270 tests touch boards (core 79, engine ~60, MCP ~11, UI 88).

## 2. Library verdict

- **Graph layout.** `rust-sugiyama` 0.3.0, `bra0-layout` and
  `gen-sugiyama` implement layered layout. Left: all of them choose the
  order inside a layer to minimise crossings, and here that order is
  the voted priority. What remains of the algorithm is longest-path
  layering, a few lines over a graph the fold already proves acyclic.
  Their APIs were not read beyond the crate descriptions; re-open this
  verdict if S3 grows a crossing-reduction pass.
- **Drag and drop.** Slint's `DragArea`/`DropArea`: left, for the reason
  recorded at `surfaces.slint:1232`. The wiki navigator's gesture is
  the pattern.

## 3. Model

One level: a board holds tasks.

| element | fields |
|---|---|
| board | title, details, phase, waits_for (boards), **order** (its task ids) |
| task | board, title, details, acceptance, out_of_scope, preconditions, human, waits_for (tasks of the same board), verdict, kind |
| kind | work, or **time conditional** `{at}` (the former wait story) |

- **Priority** is the task's position in its board's `order`: strict,
  no ties, no gaps. A new task lands at the end unless the act names a
  place. The card shows the position over all tasks of the board,
  closed ones included: a number changes only when a task is placed,
  moved away or removed, or another task is added with `before`.
- **Status** as today, per task: waiting, in progress (derived), done,
  discarded. A verdict is voted (`task_close`).
- **Time conditional**: title, `at` and `waits_for`; no marks, no
  criteria. Closed by a vote once the signer's clock has reached `at`
  (the existing clock gate, unchanged). It may be the first element of
  a board.
- **Join conditional** is not in the model. It is what the view draws
  for a task with two or more open or closed predecessors (§5).
- **No board exists by default.** The general board and the "no open
  board" check go. A republic may have zero boards.
- Dependencies: task to task on one board, board to board. No cycles,
  checked per graph as today. A blocker cannot be discarded or removed.
- Marks stay keyed by task id and seat; `task_open` reads the task's
  verdict. The capability tag stays `molt-task-marks-v1` (unreleased).
- The task chat is the topic `task:<id>`; `story:` stays reserved.

### 3.1 Wire

A new op name, **`task_ops`**, with the same package keys (`summary`,
`base_rev`, `replaces`, `acts`) and the same two doors. The fold skips
`board_ops` like it skips `kanban_ops`; boards made on a development
build are lost, the chain stays valid.

| act | fields |
|---|---|
| `board_add` | id/ref, title, details, state, waits_for |
| `board_set` | id, fields |
| `board_remove` | id |
| `task_add` | id/ref, board, title, details, acceptance, out_of_scope, preconditions, human, waits_for, `at`?, `before`? |
| `task_set` | id, fields (title, details, acceptance, out_of_scope, preconditions, human, waits_for, at) |
| `task_place` | id, `before`? (absent: last); open tasks only, a closed task may be the `before` |
| `task_move` | id, board (waiting tasks only, another board; lands last) |
| `task_close` | id, verdict |
| `task_remove` | id |

New void reasons: `before: unknown task`, `before: another board`,
`task_move: same board`. The wait-story reasons become `time
conditional: done only` and `time conditional: title, at and waits_for
only`; every other `wait story: ...` reason, `no open board` and the
`story done`-style reasons (renamed to task) are gone.

## 4. Card

```
+--------------------------------+
| Title                    marks |
|                                |
| 3                       status |
+--------------------------------+
```

- Top left the title, top right one mark glyph per seat, bottom left
  the priority number, bottom right the status (icon and word). The
  human tag sits beside the status.
- A conditional card has its own shape and a colour from a fixed
  palette that avoids the five meaning colours. A time conditional
  shows its time; a join shows nothing but its colour and "all of".
- Every predecessor of a join carries a chip in the join's colour.
- Closed cards stay in place, dimmed.
- Cards are compact (user, 2026-12-06): a small fixed size, the title
  elided, and the status carried by the card's colour (an edge stripe
  or tint in the meaning colours of the spec) with the icon beside it,
  so colour never stands alone.

## 5. Layout

A pure function in `molt-ui/src/board/layout.rs`: tasks and order in,
cards with row and column, joins, and edges out.

1. A task with no predecessor is in row 0.
2. A task with one predecessor is one row below it.
3. Tasks with the same set of two or more predecessors share one join.
   The join is one row below its lowest predecessor; its tasks are one
   row below the join.
4. A row is ordered left to right by priority; joins come first in
   their row.
5. Edges: predecessor to dependent, or predecessors to join and join to
   dependents. Edges into a join take its colour.

Rule 4 can make edges cross; the priority order wins.

Arrows are drawn as orthogonal segments (down, across, down) built from
rectangles plus a `Path` head; see the S0 outcome for why `Path` is
safe in both renderers.

## 6. Interaction

- Every change stages into the draft and is proposed as one package, as
  today.
- **Reprioritise**: drag a card and drop it between two cards; stages
  `task_place`. Rows follow from dependencies, so a drag never changes
  a row.
- **Connect**: a handle on the card starts connect mode ("waits for");
  a click on another card adds or lifts the dependency, Escape ends it.
  Cards that would close a cycle are greyed, computed in Rust.
- **Edit modal**: the same waits-for list as a checklist.
- **New**: "New task" and "New conditional" (asks for a time). A join
  is never created by hand.
- **Boards**: only "New board" creates one. No placeholder row. A
  workspace without a board shows one sentence and that button.
- **Filter**: labelled with a filter icon; hidden while no option would
  narrow the board. A set filter dims the cards it excludes.
- **Optional fields**: acceptance, out of scope and preconditions sit
  behind one unfold button in the task modal; unfolded from the start
  when one of them is filled.
- **Modals**: 720 px wide, at most the window height less 48 px, body
  scrolls. `AppArea` gets a drag grip on its lower edge (the splitter
  pattern at `app.slint:6198`).

## 7. Stages

Test-first in every stage; the live-preview chain is the check, no
window build.

| stage | content |
|---|---|
| S0 | Spikes in live preview: `for` with x/y from the model in a 2D `Flickable`; rectangle arrows in both renderers; the drag gesture on a free canvas; `AppArea` grip. Outcome recorded here. |
| S1 | Core fold: `task_ops`, one-level state, `order`, empty default, the check table; the oracle and the fold tests rewritten. |
| S2 | Core view, review rendering, marks, wakes; engine clock gate, task chat, wake, draft storage; MCP tools and schemas; both wake skills. |
| S3 | `layout.rs` and its tests (rows, joins, order, edges, colours, cycle-safe connect targets). |
| S4 | Slint canvas: cards, conditionals, arrows, chips; nav without placeholder; filter rule; empty states. |
| S5 | Drag to reprioritise, connect mode, both through the draft. |
| S6 | Modals: width, scrolling body, `AppArea` grip, "New conditional". |
| S7 | i18n, `gui_walk.py`, the spec rewritten in `docs_archive/robo_scrum/`, this file archived, review, known debt. |

S1 and S2 replace about 3,900 lines of model code and their tests; S4
to S6 replace about 1,300 Slint lines and 1,800 lines of UI Rust. The
draft's staging, storage and take-over (`draft.rs:171-600`) stay.

## 8. Risks

- **Window module size.** The canvas adds repeated elements with many
  bindings; the generated module is already at the memory limit. Keep
  one card component and one segment component; measure at the next
  release build.
- **Large boards.** No culling in the first cut; a board of several
  hundred cards needs it. Decide after S4 with a 300-card test.
- **Mixed builds.** A node on a build before this plan skips `task_ops`
  and shows a stale board. Acceptable only because that build was never
  released.

## 9. Decisions (user, 2026-12-06)

1. A task keeps acceptance, out of scope and preconditions, optional
   and folded away in the modal.
2. A time conditional is always closed by a vote; the chain reads no
   clock.
3. Board phases stay; a card is in progress only on a board in
   execution.
4. A closed card stays in the graph, greyed.
5. The priority number is fixed: it changes only when a task is
   placed, moved away or removed, or another task is added with
   `before`.
6. `board_ops` boards are dropped without migration; the board was
   never in use.
7. A task waiting for a task and a time conditional gets a join below
   both.

## S0 outcome (2026-12-06)

- **`Path` is drawn by the software renderer.** The plan's assumption
  was wrong: `i-slint-renderer-software` 1.17 draws `Path` behind its
  `path` feature (`lib.rs:2993-3015`, `path.rs`, zeno), and its `std`
  feature, which our graph enables, turns `path` on (its `Cargo.toml`
  `[features]`). Pinned by a software-renderer snapshot
  (`tests/gui/graph.rs`). Edges stay rectangles (crisp, cheap); only
  the head is a `Path`.
- **Components** (`crates/molt-ui-window/ui/graph.slint`, no board
  semantics): `EdgeSegment`, `ArrowHead`, `GraphEdge` (down, across,
  down, head at `(x1, y1)`), `GraphCanvas` (content size from Rust,
  wheel scrolls, background drag pans, `scroll-to`,
  `background-clicked`), `DragCard` (`clicked`, `right-pressed`,
  `drag-moved`, `dropped` with viewport points) and the `GraphDrag`
  global whose ghost the canvas draws above every card.
- **The canvas `Flickable` is `interactive: false`.** An interactive
  one takes any press that moves more than 8 px within 500 ms
  (`i-slint-core` `items/flickable.rs:366-368,709-716`): a quick card
  drag scrolled the canvas instead. Pinned by the drag test.
- `z` must be a literal in 1.17, so a dragged card cannot raise itself;
  hence the canvas-drawn ghost.
- The element search of `i-slint-backend-testing` skips clipped
  elements; tests place what they look up inside the view.
- S6 pieces built: `AppArea` takes `resizable` (set `base-height`, not
  `height`; `grip-min`, `grip-max`), and `ConfirmModal` caps its card at
  the window height less 48 px and scrolls its body. A reference copy
  of the old dialog pins that a dialog that fits is unchanged.
- Component tests compile a small `.slint` source over the interpreter
  (`tests/gui/lab.rs`, live-preview only), so nothing test-only enters
  the window module.
