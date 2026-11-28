"""Bind replay inputs to fresh recorder artifacts, not to an invented CLI identity.
Header parsing/filtering and body-transform validation are performed by the Rust
caller before dispatch. These descriptors are provenance, never parity results.
"""
from pathlib import Path
import hashlib
import json
import re


def synthetic_identity(value):
    """Validate fixture inputs, never learn authenticated identity from a capture."""
    if not isinstance(value,dict) or set(value)!={'account_uuid','device_id','session_id'}:
        raise ValueError('explicit synthetic account/device/session required')
    for key in ['account_uuid','session_id']:
        if not isinstance(value[key],str) or not re.fullmatch(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}',value[key]):
            raise ValueError('synthetic identity requires canonical UUIDs')
    if not isinstance(value['device_id'],str) or not re.fullmatch(r'[0-9a-f]{64}',value['device_id']):
        raise ValueError('synthetic identity requires hex64 device')
    return dict(value)


def native_profile(home, identity):
    """Seed only a freshly created fixture HOME before the unchanged CLI starts.

    QH reads userID; gn reads oauthAccount.accountUuid. Dir selects the global
    file *inside* CLAUDE_CONFIG_DIR. --session-id is the native CLI session owner.
    None of these values is obtained from request JSON or HTTP headers.
    """
    identity=synthetic_identity(identity)
    home=Path(home)
    config=home/'.claude'
    config.mkdir()  # Refuse reuse of an existing profile, including symlinks.
    with (config/'.claude.json').open('x') as stream:
        json.dump({'hasCompletedOnboarding':True,'numStartups':1,
                   'userID':identity['device_id'],
                   'oauthAccount':{'accountUuid':identity['account_uuid']}},stream)
    return {'CLAUDE_CONFIG_DIR':str(config)}, ['--session-id',identity['session_id']]

LIMIT=8*1024*1024


def digest(data): return hashlib.sha256(data).hexdigest()


def bounded(path,limit):
    with path.open('rb') as stream: data=stream.read(limit+1)
    if len(data)>limit: raise ValueError('caller artifact exceeds bound')
    return data


def production_input(target, native, ordinal, *, producer='native-passthrough', auth='api-key', transform='identity'):
    if producer not in ['native-passthrough','canonical'] or auth not in ['api-key','oauth']:
        raise ValueError('unsupported replay producer/auth owner')
    if type(ordinal) is not int or not 0<=ordinal<64: raise ValueError('invalid native caller ordinal')
    target=Path(target); native=Path(native)
    if not native.is_dir(): raise ValueError('missing native capture directory')
    data=bounded(target,LIMIT)
    result={'schema':1,'input_sha256':digest(data)}
    paths=[native/f'request-{ordinal}.{suffix}' for suffix in ['http','json','body']]
    present=[]
    # Inspect entries without following links; only ENOENT is absence. Other
    # lookup errors propagate rather than authorizing a synthetic replay.
    for path in paths+[native/f'attempt-{ordinal}.json',native/f'attempt-{ordinal}.partial.http']:
        try: path.lstat()
        except FileNotFoundError: present.append(False)
        else: present.append(True)
    if not any(present):
        # Only a genuine pre-HTTP failure may use the separately labelled control.
        # Partial recorder artifacts are never silently turned into this control.
        result.update(profile='synthetic-production-only-native-http-absent',ordinal=ordinal,capture_directory=str(native))
        return result
    if not all(present[:3]): raise ValueError('incomplete native caller capture')
    wire,metadata,entity=[bounded(path,limit) for path,limit in zip(paths,[LIMIT+262144,262144,LIMIT])]
    request=json.loads(metadata)
    if (not isinstance(request,dict) or type(request.get('ordinal')) is not int or request.get('ordinal')!=ordinal or
        request.get('wire_file')!=paths[0].name or request.get('body_file')!=paths[2].name or
        request.get('endpoint_family')!='inference'):
        raise ValueError('native caller request ordinal/family binding mismatch')
    if producer=='canonical': profile='canonical-fresh-native-body'
    elif producer=='native-passthrough' and auth=='api-key': profile='matched-native-caller'
    elif producer=='native-passthrough' and auth=='oauth': profile='subscription-fresh-native-body-account-owned-identity'
    else: raise ValueError('unsupported replay producer/auth owner')
    result.update(profile=profile,ordinal=ordinal,capture_directory=str(native),
                  http_sha256=digest(wire),metadata_sha256=digest(metadata),entity_sha256=digest(entity),
                  body_transform=transform)
    return result
