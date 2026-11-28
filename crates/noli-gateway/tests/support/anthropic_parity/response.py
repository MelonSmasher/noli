"""Decisive consumer predicates, not a second decoder or copied implementation.
Native expectations: retained original 21-row expected_static and Bkn/XEe/ETo ranges.
Canonical expectations: reviewed response-owner anthropic_response_parity contracts.
CLI aggregation is never forced to equal authoritative canonical Count snapshots.
"""
from pathlib import Path
import json

ABSENT={'state':'absent'}


def get(value,*keys):
    for key in keys:
        if isinstance(value,dict) and key in value: value=value[key]
        elif isinstance(value,list) and isinstance(key,int) and 0<=key<len(value): value=value[key]
        else: return ABSENT
    return value


def sanitized_forwarding(scenario,actual,supplied):
    contracts={
        'block-order-closed-or-missing':(b'event: content_block_delta\n','invalid_request_error'),
        'partial-output-retry-commit':(b'event: error\n','overloaded_error'),
        'sse-error-vs-http-error':(None,'overloaded_error'),
        'sse-completion-json-error':(None,'invalid_request_error'),
        'sse-event-payload-disagreement':(None,'invalid_request_error'),
        'sse-message-stop-not-terminal':(None,'invalid_request_error'),
        'sse-unknown-name':('eof','api_error'),
        'sse-line-splits':('eof','api_error'),
        'sse-no-blank-eof':(None,'api_error'),
    }
    boundary,error_type=contracts[scenario]
    end=len(supplied) if boundary=='eof' else (0 if boundary is None else supplied.find(boundary))
    checks={'accepted_boundary_available':end>=0}
    prefix=supplied[:max(0,end)]
    checks['exact_accepted_complete_frame_prefix']=actual.startswith(prefix)
    suffix=actual[len(prefix):]
    checks['single_complete_error_frame']=suffix.startswith(b'event: error\ndata: ') and suffix.endswith(b'\n\n') and suffix.count(b'\n\n')==1
    def unique(pairs):
        value=dict(pairs)
        if len(value)!=len(pairs): raise ValueError('duplicate error envelope key')
        return value
    try: envelope=json.loads(suffix[len(b'event: error\ndata: '):-2],object_pairs_hook=unique) if checks['single_complete_error_frame'] else None
    except (ValueError,UnicodeDecodeError): envelope=None
    error=envelope.get('error') if isinstance(envelope,dict) else None
    checks['closed_public_error_envelope']=isinstance(envelope,dict) and set(envelope)=={'type','error'} and envelope.get('type')=='error' and isinstance(error,dict) and set(error)=={'type','message'}
    checks['expected_public_error_type']=isinstance(error,dict) and error.get('type')==error_type
    message=error.get('message') if isinstance(error,dict) else None
    private=[]
    for line in supplied.splitlines():
        if not line.startswith(b'data:'): continue
        try: value=json.loads(line[5:])
        except (ValueError,UnicodeDecodeError): continue
        provider_error=value.get('error') if isinstance(value,dict) else None
        if isinstance(provider_error,dict) and isinstance(provider_error.get('message'),str) and provider_error['message']: private.append(provider_error['message'])
    checks['safe_message_without_scripted_provider_details']=isinstance(message,str) and bool(message) and all(secret not in message for secret in private)
    return {'status':'adapter-accepted-prefix-and-sanitized-terminal','observed':all(checks.values()),'checks':checks,'accepted_prefix_bytes':len(prefix),'adapter_bytes':len(actual),'scripted_bytes':len(supplied),'boundary':'UpstreamChunk.raw is adapter egress, not socket receive bytes; incomplete/rejected source frames are withheld'}


def native_message_groups(records):
    groups=[]; orphaned=False
    for record in records:
        if not isinstance(record,dict): continue
        if record.get('type')=='stream_event' and get(record,'event','type')=='message_start': groups.append([])
        if record.get('type')=='assistant' and isinstance(record.get('message'),dict):
            if not groups: orphaned=True
            else: groups[-1].extend(record['message'].get('content',[]))
    return groups,orphaned


def decide(scenario,native,production,directory,native_exit,*,native_directory=None):
    checks=[]; unavailable=[]
    def check(name,actual,expected):
        # JSON typing matters: False is not provider-reported numeric zero.
        equal=json.dumps(actual,sort_keys=True,separators=(',',':'))==json.dumps(expected,sort_keys=True,separators=(',',':'))
        checks.append({'predicate':name,'actual':actual,'expected':expected,'passed':equal})
    p=production or {}
    events=p.get('events',[])
    errors=[event['error'] for event in events if isinstance(event,dict) and 'error' in event]
    stops=[event['stop'] for event in events if isinstance(event,dict) and 'stop' in event]
    starts=[event['start'] for event in events if isinstance(event,dict) and 'start' in event]
    messages=[record['message'] for record in native if isinstance(record,dict) and record.get('type')=='assistant' and isinstance(record.get('message'),dict)]
    blocks=[block for message in messages for block in message.get('content',[]) if isinstance(block,dict)]
    partial=[record['event'] for record in native if isinstance(record,dict) and record.get('type')=='stream_event' and isinstance(record.get('event'),dict)]
    results=[record for record in native if isinstance(record,dict) and record.get('type')=='result']
    final=results[-1] if results else {}
    successful={'baseline','signature-replacement','tool-json-server-blocks','citations-and-unknown-block','stop-without-message-stop','usage-zero-null-omitted','usage-single-ttl'}
    malformed={'sse-event-payload-disagreement':'upstream','sse-unknown-name':'interrupted','sse-message-stop-not-terminal':'upstream','sse-line-splits':'interrupted','sse-no-blank-eof':'interrupted','sse-completion-json-error':'upstream','block-order-closed-or-missing':'upstream'}
    if scenario in successful:
        if scenario not in ['tool-json-server-blocks','citations-and-unknown-block']:
            check('native successful terminal result exists',bool(results) and final.get('is_error') is False,True)
            check('native process completed successfully',native_exit,0)
        check('canonical one successful terminal',len(stops),1)
        check('canonical no terminal error',errors,[])
        check('canonical no transport/send error',any(key in p for key in ['send_error','stream_error']),False)
        check('canonical assembly succeeded','assembled' in p and 'native_response' in p and not any(key in p for key in ['assembly_error','assembly_push_error','native_emit_error']),True)
        check('canonical stop reason',get(p,'native_response','stop_reason'),'end_turn')
    elif scenario in malformed:
        check('canonical one error terminal',len(errors),1)
        check('canonical no successful terminal',stops,[])
        check('canonical error category',get(errors,0,'error'),malformed[scenario])
        check('canonical erroneous stream cannot assemble','assembly_error' in p or 'assembly_push_error' in p,True)
        check('canonical invalid stream has no assembled success','assembled' in p,False)
        if malformed[scenario]=='upstream':
            check('canonical malformed status',get(errors,0,'status'),400)
            check('canonical malformed class',get(errors,0,'class','class'),'invalid_request')
        if scenario!='sse-event-payload-disagreement':
            check('native CLI exposes failure rather than fabricated success',native_exit==1 or final.get('is_error') is True,True)
        else:
            check('native payload disagreement never invents message_start',any(event.get('type')=='message_start' for event in partial),False)
            unavailable.append('Raw SDK yield before Bkn is not exposed if CLI rejects the pre-start delta; absence is not an SDK admission pass')
    elif scenario in ['sse-error-vs-http-error','partial-output-retry-commit']:
        check('canonical overloaded SSE terminal',len(errors),1)
        check('canonical SSE error has no Stop',stops,[])
        for key,value in [('error','upstream'),('status',502)]: check('SSE error '+key,get(errors,0,key),value)
        check('SSE overloaded class',get(errors,0,'class','class'),'overloaded')
        for key,value in [('phase','sse_stream'),('reported_status',None),('error_type','overloaded_error')]: check('SSE diagnostic '+key,get(errors,0,'diagnostic',key),value)
        check('SSE cannot impersonate HTTP status',get(errors,0,'diagnostic','status_source'),'in_band')
        check('native exposes overload outcome',native_exit==1 or final.get('is_error') is True if scenario=='sse-error-vs-http-error' else any(block.get('type')=='text' and block.get('text')=='fixture é' for block in blocks),True)
        if scenario=='partial-output-retry-commit': unavailable.append('Adapter sees partial output/error; executor Start/Usage/output commitment and no-replay need the executor-owned fixture, not this capture')
    elif scenario in ['http-401','http-529']:
        status=401 if scenario=='http-401' else 529
        meta=p.get('send_error_metadata',{})
        check('HTTP provider error returned',bool(p.get('send_error')),True)
        check('HTTP error status retained',meta.get('status',ABSENT),status)
        check('HTTP diagnostic phase',get(meta,'diagnostic','phase'),'http_response')
        check('HTTP diagnostic reported status',get(meta,'diagnostic','reported_status'),status)
        check('HTTP diagnostic status source',get(meta,'diagnostic','status_source'),'http')
        check('HTTP class',get(meta,'class','class'),'overloaded' if status==529 else 'auth_revoked')
        check('native HTTP error exposed',native_exit==1 or final.get('is_error') is True,True)
        unavailable.append('Inference auth recovery/refresh is executor-owned; direct adapter classification is not recovery proof')
    elif scenario in ['headers-timeout','connection-close']:
        check('production transport failure exposed',bool(p.get('send_error') or p.get('stream_error')),True)
        check('failed transport does not assemble success','assembled' in p,False)
        unavailable.append('Native versus production watchdog scheduling/abort ownership is not made equivalent by this transport probe')
    elif scenario!='trust-rejected':
        unavailable.append('No independently justified consumer predicate for this layer; cannot acquire agreement')
    if scenario in ['sse-unknown-name','sse-no-blank-eof','sse-completion-json-error']:
        check('canonical no invented Start',starts,[])
        check('canonical no invented usage',any('usage' in event for event in events if isinstance(event,dict)),False)
        check('native no admitted fabricated message_start',any(event.get('type')=='message_start' for event in partial),False)
    if scenario=='sse-line-splits':
        check('canonical CRLF/multiline UTF8 Start preserved',get(starts,0,'response_id'),'m-é')
        check('native CRLF/multiline UTF8 Start observed',any(get(event,'message','id')=='m-é' for event in partial if event.get('type')=='message_start'),True)
    if scenario=='sse-message-stop-not-terminal':
        types=[event.get('type') for event in partial]
        check('native later message_start survives message_stop',any(get(event,'message','id')=='next' for event in partial if event.get('type')=='message_start'),True)
        check('native ping suppressed','ping' in types,False)
    content=get(p,'native_response','content')
    groups,orphaned=native_message_groups(native)
    if scenario in ['tool-json-server-blocks','citations-and-unknown-block']:
        turns=2 if scenario=='tool-json-server-blocks' else 1
        kind='server_tool_use' if turns==2 else 'future_block'
        check('native block observations have message_start boundaries',orphaned,False)
        check('native physical message count',len(groups),turns)
        check('native CLI separately reports presentation rejection',[len(results),final.get('is_error'),final.get('subtype'),native_exit],[1,True,'error_during_execution',1])
        check('native terminal identifies preserved non-visible block',any(isinstance(error,str) and 'last_content_type='+kind in error and 'stop_reason=end_turn' in error for error in final.get('errors',[])),True)
        check('native actual CLI turns',final.get('num_turns'),turns)
        check('native aggregate retains every physical message usage',[get(final,'usage','input_tokens'),get(final,'usage','output_tokens')],[7*turns,turns])
        unavailable.append('Native CLI presentation validation/continuation is distinct from SDK block preservation and single adapter assembly; physical sends and aggregate usage are not normalized')
        if turns==2:
            continuation=(Path(native_directory) if native_directory is not None else Path(directory)/'native')/'request-1.body'
            try: followup=json.loads(continuation.read_bytes())
            except (OSError,ValueError,UnicodeDecodeError): followup={}
            check('native second request carries explicit visible-output continuation',any(message.get('role')=='user' and isinstance(message.get('content'),list) and any(isinstance(part,dict) and part.get('type')=='text' and part.get('text')=='[Your previous response had no visible output. Please continue and produce a user-visible response.]' for part in message['content']) for message in followup.get('messages',[]) if isinstance(message,dict)),True)
    if scenario=='signature-replacement':
        thinking=[block for block in blocks if block.get('type')=='thinking']
        canonical=[block for block in content if block.get('type')=='thinking'] if isinstance(content,list) else []
        check('native replaces signature, never concatenates',get(thinking,0,'signature'),'b')
        check('native resets initial thinking',get(thinking,0,'thinking'),'')
        check('canonical replaces signature',get(canonical,0,'signature'),'b')
        check('canonical preserves provider initial thinking',get(canonical,0,'thinking'),'ignored-start')
    if scenario=='tool-json-server-blocks':
        for label,values in [(f'native message {index}',values) for index,values in enumerate(groups)]+[('canonical',content if isinstance(content,list) else [])]:
            tools=[block for block in values if block.get('type')=='server_tool_use']
            check(label+' server tool type survives',len(tools),1)
            check(label+' parsed replacement input',get(tools,0,'input'),{'q':'x'})
            check(label+' server tool id/name',[get(tools,0,'id'),get(tools,0,'name')],['srv','search'])
        check('server tools never invent client tool calls',any(any(key in event for key in ['tool_call_start','tool_call_args_delta','tool_call_end']) for event in events if isinstance(event,dict)),False)
    if scenario=='citations-and-unknown-block':
        citation={'type':'char_location','cited_text':'fixture','document_index':0,'start_char_index':0,'end_char_index':1}
        for label,values in [('native',groups[0] if groups else []),('canonical',content if isinstance(content,list) else [])]:
            texts=[block for block in values if block.get('type')=='text']
            unknown=[block for block in values if block.get('type')=='future_block']
            check(label+' citation and text retained',[get(texts,0,'text'),get(texts,0,'citations')],['fixture é',[citation]])
            check(label+' opaque null survives',get(unknown,0,'opaque'),None)
    if scenario in ['baseline','stop-without-message-stop']:
        check('canonical final text',get(content,0,'text'),'fixture é')
        check('native final result text',final.get('result',ABSENT),'fixture é')
    expected_usage=None
    if scenario in ['baseline','stop-without-message-stop','signature-replacement','tool-json-server-blocks','citations-and-unknown-block']:
        expected_usage={'input':7,'output':1,'cache_read':None,'cache_write':None,'cache_write_5m':None,'cache_write_1h':None}
    elif scenario=='usage-zero-null-omitted':
        expected_usage={'input':0,'output':0,'cache_read':0,'cache_write':3,'cache_write_5m':None,'cache_write_1h':None}
    elif scenario=='usage-single-ttl':
        expected_usage={'input':None,'output':0,'cache_read':None,'cache_write':7,'cache_write_5m':3,'cache_write_1h':7}
    if expected_usage is not None:
        for key,value in expected_usage.items(): check('canonical authoritative Count '+key,get(p,'assembled','usage',key),{'quality':'unknown'} if value is None else {'quality':'reported','value':value})
    if scenario in ['usage-zero-null-omitted','usage-single-ttl']:
        deltas=[event for event in partial if event.get('type')=='message_delta']
        expected={'input_tokens':0,'cache_creation_input_tokens':None,'cache_read_input_tokens':0,'output_tokens':0} if scenario=='usage-zero-null-omitted' else {'cache_creation_input_tokens':7,'cache_creation':{'ephemeral_1h_input_tokens':7},'output_tokens':0}
        check('native exact zero/null/omitted provider delta',deltas[-1].get('usage',ABSENT) if deltas else ABSENT,expected)
        unavailable.append('Native final aggregate mixes XEe/ETo scopes; raw native delta and canonical snapshots decided separately, not relabeled equal CLI accounting')
    raw=Path(directory)/'production/response.raw'
    planned=Path(directory)/'production/response-0.planned.body'
    forwarding={'status':'not-exposed-at-send-error-boundary'}
    if 'status' in p:
        headers=p.get('response_headers_unordered',[])
        check('repeated header values survive per-name encounter order',[value for name,value in headers if name.lower()=='x-parity-order'],[list(b'first'),list(b'second')])
        check('opaque non-UTF8 header byte survives without text substitution',[value for name,value in headers if name.lower()=='x-parity-bytes'],[[255]])
    if planned.exists() and 'status' in p:
        actual=raw.read_bytes() if raw.exists() else b''; supplied=planned.read_bytes()
        if scenario in successful:
            from compare import ranges
            check('actual accepted forwarding equals complete scripted response',actual==supplied,True)
            forwarding={'status':'whole-body-decided','boundary':'adapter egress UpstreamChunk.raw','diff':ranges(actual,supplied)}
        else:
            forwarding=sanitized_forwarding(scenario,actual,supplied)
            for name,passed in forwarding['checks'].items(): check('adapter sanitized forwarding '+name,passed,True)
    elif scenario not in ['http-401','http-529','trust-rejected','headers-timeout','connection-close']:
        check('scripted/received response evidence exists',False,True)
    findings=[row['predicate'] for row in checks if not row['passed']]
    return {'source':'original retained response-fixtures expected_static plus response-owner regression contracts at current reviewed build fingerprint','checks':checks,'findings':findings,'unavailable':unavailable,'raw_forwarding':forwarding,'ordered_response_headers':'scripted raw upstream header bytes retained; HeaderMap is explicitly unordered, no downstream header-order agreement claimed','status':'mismatch' if findings else ('partially-decided-unavailable-dimensions' if unavailable else 'selected-consumer-predicates-decided'),'whole_response_parity':False}


def response_cases(row,script_factory):
    """Real peer inputs; no decoder, retry or native continuation is replayed."""
    import copy
    from email.utils import formatdate
    import time
    name=row['id']
    success=script_factory({'id':'baseline'})
    def failure(status,headers=()):
        return {'status':status,'headers':list(headers),'body':b'{"type":"error","error":{"type":"overloaded_error","message":"synthetic response failure"}}','split':None,'delay':0,'close':False}
    def case(label,script,**controls):
        return dict(id=label,script=script,**controls)
    if name=='sdk-retry-header-precedence':
        return [case(str(index),dict(success,sequence=[failure(item.get('status',529),[(key,str(value)) for key,value in item.items() if key!='status']),copy.deepcopy(success)]),sdk_owner=True) for index,item in enumerate(row['cases'])]
    if name=='app-retry-delay-differs':
        values=[formatdate(time.time()+30,usegmt=True),'2.5','-1']
        return [case(str(index),dict(success,sequence=[failure(529,[('retry-after',value)]),copy.deepcopy(success)]),retry=True,retry_after=value) for index,value in enumerate(values)]
    if name=='oauth401-vs-api-key401':
        return [case('credential-recovery',dict(success,sequence=[failure(401,[('x-should-retry','false')]),copy.deepcopy(success)]))]
    if name=='abort-vs-timeout':
        delayed=dict(success,delay=4)
        idle=copy.deepcopy(success)
        idle['transport']={'body_split':idle['body'].find(b'\n\n')+2,'inter_chunk_delay':2.5}
        watchdog=copy.deepcopy(success)
        # Native yy clamps to gi=10000ms; a 1s override would not exercise it.
        watchdog['transport']={'body_split':watchdog['body'].find(b'\n\n')+2,'inter_chunk_delay':11}
        return [case('caller-abort-before-headers',delayed,abort_after_ms=500,timeout_ms=2000),
                case('headers-timeout',dict(success,sequence=[delayed,copy.deepcopy(success)]),timeout_ms=1000,native_timeout_ms=1000),
                case('caller-abort-after-start',idle,abort_after_ms=1000,timeout_ms=2000),
                case('byte-watchdog',dict(success,sequence=[watchdog,copy.deepcopy(success)]),timeout_ms=1000,native_byte_idle_ms=10000)]
    if name in ['essential-only-egress','analytics401-anonymous-retry']:
        return [case('actual-producer',dict(success,first_party=True,analytics401=name=='analytics401-anonymous-retry'),first_party=True,analytics=name=='analytics401-anonymous-retry')]
    script=script_factory(row)
    if script is None: raise ValueError('original response scenario lacks an actual owner trigger: '+name)
    variants=[case('original',script)]
    if name=='partial-output-retry-commit':
        # Separate Start, Usage and text barriers. Continuations are generated
        # by the real producer, never put into production_inputs ordinals.
        from peer import baseline,sse
        frames=baseline()
        error=sse({'type':'error','error':{'type':'overloaded_error','message':'synthetic after semantic commitment'}})
        for label,prefix in [('start',frames[:1]),('usage',frames[:1]+[{'type':'message_delta','delta':{},'usage':{'output_tokens':1}}]),('output',frames[:3])]:
            first=dict(success,body=b''.join(sse(event) for event in prefix)+error)
            variants.append(case(label,dict(success,sequence=[first,copy.deepcopy(success)]),retry=True))
    return variants


def make_response_certificates(work):
    """One private CA, mandatory verification and exact offline host SANs."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes,serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.x509.oid import NameOID,ExtendedKeyUsageOID
    from datetime import datetime,timedelta,timezone
    key=rsa.generate_private_key(public_exponent=65537,key_size=2048)
    ca_key=rsa.generate_private_key(public_exponent=65537,key_size=2048)
    now=datetime.now(timezone.utc)
    issuer=x509.Name([x509.NameAttribute(NameOID.COMMON_NAME,'Private response owner fixture CA')])
    ca=(x509.CertificateBuilder().subject_name(issuer).issuer_name(issuer).public_key(ca_key.public_key()).serial_number(x509.random_serial_number()).not_valid_before(now-timedelta(minutes=5)).not_valid_after(now+timedelta(days=1)).add_extension(x509.BasicConstraints(ca=True,path_length=0),True).sign(ca_key,hashes.SHA256()))
    cert=(x509.CertificateBuilder().subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME,'localhost')])).issuer_name(issuer).public_key(key.public_key()).serial_number(x509.random_serial_number()).not_valid_before(now-timedelta(minutes=5)).not_valid_after(now+timedelta(days=1)).add_extension(x509.SubjectAlternativeName([x509.DNSName('localhost'),x509.DNSName('api.anthropic.com')]),False).add_extension(x509.BasicConstraints(ca=False,path_length=None),True).add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]),False).sign(ca_key,hashes.SHA256()))
    for name,data in [('ca.pem',ca.public_bytes(serialization.Encoding.PEM)),('cert.pem',cert.public_bytes(serialization.Encoding.PEM)),('key.pem',key.private_bytes(serialization.Encoding.PEM,serialization.PrivateFormat.PKCS8,serialization.NoEncryption()))]:
        (work/name).write_bytes(data); (work/name).chmod(0o600)


def run_composed(directory,profile,common,scenario,work,Peer,traced,native_executable,identity,script_factory):
    """Actual CLI and independently authored selected producer, plus a separate
    captured-body adapter experiment. The three owners never share retry state.
    """
    from pathlib import Path
    import gzip
    from caller import native_profile,production_input as bind_production_input
    from peer import egress,save
    from runtime import environment
    if identity is None or not Path('/response-production').is_file():
        raise ValueError('all response scenarios require the composed source-reviewed driver and immutable selected runtime')
    observations=[]
    for variant in response_cases(scenario,script_factory):
        root=directory/variant['id']; root.mkdir()
        for lane in ['native','production']: (root/lane).mkdir()
        script=variant['script']
        for response in [script,*script.get('sequence',[])]:
            if not any(key.lower()=='x-parity-order' for key,_ in response['headers']): response['headers'] += [('X-Parity-Order','first'),('X-Parity-Order','second'),('X-Parity-Bytes','\xff')]
        peer=Peer(root,script,443 if variant.get('first_party') else 0)
        origin='https://api.anthropic.com' if variant.get('first_party') else 'https://localhost:'+str(peer.port)
        observation={'scenario':scenario['id'],'case':variant['id'],'controls':{key:value for key,value in variant.items() if key!='script'},'directory':str(root.relative_to(directory)),
            'endpoint':{'origin':origin,'port':peer.port,'boundary':'actual TLS endpoint, no forwarding relay'},'sdk_owner':variant.get('sdk_owner',False)}
        for name in ['ca.pem','ca.der','cert.pem']: (root/name).write_bytes((work/name).read_bytes())
        try:
            home=work/(directory.name+'--'+variant['id']+'--native'); home.mkdir()
            identity_env,identity_args=native_profile(home,common['synthetic_identity'])
            env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':str(home),'CLAUDE_CONFIG_DIR':str(home/'.claude'),'LANG':'C.UTF-8','TERM':'dumb','TMPDIR':'/tmp','DISABLE_AUTOUPDATER':'1','CLAUDE_CODE_MAX_OUTPUT_TOKENS':'512',**identity_env}
            if not variant.get('first_party'): env['ANTHROPIC_BASE_URL']=origin
            if not variant.get('analytics'): env['CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC']='1'
            env['ANTHROPIC_API_KEY' if profile['auth']=='api-key' else 'CLAUDE_CODE_OAUTH_TOKEN']=profile['credential']
            if scenario['id']!='trust-rejected': env['NODE_EXTRA_CA_CERTS']=str(work/'ca.pem')
            if variant.get('native_timeout_ms'): env['API_TIMEOUT_MS']=str(variant['native_timeout_ms'])
            if variant.get('native_byte_idle_ms'): env['CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS']=str(variant['native_byte_idle_ms'])
            command=[native_executable(),'-p','--output-format','stream-json','--verbose','--include-partial-messages','--model','claude-sonnet-4-6','--tools','','--strict-mcp-config','--settings','{"disableAllHooks":true}','--no-session-persistence','--max-turns','1',*identity_args]
            prompt=common['prompt'].encode()
            if variant.get('abort_after_ms'):
                command += ['--input-format','stream-json']
                prompt=(json.dumps({'type':'user','message':{'role':'user','content':common['prompt']}})+'\n').encode()
            observation['native']=traced(command,env,root/'native',prompt,timeout=90,interrupt_after_ms=variant.get('abort_after_ms'),interrupt_ready=lambda:peer.request_counts['native']>0)
            observation['native']['egress']=egress(root/'native/network.trace.gz',peer.port,command[0])
            peer.lane='production'
            home=work/(directory.name+'--'+variant['id']+'--production'); home.mkdir()
            config={'origin':origin,'profile':profile['id'],'auth':profile['auth'],'credential':profile['credential'],'scenario':scenario['id'],'case':variant['id'],
                'synthetic_identity':common['synthetic_identity'],'prompt':common['prompt'],'report':str(root/'production/consumer.json'),
                'ca_der':str(work/'ca.der') if scenario['id']!='trust-rejected' else None,'retry':variant.get('retry',False),
                'timeout_ms':variant.get('timeout_ms',20_000),'abort_after_ms':variant.get('abort_after_ms'),'sdk_owner':variant.get('sdk_owner',False)}
            save(root/'production/config.json',config)
            env={'PATH':'/usr/bin:/bin','HOME':str(home),'TMPDIR':'/tmp','LANG':'C.UTF-8','PARITY_CONFIG':str(root/'production/config.json'),**environment(identity)}
            if scenario['id']!='trust-rejected': env['NODE_EXTRA_CA_CERTS']=str(work/'ca.pem')
            observation['production']=traced(['/response-production','--ignored','--exact','gateway::executor::response_campaign::composed_response_boundary','--nocapture'],env,root/'production',timeout=180)
            from audit import audit,ports
            consumer=json.loads((root/'production/consumer.json').read_text())
            if consumer['allowed_origins'][-1]!=origin: raise ValueError('composed report origin differs from actual peer')
            observation['production']['egress']=audit(root/'production/network.trace.gz',ports(consumer['allowed_origins'][:-1])|{peer.port},'/response-production',consumer['producer'].get('allowed_unix_paths',[]))
        finally:
            peer.close()
            observation.update(connections=peer.connections,wire_connections=peer.capture.connections,wire_errors=peer.capture.errors,unscripted_requests=peer.errors,
                complete_requests={lane:len(list((root/lane).glob('request-*.http'))) for lane in ['native','production']},
                physical_sends={lane:{'started':peer.request_counts[lane],'completed':sum(attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane),'partial':sum(not attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane),'attempts':[attempt for attempt in peer.attempts if attempt['lane']==lane]} for lane in ['native','production']})
            save(root/'observations.json',observation)
        # Preserve the old adapter boundary, explicitly NOT the composed lane.
        # A fresh endpoint gives it its own connection and physical ordinals.
        adapter_root=root/'adapter'; adapter_root.mkdir()
        for lane in ['native','production']: (adapter_root/lane).mkdir()
        adapter_peer=Peer(adapter_root,dict(variant['script'],first_party=False,analytics401=False)); adapter_peer.lane='production'
        try:
            native_attempts=observation['physical_sends']['native']['attempts']
            first_inference=next((attempt for attempt in sorted(native_attempts,key=lambda attempt:attempt['ordinal']) if attempt.get('endpoint_family')=='inference'),None)
            if first_inference is None and native_attempts: raise ValueError('native HTTP observed without captured inference; no synthetic adapter replay')
            if first_inference is not None and not first_inference['request_complete']: raise ValueError('first native inference is partial; never substitute a continuation')
            if first_inference is not None and any(not attempt['request_complete'] and attempt['ordinal']<first_inference['ordinal'] for attempt in native_attempts): raise ValueError('partial native HTTP precedes captured inference; never substitute a later request')
            ordinal=first_inference['ordinal'] if first_inference is not None else 0
            native_body=root/'native'/f'request-{ordinal}.body'
            native_meta=root/'native'/f'request-{ordinal}.json'
            encoded=native_body.read_bytes() if native_body.exists() else json.dumps({'model':'claude-sonnet-4-6','max_tokens':512,'stream':True,'messages':[{'role':'user','content':common['prompt']}]}).encode()
            metadata=json.loads(native_meta.read_text()) if native_meta.exists() else {}
            encoding=next((value.strip().lower() for key,value in metadata.get('headers',[]) if key.lower()=='content-encoding'),None)
            if encoding=='gzip':
                import io
                with gzip.GzipFile(fileobj=io.BytesIO(encoded)) as stream: encoded=stream.read(8*1024*1024+1)
            elif encoding is not None: raise ValueError('unsupported native adapter input encoding')
            if len(encoded)>8*1024*1024: raise ValueError('adapter native input exceeds bound')
            body=adapter_root/'production/input.json'; body.write_bytes(encoded)
            provenance=bind_production_input(body,root/'native',ordinal,producer=profile['producer'],auth=profile['auth'],transform='gzip-decoded' if encoding=='gzip' else 'identity')
            config={'origin':'https://localhost:'+str(adapter_peer.port)+'/','auth':profile['auth'],'producer':profile['producer'],'synthetic_identity':common['synthetic_identity'],'input':str(body),'production_inputs':[provenance],
                'ca_der':str(work/'ca.der') if scenario['id']!='trust-rejected' else None,'report':str(adapter_root/'production/consumer.json'),'raw_response':str(adapter_root/'production/response.raw')}
            save(adapter_root/'production/config.json',config)
            home=work/(directory.name+'--'+variant['id']+'--adapter'); home.mkdir()
            observation['adapter']=traced(['/production','--ignored','--exact','production_boundary','--nocapture'],{'PATH':'/usr/bin:/bin','HOME':str(home),'TMPDIR':'/tmp','LANG':'C.UTF-8','PARITY_CONFIG':str(adapter_root/'production/config.json')},adapter_root/'production')
            observation['adapter']['egress']=egress(adapter_root/'production/network.trace.gz',adapter_peer.port,'/production')
            observation['adapter']['production_input_provenance']=provenance
        finally:
            adapter_peer.close()
            observation['adapter_capture']={'connections':adapter_peer.capture.connections,'errors':adapter_peer.capture.errors,'http_connections':adapter_peer.connections,'unscripted_requests':adapter_peer.errors}
        save(root/'observations.json',observation)
        observations.append(observation)
    return {'boundary':'genuine native CLI versus actual composed production owners; separately typed captured-body adapter; no native continuation replay','cases':observations}
