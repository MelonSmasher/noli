//! Generation-time strict tools: preserve schemas, or reject before dispatch.
//!
//! Provider syntax is narrower than JSON Schema. This validator never repairs a
//! schema, makes optional properties nullable, or moves constraints into prose.
//! Native wire passthrough does not call it. Contract sources: installed OMP
//! 18.8.7 schema/CONSTRAINTS.md and Anthropic schema plans; official OpenAI
//! Structured Outputs and Claude structured-output JSON Schema limitations.
use crate::canonical::{CanonicalRequest, GatewayError, RawJson, ToolDef, WireProtocol};
use crate::protocol::unsupported;
use crate::provider::ModelCapabilities;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const MAX_SCHEMA_BYTES: usize = 1024 * 1024;
const MAX_SCHEMA_NODES: usize = 10_000;
const MAX_SCHEMA_DEPTH: usize = 64;

fn error(model: &str, tool: &str, path: &str, keyword: &str, reason: &str) -> GatewayError {
    unsupported(model, format!("tool `{tool}` schema {path}: keyword `{keyword}` {reason}"))
}

/// A known rejection is meaningful on native wire too; unknown remains native
/// provider-owned. Cross-protocol translation requires affirmative support.
pub(crate) fn check_model(req: &CanonicalRequest, caps: &ModelCapabilities) -> Result<(), GatewayError> {
    if caps.strict_tools == Some(false) {
        check_support(req, "is not enforced by the selected model/channel")?;
    }
    Ok(())
}

pub(crate) fn check_translation(req: &CanonicalRequest, caps: &ModelCapabilities) -> Result<(), GatewayError> {
    if caps.strict_tools != Some(true) {
        check_support(req, "requires affirmative generation enforcement by the selected model/channel")?;
    }
    Ok(())
}

/// Resolve only defaults whose generation semantics are known. Responses may
/// coerce an omitted schema into strict mode, so it cannot cross protocols as
/// either true or false without guessing. Other protocols' nonstrict defaults
/// become explicit false when targeting Responses to prevent that coercion.
pub(crate) fn translate_defaults(req: &mut CanonicalRequest, source: WireProtocol, target: WireProtocol) -> Result<(), GatewayError> {
    let source_responses = matches!(source, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    let target_responses = matches!(target, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    for tool in &mut req.tools {
        if let ToolDef::Function { name, strict, .. } = tool {
            if strict.is_none() {
                if source_responses {
                    return Err(error(&req.model, name, "#", "strict", "omitted Responses strict has provider-dependent normalization; set true or false explicitly before crossing protocols"));
                }
                if target_responses { *strict = Some(false); }
            }
        }
    }
    Ok(())
}

fn check_support(req: &CanonicalRequest, reason: &str) -> Result<(), GatewayError> {
    for tool in &req.tools {
        match tool {
            ToolDef::Function { name, strict: Some(true), .. } => {
                return Err(error(&req.model, name, "#", "strict", reason));
            }
            // Unknown tool fields deliberately keep the entire native tool raw.
            // A strict flag must not escape the model gate through that path.
            ToolDef::ProviderNative { protocol, raw } => {
                let value: Value = raw.parse().map_err(|_| crate::protocol::invalid())?;
                let function = if *protocol == WireProtocol::OpenAiChat {
                    value.get("function").unwrap_or(&value)
                } else {
                    &value
                };
                if function.get("strict").and_then(Value::as_bool) == Some(true) {
                    let name = function.get("name").and_then(Value::as_str).unwrap_or("<native>");
                    return Err(error(&req.model, name, "#", "strict", reason));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Wire policy and every public codec use this same fail-closed contract.
pub(crate) fn check_protocol(req: &CanonicalRequest, target: WireProtocol) -> Result<(), GatewayError> {
    check_protocol_for_model(req, target, &req.model)
}

pub(crate) fn check_protocol_for_model(req: &CanonicalRequest, target: WireProtocol, actual_model: &str) -> Result<(), GatewayError> {
    let anthropic = target == WireProtocol::AnthropicMessages;
    let openai = matches!(target, WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    let mut optional = 0;
    let mut unions = 0;
    let mut strict_count = 0;
    for tool in &req.tools {
        let ToolDef::Function { name, parameters, strict, .. } = tool else { continue };
        if *strict != Some(true) { continue; }
        if !anthropic && !openai {
            return Err(error(&req.model, name, "#", "strict", "has no generation enforcement in the destination protocol"));
        }
        let fine_tuned = actual_model.starts_with("ft:");
        if openai && fine_tuned && req.parallel_tool_calls != Some(false) {
            return Err(error(&req.model, name, "#", "strict", "fine-tuned destination models require parallel_tool_calls:false to retain strict generation"));
        }
        let mut validator = Validator::new(&req.model, name, parameters, anthropic, fine_tuned)?;
        validator.validate()?;
        optional += validator.optional;
        unions += validator.unions;
        strict_count += 1;
        // Installed SDK's grammar budgets are request-wide. Reject rather than
        // the SDK's optional-to-null/required fallback or silent strict demotion.
        if anthropic && (strict_count > 20 || optional > 24 || unions > 16) {
            let keyword = if strict_count > 20 { "strict" } else if optional > 24 { "required" } else { "anyOf/type" };
            return Err(error(&req.model, name, "#", keyword, "exceeds the destination request-wide strict grammar budget (20 tools, 24 optional properties, 16 unions)"));
        }
    }
    Ok(())
}

struct Validator<'a> {
    model: &'a str,
    tool: &'a str,
    root: Value,
    anthropic: bool,
    fine_tuned: bool,
    nodes: usize,
    properties: usize,
    enum_values: usize,
    string_chars: usize,
    optional: usize,
    unions: usize,
    schema_paths: BTreeSet<String>,
    references: Vec<(String, String)>,
}

impl<'a> Validator<'a> {
    fn new(model: &'a str, tool: &'a str, raw: &RawJson, anthropic: bool, fine_tuned: bool) -> Result<Self, GatewayError> {
        if raw.get().len() > MAX_SCHEMA_BYTES {
            return Err(error(model, tool, "#", "schema", "exceeds the bounded 1 MiB traversal limit"));
        }
        let root = serde_json::from_str::<UniqueValue>(raw.get())
            .map_err(|_| error(model, tool, "#", "schema", "is not duplicate-free JSON within the parser depth limit"))?.0;
        Ok(Self { model, tool, root, anthropic, fine_tuned, nodes: 0, properties: 0, enum_values: 0, string_chars: 0, optional: 0, unions: 0, schema_paths: BTreeSet::new(), references: Vec::new() })
    }

    fn fail(&self, path: &str, keyword: &str, reason: &str) -> GatewayError {
        error(self.model, self.tool, path, keyword, reason)
    }

    fn validate(&mut self) -> Result<(), GatewayError> {
        // Move the parsed schema out while walking only paths/counts; the
        // original caller RawJson is neither cloned nor rewritten.
        let root = std::mem::take(&mut self.root);
        self.node(&root, "#", 0, 0, true)?;
        for (path, reference) in &self.references {
            if !self.schema_paths.contains(reference) {
                return Err(self.fail(path, "$ref", "does not resolve to a schema node in this document"));
            }
        }
        let mut remaining = MAX_SCHEMA_NODES;
        self.graph(&root, &root, "#", &mut BTreeSet::new(), 0, 0, &mut remaining)?;
        if !self.anthropic {
            if self.properties > 5000 {
                return Err(self.fail("#", "properties", "exceeds the destination limit of 5000 properties"));
            }
            if self.enum_values > 1000 {
                return Err(self.fail("#", "enum", "exceeds the destination limit of 1000 enum values"));
            }
            if self.string_chars > 120_000 {
                return Err(self.fail("#", "schema", "exceeds the destination 120000-character names/enum/const budget"));
            }
        }
        Ok(())
    }

    fn node(&mut self, value: &Value, path: &str, depth: usize, objects: usize, root: bool) -> Result<(), GatewayError> {
        self.nodes += 1;
        if self.nodes > MAX_SCHEMA_NODES || depth > MAX_SCHEMA_DEPTH {
            return Err(self.fail(path, "schema", "exceeds the bounded schema traversal limit"));
        }
        let object = value.as_object().ok_or_else(|| self.fail(path, "schema", "must be an object schema, not a boolean/tuple schema"))?;
        self.schema_paths.insert(path.to_owned());
        for (keyword, value) in object {
            let supported = matches!(keyword.as_str(), "type" | "properties" | "required" | "additionalProperties" | "items" | "anyOf" | "enum" | "$ref" | "$defs" | "definitions" | "description" | "title")
                || self.anthropic && matches!(keyword.as_str(), "const" | "default" | "minItems" | "format" | "allOf")
                || !self.anthropic && matches!(keyword.as_str(), "minItems" | "maxItems" | "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" | "format");
            if !supported {
                return Err(self.fail(&child(path, keyword), keyword, "is not in the destination's exact strict schema contract"));
            }
            if matches!(keyword.as_str(), "description" | "title") && !value.is_string() {
                return Err(self.fail(&child(path, keyword), keyword, "must be a string annotation"));
            }
        }
        if object.contains_key("$ref") {
            for keyword in object.keys() {
                if !matches!(keyword.as_str(), "$ref" | "description" | "title" | "$defs" | "definitions") {
                    return Err(self.fail(&child(path, keyword), keyword, "cannot accompany $ref without a guaranteed destination dialect"));
                }
            }
        }
        if root && object.get("type").and_then(Value::as_str) != Some("object") {
            let keyword = if object.contains_key("$ref") { "$ref" } else { "type" };
            return Err(self.fail(path, keyword, "requires a non-nullable object root without rewriting"));
        }
        if root && object.contains_key("anyOf") {
            return Err(self.fail(&child(path, "anyOf"), "anyOf", "is not supported at the function argument root"));
        }
        let types = self.types(object, path)?;
        if types.len() > 1 || object.contains_key("anyOf") { self.unions += 1; }
        if types.is_empty() && !object.contains_key("anyOf") && !object.contains_key("allOf") && !object.contains_key("$ref") {
            return Err(self.fail(path, "type", "requires an explicit supported type, composition, or local reference"));
        }
        let objects = objects + usize::from(types.contains("object"));
        if !self.anthropic && objects > 10 {
            return Err(self.fail(path, "type", "exceeds the destination's 10-level object nesting limit"));
        }
        for (keyword, kinds) in [("properties", &["object"][..]), ("required", &["object"][..]), ("additionalProperties", &["object"][..]), ("items", &["array"][..]), ("minItems", &["array"][..]), ("maxItems", &["array"][..]), ("format", &["string"][..]), ("minimum", &["number", "integer"][..]), ("maximum", &["number", "integer"][..]), ("exclusiveMinimum", &["number", "integer"][..]), ("exclusiveMaximum", &["number", "integer"][..]), ("multipleOf", &["number", "integer"][..])] {
            if object.contains_key(keyword) && !kinds.iter().any(|kind| types.contains(kind)) {
                return Err(self.fail(&child(path, keyword), keyword, "requires the matching explicit type in this schema node"));
            }
        }
        if types.contains("object") {
            if object.get("additionalProperties") != Some(&Value::Bool(false)) {
                return Err(self.fail(&child(path, "additionalProperties"), "additionalProperties", "must be explicitly false; open maps cannot be closed without changing semantics"));
            }
            let properties = match object.get("properties") {
                Some(value) => Some(value.as_object().ok_or_else(|| self.fail(&child(path, "properties"), "properties", "must be an object"))?),
                None => None,
            };
            let mut required = BTreeSet::new();
            if let Some(value) = object.get("required") {
                let values = value.as_array().ok_or_else(|| self.fail(&child(path, "required"), "required", "must be an array of distinct property names"))?;
                for (index, value) in values.iter().enumerate() {
                    let name = value.as_str().ok_or_else(|| self.fail(&child(&child(path, "required"), &index.to_string()), "required", "must contain property names"))?;
                    if !required.insert(name) || properties.is_none_or(|properties| !properties.contains_key(name)) {
                        return Err(self.fail(&child(path, "required"), "required", "contains a duplicate or undeclared property"));
                    }
                }
            }
            if let Some(properties) = properties {
                self.properties += properties.len();
                for (name, schema) in properties {
                    self.string_chars += name.chars().count();
                    if !required.contains(name.as_str()) {
                        if !self.anthropic {
                            return Err(self.fail(&child(&child(path, "properties"), name), "required", "is optional; the destination requires every property (nullable/required coercion would change semantics)"));
                        }
                        self.optional += 1;
                    }
                    self.node(schema, &child(&child(path, "properties"), name), depth + 1, objects, false)?;
                }
            }
        }
        if types.contains("array") {
            let items = object.get("items").ok_or_else(|| self.fail(&child(path, "items"), "items", "requires a supported item schema"))?;
            self.node(items, &child(path, "items"), depth + 1, objects, false)?;
        }
        for keyword in ["minItems", "maxItems"] {
            if let Some(value) = object.get(keyword) {
                if value.as_u64().is_none() || self.anthropic && !matches!(value.as_u64(), Some(0 | 1)) {
                    return Err(self.fail(&child(path, keyword), keyword, "requires a nonnegative integer; Anthropic only enforces minItems 0 or 1"));
                }
                if !self.anthropic && self.fine_tuned {
                    return Err(self.fail(&child(path, keyword), keyword, "is not guaranteed on fine-tuned destination models"));
                }
            }
        }
        for keyword in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf"] {
            if let Some(value) = object.get(keyword) {
                if !value.is_number() || keyword == "multipleOf" && value.as_f64().is_none_or(|value| value <= 0.0) {
                    return Err(self.fail(&child(path, keyword), keyword, "must be a numeric constraint (multipleOf must be positive)"));
                }
                if self.fine_tuned {
                    return Err(self.fail(&child(path, keyword), keyword, "is not guaranteed on fine-tuned destination models"));
                }
            }
        }
        if let Some(format) = object.get("format") {
            if !format.as_str().is_some_and(|format| matches!(format, "date-time" | "time" | "date" | "duration" | "email" | "hostname" | "ipv4" | "ipv6" | "uuid") || self.anthropic && format == "uri") {
                return Err(self.fail(&child(path, "format"), "format", "is not a destination-enforced string format"));
            }
            if !self.anthropic && self.fine_tuned {
                return Err(self.fail(&child(path, "format"), "format", "is not guaranteed on fine-tuned destination models"));
            }
        }
        for keyword in ["enum", "const"] {
            if let Some(value) = object.get(keyword) {
                let values: &[Value] = if keyword == "enum" {
                    let values = value.as_array().filter(|values| !values.is_empty()).ok_or_else(|| self.fail(&child(path, keyword), keyword, "must be a nonempty array of scalar values"))?;
                    self.enum_values += values.len();
                    values
                } else { std::slice::from_ref(value) };
                let mut chars = 0;
                for (index, value) in values.iter().enumerate() {
                    if value.is_array() || value.is_object() || !types.is_empty() && !matches_type(value, &types) {
                        return Err(self.fail(&child(&child(path, keyword), &index.to_string()), keyword, "must be a scalar compatible with the declared type"));
                    }
                    if values[..index].contains(value) {
                        return Err(self.fail(&child(path, keyword), keyword, "must not contain duplicate values"));
                    }
                    if self.anthropic && value.is_string() {
                        return Err(self.fail(&child(&child(path, keyword), &index.to_string()), keyword, "destination does not guarantee case-sensitive string enum/const generation"));
                    }
                    chars += value.as_str().map_or(0, |value| value.chars().count());
                }
                self.string_chars += chars;
                if !self.anthropic && values.len() > 250 && chars > 15_000 {
                    return Err(self.fail(&child(path, keyword), keyword, "exceeds the destination's large-enum string budget"));
                }
            }
        }
        if let (Some(constant), Some(values)) = (object.get("const"), object.get("enum").and_then(Value::as_array)) {
            if !values.contains(constant) {
                return Err(self.fail(&child(path, "const"), "const", "contradicts the enum constraint"));
            }
        }
        for keyword in ["anyOf", "allOf"] {
            if let Some(value) = object.get(keyword) {
                let variants = value.as_array().filter(|values| !values.is_empty()).ok_or_else(|| self.fail(&child(path, keyword), keyword, "must be a nonempty schema array"))?;
                for (index, schema) in variants.iter().enumerate() {
                    let variant_path = child(&child(path, keyword), &index.to_string());
                    if keyword == "allOf" {
                        self.no_composed_refs(schema, &variant_path, 0)?;
                    }
                    self.node(schema, &variant_path, depth + 1, objects, false)?;
                }
            }
        }
        for keyword in ["$defs", "definitions"] {
            if let Some(value) = object.get(keyword) {
                let definitions = value.as_object().ok_or_else(|| self.fail(&child(path, keyword), keyword, "must be a schema map"))?;
                for (name, schema) in definitions {
                    self.string_chars += name.chars().count();
                    self.node(schema, &child(&child(path, keyword), name), depth + 1, 0, false)?;
                }
            }
        }
        if let Some(value) = object.get("$ref") {
            // Constraining siblings were checked before type-specific rules.
            let reference = value.as_str().filter(|value| *value == "#" || value.starts_with("#/"))
                .ok_or_else(|| self.fail(&child(path, "$ref"), "$ref", "must be a local JSON Pointer; external/anchor references are not supported"))?;
            // Percent-encoded URI fragments are not ordinary JSON Pointers.
            if reference.contains('%') || reference.split('/').skip(1).any(|part| !valid_pointer_token(part)) {
                return Err(self.fail(&child(path, "$ref"), "$ref", "must be an unambiguous local JSON Pointer"));
            }
            self.references.push((child(path, "$ref"), reference.to_owned()));
        }
        Ok(())
    }

    fn no_composed_refs(&self, schema: &Value, path: &str, depth: usize) -> Result<(), GatewayError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(self.fail(path, "allOf", "exceeds the bounded composition traversal limit"));
        }
        if let Some(object) = schema.as_object() {
            if object.contains_key("$ref") {
                return Err(self.fail(&child(path, "$ref"), "$ref", "is not supported inside destination allOf composition"));
            }
            for (keyword, value) in object {
                if keyword == "properties" || keyword == "$defs" || keyword == "definitions" {
                    if let Some(map) = value.as_object() {
                        for (name, schema) in map { self.no_composed_refs(schema, &child(&child(path, keyword), name), depth + 1)?; }
                    }
                } else if matches!(keyword.as_str(), "items" | "anyOf" | "allOf") {
                    self.no_composed_refs(value, &child(path, keyword), depth + 1)?;
                }
            }
        } else if let Some(values) = schema.as_array() {
            for (index, schema) in values.iter().enumerate() { self.no_composed_refs(schema, &child(path, &index.to_string()), depth + 1)?; }
        }
        Ok(())
    }

    fn types<'b>(&self, object: &'b Map<String, Value>, path: &str) -> Result<BTreeSet<&'b str>, GatewayError> {
        let mut types = BTreeSet::new();
        if let Some(value) = object.get("type") {
            let values = if let Some(values) = value.as_array() { values.as_slice() } else { std::slice::from_ref(value) };
            if values.is_empty() { return Err(self.fail(&child(path, "type"), "type", "must not be an empty union")); }
            for value in values {
                let kind = value.as_str().filter(|kind| matches!(*kind, "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"))
                    .ok_or_else(|| self.fail(&child(path, "type"), "type", "must contain supported JSON Schema types"))?;
                if !types.insert(kind) { return Err(self.fail(&child(path, "type"), "type", "must not contain duplicate union members")); }
            }
        }
        Ok(types)
    }

    fn graph(&self, root: &Value, value: &Value, path: &str, active: &mut BTreeSet<String>, depth: usize, objects: usize, remaining: &mut usize) -> Result<(), GatewayError> {
        if *remaining == 0 || depth > MAX_SCHEMA_DEPTH {
            return Err(self.fail(path, "$ref", "exceeds the bounded reference traversal limit"));
        }
        *remaining -= 1;
        if active.contains(path) {
            return if self.anthropic { Err(self.fail(path, "$ref", "recursive schemas are not enforced by the destination")) } else { Ok(()) };
        }
        active.insert(path.to_owned());
        let object = value.as_object().ok_or_else(|| self.fail(path, "schema", "is not an object schema"))?;
        let objects = objects + usize::from(self.types(object, path)?.contains("object"));
        if !self.anthropic && objects > 10 {
            return Err(self.fail(path, "$ref", "expands beyond the destination's 10-level object nesting limit"));
        }
        if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
            let target = if reference == "#" { Some(root) } else { root.pointer(&reference[1..]) }
                .ok_or_else(|| self.fail(&child(path, "$ref"), "$ref", "does not resolve in this schema"))?;
            if self.anthropic && active.contains(reference) {
                return Err(self.fail(&child(path, "$ref"), "$ref", "recursive schemas are not enforced by the destination"));
            }
            self.graph(root, target, reference, active, depth + 1, objects, remaining)?;
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (name, schema) in properties {
                self.graph(root, schema, &child(&child(path, "properties"), name), active, depth + 1, objects, remaining)?;
            }
        }
        if let Some(items) = object.get("items") {
            self.graph(root, items, &child(path, "items"), active, depth + 1, objects, remaining)?;
        }
        for keyword in ["anyOf", "allOf"] {
            if let Some(variants) = object.get(keyword).and_then(Value::as_array) {
                for (index, schema) in variants.iter().enumerate() {
                    self.graph(root, schema, &child(&child(path, keyword), &index.to_string()), active, depth + 1, objects, remaining)?;
                }
            }
        }
        // Also inspect dead definitions: an unsupported recursive definition
        // must not bypass the destination grammar contract merely by being unused.
        for keyword in ["$defs", "definitions"] {
            if let Some(definitions) = object.get(keyword).and_then(Value::as_object) {
                for (name, schema) in definitions {
                    self.graph(root, schema, &child(&child(path, keyword), name), active, depth + 1, 0, remaining)?;
                }
            }
        }
        active.remove(path);
        Ok(())
    }
}

fn child(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}
fn valid_pointer_token(value: &str) -> bool {
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '~' && !matches!(chars.next(), Some('0' | '1')) { return false; }
    }
    true
}
fn matches_type(value: &Value, types: &BTreeSet<&str>) -> bool {
    types.iter().any(|kind| match *kind {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|value| value.fract() == 0.0),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => false,
    })
}

/// Preserve JSON Schema meaning by rejecting duplicate keys, even inside defs
/// and constraints. serde_json's ordinary Value parser keeps only the last key.
struct UniqueValue(Value);
impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = UniqueValue;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("duplicate-free JSON") }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> { Ok(UniqueValue(Value::Bool(value))) }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value).map(|value| UniqueValue(Value::Number(value))).ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> { Ok(UniqueValue(Value::String(value.to_owned()))) }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> { Ok(UniqueValue(Value::String(value))) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueValue(Value::Null)) }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<UniqueValue>()? { values.push(value.0); }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) { return Err(serde::de::Error::custom("duplicate schema keyword")); }
                    values.insert(key, map.next_value::<UniqueValue>()?.0);
                }
                Ok(UniqueValue(Value::Object(values)))
            }
        }
        de.deserialize_any(Visitor)
    }
}
