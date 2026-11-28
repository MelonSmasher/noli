"""Public tooling inventory only; never imports or executes CC/Noli.
The supplied immutable image is a dependency, not a claimed historical rebuild.
"""
from pathlib import Path
import argparse
import hashlib
import importlib.metadata
import json
import os
import platform
import re
import subprocess
import sys


def digest(path):
    result=hashlib.sha256()
    with path.open('rb') as stream:
        while data:=stream.read(1024*1024): result.update(data)
    return result.hexdigest()


def retain_license(source,directory):
    name=hashlib.sha256(str(source).encode()).hexdigest()+'.txt'
    data=source.read_bytes(); (directory/name).write_bytes(data)
    return {'source':str(source),'file':name,'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest()}


def python_inventory(pins,licenses):
    python_closure={}; python_names={}
    for installed in importlib.metadata.distributions():
        metadata=installed.metadata; name=metadata['Name']; files={}; notices=[]
        identity=re.sub(r'[-_.]+','-',name).lower()
        if identity in python_names: raise ValueError('duplicate Python distribution identity: '+name)
        python_names[identity]=name
        for file in installed.files or []:
            path=Path(installed.locate_file(file))
            if not path.is_file(): continue
            files[str(file)]=digest(path)
            if any(word in path.name.lower() for word in ['license','copying','copyright','notice']): notices.append(retain_license(path,licenses))
        python_closure[name]={'version':installed.version,'files_sha256':files,'file_manifest_available':installed.files is not None,'license_expression':metadata.get('License-Expression'),'license_metadata':metadata.get('License'),'license_classifiers':[value for value in metadata.get_all('Classifier',[]) if value.startswith('License ::')],'project_urls':metadata.get_all('Project-URL',[]),'license_notices':notices}
    packages={}
    for name,version in pins.items():
        identity=re.sub(r'[-_.]+','-',name).lower()
        if identity not in python_names: raise ValueError('pinned fixture package missing: '+name)
        installed=python_closure[python_names[identity]]
        if installed['version']!=version: raise ValueError('pinned fixture package version mismatch: '+name)
        packages[name]=installed
    return python_closure,packages


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,default=Path('/oracle-tools.json'))
    # Only public inventory/notices; the outer preparation directory stays 0700.
    os.umask(0o022)
    parser.add_argument('--licenses',type=Path,default=Path('/oracle-licenses'))
    parser.add_argument('--prepared',action='store_true')
    args=parser.parse_args()
    inputs=json.loads(Path('/oracle-preparation/image-inputs.json').read_text())
    args.licenses.mkdir(mode=0o755)
    python_closure,packages=python_inventory(inputs['python_packages'],args.licenses)
    debian_closure={}
    installed_packages=subprocess.run(['dpkg-query','-W','-f=${binary:Package}\t${Version}\t${source:Package}\t${source:Version}\n'],capture_output=True,check=True).stdout.decode().splitlines()
    for line in installed_packages:
        name,version,source,source_version=line.split('\t')
        files=subprocess.run(['dpkg-query','-L',name],capture_output=True,check=True).stdout.decode().splitlines()
        debian_closure[name]={'version':version,'source_package':source,'source_version':source_version,'files_sha256':{file:digest(Path(file)) for file in files if Path(file).is_file()},'copyright_notices':[retain_license(Path(file),args.licenses) for file in files if file.endswith('/copyright') and Path(file).is_file()]}
    if args.prepared:
        for artifact in inputs['debs']:
            package=artifact['name'].split('_',1)[0]
            version=subprocess.run(['dpkg-query','-W','-f=${Version}',package],capture_output=True,check=True).stdout.decode()
            if version!=artifact['version']: raise ValueError('prepared Debian package version mismatch: '+package)
    # Rootfs coverage includes unowned CPython, stdlib, shared libraries and /lab
    # sources, not merely the three named Python distributions. Never follow links.
    excluded={'/proc','/sys','/dev','/oracle-preparation','/oracle-inventory',str(args.output),str(args.licenses),'/etc/hostname','/etc/hosts','/etc/resolv.conf'}
    rootfs={}; notices=[]
    def fail(error): raise error
    for root,dirs,files in os.walk('/',followlinks=False,onerror=fail):
        dirs[:]=[name for name in dirs if str(Path(root)/name) not in excluded]
        for name in [*dirs,*files]:
            path=Path(root)/name
            if str(path) in excluded: continue
            if path.is_symlink(): rootfs[str(path)]={'symlink':os.readlink(path)}
            elif path.is_file():
                rootfs[str(path)]={'bytes':path.stat().st_size,'sha256':digest(path)}
                if any(word in path.name.lower() for word in ['license','copying','copyright','notice']) or str(path).startswith('/usr/share/common-licenses/'):
                    notices.append(retain_license(path,args.licenses))
    tools={name:entry for name,entry in debian_closure.items() if name.split(':',1)[0] in ['strace','libunwind8','libxxhash0','libdbus-1-3','libsystemd0','libc6','liblzma5']}
    record={'schema':2,'python':sys.version,'platform':platform.platform(),'packages':packages,'tools':tools,'python_closure':python_closure,'debian_closure':debian_closure,'rootfs_files':rootfs,'rootfs_exclusions':sorted(excluded),'rootfs_exclusion_reason':'kernel/runtime mounts, container-generated host identities, and explicitly mounted preparation/output, not image dependency bytes','license_notices':notices,'license_status':'actual installed notices/metadata retained, including missing license identities as null; not legal-compliance, redistribution clearance, historical acquisition or deterministic-rebuild proof','inputs':inputs}
    args.output.write_text(json.dumps(record,indent=2)+'\n')


if __name__=='__main__': main()
