# A lagging fallback sealer forks a height

**Status: OPEN WORK, plan of 2026-12-02 for v0.1.7. D1, D2 with Q1
option B, and D3 are BUILT (2026-12-02); their sections stay as the
record (D2's deviation: see "Built" under D2). OPEN: W1 only.**

Paths without a crate are under `crates/molt-engine/src/`. Seats are A,
B, C; line numbers are master `757a0743` plus the working tree above.

## What the field case showed (counts and shapes only)

- A 2-of-3 republic, one seat on an older build, free signing (Strict
  Order Mode off).
- B, rank 1 in the sealing line, had a lagging inbound stream. Its turn
  came, it asked, nothing arrived inside the ask round, and it sealed a
  second block at a height A (rank 0) had already sealed.
- The seats did not converge for hours: frames between B and the others
  arrived hours late or not at all (transport, not in scope).
- When B's backlog arrived, A and C judged B by it, in seq order, as if
  each frame were new: diverged or behind, served, held in `final_wait`
  at a state B had long left.
- The harness reproduces the fork deterministically
  (`a_lagging_fallback_seals_a_second_block_at_the_height`) and shows the
  rule converges once frames flow, in every arrival order tried (lower
  and higher block, two blocks above the fork, child before parent, old
  frames last and reversed, a lossy link).

## Not in scope

- The transport-level silence and lateness between B and the others.
- The branch choice going live (`docs_archive/chain/branch_choice_live.md`).
- Strict Order Mode (`docs/05_strict_order_mode.md`), the only real cure
  for the residual race of D1.

## D1 - The fallback sealer waits for a real answer, not for a clock

Decided 2026-12-02: after its turn comes and it has asked, a seat seals
only once EVERY seat ahead of it in the line has either (a) answered the
ask showing it holds no block at the target height, or (b) left the
line. No wall-clock seal. The grace before asking stays.

### Today

- `sealer_wait` (`chain/governance.rs:79`): rank 0 seals; rank k asks at
  `k * grace` and seals `FALLBACK_ASK_SECS` (30, `:77`) later, answered
  or not.
- `sealer_turn` (`:962`) asks once per height via `ask_for_height`
  (`chain/sync.rs:405`), which sends a CATCH-UP form request
  (`from_height = t + 1`, t = top sample; `send_chain_request` `:411`).
- A level peer does not answer that form: it is `beyond_head`
  (`net/ingest.rs:729`), and `answer_open_request` (`chain/sync.rs:635`)
  answers only the OPEN form (`from_height == t`, `:638`). A peer holding
  the block serves it, unless it served the asker in the last 30 s
  (`CHAIN_SERVE_DEBOUNCE_SECS`), then it sends nothing.
- So today the only "answer" is the absence of a block, measured by a
  clock. Nothing tells the asker that a peer's frame was produced after
  the peer saw the ask; `peer_head_n`/`head_reports` only order ARRIVALS,
  and an old head report still in flight arrives after the ask like a
  new one.
- `answer_open_request` exists since v0.1.5 (checked per tag); v0.1.4 and
  older only beacon (`CHAIN_BEACON_SECS` 300 + 0..59 s).

### Design

**Wire: one additive field on `ChainRequest`** (`molt-core/src/lib.rs:3381`):

```rust
/// D1: a fallback's turn ask, or the answer to one. Absent on every
/// other request; an older reader ignores it.
#[serde(default, skip_serializing_if = "Option::is_none")]
turn: Option<TurnFrame>,

pub enum TurnFrame {
    /// "My turn at `height` has come: does anyone ahead hold it?"
    Ask { height: u64 },
    /// The answer to `asker`'s ask in its frame `seq`. The frame's own
    /// `known` samples say where the answerer stands; `sealing` = it holds
    /// a proposal sealable at `height` itself.
    Answer { asker: MemberId, seq: u64, height: u64, sealing: bool },
}
```

- No signed layout changes; `ChainRequest` is an owed, order-free frame
  (not in `unowed_on_the_wire`, `molt-core/src/lib.rs:9554`), so the ask
  and the answer ride the delivery guarantee: a lost one is resent with
  its seq, no re-ask timer is needed.
- `WorkspaceEvent` has no `deny_unknown_fields`: an older build parses
  the frame as a plain request. With the field absent the bytes are the
  legacy shape.
- The correlation is the asker's own envelope seq, echoed. The answer
  reflects the answerer's state AFTER it accepted the ask, so it cannot
  be an old report in flight. Seqs are per sender, hence `asker`.
- The answer's samples decide, not the frame order: an answerer that
  sealed before answering names the block at `height` in its top sample.
  So it does not matter that both frames are order-free and may arrive
  in either order.

**Asker (B).**

- At its turn B records the ask in the OPEN form (`from_height = t`,
  `known_heads()`, `turn: Ask { height: t + 1 }`), bypassing the shift in
  `send_chain_request` (`:419`) like `request_catchup_on_open` does. The
  open form makes v0.1.5/v0.1.6 seats ahead answer within the 10 s window
  (uncorrelated), and a seat holding the block still serves it.
- `chain.fallback_asked: Option<u64>` becomes `chain.turn_wait:
  Option<TurnWait>`: target height, the own ask seqs for it, the
  `head_reports` mark at the first ask, and per seat the newest answer
  (by the answerer's seq): its top height and `sealing`.
- B seals at `target` when, for every seat `s` in `line[..rank]`
  (recomputed at every check, so a seat that leaves stops counting):
  - new build (declared build at least the D1 build, gate like
    `keeps_holes`, `net/seat_report.rs:24`): an `Answer` naming one of
    B's asks for `target`, with top < `target` and `sealing == false`;
  - older or unknown build: a head report counted after the mark
    (`peer_head_n > mark`) with `peer_heights < target` - the gap-28
    evidence `heard_below_since_ask` uses (`chain/sync.rs:336`), per seat.
    Weaker (an old report in flight counts), but no clock and no stall.
- An answer with top >= `target`: B does not seal; the claim makes B
  `chain_behind` and the catch-up fetches the block (tie-break if it is
  another one). An answer with `sealing == true`: B waits for that seat's
  block or for it to leave the line.
- Re-ask: a new target is a new wait (as today). A seat ahead whose
  incarnation changes (`forget_peer_claim`) loses its answer and gets one
  new ask. Nothing else re-asks; the guarantee carries the frames.
- `sealer_wait` keeps `Seal` for rank 0 only; for rank k it returns `Wait`
  before `k * grace`, `Ask` after. `FALLBACK_ASK_SECS` leaves the
  free-signing path; the dark lock's takeover (`chain/lock_wire.rs:2308`)
  keeps it.
- Logs: `sealer=fallback target= rank= ahead=A,C`, `sealer=answer from=
  target= top= sealing=` (debug), `sealer=clear target= rank=`.
- Status: `chain_sync.seal_waits_on: Vec<MemberId>`, the seats ahead not
  yet clear (additive, `#[serde(default, skip_serializing_if =
  "Vec::is_empty")]`); MCP `vote` keeps `state: "sealing"`.

**Answerer (A).** In the `ChainRequest` arm (`net/ingest.rs:700`), a
`turn: Ask` from a roster seat is answered with one head statement
(`send_head_statement` plus `turn: Answer`), at once, BEFORE the
`fresh_chain_request` gate: a stale ask still gets an answer, because the
answer carries the answerer's current state. Dedup is the accept window
(one answer per ask frame). Not on a seat restored elsewhere; recorded
also when the group is unreachable (it is owed and goes when it can).
`sealing` = some open card is `still_sealable` at `height`
(`chain/governance.rs:1021`), which covers a rank-0 seat inside its
pacing round and a fallback waiting itself.

### Liveness

- Turn-holder online, nothing sealable: it answers `sealing: false`, B
  seals after one ask round trip. Pinned by the reworked
  `a_turn_holder_without_a_sealable_proposal_does_not_stall_the_height`.
- Turn-holder up, its stream lagging minutes: its answer arrives behind
  its backlog, so B waits those minutes. That is the point: B cannot
  know A's state earlier.
- A seat heard only through hours-old frames (D2): it stays in the line
  (presence is fed by every decrypted frame, `peer_seen`,
  `molt-net/src/group_runtime.rs:2771`), so B waits for its answer. D2
  must not change that.
- The line is a total order and no seat waits on a seat behind it: the
  first seat in line holding a sealable card has nobody ahead that is
  `sealing`, so it seals.
- Rank 2 behind a waiting rank 1: rank 1 answers `sealing: true`, rank 2
  waits. Without the flag two fallbacks could race once rank 0 answered.

### The presence door

A seat ahead that reads as silent (no decrypted frame for
`SILENT_AFTER_SECS`, `governance.rs:1087`) has left the line, and a seat
that becomes first that way seals at once. D1 adds nothing here: from
the seat's side "no frame decrypted for 120 s" is indistinguishable from
"gone", and waiting on silent seats would stall a 2-of-3 whenever one
seat is offline. Acks and control frames count as heard too, so a seat
whose frames merely lag is usually still heard. A partition that
silences a sealer is the residual below.

### Residual race (honest)

Free signing lets every seat sign every candidate. A can answer "nothing
sealable" and a moment later receive the signature it lacked (B's own
`reserve_signatures`, `governance.rs:987`, hands it over) and seal while
B seals too. D1 narrows the window from "a clock ran out" to "a seat
ahead changed its mind after answering", plus the presence door. Closing
it needs a promise ("having answered, I yield the height"), which is
Strict Order Mode's lock: `docs/05_strict_order_mode.md`. Mixed fleets:
a pre-D1 seat keeps sealing on the clock; the release note asks every
seat to update.

### Prior art reused

`sealing_line`, `turn_holder`, `still_sealable`, `heard_below_since_ask`,
`send_head_statement`, `note_head_stated`, the build gate pattern of
`keeps_holes`/`fresh_safe_seats`, the fallback_fork harness.

### Touched

`molt-core/src/lib.rs` (`ChainRequest.turn`, `TurnFrame`,
`ChainSync.seal_waits_on`); `chain/governance.rs` (`sealer_wait`,
`sealer_turn`, new `line_ahead_clear`); `chain/sync.rs` (`ask_for_height`,
new `answer_turn_ask`, `chain_sync`); `net/ingest.rs` (ask/answer before
the fresh gate); `net/seat_report.rs` (`answers_turn(build)`); `lib.rs`
(`turn_wait`); `events.rs:1208` (reset). About 80 `ChainRequest {..}`
literals in tests gain `turn: None`: add a constructor
`WorkspaceEvent::chain_request(from, known)` first and move the
literals to it (mechanical).

Wire/byte layout: one additive optional field on an unsigned frame; no
signed layout. Co-equality: no new `Command`.

### Tasks (TDD, in order)

1. `molt-core` mod tests: `a_chain_request_without_a_turn_keeps_its_legacy_bytes`
   (serialize equals the pre-change JSON) and
   `a_chain_request_with_an_unknown_field_parses` (the older-reader
   claim). Then the field and the constructor; migrate literals.
2. `chain/governance_tests.rs`: `a_fallback_never_seals_on_the_clock_alone`
   (B asks at grace, no answer, ten ask rounds later still genesis; red
   today). Then `sealer_wait` and `turn_wait`.
3. `a_fallback_seals_once_the_seat_ahead_answers_it_holds_nothing`
   (inject A's statement with `Answer { asker: B, seq: ask seq, sealing:
   false }`, top 0: sealed).
4. `an_answer_to_another_ask_does_not_count` (wrong asker, wrong seq) and
   `a_plain_head_report_from_a_new_build_does_not_count`.
5. `a_seat_ahead_that_is_sealing_holds_the_fallback` (then A's block
   arrives and B holds it, no second block) and
   `rank_two_waits_for_a_sealing_rank_one`.
6. `an_answer_naming_a_block_at_the_target_holds_and_fetches_it`.
7. `an_older_seat_ahead_is_cleared_by_a_report_after_the_ask` (declared
   `0.1.6`; a report counted before the mark does not clear) and
   `an_unknown_build_counts_as_older`.
8. `a_silent_seat_ahead_leaves_the_wait`, `a_diverged_seat_ahead_leaves_the_wait`,
   `a_new_incarnation_ahead_gets_a_new_ask`.
9. Answerer: `a_turn_ask_is_answered_once_even_when_stale` (a newer
   beacon of B arrived first) and
   `the_answer_says_sealing_when_a_card_is_sealable_at_the_height`. Then
   `answer_turn_ask`.
10. Existing tests reworked: `one_sealer_at_a_time` (no `Seal` for rank
    1 at grace + ask round: `Ask`);
    `a_turn_holder_without_a_sealable_proposal_does_not_stall_the_height`
    and `a_fresh_restore_holding_the_only_signatures_still_seals_by_fallback`
    (the seats ahead answer, then it seals);
    `fallback_fork_tests::the_fallback_ask_is_answered` (asserts the
    answer carries `TurnFrame::Answer`).
11. `fallback_fork_tests`: the characterization flips to
    `a_lagging_fallback_waits_for_the_turn_holder` (B never seals at 1;
    after release B holds A's block, `fork_decisions == 0`). The ten
    convergence tests keep the fork as the mixed-fleet guard: `fork()`
    builds B with a `#[cfg(test)]` seam `clock_fallback` that restores
    the pre-D1 seal (an older build); all stay green.
12. Keystone (`tests/chain_convergence.rs` or a new
    `tests/fallback_wait.rs`): three seats over `MockRelay`, A's frames
    to B held for several grace periods while A seals: zero fork
    decisions, one head. Run `two_restores.rs` (its `STEP_SECS` bound
    uses `FALLBACK_ASK_SECS`; must still hold) and `branch_rescue.rs`.

### Docs in the same change

- `docs_archive/chain/persistent_chain.md` §7.2: the fallback's ask is a
  fourth use of the OPEN form, marked `turn`; the answer rule. New §7.7
  "The fallback waits for answers (v0.1.7)": the clear rule, the
  presence door, the residual; §11 map entries.
- `docs_archive/chain/chain_divergence_plan.md` S5 and
  `rejoin_divergence_build_plan.md` B6 are executed plans: leave them,
  the spec section supersedes their clock rule.

### Risks

- A seat ahead that is heard but never answers (a bug, or a seat that
  cannot record) stalls the height. Visible as `seal_waits_on`; the
  remedy is the seat itself. Accepted by the decision (no clock).
- The open form triggers the gap-26 governance serve once per peer
  return on receivers (`net/ingest.rs:755`); fallback asks are rare.

## D2 - An hours-old backlog does not count as the seat's current chain state

Decided 2026-12-02. The owner prefers rules without fixed wall-clock
limits.

### Today

- No gate reads a frame's age. The three "is this the newest" gates
  (`newest_seen`, `net/delivery.rs:588`, called by the `VoteRefused` arm
  `net/ingest.rs:692`, `note_peer_claim` `chain/sync.rs:1444`,
  `fresh_chain_request` `:1688`) compare the seq with the highest seq
  applied. A backlog delivered in seq order is the newest at every step:
  pinned by `an_hours_old_backlog_in_order_takes_live_effects`
  (`net/resync_field_tests.rs`).
- `applied_high` (landed with this plan) replaced `seen_high` there,
  because a held request released together with a later held CHAT was
  read as stale. Both are "any frame" highs; neither knows kinds.

### What a receiver can know about a sender's log end, without a clock

| source | what it tells about S | when it helps |
|---|---|---|
| held frames (`hold_envelope`, `net/delivery.rs:893`) | bodies of S's frames above a hole, kinds known | fresh-first (§18) put S's newer frames ahead of its walk |
| `seen_high` / `applied_high` | highest seq of any kind | not kind-aware: a chat proves nothing about chain state |
| gap listings (`through`, own seqs) | which seqs exist in a range, no kinds | only while holes are asked |
| keepalive (§14, `ChainRequest { u64::MAX, [] }`) | a frame every 384 positions | nothing about chain state |
| `GroupAck` sheets (`molt-net/src/group_ack.rs`) | what S accepted of OTHER senders; `at` = S's clock (since v0.1.2) | published by their own task (`ack_loop`, `group_runtime.rs:1189`), not behind the outbox walk, so fresher than S's backlog when only the walk lags |
| `envelope.ts`, `note_frame_heard` | S's clock at recording | an age, i.e. a clock rule |

### Rule

**A chain frame of S takes live effects only if no chain frame of S with
a higher seq is known to exist** (per incarnation).

- Chain frame: `Committed`, `ChainRequest` except the keepalive,
  `VoteRefused` with a head, `CheckpointProposed`. Approvals, declines and
  chat are not: stances keep their own newest-wins marks.
- Known to exist: `delivery.chain_high[S]`, raised in `hold_envelope` and
  at the accept point (`deliver_gated`, `net/ingest.rs:124`) for chain
  frames only; under Q1 option B also S's advertised seq. Reset wherever
  `seen_high` is reset (incarnation change, resync, restore,
  `events.rs:1023`).
- One predicate `current_chain_frame(from, seq)` replaces `newest_seen`
  at its three callers and gates the effects below. `applied_high` and
  `note_applied` go (their only readers were these gates).
  `a_held_chain_request_released_with_a_later_frame_is_still_served`
  stays green: the later frame is a chat.

A non-current chain frame must NOT: mark or clear a divergence, nor
raise the `chain-diverged` notice (`note_divergence`, `sync.rs:1400`;
`clear_divergence`); count as a head claim or fresh report
(`note_peer_claim` with `Head`, `peer_head_at`, `peer_head_n`,
`note_seat_head`); be served (`serve_chain_from`, `serve_open_governance`)
or answered (`answer_open_request`); count a heal round
(`note_request_round`); move `peer_on_branch` (`note_on_branch`) or cap a
report (`cap_report_by_samples`); raise the `VoteRefused` notice.

It MUST keep: the accept, dedup and ack; block ingest itself
(`receive_block_at`: verify, extend, buffer, tie-break, stash, reorg - a
block is a block) with only the sender bookkeeping skipped; the `Holds`
raise of `peer_heights` (S did hold that block); presence and the
sealing line (D1 depends on it); the D1 turn answer (an answer is
post-ask by construction).

`final_wait` needs no change: it waits for a current report of S, and a
stale one no longer satisfies or caps it.

Status: `status.seats[].head_ts`, S's own stamp (`envelope.ts`) of the
frame its reported head came from, unix seconds, display only (additive
on `SeatSync`). A human reads "head 41, 3 h old" without the engine
gating on it.

Log: `chain_frame=superseded from= seq= chain_high=` (debug).

### Q1 (decided 2026-12-02: B): the in-order backlog with nothing newer known

The receiver-local rule covers a seat whose newer chain frames arrived
first (fresh-first, held frames). It does NOT cover the field shape: a
v0.1.6 sender bounds fresh frames while a receiver is on an older or
unknown build (`fresh_bound`, `group_runtime.rs:1851`; a pre-v0.1.6
sender has no fresh-first at all), so its backlog arrives in seq order
with nothing newer in sight. Clock-free, the receiver then cannot know
the backlog is old: the wire does not carry S's chain position.

- **A. Receiver-local rule only.** No wire change. The field shape stays
  as today; `head_ts` shows the age to a human.
- **B. Advertise it.** Additive `GroupAck.chain_seq: u64` (`#[serde(default,
  skip_serializing_if = "is_zero")]`, tag stays `v1` as `at` did): the
  seq of S's newest own chain frame. Sheets travel ahead of the walk
  (`ack_loop`), so in the field shape the receiver learns that a newer
  chain frame exists while the backlog drains. Clock-free and exact.
  Needs: the engine fills it (`net/delivery.rs:1589`, and `same_sheet`
  compares it so a moved value sends a sheet); the runtime hands it to
  the engine (`EngineSink::peer_chain_seq`, a new INTERNAL command
  `net_peer_chain_seq` on the `INTERNAL` list of
  `crates/molt-mcp/src/lib.rs`). Helps once S runs v0.1.7; useless when
  ALL of S's traffic lags (then nothing clock-free can help).
- **C. Sender-clock deduction.** No wire change: S beacons at least
  every 360 s, so a chain frame stamped more than one beacon period
  before S's newest sheet stamp (`at`, same clock, no skew) has a
  successor. Works for v0.1.2+ senders today, but it is a duration rule,
  and a beacon is skipped while S cannot reach the group.

**Decided: B**, with A's rule underneath. No clock; it fixes the field
shape once the release is out (the lagging fallback must update for D1
anyway) and costs one optional field plus one INTERNAL channel. C is
not built.

### Prior art reused

`seen_high`/`note_seen` tracking and its reset sites, `left_that_branch`
(the same idea per branch, seq-ordered), `fresh_chain_request`,
`GroupAck.at` (the additive-field precedent), `seat_reports`.

### Touched

`net/delivery.rs` (`chain_high`, `current_chain_frame`, hold hook);
`net/ingest.rs` (gates in the `ChainRequest`, `VoteRefused`, `Committed`,
`CheckpointProposed` arms); `chain/sync.rs` (`receive_block_at` takes the
current flag to skip sender bookkeeping; `note_peer_claim`);
`chain/finality.rs` (`cap_report_by_samples` caller); `net/seat_report.rs`
and `molt-core` `SeatSync.head_ts`; `lib.rs` (`DeliveryState`). Under B:
`molt-net/src/group_ack.rs`, `group_runtime.rs` (`apply_group_ack` calls
the sink), `molt-net/src/supervisor.rs` (`EngineSink`), `net/mod.rs`
(`CmdSink`), `molt-core` `Command::NetPeerChainSeq`, molt-mcp `INTERNAL`.

Wire/byte layout: none for A; under B one additive field on an
unsigned control frame. No signed layout.

### Tasks (TDD, in order)

1. `net/resync_field_tests.rs`: `a_request_older_than_a_held_chain_frame_takes_no_live_effects`
   (a newer request of S held above a hole, then the older one applied:
   not served, no head claim, `request_seq` unchanged); red today.
   Then `chain_high` and `current_chain_frame`; switch the three
   callers; drop `applied_high`.
2. `a_superseded_block_marks_no_divergence_but_competes` (a `Committed`
   of another branch from S below `chain_high[S]`: no `diverged` entry,
   no notice; the block is stashed and tie-broken as before).
3. `a_superseded_request_sets_no_seat_head_and_counts_no_heal_round`.
4. `a_keepalive_is_no_chain_frame` (it must not make a real request
   stale - the trap of using `seen_high`).
5. `a_held_chain_request_released_with_a_later_frame_is_still_served`
   and `a_restore_resets_the_chain_high` stay or go green.
6. `net/seat_report_tests.rs`: `status_shows_when_a_seat_stated_its_head`.
7. Under B: `group_ack.rs` `a_sheet_carries_the_chain_seq` and
   `an_older_sheet_reads_chain_seq_zero`; engine
   `a_backlog_below_the_advertised_chain_seq_takes_no_live_effects`;
   `a_moved_chain_seq_sends_a_sheet`; the co-equality test with
   `net_peer_chain_seq` on `INTERNAL`.
8. `an_hours_old_backlog_in_order_takes_live_effects` becomes, under A,
   `an_in_order_backlog_with_nothing_newer_still_counts` (the residual,
   pinned); under B it flips with task 7.
9. Run `finality_tests`, `sync_tests`, `restore_reset_tests`,
   `keepalive_tests`, `tests/finality_liveness.rs`,
   `tests/delivery_guarantee.rs`.

### Docs in the same change

`docs_archive/chain/persistent_chain.md` §7.2 (the "newest
`ChainRequest`" bullet becomes the chain-frame rule, the effect list);
`docs_archive/transport/delivery_guarantee.md` §14 table note (the
keepalive is no chain frame) and, under B, a §21 for the sheet field
with the per-build table; `delivery_guarantee.md` §4.7 additivity list.

### Risks

- Skipping sender bookkeeping in `receive_block_at` for one frame must
  not skip the block's own effects: task 2 pins both halves.
- A newer chain frame that never arrives (shed from the hold) leaves S's
  claims frozen: honest ("unknown"), visible through `head_ts`, healed by
  the resend.

### Built (2026-12-02)

As planned, with Q1-B (`delivery_guarantee.md` §21,
`persistent_chain.md` §7.2), except one point: a superseded block still
MARKS a divergence. `heal_diag_tests::{a_peer_really_on_another_branch_is_still_marked,
a_shared_prefix_duplicate_does_not_excuse_a_later_fork_block}` pin that
an older block of another branch marks its sender when the newer frames
already applied do not show it on this branch (the F1 rule,
`left_that_branch`); the plan's "must not mark" contradicts them. The
mark stays with F1; clearing, head claims, serving and the rest follow
D2. Task 2's test is therefore
`a_superseded_block_clears_no_divergence_but_competes`. Open question for
the owner: should a block superseded only by a not-yet-applied frame
(held or advertised) skip the mark?

Second point, from the review: the advertised seq gates what a frame
states, not whether a request is served (`fresh_chain_request` reads the
held and applied frames only). The sheet outruns every frame, so a
request on a healthy link is often below it on arrival; the test is
`a_backlog_below_the_advertised_chain_seq_is_served_but_states_no_head`.

## D3 - `evidence_adopt` hands another branch to the normal tie-break

Decided 2026-12-02: adopting evidence of another branch feeds its blocks
into the same rule normally delivered blocks get. Same rule, different
transport. Theirs wins: this seat re-bases at once. Ours wins: nothing
changes and the reply says so. Never an operator override of the rule.

### Today

- Parts arrive over the seat's own gift wrap; the sender is the roster
  seat whose WORKING anchor wrapped them (`seat_of_anchor`,
  `chain/evidence.rs:180`).
- `judge_evidence` (`:547`): content hash, parse, `new_part` (`:522`:
  leading blocks this chain holds by decision are dropped, the rest must
  link at `base = first - 1` to an own block), `verify_run`, then kind
  `extends` (first = head + 1) or `other-branch` (kept in `branch.state`
  with provenance `seat:<member>`, shown in `branch_status`). Budget:
  `JUDGE_MAX_PER_HEAD` (3) evaluations per sender and head (`:33`).
- `cmd_evidence_adopt` (`:575`) refuses `other-branch` with
  `OTHER_BRANCH` (`:591`); `extends` goes through
  `receive_block_at(member, None, b)`.
- No GUI surface adopts evidence (molt-ui has only the branch export and
  import dialog); errors are `MoltError::Branch(String)`, not i18n-coded.

### Design

- The run is `new_part`'s output, re-checked against the head at adopt
  (as today; moved: re-judged, `stale`). Its first block `f` lies at or
  below the head and links onto this chain at `f - 1`.
- Blocks enter under `from = member` (the offering seat, authenticated by
  its working anchor) and `seq = None` (no log position: no
  `left_that_branch`, no seq-ordered claim; a `Holds` raise only).
- New `adopt_branch(member, run)` in `chain/sync.rs`, the wire path in
  one call:
  1. `f == head` (a tip contender on a shared `prev`):
     `receive_block_at(member, None, run[0])` runs `tie_break`'s tip rule
     (`sync.rs:1253`: `rank_decides`, the threshold check, the
     `BranchChosen` guard, the swap with `walk_own`,
     `return_displaced_card`, vault and wiki bookkeeping). If the head is
     now theirs, the rest of the run extends through `receive_block_at`.
  2. `f < head`: stash `run[1..]` with `stash_fork_candidate` (bounded,
     sheds the highest), then `receive_block_at(member, None, run[0])`:
     `tie_break` marks the divergence, stashes `run[0]`, and `try_reorg`
     (`:870`) sees the whole contiguous suffix: anchor rule R2, rank,
     the chosen guard, `relink_onto_variant`, `walk_own`, re-base with
     `return_displaced_card`/`return_displaced_restore`,
     `vault_displaced`, `forget_wiki_stamps`, the re-sign. Blocks of the
     run above the new head then extend.
  Feeding the run block by block instead would, after "ours wins",
  stash each later block as an unlinked candidate and ask the group for
  it (heal noise): hence the stash first.
- Side effects kept, because they are the rule's: the divergence mark
  and its notice when ours wins (the losing seat leaves the sealing line
  until its catch-up request clears it, which D1 relies on);
  `serve_branch_to` (debounced, harmless); `resend_standing_approvals`.
  Not reachable: `fork=unlinked` and its heal round (the run links by
  construction).
- The outcome is read from the `fork_decision` the rule records
  (`note_fork`). Reply, new `Reply::EvidenceAdopted { outcome, fork }`:
  `extended`, `rebased`, `relinked`, `kept`, `chosen`, or
  `dropped:<rule>` (the refusal code of `refusal_rule`). Compact; MCP
  renders replies by serde (`crates/molt-mcp/src/lib.rs:731`).
- The offer finishes in every outcome (`finish`), so a replay does not
  return it; `kept` leaves the kept evidence in `branch.state` (still
  shown in `branch_status`).
- Budget: adopt is an operator command, one per offer; its one
  `walk_own` is not network-driven. `JUDGE_MAX_PER_HEAD` stays on the
  network side.
- Staleness is harmless: the rule is a pure function of the blocks, so a
  bundle built before its sender re-based decides exactly as a late
  delivery of the same blocks would.
- The branch choice stays what it is for: a threshold override of the
  rule, dark (`docs_archive/chain/branch_choice_live.md`).

Wire/byte layout: none (evidence parts unchanged; no signed layout).
Co-equality: no new `Command`; `evidence_adopt` stays a tool, one new
`Reply` variant.

### Tasks (TDD, in order)

1. `chain/evidence_tests.rs`: `another_branch_is_shown_never_adopted`
   flips to `adopting_a_winning_branch_rebases` (fork so theirs ranks
   first: head is theirs, the displaced card is open again, reply
   `rebased`).
2. `adopting_a_losing_branch_changes_nothing` (head unchanged, reply
   `kept`, the offer finished, the member marked diverged).
3. `adopt_and_wire_delivery_reach_the_same_head` (one fork, both
   orders, once over `receive_block_at` frames and once by adopt: same
   head, same `fork_decisions` outcome) - the "same rule" pin.
4. `adopting_a_tip_contender_runs_the_tip_rule`,
   `adopted_evidence_never_moves_the_anchor` (R2: `dropped:` or `kept`
   with the anchor cut), `a_branch_choice_keeps_its_branch_against_adopted_evidence`
   (with the branch-choice test seam of `branch_run_tests`),
   `a_long_winning_run_extends_past_the_candidate_cap`.
5. `a_stuck_seat_adopts_what_extends_its_chain` stays green (reply
   `extended`).
6. `tests/branch_rescue.rs`: `a_split_shows_both_branches_and_adopts_nothing`
   becomes `a_split_converges_by_adopting_evidence` (each side adopts
   the other's bundle: one `rebased`, one `kept`, then one head).
7. Then `adopt_branch`, the reply variant, the MCP description, the
   module doc of `chain/evidence.rs` (lines 3-8), drop `OTHER_BRANCH`.

### Docs in the same change

- `crates/molt-mcp/src/lib.rs` `evidence_adopt` description: "another
  branch goes to the tie-break: it is adopted if it wins, nothing changes
  if this chain wins (`kept`)".
- `docs_archive/chain/chain_rescue_plan.md` §5a rows "receiving" and
  "confirmation": (ii) now adopts by the rule; status line notes it.
- `docs_archive/chain/branch_choice_live.md`: evidence of another branch no longer
  waits for the choice.
- `docs_archive/chain/persistent_chain.md` §7.3: the rule's second
  transport.

### Risks

- The divergence notice fires on an operator action the operator just
  took. Accepted: it is the same fact the wire would report.
- A run longer than the candidate buffer re-bases on its first part;
  the rest extends from the run (task 4 pins it), not from the group.

## Wish list W1: `chain_compare`

A read-only diagnostic: `(height, hash)` samples in (pasted from another
seat's `status.seats[].head_hash` or its `branch_status`), the first
height where this chain differs out, plus the held range. It does not
belong in `docs/08_diagnostics_request.md`: that plan is a consent flow
for a log package sent between seats, while this needs no other seat and
no consent. Small: `Command::ChainCompare { samples }`, a tool on the
read-only key too (hashes only, no secret), `Reply::ChainCompared {
first_differs: Option<u64>, held_from, held_to }`, reusing
`holds_block`/`serve_from_for` (`chain/sync.rs:848`). Co-equality: one
new tool. Test first: `chain_compare_names_the_fork_height` and
`chain_compare_of_an_own_prefix_names_none`.

## Order

D1 first (it stops the fork), then D2's receiver-local rule, then D3,
then Q1's option B. D1 and D2 are independent: the turn
answer bypasses the currentness gate. Each lands green on master with its doc updates; a code review
per change-set.
