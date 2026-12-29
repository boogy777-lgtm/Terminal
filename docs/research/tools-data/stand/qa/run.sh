#!/usr/bin/env bash
# One-time prerequisites in README; this phase never fetches anything.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_NET_OFFLINE=true
dest=${TD_REPORT_DIR:-evidence}
mkdir -p "$dest"
cargo test --locked --offline
cargo build --locked --offline
tgt=$(cargo metadata --offline --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
runner=()
if [[ -n ${TD_SOCKET_GUARD:-} ]]; then runner=(python3 -B "$TD_SOCKET_GUARD"); fi
python3 -B qa/cli_rejections.py "$tgt/debug/tools-data-check"
"${runner[@]}" "$tgt/debug/tools-data-check" > "$dest/rows.json"
python3 -B qa/coverage.py "$dest/rows.json" "$dest" "$@"
python3 -B qa/financial.py
cargo build --offline --locked --release --lib --target wasm32-unknown-unknown
node qa/wasm-check.mjs "$tgt/wasm32-unknown-unknown/release/tools_data_check.wasm" fixtures/bt-cases.json
