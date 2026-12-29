#!/usr/bin/env bash
# Build the agent chat: the page's CSS (Tailwind 4 CLI), the page (dx 0.7.10), and the host.
# Pass --page-only (used by deploy/release) to skip the debug `cargo build -p host`.
set -euo pipefail
page_only=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --page-only) page_only=1 ;;
        *) echo "build.sh: unknown option $1 (supported: --page-only)" >&2; exit 1 ;;
    esac
    shift
done
cd "$(dirname "$0")"
# dx supplies its own compiler wrapper; the machine-wide sccache wrapper (~/.cargo/config.toml) cannot wrap dx.
export RUSTC_WRAPPER="" CARGO_BUILD_RUSTC_WRAPPER=""
# Default checkout for the optional native harness (with --dev) when a local harness-acp
# editable source is present. Public builds leave it unset so the binary names no build-machine path.
if [[ -z "${PIONEER_HARNESS_REPO+x}" ]]; then
    _default_harness_repo=""
    if [[ -f harness-acp/pyproject.toml ]]; then
        _default_harness_repo="$(sed -n 's/^harness[[:space:]]*=[[:space:]]*{[[:space:]]*path[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' harness-acp/pyproject.toml | head -n 1)"
    fi
    if [[ -n "$_default_harness_repo" && -d "$_default_harness_repo" ]]; then
        export PIONEER_HARNESS_REPO="$_default_harness_repo"
    else
        export PIONEER_HARNESS_REPO=""
    fi
fi
# The home folder the page shortens to `~` in paths it shows (the release archive's build leaves it out).
export PIONEER_HOME_SHORT=${PIONEER_HOME_SHORT-${HOME:-}}

echo "== tailwind"
( cd chat && { [[ -x node_modules/.bin/tailwindcss && ( ! -f package-lock.json || ! -f node_modules/.package-lock.json || ! package-lock.json -nt node_modules/.package-lock.json ) ]] || npm install --no-audit --no-fund --silent; } && ./node_modules/.bin/tailwindcss -i tailwind.input.css -o assets/tailwind.css --minify )

echo "== page (dx bundle, web, release)"
rm -rf chat/dist
# dx keeps every earlier build's hashed assets in its staging folder and copies them all out; start
# it clean so the page holds only this build's files (releases had grown to ~300 MB).
rm -rf target/dx/chat/release/web
( cd chat && dx bundle --platform web --release --out-dir dist )
install -D -m 644 chat/assets/dictation-worklet.js chat/dist/public/assets/dictation-worklet.js

echo "== page compressed (gzip, brotli)"
# The Gateway serves each asset precompressed when the browser takes it (remote lag, item 65: the 15.8 MB
# page code went uncompressed over Tailscale on every load; gzip 3.9 MB, brotli 2.7 MB). brotli where
# installed; gzip always.
for f in chat/dist/public/assets/*.wasm chat/dist/public/assets/*.js chat/dist/public/assets/*.css; do
    [[ -f "$f" ]] || continue
    gzip -9 -n -k -f "$f"
    if command -v brotli >/dev/null; then brotli -q 11 -k -f "$f"; fi
done

if [[ -x crates/pioneer-hub-ui/build-ui.sh ]]; then
    echo "== hub-ui (pioneer-hub-ui wasm bundle)"
    ./crates/pioneer-hub-ui/build-ui.sh
fi

if [[ $page_only == 1 ]]; then
    echo "== built: page chat/dist/public (page-only)"
else
    echo "== host"
    cargo build -p host
    echo "== built: page chat/dist/public, host target/debug/agent-chat-host"
fi
