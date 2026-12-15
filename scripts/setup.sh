#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/common.sh"
check_build_deps
need git 'Install Git for the release tool tests.'
need python3 'Install Python 3 for the regression tests.'
need less 'Install less for the terminal tests.'
if [[ "$platform" == linux_amd64 ]]; then
  need dbus-daemon 'Install dbus-daemon for the private bus tests.'
fi
need rustfmt 'Install the rustfmt component for the Rust toolchain.'
cargo clippy --version
cargo fetch --locked
cargo fetch --locked --manifest-path tools/release/Cargo.toml

need rustup 'Install rustup to prepare the test compiler.'
rustup toolchain install "$race_toolchain" --profile minimal --component rust-src
(
  setup_race_compiler
  cargo fetch --locked --manifest-path "$(rustc --print sysroot)/lib/rustlib/src/rust/library/Cargo.toml"
)
version=v3.14.1
case "$platform" in
darwin_arm64) sum=b7c872db63553ccffc7253aba3ed7d4885a27d83f1ba567b1138c6315a5847e5 ;;
linux_amd64) sum=76e77641faa025814b77f153b29796b8e6fa2fca03e0c76a691608b86c7ea7bf ;;
esac
if [[ ! -x "$shfmt_path" ]] || [[ "$(shasum -a 256 <"$shfmt_path" | cut -d' ' -f1)" != "$sum" ]]; then
  private_dir "$project_dir/.misc"
  private_dir "${shfmt_path%/*}"
  temp="$(mktemp "${shfmt_path%/*}/.shfmt.XXXXXXXX")"
  trap 'rm -f "$temp"' EXIT
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    "https://github.com/mvdan/sh/releases/download/$version/shfmt_${version}_$platform" -o "$temp"
  [[ "$(shasum -a 256 <"$temp" | cut -d' ' -f1)" == "$sum" ]]
  chmod 700 "$temp"
  mv -f "$temp" "$shfmt_path"
fi
