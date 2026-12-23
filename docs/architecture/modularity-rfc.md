# Veela Modularity & Extension Architecture RFC

**Status:** Accepted for implementation (v0.2 architecture track)
**Baseline Tag:** `v0.1.0-perf-baseline` (4K30 VA-API: `7.9%` CPU / `312.4 MB` avg, `313.0 MB` peak RSS / `269.9 ms` exact seek p50 / `18.6 ms` fast seek p50 / `680 ms` cold start)

## 1. Current Workspace Boundaries

Veela consists of 18 modular Rust crates (`crates/vl-*`, Edition 2024):
- **Core & State:** `vl-core` (types, `MasterClock`, `AppSettings`, protocol traits), `vl-engine` (`PlaybackCoordinator`, epoch fencing), `vl-theme` (TOML themes + WCAG AA checker).
- **Media Pipeline:** `vl-ffmpeg` (libav* demux/decode, VA-API, `AVDISCARD_NONREF` exact-seek catch-up), `vl-render` (`libplacebo` Vulkan subsurface + cached 1/4-res SDF rounded Acrylic blur), `vl-audio` (`cpal` + lock-free `rtrb` + 18-band RBJ EQ with zero-cost bypass), `vl-subtitle` (`libass` + SRT/WebVTT).
- **Platform & Tools:** `vl-platform-linux` (MPRIS2 via `zbus` on `async-io`, IPC, sleep inhibitor), `vl-platform-win`, `vl-library` (SQLite WAL+FTS5), `vl-archive`, `vl-probe`, `vl-network`, `vl-media-tools`, `vl-remote`.
- **UI Host:** `vl-app` (GPUI 0.3.0 frameless Wayland window with isolated `wp_viewporter` video subsurface).

## 2. GPUI 0.3.0 Integration Surface

- Root view (`PlayerView`) implements `Render` and owns the chrome overlay stack above the `wp_viewporter` video subsurface.
- Floating chrome panels measure their exact painted pixel bounds via `on_children_prepainted` to sync rounded `BlurRect`s into `libplacebo`.
- Pointer passthrough relies on an empty Wayland input region on the video subsurface; unmounted/hidden extension slots emit **zero** GPUI elements so clicks fall through cleanly and zero layout/paint work runs while hidden.

## 3. External Extension Runtime Decision

- **Tier A — Native Rust (`VlExtension` trait):** Compile-time traits for first-party/built-in modules (`vl-stats`, `vl-shaders`). Zero ABI instability across `rustc`/GPUI upgrades.
- **Tier B — Sandboxed External Extensions (`vl-plugin`):** Declarative `VNode` -> GPUI Reconciler over bounded async channels. Recommended scripting engine for user-installed scripts (`~/.config/veela/extensions/<name>/`) is **sandboxed Luau** (`mlua` with `luau` feature) for instant familiarity to `mpv` Lua authors, tiny RSS footprint, and fast cold start — with **zero** raw ASS drawing hacks. Extensions describe real GPUI primitives (`Col`, `Row`, `AcrylicPanel`, `Text`, `Badge`, `Sparkline`, `Button`, `Toggle`, `Slider`, `TimelineMarkers`) using semantic theme tokens only.

## 4. Non-Negotiable Performance & Isolation Guarantees

1. Hot-path playback properties (`time_pos`, `dropped_frames`, `frame_pts`) stay atomic/snapshot-backed; decode and `cpal` audio threads never block on locks or observer callbacks.
2. Observers support `ThrottlePolicy` (`Immediate`, `Coalesced(Duration)`) so `playback.time_pos` does not wake scripts 60 times/sec.
3. Hooks execute in priority order with strict per-hook timeouts so a stuck hook can never freeze file open or playback.
4. Empty shader lists and hidden extension UI slots allocate zero GPU passes and trigger zero GPUI repaints.
5. `VNode` interactive nodes (`Slider`, `Toggle`) bind directly to property paths (`audio.volume`, `sub.delay`) so drag updates run at native 60–120 Hz inside GPUI without round-tripping through script runtimes.
