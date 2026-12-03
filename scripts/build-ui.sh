#!/usr/bin/env bash
# Build the web app's release bundle for the web-container contract <ID>.
#
#   scripts/build-ui.sh <ID>      prints the bundle directory on stdout
#
# The id is baked in as base_path (/v1/contract/web/<ID>/). The contract and
# delegate wasm are rebuilt first, since the UI embeds them.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
ID=${1:?usage: scripts/build-ui.sh <web-container contract id>}
export PATH="$HOME/.cargo/bin:$PATH"   # a stale dx elsewhere on PATH can mismatch the dioxus crate
TOML="$ROOT/ui/Dioxus.toml"

"$ROOT/scripts/build-wasm.sh" >&2

# Set base_path for this build only, then restore Dioxus.toml.
cp "$TOML" "$TOML.orig"
restore() { mv -f "$TOML.orig" "$TOML"; }
trap restore EXIT
sed -i "s|^[[:space:]]*#\?[[:space:]]*base_path[[:space:]]*=.*|base_path = \"v1/contract/web/$ID\"|" "$TOML"
grep -q "^base_path = \"v1/contract/web/$ID\"" "$TOML" || { echo "could not set base_path in $TOML" >&2; exit 1; }
# dx does not treat a Dioxus.toml edit as a source change; force a rebuild so the id is baked in.
touch "$ROOT/ui/src/main.rs"
# dx wraps rustc itself, which conflicts with an sccache rustc-wrapper.
(cd "$ROOT/ui" && RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER= dx build --release --platform web) >&2
restore
trap - EXIT

PUBLIC="$ROOT/target/dx/ld-ui/release/web/public"
[ -f "$PUBLIC/index.html" ] || { echo "build output not found at $PUBLIC" >&2; exit 1; }
grep -qF "$ID" "$PUBLIC/index.html" || { echo "built index.html does not reference $ID (stale build?)" >&2; exit 1; }
echo "$PUBLIC"
