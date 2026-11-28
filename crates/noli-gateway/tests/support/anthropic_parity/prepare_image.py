#!/usr/bin/env python3
"""Reviewed public tooling preparation; no CC/Noli execution or secret/profile mounts.
The exact cached base is an explicitly supplied dependency, not a rebuild claim.
"""
from pathlib import Path
from contextlib import ExitStack
import argparse
import hashlib
import json
import os
import re
import selectors
import signal
import subprocess
import tempfile
import time
import urllib.request
import uuid

HERE=Path(__file__).resolve().parent
RETAINED=['Dockerfile.fixture','requirements-fixture.txt','fixture.py','smoke.py','crypto.py','evidence.py']


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self,*args,**kwargs): raise ValueError('unreviewed download redirect')


def bounded_command(argv,env,logs,commands,timeout=60,missing_ok=False,*,owned_container=None):
    if owned_container is not None and (not isinstance(owned_container,str) or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*',owned_container) or argv!=['docker','rm','--force',owned_container]):
        raise ValueError('null-sink cleanup requires the exact owned docker rm --force command')
    limit=4*1024*1024  # Per stream; at most 8 MiB total per command.
    index=len(commands)
    row={'argv':argv,'stream_limit_bytes':limit,'deadline_seconds':timeout,
         'stdout_file':f'{index}.stdout','stderr_file':f'{index}.stderr',
         'observed_bytes':{'stdout':0,'stderr':0},'retained_bytes':{'stdout':0,'stderr':0},
         'spawned':False,'capture_unavailable':False,'output_sink':'private-files'}
    commands.append(row)
    deadline=time.monotonic()+timeout
    process=None
    try:
        with ExitStack() as stack, selectors.DefaultSelector() as selector:
            opening='stdout'
            try:
                stdout=stack.enter_context((logs/row['stdout_file']).open('xb',buffering=0))
                opening='stderr'
                stderr=stack.enter_context((logs/row['stderr_file']).open('xb',buffering=0))
            except OSError:
                row.update(failure='storage',failure_stream=opening,capture_unavailable=True,output_sink='unavailable')
                if owned_container is None: raise
                # This is the first/only removal launch, not a retry. Storage
                # loss cannot prevent termination, but null output cannot prove
                # completed cleanup or absence. The same deadline still applies.
                row.update(output_sink='null',owned_container=owned_container,null_output_bytes='unobserved')
            sink=subprocess.DEVNULL if row['capture_unavailable'] else subprocess.PIPE
            try: process=subprocess.Popen(argv,env=env,stdout=sink,stderr=sink,start_new_session=True)
            except OSError:
                row.setdefault('failure','spawn'); row['execution_failure']='spawn'; raise
            row['spawned']=True
            if not row['capture_unavailable']:
                selector.register(process.stdout,selectors.EVENT_READ,('stdout',stdout))
                selector.register(process.stderr,selectors.EVENT_READ,('stderr',stderr))
            while selector.get_map():
                remaining=deadline-time.monotonic()
                if remaining<=0: raise TimeoutError('bounded command timed out: '+argv[1])
                for key,_ in selector.select(remaining):
                    try: data=os.read(key.fd,64*1024)
                    except OSError:
                        row['failure']='read'; row['failure_stream']=key.data[0]; raise
                    if not data:
                        selector.unregister(key.fileobj); continue
                    stream,destination=key.data
                    row['observed_bytes'][stream]+=len(data)
                    available=limit-row['retained_bytes'][stream]
                    retained=memoryview(data)[:available]
                    try:
                        while retained:
                            written=destination.write(retained)
                            if not isinstance(written,int) or not 0<written<=len(retained): raise OSError('bounded capture write made invalid progress')
                            row['retained_bytes'][stream]+=written
                            retained=retained[written:]
                    except OSError:
                        row['failure']='storage'; row['failure_stream']=stream; raise
                    if len(data)>available:
                        row['failure']='output-limit'; row['overflow_stream']=stream
                        raise RuntimeError('bounded command output limit exceeded: '+argv[1])
            process.wait(timeout=max(0,deadline-time.monotonic()))
    except BaseException as error:
        reason='timeout' if isinstance(error,(TimeoutError,subprocess.TimeoutExpired)) else 'storage' if process is None and isinstance(error,OSError) else type(error).__name__
        row.setdefault('failure',reason)
        if process is not None: row['execution_failure']=reason
        # Kill the owned CLI session, never the Docker daemon. The caller still
        # removes its recorded daemon container in an unconditional finally.
        if process is not None:
            try: os.killpg(process.pid,signal.SIGKILL)
            except ProcessLookupError: pass
            try: process.wait(timeout=5)
            except subprocess.TimeoutExpired: row['reap_failure']='timeout'
        raise
    finally:
        if process is not None:
            row['exit_code']=process.poll()
            for pipe in (process.stdout,process.stderr):
                if pipe is not None: pipe.close()
    if row['capture_unavailable']:
        if process.returncode: row['execution_failure']='exit-status'
        raise OSError('owned removal attempted without complete diagnostic storage; cleanup unconfirmed')
    try:
        error=(logs/row['stderr_file']).read_bytes().decode(errors='replace').strip()
        absent=(argv[1:3]==['rm','--force'] and error.endswith('No such container: '+argv[-1])) or (argv[1:3]==['volume','rm'] and error.endswith('get '+argv[-1]+': no such volume'))
        if process.returncode and not (missing_ok and process.returncode==1 and absent):
            row['failure']='exit-status'; raise RuntimeError('bounded command failed: '+argv[1])
        return (logs/row['stdout_file']).read_bytes().decode()
    except (OSError,UnicodeError) as error:
        row['failure']='storage' if isinstance(error,OSError) else 'decode'; raise


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',required=True,type=Path,help='new exclusive private preparation directory')
    parser.add_argument('--evidence-root',required=True,type=Path,help='retained the reference capture repository source, read-only; never ambient discovery')
    parser.add_argument('--after-integrated-review',required=True,action='store_true')
    args=parser.parse_args(); os.umask(0o077)
    output=args.output.resolve(); output.mkdir(parents=True,exist_ok=False)
    inputs=json.loads((HERE/'image-inputs.json').read_text())
    record={'inputs':inputs,'status':'preparing','target_executions':0,'commands':[], 'base_dependency':{'kind':'explicitly-supplied-exact-cached-image','historical_reproduction':'not-established; actual image and retained source inventory are collected, not substituted acquisition provenance'}}
    context=output/'context'; context.mkdir(); packages=context/'packages'; packages.mkdir()
    try:
        retained=output/'retained-source'; retained.mkdir()
        record['retained_sources']={}
        for name in RETAINED:
            source=args.evidence_root.resolve(strict=True)/'capture'/name
            data=source.read_bytes(); (retained/name).write_bytes(data)
            record['retained_sources']['capture/'+name]={'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest()}
        record['retained_source_boundary']='Exact retained bytes; recipe contains a historical mutable tag and unclosed pip resolution. Not proof these current sources reconstruct the supplied cached object.'
        opener=urllib.request.build_opener(urllib.request.ProxyHandler({}),NoRedirect())
        for artifact in inputs['debs']:
            with opener.open(artifact['url'],timeout=60) as response: data=response.read(artifact['bytes']+1)
            if len(data)!=artifact['bytes'] or hashlib.sha256(data).hexdigest()!=artifact['sha256']: raise ValueError('public tooling checksum mismatch')
            (packages/artifact['name']).write_bytes(data)
        filenames=['Dockerfile','image-inputs.json','image_inventory.py']
        for name in filenames: (context/name).write_bytes((HERE/name).read_bytes())
        record['recipe_sha256']={name:hashlib.sha256((context/name).read_bytes()).hexdigest() for name in filenames}
        with tempfile.TemporaryDirectory(prefix='noli-parity-image-home-') as home:
            env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':home,'DOCKER_CONFIG':home,'LANG':'C.UTF-8','DOCKER_BUILDKIT':'0'}
            logs=output/'commands'; logs.mkdir()
            def command(argv,timeout=60,missing_ok=False,*,owned_container=None):
                return bounded_command(argv,env,logs,record['commands'],timeout,missing_ok,owned_container=owned_container)
            def metadata(image):
                template='{"Id":{{json .Id}},"RepoDigests":{{json .RepoDigests}},"RootFS":{{json .RootFS}},"Os":{{json .Os}},"Architecture":{{json .Architecture}}}'
                return json.loads(command(['docker','image','inspect',image,'--format',template]))
            base=metadata(inputs['base_image_id'])
            if base['Id']!=inputs['base_image_id'] or base['Os']!='linux' or base['Architecture']!=inputs['architecture']: raise ValueError('exact retained base missing or mismatched; no mutable-tag/pull fallback')
            record['base_dependency']['image_metadata']=base
            base_output=output/'base-inventory'; base_output.mkdir()
            # Only these public inputs cross a read-only bind mount. Private
            # ancestors, build context, retained sources and host output stay private.
            base_input=output/'base-input'; base_input.mkdir(); base_input.chmod(0o755)
            for filename in ['image-inputs.json','image_inventory.py']:
                target=base_input/filename; target.write_bytes((context/filename).read_bytes()); target.chmod(0o644)
            if ',' in str(base_input): raise ValueError('preparation mount path contains comma')
            name='noli-parity-base-inventory-'+uuid.uuid4().hex; volume=name+'-output'
            record['base_dependency']['inventory_actor']={'container_uid':0,'container_gid':0,'host_uid':os.geteuid(),'host_gid':os.getegid(),'cap_drop':['ALL'],'cap_add':['DAC_OVERRIDE'],'output':'exclusive Docker volume; copy without archive ownership preservation; no writable host bind'}
            argv=['docker','run','--name',name,'--pull','never','--network','none','--read-only','--user','0:0','--cap-drop','ALL','--cap-add','DAC_OVERRIDE','--security-opt','no-new-privileges','--pids-limit','64','--memory','512m','--log-driver','none','--env','HOME=/oracle-inventory','--env','PYTHONDONTWRITEBYTECODE=1']
            argv+=['--mount',f'type=bind,src={base_input},dst=/oracle-preparation,readonly','--mount',f'type=volume,src={volume},dst=/oracle-inventory,volume-nocopy']
            argv+=['--entrypoint','python3',base['Id'],'/oracle-preparation/image_inventory.py','--output','/oracle-inventory/tools.json','--licenses','/oracle-inventory/licenses']
            try:
                command(['docker','volume','create','--name',volume])
                try:
                    command(argv,timeout=180)
                    command(['docker','cp',name+':/oracle-inventory/.',str(base_output)])
                    owners={(path.stat().st_uid,path.stat().st_gid) for path in [base_output,*base_output.rglob('*')]}
                    record['base_dependency']['output_owners']=[{'uid':uid,'gid':gid} for uid,gid in sorted(owners)]
                    if owners!={(os.geteuid(),os.getegid())}: raise ValueError('copied inventory must be owned by the host actor')
                finally: command(['docker','rm','--force',name],missing_ok=True,owned_container=name)
            finally: command(['docker','volume','rm',volume],missing_ok=True)
            record['base_dependency']['inventory_sha256']=hashlib.sha256((base_output/'tools.json').read_bytes()).hexdigest()
            record['base_dependency']['inventory']='base-inventory/tools.json; complete installed package/file/notices inventory, explicit runtime-mount exclusions'
            tag='noli-parity-base:'+base['Id'].split(':')[1]
            command(['docker','tag',base['Id'],tag])
            argv=['docker','build','--pull=false','--network','none','--build-arg','BASE_IMAGE='+tag,'--iidfile',str(output/'image.id'),str(context)]
            record['build_argv']=argv; command(argv,timeout=1800)
            image=(output/'image.id').read_text().strip()
            if not image.startswith('sha256:') or len(image)!=71: raise ValueError('immutable child image identity missing')
            child=metadata(image)
            layers=base['RootFS']['Layers']
            if child['RootFS']['Layers'][:len(layers)]!=layers: raise ValueError('prepared image does not extend the supplied retained base')
            record['image_id']=image; record['image_metadata']=child
            container=command(['docker','create','--network','none','--read-only','--entrypoint','/bin/true',image]).strip()
            try:
                command(['docker','cp',container+':/oracle-tools.json',str(output/'tools.json')])
                command(['docker','cp',container+':/oracle-licenses',str(output/'license-material')])
            finally: command(['docker','rm','--force',container],owned_container=container)
            data=(output/'tools.json').read_bytes()
            record['tools_sha256']=hashlib.sha256(data).hexdigest(); record['tools']=json.loads(data)
        record['status']='prepared-retained-dependency-not-historical-reproduction'
        print(image)
    except Exception as error:
        record['status']='failed'; record['failure_class']=type(error).__name__
        (output/'failure.txt').write_text(str(error)); raise
    finally: (output/'provenance.json').write_text(json.dumps(record,indent=2)+'\n')


if __name__=='__main__': main()
