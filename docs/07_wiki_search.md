# Hybrid wiki search: what is left

**Status: OPEN WORK, the remainder of `docs_archive/wiki/wiki_search.md`
(PARTLY EXECUTED: B1, B2 and the `[wiki]` config keys of B0 built,
2026-12-06). Decisions D1-D8 (user, 2026-11-24) and step ids keep their
numbers; read the archived section named in each row before starting.**

## 1. Open steps

| step | content (red test first) | spec in the archive | agent-h |
|---|---|---|---|
| B0 rest | the three `[wiki]` keys into `molt_core::SessionSettings` (touches the full literals in `molt-ui` `read_settings_draft` and `molt-mcp` `settings_arg`), then drop their file-owned restore in `configstore.rs`; the refusal `agent search is off: [wiki] agent_search`; `read_session` / `patch_settings`; the D3 invariant test | §5, §6, §7 | 4 |
| B3 | agent tools: options, sections (`analysis::outline` gives the byte ranges), offsets, `why`, `wiki_read`, `wiki_read_many`, cursor; needs `Command`/`Reply` changes and their MCP tools | §7 | 10 |
| B4 | GUI: the Settings block (switch, index row) and the bar on the upgraded index (live-preview chain) | §6 | 5 |
| GATE | measure hybrid against the lexical numbers below, user decides (a) or (c) | §8 | 2 |
| B5 | (a): spike `model2vec-rs` `local-only` + blink: `c_free_guard`, binary growth, RAM as loaded, re-verify hashes against the real files | §4 | 8 |
| B6 | (a): model folder check, states, `wiki_models`, vector cache, RRF, `mode`, GUI bar meaning search | §4, §5 | 12 |
| B7 | (a): the Settings explainer (collapsed/expanded, copy buttons, strings EN/DE), README section | §6 | 6 |
| B8 | (a): tests: older client shape; read key sees no settings; off adds nothing for agents; no outbound request | §7 | 4 |
| B9 | the MCP log view (§3 here); independent of the gate, after B4 | - | open |

## 2. The semantic gate

The lexical side the gate measures against (eval corpus,
`crates/molt-engine/src/wiki_index/eval.rs`): nDCG@10 0.825 all, 0.297
on the 10 cross-language queries.

| result | decision |
|---|---|
| hybrid with blink beats lexical by ≥ 0.10 nDCG@10 on cross-language AND ≥ 0.03 overall, within budget (p95 ≤ 150 ms hybrid) | (a): build the Meaning row (B5-B8) |
| otherwise | (c): no Meaning row; the agent tools still ship |

The user decides at the gate with the numbers. B5 runs before the gate:
the hybrid numbers need the model loaded.

## 3. MCP log (user, 2026-12-06)

A view named "MCP log" in the navigation under Organization, shown
whenever the node's MCP endpoint is in use: the MCP requests that reach
this node, so the owner sees what is asked of it.

- Node-local and temporary: a bounded list in memory, never synced,
  never written to disk, gone at restart. Not a surface, not on the
  chain, not in a backup.
- One line per request: time, tool, its arguments in short (for a
  search the question), result count or refusal.
- The view is absent while MCP is off.
- Layout: two panes that together fill the area, a splitter between
  them changes their heights. Above, the list, one compact line per
  request. A click on a line opens its details below: time, key, tool,
  the full arguments, the answer's outcome (result count, size,
  refusal or error) and the answer itself.
- The answer is kept up to 64 KiB per request, cut with a visible
  mark beyond that; all kept answers together stay under 16 MiB, the
  oldest answers go first while their lines stay.
- Details carry two buttons: format (arguments and answer as indented
  JSON, toggles back to raw) and copy to clipboard (the whole entry,
  arguments and answer, in the form shown).

Decided (user, 2026-12-06):
- Every MCP request is listed, in two groups by key: read-only and
  seat.
- Every tool; the list can be filtered by tool.
- The last 500 lines per group are kept, so seat traffic cannot push
  the read-only lines out.
- Parity: the seat key reads the same list over MCP; the read-only key
  never does.

## 4. Still open

Not looked up:
- German-specific quality numbers;
- CPU latency per chunk;
- whether `model2vec-rs` `local-only` tokenises these vocabularies;
- RAM when quantised on load.
