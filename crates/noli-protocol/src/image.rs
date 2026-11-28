//! Shared prompt validation before persistence or native delivery.

use crate::{ImageAttachment, MAX_IMAGE_BYTES, MAX_PROMPT_BYTES, MAX_PROMPT_IMAGES};

/// Validates canonical base64 and image signatures without allocating decoded
/// copies. The original encoded bytes are preserved for native delivery.
pub fn validate_prompt(text: &str, images: &[ImageAttachment]) -> Result<(), String> {
    if text.trim().is_empty() && images.is_empty() {
        return Err("Enter a prompt or attach a picture.".into());
    }
    if images.len() > MAX_PROMPT_IMAGES {
        return Err(format!("Attach at most {MAX_PROMPT_IMAGES} pictures."));
    }
    let mut bytes = text.len();
    for image in images {
        if image.name.trim().is_empty() || image.name.len() > 1024 {
            return Err("Picture names must contain 1 to 1024 bytes.".into());
        }
        if !matches!(image.mime_type.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
            return Err(format!("Unsupported picture type: {}. Use PNG, JPEG, WebP or GIF.", image.mime_type));
        }
        if image.data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
            return Err("Each picture must be at most 5 MiB.".into());
        }
        let (size, header) = base64_header(image.data.as_bytes())
            .ok_or_else(|| "Picture data must be nonempty canonical base64 without a data URL prefix.".to_owned())?;
        if size > MAX_IMAGE_BYTES {
            return Err("Each picture must be at most 5 MiB.".into());
        }
        let valid = match image.mime_type.as_str() {
            "image/png" => size >= 24 && header[..8] == *b"\x89PNG\r\n\x1a\n",
            "image/jpeg" => size >= 4 && header[..3] == [0xff, 0xd8, 0xff],
            "image/webp" => size >= 12 && header[..4] == *b"RIFF" && header[8..12] == *b"WEBP",
            "image/gif" => size >= 13 && matches!(&header[..6], b"GIF87a" | b"GIF89a"),
            _ => false,
        };
        if !valid {
            return Err("Picture bytes do not match their declared image type.".into());
        }
        bytes = bytes.saturating_add(image.data.len()).saturating_add(image.name.len()).saturating_add(image.mime_type.len());
    }
    let mut encoded = ByteCount(0);
    serde_json::to_writer(&mut encoded, &(text, images))
        .map_err(|error| format!("Could not encode prompt: {error}"))?;
    if bytes > MAX_PROMPT_BYTES || encoded.0 > MAX_PROMPT_BYTES {
        return Err("Prompt text and encoded pictures must total at most 30 MiB.".into());
    }
    Ok(())
}
#[derive(Debug)]
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}


fn sextet(byte: u8) -> Option<u32> {
    Some(u32::from(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    }))
}

fn base64_header(input: &[u8]) -> Option<(usize, [u8; 12])> {
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return None;
    }
    let mut header = [0; 12];
    let mut size = 0;
    let count = input.len() / 4;
    for (index, quad) in input.as_chunks::<4>().0.iter().enumerate() {
        let pad = if index + 1 == count { quad.iter().rev().take_while(|&&c| c == b'=').count() } else { 0 };
        if pad > 2 { return None; }
        let mut value = 0u32;
        for &byte in &quad[..4 - pad] { value = (value << 6) | sextet(byte)?; }
        if (pad == 1 && value & 3 != 0) || (pad == 2 && value & 15 != 0) { return None; }
        value >>= match pad { 1 => 2, 2 => 4, _ => 0 };
        let decoded = value.to_be_bytes();
        let n = 3 - pad;
        for &byte in &decoded[4 - n..] {
            if size < header.len() { header[size] = byte; }
            size += 1;
        }
    }
    Some((size, header))
}
