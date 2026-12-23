# Veela Extension Authoring Guide

Veela extensions render **real, theme-aware GPUI components** via declarative `VNode` trees instead of raw ASS subtitle drawing.

## Minimal Extension (`~/.config/veela/extensions/hello/`)

`manifest.toml`:
```toml
id = "hello"
version = "0.1.0"
entry = "main.luau"
permissions = ["props:read", "commands", "ui:slots"]
slots = ["overlay_hud"]
```

## Available `SlotId` Mount Points
`overlay_hud`, `timeline_overlay`, `left_drawer`, `right_drawer`, `bottom_osc_action`, `top_bar_badge`, `context_menu_section`, `settings_page`, `modal`, `toast`.

## Core Primitives (`vl-plugin::VNode`)
- **Layout:** `Col`, `Row`, `Stack`, `Spacer`, `Divider`, `AcrylicPanel`, `Card`
- **Display:** `Text` (`title`/`body`/`mono`/`muted`), `Badge`, `ProgressBar`, `Sparkline`, `TimelineMarkers`
- **Interactive:** `Button` (`primary`/`ghost`/`icon`), `Toggle`, `Slider`, `ListItem`

## Reactive Core APIs (`vl-core`)
- **`PropertyStore` (`vl-core::props`)**: observe dotted paths (`media.video.height`, `playback.time_pos`) with `ThrottlePolicy::Immediate` or `Coalesced(Duration)`.
- **`CommandRegistry` (`vl-core::commands`)**: register actions callable from `input.toml`, Command Palette, or JSON-IPC.
- **`HookRunner` (`vl-core::hooks`)**: priority-ordered lifecycle hooks (`OnLoad`, `OnSeek`, `OnTrackChange`, `OnEof`, `OnUnload`) with timeout budgets.
- **`AutoProfile` (`vl-core::profiles`)**: declarative rules (`media.video.height >= 2160 && media.video.hdr == true`).
