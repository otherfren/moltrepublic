# Wiki ontology schema: `ontology.yaml` (issue 21)

**Status: EXECUTED (2026-12-13): O1-O8 built (§9). The shipping spec is
`docs_archive/wiki/ontology_schema.md`. Q1-Q4 (§11) built as
recommended. Kept for the decisions D1-D5 (owner, 2026-12-12) and the
reasoning; file:line references describe master `6fd58876`.**
Every wiki carries a machine-readable schema at its root. `wiki_health`
validates against it; `wiki_edit` warns, never refuses. Issue 21 defines
format version 1; this plan maps it onto the engine as it is.

## 0. Decisions (owner, 2026-12-12)

| # | decision | consequence here |
|---|---|---|
| D1 | `ontology.yaml` is a real file in the wiki root, changed by proposal and vote like any page | no reserved page, no fenced block; index, graph and search skip it; the GUI shows it as text |
| D2 | `wiki_edit` on a violation: warn, never refuse | new warning code `schema`, outside the `allow_warnings` hold, like `relay_cap` |
| D3 | existing wikis: derive a draft from usage, propose it as a normal proposal, a seat sharpens it | one derivation, valid against its own wiki by construction (§6) |
| D4 | new wiki: first proposal, founding untouched | no genesis/roster/checkpoint change; an empty wiki reports `missing`; one call proposes the template |
| D5 | ships in v0.1.11 | build order §9 |

What D1-D4 override in issue 21: criterion 5 ("created with") becomes
"one call after founding" (D4); criterion 6 ("derived from the prose
ontology") becomes "derived from usage" (D3). "The prose page must not
contradict it" stays a human review duty; nothing checks prose.

What they override in the archive: `docs_archive/memory/wiki_semantic_gaps.md`
decision 2 (2026-09-05, "no reserved vocabulary ... not `transitive`") is
superseded for this one file and its format vocabulary. Its other half
stands and is what D2 keeps: no republic-level enforcement; §4 there
already named "a read tool that REPORTS violations ... governs nothing".

## 1. What exists (master `6fd58876`, read 2026-12-13)

| piece | where | non-Markdown path today |
|---|---|---|
| fold | `crates/molt-core/src/wiki_fold.rs:217-228` (`valid_path`), `:297-359` (`apply_patch`) | **works**: any relative path, no extension rule |
| wiki commitment (checkpoint-v9) | `wiki_fold.rs:424-433` (`molt-wiki-base-v1`, length-prefixed path+content), `crates/molt-engine/src/chain/wiki_base.rs` | **works**: path-agnostic bytes |
| `wiki_edit` ops | `crates/molt-engine/src/proposals.rs:3954-4061` (`fold_wiki_edit`), `valid_path` only | **works** for create/content/replace/rename/delete; `set_props`/`add_relation` would write a front matter into YAML (harmless, the author's choice) |
| header check on propose | `proposals.rs:1095-1128` (`wiki_patch_check`) | **mishandled**: a YAML file opening with `---` and holding a later `---`/`...` line parses as front matter; a nested mapping then warns `header`, which REFUSES in `wiki_edit` (`:3598-3619`) |
| link graph | `crates/molt-engine/src/wiki_index/graph.rs:218-282` (build, `reparse` over every tree entry) | **mishandled**: the file becomes a document, listed by `wiki_health` as an orphan (`:448-454`), resolvable as `[[ontology.yaml]]` (`:30-38`) |
| full-text index | `wiki_index/search.rs:181-207` (every entry `write`n) | **mishandled**: the YAML is searchable body text |
| meaning search | `wiki_index/semantic.rs:270-287` (`Vectors::build/update` over every entry) | **mishandled**: YAML chunks get embedded |
| `wiki_list` | `proposals.rs:2545-2594`, title `:2584` via `front_matter::title` (`front_matter.rs:51-77`) | **mishandled**: the first YAML comment line (`# ...`) becomes the title |
| `wiki_get` / `wiki_read` | `proposals.rs:2598-2634` | **works**: raw content, `props: null` |
| `wiki_props` | `proposals.rs:2884-2922`, inventory `graph.rs:344-354` | unaffected once the graph skips the file |
| `wiki_health` | `proposals.rs:3305-3397`, reply `crates/molt-core/src/lib.rs:8190-8240` | no schema finding exists |
| export | `crates/molt-engine/src/session.rs:2539-2602`, `crates/molt-engine/src/wiki_export.rs:156-201` (loop `:171-183`, no path filter) | **works**: lands at `<dest>/wiki/ontology.yaml`; the proof verifier compares the whole tree |
| GUI tree | `crates/molt-ui/src/wiki_bridge.rs:2210-2232` (paths from `WikiList`) | **works**: listed |
| GUI preview/infobox/links | `crates/molt-ui/src/wiki.rs:1816` (`parse_blocks`), `:1886`, `:1935` | **mishandled**: `# comment` renders as a heading, `- x` as a list |
| GUI rename | `wiki.rs:1550-1560` appends `.md` | a human cannot create the file by renaming; the engine op is the way in (§7) |
| GUI propose | `wiki_bridge.rs:2046-2072` sends `Command::Propose` with a `wiki_patch` | **mishandled once `schema` warnings exist**: every non-`relay_cap` warning shows the "bad header" toast (`:2058-2062`) |
| MCP | `crates/molt-mcp/src/lib.rs:2204-2209` (`wiki_props`), `:2394-2407` (`wiki_health`), `:2428` (`wiki_edit`); read scope `:405-416` | text only |

**Consensus: nothing changes.** The fold, the patch payload
(`{"op":"wiki_patch"}`), `wiki_base_canonical_bytes`, checkpoint-v9 and
`verify_chain` never look at an extension, and the file travels as one
more tree entry. Every change in this plan is a local read (graph, index,
health, GUI) or a proposal-time warning that never enters a block. No
byte layout, no `ChainChange`, no roster or genesis field is touched.

## 2. File, path and parser

- Path: exactly `ontology.yaml` at the root, case-exact. `sub/ontology.yaml`
  or `ontology.yml` stay ordinary entries (today's behaviour).
- One constant, `wiki_index::ontology::PATH`, re-exported as
  `molt_engine::ONTOLOGY_PATH` (molt-ui already imports
  `molt_engine::link_target`, `wiki_bridge.rs:2260`).
- Parser verdict: **`yaml-rust2` 0.12 EVENT parser**, already a workspace
  dependency for the front matter (`Cargo.toml:187-190`), pure Rust, no new
  crate. Driven like `front_matter::parse` (`front_matter.rs:136-239`),
  never `YamlLoader`:
  - size cap 64 KiB, checked before parsing (= `MAX_HEADER_BYTES`,
    `front_matter.rs:10`); the issue's example is ~1.4 KiB;
  - `Event::Alias` and any non-zero anchor id or tag refuse, so there is
    no alias expansion and no billion-laughs;
  - nesting depth ≤ 4 enforced on events (top → section → entry →
    field list); the scanner itself caps flow nesting at 255
    (`flow_level: u8`, yaml-rust2 `src/scanner.rs:376,1456-1462`);
  - counts: ≤ 1024 types, ≤ 1024 predicates, ≤ 1024 items per list;
  - duplicate keys refuse; one document per stream.
  - Rejected: `serde_yaml` (archived upstream), `serde_yml`, `saphyr`
    (a second YAML stack for no gain).
- Names: predicate and property names must pass `front_matter::key_ok`
  (`front_matter.rs:92-97`), because they ARE header keys / inline
  predicates (`graph.rs:772-779` applies the same rule). Type names and
  enum values are any non-empty scalar ≤ 64 chars (plain or quoted:
  `type: Künstler` is legal in a header).
- Scalars compare as `graph::scalar_strings` renders them
  (`graph.rs:617-640`): `year: 2019` matches enum item `2019`.

Parse result, one of:

| state | when | validation |
|---|---|---|
| `missing` | no `ontology.yaml` in the tree | none |
| `unparsable` | over a bound, bad YAML, wrong shape, missing `version`, a name failing its rule, `from`/`to`/`except` naming an undeclared type, `enums` naming no declared key (a `required` key declares itself) | none; `error` names the first fault |
| `unknown_version` | `version` is an integer ≠ 1 | none, refused; `error` = `version 2: this build reads 1` |
| `ok` | otherwise | runs (§3) |

Unknown keys (top level or inside an entry): see Q4. Recommended:
ignored, each reported once as a `note`.

## 3. Validation rules

A **page** is every tree entry except `ontology.yaml`. Declared header
keys of a page of type `t` = keys of `required` ∪ `properties` ∪
`types.t.properties` ∪ keys of `predicates` ∪ `{type}` (`type` is the
schema's own selector, implicitly declared).

| kind (`wiki_health`) | issue 21 | rule over the graph | source in graph |
|---|---|---|---|
| `undeclared_type` | undeclared type | page's `type` not in `types` | `DocMeta.kind` `graph.rs:180-191` |
| `undeclared_predicate` | undeclared predicate | edge predicate not in `predicates`; once per (page, predicate), header key and inline `[[p::X]]` are one claim (as `graph.rs:269-280`) | raw edges incl. dangling, `graph.rs:247-262` |
| `undeclared_key` | undeclared front matter key | header key not declared and not counted as `undeclared_predicate` | NEW per-doc header key list |
| `missing_required` | missing required key | key in `required` absent, unless `t` is in its `except`; a header outside the subset counts once per page, detail `header unreadable` | NEW per-doc header key list |
| `invalid_enum` | invalid enum value | a scalar of an `enums` key not in its list | NEW per-doc header values |
| `endpoint_type` | `from`/`to`/`same_type` violation | resolved edge under declared `p`: source type ∉ `from`, target type ∉ `to`, or `same_type` and types differ | `graph.out` `:208-211` + `DocMeta.kind` |

No cascades: an untyped page or one of an undeclared type skips the
per-type key check and every `endpoint_type` check it is an end of; a
dangling edge skips `endpoint_type`. Each fault is counted once, under
the kind that names its cause.

Known consequence, unchanged: `[[std::vector]]` in prose is a typed link
(`graph.rs:758-760`) and will show as `undeclared_predicate std`.

Graph change: `reparse` keeps, per document, its header keys and their
scalar values separately from `props` (which mixes inline predicates in,
`graph.rs:263-281`). The inventory and `wiki_props` are unchanged.

### Flags: who consumes them

| field | engine | external consumer |
|---|---|---|
| `version` | refuses ≠ 1 | MUST refuse unknown |
| `required` + `except`, `types`, `properties`, `types.t.properties`, `enums` | validation | validation, labels |
| `predicates.from/to/same_type` | validation | validation |
| `types.t.folder` | not validated (Q2) | placement hint |
| `symmetric`, `transitive` | nothing (`wiki_neighbors transitive` already walks any predicate) | dedup / closure |
| `navigation` | nothing (Q3) | exclude from content graph |
| `locator` | nothing | edge text after the link |
| `plain_link` | nothing; must not name a declared predicate (else `unparsable`) | label for untyped links |
| `link_keys` | nothing; resolver order fixed (Q1) | resolution order |

No inference beyond this table; no RDF.

## 4. Where it runs, caching

- Parse: on the actor, at most once per `(applied_epoch, wiki_rev)`;
  ≤ 64 KiB, microseconds. Cached as `State.ontology`.
- Validation: on the actor inside `cmd_wiki_health`, over the held graph,
  O(pages + edges), the same class as `orphans`, `props_by_type` and
  `direction_outliers`, which already run there (`proposals.rs:3335-3340`).
  Cached per `(applied_epoch, wiki_rev)` with totals and each kind's list
  capped at 500 (the largest `limit`). The off-actor build
  (`proposals.rs:4098-4135`) stays graph + search only; if a measurement
  on a 10^4-page fixture exceeds 50 ms, the validation moves into it.
- Invalidation: by key, no hook. `note_wiki_change` (`:2834-2852`) needs
  nothing new.

## 5. Surfaces

### 5.1 `wiki_health`: additive `schema`

`Reply::WikiHealth` gains `#[serde(default)] schema: WikiSchemaHealth`
(molt-core, next to `WikiTypeProps`, `lib.rs:9137`):

| field | meaning |
|---|---|
| `state` | `ok` · `missing` · `unparsable` · `unknown_version` (`""` from an older engine) |
| `error` | the parse fault or the version seen, else empty |
| `notes` | ignored unknown schema keys (Q4) |
| `violations_total` | sum over kinds |
| `kinds` | `[{kind, total, items: [{path, detail}]}]`, the six kinds of §3 in fixed order, each list capped by `limit` |

`detail` is one fact: `type person`, `predicate likes`, `key born`,
`status: drafty`, `held_by -> people/x.md (work)` (the target and its
type; the source is the page). Items come path-ordered. While `index_building`, `schema.state` is still
reported (the parse needs no graph), `kinds` empty.
Read key: `wiki_health` is already `Scope::Read`; the schema holds no
secret. No tool-list change.

### 5.2 `wiki_edit` and `propose`: warning `schema`, never a refusal

- New code `WARN_SCHEMA = "schema"` (`proposals.rs:5411-5424`). Computed in
  `propose_payload` beside `wiki_patch_check` (`:936-937`), so the GUI's
  `Command::Propose` path gets it too.
- `cmd_wiki_edit` keeps it OUT of `held` (`:3598-3619`) and reports the
  list it computed itself (`dry_run` and the real path alike), rather than
  filtering the propose reply by prefix: a header warning of a page named
  `schema` would read `schema: ...` too.
  `allow_warnings` naming it is accepted and changes nothing.
- What is checked: the schema as the edit LEAVES it (after-tree if
  `ontology.yaml` is touched, else the cached one), against the touched
  pages: keys, required, enums, type, predicates; `endpoint_type` for
  their out-edges when the graph is held (skipped otherwise, like
  `name_collision`, `:3576-3583`).
- The edit touches the schema: `schema: ontology.yaml: <error>` when it
  no longer parses, `schema: ontology.yaml removed` on delete/rename, else
  `schema: N violations under the new schema` over the whole wiki (graph
  held only).
- No schema in the tree: no `schema` warning (health says `missing`).
- Format: one line per fault, `schema: <path>: <kind> <detail>` (e.g.
  `schema: people/b.md: undeclared_type type robot`), at most 10, then
  `schema: +N more`.
- Header check fix: `wiki_patch_check` skips `ontology.yaml` (§1 row 4).

### 5.3 The propose action: a `wiki_edit` op, not a new Command

`WikiEdit::Schema {}` (`{"op": "schema"}`, molt-core `lib.rs:9231-9233`):
creates `ontology.yaml` from the derivation (§6); an empty wiki gets the
template. Refuses when the file exists (`already exists`, like `create`)
and when combined with other edits (`schema is a vote of its own`).
Needs the graph: joins the `AddRelation` gate (`proposals.rs:3517-3527`).

Why an op: it inherits `dry_run`/`with_patch` (the draft is readable
before proposing), `supersedes`, the warning pipeline and the open-path
check; no new `Command`, so `tools()`, `INTERNAL` (`lib.rs:3764`) and the
co-equality test stay as they are; the GUI and an agent issue the same
`Command::WikiEdit`. Rejected: a `wiki_schema_propose` Command (a second
copy of all of that) and a read-only draft tool (D3/D4 ask for one call
that proposes).

### 5.4 GUI

| where | what |
|---|---|
| `MemoryPane`, a strip between toolbar and search field (`crates/molt-ui-window/ui/surfaces.slint:1590-1621`) | `missing`: text + button "Propose schema"; `unparsable`/`unknown_version`: error tone + the one-line reason; `ok` with violations: `N schema violations`, click opens a list modal (kind · path · detail, path opens the page, capped 50); `ok` clean: hidden |
| data | `wire_wiki_index` `on_base_changed` (`wiki_bridge.rs:2210`) adds one `WikiHealth { limit: 50 }` after the list pass |
| button | `Command::WikiEdit { edits: [Schema] }`; success toast `toast_proposed`, error toast with the engine's reason |
| propose toast | `wiki_bridge.rs:2058-2062`: `schema:` warnings get their own toast, `header` stays as is |
| document view | `wiki.rs` `preview`/`infobox`/`links` (`:1816`, `:1886`, `:1935`): `ontology.yaml` renders as ONE code block, no infobox rows, no links; the raw editor edits it as text |
| rename/move | the schema row cannot be renamed or moved in the GUI (the `.md` append would make `ontology.yaml.md`) |

Strings (`crates/molt-ui/src/i18n.rs`, EN / DE, plain `-`, no em dash):

| key | EN | DE |
|---|---|---|
| `mem_schema_missing` | No ontology.yaml | Keine ontology.yaml |
| `mem_schema_propose` | Propose schema | Schema vorschlagen |
| `mem_schema_bad` | ontology.yaml unreadable | ontology.yaml unlesbar |
| `mem_schema_version` | ontology.yaml: unknown version | ontology.yaml: unbekannte Version |
| `mem_schema_violations` | {n} schema violations | {n} Schemaverstöße |
| `toast_proposed_schema` | Proposed - schema violations | Vorgeschlagen - Schemaverstöße |
| `mem_schema_kind_*` (6) | undeclared type · undeclared relation · undeclared key · required key missing · value not allowed · wrong type at edge end | Typ nicht deklariert · Relation nicht deklariert · Schlüssel nicht deklariert · Pflichtschlüssel fehlt · Wert nicht erlaubt · falscher Typ am Kantenende |

## 6. Derivation and template

`wiki_index::ontology::derive(&WikiGraph) -> String`, deterministic
(sorted maps, fixed section order, `front_matter::yaml_quote` for type
names needing quotes). Inputs: the graph's docs, header keys, raw edges.
The inventory is the same data seen per key; `wiki_props` stays the
descriptive view ("as used"), `ontology.yaml` the declared one ("as
agreed"), and the draft is the bridge between them.

| section | derived as | why it validates |
|---|---|---|
| `version` | `1` | |
| `required` | keys carried by EVERY page; no `except` | true for all pages |
| `types` | every `type` value in use; `folder` only when all its pages share one folder; `properties` = scalar keys used only by pages of that one type | each use allowed |
| `properties` | `title`, `aliases`, `tags` (the keys the engine reads) first, then the scalar keys used on an untyped page or by pages of more than one type, sorted | each use allowed |
| `predicates` | every predicate in use (header link keys + inline); `from`/`to` = observed type sets when every resolved end is typed, else omitted | observed ⊆ declared |
| `enums` | none | no guess at closed value sets |
| `plain_link` | `links_to`; omitted when the wiki uses `links_to` as a predicate | the file stays parsable |
| `link_keys` | `[stem, alias, title]`, the engine's order (`graph.rs:57-72`) | |
| flags | none (`symmetric`, `transitive`, `navigation`, `locator`, `same_type`) | no inference |

A key carrying links on some pages and scalars on others is a predicate
(declared keys include predicates, so its scalar uses validate). A
required key is not repeated under `properties`. A `type` value no
schema can name (empty, over 64 characters, a control character) is
skipped; its pages report `undeclared_type`. Names YAML would read as
something else (`true`, `null`, a non-key) are double-quoted.

**Pinned: `validate(parse(derive(g)), g)` has zero violations** for every
fixture, header-less linked pages shaped like the GUI sample wiki
(`wiki.rs:788-801`, which the engine cannot import) and a generated tree.

Template (empty wiki = derivation over no pages, plus the keys the engine
itself reads):

```yaml
version: 1
required: []
types: {}
properties: [title, aliases, tags]
enums: {}
predicates: {}
plain_link: links_to
link_keys: [stem, alias, title]
```

## 7. Comments and docs that become wrong

| where | today | becomes |
|---|---|---|
| `graph.rs:203-207` | "a VIEW, never a registry ... (decision 4, the ontology is content)" | the inventory is usage; the declared schema is `ontology.yaml` (itself content, voted); neither refuses a page |
| `proposals.rs:2884-2886` | "the reason the ontology can stay content instead of becoming a schema" | usage; the schema it is compared against is `ontology.yaml` |
| `wiki_bridge.rs:2238-2239` | "the ontology is content, not a schema" | "usage, not the declared schema" |
| `wiki.rs:405-407` | "The ontology is content: what the members already say outranks anything this program ships with" | still true (the schema is members' content); add: declared predicates come from `ontology.yaml` |
| `crates/molt-core/src/lib.rs:5584-5586` | "A view, never a registry" | keep, add the pointer to `ontology.yaml` |
| MCP `wiki_props` (`lib.rs:2207`) | "without a schema. It governs nothing; the ontology is content." | "Usage. The declared schema is ontology.yaml; wiki_health checks against it." |
| MCP `wiki_health`, `wiki_edit` | | `schema` field; op `schema`; code `schema` never refuses |
| `docs_archive/memory/wiki_semantic_gaps.md` status | | decision 2 superseded for `ontology.yaml` by the new spec (§7) |
| `docs_archive/memory/knowledge_base_scale.md` §4.11 | | pointer to the schema finding |
| wake skill EN `crates/molt-mcp/src/wake_skill.md:139`, DE `crates/molt-ui/src/wake_skill_de.md:139` | "wiki_get, for example ontology.md" | also `ontology.yaml`; tool lists unchanged |

New consumer spec (criterion 7): `docs_archive/wiki/ontology_schema` (new, `.md`),
status SPEC of shipping behaviour: format v1, every field, the
semantics, `version` and "unknown version: refuse", unknown keys (Q4),
the engine's resolution order, what the engine validates. README: a
short "Ontology schema" section linking it.

## 8. Tests (red first, invented fixtures only)

| test | where | pins |
|---|---|---|
| parse the issue's example: every field read as written (its `types` list is abbreviated in the issue: `topic`, `principle`, `argument`, `school` are added so `from`/`to`/`except` name declared types) | `wiki_index/ontology.rs` mod tests | format v1 |
| bounds: > 64 KiB, alias, anchor, tag, depth 5, duplicate key, 2 documents, 1025 types, bad predicate name → `unparsable` with reason | same | input safety |
| `version: 2` → `unknown_version`, no findings; no `version` → `unparsable` | same | criterion 7 |
| `from` naming an undeclared type, `plain_link` = a predicate → `unparsable` | same | schema consistency |
| one fixture per kind, plus no-cascade cases (untyped, undeclared type, dangling, unreadable header) and header+inline = one claim | same + `graph.rs` tests | criterion 3 |
| graph, search, vectors, orphans, `wiki_props` ignore `ontology.yaml`; `wiki_list` lists it with `title: null` | `graph.rs`, `search.rs`, `semantic.rs` tests; `crates/molt-engine/tests/wiki_query.rs` | D1 |
| a fold over a create of `ontology.yaml` applies; commitment bytes = a plain entry | `wiki_fold.rs` tests | no consensus change |
| export holds `wiki/ontology.yaml`; proof verifies | `crates/molt-engine/tests/wiki_export.rs` | criterion 1 |
| `wiki_health`: empty wiki → `missing`; bad file → `unparsable`; v2 → `unknown_version`; violations counted and capped by `limit` | `crates/molt-engine/tests/wiki_maintenance.rs` | criteria 3, 4 |
| `wiki_edit` with a violation: proposal minted, `schema:` warning in reply, no `allow_warnings` needed; `dry_run` shows it; no schema → no warning; a schema-breaking edit warns | `crates/molt-engine/tests/wiki_edit.rs` | D2 |
| `ontology.yaml` with `---`...`...` gets no `header` warning | same | §1 row 4 |
| `{op: schema}`: derives, proposes, refuses when present and when combined | same | D3, D4 |
| derive → parse → validate = 0 over fixtures, sample wiki, generated tree | `ontology.rs` tests | D3 by construction |
| proposal path: a `ontology.yaml` change goes through vote like a page | `wiki_edit.rs` (applied after threshold) | criterion 2 |
| MCP: read key's `wiki_health` carries `schema`; `wiki_edit` schema lists op `schema` | `crates/molt-mcp/src/lib.rs` tests | surfaces |
| GUI: strip per state, button issues the op, list modal opens a page, schema doc renders as one code block, schema toast | `crates/molt-ui/src/tests/gui/wiki.rs` (live-preview chain), `wiki.rs` unit tests | §5.4 |

## 9. Steps (each one commit, green, on master)

| # | step | crates | tests |
|---|---|---|---|
| O1 | `wiki_index/ontology.rs`: types, bounded event parser, states | molt-engine | parse, bounds, version |
| O2 | skip `ontology.yaml` in graph/search/vectors, `wiki_list` title, header check; fold + export pins | molt-engine | ignore, fold, export |
| O3 | graph keeps header keys/values; `ontology::validate` | molt-engine | per kind, no cascade |
| O4 | `WikiSchemaHealth` in `Reply::WikiHealth`, cache, MCP description; comment fixes of §7 | molt-core, molt-engine, molt-mcp | health states, read key |
| O5 | `derive` + `WikiEdit::Schema`; template | molt-core, molt-engine, molt-mcp | zero-violation pin, op |
| O6 | `schema` warning in `propose_payload` + `wiki_edit` | molt-engine, molt-mcp | warn-not-refuse |
| O7 | GUI strip, modal, button, toast, schema doc as text, strings | molt-ui, molt-ui-window | GUI suite (live-preview), `dev-ui.sh build` |
| O8 | the spec (§7), README, wake skills, archive status notes, this plan to the archive as EXECUTED; `scripts/check-doc-refs.py` | docs | doc refs |

Per change-set: per-crate `cargo clippy --all-targets`; O7 runs the
live-preview chain only; the full window build is the v0.1.11 release
build (`.slint` changed).

Not in scope: inference beyond the flag table; RDF/OWL or vocabulary
mappings; honouring `link_keys` or `navigation` in the engine's graph;
folder enforcement; prose-vs-schema checks; schema-aware relation
picker in the GUI (`wiki.rs:405-411`); a schema at founding; any
refusal by schema.

## 10. Risks

- A large non-conforming wiki gets long warning tails on every edit:
  capped at 10 lines + count.
- Two seats on different heights report different counts: health is
  local truth already (`head`/`base` in the reply, R10).
- A derived draft on a wiki with many untyped pages has wide
  `properties`: intended, a seat sharpens it (D3).

## 11. Open questions (owner)

| # | question | recommendation |
|---|---|---|
| Q1 | `link_keys`: the engine resolves path → stem/basename → alias → title (`graph.rs:57-72`); the issue's example says `[title, alias, stem]`. Should the engine honour the declared order? | No for v0.1.11: resolver fixed, derived/template files declare the engine's order `[stem, alias, title]`, the spec says so. Honouring it changes `wiki_resolve` and `add_relation` binding per wiki; a later step if wanted. |
| Q2 | `types.t.folder`: is a page of type `t` outside its folder a violation? Criterion 3 does not list it. | Hint only, not validated; a seventh kind can follow if wanted. |
| Q3 | `navigation`: should the engine drop navigation edges from orphans, direction outliers, neighbours? | No: external only in v0.1.11; no hygiene number moves on a schema edit. |
| Q4 | Unknown keys in the schema (e.g. a later `mappings:` section, which the issue's non-goals foresee): refuse or ignore? | Ignore and report as `notes`; bump `version` only when a known field changes meaning. Refusing would force v2 for every additive field, and every v1 consumer refuses v2. |
