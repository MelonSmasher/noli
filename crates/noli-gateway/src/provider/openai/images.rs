//! Native image endpoints use the same authenticated, non-redirecting transport.
use super::*;
use crate::canonical::{StopReason, StreamEvent, UsageReport};
use crate::images::{ImageOperation, ImageRequest};
use futures::stream;

pub(super) async fn send(
    adapter: &OpenAiAdapter,
    ctx: AttemptCtx,
    request: ImageRequest,
    cancel: CancellationToken,
) -> Result<UpstreamResponse, ProviderError> {
    let operation = match request.operation {
        ImageOperation::Generations => UpstreamOperation::ImageGenerations,
        ImageOperation::Edits => UpstreamOperation::ImageEdits,
    };
    if ctx.operation != operation || ctx.account.record.family != ProviderFamily::OpenAi {
        return Err(ProviderError::Unsupported(
            "image operation mismatch".into(),
        ));
    }
    let caps = adapter
        .capabilities(&ctx.account.record, &ctx.upstream_model)
        .ok_or_else(|| ProviderError::Unsupported("image model".into()))?;
    crate::images::check_provider(
        request.surface(),
        &ctx.account.record,
        &caps,
        &ctx.upstream_model,
    )
    .map_err(protocol_error)?;
    if !image_model(&ctx.upstream_model) {
        return Err(ProviderError::Unsupported("dedicated image model".into()));
    }
    if request.operation == ImageOperation::Edits && !caps.image_in {
        return Err(ProviderError::Unsupported("image edits".into()));
    }
    let (bytes, content_type) = request
        .encode(&ctx.upstream_model)
        .map_err(protocol_error)?;
    let mut headers = authenticated_headers(&ctx.account.headers, &ctx.extra_headers, &ctx.access)?;
    headers.insert(
        "content-type",
        HeaderValue::from_str(&content_type).map_err(|_| wire_error())?,
    );
    headers.insert(
        "accept",
        HeaderValue::from_static(if request.stream() {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    let path = match request.operation {
        ImageOperation::Generations => "images/generations",
        ImageOperation::Edits => "images/edits",
    };
    let response = guarded(
        &cancel,
        ctx.timeouts.first_event_deadline(),
        adapter
            .client(ctx.proxy.as_ref())?
            .post(adapter.endpoint(&ctx.account.record.channel, path)?)
            .headers(headers)
            .body(bytes)
            .send(),
    )
    .await?
    .map_err(transport_error)?;
    let status = response.status().as_u16();
    let mut headers = response.headers().clone();
    if !(200..300).contains(&status) {
        let bytes = collect(response, &cancel, ctx.timeouts.first_event_deadline(), ERROR_LIMIT).await
            .map_err(|error| errors::with_http_status(error, status, crate::canonical::UpstreamPhase::HttpResponse))?;
        return Err(errors::upstream(
            status,
            &headers,
            &bytes,
            crate::auth::lifecycle::now_ms(),
        ));
    }
    if request.response_url() {
        headers.remove(http::header::CONTENT_LENGTH);
    }
    // Image APIs do not have conversation items. Observe their own terminal and
    // usage shapes rather than feeding them to the Responses conversation codec.
    let body = stream::once(async move {
        let mut raw = collect(response, &cancel, ctx.timeouts.body_deadline(), BODY_LIMIT).await?;
        let mut usage = UsageReport::default();
        if request.stream() {
            let text = std::str::from_utf8(&raw).map_err(|_| wire_error())?;
            let mut completed = false;
            let mut converted = request
                .response_url()
                .then(|| Vec::with_capacity(raw.len()));
            for line in text.split_inclusive('\n') {
                let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") else {
                    if let Some(converted) = &mut converted {
                        converted.extend_from_slice(line.as_bytes());
                    }
                    continue;
                };
                if data.trim() == "[DONE]" {
                    if let Some(converted) = &mut converted {
                        converted.extend_from_slice(line.as_bytes());
                    }
                    continue;
                }
                let mut value: Value =
                    serde_json::from_str(data.trim()).map_err(|_| wire_error())?;
                if value.get("error").is_some() || value["type"] == "error" {
                    return Err(ProviderError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(errors::diagnostic(&value, crate::canonical::UpstreamPhase::SseStream, None)) });
                }
                if matches!(
                    value["type"].as_str(),
                    Some("image_generation.completed" | "image_edit.completed")
                ) {
                    completed = true;
                    if request.response_url() {
                        convert_urls(&mut value)?;
                    }
                }
                if let Some(value) = value.get("usage") {
                    usage = crate::protocol::response::usage(
                        WireProtocol::OpenAiResponses,
                        value,
                        usage,
                    );
                }
                if let Some(converted) = &mut converted {
                    if matches!(
                        value["type"].as_str(),
                        Some("image_generation.completed" | "image_edit.completed")
                    ) {
                        converted.extend_from_slice(b"data: ");
                        serde_json::to_writer(&mut *converted, &value).map_err(|_| wire_error())?;
                        if line.ends_with("\r\n") {
                            converted.extend_from_slice(b"\r\n");
                        } else if line.ends_with('\n') {
                            converted.push(b'\n');
                        }
                    } else {
                        converted.extend_from_slice(line.as_bytes());
                    }
                }
            }
            if !completed {
                return Err(errors::termination(crate::canonical::UpstreamPhase::Decode));
            }
            if let Some(converted) = converted {
                raw = converted.into();
            }
        } else {
            let mut value: Value = serde_json::from_slice(&raw).map_err(|_| wire_error())?;
            if value.get("error").is_some_and(|error| !error.is_null()) {
                return Err(ProviderError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(errors::diagnostic(&value, crate::canonical::UpstreamPhase::HttpResponse, None)) });
            }
            if value.get("error").is_some()
                || !value["data"].as_array().is_some_and(|a| !a.is_empty())
            {
                return Err(wire_error());
            }
            usage = crate::protocol::response::usage(
                WireProtocol::OpenAiResponses,
                &value["usage"],
                usage,
            );
            if request.response_url() {
                convert_urls(&mut value)?;
                raw = serde_json::to_vec(&value).map_err(|_| wire_error())?.into();
            }
        }
        Ok(UpstreamChunk {
            raw,
            events: smallvec::smallvec![
                StreamEvent::Usage(usage),
                StreamEvent::Stop(StopReason::EndTurn)
            ],
        })
    })
    .boxed();
    Ok(UpstreamResponse {
        status,
        headers,
        body,
    })
}

fn convert_urls(value: &mut Value) -> Result<(), ProviderError> {
    let format = value["output_format"].as_str().unwrap_or("png");
    let mime = match format {
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err(wire_error()),
    };
    if let Some(items) = value.get_mut("data").and_then(Value::as_array_mut) {
        for item in items {
            convert_url(item, mime)?;
        }
    } else {
        convert_url(value, mime)?;
    }
    Ok(())
}
fn convert_url(value: &mut Value, mime: &str) -> Result<(), ProviderError> {
    let encoded = value
        .get("b64_json")
        .and_then(Value::as_str)
        .ok_or_else(wire_error)?;
    let url = format!("data:{mime};base64,{encoded}");
    let item = value.as_object_mut().ok_or_else(wire_error)?;
    item.remove("b64_json");
    item.insert("url".into(), url.into());
    Ok(())
}
