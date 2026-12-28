//! Generates the Tessera application icon: a green full-bleed square tile (opaque, no
//! transparent corners, clean gradient with no border ring) and the hand-lettered (script
//! font) English word "Tea". Writes `crates/tessera-native/icons/{icon.png, icon-128.png,
//! icon-32.png, icon.ico}` — the same icon used by the window, exe resource, installer,
//! uninstaller and the in-app brand mark.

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

/// Paint the icon background as a **full-bleed opaque square** (256×256, alpha = 255
/// everywhere) with a clean vertical green gradient and **no border ring**. The old
/// rounded tile sat on a transparent background: at small icon sizes the transparent
/// corners were averaged with their black RGB by the downscaler, producing a dark
/// translucent fringe behind the four corners ("black stuff behind the corners") and a
/// silhouette that no longer looked square. A thin inner border ring was also tried, but
/// after downscaling to 16–48 px it aliased into a broken/dotted line, so the tile is now
/// just the clean gradient square (the script "Tea" word sits on top).
fn draw_tile(buf: &mut [u8]) {
    let inv = 1.0 / (SIZE as f32 - 1.0);
    for y in 0..SIZE {
        let t = (y as f32 * inv).clamp(0.0, 1.0);
        let col = [
            lerp(BG_TOP[0] as f32, BG_BOTTOM[0] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[1] as f32, BG_BOTTOM[1] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[2] as f32, BG_BOTTOM[2] as f32, t).round().clamp(0.0, 255.0) as u8,
        ];
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            buf[idx] = col[0];
            buf[idx + 1] = col[1];
            buf[idx + 2] = col[2];
            buf[idx + 3] = 255;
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

/// Area-average downscale of the 256×256 RGBA buffer to any `size`×`size` (exact
/// fractional pixel coverage + premultiplied alpha). The previous integer box filter was
/// only correct for power-of-two targets: for 48 px it sampled only a 240×240 corner of
/// the image (256 / 48 = 5), cropping the right/bottom edges and breaking the square shape;
/// averaging non-premultiplied RGBA also darkened transparent edges toward black.
fn downscale(src: &[u8], size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    if size == 0 {
        return out;
    }
    let scale = SIZE as f64 / size as f64; // source pixels per destination pixel
    for y in 0..size {
        let y0 = y as f64 * scale;
        let y1 = (y + 1) as f64 * scale;
        let sy0 = y0.floor() as usize;
        let sy1 = (y1.ceil() as usize).min(SIZE);
        for x in 0..size {
            let x0 = x as f64 * scale;
            let x1 = (x + 1) as f64 * scale;
            let sx0 = x0.floor() as usize;
            let sx1 = (x1.ceil() as usize).min(SIZE);
            let mut acc = [0f64; 4];
            let mut wsum = 0f64;
            for sy in sy0..sy1 {
                let wy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                for sx in sx0..sx1 {
                    let wx = ((sx + 1) as f64).min(x1) - (sx as f64).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let si = (sy * SIZE + sx) * 4;
                    let a = src[si + 3] as f64 / 255.0;
                    for c in 0..3 {
                        acc[c] += src[si + c] as f64 * a * w;
                    }
                    acc[3] += a * w;
                    wsum += w;
                }
            }
            let di = (y * size + x) * 4;
            if wsum > 0.0 {
                let alpha = acc[3] / wsum;
                if alpha > 0.0 {
                    for c in 0..3 {
                        out[di + c] = ((acc[c] / wsum) / alpha).round().clamp(0.0, 255.0) as u8;
                    }
                }
                out[di + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn encode_png(rgba: &[u8], size: usize) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(size as u32, size as u32, rgba.to_vec()).ok_or("bad RGBA buffer")?;
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut cursor, image::ImageFormat::Png).map_err(|e| format!("PNG encode: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_is_full_bleed_opaque_square() {
        let mut buf = vec![0u8; SIZE * SIZE * 4];
        draw_tile(&mut buf);
        assert!(buf.chunks_exact(4).all(|p| p[3] == 255), "the icon must be fully opaque (no transparent corners)");
        let px = |x: usize, y: usize| {
            let i = (y * SIZE + x) * 4;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        assert_eq!(px(0, 0), [BG_TOP[0], BG_TOP[1], BG_TOP[2], 255], "top-left corner is the opaque top gradient colour");
        assert_eq!(px(SIZE - 1, 0), [BG_TOP[0], BG_TOP[1], BG_TOP[2], 255]);
        assert_eq!(px(0, SIZE - 1), [BG_BOTTOM[0], BG_BOTTOM[1], BG_BOTTOM[2], 255], "bottom corners are the bottom gradient colour");
        assert_eq!(px(SIZE - 1, SIZE - 1), [BG_BOTTOM[0], BG_BOTTOM[1], BG_BOTTOM[2], 255]);
        assert!(px(SIZE / 2, 0)[1] > 200, "top edge is green tile colour, not a dark fringe: {:?}", px(SIZE / 2, 0));
        // Clean gradient only: every pixel in a row is identical (no border ring that could
        // alias into a dotted/broken line at small icon sizes).
        for y in 0..SIZE {
            let first = px(0, y);
            assert!((0..SIZE).all(|x| px(x, y) == first), "row {y} must be a uniform gradient colour: {:?} vs {:?}", px(SIZE / 2, y), first);
        }
    }

    #[test]
    fn downscale_keeps_every_size_a_symmetric_opaque_square() {
        let mut buf = vec![0u8; SIZE * SIZE * 4];
        draw_tile(&mut buf);
        for size in [128usize, 64, 48, 32, 16] {
            let out = downscale(&buf, size);
            assert_eq!(out.len(), size * size * 4);
            assert!(out.chunks_exact(4).all(|p| p[3] == 255), "size {size}: fully opaque");
            let px = |x: usize, y: usize| {
                let i = (y * size + x) * 4;
                [out[i], out[i + 1], out[i + 2]]
            };
            let tl = px(0, 0);
            let tr = px(size - 1, 0);
            let bl = px(0, size - 1);
            let br = px(size - 1, size - 1);
            assert_eq!(tl, tr, "size {size}: top corners match (no horizontal crop/stretch)");
            assert_eq!(bl, br, "size {size}: bottom corners match (no horizontal crop/stretch)");
            assert!(tl[1] > 200 && bl[1] > 120, "size {size}: corners keep the green gradient, never black: {tl:?} {bl:?}");
        }
        // 48 is not a divisor of 256: the old integer box filter cropped 16 px of the source.
        let out = downscale(&buf, 48);
        let top_left = [out[0], out[1], out[2]];
        let i = 47 * 4;
        let top_right = [out[i], out[i + 1], out[i + 2]];
        assert_eq!(top_left, top_right, "48px row is left/right symmetric");
    }
}
