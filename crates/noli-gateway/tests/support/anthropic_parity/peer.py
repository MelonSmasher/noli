"""Container-only matched-profile campaign; endpoint TLS observation, genuine owners.
Raw synthetic evidence stays private; no provider forwarding is implemented.
"""
from pathlib import Path
import shutil
import hashlib
import gzip
import importlib.util
import json
import os
import socket
import signal
import ssl
import subprocess
import sys
import threading
import time
import zlib
from wire import EndpointCapture, EndpointContext
from audit import TRACE_SYSCALLS, TRACE_LIMIT
from caller import production_input as bind_production_input
from caller import native_profile

ROOT = Path('/oracle')
OUT = Path('/output')
WORK = Path('/tmp/parity')
LIMIT = 8 * 1024 * 1024
FIRST_PARTY_CONTROLS={'/api/claude_code/settings':'settings','/api/claude_code/policy_limits':'policy-limits'}
OFFLINE_HOSTS=b'127.0.0.1 localhost api.anthropic.com\n::1 ip6-localhost ip6-loopback\n'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def retain(path,data,errors=None):
    try: path.write_bytes(data)
    except OSError as error:
        if errors is not None: errors.append({'stage':'evidence-storage','file':path.name,'class':type(error).__name__,'errno':error.errno})
        raise


def save(path,value,errors=None):
    retain(path,(json.dumps(value,indent=2)+'\n').encode(),errors)


def sse(event):
    return ('event: ' + event['type'] + '\ndata: ' + json.dumps(event, separators=(',', ':')) + '\n\n').encode()


def baseline(usage=None):
    return [
        {'type':'message_start','message':{'id':'msg_synthetic','type':'message','role':'assistant','model':'claude-sonnet-4-6','content':[],'stop_reason':None,'usage':usage if usage is not None else {'input_tokens':7,'output_tokens':0}}},
        {'type':'content_block_start','index':0,'content_block':{'type':'text','text':''}},
        {'type':'content_block_delta','index':0,'delta':{'type':'text_delta','text':'fixture é'}},
        {'type':'content_block_stop','index':0},
        {'type':'message_delta','delta':{'stop_reason':'end_turn','stop_sequence':None},'usage':{'output_tokens':1}},
        {'type':'message_stop'}]


def response_script(row):
    """No guessed expectations: unavailable triggers remain explicitly non-runnable."""
    name = row['id']
    events = baseline()
    status, headers, delay, split, close = 200, [], 0, None, False
    if name == 'baseline': pass
    elif name == 'sse-line-splits': return {'status':200,'headers':[],'body':row['input'].replace('"id":"m"','"id":"m-é"').encode(),'split':1,'delay':0,'close':False}
    elif 'input' in row: return {'status':200,'headers':[],'body':row['input'].encode(),'split':1 if name == 'sse-line-splits' else None,'delay':0,'close':False}
    elif name == 'signature-replacement': events = [events[0], *row['events'], {'type':'content_block_stop','index':0}, *events[-2:]]
    elif name == 'tool-json-server-blocks': events = [events[0], *row['events'], *events[-2:]]
    elif name == 'citations-and-unknown-block':
        events.insert(3, {'type':'content_block_delta','index':0,'delta':{'type':'citations_delta','citation':{'type':'char_location','cited_text':'fixture','document_index':0,'start_char_index':0,'end_char_index':1}}})
        events[-2:-2] = [{'type':'content_block_start','index':1,'content_block':{'type':'future_block','opaque':None}},{'type':'content_block_stop','index':1}]
    elif name == 'block-order-closed-or-missing': events = [events[0], {'type':'content_block_delta','index':9,'delta':{'type':'text_delta','text':'missing'}}]
    elif name == 'stop-without-message-stop': events = events[:-1]
    elif name == 'partial-output-retry-commit': events = events[:4] + [{'type':'error','error':{'type':'overloaded_error','message':'synthetic'}}]
    elif name == 'usage-zero-null-omitted':
        events[0]['message']['usage'] = {'input_tokens':7,'cache_creation_input_tokens':3,'cache_read_input_tokens':5,'output_tokens':1}
        events[-2]['usage'] = {'input_tokens':0,'cache_creation_input_tokens':None,'cache_read_input_tokens':0,'output_tokens':0}
    elif name == 'usage-single-ttl':
        events[0]['message']['usage'] = {'cache_creation_input_tokens':3,'cache_creation':{'ephemeral_5m_input_tokens':3}}
        events[-2]['usage'] = {'cache_creation_input_tokens':7,'cache_creation':{'ephemeral_1h_input_tokens':7},'output_tokens':0}
    elif name == 'http-529': status, events = 529, [{'type':'error','error':{'type':'overloaded_error','message':'synthetic'}}]
    elif name == 'http-401': status, events = 401, [{'type':'error','error':{'type':'authentication_error','message':'synthetic'}}]
    elif name == 'trust-rejected': pass
    elif name == 'headers-timeout': delay = 25
    elif name == 'connection-close': close = True
    else: return None
    body = b''.join(map(sse, events)) if status == 200 else json.dumps(events[0]).encode()
    return {'status':status,'headers':headers,'body':body,'split':split,'delay':delay,'close':close}


def kill_trace_group(process):
    try: os.killpg(process.pid,signal.SIGKILL)
    except ProcessLookupError: pass


def retain_pipe(pipe,path,process,failures,compressed=False):
    """Lossless trace compression; independent input/storage caps, no dropped rows."""
    count=0; received=0
    try:
        encoder=zlib.compressobj(wbits=31) if compressed else None
        with path.open('xb',buffering=0) as output:
            def store(data):
                nonlocal count
                available=LIMIT-count
                remaining=memoryview(data)[:available]
                while remaining:
                    written=output.write(remaining)
                    if not isinstance(written,int) or not 0<written<=len(remaining):
                        raise OSError('capture write made invalid progress')
                    count+=written
                    remaining=remaining[written:]
                if len(data)>available: raise ValueError('capture storage limit reached')
            while data:=pipe.read1(65536):
                received+=len(data)
                if compressed and received>TRACE_LIMIT: raise ValueError('trace input limit reached')
                store(encoder.compress(data) if encoder else data)
            if encoder: store(encoder.flush())
    except Exception as error:
        failures.append(path.name+':'+type(error).__name__)
        kill_trace_group(process)
    finally:
        try: pipe.close()
        except Exception as error:
            failures.append(path.name+':close:'+type(error).__name__)
            kill_trace_group(process)


def trace_process(command,env,directory):
    read_fd,write_fd=os.pipe()
    # strace owns the writer; the pre-target exec closes its inherited duplicate.
    # No file-size/resource limit or auxiliary descriptor reaches the target.
    launcher='import os,sys; os.close('+str(write_fd)+'); os.execvpe(sys.argv[1],sys.argv[1:],os.environ)'
    argv=['strace','-f','-q','-yy','-v','-s','512','-e','trace='+TRACE_SYSCALLS,'-o','/proc/self/fd/'+str(write_fd),'--',sys.executable,'-I','-c',launcher,*command]
    try:
        process=subprocess.Popen(argv,env=env,cwd=env['HOME'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,start_new_session=True,pass_fds=(write_fd,))
    except BaseException:
        os.close(read_fd); raise
    finally: os.close(write_fd)
    failures=[]
    reader=threading.Thread(target=retain_pipe,args=(os.fdopen(read_fd,'rb'),directory/'network.trace.gz',process,failures,True),daemon=True)
    reader.start()
    return process,reader,failures,argv


def traced(command, env, directory, input_bytes=None, timeout=45, interrupt_after_ms=None, interrupt_ready=None):
    started=time.monotonic()
    process,trace_reader,failures,argv=trace_process(command,env,directory)
    def feed():
        try:
            if input_bytes is not None: process.stdin.write(input_bytes); process.stdin.flush()
            if interrupt_after_ms is not None:
                until=time.monotonic()+30
                while interrupt_ready is not None and not interrupt_ready() and process.poll() is None and time.monotonic()<until: time.sleep(0.01)
                if process.poll() is None:
                    time.sleep(interrupt_after_ms/1000)
                    control={'type':'control_request','request_id':'response-owner-interrupt','request':{'subtype':'interrupt'}}
                    process.stdin.write((json.dumps(control)+'\n').encode()); process.stdin.flush()
        except BrokenPipeError: pass
        except Exception as error:
            failures.append('stdin:'+type(error).__name__); kill_trace_group(process)
        finally:
            try: process.stdin.close()
            except BrokenPipeError: pass
    readers=[trace_reader]
    for name,pipe in [('stdout',process.stdout),('stderr',process.stderr)]:
        reader=threading.Thread(target=retain_pipe,args=(pipe,directory/name,process,failures),daemon=True)
        reader.start(); readers.append(reader)
    feeder=threading.Thread(target=feed,daemon=True); feeder.start()
    try:
        try: code=process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            kill_trace_group(process); process.wait(timeout=10); code=124
    finally:
        if process.poll() is None: kill_trace_group(process); process.wait(timeout=10)
        for thread in [*readers,feeder]: thread.join(5)
        if any(thread.is_alive() for thread in [*readers,feeder]):
            failures.append('capture-drain-deadline'); kill_trace_group(process)
    if failures: raise RuntimeError('incomplete bounded process capture: '+','.join(failures))
    return {'argv':argv,'target_command':command,'capture_stream_limit_bytes':LIMIT,'trace_input_limit_bytes':TRACE_LIMIT,'trace_file':'network.trace.gz','environment':env,'exit_code':code,'duration_ms':round((time.monotonic()-started)*1000),'stdout_file':'stdout','stderr_file':'stderr'}


def egress(trace, port, root_command=None):
    from audit import audit
    return audit(trace,{port},root_command)


def endpoint_family(method,target,headers,body_size,first_party=False):
    if first_party:
        hosts=[value.strip().lower() for key,value in headers if key.lower()=='host']
        if hosts not in [['api.anthropic.com'],['api.anthropic.com:443']]: return 'unscripted'
    if method=='POST' and target.split('?')[0]=='/v1/messages': return 'inference'
    if first_party and method=='GET' and body_size==0:
        return FIRST_PARTY_CONTROLS.get(target,'unscripted')
    if first_party and method=='POST' and target=='/api/event_logging/v2/batch': return 'analytics'
    return 'unscripted'


def select_inference_requests(directory,attempts,lane,physical_starts,expected):
    """Bind inference to original physical ordinals; never discard side sends."""
    selected=[]; rows=sorted((row for row in attempts if row['lane']==lane),key=lambda row:row['ordinal'])
    if [row['ordinal'] for row in rows]!=list(range(physical_starts)): raise ValueError('physical attempt ordinal/count mismatch')
    for row in rows:
        ordinal=row['ordinal']; request=json.loads((directory/f'request-{ordinal}.json').read_text())
        family=endpoint_family(request['method'],request['target'],request['headers'],(directory/f'request-{ordinal}.body').stat().st_size,True)
        if family=='unscripted' or row.get('endpoint_family')!=family or request.get('endpoint_family')!=family:
            raise ValueError('unclassified or changed first-party request')
        if request.get('ordinal')!=ordinal or any(row.get(key)!=request.get(key) for key in ['method','target','version']):
            raise ValueError('physical request metadata disagrees with attempt')
        if not row.get('request_complete') or not row.get('response_complete'): raise ValueError('incomplete first-party request/response')
        if family=='inference': selected.append(request)
        elif row.get('response_status')!=404: raise ValueError('control request did not receive scripted absence')
    if len(selected)!=expected: raise ValueError('inference cardinality differs from declared logical calls')
    return selected


def validate_resolver_policy(files,selection,tools):
    """Bind actual resolver inputs before any native or producer invocation."""
    nss=files['nsswitch.conf']
    if hashlib.sha256(nss).hexdigest()!=tools['rootfs_files']['/etc/nsswitch.conf']['sha256']:
        raise ValueError('runtime NSS policy differs from immutable image inventory')
    if [line.partition(':')[2].strip() for line in nss.decode().splitlines() if line.partition(':')[0].strip()=='hosts']!=['files']:
        raise ValueError('offline profile requires hosts-only NSS policy')
    if hashlib.sha256(files['resolv.conf']).hexdigest()!=selection['resolv_conf_sha256']:
        raise ValueError('runtime resolver configuration differs from private synthetic profile')
    if files['hosts']!=OFFLINE_HOSTS or hashlib.sha256(files['hosts']).hexdigest()!=selection['hosts_sha256']:
        raise ValueError('runtime hosts configuration differs from private IPv4-localhost profile')


def profile_history(selection,selected,output):
    """Resume only the exact preceding profile rows, never replay old workloads."""
    profiles=selection['profiles']
    if selected not in profiles: raise ValueError('unselected isolated profile')
    prior=profiles[:profiles.index(selected)]
    results=json.loads((output/'campaign.json').read_text()) if prior else []
    expected=[(profile,scenario) for profile in prior for scenario in selection['scenarios']]
    if [(row['profile'],row['scenario']) for row in results]!=expected:
        raise ValueError('isolated profile history is incomplete or duplicated')
    if not prior and (output/'campaign.json').exists(): raise ValueError('campaign evidence already exists')
    return results


def main():
    os.umask(0o077)
    if sorted(p.name for p in Path('/sys/class/net').iterdir()) != ['lo']:
        raise RuntimeError('network-none assertion failed')
    if not Path('/usr/bin/strace').exists(): raise RuntimeError('fixture image must include strace')
    WORK.mkdir()
    retained = load('retained_native_peer', '/retained/native-peer.py')
    retained.WORK = WORK
    from response import make_response_certificates
    make_response_certificates(WORK)
    (WORK/'ca.der').write_bytes(ssl.PEM_cert_to_DER_cert((WORK/'ca.pem').read_text()))
    profile = json.loads((ROOT / 'profiles.json').read_text())
    native_target=WORK/'claude-2.1.309'
    native_execution={'input_mount':'/target','execution':'unchanged pinned native ELF copied to executable tmpfs, never redistributed'}
    def native_executable():
        if not native_target.exists():
            from runtime import digest
            shutil.copyfile('/target',native_target)
            actual=digest(native_target)
            if actual!=profile['cc']['sha256']: raise RuntimeError('tmpfs native artifact copy differs from pinned original')
            native_execution.update(executed_path=str(native_target),executed_sha256=actual)
            native_target.chmod(0o500)
        return str(native_target)
    matrix = json.loads((ROOT / 'response-scenarios.json').read_text())['rows']
    selection = json.loads((ROOT / 'selection.json').read_text())
    selected_profile=os.environ['PARITY_PROFILE']
    results=profile_history(selection,selected_profile,OUT)
    tools=Path('/oracle-tools.json').read_bytes()
    if hashlib.sha256(tools).hexdigest()!=selection['tools_sha256']: raise ValueError('runtime image tooling inventory differs from prepared immutable image')
    metadata=[OUT/('controller-'+selected_profile)]
    if selected_profile==selection['profiles'][0]: metadata.append(OUT)
    resolver_files={name:Path('/etc/'+name).read_bytes() for name in ['nsswitch.conf','resolv.conf','hosts']}
    # Per-profile inputs remain private and immutable after container removal.
    for destination in metadata:
        retain(destination/'tools.json',tools)
        for name,data in resolver_files.items(): retain(destination/name,data)
        save(destination/'resolver-policy.json',{'boundary':'private IPv4-localhost hosts; files-only NSS; no upstream nameservers; bypassing APIs still fail destination audit',
            'declared':{key:selection.get(key) for key in ['resolv_conf_sha256','hosts_sha256']},
            'files':{name:{'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest(),'content':data.decode()} for name,data in resolver_files.items()}})
    validate_resolver_policy(resolver_files,selection,json.loads(tools))
    rows = [{'id':'baseline'}, *matrix, *({'id':n} for n in ['http-529','http-401','trust-rejected','headers-timeout','connection-close'])]
    scenarios = {r['id']: r for r in rows}
    identity=None
    if Path('/managed-runtime').exists() or Path('/managed-bridge').exists():
        from runtime import validate
        identity=validate()
        for destination in metadata: save(destination/'selected-runtime-identity.json',identity)

    class Peer:
        def __init__(self, directory, script, listen_port=0):
            self.directory, self.script = directory, script
            self.errors, self.connections = [], []
            self.request_lock = threading.Lock()
            self.worker_lane=threading.local()
            self.request_counts = {'native':0,'production':0}
            self.attempts=[]
            self.stopping=threading.Event()
            context=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(WORK/'cert.pem',WORK/'key.pem')
            context.set_alpn_protocols(['http/1.1'])
            context.minimum_version=context.maximum_version=ssl.TLSVersion.TLSv1_3
            self.context=EndpointContext(context)
            self.capture=EndpointCapture(directory,self.handle,listen_port)
            self.port=self.capture.port

        @property
        def lane(self): return getattr(self.worker_lane,'lane',self.capture.lane)

        @lane.setter
        def lane(self, value): self.capture.lane=value

        def handle(self, carrier, observation):
            record={'lane':observation['lane'],'connection_ordinal':observation['connection']+1,'requests':[]}
            self.worker_lane.lane=observation['lane']
            with self.request_lock: self.connections.append(record)
            tls=None
            try:
                carrier.settimeout(10)
                record['client_hello']=retained.peek_hello(carrier)
                tls=self.context.wrap_socket(carrier,server_side=True)
                record.update(selected_alpn=tls.selected_alpn_protocol(),tls_version=tls.version(),cipher=tls.cipher()[0])
                self.http1(tls,record)
            except Exception as error:
                record['termination']=retained.safe_error(error)
            finally:
                if tls:
                    try: tls.close()
                    except Exception as error: record['close_error']={'class':type(error).__name__,'errno':getattr(error,'errno',None)}

        def close(self):
            self.stopping.set()
            self.capture.close()

        def http1(self, sock, record):
            stream = sock.makefile('rb')
            try:
                while not self.stopping.is_set():
                    first = stream.read(1)
                    if not first: return
                    lane=self.directory/record['lane']
                    with self.request_lock:
                        index=self.request_counts[record['lane']]
                        if index>=64: raise ValueError('bounded physical request starts exceeded')
                        self.request_counts[record['lane']]+=1
                    attempt={'lane':record['lane'],'connection':record['connection_ordinal'],'ordinal':index,'started_at':time.monotonic(),'state':'request-line','request_complete':False,'response_complete':False}
                    self.attempts.append(attempt)
                    raw=bytearray(first)
                    try:
                        rest=stream.readline(65536); raw.extend(rest); first+=rest
                        if not first.endswith(b'\r\n'): raise ValueError('truncated request line')
                        if len(first)>65536: raise ValueError('large request line')
                        method,target,version=first.rstrip(b'\r\n').decode('ascii').split(' ')
                        attempt.update(method=method,target=target,version=version,state='headers')
                        headers=[]
                        while True:
                            line=stream.readline(65537); raw.extend(line)
                            if line==b'\r\n': break
                            if not line or len(line)>65536 or len(raw)>262144: raise ValueError('invalid headers')
                            key,value=line.rstrip(b'\r\n').split(b':',1)
                            headers.append([key.decode('ascii'),value.decode('latin1')])
                        lookup={k.lower():v.strip() for k,v in headers}; body=bytearray()
                        attempt['state']='body'
                        if lookup.get('transfer-encoding','').lower()=='chunked':
                            while True:
                                line=stream.readline(128); raw.extend(line)
                                size=int(line.split(b';')[0],16)
                                if size<0: raise ValueError('negative chunk')
                                if size==0:
                                    while True:
                                        line=stream.readline(65537); raw.extend(line)
                                        if line==b'\r\n': break
                                        if not line or len(raw)>LIMIT: raise ValueError('bad trailers')
                                    break
                                if size>LIMIT-len(body): raise ValueError('large chunk')
                                chunk=stream.read(size+2); raw.extend(chunk)
                                if len(chunk)!=size+2 or chunk[-2:]!=b'\r\n': raise ValueError('truncated chunk')
                                body.extend(chunk[:-2])
                        else:
                            size=int(lookup.get('content-length','0'))
                            if size<0 or size>LIMIT: raise ValueError('large body')
                            body.extend(stream.read(size)); raw.extend(body)
                            if len(body)!=size: raise ValueError('truncated body')
                        family=endpoint_family(method,target,headers,len(body),self.script.get('first_party_controls') is True or self.script.get('first_party') is True)
                        attempt['endpoint_family']=family
                        retain(lane/f'request-{index}.http',raw,self.errors)
                        retain(lane/f'request-{index}.body',body,self.errors)
                        request={'method':method,'target':target,'version':version,'headers':headers,'body_file':f'request-{index}.body','wire_file':f'request-{index}.http','connection':record['connection_ordinal'],'ordinal':index,'endpoint_family':family}
                        record['requests'].append(request); save(lane/f'request-{index}.json',request,self.errors)
                        attempt.update(state='request-complete',request_complete=True)
                        if family=='unscripted':
                            self.errors.append({'lane':record['lane'],'method':method,'target':target})
                            sock.sendall(b'HTTP/1.1 599 Unscripted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
                            return
                        script=self.script
                        if family=='inference' and self.script.get('sequence'):
                            with self.request_lock:
                                ordinal=sum(item.get('endpoint_family')=='inference' and item['lane']==record['lane'] and item['ordinal']<index for item in self.attempts)
                            script=self.script['sequence'][min(ordinal,len(self.script['sequence'])-1)]
                        if family=='analytics':
                            with self.request_lock:
                                ordinal=sum(item.get('endpoint_family')=='analytics' and item['lane']==record['lane'] and item['ordinal']<index for item in self.attempts)
                            script={'status':401 if self.script.get('analytics401') and ordinal==0 else 200,'headers':[],'body':b'{"accepted":1}','split':None,'delay':0,'close':False}
                        if family in ['settings','policy-limits']:
                            script={'status':404,'headers':[],'body':b'{"error":{"type":"not_found_error","message":"local fixture"}}','split':None,'delay':0,'close':False}
                        attempt['response_status']=script['status']
                        if script['close']: attempt['state']='scripted-connection-close'; return
                        if script['delay'] and self.stopping.wait(script['delay']): attempt['state']='stopped-before-response'; return
                        from transport_response import emit
                        close=emit(sock,lane,index,script,attempt,self.errors,retain,save,self.stopping)
                        if attempt['response_complete']: attempt['response_completed_at']=time.monotonic()
                        if close: return
                    except Exception as error:
                        attempt.update(state='aborted',failure_class=type(error).__name__)
                        raise
                    finally:
                        attempt['request_bytes_observed']=len(raw)
                        if not attempt['request_complete']: retain(lane/f'attempt-{index}.partial.http',raw,self.errors)
                        save(lane/f'attempt-{index}.json',attempt,self.errors)
            finally: stream.close()

    for selected in [selected_profile]:
        p = next(p for p in profile['profiles'] if p['id'] == selected)
        for scenario in selection['scenarios']:
            directory = OUT / (selected + '--' + scenario); directory.mkdir()
            row = {'profile':selected,'scenario':scenario,'status':'unexecuted','evidence_class':'unmodified-native-versus-production-adapter'}
            results.append(row)
            if p['producer']=='unchanged-native-private-signer':
                if scenario!=selection['scenarios'][0]:
                    row.update(status='blocked',reason='native signer campaign owns calibration and three independent unchanged CLI offset invocations')
                else:
                    from boundary import run
                    row['boundary']=run(directory,p,profile['common'],WORK,Peer,traced,native_executable,lambda:map(sse,baseline()),load)
                    row.update(status='native-boundary-captured',evidence_class='unchanged-native-and-separately-typed-private-signer')
                    row['native_artifact']=dict(native_execution)
                save(OUT/'campaign.json',results)
                continue
            if p['producer']=='unchanged-native-gzip':
                if scenario!='baseline':
                    row.update(status='blocked',reason='gzip campaign owns exact threshold and cold/warm scripts; no response substitution')
                else:
                    from compression import run
                    row['gzip']=run(directory,p,profile['common'],WORK,Peer,traced,native_executable,lambda:response_script({'id':'baseline'}),load)
                    row.update(status='gzip-captured',evidence_class='unchanged-native-actual-adapter-and-separately-typed-compression-owner')
                    row['native_artifact']=dict(native_execution)
                save(OUT/'campaign.json',results)
                continue
            if p['producer']=='unchanged-native-real-transport':
                if scenario!='baseline':
                    row.update(status='blocked',reason='transport matrix owns baseline success/truncation/framing scripts; do not substitute response fixtures')
                else:
                    from transport_campaign import run
                    row['transport']=run(directory,p,profile['common'],WORK,Peer,traced,native_executable,lambda:response_script({'id':'baseline'}),load)
                    row.update(status='transport-captured',evidence_class='unchanged-native-versus-actual-production-transport')
                    row['native_artifact']=dict(native_execution)
                save(OUT/'campaign.json',results)
                continue
            producers={'actual-selected-managed-runtime':'/managed-production','actual-selected-native-branches':'/managed-production','actual-selected-auto-runtime':'/auto-production','actual-selected-direct-sdk-runtime':'/sdk-production','actual-rust-helper-production':'/auto-production'}
            if p['producer'] in producers:
                native_target.unlink(missing_ok=True)
                row['evidence_class']='actual-composed-production' if p['producer'] in ['actual-selected-managed-runtime','actual-selected-native-branches'] else 'complementary-production-producer-not-native-match'
                if scenario != selection['scenarios'][0]:
                    row.update(status='blocked',reason='producer smoke owns its scenario sequence, not an adapter response-fixture replay')
                elif not Path(producers[p['producer']]).exists() or identity is None:
                    row.update(status='blocked',reason='real producer driver and shared pinned release/bridge not supplied')
                elif p['producer'] in ['actual-selected-managed-runtime','actual-selected-native-branches']:
                    from managed import run
                    row['managed'] = run(directory, traced, identity,branches=p['producer']=='actual-selected-native-branches')
                    row['status'] = 'managed-captured'
                else:
                    from supplementary import run
                    kind={'actual-selected-auto-runtime':'auto','actual-selected-direct-sdk-runtime':'direct-sdk','actual-rust-helper-production':'helpers'}[p['producer']]
                    row['supplementary']=run(kind,directory,traced,identity)
                    row['status']='supplementary-captured'
                save(OUT/'campaign.json',results)
                continue
            from response import run_composed
            row['response']=run_composed(directory,p,profile['common'],scenarios[scenario],WORK,Peer,traced,native_executable,identity,response_script)
            row['native_artifact']=dict(native_execution)
            row.update(status='response-composed-captured',evidence_class='actual-owner-response-with-separate-adapter-boundary')
            save(OUT/'campaign.json',results)
            continue
    if selected_profile==selection['profiles'][-1]:
        from compare import compare
        code=compare(OUT,Path('/retained/verify-cch.py'),Path('/retained/native-capture.json'))
        (OUT/'comparison-exit').write_text(str(code)+'\n')
    print('PARITY_CAPTURE_COMPLETE')


if __name__ == '__main__':
    main()
