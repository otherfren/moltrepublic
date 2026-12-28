# Applied early: messages behind a gap show at once

Status: **OPEN WORK**, being built for v0.2.5 (owner's yes 2026-12-28, as
recommended below). It needs the storage of v0.2.4 ("one-save": windows and
ratchet in one write, the log synced first). Line references: `49455c71`.
Everything here is read from the code; nothing is measured.

## What changes

Today a message, reaction or vote behind a missing frame waits in memory
(`SenderHold::held`) until the gap closes or 60 s pass. New: it is applied
at once and noted as "applied early". The gap stays owed: the accept window
does not claim the early frames, so the sender keeps them until the gap is
closed. No wire format changes, and the sheet (`for_sheet`) does not name
the early frames.

Stored with the window, additive, local only:

- `early`: ranges `(prev, first, last)` of owed frames linked without a
  hole. When the frontier reaches `prev`, the range joins the window. A
  replay that comes newest first grows one range downwards.
- `early_reactions`: `(message, seq)` of reactions applied early.

A frame inside a range that arrives again is a duplicate. Exception: a kind
that is not owed (`unowed_on_the_wire`) sits inside a range without having
been applied, so it is applied, never dropped.

## 1. An older program on the newer state, and unknown kinds

An older build ignores the two fields. It takes the early frames for
missing, asks for them and applies them a second time:

| Kind | Second time |
|---|---|
| Chat | dropped by id; a message already pruned can come back until the next prune |
| ChatDeleted, FileRemoved, ChatRead | same state, one more log entry |
| ChatReacted with `op` | same end state; can flicker while a sequence repeats |
| ChatReacted without `op` (old senders) | **wrong: toggles back** |
| Approved, Declined | dropped by the stance mark, card known or not (v0.2.3) |
| Proposed, Withdrawn, Committed, membership | known id or height; at most one more log entry |
| ChainRequest | at most one more answer |

So only the reaction without `op` does harm, and it is never applied early.

- **Choice:** (a) allow the downgrade; (b) mark the workspace so that an
  older build refuses it.
- **Recommendation: (a).** (b) would lock seats out to avoid extra log lines.
- **Kinds this build does not know, or that are added later:** a fixed list
  names what may be applied early; everything else waits as today. A test
  walks all variants, so a new kind forces a decision.
- **One trap:** after a restart `chain_high` starts from the stored `high`,
  which will not include the ranges. It must start from the top of the
  ranges, or an old chain request counts as current.

## 2. The bound of the range list

A range costs 24 bytes in memory. A lossy relay makes many small ones, and
the whole list is written with every save.

- **At the bound:** a frame that would open a new range waits as today,
  unaccepted and owed. A frame that extends or joins a range is always
  taken. Nothing is lost; at worst the seat behaves like v0.2.3.
- **Choice:** 64 or 1,024 ranges per sender.
- **Recommendation: 64.** The number is a judgement. Measure it in the gap
  simulation (`net::gap_sim_tests`) before it is fixed.
- **Distance:** today nothing above `frontier + 1024` is accepted. Early
  frames may lie further ahead, since the window does not claim them; else a
  long absence would still show nothing new.

## 3. A hard kill between applying and saving

The message goes to the log, the range to the state file.

| On disk after the kill | Result |
|---|---|
| both | fine |
| message, no range | the frame comes again: the table in 1 |
| range, no message | **lost for this seat** once the range joins the window |

The third row must be impossible: the log is synced before any state that
names a range, and a frame still being applied is left out of the range.
Both rules exist already in one-save (see 5).

- **Choice:** (a) build on one-save; (b) sync the log for each early frame.
- **Recommendation: (a).** (b) costs one sync per message in a burst. With
  (a) a kill repeats at most the last 5 to 10 s, and never loses.
- **Still open beside it:** an ack can leave before the log is synced
  (`docs/03_known_debt.md`). Applied early does not make it worse, since
  early frames are not acked.

## 4. Reactions

Order matters: add, then remove, of the same emoji. A waiting time alone
gives wrong results, because an older reaction that comes after the limit
overrides the newer one.

- **Choice:** (a) reactions wait for the gap, with a limit; (b) apply at
  once, remember `(message, seq)`, and skip an older one that comes later.
- **Recommendation: (b).** No waiting, no limit, no wrong end state. The
  entries go when their range joins the window.
- **Bound:** 256 per sender. Past it, and for a reaction without `op`, the
  reaction waits as today; the message shows without it.
- **What shows meanwhile:** nothing extra. The members view already says
  that messages of this sender are missing.
- **To change with it:** reactions to a message not here yet are parked in
  order of arrival (`ParkedRefs`); they need the seq and the same rule.

## 5. How it fits with one-save

One-save writes windows and ratchet together, syncs
the log first and leaves out the frame being applied (`landing`). If the
ranges and the reactions are fields of `AcceptedWindow`, they get all three
without new code: `landing` keeps a copy of the whole window.

- **Choice:** (a) one-save first, on its own; (b) both in one change.
- **Recommendation: (a).** One-save changes when every seat writes and
  should be out for one release alone. Without it this design breaks at
  row 3 of the table above.
- **Side effect to measure:** a newest-first replay keeps a key for each
  skipped frame in the ratchet (4,900 frames: 735 KB, about 440 ms per
  save). Applied early neither helps nor worsens that; the ranges add at
  most about 2 KB per sender.

## 6. Order on the screen

Early messages are appended as they arrive, so after an absence the newest
can stand above older ones. The 60 s rule already allows this today, only
rarely.

- **Choice:** (a) order of arrival; (b) the read sorts by the sender's
  stamp.
- **Recommendation: (b), in the engine,** so that window and MCP show the
  same. To check first: what pages, unread counts and quotes do with a
  message that is inserted above.

## Tests before code

1. A gap, then message, reaction, vote: all visible at once, gap still owed.
2. A sender that has compacted its log: the gap cannot be filled, and the
   range still joins the window in the end.
3. A DAO with one v0.2.1 or v0.2.2 seat among the members, both directions.
4. Hard kill on both sides of the save; real v0.2.2 on the newer state.
5. The 65th range waits, is owed, and lands when a range joins.
6. Older reaction after a newer one, over a restart as well.
7. An unowed frame inside a range is applied.

## Decisions, all taken as recommended

| No. | Question | Recommendation |
|---|---|---|
| 1 | Downgrade allowed? | yes |
| 2 | Bound of the list | 64 ranges, measured first; past it as today |
| 3 | Kill safety | through one-save |
| 4 | Reactions | at once, older ones skipped |
| 5 | Order of work | one-save one release earlier |
| 6 | Order on the screen | by stamp, in the engine |
