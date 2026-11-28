"""Decisive diffs over new native execution and real production adapter evidence.
No normalization: differences stay differences. This module performs no target execution.
"""
from pathlib import Path
import base64
import hashlib
import importlib.util
import json
import sys
from wire import capture_complete


def sha(data): return hashlib.sha256(data).hexdigest()


def ranges(left, right):
    """Aligned maximal mismatch ranges, bounded linear work (not edit-distance guessing)."""
    result, start = [], None
    for index in range(min(len(left), len(right))):
        if left[index] != right[index]:
            if start is None: start = index
        elif start is not None:
            result.append({'left':[start,index],'right':[start,index]}); start = None
    end = min(len(left),len(right))
    if start is not None: result.append({'left':[start,end],'right':[start,end]})
    if len(left) != len(right): result.append({'left':[end,len(left)],'right':[end,len(right)]})
    return {'equal':left == right,'left_bytes':len(left),'right_bytes':len(right),'left_sha256':sha(left),'right_sha256':sha(right),'aligned_byte_ranges':result}


def field(value, key):
    if key not in value: return {'state':'absent'}
    v = value[key]
    return {'state':'null' if v is None else 'zero' if type(v) in (int,float) and v == 0 else 'value','value':v}


def semantic_diff(a,b,path=''):
    if isinstance(a,dict) and isinstance(b,dict):
        out=[]
        for key in sorted(set(a)|set(b)):
            if key not in a or key not in b:
                out.append({'path':path+'/'+key,'left':field(a,key),'right':field(b,key)})
            else: out.extend(semantic_diff(a[key],b[key],path+'/'+key))
        return out
    if isinstance(a,list) and isinstance(b,list):
        out=[]
        for i in range(max(len(a),len(b))):
            if i >= len(a) or i >= len(b): out.append({'path':path+'/'+str(i),'left':a[i] if i<len(a) else {'state':'absent'},'right':b[i] if i<len(b) else {'state':'absent'}})
            else: out.extend(semantic_diff(a[i],b[i],path+'/'+str(i)))
        return out
    return [] if type(a) is type(b) and a == b else [{'path':path,'left':a,'right':b}]


def consumer_summary(native, production):
    results=[r for r in native if isinstance(r,dict) and r.get('type')=='result']
    last=results[-1] if results else {}
    production=production or {}; events=production.get('events',[])
    counts={}; blocks={}
    for event in events:
        if not isinstance(event,dict): continue
        if 'text_delta' in event:
            delta=event['text_delta']; index=delta['index']
            blocks[index]=blocks.get(index,'')+delta['text']
        if 'content_block' in event:
            block=event['content_block']; index=block['index']; content=block['content']
            text=content.get('text',{}).get('text') if isinstance(content,dict) else None
            raw=content.get('provider_native',{}).get('raw',{}) if isinstance(content,dict) else {}
            if text is None and isinstance(raw,dict) and raw.get('type')=='text': text=raw.get('text')
            if isinstance(text,str): blocks[index]=text
            else: blocks.pop(index,None)
        for key,value in event.get('usage',{}).items():
            if value.get('quality')!='unknown' or key not in counts: counts[key]=value
    assembled=production.get('assembled',{}).get('usage')
    if assembled is not None: counts=assembled
    final_content=production.get('native_response',{}).get('content')
    text=''.join(block.get('text','') for block in final_content if block.get('type')=='text') if isinstance(final_content,list) else ''.join(blocks[index] for index in sorted(blocks))
    usage=last.get('usage',{}); mapped={}
    for wire,key in [('input_tokens','input'),('output_tokens','output'),('cache_read_input_tokens','cache_read'),('cache_creation_input_tokens','cache_write')]:
        mapped[wire]={'native':field(usage,wire),'production':counts.get(key,{'quality':'unknown'})}
    return {'text':{'native':field(last,'result'),'production':text,'equal':last.get('result')==text if 'result' in last else False},'production_rendering_source':'assembled-native-response' if isinstance(final_content,list) else 'partial-per-block-stream','usage_fields':mapped,'native_result_present':bool(results),'native_error':last.get('is_error'),'production_terminal_events':[event for event in events if isinstance(event,dict) and ('stop' in event or 'error' in event)]}


def tls_evidence(directory,connections,lanes=('native','production'),absent_lanes=(),handshakes=()):
    """Reconcile actual endpoint files, including declared rejected-flight tails.

    Absent lanes are only a caller's separately proved pre-origin negative;
    existing connections always require all four files, even for zero HTTP.
    Traffic/delivery success is not inferred from this raw accounting check.
    """
    from wire import LIMIT as TLS_LIMIT
    def same_sequence(base,source,parts,indexed,tail=None):
        with (base/source).open('rb') as expected:
            if tail is not None: expected.seek(-tail,2)
            for name in parts:
                remaining=indexed[name]['bytes']
                with (base/name).open('rb') as actual:
                    while remaining:
                        data=actual.read(min(65536,remaining))
                        if not data or expected.read(len(data))!=data: return False
                        remaining-=len(data)
                    if actual.read(1): return False
            return not expected.read(1)
    inventory={}; errors=[]
    for lane in ['native','production']:
        inventory[lane]=[]
        for path in sorted((directory/lane).glob('*.tls')):
            try:
                if path.is_symlink(): raise ValueError('symlink TLS evidence')
                count=0; digest=hashlib.sha256()
                with path.open('rb') as stream:
                    while data:=stream.read(65536):
                        count+=len(data)
                        if count>TLS_LIMIT: raise ValueError('TLS evidence exceeds capture bound')
                        digest.update(data)
                inventory[lane].append({'file':path.name,'bytes':count,'sha256':digest.hexdigest()})
            except (OSError,ValueError) as error:
                errors.append(lane+' TLS file unreadable: '+path.name+':'+type(error).__name__)
    if any(row.get('lane') not in lanes for row in connections): errors.append('undeclared TLS connection lane')
    if any(row.get('lane') not in lanes for row in handshakes): errors.append('undeclared TLS handshake lane')
    for lane,files in inventory.items():
        recorded=[row for row in connections if row.get('lane')==lane]
        if lane not in lanes:
            if files: errors.append(lane+' undeclared TLS files')
            continue
        if not recorded and lane not in absent_lanes: errors.append(lane+' TLS connection observation missing')
        indexed={entry['file']:entry for entry in files}; expected=set()
        for row in recorded:
            if type(row.get('connection')) is not int or row['connection']<0:
                errors.append(lane+' invalid TLS connection ordinal'); continue
            for suffix,key,digest_key in [('in','bytes_in','in'),('out','bytes_out','out'),('out.produced','produced_bytes','produced'),('out.unsent','unsent_bytes','unsent')]:
                name=f'connection-{row["connection"]}.{suffix}.tls'
                if name in expected: errors.append(lane+' duplicate TLS connection artifact')
                expected.add(name)
                entry=indexed.get(name)
                count=row.get(key)
                if type(count) is not int or count<0 or entry is None or entry['bytes']!=count:
                    errors.append(lane+' TLS '+suffix+' accounting missing or inconsistent')
                elif entry['sha256']!=row.get('sha256_'+digest_key):
                    errors.append(lane+' TLS '+suffix+' bytes differ from runtime storage digest')
            names=[f'connection-{row["connection"]}.{suffix}.tls' for suffix in ['out.produced','out','out.unsent']]
            if all(name in indexed for name in names):
                try: equal=same_sequence(directory/lane,names[0],names[1:],indexed)
                except OSError: equal=False
                if not equal: errors.append(lane+' produced TLS bytes do not equal accepted prefix plus unsent tail')
        for handshake in handshakes:
            if handshake.get('lane')!=lane or 'rejected_carrier' not in handshake: continue
            state=handshake['rejected_carrier']; ordinal=handshake.get('observation_ordinal')
            if type(ordinal) is not int or ordinal<1 or not isinstance(state,dict):
                errors.append(lane+' malformed rejected-flight observation'); continue
            name=f'handshake-{ordinal}.rejected-tail.tls'
            if name in expected: errors.append(lane+' duplicate rejected-flight artifact')
            expected.add(name)
            entry=indexed.get(name); count=state.get('bytes'); peer=handshake.get('socket_peer')
            matches=[row for row in recorded if isinstance(peer,list) and len(peer)==2 and row.get('socket_peer')==peer and type(row.get('connection')) is int]
            if state.get('file')!=name or type(count) is not int or not 0<=count<=8*1024*1024 or entry is None or entry['bytes']!=count or len(matches)!=1:
                errors.append(lane+' rejected-flight artifact missing or inconsistent'); continue
            received=f'connection-{matches[0]["connection"]}.in.tls'
            try: equal=received in indexed and indexed[received]['bytes']>=count and same_sequence(directory/lane,received,[name],indexed,tail=count)
            except OSError: equal=False
            if not equal: errors.append(lane+' rejected-flight bytes differ from actual endpoint read suffix')
        actual={path.name for path in (directory/lane).glob('*.tls')}
        if actual!=expected: errors.append(lane+' TLS files do not match exact recorded connections and rejected flights')
    return inventory,errors


def trust_rejection(row,summary,production,native):
    alerts={'TLSV1_ALERT_UNKNOWN_CA','SSLV3_ALERT_CERTIFICATE_UNKNOWN','SSLV3_ALERT_BAD_CERTIFICATE'}
    reasons={lane:[connection.get('termination',{}) for connection in row.get('connections',[]) if connection.get('lane')==lane] for lane in ['native','production']}
    checks={'custom_ca_disabled':row.get('trust',{}).get('custom_ca_enabled') is False,
            'no_http_requests':row.get('complete_requests')=={'native':0,'production':0},
            'native_reported_failure':bool(summary['native_error']) or row.get('native',{}).get('exit_code')==1,
            'production_send_failed':bool((production or {}).get('send_error')),
            'native_certificate_rejection':any(reason.get('ssl_reason') in alerts for reason in reasons['native']) or any(record.get('type')=='assistant' and record.get('is_api_error_message') is True and record.get('api_error')=='tls_untrusted_ca' for record in native if isinstance(record,dict)),
            'production_peer_received_certificate_alert':any(reason.get('ssl_reason') in alerts for reason in reasons['production'])}
    return {'predicate':'validated synthetic-CA rejection; client typed certificate error or peer alert, not EOF/reset alone; independent of complete TLS byte capture','checks':checks,'peer_terminations':reasons,'observed':all(checks.values())}


def native_checksum(body,verifier):
    # A localhost response fixture may emit attribution without a checksum slot.
    # That branch is observable, but cannot satisfy the marker-bearing CCH gate.
    anchor=body.find(b'"system":[')
    marker=body.find(b'cch=',anchor,min(anchor+300,len(body))) if anchor>=0 else -1
    if anchor>=0 and marker<0:
        return {'status':'unavailable-no-marker-in-native-window','body_sha256':sha(body),
                'system_anchor':anchor,'marker_present_anywhere':b'cch=' in body,
                'qualification':'open; requires fresh unchanged-native marker-bearing first-party control'}
    try:
        result=verifier.compare({'request_body':{'raw_base64':base64.b64encode(body).decode()}},'fresh-unmodified-native',True)
        if result['observed']!=result['native_scanner_cch_if_identity'] or result['observed']==result['whole_body_cch']:
            raise ValueError('fresh native CCH negative control did not discriminate')
        return {**result,'status':'marker-bearing-negative-control-observed'}
    except (AssertionError,UnicodeDecodeError,ValueError) as error:
        return {'status':'not-qualified','error_class':type(error).__name__,'body_sha256':sha(body),'system_anchor':anchor,'marker':marker}


def compare(output, verifier_path, retained_capture):
    campaign=json.loads((output/'campaign.json').read_text())
    sys.dont_write_bytecode=True  # Loading retained analysis must never mutate original evidence.
    spec=importlib.util.spec_from_file_location('independent_recovered_cch', verifier_path)
    cch=importlib.util.module_from_spec(spec); spec.loader.exec_module(cch)
    original=json.loads(retained_capture.read_text())
    if original.get('exit')!=0 or original.get('network_interfaces')!=['lo'] or original.get('provider_requests')!=0:
        raise ValueError('retained native negative-control isolation/provenance invalid')
    records=[r for r in original['records'] if r['method']=='POST' and r['path'].split('?')[0]=='/v1/messages']
    negative=cch.compare(records[0], 'retained-unmodified-native-identity-not-a-Noli-port', True)
    if negative['observed']!=negative['native_scanner_cch_if_identity'] or negative['observed']==negative['whole_body_cch']:
        raise ValueError('whole-body CCH negative control failed to discriminate actual native evidence')
    report={'schema':1,'full_parity':False,'normalization':[],
            'cch_negative_control':negative,'rows':[],
            'limitations':['Direct production adapter probe is not executor/listener/selected-managed runtime qualification.',
                          'Raw TLS ciphertext equality is reported but random keys/randoms differ; no normalization converts this into parity.',
                          'Native CLI accumulation, SDK admission and canonical ledger semantics are different layers.',
                          'Only explicitly selected executed rows can acquire a dimension result. All catalog/response source rows remain open.']}
    failed=False
    for row in campaign:
        directory=output/(row['profile']+'--'+row['scenario'])
        result={'profile':row['profile'],'scenario':row['scenario'],'status':row['status'],'dimensions':{},'owner':'oracle'}
        if 'production_input_provenance' in row: result['production_input_provenance']=row['production_input_provenance']
        report['rows'].append(result)
        if row['status']=='blocked': result['reason']=row['reason']; failed=True; continue
        dimensions=result['dimensions']
        if row['status']=='gzip-captured':
            dimensions['gzip']=row['gzip']
            result['status']='gzip-controls-observed-level-and-internal-stages-open' if row['gzip']['status']=='gzip-controls-observed-level-and-internal-stages-open' else 'failed'
            result['row_passed']=False
            if result['status']=='failed': failed=True
            continue
        if row['status']=='transport-captured':
            dimensions['transport']=row['transport']
            result['status']='transport-predicates-observed-profile-open' if row['transport']['status']=='transport-predicates-observed-profile-open' else 'failed'
            result['row_passed']=False
            if result['status']=='failed': failed=True
            continue
        if row['status']=='native-boundary-captured':
            dimensions['native_boundary']=row['boundary']
            result['status']='native-boundary-observed-ownership-open' if row['boundary']['status']=='native-boundary-observed-ownership-open' else 'failed'
            result['row_passed']=False
            if result['status']=='failed': failed=True
            continue
        if row['status']=='managed-captured':
            dimensions['managed']=row['managed']
            result['status']='composed-smoke-observed-native-match-open' if row['managed']['status']=='composed-smoke-observed' else 'failed'
            result['row_passed']=False
            if result['status']=='failed': failed=True
            continue
        if row['status']=='supplementary-captured':
            dimensions['supplementary']=row['supplementary']
            result['status']='supplementary-production-observed-native-match-open' if row['supplementary']['status']=='supplementary-production-observed' else 'failed'
            result['row_passed']=False
            if result['status']=='failed': failed=True
            continue
        if row['status']=='response-composed-captured':
            cases=[compare_composed(directory/item['directory'],item,cch) for item in row['response']['cases']]
            dimensions['composed_response']=cases
            dimensions['http_requests']=[case['http_requests'] for case in cases]
            result['findings']=[item['case']+': '+finding for item in cases for finding in item['findings']]
            result['status']='mismatch' if result['findings'] else 'actual-owner-predicates-decided-profile-open'
            result['row_passed']=False
            if result['findings']: failed=True
            continue
        errors=[]
        for lane in ['native','production']:
            allowed=[0,1] if lane=='native' and row['scenario']!='baseline' else [0]
            if row.get(lane,{}).get('exit_code') not in allowed: errors.append(lane+' process exit outside declared outcome class')
            observation=row.get(lane,{}).get('egress',{})
            dimensions.setdefault('syscall_audit',{})[lane]={key:observation.get(key) for key in ['passed','trace_complete','issues']}
            if observation.get('passed') is not True: errors.append(lane+' syscall audit failed: '+'; '.join(observation.get('issues') or ['missing syscall evidence']))
        if row.get('unscripted_requests'): errors.append('unscripted HTTP request')
        if row.get('wire_errors') or not capture_complete(row.get('wire_connections',[])): errors.append('incomplete TLS endpoint observation')
        result['physical_sends']=row.get('physical_sends',{})
        result['physical_send_boundary']=row.get('physical_send_boundary')
        result['transport_connection_counts']=row.get('transport_connection_counts',{})
        result['request_comparison_boundary']='unchanged CLI request generation/retries versus unowned raw/canonical input to one AnthropicAdapter call; no producer identity/session minting or executor retry equivalence'
        result['complete_requests']=row.get('complete_requests',{})
        result['logical_workload']=row.get('logical_workload',{})
        for lane in ['native','production']:
            sends=result['physical_sends'].get(lane,{})
            if sends.get('started')!=sends.get('completed',0)+sends.get('partial',0): errors.append(lane+' physical attempt accounting incomplete')
            if sends.get('completed')!=result['complete_requests'].get(lane): errors.append(lane+' complete peer files differ from physical attempt records')
            if sends.get('partial'): errors.append(lane+' partial physical request retained; complete-wire comparison unavailable')
        if result['physical_sends'].get('native',{}).get('started')!=result['physical_sends'].get('production',{}).get('started'): errors.append('physical request start count differs')
        if result['logical_workload'].get('production_adapter_calls')!=1: errors.append('actual adapter-call owner observation missing or unexpected')
        wire_diffs=[]
        count=max((sends.get('started',0) for sends in result['physical_sends'].values()),default=0)
        if count==0 and row['scenario']!='trust-rejected': errors.append('no request observation; no vacuous byte pass')
        for index in range(count):
            left=directory/'native'/f'request-{index}.http'
            right=directory/'production'/f'request-{index}.http'
            if not left.exists() or not right.exists():
                wire_diffs.append({'ordinal':index,'status':'missing-or-partial-lane'})
                errors.append('complete HTTP request evidence missing at physical send '+str(index))
                continue
            a=json.loads(left.with_suffix('.json').read_text()); b=json.loads(right.with_suffix('.json').read_text())
            item={'ordinal':index,'wire':ranges(left.read_bytes(),right.read_bytes()),'ordered_headers':{'left':a['headers'],'right':b['headers'],'equal':a['headers']==b['headers']},'request_target':{'left':a['target'],'right':b['target'],'equal':a['target']==b['target']}}
            body_a=left.with_suffix('.body').read_bytes(); body_b=right.with_suffix('.body').read_bytes()
            item['body']=ranges(body_a,body_b)
            try: item['json_fields']=semantic_diff(json.loads(body_a),json.loads(body_b))
            except (ValueError,UnicodeDecodeError): item['json_fields']='not-identity-JSON; raw-byte diff retained'
            if not item['wire']['equal']: errors.append('request wire mismatch at send '+str(index))
            if index == 0:
                item['native_cch']=native_checksum(body_a,cch)
                if item['native_cch']['status']=='not-qualified' and row['scenario']=='baseline': errors.append('fresh native identity CCH negative control failed')
            wire_diffs.append(item)
        dimensions['http_requests']=wire_diffs
        # Exact encrypted transport is preserved; random differences are not hidden.
        dimensions['tls_wire'],capture_errors=tls_evidence(directory,row.get('wire_connections',[]))
        errors.extend(capture_errors)
        dimensions['client_hello_structure']={lane:[c.get('client_hello') for c in row.get('connections',[]) if c.get('lane')==lane] for lane in ['native','production']}
        hello=dimensions['client_hello_structure']
        if any(not entries or any(not isinstance(entry,dict) for entry in entries) for entries in hello.values()): errors.append('ClientHello observation missing or undecodable')
        dimensions['client_hello_diff']=semantic_diff(hello['native'],hello['production'])
        if dimensions['client_hello_diff']: errors.append('ClientHello structural mismatch')
        tls_in={lane:sorted((directory/lane).glob('*.in.tls')) for lane in ['native','production']}
        dimensions['tls_aligned_ranges']=[ranges(tls_in['native'][index].read_bytes(),tls_in['production'][index].read_bytes()) if index<len(tls_in['native']) and index<len(tls_in['production']) else {'ordinal':index,'status':'missing-lane'} for index in range(max(len(tls_in['native']),len(tls_in['production'])))]
        if len(tls_in['native'])!=len(tls_in['production']): errors.append('TLS incoming capture cardinality differs')
        native=[]
        for line in (directory/'native/stdout').read_bytes().splitlines():
            try: native.append(json.loads(line))
            except (ValueError,UnicodeDecodeError): pass
        consumer=directory/'production/consumer.json'
        production=json.loads(consumer.read_text()) if consumer.exists() else None
        if production is None: errors.append('production consumer observation missing')
        dimensions['consumer']={'native_records':native,'production':production,'status':'captured-not-layer-equivalent','usage_note':'native result usage versus canonical Count quality/value retained without coercing absent/null/zero'}
        dimensions['consumer']['shared_summary']=consumer_summary(native,production)
        summary=dimensions['consumer']['shared_summary']
        from response import decide
        decision=decide(row['scenario'],native,production,directory,row.get('native',{}).get('exit_code'))
        dimensions['consumer']['decision']=decision
        dimensions['consumer']['status']=decision['status']
        errors.extend(decision['findings'])
        if row['scenario']=='trust-rejected':
            dimensions['trust_rejection']=trust_rejection(row,summary,production,native)
            if not dimensions['trust_rejection']['observed']: errors.append('expected certificate rejection was not decisively observed')
        dimensions['state']={**row['state'],'status':'not-qualified-at-adapter-boundary'}
        result['findings']=errors
        result['status']='mismatch' if errors else ('negative-trust-control-observed-profile-open' if row['scenario']=='trust-rejected' else ('consumer-dimension-unavailable-profile-open' if decision['unavailable'] else 'selected-wire-and-consumer-predicates-decided-profile-open'))
        if errors: failed=True
        # Open state/usage/managed dimensions prohibit a whole-row pass even if HTTP agrees.
        result['row_passed']=False
    report['observed_dimensions']={'native_http_rows_compared':sum(bool(row['dimensions'].get('http_requests')) for row in report['rows']),'composed_smokes':sum(row['status']=='composed-smoke-observed-native-match-open' for row in report['rows']),'supplementary_smokes':sum(row['status']=='supplementary-production-observed-native-match-open' for row in report['rows'])}
    (output/'diff.json').write_text(json.dumps(report,indent=2)+'\n')
    return 1 if failed else 2  # Qualification-open; wording must derive from observed_dimensions, never an unobserved HTTP match.


def compare_composed(directory,row,cch):
    """A continuation is a new producer request, never another attempt in an
    already committed gateway request. Every dimension keeps its real owner.
    """
    from response import decide
    checks=[]; findings=[]
    def check(name,actual,expected):
        passed=type(actual) is type(expected) and actual==expected
        checks.append({'predicate':name,'actual':actual,'expected':expected,'passed':passed})
        if not passed: findings.append(name)
    def read_json(path):
        if not path.is_file(): findings.append('missing actual owner observation '+str(path.relative_to(directory))); return {}
        return json.loads(path.read_text())
    records=[]
    for line in (directory/'native/stdout').read_bytes().splitlines():
        try: records.append(json.loads(line))
        except (ValueError,UnicodeDecodeError): findings.append('native stdout contains non-JSON record; raw bytes retained')
    owner=read_json(directory/'production/consumer.json')
    direct=read_json(directory/'adapter/production/consumer.json')
    for lane in ['native','production','adapter']:
        observed=row.get(lane,{})
        check(lane+' full descendant syscall audit',observed.get('egress',{}).get('passed'),True)
        check(lane+' process terminal',observed.get('exit_code') in ([0,1] if lane=='native' else [0]),True)
    check('no unscripted composed HTTP sends',row.get('unscripted_requests'),[])
    check('no composed capture errors',row.get('wire_errors'),[])
    check('complete actual endpoint termination',capture_complete(row.get('wire_connections',[])),True)
    tls,tls_errors=tls_evidence(directory,row.get('wire_connections',[]),handshakes=row.get('connections',[]))
    findings.extend(tls_errors)
    adapter=row.get('adapter_capture',{})
    check('no adapter capture errors',adapter.get('errors'),[])
    check('no unscripted adapter HTTP sends',adapter.get('unscripted_requests'),[])
    check('complete separate adapter endpoint termination',capture_complete(adapter.get('connections',[])),True)
    adapter_tls,adapter_errors=tls_evidence(directory/'adapter',adapter.get('connections',[]),lanes=('production',),handshakes=adapter.get('http_connections',[]))
    findings.extend('adapter: '+error for error in adapter_errors)
    wire=[]
    for lane in ['native','production']:
        sends=row['physical_sends'][lane]
        check(lane+' physical starts reconcile to complete and partial',sends['started'],sends['completed']+sends['partial'])
        check(lane+' complete file cardinality',row['complete_requests'][lane],sends['completed'])
    count=max(row['physical_sends'][lane]['started'] for lane in ['native','production'])
    if count==0 and row['scenario']!='trust-rejected': findings.append('no actual HTTP inference or producer observation; no vacuous parity')
    for index in range(count):
        left=directory/'native'/f'request-{index}.http'; right=directory/'production'/f'request-{index}.http'
        if not left.is_file() or not right.is_file():
            wire.append({'ordinal':index,'status':'missing-or-partial-lane'}); findings.append('physical wire cardinality/content differs at '+str(index)); continue
        a=read_json(left.with_suffix('.json')); b=read_json(right.with_suffix('.json'))
        body_a=left.with_suffix('.body').read_bytes(); body_b=right.with_suffix('.body').read_bytes()
        item={'ordinal':index,'wire':ranges(left.read_bytes(),right.read_bytes()),'ordered_headers':{'left':a['headers'],'right':b['headers'],'equal':a['headers']==b['headers']},'body':ranges(body_a,body_b)}
        try: item['json_fields']=semantic_diff(json.loads(body_a),json.loads(body_b))
        except (ValueError,UnicodeDecodeError): item['json_fields']='not identity JSON; raw bytes retained'
        if index==0: item['native_cch']=native_checksum(body_a,cch)
        if not item['wire']['equal']: findings.append('raw request wire mismatch at '+str(index))
        wire.append(item)
    hello={lane:[item.get('client_hello') for item in row.get('connections',[]) if item.get('lane')==lane] for lane in ['native','production']}
    hello_diff=semantic_diff(hello['native'],hello['production'])
    if hello_diff: findings.append('actual ClientHello structural mismatch')
    attempts=owner.get('dispatches',[]); progress=owner.get('adapter_progress',[]); debits=owner.get('debits',[])
    by_id={item['attempt_id']:item for item in attempts}
    check('unique persisted attempt IDs',len(by_id),len(attempts))
    for item in attempts:
        check('finalized request/attempt '+item['attempt_id'],item.get('finished_ms') is not None and item.get('request_finished_ms') is not None and item.get('status')!='open' and item.get('request_status')!='open',True)
    debit_ids=[item['attempt_id'] for item in debits]
    check('no duplicate debit by attempt',len(debit_ids),len(set(debit_ids)))
    for debit in debits:
        attempt=by_id.get(debit['attempt_id'])
        check('debit references actual finalized attempt '+debit['attempt_id'],attempt is not None,True)
        if attempt is not None:
            check('actual caller budget delta equals finalized pinned ledger cost '+debit['attempt_id'],None if debit.get('before_micros') is None or debit.get('after_micros') is None else debit['after_micros']-debit['before_micros'],attempt['cost_micros'] if attempt['cost_micros'] is not None else 0)
    if not row['sdk_owner']:
        check('all final attempts invoke real debit owner',sorted(set(debit_ids)),sorted(by_id))
        check('one independently authored producer prompt',owner.get('producer',{}).get('logical_user_prompts'),1)
        check('real producer terminal observed',owner.get('producer',{}).get('terminal_observed'),True)
        check('actual session capability used',bool(owner.get('authenticated_native_sessions')),True)
    else:
        check('raw SDK owner has no invented gateway billing',attempts,[])
    for item in progress:
        attempt=by_id.get(item['attempt_id'])
        check('observed adapter attempt is persisted '+item['attempt_id'],attempt is not None,True)
        if attempt and item['committed']:
            later=[other for other in attempts if other['request_id']==attempt['request_id'] and other['attempt_n']>attempt['attempt_n']]
            check('no gateway replay after semantic commitment '+item['attempt_id'],later,[])
    canonical_usage={}
    for chunk in owner.get('adapter_events',[]):
        for event in chunk.get('events',[]):
            if isinstance(event,dict) and 'usage' in event: canonical_usage[chunk['attempt_id']]=event['usage']
    for attempt_id,usage in canonical_usage.items():
        attempt=by_id.get(attempt_id)
        if attempt is None: continue
        for name in ['input','output','cache_read','cache_write','cache_write_5m','cache_write_1h']:
            count=usage[name]
            check('last authoritative canonical Count reaches ledger '+attempt_id+'/'+name,attempt[name],{'quality':count['quality'],'value':count.get('value')})
    native_result=next((item for item in reversed(records) if isinstance(item,dict) and item.get('type')=='result'),{})
    producer=owner.get('producer',{})
    history=[entry.get('content',{}) for entry in producer.get('history',{}).get('page',{}).get('entries',[]) if entry.get('content',{}).get('kind')=='assistant_message']
    output=''.join(block.get('text','') for block in (history[-1].get('blocks',[]) if history else []) if block.get('type')=='text')
    consumer={'native_result':native_result,'selected_events':producer.get('events',[]),'selected_history':history,'selected_final_text':output,
              'usage_boundary':{'native_cli_aggregate':field(native_result,'usage'),'selected_assistant_history':[field(item,'usage') for item in history],'canonical_attempts':attempts,'contract':'CLI aggregates and authoritative per-attempt Count snapshots remain separate; missing/null/zero are never coerced'}}
    if not row['sdk_owner'] and native_result and history:
        check('consumer-visible assembled final text',output,native_result.get('result',''))
    scenario=row['scenario']
    special={'sdk-retry-header-precedence','app-retry-delay-differs','oauth401-vs-api-key401','abort-vs-timeout','essential-only-egress','analytics401-anonymous-retry'}
    if scenario not in special:
        decision=decide(scenario,records,direct,directory/'adapter',row['native']['exit_code'],native_directory=directory/'native')
        consumer['separate_adapter_decision']=decision; findings.extend('adapter: '+finding for finding in decision['findings'])
    def family(lane,name): return [item for item in row['physical_sends'][lane]['attempts'] if item.get('endpoint_family')==name]
    timings={lane:[{'after_response_ms':(b['started_at']-a['response_completed_at'])*1000,'from_start_ms':(b['started_at']-a['started_at'])*1000} for a,b in zip(family(lane,'inference'),family(lane,'inference')[1:]) if 'response_completed_at' in a] for lane in ['native','production']}
    if scenario=='app-retry-delay-differs':
        check('native application retry actually triggered',len(family('native','inference'))>1,True)
        check('selected composed retry actually triggered',len(family('production','inference'))>1,True)
        consumer['application_retry_boundary']={'native':'actual CLI native requests and intervals; main HTTP SDK retries=0','selected':'actual authenticated gateway request IDs/attempts and selected producer retry events; not copied native ordinals','header':row['controls'].get('retry_after'),'timings':timings,'contract':'Original application uses parseInt seconds + upward-jitter backoff; raw selected SDK uses its own immutable float/date owner. Exact randomized delay equality is not asserted.'}
    if scenario=='sdk-retry-header-precedence':
        index=int(row['case']); sends=family('production','inference')
        check('selected actual HTTP SDK physical retry contract',len(sends),[2,2,2,1,2][index])
        if index==0: check('original SDK ms0 must fall through to two-second header',bool(timings['production']) and timings['production'][0]['after_response_ms']>=1900,True)
        if index in [1,2]: check('original SDK negative/oversized hint must use bounded jitter, not seconds header or long wait',bool(timings['production']) and 250<=timings['production'][0]['after_response_ms']<1900,True)
        consumer['sdk_reference']='Original sdk-retryRequest/shouldRetry/calculateDefaultRetryTimeoutMillis recovered source contract; CLI main SDK retries=0 is a separately observed owner, not a raw native SDK invocation.'
        consumer['immutable_selected_owner_mismatch']='anthropic-client.ts retryDelayFromHeaders accepts ms0 and oversized positive values; negative ms falls through to seconds. Immutable selected pins prohibit patching this owner here.'
    if scenario=='trust-rejected':
        trust=trust_rejection({**row,'trust':{'custom_ca_enabled':False}},{'native_error':native_result.get('is_error')},{'send_error':any('send_error' in event for event in owner.get('adapter_events',[]))},records)
        consumer['trust_rejection']=trust
        check('actual composed certificate rejection independently observed',trust['observed'],True)
    if scenario=='oauth401-vs-api-key401':
        oauth=(directory/'production/config.json').is_file() and read_json(directory/'production/config.json').get('auth')=='oauth'
        check('real refresh count at actual auth owner',owner.get('auth',{}).get('refresh_requests'),1 if oauth else 0)
        check('real credential generation changes iff OAuth refresh',owner.get('auth',{}).get('generation_before')!=owner.get('auth',{}).get('generation_after'),oauth)
    if scenario=='abort-vs-timeout' and row['controls'].get('abort_after_ms'):
        check('actual selected interrupt operation observed','interrupt' in producer,True)
        check('caller abort never automatically duplicates inference',len(family('production','inference')),1)
        check('native caller abort never automatically duplicates inference',len(family('native','inference')),1)
    if scenario=='abort-vs-timeout' and row['case'] in ['headers-timeout','byte-watchdog']:
        failures=[json.loads(attempt['failure']) for attempt in attempts if attempt.get('failure')]
        phase='first_event' if row['case']=='headers-timeout' else 'stream_idle'
        check('actual gateway timeout retains its owner phase '+phase,any(failure.get('cause')=='timeout' and failure.get('phase')==phase for failure in failures),True)
        consumer['timeout_owner']={'native_header_timeout_ms':row['controls'].get('native_timeout_ms'),'native_byte_idle_override_ms':row['controls'].get('native_byte_idle_ms'),'native_byte_idle_minimum_ms':10000,'gateway_failure_records':failures,'native_internal_timer':'not instrumented; only actual stream-json/stderr, peer pacing and sends are observed'}
        if row['case']=='byte-watchdog':
            terminal=(directory/'native/stdout').read_bytes()+(directory/'native/stderr').read_bytes()
            text=terminal.decode(errors='replace').lower()
            check('native watchdog timeout has actual terminal/log evidence',any(word in text for word in ['watchdog','idle timeout','timed out','timeout']) and row['native']['duration_ms']>=10000,True)
    if scenario=='essential-only-egress':
        for lane in ['native','production']: check(lane+' actual essential settings/policy producer sends',len(family(lane,'settings'))+len(family(lane,'policy-limits'))>0,True)
    if scenario=='analytics401-anonymous-retry':
        for lane in ['native','production']:
            sends=family(lane,'analytics')
            check(lane+' actual analytics authenticated401 plus anonymous resend',len(sends),2)
            headers=[read_json(directory/lane/f'request-{item["ordinal"]}.json').get('headers',[]) for item in sends]
            authenticated=[any(key.lower() in ['authorization','x-api-key'] for key,_ in values) for values in headers]
            check(lane+' actual analytics auth removal boundary',authenticated,[True,False])
        consumer['producer_owner']='Native shared-analytics-exporter.sendBatchWithRetry; selected Noli has no matching Anthropic analytics exporter. Missing producer stays failed, never a gateway OAuth waiver.'
    return {'case':row['case'],'scenario':scenario,'findings':findings,'checks':checks,'http_requests':wire,'tls_wire':tls,'adapter_tls_wire':adapter_tls,'client_hello_diff':hello_diff,
            'physical_sends':row['physical_sends'],'producer_continuation_boundary':'distinct authenticated gateway request IDs versus per-request attempts; never copied native bodies','consumer':consumer,
            'commitment':progress,'canonical_attempts':attempts,'actual_caller_debits':debits,'auth':owner.get('auth'),'actual_router_cooldowns':owner.get('router_cooldowns'),'actual_request_timings':timings,'whole_response_parity':False}
