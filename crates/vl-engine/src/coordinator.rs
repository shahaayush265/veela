use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use vl_core::ids::SeekEpochCounter;
use vl_core::{
    MasterClock, MediaEngine, PlaybackCommand, PlaybackEvent, PlaybackSnapshot, PlaybackState,
    RvError, RvResult, SeekMode,
};

/// Queue sizing and polling parameters for `PlaybackCoordinator`.
#[derive(Debug, Clone, Copy)]
pub struct CoordinatorConfig {
    pub command_capacity: usize,
    pub event_capacity: usize,
    pub tick_interval: Duration,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            command_capacity: 128,
            event_capacity: 256,
            tick_interval: Duration::from_millis(16),
        }
    }
}

/// Non-blocking UI-facing handle to the background playback coordinator thread.
#[derive(Debug)]
pub struct PlaybackHandle {
    cmd_tx: crossbeam_channel::Sender<PlaybackCommand>,
    event_rx: crossbeam_channel::Receiver<PlaybackEvent>,
    clock: Arc<MasterClock>,
    thread: Option<JoinHandle<()>>,
}

impl PlaybackHandle {
    /// Sends a command without blocking the UI thread if possible.
    pub fn send(&self, cmd: PlaybackCommand) -> RvResult<()> {
        self.cmd_tx.try_send(cmd).map_err(|_| RvError::Disconnected)
    }

    /// Sends a command waiting for space (used in tests or shutdown).
    pub fn send_blocking(&self, cmd: PlaybackCommand) -> RvResult<()> {
        self.cmd_tx.send(cmd).map_err(|_| RvError::Disconnected)
    }

    /// Drains all currently queued events without blocking the UI thread.
    pub fn drain_events(&self) -> Vec<PlaybackEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    /// Blocks up to `timeout` for the next event (useful in CLI/tests).
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<PlaybackEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }

    /// Shared lock-free master clock.
    pub fn clock(&self) -> &Arc<MasterClock> {
        &self.clock
    }

    /// Clones the bounded command sender for external control surfaces (e.g., MPRIS2, IPC).
    pub fn command_sender(&self) -> crossbeam_channel::Sender<PlaybackCommand> {
        self.cmd_tx.clone()
    }

    /// Requests a clean shutdown and joins the coordinator thread.
    pub fn shutdown(mut self) {
        let _ = self.cmd_tx.send(PlaybackCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PlaybackHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns and owns the dedicated off-UI-thread playback coordinator loop.
#[derive(Debug)]
pub struct PlaybackCoordinator;

impl PlaybackCoordinator {
    /// Starts the coordinator thread driving `engine` with a newly allocated `MasterClock`.
    pub fn spawn<E: MediaEngine + 'static>(engine: E, config: CoordinatorConfig) -> PlaybackHandle {
        Self::spawn_with_clock(engine, Arc::new(MasterClock::new()), config)
    }

    /// Starts the coordinator thread sharing an existing `MasterClock` across engine, audio, and presenter.
    pub fn spawn_with_clock<E: MediaEngine + 'static>(
        mut engine: E,
        clock: Arc<MasterClock>,
        config: CoordinatorConfig,
    ) -> PlaybackHandle {
        let (cmd_tx, cmd_rx) = crossbeam_channel::bounded(config.command_capacity);
        let (event_tx, event_rx) = crossbeam_channel::bounded(config.event_capacity);
        let clock_worker = Arc::clone(&clock);

        let thread = thread::Builder::new()
            .name("vl-coordinator".into())
            .spawn(move || {
                let epochs = SeekEpochCounter::new();
                let mut snap = PlaybackSnapshot::default();
                let emit = |evt: PlaybackEvent| {
                    let _ = event_tx.try_send(evt);
                };

                tracing::debug!(engine = engine.name(), "playback coordinator started");

                loop {
                    match cmd_rx.recv_timeout(config.tick_interval) {
                        Ok(PlaybackCommand::Shutdown) => {
                            let _ = engine.stop();
                            clock_worker.set_playing(false);
                            snap.state = PlaybackState::Idle;
                            emit(PlaybackEvent::StateChanged(snap.state));
                            break;
                        }
                        Ok(cmd) => {
                            handle_command(
                                cmd,
                                &mut engine,
                                &epochs,
                                &clock_worker,
                                &mut snap,
                                &emit,
                            );
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                            let _ = engine.stop();
                            break;
                        }
                    }

                    if snap.state == PlaybackState::Playing
                        && let Some(pos_us) = engine.poll_position_us()
                    {
                        if snap.ab_loop.is_active()
                            && let (Some(a), Some(b)) = (snap.ab_loop.start_us, snap.ab_loop.end_us)
                            && pos_us >= b
                        {
                            let new_epoch = epochs.advance();
                            if let Ok(actual) = engine.seek(new_epoch, a, SeekMode::Exact) {
                                clock_worker.reset_for_seek(new_epoch, actual);
                                snap.epoch = new_epoch;
                                snap.position_us = actual;
                                emit(PlaybackEvent::SeekCommitted {
                                    epoch: new_epoch,
                                    position_us: actual,
                                    mode: SeekMode::Exact,
                                });
                                continue;
                            }
                        }

                        let accepted = if engine.owns_clock() {
                            clock_worker.epoch() == snap.epoch
                        } else {
                            clock_worker.update_if_current(snap.epoch, pos_us)
                        };
                        if accepted {
                            snap.position_us = pos_us;
                            emit(PlaybackEvent::PositionUpdated {
                                epoch: snap.epoch,
                                position_us: pos_us,
                                buffered_until_us: snap.buffered_until_us,
                            });
                        }

                        if let Some(dur) = snap.duration_us
                            && pos_us >= dur
                        {
                            snap.state = PlaybackState::Ended;
                            clock_worker.set_playing(false);
                            emit(PlaybackEvent::StateChanged(PlaybackState::Ended));
                        }
                    }
                }
            })
            .expect("failed to spawn vl-coordinator thread");

        PlaybackHandle {
            cmd_tx,
            event_rx,
            clock,
            thread: Some(thread),
        }
    }
}

fn handle_command<E: MediaEngine>(
    cmd: PlaybackCommand,
    engine: &mut E,
    epochs: &SeekEpochCounter,
    clock: &MasterClock,
    snap: &mut PlaybackSnapshot,
    emit: &impl Fn(PlaybackEvent),
) {
    match cmd {
        PlaybackCommand::Open {
            source,
            auto_play,
            start_us,
        } => {
            snap.state = PlaybackState::Probing;
            emit(PlaybackEvent::StateChanged(snap.state));
            let new_epoch = epochs.advance();
            clock.reset_for_seek(new_epoch, start_us.max(0));
            match engine.open(&source) {
                Ok(probe) => {
                    snap.epoch = new_epoch;
                    snap.duration_us = probe.container.duration_us;
                    snap.active_video_track = probe.video_tracks.first().map(|t| t.id);
                    snap.active_audio_track = probe.audio_tracks.first().map(|t| t.id);
                    snap.active_subtitle_track = None;
                    snap.secondary_subtitle_track = None;
                    snap.ab_loop.start_us = None;
                    snap.ab_loop.end_us = None;
                    snap.probe = Some(probe.clone());
                    snap.last_error = None;
                    clock.reset_for_seek(new_epoch, start_us.max(0));
                    emit(PlaybackEvent::MediaProbed(Box::new(probe)));

                    if start_us > 0 {
                        let seek_epoch = epochs.advance();
                        if let Ok(actual) = engine.seek(seek_epoch, start_us, SeekMode::Exact) {
                            clock.reset_for_seek(seek_epoch, actual);
                            snap.epoch = seek_epoch;
                            snap.position_us = actual;
                        }
                    } else {
                        snap.position_us = 0;
                    }

                    if auto_play && engine.play().is_ok() {
                        snap.state = PlaybackState::Playing;
                        clock.set_playing(true);
                    } else {
                        snap.state = PlaybackState::Ready;
                        clock.set_playing(false);
                    }
                    emit(PlaybackEvent::StateChanged(snap.state));
                    emit(PlaybackEvent::StatsUpdated(Box::new(engine.stats())));
                }
                Err(err) => {
                    snap.state = PlaybackState::Failed;
                    snap.last_error = Some(err.to_string());
                    clock.set_playing(false);
                    emit(PlaybackEvent::Error(err.to_string()));
                    emit(PlaybackEvent::StateChanged(snap.state));
                }
            }
        }
        PlaybackCommand::Play => {
            if !matches!(
                snap.state,
                PlaybackState::Ready | PlaybackState::Paused | PlaybackState::Ended
            ) {
                return;
            }
            if snap.state == PlaybackState::Ended {
                let new_epoch = epochs.advance();
                if let Ok(actual) = engine.seek(new_epoch, 0, SeekMode::Exact) {
                    clock.reset_for_seek(new_epoch, actual);
                    snap.epoch = new_epoch;
                    snap.position_us = actual;
                    emit(PlaybackEvent::SeekCommitted {
                        epoch: new_epoch,
                        position_us: actual,
                        mode: SeekMode::Exact,
                    });
                }
            }
            if let Err(err) = engine.play() {
                emit(PlaybackEvent::Error(err.to_string()));
                return;
            }
            snap.state = PlaybackState::Playing;
            clock.set_playing(true);
            emit(PlaybackEvent::StateChanged(snap.state));
        }
        PlaybackCommand::Pause => {
            if snap.state == PlaybackState::Playing {
                if let Err(err) = engine.pause() {
                    emit(PlaybackEvent::Error(err.to_string()));
                    return;
                }
                snap.state = PlaybackState::Paused;
                clock.set_playing(false);
                emit(PlaybackEvent::StateChanged(snap.state));
            }
        }
        PlaybackCommand::TogglePlayPause => {
            let next = if snap.state == PlaybackState::Playing {
                PlaybackCommand::Pause
            } else {
                PlaybackCommand::Play
            };
            handle_command(next, engine, epochs, clock, snap, emit);
        }
        PlaybackCommand::Stop => {
            let _ = engine.stop();
            let new_epoch = epochs.advance();
            clock.reset_for_seek(new_epoch, 0);
            clock.set_playing(false);
            snap.epoch = new_epoch;
            snap.position_us = 0;
            snap.state = PlaybackState::Idle;
            emit(PlaybackEvent::StateChanged(snap.state));
        }
        PlaybackCommand::SeekTo { target_us, mode } => {
            if matches!(
                snap.state,
                PlaybackState::Idle | PlaybackState::Probing | PlaybackState::Failed
            ) {
                return;
            }
            let clamped = clamp_target(target_us, snap.duration_us);
            let new_epoch = epochs.advance();
            match engine.seek(new_epoch, clamped, mode) {
                Ok(actual) => {
                    clock.reset_for_seek(new_epoch, actual);
                    snap.epoch = new_epoch;
                    snap.position_us = actual;
                    if snap.state == PlaybackState::Ended
                        && snap
                            .duration_us
                            .is_none_or(|dur| actual < dur.saturating_sub(100_000))
                    {
                        snap.state = PlaybackState::Paused;
                        clock.set_playing(false);
                        emit(PlaybackEvent::StateChanged(snap.state));
                    }
                    emit(PlaybackEvent::SeekCommitted {
                        epoch: new_epoch,
                        position_us: actual,
                        mode,
                    });
                }
                Err(err) => emit(PlaybackEvent::Error(err.to_string())),
            }
        }
        PlaybackCommand::SeekRelative { delta_us, mode } => {
            // Pull the latest real-time clock position when playing so rapid/delayed ticks
            // don't compute the relative offset against a stale snapshot.
            if snap.state == PlaybackState::Playing
                && let Some(live_us) = engine.poll_position_us()
            {
                snap.position_us = live_us;
            }
            let target = snap.position_us.saturating_add(delta_us);
            handle_command(
                PlaybackCommand::SeekTo {
                    target_us: target,
                    mode,
                },
                engine,
                epochs,
                clock,
                snap,
                emit,
            );
        }
        PlaybackCommand::StepFrame { forward } => {
            let new_epoch = epochs.advance();
            match engine.step_frame(new_epoch, forward) {
                Ok(actual) => {
                    clock.reset_for_seek(new_epoch, actual);
                    clock.set_playing(false);
                    snap.epoch = new_epoch;
                    snap.position_us = actual;
                    snap.state = PlaybackState::Paused;
                    emit(PlaybackEvent::StateChanged(snap.state));
                    emit(PlaybackEvent::SeekCommitted {
                        epoch: new_epoch,
                        position_us: actual,
                        mode: SeekMode::Exact,
                    });
                }
                Err(err) => emit(PlaybackEvent::Error(err.to_string())),
            }
        }
        PlaybackCommand::SetVolume(vol) => {
            let clamped = vol.clamp(0.0, 2.0);
            if engine.set_volume(clamped, snap.muted).is_ok() {
                snap.volume = clamped;
                emit(PlaybackEvent::VolumeChanged {
                    volume: snap.volume,
                    muted: snap.muted,
                });
            }
        }
        PlaybackCommand::SetMuted(muted) => {
            if engine.set_volume(snap.volume, muted).is_ok() {
                snap.muted = muted;
                emit(PlaybackEvent::VolumeChanged {
                    volume: snap.volume,
                    muted: snap.muted,
                });
            }
        }
        PlaybackCommand::ToggleMute => {
            handle_command(
                PlaybackCommand::SetMuted(!snap.muted),
                engine,
                epochs,
                clock,
                snap,
                emit,
            );
        }
        PlaybackCommand::SetSpeed(speed) => {
            let clamped = if speed.is_finite() {
                speed.clamp(0.1, 16.0)
            } else {
                1.0
            };
            if engine.set_speed(clamped).is_ok() {
                clock.set_speed(clamped);
                snap.speed = clamped;
                emit(PlaybackEvent::SpeedChanged(clamped));
            }
        }
        PlaybackCommand::SetAudioDelayMs(ms) => {
            snap.audio_delay_ms = ms;
            let _ = engine.set_audio_delay_ms(ms);
            emit(PlaybackEvent::AudioDelayChanged(ms));
        }
        PlaybackCommand::SetSubtitleDelayMs(ms) => {
            snap.subtitle_delay_ms = ms;
            emit(PlaybackEvent::SubtitleDelayChanged(ms));
        }
        PlaybackCommand::SelectVideoTrack(track) => {
            if matches!(snap.state, PlaybackState::Idle | PlaybackState::Failed) {
                return;
            }
            let new_epoch = epochs.advance();
            clock.reset_for_seek(new_epoch, snap.position_us);
            snap.epoch = new_epoch;
            match engine.set_video_track(track) {
                Ok(()) => snap.active_video_track = track,
                Err(err) => emit(PlaybackEvent::Error(err.to_string())),
            }
        }
        PlaybackCommand::SelectAudioTrack(track) => {
            if matches!(snap.state, PlaybackState::Idle | PlaybackState::Failed) {
                return;
            }
            let new_epoch = epochs.advance();
            clock.reset_for_seek(new_epoch, snap.position_us);
            snap.epoch = new_epoch;
            match engine.set_audio_track(track) {
                Ok(()) => {
                    snap.active_audio_track = track;
                    emit(PlaybackEvent::TracksChanged {
                        audio: snap.active_audio_track,
                        subtitle: snap.active_subtitle_track,
                        secondary_subtitle: snap.secondary_subtitle_track,
                    });
                }
                Err(err) => emit(PlaybackEvent::Error(err.to_string())),
            }
        }
        PlaybackCommand::SelectSubtitleTrack(track) => {
            if engine.set_subtitle_track(track, false).is_ok() {
                snap.active_subtitle_track = track;
                emit(PlaybackEvent::TracksChanged {
                    audio: snap.active_audio_track,
                    subtitle: snap.active_subtitle_track,
                    secondary_subtitle: snap.secondary_subtitle_track,
                });
            }
        }
        PlaybackCommand::SelectSecondarySubtitleTrack(track) => {
            if engine.set_subtitle_track(track, true).is_ok() {
                snap.secondary_subtitle_track = track;
                emit(PlaybackEvent::TracksChanged {
                    audio: snap.active_audio_track,
                    subtitle: snap.active_subtitle_track,
                    secondary_subtitle: snap.secondary_subtitle_track,
                });
            }
        }
        PlaybackCommand::LoadExternalSubtitle(path) => {
            emit(PlaybackEvent::Error(format!(
                "external subtitle loading arrives in Phase 2 (vl-subtitle): {}",
                path.display()
            )));
        }
        PlaybackCommand::SetAbLoopStart => {
            snap.ab_loop.start_us = Some(snap.position_us);
            emit(PlaybackEvent::AbLoopChanged {
                start_us: snap.ab_loop.start_us,
                end_us: snap.ab_loop.end_us,
            });
        }
        PlaybackCommand::SetAbLoopEnd => {
            snap.ab_loop.end_us = Some(snap.position_us);
            emit(PlaybackEvent::AbLoopChanged {
                start_us: snap.ab_loop.start_us,
                end_us: snap.ab_loop.end_us,
            });
        }
        PlaybackCommand::ClearAbLoop => {
            snap.ab_loop.start_us = None;
            snap.ab_loop.end_us = None;
            emit(PlaybackEvent::AbLoopChanged {
                start_us: None,
                end_us: None,
            });
        }
        PlaybackCommand::Shutdown => {}
    }
}

fn clamp_target(target_us: i64, duration_us: Option<i64>) -> i64 {
    let min_clamped = target_us.max(0);
    match duration_us {
        Some(dur) => min_clamped.min(dur),
        None => min_clamped,
    }
}

#[cfg(test)]
mod tests {
    use super::{CoordinatorConfig, PlaybackCoordinator};
    use crate::synthetic::SyntheticEngine;
    use std::path::PathBuf;
    use std::time::Duration;
    use vl_core::{MediaSource, PlaybackCommand, PlaybackEvent, PlaybackState, SeekMode};

    #[test]
    fn open_seek_step_and_shutdown_fences_epoch() {
        let engine = SyntheticEngine::new(120_000_000);
        let handle = PlaybackCoordinator::spawn(engine, CoordinatorConfig::default());

        handle
            .send_blocking(PlaybackCommand::Open {
                source: MediaSource::LocalFile(PathBuf::from("demo.mkv")),
                auto_play: true,
                start_us: 0,
            })
            .unwrap();

        let mut saw_playing = false;
        let mut open_epoch = None;
        for _ in 0..8 {
            if let Some(PlaybackEvent::StateChanged(PlaybackState::Playing)) =
                handle.recv_event_timeout(Duration::from_millis(200))
            {
                saw_playing = true;
                open_epoch = Some(handle.clock().epoch());
                break;
            }
        }
        assert!(saw_playing);

        handle
            .send_blocking(PlaybackCommand::SeekTo {
                target_us: 45_000_000,
                mode: SeekMode::KeyframeFast,
            })
            .unwrap();

        let mut seek_epoch = None;
        for _ in 0..8 {
            if let Some(PlaybackEvent::SeekCommitted {
                epoch,
                position_us,
                mode,
            }) = handle.recv_event_timeout(Duration::from_millis(200))
            {
                assert_eq!(position_us, 45_000_000);
                assert_eq!(mode, SeekMode::KeyframeFast);
                seek_epoch = Some(epoch);
                break;
            }
        }
        assert!(seek_epoch.unwrap() > open_epoch.unwrap());
        handle.shutdown();
    }

    #[test]
    fn play_after_ended_rewinds_to_zero() {
        let engine = SyntheticEngine::new(1_000_000);
        let handle = PlaybackCoordinator::spawn(engine, CoordinatorConfig::default());
        handle
            .send_blocking(PlaybackCommand::Open {
                source: MediaSource::LocalFile(PathBuf::from("short.mkv")),
                auto_play: true,
                start_us: 0,
            })
            .unwrap();
        // Advance to end via exact seek then wait briefly for coordinator tick -> Ended.
        handle
            .send_blocking(PlaybackCommand::SeekTo {
                target_us: 1_000_000,
                mode: SeekMode::Exact,
            })
            .unwrap();
        let mut saw_ended = false;
        for _ in 0..20 {
            if let Some(PlaybackEvent::StateChanged(PlaybackState::Ended)) =
                handle.recv_event_timeout(Duration::from_millis(100))
            {
                saw_ended = true;
                break;
            }
        }
        assert!(saw_ended);

        handle
            .send_blocking(PlaybackCommand::TogglePlayPause)
            .unwrap();
        let mut rewound = false;
        for _ in 0..10 {
            if let Some(PlaybackEvent::SeekCommitted { position_us, .. }) =
                handle.recv_event_timeout(Duration::from_millis(100))
            {
                assert_eq!(position_us, 0);
                rewound = true;
                break;
            }
        }
        assert!(rewound);
        handle.shutdown();
    }

    #[test]
    fn seek_before_eof_from_ended_moves_to_paused_without_rewind() {
        let engine = SyntheticEngine::new(10_000_000);
        let handle = PlaybackCoordinator::spawn(engine, CoordinatorConfig::default());
        handle
            .send_blocking(PlaybackCommand::Open {
                source: MediaSource::LocalFile(PathBuf::from("short10.mkv")),
                auto_play: true,
                start_us: 0,
            })
            .unwrap();
        handle
            .send_blocking(PlaybackCommand::SeekTo {
                target_us: 10_000_000,
                mode: SeekMode::Exact,
            })
            .unwrap();
        let mut saw_ended = false;
        for _ in 0..20 {
            if let Some(PlaybackEvent::StateChanged(PlaybackState::Ended)) =
                handle.recv_event_timeout(Duration::from_millis(100))
            {
                saw_ended = true;
                break;
            }
        }
        assert!(saw_ended);

        handle
            .send_blocking(PlaybackCommand::SeekRelative {
                delta_us: -5_000_000,
                mode: SeekMode::Exact,
            })
            .unwrap();
        let mut saw_paused = false;
        let mut seek_pos = None;
        for _ in 0..20 {
            match handle.recv_event_timeout(Duration::from_millis(100)) {
                Some(PlaybackEvent::StateChanged(PlaybackState::Paused)) => saw_paused = true,
                Some(PlaybackEvent::SeekCommitted { position_us, .. }) => {
                    seek_pos = Some(position_us);
                }
                _ => {}
            }
            if saw_paused && seek_pos.is_some() {
                break;
            }
        }
        assert!(saw_paused);
        assert_eq!(seek_pos, Some(5_000_000));

        // Pressing Play resumes at 5s instead of rewinding to 0.
        handle
            .send_blocking(PlaybackCommand::TogglePlayPause)
            .unwrap();
        let mut saw_playing = false;
        for _ in 0..10 {
            if let Some(PlaybackEvent::StateChanged(PlaybackState::Playing)) =
                handle.recv_event_timeout(Duration::from_millis(100))
            {
                saw_playing = true;
                break;
            }
        }
        assert!(saw_playing);
        assert!(handle.clock().snapshot().1 >= 5_000_000);
        handle.shutdown();
    }

    #[test]
    fn coordinator_does_not_rewind_clock_when_engine_owns_clock() {
        use std::sync::Arc;
        use vl_core::{
            MediaEngine, MediaProbeResult, MediaSource, NerdStats, RvResult, SeekEpoch, TrackId,
        };

        struct OwnedClockEngine {
            clock: Arc<vl_core::MasterClock>,
            synth: SyntheticEngine,
        }

        impl MediaEngine for OwnedClockEngine {
            fn name(&self) -> &'static str {
                "owned-clock-test"
            }
            fn open(&mut self, s: &MediaSource) -> RvResult<MediaProbeResult> {
                self.synth.open(s)
            }
            fn play(&mut self) -> RvResult<()> {
                self.synth.play()
            }
            fn pause(&mut self) -> RvResult<()> {
                self.synth.pause()
            }
            fn stop(&mut self) -> RvResult<()> {
                self.synth.stop()
            }
            fn seek(&mut self, e: SeekEpoch, t: i64, m: SeekMode) -> RvResult<i64> {
                self.synth.seek(e, t, m)
            }
            fn step_frame(&mut self, e: SeekEpoch, f: bool) -> RvResult<i64> {
                self.synth.step_frame(e, f)
            }
            fn poll_position_us(&mut self) -> Option<i64> {
                // Simulate reading an older snapshot right before the audio thread advances clock.
                let ep = self.clock.epoch();
                let _ = self.clock.update_if_current(ep, 2_000_000);
                Some(1_000_000)
            }
            fn set_audio_track(&mut self, t: Option<TrackId>) -> RvResult<()> {
                self.synth.set_audio_track(t)
            }
            fn set_subtitle_track(&mut self, t: Option<TrackId>, s: bool) -> RvResult<()> {
                self.synth.set_subtitle_track(t, s)
            }
            fn set_speed(&mut self, sp: f64) -> RvResult<()> {
                self.synth.set_speed(sp)
            }
            fn set_volume(&mut self, v: f32, m: bool) -> RvResult<()> {
                self.synth.set_volume(v, m)
            }
            fn stats(&self) -> NerdStats {
                self.synth.stats()
            }
            fn owns_clock(&self) -> bool {
                true
            }
        }

        let clock = Arc::new(vl_core::MasterClock::new());
        let engine = OwnedClockEngine {
            clock: Arc::clone(&clock),
            synth: SyntheticEngine::new(10_000_000),
        };
        let handle = PlaybackCoordinator::spawn_with_clock(
            engine,
            Arc::clone(&clock),
            CoordinatorConfig::default(),
        );
        handle
            .send_blocking(PlaybackCommand::Open {
                source: MediaSource::LocalFile(PathBuf::from("owned.mkv")),
                auto_play: true,
                start_us: 0,
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(clock.snapshot().1, 2_000_000);
        handle.shutdown();
    }
}
