#!/usr/bin/env bash
# The reproducible video scenario for the liquid-democracy dApp, on a fresh isolated
# devnet of one gateway and 4 peers (scripts/devnet.sh, loopback only), driven by ldctl.
#
#   scripts/demo.sh [--step] [--stop]
#
#   --step   wait for Enter before each step (for screen recording)
#   --stop   stop the devnet when done (default: leave it running for browsers)
#
# Each member uses their own node: Alice node1, Bob node2, Carol node3, Dave node4.
# Carol creates "Neighbourhood garden" and admits the others; Carol proposes "Plant
# fruit trees along the path"; Alice delegates to Bob, Bob to Carol; Carol votes Yes
# and Dave votes No => 3 Yes, 1 No. Then Alice votes No herself => 2 Yes, 2 No.
# Both results are checked from `show --json` read through a node other than the
# writer's, and the script exits non-zero if either differs.
#
# Environment: LD_DEMO_DIR (keys and devnet data, default ./target/demo),
# LD_DEVNET_WS_BASE (default 7701), LDCTL (path to ldctl), LD_UI_ID (UI contract id,
# only used to print a browser URL), LDCTL_SKIP_BUILD=1.
set -euo pipefail
# shellcheck source=scripts/ld-lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/ld-lib.sh"

STEP=0; STOP=0
for a in "$@"; do
  case "$a" in
    --step) STEP=1 ;;
    --stop) STOP=1 ;;
    *) echo "usage: $0 [--step] [--stop]" >&2; exit 2 ;;
  esac
done

DEMO=$(mkdir -p "${LD_DEMO_DIR:-$ROOT/target/demo}" && cd "${LD_DEMO_DIR:-$ROOT/target/demo}" && pwd)
KEYS=$DEMO/keys
[ "$STOP" = 1 ] && trap stop_devnet EXIT

caption() { # one line before each step
  echo
  echo "== $*"
  if [ "$STEP" = 1 ]; then read -r -p "   [Enter to run] " _ || true; fi
}

# check NODE TITLE YES NO: read the proposal's tally through NODE and compare.
check() {
  local node=$1 title=$2 yes=$3 no=$4 got
  got=$(ld "$node" show "$LINK" --json | python3 -c "
import json,sys
d=json.load(sys.stdin)
p=[p for p in d['proposals'] if p['title']==sys.argv[1]][0]
print(p['yes'], p['no'])" "$title")
  if [ "$got" != "$yes $no" ]; then
    echo "FAIL: expected $yes Yes / $no No, node$node reports ${got% *} Yes / ${got#* } No" >&2
    exit 1
  fi
  echo "   ok: node$node reports $yes Yes, $no No"
}

build_ldctl
rm -rf "$KEYS"; mkdir -p "$KEYS"

caption "Start an isolated Freenet network: a gateway and 4 peers on this machine"
fresh_devnet "$DEMO/devnet" 4
echo "   running; Alice node1, Bob node2, Carol node3, Dave node4"

caption "Everyone makes a key (a file on their own machine) and gets a join code"
declare -A JOIN
for n in alice bob carol dave; do
  JOIN[$n]=$("$LDCTL" key new "$KEYS/$n.json" --name "${n^}")
  echo "   ${n^}: ${JOIN[$n]}"
done

caption "Carol creates the group 'Neighbourhood garden' on her node"
LINK=$(ld 3 group create --key "$KEYS/carol.json" --name "Neighbourhood garden")
echo "   group link: $LINK"

caption "Carol admits Alice, Bob and Dave with the join codes they sent her"
for n in alice bob dave; do ld 3 admit "$LINK" --key "$KEYS/carol.json" "${JOIN[$n]}"; done
wait_for 1 "$LINK" "len(d['members'])==4"
wait_for 2 "$LINK" "len(d['members'])==4"
wait_for 4 "$LINK" "len(d['members'])==4"

caption "Carol proposes: Plant fruit trees along the path"
PROPOSAL=$(ld 3 propose "$LINK" --key "$KEYS/carol.json" --title "Plant fruit trees along the path")
echo "   proposal id: $PROPOSAL"
for node in 1 2 4; do
  wait_for "$node" "$LINK" "any(p['title']=='Plant fruit trees along the path' for p in d['proposals'])"
done

caption "Alice (node1) delegates her vote to Bob"
ld 1 delegate "$LINK" --key "$KEYS/alice.json" Bob
caption "Bob (node2) delegates his vote to Carol"
ld 2 delegate "$LINK" --key "$KEYS/bob.json" Carol
caption "Carol (node3) votes Yes"
ld 3 vote "$LINK" --key "$KEYS/carol.json" "Plant fruit" yes
caption "Dave (node4) votes No"
ld 4 vote "$LINK" --key "$KEYS/dave.json" "Plant fruit" no

caption "Result, read through Alice's node: Carol's Yes carries Alice and Bob, so 3 Yes, 1 No"
wait_for 1 "$LINK" "[p for p in d['proposals'] if p['no']==1 and p['yes']==3]"
ld 1 show "$LINK"
check 1 "Plant fruit trees along the path" 3 1

caption "Alice (node1) votes No herself, overriding her delegation"
ld 1 vote "$LINK" --key "$KEYS/alice.json" "Plant fruit" no

caption "Result, read through Bob's node: 2 Yes, 2 No"
wait_for 2 "$LINK" "[p for p in d['proposals'] if p['no']==2 and p['yes']==2]"
ld 2 show "$LINK"
check 2 "Plant fruit trees along the path" 2 2

echo
echo "PASS: 3 Yes / 1 No, then 2 Yes / 2 No."
echo
echo "Group link: $LINK"
echo "Open it in a browser on any node (ports: Alice $((WS_BASE + 1)), Bob $((WS_BASE + 2)), Carol $((WS_BASE + 3)), Dave $((WS_BASE + 4))):"
if [ -n "${LD_UI_ID:-}" ]; then
  for i in 1 2 3 4; do echo "  http://127.0.0.1:$((WS_BASE + i))/v1/contract/web/$LD_UI_ID/#$LINK"; done
else
  echo "  http://127.0.0.1:<port>/v1/contract/web/<ui-contract-id>/#$LINK"
  echo "  (set LD_UI_ID to the published UI's contract id to print ready-made URLs)"
fi
if [ "$STOP" = 1 ]; then echo "Stopping the devnet."; else echo "Devnet left running; stop it with: LD_DEVNET_DIR=$DEMO/devnet scripts/devnet.sh stop"; fi
