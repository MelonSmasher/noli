"""Synthetic transport fixtures consumed by anthropic_parity/peer.py.

Source-only companion to the retained, unchanged native TLS peer: this module
neither launches a client nor constructs an HTTP request producer. H owns the
unchanged official ELF, the real AnthropicAdapter driver, response scripts,
client-input sequencing, syscall audit and final classification. Generated
private material belongs in the controller's private container tmpfs, never in
public summaries. Every TLS context verifies its peer where applicable; no
client verification/hostname override is supplied.

Interface: cases(profile) -> JSON-safe descriptors; prepare(case, work, peer,
wire_port, ca_path) -> Route. Apply Route.native_env to the isolated native env,
Route.production_config to the real driver's ClientOptions inputs, and merge
Route.script into the peer response script BEFORE either client starts. Run
logical_turns in the SAME process/adapter and session, not separate invocations.
Change peer.lane and recorder.lane between lanes. Route.snapshot() contains
observations, not a pass certificate. Close clients first, then Route.close(),
then drain the existing recorder and retained peer. Keep all observations even
on a failed handshake or cancelled stream.

Native input evidence: CC2.1.309 extracted/chunk-g5qcc4at.js:23 nn/eA/AVt/L9o
reads CLAUDE_CODE_CLIENT_CERT/KEY/KEY_PASSPHRASE and supplies tls cert/key/ca;
Sa in request/spans/chunk-g5qcc4at--Sa.pretty.js:10-33 gives ANTHROPIC_UNIX_SOCKET
precedence and otherwise selects the explicit environment proxy. NODE_EXTRA_CA_CERTS
is additive trust, not a verification bypass. Direct Unix returns before AVt,
so this module does NOT invent a direct-Unix mTLS input. The UDS ingress is a
raw fixture carrier to the existing recorder/TLS peer: the CLIENT really dials
AF_UNIX and speaks origin TLS, with no CONNECT, HTTP parsing, TLS termination,
production bridge or alternate production builder. Report that observation
plumbing explicitly, never as a claim about a remote Unix server deployment.

The h2-only case deliberately observes HTTP/1.1 with no negotiated ALPN: Python
OpenSSL does not reject no-overlap ALPN and CC's MessageA offers only H1. It is
not an H2-success test. Native stdout backpressure is NOT automatically SDK
body-pull backpressure; H must retain its actual pause boundary and actual peer
write timings before making any bounded-streaming claim.
"""
from datetime import datetime, timedelta, timezone
from pathlib import Path
import copy
import hashlib
import ipaddress
import os
import select
import socket
import ssl
import threading
import time

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID


_SOURCE = {
    'identity': 'extracted/chunk-g5qcc4at.js:23; nn/eA/AVt/L9o',
    'route': 'request/spans/chunk-g5qcc4at--Sa.pretty.js:10-33',
    'proxy_precedence': 'extracted/chunk-g5qcc4at.js:23; $V/Pn',
}
_MTLS = ('mtls-valid', 'mtls-missing', 'mtls-wrong-key',
         'mtls-untrusted-client', 'mtls-incomplete-chain')
_TRANSPORT = (
    'tls12', 'tls13', 'h2-only-fallback',
    'custom-ca-valid', 'custom-ca-untrusted', 'custom-ca-wrong-host',
    'proxy-http-connect', 'proxy-https-connect',
    'proxy-https-untrusted', 'proxy-https-wrong-host',
    'direct-unix-tls', 'connection-reuse', 'connection-close',
    'stream-chunked', 'stream-truncated', 'stream-chunked-truncated',
    'stream-backpressure',
)
_FAILURES = frozenset(_MTLS[1:] + (
    'custom-ca-untrusted', 'custom-ca-wrong-host',
    'proxy-https-untrusted', 'proxy-https-wrong-host',
))
_STREAM_FAILURES = frozenset(('stream-truncated', 'stream-chunked-truncated'))
_MAX_CONNECTIONS = 32
_HEADER_LIMIT = 16 * 1024


def cases(profile):
    """Explicit selectable profiles; unknown requested IDs are input errors."""
    if isinstance(profile, str):
        profile = {'id': profile}
    name = profile['id']
    requested = profile.get('transport_cases')
    if requested is None:
        requested = _MTLS if name == 'mtls-native' else _TRANSPORT if name == 'transport-native' else ()
    if not isinstance(requested, (list, tuple)):
        raise ValueError('transport_cases must be a list of exact case IDs')
    result = []
    for name in requested:
        if name not in _MTLS + _TRANSPORT:
            raise ValueError('unknown transport case: ' + str(name))
        turns = 2 if name in ('connection-reuse', 'connection-close') else 1
        result.append({
            'id': name, 'logical_turns': turns,
            'expected_http': name not in _FAILURES,
            'expectations': {
                'inference_requests': turns if name not in _FAILURES else 0,
                'terminal_success': name not in _FAILURES | _STREAM_FAILURES,
                'server_certificate_verification_required': True,
                'hostname_verification_required': True,
                'tls_version': 'TLSv1.2' if name == 'tls12' else 'TLSv1.3',
                'selected_alpn': None if name == 'h2-only-fallback' else 'http/1.1',
                'connection_relation': 'same' if name == 'connection-reuse' else 'distinct' if name == 'connection-close' else 'single-turn',
                'physical_start_boundary': 'first decrypted HTTP request byte; TLS attempts recorded separately',
                'client_authenticated': name == 'mtls-valid',
                'partial_output_must_not_be_success': name in _STREAM_FAILURES,
            },
            'native_source': dict(_SOURCE),
            'evidence_class': 'unchanged-native-versus-real-production-transport',
        })
    return result


def _private(path, data):
    # Exclusive, mode-restricted creation: generated keys never inherit umask.
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, 'wb') as stream:
        stream.write(data)
    return Path(path)


def _pem(cert):
    return cert.public_bytes(serialization.Encoding.PEM)


def _der(cert):
    return cert.public_bytes(serialization.Encoding.DER)


def _key_file(directory, name, key):
    return _private(directory / name, key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption()))


def _certificate(subject, key, issuer=None, issuer_key=None, *, ca=False,
                 path_length=None, client=False, hostname=None):
    now = datetime.now(timezone.utc)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, subject)])
    builder = (x509.CertificateBuilder().subject_name(subject)
               .issuer_name(issuer.subject if issuer is not None else subject)
               .public_key(key.public_key()).serial_number(x509.random_serial_number())
               .not_valid_before(now - timedelta(days=1))
               .not_valid_after(now + timedelta(days=2))
               .add_extension(x509.BasicConstraints(ca=ca, path_length=path_length), critical=True)
               .add_extension(x509.KeyUsage(
                   digital_signature=True, content_commitment=False,
                   key_encipherment=not ca, data_encipherment=False,
                   key_agreement=False, key_cert_sign=ca, crl_sign=ca,
                   encipher_only=False, decipher_only=False), critical=True)
               .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False))
    signer = issuer_key if issuer_key is not None else key
    builder = builder.add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(signer.public_key()), critical=False)
    if not ca:
        builder = builder.add_extension(x509.ExtendedKeyUsage([
            ExtendedKeyUsageOID.CLIENT_AUTH if client else ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
    if hostname is not None:
        names = [x509.DNSName(hostname)]
        if hostname == 'localhost':
            names.append(x509.IPAddress(ipaddress.ip_address('127.0.0.1')))
        builder = builder.add_extension(x509.SubjectAlternativeName(names), critical=False)
    return builder.sign(signer, hashes.SHA256())


def _rsa():
    # cryptography/OpenSSL obtains fresh OS entropy; no fixed TLS/key material.
    return rsa.generate_private_key(public_exponent=65537, key_size=2048)


def _root(label):
    key = _rsa()
    return _certificate(label, key, ca=True, path_length=1), key


def _server_material(directory, label, *, hostname='localhost'):
    root, root_key = _root(label + ' root')
    key = _rsa()
    leaf = _certificate(label, key, root, root_key, hostname=hostname)
    return {
        'root_pem': _private(directory / (label + '-ca.pem'), _pem(root)),
        'root_der': _private(directory / (label + '-ca.der'), _der(root)),
        'cert': _private(directory / (label + '-cert.pem'), _pem(leaf)),
        'key': _key_file(directory, label + '-key.pem', key),
        'leaf_sha256': hashlib.sha256(_der(leaf)).hexdigest(),
    }


class _ContextObserver:
    """Delegate the retained peer's TLS handshake, retaining actual outcomes."""
    def __init__(self, context, route, peer):
        self.context, self.route, self.peer = context, route, peer

    def __getattr__(self, name):
        return getattr(self.context, name)

    def _drain_rejection(self, carrier, row):
        # wrap_socket closes its fd on handshake failure. Keep the TCP carrier
        # alive until its already-sent alert and the client's queued flight drain;
        # close-with-unread-data would itself manufacture a TCP reset.
        state={'bytes':0,'termination':'pending'}
        row['rejected_carrier']=state
        path=self.peer.directory/row['lane']/f'handshake-{row["observation_ordinal"]}.rejected-tail.tls'
        state['file']=path.name
        deadline=time.monotonic()+2
        try:
            with path.open('xb') as output:
                carrier.shutdown(socket.SHUT_WR)
                while True:
                    remaining=deadline-time.monotonic()
                    if remaining<=0: raise TimeoutError('rejected handshake drain deadline')
                    carrier.settimeout(remaining)
                    data=carrier.recv(65536)
                    if not data:
                        state['termination']='eof'
                        return
                    if state['bytes']+len(data)>8*1024*1024: raise ValueError('rejected handshake drain budget')
                    output.write(data)
                    state['bytes']+=len(data)
        except Exception as error:
            state.update(termination='error',failure_class=type(error).__name__,errno=getattr(error,'errno',None))
            self.peer.errors.append({'stage':'rejected-handshake-drain','lane':row['lane'],**state})

    def wrap_socket(self, sock, *args, **kwargs):
        row = {'lane': self.peer.lane, 'state': 'handshake-started',
               'socket_peer': list(sock.getpeername()), 'started_at': time.monotonic()}
        with self.route.lock:
            row['observation_ordinal'] = len(self.route.handshakes) + 1
            self.route.handshakes.append(row)
        carrier=sock.dup()
        try:
            tls = self.context.wrap_socket(sock, *args, **kwargs)
            leaf = tls.getpeercert(binary_form=True)
            with self.route.lock:
                row.update(state='handshake-complete', tls_version=tls.version(),
                           selected_alpn=tls.selected_alpn_protocol(),
                           client_leaf_sha256=hashlib.sha256(leaf).hexdigest() if leaf else None)
            return tls
        except Exception as error:
            with self.route.lock:
                row.update(state='handshake-failed', failure_class=type(error).__name__,
                           ssl_reason=getattr(error, 'reason', None))
            self._drain_rejection(carrier,row)
            raise
        finally:
            carrier.close()


class _Ingress:
    """Bounded raw fixture carrier, optionally parsing one CONNECT request.

    Targets are fixed to the existing recorder. An arbitrary CONNECT authority
    is NEVER forwarded. No external resolver, inherited proxy or credentials
    are consulted. Half-close and capture-error evidence are preserved.
    """
    def __init__(self, route, peer, port, *, unix_path=None, proxy_context=None, connect=False):
        self.route, self.peer, self.port = route, peer, port
        self.proxy_context, self.connect = proxy_context, connect
        self.stop = threading.Event()
        self.force_stop = threading.Event()
        self.lock = threading.Lock()
        self.rows, self.sockets, self.workers, self.errors = [], [], [], []
        self.unix_path = unix_path
        self.listener = socket.socket(socket.AF_UNIX if unix_path else socket.AF_INET, socket.SOCK_STREAM)
        if unix_path:
            self.listener.bind(str(unix_path))
            os.chmod(unix_path, 0o600)
            self.listen_port = None
        else:
            self.listener.bind(('127.0.0.1', 0))
            self.listen_port = self.listener.getsockname()[1]
        self.listener.listen(16)
        self.listener.settimeout(.2)
        self.thread = threading.Thread(target=self._accept, daemon=True)
        self.thread.start()

    def _accept(self):
        while not self.stop.is_set():
            try:
                sock, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with self.lock:
                row = {'lane': self.peer.lane, 'ingress_ordinal': len(self.rows) + 1,
                       'carrier': 'unix-origin-tls' if self.unix_path else 'https-connect' if self.proxy_context else 'http-connect',
                       'state': 'accepted', 'started_at': time.monotonic(),
                       'client_to_origin_bytes': 0, 'origin_to_client_bytes': 0,
                       'client_eof': False, 'origin_eof': False}
                self.rows.append(row)
                if len(self.rows) > _MAX_CONNECTIONS:
                    row.update(state='rejected-budget', failure_class='ConnectionBudget')
                    self.errors.append({'lane': row['lane'], 'stage': 'ingress-budget'})
                    sock.close()
                    self.stop.set()
                    self.listener.close()
                    return
                self.sockets.append(sock)
                worker = threading.Thread(target=self._handle, args=(sock, row), daemon=True)
                self.workers.append(worker)
            worker.start()

    def _track(self, sock):
        with self.lock:
            self.sockets.append(sock)
        return sock

    def _connect_header(self, sock, row):
        raw = bytearray()
        while b'\r\n\r\n' not in raw:
            part = sock.recv(min(4096, _HEADER_LIMIT - len(raw)))
            if not part:
                raise EOFError('truncated CONNECT header')
            raw.extend(part)
            if len(raw) >= _HEADER_LIMIT and b'\r\n\r\n' not in raw:
                raise ValueError('CONNECT header exceeds bound')
        head, remainder = bytes(raw).split(b'\r\n\r\n', 1)
        lines = head.split(b'\r\n')
        method, target, version = lines[0].decode('ascii').split(' ')
        # No arbitrary-address, absolute-form forwarding or credential logging.
        names = []
        for line in lines[1:]:
            name, _ = line.split(b':', 1)
            names.append(name.decode('ascii'))
        with self.lock:
            row.update(connect_method=method, connect_authority=target,
                       connect_version=version, connect_header_names=names)
        if method != 'CONNECT' or target != 'localhost:' + str(self.port) or version not in ('HTTP/1.0', 'HTTP/1.1'):
            sock.sendall(b'HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
            raise ValueError('CONNECT target is outside the declared fixture')
        return remainder

    def _unconfirmed(self,row,direction,data):
        # sendall errors have unknown partial delivery. Keep the entire source
        # chunk, never claim it was wholly delivered or silently discard it.
        with self.lock: size=row.get('unconfirmed_bytes',{}).get(direction,0)
        if size+len(data)>8*1024*1024: raise ValueError('ingress unconfirmed evidence limit')
        name=f'ingress-{row["ingress_ordinal"]}-{direction}.unconfirmed'
        path=self.peer.directory/row['lane']/name
        with path.open('ab' if size else 'xb') as stream:
            remaining=memoryview(data)
            while remaining:
                written=stream.write(remaining)
                if not isinstance(written,int) or not 0<written<=len(remaining): raise OSError('ingress evidence write made invalid progress')
                remaining=remaining[written:]
        with self.lock:
            row.setdefault('unconfirmed_bytes',{})[direction]=size+len(data)
            row.setdefault('unconfirmed_files',{})[direction]=name

    def _relay(self,sock,upstream,row,remainder=b''):
        readers=[sock,upstream]; failed_targets=set(); last_progress=time.monotonic(); pending={sock:remainder} if remainder else {}
        with self.lock:
            row.update(state='relaying',received_bytes={'client_to_origin':0,'origin_to_client':0},forward_errors=[],read_errors=[])
        while readers and not self.force_stop.is_set():
            ready=list(pending) or [source for source in readers if isinstance(source,ssl.SSLSocket) and source.pending()]
            if not ready: ready,_,_=select.select(readers,[],[],.2)
            if not ready:
                if time.monotonic()-last_progress>30: raise TimeoutError('fixture ingress idle drain deadline')
                continue
            for source in ready:
                outgoing=source is sock; target=upstream if outgoing else sock
                direction='client_to_origin' if outgoing else 'origin_to_client'
                try: chunk=pending.pop(source) if source in pending else source.recv(65536)
                except OSError as error:
                    with self.lock: row['read_errors'].append({'direction':direction,'failure_class':type(error).__name__,'ssl_reason':getattr(error,'reason',None)})
                    readers.remove(source)
                    continue
                if chunk:
                    last_progress=time.monotonic()
                    with self.lock: row['received_bytes'][direction]+=len(chunk)
                    if target not in failed_targets:
                        try: target.sendall(chunk)
                        except OSError as error:
                            failed_targets.add(target)
                            with self.lock: row['forward_errors'].append({'direction':direction,'failure_class':type(error).__name__,'ssl_reason':getattr(error,'reason',None)})
                        else:
                            with self.lock: row[direction+'_bytes']+=len(chunk)
                            continue
                    self._unconfirmed(row,direction,chunk)
                else:
                    readers.remove(source)
                    with self.lock: row['client_eof' if outgoing else 'origin_eof']=True
                    if not isinstance(target,ssl.SSLSocket):
                        try: target.shutdown(socket.SHUT_WR)
                        except OSError: pass
                    # SSLSocket.shutdown discards TLS state; do not use TCP
                    # half-close on a live outer-TLS endpoint still being read.
        for source,chunk in pending.items():
            direction='client_to_origin' if source is sock else 'origin_to_client'
            with self.lock: row['received_bytes'][direction]+=len(chunk)
            self._unconfirmed(row,direction,chunk)
        with self.lock:
            drained=not readers and row['client_eof'] and row['origin_eof']
            row['drained_to_eof']=drained
            row['state']='failed' if row['forward_errors'] or row['read_errors'] else 'drained' if drained else 'forced-stop'

    def _handle(self, sock, row):
        upstream = None
        try:
            sock.settimeout(10)
            if self.proxy_context:
                sock = self._track(self.proxy_context.wrap_socket(sock, server_side=True))
                with self.lock:
                    row.update(proxy_tls_version=sock.version(), proxy_selected_alpn=sock.selected_alpn_protocol())
            remainder = self._connect_header(sock, row) if self.connect else b''
            upstream = self._track(socket.create_connection(('127.0.0.1', self.port), timeout=5))
            if self.connect:
                sock.sendall(b'HTTP/1.1 200 Connection Established\r\n\r\n')
                with self.lock:
                    row['connect_status'] = 200
            sock.settimeout(10)
            upstream.settimeout(10)
            self._relay(sock,upstream,row,remainder)
        except Exception as error:
            with self.lock:
                row.update(state='failed', failure_class=type(error).__name__,
                           ssl_reason=getattr(error, 'reason', None))
        finally:
            sock.close()
            if upstream is not None:
                upstream.close()

    def snapshot(self):
        with self.lock:
            return {'connections': copy.deepcopy(self.rows), 'errors': copy.deepcopy(self.errors)}

    def close(self):
        self.stop.set()
        self.listener.close()
        self.thread.join(2)
        # Reaping the clients precedes this call. Allow both directions to
        # observe EOF naturally before forcing any carrier closed. One shared
        # deadline bounds shutdown, independent of the connection count.
        with self.lock:
            workers = list(self.workers)
        deadline = time.monotonic() + 5
        for worker in workers:
            worker.join(max(0, deadline - time.monotonic()))
        unfinished = any(worker.is_alive() for worker in workers)
        if unfinished:
            self.force_stop.set()
            with self.lock:
                self.errors.append({'stage': 'ingress-drain-deadline'})
                for row in self.rows:
                    if row['state'] in ('accepted', 'relaying'):
                        row['forced_shutdown'] = True
        with self.lock:
            sockets = list(self.sockets)
        for sock in sockets:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            sock.close()
        deadline = time.monotonic() + 2
        for worker in workers:
            worker.join(max(0, deadline - time.monotonic()))
        if self.thread.is_alive() or any(worker.is_alive() for worker in workers):
            with self.lock:
                self.errors.append({'stage': 'unfinished-ingress-worker'})
            raise RuntimeError('unfinished transport fixture ingress worker')
        if self.unix_path is not None:
            self.unix_path.unlink(missing_ok=True)


class Route:
    def __init__(self, case, origin, peer):
        self.case = copy.deepcopy(case)
        self.origin = origin
        self.native_env = {}
        self.production_config = {'origin': origin + '/', 'logical_turns': case['logical_turns']}
        self.local_ports, self.unix_paths = [], []
        self.expected_http = case['expected_http']
        self.expectations = copy.deepcopy(case['expectations'])
        self.script = {'transport': {}}
        self.handshakes = []
        self.lock = threading.Lock()
        self.ingress = None
        self.material = {}
        self.peer = peer

    def snapshot(self):
        with self.lock:
            handshakes = copy.deepcopy(self.handshakes)
        return {'case': self.case['id'], 'origin': self.origin,
                'expectations': copy.deepcopy(self.expectations),
                'origin_handshakes': handshakes,
                'ingress': self.ingress.snapshot() if self.ingress else None,
                'material': copy.deepcopy(self.material),
                'local_ports': list(self.local_ports), 'unix_paths': list(self.unix_paths),
                'fixture_internal_tcp_ports': [self.peer.port, int(self.origin.rsplit(':', 1)[1])],
                'evidence_boundary': 'observations only; HTTP physical starts and consumer outcomes are recorded by the retained peer and real drivers',
                'direct_unix_carrier': 'AF_UNIX ingress -> raw loopback recorder -> retained origin TLS peer; no CONNECT/TLS termination' if self.unix_paths else None}

    def close(self):
        if self.ingress:
            self.ingress.close()


def prepare(case, work, peer, wire_port, ca_path):
    """Configure fresh per-case materials before the first client connects.

    ca_path is the retained peer's generated PEM CA, not a host/default trust
    profile. The controller must keep private work under its network-none tmpfs.
    No certificate, key or session is reused across separate prepare calls.
    """
    expected = next((entry for entry in cases({'id': 'explicit', 'transport_cases': [case['id']]})
                     if entry['id'] == case['id']), None)
    if case != expected:
        raise ValueError('transport case descriptor differs from the declared fixture')
    work = Path(work) / ('transport-' + case['id'])
    work.mkdir(mode=0o700)
    ca_path = Path(ca_path)
    origin_ca = x509.load_pem_x509_certificate(ca_path.read_bytes())
    origin_ca_pem = ca_path
    origin_ca_der = _private(work / 'origin-ca.der', _der(origin_ca))
    origin = 'https://localhost:' + str(wire_port)
    route = Route(case, origin, peer)
    route.local_ports = [wire_port]
    context = peer.context
    context.minimum_version = context.maximum_version = ssl.TLSVersion.TLSv1_2 if case['id'] == 'tls12' else ssl.TLSVersion.TLSv1_3
    context.set_alpn_protocols(['h2'] if case['id'] == 'h2-only-fallback' else ['http/1.1'])
    name = case['id']
    if name == 'custom-ca-wrong-host':
        server = _server_material(work, 'wrong-origin', hostname='wrong.synthetic.invalid')
        context.load_cert_chain(server['cert'], server['key'])
        origin_ca_pem, origin_ca_der = server['root_pem'], server['root_der']
        route.material['origin_leaf_sha256'] = server['leaf_sha256']
    if name == 'custom-ca-untrusted':
        wrong_root, _ = _root('unrelated origin root')
        origin_ca_pem = _private(work / 'unrelated-ca.pem', _pem(wrong_root))
        origin_ca_der = _private(work / 'unrelated-ca.der', _der(wrong_root))
    route.native_env['NODE_EXTRA_CA_CERTS'] = str(origin_ca_pem)
    route.production_config['ca_der'] = str(origin_ca_der)
    route.material['origin_configured_ca_sha256'] = hashlib.sha256(origin_ca_pem.read_bytes()).hexdigest()

    if name in _MTLS:
        trusted_root, trusted_key = _root('trusted synthetic client root')
        trusted_path = _private(work / 'client-trust.pem', _pem(trusted_root))
        context.load_verify_locations(cafile=str(trusted_path))
        context.verify_mode = ssl.CERT_REQUIRED
        signer, signer_key = trusted_root, trusted_key
        if name == 'mtls-untrusted-client':
            signer, signer_key = _root('untrusted synthetic client root')
        intermediate_key = _rsa()
        intermediate = _certificate('synthetic client intermediate', intermediate_key,
                                    signer, signer_key, ca=True, path_length=0)
        client_key = _rsa()
        client = _certificate('synthetic parity client', client_key,
                              intermediate, intermediate_key, client=True)
        client_pem = _private(work / 'client.pem', _pem(client) + (b'' if name == 'mtls-incomplete-chain' else _pem(intermediate)))
        key_path = _key_file(work, 'client-key.pem', _rsa() if name == 'mtls-wrong-key' else client_key)
        if name != 'mtls-missing':
            route.native_env.update(CLAUDE_CODE_CLIENT_CERT=str(client_pem), CLAUDE_CODE_CLIENT_KEY=str(key_path))
            route.production_config.update(client_cert_pem=str(client_pem), client_key_pem=str(key_path))
        route.expectations['authenticated_client_sha256'] = hashlib.sha256(_der(client)).hexdigest() if name == 'mtls-valid' else None
        route.material['trusted_client_ca_sha256'] = hashlib.sha256(_der(trusted_root)).hexdigest()
        route.material['client_material_boundary'] = 'leaf + intermediate, no root; wrong-key is local construction failure, untrusted/incomplete are chain failures'

    if name.startswith('proxy-'):
        secure = name != 'proxy-http-connect'
        proxy_context = None
        if secure:
            proxy = _server_material(work, 'proxy', hostname='wrong.synthetic.invalid' if name == 'proxy-https-wrong-host' else 'localhost')
            proxy_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            proxy_context.minimum_version = ssl.TLSVersion.TLSv1_2
            proxy_context.load_cert_chain(proxy['cert'], proxy['key'])
            proxy_context.set_alpn_protocols(['http/1.1'])
            trust_proxy = name != 'proxy-https-untrusted'
            native_bundle = origin_ca_pem.read_bytes() + (proxy['root_pem'].read_bytes() if trust_proxy else b'')
            route.native_env['NODE_EXTRA_CA_CERTS'] = str(_private(work / 'native-origin-and-proxy-ca.pem', native_bundle))
            route.production_config['proxy_ca_der'] = str(proxy['root_der'] if trust_proxy else origin_ca_der)
            route.material['proxy_leaf_sha256'] = proxy['leaf_sha256']
            route.material['proxy_configured_ca_sha256'] = hashlib.sha256((proxy['root_der'] if trust_proxy else origin_ca_der).read_bytes()).hexdigest()
        route.ingress = _Ingress(route, peer, wire_port, proxy_context=proxy_context, connect=True)
        url = ('https' if secure else 'http') + '://localhost:' + str(route.ingress.listen_port)
        route.native_env.update(HTTPS_PROXY=url, HTTP_PROXY=url, NO_PROXY='', no_proxy='')
        route.production_config['proxy_url'] = url
        route.local_ports = [route.ingress.listen_port]
    elif name == 'direct-unix-tls':
        path = work / 'origin.sock'
        if len(os.fsencode(path)) >= 104:
            raise ValueError('fixture Unix socket path exceeds portable sockaddr_un bound')
        route.ingress = _Ingress(route, peer, wire_port, unix_path=path)
        route.native_env['ANTHROPIC_UNIX_SOCKET'] = str(path)
        route.production_config['direct_unix_socket'] = str(path)
        route.unix_paths.append(str(path))
        route.local_ports = []

    plan = route.script['transport']
    if name == 'connection-close':
        plan['close_after_response'] = True
    if name in ('stream-chunked', 'stream-chunked-truncated'):
        plan.update(framing='chunked', body_split=17)
    if name in _STREAM_FAILURES:
        # Closed blocks plus a terminal stop_reason may succeed without
        # message_stop (native Bkn). Cut after a completed text block but
        # BEFORE the real terminal message_delta, never at a guessed offset.
        plan.update(terminate_after_bytes='before-terminal-message-delta', close_after_response=True)
        if name == 'stream-truncated':
            plan.update(framing='content-length', declared_extra_bytes=31)
        route.expectations['commitment_boundary'] = 'completed non-thinking text block before forced EOF and before terminal stop_reason; no successful terminal result or invisible replay'
    if name == 'stream-backpressure':
        plan.update(framing='chunked', body_split=4096, inter_chunk_delay=0,
                    read_pause_seconds=.25, peer_socket_sndbuf=8192,
                    generated_text_bytes=2 * 1024 * 1024, retain_write_timings=True)
        route.production_config['consumer_pause_ms'] = 250
        route.expectations['backpressure_boundary'] = 'record actual native/production pause points and peer write timing; native stdout pause alone is not SDK network-pull proof'
    peer.context = _ContextObserver(context, route, peer)
    return route
