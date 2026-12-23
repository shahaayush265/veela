//! Fast background audio waveform peak extraction for music/podcast seek bars.

use ffmpeg_next::format::{self, sample};
use ffmpeg_next::media::Type as MediaType;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{ChannelLayout, Packet, frame};
use std::path::Path;

/// Extracts `num_bars` normalized RMS amplitude peaks (`0.0..=1.0`) from a local audio/media file.
///
/// Caps total decode time cleanly so huge multi-hour files still complete quickly.
pub fn extract_waveform_peaks(path: &Path, num_bars: usize) -> Option<Vec<f32>> {
    let bars = num_bars.clamp(16, 256);
    let _ = ffmpeg_next::init();
    let mut ictx = format::input(path).ok()?;
    let duration_us = ictx.duration().max(0);
    let stream = ictx.streams().best(MediaType::Audio)?;
    let audio_idx = stream.index();
    let tb = stream.time_base();
    let ctx = ffmpeg_next::codec::context::Context::from_parameters(stream.parameters()).ok()?;
    let mut decoder = ctx.decoder().audio().ok()?;

    let mut swr = resampling::Context::get(
        decoder.format(),
        decoder.channel_layout(),
        decoder.rate(),
        format::Sample::F32(sample::Type::Packed),
        ChannelLayout::MONO,
        8_000,
    )
    .ok()?;

    let mut peaks = vec![0.0_f32; bars];
    let mut counts = vec![0_u64; bars];
    let mut pkt = Packet::empty();
    let mut decoded = frame::Audio::empty();
    let mut mono = frame::Audio::empty();
    let mut frames_seen = 0usize;

    while pkt.read(&mut ictx).is_ok() && frames_seen < 40_000 {
        if pkt.stream() != audio_idx {
            continue;
        }
        if decoder.send_packet(&pkt).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut decoded).is_ok() {
            frames_seen += 1;
            if swr.run(&decoded, &mut mono).is_err() || mono.samples() == 0 {
                continue;
            }
            let ts = decoded.timestamp().unwrap_or(0);
            let pts_us = if tb.denominator() > 0 {
                ((ts as i128 * tb.numerator() as i128 * 1_000_000_i128) / tb.denominator() as i128)
                    as i64
            } else {
                0
            };
            let bucket = if duration_us > 0 {
                (((pts_us.max(0) as f64) / (duration_us as f64)) * (bars as f64))
                    .floor()
                    .clamp(0.0, (bars - 1) as f64) as usize
            } else {
                frames_seen % bars
            };
            let samples = mono.plane::<f32>(0);
            let n = mono.samples().min(samples.len());
            let mut sum_sq = 0.0_f32;
            for &s in &samples[..n] {
                sum_sq += s * s;
            }
            let rms = (sum_sq / (n.max(1) as f32)).sqrt();
            peaks[bucket] += rms;
            counts[bucket] += 1;
        }
    }

    let mut max_val = 0.001_f32;
    for (p, &c) in peaks.iter_mut().zip(counts.iter()) {
        if c > 0 {
            *p /= c as f32;
        }
        if *p > max_val {
            max_val = *p;
        }
    }
    for p in &mut peaks {
        *p = (*p / max_val).clamp(0.08, 1.0);
    }
    Some(peaks)
}
