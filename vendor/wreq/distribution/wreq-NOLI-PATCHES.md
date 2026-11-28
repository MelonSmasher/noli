# Noli HTTP dependency correction

Base: `wreq` **0.16.1**, archive `https://static.crates.io/crates/wreq/wreq-0.16.1.crate`, SHA-256 `16454175c8cb23d4a7285bab53b72460686195f5aef655d1abad70ab97ef46d4`. Root Cargo.toml patches only this package, btls-sys and libz-sys to their audited source directories. The selected BoringSSL correction/build policy is in `../btls-sys/NOLI-PATCHES.md`; stock-zlib policy is in `../libz-sys/NOLI-PATCHES.md`.

## Corrected public interfaces and behavior

- `ClientBuilder::proxy_tls_cert_store(CertStore)` and `::proxy_tls_identity(Identity)` configure a *separate* HTTPS-proxy TLS context. It defaults to the selected default trust roots and no client identity; it never inherits origin custom roots, identity, keylog or session cache. Proxy chain/hostname validation remain enabled. Both absolute-form HTTP through an HTTPS proxy and HTTPS CONNECT use this proxy context. The tunneled origin continues to use origin options. Proxy TLS resumption/ticket storage is explicitly disabled (`pre_shared_key(false)`, `session_ticket(false)`); origin resumption is unaffected.
- `ClientBuilder::proxy_http1_only()` opts into an immutable proxy-leg ALPN offer of only `http/1.1`; the internal policy defaults to false, leaving generic clients with absent proxy ALPN. Both the URI-only outer CONNECT handshake and the descriptor-based absolute-form HTTP handshake through an HTTPS proxy apply this separate policy. An explicit forward request HTTP version still overrides the configured offer; the CONNECT outer leg does not inherit the origin descriptor's version. A peer without ALPN may still carry HTTP/1.1. This does not enable HTTP/2 CONNECT, retries or fallback, change origin A/B ALPN, or relax the separate trust/name/identity and disabled proxy session-storage constraints above. Both handshake forms borrow the static singleton-H1 wire encoding without a temporary encoding allocation; other configured lists and explicit request-version precedence remain unchanged.
- `ClientBuilder::retry_canceled_requests(bool)` independently controls the two lower client loops, not the outer retry layer. `false` returns immediately on a returned-unstarted reused-connection request or a closed checkout. `true` allows at most **one** unstarted-request requeue and **one** closed-checkout recovery across that send's entire lower-level attempt (shared budget even if the request was requeued). A fresh connection's returned request is never requeued. A dispatched request whose message cannot be returned is never replayed by these loops. Timeout/cancellation ownership and any explicitly authorized higher-level attempts still belong to the caller.
- `ClientBuilder::direct_unix_socket(impl Into<PathBuf>)` selects an immutable, client/pool-owned *direct* Unix route. `http` uses the Unix stream directly; `https` performs TLS directly over that stream with the original URI authority/SNI/name validation and origin trust/client identity. No CONNECT, DNS/TCP loopback bridge, fallback direct TCP, authority rewrite or HTTPS-to-HTTP conversion occurs. Client proxies, per-request proxies or disabled certificate/hostname/SNI validation conflict; unsupported platforms return an explicit build error. Build a new immutable client to change the path. `Proxy::unix` keeps its existing HTTPS CONNECT-over-Unix semantics for other consumers.
- `TlsSession::encoded_len() -> Option<usize>` reports serialized DER length. A bounded cache must discard serialization failures, not count them as free entries. It does not expose ticket plaintext through Debug or logging.
- `Error::is_tls()` walks nested typed wreq TLS errors. TLS configuration and handshake failures from all direct/tunneled connector forms are wrapped as typed TLS errors; pre-TLS TCP/Unix I/O failures are not relabeled. `is_connect` and original source chains remain available. No text/URL parsing is used for classification.
- `TlsOptions::alpn_protocols = Some(empty)` explicitly disables connector-level ALPN, even when `http1_only` or `http2_only` is selected. For nonempty or unspecified lists, the existing client HTTP-version preference still takes precedence; without that preference, configured lists/default `[h2, http/1.1]` or `None` retain their existing behavior. Explicit per-request HTTP versions still override connector settings. Proxy TLS contexts and their opt-in ALPN policy remain independent.
- SOCKS4 and SOCKS4a forward configured usernames as protocol USERID through the pinned `tokio-socks` existing-socket API; SOCKS4 has no password field. Anonymous connections keep the anonymous API. Local IPv4 versus remote domain addressing, proxy socket ownership and the SOCKS5 username/password branch are unchanged. UTF-8 conversion, the pinned USERID API's 1..255-byte validation and protocol errors propagate rather than selecting an anonymous or direct fallback. Authenticated SOCKS4a also rejects aggregate request frames exceeding the pinned encoder's 513-byte capacity with typed `InvalidAuthValues`, before any SOCKS request bytes are sent.

CONNECT responses have a fixed **16 KiB** byte buffer, including an unterminated status/header line, checked before each additional read. At exhaustion the typed `TunnelError::ResponseHeadersTooLarge` fails the connection; there is no direct fallback. The existing 64-header count limit remains a separate limit. Parsing does not reserve/grow on proxy-controlled bytes.

The published archive's unrelated omitted integration/benchmark development dependencies were removed from the normalized manifest. Only development dependencies actually used by the new loopback/Unix/native-TLS regressions remain. Production dependency versions were not opportunistically upgraded. The manifest's `[lib]` also sets `doctest = false`: as a workspace member, `cargo test --workspace` would otherwise compile upstream examples that need features Noli doesn't enable (`ws`, `multipart`, ...) or that don't compile upstream (`redirect::Policy::custom`).

The proxy connector passes its freshly built `TlsOptions` through the existing `Cow::Owned` builder contract, matching the origin connector without cloning options or changing proxy trust, identity or resumption flags.

On non-Unix targets the direct-Unix branch of `TransportConnector::connect_auto` binds the configured path only to discard it before returning the explicit unsupported-platform error; the Unix build uses it for the connector. Without that, the crate's `#![deny(unused)]` rejects the binding and `wreq` doesn't compile for Windows. The builder already refuses a direct Unix route there, so behaviour is unchanged on every platform.

## Observed ALPN and SOCKS4 source corrections

The retained integrated transport run failed strict NativeB extension membership
because extension16 (ALPN) appeared despite an explicitly empty profile list.
`ClientBuilder::http1_only` supplied a connector protocol preference; the TLS
builder selected that preference before examining the profile's `Some(empty)`.
The correction preserves only that explicit empty-list opt-out ahead of the
preference. It does not reverse precedence for nonempty lists or default clients.
The connector's existing per-request version override is intentionally unchanged.
The transport-owner wire regressions retain exact NativeB vectors/no-ALPN
across TLS1.2/1.3 and DNS/IP,
alongside a profile-A HTTP1 ALPN positive control.

The same integrated run observed empty SOCKS4 USERID instead of `fixture`; its
peer assertion then closed the connection and the request surfaced UnexpectedEof.
Proxy parsing already retained the credentials, but the V4 branch unconditionally
called `Socks4Stream::connect_with_socket`, whose pinned implementation passes no
USERID. The branch now calls `connect_with_userid_and_socket` when credentials
exist, borrowing the username without a new allocation. The same target-address
enum reaches that API, retaining SOCKS4 IPv4 and SOCKS4a domain framing. Existing
strict credential assertions remain; transport-owner anonymous controls cover
SOCKS4/4a/5/5h. The unchanged SOCKS5 anonymous API advertises exactly method0;
its credential API advertises methods0/2 and transmits the configured credentials
if the peer selects method2.

The newly used pinned USERID API has a fixed **513-byte** request buffer. For
SOCKS4a its frame is an 8-byte header, USERID, NUL, hostname, NUL: therefore
`USERID byte length + hostname byte length` must not exceed **503**. Individually
valid maximum-size fields can exceed that aggregate bound and otherwise reach a
slice-index panic in the dependency. At the new authenticated domain-call
boundary, a saturating byte-length sum rejects oversized frames as existing typed
`tokio_socks::Error::InvalidAuthValues`. The already-established proxy connection
is dropped without writing a SOCKS request; there is no truncation, retry,
anonymous fallback or target DNS-policy change. IPv4 frames and the anonymous/V5
branches retain their existing behavior. Transport-owner boundary controls use a
249-byte legal hostname with a 254-byte USERID (exactly513 bytes, accepted), then
the same hostname with a 255-byte USERID (514 bytes, typed error and zero request
bytes). Both individual USERID lengths are within the pinned API's valid range.

Four author source-review passes covered (1) client/profile/request ALPN
configuration and proxy separation, (2) pinned SOCKS4/4a/5 protocol APIs,
aggregate framing bounds and credential/DNS/socket ownership, (3) strict wire
positive/negative and aggregate-boundary regression contracts, and (4) Rust
borrowing/allocation/error propagation plus documentation and scope.
This is not a broader audit of the pinned SOCKS library's framing bounds or
credential validation. No build, test, lint, formatter or target execution was
performed for these corrections. Preserve the actual failures; independently
review the exact composed source before the listed regressions are run again.

## Connection assignment

Upstream `one_connection_for` raced a pool checkout against a new connect (`select(checkout, connect)`); when an in-use connection returned to the pool first, the request took it and the already-started connect was spawned to finish in the background and sit idle. Transport oracle `evidence-1793393205028049076/https-connect-mtls/noli/peer/observations.json` recorded the result: origin connection 9 (tunnel 8) completed TLS and carried no request while the main request reused connection 7. Native Claude Code never produced such a connection in any successful capture.

The client now takes a usable idle connection only if one exists when the request is dispatched (`Pool::idle`, sharing `PoolInner::pop_idle` with `Checkout`); otherwise it awaits its own new connection and is bound to it. Only a canceled connect (HTTP/2 connecting lock held by another request, or ALPN upgraded another connection to HTTP/2 first) waits on a pool checkout, as before. The `lazy` connect wrapper and the background-connect path are removed. Idle reuse, expiry, pool limits, proxies, TLS and HTTP/1 framing are unchanged. Gateway regressions in `crates/noli-gateway/tests/anthropic_transport_parity.rs` gate the second connection's handshake until the first connection has returned to the pool, directly and through CONNECT, and check idle reuse.

## Exact later commands and evidence limits

No source-author build, tests, sanitizer, formatter or lint run was performed. First independently review the *integrated exact revision*, then run in an enforced network-none/loopback-only environment with fresh synthetic HOME/state and pre-staged toolchains/dependencies:

```sh
cargo test --offline --locked -p wreq --no-default-features --features 'tokio-rt webpki-roots prefix-symbols socks' --lib noli_ -- --test-threads=1
cargo test --offline --locked -p noli-gateway --test anthropic_transport_parity -- --test-threads=1
```

The observed unit-test build stopped before executing tests on three test-only
prerequisites: the retry helper is `retry::Policy::never()`, not a module-level
function; the lower-loop regression reuses the existing TCP test module's
`Connection` implementation for Tokio `DuplexStream`; and the development-only
Tokio dependency enables `test-util` for existing paused-time tests. The locked
Tokio feature only requires already-enabled `rt`, `sync` and `time`; no package
upgrade or production feature change is needed. These corrections preserve the
real recovery, trust, routing and timer regressions rather than deleting them.
They are source-only repairs, not evidence that the unit-test build or tests pass.

Source-defined dependency regressions include:

- Actual nested proxy/origin TLS handshakes with independently trusted peers, optional proxy certificate request and mandatory origin mTLS; explicit proxy identity, missing/wrong origin identities, and each missing trust leg. They inspect which certificate each peer receives and assert original target SNI.
- Direct HTTP Unix authority/no-CONNECT; direct TLS Unix SNI, trust, name and missing/wrong/right client identity; absent socket, peer close, dropped deadline future, route conflicts and a resolver that records every forbidden DNS call. Original HTTPS `Proxy::unix` still emits CONNECT.
- Incomplete CONNECT at the *exact* 16 KiB consumed-byte cap, fragmented valid response, 407, EOF and cancellation; connection-level no-fallback/no-requeue controls.
- Deterministic `cfg(test)` fault injection of the exact returned-unstarted and checkout-closed result variants into the **actual** `send_request`/`connection_for` loops. It counts inner invocations: disabled=1, enabled=2 maximum, fresh returned request=1, and zero connector calls. This branch oracle is separate from real loopback stale-pool RST/socket/HTTP-request counting and a peer-close-after-dispatch no-replay regression. Fault injection does not claim a wire observation.
- Nested TLS positive classification plus text-containing negative I/O control.

Native memory-safety/ClientHello and target-native symbol-collision scripts are defined in `../btls-sys/regression/` with commands in its NOLI-PATCHES.md. Neither a pure helper assertion nor a ClientHello vector alone is a sanitizer or certificate-validation oracle. All results and target qualification remain pending integrated execution.

## Binary notices and packaging contract

Ship the whole `distribution/` directory as `resources/anthropic-transport-notices/`, validating every filename/byte length/SHA-256 in `manifest.json`. It contains actual pinned package copyright/license texts, current BoringSSL/Fiat licenses/authors, bindings' historical upstream notices, stock-zlib notice and immutable source provenance. Also ship `resources/anthropic-transport-build.json`, obtained from the selected gateway build-script output directory in the **same Cargo invocation/package id**, never by globbing stale build caches. That record binds actual SSL/crypto/zlib archive hashes and native compiler metadata; retain exact source revision and release compiler/SDK/container provenance separately. These are transport additions, not a claim to have audited every pre-existing linked crate's redistribution obligations.

Notice-presence/hash checks need missing-file and corrupt-file negative controls. Packaging success is not TLS/compression parity or independent source review. No proprietary provider CLI is copied or redistributed.
