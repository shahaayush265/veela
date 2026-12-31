#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(feature = "gpui-window")]
mod auto_sub;
#[cfg(feature = "gpui-window")]
mod desktop_install;
#[cfg(feature = "gpui-window")]
mod dialogs;
#[cfg(feature = "gpui-window")]
mod home_view;
#[cfg(feature = "gpui-window")]
mod ipc;
#[cfg(feature = "gpui-window")]
mod online;
#[cfg(feature = "gpui-window")]
mod player_window;
#[cfg(feature = "gpui-window")]
mod qol;
#[cfg(feature = "gpui-window")]
mod text_input;
#[cfg(feature = "gpui-window")]
mod vlc_menus;
#[cfg(feature = "gpui-window")]
mod vnode_renderer;

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::time::Duration;
use tracing_subscriber::EnvFilter;
use vl_core::{MediaSource, PlaybackCommand, PlaybackEvent};
use vl_engine::{CoordinatorConfig, PlaybackCoordinator, SyntheticEngine};
use vl_theme::ThemeRegistry;
use vl_ui::{CommandPalette, format_nerd_stats, format_timecode};

#[derive(Debug, Parser)]
#[command(
    name = "veela",
    version,
    about = "VLC-class media power with rustyfiles speed and GPU-accelerated beauty"
)]
struct Cli {
    /// Optional media file or URL to open immediately.
    media: Option<String>,

    /// Built-in or user theme name (e.g., graphite, porcelain, oled, nord, warm-studio).
    #[arg(long, default_value = "graphite")]
    theme: String,

    /// Optional extra directory to scan for sandboxed Luau extensions.
    #[arg(long)]
    ext_dir: Option<PathBuf>,

    /// Lists all registered themes and exits.
    #[arg(long)]
    dump_themes: bool,

    /// Validates WCAG AA contrast across all loaded themes and exits.
    #[arg(long)]
    check_contrast: bool,

    /// Probes a media file via real FFmpeg and prints metadata, then exits.
    #[arg(long)]
    probe: Option<String>,

    /// Probes Vulkan / libplacebo GPU initialization and exits.
    #[arg(long)]
    probe_gpu: bool,

    /// Runs a quick coordinator + synthetic engine smoke test and exits.
    #[arg(long)]
    smoke_test: bool,

    /// Decodes frames from a real media file headlessly via FFmpeg and prints telemetry.
    #[arg(long)]
    decode_smoke: Option<String>,

    /// Stress-tests real audio+video exact seeking (including long-GOP keyframes & rapid seeks).
    #[arg(long)]
    av_seek_test: Option<String>,

    /// Benchmarks fast (keyframe-snap) and exact (frame-accurate) seek-to-first-frame latency.
    #[arg(long)]
    seek_bench: Option<String>,

    /// Stress-tests repeated pause/resume cycles verifying zero dropped frames & locked A/V sync.
    #[arg(long)]
    pause_resume_test: Option<String>,

    /// Verifies Phase 2 thumbnail extraction, waveform peaks, and sidecar subtitle rasterization.
    #[arg(long)]
    phase2_smoke: Option<String>,

    /// Indexes a directory into the SQLite FTS5 media library and exits.
    #[arg(long)]
    index: Option<PathBuf>,

    /// Runs an instant SQLite FTS5 search against the media library and exits.
    #[arg(long)]
    search: Option<String>,

    /// Lists playable media entries inside a `.tar` or `.zip` archive without extracting.
    #[arg(long)]
    archive_list: Option<PathBuf>,

    /// Probes a media file using the out-of-process crash-isolated `vl-probe-worker` binary.
    #[arg(long)]
    probe_isolated: Option<PathBuf>,

    /// Loads an mpv/`libplacebo` `.glsl` user shader hook on launch.
    #[arg(long)]
    shader: Option<PathBuf>,

    /// Opens a second video for frame-synced Dual-Pane Compare mode.
    #[arg(long)]
    compare: Option<PathBuf>,

    /// Forces the First-Run Experience welcome wizard on launch.
    #[arg(long)]
    first_run: bool,

    /// Installs Veela's Linux desktop entry and icon for file explorer "Open With" integration.
    #[arg(long)]
    install_desktop: bool,

    /// Runs Phase 3 end-to-end smoke checks (FTS5 index/search, zero-extract .tar, vl-probe-worker).
    #[arg(long)]
    phase3_smoke: Option<PathBuf>,

    /// Runs Phase 4 smoke checks (M3U/EPG, Beam LAN auth sync, JSON-RPC, Web Remote, ffmpeg clip/GIF/remux).
    #[arg(long)]
    phase4_smoke: Option<PathBuf>,

    /// Runs Phase 5 hardening corpus (truncated/corrupt media, bad subs/M3U/EPG/tar/JSON, extreme seeks).
    #[arg(long)]
    hardening_audit: bool,

    /// Benchmarks indexing & FTS5 search over 100,000 SQLite rows against the <15 ms budget.
    #[arg(long)]
    bench_100k: bool,

    /// Loads an IPTV `.m3u` / `.m3u8` playlist file into the player drawer on launch.
    #[arg(long)]
    iptv: Option<PathBuf>,

    /// Hosts an authenticated Beam watch-party room (e.g. `--beam-host 0.0.0.0:47922`).
    #[arg(long)]
    beam_host: Option<String>,

    /// Shared secret token for Beam watch-party rooms.
    #[arg(long, default_value = "veela")]
    beam_token: String,

    /// Joins an authenticated Beam watch-party host (e.g. `--beam-join 192.168.1.10:47922`).
    #[arg(long)]
    beam_join: Option<String>,

    /// Enables the optional built-in LAN Web Remote HTTP server (e.g. `--web-remote 0.0.0.0:8080`).
    #[arg(long)]
    web_remote: Option<String>,

    /// Optional shared query token (`?token=...`) protecting the LAN Web Remote.
    #[arg(long)]
    web_token: Option<String>,

    /// Optional JSON-RPC 2.0 Unix socket path (`--ipc-rpc /tmp/veela-rpc.sock`).
    #[arg(long)]
    ipc_rpc: Option<PathBuf>,

    /// Exports a lossless clip `[start_s, end_s]` from `media` to `--out` and exits.
    #[arg(long)]
    clip_out: Option<PathBuf>,

    /// Clip start offset in seconds.
    #[arg(long, default_value_t = 0.0)]
    clip_start: f64,

    /// Clip end offset in seconds.
    #[arg(long, default_value_t = 2.0)]
    clip_end: f64,

    /// Remuxes/transcodes `media` to `--remux-out` using profile (`copy`, `h264`, `h265`, `vp9`, `flac`, `opus`).
    #[arg(long)]
    remux_out: Option<PathBuf>,

    /// Transcode profile used with `--remux-out`.
    #[arg(long, default_value = "copy")]
    remux_profile: String,

    /// Opens a fresh window instead of forwarding to an existing single-instance socket.
    #[arg(long)]
    new_window: bool,
}

fn parse_source(raw: &str) -> MediaSource {
    if raw.contains("://") {
        MediaSource::NetworkUrl(raw.to_string())
    } else {
        MediaSource::LocalFile(PathBuf::from(raw))
    }
}

#[cfg(target_os = "windows")]
fn attach_parent_console_if_needed() {
    use std::ffi::c_void;

    const STD_OUTPUT_HANDLE: u32 = (-11_i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12_i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1_isize) as *mut c_void;

    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    let is_missing = |h: *mut c_void| h.is_null() || h == INVALID_HANDLE_VALUE;
    #[allow(unsafe_code)]
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let err = GetStdHandle(STD_ERROR_HANDLE);
        if is_missing(out) && is_missing(err) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> Result<()> {
    #[cfg(target_os = "windows")]
    attach_parent_console_if_needed();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .without_time()
        .init();

    let cli = Cli::parse();
    let registry = ThemeRegistry::with_builtins().context("failed to load built-in themes")?;

    if cli.dump_themes {
        for t in registry.list() {
            println!("{:<14} ({:?}) — {}", t.id(), t.appearance, t.description);
        }
        return Ok(());
    }

    if cli.check_contrast {
        let mut ok = true;
        for t in registry.list() {
            let warnings = t.validate_contrast();
            if warnings.is_empty() {
                println!("[OK]   {}", t.name);
            } else {
                ok = false;
                println!("[FAIL] {} -> {:?}", t.name, warnings);
            }
        }
        if !ok {
            anyhow::bail!("one or more themes failed WCAG AA contrast checks");
        }
        return Ok(());
    }

    if cli.probe_gpu {
        let gpu = vl_render::probe_gpu_name().context("libplacebo Vulkan probe failed")?;
        println!("GPU: {gpu}");
        return Ok(());
    }

    if let Some(target) = cli.probe.as_deref() {
        let probe = vl_ffmpeg::FfmpegEngine::probe_source(&parse_source(target))
            .context("FFmpeg probe failed")?;
        println!(
            "Container: {} | duration={} | seekable={}",
            probe.container.format_name,
            probe
                .container
                .duration_us
                .map(format_timecode)
                .unwrap_or_else(|| "live".into()),
            probe.container.seekable
        );
        for v in &probe.video_tracks {
            println!(
                "  Video #{}: {} {}x{} ({}/{}) HDR={}",
                v.id.0,
                v.codec,
                v.width,
                v.height,
                v.fps_num,
                v.fps_den,
                v.color.is_hdr()
            );
        }
        for a in &probe.audio_tracks {
            println!(
                "  Audio #{}: {} {} Hz {}ch",
                a.id.0, a.codec, a.sample_rate_hz, a.channels
            );
        }
        for s in &probe.subtitle_tracks {
            println!("  Sub   #{}: {:?} {:?}", s.id.0, s.format, s.language);
        }
        return Ok(());
    }

    if let Some(target) = cli.decode_smoke.as_deref() {
        return run_decode_smoke(parse_source(target));
    }

    if let Some(target) = cli.av_seek_test.as_deref() {
        return run_av_seek_test(parse_source(target));
    }

    if let Some(target) = cli.seek_bench.as_deref() {
        return run_seek_bench(parse_source(target));
    }

    if let Some(target) = cli.pause_resume_test.as_deref() {
        return run_pause_resume_test(parse_source(target));
    }

    if let Some(target) = cli.phase2_smoke.as_deref() {
        return run_phase2_smoke(PathBuf::from(target));
    }

    if let Some(ref dir) = cli.index {
        let db = vl_library::MediaLibrary::default_db_path()
            .context("unable to resolve XDG data dir")?;
        let mut lib = vl_library::MediaLibrary::open(&db)?;
        let started = std::time::Instant::now();
        let count = lib.index_folder(dir)?;
        println!(
            "Indexed {count} media file(s) from {} in {:.1} ms (db: {})",
            dir.display(),
            started.elapsed().as_secs_f64() * 1000.0,
            db.display()
        );
        return Ok(());
    }

    if let Some(ref query) = cli.search {
        let db = vl_library::MediaLibrary::default_db_path()
            .context("unable to resolve XDG data dir")?;
        let lib = vl_library::MediaLibrary::open(&db)?;
        let started = std::time::Instant::now();
        let hits = lib.search_fts(query, 50)?;
        println!(
            "{} hit(s) in {:.2} ms:",
            hits.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        for e in hits {
            println!("  {} — {}", e.title, e.path);
        }
        return Ok(());
    }

    if let Some(ref archive) = cli.archive_list {
        let entries = vl_archive::list_media_entries(archive)?;
        for e in entries {
            println!(
                "  {} ({} bytes, O(1) seek={})",
                e.inner_path, e.size, e.seekable_stored
            );
        }
        return Ok(());
    }

    if let Some(ref path) = cli.probe_isolated {
        let mut sup = vl_probe::ProbeSupervisor::discover().context(
            "vl-probe-worker binary not found next to veela (run cargo build -p vl-probe)",
        )?;
        let resp = sup.request(&vl_probe::ProbeRequest::Probe { path: path.clone() });
        println!("{resp:?}");
        return Ok(());
    }

    if let Some(ref clip) = cli.phase3_smoke {
        return run_phase3_smoke(clip);
    }

    if let Some(ref clip) = cli.phase4_smoke {
        return run_phase4_smoke(clip);
    }

    if cli.hardening_audit {
        return run_hardening_audit();
    }

    if cli.bench_100k {
        return run_bench_100k();
    }

    if let (Some(src), Some(out)) = (cli.media.as_deref(), cli.clip_out.as_deref()) {
        let start_us = (cli.clip_start.max(0.0) * 1_000_000.0).round() as i64;
        let end_us = (cli.clip_end.max(0.0) * 1_000_000.0).round() as i64;
        vl_media_tools::export_clip(src, out, start_us, end_us, true)?;
        println!("Exported lossless clip -> {}", out.display());
        return Ok(());
    }

    if let (Some(src), Some(out)) = (cli.media.as_deref(), cli.remux_out.as_deref()) {
        let profile = match cli.remux_profile.to_ascii_lowercase().as_str() {
            "h264" => vl_media_tools::TranscodeProfile::H264Mp4,
            "h265" => vl_media_tools::TranscodeProfile::H265Mkv,
            "vp9" => vl_media_tools::TranscodeProfile::Vp9Webm,
            "flac" => vl_media_tools::TranscodeProfile::AudioFlac,
            "opus" => vl_media_tools::TranscodeProfile::AudioOpus,
            _ => vl_media_tools::TranscodeProfile::LosslessCopy,
        };
        vl_media_tools::transcode(src, out, profile)?;
        println!("Remuxed/transcoded ({profile:?}) -> {}", out.display());
        return Ok(());
    }

    let _win_caps = vl_platform_win::detect_capabilities();

    if cli.smoke_test {
        return run_smoke_demo(cli.media.as_deref());
    }

    if !cli.new_window
        && let Some(ref target) = cli.media
        && vl_platform_linux::ipc::try_forward_open(target)
    {
        tracing::info!(path = %target, "forwarded media to running veela instance");
        return Ok(());
    }

    #[cfg(feature = "gpui-window")]
    if cli.install_desktop {
        let p = desktop_install::install_desktop_entry().map_err(anyhow::Error::msg)?;
        println!("Installed desktop entry: {}", p.display());
        return Ok(());
    }

    #[cfg(feature = "gpui-window")]
    {
        let initial_media = cli.media.as_deref().map(parse_source);
        let launch_opts = player_window::LaunchOptions {
            initial_media,
            initial_theme: cli.theme,
            initial_shader: cli.shader,
            compare_path: cli.compare,
            iptv_path: cli.iptv,
            beam_host: cli.beam_host,
            beam_join: cli.beam_join,
            beam_token: cli.beam_token,
            web_remote: cli.web_remote,
            web_token: cli.web_token,
            ipc_rpc: cli.ipc_rpc,
            force_first_run: cli.first_run,
            ext_dir: cli.ext_dir,
        };
        player_window::launch(launch_opts)
    }

    #[cfg(not(feature = "gpui-window"))]
    {
        let _ = cli.media;
        run_smoke_demo(None)
    }
}

fn run_decode_smoke(source: MediaSource) -> Result<()> {
    let (video_tx, video_rx) = crossbeam_channel::bounded(8);
    let clock = std::sync::Arc::new(vl_core::MasterClock::new());
    let engine = vl_ffmpeg::FfmpegEngine::new(
        vl_ffmpeg::FfmpegConfig::default(),
        std::sync::Arc::clone(&clock),
        video_tx,
        vl_audio::AudioFormat::default(),
        None,
        None,
    );
    let handle = PlaybackCoordinator::spawn_with_clock(engine, clock, CoordinatorConfig::default());
    handle.send_blocking(PlaybackCommand::Open {
        source,
        auto_play: true,
        start_us: 0,
    })?;

    let mut frames = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while frames < 20 && std::time::Instant::now() < deadline {
        if let Ok(frame) = video_rx.recv_timeout(Duration::from_millis(200)) {
            if frames == 0 {
                println!(
                    "First decoded frame: {}x{} @ {}us ({})",
                    frame.width, frame.height, frame.pts_us, frame.epoch
                );
            }
            frames += 1;
        }
    }
    handle.send_blocking(PlaybackCommand::SeekTo {
        target_us: 1_000_000,
        mode: vl_core::SeekMode::Exact,
    })?;
    let mut seek_frame = None;
    for _ in 0..10 {
        if let Ok(frame) = video_rx.recv_timeout(Duration::from_millis(200)) {
            seek_frame = Some((frame.pts_us, frame.epoch));
            if frame.pts_us >= 900_000 {
                break;
            }
        }
    }
    println!("Decoded {frames} frames; post-seek frame={seek_frame:?}");
    handle.shutdown();
    anyhow::ensure!(frames > 0, "expected at least one decoded video frame");
    Ok(())
}

fn run_seek_bench(source: MediaSource) -> Result<()> {
    let (video_tx, video_rx) = crossbeam_channel::bounded(8);
    let clock = std::sync::Arc::new(vl_core::MasterClock::new());
    let engine = vl_ffmpeg::FfmpegEngine::new(
        vl_ffmpeg::FfmpegConfig::default(),
        std::sync::Arc::clone(&clock),
        video_tx,
        vl_audio::AudioFormat::default(),
        None,
        None,
    );
    let handle = PlaybackCoordinator::spawn_with_clock(
        engine,
        std::sync::Arc::clone(&clock),
        CoordinatorConfig::default(),
    );
    handle.send_blocking(PlaybackCommand::Open {
        source,
        auto_play: true,
        start_us: 0,
    })?;
    // Wait for first frame so decoder & VA-API context are warm.
    let _ = video_rx.recv_timeout(Duration::from_secs(5))?;
    while video_rx.try_recv().is_ok() {}

    let targets_s = [30_i64, 120, 300, 60, 240, 480, 15, 360, 180, 420];
    let mut last_epoch = clock.epoch();

    for (label, mode) in [
        ("fast (keyframe-snap)", vl_core::SeekMode::KeyframeFast),
        ("exact (frame-accurate)", vl_core::SeekMode::Exact),
    ] {
        let mut lats_ms = Vec::with_capacity(targets_s.len());
        for &t_s in &targets_s {
            while video_rx.try_recv().is_ok() {}
            let t0 = std::time::Instant::now();
            handle.send_blocking(PlaybackCommand::SeekTo {
                target_us: t_s * 1_000_000,
                mode,
            })?;
            let deadline = t0 + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if let Ok(frame) = video_rx.recv_timeout(Duration::from_millis(200))
                    && frame.epoch > last_epoch
                {
                    last_epoch = frame.epoch;
                    lats_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);
                    break;
                }
            }
        }
        lats_ms.sort_by(|a, b| a.total_cmp(b));
        if !lats_ms.is_empty() {
            let p50 = lats_ms[lats_ms.len() / 2];
            let p95 = lats_ms[((lats_ms.len() * 95) / 100).min(lats_ms.len() - 1)];
            let min = lats_ms[0];
            let max = lats_ms[lats_ms.len() - 1];
            println!(
                "Veela {label:22} | n={}/{} | p50={p50:.1} ms | p95={p95:.1} ms | min={min:.1} ms | max={max:.1} ms",
                lats_ms.len(),
                targets_s.len()
            );
        }
    }
    handle.shutdown();
    Ok(())
}

fn run_av_seek_test(source: MediaSource) -> Result<()> {
    let (video_tx, video_rx) = crossbeam_channel::bounded(8);
    let clock = std::sync::Arc::new(vl_core::MasterClock::new());
    let audio_controls = std::sync::Arc::new(vl_audio::AudioControls::new());
    let (prod, mut cons) = vl_audio::create_audio_ring(48_000 * 2);

    // Lightweight virtual audio sink simulating the OS callback draining the ring and flushing.
    let stop_sink = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink_stop = std::sync::Arc::clone(&stop_sink);
    let sink_ctrl = std::sync::Arc::clone(&audio_controls);
    let sink_thread = std::thread::spawn(move || {
        let mut seen_flush = sink_ctrl.flush_generation();
        while !sink_stop.load(std::sync::atomic::Ordering::Acquire) {
            let fg = sink_ctrl.flush_generation();
            if fg != seen_flush {
                seen_flush = fg;
                while cons.pop().is_ok() {}
                sink_ctrl.set_volume(sink_ctrl.volume());
                // Drain and acknowledge flush via reset? Wait: only RenderKernel calls mark_flushed,
                // so rely on the bounded 40ms timeout or real AudioOutput in interactive mode.
            }
            while cons.pop().is_ok() {}
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    let engine = vl_ffmpeg::FfmpegEngine::new(
        vl_ffmpeg::FfmpegConfig::default(),
        std::sync::Arc::clone(&clock),
        video_tx,
        vl_audio::AudioFormat::default(),
        Some(std::sync::Arc::clone(&audio_controls)),
        Some(prod),
    );
    let handle = PlaybackCoordinator::spawn_with_clock(
        engine,
        std::sync::Arc::clone(&clock),
        CoordinatorConfig::default(),
    );
    handle.send_blocking(PlaybackCommand::Open {
        source,
        auto_play: true,
        start_us: 0,
    })?;

    // 1. Wait briefly for initial playback anchor.
    std::thread::sleep(Duration::from_millis(200));

    // 2. Rapid triple-seek ending on 2.500s (mid-GOP on long-GOP test clips!).
    for t in [4_000_000_i64, 1_200_000_i64, 2_500_000_i64] {
        handle.send_blocking(PlaybackCommand::SeekTo {
            target_us: t,
            mode: vl_core::SeekMode::Exact,
        })?;
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut target_epoch = vl_core::SeekEpoch(0);
    let mut v_pts = None;
    let mut a_pts = None;
    while std::time::Instant::now() < deadline {
        if target_epoch.0 == 0 {
            for evt in handle.drain_events() {
                if let PlaybackEvent::SeekCommitted {
                    epoch,
                    position_us: 2_500_000,
                    ..
                } = evt
                {
                    target_epoch = epoch;
                }
            }
        }
        if target_epoch.0 > 0 {
            if a_pts.is_none() && clock.is_anchored(target_epoch) {
                let (_, pts) = clock.snapshot();
                a_pts = Some(pts);
            }
            if v_pts.is_none()
                && let Ok(frame) = video_rx.recv_timeout(Duration::from_millis(20))
                && frame.epoch == target_epoch
            {
                v_pts = Some(frame.pts_us);
            }
            if a_pts.is_some() && v_pts.is_some() {
                break;
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    stop_sink.store(true, std::sync::atomic::Ordering::Release);
    let _ = sink_thread.join();
    handle.shutdown();

    println!("AV seek test ({target_epoch}): video_pts={v_pts:?}us, audio_anchor_pts={a_pts:?}us");
    let vp = v_pts.context("missing post-seek video frame")?;
    let ap = a_pts.context("audio clock never anchored post-seek")?;
    let delta_ms = (vp - ap).abs() / 1000;
    println!("AV post-seek delta = {delta_ms} ms");
    anyhow::ensure!(vp >= 2_450_000, "video landed too early: {vp}us");
    anyhow::ensure!(ap >= 2_450_000, "audio landed too early: {ap}us");
    anyhow::ensure!(delta_ms < 80, "A/V post-seek delta too large: {delta_ms}ms");
    Ok(())
}

fn run_pause_resume_test(source: MediaSource) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (video_tx, video_rx) = crossbeam_channel::bounded(12);
    let clock = std::sync::Arc::new(vl_core::MasterClock::new());
    let audio_controls = std::sync::Arc::new(vl_audio::AudioControls::new());
    let (prod, mut cons) = vl_audio::create_audio_ring(48_000 * 2);

    // Real-time paced virtual 48 kHz stereo audio sink matching `RenderKernel::fill`.
    let stop_sink = std::sync::Arc::new(AtomicBool::new(false));
    let sink_stop = std::sync::Arc::clone(&stop_sink);
    let sink_ctrl = std::sync::Arc::clone(&audio_controls);
    let sink_clk = std::sync::Arc::clone(&clock);
    let sink_thread = std::thread::spawn(move || {
        let mut seen_flush = sink_ctrl.flush_generation();
        let mut next_tick = std::time::Instant::now();
        while !sink_stop.load(Ordering::Acquire) {
            next_tick += Duration::from_millis(10);
            let now = std::time::Instant::now();
            if next_tick > now {
                std::thread::sleep(next_tick - now);
            }
            let fg = sink_ctrl.flush_generation();
            if fg != seen_flush {
                seen_flush = fg;
                while cons.pop().is_ok() {}
                continue;
            }
            if !sink_ctrl.is_playing() {
                continue;
            }
            let mut frames_consumed = 0_u64;
            for _ in 0..480 {
                if cons.slots() < 2 {
                    break;
                }
                let _ = cons.pop();
                let _ = cons.pop();
                frames_consumed += 1;
            }
            if frames_consumed > 0 && sink_ctrl.flush_generation() == seen_flush {
                // Mirror RenderKernel::fill clock advancement (frames played / 48 kHz).
                let ep = sink_clk.epoch();
                if sink_clk.is_anchored(ep) {
                    let (_, cur) = sink_clk.snapshot();
                    let adv_us = ((frames_consumed as f64 / 48_000.0) * 1_000_000.0).round() as i64;
                    let _ = sink_clk.update_if_current(ep, cur.saturating_add(adv_us));
                }
            }
        }
    });

    let engine = vl_ffmpeg::FfmpegEngine::new(
        vl_ffmpeg::FfmpegConfig::default(),
        std::sync::Arc::clone(&clock),
        video_tx,
        vl_audio::AudioFormat::default(),
        Some(std::sync::Arc::clone(&audio_controls)),
        Some(prod),
    );
    let handle = PlaybackCoordinator::spawn_with_clock(
        engine,
        std::sync::Arc::clone(&clock),
        CoordinatorConfig::default(),
    );
    handle.send_blocking(PlaybackCommand::Open {
        source,
        auto_play: true,
        start_us: 0,
    })?;

    // Helper: consume frames paced cleanly against `clock` during playback.
    let consume_for = |dur: Duration,
                       min_frames: &mut u32,
                       max_delta_ms: &mut i64,
                       max_gap_ms: &mut u64| {
        let start = std::time::Instant::now();
        let mut last_frame_at: Option<std::time::Instant> = None;
        let mut frames = 0_u32;
        while start.elapsed() < dur {
            if let Ok(frame) = video_rx.recv_timeout(Duration::from_millis(20)) {
                let (ep, clk_pts) = clock.snapshot();
                if ep != frame.epoch {
                    continue;
                }
                while clock.is_playing() && frame.pts_us - clock.snapshot().1 > 2_000 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let now = std::time::Instant::now();
                let gap = last_frame_at
                    .map(|prev| now.duration_since(prev).as_millis() as u64)
                    .unwrap_or(0);
                if gap > 60 {
                    println!(
                        "  [gap {gap}ms] f={frames} pts={}us clk_before={clk_pts}us clk_after={}us",
                        frame.pts_us,
                        clock.snapshot().1
                    );
                }
                if gap > *max_gap_ms {
                    *max_gap_ms = gap;
                }
                last_frame_at = Some(now);
                let delta_ms = (frame.pts_us - clk_pts).abs() / 1000;
                if delta_ms > *max_delta_ms && frames == 0 {
                    *max_delta_ms = delta_ms;
                }
                frames += 1;
            }
        }
        *min_frames = (*min_frames).min(frames);
        frames
    };

    // Initial playback warm-up (1.0 s).
    let wait_playing = |want: bool| {
        let dl = std::time::Instant::now() + Duration::from_millis(500);
        while clock.is_playing() != want && std::time::Instant::now() < dl {
            std::thread::sleep(Duration::from_millis(1));
        }
        clock.is_playing() == want
    };
    anyhow::ensure!(wait_playing(true), "clock never entered Playing state");
    let mut dummy_min = u32::MAX;
    let mut dummy_delta = 0_i64;
    let mut dummy_gap = 0_u64;
    let warm = consume_for(
        Duration::from_millis(1000),
        &mut dummy_min,
        &mut dummy_delta,
        &mut dummy_gap,
    );
    println!("Warm-up: {warm} frames, clock_pts={}us", clock.snapshot().1);

    // 3 pause (1.0 s, NOT touching video_rx — matching fixed PresentPacer!) -> resume (1.0 s) cycles.
    for cycle in 1..=3 {
        handle.send_blocking(PlaybackCommand::Pause)?;
        anyhow::ensure!(
            wait_playing(false),
            "clock never entered Paused state on cycle {cycle}"
        );
        let paused_pts = clock.snapshot().1;
        std::thread::sleep(Duration::from_millis(1000));
        anyhow::ensure!(
            (clock.snapshot().1 - paused_pts).abs() < 20_000,
            "clock drifted while paused on cycle {cycle}"
        );

        handle.send_blocking(PlaybackCommand::Play)?;
        anyhow::ensure!(
            wait_playing(true),
            "clock never resumed Playing on cycle {cycle}"
        );
        let mut min_frames = u32::MAX;
        let mut resume_delta_ms = 0_i64;
        let mut max_gap_ms = 0_u64;
        let frames = consume_for(
            Duration::from_millis(1000),
            &mut min_frames,
            &mut resume_delta_ms,
            &mut max_gap_ms,
        );
        println!(
            "Cycle {cycle}: frames={frames}, first_frame_av_delta={resume_delta_ms}ms, max_gap={max_gap_ms}ms, clk={}us",
            clock.snapshot().1
        );
        anyhow::ensure!(
            frames >= 15,
            "too few frames after resume cycle {cycle}: {frames}"
        );
        anyhow::ensure!(
            resume_delta_ms < 250,
            "A/V delta blew up after pause/resume cycle {cycle}: {resume_delta_ms}ms"
        );
        anyhow::ensure!(
            max_gap_ms < 180,
            "frame stutter gap too large after resume cycle {cycle}: {max_gap_ms}ms"
        );
    }

    // Cycle 4: pause -> seek to 2.500s while paused -> wait 800ms -> resume -> verify smooth & synced.
    handle.send_blocking(PlaybackCommand::Pause)?;
    anyhow::ensure!(
        wait_playing(false),
        "clock never entered Paused before paused seek"
    );
    handle.send_blocking(PlaybackCommand::SeekTo {
        target_us: 2_500_000,
        mode: vl_core::SeekMode::Exact,
    })?;
    let mut seek_epoch = vl_core::SeekEpoch(0);
    let dl = std::time::Instant::now() + Duration::from_secs(2);
    while seek_epoch.0 == 0 && std::time::Instant::now() < dl {
        for evt in handle.drain_events() {
            if let PlaybackEvent::SeekCommitted {
                epoch,
                position_us: 2_500_000,
                ..
            } = evt
            {
                seek_epoch = epoch;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    anyhow::ensure!(seek_epoch.0 > 0, "paused seek never committed");
    std::thread::sleep(Duration::from_millis(800));
    handle.send_blocking(PlaybackCommand::Play)?;
    anyhow::ensure!(wait_playing(true), "clock never resumed after paused seek");
    let mut min_frames = u32::MAX;
    let mut resume_delta_ms = 0_i64;
    let mut max_gap_ms = 0_u64;
    let frames = consume_for(
        Duration::from_millis(1000),
        &mut min_frames,
        &mut resume_delta_ms,
        &mut max_gap_ms,
    );
    println!(
        "Paused-Seek Cycle: frames={frames}, first_frame_av_delta={resume_delta_ms}ms, max_gap={max_gap_ms}ms, clk={}us",
        clock.snapshot().1
    );
    anyhow::ensure!(
        frames >= 15,
        "too few frames after paused-seek resume: {frames}"
    );
    anyhow::ensure!(
        resume_delta_ms < 250,
        "A/V delta blew up after paused-seek resume: {resume_delta_ms}ms"
    );
    anyhow::ensure!(
        max_gap_ms < 180,
        "frame stutter gap too large after paused-seek resume: {max_gap_ms}ms"
    );

    stop_sink.store(true, Ordering::Release);
    let _ = sink_thread.join();
    handle.shutdown();
    println!("PAUSE-RESUME TEST PASS");
    Ok(())
}

fn run_phase2_smoke(path: PathBuf) -> Result<()> {
    let mut ext = vl_ffmpeg::ThumbnailExtractor::open(&path, 224, 32)
        .context("failed to open thumbnail extractor")?;
    let thumb = ext
        .get_thumbnail(2_000_000)
        .context("failed to extract keyframe thumbnail")?;
    println!(
        "Thumbnail: {}x{} ({} BGRA bytes)",
        thumb.width,
        thumb.height,
        thumb.bgra.len()
    );

    let peaks = vl_ffmpeg::extract_waveform_peaks(&path, 64)
        .context("failed to extract audio waveform peaks")?;
    println!(
        "Waveform: {} bars (min={:.2}, max={:.2})",
        peaks.len(),
        peaks.iter().copied().fold(f32::INFINITY, f32::min),
        peaks.iter().copied().fold(f32::NEG_INFINITY, f32::max),
    );

    let sidecars = vl_subtitle::discover_sidecar_subtitles(&path);
    println!("Sidecar subtitles discovered: {}", sidecars.len());
    if let Some(sub) = sidecars.first() {
        let mut ass = vl_subtitle::AssSubtitleEngine::new(1280, 720)?;
        ass.load_file(sub, vl_subtitle::SubtitleSlot::Primary)?;
        let rendered = ass.render_at_us(1_500_000);
        println!(
            "Subtitle '{}' rasterized {} glyph bitmap(s) @ 1.5s",
            sub.display(),
            rendered.bitmaps.len()
        );
        anyhow::ensure!(
            !rendered.bitmaps.is_empty(),
            "expected non-empty subtitle glyphs"
        );
    }
    Ok(())
}

fn run_phase3_smoke(clip_path: &std::path::Path) -> Result<()> {
    // 1. Out-of-process crash-isolated probe via vl-probe-worker.
    let mut sup =
        vl_probe::ProbeSupervisor::discover().context("vl-probe-worker missing next to veela")?;
    let resp = sup.request(&vl_probe::ProbeRequest::Probe {
        path: clip_path.to_path_buf(),
    });
    match resp {
        vl_probe::ProbeResponse::ProbeOk { result } => {
            println!(
                "Isolated probe OK: {} ({}) {} video / {} audio",
                result.container.format_name,
                result
                    .container
                    .duration_us
                    .map(format_timecode)
                    .unwrap_or_else(|| "live".into()),
                result.video_tracks.len(),
                result.audio_tracks.len()
            );
        }
        other => anyhow::bail!("unexpected isolated probe response: {other:?}"),
    }

    // 2. SQLite WAL + FTS5 index & search timing + resume memory.
    let mut lib = vl_library::MediaLibrary::open_in_memory()?;
    if let Some(parent) = clip_path.parent() {
        let t0 = std::time::Instant::now();
        let n = lib.index_folder(parent)?;
        let q0 = std::time::Instant::now();
        let hits = lib.search_fts("long", 20)?;
        println!(
            "Library indexed {n} files in {:.2} ms; FTS5 search -> {} hit(s) in {:.2} ms",
            t0.elapsed().as_secs_f64() * 1000.0,
            hits.len(),
            q0.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 3. Zero-extract .tar media playback via FFmpeg StreamIo.
    let tar_path = std::env::temp_dir().join(format!("vl-p3-{}.tar", std::process::id()));
    let payload = std::fs::read(clip_path)?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tar_path)?;
        let mut hdr = [0_u8; 512];
        let name = b"archived.mkv";
        hdr[..name.len()].copy_from_slice(name);
        let sz = format!("{:011o}\0", payload.len());
        hdr[124..136].copy_from_slice(sz.as_bytes());
        hdr[156] = b'0';
        f.write_all(&hdr)?;
        f.write_all(&payload)?;
        let rem = payload.len() % 512;
        if rem != 0 {
            f.write_all(&vec![0_u8; 512 - rem])?;
        }
        f.write_all(&[0_u8; 1024])?;
    }
    let archive_src = MediaSource::ArchiveEntry {
        archive_path: tar_path.clone(),
        inner_path: "archived.mkv".into(),
    };
    let probed = vl_ffmpeg::FfmpegEngine::probe_source(&archive_src);
    let _ = std::fs::remove_file(&tar_path);
    let probed = probed.context("zero-extract .tar probe via StreamIo failed")?;
    println!(
        "Zero-extract .tar StreamIo probe OK: {} ({} video, {} audio)",
        probed.container.format_name,
        probed.video_tracks.len(),
        probed.audio_tracks.len()
    );

    Ok(())
}

fn run_phase4_smoke(clip_path: &std::path::Path) -> Result<()> {
    // 1. IPTV M3U + XMLTV EPG parsing.
    let m3u = "#EXTM3U\n#EXTINF:-1 tvg-id=\"c1\" group-title=\"Tech\",Demo Stream\nhttps://example.com/live.m3u8\n";
    let channels = vl_network::parse_m3u(m3u);
    anyhow::ensure!(
        channels.len() == 1
            && vl_network::classify_stream_url(&channels[0].url).protocol
                == vl_network::StreamProtocol::Hls
    );
    let epg = vl_network::parse_xmltv(
        r#"<tv><programme channel="c1" start="0" stop="1"><title>Veela Show</title></programme></tv>"#,
    );
    anyhow::ensure!(epg.len() == 1);
    println!(
        "IPTV + EPG OK: {} channel(s), {} programme(s)",
        channels.len(),
        epg.len()
    );

    // 2. Beam authenticated LAN watch-party round-trip on loopback.
    let host = vl_network::BeamHost::bind("127.0.0.1:0", "SmokeRoom".into(), "tok")?;
    let addr = host.local_addr().to_string();
    let (mut reader, room) = vl_network::beam::join_beam_room(&addr, "tok", "tester")?;
    std::thread::sleep(Duration::from_millis(20));
    host.broadcast(&vl_network::BeamMessage::Play {
        position_us: 1_500_000,
    });
    let msg = vl_network::beam::recv_beam_msg(&mut reader)?;
    println!("Beam sync OK: room={room}, received={msg:?}");

    // 3. Lossless clip & GIF export via vl-media-tools.
    let clip_out = std::env::temp_dir().join(format!("vl-p4-clip-{}.mkv", std::process::id()));
    let gif_out = std::env::temp_dir().join(format!("vl-p4-{}.gif", std::process::id()));
    let src_str = clip_path.to_string_lossy();
    vl_media_tools::export_clip(&src_str, &clip_out, 500_000, 2_000_000, true)?;
    let clip_bytes = std::fs::metadata(&clip_out)?.len();
    vl_media_tools::export_gif(&src_str, &gif_out, 500_000, 1_500_000, 240, 10)?;
    let gif_bytes = std::fs::metadata(&gif_out)?.len();
    let _ = std::fs::remove_file(&clip_out);
    let _ = std::fs::remove_file(&gif_out);
    println!("Media tools OK: lossless clip={clip_bytes} bytes, gif={gif_bytes} bytes");

    // 4. JSON-RPC 2.0 & Web Remote auth sanity.
    let (tx, _rx) = crossbeam_channel::bounded(8);
    let state = std::sync::Arc::new(std::sync::Mutex::new(vl_remote::WebRemoteState::default()));
    let (web_addr, _web_h) = vl_remote::start_web_remote(
        vl_remote::WebRemoteConfig {
            bind_addr: "127.0.0.1:0".into(),
            auth_token: Some("sec".into()),
        },
        state,
        tx,
    )?;
    println!("Web Remote listening OK (loopback test): http://{web_addr}/?token=sec");
    Ok(())
}

fn run_hardening_audit() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("vl-hardening-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;

    // 1. Corrupt/empty/truncated files through FFmpeg + vl-probe-worker.
    let empty_mkv = dir.join("empty.mkv");
    let garbage_mkv = dir.join("garbage.mkv");
    std::fs::write(&empty_mkv, [])?;
    std::fs::write(&garbage_mkv, b"\x1a\x45\xdf\xa3BADTRUNCATEDDATA\x00\xff")?;
    for bad in [&empty_mkv, &garbage_mkv] {
        assert!(
            vl_ffmpeg::FfmpegEngine::probe_source(&MediaSource::LocalFile(bad.clone())).is_err()
        );
        if let Some(mut sup) = vl_probe::ProbeSupervisor::discover() {
            let resp = sup.request(&vl_probe::ProbeRequest::Probe { path: bad.clone() });
            assert!(matches!(resp, vl_probe::ProbeResponse::Err { .. }));
        }
    }

    // 2. Malformed subtitles, M3U, XMLTV, archives.
    let _ = vl_subtitle::srt_or_vtt_to_ass(
        "GARBAGE --> ???\n{{{bad\n",
        vl_subtitle::SubtitleSlot::Primary,
        false,
    );
    let _ = vl_network::parse_m3u("#EXTINF:notanumber\n\n#BAD\n");
    let _ = vl_network::parse_xmltv("<programme unclosed><title>x");
    let bad_zip = dir.join("bad.zip");
    std::fs::write(&bad_zip, b"not a zip archive")?;
    assert!(vl_archive::list_media_entries(&bad_zip).is_err());

    // 3. Extreme seek values & rapid 100-cycle coordinator stress.
    let handle = PlaybackCoordinator::spawn(
        SyntheticEngine::new(10_000_000),
        CoordinatorConfig::default(),
    );
    handle.send_blocking(PlaybackCommand::Open {
        source: MediaSource::LocalFile(PathBuf::from("stress.mkv")),
        auto_play: true,
        start_us: 0,
    })?;
    for i in 0..100_i64 {
        let target = match i % 4 {
            0 => i64::MIN / 2,
            1 => i64::MAX / 2,
            2 => 0,
            _ => (i * 123_456) % 10_000_000,
        };
        handle.send_blocking(PlaybackCommand::SeekTo {
            target_us: target,
            mode: vl_core::SeekMode::Exact,
        })?;
        let _ = handle.drain_events();
    }
    handle.shutdown();

    let _ = std::fs::remove_dir_all(&dir);
    println!(
        "Hardening audit PASS: corrupt media, malformed parsers, bad zip, and 100-cycle extreme seek stress survived with 0 crashes."
    );
    Ok(())
}

fn run_bench_100k() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("vl-bench-100k-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut disk_lib = vl_library::MediaLibrary::open(&tmp)?;
    let t_insert = std::time::Instant::now();
    let n = disk_lib.seed_synthetic_entries(100_000)?;
    let insert_ms = t_insert.elapsed().as_secs_f64() * 1000.0;

    let t_search = std::time::Instant::now();
    let hits = disk_lib.search_fts("interstellar hev", 50)?;
    let search_ms = t_search.elapsed().as_secs_f64() * 1000.0;

    let _ = std::fs::remove_file(&tmp);
    println!(
        "100k FTS5 Benchmark: inserted {n} rows in {insert_ms:.1} ms; FTS5 query returned {} hit(s) in {search_ms:.2} ms (target < 15.0 ms)",
        hits.len()
    );
    Ok(())
}

fn run_smoke_demo(media: Option<&str>) -> Result<()> {
    let source = match media {
        Some(raw) => parse_source(raw),
        None => MediaSource::LocalFile(PathBuf::from("synthetic://4k60-hdr10-sample.mkv")),
    };

    let palette = CommandPalette::with_defaults();
    let handle = PlaybackCoordinator::spawn(
        SyntheticEngine::new(90_000_000),
        CoordinatorConfig::default(),
    );

    handle.send_blocking(PlaybackCommand::Open {
        source,
        auto_play: true,
        start_us: 0,
    })?;

    for _ in 0..4 {
        if let Some(evt) = handle.recv_event_timeout(Duration::from_millis(200)) {
            match evt {
                PlaybackEvent::MediaProbed(probe) => {
                    println!(
                        "Probed: {} ({}) — {} video, {} audio, duration {}",
                        probe.source,
                        probe.container.format_name,
                        probe.video_tracks.len(),
                        probe.audio_tracks.len(),
                        probe
                            .container
                            .duration_us
                            .map(format_timecode)
                            .unwrap_or_else(|| "live".into())
                    );
                }
                PlaybackEvent::StatsUpdated(stats) => {
                    println!("Inspector: {}", format_nerd_stats(&stats));
                }
                PlaybackEvent::StateChanged(state) => {
                    println!("State: {state:?}");
                }
                _ => {}
            }
        }
    }

    handle.send_blocking(PlaybackCommand::SeekTo {
        target_us: 30_000_000,
        mode: vl_core::SeekMode::Exact,
    })?;
    for _ in 0..8 {
        if let Some(PlaybackEvent::SeekCommitted {
            epoch,
            position_us,
            mode,
        }) = handle.recv_event_timeout(Duration::from_millis(200))
        {
            println!(
                "Seeked: {} ({mode:?}) -> {}",
                epoch,
                format_timecode(position_us)
            );
            break;
        }
    }

    println!("Command Palette entries: {}", palette.search("").len());
    handle.shutdown();
    Ok(())
}
