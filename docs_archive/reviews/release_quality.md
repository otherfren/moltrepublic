# Release quality work

**Status** EXECUTED on 2027-01-02.

Use existing storage, replay, board, Slint, and embedding APIs. No new transport,
parser or cryptographic mechanism is needed. Use synthetic fixtures only.

1. For unknown proposals retain each member's latest decline per payload.
   Limit pending variants per member and card at admission and restore. Preserve
   id-only legacy declines and match the actual payload before replaying a voice.
   Exercise live, snapshot and log replay with both arrival orders.
2. Keep the bounded queue of missing chat targets across restarts. Preserve
   attribution, original times, expiry policy and device boundaries. Test
   reactions, deletions and file removals. Do not retain disposable receipts.
3. Save queued drafts to their originating workspace before switching via MCP.
   Cover shutdown, repeated switches and isolation between workspaces.
4. Re-announce current board marks after recovery using the existing mark
   path. Each seat speaks only for itself. Avoid duplicate wakeups.
5. Measure a 300-task graph and limit offscreen rendering while preserving
   layout, edges, selection and scrolling.
6. Render inline emoji on the software backend with existing assets where
   available. Keep message text intact for copy, selection and accessibility.
7. Bring keyboard focus into view in scrolled board forms and modals.
8. Exercise semantic Wiki search from the GUI with a real local test model.
   Keep the test pin out of production builds.

## Verification and limits

The focused tests cover the engine, local delivery windows and the headless
Slint UI. Claude Opus 5.6 reviewed the changes with the project instructions.
The test-only Wiki model uses synthetic words and real local inference.
A normal application build excludes the fixture feature.

The 300-task test scrolls from the first to the last task and checks that
the first control was released. The graph still keeps all node positions
and a lightweight wrapper per item. One headless live-preview run of the
initial display test took 17.2 seconds before culling and 8.8 seconds
afterwards, including startup. Peak process memory was about 1.83 GiB in
both runs. These are individual debug runs, not a release benchmark.

The software renderer uses monochrome contours for inline emoji. The
original color tables and character advances remain intact. The chat
operation queue still has finite capacity. See `docs/03_known_debt.md`
for the eviction case.
