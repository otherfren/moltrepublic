# Hybrid wiki search: BM25F + multilingual embeddings

**Status: EXECUTED (2026-12-12): every step, B0-B9, is built (§12); the
gate and its numbers are §13. Leftovers are in `docs/10_known_debt.md`
("Wiki meaning search remainder"). The release notes of v0.1.9 and
v0.1.11 carry §6's line; the inlining check passes on the v0.2.0 window
module. Kept for the design, the decisions
D1-D8 (user, 2026-11-24) and the measurements.**
Better word search in the wiki for everyone. A per-seat switch adds
search tools for agents, and meaning search from a model file the
operator brings, if a measured gate says so.

BM25 is a LEXICAL ranking function. Embeddings are not part of BM25;
they are a second retrieval method, combined with it in "hybrid" search.
The file keeps the name the user asked for.

## 0. Decisions (user, 2026-11-24)

| # | decision |
|---|---|
| D1 | nothing is ever downloaded by the product |
| D2 | a personal, per-seat setting, clearly visible in Settings |
| D3 | other seats are never affected |
| D4 | only the wiki is searched; Robo-Scrum is not |
| D5 | no model ships with the release |
| D6 | Settings explain in plain language what a model is, which ones work, where to get them, how to activate one |
| D7 | the switch is OFF by default |
| D8 | the better word search is always on for every existing wiki search; the switch governs only the new agent tools and, with a model, meaning search |

Recommended, accepted by default 2026-11-24:
- results need not be identical across seats;
- no further languages now;
- no C/C++ runtime, even as an opt-in;
- the user decides at the gate, with the numbers;
- pinned model hashes only;
- the embedding code goes in the default binary if the spike measures ≤ 5 MB and no C, else in a second release flavour.

## 1. What exists (master, 2026-11-24)

| piece | where | what it is |
|---|---|---|
| wiki data | `docs_archive/memory/knowledge_base_scale.md` §4.1-§4.4 | the folded tree `path -> markdown` from applied `wiki_patch` blocks; front matter in a YAML subset (`wiki_index/front_matter.rs`) |
| index | `crates/molt-engine/src/wiki_index/search.rs:1-263` | tantivy 0.26, RAM only (`Index::create_in_ram`, :92), never on disk ("an index of the wiki IS the wiki", :6-9) |
| fields | `search.rs:76-91` | `path`, `title`, `body`, `header`, `alias`, `folder`, `facet` (tags, type, props), `files` |
| analysis | `Cargo.toml:186-199` (comment + pin) | tantivy's default tokenizer: split, lowercase, drop long tokens. No stemming, stop words, umlaut or ß folding, deliberately: one stemmer on a German+English wiki "would retrieve WORSE than none" |
| scoring | `search.rs:196-238` | tantivy's BM25 (k1 1.2, b 0.75) per field, five unboosted fields summed: NOT BM25F |
| query | `search.rs:182-294` | tantivy syntax, filters as `Must` facet clauses, ≤ 1 KiB, depth ≤ 8, 160-char snippet from `body` |
| update | `proposals.rs:2674-2700`, `:3680-3760` | per applied patch on the actor; first full build off the actor; meanwhile `index_building: true` |
| command | `proposals.rs:2744-2800` | `Reply::WikiSearch { hits: [{path, title, score, snippet}], next_cursor, index_rev, wiki_rev, index_building }` |
| GUI | `crates/molt-ui/src/wiki_bridge.rs:2380-2430` | the wiki search bar runs the same command |
| read-only key | `crates/molt-mcp/src/lib.rs:405-413`, tools :2045-2215 | 9 `wiki_*` tools + `read_uploads`, `resolve_upload`; never `read_state`, a phrase, a secret or the wallet (`docs_archive/security/mcp-security.md`) |
| its settings | Settings › MCP: `field_mcp_read_token`, `set_read_token_note` (`crates/molt-ui/src/i18n.rs:991-996`); `cfg-mcp-read-token` (`crates/molt-ui-window/ui/app.slint:2653`, block ~:9640); `[mcp] read_token` (`crates/molt-config/src/lib.rs:507-523`) | where the new block goes |
| tests | `crates/molt-engine/tests/wiki_query.rs`, `search.rs:359-568`, `c_free_guard.rs` | recall by header/alias/checksum/props, edit/delete, paging; no `zstd-sys`, `libsqlite3-sys`, `ring`, `openssl-sys` |
| non-goal so far | `knowledge_base_scale.md` §6 | "Vector / embedding search, and any external embedding API": reopened here for a LOCAL model only |

An agent today, for "find X and read the three best": 1 `wiki_search` +
3 `wiki_get` = 4 calls. Gaps:
- whole documents only, no sections;
- a snippet from the body only;
- no "why it matched";
- `Blockformat` does not find "Format";
- "voting" misses a German "Abstimmung".

## 2. Goals and non-goals

| goal | meaning here |
|---|---|
| BM25F | weighted fields (title 3, alias 3, header 2, tags 2, headings 1.5, body 1, relation text 1; built without an own relation-text field, a relation target is a header value at 2), per-field length normalisation, k1 1.2. tantivy has no native BM25F: field boosts in one `BooleanQuery` |
| German + English | per field a German and an English variant; n-grams on short fields (§3) |
| filters | type, tags, folder, props, relation; engine-side |
| sections | a hit is a header section with byte offsets of the matches (agent tools) |
| incremental | per applied patch |
| semantic (gated) | only from the operator's own model file (§4) |
| determinism | one seat: equal scores rank by path; a background segment merge changes the BM25 statistics, so scores and order can shift between two runs on one seat |

Non-goals:
- boards, tasks, file names, chat (D4);
- anything on the chain or the wire (D3);
- downloads (D1);
- a bundled model (D5);
- a reranker.

Results across seats may differ. tantivy keeps deleted documents in its
BM25 statistics until segments merge (verified in B2:
`a_replaced_document_still_counts_in_the_statistics`).

## 3. Lexical side: always on (D8)

| candidate | facts | verdict |
|---|---|---|
| tantivy (in tree, 0.26, MIT) | pure Rust with `lz4-compression` only; zstd off (guarded); 0.27 swaps its stemmer crate to `frostem` | TAKE |
| `bm25`, `fst` + own scoring | re-implements postings, phrases, snippets | LEAVE |
| SQLite FTS5 | C; sanctioned only in the opt-in `embedded-tor` build | LEAVE |
| `rust-stemmers` 1.2 (MIT/BSD-3) | Snowball de + en, pure Rust, no further deps (scratch `cargo tree`) | TAKE |
| `whatlang` 0.18 (MIT) | trigram language detection, pure Rust | TAKE |
| `lingua` 1.8 (Apache-2.0) | more accurate, per-language crates | LEAVE |
| `charabia` 0.10 (MIT) | `german-segmentation`; dictionary source, size and licence undocumented | SPIKE in B2: the body's compounds |
| character 3-4-grams | no dictionary; `Blockformat` -> `format` | TAKE on title, headings, alias and tags only: on the body they cost 3-5× the text [estimate] |

Fields:
- `<f>_de`: lowercase, ß -> ss, umlaut folding, German Snowball, stop words;
- `<f>_en`: English Snowball, stop words;
- `<f>_gram`: short fields only.

Query and page language:
- the query is analysed both ways;
- a section in language L weighs more on `<f>_L`.

**Always-on cost (every seat with the memory feature).**

| | today | upgraded [estimate, measured in B2] |
|---|---|---|
| index RAM | about the text size | about 2-2.5× the text: two analysed copies plus short-field n-grams |
| 2,000 pages × 2 KiB | about 4 MB | about 10 MB |
| 50,000 pages (spec scale) | about 100 MB | about 250 MB |
| first build | not measured | about 2-3× today's (two stemmers + detection), off the actor |
| per applied patch | delete + add + commit | the same, about 2× the analysis work |

B2's budget: ≤ 3× today's RAM and build time on the eval corpus, or the
n-gram field and the decompounder are cut back first.

There is no honest LEXICAL German<->English bridge.
- A curated term list is a hand-rolled thesaurus.
- No maintained pure-Rust bilingual dictionary crate was found.

Without a model, an English query finds English text and words both
languages share.

## 4. Semantic side: the operator's own model file

| option | verdict |
|---|---|
| (a) a model folder the operator obtains by their own means and chooses in Settings; the SHA-256 checked against a list pinned in the binary | the only embedding path |
| (c) no embeddings | the fallback, and the state until a model is chosen |

| model | publisher, licence | languages | dims | `model.safetensors` | `tokenizer.json` |
|---|---|---|---|---|---|
| blink-multilingual-64M (recommended) | Minish, MIT | 100+ | 256 | 256,000,088 B, sha256 `e5709f744dde2ccdff6799e608308765cb55f7ca9287f33f38bfe2d4a965b3d0` | 8,277,389 B, sha256 `169193dd66d750ee493719971bb325ecd35347fe2145d1e7eb4b863f7b5a19c0`; or the 2026-11-28 re-issue, 11,647,800 B, sha256 `ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d` |
| potion-multilingual-128M | Minish, MIT | 101 | 256 | 512.4 MB, sha256 `14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397` | 18.6 MB, sha256 `19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1` |

Pinned in code (`wiki_index/semantic.rs` `MODELS`, 2026-12-12): blink
only, every hash re-verified against the real files. A pin is a LIST
per file: both published `tokenizer.json` are accepted (same
vocabulary, identical gate metrics). potion is NOT pinned: not
measured, files not re-verified; its row is the 2026-11-24 API query.
The model's `config.json` is pinned as text too, so a folder needs only
the two files.

Sources (shown as text):
- `huggingface.co/minishlab/blink-multilingual-64M`
- `huggingface.co/minishlab/potion-multilingual-128M`

Cost with a model:
- disk is the files;
- RAM: quantised to 8 bit on load (126 MB steady for blink, 575 MB peak during the load; metrics equal f32 to three decimals);
- vectors in RAM as f32, one 256-dim vector per header section: 6.3 MB for the eval corpus's 2,000 pages (6,169 sections).

blink's card reports the highest MMTEB mean among the static models it
compares (51.60). There is no separate German number on it.

Why pinned hashes only (accepted):
- the gate measured those exact bytes;
- a wrong tokenizer gives silent garbage;
- a refusal can name what is wrong.

Runtimes (scratch `cargo tree`, outside the repo, deleted):

| runtime | facts | verdict |
|---|---|---|
| `model2vec-rs` 0.5.1 | defaults: `onig` (C) + `hf-hub` (downloads). With only `local-only`: 90 crates, no `cc`, no `-sys`; tokenising these vocabularies that way is unverified | TAKE for the B5 spike |
| `model2vec-rs` =0.6.0 + `tokenizers` =0.21.4 (`fancy-regex`), defaults off | built 2026-12-12: 26 crates added to the lockfile; `esaxx-rs` stays without `cpp`; loads from bytes, so the hashed bytes are the loaded bytes | TAKE: shipping, held by `tests/embedding_c_free_guard.rs` |
| `candle` 0.11 | pure Rust, 170 crates | fallback for a transformer model |
| `tract-onnx` 0.23 | pulls `cc` | LEAVE |
| `ort` / `fastembed` | C++ ONNX Runtime | LEAVE |

Vectors are a local RAM cache from the fold; chunks are header sections.
Brute-force cosine over 8,000 chunks is 2.0 M multiply-adds per query
[estimate: well under a millisecond]. Fusion is reciprocal rank fusion
(k = 60, ties by path), filters first.

## 5. Who gets what

| surface | switch OFF (default) | switch ON | ON + model ready + Meaning on |
|---|---|---|---|
| GUI wiki search bar | upgraded word search | upgraded word search | + meaning search (hybrid) |
| `wiki_search` on the seat key | upgraded word search, today's reply shape | + new options (modes, snippets with offsets, `why`, sections, `relation`, `lang`) | + `mode` semantic / hybrid |
| `wiki_search` on the read-only key | upgraded word search, today's reply shape | same as the seat key | same as the seat key |
| `wiki_read`, `wiki_read_many` (new) | refused: `agent search is off: [wiki] agent_search` | available on both keys | available |
| `wiki_models`, settings reads | seat key only, always | seat key only | seat key only |

With the switch off, the GUI bar and `wiki_search` on both keys run the
same upgraded word search over the same index and return the same hits
in today's reply shape. The new options and tools answer with the
refusal naming the key. So the GUI and MCP never differ in what they
find; agents only lack the richer reply.

The switch adds the agent tools on both keys. With a ready model and
Meaning on, meaning search reaches the GUI bar and `wiki_search` alike,
from the same index and vectors.

## 6. Settings (D2, D6, D7)

Settings › MCP, below the read-only token. The word search needs no
switch, so the block is about agents and meaning.

Collapsed:

```
Wiki search for agents          [ OFF | on ]
  Index      ready - 1,204 pages - 10 MB
  Meaning    off - no model              [What is this?]
```

Expanded:

```
Wiki search for agents          [ OFF | on ]
  Index      ready - 1,204 pages - 10 MB
  Meaning    off - no model              [Hide]

  A model is a file that lets the search understand meaning.
  An English question then finds a German page.
  It stays on this computer; nobody else is affected.
  The app never downloads it. You get it yourself.

  Models that work
    blink-multilingual-64M   264 MB   MIT   100+ languages   (recommended)
      huggingface.co/minishlab/blink-multilingual-64M         [Copy address]
      model.safetensors  e5709f744dde2ccd...                  [Copy hash]
      tokenizer.json     169193dd66d750ee...                  [Copy hash]
    potion-multilingual-128M  531 MB   MIT   101 languages
      huggingface.co/minishlab/potion-multilingual-128M       [Copy address]
      model.safetensors  14b5eb39cb4ce566...                  [Copy hash]
      tokenizer.json     19f1909063da3cfe...                  [Copy hash]

  1. Get model.safetensors and tokenizer.json.
  2. Put both in one folder.
  3. Choose the folder.                  [Choose folder]
  4. Wait for "ready", then switch Meaning on.

  Uses about 264 MB of disk; in RAM about half that, briefly twice that while loading.
```

Strings (EN / DE), one fact per line; the explainer is a deliberate
exception in length only.

| key | EN | DE |
|---|---|---|
| `set_agent_search` | Wiki search for agents | Wiki-Suche für Agenten |
| `set_wiki_index` | Index | Index |
| `set_wiki_meaning` | Meaning | Bedeutung |
| `set_wiki_what` | What is this? | Was ist das? |
| `set_model_line1` | A model is a file that lets the search understand meaning. | Ein Modell ist eine Datei, mit der die Suche Bedeutung versteht. |
| `set_model_line2` | An English question then finds a German page. | Eine englische Frage findet dann auch eine deutsche Seite. |
| `set_model_line3` | It stays on this computer; nobody else is affected. | Es bleibt auf diesem Rechner; niemand sonst ist betroffen. |
| `set_model_line4` | The app never downloads it. You get it yourself. | Die App lädt es nie herunter. Du besorgst es selbst. |
| `set_models_work` | Models that work | Passende Modelle |
| `set_model_step1` | Get model.safetensors and tokenizer.json. | Besorge model.safetensors und tokenizer.json. |
| `set_model_step2` | Put both in one folder. | Lege beide in einen Ordner. |
| `set_model_step3` | Choose the folder. | Wähle den Ordner. |
| `set_model_step4` | Wait for "ready", then switch Meaning on. | Warte auf "bereit", dann schalte Bedeutung ein. |
| `set_model_cost` | Uses about {mb} MB of disk; in RAM about half that, briefly twice that while loading. | Braucht etwa {mb} MB Platte; im RAM etwa die Hälfte, beim Laden kurz das Doppelte. |
| buttons | Copy address / Copy hash / Choose folder / Hide | Adresse kopieren / Hash kopieren / Ordner wählen / Ausblenden |

| state | EN | DE |
|---|---|---|
| no model | off - no model | aus - kein Modell |
| checking | checking | wird geprüft |
| loading | loading | wird geladen |
| ready | ready - {name} | bereit - {name} |
| wrong hash | not a supported model: {file} {hash12} | kein passendes Modell: {file} {hash12} |
| a file missing | {file} missing | {file} fehlt |
| unreadable | cannot read the folder | Ordner nicht lesbar |
| load failed | cannot load the model | Modell nicht ladbar |

The engine reports `state` (`none`, `checking`, `loading`, `ready`,
`failed`) and, when failed, `reason` in the EN wording above; the GUI
maps both to its language.
| index | building {n} of {m} / ready - {p} pages - {mb} MB | wird gebaut {n} von {m} / bereit - {p} Seiten - {mb} MB |

The address is TEXT. "Copy address" fills the clipboard; opening a
browser is the user's own act. No request leaves the node (§7 test).

Config (additive, `#[serde(default)]`, commented-out in
`--generate-config`):

| key | default |
|---|---|
| `[wiki] agent_search` | false (D7) |
| `[wiki] semantic` | false |
| `[wiki] model_dir` | "" |

MCP parity, seat key only (the read-only key reads no settings):

| tool | content |
|---|---|
| `read_session` | `wiki_search: {agent_search, index_state, semantic, model: {dir, name, state, reason}, vectors_bytes}` |
| `wiki_models` (new, seat scope) | the pinned list as data: name, publisher, licence, languages, dims, files `{name, bytes, sha256}` (a file once per accepted version), source as text, current state. Nothing is fetched |
| `patch_settings` | sets the three keys; a folder is checked like the GUI's |

Docs: the user README gets a "Meaning search" section with the four steps and the table. Release notes say: better word search for everyone, agent tools opt-in, no model included.

## 7. Agent surface and the D3 invariant

| item | content |
|---|---|
| `wiki_search` options (switch on) | `mode` lexical / semantic / hybrid (`no model on this seat` without one), `fields`, `relation`, `lang`; per hit `section` (heading path, byte range), `snippets` with `offsets`, `why` |
| `wiki_read`, `wiki_read_many` | sections by path and range, byte-capped |
| cursor | opaque over `(index_rev, offset)`, refused when the index moved |
| caps | reply ≤ 1 MiB (`MAX_RPC_LINE`, `molt-mcp/src/lib.rs:607`), ≤ 50 hits, snippet ≤ 300 chars |
| read key | gains only wiki reads; `MAX_CONNECTIONS` (64) and the log throttle bound cost |

Reply example (invented content):

```json
{"hits":[{"path":"a","title":"A","section":{"heading":["A","One"],"bytes":[120,480]},
  "score":7.1,"lang":"de","why":{"terms":{"title_de":["eins"]},"semantic_rank":2},
  "snippets":[{"field":"body","text":"... eins zwei ...","offsets":[[4,8]]}]}],
 "next_cursor":"r12:50","index_rev":12,"wiki_rev":12,"index_building":false}
```

**D3 invariant: no other seat can tell.**
- No new `WorkspaceEvent`, `ChainChange`, control frame or mirror-declaration field.
- No capability is announced.
- Nothing goes into the backup's shared parts or `status.seats[]`.
- No outbound request.

Pinned by:
- a test that toggles both switches, chooses a model folder and builds the index, asserting:
  - no envelope recorded;
  - `prefs.seat_caps` and the own mirror declaration unchanged;
  - no new file in the export;
  - the dialer called zero times;
- the existing wire-shape fixtures in `molt-core`, which stay green unchanged.

## 8. Evaluation and the gate

- Corpus: invented, in the repo: 60 pages (40 de, 20 en) and 50 queries (20 de, 20 en, 10 cross-language) with graded judgments.
- Metrics: recall@10, nDCG@10, MRR.
- Budgets, 4 cores / 16 GiB:
  - p95 ≤ 50 ms lexical, ≤ 150 ms hybrid;
  - build ≤ 10 s for 2,000 pages;
  - the always-on index ≤ 3× today's RAM.

| result | decision |
|---|---|
| hybrid with blink beats lexical by ≥ 0.10 nDCG@10 on cross-language AND ≥ 0.03 overall, within budget | (a): build the Meaning row |
| otherwise | (c): no Meaning row; the agent tools still ship |

The user decides at the gate with the numbers.

## 9. Steps

Scheduled after Robo-Scrum. No technical dependency remains (D4); it
could start earlier if the user wants.

| step | content (red test first) | agent-h |
|---|---|---|
| B1 | BUILT: eval corpus + harness, baseline on today's index | 6 |
| B2 | BUILT: always-on word search: de/en fields, folding, whatlang, short-field n-grams, BM25F boosts, path tie-break; charabia spike; RAM/build measured against budget; deleted-docs statistics check | 14 |
| B0 | the `[wiki]` keys BUILT; open: refusal, `read_session`/`patch_settings`, D3 invariant test | 5 |
| B3 | agent tools: options, sections, offsets, `why`, `wiki_read`, `wiki_read_many`, cursor | 10 |
| B4 | GUI: the Settings block (switch, index row) and the bar on the upgraded index (live-preview chain) | 5 |
| GATE | DECIDED 2026-12-12: (a) (§13.1) | 2 |
| B5 | (a): spike `model2vec-rs` `local-only` + blink: `c_free_guard`, binary growth, RAM as loaded, re-verify hashes against the real files | 8 |
| B6 | (a): model folder check, states, `wiki_models`, vector cache, RRF, `mode`, GUI bar meaning search | 12 |
| B7 | (a): the Settings explainer (collapsed/expanded, copy buttons, strings EN/DE), README section | 6 |
| B8 | (a): tests: older client shape; read key sees no settings; off adds nothing for agents; no outbound request | 4 |
| B9 | the MCP log view (§11); independent of the gate, after B4 | open |

The always-on part plus agent tools (B0-B4) comes to 40 h, the gate 2 h,
semantic (B5-B8) 30 h. B1 and B0 run in parallel; B3 follows B2. The
window build is needed only at release.

| risk | mitigation |
|---|---|
| always-on index RAM on small seats | B2 budget (≤ 3×); n-grams on short fields only |
| binary growth from embedding code | B5 measures; ≤ 5 MB or a second flavour |
| a hostile model file | safetensors is data; only pinned hashes load |
| stale source address or hash | the hash is the check; re-verified in B5 and at each model-list update |

## 10. Still open

Answered by the spike (§13.2): CPU latency per chunk, the tokenisation of
these vocabularies, the RAM when quantised on load. Not looked up: a
German number on a public benchmark (§13.2 has only the eval corpus's 20
invented de queries); listed in `docs/10_known_debt.md`.

## 11. MCP log (user, 2026-12-06)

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
- The last 1000 read-only lines and the last 100 seat lines are kept
  (user, 2026-12-10; 500 each before), so seat traffic cannot push the
  read-only lines out. The view shows 50 lines a page; over MCP
  `before_seq` with `limit` pages back.
- Parity: the seat key reads the same list over MCP; the read-only key
  never does.

## 12. Built (B0-B9)

| piece | where |
|---|---|
| eval corpus: 60 invented pages (40 de, 20 en), 50 graded queries (20 de, 20 en, 10 x); an x query's other-language page is graded 3, a same-language twin 2 | `crates/molt-engine/tests/fixtures/wiki_eval/` |
| harness: recall@10, nDCG@10, MRR per query language, each floor pinned just under its measured value; `WIKI_EVAL_VERBOSE=1` lists the misses; `budget_at_two_thousand_pages` asserts the §8 budgets (`--release --include-ignored`) | `crates/molt-engine/src/wiki_index/eval.rs` |
| analysis: German (`german2` ae/oe/ue folding, then stop words, then Snowball with its ß and umlaut folding) and English (stop words, Snowball); 3-4-grams of words of ≥ 4 letters at the word's position | `crates/molt-engine/src/wiki_index/analysis.rs` |
| language: whatlang (allowlist de/en) on PROSE: the title plus the text outside code blocks, tables, HTML and bare URLs, up to 240 bytes. The page gets one language; a section of ≥ 400 bytes gets its own, a shorter one the page's. When title and prose hold fewer than 40 letters the page goes into both analyses | same |
| index: `<f>_de` / `<f>_en` for title, alias, tags, header, headings, body; `title` and `body` stored only (display, snippets); boosts 3/3/2/2/1.5/1, files 1; equal scores by path (path is a fast field); snippet from the better-highlighting analysis | `crates/molt-engine/src/wiki_index/search.rs` |
| query: tantivy syntax, parsed to its AST first. `title:`, `body:`, `alias:`, `header:` (header and tags), `tags:`, `headings:` map to both analyses. The gram field is a separate alternative built from the bare words only (no quoted phrase, no fielded or negated word), weight 0.5; with a `+` part it only scores. A top-level `-` part also excludes from the gram alternative | same |
| page size: the collector's limit is capped by the index size | same |
| B0: `[wiki] agent_search / semantic / model_dir` in `SessionSettings` (`wiki_agent_search`, `wiki_semantic`, `wiki_model_dir`); `patch_settings` sets them, a wholesale save keeps them; `read_session` carries `wiki_search` (switches, index state off/building/ready, pages, bytes); off, the agent options and reads answer `agent search is off: [wiki] agent_search`; the D3 test pins that the switch and the index change no envelope, cap, mirror, workspace file or synced event | `crates/molt-engine/src/configstore.rs`, `session.rs`, `src/tests/wiki_agent_tests.rs` |
| B3: `wiki_search` options `mode` (lexical; semantic/hybrid answer "no model on this seat"), `fields`, `relation`, `lang`, an opaque `cursor` bound to the index revision (`page_cursor`), page ≤ 50; a hit carries `section` (heading path, byte range), `snippets` with match offsets (≤ 3, ≤ 300 bytes, body only), `why` (matched terms per field), `lang`. `wiki_read` / `wiki_read_many` (≤ 50 items) read by heading or byte range under one byte budget (64 KiB default, 384 KiB max), `truncated` when cut. Both keys | `crates/molt-engine/src/wiki_index/detail.rs`, `analysis.rs` (`sections`, `spans`), `proposals.rs`, `crates/molt-mcp/src/lib.rs` |
| B4: Settings > MCP: the switch (acts at once via `patch_settings`) and the index row, EN/DE; the wiki bar already runs the B2 index through the same `WikiSearch` | `crates/molt-ui-window/ui/app.slint`, `crates/molt-ui/src/settings.rs` |
| B9: the MCP log (§11). Recorded at `molt_mcp::dispatch_tool`, the one place every transport's `tools/call` passes; the buffer lives in the engine (`mcp_log.rs`, shared by the handle and the actor) so the GUI and the seat tool `read_mcp_log` read it through one `Command::ReadMcpLog` (incremental: `since_seq`, answering the newer lines, the lines whose bodies went and the oldest line per group), and a handle method, not a `Command`, records it so no client forges a line. Bounds: 500 lines per group; tool name 64 chars, short form 120; arguments and answer 64 KiB each with a cut mark; 16 MiB of bodies in all, oldest bodies first, lines stay. Redaction before storing, in `crates/molt-mcp/src/call_log.rs`: arguments against the tool's schema (rules on declared fields, undeclared names keep no value, open objects are content), answers by the reply's structure except document fields, names only for unknown, refused and unparsable calls, echo scrub raw and JSON-escaped for values of ≥ 8 bytes, URL credentials, `test_wake` command cut to 12 chars, control and bidi characters escaped; the full list is in `docs_archive/security/mcp-security.md`. Schema fields carrying a secret are marked `writeOnly`; a guard test over `properties`, `items`, `oneOf`, `anyOf`, `allOf` and `additionalProperties` fails on a secret-looking name without the marker and on a marker without a rule. The GUI view patches its list in place and keeps the selection and the reader's place | `crates/molt-engine/src/mcp_log.rs`, `crates/molt-mcp/src/call_log.rs`, `crates/molt-ui/src/mcp_log_view.rs` |
| B5: `model2vec-rs` =0.6.0 (`local-only`) + `tokenizers` =0.21.4 (`fancy-regex`), defaults off. The guard reads `cargo metadata --offline --locked` for the default resolution, `embedded-tor`, `ui-testing`, `live-preview` and `--all-features`, and `--all-features` filtered to seven host triples (features only add edges, so that is a superset per host). Over the closure of the two crates (normal + build edges; an edge without kinds is followed and refused) it refuses forbidden features (`esaxx-rs/{default,cpp,cc}`, `tokenizers/{default,onig,esaxx_fast,http,hf-hub,rustls-tls}`, `model2vec-rs/{default,onig,fancy-regex,hf-hub,ureq}`) naming the chain that enabled each, forbidden packages (native toolchains, C libraries, any network crate) and `-sys` crates (`js-sys`/`web-sys` only off-host). The closure is PINNED crate by crate as name, version and source, with build-script, `links`, proc-macro and off-host marks and a reason for each of the first three; 82 crates in every set, 15 more (wasm-only) under `embedded-tor`/all. A crate entering or leaving, a version or source change or a mark mismatch is red, naming old -> new; every crate needs a crates.io checksum in Cargo.lock. Each pinned crate's packaged sources are scanned for `std::net`/socket types, `#[link(`, foreign `extern` blocks, `asm!`, `Command::new`, link flags in build scripts (code, outside comments and the top-level `tests`/`benches`/`examples`) and shipped `.c .cc .cpp .cxx .h .hpp .s .asm .a .o .obj .lib .so .dylib .dll` files (everywhere), each hit against a per-crate allowlist with a reason, stale allows red too. Synthetic graphs and a planted tree pin that every rule fires | `Cargo.toml`, `crates/molt-engine/tests/embedding_c_free_guard.rs` |
| B6 engine/MCP: the folder check off the actor (sizes first, the bytes hashed are the bytes loaded, `quantize_int8`), states `none / checking / loading / ready / failed` + reason in `read_session` `wiki_search.model`; section vectors (the lexical side's header sections) as a RAM cache, built off the actor on the first meaning read (`index_building: true` meanwhile); at the next meaning read after applied patches, up to 16 changed pages are re-embedded on the actor over the fold cache (no tree copy), more are rebuilt off the actor (`index_building: true` again); a check's or build's result is parked only if no newer one is, and an older one taken is dropped, never installed; a non-patch Memory entry (a folded cut) drops the vectors and bumps their generation, so a build under way for the earlier tree is not installed; `mode` `semantic` (cosine, page = best section) or `hybrid` (RRF k = 60 over the top 100 of each side, ties by path); filters (tags, type, folder, props, relation) narrow both sides first, `fields`/`lang` only the word side; a meaning-only hit carries its section and `why.semantic_rank`. Refusals: `no model on this seat`, `meaning search is off: [wiki] semantic`. `wiki_models` (seat). Internal `NetWikiModel`, `NetWikiVectorsReady`. Naming `wiki_model_dir` in `patch_settings` re-checks, so does a hand edit of `[wiki] model_dir` (reload), clearing it drops the model; a relative folder is refused (`not an absolute path`); a file is read only up to its size at open, a non-regular file is refused; every mode checks the query's shape (1 KiB, depth 8); a shared `support_dump` carries no settings and of `wiki_search` only the index state, pages and bytes; a chosen folder is checked at start | `crates/molt-engine/src/wiki_index/semantic.rs`, `src/wiki_meaning.rs`, `proposals.rs`, `crates/molt-mcp/src/lib.rs` |
| B6 GUI: the bar sends `mode` `hybrid` only while the agent switch is on, the model `ready` and Meaning on (else today's command, no options); its placeholder then reads "Search the wiki by words and meaning"; a hit no word matched (`why.semantic_rank` set, `why.terms` empty) carries "by meaning - <heading path>"; a meaning read answering `index_building` is asked again (0.25 s doubling to 4 s, five times); a meaning refusal falls back to the word search | `crates/molt-ui/src/wiki_bridge.rs` (`search_command`, `hit_row`, `run_search`, `land_search`), `crates/molt-ui-window/ui/surfaces.slint` |
| B7: Settings > MCP, below the index row: the Meaning check (enabled with the agent switch on and a ready model, or while on), the state line (§6 strings, the engine's EN reason mapped, file and hash kept as data), What is this? / Hide; expanded: the four lines, "Models that work" rendered from `wiki_models` (the first listed marked recommended; size = the largest version of each file, rounded up to MB), Copy address / Copy hash (full SHA-256), the four steps with Choose folder (a dialog: typed or pasted path, Browse optional, `patch_settings { wiki_model_dir }`), the cost line of the ready or else the first model. README "Meaning search" | `crates/molt-ui-window/ui/app.slint`, `crates/molt-ui/src/settings.rs`, `crates/molt-ui/src/actions/settings.rs`, `crates/molt-ui/src/i18n.rs`, `README.md` |
| B8 GUI tests: the bar unchanged without switch, model or Meaning; a meaning hit marked; the bar over a real engine without a model; a chosen folder reaching the engine and its failures (missing, wrong hash, unreadable) rendering EN/DE; checking / ready from the session view (the engine's test model is a `cfg(test)` pin, out of reach of molt-ui); the explainer listing what `WikiModels` returns, copying, opening and closing in EN/DE; the typed folder path; the check's enabling | `crates/molt-ui/src/tests/gui/meaning_search.rs` |
| B8 engine/MCP tests: older client shape (`an_older_client_without_mode_sees_today_s_shape`), read key sees no model or settings, meaning adds only `wiki_models` (seat) to the tool list, no socket during a refused folder's check (`wiki_meaning_no_outbound.rs`; the real-model load too, ignored) nor during the fixture model's real off-actor load and a meaning search (`loading_a_model_and_searching_by_meaning_opens_no_socket`, alone in a child process; the closure pin is the proof, this the supplement), the D3 test extended with a model folder and a hybrid search. Eval with the real model (ignored, `MOLT_WIKI_MODEL_DIR`): lexical 0.825 / 0.297 exactly, hybrid 0.897 / 0.588, semantic 0.888 / 0.700, int8 equal to f32, both tokenizer versions equal | `src/tests/wiki_meaning_tests.rs`, `src/tests/wiki_agent_tests.rs`, `src/wiki_index/eval.rs`, `crates/molt-mcp/src/lib.rs` |

Each text is indexed in ONE language's fields, not both. The query is
analysed both ways, so it meets every page in that page's own analysis.
At 2,000 pages that is 1.25× the pre-B2 index in RAM, against the 2-2.5×
§3 estimated for two copies.

Measured on the eval corpus:

| | before B2 | after B2 |
|---|---|---|
| nDCG@10 all / de / en / x | 0.773 / 0.811 / 0.981 / 0.279 | 0.825 / 0.923 / 0.990 / 0.297 |
| recall@10 all / x | 0.757 / - | 0.870 / 0.433 |
| MRR all / x | 0.910 / - | 0.955 / 0.900 |
| index bytes (60 pages) | 89,791 | 117,446 (1.31×) |

Budget at 2,000 pages (the corpus copied, release build, best of three):

| | pre-B2 index | B2 | budget |
|---|---|---|---|
| index RAM | 1.82 MB | 2.29 MB (1.25×) | ≤ 3× |
| first build | 39 ms | 90 ms (2.3×) | ≤ 3×, ≤ 10 s |
| query p95 | - | 1.5 ms | ≤ 50 ms |

Language detection is most of the build: on every section it measured
5× the pre-B2 build, so a section under 400 bytes takes its page's
language. The n-gram field was not the cost.

Known miss: Snowball conflates `Müller` and `Müll` (both stem to `mull`).

Spikes:
- `charabia` 0.10 German segmentation: LEAVE. Its 31,268-word dictionary is a copy of `uschindler/german-decompounder` `dictionary-de.txt` with no licence beside it in the crate, and the crate pulls `csv`, `irg-kvariants`, `unicode-normalization` and more even without default features. Revisit only with the dictionary's licence settled.
- Deleted documents: `update` deletes and re-adds; the stale document stays in tantivy's BM25 statistics until its segment merges, and a merge runs in the background. A seat's scores therefore follow its edit history and can shift after a merge. Accepted: results need not be identical across seats, and equal scores rank by path.

## 13. The semantic gate (2026-12-12)

### 13.1 The gate and the decision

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
- the model is quantised to 8 bit on load (§13.2: 126 MB instead of 314 MB,
  metrics identical);
- every published `tokenizer.json` of a pinned model is accepted (the
  publisher re-issued it on 2026-11-28 with the same vocabulary), so the
  pin is a list of hashes per file.

The user decided at the gate with the numbers. B5 runs before the gate:
the hybrid numbers need the model loaded.

### 13.2 Spike B5 and the gate numbers (2026-12-12)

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

| file | bytes | sha256 | vs §4 |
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

The owner decided (a) (§13.1).
