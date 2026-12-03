#!/usr/bin/env bash
# Build the group contract and run `fdev verify-merge` (the verifier the network
# runs) on generated valid states. Inconclusive cases are NOT a pass: the script
# fails unless at least one case was conclusive and none violated a law.
#
# Usage: scripts/verify-merge.sh [output dir]
#   default output dir: ~/code/scratch/d9013235/verify-merge
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$HOME/code/scratch/d9013235/verify-merge}"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
WASM="$TARGET/wasm32-unknown-unknown/release/ld_group_contract.wasm"

cd "$ROOT"
mkdir -p "$OUT"

echo "== building contract wasm"
cargo build -p ld-group-contract --release --target wasm32-unknown-unknown

echo "== generating states into $OUT"
cargo run -q -p ld-common --example gen_states -- "$OUT"

echo "== fdev verify-merge"
LOG="$OUT/fdev.log"
set +e
fdev verify-merge --wasm "$WASM" --params "$OUT/params.bin" \
  --state "$OUT/s1.bin" --state "$OUT/s2.bin" --state "$OUT/s3.bin" 2>&1 | tee "$LOG"
status=${PIPESTATUS[0]}
set -e

echo "== fdev exit status: $status"
if [ "$status" -ne 0 ]; then
  echo "FAIL: fdev verify-merge reported a violation" >&2
  exit "$status"
fi
SUMMARY="$(grep -E 'case\(s\) run' "$LOG" | tail -1 || true)"
echo "== $SUMMARY"
inconclusive="$(sed -E 's/.* ([0-9]+) inconclusive.*/\1/' <<<"$SUMMARY")"
held="$(sed -E 's/.*run [^0-9]*([0-9]+) held.*/\1/' <<<"$SUMMARY")"
if ! [[ "$held" =~ ^[0-9]+$ && "$inconclusive" =~ ^[0-9]+$ ]]; then
  echo "FAIL: could not read the case counts from fdev's output" >&2
  exit 1
fi
if [ "$held" -eq 0 ] || [ "$inconclusive" -ne 0 ]; then
  echo "FAIL: $held case(s) held, $inconclusive inconclusive (inconclusive is not a pass)" >&2
  exit 1
fi
echo "OK: $held case(s) held, 0 inconclusive"
