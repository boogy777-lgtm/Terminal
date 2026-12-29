"""Independent SQLite reader and Decimal oracle (no dependence on Rust model's read SQL)."""
import json,sys,sqlite3,datetime as dt
from decimal import Decimal
from pathlib import Path
out=Path(sys.argv[1]);db=sqlite3.connect('file:'+str(Path(sys.argv[2]).resolve())+'?mode=ro',uri=True)
fixture=json.loads(Path('fixtures/wire-cases.json').read_text())
d=json.loads(out.read_text());assert len(d['wire'])==15 and all(x['pass'] for x in d['wire'])
def time(s):return int(dt.datetime.fromisoformat(s.replace('Z','+00:00')).timestamp())
def q(v,n):return int(Decimal(v)*10**n)
def expected(b,revision,known):
 return (b['start'] if isinstance(b['start'],int) else time(b['start']),b['end'] if 'end' in b else time(b['end_exclusive']),*[q(b[k],4) for k in ('open','high','low','close')],q(b['volume'],0),revision,known)
source=fixture['transcript'];first,corrected=source['operations'][0],source['operations'][4]
latest=[]
for r in source['final_rows']:
 latest.append(expected(r,r['local_revision'],time(first['received_at'] if r['start']=='2027-01-05T20:50:00Z' else corrected['received_at'])))
old={'start':'2027-01-05T20:55:00Z','end_exclusive':'2027-01-05T21:00:00Z','open':'102','high':'105','low':'101','close':'103','volume':'0'}
all_versions=sorted(latest+[expected(old,1,time(first['received_at']))])
key=('alpha','FINAM','LAB@MISX','LABB',300,'raw-share','RUB','lab-v1')
rows=db.execute('SELECT profile,source,symbol,board,interval,price_basis,currency,calendar,start,end,open,high,low,close,volume,revision,known_at FROM bars ORDER BY start,revision').fetchall()
assert all(r[:8]==key for r in rows)
assert sorted(r[8:] for r in rows)==all_versions
# Independent scan chooses latest locally known revision, without window function.
def asof(t):
 vals={}
 for r in rows:
  if r[-1]<=t:vals[r[8]]=r[8:]
 return sorted(vals.values())
assert asof(time(first['received_at']))==[latest[0],expected(old,1,time(first['received_at']))]
assert asof(time(corrected['received_at']))==latest
def packed(r):
 b=r['bar'];return tuple([b[k] for k in ('start','end','open','high','low','close','volume')]+[r['revision'],r['known_at']])
assert [packed(r) for r in d['final']]==latest
assert db.execute('pragma integrity_check').fetchone()==('ok',)
print('PASS independent SQLite: exact 8-component identity + start; 5 immutable rows, 4 distinct starts; full OHLCV/revision/known_at equality, old vs corrected as-of, integrity_check.')
# Session's supplied trade-date labels (two windows straddling civil midnight Moscow);
# not inferred calendar or exchange date from UTC.
windows=fixture['calendar']['windows']
assert len(windows)==2 and {w['trade_date'] for w in windows}=={'2027-01-06'}
for r in latest:
 assert len([w for w in windows if time(w['start'])<=r[0] and r[1]<=time(w['end_exclusive'])])==1
print('PASS calendar reference: all four slots resolve to one supplied trading-date label 2027-01-06; 21:00 scheduled break absent. Calendar label is reference data, not inferred from wire.')
