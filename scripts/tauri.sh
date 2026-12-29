#!/usr/bin/env sh
set -eu

if ! command -v cargo >/dev/null 2>&1; then
  if [ -f "$HOME/.cargo/env" ]; then
    # rustup adds PATH updates here for POSIX shells.
    . "$HOME/.cargo/env"
  fi
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "Error: cargo not found. Install Rust via rustup: https://rustup.rs" >&2
  exit 1
fi

if [ "$(uname -s)" = Linux ] && { [ "${1:-}" = build ] || [ "${1:-}" = bundle ]; }; then
  export XDG_CACHE_HOME="${XDG_CACHE_HOME:-$HOME/.cache}/codex-switcher-build"
  export CODEX_SWITCHER_APPIMAGE_SCRIPT="$(cd "$(dirname "$0")" && pwd)/appimage-runtime.sh"
  bash "$CODEX_SWITCHER_APPIMAGE_SCRIPT" prepare
fi

exec tauri "$@"
