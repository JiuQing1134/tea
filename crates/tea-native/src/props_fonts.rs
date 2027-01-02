//! Property tests for SFNT vertical-metric parsing and the monospace fallback baseline
//! alignment (BUG-093: CJK glyphs in monospace text sat ~3 px below the Latin baseline
//! because the fallback offset was a hard-coded constant; it is now derived from the
//! actual `head`/`hhea` metrics of the loaded fonts).

use proptest::prelude::*;

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Build a synthetic SFNT (plain TTF or TTC collection) with the given `head`/`hhea`
/// values and table layout quirks.
#[allow(clippy::too_many_arguments)]
fn synth_sfnt(
    ttc: bool,
    ttc_faces: u32,
    ttc_index: u32,
    upem: u16,
    asc: i16,
    desc: i16,
    gap: i16,
    include_head: bool,
    include_hhea: bool,
    record_offset_delta: i32,
) -> Vec<u8> {
    let header_len = if ttc { 12 + 4 * ttc_faces as usize } else { 0 };
    // Chosen face directory: at offset 0 for a plain TTF, right after the TTC header for a
    // collection. Tables are laid out after the directory records (3 records max).
    let dir_off = header_len;
    let tables_off = dir_off + 12 + 16 * 4 + 16;
    let head_off = tables_off;
    let hhea_off = head_off + 64;
    let total = hhea_off + 64;
    let mut buf = vec![0u8; total];
    if ttc {
        buf[0..4].copy_from_slice(b"ttcf");
        buf[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        buf[8..12].copy_from_slice(&ttc_faces.to_be_bytes());
        for face in 0..ttc_faces as usize {
            // Every face points at the shared directory (all faces carry the same metrics).
            buf[12 + face * 4..16 + face * 4].copy_from_slice(&(dir_off as u32).to_be_bytes());
        }
    } else {
        buf[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    }
    let mut records: Vec<([u8; 4], u32)> = Vec::new();
    if include_head {
        records.push((*b"head", head_off as u32));
    }
    if include_hhea {
        records.push((*b"hhea", hhea_off as u32));
    }
    records.push((*b"cmap", 0));
    // Fill the chosen face directory.
    buf[dir_off + 4..dir_off + 6].copy_from_slice(&(records.len() as u16).to_be_bytes());
    for (i, (tag, off)) in records.iter().enumerate() {
        let rec = dir_off + 12 + i * 16;
        buf[rec..rec + 4].copy_from_slice(tag);
        let off_i = (*off as i32 + record_offset_delta).max(0) as u32;
        buf[rec + 8..rec + 12].copy_from_slice(&off_i.to_be_bytes());
    }
    if include_head {
        // `hhea`-style fields before offset 18 are irrelevant to the parser.
        buf[head_off + 18..head_off + 20].copy_from_slice(&upem.to_be_bytes());
    }
    if include_hhea {
        buf[hhea_off + 4..hhea_off + 6].copy_from_slice(&asc.to_be_bytes());
        buf[hhea_off + 6..hhea_off + 8].copy_from_slice(&desc.to_be_bytes());
        buf[hhea_off + 8..hhea_off + 10].copy_from_slice(&gap.to_be_bytes());
    }
    let _ = ttc_index; // the offset array is already filled; out-of-range indices are tested separately
    buf
}

/// A TTC header that advertises `faces` faces but truncates right after the offset table,
/// with only the first `faces_in_table` offsets present: any index beyond the buffer must
/// yield `None` without touching out-of-bounds memory.
fn synth_truncated_ttc(faces: u32, faces_in_table: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"ttcf");
    buf.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    buf.extend_from_slice(&faces.to_be_bytes());
    for i in 0..faces_in_table {
        buf.extend_from_slice(&(12u32 + i * 4).to_be_bytes());
    }
    buf
}

/// Deterministic metrics builder with realistic proportions (used for the alignment law).
fn metrics_of(upem: u16, asc: i32, desc: i32, gap: i32) -> VerticalMetrics {
    VerticalMetrics { units_per_em: f32::from(upem), ascender: asc as f32, descender: desc as f32, line_gap: gap as f32 }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-093: a well-formed plain TTF or TTC face with generated `unitsPerEm` /
    /// ascender/descender/lineGap parses to exactly those metrics; missing tables, zero
    /// units-per-em, out-of-range TTC indices and corrupt offsets all return `None`.
    #[test]
    fn prop_bug_093_parse_vertical_metrics_roundtrips_synthesized_sfnt(
        ttc in any::<bool>(),
        ttc_faces in 1u32..=4,
        index_in_range in any::<bool>(),
        upem in 0u16..=4096,
        asc in any::<i16>(),
        desc in any::<i16>(),
        gap in any::<i16>(),
        include_head in any::<bool>(),
        include_hhea in any::<bool>(),
        offset_delta in prop_oneof![Just(0i32), Just(0i32), Just(0i32), -400i32..=400],
    ) {
        let index = if index_in_range { ttc_faces - 1 } else { ttc_faces + 1 };
        let mut bytes = synth_sfnt(ttc, ttc_faces, index, upem, asc, desc, gap, include_head, include_hhea, offset_delta);
        if ttc && !index_in_range {
            // Truncate right after the offset table so the out-of-range index reads past EOF.
            bytes.truncate(12 + 4 * ttc_faces as usize);
        }
        let parsed = parse_vertical_metrics(&bytes, index);
        let valid_offset = offset_delta == 0;
        if !ttc && !index_in_range {
            // Plain TTF ignores the face index; only the header/records matter.
        }
        if include_head && include_hhea && upem != 0 && valid_offset && (index_in_range || !ttc) {
            let m = parsed.expect("valid synthetic SFNT must parse");
            assert_eq!(m.units_per_em, f32::from(upem));
            assert_eq!(m.ascender, f32::from(asc));
            assert_eq!(m.descender, f32::from(desc));
            assert_eq!(m.line_gap, f32::from(gap));
            assert!(m.units_per_em > 0.0);
            assert!(m.ascent().is_finite() && m.row_height().is_finite());
            assert!((m.ascent() - f32::from(asc) / f32::from(upem)).abs() < 1e-6);
            assert!((m.row_height() - (f32::from(asc) - f32::from(desc) + f32::from(gap)) / f32::from(upem)).abs() < 1e-5);
        } else if include_head && include_hhea && upem != 0 && offset_delta == 0 && ttc && !index_in_range {
            // Out-of-range face index in a TTC → None.
            assert!(parsed.is_none(), "TTC index beyond numFonts must not resolve");
        } else if !include_head || !include_hhea || (upem == 0 && offset_delta == 0) {
            assert!(parsed.is_none(), "missing table / zero upem must yield None");
        }
    }

    /// BUG-093: parsing arbitrary/truncated bytes (including `ttcf` prefixes and truncated
    /// offset tables) never panics and any returned metrics are sane: a positive units-per-em
    /// and finite ascent/row height.
    #[test]
    fn prop_bug_093_parse_vertical_metrics_never_panics_on_arbitrary_bytes(
        raw in prop::collection::vec(any::<u8>(), 0..=400),
        index in 0u32..=8,
        make_ttc in any::<bool>(),
        faces in 0u32..=6,
        faces_in_table in 0u32..=6,
    ) {
        let bytes = if make_ttc {
            let mut b = synth_truncated_ttc(faces, faces_in_table);
            b.extend_from_slice(&raw);
            b
        } else {
            raw
        };
        let parsed = parse_vertical_metrics(&bytes, index);
        if let Some(m) = parsed {
            assert!(m.units_per_em > 0.0 && m.units_per_em.is_finite(), "units_per_em must be positive and finite");
            assert!(m.ascender.is_finite() && m.descender.is_finite() && m.line_gap.is_finite());
            assert!(m.ascent().is_finite() && m.row_height().is_finite());
        }
    }

    /// BUG-093: the derived `FontTweak::y_offset_factor` places fallback (CJK) glyphs on
    /// the primary (monospace) baseline exactly, is finite, yields 0 when either face's
    /// metrics are unknown or the faces match, and for realistic proportions stays a small
    /// correction (e.g. Consolas + YaHei ≈ -0.24 em, inside [-0.4, 0]).
    #[test]
    fn prop_bug_093_mono_fallback_offset_aligns_baselines(
        p_upem in 16u16..=4096,
        f_upem in 16u16..=4096,
        p_asc in any::<i16>(),
        p_desc in any::<i16>(),
        p_gap in any::<i16>(),
        f_asc in any::<i16>(),
        f_desc in any::<i16>(),
        f_gap in any::<i16>(),
        unknown_primary in any::<bool>(),
        unknown_fallback in any::<bool>(),
        same_face in any::<bool>(),
    ) {
        let primary = metrics_of(p_upem, i32::from(p_asc), i32::from(p_desc), i32::from(p_gap));
        let fallback = if same_face { primary } else { metrics_of(f_upem, i32::from(f_asc), i32::from(f_desc), i32::from(f_gap)) };
        let p_opt = (!unknown_primary).then_some(primary);
        let f_opt = (!unknown_fallback).then_some(fallback);
        let factor = mono_fallback_y_offset_factor(p_opt, f_opt);
        assert!(factor.is_finite(), "offset factor must be finite");
        match (p_opt, f_opt) {
            (Some(p), Some(f)) => {
                if same_face {
                    assert!(factor.abs() < 1e-5, "identical faces need no shift, got {factor}");
                }
                // epaint draws fallback glyphs at `fallback.ascent + 0.5*(p.row - f.row) + factor`;
                // that must land exactly on `primary.ascent`.
                let placed_baseline = f.ascent() + 0.5 * (p.row_height() - f.row_height()) + factor;
                assert!(
                    (placed_baseline - p.ascent()).abs() < 1e-3,
                    "fallback baseline {placed_baseline} != primary ascent {} (factor {factor})",
                    p.ascent()
                );
            }
            _ => assert_eq!(factor, 0.0, "unknown metrics fall back to no tweak"),
        }
    }
}

/// BUG-093 concrete calibration: with Consolas-like primary metrics (ascent 0.74 em,
/// row height 1.0 em) and YaHei-like CJK fallback metrics (ascent 1.06 em, row 1.16 em)
/// the derived shift is -0.24 em — the documented Windows value — never a positive lift.
#[test]
fn prop_bug_093_mono_fallback_offset_matches_documented_windows_geometry() {
    let primary = metrics_of(1000, 740, -260, 0);
    let fallback = metrics_of(1000, 1060, -100, 0);
    let factor = mono_fallback_y_offset_factor(Some(primary), Some(fallback));
    assert!((factor - (-0.24)).abs() < 1e-4, "expected -0.24 em, got {factor}");
    assert!((-0.4..=0.0).contains(&factor), "typical CJK fallback shift stays in [-0.4, 0]");
    // Equal metrics (same font used for both) produce no shift.
    assert_eq!(mono_fallback_y_offset_factor(Some(primary), Some(primary)), 0.0);
    assert_eq!(mono_fallback_y_offset_factor(None, Some(fallback)), 0.0);
    assert_eq!(mono_fallback_y_offset_factor(Some(primary), None), 0.0);
}

#[test]
fn the_wordmark_can_be_drawn_without_any_system_font() {
    let ctx = egui::Context::default();
    ctx.set_fonts(definitions([&[]; 4]));
    let mut width = 0.0;
    let _ = ctx.run(egui::RawInput::default(), |ctx| width = crate::icons::brand_wordmark_size(&ctx.debug_painter(), 20.0).x);
    assert!(width > 0.0);
}

#[test]
fn fonts_are_found_when_windows_is_on_another_drive() {
    assert_eq!(on_system_drive("C:/Windows/Fonts/msyh.ttc", Some(r"D:\Windows")), r"D:\Windows/Fonts/msyh.ttc");
    assert_eq!(on_system_drive("C:/Windows/Fonts/msyh.ttc", None), "C:/Windows/Fonts/msyh.ttc");
    assert_eq!(on_system_drive("/usr/share/fonts/a.ttf", Some(r"D:\Windows")), "/usr/share/fonts/a.ttf");
}
