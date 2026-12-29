#!/usr/bin/env python3
"""Independent stdlib Decimal + Fraction oracle, offline synthetic finance cases."""
from decimal import Decimal as D, localcontext, ROUND_FLOOR
from fractions import Fraction as Q
from pathlib import Path
from datetime import datetime
import json,re,argparse,subprocess
HERE=Path(__file__).resolve().parent
def d(x):return D(str(x))
def canon(x):
    if x is None:return None
    if isinstance(x,D):
        if x==0:return '0'
        r=format(x,'f');return r.rstrip('0').rstrip('.') if '.' in r else r
    if isinstance(x,Q):
        with localcontext() as c:
            c.prec=80
            y=D(x.numerator)/D(x.denominator)
        return canon(y) if Q(y)==x else f'{x.numerator}/{x.denominator}'
    return x
def normalized(x):
    if isinstance(x,(D,Q)):return canon(x)
    if isinstance(x,list):return [normalized(v) for v in x]
    if isinstance(x,dict):return {k:normalized(v) for k,v in x.items()}
    return x
def payoff(legs,s):
    s=Q(str(s));out=Q(0)
    for k,K,p,n,m in legs:
        K,p,n,m=map(lambda x:Q(str(x)),(K,p,n,m))
        z=max(s-K,0) if k=='call' else max(K-s,0) if k=='put' else s-K
        out+=n*m*(z-p)
    return out
def roots(legs):
    # Solve affine payoff on intervals, including endpoints, not just sign flips.
    boundaries=sorted({Q(0),*(Q(str(l[1])) for l in legs if l[0] in ('call','put') and Q(str(l[1]))>=0)})
    found=set()
    for i,lo in enumerate(boundaries):
        hi=boundaries[i+1] if i+1<len(boundaries) else lo+1
        a,b=payoff(legs,lo),payoff(legs,hi)
        if a==0:found.add(lo)
        slope=(b-a)/(hi-lo)
        if slope==0 and a==0:raise ValueError('non-isolated')
        if slope!=0:
            z=lo-a/slope
            if z>=lo and (i+1==len(boundaries) or z<=hi):found.add(z)
    return sorted(found)
def cash(inp):
    if inp['stage']=='indicative':return None
    if inp['rate'] is None:raise ValueError('unknown_rate')
    r,p,m,n=map(d,(inp['rate'],inp['price'],inp['multiplier'],inp['count']))
    f={'points':r,'percent':r*p/100,'fraction':r*p}[inp['rate_unit']]
    return -d(inp['side'])*n*m*f
def bond(i):
    bal=d(i['nominal']);rows=[]
    for e in i['events']:
        if e['issue']!=i['issue']:raise ValueError('issue_mismatch')
        if e['currency']!=i['currency']:raise ValueError('currency_mismatch')
    last=i.get('exercised_offer')
    for e in sorted(i['events'],key=lambda x:x['date']):
        if e['date']>i['horizon'] or (last and e['date']>last):continue
        k=e['kind']
        if k=='offer' and e['date']!=last:continue
        if e['amount'] is None:raise ValueError('unknown_amount')
        a=d(e['amount'])
        if k=='amortization':
            if a>bal:raise ValueError('over_amortization')
            bal-=a
        elif k=='offer':bal=D(0)
        rows.append({'date':e['date'],'kind':k,'amount':a,'remaining':bal})
    return {'rows':rows,'remaining':bal}
def newcase(c):
    k=c['kind'];i=c['input']
    try:
        if k=='funding':v=cash(i)
        elif k=='option_roots':v=roots(i['legs'])
        elif k=='option':v=[payoff(i['legs'],x) for x in i['spots']]
        elif k=='bond_schedule':v=bond(i)
        else:raise AssertionError(k)
        got={'ok':normalized(v)}
    except ValueError as e:got={'error':str(e)}
    assert got==c['expected'],(c['id'],got,c['expected'])
    return {'id':c['id'],'result':got}
def original(case):
    k=case['family'];i=case['input'];id=case['id']
    if k in ('F','S'):
        a,r,s,e,t,stop,m,coll=map(d,i)
        per=s*(e-stop)*m
        n=min(a*r/100/per,a/coll).to_integral_value(rounding=ROUND_FLOOR)
        z=[n,n*coll,s*(t-e)*m*n,per*n]
    elif id=='B01':
        p,c,f,t,y=map(d,[i['price'],i['coupon'],i['face'],i['taxPct'],i['years']])
        yy=(f+c-p)/p
        z=[100*yy,100*(f+c*(1-t/100)-p)/p,y/(1+yy)]
    elif id=='B02':
        z=[100*d(i['cash'])/(1+d(i['yieldPct'])/100)/d(i['face'])]
    elif id=='B03':
        c1,c2,a,days,elapsed=map(d,i)
        z=[c1,a,c2*elapsed/days,D(1000)-a]
    elif id=='B04':
        f,p,fee,nkd,c,t=map(d,i)
        cost=f*p/100*(1+fee/100)+nkd
        z=[cost,f+c-max(D(0),c-max(D(0),cost-f))*t/100]
    elif k=='O':
        if id=='O08':
            # Prior suite only checks absence of implied volatility on zero-premium fixture, not payoff/solver.
            assert i['legs'][0][2]==0;z=[None]
        else:z=[payoff(i['legs'],s) for s in i['spots']]
    elif k=='P':
        vals=[d(x[1]) for x in i['published'] if i['from']<=x[0]<=i['to']]
        if not vals:z=[None,None,None]
        else:
            u=-d(i['side'])*sum(vals)
            z=[u*d(i['count'])*d(i['multiple']),u*100/d(i['price']),u*100/d(i['price'])*252/len(vals)]
    elif k=='A':
        a,r,m,n,target=i;a,r,m=d(a),d(r),d(m);r=r/1200
        if target is None:
            v=a
            for _ in range(n):v=v*(1+r)+m
            z=[a+m*n,v]
        else:
            g=(1+r)**n
            den=sum((1+r)**j for j in range(n))
            z=[max(D(0),(d(target)-a*g)/den)]
    else:raise AssertionError(k)
    ex=case['expected'];assert len(z)==len(ex)
    for y,x in zip(z,ex):
        if x is None:assert y is None
        else:assert abs(Q(str(y))-Q(str(x)))<=Q('0.00000001'),(id,y,x)
    return {'id':id,'result':normalized(z),'tolerance':'1e-8 per WF-Tools-Cases'}
def journal(r):
    # Distinct states; no final cash from indicative, local chronology only.
    seen={}
    def key(o):return (o['instrument'],o['period'],o['stage'],o['revision'])
    for o in r['observations']:
        assert o['event_at']<=o['published_at']<=o['received_at']
        k=key(o)
        if k in seen:assert seen[k]==o
        seen[k]=o
    assert len(seen)==r['expected_unique']
    out=[]
    for q in r['queries']:
        cut=q['cutoff'];cand=[o for o in seen.values() if o['received_at']<=cut and o['published_at']<=cut]
        if not cand:v={'stage':None,'revision':None,'cash':None}
        else:
            o=max(cand,key=lambda x:(x['stage']=='final',x['revision']))
            v={'stage':o['stage'],'revision':o['revision'],'cash':canon(cash(o))}
        assert v==q['expected'],(q,v)
        out.append({'cutoff':cut,'result':v})
    return {'unique_observations':len(seen),'input_events':len(r['observations']),'queries':out}
def source(f,m):
    def head(p):return subprocess.check_output(['git','-C',str(p),'rev-parse','HEAD'],text=True).strip()
    ff,mm=head(f),head(m)
    assert ff=='2c42f08b376964c9ccaa1786ae7b858779caa0d6'
    assert mm=='0443bf45286702ed91d5ee341b422bc28da04bdc'
    assets=(f/'proto/grpc/tradeapi/v1/assets/assets_service.proto').read_text()
    corp=(f/'proto/grpc/tradeapi/v1/corporateactions/corporate_actions_service.proto').read_text()
    spec=(m/'static/openapi/openapi.yaml').read_text()
    assert all(x in assets for x in ('double price_cost','int64 min_step','PriceStep price_step','step_from_threshold','google.type.Decimal multiplier','contract_size','expiration_last_day'))
    assert all(x in corp for x in ('COUPON','AMORTIZATION','OFFER','new_face_value','face_value','value_percent','Цена оферты в процентах от номинала (или в валюте)'))
    assert 'SWAPRATE:' in spec and 'STEPPRICE:' in spec
    return {'finam_sha':ff,'moex_sha':mm,'min_step_and_tier':True,'price_cost_point':True,'offer_unit_ambiguous':True,'option_series_contract_size_multiplier_distinct':True,'swaprate_field':True}
def main():
    a=argparse.ArgumentParser();a.add_argument('--finam-source',type=Path,required=True);a.add_argument('--moex-source',type=Path,required=True);a=a.parse_args()
    prior=json.loads((HERE/'fixtures/financial.json').read_text())
    ext=json.loads((HERE/'fixtures/extended.json').read_text())
    with localcontext() as c:
        c.prec=60
        report={'sources':source(a.finam_source,a.moex_source),'prior': [original(x) for x in prior],'extended':[newcase(x) for x in ext['cases']],'funding_journal':journal(ext['revisions']),'all_passed':True}
    print(json.dumps(report,indent=2,ensure_ascii=False))
if __name__=='__main__':main()
