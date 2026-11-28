"""Fail-closed destination audit. Descriptor numbers never identify sockets globally.
Trace -yy supplies the current descriptor identity at each network operation. Tables
are per process (shared only by observed CLONE_FILES); lifecycle events invalidate
reused numbers. Opaque destination pointers, unknown operations and unsupported fd
transfers fail closed; terminal success cannot recover missing operation/arguments.
"""
from pathlib import Path
import json
import gzip
import re
from urllib.parse import urlsplit


TRACE_SYSCALLS = '%network,%process,write,writev,sendfile,splice,tee,vmsplice,copy_file_range,close,close_range,dup,dup2,dup3,fcntl,unshare,io_uring_setup,io_uring_enter,io_uring_register'
TRACE_LIMIT = 128 * 1024 * 1024
TRACE_LINE_LIMIT = 1024 * 1024
TRACE_RECORD_LIMIT = 524288


def trace_lines(path):
    """Read complete raw or losslessly compressed evidence with bounded expansion."""
    opener=gzip.open if path.suffix=='.gz' else open
    count=0; records=0
    with opener(path,'rb') as stream:
        while raw:=stream.readline(TRACE_LINE_LIMIT+1):
            count+=len(raw)
            records+=1
            if records>TRACE_RECORD_LIMIT: raise ValueError('trace record limit reached')
            if count>TRACE_LIMIT or len(raw)>TRACE_LINE_LIMIT:
                raise ValueError('trace expansion or line limit reached')
            if not raw.endswith(b'\n'): raise ValueError('incomplete trace line')
            yield raw.decode('utf-8').rstrip('\n')


def ports(origins):
    result=set()
    for origin in origins:
        parsed=urlsplit(origin)
        if parsed.scheme not in ['http','https'] or parsed.hostname not in ['127.0.0.1','localhost','::1'] or parsed.username or parsed.password or parsed.port is None or parsed.path not in ['','/'] or parsed.query or parsed.fragment:
            raise ValueError('scripted origin is not an explicit loopback HTTP endpoint')
        result.add(parsed.port)
    if not result: raise ValueError('independently owned scripted endpoint identities missing')
    return result


def arguments(text):
    """Split syscall arguments, not commas in decoded buffers/structures/annotations."""
    result=[]; start=0; nesting=[]; quoted=False; escaped=False; annotation=False
    for index,char in enumerate(text):
        if quoted:
            if escaped: escaped=False
            elif char=='\\': escaped=True
            elif char=='"': quoted=False
            continue
        if annotation:
            if char=='>' and (index+1==len(text) or text[index+1] in ',)]' or text.startswith('(deleted)',index+1)): annotation=False
            continue
        if char=='"': quoted=True
        elif char=='<' and index and text[index-1].isdigit(): annotation=True
        elif char in '([{': nesting.append(char)
        elif char in ')]}':
            if nesting: nesting.pop()
        elif char==',' and not nesting:
            result.append(text[start:index].strip()); start=index+1
    result.append(text[start:].strip())
    return result


def descriptor(text):
    match=re.fullmatch(r'(\d+)(?:<(.+)>(?:\(deleted\))?)?',text.strip())
    return (int(match[1]),match[2]) if match else (None,None)


def socket_identity(annotation):
    if not annotation: return None
    # Connected TCP annotations have endpoints instead of inode numbers. For Unix
    # sockets, retain the local inode, which is stable across connect and dup.
    match=re.match(r'UNIX[^:]*:\[(\d+)',annotation)
    return ('unix',match[1]) if match else ('annotation',annotation)


def destination(text,allowed_ports,allowed_unix_paths):
    families=re.findall(r'(?:sa_family|sin6_family|sin_family)=([A-Z0-9_]+)',text)
    if families==['AF_UNIX']:
        match=re.search(r'sun_path=("(?:[^"\\]|\\.)*")',text)
        try: path=json.loads(match[1]) if match else None
        except ValueError: path=None
        return path in allowed_unix_paths,('unix-path',path)
    if len(families)!=1 or families[0] not in ['AF_INET','AF_INET6']: return False,None
    port=re.search(r'sin(?:6)?_port=htons\((\d+)\)',text)
    address=re.search(r'inet_addr\("([^"\n]+)"\)|inet_pton\(AF_INET6, "([^"\n]+)"',text)
    if not port or not address: return False,None
    address=address[1] or address[2]
    return address in ['127.0.0.1','::1'] and int(port[1]) in allowed_ports,('inet',address,int(port[1]))


def annotated_destination(annotation,expected):
    if not annotation or not expected: return False
    if expected[0]=='unix-path': return annotation.startswith('UNIX')
    if expected[0]=='ipc': return socket_identity(annotation)==expected[1]
    if expected[0]=='accepted': return annotation==expected[1]
    if expected[0]!='inet': return False
    address,port=expected[1:]
    remote=annotation.rsplit('->',1)[-1].rstrip(']')
    return remote in [f'{address}:{port}',f'[{address}]:{port}'] and annotation.startswith(('TCP:','UDP:','TCPv6:','UDPv6:'))


def member(text,name):
    if not text.startswith('{') or not text.endswith('}'): return None
    values=[field.split('=',1)[1] for field in arguments(text[1:-1]) if field.startswith(name+'=')]
    return values[0] if len(values)==1 else None


def message_addresses(name,args):
    if len(args)<2: return None
    if name=='sendmsg':
        address=member(args[1],'msg_name')
        return [address] if address is not None else None
    batch=args[1]
    if not batch.startswith('[') or not batch.endswith(']') or len(args)<3 or not args[2].isdigit(): return None
    messages=arguments(batch[1:-1]) if batch[1:-1].strip() else []
    if len(messages)!=int(args[2]): return None
    addresses=[]
    for message in messages:
        header=member(message,'msg_hdr')
        address=member(header,'msg_name') if header is not None else None
        if address is None: return None
        addresses.append(address)
    return addresses


def local_resolution(name,args,result,annotation,current):
    """Recognize non-provider resolver operations, never authorize later sends."""
    if not current or current.get('identity')!=socket_identity(annotation): return None
    spec=current.get('socket',[])
    if len(spec)!=3: return None
    family,kind,protocol=spec; kind=kind.split('|')[0]
    if name=='connect' and len(args)==3:
        if family=='AF_UNIX' and kind=='SOCK_STREAM' and protocol=='0' and args[1]=='{sa_family=AF_UNIX, sun_path="/var/run/nscd/socket"}' and result.startswith('-1 ENOENT '):
            return 'absent-local-nscd; no connection or payload'
        _,target=destination(args[1],set(),set())
        if family in ['AF_INET','AF_INET6'] and kind=='SOCK_DGRAM' and protocol in ['IPPROTO_IP','IPPROTO_UDP'] and result=='0' and target==('inet','127.0.0.1' if family=='AF_INET' else '::1',0):
            return 'loopback-UDP-port-zero-address-selection; no payload authorized'
    if name=='sendto' and family=='AF_NETLINK' and kind=='SOCK_RAW' and protocol=='NETLINK_ROUTE' and current.get('netlink_bound') and len(args)==6:
        query=r'\[\{nlmsg_len=20, nlmsg_type=RTM_GETADDR, nlmsg_flags=NLM_F_REQUEST\|NLM_F_DUMP, nlmsg_seq=\d+, nlmsg_pid=0\}, \{ifa_family=AF_UNSPEC, \.\.\.\}\]'
        if re.fullmatch(r'NETLINK:\[ROUTE:\d+\]',annotation or '') and re.fullmatch(query,args[1]) and args[2:]==['20','0','{sa_family=AF_NETLINK, nl_pid=0, nl_groups=00000000}','12'] and result=='20':
            return 'namespace-kernel-RTM_GETADDR; read-only address enumeration'
    return None


def audit(trace,allowed_ports,root_command=None,allowed_unix_paths=()):
    pending={}; records=[]; issues=[]; attempts=[]; ipc=0; tables={}
    resumed={}; groups={}; clean_shutdowns={}; shutdown_closes=[]; unknown=[]
    allowed_unix_paths=set(allowed_unix_paths)
    if any(not Path(path).is_absolute() or not Path(path).is_relative_to('/tmp') for path in allowed_unix_paths): raise ValueError('scripted Unix path is not isolated')
    for index,raw in enumerate(trace_lines(trace)):
        fields=raw.split(None,1)
        pid=fields[0] if fields and fields[0].isdigit() else 'main'
        line=fields[1] if pid!='main' and len(fields)==2 else raw
        if line.startswith('???('):
            unknown.append({'pid':pid,'line_index':index,'trace':line})
        if '<unfinished ...>' in line:
            if pid in pending: issues.append('overlapping unfinished syscall records')
            pending[pid]=(index,line.split('<unfinished ...>',1)[0]); continue
        if '<... ' in line and ' resumed>' in line:
            if pid not in pending: issues.append('resumed syscall without its start'); continue
            began,prefix=pending.pop(pid)
            call=re.match(r'([a-zA-Z0-9_]+)\(',prefix)
            if not call or not line.startswith('<... '+call[1]+' resumed>'):
                issues.append('resumed syscall differs from its start'); continue
            resumed[index]=began
            line=prefix+line.split(' resumed>',1)[1]
            # Children may run before clone returns in the parent. Install their
            # inherited table at clone entry, not after their first network call.
            if re.match(r'(?:clone3?|fork|vfork)\(',line): index=began
        records.append((index,pid,line))
    records.sort(key=lambda item:item[0])
    if pending: issues.append('unfinished syscall records; trace completeness unavailable')
    if unknown: issues.append('unknown syscall operation/arguments; trace completeness unavailable')
    roots=[(pid,line) for _,pid,line in records if line.startswith('execve(') and line.rstrip().endswith('= 0') and (root_command is None or line.startswith('execve('+json.dumps(root_command)+','))]
    root_pid=roots[0][0] if roots else None
    active={pid for _,pid,line in records if re.match(r'[a-zA-Z0-9_]+\(',line)}|set(pending)|{entry['pid'] for entry in unknown}
    terminal={pid for _,pid,line in records if re.fullmatch(r'\+\+\+ (?:exited with \d+|killed by [A-Z0-9]+(?: \(core dumped\))?) \+\+\+',line)}
    exit_codes={pid:int(match[1]) for _,pid,line in records if (match:=re.fullmatch(r'\+\+\+ exited with (\d+) \+\+\+',line))}
    last_calls={pid:index for index,pid,line in records if re.match(r'[a-zA-Z0-9_]+\(',line)}
    terminals_complete=bool(root_pid and root_pid in terminal and active<=terminal)
    complete=terminals_complete and not pending and not unknown
    if not roots: issues.append('successful root exec required')
    if not terminals_complete: issues.append('terminal records for every observed tracee required')
    for index,pid,line in records:
        match=re.match(r'([a-zA-Z0-9_]+)\((.*)\)\s+=\s+(.+)$',line)
        if not match: continue
        name,text,result=match.groups(); args=arguments(text)
        table=tables.setdefault(pid,{})
        fd,annotation=descriptor(args[0]) if args else (None,None)
        group=groups.setdefault(pid,pid)
        if result.startswith('?'):
            if result=='?' and name in ['exit','exit_group'] and len(args)==1 and re.fullmatch(r'-?\d+',args[0]) and exit_codes.get(pid)==(int(args[0])&255):
                if name=='exit_group' and int(args[0])==0: clean_shutdowns[group]=index
                continue
            # A resumed close of a decoded local file cannot send network data.
            # Require the observed thread-group shutdown to interrupt this call,
            # and never let an uncertain socket close preserve fd authorization.
            if (result=='?' and name=='close' and len(args)==1 and fd is not None
                    and annotation and annotation.startswith('/') and fd not in table
                    and complete and exit_codes.get(pid)==0 and last_calls.get(pid)==index
                    and all(exit_codes.get(member)==0 for member,owner in groups.items() if owner==group)
                    and index in resumed and resumed[index]<clean_shutdowns.get(group,-1)<index):
                shutdown_closes.append({'pid':pid,'fd':fd,'descriptor_identity':annotation,'outcome':'unresolved','classification':'local-file-close-interrupted-by-clean-group-exit','trace':line})
                continue
            issues.append('unresolved syscall outcome'); continue
        success=not result.startswith('-1 ')
        # Unresolved operations above never authorize descriptor state or sends.
        returned,returned_annotation=descriptor(result.split(' (',1)[0])
        if name.startswith('io_uring_'):
            issues.append('opaque io_uring syscall outside audited destination contract'); continue
        if name in ['clone','clone3','fork','vfork'] and returned is not None:
            tables[str(returned)]=table if 'CLONE_FILES' in text else dict(table)
            groups[str(returned)]=group if 'CLONE_THREAD' in text else str(returned)
            continue
        if name=='unshare' and success and 'CLONE_FILES' in text: tables[pid]=dict(table); continue
        if name in ['execve','execveat'] and success:
            tables[pid]={number:entry for number,entry in table.items() if not entry['cloexec']}; continue
        if name=='close' and success: table.pop(fd,None); continue
        if name=='close_range' and success:
            bounds=re.match(r'(\d+), (\d+|~0U)',text)
            if not bounds: issues.append('unresolved close_range bounds'); continue
            if 'CLOSE_RANGE_UNSHARE' in text: table=dict(table); tables[pid]=table
            low=int(bounds[1]); high=int(bounds[2]) if bounds[2].isdigit() else 2**32-1
            for number in list(table):
                if low<=number<=high:
                    if 'CLOSE_RANGE_CLOEXEC' in text: table[number]={**table[number],'cloexec':True}
                    else: table.pop(number)
            continue
        if name in ['dup','dup2','dup3'] or (name=='fcntl' and len(args)>1 and args[1].startswith('F_DUPFD')):
            if returned is not None:
                source=table.get(fd); table.pop(returned,None)
                if source: table[returned]={**source,'cloexec':source['cloexec'] if name=='dup2' and fd==returned else 'CLOEXEC' in text}
            continue
        if name=='fcntl' and success and len(args)>2 and args[1]=='F_SETFD' and fd in table:
            table[fd]={**table[fd],'cloexec':'FD_CLOEXEC' in args[2]}; continue
        if name=='socket' and returned is not None:
            table[returned]={'identity':socket_identity(returned_annotation),'destination':None,'cloexec':'SOCK_CLOEXEC' in text,'socket':args}; continue
        if name=='socketpair':
            if not success: continue
            ipc+=1
            pair=args[3] if len(args)==4 else ''
            members=arguments(pair[1:-1]) if pair.startswith('[') and pair.endswith(']') else []
            if len(members)!=2: issues.append('unresolved socketpair descriptors'); continue
            for member in members:
                number,identity=descriptor(member); identity=socket_identity(identity)
                if number is None or not identity or identity[0]!='unix': issues.append('socketpair requires current -yy inode identity'); continue
                table[number]={'identity':identity,'destination':('ipc',identity),'cloexec':'SOCK_CLOEXEC' in text}
            continue
        if name in ['accept','accept4']:
            if returned is not None:
                listener=table.get(fd)
                if not listener or not listener.get('bound') or not returned_annotation:
                    issues.append('accepted socket has no observed scripted listener/current identity')
                else: table[returned]={'identity':socket_identity(returned_annotation),'destination':('accepted',returned_annotation),'cloexec':'SOCK_CLOEXEC' in text}
            continue
        if name in ['bind','getsockname'] and success and fd is not None:
            entry=table.get(fd,{})
            if entry.get('socket',[])[:1]==['AF_NETLINK']:
                address=re.fullmatch(r'\{sa_family=AF_NETLINK, nl_pid=(\d+), nl_groups=00000000\}',args[1] if len(args)>1 else '')
                if name=='bind': entry['netlink_bound']=bool(address and address[1]=='0' and entry.get('identity')==socket_identity(annotation))
                elif address and entry.get('netlink_bound') and annotation=='NETLINK:[ROUTE:'+address[1]+']': entry['identity']=socket_identity(annotation)
            valid,_=destination(args[1] if len(args)>1 else '',allowed_ports,allowed_unix_paths)
            table[fd]={**entry,'bound':valid,'cloexec':entry.get('cloexec',False)}
            continue
        if name in ['recvmsg','recvmmsg'] and 'SCM_RIGHTS' in text:
            issues.append('received descriptor transfer outside audited lifecycle contract'); continue
        if name in ['sendfile','splice','tee','vmsplice','copy_file_range']:
            # Linux %network includes zero-copy transfers. Audit their output fd,
            # not splice/copy_file_range's input, and reject opaque destinations.
            output_index=2 if name in ['splice','copy_file_range'] else 1 if name=='tee' else 0
            fd,annotation=descriptor(args[output_index]) if len(args)>output_index else (None,None)
            if fd is None or annotation is None:
                issues.append('opaque transfer output descriptor'); continue
            if fd not in table and (annotation.startswith('/') or annotation.startswith('pipe:[')): continue
        if name in ['write','writev']:
            if fd not in table and not (annotation or '').startswith(('TCP:','TCPv6:','UDP:','UDPv6:','UNIX','NETLINK:')): continue
        elif name not in ['connect','sendto','sendmsg','sendmmsg','sendfile','splice','tee','vmsplice','copy_file_range']: continue
        entry={'pid':pid,'fd':fd,'descriptor_identity':annotation,'syscall':name,'trace':line}
        attempts.append(entry)
        local=local_resolution(name,args,result,annotation,table.get(fd))
        if local:
            entry['classification']=local
            continue
        addresses=[]
        if name=='connect': addresses=[args[1] if len(args)>1 else '']
        elif name=='sendto': addresses=[args[4] if len(args)>4 else '']
        elif name in ['write','writev','sendfile','splice','tee','vmsplice','copy_file_range']: addresses=['NULL']
        else:
            addresses=message_addresses(name,args)
            if addresses is None:
                issues.append('opaque or truncated message destination'); continue
        entry['explicit_destination']=any(address!='NULL' for address in addresses)
        for address in addresses:
            if address!='NULL':
                valid,target=destination(address,allowed_ports,allowed_unix_paths)
                if not valid: issues.append('unscripted or undecodable attempted destination'); continue
                if name=='connect' and fd is not None:
                    # EINPROGRESS is a permitted *attempt*, not proof of an actual
                    # connection. A later NULL send must independently show -yy's
                    # connected endpoint and the same Unix inode where applicable.
                    if success or 'EINPROGRESS' in result:
                        previous=table.get(fd,{})
                        table[fd]={'identity':socket_identity(annotation),'destination':target,'cloexec':previous.get('cloexec',False)}
                continue
            current=table.get(fd)
            identity=socket_identity(annotation)
            if name=='connect' or not current or not identity or not annotated_destination(annotation,current.get('destination')):
                issues.append('destinationless send has no current process/fd-identity destination'); continue
            expected=current.get('identity')
            if expected and expected[0]=='unix' and expected!=identity:
                issues.append('reused Unix descriptor identity'); continue
            current['identity']=identity
    unresolved=[{'pid':pid,'line_index':index,'trace':line} for pid,(index,line) in pending.items()]
    return {'trace_complete':complete,'terminal_records_complete':terminals_complete,'missing_terminal_pids':sorted(active-terminal),'unfinished_syscalls':unresolved,'unknown_syscalls':unknown,'root_command':root_command,'scripted_ports':sorted(allowed_ports),'scripted_unix_paths':sorted(allowed_unix_paths),'destination_attempts':attempts,'shutdown_local_closes':shutdown_closes,'ipc_socketpairs':ipc,'issues':issues,'passed':not issues,'boundary':'network-none plus -yy current-identity network/zero-copy-transfer audit; per-process fd lifecycle and observed CLONE_FILES sharing; observed clean thread-group exit may interrupt a final local-file close without resolving its outcome; exact absent-nscd/loopback-UDP-connect-only/kernel-GETADDR operations classified separately without authorizing payload destinations; unknown operations, opaque destinations, SCM_RIGHTS and io_uring fail closed'}
