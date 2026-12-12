# Delivery hardening after the 2026-11-29 field analysis

**Status: EXECUTED (v0.1.6 to v0.1.11). Every item is built; the specs are
`docs_archive/transport/delivery_guarantee.md` (§10, §11, §13, §14,
§17-§25), `docs_archive/transport/relay_pool.md` (§5.3, §5.4) and
`docs_archive/files/mirroring.md` §3.2. The residuals live in
`docs/10_known_debt.md` ("Delivery hardening residuals").**

## Observation (counts and shapes only)

- One seat's acked floor stayed at one value for about 18 hours while its
  outbound cursor grew by about 2,400 log positions.
- 80 re-offer rounds of the owed tail in that time.
- Eight large proposals never appeared on a peer.

Most probable cause: a peer on a build older than v0.1.4 (the accepted
window's cap deadlock, gap 25 of
`docs_archive/rejoin/rejoin_completion_plan.md`), with the size cliff as
a second cause.
