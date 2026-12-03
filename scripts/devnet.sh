#!/usr/bin/env bash
# A small, isolated Freenet network on this machine: one gateway plus N peers,
# all on 127.0.0.1, with auto-update and telemetry off. Nothing here talks to the
# public Freenet network: the gateway runs isolated (--is-gateway with
# --skip-load-from-network) and every peer is given only this gateway.
#
#   scripts/devnet.sh start [PEERS]   # default 4 peers
#   scripts/devnet.sh stop
#   scripts/devnet.sh status
#
# Node i serves its WebSocket API / web UI on port WS_BASE+i (gateway is i=0).
# Environment: LD_DEVNET_DIR (data, default ./target/devnet), LD_DEVNET_WS_BASE
# (default 7701), LD_DEVNET_NET_BASE (default 31701), FREENET_BIN (default freenet).
set -euo pipefail

DIR=${LD_DEVNET_DIR:-$(pwd)/target/devnet}
WS_BASE=${LD_DEVNET_WS_BASE:-7701}
NET_BASE=${LD_DEVNET_NET_BASE:-31701}
FREENET=${FREENET_BIN:-freenet}

gen_keypair() { # $1 = dir; writes keypair.pem (hex secret) and public_key.pem (hex public)
  python3 - "$1" <<'PY'
import sys, os
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from cryptography.hazmat.primitives import serialization as s
d = sys.argv[1]
k = X25519PrivateKey.generate()
sk = k.private_bytes(s.Encoding.Raw, s.PrivateFormat.Raw, s.NoEncryption())
pk = k.public_key().public_bytes(s.Encoding.Raw, s.PublicFormat.Raw)
open(os.path.join(d, "keypair.pem"), "w").write(sk.hex())
open(os.path.join(d, "public_key.pem"), "w").write(pk.hex())
PY
}

port_free() { ! ss -ltnu 2>/dev/null | awk '{print $5}' | grep -qE "[:.]$1\$"; }

wait_ws() { # $1 = port
  for _ in $(seq 1 120); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; then return 0; fi
    sleep 0.5
  done
  echo "node on port $1 did not open its API within 60s" >&2
  return 1
}

start_node() { # $1 = index
  local i=$1 d="$DIR/node$1" ws=$((WS_BASE + $1)) net=$((NET_BASE + $1))
  for p in "$ws" "$net"; do
    port_free "$p" || { echo "port $p is in use; set LD_DEVNET_WS_BASE / LD_DEVNET_NET_BASE" >&2; exit 1; }
  done
  mkdir -p "$d"
  [ -f "$d/keypair.pem" ] || gen_keypair "$d"
  local args=(network --data-dir "$d" --config-dir "$d" --ws-api-port "$ws"
    --network-address 127.0.0.1 --network-port "$net"
    --public-network-address 127.0.0.1 --public-network-port "$net"
    --skip-load-from-network --transport-keypair "$d/keypair.pem" --disable-auto-update)
  if [ "$i" -eq 0 ]; then
    args+=(--is-gateway)
  else
    args+=(--gateway "127.0.0.1:$NET_BASE,$(cat "$DIR/node0/public_key.pem")")
  fi
  FREENET_TELEMETRY_ENABLED=false setsid nohup "$FREENET" "${args[@]}" >"$d/node.log" 2>&1 &
  echo $! >"$d/pid"
  echo "node$i: ws/ui port $ws, network port $net, pid $(cat "$d/pid"), log $d/node.log"
}

cmd=${1:-status}
case "$cmd" in
  start)
    peers=${2:-4}
    mkdir -p "$DIR"
    start_node 0
    wait_ws "$WS_BASE"
    for i in $(seq 1 "$peers"); do start_node "$i"; done
    for i in $(seq 1 "$peers"); do wait_ws $((WS_BASE + i)); done
    echo "$peers" >"$DIR/peers"
    echo "devnet up: gateway + $peers peers. Give the peers ~10s to connect before the first PUT."
    ;;
  stop)
    for pidf in "$DIR"/node*/pid; do
      [ -f "$pidf" ] || continue
      pid=$(cat "$pidf")
      # setsid made each node its own process group leader; kill the group.
      kill -- "-$pid" 2>/dev/null || true
      for _ in $(seq 1 40); do kill -0 "$pid" 2>/dev/null || break; sleep 0.25; done
      if kill -0 "$pid" 2>/dev/null; then kill -9 -- "-$pid" 2>/dev/null || true; fi
      rm -f "$pidf"
    done
    echo "devnet stopped"
    ;;
  status)
    for pidf in "$DIR"/node*/pid; do
      [ -f "$pidf" ] || { echo "no nodes running"; exit 0; }
      n=$(basename "$(dirname "$pidf")"); pid=$(cat "$pidf")
      if kill -0 "$pid" 2>/dev/null; then echo "$n running (pid $pid)"; else echo "$n DEAD (pid $pid)"; fi
    done
    ;;
  *) echo "usage: $0 start [PEERS] | stop | status" >&2; exit 2 ;;
esac
