#!/bin/bash
# Build a single executable for installation, release, or native tests.
set -euo pipefail
source "$(dirname "$0")/common.sh"
[[ "$#" == 4 && "$1" == /* ]]
output="$1" environment="$2" revision="$3" dirty="$4"
# Cargo uses file times to check local sources. Different checkouts can have
# different sources with older file times, even when they share a cache.
cache_root="${CARGO_BUILD_BUILD_DIR:-${CARGO_TARGET_DIR:-}}"
if [[ -n "$cache_root" ]]; then
  export CARGO_BUILD_BUILD_DIR="$cache_root/{workspace-path-hash}"
else
  export CARGO_BUILD_BUILD_DIR="$project_dir/.dev/target"
fi
# Give each build a private output path for its executable.
target_dir="$(mktemp -d "${TMPDIR:-/tmp}/data-mate-candidate.XXXXXXXX")"
trap 'rm -rf "$target_dir"' EXIT
args=(build --release --locked --target-dir "$target_dir")
if [[ "${VERBOSE:-0}" == 1 ]]; then args+=(--verbose); fi
DATA_MATE_BUILD_ENVIRONMENT="$environment" DATA_MATE_BUILD_REVISION="$revision" DATA_MATE_BUILD_DIRTY="$dirty" cargo "${args[@]}"
cp "$target_dir/release/data-mate" "$output"
