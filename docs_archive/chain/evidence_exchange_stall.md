# The evidence exchange stalls where it is needed

**Status: EXECUTED (2026-12-10). E1-E3 are built; the rules live in
`docs_archive/chain/chain_rescue_plan.md` §5a. Left open: see the end.**

## Field case (v0.1.9, a 2-of-3 republic, 2026-12-10)

A seat restarted while no relay answered. Its 445 subscription failed once
and was never placed again (fixed: `group_runtime.rs` `inbox_loop` retries
on the backoff). Its chain was a clean prefix: all 650 common blocks
hash-equal, the next block linked to its head. It stayed 181 blocks behind
for six hours although the evidence exchange was running, and a
`branch_import` of the same blocks passed without a refusal. Three points
of §5a held it:

| # | what happened | where |
|---|---|---|
| 1 | the seat inbox subscribes without `since` at start, the relays replayed older bundles, and within one second they spent the judge budget (295 refusals `one bundle per head` in a minute). The budget refills only when the head moves, and the head could only move through evidence | `take_evidence` |
| 2 | the peer offered once, ten minutes later; refused under point 1. The next automatic offer waits until the peer's head passed the offered range, which that refusal prevents | `evidence_due`, `auto_top` |
| 3 | a bundle that is judged `ready, extends` waits for `evidence_adopt`. A seat nobody watches stays behind with the blocks in hand | `cmd_evidence_adopt` |

## Existing work

No library applies: this is the engine's own exchange (§5a) and its bounds.
The replay itself stays: gift wraps carry a randomized stamp and recovery
frames may be old, so the start REQ keeps no `since`.

## Changes

### E1. The judge budget refills on a clock

`JudgedHead` gains `since` (presence clock). The budget of
`JUDGE_MAX_PER_HEAD` evaluations holds per sender, head and
`JUDGE_REFILL_SECS = 600`; a moved head or an elapsed window starts a new
one. `evidence_tick` judges a kept transient refusal again when the head
moved OR the window refilled (today: head only).

Bound kept: at most 3 evaluations of at most 4 MiB per sender and
window at a standing head (the window is fixed, so up to 6 across a
window's edge).

### E2. An automatic offer is repeated while the peer stands still

`auto_top` becomes `(top, at, tries)`. A peer is due again when its head
passed `top` (as today, `tries` back to 0) or when it is still in the heal
loop and `now - at >= min(600 s << tries, 3600 s)`. The other gates of
`evidence_due` stay (never plain lag, never a diverged peer, the 30 s
attempt gap, the unbuildable-offer latch).

Bound kept: one offer of at most 4 MiB x `BYTES_FACTOR` per peer in ten
minutes, falling to one an hour. A peer cannot speed it up by its claims.

### E3. A bundle that extends this chain is adopted on arrival

§5a left this open ("(i) is a catch-up, so it could be automatic later;
that waits for the field analysis of why the group catch-up stalled"). The
analysis is the case above: a transport stall, no refusal by rule.

When `take_evidence` judges `extends`, the run goes to `adopt_branch` at
once, through the same checks `cmd_evidence_adopt` runs (not evicted, not
abandoned, a head exists, re-checked against the head). The entry ends
`adopted` or `kept`; log `evidence=adopted auto=true`. `other-branch`
keeps the confirmation, and so does a run from a sender this seat holds
as diverged (release review: a replayed bundle would clear the
divergence). `evidence_adopt` stays for a held bundle.

## Tests first (`chain/evidence_tests.rs`)

1. Replayed older offers spend the budget; the fresh offer is refused
   `one bundle per head`; after `JUDGE_REFILL_SECS` on the presence clock
   the tick judges it and the seat reaches the sender's head. Red today.
2. Within the window a fourth offer is still refused (the bound holds).
3. A stuck peer that did not move is offered again after 600 s, then
   1200 s, capped at 3600 s; not before; a moved head resets the tries.
4. A peer's changing claims do not bring an offer earlier.
5. An `extends` bundle is adopted without a command; an `other-branch`
   bundle still reads `ready`; an evicted or abandoned seat adopts nothing.

Existing tests that expect `ready` for `extends` move to the new outcome.

## Also in this change

- `chain_rescue_plan.md` §5a: the rows "when offered", "receiving" and
  "confirmation" state the new rules.
- The descriptions of `evidence_offer` and `evidence_adopt` in
  `molt-mcp/src/lib.rs`.

## Left open

- One inbound entry per sender: an older replay that arrives after the
  current bundle replaces it; the repeat offer (E2) brings it back.
- `evidence_adopt` on a bundle that turned `extends` answers `stale`
  although the re-judge adopted it.

- A seat that is deaf says so only in `net_health`; a notice or a wake
  reason for it is its own item.
- The file plane's subscriptions were not checked for the same
  one-attempt pattern.
