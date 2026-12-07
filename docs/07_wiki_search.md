# Hybrid wiki search: what is left

**Status: OPEN WORK, the remainder of `docs_archive/wiki/wiki_search.md`
(PARTLY EXECUTED: B0-B4 and B9 built, 2026-12-07). Decisions D1-D8 (user, 2026-11-24) and step ids keep their
numbers; read the archived section named in each row before starting.**

## 1. Open steps

| step | content (red test first) | spec in the archive | agent-h |
|---|---|---|---|
| GATE | measure hybrid against the lexical numbers below, user decides (a) or (c) | §8 | 2 |
| B5 | (a): spike `model2vec-rs` `local-only` + blink: `c_free_guard`, binary growth, RAM as loaded, re-verify hashes against the real files | §4 | 8 |
| B6 | (a): model folder check, states, `wiki_models`, vector cache, RRF, `mode`, GUI bar meaning search | §4, §5 | 12 |
| B7 | (a): the Settings explainer (collapsed/expanded, copy buttons, strings EN/DE), README section | §6 | 6 |
| B8 | (a): tests: older client shape; read key sees no settings; off adds nothing for agents; no outbound request | §7 | 4 |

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

## 3. Still open

Not looked up:
- German-specific quality numbers;
- CPU latency per chunk;
- whether `model2vec-rs` `local-only` tokenises these vocabularies;
- RAM when quantised on load.
