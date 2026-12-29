#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_NET_OFFLINE=true
dest=${R5_REPORT_DIR:-evidence};mkdir -p "$dest"
work=$(mktemp -d);trap 'rm -rf "$work"' EXIT
: "${R5_SOCKET_GUARD:?path to verified RND-002 tests/offline.py required}"
cargo test --locked --offline --no-run --message-format json > "$work/tests"
python - "$work/tests" "$R5_SOCKET_GUARD" <<'PY'
import json,subprocess,sys
fs=[json.loads(l)for l in open(sys.argv[1])];ex=[x['executable'] for x in fs if x.get('executable') and x.get('profile',{}).get('test')]
for e in ex:subprocess.run([sys.executable,'-B',sys.argv[2],e,'--test-threads=1'],check=True)
PY
cargo build --offline --locked --example replay
tgt=$(cargo metadata --offline --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
python3 -B "$R5_SOCKET_GUARD" "$tgt/debug/examples/replay" "$work/lab.sqlite" > "$dest/replay.json"
python3 -B qa/verify.py "$dest/replay.json" "$work/lab.sqlite"
cargo build --offline --locked --no-default-features --release --lib --target wasm32-unknown-unknown
node -e 'const fs=require("fs"),assert=require("assert/strict"),m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));assert.deepEqual(WebAssembly.Module.imports(m),[]);const k=new WebAssembly.Instance(m).exports;assert.equal(k.case_count(),85);assert.equal(k.mismatch_count(),0);const r=JSON.parse(fs.readFileSync(process.argv[2]));assert.equal(BigInt.asUintN(64,k.result_fingerprint()).toString(),r.fingerprint);console.log("PASS Wasm exact-output fingerprint: 85/85, no imports")' "$tgt/wasm32-unknown-unknown/release/rnd005_cashflow.wasm" "$dest/replay.json"
