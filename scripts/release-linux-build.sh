#!/bin/bash
# Fixed libc build baseline; the CI job itself stays on ubuntu-latest.
set -euo pipefail
source "$(dirname "$0")/common.sh"
[[ "$#" == 2 && "$1" == /* ]]
need docker 'Docker is required for the hosted Linux release build.'
output="$1"
revision="$2"
rust_root="$(rustc --print sysroot)"
builder="$(mktemp -d /tmp/data-mate-builder.XXXXXX)"
image="data-mate-builder:$(id -u)-$$"
cleanup() {
  docker image rm "$image" >/dev/null 2>&1 || true
  rm -rf "$builder"
}
trap cleanup EXIT
cat >"$builder/Dockerfile" <<'DOCKERFILE'
FROM ubuntu:24.04@sha256:008173c23f95b170204355c12626cb5a965d779a7e1283b09e9cffbb1bf33ca3
RUN apt-get update && apt-get install -y --no-install-recommends build-essential ca-certificates libclang-18-dev perl protobuf-compiler && rm -rf /var/lib/apt/lists/*
DOCKERFILE
docker build --platform linux/amd64 --tag "$image" "$builder"
docker run --rm --platform linux/amd64 --network none --user "$(id -u):$(id -g)" \
  -v "${CARGO_HOME:-$HOME/.cargo}/registry:/host-registry:ro" -v "$rust_root:/opt/rust:ro" -v "$project_dir:/src:ro" \
  -v "$(dirname "$output"):/output" -w /src \
  -e PATH=/opt/rust/bin:/usr/bin:/bin -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/tmp/target -e CARGO_NET_OFFLINE=true \
  "$image" bash -euc '
    mkdir -p "$CARGO_HOME/registry" "$CARGO_TARGET_DIR"
    ln -s /host-registry/cache "$CARGO_HOME/registry/cache"
    ln -s /host-registry/index "$CARGO_HOME/registry/index"
    exec ./scripts/build-candidate.sh "$1" production "$2" false
  ' bash "/output/$(basename "$output")" "$revision"
