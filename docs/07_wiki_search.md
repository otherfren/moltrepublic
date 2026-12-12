# Hybrid wiki search: what is left

**Status: OPEN WORK, the remainder of `docs_archive/wiki/wiki_search.md`
(PARTLY EXECUTED: B0-B5, B9 and the engine/MCP side of B6 and B8 built,
2026-12-12; what is built is in its §12). Decisions D1-D8 (user, 2026-11-24) and step ids keep their
numbers; read the archived section named in each row before starting.**

## 1. Open steps

| step | content (red test first) | spec in the archive | agent-h |
|---|---|---|---|
| GATE | DECIDED 2026-12-12: (a), build the Meaning row (numbers in §4) | §8 | - |
| ~~B5~~ | DONE 2026-12-12: dependency, guard, hashes pinned (archive §12) | §4 | - |
| B6 | engine/MCP DONE 2026-12-12. Open: the GUI bar's meaning search (send `options.mode = "hybrid"` when `wiki_search.model.state` is `ready` and `semantic` is on; `index_building: true` while the vectors build) | §4, §5 | 3 |
| B7 | (a): the Settings explainer (collapsed/expanded, copy buttons, strings EN/DE), README section; the data comes from `wiki_models` and `read_session` `wiki_search.model` | §6 | 6 |
| B8 | engine/MCP tests DONE 2026-12-12. Open: the GUI tests of B6/B7 | §7 | 1 |

## 2. The semantic gate

The lexical side the gate measures against (eval corpus,
`crates/molt-engine/src/wiki_index/eval.rs`): nDCG@10 0.825 all, 0.297
on the 10 cross-language queries.

| result | decision |
|---|---|
| hybrid with blink beats lexical by ≥ 0.10 nDCG@10 on cross-language AND ≥ 0.03 overall, within budget (p95 ≤ 150 ms hybrid) | (a): build the Meaning row (B5-B8) |
| otherwise | (c): no Meaning row; the agent tools still ship |

Decided (user, 2026-12-12): (a), with three conditions:
- the build stays free of C and C++, held by a guard test over the
  binary's resolved graph and features (not only a crate list);
- the model is quantised to 8 bit on load (§4: 126 MB instead of 314 MB,
  metrics identical);
- every published `tokenizer.json` of a pinned model is accepted (the
  publisher re-issued it on 2026-11-28 with the same vocabulary), so the
  pin is a list of hashes per file.

The user decided at the gate with the numbers. B5 runs before the gate:
the hybrid numbers need the model loaded.

## 3. Still open

Not looked up:
- a German number on a public benchmark (§4 has only the eval corpus's 20 invented de queries).

## 4. Spike B5 and the gate numbers (2026-12-12)

Measured in a scratch crate outside the repo (nothing committed). The
eval files (`eval.rs`, `search.rs`, `analysis.rs`, `front_matter.rs`,
`graph.rs`, the fixtures) were copied unchanged: they are `pub(crate)` /
`#[cfg(test)]`. Machine: i9-14900K, 8 vCPUs, every timing pinned to one
core.

**Posture.** `model2vec-rs` 0.6.0 (MIT), `default-features = false`.

| features | builds | graph (`-e no-dev`, host) | C / network |
|---|---|---|---|
| `local-only` alone | NO: `tokenizers` 0.21.4 `compile_error!` "one of `onig`, `fancy-regex`" | - | - |
| `local-only` + model2vec's `fancy-regex` | not built (`cargo tree` only) | - | `cc` via `esaxx-rs/cpp` (C++), `indicatif` |
| `local-only` + direct dep `tokenizers = { default-features = false, features = ["fancy-regex"] }` | yes | 78 crates | none: no `cc`, `cmake`, `*-sys` (only `js-sys`, wasm target), `onig`, `ring`, `rustls`, `openssl-sys`, `zstd-sys`, `hf-hub`, `ureq`, `reqwest`, `hyper` |

`esaxx-rs` stays in the graph without its `cpp` feature; enabling that
default anywhere brings `cc`. A local folder loads without the hub.

**Files** (`minishlab/blink-multilingual-64M`, revision `6107aafa`, MIT):

| file | bytes | sha256 | vs §4 of the archive |
|---|---|---|---|
| `model.safetensors` | 256,000,088 | `e5709f744dde2ccdff6799e608308765cb55f7ca9287f33f38bfe2d4a965b3d0` | match |
| `tokenizer.json` | 11,647,800 | `ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d` | MISMATCH |
| `config.json` | 89 | `38526cfc629dd36c9eec41977ff6dcbf54f6f6da65bae8921c0acdaa4f7af6de` | not pinned |

Upstream commit `be0565fc` (2026-11-28, "Set max length to 8192") changed
`tokenizer.json`: same 220,000-token WordPiece vocabulary, only
`truncation` added. The 2026-11-24 file (`a7198ef8`, 8,277,389 bytes)
matches the archived hash and gives identical gate metrics.

**Tokenisation.** The runtime's own WordPiece path equals the `tokenizers`
crate's ids on every test sentence; 0 `[UNK]` in 10,975 corpus tokens and
in all 50 queries (`Straßenreinigung` -> `straßen ##rein ##igung`).

| pair | cosine |
|---|---|
| 4 DE/EN translations (vote/budget, street cleaning, bike key, trash) | 0.568, 0.531, 0.550, 0.418 |
| 4 unrelated DE/EN pairs | -0.057, 0.032, 0.059, -0.054 |

**Costs.**

| | measured |
|---|---|
| binary growth, release profile + `strip --strip-unneeded` | +3.64 MB standalone (340,264 -> 3,983,000 B); +2.35 MB beside tantivy (6,375,952 -> 8,721,184 B) |
| RAM, f32 as loaded | 314 MB steady; 575 MB peak during load (file bytes + decoded matrix) |
| RAM, `quantize_int8()` after load | 126 MB steady; same 575 MB load peak; +0.3-0.45 s |
| f16 | no f16 storage: f16 tensors widen to f32 on load |
| model load (warm page cache) | 0.31-0.63 s |
| embedding per chunk (185 chunks, mean 267 B) | p50 7-12 µs, p95 16-25 µs |
| embedding per query | p50 0.6 µs, p95 1.2-1.5 µs |
| vectors, 2,000 pages (6,169 chunks, f32) | 6.3 MB, built in 44 ms |
| lexical index, 2,000 pages | built in 215-218 ms |

i8 gives the same metrics as f32 to three decimals.

**Metrics** (nDCG@10 / recall@10 / MRR; chunks = header sections,
brute-force cosine, page = its best chunk, RRF k = 60 over the top 100
of each list, ties by path). The lexical row is the repo's `evaluate`
reproduced exactly.

| | all (50) | de (20) | en (20) | x (10) |
|---|---|---|---|---|
| lexical | 0.825 / 0.870 / 0.955 | 0.923 / 0.958 / 0.938 | 0.990 / 1.000 / 1.000 | 0.297 / 0.433 / 0.900 |
| semantic only | 0.888 / 0.947 / 0.924 | 0.919 / 0.883 / 0.935 | 0.951 / 0.983 / 0.950 | 0.700 / 1.000 / 0.850 |
| hybrid | 0.897 / 0.970 / 0.953 | 0.954 / 0.983 / 0.975 | 0.994 / 1.000 / 1.000 | 0.588 / 0.883 / 0.817 |

Outside the gate: RRF k = 10 and 30 give the hybrid row unchanged; k = 1
gives x 0.595, all 0.898.

| query latency | 60 pages p50 / p95 | 2,000 pages p50 / p95 |
|---|---|---|
| lexical (top 10) | 0.36 / 0.92 ms | 1.20 / 1.50 ms |
| hybrid | 0.40 / 1.17 ms | 8.5 / 9.4 ms |

At 2,000 pages the hybrid's lexical top 100 costs 7.3 / 8.2 ms (snippets
for 100 hits), the semantic ranking 1.25 / 1.29 ms. The 2,000 pages are
`eval.rs`'s scaled copies of the 60 (measured, not extrapolated); best
of three for the builds.

**Gate, as measured.**

| condition | measured | met |
|---|---|---|
| x: hybrid - lexical ≥ 0.10 nDCG@10 | 0.588 - 0.297 = +0.291 | yes |
| all: hybrid - lexical ≥ 0.03 nDCG@10 | 0.897 - 0.825 = +0.072 | yes |
| p95 hybrid ≤ 150 ms | 9.4 ms at 2,000 pages, one core | yes |
| ≤ 5 MB, no C | +3.64 MB; no C only with `tokenizers/fancy-regex` named directly | yes |

The owner decides (a) or (c).
