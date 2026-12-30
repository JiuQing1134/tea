use crate::usage::Usage;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Maximum raw image size accepted as a chat attachment (20 MiB).
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// Maximum number of images attached to one prompt.
pub const MAX_IMAGES_PER_PROMPT: usize = 16;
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
    /// Build an image block by reading `path` from disk and base64-encoding it.
    /// The media type is guessed from the file extension (PNG fallback).
    pub fn image_from_file(path: &Path) -> Result<Block, String> {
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
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Block::Image { media_type: guess_image_media_type(path).to_string(), data: base64_encode(&bytes) })
    }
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
        std::fs::write(&file, b"fakepng").unwrap();
        let block = Block::image_from_file(&file).unwrap();
        match &block {
            Block::Image { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, "ZmFrZXBuZw==");
            }
            other => panic!("expected image block, got {other:?}"),
        }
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
        std::fs::write(&a, b"AAAA").unwrap();
        std::fs::write(&b, b"BBBB").unwrap();
        let refs = vec![ImageRef::new(a.to_string_lossy(), "image/png"), ImageRef::new(b.to_string_lossy(), "image/png")];

        let count_capped = user_message_with_images_limits("look", &refs, 1, 1024);
        assert_eq!(count_capped.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 1);
        assert!(count_capped.text().contains("1 image(s) omitted: at most 1 images"));

        // First 4-byte image fits in a 5-byte budget; the second would exceed it.
        let byte_capped = user_message_with_images_limits("look", &refs, 8, 5);
        assert_eq!(byte_capped.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 1);
        assert!(byte_capped.text().contains("1 image(s) omitted: at most 8 images and 0 MiB total"));

        let both = user_message_with_images_limits("look", &refs, 8, 8);
        assert_eq!(both.content.iter().filter(|b| matches!(b, Block::Image { .. })).count(), 2);
        assert!(!both.text().contains("omitted"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
