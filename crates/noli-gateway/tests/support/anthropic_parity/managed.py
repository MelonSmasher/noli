"""Execute the ProducerImplement-owned SDK -> bridge -> listener -> executor smoke.
This is a separate real composed boundary, never substituted by captured-body replay.
"""
from pathlib import Path
import json
import hashlib
import os
import re
import stat
from contextlib import ExitStack
from runtime import environment, invocations
from audit import audit, ports

HISTORY_CASES=('ToolMutation','ToolMutationSupported')
HISTORY_BODY_LIMIT=8*1024*1024
HISTORY_MANIFEST_LIMIT=16*1024


def _history_stat(fd, directory=False):
    info=os.fstat(fd)
    expected=stat.S_ISDIR if directory else stat.S_ISREG
    if not expected(info.st_mode) or info.st_uid!=os.getuid() or info.st_mode & 0o077 or (not directory and info.st_nlink!=1):
        raise ValueError('history capture requires owned private regular files/directories without hard links')
    return info


def _history_inventory(fd, allowed):
    names=set()
    with os.scandir(fd) as entries:
        for entry in entries:
            if entry.name not in allowed or entry.name in names:
                raise ValueError('unexpected or stale history capture entry: '+entry.name)
            names.add(entry.name)
    return names


def _history_object(pairs):
    value={}
    for key,item in pairs:
        if key in value: raise ValueError('duplicate history manifest key: '+key)
        value[key]=item
    return value


def history_capture(directory, root_identity):
    """Validate in place after the traced child exits; never rewrite diagnostic bytes.

    Bounded inventories and no-follow dirfd opens do not recurse or import requests.
    The owner created this root immediately before the command, not from old output.
    """
    root=directory/'native-history'
    capture={'diagnostic_only':True,'path':'native-history','status':'invalid','cases':[],
             'total_bytes':0,'findings':[]}
    try:
        with ExitStack() as stack:
            def open_entry(parent, name, is_directory=False):
                flags=os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC
                if is_directory: flags|=os.O_DIRECTORY
                fd=os.open(name,flags,dir_fd=parent)
                stack.callback(os.close,fd)
                info=_history_stat(fd,is_directory)
                return fd,info
            root_fd,info=open_entry(None,str(root),True)
            if (info.st_dev,info.st_ino)!=root_identity:
                raise ValueError('history capture root replaced or stale')
            names=_history_inventory(root_fd,set(HISTORY_CASES))
            for scenario in HISTORY_CASES:
                if scenario not in names: continue
                case={'scenario':scenario,'status':'invalid','requests':[]}
                capture['cases'].append(case)
                case_fd,_=open_entry(root_fd,scenario,True)
                expected={'manifest.json'}|{f'request-{index}.json' for index in range(5)}
                if _history_inventory(case_fd,expected)!=expected:
                    raise ValueError('incomplete history capture inventory: '+scenario)
                manifest_fd,manifest_info=open_entry(case_fd,'manifest.json')
                if manifest_info.st_size>HISTORY_MANIFEST_LIMIT:
                    raise ValueError('history manifest exceeds 16KiB')
                raw=os.read(manifest_fd,HISTORY_MANIFEST_LIMIT+1)
                if len(raw)!=manifest_info.st_size or len(raw)>HISTORY_MANIFEST_LIMIT:
                    raise ValueError('history manifest changed or exceeds 16KiB')
                manifest=json.loads(raw,object_pairs_hook=_history_object)
                if not isinstance(manifest,dict) or set(manifest)!={'schema','scenario','requests','total_bytes'} or type(manifest['schema']) is not int or manifest['schema']!=1 or manifest['scenario']!=scenario:
                    raise ValueError('invalid history manifest schema/scenario')
                requests=manifest['requests']; total=manifest['total_bytes']
                if not isinstance(requests,list) or len(requests)!=5 or type(total) is not int or total<0:
                    raise ValueError('history manifest requires five ordered requests and integer total')
                if capture['total_bytes']+total>HISTORY_BODY_LIMIT:
                    raise ValueError('history bodies exceed aggregate 8MiB')
                case.update(manifest={'path':f'native-history/{scenario}/manifest.json','bytes':len(raw),'sha256':hashlib.sha256(raw).hexdigest()},total_bytes=total)
                measured=0
                for index,request in enumerate(requests):
                    if not isinstance(request,dict) or set(request)!={'index','path','bytes','sha256'} or type(request['index']) is not int or request['index']!=index or request['path']!=f'request-{index}.json':
                        raise ValueError('history request order or relative path invalid')
                    size=request['bytes']; digest=request['sha256']
                    if type(size) is not int or size<0 or not isinstance(digest,str) or re.fullmatch('[0-9a-f]{64}',digest) is None:
                        raise ValueError('history request bytes/hash invalid')
                    if measured+size>total:
                        raise ValueError('history request sizes exceed declared total')
                    body_fd,body_info=open_entry(case_fd,request['path'])
                    if body_info.st_size!=size:
                        raise ValueError('history raw byte length mismatch')
                    checksum=hashlib.sha256(); count=0
                    while True:
                        chunk=os.read(body_fd,min(64*1024,size-count+1))
                        if not chunk: break
                        count+=len(chunk)
                        if count>size: raise ValueError('history raw body grew during validation')
                        checksum.update(chunk)
                    if count!=size or checksum.hexdigest()!=digest:
                        raise ValueError('history raw byte/hash mismatch')
                    measured+=count
                    case['requests'].append({'index':index,'path':f'native-history/{scenario}/{request["path"]}','bytes':count,'sha256':checksum.hexdigest()})
                if measured!=total:
                    raise ValueError('history aggregate byte total mismatch')
                case['status']='complete'
                capture['total_bytes']+=measured
            capture['status']='complete' if len(capture['cases'])==2 else 'partial' if capture['cases'] else 'empty'
    except (OSError,ValueError,TypeError,RecursionError) as error:
        capture['findings'].append(type(error).__name__+': '+str(error))
    return capture


def _records(output, marker, findings):
    records=[]
    for line in output.splitlines():
        if marker not in line: continue
        try:
            record=json.loads(line.split(marker,1)[1])
            if not isinstance(record,dict): raise ValueError('record must be an object')
            records.append(record)
        except (ValueError,RecursionError) as error:
            findings.append('invalid producer record '+marker.strip()+': '+str(error))
    return records


def _failure(error):
    cause=str(error)
    return {'class':type(error).__name__,'cause':cause[:2048],'cause_truncated':len(cause)>2048}


def _failed_receipt(directory, error, phase, observation, findings, branches, root_identity):
    """Best-effort diagnostic only; the caller always re-raises its original error."""
    receipt={'diagnostic_only':True,'status':'failed','failure':{'phase':phase,**_failure(error)},'findings':findings}
    if observation is not None:
        observation['status']='failed'
        receipt['observation']=observation
    if branches:
        try:
            capture=observation.get('native_history_capture') if observation is not None else None
            if capture is not None:
                receipt['native_history_capture']=capture
            elif phase=='history':
                receipt['native_history_capture_error']=_failure(error)
            else:
                receipt['native_history_capture']=history_capture(directory,root_identity)
        except Exception as capture_error:
            receipt['native_history_capture_error']=_failure(capture_error)
            error.add_note('managed diagnostic history collection failed: '+str(receipt['native_history_capture_error']))
    try:
        payload=bytearray()
        for chunk in json.JSONEncoder(indent=2).iterencode(receipt):
            if len(payload)+len(chunk)>64*1024-1:
                raise ValueError('failed managed diagnostic receipt exceeds 64KiB')
            payload.extend(chunk.encode('ascii'))
        payload.extend(b'\n')
        with ExitStack() as stack:
            parent=os.open(directory,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW|os.O_CLOEXEC)
            stack.callback(os.close,parent)
            _history_stat(parent,True)
            fd=os.open('managed.json',os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,0o600,dir_fd=parent)
            with os.fdopen(fd,'wb') as output:
                _history_stat(output.fileno())
                if output.write(payload)!=len(payload): raise OSError('short failed managed diagnostic receipt write')
    except Exception as receipt_error:
        error.add_note('failed managed diagnostic receipt unavailable or incomplete: '+str(_failure(receipt_error)))


def run(directory, traced, identity, branches=False):
    home=Path('/tmp/parity/managed-branches-home' if branches else '/tmp/parity/managed-home'); home.mkdir()
    env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':str(home),'TMPDIR':'/tmp','LANG':'C.UTF-8',**environment(identity)}
    test='selected_sdk_native_tools_context_retry_and_warming' if branches else 'selected_sdk_bridge_listener_executor_adapter_resume'
    command=['/managed-production','--ignored','--exact',test,'--nocapture','--test-threads=1']
    if branches:
        sink=directory/'native-history'; sink.mkdir(mode=0o700)
        env['NOLI_PARITY_HISTORY_CAPTURE_DIR']=str(sink)
    observation=None; findings=[]; root_identity=None; phase='history-root' if branches else 'capture'
    try:
        if branches:
            info=sink.lstat(); root_identity=(info.st_dev,info.st_ino)
        phase='capture'
        observation=traced(command,env,directory,timeout=1200 if branches else 180)
        if branches:
            phase='history'
            observation['native_history_capture']=history_capture(directory,root_identity)
            if observation['native_history_capture']['status']!='complete':
                findings.append('both complete valid diagnostic native tool-history captures required')
            findings.extend(observation['native_history_capture']['findings'])
        phase='interpretation'
        return _interpret(directory,observation,identity,branches,command,findings)
    except Exception as error:
        _failed_receipt(directory,error,phase,observation,findings,branches,root_identity)
        raise


def _interpret(directory, observation, identity, branches, command, findings):
    observation['selected_runtime']=identity
    output=(directory/'stdout').read_text(errors='replace')
    observation['one_test_executed']='1 passed' in output and '0 passed' not in output
    observation['success_token']=('ANTHROPIC_NATIVE_BRANCHES_OK' if branches else 'ANTHROPIC_MANAGED_PARITY_OK') in output
    records=_records(output,'ANTHROPIC_NATIVE_BRANCH_RUNTIME ' if branches else 'ANTHROPIC_MANAGED_RUNTIME ',findings)
    observation['runtime_records']=records
    pins=json.loads(Path('/oracle/selected-runtime.json').read_text())
    observed=invocations(directory/'network.trace.gz',identity)
    observation['runtime_execution']=observed
    if not observed['selected_elf_executed'] or not observed['selected_bun_mode_executed'] or observed['mismatched_runtime_executions']: findings.append('actual child execution does not bind the selected packaged ELF')
    if branches:
        expected=['ToolMutation','ToolMutationSupported','Compaction','ContextOptouts','ContextPolicy','Overflow','Retry','Malformed','Warming']
        usage=_records(output,'ANTHROPIC_NATIVE_BRANCH_USAGE ',findings)
        observation['usage_records']=usage
        if sorted(record.get('scenario','') for record in records)!=sorted(expected) or sorted(record.get('scenario','') for record in usage)!=sorted(expected): findings.append('all nine actual branch runtime and ledger records required')
        for record in usage:
            attempts=record.get('attempts'); succeeded=record.get('succeeded')
            if type(attempts) is not int or type(succeeded) is not int or not 0<=succeeded<=attempts or attempts<1: findings.append('actual native branch dispatch accounting missing or invalid')
            if any(key not in record or (record[key] is not None and (type(record[key]) is not int or record[key]<0)) for key in ['input','output','cache_read','cache_write']): findings.append('branch usage must preserve null or integer, never fabricate zero')
        tool_boundaries={
            'ToolMutation':('claude-sonnet-4-6','claude-opus-4-6',False),
            'ToolMutationSupported':('claude-opus-5-5','claude-opus-5',True),
        }
        for record in records:
            models=record.get('request_models')
            if not isinstance(record.get('initial_model'),str) or not record['initial_model'] or not isinstance(models,list) or not models or any(not isinstance(model,str) or not model for model in models):
                findings.append('actual native branch model evidence missing or invalid')
            if any(type(record.get(key)) is not bool for key in ['tool_controls_supported','effort_controls_supported']):
                findings.append('actual native branch control capability evidence missing or invalid')
            ledger=[row for row in usage if row.get('scenario')==record.get('scenario')]
            if len(ledger)==1 and isinstance(models,list) and ledger[0].get('attempts')!=len(models):
                findings.append('native branch model evidence and ledger dispatch count differ')
            boundary=tool_boundaries.get(record.get('scenario'))
            if boundary:
                initial,selected,supported=boundary
                if record.get('initial_model')!=initial or models!=[initial]*4+[selected] or any(record.get(key) is not supported for key in ['tool_controls_supported','effort_controls_supported']):
                    findings.append('native tool mutation scenario/model/capability boundary mismatch')
        observation['usage_boundary']='Actual ledger plus producer-owned exact dispatch/terminal usage assertions; warming may abort after generation acceptance, never equated to free cache_touch'
    elif sorted(record.get('channel','') for record in records)!=sorted(pins['channels']): findings.append('two exact auth-channel records required')
    for record in records:
        if record.get('binary_sha256')!=pins['binary_sha256'] or record.get('packages_sha256')!=pins['package_tree_sha256'] or record.get('bridge_sha256')!=pins['bridge_tree_sha256']:
            findings.append('actual selected binary/package/bridge identity mismatch')
        if record.get('runtime',{}).get('bun')!=pins['bun_readiness_version']: findings.append('actual Bun identity differs from selected runtime')
        if not branches and (record.get('generation_dispatches')!=2 or record.get('successful_attempts')!=2 or record.get('usage')!={'input':14,'output':4,'cache_read':6,'cache_write':0}):
            findings.append('actual dispatch/state/usage contract mismatch')
        sessions=record.get('native_sessions',[])
        if len(sessions)<(1 if branches else 2) or not sessions[0] or any(session!=sessions[0] for session in sessions): findings.append('authenticated session continuity missing')
    observation['findings']=findings
    try:
        allowed_ports=ports([origin for record in records for origin in record['allowed_origins']])
        allowed_unix=[path for record in records for path in record['allowed_unix_paths']]
        observation['egress']=audit(directory/'network.trace.gz',allowed_ports,command[0],allowed_unix)
    except (ValueError,KeyError) as error:
        findings.append('independent scripted destination contract missing: '+str(error))
        observation['egress']={'passed':False,'issues':['scripted destination contract missing']}
    observation['status']='composed-smoke-observed' if observation['exit_code']==0 and observation['one_test_executed'] and observation['success_token'] and records and observation['egress']['passed'] and not findings else 'failed'
    observation['native_match']='not-established; real selected SDK production branches are not unchanged CC equality'
    (directory/'managed.json').write_text(json.dumps(observation,indent=2)+'\n')
    return observation
