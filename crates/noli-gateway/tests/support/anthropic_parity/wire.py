"""Endpoint-owned encrypted TLS I/O, not a forwarding relay.

A closed peer cannot be made to receive late TLS output. Record what this
endpoint actually reads and what socket.send accepts, separately from everything
OpenSSL produces. Neither successful send nor complete observation proves receipt.
"""
import io
import hashlib
import socket
import ssl
import threading
import time
from pathlib import Path

LIMIT = 16 * 1024 * 1024
BOUNDARY = 'endpoint-tls-io-v2'


def failure(error):
    return {'class':type(error).__name__,'errno':getattr(error,'errno',None)}


def operation_failure(row,stage,error):
    if isinstance(error,(TimeoutError,InterruptedError)) or not isinstance(error,Exception):
        row.setdefault('operation_failure',{'stage':stage,**failure(error)})


def remaining_timeout(deadline):
    if deadline is None: return None
    remaining=deadline-time.monotonic()
    if remaining<=0: raise TimeoutError('endpoint socket operation timed out')
    return remaining


def capture_complete(connections):
    """Endpoint metadata eligibility; callers must also reconcile actual files.

    Empty captures are allowed only for the caller's independently checked
    pre-origin failures. Old relay evidence cannot satisfy this new boundary.
    """
    for row in connections:
        if row.get('boundary') != BOUNDARY or row.get('worker_quiescent') is not True: return False
        if row.get('capture_errors') or row.get('forced_shutdown') or row.get('error'): return False
        if row.get('operation_failure'): return False
        if row.get('files_closed') is not True or row.get('send_in_progress') is not False: return False
        if row.get('receive_in_progress') is not False or row.get('pending_tls_output_bytes') != 0: return False
        if row.get('receive_terminal') not in ['eof','reset','endpoint-close']: return False
        if row.get('send_terminal') != 'endpoint-close': return False
        keys=['bytes_in','bytes_out','produced_bytes','unsent_bytes','unknown_send_bytes','retained_in','retained_out','retained_produced','retained_unsent']
        if any(type(row.get(key)) is not int or row[key]<0 for key in keys): return False
        if row['unknown_send_bytes'] or row['produced_bytes'] != row['bytes_out']+row['unsent_bytes']: return False
        if any(row[count] != row[retained] for count,retained in [('bytes_in','retained_in'),('bytes_out','retained_out'),('produced_bytes','retained_produced'),('unsent_bytes','retained_unsent')]): return False
    return True


class EndpointSocket:
    """One endpoint socket and its files; owned by exactly one TLS worker.

    dup() is used by the existing transport fixture's rejected-flight drain.
    It shares accounting but not descriptor lifetime. MSG_PEEK is not a read.
    """
    def __init__(self, sock, row, directory, owner=None):
        self.sock, self.row = sock, row
        self.owner = owner or self
        self.closed = False
        if owner is None:
            self.files = {}
            self.digests={}
            try:
                for key,suffix in [('in','in'),('out','out'),('produced','out.produced'),('unsent','out.unsent')]:
                    self.files[key]=(directory/f'connection-{row["connection"]}.{suffix}.tls').open('xb',buffering=0)
                    self.digests[key]=hashlib.sha256()
            except BaseException as error:
                row['capture_errors'].append({'stage':'open',**failure(error)})
                for output in self.files.values(): output.close()
                raise

    def __getattr__(self, name): return getattr(self.sock, name)

    def dup(self): return EndpointSocket(self.sock.dup(), self.row, None, self.owner)

    def store(self, key, data):
        row=self.row; retained='retained_'+key
        available=max(0,LIMIT-row[retained])
        remaining=memoryview(data)[:available]
        try:
            while remaining:
                count=self.owner.files[key].write(remaining)
                if type(count) is not int or not 0<count<=len(remaining): raise OSError('invalid capture write progress')
                row[retained]+=count
                self.owner.digests[key].update(remaining[:count])
                remaining=remaining[count:]
            if len(data)>available: raise ValueError('bounded TLS capture exceeded')
        except BaseException as error:
            row['capture_errors'].append({'stage':'store-'+key,**failure(error)})
            raise

    def recv(self, count, flags=0):
        consuming=not flags & socket.MSG_PEEK
        self.row['receive_in_progress']=consuming
        try:
            try: data=self.sock.recv(count,flags)
            except ConnectionResetError as error:
                self.row.update(receive_terminal='reset',receive_error=failure(error),receive_in_progress=False); raise
            except OSError as error:
                operation_failure(self.row,'socket-recv',error)
                self.row.update(receive_terminal='error',receive_error=failure(error),receive_in_progress=False); raise
            if consuming:
                if data:
                    self.row['bytes_in']+=len(data); self.store('in',data)
                else: self.row['receive_terminal']='eof'
            self.row['receive_in_progress']=False
            return data
        except BaseException as error:
            operation_failure(self.row,'socket-recv',error)
            if self.row['receive_in_progress']:
                self.row['unknown_receive_max_bytes']=count
            raise

    def send_produced(self, data, deadline=None):
        """Retain production before attempting sends; retain any unaccepted tail.

        send(), unlike sendall(), returns an exact accepted prefix per call.
        An interrupted in-progress call is explicitly unknown, never unsent.
        """
        row=self.row
        row['produced_bytes']+=len(data)
        try: self.store('produced',data)
        except BaseException:
            row['unsent_bytes']+=len(data)
            raise
        if row.get('send_error'):
            row['unsent_bytes']+=len(data)
            self.store('unsent',data)
            return
        remaining=memoryview(data)
        timeout=self.sock.gettimeout()
        if deadline is None and timeout is not None: deadline=time.monotonic()+timeout
        try:
            while remaining:
                self.sock.settimeout(remaining_timeout(deadline))
                row['send_in_progress']=True
                try: count=self.sock.send(remaining)
                except OSError:
                    row['send_in_progress']=False
                    raise
                if type(count) is not int or not 0<count<=len(remaining): raise OSError('invalid socket send progress')
                row['bytes_out']+=count
                accepted=remaining[:count]; remaining=remaining[count:]
                row['send_in_progress']=False
                self.store('out',accepted)
        except BaseException as error:
            row['send_error']=failure(error)
            operation_failure(row,'socket-send',error)
            if row['send_in_progress']:
                unknown=row['produced_bytes']-row['bytes_out']-row['unsent_bytes']
                row['unknown_send_bytes']=unknown
                row['unknown_send_range']=[row['bytes_out'],row['bytes_out']+unknown]
            else:
                row['unsent_bytes']+=len(remaining)
                self.store('unsent',remaining)
            raise
        finally: self.sock.settimeout(timeout)

    def close(self):
        if self.closed: return
        self.closed=True
        try: self.sock.close()
        finally:
            if self.owner is self:
                if self.row['receive_terminal']=='pending': self.row['receive_terminal']='endpoint-close'
                self.row['send_terminal']='endpoint-close'

    def finish(self):
        try: self.close()
        finally:
            for output in self.files.values():
                try: output.close()
                except BaseException as error: self.row['capture_errors'].append({'stage':'close',**failure(error)})
            self.row['files_closed']=all(output.closed for output in self.files.values())
            for key,digest in self.digests.items(): self.row['sha256_'+key]=digest.hexdigest()


class _TLSReader(io.RawIOBase):
    def __init__(self, tls): super().__init__(); self.tls=tls
    def readable(self): return True
    def readinto(self, buffer):
        data=self.tls.recv(len(buffer)); buffer[:len(data)]=data; return len(data)


class EndpointTLS:
    """Blocking OpenSSL TLS over its actual endpoint socket using MemoryBIO.

    No extra TCP hop or independent pump. The same worker owns TLS operations,
    reads, sends and termination; pending encrypted output is never thrown away.
    """
    def __init__(self, context, carrier, **kwargs):
        self.carrier=carrier
        self.incoming,self.outgoing=ssl.MemoryBIO(),ssl.MemoryBIO()
        self.tls=context.wrap_bio(self.incoming,self.outgoing,**kwargs)
        self._call(self.tls.do_handshake)

    def __getattr__(self, name):
        if hasattr(self.tls,name): return getattr(self.tls,name)
        return getattr(self.carrier,name)

    def _flush(self, deadline=None):
        error=None
        try:
            while self.outgoing.pending:
                try: self.carrier.send_produced(self.outgoing.read(65536),deadline)
                except OSError as caught: error=error or caught
            if error: raise error
        except BaseException as caught:
            if not isinstance(caught,OSError):
                self.carrier.row['capture_errors'].append({'stage':'tls-output-drain',**failure(caught)})
            raise
        finally: self.carrier.row['pending_tls_output_bytes']=self.outgoing.pending

    def _call(self, operation, *args, deadline=None):
        timeout=self.carrier.gettimeout()
        if deadline is None and timeout is not None: deadline=time.monotonic()+timeout
        try:
            while True:
                try: result=operation(*args)
                except ssl.SSLWantReadError:
                    self._flush(deadline)
                    try: self.carrier.settimeout(remaining_timeout(deadline))
                    except TimeoutError as error:
                        self.carrier.row.update(receive_terminal='deadline-expired-before-read',receive_error=failure(error))
                        raise
                    data=self.carrier.recv(65536)
                    if data: self.incoming.write(data)
                    else: self.incoming.write_eof()
                    continue
                except BaseException:
                    # Retain OpenSSL's rejected-flight output without replacing
                    # the original TLS cause with a separately recorded send error.
                    try: self._flush(deadline)
                    except OSError: pass
                    raise
                self._flush(deadline)
                return result
        except BaseException as error:
            operation_failure(self.carrier.row,'tls-'+operation.__name__,error)
            raise
        finally: self.carrier.settimeout(timeout)

    def recv(self, count): return self._call(self.tls.read,count)

    def sendall(self, data):
        timeout=self.carrier.gettimeout()
        deadline=time.monotonic()+timeout if timeout is not None else None
        remaining=memoryview(data)
        while remaining:
            count=self._call(self.tls.write,remaining,deadline=deadline)
            if count<=0: raise OSError('TLS write made no progress')
            remaining=remaining[count:]

    def makefile(self, mode):
        if mode!='rb': raise ValueError('endpoint supports only binary TLS readers')
        return io.BufferedReader(_TLSReader(self))

    def close(self):
        try: self._flush()
        finally: self.carrier.close()


class EndpointContext:
    """Expose the fixture's existing wrap_socket handshake-observer interface."""
    def __init__(self, context): object.__setattr__(self,'context',context)
    def __getattr__(self, name): return getattr(self.context,name)
    def __setattr__(self, name, value): setattr(self.context,name,value)
    def wrap_socket(self, carrier, **kwargs): return EndpointTLS(self.context,carrier,**kwargs)


class EndpointCapture:
    def __init__(self, directory, handler, listen_port=0):
        self.directory,self.handler=Path(directory),handler
        self.lane='native'; self.connections=[]; self.workers=[]; self.sockets=[]; self.errors=[]
        self.stopping=threading.Event()
        if listen_port not in (0,443): raise ValueError('only ephemeral or declared first-party fixture port allowed')
        self.listener=socket.socket()
        try:
            self.listener.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
            self.listener.bind(('127.0.0.1',listen_port)); self.listener.listen(16); self.listener.settimeout(.2)
        except BaseException:
            self.listener.close(); raise
        self.port=self.listener.getsockname()[1]
        self.thread=threading.Thread(target=self.accept,daemon=True); self.thread.start()

    def accept(self):
        while not self.stopping.is_set():
            try: sock,address=self.listener.accept()
            except socket.timeout: continue
            except OSError as error:
                if not self.stopping.is_set(): self.errors.append({'stage':'accept',**failure(error)})
                return
            row={'boundary':BOUNDARY,'lane':self.lane,'connection':len(self.connections),
                 'socket_peer':list(address),
                 'bytes_in':0,'bytes_out':0,'produced_bytes':0,'unsent_bytes':0,'unknown_send_bytes':0,
                 'retained_in':0,'retained_out':0,'retained_produced':0,'retained_unsent':0,
                 'receive_terminal':'pending','send_terminal':'pending','send_in_progress':False,
                 'receive_in_progress':False,'pending_tls_output_bytes':0,
                 'worker_quiescent':False,'files_closed':False,'capture_errors':[],
                 'peer_receipt':'unknown; send acceptance is not peer receipt',
                 'unread_peer_bytes':'unknown; only actual endpoint reads are observed'}
            self.connections.append(row); self.sockets.append(sock)
            worker=threading.Thread(target=self.record,args=(sock,row),daemon=True)
            self.workers.append(worker); worker.start()

    def record(self, sock, row):
        carrier=None
        try:
            carrier=EndpointSocket(sock,row,self.directory/row['lane'])
            self.handler(carrier,row)
        except BaseException as error:
            row['endpoint_error']=failure(error)
            operation_failure(row,'endpoint-worker',error)
            if not isinstance(error,Exception): row['capture_errors'].append({'stage':'worker-interrupted',**failure(error)})
        finally:
            try:
                if carrier: carrier.finish()
                else: sock.close()
            except BaseException as error: row['capture_errors'].append({'stage':'finish',**failure(error)})
            # close() establishes actual thread quiescence after join, not here.

    def close(self, timeout=5):
        self.stopping.set(); self.listener.close(); self.thread.join(1)
        deadline=time.monotonic()+timeout
        for worker in self.workers: worker.join(max(0,deadline-time.monotonic()))
        if self.thread.is_alive() or any(worker.is_alive() for worker in self.workers):
            self.errors.append({'stage':'drain','class':'capture-drain-deadline'})
            for row,worker,sock in zip(self.connections,self.workers,self.sockets):
                if worker.is_alive():
                    row['forced_shutdown']=True
                    try: sock.shutdown(socket.SHUT_RDWR)
                    except OSError: pass
            for worker in self.workers: worker.join(1)
        for row,worker in zip(self.connections,self.workers): row['worker_quiescent']=not worker.is_alive()
        if self.thread.is_alive() or any(worker.is_alive() for worker in self.workers): raise RuntimeError('unfinished TLS endpoint worker')
