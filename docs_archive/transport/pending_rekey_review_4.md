# Fourth review of the durable pending re-key (C.1)

**Status (archived 2026-11-29): REVIEW CONSUMED: its HOLD ended the shelf lane; its proposal became `docs_archive/transport/rekey_binding_plan.md`.**

**Status before archiving: REVIEW of 2026-11-28 against branch tip 4b7ea32b (not merged); verdict: HOLD.**

Design under review: `docs_archive/transport/pending_rekey_plan.md`. Read-only review:
no build, no test run. "Verified" = checked in the code at the cited
file:line (paths relative to the worktree root). "Inferred" = reasoned from
the code plus MLS/OpenMLS semantics, not executed.

## 1. Verdict

**HOLD.** Two schedules fork the group or leave a seat deaf where master
does not. One (W2) is a small local fix. The other (W1) is structural: the
lane turns "no relay this seat can read holds X" into a durable "X never
reached anyone", and on a relay set whose reachability differs per node that
negative decision cannot be made safely. A liveness regression (W3) and an
under-documented downgrade path (W4) come on top.

Load-bearing fact behind W1, W2 and W4 (inferred, consistent with
`crates/molt-net/src/mls.rs:998-1045`): a member cannot process its own
commit from the wire - the UpdatePath secrets are not encrypted to the
committer, and the pending commit is gone after the kill. Once W has rolled
back and later loses the kept merged state, receiving X never puts W on X;
`contest()` returns Err/Superseded and W stays where it is.

Notation: W = the coordinator, X = its re-key made at epoch N, K_S / Y = a
foreign commit at N, P = the other peers, S = a second coordinator.

## 2. State table

The marker is cleared only by a relay OK (outbox
`crates/molt-net/src/group_runtime.rs` publish paths, re-key delivery task
`crates/molt-engine/src/nostr_ritual.rs:561ff`). The shelving write is one
atomic writer step (`SetRekeyState`, `crates/molt-storage/src/lib.rs:4752`);
every transport write is a read-modify-write on the single writer thread, and
`SaveTransport` preserves the file's `commit_pending`, `rekey_shelf`,
`dead_commits` and `rekey_welcomes` (`crates/molt-storage/src/lib.rs:4568-4623`).

| # | W at the kill | group meanwhile | relays at reopen | lane | master | class |
|---|---|---|---|---|---|---|
| 1 | before `AppendWithMls` is durable | any | any | X not in the log, state at N | same | SAME |
| 2 | marker set, state N+1 on own X | nobody saw X, no competitor | X absent, quiet | unopposed after the replay + 10 s: re-adopts, re-publishes X, Welcome re-sent | re-offers X, Welcome never re-sent | BETTER |
| 3 | same | nobody saw X; S made K_S at N; X digest higher | K_S present | merges K_S, contest lost, Dropped, X dead | re-offers X, peers ignore it, W rewinds onto K_S | SAME |
| 4 | same | same; X digest lower | K_S present on every relay W reads | waits, X never arrives, Lost, Dropped; the second restore stands | re-offers X, peers rewind K_S, the second restore is undone | BETTER |
| 5 | same | X stored on relay A only (OK lost), P merged X; S cannot read A, made K_S at N; X lower | A unreachable or slow for W, B holds K_S | Lost after the window, X dead: P on X, S and W on K_S - **split** | re-offers X on A and B; S sees X and rewinds; all on X | **WORSE (W1)** |
| 6 | same | all peers merged X | X present (own day tag subscribed) | the replay re-adopts | already on X | SAME |
| 7 | same | all merged X, then Z at N+1 | Z present, X expired or missing | Z is sealed under X's epoch exporter: evidence, adopt, then merge Z | merges Z | SAME |
| 8 | same | peers two or more epochs past, no N+1 frame reachable | - | undecided until the expiry, then Dropped; deaf | deaf too (no N+1 -> N+2 commit reachable) | SAME |
| 9 | same | a live unreadable frame (a laggard seat at an old epoch, or a group at N+1 whose K_S sits under a past day's tag) | X absent | contested at epoch N: neither self-adoption nor Lost until the 3-day expiry; own outbox muted; the re-keyed seat's requests held silently | publishes at once | **WORSE, liveness (W3)** |
| 10 | same | any | a connected relay never sends EOSE | undecided indefinitely, outbox muted | publishes | WORSE, liveness (documented open) |
| 11 | same | any | partial or paged replay | `replaying` holds until every page and every connected relay is read through (`crates/molt-net/src/relay_runtime.rs:444`, `:1056`) | - | SAME |
| 12 | shelf armed, undecided, live ratchet at N persisted | any | any | re-armed at epoch N (`crates/molt-engine/src/net/mod.rs:1097`) | - | SAME |
| 13 | adopted in memory, no resolved write yet; disk = rolled N + shelf | - | - | re-arms; X was most likely published, so the replay re-adopts | - | SAME |
| 14 | adopted, `persist_mls_if_due` wrote N+1, kill before the resolved write | - | - | not re-armed (the contest against its own X is `Some(false)`); `adopted = own_rekey == X`, so not marked dead | - | SAME |
| 15 | adopted, then merged Z to N+2, kill before the resolved write | - | - | `own_rekey` is `None`: X marked dead while the state descends from X, owed Welcome dropped; harmless, the group holds X | no Welcome either | SAME |
| 16 | Dropped (Lost with X winning, rows 4/5); kill after `SetRekeyState(shelf=None)` and before `mark_commit_dead` | - | - | dead list and welcomes lack X; the open respawns the owed Welcome, whose task re-publishes X, and the outbox re-offers X; P rewinds onto X, W on K_S cannot process its own X - **W deaf** | W on X with everyone | **WORSE (W2)** |
| 17 | Dropped, dead list written | - | - | never re-offered | - | BETTER |
| 18 | two re-keys before any OK | - | - | only the second is shelved; the first is re-offered unmarked | same | SAME (documented open) |
| 19 | a further restore by W during an undecided shelf | - | - | interrupted path (`crates/molt-engine/src/chain/membership.rs` near 1346) | commits | SAME / BETTER |
| 20 | pool-change rebuild while a verdict is in flight | - | - | the shelf is filtered on `own_rekey`; a verdict for another digest is ignored | - | SAME |
| 21 | downgrade to v0.1.4 while shelved | - | - | v0.1.4 opens at N, publishes X from the log, cannot merge it: **W deaf** | n/a | WORSE (W4) |
| 22 | downgrade and re-upgrade after a Lost-drop with X winning | - | - | dead list dropped, X re-offered, peers rewind, W stuck on K_S: deaf | - | WORSE (W4b) |
| 23 | files from v0.1.0-v0.1.4 | - | - | no `commit_pending`: untouched (`crates/molt-engine/src/session.rs` near 1444) | - | SAME |

## 3. WORSE findings

### W1 - the absence-based drop splits the group (structural)

Schedule: X is stored on relay A, but W is killed before the OK arrives. P
reads A and merges X. S cannot read A (a different dial gate, or A was down
for S) and makes K_S at N on relay B; the digest of K_S is higher than X's.
At W's reopen A is unreachable or slow to connect; a relay that never
started a session does not count as replaying.

Lane: once the replay is read through and the window passes,
`lost = expired || (heard_out && mls.epoch() != shelf.post.epoch)`
(`crates/molt-net/src/group_runtime.rs:822`) gives `Settle::Lost`,
`own_rekey_digest` is K_S, so the verdict is Dropped and X goes on the dead
list. P stays on X; S and W stay on K_S. Nobody who holds X re-offers it.
Verified in code. Evidence does not rescue it when P is quiet inside W's
subscribed tags (current window + X's day tag) - inferred.

Master: W re-offers X on every relay it can dial; S sees X on B, loses the
contest and rewinds; the group converges on X (bob's second restore undone,
no split).

Smallest fix: none that is local. Refusing to drop on absence when
`shelf_contest == Some(true)` (adopt and re-publish instead) is master's
behavior and gives up the lane's main win (row 4). Requiring every
configured relay to answer before an absence verdict becomes an indefinite
mute when one relay is down.

Pinning test: none.

### W2 - the dead mark is a separate write after the shelf clear

`crates/molt-engine/src/chain/membership.rs:1526-1539`
(`cmd_net_shelf_dropped`): three separate synced writer steps in the order
`set_rekey_state_blocking(snap, None, true)` (:1535), `mark_commit_dead`
(:1538), `drop_owed_welcomes`. A kill after the first leaves no shelf, no
dead entry and an owed Welcome for X. The open calls
`respawn_owed_welcomes` (`crates/molt-engine/src/session.rs:1459`), whose
`spawn_rekey_delivery` re-publishes X before the Welcome
(`crates/molt-engine/src/nostr_ritual.rs:561`) without consulting
`dead_commits`; the outbox re-offers X as well (no dead entry). Verified.

Effect when the drop was a Lost with X winning (rows 4/5): P rewinds onto X,
W stays on K_S and cannot process its own commit - W deaf. Master: W on X
with everyone.

Fix (small, local): write the dead mark and drop the owed Welcomes before
clearing the shelf, or carry the dead digest in the same `SetRekeyState`
step (the open's re-arm already re-marks a shelf the state moved past,
`crates/molt-engine/src/net/mod.rs:1115-1120`); and make
`respawn_owed_welcomes` / `spawn_rekey_delivery` skip any digest on
`dead_commits`.

Pinning test: none. `a_dead_commit_stays_marked_through_later_shelf_writes`
covers the order after the fact, not a kill between the writes.

### W3 - a contested shelf at N mutes the seat for up to three days

Any live `Opaque`/`FutureEpoch` frame sets `contested`
(`crates/molt-net/src/group_runtime.rs:2865`). While the state stays at N,
only the expiry ends it (`:822-823`): no self-adoption, no Lost. Meanwhile
the outbox holds at X, and the re-keyed seat's recover requests are acked
silently (`crates/molt-engine/src/net/recovery.rs:121`, `:639`, via
`rekey_owed_to`, `crates/molt-engine/src/net/mod.rs:1168`). Sources of such
a frame: a lagging seat at an old epoch, or a group at N+1 whose competing
commit was stamped on a day outside the subscribed tags. Master publishes at
once.

Fix (small): bound the contested wait (a few resend rounds), then settle as
an arrival at N.

Pinning test: none.

### W4 - downgrade

The plan's release note names the dropped fields but not that a downgrade
WHILE SHELVED leaves W deaf: v0.1.4 opens on the rolled state at N and its
outbox publishes X from the log, which W itself can never merge (row 21).
After a downgrade and re-upgrade the dead list is gone; for a commit dropped
as Lost while it would have won, the re-offer makes peers rewind onto X and
strands W on the foreign commit - a fork risk (row 22).

Fix: name both in the release notes; there is no code fix short of keeping
the shelf out of reach of older builds.

Pinning test: none.

## 4. Same-as-master gaps left open

- Sender-generation reuse after a kill inside the at-most-10-s ratchet
  persist lag: the lane adds a second window of the same order (adoption ->
  the `NetShelfResolved` write).
- W's own N+1 frames published before X's OK count as evidence; the sender
  is W itself. Outcome equals master's re-offer.
- Sibling epochs (X and Y on one parent) have different exporters (the epoch
  secret depends on the commit through the transcript), so a frame of Y's
  branch cannot pass as evidence for X - inferred.
- A malicious member can produce evidence only if it already holds X's
  epoch; at most it speeds up an adoption the normal digest contest then
  corrects - inferred.
- Operator view while undecided: `own change undecided - own messages wait`;
  `behind the group's key` misses a quiet seat (documented).
- An owed Welcome can be re-sent to a device restored again since (row 15,
  or an evidence adoption later rewound onto K_S). Whether the device
  ignores a Welcome on its stale anchor is not verified.
- A kill after a relay accepted a Welcome and before `NetWelcomeDelivered`
  was written re-sends it at the next open: a duplicate Welcome.

## 5. Exits from Hold

All verified in `crates/molt-net/src/group_runtime.rs`:

1. replay arrival of X (`:523`, `ingest_one` digest check);
2. evidence (`:2846`);
3. unopposed window (`shelf_loop`);
4. Lost after a foreign merge past N (`shelf_loop`, `:822`);
5. Lost on the expiry (`shelf_loop`, `:822`);
6. merged past N+1, or a foreign commit that wins (`:2907`).

Each wakes the outbox (`ack_wake`, `:2926`, or in `shelf_loop`); a missed
wake is also covered by the stall clock. Exits that can be missed
indefinitely: a relay that never sends EOSE (row 10) and a contested shelf at
N until the 3-day expiry (W3).

## 6. Test coverage

Covered:

- `a_coordinator_killed_inside_its_shelf_rearms_it_at_the_next_open`
- `a_rekey_lost_before_any_relay_yields_to_the_second_restore`
- `a_shelf_one_epoch_past_on_a_foreign_commit_rearms_only_when_it_would_win`
- `a_shelf_the_state_already_adopted_is_never_dropped`
- `a_frame_at_the_commits_epoch_adopts_the_shelf`
- `a_verdict_for_another_commit_is_ignored`
- `an_old_stamp_waits_for_the_replay_before_it_expires`
- `a_restore_during_an_undecided_shelf_does_not_commit`

Not covered: W1 (relays disagreeing), W2 (a kill between the drop's writes;
the delivery task bypassing the dead list), W3 (contested at N), W4
(downgrade while shelved), the keystone with disjoint link and group relays.

## 7. Fragility

After four rounds each fix opens a new corner, and the root is the same
every time: the lane rolls state back and then has to decide, from the
absence of evidence, that its own commit reached nobody. On a federated
relay set with per-node reachability that decision is not decidable, so each
added rule (wait for the replay, wait for the contest, evidence, re-arm one
past, the dead list) narrows the window without closing it. The remaining
risk is not acceptable for a release.

Simpler mechanism with most of the benefit: keep the durable owed-Welcome
re-send (gap 1) and the `mls_behind` signal, and decide B1 at the receivers
with the plan's own §6 rule - a re-key commit carries the `Restored` block it
executes, and the later block wins before eviction and digest. No rollback,
no dead list, no negative decision. Cost: one wire field and the digest
fallback for older senders.

## 8. Confidence and limits

Estimate. W2 is mechanically certain from the code. W1's split rests on the
own-commit fact and on P staying quiet inside W's subscribed tags (both
inferred).

Not determined by reading:

- whether the delivery guarantee's resend rounds would bring K_S or the X
  branch's frames to W soon enough to rescue rows 5 and 9;
- how a device handles a stale-anchor Welcome;
- the merged `joined_at`/`before_join` and governance-serve changes, beyond
  establishing that `resend_skips` touches only served checkpoint parts
  (`crates/molt-net/src/group_runtime.rs:2104`).
