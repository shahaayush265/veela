# Changelog

## v1.0.2 (2026-12-31)
- **Frosted-Glass Pause Overlay:** Wired the delayed Pause Overlay directly into `libplacebo`'s real GPU Acrylic backdrop blur (`BlurRect` across the full video area below the top bar) with a lighter frosted-glass tint so the blurred frame shines through naturally.
- **Negative Metadata Cache:** Added a 24-hour `.miss` marker under `~/.cache/veela/posters/` so unmatchable filenames are never re-queried on every folder visit, keeping Home navigation snappy.
- **Persistent Home State:** Remembers the last visited folder, view mode (`Grid` / `List`), and sort order (`Name` / `Size` / `Modified`, asc/desc) across restarts in `~/.config/veela/home_state.json`.
- **List View `Quality` & `Duration` Columns:** Displays probed resolution/HDR tags (`4K HDR`, `1080p`, `720p`) and durations right inside List view rows alongside `Name`, `Size`, and `Modified`.
- **One-Click Cache Clear:** Added `Clear Thumbnail & Poster Cache` (`tools.clear_cache`) in the Command Palette (`Ctrl+K`) to wipe `~/.cache/veela/{thumbnails,posters}` and refresh the active view.

## v1.0.1 (2026-12-26)
- **Home File Explorer (`AppView::Home`):** New VLC 4-inspired top-level video browser with `Places` (`Home`, `Videos`, `Downloads`, `Desktop`, plus persisted pinned folder bookmarks), mounted **and unmounted** Linux drives (`lsblk` + click-to-mount via `udisksctl`), smart-truncated interactive breadcrumbs, `Ctrl+L` standard editable path bar, live `Filter folder…` input, `Grid` / `List` views, symmetric centered grid container, explicit scrollbar track & thumb, column-header sorting (`Name` / `Size` / `Modified`), layered folder icons, row-wise arrow navigation, and Windows File Explorer–style type-to-seek with exact auto-scrolling.
- **Right-Click Context Menu:** Added `Play` / `Open Folder`, `Play Next`, `Add to Queue`, `Copy Path`, `Reveal in Files` (`xdg-open`), `Play Folder`, and `Pin to Places` / `Unpin from Places` with exact cursor positioning and dropdown animation.
- **Thumbnails, Probing & Poster Art:** Persistent disk thumbnail cache (`~/.cache/veela/thumbnails/`), zero-extra-I/O duration & resolution/HDR badges (`4K HDR`, `1080p`, `720p`) via `ThumbnailExtractor`, and 4-thread concurrent poster/metadata fetching (TVMaze + iTunes Search) for individual media files (cached under `~/.cache/veela/posters/`).
- **Rich `Media Details` (`Ctrl+J`) & Pause Overlay:** Compact flex-wrap stat tiles, comma-separated human-readable audio/subtitle language lists (ISO 639-1/2 & BCP-47), full-height poster card, episode-specific synopsis, separate `Cast:`, `Directors:`, `Writers:`, and `Producers:` truncated lines, pulsing shimmer loading skeleton while metadata fetches, and a delayed (`10s`) smooth `650ms` fade-in Pause Overlay over a darkened backdrop. `Ctrl+J` in `Home` inspects the selected item with `Location` parity.
- **Online Subtitles (`Subtitle → Download Subtitles Online…`):** Search SubDL or OpenSubtitles via user-configured API keys (`SUBDL_API_KEY` / `OPENSUBTITLES_API_KEY`) with one-click download and attach.
- **Windowing, Tabs & Reliability:** Client-side edge/corner resize handles with directional cursors on Wayland, persisted window size & maximized state (`~/.config/veela/window_state.json`), top-bar `Home | Player` pill switcher, `+` / `×` tab controls inside a capped scrolling `tabs-strip`, HLS/DASH multi-program variant locking, structured error banner (**Retry**, **Copy**, `×`), and non-blocking `"Connecting to stream…"` pill with **Cancel**.
- **Desktop Integration:** Added `inode/directory` to `assets/veela.desktop` and `desktop_install.rs` so opening a folder from Nautilus launches directly in `AppView::Home`.
- **Fixes & Audit:** Fixed top-bar/dropdown/resume-pill/pause-overlay z-ordering, smart titlebar truncation (blank when idle), symmetric window controls and Now Playing play/pause icons, Library/Playlist overflow handling, and workspace formatting (`cargo fmt --all`).

## v1.0.0 (2026-12-23)
- Initial production release of **Veela**.
- **Release scope:** Only Ubuntu/Linux release artifacts are currently operational. Windows and macOS compatibility work is in progress; packages for those platforms are not available yet.
- **Media Engine**: FFmpeg 8.0 (`libav*`) with VA-API hardware decode, `AVDISCARD_NONREF` exact-seek catch-up, lock-free `cpal` + `rtrb` audio with 18-band EQ, and `libass 0.17.4` subtitles.
- **Rendering**: `libplacebo 7.360` Vulkan presenter, Wayland `wp_viewporter` subsurface, 3-pass Gaussian rounded Acrylic backdrop blur, and multi-pass `mpv`-compatible `.glsl` shader chain (`user_hooks[8]`) with `//!PARAM` helpers.
- **Modularity**: `vl-core` (`PropertyStore`, `CommandRegistry`, `HookRunner`, `AutoProfile`), `vl-plugin` (sandboxed Luau `mlua` worker with watchdog quarantine), and `VNode` → GPUI 0.3.0 renderer.
- **IPC**: Dual-socket transport separating single-instance handoff (`veela.sock`) from live JSON-IPC (`veela-ipc.sock`).
- **Performance**: Vendored `gpui_renderer_wgpu` with cross-platform backend selection (`VULKAN` on Linux, `METAL` on macOS, `VULKAN | DX12` on Windows), cutting default Linux RSS from `351.0 MB` to `264.1 MB` (`-86.9 MB`) and cold start to `285.0 ms`.
- **Packaging & CI**: Linux AppStream metadata and Ubuntu/Linux GitHub Actions CI/Release workflows. macOS `Info.plist`, Windows `veela.rc`, and multi-OS workflows remain future work while Windows/macOS compatibility is in progress.
