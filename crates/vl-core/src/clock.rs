use crate::ids::SeekEpoch;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

/// Lock-free playback master clock updated by the real-time audio callback (or fallback timer).
///
/// Stores positions in signed microseconds (`i64`) so negative pre-roll PTS offsets are safe.
#[derive(Debug)]
pub struct MasterClock {
    pts_us: AtomicI64,
    epoch: AtomicU64,
    /// Epoch for which the audio pipeline has delivered its first post-seek decoded frame.
    anchored_epoch: AtomicU64,
    playing: AtomicBool,
    speed_bits: AtomicU64,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterClock {
    /// Initializes a paused clock at PTS 0, epoch 0, speed 1.0x.
    pub fn new() -> Self {
        Self {
            pts_us: AtomicI64::new(0),
            epoch: AtomicU64::new(0),
            anchored_epoch: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            speed_bits: AtomicU64::new(1.0_f64.to_bits()),
        }
    }

    /// Updates clock position only if `sample_epoch` matches the active epoch.
    /// Returns `true` if accepted or `false` if dropped as stale.
    pub fn update_if_current(&self, sample_epoch: SeekEpoch, pts_us: i64) -> bool {
        if self.epoch.load(Ordering::Acquire) != sample_epoch.0 {
            return false;
        }
        self.pts_us.store(pts_us.max(0), Ordering::Release);
        true
    }

    /// Forcefully resets the clock to a new seek target and epoch, clearing the anchored flag
    /// until the post-seek audio (or video-only) stream delivers its real timestamp.
    pub fn reset_for_seek(&self, new_epoch: SeekEpoch, target_pts_us: i64) {
        self.epoch.store(new_epoch.0, Ordering::Release);
        self.anchored_epoch.store(0, Ordering::Release);
        self.pts_us.store(target_pts_us.max(0), Ordering::Release);
    }

    /// Marks `sample_epoch` as anchored to a real decoded stream timestamp and snaps PTS to it.
    pub fn anchor_to_pts(&self, sample_epoch: SeekEpoch, actual_pts_us: i64) -> bool {
        if self.epoch.load(Ordering::Acquire) != sample_epoch.0 {
            return false;
        }
        self.pts_us.store(actual_pts_us.max(0), Ordering::Release);
        self.anchored_epoch.store(sample_epoch.0, Ordering::Release);
        true
    }

    /// Returns true once `epoch` has anchored to a real decoded audio/video timestamp.
    pub fn is_anchored(&self, epoch: SeekEpoch) -> bool {
        epoch.0 != 0 && self.anchored_epoch.load(Ordering::Acquire) == epoch.0
    }

    /// Reads the current `(epoch, pts_us)` pair consistently enough for frame scheduling.
    pub fn snapshot(&self) -> (SeekEpoch, i64) {
        let e1 = self.epoch.load(Ordering::Acquire);
        let pts = self.pts_us.load(Ordering::Acquire);
        let e2 = self.epoch.load(Ordering::Acquire);
        if e1 == e2 {
            (SeekEpoch(e1), pts)
        } else {
            (SeekEpoch(e2), self.pts_us.load(Ordering::Acquire))
        }
    }

    /// Returns the active seek epoch.
    pub fn epoch(&self) -> SeekEpoch {
        SeekEpoch(self.epoch.load(Ordering::Acquire))
    }

    /// Sets whether the clock is actively advancing.
    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    /// Returns whether the clock is actively advancing.
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    /// Sets playback rate clamped to `[0.1, 16.0]`.
    pub fn set_speed(&self, speed: f64) {
        let clamped = if speed.is_finite() {
            speed.clamp(0.1, 16.0)
        } else {
            1.0
        };
        self.speed_bits.store(clamped.to_bits(), Ordering::Release);
    }

    /// Returns the active playback rate.
    pub fn speed(&self) -> f64 {
        f64::from_bits(self.speed_bits.load(Ordering::Acquire))
    }
}

#[cfg(test)]
mod tests {
    use super::MasterClock;
    use crate::ids::SeekEpoch;

    #[test]
    fn stale_epoch_updates_are_rejected() {
        let clock = MasterClock::new();
        clock.reset_for_seek(SeekEpoch(3), 10_000_000);
        assert!(!clock.update_if_current(SeekEpoch(2), 1_000_000));
        assert_eq!(clock.snapshot(), (SeekEpoch(3), 10_000_000));
        assert!(clock.update_if_current(SeekEpoch(3), 10_040_000));
        assert_eq!(clock.snapshot(), (SeekEpoch(3), 10_040_000));
    }

    #[test]
    fn speed_is_clamped_and_handles_nan() {
        let clock = MasterClock::new();
        clock.set_speed(42.0);
        assert!((clock.speed() - 16.0).abs() < f64::EPSILON);
        clock.set_speed(0.01);
        assert!((clock.speed() - 0.1).abs() < f64::EPSILON);
        clock.set_speed(f64::NAN);
        assert!((clock.speed() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn anchor_tracks_epoch_and_clears_on_seek() {
        let clock = MasterClock::new();
        clock.reset_for_seek(SeekEpoch(2), 10_000_000);
        assert!(!clock.is_anchored(SeekEpoch(2)));
        assert!(!clock.anchor_to_pts(SeekEpoch(1), 5_000_000));
        assert!(clock.anchor_to_pts(SeekEpoch(2), 10_012_000));
        assert!(clock.is_anchored(SeekEpoch(2)));
        assert_eq!(clock.snapshot(), (SeekEpoch(2), 10_012_000));
        clock.reset_for_seek(SeekEpoch(3), 20_000_000);
        assert!(!clock.is_anchored(SeekEpoch(2)));
        assert!(!clock.is_anchored(SeekEpoch(3)));
    }
}
