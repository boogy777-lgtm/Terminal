"""Independent readback of durable journals, exact raw keys/fields; no Rust read implementation."""
import json,sys,sqlite3
from pathlib import Path
e=json.loads(Path(sys.argv[1]).read_text());o=json.loads(Path('fixtures/oracle-report.json').read_text());f=json.loads(Path('fixtures/runner-cases.json').read_text())
assert len(e['pure'])==54 and all(r['pass'] for r in e['pure'])
for a,b in zip(e['replay'],o['events'],strict=True):
 for k in ('id','accepted','rejected'):assert a[k]==b[k],(a,b)
 assert a['duplicates']==b.get('duplicates',0)
 if a['rejected']:assert a['result']['Err']==b['reason']
assert e['queries']==[{'id':a['id'],'result':a['result'],'explicit_gap':a.get('explicit_gap',False)} for a in o['queries']+o['deltas']]
assert [{'id':r['id'],'result':r['result']}for r in e['daily_oracle']]==o['daily_controls']
checks={a['id']:a for a in e['pure']}
assert checks['schedule-missing']['missing']==o['missing']
# Independent expected immutable versions from oracle-accepted rows in order.
journal={}
for case,status in zip(f['cases'],o['events'],strict=True):
 if not status['accepted']:continue
 for r in case['expected']['rows']:
  key=(case['channel'],r['family'],r['group'],r['trade_session_date'],r['exchange_time'],r['sess_id'])
  versions=journal.setdefault(key,[]);versions.append(r)
db=sqlite3.connect('file:'+str(Path(sys.argv[2]).resolve())+'?mode=ro',uri=True)
actual=db.execute('SELECT profile,source,venue,calendar,channel,family,clgroup,trade_session_date,exchange_time,sess_id,revision,publication,known_at,data FROM futoi ORDER BY channel,family,clgroup,trade_session_date,exchange_time,sess_id,revision').fetchall()
expected=[('lab-profile','MOEX/FUTOI','MISX','lab-futoi-v1',*key,rev,r['publication'],r['known_at'],r) for key,rs in journal.items() for rev,r in enumerate(rs,1)]
assert sorted([(*row[:-1],json.loads(row[-1])) for row in actual],key=lambda r:r[:-1])==sorted(expected,key=lambda r:r[:-1])
assert len(journal)==6 and len(actual)==7
readback={}
for row in actual:readback.setdefault(row[4],[]).append({'row':json.loads(row[-1]),'revision':row[10]})
assert readback==e['history']
oi=db.execute('SELECT profile,source,venue,calendar,channel,family,contract,expiry,received_at,oi FROM oi ORDER BY contract').fetchall()
expected=[('lab-profile','SYNTHETIC/OI','MISX','lab-futoi-v1','fixture','XZ',r['contract'],r['expiry'],r['received_at'],r['oi']) for r in e['oi']]
assert oi==expected and [(r[6],r[-1]) for r in oi]==[('XZH7',40),('XZM7',60)]
assert db.execute('pragma integrity_check').fetchone()==('ok',)
print('PASS independent SQLite: 6 complete identities, 7 immutable FUTOI revisions, all source fields and known_at; OI 40 and 60 separate fixture series; as-of (14), intraday delta (4), day controls (6), per-event reason and counts match independent oracle; scheduled break not missing.')
