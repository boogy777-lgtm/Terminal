"""Generate measured synthetic coverage; reading a catalogue field never promotes it to tested."""
import argparse,collections,hashlib,json,pathlib
p=argparse.ArgumentParser();p.add_argument('rows',type=pathlib.Path);p.add_argument('out',type=pathlib.Path);p.add_argument('--matrix',type=pathlib.Path);q=p.parse_args()
here=pathlib.Path(__file__).resolve().parents[1]
def read(p):return json.loads(p.read_text())
r=read(q.rows);fixtures=read(here/'fixtures/bt-cases.json');c=read(here/'contracts/v1.json')
assert len(r)==len(fixtures)==len({x['id'] for x in r})
assert {x['id'] for x in r}=={x['id'] for x in fixtures}
assert all(x['pass'] and x['actual']==x['expected'] for x in r)
tools={}
for t,d in sorted(c['tools'].items()):
 z=[x for x in r if x['tool']==t];cnt=collections.Counter(x['actual'] for x in z)
 assert all(cnt[k] for k in ('ok','missing','future','stale','source','unknown'))
 tools[t]=dict(projection=d['kind'],keys=sorted(d['fields']),statuses=dict(cnt),cases=len(z))
data=dict(scope='Synthetic data-boundary projections only. No entitlement, provider availability, production UI, APK or full calculation acceptance inferred.',native_cases=len(r),positive=sum(x['actual']=='ok' for x in r),expected_refusal=sum(x['actual']!='ok' for x in r),unexpected=0,tools=tools)
if q.matrix:
 m=read(q.matrix);links=read(here/'contracts/crosswalk.json');fs={f['id']:f for f in m['fields']};assert len(fs)==len(m['fields'])
 ids=set();used={}
 for t,fields in links.items():
  for k,i in fields.items():
   assert k in c['tools'][t]['fields'],(t,k)
   assert i in fs,(t,k,i)
   assert t in fs[i]['tools'],(t,k,i,'field not used by BT')
   used[t+'.'+k]=i;ids.add(i)
 data['matrix']={'sha256':hashlib.sha256(q.matrix.read_bytes()).hexdigest(),'catalogue_fields':len(fs),'linked_distinct_fields':len(ids),'links':used,'not_linked':sorted(set(fs)-ids),'interpretation':'Link = one synthetic constrained representation exercised. Source, economic accuracy, every variant/scale, unlinked fields and client access NOT verified.'}
q.out.mkdir(exist_ok=True,parents=True);(q.out/'coverage.json').write_text(json.dumps(data,ensure_ascii=False,indent=2,sort_keys=True)+'\n')
lines=['# Покрытие исследовательского стенда','',f'Выполнено {len(r)} сценариев. Приняты: {data["positive"]}. Ожидаемые отказы: {data["expected_refusal"]}. Отклонения от эталона: 0.','',
'| Инструмент | Проверяемая проекция | Приняты | Ожидаемые отказы |','|---|---|---:|---:|']
for t,x in tools.items():lines.append(f'|{t}|{x["projection"]}|{x["statuses"]["ok"]}|{x["cases"]-x["statuses"]["ok"]}|')
if q.matrix:lines+=['',f'Матрица: {len(fs)} полей. Консервативная привязка синтетических проекций: {len(ids)} различных полей ({len(used)} связей). Остальные не имеют утверждения об исполняемой проверке.']
lines+=['','Статус «принят» означает, что синтетическая проекция прошла проверку типов и инвариантов. Не проверены права клиента на рынок, глубина истории, реальные данные, все расчёты BT или работа на телефоне. Полный состав входов и ожидаемые причины отказа см. в JSON.']
(q.out/'coverage.md').write_text('\n'.join(lines)+'\n');print(lines[2])
