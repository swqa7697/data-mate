#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/common.sh"
if [[ "${MAJOR:-0}" == 1 ]]; then
  tools_dir="$project_dir/.misc/tools/cargo-edit"
  cargo install --locked --version 0.13.14 --bin cargo-upgrade --root "$tools_dir" cargo-edit
  export PATH="$tools_dir/bin:$PATH"
  cargo upgrade --incompatible
  cargo upgrade --incompatible --manifest-path tools/release/Cargo.toml
fi
cargo update
cargo update --manifest-path tools/release/Cargo.toml
