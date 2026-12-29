#!/usr/bin/env python3
"""Independent Decimal/stdlib oracle: synthetic public-schema payloads, no IO to MOEX."""
from pathlib import Path
from decimal import Decimal
from datetime import datetime, timedelta, timezone
from collections import Counter, defaultdict
from copy import deepcopy
import argparse, json, subprocess, re
HERE=Path(__file__).resolve().parent
NUM=('sess_id','seqnum','pos','pos_long','pos_short','pos_long_num','pos_short_num')
METRIC=('long','short','net')
def utc(s): return int(datetime.fromisoformat(s.replace('Z','+00:00')).timestamp())
def local(date,time):
    return int(datetime.fromisoformat(f'{date}T{time}+03:00').timestamp())
def z(n): return datetime.fromtimestamp(n,tz=timezone.utc).isoformat(timespec='seconds').replace('+00:00','Z')

def sources(p):
    rev=subprocess.check_output(['git','-C',str(p),'rev-parse','HEAD'],text=True).strip()
    assert rev=='0443bf45286702ed91d5ee341b422bc28da04bdc'
    spec=(p/'static/openapi/openapi.yaml').read_text()
    md=(p/'docs/method/futoi.md').read_text()
    cols=(p/'docs/description/futoi.md').read_text()
    qry=spec.split('  /iss/analyticalproducts/futoi/securities/{ticker}.json:',1)[1].split('  # Market Concentration',1)[0]
    assert 'Данные задержаны на 15 дней' in qry and 'обновление каждые 5 мин' in qry
    assert 'Краткий код базового актива' in qry and 'trade_session_date' in qry
    assert 'futoi.dates:' in qry and 'latest=1' in qry
    for name in ('pos','pos_long','pos_short','pos_long_num','pos_short_num'):
        assert re.search(r'\| '+name+r'\s+\| int64',cols), name
    assert 'все серии активных контрактов' in md and 'одновременно и в группе лонг, и в группе шорт' in md
    assert '1000 строк!' in (p/'examples/api-examples/futoi-example.ipynb').read_text()
    assert 'c 2020 года' in (p/'src/pages/index.mdx').read_text()
    return {'sha':rev,'futoi_endpoint_family':True,'unauth_15_days':True,'subscription_5min':True,'row_counts_int64':True,'person_overlap':True,'page_limit_documented':1000}

def norm(e,d,sessions):
    if e['channel'] not in ('iss','apim') or (e['channel']=='apim' and e['entitled'] is not True):
        raise ValueError('denied')
    root=e['payload']['futoi']; cols=root['columns']
    if len(cols)!=len(set(cols)) or set(cols)!=set(d['wire_columns']):
        raise ValueError('bad_columns')
    out=[]
    for raw in root['data']:
        if len(raw)!=len(cols): raise ValueError('bad_row_length')
        r=dict(zip(cols,raw))
        for k in NUM:
            if type(r[k]) is not int or not -(2**63)<=r[k]<2**63: raise ValueError('invalid_integer')
        for k in ('sess_id','seqnum'):
            if not 0<=r[k]<2**31: raise ValueError('invalid_integer')
        if r['ticker']!=d['context']['family']: raise ValueError('wrong_scope')
        if r['clgroup'] not in ('FIZ','YUR'): raise ValueError('invalid_group')
        if r['pos_short']>0: raise ValueError('invalid_short_sign')
        if min(r['pos_long'],r['pos_long_num'],r['pos_short_num'])<0: raise ValueError('negative_count')
        if r['pos']!=r['pos_long']+r['pos_short']: raise ValueError('net_mismatch')
        exch=local(r['tradedate'],r['tradetime'])
        pub=local(*r['systime'].split(' '))
        received=utc(e['received_at'])
        if pub<exch: raise ValueError('before_observation')
        if received<pub: raise ValueError('before_publication')
        if not any(w['start']<=exch<w['end'] and w['sess_id']==r['sess_id'] and w['trade_session_date']==r['trade_session_date'] for w in sessions):
            raise ValueError('wrong_session')
        # Vendor says 15 days, but exact publication cutoff unspecified.
        # This is explicitly the fixture's conservative local gate rule, not API promise.
        earliest=pub+(15*86400 if e['channel']=='iss' else 0)
        if received<earliest: raise ValueError('before_documented_delay_floor')
        out.append({'family':r['ticker'],'group':r['clgroup'],'trade_session_date':r['trade_session_date'],'exchange_time':exch,'publication':pub,'known_at':max(received,earliest),'net':r['pos'],'long':r['pos_long'],'short_signed':r['pos_short'],'long_count':r['pos_long_num'],'short_count':r['pos_short_num'],'seqnum':r['seqnum'],'sess_id':r['sess_id']})
    return out

def identity(channel,r):return (channel,r['family'],r['group'],r['trade_session_date'],r['exchange_time'],r['sess_id'])
def fingerprint(r):return tuple(r[k] for k in ('publication','net','long','short_signed','long_count','short_count','seqnum'))
def put(hist,channel,row):
    seq=hist[identity(channel,row)]
    if any(fingerprint(p)==fingerprint(row) for p in seq): return 'duplicate'
    if seq and (row['publication']<=seq[-1]['publication'] or row['known_at']<seq[-1]['known_at']): return 'conflict'
    row={**row,'revision':len(seq)+1};seq.append(row)
    return 'accepted'
def query(h,q):
    if q.get('scope','family')!='family':return None
    target=q.get('target','XZ')
    keys=[key for key in h if key[:3]==(q['channel'],target,q['group']) and key[4]==utc(q['effective_at'])]
    assert len(keys)<=1, "ambiguous session in fixture"
    if not keys:return None
    obs=[r for r in h[keys[0]] if r['known_at']<=utc(q['cutoff'])]
    if not obs:return None
    r=obs[-1]; g=r['long']-r['short_signed']
    return {'long':r['long'],'short':r['short_signed'],'net':r['net'],'gross':g,'long_count':r['long_count'],'short_count':r['short_count'],'share':f"{r['long']}/{g}" if g else None,'imbalance':f"{r['net']}/{g}" if g else None,'revision':r['revision'],'known_at':z(r['known_at'])}
def validate_ratio(r):
    if r is None or r['gross']==0:return
    num,den=map(Decimal,r['share'].split('/'))
    assert num/den==Decimal(r['long'])/Decimal(r['gross'])
    num,den=map(Decimal,r['imbalance'].split('/'))
    assert num/den==Decimal(r['net'])/Decimal(r['gross'])

def negative_controls(d,sessions):
    checks={}
    base=deepcopy(d['events'][0])
    def test(name,mutate,reason):
        x=deepcopy(base);mutate(x)
        try:norm(x,d,sessions)
        except ValueError as ex:assert str(ex)==reason,(name,str(ex),reason)
        else:raise AssertionError(name)
        checks[name]=reason
    row=lambda e:e['payload']['futoi']['data'][0]
    test('null-not-zero',lambda e:row(e).__setitem__(7,None),'invalid_integer')
    test('fractional-number',lambda e:row(e).__setitem__(7,80.0),'invalid_integer')
    test('i64-overflow',lambda e:row(e).__setitem__(7,2**63),'invalid_integer')
    test('i32-overflow',lambda e:row(e).__setitem__(1,2**31),'invalid_integer')
    test('unknown-group',lambda e:row(e).__setitem__(5,'OTHER'),'invalid_group')
    test('wrong-trading-date',lambda e:row(e).__setitem__(12,'2027-01-05'),'wrong_session')
    test('received-before-pub',lambda e:e.__setitem__('received_at','2027-01-05T20:50:01Z'),'before_publication')
    test('missing-field',lambda e:e['payload']['futoi']['columns'].pop(),'bad_columns')
    test('negative-person-count',lambda e:row(e).__setitem__(9,-1),'negative_count')
    # Column order is table schema, not hardcoded row index.
    orig=norm(base,d,sessions)
    swapped=deepcopy(base);b=swapped['payload']['futoi'];b['columns'][0],b['columns'][1]=b['columns'][1],b['columns'][0]
    rr=b['data'][0];rr[0],rr[1]=rr[1],rr[0]
    assert norm(swapped,d,sessions)==orig
    checks['reordered-columns']='accepted_same_values'
    # Two distinct values at equal publication time cannot be ordered by receipt alone.
    h=defaultdict(list);assert put(h,'apim',orig[0])=='accepted'
    changed={**orig[0],'net':61,'long':81,'known_at':orig[0]['known_at']+1}
    assert put(h,'apim',changed)=='conflict'
    assert len(next(iter(h.values())))==1
    checks['same-publication-conflict']='preserved_not_overwritten'
    return checks
def daily_check():
    fixture=json.loads((HERE/'fixtures/daily-cases.json').read_text())
    days={x['trade_session_date']:x for x in fixture['days']}
    def last(day,group,cutoff):
        spec=days[day]; chosen={}
        for ob in fixture['observations']:
            if ob['trade_session_date']!=day or ob['group']!=group:continue
            if utc(ob['known_at'])>utc(cutoff):continue
            ts=ob['effective_at']
            assert ts in spec['expected_slots']
            if ts not in chosen or ob['revision']>chosen[ts]['revision']: chosen[ts]=ob
        if not chosen:return None
        slot=max(chosen); ob=chosen[slot]
        if utc(cutoff)<utc(spec['close_at']):status='provisional_session_open'
        elif slot!=spec['expected_slots'][-1]:status='incomplete_last_slot_missing'
        else:status='complete_synthetic'
        return {'state':status,'selected_slot':slot,'net':ob['long']+ob['short_signed'],'revision':ob['revision']}
    results=[]
    for q in fixture['queries']:
        d=q['trade_session_date']; got=last(d,q['group'],q['cutoff'])
        before=[x for x in days if x<d]
        prev=last(max(before),q['group'],q['cutoff']) if before else None
        assert got is not None
        delta=got['net']-prev['net'] if prev and got['state']==prev['state']=='complete_synthetic' else None
        got={**got,'daily_delta':delta}
        assert got==q['expected'],(q['id'],got,q['expected'])
        results.append({'id':q['id'],'result':got})
    return results

def main():
    a=argparse.ArgumentParser();a.add_argument('--moex-source',required=True,type=Path);a=a.parse_args()
    d=json.loads((HERE/'fixtures/futoi-cases.json').read_text())
    runner=json.loads((HERE/'fixtures/runner-cases.json').read_text());sessions=runner['sessions']
    schema=sources(a.moex_source);hist=defaultdict(list);outcomes=[];normalized=[]
    assert len(d['events'])==len(runner['cases'])
    for e,c in zip(d['events'],runner['cases']):
        assert e['id']==c['id'] and e['payload']==c['payload']
        try: rows=norm(e,d,sessions)
        except ValueError as er:
            n=len(e['payload']['futoi']['data']); result={'accepted':0,'rejected':n,'reason':str(er)}
            assert c['expected']=={'status':'reject','reason':str(er)}
        else:
            assert c['expected']=={'status':'ok','rows':rows},(e['id'],rows,c['expected'])
            tags=Counter(put(hist,e['channel'],r) for r in rows)
            result={'accepted':tags['accepted'],'rejected':tags['conflict']}
            if tags['duplicate']:result['duplicates']=tags['duplicate']
        assert result==e['expected'],(e['id'],result,e['expected'])
        outcomes.append({'id':e['id'],**result})
    answered=[]
    for q in d['queries']:
        got=query(hist,q);assert got==q['expected'],(q['id'],got,q['expected']);validate_ratio(got)
        answered.append({'id':q['id'],'result':got})
    deltas=[]
    for x in d['deltas']:
        cur=query(hist,{**x,'effective_at':x['current']})
        old=query(hist,{**x,'effective_at':x['previous']})
        val={f:cur[f]-old[f] for f in METRIC} if cur is not None and old is not None else None
        assert val==x['expected'],(x['id'],val,x['expected'])
        deltas.append({'id':x['id'],'result':val,'explicit_gap':x.get('explicit_gap',False)})
    d_sched=d['expected_schedule'];observed={(k[2],z(k[4])) for k in hist if k[0]=='apim'}
    expected={(g,t) for g in ('FIZ','YUR') for t in d_sched['expected_effective_at']}
    missing={f'{g}@{t}' for g,t in expected-observed}
    assert set(d_sched['missing'])==missing
    assert not any(t in d_sched['scheduled_break'] for g,t in observed)
    # Scope test: contract OI figures are inputs of separate type, never emitted as FUTOI.
    assert sum(x['oi'] for x in d['context']['series'])==100
    assert not any(key[1]!='XZ' for key in hist)
    assert any(k[0]=='iss' for k in hist) and any(k[0]=='apim' for k in hist)
    print(json.dumps({'pinned_schema':schema,'events':outcomes,'queries':answered,'deltas':deltas,'daily_controls':daily_check(),'negative_controls':negative_controls(d,sessions),'missing':sorted(missing),'scheduled_break_not_missing':d_sched['scheduled_break'],'unique_keys':len(hist),'immutable_revisions':sum(map(len,hist.values())),'all_passed':True},ensure_ascii=False,indent=2))
if __name__=='__main__':main()
