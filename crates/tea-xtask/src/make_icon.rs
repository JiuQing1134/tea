//! Generates the Tea application icon: a full-bleed opaque mint-green square tile
//! (alpha = 255 everywhere, no border ring, no transparent corners) with the hand-lettered
//! (script font) "Tea" wordmark.
//!
//! Every ICO frame is rendered natively at its target size (a supersampled 1024 px vector
//! master → exact area-average downscale), with a proportionally larger wordmark on the
//! smallest frames so the script stays crisp at 16–48 px. Small frames (16–128) are stored
//! as classic 32-bit BMP/DIB frames (bottom-up BGRA + an all-opaque AND mask) so classic
//! GDI / GDI+ consumers can read them too; the 256 px frame is stored as PNG. Writes
//! `crates/tea-native/icons/{icon.png, icon-128.png, icon-32.png, icon.ico}` — the same
//! icon used by the window, exe resource, installer and uninstaller. (The in-app brand mark
//! is the borderless "Tea" wordmark painted live by `tea-native/src/icons.rs`.)

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::path::{Path, PathBuf};

/// Supersampled master canvas; every ICO frame is area-averaged down from it.
const MASTER: usize = 1024;

/// ICO frame sizes, largest first. 256 is stored as PNG; the rest are 32-bit BMP/DIB
/// frames (so 125% DPI surfaces get exact frames: 20 px small icons, 40 px Start menu,
/// 64 px medium, 128 px large).
pub const FRAME_SIZES: &[usize] = &[256, 128, 96, 64, 48, 40, 32, 24, 20, 16];

/// Upper size bound of the small tier (larger wordmark for legibility) and mid tier.
const SMALL_MAX: usize = 24;
const MID_MAX: usize = 48;

/// "Tea" ink width as a fraction of the tile edge, indexed by size tier (small ≤ 24 px,
/// mid 25–48 px, large ≥ 49 px).
const FRACTIONS: [f32; 3] = [0.76, 0.70, 0.66];

/// Tier index into [`FRACTIONS`] for an icon frame `size`.
fn tier(size: usize) -> usize {
    if size <= SMALL_MAX {
        0
    } else if size <= MID_MAX {
        1
    } else {
        2
    }
}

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

// Mint-green tile palette. The gradient starts at a clearly saturated mint (not near-white)
// so the full-bleed square keeps a visible edge on light surfaces: the previous #EAF8ED
// top blended into the light-green Windows 11 Start menu background and made the icon look
// inset with a white ring around it.
const BG_TOP: [u8; 3] = [0xc2, 0xe9, 0xcf];
const BG_BOTTOM: [u8; 3] = [0x86, 0xce, 0xa1];
const INK: [u8; 3] = [0x14, 0x53, 0x2d];

/// Extra letter spacing per glyph gap, as a fraction of the ab_glyph px scale (1.5 px at
/// the original 128 px scale).
const SPACING_RATIO: f32 = 1.5 / 128.0;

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

/// Paint the icon background as a **full-bleed opaque square** (`MASTER` × `MASTER`,
/// alpha = 255 everywhere) with a clean vertical green gradient and **no border ring**.
/// (The old rounded tile sat on a transparent background and its non-premultiplied
/// downscale left a dark fringe behind the four corners; keeping the tile opaque and
/// borderless avoids both the black corners and the dotted ring other sizes once showed.)
fn draw_tile(buf: &mut [u8]) {
    let inv = 1.0 / (MASTER as f32 - 1.0);
    for y in 0..MASTER {
        let t = (y as f32 * inv).clamp(0.0, 1.0);
        let col = [
            lerp(BG_TOP[0] as f32, BG_BOTTOM[0] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[1] as f32, BG_BOTTOM[1] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[2] as f32, BG_BOTTOM[2] as f32, t).round().clamp(0.0, 255.0) as u8,
        ];
        for x in 0..MASTER {
            let idx = (y * MASTER + x) * 4;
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

/// Ink bounding box of `text` laid out from the origin at `scale` (ab_glyph `PxScale` =
/// line height in px) with `spacing` extra px between glyphs.
#[derive(Debug, Clone, Copy)]
struct InkBox {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

fn ink_box(font: &FontVec, text: &str, scale: f32, spacing: f32) -> Option<InkBox> {
    let scaled = font.as_scaled(PxScale::from(scale));
    let mut pen = 0.0f32;
    let mut b = InkBox { min_x: f32::INFINITY, min_y: f32::INFINITY, max_x: f32::NEG_INFINITY, max_y: f32::NEG_INFINITY };
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let gb = outlined.px_bounds();
            b.min_x = b.min_x.min(gb.min.x);
            b.min_y = b.min_y.min(gb.min.y);
            b.max_x = b.max_x.max(gb.max.x);
            b.max_y = b.max_y.max(gb.max.y);
        }
        pen += scaled.h_advance(id) + spacing;
    }
    b.min_x.is_finite().then_some(b)
}

/// Draw `text` on the `MASTER` canvas with its **ink box** centred on the tile and its ink
/// width equal to `ink_width` px. (Script fonts have large ascent/descent metrics, so
/// centring the ink box — not the advance box — is what makes the word look centred.)
fn draw_text(buf: &mut [u8], font: &FontVec, text: &str, ink_width: f32) -> Result<(), String> {
    const PROBE: f32 = 200.0;
    let probe = ink_box(font, text, PROBE, SPACING_RATIO * PROBE).ok_or_else(|| format!("font has no visible glyphs for {text:?}"))?;
    let scale = PROBE * ink_width / (probe.max_x - probe.min_x);
    let spacing = SPACING_RATIO * scale;
    let bounds = ink_box(font, text, scale, spacing).ok_or_else(|| format!("font has no visible glyphs for {text:?}"))?;
    let dx = MASTER as f32 / 2.0 - (bounds.min_x + bounds.max_x) / 2.0;
    let dy = MASTER as f32 / 2.0 - (bounds.min_y + bounds.max_y) / 2.0;
    let scaled = font.as_scaled(PxScale::from(scale));
    let mut pen = 0.0f32;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen + dx, dy));
        pen += scaled.h_advance(id) + spacing;
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && py >= 0 && (px as usize) < MASTER && (py as usize) < MASTER {
                    let idx = (py as usize * MASTER + px as usize) * 4;
                    blend(buf, idx, INK, coverage);
                }
            });
        }
    }
    Ok(())
}

/// One supersampled master: gradient tile + "Tea" wordmark whose ink width is `frac` of
/// the tile edge.
fn render_master(font: &FontVec, frac: f32) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; MASTER * MASTER * 4];
    draw_tile(&mut buf);
    draw_text(&mut buf, font, "Tea", MASTER as f32 * frac)?;
    Ok(buf)
}

/// Area-average downscale of a `src_size`×`src_size` RGBA buffer to `size`×`size` (exact
/// fractional pixel coverage + premultiplied alpha). The original integer box filter was
/// only correct for power-of-two targets: for 48 px it sampled only a 240×240 corner of
/// the 256 px master (256 / 48 = 5), cropping the right/bottom edges and breaking the
/// square shape; averaging non-premultiplied RGBA also darkened transparent edges toward
/// black.
fn downscale(src: &[u8], src_size: usize, size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    if size == 0 || src_size == 0 {
        return out;
    }
    let scale = src_size as f64 / size as f64; // source pixels per destination pixel
    for y in 0..size {
        let y0 = y as f64 * scale;
        let y1 = (y + 1) as f64 * scale;
        let sy0 = y0.floor() as usize;
        let sy1 = (y1.ceil() as usize).min(src_size);
        for x in 0..size {
            let x0 = x as f64 * scale;
            let x1 = (x + 1) as f64 * scale;
            let sx0 = x0.floor() as usize;
            let sx1 = (x1.ceil() as usize).min(src_size);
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
                    let si = (sy * src_size + sx) * 4;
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

/// A classic 32-bit BMP/DIB icon frame: a 40-byte BITMAPINFOHEADER with `biHeight = 2 ×
/// size` (XOR bitmap + AND mask), a bottom-up BGRA XOR bitmap, then an all-zero (fully
/// opaque) 1-bit AND mask padded to 32-bit rows. Windows requires non-256 ICO frames to be
/// DIBs for classic GDI / GDI+ consumers (`System.Drawing.Icon` rejects PNG frames below
/// 256 px).
fn dib_frame(rgba: &[u8], size: usize) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4;
    let mask_size = mask_row * size;
    let xor_size = size * size * 4;
    let mut out = Vec::with_capacity(40 + xor_size + mask_size);
    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((xor_size + mask_size) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // x pixels per metre
    out.extend_from_slice(&0u32.to_le_bytes()); // y pixels per metre
    out.extend_from_slice(&0u32.to_le_bytes()); // colours used
    out.extend_from_slice(&0u32.to_le_bytes()); // important colours
                                                // XOR bitmap: bottom-up, BGRA (the 4th byte is alpha for 32bpp frames).
    for y in (0..size).rev() {
        for x in 0..size {
            let i = (y * size + x) * 4;
            out.push(rgba[i + 2]);
            out.push(rgba[i + 1]);
            out.push(rgba[i]);
            out.push(rgba[i + 3]);
        }
    }
    // AND mask: all zero (opaque); 32bpp frames use the alpha channel for transparency.
    out.extend(std::iter::repeat_n(0u8, mask_size));
    out
}

/// Assemble an ICO file from `(size, payload)` frames (payload = PNG or DIB bytes).
fn ico_bytes(frames: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * frames.len() as u32;
    for (size, payload) in frames {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // palette count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += payload.len() as u32;
    }
    for (_, payload) in frames {
        out.extend_from_slice(payload);
    }
    out
}

/// One rendered icon frame: size in px, raw RGBA pixels, and its ICO payload bytes (PNG
/// for 256 px, BMP/DIB for the smaller sizes).
struct Frame {
    size: usize,
    rgba: Vec<u8>,
    payload: Vec<u8>,
}

/// Render every ICO frame from the vector masters: each tier's supersampled master is
/// area-averaged straight to the target size, so glyph edges are crisp (no blow-up from a
/// small downscale) at every size Windows may pick.
fn render_frames(font: &FontVec) -> Result<Vec<Frame>, String> {
    let mut masters = Vec::with_capacity(FRACTIONS.len());
    for &frac in &FRACTIONS {
        masters.push(render_master(font, frac)?);
    }
    let mut frames = Vec::with_capacity(FRAME_SIZES.len());
    for &size in FRAME_SIZES {
        let rgba = downscale(&masters[tier(size)], MASTER, size);
        let payload = if size >= 256 { encode_png(&rgba, size)? } else { dib_frame(&rgba, size) };
        frames.push(Frame { size, rgba, payload });
    }
    Ok(frames)
}

fn icons_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("crates").join("tea-native").join("icons"))
        .unwrap_or_else(|| PathBuf::from("crates/tea-native/icons"))
}

pub fn run() -> Result<(), String> {
    let font = load_font()?;
    let frames = render_frames(&font)?;

    let dir = icons_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    for (name, size) in [("icon.png", 256usize), ("icon-128.png", 128), ("icon-32.png", 32)] {
        let frame = frames.iter().find(|f| f.size == size).ok_or_else(|| format!("missing {size}px frame"))?;
        let png = encode_png(&frame.rgba, size)?;
        std::fs::write(dir.join(name), png).map_err(|e| e.to_string())?;
    }
    let ico: Vec<(usize, Vec<u8>)> = frames.iter().map(|f| (f.size, f.payload.clone())).collect();
    std::fs::write(dir.join("icon.ico"), ico_bytes(&ico)).map_err(|e| format!("write icon.ico: {e}"))?;
    let sizes = FRAME_SIZES.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(",");
    println!("icons written to {} (icon.png 256, icon-128.png, icon-32.png, icon.ico [{sizes}; 16–128 BMP/DIB, 256 PNG])", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile_only() -> Vec<u8> {
        let mut buf = vec![0u8; MASTER * MASTER * 4];
        draw_tile(&mut buf);
        buf
    }

    fn px(rgba: &[u8], size: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * size + x) * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    /// Bounding box `(x0, y0, x1, y1)` of the wordmark ink (pixels clearly darker than
    /// every gradient colour, whose red channel stays ≥ 0x86 = 134).
    fn ink_bbox(rgba: &[u8], size: usize) -> Option<(usize, usize, usize, usize)> {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
        for y in 0..size {
            for x in 0..size {
                if rgba[(y * size + x) * 4] < 110 {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
        }
        (x0 != usize::MAX).then_some((x0, y0, x1, y1))
    }

    #[test]
    fn tile_is_full_bleed_opaque_square() {
        let buf = tile_only();
        assert!(buf.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "the icon must be fully opaque (no transparent corners)");
        let corner = |x: usize, y: usize| px(&buf, MASTER, x, y);
        assert_eq!(corner(0, 0), [BG_TOP[0], BG_TOP[1], BG_TOP[2], 255], "top-left corner is the opaque top gradient colour");
        assert_eq!(corner(MASTER - 1, 0), [BG_TOP[0], BG_TOP[1], BG_TOP[2], 255]);
        assert_eq!(corner(0, MASTER - 1), [BG_BOTTOM[0], BG_BOTTOM[1], BG_BOTTOM[2], 255], "bottom corners are the bottom gradient colour");
        assert_eq!(corner(MASTER - 1, MASTER - 1), [BG_BOTTOM[0], BG_BOTTOM[1], BG_BOTTOM[2], 255]);
        // Clean gradient only: every pixel in a row is identical (no border ring that could
        // alias into a dotted/broken line at small icon sizes).
        for y in 0..MASTER {
            let first = corner(0, y);
            assert!((0..MASTER).all(|x| corner(x, y) == first), "row {y} must be a uniform gradient colour");
        }
        // The top of the tile stays visibly darker than white / the light-green Start menu
        // background (~#E5FBE8) so the square has a clear edge everywhere.
        assert!(BG_TOP[0] <= 0xc8 && BG_TOP[1] <= 0xec, "top gradient must not blend into light backgrounds: {BG_TOP:?}");
    }

    #[test]
    fn wordmark_stays_inside_the_tile_at_every_tier() {
        let font = match load_font() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipping wordmark test: {e}");
                return;
            }
        };
        for (t, &frac) in FRACTIONS.iter().enumerate() {
            let master = render_master(&font, frac).unwrap();
            assert!(master.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "tier {t}: wordmark keeps the tile opaque");
            let (x0, y0, x1, y1) = ink_bbox(&master, MASTER).expect("wordmark ink is drawn");
            assert!(x0 > (MASTER as f32 * 0.08) as usize && x1 < (MASTER as f32 * 0.92) as usize, "tier {t}: ink fits horizontally: {x0}..{x1}");
            assert!(y0 > (MASTER as f32 * 0.15) as usize && y1 < (MASTER as f32 * 0.85) as usize, "tier {t}: ink fits vertically: {y0}..{y1}");
            // centring: the ink box centre sits on the tile centre (within 2 % of the tile).
            let cx = (x0 + x1) as f32 / 2.0 / MASTER as f32;
            let cy = (y0 + y1) as f32 / 2.0 / MASTER as f32;
            assert!((cx - 0.5).abs() < 0.02, "tier {t}: ink centre x {cx}");
            assert!((cy - 0.5).abs() < 0.02, "tier {t}: ink centre y {cy}");
            let w = (x1 - x0 + 1) as f32 / MASTER as f32;
            assert!((w - frac).abs() < 0.06, "tier {t}: core ink width {w} close to target {frac}");
        }
    }

    #[test]
    fn downscale_keeps_every_size_symmetric_and_uncropped() {
        let buf = tile_only();
        for &size in FRAME_SIZES {
            let out = downscale(&buf, MASTER, size);
            assert_eq!(out.len(), size * size * 4);
            assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "size {size}: fully opaque");
            let tl = px(&out, size, 0, 0);
            let tr = px(&out, size, size - 1, 0);
            let bl = px(&out, size, 0, size - 1);
            let br = px(&out, size, size - 1, size - 1);
            for c in 0..3 {
                assert!((tl[c] as i32 - tr[c] as i32).abs() <= 1, "size {size}: top corners match (no horizontal crop)");
                assert!((bl[c] as i32 - br[c] as i32).abs() <= 1, "size {size}: bottom corners match (no horizontal crop)");
            }
            assert!(tl[1] > 200 && bl[1] > 150, "size {size}: corners keep the green gradient, never black: {tl:?} {bl:?}");
            // 48 is not a divisor of 1024/256 history: the old integer box filter cropped
            // 16 px of the source; every row must stay uniform across the full width.
            let first = px(&out, size, 0, size / 2);
            assert!(
                (0..size).all(|x| {
                    let p = px(&out, size, x, size / 2);
                    (0..3).all(|c| (p[c] as i32 - first[c] as i32).abs() <= 1)
                }),
                "size {size}: gradient row is not cropped"
            );
        }
    }

    #[test]
    fn ico_frames_are_crisp_opaque_and_standard_bmp_dib() {
        let font = match load_font() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipping ico frame test: {e}");
                return;
            }
        };
        let frames = render_frames(&font).unwrap();
        assert_eq!(frames.iter().map(|f| f.size).collect::<Vec<_>>(), FRAME_SIZES, "frame sizes are in FRAME_SIZES order");
        for f in &frames {
            let n = f.size;
            assert!(f.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{n}px frame must be fully opaque");
            let tl = px(&f.rgba, n, 0, 0);
            let br = px(&f.rgba, n, n - 1, n - 1);
            assert!(tl[1] > tl[0] + 10 && tl[1] > tl[2] + 10, "{n}px top-left must be mint green: {tl:?}");
            assert!(br[1] > br[0] + 10 && br[1] > br[2] + 10, "{n}px bottom-right must be mint green: {br:?}");
            let (x0, y0, x1, y1) = ink_bbox(&f.rgba, n).unwrap_or_else(|| panic!("{n}px frame must contain the wordmark ink"));
            assert!(x0 >= 1 && x1 + 1 < n && y0 >= 1 && y1 + 1 < n, "{n}px wordmark must stay inside the tile, got ({x0},{y0})..({x1},{y1})");
            let got = (x1 - x0 + 1) as f32 / n as f32;
            let want = FRACTIONS[tier(n)];
            assert!((got - want).abs() < 0.14, "{n}px wordmark core width {got:.2} should be close to {want}");
            if n >= 256 {
                assert_eq!(&f.payload[..8], b"\x89PNG\r\n\x1a\n", "256px frame is PNG");
                let img = image::load_from_memory(&f.payload).unwrap().to_rgba8();
                assert_eq!((img.width(), img.height()), (256, 256));
                assert!(img.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == 255), "256px PNG stays opaque");
            } else {
                let h = &f.payload;
                assert_eq!(u32::from_le_bytes(h[0..4].try_into().unwrap()), 40, "{n}px DIB header size");
                assert_eq!(i32::from_le_bytes(h[4..8].try_into().unwrap()), n as i32, "{n}px DIB width");
                assert_eq!(i32::from_le_bytes(h[8..12].try_into().unwrap()), 2 * n as i32, "{n}px DIB height (XOR+AND)");
                assert_eq!(u16::from_le_bytes(h[12..14].try_into().unwrap()), 1, "{n}px DIB planes");
                assert_eq!(u16::from_le_bytes(h[14..16].try_into().unwrap()), 32, "{n}px DIB bpp");
                assert_eq!(u32::from_le_bytes(h[16..20].try_into().unwrap()), 0, "{n}px DIB BI_RGB");
                let mask_row = n.div_ceil(32) * 4;
                let xor = n * n * 4;
                let mask = mask_row * n;
                assert_eq!(u32::from_le_bytes(h[20..24].try_into().unwrap()) as usize, xor + mask, "{n}px DIB image size");
                assert_eq!(h.len(), 40 + xor + mask, "{n}px DIB payload length");
                // bottom-up BGRA: the first stored pixel is the image's bottom-left pixel.
                let p = &h[40..44];
                let bl = px(&f.rgba, n, 0, n - 1);
                assert_eq!([p[2], p[1], p[0], p[3]], bl, "{n}px DIB bottom-left pixel is BGRA");
                assert!(h[40..40 + xor].as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{n}px DIB alpha channel is opaque");
                assert!(h[40 + xor..].iter().all(|&b| b == 0), "{n}px AND mask is all-opaque (zero)");
            }
        }

        // The assembled ICO directory lists every frame at its payload offset.
        let payloads: Vec<(usize, Vec<u8>)> = frames.iter().map(|f| (f.size, f.payload.clone())).collect();
        let ico = ico_bytes(&payloads);
        assert_eq!(u16::from_le_bytes(ico[0..2].try_into().unwrap()), 0, "ICO reserved");
        assert_eq!(u16::from_le_bytes(ico[2..4].try_into().unwrap()), 1, "ICO type");
        assert_eq!(u16::from_le_bytes(ico[4..6].try_into().unwrap()) as usize, FRAME_SIZES.len());
        let mut off = 6 + 16 * FRAME_SIZES.len();
        for (i, &size) in FRAME_SIZES.iter().enumerate() {
            let e = &ico[6 + i * 16..6 + (i + 1) * 16];
            let dim = if size >= 256 { 0u8 } else { size as u8 };
            assert_eq!((e[0], e[1]), (dim, dim), "ICO entry {i} width/height");
            assert_eq!(u16::from_le_bytes(e[4..6].try_into().unwrap()), 1, "ICO entry {i} planes");
            assert_eq!(u16::from_le_bytes(e[6..8].try_into().unwrap()), 32, "ICO entry {i} bpp");
            let len = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
            let ofs = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
            assert_eq!(ofs, off, "ICO entry {i} offset");
            assert_eq!(len, payloads[i].1.len(), "ICO entry {i} length");
            off += len;
        }
        assert_eq!(off, ico.len(), "ICO directory + payloads cover the whole file");
    }
}

#[cfg(test)]
#[path = "props_icon.rs"]
mod props_icon;
