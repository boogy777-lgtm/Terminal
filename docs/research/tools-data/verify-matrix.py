#!/usr/bin/env python3
"""Проверка состава контракта TOOLS-DATA; не проверяет достоверность внешних API."""
import argparse, collections, json, pathlib
p=argparse.ArgumentParser(); p.add_argument('matrix',type=pathlib.Path); args=p.parse_args()
j=json.loads(args.matrix.read_text(encoding='utf-8')); fields=j['fields']; refs=set(j['sources']); ids=[f['id'] for f in fields]
required={'id','tools','purpose','type','unit','precision','source','method','sdk','auth','permission','lag','depth','frequency','stream','offline','missing','synthetic','validation','evidence'}
assert len(ids)==len(set(ids)), 'duplicate field id'
all_tools={f'BT-{n:02d}' for n in range(1,13)}
counts=collections.Counter(); used_refs=set()
for f in fields:
 missing=required-set(f); assert not missing,(f['id'],missing)
 for k in required:
  assert f[k] is not None and f[k]!='' and f[k]!=[],(f['id'], k,'empty value')
 assert isinstance(f['source'],list) and set(f['source'])<=refs,(f['id'],'unknown source')
 assert set(f['tools'])<=all_tools and f['tools'],(f['id'],'unknown tool')
 used_refs.update(f['source']); counts.update(set(f['tools']))
assert set(counts)==all_tools,counts
assert set(j['tools'])==all_tools
for tool in all_tools:
 actual={f['id'] for f in fields if tool in f['tools']}
 assert actual==set(j['tools'][tool]['fields']),(tool,'tool/field cross-index mismatch')
print(f'PASS: {len(ids)} unique fields, {len(refs)} sources, {len(used_refs)} referenced sources, 12/12 tools, required metadata present')
print('Rows by tool:', ', '.join(f'{k}={counts[k]}' for k in sorted(counts)))
print('This is a structural completeness check, not provider or client entitlement verification.')
