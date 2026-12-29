#!/usr/bin/env python3
"""Independent comparison of the Rust/SQLite laboratory with the Python FUTOI oracle."""
from pathlib import Path
import argparse, json, sqlite3
p=argparse.ArgumentParser();p.add_argument('oracle_dir',type=Path);p.add_argument('rust_report',type=Path);p.add_argument('--sqlite',type=Path);a=p.parse_args()
read=lambda p:json.loads(p.read_text())
o=read(a.oracle_dir/'oracle-report.json'); r=read(a.rust_report); f=read(a.oracle_dir/'fixtures/runner-cases.json'); d=read(a.oracle_dir/'fixtures/futoi-cases.json');assert o['all_passed'] is True
get=lambda al:{x['id']:x for x in al}
actual=get(r['replay']); cases=get(f['cases']); expected=get(o['events']); assert set(actual)==set(cases)==set(expected)
seen={}
for event in o['events']:
    id=event['id']; e=cases[id];res=actual[id]['result']
    if event['rejected']:
        assert res=={'Err':event['reason']},(id,res,event)
        continue
    assert 'Ok' in res and len(res['Ok'])==event['accepted'],(id,res,event)
    wire=e['expected']['rows']
    for result in res['Ok']:
        row=result['row'];assert row in wire,(id,row,wire)
        key=(e['channel'],row['family'],row['group'],row['trade_session_date'],row['exchange_time'],row['sess_id']);versions=seen.setdefault(key,[]);assert result['revision']==len(versions)+1;versions.append(result)
    assert len(wire)-len(res['Ok'])==event.get('duplicates',0),(id,wire,res,event)
assert len(seen)==o['unique_keys'] and sum(map(len,seen.values()))==o['immutable_revisions']
queries=get(r['queries']);assert set(queries)==set(x['id'] for x in o['queries']+o['deltas'])
for e in o['queries']+o['deltas']:assert queries[e['id']]['result']==e['result'],(e,queries[e['id']])
for channel,history in r['history'].items():
    obs=[v for k,vs in seen.items() if k[0]==channel for v in vs];assert sorted(obs,key=lambda x:json.dumps(x,sort_keys=True))==sorted(history,key=lambda x:json.dumps(x,sort_keys=True)),channel
assert r['duplicate_after_reopen'] is True
assert [{'id':x['id'],'result':x['result']} for x in r['daily_oracle']]==o['daily_controls']
assert all(x['pass'] for x in r['daily_oracle']) and all(x['pass'] for x in r['daily'])
assert next(x['missing'] for x in r['pure'] if x['id']=='schedule-missing')==o['missing']
assert {(x['contract'],x['expiry'],x['oi']) for x in r['oi']}=={(x['secid'],x['expiry'],x['oi']) for x in d['context']['series']}
for e in r['pure']:assert e['pass'] is True
for e in o['deltas']:assert get(r['pure'])[e['id']]['explicit_gap']==e['explicit_gap']
if a.sqlite:
  db=sqlite3.connect(a.sqlite);assert db.execute('pragma integrity_check').fetchone()==('ok',)
  records=db.execute('SELECT channel,revision,data FROM futoi').fetchall();assert len(records)==o['immutable_revisions']
  actual_rows=[(ch,rev,json.loads(raw)) for ch,rev,raw in records];expected_rows=[(k[0],x['revision'],x['row']) for k,vs in seen.items() for x in vs];assert sorted(actual_rows,key=lambda x:json.dumps(x,sort_keys=True))==sorted(expected_rows,key=lambda x:json.dumps(x,sort_keys=True))
  assert set(db.execute('SELECT family,contract,expiry,oi FROM oi'))=={('XZ',x['secid'],x['expiry'],x['oi']) for x in d['context']['series']}
  print('PASS: independent SQLite readback of all immutable rows and separate series OI; integrity_check.')
print(f"PASS: {len(expected)} exact ingestion outcomes, {len(o['queries'])} as-of results, {len(o['deltas'])} deltas, {len(seen)} keys, {sum(map(len,seen.values()))} immutable rows and 2 distinct OI series; six daily oracle cases; duplicates after reopen.")
