#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/common.sh"
case "${PURGE:-0}" in
0 | 1) ;;
*)
  echo 'PURGE must be 0 or 1.' >&2
  exit 2
  ;;
esac
purge_checkout() {
  [[ "${PURGE:-0}" == 1 ]] || return 0
  # Only the local cache is disposable. Never follow links or Cargo overrides.
  local cache="$project_dir/.target" dev="$project_dir/.dev"
  if [[ -d "$cache" && ! -L "$cache" ]]; then
    rm -rf "$cache"
  fi
  if [[ -d "$dev" && ! -L "$dev" ]]; then
    rmdir "$dev" 2>/dev/null || true
  fi
}
root="$project_dir/.dev/data-mate"
if [[ ! -e "$root" && ! -L "$root" ]]; then
  if [[ -e "$project_dir/.dev/bin/data-mate" || -L "$project_dir/.dev/bin/data-mate" ]]; then
    echo 'Cleanup cannot verify executable ownership without its data directory; preserved executable.' >&2
    exit 1
  fi
  purge_checkout
  exit 0
fi
private_dir "$root"
# Use the installed executable. A default uninstall may have removed it, so
# make can build a disposable runner for a later purge; no helper is retained.
runner="$project_dir/.dev/bin/data-mate"
if [[ ! -x "$runner" ]]; then
  check_build_deps
  umask 077
  runner_dir="$(mktemp -d /tmp/data-mate-uninstall.XXXXXX)"
  trap 'rm -rf "$runner_dir"' EXIT
  runner="$runner_dir/data-mate"
  "$project_dir/scripts/build-candidate.sh" "$runner" development unknown unknown
fi
args=(__uninstall --root "$root")
if [[ "${PURGE:-0}" == 1 ]]; then args+=(--purge); fi
"$runner" "${args[@]}"
purge_checkout
printf 'Uninstalled %s (PURGE=%s)\n' "$root" "${PURGE:-0}"
