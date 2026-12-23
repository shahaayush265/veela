//! Typed, hierarchical, observable Property Store analogous to `mpv`'s property system.
//!
//! Supports glob observers, throttled/coalesced notifications for high-frequency keys like
//! `playback.time_pos`, and extension-owned namespaces (`ext.<id>.*`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Dynamically typed property value exposed to commands, auto-profiles, IPC, and extensions.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PropertyValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<PropertyValue>),
    Map(BTreeMap<String, PropertyValue>),
    #[default]
    Null,
}

impl PropertyValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(i) => Some(*i as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Controls how frequently an observer callback fires for high-frequency property updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottlePolicy {
    /// Fire synchronously on every change (e.g. `media.hdr`, `playback.paused`).
    Immediate,
    /// Fire at most once per `Duration`, coalescing intermediate updates (e.g. `playback.time_pos`).
    Coalesced(Duration),
}

type ObserverFn = Arc<dyn Fn(&str, &PropertyValue) + Send + Sync>;

struct ObserverEntry {
    id: u64,
    pattern: String,
    throttle: ThrottlePolicy,
    last_fired: Option<Instant>,
    cb: ObserverFn,
}

/// Thread-safe hierarchical property bus shared across core engine, IPC, profiles, and plugins.
#[derive(Default)]
pub struct PropertyStore {
    values: RwLock<BTreeMap<String, PropertyValue>>,
    observers: RwLock<Vec<ObserverEntry>>,
    next_id: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for PropertyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.values.read().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("PropertyStore")
            .field("keys", &count)
            .finish()
    }
}

impl PropertyStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads a property value by dotted path (e.g. `media.video.height`).
    pub fn get(&self, path: &str) -> Option<PropertyValue> {
        self.values.read().ok()?.get(path).cloned()
    }

    /// Sets a property value and notifies matching observers honoring their [`ThrottlePolicy`].
    pub fn set(&self, path: impl Into<String>, value: PropertyValue) {
        let path = path.into();
        if let Ok(mut map) = self.values.write() {
            if map.get(&path) == Some(&value) {
                return;
            }
            map.insert(path.clone(), value.clone());
        }
        let now = Instant::now();
        let to_call: Vec<ObserverFn> = if let Ok(mut obs) = self.observers.write() {
            obs.iter_mut()
                .filter_map(|e| {
                    if !glob_matches(&e.pattern, &path) {
                        return None;
                    }
                    let ready = match (e.throttle, e.last_fired) {
                        (ThrottlePolicy::Immediate, _) | (_, None) => true,
                        (ThrottlePolicy::Coalesced(min_gap), Some(prev)) => {
                            now.duration_since(prev) >= min_gap
                        }
                    };
                    if ready {
                        e.last_fired = Some(now);
                        Some(Arc::clone(&e.cb))
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        for cb in to_call {
            cb(&path, &value);
        }
    }

    /// Subscribes to changes on a property path or glob (e.g. `media.*`, `ext.stats.*`).
    /// Returns an observer ID usable with [`Self::unobserve`].
    pub fn observe(
        &self,
        pattern: impl Into<String>,
        throttle: ThrottlePolicy,
        cb: impl Fn(&str, &PropertyValue) + Send + Sync + 'static,
    ) -> u64 {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if let Ok(mut obs) = self.observers.write() {
            obs.push(ObserverEntry {
                id,
                pattern: pattern.into(),
                throttle,
                last_fired: None,
                cb: Arc::new(cb),
            });
        }
        id
    }

    /// Removes a previously registered observer by ID.
    pub fn unobserve(&self, id: u64) {
        if let Ok(mut obs) = self.observers.write() {
            obs.retain(|e| e.id != id);
        }
    }

    /// Returns a snapshot of all keys matching `prefix`.
    pub fn snapshot_prefix(&self, prefix: &str) -> BTreeMap<String, PropertyValue> {
        self.values
            .read()
            .map(|m| {
                m.iter()
                    .filter(|(k, _)| k.starts_with(prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Simple wildcard matcher supporting `*` (matches any sequence of characters).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    if pattern == "*" || pattern == text {
        return true;
    }
    let Some((prefix, suffix)) = pattern.split_once('*') else {
        return false;
    };
    text.starts_with(prefix) && text[prefix.len()..].ends_with(suffix)
}

#[cfg(test)]
mod tests {
    use super::{PropertyStore, PropertyValue, ThrottlePolicy, glob_matches};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn glob_and_throttled_observers_work() {
        assert!(glob_matches("media.*", "media.video.height"));
        assert!(!glob_matches("audio.*", "media.video.height"));
        assert!(glob_matches("*", "anything"));

        let store = PropertyStore::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h_clone = Arc::clone(&hits);
        let id = store.observe(
            "playback.*",
            ThrottlePolicy::Coalesced(Duration::from_secs(60)),
            move |_k, _v| {
                h_clone.fetch_add(1, Ordering::Relaxed);
            },
        );
        store.set("playback.time_pos", PropertyValue::Float(1.0));
        store.set("playback.time_pos", PropertyValue::Float(2.0));
        store.set("playback.time_pos", PropertyValue::Float(3.0));
        // Coalesced window suppresses repeats 2 & 3.
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        store.unobserve(id);
        store.set("playback.paused", PropertyValue::Bool(true));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert_eq!(
            store.get("playback.paused"),
            Some(PropertyValue::Bool(true))
        );
    }
}
