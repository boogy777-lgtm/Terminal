// Inputs are produced by bridge.py from hash-pinned synthetic archives, never from a network.
import fs from 'node:fs';
import assert from 'node:assert/strict';
const [wasmFile,payloadFile]=process.argv.slice(2);
const mod=new WebAssembly.Module(fs.readFileSync(wasmFile));
assert.deepEqual(WebAssembly.Module.imports(mod),[]);
const k=new WebAssembly.Instance(mod,{}).exports;
const {symbol,closes,source,venue,last}=JSON.parse(fs.readFileSync(payloadFile));
assert.deepEqual([symbol,source,venue,last],['ALFA@MISX','FINAM','TQBR','104.25']);
assert.deepEqual(closes,['100','101','104']);
assert.equal(k.begin_series(3),1);
assert.deepEqual(closes.map(x=>k.push_close(Number(x))),[2,2,0]);
assert(Math.abs(k.sma()-305/3)<1e-9);assert(Math.abs(k.ema()-305/3)<1e-9);
assert(Number.isNaN(k.option_pnl(100,100,4,0,1,10)));assert.equal(k.option_pnl(110,100,4,2,1,10),120);
assert.deepEqual([99,100,101].map(s=>k.option_pnl(s,90,11,4,1,10)+k.option_pnl(s,100,4,-1,-1,10)),[-50,0,40]);
assert.deepEqual([100000,4000].map(x=>k.futures_size(x)),[10,0]);
console.log('PASS actual ZIP Wasm (zero imports), RND-002 synthetic provider → RND-001 EMA/SMA 305/3, F01/F04 and O01/O07 payout. No claim about O07 root-finding.');
