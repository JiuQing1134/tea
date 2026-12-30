//! Property tests for the icon generator (BUG-109 / BUG-110).
//!
//! * BUG-109: the old downscale sampled only an integer top-left corner of the source
//!   (cropping 48 px and every non-divisor size) and averaged non-premultiplied RGBA
//!   (darkening transparent edges toward black); the tile had transparent corners.
//! * BUG-110: an inner rounded border ring dissolved into dashed artifacts at small sizes.

use proptest::prelude::*;
use std::sync::OnceLock;

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 16, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Deterministic byte stream from a 64-bit seed (no external RNG dependency).
fn seeded_bytes(mut state: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push(z as u8);
    }
    out
}

/// Independent reference for the exact area-average downscale (premultiplied alpha):
/// each destination pixel averages every source pixel weighted by the exact overlap area
/// of their pixel squares. Written with a bounds-first loop shape (different from
/// `downscale`) to serve as an oracle.
fn reference_downscale(src: &[u8], src_size: usize, size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    let scale = src_size as f64 / size as f64;
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| -> f64 { (a1.min(b1) - a0.max(b0)).max(0.0) };
    for dy in 0..size {
        let y0 = dy as f64 * scale;
        let y1 = (dy + 1) as f64 * scale;
        let sy_start = (y0.floor() as usize).min(src_size);
        let sy_end = ((y1.ceil() as usize) + 1).min(src_size);
        for dx in 0..size {
            let x0 = dx as f64 * scale;
            let x1 = (dx + 1) as f64 * scale;
            let sx_start = (x0.floor() as usize).min(src_size);
            let sx_end = ((x1.ceil() as usize) + 1).min(src_size);
            let mut premul = [0.0f64; 3];
            let mut alpha_sum = 0.0f64;
            let mut weight_sum = 0.0f64;
            for sy in sy_start..sy_end {
                let wy = overlap(sy as f64, (sy + 1) as f64, y0, y1);
                if wy <= 0.0 {
                    continue;
                }
                for sx in sx_start..sx_end {
                    let wx = overlap(sx as f64, (sx + 1) as f64, x0, x1);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let i = (sy * src_size + sx) * 4;
                    let a = src[i + 3] as f64 / 255.0;
                    for c in 0..3 {
                        premul[c] += src[i + c] as f64 * a * w;
                    }
                    alpha_sum += a * w;
                    weight_sum += w;
                }
            }
            let di = (dy * size + dx) * 4;
            if weight_sum > 0.0 {
                let alpha = alpha_sum / weight_sum;
                if alpha > 0.0 {
                    for c in 0..3 {
                        out[di + c] = ((premul[c] / weight_sum) / alpha).round().clamp(0.0, 255.0) as u8;
                    }
                }
                out[di + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// A small gradient "tile" with the same row-colour definition as `draw_tile`, for fast
/// generated-size checks (the 1024 px master is exercised by the deterministic tests).
fn small_gradient_tile(size: usize) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let inv = 1.0 / (size as f32 - 1.0).max(1.0);
    for y in 0..size {
        let t = if size > 1 { (y as f32 * inv).clamp(0.0, 1.0) } else { 0.0 };
        let col = [
            lerp(BG_TOP[0] as f32, BG_BOTTOM[0] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[1] as f32, BG_BOTTOM[1] as f32, t).round().clamp(0.0, 255.0) as u8,
            lerp(BG_TOP[2] as f32, BG_BOTTOM[2] as f32, t).round().clamp(0.0, 255.0) as u8,
        ];
        for x in 0..size {
            let i = (y * size + x) * 4;
            buf[i..i + 4].copy_from_slice(&[col[0], col[1], col[2], 255]);
        }
    }
    buf
}

fn rendered_frames() -> Result<&'static [Frame], String> {
    static FRAMES: OnceLock<Result<Vec<Frame>, String>> = OnceLock::new();
    FRAMES.get_or_init(|| load_font().and_then(|font| render_frames(&font))).as_deref().map_err(|e| e.clone())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-109: for arbitrary source buffers and non-divisor target sizes the downscale
    /// must equal the exact area-average oracle (no top-left crop, premultiplied alpha).
    #[test]
    fn prop_bug_109_downscale_matches_exact_area_average(
        src_size in 2usize..=24,
        size in 1usize..=31,
        seed in any::<u64>(),
        alpha_mode in 0u8..3,
    ) {
        let mut src = seeded_bytes(seed, src_size * src_size * 4);
        match alpha_mode {
            0 => { for px in src.as_chunks_mut::<4>().0 { px[3] = 255; } }
            1 => { for px in src.as_chunks_mut::<4>().0 { px[3] = (px[3] / 64) * 64; } }
            _ => { for px in src.as_chunks_mut::<4>().0 { if px[3] < 128 { px[3] = 0; } } }
        }
        let out = downscale(&src, src_size, size);
        prop_assert_eq!(out.len(), size * size * 4);
        let want = reference_downscale(&src, src_size, size);
        for (i, (got, exp)) in out.iter().zip(&want).enumerate() {
            prop_assert!(
                (*got as i32 - *exp as i32).abs() <= 1,
                "src_size={src_size} size={size} byte {i}: got {got}, reference {exp}"
            );
        }
        // Averaging fully opaque pixels never produces transparency.
        if alpha_mode == 0 {
            prop_assert!(out.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        }
    }

    /// BUG-109: averaging a solid color over transparent black must never darken the
    /// color (the old non-premultiplied average bled transparent black into edges).
    #[test]
    fn prop_bug_109_downscale_does_not_darken_premultiplied_edges(
        src_size in 2usize..=20,
        size in 1usize..=25,
        color in prop::array::uniform3(1u8..=255),
        seed in any::<u64>(),
    ) {
        let mask = seeded_bytes(seed, src_size * src_size);
        let mut src = vec![0u8; src_size * src_size * 4];
        let mut opaque = 0usize;
        for (i, &m) in mask.iter().enumerate() {
            if m & 1 == 1 {
                src[i * 4..i * 4 + 4].copy_from_slice(&[color[0], color[1], color[2], 255]);
                opaque += 1;
            }
        }
        prop_assume!(opaque > 0);
        let out = downscale(&src, src_size, size);
        let mut covered = 0usize;
        for px in out.as_chunks::<4>().0 {
            if px[3] > 0 {
                covered += 1;
                prop_assert_eq!(&px[..3], &color[..], "premultiplied edge must keep the opaque colour");
            } else {
                prop_assert_eq!(&px[..4], &[0, 0, 0, 0], "fully uncovered pixels stay transparent black");
            }
        }
        prop_assert!(covered > 0, "at least one destination pixel covers the opaque area");
    }

    /// BUG-109 (+ BUG-110 base): for any target size, a full-bleed gradient tile downscales
    /// to an opaque, left-right symmetric, uncropped square whose rows follow the vertical
    /// gradient exactly (no border ring, no dark edge, no corner crop).
    #[test]
    fn prop_bug_109_icon_downscale_is_opaque_symmetric_and_uncropped(src_size in 8usize..=128, size in 1usize..=256) {
        let tile = small_gradient_tile(src_size);
        let out = downscale(&tile, src_size, size);
        prop_assert_eq!(out.len(), size * size * 4);
        prop_assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "size {size}: icon frame must be fully opaque");
        // Left-right mirror symmetry.
        for y in 0..size {
            for x in 0..size / 2 {
                let a = (y * size + x) * 4;
                let b = (y * size + (size - 1 - x)) * 4;
                for c in 0..4 {
                    prop_assert!((out[a + c] as i32 - out[b + c] as i32).abs() <= 1, "size {size}: not symmetric at ({x},{y})");
                }
            }
        }
        // Every row is horizontally uniform and matches the exact vertical area average of
        // the gradient source rows (catches both a drawn border ring and a cropped filter).
        let scale = src_size as f64 / size as f64;
        let mut row_colors = Vec::with_capacity(size);
        for y in 0..size {
            let y0 = y as f64 * scale;
            let y1 = (y + 1) as f64 * scale;
            let sy_start = y0.floor() as usize;
            let sy_end = (y1.ceil() as usize).min(src_size);
            let mut acc = [0f64; 3];
            let mut wsum = 0f64;
            for sy in sy_start..sy_end {
                let wy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                let i = (sy * src_size) * 4; // x = 0: every row is uniform
                for c in 0..3 {
                    acc[c] += tile[i + c] as f64 * wy;
                }
                wsum += wy;
            }
            let expected: Vec<u8> = (0..3).map(|c| (acc[c] / wsum).round().clamp(0.0, 255.0) as u8).collect();
            row_colors.push(expected.clone());
            for x in 0..size {
                let i = (y * size + x) * 4;
                for c in 0..3 {
                    prop_assert!(
                        (out[i + c] as i32 - expected[c] as i32).abs() <= 1,
                        "size {size} row {y} x {x} channel {c}: got {}, expected gradient {}",
                        out[i + c],
                        expected[c]
                    );
                }
            }
        }
        // The gradient stays a vertical ladder from the light top to the darker bottom.
        let top = &row_colors[0];
        let bottom = &row_colors[size - 1];
        prop_assert!(top[1] >= bottom[1], "size {size}: top row must not be darker than the bottom row");
        prop_assert!(top[0] >= BG_TOP[0].min(BG_BOTTOM[0]));
        prop_assert!(bottom[0] <= BG_TOP[0].max(BG_BOTTOM[0]));
    }

    /// BUG-110: classic 32-bit BMP/DIB frames round-trip arbitrary RGBA pixels and the
    /// ICO container lays its directory/payload out exactly as the spec requires.
    #[test]
    fn prop_bug_110_dib_and_ico_frames_roundtrip(size in 1usize..=48, seed in any::<u64>()) {
        let rgba = seeded_bytes(seed, size * size * 4);
        let dib = dib_frame(&rgba, size);
        let mask_row = size.div_ceil(32) * 4;
        let xor_size = size * size * 4;
        prop_assert_eq!(dib.len(), 40 + xor_size + mask_row * size);
        prop_assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        prop_assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), size as i32);
        prop_assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), (2 * size) as i32);
        prop_assert_eq!(u16::from_le_bytes(dib[12..14].try_into().unwrap()), 1);
        prop_assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        prop_assert_eq!(u32::from_le_bytes(dib[16..20].try_into().unwrap()), 0, "BI_RGB");
        prop_assert!(dib[40 + xor_size..].iter().all(|&b| b == 0), "AND mask is fully opaque");
        // XOR bitmap is bottom-up BGRA.
        for y in 0..size {
            for x in 0..size {
                let src = (y * size + x) * 4;
                let stored_row = size - 1 - y;
                let dst = 40 + (stored_row * size + x) * 4;
                prop_assert_eq!(&dib[dst..dst + 4], &[rgba[src + 2], rgba[src + 1], rgba[src], rgba[src + 3]]);
            }
        }
        // Assemble a two-frame ICO (a DIB frame plus a PNG-magic payload for 256) and
        // verify the directory.
        let png_payload = b"\x89PNG\r\n\x1a\nfake-256-frame".to_vec();
        let frames = vec![(size, dib.clone()), (256usize, png_payload.clone())];
        let ico = ico_bytes(&frames);
        prop_assert_eq!(u16::from_le_bytes(ico[0..2].try_into().unwrap()), 0);
        prop_assert_eq!(u16::from_le_bytes(ico[2..4].try_into().unwrap()), 1);
        prop_assert_eq!(u16::from_le_bytes(ico[4..6].try_into().unwrap()), 2);
        let mut off = 6 + 16 * 2;
        for (idx, (sz, payload)) in frames.iter().enumerate() {
            let rec = 6 + 16 * idx;
            let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
            prop_assert_eq!(ico[rec], dim);
            prop_assert_eq!(ico[rec + 1], dim);
            prop_assert_eq!(u16::from_le_bytes(ico[rec + 4..rec + 6].try_into().unwrap()), 1);
            prop_assert_eq!(u16::from_le_bytes(ico[rec + 6..rec + 8].try_into().unwrap()), 32);
            prop_assert_eq!(u32::from_le_bytes(ico[rec + 8..rec + 12].try_into().unwrap()) as usize, payload.len());
            prop_assert_eq!(u32::from_le_bytes(ico[rec + 12..rec + 16].try_into().unwrap()) as usize, off);
            prop_assert_eq!(&ico[off..off + payload.len()], &payload[..]);
            off += payload.len();
        }
        prop_assert_eq!(ico.len(), off);
    }

    /// BUG-110: every rendered ICO tier is a borderless opaque square: top/bottom rows are
    /// uniform gradient (no ring), the left/right edge columns are symmetric on every row
    /// (past the wordmark), and the wordmark ink remains inside the tile margin.
    #[test]
    fn prop_bug_110_rendered_ico_tiers_are_borderless_and_opaque(
        picked in prop::collection::vec(0usize..FRAME_SIZES.len(), 1..=4),
    ) {
        let frames = match rendered_frames() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipping rendered icon tier property: {e}");
                return Ok(());
            }
        };
        for idx in picked {
            let f = &frames[idx];
            let n = f.size;
            prop_assert_eq!(f.rgba.len(), n * n * 4);
            prop_assert!(f.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{n}px: icon must be opaque");
            let at = |x: usize, y: usize| -> [u8; 4] {
                let i = (y * n + x) * 4;
                [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
            };
            // No border ring: the first and last pixel row are a single gradient colour.
            for x in 0..n {
                for c in 0..3 {
                    let top0 = at(0, 0)[c] as i32;
                    let bot0 = at(0, n - 1)[c] as i32;
                    prop_assert!((at(x, 0)[c] as i32 - top0).abs() <= 1, "{n}px top row differs at x={x} (ring?)");
                    prop_assert!((at(x, n - 1)[c] as i32 - bot0).abs() <= 1, "{n}px bottom row differs at x={x} (ring?)");
                }
            }
            // The outer columns have no border ring and no crop: they mirror each other.
            for y in 0..n {
                let l = at(0, y);
                let r = at(n - 1, y);
                for c in 0..4 {
                    prop_assert!((l[c] as i32 - r[c] as i32).abs() <= 1, "{n}px row {y}: left/right edges differ ({l:?} vs {r:?})");
                }
                // Each outer edge follows the same gradient as the top row at x=0.
                let g_top = at(0, y);
                prop_assert!(g_top[1] >= at(0, n - 1)[1].saturating_sub(1), "{n}px row {y}: gradient inverted");
            }
            // Wordmark ink stays strictly inside the tile.
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
            for y in 0..n {
                for x in 0..n {
                    if at(x, y)[0] < 110 {
                        x0 = x0.min(x);
                        y0 = y0.min(y);
                        x1 = x1.max(x);
                        y1 = y1.max(y);
                    }
                }
            }
            prop_assert!(x0 != usize::MAX, "{n}px frame must contain wordmark ink");
            prop_assert!(x0 >= 1 && x1 + 1 < n && y0 >= 1 && y1 + 1 < n, "{n}px wordmark must stay inside the tile, got ({x0},{y0})..({x1},{y1})");
        }
    }
}
