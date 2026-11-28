//! Shared request decoding primitives. Nested unknown fields are not discarded.

use super::invalid;
use crate::canonical::*;
use bytes::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;

pub(crate) type Object = BTreeMap<String, RawJson>;
pub(crate) fn object(raw: &RawJson) -> Result<Object, GatewayError> {
    decode(raw.get().as_bytes())
}
pub(crate) fn decode(body: &[u8]) -> Result<Object, GatewayError> {
    struct UniqueObject;
    impl<'de> serde::de::Visitor<'de> for UniqueObject {
        type Value = Object;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object without duplicate fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut result = Object::new();
            while let Some(key) = map.next_key::<String>()? {
                if result.contains_key(&key) {
                    return Err(serde::de::Error::custom("duplicate request field"));
                }
                result.insert(key, map.next_value()?);
            }
            Ok(result)
        }
    }
    let mut decoder = serde_json::Deserializer::from_slice(body);
    let result =
        serde::Deserializer::deserialize_map(&mut decoder, UniqueObject).map_err(|_| invalid())?;
    decoder.end().map_err(|_| invalid())?;
    Ok(result)
}
pub(crate) fn take<T: DeserializeOwned>(
    map: &mut Object,
    key: &str,
) -> Result<Option<T>, GatewayError> {
    map.remove(key)
        .map(|v| v.parse().map_err(|_| invalid()))
        .transpose()
}
pub(crate) fn required<T: DeserializeOwned>(
    map: &mut Object,
    key: &str,
) -> Result<T, GatewayError> {
    take(map, key)?.ok_or_else(invalid)
}
pub(crate) fn put<T: Serialize + ?Sized>(
    map: &mut Object,
    key: &str,
    value: &T,
) -> Result<(), GatewayError> {
    map.insert(
        key.to_owned(),
        RawJson::from_value(value).map_err(|_| GatewayError::Internal)?,
    );
    Ok(())
}
pub(crate) fn optional<T: Serialize>(
    map: &mut Object,
    key: &str,
    value: &Option<T>,
) -> Result<(), GatewayError> {
    if let Some(value) = value {
        put(map, key, value)?;
    }
    Ok(())
}
pub(crate) fn encode(map: &Object) -> Result<Bytes, GatewayError> {
    serde_json::to_vec(map)
        .map(Bytes::from)
        .map_err(|_| GatewayError::Internal)
}
/// Serialize selected fields in the producer's order, with extensions after
/// them. Raw values remain verbatim; this never reparses schemas or history.
pub(crate) fn encode_ordered(map: &Object, order: &[&str]) -> Result<Bytes, GatewayError> {
    ordered_vec(map, order).map(Bytes::from)
}

fn ordered_vec(map: &Object, order: &[&str]) -> Result<Vec<u8>, GatewayError> {
    use serde::ser::{SerializeMap, Serializer};
    let mut bytes = Vec::new();
    let mut serializer = serde_json::Serializer::new(&mut bytes);
    let mut object = serializer.serialize_map(Some(map.len())).map_err(|_| GatewayError::Internal)?;
    for key in order {
        if let Some(value) = map.get(*key) { object.serialize_entry(key, value).map_err(|_| GatewayError::Internal)?; }
    }
    for (key, value) in map {
        if !order.contains(&key.as_str()) { object.serialize_entry(key, value).map_err(|_| GatewayError::Internal)?; }
    }
    object.end().map_err(|_| GatewayError::Internal)?;
    Ok(bytes)
}

pub(crate) fn raw_ordered(map: &Object, order: &[&str]) -> Result<RawJson, GatewayError> {
    let bytes = ordered_vec(map, order)?;
    RawJson::from_string(String::from_utf8(bytes).map_err(|_| GatewayError::Internal)?)
        .map_err(|_| GatewayError::Internal)
}
pub(crate) fn raw<T: Serialize + ?Sized>(value: &T) -> Result<RawJson, GatewayError> {
    RawJson::from_value(value).map_err(|_| GatewayError::Internal)
}
pub(crate) fn native(protocol: WireProtocol, raw: RawJson) -> ContentPart {
    ContentPart::ProviderNative { protocol, raw }
}
pub(crate) fn text(text: String) -> ContentPart {
    ContentPart::Text { text, cache: None }
}
pub(crate) fn empty(model: String) -> CanonicalRequest {
    CanonicalRequest {
        model,
        system: Vec::new(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: None,
        parallel_tool_calls: None,
        reasoning: None,
        output: OutputConfig::default(),
        cache: CacheHints::default(),
        stream: false,
        metadata: BTreeMap::new(),
        extensions: ProviderExtensions::default(),
    }
}
pub(crate) fn model(map: &mut Object, url_model: Option<&str>) -> Result<String, GatewayError> {
    let body_model: Option<String> = take(map, "model")?;
    let model = body_model.as_deref().or(url_model).ok_or_else(invalid)?;
    if model.is_empty() || url_model.is_some_and(|url| body_model.is_some() && url != model) {
        return Err(invalid());
    }
    Ok(model.to_owned())
}
pub(crate) fn extras(req: &mut CanonicalRequest, protocol: WireProtocol, fields: Object) {
    if !fields.is_empty() {
        req.extensions.bag_mut(protocol).extend(fields);
    }
}
pub(crate) fn base(req: &CanonicalRequest, protocol: WireProtocol) -> Object {
    req.extensions.get(protocol).cloned().unwrap_or_default()
}
pub(crate) fn url_source(value: &str) -> Result<MediaSource, GatewayError> {
    if let Some(data) = value.strip_prefix("data:") {
        let (mime, data) = data.split_once(";base64,").ok_or_else(invalid)?;
        if mime.is_empty() {
            return Err(invalid());
        }
        Ok(MediaSource::Inline {
            media_type: mime.to_owned(),
            data: data.to_owned(),
        })
    } else {
        Ok(MediaSource::Url {
            url: value.parse().map_err(|_| invalid())?,
        })
    }
}
pub(crate) fn source_url(source: &MediaSource) -> Result<String, GatewayError> {
    match source {
        MediaSource::Inline { media_type, data } => Ok(format!("data:{media_type};base64,{data}")),
        MediaSource::Url { url } => Ok(url.as_str().to_owned()),
        _ => Err(super::unsupported(
            "",
            "media source cannot be represented as URL",
        )),
    }
}
