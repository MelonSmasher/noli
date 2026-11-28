//! Typed CPA payload policies. Phases: default, default-raw, override,
//! override-raw, filter. Defaults inspect original input and first write wins.
use crate::canonical::{GatewayError, RawJson, WireProtocol};
use crate::protocol::invalid;
use bytes::Bytes;
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PathSegment {
    Key(String),
    Index(usize),
    Query {
        field: String,
        equals: String,
        all: bool,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JsonPath(pub Vec<PathSegment>);
impl JsonPath {
    /// Parse the CPA dotted/query subset into validated typed segments.
    /// Unsupported operators are errors, never silently ignored rules.
    pub fn parse(path: &str) -> Result<Self, GatewayError> {
        let mut pieces = Vec::new();
        let mut start = 0;
        let mut depth = 0;
        let mut quoted = false;
        let mut escaped = false;
        for (i, c) in path.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' {
                escaped = true;
                continue;
            }
            if c == '"' {
                quoted = !quoted;
            }
            if !quoted {
                if c == '(' {
                    depth += 1;
                }
                if c == ')' {
                    depth -= 1;
                    if depth < 0 {
                        return Err(invalid());
                    }
                }
                if c == '.' && depth == 0 {
                    pieces.push(&path[start..i]);
                    start = i + 1;
                }
            }
        }
        if depth != 0 || quoted || escaped {
            return Err(invalid());
        }
        pieces.push(&path[start..]);
        let mut segments = Vec::new();
        for piece in pieces {
            if piece.is_empty() {
                return Err(invalid());
            }
            if let Some(query) = piece.strip_prefix("#(") {
                let (all, query) = if let Some(q) = query.strip_suffix(")#") {
                    (true, q)
                } else if let Some(q) = query.strip_suffix(')') {
                    (false, q)
                } else {
                    return Err(invalid());
                };
                let (field, value) = query.split_once("==").ok_or_else(invalid)?;
                if field.is_empty() || field.contains(['#', '(', ')']) {
                    return Err(invalid());
                }
                let expected: Value = serde_json::from_str(value).map_err(|_| invalid())?;
                segments.push(PathSegment::Query {
                    field: field.into(),
                    equals: expected.to_string(),
                    all,
                });
            } else if piece.bytes().all(|b| b.is_ascii_digit()) {
                let index = piece.parse().map_err(|_| invalid())?;
                if index > 1_000_000 {
                    return Err(invalid());
                }
                segments.push(PathSegment::Index(index));
            } else {
                let mut key = String::new();
                let mut chars = piece.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        key.push(chars.next().ok_or_else(invalid)?);
                    } else if matches!(c, '#' | '(' | ')' | '*' | '?' | '|' | '@') {
                        return Err(invalid());
                    } else {
                        key.push(c);
                    }
                }
                segments.push(PathSegment::Key(key));
            }
        }
        Ok(Self(segments))
    }
    fn resolve(&self, value: &Value) -> Vec<Vec<PathSegment>> {
        fn walk(
            segments: &[PathSegment],
            value: Option<&Value>,
            path: &mut Vec<PathSegment>,
            out: &mut Vec<Vec<PathSegment>>,
        ) {
            let Some((first, rest)) = segments.split_first() else {
                out.push(path.clone());
                return;
            };
            match first {
                PathSegment::Key(key) => {
                    path.push(first.clone());
                    walk(rest, value.and_then(|v| v.get(key)), path, out);
                    path.pop();
                }
                PathSegment::Index(index) => {
                    path.push(first.clone());
                    walk(rest, value.and_then(|v| v.get(*index)), path, out);
                    path.pop();
                }
                PathSegment::Query { field, equals, all } => {
                    if let Some(array) = value.and_then(Value::as_array) {
                        for (index, item) in array.iter().enumerate() {
                            let expected = serde_json::from_str::<Value>(equals).ok();
                            let actual = field.split('.').try_fold(item, |v, k| v.get(k));
                            if actual == expected.as_ref() {
                                path.push(PathSegment::Index(index));
                                walk(rest, Some(item), path, out);
                                path.pop();
                                if !all {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut paths = Vec::new();
        walk(&self.0, Some(value), &mut Vec::new(), &mut paths);
        paths
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Condition {
    Equals(JsonPath, Value),
    NotEquals(JsonPath, Value),
    Exists(JsonPath),
    Missing(JsonPath),
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Selector {
    pub model: String,
    pub protocol: Option<WireProtocol>,
    pub from_protocol: Option<WireProtocol>,
    pub headers: BTreeMap<String, String>,
    pub conditions: Vec<Condition>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AssignmentValue {
    Json(Value),
    Raw(RawJson),
}
impl AssignmentValue {
    fn value(&self) -> Result<Value, GatewayError> {
        match self {
            Self::Json(v) => Ok(v.clone()),
            Self::Raw(v) => v.parse().map_err(|_| invalid()),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub path: JsonPath,
    pub value: AssignmentValue,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SetRule {
    pub selectors: Vec<Selector>,
    pub params: Vec<Assignment>,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FilterRule {
    pub selectors: Vec<Selector>,
    pub paths: Vec<JsonPath>,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PayloadRules {
    pub default: Vec<SetRule>,
    pub default_raw: Vec<SetRule>,
    pub override_values: Vec<SetRule>,
    pub override_raw: Vec<SetRule>,
    pub filter: Vec<FilterRule>,
}
#[derive(Debug, Clone, Copy)]
pub struct RuleContext<'a> {
    pub model: &'a str,
    pub requested_model: &'a str,
    pub source: WireProtocol,
    pub target: WireProtocol,
    pub headers: &'a HeaderMap,
}
fn wildcard(pattern: &str, text: &str) -> bool {
    let (mut p, mut t, mut star, mut saved) = (0, 0, None, 0);
    let pbytes = pattern.as_bytes();
    let bytes = text.as_bytes();
    while t < bytes.len() {
        if p < pbytes.len() && pbytes[p] == bytes[t] {
            p += 1;
            t += 1;
        } else if p < pbytes.len() && pbytes[p] == b'*' {
            star = Some(p);
            p += 1;
            saved = t;
        } else if let Some(s) = star {
            p = s + 1;
            saved += 1;
            t = saved;
        } else {
            return false;
        }
    }
    while p < pbytes.len() && pbytes[p] == b'*' {
        p += 1;
    }
    p == pbytes.len()
}
fn get<'a>(value: &'a Value, path: &[PathSegment]) -> Option<&'a Value> {
    path.iter().try_fold(value, |v, s| match s {
        PathSegment::Key(k) => v.get(k),
        PathSegment::Index(i) => v.get(*i),
        PathSegment::Query { .. } => None,
    })
}
impl Selector {
    fn matches(&self, ctx: RuleContext<'_>, value: &Value) -> bool {
        if !wildcard(&self.model, ctx.model) && !wildcard(&self.model, ctx.requested_model) {
            return false;
        }
        if self.protocol.is_some_and(|p| p != ctx.target)
            || self.from_protocol.is_some_and(|p| p != ctx.source)
        {
            return false;
        }
        if !self.headers.iter().all(|(name, pattern)| {
            ctx.headers
                .get_all(name)
                .iter()
                .any(|v| v.to_str().is_ok_and(|s| wildcard(pattern, s)))
        }) {
            return false;
        }
        self.conditions.iter().all(|condition| {
            let (path, expected) = match condition {
                Condition::Equals(p, v) | Condition::NotEquals(p, v) => (p, Some(v)),
                Condition::Exists(p) | Condition::Missing(p) => (p, None),
            };
            let values: Vec<_> = path
                .resolve(value)
                .iter()
                .filter_map(|p| get(value, p))
                .collect();
            match condition {
                Condition::Equals(..) => values.iter().any(|v| Some(*v) == expected),
                Condition::NotEquals(..) => values.iter().all(|v| Some(*v) != expected),
                Condition::Exists(..) => values.iter().any(|v| !v.is_null()),
                Condition::Missing(..) => values.iter().all(|v| v.is_null()),
            }
        })
    }
}
fn set(value: &mut Value, path: &[PathSegment], replacement: Value) -> Result<(), GatewayError> {
    let Some((segment, rest)) = path.split_first() else {
        *value = replacement;
        return Ok(());
    };
    match segment {
        PathSegment::Key(key) => {
            if value.is_null() {
                *value = Value::Object(Default::default());
            }
            let object = value.as_object_mut().ok_or_else(invalid)?;
            set(object.entry(key).or_insert(Value::Null), rest, replacement)
        }
        PathSegment::Index(index) => {
            if value.is_null() {
                *value = Value::Array(Vec::new());
            }
            let array = value.as_array_mut().ok_or_else(invalid)?;
            if *index > array.len() {
                return Err(invalid());
            }
            if *index == array.len() {
                array.push(Value::Null);
            }
            set(&mut array[*index], rest, replacement)
        }
        PathSegment::Query { .. } => Err(invalid()),
    }
}
fn remove(value: &mut Value, path: &[PathSegment]) {
    let Some((segment, rest)) = path.split_first() else {
        return;
    };
    match segment {
        PathSegment::Key(key) => {
            if let Some(object) = value.as_object_mut() {
                if rest.is_empty() {
                    object.remove(key);
                } else if let Some(child) = object.get_mut(key) {
                    remove(child, rest);
                }
            }
        }
        PathSegment::Index(index) => {
            if let Some(array) = value.as_array_mut()
                && *index < array.len()
            {
                if rest.is_empty() {
                    array.remove(*index);
                } else {
                    remove(&mut array[*index], rest);
                }
            }
        }
        PathSegment::Query { .. } => {}
    }
}
impl PayloadRules {
    /// Apply after translation. `original` is the original target-shaped payload
    /// used for default-presence checks (or None to use `payload`).
    pub fn apply(
        &self,
        ctx: RuleContext<'_>,
        payload: Bytes,
        original: Option<&[u8]>,
    ) -> Result<Bytes, GatewayError> {
        if self.default.is_empty()
            && self.default_raw.is_empty()
            && self.override_values.is_empty()
            && self.override_raw.is_empty()
            && self.filter.is_empty()
        {
            return Ok(payload);
        }
        let mut value: Value = serde_json::from_slice(&payload).map_err(|_| invalid())?;
        let source: Value =
            serde_json::from_slice(original.unwrap_or(&payload)).map_err(|_| invalid())?;
        let mut defaults = BTreeSet::new();
        let mut raw_payload = RawJson::from_string(
            std::str::from_utf8(&payload)
                .map_err(|_| invalid())?
                .to_owned(),
        )
        .map_err(|_| invalid())?;
        for (default, rules) in [
            (true, &self.default),
            (true, &self.default_raw),
            (false, &self.override_values),
            (false, &self.override_raw),
        ] {
            for rule in rules {
                if !rule.selectors.iter().any(|s| s.matches(ctx, &value)) {
                    continue;
                }
                for assignment in &rule.params {
                    for path in assignment.path.resolve(&value) {
                        if default
                            && (get(&source, &path).is_some() || !defaults.insert(path.clone()))
                        {
                            continue;
                        }
                        set(&mut value, &path, assignment.value.value()?)?;
                        let replacement = match &assignment.value {
                            AssignmentValue::Raw(raw) => raw.clone(),
                            AssignmentValue::Json(value) => {
                                RawJson::from_value(value).map_err(|_| GatewayError::Internal)?
                            }
                        };
                        raw_payload = mutate_raw(raw_payload, &path, Some(replacement))?;
                    }
                }
            }
        }
        for rule in &self.filter {
            if rule.selectors.iter().any(|s| s.matches(ctx, &value)) {
                for path in &rule.paths {
                    for resolved in path.resolve(&value).into_iter().rev() {
                        if get(&value, &resolved).is_none() {
                            continue;
                        }
                        remove(&mut value, &resolved);
                        raw_payload = mutate_raw(raw_payload, &resolved, None)?;
                    }
                }
            }
        }
        if raw_payload.get().as_bytes() == payload.as_ref() {
            Ok(payload)
        } else {
            Ok(Bytes::from(raw_payload.get().to_owned()))
        }
    }
}

// Rebuild only objects/arrays on the edited path. Untouched child values and
// raw-rule replacements remain RawJson, retaining number spelling and schema
// bytes rather than round-tripping the entire payload through Value.
fn mutate_raw(
    value: RawJson,
    path: &[PathSegment],
    replacement: Option<RawJson>,
) -> Result<RawJson, GatewayError> {
    let Some((segment, rest)) = path.split_first() else {
        return replacement.ok_or_else(invalid);
    };
    match segment {
        PathSegment::Key(key) => {
            let mut object: BTreeMap<String, RawJson> = if value.get() == "null" {
                BTreeMap::new()
            } else {
                value.parse().map_err(|_| invalid())?
            };
            if rest.is_empty() {
                if let Some(value) = replacement {
                    object.insert(key.clone(), value);
                } else {
                    object.remove(key);
                }
            } else {
                let child = object
                    .remove(key)
                    .unwrap_or(RawJson::from_string("null".into()).map_err(|_| invalid())?);
                object.insert(key.clone(), mutate_raw(child, rest, replacement)?);
            }
            RawJson::from_value(&object).map_err(|_| GatewayError::Internal)
        }
        PathSegment::Index(index) => {
            let mut array: Vec<RawJson> = if value.get() == "null" {
                Vec::new()
            } else {
                value.parse().map_err(|_| invalid())?
            };
            if *index > array.len() {
                return Err(invalid());
            }
            if rest.is_empty() {
                if let Some(value) = replacement {
                    if *index == array.len() {
                        array.push(value);
                    } else {
                        array[*index] = value;
                    }
                } else if *index < array.len() {
                    array.remove(*index);
                }
            } else {
                if *index == array.len() {
                    array.push(RawJson::from_string("null".into()).map_err(|_| invalid())?);
                }
                array[*index] = mutate_raw(array[*index].clone(), rest, replacement)?;
            }
            RawJson::from_value(&array).map_err(|_| GatewayError::Internal)
        }
        PathSegment::Query { .. } => Err(invalid()),
    }
}
