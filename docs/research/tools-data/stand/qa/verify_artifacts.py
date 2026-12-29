"""Verify all original SHA-256 values before extracting them (no network)."""
from pathlib import Path
import hashlib,json,sys
pins=json.loads((Path(__file__).resolve().parents[1]/'contracts/artifacts.json').read_text())
if len(sys.argv)!=2:sys.exit('usage: python3 qa/verify_artifacts.py ORIGINALS_DIR')
checks={n:hashlib.sha256((Path(sys.argv[1])/n).read_bytes()).hexdigest()==v for n,v in pins.items()}
for n,ok in checks.items():print(n,'OK' if ok else 'MISMATCH')
if not all(checks.values()):sys.exit(1)
