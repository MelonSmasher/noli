"""Harness-only audit/diff/recorder regressions; no copied source or provider calls.
Parent runs after independent review: python3 -m unittest discover -s <this directory>.
"""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import importlib.metadata
import io
import subprocess
import sys
import json
import socket
import threading
import gzip
import zlib
import hashlib
import os
from wire import capture_complete
from compare import ranges, semantic_diff, field, consumer_summary, native_checksum, trust_rejection
from peer import egress, response_script, retain, retain_pipe, traced, LIMIT, endpoint_family, select_inference_requests, load, validate_resolver_policy, profile_history
from audit import audit, trace_lines
from runtime import invocations
from managed import run as managed_run, history_capture, HISTORY_BODY_LIMIT, HISTORY_MANIFEST_LIMIT
from run import cleanup_outcome, campaign_token, profile_resources, capture_profiles, index_artifacts
from boundary import locate, entrypoint_for_window
from transport_response import emit
from transport_campaign import configured_client_leaf, proxy_certificate_rejections, origin_certificate_rejections, committed_stream_failure, native_text_delta_observed
from compression import payload_view, prompt_for_measure, units, cases, gzip_header_agreement, LEVEL_BOUNDARY, runtime_xfl_guard, member_agreement
import prepare_image
from image_inventory import python_inventory
from response import sanitized_forwarding, native_message_groups, decide
from caller import production_input, native_profile


def write_tool_history(root, scenarios=('ToolMutation','ToolMutationSupported'), bodies=None):
    """Synthetic raw artifacts only; deliberately not parsed/reserialized requests."""
    for scenario in scenarios:
        case=root/scenario; case.mkdir(mode=0o700)
        requests=[]
        for index in range(5):
            body=bodies[index] if bodies is not None else b' {"raw": "\\u0061", "request": '+str(index).encode()+b'}\n'
            path=case/f'request-{index}.json'
            with path.open('xb') as output: output.write(body)
            path.chmod(0o600)
            requests.append({'index':index,'path':path.name,'bytes':len(body),'sha256':hashlib.sha256(body).hexdigest()})
        path=case/'manifest.json'
        with path.open('x') as output:
            json.dump({'schema':1,'scenario':scenario,'requests':requests,'total_bytes':sum(row['bytes'] for row in requests)},output)
        path.chmod(0o600)


class OracleContract(unittest.TestCase):
    def test_native_profile_controls_actual_config_path_without_capture_authority(self):
        identity={'account_uuid':'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa','device_id':'a'*64,'session_id':'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'}
        with tempfile.TemporaryDirectory() as temporary:
            home=Path(temporary)
            env,args=native_profile(home,identity)
            self.assertEqual(env,{'CLAUDE_CONFIG_DIR':str(home/'.claude')})
            self.assertEqual(args,['--session-id',identity['session_id']])
            config=json.loads((home/'.claude/.claude.json').read_bytes())
            self.assertEqual(config['userID'],identity['device_id'])
            self.assertEqual(config['oauthAccount']['accountUuid'],identity['account_uuid'])
            self.assertFalse((home/'.claude.json').exists())
            with self.assertRaises((ValueError,FileExistsError)): native_profile(home,identity)

    def test_native_profile_rejects_invalid_identity_before_creating_state(self):
        identity={'account_uuid':'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa','device_id':'a'*64,'session_id':'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'}
        invalid=[{},dict(identity,extra='not-owned'),dict(identity,device_id='A'*64),dict(identity,session_id='not-a-uuid'),{key:value for key,value in identity.items() if key!='account_uuid'}]
        for value in invalid:
            with self.subTest(identity=value),tempfile.TemporaryDirectory() as temporary:
                home=Path(temporary)
                with self.assertRaises(ValueError): native_profile(home,value)
                self.assertEqual(list(home.iterdir()),[])

    def test_caller_descriptors_bind_physical_ordinal_and_immutable_capture_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); native=root/'native'; native.mkdir(); target=root/'input.json'
            body=b'{ "raw":"\\u0061" }'; target.write_bytes(body)
            wire=b'POST /v1/messages?beta=true HTTP/1.1\r\nUser-Agent:\t captured \t\r\n\r\n'+body
            metadata={'ordinal':3,'endpoint_family':'inference','wire_file':'request-3.http','body_file':'request-3.body'}
            for suffix,data in [('http',wire),('body',body),('json',json.dumps(metadata).encode())]: (native/('request-3.'+suffix)).write_bytes(data)
            descriptor=production_input(target,native,3)
            self.assertEqual(descriptor['ordinal'],3)
            self.assertEqual(descriptor['http_sha256'],hashlib.sha256(wire).hexdigest())
            self.assertEqual(descriptor['entity_sha256'],hashlib.sha256(body).hexdigest())
            self.assertEqual(descriptor['input_sha256'],hashlib.sha256(body).hexdigest())
            # No credential or guessed identity values are copied into descriptors.
            self.assertNotIn('headers',descriptor)
            self.assertEqual(production_input(target,native,3,producer='canonical')['profile'],'canonical-fresh-native-body')
            self.assertEqual(production_input(target,native,3,auth='oauth')['profile'],'subscription-fresh-native-body-account-owned-identity')
            metadata['ordinal']=2; (native/'request-3.json').write_text(json.dumps(metadata))
            with self.assertRaises(ValueError): production_input(target,native,3)
            (native/'request-3.json').unlink()
            with self.assertRaises(ValueError): production_input(target,native,3)
            for ordinal in [-1,True,64]:
                with self.assertRaises(ValueError): production_input(target,native,ordinal)
            with self.assertRaises(ValueError): production_input(target,root/'missing',0)
            absent=production_input(target,native,0)
            self.assertEqual(absent['profile'],'synthetic-production-only-native-http-absent')
            (native/'attempt-0.json').write_text('{"request_complete":false}')
            with self.assertRaises(ValueError): production_input(target,native,0)

    def test_caller_absence_requires_genuinely_empty_selected_artifact_entries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); target=root/'input.json'; target.write_bytes(b'{}')
            native=root/'empty'; native.mkdir()
            # Other physical ordinals do not disqualify this selected ordinal.
            (native/'attempt-6.partial.http').write_bytes(b'POST /v1/messages?')
            absent=production_input(target,native,7)
            self.assertEqual(absent['profile'],'synthetic-production-only-native-http-absent')
            self.assertEqual(absent['ordinal'],7)
            self.assertEqual(absent['input_sha256'],hashlib.sha256(b'{}').hexdigest())
            for name in ['request-7.http','request-7.json','request-7.body','attempt-7.json','attempt-7.partial.http']:
                for kind in ['malformed-file','directory','dangling-link']:
                    with self.subTest(name=name,kind=kind):
                        native=root/(name+'-'+kind); native.mkdir(); artifact=native/name
                        if kind=='malformed-file':
                            # The partial-HTTP case has real prefix bytes and no
                            # attempt JSON, as after the recorder's first write.
                            artifact.write_bytes(b'POST /v1/messages?' if name.endswith('.partial.http') else b'\x00malformed')
                        elif kind=='directory': artifact.mkdir()
                        else: artifact.symlink_to('missing-artifact-target')
                        # Exercise the descriptor qualifier, not a later diff or
                        # an adapter/send substitute. No config may be emitted.
                        with self.assertRaises(ValueError): production_input(target,native,7)

    def test_profile_resources_bound_the_complete_auto_copy(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); release=root/'release'; bridge=root/'bridge'
            (release/'sdk/node_modules').mkdir(parents=True); bridge.mkdir()
            (release/'omp').write_bytes(b'elf'); (release/'sdk/node_modules/package').write_bytes(b'sdk')
            (bridge/'bridge').write_bytes(b'bridge')
            budgets=profile_resources(['selected-auto','selected-managed'],release,bridge)
            self.assertEqual(budgets['selected-auto']['copy_page_bytes'],5*4096)
            self.assertEqual(budgets['selected-auto']['scratch_headroom_bytes'],1536*1024*1024-5*4096)
            self.assertEqual(budgets['selected-managed'],{'tmpfs_mib':768,'memory_mib':2048})
            alias=release/'sdk/node_modules/alias'; alias.symlink_to('package')
            self.assertEqual(profile_resources(['selected-auto'],release,bridge)['selected-auto']['copy_page_bytes'],6*4096)
            alias.unlink(); alias.symlink_to('.')
            with self.assertRaises(ValueError): profile_resources(['selected-auto'],release,bridge)
            alias.unlink(); alias.symlink_to(bridge/'bridge')
            with self.assertRaises(ValueError): profile_resources(['selected-auto'],release,bridge)
            alias.unlink()
            with (release/'sdk/node_modules/package').open('wb') as output: output.truncate(1408*1024*1024)
            with self.assertRaises(ValueError): profile_resources(['selected-auto'],release,bridge)
            self.assertEqual(profile_resources(['selected-managed'],None,None),{'selected-managed':budgets['selected-managed']})
            with self.assertRaises(ValueError): profile_resources(['selected-auto'],None,None)

    def test_complete_profiles_bound_real_streams_and_confirm_cleanup_before_advancing(self):
        # Only the Docker launch is replaced: actual local child pipes, selector
        # reads, partial storage, deadlines, process-group reaping and orchestration
        # run through the same bounded command owner. No Docker or target executes.
        profiles=['selected-managed','selected-native-branches','selected-auto','selected-direct-sdk','selected-helpers','mtls-native','transport-native','native-signer','native-gzip']
        deadlines=[360,1380,420,660,660,1480,5180,680,6180]
        limit=4*1024*1024; token=b'PARITY_CAPTURE_COMPLETE\n'
        script='''import os,sys,time
mode,name=sys.argv[1:]
token=b'PARITY_CAPTURE_COMPLETE\\n'
limit=4*1024*1024
if mode=='absent':
 os.write(2,('No such container: '+name+'\\n').encode()); sys.exit(1)
if mode=='cleanup-overflow':
 message=('No such container: '+name).encode()
 os.write(2,b'x'*(limit-len(message))+message+b'!'); time.sleep(60)
if mode=='cleanup-failed':
 os.write(2,b'cleanup failed\\n'); sys.exit(7)
if mode=='cleanup-ok': sys.exit(0)
os.write(1,b'no completion token\\n' if mode=='missing-token' else token)
os.write(2,b'partial error\\n')
if mode in ('stdout-overflow','stderr-overflow'):
 os.write(1 if mode=='stdout-overflow' else 2,b'x'*(limit+1)); time.sleep(60)
if mode=='held-pipe':
 import subprocess
 subprocess.Popen([sys.executable,'-I','-c','import time; time.sleep(60)']); sys.exit(0)
if mode=='timeout': time.sleep(60)
if mode=='nonzero': sys.exit(7)
'''
        cases=[('ok','cleanup-ok'),('ok','absent'),('missing-token','cleanup-ok'),('nonzero','cleanup-ok'),
               ('stdout-overflow','cleanup-ok'),('stderr-overflow','cleanup-ok'),('timeout','cleanup-ok'),('held-pipe','cleanup-ok'),
               ('storage','cleanup-ok'),('ok','cleanup-overflow'),('ok','timeout'),('ok','cleanup-failed'),('stdout-overflow','cleanup-failed')]
        cases=[(primary,cleanup,None) for primary,cleanup in cases]+[(primary,cleanup,sink) for primary,cleanup in [('storage','cleanup-ok'),('stdout-overflow','cleanup-ok'),('ok','cleanup-ok'),('storage','absent'),('storage','timeout')] for sink in ('stdout','stderr')]
        for primary,cleanup_mode,missing_sink in cases:
            with self.subTest(primary=primary,cleanup=cleanup_mode,missing_sink=missing_sink), tempfile.TemporaryDirectory() as temporary:
                root=Path(temporary); calls=[]; names=[]; durations=[]; manifest={}
                popen=subprocess.Popen; bounded=prepare_image.bounded_command; original_open=Path.open
                def launch(argv,**kwargs):
                    calls.append(list(argv))
                    if argv[:3]==['docker','rm','--force']:
                        self.assertEqual(argv[-1],names[-1]); mode=cleanup_mode; name=argv[-1]
                        self.assertEqual(kwargs['stdout'],subprocess.DEVNULL if missing_sink else subprocess.PIPE)
                        self.assertEqual(kwargs['stderr'],subprocess.DEVNULL if missing_sink else subprocess.PIPE)
                    else:
                        self.assertEqual(len(calls)%2,1)
                        self.assertIn('--log-driver=none',argv)
                        self.assertEqual(argv[argv.index('--network')+1],'none')
                        name=argv[argv.index('--name')+1]; names.append(name); mode=primary
                    return popen([sys.executable,'-I','-c',script,mode,name],**kwargs)
                def command(argv,env,logs,records,timeout,missing_ok=False,*,owned_container=None):
                    durations.append(timeout)
                    self.assertEqual(owned_container,argv[-1] if missing_ok else None)
                    # Keep the production deadline assertion; shorten only this
                    # local synthetic sleeping child's test deadline.
                    return bounded(argv,env,logs,records,timeout=2 if (cleanup_mode if missing_ok else primary) in ('timeout','held-pipe') else 10,missing_ok=missing_ok,owned_container=owned_container)
                class FailedStorage:
                    def __init__(self,stream): self.stream=stream; self.wrote=False
                    def __enter__(self): return self
                    def __exit__(self,*args): self.stream.close()
                    def write(self,data):
                        if self.wrote: raise OSError('synthetic storage loss after exact prefix')
                        self.wrote=True; return self.stream.write(data[:7])
                def open_file(path,*args,**kwargs):
                    if missing_sink and path.name=='1.'+missing_sink and args and args[0]=='xb':
                        raise OSError('synthetic cleanup sink creation failure after primary capture')
                    stream=original_open(path,*args,**kwargs)
                    return FailedStorage(stream) if primary=='storage' and path.name=='0.stdout' and args and args[0]=='xb' else stream
                budgets={profile:{'tmpfs_mib':1536 if profile=='selected-auto' else 768,'memory_mib':3072 if profile=='selected-auto' else 2048} for profile in profiles}
                successful=primary=='ok' and cleanup_mode in ('cleanup-ok','absent') and missing_sink is None
                with patch.object(prepare_image.subprocess,'Popen',side_effect=launch), patch('run.bounded_command',side_effect=command), patch.object(Path,'open',open_file):
                    args=(['docker','run','--network','none'],'sha256:fixture',{'profiles':profiles,'scenarios':['baseline']},budgets,{'HOME':temporary,'PATH':'/usr/bin:/bin'},root,manifest,root/'manifest.json')
                    if successful: capture_profiles(*args)
                    else:
                        with self.assertRaises((RuntimeError,TimeoutError,subprocess.TimeoutExpired,OSError)): capture_profiles(*args)
                observations=manifest['profile_containers']
                self.assertEqual([row['profile'] for row in observations],profiles if successful else profiles[:1])
                self.assertEqual(len(calls),2*len(observations)); self.assertEqual(len(set(names)),len(names))
                self.assertEqual(durations,[value for deadline in deadlines[:len(observations)] for value in (deadline,30)])
                for row in observations:
                    self.assertIn('PARITY_PROFILE='+row['profile'],row['argv'])
                    self.assertEqual(row['argv'][row['argv'].index('--memory')+1],str(budgets[row['profile']]['memory_mib'])+'m')
                    self.assertIn('size='+str(budgets[row['profile']]['tmpfs_mib'])+'m',row['argv'][row['argv'].index('--tmpfs')+1])
                    logs=root/('controller-'+row['profile'])
                    for record in row['commands']:
                        self.assertTrue(record['spawned'])
                        for stream in ('stdout','stderr'):
                            path=logs/record[stream+'_file']
                            if not path.exists(): self.assertTrue(record['capture_unavailable'])
                            retained=path.read_bytes() if path.exists() else b''
                            self.assertEqual(len(retained),record['retained_bytes'][stream])
                            self.assertLessEqual(len(retained),limit)
                            self.assertGreaterEqual(record['observed_bytes'][stream],len(retained))
                    self.assertEqual(row['cleanup']['status'],'failed' if missing_sink else 'confirmed-absent' if cleanup_mode=='absent' else 'removed' if cleanup_mode=='cleanup-ok' else 'failed')
                if not successful: self.assertFalse(manifest.get('capture_token',False))
                first=observations[0]; logs=root/'controller-selected-managed'; record=first['commands'][0]
                if primary not in ('ok',): self.assertFalse(first['capture_token'])
                if primary in ('stdout-overflow','stderr-overflow'):
                    stream=primary.split('-')[0]
                    self.assertEqual(first['capture_failure']['reason'],'output-limit')
                    self.assertEqual(record['overflow_stream'],stream)
                    self.assertEqual(record['retained_bytes'][stream],limit)
                    self.assertGreater(record['observed_bytes'][stream],limit)
                    prefix=token if stream=='stdout' else b'partial error\n'
                    self.assertEqual((logs/record[stream+'_file']).read_bytes(),prefix+b'x'*(limit-len(prefix)))
                if primary in ('timeout','held-pipe'):
                    self.assertEqual(first['capture_failure']['reason'],'timeout')
                    self.assertEqual((logs/'0.stdout').read_bytes(),token)
                    self.assertEqual((logs/'0.stderr').read_bytes(),b'partial error\n')
                    if primary=='held-pipe': self.assertEqual(record['exit_code'],0)
                if primary=='storage':
                    self.assertEqual(first['capture_failure']['reason'],'storage')
                    self.assertEqual((logs/'0.stdout').read_bytes(),token[:7])
                if cleanup_mode=='cleanup-overflow':
                    self.assertEqual(first['cleanup']['failure_reason'],'output-limit')
                    # Even an exact absent-container suffix in the retained prefix
                    # cannot certify cleanup after the next byte overflowed.
                    self.assertTrue((logs/'1.stderr').read_bytes().endswith(('No such container: '+names[0]).encode()))
                if cleanup_mode=='timeout' and missing_sink is None:
                    self.assertEqual(first['cleanup']['failure_reason'],'timeout')
                    self.assertEqual((logs/'1.stdout').read_bytes(),token)
                    self.assertEqual((logs/'1.stderr').read_bytes(),b'partial error\n')
                if cleanup_mode=='cleanup-failed': self.assertEqual(first['cleanup']['failure_reason'],'exit-status')
                if missing_sink:
                    removal=first['commands'][1]
                    self.assertEqual(first['cleanup']['failure_reason'],'storage')
                    self.assertEqual(removal['output_sink'],'null')
                    self.assertTrue(removal['capture_unavailable'])
                    self.assertEqual(removal['failure_stream'],missing_sink)
                    self.assertEqual(removal['observed_bytes'],{'stdout':0,'stderr':0})
                    self.assertEqual(removal['retained_bytes'],{'stdout':0,'stderr':0})
                    self.assertEqual(removal['null_output_bytes'],'unobserved')
                    if cleanup_mode=='timeout':
                        self.assertEqual(removal['execution_failure'],'timeout')
                        self.assertLess(removal['exit_code'],0)
                    else:
                        self.assertEqual(removal['exit_code'],1 if cleanup_mode=='absent' else 0)
                    self.assertEqual(sum(argv[:3]==['docker','rm','--force'] for argv in calls),1)
                    self.assertEqual(len(observations),1)

    def test_null_sink_is_only_for_exact_owned_container_removal(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); env={'HOME':temporary,'PATH':'/usr/bin:/bin'}
            name='noli-parity-owned-fixture'
            for argv,owner in [(['docker','run',name],name),(['docker','rm',name],name),
                               (['docker','rm','--force','other'],name),(['docker','rm','--force',name,'extra'],name),
                               (['docker','rm','--force','--all'],'--all'),(['docker','volume','rm',name],name)]:
                records=[]
                with patch.object(prepare_image.subprocess,'Popen') as launch:
                    with self.assertRaises(ValueError): prepare_image.bounded_command(argv,env,root,records,owned_container=owner)
                    launch.assert_not_called()
                self.assertEqual(records,[])
            for stream in ('stdout','stderr'):
                logs=root/stream; logs.mkdir(); records=[]; original_open=Path.open
                def unavailable(path,*args,**kwargs):
                    if path.name=='0.'+stream: raise OSError('ordinary capture sink unavailable')
                    return original_open(path,*args,**kwargs)
                with patch.object(Path,'open',unavailable), patch.object(prepare_image.subprocess,'Popen') as launch:
                    with self.assertRaises(OSError): prepare_image.bounded_command([sys.executable,'-I','-c','raise AssertionError("must not launch")'],env,logs,records)
                    launch.assert_not_called()
                self.assertFalse(records[0]['spawned']); self.assertTrue(records[0]['capture_unavailable'])
                self.assertEqual(records[0]['output_sink'],'unavailable')

    def test_preparation_named_and_created_container_cleanup_survives_sink_open_loss(self):
        # The two preparation container owners use this same keyword-only
        # capability; positional timeout/missing_ok arguments remain compatible.
        for owner in ('noli-parity-base-inventory-fixture','a'*64):
            for stream in ('stdout','stderr'):
                with self.subTest(owner=owner,stream=stream), tempfile.TemporaryDirectory() as temporary:
                    root=Path(temporary); records=[]; calls=[]; original_open=Path.open; popen=subprocess.Popen
                    argv=['docker','rm','--force',owner]
                    def unavailable(path,*args,**kwargs):
                        if path.name=='0.'+stream: raise OSError('preparation cleanup capture unavailable')
                        return original_open(path,*args,**kwargs)
                    def launch(actual,**kwargs):
                        calls.append(actual)
                        self.assertEqual(kwargs['stdout'],subprocess.DEVNULL); self.assertEqual(kwargs['stderr'],subprocess.DEVNULL)
                        return popen([sys.executable,'-I','-c','import os; os.write(1,b"x"*(4*1024*1024+1)); os.write(2,b"uncaptured cleanup output")'],**kwargs)
                    with patch.object(Path,'open',unavailable), patch.object(prepare_image.subprocess,'Popen',side_effect=launch):
                        with self.assertRaises(OSError): prepare_image.bounded_command(argv,{'HOME':temporary,'PATH':'/usr/bin:/bin'},root,records,10,True,owned_container=owner)
                    self.assertEqual(calls,[argv]); self.assertEqual(records[0]['exit_code'],0)
                    self.assertTrue(records[0]['spawned']); self.assertTrue(records[0]['capture_unavailable'])
                    self.assertEqual(records[0]['failure'],'storage'); self.assertEqual(records[0]['output_sink'],'null')
                    self.assertEqual(records[0]['retained_bytes'],{'stdout':0,'stderr':0})

    def test_profile_history_rejects_skipped_duplicate_and_replayed_workloads(self):
        selection={'profiles':['first','second','third'],'scenarios':['baseline','failure']}
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); path=root/'campaign.json'
            self.assertEqual(profile_history(selection,'first',root),[])
            rows=[{'profile':profile,'scenario':scenario,'status':'failed'} for profile in ['first','second'] for scenario in selection['scenarios']]
            path.write_text(json.dumps(rows)); original=path.read_bytes()
            self.assertEqual(profile_history(selection,'third',root),rows)
            self.assertEqual(path.read_bytes(),original)
            for bad in [rows[:-1],rows+[rows[-1]],list(reversed(rows))]:
                path.write_text(json.dumps(bad))
                with self.assertRaises(ValueError): profile_history(selection,'third',root)
            with self.assertRaises(ValueError): profile_history(selection,'first',root)
            with self.assertRaises(ValueError): profile_history(selection,'unselected',root)

    def test_unknown_shutdown_syscall_is_not_excused_by_complete_terminals(self):
        prefix='299 execve("/sdk-production", [], []) = 0\n299 exit_group(0) = ?\n'
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'trace'
            # Current Auto has both the complete ???() = ? form and unfinished
            # unknown records; SDK has the latter. Neither reveals an operation.
            for call in ['???() = ?', '???() = 0', '???() = -1 EPERM (Operation not permitted)', '???( <unfinished ...>', 'sendto(3, <unfinished ...>', 'close(3</tmp/local>) <unfinished ...>']:
                with self.subTest(call=call):
                    path.write_text(prefix+'331 '+call+'\n331 +++ exited with 0 +++\n299 +++ exited with 0 +++\n')
                    result=audit(path,set(),'/sdk-production')
                    self.assertTrue(result['terminal_records_complete']); self.assertEqual(result['missing_terminal_pids'],[])
                    self.assertFalse(result['trace_complete']); self.assertFalse(result['passed'])
                    self.assertEqual(bool(result['unfinished_syscalls']),'<unfinished ...>' in call)
                    if result['unfinished_syscalls']: self.assertEqual(result['unfinished_syscalls'][0]['pid'],'331')
                    self.assertEqual(result['unknown_syscalls'],[{'pid':'331','line_index':2,'trace':call}] if call.startswith('???(') else [])
                    if call.startswith('???('): self.assertIn('unknown syscall operation/arguments; trace completeness unavailable',result['issues'])
                    path.write_text(prefix+'331 '+call+'\n299 +++ exited with 0 +++\n')
                    result=audit(path,set(),'/sdk-production')
                    self.assertFalse(result['terminal_records_complete']); self.assertEqual(result['missing_terminal_pids'],['331'])
            path.write_text(prefix+'299 +++ exited with 0 +++\n')
            self.assertTrue(audit(path,set(),'/sdk-production')['passed'])
            path.write_text('299 execve("/sdk-production", [], []) = 0\n299 write(1<pipe:[9]>, "???() = ?", 9) = 9\n299 +++ exited with 0 +++\n')
            self.assertTrue(audit(path,set(),'/sdk-production')['passed'])

    def test_rejected_handshake_keeps_carrier_until_queued_flight_drains(self):
        routes=load('oracle_rejected_carrier',str(Path(__file__).resolve().parents[1]/'anthropic_transport_cases.py'))
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); (root/'native').mkdir()
            peer=SimpleNamespace(directory=root,lane='native',errors=[])
            route=SimpleNamespace(lock=threading.Lock(),handshakes=[])
            rejection=routes.ssl.SSLError('synthetic certificate rejection')
            class Reject:
                def wrap_socket(self,sock,*args,**kwargs): sock.close(); raise rejection
            observer=routes._ContextObserver(Reject(),route,peer)
            server,client=socket.socketpair()
            client.settimeout(3)
            try:
                client.sendall(b'queued rejected flight'); client.shutdown(socket.SHUT_WR)
                with self.assertRaises(routes.ssl.SSLError) as raised: observer.wrap_socket(server)
                self.assertIs(raised.exception,rejection)
                row=route.handshakes[0]
                self.assertEqual(row['state'],'handshake-failed'); self.assertEqual(row['rejected_carrier']['termination'],'eof')
                self.assertEqual((root/'native'/row['rejected_carrier']['file']).read_bytes(),b'queued rejected flight')
                self.assertEqual(client.recv(1),b''); self.assertEqual(peer.errors,[])
            finally: server.close(); client.close()
            class BrokenCarrier:
                def __init__(self,error): self.error=error
                def shutdown(self,how): pass
                def settimeout(self,timeout): pass
                def recv(self,size): raise self.error
            for ordinal,error in enumerate([ConnectionResetError('real loss remains a failure'),TimeoutError('bounded drain timeout')],2):
                row={'lane':'native','observation_ordinal':ordinal}
                observer._drain_rejection(BrokenCarrier(error),row)
                self.assertEqual(row['rejected_carrier']['termination'],'error')
                self.assertEqual(peer.errors[-1]['failure_class'],type(error).__name__)
            row={'lane':'native','observation_ordinal':4}
            with patch.object(Path,'open',side_effect=OSError('evidence storage failed')):
                observer._drain_rejection(BrokenCarrier(AssertionError('must not read before opening evidence')),row)
            self.assertEqual(peer.errors[-1]['failure_class'],'OSError')

    def test_native_system_event_is_not_a_partial_response(self):
        ui={'type':'system','subtype':'ui_invalidate','event':'ui.render'}
        delta={'type':'content_block_delta','delta':{'type':'text_delta','text':'fixture é'}}
        self.assertFalse(native_text_delta_observed([ui],'fixture é'))
        self.assertTrue(native_text_delta_observed([ui,{'type':'stream_event','event':delta}],'fixture é'))
        for value in [{'type':'system','event':delta},{'type':'stream_event','event':'text_delta'},{'type':'stream_event','event':{**delta,'delta':'fixture é'}}]:
            self.assertFalse(native_text_delta_observed([ui,value],'fixture é'))

    def test_first_party_controls_are_explicit_method_path_host_and_body_bound(self):
        headers=[['Host',' api.anthropic.com']]
        for target,family in [('/api/claude_code/settings','settings'),('/api/claude_code/policy_limits','policy-limits')]:
            self.assertEqual(endpoint_family('GET',target,headers,0,True),family)
            for method,path,head,size,enabled in [
                ('GET',target,headers,0,False),('POST',target,headers,0,True),
                ('GET',target+'?extra=1',headers,0,True),('GET',target+'/',headers,0,True),
                ('GET','https://api.anthropic.com'+target,headers,0,True),
                ('GET',target,[['Host','other.example']],0,True),('GET',target,headers*2,0,True),
                ('GET',target,[],0,True),('GET',target,headers,1,True),
            ]: self.assertEqual(endpoint_family(method,path,head,size,enabled),'unscripted')
        self.assertEqual(endpoint_family('GET','/unknown',headers,0,True),'unscripted')
        self.assertEqual(endpoint_family('POST','/v1/messages?beta=true',headers,2,True),'inference')

    def test_inference_selection_preserves_side_request_ordinals_and_cardinality(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); attempts=[]
            for ordinal,family in enumerate(['settings','inference','policy-limits','inference']):
                target={'settings':'/api/claude_code/settings','policy-limits':'/api/claude_code/policy_limits','inference':'/v1/messages?beta=true'}[family]
                request={'ordinal':ordinal,'method':'POST' if family=='inference' else 'GET','target':target,'version':'HTTP/1.1','headers':[['Host','api.anthropic.com']],'endpoint_family':family}
                (root/f'request-{ordinal}.json').write_text(json.dumps(request))
                (root/f'request-{ordinal}.body').write_bytes(b'{}' if family=='inference' else b'')
                attempts.append({**request,'lane':'native','request_complete':True,'response_complete':True,'response_status':200 if family=='inference' else 404})
            selected=select_inference_requests(root,list(reversed(attempts)),'native',4,2)
            self.assertEqual([row['ordinal'] for row in selected],[1,3])
            for rows,count,expected in [(attempts,3,2),(attempts,5,2),(attempts,4,1),(attempts[:-1],4,2),(attempts+[attempts[0]],5,2),([{**attempts[0],'response_status':200},*attempts[1:]],4,2),([{**attempts[0],'response_complete':False},*attempts[1:]],4,2),([{**attempts[0],'endpoint_family':'inference'},*attempts[1:]],4,2)]:
                with self.assertRaises(ValueError): select_inference_requests(root,rows,'native',count,expected)
            original=(root/'request-0.json').read_text()
            for change in [{'ordinal':1},{'headers':[['Host','other.example']]},{'target':'/unknown'}]:
                (root/'request-0.json').write_text(json.dumps({**json.loads(original),**change}))
                with self.assertRaises(ValueError): select_inference_requests(root,attempts,'native',4,2)
            (root/'request-0.json').write_text(original); (root/'request-0.body').write_bytes(b'unexpected')
            with self.assertRaises(ValueError): select_inference_requests(root,attempts,'native',4,2)

    def test_native_certificate_cause_does_not_certify_tls_capture(self):
        for suffix in ['untrusted','wrong-host']:
            message={'type':'assistant','is_api_error_message':True,'error':'server_error'}
            if suffix=='untrusted': message['api_error']='tls_untrusted_ca'
            else: message['message']={'content':[{'type':'text','text':'API Error: Unable to connect to API: SSL certificate hostname mismatch'}]}
            values=[message,{'type':'result','is_error':True}]
            native={'lane':'native','state':'handshake-failed','failure_class':'SSLEOFError','ssl_reason':'UNEXPECTED_EOF_WHILE_READING'}
            production={**native,'lane':'production','failure_class':'SSLError','ssl_reason':'TLSV1_ALERT_UNKNOWN_CA' if suffix=='untrusted' else 'SSLV3_ALERT_BAD_CERTIFICATE'}
            self.assertTrue(origin_certificate_rejections('custom-ca-'+suffix,[native,production],{'send_error':'TLS'},values)['observed'])
            ingress={'connections':[{**entry,'state':'failed','carrier':'https-connect','client_to_origin_bytes':0,'origin_to_client_bytes':0} for entry in [native,production]],'errors':[]}
            self.assertTrue(proxy_certificate_rejections('proxy-https-'+suffix,ingress,[],{'send_error':'TLS'},values)['observed'])
            for changed in [[],values[:1],[{**message,'is_api_error_message':False},values[-1]],[*values,{'type':'result','is_error':False}]]:
                self.assertFalse(origin_certificate_rejections('custom-ca-'+suffix,[native,production],{'send_error':'TLS'},changed)['observed'])
                self.assertFalse(proxy_certificate_rejections('proxy-https-'+suffix,ingress,[],{'send_error':'TLS'},changed)['observed'])
            self.assertFalse(origin_certificate_rejections('mtls-missing',[native,production],{'send_error':'TLS'},values)['observed'])
            self.assertFalse(proxy_certificate_rejections('proxy-https-'+suffix,ingress,[{'state':'handshake-started'}],{'send_error':'TLS'},values)['observed'])
            changed={**ingress,'connections':[ingress['connections'][0],{**ingress['connections'][1],'ssl_reason':'SSLV3_ALERT_BAD_CERTIFICATE' if suffix=='untrusted' else 'TLSV1_ALERT_UNKNOWN_CA'}]}
            self.assertFalse(proxy_certificate_rejections('proxy-https-'+suffix,changed,[],{'send_error':'TLS'},values)['observed'])
            self.assertFalse(capture_complete([{'error':'ConnectionResetError','drained_to_eof':False}]))

    def test_ingress_drains_but_never_passes_failed_forwarding(self):
        routes=load('oracle_route_drain_regression',str(Path(__file__).resolve().parents[1]/'anthropic_transport_cases.py'))
        class Socket:
            def __init__(self,chunks,fail=False): self.chunks=list(chunks); self.sent=bytearray(); self.fail=fail; self.shutdowns=[]
            def recv(self,size):
                chunk=self.chunks.pop(0)
                if isinstance(chunk,Exception): raise chunk
                return chunk
            def sendall(self,data):
                if self.fail: self.sent.extend(data[:1]); raise BrokenPipeError('synthetic partial send')
                self.sent.extend(data)
            def shutdown(self,how): self.shutdowns.append(how)
        class TLS(Socket):
            def pending(self): return 0
            def shutdown(self,how): raise AssertionError('TCP shutdown destroys live outer TLS state')
        for mode in ['complete','forward-failed','read-failed','forced']:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temporary:
                root=Path(temporary); (root/'native').mkdir()
                ingress=routes._Ingress.__new__(routes._Ingress)
                ingress.peer=SimpleNamespace(directory=root); ingress.lock=threading.Lock(); ingress.force_stop=threading.Event()
                row={'lane':'native','ingress_ordinal':1,'client_eof':False,'origin_eof':False,'client_to_origin_bytes':0,'origin_to_client_bytes':0}
                client=TLS([ConnectionResetError('synthetic reset')] if mode=='read-failed' else [b'client',b''],mode=='forward-failed')
                origin=Socket([b'tail1',b'tail2',b''])
                if mode=='forced': ingress.force_stop.set()
                with patch.object(routes.ssl,'SSLSocket',TLS), patch.object(routes.select,'select',side_effect=lambda readers,*args:(list(readers),[],[])):
                    ingress._relay(client,origin,row,b'coalesced')
                if mode=='complete':
                    self.assertEqual(row['state'],'drained'); self.assertTrue(row['drained_to_eof'])
                    self.assertEqual(bytes(client.sent),b'tail1tail2'); self.assertEqual(bytes(origin.sent),b'coalescedclient')
                elif mode=='forward-failed':
                    self.assertEqual(row['state'],'failed'); self.assertTrue(row['drained_to_eof'])
                    self.assertEqual(row['origin_to_client_bytes'],0); self.assertEqual(row['received_bytes']['origin_to_client'],10)
                    self.assertEqual((root/'native'/row['unconfirmed_files']['origin_to_client']).read_bytes(),b'tail1tail2')
                    self.assertEqual(len(row['forward_errors']),1)
                elif mode=='read-failed':
                    self.assertEqual(row['state'],'failed'); self.assertFalse(row['drained_to_eof'])
                    self.assertTrue(row['origin_eof']); self.assertFalse(row['client_eof']); self.assertEqual(len(row['read_errors']),1)
                else:
                    self.assertEqual(row['state'],'forced-stop'); self.assertFalse(row['drained_to_eof'])
                    self.assertEqual((root/'native'/row['unconfirmed_files']['client_to_origin']).read_bytes(),b'coalesced')
                self.assertEqual(client.shutdowns,[])
                row['unconfirmed_bytes']={'origin_to_client':8*1024*1024}
                with self.assertRaises(ValueError): ingress._unconfirmed(row,'origin_to_client',b'x')
                with patch.object(Path,'open',side_effect=OSError('synthetic evidence failure')):
                    with self.assertRaises(OSError): ingress._unconfirmed(row,'client_to_origin',b'x')

    def test_capture_pipe_caps_storage_and_kills_overflow_without_target_limits(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); env={'HOME':temporary,'PATH':'/usr/bin:/bin'}
            for overflow in [False,True]:
                target=root/('large-target-'+str(overflow)); output=root/('captured-'+str(overflow))
                script='import os,sys,time; open(sys.argv[1],"wb").write(b"x"*int(sys.argv[2])); os.write(1,b"x"*int(sys.argv[3])); time.sleep(20 if sys.argv[4]=="True" else 0)'
                process=subprocess.Popen([sys.executable,'-I','-c',script,str(target),str(LIMIT+1),str(LIMIT+1 if overflow else 2),str(overflow)],env=env,cwd=temporary,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,start_new_session=True)
                failures=[]
                try:
                    retain_pipe(process.stdout,output,process,failures)
                    code=process.wait(timeout=5)
                finally:
                    if process.poll() is None: process.kill(); process.wait(timeout=5)
                self.assertEqual(target.stat().st_size,LIMIT+1)
                self.assertEqual(output.stat().st_size,LIMIT if overflow else 2)
                self.assertEqual(bool(failures),overflow)
                self.assertEqual(code,-9 if overflow else 0)

    def test_capture_pipe_completes_short_writes_or_fails_closed(self):
        payload=b'abcdefghijk'
        class Sink:
            def __init__(self,actions):
                self.actions=iter(actions); self.data=bytearray(); self.closed=False
            def __enter__(self): return self
            def __exit__(self,*args): self.closed=True
            def write(self,data):
                action=next(self.actions,2)
                if isinstance(action,Exception): raise action
                if action is None or action<=0: return action
                written=min(action,len(data)); self.data.extend(data[:written]); return written
        cases=[
            ('partial-complete',[1,2,1],len(payload),payload,False),
            ('partial-capped',[1,2,1],8,payload[:8],True),
            ('zero-progress',[2,0],len(payload),payload[:2],True),
            ('none-progress',[2,None],len(payload),payload[:2],True),
            ('negative-progress',[2,-1],len(payload),payload[:2],True),
            ('storage-error',[2,OSError('synthetic storage failure')],len(payload),payload[:2],True),
        ]
        for name,actions,limit,expected,failed in cases:
            with self.subTest(case=name):
                sink=Sink(actions); pipe=io.BytesIO(payload); failures=[]; process=object()
                with patch.object(Path,'open',return_value=sink) as opened, patch('peer.LIMIT',limit), patch('peer.kill_trace_group') as killed:
                    retain_pipe(pipe,Path('synthetic-capture'),process,failures)
                    opened.assert_called_once_with('xb',buffering=0)
                    if failed: killed.assert_called_once_with(process)
                    else: killed.assert_not_called()
                self.assertEqual(bytes(sink.data),expected)
                self.assertLessEqual(len(sink.data),limit)
                self.assertEqual(bool(failures),failed)
                self.assertTrue(pipe.closed)
                self.assertTrue(sink.closed)

    def test_artifact_index_retains_history_and_metadata_hashes_without_traversing_links(self):
        for variant in ['regular','file-symlink','directory-symlink','dangling-symlink','cycle','fifo','hardlink','root-symlink']:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                output=Path(temporary); raw=output/'private'; raw.mkdir(mode=0o700)
                directory=raw/'selected-native-branches--baseline'; directory.mkdir()
                sink=directory/'native-history'; sink.mkdir(mode=0o700)
                info=sink.stat(); write_tool_history(sink,scenarios=('ToolMutation',))
                capture=history_capture(directory,(info.st_dev,info.st_ino))
                metadata=directory/'managed.json'; metadata.write_text(json.dumps({'native_history_capture':capture}))
                expected={str(path.relative_to(output)):hashlib.sha256(path.read_bytes()).hexdigest() for path in raw.rglob('*') if path.is_file()}
                outside=output/'outside'; outside.mkdir(); (outside/'secret').write_bytes(b'not a campaign artifact')
                alias=raw/'unsafe'
                if variant=='file-symlink': alias.symlink_to(outside/'secret')
                elif variant=='directory-symlink': alias.symlink_to(outside)
                elif variant=='dangling-symlink': alias.symlink_to(outside/'missing')
                elif variant=='cycle': alias.symlink_to(raw)
                elif variant=='fifo': os.mkfifo(alias,0o600)
                elif variant=='hardlink': os.link(outside/'secret',alias)
                elif variant=='root-symlink': raw.rename(output/'original'); raw.symlink_to(output/'original')
                result=index_artifacts(raw,output)
                self.assertEqual(result['artifact_index']['status'],'complete' if variant=='regular' else 'failed')
                if variant=='regular': self.assertEqual(result['artifact_index']['findings'],[])
                else:
                    self.assertTrue(result['artifact_index']['findings'])
                    self.assertIn('private' if variant=='root-symlink' else 'private/unsafe',[finding['path'] for finding in result['artifact_index']['findings']])
                self.assertEqual(result['artifacts'],{} if variant=='root-symlink' else expected)
                self.assertEqual((outside/'secret').read_bytes(),b'not a campaign artifact')
                self.assertTrue(metadata.exists())

    def test_artifact_index_records_read_failure_and_replacement_without_false_completion(self):
        for variant in ['read-error','replaced-by-symlink']:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                output=Path(temporary); raw=output/'private'; raw.mkdir(mode=0o700)
                path=raw/'request-0.json'; path.write_bytes(b'exact raw failure body')
                external=output/'external'; external.write_bytes(b'must not be hashed')
                if variant=='read-error':
                    with patch('run.os.read',side_effect=OSError('synthetic artifact storage read failure')):
                        result=index_artifacts(raw,output)
                    self.assertEqual(path.read_bytes(),b'exact raw failure body')
                else:
                    real_open=os.open
                    def replace(name,flags,**kwargs):
                        if name=='request-0.json': path.unlink(); path.symlink_to(external)
                        return real_open(name,flags,**kwargs)
                    with patch('run.os.open',side_effect=replace): result=index_artifacts(raw,output)
                    self.assertTrue(path.is_symlink())
                self.assertEqual(result['artifact_index']['status'],'failed')
                self.assertEqual(result['artifacts'],{})
                self.assertIn('private/request-0.json',[finding['path'] for finding in result['artifact_index']['findings']])

    def test_history_capture_retains_exact_raw_bytes_and_aggregate_budget(self):
        for size in [0,HISTORY_BODY_LIMIT//2]:
            with self.subTest(bytes_per_case=size), tempfile.TemporaryDirectory() as temporary:
                directory=Path(temporary); root=directory/'native-history'; root.mkdir(mode=0o700)
                info=root.stat(); identity=(info.st_dev,info.st_ino)
                bodies=[b'\xff'+b' '* (size-1) if size else b'',b'',b'',b'',b'']
                write_tool_history(root,bodies=bodies)
                for scenario in ['ToolMutation','ToolMutationSupported']:
                    manifest_path=root/scenario/'manifest.json'
                    with manifest_path.open('ab') as output:
                        output.write(b' '*(HISTORY_MANIFEST_LIMIT-manifest_path.stat().st_size))
                result=history_capture(directory,identity)
                self.assertEqual(result['status'],'complete'); self.assertTrue(result['diagnostic_only'])
                self.assertEqual(result['total_bytes'],size*2); self.assertEqual(result['findings'],[])
                for case in result['cases']:
                    self.assertEqual(case['status'],'complete')
                    self.assertEqual(len(case['requests']),5)
                    for row,body in zip(case['requests'],bodies):
                        self.assertEqual((directory/row['path']).read_bytes(),body)
                        self.assertEqual(row['sha256'],hashlib.sha256(body).hexdigest())
                    manifest=case['manifest']
                    self.assertEqual(hashlib.sha256((directory/manifest['path']).read_bytes()).hexdigest(),manifest['sha256'])

    def test_history_capture_rejects_untrusted_manifests_files_and_stale_roots(self):
        variants=['schema','boolean-schema','scenario','unknown-key','missing-key','not-object','not-json','duplicate-key',
                  'four-requests','six-requests','reordered','boolean-index','boolean-bytes','negative-bytes','boolean-total',
                  'negative-total','wrong-total','overflow-total','overflow-file','aggregate-overflow','uppercase-hash','wrong-hash','wrong-size',
                  'absolute-path','traversal','nested-path','extra-request-key','manifest-overflow','missing-manifest',
                  'missing-body','stale-body','stale-case','root-symlink','case-symlink','body-symlink','manifest-symlink',
                  'body-hardlink','body-fifo','public-body','public-case','public-root','replaced-root']
        for variant in variants:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                directory=Path(temporary); root=directory/'native-history'; root.mkdir(mode=0o700)
                info=root.stat(); identity=(info.st_dev,info.st_ino)
                write_tool_history(root)
                case=root/'ToolMutation'; path=case/'manifest.json'
                manifest=json.loads(path.read_bytes()); request=manifest['requests'][0]
                if variant=='schema': manifest['schema']=2
                elif variant=='boolean-schema': manifest['schema']=True
                elif variant=='scenario': manifest['scenario']='ToolMutationSupported'
                elif variant=='unknown-key': manifest['stale']=True
                elif variant=='missing-key': del manifest['schema']
                elif variant=='not-object': manifest=[]
                elif variant=='four-requests': manifest['requests'].pop()
                elif variant=='six-requests': manifest['requests'].append(dict(request))
                elif variant=='reordered': manifest['requests'].reverse()
                elif variant=='boolean-index': request['index']=False
                elif variant=='boolean-bytes': request['bytes']=True
                elif variant=='negative-bytes': request['bytes']=-1
                elif variant=='boolean-total': manifest['total_bytes']=True
                elif variant=='negative-total': manifest['total_bytes']=-1
                elif variant=='wrong-total': manifest['total_bytes']+=1
                elif variant=='overflow-total': manifest['total_bytes']=HISTORY_BODY_LIMIT+1
                elif variant=='uppercase-hash': request['sha256']='A'*64
                elif variant=='wrong-hash': request['sha256']='0'*64
                elif variant=='wrong-size': request['bytes']-=1
                elif variant=='absolute-path': request['path']=str(case/'request-0.json')
                elif variant=='traversal': request['path']='../ToolMutation/request-0.json'
                elif variant=='nested-path': request['path']='nested/request-0.json'
                elif variant=='extra-request-key': request['unselected']=0
                path.write_text(json.dumps(manifest))
                if variant=='not-json': path.write_bytes(b'{')
                elif variant=='duplicate-key': path.write_text(path.read_text().replace('"schema": 1','"schema": 1, "schema": 1'))
                elif variant=='manifest-overflow': path.write_bytes(b' '*(HISTORY_MANIFEST_LIMIT+1))
                elif variant=='missing-manifest': path.unlink()
                elif variant=='missing-body': (case/'request-4.json').unlink()
                elif variant=='stale-body': (case/'request-5.json').write_bytes(b'stale')
                elif variant=='stale-case': (root/'Unselected').mkdir()
                elif variant in ['root-symlink','case-symlink','body-symlink','manifest-symlink']:
                    target={'root-symlink':root,'case-symlink':case,'body-symlink':case/'request-0.json','manifest-symlink':path}[variant]
                    moved=directory/'original'; target.rename(moved); target.symlink_to(moved)
                elif variant=='body-hardlink': os.link(case/'request-0.json',directory/'alias')
                elif variant=='body-fifo':
                    (case/'request-0.json').unlink(); os.mkfifo(case/'request-0.json',0o600)
                elif variant=='public-body': (case/'request-0.json').chmod(0o644)
                elif variant=='public-case': case.chmod(0o755)
                elif variant=='public-root': root.chmod(0o755)
                elif variant=='replaced-root':
                    root.rename(directory/'old'); root.mkdir(mode=0o700); write_tool_history(root)
                elif variant=='overflow-file':
                    with (case/'request-0.json').open('r+b') as output: output.truncate(HISTORY_BODY_LIMIT+1)
                elif variant=='aggregate-overflow':
                    # Neither manifest individually exceeds8MiB; the second case
                    # takes their actual combined bodies one byte beyond the cap.
                    for scenario,size in [('ToolMutation',HISTORY_BODY_LIMIT//2),('ToolMutationSupported',HISTORY_BODY_LIMIT//2+1)]:
                        manifest_path=root/scenario/'manifest.json'; row=json.loads(manifest_path.read_bytes())
                        body=b'x'*size; (root/scenario/'request-0.json').write_bytes(body)
                        row['requests'][0].update(bytes=size,sha256=hashlib.sha256(body).hexdigest())
                        # Empty the remaining bodies so the overflow is exactly one byte.
                        for request in row['requests'][1:]:
                            (root/scenario/request['path']).write_bytes(b'')
                            request.update(bytes=0,sha256=hashlib.sha256(b'').hexdigest())
                        row['total_bytes']=size; manifest_path.write_text(json.dumps(row))
                result=history_capture(directory,identity)
                self.assertEqual(result['status'],'invalid'); self.assertTrue(result['findings'])
                # Even malformed/partial artifacts remain in place for private diagnosis.
                self.assertTrue(root.exists()); self.assertTrue((root/'ToolMutationSupported/manifest.json').exists())

    def test_managed_native_history_rejects_existing_sink_before_execution(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory=Path(temporary); sink=directory/'native-history'; sink.mkdir(mode=0o700)
            write_tool_history(sink,scenarios=('ToolMutation',))
            before=(sink/'ToolMutation/request-0.json').read_bytes()
            identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp',
                      'sdk':'/managed-runtime/selected/sdk','bridge':'/managed-bridge/selected-bridge'}
            with patch('managed.Path',return_value=directory/'home'), patch('managed.environment',return_value={}), patch('managed.invocations') as executions:
                def unexpected(*args,**kwargs): self.fail('a stale sink must fail before the traced command')
                with self.assertRaises(FileExistsError): managed_run(directory,unexpected,identity,branches=True)
                executions.assert_not_called()
            self.assertEqual((sink/'ToolMutation/request-0.json').read_bytes(),before)

    def test_managed_capture_exception_retains_failed_receipt_and_partial_raw_evidence(self):
        identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp',
                  'sdk':'/managed-runtime/selected/sdk/node_modules/@oh-my-pi/pi-coding-agent','bridge':'/managed-bridge/selected-bridge','binary_sha256':'a'*64}
        for variant in ['complete','partial','missing-body','bad-hash','replaced-root','read-error']:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                directory=Path(temporary)
                original=RuntimeError('incomplete bounded process capture: capture-drain-deadline')
                def capture(command,env,output,timeout):
                    sink=Path(env['NOLI_PARITY_HISTORY_CAPTURE_DIR'])
                    write_tool_history(sink,scenarios=('ToolMutation','ToolMutationSupported') if variant=='complete' else ('ToolMutation',))
                    if variant=='missing-body': (sink/'ToolMutation/request-4.json').unlink()
                    if variant=='bad-hash': (sink/'ToolMutation/request-4.json').write_bytes(b'wrong raw body')
                    if variant=='replaced-root':
                        sink.rename(directory/'retained-history'); sink.mkdir(mode=0o700)
                    (output/'stdout').write_bytes(b'partial native output\n')
                    (output/'network.trace.gz').write_bytes(b'incomplete trace storage')
                    raise original
                with patch('managed.Path',return_value=directory/'home'):
                    if variant=='read-error':
                        with patch('managed.os.read',side_effect=OSError('synthetic history read failure')):
                            with self.assertRaises(RuntimeError) as caught: managed_run(directory,capture,identity,branches=True)
                    else:
                        with self.assertRaises(RuntimeError) as caught: managed_run(directory,capture,identity,branches=True)
                self.assertIs(caught.exception,original)
                receipt_path=directory/'managed.json'; receipt=json.loads(receipt_path.read_text())
                self.assertEqual(receipt_path.stat().st_mode & 0o777,0o600)
                self.assertTrue(receipt['diagnostic_only']); self.assertEqual(receipt['status'],'failed')
                self.assertEqual(receipt['failure']['phase'],'capture')
                self.assertEqual(receipt['failure']['class'],'RuntimeError')
                self.assertEqual(receipt['failure']['cause'],str(original))
                self.assertNotIn('observation',receipt)
                for key in ['exit_code','runtime_records','usage_records','egress','success_token','one_test_executed']:
                    self.assertNotIn(key,receipt)
                history=receipt['native_history_capture']
                self.assertEqual(history['status'],variant if variant in ['complete','partial'] else 'invalid')
                self.assertTrue(history['diagnostic_only'])
                raw_root=directory/('retained-history' if variant=='replaced-root' else 'native-history')
                body=raw_root/'ToolMutation/request-0.json'
                self.assertEqual(body.read_bytes(),b' {"raw": "\\u0061", "request": 0}\n')
                if variant in ['complete','partial']:
                    self.assertEqual(len(history['cases'][0]['requests']),5)
                    self.assertEqual(history['cases'][0]['requests'][0]['sha256'],hashlib.sha256(body.read_bytes()).hexdigest())
                else: self.assertTrue(history['findings'])
                self.assertEqual((directory/'stdout').read_bytes(),b'partial native output\n')
                self.assertEqual((directory/'network.trace.gz').read_bytes(),b'incomplete trace storage')

    def test_managed_root_snapshot_error_retains_failed_diagnostic_without_a_command_result(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory=Path(temporary)
            identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp',
                      'sdk':'/managed-runtime/selected/sdk/node_modules/@oh-my-pi/pi-coding-agent','bridge':'/managed-bridge/selected-bridge','binary_sha256':'a'*64}
            original=OSError('history root identity snapshot failed'); real_lstat=Path.lstat
            def snapshot(path,*args,**kwargs):
                if path==directory/'native-history': raise original
                return real_lstat(path,*args,**kwargs)
            def unexpected(*args,**kwargs): self.fail('root snapshot failure must not launch the command')
            with patch('managed.Path',return_value=directory/'home'), patch.object(Path,'lstat',snapshot):
                with self.assertRaises(OSError) as caught: managed_run(directory,unexpected,identity,branches=True)
            self.assertIs(caught.exception,original)
            receipt=json.loads((directory/'managed.json').read_text())
            self.assertEqual(receipt['status'],'failed'); self.assertTrue(receipt['diagnostic_only'])
            self.assertEqual(receipt['failure']['phase'],'history-root')
            self.assertEqual(receipt['failure']['cause'],str(original))
            self.assertNotIn('observation',receipt)
            self.assertEqual(receipt['native_history_capture']['status'],'invalid')
            self.assertEqual(list((directory/'native-history').iterdir()),[])

    def test_managed_receipt_storage_loss_preserves_original_capture_error_and_raw_files(self):
        identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp',
                  'sdk':'/managed-runtime/selected/sdk/node_modules/@oh-my-pi/pi-coding-agent','bridge':'/managed-bridge/selected-bridge','binary_sha256':'a'*64}
        for variant in ['directory','symlink']:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                directory=Path(temporary); external=directory/'do-not-overwrite'; external.write_bytes(b'untouched')
                original=RuntimeError('incomplete bounded process capture: stdout:OSError')
                def capture(command,env,output,timeout):
                    write_tool_history(Path(env['NOLI_PARITY_HISTORY_CAPTURE_DIR']),scenarios=('ToolMutation',))
                    receipt=output/'managed.json'
                    if variant=='directory': receipt.mkdir()
                    else: receipt.symlink_to(external)
                    raise original
                with patch('managed.Path',return_value=directory/'home'):
                    with self.assertRaises(RuntimeError) as caught: managed_run(directory,capture,identity,branches=True)
                self.assertIs(caught.exception,original)
                self.assertTrue(any('FileExistsError' in note for note in caught.exception.__notes__))
                self.assertEqual(external.read_bytes(),b'untouched')
                self.assertEqual((directory/'native-history/ToolMutation/request-0.json').read_bytes(),b' {"raw": "\\u0061", "request": 0}\n')
                self.assertEqual((directory/'managed.json').is_symlink(),variant=='symlink')

    def test_managed_interpretation_errors_retain_actual_failed_evidence_and_raise(self):
        identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp',
                  'sdk':'/managed-runtime/selected/sdk/node_modules/@oh-my-pi/pi-coding-agent','bridge':'/managed-bridge/selected-bridge','binary_sha256':'a'*64}
        pins={'binary_sha256':'a'*64,'package_tree_sha256':{'sdk':'b'*64},'bridge_tree_sha256':'c'*64,'bun_readiness_version':'1.4.3'}
        variants=[('runtime-null',AttributeError),('runtime-scenario-null',TypeError),
                  ('sessions-null',TypeError),
                  ('stdout-missing',FileNotFoundError),('trace-incomplete',ValueError),
                  ('audit-read-error',EOFError),('oversized-receipt',AttributeError)]
        for variant,error_class in variants:
            with self.subTest(case=variant), tempfile.TemporaryDirectory() as temporary:
                directory=Path(temporary); pin_file=directory/'pins.json'; pin_file.write_text(json.dumps(pins))
                record={'scenario':'ToolMutation','binary_sha256':pins['binary_sha256'],'packages_sha256':pins['package_tree_sha256'],
                        'bridge_sha256':pins['bridge_tree_sha256'],'runtime':{'bun':'1.4.3'},'native_sessions':['session'],
                        'allowed_origins':['http://127.0.0.1:4321'],'allowed_unix_paths':[],
                        'initial_model':'claude-sonnet-4-6','request_models':['claude-sonnet-4-6']*4+['claude-opus-4-6'],
                        'tool_controls_supported':False,'effort_controls_supported':False}
                records=[record,{**record,'scenario':'Compaction'}]
                usage=[{'scenario':row['scenario'],'attempts':5,'succeeded':5,'input':35,'output':10,'cache_read':15,'cache_write':0} for row in records]
                if variant in ['runtime-null','oversized-receipt']: record['runtime']=None
                if variant=='runtime-scenario-null': record['scenario']=None
                if variant=='sessions-null': record['native_sessions']=None
                if variant=='oversized-receipt': record['uninterpreted']='x'*(64*1024)
                def capture(command,env,output,timeout):
                    write_tool_history(Path(env['NOLI_PARITY_HISTORY_CAPTURE_DIR']),scenarios=('ToolMutation',))
                    if variant!='stdout-missing':
                        stdout='1 passed\nANTHROPIC_NATIVE_BRANCHES_OK\n'
                        stdout+=''.join('ANTHROPIC_NATIVE_BRANCH_RUNTIME '+json.dumps(row)+'\n' for row in records)
                        stdout+=''.join('ANTHROPIC_NATIVE_BRANCH_USAGE '+json.dumps(row)+'\n' for row in usage)
                        (output/'stdout').write_text(stdout)
                    trace='100 execve("'+identity['binary']+'", [], ["BUN_BE_BUN=1"]) = 0\n100 +++ exited with 0 +++\n'
                    if variant=='trace-incomplete': trace=trace.rstrip('\n')
                    (output/'network.trace.gz').write_bytes(gzip.compress(trace.encode()))
                    return {'exit_code':101}
                def read_invocations(trace,selected):
                    observed=invocations(trace,selected)
                    if variant=='audit-read-error': trace.write_bytes(trace.read_bytes()[:-4])
                    return observed
                with patch('managed.Path',side_effect=lambda value:pin_file if value=='/oracle/selected-runtime.json' else directory/'home'), patch('managed.invocations',side_effect=read_invocations):
                    with self.assertRaises(error_class) as caught: managed_run(directory,capture,identity,branches=True)
                self.assertEqual((directory/'native-history/ToolMutation/request-0.json').read_bytes(),b' {"raw": "\\u0061", "request": 0}\n')
                if variant=='oversized-receipt':
                    self.assertFalse((directory/'managed.json').exists())
                    self.assertTrue(any('ValueError' in note for note in caught.exception.__notes__))
                    self.assertIn('"runtime": null',(directory/'stdout').read_text())
                    continue
                receipt=json.loads((directory/'managed.json').read_text())
                self.assertTrue(receipt['diagnostic_only']); self.assertEqual(receipt['status'],'failed')
                self.assertEqual(receipt['failure']['phase'],'interpretation')
                self.assertEqual(receipt['failure']['class'],error_class.__name__)
                self.assertEqual(receipt['failure']['cause'],str(caught.exception))
                self.assertEqual(receipt['native_history_capture']['status'],'partial')
                self.assertEqual(len(receipt['native_history_capture']['cases'][0]['requests']),5)
                observed=receipt['observation']
                self.assertEqual(observed['exit_code'],101); self.assertEqual(observed['status'],'failed')
                self.assertNotIn('egress',observed)
                if variant=='runtime-null': self.assertIsNone(observed['runtime_records'][0]['runtime'])
                if variant=='runtime-scenario-null': self.assertIsNone(observed['runtime_records'][0]['scenario'])
                if variant=='sessions-null': self.assertIsNone(observed['runtime_records'][0]['native_sessions'])

    def test_managed_consumer_requires_all_nine_branches_and_preserves_egress_failures(self):
        # Synthetic producer records exercise the real consumer, not native parity.
        scenarios=['ToolMutation','ToolMutationSupported','Compaction','ContextOptouts','ContextPolicy','Overflow','Retry','Malformed','Warming']
        identity={'release':'selected','bridge_release':'selected-bridge','binary':'/managed-runtime/selected/omp','sdk':'/managed-runtime/selected/sdk/node_modules/@oh-my-pi/pi-coding-agent','bridge':'/managed-bridge/selected-bridge','binary_sha256':'a'*64}
        pins={'binary_sha256':'a'*64,'package_tree_sha256':{'sdk':'b'*64},'bridge_tree_sha256':'c'*64,'bun_readiness_version':'1.4.3'}
        records=[{'scenario':name,'binary_sha256':pins['binary_sha256'],'packages_sha256':pins['package_tree_sha256'],'bridge_sha256':pins['bridge_tree_sha256'],'runtime':{'bun':'1.4.3'},'native_sessions':['session'],'allowed_origins':['http://127.0.0.1:4321'],'allowed_unix_paths':[],
                  'initial_model':'claude-sonnet-4-6','request_models':['claude-sonnet-4-6'],'tool_controls_supported':False,'effort_controls_supported':False} for name in scenarios]
        records[0]['request_models']=['claude-sonnet-4-6']*4+['claude-opus-4-6']
        records[1].update(initial_model='claude-opus-5-5',request_models=['claude-opus-5-5']*4+['claude-opus-5'],tool_controls_supported=True,effort_controls_supported=True)
        usage=[{'scenario':name,'attempts':5 if name in scenarios[:2] else 1,'succeeded':5 if name in scenarios[:2] else 1,'input':35 if name in scenarios[:2] else 7,'output':10 if name in scenarios[:2] else 2,'cache_read':15 if name in scenarios[:2] else 3,'cache_write':0} for name in scenarios]
        variants=[('complete',records,usage),('reordered-complete',list(reversed(records)),list(reversed(usage)))]
        variants.append(('ToolMutationSupported-boundary-prefix-unbound-initial',[
            {**row,'initial_model':'claude-opus-5','request_models':['claude-opus-5']*4+['claude-opus-5-5']} if row['scenario']=='ToolMutationSupported' else row for row in records],usage))
        for index,name in enumerate(scenarios):
            variants.extend([
                (name+'-runtime-missing',[row for row in records if row['scenario']!=name],usage),
                (name+'-ledger-missing',records,[row for row in usage if row['scenario']!=name]),
                (name+'-runtime-duplicate',records+[records[index]],usage),
                (name+'-ledger-duplicate',records,usage+[usage[index]]),
                (name+'-runtime-unknown',[{**row,'scenario':'UnselectedBranch'} if row['scenario']==name else row for row in records],usage),
                (name+'-ledger-unknown',records,[{**row,'scenario':'UnselectedBranch'} if row['scenario']==name else row for row in usage]),
            ])
        for index,name in enumerate(scenarios[:2]):
            other=1-index
            for mutation,(field,value) in enumerate([
                ('initial_model',records[other]['initial_model']),
                ('request_models',records[other]['request_models']),
                ('request_models',records[index]['request_models'][:-1]),
                ('tool_controls_supported',not records[index]['tool_controls_supported']),
                ('effort_controls_supported',not records[index]['effort_controls_supported']),
            ]):
                variants.append((name+'-boundary-'+field+'-'+str(mutation),[{**row,field:value} if row['scenario']==name else row for row in records],usage))
        for field,value in [('initial_model',None),('request_models',None),('request_models',[]),('request_models',[False]),('tool_controls_supported',1),('effort_controls_supported',0)]:
            variants.append(('missing-model-evidence-'+field,[{**row,field:value} if row['scenario']=='Compaction' else row for row in records],usage))
        variants.extend([
            ('bad-usage',records,[{**usage[0],'input':False},*usage[1:]]),
            ('bad-attempts',records,[{**usage[0],'succeeded':6},*usage[1:]]),
            ('model-ledger-count',records,[{**usage[0],'attempts':6},*usage[1:]]),
            ('changed-binary',[{**records[0],'binary_sha256':'d'*64},*records[1:]],usage),
            ('changed-session',[{**records[0],'native_sessions':['one','two']},*records[1:]],usage),
            ('missing-endpoints',[{key:value for key,value in row.items() if key!='allowed_origins'} for row in records],usage),
            ('blocked-dns',records,usage),('missing-exec',records,usage),('nonzero-exit',records,usage),
            ('missing-history',records,usage),('partial-history',records,usage),('bad-history-hash',records,usage),
            ('panic-after-first-history',[],[]),('malformed-runtime-json',records,usage),('malformed-usage-json',records,usage),
            ('nonobject-runtime',records,usage),('nonobject-usage',records,usage),
            ('missing-terminal',records,usage),('unknown-operation',records,usage),
        ])
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); pin_file=root/'pins.json'; pin_file.write_text(json.dumps(pins))
            for index,(name,runtime_rows,ledger_rows) in enumerate(variants):
                with self.subTest(case=name):
                    directory=root/str(index); directory.mkdir()
                    def capture(command,env,output,timeout):
                        sink=Path(env['NOLI_PARITY_HISTORY_CAPTURE_DIR'])
                        self.assertEqual(sink.parent,output); self.assertEqual(list(sink.iterdir()),[])
                        self.assertEqual(sink.stat().st_mode & 0o777,0o700)
                        if name!='missing-history':
                            write_tool_history(sink,scenarios=('ToolMutation',) if name in ['partial-history','panic-after-first-history'] else ('ToolMutation','ToolMutationSupported'))
                        if name=='bad-history-hash':
                            path=sink/'ToolMutation/request-0.json'; body=path.read_bytes()
                            path.write_bytes(b'X'+body[1:])
                        text='100 execve("/managed-production", [], 0x0) = 0\n'
                        if name!='missing-exec': text+='100 execve("'+identity['binary']+'", [], ["BUN_BE_BUN=1"]) = 0\n'
                        if name=='blocked-dns': text+='100 connect(9<UDP:[11]>, {sa_family=AF_INET, sin_port=htons(53), sin_addr=inet_addr("192.0.2.53")}, 16) = -1 ENETUNREACH (Network is unreachable)\n'
                        if name=='unknown-operation': text+='100 ???() = ?\n'
                        if name!='missing-terminal': text+='100 +++ exited with 0 +++\n'
                        (output/'network.trace.gz').write_bytes(gzip.compress(text.encode()))
                        stdout='1 passed\nANTHROPIC_NATIVE_BRANCHES_OK\n'
                        stdout+=''.join('ANTHROPIC_NATIVE_BRANCH_RUNTIME '+json.dumps(row)+'\n' for row in runtime_rows)
                        stdout+=''.join('ANTHROPIC_NATIVE_BRANCH_USAGE '+json.dumps(row)+'\n' for row in ledger_rows)
                        if name=='malformed-runtime-json': stdout+='ANTHROPIC_NATIVE_BRANCH_RUNTIME {\n'
                        if name=='malformed-usage-json': stdout+='ANTHROPIC_NATIVE_BRANCH_USAGE {\n'
                        if name=='nonobject-runtime': stdout+='ANTHROPIC_NATIVE_BRANCH_RUNTIME []\n'
                        if name=='nonobject-usage': stdout+='ANTHROPIC_NATIVE_BRANCH_USAGE null\n'
                        if name=='panic-after-first-history': stdout='test result: FAILED. 0 passed; 1 failed\n'
                        (output/'stdout').write_text(stdout)
                        return {'exit_code':101 if name=='panic-after-first-history' else 1 if name=='nonzero-exit' else 0}
                    with patch('managed.Path',side_effect=lambda value:pin_file if value=='/oracle/selected-runtime.json' else directory/'home'):
                        observed=managed_run(directory,capture,identity,branches=True)
                    complete=name in ['complete','reordered-complete']
                    self.assertEqual(observed['status'],'composed-smoke-observed' if complete else 'failed')
                    self.assertEqual(json.loads((directory/'managed.json').read_text())['native_history_capture'],observed['native_history_capture'])
                    if name in ['partial-history','panic-after-first-history']:
                        self.assertEqual(observed['native_history_capture']['status'],'partial')
                        self.assertEqual(len(observed['native_history_capture']['cases'][0]['requests']),5)
                        self.assertTrue((directory/'native-history/ToolMutation/request-4.json').exists())
                    if name=='panic-after-first-history':
                        self.assertEqual(observed['exit_code'],101); self.assertEqual(observed['runtime_records'],[])
                        self.assertFalse(observed['success_token']); self.assertFalse(observed['egress']['passed'])
                    if name=='missing-history': self.assertEqual(observed['native_history_capture']['status'],'empty')
                    if name=='bad-history-hash': self.assertEqual(observed['native_history_capture']['status'],'invalid')
                    if name.startswith(('malformed-','nonobject-')):
                        self.assertTrue(any('invalid producer record' in finding for finding in observed['findings']))
                    if complete:
                        self.assertEqual(len(observed['runtime_records']),9); self.assertEqual(len(observed['usage_records']),9)
                        self.assertEqual(observed['findings'],[])
                    if any(marker in name for marker in ['-missing','-duplicate','-unknown']):
                        self.assertIn('all nine actual branch runtime and ledger records required',observed['findings'])
                    if '-boundary-' in name:
                        self.assertIn('native tool mutation scenario/model/capability boundary mismatch',observed['findings'])
                    if name=='model-ledger-count':
                        self.assertIn('native branch model evidence and ledger dispatch count differ',observed['findings'])
                    if name.startswith('missing-model-evidence-'):
                        finding='actual native branch control capability evidence missing or invalid' if name.endswith('controls_supported') else 'actual native branch model evidence missing or invalid'
                        self.assertIn(finding,observed['findings'])
                    if name in ['blocked-dns','missing-terminal','unknown-operation']:
                        self.assertFalse(observed['egress']['passed'])
                    if name=='blocked-dns': self.assertIn('unscripted or undecodable attempted destination',observed['egress']['issues'])

    def test_deleted_file_close_requires_observed_clean_thread_group_shutdown(self):
        prefix='100 execve("/synthetic-probe", [], 0x0) = 0\n100 clone(child_stack=NULL, flags=CLONE_FILES|CLONE_THREAD) = 101\n'
        race='101 close(7</tmp/session.json>(deleted) <unfinished ...>\n100 exit_group(0) = ?\n101 <... close resumed>) = ?\n'
        terminal='101 +++ exited with 0 +++\n100 +++ exited with 0 +++\n'
        text=prefix+race+terminal
        with tempfile.TemporaryDirectory() as temporary:
            trace=Path(temporary)/'trace'
            trace.write_text(text)
            observed=audit(trace,set(),'/synthetic-probe')
            self.assertTrue(observed['passed'])
            self.assertEqual(observed['shutdown_local_closes'][0]['outcome'],'unresolved')
            self.assertEqual(observed['shutdown_local_closes'][0]['fd'],7)
            changed=[
                text.replace('|CLONE_THREAD',''),text.replace('exit_group(0)','exit(0)'),
                text.replace('exit_group(0)','exit_group(1)'),text.replace('101 +++ exited with 0 +++','101 +++ killed by SIGKILL +++'),
                text.replace('100 +++ exited with 0 +++',''),text.replace('100 exit_group(0) = ?\n',''),
                text.replace('7</tmp/session.json>(deleted)','7'),text.replace('7</tmp/session.json>(deleted)','7<TCP:[127.0.0.1:9000->127.0.0.1:4321]>'),
                text.replace('<... close resumed>','<... write resumed>'),
                prefix+'100 socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) = 7<TCP:[11]>\n'+race+terminal,
                prefix+race+'101 write(1<pipe:[8]>, "x", 1) = 1\n'+terminal,
                prefix+'101 close(7</tmp/session.json>(deleted)) = ?\n100 exit_group(0) = ?\n'+terminal,
            ]
            for operation in ['write(7</tmp/session.json>, "x", 1', 'connect(7<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16', 'sendto(7<TCP:[11]>, "x", 1, 0, NULL, 0', 'sendmsg(7<TCP:[11]>, {msg_name=NULL}, 0', 'sendfile(7<TCP:[11]>, 8</tmp/file>, NULL, 1', 'splice(8</tmp/file>, NULL, 7<TCP:[11]>, NULL, 1, 0', 'dup(7</tmp/session.json>', 'close_range(0, ~0U, 0']:
                name=operation.split('(')[0]
                changed.append(prefix+f'101 {operation} <unfinished ...>\n100 exit_group(0) = ?\n101 <... {name} resumed>) = ?\n'+terminal)
            for value in changed:
                with self.subTest(trace=value):
                    trace.write_text(value)
                    self.assertFalse(audit(trace,{4321},'/synthetic-probe')['passed'])
            # Real direct-SDK traces contain an undecoded unfinished syscall at
            # group exit. Zero terminal statuses cannot recover its identity.
            for operation in ['???(', 'sendto(7<TCP:[11]>, "x", 1, 0, NULL, 0', 'close(7</tmp/session.json>(deleted)']:
                trace.write_text(prefix+'100 exit_group(0) = ?\n101 '+operation+' <unfinished ...>\n'+terminal)
                observed=audit(trace,{4321},'/synthetic-probe')
                self.assertFalse(observed['trace_complete'])
                self.assertFalse(observed['passed'])

    def test_zero_copy_transfers_audit_the_output_destination_and_lifecycle(self):
        prefix='100 execve("/synthetic-probe", [], 0x0) = 0\n100 socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) = 9<TCP:[11]>\n100 connect(9<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n'
        socket_fd='9<TCP:[127.0.0.1:9000->127.0.0.1:4321]>'
        calls=['sendfile(OUT, 8</tmp/file>, NULL, 1)', 'splice(8<pipe:[8]>, NULL, OUT, NULL, 1, 0)', 'tee(8<pipe:[8]>, OUT, 1, 0)', 'vmsplice(OUT, [{iov_base="x", iov_len=1}], 1, 0)', 'copy_file_range(8</tmp/file>, NULL, OUT, NULL, 1, 0)']
        with tempfile.TemporaryDirectory() as temporary:
            trace=Path(temporary)/'trace'
            for call in calls:
                for output,close,result,passed in [(socket_fd,'','1',True),('10</tmp/copy>','','1',True),('10</tmp/copy>(deleted)','','1',True),('10<pipe:[8]>','','1',True),('10','','1',False),(socket_fd.replace(':4321',':9999'),'','1',False),(socket_fd,'100 close('+socket_fd+') = 0\n','1',False),(socket_fd,'','?',False)]:
                    with self.subTest(call=call,output=output,close=close,result=result):
                        trace.write_text(prefix+close+'100 '+call.replace('OUT',output)+' = '+result+'\n100 +++ exited with 0 +++\n')
                        observed=audit(trace,{4321},'/synthetic-probe')
                        self.assertEqual(observed['passed'],passed,observed['issues'])
                        if passed and output==socket_fd: self.assertEqual(observed['destination_attempts'][-1]['fd'],9)

    def test_lossless_trace_exceeds_old_raw_cap_and_keeps_late_audit_and_exec(self):
        source='/managed-runtime/selected/sdk/node_modules/protobufjs/google/protobuf/type.json'
        target='/tmp/selected/sdk/node_modules/protobufjs/google/protobuf/type.json'
        copy=f'100 sendfile(14<{target}>, 13<{source}>, NULL, 2147479552) = 5470\n100 close(14<{target}>) = 0\n100 close(13<{source}>) = 0\n'.encode()
        prefix=b'100 execve("/synthetic-probe", [], 0x0) = 0\n'
        execution=b'100 execve("/managed-runtime/selected/omp", ["omp"], ["BUN_BE_BUN=1"]) = 0\n'
        bad=b'100 sendfile(9<TCP:[127.0.0.1:9000->192.0.2.1:443]>, 8</tmp/file>, NULL, 1) = 1\n'
        terminal=b'100 +++ exited with 0 +++\n'
        copies=copy*(LIMIT//len(copy)+1)
        identity={'binary':'/managed-runtime/selected/omp','sdk':'/managed-runtime/selected/sdk'}
        with tempfile.TemporaryDirectory() as temporary:
            for hostile in [False,True]:
                trace=Path(temporary)/('hostile.gz' if hostile else 'complete.gz')
                payload=prefix+copies+execution+(bad if hostile else b'')+terminal
                failures=[]
                with patch('peer.kill_trace_group') as killed:
                    retain_pipe(io.BytesIO(payload),trace,object(),failures,True)
                    killed.assert_not_called()
                self.assertEqual(failures,[])
                self.assertLessEqual(trace.stat().st_size,LIMIT)
                self.assertEqual(gzip.decompress(trace.read_bytes()),payload)
                observed=audit(trace,{4321},'/synthetic-probe')
                self.assertTrue(observed['trace_complete'])
                self.assertEqual(observed['passed'],not hostile)
                provenance=invocations(trace,identity)
                self.assertTrue(provenance['selected_elf_executed'])
                self.assertTrue(provenance['selected_bun_mode_executed'])
                if hostile: self.assertEqual(observed['destination_attempts'][-1]['syscall'],'sendfile')

    def test_compressed_capture_input_storage_and_finalization_boundaries(self):
        payload=b'100 close(7</tmp/file>) = 0\n'*100
        encoder=zlib.compressobj(wbits=31); packed=encoder.compress(payload)+encoder.flush()
        with tempfile.TemporaryDirectory() as temporary:
            for index,(input_limit,storage_limit,failed) in enumerate([(len(payload),len(packed),False),(len(payload)-1,len(packed),True),(len(payload),len(packed)-1,True)]):
                trace=Path(temporary)/f'{index}.gz'; failures=[]
                with patch('peer.TRACE_LIMIT',input_limit), patch('peer.LIMIT',storage_limit), patch('peer.kill_trace_group') as killed:
                    retain_pipe(io.BytesIO(payload),trace,object(),failures,True)
                    self.assertEqual(killed.called,failed)
                self.assertEqual(bool(failures),failed)
                self.assertLessEqual(trace.stat().st_size,storage_limit)
                if not failed: self.assertEqual(gzip.decompress(trace.read_bytes()),payload)
            trace=Path(temporary)/'incomplete.gz'
            for damaged in [packed[:-1],packed[:-8],packed[:-8]+b'\x00'*8]:
                trace.write_bytes(damaged)
                with self.assertRaises((EOFError,OSError,zlib.error)): list(trace_lines(trace))
            for name,limit in [('TRACE_LIMIT',len(payload)-1),('TRACE_LINE_LIMIT',8),('TRACE_RECORD_LIMIT',99)]:
                trace.write_bytes(packed)
                with patch('audit.'+name,limit), self.assertRaises(ValueError): list(trace_lines(trace))
            trace.write_bytes(gzip.compress(payload[:-1]))
            with self.assertRaises(ValueError): list(trace_lines(trace))

    def test_compressed_capture_short_writes_storage_errors_and_drain_fail_closed(self):
        payload=b'100 close(7</tmp/file>) = 0\n'*100
        class Sink:
            def __init__(self,fail): self.data=bytearray(); self.fail=fail
            def __enter__(self): return self
            def __exit__(self,*args): pass
            def write(self,data):
                if self.fail and len(self.data)>=10: raise OSError('synthetic finalization storage failure')
                size=min(3,len(data)); self.data.extend(data[:size]); return size
        for fail in [False,True]:
            sink=Sink(fail); failures=[]
            with patch.object(Path,'open',return_value=sink), patch('peer.kill_trace_group') as killed:
                retain_pipe(io.BytesIO(payload),Path('trace.gz'),object(),failures,True)
                self.assertEqual(killed.called,fail)
            self.assertEqual(bool(failures),fail)
            if not fail: self.assertEqual(gzip.decompress(sink.data),payload)
        class FailedPipe(io.BytesIO):
            def read1(self,size):
                if failure=='read': raise OSError('synthetic trace read failure')
                return super().read1(size)
            def close(self):
                super().close()
                if failure=='close': raise OSError('synthetic trace close failure')
        for failure in ['read','close']:
            with tempfile.TemporaryDirectory() as temporary:
                failures=[]; pipe=FailedPipe(payload)
                with patch('peer.kill_trace_group') as killed:
                    retain_pipe(pipe,Path(temporary)/'trace.gz',object(),failures,True)
                    killed.assert_called_once()
                self.assertTrue(failures)
                self.assertTrue(pipe.closed)
        with tempfile.TemporaryDirectory() as temporary:
            process=SimpleNamespace(stdin=io.BytesIO(),stdout=io.BytesIO(),stderr=io.BytesIO(),wait=lambda **kwargs:0,poll=lambda:0)
            reader=SimpleNamespace(join=lambda timeout:None,is_alive=lambda:True)
            with patch('peer.trace_process',return_value=(process,reader,[],[])), patch('peer.kill_trace_group') as killed:
                with self.assertRaisesRegex(RuntimeError,'capture-drain-deadline'): traced(['/synthetic-probe'],{},Path(temporary))
                killed.assert_called_once_with(process)

    def test_resumed_socketpair_and_exit_whitespace_preserve_lifecycle(self):
        with tempfile.TemporaryDirectory() as temporary:
            trace=Path(temporary)/'trace'
            text='100 execve("/synthetic-probe", [], 0x0) = 0\n100 socketpair(AF_UNIX, SOCK_STREAM|SOCK_CLOEXEC, 0,  <unfinished ...>\n100 <... socketpair resumed>[8<UNIX-STREAM:[10->11]>, 9<UNIX-STREAM:[11->10]>]) = 0\n100 sendmsg(8<UNIX-STREAM:[10->11]>, {msg_name=NULL}, 0) = 1\n100 exit_group(0 <unfinished ...>\n100 <... exit_group resumed>) = ?\n100 +++ exited with 0 +++\n'
            trace.write_text(text)
            self.assertTrue(audit(trace,{4321},'/synthetic-probe')['passed'])
            for changed in [text.replace('exit_group(0 ','exit_group(1 '),text.replace('8<UNIX-STREAM:[10->11]>, {msg_name','8<UNIX-STREAM:[20->21]>, {msg_name'),text.replace('+++ exited with 0 +++','')]:
                trace.write_text(changed)
                self.assertFalse(audit(trace,{4321},'/synthetic-probe')['passed'])

    def test_socketpair_failed_exec_child_writes_require_actual_lineage(self):
        # Actual Auto's NOEX writes already have this lineage. Authorization is
        # independent of payload/name and never excuses a separate denied connect.
        prefix='100 execve("/synthetic-probe", [], []) = 0\n'
        pair='100 socketpair(AF_UNIX, SOCK_SEQPACKET|SOCK_CLOEXEC, 0, [38<UNIX:[10->11]>, 39<UNIX:[11->10]>]) = 0\n'
        clone='100 clone(child_stack=NULL, flags=CLONE_CHILD_CLEARTID|CLONE_CHILD_SETTID|SIGCHLD) = 200\n'
        closes='100 close(39<UNIX:[11->10]>) = 0\n200 close(38<UNIX:[10->11]>) = 0\n'
        failed_exec='200 execve("/absent-program", [], []) = -1 ENOENT (No such file or directory)\n'
        write='200 write(39<UNIX:[11->10]>, "arbitrary", 9) = 9\n'
        terminal='200 exit_group(1) = ?\n200 +++ exited with 1 +++\n100 close(38<UNIX:[10->11]>) = 0\n100 +++ exited with 0 +++\n'
        body=pair+clone+closes+failed_exec
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'trace'
            for name,setup,send,passed in [
                ('observed-failed-exec',body,write,True),
                ('denied-exec',body.replace('ENOENT (No such file or directory)','EACCES (Permission denied)'),write,True),
                ('failed-write',body,write.replace(' = 9',' = -1 EPIPE (Broken pipe)'),True),
                ('missing-pair',body.replace(pair,''),write,False),
                ('shared-table-close',body.replace('flags=CLONE_CHILD_CLEARTID','flags=CLONE_FILES|CLONE_CHILD_CLEARTID'),write,False),
                ('successful-exec-cloexec',body.replace('-1 ENOENT (No such file or directory)','0'),write,False),
                ('child-close',body+'200 close(39<UNIX:[11->10]>) = 0\n',write,False),
                ('child-close-range',body+'200 close_range(39, 39, 0) = 0\n',write,False),
                ('reused-inode',body,write.replace('UNIX:[11->10]','UNIX:[21->20]'),False),
                ('unrelated-process',body,write.replace('200 write','201 write')+'201 +++ exited with 0 +++\n',False),
            ]:
                with self.subTest(case=name):
                    path.write_text(prefix+setup+send+terminal)
                    observed=audit(path,set(),'/synthetic-probe')
                    self.assertTrue(observed['trace_complete'])
                    self.assertEqual(observed['passed'],passed,observed['issues'])
                    self.assertEqual(len(observed['destination_attempts']),1)
                    self.assertFalse(observed['destination_attempts'][0]['explicit_destination'])
            denied='200 connect(40<UNIX-STREAM:[30]>, {sa_family=AF_UNIX, sun_path="/var/run/dbus/system_bus_socket"}, 34) = -1 ENOENT (No such file or directory)\n'
            for unknown in ['', '200 ???() = ?\n', '200 ???( <unfinished ...>\n']:
                with self.subTest(unknown=unknown):
                    path.write_text(prefix+body+write+denied+unknown+terminal)
                    observed=audit(path,set(),'/synthetic-probe')
                    self.assertFalse(observed['passed'])
                    self.assertEqual(observed['trace_complete'],not bool(unknown))
                    self.assertIn('unscripted or undecodable attempted destination',observed['issues'])
                    self.assertEqual([entry['explicit_destination'] for entry in observed['destination_attempts']],[False,True])
                    self.assertEqual(observed['destination_attempts'][1]['trace'],denied.split(' ',1)[1].rstrip('\n'))

    def test_resolver_classification_never_authorizes_other_destinations(self):
        nscd='100 socket(AF_UNIX, SOCK_STREAM|SOCK_CLOEXEC|SOCK_NONBLOCK, 0) = 9<UNIX-STREAM:[10]>\n100 connect(9<UNIX-STREAM:[10]>, {sa_family=AF_UNIX, sun_path="/var/run/nscd/socket"}, 110) = -1 ENOENT (No such file or directory)\n'
        udp='100 socket(AF_INET, SOCK_DGRAM|SOCK_CLOEXEC, IPPROTO_IP) = 9<UDP:[11]>\n100 connect(9<UDP:[11]>, {sa_family=AF_INET, sin_port=htons(0), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n'
        netlink='100 socket(AF_NETLINK, SOCK_RAW|SOCK_CLOEXEC, NETLINK_ROUTE) = 9<NETLINK:[12]>\n100 bind(9<NETLINK:[12]>, {sa_family=AF_NETLINK, nl_pid=0, nl_groups=00000000}, 12) = 0\n100 getsockname(9<NETLINK:[ROUTE:100]>, {sa_family=AF_NETLINK, nl_pid=100, nl_groups=00000000}, [12]) = 0\n100 sendto(9<NETLINK:[ROUTE:100]>, [{nlmsg_len=20, nlmsg_type=RTM_GETADDR, nlmsg_flags=NLM_F_REQUEST|NLM_F_DUMP, nlmsg_seq=1, nlmsg_pid=0}, {ifa_family=AF_UNSPEC, ...}], 20, 0, {sa_family=AF_NETLINK, nl_pid=0, nl_groups=00000000}, 12) = 20\n'
        with tempfile.TemporaryDirectory() as temporary:
            trace=Path(temporary)/'trace'
            def observe(text):
                trace.write_text('100 execve("/synthetic-probe", [], 0x0) = 0\n'+text+'100 +++ exited with 0 +++\n')
                return audit(trace,{4321},'/synthetic-probe')
            for text in [nscd,udp,netlink]:
                result=observe(text)
                self.assertTrue(result['passed'],result['issues'])
                self.assertTrue(result['destination_attempts'][0]['classification'])
            scripted='100 socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) = 9<TCP:[11]>\n100 connect(9<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n100 write(9<TCP:[127.0.0.1:9000->127.0.0.1:4321]>, "x", 1) = 1\n'
            self.assertTrue(observe(scripted)['passed'])
            ordinary='100 write(1<pipe:[8]>, "ordinary stdout", 15) = 15\n100 write(7</tmp/synthetic-file>, "data", 4) = 4\n'
            self.assertTrue(observe(ordinary)['passed'])
            supervisor='100 execve("/usr/local/bin/python3", [], 0x0) = 0\n100 close(5<pipe:[9]>) = 0\n'
            trace.write_text(supervisor+'100 execve("/synthetic-probe", [], 0x0) = 0\n'+ordinary+'100 +++ exited with 0 +++\n')
            self.assertTrue(audit(trace,{4321},'/synthetic-probe')['passed'])
            trace.write_text(supervisor+ordinary+'100 +++ exited with 0 +++\n')
            self.assertFalse(audit(trace,{4321},'/synthetic-probe')['passed'])
            for text in [
                nscd.replace('-1 ENOENT (No such file or directory)','0'),
                nscd.replace('ENOENT','EACCES'),nscd.replace('-1 ENOENT (No such file or directory)','?'),
                nscd.replace('/var/run/nscd/socket','/var/run/other/socket'),
                nscd.replace('connect(9<UNIX-STREAM:[10]>','connect(9<UNIX-STREAM:[99]>'),
                udp.replace('127.0.0.1','192.0.2.1'),udp.replace('htons(0)','htons(53)'),
                udp.replace('SOCK_DGRAM','SOCK_STREAM'),
                udp+'100 sendto(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, "x", 1, 0, NULL, 0) = -1 EINVAL\n',
                udp+'100 write(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, "x", 1) = -1 EINVAL\n',
                udp+'100 writev(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, [{iov_base="x", iov_len=1}], 1) = -1 EINVAL\n',
                udp+'100 sendmsg(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, {msg_name=NULL}, 0) = -1 EINVAL\n',
                udp+'100 sendmmsg(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, [{msg_hdr={msg_name=NULL}, msg_len=1}], 1, 0) = -1 EINVAL\n',
                udp+'100 dup(9<UDP:[11]>) = 10<UDP:[11]>\n100 write(10<UDP:[127.0.0.1:9000->127.0.0.1:0]>, "x", 1) = -1 EINVAL\n',
                udp+'100 clone(child_stack=NULL, flags=CLONE_FILES|SIGCHLD) = 101\n101 close(9<UDP:[11]>) = 0\n101 +++ exited with 0 +++\n100 write(9<UDP:[11]>, "x", 1) = -1 EBADF\n',
                scripted+'100 close(9<TCP:[127.0.0.1:9000->127.0.0.1:4321]>) = 0\n'+udp+'100 write(9<UDP:[127.0.0.1:9000->127.0.0.1:0]>, "x", 1) = -1 EINVAL\n',
                netlink.replace('RTM_GETADDR','RTM_NEWADDR'),netlink.replace('NETLINK_ROUTE','NETLINK_USERSOCK'),
                netlink.replace('nl_groups=00000000','nl_groups=00000001'),
                netlink.replace('sendto(9<NETLINK:[ROUTE:100]>','sendto(9<NETLINK:[ROUTE:101]>'),
                netlink.replace('NLM_F_REQUEST|NLM_F_DUMP','NLM_F_REQUEST|NLM_F_REPLACE'),
                netlink.replace('nlmsg_len=20','nlmsg_len=24'),netlink.replace('ifa_family=AF_UNSPEC','ifa_family=AF_INET'),
                netlink.replace('12) = 20','12) = 8'),netlink.replace('12) = 20','12) = ?'),
                netlink.replace('100 bind(9<NETLINK:[12]>, {sa_family=AF_NETLINK, nl_pid=0, nl_groups=00000000}, 12) = 0\n',''),
                netlink+'100 write(9<NETLINK:[ROUTE:100]>, "x", 1) = -1 EINVAL\n',
            ]:
                with self.subTest(trace=text): self.assertFalse(observe(text)['passed'])

    def test_private_hosts_policy_binds_exact_bytes_and_declared_hash(self):
        hosts=b'127.0.0.1 localhost api.anthropic.com\n::1 ip6-localhost ip6-loopback\n'
        files={'hosts':hosts,'nsswitch.conf':b'passwd: files\nhosts: files\n',
               'resolv.conf':b'# Synthetic offline profile: no upstream nameservers.\n'}
        def sha(data): return hashlib.sha256(data).hexdigest()
        selection={'hosts_sha256':sha(hosts),'resolv_conf_sha256':sha(files['resolv.conf'])}
        tools={'rootfs_files':{'/etc/nsswitch.conf':{'sha256':sha(files['nsswitch.conf'])}}}
        self.assertIsNone(validate_resolver_policy(files,selection,tools))
        for changed in [
            hosts.replace(b'::1 ip6-localhost',b'::1 localhost ip6-localhost'),
            hosts.replace(b'127.0.0.1',b'192.0.2.1'),
            hosts+b'127.0.0.1 unlisted.invalid\n',
            hosts.replace(b' api.anthropic.com',b''),
            hosts.rstrip(b'\n'),
        ]:
            # Even a matching declared hash must not admit another hosts policy.
            for expected in [selection,{**selection,'hosts_sha256':sha(changed)}]:
                with self.subTest(hosts=changed,expected=expected):
                    with self.assertRaisesRegex(ValueError,'hosts configuration'):
                        validate_resolver_policy({**files,'hosts':changed},expected,tools)
        with self.assertRaisesRegex(ValueError,'hosts configuration'):
            validate_resolver_policy(files,{**selection,'hosts_sha256':'0'*64},tools)
        with self.assertRaises(KeyError):
            validate_resolver_policy(files,{'resolv_conf_sha256':selection['resolv_conf_sha256']},tools)
        with self.assertRaisesRegex(ValueError,'resolver configuration'):
            validate_resolver_policy({**files,'resolv.conf':b'nameserver 127.0.0.1\n'},selection,tools)
        with self.assertRaisesRegex(ValueError,'NSS policy differs'):
            validate_resolver_policy({**files,'nsswitch.conf':files['nsswitch.conf']+b'# changed\n'},selection,tools)
        for nss in [b'hosts: files dns\n',b'hosts: files\nhosts: files\n',b'passwd: files\n']:
            with self.subTest(nss=nss):
                inventory={'rootfs_files':{'/etc/nsswitch.conf':{'sha256':sha(nss)}}}
                with self.assertRaisesRegex(ValueError,'hosts-only NSS'):
                    validate_resolver_policy({**files,'nsswitch.conf':nss},selection,inventory)

    def test_udp_address_selection_lifecycle_is_connect_only_for_both_protocol_spellings(self):
        # Model the retained selected-Bun trace, including -yy identity changes,
        # fcntl setup, getsockname, close and reuse of fd5 for the other family.
        # Consume gzip through audit(), not the classifier or source text alone.
        families=[
            ('AF_INET','UDP','127.0.0.1','192.0.2.1',16,
             '{sa_family=AF_INET, sin_port=htons(PORT), sin_addr=inet_addr("127.0.0.1")}',
             'UDP:[127.0.0.1:54921->127.0.0.1:0]'),
            ('AF_INET6','UDPv6','::1','2001:db8::1',28,
             '{sa_family=AF_INET6, sin6_port=htons(PORT), sin6_flowinfo=htonl(0), inet_pton(AF_INET6, "::1", &sin6_addr), sin6_scope_id=0}',
             'UDPv6:[[::1]:54921->[::1]:0]'),
        ]
        prefix='100 execve("/synthetic-probe", [], 0x0) = 0\n'
        terminal='100 +++ exited with 0 +++\n'
        with tempfile.TemporaryDirectory() as temporary:
            trace=Path(temporary)/'network.trace.gz'
            def observe(body,ending=terminal):
                trace.write_bytes(gzip.compress((prefix+body+ending).encode()))
                return audit(trace,set(),'/synthetic-probe')
            for protocol in ['IPPROTO_IP','IPPROTO_UDP']:
                lifecycles=[]
                for family,transport,loopback,external,size,address,connected in families:
                    identity=f'{transport}:[11]'
                    opened=f'100 socket({family}, SOCK_DGRAM, {protocol}) = 5<{identity}>\n'
                    setup=(f'100 fcntl(5<{identity}>, F_GETFL) = 0x2 (flags O_RDWR)\n'
                           f'100 fcntl(5<{identity}>, F_SETFL, O_RDWR|O_NONBLOCK) = 0\n'
                           f'100 fcntl(5<{identity}>, F_SETFD, FD_CLOEXEC) = 0\n')
                    connect=f'100 connect(5<{identity}>, {address.replace("PORT","0")}, {size}) = 0\n'
                    selected=f'100 getsockname(5<{connected}>, {address.replace("PORT","54921")}, [{size}]) = 0\n'
                    close=f'100 close(5<{connected}>) = 0\n'
                    body=opened+setup+connect+selected
                    lifecycles.append(body+close)
                    invalid={
                        'external':opened+setup+connect.replace(loopback,external)+selected+close,
                        'DNS-port':opened+setup+connect.replace('htons(0)','htons(53)')+selected+close,
                        'libc-service-port':opened+setup+connect.replace('htons(0)','htons(443)')+selected+close,
                        'arbitrary-port':opened+setup+connect.replace('htons(0)','htons(4321)')+selected+close,
                        'stream':(body+close).replace('SOCK_DGRAM','SOCK_STREAM'),
                        'other-protocol':(body+close).replace(protocol,'IPPROTO_TCP'),
                        'unknown-protocol':(body+close).replace(protocol,'0'),
                        'family-mismatch':opened.replace(family,'AF_UNIX')+setup+connect+selected+close,
                        'unknown-lineage':setup+connect+selected+close,
                        'reused-identity':opened+setup+connect.replace(identity,f'{transport}:[99]')+selected+close,
                        'opaque-identity':opened+setup+connect.replace(f'5<{identity}>','5')+selected+close,
                        'closed':opened+setup+f'100 close(5<{identity}>) = 0\n'+connect+selected+close,
                        'closed-range':opened+setup+'100 close_range(5, 5, 0) = 0\n'+connect+selected+close,
                        'exec-cloexec':opened+setup+'100 execve("/next", [], 0x0) = 0\n'+connect+selected+close,
                        'unrelated-process':opened+setup+connect.replace('100 connect','101 connect')+selected+close+'101 +++ exited with 0 +++\n',
                        'failed-connect':opened+setup+connect.replace(' = 0',' = -1 EINVAL (Invalid argument)')+selected+close,
                        'unresolved-connect':opened+setup+connect.replace(' = 0',' = ?')+selected+close,
                    }
                    for name,value in invalid.items():
                        with self.subTest(protocol=protocol,family=family,boundary=name):
                            result=observe(value)
                            self.assertFalse(result['passed'],result)
                            self.assertTrue(all('classification' not in entry for entry in result['destination_attempts']))
                    for ending in ['', '100 +++ exited with 1 +++\n']:
                        # Missing terminals are incomplete. A terminal inconsistent
                        # with an observed exit_group must not rescue the probe.
                        with self.subTest(protocol=protocol,family=family,ending=ending):
                            self.assertFalse(observe(body+close+'100 exit_group(0) = ?\n',ending)['passed'])
                    output=f'5<{connected}>'
                    payloads=[
                        f'write({output}, "x", 1)',
                        f'writev({output}, [{{iov_base="x", iov_len=1}}], 1)',
                        f'sendto({output}, "x", 1, 0, NULL, 0)',
                        f'sendto({output}, "x", 1, 0, {address.replace("PORT","0")}, {size})',
                        f'sendmsg({output}, {{msg_name=NULL}}, 0)',
                        f'sendmmsg({output}, [{{msg_hdr={{msg_name=NULL}}, msg_len=1}}], 1, 0)',
                        f'sendfile({output}, 8</tmp/file>, NULL, 1)',
                        f'splice(8<pipe:[8]>, NULL, {output}, NULL, 1, 0)',
                        f'tee(8<pipe:[8]>, {output}, 1, 0)',
                        f'vmsplice({output}, [{{iov_base="x", iov_len=1}}], 1, 0)',
                        f'copy_file_range(8</tmp/file>, NULL, {output}, NULL, 1, 0)',
                    ]
                    for call in payloads:
                        for outcome in ['1','-1 EINVAL (Invalid argument)']:
                            with self.subTest(protocol=protocol,family=family,payload=call,outcome=outcome):
                                result=observe(body+f'100 {call} = {outcome}\n'+close)
                                self.assertFalse(result['passed'],result)
                                self.assertNotIn('classification',result['destination_attempts'][-1])
                    for transition,fd in [
                        (f'100 dup(5<{connected}>) = 10<{connected}>\n','10'),
                        (close,'5'),
                        (close+f'100 socket({family}, SOCK_DGRAM, {protocol}) = 5<{transport}:[99]>\n','5'),
                    ]:
                        with self.subTest(protocol=protocol,family=family,transition=transition):
                            self.assertFalse(observe(body+transition+f'100 write({fd}<{connected}>, "x", 1) = -1 EINVAL\n')['passed'])
                result=observe(''.join(lifecycles)+'100 write(1<pipe:[8]>, "resolved", 8) = 8\n')
                self.assertTrue(result['trace_complete'])
                self.assertTrue(result['passed'],result['issues'])
                self.assertEqual(result['scripted_ports'],[])
                self.assertEqual([entry['classification'] for entry in result['destination_attempts']],
                                 ['loopback-UDP-port-zero-address-selection; no payload authorized']*2)

    def test_marker_absence_is_open_not_an_invented_checksum(self):
        body=b'{"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.309.b12; cc_entrypoint=sdk-cli;"}]}'
        result=native_checksum(body,None)
        self.assertEqual(result['status'],'unavailable-no-marker-in-native-window')
        self.assertFalse(result['marker_present_anywhere'])
        self.assertNotIn('observed',result)
        self.assertIn('open',result['qualification'])

    def test_certificate_rejection_does_not_certify_reset_capture(self):
        row={'trust':{'custom_ca_enabled':False},'complete_requests':{'native':0,'production':0},'native':{'exit_code':1},'connections':[{'lane':'native','termination':{'ssl_reason':'UNEXPECTED_EOF_WHILE_READING'}},{'lane':'production','termination':{'ssl_reason':'TLSV1_ALERT_UNKNOWN_CA'}}]}
        client={'type':'assistant','is_api_error_message':True,'api_error':'tls_untrusted_ca'}
        self.assertTrue(trust_rejection(row,{'native_error':True},{'send_error':'TLS error'},[client])['observed'])
        for record in [{**client,'api_error':'connection_error'},{**client,'is_api_error_message':False},{}]:
            self.assertFalse(trust_rejection(row,{'native_error':True},{'send_error':'TLS error'},[record])['observed'])
        self.assertFalse(capture_complete([{'error':'ConnectionResetError','drained_to_eof':False}]))

    def test_sanitized_adapter_egress_preserves_exact_accepted_frames(self):
        fixture=Path(__file__).resolve().parents[2]/'fixtures/anthropic-parity/response-scenarios.json'
        rows={row['id']:row for row in json.loads(fixture.read_text())['rows']}
        cases={'block-order-closed-or-missing':(1,'invalid_request_error'),'partial-output-retry-commit':(4,'overloaded_error'),'sse-error-vs-http-error':(0,'overloaded_error'),'sse-completion-json-error':(0,'invalid_request_error'),'sse-event-payload-disagreement':(0,'invalid_request_error'),'sse-message-stop-not-terminal':(0,'invalid_request_error'),'sse-unknown-name':(1,'api_error'),'sse-line-splits':(1,'api_error'),'sse-no-blank-eof':(0,'api_error')}
        for scenario,(accepted,error_type) in cases.items():
            with self.subTest(scenario=scenario):
                supplied=response_script(rows.get(scenario,{'id':scenario}))['body']
                separator=b'\r\n\r\n' if scenario=='sse-line-splits' else b'\n\n'
                prefix=separator.join(supplied.split(separator)[:accepted])+separator if accepted else b''
                terminal=b'event: error\ndata: '+json.dumps({'type':'error','error':{'type':error_type,'message':'Safe public failure'}}).encode()+b'\n\n'
                actual=prefix+terminal
                self.assertTrue(sanitized_forwarding(scenario,actual,supplied)['observed'])
                invalid=[prefix,actual+terminal,actual+b'event: message_stop\ndata: {}\n\n',actual+b'x',actual[:-1],prefix+terminal.replace(error_type.encode(),b'wrong_type'),supplied+terminal if supplied!=prefix else b'changed'+actual]
                invalid.append(prefix+terminal.replace(b'"type": "error"',b'"type": "other", "type": "error"',1))
                if prefix: invalid.extend([prefix[1:]+terminal,b'x'+prefix[1:]+terminal,terminal])
                if b'"message":"synthetic"' in supplied: invalid.append(prefix+terminal.replace(b'Safe public failure',b'synthetic'))
                for changed in invalid: self.assertFalse(sanitized_forwarding(scenario,changed,supplied)['observed'],changed)

    def test_native_message_boundaries_do_not_deduplicate_reused_ids(self):
        start={'type':'stream_event','event':{'type':'message_start','message':{'id':'same'}}}
        block={'type':'server_tool_use','id':'srv','name':'search','input':{'q':'x'}}
        assistant={'type':'assistant','message':{'id':'same','content':[block]}}
        groups,orphaned=native_message_groups([start,assistant,start,assistant])
        self.assertEqual(groups,[[block],[block]])
        self.assertFalse(orphaned)
        self.assertTrue(native_message_groups([assistant,start,assistant])[1])

    def test_cli_presentation_failure_does_not_erase_preserved_blocks(self):
        fixture=Path(__file__).resolve().parents[2]/'fixtures/anthropic-parity/response-scenarios.json'
        rows={row['id']:row for row in json.loads(fixture.read_text())['rows']}
        citation={'type':'char_location','cited_text':'fixture','document_index':0,'start_char_index':0,'end_char_index':1}
        for scenario in ['tool-json-server-blocks','citations-and-unknown-block']:
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as temporary:
                root=Path(temporary); (root/'production').mkdir(); (root/'native').mkdir()
                turns=2 if scenario=='tool-json-server-blocks' else 1
                content=[{'type':'server_tool_use','id':'srv','name':'search','input':{'q':'x'}}] if turns==2 else [{'type':'text','text':'fixture é','citations':[citation]},{'type':'future_block','opaque':None}]
                kind=content[-1]['type']; native=[]
                for _ in range(turns):
                    native.extend([{'type':'stream_event','event':{'type':'message_start','message':{'id':'reused'}}},{'type':'assistant','message':{'id':'reused','content':content}}])
                native.append({'type':'result','is_error':True,'subtype':'error_during_execution','num_turns':turns,'errors':[f'[ede_diagnostic] last_content_type={kind} stop_reason=end_turn'],'usage':{'input_tokens':7*turns,'output_tokens':turns}})
                usage={key:({'quality':'reported','value':value} if value is not None else {'quality':'unknown'}) for key,value in {'input':7,'output':1,'cache_read':None,'cache_write':None,'cache_write_5m':None,'cache_write_1h':None}.items()}
                production={'status':200,'events':[{'stop':'end_turn'}],'assembled':{'usage':usage},'native_response':{'content':content,'stop_reason':'end_turn'},'response_headers_unordered':[['x-parity-order',list(b'first')],['x-parity-order',list(b'second')],['x-parity-bytes',[255]]]}
                supplied=response_script(rows[scenario])['body']
                (root/'production/response-0.planned.body').write_bytes(supplied)
                (root/'production/response.raw').write_bytes(supplied)
                followup={'messages':[{'role':'user','content':[{'type':'text','text':'[Your previous response had no visible output. Please continue and produce a user-visible response.]'}]}]}
                (root/'native/request-1.body').write_text(json.dumps(followup))
                result=decide(scenario,native,production,root,1)
                self.assertEqual(result['findings'],[])
                self.assertTrue(result['unavailable'])
                self.assertFalse(result['whole_response_parity'])
                changed=[*native[:-1],{**native[-1],'is_error':False}]
                self.assertTrue(decide(scenario,changed,production,root,0)['findings'])
                changed=json.loads(json.dumps(native)); changed[1]['message']['content']=[]
                self.assertTrue(decide(scenario,changed,production,root,1)['findings'])
                (root/'production/response.raw').write_bytes(supplied[:-1])
                self.assertTrue(decide(scenario,native,production,root,1)['findings'])

    def test_preparation_stream_bounds_and_cleanup_command(self):
        # Local synthetic subprocesses only; no Docker/image/provider execution.
        limit=4*1024*1024
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); commands=[]
            env={'HOME':temporary,'PATH':'/usr/bin:/bin','LANG':'C.UTF-8'}
            def run(code,timeout=10):
                return prepare_image.bounded_command([sys.executable,'-I','-c',code],env,root,commands,timeout)
            self.assertEqual(len(run(f'import os; data=b"x"*65536\nfor fd in (1,2):\n for _ in range({limit//65536}): os.write(fd,data)')),limit)
            self.assertEqual(commands[-1]['retained_bytes'],{'stdout':limit,'stderr':limit})
            self.assertEqual(commands[-1]['exit_code'],0)
            for fd,stream in [(1,'stdout'),(2,'stderr')]:
                with self.subTest(stream=stream):
                    index=len(commands)
                    with self.assertRaisesRegex(RuntimeError,'output limit exceeded'):
                        run(f'import os,time; data=b"x"*65536\nfor _ in range({limit//65536+1}): os.write({fd},data)\ntime.sleep(60)')
                    row=commands[-1]
                    self.assertEqual(row['failure'],'output-limit')
                    self.assertEqual(row['overflow_stream'],stream)
                    self.assertEqual(row['retained_bytes'][stream],limit)
                    self.assertLess(row['exit_code'],0)
                    self.assertLessEqual(sum(row['retained_bytes'].values()),2*limit)
                    for name in ['stdout','stderr']:
                        self.assertEqual((root/f'{index}.{name}').stat().st_size,row['retained_bytes'][name])
                    self.assertEqual(run('print("cleanup-diagnostic")'),'cleanup-diagnostic\n')

    def test_preparation_timeout_and_nonzero_keep_bounded_diagnostics(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); commands=[]
            env={'HOME':temporary,'PATH':'/usr/bin:/bin','LANG':'C.UTF-8'}
            with self.assertRaises((TimeoutError,subprocess.TimeoutExpired)):
                prepare_image.bounded_command([sys.executable,'-I','-c','import time; time.sleep(60)'],env,root,commands,timeout=1)
            self.assertEqual(commands[-1]['failure'],'timeout')
            self.assertLess(commands[-1]['exit_code'],0)
            with self.assertRaisesRegex(RuntimeError,'command failed'):
                prepare_image.bounded_command([sys.executable,'-I','-c','import sys; print("failure detail",file=sys.stderr); sys.exit(7)'],env,root,commands)
            self.assertEqual(commands[-1]['exit_code'],7)
            self.assertEqual(commands[-1]['failure'],'exit-status')
            self.assertEqual((root/'1.stderr').read_text(),'failure detail\n')

    def test_python_inventory_rejects_duplicate_names_and_binds_pins(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary); licenses=root/'licenses'; licenses.mkdir()
            first=root/'first.dist-info'; first.mkdir()
            (first/'METADATA').write_text('Metadata-Version: 2.1\nName: Example_Package\nVersion: 1.0\nLicense: first-license\n')
            installed=importlib.metadata.PathDistribution(first)
            with patch('image_inventory.importlib.metadata.distributions',return_value=[installed]):
                closure,packages=python_inventory({'example-package':'1.0'},licenses)
                self.assertIs(packages['example-package'],closure['Example_Package'])
                self.assertEqual(packages['example-package']['license_metadata'],'first-license')
                self.assertFalse(packages['example-package']['file_manifest_available'])
                self.assertIsNone(packages['example-package']['license_expression'])
                with self.assertRaisesRegex(ValueError,'version mismatch'): python_inventory({'example-package':'2.0'},licenses)
                with self.assertRaisesRegex(ValueError,'package missing'): python_inventory({'missing':'1.0'},licenses)
            second=root/'second.dist-info'; second.mkdir()
            for name in ['Example_Package','example-package','example.package']:
                (second/'METADATA').write_text(f'Metadata-Version: 2.1\nName: {name}\nVersion: 2.0\nLicense: second-license\n')
                duplicate=importlib.metadata.PathDistribution(second)
                for distributions in [[installed,duplicate],[duplicate,installed]]:
                    with self.subTest(name=name,first=distributions[0].version), patch('image_inventory.importlib.metadata.distributions',return_value=distributions):
                        with self.assertRaisesRegex(ValueError,'duplicate Python distribution identity'):
                            python_inventory({'example-package':'1.0'},licenses)

    def test_blocks0_format_guard_rejects_both_lanes_ignoring_requested_level(self):
        # Synthetic decoder/gate regressions, not native execution or stage proof.
        payload=b'{"x":"'+b'abcd'*1024+b'"}\n'
        def view(level): return payload_view(gzip.compress(payload,compresslevel=level,mtime=0),[('content-encoding','gzip')])[0]
        ignored=view(6)
        for level in [1,9]:
            case={'mode':0,'level':level}; correct=view(level)
            self.assertTrue(runtime_xfl_guard(case,correct,correct)['observed'])
            self.assertTrue(gzip_header_agreement(ignored,ignored)['observed'])
            self.assertFalse(runtime_xfl_guard(case,ignored,ignored)['observed'])
            self.assertFalse(gzip_header_agreement(ignored,correct)['observed'])
            self.assertFalse(runtime_xfl_guard(case,correct,ignored)['observed'])
            prepared=runtime_xfl_guard({'mode':2,'level':level},ignored,ignored)
            self.assertFalse(prepared['applicable'])
            self.assertIsNone(prepared['observed'])

    def test_literal_member_and_deflate_only_agree_on_identical_padded_input(self):
        payload=b'{"x":"'+b'a'*4096+b'"}\n'
        left=gzip.compress(payload,compresslevel=0,mtime=0)
        compact=bytearray(gzip.compress(payload,compresslevel=9,mtime=0)); compact[:10]=left[:10]
        right=bytes(compact)
        _,_,a=payload_view(left,[('content-encoding','gzip')])
        _,_,b=payload_view(right,[('content-encoding','gzip')])
        exact=member_agreement(left,left,a,a)
        self.assertTrue(exact['agreement'])
        self.assertEqual(exact['status'],'equal')
        different=member_agreement(left,right,a,b)
        self.assertTrue(different['applicable'])
        self.assertFalse(different['deflate']['equal'])
        self.assertFalse(different['complete_member']['equal'])
        self.assertFalse(different['agreement'])
        self.assertEqual(different['status'],'mismatch')
        changed_header=bytearray(left); changed_header[4]^=1
        header_only=member_agreement(left,bytes(changed_header),a,a)
        self.assertTrue(header_only['deflate']['equal'])
        self.assertFalse(header_only['agreement'])
        self.assertEqual(header_only['status'],'mismatch')
        changed_padding=gzip.compress(payload+b' ',compresslevel=0,mtime=0)
        _,_,other=payload_view(changed_padding,[('content-encoding','gzip')])
        unavailable=member_agreement(left,changed_padding,a,other)
        self.assertFalse(unavailable['applicable'])
        self.assertFalse(unavailable['agreement'])
        self.assertEqual(unavailable['status'],'unavailable-inflated-inputs-differ')

    def test_fixed_gzip_header_disagreement_is_not_observed_agreement(self):
        # Synthetic parser controls, not native gzip-level execution evidence.
        wire=gzip.compress(b'{"x":1}\n',compresslevel=1,mtime=0)
        left,_,_=payload_view(wire,[('content-encoding','gzip')])
        self.assertTrue(gzip_header_agreement(left,left)['observed'])
        for index in [4,8,9]:
            mutated=bytearray(wire); mutated[index]^=1
            right,_,_=payload_view(bytes(mutated),[('content-encoding','gzip')])
            self.assertFalse(gzip_header_agreement(left,right)['observed'])
        identity,_,_=payload_view(b'{"x":1}',[])
        self.assertFalse(gzip_header_agreement(left,identity)['observed'])
        self.assertTrue(gzip_header_agreement(identity,identity)['observed'])
        self.assertTrue(LEVEL_BOUNDARY.startswith('unavailable:'))


    def test_gzip_member_padding_and_crc_are_decided(self):
        original='{ "x": "🧪é" }'.encode()
        padded=original+b'\n \t'
        wire=gzip.compress(padded,mtime=0)
        view,prefix,decoded=payload_view(wire,[('Content-Encoding',' gzip')])
        self.assertEqual(prefix,original)
        self.assertEqual(decoded,padded)
        self.assertEqual(view['padding_range'],[len(original),len(padded)])
        self.assertEqual(view['json_utf16_units'],units(original.decode()))
        self.assertEqual(view['gzip']['isize'],len(padded))
        self.assertIn('unavailable',view['gzip']['stage'])
        corrupt=bytearray(wire); corrupt[-8]^=1
        with self.assertRaises((ValueError,zlib.error)): payload_view(bytes(corrupt),[('content-encoding','gzip')])
        for invalid in [wire[:-1],wire+b'x',wire+wire,gzip.compress(original+b'\n\n',mtime=0),gzip.compress(original+b'\n'+b' '*257,mtime=0)]:
            with self.assertRaises((ValueError,zlib.error)): payload_view(invalid,[('content-encoding','gzip')])

    def test_gzip_padding_never_erases_json_whitespace(self):
        original=b'{ "text" : "space and \\n escaped" }'
        view,prefix,_=payload_view(gzip.compress(original+b'\n',mtime=0),[('content-encoding','gzip')])
        self.assertEqual(prefix,original)
        self.assertEqual(view['padding_bytes'],1)
        with self.assertRaises(ValueError): payload_view(original+b'\n',[])
        with self.assertRaises(ValueError): payload_view(original,[('content-encoding','br')])

    def test_gzip_scenarios_separate_bytes_units_and_stage_evidence(self):
        planned=cases()
        self.assertEqual(len(planned),26)
        self.assertEqual(len({case['id'] for case in planned}),26)
        self.assertEqual({case['level'] for case in planned},{1,9})
        for measure in ['bytes','units']:
            prompt=prompt_for_measure(530000,measure,start=1000)
            self.assertEqual(len(prompt.encode()) if measure=='bytes' else units(prompt),530000)
            encoded=prompt.encode()
            for boundary in [32768,131072,262144,393216,524288]:
                self.assertEqual(encoded[boundary-1-1000:boundary+3-1000],'🧪'.encode())
        self.assertTrue(all(case['measure']=='bytes' for case in planned if '-runtime-bytes-' in case['id']))
        self.assertTrue(all(case['mode']==2 for case in planned if '-prepared-' in case['id']))
        self.assertTrue(all(case['mode']==1 and case['turns']==2 for case in planned if '-cold-warm-' in case['id']))

    def test_committed_stream_error_never_excuses_success(self):
        failure={'events':[{'text_delta':{'index':0,'text':'fixture é'}}],
                 'stream_error':'interrupted',
                 'stream_error_metadata':{'category':'non-http-provider-error','debug':'Interrupted'},
                 'assembly_error':{'error':'interrupted'}}
        self.assertTrue(committed_stream_failure(failure)['observed'])
        for mutated in [
            {**failure,'native_response':{'content':[{'type':'text','text':'fixture é'}],'stop_reason':'end_turn'}},
            {**failure,'assembled':{'stop_reason':'end_turn'}},
            {**failure,'events':[*failure['events'],{'stop':{'reason':'end_turn'}}]},
            {**failure,'native_response':None},
            {**failure,'send_error':'initial send failure'},
            {**failure,'adapter_construction_error':'local failure'},
            {key:value for key,value in failure.items() if key!='assembly_error'},
            {key:value for key,value in failure.items() if key!='stream_error_metadata'},
        ]:
            self.assertFalse(committed_stream_failure(mutated)['observed'],repr(mutated))
        canonical={'events':[*failure['events'],{'error':{'error':'interrupted'}}],'assembly_error':'interrupted'}
        self.assertTrue(committed_stream_failure(canonical)['observed'])

    def test_origin_rejection_requires_case_specific_certificate_causes(self):
        expected={
            'mtls-missing':('SSLError','PEER_DID_NOT_RETURN_A_CERTIFICATE'),
            'mtls-untrusted-client':('SSLCertVerificationError','CERTIFICATE_VERIFY_FAILED'),
            'mtls-incomplete-chain':('SSLCertVerificationError','CERTIFICATE_VERIFY_FAILED'),
            'custom-ca-untrusted':('SSLError','TLSV1_ALERT_UNKNOWN_CA'),
            'custom-ca-wrong-host':('SSLError','SSLV3_ALERT_BAD_CERTIFICATE'),
        }
        for case,(error,reason) in expected.items():
            native={'lane':'native','state':'handshake-failed','failure_class':error,'ssl_reason':reason}
            production={**native,'lane':'production'}
            def classify(rows,consumer=None):
                return origin_certificate_rejections(case,rows,{'send_error':'certificate rejection'} if consumer is None else consumer,[])['observed']
            with self.subTest(case=case):
                self.assertTrue(classify([native,production]))
                for rows in [
                    [],[native],[production],
                    [native,{**production,'state':'handshake-started'}],
                    [native,{**production,'state':'handshake-complete'}],
                    [native,{**production,'failure_class':'TimeoutError','ssl_reason':None}],
                    [native,{**production,'failure_class':'EOFError','ssl_reason':None}],
                    [native,{**production,'failure_class':'SSLError','ssl_reason':'UNSUPPORTED_PROTOCOL'}],
                    [native,{**production,'failure_class':'SSLError','ssl_reason':'NO_SHARED_CIPHER'}],
                    [native,{**production,'failure_class':'SSLError','ssl_reason':'UNEXPECTED_EOF_WHILE_READING'}],
                    [native,{**production,'ssl_reason':'PEER_DID_NOT_RETURN_A_CERTIFICATE' if reason!='PEER_DID_NOT_RETURN_A_CERTIFICATE' else 'CERTIFICATE_VERIFY_FAILED'}],
                    [native,{**production,'lane':'unattributed'}],
                ]:
                    self.assertFalse(classify(rows),repr(rows))
                self.assertFalse(classify([native,production],{'adapter_construction_error':'unrelated local failure'}))

    def test_proxy_rejection_requires_each_actual_outer_tls_failure(self):
        native={'lane':'native','state':'failed','carrier':'https-connect','failure_class':'SSLError','ssl_reason':'TLSV1_ALERT_UNKNOWN_CA','client_to_origin_bytes':0,'origin_to_client_bytes':0}
        production={**native,'lane':'production'}
        def classify(rows,origin=None,consumer=None):
            return proxy_certificate_rejections('proxy-https-untrusted',{'connections':rows,'errors':[]},origin or [],{'send_error':'certificate rejection'} if consumer is None else consumer,[])['observed']
        self.assertTrue(classify([native,production]))
        for rows in [
            [native],[production],[],
            [native,{**production,'failure_class':'TimeoutError'}],
            [native,{**production,'failure_class':'ConnectionResetError'}],
            [native,{**production,'ssl_reason':'UNEXPECTED_EOF_WHILE_READING'}],
            [native,{**production,'carrier':'unix-origin-tls'}],
            [native,{**production,'connect_status':200}],
            [native,{**production,'connect_method':'CONNECT'}],
            [native,{**production,'origin_to_client_bytes':1}],
            [native,{**production,'lane':'unattributed'}],
        ]:
            with self.subTest(rows=rows): self.assertFalse(classify(rows))
        self.assertFalse(classify([native,production],origin=[{'lane':'native','state':'handshake-started'}]))
        self.assertFalse(classify([native,production],consumer={'adapter_construction_error':'unrelated local failure'}))

    def test_generated_mtls_identity_preserves_static_case_predicates(self):
        case={'expectations':{'client_authenticated':True,'tls_version':'TLSv1.3'}}
        route={'expectations':{**case['expectations'],'authenticated_client_sha256':'a'*64}}
        self.assertEqual(configured_client_leaf(case,route),'a'*64)
        for expected in [case['expectations'],{**route['expectations'],'authenticated_client_sha256':'not-a-digest'},{**route['expectations'],'tls_version':'TLSv1.2'}]:
            with self.assertRaises(ValueError): configured_client_leaf(case,{'expectations':expected})
        self.assertIsNone(configured_client_leaf({'expectations':{'client_authenticated':False}},{'expectations':{'client_authenticated':False}}))

    def test_changed_bytes_and_lengths_cannot_disappear(self):
        self.assertTrue(ranges(b'abc',b'abc')['equal'])
        self.assertEqual(ranges(b'abc',b'axcd')['aligned_byte_ranges'],[{'left':[1,2],'right':[1,2]},{'left':[3,3],'right':[3,4]}])
        self.assertFalse(ranges(b'',b'\0')['equal'])

    def test_absent_null_zero_boolean_and_error_are_distinct(self):
        states=[field({},'n'),field({'n':None},'n'),field({'n':0},'n'),field({'n':False},'n'),field({'n':{'error':'synthetic'}},'n')]
        self.assertEqual(len({repr(s) for s in states}),5)
        self.assertTrue(semantic_diff({}, {'n':None}))
        self.assertTrue(semantic_diff({'n':0},{'n':False}))
        self.assertTrue(semantic_diff([1,2],[2,1]))

    def test_unscripted_failed_connection_is_failure_too(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            def write_trace(body):
                trace.write_text('100 execve("/synthetic-probe", ["/synthetic-probe"], 0x0) = 0\n'+body+'100 +++ exited with 0 +++\n')
            write_trace('100 connect(3, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n')
            self.assertTrue(egress(trace,4321)['passed'])
            write_trace('100 connect(3, {sa_family=AF_INET, sin_port=htons(443), sin_addr=inet_addr("192.0.2.1")}, 16) = -1 ENETUNREACH\n')
            self.assertFalse(egress(trace,4321)['passed'])
            write_trace('100 connect(3, {sa_family=AF_INET, sin_port=htons(4322), sin_addr=inet_addr("127.0.0.1")}, 16) = -1 ECONNREFUSED\n')
            self.assertFalse(egress(trace,4321)['passed'])

    def test_native_offset_calibration_preserves_raw_spelling(self):
        body=b'{"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.309.abc; cc_entrypoint=a; cch=00000; cc_prompt_id=synthetic;"}],"messages":[]}'
        original=locate(body)
        self.assertFalse(original['owned_grammar'])
        self.assertEqual(body[original['text_start']:original['text_end']][:1],b'"')
        for end in [299,300,301]:
            value=entrypoint_for_window(body,end)
            changed=body.replace(b'cc_entrypoint=a;',b'cc_entrypoint='+value.encode()+b';')
            self.assertEqual(locate(changed)['marker_end'],end)
        with self.assertRaises(ValueError): entrypoint_for_window(body.replace(b'entrypoint=a;',b'entrypoint=b;'),300)

    def test_scripted_truncation_precedes_terminal_semantics(self):
        script=response_script({'id':'baseline'})
        script['transport']={'framing':'chunked','body_split':17,'terminate_after_bytes':'before-terminal-message-delta','close_after_response':True}
        with tempfile.TemporaryDirectory() as tmp:
            lane=Path(tmp); left,right=socket.socketpair(); attempt={}
            try:
                self.assertTrue(emit(left,lane,0,script,attempt,[],retain,lambda path,value,errors:path.write_text(json.dumps(value)),threading.Event()))
                left.shutdown(socket.SHUT_WR)
                wire=b''
                while data:=right.recv(4096): wire+=data
                self.assertIn(b'Transfer-Encoding: chunked',wire)
                self.assertNotIn(b'message_delta',wire)
                self.assertFalse(wire.endswith(b'0\r\n\r\n'))
                self.assertEqual(attempt['state'],'response-scripted-truncation')
                self.assertFalse(attempt['response_complete'])
                self.assertIn(b'content_block_stop',(lane/'response-0.planned.body').read_bytes())
            finally: left.close(); right.close()

    def test_unknown_truncation_boundary_never_means_success(self):
        script=response_script({'id':'baseline'}); script['transport']={'terminate_after_bytes':'before-message-stop'}
        with tempfile.TemporaryDirectory() as tmp:
            left,right=socket.socketpair()
            try:
                with self.assertRaises(ValueError): emit(left,Path(tmp),0,script,{},[],retain,lambda *args:None,threading.Event())
            finally: left.close(); right.close()

    def test_scripted_final_chunk_and_terminator_complete_without_stalling_worker(self):
        for chunked in [False,True]:
            with self.subTest(chunked=chunked),tempfile.TemporaryDirectory() as tmp:
                script=response_script({'id':'baseline'}); script['body']=b'abcd'
                script['transport']={'body_split':4,'inter_chunk_delay':11,'framing':'chunked' if chunked else 'content-length'}
                left,right=socket.socketpair(); right.settimeout(1); attempt={}; stop=threading.Event()
                results=[]; failures=[]
                def send():
                    try: results.append(emit(left,Path(tmp),0,script,attempt,[],retain,lambda *args:None,stop))
                    except BaseException as error: failures.append(error)
                worker=threading.Thread(target=send,daemon=True)
                try:
                    worker.start(); worker.join(1)
                    self.assertFalse(worker.is_alive(),'final response chunk left emitter stalled within cleanup bounds')
                    self.assertEqual(failures,[])
                    self.assertEqual(results,[False])
                    left.shutdown(socket.SHUT_WR)
                    wire=b''
                    while data:=right.recv(4096): wire+=data
                    self.assertEqual(wire.split(b'\r\n\r\n',1)[1],b'4\r\nabcd\r\n0\r\n\r\n' if chunked else b'abcd')
                    self.assertEqual(attempt['state'],'response-complete')
                    self.assertTrue(attempt['response_complete'])
                finally:
                    stop.set(); left.close(); right.close()
                    if worker.ident is not None: worker.join(1)

    def test_scripted_interchunk_wait_is_interruptible_and_never_completes_response(self):
        for chunked in [False,True]:
            with self.subTest(chunked=chunked),tempfile.TemporaryDirectory() as tmp:
                script=response_script({'id':'baseline'}); script['body']=b'abcd'
                script['transport']={'body_split':2,'inter_chunk_delay':11,'framing':'chunked' if chunked else 'content-length'}
                entered=threading.Event()
                class Stop(threading.Event):
                    def wait(self,timeout=None):
                        entered.set()
                        return super().wait(timeout)
                stop=Stop(); left,right=socket.socketpair(); right.settimeout(1)
                attempt={}; results=[]; failures=[]
                def send():
                    try: results.append(emit(left,Path(tmp),0,script,attempt,[],retain,lambda *args:None,stop))
                    except BaseException as error: failures.append(error)
                worker=threading.Thread(target=send,daemon=True)
                try:
                    worker.start()
                    self.assertTrue(entered.wait(1),'emitter never reached actual interruptible interchunk wait')
                    stop.set(); worker.join(1)
                    self.assertFalse(worker.is_alive(),'stop did not settle emitter within existing cleanup bounds')
                    self.assertEqual(failures,[])
                    self.assertEqual(results,[True])
                    left.shutdown(socket.SHUT_WR)
                    wire=b''
                    while data:=right.recv(4096): wire+=data
                    self.assertEqual(wire.split(b'\r\n\r\n',1)[1],b'2\r\nab\r\n' if chunked else b'ab')
                    self.assertEqual(attempt['state'],'stopped-between-response-chunks')
                    self.assertFalse(attempt['response_complete'])
                    self.assertEqual((Path(tmp)/'response-0.planned.body').read_bytes(),b'abcd')
                finally:
                    stop.set(); left.close(); right.close()
                    if worker.ident is not None: worker.join(1)

    def test_unknown_scenario_never_becomes_baseline(self):
        self.assertIsNone(response_script({'id':'unreachable-product-trigger'}))
        self.assertEqual(response_script({'id':'http-401'})['status'],401)
        self.assertTrue(response_script({'id':'connection-close'})['close'])

    def test_authoritative_output_zero_is_not_prior_positive(self):
        native=[{'type':'result','result':'x','usage':{'input_tokens':7,'output_tokens':0}}]
        production={'events':[{'text_delta':{'index':0,'text':'x'}},{'usage':{'output':{'quality':'reported','value':3}}},{'usage':{'output':{'quality':'reported','value':0},'input':{'quality':'unknown'}}}]}
        summary=consumer_summary(native,production)
        self.assertTrue(summary['text']['equal'])
        self.assertEqual(summary['usage_fields']['output_tokens']['production'],{'quality':'reported','value':0})
        self.assertEqual(summary['usage_fields']['input_tokens']['production'],{'quality':'unknown'})
        self.assertFalse(consumer_summary([],None)['text']['equal'])

    def test_destination_audit_rejects_unix_sendmsg_io_uring_and_incomplete_trace(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            prefix='100 execve("/synthetic-probe", ["/synthetic-probe"], 0x0) = 0\n'
            suffix='100 +++ exited with 0 +++\n'
            for body in [
                '100 connect(3, {sa_family=AF_UNIX, sun_path="/tmp/unscripted.sock"}, 64) = -1 ENOENT\n',
                '100 sendmsg(3, {msg_name={sa_family=AF_INET, sin_port=htons(443), sin_addr=inet_addr("192.0.2.1")}}, 0) = -1 ENETUNREACH\n',
                '100 sendmmsg(3, [{msg_hdr={msg_name={sa_family=AF_INET, sin_port=htons(4322), sin_addr=inet_addr("127.0.0.1")}}}], 1, 0) = -1 ECONNREFUSED\n',
                '100 sendmsg(9, {msg_name=NULL}, 0) = -1 ENOTCONN\n',
                '100 io_uring_setup(8, 0x0) = -1 EPERM\n',
            ]:
                trace.write_text(prefix+body+suffix)
                self.assertFalse(audit(trace,{4321},'/synthetic-probe')['passed'])
            trace.write_text(prefix)
            self.assertFalse(audit(trace,{4321},'/synthetic-probe')['trace_complete'])
            trace.write_text(prefix+'100 connect(3, {sa_family=AF_UNIX, sun_path="/tmp/scripted.sock"}, 64) = 0\n'+suffix)
            self.assertTrue(audit(trace,{4321},'/synthetic-probe',['/tmp/scripted.sock'])['passed'])


    def test_closed_blocks_replace_streamed_text_in_summary(self):
        native=[{'type':'result','result':'replacement'}]
        production={'events':[{'text_delta':{'index':0,'text':'old'}},{'content_block':{'index':0,'content':{'provider_native':{'raw':{'type':'text','text':'replacement'}}}}}]}
        self.assertTrue(consumer_summary(native,production)['text']['equal'])

    def test_cleanup_requires_owned_name_and_definite_outcome(self):
        self.assertEqual(cleanup_outcome(0,'','owned'),'removed')
        self.assertEqual(cleanup_outcome(1,'Error response from daemon: No such container: owned\n','owned'),'confirmed-absent')
        self.assertEqual(cleanup_outcome(1,'Error response from daemon: No such container: owned-other\n','owned'),'failed')
        self.assertEqual(cleanup_outcome(1,'daemon unavailable','owned'),'failed')

    def test_composed_only_selection_never_prints_http_match(self):
        token=campaign_token(2,{'observed_dimensions':{'composed_smokes':1,'native_http_rows_compared':0}})
        self.assertEqual(token,'PARITY_PRODUCTION_SMOKE_OBSERVED_NATIVE_MATCH_OPEN')
        self.assertNotIn('HTTP_DIMENSION_MATCHED',token)
        self.assertEqual(campaign_token(1,{}),'PARITY_MISMATCH_ARTIFACTS_RETAINED')


    def test_peer_storage_failure_remains_a_capture_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/'absent-parent/response.planned.http'; errors=[]
            with self.assertRaises(OSError): retain(path,b'synthetic evidence',errors)
            self.assertEqual(len(errors),1)
            self.assertEqual(errors[0]['stage'],'evidence-storage')
            self.assertEqual(errors[0]['file'],'response.planned.http')


    def test_descriptor_numbers_are_process_local_and_reuse_invalidates(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            prefix='100 execve("/synthetic-probe", ["/synthetic-probe"], 0x0) = 0\n'
            connect='100 connect(3<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n'
            send='sendto(3<TCP:[127.0.0.1:50000->127.0.0.1:4321]>, "x", 1, 0, NULL, 0) = 1\n'
            suffix='200 +++ exited with 0 +++\n100 +++ exited with 0 +++\n'
            for body,expected in [
                (connect+'100 '+send,True),
                (connect+'200 '+send,False),
                (connect+'100 close(3<TCP:[127.0.0.1:50000->127.0.0.1:4321]>) = 0\n100 '+send,False),
                (connect+'100 socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) = 3<TCP:[22]>\n100 '+send,False),
                (connect+'100 '+send.replace('127.0.0.1:4321','192.0.2.1:443'),False),
                (connect+'100 sendto(3<TCP:[11]>, "x", 1, 0, 0x12345678, 16) = -1 EFAULT\n',False),
                (connect+'100 sendmsg(3<TCP:[11]>, {msg_name=0x12345678, msg_namelen=16}, 0) = -1 EFAULT\n',False),
                (connect+'100 clone(child_stack=NULL, flags=SIGCHLD) = 200\n200 '+send,True),
                (connect+'100 clone(child_stack=NULL, flags=SIGCHLD) = 200\n100 close(3<TCP:[11]>) = 0\n200 '+send,True),
                (connect+'100 clone(child_stack=NULL, flags=CLONE_FILES|SIGCHLD) = 200\n100 close(3<TCP:[11]>) = 0\n200 '+send,False),
                (connect+'100 dup2(3<TCP:[11]>, 8) = 8<TCP:[11]>\n100 '+send.replace('sendto(3<','sendto(8<'),True),
                (connect+'100 close_range(3, ~0U, 0) = 0\n100 '+send,False),
            ]:
                trace.write_text(prefix+body+suffix)
                self.assertEqual(audit(trace,{4321},'/synthetic-probe')['passed'],expected,body)

    def test_nonreturning_exit_requires_matching_terminal_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            prefix='100 execve("/synthetic-probe", [], 0x0) = 0\n'
            for syscall,status,expected in [('exit_group(0)',0,True),('exit(257)',1,True),('exit_group(1)',0,False),('connect(3, NULL, 0)',0,False)]:
                trace.write_text(prefix+f'100 {syscall} = ?\n100 +++ exited with {status} +++\n')
                self.assertEqual(audit(trace,{4321},'/synthetic-probe')['passed'],expected,syscall)

    def test_quoted_payload_cannot_become_message_destination_fields(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            prefix='100 execve("/synthetic-probe", [], 0x0) = 0\n100 connect(3<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n'
            payload=json.dumps('say msg_name=hello; {msg_name=0x123, sa_family=AF_INET}; msg_hdr={msg_name=NULL}')
            header='{msg_name=NULL, msg_namelen=0, msg_iov=[{iov_base='+payload+', iov_len=1}], msg_iovlen=1, msg_control=NULL, msg_controllen=0, msg_flags=0}'
            descriptor='3<TCP:[127.0.0.1:50000->127.0.0.1:4321]>'
            suffix='100 exit_group(0) = ?\n100 +++ exited with 0 +++\n'
            for call in ['sendmsg('+descriptor+', '+header+', 0)', 'sendmmsg('+descriptor+', [{msg_hdr='+header+', msg_len=0}], 1, 0)']:
                trace.write_text(prefix+'100 '+call+' = 1\n'+suffix)
                self.assertTrue(audit(trace,{4321},'/synthetic-probe')['passed'],call)
            trace.write_text(prefix+'100 sendmmsg('+descriptor+', [{msg_hdr='+header+', msg_len=0}, ...], 2, 0) = 1\n'+suffix)
            self.assertFalse(audit(trace,{4321},'/synthetic-probe')['passed'])


    def test_fork_resume_installs_inheritance_before_child_send(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace=Path(tmp)/'trace'
            trace.write_text('100 execve("/synthetic-probe", [], 0x0) = 0\n'
                '100 connect(3<TCP:[11]>, {sa_family=AF_INET, sin_port=htons(4321), sin_addr=inet_addr("127.0.0.1")}, 16) = 0\n'
                '100 clone(child_stack=NULL, flags=SIGCHLD <unfinished ...>\n'
                '200 sendto(3<TCP:[127.0.0.1:50000->127.0.0.1:4321]>, "x", 1, 0, NULL, 0) = 1\n'
                '100 <... clone resumed>) = 200\n200 +++ exited with 0 +++\n100 +++ exited with 0 +++\n')
            self.assertTrue(audit(trace,{4321},'/synthetic-probe')['passed'])



if __name__=='__main__': unittest.main()
