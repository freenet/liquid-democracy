#!/usr/bin/env bash
# Shared helpers for scripts/demo.sh and scripts/sync-test.sh. Source it, do not run it.
#
# Provides: ROOT, LDCTL, build_ldctl, node_url N, ld N <ldctl args...>, fresh_devnet DIR [PEERS],
# stop_devnet, wait_for N LINK <python expression over d = show --json> [SECONDS].
#
# Node N is the Freenet node whose WebSocket API listens on LD_DEVNET_WS_BASE+N
# (default 7701+N): 0 is the gateway, 1..4 are peers. Everything runs on loopback
# through scripts/devnet.sh, an isolated network that never touches the public one.

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
WS_BASE=${LD_DEVNET_WS_BASE:-7701}
LDCTL=${LDCTL:-$ROOT/target/debug/ldctl}

build_ldctl() {
  if [ -z "${LDCTL_SKIP_BUILD:-}" ]; then
    (cd "$ROOT" && cargo build -q -p ldctl)
  fi
  [ -x "$LDCTL" ] || { echo "ldctl not found at $LDCTL" >&2; return 1; }
}

node_url() { echo "ws://127.0.0.1:$((WS_BASE + $1))/v1/contract/command?encodingProtocol=native"; }

# ld N <args...>: run ldctl against node N.
ld() { local n=$1; shift; "$LDCTL" --node "$(node_url "$n")" "$@"; }

# fresh_devnet DIR [PEERS]: stop any devnet in DIR, wipe it, start a new one and let the peers connect.
fresh_devnet() {
  export LD_DEVNET_DIR=$1
  local peers=${2:-4}
  "$ROOT/scripts/devnet.sh" stop >/dev/null 2>&1 || true
  rm -rf "$LD_DEVNET_DIR"
  mkdir -p "$LD_DEVNET_DIR"
  "$ROOT/scripts/devnet.sh" start "$peers" >"$LD_DEVNET_DIR/start.log" 2>&1 \
    || { cat "$LD_DEVNET_DIR/start.log" >&2; return 1; }
  # Peers need a few seconds to join the gateway before the first PUT is routable.
  sleep "${LD_DEVNET_SETTLE:-12}"
}

stop_devnet() { LD_DEVNET_DIR=${LD_DEVNET_DIR:-} "$ROOT/scripts/devnet.sh" stop >/dev/null 2>&1 || true; }

# wait_for N LINK EXPR [SECONDS]: poll `show --json` on node N until the python
# expression EXPR (over `d`, the parsed JSON) is true. Fails after SECONDS (default 60).
wait_for() {
  local n=$1 link=$2 expr=$3 secs=${4:-60} end=$((SECONDS + ${4:-60}))
  while [ "$SECONDS" -lt "$end" ]; do
    if ld "$n" show "$link" --json 2>/dev/null | python3 -c "
import json,sys
d=json.load(sys.stdin)
sys.exit(0 if ($expr) else 1)" 2>/dev/null; then
      return 0
    fi
    sleep 1
  done
  echo "node $n did not reach: $expr (within ${secs}s)" >&2
  return 1
}
