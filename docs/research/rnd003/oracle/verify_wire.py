#!/usr/bin/env python3
"""Independent stdlib oracle. Read synthetic inputs and pinned public schemas only."""
import argparse
import datetime as dt
from decimal import Decimal
import itertools
import json
from pathlib import Path
import re
import subprocess

HERE=Path(__file__).resolve().parent
def epoch(ts):
    if not isinstance(ts,str) or not re.fullmatch(r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ',ts):
        raise ValueError('invalid_fixture_timestamp')
    return int(dt.datetime.fromisoformat(ts.replace('Z','+00:00')).timestamp())

def decimal(x,rest):
    if rest:
        if not isinstance(x,dict) or list(x)!=['value']: raise ValueError('unexpected_decimal_shape')
        x=x['value']
    if not isinstance(x,str): raise ValueError('unexpected_decimal_shape')
    if not re.fullmatch(r'[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?',x): raise ValueError('invalid_decimal')
    d=Decimal(x)
    if not d.is_finite(): raise ValueError('invalid_decimal')
    return x

FIELDS=('open','high','low','close','volume')
def normalized(c,sessions):
    rest=c['encoding']=='rest'; p=c['payload']
    if c['channel']=='quote':
        q=p['quote'] if rest else p['quote'][0]
        if q['symbol']!=c['symbol']: raise ValueError('wrong_symbol')
        last,bid,ask,vol,turn=[decimal(q[k],rest) for k in ('last','bid','ask','volume','turnover')]
        return {'status':'ok','quote':{
            'last':last,'bid':None if Decimal(bid)==0 else bid,'ask':None if Decimal(ask)==0 else ask,
            'ask_time':q.get('ask_time') if Decimal(ask)!=0 else None,'bid_time':q.get('bid_time') if Decimal(bid)!=0 else None,
            'volume':vol,'turnover':turn,'bid_state':'absent' if Decimal(bid)==0 else 'active'}}
    if c['symbol']!=p['symbol']: raise ValueError('wrong_symbol')
    bars=[]
    for b in p['bars']:
        if not set(FIELDS+('timestamp',))<=b.keys(): raise ValueError('missing_required_input')
        start=epoch(b['timestamp']); end=start+c['interval']
        if not any(w['start']<=start and end<=w['end'] and (start-w['start'])%c['interval']==0 for w in sessions):
            raise ValueError('outside_session')
        vals={k:decimal(b[k],rest) for k in FIELDS}
        o,h,l,z,v=[Decimal(vals[k]) for k in FIELDS]
        if h<max(o,z) or l>min(o,z): raise ValueError('invalid_ohlc')
        if v<0: raise ValueError('negative_volume')
        bars.append({'start':start,'end':end,**vals})
    return {'status':'ok','bars':bars}

def verify_schema(path):
    rev=subprocess.check_output(['git','-C',str(path),'rev-parse','HEAD'],text=True).strip()
    assert rev=='2c42f08b376964c9ccaa1786ae7b858779caa0d6'
    definitions=json.loads((path/'docs/swagger/api.swagger.json').read_text())['definitions']
    properties=definitions['marketdataBar']['properties']
    assert set(properties)=={'timestamp',*FIELDS,'is_data_snapshot'}
    assert definitions['typeDecimal']['type']=='object'
    assert definitions['typeDecimal']['properties']['value']['type']=='string'
    assert all(properties[k]['$ref']=='#/definitions/typeDecimal' for k in FIELDS)
    assert '0 при отсутствии' in definitions['marketdataQuote']['properties']['bid']['title']
    ws=(path/'specs/asyncapi/asyncapi-v1.0.0.yaml').read_text()
    bar=ws.split('\n    Bar:\n',1)[1].split('\n    SubscribeOrdersResponse:',1)[0]
    assert set(re.findall(r'^        (\w+):',bar,re.M))==set(properties)
    assert re.search(r'\n    Decimal:\n      type: string\n',ws)
    assert all(f'{k}:\n          $ref: "#/components/schemas/Decimal"' in bar for k in FIELDS)
    proto=(path/'proto/grpc/tradeapi/v1/marketdata/marketdata_service.proto').read_text()
    assert 'rpc SubscribeBars(SubscribeBarsRequest) returns (stream SubscribeBarsResponse);' in proto
    auth=(path/'proto/grpc/tradeapi/v1/auth/auth_service.proto').read_text()
    assert all(k in auth for k in ('bool readonly','int32 delay_minutes','repeated MDPermission md_permissions','QUOTE_LEVEL_ACCESS_FORBIDDEN'))
    return {'source_sha':rev,'rest_decimal_object':True,'ws_decimal_string':True,'bar_no_wire_revision_cursor_closed':True,'quote_zero_bid_is_absent':True}

def rights_matrix():
    # Contract admission, not Finam's server implementation. No tokens.
    def decide(enabled,quotes,stream,session_readonly,md,level,op):
        if not enabled or not session_readonly or not md: return False
        if op=='archive': return quotes and level in ('LAST_PRICE','BEST_BID_OFFER','DEPTH_OF_MARKET','DEPTH_OF_BOOK')
        if op=='stream_bars': return stream and level in ('LAST_PRICE','BEST_BID_OFFER','DEPTH_OF_MARKET','DEPTH_OF_BOOK')
        if op=='stream_bbo': return stream and level in ('BEST_BID_OFFER','DEPTH_OF_MARKET','DEPTH_OF_BOOK')
        return False
    rows=[]
    for q,s,a in itertools.product((False,True),repeat=3):
        expect={'archive':q,'stream_bars':s,'stream_bbo':s,'account_snapshot':False,'trade':False}
        got={op:decide(True,q,s,True,True,'BEST_BID_OFFER',op) for op in expect}
        assert got==expect
        rows.append({'configured':[q,s,a],'expected':expect,'observed':got})
    for enabled,ro,md in ((False,True,True),(True,False,True),(True,True,False)):
        assert not any(decide(enabled,True,True,ro,md,'BEST_BID_OFFER',op) for op in ('archive','stream_bars','stream_bbo','trade'))
    assert decide(True,True,True,True,True,'LAST_PRICE','archive')
    assert not decide(True,True,True,True,True,'LAST_PRICE','stream_bbo')
    assert not decide(True,True,True,True,True,'ACCESS_FORBIDDEN','archive')
    assert not decide(True,True,True,True,True,'UNSPECIFIED','archive')
    return {'eight_local_right_combinations':rows,'disabled_nonreadonly_missing_entitlement_and_quote_level_controls':True,'note':'account permission input deliberately unused: RND-003 issues no snapshot in any case. Local policy gate and schema only.'}

def transcript_check(wire):
    # Independent reference timeline: local revisions only after accepted archive values.
    rows={}; generation=1; enabled=True
    for op in wire['transcript']['operations']:
        x=op['expected']; n=0
        if op['op']=='new_generation': generation=op['generation']
        elif op['op']=='disable': generation=op['generation'];enabled=False
        elif op['op']=='archive' and enabled and generation==op['generation']:
            for b in op['payload']['bars']:
                lo=op['range']['start']; hi=op['range']['end_exclusive']; t=b['timestamp']
                assert lo<=t<hi
                v=tuple(Decimal(decimal(b[k],True)) for k in FIELDS)
                if t not in rows or rows[t][0]!=v:
                    r=rows[t][1]+1 if t in rows else 1
                    rows[t]=(v,r); n+=1
        elif op['op']=='stream' and enabled and generation==op['generation']:
            # At this point only a conflicting update to archived bar: hold until reconciliation.
            t=op['payload']['bars'][0]['timestamp']; assert t in rows
        assert len(rows)==x['rows'], op['id']
        if 'accepted'in x: assert n==x['accepted'],op['id']
        t='2027-01-05T20:55:00Z'
        if 'close_at_20_55'in x: assert rows[t][0][3]==Decimal(x['close_at_20_55'])
        if 'local_revision_20_55'in x: assert rows[t][1]==x['local_revision_20_55']
    for b in wire['transcript']['final_rows']:
        assert rows[b['start']]==(tuple(Decimal(b[k]) for k in FIELDS),b['local_revision'])
    assert sorted(rows)==wire['transcript']['expected_slots']
    assert not set(rows)&set(wire['transcript']['expected_schedule_gap'])
    return {'final_rows':len(rows),'close_at_20_55':str(rows['2027-01-05T20:55:00Z'][0][3]),'revision_at_20_55':2,'scheduled_break_not_a_gap':True,'scope':'pure reference oracle; no actual SQLite, network, Finam or Android'}

def main():
    arg=argparse.ArgumentParser()
    arg.add_argument('--finam-source',type=Path,required=True)
    arg=arg.parse_args()
    x=json.loads((HERE/'fixtures/runner-cases.json').read_text())
    wire=json.loads((HERE/'fixtures/wire-cases.json').read_text())
    checked=[]
    for c in x['cases']:
        try: got=normalized(c,x['sessions'])
        except ValueError as er: got={'status':'reject','reason':str(er)}
        assert got==c['expected'], (c['id'],got,c['expected'])
        checked.append({'id':c['id'],'status':got['status'],'matched':True})
    print(json.dumps({'pinned_schema':verify_schema(arg.finam_source),'wire_cases':checked,'rights':rights_matrix(),'transcript':transcript_check(wire),'all_passed':True},indent=2,ensure_ascii=False))
if __name__=='__main__': main()
