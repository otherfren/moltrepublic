#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Reference pictures of the real window as PNG files, without a display
# (crates/molt-ui/src/tests/gui/pictures.rs: states, sizes, names).
#
#   scripts/ui-pictures.sh OUT_DIR [WORKTREE] [FILTER]
#
# WORKTREE (default: this checkout) needs that file: cherry-pick its commit.
# FILTER draws only names that contain it, e.g. consulate-keys-de.
# MOLT_PICTURES_THEME picks the theme by its number in the settings.
# CARGO names the cargo command, e.g. CARGO="/path/lock.sh cargo".
set -euo pipefail

[ $# -ge 1 ] || { sed -n '4,14p' "$0" >&2; exit 2; }
out="$(realpath -m "$1")"
tree="$(realpath "${2:-$(dirname "$0")/..}")"
[ -f "$tree/crates/molt-ui/src/tests/gui/pictures.rs" ] || { echo "no pictures.rs in $tree" >&2; exit 1; }
cd "$tree"

unset DISPLAY WAYLAND_DISPLAY
export MOLT_PICTURES="$out" MOLT_PICTURES_FILTER="${3:-}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$tree/target/dev-ui}" SLINT_LIVE_PREVIEW=1 TZ=UTC
# shellcheck disable=SC2086
exec ${CARGO:-cargo} test -p molt-ui --lib --features molt-ui/live-preview pictures::pictures -- --ignored --nocapture
