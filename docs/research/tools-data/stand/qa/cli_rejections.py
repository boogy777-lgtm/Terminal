import json,pathlib,subprocess,sys
binary=sys.argv[1];one=json.loads(pathlib.Path('fixtures/bt-cases.json').read_text())[0]
for payload in [b'[]',b'no JSON',b' '*(1048576+1),json.dumps([one,one]).encode()]:
 p=subprocess.run([binary,'--stdin'],input=payload,capture_output=True,check=False)
 assert p.returncode==2 and b'panic' not in p.stderr and not p.stdout
print('PASS CLI contract: malformed, empty, oversized and duplicate-ID batches rejected without panic/output.')
