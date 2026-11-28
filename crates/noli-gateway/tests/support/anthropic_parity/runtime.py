"""One immutable selected-release identity contract shared by every producer lane.
Only explicit mounted release paths are accepted; no PATH Bun or ambient selection.
"""
from pathlib import Path
import hashlib
import json
from audit import trace_lines

def paths(release,bridge_release):
    if any(Path(name).name!=name for name in [release,bridge_release]): raise ValueError('selected release identity is not a basename')
    runtime=Path('/managed-runtime')/release
    bridge=Path('/managed-bridge')/bridge_release
    return runtime,bridge,runtime/'sdk/node_modules/@oh-my-pi/pi-coding-agent'


def digest(path):
    h=hashlib.sha256()
    with path.open('rb') as stream:
        while chunk:=stream.read(65536): h.update(chunk)
    return h.hexdigest()


def tree_digest(root):
    if root.is_symlink() or not root.is_dir(): raise ValueError('selected package root must be a real directory')
    files=[]
    for path in root.rglob('*'):
        if path.is_symlink(): raise ValueError('selected runtime package contains symlink')
        if path.is_file(): files.append(path)
        elif not path.is_dir(): raise ValueError('selected runtime package contains special file')
    h=hashlib.sha256()
    for path in sorted(files,key=lambda p:p.relative_to(root).as_posix()):
        name=path.relative_to(root).as_posix().encode()
        h.update(len(name).to_bytes(8,'little')); h.update(name)
        h.update(path.stat().st_size.to_bytes(8,'little'))
        with path.open('rb') as stream:
            while chunk:=stream.read(65536): h.update(chunk)
    return h.hexdigest()


def validate():
    pins=json.loads(Path('/oracle/selected-runtime.json').read_text())
    runtime,bridge,sdk=paths(pins['release'],pins['bridge_release'])
    observed={'release':pins['release'],'bridge_release':pins['bridge_release'],'binary':str(runtime/'omp'),'sdk':str(sdk),'bridge':str(bridge),'binary_sha256':digest(runtime/'omp'),'packages_sha256':{},'files_sha256':{}}
    if (runtime/'omp').is_symlink() or observed['binary_sha256']!=pins['binary_sha256']: raise ValueError('selected ELF identity mismatch')
    for name,expected in pins['package_tree_sha256'].items():
        actual=tree_digest(runtime/'sdk/node_modules/@oh-my-pi'/name)
        observed['packages_sha256'][name]=actual
        if actual!=expected: raise ValueError('selected package identity mismatch: '+name)
    observed['bridge_sha256']=tree_digest(bridge)
    if observed['bridge_sha256']!=pins['bridge_tree_sha256']: raise ValueError('selected bridge identity mismatch')
    for relative,key in [('sdk-ready.json','sdk_ready_sha256'),('sdk/bun.lock','bun_lock_sha256'),('sdk/official-package.tgz','official_package_tgz_sha256')]:
        path=runtime/relative
        if path.is_symlink(): raise ValueError('selected runtime metadata contains symlink')
        actual=digest(path); observed['files_sha256'][relative]=actual
        if actual!=pins[key]: raise ValueError('selected runtime release metadata mismatch: '+relative)
    version=json.loads((sdk/'package.json').read_text()).get('version')
    if version!=pins['version']: raise ValueError('selected SDK package version mismatch')
    observed['sdk_version']=version
    observed['validation_sha256']=hashlib.sha256(json.dumps(observed,sort_keys=True,separators=(',',':')).encode()).hexdigest()
    observed['closure']='seven named primary producer packages plus bridge, not full transitive third-party closure'
    return observed


def environment(identity):
    runtime,bridge,sdk=paths(identity['release'],identity['bridge_release'])
    if identity['binary']!=str(runtime/'omp') or identity['sdk']!=str(sdk) or identity['bridge']!=str(bridge): raise ValueError('divergent producer runtime paths')
    return {'NOLI_PARITY_OMP_RELEASE':str(runtime),'NOLI_PARITY_BRIDGE_RELEASE':str(bridge),
            'NOLI_NATIVE_TEST_OMP':identity['binary'],'NOLI_NATIVE_TEST_OMP_SHA256':identity['binary_sha256'],
            'NOLI_NATIVE_TEST_SDK':identity['sdk'],'NOLI_NATIVE_TEST_BRIDGE':identity['bridge'],
            'NOLI_OMP_SDK_ROOT':identity['sdk']}


def seeds(records, identity):
    expected={'source_binary':identity['binary'],'source_sdk_root':identity['sdk'],'source_bridge_root':identity['bridge'],
              'binary_sha256':identity['binary_sha256'],'runtime_version':identity['sdk_version'],
              'bridge_version':identity['bridge_release'].rsplit('-',1)[0],'bridge_commit':identity['bridge_release'].rsplit('-',1)[1],
              'packages_sha256':identity['packages_sha256'],'bridge_sha256':identity['bridge_sha256']}
    result={}
    for record in records:
        if record.get('scenario')!='scripted_executor_native_auto' or any(record.get(key)!=value for key,value in expected.items()): raise ValueError('actual seeded producer identity differs from selected release')
        for key in ['binary','sdk_root','bridge_root']:
            path=Path(record.get(key,''))
            if not path.is_absolute() or not path.is_relative_to('/tmp'): raise ValueError('seeded producer path is not isolated')
        binary=record['binary']
        if binary in result: raise ValueError('duplicate seeded runtime identity')
        result[binary]=record
    return result


def invocations(trace, identity, seeded=None):
    import re
    pending={}
    seeded=seeded or {}
    executions=[]
    for line in trace_lines(trace):
        parts=line.split(None,1)
        pid=parts[0] if parts and parts[0].isdigit() else 'main'
        content=parts[1] if pid!='main' and len(parts)==2 else line
        if 'execve(' in content and '<unfinished ...>' in content:
            pending[pid]=content.split('<unfinished ...>',1)[0]
            continue
        if '<... execve resumed>' in content:
            content=pending.pop(pid,'')+content.split('<... execve resumed>',1)[1]
        if 'execve(' not in content or not content.rstrip().endswith('= 0'): continue
        match=re.search(r'execve\("([^"\n]+)"',content)
        if not match: continue
        path=match.group(1)
        executions.append({'executable':path,'selected_elf':path==identity['binary'],'selected_seeded_elf':path in seeded,'bun_mode':'"BUN_BE_BUN=1"' in content,'selected_sdk_path_present':identity['sdk'] in content,'trace':content})
    selected=[row for row in executions if row['selected_elf']]
    mismatched=[row for row in executions if Path(row['executable']).name in ['bun','omp','binary'] and not row['selected_elf'] and not row['selected_seeded_elf']]
    return {'executions':executions,'selected_elf_executed':bool(selected),'selected_seeded_elf_executed':any(row['selected_seeded_elf'] for row in executions),'selected_bun_mode_executed':any(row['bun_mode'] for row in selected),'mismatched_runtime_executions':mismatched}
