//! Branded bitmap art for the Windows NSIS installer (generated with Rust only —
//! `ab_glyph` for text, hand-written 24-bit BMP writer, no external image tools):
//!
//! - `installer-header.bmp`  (300x114, shown at 150x57 logical px) — mint header strip
//!   with the green script-"Tea" tile and the Tessera wordmark, used on every page of
//!   the installer and uninstaller.
//! - `installer-welcome.bmp` (328x628, shown at 164x314 logical px) — green gradient
//!   side panel for the Welcome and Finish pages: Tea tile, wordmark, tagline, version
//!   and project URL, with soft tea-leaf decorations.
//!
//! The bitmaps are rendered at 2x so they stay crisp on 125%/150% HiDPI displays
//! (MUI2 stretches them to the header / welcome control with `FitControl`).

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::path::Path;

// Palette (matches the app's green "Tea" brand tokens).
const PAGE_BG: [u8; 3] = [0xea, 0xf8, 0xed];
const TILE_TOP: [u8; 3] = [0xea, 0xf8, 0xed];
const TILE_BOTTOM: [u8; 3] = [0x9f, 0xd9, 0xb2];
const BORDER: [u8; 3] = [0x3f, 0x8f, 0x5c];
const INK: [u8; 3] = [0x14, 0x53, 0x2d];
const PRIMARY: [u8; 3] = [0x25, 0x6b, 0x41];
const LEAF: [u8; 3] = [0x6f, 0xb8, 0x8a];

/// `(width, height)` of the 2x header bitmap (150x57 logical).
pub const HEADER_SIZE: (usize, usize) = (300, 114);
/// `(width, height)` of the 2x welcome/finish side panel (164x314 logical).
pub const WELCOME_SIZE: (usize, usize) = (328, 628);

// ------------------------------------------------------------------ fonts

#[cfg(target_os = "windows")]
const BOLD_CANDIDATES: &[&str] = &[
    "C:/Windows/Fonts/segoeuib.ttf",
    "C:/Windows/Fonts/seguisb.ttf",
    "C:/Windows/Fonts/arialbd.ttf",
    "C:/Windows/Fonts/tahomabd.ttf",
];
#[cfg(target_os = "windows")]
const REGULAR_CANDIDATES: &[&str] = &[
    "C:/Windows/Fonts/segoeui.ttf",
    "C:/Windows/Fonts/segoeuisl.ttf",
    "C:/Windows/Fonts/arial.ttf",
    "C:/Windows/Fonts/tahoma.ttf",
];
#[cfg(target_os = "macos")]
const BOLD_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
];
#[cfg(target_os = "macos")]
const REGULAR_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
];
#[cfg(all(unix, not(target_os = "macos")))]
const BOLD_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf",
];
#[cfg(all(unix, not(target_os = "macos")))]
const REGULAR_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
];

fn load_first(candidates: &[&str]) -> Option<FontVec> {
    for p in candidates {
        if let Ok(bytes) = std::fs::read(p) {
            if let Ok(f) = FontVec::try_from_vec(bytes) {
                return Some(f);
            }
        }
    }
    None
}

// ------------------------------------------------------------------ canvas

/// Opaque RGB canvas (row-major) with alpha-blended drawing helpers.
struct Canvas {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize, bg: [u8; 3]) -> Self {
        let mut rgb = Vec::with_capacity(w * h * 3);
        for _ in 0..(w * h) {
            rgb.extend_from_slice(&bg);
        }
        Self { w, h, rgb }
    }

    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 3;
        for c in 0..3 {
            let d = self.rgb[i + c] as f32;
            let s = color[c] as f32;
            self.rgb[i + c] = (s * a + d * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        }
    }

    fn put(&mut self, x: usize, y: usize, color: [u8; 3]) {
        let i = (y * self.w + x) * 3;
        self.rgb[i..i + 3].copy_from_slice(&color);
    }

    /// Vertical 3-stop gradient (top → mid → bottom).
    fn vertical_gradient(&mut self, top: [u8; 3], mid: [u8; 3], bottom: [u8; 3]) {
        for y in 0..self.h {
            let t = y as f32 / (self.h.max(2) - 1) as f32;
            let col = if t < 0.5 {
                lerp3(top, mid, t * 2.0)
            } else {
                lerp3(mid, bottom, (t - 0.5) * 2.0)
            };
            for x in 0..self.w {
                self.put(x, y, col);
            }
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, color: [u8; 3], alpha: f32) {
        let x0 = ((cx - r - 1.0).floor() as i32).max(0);
        let x1 = ((cx + r + 1.0).ceil() as i32).min(self.w as i32 - 1);
        let y0 = ((cy - r - 1.0).floor() as i32).max(0);
        let y1 = ((cy + r + 1.0).ceil() as i32).min(self.h as i32 - 1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt() - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov * alpha);
                }
            }
        }
    }

    /// A stylised tea leaf: a lens shape (intersection of two circles) with a midrib.
    fn leaf(&mut self, cx: f32, cy: f32, half_len: f32, half_w: f32, angle_deg: f32, color: [u8; 3], alpha: f32) {
        let (sin, cos) = angle_deg.to_radians().sin_cos();
        let r = (half_len * half_len + half_w * half_w) / (2.0 * half_w.max(0.5));
        let a = r - half_w; // circle centre offset (perpendicular to the leaf axis)
        let ext = half_len + 2.0;
        let x0 = ((cx - ext).floor() as i32).max(0);
        let x1 = ((cx + ext).ceil() as i32).min(self.w as i32 - 1);
        let y0 = ((cy - ext).floor() as i32).max(0);
        let y1 = ((cy + ext).ceil() as i32).min(self.h as i32 - 1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let lx = dx * cos + dy * sin;
                let ly = -dx * sin + dy * cos;
                let d1 = (lx * lx + (ly - a) * (ly - a)).sqrt() - r;
                let d2 = (lx * lx + (ly + a) * (ly + a)).sqrt() - r;
                let d = d1.max(d2);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov * alpha);
                }
                // midrib: a lighter line along the leaf axis
                if lx.abs() < half_len * 0.82 {
                    let thick = (half_w * 0.10).max(0.8);
                    let vc = (thick / 2.0 + 0.5 - ly.abs()).clamp(0.0, 1.0);
                    if vc > 0.0 {
                        self.blend(x, y, [0xff, 0xff, 0xff], vc * alpha * 0.35);
                    }
                }
            }
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp3(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    [
        lerp(a[0] as f32, b[0] as f32, t).round().clamp(0.0, 255.0) as u8,
        lerp(a[1] as f32, b[1] as f32, t).round().clamp(0.0, 255.0) as u8,
        lerp(a[2] as f32, b[2] as f32, t).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Signed distance to a rounded square of half-size `half` and corner radius `r`
/// (negative inside); `(px, py)` is relative to the tile centre.
fn sd_round_rect(px: f32, py: f32, half: f32, r: f32) -> f32 {
    let qx = px.abs() - (half - r);
    let qy = py.abs() - (half - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Paint the green "Tea" tile (rounded square, vertical gradient, border, soft
/// shadow; the script word is added separately with [`draw_tea_tile`]).
fn paint_tile(canvas: &mut Canvas, x0: f32, y0: f32, size: f32) {
    let cx = x0 + size / 2.0;
    let cy = y0 + size / 2.0;
    let half = size / 2.0;
    let radius = size * 0.215;
    let border_w = (size * 0.028).max(1.2);
    let blur = size * 0.12;
    let sh_dy = size * 0.035;
    let lo_x = ((cx - half - blur).floor() as i32).max(0);
    let hi_x = ((cx + half + blur).ceil() as i32).min(canvas.w as i32 - 1);
    let lo_y = ((cy - half - blur + sh_dy).floor() as i32).max(0);
    let hi_y = ((cy + half + blur + sh_dy).ceil() as i32).min(canvas.h as i32 - 1);
    // Soft shadow first.
    for y in lo_y..=hi_y {
        for x in lo_x..=hi_x {
            let d = sd_round_rect(x as f32 + 0.5 - cx, y as f32 + 0.5 - (cy + sh_dy), half, radius);
            if d > 0.0 && d < blur {
                let t = 1.0 - d / blur;
                canvas.blend(x, y, INK, 0.16 * t * t);
            }
        }
    }
    // Tile body + border ring.
    for y in lo_y..=hi_y {
        for x in lo_x..=hi_x {
            let d = sd_round_rect(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, half, radius);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let t = ((y as f32 + 0.5 - y0) / size).clamp(0.0, 1.0);
                canvas.blend(x, y, lerp3(TILE_TOP, TILE_BOTTOM, t), cov);
                let ring = (d + border_w).clamp(0.0, 1.0);
                if ring > 0.0 {
                    canvas.blend(x, y, BORDER, cov * ring * 0.95);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ text

#[derive(Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Left,
    Center,
}

fn advance(font: &FontVec, text: &str, px: f32, spacing: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let mut pen = 0.0f32;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        pen += scaled.h_advance(id) + spacing;
    }
    pen
}

/// Ink bounding box `(min_x, min_y, max_x, max_y)` of `text` laid out from `(0, 0)`
/// (baseline at y=0), or `None` when the text has no visible glyphs.
fn ink_bounds(font: &FontVec, text: &str, px: f32, spacing: f32) -> Option<(f32, f32, f32, f32)> {
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let mut pen = 0.0f32;
    let mut b = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let gb = outlined.px_bounds();
            b.0 = b.0.min(gb.min.x);
            b.1 = b.1.min(gb.min.y);
            b.2 = b.2.max(gb.max.x);
            b.3 = b.3.max(gb.max.y);
        }
        pen += scaled.h_advance(id) + spacing;
    }
    if b.0.is_finite() {
        Some(b)
    } else {
        None
    }
}

/// Draw `text` with its ink box centred on `(cx, cy)`. Returns the ink width.
fn draw_text_centered(
    canvas: &mut Canvas,
    font: &FontVec,
    text: &str,
    cx: f32,
    cy: f32,
    px: f32,
    color: [u8; 3],
    alpha: f32,
    spacing: f32,
) -> f32 {
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let mut pen = 0.0f32;
    let mut glyphs = Vec::new();
    let mut ink = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            ink.0 = ink.0.min(b.min.x);
            ink.1 = ink.1.min(b.min.y);
            ink.2 = ink.2.max(b.max.x);
            ink.3 = ink.3.max(b.max.y);
        }
        glyphs.push((id, pen));
        pen += scaled.h_advance(id) + spacing;
    }
    if !ink.0.is_finite() {
        return 0.0;
    }
    let dx = cx - (ink.0 + ink.2) / 2.0;
    let dy = cy - (ink.1 + ink.3) / 2.0;
    for (id, adv) in glyphs {
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(adv + dx, dy));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let x = bounds.min.x as i32 + gx as i32;
                let y = bounds.min.y as i32 + gy as i32;
                canvas.blend(x, y, color, coverage * alpha);
            });
        }
    }
    ink.2 - ink.0
}

/// Draw text left-aligned at `x` with its ink vertically centred on `cy`.
fn draw_text_left(
    canvas: &mut Canvas,
    font: &FontVec,
    text: &str,
    x: f32,
    cy: f32,
    px: f32,
    color: [u8; 3],
    alpha: f32,
    spacing: f32,
) -> f32 {
    let Some((min_x, min_y, max_x, max_y)) = ink_bounds(font, text, px, spacing) else {
        return 0.0;
    };
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let dy = cy - (min_y + max_y) / 2.0;
    let dx = x - min_x;
    let mut pen = 0.0f32;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(pen + dx, dy));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let gx_i = bounds.min.x as i32 + gx as i32;
                let gy_i = bounds.min.y as i32 + gy as i32;
                canvas.blend(gx_i, gy_i, color, coverage * alpha);
            });
        }
        pen += scaled.h_advance(id) + spacing;
    }
    max_x - min_x
}

/// Draw the script "Tea" word centred inside the tile at `(x0, y0, size)`.
fn draw_tea_tile(canvas: &mut Canvas, script: &FontVec, x0: f32, y0: f32, size: f32) {
    paint_tile(canvas, x0, y0, size);
    let cx = x0 + size / 2.0;
    let cy = y0 + size / 2.0;
    draw_text_centered(canvas, script, "Tea", cx, cy + size * 0.015, size * 0.50, INK, 1.0, size * 0.007);
}

/// Shrink `px` until `text` fits into `max_w` (never below 60% of the original size).
fn fit_px(font: &FontVec, text: &str, px: f32, spacing: f32, max_w: f32) -> f32 {
    let mut size = px;
    for _ in 0..10 {
        let w = match ink_bounds(font, text, size, spacing) {
            Some((a, _, b, _)) => b - a,
            None => 0.0,
        };
        if w <= max_w || size <= px * 0.6 {
            break;
        }
        size *= (max_w / w).clamp(0.8, 0.99);
    }
    size
}

// ------------------------------------------------------------------ BMP writer

/// Write an opaque 24-bit bottom-up uncompressed BMP (what NSIS `SetBrandingImage`
/// and nsDialogs expect).
fn write_bmp24(path: &Path, w: usize, h: usize, rgb: &[u8]) -> Result<(), String> {
    if rgb.len() != w * h * 3 {
        return Err(format!("bmp buffer size mismatch: {} != {w}x{h}x3", rgb.len()));
    }
    let row = (w * 3 + 3) & !3;
    let pad = row - w * 3;
    let img_size = row * h;
    let file_size = 54 + img_size;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(img_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // colours used
    out.extend_from_slice(&0u32.to_le_bytes()); // important colours
    for y in (0..h).rev() {
        for x in 0..w {
            let i = (y * w + x) * 3;
            out.push(rgb[i + 2]);
            out.push(rgb[i + 1]);
            out.push(rgb[i]);
        }
        out.extend(std::iter::repeat(0u8).take(pad));
    }
    std::fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

// ------------------------------------------------------------------ artwork

fn render_header(script: &FontVec, bold: &FontVec, regular: &FontVec) -> Canvas {
    let (w, h) = HEADER_SIZE;
    let mut c = Canvas::new(w, h, PAGE_BG);
    // Decorative leaves / dots on the right side (kept subtle so the strip stays airy).
    c.leaf(270.0, 30.0, 24.0, 8.0, -32.0, LEAF, 0.30);
    c.leaf(286.0, 82.0, 18.0, 6.2, 28.0, LEAF, 0.22);
    c.disc(250.0, 100.0, 3.0, LEAF, 0.28);
    c.disc(294.0, 16.0, 2.2, LEAF, 0.35);
    // Tea tile + wordmark + tagline.
    let tile = 66.0;
    let ty = (h as f32 - tile) / 2.0;
    draw_tea_tile(&mut c, script, 16.0, ty, tile);
    let tx = 16.0 + tile + 12.0;
    let max_w = w as f32 - tx - 12.0;
    let px_title = fit_px(bold, "Tessera", 38.0, 0.4, max_w);
    let px_tag = fit_px(regular, "Coding agent harness", 18.0, 0.2, max_w);
    draw_text_left(&mut c, bold, "Tessera", tx, 44.0, px_title, INK, 1.0, 0.4);
    draw_text_left(&mut c, regular, "Coding agent harness", tx + 1.0, 78.0, px_tag, PRIMARY, 0.95, 0.2);
    c
}

fn render_welcome(script: &FontVec, bold: &FontVec, regular: &FontVec, version: &str) -> Canvas {
    let (w, h) = WELCOME_SIZE;
    let mut c = Canvas::new(w, h, PAGE_BG);
    c.vertical_gradient([0xec, 0xf9, 0xef], [0xc9, 0xec, 0xd1], [0x93, 0xd3, 0xa8]);
    // Soft decorative leaves in the corners.
    c.leaf(292.0, 74.0, 74.0, 24.0, 34.0, [0xff, 0xff, 0xff], 0.22);
    c.leaf(238.0, 136.0, 42.0, 14.0, -22.0, [0xff, 0xff, 0xff], 0.16);
    c.leaf(36.0, 560.0, 92.0, 30.0, -28.0, INK, 0.10);
    c.leaf(92.0, 606.0, 46.0, 15.0, 30.0, INK, 0.08);
    c.disc(296.0, 186.0, 5.0, [0xff, 0xff, 0xff], 0.35);
    c.disc(26.0, 58.0, 4.0, [0xff, 0xff, 0xff], 0.30);
    let cx = w as f32 / 2.0;
    // Tea tile.
    let tile = 150.0;
    draw_tea_tile(&mut c, script, cx - tile / 2.0, 118.0, tile);
    // Wordmark + tagline.
    let max_w = w as f32 - 36.0;
    let px_brand = fit_px(bold, "Tessera", 62.0, 0.8, max_w);
    draw_text_centered(&mut c, bold, "Tessera", cx, 334.0, px_brand, INK, 1.0, 0.8);
    let px_tag = fit_px(regular, "Coding agent harness", 25.0, 0.3, max_w);
    draw_text_centered(&mut c, regular, "Coding agent harness", cx, 384.0, px_tag, PRIMARY, 1.0, 0.3);
    let px_sub = fit_px(regular, "Native desktop IDE  ·  Rust", 21.0, 0.2, max_w);
    draw_text_centered(&mut c, regular, "Native desktop IDE  ·  Rust", cx, 420.0, px_sub, [0x2f, 0x6f, 0x49], 0.95, 0.2);
    // Thin divider.
    for x in (cx - 36.0) as i32..=(cx + 36.0) as i32 {
        for y in 466..469 {
            c.blend(x, y, INK, 0.25);
        }
    }
    // Footer: version + project URL.
    let ver = format!("v{version}");
    draw_text_centered(&mut c, bold, &ver, cx, 556.0, 23.0, INK, 0.95, 0.4);
    let px_url = fit_px(regular, "github.com/JiuQing1134/tessera", 17.0, 0.1, max_w);
    draw_text_centered(&mut c, regular, "github.com/JiuQing1134/tessera", cx, 590.0, px_url, INK, 0.78, 0.1);
    c
}

/// Render `installer-header.bmp` and `installer-welcome.bmp` into `dir`.
pub fn generate(dir: &Path, version: &str) -> Result<(), String> {
    let script = super::make_icon::load_font().map_err(|e| format!("installer art: {e}"))?;
    let bold_opt = load_first(BOLD_CANDIDATES).or_else(|| load_first(REGULAR_CANDIDATES));
    let regular_opt = load_first(REGULAR_CANDIDATES).or_else(|| load_first(BOLD_CANDIDATES));
    let bold: &FontVec = bold_opt.as_ref().unwrap_or(&script);
    let regular: &FontVec = regular_opt.as_ref().unwrap_or(&script);
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let header = render_header(&script, bold, regular);
    write_bmp24(&dir.join("installer-header.bmp"), header.w, header.h, &header.rgb)?;
    let welcome = render_welcome(&script, bold, regular, version);
    write_bmp24(&dir.join("installer-welcome.bmp"), welcome.w, welcome.h, &welcome.rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_header_matches_dimensions() {
        let dir = std::env::temp_dir().join(format!("tessera_art_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rgb: Vec<u8> = (0..(3u32 * 2 * 3)).map(|i| (i % 251) as u8).collect();
        let p = dir.join("t.bmp");
        write_bmp24(&p, 3, 2, &rgb).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bytes[10..14].try_into().unwrap()), 54);
        assert_eq!(i32::from_le_bytes(bytes[18..22].try_into().unwrap()), 3);
        assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(bytes[28..30].try_into().unwrap()), 24);
        // 3 px * 3 bytes = 9 → padded to 12 bytes per row; 2 rows + 54 header.
        assert_eq!(bytes.len(), 54 + 12 * 2);
        // bottom-up: first stored pixel row is the last image row; BGR order.
        // The last image row (pixel index 3..6) is stored first, as BGR.
        assert_eq!(&bytes[54..57], &[rgb[9 + 2], rgb[9 + 1], rgb[9]]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_installer_art() {
        let dir = std::env::temp_dir().join(format!("tessera_art_gen_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(e) = generate(&dir, "0.1.0") {
            // Only acceptable failure: no usable font on this build host.
            assert!(e.contains("font"), "unexpected error: {e}");
            eprintln!("skipping installer art render: {e}");
            return;
        }
        for (name, (w, h)) in [("installer-header.bmp", HEADER_SIZE), ("installer-welcome.bmp", WELCOME_SIZE)] {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            assert_eq!(&bytes[0..2], b"BM");
            assert_eq!(i32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize, w, "{name}");
            assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()) as usize, h, "{name}");
            assert_eq!(u16::from_le_bytes(bytes[28..30].try_into().unwrap()), 24, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
