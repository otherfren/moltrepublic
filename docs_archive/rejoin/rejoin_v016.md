# Finishing the rejoin: what is left for v0.1.6

**Status: PARTLY EXECUTED (v0.1.6, 2026-11-30). Open items moved to
`docs/02_rejoin_v017.md`; kept for the record of the residuals as v0.1.6
left them.**

Built in v0.1.6: C.7 option C (the same link heals a restore whose
device never speaks), C.2 (a restore sealed while the group is
unreachable keeps its request and re-keys later), both surviving a
coordinator restart (spec: `docs_archive/ritual/recovery_ritual.md`,
"Sealed, not yet re-keyed"); C.5's own-generation reservation and
released listed seqs (`docs_archive/transport/delivery_guarantee.md`
§15, §16); gap 17 (keystone `crates/molt-engine/tests/two_restores.rs`,
a fresh restored seat at the tail of the sealing line, a lost re-key
reported as `restore-rekey-lost` and healed on the same link); 5e (any
seat proposes the cut by rank, staggered; cuts at one head settle on the
lowest id, `persistent_chain.md` §7.6); the effect gate's lane H fixes.
Dropped after review: C.7's "still here" gate (option A) and C.5's log
end on the claim sheet; the open probe stays off. Not built: C.3, N1,
the KeyPackage binding, the returned card's hold, gaps 11 and 16, the
lag guard.

Former status: OPEN WORK, the remainder of
`docs_archive/rejoin/rejoin_completion_plan.md` (PARTLY EXECUTED) after
v0.1.5. Gap ids (§B there), designs (§C) and decisions (§F) keep their
numbers.

Built in v0.1.5 (details in the archived plan, §B and §D4): the effect gate
G1-G7; C.1 stage 1 with the winner echo (gaps 1, 9, 12) and the prompt head
report; C.10 (displaced restore re-proposed); the rank rule (5f) with
v2-only restore consent from its activation (gap 18); N3 (the old device
stops); gap 6's override; gaps 8, 13 (rule as far as defined), 19, 20,
22-30; 5b-5d; the 5c and gap 24 GUI lines. Earlier: v0.1.4's delivery fixes.

Sizes are agent-hours from the source where it gives one.

## Restores that do not finish by themselves

**C.3 (gaps 3, 15): a device the chain does not anchor.** The design draft
is `docs/01_c3_unanchored_device.md` (six owner decisions open, OD1-OD6).
Also open there: C.10's status flag for a returned restore card that then
fails. About 35 h core, +10 for "keep this device", +4 for the one-leaf
hardening. After: the owner's OD1-OD6.

**C.7 and C.2 residuals** (built in v0.1.6, spec
`docs_archive/ritual/recovery_ritual.md` "Sealed, not yet re-keyed"):

- Q10's option A (re-key only after a fresh "still here") is not built:
  it kept the old leaf in the group, unbounded. A device that dies after
  its Ready is re-keyed at the seal; the same link heals it (C).
- While a held re-key waits for a reachable group (C.2), the old leaf
  stays in the group; every seat shows `restore_unfinished`.
- The take-over ends on the device's first frame past the re-key's
  epoch. Until then a holder of the phrase and the link can take the
  seat over from a device that joined but has not spoken yet (it holds
  the phrase anyway).
- A take-over re-key carries no mark a survivor can read (the commit
  ships raw on 445, the event's other fields never leave the node), so
  survivors tell it apart by a guess: no token when the seat's working
  anchor is proven here and the seat was not heard since. Two cells
  HIDE a strand: (i) the survivor merged the first re-key ahead of its
  block (gap 23 path, no proof), or (ii) it heard the slow first device
  while a relay withheld that device's frames from the coordinator, so
  the coordinator allowed the take-over. In both a take-over mints a
  `rekey_ahead` token; the seat's next restore block consumes it, sets no
  `restore_unfinished`, and if that restore's re-key never merges, the
  survivor shows nothing. The other way round: a later restore whose
  re-key beats its block, at a survivor that never saw its card while
  the previous device never spoke there (or before a restart: "heard
  since" is memory only), shows `restore_unfinished` until the seat's
  next re-key. Exact attribution needs the mark inside the commit (MLS
  authenticated data) or a new frame: a wire decision.
- A relay can stretch the take-over window by withholding the device's
  frames from the coordinator; it cannot fake its end.
- A v0.1.6 rejoiner against a v0.1.5 coordinator: unchanged (the same
  link refused after a dead run; its repeated request dropped there).

**Gap 17: two seats restoring at once.** Keystone
`crates/molt-engine/tests/two_restores.rs` (3-of-5, two seats lost): one
and two coordinators, the rank rule, the lost seats in the middle and
first in the sealing line, and one restore displaced by the other at one
height. The 60 s wait was the sealing line: the seat restored first
headed it for the other restore, but its fresh device held neither that
card nor its signatures, so the coordinator waited out a grace (red at
105 s). Fixed: a restored seat moves to the tail of the sealing line
until its signature is on a block above its restore in a seat's copy of
the chain; copies of one block may differ in signers, so seats can
readmit it apart (liveness only), and a cut readmits it alike (rule and
limits: `docs_archive/ritual/recovery_ritual.md`, "Restores at once").

**Not built, decided 2026-11-30: lifting the hold on a returned card.**
C.10 lifts `seat still active` only where the displaced block applied
and its anchor is proven, so at 3-of-5 the other survivors hold the
card while the restored device is heard (212 s here, only because the
device then fell silent for 120 s; a device in use stays held). A
verified losing block proves m seats once consented, not which device
is alive now; with two re-keys at one epoch the only heard leaf can be
the OLD device, and signing the re-seal would evict a live device. The
sound condition (a re-key for exactly the card's anchor merged here) is
not available on a survivor that merged the re-key ahead of the block
(gap 23's token proves no anchor) without the KeyPackage binding. The
operator's override (gap 6) stays the answer. The ignored
`a_displaced_restore_reseals_under_the_production_gate_and_leaves_no_flag`
pins it with the first residual.

Residuals, on the displaced shape (case 4):

- **Stale `restore_unfinished`.** After the re-seal, a survivor that
  merged the re-key ahead of the block (a token, which proves no anchor
  by gap 23's design) and the other seat's new device (joined after that
  re-key) keep the seat flagged. Options: (a) a consumed token keyed by
  exactly the block's anchor proves it; (b) a device does not flag a
  restore sealed above its own whose seat it hears at its own epoch;
  (c) wait for the KeyPackage binding (a layout bump).
- **Two re-keys at one epoch** (case 5, both re-keys held to one epoch:
  `a_restore_whose_rekey_lost_the_digest_race_heals_on_the_same_link`).
  The digest rewinds one re-key after its device joined; that device sits
  on a dead epoch. Heals by the same link: the losing coordinator keeps
  the take-over marker, or reopens it when it heard the device at the
  losing epoch (both sides share one epoch number, so that spent the link
  before; the last spent marker per seat is kept in memory), drops the
  dead Welcome for good (it was owed again before), clears the marker's
  epoch (the seat's old leaf is a member again, so none of its frames
  may spend the link) and says `restore-rekey-lost:<seat>` (log
  `rekey=lost`; GUI: "start the same link again on the device"). The
  notice ends with the take-over or a new link's restore of the seat;
  it is one notice per node, so with two lost seats the newest is
  shown. The operator restarts the restore on the device with the same
  link: take-over (`restore-superseded:<seat>`), no new block, the seat
  levels and governs. Meanwhile the survivors show the seat
  `restore_unfinished`. Open:
  - **SECURITY residual.** After a lost restore re-key the seat's old
    device (possibly a stolen one, which N3 does not stop if its build
    is modified) is a full group member again until an operator runs the
    same link once more. The coordinator shows `restore-rekey-lost`, the
    survivors `restore_unfinished`, the stranded device nothing.
    Candidate fixes, both open: (a) a device-side rule: since the join
    no group frame opened while live ones keep arriving, for one resend
    round (it also gives the device its R3 line); (b) an eviction commit
    justified by the chain's anchor (the C.3 draft,
    `docs/01_c3_unanchored_device.md`).
  - The device says nothing (R3): `recovered:`, health ok, `mls_behind`
    false, its head one block short; it reads nothing and nothing reads
    it. Besides (a): the coordinator tells the run over its gift-wrap
    channel (a field in `RecoverProgress`: a wire change).
  - After a coordinator restart a spent marker cannot reopen (the spent
    marker is memory only): the link answers `link outdated` and that
    node shows no notice (the safe direction; a new link heals it).
  - Peers count the dead-epoch frames as unreadable (`new messages
    unreadable` stays until a restart).
  - The healed device keeps the other restored seat `restore_unfinished`
    (the first residual: it joined after that re-key).

## Reopen and catch-up

**C.5 residuals (gap 10).** Built: own generations reserved before use
and the released listed seqs (`docs_archive/transport/delivery_guarantee.md`
§15, §16); the log end on the sheet was built, measured unnecessary and
removed. Open:

- A crash loop with one undelivered send per session raises the own
  generation mark a block per restart; about 390 restarts in one epoch
  reach the receivers' forward limit.
- `ReserveOwn` rewrites and fsyncs `transport.state` under the MLS lock
  once per 256 own sends; inbound decrypts wait for it.
- A tail whose report was suppressed or lost waits for the sender's
  beacon (300 s) or resend round.
- Held frames are memory-only and fetched twice after a restart.
- The open probe stays off (§15): its order-bound exemption and the
  reachable `LISTED_TRIES` give-up are unbuilt fixes.

**Gap 11: legacy `resync_seat` re-acts old catch-up requests** (one per 5
min of history, served at most once per 30 s); `served_at` kept and
`clear_divergence` bound to `peer_on_branch` are not built
(`docs_archive/transport/delivery_guarantee.md` §11). 4 h.

**Gap 16: catch-up from far below the head.** One `Committed` envelope per
block, 30 s serve debounce; only figure: 367 blocks in about 1 s on a local
relay. Measure first (Tor, 1,000 blocks); batch only if the publish rate
dominates. 8 h.

**Gap 26 residuals.** A peer that acked the governance serve and lost it in
a hard kill waits for a claim move or its return; an absence longer than
the compaction grace leaves a level seat without its open cards.

**Gap 28 residual.** An ahead claim raised by a relayed block
(`PeerClaim::Holds`) that its peer never re-reports needs R10's answer
frame (a wire change).

**Parked: the lag guard (§C.9).** Built on `worktree-agent-a9076529ed30a58c4`,
review says fix first (a HIGH: two seats can seal different signature sets
for one proposal). Merges only on the owner's word.

## Cuts

**5e residuals** (built: `persistent_chain.md` §7.6). Without
`height-rank` an open card still holds every cut back (by design: a cut
losing a same-height tie has dropped the history the heal needs);
enabling the rank lifts it. Several cuts at one head converge on the
lowest id on v0.1.6 seats; a v0.1.5 seat keeps its first, and the head
stalls until the next block. Under Strict Order Mode the acceptor
withholds a ballot whose cut id is not the one registered here (as
before for a duplicate). A republic whose head moves more often than
every pacing round + r·60 s never gives rank r its turn. The tick waits
for every seat's head report (F = head); a seat whose reports never
arrive keeps it from proposing. The quiet-head wait reads the wall
clock (`head_moved_at`), not the lock's monotonic one.

**5c residual**: a cut stuck for a reason no seat reports (a lost
signature frame) still shows no line; `state differs` is built.

**5d residuals.** A scaled field run (hundreds of pages, Tor): a base of a
few MB arrives within one catch-up. `holders_heard` needs a seat id in the
piece framing (a wire change); dropped from v0.1.5.

**Rank rule residuals (§C.4c).** A race at the enabling block's own height
keeps today's rule; R1/R2 of the declarations (a restored seat's
declarations count only once its re-key merged; a declaration taken
before the block applied is forgotten and asked again); a seat on an
older build that slipped past the gate keeps today's rule from H.

**Owner decision: `height-rank` in new foundings.** (a) ratify the key in
the charter: needs the joiners' capabilities in the ritual, and an older
joiner refuses an unknown key; (b) keep the vote (today).

## Re-key (C.1) residuals

Stage 2 of `docs_archive/transport/rekey_binding_plan.md` (the height
binding) is dropped by owner decision; what stage 1 leaves open:

- **Gap 4: a 50 % digest race.** An own commit that never left races a
  later one and can undo a second restore; needs a kill inside the
  persist-publish seam. Only stage 2 would close it.
- **Q6: the extra `h`-tag subscription** for the newest own commit's day,
  so a commit of an earlier UTC day reaches the coordinator (R3/R8 across
  midnight). Recommended yes, read-only.
- A coordinator locked out of the group is not covered.
- The accepted-window reset of a rewound re-key is not undone (the
  survivor's window was reset for an incarnation that never happened).
- No winner echo for a contest slot armed before a restart.
- Two own re-keys before any relay OK, then a kill (R10); a coordinator
  behind its own commit with nothing of the epoch reachable (R11).
- `mls_behind` misses a quiet seat.
- A lost restore re-key is not re-issued by itself: the coordinator says
  `restore-rekey-lost:<seat>` and the same link heals it (gap 17, case
  5). A re-issue needs a fresh KeyPackage: a joined device used the first
  (openmls deletes a non-last-resort KeyPackage at the join, and
  `join_from_welcome` refuses a second group), and the coordinator cannot
  tell a joined device from one the Welcome never reached.
- The leaf HPKE key is not anchored by the `Restored` block.

**KeyPackage binding (C.10 residual).** A later restore's re-key that
merges before its block, on a survivor that never registered that card,
still settles an older owed restore. Closed only by binding the KeyPackage
into the change: a layout bump, a later version. Also declared: a crash
between the ratchet write and the engine snapshot loses the proof (errs
toward holding).

## N3 open items

- After an un-mute the peers' accept windows were reset for the new
  incarnation, so the old device's sequence space collides (with C.3).
- `anchor_seen_in_chain` (shared with N3's `anchors_on_record`) forgets
  the keys a cut superseded; fixing it needs them in the checkpoint (a
  layout change).
- Accepted residuals, recorded in §C2 of the archived plan: (a) un-stop
  liveness while any seat is silent; (b) another seat's restore sealed
  while this device is stopped is never re-keyed by it; (c) during a hold
  the survivors see the seat silent and let a fresh link through; (d) the
  chain-evidence offer is the one ungated side channel.

## Display and smaller residuals

**N1 as display.** A restored device shows its seat's standing stances,
marked "earlier device", never counted. Stopped before building: the
`Restored` block re-bases every peer's `pending_sigs`, so the old device's
signatures are gone before the new device hears anything. Needs: peers
keep a seat's verified approval signatures on an open card across the
re-base and re-serve them at their old height; the restored seat verifies
each against that height's approval bytes and shows them apart from
`pending_sigs`/`own_approvals` (a wire-semantics change). A decline has no
signature, so showing it rests on a peer's word. 3 h plus the wire work.

**Gap 13: moot cards, surfaces without a rule.** Organization LWW values,
Quests, a wallet `created` card a restored device can never check. "Every
card whose stance this device lost" needs N1's data.

**Gap 6 residuals.** No override under Strict Order Mode (its subjects
must agree on every seat). The link dialog's `last heard` reads the session
`last_seen` while the gate uses `max(frame_heard, last_seen)`, so it can
show an older sighting than the gate used.

**Gap 18 residuals.** `verify_wiki_export` does not apply the v1 cutoff; below
the rank height and on a chain without the key a v1 consent still counts
(`docs/10_known_debt.md`); a card dropped as spent still refuses nothing.

**Gap 22 residual.** Frames of peers still on a pre-join epoch but stamped
after the join count as unreadable.

**Gap 23 residuals.** A survivor that never saw the card keeps
`restore_unfinished` when the re-key beats the block; a late re-key of the
older restore can hide a newer one; a displaced `Restored` leaves the flag
set.

**Gap 24 residuals.** Ordering one device's complete holder statuses by
`gen`; an old-format (pre-series) persisted share held only by the restored
seat counts 0.

**Gap 27.** Tell the MCP client's author about one session per call.

**Owner decision, gap 29: `applied_at`.** Today the display stamp is the
earliest `Committed` envelope (every holder names one moment); a served
range carries the serve's moment. Options: keep it, or the local apply's
stamp (gives up that convergence).

## Effect gate leftovers

From `docs_archive/chain/effect_gate_plan.md`:

- The field run: a copy of a real republic on a local relay, one seat
  stopped, then started. 3 h.
- Declared residuals: a file-restored seat (no `transport.state`) keeps its
  purse address pending until it rejoins or releases (E-W2); vault answer
  ops are queued, not synced, so a crash or a full writer queue can re-send
  one share once (G2); the reached final height R (`persistent_chain.md`
  §7.5) is queued the same way (`try_queue`): a crash or a full writer
  queue can lose a rise, and status F restarts at the previous R until
  the first reports (R fires nothing, so nothing fires twice).
- A vote's reply waits for the whole writer queue (up to 1024 messages,
  snapshots included) and an fsync, off the actor; on a failing disk the
  operator's command hangs until the writer gives up (lane H).
- A seat that asked above its head (an open, a re-base) seals only once
  every other seat showed a head at or below its own, at most 20 s after
  the ask; a mark older than that no longer holds it, so a seat behind
  that hears no peer for 20 s can seal a stale set again (lane H).
- Closed in v0.1.6 (lane H): F fell back after a restore by link and a
  final retention was listed again (R, §7.5); the G1 test gap (a kept
  `peer_on_branch_floor`) is pinned by
  `a_new_incarnation_keeps_f_and_holds_only_what_lies_above`.

## Docs

**Translate `docs_archive/transport/delivery_guarantee.md`.** Still German;
gap 25 and C.1 have since changed it.

## Acceptance

Each statement is a test (MockRelay keystones with kill, partition and
consent seams), then field runs on copies of a real republic over Tor;
forks counted from the seat dumps.

| # | statement |
|---|---|
| R1 | a seat restored by link ends with the head, a working group key, the wiki and vault, and can propose, vote, seal and co-sign the next cut |
| R2 | R1 holds through every disturbance of the archived plan's §A table without a second link, bounded only by relay round trips and the operators' own acts |
| R3 | when it cannot finish, coordinator and device say why and what to do, in one line, in status and over MCP |
| O1 | a reopened seat receives every frame the republic still holds for it, without a resync |
| O2 | a reopened seat behind in window or epoch says so (`behind`, `mls_behind`); a restored device counts no frame from before its incarnation as a fault |
| S1 | a seat on a dropped branch is told, stops writing, and returns by link with R1's result |
| S2 | a device the chain no longer anchors does not stay in the group silently; the republic never re-keys to a dead device |
| F1 | a file shown as persisted is held by at least one seat besides its uploader's device, or says that it is not |

Not run in the v0.1.3 field matrix: the coordinator killed between persist
and publish; consent off on the rejoiner's side; mixed versions; 300 blocks
of downtime; a seat offline across a format vote; the kill cases on a real
history.
