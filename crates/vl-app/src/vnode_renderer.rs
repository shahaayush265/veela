//! Declarative `VNode` -> GPUI 0.3.0 reconciler for extension UI slots.
//!
//! Renders native GPUI elements inheriting Veela's active theme tokens, with zero
//! elements emitted when a slot is empty.

#![allow(dead_code)]

use gpui::{AnyElement, IntoElement, div, prelude::*, px, rgb, rgba};
use std::sync::Arc;
use vl_core::{PropertyStore, PropertyValue};
use vl_plugin::{ButtonVariant, TextVariant, VNode};

/// Theme palette tokens passed to the `VNode` renderer so extensions match the active theme.
#[derive(Debug, Clone, Copy)]
pub struct VNodePalette {
    pub surface: u32,
    pub card: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub danger: u32,
}

impl Default for VNodePalette {
    fn default() -> Self {
        Self {
            surface: 0x161920e0,
            card: 0x1e222ce6,
            border: 0xffffff1f,
            text: 0xf4f6faff,
            muted: 0x9aa4b2ff,
            accent: 0x3b82f6ff,
            danger: 0xef4444ff,
        }
    }
}

fn resolve_token_color(token: &str, pal: &VNodePalette) -> u32 {
    match token {
        "accent" | "primary" => pal.accent,
        "danger" | "error" => pal.danger,
        "muted" => pal.muted,
        "surface" => pal.surface,
        "card" => pal.card,
        _ => pal.accent,
    }
}

/// Callback invoked asynchronously when a user interacts with a `VNode` control.
pub type VNodeActionCb = Arc<dyn Fn(String, String, PropertyValue) + Send + Sync + 'static>;

/// Renders a single [`VNode`] subtree into a native GPUI `AnyElement`.
pub fn render_vnode(
    ext_id: &str,
    node: &VNode,
    pal: &VNodePalette,
    props: &Arc<PropertyStore>,
    on_action: &VNodeActionCb,
) -> AnyElement {
    match node {
        VNode::Col { gap, children } => {
            let mut el = div().flex().flex_col().gap(px(*gap));
            for c in children {
                el = el.child(render_vnode(ext_id, c, pal, props, on_action));
            }
            el.into_any_element()
        }
        VNode::Row { gap, children } => {
            let mut el = div().flex().flex_row().items_center().gap(px(*gap));
            for c in children {
                el = el.child(render_vnode(ext_id, c, pal, props, on_action));
            }
            el.into_any_element()
        }
        VNode::Stack { children } => {
            let mut el = div().relative();
            for c in children {
                el = el.child(render_vnode(ext_id, c, pal, props, on_action));
            }
            el.into_any_element()
        }
        VNode::Spacer => div().flex_1().into_any_element(),
        VNode::Divider => div()
            .w_full()
            .h(px(1.0))
            .bg(rgba(pal.border))
            .into_any_element(),
        VNode::AcrylicPanel { padding, children } => {
            let mut el = div()
                .flex()
                .flex_col()
                .p(px(*padding))
                .rounded(px(12.0))
                .bg(rgba(pal.surface))
                .border_1()
                .border_color(rgba(pal.border));
            for c in children {
                el = el.child(render_vnode(ext_id, c, pal, props, on_action));
            }
            el.into_any_element()
        }
        VNode::Card { padding, children } => {
            let mut el = div()
                .flex()
                .flex_col()
                .p(px(*padding))
                .rounded(px(10.0))
                .bg(rgba(pal.card))
                .border_1()
                .border_color(rgba(pal.border));
            for c in children {
                el = el.child(render_vnode(ext_id, c, pal, props, on_action));
            }
            el.into_any_element()
        }
        VNode::Text { text, variant } => {
            let (color, size) = match variant {
                TextVariant::Title => (rgba(pal.text), 14.0),
                TextVariant::Body => (rgba(pal.text), 12.0),
                TextVariant::Mono => (rgba(pal.text), 11.5),
                TextVariant::Muted => (rgba(pal.muted), 11.0),
            };
            div()
                .text_color(color)
                .text_size(px(size))
                .child(text.clone())
                .into_any_element()
        }
        VNode::Badge { label, token_color } => {
            let col = resolve_token_color(token_color, pal);
            div()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .bg(rgba((col & 0xffffff00) | 0x33))
                .text_color(rgb(col >> 8))
                .text_size(px(10.5))
                .child(label.clone())
                .into_any_element()
        }
        VNode::ProgressBar { value, max } => {
            let frac = if *max > 0.0 {
                (*value / *max).clamp(0.0, 1.0)
            } else {
                0.0
            };
            div()
                .w_full()
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(rgba(pal.border))
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(frac))
                        .rounded(px(2.0))
                        .bg(rgba(pal.accent)),
                )
                .into_any_element()
        }
        VNode::Sparkline { samples, label } => {
            let max = samples.iter().copied().fold(1.0_f32, f32::max).max(0.001);
            let mut bars = div().flex().flex_row().items_end().gap(px(1.5)).h(px(24.0));
            for s in samples.iter().rev().take(32).rev() {
                let h = (*s / max).clamp(0.08, 1.0) * 24.0;
                bars = bars.child(
                    div()
                        .w(px(3.0))
                        .h(px(h))
                        .rounded(px(1.0))
                        .bg(rgba(pal.accent)),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgba(pal.muted))
                        .child(label.clone()),
                )
                .child(bars)
                .into_any_element()
        }
        VNode::TimelineMarkers { segments } => {
            let dur = props
                .get("playback.duration")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0)
                .max(1.0);
            let mut row = div().relative().w_full().h(px(4.0));
            for seg in segments {
                let left = (seg.start_sec / dur).clamp(0.0, 1.0) as f32;
                let width = ((seg.end_sec - seg.start_sec) / dur)
                    .clamp(0.005, 1.0 - f64::from(left)) as f32;
                let col = resolve_token_color(&seg.token_color, pal);
                row = row.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(gpui::relative(left))
                        .w(gpui::relative(width))
                        .bg(rgba(col)),
                );
            }
            row.into_any_element()
        }
        VNode::Button { id, label, variant } => {
            let (bg, fg) = match variant {
                ButtonVariant::Primary => (rgba(pal.accent), rgba(0xffffffff)),
                ButtonVariant::Ghost | ButtonVariant::Icon => (rgba(pal.border), rgba(pal.text)),
            };
            let ext = ext_id.to_string();
            let act = id.clone();
            let cb = Arc::clone(on_action);
            div()
                .id(gpui::ElementId::Name(format!("vl-btn-{ext}-{act}").into()))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(bg)
                .text_color(fg)
                .text_size(px(12.0))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    cb(ext.clone(), act.clone(), PropertyValue::Bool(true));
                })
                .child(label.clone())
                .into_any_element()
        }
        VNode::Toggle { id, label, bind } => {
            let active = props.get(bind).and_then(|v| v.as_bool()).unwrap_or(false);
            let props_c = Arc::clone(props);
            let bind_c = bind.clone();
            let ext = ext_id.to_string();
            let act = id.clone();
            let cb = Arc::clone(on_action);
            div()
                .id(gpui::ElementId::Name(format!("vl-tgl-{ext}-{act}").into()))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    let next = !active;
                    // Native-speed direct PropertyStore update (no round-trip through Luau).
                    props_c.set(bind_c.clone(), PropertyValue::Bool(next));
                    cb(ext.clone(), act.clone(), PropertyValue::Bool(next));
                })
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgba(pal.text))
                        .child(label.clone()),
                )
                .child(
                    div()
                        .w(px(28.0))
                        .h(px(16.0))
                        .rounded(px(8.0))
                        .bg(if active {
                            rgba(pal.accent)
                        } else {
                            rgba(pal.border)
                        }),
                )
                .into_any_element()
        }
        VNode::Slider { id, bind, min, max } => {
            let cur = props.get(bind).and_then(|v| v.as_f64()).unwrap_or(*min);
            let span = (*max - *min).max(0.0001);
            let frac = ((cur - *min) / span).clamp(0.0, 1.0) as f32;
            let props_down = Arc::clone(props);
            let props_move = Arc::clone(props);
            let bind_down = bind.clone();
            let bind_move = bind.clone();
            let ext_down = ext_id.to_string();
            let ext_move = ext_id.to_string();
            let act_down = id.clone();
            let act_move = id.clone();
            let min_v = *min;
            let max_v = *max;
            let cb_down = Arc::clone(on_action);
            let cb_move = Arc::clone(on_action);
            div()
                .id(gpui::ElementId::Name(
                    format!("vl-sld-{ext_down}-{act_down}").into(),
                ))
                .w_full()
                .h(px(22.0))
                .py(px(4.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |ev, _, cx| {
                    cx.stop_propagation();
                    let norm = (f64::from(ev.position.x) / 180.0).clamp(0.0, 1.0);
                    let next = min_v + norm * (max_v - min_v);
                    props_down.set(bind_down.clone(), PropertyValue::Float(next));
                    cb_down(
                        ext_down.clone(),
                        act_down.clone(),
                        PropertyValue::Float(next),
                    );
                })
                .on_mouse_move(move |ev, _, cx| {
                    if ev.pressed_button != Some(gpui::MouseButton::Left) {
                        return;
                    }
                    cx.stop_propagation();
                    let norm = (f64::from(ev.position.x) / 180.0).clamp(0.0, 1.0);
                    let next = min_v + norm * (max_v - min_v);
                    props_move.set(bind_move.clone(), PropertyValue::Float(next));
                    cb_move(
                        ext_move.clone(),
                        act_move.clone(),
                        PropertyValue::Float(next),
                    );
                })
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded(px(3.0))
                        .bg(rgba(pal.border))
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(frac))
                                .rounded(px(3.0))
                                .bg(rgba(pal.accent)),
                        ),
                )
                .into_any_element()
        }
        VNode::ListItem { id, label, active } => {
            let ext = ext_id.to_string();
            let act = id.clone();
            let cb = Arc::clone(on_action);
            div()
                .id(gpui::ElementId::Name(format!("vl-li-{ext}-{act}").into()))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(if *active {
                    rgba(pal.border)
                } else {
                    rgba(0x00000000)
                })
                .text_color(rgba(pal.text))
                .text_size(px(12.0))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    cb(ext.clone(), act.clone(), PropertyValue::Bool(true));
                })
                .child(label.clone())
                .into_any_element()
        }
    }
}
