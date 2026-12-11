#!/bin/sh
# Runs stock Cargo: the one rustup installed for the active toolchain, never a
# replacement such as huacnlee/cargo installed as ~/.cargo/bin/cargo. Release
# recipes in the justfile use this. That fork moves deps/ out of ./target and
# garbage-collects it, which breaks the .dSYM links xtask archives.
#
# PATH is changed too, so xtask's $CARGO and any `cargo` it spawns are the same
# stock Cargo.
set -eu

die() { printf 'stock-cargo: %s\n' "$*" >&2; exit 1; }

if command -v rustup >/dev/null 2>&1; then
  cargo_bin="$(rustup which cargo)" || die 'rustup could not find cargo for the active toolchain.'
else
  cargo_bin="$(command -v cargo)" || die 'cargo not found on PATH.'
fi

if "$cargo_bin" --version | grep -q 'huacnlee/cargo'; then
  die "$cargo_bin is huacnlee/cargo, not stock Cargo. Release builds need stock Cargo: install it with rustup."
fi

PATH="$(dirname "$cargo_bin"):$PATH"
export PATH
exec "$cargo_bin" "$@"
