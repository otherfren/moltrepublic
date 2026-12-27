# Diplomacy: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/diplomacy/diplomacy.md`.

## Open

- An outside review of the DAO key is recommended; it is no condition for
  shipping.
- Whether partners should be told of a pause or a switch-off.
- A seat restarted in the first step of a key run can hold the run up for
  five minutes (`REOPEN_SECS`) with every seat online. It waits for the
  others' beats, since its disk may have forgotten a later step; a peer
  answers a seat without a transcript once an hour (`REPEAT_SECS`), and that
  answer is often spent before the restart. The round-1 frames it sends
  again do not count. Status shows the wait (`KeyStart`). Fix direction: a
  peer answers once more when the seat was offline since, still bounded.
