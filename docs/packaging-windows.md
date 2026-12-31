# Windows 11 Native Parity & Packaging Guide

> **Status:** Windows core compatibility is now wired and continuously checked on `windows-latest` CI (`vl-core`, `vl-theme`, `vl-engine`, `vl-ui`, `vl-archive`, `vl-network`, `vl-media-tools`, `vl-remote`, `vl-platform-win`), plus Windows drive letters (`A:\`–`Z:\`), `USERPROFILE` config/cache fallback, `explorer` Reveal in Files, and `gpui_platform_windows`. Full native `veela.exe` release packaging (requiring `DirectComposition` swapchain + `vcpkg` `libplacebo`/`libass`/`FFmpeg` DLLs) remains in progress.

`veela` is Linux-first with Windows 11 parity scaffolded in [`crates/vl-platform-win`](../crates/vl-platform-win). The current [`ci.yml`](../.github/workflows/ci.yml) and [`release.yml`](../.github/workflows/release.yml) pipelines target Ubuntu/Linux only while Windows compatibility work continues.

## Native Windows Architecture Mapping

| Subsystem | Linux (Implemented) | Windows 11 Target (`vl-platform-win`) |
| :--- | :--- | :--- |
| Hardware decode | VA-API / multi-threaded SW | `D3D11VA` (`HwAccelKind::D3d11va`), NVDEC, QSV |
| Video subsurface | Wayland `wl_subsurface` + `wp_viewporter` + `libplacebo` Vulkan | `DirectComposition` swapchain visual beneath transparent GPUI window |
| Translucent material | Wayland alpha surface | `Mica` / `MicaAlt` / `Acrylic` (`WinBackdrop`) |
| OS media controls | `MPRIS2` (`zbus`) | `SMTC` (System Media Transport Controls) |
| Single-instance IPC | `$XDG_RUNTIME_DIR/veela.sock` | Named pipe `\\.\pipe\veela-ipc` |
| Audio output | `cpal` (PipeWire/ALSA) | `cpal` (WASAPI) |

## Building on Windows

1. Install Visual Studio Build Tools (C++ workload), `cmake`, `clang`/LLVM, and `vcpkg`.
2. Install media dependencies via `vcpkg`:
   ```powershell
   vcpkg install libass:x64-windows shaderc:x64-windows vulkan-headers:x64-windows vulkan-loader:x64-windows pkgconf:x64-windows
   ```
3. Download the prebuilt shared FFmpeg archive
   (`ffmpeg-n8.1-latest-win64-gpl-shared-8.1.zip`) from
   [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases) and extract it.
   Set `FFMPEG_DIR` to the extracted root containing `include/`, `lib/`, and `bin/` so
   `ffmpeg-sys-next` links against the bundled MSVC import libraries instead of building
   FFmpeg from source via `vcpkg`. Add `%FFMPEG_DIR%\lib\pkgconfig` before the vcpkg
   `lib\pkgconfig` directory in `PKG_CONFIG_PATH`, and add `%FFMPEG_DIR%\bin` plus the
   vcpkg `bin` and `tools\pkgconf` directories to `PATH`.
4. Build `libplacebo` v7.360.0 against the vcpkg `shaderc`/`vulkan` packages and install
   it into the vcpkg `x64-windows` tree. Windows CI/CD is currently disabled while
   compatibility work continues.
5. Run workspace build & tests:
   ```powershell
   cargo build --release -p vl-app -p vl-launcher -p vl-probe
   ```
6. Bundle `veela.exe`, `veela-open.exe`, `vl-probe-worker.exe`, `themes/`, and runtime DLLs into a portable ZIP or NSIS/WiX installer.

> **Pure-Rust crates previously exercised on Windows CI:** `vl-core`, `vl-theme`, `vl-engine`, `vl-ui`, `vl-archive`, `vl-network`, `vl-media-tools`, `vl-remote`, and `vl-platform-win`. Windows CI is paused until compatibility work is complete.
