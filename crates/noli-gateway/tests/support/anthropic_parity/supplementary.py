"""Complementary real producer workloads, never substituted for native parity.
Both bind the same installed ELF/SDK/bridge as the real-adapter managed campaign.
"""
from pathlib import Path
import json
from runtime import environment, invocations, seeds
from audit import audit, ports


def run(kind,directory,traced,identity):
    if kind=='auto':
        executable='/auto-production'
        tests=['auto_model::tests::auto_model_actual_native_bundled_selection_and_restart']
    elif kind=='direct-sdk':
        executable='/sdk-production'
        tests=['managed_identity_is_owned_by_gateway_across_resume','managed_cache_controls_preserve_prefixes_across_resume']
    elif kind=='helpers':
        executable='/auto-production'
        tests=['background::production_fixture::actual_anthropic_title_commit_roles_budgets_and_terminal_usage','auto_model::tests::auto_model_actual_anthropic_judge_role_budget_and_terminal_usage']
    else: raise ValueError('unknown supplementary producer boundary')
    boundaries={'auto':'actual Runtime/title/Judge/native lifecycle with scripted executor; NOT actual upstream adapter','direct-sdk':'actual selected SDK consumer through production gateway boundary; NOT installed-bridge/composed/native CC equality','helpers':'genuine Rust title/commit/Judge constructors through executor and actual adapter; NOT selected native SDK producer or unchanged CC equality'}
    report={'boundary':boundaries[kind],
            'selected_runtime':identity,'invocations':[],'status':'failed','native_match':'not-established'}
    for index,name in enumerate(tests):
        invocation=directory/str(index); invocation.mkdir()
        home=Path('/tmp/parity')/(kind+'-home-'+str(index)); home.mkdir()
        env={'PATH':'/usr/local/bin:/usr/bin:/bin','HOME':str(home),'XDG_CONFIG_HOME':str(home),'TMPDIR':'/tmp','LANG':'C.UTF-8',**environment(identity)}
        command=[executable,*([] if kind=='helpers' else ['--ignored']),'--exact',name,'--nocapture','--test-threads=1']
        row=traced(command,env,invocation,timeout=240)
        stdout=(invocation/'stdout').read_text(errors='replace')
        row['one_test_executed']='1 passed' in stdout and '0 passed' not in stdout
        row['selected_runtime_validation_sha256']=identity['validation_sha256']
        seeded={}; row['findings']=[]
        if kind=='auto':
            try:
                records=[json.loads(line.split('ANTHROPIC_AUTO_RUNTIME ',1)[1]) for line in stdout.splitlines() if 'ANTHROPIC_AUTO_RUNTIME ' in line]
                row['seeded_runtime_records']=records
                if len(records)!=1: raise ValueError('one actual measured Auto seeded-runtime record required')
                seeded=seeds(records,identity)
            except (ValueError,KeyError) as error: row['findings'].append(str(error))
        row['runtime_execution']=invocations(invocation/'network.trace.gz',identity,seeded)
        marker={'auto':'ANTHROPIC_AUTO_DESTINATIONS ','direct-sdk':'ANTHROPIC_DIRECT_SDK_RUNTIME ','helpers':'ANTHROPIC_HELPER_RUNTIME '}[kind]
        try:
            destinations=[json.loads(line.split(marker,1)[1]) for line in stdout.splitlines() if marker in line]
            if len(destinations)!=(2 if kind=='helpers' else 1): raise ValueError('exact independently scripted destination record count required')
            if kind=='helpers':
                scenario,dispatches=('actual_rust_title_commit',2) if index==0 else ('actual_rust_auto_judge',1)
                if sorted(record.get('subscription') for record in destinations)!=[False,True] or any(record.get('scenario')!=scenario or record.get('dispatches')!=dispatches for record in destinations): raise ValueError('both actual helper channels and exact dispatch counts required')
            if kind=='direct-sdk' and destinations[0].get('test')!=name: raise ValueError('scripted SDK destination record belongs to another test')
            row['producer_records']=destinations
            row['egress']=audit(invocation/'network.trace.gz',ports([origin for record in destinations for origin in record['allowed_origins']]),command[0],[path for record in destinations for path in record['allowed_unix_paths']])
        except (ValueError,KeyError) as error:
            row['findings'].append(str(error)); row['egress']={'passed':False,'issues':['scripted destination contract missing']}
        row['source_assertion']='passed' if row['exit_code']==0 and row['one_test_executed'] and row['egress']['passed'] else 'failed'
        observed=row['runtime_execution']
        if observed['mismatched_runtime_executions'] or row['findings']: row['source_assertion']='failed'
        if kind=='auto' and not observed['selected_seeded_elf_executed']: row['source_assertion']='failed'
        if kind=='direct-sdk' and not observed['selected_elf_executed']: row['source_assertion']='failed'
        if kind=='direct-sdk' and (not observed['selected_bun_mode_executed'] or not any(item['selected_sdk_path_present'] for item in observed['executions'] if item['selected_elf'])): row['source_assertion']='failed'
        if kind=='auto':
            row['success_token']='CERTIFIED_NATIVE_MEASURED_AUTO_OK' in stdout
            if not row['success_token']: row['source_assertion']='failed'
        report['invocations'].append(row)
    if all(row['source_assertion']=='passed' for row in report['invocations']): report['status']='supplementary-production-observed'
    (directory/'supplementary.json').write_text(json.dumps(report,indent=2)+'\n')
    return report
