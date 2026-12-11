# Delivery hardening after the 2026-11-29 field analysis

**Status: OPEN WORK. (d), (f), (h), (i) are built in v0.1.6
(`docs_archive/transport/delivery_guarantee.md` §17-§20,
`docs_archive/transport/relay_pool.md` §5.3), (j) and (l)'s runtime
behaviour in v0.1.8 (§10, §11, §22), (g) (§13), (m) and (n)
(`relay_pool.md` §5.4), (o) (§14), (p)
(`docs_archive/files/mirroring.md` §3.2) and (k) (§23) in v0.1.11;
open: (e), (l)'s repair and the residuals below.**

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

**(l) Repair a log the pre-fix migration damaged.** Field, 2026-12-03:
a killed segment-key migration dropped frames (fixed), so every later
frame sat one position off and failed to authenticate; the next open
refused the log. While a log is unreadable the runtime now treats every
read as unknown (§22 of `docs_archive/transport/delivery_guarantee.md`).
Decision needed: truncate the active segment at the first frame that
fails (losing what peers already hold), or re-align by the envelope's own
seq. Neither exists today. To be decided.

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
- **(k) persisted walk (§23).** The relay's page order and what ended
  each session in the field are still unconfirmed (needs a DEBUG log);
  the stored walk assumes newest first, like the paging. A session that
  dies mid-page re-reads that page.
- **(j) skip by default (§11).** The window is not on it yet: its seat
  menu still offers only the re-fetch (`give_up: false`, then "Stop
  waiting"), and its vote pills do not show `held`. A GUI pass.
