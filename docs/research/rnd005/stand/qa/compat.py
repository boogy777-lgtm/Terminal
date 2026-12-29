"""Hydrate only prior projections whose fields have actual synthetic inputs/results."""
import json,sys,subprocess
from pathlib import Path
from datetime import datetime
old=Path(sys.argv[1]).resolve();r=json.loads(Path(sys.argv[2]).read_text());original=json.loads(Path('fixtures/original-financial.json').read_text());local=json.loads(Path('fixtures/local-controls.json').read_text())
fixture=json.loads((old/'fixtures/bt-cases.json').read_text());checks={x['id']:x for x in r['checks']}
def inp(id):return next(x['input'] for x in local+original if x['id']==id)
def actual(id):return checks[id]['actual'].get('ok',checks[id]['actual'].get('Ok'))
def timestamp(s):return int(datetime.fromisoformat(s.replace('Z','+00:00')).timestamp())
templates={f['tool']:f for f in fixture if f['id'].endswith('.valid')}
def project(tool,id,value,known_at=None):
 c=json.loads(json.dumps(templates[tool]));c['id']=id;c['row']['data']=value
 if known_at is not None:c['row']['known_at']=c['row']['as_of']=known_at
 return c
a=inp('F01-tick-derived');f=project('BT-02','R5.futures',{'tick':a['tick'],'tick_value':a['tick_value'],'margin':a['margin'],'trade':a['entry'],'currency':'RUB'})
a=inp('S01-lot-derived');s=project('BT-03','R5.shares',{'lot':a['lot'],'trade':a['entry'],'currency':'RUB','qty':int(actual('S01-lot-derived')[0])})
# Only the explicit estimated projection is marked estimated, not a confirmed coupon.
b=project('BT-04','R5.bond_estimate',{'face':'1000','remaining':'800','coupon':actual('B03-accrual-estimated')['accrued'],'amort':'0','ofr_day':'2025-05-31','pay_day':'2025-05-31','estimate':True},timestamp('2025-01-01T00:00:00Z'))
a=inp('O-expiry-matched');l=a['contracts'][0]['leg'];o=project('BT-05','R5.option',{'strike':l[1],'premium':l[2],'multiple':l[4],'option':l[0],'expiry':timestamp(a['expiry']+'T00:00:00Z'),'series':a['series']},timestamp(a['as_of']+'T00:00:00Z'))
a=r['history'][-1];i=a['input'];assert a['stage']=='final' and i['rate_unit']=='points'
p=project('BT-06','R5.funding_final',{'fund':i['rate'],'price':i['price'],'unit':i['multiplier'],'count':i['count'],'trade_day':a['scope']['period']},a['known_at'])
a=inp('A03');sav=project('BT-07','R5.savings',dict(capital=str(a[0]),annual=str(a[1]),monthly=str(a[2]),term=a[3],currency='RUB'))
hydrated=[f,s,b,o,p,sav];prior=[x for t,x in templates.items() if t not in {z['tool'] for z in hydrated}]
assert len(hydrated)==6 and len(prior)==6 # IV/option chain, calendar etc not hydrated.
out=subprocess.check_output(['cargo','run','--quiet','--offline','--locked','--','--stdin'],input=json.dumps(hydrated+prior),text=True,cwd=old)
checked=json.loads(out);assert len(checked)==12 and all(x['pass'] for x in checked),checked
print(json.dumps({'hydrated':hydrated,'actual':checked,'not_hydrated':[x['tool'] for x in prior]},indent=2))
