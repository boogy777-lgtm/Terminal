#!/usr/bin/env python3
"""Independent cross-check of SQLite/Rust replay vs the separately authored fixtures."""
import argparse, datetime as dt, json
from decimal import Decimal
from pathlib import Path
p=argparse.ArgumentParser(); p.add_argument('wire_fixture',type=Path);p.add_argument('oracle_report',type=Path);p.add_argument('rust_report',type=Path); a=p.parse_args()
wire=json.loads(a.wire_fixture.read_text());oracle=json.loads(a.oracle_report.read_text());rs=json.loads(a.rust_report.read_text());assert oracle['all_passed'] is True
expected=wire['transcript']['final_rows'];observed=rs['final'];assert len(expected)==len(observed)==oracle['transcript']['final_rows']==4
f=lambda s:int(dt.datetime.fromisoformat(s.replace('Z','+00:00')).timestamp()) if isinstance(s,str) else s
for e,r in zip(expected,observed):
 b=r['bar'];assert b['start']==f(e['start']),(e,r)
 if 'end' in e:assert b['end']==f(e['end']),(e,r)
 else:assert b['end']==f(e['start'])+300
 for k in ('open','high','low','close'):
  assert Decimal(b[k])/10000==Decimal(e[k]),(k,e,r)
 assert Decimal(b['volume'])==Decimal(e['volume']),(e,r)
 assert r['revision']==e['local_revision'],(e,r)
assert rs['reopened'] is True and rs['duplicate_after_reopen'] is True
assert len(rs['wire'])==len(oracle['wire_cases'])==15
wire_cases={r['id']:r for r in wire['cases']}
for r,o in zip(rs['wire'],oracle['wire_cases']):
 assert r['id']==o['id'] and r['pass'] and o['matched'],(r,o)
 assert ('Ok' in r['observed'])==(o['status']=='ok'),(r,o)
 e=wire_cases[r['id']]['expected']
 if e['status']!='ok':continue
 v=r['observed']['Ok']
 if 'bars' in e:
  assert len(v)==len(e['bars'])
  for x,y in zip(v,e['bars']):
   assert x['start']==f(y['start']) and x['end']==f(y['end'])
   for k in ('open','high','low','close'):assert Decimal(x[k])/10000==Decimal(y[k])
   assert Decimal(x['volume'])==Decimal(y['volume'])
 else:
  q=e['quote']
  for k in ('last','bid','ask'):
   assert (v[k] is None) if q[k] is None else Decimal(v[k])/10000==Decimal(q[k])
  for k in ('bid_time','ask_time'):
   assert (v[k] is None) if q[k] is None else v[k]==f(q[k])
  for k in ('volume','turnover'):assert Decimal(v[k])==Decimal(q[k])
print('PASS: 4 exact SQLite final rows vs independent expected keys/OHLCV/revisions; reopened; 15 wire cases.')
print('Comparison verifies laboratory checkpoints only, not exchange finality or live delivery.')
