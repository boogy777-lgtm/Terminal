import json,sys,sqlite3
from pathlib import Path
from fractions import Fraction
from datetime import datetime
d=json.loads(Path(sys.argv[1]).read_text());legacy=json.loads(Path('fixtures/original-financial.json').read_text());ext=json.loads(Path('fixtures/extended.json').read_text());local=json.loads(Path('fixtures/local-controls.json').read_text())
def equal(a,b,t=Fraction(0)):
 if isinstance(a,list) and isinstance(b,list):return len(a)==len(b) and all(equal(x,y,t) for x,y in zip(a,b))
 if isinstance(a,dict) and isinstance(b,dict):return a.keys()==b.keys() and all(equal(a[k],b[k],t) for k in a)
 if isinstance(a,(str,int)) and isinstance(b,(str,int)) and not isinstance(a,bool) and not isinstance(b,bool):
  try:return abs(Fraction(a)-Fraction(b))<=t
  except (ValueError,ZeroDivisionError):pass
 return a==b
checks={x['id']:x for x in d['checks']};assert len(checks)==85 and all(x['pass'] for x in checks.values())
for c in legacy:assert equal(checks[c['id']]['actual']['Ok'],c['expected'],Fraction(1,10**8)),c
for c in ext['cases']+local:assert equal(checks[c['id']]['actual'],c['expected']),c
def time(s):return int(datetime.fromisoformat(s.replace('Z','+00:00')).timestamp())
fixture=ext['revisions'];expected=[]
for i in [0,1,3]:
 v=fixture['observations'][i];scope={'profile':'LAB','source':'SYNTHETIC','scenario':'LAB-2-LONG','instrument':v['instrument'],'currency':v['settlement_currency'],'period':v['period']}
 input={k:v[k] for k in ('side','count','multiplier','price','rate_unit','rate','stage')};input['currency']=v['settlement_currency']
 expected.append(dict(scope=scope,stage=v['stage'],revision=v['revision'],event_at=time(v['event_at']),published_at=time(v['published_at']),known_at=time(v['received_at']),input=input))
assert d['history']==expected
db=sqlite3.connect('file:'+str(Path(sys.argv[2]).resolve())+'?mode=ro',uri=True)
actual=db.execute('SELECT profile,source,scenario,instrument,currency,period,stage,revision,event_at,published_at,known_at,data FROM funding ORDER BY known_at,stage,revision').fetchall()
for a,e in zip(actual,expected,strict=True):
 assert a[:-1]==tuple(e['scope'][k] for k in ('profile','source','scenario','instrument','currency','period'))+tuple(e[k] for k in ('stage','revision','event_at','published_at','known_at'))
 assert json.loads(a[-1])==e
assert db.execute('pragma integrity_check').fetchone()==('ok',)
for q,v in zip(d['queries'],fixture['queries'],strict=True):
 assert equal(q['actual'],v['expected']);assert q['visible']==[r for r in expected if r['known_at']<=time(q['cutoff'])]
assert [v['accepted'] for v in d['events']]==[1,1,0,1,0] and d['duplicate_after_reopen']
print('PASS independent Fraction comparison: 25 original, 23 extended, 26 local controls; SQLite exact context/stage/time/rate, 3 immutable versions, 5 events and 6 as-of, duplicate after reopen.')
