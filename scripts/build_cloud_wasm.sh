#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT_DIR/crates/animus-crypto-wasm/Cargo.toml"
OUT_DIR="$ROOT_DIR/cloud/src/wasm"
OUT_WASM="$OUT_DIR/animus_crypto_wasm.wasm"

if ! rustup target list --installed | grep -qx "wasm32-unknown-unknown"; then
  echo "error: rustup target 'wasm32-unknown-unknown' is not installed." >&2
  echo "Install it via: rustup target add wasm32-unknown-unknown" >&2
  exit 1
fi

cargo build \
  --manifest-path "$MANIFEST" \
  --target wasm32-unknown-unknown \
  --release \
  --lib \
  --no-default-features

RAW_WASM="$ROOT_DIR/crates/animus-crypto-wasm/target/wasm32-unknown-unknown/release/animus_crypto_wasm.wasm"
if [[ ! -f "$RAW_WASM" ]]; then
  echo "error: expected wasm artifact not found at $RAW_WASM" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
if command -v wasm-opt >/dev/null 2>&1; then
  wasm-opt -Oz "$RAW_WASM" -o "$OUT_WASM"
else
  cp "$RAW_WASM" "$OUT_WASM"
fi

echo "Built Cloudflare Worker PQC WASM module: $OUT_WASM ($(wc -c < "$OUT_WASM") bytes)"
