# Consulate: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/consulate/consulate.md`.

## Open

- Files. They need the file plane, with holding mandatory: over REST a multipart
  upload and a separate download, over MCP base64 in the call.
- Pre-check of partner texts, what is left of the pre-check:
  [plan](13_client_text_precheck_remainder.md).
- Later: answer proofs a client can check.
- Store sync with very many records nobody supplies: see
  [Diplomacy](12_diplomacy_remainder.md), it is the same code.

## Open technical questions

- What a client is shown when a released answer is displaced and another one is
  decided.
- Who executes an action with outside effect, and which decision authorises it?
  Suggested: v1 delivers answers only, later a decision names one seat. Any
  agent acting risks duplicates.
- One identical reply for unknown, foreign and not-synchronised ids, or a
  separate `not_synced`?
- The `not_synced` rule narrows when limits can be exceeded: is n-m the right
  bound?
- Should results be signed so a client can check them (the Diplomacy DAO key
  would fit)?
- How does a client learn the endpoint URLs? A list also exposes which seats
  serve.
- How does a rejoined seat get an open request's discussion, given that chat is
  not backfilled?
