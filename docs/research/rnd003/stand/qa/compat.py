"""Only exact handoffs. Uses original Wasm and previous 12 contract projections; no products."""
from decimal import Decimal
import base64,hashlib,json,pathlib,re,subprocess,tempfile,sys,zipfile
P=pathlib.Path
old=P(sys.argv[1]).resolve();art=P(sys.argv[2]).resolve();sim=P(sys.argv[3]).resolve();result=P(sys.argv[4]).resolve()
pins=json.loads((old/'contracts/artifacts.json').read_text())
for name,hash in pins.items():assert hashlib.sha256((art/name).read_bytes()).hexdigest()==hash
with tempfile.TemporaryDirectory() as tmp:
 t=P(tmp)
 with zipfile.ZipFile(art/'RND-002-source.zip') as ar:
  (t/'offline.py').write_bytes(ar.read('rnd002/tests/offline.py'))
  for n in ('history','stream'): assert ar.read('rnd002/fixtures/'+n+'.json')==P('fixtures/'+n+'.json').read_bytes()
  expected=json.loads(ar.read('rnd002/fixtures/cases.json'))['expected']
 def run(flag):return json.loads(subprocess.check_output([sys.executable,'-B',str(t/'offline.py'),str(sim),flag]))
 p=run('--provider');assert p['closes']==['100','101','104'];assert run('--matrix')==expected
 with zipfile.ZipFile(art/'terminal-analytics-0.1.0.zip') as ar:
  manifest=json.loads(ar.read('manifest.json'));js=ar.read(manifest['main'])
  wasm=re.findall(rb'["\'](AGFzbQ[A-Za-z0-9+/=]+)["\']',js);assert len(wasm)==1
  (t/'module.wasm').write_bytes(base64.b64decode(wasm[0],validate=True))
  assert len([r for r in manifest['contributes']['routes'] if re.fullmatch(r'bt-\d\d',r.get('path',''))])==12
 subprocess.run(['node',str(P('qa/compat.mjs').resolve()),t/'module.wasm',result],check=True)
 data=json.loads(result.read_text())['final']
 # Preserve exact previous envelope for all BT-01..12. Only two projections are hydrated
 # with RND-003 bar state; the ten other subjects remain previous static demo fixtures.
 rows=[r for r in json.loads((old/'fixtures/bt-cases.json').read_text()) if r['id'].endswith('.valid')]
 a=next(x for x in rows if x['tool']=='BT-01');b=data[-1];d=a['row']['data'];bar=b['bar']
 d.update({k:str(Decimal(bar[k])/10000) for k in ('open','high','low','close')});d.update(start=bar['start'],end=bar['end'],revision=b['revision'],vol=bar['volume']);a['row'].update(known_at=b['known_at'],as_of=b['known_at'])
 a=next(x for x in rows if x['tool']=='BT-12');a['row']['data'].update(end=bar['end'],bar_revision=b['revision'],sequence=4,previous=3);a['row'].update(known_at=b['known_at'],as_of=b['known_at'])
 out=subprocess.check_output(['cargo','run','--quiet','--offline','--locked','--','--stdin'],input=json.dumps(rows),text=True,cwd=old)
 values=json.loads(out);assert len(values)==12 and all(x['pass'] for x in values)
 print('PASS 5 original SHA; RND-002 8 masks and synthetic D1; 12 previous projections under one envelope accepted, only BT-01/12 hydrated with RND-003. Product routes/GUI not executed.')
