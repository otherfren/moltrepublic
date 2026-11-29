# Change requests to moltd: diagnose and heal chain divergence

**Status: CONSUMED. An operators' change request (2026-11), translated from
the German original. Triaged in `chain_divergence_plan.md` §3 and built in
v0.0.18 where accepted; E0 became the lock design and later the Strict
Order Mode plan. Do not build from this document.**

A brief for the implementing agent. It rests on a divergence in a running
republic with three seats (rule 2-of-3, Nostr over Tor, three relays at
first, one of them dead). The observations below are counts and shapes.
Nothing from the running republic reaches the repo: no names, no relay
addresses, no content (see the repo's `CLAUDE.md`).

Way of working per `CLAUDE.md`: first a red test that pins the behaviour,
then the code. clippy stays at 0. New fields in `molt-core` touch many
sites; adjust them together.

**The user's goal:** the republic becomes robust. A node that detects a
chain divergence starts countermeasures at once, without a human, and heals
it. Where possible the divergence does not arise at all. A restart by hand
must never be needed again.

Order:
1. A1, A2, B1, B2 (foundations, small changes, large effect).
2. D (automatic guard, builds on B1 to B3), plus B3.
3. E1, E2 (prevention), B4, B5.
4. A3 to A5, E3, E4.
5. E0 (root cause, a consensus rebuild): design at once, code after the
   user's approval.

---

## Observations (the occasion)

- **O1:** On one day, fork decisions at 79 different heights across about
  124 new blocks. 3 to 23 decisions per hour ("keeping this branch",
  "re-basing onto the other branch", "attestation variant holds the slot").
- **O2:** After a "keeping this branch at the fork - the peer re-bases",
  foreign blocks arrived for 20 minutes ("a block from another branch",
  each with `since_height = height - 1`). No further fork decision
  followed. The divergence lasted until nodes were restarted. After the
  restart several re-bases happened within seconds.
- **O3:** `checkpoint blob does not fit one frame - not serving it
  bytes=148935 cap=95460`. All seats have the same anchor. A restore (the
  Restored block was sealed) could not be completed by the returning seat
  afterwards. Its further restore requests were dropped with "recovery
  request reuses an anchored transport key - dropped".
- **O4:** Six times on one day `relay replayed more stored events than the
  bound - dropped bound=Some(5000) got=5001`, always the same healthy
  relay. After that the node does not read from this relay until the next
  restart. With a dead second relay, a single relay was left for reading.
- **O5:** `read_chain` returns no block hash. To compare the chains of two
  nodes the operators had to build fingerprints over `payload` and
  `signers` themselves.

---

## A. Diagnosis

### A1. Hash and predecessor in `read_chain`

- **Where:** `molt-core` (`ChainBlockView`),
  `molt-engine/src/chain/projection.rs` (`chain_block_view`,
  `cmd_read_chain`), the MCP schema in `molt-mcp`.
- **Change:** `ChainBlockView` gets `hash: String` and `prev: String`
  (hex). `hash` is `block_hash(republic_id, block)`, the very value
  `known_heads` and the fork rule use. For the pre-anchor entries from the
  checkpoint blob (height 0) both stay empty.
- **Test:** two nodes with an identical chain show equal `hash` at every
  height. A block with another attestation list for the same decision
  shows another `hash`. A block's `prev` equals the `hash` of the block
  below.

### A2. Sync state in `status`

- **Where:** `molt-core` (a new struct, e.g. `ChainSyncView`),
  `molt-engine` (the `status` reply, next to `chain_lag`), the MCP schema.
- **Fields:**
  - `head_hash`: hash of the head block.
  - `catchup_from`: the open catch-up request (height) or empty, plus
    `catchup_since` (Unix seconds, since when it is open).
  - `fork_candidates`: count of buffered blocks of other branches, with
    lowest and highest height.
  - `last_fork`: the last fork decision with peer, height, outcome
    (`kept`, `rebased`, `relinked`, `dropped`), time, own and foreign hash
    at the fork.
  - `relays`: per relay the state from `RelayHealth` (`Up`, `Down`) and
    the reason of the last `Down` (`connect_failed`, `session_ended`,
    `replay_bound`), with time.
- **Test:** after a forced fork, `last_fork` and `fork_candidates` are
  right. After the replay bound is exceeded the relay shows in `relays`
  with reason `replay_bound`.

### A3. Fork log lines with hashes

- **Where:** `molt-engine/src/chain/sync.rs` (`try_reorg`, `tie_break`,
  `relink_onto_variant`, `note_divergence`).
- **Change:** every fork decision logs `fork`, `mine` (hash, 12 chars),
  `theirs` (hash, 12 chars) and the proposal ids of both blocks at the
  fork. The "nothing connects" branch in `try_reorg` logs at INFO: lowest
  candidate height, requested height, and whether the request was
  suppressed because of `catchup_from`. Today this branch is silent, and
  that is where case O2 hung.
- **Test:** log capture in the test (as existing tests do with
  `tracing`), or check the decision as a value on `last_fork` (A2).

### A4. Catch-up traffic visible

- **Where:** `sync.rs` (`request_catchup`, `serve_chain_from`),
  `net/ingest.rs` (the `ChainRequest` branch).
- **Change:** raise from DEBUG to INFO: request sent, request received,
  request served (`from_height` after `serve_from_for`, number of blocks)
  and request not served (reason: `beyond_head`, `recently`). Throttle
  repeats of the same line, as `relay_runtime.rs` already does for
  connection errors.

### A5. Tool `chain_compare` (optional)

- **Where:** `molt-mcp`, `molt-engine`.
- **Change:** input is a list of `(height, hash)`, e.g. from another
  node's `read_chain`. Output is the highest common height and the first
  differing height with both blocks in short form. Reuse the logic of
  `serve_from_for`.

---

## B. Healing

### B1. Catch-up request with a time bound and a retry

- **Where:** `molt-engine/src/chain/sync.rs` (`request_catchup`), `lib.rs`
  (chain state), the engine's periodic tick (where `drain_held_seals` or
  comparable timed work runs).
- **Problem:** `request_catchup` suppresses every further request for the
  same height while `catchup_from` is set. `catchup_from` falls only when
  the own head reaches the height, on a re-base, or when the workspace
  opens. If the request or its answer is lost, the fork stands until the
  restart (O2).
- **Change:**
  - `catchup_from` gets a timestamp. After `CATCHUP_RETRY_SECS`
    (proposal 60, above `CHAIN_SERVE_DEBOUNCE_SECS` = 30) the request
    counts as expired and may be sent again.
  - The periodic tick checks: if `chain.diverged` is not empty or
    `fork_candidates` exist and the last request has expired, it is sent
    again with current `known_heads`. Exponential backoff up to a cap
    (proposal 10 minutes), reset on success.
- **Tests:**
  - Three nodes on loopback. Create a fork. Drop the loser's first
    `ChainRequest` (the test transport drops one frame). Expected: after
    the bound (simulated time) all nodes converge on the same head hash,
    without a restart.
  - Counter-check: with the retry switched off the test stays red.
  - No request storm: in a converged republic the tick sends no requests.

### B2. Do not switch a relay off for good after the replay bound

- **Where:** `molt-net/src/relay_runtime.rs` (`read_session`,
  `supervise`).
- **Problem:** when a relay exceeds `MAX_STORED_EVENTS_PER_REQ` (5000)
  while replaying, `read_session` returns `ControlFlow::Break`.
  `supervise` reads `Break` as "consumer gone" and ends. The relay is
  never read again (O4). A healthy relay of an active group reaches 5000
  stored events without any ill intent.
- **Change:**
  - The replay bound ends only the session (`Continue` with its own
    reason), not the supervisor. `Break` stays reserved for "consumer
    gone".
  - On reconnect, ask with this relay's cursor as `since`. The cursor has
    already advanced to the last delivered event, so the next page comes.
    Only when a session exceeds the bound without the cursor advancing is
    the relay treated as hostile and put on a long backoff.
  - Reason `replay_bound` into the state (A2).
- **Tests:**
  - A test relay with 12,000 stored events. Expected: the node reads all
    of them in pages and stays connected.
  - A test relay that re-sends the same event forever (the cursor does
    not advance). Expected: the relay is deferred, the engine runs on.

### B3. The winner of a fork delivers

- **Where:** `sync.rs` (`try_reorg`, the "ours wins at the fork" branch).
- **Problem:** the node that keeps its branch deletes the candidates and
  waits for the peer to ask. If the peer does not ask or its request is
  lost, it never learns of the better branch.
- **Change:** in the "ours wins" branch send the own branch from the fork
  height (`serve_chain_from(f)`), throttled per peer with the same lock as
  `served_at`.
- **Test:** a fork where the loser sends no `ChainRequest` (the test
  transport suppresses it). Expected: the loser re-bases anyway.

### B4. Checkpoint blob across several frames

- **Where:** `sync.rs` (`served_blob_fits`, `serve_chain_from`,
  `anchor_bootstrap`), `molt-core` (`WorkspaceEvent`), receipt in
  `net/ingest.rs`, the check in `chain/verify.rs` (`verify_served`).
- **Problem:** when the blob is larger than
  `transport_plaintext_ceiling()`, no node sends it (O3). All seats have
  the same anchor, so there is no source. Restore and catch-up below the
  anchor are then impossible for everyone.
- **Change, two ways (the user decides):**
  - **Way 1, parts:** a new event `CheckpointServedPart { blob_hash,
    index, total, bytes }`. The receiver assembles, checks against
    `checkpoint_state_hash` and treats the result like
    `CheckpointServed`. Add byte-pin tests for the new event.
  - **Way 2, cut smaller:** the wiki parts do not go into the blob but
    ride as a content address (hash) with their own fetch over the
    existing file or mirror mechanism.
- **Addition:** if the own blob is over the limit, that belongs in
  `status` as a warning (A2), not only in the log.
- **Test:** a blob three frames large. A returner fully restores its seat
  over the parts way.

### B5. A repeated restore request is dropped

- **Where:** `molt-engine/src/net/recovery.rs` (the line "recovery request
  reuses an anchored transport key - dropped").
- **Problem:** after a sealed Restored block the returner repeats its
  request because it did not finish (B4). The coordinator drops it. The
  returner has no way to the anchor any more.
- **Change:** when a request with the same, already anchored transport key
  comes from a seat whose restore is already sealed, start no new
  admission, but send `serve_chain_anchor` again (throttled). Security
  check: this must not open a way to take over another seat. The key is
  already anchored, and only chain material is delivered that every seat
  may have anyway.
- **Test:** the returner loses the first anchor delivery. Its second
  request leads to a delivery, not to a second admission.

---

## D. Automatic guard against divergence

A state machine in the engine, driven by the periodic tick. It steps in as
soon as a divergence is detected and escalates in stages until it is
healed. No step needs a human.

### D1. Detection

A divergence counts as detected when one of these holds:
- `chain.diverged` is not empty;
- `fork_candidates` have stood undecided for longer than
  `FORK_SETTLE_SECS` (proposal 20);
- a peer reports through `known_heads` (in `ChainRequest`) a height at
  which its hash differs from the own one;
- a peer is ahead per `chain_lag.peers_ahead`, and the own head does not
  advance for `STALL_SECS` (proposal 120).

The divergence is healed when from every peer a block or a `known_heads`
pattern has arrived that connects to the own chain, and `diverged` is
empty.

### D2. Escalation stages

Each stage has a bound. If it does not heal, the next follows. After
healing the guard resets to stage 0.

| Stage | Bound | Measure |
|---|---|---|
| 1 | at once | Catch-up request with current `known_heads` to everyone (B1, lifting the lock for this case). If this node won at the fork, deliver the own branch from the fork height (B3). |
| 2 | 60 s | Send `known_heads` denser: the last 64 heights one by one instead of geometric gaps, so the fork point is surely found. Repeat the request. |
| 3 | 120 s | Refresh the transport: redial all relays in state `Down` at once (reset the backoff), re-issue subscriptions with `since` = the fork time, so lost events come again. |
| 4 | 300 s | Widen the relay list: beside the valid relays, read and write all relays that were valid on any known branch or in the last N `set_relays` states (see E3). |
| 5 | 600 s | Halt local sealing (E2) until the divergence is healed. Approvals are still collected and spread, only no new blocks are formed on the own branch. |
| 6 | 900 s | Warn operator and agents: session note `chain-heal-stuck:<peer>:<height>`, a wake reason for `read_actions`, an entry in `status`. Stages 1 to 4 keep running on the tick with backoff. |

A full rebuild from a foreign chain (discarding the own blocks without the
hash rule) is **not** an automatic stage. It would bypass the safety rule.
The hash rule alone still decides which branch holds.

### D3. Visibility

- `status` shows the stage, the start of the divergence, the peers
  concerned and the measure last run (an extension of A2).
- Each stage change is logged once at WARN, the healing once at INFO with
  its duration.
- Counters per day: divergences detected, healed per stage, longest
  duration. Readable through `status`.

### D4. Tests

- For each stage a scenario that needs exactly this stage to heal
  (loopback with frames dropped on purpose, a relay switched off, relay
  lists on two branches).
- Counter-check: with the stage switched off its scenario stays red.
- No false alarm: a short, normally resolved fork (the hash rule decides
  within seconds) triggers stage 1 at most.
- No storm: under a lasting partition the traffic stays bounded by the
  backoff (check an upper bound in the test).

---

## E. Prevention: do not let divergence arise

These points change the sealing behaviour. The user wants them (the brief:
let divergence not arise where possible). They still get a short design in
`docs/` before the code, arguing why the safety rules (m-of-n, hash rule,
verification) hold unchanged.

### E0. Root cause: several signatures per seat and height

With m-of-n and 2m > n two quorums always share at least one seat (exactly
one at 2-of-3). A fork is possible only when this shared seat signed two
different blocks at the same height. Today exactly that happens in normal
operation:

- An approval signs `(republic_id, height, change)` (`approval_bytes`). It
  votes for a proposal, not for a block.
- A seat that approves several open proposals signs "head + 1" for each.
  It has thereby legitimised several blocks at the same height.
- The signature does not cover the predecessor (`prev`). The same
  signature therefore fits blocks of different branches.

So node X can seal proposal P at height h with the signatures A and B, and
node Y proposal Q at the same height with B and C. Both blocks are valid.
The intersection property of the quorums protects only when each seat
signs at most one block per height.

**Change (the core of the prevention):** separate two levels:
1. **Approval of the proposal:** as today, without a height. It says only
   "I am in favour".
2. **Signature under the block:** over `(republic_id, height, prev,
   change, round)`. Each seat signs at most one block per `(height,
   round)` and remembers that durably (it survives restarts). A block
   needs m such signatures.

Because the votes can split across several candidates (say one vote each
for three proposals), rounds are needed: if no block reaches m signatures
in round r within a bound, round r+1 begins. The candidate of a round is
uniquely determined (E1: lowest id with enough approvals), so the votes
normally gather at once.

With that, forks are excluded among honest seats, not only rarer. It is a
rebuild of the consensus with a new signature format (byte-pin tests,
versioning, a transition for existing chains). Write a design in `docs/`
before the code and have the user approve it. E1 to E4 help without E0 as
well and are intermediate steps.

### E1. A unique choice of the proposal per height

- **Problem:** each node seals the proposal that has m signatures first on
  its side. With several proposals accepted at once, nodes seal different
  things at the same height (O1).
- **Change:** before sealing at height h wait briefly (`seal_pace_secs`,
  fitted to Tor latencies, proposal 3 to 5 s). Then among all proposals
  with at least m valid signatures for h seal the one with the lowest id.
  With an equal view all nodes arrive at the same block.
- **Test:** three proposals reach the threshold almost together, frames
  arrive in different orders. Expected: a fork rate clearly below today's
  value (pin the comparison value in the test).

### E2. Do not build on while diverged

- **Problem:** both sides of a fork keep sealing new blocks. The distance
  grows, the re-base gets larger.
- **Change:** while the guard has reached stage 5, form no local blocks
  (see D2). In addition at once (from stage 1): if the own branch is the
  loser at the fork by the hash rule, form no new blocks on it, re-base
  first.

### E3. Overlapping relay changes

- **Problem:** the valid relay list is chain state. Nodes on different
  branches can hold different lists and lose each other. The correction
  would have to travel over the chain that is out of sync right then.
- **Change:** after an applied `set_relays`, keep reading and writing the
  previous list for `RELAY_OVERLAP_SECS` (proposal 24 hours). During a
  divergence the union of the lists of all known branches applies
  (stage 4).
- **Test:** two branches with different `set_relays` sequences and no
  common relay in the new lists. Expected: the nodes reach each other
  through the overlap and converge.

### E4. Cut the checkpoint in time

- **Problem:** the blob grew past the frame limit unnoticed (O3).
- **Change:** when the blob reaches 70 % of the limit the node proposes a
  new checkpoint on its own or switches to the parts way (B4). Until then
  a warning in `status`.
- **Test:** the blob grows past the threshold. Expected: the proposal or
  the switch happens before the limit is reached.

### E5. Avoid attestation variants (to examine)

With exactly m signatures present, arrival order determines the
attestation list. Equal decisions thus get different hashes. Examine and
argue in the design: either wait briefly for further signatures and then
choose uniquely (like E1), or take the attestation list out of the link
hash. Build only after the user's decision.

---

## F. Compatibility and transition

### F1. Without a format change (deployable at once)

A1 to A5, B1, B2, B3, B5, D, E1, E2, E3 change only the own node's
behaviour or the local output. Old and new nodes can run mixed. Every
updated node heals faster, also towards old nodes.

To check: B3 and D send existing events (`Committed`, `ChainRequest`) more
often. Old nodes must take that without harm. The receiver-side throttle
`CHAIN_SERVE_DEBOUNCE_SECS` stays.

### F2. With a new event (B4, way 1)

`CheckpointServedPart` is a new `WorkspaceEvent`. Check how old nodes
treat an unknown variant. Dropping the frame is acceptable, an abort or an
error state is not. If needed, a test with the old deserializer.

### F3. With a new signature format (E0)

Not backward compatible on the wire. An old node cannot verify blocks in
the new format. Therefore:
- **Versioned blocks:** the verifier knows both formats and picks by
  height. The existing history stays valid and is not rewritten.
- **Activation through the chain:** an organization proposal sets the
  activation height. It is sealed n-of-n, like a cut, so every seat has
  agreed and is thereby updated.
- **Until activation:** new nodes form and verify blocks in the old
  format.
- **Byte-pin tests** for the new format, the version number by the repo's
  rules.

### F4. Healing existing divergences

A diverged chain is not broken. Both branches are valid on their own.
Healing means: all nodes adopt the branch the hash rule picks at the fork.
- Once B1 to B3 and D run, divergences that existed before the update heal
  too. The guard detects them at start.
- What the discarded branch decided and the adopted one did not becomes an
  open vote again (R4 in `try_reorg`). The re-basing node re-signs its own
  approvals for the new heights automatically (`own_approvals` in
  `try_reorg`). Until the threshold is reached again, the changes are
  missing from the wiki.
  - **To check:** does a node that kept its branch also re-sign its
    approvals of the returned proposals (`rebase_pending_approvals`)? If
    not, its vote is missing until the operator approves again. Then add
    it: the seat's decision stays the same, only the height changes.
  - Count in `status` how many proposals went back to the vote through
    re-bases.
- Not healable automatically: a branch that fails verification ("does not
  verify - dropped"), and divergences below the anchor without a
  deliverable checkpoint (B4 is for that). Stage 6 reports both.

## Acceptance

1. The tests from B, D and E are green. Their counter-checks go red when
   the fix is removed.
2. `read_chain` shows `hash` and `prev`. `status` shows the sync state
   from A2 and the guard from D3.
3. A scenario in `tests/chain_convergence.rs`: three seats, many proposals
   accepted at once, randomly lost frames (about 10 %), one relay dead,
   one relay with more than 5000 stored events. Expected: after the load
   ends all nodes converge on the same head hash within a fixed bound,
   without a restart.
4. The same scenario with E1: the number of forks is clearly below the
   value without E1. Both values stand in the test.
5. A partition lasting beyond the bound: stage 6 reports, the network
   traffic stays bounded, and after the connection is restored the
   divergence heals without intervention.
6. The repo's gate (clippy, tests) is green.
