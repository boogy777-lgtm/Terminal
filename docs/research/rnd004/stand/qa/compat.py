"""Hydrate BT-10 projections from actual immutable journal, not a purported provider connection."""
import json,sys,subprocess
from pathlib import Path
old=Path(sys.argv[1]).resolve();r=json.loads(Path(sys.argv[2]).read_text())
fixtures=json.loads((old/'fixtures/bt-cases.json').read_text())
template=next(f for f in fixtures if f['id']=='BT-10.valid')
def project(row,id):
 return dict(id=id,tool='BT-10',expected='ok',row=dict(kind='participant_report',source='SYNTHETIC',board='LAB',instrument='DEMO-'+row['family'],known_at=row['known_at'],as_of=row['known_at'],ttl=86400,data=dict(family=row['family'],category={'FIZ':'individual','YUR':'legal'}[row['group']],long=row['long'],short=-row['short_signed'],trade_day=row['trade_session_date'])))
rows=[project(v['row'],f'{channel}.{idx}') for channel,h in r['history'].items() for idx,v in enumerate(h)]
assert len(rows)==7 and [x['row']['data']['short'] for x in rows].count(20)>=1
assert all(x['row']['data']['short']>=0 for x in rows)
# One missing group at 20:55 and two contract projections legitimately remain absent.
for id in ['missing-other-group','separate-series-no-group','second-series-no-group']:
 assert next(x for x in r['queries'] if x['id']==id)['result'] is None
# Old contract refuses signed short passed to magnitude field; no silent double-negation.
negative=json.loads(json.dumps(rows[0]));negative.update(id='signed-short-invalid',expected='range');negative['row']['data']['short']=-1
# Prior 11 valid static projection fixtures retained, with hydrated BT-10 as twelfth.
prior=[x for x in fixtures if x['id'].endswith('.valid') and x['tool']!='BT-10']
payload=prior+rows+[negative]
out=subprocess.check_output(['cargo','run','--quiet','--offline','--locked','--','--stdin'],input=json.dumps(payload),text=True,cwd=old)
checked=json.loads(out);assert len(checked)==19 and all(x['pass'] for x in checked)
print(json.dumps({'pass':True,'bt10_hydrated':rows,'negative':negative,'actual':checked},ensure_ascii=False,indent=2))
