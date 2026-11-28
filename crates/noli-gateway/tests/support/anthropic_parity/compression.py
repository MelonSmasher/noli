"""Pinned unchanged-CLI gzip1/9 and actual production compression-owner controls.
No proprietary JS/C execution, replacement HTTP builder, or inferred native stage.
"""
from datetime import datetime,timedelta,timezone
from pathlib import Path
import hashlib
import json
import struct
import zlib
from audit import audit
from boundary import locate,SELECTOR
from compare import ranges,semantic_diff,tls_evidence
from transport_campaign import dialogue,records
from wire import capture_complete
from caller import production_input

LIMIT=8*1024*1024
ORIGIN='https://api.anthropic.com'
LEVEL_BOUNDARY='unavailable: requested levels1/9 and gzip fingerprints do not independently establish exact numeric level correctness; raw DEFLATE differences remain retained, not normalized or certified'
MANAGED_SOURCE=b'{"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.309.abc; cc_entrypoint=cli; cch=00000;"}]}'


def units(text): return len(text.encode('utf-16-le'))//2


def prompt_for_measure(count,measure,start=0):
    if count<1: raise ValueError('native envelope exceeds requested exact body threshold')
    pieces=[]; byte_count=0
    for boundary in [32768,131072,262144,393216,524288]:
        gap=boundary-1-start-byte_count
        cost=6 if measure=='bytes' else 3
        if gap<0 or gap+cost>count: continue
        pieces.extend(['a'*gap,'🧪é']); count-=gap+cost; byte_count+=gap+6
    pattern='abcdefghijklmnopqrstuvwxyz0123456789é🧪'
    width=len(pattern.encode()) if measure=='bytes' else units(pattern)
    pieces.extend([pattern*(count//width),'a'*(count%width)])
    return ''.join(pieces)


def payload_view(wire,headers):
    encodings=[value.strip().lower() for name,value in headers if name.lower()=='content-encoding']
    compressed=encodings==['gzip']
    if encodings and not compressed: raise ValueError('unknown/repeated request content encoding')
    gzip_info=None
    if compressed:
        if len(wire)<18 or wire[:3]!=b'\x1f\x8b\x08' or wire[3]!=0: raise ValueError('noncanonical gzip envelope requires explicit separate profile')
        decoder=zlib.decompressobj(16+zlib.MAX_WBITS)
        decoded=decoder.decompress(wire,LIMIT+1)
        if len(decoded)>LIMIT or not decoder.eof or decoder.unused_data or decoder.unconsumed_tail: raise ValueError('gzip truncated/multimember/trailing/inflation bound')
        crc,size=struct.unpack('<II',wire[-8:])
        if zlib.crc32(decoded)&0xffffffff!=crc or len(decoded)&0xffffffff!=size: raise ValueError('gzip CRC32/ISIZE mismatch')
        gzip_info={'header_hex':wire[:10].hex(),'mtime':struct.unpack('<I',wire[4:8])[0],'xfl':wire[8],'os':wire[9],
                   'deflate_range':[10,len(wire)-8],'deflate_sha256':hashlib.sha256(wire[10:-8]).hexdigest(),
                   'final_deflate_bytes_hex':wire[max(10,len(wire)-10):len(wire)-8].hex(),'crc32':f'{crc:08x}','isize':size,
                   'stage':'unavailable: original native branch/private adapter stage is not exposed by gzip headers'}
    else: decoded=wire
    text=decoded.decode('utf-8')
    _,end=json.JSONDecoder().raw_decode(text)
    prefix=text[:end].encode(); suffix=decoded[len(prefix):]
    if compressed and (not suffix.startswith(b'\n') or len(suffix)>257 or any(byte not in (9,32) for byte in suffix[1:])):
        raise ValueError('gzip padding differs from recovered one-LF plus0..256 spaces/tabs')
    if not compressed and suffix: raise ValueError('identity input unexpectedly has unowned trailing bytes')
    return {'compressed':compressed,'wire_bytes':len(wire),'wire_sha256':hashlib.sha256(wire).hexdigest(),
            'decoded_bytes':len(decoded),'decoded_sha256':hashlib.sha256(decoded).hexdigest(),'json_utf16_units':units(text[:end]),
            'padded_utf16_units':units(text),'json_bytes':len(prefix),'padding_range':[len(prefix),len(decoded)],
            'padding_bytes':len(suffix),'padding_sha256':hashlib.sha256(suffix).hexdigest(),'gzip':gzip_info,
            'byte_boundary_windows':[{'offset':offset,'range':[max(0,offset-8),min(len(decoded),offset+8)],'hex':decoded[max(0,offset-8):offset+8].hex(),'splits_utf8_codepoint':decoded[offset]&0xc0==0x80} for offset in [32768,131072,262144,393216,524288] if offset<len(decoded)]},prefix,decoded


def gzip_header_agreement(native,production):
    """Compare actual fixed member bytes, without inferring numeric level/stage."""
    left=native['gzip']['header_hex'] if native['compressed'] else None
    right=production['gzip']['header_hex'] if production['compressed'] else None
    return {'observed':native['compressed']==production['compressed'] and left==right,
            'native_header_hex':left,'production_header_hex':right,
            'boundary':'fixed-member-header equality only; not exact level or DEFLATE equivalence'}


def runtime_xfl_guard(case,native,production):
    """Pinned production writer guard plus separate actual native header match."""
    applicable=case['mode']==0 and native['compressed']
    expected={1:4,9:2}[case['level']]
    actual=production['gzip']['xfl'] if production['compressed'] else None
    return {'applicable':applicable,'observed':actual==expected if applicable else None,
            'requested_level':case['level'],'expected_production_xfl':expected,'actual_production_xfl':actual,
            'actual_native_xfl':native['gzip']['xfl'] if native['compressed'] else None,
            'source':'actual body::gzip -> flate2=1.1.10 GzEncoder/GzBuilder::into_header: fast1 XFL4, best9 XFL2',
            'boundary':'production blocks0 format discriminator; neither numeric native identity nor native internal stage proof'}


def member_agreement(left,right,left_inflated,right_inflated):
    """Decide literal codec equality only for the same complete padded input."""
    applicable=left_inflated==right_inflated
    member=ranges(left,right); deflate=ranges(left[10:-8],right[10:-8])
    equal=applicable and member['equal'] and deflate['equal']
    return {'applicable':applicable,'agreement':equal,
            'status':'equal' if equal else 'mismatch' if applicable else 'unavailable-inflated-inputs-differ',
            'actual_inflated_inputs':ranges(left_inflated,right_inflated),'complete_member':member,'deflate':deflate,
            'boundary':'exact actual inflated bytes including fresh padding; no normalized JSON substitution or reference re-encoding'}


def capture_integrity(capture,lanes,directory):
    """Successful HTTP never excuses incomplete endpoint byte accounting."""
    connections=capture.get('wire_connections',[])
    checks={'no_global_errors':not any(capture.get(key) for key in ['wire_errors','peer_errors','cleanup_failures'])}
    for lane in lanes: checks['observed_'+lane]=any(row.get('lane')==lane for row in connections)
    for index,row in enumerate(connections):
        checks[f'connection_{index}_declared_lane']=row.get('lane') in lanes
        checks[f'connection_{index}_complete']=capture_complete([row])
        checks[f'connection_{index}_nonempty']=all(row.get('bytes_'+direction,0)>0 for direction in ['in','out'])
    inventory,findings=tls_evidence(directory,connections,lanes=lanes)
    checks['raw_evidence_reconciled']=not findings
    return {'observed':all(checks.values()),'checks':checks,'tls_files':inventory,'findings':findings}


def certificates(work,directory_name='gzip-certificates'):
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes,serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.x509.oid import NameOID,ExtendedKeyUsageOID
    directory=work/directory_name; directory.mkdir(mode=0o700)
    root_key=rsa.generate_private_key(public_exponent=65537,key_size=2048)
    key=rsa.generate_private_key(public_exponent=65537,key_size=2048)
    now=datetime.now(timezone.utc)
    name=x509.Name([x509.NameAttribute(NameOID.COMMON_NAME,'Synthetic isolated first-party CA')])
    root=(x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(root_key.public_key())
          .serial_number(x509.random_serial_number()).not_valid_before(now-timedelta(minutes=5)).not_valid_after(now+timedelta(days=1))
          .add_extension(x509.BasicConstraints(ca=True,path_length=0),True).sign(root_key,hashes.SHA256()))
    leaf=(x509.CertificateBuilder().subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME,'api.anthropic.com')]))
          .issuer_name(name).public_key(key.public_key()).serial_number(x509.random_serial_number())
          .not_valid_before(now-timedelta(minutes=5)).not_valid_after(now+timedelta(days=1))
          .add_extension(x509.SubjectAlternativeName([x509.DNSName('api.anthropic.com')]),False)
          .add_extension(x509.BasicConstraints(ca=False,path_length=None),True)
          .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]),False).sign(root_key,hashes.SHA256()))
    (directory/'ca.pem').write_bytes(root.public_bytes(serialization.Encoding.PEM))
    (directory/'ca.der').write_bytes(root.public_bytes(serialization.Encoding.DER))
    (directory/'leaf.pem').write_bytes(leaf.public_bytes(serialization.Encoding.PEM))
    (directory/'key.pem').write_bytes(key.private_bytes(serialization.Encoding.PEM,serialization.PrivateFormat.PKCS8,serialization.NoEncryption()))
    return directory


def cases():
    result=[]
    for level in [1,9]:
        for target in [4095,4096,4097]:
            result.append({'id':f'level-{level}-runtime-units-{target}','level':level,'mode':0,'measure':'units','target':target,'turns':1})
        for target in [32767,32768,32769,131071,131072,131073]:
            result.append({'id':f'level-{level}-runtime-bytes-{target}','level':level,'mode':0,'measure':'bytes','target':target,'turns':1})
        for target in [524287,524288,524289]:
            result.append({'id':f'level-{level}-prepared-units-{target}','level':level,'mode':2,'measure':'units','target':target,'turns':1})
        result.append({'id':f'level-{level}-cold-warm-dictionary','level':level,'mode':1,'measure':'units','target':530000,'turns':2})
    return result


def probe_decision(probe,root,input_bytes,level):
    checks={'actual_owner':probe.get('owner','').startswith('actual transport::body::prepare;'),
            'exact_input_size':probe.get('input_bytes')==len(input_bytes),
            'actual_utf16_count':probe.get('input_utf16_units')==units(input_bytes.decode()),
            'minimum_predicate':probe.get('should_compress')==(units(input_bytes.decode())>=4096),
            'prepared_threshold_predicate':probe.get('blocks_eligible_on_original')==(units(input_bytes.decode())>=524288)}
    observations=[]
    for call in probe.get('calls',[]):
        wire=(root/Path(call['wire_file']).name).read_bytes()
        stage=call.get('stage')
        view,prefix,decoded=payload_view(wire,[('content-encoding','gzip')] if stage!='Identity' else [])
        if stage=='BufferedGzip': checks['runtime_xfl_'+str(call['ordinal'])]=view['gzip']['xfl']=={1:4,9:2}[level]
        expected='Identity' if units(input_bytes.decode())<4096 else 'BufferedGzip'
        if stage=='PreparedGzip':
            expected='PreparedGzip' if view['padded_utf16_units']>=524288 else expected
            checks['prepared_fixed_member_'+str(call['ordinal'])]=wire[:10]==bytes.fromhex('1f8b08000000000000ff') and wire[-10:-8]==b'\x03\x00'
        checks['stage_'+str(call['ordinal'])]=stage==expected
        checks['actual_identity_preserved_'+str(call['ordinal'])]=call.get('identity_preserved') is True and prefix==input_bytes
        observations.append({'call':call,'payload':view,'original_prefix':ranges(input_bytes,prefix)})
    checks['owner_call_observed']=bool(observations)
    return {'checks':checks,'observed':all(checks.values()),'calls':observations}


def run(directory,profile,common,work,peer_type,traced,native_executable,baseline,load):
    from peer import select_inference_requests,FIRST_PARTY_CONTROLS
    cert=certificates(work)
    home=work/'gzip-native-home'; home.mkdir()
    (home/'.claude.json').write_text('{"hasCompletedOnboarding":true,"numStartups":1}')
    report={'status':'failed','rows':[],'row_passed':False,'findings':[],
            'endpoint':{'logical_origin':ORIGIN,'physical_tcp':'127.0.0.1:443','mapping':'explicit Docker hosts and production ClientOptions.resolve; network-none','scripted_path':'/v1/messages'},
            'trust':{'expected_server_name':'api.anthropic.com','verification_enabled':True,'ca_sha256':hashlib.sha256((cert/'ca.der').read_bytes()).hexdigest()},
            'native_stage':'unavailable: Ic→kun stores private telemetry consumed by s8n(jBt); no unchanged CLI stage record exposed',
            'adapter_stage':'unavailable: no public adapter stage observer; body::prepare owner probe is separately typed, not actual adapter-internal stage',
            'level_correctness':LEVEL_BOUNDARY,
            'normalization':'Only separate padding-aware predicate removes observed JSON-end..end LF+0..256 spaces/tabs. Exact wire/decoded/header/range evidence retained; no whole-row equality or pass.',
            'probe_boundary':'real production compression owner, not native execution/actual adapter invocation parity'}
    report['endpoint']['control_requests']=[{'method':'GET','path':path,'family':family,'status':404} for path,family in FIRST_PARTY_CONTROLS.items()]
    report['codec_parameters']={'production':{'flate2':'1.1.10','backend':'zlib feature; libz-sys=1.1.30/static','deflate_window_bits':-15,'mem_level':8,'strategy':'Z_DEFAULT_STRATEGY','gzip_header':'GzBuilder default; level-specific XFL','input_chunks':131072,'flush':'finish','level':'per-case requested1/9; blocks0 XFL guard is decisive','source':'pinned Cargo.toml/Cargo.lock; flate2 src/gz/{mod,write}.rs and src/ffi/c.rs'},'reference_python_zlib':{'build_version':zlib.ZLIB_VERSION,'runtime_version':zlib.ZLIB_RUNTIME_VERSION},'native':{'embedded_bun_version':'unavailable; original artifact digest and actual advertised SDK headers retained separately','numeric_level_identity':'unobserved; not established by XFL','parameters':'requested environment and actual complete padded inputs retained per invocation'}}
    verifier=load('gzip_independent_cch','/retained/verify-cch.py')
    vectors=[]; expected_vectors={}
    def capture_native(root,prompt,level,mode,turns=1):
        root.mkdir(exist_ok=True)
        for lane in ['native','production']: (root/lane).mkdir()
        script=baseline(); script['first_party_controls']=True
        peer=peer_type(root,script,listen_port=443)
        try:
            peer.context.load_cert_chain(cert/'leaf.pem',cert/'key.pem')
            wire=peer.capture
        except BaseException:
            peer.close(); raise
        env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':str(home),'LANG':'C.UTF-8','TERM':'dumb','TMPDIR':'/tmp',
             'CLAUDE_CONFIG_DIR':str(home/'.claude'),'ANTHROPIC_BASE_URL':ORIGIN,'ANTHROPIC_API_KEY':profile['credential'],
             'NODE_EXTRA_CA_CERTS':str(cert/'ca.pem'),'DISABLE_AUTOUPDATER':'1','CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC':'1',
             'CLAUDE_CODE_MAX_RETRIES':'0','CLAUDE_CODE_MAX_OUTPUT_TOKENS':'512','CLAUDE_CODE_ENTRYPOINT':'sdk-cli',
             'CLAUDE_CODE_GZIP_REQUEST_BODIES':'true','CLAUDE_CODE_GZIP_REQUEST_BODY_LEVEL':str(level),'CLAUDE_CODE_GZIP_REQUEST_BODY_BLOCKS':str(mode)}
        command=[native_executable(),'-p','--input-format','stream-json','--output-format','stream-json','--verbose','--include-partial-messages',
                 '--system-prompt','Offline synthetic fixture.','--model','claude-sonnet-4-6','--tools','','--strict-mcp-config',
                 '--settings','{"disableAllHooks":true}','--no-session-persistence','--max-turns','2']
        try:
            native=dialogue(command,env,root/'native',prompt,turns,inter_turn_pause_ms=2000 if turns==2 else 0)
            native['egress']=audit(root/'native/network.trace.gz',{443},command[0])
        except BaseException:
            (root/'failed-capture-cleanup.json').write_text(json.dumps(finalize(root,peer,wire),indent=2)+'\n')
            raise
        return peer,wire,native

    def finalize(root,peer,wire):
        failures=[]
        for name,resource in [('peer',peer)]:
            try: resource.close()
            except Exception as error: failures.append({'resource':name,'failure_class':type(error).__name__})
        return {'wire_errors':wire.errors,'peer_errors':peer.errors,'cleanup_failures':failures,'connections':peer.connections,'wire_connections':wire.connections,'physical_attempts':peer.attempts,
                'physical_sends':{lane:{'started':peer.request_counts[lane],'completed':sum(attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane),'partial':sum(not attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane)} for lane in ['native','production']}}

    def signer_vector(name,wire,headers,target,source=None,cap=None,reference=None):
        if len(wire)>1024*1024: raise ValueError('signer vector exceeds CH1 bound')
        vector={'id':name,'body_hex':wire.hex(),'headers':headers,'path_and_query':target,'owned_body_hex':source.hex() if source else None,
                'reset_owned_system':False,'expect':'changed' if reference is not None and reference!=wire else 'unchanged','error_stage':None}
        if cap: vector['native_owned_slot']=cap
        vectors.append(vector)
        expected_vectors[name]=(wire if reference is None else reference,'native_capture' if cap else 'managed')

    try:
        calibration=directory/'calibration'
        peer,wire,native=capture_native(calibration,'a',1,0)
        observation=finalize(calibration,peer,wire)
        observation['integrity']=capture_integrity(observation,['native'],calibration)
        (calibration/'observation.json').write_text(json.dumps({'native':native,**observation},indent=2)+'\n')
        if native['exit_code']!=0 or not native['all_clients_reaped'] or native['capture_failures'] or not native['egress']['passed'] or not observation['integrity']['observed']:
            raise ValueError('native gzip calibration failed process/isolation/capture predicates')
        request=select_inference_requests(calibration/'native',peer.attempts,'native',peer.request_counts['native'],1)[0]
        observation['inference_request_ordinals']=[request['ordinal']]
        (calibration/'observation.json').write_text(json.dumps({'native':native,**observation},indent=2)+'\n')
        view,raw,_=payload_view((calibration/'native'/f'request-{request["ordinal"]}.body').read_bytes(),request['headers'])
        envelope={'units':view['json_utf16_units']-1,'bytes':view['json_bytes']-1}
        if raw.count(b'"a"')!=1: raise ValueError('native calibration prompt raw offset is not unique')
        prompt_start=raw.index(b'"a"')+1
        report['calibration']={'native':native,'payload':view,'envelope':envelope,'body_sha256':hashlib.sha256(raw).hexdigest()}
        report['calibration']['prompt_raw_offset']=prompt_start
        for case in cases():
            root=directory/case['id']; row={'case':case,'findings':[],'row_passed':False,'level_correctness':LEVEL_BOUNDARY}; report['rows'].append(row)
            root.mkdir()
            peer=wire=None
            try:
                prompt=prompt_for_measure(case['target']-envelope[case['measure']],case['measure'],prompt_start)
                prompts=[prompt,'Continue briefly.'] if case['turns']==2 else prompt
                peer,wire,row['native']=capture_native(root,prompts,case['level'],case['mode'],case['turns'])
                inputs=[]; native_views=[]; caller_inputs=[]
                native_requests=select_inference_requests(root/'native',peer.attempts,'native',peer.request_counts['native'],case['turns'])
                row['native_inference_ordinals']=[request['ordinal'] for request in native_requests]
                for ordinal in range(case['turns']):
                    request=native_requests[ordinal]; physical=request['ordinal']
                    entity=(root/'native'/f'request-{physical}.body').read_bytes()
                    view,raw,decoded=payload_view(entity,request['headers'])
                    measured=view['json_bytes'] if case['measure']=='bytes' else view['json_utf16_units']
                    if ordinal==0 and measured!=case['target']: raise ValueError('actual native raw JSON threshold differs from calibrated '+case['measure']+' target')
                    if ordinal==0:
                        prompt_bytes=prompt.encode()
                        if raw.count(prompt_bytes)!=1 or raw.index(prompt_bytes)!=prompt_start: raise ValueError('native prompt offset changed after exact body calibration')
                        row['planned_multibyte_crossings']=[offset for offset in [32768,131072,262144,393216,524288] if 0<=offset-1-prompt_start and prompt_bytes[offset-1-prompt_start:offset+3-prompt_start]=='🧪'.encode()]
                        if any(raw[offset-1:offset+3]!='🧪'.encode() for offset in row['planned_multibyte_crossings']): raise ValueError('native actual dictionary-window bytes did not retain planned multibyte split')
                    if view['compressed']!=(view['json_utf16_units']>=4096): raise ValueError('native observed compression differs from actual UTF16 minimum')
                    target=root/'production'/f'input-{ordinal}.json'; target.write_bytes(raw); inputs.append(str(target)); native_views.append(view)
                    caller_inputs.append(production_input(target,root/'native',physical,transform='gzip-json-prefix' if view['compressed'] else 'identity'))
                    (root/'native'/f'request-{physical}.decoded').write_bytes(decoded)
                    if view['compressed']:
                        (root/'native'/f'request-{physical}.deflate').write_bytes(entity[10:-8])
                        if locate(decoded)['digits']!='00000': raise ValueError('native compressed decoded CCH was reattested instead of preserved zero')
                        signer_vector(case['id']+f'-native-wire-{ordinal}',entity,request['headers'],request['target'],source=MANAGED_SOURCE)
                        slot=locate(decoded); selected,_=verifier.hash_input(decoded)
                        digits=f'{verifier.hash64(selected)&0xfffff:05x}'.encode()
                        if digits==b'00000': raise ValueError('decoded positive hash coincidentally zero; no discriminating positive control')
                        reference=decoded[:slot['offset']]+digits+decoded[slot['offset']+5:]
                        signer_vector(case['id']+f'-decoded-precompress-{ordinal}',decoded,request['headers'],request['target'],
                                      cap={'text_start':slot['text_start'],'text_end':slot['text_end'],'cch_offset':slot['offset']},reference=reference)
                row['native_payloads']=native_views
                row['production_input_provenance']=caller_inputs
                peer.lane='production'
                cfg={'origin':ORIGIN+'/','first_party_compression_fixture':True,'auth':'api-key','producer':'native-passthrough',
                     'input':inputs[0],'inputs':inputs,'production_inputs':caller_inputs,'logical_turns':case['turns'],'inter_turn_pause_ms':2000 if case['turns']==2 else 0,
                     'ca_der':str(cert/'ca.der'),'compression_enabled':True,'compression_level':case['level'],'compression_block_mode':case['mode'],
                     'report':str(root/'production/consumer.json'),'raw_response':str(root/'production/response.raw')}
                (root/'production/config.json').write_text(json.dumps(cfg,indent=2)+'\n')
                production_home=work/(case['id']+'-gzip-production'); production_home.mkdir()
                env={'PATH':'/usr/bin:/bin','HOME':str(production_home),'LANG':'C.UTF-8','TMPDIR':'/tmp','PARITY_CONFIG':str(root/'production/config.json')}
                row['production']=traced(['/production','--ignored','--exact','production_boundary','--nocapture'],env,root/'production',timeout=120)
                row['production']['egress']=audit(root/'production/network.trace.gz',{443},'/production')
                consumer=json.loads((root/'production/consumer.json').read_text()); row['consumer']=consumer
                consumers=consumer.get('turns',[consumer]); finals=[value for value in records(root/'native/stdout') if value.get('type')=='result']
                checks={'native_complete':row['native']['exit_code']==0 and row['native']['all_clients_reaped'] and not row['native']['capture_failures'],
                        'both_audits':row['native']['egress']['passed'] and row['production']['egress']['passed'],
                        'actual_adapter_executed':row['production']['exit_code']==0 and consumer.get('logical_sends')==case['turns'],
                        'native_success':len(finals)==case['turns'] and all(value.get('is_error') is False and value.get('result')=='fixture é' for value in finals),
                        'production_success':len(consumers)==case['turns'] and all(value.get('status')==200 and 'assembled' in value and 'native_response' in value and value['native_response'].get('stop_reason')=='end_turn' and sum('stop' in event for event in value.get('events',[]))==1 and not any(key in value for key in ['send_error','stream_error','assembly_error','assembly_push_error','native_emit_error']) and not any('error' in event for event in value.get('events',[])) for value in consumers)}
                for ordinal,value in enumerate(consumers):
                    content=value.get('native_response',{}).get('content',[])
                    checks['actual_production_text_'+str(ordinal)]=bool(content) and content[0].get('type')=='text' and content[0].get('text')=='fixture é'
                if case['turns']==2:
                    native_pauses=row['native'].get('inter_turn_pauses',[])
                    production_pause=consumers[0].get('post_response_inter_turn_pause',{}) if consumers else {}
                    checks['actual_native_warm_pause']=len(native_pauses)==1 and native_pauses[0]['requested_ms']==2000 and native_pauses[0]['observed_ms']>=1900
                    checks['actual_production_warm_pause']=production_pause.get('requested_ms')==2000 and production_pause.get('observed_ms',0)>=1900
                differences=[]; production_views=[]
                production_requests=select_inference_requests(root/'production',peer.attempts,'production',peer.request_counts['production'],case['turns'])
                row['production_inference_ordinals']=[request['ordinal'] for request in production_requests]
                for ordinal in range(case['turns']):
                    left=root/'native'/f'request-{native_requests[ordinal]["ordinal"]}.body'; right=root/'production'/f'request-{production_requests[ordinal]["ordinal"]}.body'
                    a=json.loads(left.with_suffix('.json').read_text()); b=json.loads(right.with_suffix('.json').read_text())
                    view,prefix,decoded=payload_view(right.read_bytes(),b['headers']); production_views.append(view)
                    right.with_suffix('.decoded').write_bytes(decoded)
                    if view['compressed']: right.with_suffix('.deflate').write_bytes(right.read_bytes()[10:-8])
                    source=Path(inputs[ordinal]).read_bytes()
                    differences.append({'ordinal':ordinal,'native_physical_ordinal':a['ordinal'],'production_physical_ordinal':b['ordinal'],'exact_wire':ranges(left.with_suffix('.http').read_bytes(),right.with_suffix('.http').read_bytes()),
                                        'exact_entity':ranges(left.read_bytes(),right.read_bytes()),'ordered_headers':{'native':a['headers'],'production':b['headers'],'equal':a['headers']==b['headers']},
                                        'padding_aware_original_json':ranges(source,prefix),'json_fields':semantic_diff(json.loads(source),json.loads(prefix)),
                                        'deflate_ranges':ranges(left.read_bytes()[10:-8],right.read_bytes()[10:-8]) if native_views[ordinal]['compressed'] and view['compressed'] else {'status':'identity-or-encoding-difference'}})
                    differences[-1]['fixed_gzip_header']=gzip_header_agreement(native_views[ordinal],view)
                    checks['native_production_gzip_header_'+str(ordinal)]=differences[-1]['fixed_gzip_header']['observed']
                    guard=runtime_xfl_guard(case,native_views[ordinal],view)
                    differences[-1]['runtime_xfl_guard']=guard
                    if guard['applicable']: checks['production_blocks0_fast_max_xfl_'+str(ordinal)]=guard['observed']
                    if native_views[ordinal]['compressed'] and view['compressed']:
                        member=member_agreement(left.read_bytes(),right.read_bytes(),left.with_suffix('.decoded').read_bytes(),decoded)
                        differences[-1]['literal_codec_agreement']=member
                        if member['applicable']:
                            checks['exact_member_for_equal_inflated_input_'+str(ordinal)]=member['complete_member']['equal']
                            checks['exact_deflate_for_equal_inflated_input_'+str(ordinal)]=member['deflate']['equal']
                    else: differences[-1]['literal_codec_agreement']={'agreement':False,'status':'not-applicable-identity-or-encoding-difference'}
                    checks['production_minimum_'+str(ordinal)]=view['compressed']==(units(prefix.decode())>=4096)
                    checks['exact_json_prefix_'+str(ordinal)]=prefix==source
                    if view['compressed']:
                        checks['production_final_compressed_cch_'+str(ordinal)]=locate(decoded)['digits']=='00000'
                        signer_vector(case['id']+f'-production-wire-{ordinal}',right.read_bytes(),b['headers'],b['target'],source=MANAGED_SOURCE)
                row.update(checks=checks,differences=differences,production_payloads=production_views)
                probe_root=root/'owner-probe'; probe_root.mkdir()
                probe_cfg={'compression_probe':True,'input':inputs[0],'compression_level':case['level'],'compression_block_mode':case['mode'],'report':str(probe_root/'probe.json')}
                (probe_root/'config.json').write_text(json.dumps(probe_cfg,indent=2)+'\n')
                probe_home=work/(case['id']+'-gzip-probe'); probe_home.mkdir()
                env={'PATH':'/usr/bin:/bin','HOME':str(probe_home),'LANG':'C.UTF-8','TMPDIR':'/tmp','PARITY_CONFIG':str(probe_root/'config.json')}
                invoked=traced(['/production','--ignored','--exact','production_boundary','--nocapture'],env,probe_root,timeout=30)
                invoked['egress']=audit(probe_root/'network.trace.gz',set(),'/production')
                probe=json.loads((probe_root/'probe.json').read_text())
                decision=probe_decision(probe,probe_root,Path(inputs[0]).read_bytes(),case['level'])
                if case['mode']==1:
                    decision['checks']['cold_then_actual_prepared']=probe['calls'][0]['stage']=='BufferedGzip' and probe['calls'][-1]['stage']=='PreparedGzip'
                    decision['observed']=all(decision['checks'].values())
                if case['mode']==2:
                    decision['checks']['actual_prepared_selected']=probe['calls'][0]['stage']=='PreparedGzip'
                    decision['observed']=all(decision['checks'].values())
                row['owner_probe']={'invocation':invoked,'report':probe,'decision':decision}
                if invoked['exit_code']!=0 or not invoked['egress']['passed'] or not decision['observed']: row['findings'].append('actual compression-owner stage/predicate failure')
                for call in [probe['calls'][0],probe['calls'][-1]] if len(probe['calls'])>1 else probe['calls']:
                    if call['stage']!='Identity':
                        body=(probe_root/Path(call['wire_file']).name).read_bytes()
                        signer_vector(case['id']+'-owner-wire-'+str(call['ordinal']),body,[('anthropic-version','2023-06-01'),('content-encoding','gzip')],'/v1/messages?beta=true',source=MANAGED_SOURCE)
                row['findings'].extend(name for name,passed in checks.items() if not passed)
            except Exception as error:
                row.update(failure_class=type(error).__name__); row['findings'].append(str(error))
            finally:
                if peer is not None and wire is not None:
                    row['capture']=finalize(root,peer,wire)
                    row['capture']['integrity']=capture_integrity(row['capture'],['native','production'],root)
                    if not row['capture']['integrity']['observed']: row['findings'].append('wire/peer/cleanup or endpoint observation failure')
                    try:
                        for lane in ['native','production']:
                            selected=select_inference_requests(root/lane,peer.attempts,lane,peer.request_counts[lane],case['turns'])
                            if [request['ordinal'] for request in selected]!=row.get(lane+'_inference_ordinals'): raise ValueError('inference binding changed during capture drain')
                    except (ValueError,OSError,KeyError) as error: row['findings'].append('final physical request classification failed: '+str(error))
                    if row['capture']['physical_sends']['native']!=row['capture']['physical_sends']['production']: row['findings'].append('native and production physical sends differ, including essential control requests')
                    row['tls_files']=row['capture']['integrity']['tls_files']; row['findings'].extend(row['capture']['integrity']['findings'])
                row['status']='mismatch' if row['findings'] else 'gzip-controls-observed-level-and-internal-stages-open'
                (root/'gzip.json').write_text(json.dumps(row,indent=2)+'\n')
        if not Path('/signer-production').exists(): raise ValueError('actual independently pinned noli_gateway library-test signer artifact required')
        if not vectors or len(vectors)>128: raise ValueError('CH1 vector cardinality outside declared bounds')
        input_path=directory/'signer-input.json'; output_path=directory/'signer-output.json'
        encoded=json.dumps(vectors).encode()
        if len(encoded)>16*1024*1024: raise ValueError('gzip CH1 input exceeds16MiB')
        input_path.write_bytes(encoded)
        signer=directory/'final-signing'; signer.mkdir(); signer_home=work/'gzip-signer-home'; signer_home.mkdir()
        env={'PATH':'/usr/bin:/bin','HOME':str(signer_home),'LANG':'C.UTF-8','TMPDIR':'/tmp','PARITY_BOUNDARY_INPUT':str(input_path),'PARITY_BOUNDARY_OUTPUT':str(output_path)}
        invocation=traced(['/signer-production','--ignored','--exact',SELECTOR,'--nocapture','--test-threads=1'],env,signer,timeout=90)
        invocation['egress']=audit(signer/'network.trace.gz',set(),'/signer-production')
        if invocation['exit_code']!=0 or not invocation['egress']['passed'] or '1 passed' not in (signer/'stdout').read_text(): raise ValueError('actual final signer control did not execute successfully')
        outputs=json.loads(output_path.read_text())
        if [value.get('id') for value in outputs]!=[value['id'] for value in vectors]: raise ValueError('gzip CH1 output order/cardinality differs')
        decisions=[]
        for value,vector in zip(outputs,vectors):
            expected,ownership=expected_vectors[value['id']]
            diff=ranges(expected,bytes.fromhex(value['body_hex']))
            passed=diff['equal'] and value.get('ownership')==ownership and value.get('changed')==(vector['expect']=='changed')
            decisions.append({'id':value['id'],'ownership':ownership,'byte_diff':diff,'observed':passed})
        report['final_signing']={'invocation':invocation,'decisions':decisions,'boundary':'Compressed-byte controls use explicit synthetic managed capability solely to exercise final raw-byte gate; decoded positives use test-only native_capture capability, NOT actual producer minting parity.'}
        if not all(value['observed'] for value in decisions): report['findings'].append('actual final signer changed compressed bytes or failed decoded positive')
    except Exception as error:
        report.update(failure_class=type(error).__name__); report['findings'].append(str(error))
    if report['rows'] and not report['findings'] and all(not row['findings'] for row in report['rows']): report['status']='gzip-controls-observed-level-and-internal-stages-open'
    (directory/'gzip-campaign.json').write_text(json.dumps(report,indent=2)+'\n')
    return report
