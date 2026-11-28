# CC 2.1.309 production-boundary parity oracle

This is a review-gated **campaign runner**, not a result. No campaign, image build,
Rust build or regression run was performed while authoring it. Every fixture and
coverage row starts unexecuted. The coordinator runs the commands below only after
independent source review and integrated dependency cutover.

## Response145 actual-owner cutover (source only)

The four original response profiles now require `--response-driver` and
`--response-build-provenance`. The driver is the actual **noli-server library-test
Cargo artifact**, bound to the same complete integrated source fingerprint as the
adapter driver. It selects
`gateway::executor::response_campaign::composed_response_boundary` with an explicit
private `PARITY_CONFIG`. Main must build/review this artifact; this author ran no
build, test, formatter, smoke, native binary or provider request.

For all original27 scenarios, `response.py::response_cases` supplies genuine peer
responses, including all five SDK-header subcases, all three application-delay
subcases, changing-generation OAuth401 versus non-refreshing API-key401, caller
interrupt before headers/after Start, header timeout and a real byte-watchdog
control. The Start/Usage/output error variants run actual selected producer
recovery, never an ordinal replay. Original scenario/source expectations and
the existing nine managed/native workloads remain unchanged; their previous
evidence is not rewritten or promoted by this source change.

Each original profile/scenario retains per-case `native`, `production`, and
**separate `adapter/production`** evidence. The primary production consumer uses
the immutable selected SDK, installed bridge, real session capability and real
production `Source`, router, OAuth access service, listener, executor, Anthropic
adapter and SQLite ledger. Only the separate adapter control consumes the first
captured native request body/header binding. No native continuation body is
inserted into the composed producer, and no fixture retries a gateway request.
Genuine producer continuations have distinct authenticated gateway request IDs.
The transparent observation wrappers delegate routing/debit/transport unchanged;
there is no no-op debit, fixed route or replacement decoder in this probe.

The isolated selected-producer profile writes the real `ProfileLauncher` empty
overlay (`agent/noli-empty.yml`) before launch, alongside its existing config and
egress isolation. Missing overlay or early producer exit remains a hard failure;
zero upstream requests never count as a successful consumer run.

Scripted response pacing waits only **between** body chunks, never after the final
chunk or before a chunked terminator. The existing peer stop event interrupts a
pending interchunk wait without changing the watchdog script or capture-close
deadlines. Such cancellation closes that HTTP response as incomplete, retains the
planned full body separately from actual bytes, and records no response-completed
timestamp. Socket-pair regressions cover both framing modes: final-chunk completion
without any wait and real stop-event interruption with no remaining body or false
chunked terminator. Endpoint-worker cleanup remains strict, not a waived failure.

`compare_composed` retains physical HTTP starts/completions/partials, TLS
connections, actual shared `AttemptProgress` commitment, per-request attempt IDs,
canonical Count quality/value, finalized pinned cost and actual caller-budget
before/after values. A later attempt in the same committed request or duplicate
attempt debit fails. Native CLI aggregate usage, selected assistant-history usage
and canonical per-attempt snapshots remain distinct, including absent/null/zero.
Raw headers/body/order, CCH and ClientHello differences remain decisive rather
than being normalized away. Endpoint capture v2's produced/accepted/unsent and
rejected-tail reconciliation remains mandatory for both endpoints, as do full
descendant terminal and fail-closed network destination audits. Only actual
listener/token ports and explicitly isolated SDK Unix sockets join the peer port
in the composed audit; there is no arbitrary-loopback wildcard.

The immutable selected HTTP SDK is invoked directly for SDK retry precedence at
its actual `AnthropicMessagesClient.messages.create.asResponse` owner, using the
explicit selected ELF's established `BUN_BE_BUN=1 --no-env-file` convention.
This is **not** an executed raw Claude SDK comparison: unchanged Claude CLI main
sets HTTP SDK retries0, so its native application behavior is retained separately,
and the raw selected SDK is compared to the original recovered SDK contract.
The selected18.12.6 `anthropic-client.ts` differs: ms0 is accepted instead of
falling through to seconds, negative ms falls through to seconds instead of
bounded jitter, and oversized positive ms is accepted before its configured delay
cap rejects the retry. These are explicit failed comparisons. Fixing that owner
requires the selected SDK release owner and explicit authorization to change the
immutable pins; no copied retry formula or gateway workaround is permitted.

Essential/analytics producer cases use actual native **default first-party
HTTPS**, a private cert with exact localhost/api.anthropic.com SANs, mandatory
verification, hosts-only loopback DNS and a local443 endpoint. Only the analytics
case enables native nonessential traffic; only its actual authenticated401 then
anonymous resend can satisfy that contract. Missing native activation/auth or
selected Noli settings/policy/Anthropic-analytics counterparts remains an explicit
failed/unsupported producer comparison, not a general OAuth equivalence or a
request to add telemetry. Native stored-token refresh/cache internals, raw native
SDK invocation and backend accounting are not inferred from CLI output.

Caller145's matched-input preparation is independent: optional controlled
`synthetic_identity` has exact lowercase account/session UUIDs and hex64 device
ID; captured safe headers are available for all four **separate adapter** labels.
Credentials/framing never come from capture, and subscription/session ownership
still belongs to the authenticated account/capability. ON/OC retain SDK/CLI prefix
and fingerprint differences; canonical serialization/order remains a real
difference. None of this grants native provenance or full parity to canonical
producer bytes. The managed SDK's actual minted session remains its owner, not a
session field borrowed from captured native JSON.

After independent source review, Main should compile the server library-test
artifact together with the existing adapter and managed artifacts, retain their
actual Cargo JSON/build records, run the existing oracle/endpoint regressions,
and invoke the existing controller with its normal immutable inputs plus:

```sh
--response-driver "$REVIEWED_NOLI_SERVER_LIB_TEST" \
--response-build-provenance "$RESPONSE_BUILD_JSON" \
--omp-release "$EXPLICIT_SELECTED_RELEASE" \
--bridge-release "$EXPLICIT_SELECTED_BRIDGE" \
--profile api-key-native --profile oauth-native \
--profile api-key-canonical --profile oauth-canonical --scenario all
```

Run the existing nine genuine managed/native workloads separately with their
unchanged drivers. This source handoff makes no runtime, packaging or publication
claim and does not close any historical failed campaign. The older adapter-only
descriptions below apply to the separately typed adapter control, not to the new
primary response owner.


## Authority and boundaries

- `../../fixtures/anthropic-parity/profiles.json` pins the official linux-x64
  2.1.309 ELF (`4d704a8aecbe038affa3000f498ae17c1b4f753add8facb8764120affc99b658`,
  293469552 bytes), historical Noli base, auth/producer/model/features/trust and
  explicitly null proxy/socket. The actual reviewed revision/build is supplied at
  execution and checked against current source fingerprints.
- `selected-runtime.json` in that fixture directory is the single authority for
  ProducerImplement's measured 18.12.6 ELF, seven primary package trees, bridge,
  actual-smoke argv and expected dispatch/usage contract. Readiness's Bun 1.4.3 is
  not an executed runtime identity. 18.10.4 is historical, not silently selected.
  This is not a complete transitive third-party package-closure qualification.
- `retained-provenance.json` pins original reference-capture runners, original production
  driver, original synthetic native capture, original manifest and provenance.
  Their bytes are never modified. The new Rust integration test adapts the retained
  driver to the current production API; it does not reconstruct a transport builder.
  The retained certificate/ClientHello parser is imported read-only. The scripted
  HTTP handler and actual endpoint-owned TLS observation are described below;
  the old forwarding relay is no longer in the client/origin path.
- The native lane executes the **unchanged official ELF** with synthetic credentials
  under external syscall observation. It is neither extracted JS execution nor an independent Noli port.
  The verified ELF is copied unchanged from the read-only input into executable
  tmpfs, rehashed against the official pin and its actual execution path/hash retained.
- The primary response production lane now uses the actual composed owners above;
  the separate adapter control still calls actual `AnthropicAdapter::send`.
  API-key/OAuth and native/canonical labels retain their own captured safe-header
  binding and independently controlled identity, without trusting captured auth
  or granting managed/native producer provenance. Canonical and subscription
  identity/session/prefix differences remain visible, not silently normalized.
  If native wire is gzip, original compressed bytes remain untouched; only the
  separate adapter declares/checks its bounded decoded-input transform. Generated
  metadata/session/device/turn and endpoint/trust identities stay private.
- The optional real managed lane invokes the producer-owned
  `anthropic_managed_parity` executable, testing SDK → installed bridge → listener →
  executor → adapter → ledger, for API-key and subscription, including restart.
  Its two actual runtime records, binary/package/bridge hashes, native sessions,
  sends and ledger counters are checked. This is **not a matched native-versus-managed
  byte oracle**; its profile remains open for that stronger claim.
- Explicit `selected-native-branches` preserves the original eight scenario labels
  and adds `ToolMutationSupported`. `ToolMutation` keeps Sonnet4.6→Opus4.6 and
  read-transport retirement/restoration as an unsupported-control negative, not a
  raw-prefix/native-control positive. `ToolMutationSupported` starts with Opus5.5
  for its four native tool/effort-control and signed-prefix requests, retiring and
  restoring bash, then selects Opus5 at the explicit model/cache boundary. Initial
  Opus5 has native controls but lacks the signed-prefix binding required by this
  positive branch. Stable prefix, signed history and exact usage assertions remain.
  Compaction/empty-method optouts/nonempty-method policy toggles/overflow,
  retry/malformed stream and native short-tier warming/off remain required.
  All nine runtime and ledger scenario records, including `ContextPolicy`, must
  appear exactly once in each set. Runtime evidence labels actual initial/request
  models and projected tool/effort capabilities; the two tool scenarios cannot
  stand in for one another. Software pins are unchanged; adding the supported
  branch does not enable a capability on the unsupported models or certify parity.
  Warming uses real scheduling and a supported forced decision;
  it is not natural economic eligibility, a free operation or CC `cache_touch` proof.
- `selected-auto`, `selected-direct-sdk` and `selected-helpers` are complementary
  boundaries, not unchanged-CC differentials. Auto binds its seeded copies back to
  the same independently checked seven packages/ELF/bridge; direct SDK uses Q's
  explicit selected-ELF launcher and `ANTHROPIC_DIRECT_SDK_RUNTIME` endpoint record.
  Helpers exercise genuine Rust role constructors, executor, adapter and ledger;
  they do not claim to execute the selected native SDK. Generic compatible Bun or
  a caller-supplied digest cannot acquire exact-selected-runtime qualification.
- Recovered-source, extracted/instrumented, unmodified-native, implemented,
  matched-profile and backend-observed evidence classes are distinct in
  `qualification.json`. A port agreeing with itself never passes a native row.
  Existing live observations are not imported as new profile passes.
- Syscall auditing requires `strace -yy` current socket identities and observed
  process/descriptor lifecycle (fork/CLONE_FILES, close/range, dup and exec).
  Descriptor numbers are never shared between unrelated processes. Opaque non-NULL
  addresses, descriptor transfer and io_uring fail closed, even on failed sends.
  Origin TLS is observed at the actual fixture endpoint, without the old extra
  TCP forwarding relay. Actual reads, socket-accepted sends, OpenSSL production
  and unsent output have separate bounded artifacts; see the endpoint boundary
  below. Reset is never EOF, and socket acceptance never proves peer receipt.
  Nonreturning `exit`/`exit_group` records require the matching terminal exit
  status. The sole additional unresolved-outcome classification is a resumed
  close of a decoded absolute local-file descriptor absent from the socket table,
  interrupted by an observed zero-status `exit_group` in its observed CLONE_THREAD
  group. Capture must be complete, every observed group member must exit zero, and
  close must be that thread's last syscall. Deleted-file annotations are decoded;
  socket/opaque closes, unresolved transfers/sends/lifecycle changes, mismatched
  resumes and missing/nonzero shutdown evidence still fail closed. This classifies
  a non-network shutdown race, not a successful close or a general `?` exemption.
  Classified closes retain `outcome: unresolved` in `shutdown_local_closes`.
  Unknown `???(` operation records retain their PID, zero-based raw line index and
  unmodified syscall text in `unknown_syscalls`. Both completed `???() = ?` and
  unfinished unknowns make `trace_complete` false, even with all-zero terminal
  statuses; terminal evidence cannot reconstruct missing operations/arguments.
  Message destinations are parsed only from structural `msg_name` fields, never
  from quoted application payloads.
  Resolver/probe observations are classified narrowly, not allowed as new payload
  routes: an observed AF_UNIX stream connect to `/var/run/nscd/socket` returning
  ENOENT; an observed AF_INET/AF_INET6 SOCK_DGRAM connect with IPPROTO_IP (default)
  or explicit IPPROTO_UDP, returning0 to the matching loopback address at port0;
  and an observed bound NETLINK_ROUTE raw socket issuing the exact20-byte,
  kernel-addressed RTM_GETADDR request/dump. The latter retains observed bind,
  getsockname and current ROUTE identity. Successful nscd connections, different
  paths/results, non-loopback/nonzero-port probes, netlink mutations/malformed
  requests and unresolved outcomes fail closed. None authorizes later payloads.
  `write`/`writev` join send-family auditing for tracked or annotated sockets;
  ordinary file/pipe stdout writes do not become network destinations. Zero-copy
  `sendfile`, `splice`, `tee`, `vmsplice` and `copy_file_range` remain traced and
  audit their output descriptor, including destinationless socket provenance.
  Only decoded file/pipe outputs absent from the socket table are local transfers;
  opaque outputs fail. Descriptor reuse, dup, exec and CLONE_FILES rules still
  apply to every network payload operation.
  Resumed socketpairs are parsed structurally; resumed exits retain exact terminal
  status checking despite argument whitespace.
  Socketpair child writes after failed execs use the observed inherited table and
  current Unix inode, never executable names or payload markers. Separate denied
  attempts (including absent unscripted system-bus sockets) remain audit failures.
- Trace/stdout/stderr recorders are bounded **while running**, not merely checked
  after collection. Stdout/stderr each retain at most8MiB. The complete raw trace
  is streamed losslessly into `network.trace.gz` (at most8MiB compressed storage,
  at most128MiB input). Genuine immutable SDK software copies can exceed8MiB of
  repetitive sendfile/close text without dropping any transfer or lifecycle row.
  No filtering, sampling, deduplication, rotation or discarded prefixes are used.
  Both destination auditing and selected-runtime execution provenance consume the
  complete gzip stream through EOF/CRC checking, with128MiB expansion,1MiB per
  line and524288-record bounds. Capture uses64KiB chunks and fixed compressor
  state; audit state is bounded by the expanded-byte and record caps, rather than
  loading a second full decoded text copy. The input bound is a fixed16× raw-trace
  allowance, not a qualification that every selected-runtime execution fits it.
  Exceeding either capture cap, storage/short-write/finalization errors and drain
  failure terminate the owned process group and fail capture. Missing gzip EOF,
  incomplete lines or reader bounds fail evidence; none yields a truncated pass
  or a protocol/trust outcome. Actual full Auto completion and measured headroom
  still require integrated qualification. Original raw traces remain readable for
  offline investigation; all new campaign consumers use `network.trace.gz`.
  Target regular data files have no added size limit. Strace writes to a private
  drained pipe; a fresh isolated stdlib exec launcher closes its inherited trace
  writer before executing the exact original target. Provenance records the
  actual launcher, target command, trace filename and input/storage limits;
  auditing still requires the target's successful exec and all tracee terminals.
  Native dialogue keeps its existing bounded stream-JSON readers and deadlines.
  Peer shutdown releases pending scripted delays before the endpoint-worker join.
  Storage, accounting, operation-clock and forced-drain failures cannot qualify.
- Offline hostname resolution is a declared synthetic profile, not ambient Docker
  DNS authority. Image preparation changes only the existing single NSS `hosts:`
  rule to `hosts: files`, retaining every non-host rule. The complete image inventory
  hashes that file. Every campaign target receives read-only private `/etc/hosts`
  and `/etc/resolv.conf` bind mounts, never Docker-generated hosts or `--add-host`.
  The resolver file has no upstream nameservers; the exact hosts profile below
  deliberately assigns localhost and api.anthropic.com only to127.0.0.1.
  Numeric loopback endpoints and independently declared Unix paths are unchanged.
  Runtime checks bind NSS to the inventoried image and resolver/hosts hashes to
  selection; hosts bytes must also equal the declared profile. Before validation,
  actual NSS/resolver/hosts files and `resolver-policy.json` retain file content,
  hashes and declared hashes, including evidence for a rejected configuration.
  This requires a freshly reviewed image/inventory, not reuse of the prior image.
  No new package, DNS responder, provider response or resolver-destination whitelist
  is introduced. APIs bypassing NSS may still attempt fallback DNS; those attempts,
  including numeric external addresses, remain fail-closed destination-audit events.
  Hosts-only NSS is not a claim that every native resolver API obeys it.
  Main-owned post-review qualification must exercise actual libc and the pinned
  Bun/native resolver families under the same network-none configuration: ordinary
  localhost and declared first-party mappings must resolve to their loopback
  endpoints; an unlisted `unlisted.invalid` name must fail without any DNS syscall
  attempt. Require complete syscall evidence, config/inventory hashes and both
  original full campaigns. Source-text/wiring checks do not establish these outcomes,
  and the previously observed blocked DNS runs remain failed evidence.

### Endpoint TLS observation (Capture143; source-only, unexecuted)

The former relay had two independent TCP lifetimes. In actual response142 it
retained eight non-EOF trust-negative connections and four native output tails
`[1350,1374)` without confirmed forwarding. Those exact failed artifacts and
their audit remain immutable. A peer that has already closed/reset its socket
cannot be required to receive a later flight. A failed `sendall` also does not
report its partially accepted prefix. Waiting longer, naming reset EOF, or
discarding the encrypted24-byte suffix cannot prove all-produced-byte delivery.
No plaintext meaning is assigned to that suffix.

`wire.py` now owns the actual origin endpoint listener, **not** an intermediate
relay. The unchanged native/production clients still connect to the same logical
origins (including first-party loopback443), with their original flags, trusted
roots, hostname/ALPN/version/client-identity settings, credentials, proxy/Unix
carrier routes, security restrictions and workloads. There is no extra hidden
upstream port. The Python fixture drives its same OpenSSL context through
`SSLObject`/`MemoryBIO`, on the same worker that reads/writes its real socket.
The retained ClientHello parser and actual HTTP start/body/response assertions
remain; this is a new observation boundary, **not** an assertion of identical
old/new server scheduling, native continuation, TLS flights or full parity.

Per connection, exclusive private files retain:

- `connection-N.in.tls`: every byte actually returned by endpoint socket reads;
  `MSG_PEEK` is not counted twice. A duplicated rejected-flight carrier shares
  the same accounting, including its existing bounded drain and real errors.
- `connection-N.out.produced.tls`: every encrypted byte drained from OpenSSL's
  output BIO, before any send attempt.
- `connection-N.out.tls`: only prefixes actually accepted by `socket.send`.
  Individual returns, unlike `sendall`, supply exact progress. After the first
  failed send, subsequent produced output is retained without another send.
- `connection-N.out.unsent.tls`: the remaining produced output that was not
  accepted. Successful accounting requires `produced == accepted + unsent`,
  including exact raw prefix/suffix verification in `tls_evidence`. Unsent bytes
  are evidence of failed delivery, never successful transmission.
  An accepted/unsent split may fall inside an encrypted TLS record; neither file
  is silently padded, reassembled into peer receipt, or required to be a complete
  TLS message. The produced file retains the original output sequence.

`boundary=endpoint-tls-io-v2` cannot certify old relay or v1 endpoint records.
Each file is bound to the SHA256 accumulated on actual successful storage writes,
then independently reread/rehashed and reconciled, including same-length byte
corruption. The aggregate observed/retained counters stay separate. An interrupted
in-progress send is explicitly unknown (with its produced-file range) and fails
eligibility; it is not guessed unsent or accepted. Interrupted consuming reads
and undrained output BIO bytes likewise remain explicit unavailable evidence.
Storage/short-write/close/cap failures preserve available bounded bytes and
observed counters but cannot certify capture. Each encrypted stream remains
bounded at16MiB; output production and unsent copies also each have that bound.
Socket/BIO draining and file reconciliation use at most64KiB chunks; this is not
a total64KiB BIO-memory claim. `SSLObject.write` receives the caller-sized bounded
plaintext before its output is drained. Existing socket operation timeouts remain
total-operation deadlines (including partial sends). The existing5s worker drain
and subsequent failed-drain joins of1s **per worker** remain finite.

Actual operation timeout/expiry/interruption is recorded in `operation_failure`
and fails observation eligibility, including expiry before a socket read is
attempted. That pre-read terminal stays `deadline-expired-before-read`, never a
clean local close or EOF. Exact raw accepted/unsent accounting can still be
retained and reconciled after a timed-out operation; it does not override the
failed clock, prove delivery, or qualify the workload. Capture/drain deadlines
likewise remain failures rather than extensions of the original operation clock.

Actual receive terminal states are `eof`, `reset` (with class/errno),
`endpoint-close` (local close before observed EOF), or an error/pending state.
Endpoint-close is not a fabricated EOF: **unread peer/kernel bytes remain
unknown**. `peer_receipt` is always unknown at this socket boundary, even for a
successful send. No capture claims all bytes the remote process may have
produced, TCP acknowledgement, peer application receipt or TLS acceptance.
TLS/HTTP exceptions, send errors, unsent output and original typed-negative
predicates remain independently visible. A complete observation can therefore
record a real rejected/reset/failed connection, without declaring its delivery
complete or turning that negative into success. Nonterminal/error reads, unknown
sends, forced shutdown, missing artifacts or worker nonquiescence still fail.
Actual worker quiescence is established only after joining the owning thread;
no independent relay pumps remain.

All response, transport (including zero-HTTP origin negatives), gzip calibration/
cases and signer callers require **both** endpoint metadata eligibility and the
strict actual four-file reconciliation. The native-only signer/calibration use
their declared lane, not a fabricated production lane. Transport additionally
binds every declared rejected-flight auxiliary file to the corresponding actual
endpoint input suffix via the real socket peer identity; those files cannot be
ignored, lost or treated as unexplained extra streams. HTTP/stream/physical-count/
consumer/trust checks are not deleted. Pre-origin absent lanes are allowed only
after their original independent local-key/proxy rejection predicate is proved;
even then, every existing connection still requires all four files, and stray
TLS files fail exact inventory equality. Empty captures are not positive evidence.
Rejected-flight auxiliary files are opened exclusively **before** attempting
socket shutdown. If shutdown itself fails, the declared empty artifact remains
present and the actual failure/errno remains an error, never a manufactured EOF.
Physical inventory can then describe the failed operation without excusing its
independently failed drain/workload predicate.
The separate proxy/Unix ingress remains a carrier with its original strict
forwarding contract and retained unconfirmed tails; this change does not waive
or repair those historical failures or alter its outer-TLS observation limit.

`test_endpoint.py` adds actual local TCP/OpenSSL controls for TLS1.2/1.3,
same-connection reuse, split/repeated/opaque headers and UTF8 bodies, certificate
rejection, a peer reset followed by impossible late transmission, bounded
backpressure with an actual partial accepted prefix, storage/cap failures,
pre-read operation-clock expiry, real signal-interrupted socket reads and forced
worker drain. It checks real files, native-only signer/calibration's shared raw
predicate, zero-HTTP rejected handshakes/auxiliary tails and legitimate pre-origin
absence, with positive inventory before missing/same-length-corrupt four-file
and missing-lane checks. Obsolete relay implementation/schema pinning
tests were removed rather than repinned. These regressions have **not** been
run by the source author. Main owns independent source review, unittest
discovery, all finite/campaign runtime invocations and full unchanged-workload
qualification. Original failed evidence, unknowns, blocked producer dimensions
and production-advancement block are not superseded by this source change.


### Matched native-caller input contract (source-only Repair116)

`caller.py` binds each fresh replay input to the recorder's physical request
ordinal and exact `request-N.http`, `.json` and `.body` SHA256s. The driver requires
`production_inputs`, one schema1 descriptor per logical production call, and
validates **all** descriptors on its blocking preflight owner before constructing
the adapter or dispatching. `input`/`inputs` remain exact byte-file inputs; missing
provenance is an error, never the former empty-header fallback. Every response
campaign row, transport/mTLS case and gzip case records input provenance; actual
consumer observations add verified supplied-name/value-count and excluded-owner
field lists. Ordinary response diff rows retain the descriptors too.

Descriptor fields: `schema`, `profile`, physical `ordinal`, `capture_directory`,
`input_sha256`, and for a captured request `http_sha256`, `metadata_sha256`,
`entity_sha256`, `body_transform`. The ordinal determines all three source names;
metadata ordinal/names/method/target/version/ordered raw fields must agree with
the actual HTTP/entity, not just with a supplied digest. No header values,
credentials, guessed SDK/UA/session/betas or borrowed account state are minted
in the descriptor. Captures are fresh private synthetic artifacts, not original
retained evidence rewritten into a new result. Hash binding is not an external
signature or an attestation against a concurrent writer.
The no-follow rule below classifies absence only. Positive artifact reads still
follow links; neither path pins a root descriptor, rejects hard links or creates
an atomic snapshot. Fresh private roots and no concurrent writer remain required;
hashes do not authenticate evidence against a hostile same-UID writer.

Input profiles remain distinct:

- `matched-native-caller`: supported API-key `native-passthrough` controlled
  caller input. A strict RFC9112 H1 field-line parser decodes only SP/HTAB OWS,
  validates names/values/framing and appends allowlisted safe caller fields to
  `HeaderMap` without flattening same-name ordered repeats. Supplied native UA,
  session, Stainless and beta fields thus reach the **real** adapter merge; none
  is guessed or made an API-key default. This is input qualification, **not** a
  claim that Noli's own SDK/CLI produced those fields or body.
- `canonical-fresh-native-body`: real canonical parser plus adapter encoder;
  no imported native caller headers and no native byte/profile equality claim.
- `subscription-fresh-native-body-account-owned-identity`: existing body replay
  with production synthetic subscription account/session/body-identity ownership;
  no native header matching claim. Genuine subscription producer equivalence
  requires a supported authenticated session/identity owner, not a copied header
  or a fabricated managed caller. This change does not supply that prerequisite.
- `synthetic-production-only-native-http-absent`: separately declared pre-HTTP
  negative control, not native matched input. Both descriptor creation and driver
  require entry-aware, no-follow absence of **all five selected-ordinal names**:
  `request-N.http`, `request-N.json`, `request-N.body`, `attempt-N.json` and
  `attempt-N.partial.http`. Only a not-found lookup establishes absence; other
  lookup errors fail closed. Existing partial/malformed files, directories and
  dangling links cannot become this profile, including partial HTTP bytes left
  before the recorder writes its attempt JSON. Missing members of an otherwise
  present capture likewise reject. Other ordinals do not supply this ordinal's
  binding. Trust/key negatives with genuinely absent selected entries still
  exercise the same production construction/send path and original predicates.

The bounded supported request is `POST /v1/messages?beta=true HTTP/1.1`, with one
valid Content-Length, Host and application/json Content-Type. Unknown/unowned
caller fields, obs-fold, invalid delimiters/names/control bytes, transfer-coded
requests, repeated/unsupported content encoding, ambiguous lengths/content types
and unsupported Connection-nominated fields reject before dispatch, rather than
flattening or repairing an unrepresentable request. Cross-name ordering and
original name spelling cannot be promised by HeaderMap; the actual transport
owns them and exact HTTP comparison still detects every disagreement. OWS parsing
is HTTP input semantics, **not differential normalization**: original raw HTTP,
ordered metadata values, entity bytes and all diff ranges remain untouched.

Authorization, x-api-key, proxy authorization, cookies and authority/framing
fields are excluded from imported headers; their captured values never become
caller authority. The existing synthetic account supplies the credential; the
adapter owns Content-Type and the transport owns Host/length/encoding/connection.
In particular the retained native `Connection: keep-alive` versus missing
production Connection field remains an independent exact-HTTP difference; safe
caller input qualification does not cure or waive it. Content-Type is admitted
only when its single semantic value agrees with the existing owner. Captured
Connection values are not passed through, even when keep-alive/close is valid.

Body transforms are explicit and independently checked: `identity` requires
literal entity/input equality; response replay's `gzip-decoded` requires complete
bounded single-member decoded-byte equality; gzip runner's `gzip-json-prefix`
requires the exact decoded JSON prefix and the already-declared one-LF plus
0..256 SP/HTAB padding suffix. Raw gzip/DEFLATE/padding bytes remain retained and
compared by existing predicates. Neither transform imports Content-Encoding or
changes compressor/signing ownership, stage claims, thresholds or scenarios.

New controls are authored but **not executed**: missing/corrupt/partial capture,
partial-only HTTP with missing attempt JSON, every selected artifact's malformed
file/directory/dangling-link rejection (Rust dangling-link controls are Unix-only),
genuine selected-ordinal empty positive, wrong ordinal/body/metadata binding,
profile downgrade, HTTP syntax and unsupported representation, OWS/repeated safe
fields, gzip transforms, and a real loopback TLS
adapter send with independent raw HTTP capture. That send tests actual account
default override, same-name ordered beta survival and credential/framing fences;
its canned error response is not a header/body echo. Raw native-versus-forwarded
byte inequality remains visible even when parsed safe field values agree.
Parent-only commands after independent integrated source review:

```sh
cargo test -p noli-gateway --test anthropic_parity_oracle
python3 -m unittest discover -s crates/noli-gateway/tests/support/anthropic_parity -p test_oracle.py
```

These synthetic controls cannot certify the unexecuted full campaign. A fresh
reviewed integrated driver/build record and the unchanged network-none campaign
contract are still required for any new observation. All old failures, physical
send/native/capture/response/exact-HTTP predicates, software pins, scenarios and
`row_passed: false`/`full_parity: false` boundaries are unchanged. No build/test,
SDK/helper/runtime import/execution, container, provider or package qualification
was performed for this source change.

### Exact098 completed campaigns and runtime repair boundary

The original full campaigns at `/tmp/noli-campaigns-098-h8re2wen` completed and
failed; they are immutable evidence, not pending runs or new repair passes.
Production/boundaries took105.18s and executed all nine profiles. Response took
265.66s:108 rows retain84 mismatches/24 blocked, with every audit and consumer
predicate passing and no parsed ClientHello structural difference. Baseline bodies
are identical; native-only/profile-specific ordered headers remain different.
Neither outcome establishes native parity. The changes below are source-only,
with independent immutable-source/root review and integrated execution still due.

Auto failed copying a file at `auto_model_tests.rs:645`, not at an arbitrary trace
size bound. Offline measurement of the explicit immutable software mounts shows:

| Copied input | Logical bytes | 4KiB copy-page budget, including directories |
| --- | ---: | ---: |
| selected ELF | 256702432 | 256704512 |
| complete SDK node_modules | 997858970 | 1077764096 |
| installed bridge | 918291 | 1093632 |
| total | 1255479693 | 1335562240 |

The old shared768MiB tmpfs cannot hold even Auto alone. `run.py` now executes each
**complete profile** in its own sequential network-none/read-only container,
confirming removal before starting the next. All scenarios/turns within that
profile remain together; no workload is skipped or split across processes to
change same-process semantics. Each ordinary profile retains768MiB scratch/2GiB
RAM. Auto has1536MiB scratch/3GiB RAM, with275050496 bytes of measured scratch
headroom and a separate1.5GiB process-memory allowance. Preflight follows the real
recursive copy, counts every copied file/page and directory (including followed
links), and rejects a copy above1408MiB rather than growing the budget without
limit. These are capacity budgets, not observed post-repair peak-memory claims.
Containers, processes, all temporary copies, generated keys and profile homes are
removed together, including after capture exceptions/timeouts. Cleanup failure
halts subsequent profiles. Raw outputs remain on the private bind mount.

Provenance records `container_base_argv` and ordered `profile_containers`
with exact argv, resources, exit/capture and cleanup results. Per-profile
`private/controller-<profile>/` retains the actual tools/resolver/selected-runtime
identities and exclusive `0.stdout`/`0.stderr` controller streams followed by
`1.stdout`/`1.stderr` cleanup streams. The shared `prepare_image.bounded_command`
owner streams each stdout/stderr directly into its private file, capped at4MiB
each (8MiB per command,16MiB per profile including cleanup). It records observed
and successfully retained byte counts, paths, exit status and distinct overflow,
timeout, storage or exit failure; observed counts are bytes actually read, not a
claim about unread data after failure. Exact bounded prefixes survive failure.
The complete-profile wall deadline remains
`max(180, scenario_count*100) + profile_deadline`; this single monotonic deadline
covers process execution and output drain and is never reset by output trickle.
Cleanup has its separate30s deadline. Failed capture kills/reaps the owned CLI
session and still attempts removal of the exact named daemon container; the
primary capture reason and cleanup outcome remain separate even if both fail.
Only completely captured zero exit or the exact completed exit1/owned-name
`No such container` outcome confirms removal. A completion/absence marker in a
truncated, failed, nonzero or timed-out capture cannot certify success. Docker
daemon logging is disabled with `--log-driver=none` for every profile container.

Diagnostic storage is not a prerequisite for attempting owned container removal.
The shared helper's keyword-only `owned_container` capability accepts only the
exact `docker rm --force <owned-name>` argv and a syntactically valid container
name. If either cleanup log cannot be opened, it launches that command **once**
with both outputs connected to the null device, using the original remaining
deadline and process-group termination/reaping path. This happens before the
first cleanup launch, not as a retry. Ordinary commands cannot use the capability
and still do not launch when their diagnostic storage is unavailable.

The command record keeps `failure: storage`, the failed stream,
`capture_unavailable: true`, `output_sink: null`, actual `spawned`/`exit_code` and
any separate execution failure (including timeout). Null-output byte counts are
explicitly unobserved, not claimed to be zero output. Even exit0 on this path
raises and leaves cleanup **failed/unconfirmed**, with no next profile or absence
inference. Existing available prefixes remain untouched. Both preparation-owned
container removals explicitly opt into the same capability; preparation's other
commands/volume removal retain their normal bounded-capture contract. No fallback
target execution, general cleanup command authority, retry or success exemption
is introduced.

The first profile also supplies campaign-level identity files. The next container
requires the exact preceding profile/scenario rows, and only the last compares
the complete accumulated campaign once. Old single-container provenance/artifact
layouts stay unchanged.

DirectSDK identity exited0 with its assertions passing. Its retained trace has
PID331 `???( <unfinished ...>` during PID299's `exit_group(0)`; **all observed
PIDs do have terminal records**. The audit now reports terminal completeness and
unfinished syscall records separately, but the unknown call still makes
`trace_complete` and `passed` false. No unknown-operation, clean-exit or shutdown
exemption is introduced. The separate cache consumer's complete/PASS audit is
not evidence that the identity trace is complete.

The origin TLS observer retains a duplicate raw carrier while OpenSSL performs
the real handshake. On rejection, OpenSSL's automatic fd close can otherwise
close TCP with unread client-flight data and manufacture a reset. The observer
now half-closes output after the emitted alert, retains and drains rejected input
to actual EOF (2s total/8MiB), then releases the carrier. The original TLS exception
is re-raised unchanged. Drain reset/timeout/storage/budget failures remain errors;
this does not certify native resets or missing bytes as expected rejection.

The original mTLS missing/untrusted/incomplete-chain and custom-CA untrusted/
wrong-host rows still contain real resets or forwarding failures. HTTPS CONNECT
and direct Unix retain24-byte unconfirmed origin tails after client EOF; their
ingress predicates remain failures, with no claim about the encrypted tail's
meaning and no demonstrated cleanup-order cure. Exact native wrong-key cause is
still unavailable. All17 transport,5 mTLS,26 gzip and signer rows remain required;
original physical ordinals and native GET404 controls are preserved. Cardinality,
headers, presentation, unsupported ownership and internal compression-stage gaps
are not normalized away or repaired by fake additional production sends.

New regression sources exercise complete nine-profile sequencing through real
local subprocess pipes, controller/cleanup overflow, timeout and partial-storage
loss, exact retained prefixes/counts, cleanup success/known absence/failure and
no progression after loss (including a truncated absent-container marker).
They also induce primary capture storage loss followed by either cleanup-sink
open failure, observing one real synthetic removal launch even when its null-sink
exit is0,1 or timed out. Preparation-name/created-container callers and exact
cleanup authorization negatives are covered; ordinary commands remain unlaunched
when capture sinks cannot open.
They retain copy-budget rejection, exact prior-row history, unknown-syscall versus
missing-terminal negatives, and rejected-flight drain with reset failure. No
Docker/target/provider is used by those synthetic subprocess controls, and no
regression was executed during this source repair.

### Accepted2eb8 capture investigation: unresolved prerequisites

The original complete nine-profile evidence is retained under
`/tmp/noli-campaigns-2eb8-1mk1c4lo/production-and-boundaries`. This disposition
comes from static reads of its actual `private` gzip traces, stdout, transport
matrices and unconfirmed-tail files, not a new execution or a rerun of its audit.
It does not supersede the earlier098/c142 failures above. Source review found no
demonstrated equivalent local instrumentation/profile correction for the failures
below while keeping the pinned software, original workloads and capture contract.
The executable harness, predicates, resources and fixtures are intentionally
unchanged; this is an evidence-backed blocked disposition, not a repair success.

**Pass1: current raw evidence, not historical PID summaries.** Trace line numbers
in this table are one-based; the audit's `line_index` is zero-based.

| Private trace | Unknown operation PID / raw line | Raw bytes / lines |
| --- | --- | --- |
| `selected-auto--baseline/0/network.trace.gz` |216/185679,214/185680,319/206886,573/249204,711/270468|68115754 /291618|
| `selected-direct-sdk--baseline/0/network.trace.gz` |54/7628|791715 /7887|
| `selected-direct-sdk--baseline/1/network.trace.gz` |none|950819 /8808|

All six unknown starts literally contain `???( <unfinished ...>` and have
terminal exit0 records, but no operation/arguments or resumed record. Auto also
has PID217 `close(8<anon_inode:[eventpoll]> <unfinished ...>` at185676, resumed
with `= ?` at185682. This is not an absolute local-file close covered by the
existing narrow shutdown classification. Missing-terminal sets are empty in
these three traces; missing selected-operation/outcome evidence remains real.
The retained identity/Auto consumer successes and separate complete cache audit
cannot reconstruct it. No futex identity or clean-exit exception is inferred.

The compressed trace SHA256 identities in table order are
`df5858ea603c38f66b9dd9f38ac0f4c5b1a464541cfd64ca58aefad21332d5ee`,
`c856ed4176698d0698cdfd2498fb06fb7fa08f4ee05af1ac4bfba2a1d298c08e`, and
`15707f6de180b9cc618cbb1d5c2423e9750af3fc31ddd8aad6cc6b13e6c34c08`.

**Pass2: causal source boundary.** Actual Auto denied connects are PID461 at
221051 and PID839 at283740, both fd37 AF_UNIX stream connects to
`/var/run/dbus/system_bus_socket`, each ENOENT immediately after socket creation.
They are not the historical NOEX socketpair writes. Selected18.12.6 SDK
`src/session/settings.ts:35–39` defaults `power.sleepPrevention` to `idle`;
`agent-session.ts:1251–1256,1271–1274` acquires the assertion at the first prompt;
`power-assertion-backend.ts:4–35` explicitly describes the absent Linux system-bus
backend. This supports the cause, not permission to drop the attempts. Turning
sleep prevention off changes the workload's resource behavior; supplying a bus
or exempting its path changes the declared destination/platform contract. Neither
is an equivalent capture repair. The missing prerequisite is an explicitly
authorized, independently reviewed platform/profile decision that still records
every attempt, not an unscripted-path allowance hidden in the auditor.

The unknown-call prerequisite is observation tooling/platform evidence that
actually retains every selected operation and arguments, FD/process lineage and
terminal records during group exit. The pinned strace6.1 capture does not provide
that information here. Changing filters or assuming seccomp-BPF equivalence is
not a source-proven remedy. No tooling acquisition or native modification was
performed, and the missing identities cannot be recovered from these artifacts.

**Pass3: preservation counterexamples.** The existing rejected-handshake carrier
drain is already active: `mtls-missing` records native29696 rejected-tail bytes
and production0, both drained to EOF, yet the native recorder input still resets.
`custom-ca-untrusted` retains native output1374 versus confirmed-forwarded1350
bytes and a BrokenPipeError, as well as input resets. Recognizing the actual
certificate cause does not prove lossless forwarding. All five mTLS and17
transport rows were read; wrong-key native stderr is empty and stdout reports
generic `FailedToOpenSocket`, not an observed local key/certificate cause.

HTTPS CONNECT and direct Unix each retain **both lanes'**24-byte unconfirmed
origin tails: received2829, confirmed-forwarded2805 bytes. HTTPS sends failed
with SSLEOFError; Unix sends failed with BrokenPipeError. Both directional EOFs
are recorded, with no ingress drain-deadline error. `_Ingress._relay` preserves
failed-send chunks; `transport_campaign.run` reaps clients before route, recorder
and peer cleanup. Reordering that cleanup is not demonstrated to make these
already-failed sends deliverable. Their TLS record headers are encrypted
application-data records; the plaintext meaning is unproven. Removing them,
calling EOF alone success or inventing a close-notify interpretation is invalid.
A remedy needs evidence of equivalent delivery with unchanged client lifetime
and TLS verification, or an explicit platform prerequisite, not a tail waiver.

The `tls13` request entities agree exactly, while actual User-Agent, session and
Stainless headers and beta offers differ. Both truncated cases retain native2
versus production1 physical requests and origin handshakes. All26 gzip rows
retain different physical sends, including native essential controls; both
`level-1-cold-warm-dictionary` and `level-9-cold-warm-dictionary` additionally fail
the first exact gzip-header comparison. These are not recorder normalization
opportunities. Native numeric gzip level/internal-stage ownership remains
unavailable; corresponding runtime/transport owner evidence is required.

**Pass4: handoff and unchanged safety contract.** No new regression was added:
there is no supported behavioral repair to exercise, and existing unknown-call,
missing-terminal, denied-DBus/failed-exec lineage, rejected-flight drain and
failed-ingress-forwarding controls already cover the relevant consumer failures.
No test/build/lint/formatter, helper import or target/container/native execution
was performed for this investigation. Source review and later integrated full
original campaigns remain distinct obligations. Selected syscall coverage,
per-process descriptors, all denied attempts, bounds, checked-write and cleanup
paths, TLS verification and exact HTTP/gzip/physical comparisons remain unchanged.
Producer early-assertion/final-record repair is separate; no endpoint contract is
invented in its absence. G9 remains unmet and **Anthropic-parity=false**.

### Bounded native-history failure artifacts (source-only wave102)

The existing `selected-native-branches` command alone receives
`NOLI_PARITY_HISTORY_CAPTURE_DIR`, pointing to a newly created, owned mode0700
`native-history/` directory under its private case directory. An existing sink
is an error, never a resume/reuse input. The producer records each reached
`ToolMutation` and `ToolMutationSupported` case before raw-history assertions:
five unchanged decompressed upstream bodies, `request-0.json` through
`request-4.json`, plus `manifest.json`. The manifest's exact schema is
`{"schema":1,"scenario":"ToolMutation","requests":[{"index":0,"path":"request-0.json","bytes":123,"sha256":"64lowerhex"},...],"total_bytes":1234}`;
the five entries must be ordered, have exact relative names and sum to the total.
The body budget is8MiB **across both cases**, with each manifest at most16KiB.

`managed.py` collects the sink immediately after the original traced command,
including exit101. It validates the fresh root identity, private owned regular
files, exact bounded inventories, schema/scenario/order, lengths and SHA256s.
No-follow directory-relative opens reject symlinks and traversal; hard links,
extra/stale entries, missing files, oversized bodies/manifests, invalid JSON or
hash disagreement fail closed. Bodies are hashed in64KiB chunks, never parsed,
normalized, copied into metadata or dumped to stdout. No recursive capture walk
or new request is introduced. Files stay in place on both success and failure.

The private `managed.json` field `native_history_capture` is diagnostic only:
`complete`, `partial`, `empty` or `invalid`, with reached-case status, actual raw
relative paths/lengths/hashes, manifest fingerprints and findings. Its top-level
`total_bytes` counts completely validated cases, not missing or invalid bytes;
the actual raw files remain available for diagnosis. Existing private campaign
and diff records retain this metadata, and the existing `provenance.json` hash
index retains `managed.json`, manifests and raw files. A completed single tool
case before a panic is a partial diagnostic, never nine-workload success. Even
otherwise successful native branches now require both complete valid captures.
The original success token, all nine runtime/usage/model/capability/session
records, selected execution and independent destination/terminal audits remain
required. Malformed producer record JSON is a failed finding, not a reason to
discard already collected diagnostic metadata. No endpoint is inferred after a
panic; missing independently scripted endpoint records still fail.

Raised bounded-capture errors also collect the available history and attempt a
failed, `diagnostic_only` `managed.json` receipt before re-raising the **original**
exception. Root-identity snapshot errors and later stdout, invocation/audit or
record-interpretation errors use that same failure boundary. The receipt records
the actual failure phase/class/cause (at most2048characters, with an explicit
truncation flag) and available collector status/findings. An `observation` member
exists only when the traced command actually returned; it retains only the
evidence already observed and is marked failed. No command result, exit code,
endpoint, usage, runtime record or trace completion is invented after a raised
capture error; malformed record fields are not repaired into valid evidence.
The error receipt uses a fresh no-follow mode0600 file in the owned private case
directory, with a64KiB serialization/storage bound and no overwrite or retry.
If collection unexpectedly raises or receipt serialization/storage fails, bounded
exception notes expose the diagnostic loss without replacing the primary error.
Raw files remain untouched, and the exception still aborts the controller and
reaches its original cleanup/no-subsequent-profile boundary. These raised-error
controls are source-authored only; no actual capture or native success is claimed.

Downstream preservation has the same no-traversal boundary: `run.py` indexes
private artifacts through no-follow directory-relative descriptors, retaining
the existing relative names and SHA256s for ordinary files. This is necessary
because rejecting a capture symlink in `managed.py` must not cause the later
failure-provenance path to follow that rejected link. Symlinks (including
directory cycles and a replaced root), hard links, special files, read errors
and replaced/changed entries are retained as explicit `artifact_index.findings`;
`artifact_index.status=failed` fails the campaign rather than silently omitting
unsafe entries and claiming a complete index. Safe hashes and the actual
failure files stay available. `artifact_index.status=complete` means only that
the present files were indexed, never that missing captures or workloads passed.
No profile selection, original hash value, destination allowance or success
predicate is relaxed by this downstream safety correction.

The new capture/parser error-boundary regressions are authored for the existing
`test_oracle.py` suite but **not executed** in this source-only change. The
actual3eb2 native exit101/rolling-tail assertion and managed denied default DBus
attempts remain immutable failures. Full original integrated campaigns and
independent exact-source review are still required. G10 has source work only;
original G9, native-match, TLS/physical/header/gzip/platform/software/package
qualification and **Anthropic-parity=false** are unchanged. No marker-policy
waiver, new endpoint permission, fallback, package invocation or publication is
authorized by these diagnostic artifacts.

### Explicit UDP source-address-selection repair

The retained failed `selected-bun--bun-default--api.anthropic.com/network.trace.gz`
from `/tmp/noli-resolver-8faf-4tj1f17h/observations` records two socket lifecycles:
AF_INET/SOCK_DGRAM/IPPROTO_UDP connects to127.0.0.1:0, reads the selected local
address with getsockname and closes; AF_INET6 repeats this for[::1]:0 using the
same descriptor number after close. Both connects return0; no network payload is
sent. The prior classifier accepted only IPPROTO_IP, so these operations fell
through to unscripted-destination rejection. Explicit IPPROTO_UDP selects the same
UDP datagram transport as the existing default-protocol case; adding that exact
protocol spelling changes neither the destination nor descriptor-identity predicate.
The classifier still only labels the connect and installs no payload destination.

`test_udp_address_selection_lifecycle_is_connect_only_for_both_protocol_spellings`
consumes complete gzip traces through the public audit consumer, for both protocols
and address families, with descriptor setup, getsockname, close and fd reuse.
Negative controls retain service443, DNS53, arbitrary ports, external addresses,
wrong socket types/protocols/families, missing/reused/closed/exec-invalidated or
unrelated-process identities, failed/unresolved connects, incomplete/inconsistent
exit evidence, every audited write/send/zero-copy output family and later dup/reuse.
Successful or failed payload attempts remain failures; the old negative controls
are unchanged. These are regression source contracts, not executed qualification.

This source repair does not repair or relabel the original15 observations: libc's
controller-supplied service443 remains disallowed; selected Bun returned both::1
and127.0.0.1 rather than the controller's exact127.0.0.1 expectation; its unlisted
name raised DNS_ECONNREFUSED without RESOLVER_RESULT. The six native-Bun rows ran
the Claude CLI, not the requested arbitrary-JavaScript APIs, so native resolver
API coverage remains unavailable. No backend, DNS authority, campaign selection
or failed artifact is changed. Independent exact-source review must precede any
new qualification; the original full campaign requirements remain open.

### Private IPv4-localhost hosts profile

`run.py` creates a new private `config/hosts` for every campaign, containing exactly
these69 ASCII bytes (LF after each line):

```text
127.0.0.1 localhost api.anthropic.com
::1 ip6-localhost ip6-loopback
```

SHA-256: `60c535405f54b1b263d44c0a2614544dac4b28b1730f40cc5e5fa7acabdbea86`.
Selection and campaign provenance bind `hosts_sha256`; provenance also records the
declared hosts content. Both private files mount read-only in every campaign,
including signer/gzip, whose independent port443 sysctl remains required.
`peer.py` retains the actual configuration and rejects either changed hosts bytes
or a mismatched/missing declared hash before native or producer execution. Its
existing inventory-bound files-only NSS and private resolver hash checks remain.
The consumer regression exercises accepted exact bytes and rejection of restored
IPv6 localhost sharing, external/extra/missing aliases, byte changes even with a
matching new hash, incorrect/missing hashes and altered NSS/resolver policy.

Independent causal source review of the pinned c-ares
`c7a3138dcfe3bb0eaaf10c0c24c36dc66dc790ab` established that its hosts parsing merges
entries by shared address/hostname. The old Docker127localhost/::1localhost plus
127firstparty mapping could therefore return both families for the first-party
name. This new profile removes the shared IPv6 localhost alias, not the IPv6
loopback address. It is an explicitly **IPv4-localhost fixture**, not evidence of
IPv6-hostname resolver equivalence. Numeric::1 audit controls remain unchanged.

All original15 resolver observations and their failed inputs remain immutable.
New controls must pin the actual private hosts bytes/hash and the same original
backend; they must not waive service443 probes, DNS attempts, transient errors or
address mismatches. The reviewed c-ares file-only absence path can retain initial
ARES_ECONNREFUSED without a DNS socket; the original DNS_ECONNREFUSED observation is
not converted to pass. A new independently reviewed controller must distinguish
such API-specific absence from transport failure using real result and complete
syscall evidence. Native CLI invocation still does not establish arbitrary-JS
resolver API execution. Final child/root source approval, real resolver controls
and both original full campaigns remain required before any parity claim.



## Prepare tools after review

Public dependency acquisition is permitted preparation, not target/provider traffic.
`prepare_image.py` uses an empty Docker HOME/config, no inherited HTTP proxies or
credentials, exact public Debian sizes/SHA256, no redirect fallback, and the explicitly
supplied immutable cached fixture dependency
`sha256:b05dbae9c1ca3b462bc6409eaaaf6f3adbc276ee6b59b4689d31d3e546091b87`.
It automatically collects that object's ID, rootfs layer identities and repo digests,
complete actual Python/Debian package and file inventories, unowned CPython/stdlib/
shared-library hashes, actual license notices/metadata, and the explicitly supplied
retained recipe/requirements/four source files with hashes. Kernel/runtime mounts
and mounted preparation/output paths are explicitly excluded from rootfs inventory.
Python distribution names must be unique after case and `-`/`_`/`.` normalization;
duplicates fail instead of overwriting metadata. Pinned package versions are checked
against the same enumerated records retained in the inventory. Missing manifests
and null license metadata remain explicitly classified, not silently repaired.
Base inventory runs as container UID/GID `0:0` with `--cap-drop ALL` and only
`--cap-add DAC_OVERRIDE`. Root without this capability cannot traverse differently
owned private image directories: the actual inventory failed on the `_apt`-owned
`0700` `/var/cache/apt/archives/partial`. The capability permits complete read
inventory without changing image permissions or skipping files. It also bypasses
ordinary write permission checks, but cannot bypass the read-only rootfs and input
mounts; the exclusive output volume remains writable. `DAC_READ_SEARCH` is not
granted (it can enable `open_by_handle_at`). No-new-privileges, Docker's default
seccomp and namespace boundaries, no-network and no-pull remain unchanged; no
privileged mode, host namespaces or unconfined seccomp are requested. The container
receives no credentials or private host-state mounts, and this capability does not
grant access to unmounted host paths. This is a narrowly scoped public-image
inventory actor, not permission to execute CC/Noli or a general sandbox guarantee.
Only the public inventory script and input manifest are staged as
`0644` in a `0755` read-only bind directory under the unchanged private evidence
ancestor. The build context, retained source and host output are not exposed as
writable binds. Inventory output goes to an exclusive Docker volume, then is copied
from the stopped container without archive ownership preservation; every copied
path must belong to the host UID/GID. Nested cleanup removes the owned container
and volume even when inventory, copy or ownership verification fails. No private
tree is recursively chmodded and no inaccessible image subtree is skipped.
The image's `/tmp` stays visible and read-only: no scratch tmpfs hides its files.
The inventory HOME points into the output volume. Docker daemon logging is disabled
for this inventory container. Each preparation command (including build and cleanup)
streams stdout/stderr into private files capped at 4 MiB each (8 MiB total per
command). Overflow fails preparation and records the affected stream and retained
byte counts; timeouts and exit status are recorded separately. Timeout/overflow
kills the owned CLI process group before the existing daemon-resource cleanup is
attempted. Cleanup diagnostics use the same byte and time bounds.
This is an **explicit retained-image dependency handoff**, not a claim of historical
reproduction: the retained recipe's mutable base tag and historical pip resolution
do not establish original archive/wheel acquisition checksums. Missing license
metadata stays null; actual notices are retained, not invented compliance clearance.
No unspecified manual handoff file is required. If the exact cached dependency is
absent, this profile cannot run; a different public image requires a newly reviewed
profile and fresh qualification of both lanes, not silent substitution.
The child adds strace6.1-0.1/libunwind8 1.6.2-3/libxxhash0 0.8.1-1 and
libdbus-1-3 1.14.10-1~deb12u1, verifies installed versions, inventories actual
files/notices, and records the actual child ID and base-layer ancestry. The D-Bus
library is required by the Auto/helper test executable before Rust starts; no
session/system bus or daemon is started. Its201240-byte package and SHA256 are
pinned from [Debian's package record](https://packages.debian.org/bookworm/amd64/libdbus-1-3/download);
libc6/libsystemd0 dependencies remain in the inventoried immutable base, with no
dependency-download fallback. Both lanes use the same child and verify the tooling
inventory digest. No image/tool/official CLI bytes are redistributed. Redistribution
clearance and deterministic historical reconstruction remain unestablished. There
is no TLS validation bypass; image preparation runs no CC/Noli code.
The native lane receives the generated PEM via `NODE_EXTRA_CA_CERTS`; production
receives that same CA as explicit DER `CertStore` through `with_transport_options`,
constructed on a blocking worker. Production does not depend on ambient
`SSL_CERT_FILE`, which the pinned-root transport intentionally ignores.

From the integrated repository root, with `EVIDENCE` a fresh private directory:

```sh
ORACLE=crates/noli-gateway/tests/support/anthropic_parity
REFERENCE_CAPTURE=/path/to/reference-capture
python3 "$ORACLE/prepare_image.py" --after-integrated-review --evidence-root "$REFERENCE_CAPTURE" --output "$EVIDENCE/tooling"
```

The command prints the actual immutable child image ID. It never executes CC/Noli.
It must not run mid-flight. Its dependency logs and acquired packages remain private
preparation artifacts, not claimed qualification evidence. The campaign requires
both that image ID and its `provenance.json`; it checks the image inventory digest.

## Reviewed integrated build and provenance

Use the coordinator's normal locked/offline integrated toolchain and capture actual
Cargo JSON output for these build commands, plus actual `rustc -Vv` output:

```sh
cargo test --offline --locked -p noli-gateway --test anthropic_parity_oracle --no-run --message-format=json
cargo test --offline --locked -p noli-server --test anthropic_managed_parity --no-run --message-format=json
cargo test --offline --locked -p noli-server --lib --no-run --message-format=json
cargo test --offline --locked -p noli-gateway --test anthropic --no-run --message-format=json
cargo test --offline --locked -p noli-gateway --lib --no-run --message-format=json
rustc -Vv
```

Retain those actual stdout records as `$EVIDENCE/gateway-build.jsonl`,
`$EVIDENCE/managed-build.jsonl`, `$EVIDENCE/auto-build.jsonl`,
`$EVIDENCE/sdk-build.jsonl`, `$EVIDENCE/signer-build.jsonl`, `$EVIDENCE/rustc.txt`. These commands build; they are
not mid-flight authoring checks. `REVISION` must be the exact independently reviewed
integrated commit, not the oracle leaf commit or historical base. Immediately record
provenance from those actual build records (the recorder never builds or runs targets):

```sh
python3 "$ORACLE/pin_build.py" --cargo-log "$EVIDENCE/gateway-build.jsonl" --rustc-version "$EVIDENCE/rustc.txt" --target anthropic_parity_oracle --revision "$REVISION" --output "$EVIDENCE/gateway-build.json"
python3 "$ORACLE/pin_build.py" --cargo-log "$EVIDENCE/managed-build.jsonl" --rustc-version "$EVIDENCE/rustc.txt" --target anthropic_managed_parity --revision "$REVISION" --output "$EVIDENCE/managed-build.json"
python3 "$ORACLE/pin_build.py" --cargo-log "$EVIDENCE/auto-build.jsonl" --rustc-version "$EVIDENCE/rustc.txt" --target noli_server --revision "$REVISION" --output "$EVIDENCE/auto-build.json"
python3 "$ORACLE/pin_build.py" --cargo-log "$EVIDENCE/sdk-build.jsonl" --rustc-version "$EVIDENCE/rustc.txt" --target anthropic --revision "$REVISION" --output "$EVIDENCE/sdk-build.json"
python3 "$ORACLE/pin_build.py" --cargo-log "$EVIDENCE/signer-build.jsonl" --rustc-version "$EVIDENCE/rustc.txt" --target noli_gateway --revision "$REVISION" --output "$EVIDENCE/signer-build.json"
```

Each prints its exact test executable path. Set `PARITY_DRIVER`, `MANAGED_DRIVER`,
`AUTO_DRIVER`, `SDK_DRIVER` and `SIGNER_DRIVER` to those printed paths, and `IMAGE` to preparation's ID.
The recorder binds actual Cargo artifact/features, binary digest, toolchain record,
lock digest and all tracked crate source bytes. The coordinator attests the build
log was produced immediately from this source; this is not deployed-binary identity.

## One campaign invocation

```sh
python3 "$ORACLE/run.py" \
  --evidence-root /path/to/reference-capture \
  --artifact /path/to/reference-capture/.omp/research/cc-2.1.309/artifact/claude-2.1.309-linux-x64 \
  --production-driver "$PARITY_DRIVER" --build-provenance "$EVIDENCE/gateway-build.json" \
  --managed-driver "$MANAGED_DRIVER" --managed-build-provenance "$EVIDENCE/managed-build.json" \
  --auto-driver "$AUTO_DRIVER" --auto-build-provenance "$EVIDENCE/auto-build.json" \
  --sdk-driver "$SDK_DRIVER" --sdk-build-provenance "$EVIDENCE/sdk-build.json" \
  --omp-release /path/to/omp-release \
  --bridge-release /path/to/bridge-release \
  --revision "$REVISION" --image "$IMAGE" --image-provenance "$EVIDENCE/tooling/provenance.json" \
  --profile api-key-native --profile oauth-native --profile api-key-canonical --profile oauth-canonical \
  --profile selected-managed --profile selected-native-branches --profile selected-auto \
  --profile selected-direct-sdk --profile selected-helpers \
  --output "$EVIDENCE/campaign-baseline" --scenario baseline
```

Without explicit profiles, defaults are API-key/OAuth × native/canonical plus real
selected-managed. The example explicitly also selects the complementary producer
lanes. Missing selected drivers/pins block those rows, never substitute adapter replay.
Producer lanes own their scenario sequences and run only against the first selected
scenario; use a separate invocation for response `--scenario all`, selecting only
the four adapter profiles, so repeated producer rows are not mistaken for response
fixture executions. That response selection includes required unavailable triggers
and therefore does not promise a successful exit. Repeated `--scenario` narrows
intentionally, e.g. `--scenario sse-event-payload-disagreement --scenario usage-zero-null-omitted`.
Always use a fresh output directory: accidental repeat/overwrite is rejected.

Safety: `--network none`, only `lo` asserted, read-only image, dropped capabilities,
no-new-privileges, resource bounds, synthetic per-lane HOME, no user profile/vault,
SSH agent, Docker socket or provider credentials mounted. The HTTP peer only serves
scripted requests. Destination-bearing connect/sendto/sendmsg/sendmmsg calls require
complete root-exec/terminal trace evidence; refused/unreachable, wrong TCP origin,
unscripted Unix and unresolved destinations fail. Opaque io_uring fails closed.
Managed/Auto/direct-SDK/helper allowlists come from their independently scripted
production-owner endpoint records, never from observed attempted destinations.
Network-none remains the OS containment boundary, not a JavaScript fetch guard.
No provider login, billing mutation, CI or publication is implemented. Timeout output
and fingerprints are retained; removal or exact named-container absence must be
confirmed and recorded. A failed cleanup is a campaign failure, not a success claim.

## Artifacts and decision rules

`provenance.json` is the sanitized status/hash index: exact invocation, revision,
source/binary/artifact/image/tooling/fixture pins, selected profiles, row states.
`private/` (mode 0700) holds synthetic raw request bytes, entity bodies, exact ordered
repeated headers, full bidirectional TLS wire, ClientHello structures, stdout/state,
canonical events/Count usage, syscall attempt evidence, actual versus logical sends,
composed-runtime records and `diff.json`. Nothing from private output is committed.
There is no live capture import and no official-binary redistribution.

`diff.json` retains aligned byte/range differences, original byte lengths/SHA256,
ordered headers, exact targets, field-level JSON differences including absent/null/
zero/errors, ClientHello field differences, TLS ciphertext ranges and consumer
text/usage evidence. Byte comparison is linear; ranges are aligned offsets, not a
claimed minimum edit script.

Physical request starts, completed requests and partial/aborted writes are distinct
from native prompts, actual adapter calls and billing/ledger semantics. Missing native
requests remain absent; declared production-only input is never put in native capture.
Per-scenario predicates decide canonical terminal/error status, completion, raw
forwarding, signed/tool/citation content and Count/TTL states at the exposed layers.
Native SDK admission, CLI accumulation and canonical accounting are not forcibly
equated. Scripted raw upstream response headers retain global order/repeats/bytes;
the actual HeaderMap record preserves repeated/opaque bytes but is explicitly
unordered globally. No downstream response-header global-order agreement is claimed.
The production driver's `assembled` report explicitly projects all canonical response
fields (`response_id`, `model`, `content`, `usage`, `stop`, `native_metadata`) using
their existing field serializers; the aggregate itself is not a serialization API.
Canonical `usage` retains every Count's reported/estimated/unknown quality and value,
including reported zero and the separate cache-write total/TTL buckets. It is not
replaced with Anthropic wire usage. `native_response` remains a separate result of
the real `emit_response(AnthropicMessages, ...)` codec, so emitted content/stop checks
and canonical accounting observations retain their distinct consumer contracts.

`production/response.raw` is **adapter egress** (`UpstreamChunk.raw`), not socket
receive bytes. Successful streams require exact equality with the full scripted
upstream body. Error streams require the exact accepted complete-frame prefix,
then exactly one structurally typed sanitized error, with no trailing frame or
success terminal. Public error wording is not pinned; upstream message reflection,
wrong error types, altered accepted bytes, duplicate JSON keys and extra terminals
are rejected. Scripted upstream bytes remain separately retained.

Server-tool and opaque-block preservation are decided separately from unchanged
native CLI presentation validation. Observed native rejection of a preserved
non-visible final block is retained, not mislabeled SDK loss. Server-tool capture
retains both physical messages, their explicit visible-output continuation, and
aggregate14/2 usage versus the single adapter's7/1; repeated synthetic message IDs
are not deduplicated. Physical-send differences still fail exact whole-row
comparison. Client-side `tls_untrusted_ca` can establish native certificate
rejection independently of a peer alert; EOF/reset alone cannot, and incomplete
TLS capture remains independently unqualified.

**Normalization is empty.** Generated native identifiers,
CCH, whitespace, header order and body order are not globally erased. Random TLS
key material remains different in exact wire; the retained structural parser omits
only explicitly identified random/session/key-share bytes and never establishes
exact encrypted-wire equality.

The CCH negative control executes the retained independent recovered span selector
and system XXH64 library **inside the isolated fixture**, comparing it to observed
unchanged-native bytes. It requires filtered low20 = observed and whole-body low20 ≠
observed on the retained actual native identity body, plus the fresh identity body
where available. Gzip/nonidentity bodies cannot be relabeled as identity proof.
Synthetic mutations of an independent port alone would not qualify this control.
Localhost response rows may emit billing attribution with no CCH marker. That is
an explicitly unavailable/open checksum dimension, not a fabricated hash failure
or a CCH pass. Original request/header/body differences remain retained. Fresh
marker-bearing filtered-versus-whole-body controls remain required below.

Exit1 means mismatch, blocked selection or failure, with artifacts retained. Exit2
means observed selected predicates or production smokes with qualification still
open, not whole-profile success. Tokens derive from observed dimensions: a managed/
helper-only selection cannot announce an unobserved native HTTP match. No exit0/full
parity is manufactured, and unavailable consumer/transport/state/usage dimensions
stay explicit. Source catalog rows are never auto-promoted.
`coverage.json` classifies WP0–WP8 and all retained communication families/routes;
`response-scenarios.json` preserves the proposed 21 rows with source digest and layer
ownership. `qualification.json` maps response-owner regressions and explicitly open
retry/auth/optional communications predicates.
`producer-coverage.json` separately classifies titles/Auto/commit helpers, native
compaction/tool search/count/cache-warming and gzip-level/stage predicates; its
scripted-executor Auto workload is explicitly not the real-adapter smoke.
Baseline is H1/TLS1.3/custom-CA/no-proxy/no-socket, one turn: it cannot certify H2, TLS1.2, Unix sockets, proxies,
resumption, disabled-feature absence, OAuth refresh or backend acceptance. Exact
legacy TLS offers are required by user revision2, not waived by this oracle.
`mtls-native` expands five fresh valid/missing/wrong-key/untrusted/incomplete-chain
client-identity controls. `transport-native` expands 17 TLS1.2/TLS1.3, H2-only-offer
fallback, custom-CA, HTTP/HTTPS CONNECT, direct Unix TLS, reuse/close and framed-stream
controls. The route helper is `tests/support/anthropic_transport_cases.py`:
it must be integrated and included in the same source/build fingerprint before use.
Its descriptors are plans, never results. Both clients finish before route closure
and endpoint-worker join. Actual leaf hashes, TLS version/ALPN, exact client-only syscall allowlists,
complete/partial physical starts, raw forwarding and per-turn terminal state are
decided from observations. Truncation occurs after a completed text block but before
the terminal message_delta/stop_reason, not merely before optional message_stop.
Transport and gzip share the strict endpoint-observation predicate documented
above: real read/send terminals, all observed/retained/produced/unsent accounting,
no unknown send, no forced shutdown and actual worker quiescence are required.
This is not all-produced-byte forwarding or peer receipt. Intentional pre-origin
certificate/local-key negatives need no TCP capture; absence is not a byte pass,
and every existing endpoint connection must still be completely observed.
The expected mTLS leaf digest comes from the generated route material, separately
from actual peer handshake hashes; immutable case predicates must remain unchanged.
Missing/malformed generated identity is a failure, never an expectation of null.
Each rejected HTTPS-proxy case requires the expected certificate cause for
**both** client lanes before CONNECT or origin traffic. Native EOF/reset may be
corroborated by a failed CLI result plus its explicit `tls_untrusted_ca` error or
the recovered exact hostname-mismatch diagnostic; EOF/reset alone never qualifies.
The production lane still requires the configured certificate alert, not a local
construction failure. Missing lanes, unrelated failures and merely absent origin
HTTP cannot establish rejection. Origin negatives use the same distinction;
missing-client and client-chain cases still require their actual server-side
certificate causes. This is certificate evidence, not complete TLS capture.

Ingress retains forwarding/read failures while continuing bounded source drain.
Complete source EOF after a failed send does not make forwarding successful.
Each direction's unconfirmed source bytes (including unknown partial `sendall`
delivery and coalesced CONNECT payload) are retained separately, capped at8MiB;
received and confirmed-forwarded counts stay distinct. Storage failure and forced
drain cannot pass. TCP `shutdown` is not applied to a live outer SSLSocket while
its other direction is still being read, because it discards TLS state.
Truncated committed streams require typed failure and failed assembly with no Stop,
successful assembly or buffered native response, even if another stream error was
also recorded. Observed text before failure and no extra HTTP send remain required.
Native partial text must be an actual structured `stream_event`/text delta;
system/UI records such as `event:"ui.render"` are not SSE and cannot establish it.
Reuse/close uses two result-sequenced turns in one unchanged CLI process and one
actual adapter instance. It is not TLS resumption or executor session qualification.
Backpressure retains a real 2MiB text response, actual peer write timings and an
actual production pause before response.body.next; native stdout-reader pause is
explicitly NOT native SDK/network-pull equivalence. H2-only ALPN with native H1 is
fallback evidence, not a successful H2/framing/HPACK campaign. SOCKS, legacy-offer
equality, resumption/0RTT/multiplexing and unexposed native pull controls stay open.

## Unchanged native gzip and actual compression-owner controls

`native-gzip` is an explicit, nondefault offline profile. After independent integrated
source review, reuse the pinned adapter and **independently built actual library-test
signer** artifacts and provenance from the native-signer invocation below, changing
the profile/output arguments to:

```sh
python3 "$ORACLE/run.py" \
  --evidence-root "$REFERENCE_CAPTURE" \
  --artifact "$REFERENCE_CAPTURE/.omp/research/cc-2.1.309/artifact/claude-2.1.309-linux-x64" \
  --production-driver "$PARITY_DRIVER" --build-provenance "$EVIDENCE/gateway-build.json" \
  --signer-driver "$SIGNER_DRIVER" --signer-build-provenance "$EVIDENCE/signer-build.json" \
  --revision "$REVISION" --image "$IMAGE" --image-provenance "$EVIDENCE/image/provenance.json" \
  --profile native-gzip --scenario baseline --output "$EVIDENCE/native-gzip"
```

The logical origin remains **https://api.anthropic.com, default443**, necessary for
the real production first-party compression predicate. It is not provider traffic:
Docker `--network none`, the exact private hosts mapping declared above, and the
existing production `ClientOptions.resolve` map **only127.0.0.1:443**. A fresh API-name
SAN certificate and generated CA preserve normal hostname/trust verification.
The fixture explicitly configures namespace-local unprivileged-port start0; a
controller unable to provide that namespace fails rather than changing the logical
origin or bypassing TLS. Actual client syscall audits permit only that TCP endpoint;
the scripted inference route is POST `/v1/messages`. Only these first-party signer
and gzip controls explicitly opt into GET `/api/claude_code/settings` and GET
`/api/claude_code/policy_limits`, each with an empty body and exactly one Host
`api.anthropic.com` (optional default `:443`). Both receive a retained scripted404
not-found response, not fabricated policy/capability data. Methods, query/path
mutations, other hosts, duplicate Host fields and unknown endpoints fail closed.
The retained CC2.1.309 egress report classifies these as essential non-inference
families; its original offline capture observed both GETs and the POST despite
nonessential traffic being disabled, using scripted404s for the GETs.
All physical attempts and original request/response files retain their original
ordinals and counters. Calibration selects the declared number of complete
inference requests through those recorded ordinals, checking contiguous physical
attempt accounting, method/path/host, classification, and complete404 control
responses. Gzip comparisons bind both physical ordinals explicitly; late-drain
cardinality is checked again. Native/production total-send differences, including
essential controls, remain mismatch findings rather than being normalized away.
No ambient profile/proxy/credentials, DNS wildcard, Unix exception, new transport
builder, instrumented native artifact or extracted proprietary implementation is used.

The unchanged ELF requests levels1/9 and block modes0/1/2 through the recovered
environment readers. The real adapter receives explicit compression options and
one isolated compression state per case, reused across two-turn cold/warm controls.
The runner first measures the actual small native JSON envelope and prompt offset.
Its26 cases cover exact raw JSON UTF16 sizes4095/4096/4097 and524287/524288/524289,
raw JSON **byte** sizes32767/32768/32769 and131071/131072/131073, and530000-unit
same-process result-sequenced turns with observed2s warm-up pauses. Multibyte glyphs
straddle measured32768/131072/262144/393216/524288-byte windows where reachable;
actual request sizes, glyph offsets, raw windows and padded UTF16 counts are checked.
Size/offset calibration drift fails; it cannot silently become a near-threshold case.

Each original request/TLS stream, ordered header list, exact aligned range diff,
gzip header/XFL/OS/mtime, DEFLATE range/hash, CRC32/ISIZE, full bounded inflation and
original decoded entity remains retained. Only a **separate** padding-aware predicate
removes the observed JSON-end suffix: exactly one LF and0..256 spaces/tabs, justified
by recovered Izt. It never erases internal JSON whitespace or exact wire differences,
and it cannot produce a whole-row pass. Truncated, trailing/multimember, CRC-invalid
or unexpectedly encoded entities fail. Native/provider terminal outputs and usage
remain separately typed rather than coerced into one consumer/state claim.
Actual native/production fixed10-byte gzip member headers are compared decisively:
an encoding/header/XFL mismatch becomes a finding, not merely a retained difference.
For **blocks0** compressed cases, the actual production XFL must be4 for requested
level1 and2 for9. This expectation comes from the actual pinned production path:
body::gzip uses `GzEncoder(Compression::new(level))`, and flate2=1.1.10
`src/gz/mod.rs::GzBuilder::into_header` maps fast1 to4 and best9 to2. Coupled with
the decisive actual native/production fixed-header comparison, this rejects both
lanes ignoring the requested extreme; it is not a native internal-stage inference.
The separate real-owner probe applies the same format guard only when its **actual
returned** stage is BufferedGzip. No guard is inferred from XFL for prepared/native
internal stages. [RFC1952 §2.3.1.2](https://www.rfc-editor.org/rfc/rfc1952#section-2.3.1.2)
permits default XFL0, so the RFC alone is not a claim about Bun's writer.
Both lanes retain `.decoded` actual complete inflated entities and `.deflate` raw
bitstreams. If those exact inflated entities **including padding** match, complete
gzip member and raw DEFLATE equality are mandatory checks; literal differences fail.
Different inflated entities yield `unavailable-inflated-inputs-differ` with agreement
false, never a bitstream match from a normalized JSON prefix. Codec parameters retain
the pinned flate2/zlib-feature/libz-sys-static versions, raw15-bit window, memLevel8,
default strategy, chunk/finish behavior and actual fixture Python zlib build/runtime
versions. Original member/header/trailer bytes remain available for parent-approved
later reference re-encoding of each capture's own exact inflated input; this authoring
does not execute such a reference campaign or invent a native numeric branch.
Calibration and every case also require clean per-connection endpoint evidence:
all actual reads, accepted sends and produced-but-unsent bytes retained with
exact accounting, real terminal states, actual worker quiescence and no forced
shutdown/storage loss/unknown send/missing lane. Global error lists or successful
HTTP/consumer output cannot excuse incomplete observation. This does not prove
peer receipt or alter the separate ingress forwarding failures.

The real exported `transport::body::prepare` is also invoked in a separately typed
owner probe, linked from the same actual production artifact. Returned BodyStage,
identity/wire bytes and real minimum/prepared predicates establish **that invocation's**
Identity/BufferedGzip/PreparedGzip behavior, including cold-to-warm publication under
the original cancellation owner (`PostResponseOwner::new(cancel.clone())`, sharing
the real probe token rather than a detached lifetime). This is not an adapter-internal observer and not
native-stage equivalence. Native Ic→kun stores private telemetry later consumed by
s8n(jBt); no original-CLI branch record has been established. **Native and adapter
internal stages remain unavailable.** Requested flags and gzip fingerprints alone
cannot be relabeled an observed native branch or exact level implementation.
**Exact numeric level correctness is also unavailable.** The1/9 configurations are
requested controls; matching headers do not certify the encoder's numeric level.
Original DEFLATE differences stay retained, and fresh padding can change the whole
compressed bitstream. No whitespace predicate certifies DEFLATE equivalence. The
machine status is `gzip-controls-observed-level-and-internal-stages-open`, never a
native level-agreement claim; missing independent level evidence remains required.

Finally the actual CH1 private signer runs over captured native/production/owner gzip
bytes, using an explicit synthetic managed capability, and must leave those raw bytes
unchanged. Separately typed decoded/precompression positives retain the native zero
CCH and use only the test-native-capture capability plus independent filtered digest;
they must change exactly the five captured CCH bytes. These capability classes are
not actual producer minting parity. The retained whole-body-versus-filtered native
negative control remains mandatory. Exit1 preserves decisive failures; exit2 can
report observed controls with exact numeric levels, native/adapter stages and full parity open.
No new campaign, regression, build or runtime observation is implied by authoring it.

## Unchanged native window and private signer campaign

After independent integrated source review and the actual builds/pins above:

```sh
python3 "$ORACLE/run.py" \
  --evidence-root "$REFERENCE_CAPTURE" \
  --artifact "$REFERENCE_CAPTURE/.omp/research/cc-2.1.309/artifact/claude-2.1.309-linux-x64" \
  --production-driver "$PARITY_DRIVER" --build-provenance "$EVIDENCE/gateway-build.json" \
  --signer-driver "$SIGNER_DRIVER" --signer-build-provenance "$EVIDENCE/signer-build.json" \
  --revision "$REVISION" --image "$IMAGE" --image-provenance "$EVIDENCE/tooling/provenance.json" \
  --profile native-signer --profile mtls-native --profile transport-native \
  --scenario baseline --output "$EVIDENCE/native-signer-and-transport"
```

The signer driver is the exact `noli_gateway` **library-test** Cargo artifact, not
`anthropic_parity_oracle`. Its independent build record, binary and source pins are
required. `native-signer` invokes the unchanged official CLI once with explicit
`CLAUDE_CODE_ENTRYPOINT=a` for calibration, then in fresh synthetic homes with
longer explicit entrypoints. It dynamically asserts actual complete `cch=XXXXX`
marker ends at bytes299/300/301 relative to the raw compact system anchor. The raw
entrypoint is source-legitimate `_Go` input; the separate
`CLAUDE_CODE_ENTRYPOINT_ON_REQUESTS` path is restricted to validated32-character
desktop names and cannot supply this control. Native compression makes an identity
window row unavailable/failing; decoded gzip is never substituted as native bytes.
Calibration and marker-window calls use the same explicit first-party fixture
convention as native-gzip: logical `https://api.anthropic.com`, Docker mapping to
network-none loopback443, fresh SAN certificate/CA, and normal hostname/trust
verification. Inference remains POST `/v1/messages`, with only the exact essential
GET404 controls described above; there is no external
DNS/provider connection, copied identity/CCH, native capability substitution or
verification bypass. The first-party origin is required to exercise the actual
native marker-bearing branch, rather than calibrating against localhost's absent
marker. Existing production-owned-slot rejection remains a separate real boundary.

Original entities, ordered headers, target, exact argv/env, executed artifact hash,
stdout, syscall trace and bidirectional TLS evidence remain private and immutable.
Each native observed checksum is decided against the retained independent filtered
selector and whole-body negative control. CH1 consumes separately recorded inputs:

- Actual production `owned_slot` on original and explicitly five-byte-zeroed native
  text. Native attribution can append prompt/origin/index fields after CCH; rejection
  is a real managed-minting grammar boundary, not silently repaired native parity.
- Explicit `native_owned_slot:{text_start,text_end,cch_offset}` uses quote-inclusive
  raw first-text coordinates and first zero-digit offset to construct a **test-only**
  capture capability. It calls the actual final signer but bypasses production
  minting. Results must label `ownership=native_capture`, never managed-producer parity.
- Header/path/spacing/nested-literal/escaped/malformed vectors are distinctly typed
  **private-interface counterfactuals**. They do not establish arbitrary-input native
  execution. Errors retain exact stage/code and all output ownership labels are checked.

The retained official ELF's `BUN_BE_BUN=1 -e` mode is known unsupported; the runner
does not repeat it, invent FetchSession support, execute extracted/copied builders,
or call a reconstructed C port native proof. Source-only/interface-only WP4 inputs
and compression/dictionary/cancellation cross-products remain independently open.


## Integrated regressions (not executed during authoring)

```sh
python3 -m unittest discover -s "$ORACLE" -p test_oracle.py -v
cargo test --offline --locked -p noli-gateway --test anthropic_response_parity -- --nocapture
```

Harness regressions cover decisive byte ranges/field states, refused TCP/Unix and
sendmsg/sendmmsg/io_uring/incomplete audit records, missing/truncated TLS evidence,
authoritative zero and closed-block replacement, exact cleanup identity and
managed-only result wording. They are helper contracts, not mocked forwarding or
native parity. Response-owner tests distinguish SDK admission, CLI accumulation and
canonical accounting; original-native and composed campaigns remain required.
