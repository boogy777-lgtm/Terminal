import fs from 'node:fs';
import assert from 'node:assert/strict';
const [binary,cases]=process.argv.slice(2);
const m=new WebAssembly.Module(fs.readFileSync(binary));assert.deepEqual(WebAssembly.Module.imports(m),[]);
const k=new WebAssembly.Instance(m).exports;const fixture=JSON.parse(fs.readFileSync(cases));
assert.equal(k.case_count(),fixture.length);assert.equal(k.mismatch_count(),0);
console.log(`PASS ${fixture.length} built-in Wasm rows; zero status mismatches; zero imports.`);
