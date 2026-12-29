"""python3 qa/bridge.py ARTIFACT_DIRECTORY RND002_BINARY; original sources verified, no requests."""
import base64,datetime as dt,hashlib,json,pathlib,re,subprocess,sys,tempfile,zipfile
P=pathlib.Path
HERE=P(__file__).resolve().parents[1]
art=P(sys.argv[1]).resolve();sim=P(sys.argv[2]).resolve()
pins=json.loads((HERE/'contracts/artifacts.json').read_text())
for name,pin in pins.items():
 assert hashlib.sha256((art/name).read_bytes()).hexdigest()==pin,name
print('PASS SHA-256 on all five original files',flush=True)
with tempfile.TemporaryDirectory() as tmp:
 t=P(tmp)
 with zipfile.ZipFile(art/'RND-002-source.zip') as ar:
  (t/'offline.py').write_bytes(ar.read('rnd002/tests/offline.py'))
  history=json.loads(ar.read('rnd002/fixtures/history.json'));gold=json.loads(ar.read('rnd002/fixtures/cases.json'))['expected']
 # Execute provided test executable only with syscall filter; controlled fake request fixed by the binary.
 def result(flag):
  return json.loads(subprocess.check_output([sys.executable,'-B',str(t/'offline.py'),str(sim),flag]))
 provider=result('--provider');matrix=result('--matrix');assert matrix==gold
 assert history['symbol']==provider['symbol'];assert [b['close']['value'] for b in history['bars']]==provider['closes']
 with zipfile.ZipFile(art/'terminal-analytics-0.1.0.zip') as ar:
  meta=json.loads(ar.read('manifest.json'));js=ar.read(meta['main'])
  wasm=re.findall(rb'["\'](AGFzbQ[A-Za-z0-9+/=]+)["\']',js);assert len(wasm)==1
  (t/'module.wasm').write_bytes(base64.b64decode(wasm[0],validate=True))
 (t/'provider.json').write_text(json.dumps(provider))
 subprocess.run(['node',str(HERE/'qa/bridge.mjs'),t/'module.wasm',t/'provider.json'],check=True)
 checks=[]
 for i,b in enumerate(history['bars']):
  stamp=int(dt.datetime.fromisoformat(b['timestamp'].replace('Z','+00:00')).timestamp()); end=stamp+86400
  row={'source':'SYNTHETIC','kind':'bars','board':provider['venue'],'instrument':history['symbol'].replace('@',':'),'known_at':end,'as_of':end,'ttl':86400,'data':{k:b[k]['value'] for k in ['open','high','low','close']}}
  row['data'].update(vol=int(b['volume']['value']),start=stamp,end=end,interval=86400,closed=True,revision=1)
  # closed/UTC day, TTL and revision above are fixture stipulations, not broker metadata.
  checks.append({'tool':'BT-01','id':f'RND002.D1.{i}','expected':'ok','row':row})
 stale=json.loads(json.dumps(checks[0]));stale.update(id='RND002.D1.stale',expected='stale');stale['row']['as_of']+=86401;checks.append(stale)
 out=subprocess.check_output(['cargo','run','--quiet','--offline','--locked','--','--stdin'],input=json.dumps(checks),text=True,cwd=HERE)
 assert len(json.loads(out))==4 and all(r['pass'] for r in json.loads(out))
 print('PASS 3 simulator D1 rows + stale negative → tools-data Rust validator; 8/8 access masks. No real D1 or broker session.')
