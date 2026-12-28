#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Check that every document reference in the tree resolves.

Code comments cite doc paths heavily, so moving a document silently rots them.
This walks every .rs/.md/.slint/.sh/.toml file and resolves two kinds of
reference:

  PATH  an explicit `docs/...md` or `docs_archive/...md` — must exist
  NAME  a bare `something.md` mentioned in prose — must match exactly one
        document in the tree (an ambiguous basename is reported too, because
        it means a reader cannot tell which file is meant)

Run it after moving or renaming any document:

    python3 scripts/check-doc-refs.py

Exit status is non-zero when something does not resolve.
"""

import pathlib
import re
import subprocess
import sys

SCAN_SUFFIXES = {".rs", ".md", ".slint", ".sh", ".toml"}
SKIP_PREFIXES = ("target/", ".git/", ".claude/")

# Names that look like document references but are not. Each is a real string
# in the tree with a reason it must be ignored — keep the reason, or the next
# person will "fix" it back into a false positive.
NOT_REFERENCES = {
    # test fixtures: files a transfer test actually shares over the wire
    "draft.md": "fixture in molt-engine tests",
    "notes.md": "fixture in molt-engine tests",
    "satzung.md": "fixture in tests/file_transfer.rs",
    # a working document of that session, absorbed into the doc that cites it
    "fixme.md": "historical prose in docs_archive/transport/mesh/stage_b.md",
    # the agent skill (molt-mcp wake_skill, its German twin in molt-ui)
    "wake-prompt.md": "a file the wake skill has the agent create in the operator's project",
    "ontology.md": "a wiki page the wake skill's prompt names as an example",
    "moltrepublic-wake-skill.md": "the file name the GUI offers when saving the wake skill",
}

# Paths that point INTO ANOTHER REPOSITORY (we cite their layout, not ours).
FOREIGN_PATHS = {
    "docs/marmot-architecture/distributed-convergence.md": "MDK repo",
    "docs/multi-tenant-conformance.md": "block/buzz repo",
    "docs/git-on-object-storage.md": "block/buzz repo",
}

# `.slint` carries mock document names for the UI mockups, never references.
NO_BARE_SCAN = {".slint"}

# Rust files whose bare `*.md` strings are the Multisig-Wiki mock's SAMPLE
# DOCUMENTS (the same names the .slint mockups carried before the state
# machine moved into Rust, 2026-08-12) — wiki paths, never repo docs.
NO_BARE_SCAN_FILES = {
    "crates/molt-ui/src/wiki.rs": "wiki mock sample tree + its tests",
    "crates/molt-ui/src/patchview.rs": "diff-viewer tests over the sample tree",
    "crates/molt-ui/src/tests/gui/wiki.rs": "the headless wiki tests drive the sample tree by name",
    "crates/molt-ui/src/tests/gui/wiki_files.rs": "the file-reference tests' one-page fixture is a wiki path",
    "crates/molt-ui/src/tests/gui/wiki_file_picker.rs": "the picker tests' fixture tree is wiki paths",
    "crates/molt-ui/src/tests/gui/other_republic.rs": "the switch tests' one-page fixture is a wiki path",
    # the strict fold's fixtures + doc examples are WIKI paths (a.md, b.md,
    # folder/file.md), never repo docs — same class as the sample tree
    "crates/molt-core/src/wiki_fold.rs": "fold keystone fixtures",
    "crates/molt-core/src/lib.rs": "WikiDocMeta doc-comment path examples",
    "crates/molt-engine/src/chain/projection_tests.rs": "supersede-walk keystone fixtures",
    "crates/molt-engine/src/chain/checkpoint_tests.rs": "wiki-fold-across-a-cut fixtures",
    "crates/molt-engine/src/chain/governance_tests.rs": "the superseded-card keystone's patch fixtures are wiki paths",
    "crates/molt-engine/src/chain/open_cap_tests.rs": "the multi-edit cap test's fixtures are wiki paths",
    "crates/molt-engine/src/chain/stance_order_tests.rs": "the superseded-card test's patch fixture is a wiki path",
    "crates/molt-engine/src/chain/verify_tests.rs": "wiki export bundle fixtures",
    "crates/molt-engine/src/chain/refused_chain_tests.rs": "the kept cuts are of a wiki: its fixtures are wiki paths",
    "crates/molt-engine/src/chain/older_republic_bytes_tests.rs": "a pinned older chain holds a wiki path",
    "crates/molt-engine/tests/wiki_export.rs": "wiki export keystone fixtures",
    "crates/molt-engine/tests/wiki_query.rs": "the search/traversal keystones' fixtures are wiki paths",
    "crates/molt-engine/src/tests/wiki_agent_tests.rs": "the agent search tests' fixtures are wiki paths",
    "crates/molt-engine/src/tests/wiki_meaning_tests.rs": "the meaning search tests' fixtures are wiki paths",
    "crates/molt-engine/tests/wiki_edit.rs": "the write-path keystones' fixtures are wiki paths",
    "crates/molt-engine/tests/org_effective.rs": "the size-warning keystone's wiki dry run fixture is a wiki path",
    "crates/molt-engine/tests/wiki_files.rs": "the file-reference keystones' fixtures are wiki paths",
    "crates/molt-engine/src/tests/proposal_store_tests.rs": "the proposal-store keystones' wiki patch fixtures",
    "crates/molt-engine/tests/checkpoint_under_load.rs": "the cut keystone's patch fixtures are wiki paths",
    "crates/molt-engine/tests/governance_serve_keystone.rs": "the governance-serve keystone's patch fixtures are wiki paths",
    "crates/molt-engine/src/vault/fold_tests.rs": "the vault cut keeps the wiki fold choice: its fixture is a wiki path",
    "docs_archive/reviews/agent_wiki_round_3/briefing_v3.md": "the round-3 agent briefing names wiki pages and the seats' friction.md",
    "docs_archive/reviews/agent_wiki_round_3/friction-left.md": "a seat's friction log: wiki paths and its own friction.md",
    "docs_archive/reviews/agent_wiki_round_3/friction-center.md": "a seat's friction log: wiki paths and its own friction.md",
    "docs_archive/reviews/agent_wiki_round_3/friction-right.md": "a seat's friction log: wiki paths and its own friction.md",
    "docs_archive/reviews/agent_wiki_round_3/report-left.md": "a seat's final report: wiki paths and its friction log",
    "docs_archive/reviews/agent_wiki_round_3/report-center.md": "a seat's final report: wiki paths and its friction log",
    "docs_archive/reviews/agent_wiki_round_3/report-right.md": "a seat's final report: wiki paths and its friction log",
    "crates/molt-core/src/wiki_refs.rs": "the reference parser's fixtures are wiki paths",
    "crates/molt-core/src/wiki_patch.rs": "the emitter's round-trip fixtures are wiki paths",
    "crates/molt-engine/src/chat.rs": "the vote-wake keystone's wiki patch fixtures",
    "crates/molt-engine/src/net/presence_tests.rs": "the outbox tests' wiki patch fixture",
    "crates/molt-mcp/tests/tool_reads.rs": "wiki_get's path argument in the tool tests",
    "crates/molt-engine/src/wiki_index/graph.rs": "link-graph fixtures are wiki paths",
    "crates/molt-engine/src/wiki_index/search.rs": "search fixtures are wiki paths",
    "crates/molt-engine/src/wiki_index/ontology.rs": "schema check fixtures are wiki paths",
    "crates/molt-engine/tests/wiki_maintenance.rs": "the hygiene keystones' fixtures are wiki paths",
    "crates/molt-engine/src/chain/wiki_base.rs": "the fold keystone's fixtures are wiki paths",
    "crates/molt-mcp/src/lib.rs": "the proposal-presentation test's sample patch names wiki paths",
    # the agent round's observation log and briefing quote WIKI paths and
    # the agents' own scratch file by name
    "docs_archive/reviews/mcp_agent_friction_2026-09-05.md": "quoted wiki paths from the live run",
    "docs_archive/reviews/mcp_agent_friction_2026-09-06.md": "quoted wiki paths from the second run",
    "docs_archive/reviews/agent_wiki_round_2_briefing.md": "the agents' friction.md scratch file",
}

# Files whose wiki-path fixtures sit in string literals only: the bare
# scan blanks the literals and still reads every comment and identifier.
NO_BARE_SCAN_IN_STRINGS = {
    "crates/molt-ui/src/tests/gui/meaning_search.rs": "the bar tests' hits are invented wiki paths",
    "crates/molt-engine/src/wiki_index/semantic.rs": "its vector tests' fixtures are wiki paths",
}

STRING_RE = re.compile(r'"(?:[^"\\\n]|\\.)*"')

PATH_RE = re.compile(r"(?<![\w/-])((?:docs|docs_archive)/[A-Za-z0-9_./-]+\.md)")
# A bare name starts at a true boundary — a leading `-` would split
# `concept-config-bidirection.md` into a phantom `config-bidirection.md`.
BARE_RE = re.compile(r"(?<![\w/.-])([a-z][a-z0-9_]*(?:-[a-z0-9_]+)*\.md)")


def keep(path: pathlib.Path) -> bool:
    s = str(path)
    return not s.startswith(SKIP_PREFIXES) and "/target/" not in s


def candidates(root: pathlib.Path) -> list[pathlib.Path]:
    """Every file git would show: tracked plus untracked, never ignored.

    An ignored scratch note at the repo root is not a reference (G3, round
    3); outside a checkout the walk falls back to the tree."""
    try:
        out = subprocess.run(
            ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            capture_output=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return [p for p in root.rglob("*") if p.is_file()]
    return [pathlib.Path(x) for x in out.decode(errors="replace").split("\0") if x]


def main() -> int:
    root = pathlib.Path(".")
    index: dict[str, list[str]] = {}
    listed = [p for p in candidates(root) if keep(p)]
    for p in listed:
        if p.suffix == ".md":
            index.setdefault(p.name, []).append(str(p))

    files = sorted({p for p in listed if p.suffix in SCAN_SUFFIXES and p.is_file()})
    broken: list[tuple[str, str, str]] = []
    ambiguous: list[tuple[str, str, list[str]]] = []
    resolved = 0

    for f in files:
        try:
            text = f.read_text()
        except (OSError, UnicodeDecodeError):
            continue
        for m in PATH_RE.finditer(text):
            target = m.group(1)
            if target in FOREIGN_PATHS or pathlib.Path(target).exists():
                resolved += 1
            else:
                broken.append((str(f), target, "PATH"))
        if f.suffix in NO_BARE_SCAN or str(f) in NO_BARE_SCAN_FILES:
            continue
        if str(f) in NO_BARE_SCAN_IN_STRINGS:
            text = STRING_RE.sub('""', text)
        for m in BARE_RE.finditer(text):
            name = m.group(1)
            if name in NOT_REFERENCES:
                continue
            hits = index.get(name)
            if hits is None:
                broken.append((str(f), name, "NAME"))
            elif len(hits) > 1:
                ambiguous.append((str(f), name, hits))
            else:
                resolved += 1

    print(f"resolved: {resolved}")
    for f, t, kind in broken:
        print(f"BROKEN [{kind}] {f} -> {t}")
    for f, n, hits in ambiguous:
        print(f"AMBIGUOUS {f} -> {n} :: {hits}")
    if broken or ambiguous:
        print(f"\n{len(broken)} broken, {len(ambiguous)} ambiguous")
        return 1
    print("all document references resolve")
    return 0


if __name__ == "__main__":
    sys.exit(main())
