# `veela` — Complete Deduplicated VLC Feature & UX Master Spec

> Goal: **100% of VLC's real power**, zero of VLC's menu clutter, combined with `rustyfiles`-grade speed, translucency, and modern QoL.

Every VLC capability (~260+ entries across menus, wizards, right-click items, and preferences) has been **audited, deduplicated to a single canonical feature**, assigned a **single source-of-truth UX location**, mapped to a **concrete implementation crate**, and tagged with its real current status in this repository.

> **Release status (v1.0.0):** Only Ubuntu/Linux releases are currently operational. Windows and macOS compatibility work is in progress; platform-specific items below are not yet available in release packages.

**Status Legend:**
- `[DONE]` — Implemented and wired end-to-end in `veela`
- `[PARTIAL]` — Backend or basic UI exists; needs polish/expansion noted below
- `[PLANNED]` — Not yet implemented (implementation & placement specified)
- `[POST-1.0]` — Intentionally deferred past v1.0

---

## UX Architecture & Placement Rules (Zero Clutter)

Instead of VLC's overlapping menus and duplicated dialogs, every feature belongs to **one primary surface** (with every action also automatically registered in `Ctrl+K` Command Palette and the right-click context menu from a single action registry):

| Surface | Role | Visibility Rule |
| :--- | :--- | :--- |
| **Top Menu Bar** (`Media · Playback · Audio · Video · Subtitle · Tools · View · Help`) | Clean discovery & infrequent toggles | Hidden in fullscreen & minimal mode (`Ctrl+H`) |
| **Bottom Glass Dock** | High-frequency playback controls only (`Prev · Play · Stop · Next · Seek · Time · Repeat · Shuffle · Speed · CC · EQ · PL · Mute · Vol 0–200% · FS`) | Auto-hides on idle; reveals on cursor movement |
| **Side Drawers** (non-modal glass) | `Playlist/Queue` (`Ctrl+P`), `Library` (`Ctrl+L`), `18-Band EQ` (`Ctrl+E`) | Docked side-by-side without overlapping |
| **Unified Modals** (tabbed) | `Open Hub`, `Effects & Filters`, `Convert / Stream`, `Media & Codec Info`, `Preferences`, `Shortcuts`, `Logs`, `About` | Centered frosted dialog, `Esc` dismisses |
| **Non-Intrusive Floating Pills** | **Resume Pill**, **Undo Seek**, **Next Episode Countdown**, **Skip Intro**, **Background Job Progress**, **OSD Toasts**, `● REC` badge | Auto-dismiss, never steal playback or block clicks |
| **Command Palette (`Ctrl+K`) + Context Menu** | Instant fuzzy/mouse access to every single registered action | Generated from one shared `ActionRegistry` |

### Native Micro-Polish & Zero-UX-Blunder Standards (Applies to Every Phase)
1. **Hover Tooltips on Every Icon & Control:** Every dock button, chip, slider, drawer toggle, and icon displays a crisp frosted tooltip showing *what it does + active shortcut + current state* (e.g., `Subtitles (V) · On`, `Repeat (R) · One`, `Speed · 1.25×`).
2. **Powerful Unified Fuzzy Search (`Ctrl+K`):** Multi-token, acronym, typo-tolerant fuzzy scoring with keyboard navigation (`↑`/`↓`, `Enter`, `Esc`), search keywords/aliases, match highlights, and live dynamic indexing of **actions, themes, audio/video/subtitle tracks, chapters, bookmarks, recent files, and library entries**.
3. **Automatic Language & Track Memory:** Remembers the user's preferred audio language and subtitle language globally (auto-selected on open, e.g., `jpn` audio + `eng` subs), plus per-file memory of audio track, subtitle track/path, delay, speed, and resume position.
4. **Non-Intrusive Progressive Disclosure:** Resume Pill, Undo Seek (`Ctrl+Z`), Next-Episode Countdown, and Skip Intro appear as sleek frosted pills that auto-fade, respond to keyboard (`Enter`), and never steal focus or block clicks.
5. **Single-Click Predictability & Keyboard First:** Zero dead/unresponsive buttons, zero overlapping drawers, zero silent unmuting/resetting, `Esc` always dismisses the topmost overlay first, and every setting persists immediately to `~/.config/veela/config.toml`.
6. **Independent Automated Testing:** Every feature carries pure unit tests and headless smoke checks, verified without disturbing any already-running `veela` window (`--new-window` for any GUI check).

---

## Deduplication Map (What Was Merged From Classic VLC)

| Classic VLC Duplicates | Merged Into (Single Canonical UX) |
| :--- | :--- |
| `Media → Information`, `Tools → Codec Info`, `Tools → Media Info`, Playlist right-click → Info | **1 Modal:** `Media & Codec Info` (`Ctrl+J`, tabs: *General · Streams · Stats · Chapters & Bookmarks*) |
| `Tools → Effects & Filters`, `Audio → Equalizer`, `Tools → Track Synchronization`, Video color/geom dialogs | **1 Modal:** `Effects & Filters` (`Audio · Video · Sync · Shaders`), with `Ctrl+E` quick-opening the compact EQ drawer |
| `Media → Convert / Save`, `Media → Stream`, `Media → Save Playlist to File`, Record wizard | **1 Modal:** `Convert / Stream` (*Transcode/Remux · Clip/GIF · Stream Out*) + `Shift+R` instant lossless record |
| `Media → Open File / Multiple / Folder / Disc / Network / Capture Device` (6 separate dialogs) | **1 Unified `Open Hub` modal** (tabs: *Files/Folder · Network · Disc · Capture · Archive*) + direct `Ctrl+O`/`Ctrl+U` shortcuts |
| `View → Playlist`, `Tools → Playlist`, docked vs undocked playlist window | **1 Drawer:** `Playlist / Queue` (`Ctrl+P`) with pop-out toggle |
| `Tools → Preferences (Simple)` vs `(All)` (900+ cryptic nested tree options) | **1 Searchable Tabbed `Preferences` Modal** (`Ctrl+,`) with *Basic* + *Advanced* toggle per section |
| Repeated Play/Pause/Stop/Next/Prev/Mute/FS across menubar, toolbar, dock, right-click, tray | **1 `ActionRegistry`** driving menubar, context menu, `Ctrl+K`, hotkeys, MPRIS2, RPC, and Web Remote |
| Duplicate `Zoom` / `Scale` / `Crop` / `Aspect` dialogs | **1 `VideoGeometry` state** under `Video` menu + `Effects → Video` + hotkeys |
| Redundant `Add Subtitle` vs `Open Subtitle` | **1 action:** `Subtitle → Add Subtitle File…` (plus drag-and-drop & auto-discovery) |

---

## 1. Media Input, Discs, Capture & Archives

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Open single or multiple local media files | `[DONE]` | `vl-app::dialogs::pick_open_files` (`zenity` / Win32 dialog on Windows) | `Media → Open File…` (`Ctrl+O`), `Open Hub → Files` |
| Open folder & index into library | `[DONE]` | Background `vl-library::index_folder` (SQLite WAL) | `Media → Open Folder…`, `Playlist → + Folder` |
| Recent files history + Clear History | `[PLANNED]` | `vl-library` `recent_files` query ordered by `last_played_at` | `Media → Recent Files ▸` submenu + Empty-state quick cards |
| Open network stream (HTTP/S, HLS, DASH, RTSP, RTMP, SRT) | `[DONE]` | `vl-ffmpeg` reconnect opts + `vl-network::stream` classifier | `Media → Open Network Stream…` (`Ctrl+U`), `Open Hub → Network` |
| Network protocols: FTP, SFTP, SMB, WebDAV, MMS, UDP/RTP | `[PARTIAL]` | `vl-network` classifies URIs; enable auth/proxy/header opts in `open_input_ctx` (`vl-ffmpeg`) | `Open Hub → Network` (advanced expandable row: User-Agent, Referrer, Cookies, Proxy, HTTP Auth) |
| Open clipboard URL directly | `[PLANNED]` | GPUI `read_from_clipboard` + `vl-network` URL validator | `Media → Play from Clipboard` (`Ctrl+Shift+V`) + hint chip in Empty State when clipboard holds a URL |
| Drag-and-drop files, folders, URLs & subtitles | `[PARTIAL]` | `on_drop` handles media & subs; add folder/archive/M3U auto-routing | Entire window canvas (subtle frosted drop-zone overlay on drag-over) |
| Stream `.tar` & stored `.zip` archives zero-extract | `[DONE]` | `vl-archive::ArchiveSliceReader` + FFmpeg `StreamIo` | `Media → Open Archive…`, `Library` inline expand |
| Stream compressed `.zip` / `.7z` / `.rar` / `.iso` images | `[PLANNED]` | `vl-archive` streaming adapter / `libdvdread` / `libbluray` | `Open Hub → Archive / Disc` |
| Optical discs: DVD, Blu-ray, Audio CD, VCD | `[PLANNED]` | Optional `libdvdread`/`libdvdnav`, `libbluray`, `libcdio` via FFmpeg or optional `vl-disc` crate | `Open Hub → Disc` (auto-detects inserted optical drives) |
| Screen / desktop / region capture | `[PLANNED]` | Linux PipeWire/xdg-desktop-portal screencast; Windows DXGI/Desktop Duplication (`vl-platform-*`) | `Open Hub → Capture → Screen` |
| Webcam / V4L2 / DirectShow capture | `[PLANNED]` | Linux V4L2 (`/dev/video*`) / Windows Media Foundation fed into `vl-ffmpeg` | `Open Hub → Capture → Camera` |
| Microphone / system-audio capture | `[PLANNED]` | `cpal` input stream or PipeWire/PulseAudio monitor source | `Open Hub → Capture → Audio` |
| Playlist file formats: M3U, M3U8, PLS, XSPF, ASX | `[PARTIAL]` | `vl-network::parse_m3u` done; add PLS/XSPF/ASX readers & M3U8/XSPF writer | `Playlist → Import / Export…`, `Media → Open File…` |
| Single-instance handoff + `veela-open` launcher | `[DONE]` | `vl-platform-linux::ipc` + `vl-launcher` (Windows named pipe ready in `vl-platform-win`) | Automatic on launch; option in `Preferences → General` |
| Custom caching / read-ahead buffers (local / network / live) | `[PARTIAL]` | `FfmpegConfig` fields exist; expose live tuning + ring buffer sizes | `Preferences → Network & Cache` |

---

## 2. Playback Transport, Navigation & Speed

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Play / Pause / Toggle (warm queue, zero freeze) | `[DONE]` | `vl-engine` + `vl-ffmpeg` + `vl-audio` 5 ms fade ramps | Dock `▶/❚❚`, `Space`, `Playback` |
| Stop & clear surface | `[DONE]` | `PlaybackCommand::Stop` + `RenderCmd::Clear` | Dock `■`, `S`, `Playback` |
| Previous / Next track | `[DONE]` | `PlayerView::advance_playlist` | Dock `◀◀`/`▶▶`, `P`/`N`, `Playback` |
| Exact seeking (arrows, click-to-seek, drag scrub) | `[DONE]` | Epoch-tagged `exact_seek_target` + `demux_epoch` | Seek bar, `←`/`→` (`±5 s`) |
| Multi-step jump intervals (fine `±1 s`, short `±5 s`, med `±15 s`, long `±60 s`) | `[PARTIAL]` | `←`/`→` (`±5 s`) and menu `±10 s` done; add `Shift+←/→` (`±1 s`), `Ctrl+←/→` (`±15 s`), `Alt+←/→` (`±60 s`) | Hotkeys + `Preferences → Playback` configurable intervals |
| Jump to exact time (`HH:MM:SS`, `MM:SS`, seconds) | `[DONE]` | `dialogs::parse_time_input` + `ModalKind::JumpToTime` | `Playback → Jump to Time…` (`Ctrl+G`) |
| Frame-by-frame forward & backward | `[DONE]` | `PlaybackCommand::StepFrame` | `E` / `Shift+E`, `Playback` |
| Speed control (`0.1×–16×`) w/ fine `±0.05×` steps | `[PARTIAL]` | Presets `0.25×–4×` + dock cycler done; add `[`/`]` or `-`/`=` fine pitch-safe steps & slider | Dock speed pill (popover slider), `Playback → Speed ▸` |
| Audio pitch preservation at variable speed | `[PLANNED]` | Lightweight WSOLA / RubberBand or FFmpeg `atempo` graph in `vl-audio`/`vl-ffmpeg` | Toggle inside Speed popover & `Preferences → Audio` |
| Chapters menu + seek bar chapter notch ticks | `[DONE]` | `MediaProbeResult.chapters` + `seek-track` ticks | `Playback → Chapters ▸`, seek bar ticks |
| Previous / Next chapter shortcuts | `[PLANNED]` | Jump to adjacent entry in `last_probe.chapters` | `PageUp` / `PageDown`, `Playback` |
| Bookmarks (create, list, rename, delete, seek bar pins, export) | `[PARTIAL]` | `vl-library::add_bookmark` exists; add list/delete + UI + seek bar pins | `Playback → Bookmarks ▸` (`Ctrl+B` add), `Media Info → Chapters & Bookmarks` |
| A-B loop (`[`, `]`, `\`) + shaded seek range bar | `[PARTIAL]` | Markers & looping done; add translucent accent span highlight between A & B | Seek bar range fill, `Playback → A-B Loop`, `[`/`]`/`\` |
| Repeat (`Off / All / One`) & Shuffle | `[DONE]` | `RepeatMode` + `shuffle` in `PlayerView` | Dock chips, `Playlist` drawer, `R` |
| DVD/Blu-ray interactive menu, title & camera angle | `[PLANNED]` | Tied to `vl-disc` (`libdvdnav`/`libbluray`) | `Playback → Title / Disc Menu / Angle ▸` (auto-shown only for disc media) |
| Play-and-exit / Play-and-pause / Start-paused / Auto-loop on EOF | `[PLANNED]` | `CoordinatorConfig` / `PlaybackState::Ended` policy | `Preferences → Playback`, CLI flags (`--play-and-exit`, `--start-paused`, `--loop`) |
| Skip to next/prev keyframe | `[PLANNED]` | `SeekMode::KeyframeFast` target helper | `Ctrl+Shift+←/→`, `Command Palette` |

---

## 3. Audio Engine, Routing, DSP & Output

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Live audio track switcher + Disable | `[DONE]` | `PlaybackCommand::SelectAudioTrack` (preserves pos/vol/speed/delay) | `Audio → Audio Track ▸` |
| Volume `0–200%` + mute + 100% unity tick + scroll wheel | `[DONE]` | `AudioControls` atomic gain + `vol-track` drag slider | Dock slider, `↑`/`↓`, scroll wheel, `M` |
| Audio output device picker | `[PLANNED]` | `cpal::Host::output_devices()` + seamless stream reopen in `vl-audio` | `Audio → Output Device ▸`, `Preferences → Audio` |
| HDMI / S/PDIF bitstream passthrough (AC3/EAC3/DTS/TrueHD) | `[PARTIAL]` | `vl-media-tools::PassthroughMode` enum exists; wire OS exclusive/iec958 output path | `Preferences → Audio → Passthrough` |
| Live audio delay (`±50 ms`, fine `±10 ms`, Reset) | `[DONE]` | `audio_delay_us` atomic on `SharedState` | `Audio` menu, `Effects → Sync`, hotkeys `J`/`K` |
| Stereo routing (`Stereo`, `Mono`, `Swap L/R`, `Left`, `Right`) | `[DONE]` | `vl-audio::StereoMode` lock-free in `RenderKernel::fill` | `Audio → Stereo Mode ▸`, `Effects → Audio` |
| 18-band EQ presets | `[DONE]` | `vl-audio::dsp::EqPreset` RBJ biquads | Dock `EQ` drawer (`Ctrl+E`), `Effects → Audio` |
| Interactive 18-band EQ sliders + Preamp + Save Custom Preset + 2-Pass | `[PLANNED]` | Expose `[f32; 18]` gains + preamp atomic array in `AudioControls`; store custom presets in SQLite | `EQ` drawer (`Ctrl+E`) & `Effects → Audio` |
| Night-mode dynamic range compressor + soft limiter | `[DONE]` | `AudioDsp` compressor + `tanh` limiter | `EQ` drawer, `Audio` menu, `Effects → Audio` |
| ReplayGain / EBU R128 loudness normalization | `[PLANNED]` | Parse `REPLAYGAIN_*` tags in `build_probe_result` + optional `ebur128` gain scalar | `Preferences → Audio → Normalization` |
| Spatializer / headphone crossfeed / virtual surround | `[PLANNED]` | Stereo crossfeed + delay matrix stage in `vl-audio::dsp` | `Effects → Audio → Spatial` |
| Vocal remover / Karaoke filter (center cancel) | `[PLANNED]` | Mid/side filter `(L-R)` with bass retention in `vl-audio::dsp` | `Effects → Audio → Filters` |
| Pitch shift (independent of speed) | `[PLANNED]` | Optional `rubberband` / phase-vocoder stage in `vl-audio` | `Effects → Audio → Filters` |
| Channel mixer (5.1/7.1 → stereo downmix matrix, boost center dialogue) | `[PLANNED]` | Custom `libswresample` downmix matrix (`av_opt_set_double` / matrix coeff) | `Effects → Audio → Downmix` |
| Audio visualizations (Spectrum, Bars, Oscilloscope, VU Meter) | `[PARTIAL]` | Static audio-only waveform timeline done; add real-time FFT ring tap fed to GPUI canvas | Auto-shown in Audio-Only Studio view; toggle `Audio → Visualization ▸` |

---

## 4. Video Output, Geometry, Color, Effects & Rendering

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Live video track switcher | `[DONE]` | `PlaybackCommand::SelectVideoTrack` | `Video → Video Track ▸` |
| Fullscreen (hides menu bar; dock reveals on cursor) | `[DONE]` | `window.is_fullscreen()` + `wp_viewporter` + `pl_rect2df_aspect_set` | Dock `⛶`, `F`, double-click canvas, `Esc` exits |
| Minimal interface & Always-show-controls | `[DONE]` | `minimal_ui` / `always_show_hud` | `View` menu, `Ctrl+H` |
| Always-on-top window pin | `[PLANNED]` | Wayland/xdg extension fallback / Windows `HWND_TOPMOST` | `View → Always on Top` + subtle pin icon in titlebar |
| Picture-in-Picture / Floating Mini-Player | `[PLANNED]` | Compact borderless window resize preset (`480×270`) + always-on-top | `View → Mini Player` (`Ctrl+Shift+M`) |
| Zoom presets (`50%`, `100%`, `150%`, `200%`) | `[DONE]` | `VideoGeometry.zoom` in `placebo_shim.c` | `Video → Zoom ▸` |
| Interactive pan-and-zoom / Magnifier lens (click-drag when zoomed) | `[PLANNED]` | Pan offset `pan_x/pan_y` applied via `pl_rect2df_offset` in `placebo_shim.c` | Toggle inside `Effects → Video` + drag when `zoom > 1.0` |
| Aspect ratio presets (`Default`, `16:9`, `4:3`, `21:9`, `16:10`, `Fill`) + custom | `[PARTIAL]` | 6 presets done; add custom `W:H` input & `A` cycle hotkey | `Video → Aspect Ratio ▸`, `Effects → Video` |
| Crop presets (`Default`, `16:9`, `4:3`, `21:9`, `1:1`, `2.35:1`) + manual L/R/T/B + Auto-crop black bars | `[PARTIAL]` | 6 ratio presets done; add pixel crop fields + luminance border detector (`C` cycle hotkey) | `Video → Crop ▸`, `Effects → Video` |
| Rotate (`0°/90°/180°/270°`) + arbitrary angle + H/V Flip | `[PARTIAL]` | Quarter-turns + H/V flip done; add fine-angle shader rotation | `Video → Transform ▸`, `Effects → Video` |
| Color grading (`Brightness`, `Contrast`, `Saturation`, `Gamma`, `Hue`) + presets | `[DONE]` | `pl_color_adjustment` in `placebo_shim.c` | `Effects → Video`, `Ctrl+K` presets |
| Video filters: Sharpen, Denoise, Grayscale, Sepia, Negate, Posterize, Edge, Grain, De-band | `[PLANNED]` | Built-in `libplacebo` `.glsl` hook templates (zero CPU overhead!) | `Effects → Video → Filters` |
| Deinterlacing (`Off`, `Auto`, `Bob`, `Blend`, `Yadif`/`Bwdif`) | `[PLANNED]` | `pl_deinterlace_params` (GPU, zero-copy) in `placebo_shim.c` | `Video → Deinterlace ▸`, `Preferences → Video` |
| HDR tone-mapping selector (`BT.2390`, `Spline`, `Reinhard`, `Hable`, `Mobius`), peak nits, gamut | `[PLANNED]` | `pl_color_map_params` exposed from `placebo_shim.c` | `Preferences → Video → HDR`, `Effects → Video` |
| Custom mpv/`libplacebo` `.glsl` shaders + pack manager | `[PARTIAL]` | `--shader` CLI & `load_user_shader` work; add UI picker, stack multiple shaders, save presets | `Effects → Shaders`, `Video → Shaders ▸` |
| Dual-pane sync compare split view | `[DONE]` | `--compare` CLI + split overlay in `player_window.rs` | `Tools → Compare With File…` (add menu trigger + draggable divider!) |
| Screenshot (PNG/JPG/WebP, async, non-overwriting) | `[PARTIAL]` | Async PNG works via `ThumbnailExtractor`; upgrade to **exact current frame** (from `last_frame`), format picker, optional subtitle burn-in, copy-to-clipboard | `Media`/`Video → Take Snapshot` (`Shift+S`) |
| GPU selector (`Integrated` matched / `Discrete`) & VA-API hwdec auto-probe | `[DONE]` | `placebo_shim.c` + `vl-ffmpeg::hwdec` (install `intel-media-va-driver` to activate Intel QuickSync) | `Preferences → Video & GPU` (expose UI override for `VEELA_GPU`/`VEELA_HWDEC`) |
| Frame-rate smoothing / interpolation (`pl_render_params` oversample/interpolation) | `[PLANNED]` | `libplacebo` `frame_mixer` option | `Preferences → Video` (toggle: Smooth Motion) |
| Desktop wallpaper mode / Video wall (grid split) | `[PLANNED]` | Wayland layer-shell / multi-window tile rect crop | `Video → Advanced ▸` |
| 360° equirectangular video view (drag to pan) | `[POST-1.0]` | Spherical projection `.glsl` shader in `libplacebo` | Auto-enabled on spherical metadata tag |
| Custom AI / anime upscaling shader packs (Anime4K / FSRCNNX) | `[POST-1.0]` | Curated `.glsl` preset pack downloader | `Effects → Shaders` |

---

## 5. Subtitles & Captions

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Sidecar auto-discovery (`.ass/.ssa/.srt/.vtt`) | `[DONE]` | `vl-subtitle::discover_sidecar_subtitles` | Automatic on open |
| Add external subtitle file (+ drag-and-drop) | `[DONE]` | `dialogs::pick_subtitle` + `on_drop` | `Subtitle → Add Subtitle File…` |
| Embedded text/ASS/SSA/SRT/WebVTT live streaming (zero full-file scan) | `[DONE]` | `vl-demux` → `LiveSubEvent` → `ass_process_chunk` | `Subtitle → Embedded Tracks ▸` |
| Bitmap subtitles: **PGS (Blu-ray), VobSub (DVD), DVB** | `[PLANNED]` | Decode `AVSubtitle` bitmap rects in `vl-ffmpeg` → RGBA `PL_OVERLAY_NORMAL` in `placebo_shim.c` | `Subtitle → Embedded Tracks ▸` (seamless alongside text tracks) |
| Dual simultaneous subtitles (primary bottom + secondary top) | `[PARTIAL]` | `libass` dual slots exist in engine; add secondary track picker in menu | `Subtitle → Secondary Track ▸` |
| Toggle visibility, Disable, Clear | `[DONE]` | `RenderCmd::SetSubVisible` / `ClearSub` | Dock `CC`, `V`, `Subtitle` |
| Live delay (`±50 ms`, Reset) | `[DONE]` | `ass_set_delay_ms` | `Z`/`X`, `Subtitle`, `Effects → Sync` |
| **"Sync to Heard / Seen Line" (2-key VLC-killer sync!)** | `[PLANNED]` | Key `G` marks "heard audio", `H` marks "saw subtitle" → computes exact offset delta automatically | `Subtitle` menu, `Effects → Sync`, `G`/`H` |
| Font scale (`75%–200%` + fine `±10%`) | `[DONE]` | `vl_ass_set_font_scale` | `Subtitle → Scale ▸`, `Effects → Sync` |
| Style customization (font, color, outline, shadow, bg box, vertical margin, override ASS) | `[PLANNED]` | `ass_set_style_overrides` + style editor in `Preferences → Subtitles` | `Preferences → Subtitles` |
| Text encoding override (UTF-8, Shift-JIS, GBK, CP1252, ISO-8859-*) | `[PLANNED]` | `encoding_rs` in `vl-subtitle::decode_subtitle_bytes` | `Subtitle → Encoding ▸`, `Preferences → Subtitles` |
| Forced-only / SDH track preference & auto-select by language | `[PLANNED]` | `build_probe_result` parse disposition flags (`AV_DISPOSITION_FORCED`/`HEARING_IMPAIRED`) | `Preferences → Subtitles` |
| EIA-608 / EIA-708 Closed Captions | `[PLANNED]` | FFmpeg `AV_PKT_DATA_A53_CC` / `cc_dec` → `libass` | `Subtitle → Embedded Tracks ▸` |
| Online subtitle search & download (OpenSubtitles API) | `[PLANNED]` | User-supplied API key in `.env`/config; hash lookup + attach | `Subtitle → Download Subtitles…` |
| Local Whisper auto-subtitle generation | `[POST-1.0]` | Optional local `whisper.cpp` sidecar generating `.srt` | `Subtitle → Generate (AI Whisper)…` |

---

## 6. Streaming Out, Recording, Conversion & Media Tools

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Instant lossless stream recording (`Shift+R`) | `[DONE]` | `vl-media-tools::StreamRecorder` | `Media` menu, `Shift+R`, top-bar `● REC` pill |
| Recording live elapsed timer & output file size | `[PLANNED]` | Poll `std::fs::metadata` size + start `Instant` in `● REC` pill | Top-bar `● REC 01:14 · 42 MB` (click to stop) |
| A-B clip export (lossless MKV / animated GIF, async) | `[DONE]` | Background `vl-media-tools::export_clip` / `export_gif` | `Tools` / `Convert / Stream → Clip`, `Ctrl+K` |
| Animated WebP clip export | `[PLANNED]` | `ffmpeg -c:v libwebp` helper in `vl-media-tools` | `Convert / Stream → Clip` |
| Remux / Transcode (`Copy`, `H.264/MP4`, `H.265/MKV`, `VP9/WebM`, `FLAC`, `Opus`) | `[DONE]` | Background `vl-media-tools::transcode` | `Media → Convert / Save…` (`Convert / Stream`) |
| Batch conversion queue + live progress %, ETA, cancel & custom CRF/res/fps/sub burn-in | `[PLANNED]` | Parse `ffmpeg -progress pipe:1` into floating progress toast + queue tab | `Convert / Stream` modal + bottom-right job toast |
| Stream Out (re-stream via HTTP/HLS/RTSP/SRT/RTP/UDP) | `[PLANNED]` | `ffmpeg` output muxer builder in `vl-media-tools` | `Convert / Stream → Stream Out` tab |
| Chromecast / DLNA / AirPlay renderer casting | `[PLANNED]` | SSDP/mDNS discovery + local HTTP media server + cast control | `Playback → Cast to Device ▸` |
| Metadata / tag editor (title, artist, album, cover art, MKV track names) | `[PLANNED]` | `ffmpeg -c copy -metadata ...` (remux safe) | `Media Info → General` (inline edit + Save) |
| Thumbnail contact-sheet generator (e.g., 4×4 grid PNG) | `[PLANNED]` | Reuse `ThumbnailExtractor` across N evenly spaced timestamps | `Tools → Generate Contact Sheet…` |

---

## 7. Library, Playlist, Discovery & Watch Party

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Playlist / Queue drawer (add, reorder, remove, clear, click-play) | `[DONE]` | `PlayerView::playlist` | Dock `PL`, `Ctrl+P` |
| Playlist drag-and-drop reorder, multi-select, filter box, sort (name/dur/date), total runtime | `[PLANNED]` | Extend `render_playlist_panel` | `Playlist` drawer (`Ctrl+P`) |
| Playlist persistence (auto-restore last queue, save/load M3U8/XSPF) | `[PLANNED]` | SQLite `queue_items` table + M3U8/XSPF reader/writer | `Playlist` drawer header menu |
| SQLite WAL + FTS5 Library Drawer + smart playlists (`All/Recent/Continue/4K/Audio`) | `[DONE]` | `vl-library` (0.14 ms search @ 100k scale) | `View`/`Tools → Library`, `Ctrl+L` |
| DirectLook Peek (crash-isolated metadata preview) | `[DONE]` | `vl-probe-worker` IPC | `Library` row `Peek` button |
| Watch folders (auto-index new/deleted files) | `[PLANNED]` | Optional `notify` watcher feeding `vl-library` | `Preferences → Library` |
| Watched/Unwatched progress bar under each Library/Playlist row | `[PLANNED]` | Compute `resume_us / duration_us` from `playback_memory` | Subtle 2px bar inside `Library` & `Playlist` rows |
| IPTV M3U/M3U8 channels + XMLTV EPG parser | `[PARTIAL]` | Parsers + `--iptv` done; add searchable EPG grid view + channel groups + logos | `Library → Live TV` tab |
| LAN Discovery (UPnP/DLNA, SMB, SFTP, mDNS/Bonjour) | `[PLANNED]` | Browse local network media servers in `vl-network` | `Library → Network` tab |
| Podcasts / RSS & Internet Radio directories | `[PLANNED]` | RSS/Atom XML parser + Icecast directory in `vl-network` | `Library → Radio & Podcasts` tab |
| **Beam** authenticated LAN watch-party | `[PARTIAL]` | TCP sync host/guest works via CLI (`--beam-host`/`--beam-join`); add UI dialog, room code copy, & chat toast | `Tools → Watch Party (Beam)…` |
| Multi-tab media playback (resume saved on `Ctrl+W`) | `[DONE]` | `PlayerView::tabs` | Titlebar pills, `Ctrl+N`/`Ctrl+Tab`/`Ctrl+W` |
| Private / Incognito mode (no history/resume/recent writes) | `[PLANNED]` | Skip `save_memory` & `record_probe` when enabled | `Media → Private Session` toggle |

---

## 8. Quality of Life (QoL — Modern Polish Beyond Classic VLC)

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| **Non-Intrusive Resume Pill** *(explicit request!)* | `[PLANNED]` | Read `vl-library::load_memory` on open instead of silently jumping. If `resume_us > 5_000_000` **and** (`resume_us < 96%` OR was previously paused/ended mid-file), start cleanly and show a sleek frosted floating pill above the bottom dock: **`Resume from 24:18?`** `[Resume (Enter)]` `[Start Over]` `[×]`. Auto-dismisses after `8 s` without blocking playback. Preference mode: *Ask (default) · Auto-Resume · Off*. | Floating pill above dock (`bottom: 84px`, centered or right-aligned), never modal |
| **Undo Accidental Seek** | `[PLANNED]` | Save `prev_seek_pos_us` on seek > 5 s; show tiny 4 s toast chip `[Undo Seek]` + `Ctrl+Z` hotkey | Floating pill above seek bar + `Ctrl+Z` |
| **Auto-Load Next Sibling File in Folder** | `[PLANNED]` | Natural-sort scan of parent directory (`E01` → `E02`) when queue has 1 item | `Preferences → Playback` toggle |
| **Next-Episode / Up-Next Countdown Pill** | `[PLANNED]` | At 15 s remaining (or EOF), non-intrusive pill `"Up next: Ep 02 in 5 s"` `[Play Now]` `[Cancel]` | Floating pill bottom-right |
| **Skip Intro / Outro / Credits Pill** | `[PLANNED]` | Match chapter titles (`Opening`, `Intro`, `OP`, `Ending`, `ED`, `Credits`, `Recap`) → show `[Skip Intro]` pill while inside chapter | Floating pill bottom-right |
| **Inhibit Screen Saver / Display Sleep During Video** | `[PLANNED]` | Linux D-Bus `org.freedesktop.ScreenSaver` / Portal inhibit; Windows `SetThreadExecutionState` (`vl-platform-*`) | Automatic when `Playing && has_video_track` (toggle in `Preferences → General`) |
| **Sleep Timer / Action After Playback** | `[PLANNED]` | Timer (`15/30/45/60 min` or end-of-item/playlist) → Stop / Quit / Suspend | `Tools → Sleep Timer ▸`, `Playback` |
| **Rich Hover Preview Card** | `[PARTIAL]` | Keyframe thumb (8-bit + 10-bit!) + timecode done; add chapter name & active subtitle line snippet | Above `seek-track` on hover |
| **Mouse & Trackpad Gestures** | `[PARTIAL]` | Scroll volume, double-click fullscreen, single-click dismiss menu done; add middle-click play/pause, right-click context menu, `Shift+Scroll` seek | Window canvas |
| **Boss Key (instant mute + minimize/hide)** | `[PLANNED]` | Global/window shortcut pausing, muting & minimizing in 1 press | `Preferences → Hotkeys` (unbound or user-chosen) |
| **Per-File Persistent Profile** | `[PARTIAL]` | Resume pos, sub paths, sub delay, speed already saved in SQLite; extend to audio track, audio delay, video aspect/crop/zoom, color preset | Automatic per-file (`vl-library::playback_memory`) |
| **Audio-Only Studio Mode** | `[PARTIAL]` | Waveform timeline done; add embedded album art (`APIC`/attached pic), synced `.lrc` lyrics, live spectrum | Automatic for audio-only tracks |
| **Non-Blocking Job Progress Toasts** | `[PLANNED]` | Compact frosted pill stacked top-right for Convert, Clip, Snapshot, Index, Sub Download | Top-right floating toast |
| **System-Matched Theme + Glass Opacity & Accent Customization** | `[PARTIAL]` | 5 WCAG AA themes + hot-reload done; add system dark/light follow, glass blur/opacity slider, accent override | `Preferences → Appearance`, `Tools → Theme` |
| **Unified Right-Click Context Menu** | `[PLANNED]` | Generated from shared `ActionRegistry` (Play/Pause, Jump, Tracks, Subs, Aspect/Crop, Speed, Info, PL) | Right-click anywhere on video canvas |
| **Startup Health & Missing-Driver Hint** | `[PLANNED]` | Subtle one-time dismissible tip in `Media Info` / `Preferences → Video` when `intel-media-va-driver` isn't installed | `Preferences → Video & GPU` (never nags on launch) |

---

## 9. Power Tools, Remote Control, Automation & Preferences

| Feature | Status | How (Crate / Tech) | Where (UX Placement) |
| :--- | :--- | :--- | :--- |
| Unified `Preferences` modal (`Ctrl+,`) w/ search & Reset Defaults | `[PLANNED]` | TOML config persisted in `~/.config/veela/config.toml` (`%APPDATA%\veela\`) | `Tools → Preferences…` (`Ctrl+,`) |
| Hotkey Editor w/ conflict detection + VLC/mpv presets | `[PLANNED]` | JSON/TOML keymap table driving `on_key_down` | `Preferences → Hotkeys` |
| Command Palette (`Ctrl+K`) | `[DONE]` | `vl-ui::CommandPalette` | `Ctrl+K`, `Tools` |
| Nerd Stats Inspector (`Ctrl+Shift+I` / `I`) w/ real dropped count | `[DONE]` | `vl-ui::format_nerd_stats` + `present_dropped` | Top-left glass overlay |
| Live Messages / Log Viewer (filter Debug/Info/Warn/Error, copy/export) | `[PLANNED]` | Ring-buffer `tracing` subscriber layer | `Tools → Messages / Logs` |
| Full MPRIS2 D-Bus controls (`Next`/`Prev`/`Seek`/`PropertiesChanged`/art) | `[PARTIAL]` | Play/Pause/Stop/Volume/Meta done; wire `Next`/`Prev` playlist callbacks & `PropertiesChanged` signal | OS media widget / lock screen / media keys |
| Windows SMTC + named-pipe IPC + Mica/Acrylic | `[PARTIAL]` | Stubbed/ready in `vl-platform-win`; wire on Windows build target | Windows 11 shell |
| JSON-RPC 2.0 Unix socket IPC | `[DONE]` | `vl-remote::start_rpc_server` (`--ipc-rpc`) | Headless / scripting |
| LAN Web Remote (dark-glass UI + token auth) | `[PARTIAL]` | Server works via `--web-remote`; add UI toggle + QR code modal + track/sub controls | `Tools → Web Remote…`, `Preferences → Remote` |
| Plugin host & manifest validator | `[PARTIAL]` | Manifest schema in `vl-remote`; optional sandboxed WASM/script runner | `Preferences → Plugins` |
| Custom `theme.toml` + `icons/` hot-reload (`Ctrl+Shift+R`) | `[DONE]` | `vl-theme::ThemeRegistry` | `Tools → Theme`, `Ctrl+Shift+R` |
| Crash-isolated probe worker (`vl-probe-worker`) | `[DONE]` | `vl-probe::ProbeSupervisor` | Automatic in Library Peek / `--probe-isolated` |
| Portable mode + Config import/export JSON | `[PLANNED]` | Check `portable.flag` next to executable; export/import `config.toml` + hotkeys | `Preferences → General` |
| Full CLI flag parity (`--fullscreen`, `--loop`, `--start-time`, `--sub-file`, `--no-audio`, etc.) | `[PARTIAL]` | Core & power CLI flags done; add standard VLC playback flags | CLI |
| Keyboard Shortcuts & About modals | `[DONE]` | `ModalKind::Shortcuts` / `About` | `Help` menu |

---

## Phased Rollout Order (Recommended)

### Phase A — High-Impact QoL & Core UX (Zero Extra Heavy Deps)
1. **Non-Intrusive Resume Pill** (`Ask` / `Auto-Resume` / `Off`, `Enter` resume, `8 s` auto-fade, respects paused/ended-mid-file) — replaces silent auto-jump.
2. **Unified `ActionRegistry` + Right-Click Context Menu** (powers menubar, `Ctrl+K`, context menu, and hotkeys from one source).
3. **`Preferences` Modal (`Ctrl+,`)** persisted to `config.toml` + **Hotkey Editor** (VLC & mpv presets).
4. **Screen-Saver / Sleep Inhibit** while playing video + **Undo Seek** (`Ctrl+Z` toast) + **Next-Episode / Auto-Load Sibling / Skip Intro Pill**.
5. **Interactive 18-Band EQ Sliders + Preamp + Custom Presets** + **Recent Files** + **A-B Loop range fill** + **Exact-frame Screenshot (`last_frame` + clipboard)** + **Bookmark UI & seek bar pins**.
6. **G/H "Heard Audio / Saw Subtitle" 2-Key Sync**, **Secondary Subtitle Picker**, **Subtitle Style Overrides**, **Text Encoding Override**.
7. **Live `● REC` Timer & Size**, **Batch Convert Progress Bar + Cancel**, **Full MPRIS2 (`Next`/`Prev`/`PropertiesChanged`)**, **Live Logs Viewer**.

### Phase B — Deep Media & Codec Power
1. **Bitmap Subtitles** (`PGS` / `VobSub` / `DVB` → `PL_OVERLAY_NORMAL`).
2. **GPU Deinterlacing** (`pl_deinterlace_params`), **HDR Tone-Mapping Controls**, **Built-in `.glsl` Video Filters** (Sharpen, Denoise, Deband, Color FX), **Interactive Pan & Zoom / Manual Crop**.
3. **Audio Device Picker**, **ReplayGain / Loudness Norm**, **Spatializer / Vocal Remover / Pitch Shift / Downmix Matrix**, **Live FFT Spectrum Visualizer + Album Art + Synced `.lrc` Lyrics**.
4. **Metadata / Tag Editor**, **Contact-Sheet Generator**, **Playlist Drag-Reorder / Multi-Select / Persistence / M3U8+XSPF+PLS**, **UI for Beam Watch Party & Web Remote (w/ QR)**, **UI trigger for Dual-Pane Compare**, **Online OpenSubtitles Search (BYO key)**.

### Phase C — Devices, Discs, Capture & Casting
1. **Optical Discs** (DVD / Blu-ray / Audio CD / `.iso`).
2. **Capture Devices** (PipeWire / Portal Screen Capture, V4L2 Webcam, Microphone/Monitor Audio).
3. **Stream Out** (HTTP/HLS/RTSP/SRT/RTP/UDP muxer wizard).
4. **Casting** (Chromecast / DLNA / AirPlay renderer output).
5. **LAN Discovery** (UPnP/DLNA, SMB, SFTP, mDNS), **Watch Folders**, **IPTV EPG Grid + Radio/Podcasts**.

### Phase D — Post-v1.0
1. Local **Whisper** auto-subtitle generation.
2. Curated **AI / Anime Upscaling** shader packs.
3. **360°** equirectangular video viewer.
4. Sandboxed **WASM plugin** runtime.
5. **macOS** native backend + full **Windows 11** parity packaging (compatibility work in progress; currently Ubuntu/Linux releases only).
