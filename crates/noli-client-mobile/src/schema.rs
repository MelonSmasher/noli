//! What the mobile facade puts in front of JavaScript, as one schema root,
//! and the codec for its JSON dialect ([`crate::js`]).
//!
//! It is the desktop `ClientSchemaRoot` without the desktop-only parts: the
//! mesh helper's status and administration (`mesh_status`, `mesh_request`;
//! the phone drives its own node through the Mesh Core C ABI) and the native
//! forge sign-in view (`forge_login_view`). It adds the facade's machine
//! status snapshot and its capability declarations.

use std::sync::LazyLock;

use noli_client::{ClientCall, MachineView, Operation, OperationStatus, StreamBatch, StreamCheckpoint, StreamEnvelope};
use noli_ui_api::{StreamItem, StreamRequest, UiCommandResult, UiError};
use schemars::JsonSchema;
use serde_json::Value;

use crate::hub::MachinesSnapshot;
use crate::js::{Codec, js_schema};

/// Every type crossing the native module, by role. Values cross as JSON in
/// the dialect of [`crate::js`]; `protocol/noli-mobile-client.schema.json`
/// is this root in that dialect.
#[derive(Debug, JsonSchema)]
#[allow(dead_code)]
pub struct MobileSchemaRoot {
    /// `NoliClient.machines` / `next_machines`.
    pub machines: MachinesSnapshot,
    pub machine: MachineView,
    pub envelope: StreamEnvelope,
    /// `NoliClient.next_batch`.
    pub batch: StreamBatch,
    /// `NoliClient.call` input.
    pub call: ClientCall,
    /// `NoliClient.open` input.
    pub stream: StreamRequest,
    /// `NoliClient.open`'s `from`: a durable stream's resume point, from a
    /// committed envelope.
    pub checkpoint: StreamCheckpoint,
    /// `NoliClient.admit` output; `dispatch` and `operation_status` input.
    pub operation: Operation,
    /// `NoliClient.operation_status`.
    pub operation_status: OperationStatus,
    pub item: StreamItem,
    /// `NoliClient.call` output.
    pub result: UiCommandResult,
    /// Every `NoliClientError.Ui` payload.
    pub error: UiError,
    /// `NoliClient.capabilities`.
    pub capabilities: noli_wire::Capabilities,
}

/// The root's schema as Rust sees it (64-bit integers are integers).
pub fn native_schema() -> Value {
    serde_json::to_value(schemars::schema_for!(MobileSchemaRoot)).unwrap_or(Value::Bool(true))
}

/// The codec for the root's types, built once per process.
static CODEC: LazyLock<Codec> = LazyLock::new(|| Codec::new(native_schema()));

pub fn codec() -> &'static Codec {
    &CODEC
}

/// The JavaScript dialect's schema, pretty-printed, with a trailing newline:
/// the content of `protocol/noli-mobile-client.schema.json`.
pub fn schema_json() -> String {
    let mut text = serde_json::to_string_pretty(&js_schema(codec().root())).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// What tells one union branch from another without looking deeper.
    #[derive(Debug, Default)]
    struct Shape {
        types: Option<BTreeSet<String>>,
        /// The only values allowed (`const`/`enum`), JSON-encoded.
        values: Option<BTreeSet<String>>,
        /// Tag properties and the values they may take, JSON-encoded.
        tags: BTreeMap<String, BTreeSet<String>>,
        required: BTreeSet<String>,
        properties: Option<BTreeSet<String>>,
        closed: bool,
    }

    fn encoded(values: &[Value]) -> BTreeSet<String> {
        values.iter().map(Value::to_string).collect()
    }

    fn shape_of(root: &Value, schema: &Value) -> Shape {
        let mut shape = Shape::default();
        let Some(node) = schema.as_object() else { return shape };
        let merge = |other: Shape, shape: &mut Shape| {
            if shape.types.is_none() {
                shape.types = other.types;
            }
            if shape.values.is_none() {
                shape.values = other.values;
            }
            shape.tags.extend(other.tags);
            shape.required.extend(other.required);
            if shape.properties.is_none() {
                shape.properties = other.properties;
                shape.closed |= other.closed;
            }
        };
        if let Some(name) = node.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix("#/$defs/")) {
            merge(shape_of(root, &root["$defs"][name]), &mut shape);
        }
        for part in node.get("allOf").and_then(Value::as_array).into_iter().flatten() {
            merge(shape_of(root, part), &mut shape);
        }
        // A nested union allows what any of its branches allows.
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = node.get(key).and_then(Value::as_array) {
                let shapes: Vec<Shape> = branches.iter().map(|branch| shape_of(root, branch)).collect();
                let union = |pick: fn(&Shape) -> Option<&BTreeSet<String>>| {
                    shapes.iter().map(pick).try_fold(BTreeSet::new(), |mut all, set| {
                        all.extend(set?.iter().cloned());
                        Some(all)
                    })
                };
                // A tag key every branch has may take any branch's values.
                let mut tags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                if let Some(first) = shapes.first() {
                    for key in first.tags.keys() {
                        if shapes.iter().all(|shape| shape.tags.contains_key(key)) {
                            let values = shapes.iter().flat_map(|shape| shape.tags[key].iter().cloned()).collect();
                            tags.insert(key.clone(), values);
                        }
                    }
                }
                let nested = Shape { types: union(|s| s.types.as_ref()), values: union(|s| s.values.as_ref()), tags, ..Shape::default() };
                merge(nested, &mut shape);
            }
        }
        match node.get("type") {
            Some(Value::String(kind)) => shape.types = Some([kind.clone()].into()),
            Some(Value::Array(kinds)) => shape.types = Some(kinds.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect()),
            _ => {}
        }
        if let Some(constant) = node.get("const") {
            shape.values = Some(encoded(std::slice::from_ref(constant)));
        } else if let Some(options) = node.get("enum").and_then(Value::as_array) {
            shape.values = Some(encoded(options));
        }
        if let Some(properties) = node.get("properties").and_then(Value::as_object) {
            for (key, property) in properties {
                let tag = property.get("const").or_else(|| {
                    property.get("enum").and_then(Value::as_array).filter(|options| options.len() == 1).and_then(|options| options.first())
                });
                if let Some(tag) = tag {
                    shape.tags.insert(key.clone(), encoded(std::slice::from_ref(tag)));
                }
            }
            let keys: BTreeSet<String> = properties.keys().cloned().collect();
            shape.properties = Some(shape.properties.take().map_or(keys.clone(), |mut known| { known.extend(keys); known }));
        }
        if let Some(required) = node.get("required").and_then(Value::as_array) {
            shape.required.extend(required.iter().filter_map(|key| key.as_str().map(str::to_owned)));
        }
        shape.closed |= node.get("additionalProperties") == Some(&Value::Bool(false));
        shape
    }

    fn distinguishable(a: &Shape, b: &Shape) -> bool {
        if let (Some(x), Some(y)) = (&a.types, &b.types) {
            let numeric = |set: &BTreeSet<String>| set.contains("integer") || set.contains("number");
            let overlap = x.intersection(y).next().is_some() || (numeric(x) && numeric(y));
            if !overlap {
                return true;
            }
        }
        if let (Some(x), Some(y)) = (&a.values, &b.values)
            && x.is_disjoint(y)
        {
            return true;
        }
        if a.tags.iter().any(|(key, values)| b.tags.get(key).is_some_and(|other| values.is_disjoint(other))) {
            return true;
        }
        let excludes = |closed: &Shape, other: &Shape| {
            closed.closed && closed.properties.as_ref().is_some_and(|keys| other.required.iter().any(|key| !keys.contains(key)))
        };
        excludes(a, b) || excludes(b, a)
    }

    fn unions(root: &Value, node: &Value, path: &str, found: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                for key in ["oneOf", "anyOf"] {
                    if let Some(branches) = map.get(key).and_then(Value::as_array) {
                        let shapes: Vec<Shape> = branches.iter().map(|branch| shape_of(root, branch)).collect();
                        for (i, a) in shapes.iter().enumerate() {
                            for (j, b) in shapes.iter().enumerate().skip(i + 1) {
                                if !distinguishable(a, b) {
                                    found.push(format!("{path}/{key}: branches {i} and {j}"));
                                }
                            }
                        }
                    }
                }
                for (key, child) in map {
                    if key != "const" && key != "enum" && key != "default" && key != "examples" {
                        unions(root, child, &format!("{path}/{key}"), found);
                    }
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    unions(root, child, &format!("{path}/{index}"), found);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_union_has_a_shallow_discriminator() {
        let root = native_schema();
        let mut ambiguous = Vec::new();
        unions(&root, &root, "#", &mut ambiguous);
        assert!(ambiguous.is_empty(), "the JS codec can't choose a branch for: {ambiguous:#?}");
    }

    #[test]
    fn the_guard_flags_an_undiscriminated_union() {
        // Negative control for the guard above.
        let root = serde_json::json!({
            "anyOf": [
                {"type": "object", "properties": {"a": {"type": "integer", "format": "uint64"}}},
                {"type": "object", "properties": {"b": {"type": "string"}}}
            ]
        });
        let mut ambiguous = Vec::new();
        unions(&root, &root, "#", &mut ambiguous);
        assert_eq!(ambiguous.len(), 1);
    }

    #[test]
    fn desktop_only_parts_are_absent() {
        let root = native_schema();
        let properties: BTreeSet<&str> = root["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            properties,
            [
                "batch", "call", "capabilities", "checkpoint", "envelope", "error", "item", "machine", "machines",
                "operation", "operation_status", "result", "stream",
            ]
            .into(),
        );
        let defs = root["$defs"].as_object().unwrap();
        for desktop in ["MeshRequest", "MeshStatus", "ForgeLoginView"] {
            assert!(!defs.contains_key(desktop), "{desktop} must not reach the mobile schema");
        }
    }

    const SCHEMA_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocol/noli-mobile-client.schema.json");

    #[test]
    fn committed_schema_is_current() {
        let current = schema_json();
        if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
            std::fs::write(SCHEMA_PATH, &current).expect("write schema");
            return;
        }
        let committed = std::fs::read_to_string(SCHEMA_PATH).unwrap_or_default();
        assert!(
            committed == current,
            "protocol/noli-mobile-client.schema.json is stale; rerun with NOLI_UPDATE_SCHEMAS=1 and review the diff"
        );
    }

    /// Every 64-bit field typed as a decimal string has its `default`,
    /// `const`, `enum` and `examples` values as strings too.
    #[test]
    fn wide_string_fields_carry_string_values() {
        fn check(node: &Value, path: &str, bad: &mut Vec<String>) {
            match node {
                Value::Object(map) => {
                    let wide = map.get("pattern").and_then(Value::as_str).is_some_and(|p| p.starts_with("^(0|"));
                    if wide {
                        for key in ["default", "const"] {
                            if let Some(value) = map.get(key).filter(|v| !v.is_string() && !v.is_null()) {
                                bad.push(format!("{path}/{key} = {value}"));
                            }
                        }
                        for key in ["enum", "examples"] {
                            for value in map.get(key).and_then(Value::as_array).into_iter().flatten() {
                                if !value.is_string() && !value.is_null() {
                                    bad.push(format!("{path}/{key} has {value}"));
                                }
                            }
                        }
                    }
                    for (key, child) in map {
                        check(child, &format!("{path}/{key}"), bad);
                    }
                }
                Value::Array(items) => {
                    for (index, child) in items.iter().enumerate() {
                        check(child, &format!("{path}/{index}"), bad);
                    }
                }
                _ => {}
            }
        }
        let schema: Value = serde_json::from_str(&schema_json()).unwrap();
        let mut bad = Vec::new();
        check(&schema, "#", &mut bad);
        assert!(bad.is_empty(), "numeric values on string-typed 64-bit fields: {bad:#?}");
        assert_eq!(schema["$defs"]["ServerInfo"]["properties"]["forge_approval_revision"]["default"], "0");
    }

    /// Cursors and sequence numbers above 2^53 survive the real facade types
    /// in both directions.
    #[test]
    fn facade_cursors_round_trip_above_2_pow_53() {
        use noli_client::{StreamEvent, ClientCall};
        use noli_ui_api::{Cursor, ShellItem, SnapshotReason, StreamItem, StreamRequest, UiCommand};
        const BIG: u64 = (1 << 53) + 1;
        let codec = codec();

        let request: StreamRequest = codec.from_js("stream", r#"{"stream":"shell","after":"9007199254740993"}"#).unwrap();
        assert_eq!(request, StreamRequest::Shell { after: Some(Cursor(BIG)) });
        assert_eq!(codec.to_js("stream", &request).unwrap(), r#"{"after":"9007199254740993","stream":"shell"}"#);

        let call: ClientCall = codec
            .from_js("call", r#"{"command":{"command":"server.info"},"expected":"18446744073709551615"}"#)
            .unwrap();
        assert_eq!(call, ClientCall { command: UiCommand::ServerInfo, expected: Some(Cursor(u64::MAX)) });

        let batch = StreamBatch {
            seq: BIG,
            envelopes: vec![StreamEnvelope {
                machine_id: "m".into(),
                stream_id: BIG,
                event: StreamEvent::Items {
                    items: vec![StreamItem::Shell(ShellItem::Snapshot {
                        reason: SnapshotReason::Initial,
                        position: Cursor(BIG),
                        projects: vec![],
                        threads: vec![],
                    })],
                },
                checkpoint: Some(noli_client::StreamCheckpoint { server_id: "s".into(), after: Cursor(BIG) }),
            }],
        };
        let js: Value = serde_json::from_str(&codec.to_js("batch", &batch).unwrap()).unwrap();
        assert_eq!(js["seq"], "9007199254740993");
        assert_eq!(js["envelopes"][0]["stream_id"], "9007199254740993");
        assert_eq!(js["envelopes"][0]["event"]["items"][0]["item"]["position"], "9007199254740993");
        assert_eq!(js["envelopes"][0]["checkpoint"]["after"], "9007199254740993");

        // The committed checkpoint goes back in exactly.
        let from: noli_client::StreamCheckpoint =
            codec.from_js("checkpoint", &js["envelopes"][0]["checkpoint"].to_string()).unwrap();
        assert_eq!(from, noli_client::StreamCheckpoint { server_id: "s".into(), after: Cursor(BIG) });
    }
}
