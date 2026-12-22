#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Cargo.lock against the RustSec advisory database: exit 0 = nothing open.
# Known advisories and why each does not apply: deny.toml. Run before a release.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
if ! command -v cargo-deny >/dev/null; then
  echo "error: cargo-deny is missing (cargo install --locked cargo-deny)" >&2
  exit 2
fi
exec cargo deny --locked check advisories
