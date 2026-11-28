"""Real unchanged CLI/adapter transport matrix over independently owned local routes."""
from pathlib import Path
import json
import os
import queue
import signal
import subprocess
import threading
import time
from audit import audit
from compare import ranges, semantic_diff, tls_evidence
from wire import capture_complete
from caller import production_input

LIMIT=8*1024*1024


def dialogue(command,env,directory,prompt,turns,pause_ms=0,inter_turn_pause_ms=0):
    """Same-process stream-JSON turns, sequenced by actual native result records."""
    from peer import trace_process, kill_trace_group, TRACE_LIMIT
    process,trace_reader,failures,argv=trace_process(command,env,directory)
    messages=queue.Queue(); result={'argv':argv,'target_command':command,'capture_stream_limit_bytes':LIMIT,'trace_input_limit_bytes':TRACE_LIMIT,'trace_file':'network.trace.gz','environment':env,'input_turns_sent':0,'results_received':0,'pause':None}
    def reader(pipe,path,parse=False):
        try:
            if parse and pause_ms:
                start=time.monotonic(); time.sleep(pause_ms/1000)
                result['pause']={'boundary':'native stdout reader paused before first stdout read; NOT SDK response-body/network pull','requested_ms':pause_ms,'observed_ms':(time.monotonic()-start)*1000}
            count=0
            with path.open('wb') as output:
                while data:=pipe.readline(LIMIT+1):
                    count+=len(data)
                    if count>LIMIT: raise ValueError('bounded native output exceeded')
                    output.write(data)
                    if parse:
                        try:
                            value=json.loads(data)
                            if value.get('type')=='result': messages.put(value)
                        except (ValueError,UnicodeDecodeError): pass
        except Exception as error:
            failures.append(type(error).__name__); kill_trace_group(process)
        finally: pipe.close()
    readers=[threading.Thread(target=reader,args=(process.stdout,directory/'stdout',True),daemon=True),threading.Thread(target=reader,args=(process.stderr,directory/'stderr'),daemon=True)]
    for thread in readers: thread.start()
    readers.append(trace_reader)
    try:
        for turn in range(turns):
            if process.poll() is not None: break
            data={'type':'user','message':{'role':'user','content':prompt[turn] if isinstance(prompt,list) else prompt}}
            process.stdin.write((json.dumps(data)+'\n').encode()); process.stdin.flush(); result['input_turns_sent']+=1
            deadline=time.monotonic()+45
            while time.monotonic()<deadline:
                try:
                    value=messages.get(timeout=.1); result['results_received']+=1
                    if value.get('is_error'): result['native_result_error']=True
                    break
                except queue.Empty:
                    if process.poll() is not None: break
            else: raise TimeoutError('native result deadline')
            if result.get('native_result_error'): break
            if turn+1<turns and inter_turn_pause_ms:
                if not 0<=inter_turn_pause_ms<=5000: raise ValueError('native inter-turn pause outside fixture bound')
                started=time.monotonic(); time.sleep(inter_turn_pause_ms/1000)
                result.setdefault('inter_turn_pauses',[]).append({'requested_ms':inter_turn_pause_ms,'observed_ms':(time.monotonic()-started)*1000})
        process.stdin.close()
        result['exit_code']=process.wait(timeout=10)
    except (TimeoutError,subprocess.TimeoutExpired,BrokenPipeError) as error:
        result['process_failure']=type(error).__name__
        try: os.killpg(process.pid,signal.SIGKILL)
        except ProcessLookupError: pass
        result['exit_code']=process.wait(timeout=10)
    finally:
        if process.poll() is None:
            try: os.killpg(process.pid,signal.SIGKILL)
            except ProcessLookupError: pass
            process.wait(timeout=10)
        if not process.stdin.closed: process.stdin.close()
        for thread in readers: thread.join(5)
        if any(thread.is_alive() for thread in readers): failures.append('output-reader-drain-deadline')
        result['capture_failures']=failures
        result['all_clients_reaped']=process.poll() is not None and not any(thread.is_alive() for thread in readers)
    return result


def records(path):
    values=[]
    for line in path.read_bytes().splitlines():
        try: values.append(json.loads(line))
        except (ValueError,UnicodeDecodeError): pass
    return values


def configured_client_leaf(case,route):
    """Use generated fixture identity, never the observed handshake as expectation."""
    planned=case['expectations']; configured=route['expectations']
    if any(key not in configured or configured[key]!=value for key,value in planned.items()):
        raise ValueError('prepared transport route changed immutable case predicates')
    digest=configured.get('authenticated_client_sha256')
    if planned['client_authenticated']:
        if not isinstance(digest,str) or len(digest)!=64 or any(character not in '0123456789abcdef' for character in digest):
            raise ValueError('generated authenticated client leaf identity missing or malformed')
    elif digest is not None:
        raise ValueError('unauthenticated case unexpectedly configured an authenticated leaf')
    return digest


def native_certificate_rejection(values,case_id):
    # Recovered retry-shared hostname rendering and explicit tls_untrusted_ca tag.
    # A peer EOF/reset by itself is never a certificate predicate.
    if not any(value.get('type')=='result' and value.get('is_error') is True for value in values): return False
    if any(value.get('type')=='result' and value.get('is_error') is False for value in values): return False
    for value in values:
        if value.get('type')!='assistant' or value.get('is_api_error_message') is not True: continue
        if case_id in ['custom-ca-untrusted','proxy-https-untrusted'] and value.get('api_error')=='tls_untrusted_ca': return True
        if case_id in ['custom-ca-wrong-host','proxy-https-wrong-host'] and value.get('error')=='server_error':
            content=value.get('message',{}).get('content',[])
            if any(isinstance(block,dict) and block.get('type')=='text' and block.get('text')=='API Error: Unable to connect to API: SSL certificate hostname mismatch' for block in content): return True
    return False


def proxy_certificate_rejections(case_id,ingress,origin_handshakes,consumer,native):
    """Each real client must fail outer TLS before CONNECT or origin traffic."""
    causes={'proxy-https-untrusted':{'TLSV1_ALERT_UNKNOWN_CA','SSLV3_ALERT_CERTIFICATE_UNKNOWN'},'proxy-https-wrong-host':{'SSLV3_ALERT_BAD_CERTIFICATE','SSLV3_ALERT_CERTIFICATE_UNKNOWN'}}
    if case_id not in causes: raise ValueError('undeclared proxy certificate rejection case')
    alerts=causes[case_id]
    rows=(ingress or {}).get('connections',[])
    lanes={lane:[row for row in rows if row.get('lane')==lane] for lane in ['native','production']}
    client_cause=native_certificate_rejection(native,case_id)
    checks={'origin_not_attempted':not origin_handshakes,
            'complete_lane_attribution':all(row.get('lane') in lanes for row in rows),
            'production_send_not_constructor_failure':'adapter_construction_error' not in consumer and 'send_error' in consumer,
            'ingress_observation_errors_absent':ingress is not None and not ingress.get('errors')}
    for lane,entries in lanes.items():
        checks[lane+'_proxy_certificate_rejected']=bool(entries) and all(
            entry.get('state')=='failed'
            and entry.get('carrier')=='https-connect'
            and ((entry.get('failure_class') in ['SSLError','SSLCertVerificationError'] and entry.get('ssl_reason') in alerts)
                 or (lane=='native' and client_cause and entry.get('failure_class') in ['SSLEOFError','ConnectionResetError']))
            and 'connect_method' not in entry and 'connect_status' not in entry
            and entry.get('client_to_origin_bytes')==0 and entry.get('origin_to_client_bytes')==0
            for entry in entries)
    return {'observed':all(checks.values()),'checks':checks,'lanes':lanes,'native_client_certificate_cause':client_cause,'capture_boundary':'certificate rejection evidence only; outer TLS encrypted wire is not recorded'}


def origin_certificate_rejections(case_id,handshakes,consumer,native):
    """Certificate negatives require their own actual TLS cause in both lanes."""
    causes={
        'mtls-missing':({'SSLError'},{'PEER_DID_NOT_RETURN_A_CERTIFICATE'}),
        'mtls-untrusted-client':({'SSLCertVerificationError'},{'CERTIFICATE_VERIFY_FAILED'}),
        'mtls-incomplete-chain':({'SSLCertVerificationError'},{'CERTIFICATE_VERIFY_FAILED'}),
        'custom-ca-untrusted':({'SSLError'},{'TLSV1_ALERT_UNKNOWN_CA','SSLV3_ALERT_CERTIFICATE_UNKNOWN'}),
        'custom-ca-wrong-host':({'SSLError'},{'SSLV3_ALERT_BAD_CERTIFICATE','SSLV3_ALERT_CERTIFICATE_UNKNOWN'}),
    }
    if case_id not in causes: raise ValueError('undeclared origin certificate rejection case')
    classes,reasons=causes[case_id]
    lanes={lane:[entry for entry in handshakes if entry.get('lane')==lane] for lane in ['native','production']}
    client_cause=native_certificate_rejection(native,case_id)
    checks={'complete_lane_attribution':all(entry.get('lane') in lanes for entry in handshakes),
            'production_send_not_constructor_failure':'adapter_construction_error' not in consumer and 'send_error' in consumer}
    for lane,entries in lanes.items():
        checks[lane+'_expected_certificate_cause']=bool(entries) and all(
            entry.get('state')=='handshake-failed'
            and ((entry.get('failure_class') in classes and entry.get('ssl_reason') in reasons)
                 or (lane=='native' and client_cause and entry.get('failure_class') in ['SSLEOFError','ConnectionResetError']))
            for entry in entries)
    return {'observed':all(checks.values()),'checks':checks,'lanes':lanes,'native_client_certificate_cause':client_cause,'capture_boundary':'certificate rejection evidence only; endpoint observation completeness remains independent',
            'required_failure_classes':sorted(classes),'required_ssl_reasons':sorted(reasons)}


def committed_stream_failure(consumer):
    """A recorded error cannot excuse successful terminal or buffered emission."""
    events=consumer.get('events',[])
    metadata=consumer.get('stream_error_metadata')
    typed_transport=isinstance(metadata,dict) and bool(consumer.get('stream_error')) and (
        metadata.get('category')=='non-http-provider-error' and isinstance(metadata.get('debug'),str) and bool(metadata['debug'])
        or all(key in metadata for key in ['class','status','diagnostic']))
    typed_event=any(isinstance(event.get('error'),dict) and event['error'].get('error') in ['upstream','interrupted'] for event in events)
    checks={'typed_stream_failure':typed_transport or typed_event,
            'assembly_failed':any(key in consumer and consumer[key] is not None for key in ['assembly_error','assembly_push_error']),
            'no_successful_terminal':not any('stop' in event for event in events),
            'no_successful_assembly':'assembled' not in consumer,
            'no_buffered_native_emission':'native_response' not in consumer,
            'not_initial_send_failure':'send_error' not in consumer and 'adapter_construction_error' not in consumer}
    return {'observed':all(checks.values()),'checks':checks}


def native_text_delta_observed(values,text):
    # System/UI records also have an `event`, but it is a string, not SSE.
    for value in values:
        if value.get('type')!='stream_event': continue
        event=value.get('event')
        if not isinstance(event,dict) or event.get('type')!='content_block_delta': continue
        delta=event.get('delta')
        if isinstance(delta,dict) and delta.get('type')=='text_delta' and delta.get('text')==text: return True
    return False


def decide(case,row,directory):
    expected=case['expectations']; findings=[]; checks={}; dimensions={}
    turns=case['logical_turns']; http=expected['inference_requests']
    native=row['native']; production=row['production']
    checks['native_process_ended']=native['exit_code'] in ([0] if expected['terminal_success'] else [0,1]) and native['all_clients_reaped'] and not native['capture_failures']
    checks['production_process_ended']=production['exit_code']==0
    checks['both_egress_audits']=all(row[lane]['egress']['passed'] for lane in ['native','production'])
    checks['exact_physical_starts']=all(row['physical_sends'][lane]['started']==http and row['physical_sends'][lane]['completed']==http and row['physical_sends'][lane]['partial']==0 for lane in ['native','production'])
    route=row['route']; handshakes=route['origin_handshakes']
    client_leaf=configured_client_leaf(case,route)
    dimensions['configured_client_leaf_sha256']=client_leaf
    complete={lane:[entry for entry in handshakes if entry['lane']==lane and entry['state']=='handshake-complete'] for lane in ['native','production']}
    ingress=route.get('ingress')
    checks['no_capture_or_unscripted_loss']=not row['wire_errors'] and not row['peer_errors'] and capture_complete(row['wire_connections']) and not (ingress and ingress.get('errors'))
    values=records(directory/'native/stdout'); finals=[value for value in values if value.get('type')=='result']
    consumer_path=directory/'production/consumer.json'
    checks['ingress_lifecycle']=not ingress or all(value.get('state')=='drained' or (not http and case['id'].startswith('proxy-https-') and value.get('state')=='failed' and value.get('failure_class') in ['SSLError','SSLCertVerificationError']) for value in ingress.get('connections',[]))
    consumer=json.loads(consumer_path.read_text()) if consumer_path.exists() else {}
    consumers=consumer.get('turns',[consumer])
    dimensions['native_results']=finals; dimensions['production_consumer']=consumer
    if http:
        checks['actual_tls_negotiation']=all(len(complete[lane])>=1 and all(item['tls_version']==expected['tls_version'] and item['selected_alpn']==expected['selected_alpn'] for item in complete[lane]) for lane in complete)
        relation=expected['connection_relation']
        checks['connection_relation']=all(len(complete[lane])==(1 if relation=='same' else turns if relation=='distinct' else 1) for lane in complete)
        checks['actual_client_leaf']=all(all(item['client_leaf_sha256']==client_leaf for item in complete[lane]) for lane in complete)
        checks['actual_logical_calls']=consumer.get('logical_sends')==turns and native['input_turns_sent']==turns
        checks['consumer_turn_cardinality']=len(finals)==turns and len(consumers)==turns
        if expected['terminal_success']:
            text='x'*(2*1024*1024) if case['id']=='stream-backpressure' else 'fixture é'
            checks['native_terminal_success']=len(finals)==turns and all(not value.get('is_error') and value.get('result')==text for value in finals)
            checks['production_terminal_success']=len(consumers)==turns and all(not any(key in value for key in ['send_error','stream_error','assembly_error','assembly_push_error','native_emit_error']) and not any('error' in event for event in value.get('events',[])) and ''.join(block.get('text','') for block in value.get('native_response',{}).get('content',[]) if block.get('type')=='text')==text for value in consumers)
            raw=[]
            for index in range(turns):
                path=directory/'production'/('response.raw' if turns==1 else 'response.raw.'+str(index))
                planned=directory/'production'/('response-'+str(index)+'.planned.body')
                raw.append(ranges(planned.read_bytes(),path.read_bytes()) if path.exists() and planned.exists() else {'equal':False,'status':'missing-raw-response'})
            dimensions['actual_raw_forwarding']=raw; checks['raw_forwarding']=all(item['equal'] for item in raw)
        else:
            checks['native_committed_stream_not_success']=len(finals)==turns and all(value.get('is_error') is True for value in finals)
            dimensions['committed_stream_failures']=[committed_stream_failure(value) for value in consumers]
            checks['production_committed_stream_not_success']=len(consumers)==turns and all(value['observed'] for value in dimensions['committed_stream_failures'])
            checks['native_text_observed_before_failure']=native_text_delta_observed(values,'fixture é')
            checks['production_text_observed_before_failure']=all(any(event.get('text_delta',{}).get('text')=='fixture é' for event in value.get('events',[])) for value in consumers)
        hellos={lane:[entry.get('client_hello') for entry in row['connections'] if entry.get('lane')==lane] for lane in ['native','production']}
        dimensions['client_hello_diff']=semantic_diff(hellos['native'],hellos['production'])
        checks['client_hello_observed']=all(hellos[lane] and all(isinstance(value,dict) for value in hellos[lane]) for lane in hellos)
        checks['client_hello_structure_equal']=not dimensions['client_hello_diff']
    else:
        checks['native_expected_failure']=native['exit_code']==1 or any(value.get('is_error') is True for value in finals)
        checks['production_expected_failure']='adapter_construction_error' in consumer or all('send_error' in value for value in consumers)
        if case['id']=='mtls-wrong-key':
            stderr=(directory/'native/stderr').read_text(errors='replace').lower()
            checks['local_client_key_rejection']='adapter_construction_error' in consumer and any(word in stderr for word in ['key','certificate','cert','tls']) and not any(complete.values())
        elif case['id'].startswith('proxy-https-'):
            # Origin TLS MUST NOT be reached through a rejected proxy certificate.
            checks['origin_not_reached']=not any(complete.values()) and not handshakes
            dimensions['proxy_certificate_rejection']=proxy_certificate_rejections(case['id'],ingress,handshakes,consumer,values)
            checks['ingress_lifecycle']=dimensions['proxy_certificate_rejection']['observed']
            checks['proxy_tls_failure_observed']=dimensions['proxy_certificate_rejection']['observed']
        else:
            dimensions['origin_certificate_rejection']=origin_certificate_rejections(case['id'],handshakes,consumer,values)
            checks['both_handshakes_rejected']=dimensions['origin_certificate_rejection']['observed']
    absent_lanes=['native','production'] if checks.get('local_client_key_rejection') or checks.get('proxy_tls_failure_observed') else []
    dimensions['tls_files'],errors=tls_evidence(directory,row['wire_connections'],absent_lanes=absent_lanes,handshakes=handshakes)
    checks['raw_tls_evidence_reconciled']=not errors
    findings.extend(errors)
    requests=[]
    for index in range(http):
        left=directory/'native'/f'request-{index}.http'; right=directory/'production'/f'request-{index}.http'
        if not left.exists() or not right.exists(): checks['complete_wire_present']=False; continue
        a=json.loads(left.with_suffix('.json').read_text()); b=json.loads(right.with_suffix('.json').read_text())
        requests.append({'ordinal':index,'wire':ranges(left.read_bytes(),right.read_bytes()),'body':ranges(left.with_suffix('.body').read_bytes(),right.with_suffix('.body').read_bytes()),'ordered_headers':{'native':a['headers'],'production':b['headers'],'equal':a['headers']==b['headers']},'target':{'native':a['target'],'production':b['target'],'equal':a['target']==b['target']}})
    dimensions['http_requests']=requests
    dimensions['tls_aligned_ranges']={}
    for direction in ['in','out']:
        files={lane:sorted((directory/lane).glob('*.'+direction+'.tls')) for lane in ['native','production']}
        dimensions['tls_aligned_ranges'][direction]=[ranges(files['native'][index].read_bytes(),files['production'][index].read_bytes()) if index<len(files['native']) and index<len(files['production']) else {'ordinal':index,'status':'missing-lane'} for index in range(max(len(files['native']),len(files['production'])))]
    dimensions['wire_capture_boundary']='Actual ORIGIN TLS endpoint reads and socket-accepted sends, with produced/unsent bytes and real terminal states retained separately; no peer receipt proof. HTTPS-proxy outer TLS has negotiated peer/CA/failure metadata only. Empty origin captures after proxy/local-key rejection are not byte agreement.'
    # Identity/header mismatches remain visible and fail exact HTTP equality;
    # transport predicates are also retained independently so diagnosis is decisive.
    if http: checks['exact_http_equal']=len(requests)==http and all(value['wire']['equal'] for value in requests)
    if case['id']=='stream-backpressure':
        pauses=[value.get('consumer_pause',{}) for value in consumers]
        checks['actual_production_pull_pause']=all(value.get('observed_ms',0)>=250 for value in pauses)
        checks['actual_native_stdout_pause']=bool(native['pause'] and native['pause']['observed_ms']>=250)
        timings={lane:[json.loads(path.read_text()) for path in sorted((directory/lane).glob('response-*.writes.json'))] for lane in ['native','production']}
        dimensions['write_timings']=timings
        checks['actual_peer_write_timings']=all(timings[lane] and all(value['writes'] for value in timings[lane]) for lane in timings)
        dimensions['backpressure_equality']='unavailable: actual production body-pull pause versus native stdout-reader pause; no native SDK network-pull control'
    for key,passed in checks.items():
        if not passed: findings.append(key)
    return {'status':'mismatch' if findings else 'transport-predicates-observed-profile-open','checks':checks,'findings':findings,'dimensions':dimensions,'row_passed':False}


def run(directory,profile,common,work,peer_type,traced,native_executable,baseline,load):
    fixture=load('owned_transport_cases','/transport-cases.py')
    report={'status':'failed','rows':[],'native_match':'not-established','boundary':'unchanged CLI and actual adapter; exact transport/header/body diffs, not executor/ledger/backend parity'}
    for case in fixture.cases(profile):
        root=directory/case['id']; root.mkdir()
        for lane in ['native','production']: (root/lane).mkdir()
        script=baseline(); peer=peer_type(root,script); wire=peer.capture
        route=None; row={'case':case['id'],'descriptor':case}
        report['rows'].append(row)
        try:
            route=fixture.prepare(case,work,peer,wire.port,work/'ca.pem')
            script.update(route.script)
            home=work/(profile['id']+'-'+case['id']+'-native'); home.mkdir()
            (home/'.claude.json').write_text('{"hasCompletedOnboarding":true,"numStartups":1}')
            env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':str(home),'LANG':'C.UTF-8','TERM':'dumb','TMPDIR':'/tmp',
                 'CLAUDE_CONFIG_DIR':str(home/'.claude'),'ANTHROPIC_BASE_URL':route.origin,'ANTHROPIC_API_KEY':profile['credential'],
                 'DISABLE_AUTOUPDATER':'1','CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC':'1','CLAUDE_CODE_MAX_RETRIES':'0','CLAUDE_CODE_MAX_OUTPUT_TOKENS':'512',**route.native_env}
            command=[native_executable(),'-p','--input-format','stream-json','--output-format','stream-json','--verbose','--include-partial-messages','--model','claude-sonnet-4-6','--tools','','--strict-mcp-config','--settings','{"disableAllHooks":true}','--no-session-persistence','--max-turns','2']
            row['native']=dialogue(command,env,root/'native',common['prompt'],case['logical_turns'],250 if case['id']=='stream-backpressure' else 0)
            row['native']['egress']=audit(root/'native/network.trace.gz',set(route.local_ports),command[0],route.unix_paths)
            inputs=[]; caller_inputs=[]
            for index in range(case['logical_turns']):
                captured=root/'native'/f'request-{index}.body'
                target=root/'production'/f'input-{index}.json'
                if captured.exists():
                    request=json.loads(captured.with_suffix('.json').read_text())
                    if any(key.lower()=='content-encoding' for key,value in request['headers']): raise ValueError('transport matrix requires observed identity native input; compressed wire retained, not silently parsed')
                    target.write_bytes(captured.read_bytes())
                else:
                    target.write_text(json.dumps({'model':'claude-sonnet-4-6','stream':True,'max_tokens':512,'messages':[{'role':'user','content':common['prompt']}]}))
                inputs.append(str(target))
                caller_inputs.append(production_input(target,root/'native',index))
            row['production_input_provenance']=caller_inputs
            peer.lane='production'
            home=work/(profile['id']+'-'+case['id']+'-production'); home.mkdir()
            config={'auth':'api-key','producer':'native-passthrough','input':inputs[0],'inputs':inputs,'production_inputs':caller_inputs,'report':str(root/'production/consumer.json'),'raw_response':str(root/'production/response.raw'),**route.production_config}
            (root/'production/config.json').write_text(json.dumps(config,indent=2)+'\n')
            env={'PATH':'/usr/bin:/bin','HOME':str(home),'LANG':'C.UTF-8','TMPDIR':'/tmp','PARITY_CONFIG':str(root/'production/config.json')}
            row['production']=traced(['/production','--ignored','--exact','production_boundary','--nocapture'],env,root/'production',timeout=120)
            row['production']['egress']=audit(root/'production/network.trace.gz',set(route.local_ports),'/production',route.unix_paths)
        except Exception as error:
            row.update(failure_class=type(error).__name__,failure=str(error))
        finally:
            cleanup=[]
            for name,resource in [('route',route),('peer',peer)]:
                if resource is not None:
                    try: resource.close()
                    except Exception as error: cleanup.append({'resource':name,'failure_class':type(error).__name__})
            if route:
                row['route']=route.snapshot()
                row['route']['fixture_internal_tcp_ports']=[peer.port]
                row['route']['evidence_boundary']='Actual origin TLS endpoint I/O; physical HTTP starts and real drivers remain separate observations'
                if route.unix_paths:
                    row['route']['direct_unix_carrier']='AF_UNIX ingress -> actual loopback origin TLS endpoint; no CONNECT or ingress TLS termination'
            if cleanup: row.update(failure='transport resource cleanup incomplete',cleanup_failures=cleanup)
            row.update(wire_connections=wire.connections,wire_errors=wire.errors,connections=peer.connections,peer_errors=peer.errors)
            row['physical_sends']={lane:{'started':peer.request_counts[lane],'completed':sum(attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane),'partial':sum(not attempt['request_complete'] for attempt in peer.attempts if attempt['lane']==lane),'attempts':[attempt for attempt in peer.attempts if attempt['lane']==lane]} for lane in ['native','production']}
        if 'failure' not in row:
            try: row['decision']=decide(case,row,root)
            except Exception as error: row.update(failure_class=type(error).__name__,failure=str(error))
        (root/'transport.json').write_text(json.dumps(row,indent=2)+'\n')
    if report['rows'] and all(row.get('decision',{}).get('status')=='transport-predicates-observed-profile-open' for row in report['rows']): report['status']='transport-predicates-observed-profile-open'
    (directory/'transport-matrix.json').write_text(json.dumps(report,indent=2)+'\n')
    return report
