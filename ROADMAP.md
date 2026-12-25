# Veela Roadmap

## Next Release — `v1.1.0`
### Platform & Windowing
- [ ] **X11 session support** on Linux (alongside existing Wayland `wp_viewporter` path).
- [ ] **Multi-monitor window position persistence** (restore last display/coordinates where supported).
- [ ] **Drag-to-scroll & hover widen** on the explicit Home view scrollbar thumb.

### Streaming Client & Metadata
- [ ] **Optional TMDb / OMDb API key settings** in Preferences (`Ctrl+,`) for higher-coverage movie metadata & backdrops.
- [ ] **Real Gaussian blur behind the Pause Overlay** (via `libplacebo` / shader pass on the paused frame instead of alpha darkening alone).
- [ ] **Folder-level poster opt-in** (right-click `"Fetch Poster for Folder"` so generic folder names never auto-match).
- [ ] **In-app subtitle preview & sync offset** directly from the `Download Subtitles Online…` modal.
- [ ] **Negative metadata cache** (`.miss` marker with TTL) so unmatchable filenames are never re-queried on every folder visit.

### Explorer & Text Input
- [ ] **Mouse click-to-position caret, drag selection, and double-click word selection** in `TextInputState` via GPUI `LineLayout::x_for_index`.
- [ ] **Horizontal scroll clamping** in long single-line inputs (path bar, Open URL modal).
- [ ] **List view Duration & Quality columns** alongside Name / Size / Modified.
- [ ] **Remember last visited folder** & last sort/view mode (`Grid` vs `List`) across restarts.

### Playback & Testing
- [ ] **Integration tests for HLS/DASH multi-program stream switching** and mid-stream reconnects.
- [ ] **Clear Cache button** in Preferences (`Ctrl+,`) to wipe thumbnails, posters, and metadata JSONs.

## Future — `v1.2.0`+
- [ ] **Windows & macOS release builds** (DX12 / Metal presenter validation, installers, Scoop / Winget / Homebrew).
- [ ] **Picture-in-Picture (PiP) & mini-player mode**.
- [ ] **Hardware-accelerated thumbnail contact sheets** and chapter scrub preview strips.
- [ ] **Plugin marketplace / one-click Luau extension installer**.
