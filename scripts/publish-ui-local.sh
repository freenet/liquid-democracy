#!/usr/bin/env bash
# Build the UI release bundle and publish it to a LOCAL devnet node.
#
#   scripts/publish-ui-local.sh [NODE_INDEX]      # default node 1
#
# The UI is served by the web-container contract whose id depends only on the
# publisher key (not on the bundle), so the id is known before building and is
# baked into the bundle as base_path (/v1/contract/web/<id>/).
#
# A dev publisher key named $LD_UI_KEY (default liquid-democracy-dev) is created
# once with `fdev website init`; it lives in ~/.config/freenet/website-keys/.
# This script only ever talks to 127.0.0.1 on the devnet ports (LD_DEVNET_WS_BASE,
# default 7701, node N on WS_BASE+N). It refuses any other target.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"   # a stale /opt/rust/bin/dx can mismatch the dioxus crate

NODE=${1:-1}
WS_BASE=${LD_DEVNET_WS_BASE:-7701}
PORT=$((WS_BASE + NODE))
KEY=${LD_UI_KEY:-liquid-democracy-dev}
PEERS=${LD_DEVNET_PEERS:-4}
TOML="$ROOT/ui/Dioxus.toml"

[ "$PORT" -ge 1024 ] && [ "$PORT" -ne 7509 ] || { echo "refusing port $PORT (7509 is the default production node port)" >&2; exit 1; }
(exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null || { echo "no node is listening on 127.0.0.1:$PORT (scripts/devnet.sh start)" >&2; exit 1; }

# The id of the key's website contract (fdev website list prints "name  id").
key_id() { fdev website list 2>/dev/null | awk -v k="$KEY" '$1 == k { print $2 }'; }

ID=$(key_id)
if [ -z "$ID" ]; then
  fdev website init "$KEY" >&2
  chmod 600 "$HOME/.config/freenet/website-keys/$KEY.toml" 2>/dev/null || true
  ID=$(key_id)
fi
[ -n "$ID" ] || { echo "could not determine the contract id for key $KEY" >&2; exit 1; }

# The contract and delegate wasm are embedded: make sure published/ is current.
"$ROOT/scripts/build-wasm.sh" >/dev/null

# Set base_path for this build only, then restore Dioxus.toml.
cp "$TOML" "$TOML.orig"
restore() { mv -f "$TOML.orig" "$TOML"; }
trap restore EXIT
sed -i "s|^[[:space:]]*#\?[[:space:]]*base_path[[:space:]]*=.*|base_path = \"v1/contract/web/$ID\"|" "$TOML"
grep -q "^base_path = \"v1/contract/web/$ID\"" "$TOML" || { echo "could not set base_path in $TOML" >&2; exit 1; }
# dx does not treat a Dioxus.toml edit as a source change; force a rebuild so the id is baked in.
touch "$ROOT/ui/src/main.rs"
# dx wraps rustc itself, which conflicts with an sccache rustc-wrapper from ~/.cargo/config.toml.
(cd "$ROOT/ui" && RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER= dx build --release --platform web)
restore
trap - EXIT

PUBLIC="$ROOT/target/dx/ld-ui/release/web/public"
[ -f "$PUBLIC/index.html" ] || { echo "build output not found at $PUBLIC" >&2; exit 1; }
grep -qF "$ID" "$PUBLIC/index.html" || { echo "built index.html does not reference $ID (stale build?)" >&2; exit 1; }

# Publish. Re-publishing is an update (version = unix seconds), same address.
if ! fdev -p "$PORT" website publish "$PUBLIC" --key "$KEY" --timeout 120; then
  echo "publish failed; trying update" >&2
  fdev -p "$PORT" website update "$PUBLIC" --key "$KEY" --timeout 120
fi

echo
echo "UI contract id: $ID"
for n in $(seq 0 "$PEERS"); do
  echo "  node $n: http://127.0.0.1:$((WS_BASE + n))/v1/contract/web/$ID/"
done
