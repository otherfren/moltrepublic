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
  the clock moved every 20 s all runs pass. Open question: can the 300 s
  begin again and again in a real DAO? By the code the wait counts from the
  later of the reopen and the last time the relays were heard again
  (`listened`, `dao_tick`), so a connection that breaks more often than
  every five minutes would never end it.
- **Telling partners of a pause or a switch-off.** Decided 2026-12-27: yes; being built.
  Medium use, small to medium effort.
  - Today a partner sees only an unconfirmed message. Paused, a DAO stores and
    receipts what comes and holds back its own; off, it drops what comes without
    a receipt.
  - Proposal: one more name each in the `Abilities` envelope
    (`engine/diplomacy/beside.rs`), and the partner shows it beside the contact.
    That is no new wire message: a build that does not know a name ignores it,
    v0.2.1 drops the whole envelope.
  - It goes out when the switch changes and every three days, at a switch-off
    only once more. `dip_hearers` names nobody while paused or off, so this needs
    an exception there. A word is believed for 30 days.
  - The DAO key does not sign the envelope, so one dishonest seat could claim a
    pause. It is only shown, and holds back or cancels nothing.
