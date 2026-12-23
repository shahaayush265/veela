# ADR 0001: Sovereign Media Engine (`FFmpeg` + `libplacebo` + `libass`)

- **Status:** Accepted
- **Date:** 2026-12-19

## Context

`veela` targets VLC-class format, network, subtitle, DSP, archive, and transcoding capability paired with RustyFiles' zero-freeze responsiveness and modern GPU-accelerated UI (`GPUI`).

We evaluated four options:
1. **Pure Rust (`symphonia` + `rav1d`)** — safe and easy to cross-compile, but lacks legacy codec/container coverage (AVI, MPEG-2, WMV, DTS-HD/TrueHD), RTSP/MMS/optical discs, and mature ASS/SSA typesetting.
2. **`libvlc`** — universal coverage, but rigid window-handle rendering and poor integration with a custom 120 Hz GPU compositor and modern HDR tone-mapping.
3. **`libmpv` only** — fastest initial playback, but string-based command API limits direct sharing of demuxers/decoders with hover scrubbers, dual-pane comparison, archive virtual I/O, and transcoding pipelines.
4. **LGPL/GPL FFmpeg (`libav*`) + `libplacebo` + `libass` behind `vl-core::MediaEngine`** — maximum control, native zero-copy HW surfaces, single unified pipeline for playback, snapshots, thumbnails, clips, remuxing, and virtual archive/network I/O.

## Decision

Adopt **Option 4**: a sovereign Rust playback engine (`vl-engine`) driving **FFmpeg (`libavformat`, `libavcodec`, `libavutil`, `libswresample`)**, **`libplacebo`**, and **`libass`** behind a strictly decoupled, message-driven `MediaEngine` trait in `vl-core`.

- Licensing posture is **personal / GPL-ok**, enabling the full FFmpeg codec and encoder suite (including `x264`/`x265` when desired).
- Pure-Rust crates remain preferred for memory-safe supporting layers (lock-free audio rings via `rtrb`, theme parsing, playlists/M3U, SRT/VTT pre-parsing, SQLite FTS5 indexing).
- UI code (`vl-ui`) never links against FFmpeg, `libplacebo`, or `libass` directly.

## Consequences

- Phase 1 carries higher upfront engineering work (explicit audio-master clock, `seek_epoch` generation fencing, ring buffers, HW→SW fallback) than wrapping `libmpv`.
- In return, every VLC-class feature — exact frame-step, two-tier scrubbing, dual-pane sync compare, archive streaming, lossless recording, transcoding, and crash-isolated probing (`vl-probe`) — composes cleanly over one shared abstraction.
