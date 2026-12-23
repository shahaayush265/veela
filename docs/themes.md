# Custom Themes (`theme.toml` + `icons/`)

`veela` uses the same directory-based customization model as RustyFiles. Built-in themes (`graphite`, `porcelain`, `oled`, `nord`, `warm-studio`) are embedded at compile time for zero-disk-I/O startup, and user themes live in:

```text
~/.config/veela/themes/
└── MyTheme/
    ├── theme.toml
    └── icons/          # optional SVG glyph overrides
        ├── play.svg
        └── pause.svg
```

Press **`Ctrl+Shift+R`** (or run **Reload User Themes** in the `Ctrl+K` Command Palette) to hot-reload changes without restarting playback.

## Manifest Schema

```toml
name = "My Theme"
appearance = "dark" # or "light"
author = "you"
description = "Short description."

[colors]
window_bg = "#141518"
surface_bg = "#1C1E22"
surface_elevated = "#25282E"
glass_bg = "#1A1C20CC"   # 8-digit hex supports alpha
border_subtle = "#2E323A"
border_strong = "#434955"
text_primary = "#F2F4F8"
text_secondary = "#A6AEBC"
text_muted = "#7C8596"
accent = "#5BA8FF"
accent_hover = "#7ABBFF"
accent_fg = "#0B121D"
danger = "#F26D6D"
warning = "#F2B84B"
success = "#53C68C"
scrim = "#000000B3"

[metrics]
radius_sm = 6.0
radius_md = 10.0
radius_lg = 16.0
radius_pill = 999.0
hud_blur = 20.0
border_width = 1.0
```

## WCAG Contrast Validation

Run:

```bash
veela --check-contrast
```

All 5 built-in themes pass WCAG AA (`4.5:1` contrast) for `text_primary`, `text_secondary`, `glass_bg` composited over `window_bg`, and `accent_fg` on `accent`.
