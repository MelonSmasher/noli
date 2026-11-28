//! Harness input qualification only. Never a production identity or HTTP builder.
use http::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

const LIMIT: usize = 8 * 1024 * 1024;
const HEAD_LIMIT: usize = 262144;
const SAFE: &[&str] = &[
    "accept", "user-agent", "x-claude-code-session-id", "x-stainless-arch",
    "x-stainless-lang", "x-stainless-os", "x-stainless-package-version",
    "x-stainless-retry-count", "x-stainless-runtime", "x-stainless-runtime-version",
    "x-stainless-timeout", "anthropic-beta", "anthropic-dangerous-direct-browser-access",
    "anthropic-version", "x-app", "accept-encoding", "anthropic-user-profile-id", "workspace-id",
    // Correlation data supplied by the bound native request, not credentials or
    // authenticated caller/session identity; production keeps its own owners.
    "x-claude-code-prompt-id", "x-claude-code-request-class",
    "x-client-request-id",
];
const OWNED: &[&str] = &[
    "authorization", "x-api-key", "proxy-authorization", "cookie", "cookie2",
    "set-cookie", "host", "content-length", "content-encoding", "connection",
    "proxy-connection", "keep-alive", "te", "trailer", "upgrade", "content-type",
];

pub fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn fail<T>(reason: &str) -> Result<T, String> { Err(reason.into()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key].as_str().ok_or_else(|| format!("missing caller {key}"))
}
fn read(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(|_| "missing caller capture")?
        .take((limit + 1) as u64).read_to_end(&mut bytes).map_err(|_| "unreadable caller capture")?;
    if bytes.len() > limit { return fail("caller capture exceeds bound"); }
    Ok(bytes)
}
pub fn read_input(path: &Path) -> Result<Vec<u8>, String> { read(path, LIMIT) }
fn bound_read(path: &Path, limit: usize, binding: &Value, key: &str) -> Result<Vec<u8>, String> {
    let bytes = read(path, limit)?;
    if sha(&bytes) != text(binding, key)? { return fail("caller capture digest mismatch"); }
    Ok(bytes)
}

/// Independently supplied fixture state, not a native producer capability.
pub struct SyntheticIdentity<'a> {
    pub account_uuid: &'a str,
    pub device_id: &'a str,
    pub session_id: &'a str,
}

pub fn synthetic_identity(value: &Value) -> Result<SyntheticIdentity<'_>, String> {
    let object = value.as_object().ok_or("missing synthetic identity")?;
    if object.len() != 3 { return fail("unexpected synthetic identity field"); }
    let identity = SyntheticIdentity {
        account_uuid: text(value, "account_uuid")?,
        device_id: text(value, "device_id")?,
        session_id: text(value, "session_id")?,
    };
    for value in [identity.account_uuid, identity.session_id] {
        if value.len() != 36 || !value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) { byte == b'-' }
            else { byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) }
        }) { return fail("synthetic identity requires canonical UUIDs"); }
    }
    if identity.device_id.len() != 64 || !identity.device_id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return fail("synthetic identity requires hex64 device");
    }
    Ok(identity)
}

pub struct Parsed<'a> {
    pub headers: HeaderMap,
    pub entity: &'a [u8],
    pub raw_headers: Vec<(String, String)>,
    pub excluded: Vec<String>,
    pub encoding: Option<String>,
}

/// RFC 9112 field-line grammar: no whitespace before colon, SP/HTAB OWS only,
/// field-vchar/obs-text plus SP/HTAB internally. Obs-fold and transfer coding are
/// deliberately unsupported here, not repaired or normalized in comparisons.
/// HeaderMap represents same-name ordered values, not arbitrary cross-name order
/// or original spelling. The transport owns those; raw HTTP stays independent.
pub fn parse(wire: &[u8]) -> Result<Parsed<'_>, String> {
    let boundary = wire.windows(4).position(|part| part == b"\r\n\r\n").ok_or("missing HTTP header boundary")?;
    if boundary > HEAD_LIMIT || wire.len() > LIMIT + HEAD_LIMIT { return fail("large native HTTP capture"); }
    let head = &wire[..boundary];
    let mut lines = head.split(|byte| *byte == b'\n').peekable();
    let first = lines.next().ok_or("missing request line")?;
    let first = first.strip_suffix(b"\r").ok_or("malformed request line")?;
    if first != b"POST /v1/messages?beta=true HTTP/1.1" { return fail("unsupported native request target/version"); }
    let mut headers = HeaderMap::new();
    let mut raw_headers = Vec::new();
    let mut excluded = Vec::new();
    let mut length = None;
    let mut encoding = None;
    let mut content_type = false;
    let mut host = false;
    while let Some(line) = lines.next() {
        // The CRLFCRLF delimiter includes the final field's CRLF.
        let line = if lines.peek().is_none() { line } else { line.strip_suffix(b"\r").ok_or("malformed field delimiter")? };
        if line.len() > 65536 { return fail("large native field"); }
        let colon = line.iter().position(|byte| *byte == b':').ok_or("missing field colon")?;
        let name = HeaderName::from_bytes(&line[..colon]).map_err(|_| "invalid native field name")?;
        let raw = &line[colon + 1..];
        if raw.iter().any(|byte| (*byte < 32 && *byte != b'\t') || *byte == 127) { return fail("invalid native field value"); }
        raw_headers.push((String::from_utf8(line[..colon].to_vec()).map_err(|_| "non-ASCII field name")?, raw.iter().map(|byte| char::from(*byte)).collect()));
        let start = raw.iter().position(|byte| !matches!(byte, b' ' | b'\t')).unwrap_or(raw.len());
        let end = raw.iter().rposition(|byte| !matches!(byte, b' ' | b'\t')).map_or(start, |index| index + 1);
        let value = &raw[start..end];
        match name.as_str() {
            "transfer-encoding" => return fail("unsupported native transfer-coded request"),
            "content-length" => {
                if length.is_some() || value.is_empty() || !value.iter().all(u8::is_ascii_digit) { return fail("ambiguous native length"); }
                length = Some(std::str::from_utf8(value).map_err(|_| "invalid length")?.parse::<usize>().map_err(|_| "invalid length")?);
            }
            "content-encoding" => {
                if encoding.is_some() || !value.eq_ignore_ascii_case(b"gzip") { return fail("unsupported native content encoding"); }
                encoding = Some("gzip".into());
            }
            "content-type" => {
                if content_type || value != b"application/json" { return fail("unrepresentable native content type"); }
                content_type = true;
            }
            "host" => {
                if host || value.is_empty() { return fail("ambiguous native authority"); }
                host = true;
            }
            "connection" | "proxy-connection" => {
                if !value.eq_ignore_ascii_case(b"keep-alive") && !value.eq_ignore_ascii_case(b"close") {
                    return fail("unsupported connection-nominated native fields");
                }
            }
            _ => (),
        }
        if SAFE.contains(&name.as_str()) {
            let parsed = HeaderValue::from_bytes(value).map_err(|_| "unrepresentable native field value")?;
            headers.append(name, parsed);
        } else if OWNED.contains(&name.as_str()) {
            excluded.push(name.as_str().to_owned()); // Never retain credential/cookie values in provenance.
        } else {
            return fail("unsupported native caller field; explicit safe owner required");
        }
    }
    let entity = &wire[boundary + 4..];
    if !host || !content_type || length != Some(entity.len()) || entity.len() > LIMIT { return fail("native entity framing mismatch"); }
    if headers.is_empty() { return fail("missing native safe caller fields"); }
    Ok(Parsed { headers, entity, raw_headers, excluded, encoding })
}

fn validate_body(parsed: &Parsed<'_>, input: &[u8], transform: &str) -> Result<(), String> {
    match (parsed.encoding.as_deref(), transform) {
        (None, "identity") if parsed.entity == input => Ok(()),
        (Some("gzip"), "gzip-json-prefix" | "gzip-decoded") => {
            let mut decoder = flate2::bufread::GzDecoder::new(parsed.entity);
            let mut decoded = Vec::new();
            (&mut decoder).take((LIMIT + 1) as u64).read_to_end(&mut decoded).map_err(|_| "invalid native gzip")?;
            if decoded.len() > LIMIT || !decoder.into_inner().is_empty() { return fail("native gzip bound/trailing-member mismatch"); }
            if transform == "gzip-decoded" {
                return if decoded == input { Ok(()) } else { fail("native gzip decoded-body binding mismatch") };
            }
            let mut stream = serde_json::Deserializer::from_slice(&decoded).into_iter::<Value>();
            stream.next().ok_or("missing native gzip JSON")?.map_err(|_| "invalid native gzip JSON")?;
            let end = stream.byte_offset();
            let suffix = &decoded[end..];
            if &decoded[..end] != input || !suffix.starts_with(b"\n") || suffix.len() > 257 || !suffix[1..].iter().all(|byte| matches!(byte, b' ' | b'\t')) {
                return fail("native gzip JSON-prefix/padding binding mismatch");
            }
            Ok(())
        }
        _ => fail("native caller body/transform binding mismatch"),
    }
}

pub fn prepare(binding: &Value, input: &[u8], producer: &str, auth: &str) -> Result<(HeaderMap, Value), String> {
    if binding["schema"] != 1 || input.len() > LIMIT || text(binding, "input_sha256")? != sha(input) { return fail("missing/malformed caller input binding"); }
    if !matches!(producer, "canonical" | "native-passthrough") || !matches!(auth, "api-key" | "oauth") { return fail("invalid replay owner"); }
    let ordinal = binding["ordinal"].as_u64().filter(|value| *value < 64).ok_or("invalid native caller ordinal")?;
    let root = Path::new(text(binding, "capture_directory")?);
    if !std::fs::metadata(root).map_err(|_| "missing native capture directory")?.is_dir() { return fail("invalid native capture directory"); }
    let profile = text(binding, "profile")?;
    match profile {
        "matched-native-caller" if producer == "native-passthrough" && auth == "api-key" => (),
        "canonical-fresh-native-body" if producer == "canonical" => (),
        "subscription-fresh-native-body-account-owned-identity" if producer == "native-passthrough" && auth == "oauth" => (),
        "synthetic-production-only-native-http-absent" => {
            // lstat semantics: dangling links are entries, and lookup errors
            // other than NotFound must never authorize a synthetic replay.
            for name in [format!("request-{ordinal}.http"), format!("request-{ordinal}.json"), format!("request-{ordinal}.body"), format!("attempt-{ordinal}.json"), format!("attempt-{ordinal}.partial.http")] {
                match std::fs::symlink_metadata(root.join(name)) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    _ => return fail("synthetic control requires actual absent native HTTP artifacts"),
                }
            }
            let mut provenance = binding.clone();
            provenance["producer_equality"] = json!("not-qualified: declared synthetic production-only pre-HTTP control");
            return Ok((HeaderMap::new(), provenance));
        }
        _ => return fail("unsupported caller profile/producer/auth ownership"),
    }
    let wire = bound_read(&root.join(format!("request-{ordinal}.http")), LIMIT + HEAD_LIMIT, binding, "http_sha256")?;
    let metadata = bound_read(&root.join(format!("request-{ordinal}.json")), HEAD_LIMIT, binding, "metadata_sha256")?;
    let entity = bound_read(&root.join(format!("request-{ordinal}.body")), LIMIT, binding, "entity_sha256")?;
    let request: Value = serde_json::from_slice(&metadata).map_err(|_| "malformed native request metadata")?;
    let parsed = parse(&wire)?;
    if request["ordinal"].as_u64() != Some(ordinal) || request["wire_file"] != format!("request-{ordinal}.http") || request["body_file"] != format!("request-{ordinal}.body") ||
        request["endpoint_family"] != "inference" || request["method"] != "POST" || request["target"] != "/v1/messages?beta=true" || request["version"] != "HTTP/1.1" ||
        request["headers"] != json!(parsed.raw_headers) || parsed.entity != entity {
        return fail("native HTTP/metadata/entity/ordinal binding mismatch");
    }
    validate_body(&parsed, input, text(binding, "body_transform")?)?;
    let mut provenance = binding.clone();
    provenance["excluded_owner_fields"] = json!(parsed.excluded);
    provenance["supplied_safe_fields"] = json!(parsed.headers.keys().map(|key| json!({"name":key.as_str(),"values":parsed.headers.get_all(key).iter().count()})).collect::<Vec<_>>());
    provenance["header_owner"] = json!("captured safe caller fields via AttemptCtx.extra_headers for every replay profile; the caller's x-claude-code-session-id is the session without a managed producer context; account owns credentials and identity; transport owns framing");
    provenance["producer_equality"] = json!("not-qualified: controlled replay is not Noli CLI/SDK producer equality");
    provenance["representation_boundary"] = json!("same-name ordered values via HeaderMap::append; arbitrary cross-name order, spelling and raw OWS remain independent HTTP comparisons, not promised input representations");
    Ok((parsed.headers, provenance))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    // Synthetic recorder artifacts, authored independently of the parser under
    // test. Runtime campaigns always obtain these fields from the real recorder.
    pub fn capture(root: &Path, ordinal: u64, fields: &[(&str, &[u8])], entity: &[u8], input: &[u8], transform: &str) -> (Value, Vec<u8>) {
        let mut wire = b"POST /v1/messages?beta=true HTTP/1.1\r\n".to_vec();
        let mut headers = Vec::new();
        for (name, value) in fields {
            wire.extend_from_slice(name.as_bytes()); wire.push(b':'); wire.extend_from_slice(value); wire.extend_from_slice(b"\r\n");
            headers.push(json!([name, value.iter().map(|byte| char::from(*byte)).collect::<String>()]));
        }
        wire.extend_from_slice(b"\r\n"); wire.extend_from_slice(entity);
        let metadata = serde_json::to_vec(&json!({"method":"POST","target":"/v1/messages?beta=true","version":"HTTP/1.1","headers":headers,
            "ordinal":ordinal,"endpoint_family":"inference","wire_file":format!("request-{ordinal}.http"),"body_file":format!("request-{ordinal}.body")})).unwrap();
        for (suffix, bytes) in [("http",wire.as_slice()),("json",metadata.as_slice()),("body",entity)] {
            std::fs::write(root.join(format!("request-{ordinal}.{suffix}")),bytes).unwrap();
        }
        (json!({"schema":1,"profile":"matched-native-caller","ordinal":ordinal,"capture_directory":root,
            "http_sha256":sha(&wire),"metadata_sha256":sha(&metadata),"entity_sha256":sha(entity),"input_sha256":sha(input),"body_transform":transform}), wire)
    }

    #[test]
    fn native_caller_ows_repeats_and_owned_fields() {
        let root = tempfile::tempdir().unwrap();
        let (binding, _) = capture(root.path(), 3, &[
            ("Host",b" localhost:1"),("Content-Type",b" application/json"),("Content-Length",b" 2"),
            ("User-Agent",b"\t captured-client \t"),("anthropic-beta",b" first"),("Anthropic-Beta",b"\tsecond\t"),
            ("Authorization",b" captured-credential"),("x-api-key",b" captured-key"),("Proxy-Authorization",b" captured-proxy"),
            ("Cookie",b" captured-cookie"),("Connection",b" keep-alive"),
            ("x-claude-code-prompt-id",b" captured-prompt"),("X-Claude-Code-Prompt-Id",b" second-prompt"),
            ("x-claude-code-request-class",b" main"),("x-client-request-id",b" captured-request"),
        ], b"{}", b"{}", "identity");
        let (headers, provenance) = prepare(&binding,b"{}","native-passthrough","api-key").unwrap();
        assert_eq!(headers["user-agent"], "captured-client");
        assert_eq!(headers.get_all("anthropic-beta").iter().map(|value| value.as_bytes()).collect::<Vec<_>>(), [b"first".as_slice(),b"second".as_slice()]);
        assert_eq!(headers.get_all("x-claude-code-prompt-id").iter().map(|value| value.as_bytes()).collect::<Vec<_>>(), [b"captured-prompt".as_slice(),b"second-prompt".as_slice()]);
        assert_eq!(headers["x-claude-code-request-class"], "main");
        assert_eq!(headers["x-client-request-id"], "captured-request");
        for secret in ["captured-credential", "captured-key", "captured-proxy", "captured-cookie"] {
            assert!(!provenance.to_string().contains(secret));
        }
        for name in OWNED { assert!(!headers.contains_key(*name)); }
        assert_eq!(provenance["ordinal"],3);
        let mut canonical = binding.clone(); canonical["profile"] = json!("canonical-fresh-native-body");
        assert_eq!(prepare(&canonical,b"{}","canonical","api-key").unwrap().0, headers);
        let mut subscription = binding.clone(); subscription["profile"] = json!("subscription-fresh-native-body-account-owned-identity");
        assert_eq!(prepare(&subscription,b"{}","native-passthrough","oauth").unwrap().0, headers);
        assert!(prepare(&binding,b"{}","canonical","api-key").is_err());
        assert!(prepare(&binding,b"{}","native-passthrough","oauth").is_err());
    }

    #[test]
    fn native_caller_rejects_missing_malformed_ordinal_body_and_metadata_binding() {
        let root = tempfile::tempdir().unwrap();
        let (binding, _) = capture(root.path(),0,&[("Host",b" localhost:1"),("Content-Type",b" application/json"),("Content-Length",b" 2"),("User-Agent",b" captured")],b"{}",b"{}","identity");
        assert!(prepare(&Value::Null,b"{}","native-passthrough","api-key").is_err());
        for key in ["schema","input_sha256","metadata_sha256","entity_sha256","http_sha256","body_transform","ordinal","capture_directory"] {
            let mut altered = binding.clone(); altered.as_object_mut().unwrap().remove(key);
            assert!(prepare(&altered,b"{}","native-passthrough","api-key").is_err());
        }
        let mut altered = binding.clone(); altered["ordinal"] = json!(1);
        assert!(prepare(&altered,b"{}","native-passthrough","api-key").is_err());
        let mut altered = binding.clone(); altered["input_sha256"] = json!(sha(b"[]"));
        assert!(prepare(&altered,b"[]","native-passthrough","api-key").is_err());
        let metadata = root.path().join("request-0.json");
        let mut request: Value = serde_json::from_slice(&std::fs::read(&metadata).unwrap()).unwrap();
        request["ordinal"] = json!(1); let bytes = serde_json::to_vec(&request).unwrap(); std::fs::write(&metadata,&bytes).unwrap();
        let mut altered = binding.clone(); altered["metadata_sha256"] = json!(sha(&bytes));
        assert!(prepare(&altered,b"{}","native-passthrough","api-key").is_err());
        std::fs::remove_file(metadata).unwrap();
        assert!(prepare(&binding,b"{}","native-passthrough","api-key").is_err());
        let absent = json!({"schema":1,"profile":"synthetic-production-only-native-http-absent","ordinal":2,"capture_directory":root.path(),"input_sha256":sha(b"{}")});
        assert!(prepare(&absent,b"{}","native-passthrough","api-key").unwrap().0.is_empty());
        let mut missing_root = absent.clone(); missing_root["capture_directory"] = json!(root.path().join("missing"));
        assert!(prepare(&missing_root,b"{}","native-passthrough","api-key").is_err());
        std::fs::write(root.path().join("attempt-2.json"),b"{}").unwrap();
        assert!(prepare(&absent,b"{}","native-passthrough","api-key").is_err());
        let mut downgrade = binding; downgrade["profile"] = json!("synthetic-production-only-native-http-absent");
        assert!(prepare(&downgrade,b"{}","native-passthrough","api-key").is_err());
    }

    #[test]
    fn native_caller_absence_accepts_only_the_empty_selected_ordinal() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("attempt-6.partial.http"),b"POST /v1/messages?").unwrap();
        let binding = json!({"schema":1,"profile":"synthetic-production-only-native-http-absent","ordinal":7,"capture_directory":root.path(),"input_sha256":sha(b"{}")});
        let (headers, provenance) = prepare(&binding,b"{}","native-passthrough","api-key").unwrap();
        assert!(headers.is_empty());
        assert_eq!(provenance["ordinal"],7);
        assert_eq!(provenance["profile"],"synthetic-production-only-native-http-absent");
        assert_eq!(provenance["input_sha256"],sha(b"{}"));
    }

    #[test]
    fn native_caller_absence_rejects_each_selected_malformed_artifact() {
        for name in ["request-7.http","request-7.json","request-7.body","attempt-7.json","attempt-7.partial.http"] {
            for directory in [false,true] {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join(name);
                if directory { std::fs::create_dir(path).unwrap(); }
                else {
                    // Actual recorder prefix with no attempt JSON in the
                    // partial-only case; all other selected members are absent.
                    let bytes = if name.ends_with(".partial.http") { b"POST /v1/messages?".as_slice() } else { b"\0malformed".as_slice() };
                    std::fs::write(path,bytes).unwrap();
                }
                let binding = json!({"schema":1,"profile":"synthetic-production-only-native-http-absent","ordinal":7,"capture_directory":root.path(),"input_sha256":sha(b"{}")});
                // This is the real pre-construction/send qualifier. A later
                // comparison failure cannot satisfy this rejection assertion.
                assert!(prepare(&binding,b"{}","native-passthrough","api-key").is_err(),"accepted {name}, directory={directory}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn native_caller_absence_rejects_each_selected_dangling_artifact() {
        for name in ["request-7.http","request-7.json","request-7.body","attempt-7.json","attempt-7.partial.http"] {
            let root = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink("missing-artifact-target",root.path().join(name)).unwrap();
            let binding = json!({"schema":1,"profile":"synthetic-production-only-native-http-absent","ordinal":7,"capture_directory":root.path(),"input_sha256":sha(b"{}")});
            assert!(prepare(&binding,b"{}","native-passthrough","api-key").is_err(),"accepted dangling {name}");
        }
    }

    #[test]
    fn native_caller_rejects_unrepresentable_http_without_repairing_bytes() {
        for field in [b" User-Agent: folded".as_slice(), b"User-Agent : space", b"User-Agent: bad\x00value", b"User-Agent: bare\nline",
            b"Transfer-Encoding: chunked", b"Content-Length: 2", b"Content-Type: application/json", b"Connection: x-app",
            b"Connection: x-claude-code-prompt-id", b"Proxy-Connection: x-client-request-id",
            b"X-Unknown: no-safe-owner", b"X-Claude-Code-Unowned: no-safe-owner"] {
            let mut wire = b"POST /v1/messages?beta=true HTTP/1.1\r\nHost: localhost:1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nUser-Agent: captured\r\n".to_vec();
            wire.extend_from_slice(field); wire.extend_from_slice(b"\r\n\r\n{}");
            assert!(parse(&wire).is_err());
        }
    }

    #[test]
    fn native_caller_gzip_transform_binds_exact_prefix_and_retains_padding_boundary() {
        let root = tempfile::tempdir().unwrap();
        let decoded = b"{\"a\":1}\n \t";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::fast());
        encoder.write_all(decoded).unwrap(); let entity = encoder.finish().unwrap();
        let length = format!(" {}",entity.len());
        let (binding, _) = capture(root.path(),0,&[("Host",b" localhost:1"),("Content-Type",b" application/json"),("Content-Length",length.as_bytes()),("Content-Encoding",b" gzip"),("User-Agent",b" captured")],&entity,b"{\"a\":1}","gzip-json-prefix");
        assert!(prepare(&binding,b"{\"a\":1}","native-passthrough","api-key").is_ok());
        let mut wrong = binding.clone(); wrong["input_sha256"] = json!(sha(b"{\"a\":2}"));
        assert!(prepare(&wrong,b"{\"a\":2}","native-passthrough","api-key").is_err());
        let mut full = binding.clone(); full["body_transform"] = json!("gzip-decoded"); full["input_sha256"] = json!(sha(decoded));
        assert!(prepare(&full,decoded,"native-passthrough","api-key").is_ok());
        let mut no_transform = binding; no_transform["body_transform"] = json!("identity");
        assert!(prepare(&no_transform,b"{\"a\":1}","native-passthrough","api-key").is_err());
        let mut corrupt = entity.clone(); let crc = corrupt.len()-8; corrupt[crc] ^= 1;
        let mut trailing = entity.clone(); trailing.push(0);
        let mut multimember = entity.clone(); multimember.extend_from_slice(&entity);
        for bad in [entity[..entity.len()-1].to_vec(),corrupt,trailing,multimember] {
            let length = format!(" {}",bad.len());
            let (binding, _) = capture(root.path(),0,&[("Host",b" localhost:1"),("Content-Type",b" application/json"),("Content-Length",length.as_bytes()),("Content-Encoding",b" gzip"),("User-Agent",b" captured")],&bad,b"{\"a\":1}","gzip-json-prefix");
            assert!(prepare(&binding,b"{\"a\":1}","native-passthrough","api-key").is_err());
        }
        for suffix in [b"".as_slice(),b" \n",b"\n\n",b"\n\x0b"] {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::fast());
            encoder.write_all(b"{\"a\":1}").unwrap(); encoder.write_all(suffix).unwrap(); let bad = encoder.finish().unwrap();
            let length = format!(" {}",bad.len());
            let (binding, _) = capture(root.path(),0,&[("Host",b" localhost:1"),("Content-Type",b" application/json"),("Content-Length",length.as_bytes()),("Content-Encoding",b" gzip"),("User-Agent",b" captured")],&bad,b"{\"a\":1}","gzip-json-prefix");
            assert!(prepare(&binding,b"{\"a\":1}","native-passthrough","api-key").is_err());
        }
    }
}
