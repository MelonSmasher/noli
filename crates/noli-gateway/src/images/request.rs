use super::ImageSurface;
use crate::canonical::{CapabilityNeeds, GatewayError};
use bytes::Bytes;
use serde_json::{Map, Value};

pub const INPUT_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOperation {
    Generations,
    Edits,
}

/// Parsed endpoint input. JSON extensions and multipart fields are retained.
/// Debug deliberately excludes prompts and file content.
#[derive(Clone)]
pub struct ImageRequest {
    pub operation: ImageOperation,
    fields: Map<String, Value>,
    files: Vec<ImageFile>,
}
#[derive(Clone)]
struct ImageFile {
    name: String,
    mime: String,
    bytes: Bytes,
}
impl std::fmt::Debug for ImageRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageRequest")
            .field("operation", &self.operation)
            .field("model", &self.model())
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}
impl ImageRequest {
    pub fn from_json(operation: ImageOperation, bytes: &[u8]) -> Result<Self, GatewayError> {
        if bytes.len() > INPUT_LIMIT {
            return Err(too_large());
        }
        let fields: Map<String, Value> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        Self::validated(operation, fields, Vec::new())
    }
    pub async fn parse(
        operation: ImageOperation,
        content_type: &str,
        bytes: Bytes,
    ) -> Result<Self, GatewayError> {
        if bytes.len() > INPUT_LIMIT {
            return Err(too_large());
        }
        if content_type
            .split(';')
            .next()
            .is_some_and(|s| s.trim() == "application/json")
        {
            return Self::from_json(operation, &bytes);
        }
        if operation != ImageOperation::Edits {
            return Err(invalid());
        }
        let boundary = multer::parse_boundary(content_type).map_err(|_| invalid())?;
        let input = futures::stream::once(async { Ok::<_, std::io::Error>(bytes) });
        let mut multipart = multer::Multipart::new(input, boundary);
        let mut fields = Map::new();
        let mut files = Vec::new();
        while let Some(field) = multipart.next_field().await.map_err(|_| invalid())? {
            if fields.len() + files.len() >= 64 {
                return Err(invalid());
            }
            let name = field.name().ok_or_else(invalid)?.to_owned();
            if name.len() > 128
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_[]".contains(&c))
            {
                return Err(invalid());
            }
            if field.file_name().is_some() {
                if !matches!(name.as_str(), "image" | "image[]" | "mask") {
                    return Err(invalid());
                }
                let mime = field
                    .content_type()
                    .map(ToString::to_string)
                    .ok_or_else(invalid)?;
                if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
                    return Err(invalid());
                }
                let bytes = field.bytes().await.map_err(|_| invalid())?;
                if bytes.is_empty()
                    || files.len() >= 17
                    || (name == "mask" && files.iter().any(|f: &ImageFile| f.name == "mask"))
                {
                    return Err(invalid());
                }
                files.push(ImageFile { name, mime, bytes });
            } else {
                let text = field.text().await.map_err(|_| invalid())?;
                let value =
                    if matches!(name.as_str(), "n" | "partial_images" | "output_compression") {
                        Value::Number(text.parse::<u64>().map_err(|_| invalid())?.into())
                    } else if name == "stream" {
                        Value::Bool(text.parse::<bool>().map_err(|_| invalid())?)
                    } else {
                        Value::String(text)
                    };
                if fields.insert(name, value).is_some() {
                    return Err(invalid());
                }
            }
        }
        Self::validated(operation, fields, files)
    }
    fn validated(
        operation: ImageOperation,
        mut fields: Map<String, Value>,
        files: Vec<ImageFile>,
    ) -> Result<Self, GatewayError> {
        fields
            .entry("model")
            .or_insert_with(|| Value::String("gpt-image-1".into()));
        if !fields
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && s.len() <= 256)
            || !fields
                .get("prompt")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            || fields
                .get("n")
                .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=10).contains(&n)))
            || fields.get("stream").is_some_and(|v| !v.is_boolean())
            || fields
                .get("response_format")
                .is_some_and(|v| !matches!(v.as_str(), Some("b64_json" | "url")))
        {
            return Err(invalid());
        }
        if operation == ImageOperation::Edits
            && files.iter().all(|f| f.name == "mask")
            && !fields.contains_key("image")
            && !fields.contains_key("images")
        {
            return Err(invalid());
        }
        Ok(Self {
            operation,
            fields,
            files,
        })
    }
    pub fn model(&self) -> &str {
        self.fields["model"].as_str().unwrap_or_default()
    }
    pub fn stream(&self) -> bool {
        self.fields
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
    pub fn surface(&self) -> ImageSurface {
        match self.operation {
            ImageOperation::Generations => ImageSurface::Generations,
            ImageOperation::Edits => ImageSurface::Edits,
        }
    }
    pub fn needs(&self) -> CapabilityNeeds {
        CapabilityNeeds {
            image_out: true,
            image_in: self.operation == ImageOperation::Edits,
            ..Default::default()
        }
    }
    pub fn response_url(&self) -> bool {
        self.fields.get("response_format").and_then(Value::as_str) == Some("url")
    }
    /// Rebuilds only multipart encoding; every accepted user field is retained.
    pub fn encode(&self, model: &str) -> Result<(Bytes, String), GatewayError> {
        let mut fields = self.fields.clone();
        fields.insert("model".into(), model.into());
        // Request bytes, not unbounded remote URLs; URL clients receive data URLs.
        if model.starts_with("dall-e") {
            fields.insert("response_format".into(), "b64_json".into());
        } else if model.starts_with("gpt-image-") {
            // GPT image endpoints always return base64 and reject this legacy option.
            fields.remove("response_format");
        }
        self.encode_fields(fields)
    }
    /// The accepted request as the client sent it, for forwarding to another machine.
    pub fn original(&self) -> Result<(Bytes, String), GatewayError> {
        self.encode_fields(self.fields.clone())
    }
    fn encode_fields(&self, fields: Map<String, Value>) -> Result<(Bytes, String), GatewayError> {
        if self.files.is_empty() {
            return Ok((
                serde_json::to_vec(&fields).map_err(|_| invalid())?.into(),
                "application/json".into(),
            ));
        }
        let boundary = format!("noli-{}", uuid::Uuid::now_v7());
        let mut bytes = Vec::new();
        for (name, value) in fields {
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            bytes.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{text}\r\n").as_bytes());
        }
        for (index, file) in self.files.iter().enumerate() {
            bytes.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"image-{index}\"\r\nContent-Type: {}\r\n\r\n", file.name, file.mime).as_bytes());
            bytes.extend_from_slice(&file.bytes);
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Ok((
            bytes.into(),
            format!("multipart/form-data; boundary={boundary}"),
        ))
    }
    /// Only exactly representable endpoint options cross to Gemini.
    pub fn gemini(&self, model: &str) -> Result<Bytes, GatewayError> {
        use base64::Engine;
        for (key, value) in &self.fields {
            if !matches!(
                key.as_str(),
                "model" | "prompt" | "image" | "images" | "response_format" | "stream" | "n"
            ) || (key == "n" && value.as_u64() != Some(1))
            {
                return Err(crate::protocol::unsupported(
                    model,
                    format!("Gemini image option {key}"),
                ));
            }
        }
        if self.files.iter().any(|f| f.name == "mask") {
            return Err(crate::protocol::unsupported(model, "Gemini image mask"));
        }
        let mut parts = vec![serde_json::json!({"text":self.fields["prompt"]})];
        for file in &self.files {
            parts.push(serde_json::json!({"inlineData":{"mimeType":file.mime,"data":base64::engine::general_purpose::STANDARD.encode(&file.bytes)}}));
        }
        if let Some(images) = self.fields.get("images") {
            for image in images.as_array().ok_or_else(invalid)? {
                parts.push(gemini_image(image)?);
            }
        }
        if let Some(image) = self.fields.get("image") {
            parts.push(gemini_image(image)?);
        }
        serde_json::to_vec(&serde_json::json!({"contents":[{"role":"user","parts":parts}],"generationConfig":{"responseModalities":["TEXT","IMAGE"]}})).map(Bytes::from).map_err(|_| invalid())
    }
}
fn gemini_image(value: &Value) -> Result<Value, GatewayError> {
    let source = value
        .as_str()
        .or_else(|| value.get("image_url").and_then(Value::as_str))
        .ok_or_else(invalid)?;
    let (mime, data) = source
        .strip_prefix("data:")
        .and_then(|s| s.split_once(";base64,"))
        .ok_or_else(invalid)?;
    if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
        return Err(invalid());
    }
    Ok(serde_json::json!({"inlineData":{"mimeType":mime,"data":data}}))
}
fn invalid() -> GatewayError {
    crate::protocol::invalid()
}
fn too_large() -> GatewayError {
    GatewayError::PayloadTooLarge {
        limit: INPUT_LIMIT as u64,
    }
}
