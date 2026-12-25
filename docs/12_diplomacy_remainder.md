# Diplomacy: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/diplomacy/diplomacy.md`.

## Open

- Files. They need the file plane and a check whether a relay still holds the
  parts: 5 MB takes about 29 minutes per hop at the default pace.
- The logo in the profile.
- Renaming a contact and changing its relays in the window.
- An outside review of the DAO key is recommended; it is no condition for
  shipping.
- Whether partners should be told of a pause or a switch-off.
- Store sync, both books, with very many records a peer lists and nobody
  supplies. Neither loses a record that others hold and serve.
  - The first catch-up ends only when every such record has used up its tries at
    the same time, and each regains them after an hour. At 128 at once and 45
    seconds each, about 10,000 are too many. Rule: what was asked in vain stays
    so for the catch-up too.
  - After a comparison, repeats start from the lowest hash. From about 400 on
    the last ones may never be asked for again, also once somebody has them.
    Rule: the one asked longest ago comes first.
- What a seat takes for certain about contacts. Rules to reach:
  - A share of an old key stays for as long as a link that no other seat has
    heard of could still work.
  - A question counts as asked only once its own frame was published, also over
    a change of the transport and in the first catch-up.
  - A question asked while the disk takes nothing does not count as asked.
  - A failed frame voids only the question it carried.
