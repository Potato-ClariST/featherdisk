//! The app icon, drawn in code so the build needs no image files.
//! Used by build.rs (for the .ico) and at runtime (for the window icon).

const C1: [f32; 3] = [20.0, 184.0, 166.0]; // teal
const C2: [f32; 3] = [37.0, 99.0, 235.0]; // blue
const BOLT: [(f32, f32); 6] = [(0.60, 0.13), (0.29, 0.56), (0.48, 0.56), (0.40, 0.88), (0.72, 0.44), (0.54, 0.44)];

fn in_rounded_rect(x: f32, y: f32) -> bool {
    let (lo, hi, r) = (0.04, 0.96, 0.22);
    if !(lo..=hi).contains(&x) || !(lo..=hi).contains(&y) {
        return false;
    }
    let cx = x.clamp(lo + r, hi - r);
    let cy = y.clamp(lo + r, hi - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn in_poly(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Straight-alpha RGBA pixels, `size` x `size`, top row first.
pub fn render(size: u32) -> Vec<u8> {
    const N: u32 = 4; // supersampling
    let s = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut bg, mut bolt) = (0u32, 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let px = (x as f32 + (sx as f32 + 0.5) / N as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / N as f32) / s;
                    if in_rounded_rect(px, py) {
                        bg += 1;
                        if in_poly(px, py, &BOLT) {
                            bolt += 1;
                        }
                    }
                }
            }
            let t = ((x as f32 + 0.5) / s + (y as f32 + 0.5) / s) / 2.0;
            let w = if bg > 0 { bolt as f32 / bg as f32 } else { 0.0 };
            for c in 0..3 {
                let base = C1[c] + (C2[c] - C1[c]) * t;
                out.push((base + (255.0 - base) * w).round() as u8);
            }
            out.push((bg * 255 / (N * N)) as u8);
        }
    }
    out
}
