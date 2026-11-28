"""Real local socket/OpenSSL regressions; no native/provider execution.

Main runs these with the existing unittest discovery after independent review.
These tests qualify the observation mechanism only, not native parity.
"""
from pathlib import Path
import socket
import hashlib
import signal
import ssl
import struct
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest

from compression import certificates, capture_integrity
from compare import tls_evidence
from wire import EndpointCapture, EndpointContext, capture_complete, LIMIT
from peer import load


class EndpointBehavior(unittest.TestCase):
    def root(self, tmp):
        root=Path(tmp)
        for lane in ['native','production']: (root/lane).mkdir()
        return root

    def assert_accounting(self, root, capture, eligible=True):
        self.assertTrue(capture.connections)
        self.assertEqual(capture.errors,[])
        self.assertEqual(capture_complete(capture.connections),eligible,capture.connections)
        for row in capture.connections:
            base=root/row['lane']/f'connection-{row["connection"]}'
            received=Path(str(base)+'.in.tls').read_bytes()
            sent=Path(str(base)+'.out.tls').read_bytes()
            produced=Path(str(base)+'.out.produced.tls').read_bytes()
            unsent=Path(str(base)+'.out.unsent.tls').read_bytes()
            self.assertEqual(len(received),row['bytes_in'])
            self.assertEqual(len(sent),row['bytes_out'])
            self.assertEqual(len(produced),row['produced_bytes'])
            self.assertEqual(len(unsent),row['unsent_bytes'])
            self.assertEqual(produced,sent+unsent)
            for key,data in [('in',received),('out',sent),('produced',produced),('unsent',unsent)]:
                self.assertEqual(row['sha256_'+key],hashlib.sha256(data).hexdigest())
            self.assertIn('unknown',row['peer_receipt'])
            self.assertFalse(row['send_in_progress'])
            self.assertTrue(row['worker_quiescent'])

    def assert_raw_corruption_rejected(self,root,capture,lanes,handshakes=()):
        def evidence(): return tls_evidence(root,capture.connections,lanes=lanes,handshakes=handshakes)[1]
        self.assertEqual(evidence(),[])
        if not handshakes:
            self.assertTrue(capture_integrity({'wire_connections':capture.connections},lanes,root)['observed'])
        for row in capture.connections:
            for suffix in ['in','out','out.produced','out.unsent']:
                path=root/row['lane']/f'connection-{row["connection"]}.{suffix}.tls'
                original=path.read_bytes()
                try:
                    path.unlink()
                    self.assertTrue(evidence(),(row['lane'],suffix,'missing'))
                    if not handshakes:
                        self.assertFalse(capture_integrity({'wire_connections':capture.connections},lanes,root)['observed'])
                    path.write_bytes(bytes([original[0]^1])+original[1:] if original else b'x')
                    self.assertTrue(evidence(),(row['lane'],suffix,'corrupt'))
                    if not handshakes:
                        self.assertFalse(capture_integrity({'wire_connections':capture.connections},lanes,root)['observed'])
                finally: path.write_bytes(original)
        self.assertEqual(evidence(),[])

    def contexts(self, root, version):
        cert=certificates(root)
        server=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server.load_cert_chain(cert/'leaf.pem',cert/'key.pem')
        server.minimum_version=server.maximum_version=version
        server.set_alpn_protocols(['http/1.1'])
        client=ssl.create_default_context(cafile=str(cert/'ca.pem'))
        client.minimum_version=client.maximum_version=version
        client.set_alpn_protocols(['http/1.1'])
        return server,client

    def test_real_tls_reuse_split_headers_stream_and_exact_raw_inventory(self):
        for version in [ssl.TLSVersion.TLSv1_2,ssl.TLSVersion.TLSv1_3]:
            with self.subTest(version=version),tempfile.TemporaryDirectory() as tmp:
                root=self.root(tmp); server,client=self.contexts(root,version)
                requests=[]; received=[]
                payload=b'HTTP/1.1 200 OK\r\nX-Order: first\r\nX-Order: second\r\nX-Bytes: \xff\r\nContent-Length: 6\r\n\r\n'+b'caf\xc3\xa9!'
                def handle(carrier,row):
                    carrier.settimeout(3)
                    tls=EndpointContext(server).wrap_socket(carrier,server_side=True)
                    try:
                        self.assertEqual(tls.version(),version.name.replace('_','.'))
                        self.assertEqual(tls.selected_alpn_protocol(),'http/1.1')
                        stream=tls.makefile('rb')
                        try:
                            for turn in range(2):
                                lines=[]
                                while True:
                                    line=stream.readline(65537); lines.append(line)
                                    if line==b'\r\n': break
                                    if not line: raise EOFError('partial test request')
                                requests.append(b''.join(lines))
                                for byte in payload: tls.sendall(bytes([byte]))
                        finally: stream.close()
                    finally: tls.close()
                capture=EndpointCapture(root,handle)
                try:
                    for lane in ['native','production']:
                        capture.lane=lane
                        with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as raw:
                            with client.wrap_socket(raw,server_hostname='api.anthropic.com') as tls:
                                for turn in range(2):
                                    request=f'GET /{turn} HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n'.encode()
                                    tls.sendall(request)
                                    response=bytearray()
                                    while len(response)<len(payload):
                                        data=tls.recv(len(payload)-len(response))
                                        if not data: raise EOFError('partial test response')
                                        response.extend(data)
                                    received.append(bytes(response))
                finally: capture.close()
                self.assertEqual(requests,[f'GET /{turn} HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n'.encode() for lane in range(2) for turn in range(2)])
                self.assertEqual(received,[payload]*4)
                self.assertEqual(len(capture.connections),2)
                self.assert_accounting(root,capture)
                self.assertTrue(capture_integrity({'wire_connections':capture.connections},['native','production'],root)['observed'])
                self.assertFalse(capture_integrity({'wire_connections':capture.connections[:1]},['native','production'],root)['observed'])
                self.assertFalse(capture_integrity({'wire_connections':[]},['native'],root)['observed'])
                self.assert_raw_corruption_rejected(root,capture,['native','production'])

    def test_real_certificate_rejection_retains_cause_and_all_production(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); server,_=self.contexts(root,ssl.TLSVersion.TLSv1_3)
            causes=[]
            def handle(carrier,row):
                carrier.settimeout(3)
                try: EndpointContext(server).wrap_socket(carrier,server_side=True)
                except ssl.SSLError as error: causes.append(error.reason); raise
            capture=EndpointCapture(root,handle)
            client=ssl.create_default_context()  # generated CA deliberately not trusted
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as raw:
                    with self.assertRaises(ssl.SSLCertVerificationError):
                        client.wrap_socket(raw,server_hostname='api.anthropic.com')
            finally: capture.close()
            self.assertEqual(causes,['TLSV1_ALERT_UNKNOWN_CA'])
            self.assert_accounting(root,capture)
            row=capture.connections[0]
            self.assertGreater(row['bytes_in'],0); self.assertGreater(row['produced_bytes'],0)
            self.assertEqual(row['endpoint_error']['class'],'SSLError')
            self.assertNotEqual(row['receive_terminal'],'eof')
            # The signer and gzip calibration use this same native-only raw
            # predicate, independently of their required successful workload.
            self.assert_raw_corruption_rejected(root,capture,['native'])

    def test_closed_peer_cannot_receive_late_bytes_reset_is_not_eof(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); ready=threading.Event(); release=threading.Event()
            payload=b'late encrypted output'; causes=[]
            def handle(carrier,row):
                carrier.settimeout(3); ready.set()
                if not release.wait(3): raise TimeoutError('reset barrier')
                try: carrier.recv(1)
                except ConnectionResetError: causes.append('reset')
                try: carrier.send_produced(payload)
                except OSError: causes.append('send-failed')
            capture=EndpointCapture(root,handle)
            try:
                client=socket.create_connection(('127.0.0.1',capture.port),timeout=3)
                self.assertTrue(ready.wait(3))
                client.setsockopt(socket.SOL_SOCKET,socket.SO_LINGER,struct.pack('ii',1,0))
                client.close(); release.set()
            finally: release.set(); capture.close()
            self.assertEqual(causes,['reset','send-failed'])
            self.assert_accounting(root,capture)
            row=capture.connections[0]
            self.assertEqual(row['receive_terminal'],'reset')
            self.assertEqual(row['bytes_out'],0)
            self.assertEqual(row['unsent_bytes'],len(payload))
            self.assertEqual((root/'native/connection-0.out.unsent.tls').read_bytes(),payload)

    def test_real_backpressure_partial_send_preserves_exact_unsent_suffix(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); finished=threading.Event(); payload=b'0123456789abcdef'*131072
            def handle(carrier,row):
                carrier.setsockopt(socket.SOL_SOCKET,socket.SO_SNDBUF,4096)
                carrier.settimeout(.1)
                try: carrier.send_produced(payload)
                finally: finished.set()
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as client:
                    client.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096)
                    self.assertTrue(finished.wait(3))  # deliberately no reads
            finally: capture.close()
            self.assert_accounting(root,capture,eligible=False)
            row=capture.connections[0]
            self.assertGreater(row['bytes_out'],0); self.assertLess(row['bytes_out'],len(payload))
            self.assertEqual(row['unknown_send_bytes'],0)
            self.assertGreater(row['unsent_bytes'],0)
            self.assertEqual((root/'native/connection-0.out.tls').read_bytes(),payload[:row['bytes_out']])
            self.assertIn('send_error',row)
            self.assertEqual(row['operation_failure']['class'],'TimeoutError')
            self.assertEqual(tls_evidence(root,capture.connections,lanes=['native'])[1],[])

    @unittest.skipUnless(Path('/dev/full').exists(),'requires real ENOSPC sink')
    def test_actual_storage_failure_never_certifies_observation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp)
            def handle(carrier,row):
                carrier.files['produced'].close()
                carrier.files['produced']=open('/dev/full','wb',buffering=0)
                carrier.send_produced(b'not sent after storage failure')
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as client:
                    self.assertEqual(client.recv(1),b'')
            finally: capture.close()
            self.assertFalse(capture_complete(capture.connections))
            row=capture.connections[0]
            self.assertTrue(row['capture_errors']); self.assertEqual(row['bytes_out'],0)
            self.assertGreater(row['unsent_bytes'],0)

    def test_actual_capture_budget_failure_keeps_observed_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp)
            def handle(carrier,row): carrier.send_produced(b'x'*(LIMIT+1))
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as client:
                    self.assertEqual(client.recv(1),b'')
            finally: capture.close()
            row=capture.connections[0]
            self.assertEqual(row['produced_bytes'],LIMIT+1)
            self.assertEqual(row['retained_produced'],LIMIT)
            self.assertEqual(row['bytes_out'],0)
            self.assertFalse(capture_complete(capture.connections))

    def test_actual_worker_deadline_is_forced_not_complete(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); ready=threading.Event()
            def handle(carrier,row): ready.set(); carrier.recv(1)
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3):
                    self.assertTrue(ready.wait(3)); capture.close(timeout=.01)
            finally:
                capture.close(timeout=.01)
            self.assertTrue(capture.errors)
            self.assertTrue(capture.connections[0]['forced_shutdown'])
            self.assertTrue(capture.connections[0]['worker_quiescent'])
            self.assertFalse(capture_complete(capture.connections))

    def test_real_rejected_tls_auxiliary_inventory_covers_zero_http(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); server,_=self.contexts(root,ssl.TLSVersion.TLSv1_3)
            routes=load('endpoint_actual_rejection_routes',str(Path(__file__).resolve().parents[1]/'anthropic_transport_cases.py'))
            peer=SimpleNamespace(directory=root,lane='native',errors=[])
            route=SimpleNamespace(lock=threading.Lock(),handshakes=[])
            observer=routes._ContextObserver(EndpointContext(server),route,peer)
            def handle(carrier,row):
                carrier.settimeout(3)
                observer.wrap_socket(carrier,server_side=True)
            capture=EndpointCapture(root,handle)
            client=ssl.create_default_context()
            try:
                for lane in ['native','production']:
                    peer.lane=capture.lane=lane
                    with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as raw:
                        with self.assertRaises(ssl.SSLCertVerificationError):
                            client.wrap_socket(raw,server_hostname='api.anthropic.com')
                    # Wait for this real failed handshake/drain to finish before
                    # changing the fixture lane, without invoking a fake client.
                    capture.workers[-1].join(3)
                    self.assertFalse(capture.workers[-1].is_alive())
            finally: capture.close()
            # A real reset is retained as a drain failure, not renamed EOF or
            # suppressed to manufacture successful carrier delivery.
            failed_drains=[row for row in route.handshakes if row['rejected_carrier']['termination']=='error']
            self.assertEqual(len(peer.errors),len(failed_drains))
            self.assertEqual(len(route.handshakes),2)
            self.assertTrue(all(row['state']=='handshake-failed' and row['ssl_reason']=='TLSV1_ALERT_UNKNOWN_CA' for row in route.handshakes))
            self.assert_accounting(root,capture)
            self.assert_raw_corruption_rejected(root,capture,['native','production'],route.handshakes)
            for row in route.handshakes:
                path=root/row['lane']/row['rejected_carrier']['file']; original=path.read_bytes()
                try:
                    path.unlink()
                    self.assertTrue(tls_evidence(root,capture.connections,handshakes=route.handshakes)[1])
                    path.write_bytes(original+b'x')
                    self.assertTrue(tls_evidence(root,capture.connections,handshakes=route.handshakes)[1])
                finally: path.write_bytes(original)

    def test_rejected_drain_shutdown_failure_keeps_declared_empty_artifact(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp)
            routes=load('endpoint_shutdown_failure_routes',str(Path(__file__).resolve().parents[1]/'anthropic_transport_cases.py'))
            peer=SimpleNamespace(directory=root,lane='native',errors=[])
            observer=routes._ContextObserver(None,SimpleNamespace(),peer)
            row={'lane':'native','observation_ordinal':1}
            # A real closed descriptor makes shutdown fail before the first
            # receive. The required zero-byte artifact must still exist; the
            # failed operation must not become EOF or a successful drain.
            carrier=socket.socket(); carrier.close()
            observer._drain_rejection(carrier,row)
            state=row['rejected_carrier']
            self.assertEqual((root/'native'/state['file']).read_bytes(),b'')
            self.assertEqual(state['bytes'],0)
            self.assertEqual(state['termination'],'error')
            self.assertEqual(state['failure_class'],'OSError')
            self.assertIsInstance(state['errno'],int)
            self.assertEqual(peer.errors,[{'stage':'rejected-handshake-drain','lane':'native',**state}])

    def test_actual_local_key_failure_allows_only_separately_declared_empty_lanes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); server,_=self.contexts(root,ssl.TLSVersion.TLSv1_3)
            other=certificates(root,'unrelated-key')
            capture=EndpointCapture(root,lambda carrier,row: EndpointContext(server).wrap_socket(carrier,server_side=True))
            try:
                client=ssl.create_default_context()
                with self.assertRaises(ssl.SSLError):
                    client.load_cert_chain(root/'gzip-certificates/leaf.pem',other/'key.pem')
            finally: capture.close()
            self.assertEqual(capture.connections,[])
            self.assertTrue(tls_evidence(root,capture.connections)[1])
            self.assertEqual(tls_evidence(root,capture.connections,absent_lanes=['native','production'])[1],[])
            (root/'native/unexpected.tls').write_bytes(b'not an absent connection')
            self.assertTrue(tls_evidence(root,capture.connections,absent_lanes=['native','production'])[1])

    def test_real_tls_deadline_expiring_before_socket_read_is_not_endpoint_close(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); server,client=self.contexts(root,ssl.TLSVersion.TLSv1_3)
            done=threading.Event(); causes=[]
            def handle(carrier,row):
                carrier.settimeout(3)
                tls=EndpointContext(server).wrap_socket(carrier,server_side=True)
                try:
                    deadline=time.monotonic()+.01
                    time.sleep(.02)  # expire the actual operation clock before WANT_READ
                    try: tls._call(tls.tls.read,1,deadline=deadline)
                    except TimeoutError as error: causes.append(type(error).__name__); raise
                finally: done.set(); tls.close()
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3) as raw:
                    with client.wrap_socket(raw,server_hostname='api.anthropic.com'):
                        self.assertTrue(done.wait(3))  # no application bytes sent
            finally: capture.close()
            self.assertEqual(causes,['TimeoutError'])
            self.assert_accounting(root,capture,eligible=False)
            row=capture.connections[0]
            self.assertEqual(row['receive_terminal'],'deadline-expired-before-read')
            self.assertEqual(row['operation_failure']['class'],'TimeoutError')
            self.assertEqual(tls_evidence(root,capture.connections,lanes=['native'])[1],[])

    @unittest.skipUnless(hasattr(signal,'setitimer'),'requires POSIX interval signals')
    def test_actual_interrupted_socket_read_keeps_raw_evidence_but_fails_eligibility(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=self.root(tmp); ready=threading.Event(); release=threading.Event(); carriers=[]
            def handle(carrier,row):
                carrier.settimeout(3); carriers.append(carrier); ready.set()
                if not release.wait(3): raise TimeoutError('interruption test barrier')
            def interrupt(number,frame): raise InterruptedError('actual SIGALRM during socket read')
            capture=EndpointCapture(root,handle)
            try:
                with socket.create_connection(('127.0.0.1',capture.port),timeout=3):
                    self.assertTrue(ready.wait(3))
                    previous=signal.signal(signal.SIGALRM,interrupt)
                    timer=signal.setitimer(signal.ITIMER_REAL,.02)
                    try:
                        # Signals are dispatched on Python's main thread. This
                        # thread exclusively performs the real endpoint read;
                        # the capture worker waits until it is finished.
                        with self.assertRaises(InterruptedError): carriers[0].recv(1)
                    finally:
                        signal.setitimer(signal.ITIMER_REAL,*timer)
                        signal.signal(signal.SIGALRM,previous)
            finally: release.set(); capture.close()
            self.assert_accounting(root,capture,eligible=False)
            self.assertEqual(capture.connections[0]['operation_failure']['class'],'InterruptedError')
            self.assertEqual(tls_evidence(root,capture.connections,lanes=['native'])[1],[])


if __name__=='__main__': unittest.main()
