#!/usr/bin/env python3
"""Parent-operated, source-reviewed campaign controller. Never builds or downloads.
Uses retained original CC peer/CCH analysis read-only, and a reviewed current binary.
"""
from pathlib import Path
import argparse
import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
import uuid
from peer import OFFLINE_HOSTS
from prepare_image import bounded_command

HERE=Path(__file__).resolve().parent
FIXTURES=HERE.parents[1]/'fixtures/anthropic-parity'
REPOSITORY=HERE.parents[4]
PIN='4d704a8aecbe038affa3000f498ae17c1b4f753add8facb8764120affc99b658'


def digest(path):
    h=hashlib.sha256()
    with path.open('rb') as stream:
        while data:=stream.read(1024*1024): h.update(data)
    return h.hexdigest()


def save(path,value): path.write_text(json.dumps(value,indent=2)+'\n')


def index_artifacts(raw, output):
    """Retain ordinary hashes without following rejected diagnostic filesystem links.

    Unsafe/unreadable entries remain on disk and are explicit failed index evidence,
    never silently omitted from an apparently complete provenance index.
    """
    artifacts={}; findings=[]
    def identity(info):
        return (info.st_dev,info.st_ino,info.st_mode,info.st_nlink,info.st_size,info.st_mtime_ns,info.st_ctime_ns)
    def visit(parent,name,relative,is_root=False):
        fd=None
        try:
            before=os.stat(name,dir_fd=parent,follow_symlinks=False)
            directory=stat.S_ISDIR(before.st_mode)
            if (is_root and not directory) or (not directory and (not stat.S_ISREG(before.st_mode) or before.st_nlink!=1)):
                raise ValueError('artifact is not a directory or singly linked regular file; symlinks and special files forbidden')
            flags=os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC
            if directory: flags|=os.O_DIRECTORY
            fd=os.open(name,flags,dir_fd=parent)
            opened=os.fstat(fd)
            if identity(before)!=identity(opened): raise ValueError('artifact replaced before indexing')
            if directory:
                with os.scandir(fd) as entries:
                    for entry in entries: visit(fd,entry.name,relative+'/'+entry.name)
            else:
                checksum=hashlib.sha256()
                while data:=os.read(fd,1024*1024): checksum.update(data)
            if identity(opened)!=identity(os.fstat(fd)) or identity(opened)!=identity(os.stat(name,dir_fd=parent,follow_symlinks=False)):
                raise ValueError('artifact changed during indexing')
            if not directory: artifacts[relative]=checksum.hexdigest()
        except (OSError,ValueError,RecursionError) as error:
            findings.append({'path':relative,'failure_class':type(error).__name__,'reason':str(error)})
        finally:
            if fd is not None: os.close(fd)
    visit(None,str(raw),str(raw.relative_to(output)),True)
    return {'artifacts':artifacts,'artifact_index':{'status':'failed' if findings else 'complete','findings':findings}}


def cleanup_outcome(code,stderr,name):
    if code==0: return 'removed'
    if code==1 and stderr.strip().endswith('No such container: '+name): return 'confirmed-absent'
    return 'failed'


def campaign_token(code,diff):
    if code!=2: return 'PARITY_MISMATCH_ARTIFACTS_RETAINED'
    observed=diff.get('observed_dimensions',{})
    if observed.get('native_http_rows_compared',0): return 'PARITY_SELECTED_DIMENSIONS_DECIDED_QUALIFICATION_OPEN'
    if observed.get('composed_smokes',0) or observed.get('supplementary_smokes',0): return 'PARITY_PRODUCTION_SMOKE_OBSERVED_NATIVE_MATCH_OPEN'
    return 'PARITY_QUALIFICATION_OPEN_NO_HTTP_MATCH_CLAIM'


def profile_resources(profiles,release,bridge):
    """Budget the real Auto copy, not the mounted release's apparent disk usage."""
    mib=1024*1024
    resources={profile:{'tmpfs_mib':768,'memory_mib':2048} for profile in profiles}
    if 'selected-auto' in resources:
        def copied_bytes(path,root,ancestors=frozenset()):
            resolved=path.resolve(strict=True)
            if not resolved.is_relative_to(root): raise ValueError('selected software copy escapes its explicit input')
            if path.is_dir():
                if resolved in ancestors: raise ValueError('cyclic selected software copy')
                return 4096+sum(copied_bytes(child,root,ancestors|{resolved}) for child in path.iterdir())
            if not path.is_file(): raise ValueError('non-file selected software copy')
            return ((path.stat().st_size+4095)//4096)*4096
        if release is None or bridge is None: raise ValueError('Auto requires explicit selected software')
        copied=sum(copied_bytes(path,root.resolve(strict=True)) for path,root in [(release/'omp',release),(release/'sdk/node_modules',release),(bridge,bridge)])
        # Exact098 copies ~1.33GB including page rounding. Keep 128MiB for
        # databases/session state and a separate 1.5GiB process-memory allowance.
        if copied>1408*mib: raise ValueError('selected Auto copy exceeds bounded 1536MiB scratch budget')
        resources['selected-auto']={'tmpfs_mib':1536,'memory_mib':3072,'copy_page_bytes':copied,'scratch_headroom_bytes':1536*mib-copied}
    return resources


def capture_profiles(command,image,selection,resources,env,raw,manifest,manifest_path):
    """One sequential, removed container per complete profile; raw evidence survives."""
    deadlines={'selected-managed':180,'selected-native-branches':1200,'selected-auto':240,'selected-direct-sdk':480,'selected-helpers':480,'native-signer':500,'mtls-native':1300,'transport-native':5000,'native-gzip':6000}
    manifest['profile_containers']=[]
    for profile in selection['profiles']:
        name='noli-anthropic-parity-'+uuid.uuid4().hex
        budget=resources[profile]
        argv=command+['--name',name,'--log-driver=none','--memory',str(budget['memory_mib'])+'m','--tmpfs',f'/tmp:rw,exec,nosuid,size={budget["tmpfs_mib"]}m,mode=1777','--env','PARITY_PROFILE='+profile,'--entrypoint','python3',image,'/harness/peer.py']
        observation={'profile':profile,'argv':argv,'resources':budget,'capture_token':False,'commands':[]}
        manifest['profile_containers'].append(observation)
        save(manifest_path,manifest)
        directory=raw/('controller-'+profile); directory.mkdir()
        capture_error=None
        try:
            stdout=bounded_command(argv,env,directory,observation['commands'],timeout=max(180,len(selection['scenarios'])*100)+deadlines.get(profile,0))
            observation['capture_token']='PARITY_CAPTURE_COMPLETE' in stdout
            if not observation['capture_token']: raise RuntimeError('profile completion token absent')
        except BaseException as error:
            capture_error=error
            record=observation['commands'][0] if observation['commands'] else {}
            observation['capture_failure']={'class':type(error).__name__,'reason':record.get('failure','completion-token-or-capture-failure')}
        finally:
            observation['exit_code']=observation['commands'][0].get('exit_code') if observation['commands'] else None
            cleanup={'argv':['docker','rm','--force',name],'status':'failed','command_index':len(observation['commands'])}
            observation['cleanup']=cleanup
            try:
                bounded_command(cleanup['argv'],env,directory,observation['commands'],timeout=30,missing_ok=True,owned_container=name)
                record=observation['commands'][cleanup['command_index']]
                cleanup['status']=cleanup_outcome(record['exit_code'],(directory/record['stderr_file']).read_text(errors='replace'),name)
            except Exception as error:
                record=observation['commands'][cleanup['command_index']] if len(observation['commands'])>cleanup['command_index'] else {}
                cleanup.update(failure_class=type(error).__name__,failure_reason=record.get('failure','cleanup-capture-failure'))
            save(manifest_path,manifest)
        if capture_error is not None: raise capture_error
        if cleanup['status']=='failed': raise RuntimeError('owned profile container cleanup was not confirmed')
    manifest.update(container_exit=0,capture_token=True,container_cleanup={'status':'all-profile-containers-confirmed-removed'})


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence-root',required=True,type=Path,help='original the reference capture repository tree, never modified')
    parser.add_argument('--artifact',required=True,type=Path,help='existing official CC2.1.309 ELF; never copied into repository')
    parser.add_argument('--production-driver',required=True,type=Path,help='reviewed prebuilt anthropic_parity_oracle integration test executable')
    parser.add_argument('--build-provenance',required=True,type=Path,help='JSON: source_revision, executable_sha256, cargo_lock_sha256, toolchain, features')
    parser.add_argument('--managed-driver',type=Path,help='prebuilt producer-owned anthropic_managed_parity integration test executable')
    parser.add_argument('--managed-build-provenance',type=Path,help='same reviewed build-provenance schema for managed driver')
    parser.add_argument('--response-driver',type=Path,help='prebuilt noli-server lib-test executable owning actual Source/listener/auth/router/ledger response observations')
    parser.add_argument('--response-build-provenance',type=Path,help='same exact integrated source fingerprint and noli_server lib-test Cargo artifact record')
    parser.add_argument('--auto-driver',type=Path,help='prebuilt noli-server lib-test executable owning measured Auto/native lifecycle')
    parser.add_argument('--auto-build-provenance',type=Path,help='same reviewed build-provenance schema for Auto driver')
    parser.add_argument('--sdk-driver',type=Path,help='prebuilt anthropic integration-test executable owning direct SDK consumers')
    parser.add_argument('--sdk-build-provenance',type=Path,help='same reviewed build-provenance schema for direct SDK driver')
    parser.add_argument('--signer-driver',type=Path,help='actual noli-gateway --lib test executable owning the CH1 private signer selector')
    parser.add_argument('--signer-build-provenance',type=Path,help='independent noli_gateway Cargo artifact build record, not the adapter test artifact')
    parser.add_argument('--omp-release',type=Path,help='explicit selected managed release directory; never auto-discovered from HOME')
    parser.add_argument('--bridge-release',type=Path,help='explicit selected bridge directory; never auto-discovered from HOME')
    parser.add_argument('--revision',required=True,help='exact reviewed integrated git revision, not historical base')
    parser.add_argument('--image',required=True,help='preexisting sha256 Docker image ID with Python cryptography/h2/strace/libxxhash; never pulled')
    parser.add_argument('--image-provenance',required=True,type=Path,help='prepare_image.py provenance.json with actual tools digest and immutable image ID')
    parser.add_argument('--output',required=True,type=Path,help='fresh exclusive private synthetic campaign directory')
    parser.add_argument('--profile',action='append',dest='profiles',choices=['api-key-native','oauth-native','api-key-canonical','oauth-canonical','selected-managed','selected-native-branches','selected-auto','selected-direct-sdk','selected-helpers','mtls-native','transport-native','native-signer','native-gzip'])
    parser.add_argument('--scenario',action='append',dest='scenarios')
    args=parser.parse_args()
    os.umask(0o077)
    args.output=args.output.resolve()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    manifest={'schema':1,'status':'preflight','full_parity':False,'invocation':sys.argv,'execution':'unmodified-native-versus-current-production-adapter','network':'enforced-Docker-network-none plus fail-closed destination-bearing network syscall audit; io_uring unsupported','claims':{'backend':'not-authorized','managed_runtime':'separately-pinned-not-executed-by-adapter-probe'}}
    save(args.output/'provenance.json',manifest)
    try:
        for key in ['artifact','production_driver','evidence_root','build_provenance']: setattr(args,key,getattr(args,key).resolve(strict=True))
        if not args.image.startswith('sha256:') or len(args.image)!=71: raise ValueError('immutable existing image ID required')
        image_provenance=json.loads(args.image_provenance.read_text())
        if image_provenance.get('image_id')!=args.image or 'tools_sha256' not in image_provenance: raise ValueError('audited image preparation provenance required')
        if image_provenance.get('status')!='prepared-retained-dependency-not-historical-reproduction': raise ValueError('completed explicit retained-base preparation required')
        image_inputs=json.loads((HERE/'image-inputs.json').read_text())
        dependency=image_provenance.get('base_dependency',{})
        if dependency.get('image_metadata',{}).get('Id')!=image_inputs['base_image_id']: raise ValueError('retained base dependency identity mismatch')
        if digest(args.image_provenance.parent/'base-inventory/tools.json')!=dependency.get('inventory_sha256'): raise ValueError('actual base package/file/notices inventory missing or changed')
        for name in ['Dockerfile','image-inputs.json','image_inventory.py']:
            if image_provenance.get('recipe_sha256',{}).get(name)!=digest(HERE/name): raise ValueError('image preparation recipe differs from reviewed harness')
        manifest['image_preparation']=image_provenance
        if digest(args.artifact)!=PIN or args.artifact.stat().st_size!=293469552: raise ValueError('official artifact pin mismatch')
        build=json.loads(args.build_provenance.read_text())
        if any(key not in build for key in ['source_revision','executable_sha256','cargo_lock_sha256','toolchain','features']): raise ValueError('incomplete reviewed build provenance')
        if build['source_revision']!=args.revision or build['executable_sha256']!=digest(args.production_driver): raise ValueError('driver provenance mismatch')
        if build['cargo_lock_sha256']!=digest(REPOSITORY/'Cargo.lock'): raise ValueError('lock provenance mismatch')
        source_files=build.get('source_files',{})
        if not {'Cargo.toml','Cargo.lock','crates/noli-gateway/tests/anthropic_parity_oracle.rs'}<=set(source_files): raise ValueError('complete reviewed build source fingerprint required')
        for relative,expected in source_files.items():
            path=REPOSITORY/relative
            if not path.resolve().is_relative_to(REPOSITORY) or digest(path)!=expected: raise ValueError('source differs from reviewed build fingerprint')
        releases=[args.omp_release,args.bridge_release]
        if any(releases) and not all(releases): raise ValueError('both explicit selected release and bridge required together')
        if all(releases):
            for key in ['omp_release','bridge_release']: setattr(args,key,getattr(args,key).resolve(strict=True))
        for name in ['managed','auto','sdk','signer','response']:
            driver=getattr(args,name+'_driver'); provenance=getattr(args,name+'_build_provenance')
            if bool(driver)!=bool(provenance) or (driver and name!='signer' and not all(releases)): raise ValueError('each driver needs its own reviewed build provenance; producer drivers also require shared selected releases')
            if not driver: continue
            driver=driver.resolve(strict=True); provenance=provenance.resolve(strict=True)
            setattr(args,name+'_driver',driver); setattr(args,name+'_build_provenance',provenance)
            producer_build=json.loads(provenance.read_text())
            if producer_build.get('source_revision')!=args.revision or producer_build.get('executable_sha256')!=digest(driver) or producer_build.get('cargo_lock_sha256')!=digest(REPOSITORY/'Cargo.lock'): raise ValueError(name+' driver provenance mismatch')
            if producer_build.get('source_files')!=source_files or any(key not in producer_build for key in ['toolchain','features']): raise ValueError('all producer and adapter drivers must bind the same reviewed integrated source')
            if name=='signer':
                artifact=producer_build.get('cargo_artifact',{})
                if artifact.get('target',{}).get('name')!='noli_gateway' or artifact.get('target',{}).get('kind')!=['lib'] or artifact.get('profile',{}).get('test') is not True: raise ValueError('signer driver must be the actual noli_gateway library test artifact')
            if name=='response':
                artifact=producer_build.get('cargo_artifact',{})
                if artifact.get('target',{}).get('name')!='noli_server' or artifact.get('target',{}).get('kind')!=['lib'] or artifact.get('profile',{}).get('test') is not True: raise ValueError('response driver must be the actual noli_server library test artifact')
            manifest[name+'_build']=producer_build
        with tempfile.TemporaryDirectory(prefix='noli-parity-controller-') as home:
            env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':home,'DOCKER_CONFIG':home,'LANG':'C.UTF-8'}
            revision=subprocess.run(['git','-C',str(REPOSITORY),'rev-parse','HEAD'],env=env,capture_output=True,check=True).stdout.decode().strip()
            if revision!=args.revision or len(revision)!=40: raise ValueError('current integrated revision mismatch')
            image=subprocess.run(['docker','image','inspect',args.image,'--format','{{.Id}}'],env=env,capture_output=True,check=True).stdout.decode().strip()
            if image!=args.image: raise ValueError('fixture image mismatch')
            retained={
                'native-peer':args.evidence_root/'.capture/analysis/native-direct/claude-local/peer.py',
                'native-runner':args.evidence_root/'.capture/analysis/native-direct/claude-local/run.py',
                'production-runner':args.evidence_root/'.capture/analysis/native-direct/noli-local/run.py',
                'production-driver':args.evidence_root/'.capture/analysis/native-direct/noli-local/driver/src/main.rs',
                'production-peer':args.evidence_root/'.capture/analysis/native-direct/noli-local/peer.py',
                'cch-verifier':args.evidence_root/'.omp/research/cc-2.1.309/offline/verify-cch.py',
                'native-capture':args.evidence_root/'.omp/research/cc-2.1.309/offline/native-capture.json',
                'cc-manifest':args.evidence_root/'.omp/research/cc-2.1.309/artifact/manifest.json',
                'source-provenance':args.evidence_root/'.capture/analysis/native-direct/noli-local/results/source-provenance.json',
                'build-provenance':args.evidence_root/'.capture/analysis/native-direct/noli-local/results/build-provenance.json'}
            # Retained evidence is hashed/read only. No prior runner is invoked: those have fixed outputs/build steps.
            pins=json.loads((FIXTURES/'retained-provenance.json').read_text())['files']
            for path in retained.values():
                pin=pins.get(str(path.relative_to(args.evidence_root)))
                if pin is None or digest(path)!=pin['sha256'] or path.stat().st_size!=pin['bytes']:
                    raise ValueError('retained authoritative runner/evidence pin mismatch')
            manifest.update({'cc_sha256':PIN,'production_sha256':digest(args.production_driver),'source_revision':revision,'build':build,'image':image,'retained':{name:{'path':str(path),'sha256':digest(path)} for name,path in retained.items()},'harness':{p.name:digest(p) for p in HERE.glob('*.py')}})
            manifest['fixture_sha256']={p.name:digest(p) for p in FIXTURES.glob('*.json')}
            config=args.output/'config'; config.mkdir()
            # No inherited Docker/host resolver authority enters this offline
            # profile. The reviewed image independently pins hosts-only NSS.
            resolver=config/'resolv.conf'
            resolver.write_text('# Synthetic offline profile: no upstream nameservers.\n')
            hosts=config/'hosts'
            hosts.write_bytes(OFFLINE_HOSTS)
            manifest['resolver_policy']={'hosts':'private IPv4-localhost profile; files-only NSS in inventoried image','hosts_sha256':digest(hosts),'hosts_content':OFFLINE_HOSTS.decode(),'resolv_conf_sha256':digest(resolver),'unlisted_names':'must not resolve or issue DNS; real native resolver qualification required','bypass':'numeric/explicit network attempts remain subject to the unchanged destination audit'}
            profiles=json.loads((FIXTURES/'profiles.json').read_text())
            selection={'profiles':args.profiles or ['api-key-native','oauth-native','api-key-canonical','oauth-canonical','selected-managed'],'scenarios':args.scenarios or ['baseline']}
            known={'baseline','http-529','http-401','trust-rejected','headers-timeout','connection-close'}|{r['id'] for r in json.loads((FIXTURES/'response-scenarios.json').read_text())['rows']}
            if selection['scenarios']==['all']: selection['scenarios']=sorted(known)
            selection['tools_sha256']=image_provenance['tools_sha256']
            selection['resolv_conf_sha256']=digest(resolver)
            selection['hosts_sha256']=digest(hosts)
            if len(set(selection['profiles']))!=len(selection['profiles']) or len(set(selection['scenarios']))!=len(selection['scenarios']): raise ValueError('duplicate selection')
            if not set(selection['scenarios'])<=known: raise ValueError('unknown scenario; no silent baseline substitution')
            response_profiles={'api-key-native','oauth-native','api-key-canonical','oauth-canonical'}
            if response_profiles.intersection(selection['profiles']) and not args.response_driver: raise ValueError('the four original response profiles require the real composed response driver, not ordinal adapter replay')
            save(config/'selection.json',selection)
            selected_runtime=json.loads((FIXTURES/'selected-runtime.json').read_text())
            save(config/'selected-runtime.json',selected_runtime)
            manifest['selected_runtime_contract']=selected_runtime
            save(config/'profiles.json',profiles)
            save(config/'response-scenarios.json',json.loads((FIXTURES/'response-scenarios.json').read_text()))
            manifest['selected_profiles']=profiles; manifest['selection']=selection
            raw=args.output/'private'; raw.mkdir(mode=0o700)
            resources=profile_resources(selection['profiles'],args.omp_release,args.bridge_release)
            command=['docker','run','--rm','--pull','never','--network','none','--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','--pids-limit','256','--user',f'{os.getuid()}:{os.getgid()}','--env','HOME=/tmp/controller','--env','PYTHONDONTWRITEBYTECODE=1']
            if any(profile in ['native-gzip','native-signer'] for profile in selection['profiles']):
                if not args.signer_driver: raise ValueError('native-gzip/native-signer require independently pinned actual CH1 library-test signer artifact')
                command+=['--sysctl','net.ipv4.ip_unprivileged_port_start=0']
            elif response_profiles.intersection(selection['profiles']) and {'essential-only-egress','analytics401-anonymous-retry'}.intersection(selection['scenarios']):
                command+=['--sysctl','net.ipv4.ip_unprivileged_port_start=0']
            mounts=[(HERE,'/harness',True),(config,'/oracle',True),(args.artifact,'/target',True),(args.production_driver,'/production',True),(retained['native-peer'],'/retained/native-peer.py',True),(raw,'/output',False)]
            mounts.extend([(resolver,'/etc/resolv.conf',True),(hosts,'/etc/hosts',True)])
            if any(profile in ['mtls-native','transport-native'] for profile in selection['profiles']):
                relative='crates/noli-gateway/tests/support/anthropic_transport_cases.py'
                helper=REPOSITORY/relative
                if source_files.get(relative)!=digest(helper): raise ValueError('transport route helper must be included in the same reviewed integrated build record')
                mounts.append((helper,'/transport-cases.py',True))
            mounts += [(retained['cch-verifier'],'/retained/verify-cch.py',True),(retained['native-capture'],'/retained/native-capture.json',True)]
            if all(releases): mounts += [(args.omp_release,'/managed-runtime/'+selected_runtime['release'],True),(args.bridge_release,'/managed-bridge/'+selected_runtime['bridge_release'],True)]
            for name in ['managed','auto','sdk','signer','response']:
                driver=getattr(args,name+'_driver')
                if driver: mounts.append((driver,'/'+name+'-production',True))
            if args.sdk_driver:
                support=REPOSITORY/'crates/noli-gateway/tests/support'
                mounts.append((support,str(support),True))
            for source,target,readonly in mounts:
                if ',' in str(source): raise ValueError('Docker mount path contains comma')
                command+=['--mount',f'type=bind,src={source},dst={target}'+(',readonly' if readonly else '')]
            manifest['container_base_argv']=command
            capture_profiles(command,image,selection,resources,env,raw,manifest,args.output/'provenance.json')
        code=int((raw/'comparison-exit').read_text())
        if code not in [1,2]: raise ValueError('invalid or missing comparison result')
        for name,path in retained.items():
            if digest(path)!=manifest['retained'][name]['sha256']: raise ValueError('retained evidence changed during campaign')
        # Public index contains only status and hashes. Raw request/headers/content/state remain private synthetic evidence.
        diff=json.loads((raw/'diff.json').read_text())
        manifest['status']='compared-with-open-qualification' if code==2 else 'mismatch'
        manifest['rows']=[{k:r[k] for k in ['profile','scenario','status','row_passed'] if k in r} for r in diff['rows']]
        manifest.update(index_artifacts(raw,args.output))
        if manifest['artifact_index']['status']!='complete': raise ValueError('unsafe or incomplete private artifact index')
        save(args.output/'provenance.json',manifest)
        print(campaign_token(code,diff))
        return code
    except Exception as error:
        manifest['status']='failed'; manifest['failure_class']=type(error).__name__
        raw=args.output/'private'
        if (raw.exists() or raw.is_symlink()) and 'artifact_index' not in manifest:
            manifest.update(index_artifacts(raw,args.output))
        save(args.output/'provenance.json',manifest)
        (args.output/'private-failure.txt').write_text(str(error))
        print('PARITY_CAMPAIGN_FAILED '+type(error).__name__,file=sys.stderr)
        return 1


if __name__=='__main__': raise SystemExit(main())
