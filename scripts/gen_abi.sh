#!/usr/bin/env bash
# Regenerates the committed ABI snapshots in abis/ from freshly built wasm.
# The backend builds against these files; CI fails if they drift from the code.
set -euo pipefail
export LC_ALL=C LANG=C
cd "$(dirname "$0")/.."

stellar contract build >/dev/null 2>&1

for wasm in "${CARGO_TARGET_DIR:-target}"/wasm32v1-none/release/stargate_*.wasm; do
  name="$(basename "$wasm" .wasm)"
  name="${name#stargate_}"
  stellar contract info interface --wasm "$wasm" --output json-formatted > "abis/${name}.json"
  echo "abis/${name}.json"
done
