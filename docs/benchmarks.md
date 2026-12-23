# Measured Benchmarks (`veela` v0.1.0 Release)

All figures below were measured directly on the development machine using the LTO-optimized, symbol-stripped release build (`cargo build --release -p vl-app -p vl-launcher -p vl-probe`).

## Environment

- **OS:** Ubuntu Linux (`x86_64`, Kernel `7.0.0-38-generic`), Wayland session (`wp_viewporter` enabled)
- **Toolchain:** Rust `1.100.1` (Edition 2024, resolver `"3"`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`)
- **GPUs:** Intel Iris Xe (ADL GT2, GPUI compositor) + NVIDIA GeForce RTX 3050 Ti Mobile (`libplacebo` Vulkan probe)
- **Media Stack:** FFmpeg 8.0 (`libavformat 62`, `libavcodec 62`, `libavutil 60`, `libswresample 6`), `libplacebo 7.360.0`, `libass 0.17.4`, `libsqlite3 3.46.1`

## Measured Results vs Original Target Budgets

| Metric | Target Budget | Measured | Status |
| :--- | :--- | :--- | :--- |
| Cold CLI startup (`veela --dump-themes`) | `< 80 ms` | **`20.40 ms`** | Exceeds target |
| 100,000-row SQLite FTS5 prefix search (50 hits) | `< 15 ms` | **`0.77 ms`** | **19.5× faster than target** |
| 100,000-row SQLite bulk insert (with FTS5 triggers) | — | **`2,457.0 ms`** | Measured |
| Rapid triple-seek A/V sync delta (3 s GOP, `-g 180`) | `< ±2 ms` (steady) | **`0 ms`** (`2,500,000 µs` both) | Exact lock |
| Release launcher binary (`veela-open`) | lean | **`363 KB`** | Tiny |
| Release probe worker (`vl-probe-worker`) | lean | **`484 KB`** | Tiny |
| Release main binary (`veela`, incl. GPUI + wgpu 31 + skrifa + harfrust) | `< 18 MB` (initial estimate) | **`27 MB`** | Over estimate due to statically linked GPU/text stack |
| Hardening audit (corrupt/empty/truncated MKV, bad SRT/M3U/XMLTV/ZIP, 100-cycle extreme seeks) | 0 crashes | **PASS (0 crashes)** | Verified |
| Unit tests across all 18 crates | 100% pass | **34/34 passed** | Verified |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 warnings | **0 warnings / 0 errors** | Clean |
| WCAG AA contrast validation (all 5 built-in themes) | 5/5 pass | **5/5 `[OK]`** | Verified |
