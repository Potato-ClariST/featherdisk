//! Pure-CPU banded software rasterizer for `egui` with Win32 GDI presentation.
//! Eliminates DX12 / Vulkan / OpenGL driver DLLs, VRAM overhead, and full-screen
//! framebuffer allocations.

use egui::epaint::{ImageData, Primitive, Vertex};
use egui::{ClippedPrimitive, Color32, TextureId, TexturesDelta};
use std::collections::HashMap;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, RGBQUAD,
};

const BAND_H: u32 = 128;

enum SwPixels {
    /// 1 byte/px premultiplied alpha for `ImageData::Font` (R=G=B=A).
    Alpha(Vec<u8>),
    /// 4 bytes/px premultiplied sRGBA for color textures.
    Rgba(Vec<[u8; 4]>),
}

impl SwPixels {
    #[inline]
    fn get(&self, idx: usize) -> [u8; 4] {
        match self {
            SwPixels::Alpha(v) => {
                let a = v[idx];
                [a, a, a, a]
            }
            SwPixels::Rgba(v) => v[idx],
        }
    }
}

struct SwTexture {
    width: usize,
    height: usize,
    pixels: SwPixels,
}

impl SwTexture {
    #[inline]
    fn sample_bilinear(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [0, 0, 0, 0];
        }
        let max_x = (self.width - 1) as i32;
        let max_y = (self.height - 1) as i32;
        let fx = u * self.width as f32 - 0.5;
        let fy = v * self.height as f32 - 0.5;
        let x0f = fx.floor();
        let y0f = fy.floor();
        let wx = ((fx - x0f) * 256.0) as u32;
        let wy = ((fy - y0f) * 256.0) as u32;
        let x0 = (x0f as i32).clamp(0, max_x) as usize;
        let y0 = (y0f as i32).clamp(0, max_y) as usize;
        let x1 = ((x0f as i32) + 1).clamp(0, max_x) as usize;
        let y1 = ((y0f as i32) + 1).clamp(0, max_y) as usize;

        if wx == 0 && wy == 0 {
            return self.pixels.get(y0 * self.width + x0);
        }

        let ix = 256 - wx;
        let iy = 256 - wy;
        let w00 = ix * iy;
        let w10 = wx * iy;
        let w01 = ix * wy;
        let w11 = wx * wy;

        match &self.pixels {
            SwPixels::Alpha(v) => {
                let p00 = v[y0 * self.width + x0] as u32;
                let p10 = v[y0 * self.width + x1] as u32;
                let p01 = v[y1 * self.width + x0] as u32;
                let p11 = v[y1 * self.width + x1] as u32;
                let a = ((p00 * w00 + p10 * w10 + p01 * w01 + p11 * w11 + 32768) >> 16).min(255) as u8;
                [a, a, a, a]
            }
            SwPixels::Rgba(v) => {
                let p00 = v[y0 * self.width + x0];
                let p10 = v[y0 * self.width + x1];
                let p01 = v[y1 * self.width + x0];
                let p11 = v[y1 * self.width + x1];
                let mut out = [0u8; 4];
                for c in 0..4 {
                    let sum = p00[c] as u32 * w00 + p10[c] as u32 * w10 + p01[c] as u32 * w01 + p11[c] as u32 * w11;
                    out[c] = ((sum + 32768) >> 16).min(255) as u8;
                }
                out
            }
        }
    }

    #[inline]
    fn sample_nearest(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels.get(y * self.width + x)
    }
}

#[derive(Default)]
pub struct SwRenderer {
    textures: HashMap<TextureId, SwTexture>,
    /// Reusable strip buffer (`width * min(height, BAND_H)` pixels in `0x00RRGGBB`).
    fb: Vec<u32>,
}

#[inline]
fn div255(x: u32) -> u32 {
    ((x + 127) * 257) >> 16
}

#[inline]
fn mul_premul(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        div255(a[0] as u32 * b[0] as u32) as u8,
        div255(a[1] as u32 * b[1] as u32) as u8,
        div255(a[2] as u32 * b[2] as u32) as u8,
        div255(a[3] as u32 * b[3] as u32) as u8,
    ]
}

#[inline]
fn blend_premul(dst: u32, src: [u8; 4]) -> u32 {
    let sa = src[3] as u32;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return ((src[0] as u32) << 16) | ((src[1] as u32) << 8) | (src[2] as u32);
    }
    let inv = 255 - sa;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (src[0] as u32 + div255(dr * inv)).min(255);
    let g = (src[1] as u32 + div255(dg * inv)).min(255);
    let b = (src[2] as u32 + div255(db * inv)).min(255);
    (r << 16) | (g << 8) | b
}

impl SwRenderer {
    pub fn apply_textures(&mut self, delta: &TexturesDelta) {
        for (id, img_delta) in &delta.set {
            let (w, h, src_pixels) = match &img_delta.image {
                ImageData::Color(img) => {
                    let px: Vec<[u8; 4]> = img.pixels.iter().map(|c| c.to_array()).collect();
                    (img.width(), img.height(), SwPixels::Rgba(px))
                }
                ImageData::Font(img) => {
                    let px: Vec<u8> = img.srgba_pixels(None).map(|c| c.a()).collect();
                    (img.width(), img.height(), SwPixels::Alpha(px))
                }
            };
            if let Some([px, py]) = img_delta.pos {
                if let Some(tex) = self.textures.get_mut(id) {
                    match (&mut tex.pixels, &src_pixels) {
                        (SwPixels::Alpha(dst), SwPixels::Alpha(src)) => {
                            for row in 0..h {
                                if py + row >= tex.height {
                                    break;
                                }
                                let dst_off = (py + row) * tex.width + px;
                                let copy_w = w.min(tex.width.saturating_sub(px));
                                let src_off = row * w;
                                dst[dst_off..dst_off + copy_w].copy_from_slice(&src[src_off..src_off + copy_w]);
                            }
                            continue;
                        }
                        (SwPixels::Rgba(dst), SwPixels::Rgba(src)) => {
                            for row in 0..h {
                                if py + row >= tex.height {
                                    break;
                                }
                                let dst_off = (py + row) * tex.width + px;
                                let copy_w = w.min(tex.width.saturating_sub(px));
                                let src_off = row * w;
                                dst[dst_off..dst_off + copy_w].copy_from_slice(&src[src_off..src_off + copy_w]);
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            self.textures.insert(*id, SwTexture { width: w, height: h, pixels: src_pixels });
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn render_and_present(
        &mut self,
        hwnd: HWND,
        primitives: &[ClippedPrimitive],
        width: u32,
        height: u32,
        ppp: f32,
        clear: Color32,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        let hdc = unsafe { GetDC(hwnd) };
        if hdc.is_null() {
            return;
        }

        let fb_w = width as usize;
        let fw = width as i32;
        let fh = height as i32;
        let clear_px = ((clear.r() as u32) << 16) | ((clear.g() as u32) << 8) | (clear.b() as u32);

        let mut band_y = 0u32;
        while band_y < height {
            let bh = (height - band_y).min(BAND_H);
            let by0 = band_y as i32;
            let by1 = (band_y + bh) as i32;
            self.fb.resize(fb_w * bh as usize, 0);
            self.fb.fill(clear_px);

            for cp in primitives {
                let Primitive::Mesh(mesh) = &cp.primitive else { continue };
                if mesh.indices.is_empty() || mesh.vertices.is_empty() {
                    continue;
                }
                let cx0 = ((cp.clip_rect.min.x * ppp).floor() as i32).clamp(0, fw);
                let cy0 = ((cp.clip_rect.min.y * ppp).floor() as i32).clamp(0, fh).max(by0);
                let cx1 = ((cp.clip_rect.max.x * ppp).ceil() as i32).clamp(0, fw);
                let cy1 = ((cp.clip_rect.max.y * ppp).ceil() as i32).clamp(0, fh).min(by1);
                if cx0 >= cx1 || cy0 >= cy1 {
                    continue;
                }
                let tex = self.textures.get(&mesh.texture_id);
                let fb = &mut self.fb;

                let mut idx_pos = 0;
                while idx_pos + 2 < mesh.indices.len() {
                    if idx_pos + 5 < mesh.indices.len() {
                        if let Some(handled) = try_draw_quad(
                            fb,
                            fb_w,
                            by0,
                            &mesh.vertices,
                            &mesh.indices[idx_pos..idx_pos + 6],
                            tex,
                            cx0,
                            cy0,
                            cx1,
                            cy1,
                            ppp,
                        ) {
                            if handled {
                                idx_pos += 6;
                                continue;
                            }
                        }
                    }
                    let v0 = &mesh.vertices[mesh.indices[idx_pos] as usize];
                    let v1 = &mesh.vertices[mesh.indices[idx_pos + 1] as usize];
                    let v2 = &mesh.vertices[mesh.indices[idx_pos + 2] as usize];
                    draw_triangle(fb, fb_w, by0, v0, v1, v2, tex, cx0, cy0, cx1, cy1, ppp);
                    idx_pos += 3;
                }
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(bh as i32), // top-down strip DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
            };
            unsafe {
                SetDIBitsToDevice(
                    hdc,
                    0,
                    by0,
                    width,
                    bh,
                    0,
                    0,
                    0,
                    bh,
                    self.fb.as_ptr() as *const _,
                    &bmi,
                    DIB_RGB_COLORS,
                );
            }
            band_y += bh;
        }

        unsafe { ReleaseDC(hwnd, hdc) };
    }
}

#[allow(clippy::too_many_arguments)]
fn try_draw_quad(
    fb: &mut [u32],
    w: usize,
    by0: i32,
    verts: &[Vertex],
    idx: &[u32],
    tex: Option<&SwTexture>,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    ppp: f32,
) -> Option<bool> {
    let mut uniq = [idx[0], u32::MAX, u32::MAX, u32::MAX];
    let mut ulen = 1usize;
    for &i in &idx[1..] {
        if !uniq[..ulen].contains(&i) {
            if ulen >= 4 {
                return Some(false);
            }
            uniq[ulen] = i;
            ulen += 1;
        }
    }
    if ulen != 4 {
        return Some(false);
    }
    let v = [
        &verts[uniq[0] as usize],
        &verts[uniq[1] as usize],
        &verts[uniq[2] as usize],
        &verts[uniq[3] as usize],
    ];
    let c0 = v[0].color;
    if v[1].color != c0 || v[2].color != c0 || v[3].color != c0 {
        return Some(false);
    }
    let (mut min_x, mut max_x) = (v[0].pos.x, v[0].pos.x);
    let (mut min_y, mut max_y) = (v[0].pos.y, v[0].pos.y);
    let (mut min_u, mut max_u) = (v[0].uv.x, v[0].uv.x);
    let (mut min_v, mut max_v) = (v[0].uv.y, v[0].uv.y);
    for &vi in &v[1..] {
        min_x = min_x.min(vi.pos.x);
        max_x = max_x.max(vi.pos.x);
        min_y = min_y.min(vi.pos.y);
        max_y = max_y.max(vi.pos.y);
        min_u = min_u.min(vi.uv.x);
        max_u = max_u.max(vi.uv.x);
        min_v = min_v.min(vi.uv.y);
        max_v = max_v.max(vi.uv.y);
    }
    let eps = 1e-4;
    for &vi in &v {
        if (vi.pos.x - min_x).abs() > eps && (vi.pos.x - max_x).abs() > eps {
            return Some(false);
        }
        if (vi.pos.y - min_y).abs() > eps && (vi.pos.y - max_y).abs() > eps {
            return Some(false);
        }
        let expected_u = if (vi.pos.x - min_x).abs() <= eps { min_u } else { max_u };
        let expected_v = if (vi.pos.y - min_y).abs() <= eps { min_v } else { max_v };
        if (vi.uv.x - expected_u).abs() > eps || (vi.uv.y - expected_v).abs() > eps {
            return Some(false);
        }
    }

    let x0 = ((min_x * ppp).round() as i32).max(cx0);
    let x1 = ((max_x * ppp).round() as i32).min(cx1);
    let y0 = ((min_y * ppp).round() as i32).max(cy0);
    let y1 = ((max_y * ppp).round() as i32).min(cy1);
    if x0 >= x1 || y0 >= y1 {
        return Some(true);
    }

    let vc = c0.to_array();
    let solid_uv = (max_u - min_u).abs() < 1e-6 && (max_v - min_v).abs() < 1e-6;

    if solid_uv || tex.is_none() {
        let src = if let Some(t) = tex { mul_premul(t.sample_bilinear(min_u, min_v), vc) } else { vc };
        if src[3] == 0 {
            return Some(true);
        }
        if src[3] == 255 {
            let px = ((src[0] as u32) << 16) | ((src[1] as u32) << 8) | (src[2] as u32);
            for y in y0..y1 {
                let row = (y - by0) as usize * w;
                fb[row + x0 as usize..row + x1 as usize].fill(px);
            }
        } else {
            for y in y0..y1 {
                let row = (y - by0) as usize * w;
                for x in x0..x1 {
                    let p = &mut fb[row + x as usize];
                    *p = blend_premul(*p, src);
                }
            }
        }
        return Some(true);
    }

    let t = tex.unwrap();
    let dx = (max_x - min_x) * ppp;
    let dy = (max_y - min_y) * ppp;
    if dx <= 0.0 || dy <= 0.0 {
        return Some(true);
    }
    let du = (max_u - min_u) / dx;
    let dv = (max_v - min_v) / dy;
    let px_min_x = min_x * ppp;
    let px_min_y = min_y * ppp;

    let one_to_one = (du * t.width as f32 - 1.0).abs() < 1e-3 && (dv * t.height as f32 - 1.0).abs() < 1e-3;
    if one_to_one {
        let tx_start = ((min_u + (x0 as f32 + 0.5 - px_min_x) * du) * t.width as f32).floor() as i32;
        let ty_start = ((min_v + (y0 as f32 + 0.5 - px_min_y) * dv) * t.height as f32).floor() as i32;
        if tx_start >= 0
            && ty_start >= 0
            && (tx_start + (x1 - x0)) as usize <= t.width
            && (ty_start + (y1 - y0)) as usize <= t.height
        {
            for ry in 0..(y1 - y0) {
                let row = (y0 + ry - by0) as usize * w;
                let ty = (ty_start + ry) as usize;
                for rx in 0..(x1 - x0) {
                    let tx = (tx_start + rx) as usize;
                    let sample = t.sample_nearest(tx, ty);
                    if sample[3] != 0 {
                        let src = mul_premul(sample, vc);
                        let p = &mut fb[row + (x0 + rx) as usize];
                        *p = blend_premul(*p, src);
                    }
                }
            }
            return Some(true);
        }
    }

    for y in y0..y1 {
        let v_coord = min_v + (y as f32 + 0.5 - px_min_y) * dv;
        let row = (y - by0) as usize * w;
        let mut u_coord = min_u + (x0 as f32 + 0.5 - px_min_x) * du;
        for x in x0..x1 {
            let sample = t.sample_bilinear(u_coord, v_coord);
            if sample[3] != 0 {
                let src = mul_premul(sample, vc);
                let p = &mut fb[row + x as usize];
                *p = blend_premul(*p, src);
            }
            u_coord += du;
        }
    }
    Some(true)
}

#[allow(clippy::too_many_arguments)]
fn draw_triangle(
    fb: &mut [u32],
    fb_w: usize,
    by0: i32,
    v0: &Vertex,
    v1: &Vertex,
    v2: &Vertex,
    tex: Option<&SwTexture>,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    ppp: f32,
) {
    let to_fp = |val: f32| -> i64 { (val * ppp * 16.0).round() as i64 };
    let p0 = (to_fp(v0.pos.x), to_fp(v0.pos.y));
    let mut p1 = (to_fp(v1.pos.x), to_fp(v1.pos.y));
    let mut p2 = (to_fp(v2.pos.x), to_fp(v2.pos.y));

    let a = v0;
    let mut b = v1;
    let mut c = v2;

    let mut area = (p1.0 - p0.0) * (p2.1 - p0.1) - (p1.1 - p0.1) * (p2.0 - p0.0);
    if area == 0 {
        return;
    }
    if area < 0 {
        std::mem::swap(&mut p1, &mut p2);
        std::mem::swap(&mut b, &mut c);
        area = -area;
    }

    let min_x = ((p0.0.min(p1.0).min(p2.0) + 7) >> 4).max(cx0 as i64) as i32;
    let max_x = ((p0.0.max(p1.0).max(p2.0) + 15) >> 4).min(cx1 as i64) as i32;
    let min_y = ((p0.1.min(p1.1).min(p2.1) + 7) >> 4).max(cy0 as i64) as i32;
    let max_y = ((p0.1.max(p1.1).max(p2.1) + 15) >> 4).min(cy1 as i64) as i32;
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let is_top_left = |pa: (i64, i64), pb: (i64, i64)| -> bool {
        let dy = pb.1 - pa.1;
        let dx = pb.0 - pa.0;
        dy < 0 || (dy == 0 && dx > 0)
    };
    let bias0 = if is_top_left(p1, p2) { 0 } else { -1 };
    let bias1 = if is_top_left(p2, p0) { 0 } else { -1 };
    let bias2 = if is_top_left(p0, p1) { 0 } else { -1 };

    let a12 = p1.1 - p2.1;
    let b12 = p2.0 - p1.0;
    let a20 = p2.1 - p0.1;
    let b20 = p0.0 - p2.0;
    let a01 = p0.1 - p1.1;
    let b01 = p1.0 - p0.0;

    let start_x = min_x as i64 * 16 + 8;
    let start_y = min_y as i64 * 16 + 8;

    let mut w0_row = (p2.0 - p1.0) * (start_y - p1.1) - (p2.1 - p1.1) * (start_x - p1.0);
    let mut w1_row = (p0.0 - p2.0) * (start_y - p2.1) - (p0.1 - p2.1) * (start_x - p2.0);
    let mut w2_row = (p1.0 - p0.0) * (start_y - p0.1) - (p1.1 - p0.1) * (start_x - p0.0);

    let step_x0 = a12 * 16;
    let step_x1 = a20 * 16;
    let step_x2 = a01 * 16;
    let step_y0 = b12 * 16;
    let step_y1 = b20 * 16;
    let step_y2 = b01 * 16;

    let inv_area = 1.0 / area as f32;
    let same_color = a.color == b.color && b.color == c.color;
    let ca = a.color.to_array();
    let cb = b.color.to_array();
    let cc = c.color.to_array();

    for y in min_y..max_y {
        let mut w0 = w0_row;
        let mut w1 = w1_row;
        let mut w2 = w2_row;
        let row = (y - by0) as usize * fb_w;
        for x in min_x..max_x {
            if (w0 + bias0) >= 0 && (w1 + bias1) >= 0 && (w2 + bias2) >= 0 {
                let l0 = w0 as f32 * inv_area;
                let l1 = w1 as f32 * inv_area;
                let l2 = 1.0 - l0 - l1;
                let vc = if same_color {
                    ca
                } else {
                    [
                        (ca[0] as f32 * l0 + cb[0] as f32 * l1 + cc[0] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                        (ca[1] as f32 * l0 + cb[1] as f32 * l1 + cc[1] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                        (ca[2] as f32 * l0 + cb[2] as f32 * l1 + cc[2] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                        (ca[3] as f32 * l0 + cb[3] as f32 * l1 + cc[3] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                    ]
                };
                let src = if let Some(t) = tex {
                    let u = a.uv.x * l0 + b.uv.x * l1 + c.uv.x * l2;
                    let v = a.uv.y * l0 + b.uv.y * l1 + c.uv.y * l2;
                    mul_premul(t.sample_bilinear(u, v), vc)
                } else {
                    vc
                };
                let p = &mut fb[row + x as usize];
                *p = blend_premul(*p, src);
            }
            w0 += step_x0;
            w1 += step_x1;
            w2 += step_x2;
        }
        w0_row += step_y0;
        w1_row += step_y1;
        w2_row += step_y2;
    }
}
