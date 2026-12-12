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

# bindgen needs Clang's resource headers even when cc can find its own copies.
check_libclang() {
  local dir="${LIBCLANG_PATH:-}" header
  if [[ -n "$dir" ]]; then
    if [[ -f "$dir" ]]; then
      dir="$(dirname "$dir")"
    elif ! compgen -G "$dir/libclang*.so*" >/dev/null; then
      echo 'Cannot find the libclang shared library at LIBCLANG_PATH.' >&2
      return 1
    fi
  elif ! compgen -G '/usr/lib/llvm-*/lib/libclang.so*' >/dev/null &&
    ! (ldconfig -p 2>/dev/null | awk '/libclang(-[0-9]+)?\.so/ {found=1} END {exit !found}'); then
    echo 'Missing the libclang shared library. For a custom LLVM installation, set LIBCLANG_PATH.' >&2
    return 1
  fi
  for header in "${dir:-/usr/lib}"/clang/*/include/stdbool.h \
    /usr/lib/llvm-*/lib/clang/*/include/stdbool.h \
    /usr/{,local/}lib{,64}/clang/*/include/stdbool.h; do
    if [[ -r "$header" ]]; then return 0; fi
  done
  echo 'Missing Clang development headers (stdbool.h). The libclang runtime alone cannot generate Rust bindings for pg_query.' >&2
  return 1
}

check_linux_build_deps() {
  local missing=()
  if ! "${CC:-cc}" -E -x c - >/dev/null 2>&1 <<<'#include <sys/types.h>'; then
    echo 'Missing a working C compiler or libc development headers (sys/types.h).' >&2
    missing+=(build-essential)
  fi
  check_libclang || missing+=(libclang-dev)
  if ! command -v perl >/dev/null; then
    echo 'Missing Perl to build the bundled OpenSSL library.' >&2
    missing+=(perl)
  fi
  if ((${#missing[@]})); then
    printf 'On Ubuntu, run sudo apt install %s\n' "${missing[*]}" >&2
    exit 1
  fi
}

check_build_deps() {
  need cargo 'Install the Rust toolchain from https://rustup.rs/.'
  need rustc 'Install the Rust toolchain from https://rustup.rs/.'
  if [[ "$platform" == darwin_arm64 ]]; then
    need perl 'Install Perl to build the bundled OpenSSL library.'
    need xcrun 'Install the Command Line Tools with xcode-select --install.'
    xcrun --find clang >/dev/null
    xcrun --show-sdk-path >/dev/null
  else
    check_linux_build_deps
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
