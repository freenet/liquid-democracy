#!/usr/bin/env bash
# The one canonical build of the contract and delegate WASM.
#
# A contract or delegate key is BLAKE3(BLAKE3(wasm) || params), so these bytes
# ARE the address. This script remaps every machine-specific path so the bytes
# do not depend on where the repo is checked out, builds in a dedicated target
# dir so a stale artifact cannot leak in, refuses any output that still holds a
# local path, and copies the results to published/ (committed), which is what
# the UI and CLI embed.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$ROOT"

CARGO_HOME_DIR="$(realpath -m "${CARGO_HOME:-$HOME/.cargo}")"
RUSTUP_HOME_DIR="$(realpath -m "${RUSTUP_HOME:-$HOME/.rustup}")"
RUSTC_COMMIT="$(rustc --version --verbose | sed -n 's/^commit-hash: //p')"
RUST_SRC_DIR="$(rustc --print sysroot)/lib/rustlib/src/rust"

REMAP="--remap-path-prefix=${ROOT}=/ld"
REMAP="$REMAP --remap-path-prefix=${CARGO_HOME_DIR}=/cargo-home"
REMAP="$REMAP --remap-path-prefix=${RUST_SRC_DIR}=/rustc/${RUSTC_COMMIT}"
REMAP="$REMAP --remap-path-prefix=${RUSTUP_HOME_DIR}=/rustup-home"

export RUSTFLAGS="$REMAP"
export CARGO_TARGET_DIR="$ROOT/target/wasm-canonical"

cargo build --locked --release --target wasm32-unknown-unknown \
  -p ld-group-contract -p ld-identity-delegate

mkdir -p published
for name in ld_group_contract ld_identity_delegate; do
  wasm="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/$name.wasm"
  for leak in "$ROOT" "$HOME" "$CARGO_HOME_DIR" "$RUSTUP_HOME_DIR"; do
    if grep -qaF "$leak" "$wasm"; then
      echo "refusing $name.wasm: it contains the local path $leak" >&2
      exit 1
    fi
  done
  cp "$wasm" "published/$name.wasm"
  echo "$name.wasm  $(wc -c <"published/$name.wasm") bytes  code hash $(b3sum --no-names "published/$name.wasm" 2>/dev/null || python3 -c 'import sys;print("(install b3sum to print)")')"
done
