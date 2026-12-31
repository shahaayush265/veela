use crate::auto_sub::{AutoSubEvent, spawn_generate_subtitles};
use crate::desktop_install;
use crate::dialogs::{self, DialogResult};
use crate::qol::{
    ResumePrompt, SubtitleSyncTap, UndoSeek, discover_next_episodes, format_bytes_compact,
    skippable_chapter_label,
};
use crate::vlc_menus::{EffectsTab, ModalKind, PrefsTab, RepeatMode, TopMenu};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use gpui::{
    App, AppContext, Bounds, BoxShadow, ClickEvent, ClipboardItem, Context, ExternalPaths,
    FocusHandle, Hsla, ImageSource, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Render, RenderImage,
    ResizeEdge, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions, div, img, point, px, rgb, rgba, size,
};
use image::{Frame as ImgFrame, RgbaImage};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vl_archive::{ArchiveEntryInfo, is_archive_file, list_media_entries};
use vl_audio::{AudioControls, AudioFormat, AudioOutput, EqPreset, StereoMode};
use vl_core::{
    AppSettings, MasterClock, MediaProbeResult, MediaSource, NerdStats, PlaybackCommand,
    PlaybackEvent, PlaybackState, PresentationMode, ResumeMode, SeekEpoch, SeekMode, TrackId,
};
use vl_engine::{CoordinatorConfig, PlaybackCoordinator, PlaybackHandle};
use vl_ffmpeg::{
    FfmpegConfig, FfmpegEngine, LiveSubEvent, RawVideoFrame, ThumbnailExtractor, ThumbnailFrame,
    VideoFrameConverter, extract_waveform_peaks,
};
use vl_library::{Bookmark, LibraryEntry, MediaLibrary, PlaybackMemory, SmartPlaylist};
use vl_media_tools::{StreamRecorder, TranscodeProfile, export_clip, export_gif, transcode};
use vl_network::{BeamHost, BeamMessage, IptvChannel, beam, parse_m3u};
use vl_platform_linux::inhibit::{self, SleepInhibitor};
use vl_platform_linux::{ipc, mpris};
use vl_platform_win::WinSleepInhibitor;
use vl_probe::{ProbeRequest, ProbeResponse, ProbeSupervisor};
use vl_remote::{WebRemoteConfig, WebRemoteState, start_rpc_server, start_web_remote};
use vl_render::{
    AspectMode, BlurRect, ColorAdjustments, CropMode, EmbeddedFramePresenter,
    PlaceboWaylandPresenter, SubOverlayPart, VideoGeometry, ViewportSize,
};
use vl_subtitle::{AssSubtitleEngine, SubtitleSlot, discover_sidecar_subtitles, is_subtitle_file};
use vl_theme::{Rgba as ThemeRgba, Theme, ThemeAppearance, ThemeRegistry};
use vl_ui::{CommandAction, CommandPalette, HudModel, format_nerd_stats, format_timecode};

fn to_gpui(c: ThemeRgba) -> gpui::Rgba {
    let packed = u32::from_be_bytes([c.r, c.g, c.b, c.a]);
    rgba(packed)
}

/// Returns translucent frosted-glass tint when GPU backdrop blur is active so the
/// blurred video clearly shows through, or the full theme `glass_bg` opacity when off.
fn glass_for_blur(c: ThemeRgba, blur_on: bool) -> gpui::Rgba {
    let a = if blur_on { c.a.min(0x96) } else { c.a };
    let packed = u32::from_be_bytes([c.r, c.g, c.b, a]);
    rgba(packed)
}

type BlurBoundsSlot = std::rc::Rc<std::cell::Cell<Option<[f32; 4]>>>;

fn top_menu_idx(m: TopMenu) -> usize {
    match m {
        TopMenu::Media => 0,
        TopMenu::Playback => 1,
        TopMenu::Audio => 2,
        TopMenu::Video => 3,
        TopMenu::Subtitle => 4,
        TopMenu::Tools => 5,
        TopMenu::View => 6,
        TopMenu::Help => 7,
    }
}

fn load_app_icon() -> Option<Arc<RenderImage>> {
    let bytes = include_bytes!("../../../assets/veela-128.png");
    let mut rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    // GPUI RenderImage expects BGRA byte order.
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![ImgFrame::new(rgba)])))
}

fn new_dropdown_slots() -> [BlurBoundsSlot; 8] {
    std::array::from_fn(|_| new_blur_slot())
}

fn new_blur_slot() -> BlurBoundsSlot {
    std::rc::Rc::new(std::cell::Cell::new(None))
}

fn wrap_blur_measure(
    id: &'static str,
    slot: BlurBoundsSlot,
    child: impl IntoElement,
) -> gpui::Stateful<gpui::Div> {
    div()
        .absolute()
        .inset_0()
        .on_children_prepainted(move |children, window, _cx| {
            if let Some(b) = children.first() {
                let rect = [
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                ];
                let changed = slot.get().is_none_or(|prev| {
                    (prev[0] - rect[0]).abs() > 0.5
                        || (prev[1] - rect[1]).abs() > 0.5
                        || (prev[2] - rect[2]).abs() > 0.5
                        || (prev[3] - rect[3]).abs() > 0.5
                });
                if changed {
                    slot.set(Some(rect));
                    window.refresh();
                }
            }
        })
        .id(id)
        .child(child)
}

struct FullTextTooltip {
    text: String,
    bg: gpui::Rgba,
    fg: gpui::Rgba,
    border: gpui::Rgba,
    radius: f32,
}

impl Render for FullTextTooltip {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(self.radius))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .text_xs()
            .text_color(self.fg)
            .max_w(px(520.0))
            .child(self.text.clone())
    }
}

fn full_text_tooltip(
    full: String,
    theme: &Theme,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let c = &theme.colors;
    let bg = to_gpui(c.surface_elevated);
    let fg = to_gpui(c.text_primary);
    let border = to_gpui(c.border_strong);
    let radius = theme.metrics.radius_sm;
    move |_w, cx| {
        let text = full.clone();
        cx.new(|_| FullTextTooltip {
            text,
            bg,
            fg,
            border,
            radius,
        })
        .into()
    }
}

/// Layered Acrylic / Mica elevation shadow stack:
/// ambient outer depth + crisp contact shadow + top inner specular rim catchlight.
fn acrylic_shadows(appearance: ThemeAppearance, elevated: bool) -> Vec<BoxShadow> {
    let (ambient_a, contact_a, rim_a) = match (appearance, elevated) {
        (ThemeAppearance::Dark, true) => (0.48_f32, 0.28_f32, 0.14_f32),
        (ThemeAppearance::Dark, false) => (0.36_f32, 0.22_f32, 0.11_f32),
        (ThemeAppearance::Light, true) => (0.20_f32, 0.12_f32, 0.65_f32),
        (ThemeAppearance::Light, false) => (0.14_f32, 0.08_f32, 0.50_f32),
    };
    let rim_color = Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: rim_a,
    };
    vec![
        BoxShadow {
            color: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: ambient_a,
            },
            offset: point(px(0.0), px(if elevated { 12.0 } else { 8.0 })),
            blur_radius: px(if elevated { 30.0 } else { 22.0 }),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: contact_a,
            },
            offset: point(px(0.0), px(2.0)),
            blur_radius: px(6.0),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: rim_color,
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: true,
        },
    ]
}

/// Smooth exponential easing that snaps to `target` once settled (0% idle CPU).
#[inline]
fn step_anim(current: &mut f32, target: f32, dt_s: f32, speed: f32) -> bool {
    let diff = target - *current;
    if diff.abs() < 0.008 {
        if (*current - target).abs() > f32::EPSILON {
            *current = target;
            return true;
        }
        return false;
    }
    let factor = (1.0 - (-dt_s * speed).exp()).clamp(0.0, 1.0);
    *current += diff * factor;
    true
}

/// Exact horizontal button centers inside the bottom playbar dock so tooltips,
/// EQ popover, and Playlist popover open directly from their triggering buttons.
#[derive(Debug, Clone, Copy, Default)]
struct DockAnchors {
    prev_cx: f32,
    play_cx: f32,
    stop_cx: f32,
    next_cx: f32,
    repeat_cx: f32,
    shuffle_cx: f32,
    speed_cx: f32,
    sub_cx: f32,
    eq_cx: f32,
    pl_cx: f32,
    mute_cx: f32,
    vol_cx: f32,
    fs_cx: f32,
}

fn source_from_str(raw: &str) -> MediaSource {
    if raw.contains("://") {
        MediaSource::NetworkUrl(raw.to_string())
    } else {
        MediaSource::LocalFile(PathBuf::from(raw))
    }
}

fn file_label(source: &MediaSource) -> String {
    match source {
        MediaSource::LocalFile(p) => p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Media")
            .to_string(),
        MediaSource::NetworkUrl(u) => u.clone(),
        MediaSource::ArchiveEntry { inner_path, .. } => inner_path.clone(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

const TRANSCODE_PROFILES: [TranscodeProfile; 6] = [
    TranscodeProfile::LosslessCopy,
    TranscodeProfile::H264Mp4,
    TranscodeProfile::H265Mkv,
    TranscodeProfile::Vp9Webm,
    TranscodeProfile::AudioFlac,
    TranscodeProfile::AudioOpus,
];

const fn transcode_profile_label(p: TranscodeProfile) -> &'static str {
    match p {
        TranscodeProfile::LosslessCopy => "Copy (Lossless)",
        TranscodeProfile::H264Mp4 => "H.264 / MP4",
        TranscodeProfile::H265Mkv => "H.265 / MKV",
        TranscodeProfile::Vp9Webm => "VP9 / WebM",
        TranscodeProfile::AudioFlac => "Audio FLAC",
        TranscodeProfile::AudioOpus => "Audio Opus",
    }
}

#[derive(Clone)]
struct MediaTab {
    source: Option<MediaSource>,
    title: String,
    position_us: i64,
    duration_us: Option<i64>,
    primary_sub: Option<PathBuf>,
    secondary_sub: Option<PathBuf>,
    sub_delay_ms: i64,
}

impl MediaTab {
    fn empty() -> Self {
        Self {
            source: None,
            title: "New Tab".into(),
            position_us: 0,
            duration_us: None,
            primary_sub: None,
            secondary_sub: None,
            sub_delay_ms: 0,
        }
    }
}

enum RenderCmd {
    Resize(ViewportSize),
    LoadSub {
        path: PathBuf,
        slot: SubtitleSlot,
    },
    InitSubStream {
        codec_private: Vec<u8>,
        slot: SubtitleSlot,
    },
    PushSubChunk {
        data: Vec<u8>,
        timecode_ms: i64,
        duration_ms: i64,
        slot: SubtitleSlot,
    },
    ClearSub(SubtitleSlot),
    SetSubDelay(i64),
    SetSubScale(f64),
    SetSubVisible(bool),
    SetHdr(bool),
    SetColorAdj(ColorAdjustments),
    SetGeometry(VideoGeometry),
    SetBlur {
        enabled: bool,
        rects: Vec<BlurRect>,
    },
    LoadShader(PathBuf),
    Wake,
    Clear,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaceDecision {
    Present,
    Wait(Duration),
    Drop,
    Interrupted,
}

#[derive(Debug, Clone, Copy)]
struct WallFallback {
    epoch: SeekEpoch,
    base_pts_us: i64,
    base_at: Instant,
    speed: f64,
}

impl WallFallback {
    fn new(epoch: SeekEpoch, pts_us: i64, now: Instant, speed: f64) -> Self {
        Self {
            epoch,
            base_pts_us: pts_us,
            base_at: now,
            speed: speed.max(0.1),
        }
    }

    fn current_pts_us(&mut self, pts_us: i64, now: Instant, speed: f64) -> i64 {
        let clamped_speed = speed.max(0.1);
        if (clamped_speed - self.speed).abs() > 0.001 {
            self.base_pts_us = pts_us;
            self.base_at = now;
            self.speed = clamped_speed;
            return pts_us;
        }
        let elapsed_us = now.duration_since(self.base_at).as_micros() as f64 * self.speed;
        self.base_pts_us.saturating_add(elapsed_us.round() as i64)
    }
}

struct PresentPacer {
    last_shown_epoch: SeekEpoch,
    last_pts_us: i64,
    showed_any_frame: bool,
    anchor_timed_out_epoch: Option<SeekEpoch>,
    watchdog_warned_epoch: Option<SeekEpoch>,
    wall_fallback: Option<WallFallback>,
}

impl PresentPacer {
    fn new() -> Self {
        Self {
            last_shown_epoch: SeekEpoch(0),
            last_pts_us: 0,
            showed_any_frame: false,
            anchor_timed_out_epoch: None,
            watchdog_warned_epoch: None,
            wall_fallback: None,
        }
    }

    fn needs_paused_preview(&self, clk_epoch: SeekEpoch) -> bool {
        !self.showed_any_frame || self.last_shown_epoch != clk_epoch
    }

    fn on_epoch(&mut self, epoch: SeekEpoch) {
        if self.wall_fallback.is_some_and(|w| w.epoch != epoch) {
            self.wall_fallback = None;
        }
        if self.anchor_timed_out_epoch.is_some_and(|e| e != epoch) {
            self.anchor_timed_out_epoch = None;
        }
        if self.watchdog_warned_epoch.is_some_and(|e| e != epoch) {
            self.watchdog_warned_epoch = None;
        }
    }

    /// Selects a preview frame while paused WITHOUT draining `video_rx` once the current epoch
    /// has already been shown, preserving queue backpressure and exact pause/resume A/V sync.
    fn poll_paused_frame<T>(
        &mut self,
        clk_epoch: SeekEpoch,
        pending: &mut Option<T>,
        mut try_recv: impl FnMut() -> Option<T>,
        epoch_of: impl Fn(&T) -> SeekEpoch,
    ) -> Option<T> {
        if pending.as_ref().is_some_and(|f| epoch_of(f) < clk_epoch) {
            *pending = None;
        }
        if !self.needs_paused_preview(clk_epoch) {
            return None;
        }
        if pending.as_ref().is_some_and(|f| epoch_of(f) == clk_epoch) {
            return pending.take();
        }
        while pending.is_none() {
            let Some(candidate) = try_recv() else {
                break;
            };
            let ep = epoch_of(&candidate);
            if ep < clk_epoch {
                continue;
            }
            if ep == clk_epoch {
                return Some(candidate);
            }
            *pending = Some(candidate);
            break;
        }
        None
    }

    fn mark_presented(&mut self, epoch: SeekEpoch, pts_us: i64) {
        self.last_shown_epoch = epoch;
        self.last_pts_us = pts_us;
        self.showed_any_frame = true;
    }

    fn is_fresh_epoch(&self, epoch: SeekEpoch) -> bool {
        !self.showed_any_frame || epoch != self.last_shown_epoch
    }

    fn clear_wall_fallback(&mut self) {
        self.wall_fallback = None;
    }

    fn evaluate_step(
        &mut self,
        frame_epoch: SeekEpoch,
        frame_pts_us: i64,
        clock: &MasterClock,
        wait_started: Instant,
        now: Instant,
        check_drop: bool,
    ) -> PaceDecision {
        let (ep, now_pts) = clock.snapshot();
        if ep != frame_epoch || !clock.is_playing() {
            return PaceDecision::Interrupted;
        }
        self.on_epoch(frame_epoch);

        let anchored = clock.is_anchored(frame_epoch);
        let speed = clock.speed();

        if anchored {
            self.anchor_timed_out_epoch = None;
            let diff_us = frame_pts_us - now_pts;

            if self.wall_fallback.is_some() && diff_us.abs() <= 1_000_000 {
                self.wall_fallback = None;
                self.watchdog_warned_epoch = None;
            }

            if let Some(mut fb) = self.wall_fallback
                && fb.epoch == frame_epoch
            {
                let fb_pts = fb.current_pts_us(frame_pts_us, now, speed);
                self.wall_fallback = Some(fb);
                let fb_diff = frame_pts_us - fb_pts;
                if fb_diff <= 1_500 {
                    return PaceDecision::Present;
                }
                return PaceDecision::Wait(Duration::from_micros(fb_diff.min(6_000) as u64));
            }

            if check_drop && diff_us < -100_000 {
                return PaceDecision::Drop;
            }
            if diff_us <= 1_500 {
                return PaceDecision::Present;
            }
            if diff_us > 1_000_000 && now.duration_since(wait_started) >= Duration::from_millis(400)
            {
                if self.watchdog_warned_epoch != Some(frame_epoch) {
                    tracing::warn!(
                        frame_pts_us,
                        clock_pts_us = now_pts,
                        "A/V gap > 1s persisted; using smooth wall-clock pacing until audio converges"
                    );
                    self.watchdog_warned_epoch = Some(frame_epoch);
                }
                self.wall_fallback = Some(WallFallback::new(frame_epoch, frame_pts_us, now, speed));
                return PaceDecision::Present;
            }
            return PaceDecision::Wait(Duration::from_micros(diff_us.min(6_000) as u64));
        }

        if self.anchor_timed_out_epoch != Some(frame_epoch) {
            if now.duration_since(wait_started) < Duration::from_millis(250) {
                return PaceDecision::Wait(Duration::from_millis(4));
            }
            self.anchor_timed_out_epoch = Some(frame_epoch);
            self.wall_fallback = Some(WallFallback::new(frame_epoch, frame_pts_us, now, speed));
            return PaceDecision::Present;
        }
        let mut fb = self
            .wall_fallback
            .filter(|w| w.epoch == frame_epoch)
            .unwrap_or_else(|| WallFallback::new(frame_epoch, frame_pts_us, now, speed));
        let fb_pts = fb.current_pts_us(frame_pts_us, now, speed);
        self.wall_fallback = Some(fb);
        let fb_diff = frame_pts_us - fb_pts;
        if fb_diff <= 1_500 {
            PaceDecision::Present
        } else {
            PaceDecision::Wait(Duration::from_micros(fb_diff.min(6_000) as u64))
        }
    }
}

enum MailboxUpdate {
    Frame(Arc<RenderImage>),
    Clear,
}

type FrameMailbox = Arc<Mutex<Option<MailboxUpdate>>>;

enum PresenterBackend {
    Wayland(PlaceboWaylandPresenter),
    Embedded {
        presenter: EmbeddedFramePresenter,
        converter: VideoFrameConverter,
        mailbox: FrameMailbox,
        last_frame: Option<RawVideoFrame>,
        last_sub_dims: (u32, u32),
        bgra_buf: Vec<u8>,
    },
}

struct PresenterThread {
    cmd_tx: Sender<RenderCmd>,
    handle: Option<JoinHandle<()>>,
}

impl PresenterThread {
    #[allow(clippy::too_many_arguments)]
    fn render_with_subs(
        backend: &mut PresenterBackend,
        ass: &mut Option<AssSubtitleEngine>,
        frame: Option<&RawVideoFrame>,
        pts_us: i64,
        sub_visible: bool,
        hdr_active: bool,
        sub_dirty: &mut bool,
    ) {
        let sub_dim = if hdr_active { 0.82 } else { 1.0 };
        match backend {
            PresenterBackend::Wayland(presenter) => {
                let frame_ptr = frame.map_or(std::ptr::null(), RawVideoFrame::as_raw_ptr);
                if sub_visible
                    && let Some(engine) = ass.as_mut()
                    && engine.has_any_track()
                {
                    let force = *sub_dirty;
                    let (changed, bitmaps) = engine.render_cached_at_us(pts_us, force);
                    *sub_dirty = false;
                    if !changed {
                        #[allow(unsafe_code)]
                        if let Err(err) = unsafe {
                            presenter.render_avframe_with_subs_cached(frame_ptr, &[], sub_dim, true)
                        } {
                            tracing::debug!(error = %err, "libplacebo cached-subtitle render skipped");
                        }
                        return;
                    }
                    let parts: Vec<SubOverlayPart> = bitmaps
                        .iter()
                        .map(|b| SubOverlayPart {
                            dst_x: b.dst_x,
                            dst_y: b.dst_y,
                            w: b.width as i32,
                            h: b.height as i32,
                            color: b.color,
                            alpha: b.alpha.as_ptr(),
                        })
                        .collect();
                    #[allow(unsafe_code)]
                    if let Err(err) = unsafe {
                        presenter.render_avframe_with_subs_cached(frame_ptr, &parts, sub_dim, false)
                    } {
                        tracing::debug!(error = %err, "libplacebo frame+subtitle render skipped");
                    }
                    return;
                }
                let reuse_empty = !*sub_dirty;
                *sub_dirty = false;
                #[allow(unsafe_code)]
                if let Err(err) = unsafe {
                    presenter.render_avframe_with_subs_cached(frame_ptr, &[], 1.0, reuse_empty)
                } {
                    tracing::debug!(error = %err, "libplacebo frame render skipped");
                }
            }
            PresenterBackend::Embedded {
                presenter,
                converter,
                mailbox,
                last_frame,
                last_sub_dims,
                bgra_buf,
            } => {
                if let Some(f) = frame
                    && let Ok(cloned) = f.try_clone()
                {
                    *last_frame = Some(cloned);
                }
                let Some(src_frame) = last_frame.as_ref() else {
                    return;
                };
                let vp = presenter.viewport();
                let (max_w, max_h) = if presenter.geometry().rotation % 2 == 1 {
                    (vp.phys_height.clamp(1, 3840), vp.phys_width.clamp(1, 2160))
                } else {
                    (vp.phys_width.clamp(1, 3840), vp.phys_height.clamp(1, 2160))
                };
                let Some((conv_w, conv_h)) =
                    converter.convert_to_bgra(src_frame, max_w, max_h, bgra_buf)
                else {
                    return;
                };
                let (out_w, out_h) = presenter.output_dimensions(conv_w, conv_h);
                if *last_sub_dims != (out_w, out_h) {
                    *last_sub_dims = (out_w, out_h);
                    if let Some(engine) = ass.as_mut() {
                        engine.set_frame_size(out_w, out_h);
                    }
                    *sub_dirty = true;
                }

                let mut width = conv_w;
                let mut height = conv_h;
                if sub_visible
                    && let Some(engine) = ass.as_mut()
                    && engine.has_any_track()
                {
                    let force = *sub_dirty;
                    let (_changed, bitmaps) = engine.render_cached_at_us(pts_us, force);
                    *sub_dirty = false;
                    let parts: Vec<SubOverlayPart> = bitmaps
                        .iter()
                        .map(|b| SubOverlayPart {
                            dst_x: b.dst_x,
                            dst_y: b.dst_y,
                            w: b.width as i32,
                            h: b.height as i32,
                            color: b.color,
                            alpha: b.alpha.as_ptr(),
                        })
                        .collect();
                    if let Err(err) = presenter.process_and_composite(
                        bgra_buf,
                        &mut width,
                        &mut height,
                        &parts,
                        sub_dim,
                    ) {
                        tracing::debug!(error = %err, "embedded frame+subtitle composite skipped");
                        return;
                    }
                } else {
                    *sub_dirty = false;
                    if let Err(err) =
                        presenter.process_and_composite(bgra_buf, &mut width, &mut height, &[], 1.0)
                    {
                        tracing::debug!(error = %err, "embedded frame process skipped");
                        return;
                    }
                }

                let raw_bytes = std::mem::take(bgra_buf);
                if let Some(rgba_buf) = RgbaImage::from_raw(width, height, raw_bytes) {
                    let ri = Arc::new(RenderImage::new(vec![ImgFrame::new(rgba_buf)]));
                    if let Ok(mut slot) = mailbox.lock() {
                        *slot = Some(MailboxUpdate::Frame(ri));
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn drain_cmds(
        first: Option<RenderCmd>,
        cmd_rx: &Receiver<RenderCmd>,
        backend: &mut PresenterBackend,
        ass: &mut Option<AssSubtitleEngine>,
        last_viewport: &mut ViewportSize,
        sub_visible: &mut bool,
        sub_scale: &mut f64,
        hdr_active: &mut bool,
        sub_dirty: &mut bool,
        last_pts_us: i64,
        sub_delay_ms: &mut i64,
    ) -> bool {
        let mut pending_resize: Option<ViewportSize> = None;
        let mut pending_clear = false;
        let mut redraw_subs = false;

        let ensure_ass_dims = |backend: &PresenterBackend, vp: ViewportSize| -> (u32, u32) {
            if let PresenterBackend::Embedded { last_sub_dims, .. } = backend
                && *last_sub_dims != (0, 0)
            {
                return *last_sub_dims;
            }
            (vp.phys_width, vp.phys_height)
        };

        let mut next = first.or_else(|| cmd_rx.try_recv().ok());
        while let Some(cmd) = next {
            match cmd {
                RenderCmd::Resize(vp) => pending_resize = Some(vp),
                RenderCmd::LoadSub { path, slot } => {
                    if ass.is_none() {
                        let (aw, ah) = ensure_ass_dims(backend, *last_viewport);
                        *ass = AssSubtitleEngine::new(aw, ah).ok();
                    }
                    if let Some(engine) = ass.as_mut() {
                        engine.set_font_scale(*sub_scale);
                        match engine.load_file(&path, slot) {
                            Ok(()) => {
                                tracing::info!(path = %path.display(), ?slot, "subtitle track loaded");
                                *sub_dirty = true;
                                redraw_subs = true;
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, path = %path.display(), "subtitle load failed");
                            }
                        }
                    }
                }
                RenderCmd::InitSubStream {
                    codec_private,
                    slot,
                } => {
                    if ass.is_none() {
                        let (aw, ah) = ensure_ass_dims(backend, *last_viewport);
                        *ass = AssSubtitleEngine::new(aw, ah).ok();
                    }
                    if let Some(engine) = ass.as_mut() {
                        engine.set_font_scale(*sub_scale);
                        if let Err(err) = engine.init_stream(&codec_private, slot) {
                            tracing::warn!(error = %err, "streaming subtitle init failed");
                        } else {
                            *sub_dirty = true;
                            redraw_subs = true;
                        }
                    }
                }
                RenderCmd::PushSubChunk {
                    data,
                    timecode_ms,
                    duration_ms,
                    slot,
                } => {
                    if let Some(engine) = ass.as_mut()
                        && engine.process_chunk(&data, timecode_ms, duration_ms, slot)
                    {
                        let cur_ms = (last_pts_us / 1_000) - *sub_delay_ms;
                        if timecode_ms <= cur_ms + 500 && cur_ms <= timecode_ms + duration_ms + 500
                        {
                            *sub_dirty = true;
                            redraw_subs = true;
                        }
                    }
                }
                RenderCmd::ClearSub(slot) => {
                    if let Some(engine) = ass.as_mut() {
                        engine.clear_slot(slot);
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                }
                RenderCmd::SetSubDelay(ms) => {
                    *sub_delay_ms = ms;
                    if let Some(engine) = ass.as_mut() {
                        engine.set_delay_ms(ms);
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                }
                RenderCmd::SetSubScale(scale) => {
                    *sub_scale = scale.clamp(0.25, 4.0);
                    if let Some(engine) = ass.as_mut() {
                        engine.set_font_scale(*sub_scale);
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                }
                RenderCmd::SetSubVisible(v) => {
                    if *sub_visible != v {
                        *sub_visible = v;
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                }
                RenderCmd::SetHdr(h) => {
                    if *hdr_active != h {
                        *hdr_active = h;
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                }
                RenderCmd::SetColorAdj(adj) => {
                    match backend {
                        PresenterBackend::Wayland(p) => p.set_color_adjustments(adj),
                        PresenterBackend::Embedded { presenter, .. } => {
                            presenter.set_color_adjustments(adj);
                        }
                    }
                    redraw_subs = true;
                }
                RenderCmd::SetGeometry(geom) => {
                    match backend {
                        PresenterBackend::Wayland(p) => p.set_geometry(geom),
                        PresenterBackend::Embedded { presenter, .. } => {
                            presenter.set_geometry(geom);
                        }
                    }
                    redraw_subs = true;
                }
                RenderCmd::SetBlur { enabled, rects } => {
                    match backend {
                        PresenterBackend::Wayland(p) => p.set_blur(enabled, &rects),
                        PresenterBackend::Embedded { presenter, .. } => {
                            presenter.set_blur(enabled, &rects);
                        }
                    }
                    redraw_subs = true;
                }
                RenderCmd::LoadShader(path) => match backend {
                    PresenterBackend::Wayland(p) => match std::fs::read_to_string(&path) {
                        Ok(src) => match p.load_user_shader(&src) {
                            Ok(()) => {
                                tracing::info!(path = %path.display(), "custom GLSL shader loaded");
                                redraw_subs = true;
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "shader compile failed");
                            }
                        },
                        Err(err) => tracing::warn!(error = %err, "failed to read shader file"),
                    },
                    PresenterBackend::Embedded { .. } => {
                        tracing::debug!("custom GLSL shaders require libplacebo Wayland presenter");
                    }
                },
                RenderCmd::Wake => {}
                RenderCmd::Clear => pending_clear = true,
                RenderCmd::Shutdown => return false,
            }
            next = cmd_rx.try_recv().ok();
        }

        if let Some(vp) = pending_resize
            && vp != *last_viewport
        {
            match backend {
                PresenterBackend::Wayland(p) => match p.resize_viewport(vp) {
                    Ok(()) => {
                        if let Some(engine) = ass.as_mut() {
                            engine.set_frame_size(vp.phys_width, vp.phys_height);
                        }
                        tracing::info!(
                            phys_w = vp.phys_width,
                            phys_h = vp.phys_height,
                            logical_w = vp.logical_width,
                            logical_h = vp.logical_height,
                            scale = vp.scale_factor,
                            "video subsurface resized"
                        );
                        *last_viewport = vp;
                        *sub_dirty = true;
                        redraw_subs = true;
                    }
                    Err(err) => tracing::warn!(error = %err, "video subsurface resize failed"),
                },
                PresenterBackend::Embedded { presenter, .. } => {
                    presenter.resize_viewport(vp);
                    *last_viewport = vp;
                    *sub_dirty = true;
                    redraw_subs = true;
                }
            }
        }
        if pending_clear {
            *sub_dirty = true;
            match backend {
                PresenterBackend::Wayland(p) => {
                    let _ = p.clear();
                }
                PresenterBackend::Embedded {
                    mailbox,
                    last_frame,
                    last_sub_dims,
                    ..
                } => {
                    *last_frame = None;
                    *last_sub_dims = (0, 0);
                    if let Ok(mut slot) = mailbox.lock() {
                        *slot = Some(MailboxUpdate::Clear);
                    }
                }
            }
        } else if redraw_subs {
            Self::render_with_subs(
                backend,
                ass,
                None,
                last_pts_us,
                *sub_visible,
                *hdr_active,
                sub_dirty,
            );
        }
        true
    }

    fn spawn(
        presenter: PlaceboWaylandPresenter,
        video_rx: Receiver<RawVideoFrame>,
        clock: Arc<MasterClock>,
        initial_viewport: ViewportSize,
        dropped_counter: Arc<AtomicU64>,
    ) -> Self {
        Self::spawn_with_backend(
            PresenterBackend::Wayland(presenter),
            video_rx,
            clock,
            initial_viewport,
            dropped_counter,
        )
    }

    fn spawn_embedded(
        presenter: EmbeddedFramePresenter,
        video_rx: Receiver<RawVideoFrame>,
        clock: Arc<MasterClock>,
        initial_viewport: ViewportSize,
        dropped_counter: Arc<AtomicU64>,
    ) -> (Self, FrameMailbox) {
        let mailbox: FrameMailbox = Arc::new(Mutex::new(None));
        let thread = Self::spawn_with_backend(
            PresenterBackend::Embedded {
                presenter,
                converter: VideoFrameConverter::new(),
                mailbox: Arc::clone(&mailbox),
                last_frame: None,
                last_sub_dims: (0, 0),
                bgra_buf: Vec::new(),
            },
            video_rx,
            clock,
            initial_viewport,
            dropped_counter,
        );
        (thread, mailbox)
    }

    fn spawn_with_backend(
        mut backend: PresenterBackend,
        video_rx: Receiver<RawVideoFrame>,
        clock: Arc<MasterClock>,
        initial_viewport: ViewportSize,
        dropped_counter: Arc<AtomicU64>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = bounded::<RenderCmd>(256);
        let handle = thread::Builder::new()
            .name("vl-present".into())
            .spawn(move || {
                let mut last_viewport = initial_viewport;
                let mut ass: Option<AssSubtitleEngine> = None;
                let mut sub_visible = true;
                let mut sub_scale = 1.0_f64;
                let mut sub_delay_ms = 0_i64;
                let mut hdr_active = false;
                let mut sub_dirty = true;
                let mut pacer = PresentPacer::new();
                let mut pending_frame: Option<RawVideoFrame> = None;
                let mut wake_cmd: Option<RenderCmd> = None;
                if let PresenterBackend::Wayland(ref mut p) = backend {
                    let _ = p.clear();
                }

                loop {
                    if !Self::drain_cmds(
                        wake_cmd.take(),
                        &cmd_rx,
                        &mut backend,
                        &mut ass,
                        &mut last_viewport,
                        &mut sub_visible,
                        &mut sub_scale,
                        &mut hdr_active,
                        &mut sub_dirty,
                        pacer.last_pts_us,
                        &mut sub_delay_ms,
                    ) {
                        return;
                    }

                    let (clk_epoch, _clk_pts) = clock.snapshot();
                    let playing = clock.is_playing();

                    if !playing {
                        pacer.clear_wall_fallback();
                        if let Some(frame) = pacer.poll_paused_frame(
                            clk_epoch,
                            &mut pending_frame,
                            || video_rx.try_recv().ok(),
                            |f| f.epoch,
                        ) {
                            pacer.mark_presented(frame.epoch, frame.pts_us);
                            Self::render_with_subs(
                                &mut backend,
                                &mut ass,
                                Some(&frame),
                                frame.pts_us,
                                sub_visible,
                                hdr_active,
                                &mut sub_dirty,
                            );
                        }
                        // Block cleanly while paused (waking instantly on Wake/resize/sub/clear).
                        wake_cmd = cmd_rx.recv_timeout(Duration::from_millis(8)).ok();
                        continue;
                    }

                    let frame = match pending_frame.take() {
                        Some(f) => f,
                        None => match video_rx.recv_timeout(Duration::from_millis(8)) {
                            Ok(f) => f,
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
                        },
                    };

                    let (clk_epoch, _clk_pts) = clock.snapshot();
                    if frame.epoch < clk_epoch {
                        continue;
                    }
                    if frame.epoch > clk_epoch {
                        pending_frame = Some(frame);
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }

                    if !pacer.is_fresh_epoch(frame.epoch) {
                        let wait_started = Instant::now();
                        let mut first_check = true;
                        let mut skip_frame = false;
                        let mut interrupted = false;
                        loop {
                            let decision = pacer.evaluate_step(
                                frame.epoch,
                                frame.pts_us,
                                &clock,
                                wait_started,
                                Instant::now(),
                                first_check,
                            );
                            first_check = false;
                            match decision {
                                PaceDecision::Present => break,
                                PaceDecision::Drop => {
                                    dropped_counter.fetch_add(1, Ordering::Relaxed);
                                    skip_frame = true;
                                    break;
                                }
                                PaceDecision::Interrupted => {
                                    interrupted = true;
                                    break;
                                }
                                PaceDecision::Wait(dur) => {
                                    if !Self::drain_cmds(
                                        None,
                                        &cmd_rx,
                                        &mut backend,
                                        &mut ass,
                                        &mut last_viewport,
                                        &mut sub_visible,
                                        &mut sub_scale,
                                        &mut hdr_active,
                                        &mut sub_dirty,
                                        pacer.last_pts_us,
                                        &mut sub_delay_ms,
                                    ) {
                                        return;
                                    }
                                    thread::sleep(dur);
                                }
                            }
                        }
                        if skip_frame {
                            continue;
                        }
                        if interrupted {
                            pacer.clear_wall_fallback();
                            if frame.epoch >= clock.epoch() {
                                pending_frame = Some(frame);
                            }
                            continue;
                        }
                    }

                    pacer.mark_presented(frame.epoch, frame.pts_us);
                    Self::render_with_subs(
                        &mut backend,
                        &mut ass,
                        Some(&frame),
                        frame.pts_us,
                        sub_visible,
                        hdr_active,
                        &mut sub_dirty,
                    );
                }
            })
            .expect("failed to spawn vl-present thread");

        Self {
            cmd_tx,
            handle: Some(handle),
        }
    }

    fn send(&self, cmd: RenderCmd) {
        let _ = self.cmd_tx.try_send(cmd);
    }
}

impl Drop for PresenterThread {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(RenderCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

enum ThumbReq {
    Open(PathBuf),
    Fetch { target_us: i64 },
    Shutdown,
}

struct ThumbResult {
    bucket_sec: i64,
    frame: ThumbnailFrame,
}

struct ThumbWorker {
    req_tx: Sender<ThumbReq>,
    res_rx: Receiver<ThumbResult>,
    handle: Option<JoinHandle<()>>,
}

impl ThumbWorker {
    fn spawn() -> Self {
        let (req_tx, req_rx) = bounded::<ThumbReq>(32);
        let (res_tx, res_rx) = bounded::<ThumbResult>(16);
        let handle = thread::Builder::new()
            .name("vl-thumb".into())
            .spawn(move || {
                let mut extractor: Option<ThumbnailExtractor> = None;
                while let Ok(first) = req_rx.recv() {
                    let mut latest_fetch: Option<i64> = None;
                    let mut next = Some(first);
                    while let Some(req) = next {
                        match req {
                            ThumbReq::Open(path) => {
                                extractor = ThumbnailExtractor::open(&path, 224, 120);
                                latest_fetch = None;
                            }
                            ThumbReq::Fetch { target_us } => {
                                latest_fetch = Some(target_us);
                            }
                            ThumbReq::Shutdown => return,
                        }
                        next = req_rx.try_recv().ok();
                    }
                    if let (Some(target_us), Some(ext)) = (latest_fetch, extractor.as_mut())
                        && let Some(frame) = ext.get_thumbnail(target_us)
                    {
                        let _ = res_tx.try_send(ThumbResult {
                            bucket_sec: target_us.max(0) / 1_000_000,
                            frame,
                        });
                    }
                }
            })
            .expect("failed to spawn vl-thumb thread");
        Self {
            req_tx,
            res_rx,
            handle: Some(handle),
        }
    }
}

impl Drop for ThumbWorker {
    fn drop(&mut self) {
        let _ = self.req_tx.try_send(ThumbReq::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Startup configuration passed from CLI flags into the GPUI window.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub initial_media: Option<MediaSource>,
    pub initial_theme: String,
    pub initial_shader: Option<PathBuf>,
    pub compare_path: Option<PathBuf>,
    pub iptv_path: Option<PathBuf>,
    pub beam_host: Option<String>,
    pub beam_join: Option<String>,
    pub beam_token: String,
    pub web_remote: Option<String>,
    pub web_token: Option<String>,
    pub ipc_rpc: Option<PathBuf>,
    pub force_first_run: bool,
    pub ext_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppView {
    Home,
    Player,
}

struct PlayerView {
    focus_handle: FocusHandle,
    app_view: AppView,
    home: crate::home_view::HomeViewState,
    registry: ThemeRegistry,
    theme_ids: Vec<String>,
    theme_index: usize,
    handle: PlaybackHandle,
    _audio: Option<AudioOutput>,
    audio_controls: Option<Arc<AudioControls>>,
    mpris_handle: mpris::MprisHandle,
    mpris_nav_rx: Receiver<mpris::MprisNav>,
    _mpris_thread: Option<JoinHandle<()>>,
    sleep_inhibitor: SleepInhibitor,
    _inhibit_thread: Option<JoinHandle<()>>,
    win_sleep_inhibitor: WinSleepInhibitor,
    last_sleep_inhibit: bool,
    settings: AppSettings,
    config_path: Option<PathBuf>,
    prefs_tab: PrefsTab,
    resume_prompt: Option<ResumePrompt>,
    pending_resume_us: Option<(PathBuf, i64)>,
    undo_seek: Option<UndoSeek>,
    sub_sync_tap: SubtitleSyncTap,
    bookmarks: Vec<Bookmark>,
    recent_files: Vec<LibraryEntry>,
    eq_gains_db: [f32; 18],
    palette_selected: usize,
    dock_tooltip: Option<(String, f32)>,
    dock_anchors: DockAnchors,
    context_menu_pos: Option<(f32, f32)>,
    hud_anim: f32,
    menu_anim: f32,
    eq_anim: f32,
    pl_anim: f32,
    lib_anim: f32,
    palette_anim: f32,
    modal_anim: f32,
    welcome_anim: f32,
    dropdown_anim: f32,
    ctx_anim: f32,
    resume_anim: f32,
    osd_anim: f32,
    tooltip_anim: f32,
    last_anim_tick: Instant,
    welcome_open: bool,
    is_default_player: bool,
    last_modal: Option<ModalKind>,
    last_menu: Option<TopMenu>,
    last_context_menu_pos: Option<(f32, f32)>,
    last_resume_pos_us: Option<i64>,
    auto_sub_tx: Sender<AutoSubEvent>,
    auto_sub_rx: Receiver<AutoSubEvent>,
    auto_sub_busy: bool,
    online_sub_tx: Sender<Result<Vec<crate::online::SubtitleHit>, String>>,
    online_sub_rx: Receiver<Result<Vec<crate::online::SubtitleHit>, String>>,
    online_sub_hits: Vec<crate::online::SubtitleHit>,
    online_sub_status: Option<String>,
    meta_tx: Sender<Option<crate::online::MediaMetadata>>,
    meta_rx: Receiver<Option<crate::online::MediaMetadata>>,
    media_metadata: Option<crate::online::MediaMetadata>,
    media_poster: Option<Arc<RenderImage>>,
    meta_loading: bool,
    meta_loading_started: Instant,
    paused_at: Option<Instant>,
    last_saved_window: (u32, u32, bool),
    next_sibling: Option<PathBuf>,
    up_next_dismissed_for: Option<PathBuf>,
    rec_started_at: Option<Instant>,
    rec_out_path: Option<PathBuf>,
    rec_size_bytes: u64,
    rec_size_checked_at: Instant,
    ipc_rx: Receiver<String>,
    _ipc_thread: Option<JoinHandle<()>>,
    video_rx: Option<Receiver<RawVideoFrame>>,
    presenter: Option<PresenterThread>,
    active_presenter_mode: Option<PresentationMode>,
    frame_mailbox: Option<FrameMailbox>,
    video_frame: Option<Arc<RenderImage>>,
    retired_video_frames: Vec<Arc<RenderImage>>,
    presenter_init_attempted: bool,
    last_viewport: Option<ViewportSize>,
    initial_shader: Option<PathBuf>,
    thumb_worker: ThumbWorker,
    compare_worker: Option<ThumbWorker>,
    compare_path: Option<PathBuf>,
    compare_frame: Option<Arc<RenderImage>>,
    app_icon: Option<Arc<RenderImage>>,
    compare_last_bucket: Option<i64>,
    compare_split: f32,
    wave_rx: Receiver<Vec<f32>>,
    wave_tx: Sender<Vec<f32>>,
    waveform: Vec<f32>,
    library: Option<MediaLibrary>,
    library_open: bool,
    library_query: String,
    library_playlist: SmartPlaylist,
    library_rows: Vec<LibraryEntry>,
    expanded_archive: Option<(PathBuf, Vec<ArchiveEntryInfo>)>,
    peek_summary: Option<String>,
    probe_sup: Option<ProbeSupervisor>,
    eq_open: bool,
    eq_preset: EqPreset,
    compressor_on: bool,
    color_adj: ColorAdjustments,
    ab_start_us: Option<i64>,
    ab_end_us: Option<i64>,
    recorder: Option<StreamRecorder>,
    iptv_channels: Vec<IptvChannel>,
    beam_host: Option<BeamHost>,
    beam_rx: Option<Receiver<BeamMessage>>,
    _beam_thread: Option<JoinHandle<()>>,
    web_state: Option<Arc<Mutex<WebRemoteState>>>,
    _web_thread: Option<JoinHandle<()>>,
    _rpc_thread: Option<JoinHandle<()>>,
    tabs: Vec<MediaTab>,
    active_tab: usize,
    has_video_track: bool,
    hud: HudModel,
    palette: CommandPalette,
    palette_open: bool,
    palette_query: String,
    inspector_open: bool,
    state: PlaybackState,
    position_us: i64,
    duration_us: Option<i64>,
    volume: f32,
    muted: bool,
    speed: f64,
    sub_visible: bool,
    stats: NerdStats,
    last_error: Option<String>,
    osd_message: Option<(String, Instant)>,
    seek_bar_width: f32,
    seek_bar_left: f32,
    scrub_drag_origin_x: Option<f32>,
    last_drag_seek_at: Option<Instant>,
    hover_us: Option<i64>,
    hover_x: f32,
    hover_thumb: Option<(i64, Arc<RenderImage>)>,
    last_thumb_req_bucket: Option<i64>,
    pending_sub_loads: Vec<(PathBuf, SubtitleSlot)>,
    // VLC-class menus, modals, playlist, geometry, and track controls.
    open_menu: Option<TopMenu>,
    active_modal: Option<ModalKind>,
    effects_tab: EffectsTab,
    always_show_hud: bool,
    show_menu_bar: bool,
    minimal_ui: bool,
    dialog_tx: Sender<DialogResult>,
    dialog_rx: Receiver<DialogResult>,
    last_probe: Option<MediaProbeResult>,
    active_audio_track: Option<TrackId>,
    active_video_track: Option<TrackId>,
    active_sub_track: Option<TrackId>,
    audio_delay_ms: i32,
    sub_scale: f64,
    stereo_mode: StereoMode,
    video_geom: VideoGeometry,
    playlist: Vec<MediaSource>,
    playlist_index: usize,
    playlist_open: bool,
    repeat_mode: RepeatMode,
    shuffle: bool,
    modal_input: String,
    convert_profile: TranscodeProfile,
    volume_bar_left: f32,
    volume_bar_width: f32,
    dragging_volume: bool,
    last_canvas_click: Option<Instant>,
    last_seek_epoch: SeekEpoch,
    live_sub_rx: Receiver<LiveSubEvent>,
    active_live_sub_gen: Option<u64>,
    preferred_gpu_vendor: Arc<AtomicU32>,
    present_dropped: Arc<AtomicU64>,
    last_pos_notify_at: Instant,
    last_mpris_update_at: Instant,
    last_blur_sent: (bool, Vec<BlurRect>),
    measured_dropdowns: [BlurBoundsSlot; 8],
    measured_modal: BlurBoundsSlot,
    measured_welcome: BlurBoundsSlot,
    measured_playlist: BlurBoundsSlot,
    measured_eq: BlurBoundsSlot,
    measured_library: BlurBoundsSlot,
    measured_context_menu: BlurBoundsSlot,
    measured_resume: BlurBoundsSlot,
    #[allow(dead_code)]
    props: Arc<vl_core::PropertyStore>,
    #[allow(dead_code)]
    slots: Arc<std::sync::Mutex<vl_plugin::SlotHost>>,
    luau_host: Arc<vl_plugin::LuauHost>,
    ipc_server: Option<crate::ipc::IpcServer>,
}

impl PlayerView {
    fn new(mut registry: ThemeRegistry, opts: LaunchOptions, cx: &mut Context<Self>) -> Self {
        let config_path = AppSettings::default_config_path();
        let settings = config_path
            .as_deref()
            .map(AppSettings::load_from)
            .unwrap_or_default();
        let initial_theme = if opts.initial_theme != "graphite" {
            opts.initial_theme.as_str()
        } else {
            settings.theme.as_str()
        };
        let initial_media = opts.initial_media;
        let (app_view, home_initial_dir, initial_media) = match initial_media {
            Some(MediaSource::LocalFile(ref p)) if p.is_dir() => (AppView::Home, p.clone(), None),
            Some(other) => (
                AppView::Player,
                crate::home_view::default_home_dir(),
                Some(other),
            ),
            None => (AppView::Home, crate::home_view::default_home_dir(), None),
        };
        let home = crate::home_view::HomeViewState::new(home_initial_dir);
        let initial_shader = opts.initial_shader;
        let compare_path = opts.compare_path;
        if let Some(user_dir) = ThemeRegistry::user_themes_dir() {
            let _ = registry.load_user_dir(&user_dir);
        }
        let theme_ids: Vec<String> = registry.list().iter().map(|t| t.id()).collect();
        let theme_index = theme_ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(initial_theme))
            .unwrap_or(0);

        let (video_tx, video_rx) = bounded::<RawVideoFrame>(12);
        let (live_sub_tx, live_sub_rx) = bounded::<LiveSubEvent>(128);
        let (auto_sub_tx, auto_sub_rx) = bounded::<AutoSubEvent>(16);
        let (online_sub_tx, online_sub_rx) =
            bounded::<Result<Vec<crate::online::SubtitleHit>, String>>(8);
        let (meta_tx, meta_rx) = bounded::<Option<crate::online::MediaMetadata>>(8);
        let welcome_open = opts.force_first_run || !settings.first_run_complete;
        let is_default_player = desktop_install::is_default_video_player();
        let preferred_gpu_vendor = Arc::new(AtomicU32::new(0));
        let present_dropped = Arc::new(AtomicU64::new(0));
        let clock = Arc::new(MasterClock::new());
        let props = Arc::new(vl_core::PropertyStore::new());
        let slots = Arc::new(std::sync::Mutex::new(vl_plugin::SlotHost::new()));
        let luau_host = Arc::new(vl_plugin::LuauHost::spawn(
            Arc::clone(&props),
            Arc::clone(&slots),
        ));
        if let Some(cfg_dir) = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                #[cfg(target_os = "windows")]
                {
                    std::env::var_os("APPDATA")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
                }
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|h| PathBuf::from(h).join(".config"))
            })
        {
            let ext_root = cfg_dir.join("veela").join("extensions");
            if ext_root.is_dir() {
                luau_host.scan_dir(ext_root);
            }
        }
        if let Some(extra) = opts.ext_dir {
            luau_host.scan_dir(extra);
        }
        let ipc_server = crate::ipc::IpcServer::start(
            Arc::clone(&props),
            crate::ipc::IpcServer::default_socket_path(),
        );

        let (audio_out, audio_fmt, audio_ctrls, audio_prod) =
            match AudioOutput::open_default(Arc::clone(&clock)) {
                Ok((out, prod)) => {
                    let fmt = out.format();
                    let ctrls = Arc::clone(out.controls());
                    (Some(out), fmt, Some(ctrls), Some(prod))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "continuing without live audio output");
                    (None, AudioFormat::default(), None, None)
                }
            };

        let mut engine = FfmpegEngine::new(
            FfmpegConfig::default(),
            Arc::clone(&clock),
            video_tx,
            audio_fmt,
            audio_ctrls.clone(),
            audio_prod,
        );
        engine.set_live_sub_sender(live_sub_tx);
        engine.set_preferred_gpu_vendor(Arc::clone(&preferred_gpu_vendor));
        let handle =
            PlaybackCoordinator::spawn_with_clock(engine, clock, CoordinatorConfig::default());

        let (mpris_handle, mpris_nav_rx, mpris_thread) =
            mpris::spawn_mpris(handle.command_sender());
        let (sleep_inhibitor, inhibit_thread) = inhibit::spawn_sleep_inhibitor();
        let (ipc_tx, ipc_rx) = bounded::<String>(16);
        let ipc_thread = ipc::start_ipc_server(ipc_tx);
        let rpc_thread = opts
            .ipc_rpc
            .as_deref()
            .and_then(|sock| start_rpc_server(sock, handle.command_sender()));

        let iptv_channels = opts
            .iptv_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| parse_m3u(&text))
            .unwrap_or_default();

        let beam_host = opts.beam_host.as_deref().and_then(|bind| {
            match BeamHost::bind(bind, "veela Room".into(), &opts.beam_token) {
                Ok(h) => {
                    tracing::info!(addr = %h.local_addr(), "Beam watch-party host started");
                    Some(h)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start Beam host");
                    None
                }
            }
        });

        let (beam_rx, beam_thread) = if let Some(ref join_addr) = opts.beam_join {
            let (btx, brx) = bounded::<BeamMessage>(16);
            let addr = join_addr.clone();
            let tok = opts.beam_token.clone();
            let jh = thread::Builder::new()
                .name("vl-beam-guest".into())
                .spawn(move || {
                    if let Ok((mut reader, room)) = beam::join_beam_room(&addr, &tok, "guest") {
                        tracing::info!(room = %room, "joined Beam watch-party room");
                        while let Ok(msg) = beam::recv_beam_msg(&mut reader) {
                            let _ = btx.try_send(msg);
                        }
                    }
                })
                .ok();
            (Some(brx), jh)
        } else {
            (None, None)
        };

        let (web_state, web_thread) = if let Some(ref bind) = opts.web_remote {
            let st = Arc::new(Mutex::new(WebRemoteState::default()));
            match start_web_remote(
                WebRemoteConfig {
                    bind_addr: bind.clone(),
                    auth_token: opts.web_token.clone(),
                },
                Arc::clone(&st),
                handle.command_sender(),
            ) {
                Ok((addr, jh)) => {
                    tracing::info!(url = %format!("http://{addr}/"), "LAN Web Remote active");
                    (Some(st), Some(jh))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start LAN Web Remote");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        let (wave_tx, wave_rx) = bounded::<Vec<f32>>(4);
        let thumb_worker = ThumbWorker::spawn();
        let compare_worker = compare_path.as_ref().map(|p| {
            let w = ThumbWorker::spawn();
            let _ = w.req_tx.try_send(ThumbReq::Open(p.clone()));
            w
        });

        let library = MediaLibrary::default_db_path().and_then(|p| MediaLibrary::open(&p).ok());
        let library_rows = library
            .as_ref()
            .and_then(|l| l.list_playlist(SmartPlaylist::All, 200).ok())
            .unwrap_or_default();
        let recent_files = library
            .as_ref()
            .and_then(|l| l.list_recent(10).ok())
            .unwrap_or_default();
        let probe_sup = ProbeSupervisor::discover();

        let eq_gains_db = settings.eq_custom_gains_db;
        if let Some(ref ctrl) = audio_ctrls
            && eq_gains_db.iter().any(|g| g.abs() >= 0.05)
        {
            ctrl.set_eq_gains(&eq_gains_db);
        }

        let mut tabs = vec![MediaTab::empty()];
        let mut playlist = Vec::new();
        let mut pending_sub_loads = Vec::new();
        let mut initial_speed = 1.0_f64;
        let mut pending_resume_us: Option<(PathBuf, i64)> = None;
        let mut next_sibling: Option<PathBuf> = None;
        if let Some(src) = initial_media {
            playlist.push(src.clone());
            tabs[0].source = Some(src.clone());
            tabs[0].title = file_label(&src);
            let mut auto_resume_us = 0_i64;
            if let MediaSource::LocalFile(ref p) = src {
                if settings.auto_load_next_sibling {
                    let upcoming = discover_next_episodes(p, 50);
                    next_sibling = upcoming.first().cloned();
                    for ep in upcoming {
                        let s = MediaSource::LocalFile(ep);
                        if !playlist.iter().any(|existing| existing == &s) {
                            playlist.push(s);
                        }
                    }
                }
                let _ = thumb_worker.req_tx.try_send(ThumbReq::Open(p.clone()));
                if let Some(mem) = library
                    .as_ref()
                    .and_then(|l| l.load_memory(&p.to_string_lossy()).ok())
                    .flatten()
                {
                    if ResumePrompt::should_offer(mem.resume_us, None, settings.resume_mode) {
                        match settings.resume_mode {
                            ResumeMode::Auto => auto_resume_us = mem.resume_us,
                            ResumeMode::Ask => pending_resume_us = Some((p.clone(), mem.resume_us)),
                            ResumeMode::Off => {}
                        }
                    }
                    tabs[0].sub_delay_ms = mem.sub_delay_ms;
                    initial_speed = mem.speed.clamp(0.1, 16.0);
                    if let Some(s1) = mem.primary_sub.map(PathBuf::from).filter(|x| x.is_file()) {
                        tabs[0].primary_sub = Some(s1.clone());
                        pending_sub_loads.push((s1, SubtitleSlot::Primary));
                    }
                    if let Some(s2) = mem.secondary_sub.map(PathBuf::from).filter(|x| x.is_file()) {
                        tabs[0].secondary_sub = Some(s2.clone());
                        pending_sub_loads.push((s2, SubtitleSlot::Secondary));
                    }
                }
                if tabs[0].primary_sub.is_none()
                    && let Some(sub) = discover_sidecar_subtitles(p).into_iter().next()
                {
                    tabs[0].primary_sub = Some(sub.clone());
                    pending_sub_loads.push((sub, SubtitleSlot::Primary));
                }
            }
            if (initial_speed - 1.0).abs() > 0.01 {
                let _ = handle.send(PlaybackCommand::SetSpeed(initial_speed));
            }
            let _ = handle.send(PlaybackCommand::Open {
                source: src,
                auto_play: true,
                start_us: auto_resume_us,
            });
        }

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let keep_going = this.update(cx, |view, cx| {
                    if view.poll_events_and_hud() {
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        let focus_handle = cx.focus_handle();
        let palette = Self::build_palette(&registry);
        let (dialog_tx, dialog_rx) = bounded::<DialogResult>(32);

        let initial_volume = settings.default_volume.clamp(0.0, 2.0);
        let initial_muted = settings.muted;
        if let Some(ref ctrl) = audio_ctrls {
            ctrl.set_volume(initial_volume);
            ctrl.set_muted(initial_muted);
        }
        let _ = handle.send(PlaybackCommand::SetVolume(initial_volume));
        let _ = handle.send(PlaybackCommand::SetMuted(initial_muted));

        Self {
            focus_handle,
            app_view,
            home,
            registry,
            theme_ids,
            theme_index,
            handle,
            _audio: audio_out,
            audio_controls: audio_ctrls,
            mpris_handle,
            mpris_nav_rx,
            _mpris_thread: mpris_thread,
            sleep_inhibitor,
            _inhibit_thread: inhibit_thread,
            win_sleep_inhibitor: WinSleepInhibitor::new(),
            last_sleep_inhibit: false,
            settings,
            config_path,
            prefs_tab: PrefsTab::General,
            resume_prompt: None,
            pending_resume_us,
            undo_seek: None,
            sub_sync_tap: SubtitleSyncTap::default(),
            bookmarks: Vec::new(),
            recent_files,
            eq_gains_db,
            palette_selected: 0,
            dock_tooltip: None,
            dock_anchors: DockAnchors::default(),
            context_menu_pos: None,
            hud_anim: 1.0,
            menu_anim: 1.0,
            eq_anim: 0.0,
            pl_anim: 0.0,
            lib_anim: 0.0,
            palette_anim: 0.0,
            modal_anim: 0.0,
            welcome_anim: if welcome_open { 1.0 } else { 0.0 },
            dropdown_anim: 0.0,
            ctx_anim: 0.0,
            resume_anim: 0.0,
            osd_anim: 0.0,
            tooltip_anim: 0.0,
            last_anim_tick: Instant::now(),
            welcome_open,
            is_default_player,
            last_modal: None,
            last_menu: None,
            last_context_menu_pos: None,
            last_resume_pos_us: None,
            auto_sub_tx,
            auto_sub_rx,
            auto_sub_busy: false,
            online_sub_tx,
            online_sub_rx,
            online_sub_hits: Vec::new(),
            online_sub_status: None,
            meta_tx,
            meta_rx,
            media_metadata: None,
            media_poster: None,
            meta_loading: false,
            meta_loading_started: Instant::now(),
            paused_at: None,
            last_saved_window: (0, 0, false),
            next_sibling,
            up_next_dismissed_for: None,
            rec_started_at: None,
            rec_out_path: None,
            rec_size_bytes: 0,
            rec_size_checked_at: Instant::now(),
            ipc_rx,
            _ipc_thread: ipc_thread,
            video_rx: Some(video_rx),
            presenter: None,
            active_presenter_mode: None,
            frame_mailbox: None,
            video_frame: None,
            retired_video_frames: Vec::new(),
            presenter_init_attempted: false,
            last_viewport: None,
            initial_shader,
            thumb_worker,
            compare_worker,
            compare_path,
            compare_frame: None,
            app_icon: load_app_icon(),
            compare_last_bucket: None,
            compare_split: 0.5,
            wave_rx,
            wave_tx,
            waveform: Vec::new(),
            library,
            library_open: false,
            library_query: String::new(),
            library_playlist: SmartPlaylist::All,
            library_rows,
            expanded_archive: None,
            peek_summary: None,
            probe_sup,
            eq_open: false,
            eq_preset: EqPreset::Flat,
            compressor_on: false,
            color_adj: ColorAdjustments::default(),
            ab_start_us: None,
            ab_end_us: None,
            recorder: None,
            iptv_channels,
            beam_host,
            beam_rx,
            _beam_thread: beam_thread,
            web_state,
            _web_thread: web_thread,
            _rpc_thread: rpc_thread,
            tabs,
            active_tab: 0,
            has_video_track: true,
            hud: HudModel::new(2_200),
            palette,
            palette_open: false,
            palette_query: String::new(),
            inspector_open: false,
            state: PlaybackState::Idle,
            position_us: 0,
            duration_us: None,
            volume: initial_volume,
            muted: initial_muted,
            speed: initial_speed,
            sub_visible: true,
            stats: NerdStats::default(),
            last_error: None,
            osd_message: None,
            seek_bar_width: 480.0,
            seek_bar_left: 0.0,
            scrub_drag_origin_x: None,
            last_drag_seek_at: None,
            hover_us: None,
            hover_x: 0.0,
            hover_thumb: None,
            last_thumb_req_bucket: None,
            pending_sub_loads,
            open_menu: None,
            active_modal: None,
            effects_tab: EffectsTab::Audio,
            always_show_hud: false,
            show_menu_bar: true,
            minimal_ui: false,
            dialog_tx,
            dialog_rx,
            last_probe: None,
            active_audio_track: None,
            active_video_track: None,
            active_sub_track: None,
            audio_delay_ms: 0,
            sub_scale: 1.0,
            stereo_mode: StereoMode::Stereo,
            video_geom: VideoGeometry::default(),
            playlist,
            playlist_index: 0,
            playlist_open: false,
            repeat_mode: RepeatMode::Off,
            shuffle: false,
            modal_input: String::new(),
            convert_profile: TranscodeProfile::H264Mp4,
            volume_bar_left: 0.0,
            volume_bar_width: 72.0,
            dragging_volume: false,
            last_canvas_click: None,
            last_seek_epoch: SeekEpoch(0),
            live_sub_rx,
            active_live_sub_gen: None,
            preferred_gpu_vendor,
            present_dropped,
            last_pos_notify_at: Instant::now(),
            last_mpris_update_at: Instant::now(),
            last_blur_sent: (true, Vec::new()),
            measured_dropdowns: new_dropdown_slots(),
            measured_modal: new_blur_slot(),
            measured_welcome: new_blur_slot(),
            measured_playlist: new_blur_slot(),
            measured_eq: new_blur_slot(),
            measured_library: new_blur_slot(),
            measured_context_menu: new_blur_slot(),
            measured_resume: new_blur_slot(),
            props,
            slots,
            luau_host,
            ipc_server,
        }
    }

    fn build_palette(registry: &ThemeRegistry) -> CommandPalette {
        let mut palette = CommandPalette::with_defaults();
        let extra = [
            ("media.open", "Open File…", "Media", Some("Ctrl+O")),
            (
                "media.open_playlist",
                "Add Files to Playlist…",
                "Media",
                None,
            ),
            (
                "media.network",
                "Open Network Stream…",
                "Media",
                Some("Ctrl+U"),
            ),
            ("media.folder", "Open Folder…", "Media", None),
            ("media.archive", "Open Archive (.zip/.tar)…", "Media", None),
            ("media.convert", "Convert / Save…", "Media", None),
            ("media.quit", "Quit veela", "Media", Some("Ctrl+Q")),
            ("playback.jump", "Jump to Time…", "Playback", Some("Ctrl+G")),
            (
                "playback.prev",
                "Previous in Playlist",
                "Playback",
                Some("P"),
            ),
            ("playback.next", "Next in Playlist", "Playback", Some("N")),
            (
                "playback.repeat",
                "Cycle Repeat Mode",
                "Playback",
                Some("R"),
            ),
            ("playback.shuffle", "Toggle Shuffle", "Playback", None),
            (
                "playlist.toggle",
                "Toggle Playlist Panel",
                "View",
                Some("Ctrl+P"),
            ),
            ("sub.add_file", "Add Subtitle File…", "Subtitles", None),
            ("sub.toggle", "Toggle Subtitles", "Subtitles", Some("V")),
            (
                "sub.delay_minus",
                "Subtitle Delay -50 ms",
                "Subtitles",
                Some("Z"),
            ),
            (
                "sub.delay_plus",
                "Subtitle Delay +50 ms",
                "Subtitles",
                Some("X"),
            ),
            ("sub.clear", "Clear All Subtitles", "Subtitles", None),
            (
                "sub.download_online",
                "Download Subtitles Online…",
                "Subtitles",
                None,
            ),
            (
                "sub.generate",
                "Generate Subtitles (Whisper)…",
                "Subtitles",
                None,
            ),
            ("tab.new", "New Tab", "Tabs", Some("Ctrl+N")),
            ("tab.next", "Next Tab", "Tabs", Some("Ctrl+Tab")),
            ("tab.close", "Close Tab", "Tabs", Some("Ctrl+W")),
            (
                "theme.reload",
                "Reload User Themes",
                "Appearance",
                Some("Ctrl+Shift+R"),
            ),
            (
                "library.toggle",
                "Toggle Library Drawer",
                "Library",
                Some("Ctrl+L"),
            ),
            (
                "audio.eq",
                "Toggle 18-Band Audio EQ",
                "Audio",
                Some("Ctrl+E"),
            ),
            ("audio.compressor", "Toggle Night Compressor", "Audio", None),
            ("audio.delay_minus", "Audio Delay -50 ms", "Audio", None),
            ("audio.delay_plus", "Audio Delay +50 ms", "Audio", None),
            (
                "video.snapshot",
                "Save PNG Snapshot",
                "Video",
                Some("Shift+S"),
            ),
            ("video.color_reset", "Color: Reset", "Video", None),
            ("video.color_cinema", "Color: Cinema Pop", "Video", None),
            ("video.color_vivid", "Color: Vivid", "Video", None),
            (
                "playback.ab_clear",
                "Clear A-B Loop",
                "Playback",
                Some("\\"),
            ),
            (
                "tools.effects",
                "Effects & Filters / Track Sync…",
                "Tools",
                None,
            ),
            (
                "tools.media_info",
                "Media & Codec Info…",
                "Tools",
                Some("Ctrl+J"),
            ),
            (
                "tools.record",
                "Toggle Lossless Recording",
                "Tools",
                Some("Shift+R"),
            ),
            (
                "tools.export_clip",
                "Export A-B Clip (Lossless)",
                "Tools",
                None,
            ),
            ("tools.export_gif", "Export A-B Clip (GIF)", "Tools", None),
            ("tools.preferences", "Preferences…", "Tools", Some("Ctrl+,")),
            (
                "tools.clear_cache",
                "Clear Thumbnail & Poster Cache",
                "Tools",
                None,
            ),
            (
                "playback.bookmark_add",
                "Add Bookmark",
                "Playback",
                Some("Ctrl+B"),
            ),
            (
                "playback.undo_seek",
                "Undo Last Seek",
                "Playback",
                Some("Ctrl+Z"),
            ),
            (
                "sub.sync_heard",
                "Subtitle Sync: Heard Audio",
                "Subtitles",
                Some("G"),
            ),
            (
                "sub.sync_seen",
                "Subtitle Sync: Saw Subtitle",
                "Subtitles",
                Some("H"),
            ),
            (
                "view.minimal",
                "Toggle Minimal Interface",
                "View",
                Some("Ctrl+H"),
            ),
            (
                "view.always_hud",
                "Toggle Always Show Controls",
                "View",
                None,
            ),
            ("help.shortcuts", "Keyboard Shortcuts", "Help", None),
            ("help.about", "About veela", "Help", None),
        ];
        for (id, label, cat, key) in extra {
            let kw = match id {
                "tools.preferences" => "settings config options prefs language resume",
                "sub.add_file" => "cc subs captions srt ass vtt load",
                "sub.toggle" => "cc subs captions hide show",
                "sub.sync_heard" | "sub.sync_seen" => "cc sync delay offset timing",
                "audio.eq" => "equalizer bass treble sound dsp",
                "video.snapshot" => "screenshot capture frame png photo",
                "tools.record" => "rec capture save stream",
                "tools.media_info" => "codec resolution bitrate streams stats",
                "playlist.toggle" => "queue list files next prev",
                "library.toggle" => "browse search index fts",
                "playback.bookmark_add" => "pin marker favorite save position",
                "playback.undo_seek" => "back return previous jump",
                "view.minimal" => "zen clean hide bars",
                _ => "",
            };
            palette.push(CommandAction::new(id, label, cat, key).with_keywords(kw));
        }
        for t in registry.list() {
            palette.push(
                CommandAction::new(
                    format!("theme.set.{}", t.id()),
                    format!("Theme: {}", t.name),
                    "Appearance",
                    None,
                )
                .with_keywords("skin color dark light palette"),
            );
        }
        palette
    }

    fn save_settings(&self) {
        if let Some(ref p) = self.config_path {
            let _ = self.settings.save_to(p);
        }
    }

    fn persist_volume(&mut self) {
        self.settings.default_volume = self.volume.clamp(0.0, 2.0);
        self.settings.muted = self.muted;
        self.save_settings();
    }

    fn refresh_recent_and_bookmarks(&mut self) {
        let Some(ref lib) = self.library else {
            return;
        };
        if let Ok(rec) = lib.list_recent(10) {
            self.recent_files = rec;
        }
        let active_path = self.tabs.get(self.active_tab).and_then(|t| match t.source {
            Some(MediaSource::LocalFile(ref p)) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        });
        self.bookmarks = active_path
            .as_deref()
            .and_then(|p| lib.list_bookmarks(p).ok())
            .unwrap_or_default();
    }

    fn add_bookmark_at_current(&mut self) {
        let Some(ref lib) = self.library else {
            self.show_osd("Library unavailable");
            return;
        };
        let Some(MediaSource::LocalFile(path)) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.source.clone())
        else {
            self.show_osd("Bookmarks require a local file");
            return;
        };
        let label = format!("Bookmark @ {}", format_timecode(self.position_us));
        if lib
            .add_bookmark(&path.to_string_lossy(), self.position_us, &label)
            .is_ok()
        {
            self.refresh_recent_and_bookmarks();
            self.show_osd(format!("Saved {label}"));
        }
    }

    fn record_seek_undo(&mut self, target_us: i64) {
        if (target_us - self.position_us).abs() >= UndoSeek::MIN_JUMP_US {
            self.undo_seek = Some(UndoSeek::new(self.position_us));
        }
    }

    fn undo_last_seek(&mut self) {
        if let Some(undo) = self.undo_seek.take() {
            let _ = self.handle.send(PlaybackCommand::SeekTo {
                target_us: undo.prev_pos_us,
                mode: SeekMode::Exact,
            });
            self.show_osd(format!(
                "Undid seek → {}",
                format_timecode(undo.prev_pos_us)
            ));
        }
    }

    fn sync_sleep_inhibit(&mut self) {
        let want = self.settings.inhibit_sleep
            && self.state == PlaybackState::Playing
            && self.has_video_track;
        if want != self.last_sleep_inhibit {
            self.last_sleep_inhibit = want;
            self.sleep_inhibitor.set_inhibited(want);
            self.win_sleep_inhibitor.set_inhibited(want);
        }
    }

    fn rebuild_palette_dynamic(&mut self) {
        for p in [
            "dyn.atrack.",
            "dyn.vtrack.",
            "dyn.strack.",
            "dyn.chap.",
            "dyn.bm.",
            "dyn.recent.",
        ] {
            self.palette.retain_not_prefix(p);
        }
        if let Some(ref probe) = self.last_probe {
            for t in &probe.audio_tracks {
                let lang = t.language.as_deref().unwrap_or("und");
                self.palette.push(
                    CommandAction::new(
                        format!("dyn.atrack.{}", t.id.0),
                        format!(
                            "Audio Track #{}: {} ({})",
                            t.id.0,
                            t.title.as_deref().unwrap_or(lang),
                            t.codec
                        ),
                        "Tracks",
                        None,
                    )
                    .with_keywords(format!("audio language sound track {lang} {}", t.codec)),
                );
            }
            for t in &probe.video_tracks {
                self.palette.push(
                    CommandAction::new(
                        format!("dyn.vtrack.{}", t.id.0),
                        format!(
                            "Video Track #{}: {} {}×{}",
                            t.id.0, t.codec, t.width, t.height
                        ),
                        "Tracks",
                        None,
                    )
                    .with_keywords(format!("video stream resolution {}", t.codec)),
                );
            }
            for t in &probe.subtitle_tracks {
                let lang = t.language.as_deref().unwrap_or("und");
                self.palette.push(
                    CommandAction::new(
                        format!("dyn.strack.{}", t.id.0),
                        format!(
                            "Subtitle #{}: {} ({:?})",
                            t.id.0,
                            t.title.as_deref().unwrap_or(lang),
                            t.format
                        ),
                        "Subtitles",
                        None,
                    )
                    .with_keywords(format!("sub subtitle cc language {lang}")),
                );
            }
            for (i, ch) in probe.chapters.iter().take(40).enumerate() {
                self.palette.push(
                    CommandAction::new(
                        format!("dyn.chap.{i}"),
                        format!("Chapter {}: {}", format_timecode(ch.start_us), ch.title),
                        "Chapters",
                        None,
                    )
                    .with_keywords(format!("jump seek skip chapter {}", ch.title)),
                );
            }
        }
        for bm in self.bookmarks.iter().take(20) {
            self.palette.push(
                CommandAction::new(
                    format!("dyn.bm.{}", bm.position_us),
                    format!(
                        "Bookmark: {} ({})",
                        bm.label,
                        format_timecode(bm.position_us)
                    ),
                    "Bookmarks",
                    None,
                )
                .with_keywords(format!("marker pin jump {}", bm.label)),
            );
        }
        for (i, rec) in self.recent_files.iter().take(10).enumerate() {
            self.palette.push(
                CommandAction::new(
                    format!("dyn.recent.{i}"),
                    format!("Recent: {}", rec.title),
                    "Recent Files",
                    None,
                )
                .with_keywords(format!("open history recent {}", rec.path)),
            );
        }
    }

    fn show_osd(&mut self, msg: impl Into<String>) {
        self.osd_message = Some((msg.into(), Instant::now() + Duration::from_millis(1_500)));
    }

    fn current_theme(&self) -> &Theme {
        let id = self
            .theme_ids
            .get(self.theme_index)
            .map(String::as_str)
            .unwrap_or("graphite");
        self.registry
            .get(id)
            .or_else(|| self.registry.list().first().copied())
            .expect("built-in themes loaded")
    }

    fn cycle_theme(&mut self) {
        if !self.theme_ids.is_empty() {
            self.theme_index = (self.theme_index + 1) % self.theme_ids.len();
            if let Some(id) = self.theme_ids.get(self.theme_index).cloned() {
                self.settings.theme = id;
                self.save_settings();
            }
            let name = self.current_theme().name.clone();
            self.show_osd(format!("Theme: {name}"));
        }
    }

    fn reload_themes(&mut self) {
        let active_id = self
            .theme_ids
            .get(self.theme_index)
            .cloned()
            .unwrap_or_else(|| "graphite".into());
        match self.registry.reload() {
            Ok(count) => {
                self.theme_ids = self.registry.list().iter().map(|t| t.id()).collect();
                self.theme_index = self
                    .theme_ids
                    .iter()
                    .position(|id| id == &active_id)
                    .unwrap_or(0);
                self.palette = Self::build_palette(&self.registry);
                self.show_osd(format!("Reloaded themes ({count} user)"));
            }
            Err(err) => {
                self.show_osd(format!("Theme reload failed: {err}"));
            }
        }
    }

    fn ensure_presenter(&mut self, window: &Window) {
        let vp_px = window.viewport_size();
        let scale = window.scale_factor();
        let viewport =
            ViewportSize::from_logical(f32::from(vp_px.width), f32::from(vp_px.height), scale);

        if !self.presenter_init_attempted {
            self.presenter_init_attempted = true;
            if let (Ok(dh), Ok(wh)) = (
                HasDisplayHandle::display_handle(window),
                HasWindowHandle::window_handle(window),
            ) {
                match (dh.as_raw(), wh.as_raw()) {
                    (RawDisplayHandle::Wayland(wld), RawWindowHandle::Wayland(wlw)) => {
                        if let Some(video_rx) = self.video_rx.take() {
                            #[allow(unsafe_code)]
                            match unsafe {
                                PlaceboWaylandPresenter::new_wayland(
                                    wld.display.as_ptr(),
                                    wlw.surface.as_ptr(),
                                    viewport,
                                )
                            } {
                                Ok(presenter) => {
                                    let has_vp = presenter.has_viewporter();
                                    let gpu_vendor = presenter.gpu_vendor_id();
                                    let gpu_name = presenter.gpu_name();
                                    self.preferred_gpu_vendor
                                        .store(gpu_vendor, Ordering::Release);
                                    let clock = Arc::clone(self.handle.clock());
                                    let thread = PresenterThread::spawn(
                                        presenter,
                                        video_rx,
                                        clock,
                                        viewport,
                                        Arc::clone(&self.present_dropped),
                                    );
                                    for (path, slot) in self.pending_sub_loads.drain(..) {
                                        thread.send(RenderCmd::LoadSub { path, slot });
                                    }
                                    if let Some(shader_path) = self.initial_shader.take() {
                                        thread.send(RenderCmd::LoadShader(shader_path));
                                    }
                                    self.active_presenter_mode =
                                        Some(PresentationMode::NativeSubsurface);
                                    self.presenter = Some(thread);
                                    self.last_viewport = Some(viewport);
                                    tracing::info!(
                                        gpu = %gpu_name,
                                        vendor = format_args!("0x{gpu_vendor:04x}"),
                                        phys_w = viewport.phys_width,
                                        phys_h = viewport.phys_height,
                                        logical_w = viewport.logical_width,
                                        logical_h = viewport.logical_height,
                                        scale = viewport.scale_factor,
                                        wp_viewporter = has_vp,
                                        "Wayland wl_subsurface + libplacebo attached"
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to attach libplacebo Wayland subsurface");
                                    self.last_error = Some(err.to_string());
                                }
                            }
                        }
                    }
                    _ => {
                        if let Some(video_rx) = self.video_rx.take() {
                            let presenter = EmbeddedFramePresenter::new(viewport);
                            let clock = Arc::clone(self.handle.clock());
                            let (thread, mailbox) = PresenterThread::spawn_embedded(
                                presenter,
                                video_rx,
                                clock,
                                viewport,
                                Arc::clone(&self.present_dropped),
                            );
                            for (path, slot) in self.pending_sub_loads.drain(..) {
                                thread.send(RenderCmd::LoadSub { path, slot });
                            }
                            self.active_presenter_mode = Some(PresentationMode::EmbeddedTexture);
                            self.frame_mailbox = Some(mailbox);
                            self.presenter = Some(thread);
                            self.last_viewport = Some(viewport);
                            tracing::info!(
                                phys_w = viewport.phys_width,
                                phys_h = viewport.phys_height,
                                logical_w = viewport.logical_width,
                                logical_h = viewport.logical_height,
                                scale = viewport.scale_factor,
                                "EmbeddedTexture video presenter attached"
                            );
                        }
                    }
                }
            }
        } else if self.last_viewport != Some(viewport) {
            self.last_viewport = Some(viewport);
            if let Some(p) = &self.presenter {
                p.send(RenderCmd::Resize(viewport));
            }
        }
    }

    fn refresh_library(&mut self) {
        let Some(ref lib) = self.library else {
            return;
        };
        let rows = if !self.library_query.trim().is_empty() {
            lib.search_fts(&self.library_query, 200)
        } else {
            lib.list_playlist(self.library_playlist, 200)
        };
        if let Ok(r) = rows {
            self.library_rows = r;
        }
    }

    fn persist_active_memory(&self) {
        let (Some(lib), Some(tab)) = (self.library.as_ref(), self.tabs.get(self.active_tab)) else {
            return;
        };
        let Some(MediaSource::LocalFile(ref path)) = tab.source else {
            return;
        };
        let _ = lib.save_memory(&PlaybackMemory {
            path: path.to_string_lossy().into_owned(),
            resume_us: self.position_us,
            primary_sub: tab
                .primary_sub
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            secondary_sub: tab
                .secondary_sub
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            sub_delay_ms: tab.sub_delay_ms,
            speed: self.speed,
        });
    }

    fn take_snapshot(&mut self) {
        let Some(MediaSource::LocalFile(path)) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.source.clone())
        else {
            self.show_osd("Snapshot unavailable");
            return;
        };
        let ts = self.position_us;
        let out_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join("Pictures"))
            .unwrap_or_else(std::env::temp_dir);
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_secs(), d.subsec_millis()))
            .unwrap_or((0, 0));
        let dest = out_dir.join(format!("veela-{}-{:03}.png", unix_ms.0, unix_ms.1));
        let tx = self.dialog_tx.clone();
        self.show_osd("Saving snapshot…");
        let _ = thread::Builder::new()
            .name("vl-snapshot".into())
            .spawn(move || {
                let _ = std::fs::create_dir_all(&out_dir);
                let Some(mut ext) = ThumbnailExtractor::open(&path, 1920, 4) else {
                    let _ =
                        tx.try_send(DialogResult::SnapshotFinished(Err("decode failed".into())));
                    return;
                };
                let Some(frame) = ext.get_thumbnail(ts) else {
                    let _ = tx.try_send(DialogResult::SnapshotFinished(Err(
                        "frame unavailable".into()
                    )));
                    return;
                };
                // Convert BGRA -> RGBA for standard PNG output.
                let mut rgba = frame.bgra;
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                let res = RgbaImage::from_raw(frame.width, frame.height, rgba)
                    .ok_or_else(|| "invalid image buffer".to_string())
                    .and_then(|buf| buf.save(&dest).map(|()| dest).map_err(|e| e.to_string()));
                let _ = tx.try_send(DialogResult::SnapshotFinished(res));
            });
    }

    fn peek_entry(&mut self, path: PathBuf) {
        if let Some(ref mut sup) = self.probe_sup {
            match sup.request(&ProbeRequest::Probe { path: path.clone() }) {
                ProbeResponse::ProbeOk { result } => {
                    let vdesc = result
                        .video_tracks
                        .first()
                        .map(|v| format!("{} {}x{}", v.codec, v.width, v.height))
                        .unwrap_or_else(|| "audio-only".into());
                    let dur = result
                        .container
                        .duration_us
                        .map(format_timecode)
                        .unwrap_or_else(|| "live".into());
                    self.peek_summary = Some(format!(
                        "{} · {} · {} · {}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        result.container.format_name,
                        vdesc,
                        dur
                    ));
                }
                ProbeResponse::Err { message } => {
                    self.peek_summary = Some(format!("Peek failed: {message}"));
                }
                _ => {}
            }
        } else {
            self.peek_summary = Some("vl-probe-worker unavailable".into());
        }
    }

    fn apply_eq_preset(&mut self, preset: EqPreset) {
        self.eq_preset = preset;
        self.eq_gains_db = preset.gains_db();
        self.settings.eq_custom_gains_db = self.eq_gains_db;
        self.compressor_on = preset.compressor_default();
        if let Some(ref ctrl) = self.audio_controls {
            ctrl.set_eq_preset(preset);
        }
        self.save_settings();
        self.show_osd(format!("EQ: {}", preset.name()));
    }

    fn set_eq_band_gain(&mut self, band: usize, gain_db: f32) {
        if let Some(slot) = self.eq_gains_db.get_mut(band) {
            let clamped = gain_db.clamp(-12.0, 12.0);
            *slot = clamped;
            self.settings.eq_custom_gains_db[band] = clamped;
            if let Some(ref ctrl) = self.audio_controls {
                ctrl.set_eq_band(band, clamped);
            }
            self.save_settings();
        }
    }

    fn toggle_recording(&mut self) {
        if let Some(rec) = self.recorder.take() {
            self.rec_started_at = None;
            self.rec_out_path = None;
            let out = rec.stop();
            self.show_osd(format!(
                "Saved recording {}",
                out.file_name().unwrap_or_default().to_string_lossy()
            ));
            return;
        }
        let Some(src) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.source.as_ref())
        else {
            self.show_osd("Nothing playing to record");
            return;
        };
        let input = match src {
            MediaSource::LocalFile(p) => p.to_string_lossy().into_owned(),
            MediaSource::NetworkUrl(u) => u.clone(),
            MediaSource::ArchiveEntry { .. } => {
                self.show_osd("Archive recording unsupported");
                return;
            }
        };
        let out_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join("Videos"))
            .unwrap_or_else(std::env::temp_dir);
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dest = out_dir.join(format!("veela-rec-{unix}.mkv"));
        match StreamRecorder::start(&input, dest.clone()) {
            Ok(rec) => {
                self.rec_started_at = Some(Instant::now());
                self.rec_out_path = Some(dest);
                self.recorder = Some(rec);
                self.show_osd("Recording started (Shift+R to stop)");
            }
            Err(err) => self.show_osd(format!("Record failed: {err}")),
        }
    }

    fn export_ab_clip(&mut self, as_gif: bool) {
        let (Some(a), Some(b)) = (self.ab_start_us, self.ab_end_us) else {
            self.show_osd("Set A-B loop ([ and ]) first");
            return;
        };
        let Some(MediaSource::LocalFile(path)) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.source.clone())
        else {
            self.show_osd("Clip export requires local file");
            return;
        };
        let out_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join("Videos"))
            .unwrap_or_else(std::env::temp_dir);
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_secs(), d.subsec_millis()))
            .unwrap_or((0, 0));
        let src_str = path.to_string_lossy().into_owned();
        let tx = self.dialog_tx.clone();
        self.show_osd(if as_gif {
            "Exporting GIF…"
        } else {
            "Exporting clip…"
        });
        let _ = thread::Builder::new()
            .name("vl-export-clip".into())
            .spawn(move || {
                let _ = std::fs::create_dir_all(&out_dir);
                let res = if as_gif {
                    let dest =
                        out_dir.join(format!("veela-clip-{}-{:03}.gif", unix_ms.0, unix_ms.1));
                    export_gif(&src_str, &dest, a, b, 480, 12)
                        .map(|()| dest)
                        .map_err(|e| e.to_string())
                } else {
                    let dest =
                        out_dir.join(format!("veela-clip-{}-{:03}.mkv", unix_ms.0, unix_ms.1));
                    export_clip(&src_str, &dest, a, b, true)
                        .map(|()| dest)
                        .map_err(|e| e.to_string())
                };
                let _ = tx.try_send(DialogResult::ClipFinished(res));
            });
    }

    fn save_active_tab_state(&mut self) {
        self.persist_active_memory();
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.position_us = self.position_us;
            tab.duration_us = self.duration_us;
        }
    }

    fn activate_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.save_active_tab_state();
        self.activate_tab_no_save(index);
    }

    fn activate_tab_no_save(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.active_tab = index;
        self.waveform.clear();
        self.hover_thumb = None;
        self.last_thumb_req_bucket = None;
        self.ab_start_us = None;
        self.ab_end_us = None;
        self.last_probe = None;
        self.active_audio_track = None;
        self.active_video_track = None;
        self.active_sub_track = None;
        self.active_live_sub_gen = None;
        self.resume_prompt = None;
        self.pending_resume_us = None;
        self.undo_seek = None;
        self.next_sibling = None;
        self.up_next_dismissed_for = None;
        while self.live_sub_rx.try_recv().is_ok() {}

        let tab = self.tabs[index].clone();
        self.position_us = tab.position_us;
        self.duration_us = tab.duration_us;
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::ClearSub(SubtitleSlot::Primary));
            p.send(RenderCmd::ClearSub(SubtitleSlot::Secondary));
            p.send(RenderCmd::SetSubDelay(tab.sub_delay_ms));
            if let Some(ref s1) = tab.primary_sub {
                p.send(RenderCmd::LoadSub {
                    path: s1.clone(),
                    slot: SubtitleSlot::Primary,
                });
            }
            if let Some(ref s2) = tab.secondary_sub {
                p.send(RenderCmd::LoadSub {
                    path: s2.clone(),
                    slot: SubtitleSlot::Secondary,
                });
            }
        }
        if let Some(src) = tab.source {
            let mut auto_start_us = tab.position_us;
            if let MediaSource::LocalFile(ref path) = src {
                if self.settings.auto_load_next_sibling {
                    self.enqueue_next_episodes(path);
                }
                let _ = self
                    .thumb_worker
                    .req_tx
                    .try_send(ThumbReq::Open(path.clone()));
                if auto_start_us == 0
                    && let Some(mem) = self
                        .library
                        .as_ref()
                        .and_then(|l| l.load_memory(&path.to_string_lossy()).ok())
                        .flatten()
                    && ResumePrompt::should_offer(mem.resume_us, None, self.settings.resume_mode)
                {
                    match self.settings.resume_mode {
                        ResumeMode::Auto => auto_start_us = mem.resume_us,
                        ResumeMode::Ask => {
                            self.pending_resume_us = Some((path.clone(), mem.resume_us));
                        }
                        ResumeMode::Off => {}
                    }
                }
            }
            self.refresh_recent_and_bookmarks();
            let _ = self.handle.send(PlaybackCommand::Open {
                source: src,
                auto_play: true,
                start_us: auto_start_us,
            });
        } else {
            let _ = self.handle.send(PlaybackCommand::Stop);
            if let Some(p) = &self.presenter {
                p.send(RenderCmd::Clear);
            }
        }
        self.hud.wake();
    }

    fn open_in_tab(&mut self, source: MediaSource, new_tab: bool) {
        // Persist the outgoing file's resume state BEFORE overwriting the active tab slot.
        self.save_active_tab_state();
        if !self.playlist.iter().any(|s| s == &source) {
            self.playlist.push(source.clone());
            self.playlist_index = self.playlist.len() - 1;
        } else if let Some(idx) = self.playlist.iter().position(|s| s == &source) {
            self.playlist_index = idx;
        }
        if new_tab && self.tabs[self.active_tab].source.is_some() {
            self.tabs.push(MediaTab::empty());
            self.active_tab = self.tabs.len() - 1;
        }
        let mut tab = MediaTab {
            source: Some(source.clone()),
            title: file_label(&source),
            position_us: 0,
            duration_us: None,
            primary_sub: None,
            secondary_sub: None,
            sub_delay_ms: 0,
        };
        if let MediaSource::LocalFile(ref path) = source
            && let Some(sub) = discover_sidecar_subtitles(path).into_iter().next()
        {
            tab.primary_sub = Some(sub);
        }
        self.tabs[self.active_tab] = tab;
        self.activate_tab_no_save(self.active_tab);
    }

    fn apply_geometry(&mut self) {
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::SetGeometry(self.video_geom));
        }
    }

    fn adjust_audio_delay(&mut self, delta_ms: i32) {
        self.audio_delay_ms = (self.audio_delay_ms + delta_ms).clamp(-10_000, 10_000);
        let _ = self
            .handle
            .send(PlaybackCommand::SetAudioDelayMs(self.audio_delay_ms));
        self.show_osd(format!("Audio delay: {:+} ms", self.audio_delay_ms));
    }

    fn reset_audio_delay(&mut self) {
        self.audio_delay_ms = 0;
        let _ = self.handle.send(PlaybackCommand::SetAudioDelayMs(0));
        self.show_osd("Audio delay: 0 ms");
    }

    fn adjust_sub_scale(&mut self, scale: f64) {
        self.sub_scale = scale.clamp(0.25, 4.0);
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::SetSubScale(self.sub_scale));
        }
        self.show_osd(format!("Subtitle scale: {:.0}%", self.sub_scale * 100.0));
    }

    fn set_stereo_mode(&mut self, mode: StereoMode) {
        self.stereo_mode = mode;
        if let Some(ref ctrl) = self.audio_controls {
            ctrl.set_stereo_mode(mode);
        }
        self.show_osd(format!("Audio channels: {}", mode.label()));
    }

    fn select_audio_track(&mut self, track: Option<TrackId>, label: &str) {
        self.active_audio_track = track;
        if self.settings.remember_track_langs
            && let Some(tid) = track
            && let Some(lang) = self
                .last_probe
                .as_ref()
                .and_then(|p| p.audio_tracks.iter().find(|t| t.id == tid))
                .and_then(|t| t.language.as_deref())
                .map(str::to_string)
        {
            self.settings.remember_audio_lang(&lang);
            self.save_settings();
        }
        let _ = self.handle.send(PlaybackCommand::SelectAudioTrack(track));
        self.show_osd(format!("Audio track: {label}"));
    }

    fn select_video_track(&mut self, track: Option<TrackId>, label: &str) {
        self.active_video_track = track;
        let _ = self.handle.send(PlaybackCommand::SelectVideoTrack(track));
        self.show_osd(format!("Video track: {label}"));
    }

    fn select_embedded_subtitle(&mut self, track_id: TrackId, label: String) {
        self.active_sub_track = Some(track_id);
        self.sub_visible = true;
        if self.settings.remember_track_langs
            && let Some(lang) = self
                .last_probe
                .as_ref()
                .and_then(|p| p.subtitle_tracks.iter().find(|t| t.id == track_id))
                .and_then(|t| t.language.as_deref())
                .map(str::to_string)
        {
            self.settings.remember_sub_lang(&lang);
            self.save_settings();
        }
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::SetSubVisible(true));
        }
        let _ = self
            .handle
            .send(PlaybackCommand::SelectSubtitleTrack(Some(track_id)));
        self.show_osd(format!("Subtitle (live): {label}"));
    }

    fn disable_subtitles(&mut self) {
        self.active_sub_track = None;
        self.active_live_sub_gen = None;
        while self.live_sub_rx.try_recv().is_ok() {}
        self.sub_visible = false;
        let _ = self.handle.send(PlaybackCommand::SelectSubtitleTrack(None));
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::ClearSub(SubtitleSlot::Primary));
            p.send(RenderCmd::SetSubVisible(false));
        }
        self.show_osd("Subtitles: Off");
    }

    fn add_files_to_playlist(&mut self, paths: Vec<PathBuf>, play_first: bool) {
        if paths.is_empty() {
            return;
        }
        let first_idx = self.playlist.len();
        for p in paths {
            let src = MediaSource::LocalFile(p);
            if !self.playlist.iter().any(|existing| existing == &src) {
                self.playlist.push(src);
            }
        }
        if play_first && let Some(first) = self.playlist.get(first_idx).cloned() {
            self.playlist_index = first_idx;
            self.open_in_tab(first, false);
        } else {
            self.show_osd(format!("Playlist: {} items", self.playlist.len()));
        }
    }

    fn enqueue_next_episodes(&mut self, path: &std::path::Path) {
        let upcoming = discover_next_episodes(path, 50);
        self.next_sibling = upcoming.first().cloned();
        // Auto-populate the queue when playing a single file (don't clobber a curated multi-item playlist).
        if self.playlist.len() <= 1 {
            for ep in upcoming {
                let s = MediaSource::LocalFile(ep);
                if !self.playlist.iter().any(|existing| existing == &s) {
                    self.playlist.push(s);
                }
            }
        }
    }

    fn play_playlist_index(&mut self, idx: usize) {
        if let Some(src) = self.playlist.get(idx).cloned() {
            self.playlist_index = idx;
            self.open_in_tab(src, false);
        }
    }

    fn advance_playlist(&mut self, delta: isize, auto_end: bool) {
        let len = self.playlist.len();
        if len == 0 {
            return;
        }
        if auto_end && self.repeat_mode == RepeatMode::One {
            let _ = self.handle.send(PlaybackCommand::SeekTo {
                target_us: 0,
                mode: SeekMode::Exact,
            });
            let _ = self.handle.send(PlaybackCommand::Play);
            return;
        }
        let next_idx = if self.shuffle && len > 1 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize)
                .unwrap_or(1);
            let candidate = nanos % len;
            if candidate == self.playlist_index {
                (candidate + 1) % len
            } else {
                candidate
            }
        } else if let Some(next_idx) =
            compute_next_playlist_index(len, self.playlist_index, delta, auto_end, self.repeat_mode)
        {
            next_idx
        } else {
            return;
        };
        if let Some(src) = self.playlist.get(next_idx).cloned() {
            self.playlist_index = next_idx;
            self.open_in_tab(src, false);
        }
    }

    fn set_volume_from_x(&mut self, x_px: f32) {
        let frac = ((x_px - self.volume_bar_left) / self.volume_bar_width.max(1.0)).clamp(0.0, 1.0);
        let vol = (frac * 2.0).clamp(0.0, 2.0);
        let should_mute = vol <= 0.001;
        self.volume = vol;
        self.muted = should_mute;
        let _ = self.handle.send(PlaybackCommand::SetVolume(vol));
        let _ = self.handle.send(PlaybackCommand::SetMuted(should_mute));
        self.show_osd(format!("Volume: {:.0}%", vol * 100.0));
    }

    fn open_modal(&mut self, kind: ModalKind) {
        self.open_menu = None;
        self.palette_open = false;
        self.active_modal = Some(kind);
        self.modal_input.clear();
        if kind == ModalKind::JumpToTime {
            self.modal_input = format_timecode(self.position_us);
        }
    }

    fn submit_modal(&mut self) {
        match self.active_modal {
            Some(ModalKind::NetworkStream) => {
                let raw = self.modal_input.trim().to_string();
                if !raw.is_empty() {
                    self.open_in_tab(source_from_str(&raw), false);
                    self.show_osd(format!("Streaming {}", truncate_chars(&raw, 36)));
                }
                self.active_modal = None;
                self.modal_input.clear();
            }
            Some(ModalKind::JumpToTime) => {
                if let Some(target_us) = dialogs::parse_time_input(&self.modal_input) {
                    let clamped = match self.duration_us {
                        Some(d) if d > 0 => target_us.clamp(0, d),
                        _ => target_us.max(0),
                    };
                    let _ = self.handle.send(PlaybackCommand::SeekTo {
                        target_us: clamped,
                        mode: SeekMode::Exact,
                    });
                    self.show_osd(format!("Jumped to {}", format_timecode(clamped)));
                    self.active_modal = None;
                    self.modal_input.clear();
                } else {
                    self.show_osd("Invalid time (use HH:MM:SS, MM:SS, or seconds)");
                }
            }
            Some(ModalKind::ConvertSave) => {
                dialogs::pick_convert_output(self.dialog_tx.clone());
            }
            _ => {
                self.active_modal = None;
            }
        }
    }

    fn drain_dialogs(&mut self) -> bool {
        let mut changed = false;
        while let Ok(res) = self.dialog_rx.try_recv() {
            changed = true;
            match res {
                DialogResult::OpenFiles(paths) => {
                    if let Some(first) = paths.first().cloned() {
                        self.add_files_to_playlist(paths, false);
                        self.open_in_tab(MediaSource::LocalFile(first), false);
                    }
                }
                DialogResult::AddPlaylistFiles(paths) => {
                    self.add_files_to_playlist(paths, false);
                    self.playlist_open = true;
                }
                DialogResult::OpenFolder(dir) => {
                    if let Some(db_path) = MediaLibrary::default_db_path() {
                        let tx = self.dialog_tx.clone();
                        self.show_osd("Indexing folder…");
                        let _ = thread::Builder::new().name("vl-index-folder".into()).spawn(
                            move || {
                                let res = MediaLibrary::open(&db_path)
                                    .map_err(|e| e.to_string())
                                    .and_then(|mut lib| {
                                        lib.index_folder(&dir).map_err(|e| e.to_string())
                                    });
                                let _ = tx.try_send(DialogResult::FolderIndexed(res));
                            },
                        );
                    } else {
                        self.show_osd("Library DB unavailable");
                    }
                }
                DialogResult::AddSubtitle(path) => {
                    self.attach_subtitle(path, SubtitleSlot::Primary);
                }
                DialogResult::OpenArchive(path) => match list_media_entries(&path) {
                    Ok(entries) if !entries.is_empty() => {
                        let inner = entries[0].inner_path.clone();
                        self.expanded_archive = Some((path.clone(), entries));
                        self.open_in_tab(
                            MediaSource::ArchiveEntry {
                                archive_path: path,
                                inner_path: inner,
                            },
                            false,
                        );
                    }
                    Ok(_) => self.show_osd("No playable media in archive"),
                    Err(err) => self.show_osd(format!("Archive open failed: {err}")),
                },
                DialogResult::ConvertOutput(out_path) => {
                    let Some(src) = self
                        .tabs
                        .get(self.active_tab)
                        .and_then(|t| t.source.clone())
                    else {
                        self.show_osd("Nothing loaded to convert");
                        continue;
                    };
                    let input = match src {
                        MediaSource::LocalFile(p) => p.to_string_lossy().into_owned(),
                        MediaSource::NetworkUrl(u) => u,
                        MediaSource::ArchiveEntry { .. } => {
                            self.show_osd("Convert requires a local file or URL");
                            continue;
                        }
                    };
                    let profile = self.convert_profile;
                    let tx = self.dialog_tx.clone();
                    self.active_modal = None;
                    self.show_osd(format!(
                        "Converting ({})…",
                        transcode_profile_label(profile)
                    ));
                    let _ = thread::Builder::new()
                        .name("vl-convert".into())
                        .spawn(move || match transcode(&input, &out_path, profile) {
                            Ok(()) => {
                                let _ = tx.try_send(DialogResult::ConvertFinished(Ok(out_path)));
                            }
                            Err(err) => {
                                let _ = tx
                                    .try_send(DialogResult::ConvertFinished(Err(err.to_string())));
                            }
                        });
                }
                DialogResult::ConvertFinished(Ok(dest)) => {
                    self.show_osd(format!(
                        "Converted → {}",
                        dest.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                DialogResult::ConvertFinished(Err(err)) => {
                    self.show_osd(format!("Convert failed: {err}"));
                }
                DialogResult::SnapshotFinished(Ok(dest)) => {
                    self.show_osd(format!(
                        "Saved {}",
                        dest.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                DialogResult::SnapshotFinished(Err(err)) => {
                    self.show_osd(format!("Snapshot failed: {err}"));
                }
                DialogResult::ClipFinished(Ok(dest)) => {
                    self.show_osd(format!(
                        "Exported {}",
                        dest.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                DialogResult::ClipFinished(Err(err)) => {
                    self.show_osd(format!("Export failed: {err}"));
                }
                DialogResult::FolderIndexed(Ok(n)) => {
                    self.refresh_library();
                    self.library_open = true;
                    self.show_osd(format!("Indexed {n} media files"));
                }
                DialogResult::FolderIndexed(Err(err)) => {
                    self.show_osd(format!("Folder index failed: {err}"));
                }
            }
        }
        changed
    }

    fn attach_subtitle(&mut self, path: PathBuf, slot: SubtitleSlot) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("subtitle")
            .to_string();
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            match slot {
                SubtitleSlot::Primary => tab.primary_sub = Some(path.clone()),
                SubtitleSlot::Secondary => tab.secondary_sub = Some(path.clone()),
            }
        }
        self.sub_visible = true;
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::SetSubVisible(true));
            p.send(RenderCmd::LoadSub { path, slot });
        } else {
            self.pending_sub_loads.push((path, slot));
        }
        let tag = match slot {
            SubtitleSlot::Primary => "Subtitle",
            SubtitleSlot::Secondary => "2nd Subtitle",
        };
        self.show_osd(format!("{tag}: {name}"));
    }

    fn adjust_sub_delay(&mut self, delta_ms: i64) {
        let next = if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.sub_delay_ms += delta_ms;
            tab.sub_delay_ms
        } else {
            0
        };
        if let Some(p) = &self.presenter {
            p.send(RenderCmd::SetSubDelay(next));
        }
        self.show_osd(format!("Sub delay: {next:+} ms"));
    }

    fn poll_events_and_hud(&mut self) -> bool {
        let mut changed = false;
        let prev_visible = self.hud.visible;

        // 1. Incoming single-instance socket open requests.
        while let Ok(raw) = self.ipc_rx.try_recv() {
            let src = source_from_str(&raw);
            self.open_in_tab(src.clone(), true);
            self.show_osd(format!("Opened {}", file_label(&src)));
            changed = true;
        }

        // 1-mpris. Hardware media keys / lock-screen Next & Previous.
        let mut mpris_navs = Vec::new();
        while let Ok(nav) = self.mpris_nav_rx.try_recv() {
            mpris_navs.push(nav);
        }
        for nav in mpris_navs {
            changed = true;
            match nav {
                mpris::MprisNav::Next => self.advance_playlist(1, false),
                mpris::MprisNav::Previous => self.advance_playlist(-1, false),
            }
        }

        // 1a. Native zenity dialog completions, embedded subtitle extraction & transcode jobs.
        if self.drain_dialogs() {
            changed = true;
        }

        // 1a-bis. Live demuxed embedded subtitle chunks (generation-fenced so stale chunks from a
        // previous file or track can never stack onto the active track).
        while let Ok(ev) = self.live_sub_rx.try_recv() {
            match ev {
                LiveSubEvent::Init {
                    generation,
                    codec_private,
                } => {
                    self.active_live_sub_gen = Some(generation);
                    if let Some(p) = &self.presenter {
                        p.send(RenderCmd::InitSubStream {
                            codec_private,
                            slot: SubtitleSlot::Primary,
                        });
                    }
                }
                LiveSubEvent::Chunk {
                    generation,
                    data,
                    timecode_ms,
                    duration_ms,
                } => {
                    if self.active_live_sub_gen == Some(generation)
                        && let Some(p) = &self.presenter
                    {
                        p.send(RenderCmd::PushSubChunk {
                            data,
                            timecode_ms,
                            duration_ms,
                            slot: SubtitleSlot::Primary,
                        });
                    }
                }
                LiveSubEvent::Clear { generation } => {
                    if self.active_live_sub_gen.is_none_or(|g| generation >= g) {
                        self.active_live_sub_gen = None;
                        if let Some(p) = &self.presenter {
                            p.send(RenderCmd::ClearSub(SubtitleSlot::Primary));
                        }
                    }
                }
            }
        }

        // 1b. Incoming Beam watch-party sync commands.
        let mut beam_msgs = Vec::new();
        if let Some(ref brx) = self.beam_rx {
            while let Ok(m) = brx.try_recv() {
                beam_msgs.push(m);
            }
        }
        for msg in beam_msgs {
            changed = true;
            match msg {
                BeamMessage::Play { position_us } => {
                    let _ = self.handle.send(PlaybackCommand::SeekTo {
                        target_us: position_us,
                        mode: SeekMode::Exact,
                    });
                    let _ = self.handle.send(PlaybackCommand::Play);
                }
                BeamMessage::Pause { position_us } => {
                    let _ = self.handle.send(PlaybackCommand::Pause);
                    let _ = self.handle.send(PlaybackCommand::SeekTo {
                        target_us: position_us,
                        mode: SeekMode::Exact,
                    });
                }
                BeamMessage::Seek { position_us } => {
                    let _ = self.handle.send(PlaybackCommand::SeekTo {
                        target_us: position_us,
                        mode: SeekMode::Exact,
                    });
                }
                BeamMessage::LoadMedia { uri } => {
                    self.open_in_tab(source_from_str(&uri), false);
                }
                _ => {}
            }
        }

        // 2b. Online subtitle search & metadata fetch results.
        while let Ok(res) = self.online_sub_rx.try_recv() {
            changed = true;
            match res {
                Ok(hits) => {
                    self.online_sub_status = Some(if hits.is_empty() {
                        "No subtitles found.".into()
                    } else {
                        format!("Found {} subtitle(s).", hits.len())
                    });
                    self.online_sub_hits = hits;
                }
                Err(e) => {
                    self.online_sub_hits.clear();
                    self.online_sub_status = Some(e);
                }
            }
        }
        while let Ok(meta) = self.meta_rx.try_recv() {
            self.meta_loading = false;
            if let Some(m) = meta {
                self.media_poster = m.poster_path.as_deref().and_then(|p| {
                    let img = image::open(p).ok()?;
                    let mut rgba = img.to_rgba8();
                    for px in rgba.as_chunks_mut::<4>().0 {
                        px.swap(0, 2);
                    }
                    Some(Arc::new(RenderImage::new(vec![ImgFrame::new(rgba)])))
                });
                self.media_metadata = Some(m);
                changed = true;
            }
        }

        // 2. Incoming hover thumbnail frames and embedded video texture updates.
        if let Some(ref mailbox) = self.frame_mailbox
            && let Ok(mut guard) = mailbox.lock()
            && let Some(update) = guard.take()
        {
            match update {
                MailboxUpdate::Frame(new_img) => {
                    if let Some(old) = self.video_frame.replace(new_img) {
                        self.retired_video_frames.push(old);
                    }
                    changed = true;
                }
                MailboxUpdate::Clear => {
                    if let Some(old) = self.video_frame.take() {
                        self.retired_video_frames.push(old);
                    }
                    changed = true;
                }
            }
        }
        changed |= self.home.drain_thumbs();
        for (label, res) in self.home.drain_mounts() {
            changed = true;
            match res {
                Ok(p) => self.show_osd(format!("Mounted {label} at {}", p.display())),
                Err(e) => self.show_osd(format!("Mount {label} failed: {e}")),
            }
        }
        while let Ok(res) = self.thumb_worker.res_rx.try_recv() {
            if let Some(rgba_buf) =
                RgbaImage::from_raw(res.frame.width, res.frame.height, res.frame.bgra)
            {
                let ri = Arc::new(RenderImage::new(vec![ImgFrame::new(rgba_buf)]));
                self.hover_thumb = Some((res.bucket_sec, ri));
                changed = true;
            }
        }

        // 3. Incoming audio waveform peaks.
        while let Ok(peaks) = self.wave_rx.try_recv() {
            self.waveform = peaks;
            changed = true;
        }
        while let Ok(ev) = self.auto_sub_rx.try_recv() {
            match ev {
                AutoSubEvent::Status(msg) => {
                    self.show_osd(msg);
                    changed = true;
                }
                AutoSubEvent::Ready {
                    srt_path,
                    target_media,
                } => {
                    self.auto_sub_busy = false;
                    let active_matches = self
                        .tabs
                        .get(self.active_tab)
                        .and_then(|t| t.source.as_ref())
                        .is_some_and(
                            |s| matches!(s, MediaSource::LocalFile(p) if p == &target_media),
                        );
                    if active_matches {
                        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                            tab.primary_sub = Some(srt_path.clone());
                        }
                        self.sub_visible = true;
                        if let Some(ref p) = self.presenter {
                            p.send(RenderCmd::LoadSub {
                                path: srt_path.clone(),
                                slot: SubtitleSlot::Primary,
                            });
                            p.send(RenderCmd::SetSubVisible(true));
                        }
                        self.show_osd("Subtitles generated and loaded");
                    } else {
                        self.show_osd(format!(
                            "Subtitles saved: {}",
                            srt_path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    changed = true;
                }
                AutoSubEvent::Unavailable(msg) | AutoSubEvent::Failed(msg) => {
                    self.auto_sub_busy = false;
                    self.show_osd(msg);
                    changed = true;
                }
            }
        }

        // 3b. Dual-pane sync compare frame updates.
        if let Some(ref cw) = self.compare_worker {
            let bucket = self.position_us.max(0) / 1_000_000;
            if self.compare_last_bucket != Some(bucket) {
                self.compare_last_bucket = Some(bucket);
                let _ = cw.req_tx.try_send(ThumbReq::Fetch {
                    target_us: self.position_us,
                });
            }
            while let Ok(res) = cw.res_rx.try_recv() {
                if let Some(rgba_buf) =
                    RgbaImage::from_raw(res.frame.width, res.frame.height, res.frame.bgra)
                {
                    self.compare_frame =
                        Some(Arc::new(RenderImage::new(vec![ImgFrame::new(rgba_buf)])));
                    changed = true;
                }
            }
        }

        // 4. Playback coordinator events (throttle PositionUpdated UI redraws when idle/hidden).
        let mut ended_event = false;
        let ui_shows_position = !self.minimal_ui
            && (self.hud.visible
                || self.always_show_hud
                || self.inspector_open
                || self.active_modal == Some(ModalKind::MediaInfo)
                || !self.has_video_track);
        for evt in self.handle.drain_events() {
            match evt {
                PlaybackEvent::PositionUpdated {
                    epoch, position_us, ..
                } => {
                    if !self.hud.scrubbing && epoch >= self.last_seek_epoch {
                        self.last_seek_epoch = epoch;
                        self.position_us = position_us;
                        if ui_shows_position
                            && self.last_pos_notify_at.elapsed() >= Duration::from_millis(80)
                        {
                            self.last_pos_notify_at = Instant::now();
                            changed = true;
                        }
                    }
                    continue;
                }
                other => {
                    changed = true;
                    match other {
                        PlaybackEvent::StateChanged(s) => {
                            self.state = s;
                            if let Some(ref host) = self.beam_host {
                                match s {
                                    PlaybackState::Playing => host.broadcast(&BeamMessage::Play {
                                        position_us: self.position_us,
                                    }),
                                    PlaybackState::Paused => host.broadcast(&BeamMessage::Pause {
                                        position_us: self.position_us,
                                    }),
                                    _ => {}
                                }
                            }
                            if matches!(s, PlaybackState::Paused | PlaybackState::Idle) {
                                self.persist_active_memory();
                            }
                            if s == PlaybackState::Ended {
                                ended_event = true;
                            }
                            if s == PlaybackState::Playing
                                && let Some(p) = &self.presenter
                            {
                                p.send(RenderCmd::Wake);
                            }
                            if s == PlaybackState::Idle {
                                self.position_us = 0;
                                self.active_live_sub_gen = None;
                                while self.live_sub_rx.try_recv().is_ok() {}
                                if let Some(p) = &self.presenter {
                                    p.send(RenderCmd::Clear);
                                }
                            }
                        }
                        PlaybackEvent::SeekCommitted {
                            epoch, position_us, ..
                        } => {
                            if epoch >= self.last_seek_epoch {
                                self.last_seek_epoch = epoch;
                                self.position_us = position_us;
                            }
                            self.last_pos_notify_at = Instant::now();
                            if let Some(ref host) = self.beam_host {
                                host.broadcast(&BeamMessage::Seek { position_us });
                            }
                        }
                        PlaybackEvent::AbLoopChanged { start_us, end_us } => {
                            self.ab_start_us = start_us;
                            self.ab_end_us = end_us;
                        }
                        PlaybackEvent::MediaProbed(probe) => {
                            self.apply_probe(&probe);
                        }
                        PlaybackEvent::VolumeChanged { volume, muted } => {
                            self.volume = volume;
                            self.muted = muted;
                        }
                        PlaybackEvent::SpeedChanged(speed) => {
                            self.speed = speed;
                        }
                        PlaybackEvent::StatsUpdated(stats) => {
                            if let Some(p) = &self.presenter {
                                p.send(RenderCmd::SetHdr(stats.hdr_active));
                            }
                            self.stats = *stats;
                        }
                        PlaybackEvent::Error(err) => {
                            tracing::warn!(error = %err, "playback error");
                            self.show_osd(format!("Stream error: {err}"));
                            self.last_error = Some(err);
                        }
                        _ => {}
                    }
                }
            }
        }

        if ended_event && (self.playlist.len() > 1 || self.repeat_mode != RepeatMode::Off) {
            self.advance_playlist(1, true);
        }

        if let Some((_, until)) = &self.osd_message
            && Instant::now() >= *until
        {
            self.osd_message = None;
            changed = true;
        }
        if let Some(ref rp) = self.resume_prompt
            && Instant::now() >= rp.expires_at
        {
            self.resume_prompt = None;
            changed = true;
        }
        if let Some(ref u) = self.undo_seek
            && Instant::now() >= u.expires_at
        {
            self.undo_seek = None;
            changed = true;
        }
        self.sync_sleep_inhibit();

        let is_playing = self.state == PlaybackState::Playing;
        let hold_hud = self.always_show_hud
            || self.palette_open
            || self.open_menu.is_some()
            || self.active_modal.is_some()
            || self.playlist_open
            || self.library_open
            || self.eq_open
            || self.hover_us.is_some();
        self.hud.tick_idle(16, is_playing && !hold_hud);
        if self.hud.visible != prev_visible {
            changed = true;
        }

        // Smooth 60fps UI transition stepping (0% idle CPU once settled).
        let now = Instant::now();
        let dt_s = now
            .duration_since(self.last_anim_tick)
            .as_secs_f32()
            .clamp(0.0, 0.05);
        self.last_anim_tick = now;
        let show_hud_target = !self.minimal_ui
            && (self.hud.visible
                || hold_hud
                || !self.has_video_track
                || self.state == PlaybackState::Idle);
        let mut animating = false;
        animating |= step_anim(
            &mut self.hud_anim,
            if show_hud_target { 1.0 } else { 0.0 },
            dt_s,
            14.0,
        );
        animating |= step_anim(
            &mut self.menu_anim,
            if show_hud_target && self.show_menu_bar {
                1.0
            } else {
                0.0
            },
            dt_s,
            14.0,
        );
        animating |= step_anim(
            &mut self.eq_anim,
            if self.eq_open { 1.0 } else { 0.0 },
            dt_s,
            16.0,
        );
        animating |= step_anim(
            &mut self.pl_anim,
            if self.playlist_open { 1.0 } else { 0.0 },
            dt_s,
            16.0,
        );
        animating |= step_anim(
            &mut self.lib_anim,
            if self.library_open { 1.0 } else { 0.0 },
            dt_s,
            16.0,
        );
        animating |= step_anim(
            &mut self.palette_anim,
            if self.palette_open { 1.0 } else { 0.0 },
            dt_s,
            18.0,
        );
        animating |= step_anim(
            &mut self.modal_anim,
            if self.active_modal.is_some() {
                1.0
            } else {
                0.0
            },
            dt_s,
            18.0,
        );
        animating |= step_anim(
            &mut self.welcome_anim,
            if self.welcome_open { 1.0 } else { 0.0 },
            dt_s,
            18.0,
        );
        animating |= step_anim(
            &mut self.dropdown_anim,
            if self.open_menu.is_some() { 1.0 } else { 0.0 },
            dt_s,
            24.0,
        );
        if let Some(ref p) = self.rec_out_path
            && now.duration_since(self.rec_size_checked_at) >= Duration::from_secs(1)
        {
            self.rec_size_checked_at = now;
            if let Ok(m) = std::fs::metadata(p) {
                self.rec_size_bytes = m.len();
                animating = true;
            }
        }
        animating |= step_anim(
            &mut self.ctx_anim,
            if self.context_menu_pos.is_some() {
                1.0
            } else {
                0.0
            },
            dt_s,
            22.0,
        );
        animating |= step_anim(
            &mut self.resume_anim,
            if self.resume_prompt.is_some() {
                1.0
            } else {
                0.0
            },
            dt_s,
            14.0,
        );
        animating |= step_anim(
            &mut self.osd_anim,
            if self.osd_message.is_some() { 1.0 } else { 0.0 },
            dt_s,
            16.0,
        );
        animating |= step_anim(
            &mut self.tooltip_anim,
            if self.dock_tooltip.is_some() && self.hover_us.is_none() {
                1.0
            } else {
                0.0
            },
            dt_s,
            18.0,
        );
        if animating {
            changed = true;
        }

        if self.state == PlaybackState::Paused {
            let at = *self.paused_at.get_or_insert_with(Instant::now);
            let elapsed = at.elapsed().as_secs_f32();
            if (9.95..=10.85).contains(&elapsed) {
                changed = true;
            }
        } else {
            self.paused_at = None;
        }

        if changed || self.last_mpris_update_at.elapsed() >= Duration::from_millis(250) {
            self.last_mpris_update_at = Instant::now();
            let active_title = self
                .tabs
                .get(self.active_tab)
                .map(|t| t.title.as_str())
                .unwrap_or("veela");
            self.mpris_handle.update(
                self.state,
                active_title,
                self.position_us,
                self.duration_us,
                self.volume,
            );
            if let Some(ref ws) = self.web_state
                && let Ok(mut w) = ws.lock()
            {
                if w.title != active_title {
                    w.title.clear();
                    w.title.push_str(active_title);
                }
                w.playing = self.state == PlaybackState::Playing;
                w.position_us = self.position_us;
                w.duration_us = self.duration_us.unwrap_or(0);
                w.volume = self.volume;
            }
        }
        changed
    }

    fn apply_probe(&mut self, probe: &MediaProbeResult) {
        self.last_probe = Some(probe.clone());
        self.active_audio_track = probe.audio_tracks.first().map(|t| t.id);
        self.active_video_track = probe.video_tracks.first().map(|t| t.id);
        self.duration_us = probe.container.duration_us;
        if let Some(ref probe_src) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.source.clone())
            && matches!(probe_src, MediaSource::LocalFile(_))
            && let MediaSource::LocalFile(ref lp) = *probe_src
        {
            let query = crate::online::clean_title_query(lp);
            let episode = crate::online::parse_season_episode(lp);
            let tx = self.meta_tx.clone();
            self.media_metadata = None;
            self.media_poster = None;
            self.meta_loading = true;
            self.meta_loading_started = Instant::now();
            let _ = thread::Builder::new()
                .name("vl-meta-fetch".into())
                .spawn(move || {
                    let _ = tx.try_send(crate::online::fetch_metadata_for_episode(&query, episode));
                });
        }
        self.last_error = None;
        self.has_video_track = !probe.video_tracks.is_empty();
        let title = probe
            .container
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| file_label(&probe.source));
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.title = title.clone();
            tab.duration_us = self.duration_us;
        }
        if let Some((_, pos_us)) = self.pending_resume_us.take()
            && ResumePrompt::should_offer(pos_us, self.duration_us, self.settings.resume_mode)
            && self.settings.resume_mode == ResumeMode::Ask
        {
            self.resume_prompt = Some(ResumePrompt::new(pos_us));
        }
        // Apply remembered audio & subtitle language preferences automatically.
        if self.settings.remember_track_langs {
            if !self.settings.preferred_audio_langs.is_empty() && probe.audio_tracks.len() > 1 {
                let langs: Vec<Option<&str>> = probe
                    .audio_tracks
                    .iter()
                    .map(|t| t.language.as_deref())
                    .collect();
                if let Some(idx) = AppSettings::pick_preferred_track_index(
                    &self.settings.preferred_audio_langs,
                    &langs,
                ) && idx > 0
                {
                    let tid = probe.audio_tracks[idx].id;
                    self.active_audio_track = Some(tid);
                    let _ = self
                        .handle
                        .send(PlaybackCommand::SelectAudioTrack(Some(tid)));
                }
            }
            let has_sidecar = self
                .tabs
                .get(self.active_tab)
                .is_some_and(|t| t.primary_sub.is_some());
            if !has_sidecar
                && !self.settings.preferred_sub_langs.is_empty()
                && !probe.subtitle_tracks.is_empty()
            {
                let langs: Vec<Option<&str>> = probe
                    .subtitle_tracks
                    .iter()
                    .map(|t| t.language.as_deref())
                    .collect();
                if let Some(idx) = AppSettings::pick_preferred_track_index(
                    &self.settings.preferred_sub_langs,
                    &langs,
                ) {
                    let tid = probe.subtitle_tracks[idx].id;
                    self.active_sub_track = Some(tid);
                    self.sub_visible = true;
                    let _ = self
                        .handle
                        .send(PlaybackCommand::SelectSubtitleTrack(Some(tid)));
                }
            }
        }
        if let (Some(lib), MediaSource::LocalFile(path)) = (self.library.as_mut(), &probe.source) {
            let v = probe.video_tracks.first();
            let a = probe.audio_tracks.first();
            let _ = lib.record_probe(
                path,
                &title,
                probe.container.duration_us,
                v.map(|x| x.width),
                v.map(|x| x.height),
                v.map(|x| x.codec.as_str()),
                a.map(|x| x.codec.as_str()),
            );
        }
        self.refresh_recent_and_bookmarks();
        self.rebuild_palette_dynamic();
        if !self.has_video_track
            && let MediaSource::LocalFile(ref path) = probe.source
        {
            let p = path.clone();
            let tx = self.wave_tx.clone();
            let _ = thread::Builder::new()
                .name("vl-wave".into())
                .spawn(move || {
                    if let Some(peaks) = extract_waveform_peaks(&p, 96) {
                        let _ = tx.try_send(peaks);
                    }
                });
        }
    }

    fn execute_action(&mut self, action_id: &str, window: &mut Window, cx: &mut App) {
        if let Some(theme_id) = action_id.strip_prefix("theme.set.") {
            if let Some(idx) = self.theme_ids.iter().position(|id| id == theme_id) {
                self.theme_index = idx;
                self.settings.theme = theme_id.to_string();
                self.save_settings();
                let name = self.current_theme().name.clone();
                self.show_osd(format!("Theme: {name}"));
            }
            return;
        }
        if let Some(raw_id) = action_id.strip_prefix("dyn.atrack.") {
            if let Ok(id) = raw_id.parse::<u32>() {
                self.select_audio_track(Some(TrackId(id)), &format!("#{id}"));
            }
            return;
        }
        if let Some(raw_id) = action_id.strip_prefix("dyn.vtrack.") {
            if let Ok(id) = raw_id.parse::<u32>() {
                self.select_video_track(Some(TrackId(id)), &format!("#{id}"));
            }
            return;
        }
        if let Some(raw_id) = action_id.strip_prefix("dyn.strack.") {
            if let Ok(id) = raw_id.parse::<u32>() {
                self.select_embedded_subtitle(TrackId(id), format!("#{id}"));
            }
            return;
        }
        if let Some(raw_idx) = action_id.strip_prefix("dyn.chap.") {
            if let Ok(i) = raw_idx.parse::<usize>()
                && let Some((start, ch_title)) = self
                    .last_probe
                    .as_ref()
                    .and_then(|p| p.chapters.get(i))
                    .map(|ch| (ch.start_us, ch.title.clone()))
            {
                self.record_seek_undo(start);
                let _ = self.handle.send(PlaybackCommand::SeekTo {
                    target_us: start,
                    mode: SeekMode::Exact,
                });
                self.show_osd(format!("Chapter: {ch_title}"));
            }
            return;
        }
        if let Some(raw_us) = action_id.strip_prefix("dyn.bm.") {
            if let Ok(pos_us) = raw_us.parse::<i64>() {
                self.record_seek_undo(pos_us);
                let _ = self.handle.send(PlaybackCommand::SeekTo {
                    target_us: pos_us,
                    mode: SeekMode::Exact,
                });
                self.show_osd(format!("Bookmark: {}", format_timecode(pos_us)));
            }
            return;
        }
        if let Some(raw_idx) = action_id.strip_prefix("dyn.recent.") {
            if let Ok(i) = raw_idx.parse::<usize>()
                && let Some(entry) = self.recent_files.get(i).cloned()
            {
                self.open_in_tab(MediaSource::LocalFile(PathBuf::from(entry.path)), false);
            }
            return;
        }
        match action_id {
            "media.open" => dialogs::pick_open_files(self.dialog_tx.clone(), false),
            "media.open_playlist" => dialogs::pick_open_files(self.dialog_tx.clone(), true),
            "media.network" => self.open_modal(ModalKind::NetworkStream),
            "media.folder" => dialogs::pick_folder(self.dialog_tx.clone()),
            "media.archive" => dialogs::pick_archive(self.dialog_tx.clone()),
            "media.convert" => self.open_modal(ModalKind::ConvertSave),
            "media.quit" => cx.quit(),
            "playback.jump" => self.open_modal(ModalKind::JumpToTime),
            "playback.prev" => self.advance_playlist(-1, false),
            "playback.next" => self.advance_playlist(1, false),
            "playback.repeat" => {
                self.repeat_mode = self.repeat_mode.next();
                self.show_osd(format!("Repeat: {}", self.repeat_mode.label()));
            }
            "playback.shuffle" => {
                self.shuffle = !self.shuffle;
                self.show_osd(if self.shuffle {
                    "Shuffle: On"
                } else {
                    "Shuffle: Off"
                });
            }
            "playlist.toggle" => self.playlist_open = !self.playlist_open,
            "sub.add_file" => dialogs::pick_subtitle(self.dialog_tx.clone()),
            "audio.delay_minus" => self.adjust_audio_delay(-50),
            "audio.delay_plus" => self.adjust_audio_delay(50),
            "tools.effects" => {
                self.effects_tab = EffectsTab::Audio;
                self.open_modal(ModalKind::Effects);
            }
            "tools.media_info" => self.open_modal(ModalKind::MediaInfo),
            "view.minimal" => {
                self.minimal_ui = !self.minimal_ui;
                self.open_menu = None;
                self.show_osd(if self.minimal_ui {
                    "Minimal interface (Ctrl+H)"
                } else {
                    "Full interface"
                });
            }
            "view.always_hud" => {
                self.always_show_hud = !self.always_show_hud;
                self.show_osd(if self.always_show_hud {
                    "Controls pinned"
                } else {
                    "Controls auto-hide"
                });
            }
            "help.shortcuts" => self.open_modal(ModalKind::Shortcuts),
            "help.about" => self.open_modal(ModalKind::About),
            "playback.toggle" => {
                let _ = self.handle.send(PlaybackCommand::TogglePlayPause);
            }
            "playback.stop" => {
                let _ = self.handle.send(PlaybackCommand::Stop);
            }
            "playback.step_fwd" => {
                let _ = self
                    .handle
                    .send(PlaybackCommand::StepFrame { forward: true });
            }
            "playback.step_bwd" => {
                let _ = self
                    .handle
                    .send(PlaybackCommand::StepFrame { forward: false });
            }
            "playback.ab_start" => {
                let _ = self.handle.send(PlaybackCommand::SetAbLoopStart);
            }
            "playback.ab_end" => {
                let _ = self.handle.send(PlaybackCommand::SetAbLoopEnd);
            }
            "playback.ab_clear" => {
                let _ = self.handle.send(PlaybackCommand::ClearAbLoop);
                self.show_osd("A-B loop cleared");
            }
            "tools.record" => self.toggle_recording(),
            "tools.export_clip" => self.export_ab_clip(false),
            "tools.export_gif" => self.export_ab_clip(true),
            "tools.preferences" => self.open_modal(ModalKind::Preferences),
            "tools.clear_cache" => {
                if let Some(home) = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
                {
                    let cache_root = home.join(".cache").join("veela");
                    let _ = std::fs::remove_dir_all(cache_root.join("thumbnails"));
                    let _ = std::fs::remove_dir_all(cache_root.join("posters"));
                }
                self.media_metadata = None;
                self.media_poster = None;
                self.home.reload();
                self.show_osd("Cleared thumbnail & poster cache");
            }
            "playback.bookmark_add" => self.add_bookmark_at_current(),
            "playback.undo_seek" => self.undo_last_seek(),
            "sub.sync_heard" => {
                if let Some(delta) = self.sub_sync_tap.mark_heard(self.position_us) {
                    self.adjust_sub_delay(delta);
                } else {
                    self.show_osd("Sub sync: marked heard audio (press H on subtitle)");
                }
            }
            "sub.sync_seen" => {
                if let Some(delta) = self.sub_sync_tap.mark_seen(self.position_us) {
                    self.adjust_sub_delay(delta);
                } else {
                    self.show_osd("Sub sync: marked seen subtitle (press G on audio)");
                }
            }
            "library.toggle" => {
                self.library_open = !self.library_open;
                if self.library_open {
                    self.refresh_library();
                }
            }
            "audio.eq" => {
                self.eq_open = !self.eq_open;
            }
            "audio.compressor" => {
                self.compressor_on = !self.compressor_on;
                if let Some(ref ctrl) = self.audio_controls {
                    ctrl.set_compressor(self.compressor_on);
                }
                self.show_osd(if self.compressor_on {
                    "Night compressor: On"
                } else {
                    "Night compressor: Off"
                });
            }
            "video.snapshot" => self.take_snapshot(),
            "video.color_reset" => {
                self.color_adj = ColorAdjustments::default();
                if let Some(p) = &self.presenter {
                    p.send(RenderCmd::SetColorAdj(self.color_adj));
                }
                self.show_osd("Color: Neutral");
            }
            "video.color_cinema" => {
                self.color_adj = ColorAdjustments {
                    brightness: 0.01,
                    contrast: 1.08,
                    saturation: 1.06,
                    gamma: 0.98,
                    hue: 0.0,
                };
                if let Some(p) = &self.presenter {
                    p.send(RenderCmd::SetColorAdj(self.color_adj));
                }
                self.show_osd("Color: Cinema Pop");
            }
            "video.color_vivid" => {
                self.color_adj = ColorAdjustments {
                    brightness: 0.02,
                    contrast: 1.12,
                    saturation: 1.22,
                    gamma: 1.0,
                    hue: 0.0,
                };
                if let Some(p) = &self.presenter {
                    p.send(RenderCmd::SetColorAdj(self.color_adj));
                }
                self.show_osd("Color: Vivid");
            }
            "audio.mute" => {
                let _ = self.handle.send(PlaybackCommand::ToggleMute);
            }
            "view.fullscreen" => window.toggle_fullscreen(),
            "view.inspector" => self.inspector_open = !self.inspector_open,
            "theme.switch" => self.cycle_theme(),
            "theme.reload" => self.reload_themes(),
            "sub.toggle" => {
                self.sub_visible = !self.sub_visible;
                if let Some(p) = &self.presenter {
                    p.send(RenderCmd::SetSubVisible(self.sub_visible));
                }
                self.show_osd(if self.sub_visible {
                    "Subtitles: On"
                } else {
                    "Subtitles: Off"
                });
            }
            "sub.delay_minus" => self.adjust_sub_delay(-50),
            "sub.delay_plus" => self.adjust_sub_delay(50),
            "sub.download_online" => {
                self.open_modal(ModalKind::OnlineSubtitles);
                if let Some(MediaSource::LocalFile(path)) = self
                    .tabs
                    .get(self.active_tab)
                    .and_then(|t| t.source.clone())
                {
                    let q = crate::online::clean_title_query(&path);
                    self.modal_input = q.clone();
                    self.online_sub_hits.clear();
                    self.online_sub_status = Some("Searching…".into());
                    let tx = self.online_sub_tx.clone();
                    let _ = thread::Builder::new()
                        .name("vl-sub-search".into())
                        .spawn(move || {
                            let _ = tx.try_send(crate::online::search_subtitles(&q, "en"));
                        });
                } else {
                    self.online_sub_hits.clear();
                    self.online_sub_status =
                        Some("Enter a movie/show name and press Search.".into());
                }
            }
            "sub.generate" => {
                if self.auto_sub_busy {
                    self.show_osd("Subtitle generation already running…");
                } else if let Some(MediaSource::LocalFile(path)) = self
                    .tabs
                    .get(self.active_tab)
                    .and_then(|t| t.source.clone())
                {
                    self.auto_sub_busy = true;
                    self.show_osd("Starting local Whisper transcription…");
                    spawn_generate_subtitles(path, self.auto_sub_tx.clone());
                } else {
                    self.show_osd("Open a local video file first");
                }
            }
            "sub.clear" => {
                self.active_sub_track = None;
                self.active_live_sub_gen = None;
                while self.live_sub_rx.try_recv().is_ok() {}
                let _ = self.handle.send(PlaybackCommand::SelectSubtitleTrack(None));
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.primary_sub = None;
                    tab.secondary_sub = None;
                }
                if let Some(p) = &self.presenter {
                    p.send(RenderCmd::ClearSub(SubtitleSlot::Primary));
                    p.send(RenderCmd::ClearSub(SubtitleSlot::Secondary));
                }
                self.show_osd("Subtitles cleared");
            }
            "tab.new" => {
                self.save_active_tab_state();
                self.tabs.push(MediaTab::empty());
                self.activate_tab(self.tabs.len() - 1);
            }
            "tab.next" => {
                if self.tabs.len() > 1 {
                    self.activate_tab((self.active_tab + 1) % self.tabs.len());
                }
            }
            "tab.close" if self.tabs.len() > 1 => {
                self.save_active_tab_state();
                self.tabs.remove(self.active_tab);
                let next = self.active_tab.min(self.tabs.len() - 1);
                self.activate_tab_no_save(next);
            }
            _ => {}
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.hud.wake();
        let ks = &event.keystroke;
        let key = ks.key.as_str();

        if ks.modifiers.control && !ks.modifiers.alt && key == "h" && !event.is_held {
            self.app_view = match self.app_view {
                AppView::Home => AppView::Player,
                AppView::Player => AppView::Home,
            };
            self.home.context_menu = None;
            cx.notify();
            return;
        }

        if self.app_view == AppView::Home && self.active_modal.is_none() && !self.palette_open {
            if self.home.filter_editing {
                let action = self.home.filter_input_state.handle_key(
                    key,
                    ks.key_char.as_deref(),
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    || {
                        cx.read_from_clipboard()
                            .and_then(|i| i.text().map(|t| t.to_string()))
                    },
                    |text| cx.write_to_clipboard(ClipboardItem::new_string(text)),
                );
                match action {
                    crate::text_input::TextInputAction::Cancel
                    | crate::text_input::TextInputAction::Submit => {
                        self.home.filter_editing = false;
                    }
                    crate::text_input::TextInputAction::Changed => {
                        self.home.filter = self.home.filter_input_state.value.clone();
                        self.home.sort_and_filter();
                    }
                    crate::text_input::TextInputAction::None => {}
                }
                cx.notify();
                return;
            }
            if self.home.path_editing {
                let action = self.home.path_input_state.handle_key(
                    key,
                    ks.key_char.as_deref(),
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    || {
                        cx.read_from_clipboard()
                            .and_then(|i| i.text().map(|t| t.to_string()))
                    },
                    |text| cx.write_to_clipboard(ClipboardItem::new_string(text)),
                );
                match action {
                    crate::text_input::TextInputAction::Cancel => {
                        self.home.path_editing = false;
                    }
                    crate::text_input::TextInputAction::Submit => {
                        let raw = self.home.path_input_state.value.trim().to_string();
                        let target = std::path::PathBuf::from(&raw);
                        self.home.path_editing = false;
                        if target.is_dir() {
                            self.home.navigate(target);
                        } else if !raw.is_empty() {
                            self.show_osd(format!("Folder not found: {raw}"));
                        }
                    }
                    crate::text_input::TextInputAction::Changed
                    | crate::text_input::TextInputAction::None => {}
                }
                cx.notify();
                return;
            }
            if ks.modifiers.control && !ks.modifiers.alt && key == "j" && !event.is_held {
                if let Some(entry) = self.home.selected_entry().cloned() {
                    self.media_metadata = None;
                    self.media_poster = self.home.poster_for(&entry.path);
                    if !entry.is_dir {
                        self.meta_loading = true;
                        self.meta_loading_started = Instant::now();
                        let query = crate::online::clean_title_query(&entry.path);
                        let episode = crate::online::parse_season_episode(&entry.path);
                        let tx = self.meta_tx.clone();
                        let _ =
                            thread::Builder::new()
                                .name("vl-home-info".into())
                                .spawn(move || {
                                    let _ = tx.try_send(crate::online::fetch_metadata_for_episode(
                                        &query, episode,
                                    ));
                                });
                    } else {
                        self.meta_loading = false;
                    }
                    self.open_modal(ModalKind::MediaInfo);
                    cx.notify();
                }
                return;
            }
            if ks.modifiers.control && !ks.modifiers.alt && key == "l" && !event.is_held {
                let path = self.home.current_dir.to_string_lossy().into_owned();
                self.home.path_input_state.set(path, true);
                self.home.path_editing = true;
                cx.notify();
                return;
            }
            match key {
                "escape" => {
                    if self.home.context_menu.take().is_some() {
                        cx.notify();
                        return;
                    }
                    self.app_view = AppView::Player;
                    cx.notify();
                    return;
                }
                "up" if ks.modifiers.alt => {
                    self.home.go_up();
                    cx.notify();
                    return;
                }
                "left" if ks.modifiers.alt => {
                    self.home.go_back();
                    cx.notify();
                    return;
                }
                "right" if ks.modifiers.alt => {
                    self.home.go_forward();
                    cx.notify();
                    return;
                }
                "backspace" => {
                    self.home.go_up();
                    cx.notify();
                    return;
                }
                "left" => {
                    if self.home.view_mode == crate::home_view::HomeViewMode::Grid
                        && self.home.selected > 0
                    {
                        self.home.selected -= 1;
                        self.home.scroll_to_selected();
                        cx.notify();
                        return;
                    }
                }
                "right" => {
                    if self.home.view_mode == crate::home_view::HomeViewMode::Grid
                        && self.home.selected + 1 < self.home.filtered.len()
                    {
                        self.home.selected += 1;
                        self.home.scroll_to_selected();
                        cx.notify();
                        return;
                    }
                }
                "up" => {
                    let step = if self.home.view_mode == crate::home_view::HomeViewMode::Grid {
                        let gw = (f32::from(self.home.scroll_handle.bounds().size.width) - 32.0)
                            .max(200.0);
                        (((gw + 14.0) / 214.0).floor() as usize).max(1)
                    } else {
                        1
                    };
                    if self.home.selected >= step {
                        self.home.selected -= step;
                        self.home.scroll_to_selected();
                    }
                    cx.notify();
                    return;
                }
                "down" => {
                    let step = if self.home.view_mode == crate::home_view::HomeViewMode::Grid {
                        let gw = (f32::from(self.home.scroll_handle.bounds().size.width) - 32.0)
                            .max(200.0);
                        (((gw + 14.0) / 214.0).floor() as usize).max(1)
                    } else {
                        1
                    };
                    let len = self.home.filtered.len();
                    if self.home.selected + step < len {
                        self.home.selected += step;
                        self.home.scroll_to_selected();
                    } else if step > 1 && self.home.selected + 1 < len {
                        self.home.selected = len - 1;
                        self.home.scroll_to_selected();
                    }
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(entry) = self.home.selected_entry().cloned() {
                        if entry.is_dir {
                            self.home.navigate(entry.path);
                        } else {
                            self.open_in_tab(MediaSource::LocalFile(entry.path), false);
                            self.app_view = AppView::Player;
                        }
                    }
                    cx.notify();
                    return;
                }
                _ => {
                    if !ks.modifiers.control
                        && !ks.modifiers.alt
                        && let Some(s) = &ks.key_char
                        && let Some(ch) = s.chars().next()
                        && self.home.handle_type_seek(ch)
                    {
                        self.home.scroll_to_selected();
                        cx.notify();
                        return;
                    }
                }
            }
        }

        if let Some(modal) = self.active_modal {
            if matches!(modal, ModalKind::NetworkStream | ModalKind::JumpToTime) {
                let mut ti = crate::text_input::TextInputState::default();
                ti.set(self.modal_input.clone(), false);
                let action = ti.handle_key(
                    key,
                    ks.key_char.as_deref(),
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    || {
                        cx.read_from_clipboard()
                            .and_then(|i| i.text().map(|t| t.to_string()))
                    },
                    |text| cx.write_to_clipboard(ClipboardItem::new_string(text)),
                );
                match action {
                    crate::text_input::TextInputAction::Cancel => {
                        self.active_modal = None;
                        self.modal_input.clear();
                    }
                    crate::text_input::TextInputAction::Submit => self.submit_modal(),
                    crate::text_input::TextInputAction::Changed => {
                        self.modal_input = ti.value;
                    }
                    crate::text_input::TextInputAction::None => {}
                }
                cx.notify();
                return;
            }
            if key == "escape" && !event.is_held {
                self.active_modal = None;
                cx.notify();
                return;
            }
            if key == "enter" && modal == ModalKind::ConvertSave && !event.is_held {
                self.submit_modal();
                cx.notify();
                return;
            }
        }

        if self.palette_open {
            let hit_count = self.palette.search(&self.palette_query).len().min(10);
            match key {
                "escape" => {
                    self.palette_open = false;
                    self.palette_query.clear();
                    self.palette_selected = 0;
                }
                "left" => {
                    if self.home.view_mode == crate::home_view::HomeViewMode::Grid
                        && self.home.selected > 0
                    {
                        self.home.selected -= 1;
                        self.home.scroll_to_selected();
                        cx.notify();
                        return;
                    }
                }
                "right" => {
                    if self.home.view_mode == crate::home_view::HomeViewMode::Grid
                        && self.home.selected + 1 < self.home.filtered.len()
                    {
                        self.home.selected += 1;
                        self.home.scroll_to_selected();
                        cx.notify();
                        return;
                    }
                }
                "up" => {
                    if hit_count > 0 {
                        self.palette_selected = if self.palette_selected == 0 {
                            hit_count - 1
                        } else {
                            self.palette_selected - 1
                        };
                    }
                }
                "down" => {
                    if hit_count > 0 {
                        self.palette_selected = (self.palette_selected + 1) % hit_count;
                    }
                }
                "backspace" => {
                    self.palette_query.pop();
                    self.palette_selected = 0;
                }
                "enter" => {
                    let hits = self.palette.search(&self.palette_query);
                    let idx = self.palette_selected.min(hits.len().saturating_sub(1));
                    if let Some(hit) = hits.get(idx) {
                        let id = hit.action.id.clone();
                        self.palette_open = false;
                        self.palette_query.clear();
                        self.palette_selected = 0;
                        self.execute_action(&id, window, cx);
                    }
                }
                _ => {
                    if let Some(ch) = &ks.key_char
                        && !ks.modifiers.control
                        && !ks.modifiers.alt
                    {
                        self.palette_query.push_str(ch);
                        self.palette_selected = 0;
                    }
                }
            }
            cx.notify();
            return;
        }

        if ks.modifiers.control && key == "," {
            if !event.is_held {
                self.open_modal(ModalKind::Preferences);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "b" {
            if !event.is_held {
                self.add_bookmark_at_current();
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "z" {
            if !event.is_held {
                self.undo_last_seek();
                cx.notify();
            }
            return;
        }
        if key == "enter"
            && !event.is_held
            && self.active_modal.is_none()
            && let Some(rp) = self.resume_prompt.take()
        {
            self.record_seek_undo(rp.position_us);
            let _ = self.handle.send(PlaybackCommand::SeekTo {
                target_us: rp.position_us,
                mode: SeekMode::Exact,
            });
            self.show_osd(format!("Resumed at {}", format_timecode(rp.position_us)));
            cx.notify();
            return;
        }

        if ks.modifiers.control && key == "o" {
            if !event.is_held {
                self.open_menu = None;
                dialogs::pick_open_files(self.dialog_tx.clone(), false);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "u" {
            if !event.is_held {
                self.open_modal(ModalKind::NetworkStream);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "g" {
            if !event.is_held {
                self.open_modal(ModalKind::JumpToTime);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "j" {
            if !event.is_held {
                self.open_modal(ModalKind::MediaInfo);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "p" {
            if !event.is_held {
                self.playlist_open = !self.playlist_open;
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "h" {
            if !event.is_held {
                self.execute_action("view.minimal", window, cx);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "q" {
            if !event.is_held {
                cx.quit();
            }
            return;
        }

        if ks.modifiers.control && ks.modifiers.shift && key == "r" {
            if !event.is_held {
                self.reload_themes();
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && ks.modifiers.shift && key == "i" {
            if !event.is_held {
                self.inspector_open = !self.inspector_open;
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "k" {
            if !event.is_held {
                self.refresh_recent_and_bookmarks();
                self.rebuild_palette_dynamic();
                self.palette_open = true;
                self.palette_query.clear();
                self.palette_selected = 0;
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "l" {
            if !event.is_held {
                self.library_open = !self.library_open;
                if self.library_open {
                    self.refresh_library();
                }
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "e" {
            if !event.is_held {
                self.eq_open = !self.eq_open;
                cx.notify();
            }
            return;
        }
        if self.library_open {
            let mut ti = crate::text_input::TextInputState::default();
            ti.set(self.library_query.clone(), false);
            let action = ti.handle_key(
                key,
                ks.key_char.as_deref(),
                ks.modifiers.control,
                ks.modifiers.alt,
                || {
                    cx.read_from_clipboard()
                        .and_then(|i| i.text().map(|t| t.to_string()))
                },
                |text| cx.write_to_clipboard(ClipboardItem::new_string(text)),
            );
            match action {
                crate::text_input::TextInputAction::Cancel => {
                    self.library_open = false;
                    self.peek_summary = None;
                }
                crate::text_input::TextInputAction::Changed => {
                    self.library_query = ti.value;
                    self.refresh_library();
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if ks.modifiers.control && key == "t" {
            if !event.is_held {
                self.cycle_theme();
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "n" {
            if !event.is_held {
                self.execute_action("tab.new", window, cx);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "w" {
            if !event.is_held {
                self.execute_action("tab.close", window, cx);
                cx.notify();
            }
            return;
        }
        if ks.modifiers.control && key == "tab" {
            if !event.is_held {
                self.execute_action("tab.next", window, cx);
                cx.notify();
            }
            return;
        }

        match key {
            "space" if !event.is_held => {
                self.open_menu = None;
                let _ = self.handle.send(PlaybackCommand::TogglePlayPause);
            }
            "space" => return,
            "left" => {
                let _ = self.handle.send(PlaybackCommand::SeekRelative {
                    delta_us: -5_000_000,
                    mode: SeekMode::Exact,
                });
            }
            "right" => {
                let _ = self.handle.send(PlaybackCommand::SeekRelative {
                    delta_us: 5_000_000,
                    mode: SeekMode::Exact,
                });
            }
            "up" => {
                let next = (self.volume + 0.05).min(2.0);
                self.volume = next;
                self.muted = false;
                let _ = self.handle.send(PlaybackCommand::SetVolume(next));
                let _ = self.handle.send(PlaybackCommand::SetMuted(false));
                self.persist_volume();
                self.show_osd(format!("Volume: {:.0}%", next * 100.0));
            }
            "down" => {
                let next = (self.volume - 0.05).max(0.0);
                self.volume = next;
                let should_mute = next <= 0.001;
                self.muted = should_mute;
                let _ = self.handle.send(PlaybackCommand::SetVolume(next));
                let _ = self.handle.send(PlaybackCommand::SetMuted(should_mute));
                self.persist_volume();
                self.show_osd(format!("Volume: {:.0}%", next * 100.0));
            }
            "m" if !event.is_held => {
                let next_muted = !self.muted;
                self.muted = next_muted;
                let _ = self.handle.send(PlaybackCommand::SetMuted(next_muted));
                self.persist_volume();
                self.show_osd(if next_muted { "Muted" } else { "Unmuted" });
            }
            "v" if !event.is_held => {
                self.execute_action("sub.toggle", window, cx);
            }
            "z" => self.adjust_sub_delay(-50),
            "x" => self.adjust_sub_delay(50),
            "g" if !event.is_held => self.execute_action("sub.sync_heard", window, cx),
            "h" if !event.is_held => self.execute_action("sub.sync_seen", window, cx),
            "p" if !event.is_held => self.advance_playlist(-1, false),
            "n" if !event.is_held => self.advance_playlist(1, false),
            "r" if !ks.modifiers.shift && !event.is_held => {
                self.repeat_mode = self.repeat_mode.next();
                self.show_osd(format!("Repeat: {}", self.repeat_mode.label()));
            }
            "e" => {
                let _ = self.handle.send(PlaybackCommand::StepFrame {
                    forward: !ks.modifiers.shift,
                });
            }
            "f" if !event.is_held => window.toggle_fullscreen(),
            "i" if !event.is_held => self.inspector_open = !self.inspector_open,
            "[" if !event.is_held => {
                let _ = self.handle.send(PlaybackCommand::SetAbLoopStart);
                self.show_osd("A-B loop start set");
            }
            "]" if !event.is_held => {
                let _ = self.handle.send(PlaybackCommand::SetAbLoopEnd);
                self.show_osd("A-B loop end set");
            }
            "\\" if !event.is_held => {
                let _ = self.handle.send(PlaybackCommand::ClearAbLoop);
                self.show_osd("A-B loop cleared");
            }
            "s" if ks.modifiers.shift && !event.is_held => {
                self.take_snapshot();
            }
            "r" if ks.modifiers.shift && !event.is_held => {
                self.toggle_recording();
            }
            "s" if !event.is_held => {
                let _ = self.handle.send(PlaybackCommand::Stop);
            }
            "escape" if !event.is_held => {
                if self.context_menu_pos.is_some() {
                    self.context_menu_pos = None;
                } else if self.open_menu.is_some() {
                    self.open_menu = None;
                } else if self.palette_open {
                    self.palette_open = false;
                } else if self.active_modal.is_some() {
                    self.active_modal = None;
                } else if self.resume_prompt.is_some() {
                    self.resume_prompt = None;
                } else if self.playlist_open {
                    self.playlist_open = false;
                } else if self.library_open {
                    self.library_open = false;
                } else if self.inspector_open || self.eq_open || self.peek_summary.is_some() {
                    self.inspector_open = false;
                    self.eq_open = false;
                    self.peek_summary = None;
                } else if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn target_us_from_x(&self, x_px: f32) -> Option<i64> {
        let dur = self.duration_us.filter(|d| *d > 0)?;
        let frac = ((x_px - self.seek_bar_left) / self.seek_bar_width.max(1.0)).clamp(0.0, 1.0);
        Some((frac as f64 * dur as f64).round() as i64)
    }

    fn begin_scrub(&mut self, x_px: f32) {
        self.scrub_drag_origin_x = Some(x_px);
        self.last_drag_seek_at = None;
        self.hud.scrubbing = true;
        self.hud.wake();
        if let Some(target) = self.target_us_from_x(x_px) {
            self.position_us = target;
            self.hud.scrub_preview_us = Some(target);
        }
    }

    fn drag_scrub(&mut self, x_px: f32) {
        let Some(origin) = self.scrub_drag_origin_x else {
            return;
        };
        let Some(target) = self.target_us_from_x(x_px) else {
            return;
        };
        self.position_us = target;
        if (x_px - origin).abs() > 3.0 {
            let ready = self
                .last_drag_seek_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(60));
            if ready {
                self.last_drag_seek_at = Some(Instant::now());
                let cmd = self.hud.drag_scrub(target);
                let _ = self.handle.send(cmd);
            }
        }
    }

    fn finish_scrub(&mut self, x_px: f32) {
        self.scrub_drag_origin_x = None;
        self.last_drag_seek_at = None;
        if let Some(target) = self.target_us_from_x(x_px) {
            self.record_seek_undo(target);
            self.position_us = target;
            let cmd = self.hud.release_scrub(target);
            let _ = self.handle.send(cmd);
        } else {
            self.hud.scrubbing = false;
            self.hud.scrub_preview_us = None;
        }
    }

    fn update_hover(&mut self, x_px: f32, y_px: f32, vp_h: f32) {
        if self.dragging_volume || self.minimal_ui {
            self.hover_us = None;
            return;
        }
        let over_y = y_px >= vp_h - 90.0 && y_px <= vp_h - 14.0;
        let over_x = x_px >= self.seek_bar_left && x_px <= self.seek_bar_left + self.seek_bar_width;
        if over_y
            && over_x
            && self.has_video_track
            && let Some(target) = self.target_us_from_x(x_px)
        {
            self.hover_us = Some(target);
            self.hover_x = x_px;
            let bucket = target / 1_000_000;
            if self.last_thumb_req_bucket != Some(bucket) {
                self.last_thumb_req_bucket = Some(bucket);
                let _ = self
                    .thumb_worker
                    .req_tx
                    .try_send(ThumbReq::Fetch { target_us: target });
            }
        } else {
            self.hover_us = None;
        }
    }

    fn cycle_speed(&mut self) {
        const SPEEDS: [f64; 5] = [0.5, 1.0, 1.25, 1.5, 2.0];
        let next = SPEEDS
            .iter()
            .copied()
            .find(|s| *s > self.speed + 0.05)
            .unwrap_or(SPEEDS[0]);
        let _ = self.handle.send(PlaybackCommand::SetSpeed(next));
        self.show_osd(format!("Speed: {next:.2}×"));
    }

    fn render_dropdown_menu(
        &self,
        menu: TopMenu,
        theme: &Theme,
        vp_w: f32,
        vp_h: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let c = &theme.colors;
        let glass = glass_for_blur(c.glass_bg, self.settings.acrylic_blur);
        let border_strong = to_gpui(c.border_strong);
        let border_subtle = to_gpui(c.border_subtle);
        let text_primary = to_gpui(c.text_primary);
        let text_muted = to_gpui(c.text_muted);
        let surface_elevated = to_gpui(c.surface_elevated);
        let accent = to_gpui(c.accent);

        let raw_left: f32 = match menu {
            TopMenu::Media => 86.0,
            TopMenu::Playback => 140.0,
            TopMenu::Audio => 210.0,
            TopMenu::Video => 260.0,
            TopMenu::Subtitle => 310.0,
            TopMenu::Tools => 372.0,
            TopMenu::View => 420.0,
            TopMenu::Help => 466.0,
        };
        let menu_w = 264.0_f32;
        let left = raw_left.clamp(12.0, (vp_w - menu_w - 12.0).max(12.0));
        let max_h = (vp_h - 90.0).max(200.0);

        let drop_a = self.dropdown_anim.clamp(0.0, 1.0);
        let mut panel = div()
            .id("vlc-dropdown-menu")
            .occlude()
            .absolute()
            .top(px(40.0 - (1.0 - drop_a) * 6.0))
            .left(px(left))
            .w(px(menu_w))
            .max_h(px(max_h))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(6.0))
            .rounded(px(theme.metrics.radius_md))
            .bg(glass)
            .border_1()
            .border_color(border_strong)
            .shadow(acrylic_shadows(theme.appearance, true))
            .opacity(drop_a)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        let sep = |panel: gpui::Stateful<gpui::Div>| {
            panel.child(div().w_full().h(px(1.0)).my(px(3.0)).bg(border_subtle))
        };
        let hdr = |panel: gpui::Stateful<gpui::Div>, label: &str| {
            panel.child(
                div()
                    .px(px(10.0))
                    .pt(px(4.0))
                    .pb(px(2.0))
                    .text_xs()
                    .text_color(text_muted)
                    .child(label.to_string()),
            )
        };
        let mut seq = 0usize;
        type MenuAction = Box<dyn Fn(&mut PlayerView, &mut Window, &mut App) + 'static>;
        let next_tip = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
        let next_tip_use = next_tip.clone();
        let mut add_item = |panel: gpui::Stateful<gpui::Div>,
                            label: String,
                            shortcut: &'static str,
                            checked: bool,
                            action: MenuAction| {
            let id = format!("mi-{}-{seq}", menu.label());
            seq += 1;
            let prefix = if checked { "● " } else { "   " };
            let mut row = div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(theme.metrics.radius_sm))
                .cursor_pointer()
                .hover(|s| s.bg(surface_elevated))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_menu = None;
                    window.focus(&view.focus_handle, cx);
                    action(view, window, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(if checked { accent } else { text_primary })
                        .child(format!("{prefix}{label}")),
                )
                .child(div().text_xs().text_color(text_muted).child(shortcut));
            if let Some(full) = next_tip_use.borrow_mut().take() {
                row = row.tooltip(full_text_tooltip(full, theme));
            }
            panel.child(row)
        };

        match menu {
            TopMenu::Media => {
                panel = add_item(
                    panel,
                    "Open File…".into(),
                    "Ctrl+O",
                    false,
                    Box::new(|v, _, _| {
                        dialogs::pick_open_files(v.dialog_tx.clone(), false);
                    }),
                );
                panel = add_item(
                    panel,
                    "Add Files to Playlist…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        dialogs::pick_open_files(v.dialog_tx.clone(), true);
                    }),
                );
                panel = add_item(
                    panel,
                    "Open Network Stream…".into(),
                    "Ctrl+U",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::NetworkStream);
                    }),
                );
                panel = add_item(
                    panel,
                    "Open Folder…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        dialogs::pick_folder(v.dialog_tx.clone());
                    }),
                );
                panel = add_item(
                    panel,
                    "Open Archive (.zip/.tar)…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        dialogs::pick_archive(v.dialog_tx.clone());
                    }),
                );
                if !self.recent_files.is_empty() {
                    panel = sep(panel);
                    panel = hdr(panel, "Recent Files");
                    for entry in self.recent_files.iter().take(6) {
                        let p = PathBuf::from(&entry.path);
                        let lbl = truncate_chars(&entry.title, 26);
                        let tip = (lbl != entry.title).then(|| entry.title.clone());
                        *next_tip.borrow_mut() = tip;
                        panel = add_item(
                            panel,
                            lbl,
                            "",
                            false,
                            Box::new(move |v, _, _| {
                                v.open_in_tab(MediaSource::LocalFile(p.clone()), false);
                            }),
                        );
                    }
                    panel = add_item(
                        panel,
                        "Clear Recent History".into(),
                        "",
                        false,
                        Box::new(|v, _, _| {
                            if let Some(ref lib) = v.library {
                                let _ = lib.clear_recent();
                            }
                            v.recent_files.clear();
                            v.show_osd("Cleared recent history");
                        }),
                    );
                }
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Convert / Save…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::ConvertSave);
                    }),
                );
                panel = add_item(
                    panel,
                    "Take Snapshot".into(),
                    "Shift+S",
                    false,
                    Box::new(|v, _, _| {
                        v.take_snapshot();
                    }),
                );
                let rec_lbl = if self.recorder.is_some() {
                    "Stop Recording"
                } else {
                    "Start Lossless Recording"
                };
                panel = add_item(
                    panel,
                    rec_lbl.into(),
                    "Shift+R",
                    self.recorder.is_some(),
                    Box::new(|v, _, _| {
                        v.toggle_recording();
                    }),
                );
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Quit veela".into(),
                    "Ctrl+Q",
                    false,
                    Box::new(|_, _, cx| {
                        cx.quit();
                    }),
                );
            }
            TopMenu::Playback => {
                let is_playing = self.state == PlaybackState::Playing;
                panel = add_item(
                    panel,
                    if is_playing { "Pause" } else { "Play" }.into(),
                    "Space",
                    is_playing,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::TogglePlayPause);
                    }),
                );
                panel = add_item(
                    panel,
                    "Stop".into(),
                    "S",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::Stop);
                    }),
                );
                panel = add_item(
                    panel,
                    "Previous Track".into(),
                    "P",
                    false,
                    Box::new(|v, _, _| {
                        v.advance_playlist(-1, false);
                    }),
                );
                panel = add_item(
                    panel,
                    "Next Track".into(),
                    "N",
                    false,
                    Box::new(|v, _, _| {
                        v.advance_playlist(1, false);
                    }),
                );
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Seek -10 Seconds".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::SeekRelative {
                            delta_us: -10_000_000,
                            mode: SeekMode::Exact,
                        });
                    }),
                );
                panel = add_item(
                    panel,
                    "Seek +10 Seconds".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::SeekRelative {
                            delta_us: 10_000_000,
                            mode: SeekMode::Exact,
                        });
                    }),
                );
                panel = add_item(
                    panel,
                    "Jump to Time…".into(),
                    "Ctrl+G",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::JumpToTime);
                    }),
                );
                panel = add_item(
                    panel,
                    "Step Frame Forward".into(),
                    "E",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::StepFrame { forward: true });
                    }),
                );
                panel = add_item(
                    panel,
                    "Step Frame Backward".into(),
                    "Shift+E",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::StepFrame { forward: false });
                    }),
                );
                panel = sep(panel);
                panel = hdr(panel, "Speed");
                for spd in [0.25_f64, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 4.0] {
                    panel = add_item(
                        panel,
                        format!("{spd:.2}×"),
                        "",
                        (self.speed - spd).abs() < 0.02,
                        Box::new(move |v, _, _| {
                            let _ = v.handle.send(PlaybackCommand::SetSpeed(spd));
                            v.show_osd(format!("Speed: {spd:.2}×"));
                        }),
                    );
                }
                if let Some(ref probe) = self.last_probe
                    && !probe.chapters.is_empty()
                {
                    panel = sep(panel);
                    panel = hdr(panel, "Chapters");
                    for ch in probe.chapters.iter().take(20) {
                        let start = ch.start_us;
                        let short = truncate_chars(&ch.title, 20);
                        let tip = (short != ch.title).then(|| ch.title.clone());
                        let title = format!("{} · {short}", format_timecode(start));
                        *next_tip.borrow_mut() = tip;
                        panel = add_item(
                            panel,
                            title,
                            "",
                            false,
                            Box::new(move |v, _, _| {
                                let _ = v.handle.send(PlaybackCommand::SeekTo {
                                    target_us: start,
                                    mode: SeekMode::Exact,
                                });
                            }),
                        );
                    }
                }
                panel = sep(panel);
                panel = hdr(panel, "A-B Loop & Mode");
                panel = add_item(
                    panel,
                    "Set A-B Loop Start".into(),
                    "[",
                    self.ab_start_us.is_some(),
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::SetAbLoopStart);
                        v.show_osd("A-B start set");
                    }),
                );
                panel = add_item(
                    panel,
                    "Set A-B Loop End".into(),
                    "]",
                    self.ab_end_us.is_some(),
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::SetAbLoopEnd);
                        v.show_osd("A-B end set");
                    }),
                );
                panel = add_item(
                    panel,
                    "Clear A-B Loop".into(),
                    "\\",
                    false,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::ClearAbLoop);
                        v.show_osd("A-B cleared");
                    }),
                );
                panel = add_item(
                    panel,
                    format!("Repeat: {}", self.repeat_mode.label()),
                    "R",
                    self.repeat_mode != RepeatMode::Off,
                    Box::new(|v, _, _| {
                        v.repeat_mode = v.repeat_mode.next();
                        v.show_osd(format!("Repeat: {}", v.repeat_mode.label()));
                    }),
                );
                panel = add_item(
                    panel,
                    "Shuffle Playlist".into(),
                    "",
                    self.shuffle,
                    Box::new(|v, _, _| {
                        v.shuffle = !v.shuffle;
                        v.show_osd(if v.shuffle {
                            "Shuffle: On"
                        } else {
                            "Shuffle: Off"
                        });
                    }),
                );
            }
            TopMenu::Audio => {
                panel = hdr(panel, "Audio Track");
                panel = add_item(
                    panel,
                    "Disable".into(),
                    "",
                    self.active_audio_track.is_none(),
                    Box::new(|v, _, _| {
                        v.select_audio_track(None, "Disabled");
                    }),
                );
                if let Some(ref probe) = self.last_probe {
                    for t in &probe.audio_tracks {
                        let tid = t.id;
                        let lang = t.language.as_deref().unwrap_or("und");
                        let full = format!(
                            "#{} {} · {} · {}ch",
                            tid.0,
                            t.title.as_deref().unwrap_or(lang),
                            t.codec,
                            t.channels
                        );
                        let lbl = truncate_chars(&full, 28);
                        let tip = (lbl != full).then_some(full);
                        let lbl_osd = lbl.clone();
                        *next_tip.borrow_mut() = tip;
                        panel = add_item(
                            panel,
                            lbl,
                            "",
                            self.active_audio_track == Some(tid),
                            Box::new(move |v, _, _| {
                                v.select_audio_track(Some(tid), &lbl_osd);
                            }),
                        );
                    }
                }
                panel = sep(panel);
                panel = add_item(
                    panel,
                    if self.muted { "Unmute" } else { "Mute" }.into(),
                    "M",
                    self.muted,
                    Box::new(|v, _, _| {
                        let _ = v.handle.send(PlaybackCommand::ToggleMute);
                    }),
                );
                panel = add_item(
                    panel,
                    "Volume +10%".into(),
                    "↑",
                    false,
                    Box::new(|v, _, _| {
                        let next = (v.volume + 0.10).min(2.0);
                        v.volume = next;
                        v.muted = false;
                        let _ = v.handle.send(PlaybackCommand::SetVolume(next));
                        let _ = v.handle.send(PlaybackCommand::SetMuted(false));
                        v.persist_volume();
                        v.show_osd(format!("Volume: {:.0}%", next * 100.0));
                    }),
                );
                panel = add_item(
                    panel,
                    "Volume -10%".into(),
                    "↓",
                    false,
                    Box::new(|v, _, _| {
                        let next = (v.volume - 0.10).max(0.0);
                        let should_mute = next <= 0.001;
                        v.volume = next;
                        v.muted = should_mute;
                        let _ = v.handle.send(PlaybackCommand::SetVolume(next));
                        let _ = v.handle.send(PlaybackCommand::SetMuted(should_mute));
                        v.persist_volume();
                        v.show_osd(format!("Volume: {:.0}%", next * 100.0));
                    }),
                );
                panel = add_item(
                    panel,
                    "Audio Delay -50 ms".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.adjust_audio_delay(-50);
                    }),
                );
                panel = add_item(
                    panel,
                    "Audio Delay +50 ms".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.adjust_audio_delay(50);
                    }),
                );
                panel = add_item(
                    panel,
                    format!("Reset Audio Delay ({:+} ms)", self.audio_delay_ms),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.reset_audio_delay();
                    }),
                );
                panel = sep(panel);
                panel = hdr(panel, "Stereo Mode");
                for mode in StereoMode::ALL {
                    panel = add_item(
                        panel,
                        mode.label().into(),
                        "",
                        self.stereo_mode == mode,
                        Box::new(move |v, _, _| {
                            v.set_stereo_mode(mode);
                        }),
                    );
                }
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "18-Band Equalizer…".into(),
                    "Ctrl+E",
                    self.eq_open,
                    Box::new(|v, _, _| {
                        v.eq_open = !v.eq_open;
                    }),
                );
                panel = add_item(
                    panel,
                    "Night Compressor".into(),
                    "",
                    self.compressor_on,
                    Box::new(|v, w, cx| {
                        v.execute_action("audio.compressor", w, cx);
                    }),
                );
            }
            TopMenu::Video => {
                if let Some(ref probe) = self.last_probe
                    && !probe.video_tracks.is_empty()
                {
                    panel = hdr(panel, "Video Track");
                    for t in &probe.video_tracks {
                        let tid = t.id;
                        let full = format!("#{} {} {}×{}", tid.0, t.codec, t.width, t.height);
                        let lbl = truncate_chars(&full, 28);
                        let tip = (lbl != full).then_some(full);
                        let lbl_osd = lbl.clone();
                        *next_tip.borrow_mut() = tip;
                        panel = add_item(
                            panel,
                            lbl,
                            "",
                            self.active_video_track == Some(tid),
                            Box::new(move |v, _, _| {
                                v.select_video_track(Some(tid), &lbl_osd);
                            }),
                        );
                    }
                    panel = sep(panel);
                }
                panel = add_item(
                    panel,
                    "Fullscreen".into(),
                    "F",
                    false,
                    Box::new(|_, w, _| {
                        w.toggle_fullscreen();
                    }),
                );
                panel = hdr(panel, "Zoom");
                for (z, lbl) in [
                    (0.5_f32, "50%"),
                    (1.0, "Fit (100%)"),
                    (1.5, "150%"),
                    (2.0, "200%"),
                ] {
                    panel = add_item(
                        panel,
                        lbl.into(),
                        "",
                        (self.video_geom.zoom - z).abs() < 0.02,
                        Box::new(move |v, _, _| {
                            v.video_geom.zoom = z;
                            v.apply_geometry();
                            v.show_osd(format!("Zoom: {lbl}"));
                        }),
                    );
                }
                panel = sep(panel);
                panel = hdr(panel, "Aspect Ratio");
                for asp in AspectMode::ALL {
                    panel = add_item(
                        panel,
                        asp.label().into(),
                        "",
                        self.video_geom.aspect == asp,
                        Box::new(move |v, _, _| {
                            v.video_geom.aspect = asp;
                            v.apply_geometry();
                            v.show_osd(format!("Aspect: {}", asp.label()));
                        }),
                    );
                }
                panel = sep(panel);
                panel = hdr(panel, "Crop");
                for crop in CropMode::ALL {
                    panel = add_item(
                        panel,
                        crop.label().into(),
                        "",
                        self.video_geom.crop == crop,
                        Box::new(move |v, _, _| {
                            v.video_geom.crop = crop;
                            v.apply_geometry();
                            v.show_osd(format!("Crop: {}", crop.label()));
                        }),
                    );
                }
                panel = sep(panel);
                panel = hdr(panel, "Transform");
                for (rot, lbl) in [
                    (0u8, "Rotate 0°"),
                    (1, "Rotate 90°"),
                    (2, "Rotate 180°"),
                    (3, "Rotate 270°"),
                ] {
                    panel = add_item(
                        panel,
                        lbl.into(),
                        "",
                        self.video_geom.rotation == rot,
                        Box::new(move |v, _, _| {
                            v.video_geom.rotation = rot;
                            v.apply_geometry();
                            v.show_osd(lbl);
                        }),
                    );
                }
                panel = add_item(
                    panel,
                    "Flip Horizontal".into(),
                    "",
                    self.video_geom.flip_h,
                    Box::new(|v, _, _| {
                        v.video_geom.flip_h = !v.video_geom.flip_h;
                        v.apply_geometry();
                        v.show_osd(if v.video_geom.flip_h {
                            "Flip H: On"
                        } else {
                            "Flip H: Off"
                        });
                    }),
                );
                panel = add_item(
                    panel,
                    "Flip Vertical".into(),
                    "",
                    self.video_geom.flip_v,
                    Box::new(|v, _, _| {
                        v.video_geom.flip_v = !v.video_geom.flip_v;
                        v.apply_geometry();
                        v.show_osd(if v.video_geom.flip_v {
                            "Flip V: On"
                        } else {
                            "Flip V: Off"
                        });
                    }),
                );
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Effects & Filters…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.effects_tab = EffectsTab::Video;
                        v.open_modal(ModalKind::Effects);
                    }),
                );
                panel = add_item(
                    panel,
                    "Take Snapshot".into(),
                    "Shift+S",
                    false,
                    Box::new(|v, _, _| {
                        v.take_snapshot();
                    }),
                );
            }
            TopMenu::Subtitle => {
                panel = add_item(
                    panel,
                    "Add Subtitle File…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        dialogs::pick_subtitle(v.dialog_tx.clone());
                    }),
                );
                panel = add_item(
                    panel,
                    "Toggle Subtitles".into(),
                    "V",
                    self.sub_visible,
                    Box::new(|v, w, cx| {
                        v.execute_action("sub.toggle", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Disable Subtitles".into(),
                    "",
                    !self.sub_visible,
                    Box::new(|v, _, _| {
                        v.disable_subtitles();
                    }),
                );
                if let Some(ref probe) = self.last_probe
                    && !probe.subtitle_tracks.is_empty()
                {
                    panel = sep(panel);
                    panel = hdr(panel, "Embedded Tracks");
                    for st in &probe.subtitle_tracks {
                        let tid = st.id;
                        let lang = st.language.as_deref().unwrap_or("und");
                        let full = format!(
                            "#{} {} ({:?})",
                            tid.0,
                            st.title.as_deref().unwrap_or(lang),
                            st.format
                        );
                        let lbl = truncate_chars(&full, 28);
                        let tip = (lbl != full).then_some(full);
                        let lbl_copy = lbl.clone();
                        *next_tip.borrow_mut() = tip;
                        panel = add_item(
                            panel,
                            lbl,
                            "",
                            self.active_sub_track == Some(tid),
                            Box::new(move |v, _, _| {
                                v.select_embedded_subtitle(tid, lbl_copy.clone());
                            }),
                        );
                    }
                }
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Delay -50 ms".into(),
                    "Z",
                    false,
                    Box::new(|v, _, _| {
                        v.adjust_sub_delay(-50);
                    }),
                );
                panel = add_item(
                    panel,
                    "Delay +50 ms".into(),
                    "X",
                    false,
                    Box::new(|v, _, _| {
                        v.adjust_sub_delay(50);
                    }),
                );
                panel = add_item(
                    panel,
                    "Reset Delay".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        let cur = v
                            .tabs
                            .get(v.active_tab)
                            .map(|t| t.sub_delay_ms)
                            .unwrap_or(0);
                        v.adjust_sub_delay(-cur);
                    }),
                );
                panel = sep(panel);
                panel = hdr(panel, "Subtitle Scale");
                for sc in [0.75_f64, 1.0, 1.25, 1.5, 2.0] {
                    panel = add_item(
                        panel,
                        format!("{:.0}%", sc * 100.0),
                        "",
                        (self.sub_scale - sc).abs() < 0.03,
                        Box::new(move |v, _, _| {
                            v.adjust_sub_scale(sc);
                        }),
                    );
                }
                panel = sep(panel);
                panel = add_item(
                    panel,
                    "Download Subtitles Online…".into(),
                    "",
                    false,
                    Box::new(|v, w, cx| {
                        v.execute_action("sub.download_online", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Generate Subtitles (Whisper)…".into(),
                    "",
                    false,
                    Box::new(|v, w, cx| {
                        v.execute_action("sub.generate", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Clear All Subtitles".into(),
                    "",
                    false,
                    Box::new(|v, w, cx| {
                        v.execute_action("sub.clear", w, cx);
                    }),
                );
            }
            TopMenu::Tools => {
                panel = add_item(
                    panel,
                    "Effects & Filters…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.effects_tab = EffectsTab::Audio;
                        v.open_modal(ModalKind::Effects);
                    }),
                );
                panel = add_item(
                    panel,
                    "Track Synchronization…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.effects_tab = EffectsTab::Sync;
                        v.open_modal(ModalKind::Effects);
                    }),
                );
                panel = add_item(
                    panel,
                    "Media & Codec Info…".into(),
                    "Ctrl+J",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::MediaInfo);
                    }),
                );
                panel = add_item(
                    panel,
                    "Playlist / Queue".into(),
                    "Ctrl+P",
                    self.playlist_open,
                    Box::new(|v, _, _| {
                        v.playlist_open = !v.playlist_open;
                    }),
                );
                panel = add_item(
                    panel,
                    "Library Drawer".into(),
                    "Ctrl+L",
                    self.library_open,
                    Box::new(|v, w, cx| {
                        v.execute_action("library.toggle", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Command Palette…".into(),
                    "Ctrl+K",
                    self.palette_open,
                    Box::new(|v, _, _| {
                        v.refresh_recent_and_bookmarks();
                        v.rebuild_palette_dynamic();
                        v.palette_open = true;
                        v.palette_query.clear();
                        v.palette_selected = 0;
                    }),
                );
                panel = add_item(
                    panel,
                    "Preferences…".into(),
                    "Ctrl+,",
                    self.active_modal == Some(ModalKind::Preferences),
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::Preferences);
                    }),
                );
                panel = add_item(
                    panel,
                    "Convert / Save…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::ConvertSave);
                    }),
                );
            }
            TopMenu::View => {
                panel = add_item(
                    panel,
                    "Playlist / Queue".into(),
                    "Ctrl+P",
                    self.playlist_open,
                    Box::new(|v, _, _| {
                        v.playlist_open = !v.playlist_open;
                    }),
                );
                panel = add_item(
                    panel,
                    "Library Drawer".into(),
                    "Ctrl+L",
                    self.library_open,
                    Box::new(|v, w, cx| {
                        v.execute_action("library.toggle", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Always Show Controls".into(),
                    "",
                    self.always_show_hud,
                    Box::new(|v, w, cx| {
                        v.execute_action("view.always_hud", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Minimal Interface".into(),
                    "Ctrl+H",
                    self.minimal_ui,
                    Box::new(|v, w, cx| {
                        v.execute_action("view.minimal", w, cx);
                    }),
                );
                panel = add_item(
                    panel,
                    "Nerd Stats Overlay".into(),
                    "Ctrl+Shift+I",
                    self.inspector_open,
                    Box::new(|v, _, _| {
                        v.inspector_open = !v.inspector_open;
                    }),
                );
                panel = add_item(
                    panel,
                    "Fullscreen".into(),
                    "F",
                    false,
                    Box::new(|_, w, _| {
                        w.toggle_fullscreen();
                    }),
                );
            }
            TopMenu::Help => {
                panel = add_item(
                    panel,
                    "Keyboard Shortcuts…".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::Shortcuts);
                    }),
                );
                panel = add_item(
                    panel,
                    "About veela".into(),
                    "",
                    false,
                    Box::new(|v, _, _| {
                        v.open_modal(ModalKind::About);
                    }),
                );
            }
        }
        wrap_blur_measure(
            "vlc-dropdown-wrap",
            self.measured_dropdowns[top_menu_idx(menu)].clone(),
            panel,
        )
    }

    fn render_playlist_panel(
        &self,
        theme: &Theme,
        vp_w: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let c = &theme.colors;
        let glass = glass_for_blur(c.glass_bg, self.settings.acrylic_blur);
        let border = to_gpui(c.border_subtle);
        let surface_elevated = to_gpui(c.surface_elevated);
        let text_primary = to_gpui(c.text_primary);
        let text_secondary = to_gpui(c.text_secondary);
        let text_muted = to_gpui(c.text_muted);
        let accent = to_gpui(c.accent);
        let accent_fg = to_gpui(c.accent_fg);
        let count = self.playlist.len();

        let rows = self.playlist.iter().enumerate().map(|(i, src)| {
            let active = i == self.playlist_index;
            let full_title = file_label(src);
            let title = truncate_chars(&full_title, 24);
            let mut row = div()
                .id(SharedString::from(format!("pl-item-{i}")))
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(theme.metrics.radius_sm))
                .bg(if active {
                    surface_elevated
                } else {
                    rgba(0x00000000)
                })
                .cursor_pointer()
                .hover(|s| s.bg(surface_elevated))
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.focus_handle, cx);
                    view.play_playlist_index(i);
                    cx.notify();
                }));
            if title != full_title {
                row = row.tooltip(full_text_tooltip(full_title.clone(), theme));
            }
            row.child(
                div()
                    .text_xs()
                    .text_color(if active { accent } else { text_primary })
                    .child(format!("{}. {title}", i + 1)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("pl-up-{i}")))
                            .px(px(4.0))
                            .text_xs()
                            .text_color(text_muted)
                            .hover(|s| s.text_color(text_primary))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&view.focus_handle, cx);
                                if i > 0 {
                                    view.playlist.swap(i, i - 1);
                                    if view.playlist_index == i {
                                        view.playlist_index = i - 1;
                                    } else if view.playlist_index == i - 1 {
                                        view.playlist_index = i;
                                    }
                                }
                                cx.notify();
                            }))
                            .child("▲"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pl-dn-{i}")))
                            .px(px(4.0))
                            .text_xs()
                            .text_color(text_muted)
                            .hover(|s| s.text_color(text_primary))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&view.focus_handle, cx);
                                if i + 1 < view.playlist.len() {
                                    view.playlist.swap(i, i + 1);
                                    if view.playlist_index == i {
                                        view.playlist_index = i + 1;
                                    } else if view.playlist_index == i + 1 {
                                        view.playlist_index = i;
                                    }
                                }
                                cx.notify();
                            }))
                            .child("▼"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pl-rm-{i}")))
                            .px(px(4.0))
                            .text_xs()
                            .text_color(text_muted)
                            .hover(|s| s.text_color(to_gpui(c.danger)))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&view.focus_handle, cx);
                                view.playlist.remove(i);
                                if view.playlist_index >= view.playlist.len() {
                                    view.playlist_index = view.playlist.len().saturating_sub(1);
                                }
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            )
        });

        let btn = |id: &'static str, lbl: &'static str, active: bool| {
            div()
                .id(id)
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(theme.metrics.radius_pill))
                .bg(if active { accent } else { surface_elevated })
                .text_color(if active { accent_fg } else { text_secondary })
                .text_xs()
                .cursor_pointer()
                .child(lbl)
        };

        wrap_blur_measure(
            "playlist-wrap",
            self.measured_playlist.clone(),
            div()
                .id("playlist-panel")
                .occlude()
                .absolute()
                .bottom(px(80.0 + (1.0 - self.pl_anim.clamp(0.0, 1.0)) * 10.0))
                .left(px(
                    (self.dock_anchors.pl_cx - 158.0).clamp(14.0, (vp_w - 330.0).max(14.0))
                ))
                .w(px(316.0))
                .max_h(px(460.0))
                .overflow_hidden()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(theme.metrics.radius_lg))
                .bg(glass)
                .border_1()
                .border_color(border)
                .shadow(acrylic_shadows(theme.appearance, true))
                .opacity(self.pl_anim.clamp(0.0, 1.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_sm().text_color(text_primary).child("Playlist"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_muted)
                                .child(format!("{count} items")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(btn("pl-add", "+ Files", false).on_click(cx.listener(
                            |v, _, w, cx| {
                                w.focus(&v.focus_handle, cx);
                                dialogs::pick_open_files(v.dialog_tx.clone(), true);
                            },
                        )))
                        .child(btn("pl-folder", "+ Folder", false).on_click(cx.listener(
                            |v, _, w, cx| {
                                w.focus(&v.focus_handle, cx);
                                dialogs::pick_folder(v.dialog_tx.clone());
                            },
                        )))
                        .child(
                            btn(
                                "pl-repeat",
                                self.repeat_mode.label(),
                                self.repeat_mode != RepeatMode::Off,
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                w.focus(&v.focus_handle, cx);
                                v.repeat_mode = v.repeat_mode.next();
                                cx.notify();
                            })),
                        )
                        .child(btn("pl-shuffle", "⇄", self.shuffle).on_click(cx.listener(
                            |v, _, w, cx| {
                                w.focus(&v.focus_handle, cx);
                                v.shuffle = !v.shuffle;
                                cx.notify();
                            },
                        )))
                        .child(btn("pl-clear", "Clear", false).on_click(cx.listener(
                            |v, _, w, cx| {
                                w.focus(&v.focus_handle, cx);
                                v.playlist.clear();
                                v.playlist_index = 0;
                                cx.notify();
                            },
                        ))),
                )
                .child(
                    div()
                        .id("playlist-scroll")
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_y_scroll()
                        .children(rows),
                ),
        )
    }

    fn render_modal(
        &self,
        modal: ModalKind,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let c = &theme.colors;
        let glass = glass_for_blur(c.glass_bg, self.settings.acrylic_blur);
        let border_strong = to_gpui(c.border_strong);
        let surface_elevated = to_gpui(c.surface_elevated);
        let text_primary = to_gpui(c.text_primary);
        let text_secondary = to_gpui(c.text_secondary);
        let text_muted = to_gpui(c.text_muted);
        let accent = to_gpui(c.accent);
        let accent_fg = to_gpui(c.accent_fg);

        let card_w = match modal {
            ModalKind::Effects
            | ModalKind::MediaInfo
            | ModalKind::OnlineSubtitles
            | ModalKind::Preferences => 580.0_f32,
            ModalKind::Shortcuts => 520.0_f32,
            _ => 460.0_f32,
        };

        let title = match modal {
            ModalKind::NetworkStream => "Open Network Stream",
            ModalKind::JumpToTime => "Jump to Time",
            ModalKind::MediaInfo => "Media Details",
            ModalKind::OnlineSubtitles => "Download Subtitles Online",
            ModalKind::Effects => "Effects & Filters",
            ModalKind::ConvertSave => "Convert / Save",
            ModalKind::Preferences => "Preferences",
            ModalKind::Shortcuts => "Keyboard Shortcuts",
            ModalKind::About => "About Veela",
        };

        let mut card = div()
            .id("modal-card")
            .w(px(card_w))
            .max_h(px(560.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(18.0))
            .rounded(px(theme.metrics.radius_lg))
            .bg(glass)
            .border_1()
            .border_color(border_strong)
            .shadow(acrylic_shadows(theme.appearance, true))
            .opacity(self.modal_anim.clamp(0.0, 1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_base().text_color(text_primary).child(title))
                    .child(
                        div()
                            .id("modal-close")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .text_xs()
                            .text_color(text_secondary)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.active_modal = None;
                                window_focus_and_notify(v, w, cx);
                            }))
                            .child("×"),
                    ),
            );

        let chip = |id: String, lbl: String, active: bool| {
            div()
                .id(SharedString::from(id))
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(theme.metrics.radius_pill))
                .bg(if active { accent } else { surface_elevated })
                .text_color(if active { accent_fg } else { text_secondary })
                .text_xs()
                .cursor_pointer()
                .child(lbl)
        };

        match modal {
            ModalKind::NetworkStream => {
                let display = if self.modal_input.is_empty() {
                    "Enter HTTP/HLS/DASH/RTSP/RTMP/SRT URL (Ctrl+V to paste)…".to_string()
                } else {
                    self.modal_input.clone()
                };
                card = card
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .text_sm()
                            .text_color(if self.modal_input.is_empty() {
                                text_muted
                            } else {
                                text_primary
                            })
                            .child(display),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(chip("net-cancel".into(), "Cancel".into(), false).on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.active_modal = None;
                                    window_focus_and_notify(v, w, cx);
                                }),
                            ))
                            .child(
                                chip("net-play".into(), "Play Stream".into(), true).on_click(
                                    cx.listener(|v, _, w, cx| {
                                        v.submit_modal();
                                        window_focus_and_notify(v, w, cx);
                                    }),
                                ),
                            ),
                    );
            }
            ModalKind::JumpToTime => {
                let dur_hint = self
                    .duration_us
                    .map(format_timecode)
                    .unwrap_or_else(|| "unknown".into());
                card = card
                    .child(div().text_xs().text_color(text_secondary).child(format!(
                        "Format: HH:MM:SS, MM:SS, or seconds (duration {dur_hint})"
                    )))
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .text_sm()
                            .text_color(text_primary)
                            .child(if self.modal_input.is_empty() {
                                "00:00".into()
                            } else {
                                self.modal_input.clone()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(chip("jmp-cancel".into(), "Cancel".into(), false).on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.active_modal = None;
                                    window_focus_and_notify(v, w, cx);
                                }),
                            ))
                            .child(chip("jmp-go".into(), "Jump".into(), true).on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.submit_modal();
                                    window_focus_and_notify(v, w, cx);
                                }),
                            )),
                    );
            }
            ModalKind::OnlineSubtitles => {
                let status = self
                    .online_sub_status
                    .clone()
                    .unwrap_or_else(|| "Enter a title and search.".into());
                let hits = self.online_sub_hits.clone();
                let mut results = div()
                    .id("online-sub-results")
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for (i, hit) in hits.into_iter().enumerate() {
                    let dl_url = hit.download_url.clone();
                    let hit_title = hit.title.clone();
                    let hit_meta = format!("{} · {}", hit.language, hit.source);
                    results = results.child(
                        div()
                            .id(SharedString::from(format!("online-sub-{i}")))
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .cursor_pointer()
                            .hover(|s| s.border_color(accent))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(MediaSource::LocalFile(ref mp)) =
                                    v.tabs.get(v.active_tab).and_then(|t| t.source.clone())
                                {
                                    let dest = mp.with_extension("en.srt");
                                    match crate::online::download_subtitle(&dl_url, &dest) {
                                        Ok(saved) => {
                                            v.attach_subtitle(saved, SubtitleSlot::Primary);
                                            v.show_osd("Subtitle downloaded & attached");
                                            v.active_modal = None;
                                        }
                                        Err(e) => v.show_osd(format!("Download failed: {e}")),
                                    }
                                } else {
                                    v.show_osd("Open a local video file first");
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(text_primary)
                                    .child(hit_title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child(hit_meta),
                            ),
                    );
                }
                card = card
                    .child(div().text_xs().text_color(text_muted).child(status))
                    .child(results);
            }
            ModalKind::MediaInfo => {
                if let Some(ref meta) = self.media_metadata {
                    let meta_line = match (&meta.year, &meta.rating) {
                        (Some(y), Some(r)) => format!("{} ({y}) · ★ {r}", meta.title),
                        (Some(y), None) => format!("{} ({y})", meta.title),
                        (None, Some(r)) => format!("{} · ★ {r}", meta.title),
                        (None, None) => meta.title.clone(),
                    };
                    let ep_line = match (&meta.episode_code, &meta.episode_title) {
                        (Some(code), Some(t)) => Some(format!("{code} · {t}")),
                        (Some(code), None) => Some(code.clone()),
                        (None, Some(t)) => Some(t.clone()),
                        (None, None) => None,
                    };
                    let synopsis = meta.episode_plot.as_deref().or(meta.plot.as_deref());
                    let cast_line = (!meta.cast.is_empty()).then(|| meta.cast.join(", "));
                    let dir_line = (!meta.directors.is_empty()).then(|| meta.directors.join(", "));
                    let writer_line = (!meta.writers.is_empty()).then(|| meta.writers.join(", "));
                    let prod_line = (!meta.producers.is_empty()).then(|| meta.producers.join(", "));
                    card = card.child(
                        div()
                            .flex()
                            .items_stretch()
                            .gap(px(12.0))
                            .p(px(10.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .children(self.media_poster.clone().map(|ri| {
                                div()
                                    .w(px(92.0))
                                    .min_h(px(128.0))
                                    .flex_shrink_0()
                                    .rounded(px(6.0))
                                    .overflow_hidden()
                                    .child(img(ri).w_full().h_full().object_fit(ObjectFit::Cover))
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .gap(px(4.0))
                                    .child(
                                        div().text_sm().text_color(text_primary).child(meta_line),
                                    )
                                    .children(
                                        ep_line
                                            .map(|ep| div().text_xs().text_color(accent).child(ep)),
                                    )
                                    .children(synopsis.map(|plot| {
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child(truncate_chars(plot, 260))
                                    }))
                                    .children(cast_line.map(|cast| {
                                        div()
                                            .pt(px(2.0))
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(text_muted)
                                            .child(format!("Cast: {cast}"))
                                    }))
                                    .children(dir_line.map(|d| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(text_muted)
                                            .child(format!("Directors: {d}"))
                                    }))
                                    .children(writer_line.map(|w| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(text_muted)
                                            .child(format!("Writers: {w}"))
                                    }))
                                    .children(prod_line.map(|p| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(text_muted)
                                            .child(format!("Producers: {p}"))
                                    })),
                            ),
                    );
                } else if self.meta_loading {
                    cx.notify();
                    let phase =
                        (self.meta_loading_started.elapsed().as_secs_f32() * 3.8).sin() * 0.5 + 0.5;
                    let pulse = 0.35 + phase * 0.45;
                    card = card.child(
                        div()
                            .flex()
                            .items_stretch()
                            .gap(px(12.0))
                            .p(px(10.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .opacity(pulse)
                            .child(
                                div()
                                    .w(px(92.0))
                                    .h(px(128.0))
                                    .flex_shrink_0()
                                    .rounded(px(6.0))
                                    .bg(rgba(0xffffff1a)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(gpui::relative(0.62))
                                            .h(px(14.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0xffffff1e)),
                                    )
                                    .child(
                                        div()
                                            .w(gpui::relative(0.42))
                                            .h(px(10.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0xffffff16)),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(10.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0xffffff14)),
                                    )
                                    .child(
                                        div()
                                            .w(gpui::relative(0.78))
                                            .h(px(10.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(0xffffff14)),
                                    ),
                            ),
                    );
                }
                if self.app_view == AppView::Home {
                    if let Some(entry) = self.home.selected_entry() {
                        let chip = |k: &str, val: String| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(theme.metrics.radius_sm))
                                .bg(surface_elevated)
                                .child(div().text_xs().text_color(text_muted).child(k.to_string()))
                                .child(div().text_xs().text_color(text_primary).child(val))
                        };
                        let mut tiles = div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(chip("Name", truncate_chars(&entry.name, 40)))
                            .child(chip("Size", entry.size_label.clone()))
                            .child(chip("Modified", entry.modified_label.clone()))
                            .child(chip(
                                "Location",
                                truncate_chars(
                                    &entry.path.parent().unwrap_or(&entry.path).to_string_lossy(),
                                    44,
                                ),
                            ));
                        if let Some(meta) = self.home.meta_for(&entry.path) {
                            if let Some(ref dur) = meta.duration_label {
                                tiles = tiles.child(chip("Duration", dur.clone()));
                            }
                            if let Some(ref res) = meta.res_tag {
                                tiles = tiles.child(chip("Quality", res.clone()));
                            }
                        }
                        card = card.child(tiles);
                    }
                } else if let Some(ref probe) = self.last_probe {
                    let chip = |k: &str, val: String| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .child(div().text_xs().text_color(text_muted).child(k.to_string()))
                            .child(div().text_xs().text_color(text_primary).child(val))
                    };
                    let mut tiles = div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(chip("Container", probe.container.format_name.clone()))
                        .child(chip(
                            "Duration",
                            probe
                                .container
                                .duration_us
                                .map(format_timecode)
                                .unwrap_or_else(|| "Live".into()),
                        ))
                        .child(chip(
                            "Bitrate",
                            probe
                                .container
                                .bitrate_bps
                                .map(|b| format!("{} kbps", b / 1000))
                                .unwrap_or_else(|| "—".into()),
                        ));
                    if let Some(vt) = probe.video_tracks.first() {
                        tiles = tiles
                            .child(chip("Resolution", format!("{}×{}", vt.width, vt.height)))
                            .child(chip("Video", vt.codec.clone()));
                    }
                    card = card.child(tiles);

                    let audio_langs: Vec<String> = probe
                        .audio_tracks
                        .iter()
                        .map(|t| {
                            t.language
                                .as_deref()
                                .map(crate::online::language_name)
                                .unwrap_or_else(|| "Unknown".into())
                        })
                        .collect();
                    let sub_langs: Vec<String> = probe
                        .subtitle_tracks
                        .iter()
                        .map(|t| {
                            t.language
                                .as_deref()
                                .map(crate::online::language_name)
                                .unwrap_or_else(|| "Unknown".into())
                        })
                        .collect();
                    if !audio_langs.is_empty() {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(text_secondary)
                                .child(format!("Audio: {}", audio_langs.join(", "))),
                        );
                    }
                    if !sub_langs.is_empty() {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(text_secondary)
                                .child(format!("Subtitles: {}", sub_langs.join(", "))),
                        );
                    }
                } else {
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(text_muted)
                            .child("No media loaded."),
                    );
                }
            }
            ModalKind::Effects => {
                card = card.child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(
                            chip(
                                "fx-tab-a".into(),
                                "Audio EQ & Channels".into(),
                                self.effects_tab == EffectsTab::Audio,
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.effects_tab = EffectsTab::Audio;
                                window_focus_and_notify(v, w, cx);
                            })),
                        )
                        .child(
                            chip(
                                "fx-tab-v".into(),
                                "Video Color & Geom".into(),
                                self.effects_tab == EffectsTab::Video,
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.effects_tab = EffectsTab::Video;
                                window_focus_and_notify(v, w, cx);
                            })),
                        )
                        .child(
                            chip(
                                "fx-tab-s".into(),
                                "Track Sync".into(),
                                self.effects_tab == EffectsTab::Sync,
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.effects_tab = EffectsTab::Sync;
                                window_focus_and_notify(v, w, cx);
                            })),
                        ),
                );
                match self.effects_tab {
                    EffectsTab::Audio => {
                        let presets = EqPreset::ALL.into_iter().map(|preset| {
                            chip(
                                format!("fx-eq-{}", preset.name()),
                                preset.name().into(),
                                self.eq_preset == preset,
                            )
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.apply_eq_preset(preset);
                                    window_focus_and_notify(v, w, cx);
                                },
                            ))
                        });
                        let stereos = StereoMode::ALL.into_iter().map(|m| {
                            chip(
                                format!("fx-st-{}", m.label()),
                                m.label().into(),
                                self.stereo_mode == m,
                            )
                            .on_click(cx.listener(
                                move |v, _, w, cx| {
                                    v.set_stereo_mode(m);
                                    window_focus_and_notify(v, w, cx);
                                },
                            ))
                        });
                        card = card
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child("18-Band EQ Presets"),
                            )
                            .child(div().flex().flex_wrap().gap(px(4.0)).children(presets))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child("Stereo Routing"),
                            )
                            .child(div().flex().flex_wrap().gap(px(4.0)).children(stereos))
                            .child(
                                chip(
                                    "fx-comp".into(),
                                    if self.compressor_on {
                                        "Night Compressor: On"
                                    } else {
                                        "Night Compressor: Off"
                                    }
                                    .into(),
                                    self.compressor_on,
                                )
                                .on_click(cx.listener(
                                    |v, _, w, cx| {
                                        v.execute_action("audio.compressor", w, cx);
                                        window_focus_and_notify(v, w, cx);
                                    },
                                )),
                            );
                    }
                    EffectsTab::Video => {
                        let adj_row =
                            |id_p: &'static str, lbl: &str, val: f32, step: f32, field: u8| {
                                let id_m = format!("{id_p}-m");
                                let id_plus = format!("{id_p}-p");
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(text_secondary)
                                            .w(px(120.0))
                                            .child(lbl.to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_color(text_primary)
                                            .w(px(56.0))
                                            .child(format!("{val:.2}")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.0))
                                            .child(chip(id_m, "−".into(), false).on_click(
                                                cx.listener(move |v, _, w, cx| {
                                                    match field {
                                                        0 => {
                                                            v.color_adj.brightness =
                                                                (v.color_adj.brightness - step)
                                                                    .clamp(-1.0, 1.0)
                                                        }
                                                        1 => {
                                                            v.color_adj.contrast =
                                                                (v.color_adj.contrast - step)
                                                                    .clamp(0.0, 2.0)
                                                        }
                                                        2 => {
                                                            v.color_adj.saturation =
                                                                (v.color_adj.saturation - step)
                                                                    .clamp(0.0, 2.0)
                                                        }
                                                        3 => {
                                                            v.color_adj.gamma = (v.color_adj.gamma
                                                                - step)
                                                                .clamp(0.1, 3.0)
                                                        }
                                                        _ => {
                                                            v.color_adj.hue =
                                                                (v.color_adj.hue - step).clamp(
                                                                    -std::f32::consts::PI,
                                                                    std::f32::consts::PI,
                                                                )
                                                        }
                                                    }
                                                    if let Some(p) = &v.presenter {
                                                        p.send(RenderCmd::SetColorAdj(v.color_adj));
                                                    }
                                                    window_focus_and_notify(v, w, cx);
                                                }),
                                            ))
                                            .child(chip(id_plus, "+".into(), false).on_click(
                                                cx.listener(move |v, _, w, cx| {
                                                    match field {
                                                        0 => {
                                                            v.color_adj.brightness =
                                                                (v.color_adj.brightness + step)
                                                                    .clamp(-1.0, 1.0)
                                                        }
                                                        1 => {
                                                            v.color_adj.contrast =
                                                                (v.color_adj.contrast + step)
                                                                    .clamp(0.0, 2.0)
                                                        }
                                                        2 => {
                                                            v.color_adj.saturation =
                                                                (v.color_adj.saturation + step)
                                                                    .clamp(0.0, 2.0)
                                                        }
                                                        3 => {
                                                            v.color_adj.gamma = (v.color_adj.gamma
                                                                + step)
                                                                .clamp(0.1, 3.0)
                                                        }
                                                        _ => {
                                                            v.color_adj.hue =
                                                                (v.color_adj.hue + step).clamp(
                                                                    -std::f32::consts::PI,
                                                                    std::f32::consts::PI,
                                                                )
                                                        }
                                                    }
                                                    if let Some(p) = &v.presenter {
                                                        p.send(RenderCmd::SetColorAdj(v.color_adj));
                                                    }
                                                    window_focus_and_notify(v, w, cx);
                                                }),
                                            )),
                                    )
                            };
                        card = card
                            .child(adj_row(
                                "vc-br",
                                "Brightness",
                                self.color_adj.brightness,
                                0.05,
                                0,
                            ))
                            .child(adj_row(
                                "vc-ct",
                                "Contrast",
                                self.color_adj.contrast,
                                0.05,
                                1,
                            ))
                            .child(adj_row(
                                "vc-sa",
                                "Saturation",
                                self.color_adj.saturation,
                                0.05,
                                2,
                            ))
                            .child(adj_row("vc-ga", "Gamma", self.color_adj.gamma, 0.05, 3))
                            .child(adj_row("vc-hu", "Hue (rad)", self.color_adj.hue, 0.1, 4))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.0))
                                    .child(
                                        chip("vc-reset".into(), "Reset Color".into(), false)
                                            .on_click(cx.listener(|v, _, w, cx| {
                                                v.execute_action("video.color_reset", w, cx);
                                                window_focus_and_notify(v, w, cx);
                                            })),
                                    )
                                    .child(
                                        chip(
                                            "vc-geom-reset".into(),
                                            "Reset Geometry".into(),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, w, cx| {
                                                v.video_geom = VideoGeometry::default();
                                                v.apply_geometry();
                                                v.show_osd("Geometry reset");
                                                window_focus_and_notify(v, w, cx);
                                            }),
                                        ),
                                    ),
                            );
                    }
                    EffectsTab::Sync => {
                        let sub_delay = self
                            .tabs
                            .get(self.active_tab)
                            .map(|t| t.sub_delay_ms)
                            .unwrap_or(0);
                        card = card
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(div().text_xs().text_color(text_secondary).child(
                                        format!("Audio Delay: {:+} ms", self.audio_delay_ms),
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.0))
                                            .child(
                                                chip("sy-am".into(), "-50 ms".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_audio_delay(-50);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-ap".into(), "+50 ms".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_audio_delay(50);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-ar".into(), "Reset".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.reset_audio_delay();
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child(format!("Subtitle Delay: {:+} ms", sub_delay)),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.0))
                                            .child(
                                                chip("sy-sm".into(), "-50 ms".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_sub_delay(-50);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-sp".into(), "+50 ms".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_sub_delay(50);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-sr".into(), "Reset".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        let cur = v
                                                            .tabs
                                                            .get(v.active_tab)
                                                            .map(|t| t.sub_delay_ms)
                                                            .unwrap_or(0);
                                                        v.adjust_sub_delay(-cur);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(div().text_xs().text_color(text_secondary).child(
                                        format!("Subtitle Scale: {:.0}%", self.sub_scale * 100.0),
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.0))
                                            .child(
                                                chip("sy-scm".into(), "-10%".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_sub_scale(v.sub_scale - 0.1);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-scp".into(), "+10%".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_sub_scale(v.sub_scale + 0.1);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            )
                                            .child(
                                                chip("sy-scr".into(), "100%".into(), false)
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.adjust_sub_scale(1.0);
                                                        window_focus_and_notify(v, w, cx);
                                                    })),
                                            ),
                                    ),
                            );
                    }
                }
            }
            ModalKind::ConvertSave => {
                let src_lbl = self
                    .tabs
                    .get(self.active_tab)
                    .and_then(|t| t.source.as_ref())
                    .map(|s| truncate_chars(&s.to_string(), 52))
                    .unwrap_or_else(|| "No active source loaded".into());
                let profs = TRANSCODE_PROFILES.into_iter().map(|prof| {
                    chip(
                        format!("cv-{prof:?}"),
                        transcode_profile_label(prof).into(),
                        self.convert_profile == prof,
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.convert_profile = prof;
                        window_focus_and_notify(v, w, cx);
                    }))
                });
                card = card
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_secondary)
                            .child(format!("Source: {src_lbl}")),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(profs))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(chip("cv-cancel".into(), "Cancel".into(), false).on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.active_modal = None;
                                    window_focus_and_notify(v, w, cx);
                                }),
                            ))
                            .child(
                                chip("cv-go".into(), "Choose Output & Convert…".into(), true)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.submit_modal();
                                        window_focus_and_notify(v, w, cx);
                                    })),
                            ),
                    );
            }
            ModalKind::Shortcuts => {
                let pairs = [
                    ("Space", "Play / Pause"),
                    ("← / →", "Seek ±5 s"),
                    ("↑ / ↓ / Scroll", "Volume ±5% (up to 200%)"),
                    ("M", "Mute / Unmute"),
                    ("F / Double-Click", "Fullscreen"),
                    ("Ctrl+O", "Open File…"),
                    ("Ctrl+U", "Open Network Stream…"),
                    ("Ctrl+G", "Jump to Time…"),
                    ("Ctrl+J", "Media & Codec Info"),
                    ("Ctrl+P", "Playlist / Queue Panel"),
                    ("Ctrl+L", "Library Drawer (FTS5)"),
                    ("Ctrl+E", "18-Band Audio EQ"),
                    ("Ctrl+K", "Command Palette"),
                    ("Ctrl+H", "Minimal Interface"),
                    ("P / N / R", "Prev / Next / Repeat"),
                    ("V / Z / X", "Toggle Sub / Delay ±50 ms"),
                    ("E / Shift+E", "Frame Step Fwd / Bwd"),
                    ("[ / ] / \\", "A-B Loop Start / End / Clear"),
                    ("Shift+S / Shift+R", "Snapshot PNG / Record MKV"),
                ];
                for (k, desc) in pairs {
                    card = card.child(
                        div()
                            .flex()
                            .justify_between()
                            .text_xs()
                            .child(div().text_color(accent).child(k))
                            .child(div().text_color(text_secondary).child(desc)),
                    );
                }
            }
            ModalKind::Preferences => {
                let chip = |id: String, lbl: String, active: bool| {
                    div()
                        .id(SharedString::from(id))
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(theme.metrics.radius_pill))
                        .bg(if active { accent } else { surface_elevated })
                        .text_color(if active { accent_fg } else { text_secondary })
                        .text_xs()
                        .cursor_pointer()
                        .child(lbl)
                };
                let tabs = div()
                    .flex()
                    .gap(px(6.0))
                    .child(
                        chip(
                            "pt-gen".into(),
                            "General".into(),
                            self.prefs_tab == PrefsTab::General,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.prefs_tab = PrefsTab::General;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "pt-play".into(),
                            "Playback".into(),
                            self.prefs_tab == PrefsTab::Playback,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.prefs_tab = PrefsTab::Playback;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "pt-sub".into(),
                            "Subtitles".into(),
                            self.prefs_tab == PrefsTab::Subtitles,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.prefs_tab = PrefsTab::Subtitles;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "pt-aud".into(),
                            "Audio".into(),
                            self.prefs_tab == PrefsTab::Audio,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.prefs_tab = PrefsTab::Audio;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "pt-key".into(),
                            "Hotkeys".into(),
                            self.prefs_tab == PrefsTab::Hotkeys,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.prefs_tab = PrefsTab::Hotkeys;
                            cx.notify();
                        })),
                    );
                card = card.child(tabs);
                match self.prefs_tab {
                    PrefsTab::General => {
                        let active_id = self
                            .theme_ids
                            .get(self.theme_index)
                            .cloned()
                            .unwrap_or_default();
                        let theme_chips = self.theme_ids.iter().map(|id| {
                            let id_owned = id.clone();
                            let t_name = self
                                .registry
                                .get(id)
                                .map(|t| t.name.clone())
                                .unwrap_or_else(|| id.clone());
                            chip(format!("pref-theme-{id}"), t_name, *id == active_id).on_click(
                                cx.listener(move |v, _, w, cx| {
                                    v.execute_action(&format!("theme.set.{id_owned}"), w, cx);
                                    cx.notify();
                                }),
                            )
                        });
                        card = card
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div().text_xs().text_color(text_secondary).child("Theme"),
                                    )
                                    .child(
                                        div().flex().flex_wrap().gap(px(6.0)).children(theme_chips),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Prevent screen sleep during playback"),
                                    )
                                    .child(
                                        chip(
                                            "pref-sleep".into(),
                                            if self.settings.inhibit_sleep {
                                                "On".into()
                                            } else {
                                                "Off".into()
                                            },
                                            self.settings.inhibit_sleep,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.inhibit_sleep =
                                                    !v.settings.inhibit_sleep;
                                                v.sync_sleep_inhibit();
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Acrylic backdrop blur (GPU)"),
                                    )
                                    .child(
                                        chip(
                                            "pref-blur".into(),
                                            if self.settings.acrylic_blur {
                                                "On".into()
                                            } else {
                                                "Off".into()
                                            },
                                            self.settings.acrylic_blur,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.acrylic_blur = !v.settings.acrylic_blur;
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Default video player"),
                                    )
                                    .child(
                                        chip(
                                            "pref-default".into(),
                                            if self.is_default_player {
                                                "Default ✓".into()
                                            } else {
                                                "Set as Default".into()
                                            },
                                            self.is_default_player,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                match desktop_install::set_as_default_video_player()
                                                {
                                                    Ok(()) => {
                                                        v.is_default_player = true;
                                                        v.show_osd(
                                                            "Veela set as default video player",
                                                        );
                                                    }
                                                    Err(err) => v.show_osd(format!(
                                                        "Could not set default: {err}"
                                                    )),
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            );
                    }
                    PrefsTab::Playback => {
                        card = card
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Resume interrupted video"),
                                    )
                                    .child(div().flex().gap(px(4.0)).children(
                                        ResumeMode::ALL.into_iter().map(|m| {
                                            chip(
                                                format!("pref-res-{}", m.label()),
                                                m.label().into(),
                                                self.settings.resume_mode == m,
                                            )
                                            .on_click(
                                                cx.listener(move |v, _, _, cx| {
                                                    v.settings.resume_mode = m;
                                                    v.save_settings();
                                                    cx.notify();
                                                }),
                                            )
                                        }),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Auto-detect next episode in folder"),
                                    )
                                    .child(
                                        chip(
                                            "pref-next".into(),
                                            if self.settings.auto_load_next_sibling {
                                                "On".into()
                                            } else {
                                                "Off".into()
                                            },
                                            self.settings.auto_load_next_sibling,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.auto_load_next_sibling =
                                                    !v.settings.auto_load_next_sibling;
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            );
                    }
                    PrefsTab::Subtitles => {
                        let sub_langs = if self.settings.preferred_sub_langs.is_empty() {
                            "None".to_string()
                        } else {
                            self.settings.preferred_sub_langs.join(", ")
                        };
                        card = card
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(text_secondary)
                                            .child("Remember audio & subtitle languages"),
                                    )
                                    .child(
                                        chip(
                                            "pref-lang".into(),
                                            if self.settings.remember_track_langs {
                                                "On".into()
                                            } else {
                                                "Off".into()
                                            },
                                            self.settings.remember_track_langs,
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.remember_track_langs =
                                                    !v.settings.remember_track_langs;
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child(format!("Preferred subtitles: {sub_langs}")),
                            )
                            .child(
                                div().flex().gap(px(6.0)).child(
                                    chip(
                                        "pref-sub-clr".into(),
                                        "Clear Subtitle Languages".into(),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |v, _, _, cx| {
                                            v.settings.preferred_sub_langs.clear();
                                            v.save_settings();
                                            cx.notify();
                                        },
                                    )),
                                ),
                            );
                    }
                    PrefsTab::Audio => {
                        let aud_langs = if self.settings.preferred_audio_langs.is_empty() {
                            "None".to_string()
                        } else {
                            self.settings.preferred_audio_langs.join(", ")
                        };
                        card = card
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child(format!("Preferred audio: {aud_langs}")),
                            )
                            .child(
                                div().flex().gap(px(6.0)).child(
                                    chip(
                                        "pref-aud-clr".into(),
                                        "Clear Audio Languages".into(),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |v, _, _, cx| {
                                            v.settings.preferred_audio_langs.clear();
                                            v.save_settings();
                                            cx.notify();
                                        },
                                    )),
                                ),
                            );
                    }
                    PrefsTab::Hotkeys => {
                        card = card
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_secondary)
                                    .child("Keymap preset"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        chip(
                                            "pref-hk-vlc".into(),
                                            "VLC Default".into(),
                                            self.settings.hotkey_preset == "vlc",
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.hotkey_preset = "vlc".into();
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        chip(
                                            "pref-hk-mpv".into(),
                                            "mpv Style".into(),
                                            self.settings.hotkey_preset == "mpv",
                                        )
                                        .on_click(
                                            cx.listener(|v, _, _, cx| {
                                                v.settings.hotkey_preset = "mpv".into();
                                                v.save_settings();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            );
                    }
                }
            }
            ModalKind::About => {
                let mut hdr = div().flex().items_center().gap(px(12.0));
                if let Some(ref ic) = self.app_icon {
                    hdr = hdr.child(
                        img(ImageSource::Render(Arc::clone(ic)))
                            .w(px(48.0))
                            .h(px(48.0)),
                    );
                }
                card = card
                    .child(
                        hdr.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(div().text_base().text_color(text_primary).child("Veela"))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(text_secondary)
                                        .child("Version 0.1.0 · GPL-3.0-or-later"),
                                ),
                        ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_muted)
                            .child("Fast, native media player."),
                    );
            }
        }

        let modal_a = self.modal_anim.clamp(0.0, 1.0);
        let backdrop_alpha = (modal_a * 0x55 as f32).round() as u32;
        let modal_slot = self.measured_modal.clone();
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(backdrop_alpha))
            .on_children_prepainted(move |children, window, _cx| {
                if let Some(b) = children.first() {
                    let rect = [
                        f32::from(b.origin.x),
                        f32::from(b.origin.y),
                        f32::from(b.size.width),
                        f32::from(b.size.height),
                    ];
                    let changed = modal_slot.get().is_none_or(|prev| {
                        (prev[0] - rect[0]).abs() > 0.5
                            || (prev[1] - rect[1]).abs() > 0.5
                            || (prev[2] - rect[2]).abs() > 0.5
                            || (prev[3] - rect[3]).abs() > 0.5
                    });
                    if changed {
                        modal_slot.set(Some(rect));
                        window.refresh();
                    }
                }
            })
            .id("modal-backdrop")
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    v.active_modal = None;
                    window_focus_and_notify(v, w, cx);
                }),
            )
            .on_click(cx.listener(|v, _, w, cx| {
                v.active_modal = None;
                window_focus_and_notify(v, w, cx);
            }))
            .child(card)
    }
}

fn window_focus_and_notify(view: &PlayerView, window: &mut Window, cx: &mut Context<PlayerView>) {
    window.focus(&view.focus_handle, cx);
    cx.notify();
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for old in self.retired_video_frames.drain(..) {
            let _ = window.drop_image(old);
        }
        self.ensure_presenter(window);
        if let Some(ipc) = self.ipc_server.as_ref() {
            let reqs = ipc.poll_requests();
            for req in reqs {
                match req {
                    crate::ipc::IpcRequest::Command { name, args } => match name.as_str() {
                        "seek" => {
                            if let Some(sec) = args.first().and_then(vl_core::PropertyValue::as_f64)
                            {
                                let target_us = (sec * 1_000_000.0).max(0.0) as i64;
                                let _ = self.handle.send(PlaybackCommand::SeekTo {
                                    target_us,
                                    mode: SeekMode::KeyframeFast,
                                });
                            }
                        }
                        "stats.toggle" => {
                            self.inspector_open = !self.inspector_open;
                        }
                        "osc.show" => {
                            self.always_show_hud = true;
                            self.hud_anim = 1.0;
                        }
                        _ => {}
                    },
                    crate::ipc::IpcRequest::ReloadExt { ext_id } => {
                        self.luau_host.reload(ext_id);
                    }
                }
            }
        }

        let theme = self.current_theme().clone();
        let c = &theme.colors;
        let glass = glass_for_blur(c.glass_bg, self.settings.acrylic_blur);
        let shadows_bar = acrylic_shadows(theme.appearance, false);
        let shadows_pop = acrylic_shadows(theme.appearance, true);
        let border = to_gpui(c.border_subtle);
        let text_primary = to_gpui(c.text_primary);
        let text_secondary = to_gpui(c.text_secondary);
        let text_muted = to_gpui(c.text_muted);
        let accent = to_gpui(c.accent);
        let accent_fg = to_gpui(c.accent_fg);
        let surface_elevated = to_gpui(c.surface_elevated);
        let window_bg = to_gpui(c.window_bg);

        let has_video_surface = self.presenter.is_some();
        let uses_native_subsurface =
            self.active_presenter_mode == Some(PresentationMode::NativeSubsurface);
        let is_idle = self.state == PlaybackState::Idle;
        let is_playing = self.state == PlaybackState::Playing;
        let is_fullscreen = window.is_fullscreen();
        if is_fullscreen {
            self.open_menu = None;
        }
        let show_menu = !is_fullscreen
            && self.show_menu_bar
            && !self.minimal_ui
            && (self.hud.visible
                || self.always_show_hud
                || is_idle
                || self.open_menu.is_some()
                || self.active_modal.is_some()
                || self.palette_open
                || !self.has_video_track);
        let show_hud = !self.minimal_ui
            && (self.hud.visible
                || self.always_show_hud
                || is_idle
                || self.open_menu.is_some()
                || self.active_modal.is_some()
                || self.palette_open
                || self.playlist_open
                || self.library_open
                || self.eq_open
                || !self.has_video_track);

        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);
        let compact_dock = vp_w < 920.0;
        let hud_width = (vp_w - 32.0).clamp(480.0, 1180.0);
        // Exact deterministic widths matching the bottom dock flex children (gap = 6px, pad_x = 12px).
        let left_cluster_w = 26.0 + 6.0 + 34.0 + 6.0 + 26.0 + 6.0 + 26.0; // 130px
        let vol_slider_w = 72.0_f32;
        let right_cluster_w = if compact_dock {
            // timecode + speed + sub + mute + vol + fs
            94.0 + 6.0 + 42.0 + 6.0 + 28.0 + 6.0 + 26.0 + 6.0 + vol_slider_w + 6.0 + 26.0
        } else {
            // timecode + repeat + shuffle + speed + sub + eq + pl + mute + vol + pct + fs
            94.0 + 6.0
                + 46.0
                + 6.0
                + 26.0
                + 6.0
                + 42.0
                + 6.0
                + 28.0
                + 6.0
                + 28.0
                + 6.0
                + 28.0
                + 6.0
                + 26.0
                + 6.0
                + vol_slider_w
                + 6.0
                + 34.0
                + 6.0
                + 26.0
        };
        let fixed_w = 12.0 + left_cluster_w + 6.0 + 6.0 + right_cluster_w + 12.0;
        let seek_width = (hud_width - fixed_w).max(96.0);
        let hud_left = (vp_w - hud_width) * 0.5;
        self.seek_bar_width = seek_width;
        self.seek_bar_left = hud_left + 12.0 + left_cluster_w + 6.0;
        self.volume_bar_width = vol_slider_w;
        self.volume_bar_left = hud_left + hud_width
            - 12.0
            - if compact_dock {
                26.0 + 6.0 + vol_slider_w
            } else {
                26.0 + 6.0 + 34.0 + 6.0 + vol_slider_w
            };

        // Compute exact button center coordinates so tooltips, EQ popover, and Playlist popover
        // open directly out of the button the user clicked/hovered (even in ultrawide fullscreen).
        let mut cursor_x = hud_left + 12.0;
        let prev_cx = cursor_x + 13.0;
        cursor_x += 26.0 + 6.0;
        let play_cx = cursor_x + 17.0;
        cursor_x += 34.0 + 6.0;
        let stop_cx = cursor_x + 13.0;
        cursor_x += 26.0 + 6.0;
        let next_cx = cursor_x + 13.0;
        cursor_x += 26.0 + 6.0;
        cursor_x += seek_width + 6.0; // seek bar
        cursor_x += 94.0 + 6.0; // timecode
        let (repeat_cx, shuffle_cx) = if !compact_dock {
            let r = cursor_x + 23.0;
            cursor_x += 46.0 + 6.0;
            let sh = cursor_x + 13.0;
            cursor_x += 26.0 + 6.0;
            (r, sh)
        } else {
            (cursor_x, cursor_x)
        };
        let speed_cx = cursor_x + 21.0;
        cursor_x += 42.0 + 6.0;
        let sub_cx = cursor_x + 14.0;
        cursor_x += 28.0 + 6.0;
        let (eq_cx, pl_cx) = if !compact_dock {
            let e = cursor_x + 14.0;
            cursor_x += 28.0 + 6.0;
            let p = cursor_x + 14.0;
            cursor_x += 28.0 + 6.0;
            (e, p)
        } else {
            (hud_left + hud_width - 120.0, hud_left + hud_width - 90.0)
        };
        let mute_cx = cursor_x + 13.0;
        cursor_x += 26.0 + 6.0;
        let vol_cx = cursor_x + vol_slider_w * 0.5;
        cursor_x += vol_slider_w + 6.0;
        if !compact_dock {
            cursor_x += 34.0 + 6.0; // volume percentage
        }
        let fs_cx = cursor_x + 13.0;
        let anchors = DockAnchors {
            prev_cx,
            play_cx,
            stop_cx,
            next_cx,
            repeat_cx,
            shuffle_cx,
            speed_cx,
            sub_cx,
            eq_cx,
            pl_cx,
            mute_cx,
            vol_cx,
            fs_cx,
        };
        self.dock_anchors = anchors;

        let progress_frac = match self.duration_us {
            Some(d) if d > 0 => (self.position_us as f32 / d as f32).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let time_label = format!(
            "{} / {}",
            format_timecode(self.position_us),
            self.duration_us
                .map(format_timecode)
                .unwrap_or_else(|| "--:--".into())
        );

        let root_bg = if uses_native_subsurface && !is_idle && self.has_video_track {
            rgba(0x00000000)
        } else if !uses_native_subsurface
            && !is_idle
            && self.has_video_track
            && self.app_view == AppView::Player
        {
            rgb(0x000000)
        } else {
            window_bg
        };

        #[cfg(target_os = "windows")]
        let ui_font = "Segoe UI";
        #[cfg(not(target_os = "windows"))]
        let ui_font = "Noto Sans";

        let mut root = div()
            .id("veela-root")
            .track_focus(&self.focus_handle)
            .relative()
            .flex()
            .flex_col()
            .justify_between()
            .size_full()
            .bg(root_bg)
            .font_family(ui_font)
            .text_color(text_primary)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(|view, evt: &ScrollEvent, _, cx| {
                if view.open_menu.is_some()
                    || view.active_modal.is_some()
                    || view.playlist_open
                    || view.library_open
                    || view.palette_open
                {
                    return;
                }
                let dy = f32::from(evt.delta.pixel_delta(px(24.0)).y);
                if dy.abs() > 0.1 {
                    let step = if dy > 0.0 { 0.05 } else { -0.05 };
                    let next = (view.volume + step).clamp(0.0, 2.0);
                    let should_mute = next <= 0.001;
                    view.volume = next;
                    view.muted = should_mute;
                    let _ = view.handle.send(PlaybackCommand::SetVolume(next));
                    let _ = view.handle.send(PlaybackCommand::SetMuted(should_mute));
                    view.persist_volume();
                    view.show_osd(format!("Volume: {:.0}%", next * 100.0));
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(move |view, evt: &MouseMoveEvent, _, cx| {
                let was_visible = view.hud.visible;
                let prev_hover = view.hover_us;
                view.hud.wake();
                let mut needs_notify = view.hud.visible != was_visible;
                let mx = f32::from(evt.position.x);
                let my = f32::from(evt.position.y);
                let left_held = evt.pressed_button == Some(MouseButton::Left);
                if view.dragging_volume {
                    if left_held {
                        view.set_volume_from_x(mx);
                    } else {
                        view.dragging_volume = false;
                        view.persist_volume();
                    }
                    needs_notify = true;
                } else if view.hud.scrubbing {
                    if left_held {
                        view.drag_scrub(mx);
                    } else {
                        view.finish_scrub(mx);
                    }
                    needs_notify = true;
                }
                view.update_hover(mx, my, vp_h);
                if view.hover_us != prev_hover {
                    needs_notify = true;
                }
                if needs_notify {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, evt: &MouseUpEvent, _, cx| {
                    if view.dragging_volume {
                        view.dragging_volume = false;
                        view.persist_volume();
                        cx.notify();
                    } else if view.hud.scrubbing {
                        view.finish_scrub(f32::from(evt.position.x));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, evt: &MouseUpEvent, _, cx| {
                    if view.dragging_volume {
                        view.dragging_volume = false;
                        view.persist_volume();
                        cx.notify();
                    } else if view.hud.scrubbing {
                        view.finish_scrub(f32::from(evt.position.x));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, evt: &MouseDownEvent, window, cx| {
                    window.focus(&view.focus_handle, cx);
                    view.open_menu = None;
                    view.dock_tooltip = None;
                    view.context_menu_pos =
                        Some((f32::from(evt.position.x), f32::from(evt.position.y)));
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if view.context_menu_pos.is_some() {
                        view.context_menu_pos = None;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                for p in paths.paths() {
                    if is_subtitle_file(p) {
                        let slot = if view
                            .tabs
                            .get(view.active_tab)
                            .is_some_and(|t| t.primary_sub.is_some())
                        {
                            SubtitleSlot::Secondary
                        } else {
                            SubtitleSlot::Primary
                        };
                        view.attach_subtitle(p.clone(), slot);
                    } else {
                        view.open_in_tab(MediaSource::LocalFile(p.clone()), false);
                    }
                }
                cx.notify();
            }));

        if !uses_native_subsurface
            && self.app_view == AppView::Player
            && !is_idle
            && self.has_video_track
            && let Some(ref frame) = self.video_frame
        {
            let fsize = frame.size(0);
            let fw = (fsize.width.0 as f32).max(1.0);
            let fh = (fsize.height.0 as f32).max(1.0);
            let zoom = self.video_geom.zoom.clamp(0.25, 5.0);
            let (base_w, base_h) = match self.video_geom.aspect {
                AspectMode::FillStretch => (vp_w.max(1.0), vp_h.max(1.0)),
                other => {
                    let target_aspect = match other {
                        AspectMode::Auto => fw / fh,
                        AspectMode::Ratio16x9 => 16.0 / 9.0,
                        AspectMode::Ratio4x3 => 4.0 / 3.0,
                        AspectMode::Ratio21x9 => 21.0 / 9.0,
                        AspectMode::Ratio16x10 => 16.0 / 10.0,
                        AspectMode::FillStretch => unreachable!(),
                    };
                    let vp_aspect = vp_w.max(1.0) / vp_h.max(1.0);
                    if vp_aspect > target_aspect {
                        let h = vp_h.max(1.0);
                        (h * target_aspect, h)
                    } else {
                        let w = vp_w.max(1.0);
                        (w, w / target_aspect)
                    }
                }
            };
            let box_w = base_w * zoom;
            let box_h = base_h * zoom;
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(
                        img(ImageSource::Render(Arc::clone(frame)))
                            .w(px(box_w))
                            .h(px(box_h))
                            .object_fit(ObjectFit::Fill),
                    ),
            );
        }

        // Frosted VLC Top Menu Bar + drag titlebar + tabs + window controls.
        if show_menu {
            let full_active_title = self
                .tabs
                .get(self.active_tab)
                .filter(|t| t.source.is_some())
                .map(|t| t.title.clone())
                .unwrap_or_default();
            let active_title = full_active_title.clone();

            let rec_badge = self.recorder.is_some().then(|| {
                let elapsed = self
                    .rec_started_at
                    .map(|t| format_timecode(t.elapsed().as_micros() as i64))
                    .unwrap_or_else(|| "00:00".into());
                let size_str = if self.rec_size_bytes > 0 {
                    format!(" · {}", format_bytes_compact(self.rec_size_bytes))
                } else {
                    String::new()
                };
                div()
                    .id("rec-badge")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(to_gpui(c.danger))
                    .text_color(rgba(0xFFFFFFFF))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, w, cx| {
                        window_focus_and_notify(v, w, cx);
                        v.toggle_recording();
                        cx.notify();
                    }))
                    .child(format!("● REC {elapsed}{size_str}"))
            });

            let menu_buttons = TopMenu::ALL.into_iter().map(|m| {
                let open = self.open_menu == Some(m);
                div()
                    .id(SharedString::from(format!("tmenu-{}", m.label())))
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(theme.metrics.radius_sm))
                    .bg(if open {
                        surface_elevated
                    } else {
                        rgba(0x00000000)
                    })
                    .text_xs()
                    .text_color(if open { accent } else { text_primary })
                    .cursor_pointer()
                    .hover(|s| s.bg(surface_elevated))
                    .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                        if *hovered && view.open_menu.is_some() && view.open_menu != Some(m) {
                            view.open_menu = Some(m);
                            view.dock_tooltip = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.dock_tooltip = None;
                            view.open_menu = if view.open_menu == Some(m) {
                                None
                            } else {
                                Some(m)
                            };
                            window.focus(&view.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(m.label())
            });

            let mut left_group = div()
                .flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id("title-drag")
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                            window.start_window_move();
                        })
                        .child(if let Some(ref ic) = self.app_icon {
                            div().child(
                                img(ImageSource::Render(Arc::clone(ic)))
                                    .w(px(18.0))
                                    .h(px(18.0)),
                            )
                        } else {
                            div().w(px(8.0)).h(px(8.0)).rounded_full().bg(accent)
                        })
                        .child(div().text_xs().text_color(text_primary).child("Veela")),
                )
                .children(menu_buttons)
                .children(rec_badge);

            if vp_w >= 1060.0 && !active_title.is_empty() {
                left_group = left_group.child(
                    div()
                        .id("title-now-playing")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .pl(px(8.0))
                        .text_xs()
                        .text_color(text_muted)
                        .tooltip(full_text_tooltip(full_active_title, &theme))
                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                            window.start_window_move();
                        })
                        .child(SharedString::from(active_title)),
                );
            }

            let mut right_group = div().flex().flex_shrink_0().items_center().gap(px(4.0));

            let mut tabs_strip = div()
                .id("tabs-strip")
                .flex()
                .items_center()
                .gap(px(4.0))
                .max_w(px(260.0))
                .overflow_x_scroll();
            if self.tabs.len() > 1 {
                for (i, tab) in self.tabs.iter().enumerate() {
                    let is_active = i == self.active_tab;
                    let pill_bg = if is_active {
                        surface_elevated
                    } else {
                        rgba(0x00000000)
                    };
                    let pill_fg = if is_active {
                        text_primary
                    } else {
                        text_secondary
                    };
                    let full_label = tab.title.clone();
                    let label = truncate_chars(&full_label, 12);
                    let mut tab_el = div()
                        .id(SharedString::from(format!("tab-{i}")))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .pl(px(9.0))
                        .pr(px(5.0))
                        .py(px(2.0))
                        .rounded(px(theme.metrics.radius_pill))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(if is_active { accent } else { border })
                        .text_xs()
                        .text_color(pill_fg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.activate_tab(i);
                            cx.notify();
                        }))
                        .child(label.clone())
                        .child(
                            div()
                                .id(SharedString::from(format!("tab-close-{i}")))
                                .w(px(14.0))
                                .h(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .text_xs()
                                .text_color(text_muted)
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(0xffffff1a)).text_color(text_primary))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.activate_tab(i);
                                    view.execute_action("tab.close", window, cx);
                                    cx.notify();
                                }))
                                .child("×"),
                        );
                    if label != full_label {
                        tab_el = tab_el.tooltip(full_text_tooltip(full_label, &theme));
                    }
                    tabs_strip = tabs_strip.child(tab_el);
                }
            }
            if self.tabs.len() > 1 {
                right_group = right_group.child(tabs_strip);
            }

            right_group = right_group.child(
                div()
                    .id("tab-new-btn")
                    .px(px(6.0))
                    .py(px(1.0))
                    .mr(px(4.0))
                    .rounded(px(theme.metrics.radius_sm))
                    .text_xs()
                    .text_color(text_muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(surface_elevated).text_color(text_primary))
                    .tooltip(full_text_tooltip("New Tab (Ctrl+N)".into(), &theme))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.execute_action("tab.new", window, cx);
                        cx.notify();
                    }))
                    .child("+"),
            );

            right_group = right_group
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(1.0))
                        .p(px(1.0))
                        .mr(px(4.0))
                        .rounded(px(999.0))
                        .bg(surface_elevated)
                        .border_1()
                        .border_color(to_gpui(c.border_subtle))
                        .child(
                            div()
                                .id("topbar-view-home")
                                .px(px(8.0))
                                .py(px(1.0))
                                .rounded(px(999.0))
                                .text_xs()
                                .cursor_pointer()
                                .bg(if self.app_view == AppView::Home {
                                    to_gpui(c.window_bg)
                                } else {
                                    rgba(0x00000000)
                                })
                                .border_1()
                                .border_color(if self.app_view == AppView::Home {
                                    accent
                                } else {
                                    rgba(0x00000000)
                                })
                                .text_color(if self.app_view == AppView::Home {
                                    text_primary
                                } else {
                                    text_muted
                                })
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.app_view = AppView::Home;
                                    v.home.context_menu = None;
                                    cx.notify();
                                }))
                                .child("Home"),
                        )
                        .child(
                            div()
                                .id("topbar-view-player")
                                .px(px(8.0))
                                .py(px(1.0))
                                .rounded(px(999.0))
                                .text_xs()
                                .cursor_pointer()
                                .bg(if self.app_view == AppView::Player {
                                    to_gpui(c.window_bg)
                                } else {
                                    rgba(0x00000000)
                                })
                                .border_1()
                                .border_color(if self.app_view == AppView::Player {
                                    accent
                                } else {
                                    rgba(0x00000000)
                                })
                                .text_color(if self.app_view == AppView::Player {
                                    text_primary
                                } else {
                                    text_muted
                                })
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.app_view = AppView::Player;
                                    v.home.context_menu = None;
                                    cx.notify();
                                }))
                                .child("Player"),
                        ),
                )
                .child(
                    div()
                        .id("btn-min")
                        .w(px(28.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_click(|_, window, _| window.minimize_window())
                        .child(div().w(px(10.0)).h(px(1.5)).bg(text_primary)),
                )
                .child(
                    div()
                        .id("btn-max")
                        .w(px(28.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_click(|_, window, _| window.zoom_window())
                        .child(
                            div()
                                .w(px(9.0))
                                .h(px(9.0))
                                .border_1()
                                .border_color(text_primary),
                        ),
                )
                .child(
                    div()
                        .id("btn-close")
                        .w(px(28.0))
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.metrics.radius_sm))
                        .text_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(to_gpui(c.danger)))
                        .on_click(|_, _, cx: &mut App| cx.quit())
                        .child("×"),
                );

            let drag_spacer = div().id("title-spacer").flex_1().h_full().on_mouse_down(
                MouseButton::Left,
                |_, window, _| {
                    window.start_window_move();
                },
            );

            let top_bar = div()
                .id("vlc-menubar")
                .flex()
                .items_center()
                .w_full()
                .h(px(38.0))
                .px(px(10.0))
                .bg(glass)
                .border_b_1()
                .border_color(border)
                .child(left_group)
                .child(drag_spacer)
                .child(right_group);
            root = root.child(top_bar);
        }

        // Non-blocking "Connecting to stream…" pill with Cancel during Probing.
        if self.state == PlaybackState::Probing && self.app_view == AppView::Player {
            root = root.child(
                div()
                    .id("connecting-pill")
                    .absolute()
                    .top(px(48.0))
                    .left(px(16.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(999.0))
                    .bg(glass)
                    .border_1()
                    .border_color(to_gpui(c.border_strong))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_primary)
                            .child("Connecting to stream…"),
                    )
                    .child(
                        div()
                            .id("connecting-cancel")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(surface_elevated)
                            .text_xs()
                            .text_color(text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(text_primary))
                            .on_click(cx.listener(|v, _, _, cx| {
                                let _ = v.handle.send(PlaybackCommand::Stop);
                                v.state = PlaybackState::Idle;
                                v.show_osd("Cancelled stream connect");
                                cx.notify();
                            }))
                            .child("Cancel"),
                    ),
            );
        }

        // Dismissible structured error banner in Player view (Retry, Copy, Dismiss).
        if self.app_view == AppView::Player
            && let Some(err) = self.last_error.clone()
        {
            let err_copy = err.clone();
            let retry_src = self
                .tabs
                .get(self.active_tab)
                .and_then(|t| t.source.clone());
            root = root.child(
                div()
                    .id("player-err-banner")
                    .absolute()
                    .top(px(46.0))
                    .left(px(16.0))
                    .right(px(16.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(theme.metrics.radius_md))
                    .bg(rgba(0xdc26262e))
                    .border_1()
                    .border_color(rgba(0xef444466))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(text_primary)
                            .child(format!("Error: {err}")),
                    )
                    .children(retry_src.map(|src| {
                        div()
                            .id("player-err-retry")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xffffff20))
                            .text_xs()
                            .text_color(text_primary)
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.last_error = None;
                                v.open_in_tab(src.clone(), false);
                                cx.notify();
                            }))
                            .child("Retry")
                    }))
                    .child(
                        div()
                            .id("player-err-copy")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xffffff18))
                            .text_xs()
                            .text_color(text_primary)
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(err_copy.clone()));
                            }))
                            .child("Copy"),
                    )
                    .child(
                        div()
                            .id("player-err-dismiss")
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .text_xs()
                            .text_color(text_primary)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(0xffffff18)))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.last_error = None;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            );
        }

        if self.state == PlaybackState::Paused {
            if self.paused_at.is_none() {
                self.paused_at = Some(Instant::now());
            }
        } else {
            self.paused_at = None;
        }

        // Rich vivid Pause Overlay: wait 10s after pausing, then smoothly fade in over 650ms.
        let pause_elapsed = self
            .paused_at
            .map(|at| at.elapsed().as_secs_f32())
            .unwrap_or(0.0);
        let pause_delay = 10.0_f32;
        let pause_fade_dur = 0.65_f32;
        let pause_alpha = if pause_elapsed <= pause_delay {
            0.0
        } else {
            let t = ((pause_elapsed - pause_delay) / pause_fade_dur).clamp(0.0, 1.0);
            1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
        };
        if self.app_view == AppView::Player
            && self.state == PlaybackState::Paused
            && !is_idle
            && self.active_modal.is_none()
            && !self.palette_open
            && !self.library_open
            && !self.playlist_open
            && !self.eq_open
            && self.open_menu.is_none()
            && self.media_metadata.is_some()
            && pause_alpha < 1.0
        {
            cx.notify();
        }
        if pause_alpha > 0.005
            && self.app_view == AppView::Player
            && self.state == PlaybackState::Paused
            && !is_idle
            && self.active_modal.is_none()
            && !self.palette_open
            && !self.library_open
            && !self.playlist_open
            && !self.eq_open
            && self.open_menu.is_none()
            && let Some(ref meta) = self.media_metadata
        {
            let title_line = match (&meta.year, &meta.rating) {
                (Some(y), Some(r)) => format!("{} ({y}) · ★ {r}", meta.title),
                (Some(y), None) => format!("{} ({y})", meta.title),
                (None, Some(r)) => format!("{} · ★ {r}", meta.title),
                (None, None) => meta.title.clone(),
            };
            let ep_line = match (&meta.episode_code, &meta.episode_title) {
                (Some(code), Some(t)) => Some(format!("{code} · {t}")),
                (Some(code), None) => Some(code.clone()),
                (None, Some(t)) => Some(t.clone()),
                (None, None) => None,
            };
            let synopsis = meta.episode_plot.as_deref().or(meta.plot.as_deref());
            let cast_line = (!meta.cast.is_empty()).then(|| meta.cast.join(", "));
            let bg_alpha_u32 = (pause_alpha * 116.0).round().clamp(0.0, 255.0) as u32;
            let slide_y = (1.0 - pause_alpha) * 14.0;
            root = root.child(
                div()
                    .id("pause-rich-overlay")
                    .absolute()
                    .top(px(36.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .bg(rgba(0x0a0a0c00 | bg_alpha_u32))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(48.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, _, cx| {
                            let _ = v.handle.send(PlaybackCommand::Play);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .max_w(px(760.0))
                            .pt(px(slide_y))
                            .opacity(pause_alpha)
                            .flex()
                            .items_center()
                            .gap(px(28.0))
                            .children(self.media_poster.clone().map(|ri| {
                                div()
                                    .w(px(136.0))
                                    .h(px(204.0))
                                    .flex_shrink_0()
                                    .rounded(px(12.0))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(rgba(0xffffff33))
                                    .child(img(ri).w_full().h_full().object_fit(ObjectFit::Cover))
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div().text_xl().text_color(rgb(0xfafafa)).child(title_line),
                                    )
                                    .children(
                                        ep_line
                                            .map(|ep| div().text_sm().text_color(accent).child(ep)),
                                    )
                                    .children(synopsis.map(|plot| {
                                        div()
                                            .text_sm()
                                            .text_color(rgba(0xf0f0f0dd))
                                            .child(truncate_chars(plot, 340))
                                    }))
                                    .children(cast_line.map(|cast| {
                                        div()
                                            .pt(px(4.0))
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgba(0xd0d0d0bb))
                                            .child(format!("Cast: {cast}"))
                                    }))
                                    .children((!meta.directors.is_empty()).then(|| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgba(0xc0c0c0aa))
                                            .child(format!(
                                                "Directors: {}",
                                                meta.directors.join(", ")
                                            ))
                                    }))
                                    .children((!meta.writers.is_empty()).then(|| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgba(0xc0c0c0aa))
                                            .child(format!("Writers: {}", meta.writers.join(", ")))
                                    }))
                                    .children((!meta.producers.is_empty()).then(|| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgba(0xc0c0c0aa))
                                            .child(format!(
                                                "Producers: {}",
                                                meta.producers.join(", ")
                                            ))
                                    })),
                            ),
                    ),
            );
        }

        // Empty-state or Audio-only studio card.
        if is_idle {
            let err_line = self
                .last_error
                .clone()
                .map(|e| div().text_xs().text_color(to_gpui(c.danger)).child(e));
            root = root.child(
                div().flex().items_center().justify_center().flex_1().child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(36.0))
                        .py(px(28.0))
                        .rounded(px(theme.metrics.radius_lg))
                        .bg(glass)
                        .border_1()
                        .border_color(border)
                        .child(div().text_xl().text_color(text_primary).child("veela"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(text_secondary)
                                .child("Drop video, audio, or subtitle (.ass/.srt/.vtt) files here."),
                        )
                        .child(
                            div().text_xs().text_color(text_muted).child(
                                "Ctrl+O Open · Ctrl+U Stream · Space Play · ←/→ Seek · Ctrl+P Playlist · Ctrl+K Commands",
                            ),
                        )
                        .children(err_line),
                ),
            );
        } else if !self.has_video_track {
            let track_title = self
                .tabs
                .get(self.active_tab)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Audio".into());
            root = root.child(
                div().flex().items_center().justify_center().flex_1().child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(40.0))
                        .py(px(32.0))
                        .rounded(px(theme.metrics.radius_lg))
                        .bg(glass)
                        .border_1()
                        .border_color(border)
                        .child(div().text_lg().text_color(text_primary).child(track_title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_muted)
                                .child("Audio Playback · Waveform Timeline Active"),
                        ),
                ),
            );
        } else {
            root = root.child(div().id("video-canvas-area").flex_1().on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    let dismissed = view.open_menu.take().is_some()
                        | view.context_menu_pos.take().is_some()
                        | std::mem::take(&mut view.playlist_open)
                        | std::mem::take(&mut view.eq_open)
                        | std::mem::take(&mut view.library_open)
                        | std::mem::take(&mut view.palette_open);
                    if dismissed {
                        view.dock_tooltip = None;
                        view.last_canvas_click = None;
                        cx.notify();
                        return;
                    }
                    let now = Instant::now();
                    if let Some(prev) = view.last_canvas_click
                        && now.duration_since(prev) <= Duration::from_millis(350)
                    {
                        view.last_canvas_click = None;
                        window.toggle_fullscreen();
                    } else {
                        view.last_canvas_click = Some(now);
                    }
                }),
            ));
        }

        // Bottom floating VLC Glass Dock (deterministic widths keep seek & volume tracking pixel-exact).
        if show_hud {
            let play_glyph = if is_playing { "❚❚" } else { "▶" };
            let mute_glyph = if self.muted || self.volume <= 0.001 {
                "🔇"
            } else {
                "🔊"
            };
            let speed_label = format!("{:.2}×", self.speed);
            let vol_frac = if self.muted {
                0.0
            } else {
                (self.volume / 2.0).clamp(0.0, 1.0)
            };
            let vol_pct = if self.muted {
                "0%".to_string()
            } else {
                format!("{:.0}%", self.volume * 100.0)
            };

            let seek_visual = if !self.has_video_track && !self.waveform.is_empty() {
                let count = self.waveform.len().max(1);
                let bars = self.waveform.iter().enumerate().map(|(i, &amp)| {
                    let frac = i as f32 / count as f32;
                    let bar_color = if frac <= progress_frac {
                        accent
                    } else {
                        surface_elevated
                    };
                    div()
                        .w(px(2.5))
                        .h(px((amp * 20.0).max(3.0)))
                        .rounded_full()
                        .bg(bar_color)
                });
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(px(22.0))
                    .children(bars)
            } else {
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(surface_elevated)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(px(seek_width * progress_frac))
                            .rounded_full()
                            .bg(accent),
                    )
            };

            let mut seek_box = div()
                .id("seek-track")
                .relative()
                .flex()
                .items_center()
                .w(px(seek_width))
                .h(px(24.0))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, evt: &MouseDownEvent, window, cx| {
                        window.focus(&view.focus_handle, cx);
                        view.begin_scrub(f32::from(evt.position.x));
                        cx.notify();
                    }),
                )
                .child(seek_visual);

            if let Some(dur) = self.duration_us.filter(|d| *d > 0) {
                if let (Some(a), Some(b)) = (self.ab_start_us, self.ab_end_us) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    let af = (lo as f32 / dur as f32).clamp(0.0, 1.0);
                    let bf = (hi as f32 / dur as f32).clamp(0.0, 1.0);
                    seek_box = seek_box.child(
                        div()
                            .absolute()
                            .top(px(6.0))
                            .left(px(seek_width * af))
                            .w(px((seek_width * (bf - af)).max(2.0)))
                            .h(px(12.0))
                            .rounded_full()
                            .bg(rgba(0xF59E0B44)),
                    );
                }
                if let Some(ref probe) = self.last_probe {
                    for ch in &probe.chapters {
                        let cf = (ch.start_us as f32 / dur as f32).clamp(0.0, 1.0);
                        seek_box = seek_box.child(
                            div()
                                .absolute()
                                .top(px(7.0))
                                .left(px(seek_width * cf - 0.75))
                                .w(px(1.5))
                                .h(px(10.0))
                                .bg(text_muted),
                        );
                    }
                }
                for bm in &self.bookmarks {
                    let bf = (bm.position_us as f32 / dur as f32).clamp(0.0, 1.0);
                    seek_box = seek_box.child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(px(seek_width * bf - 2.5))
                            .w(px(5.0))
                            .h(px(5.0))
                            .rounded_full()
                            .bg(rgba(0x38BDF8FF)),
                    );
                }
                for marker in [self.ab_start_us, self.ab_end_us].into_iter().flatten() {
                    let mf = (marker as f32 / dur as f32).clamp(0.0, 1.0);
                    seek_box = seek_box.child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(px(seek_width * mf - 1.0))
                            .w(px(2.5))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(to_gpui(c.warning)),
                    );
                }
            }

            let mut dock = div()
                .id("vlc-bottom-dock")
                .flex()
                .items_center()
                .gap(px(6.0))
                .w(px(hud_width))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(theme.metrics.radius_pill))
                .bg(glass)
                .border_1()
                .border_color(border)
                .shadow(shadows_bar.clone())
                .opacity(self.hud_anim.clamp(0.0, 1.0))
                .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                    if !*hovered && view.dock_tooltip.take().is_some() {
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .id("btn-prev")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .text_color(text_secondary)
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip =
                                    Some(("Previous Track (P)".into(), anchors.prev_cx));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.advance_playlist(-1, false);
                            cx.notify();
                        }))
                        .child("◀◀"),
                )
                .child(
                    div()
                        .id("btn-play")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded_full()
                        .bg(accent)
                        .text_color(accent_fg)
                        .text_sm()
                        .cursor_pointer()
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                let lbl = if is_playing {
                                    "Pause (Space)"
                                } else {
                                    "Play (Space)"
                                };
                                view.dock_tooltip = Some((lbl.into(), anchors.play_cx));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            let _ = view.handle.send(PlaybackCommand::TogglePlayPause);
                            cx.notify();
                        }))
                        .child(play_glyph),
                )
                .child(
                    div()
                        .id("btn-stop")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .text_color(text_secondary)
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip = Some(("Stop (S)".into(), anchors.stop_cx));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            let _ = view.handle.send(PlaybackCommand::Stop);
                            cx.notify();
                        }))
                        .child("■"),
                )
                .child(
                    div()
                        .id("btn-next")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .text_color(text_secondary)
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip =
                                    Some(("Next Track (N)".into(), anchors.next_cx));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.advance_playlist(1, false);
                            cx.notify();
                        }))
                        .child("▶▶"),
                )
                .child(seek_box)
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .text_color(text_secondary)
                        .w(px(94.0))
                        .child(time_label),
                );

            if !compact_dock {
                dock = dock
                    .child(
                        div()
                            .id("btn-repeat")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(46.0))
                            .h(px(24.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .text_xs()
                            .text_color(if self.repeat_mode != RepeatMode::Off {
                                accent
                            } else {
                                text_secondary
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                                if *h {
                                    view.dock_tooltip = Some((
                                        format!("Repeat (R) · {}", view.repeat_mode.label()),
                                        anchors.repeat_cx,
                                    ));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(|view, _, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.repeat_mode = view.repeat_mode.next();
                                view.show_osd(format!("Repeat: {}", view.repeat_mode.label()));
                                cx.notify();
                            }))
                            .child(self.repeat_mode.label()),
                    )
                    .child(
                        div()
                            .id("btn-shuffle")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(26.0))
                            .h(px(24.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .text_xs()
                            .text_color(if self.shuffle { accent } else { text_secondary })
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                                if *h {
                                    view.dock_tooltip = Some((
                                        if view.shuffle {
                                            "Shuffle · On".into()
                                        } else {
                                            "Shuffle · Off".into()
                                        },
                                        anchors.shuffle_cx,
                                    ));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(|view, _, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.shuffle = !view.shuffle;
                                view.show_osd(if view.shuffle {
                                    "Shuffle: On"
                                } else {
                                    "Shuffle: Off"
                                });
                                cx.notify();
                            }))
                            .child("⇄"),
                    );
            }

            dock = dock
                .child(
                    div()
                        .id("btn-speed")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(42.0))
                        .h(px(24.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .text_color(text_secondary)
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip = Some((
                                    format!("Playback Speed · {:.2}× (Click to cycle)", view.speed),
                                    anchors.speed_cx,
                                ));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.cycle_speed();
                            cx.notify();
                        }))
                        .child(speed_label),
                )
                .child(
                    div()
                        .id("btn-sub")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(28.0))
                        .h(px(24.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .text_color(if self.sub_visible { accent } else { text_muted })
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip = Some((
                                    if view.sub_visible {
                                        "Subtitles (V) · On".into()
                                    } else {
                                        "Subtitles (V) · Off".into()
                                    },
                                    anchors.sub_cx,
                                ));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.execute_action("sub.toggle", window, cx);
                            cx.notify();
                        }))
                        .child("CC"),
                );

            if !compact_dock {
                dock = dock
                    .child(
                        div()
                            .id("btn-eq")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(24.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .text_xs()
                            .text_color(if self.eq_open { accent } else { text_secondary })
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                                if *h {
                                    view.dock_tooltip =
                                        Some(("18-Band Equalizer (Ctrl+E)".into(), anchors.eq_cx));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(|view, _, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.eq_open = !view.eq_open;
                                cx.notify();
                            }))
                            .child("EQ"),
                    )
                    .child(
                        div()
                            .id("btn-pl")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(24.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .text_xs()
                            .text_color(if self.playlist_open {
                                accent
                            } else {
                                text_secondary
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                                if *h {
                                    view.dock_tooltip = Some((
                                        format!(
                                            "Playlist / Queue (Ctrl+P) · {} items",
                                            view.playlist.len()
                                        ),
                                        anchors.pl_cx,
                                    ));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(|view, _, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.playlist_open = !view.playlist_open;
                                cx.notify();
                            }))
                            .child("PL"),
                    );
            }

            dock = dock
                .child(
                    div()
                        .id("btn-mute")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(26.0))
                        .h(px(24.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .text_xs()
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip = Some((
                                    if view.muted {
                                        "Unmute (M)".into()
                                    } else {
                                        "Mute (M)".into()
                                    },
                                    anchors.mute_cx,
                                ));
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.muted = !view.muted;
                            let _ = view.handle.send(PlaybackCommand::SetMuted(view.muted));
                            view.persist_volume();
                            view.show_osd(if view.muted { "Muted" } else { "Unmuted" });
                            cx.notify();
                        }))
                        .child(mute_glyph),
                )
                .child(
                    div()
                        .id("vol-track")
                        .relative()
                        .flex()
                        .items_center()
                        .w(px(vol_slider_w))
                        .h(px(20.0))
                        .cursor_pointer()
                        .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                            if *h {
                                view.dock_tooltip = Some((
                                    format!(
                                        "Volume · {:.0}% (Drag / Scroll / ↑↓)",
                                        view.volume * 100.0
                                    ),
                                    anchors.vol_cx,
                                ));
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, evt: &MouseDownEvent, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.dragging_volume = true;
                                view.set_volume_from_x(f32::from(evt.position.x));
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(4.0))
                                .rounded_full()
                                .bg(surface_elevated)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(px(vol_slider_w * vol_frac))
                                        .rounded_full()
                                        .bg(accent),
                                ),
                        )
                        .child(
                            // 100% unity-gain tick mark.
                            div()
                                .absolute()
                                .top(px(5.0))
                                .left(px(vol_slider_w * 0.5))
                                .w(px(1.0))
                                .h(px(10.0))
                                .bg(text_muted),
                        ),
                );

            if !compact_dock {
                dock = dock.child(
                    div()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .text_color(text_secondary)
                        .w(px(34.0))
                        .child(vol_pct),
                );
            }

            dock = dock.child(
                div()
                    .id("btn-fs")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(26.0))
                    .h(px(24.0))
                    .rounded(px(theme.metrics.radius_sm))
                    .text_xs()
                    .cursor_pointer()
                    .hover(|s| s.bg(surface_elevated))
                    .on_hover(cx.listener(move |view, h: &bool, _, cx| {
                        if *h {
                            let lbl = if is_fullscreen {
                                "Exit Fullscreen (F / Esc)"
                            } else {
                                "Fullscreen (F)"
                            };
                            view.dock_tooltip = Some((lbl.into(), anchors.fs_cx));
                            cx.notify();
                        }
                    }))
                    .on_click(|_, window, _| window.toggle_fullscreen())
                    .child("⛶"),
            );

            root = root.child(
                div()
                    .flex()
                    .justify_center()
                    .w_full()
                    .pb(px(16.0))
                    .child(dock),
            );
        }

        // Transient OSD feedback toast (top-center).
        if let Some((ref msg, _)) = self.osd_message {
            let osd_top = if show_menu { 52.0 } else { 22.0 };
            root = root.child(
                div()
                    .absolute()
                    .top(px(osd_top + (1.0 - self.osd_anim.clamp(0.0, 1.0)) * -6.0))
                    .left(px((vp_w * 0.5 - 110.0).max(16.0)))
                    .px(px(14.0))
                    .py(px(6.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .shadow(shadows_bar.clone())
                    .opacity(self.osd_anim.clamp(0.0, 1.0))
                    .text_xs()
                    .text_color(text_primary)
                    .child(msg.clone()),
            );
        }

        // Nerd Stats Inspector overlay (top-left).
        if self.inspector_open {
            let mut st = self.stats.clone();
            st.dropped_frames = st
                .dropped_frames
                .saturating_add(self.present_dropped.load(Ordering::Relaxed));
            if let Some(mode) = self.active_presenter_mode {
                st.presenter_mode = mode;
            }
            let stats_line = format_nerd_stats(&st);
            root = root.child(
                div()
                    .absolute()
                    .top(px(58.0))
                    .left(px(16.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(theme.metrics.radius_md))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(text_primary)
                    .child(stats_line),
            );
        }

        // Dual-Pane Sync Compare split overlay (right side synced to active playback timestamp).
        if let Some(ref cmp_img) = self.compare_frame {
            let split_x = (vp_w * self.compare_split).clamp(80.0, (vp_w - 80.0).max(80.0));
            let cmp_w = (vp_w - split_x).max(40.0);
            let cmp_label = self
                .compare_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Compare".into());
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .w(px(cmp_w))
                    .h(px(vp_h))
                    .border_l_2()
                    .border_color(accent)
                    .overflow_hidden()
                    .child(
                        img(ImageSource::Render(Arc::clone(cmp_img)))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(58.0))
                            .right(px(16.0))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(theme.metrics.radius_pill))
                            .bg(glass)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .text_color(text_primary)
                            .child(format!("Compare: {cmp_label}")),
                    ),
            );
        }

        // Virtualized Library Drawer (`Ctrl+L`, SQLite WAL + FTS5 + archive expand + DirectLook peek).
        if self.library_open || self.lib_anim > 0.01 {
            let query_label = if self.library_query.is_empty() {
                "Search library (FTS5, Esc to close)…".to_string()
            } else {
                self.library_query.clone()
            };
            let playlist_chips = [
                (SmartPlaylist::All, "All"),
                (SmartPlaylist::RecentlyPlayed, "Recent"),
                (SmartPlaylist::ContinueWatching, "Continue"),
                (SmartPlaylist::HighRes4k, "4K"),
                (SmartPlaylist::AudioOnly, "Audio"),
            ]
            .into_iter()
            .map(|(pl, lbl)| {
                let active = self.library_playlist == pl;
                div()
                    .id(SharedString::from(format!("pl-{lbl}")))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(if active { accent } else { surface_elevated })
                    .text_color(if active { accent_fg } else { text_secondary })
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus_handle, cx);
                        view.library_playlist = pl;
                        view.refresh_library();
                        cx.notify();
                    }))
                    .child(lbl)
            });

            let rows = self
                .library_rows
                .iter()
                .take(18)
                .enumerate()
                .map(|(idx, entry)| {
                    let path = PathBuf::from(&entry.path);
                    let peek_path = path.clone();
                    let title = entry.title.clone();
                    let meta = entry
                        .duration_us
                        .map(format_timecode)
                        .unwrap_or_else(|| entry.ext.to_ascii_uppercase());
                    div()
                        .id(SharedString::from(format!("lib-row-{idx}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            if is_archive_file(&path) {
                                let entries = list_media_entries(&path).unwrap_or_default();
                                view.expanded_archive = Some((path.clone(), entries));
                            } else {
                                view.open_in_tab(MediaSource::LocalFile(path.clone()), false);
                                view.library_open = false;
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(div().text_xs().text_color(text_primary).child(title))
                                .child(div().text_xs().text_color(text_muted).child(meta)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("peek-{idx}")))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(theme.metrics.radius_sm))
                                .bg(surface_elevated)
                                .text_xs()
                                .text_color(text_secondary)
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    window.focus(&view.focus_handle, cx);
                                    view.peek_entry(peek_path.clone());
                                    cx.notify();
                                }))
                                .child("Peek"),
                        )
                });

            let archive_block = self.expanded_archive.as_ref().map(|(arch, entries)| {
                let items = entries.iter().take(12).enumerate().map(|(i, e)| {
                    let a_path = arch.clone();
                    let inner = e.inner_path.clone();
                    div()
                        .id(SharedString::from(format!("arch-entry-{i}")))
                        .px(px(12.0))
                        .py(px(4.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .text_xs()
                        .text_color(accent)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            view.open_in_tab(
                                MediaSource::ArchiveEntry {
                                    archive_path: a_path.clone(),
                                    inner_path: inner.clone(),
                                },
                                false,
                            );
                            view.library_open = false;
                            cx.notify();
                        }))
                        .child(format!("↳ {}", e.inner_path))
                });
                div().flex().flex_col().gap(px(2.0)).children(items)
            });

            let iptv_block = (!self.iptv_channels.is_empty()).then(|| {
                let items = self
                    .iptv_channels
                    .iter()
                    .take(12)
                    .enumerate()
                    .map(|(i, ch)| {
                        let url = ch.url.clone();
                        let label = ch.name.clone();
                        div()
                            .id(SharedString::from(format!("iptv-{i}")))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .cursor_pointer()
                            .hover(|s| s.bg(surface_elevated))
                            .text_xs()
                            .text_color(accent)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                window.focus(&view.focus_handle, cx);
                                view.open_in_tab(MediaSource::NetworkUrl(url.clone()), false);
                                view.library_open = false;
                                cx.notify();
                            }))
                            .child(format!("TV · {label}"))
                    });
                div().flex().flex_col().gap(px(2.0)).children(items)
            });

            let peek_card = self.peek_summary.clone().map(|msg| {
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(theme.metrics.radius_sm))
                    .bg(surface_elevated)
                    .text_xs()
                    .text_color(text_primary)
                    .child(msg)
            });

            root = root.child(wrap_blur_measure(
                "library-wrap",
                self.measured_library.clone(),
                div()
                    .id("library-drawer")
                    .occlude()
                    .absolute()
                    .top(px(58.0))
                    .left(px(16.0))
                    .bottom(px(86.0))
                    .w(px(330.0))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(theme.metrics.radius_lg))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .shadow(shadows_pop.clone())
                    .opacity(self.lib_anim.clamp(0.0, 1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().text_color(text_primary).child("Library"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child(format!("{} items", self.library_rows.len())),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .truncate()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(theme.metrics.radius_sm))
                            .bg(surface_elevated)
                            .text_xs()
                            .text_color(text_primary)
                            .child(query_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.0))
                            .children(playlist_chips),
                    )
                    .child(
                        div()
                            .id("library-rows-scroll")
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .children(archive_block)
                    .children(iptv_block)
                    .children(peek_card),
            ));
        }

        // 18-Band Audio EQ & Night Compressor Popover (`Ctrl+E`) — anchored directly above the `EQ` button.
        if self.eq_open || self.eq_anim > 0.01 {
            let preset_chips = EqPreset::ALL.into_iter().map(|preset| {
                let active = self.eq_preset == preset;
                div()
                    .id(SharedString::from(format!("eq-{}", preset.name())))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(if active { accent } else { surface_elevated })
                    .text_color(if active { accent_fg } else { text_secondary })
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus_handle, cx);
                        view.apply_eq_preset(preset);
                        cx.notify();
                    }))
                    .child(preset.name())
            });
            let bands = self.eq_gains_db;
            let band_bars = bands.iter().enumerate().map(|(idx, &db)| {
                let frac = ((db + 12.0) / 24.0).clamp(0.06, 1.0);
                div()
                    .id(SharedString::from(format!("eq-band-{idx}")))
                    .flex()
                    .items_end()
                    .w(px(10.0))
                    .h(px(56.0))
                    .rounded_full()
                    .bg(surface_elevated)
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, evt: &MouseDownEvent, window, cx| {
                            window.focus(&view.focus_handle, cx);
                            let cur = view.eq_gains_db[idx];
                            let next = if evt.modifiers.shift {
                                (cur - 3.0).clamp(-12.0, 12.0)
                            } else if cur >= 12.0 {
                                -12.0
                            } else {
                                (cur + 3.0).min(12.0)
                            };
                            view.set_eq_band_gain(idx, next);
                            view.show_osd(format!(
                                "EQ {:.0} Hz: {:+.0} dB",
                                vl_audio::EQ_BANDS_HZ[idx],
                                next
                            ));
                            cx.notify();
                        }),
                    )
                    .child(div().w_full().h(px(56.0 * frac)).rounded_full().bg(accent))
            });
            let eq_w = 300.0_f32;
            let eq_left = if self.playlist_open || self.pl_anim > 0.01 {
                // Keep EQ cohesively beside the Playlist popover with zero overlap.
                let pl_left = (anchors.pl_cx - 158.0).clamp(14.0, (vp_w - 330.0).max(14.0));
                (pl_left - eq_w - 12.0).max(14.0)
            } else {
                (anchors.eq_cx - eq_w * 0.5).clamp(14.0, (vp_w - eq_w - 14.0).max(14.0))
            };
            let eq_a = self.eq_anim.clamp(0.0, 1.0);
            root = root.child(wrap_blur_measure(
                "eq-wrap",
                self.measured_eq.clone(),
                div()
                    .id("eq-popover")
                    .absolute()
                    .bottom(px(80.0 + (1.0 - eq_a) * 10.0))
                    .left(px(eq_left))
                    .w(px(eq_w))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(14.0))
                    .rounded(px(theme.metrics.radius_lg))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .shadow(shadows_pop.clone())
                    .opacity(eq_a)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().text_color(text_primary).child("18-Band EQ"))
                            .child(
                                div()
                                    .id("eq-comp")
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(theme.metrics.radius_pill))
                                    .bg(if self.compressor_on {
                                        accent
                                    } else {
                                        surface_elevated
                                    })
                                    .text_color(if self.compressor_on {
                                        accent_fg
                                    } else {
                                        text_secondary
                                    })
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        window.focus(&view.focus_handle, cx);
                                        view.execute_action("audio.compressor", window, cx);
                                        cx.notify();
                                    }))
                                    .child("Night Comp"),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap(px(4.0)).children(preset_chips))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .justify_between()
                            .w_full()
                            .children(band_bars),
                    ),
            ));
        }

        if self.active_modal.is_some() {
            self.last_modal = self.active_modal;
        } else if self.modal_anim <= 0.01 {
            self.last_modal = None;
        }
        if self.open_menu.is_some() {
            self.last_menu = self.open_menu;
        } else if self.dropdown_anim <= 0.01 {
            self.last_menu = None;
        }
        // Command Palette overlay (`Ctrl+K`).
        if self.palette_open || self.palette_anim > 0.01 {
            let pal_a = self.palette_anim.clamp(0.0, 1.0);
            let hits = self.palette.search(&self.palette_query);
            let query_display = if self.palette_query.is_empty() {
                "Type a command, subtitle action, tab, or theme…".to_string()
            } else {
                self.palette_query.clone()
            };
            let rows = hits.into_iter().take(10).enumerate().map(|(row_idx, hit)| {
                let selected = row_idx == self.palette_selected;
                let id = hit.action.id.clone();
                let label = hit.action.label.clone();
                let cat = hit.action.category.clone();
                let shortcut = hit.action.shortcut.clone().unwrap_or_default();
                div()
                    .id(SharedString::from(format!("cmd-{id}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(theme.metrics.radius_sm))
                    .bg(if selected {
                        surface_elevated
                    } else {
                        rgba(0x00000000)
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(surface_elevated))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.palette_open = false;
                        view.palette_query.clear();
                        view.palette_selected = 0;
                        view.execute_action(&id, window, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().text_xs().text_color(accent).child(cat))
                            .child(div().text_sm().text_color(text_primary).child(label)),
                    )
                    .child(div().text_xs().text_color(text_muted).child(shortcut))
            });

            root = root.child(
                div()
                    .id("palette-backdrop")
                    .occlude()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_start()
                    .justify_center()
                    .pt(px(96.0))
                    .bg(rgba((pal_a * 0x66 as f32).round() as u32))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, w, cx| {
                            v.palette_open = false;
                            window_focus_and_notify(v, w, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .w(px(500.0))
                            .p(px(14.0))
                            .rounded(px(theme.metrics.radius_lg))
                            .bg(glass)
                            .border_1()
                            .border_color(to_gpui(c.border_strong))
                            .shadow(shadows_pop.clone())
                            .opacity(self.palette_anim.clamp(0.0, 1.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(theme.metrics.radius_sm))
                                    .bg(surface_elevated)
                                    .text_sm()
                                    .text_color(text_primary)
                                    .child(query_display),
                            )
                            .children(rows),
                    ),
            );
        }

        if self.resume_prompt.is_some() {
            self.last_resume_pos_us = self.resume_prompt.as_ref().map(|r| r.position_us);
        } else if self.resume_anim <= 0.01 {
            self.last_resume_pos_us = None;
        }
        // Non-Intrusive Floating Resume Pill (auto-fades after 8 s, never steals playback).
        if let Some(pos) = self
            .resume_prompt
            .as_ref()
            .map(|r| r.position_us)
            .or(self.last_resume_pos_us)
            && (self.resume_prompt.is_some() || self.resume_anim > 0.01)
        {
            let lbl = format!("Resume from {}?", format_timecode(pos));
            let res_a = self.resume_anim.clamp(0.0, 1.0);
            root = root.child(wrap_blur_measure(
                "resume-wrap",
                self.measured_resume.clone(),
                div()
                    .id("resume-pill")
                    .absolute()
                    .bottom(px(86.0 + (1.0 - res_a) * 8.0))
                    .left(px((vp_w * 0.5 - 170.0).max(16.0)))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(to_gpui(c.border_strong))
                    .shadow(shadows_pop.clone())
                    .opacity(res_a)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().text_xs().text_color(text_primary).child(lbl))
                    .child(
                        div()
                            .id("resume-accept")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(theme.metrics.radius_pill))
                            .bg(accent)
                            .text_color(accent_fg)
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.resume_prompt = None;
                                v.record_seek_undo(pos);
                                let _ = v.handle.send(PlaybackCommand::SeekTo {
                                    target_us: pos,
                                    mode: SeekMode::Exact,
                                });
                                v.show_osd(format!("Resumed at {}", format_timecode(pos)));
                                window_focus_and_notify(v, w, cx);
                            }))
                            .child("Resume (Enter)"),
                    )
                    .child(
                        div()
                            .id("resume-dismiss")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(theme.metrics.radius_pill))
                            .bg(surface_elevated)
                            .text_color(text_secondary)
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.resume_prompt = None;
                                window_focus_and_notify(v, w, cx);
                            }))
                            .child("Start Over"),
                    ),
            ));
        }

        // Undo Seek floating chip (`Ctrl+Z`).
        if let Some(ref u) = self.undo_seek {
            let prev_lbl = format!("↩ Undo Seek ({})", format_timecode(u.prev_pos_us));
            root = root.child(
                div()
                    .id("undo-seek-pill")
                    .absolute()
                    .bottom(px(86.0))
                    .left(px(16.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .shadow(shadows_bar.clone())
                    .text_xs()
                    .text_color(accent)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.undo_last_seek();
                        window_focus_and_notify(v, w, cx);
                    }))
                    .child(prev_lbl),
            );
        }

        // Skip Intro / Outro / Credits pill (chapter-aware).
        if let Some(ref probe) = self.last_probe
            && let Some(ch) = probe.chapters.iter().find(|ch| {
                self.position_us >= ch.start_us
                    && self.position_us < ch.end_us.saturating_sub(1_000_000)
                    && skippable_chapter_label(&ch.title).is_some()
            })
            && let Some(skip_lbl) = skippable_chapter_label(&ch.title)
        {
            let target = ch.end_us;
            root = root.child(
                div()
                    .id("skip-intro-pill")
                    .absolute()
                    .bottom(px(86.0))
                    .right(px(if self.playlist_open { 340.0 } else { 16.0 }))
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(accent)
                    .shadow(shadows_bar.clone())
                    .text_xs()
                    .text_color(text_primary)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.record_seek_undo(target);
                        let _ = v.handle.send(PlaybackCommand::SeekTo {
                            target_us: target,
                            mode: SeekMode::Exact,
                        });
                        v.show_osd(format!("{skip_lbl} → {}", format_timecode(target)));
                        window_focus_and_notify(v, w, cx);
                    }))
                    .child(format!("{skip_lbl} →")),
            );
        } else if let (Some(dur), Some(next_p)) = (
            self.duration_us,
            self.playlist
                .get(self.playlist_index + 1)
                .and_then(|s| match s {
                    MediaSource::LocalFile(p) => Some(p.clone()),
                    _ => None,
                })
                .or_else(|| self.next_sibling.clone()),
        ) && dur > 30_000_000
            && self.position_us >= dur.saturating_sub(15_000_000)
            && self.up_next_dismissed_for.as_ref() != Some(&next_p)
        {
            let full_name = next_p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let name = truncate_chars(&full_name, 24);
            let next_open = next_p.clone();
            let next_dismiss = next_p;
            let mut up_label = div()
                .id("up-next-label")
                .text_xs()
                .text_color(text_secondary)
                .child(format!("Up next: {name}"));
            if name != full_name {
                up_label = up_label.tooltip(full_text_tooltip(full_name, &theme));
            }
            root = root.child(
                div()
                    .id("up-next-pill")
                    .absolute()
                    .bottom(px(86.0))
                    .right(px(if self.playlist_open { 340.0 } else { 16.0 }))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(border)
                    .shadow(shadows_bar.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(up_label)
                    .child(
                        div()
                            .id("up-next-play")
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(theme.metrics.radius_pill))
                            .bg(accent)
                            .text_color(accent_fg)
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_in_tab(MediaSource::LocalFile(next_open.clone()), false);
                                window_focus_and_notify(v, w, cx);
                            }))
                            .child("Play Now"),
                    )
                    .child(
                        div()
                            .id("up-next-cancel")
                            .px(px(6.0))
                            .py(px(2.0))
                            .text_xs()
                            .text_color(text_muted)
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.up_next_dismissed_for = Some(next_dismiss.clone());
                                window_focus_and_notify(v, w, cx);
                            }))
                            .child("×"),
                    ),
            );
        }

        if self.context_menu_pos.is_some() {
            self.last_context_menu_pos = self.context_menu_pos;
        } else if self.ctx_anim <= 0.01 {
            self.last_context_menu_pos = None;
        }
        // Unified Right-Click Context Menu on Video Canvas.
        if let Some((cx_x, cx_y)) = self.context_menu_pos.or(self.last_context_menu_pos)
            && (self.context_menu_pos.is_some() || self.ctx_anim > 0.01)
        {
            let ctx_a = self.ctx_anim.clamp(0.0, 1.0);
            let menu_w = 248.0_f32;
            let left = cx_x.clamp(12.0, (vp_w - menu_w - 12.0).max(12.0));
            let top = cx_y.clamp(12.0, (vp_h - 290.0).max(12.0));
            let items: [(&str, &str, &str); 9] = [
                (
                    if is_playing { "Pause" } else { "Play" },
                    "Space",
                    "playback.toggle",
                ),
                ("Jump to Time…", "Ctrl+G", "playback.jump"),
                ("Add Bookmark", "Ctrl+B", "playback.bookmark_add"),
                ("Toggle Subtitles", "V", "sub.toggle"),
                ("18-Band EQ", "Ctrl+E", "audio.eq"),
                ("Playlist / Queue", "Ctrl+P", "playlist.toggle"),
                ("Media & Codec Info…", "Ctrl+J", "tools.media_info"),
                ("Command Palette…", "Ctrl+K", "palette"),
                ("Preferences…", "Ctrl+,", "tools.preferences"),
            ];
            let mut cm = div()
                .id("ctx-menu")
                .occlude()
                .absolute()
                .top(px(top))
                .left(px(left))
                .w(px(menu_w))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(6.0))
                .rounded(px(theme.metrics.radius_md))
                .bg(glass)
                .border_1()
                .border_color(to_gpui(c.border_strong))
                .shadow(shadows_pop.clone())
                .opacity(ctx_a)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (i, (lbl, key_lbl, act)) in items.into_iter().enumerate() {
                cm = cm.child(
                    div()
                        .id(SharedString::from(format!("ctx-item-{i}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(theme.metrics.radius_sm))
                        .cursor_pointer()
                        .hover(|s| s.bg(surface_elevated))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.context_menu_pos = None;
                            if act == "palette" {
                                v.refresh_recent_and_bookmarks();
                                v.rebuild_palette_dynamic();
                                v.palette_open = true;
                                v.palette_query.clear();
                                v.palette_selected = 0;
                            } else {
                                v.execute_action(act, w, cx);
                            }
                            window_focus_and_notify(v, w, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(text_primary)
                                .child(lbl),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(text_muted)
                                .child(key_lbl),
                        ),
                );
            }
            root = root.child(wrap_blur_measure(
                "ctx-menu-wrap",
                self.measured_context_menu.clone(),
                cm,
            ));
        }

        if self.playlist_open || self.pl_anim > 0.01 {
            root = root.child(self.render_playlist_panel(&theme, vp_w, cx));
        }

        // Floating hover keyframe thumbnail preview above seek track (above resume pill!).
        if let Some(hover_us) = self.hover_us
            && show_hud
        {
            let card_w = 180.0_f32;
            let left = (self.hover_x - card_w * 0.5).clamp(16.0, (vp_w - card_w - 16.0).max(16.0));
            let mut card = div()
                .absolute()
                .bottom(px(82.0))
                .left(px(left))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .p(px(6.0))
                .rounded(px(theme.metrics.radius_md))
                .bg(glass)
                .border_1()
                .border_color(border)
                .shadow(shadows_pop.clone());

            if let Some((_, ref thumb)) = self.hover_thumb {
                card = card.child(
                    img(ImageSource::Render(Arc::clone(thumb)))
                        .w(px(card_w - 12.0))
                        .h(px(94.0))
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(theme.metrics.radius_sm)),
                );
            }
            card = card.child(
                div()
                    .text_xs()
                    .text_color(text_primary)
                    .child(format_timecode(hover_us)),
            );
            root = root.child(card);
        }

        if self.app_view == AppView::Home {
            root = root.child(self.render_home_overlay(cx));
        }

        if let Some(menu) = self.open_menu.or(self.last_menu)
            && (self.open_menu.is_some() || self.dropdown_anim > 0.01)
        {
            root = root.child(self.render_dropdown_menu(menu, &theme, vp_w, vp_h, cx));
        }

        if let Some(modal) = self.active_modal.or(self.last_modal)
            && (self.active_modal.is_some() || self.modal_anim > 0.01)
        {
            root = root.child(self.render_modal(modal, &theme, cx));
        }

        if self.welcome_open || self.welcome_anim > 0.01 {
            let wel_a = self.welcome_anim.clamp(0.0, 1.0);
            let active_id = self
                .theme_ids
                .get(self.theme_index)
                .cloned()
                .unwrap_or_default();
            let chip = |id: String, lbl: String, active: bool| {
                div()
                    .id(SharedString::from(id))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(if active { accent } else { surface_elevated })
                    .text_color(if active { accent_fg } else { text_secondary })
                    .text_xs()
                    .cursor_pointer()
                    .child(lbl)
            };
            let theme_chips = self.theme_ids.iter().map(|id| {
                let id_owned = id.clone();
                let t_name = self
                    .registry
                    .get(id)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| id.clone());
                chip(format!("fre-theme-{id}"), t_name, *id == active_id).on_click(cx.listener(
                    move |v, _, w, cx| {
                        v.execute_action(&format!("theme.set.{id_owned}"), w, cx);
                        cx.notify();
                    },
                ))
            });
            let fre_card = div()
                .id("welcome-card")
                .w(px(460.0))
                .p(px(24.0))
                .rounded(px(theme.metrics.radius_lg))
                .bg(glass)
                .border_1()
                .border_color(to_gpui(c.border_strong))
                .shadow(shadows_pop.clone())
                .opacity(wel_a)
                .flex()
                .flex_col()
                .gap(px(16.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .children(self.app_icon.as_ref().map(|ic| {
                            img(ImageSource::Render(Arc::clone(ic)))
                                .w(px(44.0))
                                .h(px(44.0))
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().text_lg().text_color(text_primary).child("Welcome to Veela"))
                                .child(div().text_xs().text_color(text_muted).child("Pick your defaults. You can change these anytime in Preferences.")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(div().text_xs().text_color(text_secondary).child("Theme"))
                        .child(div().flex().flex_wrap().gap(px(6.0)).children(theme_chips)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div().flex().items_center().justify_between()
                                .child(div().text_xs().text_color(text_secondary).child("Acrylic backdrop blur (GPU)"))
                                .child(chip("fre-blur".into(), if self.settings.acrylic_blur { "On".into() } else { "Off".into() }, self.settings.acrylic_blur)
                                    .on_click(cx.listener(|v, _, _, cx| { v.settings.acrylic_blur = !v.settings.acrylic_blur; cx.notify(); }))),
                        )
                        .child(
                            div().flex().items_center().justify_between()
                                .child(div().text_xs().text_color(text_secondary).child("Auto-queue next episode"))
                                .child(chip("fre-next".into(), if self.settings.auto_load_next_sibling { "On".into() } else { "Off".into() }, self.settings.auto_load_next_sibling)
                                    .on_click(cx.listener(|v, _, _, cx| { v.settings.auto_load_next_sibling = !v.settings.auto_load_next_sibling; cx.notify(); }))),
                        )
                        .child(
                            div().flex().items_center().justify_between()
                                .child(div().text_xs().text_color(text_secondary).child("Resume playback"))
                                .child(div().flex().gap(px(4.0)).children(ResumeMode::ALL.into_iter().map(|m| {
                                    chip(format!("fre-res-{}", m.label()), m.label().into(), self.settings.resume_mode == m)
                                        .on_click(cx.listener(move |v, _, _, cx| { v.settings.resume_mode = m; cx.notify(); }))
                                }))),
                        )
                        .child(
                            div().flex().items_center().justify_between()
                                .child(div().text_xs().text_color(text_secondary).child("Default video player"))
                                .child(chip("fre-default".into(), if self.is_default_player { "Default ✓".into() } else { "Set as Default".into() }, self.is_default_player)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        match desktop_install::set_as_default_video_player() {
                                            Ok(()) => {
                                                v.is_default_player = true;
                                                v.show_osd("Veela set as default video player");
                                            }
                                            Err(err) => v.show_osd(format!("Could not set default: {err}")),
                                        }
                                        cx.notify();
                                    }))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .id("fre-done")
                                .px(px(18.0))
                                .py(px(8.0))
                                .rounded(px(theme.metrics.radius_pill))
                                .bg(accent)
                                .text_color(accent_fg)
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(|v, _, w, cx| {
                                    let _ = desktop_install::install_desktop_entry();
                                    v.settings.first_run_complete = true;
                                    v.save_settings();
                                    v.welcome_open = false;
                                    window_focus_and_notify(v, w, cx);
                                }))
                                .child("Get Started"),
                        ),
                );
            let fre_slot = self.measured_welcome.clone();
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba((wel_a * 0x66 as f32).round() as u32))
                    .on_children_prepainted(move |children, window, _cx| {
                        if let Some(b) = children.first() {
                            let rect = [
                                f32::from(b.origin.x),
                                f32::from(b.origin.y),
                                f32::from(b.size.width),
                                f32::from(b.size.height),
                            ];
                            let changed = fre_slot.get().is_none_or(|prev| {
                                (prev[0] - rect[0]).abs() > 0.5
                                    || (prev[1] - rect[1]).abs() > 0.5
                                    || (prev[2] - rect[2]).abs() > 0.5
                                    || (prev[3] - rect[3]).abs() > 0.5
                            });
                            if changed {
                                fre_slot.set(Some(rect));
                                window.refresh();
                            }
                        }
                    })
                    .id("welcome-backdrop")
                    .occlude()
                    .child(fre_card),
            );
        }

        // Topmost layer: Dock hover tooltip pill (rendered AFTER all popups, menus, and modals).
        if let Some((ref tip, tip_cx)) = self.dock_tooltip
            && show_hud
            && self.hover_us.is_none()
            && self.active_modal.is_none()
            && self.open_menu.is_none()
            && self.context_menu_pos.is_none()
        {
            let est_w = ((tip.chars().count() as f32) * 6.4 + 26.0).clamp(80.0, 320.0);
            let left = (tip_cx - est_w * 0.5).clamp(12.0, (vp_w - est_w - 12.0).max(12.0));
            let tip_a = self.tooltip_anim.clamp(0.0, 1.0);
            root = root.child(
                div()
                    .absolute()
                    .bottom(px(76.0 + (1.0 - tip_a) * 5.0))
                    .left(px(left))
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded(px(theme.metrics.radius_pill))
                    .bg(glass)
                    .border_1()
                    .border_color(to_gpui(c.border_strong))
                    .shadow(shadows_pop.clone())
                    .opacity(tip_a)
                    .text_xs()
                    .text_color(text_primary)
                    .child(tip.clone()),
            );
        }

        if self.modal_anim <= 0.02 && self.active_modal.is_none() {
            self.measured_modal.set(None);
        }
        if self.welcome_anim <= 0.02 && !self.welcome_open {
            self.measured_welcome.set(None);
        }
        if !(self.playlist_open || self.pl_anim > 0.02) {
            self.measured_playlist.set(None);
        }
        if !(self.eq_open || self.eq_anim > 0.02) {
            self.measured_eq.set(None);
        }
        if !(self.library_open || self.lib_anim > 0.02) {
            self.measured_library.set(None);
        }
        if self.context_menu_pos.is_none() && self.ctx_anim <= 0.02 {
            self.measured_context_menu.set(None);
        }
        if self.resume_prompt.is_none() && self.resume_anim <= 0.02 {
            self.measured_resume.set(None);
        }
        // Sync active rounded-rectangle chrome regions to `libplacebo` for GPU Acrylic backdrop blur.
        let scale = window.scale_factor().max(0.5);
        let mut blur_rects: Vec<BlurRect> = Vec::with_capacity(8);
        if self.settings.acrylic_blur && has_video_surface && !is_idle && self.has_video_track {
            let push_rect =
                |list: &mut Vec<BlurRect>, x: f32, y: f32, w: f32, h: f32, r: f32, a: f32| {
                    if list.len() < 16 && w > 2.0 && h > 2.0 && a > 0.02 {
                        let clamped_r = r.min(0.5 * w.min(h)).max(0.0);
                        list.push(BlurRect {
                            x: x * scale,
                            y: y * scale,
                            w: w * scale,
                            h: h * scale,
                            radius: clamped_r * scale,
                            alpha: a.clamp(0.0, 1.0),
                        });
                    }
                };
            let rm = theme.metrics.radius_md;
            let rl = theme.metrics.radius_lg;
            let rp = theme.metrics.radius_pill;
            if show_menu {
                push_rect(&mut blur_rects, 0.0, 0.0, vp_w, 38.0, 0.0, 1.0);
            }
            if pause_alpha > 0.02
                && self.app_view == AppView::Player
                && self.state == PlaybackState::Paused
                && self.media_metadata.is_some()
                && self.active_modal.is_none()
                && !self.palette_open
                && !self.library_open
                && !self.playlist_open
                && !self.eq_open
                && self.open_menu.is_none()
            {
                push_rect(
                    &mut blur_rects,
                    0.0,
                    36.0,
                    vp_w,
                    (vp_h - 36.0).max(1.0),
                    0.0,
                    pause_alpha,
                );
            }
            if show_hud || self.hud_anim > 0.02 {
                let dock_h = 52.0_f32;
                let dock_y = vp_h - 16.0 - dock_h;
                push_rect(
                    &mut blur_rects,
                    hud_left,
                    dock_y,
                    hud_width,
                    dock_h,
                    rp,
                    self.hud_anim,
                );
            }
            if let Some([x, y, w, h]) = self.measured_eq.get() {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rl,
                    self.eq_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_playlist.get() {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rl,
                    self.pl_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_library.get() {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rl,
                    self.lib_anim.clamp(0.0, 1.0),
                );
            }
            if let Some(menu) = self.open_menu.or(self.last_menu)
                && (self.open_menu.is_some() || self.dropdown_anim > 0.02)
                && let Some([x, y, w, h]) = self.measured_dropdowns[top_menu_idx(menu)].get()
            {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rm,
                    self.dropdown_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_modal.get()
                && (self.active_modal.is_some() || self.modal_anim > 0.02)
            {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rl,
                    self.modal_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_welcome.get()
                && (self.welcome_open || self.welcome_anim > 0.02)
            {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rl,
                    self.welcome_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_context_menu.get()
                && (self.context_menu_pos.is_some() || self.ctx_anim > 0.02)
            {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rm,
                    self.ctx_anim.clamp(0.0, 1.0),
                );
            }
            if let Some([x, y, w, h]) = self.measured_resume.get()
                && (self.resume_prompt.is_some() || self.resume_anim > 0.02)
            {
                push_rect(
                    &mut blur_rects,
                    x,
                    y,
                    w,
                    h,
                    rp,
                    self.resume_anim.clamp(0.0, 1.0),
                );
            }
        }
        let blur_enabled = self.settings.acrylic_blur;
        if self.last_blur_sent.0 != blur_enabled || self.last_blur_sent.1 != blur_rects {
            self.last_blur_sent = (blur_enabled, blur_rects.clone());
            if let Some(ref p) = self.presenter {
                p.send(RenderCmd::SetBlur {
                    enabled: blur_enabled,
                    rects: blur_rects,
                });
            }
        }

        let is_max = window.is_maximized();
        let win_key = (vp_w.round() as u32, vp_h.round() as u32, is_max);
        if win_key.0 >= 480 && win_key.1 >= 300 && self.last_saved_window != win_key {
            self.last_saved_window = win_key;
            save_window_state(&PersistedWindowState {
                width: vp_w,
                height: vp_h,
                maximized: is_max,
            });
        }

        // Client-side edge & corner resize handles for smooth Wayland resizing.
        root = root
            .child(
                div()
                    .id("resize-top")
                    .cursor(gpui::CursorStyle::ResizeUpDown)
                    .absolute()
                    .top(px(0.0))
                    .left(px(12.0))
                    .right(px(12.0))
                    .h(px(4.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Top);
                    }),
            )
            .child(
                div()
                    .id("resize-tl")
                    .cursor(gpui::CursorStyle::ResizeUpLeftDownRight)
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w(px(10.0))
                    .h(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::TopLeft);
                    }),
            )
            .child(
                div()
                    .id("resize-tr")
                    .cursor(gpui::CursorStyle::ResizeUpRightDownLeft)
                    .absolute()
                    .top(px(0.0))
                    .right(px(0.0))
                    .w(px(10.0))
                    .h(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::TopRight);
                    }),
            )
            .child(
                div()
                    .id("resize-left")
                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                    .absolute()
                    .top(px(8.0))
                    .bottom(px(12.0))
                    .left(px(0.0))
                    .w(px(5.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Left);
                    }),
            )
            .child(
                div()
                    .id("resize-right")
                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                    .absolute()
                    .top(px(8.0))
                    .bottom(px(12.0))
                    .right(px(0.0))
                    .w(px(5.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Right);
                    }),
            )
            .child(
                div()
                    .id("resize-bottom")
                    .cursor(gpui::CursorStyle::ResizeUpDown)
                    .absolute()
                    .left(px(12.0))
                    .right(px(12.0))
                    .bottom(px(0.0))
                    .h(px(5.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Bottom);
                    }),
            )
            .child(
                div()
                    .id("resize-bl")
                    .cursor(gpui::CursorStyle::ResizeUpRightDownLeft)
                    .absolute()
                    .left(px(0.0))
                    .bottom(px(0.0))
                    .w(px(12.0))
                    .h(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::BottomLeft);
                    }),
            )
            .child(
                div()
                    .id("resize-br")
                    .cursor(gpui::CursorStyle::ResizeUpLeftDownRight)
                    .absolute()
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .w(px(12.0))
                    .h(px(12.0))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::BottomRight);
                    }),
            );

        root
    }
}

impl PlayerView {
    fn render_home_overlay(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let cur_dir = self.home.current_dir.clone();
        let can_back = self.home.can_go_back();
        let can_fwd = self.home.can_go_forward();
        let show_all = self.home.show_all_files;
        let sort = self.home.sort;
        let view_mode = self.home.view_mode;
        let selected = self.home.selected;

        let theme = self.current_theme();
        let c = &theme.colors;
        let amber = to_gpui(c.accent);
        let amber_bg = rgba(0xe59d5224);
        let panel_bg = to_gpui(c.window_bg);
        let sidebar_bg = to_gpui(c.surface_bg);
        let card_bg = to_gpui(c.surface_elevated);
        let border_subtle = to_gpui(c.border_subtle);

        let sort_arrow = |field: crate::home_view::HomeSortField| -> &'static str {
            if sort.field == field {
                if sort.ascending { " ▲" } else { " ▼" }
            } else {
                ""
            }
        };

        // Left sidebar: PLACES & DRIVES
        let mut sidebar = div()
            .id("home-sidebar")
            .w(px(176.0))
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border_subtle)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(10.0))
            .overflow_y_scroll()
            .child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(0x8a8580))
                    .child("PLACES"),
            );

        for (idx, (label, path)) in crate::home_view::quick_places().into_iter().enumerate() {
            let active = cur_dir == path;
            let nav_path = path.clone();
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("home-place-{idx}")))
                    .w_full()
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(if active {
                        rgba(0xffffff12)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| s.bg(rgba(0xffffff0f)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.home.navigate(nav_path.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .rounded(px(2.0))
                            .flex_shrink_0()
                            .bg(if active { amber } else { rgb(0x6e6a65) }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if active { rgb(0xf5f2ef) } else { rgb(0xc4bfb9) })
                            .child(label),
                    ),
            );
        }

        for (idx, pin_path) in self.home.pinned_dirs.clone().into_iter().enumerate() {
            let active = cur_dir == pin_path;
            let label = pin_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Pinned")
                .to_string();
            let nav_path = pin_path.clone();
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("home-pin-{idx}")))
                    .w_full()
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(if active {
                        rgba(0xffffff12)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| s.bg(rgba(0xffffff0f)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.home.navigate(nav_path.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(amber),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if active {
                                to_gpui(c.text_primary)
                            } else {
                                to_gpui(c.text_muted)
                            })
                            .child(label),
                    ),
            );
        }

        sidebar = sidebar.child(
            div()
                .mt(px(10.0))
                .px(px(8.0))
                .py(px(4.0))
                .text_xs()
                .text_color(rgb(0x8a8580))
                .child("DRIVES"),
        );

        let text_primary = to_gpui(c.text_primary);
        let text_muted = to_gpui(c.text_muted);

        for (idx, drive) in self.home.drives.clone().into_iter().enumerate() {
            let is_mounted = drive.path.is_some();
            let active = drive.path.as_ref().is_some_and(|p| cur_dir == *p);
            let label = drive.label.clone();
            let size_badge = drive.size.clone();
            let dev_path = drive.path.clone();
            let dev_node = drive.device.clone();
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("home-drive-{idx}")))
                    .w_full()
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(if active {
                        rgba(0xffffff12)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| s.bg(rgba(0xffffff0f)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ref p) = dev_path {
                            v.home.navigate(p.clone());
                        } else if let Some(ref dev) = dev_node {
                            v.show_osd(format!("Mounting {label}…"));
                            v.home.request_mount(label.clone(), dev.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(if active {
                                amber
                            } else if is_mounted {
                                text_muted
                            } else {
                                rgba(0x8a858066)
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if active { text_primary } else { text_muted })
                            .child(drive.label),
                    )
                    .children(size_badge.map(|sz| {
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(text_muted)
                            .child(sz)
                    })),
            );
        }

        // Interactive breadcrumb bar (or editable path bar via Ctrl+L / click)
        let mut crumb_bar = div()
            .id("home-crumb-bar")
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(rgb(0x211f1d))
            .border_1()
            .border_color(if self.home.path_editing {
                amber
            } else {
                border_subtle
            })
            .flex()
            .items_center()
            .gap(px(4.0))
            .on_click(cx.listener(|v, _, _, cx| {
                if !v.home.path_editing {
                    let path = v.home.current_dir.to_string_lossy().into_owned();
                    v.home.path_input_state.set(path, true);
                    v.home.path_editing = true;
                    cx.notify();
                }
            }));

        if self.home.path_editing {
            let display = self.home.path_input_state.display_with_caret();
            crumb_bar = crumb_bar.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .px(px(2.0))
                    .rounded(px(3.0))
                    .bg(if self.home.path_input_state.select_all {
                        amber_bg
                    } else {
                        rgba(0x00000000)
                    })
                    .text_color(rgb(0xf5f2ef))
                    .child(display),
            );
        } else {
            let crumbs = crate::home_view::breadcrumbs(&cur_dir);
            let crumb_len = crumbs.len();
            // Smart truncation: collapse deep middle segments into "…" while keeping root + last 2 segments.
            let visible_crumbs: Vec<Option<(usize, String, PathBuf)>> = if crumb_len > 4 {
                let mut v = Vec::with_capacity(4);
                v.push(Some((0, crumbs[0].0.clone(), crumbs[0].1.clone())));
                v.push(None); // ellipsis placeholder
                for (offset, item) in crumbs[crumb_len - 2..].iter().enumerate() {
                    let orig_i = crumb_len - 2 + offset;
                    v.push(Some((orig_i, item.0.clone(), item.1.clone())));
                }
                v
            } else {
                crumbs
                    .into_iter()
                    .enumerate()
                    .map(|(i, (l, p))| Some((i, l, p)))
                    .collect()
            };
            let vis_len = visible_crumbs.len();
            for (pos, entry) in visible_crumbs.into_iter().enumerate() {
                if pos > 0 {
                    crumb_bar = crumb_bar.child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x706b66))
                            .flex_shrink_0()
                            .child("›"),
                    );
                }
                if let Some((i, label, path)) = entry {
                    let is_last = pos + 1 == vis_len;
                    let nav_path = path.clone();
                    let full_lbl = label.clone();
                    let mut seg = div()
                        .id(SharedString::from(format!("home-crumb-{i}")))
                        .text_xs()
                        .text_color(if is_last {
                            rgb(0xf5f2ef)
                        } else {
                            rgb(0xb0aba5)
                        })
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(0xf5f2ef)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.home.navigate(nav_path.clone());
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(label);
                    if is_last {
                        seg = seg
                            .min_w_0()
                            .truncate()
                            .tooltip(full_text_tooltip(full_lbl, theme));
                    } else {
                        seg = seg.flex_shrink_0();
                    }
                    crumb_bar = crumb_bar.child(seg);
                } else {
                    crumb_bar = crumb_bar.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x706b66))
                            .child("…"),
                    );
                }
            }
        }

        // Top toolbar
        let toolbar = div()
            .w_full()
            .min_w_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(sidebar_bg)
            .border_b_1()
            .border_color(border_subtle)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id("home-back")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(rgba(0xffffff10)))
                    .text_xs()
                    .text_color(if can_back {
                        rgb(0xf5f2ef)
                    } else {
                        rgb(0x5e5a55)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.home.go_back();
                        cx.notify();
                    }))
                    .child("←"),
            )
            .child(
                div()
                    .id("home-fwd")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(rgba(0xffffff10)))
                    .text_xs()
                    .text_color(if can_fwd {
                        rgb(0xf5f2ef)
                    } else {
                        rgb(0x5e5a55)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.home.go_forward();
                        cx.notify();
                    }))
                    .child("→"),
            )
            .child(
                div()
                    .id("home-up")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(rgba(0xffffff10)))
                    .text_xs()
                    .text_color(rgb(0xf5f2ef))
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.home.go_up();
                        cx.notify();
                    }))
                    .child("↑"),
            )
            .child(crumb_bar)
            .child(
                div()
                    .id("home-filter-box")
                    .w(px(150.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(if self.home.filter_editing {
                        amber
                    } else {
                        border_subtle
                    })
                    .text_xs()
                    .text_color(
                        if self.home.filter.is_empty() && !self.home.filter_editing {
                            text_muted
                        } else {
                            text_primary
                        },
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.home.path_editing = false;
                        v.home.filter_editing = true;
                        v.home.filter_input_state.select_all = false;
                        cx.notify();
                    }))
                    .child(if self.home.filter_editing {
                        self.home.filter_input_state.display_with_caret()
                    } else if self.home.filter.is_empty() {
                        "Filter folder…".to_string()
                    } else {
                        self.home.filter.clone()
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border_subtle)
                    .overflow_hidden()
                    .child(
                        div()
                            .id("home-mode-grid")
                            .px(px(10.0))
                            .py(px(4.0))
                            .text_xs()
                            .bg(if view_mode == crate::home_view::HomeViewMode::Grid {
                                amber
                            } else {
                                rgba(0x00000000)
                            })
                            .text_color(if view_mode == crate::home_view::HomeViewMode::Grid {
                                rgb(0x161412)
                            } else {
                                rgb(0xc4bfb9)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.home.set_view_mode(crate::home_view::HomeViewMode::Grid);
                                cx.notify();
                            }))
                            .child("Grid"),
                    )
                    .child(
                        div()
                            .id("home-mode-list")
                            .px(px(10.0))
                            .py(px(4.0))
                            .text_xs()
                            .bg(if view_mode == crate::home_view::HomeViewMode::List {
                                amber
                            } else {
                                rgba(0x00000000)
                            })
                            .text_color(if view_mode == crate::home_view::HomeViewMode::List {
                                rgb(0x161412)
                            } else {
                                rgb(0xc4bfb9)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.home.set_view_mode(crate::home_view::HomeViewMode::List);
                                cx.notify();
                            }))
                            .child("List"),
                    ),
            )
            .child(
                div()
                    .id("home-show-all")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .bg(if show_all { amber_bg } else { rgba(0x00000000) })
                    .text_xs()
                    .text_color(if show_all { amber } else { rgb(0xb0aba5) })
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.home.show_all_files = !v.home.show_all_files;
                        v.home.reload();
                        cx.notify();
                    }))
                    .child(if show_all {
                        "☑ Show all files"
                    } else {
                        "☐ Show all files"
                    }),
            );

        // Main content area: Grid OR List view
        let mut content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden();

        if view_mode == crate::home_view::HomeViewMode::List {
            content = content.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(18.0))
                    .py(px(6.0))
                    .bg(sidebar_bg)
                    .border_b_1()
                    .border_color(border_subtle)
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("home-col-name")
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(0xb8b2ab))
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.home.toggle_sort(crate::home_view::HomeSortField::Name);
                                cx.notify();
                            }))
                            .child(format!(
                                "Name{}",
                                sort_arrow(crate::home_view::HomeSortField::Name)
                            )),
                    )
                    .child(
                        div()
                            .id("home-col-size")
                            .w(px(90.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xb8b2ab))
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.home.toggle_sort(crate::home_view::HomeSortField::Size);
                                cx.notify();
                            }))
                            .child(format!(
                                "Size{}",
                                sort_arrow(crate::home_view::HomeSortField::Size)
                            )),
                    )
                    .child(
                        div()
                            .w(px(76.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xb8b2ab))
                            .child("Quality"),
                    )
                    .child(
                        div()
                            .w(px(68.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xb8b2ab))
                            .child("Duration"),
                    )
                    .child(
                        div()
                            .id("home-col-modified")
                            .w(px(100.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xb8b2ab))
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.home
                                    .toggle_sort(crate::home_view::HomeSortField::Modified);
                                cx.notify();
                            }))
                            .child(format!(
                                "Modified{}",
                                sort_arrow(crate::home_view::HomeSortField::Modified)
                            )),
                    ),
            );

            let mut list = div()
                .id("home-file-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.home.scroll_handle)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(8.0));

            for (fi, &ei) in self.home.filtered.iter().enumerate() {
                let entry = &self.home.entries[ei];
                let is_sel = fi == selected;
                let thumb = self.home.thumbnail_for(&entry.path);
                let path_click = entry.path.clone();
                let is_dir = entry.is_dir;
                let name_lbl = entry.name.clone();
                let size_lbl = entry.size_label.clone();
                let mod_lbl = entry.modified_label.clone();
                let meta_opt = self.home.meta_for(&entry.path);
                let qual_lbl = meta_opt
                    .and_then(|m| m.res_tag.clone())
                    .unwrap_or_else(|| "—".to_string());
                let dur_lbl = meta_opt
                    .and_then(|m| m.duration_label.clone())
                    .unwrap_or_else(|| "—".to_string());

                list = list.child(
                    div()
                        .id(SharedString::from(format!("home-row-{fi}")))
                        .w_full()
                        .h(px(36.0))
                        .flex_shrink_0()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(if is_sel { amber_bg } else { rgba(0x00000000) })
                        .hover(|s| s.bg(rgba(0xffffff10)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| {
                            v.home.selected = fi;
                            v.home.context_menu = None;
                            if ev.click_count() >= 2 {
                                if is_dir {
                                    v.home.navigate(path_click.clone());
                                } else {
                                    v.open_in_tab(
                                        MediaSource::LocalFile(path_click.clone()),
                                        false,
                                    );
                                    v.app_view = AppView::Player;
                                }
                            }
                            cx.notify();
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                v.home.selected = fi;
                                v.home.context_menu =
                                    Some((f32::from(ev.position.x), f32::from(ev.position.y), ei));
                                v.home.context_menu_opened_at = Some(Instant::now());
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(crate::home_view::entry_icon(entry, thumb))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .text_color(rgb(0xf5f2ef))
                                        .child(name_lbl),
                                ),
                        )
                        .child(
                            div()
                                .w(px(90.0))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0xa8a29b))
                                .child(size_lbl),
                        )
                        .child(
                            div()
                                .w(px(76.0))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(amber)
                                .child(qual_lbl),
                        )
                        .child(
                            div()
                                .w(px(68.0))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0xa8a29b))
                                .child(dur_lbl),
                        )
                        .child(
                            div()
                                .w(px(100.0))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0xa8a29b))
                                .child(mod_lbl),
                        ),
                );
            }
            content = content.child(list);
        } else {
            // Grid view (symmetric centered container; cards stay left-aligned inside each row).
            let grid_vp_w =
                (f32::from(self.home.scroll_handle.bounds().size.width) - 32.0).max(200.0);
            let grid_cols = (((grid_vp_w + 14.0) / 214.0).floor() as usize).max(1);
            let grid_inner_w =
                grid_cols as f32 * 200.0 + (grid_cols.saturating_sub(1)) as f32 * 14.0;
            let mut grid = div()
                .w(px(grid_inner_w))
                .mx_auto()
                .flex()
                .flex_wrap()
                .content_start()
                .gap(px(14.0));

            for (fi, &ei) in self.home.filtered.iter().enumerate() {
                let entry = &self.home.entries[ei];
                let is_sel = fi == selected;
                let thumb = self
                    .home
                    .poster_for(&entry.path)
                    .or_else(|| self.home.thumbnail_for(&entry.path));
                let path_click = entry.path.clone();
                let is_dir = entry.is_dir;
                let name_lbl = entry.name.clone();
                let meta = self.home.meta_for(&entry.path);
                let duration_badge =
                    meta.and_then(|m| m.duration_label.clone())
                        .unwrap_or_else(|| {
                            if is_dir {
                                String::new()
                            } else {
                                entry.size_label.clone()
                            }
                        });
                let res_tag = meta.and_then(|m| m.res_tag.clone());

                let thumb_box = if is_dir {
                    div()
                        .w_full()
                        .h(px(106.0))
                        .rounded(px(6.0))
                        .bg(sidebar_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(crate::home_view::folder_icon(0xe59d52))
                        .into_any_element()
                } else if let Some(ri) = thumb {
                    div()
                        .w_full()
                        .h(px(106.0))
                        .rounded(px(6.0))
                        .overflow_hidden()
                        .bg(rgb(0x11100f))
                        .relative()
                        .child(img(ri).w_full().h_full().object_fit(ObjectFit::Cover))
                        .children(res_tag.map(|tag| {
                            div()
                                .absolute()
                                .left(px(6.0))
                                .top(px(6.0))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .bg(rgba(0x000000b8))
                                .text_xs()
                                .text_color(amber)
                                .child(tag)
                        }))
                        .child(
                            div()
                                .absolute()
                                .right(px(6.0))
                                .bottom(px(6.0))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .bg(rgba(0x000000b8))
                                .text_xs()
                                .text_color(rgb(0xf5f2ef))
                                .child(duration_badge),
                        )
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .h(px(106.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x2a2724))
                        .flex()
                        .items_center()
                        .justify_center()
                        .relative()
                        .child(div().text_lg().text_color(rgb(0x8a8580)).child("▶"))
                        .children(res_tag.map(|tag| {
                            div()
                                .absolute()
                                .left(px(6.0))
                                .top(px(6.0))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .bg(rgba(0x000000b8))
                                .text_xs()
                                .text_color(amber)
                                .child(tag)
                        }))
                        .child(
                            div()
                                .absolute()
                                .right(px(8.0))
                                .bottom(px(6.0))
                                .text_xs()
                                .text_color(rgb(0xb8b2ab))
                                .child(duration_badge),
                        )
                        .into_any_element()
                };

                grid = grid.child(
                    div()
                        .id(SharedString::from(format!("home-card-{fi}")))
                        .w(px(200.0))
                        .flex_shrink_0()
                        .p(px(8.0))
                        .rounded(px(10.0))
                        .bg(card_bg)
                        .border_1()
                        .border_color(if is_sel { amber } else { border_subtle })
                        .hover(|s| s.border_color(if is_sel { amber } else { rgba(0xffffff30) }))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| {
                            v.home.selected = fi;
                            v.home.context_menu = None;
                            if ev.click_count() >= 2 {
                                if is_dir {
                                    v.home.navigate(path_click.clone());
                                } else {
                                    v.open_in_tab(
                                        MediaSource::LocalFile(path_click.clone()),
                                        false,
                                    );
                                    v.app_view = AppView::Player;
                                }
                            }
                            cx.notify();
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                v.home.selected = fi;
                                v.home.context_menu =
                                    Some((f32::from(ev.position.x), f32::from(ev.position.y), ei));
                                v.home.context_menu_opened_at = Some(Instant::now());
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(thumb_box)
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(0xf5f2ef))
                                .child(name_lbl),
                        ),
                );
            }
            content = content.child(
                div()
                    .id("home-file-grid")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.home.scroll_handle)
                    .p(px(16.0))
                    .child(grid),
            );
        }

        // Explicit themed scrollbar indicator on the right edge when content overflows.
        let scroll_max_y = f32::from(self.home.scroll_handle.max_offset().y);
        let scroll_vp_h = f32::from(self.home.scroll_handle.bounds().size.height);
        let scroll_cur_y =
            (-f32::from(self.home.scroll_handle.offset().y)).clamp(0.0, scroll_max_y.max(0.0));
        if scroll_max_y > 1.0 && scroll_vp_h > 40.0 {
            let total_h = scroll_vp_h + scroll_max_y;
            let track_h = (scroll_vp_h - 8.0).max(24.0);
            let thumb_h = ((scroll_vp_h / total_h) * track_h).clamp(28.0, track_h);
            let thumb_y = (scroll_cur_y / scroll_max_y) * (track_h - thumb_h);
            content = content.relative().child(
                div()
                    .id("home-scrollbar-track")
                    .absolute()
                    .top(px(4.0))
                    .bottom(px(4.0))
                    .right(px(3.0))
                    .w(px(6.0))
                    .rounded(px(999.0))
                    .bg(rgba(0xffffff0f))
                    .child(
                        div()
                            .id("home-scrollbar-thumb")
                            .absolute()
                            .top(px(thumb_y))
                            .left(px(0.0))
                            .w(px(6.0))
                            .h(px(thumb_h))
                            .rounded(px(999.0))
                            .bg(rgba(0xffffff44)),
                    ),
            );
        }

        let mut overlay = div()
            .id("home-view-overlay")
            .occlude()
            .absolute()
            .top(px(36.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(panel_bg)
            .flex()
            .flex_row()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if v.home.context_menu.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .children(self.last_error.clone().map(|err| {
                        let err_copy = err.clone();
                        let retry_src = self
                            .tabs
                            .get(self.active_tab)
                            .and_then(|t| t.source.clone());
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .px(px(14.0))
                            .py(px(8.0))
                            .bg(rgba(0xdc262628))
                            .border_b_1()
                            .border_color(rgba(0xef444466))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(text_primary)
                                    .child(format!("Error: {err}")),
                            )
                            .children(retry_src.map(|src| {
                                div()
                                    .id("home-err-retry")
                                    .flex_shrink_0()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(rgba(0xffffff20))
                                    .text_xs()
                                    .text_color(text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.last_error = None;
                                        v.open_in_tab(src.clone(), false);
                                        v.app_view = AppView::Player;
                                        cx.notify();
                                    }))
                                    .child("Retry")
                            }))
                            .child(
                                div()
                                    .id("home-err-copy")
                                    .flex_shrink_0()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(rgba(0xffffff18))
                                    .text_xs()
                                    .text_color(text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            err_copy.clone(),
                                        ));
                                    }))
                                    .child("Copy"),
                            )
                            .child(
                                div()
                                    .id("home-err-dismiss")
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .text_xs()
                                    .text_color(text_primary)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(0xffffff18)))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.last_error = None;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            )
                    }))
                    .child(toolbar)
                    .child(content)
                    .children(
                        self.tabs
                            .get(self.active_tab)
                            .filter(|t| t.source.is_some())
                            .map(|t| {
                                let playing = self.state == PlaybackState::Playing;
                                let title = t.title.clone();
                                let pos_us = self.position_us;
                                let dur_us = self.duration_us.unwrap_or(0);
                                let frac = if dur_us > 0 {
                                    (pos_us as f32 / dur_us as f32).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                let time_str = if dur_us > 0 {
                                    format!(
                                        "{} / {}",
                                        format_timecode(pos_us),
                                        format_timecode(dur_us)
                                    )
                                } else {
                                    format_timecode(pos_us)
                                };
                                div()
                                    .w_full()
                                    .h(px(48.0))
                                    .flex_shrink_0()
                                    .bg(sidebar_bg)
                                    .border_t_1()
                                    .border_color(border_subtle)
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div().w_full().h(px(2.0)).bg(rgba(0xffffff14)).child(
                                            div().h_full().w(gpui::relative(frac)).bg(amber),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .w_full()
                                            .px(px(14.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .id("home-np-toggle")
                                                    .w(px(30.0))
                                                    .h(px(30.0))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(amber)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_xs()
                                                    .text_color(rgb(0x161412))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        let cmd = if playing {
                                                            PlaybackCommand::Pause
                                                        } else {
                                                            PlaybackCommand::Play
                                                        };
                                                        let _ = v.handle.send(cmd);
                                                        cx.notify();
                                                    }))
                                                    .child(if playing {
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(3.0))
                                                            .child(
                                                                div()
                                                                    .w(px(3.0))
                                                                    .h(px(11.0))
                                                                    .rounded(px(1.0))
                                                                    .bg(rgb(0x161412)),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w(px(3.0))
                                                                    .h(px(11.0))
                                                                    .rounded(px(1.0))
                                                                    .bg(rgb(0x161412)),
                                                            )
                                                            .into_any_element()
                                                    } else {
                                                        div()
                                                            .pl(px(1.5))
                                                            .text_sm()
                                                            .text_color(rgb(0x161412))
                                                            .child("▶")
                                                            .into_any_element()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .text_color(text_primary)
                                                            .child(title),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(text_muted)
                                                            .child(time_str),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("home-np-return")
                                                    .flex_shrink_0()
                                                    .px(px(10.0))
                                                    .py(px(4.0))
                                                    .rounded(px(999.0))
                                                    .bg(card_bg)
                                                    .border_1()
                                                    .border_color(border_subtle)
                                                    .text_xs()
                                                    .text_color(text_primary)
                                                    .cursor_pointer()
                                                    .hover(|s| s.border_color(amber))
                                                    .on_click(cx.listener(|v, _, _, cx| {
                                                        v.app_view = AppView::Player;
                                                        cx.notify();
                                                    }))
                                                    .child("↗ Player"),
                                            ),
                                    )
                            }),
                    ),
            );

        if let Some((mx, my, ei)) = self.home.context_menu
            && let Some(entry) = self.home.entries.get(ei).cloned()
        {
            let p1 = entry.path.clone();
            let p2 = entry.path.clone();
            let p3 = entry.path.clone();
            let p4 = entry.path.clone();
            let p5 = entry.path.clone();
            let p6 = entry.path.clone();
            let is_dir = entry.is_dir;

            let anim_t = self
                .home
                .context_menu_opened_at
                .map(|at| (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0))
                .unwrap_or(1.0);
            if anim_t < 1.0 {
                cx.notify();
            }
            let ease = 1.0 - (1.0 - anim_t) * (1.0 - anim_t);
            let menu_left = mx.max(4.0);
            let menu_top = (my - 36.0).max(4.0) - (1.0 - ease) * 6.0;

            let mut menu = div()
                .id("home-ctx-menu")
                .occlude()
                .absolute()
                .left(px(menu_left))
                .top(px(menu_top))
                .w(px(210.0))
                .p(px(6.0))
                .rounded(px(6.0))
                .bg(rgb(0x23201e))
                .border_1()
                .border_color(rgba(0xffffff28))
                .opacity(ease)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            let item = |id: &'static str, label: &'static str| {
                div()
                    .id(id)
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .text_xs()
                    .text_color(rgb(0xf5f2ef))
                    .hover(|s| s.bg(rgba(0xffffff1a)))
                    .cursor_pointer()
                    .child(label)
            };

            menu = menu
                .child(
                    item("home-ctx-open", if is_dir { "Open Folder" } else { "Play" }).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.home.context_menu = None;
                            if is_dir {
                                v.home.navigate(p1.clone());
                            } else {
                                v.open_in_tab(MediaSource::LocalFile(p1.clone()), false);
                                v.app_view = AppView::Player;
                            }
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    item("home-ctx-play-next", "Play Next").on_click(cx.listener(
                        move |v, _, _, cx| {
                            v.home.context_menu = None;
                            if !is_dir {
                                let insert_at = (v.playlist_index + 1).min(v.playlist.len());
                                v.playlist
                                    .insert(insert_at, MediaSource::LocalFile(p2.clone()));
                                v.show_osd("Added to play next");
                            }
                            cx.notify();
                        },
                    )),
                )
                .child(item("home-ctx-queue", "Add to Queue").on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.home.context_menu = None;
                        if !is_dir {
                            v.playlist.push(MediaSource::LocalFile(p3.clone()));
                            v.show_osd("Added to queue");
                        }
                        cx.notify();
                    },
                )))
                .child(item("home-ctx-copy", "Copy Path").on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.home.context_menu = None;
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            p4.to_string_lossy().into_owned(),
                        ));
                        v.show_osd("Path copied");
                        cx.notify();
                    },
                )))
                .child(
                    item("home-ctx-reveal", "Reveal in Files").on_click(cx.listener(
                        move |v, _, _, cx| {
                            v.home.context_menu = None;
                            let target = if is_dir {
                                p5.as_path()
                            } else {
                                p5.parent().unwrap_or(p5.as_path())
                            };
                            #[cfg(target_os = "windows")]
                            let _ = std::process::Command::new("explorer").arg(target).spawn();
                            #[cfg(target_os = "macos")]
                            let _ = std::process::Command::new("open").arg(target).spawn();
                            #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
                            let _ = std::process::Command::new("xdg-open").arg(target).spawn();
                            cx.notify();
                        },
                    )),
                )
                .children(if is_dir {
                    Some(
                        item("home-ctx-play-folder", "Play Folder").on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.home.context_menu = None;
                                let mut files: Vec<PathBuf> =
                                    crate::home_view::scan_dir(&p6, false)
                                        .into_iter()
                                        .filter(|e| !e.is_dir)
                                        .map(|e| e.path)
                                        .collect();
                                files.sort_by(|a, b| {
                                    crate::qol::natural_cmp(
                                        &a.to_string_lossy(),
                                        &b.to_string_lossy(),
                                    )
                                });
                                if let Some(first) = files.first().cloned() {
                                    v.playlist =
                                        files.into_iter().map(MediaSource::LocalFile).collect();
                                    v.playlist_index = 0;
                                    v.open_in_tab(MediaSource::LocalFile(first), false);
                                    v.app_view = AppView::Player;
                                } else {
                                    v.show_osd("No media files in folder");
                                }
                                cx.notify();
                            },
                        )),
                    )
                } else {
                    None
                });

            let p7 = entry.path.clone();
            let is_pinned = self.home.pinned_dirs.iter().any(|p| p == &p7);
            menu = menu.children(if is_dir {
                Some(
                    item(
                        "home-ctx-pin",
                        if is_pinned {
                            "Unpin from Places"
                        } else {
                            "Pin to Places"
                        },
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.home.context_menu = None;
                        v.home.toggle_pin(p7.clone());
                        cx.notify();
                    })),
                )
            } else {
                None
            });

            overlay = overlay.child(menu);
        }

        overlay
    }
}

/// Launches the frameless GPUI window backed by the full `veela` Phases 1–4 stack.
pub fn launch(opts: LaunchOptions) -> Result<()> {
    let caps = vl_platform_linux::detect_capabilities();
    tracing::info!(
        wayland = caps.wayland_session,
        x11 = caps.x11_session,
        drm_render = caps.drm_render_node_present,
        "launching veela GPUI window"
    );
    let registry = ThemeRegistry::with_builtins()?;
    let app = gpui_platform::application();
    app.run(move |cx: &mut App| {
        let saved = load_window_state();
        let w = saved.width.clamp(480.0, 7680.0);
        let h = saved.height.clamp(300.0, 4320.0);
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let window_bounds = if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        };
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            titlebar: Some(TitlebarOptions {
                title: Some("veela".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            app_id: Some("dev.veela.Player".into()),
            is_resizable: true,
            window_min_size: Some(size(px(480.0), px(300.0))),
            ..Default::default()
        };
        let reg = registry.clone();
        let launch_opts = opts.clone();
        cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| PlayerView::new(reg, launch_opts, cx));
            let focus = view.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            view
        })
        .detach();
    });
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedWindowState {
    width: f32,
    height: f32,
    maximized: bool,
}

impl Default for PersistedWindowState {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 720.0,
            maximized: false,
        }
    }
}

fn window_state_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(".config").join("veela").join("window_state.json"))
}

fn load_window_state() -> PersistedWindowState {
    let Some(path) = window_state_path() else {
        return PersistedWindowState::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return PersistedWindowState::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_window_state(state: &PersistedWindowState) {
    let Some(path) = window_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(state) {
        let _ = std::fs::write(path, json);
    }
}

fn compute_next_playlist_index(
    len: usize,
    current: usize,
    delta: isize,
    auto_end: bool,
    repeat_mode: RepeatMode,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if delta >= 0 {
        let next = current + 1;
        if next < len {
            Some(next)
        } else if repeat_mode == RepeatMode::All || !auto_end {
            Some(0)
        } else {
            None
        }
    } else if current > 0 {
        Some(current - 1)
    } else {
        Some(len - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::{PaceDecision, PresentPacer, compute_next_playlist_index};
    use crate::vlc_menus::RepeatMode;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};
    use vl_core::{MasterClock, SeekEpoch};

    #[test]
    fn paused_pacer_never_drains_future_frames_once_epoch_is_shown() {
        let mut pacer = PresentPacer::new();
        let mut pending: Option<(SeekEpoch, i64)> = None;
        let mut queue = VecDeque::from([
            (SeekEpoch(1), 10_000_000),
            (SeekEpoch(1), 10_040_000),
            (SeekEpoch(1), 10_080_000),
        ]);

        let first =
            pacer.poll_paused_frame(SeekEpoch(1), &mut pending, || queue.pop_front(), |f| f.0);
        assert_eq!(first, Some((SeekEpoch(1), 10_000_000)));
        pacer.mark_presented(SeekEpoch(1), 10_000_000);

        // Subsequent paused polls must leave future frames untouched in `video_rx`.
        for _ in 0..10 {
            let next =
                pacer.poll_paused_frame(SeekEpoch(1), &mut pending, || queue.pop_front(), |f| f.0);
            assert_eq!(next, None);
        }
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.front(), Some(&(SeekEpoch(1), 10_040_000)));

        // Paused seek drops only stale epoch-1 frames, shows epoch-2 preview, then stops draining.
        queue.push_back((SeekEpoch(2), 30_000_000));
        queue.push_back((SeekEpoch(2), 30_040_000));
        let seek_preview =
            pacer.poll_paused_frame(SeekEpoch(2), &mut pending, || queue.pop_front(), |f| f.0);
        assert_eq!(seek_preview, Some((SeekEpoch(2), 30_000_000)));
        pacer.mark_presented(SeekEpoch(2), 30_000_000);
        assert_eq!(
            pacer.poll_paused_frame(SeekEpoch(2), &mut pending, || queue.pop_front(), |f| f.0),
            None
        );
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front(), Some(&(SeekEpoch(2), 30_040_000)));
    }

    #[test]
    fn unanchored_audio_times_out_once_then_paces_smoothly() {
        let mut pacer = PresentPacer::new();
        let clock = MasterClock::new();
        clock.reset_for_seek(SeekEpoch(2), 5_000_000);
        clock.set_playing(true);

        let t0 = Instant::now();
        assert!(matches!(
            pacer.evaluate_step(
                SeekEpoch(2),
                5_040_000,
                &clock,
                t0,
                t0 + Duration::from_millis(20),
                true
            ),
            PaceDecision::Wait(_)
        ));
        assert_eq!(
            pacer.evaluate_step(
                SeekEpoch(2),
                5_040_000,
                &clock,
                t0,
                t0 + Duration::from_millis(260),
                true,
            ),
            PaceDecision::Present
        );
        // Next frame (+40 ms) waits smoothly instead of stalling 400 ms per frame.
        let decision = pacer.evaluate_step(
            SeekEpoch(2),
            5_080_000,
            &clock,
            t0 + Duration::from_millis(260),
            t0 + Duration::from_millis(270),
            true,
        );
        assert!(matches!(decision, PaceDecision::Wait(d) if d <= Duration::from_millis(6)));
        assert_eq!(
            pacer.evaluate_step(
                SeekEpoch(2),
                5_080_000,
                &clock,
                t0 + Duration::from_millis(260),
                t0 + Duration::from_millis(305),
                false,
            ),
            PaceDecision::Present
        );
    }

    #[test]
    fn large_av_gap_uses_smooth_wall_fallback_and_relocks() {
        let mut pacer = PresentPacer::new();
        let clock = MasterClock::new();
        clock.reset_for_seek(SeekEpoch(3), 10_000_000);
        clock.anchor_to_pts(SeekEpoch(3), 10_000_000);
        clock.set_playing(true);

        let t0 = Instant::now();
        assert_eq!(
            pacer.evaluate_step(
                SeekEpoch(3),
                15_000_000,
                &clock,
                t0,
                t0 + Duration::from_millis(410),
                true,
            ),
            PaceDecision::Present
        );
        // Subsequent frame at 15.04s is paced smoothly (~40ms later), not dumped unpaced.
        let wait = pacer.evaluate_step(
            SeekEpoch(3),
            15_040_000,
            &clock,
            t0 + Duration::from_millis(410),
            t0 + Duration::from_millis(420),
            true,
        );
        assert!(matches!(wait, PaceDecision::Wait(_)));

        // Once audio converges within 1s, fallback clears and locks back to audio master.
        clock.update_if_current(SeekEpoch(3), 15_040_000);
        assert_eq!(
            pacer.evaluate_step(
                SeekEpoch(3),
                15_040_000,
                &clock,
                t0 + Duration::from_millis(410),
                t0 + Duration::from_millis(420),
                true,
            ),
            PaceDecision::Present
        );
        assert!(pacer.wall_fallback.is_none());
    }

    #[test]
    fn playlist_index_advances_wraps_and_respects_repeat() {
        assert_eq!(
            compute_next_playlist_index(0, 0, 1, false, RepeatMode::Off),
            None
        );
        assert_eq!(
            compute_next_playlist_index(3, 0, 1, false, RepeatMode::Off),
            Some(1)
        );
        assert_eq!(
            compute_next_playlist_index(3, 2, 1, false, RepeatMode::Off),
            Some(0)
        );
        assert_eq!(
            compute_next_playlist_index(3, 2, 1, true, RepeatMode::Off),
            None
        );
        assert_eq!(
            compute_next_playlist_index(3, 2, 1, true, RepeatMode::All),
            Some(0)
        );
        assert_eq!(
            compute_next_playlist_index(3, 0, -1, false, RepeatMode::Off),
            Some(2)
        );
        assert_eq!(
            compute_next_playlist_index(3, 2, -1, false, RepeatMode::Off),
            Some(1)
        );
    }
}
