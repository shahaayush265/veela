//! Fast background keyframe thumbnail extractor with bounded LRU caching.
//!
//! Opens a dedicated lightweight `AVFormatContext` with `Discard::NonKey` so hover
//! scrub previews never disturb the active playback demuxer, decoder, or clock.

use ffmpeg_next::codec::threading;
use ffmpeg_next::format::{self, Pixel};
use ffmpeg_next::media::Type as MediaType;
use ffmpeg_next::{Packet, Rational, frame};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Small BGRA thumbnail ready for direct `gpui::RenderImage` presentation.
#[derive(Debug, Clone)]
pub struct ThumbnailFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA pixels (`width * height * 4`).
    pub bgra: Vec<u8>,
}

/// Thread-confined keyframe thumbnail extractor + bounded LRU cache.
pub struct ThumbnailExtractor {
    ictx: format::context::Input,
    video_idx: usize,
    decoder: ffmpeg_next::decoder::Video,
    time_base: Rational,
    max_width: u32,
    deadline: Arc<Mutex<Option<Instant>>>,
    cache: HashMap<i64, ThumbnailFrame>,
    order: VecDeque<i64>,
    capacity: usize,
}

impl std::fmt::Debug for ThumbnailExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThumbnailExtractor")
            .field("video_idx", &self.video_idx)
            .field("max_width", &self.max_width)
            .field("cached", &self.cache.len())
            .finish()
    }
}

impl ThumbnailExtractor {
    /// Opens a local video file for fast keyframe-only thumbnailing with I/O deadline protection.
    pub fn open(path: &Path, max_width: u32, cache_capacity: usize) -> Option<Self> {
        let _ = ffmpeg_next::init();
        let deadline = Arc::new(Mutex::new(Some(Instant::now() + Duration::from_secs(3))));
        let cb_deadline = Arc::clone(&deadline);
        let ictx = format::input_with_interrupt(path, move || {
            cb_deadline
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_some_and(|d| Instant::now() > d)
        })
        .ok()?;
        if let Ok(mut g) = deadline.lock() {
            *g = None;
        }
        let stream = ictx.streams().best(MediaType::Video)?;
        let video_idx = stream.index();
        let time_base = stream.time_base();
        let mut ctx =
            ffmpeg_next::codec::context::Context::from_parameters(stream.parameters()).ok()?;
        ctx.set_threading(threading::Config {
            kind: threading::Type::Slice,
            count: 2,
        });
        let mut decoder = ctx.decoder().video().ok()?;
        #[allow(unsafe_code)]
        unsafe {
            (*decoder.as_mut_ptr()).skip_frame = ffmpeg_sys_next::AVDiscard::AVDISCARD_NONKEY;
        }
        Some(Self {
            ictx,
            video_idx,
            decoder,
            time_base,
            max_width: max_width.clamp(64, 320),
            deadline,
            cache: HashMap::new(),
            order: VecDeque::new(),
            capacity: cache_capacity.max(16),
        })
    }

    /// Returns the container duration in microseconds, if known.
    pub fn duration_us(&self) -> Option<i64> {
        let d = self.ictx.duration();
        if d > 0 { Some(d) } else { None }
    }

    /// Returns `(width, height, is_hdr)` for the primary video stream.
    pub fn video_info(&self) -> (u32, u32, bool) {
        let w = self.decoder.width();
        let h = self.decoder.height();
        let trc = self.decoder.color_transfer_characteristic();
        let is_hdr = matches!(
            trc,
            ffmpeg_next::color::TransferCharacteristic::SMPTE2084
                | ffmpeg_next::color::TransferCharacteristic::ARIB_STD_B67
        );
        (w, h, is_hdr)
    }

    /// Returns a cached or freshly decoded keyframe thumbnail for `target_us` (1-second buckets).
    pub fn get_thumbnail(&mut self, target_us: i64) -> Option<ThumbnailFrame> {
        let bucket = (target_us.max(0) / 1_000_000).max(0);
        if let Some(cached) = self.cache.get(&bucket) {
            return Some(cached.clone());
        }

        if let Ok(mut g) = self.deadline.lock() {
            *g = Some(Instant::now() + Duration::from_secs(3));
        }
        let seek_ts = bucket * 1_000_000;
        let _ = self.ictx.seek(seek_ts, ..seek_ts);
        self.decoder.flush();

        let mut pkt = Packet::empty();
        let mut decoded = frame::Video::empty();
        let mut attempts = 0usize;
        let mut result = None;
        let mut sent_eof = false;
        while attempts < 400 {
            attempts += 1;
            if !sent_eof {
                if pkt.read(&mut self.ictx).is_err() {
                    let _ = self.decoder.send_eof();
                    sent_eof = true;
                } else {
                    if pkt.stream() != self.video_idx {
                        continue;
                    }
                    if self.decoder.send_packet(&pkt).is_err() {
                        continue;
                    }
                }
            }
            if self.decoder.receive_frame(&mut decoded).is_ok() {
                if let Some(thumb) = downscale_to_bgra(&decoded, self.max_width) {
                    if self.cache.len() >= self.capacity
                        && let Some(evicted) = self.order.pop_front()
                    {
                        self.cache.remove(&evicted);
                    }
                    self.order.push_back(bucket);
                    self.cache.insert(bucket, thumb.clone());
                    let _ = self.time_base;
                    result = Some(thumb);
                }
                break;
            }
            if sent_eof {
                break;
            }
        }
        if let Ok(mut g) = self.deadline.lock() {
            *g = None;
        }
        result
    }
}

#[inline]
fn read_u16_le(plane: &[u8], byte_idx: usize) -> u16 {
    let lo = plane.get(byte_idx).copied().unwrap_or(0);
    let hi = plane.get(byte_idx + 1).copied().unwrap_or(0);
    u16::from_le_bytes([lo, hi])
}

/// Fast pure-Rust nearest-bilinear downscale from 8-bit & 10-bit YUV (`YUV420P`, `YUVJ420P`,
/// `NV12`, `YUV420P10LE`, `P010LE`) straight to BGRA so 4K HDR previews and snapshots work cleanly.
fn downscale_to_bgra(vf: &frame::Video, max_width: u32) -> Option<ThumbnailFrame> {
    let sw = vf.width() as usize;
    let sh = vf.height() as usize;
    if sw == 0 || sh == 0 {
        return None;
    }
    let fmt = vf.format();
    if !matches!(
        fmt,
        Pixel::YUV420P | Pixel::YUVJ420P | Pixel::NV12 | Pixel::YUV420P10LE | Pixel::P010LE
    ) {
        return None;
    }
    let dw = sw.min(max_width as usize).max(1);
    let dh = ((sh as f64 * (dw as f64 / sw as f64)).round() as usize).max(1);
    let full_range = fmt == Pixel::YUVJ420P;

    let y_plane = vf.data(0);
    let y_stride = vf.stride(0);
    let mut bgra = vec![0_u8; dw * dh * 4];

    for dy in 0..dh {
        let sy = (dy * sh) / dh;
        let cy = sy / 2;
        for dx in 0..dw {
            let sx = (dx * sw) / dw;
            let cx = sx / 2;
            let (y_raw, u_raw, v_raw) = match fmt {
                Pixel::YUV420P10LE => {
                    let y = f32::from(read_u16_le(y_plane, sy * y_stride + sx * 2) >> 2);
                    let u = f32::from(read_u16_le(vf.data(1), cy * vf.stride(1) + cx * 2) >> 2);
                    let v = f32::from(read_u16_le(vf.data(2), cy * vf.stride(2) + cx * 2) >> 2);
                    (y, u, v)
                }
                Pixel::P010LE => {
                    let y = f32::from(read_u16_le(y_plane, sy * y_stride + sx * 2) >> 8);
                    let uv = vf.data(1);
                    let uv_stride = vf.stride(1);
                    let base = cy * uv_stride + cx * 4;
                    let u = f32::from(read_u16_le(uv, base) >> 8);
                    let v = f32::from(read_u16_le(uv, base + 2) >> 8);
                    (y, u, v)
                }
                Pixel::NV12 => {
                    let y = f32::from(y_plane.get(sy * y_stride + sx).copied().unwrap_or(0));
                    let uv = vf.data(1);
                    let uv_stride = vf.stride(1);
                    let base = cy * uv_stride + cx * 2;
                    (
                        y,
                        f32::from(uv.get(base).copied().unwrap_or(128)),
                        f32::from(uv.get(base + 1).copied().unwrap_or(128)),
                    )
                }
                _ => {
                    let y = f32::from(y_plane.get(sy * y_stride + sx).copied().unwrap_or(0));
                    let u = vf.data(1);
                    let v = vf.data(2);
                    (
                        y,
                        f32::from(u.get(cy * vf.stride(1) + cx).copied().unwrap_or(128)),
                        f32::from(v.get(cy * vf.stride(2) + cx).copied().unwrap_or(128)),
                    )
                }
            };

            let (y, cb, cr) = if full_range {
                (y_raw, u_raw - 128.0, v_raw - 128.0)
            } else {
                ((y_raw - 16.0) * 1.164_383_6, u_raw - 128.0, v_raw - 128.0)
            };
            let r = (y + 1.596_026_8 * cr).round().clamp(0.0, 255.0) as u8;
            let g = (y - 0.391_762_3 * cb - 0.812_967_6 * cr)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (y + 2.017_232_1 * cb).round().clamp(0.0, 255.0) as u8;

            let idx = (dy * dw + dx) * 4;
            bgra[idx] = b;
            bgra[idx + 1] = g;
            bgra[idx + 2] = r;
            bgra[idx + 3] = 255;
        }
    }

    Some(ThumbnailFrame {
        width: dw as u32,
        height: dh as u32,
        bgra,
    })
}
