# Delivery hardening after the 2026-11-29 field analysis

**Status: PLAN, not built; open: (e), (g), (h) and the residuals of (f).**
Spec of the shipped behaviour: `docs_archive/transport/delivery_guarantee.md`.

## Observation (counts and shapes only)

- One seat's acked floor stayed at one value for about 18 hours while its
  outbound cursor grew by about 2,400 log positions.
- 80 re-offer rounds of the owed tail in that time.
- Later small frames did arrive at the peer.
- Eight large proposals never appeared on a peer.
- The proposer reached the per-proposer open-card cap
  (`OPEN_CARDS_PER_PROPOSER_MAX = 64`, `chain/governance.rs`).

Most probable cause: a peer on a build older than v0.1.4, whose receiving
side still has the accepted window's cap deadlock (gap 25 of
`docs_archive/rejoin/rejoin_completion_plan.md`): a sender's own ackable
envelopes more than `ACCEPT_WINDOW_BITS = 1024` positions apart are held.
The large proposals point at the size cliff of (f) as a second cause.

## Items

(d) fresh frames first is built (`delivery_guarantee.md` §18).

**(h) The stall ladder resets on every floor move.** `observe_floor`
returns the ladder to its first step (10 s) whenever the floor rises, so a
returning seat that acks part of each round draws a round every ~10 s and
spends the 12 rounds of the hour (`RESEND_ROUNDS_PER_HOUR`, shared with the
file series) in about two minutes, each re-offering the whole remaining
tail. The budget bounds re-publish volume (tail x 13 per hour per relay);
raising it would raise that bound. Reset the ladder only when the floor
passes the round's end, or land (e) so a round re-offers only what is
missing. Small.

**(g) A want that lands while a gap turn is out.** It joins the lowest
seqs behind the turn's remainder, is not reserved, and can meet a spent
answer window; then the whole entry is dropped and the asker's 10 s
re-ask brings it. Reserve it on requeue if that delay shows in the field.
Small.

**(e) Re-offer only what is missing.** Re-offer what the lagging peer's
last ack sheet lacks instead of the whole tail. 10 h.

**(f) The size cliff - residuals.** Built in v0.1.6 (`relay_pool.md`
§5.3: learned caps, partial frames, the `relay_cap` proposal warning; one
accepting relay stays delivered). Open: the learned caps live in the
process and are relearned after a restart (persist them engine-owned in
`TransportState` if a field run shows the gap); the window shows a relay's
cap and missed frames, not which proposal missed it (the GUI's propose
paths do not show reply warnings; `status.oversize_proposals` has it).
Small.
