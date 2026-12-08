#!/usr/bin/env bash
# Source this script before release builds so no local builder paths ($HOME,
# $CARGO_HOME, $RUSTUP_HOME, or workspace root) enter shipped EasyBooks binaries.
if [[ -z "${BASH_VERSION:-}" ]]; then
  echo "export-release-rustflags.sh must be sourced from Bash" >&2
  return 2
fi

set -euo pipefail

EASYBOOKS_BUILD_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
EASYBOOKS_CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
EASYBOOKS_RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"

EASYBOOKS_REMAP_FLAGS=(
  "--remap-path-prefix=${HOME}=/build/home"
  "--remap-path-prefix=${EASYBOOKS_CARGO_HOME}=/build/cargo"
  "--remap-path-prefix=${EASYBOOKS_RUSTUP_HOME}=/build/rustup"
  "--remap-path-prefix=${EASYBOOKS_BUILD_ROOT}=/build/easybooks"
)

if [[ -n "${RUSTFLAGS:-}" ]]; then
  export RUSTFLAGS="${RUSTFLAGS} ${EASYBOOKS_REMAP_FLAGS[*]}"
else
  export RUSTFLAGS="${EASYBOOKS_REMAP_FLAGS[*]}"
fi

unset EASYBOOKS_BUILD_ROOT EASYBOOKS_CARGO_HOME EASYBOOKS_RUSTUP_HOME EASYBOOKS_REMAP_FLAGS
