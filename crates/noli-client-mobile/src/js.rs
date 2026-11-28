//! The JSON dialect between the native facade and JavaScript.
//!
//! It is the client schema's JSON with one change: every 64-bit integer the
//! schema declares (formats `uint64`, `int64`, `uint` and `int`, so cursors,
//! sequence numbers, stream ids, byte offsets and millisecond times) travels
//! as a decimal string. JavaScript numbers are IEEE-754 doubles and lose
//! integers above 2^53; a string keeps every value exact both ways. Smaller
//! integers stay numbers.
//!
//! The conversion follows the schema, not the values, so opaque JSON payloads
//! (tool arguments, native settings), whose schema says nothing about their
//! contents, pass through untouched. [`js_schema`] rewrites the schema the
//! same way, so the TypeScript types generated from
//! `protocol/noli-mobile-client.schema.json` say `string` exactly where the
//! values are strings.
//!
//! Choosing the branch of a `oneOf`/`anyOf` needs a discriminator in every
//! union (a tag constant, the JSON type, or a required key of a closed
//! object). Every union the mobile schema root reaches has one; a test fails
//! if a future type adds one that doesn't.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

/// Formats of integers that may exceed 2^53.
const WIDE_FORMATS: [&str; 4] = ["uint64", "int64", "uint", "int"];
/// Recursion through references without consuming the value is a schema bug.
const MAX_DEPTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    ToJs,
    FromJs,
}

/// Converts values of one schema root's types to and from the dialect.
#[derive(Debug)]
pub struct Codec {
    root: Value,
}

impl Codec {
    /// `root` is a JSON Schema document (draft 2020-12, `$defs` references)
    /// whose properties name the types this codec converts.
    pub fn new(root: Value) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Value {
        &self.root
    }

    fn part(&self, property: &str) -> &Value {
        self.root
            .get("properties")
            .and_then(|properties| properties.get(property))
            .unwrap_or(&Value::Bool(true))
    }

    /// `value`, of the type at root property `part`, in the dialect.
    pub fn to_js<T: Serialize>(&self, part: &str, value: &T) -> Result<String, serde_json::Error> {
        let mut value = serde_json::to_value(value)?;
        self.walk(&mut value, self.part(part), Direction::ToJs, 0);
        serde_json::to_string(&value)
    }

    /// Parses dialect text as the type at root property `part`. Plain JSON
    /// numbers are accepted where strings are expected.
    pub fn from_js<T: DeserializeOwned>(&self, part: &str, text: &str) -> Result<T, serde_json::Error> {
        let mut value: Value = serde_json::from_str(text)?;
        self.walk(&mut value, self.part(part), Direction::FromJs, 0);
        serde_json::from_value(value)
    }

    fn resolve(&self, reference: &str) -> Option<&Value> {
        let name = reference.strip_prefix("#/$defs/")?;
        self.root.get("$defs")?.get(name)
    }

    fn walk(&self, value: &mut Value, schema: &Value, direction: Direction, depth: usize) {
        let Some(node) = schema.as_object() else { return };
        if depth > MAX_DEPTH {
            return;
        }
        if let Some(target) = node.get("$ref").and_then(Value::as_str).and_then(|r| self.resolve(r)) {
            self.walk(value, target, direction, depth + 1);
        }
        if let Some(all) = node.get("allOf").and_then(Value::as_array) {
            for part in all {
                self.walk(value, part, direction, depth + 1);
            }
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = node.get(key).and_then(Value::as_array)
                && let Some(branch) = branches.iter().find(|branch| self.matches(value, branch, direction, depth + 1))
            {
                self.walk(value, branch, direction, depth + 1);
            }
        }
        if let Some(signed) = wide_integer(node) {
            convert_scalar(value, direction, signed);
            return;
        }
        match value {
            Value::Object(map) => {
                let properties = node.get("properties").and_then(Value::as_object);
                let additional = node.get("additionalProperties").filter(|schema| schema.is_object());
                for (key, child) in map.iter_mut() {
                    if let Some(schema) = properties.and_then(|properties| properties.get(key)).or(additional) {
                        self.walk(child, schema, direction, depth + 1);
                    }
                }
            }
            Value::Array(items) => {
                let prefix = node.get("prefixItems").and_then(Value::as_array);
                let rest = node.get("items").filter(|schema| schema.is_object());
                for (index, child) in items.iter_mut().enumerate() {
                    if let Some(schema) = prefix.and_then(|prefix| prefix.get(index)).or(rest) {
                        self.walk(child, schema, direction, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether `value` belongs to union branch `schema`, judged by the
    /// discriminators unions use: constants, enums, JSON types, required keys
    /// and closed objects. Nested unions below properties are not consulted.
    fn matches(&self, value: &Value, schema: &Value, direction: Direction, depth: usize) -> bool {
        let Some(node) = schema.as_object() else { return schema.as_bool().unwrap_or(false) };
        if depth > MAX_DEPTH {
            return false;
        }
        if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            match self.resolve(reference) {
                Some(target) if self.matches(value, target, direction, depth + 1) => {}
                _ => return false,
            }
        }
        if let Some(all) = node.get("allOf").and_then(Value::as_array)
            && !all.iter().all(|part| self.matches(value, part, direction, depth + 1))
        {
            return false;
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = node.get(key).and_then(Value::as_array)
                && !branches.iter().any(|branch| self.matches(value, branch, direction, depth + 1))
            {
                return false;
            }
        }
        if node.get("const").is_some_and(|constant| constant != value) {
            return false;
        }
        if let Some(options) = node.get("enum").and_then(Value::as_array)
            && !options.contains(value)
        {
            return false;
        }
        if let Some(types) = node.get("type") {
            let wide_string = direction == Direction::FromJs && wide_integer(node).is_some() && value.is_string();
            if !wide_string && !type_allows(types, value) {
                return false;
            }
        }
        if let Value::Object(map) = value {
            let properties = node.get("properties").and_then(Value::as_object);
            if let Some(properties) = properties {
                for (key, property) in properties {
                    let tag = property.get("const").or_else(|| {
                        property.get("enum").and_then(Value::as_array).filter(|options| options.len() == 1).and_then(|options| options.first())
                    });
                    if let Some(tag) = tag
                        && map.get(key) != Some(tag)
                    {
                        return false;
                    }
                }
            }
            if let Some(required) = node.get("required").and_then(Value::as_array)
                && !required.iter().filter_map(Value::as_str).all(|key| map.contains_key(key))
            {
                return false;
            }
            if node.get("additionalProperties") == Some(&Value::Bool(false))
                && !map.keys().all(|key| properties.is_some_and(|properties| properties.contains_key(key)))
            {
                return false;
            }
        }
        true
    }
}

/// `Some(signed)` for a 64-bit integer schema node.
fn wide_integer(node: &Map<String, Value>) -> Option<bool> {
    let integer = match node.get("type") {
        Some(Value::String(kind)) => kind == "integer",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "integer"),
        _ => false,
    };
    let format = node.get("format").and_then(Value::as_str)?;
    (integer && WIDE_FORMATS.contains(&format)).then(|| !format.starts_with('u'))
}

fn type_allows(types: &Value, value: &Value) -> bool {
    let allows = |kind: &str| match kind {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => false,
    };
    match types {
        Value::String(kind) => allows(kind),
        Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).any(allows),
        _ => true,
    }
}

fn convert_scalar(value: &mut Value, direction: Direction, signed: bool) {
    match direction {
        Direction::ToJs => {
            if let Value::Number(number) = value
                && (number.is_u64() || number.is_i64())
            {
                *value = Value::String(number.to_string());
            }
        }
        Direction::FromJs => {
            if let Value::String(text) = value
                && let Some(number) = parse_integer(text, signed)
            {
                *value = Value::Number(number);
            }
            // Anything else is left for deserialization to reject.
        }
    }
}

/// A canonical unsigned decimal, as the dialect writes 64-bit values.
pub fn parse_u64(text: &str) -> Option<u64> {
    parse_integer(text, false).and_then(|number| number.as_u64())
}

/// Canonical decimal only: no sign on unsigned values, no `+`, no leading
/// zeros, no whitespace, in range.
fn parse_integer(text: &str, signed: bool) -> Option<Number> {
    let digits = if signed { text.strip_prefix('-').unwrap_or(text) } else { text };
    let canonical = !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && !(text.starts_with('-') && digits == "0");
    if !canonical {
        return None;
    }
    if signed {
        text.parse::<i64>().ok().map(Number::from)
    } else {
        text.parse::<u64>().ok().map(Number::from)
    }
}

/// Keywords whose contents are values of the node's type, not schemas.
const VALUE_KEYWORDS: [&str; 4] = ["const", "enum", "examples", "default"];

/// The schema of the dialect: `schema` with every 64-bit integer replaced by a
/// decimal string pattern. Nullability and descriptions are kept, and the
/// values in `default`, `const`, `enum` and `examples` are converted the
/// same way as runtime values (a `default: 0` becomes `"0"`, also inside a
/// structured default), so they stay valid under the rewritten types.
pub fn js_schema(schema: &Value) -> Value {
    let codec = Codec::new(schema.clone());
    let mut schema = schema.clone();
    codec.values_to_js(&mut schema);
    rewrite(&mut schema);
    schema
}

impl Codec {
    fn values_to_js(&self, schema: &mut Value) {
        match schema {
            Value::Object(node) => {
                if VALUE_KEYWORDS.iter().any(|key| node.contains_key(*key)) {
                    let own = Value::Object(node.clone());
                    for key in ["const", "default"] {
                        if let Some(value) = node.get_mut(key) {
                            self.walk(value, &own, Direction::ToJs, 0);
                        }
                    }
                    for key in ["enum", "examples"] {
                        if let Some(Value::Array(values)) = node.get_mut(key) {
                            for value in values {
                                self.walk(value, &own, Direction::ToJs, 0);
                            }
                        }
                    }
                }
                for (key, child) in node.iter_mut() {
                    if !VALUE_KEYWORDS.contains(&key.as_str()) {
                        self.values_to_js(child);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.values_to_js(item)),
            _ => {}
        }
    }
}

fn rewrite(schema: &mut Value) {
    match schema {
        Value::Object(node) => {
            if let Some(signed) = wide_integer(node) {
                let nullable = matches!(node.get("type"), Some(Value::Array(kinds)) if kinds.iter().any(|kind| kind == "null"));
                for key in ["format", "minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf"] {
                    node.remove(key);
                }
                node.insert(
                    "type".into(),
                    if nullable { serde_json::json!(["string", "null"]) } else { Value::String("string".into()) },
                );
                let pattern = if signed { "^(0|-?[1-9][0-9]*)$" } else { "^(0|[1-9][0-9]*)$" };
                node.insert("pattern".into(), Value::String(pattern.into()));
            }
            for (key, child) in node.iter_mut() {
                if !VALUE_KEYWORDS.contains(&key.as_str()) {
                    rewrite(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(rewrite),
        _ => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Tagged {
        Position { at: u64, small: u32 },
        Offset { delta: i64 },
        Opaque { payload: Value },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    struct Root {
        tagged: Vec<Tagged>,
        cursor: Option<u64>,
        size: usize,
        text: String,
    }

    #[derive(schemars::JsonSchema)]
    #[allow(dead_code)]
    struct Schema {
        root: Root,
    }

    fn codec() -> Codec {
        Codec::new(serde_json::to_value(schemars::schema_for!(Schema)).unwrap())
    }

    const BIG: u64 = (1 << 53) + 1;

    #[test]
    fn wide_integers_cross_as_exact_strings_and_others_do_not() {
        let codec = codec();
        let value = Root {
            tagged: vec![
                Tagged::Position { at: BIG, small: 7 },
                Tagged::Offset { delta: -(1 << 60) },
                Tagged::Opaque { payload: json!({"n": BIG, "nested": [BIG]}) },
            ],
            cursor: Some(u64::MAX),
            size: 3,
            text: "9007199254740993".into(),
        };
        let js: Value = serde_json::from_str(&codec.to_js("root", &value).unwrap()).unwrap();
        assert_eq!(js["tagged"][0], json!({"kind": "position", "at": "9007199254740993", "small": 7}));
        assert_eq!(js["tagged"][1]["delta"], json!("-1152921504606846976"));
        // Opaque payloads keep their JSON types: their schema doesn't type them.
        assert_eq!(js["tagged"][2]["payload"], json!({"n": BIG, "nested": [BIG]}));
        assert_eq!(js["cursor"], json!("18446744073709551615"));
        assert_eq!(js["size"], json!("3"));
        // The double JavaScript would have parsed differs from the string.
        assert_ne!(BIG as f64 as u64, BIG);
        let back: Root = codec.from_js("root", &js.to_string()).unwrap();
        assert_eq!(back, value);
    }

    #[test]
    fn input_accepts_numbers_or_canonical_strings_and_rejects_the_rest() {
        let codec = codec();
        let numbers = json!({"tagged": [{"kind": "position", "at": 5, "small": 1}], "cursor": null, "size": 0, "text": ""});
        let parsed: Root = codec.from_js("root", &numbers.to_string()).unwrap();
        assert_eq!(parsed.tagged, vec![Tagged::Position { at: 5, small: 1 }]);
        assert_eq!(parsed.cursor, None);
        for bad in ["01", "+1", " 1", "1.0", "-1", "18446744073709551616", "", "0x10"] {
            let text = json!({"tagged": [], "cursor": bad, "size": "0", "text": ""}).to_string();
            assert!(codec.from_js::<Root>("root", &text).is_err(), "{bad:?} must be rejected");
        }
        // A string field that looks like a number stays a string.
        let text = json!({"tagged": [], "cursor": "0", "size": "0", "text": "12"}).to_string();
        assert_eq!(codec.from_js::<Root>("root", &text).unwrap().text, "12");
        // A small integer field given as a string is not converted.
        let text = json!({"tagged": [{"kind": "position", "at": "1", "small": "1"}], "cursor": null, "size": "0", "text": ""}).to_string();
        assert!(codec.from_js::<Root>("root", &text).is_err());
    }

    #[test]
    fn signed_parsing_is_canonical() {
        assert_eq!(parse_integer("-9223372036854775808", true), Some(Number::from(i64::MIN)));
        assert_eq!(parse_integer("-0", true), None);
        assert_eq!(parse_integer("-01", true), None);
        assert_eq!(parse_integer("9223372036854775808", true), None);
    }

    #[test]
    fn the_schema_says_string_exactly_where_values_are_strings() {
        let codec = codec();
        let schema = js_schema(codec.root());
        let text = schema.to_string();
        assert!(!text.contains("\"uint64\"") && !text.contains("\"int64\"") && !text.contains("\"uint\""), "{text}");
        assert!(text.contains("\"uint32\""), "small integers stay numbers");
        let defs = &schema["$defs"];
        let position = defs["Tagged"]["oneOf"].as_array().unwrap().iter().find(|branch| branch["properties"]["kind"]["const"] == "position").unwrap();
        assert_eq!(position["properties"]["at"], json!({"type": "string", "pattern": "^(0|[1-9][0-9]*)$"}));
        assert_eq!(schema["$defs"]["Root"]["properties"]["cursor"]["type"], json!(["string", "null"]));
    }

    #[derive(Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
    struct Inner {
        at: u64,
        small: u32,
    }

    #[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
    struct WithDefaults {
        #[serde(default)]
        count: u64,
        #[serde(default)]
        inner: Inner,
    }

    #[derive(schemars::JsonSchema)]
    #[allow(dead_code)]
    struct DefaultsRoot {
        value: WithDefaults,
    }

    #[test]
    fn schema_defaults_follow_the_dialect() {
        let native = serde_json::to_value(schemars::schema_for!(DefaultsRoot)).unwrap();
        let properties = &native["$defs"]["WithDefaults"]["properties"];
        assert_eq!(properties["count"]["default"], json!(0), "control: schemars writes a numeric default");
        let schema = js_schema(&native);
        let properties = &schema["$defs"]["WithDefaults"]["properties"];
        assert_eq!(properties["count"]["default"], json!("0"));
        assert_eq!(properties["inner"]["default"], json!({"at": "0", "small": 0}), "structured defaults too");
    }
}
