import fs from 'node:fs'; import assert from 'node:assert/strict';
const [wasm,result]=process.argv.slice(2);
const m=new WebAssembly.Module(fs.readFileSync(wasm));assert.deepEqual(WebAssembly.Module.imports(m),[]);
const k=new WebAssembly.Instance(m).exports;
assert.equal(k.begin_series(3),1);assert.deepEqual([100,101,104].map(v=>k.push_close(v)),[2,2,0]);assert(Math.abs(k.ema()-305/3)<1e-9);
const rows=JSON.parse(fs.readFileSync(result)).final;
assert.deepEqual(rows.map(x=>x.bar.close/10000),[102,104,106,105]);
assert.equal(k.begin_series(3),1);assert.deepEqual(rows.map(x=>k.push_close(x.bar.close/10000)),[2,2,0,0]);assert.equal(k.ema(),104.5);assert.equal(k.sma(),105);
console.log('PASS original RND-001 Wasm: no imports; D1 EMA=305/3, recovered closed sequence EMA=104.5, SMA=105. No production signal or ordering claim.');
