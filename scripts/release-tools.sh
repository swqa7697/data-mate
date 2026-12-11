#!/bin/bash
# Checkout-only tooling. Production installations do not include this command.
set -euo pipefail
project_dir="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$project_dir"
exec cargo run --quiet --locked --manifest-path tools/release/Cargo.toml -- "$@"
