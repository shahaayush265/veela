//! Real-time lock-free audio output built on `cpal` and `rtrb`.
//!
//! Guarantees zero allocations, zero mutexes, and zero syscalls inside the OS audio callback.
//! Applies smooth 5 ms gain ramps on pause/mute/underrun to eliminate clicks and pops.

pub mod dsp;

pub use dsp::{AudioDsp, EQ_BANDS_HZ, EqPreset};

use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use vl_core::{MasterClock, RvError, RvResult};

/// Lock-free SPSC sample ring buffer connecting decode/DSP to the real-time OS audio callback.
pub fn create_audio_ring(capacity_samples: usize) -> (Producer<f32>, Consumer<f32>) {
    RingBuffer::new(capacity_samples.max(2048))
}

/// VLC-style stereo channel routing applied lock-free in the real-time audio callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StereoMode {
    #[default]
    Stereo = 0,
    Mono = 1,
    SwapLR = 2,
    LeftOnly = 3,
    RightOnly = 4,
}

impl StereoMode {
    pub const ALL: [Self; 5] = [
        Self::Stereo,
        Self::Mono,
        Self::SwapLR,
        Self::LeftOnly,
        Self::RightOnly,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Stereo => "Stereo",
            Self::Mono => "Mono",
            Self::SwapLR => "Swap L/R",
            Self::LeftOnly => "Left",
            Self::RightOnly => "Right",
        }
    }

    fn from_usize(v: usize) -> Self {
        match v {
            1 => Self::Mono,
            2 => Self::SwapLR,
            3 => Self::LeftOnly,
            4 => Self::RightOnly,
            _ => Self::Stereo,
        }
    }
}

/// Active OS audio device geometry negotiated with `cpal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate_hz: u32,
    pub channels: u16,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            sample_rate_hz: 48_000,
            channels: 2,
        }
    }
}

/// Shared lock-free controls read inside the real-time audio callback.
#[derive(Debug)]
pub struct AudioControls {
    volume_bits: AtomicU32,
    muted: AtomicBool,
    playing: AtomicBool,
    /// Anchor PTS (microseconds) at the start of the current playback segment/seek.
    anchor_pts_us: AtomicI64,
    /// Active seek epoch stamped onto `anchor_pts_us`.
    anchor_epoch: AtomicU64,
    /// Total frames (per channel) played since the last anchor reset.
    frames_played: AtomicU64,
    /// Monotonic counter incremented when decode thread wants the ring drained on seek.
    flush_generation: AtomicU64,
    /// Last `flush_generation` already observed and drained by the real-time audio callback.
    seen_flush_generation: AtomicU64,
    /// Active EQ preset index (`0..EqPreset::ALL.len()`).
    eq_preset_idx: AtomicUsize,
    /// Custom 18-band gains (`-12.0..=12.0` dB) encoded as `f32::to_bits()`.
    eq_band_bits: [AtomicU32; 18],
    /// Incremented whenever any EQ band or preset changes (lock-free RT callback sync).
    eq_generation: AtomicU64,
    /// Night-mode dynamic compressor override.
    compressor_enabled: AtomicBool,
    /// Stereo routing mode (`StereoMode as usize`).
    stereo_mode: AtomicUsize,
}

impl Default for AudioControls {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioControls {
    pub fn new() -> Self {
        Self {
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            anchor_pts_us: AtomicI64::new(0),
            anchor_epoch: AtomicU64::new(0),
            frames_played: AtomicU64::new(0),
            flush_generation: AtomicU64::new(0),
            seen_flush_generation: AtomicU64::new(0),
            eq_preset_idx: AtomicUsize::new(0),
            eq_band_bits: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            eq_generation: AtomicU64::new(0),
            compressor_enabled: AtomicBool::new(false),
            stereo_mode: AtomicUsize::new(0),
        }
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Release);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Acquire))
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    /// Re-anchors the sample clock after open or seek and signals the callback to drop stale samples.
    pub fn reset_anchor(&self, epoch: u64, pts_us: i64) {
        self.anchor_epoch.store(epoch, Ordering::Release);
        self.anchor_pts_us.store(pts_us.max(0), Ordering::Release);
        self.frames_played.store(0, Ordering::Release);
        self.flush_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Updates anchor PTS when the first post-seek decoded audio frame arrives and anchors `clock`.
    pub fn set_first_frame_pts(&self, clock: &MasterClock, epoch: u64, pts_us: i64) {
        if self.anchor_epoch.load(Ordering::Acquire) == epoch {
            self.anchor_pts_us.store(pts_us.max(0), Ordering::Release);
            self.frames_played.store(0, Ordering::Release);
            let _ = clock.anchor_to_pts(vl_core::SeekEpoch(epoch), pts_us.max(0));
        }
    }

    /// Shifts `anchor_pts_us` live for instant audio sync delay adjustments without flushing.
    pub fn shift_anchor_us(&self, delta_us: i64) {
        if delta_us != 0 {
            self.anchor_pts_us.fetch_add(delta_us, Ordering::AcqRel);
        }
    }

    pub fn flush_generation(&self) -> u64 {
        self.flush_generation.load(Ordering::Acquire)
    }

    /// Returns true once the audio callback has drained samples from the latest seek/reset.
    pub fn is_flushed(&self) -> bool {
        self.seen_flush_generation.load(Ordering::Acquire)
            == self.flush_generation.load(Ordering::Acquire)
    }

    /// Re-anchors `(anchor_pts_us, frames_played = 0)` so mid-stream speed changes never jump PTS.
    pub fn reanchor_for_speed(&self, clock: &MasterClock, new_speed: f64) {
        let (epoch, pts) = clock.snapshot();
        if self.anchor_epoch.load(Ordering::Acquire) == epoch.0 {
            self.anchor_pts_us.store(pts.max(0), Ordering::Release);
            self.frames_played.store(0, Ordering::Release);
        }
        clock.set_speed(new_speed);
    }

    fn mark_flushed(&self, flush_gen: u64) {
        self.seen_flush_generation
            .store(flush_gen, Ordering::Release);
    }

    /// Selects one of `EqPreset::ALL` lock-free (takes effect in `< 10 ms`).
    pub fn set_eq_preset(&self, preset: EqPreset) {
        if let Some(idx) = EqPreset::ALL.iter().position(|p| *p == preset) {
            self.eq_preset_idx.store(idx, Ordering::Release);
            let gains = preset.gains_db();
            for (i, &g) in gains.iter().enumerate() {
                self.eq_band_bits[i].store(g.clamp(-12.0, 12.0).to_bits(), Ordering::Release);
            }
            self.compressor_enabled
                .store(preset.compressor_default(), Ordering::Release);
            self.eq_generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Sets a single EQ band gain (`-12.0..=12.0` dB) lock-free in real time.
    pub fn set_eq_band(&self, band: usize, gain_db: f32) {
        if let Some(slot) = self.eq_band_bits.get(band) {
            slot.store(gain_db.clamp(-12.0, 12.0).to_bits(), Ordering::Release);
            self.eq_generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Applies an arbitrary 18-band EQ curve lock-free.
    pub fn set_eq_gains(&self, gains_db: &[f32; 18]) {
        for (i, &g) in gains_db.iter().enumerate() {
            self.eq_band_bits[i].store(g.clamp(-12.0, 12.0).to_bits(), Ordering::Release);
        }
        self.eq_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Reads the current 18-band EQ gains (dB).
    pub fn eq_gains(&self) -> [f32; 18] {
        std::array::from_fn(|i| f32::from_bits(self.eq_band_bits[i].load(Ordering::Acquire)))
    }

    /// Returns the active EQ preset.
    pub fn eq_preset(&self) -> EqPreset {
        let idx = self.eq_preset_idx.load(Ordering::Acquire);
        EqPreset::ALL.get(idx).copied().unwrap_or(EqPreset::Flat)
    }

    /// Toggles the night-mode dynamic range compressor lock-free.
    pub fn set_compressor(&self, enabled: bool) {
        self.compressor_enabled.store(enabled, Ordering::Release);
        self.eq_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Returns whether night-mode compression is active.
    pub fn is_compressor_enabled(&self) -> bool {
        self.compressor_enabled.load(Ordering::Acquire)
    }

    /// Sets VLC-style stereo channel routing lock-free.
    pub fn set_stereo_mode(&self, mode: StereoMode) {
        self.stereo_mode.store(mode as usize, Ordering::Release);
    }

    /// Returns the active stereo channel routing mode.
    pub fn stereo_mode(&self) -> StereoMode {
        StereoMode::from_usize(self.stereo_mode.load(Ordering::Acquire))
    }
}

/// Real-time audio callback kernel (unit-testable without hardware).
#[derive(Debug)]
struct RenderKernel {
    consumer: Consumer<f32>,
    controls: Arc<AudioControls>,
    clock: Arc<MasterClock>,
    format: AudioFormat,
    current_gain: f32,
    gain_step: f32,
    seen_flush: u64,
    dsp: AudioDsp,
    seen_eq_gen: u64,
}

impl RenderKernel {
    fn new(
        consumer: Consumer<f32>,
        controls: Arc<AudioControls>,
        clock: Arc<MasterClock>,
        format: AudioFormat,
    ) -> Self {
        let fade_samples = (format.sample_rate_hz as f32 * 0.005).max(1.0);
        let seen_flush = controls.flush_generation();
        let dsp = AudioDsp::new(format.sample_rate_hz);
        Self {
            consumer,
            controls,
            clock,
            format,
            current_gain: 0.0,
            gain_step: 1.0 / fade_samples,
            seen_flush,
            dsp,
            seen_eq_gen: 0,
        }
    }

    fn fill(&mut self, output: &mut [f32]) {
        let eq_gen = self.controls.eq_generation.load(Ordering::Acquire);
        if eq_gen != self.seen_eq_gen {
            self.seen_eq_gen = eq_gen;
            let gains = self.controls.eq_gains();
            let comp = self.controls.compressor_enabled.load(Ordering::Acquire);
            self.dsp.apply_gains(&gains, comp);
        }

        let flush_gen = self.controls.flush_generation();
        if flush_gen != self.seen_flush {
            self.seen_flush = flush_gen;
            while self.consumer.pop().is_ok() {}
            self.current_gain = 0.0;
            self.controls.mark_flushed(flush_gen);
        }

        let channels = usize::from(self.format.channels.max(1));
        let target_gain = if self.controls.is_playing() && !self.controls.is_muted() {
            self.controls.volume()
        } else {
            0.0
        };

        if !self.controls.is_playing() {
            // Smoothly ramp out to silence while retaining queued audio frames.
            for frame in output.chunks_mut(channels) {
                self.current_gain = step_gain(self.current_gain, 0.0, self.gain_step);
                for sample in frame {
                    *sample = 0.0;
                }
            }
            return;
        }

        let mut frames_consumed: u64 = 0;
        for frame in output.chunks_mut(channels) {
            if self.consumer.slots() < channels {
                self.current_gain = step_gain(self.current_gain, 0.0, self.gain_step);
                for sample in frame {
                    *sample = 0.0;
                }
                continue;
            }
            self.current_gain = step_gain(self.current_gain, target_gain, self.gain_step);
            let gain = self.current_gain;
            for (ch, sample) in frame.iter_mut().enumerate() {
                let raw = self.consumer.pop().unwrap_or(0.0);
                *sample = self.dsp.process_sample(ch, raw * gain);
            }
            if frame.len() >= 2 {
                match StereoMode::from_usize(self.controls.stereo_mode.load(Ordering::Acquire)) {
                    StereoMode::Stereo => {}
                    StereoMode::Mono => {
                        let m = 0.5 * (frame[0] + frame[1]);
                        frame[0] = m;
                        frame[1] = m;
                    }
                    StereoMode::SwapLR => frame.swap(0, 1),
                    StereoMode::LeftOnly => frame[1] = frame[0],
                    StereoMode::RightOnly => frame[0] = frame[1],
                }
            }
            frames_consumed += 1;
        }

        if frames_consumed > 0 && self.controls.flush_generation() == self.seen_flush {
            let total = self
                .controls
                .frames_played
                .fetch_add(frames_consumed, Ordering::AcqRel)
                + frames_consumed;
            let epoch = vl_core::SeekEpoch(self.controls.anchor_epoch.load(Ordering::Acquire));
            let anchor = self.controls.anchor_pts_us.load(Ordering::Acquire);
            let speed = self.clock.speed();
            let elapsed_us = ((total as f64 / f64::from(self.format.sample_rate_hz.max(1)))
                * 1_000_000.0
                * speed)
                .round() as i64;
            if self.controls.flush_generation() == self.seen_flush {
                let _ = self
                    .clock
                    .update_if_current(epoch, anchor.saturating_add(elapsed_us));
            }
        }
    }
}

#[inline]
fn step_gain(current: f32, target: f32, max_step: f32) -> f32 {
    let diff = target - current;
    if diff.abs() <= max_step {
        target
    } else {
        current + diff.signum() * max_step
    }
}

/// Active OS audio output stream owned by `vl-engine` / `vl-app`.
#[cfg(feature = "cpal-output")]
pub struct AudioOutput {
    _stream: cpal::Stream,
    format: AudioFormat,
    controls: Arc<AudioControls>,
}

#[cfg(feature = "cpal-output")]
impl std::fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioOutput")
            .field("format", &self.format)
            .field("controls", &self.controls)
            .finish()
    }
}

#[cfg(feature = "cpal-output")]
impl AudioOutput {
    /// Opens the system default output device and returns `(output, ring_producer)`.
    pub fn open_default(clock: Arc<MasterClock>) -> RvResult<(Self, Producer<f32>)> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(RvError::BackendUnavailable {
                backend: "cpal",
                reason: "no default audio output device found",
            })?;
        let supported = device
            .default_output_config()
            .map_err(|e| RvError::InvalidOperation(format!("audio config failed: {e}")))?;

        let format = AudioFormat {
            sample_rate_hz: supported.sample_rate(),
            channels: supported.channels(),
        };
        let stream_config: cpal::StreamConfig = supported.into();
        let capacity = (format.sample_rate_hz as usize) * usize::from(format.channels.max(1));
        let (producer, consumer) = create_audio_ring(capacity);
        let controls = Arc::new(AudioControls::new());
        let mut kernel = RenderKernel::new(consumer, Arc::clone(&controls), clock, format);

        let stream = device
            .build_output_stream(
                stream_config,
                move |data: &mut [f32], _| {
                    kernel.fill(data);
                },
                |err| {
                    tracing::warn!(error = %err, "audio output stream error");
                },
                None,
            )
            .map_err(|e| RvError::InvalidOperation(format!("failed to build audio stream: {e}")))?;

        stream
            .play()
            .map_err(|e| RvError::InvalidOperation(format!("failed to start audio stream: {e}")))?;

        tracing::info!(
            sample_rate_hz = format.sample_rate_hz,
            channels = format.channels,
            "audio output stream active"
        );

        Ok((
            Self {
                _stream: stream,
                format,
                controls,
            },
            producer,
        ))
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    pub fn controls(&self) -> &Arc<AudioControls> {
        &self.controls
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioControls, AudioFormat, RenderKernel, create_audio_ring};
    use std::sync::Arc;
    use vl_core::{MasterClock, SeekEpoch};

    #[test]
    fn ring_buffer_transfers_samples_lock_free() {
        let (mut prod, mut cons) = create_audio_ring(2048);
        prod.push(0.25).unwrap();
        prod.push(-0.5).unwrap();
        assert_eq!(cons.pop().unwrap(), 0.25);
        assert_eq!(cons.pop().unwrap(), -0.5);
    }

    #[test]
    fn render_kernel_ramps_and_advances_clock() {
        let (mut prod, cons) = create_audio_ring(4096);
        for _ in 0..960 {
            prod.push(0.5).unwrap();
        }
        let controls = Arc::new(AudioControls::new());
        controls.reset_anchor(1, 1_000_000);
        controls.set_playing(true);
        controls.set_volume(1.0);
        let clock = Arc::new(MasterClock::new());
        clock.reset_for_seek(SeekEpoch(1), 1_000_000);
        clock.set_playing(true);

        let mut kernel = RenderKernel::new(
            cons,
            Arc::clone(&controls),
            Arc::clone(&clock),
            AudioFormat {
                sample_rate_hz: 48_000,
                channels: 2,
            },
        );
        let mut out = vec![0.0_f32; 960];
        kernel.fill(&mut out);
        // Smooth ramp-in: first sample quieter than final sample.
        assert!(out[0].abs() < out[959].abs());
        // 480 stereo frames @ 48 kHz = 10_000 us.
        let (epoch, pts) = clock.snapshot();
        assert_eq!(epoch, SeekEpoch(1));
        assert_eq!(pts, 1_010_000);
    }

    #[test]
    fn flush_generation_drops_stale_samples() {
        let (mut prod, cons) = create_audio_ring(4096);
        for _ in 0..100 {
            prod.push(0.9).unwrap();
        }
        let controls = Arc::new(AudioControls::new());
        controls.set_playing(true);
        let clock = Arc::new(MasterClock::new());
        let mut kernel =
            RenderKernel::new(cons, Arc::clone(&controls), clock, AudioFormat::default());
        controls.reset_anchor(2, 5_000_000);
        assert!(!controls.is_flushed());
        let mut out = vec![1.0_f32; 64];
        kernel.fill(&mut out);
        assert!(controls.is_flushed());
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn reanchor_for_speed_preserves_current_pts() {
        let controls = Arc::new(AudioControls::new());
        let clock = Arc::new(MasterClock::new());
        controls.reset_anchor(1, 2_000_000);
        clock.reset_for_seek(SeekEpoch(1), 2_500_000);
        controls.reanchor_for_speed(&clock, 2.0);
        assert!((clock.speed() - 2.0).abs() < f64::EPSILON);
        assert_eq!(clock.snapshot(), (SeekEpoch(1), 2_500_000));
    }
}
