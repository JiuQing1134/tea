//! Pixel conversion and PNG encoding helpers shared by the backends.

use crate::CuaError;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

/// Convert tightly packed BGRA pixels (4 bytes per pixel, as produced by Windows GDI) to RGBA.
///
/// The source alpha byte is discarded and the destination alpha is forced to `255`: GDI device
/// contexts (`PrintWindow` / `BitBlt`) do not produce a meaningful alpha channel, and keeping the
/// zero bytes would make the PNG appear fully transparent. Any trailing bytes that do not form a
/// complete pixel are ignored.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let (pixels, _trailing) = bgra.as_chunks::<4>();
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for px in pixels {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
    }
    rgba
}

/// Encode tightly packed RGBA8 pixels (`width * height * 4` bytes, row-major, top row first) as
/// a PNG.
///
/// Uses fast DEFLATE compression because screenshots are large and latency matters more than
/// size. Returns [`CuaError::ScreenshotFailed`] when `width`/`height` are zero, the buffer length
/// does not match the dimensions, or the encoder fails.
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CuaError> {
    let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(rgba.len()) {
        return Err(CuaError::ScreenshotFailed(format!("invalid RGBA buffer: {} bytes for {width}x{height}", rgba.len())));
    }
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|e| CuaError::ScreenshotFailed(format!("PNG encoding failed: {e}")))?;
    Ok(out)
}

/// Resize the client capture once, before encoding. Screenshots are opaque,
/// so RGB fits the 5 MiB base64 upload budget even for noisy images at the
/// maximum patch count (1568 × 28 × 28 × 3 bytes before base64).
pub(crate) fn encode_client_png(rgba: Vec<u8>, width: u32, height: u32) -> Result<(Vec<u8>, u32, u32), CuaError> {
    let [w, h] = crate::picture_size([width, height]);
    let image = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| CuaError::ScreenshotFailed("invalid client bitmap".into()))?;
    let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
    let scaled = if (width, height) == (w, h) { rgb } else { image::imageops::resize(&rgb, w, h, image::imageops::FilterType::Triangle) };
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&scaled, w, h, ExtendedColorType::Rgb8)
        .map_err(|e| CuaError::ScreenshotFailed(format!("PNG encoding failed: {e}")))?;
    Ok((png, w, h))
}

/// Build a small deterministic, fully opaque RGBA test pattern of `width x height` pixels
/// (dimensions are clamped to at least 1). Used for [`crate::FakeBackend::with_screenshot_png`].
pub(crate) fn test_pattern_rgba(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(1);
    let h = height.max(1);
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 37) % 256) as u8;
            let g = ((y * 53) % 256) as u8;
            let b = (((x + y) * 29) % 256) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    #[test]
    fn scaled_client_png_reports_actual_encoded_size() {
        let (png, w, h) = encode_client_png(test_pattern_rgba(3136, 16), 3136, 16).unwrap();
        assert_eq!((w, h), (1568, 8));
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (w, h));
    }

    #[test]
    fn bgra_to_rgba_swaps_channels_and_forces_opaque() {
        let bgra = [1, 2, 3, 0, 10, 20, 30, 128];
        assert_eq!(bgra_to_rgba(&bgra), vec![3, 2, 1, 255, 30, 20, 10, 255]);
        // Partial trailing bytes are ignored.
        assert_eq!(bgra_to_rgba(&[1, 2, 3, 4, 5, 6]), vec![3, 2, 1, 255]);
        assert!(bgra_to_rgba(&[]).is_empty());
    }

    #[test]
    fn encode_rgba_png_roundtrip() {
        let (w, h) = (3u32, 2u32);
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x * 80) as u8, (y * 120) as u8, 200, 255]);
            }
        }
        let png = encode_rgba_png(&rgba, w, h).expect("encode");
        assert_eq!(&png[..8], &PNG_SIGNATURE, "PNG signature");

        let decoded = image::load_from_memory(&png).expect("decode").to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (w, h));
        assert_eq!(decoded.into_raw(), rgba, "pixel data survives the roundtrip");
    }

    #[test]
    fn encode_rgba_png_preserves_translucent_pixels() {
        let rgba = [1, 2, 3, 0, 4, 5, 6, 128];
        let png = encode_rgba_png(&rgba, 2, 1).expect("encode");
        let decoded = image::load_from_memory(&png).expect("decode").to_rgba8();
        assert_eq!(decoded.into_raw(), rgba);
    }

    #[test]
    fn encode_rgba_png_rejects_bad_dimensions() {
        for (buf, w, h) in [(vec![0u8; 15], 2u32, 2u32), (vec![], 0, 1), (vec![], 1, 0), (vec![0u8; 16], 5, 1)] {
            let err = encode_rgba_png(&buf, w, h).expect_err("must reject");
            assert_eq!(err.code(), "SCREENSHOT_FAILED");
        }
    }

    #[test]
    fn test_pattern_is_valid_opaque_png() {
        let w = 4u32;
        let h = 3u32;
        let rgba = test_pattern_rgba(w, h);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let png = encode_rgba_png(&rgba, w, h).expect("encode");
        assert_eq!(&png[..8], &PNG_SIGNATURE);
        let decoded = image::load_from_memory(&png).expect("decode").to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (w, h));
        assert!(decoded.pixels().all(|p| p.0[3] == 255), "all pixels opaque");
        assert_eq!(decoded.into_raw(), rgba);
        // Deterministic: encoding twice yields identical bytes.
        assert_eq!(encode_rgba_png(&rgba, w, h).expect("encode"), png);
        // Zero dimensions clamp to 1x1.
        assert_eq!(test_pattern_rgba(0, 0).len(), 4);
    }
}
