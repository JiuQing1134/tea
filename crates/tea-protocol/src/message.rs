use crate::usage::Usage;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Maximum raw image size accepted as a chat attachment (20 MiB).
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// Maximum number of images attached to one prompt.
pub const MAX_IMAGES_PER_PROMPT: usize = 9;
/// Maximum base64 payload sent for one uploaded image (5 MiB). Larger images
/// are downscaled/re-encoded before upload, mirroring Claude Code's client.
pub const MAX_IMAGE_UPLOAD_BASE64_BYTES: usize = 5 * 1024 * 1024;
/// Maximum edge length sent to the model API (pixels).
pub const MAX_IMAGE_UPLOAD_EDGE: u32 = 8000;
/// Decoded-pixel safety cap before resizing (avoids decompression bombs).
const MAX_IMAGE_DECODE_PIXELS: u64 = 40_000_000;
const MAX_IMAGE_RESIZE_STEPS: u32 = 14;
/// Maximum total raw size of all images attached to one prompt (40 MiB). Keeps
/// base64-expanded requests bounded (~54 MiB) even when many large images are
/// attached, and applies at every entry point (protocol, RPC, session replay).
pub const MAX_TOTAL_IMAGE_BYTES: usize = 40 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// Thinking that only the provider can read. It wants it back unchanged.
    RedactedReasoning {
        data: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: serde_json::Value,
    },
    ToolResult {
        call_id: String,
        content: Vec<Block>,
        #[serde(default)]
        is_error: bool,
    },
    /// Inline image attached to a user message. `data` is standard base64 of the
    /// raw image bytes (PNG/JPEG/GIF/WebP); `media_type` is the MIME type.
    Image {
        media_type: String,
        data: String,
    },
}

impl Block {
    pub fn text(s: impl Into<String>) -> Self {
        Block::Text { text: s.into() }
    }
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Block::Text { text } => Some(text),
            _ => None,
        }
    }
    /// Build an image block by reading `path` from disk, validating its real
    /// format (PNG/JPEG/GIF/WebP), resizing/re-encoding it when it exceeds the
    /// upload limits, and base64-encoding the upload bytes.
    pub fn image_from_file(path: &Path) -> Result<Block, String> {
        let bytes = read_image_input(path)?;
        let (format, mime, width, height) = sniff_image(path, &bytes)?;
        let (media_type, upload) = prepare_image_for_upload(bytes, format, mime, width, height, MAX_IMAGE_UPLOAD_BASE64_BYTES, MAX_IMAGE_UPLOAD_EDGE)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Block::Image { media_type, data: base64_encode(&upload) })
    }
}

/// Validate an image attachment's real format and dimensions without
/// uploading it. Returns `(media_type, width, height)`.
pub fn probe_image_file(path: &Path) -> Result<(String, u32, u32), String> {
    let bytes = read_image_input(path)?;
    let (_, mime, width, height) = sniff_image(path, &bytes)?;
    Ok((mime.to_string(), width, height))
}

fn read_image_input(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() as usize > MAX_IMAGE_BYTES {
        return Err(format!("{}: image is larger than {} MiB", path.display(), MAX_IMAGE_BYTES / (1024 * 1024)));
    }
    if meta.len() == 0 {
        return Err(format!("{}: image is empty", path.display()));
    }
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn upload_mime_for(format: image::ImageFormat) -> Option<&'static str> {
    match format {
        image::ImageFormat::Png => Some("image/png"),
        image::ImageFormat::Jpeg => Some("image/jpeg"),
        image::ImageFormat::Gif => Some("image/gif"),
        image::ImageFormat::WebP => Some("image/webp"),
        _ => None,
    }
}

fn sniff_image(path: &Path, bytes: &[u8]) -> Result<(image::ImageFormat, &'static str, u32, u32), String> {
    let format = image::guess_format(bytes).map_err(|_| format!("{}: not a supported image; convert the image to PNG, JPEG, GIF, or WebP", path.display()))?;
    let mime = upload_mime_for(format).ok_or_else(|| format!("{}: unsupported image format; convert the image to PNG, JPEG, GIF, or WebP", path.display()))?;
    let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let (width, height) = reader
        .into_dimensions()
        .map_err(|e| format!("{}: image could not be decoded ({e}); re-save it as an RGB PNG or JPEG and try again", path.display()))?;
    if width == 0 || height == 0 {
        return Err(format!("{}: image has zero dimensions", path.display()));
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_DECODE_PIXELS {
        return Err(format!("{}: image dimensions {width}x{height} are too large; resize the image before attaching it", path.display()));
    }
    Ok((format, mime, width, height))
}

fn base64_encoded_len(raw_len: usize) -> usize {
    raw_len.div_ceil(3).saturating_mul(4)
}

/// Return the bytes/media type to upload. In-limit images pass through byte-for-byte;
/// oversized images are decoded, downscaled to `max_edge`, and re-encoded as
/// lossless WebP (or JPEG when opaque) until the base64 payload fits `max_b64`.
fn prepare_image_for_upload(
    bytes: Vec<u8>,
    format: image::ImageFormat,
    mime: &'static str,
    width: u32,
    height: u32,
    max_b64: usize,
    max_edge: u32,
) -> Result<(String, Vec<u8>), String> {
    if width <= max_edge && height <= max_edge && base64_encoded_len(bytes.len()) <= max_b64 {
        return Ok((mime.to_string(), bytes));
    }
    let img = image::load_from_memory_with_format(&bytes, format)
        .map_err(|e| format!("image could not be decoded ({e}); re-save it as an RGB PNG or JPEG and try again"))?;
    let mut w = width;
    let mut h = height;
    if w > max_edge || h > max_edge {
        let scale = f64::from(max_edge) / f64::from(w.max(h));
        w = ((f64::from(w) * scale).floor() as u32).max(1);
        h = ((f64::from(h) * scale).floor() as u32).max(1);
    }
    for _ in 0..=MAX_IMAGE_RESIZE_STEPS {
        let resized = if (w, h) == (width, height) { img.clone() } else { img.resize_exact(w, h, image::imageops::FilterType::CatmullRom) };
        let mut best: Option<(&'static str, Vec<u8>)> = None;
        let mut consider = |candidate_mime: &'static str, candidate: Vec<u8>| {
            if base64_encoded_len(candidate.len()) <= max_b64 && best.as_ref().is_none_or(|(_, best_bytes)| candidate.len() < best_bytes.len()) {
                best = Some((candidate_mime, candidate));
            }
        };
        if let Ok(out) = encode_webp_lossless(&resized) {
            consider("image/webp", out);
        }
        if !resized.color().has_alpha() {
            if let Ok(out) = encode_jpeg(&resized, 88) {
                consider("image/jpeg", out);
            }
        }
        if let Some((mime, out)) = best {
            return Ok((mime.to_string(), out));
        }
        if w <= 16 && h <= 16 {
            break;
        }
        w = ((f64::from(w) * 0.8).floor() as u32).max(1);
        h = ((f64::from(h) * 0.8).floor() as u32).max(1);
    }
    Err(format!("image is too large to upload even after resizing (limit {} KiB base64); use a smaller image", max_b64 / 1024))
}

fn encode_webp_lossless(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let rgba = img.to_rgba8();
    let mut out = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut out)
        .write_image(rgba.as_raw(), rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder.write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
    Ok(out)
}

fn default_image_media_type() -> String {
    "image/png".to_string()
}

/// Reference to an image attachment saved on disk. Sent over RPC (`prompt`),
/// recorded in events (`turn/started`, `message/user`) and rendered by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRef {
    pub path: String,
    #[serde(default = "default_image_media_type")]
    pub media_type: String,
}

impl ImageRef {
    pub fn new(path: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self { path: path.into(), media_type: media_type.into() }
    }
}

/// Guess the MIME type of an image file from its extension.
pub fn guess_image_media_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

/// Standard base64 (RFC 4648 alphabet, `=` padding) without extra dependencies.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(TABLE[(n >> 6) as usize & 63] as char);
        out.push(TABLE[n as usize & 63] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            out.push(TABLE[(n >> 6) as usize & 63] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Build the user message for a prompt carrying optional image attachments.
/// Text comes first, then one [`Block::Image`] per readable attachment within
/// [`MAX_IMAGES_PER_PROMPT`] and [`MAX_TOTAL_IMAGE_BYTES`]; attachments beyond
/// the limits are skipped and summarized by one omission note. An attachment
/// that cannot be read is replaced by a short text note instead of failing the
/// whole turn.
pub fn user_message_with_images(text: &str, images: &[ImageRef]) -> Message {
    user_message_with_images_limits(text, images, MAX_IMAGES_PER_PROMPT, MAX_TOTAL_IMAGE_BYTES)
}

fn user_message_with_images_limits(text: &str, images: &[ImageRef], max_images: usize, max_total_bytes: usize) -> Message {
    let mut blocks: Vec<Block> = Vec::new();
    if !text.is_empty() || images.is_empty() {
        blocks.push(Block::text(text));
    }
    let mut accepted = 0usize;
    let mut total_bytes = 0usize;
    let mut omitted = 0usize;
    for img in images {
        if accepted >= max_images {
            omitted += 1;
            continue;
        }
        let path = Path::new(&img.path);
        let size = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
        if size > 0 && total_bytes.saturating_add(size) > max_total_bytes {
            omitted += 1;
            continue;
        }
        accepted += 1;
        match Block::image_from_file(path) {
            Ok(b) => {
                total_bytes = total_bytes.saturating_add(size);
                blocks.push(b);
            }
            Err(e) => blocks.push(Block::text(format!("[image unavailable: {e}]"))),
        }
    }
    if omitted > 0 {
        blocks.push(Block::text(format!(
            "[{omitted} image(s) omitted: at most {max_images} images and {} MiB total per prompt]",
            max_total_bytes / (1024 * 1024)
        )));
    }
    Message::user_blocks(blocks)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self { role: Role::System, content: vec![Block::text(text)], usage: None }
    }
    pub fn user(text: impl Into<String>) -> Self {
        Self { role: Role::User, content: vec![Block::text(text)], usage: None }
    }
    pub fn assistant(content: Vec<Block>) -> Self {
        Self { role: Role::Assistant, content, usage: None }
    }
    pub fn user_blocks(content: Vec<Block>) -> Self {
        Self { role: Role::User, content, usage: None }
    }
    /// Concatenate all Text blocks.
    pub fn text(&self) -> String {
        self.content.iter().filter_map(|b| b.as_text()).collect::<Vec<_>>().join("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid 1x1 RGBA PNG used by image tests.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08,
        0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00,
        0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn block_roundtrip() {
        let b = Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: serde_json::json!({"path": "a.txt"}) };
        let s = serde_json::to_string(&b).unwrap();
        let back: Block = serde_json::from_str(&s).unwrap();
        assert_eq!(b, back);
        assert!(s.contains("\"type\":\"tool_call\""));
    }

    #[test]
    fn message_roundtrip() {
        let m = Message::user("hello");
        let s = serde_json::to_string(&m).unwrap();
        let back: Message = serde_json::from_str(&s).unwrap();
        assert_eq!(m, back);
        assert_eq!(back.text(), "hello");
    }

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff, 0x00, 0x80]), "/wCA");
    }

    #[test]
    fn image_block_roundtrip_and_from_file() {
        let dir = std::env::temp_dir().join(format!("tea_proto_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("shot.png");
        std::fs::write(&file, TINY_PNG).unwrap();
        let block = Block::image_from_file(&file).unwrap();
        match &block {
            Block::Image { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, &base64_encode(TINY_PNG));
            }
            other => panic!("expected image block, got {other:?}"),
        }
        // Content validation: fake bytes with a .png extension are rejected,
        // and the real type wins over a misleading extension.
        let fake = dir.join("fake.png");
        std::fs::write(&fake, b"not an image").unwrap();
        assert!(Block::image_from_file(&fake).is_err());
        assert!(probe_image_file(&fake).is_err());
        assert_eq!(probe_image_file(&file).unwrap(), ("image/png".to_string(), 1, 1));
        let s = serde_json::to_string(&block).unwrap();
        let back: Block = serde_json::from_str(&s).unwrap();
        assert_eq!(block, back);
        // jpeg by extension
        let jpg = dir.join("a.JPG");
        std::fs::write(&jpg, b"x").unwrap();
        assert_eq!(guess_image_media_type(&jpg), "image/jpeg");
        // Missing file is an error, not a panic.
        assert!(Block::image_from_file(&dir.join("missing.png")).is_err());
        // Empty file rejected.
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(Block::image_from_file(&empty).is_err());
        // User message with images: text first, then the image block.
        let msg = user_message_with_images("look", &[ImageRef::new(file.to_string_lossy(), "image/png")]);
        assert_eq!(msg.content.len(), 2);
        assert_eq!(msg.text(), "look");
        assert!(matches!(msg.content[1], Block::Image { .. }));
        // Image-only prompt: no empty text block, just the image (and a note for a missing one).
        let msg = user_message_with_images("", &[ImageRef::new(file.to_string_lossy(), "image/png")]);
        assert_eq!(msg.content.len(), 1);
        assert!(matches!(msg.content[0], Block::Image { .. }));
        let msg = user_message_with_images("", &[]);
        assert_eq!(msg.content, vec![Block::text("")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_limits_apply_count_and_total_bytes() {
        let dir = std::env::temp_dir().join(format!("tea_msg_limits_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        std::fs::write(&a, TINY_PNG).unwrap();
        std::fs::write(&b, TINY_PNG).unwrap();
        let refs = vec![ImageRef::new(a.to_string_lossy(), "image/png"), ImageRef::new(b.to_string_lossy(), "image/png")];
        let n = TINY_PNG.len();

        let count_capped = user_message_with_images_limits("look", &refs, 1, 1024);
        assert_eq!(count_capped.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 1);
        assert!(count_capped.text().contains("1 image(s) omitted: at most 1 images"));

        // First image fits in a (n+1)-byte budget; the second would exceed it.
        let byte_capped = user_message_with_images_limits("look", &refs, 8, n + 1);
        assert_eq!(byte_capped.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 1);
        assert!(byte_capped.text().contains("1 image(s) omitted: at most 8 images and 0 MiB total"));

        let both = user_message_with_images_limits("look", &refs, 8, 2 * n);
        assert_eq!(both.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 2);
        assert!(!both.text().contains("omitted"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_image_is_resized_and_reencoded_for_upload() {
        use image::ImageEncoder as _;
        // Noisy 96x96 RGB image: large enough that a tiny base64 budget forces
        // resizing + WebP/JPEG re-encoding.
        let (w, h) = (96u32, 96u32);
        let mut raw = Vec::with_capacity((w * h * 3) as usize);
        let mut x = 0x1234_5678u32;
        for _ in 0..(w * h * 3) {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            raw.push((x >> 24) as u8);
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(&raw, w, h, image::ExtendedColorType::Rgb8).unwrap();
        assert!(png.len() > 1000);
        let (media_type, out) = prepare_image_for_upload(png, image::ImageFormat::Png, "image/png", w, h, 2_000, 48).unwrap();
        assert!(media_type == "image/webp" || media_type == "image/jpeg", "{media_type}");
        assert!(base64_encoded_len(out.len()) <= 2_000, "{} bytes", out.len());
        let decoded = image::load_from_memory(&out).unwrap();
        assert!(decoded.width() <= 48 && decoded.height() <= 48, "{}x{}", decoded.width(), decoded.height());
    }
}
