# Fallback fork: what is left

**Status: OPEN WORK, the remainder of
`docs_archive/chain/fallback_fork_plan.md` (D1-D3 shipped in v0.1.7).**

## Owner question: a block superseded only by a frame not yet applied

Such a block (the newer frame is held or only advertised) still marks its
sender as diverged; the plan wanted no mark, but the F1 rule
(`left_that_branch`) and its two pins in `heal_diag_tests` require one
(archived plan, D2, "Built"). Should it skip the mark?
