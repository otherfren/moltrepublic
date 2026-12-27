# Consulate: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/consulate/consulate.md` and, for messenger bots,
`docs_archive/consulate/bots_and_customers.md`.

## Bots

- **Moving a bot that runs with an API key.** The bridge exports its customers
  and the seats can take such a list in, but no member command puts it to the
  vote (`bots_put_list`, tests only). Needs that command over MCP and in the
  window, then a run of the bridge's `switch` against real nodes.
- **A bot's last contact** in the list of bots.
- **"New bot" in the window offers Telegram only.** Email follows once
  MoltBridge sends mail, Teams once it has that messenger (`OFFERED` in
  `crates/molt-ui/src/bots.rs`).
- **Takeover by a second machine.** Needs a security design of its own first:
  `docs_archive/consulate/bridge_integration_plan.md`, section 5.
- **Operations:** what each bridge last said of itself, and ordinary clients and
  bridges under load together. Section 6 there.

## Clients

- **Answer proofs:** a client cannot check by itself that the DAO decided an
  answer. The DAO key of Diplomacy could sign it.
- **Endpoints:** a client has to be told each door's address by hand. A list
  would show which seats serve.
- **Discussion after a rejoin:** a restored seat sees since when its copy of a
  request's discussion is complete, but does not get what came before.
- **Actions with outside effect** other than a bot's reply. Suggested: the
  decision names one seat, as several acting risk doing it twice.
