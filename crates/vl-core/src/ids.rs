use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Unique identifier for an open media item within a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MediaId(pub u64);

/// Unique identifier for a stream/track inside a container or external sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TrackId(pub u32);

/// Monotonic generation token stamped on every packet, frame, subtitle event, and clock sample.
///
/// Any pipeline stage observing a stale `SeekEpoch` drops its payload immediately,
/// preventing post-seek flash frames and stale audio pops.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct SeekEpoch(pub u64);

impl fmt::Display for SeekEpoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "epoch#{}", self.0)
    }
}

/// Thread-safe monotonic generator for `SeekEpoch` tokens.
#[derive(Debug, Default)]
pub struct SeekEpochCounter(AtomicU64);

impl SeekEpochCounter {
    /// Creates a counter starting at epoch 0.
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Reads the current epoch without advancing it.
    pub fn current(&self) -> SeekEpoch {
        SeekEpoch(self.0.load(Ordering::Acquire))
    }

    /// Advances the epoch by one and returns the new token.
    pub fn advance(&self) -> SeekEpoch {
        SeekEpoch(self.0.fetch_add(1, Ordering::AcqRel) + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::SeekEpochCounter;

    #[test]
    fn epoch_advances_monotonically() {
        let counter = SeekEpochCounter::new();
        assert_eq!(counter.current().0, 0);
        let e1 = counter.advance();
        let e2 = counter.advance();
        assert!(e1 < e2);
        assert_eq!(counter.current(), e2);
    }
}
