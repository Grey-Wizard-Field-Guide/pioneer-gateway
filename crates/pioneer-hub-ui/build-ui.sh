#!/usr/bin/env bash
# Self-contained build script for Pioneer Hub WASM UI (`crates/pioneer-hub-ui/dist/`).
# Does NOT hardcode `-j` or `CARGO_BUILD_JOBS`; set PIONEER_CARGO_OFFLINE=1 for offline builds.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

DIST_DIR="$SCRIPT_DIR/dist"
TARGET_DIR="${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}"
WASM_OUT="$TARGET_DIR/wasm32-unknown-unknown/wasm/pioneer_hub_ui.wasm"

echo "== pioneer-hub-ui: building wasm (locked, all features)"
cargo build --locked ${PIONEER_CARGO_OFFLINE:+--offline} \
  --target wasm32-unknown-unknown \
  --profile wasm \
  --all-features

if [[ ! -f "$WASM_OUT" ]]; then
  echo "error: expected WASM artifact at $WASM_OUT" >&2
  exit 1
fi

echo "== pioneer-hub-ui: running wasm-bindgen"
rm -rf "$DIST_DIR"
mkdir -p "$DIST_DIR"
wasm-bindgen \
  --target web \
  --no-typescript \
  --out-dir "$DIST_DIR" \
  "$WASM_OUT"

echo "== pioneer-hub-ui: assembling static assets"
cp "$SCRIPT_DIR/static/index.html" "$DIST_DIR/index.html"
cp "$SCRIPT_DIR/static/boot.js" "$DIST_DIR/boot.js"
cp "$SCRIPT_DIR/static/priority.js" "$DIST_DIR/priority.js"
cp "$SCRIPT_DIR/static/clarity.js" "$DIST_DIR/clarity.js"
cp "$SCRIPT_DIR/static/access.js" "$DIST_DIR/access.js"

# Assemble unified styles.css (base + all enabled feature sheets + embed sheet).
CSS_FILES=(
  "$SCRIPT_DIR/static/styles.css"
  "$SCRIPT_DIR/static/shell.css"
  "$SCRIPT_DIR/static/reading.css"
  "$SCRIPT_DIR/static/find.css"
  "$SCRIPT_DIR/static/archive.css"
  "$SCRIPT_DIR/static/priority.css"
  "$SCRIPT_DIR/static/clarity.css"
  "$SCRIPT_DIR/static/embed.css"
)
: > "$DIST_DIR/styles.css"
for css in "${CSS_FILES[@]}"; do
  if [[ -f "$css" ]]; then
    cat "$css" >> "$DIST_DIR/styles.css"
    printf '\n' >> "$DIST_DIR/styles.css"
  fi
done

for required in index.html boot.js styles.css pioneer_hub_ui.js pioneer_hub_ui_bg.wasm priority.js clarity.js access.js; do
  if [[ ! -f "$DIST_DIR/$required" ]]; then
    echo "error: missing expected dist artifact: $DIST_DIR/$required" >&2
    exit 1
  fi
done

echo "== pioneer-hub-ui: built $DIST_DIR cleanly"
ls -lh "$DIST_DIR"
