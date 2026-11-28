"""Unchanged CLI byte-window controls plus separately typed private signer inputs.
No JavaScript interpreter mode, copied builder or reconstructed native execution.
"""
from pathlib import Path
import hashlib
import json
from audit import audit
from compare import ranges

SELECTOR='provider::anthropic::signing::tests::native_boundary_oracle'
ANCHOR=b'"system":['
MARKER=b'cch='


def locate(body):
    """Inspect actual raw native spelling; never repair/re-encode captured bytes."""
    parsed=json.loads(body)
    first=parsed['system'][0]['text']
    if not first.startswith('x-anthropic-billing-header: cc_version=2.1.309.'):
        raise ValueError('native first system text is not original attribution')
    anchor=body.find(ANCHOR)
    prefix=json.dumps(first,ensure_ascii=False,separators=(',',':')).encode()
    text=body.find(prefix,anchor)
    marker=body.find(MARKER,text,text+len(prefix))
    if anchor<0 or text<0 or marker<0: raise ValueError('native raw attribution spelling not found')
    offset=marker+len(MARKER)
    digits=body[offset:offset+5]
    if len(digits)!=5 or any(c not in b'0123456789abcdef' for c in digits): raise ValueError('native checksum spelling not five lowercase hex digits')
    return {'anchor':anchor,'marker':marker,'offset':offset,'marker_end':offset+5-anchor,
            'text_start':text,'text_end':text+len(prefix),'digits':digits.decode(),'owned_grammar':first.endswith('cch='+digits.decode()+';')}


def entrypoint_for_window(body,end):
    position=locate(body)
    if body.count(b'cc_entrypoint=a;')!=1: raise ValueError('calibration entrypoint was not preserved exactly once')
    length=1+end-position['marker_end']
    if length<1 or length>1024: raise ValueError('required native entrypoint outside declared bound')
    return 'a'*length


def run(directory,profile,common,work,peer_type,traced,native_executable,baseline,load):
    report={'status':'failed','native_match':'not-established','evidence_class':'unchanged-native-versus-actual-private-signer',
            'native_controls':[],'private_interface_controls':[],'findings':[],
            'boundary':'CH1 is the real private signer selector, not the adapter/listener or producer ownership path. Native bytes stay original; counterfactual edits are separately typed.'}
    verifier=load('boundary_independent_cch','/retained/verify-cch.py')
    driver=Path('/signer-production')
    if not driver.exists():
        report.update(status='blocked',findings=['actual noli_gateway --lib test artifact and its independent build record not supplied'])
        return report
    from compression import certificates,ORIGIN,capture_integrity
    from peer import select_inference_requests,FIRST_PARTY_CONTROLS
    cert=certificates(work,'signer-certificates')
    report['endpoint']={'logical_origin':ORIGIN,'physical_tcp':'127.0.0.1:443','mapping':'explicit Docker hosts; network-none; no external DNS or route'}
    report['endpoint']['control_requests']=[{'method':'GET','path':path,'family':family,'status':404} for path,family in FIRST_PARTY_CONTROLS.items()]
    report['trust']={'expected_server_name':'api.anthropic.com','verification_enabled':True,'ca_sha256':hashlib.sha256((cert/'ca.der').read_bytes()).hexdigest()}

    def capture(label,entrypoint):
        root=directory/label; root.mkdir()
        for lane in ['native','production']: (root/lane).mkdir()
        home=work/(directory.name+'-'+label); home.mkdir()
        (home/'.claude.json').write_text('{"hasCompletedOnboarding":true,"numStartups":1}')
        script={'status':200,'headers':[],'body':b''.join(baseline()),'split':None,'delay':0,'close':False,'first_party_controls':True}
        peer=peer_type(root,script,listen_port=443)
        try:
            peer.context.load_cert_chain(cert/'leaf.pem',cert/'key.pem')
            wire=peer.capture
        except BaseException:
            peer.close(); raise
        env={'PATH':'/usr/local/bin:/usr/bin:/bin','LANG':'C.UTF-8','TERM':'dumb','TMPDIR':'/tmp','HOME':str(home),
             'CLAUDE_CONFIG_DIR':str(home/'.claude'),'ANTHROPIC_BASE_URL':ORIGIN,
             'ANTHROPIC_API_KEY':profile['credential'],'NODE_EXTRA_CA_CERTS':str(cert/'ca.pem'),
             'DISABLE_AUTOUPDATER':'1','CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC':'1','CLAUDE_CODE_MAX_RETRIES':'0',
             'CLAUDE_CODE_MAX_OUTPUT_TOKENS':'512','CLAUDE_CODE_ENTRYPOINT':entrypoint}
        command=[native_executable(),'-p','--output-format','stream-json','--verbose','--include-partial-messages',
                 '--model','claude-sonnet-4-6','--tools','','--strict-mcp-config','--settings','{"disableAllHooks":true}',
                 '--no-session-persistence','--max-turns','1']
        try: observation=traced(command,env,root/'native',common['prompt'].encode())
        finally:
            peer.close()
        observation.update(egress=audit(root/'native/network.trace.gz',{wire.port},command[0]),
                           wire_connections=wire.connections,wire_errors=wire.errors,peer_errors=peer.errors,
                           physical_starts=peer.request_counts['native'],physical_attempts=peer.attempts,connections=peer.connections)
        observation['integrity']=capture_integrity(observation,['native'],root)
        (root/'observation.json').write_text(json.dumps(observation,indent=2)+'\n')
        if observation['exit_code']!=0 or not observation['egress']['passed'] or wire.errors or peer.errors:
            raise ValueError('native control failed process/isolation/capture predicates: '+label)
        selected=select_inference_requests(root/'native',peer.attempts,'native',peer.request_counts['native'],1)
        observation['inference_request_ordinals']=[request['ordinal'] for request in selected]
        (root/'observation.json').write_text(json.dumps(observation,indent=2)+'\n')
        if not observation['integrity']['observed']: raise ValueError('native TLS endpoint raw observation missing or incomplete: '+label)
        if any(not attempt.get('request_complete') or not attempt.get('response_complete') for attempt in peer.attempts): raise ValueError('native physical request or response incomplete: '+label)
        request=selected[0]
        body=(root/'native'/f'request-{request["ordinal"]}.body').read_bytes()
        if any(k.lower()=='content-encoding' for k,v in request['headers']): raise ValueError('native window control requires observed identity bytes, not decoded gzip')
        values=[json.loads(line) for line in (root/'native/stdout').read_text().splitlines() if line.startswith('{')]
        finals=[value for value in values if value.get('type')=='result']
        if len(finals)!=1 or finals[0].get('is_error') or finals[0].get('result')!='fixture é': raise ValueError('native control did not complete the actual scripted response')
        return root,body,request,observation

    vectors=[]; expected={}
    def vector(name,body,headers,target,expect='unchanged',stage=None,reference=None,evidence='private-interface-counterfactual',reset=False,native_slot=None):
        row={'id':name,'body_hex':body.hex(),'headers':headers,'path_and_query':target,'owned_body_hex':None,
             'reset_owned_system':reset,'expect':expect,'error_stage':stage}
        if native_slot is not None: row['native_owned_slot']=native_slot
        vectors.append(row)
        record={'id':name,'evidence_class':evidence,'input_sha256':hashlib.sha256(body).hexdigest(),
                'expected_decision':expect,'error_stage':stage,'reference_sha256':hashlib.sha256(reference).hexdigest() if reference is not None else None}
        record['ownership']='native_capture' if native_slot is not None else 'managed'
        report['private_interface_controls'].append(record)
        expected[name]=(record,reference)

    try:
        calibration,body,request,observation=capture('calibration','a')
        report['calibration']={'directory':str(calibration),'position':locate(body),'argv':observation['argv']}
        originals=[]
        for end in [299,300,301]:
            entrypoint=entrypoint_for_window(body,end)
            root,raw,headers,observed=capture('native-marker-end-'+str(end),entrypoint)
            slot=locate(raw)
            if slot['marker_end']!=end: raise ValueError('actual native marker-end offset differs from requested '+str(end))
            zero=raw[:slot['offset']]+b'00000'+raw[slot['offset']+5:]
            selected,excluded=verifier.hash_input(zero)
            digest=f'{verifier.hash64(selected)&0xfffff:05x}'
            wanted=digest if end<=300 else '00000'
            control={'id':'native-marker-end-'+str(end),'position':slot,'expected_native_checksum':wanted,
                     'observed_native_checksum':slot['digits'],'filtered_input_sha256':hashlib.sha256(selected).hexdigest(),
                     'whole_body_checksum':f'{verifier.hash64(zero)&0xfffff:05x}','excluded_ranges':excluded,
                     'native_entity_sha256':hashlib.sha256(raw).hexdigest(),'native_argv':observed['argv'],
                     'native_environment':observed['environment'],'status':'observed' if slot['digits']==wanted else 'mismatch'}
            report['native_controls'].append(control)
            if slot['digits']!=wanted: report['findings'].append(control['id']+' unchanged native decision differs from recovered window predicate')
            if end<=300 and control['whole_body_checksum']==slot['digits']: report['findings'].append(control['id']+' whole-body negative control failed to discriminate')
            vector(control['id']+'-original',raw,headers['headers'],headers['target'],
                   stage=None if slot['owned_grammar'] else 'owned_slot',expect='unchanged' if slot['owned_grammar'] else 'error',
                   reference=raw if slot['owned_grammar'] else None,evidence='original-unchanged-native-entity')
            vector(control['id']+'-zeroed',zero,headers['headers'],headers['target'],
                   stage=None if slot['owned_grammar'] else 'owned_slot',expect=('changed' if zero!=raw else 'unchanged') if slot['owned_grammar'] else 'error',
                   reference=raw if slot['owned_grammar'] else None,evidence='exact-native-entity-with-explicit-five-byte-reset')
            vector(control['id']+'-native-capability',zero,headers['headers'],headers['target'],
                   expect='changed' if zero!=raw else 'unchanged',reference=raw,
                   evidence='native-capture-test-only-capability; NOT managed production ownership parity',
                   native_slot={'text_start':slot['text_start'],'text_end':slot['text_end'],'cch_offset':slot['offset']})
            originals.append((raw,zero,headers,slot))
        # This branch is an actual boundary distinction, never fabricated native equality.
        raw,zero,headers,slot=originals[0]
        if not slot['owned_grammar']:
            report['ownership_boundary']='actual private owned_slot rejects legitimate native billing suffix; final native-v-production checksum comparison unavailable at production minting boundary'
        else:
            report['ownership_boundary']='captured native billing text is accepted by actual production owned_slot; only explicit zeroed vectors compare final checksum bytes'
        native_cap={'text_start':slot['text_start'],'text_end':slot['text_end'],'cch_offset':slot['offset']}
        for name,target,hs,data,cap in [
            ('no-version',headers['target'],[(k,v) for k,v in headers['headers'] if k.lower()!='anthropic-version'],zero,native_cap),
            ('wrong-path','/not-messages',headers['headers'],zero,native_cap),
            ('spaced-system-anchor',headers['target'],headers['headers'],zero.replace(ANCHOR,b'"system": [',1),{key:value+1 for key,value in native_cap.items()}),
        ]:
            vector(name,data,hs,target,reference=data,native_slot=cap)
        # Arbitrary raw/header/path cases are PRIVATE INTERFACE inputs only.
        # Expected hashes use retained independent analysis, never Noli itself.
        for name,target,hs,data in [
            ('path-substring-query','/other?next=/v1/messages',headers['headers'],zero),
            ('empty-version-present',headers['target'],[(key,'' if key.lower()=='anthropic-version' else value) for key,value in headers['headers']],zero),
            ('nested-excluded-literals',headers['target'],headers['headers'],zero[:-1]+b',"private_fixture":{"max_tokens":17,"fallbacks":[{"model":"nested","a":[[1,2]]}],"fallback_credit_token":"synthetic","schema":{"model":"schema-value","properties":{"max_tokens":{"type":"number"}}}}}'),
        ]:
            selected,_=verifier.hash_input(data)
            digits=f'{verifier.hash64(selected)&0xfffff:05x}'.encode()
            reference=data[:slot['offset']]+digits+data[slot['offset']+5:]
            vector(name,data,hs,target,expect='changed' if reference!=data else 'unchanged',reference=reference,native_slot=native_cap)
        vector('invalid-native-span',zero,headers['headers'],headers['target'],expect='error',stage='native_slot',native_slot={**native_cap,'text_start':native_cap['text_start']+1})
        vector('malformed-raw-private-interface',b'{',headers['headers'],headers['target'],expect='error',stage='owned_slot')
        vector('escaped-slot-private-interface',zero.replace(b'cch=00000',b'cch=\\u00300000',1),headers['headers'],headers['target'],expect='error',stage='owned_slot')
        (directory/'boundary-input.json').write_text(json.dumps(vectors,indent=2)+'\n')
        home=work/(directory.name+'-signer'); home.mkdir()
        env={'PATH':'/usr/bin:/bin','HOME':str(home),'LANG':'C.UTF-8','TMPDIR':'/tmp',
             'PARITY_BOUNDARY_INPUT':str(directory/'boundary-input.json'),'PARITY_BOUNDARY_OUTPUT':str(directory/'boundary-output.json')}
        invocation=directory/'signer'; invocation.mkdir()
        result=traced([str(driver),'--ignored','--exact',SELECTOR,'--nocapture','--test-threads=1'],env,invocation)
        result['egress']=audit(invocation/'network.trace.gz',set(),str(driver))
        report['private_signer_invocation']=result
        stdout=(invocation/'stdout').read_text()
        if result['exit_code']!=0 or not result['egress']['passed'] or '1 passed' not in stdout or '0 passed' in stdout:
            raise ValueError('actual private signer selector failed or did not execute exactly one test')
        output=json.loads((directory/'boundary-output.json').read_text())
        if [item.get('id') for item in output]!=[item['id'] for item in vectors]: raise ValueError('private signer output order/cardinality differs')
        for item in output:
            record,reference=expected[item['id']]
            if record['expected_decision']=='error':
                record['observed_error']=item.get('error')
                record['observed']=item.get('error')=={'stage':record['error_stage'],'code':'invalid_request'} and 'body_hex' not in item and item.get('ownership')==record['ownership']
            else:
                actual=bytes.fromhex(item['body_hex'])
                record['byte_diff']=ranges(reference,actual)
                record['observed']=record['byte_diff']['equal'] and item.get('changed')==(record['expected_decision']=='changed') and item.get('ownership')==record['ownership']
            if not record['observed']: report['findings'].append(record['id']+' actual signer result differs from independently declared decision/bytes')
        report['status']='native-boundary-observed-ownership-open' if not report['findings'] else 'failed'
    except Exception as error:
        report['failure_class']=type(error).__name__; report['findings'].append(str(error))
    (directory/'native-boundary.json').write_text(json.dumps(report,indent=2)+'\n')
    return report
