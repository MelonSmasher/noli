//! Image surfaces share the normal executor, account admission and usage ledger.
mod media;
mod output;
mod request;

pub use media::{MediaLimits, MediaStore, StoredImage};
pub use output::ImageProcessor;
pub(crate) use output::gemini_response;
pub use request::{ImageOperation, ImageRequest};

use crate::accounts::AccountRecord;
use crate::canonical::{CanonicalRequest, ErrorClass, GatewayError, WireProtocol};
use crate::provider::{Channel, ModelCapabilities, ProviderFamily};
use serde::{Deserialize, Serialize};

/// CPA's four image-generation modes, represented as a typed unified policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageMode {
    #[default]
    Enabled,
    Disabled,
    EndpointsOnly,
    Passthrough,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSurface {
    Generations,
    Edits,
    Chat,
    Responses,
    Gemini,
}

/// Never silently strip a client tool. A disabled requested surface returns 404.
pub fn check_surface(mode: ImageMode, surface: ImageSurface) -> Result<(), GatewayError> {
    if mode == ImageMode::Disabled
        || (mode == ImageMode::EndpointsOnly
            && !matches!(surface, ImageSurface::Generations | ImageSurface::Edits))
    {
        return Err(GatewayError::Upstream { class: ErrorClass::Unsupported,
        status: 404,
        retry_after_ms: None, diagnostic: None });
    }
    Ok(())
}

pub fn tool_surface(
    protocol: WireProtocol,
    request: &CanonicalRequest,
) -> Result<Option<ImageSurface>, GatewayError> {
    if !crate::translate::matrix::needs(request)?.image_out {
        return Ok(None);
    }
    Ok(Some(match protocol {
        WireProtocol::OpenAiChat => ImageSurface::Chat,
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => ImageSurface::Responses,
        WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions => ImageSurface::Gemini,
        _ => {
            return Err(crate::protocol::unsupported(
                &request.model,
                "image generation surface",
            ));
        }
    }))
}

/// Apply after catalog resolution, before credentials/admission/network dispatch.
pub fn check_provider(
    surface: ImageSurface,
    account: &AccountRecord,
    capabilities: &ModelCapabilities,
    model: &str,
) -> Result<(), GatewayError> {
    let supported = match account.family {
        ProviderFamily::OpenAi => {
            matches!(account.channel, Channel::ApiKey { .. } | Channel::Subscription)
                && !matches!(surface, ImageSurface::Gemini)
                && (surface != ImageSurface::Chat || matches!(account.channel, Channel::ApiKey { .. }))
        }
        ProviderFamily::Gemini => {
            matches!(
                surface,
                ImageSurface::Generations | ImageSurface::Edits | ImageSurface::Gemini
            ) && matches!(
                account.channel,
                Channel::ApiKey { .. }
                    | Channel::Vertex { .. }
            )
        }
        _ => false,
    };
    if !supported || !capabilities.image_out {
        return Err(crate::protocol::unsupported(
            model,
            "image output on this provider surface",
        ));
    }
    Ok(())
}
