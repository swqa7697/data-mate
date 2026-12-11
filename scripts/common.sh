#!/bin/bash
# Shared checkout paths and dependency diagnostics; sourcing never creates state.
set -euo pipefail
project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
case "$(uname -s)/$(uname -m)" in
Darwin/arm64) platform=darwin_arm64 ;;
Linux/x86_64) platform=linux_amd64 ;;
*)
  echo 'Supported build hosts: macOS arm64 and Linux x86_64.' >&2
  exit 1
  ;;
esac
cd "$project_dir"

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf '%s\n' "Missing $1. $2" >&2
    exit 1
  fi
}

check_build_deps() {
  need cargo 'Install the Rust toolchain from https://rustup.rs/.'
  need rustc 'Install the Rust toolchain from https://rustup.rs/.'
  need perl 'Install Perl to build the bundled OpenSSL library.'
  if [[ "$platform" == darwin_arm64 ]]; then
    need xcrun 'Install the Command Line Tools with xcode-select --install.'
    xcrun --find clang >/dev/null
    xcrun --show-sdk-path >/dev/null
  else
    if [[ -z "${LIBCLANG_PATH:-}" ]] && ! compgen -G '/usr/lib/llvm-*/lib/libclang.so*' >/dev/null && ! (ldconfig -p 2>/dev/null | awk '/libclang(-[0-9]+)?\.so/ {found=1} END {exit !found}'); then
      echo 'Install the libclang development library (Ubuntu: libclang-dev), or set LIBCLANG_PATH.' >&2
      exit 1
    fi
    need "${CC:-cc}" 'Install a C compiler and libc development headers (Ubuntu: build-essential).'
  fi
  rustc --version
  cargo --version
  printf 'Target: %s\n' "$platform"
}

# Existing directories, modes and user-managed links are preserved.
private_dir() {
  mkdir -p -m 700 "$1"
}

# Rust ThreadSanitizer requires a nightly compiler and an instrumented standard library.
race_toolchain=nightly-2026-11-28
setup_race_compiler() {
  local compiler
  compiler="$(rustup which --toolchain "$race_toolchain" rustc)" || {
    echo "Install the test compiler with make setup." >&2
    return 1
  }
  export PATH="${compiler%/*}:$PATH"
}
shfmt_path="$project_dir/.misc/tools/shfmt"
