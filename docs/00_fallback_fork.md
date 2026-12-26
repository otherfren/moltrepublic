# Fallback fork: what is left

**Status: OPEN WORK, the remainder of
`docs_archive/chain/fallback_fork_plan.md` (D1-D3 shipped in v0.1.7).**

## W1: `chain_compare`

A read-only diagnostic: `(height, hash)` samples in (pasted from another
seat's `status.seats[].head_hash` or its `branch_status`), the first
height where this chain differs out, plus the held range. It does not
belong in `docs/08_diagnostics_request.md`: that plan is a consent flow
for a log package sent between seats, while this needs no other seat and
no consent.

- `Command::ChainCompare { samples }`, a tool on the read-only key too
  (hashes only, no secret). Co-equality: one new tool.
- `Reply::ChainCompared { first_differs: Option<u64>, held_from, held_to }`.
- Reuses `holds_block` and `serve_from_for`
  (`crates/molt-engine/src/chain/sync.rs`).
- Test first: `chain_compare_names_the_fork_height`,
  `chain_compare_of_an_own_prefix_names_none`.

## Owner question: a block superseded only by a frame not yet applied

Such a block (the newer frame is held or only advertised) still marks its
sender as diverged; the plan wanted no mark, but the F1 rule
(`left_that_branch`) and its two pins in `heal_diag_tests` require one
(archived plan, D2, "Built"). Should it skip the mark?
