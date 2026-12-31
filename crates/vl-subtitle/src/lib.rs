//! `libass 0.17` native-DPI subtitle rasterizer with dual-subtitle support and live delay.

pub mod convert;

pub use convert::{
    SubtitleSlot, convert_srt_inline_to_ass, decode_subtitle_bytes, discover_sidecar_subtitles,
    is_subtitle_file, normalize_to_ass, srt_or_vtt_to_ass,
};

#[cfg(feature = "libass-native")]
use std::collections::HashSet;
#[cfg(feature = "libass-native")]
use std::collections::hash_map::DefaultHasher;
#[cfg(feature = "libass-native")]
use std::ffi::c_void;
#[cfg(feature = "libass-native")]
use std::hash::{Hash, Hasher};
#[cfg(feature = "libass-native")]
use std::path::Path;
#[cfg(feature = "libass-native")]
use std::ptr::NonNull;
#[cfg(feature = "libass-native")]
use vl_core::{RvError, RvResult};

/// Single alpha-mask glyph bitmap rasterized by `libass` at native display resolution.
#[derive(Debug, Clone)]
pub struct SubtitleBitmap {
    pub dst_x: i32,
    pub dst_y: i32,
    pub width: u32,
    pub height: u32,
    /// Straight RGBA color normalized `0.0..=1.0`.
    pub color: [f32; 4],
    /// Tightly packed row-major 8-bit coverage mask (`width * height`).
    pub alpha: Vec<u8>,
}

/// Complete rendered subtitle frame containing zero or more alpha glyph masks.
#[derive(Debug, Clone, Default)]
pub struct RenderedSubtitles {
    pub bitmaps: Vec<SubtitleBitmap>,
    pub changed: bool,
}

#[cfg(feature = "libass-native")]
#[repr(C)]
struct RawAssBitmap {
    dst_x: i32,
    dst_y: i32,
    w: i32,
    h: i32,
    stride: i32,
    color: [f32; 4],
    bitmap: *const u8,
}

#[cfg(feature = "libass-native")]
type EmitCb =
    extern "C" fn(items: *const RawAssBitmap, count: usize, changed: i32, user_data: *mut c_void);

#[cfg(feature = "libass-native")]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn vl_ass_create(width: i32, height: i32) -> *mut c_void;
    fn vl_ass_set_frame_size(ctx: *mut c_void, width: i32, height: i32);
    fn vl_ass_load_memory(ctx: *mut c_void, secondary: i32, data: *const u8, len: usize) -> i32;
    fn vl_ass_init_stream(
        ctx: *mut c_void,
        secondary: i32,
        codec_private: *const u8,
        len: usize,
    ) -> i32;
    fn vl_ass_process_chunk(
        ctx: *mut c_void,
        secondary: i32,
        data: *const u8,
        len: usize,
        timecode_ms: i64,
        duration_ms: i64,
    );
    fn vl_ass_flush_events(ctx: *mut c_void, secondary: i32);
    fn vl_ass_set_font_scale(ctx: *mut c_void, scale: f64);
    fn vl_ass_clear_track(ctx: *mut c_void, secondary: i32);
    fn vl_ass_render(
        ctx: *mut c_void,
        primary_ms: i64,
        secondary_ms: i64,
        cb: EmitCb,
        user_data: *mut c_void,
    ) -> i32;
    fn vl_ass_destroy(ctx: *mut c_void);
}

#[cfg(feature = "libass-native")]
struct CollectCtx {
    out: RenderedSubtitles,
    skip_if_unchanged: bool,
    skipped: bool,
}

#[cfg(feature = "libass-native")]
extern "C" fn collect_bitmaps(
    items: *const RawAssBitmap,
    count: usize,
    changed: i32,
    user_data: *mut c_void,
) {
    #[allow(unsafe_code)]
    let state = unsafe { &mut *(user_data.cast::<CollectCtx>()) };
    state.out.changed = changed != 0;
    if state.skip_if_unchanged && changed == 0 && !items.is_null() && count > 0 {
        state.skipped = true;
        return;
    }
    state.out.bitmaps.clear();
    if items.is_null() || count == 0 {
        return;
    }
    #[allow(unsafe_code)]
    let slice = unsafe { std::slice::from_raw_parts(items, count) };
    state.out.bitmaps.reserve(slice.len());
    for raw in slice {
        if raw.w <= 0 || raw.h <= 0 || raw.stride < raw.w || raw.bitmap.is_null() {
            continue;
        }
        let w = raw.w as usize;
        let h = raw.h as usize;
        let stride = raw.stride as usize;
        let mut alpha = Vec::with_capacity(w * h);
        for row in 0..h {
            #[allow(unsafe_code)]
            let row_slice = unsafe { std::slice::from_raw_parts(raw.bitmap.add(row * stride), w) };
            alpha.extend_from_slice(row_slice);
        }
        state.out.bitmaps.push(SubtitleBitmap {
            dst_x: raw.dst_x,
            dst_y: raw.dst_y,
            width: raw.w as u32,
            height: raw.h as u32,
            color: raw.color,
            alpha,
        });
    }
}

/// Thread-confined `libass` renderer owning optional primary & secondary tracks.
#[cfg(feature = "libass-native")]
pub struct AssSubtitleEngine {
    ctx: NonNull<c_void>,
    delay_ms: i64,
    has_primary: bool,
    has_secondary: bool,
    last_had_bitmaps: bool,
    last_bitmaps: Vec<SubtitleBitmap>,
    seen_primary: HashSet<(i64, i64, u64)>,
    seen_secondary: HashSet<(i64, i64, u64)>,
}

#[cfg(feature = "libass-native")]
#[allow(unsafe_code)]
unsafe impl Send for AssSubtitleEngine {}

#[cfg(feature = "libass-native")]
impl std::fmt::Debug for AssSubtitleEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssSubtitleEngine")
            .field("delay_ms", &self.delay_ms)
            .field("has_primary", &self.has_primary)
            .field("has_secondary", &self.has_secondary)
            .finish()
    }
}

#[cfg(feature = "libass-native")]
impl AssSubtitleEngine {
    /// Initializes a `libass` renderer (Fontconfig scanning is deferred until a track is loaded).
    pub fn new(width: u32, height: u32) -> RvResult<Self> {
        #[allow(unsafe_code)]
        let raw = unsafe { vl_ass_create(width as i32, height as i32) };
        let ctx = NonNull::new(raw).ok_or(RvError::BackendUnavailable {
            backend: "libass",
            reason: "ass_library_init / ass_renderer_init failed",
        })?;
        Ok(Self {
            ctx,
            delay_ms: 0,
            has_primary: false,
            has_secondary: false,
            last_had_bitmaps: false,
            last_bitmaps: Vec::new(),
            seen_primary: HashSet::new(),
            seen_secondary: HashSet::new(),
        })
    }

    /// Updates output rendering resolution (use physical swapchain pixels for razor-sharp glyphs).
    pub fn set_frame_size(&mut self, width: u32, height: u32) {
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_set_frame_size(self.ctx.as_ptr(), width as i32, height as i32);
        }
    }

    /// Loads an `.ass`/`.ssa`/`.srt`/`.vtt` file into the primary (bottom) or secondary (top) slot.
    pub fn load_file(&mut self, path: &Path, slot: SubtitleSlot) -> RvResult<()> {
        let raw = std::fs::read(path)?;
        let ass = normalize_to_ass(path, &raw, slot);
        self.load_ass_str(&ass, slot)
    }

    /// Loads raw ASS script text into the chosen slot.
    pub fn load_ass_str(&mut self, ass_text: &str, slot: SubtitleSlot) -> RvResult<()> {
        let secondary = i32::from(slot == SubtitleSlot::Secondary);
        #[allow(unsafe_code)]
        let rc = unsafe {
            vl_ass_load_memory(
                self.ctx.as_ptr(),
                secondary,
                ass_text.as_ptr(),
                ass_text.len(),
            )
        };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libass failed to parse subtitle track (code {rc})"
            )));
        }
        match slot {
            SubtitleSlot::Primary => {
                self.has_primary = true;
                self.seen_primary.clear();
            }
            SubtitleSlot::Secondary => {
                self.has_secondary = true;
                self.seen_secondary.clear();
            }
        }
        self.last_had_bitmaps = false;
        self.last_bitmaps.clear();
        Ok(())
    }

    /// Initializes a live streaming ASS track fed incrementally via `process_chunk`
    /// (avoids scanning multi-GB containers end-to-end when switching embedded tracks).
    pub fn init_stream(&mut self, codec_private: &[u8], slot: SubtitleSlot) -> RvResult<()> {
        let secondary = i32::from(slot == SubtitleSlot::Secondary);
        let ptr = if codec_private.is_empty() {
            std::ptr::null()
        } else {
            codec_private.as_ptr()
        };
        #[allow(unsafe_code)]
        let rc =
            unsafe { vl_ass_init_stream(self.ctx.as_ptr(), secondary, ptr, codec_private.len()) };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libass init_stream failed (code {rc})"
            )));
        }
        match slot {
            SubtitleSlot::Primary => {
                self.has_primary = true;
                self.seen_primary.clear();
            }
            SubtitleSlot::Secondary => {
                self.has_secondary = true;
                self.seen_secondary.clear();
            }
        }
        self.last_had_bitmaps = false;
        self.last_bitmaps.clear();
        Ok(())
    }

    /// Appends one demuxed subtitle chunk (Matroska ASS dialogue event) to a streaming track,
    /// deduplicating identical events re-emitted after seeks (even if `ReadOrder` changed).
    /// Returns `true` if the chunk was newly added, or `false` if skipped as duplicate/empty.
    pub fn process_chunk(
        &mut self,
        data: &[u8],
        timecode_ms: i64,
        duration_ms: i64,
        slot: SubtitleSlot,
    ) -> bool {
        if data.is_empty() {
            return false;
        }
        let payload = data
            .iter()
            .position(|&b| b == b',')
            .map(|idx| &data[idx + 1..])
            .unwrap_or(data);
        let mut hasher = DefaultHasher::new();
        payload.hash(&mut hasher);
        let key = (timecode_ms, duration_ms, hasher.finish());
        let seen = match slot {
            SubtitleSlot::Primary => &mut self.seen_primary,
            SubtitleSlot::Secondary => &mut self.seen_secondary,
        };
        if seen.len() >= 16_384 {
            seen.clear();
        }
        if !seen.insert(key) {
            return false;
        }
        let secondary = i32::from(slot == SubtitleSlot::Secondary);
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_process_chunk(
                self.ctx.as_ptr(),
                secondary,
                data.as_ptr(),
                data.len(),
                timecode_ms,
                duration_ms,
            );
        }
        true
    }

    /// Flushes buffered events on a streaming track (e.g., on seek when desired).
    pub fn flush_events(&mut self, slot: SubtitleSlot) {
        let secondary = i32::from(slot == SubtitleSlot::Secondary);
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_flush_events(self.ctx.as_ptr(), secondary);
        }
        match slot {
            SubtitleSlot::Primary => self.seen_primary.clear(),
            SubtitleSlot::Secondary => self.seen_secondary.clear(),
        }
        self.last_had_bitmaps = false;
        self.last_bitmaps.clear();
    }

    /// Clears a subtitle slot.
    pub fn clear_slot(&mut self, slot: SubtitleSlot) {
        let secondary = i32::from(slot == SubtitleSlot::Secondary);
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_clear_track(self.ctx.as_ptr(), secondary);
        }
        match slot {
            SubtitleSlot::Primary => {
                self.has_primary = false;
                self.seen_primary.clear();
            }
            SubtitleSlot::Secondary => {
                self.has_secondary = false;
                self.seen_secondary.clear();
            }
        }
        self.last_had_bitmaps = false;
        self.last_bitmaps.clear();
    }

    /// Adjusts subtitle font scale live (`0.5..=2.5` typical).
    pub fn set_font_scale(&mut self, scale: f64) {
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_set_font_scale(self.ctx.as_ptr(), scale.clamp(0.25, 4.0));
        }
    }

    /// Sets live subtitle sync delay in milliseconds (positive delays text, negative advances it).
    pub fn set_delay_ms(&mut self, delay_ms: i64) {
        self.delay_ms = delay_ms;
    }

    /// Returns true if either subtitle slot currently has a loaded track.
    pub fn has_any_track(&self) -> bool {
        self.has_primary || self.has_secondary
    }

    /// Rasterizes active primary & secondary tracks for the given video PTS in microseconds.
    pub fn render_at_us(&mut self, pts_us: i64) -> RenderedSubtitles {
        if !self.has_any_track() {
            return RenderedSubtitles::default();
        }
        let target_ms = (pts_us / 1_000) - self.delay_ms;
        let mut collect = CollectCtx {
            out: RenderedSubtitles::default(),
            skip_if_unchanged: false,
            skipped: false,
        };
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_render(
                self.ctx.as_ptr(),
                target_ms,
                target_ms,
                collect_bitmaps,
                (&mut collect as *mut CollectCtx).cast(),
            );
        }
        self.last_had_bitmaps = !collect.out.bitmaps.is_empty();
        self.last_bitmaps = collect.out.bitmaps.clone();
        collect.out
    }

    /// Zero-allocation cached render: returns `(changed, bitmaps)`.
    /// When `force` is `false` and `libass` reports no change, skips copying glyph alphas completely
    /// so the caller can reuse its previously uploaded GPU atlas.
    pub fn render_cached_at_us(&mut self, pts_us: i64, force: bool) -> (bool, &[SubtitleBitmap]) {
        if !self.has_any_track() {
            let changed = self.last_had_bitmaps || force;
            self.last_had_bitmaps = false;
            self.last_bitmaps.clear();
            return (changed, &[]);
        }
        let target_ms = (pts_us / 1_000) - self.delay_ms;
        let mut collect = CollectCtx {
            out: RenderedSubtitles::default(),
            skip_if_unchanged: !force && self.last_had_bitmaps,
            skipped: false,
        };
        #[allow(unsafe_code)]
        unsafe {
            vl_ass_render(
                self.ctx.as_ptr(),
                target_ms,
                target_ms,
                collect_bitmaps,
                (&mut collect as *mut CollectCtx).cast(),
            );
        }
        if collect.skipped {
            return (false, &self.last_bitmaps);
        }
        let now_has = !collect.out.bitmaps.is_empty();
        let changed = force || collect.out.changed || (now_has != self.last_had_bitmaps);
        self.last_had_bitmaps = now_has;
        self.last_bitmaps = collect.out.bitmaps;
        (changed, &self.last_bitmaps)
    }
}

#[cfg(feature = "libass-native")]
impl Drop for AssSubtitleEngine {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        unsafe {
            vl_ass_destroy(self.ctx.as_ptr());
        }
    }
}

#[cfg(all(test, feature = "libass-native"))]
mod tests {
    use super::{AssSubtitleEngine, SubtitleSlot, srt_or_vtt_to_ass};

    #[test]
    fn libass_rasterizes_srt_glyphs_at_1080p() {
        let mut engine = AssSubtitleEngine::new(1920, 1080).expect("libass init");
        let ass = srt_or_vtt_to_ass(
            "1\n00:00:00,500 --> 00:00:03,000\nHello veela!\n",
            SubtitleSlot::Primary,
            false,
        );
        engine.load_ass_str(&ass, SubtitleSlot::Primary).unwrap();
        let before = engine.render_at_us(100_000);
        assert!(before.bitmaps.is_empty());
        let active = engine.render_at_us(1_500_000);
        assert!(!active.bitmaps.is_empty());
        assert!(active.bitmaps.iter().any(|b| b.width > 0 && b.height > 0));
    }

    #[test]
    fn duplicate_stream_chunks_with_different_read_orders_do_not_stack() {
        let header = "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n\
            [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
            Style: Default,Sans,56,&H00FFFFFF,&H000000FF,&H00121418,&H90000000,0,0,0,0,100,100,0,0,1,3.2,1.6,2,80,80,52,1\n\n\
            [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let mut engine = AssSubtitleEngine::new(1920, 1080).expect("libass init");
        engine
            .init_stream(header.as_bytes(), SubtitleSlot::Primary)
            .unwrap();
        assert!(engine.process_chunk(
            b"1,0,Default,,0,0,0,,Duplicate test",
            1_000,
            2_000,
            SubtitleSlot::Primary,
        ));
        let single_count = engine.render_at_us(1_500_000).bitmaps.len();
        assert!(single_count > 0);
        // Simulate re-reading the same subtitle after a seek with a different ReadOrder.
        assert!(!engine.process_chunk(
            b"42,0,Default,,0,0,0,,Duplicate test",
            1_000,
            2_000,
            SubtitleSlot::Primary,
        ));
        let after_dup = engine.render_at_us(1_500_000).bitmaps.len();
        assert_eq!(after_dup, single_count);
    }
}
