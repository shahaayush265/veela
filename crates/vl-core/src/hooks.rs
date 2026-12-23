//! Priority-ordered, cancellable lifecycle hooks mirroring `mpv`'s hook model.

use crate::props::PropertyValue;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Standard playback lifecycle hook points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookKind {
    OnLoad,
    OnPreloaded,
    OnSeek,
    OnTrackChange,
    OnChapterChange,
    OnEof,
    OnUnload,
}

/// Mutable payload passed through priority-ordered hooks.
#[derive(Debug, Clone, Default)]
pub struct HookContext {
    pub data: BTreeMap<String, PropertyValue>,
    pub cancelled: bool,
}

type HookFn = Arc<dyn Fn(&mut HookContext) + Send + Sync>;

struct HookEntry {
    id: u64,
    priority: i32,
    cb: HookFn,
}

/// Dispatches lifecycle hooks in descending priority order with a total deadline budget.
#[derive(Default)]
pub struct HookRunner {
    hooks: BTreeMap<HookKind, Vec<HookEntry>>,
    next_id: u64,
}

impl std::fmt::Debug for HookRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookRunner")
            .field("kinds", &self.hooks.len())
            .finish()
    }
}

impl HookRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a hook callback (higher `priority` runs earlier). Returns hook ID for removal.
    pub fn register(
        &mut self,
        kind: HookKind,
        priority: i32,
        cb: impl Fn(&mut HookContext) + Send + Sync + 'static,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let list = self.hooks.entry(kind).or_default();
        list.push(HookEntry {
            id,
            priority,
            cb: Arc::new(cb),
        });
        list.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
        id
    }

    pub fn unregister(&mut self, id: u64) {
        for list in self.hooks.values_mut() {
            list.retain(|e| e.id != id);
        }
    }

    /// Executes hooks for `kind`, stopping early if cancelled or `budget` elapses.
    pub fn run(&self, kind: HookKind, ctx: &mut HookContext, budget: Duration) {
        let Some(list) = self.hooks.get(&kind) else {
            return;
        };
        let start = Instant::now();
        for entry in list {
            if ctx.cancelled || start.elapsed() >= budget {
                break;
            }
            (entry.cb)(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HookContext, HookKind, HookRunner};
    use crate::props::PropertyValue;
    use std::time::Duration;

    #[test]
    fn hooks_run_in_priority_order_and_respect_cancellation() {
        let mut runner = HookRunner::new();
        runner.register(HookKind::OnLoad, 10, |ctx| {
            ctx.data.insert("second".into(), PropertyValue::Bool(true));
        });
        runner.register(HookKind::OnLoad, 100, |ctx| {
            ctx.data
                .insert("url".into(), PropertyValue::String("rewritten://ok".into()));
            ctx.cancelled = true;
        });
        let mut ctx = HookContext::default();
        runner.run(HookKind::OnLoad, &mut ctx, Duration::from_millis(200));
        assert_eq!(
            ctx.data.get("url"),
            Some(&PropertyValue::String("rewritten://ok".into()))
        );
        // Lower-priority hook was skipped due to cancellation.
        assert!(!ctx.data.contains_key("second"));
    }
}
