#!/usr/bin/env bash
# Publish the web app to the REAL Freenet network, from main, with the app's signing key.
#
#   LD_UI_SIGNING_KEY=/path/key.toml scripts/publish-ui.sh --check     every guard and the build; stops before publishing
#   LD_UI_SIGNING_KEY=/path/key.toml scripts/publish-ui.sh publish     first publish
#   LD_UI_SIGNING_KEY=/path/key.toml scripts/publish-ui.sh update      every later release (same address)
#
# The app's address is fixed by the signing key and the pinned web-container wasm
# (published/website-container.wasm + published/website.parameters derive
# published/ui-contract-id.txt). The key file (from `fdev website init`) must live
# outside any git tree with mode 600, and must never be committed.
# Publishes through the local node on LD_NODE_PORT (default 7509).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
die() { echo "error: $*" >&2; exit 1; }
MODE=${1:-}
case "$MODE" in --check|publish|update) ;; *) die "usage: $0 --check|publish|update" ;; esac
KEY=${LD_UI_SIGNING_KEY:?set LD_UI_SIGNING_KEY to the web app signing key file}
PORT=${LD_NODE_PORT:-7509}
WASM="$ROOT/published/website-container.wasm"
PARAMS="$ROOT/published/website.parameters"
ID="$(tr -d '[:space:]' < "$ROOT/published/ui-contract-id.txt")"
unset FREENET_NODE_URL WS_API_PORT
WORK="$(mktemp -d)"; chmod 700 "$WORK"; trap 'rm -rf "$WORK"' EXIT

# The address: pinned wasm + parameters must derive the recorded id.
DERIVED="$(fdev get-contract-id --code "$WASM" --parameters "$PARAMS" | tr -d '[:space:]')"
[ "$DERIVED" = "$ID" ] || die "pinned wasm + parameters derive $DERIVED, not $ID. Changing either moves the app's address."

# The key: outside the repo and any git tree, mode 600, matching the parameters.
[ -f "$KEY" ] || die "signing key not found at $KEY"
KEY_REAL="$(readlink -f "$KEY")"
case "$KEY_REAL/" in "$ROOT"/*) die "signing key is inside the repo" ;; esac
if git -C "$(dirname "$KEY_REAL")" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  die "signing key is inside a git working tree"
fi
case "$(stat -c '%a' "$KEY_REAL")" in 600|400) ;; *) die "signing key mode must be 600" ;; esac
SK_HEX="$(sed -n 's/^signing_key = "\([0-9a-f]\{64\}\)"$/\1/p' "$KEY_REAL")"
[ "${#SK_HEX}" = 64 ] || die "could not read signing_key from the key file"
VK_HEX="$({ printf '302e020100300506032b657004220420'; printf '%s' "$SK_HEX"; } | xxd -r -p \
  | openssl pkey -inform DER -pubout -outform DER | tail -c 32 | xxd -p -c 64)"
[ "$VK_HEX" = "$(xxd -p -c 64 "$PARAMS")" ] || die "signing key does not match published/website.parameters"

# Publish only what main holds.
[ -z "$(git -C "$ROOT" status --porcelain)" ] || die "working tree is not clean"
git -C "$ROOT" fetch -q origin main
[ "$(git -C "$ROOT" rev-parse HEAD)" = "$(git -C "$ROOT" rev-parse origin/main)" ] \
  || die "HEAD is not origin/main: publish only from main, after merging"

PUBLIC="$("$ROOT/scripts/build-ui.sh" "$ID")"
[ -z "$(git -C "$ROOT" status --porcelain)" ] || die "the build changed tracked files (published/ wasm out of date?)"
rc=0; grep -rlE 'signing_key|BEGIN [A-Z ]*PRIVATE KEY' "$PUBLIC" >/dev/null || rc=$?
[ "$rc" = 1 ] || die "build output contains key-like material, or the scan failed (exit $rc)"
rc=0; printf '%s\n' "$SK_HEX" | grep -rlFf - "$PUBLIC" >/dev/null || rc=$?
[ "$rc" = 1 ] || die "build output contains the signing key"
unset SK_HEX
echo "OK: guards passed; bundle $PUBLIC for $ID from $(git -C "$ROOT" rev-parse --short HEAD)"
[ "$MODE" = --check ] && { echo "--check: stopping before publishing"; exit 0; }

mkdir -p "$WORK/xdg/freenet/website-keys"
ln -s "$KEY_REAL" "$WORK/xdg/freenet/website-keys/liquid-democracy.toml"
XDG_CONFIG_HOME="$WORK/xdg" fdev -p "$PORT" website "$MODE" "$PUBLIC" \
  --key liquid-democracy --contract-wasm "$WASM" --timeout 300 | tee "$WORK/fdev.out"
grep -qF "$ID" "$WORK/fdev.out" || die "fdev reported a different contract than $ID"
echo "published: http://127.0.0.1:$PORT/v1/contract/web/$ID/"
