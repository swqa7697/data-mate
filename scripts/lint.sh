#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/common.sh"
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo clippy --locked --manifest-path tools/release/Cargo.toml --all-targets -- -D warnings
