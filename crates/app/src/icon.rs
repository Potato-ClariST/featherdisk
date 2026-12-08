//! The app icon, drawn in code so the build needs no image files.
//! Used by build.rs (for the .ico) and at runtime (for the window icon).

use std::f32::consts::PI;

const C1: [f32; 3] = [20.0, 184.0, 166.0]; // teal
const C2: [f32; 3] = [37.0, 99.0, 235.0]; // blue

fn in_rounded_rect(x: f32, y: f32) -> bool {
    let (lo, hi, r) = (0.04, 0.96, 0.22);
    if !(lo..=hi).contains(&x) || !(lo..=hi).contains(&y) {
        return false;
    }
    let cx = x.clamp(lo + r, hi - r);
    let cy = y.clamp(lo + r, hi - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// Returns feather intensity in `[0.0, 1.0]` for normalized coordinates `(x, y)` in `[0, 1]^2`.
fn feather_sample(x: f32, y: f32) -> f32 {
    // Axis from bottom-left quill base (0.21, 0.81) to top-right plume tip (0.79, 0.19).
    const BX: f32 = 0.21;
    const BY: f32 = 0.81;
    const DX: f32 = 0.58;
    const DY: f32 = -0.62;
    const LEN: f32 = 0.848_999_4; // sqrt(0.58^2 + 0.62^2)
    const TX: f32 = DX / LEN;
    const TY: f32 = DY / LEN;
    const NX: f32 = -TY; // (0.730, 0.683), points down-right
    const NY: f32 = TX;

    let vx = x - BX;
    let vy = y - BY;
    let s = (vx * TX + vy * TY) / LEN;
    if !(-0.02..=1.02).contains(&s) {
        return 0.0;
    }

    let u = vx * NX + vy * NY;
    let spine = -0.045 * (PI * s.clamp(0.0, 1.0)).sin();
    let w = u - spine;
    let aw = w.abs();

    // Quill stem at the bottom-left.
    let in_quill = (0.0..=0.25).contains(&s) && aw <= 0.017 * (0.75 + 0.25 * (s / 0.25));

    // Plume body from s = 0.19 to 1.00.
    let mut in_plume = false;
    if (0.19..=1.0).contains(&s) {
        let t = (s - 0.19) / 0.81;
        let half_w = 0.21 * (PI * t.powf(0.68)).sin().powf(0.85);
        if aw <= half_w {
            // Two angled barb notches for a recognizable minimalist feather silhouette.
            let n1 = if w < 0.0 {
                let c = 0.50 - 0.42 * w;
                (1.0 - (s - c).abs() / 0.036).max(0.0)
            } else {
                0.0
            };
            let n2 = if w > 0.0 {
                let c = 0.64 + 0.42 * w;
                (1.0 - (s - c).abs() / 0.036).max(0.0)
            } else {
                0.0
            };
            let cut = n1.max(n2);
            if aw <= half_w * (1.0 - 0.52 * cut) {
                in_plume = true;
            }
        }
    }

    if in_plume && (0.24..=0.80).contains(&s) && aw <= 0.012 {
        return 0.65; // subtle central midrib
    }
    if in_quill || in_plume {
        1.0
    } else {
        0.0
    }
}

/// Straight-alpha RGBA pixels, `size` x `size`, top row first.
pub fn render(size: u32) -> Vec<u8> {
    const N: u32 = 4; // supersampling
    let s = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut bg, mut fg) = (0u32, 0.0f32);
            for sy in 0..N {
                for sx in 0..N {
                    let px = (x as f32 + (sx as f32 + 0.5) / N as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / N as f32) / s;
                    if in_rounded_rect(px, py) {
                        bg += 1;
                        fg += feather_sample(px, py);
                    }
                }
            }
            let t = ((x as f32 + 0.5) / s + (y as f32 + 0.5) / s) / 2.0;
            let w = if bg > 0 { (fg / bg as f32).clamp(0.0, 1.0) } else { 0.0 };
            for c in 0..3 {
                let base = C1[c] + (C2[c] - C1[c]) * t;
                out.push((base + (255.0 - base) * w).round() as u8);
            }
            out.push((bg * 255 / (N * N)) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_feather_icon() {
        let rgba = render(64);
        assert_eq!(rgba.len(), 64 * 64 * 4);
        let mut opaque = 0usize;
        let mut bright = 0usize;
        for px in rgba.chunks_exact(4) {
            if px[3] > 200 {
                opaque += 1;
                if px[0] > 210 && px[1] > 210 && px[2] > 210 {
                    bright += 1;
                }
            }
        }
        assert!(opaque > 2500);
        let ratio = bright as f32 / opaque as f32;
        assert!((0.10..=0.45).contains(&ratio), "unexpected feather coverage: {ratio:.3}");
    }
}
