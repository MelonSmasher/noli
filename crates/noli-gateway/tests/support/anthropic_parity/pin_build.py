#!/usr/bin/env python3
"""Record a completed reviewed build from its actual Cargo JSON output; never builds.
Invoke immediately after the coordinator's integrated build, not against historical artifacts.
"""
from pathlib import Path
import argparse
import hashlib
import json
import os
import subprocess

HERE=Path(__file__).resolve().parent
REPOSITORY=HERE.parents[4]


def sha(path):
    h=hashlib.sha256()
    with path.open('rb') as stream:
        while data:=stream.read(1024*1024): h.update(data)
    return h.hexdigest()


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--cargo-log',required=True,type=Path)
    p.add_argument('--rustc-version',required=True,type=Path,help='actual rustc -Vv output retained by coordinator')
    p.add_argument('--target',required=True,choices=['anthropic_parity_oracle','anthropic_managed_parity','noli_server','noli_gateway','anthropic'])
    p.add_argument('--revision',required=True)
    p.add_argument('--output',required=True,type=Path)
    a=p.parse_args()
    records=[]
    for line in a.cargo_log.read_text().splitlines():
        try: records.append(json.loads(line))
        except ValueError: pass
    if not any(r.get('reason')=='build-finished' and r.get('success') is True for r in records): raise ValueError('successful Cargo build-finished record required')
    artifacts=[r for r in records if r.get('reason')=='compiler-artifact' and r.get('target',{}).get('name')==a.target and r.get('executable')]
    if len(artifacts)!=1: raise ValueError('one exact test executable artifact required')
    artifact=artifacts[0]
    executable=Path(artifact['executable']).resolve(strict=True)
    target_source=Path(artifact['target']['src_path']).resolve(strict=True)
    if not target_source.is_relative_to(REPOSITORY): raise ValueError('Cargo artifact belongs to another source tree')
    env={'PATH':'/usr/bin:/bin','LANG':'C.UTF-8'}
    revision=subprocess.run(['git','-C',str(REPOSITORY),'rev-parse','HEAD'],env=env,capture_output=True,check=True).stdout.decode().strip()
    if revision!=a.revision or len(revision)!=40: raise ValueError('exact reviewed integrated revision mismatch')
    paths=subprocess.run(['git','-C',str(REPOSITORY),'ls-files','-z','--','Cargo.toml','Cargo.lock','crates'],env=env,capture_output=True,check=True).stdout.split(b'\0')
    source_files={os.fsdecode(path):sha(REPOSITORY/os.fsdecode(path)) for path in paths if path}
    record={'source_revision':revision,'executable':str(executable),'executable_sha256':sha(executable),'cargo_lock_sha256':sha(REPOSITORY/'Cargo.lock'),'toolchain':a.rustc_version.read_text(),'toolchain_record_sha256':sha(a.rustc_version),'features':artifact.get('features',[]),'cargo_log_sha256':sha(a.cargo_log),'cargo_artifact':artifact,'source_files':source_files,'boundary':'build record and current bytes; coordinator attests log was generated immediately from this reviewed source, not deployment parity'}
    os.umask(0o077)
    with a.output.open('x') as output: json.dump(record,output,indent=2); output.write('\n')
    print(executable)


if __name__=='__main__': main()
