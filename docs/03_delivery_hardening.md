# Delivery hardening after the 2026-11-29 field analysis

**Status: PLAN, not built; open: (e), (g), the residuals of (f) and (h), and (i) for older receivers.**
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

(h) the stall ladder is built (`delivery_guarantee.md` §19). Residual: a
seat that acks steadily over more than one step still draws a round per
extra step (60 s of acks: 2 rounds).

**(i) v0.1.4/v0.1.5 receivers keep the chain-link trap** (fixed for
v0.1.6 receivers, `delivery_guarantee.md` §20). Their window can still
read a hole as accepted when an order-free envelope chained over it
passes the cap; the sender's fresh-frame bound (§18) keeps its own walks
from causing it, nothing else does. Closed by upgrading.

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
