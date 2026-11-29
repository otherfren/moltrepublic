# Delivery hardening after the 2026-11-29 field analysis

**Status: PLAN, not built; none of (a)-(f) is in v0.1.5. Item (f) needs an
owner decision.** Spec of the shipped behaviour:
`docs_archive/transport/delivery_guarantee.md`.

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

**(a) Name the seat that pins the floor.** Status shows which seat holds
the acked floor, and `send_failed` is raised only for peers still owed the
tail, not for the whole outbox. 2-3 h.

**(b) Persist the spent restore runs. BUILT in v0.1.5.** `AttemptBook.spent`
(`chain/membership.rs`) now also holds the runs answered `link outdated`
or `rejoin needs a link`, and rides the snapshot beside `minted`
(`spent_attempts`, the last 64 attempt ids): a relay's replay of such a
run stays silent after a restart, a run with a new id is judged as before.

**(c) Sender keepalive.** Emit an own ackable envelope before 1024 log
positions pass without one, so a receiver older than v0.1.4 never meets
the cap deadlock. 4 h.

**(d) Fresh frames first.** In a pass, publish never-offered frames before
re-offers, and bound gap answers by what was offered, not by the rewound
cursor. 8-12 h.

**(e) Re-offer only what is missing.** Re-offer what the lagging peer's
last ack sheet lacks instead of the whole tail. 10 h.

**(f) The size cliff.** The node's own gate is 128 KiB
(`DEFAULT_SIZE_BUDGET`, `molt-net/src/relay_runtime.rs`); a relay that caps
at 64 KiB refuses such an event (plaintext roughly 48 to 97 KB). The
admission probe refuses a relay only when its NIP-11 document advertises a
cap below 128 KiB, and that read is best effort. One accepting relay counts
as delivered. Plan: probe each relay's real cap node-locally, flag a large
frame that landed on only part of the pool, and show it in status. Owner
decision needed before building: it touches a shared verdict (one
accepting relay = delivered). 8-16 h.
