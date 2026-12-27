//! Vector SDF renderer for HyperDrop's brand icon (vibrant HyperOS blue gradient
//! rounded squircle + crisp symmetrical white bidirectional transfer arrows).
//! Used for the system tray icon, Win32 fallback HICON, and matches `assets/app.ico`.

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 0.0 {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn arrow_sdf(px: f32, py: f32, stroke_half: f32) -> f32 {
    // Upper right-pointing arrow: shaft (30,45)->(94,45) with symmetrical head
    let d1 = dist_to_segment(px, py, 30.0, 45.0, 94.0, 45.0);
    let d2 = dist_to_segment(px, py, 94.0, 45.0, 77.0, 29.0);
    let d3 = dist_to_segment(px, py, 94.0, 45.0, 77.0, 61.0);
    // Lower left-pointing arrow: shaft (98,83)->(34,83) with symmetrical head
    let d4 = dist_to_segment(px, py, 98.0, 83.0, 34.0, 83.0);
    let d5 = dist_to_segment(px, py, 34.0, 83.0, 51.0, 67.0);
    let d6 = dist_to_segment(px, py, 34.0, 83.0, 51.0, 99.0);
    d1.min(d2).min(d3).min(d4).min(d5).min(d6) - stroke_half
}

fn sample_icon_pixel(px: f32, py: f32, scale: f32, stroke_half: f32) -> (f32, f32, f32, f32) {
    let half = 59.0_f32;
    let r = 30.0_f32;
    let qx = (px - 64.0).abs() - (half - r);
    let qy = (py - 64.0).abs() - (half - r);
    let sdf_bg = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
    let aa_edge = (scale * 0.65).max(0.25);
    let bg_alpha = (0.5 - sdf_bg / aa_edge).clamp(0.0, 1.0);
    if bg_alpha <= 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // Multi-stop HyperOS diagonal blue gradient: #38BDF8 -> #256CF0 -> #1A48D4
    let t = ((px * 0.72 + py - 16.0) / 195.0).clamp(0.0, 1.0);
    let (mut cr, mut cg, mut cb) = if t < 0.55 {
        let u = t / 0.55;
        (
            56.0 + (37.0 - 56.0) * u,
            189.0 + (108.0 - 189.0) * u,
            248.0 + (240.0 - 248.0) * u,
        )
    } else {
        let u = (t - 0.55) / 0.45;
        (
            37.0 + (26.0 - 37.0) * u,
            108.0 + (72.0 - 108.0) * u,
            240.0 + (212.0 - 240.0) * u,
        )
    };

    // Upper-left soft luminous glass sheen
    let glow_d = (((px - 36.0) / 68.0).powi(2) + ((py - 24.0) / 56.0).powi(2)).sqrt();
    let glow = (1.0 - glow_d).clamp(0.0, 1.0).powf(1.8) * 0.24;
    cr += (255.0 - cr) * glow;
    cg += (255.0 - cg) * glow;
    cb += (255.0 - cb) * glow;

    // Subtle inner rim highlight for crisp contrast on light and dark taskbars
    let rim_dist = (sdf_bg + 1.5).abs();
    let rim_alpha =
        (1.0 - rim_dist / (scale * 0.7).max(1.6)).clamp(0.0, 1.0) * if py < 68.0 { 0.22 } else { 0.10 };
    cr += (255.0 - cr) * rim_alpha;
    cg += (255.0 - cg) * rim_alpha;
    cb += (255.0 - cb) * rim_alpha;

    // Soft contact shadow behind the white arrows
    let d_shadow = arrow_sdf(px, py - 2.6, stroke_half + 1.2);
    let shadow_alpha = (1.0 - (d_shadow + 1.0) / 5.5).clamp(0.0, 1.0) * 0.22;
    cr *= 1.0 - shadow_alpha * 0.75;
    cg *= 1.0 - shadow_alpha * 0.75;
    cb *= 1.0 - shadow_alpha * 0.55;

    // Crisp symmetrical white bidirectional arrows
    let d_arrow = arrow_sdf(px, py, stroke_half);
    let arrow_alpha = (0.5 - d_arrow / aa_edge).clamp(0.0, 1.0);
    cr += (255.0 - cr) * arrow_alpha;
    cg += (255.0 - cg) * arrow_alpha;
    cb += (255.0 - cb) * arrow_alpha;

    (cr, cg, cb, bg_alpha)
}

/// Renders the supersampled HyperDrop brand icon at any square pixel size.
pub fn build_brand_rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    if size == 0 {
        return (rgba, 0, 0);
    }
    let scale = 128.0 / size as f32;
    let stroke_half = if size <= 20 {
        6.2
    } else if size <= 32 {
        5.7
    } else {
        5.2
    };
    let ss: u32 = if size <= 64 { 4 } else { 2 };
    let inv_n = 1.0 / (ss * ss) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut ar = 0.0_f32;
            let mut ag = 0.0_f32;
            let mut ab = 0.0_f32;
            let mut aa = 0.0_f32;
            for sy in 0..ss {
                let py = (y as f32 + (sy as f32 + 0.5) / ss as f32) * scale;
                for sx in 0..ss {
                    let px = (x as f32 + (sx as f32 + 0.5) / ss as f32) * scale;
                    let (r, g, b, a) = sample_icon_pixel(px, py, scale, stroke_half);
                    ar += r * a;
                    ag += g * a;
                    ab += b * a;
                    aa += a;
                }
            }
            aa *= inv_n;
            if aa > 1e-5 {
                let idx = ((y * size + x) * 4) as usize;
                rgba[idx] = (ar * inv_n / aa).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (ag * inv_n / aa).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (ab * inv_n / aa).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (aa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    (rgba, size, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_rgba_renders_opaque_center_and_transparent_corners() {
        let (rgba, w, h) = build_brand_rgba(32);
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        // Corner pixel is outside the rounded squircle.
        assert_eq!(rgba[3], 0);
        // Center pixel is opaque.
        let center_a = rgba[((16 * 32 + 16) * 4) + 3];
        assert_eq!(center_a, 255);
    }

    #[test]
    fn bundled_app_ico_contains_multi_dpi_sizes() {
        let ico = include_bytes!("../assets/app.ico");
        assert!(ico.len() > 1024);
        let reserved = u16::from_le_bytes([ico[0], ico[1]]);
        let kind = u16::from_le_bytes([ico[2], ico[3]]);
        let count = u16::from_le_bytes([ico[4], ico[5]]);
        assert_eq!(reserved, 0);
        assert_eq!(kind, 1);
        assert!(count >= 6, "expected multi-resolution ICO, got {count} entries");
        let mut widths = Vec::new();
        for i in 0..count as usize {
            let base = 6 + i * 16;
            let w = if ico[base] == 0 { 256u32 } else { ico[base] as u32 };
            widths.push(w);
        }
        assert!(widths.contains(&16));
        assert!(widths.contains(&32));
        assert!(widths.contains(&48));
        assert!(widths.contains(&256));
    }
}
