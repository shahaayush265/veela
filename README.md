# Veela

Website: https://shahaayush265.github.io/veela/

> **Release status (v1.0.1):** Only Ubuntu/Linux releases are currently operational. v1.0.1 is **Wayland only**; X11 support is planned for a future release. Windows and macOS compatibility work is in progress, and prebuilt packages for those platforms are not available yet.

A GPU-accelerated Rust media player built on **FFmpeg 8.0**, **libplacebo 7.360**, **libass 0.17.4**, lock-free **cpal + rtrb** audio, sandboxed **Luau** (`mlua`) extensions, and **GPUI 0.3.0**.

## Platform Status

| Platform | Status |
| :--- | :--- |
| **Ubuntu / Debian** | **Operational (Wayland only)** — APT repository, `.deb`, and `x86_64` `.tar.zst` releases. Requires a Wayland session; X11 support is planned for v1.0.1. |
| **Windows** | Compatibility work in progress — no release artifact yet |
| **macOS** | Compatibility work in progress — no release artifact yet |

## Highlights
- **Flagship Home File Explorer & Streaming UI**: Browse local folders with `Places`, mounted/unmounted drives (one-click `udisksctl` mount), smart breadcrumbs, `Ctrl+L` path editing, live filtering, Grid/List views, type-to-seek, persistent thumbnail & poster caches, duration/HDR badges, modern Now Playing mini-bar, rich `Media Details` (`Ctrl+J`), and a graceful delayed Pause Overlay with cast/crew/episode synopsis.
- **Native GPUI 0.3.0 interface** with rounded Acrylic backdrop blur, smooth open/close animations, Wayland client-side edge/corner resize handles, persisted window state, themes, tabs (`+` / `×`), and a first-run setup flow.
- **Hardware-accelerated playback** via VA-API on Linux (with `wp_viewporter` Wayland subsurface composition), zero-copy DMA-BUF presentation, HLS/DASH program-coherent track selection, and `0 ms` post-seek A/V sync.
- **Modularity & Extensions**: typed `PropertyStore`, `CommandRegistry`, `input.toml` keybindings, `HookRunner`, `profiles.toml`, sandboxed Luau worker (`vl-luau`) with watchdog quarantine, and `VNode` → GPUI slots.
- **Multi-shader `.glsl` support**: `mpv`-compatible `libplacebo` shader chain (`user_hooks[8]`) with `//!PARAM` inspection/mutation.
- **Dual-socket IPC**: single-instance handoff (`veela.sock`) and live JSON-IPC control (`veela-ipc.sock`).

## Verified Benchmark (`bbb_4k_30fps.mp4`, 3840×2160 30 fps H.264, `--release`, `VK_LOADER_DRIVERS_SELECT='*intel*'`)

| Metric | Veela `v1.0.0` | `mpv 0.41.0` | `VLC 3.0.23` |
|---|---:|---:|---:|
| **Cold start (median of 5)** | **285.0 ms** | 330.1 ms | 547 ms |
| **Peak RSS (UI hidden, `*intel*`)** | **249.2 MB** | 245.7 MB | 700.7 MB |
| **Default env RSS (no filter)** | **264.1 MB** | — | — |
| **Avg CPU (60s 4K30, UI hidden)** | **7.56%** | 6.33% | 151.9% |
| **Exact seek p50 / p95** | **269.9 / 520.9 ms** | 289.5 / 535.3 ms | — |
| **Fast seek p50 / p95** | **18.6 / 38.4 ms** | 51.6 / 59.8 ms | — |
| **Post-seek A/V sync** | **0 ms** | — | — |
| **Threads (`tokio` threads)** | **52 (`0`)** | 23 (`0`) | — |

## Building from Source
> The current v1.0.0 CI/CD pipeline targets Ubuntu/Linux only, and the build requires a Wayland session. X11 support is planned for v1.0.1. Windows and macOS builds are part of ongoing compatibility work.

```bash
cargo build --release -p vl-app
./target/release/veela /path/to/video.mp4
```

### Ubuntu / Debian (APT repository)

*Requires a Wayland session (X11 support planned for v1.0.1).*
```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://shahaayush265.github.io/veela/apt/veela-archive-keyring.gpg -o /tmp/veela-archive-keyring.gpg
sudo install -m 0644 /tmp/veela-archive-keyring.gpg /etc/apt/keyrings/veela-archive-keyring.gpg
sudo tee /etc/apt/sources.list.d/veela.sources >/dev/null <<'EOF'
Types: deb
URIs: https://shahaayush265.github.io/veela/apt
Suites: stable
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/veela-archive-keyring.gpg
EOF
sudo apt update && sudo apt install veela
```

Or install the `.deb` directly:
```bash
curl -fsSL https://github.com/shahaayush265/veela/releases/download/v1.0.1/veela_1.0.1_amd64.deb -o /tmp/veela.deb && sudo apt install /tmp/veela.deb
```

### Arch Linux (PKGBUILD)

*Requires a Wayland session (X11 support planned for v1.0.1).*
*(AUR new registrations are temporarily closed; `veela-bin` will be published once they reopen.)*
```bash
curl -fsSL https://raw.githubusercontent.com/shahaayush265/veela/main/packaging/aur/veela-bin/PKGBUILD -o PKGBUILD && makepkg -si
```

See [docs/extensions.md](docs/extensions.md) for authoring sandboxed Luau extensions, [CHANGELOG.md](CHANGELOG.md) for release notes, and [ROADMAP.md](ROADMAP.md) for upcoming plans.

## License
GPL-3.0-or-later
