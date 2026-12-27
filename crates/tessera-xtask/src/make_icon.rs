//! Generates the Tessera application icon: a green rounded tile with the hand-lettered
//! (script font) English word "Tea". Writes `crates/tessera-native/icons/{icon.png,
//! icon-128.png, icon-32.png, icon.ico}` — the same icon used by the window, exe resource,
//! installer, uninstaller and the in-app brand mark.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::path::{Path, PathBuf};

const SIZE: usize = 256;

/// Script / calligraphic font candidates (first existing file wins).
#[cfg(target_os = "windows")]
const FONT_CANDIDATES: &[&str] = &[
    "C:/Windows/Fonts/segoescb.ttf",
    "C:/Windows/Fonts/segoesc.ttf",
    "C:/Windows/Fonts/Inkfree.ttf",
    "C:/Windows/Fonts/georgiai.ttf",
    "C:/Windows/Fonts/palai.ttf",
    "C:/Windows/Fonts/timesi.ttf",
];
#[cfg(target_os = "macos")]
const FONT_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Supplemental/Brush Script.ttf",
    "/System/Library/Fonts/Supplemental/Savoye LET.ttc",
    "/System/Library/Fonts/Supplemental/Apple Chancery.ttf",
    "/System/Library/Fonts/Supplemental/Georgia Italic.ttf",
];
#[cfg(all(unix, not(target_os = "macos")))]
const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/urw-base35/Z003-MediumItalic.otf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSerif-BoldItalic.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSerif-BoldItalic.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

// Green palette (matches theme.rs brand_* tokens for the default light theme).
const BG_TOP: [u8; 3] = [0xea, 0xf8, 0xed];
const BG_BOTTOM: [u8; 3] = [0x9f, 0xd9, 0xb2];
const BORDER: [u8; 3] = [0x3f, 0x8f, 0x5c];
const INK: [u8; 3] = [0x14, 0x53, 0x2d];

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn blend(dst: &mut [u8], idx: usize, color: [u8; 3], alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let d = dst[idx + c] as f32;
        let src = color[c] as f32;
        let out = src * a + d * (1.0 - a);
        dst[idx + c] = out.round().clamp(0.0, 255.0) as u8;
    }
    let da = dst[idx + 3] as f32 / 255.0;
    let oa = a + da * (1.0 - a);
    dst[idx + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Signed distance to a rounded rectangle centred at the origin with half-size `half`
/// and corner radius `r` (negative inside).
fn sd_round_rect(px: f32, py: f32, half: f32, r: f32) -> f32 {
    let qx = px.abs() - (half - r);
    let qy = py.abs() - (half - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn draw_tile(buf: &mut [u8]) {
    let half = SIZE as f32 / 2.0;
    let inset = 6.0f32;
    let hh = half - inset; // half-size of the rounded tile
    let radius = 54.0f32;
    let border_w = 5.0f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5 - half;
            let py = y as f32 + 0.5 - half;
            let d = sd_round_rect(px, py, hh, radius);
            let idx = (y * SIZE + x) * 4;
            // tile body (1px anti-aliased edge)
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let t = ((y as f32) / SIZE as f32).clamp(0.0, 1.0);
                let col = [
                    lerp(BG_TOP[0] as f32, BG_BOTTOM[0] as f32, t),
                    lerp(BG_TOP[1] as f32, BG_BOTTOM[1] as f32, t),
                    lerp(BG_TOP[2] as f32, BG_BOTTOM[2] as f32, t),
                ];
                blend(buf, idx, [col[0].round() as u8, col[1].round() as u8, col[2].round() as u8], cov);
                // border ring: inside the edge, width border_w
                let ring = (d + border_w).clamp(0.0, 1.0); // 0 at the inner edge of the ring, 1 outside
                let border_alpha = cov * ring;
                if border_alpha > 0.0 {
                    blend(buf, idx, BORDER, border_alpha * 0.9);
                }
            }
        }
    }
}

pub(crate) fn load_font() -> Result<FontVec, String> {
    for p in FONT_CANDIDATES {
        if let Ok(bytes) = std::fs::read(p) {
            if let Ok(f) = FontVec::try_from_vec(bytes) {
                return Ok(f);
            }
        }
    }
    Err(format!("no script/italic font found (tried: {})", FONT_CANDIDATES.join(", ")))
}

fn draw_text(buf: &mut [u8], font: &FontVec, text: &str) -> Result<(), String> {
    let scale = PxScale::from(128.0);
    let scaled = font.as_scaled(scale);
    // Pass 1: lay out glyphs at the origin and find their true ink bounding box, then
    // centre that box in the tile (script fonts have large ascent/descent metrics that
    // would otherwise push the word visually low).
    let mut pen = 0.0f32;
    let mut glyphs = Vec::new();
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            min_x = min_x.min(b.min.x);
            min_y = min_y.min(b.min.y);
            max_x = max_x.max(b.max.x);
            max_y = max_y.max(b.max.y);
        }
        glyphs.push(id);
        pen += scaled.h_advance(id) + 1.5;
    }
    if !min_x.is_finite() {
        return Ok(());
    }
    let dx = SIZE as f32 / 2.0 - (min_x + max_x) / 2.0;
    let dy = SIZE as f32 / 2.0 - (min_y + max_y) / 2.0;
    // Pass 2: draw with the centring offset applied (advancing the pen again).
    let mut pen = 0.0f32;
    for id in glyphs {
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen + dx, dy));
        pen += scaled.h_advance(id) + 1.5;
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && py >= 0 && (px as usize) < SIZE && (py as usize) < SIZE {
                    let idx = (py as usize * SIZE + px as usize) * 4;
                    blend(buf, idx, INK, coverage);
                }
            });
        }
    }
    Ok(())
}

/// Box-filter downscale of the 256×256 RGBA buffer to `size`×`size`.
fn downscale(src: &[u8], size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    let factor = SIZE / size;
    let area = (factor * factor) as f32;
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4];
            for dy in 0..factor {
                for dx in 0..factor {
                    let si = ((y * factor + dy) * SIZE + (x * factor + dx)) * 4;
                    for c in 0..4 {
                        acc[c] += src[si + c] as f32;
                    }
                }
            }
            let di = (y * size + x) * 4;
            for c in 0..4 {
                out[di + c] = (acc[c] / area).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn encode_png(rgba: &[u8], size: usize) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(size as u32, size as u32, rgba.to_vec()).ok_or("bad RGBA buffer")?;
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .map_err(|e| format!("PNG encode: {e}"))?;
    Ok(cursor.into_inner())
}

fn write_ico(path: &Path, images: &[(usize, Vec<u8>)]) -> Result<(), String> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // palette count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    std::fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

fn icons_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("crates").join("tessera-native").join("icons"))
        .unwrap_or_else(|| PathBuf::from("crates/tessera-native/icons"))
}

pub fn run() -> Result<(), String> {
    let font = load_font()?;
    let mut buf = vec![0u8; SIZE * SIZE * 4];
    draw_tile(&mut buf);
    draw_text(&mut buf, &font, "Tea")?;

    let dir = icons_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let png256 = encode_png(&buf, 256)?;
    std::fs::write(dir.join("icon.png"), &png256).map_err(|e| e.to_string())?;

    let mut ico_images: Vec<(usize, Vec<u8>)> = vec![(256, png256.clone())];
    for size in [128usize, 64, 48, 32, 16] {
        let rgba = downscale(&buf, size);
        let png = encode_png(&rgba, size)?;
        if size == 128 {
            std::fs::write(dir.join("icon-128.png"), &png).map_err(|e| e.to_string())?;
        }
        if size == 32 {
            std::fs::write(dir.join("icon-32.png"), &png).map_err(|e| e.to_string())?;
        }
        ico_images.push((size, png));
    }
    write_ico(&dir.join("icon.ico"), &ico_images)?;
    println!("icons written to {} (icon.png 256, icon-128.png, icon-32.png, icon.ico [256,128,64,48,32,16])", dir.display());
    Ok(())
}
