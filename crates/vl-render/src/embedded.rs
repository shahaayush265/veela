//! CPU-assisted BGRA frame processor and `libass` subtitle compositor implementing
//! `vl_core::VideoPresenter` with `PresentationMode::EmbeddedTexture` (used on Windows
//! D3D11 GPUI `RenderImage` and any non-Wayland host).

use crate::{BlurRect, ColorAdjustments, CropMode, SubOverlayPart, VideoGeometry, ViewportSize};
use vl_core::{PresentationMode, RvError, RvResult, VideoPresenter};

/// Cross-platform presenter processing BGRA frames (crop, orientation, color grading,
/// optional paused backdrop blur, and `libass` monochrome glyph alpha compositing).
#[derive(Debug, Clone)]
pub struct EmbeddedFramePresenter {
    viewport: ViewportSize,
    geometry: VideoGeometry,
    color_adj: ColorAdjustments,
    blur_enabled: bool,
    blur_rects: Vec<BlurRect>,
    scratch: Vec<u8>,
}

impl EmbeddedFramePresenter {
    /// Creates an embedded presenter targeting `viewport`.
    pub fn new(viewport: ViewportSize) -> Self {
        Self {
            viewport,
            geometry: VideoGeometry::default(),
            color_adj: ColorAdjustments::default(),
            blur_enabled: false,
            blur_rects: Vec::new(),
            scratch: Vec::new(),
        }
    }

    /// Returns the active viewport geometry.
    pub fn viewport(&self) -> ViewportSize {
        self.viewport
    }

    /// Updates viewport dimensions and DPI scale.
    pub fn resize_viewport(&mut self, viewport: ViewportSize) {
        self.viewport = viewport;
    }

    /// Updates live aspect ratio, crop, rotation, flip, and zoom geometry.
    pub fn set_geometry(&mut self, geom: VideoGeometry) {
        self.geometry = geom;
    }

    /// Returns the active video geometry.
    pub fn geometry(&self) -> VideoGeometry {
        self.geometry
    }

    /// Updates live brightness, contrast, saturation, gamma, and hue.
    pub fn set_color_adjustments(&mut self, adj: ColorAdjustments) {
        self.color_adj = adj;
    }

    /// Updates the active rounded rectangles blurred by the paused backdrop pass.
    pub fn set_blur(&mut self, enabled: bool, rects: &[BlurRect]) {
        self.blur_enabled = enabled;
        self.blur_rects.clear();
        self.blur_rects.extend_from_slice(rects);
    }

    /// Computes exact post-`CropMode` and post-`rotation` (`90°`/`270°` swaps width & height)
    /// dimensions so `AssSubtitleEngine::set_frame_size` matches the final BGRA frame 1:1.
    pub fn output_dimensions(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let (cw, ch) = cropped_dimensions(src_w, src_h, self.geometry.crop);
        if self.geometry.rotation % 2 == 1 {
            (ch, cw)
        } else {
            (cw, ch)
        }
    }

    /// Applies crop, rotation/flip, color grading, optional full-frame pause blur, and
    /// `SubOverlayPart` alpha compositing in-place on a tightly-packed BGRA buffer.
    pub fn process_and_composite(
        &mut self,
        bgra: &mut Vec<u8>,
        width: &mut u32,
        height: &mut u32,
        subs: &[SubOverlayPart],
        sub_dim: f32,
    ) -> RvResult<()> {
        let src_w = *width;
        let src_h = *height;
        if src_w == 0 || src_h == 0 {
            return Err(RvError::InvalidOperation(
                "frame width and height must be positive".into(),
            ));
        }
        let expected_len = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| RvError::InvalidOperation("frame dimensions overflow".into()))?;
        if bgra.len() != expected_len {
            return Err(RvError::InvalidOperation(format!(
                "BGRA buffer length {} does not match {}x{}x4 ({})",
                bgra.len(),
                src_w,
                src_h,
                expected_len
            )));
        }

        // 1. Center-crop to requested ratio when tighter than source aspect.
        let (cw, ch) = cropped_dimensions(src_w, src_h, self.geometry.crop);
        if (cw, ch) != (src_w, src_h) {
            let x0 = (src_w - cw) / 2;
            let y0 = (src_h - ch) / 2;
            let row_bytes = (cw as usize) * 4;
            let src_stride = (src_w as usize) * 4;
            let x_off = (x0 as usize) * 4;
            let needed = row_bytes * (ch as usize);
            self.scratch.resize(needed, 0);
            for row in 0..(ch as usize) {
                let s_start = ((y0 as usize) + row) * src_stride + x_off;
                let d_start = row * row_bytes;
                self.scratch[d_start..d_start + row_bytes]
                    .copy_from_slice(&bgra[s_start..s_start + row_bytes]);
            }
            bgra.resize(needed, 0);
            bgra.copy_from_slice(&self.scratch[..needed]);
            *width = cw;
            *height = ch;
        }

        // 2. Orientation (0/90/180/270 deg clockwise + H/V flip).
        let rot = self.geometry.rotation % 4;
        let fh = self.geometry.flip_h;
        let fv = self.geometry.flip_v;
        if rot != 0 || fh || fv {
            let w = *width as usize;
            let h = *height as usize;
            let (out_w, out_h) = if rot % 2 == 1 { (h, w) } else { (w, h) };
            let needed = out_w * out_h * 4;
            self.scratch.resize(needed, 0);
            for dy in 0..out_h {
                for dx in 0..out_w {
                    let (ux, uy) = match rot {
                        1 => (dy, h - 1 - dx),
                        2 => (w - 1 - dx, h - 1 - dy),
                        3 => (w - 1 - dy, dx),
                        _ => (dx, dy),
                    };
                    let sx = if fh { w - 1 - ux } else { ux };
                    let sy = if fv { h - 1 - uy } else { uy };
                    let s_idx = (sy * w + sx) * 4;
                    let d_idx = (dy * out_w + dx) * 4;
                    self.scratch[d_idx..d_idx + 4].copy_from_slice(&bgra[s_idx..s_idx + 4]);
                }
            }
            bgra.resize(needed, 0);
            bgra.copy_from_slice(&self.scratch[..needed]);
            *width = out_w as u32;
            *height = out_h as u32;
        }

        // 3. Color grading (fast no-op when default).
        if self.color_adj != ColorAdjustments::default() {
            apply_color_adjustments(bgra, self.color_adj);
        }

        // 4. Optional paused-blur backdrop when a blur rect covers the video area.
        if let Some(alpha) = self.full_area_blur_alpha() {
            self.apply_backdrop_blur(bgra, *width, *height, alpha);
        }

        // 5. Subtitle compositing (SubOverlayPart straight RGBA over BGRA).
        composite_subtitles(bgra, *width, *height, subs, sub_dim);

        Ok(())
    }

    fn full_area_blur_alpha(&self) -> Option<f32> {
        if !self.blur_enabled || self.blur_rects.is_empty() {
            return None;
        }
        let vp_area = (f32::from(self.viewport.phys_width as u16).max(1.0)
            * f32::from(self.viewport.phys_height as u16).max(1.0))
        .max(self.viewport.phys_width as f32 * self.viewport.phys_height as f32)
        .max(1.0);
        let mut best: Option<f32> = None;
        for rect in &self.blur_rects {
            if !rect.alpha.is_finite() || !rect.w.is_finite() || !rect.h.is_finite() {
                continue;
            }
            if rect.alpha <= 0.02 || rect.w <= 0.0 || rect.h <= 0.0 {
                continue;
            }
            let rect_area = rect.w * rect.h;
            if rect_area >= vp_area * 0.70 {
                let a = rect.alpha.clamp(0.0, 1.0);
                best = Some(best.map_or(a, |prev| prev.max(a)));
            }
        }
        best
    }

    /// Fast downsampled box blur helper on a paused BGRA frame buffer.
    pub fn apply_backdrop_blur(&mut self, bgra: &mut [u8], width: u32, height: u32, strength: f32) {
        let w = width as usize;
        let h = height as usize;
        if w < 4 || h < 4 || bgra.len() != w * h * 4 {
            return;
        }
        let mix = finite_or(strength, 0.0).clamp(0.0, 1.0);
        if mix <= 0.01 {
            return;
        }

        let ds = 4_usize;
        let dw = (w / ds).max(2);
        let dh = (h / ds).max(2);
        let small_len = dw * dh * 4;
        self.scratch.resize(small_len * 2, 0);
        let (small_a, small_b) = self.scratch.split_at_mut(small_len);

        // Box downsample 4x4.
        for dy in 0..dh {
            let sy0 = (dy * h) / dh;
            let sy1 = (((dy + 1) * h) / dh).max(sy0 + 1).min(h);
            for dx in 0..dw {
                let sx0 = (dx * w) / dw;
                let sx1 = (((dx + 1) * w) / dw).max(sx0 + 1).min(w);
                let mut sb = 0_u32;
                let mut sg = 0_u32;
                let mut sr = 0_u32;
                let mut count = 0_u32;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let idx = (sy * w + sx) * 4;
                        sb += u32::from(bgra[idx]);
                        sg += u32::from(bgra[idx + 1]);
                        sr += u32::from(bgra[idx + 2]);
                        count += 1;
                    }
                }
                let out = (dy * dw + dx) * 4;
                let c = count.max(1);
                small_a[out] = (sb / c) as u8;
                small_a[out + 1] = (sg / c) as u8;
                small_a[out + 2] = (sr / c) as u8;
                small_a[out + 3] = 255;
            }
        }

        // Separable 3x3 box blur passes on the downsampled buffer.
        box_blur_pass(small_a, small_b, dw, dh, 2);
        box_blur_pass(small_b, small_a, dw, dh, 2);

        // Bilinear upsample + mix back into bgra.
        let inv_mix = 1.0 - mix;
        for y in 0..h {
            let fy = ((y as f32 + 0.5) * (dh as f32 / h as f32) - 0.5).clamp(0.0, (dh - 1) as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(dh - 1);
            let ty = fy - y0 as f32;
            for x in 0..w {
                let fx =
                    ((x as f32 + 0.5) * (dw as f32 / w as f32) - 0.5).clamp(0.0, (dw - 1) as f32);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(dw - 1);
                let tx = fx - x0 as f32;

                let i00 = (y0 * dw + x0) * 4;
                let i10 = (y0 * dw + x1) * 4;
                let i01 = (y1 * dw + x0) * 4;
                let i11 = (y1 * dw + x1) * 4;
                let dst = (y * w + x) * 4;

                for ch in 0..3 {
                    let top = f32::from(small_a[i00 + ch]) * (1.0 - tx)
                        + f32::from(small_a[i10 + ch]) * tx;
                    let bot = f32::from(small_a[i01 + ch]) * (1.0 - tx)
                        + f32::from(small_a[i11 + ch]) * tx;
                    let blurred = top * (1.0 - ty) + bot * ty;
                    let orig = f32::from(bgra[dst + ch]);
                    bgra[dst + ch] =
                        (orig * inv_mix + blurred * mix).round().clamp(0.0, 255.0) as u8;
                }
                bgra[dst + 3] = 255;
            }
        }
    }
}

impl VideoPresenter for EmbeddedFramePresenter {
    fn mode(&self) -> PresentationMode {
        PresentationMode::EmbeddedTexture
    }

    fn resize(&mut self, width: u32, height: u32, scale_factor: f32) -> RvResult<()> {
        let s = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let phys_w = width.max(1);
        let phys_h = height.max(1);
        self.viewport = ViewportSize {
            phys_width: phys_w,
            phys_height: phys_h,
            logical_width: (phys_w as f32 / s).round().max(1.0) as u32,
            logical_height: (phys_h as f32 / s).round().max(1.0) as u32,
            scale_factor: s,
        };
        Ok(())
    }

    fn supports_hdr_passthrough(&self) -> bool {
        false
    }

    fn present(&mut self) -> RvResult<()> {
        Ok(())
    }
}

fn crop_ratio(crop: CropMode) -> Option<f64> {
    match crop {
        CropMode::None => None,
        CropMode::Ratio16x9 => Some(16.0 / 9.0),
        CropMode::Ratio4x3 => Some(4.0 / 3.0),
        CropMode::Ratio21x9 => Some(21.0 / 9.0),
        CropMode::Ratio1x1 => Some(1.0),
        CropMode::Ratio235 => Some(2.35),
    }
}

fn cropped_dimensions(src_w: u32, src_h: u32, crop: CropMode) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (src_w, src_h);
    }
    let Some(target) = crop_ratio(crop) else {
        return (src_w, src_h);
    };
    let src_aspect = f64::from(src_w) / f64::from(src_h);
    if (src_aspect - target).abs() < 1e-4 {
        return (src_w, src_h);
    }
    if src_aspect > target {
        let cw = ((f64::from(src_h) * target).round() as u32).clamp(1, src_w);
        (cw, src_h)
    } else {
        let ch = ((f64::from(src_w) / target).round() as u32).clamp(1, src_h);
        (src_w, ch)
    }
}

#[inline]
fn finite_or(val: f32, default: f32) -> f32 {
    if val.is_finite() { val } else { default }
}

fn apply_color_adjustments(bgra: &mut [u8], adj: ColorAdjustments) {
    let brightness = finite_or(adj.brightness, 0.0).clamp(-1.0, 1.0);
    let contrast = finite_or(adj.contrast, 1.0).clamp(0.0, 4.0);
    let gamma = finite_or(adj.gamma, 1.0).clamp(0.1, 10.0);
    let saturation = finite_or(adj.saturation, 1.0).clamp(0.0, 4.0);
    let hue = finite_or(adj.hue, 0.0);

    let mut lut = [0_u8; 256];
    let inv_gamma = 1.0 / gamma;
    for (i, slot) in lut.iter_mut().enumerate() {
        let norm = i as f32 / 255.0;
        let bc = ((norm - 0.5) * contrast + 0.5 + brightness).clamp(0.0, 1.0);
        let g = if (gamma - 1.0).abs() > 1e-4 {
            bc.powf(inv_gamma)
        } else {
            bc
        };
        *slot = (g * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    let need_chroma = (saturation - 1.0).abs() > 1e-4 || hue.abs() > 1e-4;
    if !need_chroma {
        for px in bgra.as_chunks_mut::<4>().0 {
            px[0] = lut[usize::from(px[0])];
            px[1] = lut[usize::from(px[1])];
            px[2] = lut[usize::from(px[2])];
        }
        return;
    }

    let (sin_h, cos_h) = hue.sin_cos();
    for px in bgra.as_chunks_mut::<4>().0 {
        let b = f32::from(lut[usize::from(px[0])]);
        let g = f32::from(lut[usize::from(px[1])]);
        let r = f32::from(lut[usize::from(px[2])]);

        // Rec.709 luminance + rotated/scaled chroma.
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let cb = b - y;
        let cr = r - y;

        let cb_rot = (cb * cos_h - cr * sin_h) * saturation;
        let cr_rot = (cb * sin_h + cr * cos_h) * saturation;

        let r_out = y + cr_rot;
        let b_out = y + cb_rot;
        let g_out = (y - 0.2126 * r_out - 0.0722 * b_out) / 0.7152;

        px[0] = b_out.round().clamp(0.0, 255.0) as u8;
        px[1] = g_out.round().clamp(0.0, 255.0) as u8;
        px[2] = r_out.round().clamp(0.0, 255.0) as u8;
    }
}

fn box_blur_pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: isize) {
    for y in 0..h {
        for x in 0..w {
            let mut sb = 0_u32;
            let mut sg = 0_u32;
            let mut sr = 0_u32;
            let mut cnt = 0_u32;
            for ky in -radius..=radius {
                let sy = (y as isize + ky).clamp(0, (h - 1) as isize) as usize;
                for kx in -radius..=radius {
                    let sx = (x as isize + kx).clamp(0, (w - 1) as isize) as usize;
                    let idx = (sy * w + sx) * 4;
                    sb += u32::from(src[idx]);
                    sg += u32::from(src[idx + 1]);
                    sr += u32::from(src[idx + 2]);
                    cnt += 1;
                }
            }
            let out = (y * w + x) * 4;
            dst[out] = (sb / cnt) as u8;
            dst[out + 1] = (sg / cnt) as u8;
            dst[out + 2] = (sr / cnt) as u8;
            dst[out + 3] = 255;
        }
    }
}

#[allow(unsafe_code)]
fn composite_subtitles(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    subs: &[SubOverlayPart],
    sub_dim: f32,
) {
    if subs.is_empty() || width == 0 || height == 0 {
        return;
    }
    let dim = if sub_dim.is_finite() && sub_dim > 0.0 && sub_dim <= 1.0 {
        sub_dim
    } else {
        1.0
    };
    let fw = width as i32;
    let fh = height as i32;
    let stride = width as usize;

    for part in subs {
        if part.w <= 0 || part.h <= 0 || part.alpha.is_null() {
            continue;
        }
        let x_start = part.dst_x.max(0);
        let y_start = part.dst_y.max(0);
        let x_end = part.dst_x.saturating_add(part.w).min(fw);
        let y_end = part.dst_y.saturating_add(part.h).min(fh);
        if x_start >= x_end || y_start >= y_end {
            continue;
        }

        let color_a = finite_or(part.color[3], 0.0).clamp(0.0, 1.0);
        if color_a <= 0.0 {
            continue;
        }
        let fg_r = finite_or(part.color[0], 0.0).clamp(0.0, 1.0) * dim * 255.0;
        let fg_g = finite_or(part.color[1], 0.0).clamp(0.0, 1.0) * dim * 255.0;
        let fg_b = finite_or(part.color[2], 0.0).clamp(0.0, 1.0) * dim * 255.0;
        let part_w = part.w as usize;

        for py in y_start..y_end {
            let sy = (py - part.dst_y) as usize;
            let row_base = (py as usize) * stride;
            let alpha_row = sy * part_w;
            for px in x_start..x_end {
                let sx = (px - part.dst_x) as usize;
                let a_byte = unsafe { *part.alpha.add(alpha_row + sx) };
                if a_byte == 0 {
                    continue;
                }
                let cov = (f32::from(a_byte) / 255.0) * color_a;
                let inv = 1.0 - cov;
                let dst_idx = (row_base + px as usize) * 4;
                bgra[dst_idx] = (fg_b * cov + f32::from(bgra[dst_idx]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                bgra[dst_idx + 1] = (fg_g * cov + f32::from(bgra[dst_idx + 1]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                bgra[dst_idx + 2] = (fg_r * cov + f32::from(bgra[dst_idx + 2]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                bgra[dst_idx + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_bgra(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            buf.extend_from_slice(&px);
        }
        buf
    }

    #[test]
    fn presenter_trait_reports_embedded_texture_and_resizes() {
        let vp = ViewportSize::from_logical(1280.0, 720.0, 1.0);
        let mut p = EmbeddedFramePresenter::new(vp);
        assert_eq!(p.mode(), PresentationMode::EmbeddedTexture);
        assert!(!p.supports_hdr_passthrough());
        p.resize(1920, 1080, 1.5).unwrap();
        assert_eq!(p.viewport().phys_width, 1920);
        assert_eq!(p.viewport().phys_height, 1080);
        assert_eq!(p.viewport().logical_width, 1280);
        assert_eq!(p.viewport().logical_height, 720);
        p.present().unwrap();
    }

    #[test]
    fn output_dimensions_tracks_crop_and_rotation() {
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(1280.0, 720.0, 1.0));
        assert_eq!(p.output_dimensions(1920, 1080), (1920, 1080));

        p.set_geometry(VideoGeometry {
            crop: CropMode::Ratio4x3,
            rotation: 1,
            ..Default::default()
        });
        assert_eq!(p.output_dimensions(1920, 1080), (1080, 1440));
    }

    #[test]
    fn crop_rotates_and_flips_pixels_accurately() {
        // 4x2 image with distinct quadrants:
        // row 0: [R, R, G, G]
        // row 1: [B, B, W, W]
        let red = [0, 0, 255, 255];
        let green = [0, 255, 0, 255];
        let blue = [255, 0, 0, 255];
        let white = [255, 255, 255, 255];
        let mut buf = Vec::new();
        buf.extend_from_slice(&red);
        buf.extend_from_slice(&red);
        buf.extend_from_slice(&green);
        buf.extend_from_slice(&green);
        buf.extend_from_slice(&blue);
        buf.extend_from_slice(&blue);
        buf.extend_from_slice(&white);
        buf.extend_from_slice(&white);

        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(4.0, 2.0, 1.0));
        // Crop 4x2 -> 1:1 gives 2x2 center ([R, G] / [B, W]), then rotate 90° CW gives ([B, R] / [W, G]).
        p.set_geometry(VideoGeometry {
            crop: CropMode::Ratio1x1,
            rotation: 1,
            ..Default::default()
        });
        let mut w = 4;
        let mut h = 2;
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(p.output_dimensions(4, 2), (2, 2));
        assert_eq!(&buf[0..4], &blue);
        assert_eq!(&buf[4..8], &red);
        assert_eq!(&buf[8..12], &white);
        assert_eq!(&buf[12..16], &green);

        // Horizontal flip swaps left & right columns.
        p.set_geometry(VideoGeometry {
            flip_h: true,
            ..Default::default()
        });
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!(&buf[0..4], &red);
        assert_eq!(&buf[4..8], &blue);
        assert_eq!(&buf[8..12], &green);
        assert_eq!(&buf[12..16], &white);
    }

    #[test]
    fn color_adjustments_modify_pixels_and_default_is_noop() {
        let orig = make_solid_bgra(4, 4, [100, 100, 100, 255]);
        let mut buf = orig.clone();
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(4.0, 4.0, 1.0));
        let mut w = 4;
        let mut h = 4;
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!(buf, orig);

        p.set_color_adjustments(ColorAdjustments {
            brightness: 0.25,
            contrast: 1.2,
            saturation: 1.0,
            gamma: 1.0,
            hue: 0.0,
        });
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert!(buf[0] > 150 && buf[1] > 150 && buf[2] > 150);
    }

    #[test]
    fn subtitle_alpha_compositing_handles_bgra_dim_and_clipping() {
        let mut buf = make_solid_bgra(6, 4, [20, 40, 60, 255]);
        // Reddish glyph [r=1.0, g=0.0, b=0.0, a=0.5] placed partially out-of-bounds at (-1, 1), 3x2.
        let alpha = [255_u8, 255, 0, 255, 128, 255];
        let part = SubOverlayPart {
            dst_x: -1,
            dst_y: 1,
            w: 3,
            h: 2,
            color: [1.0, 0.0, 0.0, 0.5],
            alpha: alpha.as_ptr(),
        };
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(6.0, 4.0, 1.0));
        let mut w = 6;
        let mut h = 4;
        p.process_and_composite(&mut buf, &mut w, &mut h, &[part], 0.8)
            .unwrap();

        // Pixel (0, 0) untouched.
        assert_eq!(&buf[0..4], &[20, 40, 60, 255]);
        // Pixel (0, 1) corresponds to alpha[0 * 3 + 1] = 255 -> cov = 0.5, fg_r = 204.0.
        // Expected B=10, G=20, R=round(204*0.5 + 60*0.5)=132.
        let idx_01 = 6 * 4;
        assert_eq!(buf[idx_01], 10);
        assert_eq!(buf[idx_01 + 1], 20);
        assert_eq!(buf[idx_01 + 2], 132);
        assert_eq!(buf[idx_01 + 3], 255);

        // Pixel (1, 1) corresponds to alpha[0 * 3 + 2] = 0 -> untouched.
        let idx_11 = (6 + 1) * 4;
        assert_eq!(&buf[idx_11..idx_11 + 4], &[20, 40, 60, 255]);
    }

    #[test]
    fn odd_and_tiny_frames_match_output_dimensions_across_all_crops_and_rotations() {
        let crops = [
            CropMode::None,
            CropMode::Ratio16x9,
            CropMode::Ratio4x3,
            CropMode::Ratio21x9,
            CropMode::Ratio1x1,
            CropMode::Ratio235,
        ];
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(64.0, 64.0, 1.0));
        for &(src_w, src_h) in &[(1, 1), (2, 2), (5, 3), (7, 13), (17, 13), (16, 9), (9, 16)] {
            for &crop in &crops {
                for rot in [0_u8, 1, 2, 3, 5] {
                    p.set_geometry(VideoGeometry {
                        crop,
                        rotation: rot,
                        flip_h: rot % 2 == 1,
                        flip_v: rot >= 2,
                        ..Default::default()
                    });
                    let (exp_w, exp_h) = p.output_dimensions(src_w, src_h);
                    let mut buf = make_solid_bgra(src_w, src_h, [10, 20, 30, 255]);
                    let mut w = src_w;
                    let mut h = src_h;
                    p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
                        .unwrap();
                    assert_eq!(
                        (w, h),
                        (exp_w, exp_h),
                        "mismatch for src=({src_w},{src_h}) crop={crop:?} rot={rot}"
                    );
                    assert_eq!(buf.len(), (w * h * 4) as usize);
                }
            }
        }
    }

    #[test]
    fn rotation_180_270_and_flips_preserve_exact_pixel_coordinates() {
        // Asymmetric 3x2 frame:
        // (0,0)=A (1,0)=B (2,0)=C
        // (0,1)=D (1,1)=E (2,1)=F
        let px = |id: u8| [id, id + 10, id + 20, 255];
        let (a, b, c, d, e, f) = (px(1), px(2), px(3), px(4), px(5), px(6));
        let orig = [a, b, c, d, e, f].concat();

        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(3.0, 2.0, 1.0));

        // 180 deg CW: [F, E, D / C, B, A]
        p.set_geometry(VideoGeometry {
            rotation: 2,
            ..Default::default()
        });
        let (mut w, mut h, mut buf) = (3, 2, orig.clone());
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(buf, [f, e, d, c, b, a].concat());

        // 270 deg CW: 2x3 -> [C, F / B, E / A, D]
        p.set_geometry(VideoGeometry {
            rotation: 3,
            ..Default::default()
        });
        let (mut w, mut h, mut buf) = (3, 2, orig.clone());
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!((w, h), (2, 3));
        assert_eq!(buf, [c, f, b, e, a, d].concat());

        // 90 deg CW + flip_v (vertical flip in source space, then 90 deg CW):
        // flipped source: [D, E, F / A, B, C] -> 90 CW: [A, D / B, E / C, F]
        p.set_geometry(VideoGeometry {
            rotation: 1,
            flip_v: true,
            ..Default::default()
        });
        let (mut w, mut h, mut buf) = (3, 2, orig);
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!((w, h), (2, 3));
        assert_eq!(buf, [a, d, b, e, c, f].concat());
    }

    #[test]
    fn subtitle_edge_cases_offscreen_zero_alpha_and_sub_dim_clamping() {
        let orig = make_solid_bgra(4, 4, [50, 60, 70, 255]);
        let alpha_full = [255_u8; 4];
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(4.0, 4.0, 1.0));

        // Completely offscreen, zero alpha, zero size, and null alpha pointer must be no-ops.
        let noop_parts = [
            SubOverlayPart {
                dst_x: -4,
                dst_y: 0,
                w: 2,
                h: 2,
                color: [1.0, 1.0, 1.0, 1.0],
                alpha: alpha_full.as_ptr(),
            },
            SubOverlayPart {
                dst_x: 4,
                dst_y: 4,
                w: 2,
                h: 2,
                color: [1.0, 1.0, 1.0, 1.0],
                alpha: alpha_full.as_ptr(),
            },
            SubOverlayPart {
                dst_x: 0,
                dst_y: 0,
                w: 2,
                h: 2,
                color: [1.0, 1.0, 1.0, 0.0],
                alpha: alpha_full.as_ptr(),
            },
            SubOverlayPart {
                dst_x: 0,
                dst_y: 0,
                w: 0,
                h: 2,
                color: [1.0, 1.0, 1.0, 1.0],
                alpha: std::ptr::null(),
            },
        ];
        let mut buf = orig.clone();
        let (mut w, mut h) = (4, 4);
        p.process_and_composite(&mut buf, &mut w, &mut h, &noop_parts, 1.0)
            .unwrap();
        assert_eq!(buf, orig);

        // Out-of-range sub_dim (0.0, -1.0, 2.0, NaN) falls back to 1.0; partial bottom-right clips cleanly.
        for bad_dim in [0.0_f32, -1.0, 2.0, f32::NAN] {
            let mut b = make_solid_bgra(4, 4, [0, 0, 0, 255]);
            let part = SubOverlayPart {
                dst_x: 3,
                dst_y: 3,
                w: 2,
                h: 2,
                color: [0.0, 1.0, 0.0, 1.0], // pure green in RGBA
                alpha: alpha_full.as_ptr(),
            };
            p.process_and_composite(&mut b, &mut w, &mut h, &[part], bad_dim)
                .unwrap();
            let last_px = &b[(3 * 4 + 3) * 4..];
            assert_eq!(last_px, &[0, 255, 0, 255]);
        }
    }

    #[test]
    fn color_adjustments_extremes_and_backdrop_blur_and_error_contracts() {
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(8.0, 8.0, 1.0));

        // Zero dimensions & buffer length mismatch must return Err.
        let mut empty = Vec::new();
        let (mut zw, mut zh) = (0, 4);
        assert!(
            p.process_and_composite(&mut empty, &mut zw, &mut zh, &[], 1.0)
                .is_err()
        );
        let mut wrong = vec![0_u8; 12];
        let (mut ww, mut wh) = (2, 2);
        assert!(
            p.process_and_composite(&mut wrong, &mut ww, &mut wh, &[], 1.0)
                .is_err()
        );

        // Desaturation (saturation = 0.0) produces neutral gray (B == G == R).
        p.set_color_adjustments(ColorAdjustments {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 0.0,
            gamma: 1.0,
            hue: 0.0,
        });
        let mut buf = make_solid_bgra(2, 2, [20, 100, 220, 255]);
        let (mut w, mut h) = (2, 2);
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!(buf[0], buf[1]);
        assert_eq!(buf[1], buf[2]);

        // Extreme brightness clamps cleanly to [0, 255].
        p.set_color_adjustments(ColorAdjustments {
            brightness: 10.0,
            contrast: 10.0,
            saturation: 10.0,
            gamma: 0.01,
            hue: std::f32::consts::PI,
        });
        p.process_and_composite(&mut buf, &mut w, &mut h, &[], 1.0)
            .unwrap();
        assert_eq!(&buf[0..4], &[255, 255, 255, 255]);

        // Backdrop blur: < 4x4 is safe no-op; >= 4x4 with full-area rect blurs checker pattern.
        let mut tiny = make_solid_bgra(3, 3, [10, 20, 30, 255]);
        p.apply_backdrop_blur(&mut tiny, 3, 3, 1.0);
        assert_eq!(&tiny[0..4], &[10, 20, 30, 255]);

        p.set_color_adjustments(ColorAdjustments::default());
        p.set_blur(
            true,
            &[BlurRect {
                x: 0.0,
                y: 0.0,
                w: 8.0,
                h: 8.0,
                radius: 0.0,
                alpha: 1.0,
            }],
        );
        let mut checker = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8 {
            for x in 0..8 {
                let v = if (x + y) % 2 == 0 { 0_u8 } else { 255_u8 };
                checker.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (mut cw, mut ch) = (8, 8);
        p.process_and_composite(&mut checker, &mut cw, &mut ch, &[], 1.0)
            .unwrap();
        assert!(checker[0] > 60 && checker[0] < 200);
    }

    #[test]
    fn nan_parameters_fall_back_safely_without_corrupting_pixels() {
        let orig = make_solid_bgra(4, 4, [80, 120, 160, 255]);
        let mut p = EmbeddedFramePresenter::new(ViewportSize::from_logical(4.0, 4.0, 1.0));
        p.set_color_adjustments(ColorAdjustments {
            brightness: f32::NAN,
            contrast: f32::NAN,
            saturation: f32::NAN,
            gamma: f32::NAN,
            hue: f32::NAN,
        });
        p.set_blur(
            true,
            &[BlurRect {
                x: 0.0,
                y: 0.0,
                w: 4.0,
                h: 4.0,
                radius: 0.0,
                alpha: f32::NAN,
            }],
        );
        let alpha = [255_u8; 4];
        let nan_sub = SubOverlayPart {
            dst_x: 0,
            dst_y: 0,
            w: 2,
            h: 2,
            color: [1.0, 1.0, 1.0, f32::NAN],
            alpha: alpha.as_ptr(),
        };
        let mut buf = orig.clone();
        let (mut w, mut h) = (4, 4);
        p.process_and_composite(&mut buf, &mut w, &mut h, &[nan_sub], 1.0)
            .unwrap();
        assert_eq!(buf, orig);

        p.apply_backdrop_blur(&mut buf, 4, 4, f32::NAN);
        assert_eq!(buf, orig);
    }
}
