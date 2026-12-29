#!/usr/bin/env python3
"""Independent bridge to the previous synthetic TOOLS-DATA v1 contract."""
import argparse, copy, datetime as dt, json, subprocess
from pathlib import Path
p=argparse.ArgumentParser();p.add_argument('oracle_dir',type=Path);p.add_argument('rust_report',type=Path);p.add_argument('old_fixture',type=Path);p.add_argument('validator',type=Path);a=p.parse_args()
load=lambda p: json.loads(p.read_text())
r=load(a.rust_report); f=load(a.oracle_dir/'fixtures/futoi-cases.json'); old=load(a.old_fixture)
q={x['id']:x for x in f['queries']}; out={x['id']:x['result'] for x in r['queries']}; prior=[copy.deepcopy(x) for x in old if x['id'].endswith('.valid')]; assert {x['tool'] for x in prior}=={f'BT-{i:02}' for i in range(1,13)}
template=next(x for x in prior if x['tool']=='BT-10')
stamp=lambda s:int(dt.datetime.fromisoformat(s.replace('Z','+00:00')).timestamp())
new=[]; absent=[]
for key,entry in q.items():
    data=out[key]
    if data is None:
        absent.append(key)
        continue
    h=copy.deepcopy(template);h['id']='RND004.'+key;row=h['row'];row.update(source='SYNTHETIC',board='DEMO',instrument='XZ',known_at=stamp(data['known_at']),as_of=stamp(entry['cutoff']),ttl=15*86400)
    versions=[x for x in r['history'][entry['channel']] if x['row']['group']==entry['group'] and x['row']['exchange_time']==stamp(entry['effective_at']) and x['row']['known_at']<=stamp(entry['cutoff'])]; selected=max(versions,key=lambda x:x['revision']);assert selected['revision']==data['revision']
    row['data']={'family':selected['row']['family'],'category':{'FIZ':'individual','YUR':'legal'}[entry['group']],'long':data['long'],'short':-data['short'],'trade_day':selected['row']['trade_session_date']}
    new.append(h)
assert 'missing-other-group' in absent and 'separate-series-no-group' in absent and 'second-series-no-group' in absent
assert len(new)==6
run=subprocess.run([str(a.validator.resolve()),'--stdin'],input=json.dumps(prior+new),text=True,capture_output=True,check=True)
results=json.loads(run.stdout);assert len(results)==len(prior+new) and all(x['pass'] and x['actual']=='ok' for x in results)
print(json.dumps({'prior_projection_count':len(prior),'new_bt10_count':len(new),'missing_not_projected':absent,'new_bt10_rows':new,'validation':results},ensure_ascii=False,indent=2))
