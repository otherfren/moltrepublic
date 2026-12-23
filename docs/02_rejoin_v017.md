# Finishing the rejoin: what is left after v0.1.6

**Status: OPEN WORK, the remainder of `docs_archive/rejoin/rejoin_v016.md`
(PARTLY EXECUTED, v0.1.6) and before it
`docs_archive/rejoin/rejoin_completion_plan.md`. Gap ids (§B there),
designs (§C) and decisions (§F) keep their numbers; read the archived
section before starting an item.**

Sizes are agent-hours from the source where it gives one. C.3 (gaps 3,
15) is `docs/01_c3_unanchored_device.md`, with C.10's status flag for a
returned restore card that then fails.

## Sealed, not yet re-keyed (C.7, C.2): residuals

Spec: `docs_archive/ritual/recovery_ritual.md`, "Sealed, not yet
re-keyed"; code `crates/molt-engine/src/net/sealed_restore.rs`.

- Q10's option A (re-key only after a fresh "still here") is not built:
  it kept the old leaf in the group, unbounded. A device that dies after
  its Ready is re-keyed at the seal; the same link heals it (C).
- While a held re-key waits for a reachable group (C.2), the old leaf
  stays in the group; every seat shows `restore_unfinished`.
- The take-over ends on the device's first frame past the re-key's
  epoch. Until then a holder of the phrase and the link can take the
  seat over from a device that joined but has not spoken yet.
- A take-over re-key carries no mark a survivor can read; survivors
  guess it (no token when the seat's working anchor is proven here and
  the seat was not heard since). Two cells HIDE a strand: (i) the
  survivor merged the first re-key ahead of its block (gap 23 path),
  (ii) it heard the slow first device while a relay withheld that
  device's frames from the coordinator. Then a take-over mints a
  `rekey_ahead` token the seat's next restore consumes, and if that
  restore's re-key never merges the survivor shows nothing. The other
  way round, a later restore whose re-key beats its block can show
  `restore_unfinished` until the seat's next re-key. Exact attribution
  needs the mark inside the commit (MLS authenticated data) or a new
  frame: a wire decision.
- A relay can stretch the take-over window by withholding the device's
  frames from the coordinator; it cannot fake its end.
- A v0.1.6 rejoiner against a v0.1.5 coordinator: the same link is
  refused after a dead run.

## Gap 17: two restores at once, residuals

Keystone `crates/molt-engine/tests/two_restores.rs`.

**Not built, decided 2026-11-30: lifting the hold on a returned card.**
C.10 lifts `seat still active` only where the displaced block applied
and its anchor is proven, so at 3-of-5 the other survivors hold the card
while the restored device is heard. A verified losing block proves m
seats once consented, not which device is alive now; with two re-keys at
one epoch the only heard leaf can be the OLD device. The sound condition
(a re-key for exactly the card's anchor merged here) needs the KeyPackage
binding. The operator's override (gap 6) stays the answer. Pinned,
ignored: `a_displaced_restore_reseals_under_the_production_gate_and_leaves_no_flag`.

- **Stale `restore_unfinished`** after the re-seal, on a survivor that
  merged the re-key ahead of the block. Options: (a) a consumed token
  keyed by exactly the block's anchor; (b) the KeyPackage binding.
  Fixed for a device welcomed past the other seat's re-key: the Welcome
  names the seats already re-keyed (`recovery_ritual.md` §4, ❻; case 6,
  `a_device_welcomed_past_another_seats_rekey_keeps_no_flag`). Open there:
  - An older coordinator names none, so the flag still appears.
  - A device flagged earlier stays flagged until that seat is re-keyed.
  - Not chosen: clearing the flag when the seat is heard at the own
    epoch. Without a re-key its old device shares that epoch.
- **What a flag costs its device.** It takes no capabilities of the
  flagged seat, so it neither proposes nor signs a feature that needs
  every seat's, and sets no task mark. Finality, cuts and vault answers
  do not read it.
- **Two re-keys at one epoch** (case 5,
  `a_restore_whose_rekey_lost_the_digest_race_heals_on_the_same_link`):
  reported as `restore-rekey-lost:<seat>` and healed by the same link.
  Open:
  - **SECURITY residual.** After a lost restore re-key the seat's old
    device (possibly stolen, which N3 does not stop on a modified build)
    is a full group member until an operator runs the same link again.
    Candidate: an eviction commit justified by the chain's anchor (C.3).
  - The stranded device reports `mls_behind` (R3) once an own frame goes
    unacked; one that sent nothing since waits for its next beacon
    (300 s). It does not run the link again by itself: that would keep
    the ticket on disk, and unreadable frames prove nothing about who
    sent them.
  - After a coordinator restart a spent marker cannot reopen (memory
    only): the link answers `link outdated`, no notice.
  - Peers count the dead-epoch frames as unreadable until a restart.

## Reopen and catch-up

**C.5 residuals (gap 10).** Spec `delivery_guarantee.md` §15, §16; code
`crates/molt-net/src/mls.rs` (`OwnSends`), `net/delivery.rs`.

- A crash loop with one undelivered send per session raises the own
  generation mark a block per restart; about 390 restarts in one epoch
  reach the receivers' forward limit.
- `ReserveOwn` rewrites and fsyncs `transport.state` under the MLS lock
  once per 256 own sends; inbound decrypts wait for it.
- A tail whose report was suppressed or lost waits for the sender's
  beacon (300 s) or resend round.
- Held frames are memory-only and fetched twice after a restart.
- The open probe stays off (`OPEN_PROBE = false`, `net/delivery.rs`):
  its order-bound exemption and the reachable `LISTED_TRIES` give-up are
  unbuilt fixes.

**Gap 11: legacy `resync_seat` re-acts old catch-up requests** (one per 5
min of history, served at most once per 30 s); `served_at` kept and
`clear_divergence` bound to `peer_on_branch` are not built
(`delivery_guarantee.md` §11). 4 h.

**Gap 16: catch-up from far below the head.** One `Committed` envelope per
block, 30 s serve debounce; only figure: 367 blocks in about 1 s on a
local relay. Measure first (Tor, 1,000 blocks); batch only if the
publish rate dominates. 8 h.

**Gap 26 residuals.** A peer that acked the governance serve and lost it
in a hard kill waits for a claim move or its return; an absence longer
than the compaction grace leaves a level seat without its open cards.

**Gap 28 residual.** An ahead claim raised by a relayed block
(`PeerClaim::Holds`) that its peer never re-reports needs R10's answer
frame (a wire change). The hostile form is the height-claim freeze in
`docs/10_known_debt.md`.

**Parked: the lag guard (§C.9).** Branch `worktree-agent-a9076529ed30a58c4`,
not merged; review says fix first (a HIGH: two seats can seal different
signature sets for one proposal). Merges only on the owner's word.

## Cuts

**5e residuals** (`persistent_chain.md` §7.6, `chain/checkpoint.rs`).
Without `height-rank` an open card still holds every cut back (by
design); enabling the rank lifts it. Several cuts at one head converge on
the lowest id on v0.1.6 seats; a v0.1.5 seat keeps its first, and the
head stalls until the next block. Under Strict Order Mode the acceptor
withholds a ballot whose cut id is not the one registered here. A
republic whose head moves more often than every pacing round + r·60 s
never gives rank r its turn. The tick waits for every seat's head report
(F = head); a seat whose reports never arrive keeps it from proposing.
The quiet-head wait reads the wall clock (`head_moved_at`), not the
lock's monotonic one.

**5c residual**: a cut stuck for a reason no seat reports (a lost
signature frame) still shows no line.

**5d residuals.** A scaled field run (hundreds of pages, Tor).
`holders_heard` needs a seat id in the piece framing (a wire change).

**Rank rule residuals (§C.4c).** A race at the enabling block's own
height keeps today's rule; R1/R2 of the declarations (a restored seat's
declarations count only once its re-key merged; a declaration taken
before the block applied is forgotten and asked again); a seat on an
older build that slipped past the gate keeps today's rule from H.

**Owner decision: `height-rank` in new foundings.** (a) ratify the key in
the charter: needs the joiners' capabilities in the ritual, and an older
joiner refuses an unknown key; (b) keep the vote (today).

## Re-key (C.1) residuals

Stage 2 of `docs_archive/transport/rekey_binding_plan.md` is dropped by
owner decision; what stage 1 leaves open:

- **Gap 4: a 50 % digest race.** An own commit that never left races a
  later one and can undo a second restore. Only stage 2 would close it.
- **Q6: the extra `h`-tag subscription** for the newest own commit's
  day (R3/R8 across midnight). Recommended yes, read-only.
- A coordinator locked out of the group is not covered.
- The accepted-window reset of a rewound re-key is not undone.
- No winner echo for a contest slot armed before a restart.
- Two own re-keys before any relay OK, then a kill (R10); a coordinator
  behind its own commit with nothing of the epoch reachable (R11).
- `mls_behind` misses a quiet seat, and one unreadable frame raises it on
  a seat whose peers are all away while its own frames wait.
- A lost restore re-key is not re-issued by itself (needs a fresh
  KeyPackage; the coordinator cannot tell a joined device from one the
  Welcome never reached).
- The leaf HPKE key is not anchored by the `Restored` block.

**KeyPackage binding (C.10 residual).** A later restore's re-key that
merges before its block, on a survivor that never registered that card,
still settles an older owed restore. Closed only by binding the
KeyPackage into the change: a layout bump. Also: a crash between the
ratchet write and the engine snapshot loses the proof (errs toward
holding).

## N3 open items

Code `crates/molt-engine/src/net/seat_stop.rs`.

- After an un-mute the peers' accept windows were reset for the new
  incarnation, so the old device's sequence space collides (with C.3).
- `anchor_seen_in_chain` (shared with `anchors_on_record`) forgets the
  keys a cut superseded; fixing it needs them in the checkpoint (a
  layout change).
- Accepted residuals (§C2 of the completion plan): (a) un-stop liveness
  while any seat is silent; (b) another seat's restore sealed while this
  device is stopped is never re-keyed by it; (c) during a hold the
  survivors see the seat silent and let a fresh link through; (d) the
  chain-evidence offer is the one ungated side channel.

## Display and smaller residuals

**N1 as display.** A restored device shows its seat's standing stances,
marked "earlier device", never counted. Blocked on: the `Restored` block
re-bases every peer's `pending_sigs`, so the old device's signatures are
gone before the new device hears anything. Needs peers to keep a seat's
verified approval signatures on an open card across the re-base and
re-serve them at their old height; the restored seat verifies and shows
them apart (a wire-semantics change). A decline has no signature. 3 h
plus the wire work.

**Gap 13: moot cards, surfaces without a rule.** Organization LWW values,
Quests, a wallet `created` card a restored device can never check. Needs
N1's data.

**Gap 6 residuals.** No override under Strict Order Mode. The link
dialog's `last heard` reads the session `last_seen` while the gate uses
`max(frame_heard, last_seen)`.

**Gap 18 residuals.** `verify_wiki_export` does not apply the v1 cutoff;
below the rank height and on a chain without the key a v1 consent still
counts (`docs/10_known_debt.md`); a card dropped as spent still refuses
nothing.

**Gap 22 residual.** Frames of peers still on a pre-join epoch but
stamped after the join count as unreadable.

**Gap 23 residuals.** A survivor that never saw the card keeps
`restore_unfinished` when the re-key beats the block; a late re-key of
the older restore can hide a newer one; a displaced `Restored` leaves the
flag set.

**Gap 24 residuals.** Ordering one device's complete holder statuses by
`gen`; an old-format persisted share held only by the restored seat
counts 0.

**Gap 27.** Tell the MCP client's author about one session per call.

**Owner decision, gap 29: `applied_at`.** Today the earliest `Committed`
envelope (every holder names one moment); or the local apply's stamp
(gives up that convergence).

## Effect gate leftovers

From `docs_archive/chain/effect_gate_plan.md` and lane H (v0.1.6):

- The field run: a copy of a real republic on a local relay, one seat
  stopped, then started. 3 h.
- A file-restored seat (no `transport.state`) keeps its purse address
  pending until it rejoins or releases (E-W2); vault answer ops are
  queued, not synced, so a crash or a full writer queue can re-send one
  share once (G2); the reached final height R is queued the same way: a
  crash or a full writer queue can lose a rise (R fires nothing).
- A vote's reply waits for the whole writer queue (up to 1024 messages)
  and an fsync, off the actor; on a failing disk the command hangs until
  the writer gives up.
- A seat that asked above its head seals only once every other seat
  showed a head at or below its own, at most 20 s after the ask; a seat
  behind that hears no peer for 20 s can seal a stale set again.

## Acceptance

Each statement is a test (MockRelay keystones with kill, partition and
consent seams), then field runs on copies of a real republic over Tor;
forks counted from the seat dumps.

| # | statement |
|---|---|
| R1 | a seat restored by link ends with the head, a working group key, the wiki and vault, and can propose, vote, seal and co-sign the next cut |
| R2 | R1 holds through every disturbance of the completion plan's §A table without a second link, bounded only by relay round trips and the operators' own acts |
| R3 | when it cannot finish, coordinator and device say why and what to do, in one line, in status and over MCP |
| O1 | a reopened seat receives every frame the republic still holds for it, without a resync |
| O2 | a reopened seat behind in window or epoch says so (`behind`, `mls_behind`); a restored device counts no frame from before its incarnation as a fault |
| S1 | a seat on a dropped branch is told, stops writing, and returns by link with R1's result |
| S2 | a device the chain no longer anchors does not stay in the group silently; the republic never re-keys to a dead device |
| F1 | a file shown as persisted is held by at least one seat besides its uploader's device, or says that it is not |

Not run in the v0.1.3 field matrix: the coordinator killed between
persist and publish; consent off on the rejoiner's side; mixed versions;
300 blocks of downtime; a seat offline across a format vote; the kill
cases on a real history.
