# Changelog

## v1.0.0 (2026-12-23)
- Initial production release of **Veela**.
- **Release scope:** Only Ubuntu/Linux release artifacts are currently operational. Windows and macOS compatibility work is in progress; packages for those platforms are not available yet.
- **Media Engine**: FFmpeg 8.0 (`libav*`) with VA-API hardware decode, `AVDISCARD_NONREF` exact-seek catch-up, lock-free `cpal` + `rtrb` audio with 18-band EQ, and `libass 0.17.4` subtitles.
- **Rendering**: `libplacebo 7.360` Vulkan presenter, Wayland `wp_viewporter` subsurface, 3-pass Gaussian rounded Acrylic backdrop blur, and multi-pass `mpv`-compatible `.glsl` shader chain (`user_hooks[8]`) with `//!PARAM` helpers.
- **Modularity**: `vl-core` (`PropertyStore`, `CommandRegistry`, `HookRunner`, `AutoProfile`), `vl-plugin` (sandboxed Luau `mlua` worker with watchdog quarantine), and `VNode` → GPUI 0.3.0 renderer.
- **IPC**: Dual-socket transport separating single-instance handoff (`veela.sock`) from live JSON-IPC (`veela-ipc.sock`).
- **Performance**: Vendored `gpui_renderer_wgpu` with cross-platform backend selection (`VULKAN` on Linux, `METAL` on macOS, `VULKAN | DX12` on Windows), cutting default Linux RSS from `351.0 MB` to `264.1 MB` (`-86.9 MB`) and cold start to `285.0 ms`.
- **Packaging & CI**: Linux AppStream metadata and Ubuntu/Linux GitHub Actions CI/Release workflows. macOS `Info.plist`, Windows `veela.rc`, and multi-OS workflows remain future work while Windows/macOS compatibility is in progress.
