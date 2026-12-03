#!/usr/bin/env bash
# Browser end-to-end test of the web UI on a fresh, isolated devnet (loopback only,
# scripts/devnet.sh; it never touches the public Freenet network).
#
#   scripts/e2e-ui.sh           # the full UI scenario (see scripts/e2e-ui.mjs)
#   scripts/e2e-ui.sh --demo    # scripts/demo.sh, then the UI opens its group read-only
#
# Starts a devnet in $LD_E2E_DIR (default ./target/e2e), publishes the UI to node 1
# (scripts/publish-ui-local.sh), runs Playwright, and always stops the devnet on exit.
#
# Needs: freenet, fdev and dx on PATH (see publish-ui-local.sh), python3 with
# `cryptography` (devnet.sh), node, and Playwright with a chromium browser. The script
# looks for Playwright in $PLAYWRIGHT_DIR, then in the playwright-skill
# (~/.claude/skills/playwright-skill: `cd` there and `npm install && npx playwright
# install chromium` once if it is missing).
#
# Environment: LD_E2E_DIR, LD_DEVNET_WS_BASE (default 7701; node N is on base+N),
# LD_DEVNET_NET_BASE, SHOTS (screenshot directory; none are taken if unset),
# PLAYWRIGHT_DIR, LDCTL_SKIP_BUILD=1 (demo mode).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
DEMO=0
case "${1:-}" in
  "") ;;
  --demo) DEMO=1 ;;
  *) echo "usage: $0 [--demo]" >&2; exit 2 ;;
esac

E2E=$(mkdir -p "${LD_E2E_DIR:-$ROOT/target/e2e}" && cd "${LD_E2E_DIR:-$ROOT/target/e2e}" && pwd -P)
export LD_DEVNET_WS_BASE=${LD_DEVNET_WS_BASE:-7701}
[ -n "${LD_DEVNET_NET_BASE:-}" ] && export LD_DEVNET_NET_BASE
if [ "$DEMO" = 1 ]; then
  export LD_DEVNET_DIR=$E2E/demo/devnet
  export LD_DEMO_DIR=$E2E/demo
else
  export LD_DEVNET_DIR=$E2E/devnet
fi

stop() { "$ROOT/scripts/devnet.sh" stop >/dev/null 2>&1 || true; }
trap stop EXIT
stop

LOG=$E2E/run.log
: >"$LOG"
step() { echo "== $*" | tee -a "$LOG"; }

LINK=
if [ "$DEMO" = 1 ]; then
  step "scripts/demo.sh (starts its own devnet in $LD_DEVNET_DIR)"
  # Keep the devnet up for the browser; the trap stops it.
  "$ROOT/scripts/demo.sh" 2>&1 | tee -a "$LOG" >/dev/null
  LINK=$(awk '/^Group link: /{print $3}' "$LOG" | tail -1)
  [ -n "$LINK" ] || { echo "demo.sh did not print a group link" >&2; exit 1; }
else
  step "starting a fresh devnet in $LD_DEVNET_DIR"
  rm -rf "$LD_DEVNET_DIR"
  mkdir -p "$LD_DEVNET_DIR"
  "$ROOT/scripts/devnet.sh" start 4 >>"$LOG" 2>&1
  sleep "${LD_DEVNET_SETTLE:-12}"
fi

step "publishing the UI to node 1"
"$ROOT/scripts/publish-ui-local.sh" 1 >>"$LOG" 2>&1 || { tail -30 "$LOG" >&2; exit 1; }
UI_ID=$(awk '/^UI contract id: /{print $4}' "$LOG" | tail -1)
[ -n "$UI_ID" ] || { echo "no UI contract id in the publish output" >&2; exit 1; }
export UI_ID
echo "UI contract id: $UI_ID"

step "running the browser test"
if [ "$DEMO" = 1 ]; then
  LD_E2E_MODE=demo LD_E2E_LINK=$LINK node "$ROOT/scripts/e2e-ui.mjs"
else
  LD_E2E_MODE=main node "$ROOT/scripts/e2e-ui.mjs"
fi
