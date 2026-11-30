# Delivery hardening after the 2026-11-29 field analysis

**Status: OPEN WORK. (d), (f), (h), (i) are built in v0.1.6
(`docs_archive/transport/delivery_guarantee.md` §17-§20,
`docs_archive/transport/relay_pool.md` §5.3); open: (e), (g) and the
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
