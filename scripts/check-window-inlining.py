#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Fail when the generated window module regrows (issue 17).

    python3 scripts/check-window-inlining.py [path/to/app.rs]

Without a path it takes the newest generated module under target/. Checks:
AppButton and AppCheck are shared sub-components (an `opacity`, `visible`,
drop shadow, ... on their root makes Slint paste them at every use), and the
theme palette is not pasted at every `Theme.<colour>` read.
"""

import pathlib
import re
import sys

SHARED = ("AppButton", "AppCheck")
# AppButton's label repeater: the shared copy, plus one per component that
# inherits AppButton (its root is always inlined)
MAX_BUTTON_COPIES = 4
# one palette expansion builds the struct three times (one per theme)
MAX_PALETTE_EXPANSIONS = 2


def newest_module() -> pathlib.Path:
    # a live-preview build leaves a stub of under 2 MB, not the module
    found = [
        p
        for pat in ("*/build/molt-ui-window-*/out/app.rs", "*/*/build/molt-ui-window-*/out/app.rs")
        for p in pathlib.Path("target").glob(pat)
        if p.stat().st_size > 10_000_000
    ]
    if not found:
        sys.exit("no generated app.rs under target/: build molt-ui-window first")
    return max(found, key=lambda p: p.stat().st_mtime)


def main() -> int:
    path = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else newest_module()
    src = path.read_bytes()
    faults = []
    for comp in SHARED:
        if not re.search(rb"struct Inner" + comp.encode() + rb"_root_\d+\b", src):
            faults.append(f"{comp}: inlined at every use")
    copies = len(set(re.findall(rb"struct InnerComponent_abtn_label_\d+\b", src)))
    if copies > MAX_BUTTON_COPIES:
        faults.append(f"AppButton: {copies} copies > {MAX_BUTTON_COPIES}")
    palettes = len(re.findall(rb"r#Palette :: default \(\)", src)) // 3
    if palettes > MAX_PALETTE_EXPANSIONS:
        faults.append(f"palette: {palettes} expansions > {MAX_PALETTE_EXPANSIONS}")
    print(f"module={path} bytes={len(src)} button_copies={copies} palette_expansions={palettes}")
    for f in faults:
        print(f"FAIL {f}")
    return 1 if faults else 0


if __name__ == "__main__":
    sys.exit(main())
