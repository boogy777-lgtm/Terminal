#!/usr/bin/env python3
"""Independent exact numeric and time-slice comparison; never calls market endpoints."""
from pathlib import Path
from fractions import Fraction
from datetime import datetime
import argparse,json,sqlite3
p=argparse.ArgumentParser();p.add_argument('oracle_dir',type=Path);p.add_argument('rust_report',type=Path);p.add_argument('--sqlite',type=Path);a=p.parse_args()
load=lambda p:json.loads(p.read_text()); old=load(a.oracle_dir/'fixtures/financial.json'); ext=load(a.oracle_dir/'fixtures/extended.json'); report=load(a.rust_report)
def same(a,b,tol=Fraction(0)):
    if isinstance(a,list) and isinstance(b,list):return len(a)==len(b) and all(same(x,y,tol) for x,y in zip(a,b))
    if isinstance(a,dict) and isinstance(b,dict):return a.keys()==b.keys() and all(same(a[k],b[k],tol) for k in a)
    if a is None or b is None or isinstance(a,bool) or isinstance(b,bool):return a==b
    try:return abs(Fraction(str(a))-Fraction(str(b)))<=tol
    except (ValueError,ZeroDivisionError):return a==b
cases=report if isinstance(report,list) else report['checks']; actual={x['id']:x for x in cases}; assert len(actual)==len(cases)
oracle=load(a.oracle_dir/'oracle-report.json');assert oracle['all_passed'] is True
assert {x['id'] for x in oracle['prior']}=={x['id'] for x in old}
assert {x['id'] for x in oracle['extended']}=={x['id'] for x in ext['cases']}
for x in oracle['prior']:assert same(actual[x['id']]['actual']['Ok'],x['result'],Fraction(1,100000000)),x
for x in oracle['extended']:assert same(actual[x['id']]['actual'],x['result']),x
for q,e in zip(report['queries'],oracle['funding_journal']['queries'],strict=True):assert q['cutoff']==e['cutoff'] and same(q['actual'],e['result'])
assert oracle['funding_journal']['unique_observations']==ext['revisions']['expected_unique']
for e in old:
    r=actual[e['id']]; assert r['pass'] and 'Ok' in r['actual'];assert same(r['actual']['Ok'],e['expected'],Fraction(1,100000000)),(e,r)
for e in ext['cases']:
    r=actual[e['id']];assert r['pass'];assert same(r['actual'],e['expected']),(e,r)
for i,e in enumerate(ext['revisions']['queries'],1):
    r=actual[f'asof-{i}'];assert r['pass'] and same(r['actual'],e['expected']),(e,r)
assert all(x['pass'] for x in cases)
seen=[]
for i,e in enumerate(ext['revisions']['observations'],1):
    r=actual[f'revision-{i}'];assert r['pass']; expected=0 if e in ext['revisions']['observations'][:i-1] else 1
    assert len(r['actual'])==expected,(e,r)
    for ob in r['actual']:
       assert ob['stage']==e['stage'] and ob['revision']==e['revision'];assert ob['scope']['instrument']==e['instrument'] and ob['scope']['period']==e['period'] and ob['scope']['currency']==e['settlement_currency']
       for key,j in [('event_at','event_at'),('published_at','published_at'),('known_at','received_at')]:assert ob[key]==int(datetime.fromisoformat(e[j].replace('Z','+00:00')).timestamp())
       for key in ['side','count','multiplier','price','rate_unit','rate','stage']:assert ob['input'][key]==e[key]
       seen.append(ob)
assert len(seen)==ext['revisions']['expected_unique']
assert report['duplicate_after_reopen'] is True
assert report['history']==seen
for q,e in zip(report['queries'],ext['revisions']['queries'],strict=True):
    assert q['cutoff']==e['cutoff'] and same(q['actual'],e['expected'])
    cutoff=int(datetime.fromisoformat(q['cutoff'].replace('Z','+00:00')).timestamp()); assert q['visible']==[v for v in seen if v['known_at']<=cutoff]
assert [e['accepted'] for e in report['events']]==[1,1,0,1,0]
if a.sqlite:
    db=sqlite3.connect(a.sqlite);assert db.execute('pragma integrity_check').fetchone()==('ok',)
    rows=[json.loads(x[0]) for x in db.execute('select data from funding')]
    assert sorted(rows,key=lambda x:json.dumps(x,sort_keys=True))==sorted(seen,key=lambda x:json.dumps(x,sort_keys=True));print('PASS independent SQLite: exact saved rows, stage, revision, timestamps and identity; integrity_check')
print(f'PASS {len(old)} original projections (named tolerance 1e-8), {len(ext["cases"])} extended exact scenarios, {len(ext["revisions"]["queries"])} as-of queries, {len(seen)} immutable funding observations.')
