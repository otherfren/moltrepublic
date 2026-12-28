# Diplomacy: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/diplomacy/diplomacy.md`.

## Open

- An outside review of the DAO key is recommended; it is no condition for
  shipping.
- A seat restarted in the first step of a key run can hold the run up for
  five minutes (`REOPEN_SECS`) with every seat online. It waits for the
  others' beats, since its disk may have forgotten a later step; a peer
  answers a seat without a transcript once an hour (`REPEAT_SECS`), and that
  answer is often spent before the restart. The round-1 frames it sends
  again do not count. Status shows the wait (`KeyStart`). Fix direction: a
  peer answers once more when the seat was offline since, still bounded.
  Measured with `a_vote_gives_every_seat_its_share`, the seat reopened 60 s
  after its close: 303 s until the step; with its clock moved ahead once
  after the reopen still over 200 s in one of two runs, cause unproven; with
  the clock moved every 20 s all runs pass. The time on a relay is counted
  over cuts (`Heard`), the last minute of it in one piece; time in which
  stored messages are still being read counts only after 900 s of it
  (`READ_SECS`). A seat that is never connected for a minute still waits.
