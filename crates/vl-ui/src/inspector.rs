use vl_core::NerdStats;

/// Formats live telemetry for CLI diagnostics or the Nerd Stats overlay.
pub fn format_nerd_stats(stats: &NerdStats) -> String {
    let mbps = (stats.bitrate_bps as f64) / 1_000_000.0;
    format!(
        "{}x{} @ {:.2} fps | video={} | audio={} | hw={:?} | zero-copy={} | hdr={} | presenter={:?} | drift={:+.2}ms | drops={} | {:.2} Mbps",
        stats.resolution.0,
        stats.resolution.1,
        stats.fps,
        stats.video_codec,
        stats.audio_codec,
        stats.hw_accel,
        stats.zero_copy_active,
        stats.hdr_active,
        stats.presenter_mode,
        stats.av_drift_ms,
        stats.dropped_frames,
        mbps,
    )
}
