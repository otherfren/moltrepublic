# The wiki's declared schema: `ontology.yaml`, format version 1

**Status: SPEC of shipping behaviour (v0.1.11, 2026-12-13; flags reported
since issue 23, 2026-12-16).** The plan it came from is
`docs_archive/wiki/wiki_ontology_schema_plan.md` (EXECUTED).
Code: `crates/molt-engine/src/wiki_index/ontology.rs`.

Every wiki may carry one machine-readable schema at its root. The engine
reads it, `wiki_health` reports the wiki against it, a proposal is warned
about it. Nothing is ever refused because of it. This document is for any
consumer of the file: an agent, an export reader, another client.

## 1. The file

- Path: exactly `ontology.yaml` at the wiki root, case-exact.
  `sub/ontology.yaml` or `ontology.yml` are ordinary entries.
- It is wiki content: created, changed and deleted by proposal and vote
  like any page. The fold, the wiki commitment (checkpoint-v9) and the
  chain treat it as one more tree entry; no byte layout knows it.
- It is never a page: the link graph, the full-text index, the meaning
  search, orphans and `wiki_props` skip it. `wiki_list` lists it with
  `title: null`; `wiki_get` returns its raw text; an export carries it
  at `<dest>/wiki/ontology.yaml`, byte for byte.
- The GUI renders it as one code block, offers no tag or link writes on
  it, and keeps its path (no rename, no move).

## 2. Format

One YAML document holding one mapping. Example:

```yaml
version: 1
required:
  - title
  - key: status
    except: [stub]
types:
  person: {folder: people, properties: [born]}
  stub: {}
properties: [title, aliases, tags, status]
enums:
  status: [draft, agreed]
predicates:
  knows: {from: [person], to: [person], symmetric: true}
  part_of: {transitive: true}
plain_link: links_to
link_keys: [stem, alias, title]
```

| field | shape | meaning |
|---|---|---|
| `version` | integer, required | the format; this build reads `1` |
| `required` | list of `key` or `{key, except: [type]}` | header keys every page carries, except pages of the listed types |
| `types` | mapping `name -> {folder, properties}` | the `type` values pages may carry; `properties` = keys only that type may use |
| `properties` | list of keys | header keys any page may carry |
| `enums` | mapping `key -> [value]` | the values a key may take |
| `predicates` | mapping `name -> {from, to, same_type, symmetric, transitive, navigation, locator, text}` | the relations pages may assert; `from`/`to` list types, absent = any |
| `plain_link` | key | the name an untyped `[[link]]` stands for |
| `link_keys` | list | the order a link name resolves in |

Null for a list or mapping is empty. Flags are `true`/`false`; an absent
flag key is undecided, `false` is declared.

| flag | meaning for a consumer |
|---|---|
| `same_type` | source and target page have the same `type` |
| `symmetric` | no canonical direction; a pair written on both pages is one edge |
| `transitive` | closure may be computed over it |
| `navigation` | not part of the content graph |
| `locator` | the edge carries the text after the link on the same line |
| `text` | plain text is allowed as its value |

**No flags declared**: at least one predicate and none carries any flag
key. A wiki that needs no flags says so with an explicit `false`.

Names:

- Keys (`required`, `properties`, `types.t.properties`, `enums`,
  `predicates`, `plain_link`): `[A-Za-z_][A-Za-z0-9_-]{0,63}`, the rule a
  page header key follows.
- Type names and enum values: any scalar of 1 to 64 characters, plain
  or quoted. A page's scalar compares as text: `year: 2019` matches the
  enum item `2019`.
- The selector `type` is declared implicitly.

## 3. Reading it

The result is one of four states.

| state | when | validation |
|---|---|---|
| `missing` | no `ontology.yaml` in the tree | none |
| `unparsable` | a bound, bad YAML, wrong shape, no `version`, a name failing its rule, an inconsistency (below) | none; `error` names the first fault |
| `unknown_version` | `version` is an integer other than 1 | none; `error` = `version N: this build reads 1` |
| `ok` | otherwise | runs (§4) |

**A consumer MUST refuse a version it does not know.** The version is read
before the shape, so a later format may look like anything.

Bounds: at most 64 KiB; aliases, anchors and tags are refused; nesting at
most 4 collections deep; at most 1024 entries per mapping or list; a key
appearing twice and a second document are refused.

Inconsistencies that make the file `unparsable`: `from`, `to` or
`except` naming an undeclared type; an `enums` key that no `required`,
`properties`, `types.t.properties` or `predicates` entry declares;
`plain_link` naming a declared predicate.

**Unknown keys are ignored**, at the top level and inside an entry, and
each is reported once as a note (`ignored: <path>`). A field added later
does not bump the version; only a known field changing meaning does
(`text` joined version 1 this way).

When some predicates carry a flag key and others none, one note lists
the others: `no flag: <p>, …`, at most 10 names, then `+N more`.

## 4. What the engine validates

A page is every tree entry except `ontology.yaml`. The header keys a page
of type `t` may carry: `type`, the `required` keys, `properties`,
`types.t.properties` and the `predicates`.

| kind | a fault per | detail |
|---|---|---|
| `undeclared_type` | page whose `type` is not in `types` | `type robot` |
| `undeclared_predicate` | (page, predicate) asserted but not declared; a header key and an inline `[[p::X]]` are one claim | `predicate likes` |
| `undeclared_key` | header key not declared for the page, and not already an undeclared predicate | `key born` |
| `missing_required` | `required` key absent (unless the page's type is in `except`); an unreadable header once | `key status` / `header unreadable` |
| `invalid_enum` | scalar of an `enums` key outside its list | `status: drafty` |
| `endpoint_type` | resolved edge under a declared predicate whose source type is outside `from`, target type outside `to`, or types differ under `same_type` | `knows -> people/x.md (stub)` |

No cascades: an untyped page or a page of an undeclared type skips the
per-type key check and every `endpoint_type` check it is an end of; a
dangling edge skips `endpoint_type`. `[[std::vector]]` in prose is a typed
link and reads as `undeclared_predicate std`.

Not validated, for consumers only: `types.t.folder` (a placement hint),
`symmetric`, `transitive`, `navigation`, `locator`, `text`, `plain_link`.

**Link resolution order is fixed in the engine**: exact path, then unique
stem or basename, then unique alias, then unique title, case-exact. A
`link_keys` declaring another order is accepted with a note
(`link_keys: this engine resolves stem, alias, title`) and does not change
the engine.

## 5. Surfaces

- **`wiki_health`** carries `schema: {state, error, notes, no_flags,
  violations_total, kinds: [{kind, total, items: [{path, detail}]}]}`.
  `no_flags` is true while `state` is `ok` and no flags are declared
  (§2); it is no violation.
  `kinds` holds the six kinds above in that order, each list
  path-ordered and capped by `limit`, only while `state` is `ok` and the
  index is built. An older engine sends `state: ""`.
- **`wiki_edit` and `propose`** warn with code `schema`, never refuse:
  one line per fault, `schema: <path>: <kind> <detail>`, at most 10, then
  `schema: +N more`. An edit of `ontology.yaml` itself warns
  `schema: ontology.yaml: <error>` when it no longer parses,
  `schema: ontology.yaml removed` on delete or rename, or
  `schema: N violations under the new schema`, and
  `schema: ontology.yaml: no predicate flags` when the new file declares
  none. No schema in the tree, no
  warning. `allow_warnings` naming `schema` is accepted and changes
  nothing. The raw `propose` reply codes its header warning
  `header: <path>: <fault>`, so a page at path `schema` never reads as a
  schema warning. A `wiki_edit` computes the schema warnings once, over
  an overlay of the held graph (only the touched pages re-parsed).
- **The first schema: `wiki_edit` op `{"op": "schema"}`.** It derives a
  draft from what the wiki already uses, valid against that wiki by
  construction: every type, key and predicate in use, `from`/`to` as
  observed when every resolved end is typed, no enums, no flags. With
  predicates it carries the comment
  `# flags to add per predicate: same_type, symmetric, transitive, navigation, locator, text`
  above `predicates:` and warns `no predicate flags`. An empty wiki gets
  the template below. Refused when the file exists
  (`already exists: ontology.yaml`) and beside other edits (`schema is a
  vote of its own`). The GUI's "Propose schema" issues the same op.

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

- **The wiki export** names the schema it ships, read from the exported
  tree, and never refuses over it: the files are written and
  `read_session`'s `wiki_export` keeps `result: ok`, with `schema` =
  `missing`, `unparsable`, `unknown_version` or `no_flags` and
  `schema_error` = the reason where there is one; a failed export
  carries neither. The GUI toast
  reads `⚠ wiki exported: N files · <fault>` in the warning tone.
- **GUI**: a strip above the wiki search shows `missing` with the
  propose button, `unparsable`/`unknown_version` with the reason, or the
  violation count opening a list grouped by kind (capped at 50; a path
  opens its page), else `no relation flags` while none are declared. A
  clean schema shows nothing. The button hides while
  an open proposal writes `ontology.yaml`; an `ok` schema is asked again
  until the index is built; a language switch rewords the strip.

`wiki_props` stays the descriptive view (keys as used); `ontology.yaml` is
the declared one (keys as agreed). Whether prose contradicts the schema is
a human review duty; nothing checks it.
