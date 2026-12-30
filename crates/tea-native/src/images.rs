//! Image attachments for the chat composer: reading an image from the system
//! clipboard (Ctrl+V), encoding/decoding PNG, saving attachments into the
//! workspace and turning them into egui textures for thumbnails.

use eframe::egui;
use std::path::{Path, PathBuf};

/// Maximum clipboard image edge length we accept (pixels). Larger screenshots are
/// rejected with a toast rather than exhausting memory.
pub const MAX_CLIPBOARD_DIM: u32 = 12_000;
/// Maximum number of images attached to one message (shared with tea-protocol).
pub const MAX_PENDING_IMAGES: usize = tea_protocol::MAX_IMAGES_PER_PROMPT;
/// Maximum total raw size of images attached to one message (shared with tea-protocol).
pub const MAX_PENDING_IMAGE_BYTES: usize = tea_protocol::MAX_TOTAL_IMAGE_BYTES;

/// One image attached to the composer (or referenced by a timeline item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImage {
    pub path: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
}

/// Which paste triggers appeared in one frame's egui events.
///
/// `paste_event` is egui-winit's `Event::Paste(text)` (emitted on the press frame only when
/// the clipboard carries non-empty text); `key_down` / `key_up` are Ctrl/Cmd+V (and Windows
/// Shift+Insert) key events. egui-winit intercepts the *press* of paste shortcuts, so in the
/// real app `key_down` never arrives; the *release* is still forwarded as `key_up`.
///
/// `v_up_any` / `v_up_unmodified` / `plain_v_down` let [`PasteTracker`] recover from the
/// common ordering where the user releases Ctrl before V (the release event then carries no
/// Ctrl modifier), while still distinguishing a normally typed `v` from a paste chord.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PasteSignals {
    pub paste_event: bool,
    pub key_down: bool,
    pub key_up: bool,
    /// Any V key release without Alt, regardless of the modifiers still held on it.
    pub v_up_any: bool,
    /// A V key release whose event carries no Ctrl/Cmd/Alt.
    pub v_up_unmodified: bool,
    /// A plain V key press (no Ctrl/Cmd/Alt) — typing, not a paste shortcut.
    pub plain_v_down: bool,
}

/// Scan a frame's egui events for paste triggers (see [`PasteSignals`]).
pub fn paste_signals(events: &[egui::Event]) -> PasteSignals {
    let mut sig = PasteSignals::default();
    for ev in events {
        match ev {
            egui::Event::Paste(_) => sig.paste_event = true,
            egui::Event::Key { key: egui::Key::V, pressed: true, modifiers, .. } if !modifiers.alt => {
                if modifiers.ctrl || modifiers.command {
                    sig.key_down = true;
                } else {
                    sig.plain_v_down = true;
                }
            }
            egui::Event::Key { key: egui::Key::V, pressed: false, modifiers, .. } if !modifiers.alt => {
                sig.v_up_any = true;
                if modifiers.ctrl || modifiers.command {
                    sig.key_up = true;
                } else {
                    sig.v_up_unmodified = true;
                }
            }
            // egui-winit's other paste shortcut on Windows is Shift+Insert; its release is
            // forwarded just like Ctrl+V's.
            #[cfg(target_os = "windows")]
            egui::Event::Key { key: egui::Key::Insert, pressed: false, modifiers, .. } if modifiers.shift && !modifiers.alt => {
                sig.key_up = true;
            }
            _ => {}
        }
    }
    sig
}

/// One decision returned by [`PasteTracker::step`] for the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteStep {
    /// The caller should try to attach the clipboard image this frame.
    pub attempt: bool,
    /// True when the trigger came from the press side (text+image `Event::Paste` or a
    /// non-swallowed Ctrl/Cmd+V press); false for the key-release fallback used when the
    /// clipboard holds an image but no text.
    pub press_frame: bool,
}

/// How long after Ctrl/Cmd was last held a bare V release still counts as a paste chord.
const PASTE_CHORD_TTL_SECS: f64 = 1.0;

/// Cross-frame state that turns raw egui events into exactly one image-paste attempt per
/// Ctrl/Cmd+V (or Windows Shift+Insert) chord despite egui-winit swallowing the key press.
///
/// The composer still tries to attach the clipboard image (`attach_clipboard_image` returns
/// false for text-only clipboards, in which case normal text paste proceeds). This tracker
/// only decides *when* to try, handling:
/// - image-only clipboard: no press event exists; the release event triggers the attach;
/// - Ctrl/Cmd released before V: the release event has no modifier, so a short chord latch
///   (armed while Ctrl/Cmd is held) still recognizes it;
/// - key auto-repeat: repeated `Event::Paste` while V is held attaches only once;
/// - plain typing of `v`: never treated as a paste even right after a Ctrl chord.
#[derive(Debug, Clone, Default)]
pub struct PasteTracker {
    /// A press-frame attach succeeded; ignore the matching V release (and auto-repeat
    /// `Event::Paste` events while V is held) until that release arrives.
    suppress_until_release: bool,
    /// Time (egui seconds) when Ctrl/Cmd was last held, for the release-after-Ctrl case.
    ctrl_latched_at: Option<f64>,
    /// A plain `v` key-down was seen and its release is pending (typing, not a paste).
    plain_v_down: bool,
}

impl PasteTracker {
    /// Decide whether this frame should try to attach a clipboard image, updating the chord
    /// state for the next frame. `now` is egui's input time in seconds.
    pub fn step(&mut self, focused: bool, modifiers: &egui::Modifiers, sig: PasteSignals, now: f64) -> Option<PasteStep> {
        let ctrl = modifiers.ctrl || modifiers.command;
        if ctrl {
            self.ctrl_latched_at = Some(now);
        }
        let chord_latched = ctrl || self.ctrl_latched_at.is_some_and(|t| now - t <= PASTE_CHORD_TTL_SECS);
        // The V release belonging to a press-frame attach: consume it without attaching again.
        let consume_suppressed_release = self.suppress_until_release && sig.v_up_any;
        // A normally typed 'v' (press seen without Ctrl) must never become a paste on release.
        let typing_release = sig.v_up_unmodified && self.plain_v_down;
        let press_trigger = focused && !self.suppress_until_release && (sig.paste_event || sig.key_down);
        // Release fallback: modifiers still held (sig.key_up) OR Ctrl/Cmd was held within the
        // chord window and was released before V (sig.v_up_any with no modifier on the event).
        let release_trigger =
            focused && !self.suppress_until_release && !typing_release && (sig.key_up || (sig.v_up_any && chord_latched && sig.v_up_unmodified));
        // Bookkeeping for the next frame.
        if consume_suppressed_release {
            self.suppress_until_release = false;
        }
        if sig.plain_v_down {
            self.plain_v_down = true;
        }
        if sig.v_up_any {
            self.plain_v_down = false;
        }
        if press_trigger {
            Some(PasteStep { attempt: true, press_frame: true })
        } else if release_trigger {
            Some(PasteStep { attempt: true, press_frame: false })
        } else {
            None
        }
    }

    /// Record whether the attach attempt returned by [`step`](Self::step) succeeded.
    pub fn note_result(&mut self, step: PasteStep, attached: bool, sig: PasteSignals) {
        if step.press_frame && attached {
            // Suppress the matching release (and auto-repeat Paste events until then). If
            // press and release were batched into the same frame there is nothing left to
            // suppress for later frames.
            self.suppress_until_release = !sig.v_up_any;
        }
    }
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

/// Extract the channel selected by `mask` from a 32-bit pixel and scale it to 0..=255.
fn masked_channel(pixel: u32, mask: u32) -> u8 {
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        // Keep the top 8 bits of the channel.
        (value >> (bits - 8)) as u8
    } else {
        let max = (1u32 << bits) - 1;
        ((value * 255 + max / 2) / max) as u8
    }
}

/// Decode a packed Windows DIB (a `BITMAPINFOHEADER` (40), `BITMAPV4HEADER` (108) or
/// `BITMAPV5HEADER` (124) followed by pixel rows — the layout of the clipboard's `CF_DIB` /
/// `CF_DIBV5` formats) into non-premultiplied RGBA.
///
/// Supported: 24 bpp BI_RGB and 32 bpp BI_RGB / BI_BITFIELDS. A negative `biHeight` is a
/// top-down bitmap, positive is bottom-up. Unsupported, oversized or truncated input is an
/// error.
pub fn decode_dib_to_rgba(data: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;
    if data.len() < 40 {
        return Err("DIB: truncated header".into());
    }
    let u32_at = |off: usize| u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
    let u16_at = |off: usize| u16::from_le_bytes([data[off], data[off + 1]]);
    let header_size = u32_at(0) as usize;
    let width = u32_at(4) as i32;
    let height = u32_at(8) as i32;
    let bpp = u16_at(14) as u32;
    let compression = u32_at(16);
    if !matches!(header_size, 40 | 108 | 124) {
        return Err(format!("DIB: unsupported header size {header_size}"));
    }
    if data.len() < header_size {
        return Err(format!("DIB: truncated header (need {header_size} bytes, have {})", data.len()));
    }
    if width <= 0 || height == 0 {
        return Err(format!("DIB: invalid dimensions {width}x{height}"));
    }
    let w = width as u32;
    let h = height.unsigned_abs();
    if w > MAX_CLIPBOARD_DIM || h > MAX_CLIPBOARD_DIM {
        return Err(format!("DIB: image too large ({w}x{h})"));
    }
    if !matches!(bpp, 24 | 32) {
        return Err(format!("DIB: unsupported bit depth {bpp}"));
    }
    let top_down = height < 0;
    // Channel masks for BI_BITFIELDS: in a V4/V5 header they live inside the header; after a
    // 40-byte BITMAPINFOHEADER three DWORD masks immediately follow the header. There is no
    // alpha mask in the 40-byte form.
    let (data_off, masks): (usize, Option<[u32; 4]>) = match compression {
        BI_RGB => {
            // Chromium/Electron-style CF_DIBV5: a 32 bpp BI_RGB header that still carries an
            // explicit alpha mask (usually 0xFF000000) and real alpha in the pixel MSB.
            // Treat it as BI_BITFIELDS so transparency survives; if the pixels turn out to
            // carry no alpha at all, the mask is dropped below and the image stays opaque.
            if bpp == 32 && header_size >= 108 {
                let alpha_mask = u32_at(52);
                if alpha_mask != 0 {
                    let (r, g, b) = (u32_at(40), u32_at(44), u32_at(48));
                    let masks = if r != 0 && g != 0 && b != 0 { [r, g, b, alpha_mask] } else { [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, alpha_mask] };
                    (header_size, Some(masks))
                } else {
                    (header_size, None)
                }
            } else {
                (header_size, None)
            }
        }
        BI_BITFIELDS => {
            if bpp != 32 {
                return Err(format!("DIB: BI_BITFIELDS requires 32 bpp, got {bpp}"));
            }
            if header_size >= 108 {
                (header_size, Some([u32_at(40), u32_at(44), u32_at(48), u32_at(52)]))
            } else {
                if data.len() < 52 {
                    return Err("DIB: truncated color masks".into());
                }
                (52, Some([u32_at(40), u32_at(44), u32_at(48), 0]))
            }
        }
        other => return Err(format!("DIB: unsupported compression {other}")),
    };
    if let Some(m) = masks {
        if m[0] == 0 || m[1] == 0 || m[2] == 0 {
            return Err("DIB: BI_BITFIELDS has a zero channel mask".into());
        }
    }
    // Row stride is 4-byte aligned: ((width * bpp + 31) / 32) * 4.
    let stride = (w as usize)
        .checked_mul(bpp as usize)
        .and_then(|bits| bits.checked_add(31))
        .map(|bits| (bits / 32) * 4)
        .ok_or_else(|| "DIB: row stride overflow".to_string())?;
    let needed = stride.checked_mul(h as usize).ok_or_else(|| "DIB: image size overflow".to_string())?;
    if data.len() < data_off || data.len() - data_off < needed {
        return Err("DIB: truncated pixel data".into());
    }
    let pixels = &data[data_off..data_off + needed];
    // A 32 bpp header may advertise an alpha mask while every pixel's alpha byte is still
    // zero (unused padding, common in screenshots). Only honor the mask when some pixel
    // actually carries alpha; otherwise keep the bitmap opaque.
    let mut masks = masks;
    if let Some(m) = &mut masks {
        if m[3] != 0 && bpp == 32 && !pixels.as_chunks::<4>().0.iter().any(|p| (u32::from_le_bytes(*p) & m[3]) != 0) {
            m[3] = 0;
        }
    }
    let px_bytes = (bpp / 8) as usize;
    let row_out = w as usize * 4;
    let mut out = vec![0u8; row_out * h as usize];
    for y in 0..h as usize {
        // Bottom-up (positive height) stores the bottom row first.
        let src_row = if top_down { y } else { h as usize - 1 - y };
        let row = &pixels[src_row * stride..src_row * stride + stride];
        let dst = &mut out[y * row_out..(y + 1) * row_out];
        let (dst_chunks, _) = dst.as_chunks_mut::<4>();
        for (src, dst) in row.chunks_exact(px_bytes).zip(dst_chunks) {
            let (r, g, b, a) = match masks {
                Some(m) => {
                    let px = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                    // An absent alpha mask (0) means the bitmap is opaque.
                    let a = if m[3] == 0 { 255 } else { masked_channel(px, m[3]) };
                    (masked_channel(px, m[0]), masked_channel(px, m[1]), masked_channel(px, m[2]), a)
                }
                // 24 bpp BGR (no alpha) and 32 bpp BI_RGB BGRX — the 4th byte is unused
                // padding and is often 0 in screenshots, so it is treated as opaque.
                None => (src[2], src[1], src[0], 255),
            };
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
            dst[3] = a;
        }
    }
    Ok((out, w, h))
}

/// Windows clipboard reader for images. Tries, in order: the registered "PNG" format (kept as
/// original PNG bytes), `CF_DIBV5`, then `CF_DIB` (decoded with [`decode_dib_to_rgba`]).
/// Releases the clipboard before returning so the caller can fall back to arboard.
#[cfg(windows)]
fn read_clipboard_image_win() -> Option<(Vec<u8>, u32, u32)> {
    use clipboard_win::formats::{CF_DIB, CF_DIBV5};
    use clipboard_win::raw;
    {
        // Retry briefly: another app may hold the clipboard open for a few milliseconds.
        let _clip = clipboard_win::Clipboard::new_attempts(4).ok()?;
        if let Some(png_fmt) = raw::register_format("PNG") {
            let fmt = png_fmt.get();
            if raw::is_format_avail(fmt) {
                let mut buf = Vec::new();
                if raw::get_vec(fmt, &mut buf).is_ok() && !buf.is_empty() {
                    // Global memory blocks can be zero-padded past the PNG's IEND chunk.
                    if let Some(end) = buf.iter().rposition(|&b| b != 0) {
                        buf.truncate(end + 1);
                    }
                    if let Ok((_, w, h)) = decode_png_rgba(&buf) {
                        if w > 0 && h > 0 && w <= MAX_CLIPBOARD_DIM && h <= MAX_CLIPBOARD_DIM {
                            return Some((buf, w, h));
                        }
                    }
                }
            }
        }
        for fmt in [CF_DIBV5, CF_DIB] {
            if raw::is_format_avail(fmt) {
                let mut buf = Vec::new();
                if raw::get_vec(fmt, &mut buf).is_ok() && !buf.is_empty() {
                    if let Ok((rgba, w, h)) = decode_dib_to_rgba(&buf) {
                        if let Ok(png) = encode_png_rgba(&rgba, w, h) {
                            return Some((png, w, h));
                        }
                    }
                }
            }
        }
    } // clipboard guard dropped here
    None
}

/// Read an image from the system clipboard (if any) and return `(png_bytes, width, height)`.
/// Returns `None` when the clipboard holds no image or cannot be opened.
pub fn read_clipboard_image_png() -> Option<(Vec<u8>, u32, u32)> {
    #[cfg(windows)]
    if let Some(img) = read_clipboard_image_win() {
        return Some(img);
    }
    // Final fallback (also the only path on macOS/Linux): arboard's `get_image`. On Windows
    // this runs after the clipboard-win guard has been dropped so the clipboard can be opened.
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
        Some(ws) if !ws.as_os_str().is_empty() => ws.join(".tea").join("attachments"),
        _ => std::env::temp_dir().join("tea-attachments"),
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
        let ws = std::env::temp_dir().join(format!("tea_img_ws_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        let png = encode_png_rgba(&[10, 20, 30, 255], 1, 1).unwrap();
        let path = save_png(Some(&ws), &png).unwrap();
        assert!(path.starts_with(ws.join(".tea").join("attachments")));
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

    fn key_event(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
    }

    #[test]
    fn paste_signals_detects_paste_event_and_plain_events() {
        let sig = paste_signals(&[egui::Event::Paste("hello".into())]);
        assert!(sig.paste_event);
        assert!(!sig.key_down);
        assert!(!sig.key_up);
        // Unrelated events produce no paste signal.
        let none = paste_signals(&[egui::Event::Text("x".into()), key_event(egui::Key::C, true, egui::Modifiers::CTRL)]);
        assert_eq!(none, PasteSignals::default());
        assert_eq!(paste_signals(&[]), PasteSignals::default());
    }

    #[test]
    fn paste_signals_detects_key_down() {
        let sig = paste_signals(&[key_event(egui::Key::V, true, egui::Modifiers::CTRL)]);
        assert!(sig.key_down && !sig.key_up && !sig.paste_event);
        let sig = paste_signals(&[key_event(egui::Key::V, true, egui::Modifiers::COMMAND)]);
        assert!(sig.key_down);
        // Alt/Ctrl+Alt+V is not a paste shortcut we handle.
        let alt_ctrl = egui::Modifiers { alt: true, ..egui::Modifiers::CTRL };
        assert!(!paste_signals(&[key_event(egui::Key::V, true, alt_ctrl)]).key_down);
        // Plain V (typing) is not a paste; it is tracked separately so its release never
        // turns into a paste chord.
        let plain = paste_signals(&[key_event(egui::Key::V, true, egui::Modifiers::NONE)]);
        assert!(plain.plain_v_down && !plain.key_down && !plain.paste_event && !plain.v_up_any);
    }

    #[test]
    fn paste_signals_detects_key_up_release() {
        // egui-winit forwards the Ctrl/Cmd+V RELEASE even though it swallows the press.
        let sig = paste_signals(&[key_event(egui::Key::V, false, egui::Modifiers::CTRL)]);
        assert!(sig.key_up && sig.v_up_any && !sig.v_up_unmodified && !sig.key_down && !sig.paste_event);
        let sig = paste_signals(&[key_event(egui::Key::V, false, egui::Modifiers::COMMAND)]);
        assert!(sig.key_up);
        let alt_ctrl = egui::Modifiers { alt: true, ..egui::Modifiers::CTRL };
        assert!(!paste_signals(&[key_event(egui::Key::V, false, alt_ctrl)]).key_up);
        // A V release whose event no longer carries Ctrl (Ctrl released first) is still
        // visible as v_up_unmodified / v_up_any for the PasteTracker chord latch.
        let bare = paste_signals(&[key_event(egui::Key::V, false, egui::Modifiers::NONE)]);
        assert!(bare.v_up_any && bare.v_up_unmodified && !bare.key_up);
        // Windows' other paste shortcut is Shift+Insert; its release is forwarded too.
        let insert = paste_signals(&[key_event(egui::Key::Insert, false, egui::Modifiers::SHIFT)]);
        if cfg!(target_os = "windows") {
            assert!(insert.key_up);
        } else {
            assert!(!insert.key_up);
        }
        // Insert press is not counted.
        assert!(!paste_signals(&[key_event(egui::Key::Insert, true, egui::Modifiers::SHIFT)]).key_up);
    }

    fn sig_of(events: &[egui::Event]) -> PasteSignals {
        paste_signals(events)
    }

    #[test]
    fn paste_tracker_image_only_works_for_both_release_orders() {
        let ctrl = egui::Modifiers::CTRL;
        let none = egui::Modifiers::NONE;
        let empty = PasteSignals::default();

        // Order 1: Ctrl down, V down (swallowed), V up (Ctrl still down), Ctrl up.
        let mut t = PasteTracker::default();
        assert!(t.step(true, &ctrl, empty, 1.00).is_none());
        assert!(t.step(true, &ctrl, empty, 1.02).is_none());
        let up = sig_of(&[key_event(egui::Key::V, false, ctrl)]);
        let step = t.step(true, &ctrl, up, 1.04).expect("V release with Ctrl held must paste");
        assert_eq!(step, PasteStep { attempt: true, press_frame: false });
        t.note_result(step, true, up);
        assert!(t.step(true, &ctrl, empty, 1.06).is_none());
        // Holding Ctrl and tapping V a second time attaches again (no skipped tap).
        assert!(t.step(true, &ctrl, empty, 1.20).is_none());
        let step2 = t.step(true, &ctrl, up, 1.22).expect("second tap with Ctrl still held must paste");
        assert!(step2.attempt && !step2.press_frame);

        // Order 2: Ctrl down, V down (swallowed), Ctrl up, V up (release event has no Ctrl).
        let mut t = PasteTracker::default();
        assert!(t.step(true, &ctrl, empty, 2.00).is_none());
        assert!(t.step(true, &none, empty, 2.05).is_none());
        let bare = sig_of(&[key_event(egui::Key::V, false, none)]);
        let step = t.step(true, &none, bare, 2.10).expect("Ctrl released before V must still paste");
        assert_eq!(step, PasteStep { attempt: true, press_frame: false });

        // Outside the chord window a bare V release is not a paste.
        let mut t = PasteTracker::default();
        assert!(t.step(true, &ctrl, empty, 3.00).is_none());
        assert!(t.step(true, &none, bare, 5.00).is_none(), "stale Ctrl latch must expire");
        // Not focused: no paste.
        let mut t = PasteTracker::default();
        assert!(t.step(true, &ctrl, empty, 6.00).is_none());
        assert!(t.step(false, &ctrl, up, 6.02).is_none());
    }

    #[test]
    fn paste_tracker_text_image_attaches_once_per_chord_and_suppresses_repeats() {
        let ctrl = egui::Modifiers::CTRL;
        let none = egui::Modifiers::NONE;
        let empty = PasteSignals::default();
        let paste = sig_of(&[egui::Event::Paste("hello".into())]);
        let repeat_paste = sig_of(&[egui::Event::Paste("hello".into()), key_event(egui::Key::V, true, ctrl)]);
        let up = sig_of(&[key_event(egui::Key::V, false, ctrl)]);

        let mut t = PasteTracker::default();
        let step = t.step(true, &ctrl, paste, 1.00).expect("press Event::Paste starts the chord");
        assert_eq!(step, PasteStep { attempt: true, press_frame: true });
        t.note_result(step, true, paste);
        // Key auto-repeat delivers more Event::Paste frames with no release: ignored.
        assert!(t.step(true, &ctrl, repeat_paste, 1.10).is_none());
        assert!(t.step(true, &ctrl, repeat_paste, 1.20).is_none());
        // Release belongs to the handled chord: consumed without attaching again.
        assert!(t.step(true, &ctrl, up, 1.30).is_none());
        // Next chord attaches again.
        let step2 = t.step(true, &ctrl, paste, 1.50).expect("next chord pastes again");
        assert!(step2.attempt && step2.press_frame);
        t.note_result(step2, true, paste);

        // Press and release batched into one frame: nothing is left to suppress.
        let mut t = PasteTracker::default();
        let both = sig_of(&[egui::Event::Paste("hello".into()), key_event(egui::Key::V, false, ctrl)]);
        let step = t.step(true, &ctrl, both, 2.00).expect("batched press+release");
        t.note_result(step, true, both);
        let next_up = sig_of(&[key_event(egui::Key::V, false, ctrl)]);
        let step2 = t.step(true, &ctrl, next_up, 2.20).expect("next tap is not suppressed");
        assert!(step2.attempt && !step2.press_frame);

        // Text-only clipboard (attach fails): the release retry is harmless and the next
        // chord still works; a plain typed 'v' after a Ctrl chord never attaches.
        let mut t = PasteTracker::default();
        let step = t.step(true, &ctrl, paste, 3.00).expect("press attempt");
        t.note_result(step, false, paste);
        assert!(t.step(true, &ctrl, up, 3.10).is_some(), "release fallback may retry (attach returns false)");
        let v_down = sig_of(&[key_event(egui::Key::V, true, none)]);
        let v_up = sig_of(&[key_event(egui::Key::V, false, none)]);
        assert!(t.step(true, &ctrl, empty, 4.00).is_none());
        assert!(t.step(true, &none, v_down, 4.05).is_none());
        assert!(t.step(true, &none, v_up, 4.10).is_none(), "plain 'v' release must not paste even after Ctrl");
    }

    /// Build a BITMAPINFOHEADER (40 bytes) with optional trailing masks.
    fn dib_header(width: i32, height: i32, bpp: u16, compression: u32, header_size: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&header_size.to_le_bytes());
        h.extend_from_slice(&width.to_le_bytes());
        h.extend_from_slice(&height.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        h.extend_from_slice(&bpp.to_le_bytes());
        h.extend_from_slice(&compression.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
        h.extend_from_slice(&[0u8; 16]); // px/m, clrUsed, clrImportant
        assert_eq!(h.len(), 40);
        h.resize(header_size as usize, 0);
        h
    }

    #[test]
    fn decode_dib_24bpp_bottom_up() {
        // 2×2, bottom-up: top row red, green; bottom row blue, white.
        let mut data = dib_header(2, 2, 24, 0, 40);
        // Stored rows are bottom-up; each row is padded to 4 bytes (6 -> 8 bytes).
        data.extend_from_slice(&[255, 0, 0, 255, 255, 255, 0, 0]); // blue, white + padding
        data.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]); // red, green + padding
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn decode_dib_32bpp_top_down_treats_alpha_byte_as_opaque() {
        // 2×2, top-down (negative height), BI_RGB: alpha byte is 0 and must become 255.
        let mut data = dib_header(2, -2, 32, 0, 40);
        data.extend_from_slice(&[0, 0, 255, 0, 0, 255, 0, 0]); // top: red, green (BGRX)
        data.extend_from_slice(&[255, 0, 0, 0, 255, 255, 255, 0]); // bottom: blue, white
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn decode_dib_32bpp_bitfields_v4_header() {
        // 2×1, V4 header (108 bytes), BI_BITFIELDS with ARGB masks.
        let mut data = dib_header(2, -1, 32, 3, 108);
        let put = |d: &mut Vec<u8>, off: usize, v: u32| d[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut data, 40, 0x00FF_0000); // red mask
        put(&mut data, 44, 0x0000_FF00); // green mask
        put(&mut data, 48, 0x0000_00FF); // blue mask
        put(&mut data, 52, 0xFF00_0000); // alpha mask
        assert_eq!(data.len(), 108);
        // Pixel 1: A=0x80, R=0xFF, G=0x80, B=0x00 -> LE bytes B,G,R,A.
        data.extend_from_slice(&[0x00, 0x80, 0xFF, 0x80]);
        // Pixel 2: xRGB 0x00112233 -> R=0x11, G=0x22, B=0x33, A=0x00.
        data.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]);
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![0xFF, 0x80, 0x00, 0x80, 0x11, 0x22, 0x33, 0x00]);

        // Alpha mask 0 means opaque; masks may also use a non-ARGB channel order.
        let mut data = dib_header(1, -1, 32, 3, 40);
        data.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // red = low byte
        data.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // green
        data.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // blue
        data.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        // LE bytes [0x11,0x22,0x33,0x44] = 0x44332211: red=0x11, green=0x22, blue=0x33, alpha=255.
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(rgba, vec![0x11, 0x22, 0x33, 255]);
    }

    #[test]
    fn decode_dib_rejects_invalid_or_truncated_input() {
        assert!(decode_dib_to_rgba(&[]).is_err());
        assert!(decode_dib_to_rgba(&[0u8; 39]).is_err());
        // Unsupported header size (BITMAPCOREHEADER) / bpp / compression.
        let bad_header = dib_header(1, 1, 24, 0, 40);
        let mut d = bad_header.clone();
        d[0..4].copy_from_slice(&12u32.to_le_bytes());
        assert!(decode_dib_to_rgba(&d).is_err());
        let d = dib_header(1, 1, 16, 0, 40);
        assert!(decode_dib_to_rgba(&d).is_err());
        let d = dib_header(1, 1, 24, 1, 40); // BI_RLE8
        assert!(decode_dib_to_rgba(&d).is_err());
        let d = dib_header(1, 1, 24, 3, 40); // BI_BITFIELDS requires 32 bpp
        assert!(decode_dib_to_rgba(&d).is_err());
        // Zero width / zero height.
        assert!(decode_dib_to_rgba(&dib_header(0, 1, 24, 0, 40)).is_err());
        assert!(decode_dib_to_rgba(&dib_header(1, 0, 24, 0, 40)).is_err());
        // Header only, no pixel rows.
        let d = dib_header(2, 2, 24, 0, 40);
        assert!(decode_dib_to_rgba(&d).is_err());
        // Truncated pixel data (needs 8 bytes for a 2×2 24 bpp image).
        let mut d = dib_header(2, 2, 24, 0, 40);
        d.extend_from_slice(&[0u8; 7]);
        assert!(decode_dib_to_rgba(&d).is_err());
        // V4 header declared but file only has 40 header bytes.
        let d = dib_header(1, 1, 32, 0, 108);
        assert!(decode_dib_to_rgba(&d[..40]).is_err());
        // BI_BITFIELDS with zero masks is rejected.
        let mut d = dib_header(1, 1, 32, 3, 40);
        d.extend_from_slice(&[0u8; 16]);
        assert!(decode_dib_to_rgba(&d).is_err());
        // Oversized dimensions are rejected before allocating.
        let d = dib_header(MAX_CLIPBOARD_DIM as i32 + 1, 1, 24, 0, 40);
        assert!(decode_dib_to_rgba(&d).is_err());
    }

    #[test]
    fn decode_dib_v5_bi_rgb_keeps_alpha_when_pixels_carry_it() {
        // Chromium/Electron-style CF_DIBV5: V5 header, 32 bpp, BI_RGB, alpha mask set and
        // colour masks left zero (defaults apply). Pixel alpha must survive.
        let mut data = dib_header(2, -1, 32, 0, 124);
        let put = |d: &mut Vec<u8>, off: usize, v: u32| d[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut data, 52, 0xFF00_0000); // bV5AlphaMask
        assert_eq!(data.len(), 124);
        // Pixel 1: A=0x80 R=0xFF G=0x80 B=0x00 -> LE bytes B,G,R,A.
        data.extend_from_slice(&[0x00, 0x80, 0xFF, 0x80]);
        // Pixel 2: A=0x00 R=0x11 G=0x22 B=0x33 -> fully transparent.
        data.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]);
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![0xFF, 0x80, 0x00, 0x80, 0x11, 0x22, 0x33, 0x00]);

        // Same header shape but every pixel alpha byte is 0 (unused padding): stay opaque.
        let mut data = dib_header(1, -1, 32, 0, 124);
        put(&mut data, 52, 0xFF00_0000);
        data.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]);
        let (rgba, w, h) = decode_dib_to_rgba(&data).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(rgba, vec![0x11, 0x22, 0x33, 255]);
    }
}
