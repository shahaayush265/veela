use crate::FfmpegConfig;
use crate::hwdec::VaapiDevice;
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use ffmpeg_next::codec::threading;
use ffmpeg_next::color::{Primaries, Range, TransferCharacteristic};
use ffmpeg_next::format::{self, sample};
use ffmpeg_next::media::Type as MediaType;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{ChannelLayout, Packet, Rational, frame};
use rtrb::Producer;
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vl_audio::{AudioControls, AudioFormat};
use vl_core::{
    AudioTrackInfo, ChapterInfo, ColorMetadata, ColorPrimaries, ColorRange, ColorTransfer,
    ContainerInfo, HwAccelKind, MasterClock, MediaEngine, MediaProbeResult, MediaSource, NerdStats,
    PresentationMode, RvError, RvResult, SeekEpoch, SeekMode, SubtitleFormat, SubtitleTrackInfo,
    TrackId, VideoTrackInfo,
};

static FFMPEG_INIT: OnceLock<Result<(), String>> = OnceLock::new();

fn ensure_ffmpeg_init() -> RvResult<()> {
    let res = FFMPEG_INIT.get_or_init(|| {
        ffmpeg_next::init().map_err(|e| format!("ffmpeg init failed: {e}"))?;
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Warning);
        Ok(())
    });
    res.clone().map_err(RvError::InvalidOperation)
}

/// Owned RAII wrapper around a decoded FFmpeg `AVFrame*` passed directly to `libplacebo`.
///
/// Frees the underlying frame via `av_frame_free` on drop with zero CPU pixel conversion.
pub struct RawVideoFrame {
    ptr: *mut ffmpeg_sys_next::AVFrame,
    pub pts_us: i64,
    pub epoch: SeekEpoch,
    pub width: u32,
    pub height: u32,
}

#[allow(unsafe_code)]
unsafe impl Send for RawVideoFrame {}

impl std::fmt::Debug for RawVideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawVideoFrame")
            .field("pts_us", &self.pts_us)
            .field("epoch", &self.epoch)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl RawVideoFrame {
    #[allow(unsafe_code)]
    fn from_video_frame(vf: &frame::Video, pts_us: i64, epoch: SeekEpoch) -> RvResult<Self> {
        let cloned = unsafe { ffmpeg_sys_next::av_frame_clone(vf.as_ptr()) };
        if cloned.is_null() {
            return Err(RvError::InvalidOperation(
                "av_frame_clone returned null".into(),
            ));
        }
        Ok(Self {
            ptr: cloned,
            pts_us,
            epoch,
            width: vf.width(),
            height: vf.height(),
        })
    }

    /// Exposes the raw `const AVFrame*` for `vl-render`'s `pl_map_avframe_ex`.
    pub fn as_raw_ptr(&self) -> *const c_void {
        self.ptr.cast()
    }

    /// Clones this frame handle via `av_frame_clone` (zero pixel copy; increments `AVBufferRef` refcount).
    #[allow(unsafe_code)]
    pub fn try_clone(&self) -> RvResult<Self> {
        if self.ptr.is_null() {
            return Err(RvError::InvalidOperation(
                "cannot clone null RawVideoFrame".into(),
            ));
        }
        let cloned = unsafe { ffmpeg_sys_next::av_frame_clone(self.ptr) };
        if cloned.is_null() {
            return Err(RvError::InvalidOperation(
                "av_frame_clone returned null".into(),
            ));
        }
        Ok(Self {
            ptr: cloned,
            pts_us: self.pts_us,
            epoch: self.epoch,
            width: self.width,
            height: self.height,
        })
    }

    #[cfg(test)]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn from_owned_raw_ptr(
        ptr: *mut ffmpeg_sys_next::AVFrame,
        pts_us: i64,
        epoch: SeekEpoch,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            ptr,
            pts_us,
            epoch,
            width,
            height,
        }
    }
}

impl Drop for RawVideoFrame {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                ffmpeg_sys_next::av_frame_free(&mut self.ptr);
            }
        }
    }
}

struct DemuxPacket {
    packet: Packet,
    epoch: SeekEpoch,
}

enum DemuxControl {
    Wake,
    Stop,
}

/// Incremental embedded subtitle event streamed straight from `vl-demux` (zero full-file scan).
/// Every event carries a monotonic `generation` so stale chunks from a prior file or track can
/// never leak into the active subtitle track.
#[derive(Debug, Clone)]
pub enum LiveSubEvent {
    Init {
        generation: u64,
        codec_private: Vec<u8>,
    },
    Chunk {
        generation: u64,
        data: Vec<u8>,
        timecode_ms: i64,
        duration_ms: i64,
    },
    Clear {
        generation: u64,
    },
}

static LIVE_SUB_GEN: AtomicU64 = AtomicU64::new(1);

const DEFAULT_ASS_STREAM_HEADER: &str = "[Script Info]\n\
ScriptType: v4.00+\n\
PlayResX: 1920\n\
PlayResY: 1080\n\
WrapStyle: 0\n\
ScaledBorderAndShadow: yes\n\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Sans,56,&H00FFFFFF,&H000000FF,&H00121418,&H90000000,0,0,0,0,100,100,0,0,1,3.2,1.6,2,80,80,52,1\n\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

struct SharedState {
    cancel: AtomicBool,
    playing: AtomicBool,
    /// Set true on open/seek so `vl-vdec` emits a preview frame immediately while paused.
    seek_preview_pending: AtomicBool,
    active_epoch: AtomicU64,
    /// Latest unconsumed seek request (overwritten on rapid seeking so seeks are never dropped).
    pending_seek: Mutex<Option<(SeekEpoch, i64)>>,
    /// Read-only exact-seek trim target tagged with its epoch (`-1` means keyframe/no trim).
    /// Never cleared by decode threads so an older epoch can never clobber a newer seek's target.
    exact_seek_target: Mutex<(SeekEpoch, i64)>,
    has_audio: AtomicBool,
    audio_stream_idx: AtomicI64,
    video_stream_idx: AtomicI64,
    subtitle_stream_idx: AtomicI64,
    subtitle_is_ass: AtomicBool,
    subtitle_generation: AtomicU64,
    /// Live audio sync delay offset in microseconds (added to audio frame anchor PTS).
    audio_delay_us: AtomicI64,
    decoded_video_frames: AtomicU64,
    dropped_video_frames: AtomicU64,
    stats_cache: Mutex<NerdStats>,
    /// Condition variable replacing `sleep(8-10 ms)` polling for sub-millisecond play/pause/seek wakeup.
    wake_mu: Mutex<()>,
    wake_cv: Condvar,
}

impl SharedState {
    fn wake_all(&self) {
        if let Ok(_guard) = self.wake_mu.lock() {
            self.wake_cv.notify_all();
        }
    }

    fn wait_timeout(&self, dur: Duration) {
        if let Ok(guard) = self.wake_mu.lock() {
            let _ = self.wake_cv.wait_timeout(guard, dur);
        }
    }
}

struct PipelineThreads {
    ctrl_tx: Sender<DemuxControl>,
    handles: Vec<JoinHandle<()>>,
    shared: Arc<SharedState>,
    sub_headers: Vec<(usize, bool, Rational, Vec<u8>)>,
}

type AudioProducerSlot = Arc<Mutex<Option<Producer<f32>>>>;

impl PipelineThreads {
    fn shutdown(self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.playing.store(false, Ordering::Release);
        self.shared.wake_all();
        let _ = self.ctrl_tx.try_send(DemuxControl::Stop);
        for handle in self.handles {
            let _ = handle.join();
        }
    }
}

/// Production FFmpeg playback engine implementing `vl-core::MediaEngine`.
///
/// Decodes video frames straight to `video_tx` (zero CPU colorspace conversion — handed off
/// directly to `libplacebo`) and resamples audio via `libswresample` into the lock-free `rtrb`
/// ring feeding `vl-audio`.
pub struct FfmpegEngine {
    config: FfmpegConfig,
    clock: Arc<MasterClock>,
    audio_format: AudioFormat,
    audio_controls: Option<Arc<AudioControls>>,
    audio_producer_slot: Option<AudioProducerSlot>,
    video_tx: Sender<RawVideoFrame>,
    live_sub_tx: Option<Sender<LiveSubEvent>>,
    preferred_gpu_vendor: Arc<AtomicU32>,
    pipeline: Option<PipelineThreads>,
    active_probe: Option<MediaProbeResult>,
    last_video_clock_tick: Instant,
    video_fps: f64,
    position_us: i64,
    playing: bool,
    speed: f64,
    volume: f32,
    muted: bool,
    audio_disabled: bool,
}

impl std::fmt::Debug for FfmpegEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegEngine")
            .field("config", &self.config)
            .field("audio_format", &self.audio_format)
            .field("playing", &self.playing)
            .field("position_us", &self.position_us)
            .finish()
    }
}

impl FfmpegEngine {
    /// Creates an engine wired to `clock`, `video_tx`, and optional live OS audio output.
    pub fn new(
        config: FfmpegConfig,
        clock: Arc<MasterClock>,
        video_tx: Sender<RawVideoFrame>,
        audio_format: AudioFormat,
        audio_controls: Option<Arc<AudioControls>>,
        audio_producer: Option<Producer<f32>>,
    ) -> Self {
        Self {
            config,
            clock,
            audio_format,
            audio_controls,
            audio_producer_slot: audio_producer.map(|p| Arc::new(Mutex::new(Some(p)))),
            video_tx,
            live_sub_tx: None,
            preferred_gpu_vendor: Arc::new(AtomicU32::new(0)),
            pipeline: None,
            active_probe: None,
            last_video_clock_tick: Instant::now(),
            video_fps: 24.0,
            position_us: 0,
            playing: false,
            speed: 1.0,
            volume: 1.0,
            muted: false,
            audio_disabled: false,
        }
    }

    /// Attaches a bounded channel receiving live demuxed embedded subtitle chunks.
    pub fn set_live_sub_sender(&mut self, tx: Sender<LiveSubEvent>) {
        self.live_sub_tx = Some(tx);
    }

    /// Shares the Vulkan presenter's PCI vendor ID so VA-API binds to the matching GPU node.
    pub fn set_preferred_gpu_vendor(&mut self, vendor: Arc<AtomicU32>) {
        self.preferred_gpu_vendor = vendor;
    }

    /// Probes a local file or URI without starting playback threads.
    pub fn probe_source(source: &MediaSource) -> RvResult<MediaProbeResult> {
        ensure_ffmpeg_init()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let ictx = open_input_ctx(source, move || cancel.load(Ordering::Acquire))?;
        Ok(build_probe_result(source, &ictx))
    }

    /// Extracts an embedded text/ASS/SSA/SRT/WebVTT subtitle stream from a container into ASS text
    /// so `libass` can render it with full styling, seeking, delay, and native-DPI scaling.
    pub fn extract_embedded_subtitle_ass(source: &MediaSource, track: TrackId) -> RvResult<String> {
        ensure_ffmpeg_init()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut ictx = open_input_ctx(source, move || cancel.load(Ordering::Acquire))?;
        let target_idx = track.0 as usize;
        let stream = ictx.stream(target_idx).ok_or_else(|| RvError::OpenFailed {
            source_desc: source.to_string(),
            detail: format!("subtitle stream #{target_idx} not found"),
        })?;
        let params = stream.parameters();
        let tb = stream.time_base();
        let codec_id = params.id();
        let mut ass = String::from(
            "[Script Info]\n\
             ScriptType: v4.00+\n\
             PlayResX: 1920\n\
             PlayResY: 1080\n\
             WrapStyle: 0\n\
             ScaledBorderAndShadow: yes\n\n\
             [V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
             Style: Default,Sans,56,&H00FFFFFF,&H000000FF,&H00121418,&H90000000,0,0,0,0,100,100,0,0,1,3.2,1.6,2,80,80,52,1\n\n\
             [Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        );

        let is_ass = matches!(
            codec_id,
            ffmpeg_next::codec::Id::ASS | ffmpeg_next::codec::Id::SSA
        );
        // If the stream already carries an ASS header in extradata, preserve all styles verbatim!
        #[allow(unsafe_code)]
        if is_ass {
            let p_ptr = unsafe { params.as_ptr() };
            if !p_ptr.is_null() {
                let extra = unsafe { (*p_ptr).extradata };
                let extra_sz = unsafe { (*p_ptr).extradata_size };
                if !extra.is_null() && extra_sz > 0 {
                    let bytes = unsafe { std::slice::from_raw_parts(extra, extra_sz as usize) };
                    let header = String::from_utf8_lossy(bytes);
                    if header.contains("[Script Info]") {
                        ass = header.into_owned();
                        if !ass.contains("[Events]") {
                            ass.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
                        } else if !ass.ends_with('\n') {
                            ass.push('\n');
                        }
                    }
                }
            }
        }

        let mut pkt = Packet::empty();
        let mut count = 0usize;
        while pkt.read(&mut ictx).is_ok() && count < 20_000 {
            if pkt.stream() != target_idx {
                continue;
            }
            let Some(data) = pkt.data() else {
                continue;
            };
            let start_us = rescale_to_us(pkt.pts().unwrap_or(0), tb);
            let dur_us = rescale_to_us(pkt.duration(), tb).max(2_000_000);
            let end_us = start_us.saturating_add(dur_us);
            let text = String::from_utf8_lossy(data);
            let trimmed = text.trim_matches('\0').trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_ass {
                // Matroska ASS packet format: ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text
                let parts: Vec<&str> = trimmed.splitn(9, ',').collect();
                if parts.len() == 9 {
                    ass.push_str(&format!(
                        "Dialogue: {},{},{},{},{},{},{},{},{},{}\n",
                        parts[1],
                        format_ass_ts(start_us),
                        format_ass_ts(end_us),
                        parts[2],
                        parts[3],
                        parts[4],
                        parts[5],
                        parts[6],
                        parts[7],
                        parts[8],
                    ));
                    count += 1;
                }
            } else {
                let clean = vl_subtitle::convert_srt_inline_to_ass(trimmed);
                ass.push_str(&format!(
                    "Dialogue: 0,{},{},Default,,0,0,0,,{clean}\n",
                    format_ass_ts(start_us),
                    format_ass_ts(end_us)
                ));
                count += 1;
            }
        }
        Ok(ass)
    }

    fn stop_pipeline(&mut self) {
        if let Some(pipe) = self.pipeline.take() {
            pipe.shutdown();
        }
        if let Some(ctrl) = &self.audio_controls {
            ctrl.set_playing(false);
        }
        self.playing = false;
    }

    fn open_with_tracks(
        &mut self,
        source: &MediaSource,
        preferred_video: Option<TrackId>,
        preferred_audio: Option<TrackId>,
    ) -> RvResult<MediaProbeResult> {
        ensure_ffmpeg_init()?;
        self.stop_pipeline();

        let initial_epoch = self.clock.epoch().0;
        let shared = Arc::new(SharedState {
            cancel: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            seek_preview_pending: AtomicBool::new(true),
            active_epoch: AtomicU64::new(initial_epoch),
            pending_seek: Mutex::new(None),
            exact_seek_target: Mutex::new((SeekEpoch(initial_epoch), -1)),
            has_audio: AtomicBool::new(false),
            audio_stream_idx: AtomicI64::new(-1),
            video_stream_idx: AtomicI64::new(-1),
            subtitle_stream_idx: AtomicI64::new(-1),
            subtitle_is_ass: AtomicBool::new(false),
            subtitle_generation: AtomicU64::new(LIVE_SUB_GEN.fetch_add(1, Ordering::Relaxed)),
            audio_delay_us: AtomicI64::new(0),
            decoded_video_frames: AtomicU64::new(0),
            dropped_video_frames: AtomicU64::new(0),
            stats_cache: Mutex::new(NerdStats::default()),
            wake_mu: Mutex::new(()),
            wake_cv: Condvar::new(),
        });

        let shared_io = Arc::clone(&shared);
        let ictx = open_input_ctx(source, move || shared_io.cancel.load(Ordering::Acquire))?;
        let probe = build_probe_result(source, &ictx);
        let (video_idx, audio_idx) =
            select_primary_tracks(&ictx, &probe, preferred_video, preferred_audio);

        let selected_video_info = video_idx
            .and_then(|idx| probe.video_tracks.iter().find(|t| t.id.0 as usize == idx))
            .or_else(|| probe.video_tracks.first());
        let selected_audio_info = audio_idx
            .and_then(|idx| probe.audio_tracks.iter().find(|t| t.id.0 as usize == idx))
            .or_else(|| probe.audio_tracks.first());
        if let Some(v) = selected_video_info {
            self.video_fps = if v.fps_den > 0 && v.fps_num > 0 {
                (f64::from(v.fps_num) / f64::from(v.fps_den)).clamp(1.0, 240.0)
            } else {
                24.0
            };
        }

        let mut video_params = None;
        let mut video_tb = Rational::new(1, 1_000_000);
        if let Some(idx) = video_idx {
            let stream = ictx.stream(idx).ok_or_else(|| RvError::OpenFailed {
                source_desc: source.to_string(),
                detail: "missing video stream".into(),
            })?;
            video_params = Some(stream.parameters());
            video_tb = stream.time_base();
            shared.video_stream_idx.store(idx as i64, Ordering::Release);
        }

        let mut audio_params = None;
        let mut audio_tb = Rational::new(1, 1_000_000);
        if let Some(idx) = audio_idx {
            let stream = ictx.stream(idx).ok_or_else(|| RvError::OpenFailed {
                source_desc: source.to_string(),
                detail: "missing audio stream".into(),
            })?;
            audio_params = Some(stream.parameters());
            audio_tb = stream.time_base();
            shared.audio_stream_idx.store(idx as i64, Ordering::Release);
        }

        // Collect embedded subtitle stream headers for instant zero-scan live demuxing.
        let mut sub_headers: Vec<(usize, bool, Rational, Vec<u8>)> = Vec::new();
        for stream in ictx.streams() {
            let params = stream.parameters();
            if params.medium() != MediaType::Subtitle {
                continue;
            }
            let is_ass = matches!(
                params.id(),
                ffmpeg_next::codec::Id::ASS | ffmpeg_next::codec::Id::SSA
            );
            let mut private = Vec::new();
            #[allow(unsafe_code)]
            if is_ass {
                let p_ptr = unsafe { params.as_ptr() };
                if !p_ptr.is_null() {
                    let extra = unsafe { (*p_ptr).extradata };
                    let extra_sz = unsafe { (*p_ptr).extradata_size };
                    if !extra.is_null() && extra_sz > 0 {
                        private = unsafe { std::slice::from_raw_parts(extra, extra_sz as usize) }
                            .to_vec();
                    }
                }
            }
            if private.is_empty() {
                private = DEFAULT_ASS_STREAM_HEADER.as_bytes().to_vec();
            }
            sub_headers.push((stream.index(), is_ass, stream.time_base(), private));
        }

        // Probe VA-API only on the DRM render node matching libplacebo's GPU vendor.
        let vaapi_dev = if self.config.hw_accel != HwAccelKind::Software && video_idx.is_some() {
            let vendor = self.preferred_gpu_vendor.load(Ordering::Acquire);
            let dev = VaapiDevice::try_open(vendor);
            if let Some(ref d) = dev {
                tracing::info!(render_node = %d.render_node(), vendor = format_args!("0x{vendor:04x}"), "VA-API hardware decode enabled");
            }
            dev
        } else {
            None
        };
        let hw_active = vaapi_dev.is_some();

        if let Ok(mut st) = shared.stats_cache.lock() {
            st.video_codec = selected_video_info
                .map(|t| t.codec.clone())
                .unwrap_or_default();
            st.audio_codec = selected_audio_info
                .map(|t| t.codec.clone())
                .unwrap_or_default();
            st.resolution = selected_video_info
                .map(|t| (t.width, t.height))
                .unwrap_or((0, 0));
            st.fps = self.video_fps as f32;
            st.hw_accel = if hw_active {
                HwAccelKind::Vaapi
            } else {
                HwAccelKind::Software
            };
            st.zero_copy_active = hw_active;
            st.presenter_mode = PresentationMode::NativeSubsurface;
            st.hdr_active = selected_video_info.is_some_and(|t| t.color.is_hdr());
            st.bitrate_bps = probe.container.bitrate_bps.unwrap_or(0);
        }

        let (ctrl_tx, ctrl_rx) = bounded::<DemuxControl>(32);
        let (vpkt_tx, vpkt_rx) = bounded::<DemuxPacket>(128);
        let (apkt_tx, apkt_rx) = bounded::<DemuxPacket>(256);

        let mut handles = Vec::new();

        // 1. Demux thread.
        let shared_demux = Arc::clone(&shared);
        let sub_tx_demux = self.live_sub_tx.clone();
        let sub_tbs: Vec<(usize, Rational)> =
            sub_headers.iter().map(|(i, _, tb, _)| (*i, *tb)).collect();
        let demux_handle = thread::Builder::new()
            .name("vl-demux".into())
            .spawn(move || {
                run_demux_loop(
                    ictx,
                    ctrl_rx,
                    vpkt_tx,
                    apkt_tx,
                    sub_tx_demux,
                    sub_tbs,
                    shared_demux,
                );
            })
            .map_err(|e| RvError::InvalidOperation(format!("failed to spawn vl-demux: {e}")))?;
        handles.push(demux_handle);

        // 2. Video decode thread.
        if let Some(params) = video_params {
            let shared_vid = Arc::clone(&shared);
            let vtx = self.video_tx.clone();
            let vhandle = thread::Builder::new()
                .name("vl-vdec".into())
                .spawn(move || {
                    run_video_decode_loop(params, video_tb, vpkt_rx, vtx, vaapi_dev, shared_vid);
                })
                .map_err(|e| RvError::InvalidOperation(format!("failed to spawn vl-vdec: {e}")))?;
            handles.push(vhandle);
        }

        let mut apkt_rx_opt = Some(apkt_rx);
        // 3. Audio decode + libswresample thread (borrows Producer<f32> cleanly and returns it on exit).
        if let (Some(params), Some(slot), Some(audio_ctrl)) = (
            audio_params,
            self.audio_producer_slot.as_ref(),
            self.audio_controls.as_ref(),
        ) {
            audio_ctrl.reset_anchor(initial_epoch, 0);
            if let Some(producer) = slot.lock().ok().and_then(|mut g| g.take())
                && let Some(apkt_rx) = apkt_rx_opt.take()
            {
                let slot_return = Arc::clone(slot);
                let ctrl_audio = Arc::clone(audio_ctrl);
                let clock_audio = Arc::clone(&self.clock);
                let shared_audio = Arc::clone(&shared);
                let fmt = self.audio_format;
                let ahandle = thread::Builder::new()
                    .name("vl-adec".into())
                    .spawn(move || {
                        let returned = run_audio_decode_loop(
                            params,
                            audio_tb,
                            fmt,
                            apkt_rx,
                            producer,
                            ctrl_audio,
                            clock_audio,
                            shared_audio,
                        );
                        if let Ok(mut guard) = slot_return.lock() {
                            *guard = Some(returned);
                        }
                    })
                    .map_err(|e| {
                        RvError::InvalidOperation(format!("failed to spawn vl-adec: {e}"))
                    })?;
                handles.push(ahandle);
                shared.has_audio.store(true, Ordering::Release);
            }
        }
        drop(apkt_rx_opt);

        self.active_probe = Some(probe.clone());
        self.position_us = 0;
        self.last_video_clock_tick = Instant::now();
        self.pipeline = Some(PipelineThreads {
            ctrl_tx,
            handles,
            shared,
            sub_headers,
        });
        Ok(probe)
    }
}

impl Drop for FfmpegEngine {
    fn drop(&mut self) {
        self.stop_pipeline();
    }
}

impl MediaEngine for FfmpegEngine {
    fn name(&self) -> &'static str {
        "ffmpeg-libav-8"
    }

    fn open(&mut self, source: &MediaSource) -> RvResult<MediaProbeResult> {
        self.open_with_tracks(source, None, None)
    }

    fn play(&mut self) -> RvResult<()> {
        self.playing = true;
        self.last_video_clock_tick = Instant::now();
        if let Some(pipe) = &self.pipeline {
            pipe.shared.playing.store(true, Ordering::Release);
            pipe.shared.wake_all();
        }
        if let Some(ctrl) = &self.audio_controls {
            ctrl.set_playing(true);
            ctrl.set_volume(self.volume);
            ctrl.set_muted(self.muted || self.audio_disabled);
        }
        Ok(())
    }

    fn pause(&mut self) -> RvResult<()> {
        let _ = self.poll_position_us();
        self.playing = false;
        if let Some(pipe) = &self.pipeline {
            pipe.shared.playing.store(false, Ordering::Release);
            pipe.shared.wake_all();
        }
        if let Some(ctrl) = &self.audio_controls {
            ctrl.set_playing(false);
        }
        Ok(())
    }

    fn stop(&mut self) -> RvResult<()> {
        self.stop_pipeline();
        self.position_us = 0;
        Ok(())
    }

    fn seek(&mut self, epoch: SeekEpoch, target_us: i64, mode: SeekMode) -> RvResult<i64> {
        let clamped = target_us.max(0);
        if let Some(pipe) = &self.pipeline {
            let exact_target = if mode == SeekMode::Exact { clamped } else { -1 };
            // Publish BOTH the demux target and epoch-tagged trim target BEFORE advancing
            // active_epoch so neither vl-demux nor decode threads can ever observe a mismatched epoch.
            if let Ok(mut pending) = pipe.shared.pending_seek.lock() {
                *pending = Some((epoch, clamped));
            }
            if let Ok(mut trim) = pipe.shared.exact_seek_target.lock() {
                *trim = (epoch, exact_target);
            }
            pipe.shared
                .seek_preview_pending
                .store(true, Ordering::Release);
            pipe.shared.active_epoch.store(epoch.0, Ordering::Release);
            pipe.shared.wake_all();
            let _ = pipe.ctrl_tx.try_send(DemuxControl::Wake);
        }
        self.clock.reset_for_seek(epoch, clamped);
        if let Some(ctrl) = &self.audio_controls {
            ctrl.reset_anchor(epoch.0, clamped);
        }
        self.position_us = clamped;
        self.last_video_clock_tick = Instant::now();
        Ok(clamped)
    }

    fn step_frame(&mut self, epoch: SeekEpoch, forward: bool) -> RvResult<i64> {
        self.pause()?;
        let frame_us = (1_000_000.0 / self.video_fps.max(1.0)).round() as i64;
        let delta = if forward { frame_us } else { -frame_us };
        let target = self.position_us.saturating_add(delta).max(0);
        self.seek(epoch, target, SeekMode::Exact)
    }

    fn poll_position_us(&mut self) -> Option<i64> {
        if !self.playing {
            return None;
        }
        let has_audio = self
            .pipeline
            .as_ref()
            .is_some_and(|p| p.shared.has_audio.load(Ordering::Acquire));
        if has_audio && self.audio_controls.is_some() {
            let (_epoch, pts) = self.clock.snapshot();
            self.position_us = pts;
            self.last_video_clock_tick = Instant::now();
            return Some(pts);
        }
        // Video-only or headless fallback clock.
        let now = Instant::now();
        let dt_us = now.duration_since(self.last_video_clock_tick).as_micros() as f64;
        self.last_video_clock_tick = now;
        self.position_us = self
            .position_us
            .saturating_add((dt_us * self.speed).round() as i64);
        let ep = self.clock.epoch();
        if !self.clock.is_anchored(ep) {
            let _ = self.clock.anchor_to_pts(ep, self.position_us);
        } else {
            let _ = self.clock.update_if_current(ep, self.position_us);
        }
        Some(self.position_us)
    }

    fn set_audio_track(&mut self, track: Option<TrackId>) -> RvResult<()> {
        let Some(src) = self.active_probe.as_ref().map(|p| p.source.clone()) else {
            return Ok(());
        };
        let Some(track_id) = track else {
            self.audio_disabled = true;
            if let Some(ctrl) = &self.audio_controls {
                ctrl.set_muted(true);
            }
            return Ok(());
        };
        self.audio_disabled = false;
        let saved_video = self.pipeline.as_ref().and_then(|p| {
            let idx = p.shared.video_stream_idx.load(Ordering::Acquire);
            (idx >= 0).then_some(TrackId(idx as u32))
        });
        let saved_sub = self.pipeline.as_ref().and_then(|p| {
            let idx = p.shared.subtitle_stream_idx.load(Ordering::Acquire);
            (idx >= 0).then_some((
                idx,
                p.shared.subtitle_is_ass.load(Ordering::Acquire),
                p.shared.subtitle_generation.load(Ordering::Acquire),
            ))
        });
        let saved_delay_us = self
            .pipeline
            .as_ref()
            .map(|p| p.shared.audio_delay_us.load(Ordering::Acquire))
            .unwrap_or(0);
        let resume_pos = if self
            .pipeline
            .as_ref()
            .is_some_and(|p| p.shared.has_audio.load(Ordering::Acquire))
        {
            self.clock.snapshot().1
        } else {
            self.position_us
        };
        let was_playing = self.playing;
        let saved_muted = self.muted;
        let saved_vol = self.volume;
        let saved_speed = self.speed;
        let active_epoch = self.clock.epoch();
        self.open_with_tracks(&src, saved_video, Some(track_id))?;
        if let Some(p) = &self.pipeline {
            p.shared
                .audio_delay_us
                .store(saved_delay_us, Ordering::Release);
            if let Some((sub_idx, is_ass, sub_gen)) = saved_sub {
                p.shared.subtitle_is_ass.store(is_ass, Ordering::Release);
                p.shared
                    .subtitle_generation
                    .store(sub_gen, Ordering::Release);
                p.shared
                    .subtitle_stream_idx
                    .store(sub_idx, Ordering::Release);
            }
        }
        self.set_volume(saved_vol, saved_muted)?;
        self.set_speed(saved_speed)?;
        if resume_pos > 0 {
            self.seek(active_epoch, resume_pos, SeekMode::Exact)?;
        }
        if was_playing {
            self.play()?;
        }
        Ok(())
    }

    fn set_video_track(&mut self, track: Option<TrackId>) -> RvResult<()> {
        let Some(src) = self.active_probe.as_ref().map(|p| p.source.clone()) else {
            return Ok(());
        };
        let saved_audio = self.pipeline.as_ref().and_then(|p| {
            let idx = p.shared.audio_stream_idx.load(Ordering::Acquire);
            (idx >= 0).then_some(TrackId(idx as u32))
        });
        let saved_sub = self.pipeline.as_ref().and_then(|p| {
            let idx = p.shared.subtitle_stream_idx.load(Ordering::Acquire);
            (idx >= 0).then_some((
                idx,
                p.shared.subtitle_is_ass.load(Ordering::Acquire),
                p.shared.subtitle_generation.load(Ordering::Acquire),
            ))
        });
        let saved_delay_us = self
            .pipeline
            .as_ref()
            .map(|p| p.shared.audio_delay_us.load(Ordering::Acquire))
            .unwrap_or(0);
        let resume_pos = if self
            .pipeline
            .as_ref()
            .is_some_and(|p| p.shared.has_audio.load(Ordering::Acquire))
        {
            self.clock.snapshot().1
        } else {
            self.position_us
        };
        let was_playing = self.playing;
        let saved_muted = self.muted;
        let saved_vol = self.volume;
        let saved_speed = self.speed;
        let active_epoch = self.clock.epoch();
        self.open_with_tracks(&src, track, saved_audio)?;
        if let Some(p) = &self.pipeline {
            p.shared
                .audio_delay_us
                .store(saved_delay_us, Ordering::Release);
            if let Some((sub_idx, is_ass, sub_gen)) = saved_sub {
                p.shared.subtitle_is_ass.store(is_ass, Ordering::Release);
                p.shared
                    .subtitle_generation
                    .store(sub_gen, Ordering::Release);
                p.shared
                    .subtitle_stream_idx
                    .store(sub_idx, Ordering::Release);
            }
        }
        self.set_volume(saved_vol, saved_muted)?;
        self.set_speed(saved_speed)?;
        if resume_pos > 0 {
            self.seek(active_epoch, resume_pos, SeekMode::Exact)?;
        }
        if was_playing {
            self.play()?;
        }
        Ok(())
    }

    fn set_audio_delay_ms(&mut self, delay_ms: i32) -> RvResult<()> {
        let delta_us = i64::from(delay_ms) * 1_000;
        if let Some(pipe) = &self.pipeline {
            let prev = pipe.shared.audio_delay_us.swap(delta_us, Ordering::AcqRel);
            if self.clock.is_anchored(self.clock.epoch())
                && let Some(ctrl) = &self.audio_controls
            {
                ctrl.shift_anchor_us(delta_us - prev);
            }
        }
        Ok(())
    }

    fn set_subtitle_track(&mut self, track: Option<TrackId>, _secondary: bool) -> RvResult<()> {
        let Some(pipe) = &self.pipeline else {
            return Ok(());
        };
        let Some(tx) = &self.live_sub_tx else {
            return Ok(());
        };
        match track {
            None => {
                let generation = LIVE_SUB_GEN.fetch_add(1, Ordering::Relaxed);
                pipe.shared.subtitle_stream_idx.store(-1, Ordering::Release);
                pipe.shared
                    .subtitle_generation
                    .store(generation, Ordering::Release);
                let _ = tx.send_timeout(
                    LiveSubEvent::Clear { generation },
                    Duration::from_millis(50),
                );
            }
            Some(tid) => {
                let idx = tid.0 as usize;
                let Some((_, is_ass, _, private)) =
                    pipe.sub_headers.iter().find(|(i, ..)| *i == idx)
                else {
                    return Ok(());
                };
                let generation = LIVE_SUB_GEN.fetch_add(1, Ordering::Relaxed);
                pipe.shared
                    .subtitle_is_ass
                    .store(*is_ass, Ordering::Release);
                pipe.shared
                    .subtitle_generation
                    .store(generation, Ordering::Release);
                pipe.shared
                    .subtitle_stream_idx
                    .store(idx as i64, Ordering::Release);
                let _ = tx.send_timeout(
                    LiveSubEvent::Init {
                        generation,
                        codec_private: private.clone(),
                    },
                    Duration::from_millis(50),
                );
                pipe.shared.wake_all();
            }
        }
        Ok(())
    }

    fn set_speed(&mut self, speed: f64) -> RvResult<()> {
        let clamped = if speed.is_finite() {
            speed.clamp(0.1, 16.0)
        } else {
            1.0
        };
        self.speed = clamped;
        if let Some(ctrl) = &self.audio_controls {
            ctrl.reanchor_for_speed(&self.clock, clamped);
        } else {
            self.clock.set_speed(clamped);
        }
        Ok(())
    }

    fn set_volume(&mut self, volume: f32, muted: bool) -> RvResult<()> {
        self.volume = volume.clamp(0.0, 2.0);
        self.muted = muted;
        if let Some(ctrl) = &self.audio_controls {
            ctrl.set_volume(self.volume);
            ctrl.set_muted(self.muted || self.audio_disabled);
        }
        Ok(())
    }

    fn stats(&self) -> NerdStats {
        if let Some(pipe) = &self.pipeline
            && let Ok(mut st) = pipe.shared.stats_cache.lock()
        {
            st.dropped_frames = pipe.shared.dropped_video_frames.load(Ordering::Relaxed);
            return st.clone();
        }
        NerdStats::default()
    }

    fn owns_clock(&self) -> bool {
        true
    }
}

fn program_stream_indexes(ictx: &format::context::Input) -> Vec<Vec<usize>> {
    #[allow(unsafe_code)]
    unsafe {
        let ctx = ictx.as_ptr();
        if ctx.is_null() || (*ctx).programs.is_null() || (*ctx).nb_programs == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity((*ctx).nb_programs as usize);
        for pi in 0..(*ctx).nb_programs as usize {
            let prog = *(*ctx).programs.add(pi);
            if prog.is_null() || (*prog).stream_index.is_null() || (*prog).nb_stream_indexes == 0 {
                continue;
            }
            let streams = std::slice::from_raw_parts(
                (*prog).stream_index,
                (*prog).nb_stream_indexes as usize,
            );
            out.push(streams.iter().map(|&i| i as usize).collect());
        }
        out
    }
}

/// Selects a coherent video/audio pair, keeping HLS/DASH variants and multi-program
/// TS streams on the same program instead of mixing streams from different variants.
fn select_primary_tracks(
    ictx: &format::context::Input,
    probe: &MediaProbeResult,
    preferred_video: Option<TrackId>,
    preferred_audio: Option<TrackId>,
) -> (Option<usize>, Option<usize>) {
    let is_video = |idx: usize| {
        ictx.stream(idx)
            .is_some_and(|s| s.parameters().medium() == MediaType::Video)
    };
    let is_audio = |idx: usize| {
        ictx.stream(idx)
            .is_some_and(|s| s.parameters().medium() == MediaType::Audio)
    };
    let video_score = |idx: usize| -> (u64, u32) {
        probe
            .video_tracks
            .iter()
            .find(|t| t.id.0 as usize == idx)
            .map(|t| {
                let pixels = u64::from(t.width) * u64::from(t.height);
                let fps = t.fps_num.checked_div(t.fps_den).unwrap_or(0);
                (pixels, fps)
            })
            .unwrap_or((0, 0))
    };
    let best_in = |members: &[usize], pred: &dyn Fn(usize) -> bool| -> Option<usize> {
        members.iter().copied().find(|&i| pred(i))
    };

    let pref_video = preferred_video
        .map(|t| t.0 as usize)
        .filter(|&i| is_video(i));
    let pref_audio = preferred_audio
        .map(|t| t.0 as usize)
        .filter(|&i| is_audio(i));

    let programs = program_stream_indexes(ictx);
    if programs.is_empty() {
        let video = pref_video.or_else(|| ictx.streams().best(MediaType::Video).map(|s| s.index()));
        let audio = pref_audio.or_else(|| ictx.streams().best(MediaType::Audio).map(|s| s.index()));
        return (video, audio);
    }

    if let Some(pv) = pref_video {
        let partner_audio = programs
            .iter()
            .find(|m| m.contains(&pv))
            .and_then(|m| best_in(m, &is_audio))
            .or_else(|| ictx.streams().best(MediaType::Audio).map(|s| s.index()));
        return (Some(pv), pref_audio.or(partner_audio));
    }
    if let Some(pa) = pref_audio {
        let partner_video = programs
            .iter()
            .find(|m| m.contains(&pa))
            .and_then(|m| best_in(m, &is_video))
            .or_else(|| ictx.streams().best(MediaType::Video).map(|s| s.index()));
        return (partner_video, Some(pa));
    }

    let mut chosen: Option<(u64, usize, Option<usize>)> = None;
    for members in &programs {
        let Some(vi) = best_in(members, &is_video) else {
            continue;
        };
        let ai = best_in(members, &is_audio);
        let (pixels, fps) = video_score(vi);
        let mut score = pixels.saturating_mul(1000).saturating_add(u64::from(fps));
        if ai.is_some() {
            score = score.saturating_add(1);
        }
        if chosen.as_ref().is_none_or(|(best, _, _)| score > *best) {
            chosen = Some((score, vi, ai));
        }
    }
    if let Some((_, vi, ai)) = chosen {
        return (Some(vi), ai);
    }
    let fallback_video = ictx.streams().best(MediaType::Video).map(|s| s.index());
    let fallback_audio = ictx.streams().best(MediaType::Audio).map(|s| s.index());
    (fallback_video, fallback_audio)
}

fn open_input_ctx<F>(source: &MediaSource, interrupt: F) -> RvResult<format::context::Input>
where
    F: FnMut() -> bool + Send + 'static,
{
    let res = match source {
        MediaSource::LocalFile(path) => format::input_with_interrupt(path, interrupt),
        MediaSource::NetworkUrl(url) => {
            let mut opts = ffmpeg_next::Dictionary::new();
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                opts.set("reconnect", "1");
                opts.set("reconnect_streamed", "1");
                opts.set("reconnect_delay_max", "5");
                opts.set("rw_timeout", "5000000");
            } else if lower.starts_with("rtsp://") {
                opts.set("rtsp_transport", "tcp");
                opts.set("stimeout", "5000000");
            }
            format::input_with_interrupt_and_dictionary(Path::new(url), interrupt, opts)
        }
        MediaSource::ArchiveEntry {
            archive_path,
            inner_path,
        } => {
            let reader =
                vl_archive::ArchiveSliceReader::open(archive_path, inner_path).map_err(|e| {
                    RvError::OpenFailed {
                        source_desc: source.to_string(),
                        detail: e.to_string(),
                    }
                })?;
            let stream_io = format::context::StreamIo::from_read_seek(reader).map_err(|e| {
                RvError::OpenFailed {
                    source_desc: source.to_string(),
                    detail: e.to_string(),
                }
            })?;
            format::input_from_stream_with_interrupt(stream_io, Some(inner_path), None, interrupt)
        }
    };
    res.map_err(|e| RvError::OpenFailed {
        source_desc: source.to_string(),
        detail: e.to_string(),
    })
}

fn build_probe_result(source: &MediaSource, ictx: &format::context::Input) -> MediaProbeResult {
    let fmt = ictx.format();
    let duration_us = if ictx.duration() > 0 {
        Some(ictx.duration())
    } else {
        None
    };
    let bitrate_bps = if ictx.bit_rate() > 0 {
        Some(ictx.bit_rate() as u64)
    } else {
        None
    };
    let title = ictx.metadata().get("title").map(ToOwned::to_owned);

    let mut video_tracks = Vec::new();
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();

    for stream in ictx.streams() {
        let params = stream.parameters();
        let meta = stream.metadata();
        let language = meta.get("language").map(ToOwned::to_owned);
        let st_title = meta.get("title").map(ToOwned::to_owned);
        let id = TrackId(stream.index() as u32);
        let codec_name = params.id().name().to_string();

        match params.medium() {
            MediaType::Video => {
                let dec = ffmpeg_next::codec::context::Context::from_parameters(params)
                    .ok()
                    .and_then(|c| c.decoder().video().ok());
                let (width, height, color) = if let Some(d) = dec {
                    (
                        d.width(),
                        d.height(),
                        ColorMetadata {
                            primaries: map_primaries(d.color_primaries()),
                            transfer: map_transfer(d.color_transfer_characteristic()),
                            range: map_range(d.color_range()),
                            bit_depth: 8,
                            max_cll_nits: None,
                            max_fall_nits: None,
                        },
                    )
                } else {
                    (0, 0, ColorMetadata::default())
                };
                let avg = stream.avg_frame_rate();
                video_tracks.push(VideoTrackInfo {
                    id,
                    codec: codec_name,
                    width,
                    height,
                    fps_num: avg.numerator().max(0) as u32,
                    fps_den: avg.denominator().max(1) as u32,
                    color,
                    language,
                    title: st_title,
                    default: video_tracks.is_empty(),
                });
            }
            MediaType::Audio => {
                let dec = ffmpeg_next::codec::context::Context::from_parameters(params)
                    .ok()
                    .and_then(|c| c.decoder().audio().ok());
                let (rate, channels) = if let Some(d) = dec {
                    (d.rate(), d.channels())
                } else {
                    (48_000, 2)
                };
                audio_tracks.push(AudioTrackInfo {
                    id,
                    codec: codec_name,
                    sample_rate_hz: rate,
                    channels,
                    channel_layout: format!("{channels}ch"),
                    language,
                    title: st_title,
                    default: false,
                });
            }
            MediaType::Subtitle => {
                subtitle_tracks.push(SubtitleTrackInfo {
                    id,
                    format: map_subtitle_codec(params.id()),
                    language,
                    title: st_title,
                    forced: false,
                    default: false,
                    external_path: None,
                });
            }
            _ => {}
        }
    }

    let chapters = ictx
        .chapters()
        .map(|ch| {
            let tb = ch.time_base();
            let scale = |v: i64| rescale_to_us(v, tb);
            ChapterInfo {
                index: ch.id() as u32,
                title: ch.metadata().get("title").unwrap_or("Chapter").to_string(),
                start_us: scale(ch.start()),
                end_us: scale(ch.end()),
            }
        })
        .collect();

    MediaProbeResult {
        source: source.clone(),
        container: ContainerInfo {
            format_name: fmt.name().to_string(),
            title,
            duration_us,
            bitrate_bps,
            seekable: true,
        },
        video_tracks,
        audio_tracks,
        subtitle_tracks,
        chapters,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_demux_loop(
    mut ictx: format::context::Input,
    ctrl_rx: Receiver<DemuxControl>,
    vpkt_tx: Sender<DemuxPacket>,
    apkt_tx: Sender<DemuxPacket>,
    sub_tx: Option<Sender<LiveSubEvent>>,
    sub_tbs: Vec<(usize, Rational)>,
    shared: Arc<SharedState>,
) {
    let v_idx = shared.video_stream_idx.load(Ordering::Acquire);
    let a_idx = shared.audio_stream_idx.load(Ordering::Acquire);
    let mut eof = false;
    let mut consecutive_read_errors = 0_u32;
    let mut audio_alive = a_idx >= 0;
    let mut video_alive = v_idx >= 0;
    // Track the epoch matching the demuxer's *actual* file cursor so old-position packets
    // can never be stamped with a newer seek epoch before `ictx.seek(...)` completes.
    let mut demux_epoch = SeekEpoch(shared.active_epoch.load(Ordering::Acquire));

    loop {
        if shared.cancel.load(Ordering::Acquire) {
            break;
        }
        loop {
            match ctrl_rx.try_recv() {
                Ok(DemuxControl::Stop) => return,
                Ok(DemuxControl::Wake) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let latest_seek = shared
            .pending_seek
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some((seek_epoch, target_us)) = latest_seek {
            let _ = ictx.seek(target_us, ..target_us);
            demux_epoch = seek_epoch;
            eof = false;
            consecutive_read_errors = 0;
            continue;
        }
        // If a newer seek bumped `active_epoch` while we haven't consumed `pending_seek` yet,
        // wait on the condition variable instead of spinning or reading stale pre-seek packets.
        if shared.active_epoch.load(Ordering::Acquire) != demux_epoch.0 {
            shared.wait_timeout(Duration::from_millis(2));
            continue;
        }

        if eof {
            shared.wait_timeout(Duration::from_millis(25));
            continue;
        }

        let epoch = demux_epoch;
        let mut pkt = Packet::empty();
        match pkt.read(&mut ictx) {
            Ok(()) => {
                consecutive_read_errors = 0;
                // Re-check before queueing so packets from before an in-flight seek are dropped immediately.
                if shared.active_epoch.load(Ordering::Acquire) != epoch.0 {
                    continue;
                }
                let s_idx = pkt.stream() as i64;
                if s_idx == v_idx && video_alive {
                    let mut item = DemuxPacket { packet: pkt, epoch };
                    loop {
                        if shared.cancel.load(Ordering::Acquire)
                            || shared.active_epoch.load(Ordering::Acquire) != epoch.0
                        {
                            break;
                        }
                        match vpkt_tx.try_send(item) {
                            Ok(()) => break,
                            Err(crossbeam_channel::TrySendError::Full(p)) => {
                                item = p;
                                if !shared.playing.load(Ordering::Acquire) {
                                    shared.wait_timeout(Duration::from_millis(25));
                                } else {
                                    match vpkt_tx.send_timeout(item, Duration::from_millis(15)) {
                                        Ok(()) => break,
                                        Err(crossbeam_channel::SendTimeoutError::Timeout(p2)) => {
                                            item = p2;
                                        }
                                        Err(crossbeam_channel::SendTimeoutError::Disconnected(
                                            _,
                                        )) => {
                                            video_alive = false;
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                                video_alive = false;
                                break;
                            }
                        }
                    }
                } else if s_idx == a_idx && audio_alive {
                    let mut item = DemuxPacket { packet: pkt, epoch };
                    loop {
                        if shared.cancel.load(Ordering::Acquire)
                            || shared.active_epoch.load(Ordering::Acquire) != epoch.0
                        {
                            break;
                        }
                        match apkt_tx.try_send(item) {
                            Ok(()) => break,
                            Err(crossbeam_channel::TrySendError::Full(p)) => {
                                item = p;
                                if !shared.playing.load(Ordering::Acquire) {
                                    shared.wait_timeout(Duration::from_millis(25));
                                } else {
                                    match apkt_tx.send_timeout(item, Duration::from_millis(15)) {
                                        Ok(()) => break,
                                        Err(crossbeam_channel::SendTimeoutError::Timeout(p2)) => {
                                            item = p2;
                                        }
                                        Err(crossbeam_channel::SendTimeoutError::Disconnected(
                                            _,
                                        )) => {
                                            audio_alive = false;
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                                audio_alive = false;
                                break;
                            }
                        }
                    }
                } else if let Some(ref stx) = sub_tx
                    && s_idx == shared.subtitle_stream_idx.load(Ordering::Acquire)
                    && let Some(raw_bytes) = pkt.data()
                    && let Some((_, tb)) = sub_tbs.iter().find(|(i, _)| *i as i64 == s_idx)
                {
                    let start_ms = rescale_to_us(pkt.pts().unwrap_or(0), *tb) / 1_000;
                    let raw_dur_ms = rescale_to_us(pkt.duration(), *tb) / 1_000;
                    let dur_ms = if raw_dur_ms > 0 { raw_dur_ms } else { 2_000 };
                    let is_ass = shared.subtitle_is_ass.load(Ordering::Acquire);
                    let generation = shared.subtitle_generation.load(Ordering::Acquire);
                    let data = if is_ass {
                        raw_bytes.to_vec()
                    } else {
                        let text = String::from_utf8_lossy(raw_bytes);
                        let trimmed = text.trim_matches('\0').trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let clean = vl_subtitle::convert_srt_inline_to_ass(trimmed);
                        if clean.trim().is_empty() {
                            continue;
                        }
                        // Deterministic positive ReadOrder so seeks re-reading the same subtitle
                        // packet replace/deduplicate cleanly in libass instead of stacking copies.
                        let mut hasher = DefaultHasher::new();
                        (start_ms, dur_ms, &clean).hash(&mut hasher);
                        let order = (hasher.finish() as i32 & i32::MAX).max(1);
                        format!("{order},0,Default,,0,0,0,,{clean}").into_bytes()
                    };
                    let _ = stx.try_send(LiveSubEvent::Chunk {
                        generation,
                        data,
                        timecode_ms: start_ms,
                        duration_ms: dur_ms,
                    });
                }
            }
            Err(ffmpeg_next::Error::Eof) => {
                eof = true;
                consecutive_read_errors = 0;
            }
            Err(_) => {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                consecutive_read_errors = consecutive_read_errors.saturating_add(1);
                if consecutive_read_errors >= 200 {
                    tracing::warn!(
                        errors = consecutive_read_errors,
                        "repeated demux read errors; pausing demux until next seek"
                    );
                    eof = true;
                    continue;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn run_video_decode_loop(
    params: ffmpeg_next::codec::Parameters,
    time_base: Rational,
    vpkt_rx: Receiver<DemuxPacket>,
    video_tx: Sender<RawVideoFrame>,
    vaapi_dev: Option<VaapiDevice>,
    shared: Arc<SharedState>,
) {
    let Ok(mut ctx) = ffmpeg_next::codec::context::Context::from_parameters(params) else {
        return;
    };
    let using_vaapi = if let Some(ref dev) = vaapi_dev {
        #[allow(unsafe_code)]
        unsafe {
            dev.attach_to_decoder(ctx.as_mut_ptr())
        }
    } else {
        false
    };
    if !using_vaapi {
        ctx.set_threading(threading::Config {
            kind: threading::Type::Frame,
            count: 0,
        });
    } else {
        #[allow(unsafe_code)]
        unsafe {
            (*ctx.as_mut_ptr()).thread_count = 1;
        }
    }
    let Ok(mut decoder) = ctx.decoder().video() else {
        return;
    };
    let mut decoded = frame::Video::empty();
    let mut last_epoch = SeekEpoch(u64::MAX);
    let mut local_exact_target_us = -1_i64;
    let mut skipping_nonref = false;

    while let Ok(pkt) = vpkt_rx.recv() {
        if shared.cancel.load(Ordering::Acquire) {
            break;
        }
        let active_epoch = SeekEpoch(shared.active_epoch.load(Ordering::Acquire));
        if pkt.epoch != active_epoch {
            continue;
        }
        if active_epoch != last_epoch {
            decoder.flush();
            last_epoch = active_epoch;
            local_exact_target_us = shared
                .exact_seek_target
                .lock()
                .ok()
                .map(|g| *g)
                .filter(|(ep, _)| *ep == active_epoch)
                .map(|(_, t)| t)
                .unwrap_or(-1);
            skipping_nonref = false;
            #[allow(unsafe_code)]
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame = ffmpeg_sys_next::AVDiscard::AVDISCARD_DEFAULT;
            }
        }
        // During exact-seek catch-up, skip non-reference B-frames until within the 0.5 s reorder
        // window before target_pts so the target frame itself is never skipped.
        if local_exact_target_us >= 0 {
            let pkt_pts_us = pkt
                .packet
                .pts()
                .or_else(|| pkt.packet.dts())
                .map(|p| rescale_to_us(p, time_base))
                .unwrap_or(i64::MAX);
            let want_skip = pkt_pts_us < local_exact_target_us.saturating_sub(500_000);
            if want_skip != skipping_nonref {
                skipping_nonref = want_skip;
                #[allow(unsafe_code)]
                unsafe {
                    (*decoder.as_mut_ptr()).skip_frame = if want_skip {
                        ffmpeg_sys_next::AVDiscard::AVDISCARD_NONREF
                    } else {
                        ffmpeg_sys_next::AVDiscard::AVDISCARD_DEFAULT
                    };
                }
            }
        } else if skipping_nonref {
            skipping_nonref = false;
            #[allow(unsafe_code)]
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame = ffmpeg_sys_next::AVDiscard::AVDISCARD_DEFAULT;
            }
        }
        if decoder.send_packet(&pkt.packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut decoded).is_ok() {
            if shared.cancel.load(Ordering::Acquire)
                || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
            {
                break;
            }
            let raw_pts = best_effort_pts(&decoded);
            let pts_us = rescale_to_us(raw_pts, time_base);
            if local_exact_target_us >= 0 {
                if pts_us < local_exact_target_us {
                    continue;
                }
                local_exact_target_us = -1;
                if skipping_nonref {
                    skipping_nonref = false;
                    #[allow(unsafe_code)]
                    unsafe {
                        (*decoder.as_mut_ptr()).skip_frame =
                            ffmpeg_sys_next::AVDiscard::AVDISCARD_DEFAULT;
                    }
                }
            }

            let Ok(owned) = RawVideoFrame::from_video_frame(&decoded, pts_us, active_epoch) else {
                continue;
            };
            shared.decoded_video_frames.fetch_add(1, Ordering::Relaxed);
            // Keep `video_tx` pre-filled even while paused (bounded channel applies backpressure)
            // so resuming with Space presents frame 1 immediately with zero cold-pipeline freeze.
            let mut item = owned;
            loop {
                if shared.cancel.load(Ordering::Acquire)
                    || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
                {
                    break;
                }
                match video_tx.try_send(item) {
                    Ok(()) => {
                        if !shared.playing.load(Ordering::Acquire) {
                            shared.seek_preview_pending.store(false, Ordering::Release);
                        }
                        break;
                    }
                    Err(crossbeam_channel::TrySendError::Full(f)) => {
                        item = f;
                        if !shared.playing.load(Ordering::Acquire) {
                            // Park cleanly while paused with a pre-filled frame queue (zero CPU
                            // spin, instant Condvar wakeup on play/seek/stop).
                            shared.wait_timeout(Duration::from_millis(25));
                        } else {
                            match video_tx.send_timeout(item, Duration::from_millis(12)) {
                                Ok(()) => break,
                                Err(crossbeam_channel::SendTimeoutError::Timeout(f2)) => item = f2,
                                Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return,
                            }
                        }
                    }
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => return,
                }
            }
        }
    }
    drop(vaapi_dev);
}

/// Runs the audio decode + `libswresample` loop feeding packed `f32` interleaved samples into `rtrb`.
#[allow(clippy::too_many_arguments)]
fn run_audio_decode_loop(
    params: ffmpeg_next::codec::Parameters,
    time_base: Rational,
    target_format: AudioFormat,
    apkt_rx: Receiver<DemuxPacket>,
    mut producer: Producer<f32>,
    controls: Arc<AudioControls>,
    clock: Arc<MasterClock>,
    shared: Arc<SharedState>,
) -> Producer<f32> {
    let Ok(ctx) = ffmpeg_next::codec::context::Context::from_parameters(params) else {
        shared.has_audio.store(false, Ordering::Release);
        return producer;
    };
    let Ok(mut decoder) = ctx.decoder().audio() else {
        shared.has_audio.store(false, Ordering::Release);
        return producer;
    };
    let dst_layout = ChannelLayout::default(i32::from(target_format.channels.max(1)));
    let dst_fmt = format::Sample::F32(sample::Type::Packed);
    let make_resampler = |dec: &ffmpeg_next::decoder::Audio| {
        resampling::Context::get(
            dec.format(),
            dec.channel_layout(),
            dec.rate(),
            dst_fmt,
            dst_layout,
            target_format.sample_rate_hz,
        )
        .ok()
    };
    let mut resampler = make_resampler(&decoder);
    let pause_park_free_limit = producer.buffer().capacity() / 2;
    let mut decoded = frame::Audio::empty();
    let mut resampled = frame::Audio::empty();
    let mut last_epoch = SeekEpoch(u64::MAX);
    let mut local_exact_target_us = -1_i64;
    let mut anchored_epoch: Option<u64> = None;

    while let Ok(pkt) = apkt_rx.recv() {
        if shared.cancel.load(Ordering::Acquire) {
            break;
        }
        let active_epoch = SeekEpoch(shared.active_epoch.load(Ordering::Acquire));
        if pkt.epoch != active_epoch {
            continue;
        }
        if active_epoch != last_epoch {
            decoder.flush();
            // Rebuild resampler on seek epoch boundary so zero stale FIR samples or PTS drift leak.
            resampler = make_resampler(&decoder);
            last_epoch = active_epoch;
            anchored_epoch = None;
            local_exact_target_us = shared
                .exact_seek_target
                .lock()
                .ok()
                .map(|g| *g)
                .filter(|(ep, _)| *ep == active_epoch)
                .map(|(_, t)| t)
                .unwrap_or(-1);
        }
        // Park cleanly while paused once anchored AND at least 50% of the ring buffer is pre-filled
        // (prevents immediate audio underrun when resuming right after a paused seek).
        while !shared.playing.load(Ordering::Acquire)
            && anchored_epoch == Some(active_epoch.0)
            && producer.slots() <= pause_park_free_limit
        {
            if shared.cancel.load(Ordering::Acquire)
                || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
            {
                break;
            }
            shared.wait_timeout(Duration::from_millis(25));
        }
        if shared.active_epoch.load(Ordering::Acquire) != active_epoch.0 {
            continue;
        }
        if decoder.send_packet(&pkt.packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut decoded).is_ok() {
            if shared.cancel.load(Ordering::Acquire)
                || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
            {
                break;
            }
            if resampler.is_none() {
                resampler = make_resampler(&decoder);
                if resampler.is_none() {
                    shared.has_audio.store(false, Ordering::Release);
                    return producer;
                }
            }
            let Some(ref mut swr) = resampler else {
                continue;
            };
            if swr.run(&decoded, &mut resampled).is_err() {
                continue;
            }

            let raw_pts = best_effort_pts(&decoded);
            let frame_pts_us = rescale_to_us(raw_pts, time_base);
            let out_frames = resampled.samples();
            if out_frames == 0 {
                continue;
            }
            let channels = usize::from(target_format.channels.max(1));
            let frame_dur_us = ((out_frames as i128 * 1_000_000_i128)
                / i128::from(target_format.sample_rate_hz.max(1)))
                as i64;
            let frame_end_us = frame_pts_us.saturating_add(frame_dur_us);

            let plane = resampled.plane::<f32>(0);
            let total_samples = (out_frames * channels).min(plane.len());
            let mut slice = &plane[..total_samples];
            let mut actual_pts_us = frame_pts_us;

            // Independently trim audio frames before this epoch's exact seek target (thread-local,
            // read-only from shared state so overlapping seeks can never clobber each other).
            if local_exact_target_us >= 0 {
                if frame_end_us <= local_exact_target_us {
                    continue;
                }
                if frame_pts_us < local_exact_target_us {
                    let skip_us = local_exact_target_us - frame_pts_us;
                    let skip_frames = ((skip_us as f64 * f64::from(target_format.sample_rate_hz))
                        / 1_000_000.0)
                        .round() as usize;
                    let skip_samples = (skip_frames * channels).min(slice.len());
                    slice = &slice[skip_samples..];
                    actual_pts_us = local_exact_target_us;
                }
                local_exact_target_us = -1;
            }
            if slice.is_empty() {
                continue;
            }

            if anchored_epoch != Some(active_epoch.0) {
                // Wait briefly for the OS audio callback to finish draining pre-seek samples
                // so fresh post-seek audio is never accidentally wiped from the ring buffer.
                let flush_deadline = Instant::now() + Duration::from_millis(80);
                while !controls.is_flushed() && Instant::now() < flush_deadline {
                    if shared.cancel.load(Ordering::Acquire)
                        || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                if shared.active_epoch.load(Ordering::Acquire) != active_epoch.0 {
                    break;
                }
                controls.set_first_frame_pts(
                    &clock,
                    active_epoch.0,
                    actual_pts_us.saturating_add(shared.audio_delay_us.load(Ordering::Acquire)),
                );
                anchored_epoch = Some(active_epoch.0);
            }

            let mut offset = 0;
            while offset < slice.len() {
                if shared.cancel.load(Ordering::Acquire)
                    || shared.active_epoch.load(Ordering::Acquire) != active_epoch.0
                {
                    break;
                }
                let avail = producer.slots().min(slice.len() - offset);
                if avail == 0 {
                    let wait = if !shared.playing.load(Ordering::Acquire) {
                        Duration::from_millis(25)
                    } else {
                        Duration::from_millis(4)
                    };
                    shared.wait_timeout(wait);
                    continue;
                }
                if let Ok(mut chunk) = producer.write_chunk(avail) {
                    let (a, b) = chunk.as_mut_slices();
                    let na = a.len();
                    a.copy_from_slice(&slice[offset..offset + na]);
                    if !b.is_empty() {
                        b.copy_from_slice(&slice[offset + na..offset + na + b.len()]);
                    }
                    chunk.commit_all();
                    offset += avail;
                } else {
                    shared.wait_timeout(Duration::from_millis(4));
                }
            }
        }
    }
    if !shared.cancel.load(Ordering::Acquire) {
        shared.has_audio.store(false, Ordering::Release);
    }
    producer
}

#[allow(unsafe_code)]
fn best_effort_pts(frame: &ffmpeg_next::Frame) -> i64 {
    let frame_ptr = unsafe { frame.as_ptr() };
    if frame_ptr.is_null() {
        return 0;
    }
    let best = unsafe { (*frame_ptr).best_effort_timestamp };
    if best != ffmpeg_sys_next::AV_NOPTS_VALUE {
        best
    } else {
        unsafe { (*frame_ptr).pts }
    }
}

fn format_ass_ts(us: i64) -> String {
    let cs_total = us.max(0) / 10_000;
    let cs = cs_total % 100;
    let s_total = cs_total / 100;
    let s = s_total % 60;
    let m_total = s_total / 60;
    let m = m_total % 60;
    let h = m_total / 60;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

fn rescale_to_us(ts: i64, tb: Rational) -> i64 {
    if tb.denominator() <= 0 || ts == ffmpeg_sys_next::AV_NOPTS_VALUE {
        return 0;
    }
    ((ts as i128 * tb.numerator() as i128 * 1_000_000_i128) / tb.denominator() as i128) as i64
}

fn map_primaries(p: Primaries) -> ColorPrimaries {
    match p {
        Primaries::BT709 => ColorPrimaries::Bt709,
        Primaries::BT2020 => ColorPrimaries::Bt2020,
        Primaries::SMPTE170M | Primaries::BT470BG | Primaries::SMPTE240M => ColorPrimaries::Bt601,
        Primaries::SMPTE432 => ColorPrimaries::DisplayP3,
        _ => ColorPrimaries::Unknown,
    }
}

fn map_transfer(t: TransferCharacteristic) -> ColorTransfer {
    match t {
        TransferCharacteristic::BT709 => ColorTransfer::Bt709,
        TransferCharacteristic::IEC61966_2_1 => ColorTransfer::Srgb,
        TransferCharacteristic::SMPTE2084 => ColorTransfer::PqHdr10,
        TransferCharacteristic::ARIB_STD_B67 => ColorTransfer::Hlg,
        _ => ColorTransfer::Unknown,
    }
}

fn map_range(r: Range) -> ColorRange {
    match r {
        Range::MPEG => ColorRange::Limited,
        Range::JPEG => ColorRange::Full,
        Range::Unspecified => ColorRange::Unknown,
    }
}

fn map_subtitle_codec(id: ffmpeg_next::codec::Id) -> SubtitleFormat {
    use ffmpeg_next::codec::Id;
    match id {
        Id::ASS => SubtitleFormat::Ass,
        Id::SSA => SubtitleFormat::Ssa,
        Id::WEBVTT => SubtitleFormat::WebVtt,
        Id::TTML => SubtitleFormat::Ttml,
        Id::HDMV_PGS_SUBTITLE => SubtitleFormat::PgsBitmap,
        Id::DVD_SUBTITLE => SubtitleFormat::VobSubBitmap,
        Id::DVB_SUBTITLE => SubtitleFormat::DvbBitmap,
        _ => SubtitleFormat::Srt,
    }
}
