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

const BAND_H: u32 = 256;

enum SwPixels {
    /// 1 byte/px premultiplied alpha for `ImageData::Font` (R=G=B=A).
    Alpha(Vec<u8>),
    /// 4 bytes/px premultiplied sRGBA for color textures.
    Rgba(Vec<[u8; 4]>),
}

impl SwPixels {
    #[inline(always)]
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

    #[inline(always)]
    fn sample_nearest(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels.get(y * self.width + x)
    }
}

#[derive(Clone, Copy)]
enum Cmd {
    SolidRect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        src: [u8; 4],
    },
    GlyphRect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        tx0: usize,
        ty0: i32,
        tex_id: TextureId,
        vc: [u8; 4],
    },
    TexturedRect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px_min_x: f32,
        px_min_y: f32,
        min_u: f32,
        min_v: f32,
        du: f32,
        dv: f32,
        tex_id: TextureId,
        vc: [u8; 4],
        one_to_one_tx0: i32,
        one_to_one_ty0: i32,
        one_to_one: bool,
    },
    SolidTri {
        min_x: i32,
        max_x: i32,
        min_y: i32,
        max_y: i32,
        w0_row0: i64,
        w1_row0: i64,
        w2_row0: i64,
        step_x0: i64,
        step_x1: i64,
        step_x2: i64,
        step_y0: i64,
        step_y1: i64,
        step_y2: i64,
        bias0: i64,
        bias1: i64,
        bias2: i64,
        inv_area: f32,
        ca: [u8; 4],
        cb: [u8; 4],
        cc: [u8; 4],
        uniform: bool,
    },
    TexturedTri {
        min_x: i32,
        max_x: i32,
        min_y: i32,
        max_y: i32,
        w0_row0: i64,
        w1_row0: i64,
        w2_row0: i64,
        step_x0: i64,
        step_x1: i64,
        step_x2: i64,
        step_y0: i64,
        step_y1: i64,
        step_y2: i64,
        bias0: i64,
        bias1: i64,
        bias2: i64,
        inv_area: f32,
        tex_id: TextureId,
        ca: [u8; 4],
        cb: [u8; 4],
        cc: [u8; 4],
        uva: [f32; 2],
        uvb: [f32; 2],
        uvc: [f32; 2],
        same_color: bool,
    },
}

#[derive(Default)]
pub struct SwRenderer {
    textures: HashMap<TextureId, SwTexture>,
    /// Reusable strip buffer (`width * min(height, BAND_H)` pixels in `0x00RRGGBB`).
    fb: Vec<u32>,
    /// Pre-binned commands per vertical band, reused across frames to avoid allocations.
    bands: Vec<Vec<Cmd>>,
}

#[inline(always)]
fn div255(x: u32) -> u32 {
    ((x + 127) * 257) >> 16
}

#[inline(always)]
fn mul_premul(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        div255(a[0] as u32 * b[0] as u32) as u8,
        div255(a[1] as u32 * b[1] as u32) as u8,
        div255(a[2] as u32 * b[2] as u32) as u8,
        div255(a[3] as u32 * b[3] as u32) as u8,
    ]
}

#[inline(always)]
fn pack_rgb(c: [u8; 4]) -> u32 {
    ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32)
}

#[inline(always)]
fn blend_premul(dst: u32, src: [u8; 4]) -> u32 {
    let sa = src[3] as u32;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return pack_rgb(src);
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

#[inline(always)]
fn blend_alpha_u8(dst: u32, vc: [u8; 4], ga: u8) -> u32 {
    let g = ga as u32;
    let sa = div255(vc[3] as u32 * g);
    if sa == 0 {
        return dst;
    }
    let sr = div255(vc[0] as u32 * g);
    let sg = div255(vc[1] as u32 * g);
    let sb = div255(vc[2] as u32 * g);
    if sa == 255 {
        return (sr << 16) | (sg << 8) | sb;
    }
    let inv = 255 - sa;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr + div255(dr * inv)).min(255);
    let gr = (sg + div255(dg * inv)).min(255);
    let b = (sb + div255(db * inv)).min(255);
    (r << 16) | (gr << 8) | b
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

        let num_bands = self.bin_primitives(primitives, width, height, ppp);
        let clear_px = ((clear.r() as u32) << 16) | ((clear.g() as u32) << 8) | (clear.b() as u32);

        for b in 0..num_bands {
            let band_y = b as u32 * BAND_H;
            let bh = (height - band_y).min(BAND_H);
            let by0 = band_y as i32;
            let by1 = (band_y + bh) as i32;
            self.render_band(b, by0, by1, width, clear_px);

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
        }

        unsafe { ReleaseDC(hwnd, hdc) };
    }

    /// Classify every primitive once per frame and bin commands only into the bands they overlap.
    pub(crate) fn bin_primitives(
        &mut self,
        primitives: &[ClippedPrimitive],
        width: u32,
        height: u32,
        ppp: f32,
    ) -> usize {
        let num_bands = height.div_ceil(BAND_H) as usize;
        if self.bands.len() < num_bands {
            self.bands.resize_with(num_bands, Vec::new);
        }
        for band in &mut self.bands[..num_bands] {
            band.clear();
        }
        if num_bands == 0 {
            return 0;
        }

        let fw = width as i32;
        let fh = height as i32;

        for cp in primitives {
            let Primitive::Mesh(mesh) = &cp.primitive else { continue };
            if mesh.indices.is_empty() || mesh.vertices.is_empty() {
                continue;
            }
            let cx0 = ((cp.clip_rect.min.x * ppp).floor() as i32).clamp(0, fw);
            let cy0 = ((cp.clip_rect.min.y * ppp).floor() as i32).clamp(0, fh);
            let cx1 = ((cp.clip_rect.max.x * ppp).ceil() as i32).clamp(0, fw);
            let cy1 = ((cp.clip_rect.max.y * ppp).ceil() as i32).clamp(0, fh);
            if cx0 >= cx1 || cy0 >= cy1 {
                continue;
            }

            let tex = self.textures.get(&mesh.texture_id);
            let mut idx_pos = 0;
            while idx_pos + 2 < mesh.indices.len() {
                if idx_pos + 5 < mesh.indices.len() {
                    if let Some(cmd_opt) = classify_quad(
                        &mesh.vertices,
                        &mesh.indices[idx_pos..idx_pos + 6],
                        mesh.texture_id,
                        tex,
                        cx0,
                        cy0,
                        cx1,
                        cy1,
                        ppp,
                    ) {
                        if let Some((y0, y1, cmd)) = cmd_opt {
                            push_cmd(&mut self.bands[..num_bands], y0, y1, cmd);
                        }
                        idx_pos += 6;
                        continue;
                    }
                }
                let v0 = &mesh.vertices[mesh.indices[idx_pos] as usize];
                let v1 = &mesh.vertices[mesh.indices[idx_pos + 1] as usize];
                let v2 = &mesh.vertices[mesh.indices[idx_pos + 2] as usize];
                if let Some((y0, y1, cmd)) = classify_triangle(
                    v0,
                    v1,
                    v2,
                    mesh.texture_id,
                    tex,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    ppp,
                ) {
                    push_cmd(&mut self.bands[..num_bands], y0, y1, cmd);
                }
                idx_pos += 3;
            }
        }

        num_bands
    }

    pub(crate) fn render_band(&mut self, band_idx: usize, by0: i32, by1: i32, width: u32, clear_px: u32) {
        let fb_w = width as usize;
        let bh = (by1 - by0) as usize;
        self.fb.resize(fb_w * bh, 0);
        self.fb.fill(clear_px);

        let fb = &mut self.fb;
        let cmds = &self.bands[band_idx];
        let textures = &self.textures;

        for cmd in cmds {
            match *cmd {
                Cmd::SolidRect { x0, y0, x1, y1, src } => {
                    let ry0 = y0.max(by0);
                    let ry1 = y1.min(by1);
                    if ry0 >= ry1 {
                        continue;
                    }
                    if src[3] == 255 {
                        let px = pack_rgb(src);
                        for y in ry0..ry1 {
                            let row = (y - by0) as usize * fb_w;
                            fb[row + x0 as usize..row + x1 as usize].fill(px);
                        }
                    } else {
                        for y in ry0..ry1 {
                            let row = (y - by0) as usize * fb_w;
                            for p in &mut fb[row + x0 as usize..row + x1 as usize] {
                                *p = blend_premul(*p, src);
                            }
                        }
                    }
                }
                Cmd::GlyphRect { x0, y0, x1, y1, tx0, ty0, tex_id, vc } => {
                    let ry0 = y0.max(by0);
                    let ry1 = y1.min(by1);
                    if ry0 >= ry1 {
                        continue;
                    }
                    let Some(t) = textures.get(&tex_id) else { continue };
                    let SwPixels::Alpha(alpha) = &t.pixels else { continue };
                    let tex_w = t.width;
                    let w_px = (x1 - x0) as usize;
                    let band_ty0 = ty0 + (ry0 - y0);

                    if vc == [255, 255, 255, 255] {
                        for ry in 0..(ry1 - ry0) {
                            let row_off = (ry0 + ry - by0) as usize * fb_w;
                            let ty = (band_ty0 + ry) as usize;
                            let tex_row = &alpha[ty * tex_w + tx0..ty * tex_w + tx0 + w_px];
                            let dst_row = &mut fb[row_off + x0 as usize..row_off + x1 as usize];
                            for (&ga, d) in tex_row.iter().zip(dst_row.iter_mut()) {
                                if ga == 0 {
                                    continue;
                                }
                                if ga == 255 {
                                    *d = 0x00FF_FFFF;
                                } else {
                                    let g = ga as u32;
                                    let inv = 255 - g;
                                    let dst = *d;
                                    let r = (g + div255(((dst >> 16) & 0xFF) * inv)).min(255);
                                    let gr = (g + div255(((dst >> 8) & 0xFF) * inv)).min(255);
                                    let b = (g + div255((dst & 0xFF) * inv)).min(255);
                                    *d = (r << 16) | (gr << 8) | b;
                                }
                            }
                        }
                    } else if vc[3] == 255 {
                        let opaque_px = pack_rgb(vc);
                        for ry in 0..(ry1 - ry0) {
                            let row_off = (ry0 + ry - by0) as usize * fb_w;
                            let ty = (band_ty0 + ry) as usize;
                            let tex_row = &alpha[ty * tex_w + tx0..ty * tex_w + tx0 + w_px];
                            let dst_row = &mut fb[row_off + x0 as usize..row_off + x1 as usize];
                            for (&ga, d) in tex_row.iter().zip(dst_row.iter_mut()) {
                                if ga == 0 {
                                    continue;
                                }
                                if ga == 255 {
                                    *d = opaque_px;
                                } else {
                                    *d = blend_alpha_u8(*d, vc, ga);
                                }
                            }
                        }
                    } else {
                        for ry in 0..(ry1 - ry0) {
                            let row_off = (ry0 + ry - by0) as usize * fb_w;
                            let ty = (band_ty0 + ry) as usize;
                            let tex_row = &alpha[ty * tex_w + tx0..ty * tex_w + tx0 + w_px];
                            let dst_row = &mut fb[row_off + x0 as usize..row_off + x1 as usize];
                            for (&ga, d) in tex_row.iter().zip(dst_row.iter_mut()) {
                                if ga != 0 {
                                    *d = blend_alpha_u8(*d, vc, ga);
                                }
                            }
                        }
                    }
                }
                Cmd::TexturedRect {
                    x0,
                    y0,
                    x1,
                    y1,
                    px_min_x,
                    px_min_y,
                    min_u,
                    min_v,
                    du,
                    dv,
                    tex_id,
                    vc,
                    one_to_one_tx0,
                    one_to_one_ty0,
                    one_to_one,
                } => {
                    let ry0 = y0.max(by0);
                    let ry1 = y1.min(by1);
                    if ry0 >= ry1 {
                        continue;
                    }
                    let Some(t) = textures.get(&tex_id) else { continue };
                    if one_to_one {
                        let band_ty0 = one_to_one_ty0 + (ry0 - y0);
                        for ry in 0..(ry1 - ry0) {
                            let row = (ry0 + ry - by0) as usize * fb_w;
                            let ty = (band_ty0 + ry) as usize;
                            for rx in 0..(x1 - x0) {
                                let tx = (one_to_one_tx0 + rx) as usize;
                                let sample = t.sample_nearest(tx, ty);
                                if sample[3] != 0 {
                                    let src = mul_premul(sample, vc);
                                    let p = &mut fb[row + (x0 + rx) as usize];
                                    *p = blend_premul(*p, src);
                                }
                            }
                        }
                    } else {
                        for y in ry0..ry1 {
                            let v_coord = min_v + (y as f32 + 0.5 - px_min_y) * dv;
                            let row = (y - by0) as usize * fb_w;
                            let mut u_coord = min_u + (x0 as f32 + 0.5 - px_min_x) * du;
                            for p in &mut fb[row + x0 as usize..row + x1 as usize] {
                                let sample = t.sample_bilinear(u_coord, v_coord);
                                if sample[3] != 0 {
                                    let src = mul_premul(sample, vc);
                                    *p = blend_premul(*p, src);
                                }
                                u_coord += du;
                            }
                        }
                    }
                }
                Cmd::SolidTri {
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                    w0_row0,
                    w1_row0,
                    w2_row0,
                    step_x0,
                    step_x1,
                    step_x2,
                    step_y0,
                    step_y1,
                    step_y2,
                    bias0,
                    bias1,
                    bias2,
                    inv_area,
                    ca,
                    cb,
                    cc,
                    uniform,
                } => {
                    let ry0 = min_y.max(by0);
                    let ry1 = max_y.min(by1);
                    if ry0 >= ry1 {
                        continue;
                    }
                    let dy = (ry0 - min_y) as i64;
                    let mut w0_row = w0_row0 + dy * step_y0;
                    let mut w1_row = w1_row0 + dy * step_y1;
                    let mut w2_row = w2_row0 + dy * step_y2;

                    if uniform {
                        if ca[3] == 255 {
                            let px = pack_rgb(ca);
                            for y in ry0..ry1 {
                                let mut w0 = w0_row;
                                let mut w1 = w1_row;
                                let mut w2 = w2_row;
                                let row = (y - by0) as usize * fb_w;
                                for p in &mut fb[row + min_x as usize..row + max_x as usize] {
                                    if ((w0 + bias0) | (w1 + bias1) | (w2 + bias2)) >= 0 {
                                        *p = px;
                                    }
                                    w0 += step_x0;
                                    w1 += step_x1;
                                    w2 += step_x2;
                                }
                                w0_row += step_y0;
                                w1_row += step_y1;
                                w2_row += step_y2;
                            }
                        } else {
                            for y in ry0..ry1 {
                                let mut w0 = w0_row;
                                let mut w1 = w1_row;
                                let mut w2 = w2_row;
                                let row = (y - by0) as usize * fb_w;
                                for p in &mut fb[row + min_x as usize..row + max_x as usize] {
                                    if ((w0 + bias0) | (w1 + bias1) | (w2 + bias2)) >= 0 {
                                        *p = blend_premul(*p, ca);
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
                    } else {
                        for y in ry0..ry1 {
                            let mut w0 = w0_row;
                            let mut w1 = w1_row;
                            let mut w2 = w2_row;
                            let row = (y - by0) as usize * fb_w;
                            for p in &mut fb[row + min_x as usize..row + max_x as usize] {
                                if ((w0 + bias0) | (w1 + bias1) | (w2 + bias2)) >= 0 {
                                    let l0 = w0 as f32 * inv_area;
                                    let l1 = w1 as f32 * inv_area;
                                    let l2 = 1.0 - l0 - l1;
                                    let src = [
                                        (ca[0] as f32 * l0 + cb[0] as f32 * l1 + cc[0] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[1] as f32 * l0 + cb[1] as f32 * l1 + cc[1] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[2] as f32 * l0 + cb[2] as f32 * l1 + cc[2] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[3] as f32 * l0 + cb[3] as f32 * l1 + cc[3] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                    ];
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
                }
                Cmd::TexturedTri {
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                    w0_row0,
                    w1_row0,
                    w2_row0,
                    step_x0,
                    step_x1,
                    step_x2,
                    step_y0,
                    step_y1,
                    step_y2,
                    bias0,
                    bias1,
                    bias2,
                    inv_area,
                    tex_id,
                    ca,
                    cb,
                    cc,
                    uva,
                    uvb,
                    uvc,
                    same_color,
                } => {
                    let ry0 = min_y.max(by0);
                    let ry1 = max_y.min(by1);
                    if ry0 >= ry1 {
                        continue;
                    }
                    let Some(t) = textures.get(&tex_id) else { continue };
                    let dy = (ry0 - min_y) as i64;
                    let mut w0_row = w0_row0 + dy * step_y0;
                    let mut w1_row = w1_row0 + dy * step_y1;
                    let mut w2_row = w2_row0 + dy * step_y2;

                    for y in ry0..ry1 {
                        let mut w0 = w0_row;
                        let mut w1 = w1_row;
                        let mut w2 = w2_row;
                        let row = (y - by0) as usize * fb_w;
                        for p in &mut fb[row + min_x as usize..row + max_x as usize] {
                            if ((w0 + bias0) | (w1 + bias1) | (w2 + bias2)) >= 0 {
                                let l0 = w0 as f32 * inv_area;
                                let l1 = w1 as f32 * inv_area;
                                let l2 = 1.0 - l0 - l1;
                                let vc = if same_color {
                                    ca
                                } else {
                                    [
                                        (ca[0] as f32 * l0 + cb[0] as f32 * l1 + cc[0] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[1] as f32 * l0 + cb[1] as f32 * l1 + cc[1] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[2] as f32 * l0 + cb[2] as f32 * l1 + cc[2] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                        (ca[3] as f32 * l0 + cb[3] as f32 * l1 + cc[3] as f32 * l2 + 0.5)
                                            .clamp(0.0, 255.0) as u8,
                                    ]
                                };
                                let u = uva[0] * l0 + uvb[0] * l1 + uvc[0] * l2;
                                let v = uva[1] * l0 + uvb[1] * l1 + uvc[1] * l2;
                                let src = mul_premul(t.sample_bilinear(u, v), vc);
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
            }
        }
    }
}

#[inline(always)]
fn push_cmd(bands: &mut [Vec<Cmd>], y0: i32, y1: i32, cmd: Cmd) {
    if y0 >= y1 || bands.is_empty() {
        return;
    }
    let b0 = (y0.max(0) as u32 / BAND_H) as usize;
    let b1 = ((y1 - 1).max(0) as u32 / BAND_H) as usize;
    let max_b = bands.len() - 1;
    for band in &mut bands[b0.min(max_b)..=b1.min(max_b)] {
        band.push(cmd);
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_quad(
    verts: &[Vertex],
    idx: &[u32],
    tex_id: TextureId,
    tex: Option<&SwTexture>,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    ppp: f32,
) -> Option<Option<(i32, i32, Cmd)>> {
    let mut uniq = [idx[0], u32::MAX, u32::MAX, u32::MAX];
    let mut ulen = 1usize;
    for &i in &idx[1..] {
        if !uniq[..ulen].contains(&i) {
            if ulen >= 4 {
                return None;
            }
            uniq[ulen] = i;
            ulen += 1;
        }
    }
    if ulen != 4 {
        return None;
    }
    let v = [
        &verts[uniq[0] as usize],
        &verts[uniq[1] as usize],
        &verts[uniq[2] as usize],
        &verts[uniq[3] as usize],
    ];
    let c0 = v[0].color;
    if v[1].color != c0 || v[2].color != c0 || v[3].color != c0 {
        return None;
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
            return None;
        }
        if (vi.pos.y - min_y).abs() > eps && (vi.pos.y - max_y).abs() > eps {
            return None;
        }
        let expected_u = if (vi.pos.x - min_x).abs() <= eps { min_u } else { max_u };
        let expected_v = if (vi.pos.y - min_y).abs() <= eps { min_v } else { max_v };
        if (vi.uv.x - expected_u).abs() > eps || (vi.uv.y - expected_v).abs() > eps {
            return None;
        }
    }

    let x0 = ((min_x * ppp).round() as i32).max(cx0);
    let x1 = ((max_x * ppp).round() as i32).min(cx1);
    let y0 = ((min_y * ppp).round() as i32).max(cy0);
    let y1 = ((max_y * ppp).round() as i32).min(cy1);
    if x0 >= x1 || y0 >= y1 {
        return Some(None);
    }

    let vc = c0.to_array();
    let solid_uv = (max_u - min_u).abs() < 1e-6 && (max_v - min_v).abs() < 1e-6;

    if solid_uv || tex.is_none() {
        let src = if let Some(t) = tex {
            let s = if min_u == 0.0 && min_v == 0.0 {
                t.pixels.get(0)
            } else {
                t.sample_bilinear(min_u, min_v)
            };
            mul_premul(s, vc)
        } else {
            vc
        };
        if src[3] == 0 {
            return Some(None);
        }
        return Some(Some((y0, y1, Cmd::SolidRect { x0, y0, x1, y1, src })));
    }

    let t = tex.unwrap();
    let dx = (max_x - min_x) * ppp;
    let dy = (max_y - min_y) * ppp;
    if dx <= 0.0 || dy <= 0.0 {
        return Some(None);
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
            if matches!(t.pixels, SwPixels::Alpha(_)) {
                return Some(Some((
                    y0,
                    y1,
                    Cmd::GlyphRect { x0, y0, x1, y1, tx0: tx_start as usize, ty0: ty_start, tex_id, vc },
                )));
            }
            return Some(Some((
                y0,
                y1,
                Cmd::TexturedRect {
                    x0,
                    y0,
                    x1,
                    y1,
                    px_min_x,
                    px_min_y,
                    min_u,
                    min_v,
                    du,
                    dv,
                    tex_id,
                    vc,
                    one_to_one_tx0: tx_start,
                    one_to_one_ty0: ty_start,
                    one_to_one: true,
                },
            )));
        }
    }

    Some(Some((
        y0,
        y1,
        Cmd::TexturedRect {
            x0,
            y0,
            x1,
            y1,
            px_min_x,
            px_min_y,
            min_u,
            min_v,
            du,
            dv,
            tex_id,
            vc,
            one_to_one_tx0: 0,
            one_to_one_ty0: 0,
            one_to_one: false,
        },
    )))
}

#[allow(clippy::too_many_arguments)]
fn classify_triangle(
    v0: &Vertex,
    v1: &Vertex,
    v2: &Vertex,
    tex_id: TextureId,
    tex: Option<&SwTexture>,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    ppp: f32,
) -> Option<(i32, i32, Cmd)> {
    let to_fp = |val: f32| -> i64 { (val * ppp * 16.0).round() as i64 };
    let p0 = (to_fp(v0.pos.x), to_fp(v0.pos.y));
    let mut p1 = (to_fp(v1.pos.x), to_fp(v1.pos.y));
    let mut p2 = (to_fp(v2.pos.x), to_fp(v2.pos.y));

    let a = v0;
    let mut b = v1;
    let mut c = v2;

    let mut area = (p1.0 - p0.0) * (p2.1 - p0.1) - (p1.1 - p0.1) * (p2.0 - p0.0);
    if area == 0 {
        return None;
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
        return None;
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

    let w0_row0 = (p2.0 - p1.0) * (start_y - p1.1) - (p2.1 - p1.1) * (start_x - p1.0);
    let w1_row0 = (p0.0 - p2.0) * (start_y - p2.1) - (p0.1 - p2.1) * (start_x - p2.0);
    let w2_row0 = (p1.0 - p0.0) * (start_y - p0.1) - (p1.1 - p0.1) * (start_x - p0.0);

    let step_x0 = a12 * 16;
    let step_x1 = a20 * 16;
    let step_x2 = a01 * 16;
    let step_y0 = b12 * 16;
    let step_y1 = b20 * 16;
    let step_y2 = b01 * 16;

    let inv_area = 1.0 / area as f32;
    let same_uv = (a.uv.x - b.uv.x).abs() < 1e-6
        && (a.uv.y - b.uv.y).abs() < 1e-6
        && (a.uv.x - c.uv.x).abs() < 1e-6
        && (a.uv.y - c.uv.y).abs() < 1e-6;

    if same_uv || tex.is_none() {
        let mut ca = a.color.to_array();
        let mut cb = b.color.to_array();
        let mut cc = c.color.to_array();
        if let Some(t) = tex {
            let ts = if a.uv.x == 0.0 && a.uv.y == 0.0 {
                t.pixels.get(0)
            } else {
                t.sample_bilinear(a.uv.x, a.uv.y)
            };
            if ts != [255, 255, 255, 255] {
                ca = mul_premul(ts, ca);
                cb = mul_premul(ts, cb);
                cc = mul_premul(ts, cc);
            }
        }
        if ca[3] == 0 && cb[3] == 0 && cc[3] == 0 {
            return None;
        }
        let uniform = ca == cb && cb == cc;
        return Some((
            min_y,
            max_y,
            Cmd::SolidTri {
                min_x,
                max_x,
                min_y,
                max_y,
                w0_row0,
                w1_row0,
                w2_row0,
                step_x0,
                step_x1,
                step_x2,
                step_y0,
                step_y1,
                step_y2,
                bias0,
                bias1,
                bias2,
                inv_area,
                ca,
                cb,
                cc,
                uniform,
            },
        ));
    }

    let ca = a.color.to_array();
    let cb = b.color.to_array();
    let cc = c.color.to_array();
    let same_color = ca == cb && cb == cc;

    Some((
        min_y,
        max_y,
        Cmd::TexturedTri {
            min_x,
            max_x,
            min_y,
            max_y,
            w0_row0,
            w1_row0,
            w2_row0,
            step_x0,
            step_x1,
            step_x2,
            step_y0,
            step_y1,
            step_y2,
            bias0,
            bias1,
            bias2,
            inv_area,
            tex_id,
            ca,
            cb,
            cc,
            uva: [a.uv.x, a.uv.y],
            uvb: [b.uv.x, b.uv.y],
            uvc: [c.uv.x, c.uv.y],
            same_color,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{FontImage, Mesh, Rect};
    use egui::{pos2, vec2};

    fn make_font_tex() -> SwTexture {
        let mut px = vec![0u8; 64 * 64];
        px[0] = 255; // white UV (0,0) texel
        for y in 4..20 {
            for x in 4..12 {
                px[y * 64 + x] = 200;
            }
        }
        SwTexture { width: 64, height: 64, pixels: SwPixels::Alpha(px) }
    }

    #[test]
    fn renders_rects_glyphs_and_tris_across_band_boundary() {
        let mut r = SwRenderer::default();
        let tex_id = TextureId::Managed(0);
        r.textures.insert(tex_id, make_font_tex());

        let mut mesh = Mesh::with_texture(tex_id);
        // Solid rect spanning band 0 -> band 1 boundary (y = 250..270)
        mesh.add_colored_rect(
            Rect::from_min_max(pos2(10.0, 250.0), pos2(30.0, 270.0)),
            Color32::from_rgb(20, 40, 60),
        );
        // 1:1 Glyph quad inside Alpha texture spanning band boundary
        let rect = Rect::from_min_size(pos2(40.0, 252.0), vec2(8.0, 16.0));
        let uv = Rect::from_min_size(pos2(4.0 / 64.0, 4.0 / 64.0), vec2(8.0 / 64.0, 16.0 / 64.0));
        mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
        // Triangle crossing band boundary
        mesh.colored_vertex(pos2(60.0, 250.0), Color32::from_rgb(255, 0, 0));
        mesh.colored_vertex(pos2(80.0, 250.0), Color32::from_rgb(255, 0, 0));
        mesh.colored_vertex(pos2(70.0, 270.0), Color32::from_rgb(255, 0, 0));
        let base = mesh.vertices.len() as u32 - 3;
        mesh.indices.extend_from_slice(&[base, base + 1, base + 2]);

        let prims = vec![ClippedPrimitive {
            clip_rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 400.0)),
            primitive: Primitive::Mesh(mesh),
        }];

        let w = 200u32;
        let h = 400u32;
        let num_bands = r.bin_primitives(&prims, w, h, 1.0);
        assert_eq!(num_bands, 2);

        r.render_band(0, 0, 256, w, 0);
        // Solid rect pixel at (15, 255)
        assert_eq!(r.fb[255 * w as usize + 15], 0x0014_283C);
        // Alpha glyph pixel (200/255 white on black -> ~200)
        assert_eq!(r.fb[255 * w as usize + 42], 0x00C8_C8C8);
        // Triangle interior at (70, 255)
        assert_eq!(r.fb[255 * w as usize + 70], 0x00FF_0000);

        r.render_band(1, 256, 400, w, 0);
        // Band 1 row 0 == y 256
        assert_eq!(r.fb[15], 0x0014_283C);
        assert_eq!(r.fb[42], 0x00C8_C8C8);
        assert_eq!(r.fb[70], 0x00FF_0000);
    }

    #[test]
    fn bench_100_frames_scrolling_scene() {
        use egui::epaint::Vertex;

        let mut r = SwRenderer::default();
        let mut fi = FontImage::new([512, 512]);
        fi.pixels[0] = 1.0;
        for y in 8..32 {
            for x in 8..32 {
                fi.pixels[y * 512 + x] = 0.7;
            }
        }
        let delta = TexturesDelta {
            set: vec![(
                TextureId::Managed(0),
                egui::epaint::ImageDelta::full(ImageData::Font(fi), Default::default()),
            )],
            free: vec![],
        };
        r.apply_textures(&delta);

        // Build ~40 scrolling cards: background rect + 32 corner/fringe triangles + 32 glyph quads each.
        let mut prims = Vec::with_capacity(40);
        let card_col = Color32::from_rgb(24, 28, 36);
        let border_col = Color32::from_rgb(50, 60, 80);
        let text_col = Color32::from_rgb(220, 225, 235);
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(1120.0, 740.0));
        let white_uv = pos2(0.0, 0.0);

        for i in 0..40 {
            let y = 20.0 + i as f32 * 18.0;
            let mut mesh = Mesh::with_texture(TextureId::Managed(0));
            // Card fill rect
            mesh.add_colored_rect(Rect::from_min_size(pos2(24.0, y), vec2(1070.0, 15.0)), card_col);
            // 16 uniform corner triangles + 16 AA fringe triangles (varying alpha)
            for k in 0..16 {
                let bx = 24.0 + (k as f32) * 60.0;
                let base = mesh.vertices.len() as u32;
                mesh.vertices.push(Vertex { pos: pos2(bx, y), uv: white_uv, color: border_col });
                mesh.vertices.push(Vertex { pos: pos2(bx + 6.0, y), uv: white_uv, color: border_col });
                mesh.vertices.push(Vertex { pos: pos2(bx, y + 6.0), uv: white_uv, color: border_col });
                mesh.indices.extend_from_slice(&[base, base + 1, base + 2]);

                let fbase = mesh.vertices.len() as u32;
                mesh.vertices.push(Vertex { pos: pos2(bx, y + 14.0), uv: white_uv, color: border_col });
                mesh.vertices.push(Vertex { pos: pos2(bx + 8.0, y + 14.0), uv: white_uv, color: border_col });
                mesh.vertices.push(Vertex { pos: pos2(bx + 4.0, y + 15.0), uv: white_uv, color: Color32::TRANSPARENT });
                mesh.indices.extend_from_slice(&[fbase, fbase + 1, fbase + 2]);
            }
            // 32 glyph quads
            for g in 0..32 {
                let gr = Rect::from_min_size(pos2(40.0 + g as f32 * 9.0, y + 2.0), vec2(8.0, 11.0));
                let uv = Rect::from_min_size(pos2(8.0 / 512.0, 8.0 / 512.0), vec2(8.0 / 512.0, 11.0 / 512.0));
                mesh.add_rect_with_uv(gr, uv, text_col);
            }
            prims.push(ClippedPrimitive { clip_rect: clip, primitive: Primitive::Mesh(mesh) });
        }

        let w = 1120u32;
        let h = 740u32;
        let start = std::time::Instant::now();
        for _ in 0..100 {
            let n = r.bin_primitives(&prims, w, h, 1.0);
            for b in 0..n {
                let by0 = (b as u32 * BAND_H) as i32;
                let by1 = ((b as u32 * BAND_H) + (h - b as u32 * BAND_H).min(BAND_H)) as i32;
                r.render_band(b, by0, by1, w, 0x0010_141A);
            }
        }
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!("SwRenderer 100 frames (1120x740): total={elapsed_ms:.2}ms, per_frame={:.3}ms", elapsed_ms / 100.0);
    }
}
