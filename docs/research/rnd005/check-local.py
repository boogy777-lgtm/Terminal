#!/usr/bin/env python3
"""Independent arithmetic of the local extended controls against actual Rust results."""
import argparse,json,datetime as dt
from fractions import Fraction as F
from decimal import Decimal as D, ROUND_HALF_UP
from pathlib import Path
p=argparse.ArgumentParser();p.add_argument('fixture',type=Path);p.add_argument('report',type=Path);a=p.parse_args()
rows=json.loads(a.fixture.read_text()); report=json.loads(a.report.read_text()); actual={x['id']:x['actual'] for x in report['checks']}
f=lambda x:F(str(x))
def eq(x,y):
 if isinstance(x,list) and isinstance(y,list):return len(x)==len(y) and all(eq(a,b) for a,b in zip(x,y))
 if isinstance(x,dict) and isinstance(y,dict):return x.keys()==y.keys() and all(eq(x[k],y[k]) for k in x)
 if x is None or y is None:return x is y
 try:return f(x)==f(y)
 except (ValueError,ZeroDivisionError):return x==y

def calc(k,x):
 if k=='published_funding':
  if x['amount'] is not None:
   try:f(x['amount'])
   except (ValueError,ZeroDivisionError):return {'error':'decimal'}
  if x['stage']=='indicative':return {'ok':None}
  if x['amount'] is None:return {'error':'unknown_amount'}
  factor=f(x['lot']) if x['amount_unit']=='rub_per_underlying' else F(1)
  if factor<=0:return {'error':'range'}
  return {'ok':str(-f(x['side'])*f(x['count'])*f(x['amount'])*factor)}
 if k=='funding':
  if x['rate'] is not None:
   try:f(x['rate'])
   except (ValueError,ZeroDivisionError):return {'error':'decimal'}
  if x['stage']=='indicative':return {'ok':None}
  return None
 if k=='sizing_ticks':
  tick=f(x['tick']);
  if tick<=0:return {'error':'range'}
  e,t,s=map(f,[x['entry'],x['target'],x['stop']]);
  if any((v/tick).denominator!=1 for v in (e,t,s)):return {'error':'off_tick'}
  cap=f(x['capital']); risk=cap*f(x['risk'])/100
  if x['asset']=='future': mult=f(x['tick_value'])/tick;margin=f(x['margin'])
  else:mult=f(x['lot']);margin=e*mult
  qty=min(cap//margin,risk//(abs(e-s)*mult));return {'ok':list(map(str,[qty,qty*margin,qty*mult*abs(t-e),qty*mult*abs(e-s)]))}
 if k=='option_contract':
  if not (x['as_of']<=x['expiry']==x['exercise_at']):return {'error':'expiry'}
  if any((c['underlying'],c['series'],c['expiry'])!=(x['underlying'],x['series'],x['expiry']) for c in x['contracts']):return {'error':'series_mismatch'}
  out=[]
  for spot in x['spots']:
   v=F(0)
   for c in x['contracts']:
    typ,strike,prem,qty,mult=c['leg'];intrinsic=max(F(0),f(spot)-f(strike) if typ=='call' else f(strike)-f(spot));v+=(intrinsic-f(prem))*f(qty)*f(mult)
   out.append(str(v))
  return {'ok':out}
 if k=='estimated_accrual':
  begin,end,offer=map(dt.date.fromisoformat,[x['begin'],x['end'],x['offer']]); e=(offer-begin).days;n=(end-begin).days
  coupon=x['coupon'];status='prorated_known_coupon'
  if coupon is None:
   if not x['allow_estimate'] or x['previous_coupon'] is None:return {'error':'unknown_amount'}
   coupon=x['previous_coupon'];status='estimated_previous_coupon'
  return {'ok':{'accrued':str(f(coupon)*e/n),'status':status,'elapsed_days':str(e),'total_days':str(n)}}
 if k=='sizing':
  cap,risk,side,entry,target,stop,mult,margin=map(f,x); bounded=(target-entry)*mult
  if abs(bounded)>2**127-1:return {'error':'overflow'}
  return None
 if k=='display_round':return {'ok':str(D(x['amount']).quantize(D(1).scaleb(-x['places']),rounding=ROUND_HALF_UP))}
 if k=='offer_price':
  if x['unit']=='cash_per_bond':return {'ok':str(f(x['price']))}
  if x['unit']=='percent_of_remaining_face':return {'ok':str(f(x['price'])*f(x['remaining_face'])/100)}
  return {'error':'unit'}
 return None
checked=[];skipped=[]
for row in rows:
 v=calc(row['kind'],row['input']);
 if v is None:skipped.append(row['id']);continue
 assert eq(v,actual[row['id']]) and eq(v,row['expected']),(row,v,actual[row['id']]);checked.append(row['id'])
print(json.dumps({'checked':checked,'not_independently_recomputed':skipped,'pass':True},ensure_ascii=False,indent=2))
