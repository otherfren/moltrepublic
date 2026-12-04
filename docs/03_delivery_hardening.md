# Delivery hardening after the 2026-11-29 field analysis

**Status: OPEN WORK. (d), (f), (h), (i) are built in v0.1.6
(`docs_archive/transport/delivery_guarantee.md` §17-§20,
`docs_archive/transport/relay_pool.md` §5.3); open: (e), (g), (j), (k) and the
residuals below.**

## Observation (counts and shapes only)

- One seat's acked floor stayed at one value for about 18 hours while its
  outbound cursor grew by about 2,400 log positions.
- 80 re-offer rounds of the owed tail in that time.
- Eight large proposals never appeared on a peer.

Most probable cause: a peer on a build older than v0.1.4 (the accepted
window's cap deadlock, gap 25 of
`docs_archive/rejoin/rejoin_completion_plan.md`), with the size cliff as
a second cause.

## Open items

**(e) Re-offer only what is missing.** Re-offer what the lagging peer's
last ack sheet lacks instead of the whole tail (`group_runtime.rs`,
`publish_pass`). 10 h.

**(g) A want that lands while a gap turn is out.** It joins the lowest
seqs behind the turn's remainder, is not reserved, and can meet a spent
answer window; then the whole entry is dropped and the asker's 10 s
re-ask brings it. Reserve it on requeue if that delay shows in the
field. Small.

**(j) `resync_seat` skips by default, and a stuck hold names its way
out.** Field, 2026-12-04: two resyncs of healthy seats on one node of a
2-of-3 republic held back ALL traffic of both (votes, blocks, catch-up
answers) at `frontier=0` for hours and across a restart; the node read as
"votes are not counted". `give_up` ended it, and nobody found it.
- Default `give_up: true`: one call resets the window and takes the next
  frame as the baseline. Nothing is held; what lies below is lost, loudly
  (`inbound_gap_lost`). Today `give_up` without a running resync is an
  error, so this is a new meaning of the first call, not a flipped flag.
- The history re-fetch becomes the opt-in (`give_up: false`), for the
  `dup_streak` / `window_high_over_cap` cases only.
- A hold names the remedy where an agent looks: `status.inbound_held[]`
  gains `remedy`, `inbound_held_stuck` logs `remedy=`, the vote reply and
  `read_proposal` flag a seat whose frames are held instead of showing
  `open`, and the tool description leads with the skip.
- Open: `resync_seat` is on the wake skill's `DENY_TOOLS`
  (`crates/molt-mcp/src/wake_skill.md`); keep it there or let a woken
  agent skip.
- Separate defect to pin first: the re-fetch made no progress at all
  (frontier stayed 0; `net/resync_field_tests.rs` expects steps of 1024).
  The sender's debug log: ONE listing ask per session, answered
  (`gap_listed after=0 through=1024 own=78`), then no named want acted on
  for 2 h 45 min, while the sender produced about one frame per second.
  Suspects: the `!replaying` gate on named asks in `inbound_gap_tick`
  never opening on a busy stream, or the sender's answer budget dropping
  wants without a log line. Reproduce with a sender that keeps publishing.
Small, plus the stall analysis.

**(k) An unreadable own log reads as empty.** Field, 2026-12-03: a close
that ran the first segment-key migration (F6) was killed mid-rewrite; the
next run appended under the new key into the not yet rewritten active
segment, and the next compaction's migration dropped those frames
(fixed: the rewrite keeps frames already under the key). Every later frame
then sat one position off: about 6,600 read failures in 2 h 23 min, the
next open refused the log. What the runtime did meanwhile, because
`StorageHandle::read_log_range` answers an error with an empty read:
- the outbox and the stall rounds saw nothing owed (`sent=0` at close,
  no loud stall);
- named gap wants were answered `gone` for frames that exist, and range
  listings said "no own seqs" - both final for the asker;
- every peer's ack sheet read as `ack_ahead`, zeroing its acked floor.
Options: (1) the read reply carries the error, and each caller treats it
as "unknown" (no `gone`, no `ack_ahead`, the cursor stays); (2) the
storage writer raises its failure flag on a log read error, so the node
goes loud and stops answering. Recommendation: (1), plus (2)'s flag for
the status line. A log damaged by the pre-fix migration needs a repair
decision of its own (truncate the active segment at the first frame that
fails, losing what peers already hold, or re-align by the envelope's own
seq); none exists today. Small for (1), the repair to be decided.

## Residuals of the built items

- **(d) fresh frames first (§18).** A seat on v0.1.5 or older, or one not
  heard since the open, whose floor stands more than 640 positions below
  the log end holds fresh frames behind the walk for everyone. A sender
  that recorded more than 384 positions in such a receiver's last 5 s
  before a hard kill can still lift its `high` past a hole until the
  receiver's first sheet after the reopen.
- **(f) size cliff (§17).** Learned caps live in the process and are
  relearned after a restart (persist them engine-owned in
  `TransportState` if a field run shows the gap); the window shows a
  relay's cap and missed frames, not which proposal missed it
  (`status.oversize_proposals` has it). Nothing re-offers a size-refused
  frame on another path. Small.
- **(h) stall ladder (§19).** A seat that acks steadily over more than
  one step still draws a round per extra step (60 s of acks: 2 rounds).
- **(i) receiver trap (§20).** v0.1.4/v0.1.5 receivers keep it; only
  (d)'s bound protects them; closed by upgrading. A window an older build
  stored over the cap is warned once (`window_high_over_cap`) and needs
  `resync_seat`. Own frames that move no frontier (`Lock*`,
  `BranchChoice*`, `CheckpointServedPart`) wait behind an open hole:
  Strict Order Mode runs slower meanwhile.
