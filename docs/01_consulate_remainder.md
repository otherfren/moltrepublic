# Consulate: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/consulate/consulate.md` and, for messenger bots,
`docs_archive/consulate/bots_and_customers.md`.

## Bots

- **Moving a bot that runs with an API key** has not run as a whole: the
  bridge's `export` and `switch` against real nodes.
- **A listed colleague has no name** in the list of customers until they write
  first; the name on the list is only shown with the vote.
- **Saving a list waits for the disk on the engine's thread**, as every write of
  the store does.
- **A bridge whose clock runs ahead** shows a "last data" time that is up to five
  minutes too late, never later than now.
- **"New bot" in the window offers Telegram only.** The fields for email and
  Teams are there; `OFFERED` in `crates/molt-ui/src/bots.rs` goes to 2 with the
  MoltBridge release that sends mail, to 3 with the one that has Teams.
- **Takeover by a second machine.** Needs a security design of its own first:
  `docs_archive/consulate/bridge_integration_plan.md`, section 5. The list of
  endpoints below belongs to it.
- **Operations:** what each bridge last said of itself, and ordinary clients and
  bridges under load together. Section 6 there.

## Clients

- **Endpoints, together with the takeover:** a client has to be told each door's
  address by hand. Each seat could tell the others the address of its door, and
  a client fetch the list. Medium use, medium effort; none before a bridge can
  change doors, as it talks to one on its own machine today.
- **Answer proofs, only when somebody asks:** a client cannot check by itself
  that the DAO decided an answer. The DAO key of Diplomacy could sign it. Low
  use, large effort: a new signed format, enough seats online for each
  signature, and the check in every client.
- **Discussion after a rejoin, only when somebody asks:** a restored seat sees
  since when its copy of a request's discussion is complete, but does not get
  what came before. Low use, as requests and answers do come back; medium to
  large effort, as the talk is chat, which is temporary by rule.
- **Actions with outside effect** other than a bot's reply. Suggested: the
  decision names one seat, as several acting risk doing it twice.
