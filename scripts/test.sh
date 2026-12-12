#!/bin/bash
set -euo pipefail
umask 077
source "$(dirname "$0")/common.sh"
export CARGO_NET_OFFLINE=true
args=(test --locked --offline)
for option in "$@"; do
  case "$option" in
  --no-run) args+=(--no-run) ;;
  --race)
    setup_race_compiler
    export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-Zsanitizer=thread"
    export RUSTDOCFLAGS="${RUSTDOCFLAGS:+$RUSTDOCFLAGS }-Zsanitizer=thread"
    export CARGO_TARGET_DIR="$project_dir/.dev/target/race"
    host="$(rustc -vV | awk '/^host:/ {print $2}')"
    args+=(-Zbuild-std --target "$host")
    ;;
  *) exit 2 ;;
  esac
done
cargo "${args[@]}" --workspace
cargo "${args[@]}" --manifest-path tools/release/Cargo.toml
