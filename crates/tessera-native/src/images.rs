//! Image attachments for the chat composer: reading an image from the system
//! clipboard (Ctrl+V), encoding/decoding PNG, saving attachments into the
//! workspace and turning them into egui textures for thumbnails.

use eframe::egui;
use std::path::{Path, PathBuf};

/// Maximum clipboard image edge length we accept (pixels). Larger screenshots are
/// rejected with a toast rather than exhausting memory.
pub const MAX_CLIPBOARD_DIM: u32 = 12_000;
/// Maximum number of images attached to one message (mirrors tessera-protocol).
pub const MAX_PENDING_IMAGES: usize = 8;

/// One image attached to the composer (or referenced by a timeline item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImage {
    pub path: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
}

/// Encode raw RGBA pixels (non-premultiplied, row-major) as PNG.
pub fn encode_png_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("image has zero size".into());
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() != expected {
        return Err(format!("invalid RGBA buffer: expected {expected} bytes, got {}", rgba.len()));
    }
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec()).ok_or_else(|| "invalid RGBA buffer".to_string())?;
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).map_err(|e| format!("encode PNG: {e}"))?;
    Ok(out)
}

/// Decode a PNG into raw RGBA pixels.
pub fn decode_png_rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("decode image: {e}"))?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    Ok((rgba.into_raw(), w, h))
}

/// Read an image from the system clipboard (if any) and return `(png_bytes, width, height)`.
/// Returns `None` when the clipboard holds no image or cannot be opened.
pub fn read_clipboard_image_png() -> Option<(Vec<u8>, u32, u32)> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let data = cb.get_image().ok()?;
    let (w, h) = (data.width as u32, data.height as u32);
    if w == 0 || h == 0 || w > MAX_CLIPBOARD_DIM || h > MAX_CLIPBOARD_DIM {
        return None;
    }
    let png = encode_png_rgba(&data.bytes, w, h).ok()?;
    Some((png, w, h))
}

/// Directory where pasted screenshots are stored for a workspace.
pub fn attachments_dir(workspace: Option<&Path>) -> PathBuf {
    match workspace {
        Some(ws) if !ws.as_os_str().is_empty() => ws.join(".tessera").join("attachments"),
        _ => std::env::temp_dir().join("tessera-attachments"),
    }
}

/// Save PNG bytes as a new attachment file (`img-<nanos>.png`) and return its path.
pub fn save_png(workspace: Option<&Path>, png: &[u8]) -> Result<PathBuf, String> {
    let dir = attachments_dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path = dir.join(format!("img-{stamp}.png"));
    std::fs::write(&path, png).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// Guess the media type of an image file from its extension.
pub fn media_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

/// True when the path has a supported image extension.
pub fn is_image_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("png") | Some("jpg") | Some("jpeg") | Some("gif") | Some("webp") | Some("bmp")
    )
}

/// Image dimensions for a PNG file (0×0 when it cannot be decoded).
pub fn png_dimensions(path: &Path) -> (u32, u32) {
    std::fs::read(path).ok().and_then(|bytes| decode_png_rgba(&bytes).ok()).map(|(_, w, h)| (w, h)).unwrap_or((0, 0))
}

/// Build an egui texture from PNG bytes.
pub fn texture_from_png_bytes(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<egui::TextureHandle> {
    let (rgba, w, h) = decode_png_rgba(bytes).ok()?;
    let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    Some(ctx.load_texture(name.to_string(), color, egui::TextureOptions::LINEAR))
}

/// Build an egui texture from an image file on disk.
pub fn texture_from_file(ctx: &egui::Context, name: &str, path: &Path) -> Option<egui::TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    texture_from_png_bytes(ctx, name, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_preserves_rgba_pixels_and_dimensions() {
        // 2×2 RGBA: red, green / blue, white.
        let rgba: Vec<u8> = vec![
            255, 0, 0, 255, //
            0, 255, 0, 255, //
            0, 0, 255, 255, //
            255, 255, 255, 255,
        ];
        let png = encode_png_rgba(&rgba, 2, 2).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (back, w, h) = decode_png_rgba(&png).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(back, rgba);
        // Invalid buffer length / zero size are rejected.
        assert!(encode_png_rgba(&rgba[..4], 2, 2).is_err());
        assert!(encode_png_rgba(&[], 0, 0).is_err());
        assert!(decode_png_rgba(b"not a png").is_err());
    }

    #[test]
    fn save_png_writes_into_workspace_attachments_dir() {
        let ws = std::env::temp_dir().join(format!("tessera_img_ws_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        let png = encode_png_rgba(&[10, 20, 30, 255], 1, 1).unwrap();
        let path = save_png(Some(&ws), &png).unwrap();
        assert!(path.starts_with(ws.join(".tessera").join("attachments")));
        assert!(path.is_file());
        assert_eq!(std::fs::read(&path).unwrap(), png);
        assert_eq!(media_type_for(&path), "image/png");
        assert!(is_image_path(Path::new("a.JPG")) && !is_image_path(Path::new("a.txt")));
        assert_eq!(png_dimensions(&path), (1, 1));
        // A second save gets a distinct name.
        let path2 = save_png(Some(&ws), &png).unwrap();
        assert_ne!(path, path2);
        let _ = std::fs::remove_dir_all(&ws);
    }
}
