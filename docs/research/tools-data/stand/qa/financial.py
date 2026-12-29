"""Independent QA projections, not implementations of the product. Inputs use exact decimal test data."""
from decimal import Decimal as D, ROUND_FLOOR
import json,pathlib
HERE=pathlib.Path(__file__).resolve().parents[1]
def oracle(c):
 x=c['input']; kind=c['family']
 if kind in ('F','S'):
  cap,risk,side,entry,goal,stop,mult,margin=map(D,x)
  loss=side*(entry-stop)*mult;n=min(cap*risk/100/loss, cap/margin).to_integral_value(rounding=ROUND_FLOOR)
  return [n,n*margin,(goal-entry)*mult*side*n,loss*n]
 if kind=='B':
  if c['id']=='B01':
   price,coupon,face,tax,years=[D(x[k]) for k in ('price','coupon','face','taxPct','years')]; y=((face+coupon)/price)**(1/years)-1
   return [y*100,(((face+coupon*(1-tax/100))/price)**(1/years)-1)*100,years/(1+y)]
  if c['id']=='B02':return [D(x['cash'])/(1+D(x['yieldPct'])/100)/D(x['face'])*100]
  if c['id']=='B03':
   a,b,ap,term,elapsed=map(D,x)
   return [a,ap,b*elapsed/term,1000-ap]
  face,clean,commission,aci,coupon,tax=map(D,x);cost=face*clean/100*(1+commission/100)+aci
  taxable=max(D(0),coupon-max(0,cost-face))
  return [cost,face+coupon-taxable*tax/100]
 if kind=='O':
  if c['id']=='O08':return [None] if all(D(leg[2])==0 for leg in x['legs']) else ['unexpected']
  out=[]
  for s in map(D,x['spots']):
   total=D(0)
   for typ,strike,prem,qty,mult in x['legs']:
    k,p,q,m=map(D,(strike,prem,qty,mult));d=s-k
    total+=((d if typ=='fut' else max(D(0),d if typ=='call' else -d))-p)*q*m
   out.append(total)
  return out
 if kind=='P':
  fees=[D(v) for day,v in x['published'] if x['from']<=day<=x['to']];sgn,q,k,P=map(D,[x[f] for f in ('side','count','multiple','price')])
  if not fees:return [None,None,None]
  percent=-sgn*sum(fees)*100/P
  return [-sgn*q*k*sum(fees),percent,percent*252/len(fees)]
 if kind=='A':
  p,r,m,n,goal=x;p,r,m,n=D(p),D(r)/1200,D(m),int(n)
  g=(1+r)**n;a=(g-1)/r if r else D(n)
  if goal is not None:return [max(0,(D(goal)-p*g)/a)]
  return [p+n*m,p*g+m*a]
 raise ValueError(kind)
def main():
 rows=json.loads((HERE/'fixtures/financial.json').read_text())
 assert len(rows)==len(set(c['id'] for c in rows))==25
 for c in rows:
  actual=oracle(c);expected=c['expected'];assert len(actual)==len(expected)
  for a,e in zip(actual,expected):
   assert (a is None) if e is None else a is not None and abs(a-D(e))<=D('1e-8'),(c['id'],a,e)
 print('PASS 25 independent numeric/missing-data projections: 4 futures, 2 equities, 4 bond, 8 option, 3 funding, 4 saving. Not full WF-TOOLS acceptance.')
if __name__=='__main__':main()
