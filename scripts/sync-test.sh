#!/usr/bin/env bash
# Multi-peer synchronization test: independently operating Freenet peers, concurrent
# writes, convergence. Fresh isolated devnet (scripts/devnet.sh: gateway + 4 peers,
# loopback only), always stopped on exit.
#
#   scripts/sync-test.sh
#
# Olga (node1) creates a group and admits Ann (node2), Ben (node3) and Cy (node4).
# Phase A, concurrently, each on their own node: Olga, Ann and Ben each propose, and
# Ann -> Ben, Ben -> Cy, Cy -> Ann delegate (a cycle). Phase B, concurrently: Olga votes
# Yes on P1; Ann votes No on P1; Ben votes Yes on P1, then Yes on P3 and withdraws it;
# Cy votes P2 No, Yes, No in quick succession (final No). Then every node, the gateway
# included, is polled until `ldctl state-hash` agrees everywhere (60 s limit), and the
# final tallies are asserted:
#   P1: 2 Yes, 2 No, 0 not counted   (Cy follows Ann's direct No; Ben's direct Yes beats his delegation)
#   P2: 0 Yes, 3 No, 1 not counted   (Cy's final No carries Ann and Ben; Olga has no vote)
#   P3: 0 Yes, 0 No, 4 not counted   (the withdrawal leaves Ben in a delegation cycle)
# Exits non-zero on any mismatch or timeout.
#
# Environment: LD_SYNC_DIR (default ./target/sync-test), LD_DEVNET_WS_BASE (7701),
# LDCTL, LDCTL_SKIP_BUILD=1.
set -euo pipefail
# shellcheck source=scripts/ld-lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/ld-lib.sh"

DIR=$(mkdir -p "${LD_SYNC_DIR:-$ROOT/target/sync-test}" && cd "${LD_SYNC_DIR:-$ROOT/target/sync-test}" && pwd)
KEYS=$DIR/keys
JOBS=$DIR/jobs
trap stop_devnet EXIT

step() { echo; echo "== $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }

# run_concurrently NAME:CMD ... : each CMD (a quoted shell string using `ld`) runs in the
# background; fail with its log if any exits non-zero.
run_concurrently() {
  local pids=() names=() spec
  for spec in "$@"; do
    local name=${spec%%:*} cmd=${spec#*:}
    names+=("$name")
    ( eval "$cmd" ) >"$JOBS/$name.log" 2>&1 &
    pids+=($!)
  done
  local i rc=0
  for i in "${!pids[@]}"; do
    if ! wait "${pids[$i]}"; then
      echo "job ${names[$i]} failed:" >&2; sed 's/^/    /' "$JOBS/${names[$i]}.log" >&2; rc=1
    fi
  done
  [ "$rc" = 0 ] || fail "a concurrent job failed"
}

build_ldctl
rm -rf "$KEYS" "$JOBS"; mkdir -p "$KEYS" "$JOBS"

step "Start an isolated Freenet network: a gateway and 4 peers"
fresh_devnet "$DIR/devnet" 4

step "Keys, group and membership (owner Olga on node1)"
declare -A JOIN
for n in olga ann ben cy; do JOIN[$n]=$("$LDCTL" key new "$KEYS/$n.json" --name "${n^}"); done
LINK=$(ld 1 group create --key "$KEYS/olga.json" --name "Sync test group")
for n in ann ben cy; do ld 1 admit "$LINK" --key "$KEYS/olga.json" "${JOIN[$n]}"; done
for node in 2 3 4; do wait_for "$node" "$LINK" "len(d['members'])==4" 60; done
echo "   all four members visible on node2, node3, node4"

step "Phase A, concurrently on different nodes: 3 proposals and a delegation cycle"
run_concurrently \
  "olga-propose:ld 1 propose '$LINK' --key '$KEYS/olga.json' --title 'P1 Plant trees'" \
  "ann-propose:ld 2 propose '$LINK' --key '$KEYS/ann.json' --title 'P2 Fix the fence'" \
  "ben-propose:ld 3 propose '$LINK' --key '$KEYS/ben.json' --title 'P3 Buy a bench'" \
  "ann-delegate:ld 2 delegate '$LINK' --key '$KEYS/ann.json' Ben" \
  "ben-delegate:ld 3 delegate '$LINK' --key '$KEYS/ben.json' Cy" \
  "cy-delegate:ld 4 delegate '$LINK' --key '$KEYS/cy.json' Ann"
# Votes need the proposal on the voter's own node, so wait for it there.
for node in 1 2 3 4; do
  wait_for "$node" "$LINK" "len(d['proposals'])==3 and sum(1 for m in d['members'] if m['delegates_to'])==3" 60
done
echo "   every node sees 3 proposals and 3 delegations"

step "Phase B, concurrently: votes, a vote changed twice, a withdrawal"
run_concurrently \
  "olga-votes:ld 1 vote '$LINK' --key '$KEYS/olga.json' P1 yes" \
  "ann-votes:ld 2 vote '$LINK' --key '$KEYS/ann.json' P1 no" \
  "ben-votes:ld 3 vote '$LINK' --key '$KEYS/ben.json' P1 yes && ld 3 vote '$LINK' --key '$KEYS/ben.json' P3 yes && ld 3 vote '$LINK' --key '$KEYS/ben.json' P3 withdraw" \
  "cy-votes:ld 4 vote '$LINK' --key '$KEYS/cy.json' P2 no && ld 4 vote '$LINK' --key '$KEYS/cy.json' P2 yes && ld 4 vote '$LINK' --key '$KEYS/cy.json' P2 no"

step "Poll every node (gateway included) until all hold identical state (60 s limit)"
START=$SECONDS
while :; do
  hashes=()
  for node in 0 1 2 3 4; do
    h=$(ld "$node" state-hash "$LINK" 2>/dev/null) || h="unavailable"
    hashes+=("$h")
  done
  uniq=$(printf '%s\n' "${hashes[@]}" | sort -u | wc -l)
  if [ "$uniq" = 1 ] && [ "${hashes[0]}" != unavailable ]; then break; fi
  [ $((SECONDS - START)) -lt 60 ] || {
    printf '   node%s: %s\n' 0 "${hashes[0]}" 1 "${hashes[1]}" 2 "${hashes[2]}" 3 "${hashes[3]}" 4 "${hashes[4]}" >&2
    fail "nodes did not converge to identical state within 60s"
  }
  sleep 2
done
echo "   converged after $((SECONDS - START))s of polling; state hash on all 5 nodes: ${hashes[0]}"

step "Assert the final tally, read through every node"
for node in 0 1 2 3 4; do
  ld "$node" show "$LINK" --json | python3 -c "
import json,sys
d=json.load(sys.stdin)
want={'P1 Plant trees':(2,2,0,4),'P2 Fix the fence':(0,3,1,4),'P3 Buy a bench':(0,0,4,4)}
got={p['title']:(p['yes'],p['no'],p['not_counted'],p['eligible']) for p in d['proposals']}
if got!=want:
    print('node'+sys.argv[1]+': expected',want,'got',got,file=sys.stderr); sys.exit(1)
" "$node" || fail "unexpected tally on node$node"
  echo "   node$node: P1 2 Yes/2 No, P2 0 Yes/3 No (1 not counted), P3 0 Yes/0 No (4 not counted)"
done
ld 0 show "$LINK"
echo
echo "PASS: 5 nodes converged to identical state and the expected tallies."
