# Delivery hardening after the 2026-11-29 field analysis

**Status: OPEN WORK. (d), (f), (h), (i) are built in v0.1.6
(`docs_archive/transport/delivery_guarantee.md` §17-§20,
`docs_archive/transport/relay_pool.md` §5.3), (j) and (l)'s runtime
behaviour in v0.1.8 (§10, §11, §22); open: (e), (g), (k), (l)'s repair
decision, (m)-(p) from the v0.1.10 acceptance run and the residuals
below.**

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

**(k) A stored replay that never reaches its final EOSE.** Field,
2026-12-04: one node logged `relay replay paged reason="replay_bound"
got=5001` with the same `until` four times in 11 hours on one relay; the
named wants (then gated on `replaying`) never went out, and a re-fetch
stood at `frontier=0`. v0.1.8 bounds that gate (§10 of
`docs_archive/transport/delivery_guarantee.md`), so the walk no longer
depends on the replay; the replay itself is not fixed. What the code
shows (`relay_runtime.rs`):
- The resume cursor moves only at a replay's final EOSE (C7). The page
  walk (`Replay.until`) lives in the relay's supervisor: it survives a
  session death and the page reconnects, but a new `Subscription` (a
  runtime rebuild, the 445 resubscribe on a window roll, a restart) and
  a stuck round start again at page 1 from the old cursor. A session that
  dies mid-page re-reads that page from its top.
- So a relay whose backlog since the cursor takes longer to walk than
  the gap between two such restarts never finishes: each restart re-reads
  a backlog that only grows, and `replaying` stays up the whole time. The
  same `until` four times fits page 1 ending at an unchanged oldest event
  under an unchanged cursor.
- Not confirmed: the relay's page order and what ended each session (the
  INFO log does not say). Needs a DEBUG log of such a relay.
- Decision needed: persist the walk (`until`, `newest`) per relay beside
  the cursor so a rebuild or restart resumes it (engine-owned or
  supervisor-owned field, `TransportState` ownership rule), or move the
  cursor per page where the relay pages oldest first. Medium.

**(l) Repair a log the pre-fix migration damaged.** Field, 2026-12-03:
a killed segment-key migration dropped frames (fixed), so every later
frame sat one position off and failed to authenticate; the next open
refused the log. While a log is unreadable the runtime now treats every
read as unknown (§22 of `docs_archive/transport/delivery_guarantee.md`).
Decision needed: truncate the active segment at the first frame that
fails (losing what peers already hold), or re-align by the envelope's own
seq. Neither exists today. To be decided.

**(m) A standing subscription that loses its only relay reads healthy.**
v0.1.10 acceptance run, one observation: the node's `net_health` stayed
`ok` after its only relay went away. The path exists
(`Subscription::deaf` -> `GroupRecv::Deaf` -> `GroupHealth.deaf`), so
either the relay's health stays `Up` until something notices the dead
socket, or the verdict is lost on the way. Reproduce first. Small.

**(n) Reconnect attempts are silent.** Same run: the first failed connect
is logged, attempts 2 to 5 are not; an operator cannot see the backoff
working. One line per attempt at the level of the first, or a count on
the line that ends the streak. Small.

**(o) The own seat reads as a member.** `sends to a member keep failing`
(`net/presence.rs`, `cmd_net_send_failed`) names the own seat when the
broadcast outbox stalls. Say the channel. Small.

**(p) File plane subscriptions.** `file_plane.rs` places its fetch
subscriptions once (`subscribe_files_at`, `subscribe_files_from`) and
returns the error. Check that every caller retries; the group inbox had
this shape until v0.1.10. Not checked.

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
- **(j) skip by default (§11).** The window is not on it yet: its seat
  menu still offers only the re-fetch (`give_up: false`, then "Stop
  waiting"), and its vote pills do not show `held`. A GUI pass.
