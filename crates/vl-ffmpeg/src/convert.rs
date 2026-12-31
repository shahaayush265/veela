//! Hardware-independent `libswscale` pixel-format & scaling converter producing tightly-packed
//! BGRA frames for embedded GPU texture presenters (e.g., Windows Direct3D 11 / GPUI `RenderImage`).

use crate::engine::RawVideoFrame;
use ffmpeg_sys_next::{
    AVColorRange, AVColorSpace, AVFrame, AVPixelFormat, SWS_CS_BT2020, SWS_CS_DEFAULT, SWS_CS_FCC,
    SWS_CS_ITU601, SWS_CS_ITU709, SWS_CS_SMPTE240M, SwsContext, SwsFlags, sws_freeContext,
    sws_getCachedContext, sws_getCoefficients, sws_scale, sws_setColorspaceDetails,
};
use std::ffi::c_int;
use std::ptr;

/// FFmpeg `AV_INPUT_BUFFER_PADDING_SIZE` (64 bytes) preventing `libswscale` x86_64 SIMD
/// `yuv2rgb` tail over-writes on small or non-16-aligned widths from corrupting heap metadata.
const SWS_SIMD_TAIL_PADDING: usize = 64;

/// Stateful `libswscale` converter caching the `SwsContext` across identically sized frames.
pub struct VideoFrameConverter {
    sws_ctx: *mut SwsContext,
    last_cs_key: Option<(
        AVColorSpace,
        AVColorRange,
        c_int,
        c_int,
        AVPixelFormat,
        u32,
        u32,
    )>,
}

#[allow(unsafe_code)]
unsafe impl Send for VideoFrameConverter {}

impl std::fmt::Debug for VideoFrameConverter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFrameConverter")
            .field("active", &(!self.sws_ctx.is_null()))
            .finish()
    }
}

impl Default for VideoFrameConverter {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoFrameConverter {
    /// Creates an uninitialized converter (context is allocated lazily on the first frame).
    pub fn new() -> Self {
        Self {
            sws_ctx: ptr::null_mut(),
            last_cs_key: None,
        }
    }

    /// Converts a CPU-readable `RawVideoFrame` into tightly-packed BGRA (`stride = dst_w * 4`),
    /// clamping to `(max_w, max_h)` while preserving aspect ratio and never upscaling.
    ///
    /// Returns `None` for null frames, zero-dimension frames, hardware-backed frames
    /// (`hw_frames_ctx != null`), or missing plane 0.
    #[allow(unsafe_code)]
    pub fn convert_to_bgra(
        &mut self,
        frame: &RawVideoFrame,
        max_w: u32,
        max_h: u32,
        out_bgra: &mut Vec<u8>,
    ) -> Option<(u32, u32)> {
        let avframe_ptr = frame.as_raw_ptr().cast::<AVFrame>();
        if avframe_ptr.is_null() {
            return None;
        }
        let avframe = unsafe { &*avframe_ptr };

        if avframe.width <= 0 || avframe.height <= 0 {
            return None;
        }
        if !avframe.hw_frames_ctx.is_null() {
            return None;
        }
        if avframe.data[0].is_null() || avframe.linesize[0] <= 0 {
            return None;
        }

        let src_fmt = unsafe { std::mem::transmute::<c_int, AVPixelFormat>(avframe.format) };
        if src_fmt == AVPixelFormat::AV_PIX_FMT_NONE {
            return None;
        }

        let src_w = avframe.width as u32;
        let src_h = avframe.height as u32;
        let (dst_w, dst_h) = compute_target_dims(src_w, src_h, max_w, max_h);

        let prev_ctx = self.sws_ctx;
        let ctx = unsafe {
            sws_getCachedContext(
                self.sws_ctx,
                avframe.width,
                avframe.height,
                src_fmt,
                dst_w as c_int,
                dst_h as c_int,
                AVPixelFormat::AV_PIX_FMT_BGRA,
                SwsFlags::SWS_BILINEAR as c_int,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if ctx.is_null() {
            self.sws_ctx = ptr::null_mut();
            self.last_cs_key = None;
            return None;
        }
        self.sws_ctx = ctx;

        let cs_key = (
            avframe.colorspace,
            avframe.color_range,
            avframe.width,
            avframe.height,
            src_fmt,
            dst_w,
            dst_h,
        );
        if ctx != prev_ctx || self.last_cs_key != Some(cs_key) {
            self.last_cs_key = Some(cs_key);
            let cs = select_sws_colorspace(avframe.colorspace, src_w, src_h);
            let src_range = select_src_range(avframe.color_range, src_fmt);
            let inv_table = unsafe { sws_getCoefficients(cs) };
            let table = unsafe { sws_getCoefficients(SWS_CS_DEFAULT) };
            if !inv_table.is_null() && !table.is_null() {
                unsafe {
                    sws_setColorspaceDetails(
                        ctx,
                        inv_table,
                        src_range,
                        table,
                        1,       // full-range BGRA output
                        0,       // brightness (0 = neutral)
                        1 << 16, // contrast (1.0 in 16.16 fixed point)
                        1 << 16, // saturation (1.0 in 16.16 fixed point)
                    );
                }
            }
        }

        let dst_stride = (dst_w as usize).checked_mul(4)?;
        let needed_bytes = dst_stride.checked_mul(dst_h as usize)?;
        let padded_bytes = needed_bytes.checked_add(SWS_SIMD_TAIL_PADDING)?;
        out_bgra.resize(padded_bytes, 0);

        let dst_ptrs: [*mut u8; 4] = [
            out_bgra.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ];
        let dst_linesizes: [c_int; 4] = [dst_stride as c_int, 0, 0, 0];

        let scaled_h = unsafe {
            sws_scale(
                ctx,
                avframe.data.as_ptr().cast(),
                avframe.linesize.as_ptr(),
                0,
                avframe.height,
                dst_ptrs.as_ptr(),
                dst_linesizes.as_ptr(),
            )
        };
        out_bgra.truncate(needed_bytes);
        if scaled_h <= 0 {
            return None;
        }

        Some((dst_w, dst_h))
    }
}

impl Drop for VideoFrameConverter {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.sws_ctx.is_null() {
            unsafe {
                sws_freeContext(self.sws_ctx);
            }
            self.sws_ctx = ptr::null_mut();
        }
    }
}

fn compute_target_dims(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let cap_w = max_w.clamp(1, 3840);
    let cap_h = max_h.clamp(1, 2160);
    let bound_w = src_w.min(cap_w);
    let bound_h = src_h.min(cap_h);

    if bound_w == src_w && bound_h == src_h {
        return (src_w, src_h);
    }

    let scale = (bound_w as f64 / src_w as f64)
        .min(bound_h as f64 / src_h as f64)
        .min(1.0);
    let mut dst_w = ((src_w as f64 * scale).round() as u32).max(1);
    let mut dst_h = ((src_h as f64 * scale).round() as u32).max(1);

    if src_w >= 2 && cap_w >= 2 {
        dst_w = (dst_w & !1).max(2).min(cap_w);
    }
    if src_h >= 2 && cap_h >= 2 {
        dst_h = (dst_h & !1).max(2).min(cap_h);
    }

    (dst_w, dst_h)
}

fn select_sws_colorspace(cs: AVColorSpace, src_w: u32, src_h: u32) -> c_int {
    match cs {
        AVColorSpace::AVCOL_SPC_BT709 => SWS_CS_ITU709,
        AVColorSpace::AVCOL_SPC_BT2020_NCL | AVColorSpace::AVCOL_SPC_BT2020_CL => SWS_CS_BT2020,
        AVColorSpace::AVCOL_SPC_BT470BG | AVColorSpace::AVCOL_SPC_SMPTE170M => SWS_CS_ITU601,
        AVColorSpace::AVCOL_SPC_FCC => SWS_CS_FCC,
        AVColorSpace::AVCOL_SPC_SMPTE240M => SWS_CS_SMPTE240M,
        _ => {
            if src_h >= 720 || src_w >= 1280 {
                SWS_CS_ITU709
            } else {
                SWS_CS_ITU601
            }
        }
    }
}

fn select_src_range(range: AVColorRange, fmt: AVPixelFormat) -> c_int {
    match range {
        AVColorRange::AVCOL_RANGE_JPEG => 1,
        AVColorRange::AVCOL_RANGE_MPEG => 0,
        _ => {
            if matches!(
                fmt,
                AVPixelFormat::AV_PIX_FMT_YUVJ420P
                    | AVPixelFormat::AV_PIX_FMT_YUVJ422P
                    | AVPixelFormat::AV_PIX_FMT_YUVJ444P
                    | AVPixelFormat::AV_PIX_FMT_YUVJ440P
            ) {
                1
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_sys_next::{av_frame_alloc, av_frame_get_buffer};
    use vl_core::SeekEpoch;

    #[allow(unsafe_code)]
    fn make_synthetic_yuv420_frame(w: i32, h: i32, y: u8, u: u8, v: u8) -> RawVideoFrame {
        unsafe {
            let avf = av_frame_alloc();
            assert!(!avf.is_null());
            (*avf).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*avf).width = w;
            (*avf).height = h;
            (*avf).colorspace = AVColorSpace::AVCOL_SPC_BT709;
            (*avf).color_range = AVColorRange::AVCOL_RANGE_MPEG;
            let rc = av_frame_get_buffer(avf, 32);
            assert_eq!(rc, 0, "av_frame_get_buffer failed");

            let y_stride = (*avf).linesize[0] as usize;
            let u_stride = (*avf).linesize[1] as usize;
            let v_stride = (*avf).linesize[2] as usize;

            for row in 0..h as usize {
                std::ptr::write_bytes((*avf).data[0].add(row * y_stride), y, w as usize);
            }
            for row in 0..(h as usize / 2) {
                std::ptr::write_bytes((*avf).data[1].add(row * u_stride), u, w as usize / 2);
                std::ptr::write_bytes((*avf).data[2].add(row * v_stride), v, w as usize / 2);
            }
            RawVideoFrame::from_owned_raw_ptr(avf, 1_000_000, SeekEpoch(1), w as u32, h as u32)
        }
    }

    #[test]
    fn converts_yuv420p_to_bgra_and_downscales_preserving_aspect() {
        // Pure neutral white in MPEG limited range: Y=235, U=128, V=128 -> BGRA ~(255,255,255,255).
        let frame = make_synthetic_yuv420_frame(640, 360, 235, 128, 128);
        let cloned = frame.try_clone().expect("try_clone should succeed");
        let mut conv = VideoFrameConverter::new();
        let mut bgra = Vec::new();

        // Full size (never upscales when max > src).
        let dims = conv
            .convert_to_bgra(&cloned, 1920, 1080, &mut bgra)
            .expect("conversion should succeed");
        assert_eq!(dims, (640, 360));
        assert_eq!(bgra.len(), 640 * 360 * 4);
        assert!(bgra[0] > 240 && bgra[1] > 240 && bgra[2] > 240);
        assert_eq!(bgra[3], 255);

        // Downscale preserving 16:9 aspect ratio with even dimensions.
        let scaled = conv
            .convert_to_bgra(&frame, 320, 320, &mut bgra)
            .expect("downscale should succeed");
        assert_eq!(scaled, (320, 180));
        assert_eq!(bgra.len(), 320 * 180 * 4);
        assert!(bgra[0] > 240 && bgra[1] > 240 && bgra[2] > 240);
        assert_eq!(bgra[3], 255);
    }

    #[allow(unsafe_code)]
    #[test]
    fn rejects_null_zero_dim_hw_and_missing_plane_frames() {
        let mut conv = VideoFrameConverter::new();
        let mut bgra = Vec::new();

        // Null frame pointer.
        let null_frame =
            unsafe { RawVideoFrame::from_owned_raw_ptr(ptr::null_mut(), 0, SeekEpoch(1), 0, 0) };
        assert!(null_frame.try_clone().is_err());
        assert_eq!(conv.convert_to_bgra(&null_frame, 640, 360, &mut bgra), None);

        // Zero-dimension AVFrame.
        unsafe {
            let avf = av_frame_alloc();
            assert!(!avf.is_null());
            (*avf).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*avf).width = 0;
            (*avf).height = 360;
            let zero_w = RawVideoFrame::from_owned_raw_ptr(avf, 0, SeekEpoch(1), 0, 360);
            assert_eq!(conv.convert_to_bgra(&zero_w, 640, 360, &mut bgra), None);
        }

        // Missing plane 0 / non-positive linesize.
        unsafe {
            let avf = av_frame_alloc();
            assert!(!avf.is_null());
            (*avf).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*avf).width = 64;
            (*avf).height = 64;
            let no_plane = RawVideoFrame::from_owned_raw_ptr(avf, 0, SeekEpoch(1), 64, 64);
            assert_eq!(conv.convert_to_bgra(&no_plane, 640, 360, &mut bgra), None);
        }

        // Non-null hw_frames_ctx must be rejected.
        unsafe {
            let avf = av_frame_alloc();
            assert!(!avf.is_null());
            (*avf).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*avf).width = 64;
            (*avf).height = 64;
            assert_eq!(av_frame_get_buffer(avf, 32), 0);
            let mut dummy_hw = 1_u8;
            (*avf).hw_frames_ctx = (&mut dummy_hw as *mut u8).cast();
            let hw_frame = RawVideoFrame::from_owned_raw_ptr(avf, 0, SeekEpoch(1), 64, 64);
            let res = conv.convert_to_bgra(&hw_frame, 640, 360, &mut bgra);
            // Clear fake pointer before Drop calls av_frame_free -> av_buffer_unref.
            (*hw_frame.as_raw_ptr().cast_mut().cast::<AVFrame>()).hw_frames_ctx = ptr::null_mut();
            assert_eq!(res, None);
        }
    }

    #[test]
    fn try_clone_keeps_plane_buffers_alive_after_original_drops() {
        let frame = make_synthetic_yuv420_frame(64, 64, 235, 128, 128);
        let cloned = frame.try_clone().expect("try_clone should succeed");
        drop(frame);

        let mut conv = VideoFrameConverter::new();
        let mut bgra = Vec::new();
        let dims = conv
            .convert_to_bgra(&cloned, 128, 128, &mut bgra)
            .expect("cloned frame should convert after original is dropped");
        assert_eq!(dims, (64, 64));
        assert_eq!(bgra.len(), 64 * 64 * 4);
        assert!(bgra[0] > 240 && bgra[1] > 240 && bgra[2] > 240);
    }

    #[test]
    fn sequential_conversions_across_varying_dims_and_formats_and_small_bounds() {
        let mut conv = VideoFrameConverter::new();
        let mut bgra = Vec::new();

        // Tiny max_w/max_h (including 0 -> clamped to 1).
        let hd = make_synthetic_yuv420_frame(64, 36, 16, 128, 128);
        assert_eq!(conv.convert_to_bgra(&hd, 0, 0, &mut bgra), Some((1, 1)));
        assert_eq!(bgra.len(), 4);
        assert_eq!(conv.convert_to_bgra(&hd, 2, 1, &mut bgra), Some((2, 1)));
        assert_eq!(bgra.len(), 8);

        // Odd frame dimensions.
        let odd = make_synthetic_yuv420_frame(17, 13, 235, 128, 128);
        assert_eq!(
            conv.convert_to_bgra(&odd, 100, 100, &mut bgra),
            Some((17, 13))
        );
        assert_eq!(bgra.len(), 17 * 13 * 4);

        // Sequential resize and back again.
        assert_eq!(conv.convert_to_bgra(&hd, 32, 32, &mut bgra), Some((32, 18)));
        assert_eq!(conv.convert_to_bgra(&hd, 64, 36, &mut bgra), Some((64, 36)));

        // 1x1 frame.
        let one = make_synthetic_yuv420_frame(1, 1, 235, 128, 128);
        assert_eq!(conv.convert_to_bgra(&one, 64, 64, &mut bgra), Some((1, 1)));
        assert_eq!(bgra.len(), 4);
    }

    #[test]
    fn converts_426x240_and_2x2_yuv420p_without_heap_corruption() {
        let mut conv = VideoFrameConverter::new();
        for (w, h) in [(2, 2), (426, 240)] {
            let f = make_synthetic_yuv420_frame(w, h, 235, 128, 128);
            // Fresh empty Vec on every iteration mirrors PresenterThread's std::mem::take(bgra_buf).
            let mut bgra = Vec::new();
            let dims = conv
                .convert_to_bgra(&f, 1920, 1080, &mut bgra)
                .expect("conversion should succeed");
            assert_eq!(dims, (w as u32, h as u32));
            assert_eq!(bgra.len(), (w * h * 4) as usize);
        }
    }

    #[test]
    fn dst_dimension_change_reapplies_colorspace_details() {
        let frame = make_synthetic_yuv420_frame(640, 360, 235, 128, 128);
        let mut conv = VideoFrameConverter::new();
        let mut bgra = Vec::new();

        assert_eq!(
            conv.convert_to_bgra(&frame, 640, 360, &mut bgra),
            Some((640, 360))
        );
        assert_eq!(
            conv.convert_to_bgra(&frame, 320, 180, &mut bgra),
            Some((320, 180))
        );
        assert_eq!(conv.last_cs_key.map(|k| (k.5, k.6)), Some((320, 180)));
        assert!(bgra[0] > 240 && bgra[1] > 240 && bgra[2] > 240);
    }
}
