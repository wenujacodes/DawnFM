//! Album-art processing for the animated background and accent colours.
//!
//! Follows Kawarp's pipeline (MIT, Better Lyrics, used by better-lyrics-shaders):
//! tint the dark areas, then blur heavily. Kawarp does this on the GPU every frame;
//! here it runs once per track on a 64×64 image, so the per-frame shader is cheap.

use egui::Color32;

pub const SIZE: u32 = 64;

#[derive(Clone)]
pub struct Art {
    /// SIZE×SIZE RGBA, already tinted and blurred.
    pub rgba: Vec<u8>,
    /// Most vivid colour, lifted for use on dark backgrounds (progress bar, highlights).
    pub accent: Color32,
    /// Most used colour, or a visible accent when shadows dominate the artwork.
    pub dominant: Color32,
    /// Mean relative luminance (`0.0..=1.0`) of the blurred backdrop (`rgba`).
    pub luma: f32,
    /// Mean relative luminance of the right half of the blurred backdrop (under lyrics).
    pub right_luma: f32,
}

fn pixel_luma(p: &[f32; 3]) -> f32 {
    (0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]) / 255.0
}

fn backdrop_lumas(px: &[[f32; 3]], n: usize) -> (f32, f32) {
    let mut all_sum = 0.0f32;
    let mut right_sum = 0.0f32;
    let mut right_count = 0u32;
    for (idx, p) in px.iter().enumerate() {
        let l = pixel_luma(p);
        all_sum += l;
        if idx % n >= n / 2 {
            right_sum += l;
            right_count += 1;
        }
    }
    let all = all_sum / px.len().max(1) as f32;
    let right = if right_count > 0 { right_sum / right_count as f32 } else { all };
    (all, right)
}

pub fn process(bytes: &[u8]) -> anyhow::Result<Art> {
    let img = image::load_from_memory(bytes)?.to_rgb8();
    let small = image::imageops::resize(&img, SIZE, SIZE, image::imageops::FilterType::Triangle);

    let (accent, dominant) = palette(&small);
    let mut px: Vec<[f32; 3]> = small.pixels().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect();

    // Four wide box-blur passes produce an ultra-smooth, creamy Gaussian blur effect
    // that faithfully preserves the artwork's authentic colors, deep blacks, and natural gradients.
    for _ in 0..4 {
        px = box_blur(&px, SIZE as usize, 8);
    }
    let (luma, right_luma) = backdrop_lumas(&px, SIZE as usize);
    let rgba = px.iter().flat_map(|p| [p[0] as u8, p[1] as u8, p[2] as u8, 255]).collect();
    Ok(Art { rgba, accent, dominant, luma, right_luma })
}

fn box_blur(src: &[[f32; 3]], n: usize, r: usize) -> Vec<[f32; 3]> {
    let pass = |src: &[[f32; 3]], horizontal: bool| -> Vec<[f32; 3]> {
        let mut out = vec![[0.0; 3]; src.len()];
        for y in 0..n {
            for x in 0..n {
                let mut acc = [0.0; 3];
                for k in 0..=2 * r {
                    let o = k as isize - r as isize;
                    let (sx, sy) = if horizontal {
                        ((x as isize + o).clamp(0, n as isize - 1) as usize, y)
                    } else {
                        (x, (y as isize + o).clamp(0, n as isize - 1) as usize)
                    };
                    let p = src[sy * n + sx];
                    for c in 0..3 {
                        acc[c] += p[c];
                    }
                }
                let d = (2 * r + 1) as f32;
                out[y * n + x] = [acc[0] / d, acc[1] / d, acc[2] / d];
            }
        }
        out
    };
    pass(&pass(src, true), false)
}

/// Extracts the accent colour (vivid) and the dominant/most-used colour in the artwork,
/// managed so it is neither too dark nor too white.
fn palette(img: &image::RgbImage) -> (Color32, Color32) {
    let mut sum = [0.0f32; 3];
    let mut total_pixels = 0.0f32;

    #[derive(Default, Clone, Copy)]
    struct Bin {
        count: u32,
        sum: [f32; 3],
    }
    let mut bins = [Bin { count: 0, sum: [0.0; 3] }; 4096];

    for p in img.pixels() {
        let rgb = [p[0] as f32, p[1] as f32, p[2] as f32];
        for c in 0..3 {
            sum[c] += rgb[c];
        }
        total_pixels += 1.0;

        let r_bin = (p[0] >> 4) as usize;
        let g_bin = (p[1] >> 4) as usize;
        let b_bin = (p[2] >> 4) as usize;
        let idx = (r_bin << 8) | (g_bin << 4) | b_bin;

        bins[idx].count += 1;
        bins[idx].sum[0] += rgb[0];
        bins[idx].sum[1] += rgb[1];
        bins[idx].sum[2] += rgb[2];
    }

    // 1. Vivid accent color for UI highlights, buttons, and progress bar
    let mut best_score = 0.0f32;
    let mut best_color = [200.0, 60.0, 80.0];
    let mut visible_score = 0.0;
    let mut visible_color = None;

    for bin in &bins {
        if bin.count == 0 {
            continue;
        }
        let count_f = bin.count as f32;
        let r = bin.sum[0] / count_f / 255.0;
        let g = bin.sum[1] / count_f / 255.0;
        let b = bin.sum[2] / count_f / 255.0;

        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = 0.299 * r + 0.587 * g + 0.114 * b;
        let sat = if max > 0.0 { (max - min) / max } else { 0.0 };

        // Exclude extreme dark (pure black) and extreme washed-out white
        if l < 0.06 || (l > 0.94 && sat < 0.12) {
            continue;
        }

        // Presence: strongly rewards colours that cover the greatest amount of the artwork
        let presence = count_f / total_pixels;
        // Saturation factor: rewards chromatic tones over muddy grey
        let sat_factor = (sat + 0.25).min(1.0);
        // Lightness balance: midtones look richest on backgrounds
        let luma_factor = 1.0 - (l - 0.52).abs() * 0.7;

        let score = presence.powf(0.7) * sat_factor * luma_factor;
        // Relative saturation alone can rank almost-black pixels above the
        // visible artwork. Also measure the absolute spread between channels
        // and require more than a handful of stray pixels.
        let chroma = max - min;
        if presence >= 0.004 && chroma >= 0.08 && score * chroma > visible_score {
            visible_score = score * chroma;
            visible_color = Some([r, g, b]);
        }
        if score > best_score {
            best_score = score;
            best_color = [bin.sum[0] / count_f, bin.sum[1] / count_f, bin.sum[2] / count_f];
        }
    }

    let avg = [sum[0] / total_pixels, sum[1] / total_pixels, sum[2] / total_pixels];
    let accent_raw = if best_score > 0.01 { best_color } else { avg };

    // 2. Most used color across the artwork (highest bin pixel count)
    let mut max_count = 0;
    let mut most_used = [128.0f32, 128.0f32, 128.0f32];
    for bin in &bins {
        if bin.count > max_count {
            max_count = bin.count;
            let c = bin.count as f32;
            most_used = [bin.sum[0] / c, bin.sum[1] / c, bin.sum[2] / c];
        }
    }

    // A faint cast in the shadows isn't a reliable hue for a whole page.
    // For a dark monochrome sleeve, keep the base neutral.
    let (most_r, most_g, most_b) = (most_used[0] / 255.0, most_used[1] / 255.0, most_used[2] / 255.0);
    let most_max = most_r.max(most_g).max(most_b);
    let most_min = most_r.min(most_g).min(most_b);
    let most_sat = if most_max > 0.0 { (most_max - most_min) / most_max } else { 0.0 };
    if most_max < 0.08 || (most_max < 0.16 && most_max - most_min < 0.08) {
        let [r, g, b] = visible_color.unwrap_or([most_max; 3]).map(|c| c * 255.0);
        let dominant = Color32::from_rgb(r.round() as u8, g.round() as u8, b.round() as u8);
        return (lift([r, g, b]), dominant);
    }

    let accent = lift(accent_raw);
    let (acc_r, acc_g, acc_b) = (accent_raw[0] / 255.0, accent_raw[1] / 255.0, accent_raw[2] / 255.0);
    let acc_max = acc_r.max(acc_g).max(acc_b);
    let acc_min = acc_r.min(acc_g).min(acc_b);
    let accent_sat = if acc_max > 0.0 { (acc_max - acc_min) / acc_max } else { 0.0 };

    let (mut dom_r, mut dom_g, mut dom_b) = if most_sat < 0.15 && accent_sat > 0.22 && best_score > 0.02 {
        (acc_r, acc_g, acc_b)
    } else {
        (most_r, most_g, most_b)
    };

    let max_c = dom_r.max(dom_g).max(dom_b);
    let min_c = dom_r.min(dom_g).min(dom_b);
    let sat = if max_c > 0.0 { (max_c - min_c) / max_c } else { 0.0 };
    let luma = 0.299 * dom_r + 0.587 * dom_g + 0.114 * dom_b;
    if luma > 0.82 {
        let factor = 0.82 / luma;
        dom_r *= factor;
        dom_g *= factor;
        dom_b *= factor;
    } else if luma < 0.16 && sat > 0.15 {
        let factor = (0.18 / luma.max(0.01)).min(2.0);
        dom_r = (dom_r * factor).min(1.0);
        dom_g = (dom_g * factor).min(1.0);
        dom_b = (dom_b * factor).min(1.0);
    }
    let dominant = Color32::from_rgb(
        (dom_r * 255.0).round() as u8,
        (dom_g * 255.0).round() as u8,
        (dom_b * 255.0).round() as u8,
    );

    (accent, dominant)
}

/// Raise brightness so the colour reads on a dark UI.
fn lift(c: [f32; 3]) -> Color32 {
    let max = c[0].max(c[1]).max(c[2]).max(1.0);
    let k = (220.0 / max).max(1.0);
    Color32::from_rgb((c[0] * k).min(255.0) as u8, (c[1] * k).min(255.0) as u8, (c[2] * k).min(255.0) as u8)
}

/// A neutral backdrop for when nothing is playing.
pub fn idle() -> Art {
    let n = SIZE as usize;
    let mut rgba = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 / n as f32, y as f32 / n as f32);
            let r = 40.0 + 70.0 * (1.0 - fy) * fx;
            let g = 18.0 + 10.0 * fy;
            let b = 46.0 + 60.0 * fy * (1.0 - fx);
            rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
        }
    }
    Art {
        rgba,
        accent: Color32::from_rgb(0xff, 0x4e, 0x6a),
        dominant: Color32::from_rgb(0x18, 0x14, 0x1c),
        luma: 0.12,
        right_luma: 0.12,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_cast_does_not_overpower_visible_cover_colors() {
        let mut cover = image::RgbImage::from_pixel(64, 64, image::Rgb([7, 13, 12]));
        cover.put_pixel(0, 0, image::Rgb([0, 255, 0]));
        let (_, dark) = palette(&cover);
        assert_eq!(dark, Color32::from_gray(13));

        for (i, p) in cover.pixels_mut().skip(1).take(1500).enumerate() {
            *p = if i < 1100 { image::Rgb([23, 17, 13]) } else { image::Rgb([169, 62, 21]) };
        }
        let (accent, dominant) = palette(&cover);
        assert_eq!(dominant, Color32::from_rgb(169, 62, 21));
        assert!(accent.r() > accent.g() && accent.g() > accent.b());

        let teal = image::RgbImage::from_pixel(64, 64, image::Rgb([4, 56, 49]));
        let (_, dominant) = palette(&teal);
        assert!(dominant.g() > dominant.b() && dominant.b() > dominant.r());
    }

    #[test]
    fn backdrop_lumas_distinguish_bright_white_and_dark_covers() {
        let n = SIZE as usize;
        let white_with_center_stripe: Vec<[f32; 3]> = (0..n * n)
            .map(|i| {
                let y = i / n;
                if (24..40).contains(&y) { [220.0, 80.0, 90.0] } else { [255.0, 255.0, 255.0] }
            })
            .collect();
        let (luma, right_luma) = backdrop_lumas(&white_with_center_stripe, n);
        assert!(luma > 0.75, "expected bright cover luma > 0.75, got {luma}");
        assert!(right_luma > 0.75, "expected bright cover right_luma > 0.75, got {right_luma}");

        let dark = vec![[20.0, 18.0, 24.0]; n * n];
        let (dl, dr) = backdrop_lumas(&dark, n);
        assert!(dl < 0.2 && dr < 0.2);
    }
}
