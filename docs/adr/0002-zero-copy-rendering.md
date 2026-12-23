# ADR 0002: Dual-Path Zero-Copy Video Presentation in GPUI

- **Status:** Accepted
- **Date:** 2026-12-19

## Context

Software-uploading decoded 4K60 10-bit frames into GPUI's sprite atlas (`RenderImage` / `ImageSource::Custom`) consumes ~1–2 GB/s of memory bandwidth and stalls UI frame pacing. At the same time, GPUI renders UI chrome in SDR sRGB/P3, which clamps HDR10/HLG highlights if video is naively blended through the UI pass.

## Decision

Abstract video presentation behind `vl-core::VideoPresenter` with three modes:

1. **`NativeSubsurface` (default for main playback & fullscreen HDR):**
   - **Linux:** Wayland `wl_subsurface` + `wp_viewport` (+ `color-management-v1` when available) underneath a transparent GPUI overlay window.
   - **Windows (Phase 5):** `DirectComposition` swapchain visual beneath the GPUI overlay.
   - Zero extra GPU copy, true 10-bit HDR passthrough, lowest power draw.
2. **`EmbeddedTexture` (for mini-player, PiP, Dual-Pane Sync Compare, DirectLook previews):**
   - **Linux:** VA-API / NVDEC `DMA-BUF` fd (`NV12` / `P010`) + DRM format modifier + sync fence imported into `libplacebo` Vulkan and shared with GPUI's GPU renderer.
   - **Windows (Phase 5):** Shared `ID3D11Texture2D` DXGI handle + keyed mutex/fence.
3. **`SoftwareFallback`:**
   - Guaranteed compatibility in VMs, headless sessions, or unsupported drivers.

Subtitles (`libass`) are always rasterized at **native display DPI** and composited by `libplacebo` prior to presentation, with an optional HDR white-level dimmer.

## Consequences

- `vl-ui` remains agnostic to platform graphics APIs and simply reserves layout bounds and requests a presentation mode.
- Both true HDR fullscreen fidelity and rounded-corner embedded UI effects are supported without sacrificing performance.
