//! Dual-tier extension framework for Veela.
//!
//! - **Tier A (`VlExtension` trait):** Compile-time native Rust extensions.
//! - **Tier B (`VNode` + `SlotHost`):** Declarative, theme-aware UI trees mounted into
//!   structured slots with zero GPUI layout/paint cost when hidden and clean fault quarantine.

pub mod luau_host;
pub use luau_host::{LuauCommand, LuauEvent, LuauHost};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vl_core::{CommandRegistry, HookRunner, PropertyStore};

/// Explicit, clutter-free UI mount points inside Veela's GPUI root shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotId {
    OverlayHud,
    TimelineOverlay,
    LeftDrawer,
    RightDrawer,
    BottomOscAction,
    TopBarBadge,
    ContextMenuSection,
    SettingsPage,
    Modal,
    Toast,
}

/// Capabilities an external extension may request in `manifest.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Permission {
    #[serde(rename = "props:read")]
    PropsRead,
    #[serde(rename = "props:write")]
    PropsWrite,
    #[serde(rename = "commands")]
    Commands,
    #[serde(rename = "hooks")]
    Hooks,
    #[serde(rename = "ui:slots")]
    UiSlots,
    #[serde(rename = "fs:scoped")]
    FsScoped,
    #[serde(rename = "net:hosts")]
    NetHosts,
}

/// Parsed `~/.config/veela/extensions/<name>/manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub id: String,
    pub version: String,
    pub entry: String,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub slots: Vec<SlotId>,
}

/// Semantic typography variants inheriting Veela's active theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextVariant {
    Title,
    Body,
    Mono,
    Muted,
}

/// Semantic button variants inheriting Veela's active theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonVariant {
    Primary,
    Ghost,
    Icon,
}

/// Colored timeline marker segment rendered onto `SlotId::TimelineOverlay`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineSegment {
    pub start_sec: f64,
    pub end_sec: f64,
    pub label: String,
    pub token_color: String,
}

/// Declarative UI tree rendered natively into GPUI 0.3.0 widgets (never raw ASS overlays).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VNode {
    Col {
        gap: f32,
        children: Vec<VNode>,
    },
    Row {
        gap: f32,
        children: Vec<VNode>,
    },
    Stack {
        children: Vec<VNode>,
    },
    Spacer,
    Divider,
    AcrylicPanel {
        padding: f32,
        children: Vec<VNode>,
    },
    Card {
        padding: f32,
        children: Vec<VNode>,
    },
    Text {
        text: String,
        variant: TextVariant,
    },
    Badge {
        label: String,
        token_color: String,
    },
    ProgressBar {
        value: f32,
        max: f32,
    },
    Sparkline {
        samples: Vec<f32>,
        label: String,
    },
    TimelineMarkers {
        segments: Vec<TimelineSegment>,
    },
    Button {
        id: String,
        label: String,
        variant: ButtonVariant,
    },
    Toggle {
        id: String,
        label: String,
        bind: String,
    },
    Slider {
        id: String,
        bind: String,
        min: f64,
        max: f64,
    },
    ListItem {
        id: String,
        label: String,
        active: bool,
    },
}

/// Compile-time Tier A extension trait for built-in / first-party Rust modules.
pub trait VlExtension: Send + Sync {
    fn id(&self) -> &'static str;
    fn register(
        &self,
        props: &PropertyStore,
        commands: &mut CommandRegistry,
        hooks: &mut HookRunner,
    );
}

/// Retains mounted extension `VNode` trees per [`SlotId`] with instant quarantine on fault.
#[derive(Debug, Default)]
pub struct SlotHost {
    mounted: BTreeMap<(SlotId, String), VNode>,
    quarantined: Vec<String>,
}

impl SlotHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mounts or replaces an extension's `VNode` tree in `slot`.
    pub fn mount(&mut self, slot: SlotId, ext_id: impl Into<String>, tree: VNode) {
        let id = ext_id.into();
        if self.quarantined.contains(&id) {
            return;
        }
        self.mounted.insert((slot, id), tree);
    }

    /// Unmounts an extension from all slots (e.g. on disable, reload, or fault).
    pub fn unmount_extension(&mut self, ext_id: &str) {
        self.mounted.retain(|(_, id), _| id != ext_id);
    }

    /// Fault-isolates a misbehaving extension: unmounts all slots and blocks remounts until reload.
    pub fn quarantine(&mut self, ext_id: impl Into<String>) {
        let id = ext_id.into();
        self.unmount_extension(&id);
        if !self.quarantined.contains(&id) {
            self.quarantined.push(id);
        }
    }

    /// Clears quarantine so a hot-reloaded extension can mount again.
    pub fn clear_quarantine(&mut self, ext_id: &str) {
        self.quarantined.retain(|id| id != ext_id);
    }

    /// Returns mounted trees for `slot` (empty slice means 0 GPUI elements emitted).
    pub fn slot_nodes(&self, slot: SlotId) -> Vec<(&str, &VNode)> {
        self.mounted
            .iter()
            .filter(|((s, _), _)| *s == slot)
            .map(|((_, id), node)| (id.as_str(), node))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{ButtonVariant, ExtensionManifest, Permission, SlotHost, SlotId, VNode};

    #[test]
    fn slot_host_mounts_quarantines_and_reloads_cleanly() {
        let manifest: ExtensionManifest = toml::from_str(
            r#"
            id = "chapters-skip"
            version = "0.1.0"
            entry = "main.luau"
            permissions = ["props:read", "commands", "hooks", "ui:slots"]
            slots = ["overlay_hud", "timeline_overlay"]
            "#,
        )
        .unwrap();
        assert_eq!(manifest.id, "chapters-skip");
        assert!(manifest.permissions.contains(&Permission::UiSlots));

        let mut host = SlotHost::new();
        assert!(host.slot_nodes(SlotId::OverlayHud).is_empty());

        host.mount(
            SlotId::OverlayHud,
            "chapters-skip",
            VNode::Button {
                id: "skip-intro".into(),
                label: "Skip Intro".into(),
                variant: ButtonVariant::Primary,
            },
        );
        assert_eq!(host.slot_nodes(SlotId::OverlayHud).len(), 1);

        host.quarantine("chapters-skip");
        assert!(host.slot_nodes(SlotId::OverlayHud).is_empty());
        // Quarantined extensions cannot remount until reloaded.
        host.mount(SlotId::OverlayHud, "chapters-skip", VNode::Spacer);
        assert!(host.slot_nodes(SlotId::OverlayHud).is_empty());

        host.clear_quarantine("chapters-skip");
        host.mount(SlotId::OverlayHud, "chapters-skip", VNode::Spacer);
        assert_eq!(host.slot_nodes(SlotId::OverlayHud).len(), 1);
    }
}
