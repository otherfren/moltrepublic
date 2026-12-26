# Pre-check of client text

Status: EXECUTED (S1-S8 2026-12-24, S9 2026-12-25, customers of bots 2026-12-26). The specs are
[Consulate](consulate.md), "Pre-check", [MCP security](../security/mcp-security.md),
"The checker's key", and the [setup](precheck_setup.md).

A sandboxed model without tools judges the text of an external client before an
agent sees it, and answers OK or rejected. moltd calls no model itself.

## Promise

No MCP read returns unchecked client text from the Consulate or from the
discussions attached to it. This keeps an honest agent from meeting the text.
It is no boundary against a hijacked agent: the seat key operates the machine
(ADR-0007). MCP and window say so. A real boundary needs an agent without those
rights and separate OS users.

## Design

- **Caller.** The engine learns who asks: window, seat key or checker. One
  function decides withholding for list, read, search, thread, card discussion,
  drafts, released answer and `chat_last`. A filter in the MCP layer alone would
  leave search answering questions about the text. The commands stay the same
  on both surfaces.
- **Withheld** are text, JSON and the client's idempotency key. The reply names
  the state: waiting, rejected, failed, not set up. A withheld chat message
  gives no read receipt.
- **Checker key.** Third MCP key with two tools: `check_next` (id, digest, text,
  JSON, idempotency key) and `check_submit {store, id, digest, result}`, result
  OK or rejected. The seat key does not see them.
- **Verdict.** Kept per seat in a file of its own, never in the store's index (it
  would change what a seat accepts), on the chain, in peer frames or backups. Its
  digest covers a version tag, request id, text, JSON and idempotency key,
  length-prefixed. What the checker gets and echoes is bound to the opening of
  the workspace as well.
- **Runner.** Own command, 120 s timeout, own daily cap on the texts handed out,
  outside the wake rest and budget. The queue is every open request without a verdict, so restart
  and crash need no extra state. A backup brings no verdicts: after a restore every
  text waits again, and the votes there were on a client or partner stay withheld,
  as nobody knows which text went rejected. The agent is woken only after OK.
- **Checker program.** One Python file, standard library, one model call without
  tools, model configurable (Claude or local). Only the exact answer `OK` or
  `REJECTED` counts; anything else submits nothing.

Not covered: quotes elsewhere in chat, tasks, wiki or files. A check can be
fooled: text aimed at the judge, attacks split over several requests, encoded or
invisible characters, plausible fraud.

## Steps

S1-S5 land together: a partial gate would look like protection.

| Step | Content |
|---|---|
| S1 | Caller; gate for list, read, search |
| S2 | Threads, card discussion, drafts, `chat_last`, receipts, MCP call log |
| S3 | Verdict, digest, queue |
| S4 | Third key, two tools, instructions |
| S5 | Runner, states, agent wake after OK |
| S6 | Window: release and new check of a rejected or failed text, key, command, request state, German and English |
| S7 | Checker program |
| S8 | Specs, setup and wake guides |
| S9 | Partner texts in Diplomacy |

First red tests: a marker planted in all three fields is returned by no seat-key
tool over TCP, HTTP and stdio while the window shows it; seat-key search does
not find it; quotes in thread, card and drafts are withheld until OK; the
checker key gets two tools and nothing else; wrong digest or a third word
changes nothing; requests open before the switch-on are withheld and queued.

An older build: v0.2.0 does not start on a config with the new keys (they are
written only off their defaults; `--repair-config` drops them) and leaves the
checks file alone, keeping the requests.

## Decided (2026-12-24)

- On by default, also after an update. Without a key or command the text is
  withheld and the state says "not set up"; it can be switched off.
- Discussion and drafts are withheld too.
- A rejected or failed text may be released, or checked again, in the window
  and with the seat key, for this seat only, logged. Until 2026-12-25 only in
  the window.
- Key, command and switch can be set over MCP like every other setting. An agent
  with the seat key can therefore approve text itself; the texts say so. Every
  change is logged.
- Partner texts in Diplomacy follow in a second step; the verdict and the two
  tools are built for a store and an id from the start.
