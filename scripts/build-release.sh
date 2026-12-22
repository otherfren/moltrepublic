#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Deterministic Linux release build for MoltRepublic.
# See docs_archive/build/reproducible-builds.md for the verification recipe and the
# documented reproducibility envelope.
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

# Pin the build clock to the commit's author date — stable across machines and
# across re-runs at the same commit. Override by exporting SOURCE_DATE_EPOCH.
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --pretty=%ct)}"

# Path remapping → no /home/<user>/... baked into the compiled output.
export RUSTFLAGS="${RUSTFLAGS:-} \
  --remap-path-prefix=$REPO_ROOT=/build/moltrepublic \
  --remap-path-prefix=$HOME/.cargo/registry=/build/cargo-registry \
  --remap-path-prefix=$HOME/.cargo/git=/build/cargo-git"

# Locale and timezone pinned so build-script output is stable.
export LC_ALL=C
export TZ=UTC

# Diplomacy without its outside review stays out of a release. Read whole
# before the match: under pipefail an early `grep -q` hit would read as clean.
resolved="$(cargo tree -p molt-app --features embedded-tor -e no-dev --locked --prefix none -f '{p} {f}')"
if [[ "$resolved" == *diplomacy-lab* ]]; then
  echo "diplomacy-lab is on: no release build" >&2
  exit 1
fi

# --locked refuses to build if Cargo.lock and Cargo.toml have drifted.
# The release carries the embedded Tor client (arti, opt-in feature) - the
# one binary must run without a system Tor. Only the node binary is built
# (molt-app) and packed, beside COPYING and the bundled fonts' licences.
# ONE job: the window module's rustc alone peaks near the box's memory
# (CLAUDE.md, "Build, test, run"); a second rustc beside it is the OOM
# kill of 2026-09-08.
cargo build -j 1 -p molt-app --features embedded-tor --release --locked

# Strip after the build → debug-info stays in target/debug for local use.
strip --strip-unneeded target/release/moltd

# Pack as a zstd-compressed tarball with deterministic flags.
mkdir -p dist
tar \
  --sort=name \
  --owner=0 --group=0 --numeric-owner \
  --mtime="@${SOURCE_DATE_EPOCH}" \
  --no-acls --no-selinux --no-xattrs --mode=a+rX,u+w,go-w \
  -cf - -C target/release moltd \
  -C "$REPO_ROOT" COPYING \
  -C "$REPO_ROOT/crates/molt-ui-window/ui/assets/fonts" DejaVuSansMono.LICENSE Twemoji.Mozilla.LICENSE \
| zstd -19 -f --no-progress -o dist/moltrepublic-linux-x86_64.tar.zst

sha256sum dist/moltrepublic-linux-x86_64.tar.zst
