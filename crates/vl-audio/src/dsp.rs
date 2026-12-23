//! Zero-allocation real-time audio DSP: 18-band parametric peaking EQ (RBJ biquads),
//! night-mode dynamic compressor, and soft limiter.

use std::f32::consts::PI;

/// Center frequencies (Hz) for the 18-band parametric graphic equalizer.
pub const EQ_BANDS_HZ: [f32; 18] = [
    31.5, 50.0, 80.0, 125.0, 200.0, 315.0, 500.0, 800.0, 1_250.0, 2_000.0, 3_150.0, 5_000.0,
    8_000.0, 10_000.0, 12_000.0, 14_000.0, 15_000.0, 16_000.0,
];

/// Built-in equalizer presets matching classic cinema & studio curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqPreset {
    Flat,
    Cinema,
    VocalBoost,
    BassBoost,
    LateNight,
    Studio,
}

impl EqPreset {
    /// Ordered list for UI cycling / chips.
    pub const ALL: [EqPreset; 6] = [
        Self::Flat,
        Self::Cinema,
        Self::VocalBoost,
        Self::BassBoost,
        Self::LateNight,
        Self::Studio,
    ];

    /// Short display label.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::Cinema => "Cinema",
            Self::VocalBoost => "Vocal",
            Self::BassBoost => "Bass+",
            Self::LateNight => "Night",
            Self::Studio => "Studio",
        }
    }

    /// 18-band gain gains in decibels (`-12.0..=12.0`).
    pub const fn gains_db(self) -> [f32; 18] {
        match self {
            Self::Flat => [0.0; 18],
            Self::Cinema => [
                4.0, 4.5, 3.5, 1.5, 0.0, -0.5, -0.5, 0.0, 1.0, 2.0, 2.5, 2.0, 1.5, 1.5, 2.0, 2.0,
                1.5, 1.0,
            ],
            Self::VocalBoost => [
                -3.0, -2.5, -1.5, -0.5, 0.5, 1.5, 3.0, 4.5, 5.0, 4.5, 3.0, 1.5, 0.0, -1.0, -1.5,
                -2.0, -2.0, -2.0,
            ],
            Self::BassBoost => [
                7.0, 6.5, 5.5, 4.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                0.0, 0.0,
            ],
            Self::LateNight => [
                -4.0, -3.5, -2.5, -1.0, 0.5, 1.5, 2.5, 3.5, 3.5, 3.0, 2.0, 0.5, -1.0, -2.0, -3.0,
                -3.5, -4.0, -4.0,
            ],
            Self::Studio => [
                0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 0.5, 0.5, 0.5, 0.5,
                0.0, 0.0,
            ],
        }
    }

    /// Whether this preset enables the night-mode dynamic range compressor.
    pub const fn compressor_default(self) -> bool {
        matches!(self, Self::LateNight | Self::Cinema)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    fn peaking(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.05 || freq_hz >= sample_rate * 0.48 {
            return Self {
                b0: 1.0,
                b1: 0.0,
                b2: 0.0,
                a1: 0.0,
                a2: 0.0,
            };
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let omega = 2.0 * PI * freq_hz / sample_rate.max(8_000.0);
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, x: f32, c: &BiquadCoeffs) -> f32 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }
}

const MAX_CH: usize = 8;

/// Zero-allocation inline audio DSP processor safe for real-time OS audio callbacks.
#[derive(Debug, Clone)]
pub struct AudioDsp {
    sample_rate: f32,
    enabled: bool,
    compressor: bool,
    coeffs: [BiquadCoeffs; 18],
    states: [[BiquadState; MAX_CH]; 18],
    env: f32,
}

impl AudioDsp {
    /// Initializes a flat bypass DSP chain for `sample_rate_hz`.
    pub fn new(sample_rate_hz: u32) -> Self {
        let mut dsp = Self {
            sample_rate: sample_rate_hz.max(8_000) as f32,
            enabled: false,
            compressor: false,
            coeffs: [BiquadCoeffs::default(); 18],
            states: [[BiquadState::default(); MAX_CH]; 18],
            env: 0.0,
        };
        dsp.apply_gains(&[0.0; 18], false);
        dsp
    }

    /// Recomputes all 18 peaking biquad bands cleanly.
    pub fn apply_gains(&mut self, gains_db: &[f32; 18], compressor: bool) {
        self.enabled = gains_db.iter().any(|g| g.abs() >= 0.05);
        self.compressor = compressor;
        for (i, &freq) in EQ_BANDS_HZ.iter().enumerate() {
            self.coeffs[i] =
                BiquadCoeffs::peaking(self.sample_rate, freq, 2.2, gains_db[i].clamp(-12.0, 12.0));
        }
    }

    /// Applies a named preset in one shot.
    pub fn apply_preset(&mut self, preset: EqPreset) {
        self.apply_gains(&preset.gains_db(), preset.compressor_default());
    }

    /// Processes a single interleaved sample for `channel` (0..MAX_CH).
    #[inline]
    pub fn process_sample(&mut self, channel: usize, mut x: f32) -> f32 {
        if !x.is_finite() {
            x = 0.0;
        }
        let ch = channel.min(MAX_CH - 1);
        if self.enabled {
            for band in 0..18 {
                x = self.states[band][ch].process(x, &self.coeffs[band]);
            }
        }
        if self.compressor {
            let abs_x = x.abs();
            let coeff = if abs_x > self.env { 0.01 } else { 0.0005 };
            self.env += coeff * (abs_x - self.env);
            let gain = if self.env > 0.25 {
                (0.25 + (self.env - 0.25) * 0.35) / self.env
            } else {
                1.35 // gentle makeup boost for quiet dialogue
            };
            x *= gain;
        }
        // Soft limiter prevents hard digital clipping even under +12 dB EQ boosts.
        x.tanh()
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioDsp, EqPreset};

    #[test]
    fn dsp_preserves_bounded_output_and_applies_presets() {
        let mut dsp = AudioDsp::new(48_000);
        dsp.apply_preset(EqPreset::BassBoost);
        let mut peak = 0.0_f32;
        for i in 0..480 {
            let x = (i as f32 * 0.02).sin() * 0.9;
            let y = dsp.process_sample(0, x);
            peak = peak.max(y.abs());
        }
        assert!(peak > 0.1 && peak <= 1.0);
    }
}
