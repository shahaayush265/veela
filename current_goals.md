# Veela Next Version — Implementation Plan

## Chunk 1 — Theme Audit & Unmounted Drives (Sidebar)
- [x] Add `unmounted_drives()` discovery on Linux (parsing `lsblk -J -o NAME,LABEL,MOUNTPOINT,TYPE,RM,HOTPLUG,FSTYPE,SIZE` without shell injection).
- [x] Display unmounted partitions/drives under `DRIVES` in the Home sidebar with a subtle unmounted indicator and tooltip/size label.
- [x] Mount unmounted drives on click using `udisksctl mount -b /dev/<name>` on a background thread, then navigate directly into the mounted path (with OSD feedback on success/failure).
- [x] Replace remaining hardcoded hex colors in `render_home_overlay` with `theme.colors.*` tokens so light themes (e.g. `porcelain`) render with proper contrast.

## Chunk 2 — Home View Explorer Polish
- [x] Re-add live `Filter folder...` standard text input in the toolbar (with `Ctrl+A`, cursor movement, clipboard).
- [x] Draw explicit themed scrollbar track & thumb on the right edge of Grid/List views when content overflows.
- [x] Add `Open Containing Folder` (`xdg-open`) and `Play Folder` actions to the Home right-click context menu.
- [x] Add pinned folder bookmarks under `PLACES`, persisted in Veela's config directory.
- [x] Add compact bottom **Now Playing** mini-bar in `Home` view when media is loaded/paused.

## Chunk 3 — Thumbnails & Probing
- [x] Persist disk thumbnail cache under `~/.cache/veela/thumbnails/` keyed by `(canonical_path, mtime, file_size)`.
- [x] Probe video duration and resolution/HDR tags (`4K`, `1080p`, `HDR`) on the background worker and render duration badges on video cards.

## Chunk 4 — Shared `TextInput` Component
- [x] Consolidate Home path bar, filter bar, Open URL modal, Jump-to-Time modal, and Library search bar onto a reusable GPUI `TextInput` with real blinking caret (`LineLayout::x_for_index`), horizontal scroll clamping, and click/drag selection.

## Chunk 5 — Network Streams & Playback Reliability
- [x] Replace transient error OSD with a dismissible structured error banner in both `Home` and `Player` (Retry, Copy Details, `×` dismiss).
- [x] Add non-blocking `"Connecting to stream…"` pill with Cancel during stream open.
- [x] Ensure HLS/DASH/multi-program streams lock video and audio onto the same program variant.
- [x] Add automated unit tests for next/previous episode switching and queue transitions.

## Chunk 6 — Overflow Audit, Formatting & Desktop Integration
- [x] Audit `Ctrl+L` Library drawer, playlist panel, and context menus for horizontal/vertical overflows.
- [x] Fix pre-existing `cargo fmt` wrap in `crates/vl-plugin/src/luau_host.rs` and run `cargo fmt --all`.
## Chunk 7 — Streaming-Client Features (Subtitles & Metadata)
- [x] Add online subtitle search & download modal (e.g., OpenSubtitles / SubDL) with one-click attach to active media.
- [x] Add automatic metadata & poster art fetching (IMDb/TMDb/OMDb) with local cache and card artwork display in Home view.
