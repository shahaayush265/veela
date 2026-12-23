//! Unified Command Registry and context-scoped keybindings (`~/.config/veela/input.toml`).

use crate::props::PropertyValue;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Input scope for context-aware keybindings.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum InputContext {
    #[default]
    Global,
    VideoFocused,
    DrawerOpen,
}

/// Metadata describing a registered command.
#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub name: String,
    pub description: String,
}

type CommandHandler = Arc<dyn Fn(&[PropertyValue]) -> Result<PropertyValue, String> + Send + Sync>;

struct RegisteredCommand {
    spec: CommandSpec,
    handler: CommandHandler,
}

/// Central registry for built-in and extension-registered commands.
#[derive(Default)]
pub struct CommandRegistry {
    commands: BTreeMap<String, RegisteredCommand>,
}

impl std::fmt::Debug for CommandRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandRegistry")
            .field("count", &self.commands.len())
            .finish()
    }
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        name: impl Into<String>,
        description: impl Into<String>,
        handler: impl Fn(&[PropertyValue]) -> Result<PropertyValue, String> + Send + Sync + 'static,
    ) {
        let name = name.into();
        self.commands.insert(
            name.clone(),
            RegisteredCommand {
                spec: CommandSpec {
                    name,
                    description: description.into(),
                },
                handler: Arc::new(handler),
            },
        );
    }

    pub fn execute(&self, name: &str, args: &[PropertyValue]) -> Result<PropertyValue, String> {
        let cmd = self
            .commands
            .get(name)
            .ok_or_else(|| format!("unknown command: {name}"))?;
        (cmd.handler)(args)
    }

    pub fn list(&self) -> Vec<CommandSpec> {
        self.commands.values().map(|c| c.spec.clone()).collect()
    }
}

/// A single keybinding entry loaded from `input.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub key: String,
    pub command: String,
    #[serde(default)]
    pub context: InputContext,
}

/// Composable keybinding map with context fallback (`specific -> global`).
#[derive(Debug, Default, Clone)]
pub struct KeyBindingMap {
    bindings: BTreeMap<(InputContext, String), String>,
}

impl KeyBindingMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(
        &mut self,
        context: InputContext,
        key: impl Into<String>,
        command: impl Into<String>,
    ) {
        self.bindings
            .insert((context, key.into().to_ascii_lowercase()), command.into());
    }

    pub fn resolve(&self, context: InputContext, key: &str) -> Option<&str> {
        let k = key.to_ascii_lowercase();
        self.bindings
            .get(&(context, k.clone()))
            .or_else(|| self.bindings.get(&(InputContext::Global, k)))
            .map(String::as_str)
    }

    pub fn load_toml(&mut self, raw: &str) -> Result<usize, String> {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            binding: Vec<KeyBinding>,
        }
        let parsed: File = toml::from_str(raw).map_err(|e| format!("invalid input.toml: {e}"))?;
        let count = parsed.binding.len();
        for b in parsed.binding {
            self.bind(b.context, b.key, b.command);
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandRegistry, InputContext, KeyBindingMap};
    use crate::props::PropertyValue;

    #[test]
    fn command_registry_and_context_keybindings_work() {
        let mut reg = CommandRegistry::new();
        reg.register("math.double", "Doubles an integer", |args| {
            let n = args.first().and_then(PropertyValue::as_i64).unwrap_or(0);
            Ok(PropertyValue::Int(n * 2))
        });
        assert_eq!(
            reg.execute("math.double", &[PropertyValue::Int(21)]),
            Ok(PropertyValue::Int(42))
        );
        assert!(reg.execute("missing.cmd", &[]).is_err());

        let mut map = KeyBindingMap::new();
        map.load_toml(
            r#"
            [[binding]]
            key = "Space"
            command = "playback.toggle"
            context = "global"

            [[binding]]
            key = "Escape"
            command = "drawer.close"
            context = "drawer_open"
            "#,
        )
        .unwrap();
        assert_eq!(
            map.resolve(InputContext::VideoFocused, "space"),
            Some("playback.toggle")
        );
        assert_eq!(
            map.resolve(InputContext::DrawerOpen, "escape"),
            Some("drawer.close")
        );
    }
}
