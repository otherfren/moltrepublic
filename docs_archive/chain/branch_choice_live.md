# Branch choice: going live

**Status: SHELVED (owner decision 2026-12-12: the branch choice stays
dark). Not open work; the lists below are the record of what going live
would need. The remainder of `docs_archive/chain/chain_rescue_plan.md`
(PARTLY EXECUTED). The choice is built and dark
(`BRANCH_CHOICE_AVAILABLE = false`, `chain/branch.rs`); status, export,
import and the evidence exchange stay as diagnostics.** Gap 14 of
`docs_archive/rejoin/rejoin_completion_plan.md` (§C.6, 30 h); decisions Q6
(pause rule) and Q7 (live after keystones and a field run) there.

## Owner decision: live or dark (decided: dark)

Q7 (2026-11-27) said live after C.6's keystones and a field run, with the
pause rule. Route 3 (v0.1.5) shipped it dark again. The choice: keep it a
diagnostic (status, export, import, the evidence exchange) and return
abandoned seats by link only, or finish the items below and switch it on.
Evidence of another branch no longer waits for the choice: since v0.1.7
`evidence_adopt` hands it to the fork rule
(`docs_archive/chain/persistent_chain.md` §7.3).

## Built on a side branch, not merged

Lane `worktree-agent-a405fe84b36ff8783` (tip `8703e249`): the
`molt-branch-choice-v1` capability gate, `amnesia_ack` in the signed bytes,
the pause rule (approvers of an open choice seal nothing else), the relay
keystones. Its review (2026-11-28) says fix first:

1. the keystone fixtures' literal page names fail `scripts/check-doc-refs.py`;
2. the pause does not recall signatures an approver made before it
   approved the card, so a card can still go stale: pin it, correct the
   claim;
3. the exit (decided 2026-11-28): an approver withdraws its own approval,
   on command, no clock; its pause ends; the sent signature cannot be
   recalled, so the card may still seal; once the withdrawer seals
   something else the card is `stale`. Not built;
4. one `chain_lock` test failed in a loaded batch: show it flaky or old;
5. test the capability gate with a seat that truly did not announce.

The lane edits the rescue plan at its old path (`docs/chain/`), so its
merge conflicts with the archive move.

## Open items

- **Rank ping-pong.** With the rank rule active, `tie_break` can pop a
  `BranchChosen` for a better class while `apply_branch_choice` re-applies
  the choice with no rank check. Rank the re-apply or exempt the choice.
- **GUI.** The choice card and the abandoned banner; the evidence column in
  Organization > Status > Seats with its adopt confirmation (§C.8 of the
  rejoin plan).
- **Multi-member restore commit** (rescue plan §7.2; optional, sequential
  restores work).
- **Restore signatures from outside the group** (§7.1): in 3-of-5 a second
  chooser must sign the `Restored` card without reading the coordinator's
  group. No document records it as built: check before going live.
- **Keystones.** MLS-split group with three branches over a relay; 3-of-5
  with forks at two heights; a vault grant on a dropped branch (no vault
  test on the choice path yet).
- **Gap 15.** Seats on a dropped branch keep reading the group until
  restored (`stopped_when_abandoned` blocks governance and restore
  commands only). C.3's OD6 proposes to move it here: the rejoin's re-key
  ends the old leaf.
- **Field run.** Copies of a split republic choose a branch, rejoin by
  link, reach one head, and a vote seals.

Declared and unresolved: the shared seat's single choice across a device
restore during a split (rescue plan §2, amnesia); the default refusal
narrows it, only a protocol or honest operators close it.
