#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/common.sh"
if [[ ! -x "$shfmt_path" ]]; then
  echo 'Run make setup to install the shell formatter.' >&2
  exit 1
fi
if [[ "${1:-}" == --check ]]; then
  cargo fmt --all -- --check
  cargo fmt --manifest-path tools/release/Cargo.toml -- --check
  "$shfmt_path" -d -i 2 scripts
else
  cargo fmt --all
  cargo fmt --manifest-path tools/release/Cargo.toml
  "$shfmt_path" -w -i 2 scripts
fi
