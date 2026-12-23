//! Sandboxed Luau (`mlua`) worker host for Tier B user extensions.
//!
//! Runs on a single dedicated OS thread (`vl-luau`) communicating over bounded
//! `crossbeam_channel` queues — zero `tokio` threads, zero locks on decode/audio hot paths.

use crate::{ExtensionManifest, Permission, SlotHost, SlotId, VNode};
use crossbeam_channel::{Receiver, Sender, bounded};
use mlua::{Lua, LuaSerdeExt, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vl_core::{PropertyStore, PropertyValue, ThrottlePolicy};

/// Default per-VM memory cap (16 MB).
pub const DEFAULT_VM_MEMORY_LIMIT: usize = 16 * 1024 * 1024;
/// Default watchdog budget for UI/event callbacks (50 ms).
pub const DEFAULT_CALLBACK_BUDGET: Duration = Duration::from_millis(50);
/// Default watchdog budget for initial load / reload (200 ms).
pub const DEFAULT_LOAD_BUDGET: Duration = Duration::from_millis(200);

/// Messages sent from `vl-app` to the `vl-luau` worker thread.
#[derive(Debug)]
pub enum LuauCommand {
    /// Load or reload all extensions from a directory.
    ScanDir(PathBuf),
    /// Reload a single extension by ID.
    Reload(String),
    /// Deliver a UI interaction event (`on_click`, `on_change`, `on_submit`).
    UiEvent {
        ext_id: String,
        action_id: String,
        payload: PropertyValue,
    },
    /// Notify observers of a property change.
    PropertyChanged { path: String, value: PropertyValue },
    /// Execute a hook kind across loaded extensions.
    RunHook { kind: String, path: String },
    /// Shut down the worker thread cleanly.
    Shutdown,
}

/// Notifications sent from `vl-luau` back to `vl-app`.
#[derive(Debug, Clone)]
pub enum LuauEvent {
    /// A slot tree was mounted, updated, or unmounted.
    SlotsDirty,
    /// Non-intrusive toast notification (e.g. from extension or fault quarantine).
    Toast { message: String },
    /// An extension requested a player command execution.
    ExecuteCommand {
        name: String,
        args: Vec<PropertyValue>,
    },
    /// An extension was quarantined due to error, OOM, or watchdog timeout.
    Quarantined { ext_id: String, reason: String },
}

/// Handle held by `vl-app` to communicate with the dedicated `vl-luau` thread.
pub struct LuauHost {
    cmd_tx: Sender<LuauCommand>,
    evt_rx: Receiver<LuauEvent>,
    slots: Arc<Mutex<SlotHost>>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LuauHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauHost").finish()
    }
}

impl LuauHost {
    /// Spawns the dedicated `vl-luau` worker thread sharing `props` and `slots`.
    pub fn spawn(props: Arc<PropertyStore>, slots: Arc<Mutex<SlotHost>>) -> Self {
        let (cmd_tx, cmd_rx) = bounded::<LuauCommand>(256);
        let (evt_tx, evt_rx) = bounded::<LuauEvent>(256);
        let slots_worker = Arc::clone(&slots);

        let handle = thread::Builder::new()
            .name("vl-luau".into())
            .spawn({
                let cmd_tx_worker = cmd_tx.clone();
                move || worker_loop(props, slots_worker, cmd_tx_worker, cmd_rx, evt_tx)
            })
            .ok();

        Self {
            cmd_tx,
            evt_rx,
            slots,
            handle,
        }
    }

    /// Scans `dir` for extension subdirectories containing `manifest.toml`.
    pub fn scan_dir(&self, dir: impl Into<PathBuf>) {
        let _ = self.cmd_tx.try_send(LuauCommand::ScanDir(dir.into()));
    }

    /// Hot-reloads an extension by ID without interrupting playback.
    pub fn reload(&self, ext_id: impl Into<String>) {
        let _ = self.cmd_tx.try_send(LuauCommand::Reload(ext_id.into()));
    }

    /// Sends a UI event from GPUI back to the owning extension asynchronously.
    pub fn send_ui_event(
        &self,
        ext_id: impl Into<String>,
        action_id: impl Into<String>,
        payload: PropertyValue,
    ) {
        let _ = self.cmd_tx.try_send(LuauCommand::UiEvent {
            ext_id: ext_id.into(),
            action_id: action_id.into(),
            payload,
        });
    }

    /// Triggers a lifecycle hook on the worker thread.
    pub fn run_hook(&self, kind: impl Into<String>, path: impl Into<String>) {
        let _ = self.cmd_tx.try_send(LuauCommand::RunHook {
            kind: kind.into(),
            path: path.into(),
        });
    }

    /// Notifies the worker of a changed property (non-blocking).
    pub fn notify_property(&self, path: impl Into<String>, value: PropertyValue) {
        let _ = self.cmd_tx.try_send(LuauCommand::PropertyChanged {
            path: path.into(),
            value,
        });
    }

    /// Drains pending events without blocking (safe to call from GPUI tick/render).
    pub fn poll_events(&self) -> Vec<LuauEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    /// Returns a reference to the shared `SlotHost`.
    pub fn slots(&self) -> &Arc<Mutex<SlotHost>> {
        &self.slots
    }

    /// Stops the worker thread cleanly.
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.try_send(LuauCommand::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LuauHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LoadedExt {
    manifest: ExtensionManifest,
    dir: PathBuf,
    lua: Lua,
    armed_deadline: Arc<Mutex<Option<Instant>>>,
    timed_out: Arc<AtomicBool>,
    observers: Vec<(String, u64, String)>, // (pattern, prop_observer_id, lua_registry_key)
    hooks: Vec<(String, i32, String)>,     // (kind, priority, lua_registry_key)
    event_handler_key: Option<String>,
    observer_ids: Vec<u64>,
}

impl LoadedExt {
    fn arm_watchdog(&self, budget: Duration) {
        self.timed_out.store(false, Ordering::SeqCst);
        if let Ok(mut d) = self.armed_deadline.lock() {
            *d = Some(Instant::now() + budget);
        }
    }

    fn disarm_watchdog(&self) {
        if let Ok(mut d) = self.armed_deadline.lock() {
            *d = None;
        }
    }
}

fn worker_loop(
    props: Arc<PropertyStore>,
    slots: Arc<Mutex<SlotHost>>,
    cmd_tx: Sender<LuauCommand>,
    cmd_rx: Receiver<LuauCommand>,
    evt_tx: Sender<LuauEvent>,
) {
    let mut exts: BTreeMap<String, LoadedExt> = BTreeMap::new();
    let mut ext_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            LuauCommand::ScanDir(dir) => {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() || !path.join("manifest.toml").is_file() {
                        continue;
                    }
                    match load_extension(&path, &props, &slots, &cmd_tx, &evt_tx) {
                        Ok(ext) => {
                            let id = ext.manifest.id.clone();
                            ext_dirs.insert(id.clone(), path);
                            exts.insert(id, ext);
                        }
                        Err((id, reason)) => {
                            quarantine_ext(&id, &reason, &mut exts, &props, &slots, &evt_tx);
                        }
                    }
                }
            }
            LuauCommand::Reload(id) => {
                let Some(dir) = ext_dirs.get(&id).cloned() else {
                    continue;
                };
                if let Some(old) = exts.remove(&id) {
                    for obs_id in old.observer_ids {
                        props.unobserve(obs_id);
                    }
                }
                if let Ok(mut host) = slots.lock() {
                    host.unmount_extension(&id);
                    host.clear_quarantine(&id);
                }
                let _ = evt_tx.try_send(LuauEvent::SlotsDirty);
                match load_extension(&dir, &props, &slots, &cmd_tx, &evt_tx) {
                    Ok(ext) => {
                        exts.insert(id.clone(), ext);
                        let _ = evt_tx.try_send(LuauEvent::Toast {
                            message: format!("Reloaded extension: {id}"),
                        });
                    }
                    Err((_, reason)) => {
                        quarantine_ext(&id, &reason, &mut exts, &props, &slots, &evt_tx);
                    }
                }
            }
            LuauCommand::UiEvent {
                ext_id,
                action_id,
                payload,
            } => {
                let fault = if let Some(ext) = exts.get(&ext_id) {
                    call_ui_event(ext, &action_id, &payload)
                } else {
                    Ok(())
                };
                if let Err(reason) = fault {
                    quarantine_ext(&ext_id, &reason, &mut exts, &props, &slots, &evt_tx);
                }
            }
            LuauCommand::PropertyChanged { path, value } => {
                let mut faulted = Vec::new();
                for (id, ext) in &exts {
                    if let Err(reason) = call_observers(ext, &path, &value) {
                        faulted.push((id.clone(), reason));
                    }
                }
                for (id, reason) in faulted {
                    quarantine_ext(&id, &reason, &mut exts, &props, &slots, &evt_tx);
                }
            }
            LuauCommand::RunHook { kind, path } => {
                let mut faulted = Vec::new();
                for (id, ext) in &exts {
                    if let Err(reason) = call_hooks(ext, &kind, &path) {
                        faulted.push((id.clone(), reason));
                    }
                }
                for (id, reason) in faulted {
                    quarantine_ext(&id, &reason, &mut exts, &props, &slots, &evt_tx);
                }
            }
            LuauCommand::Shutdown => {
                for (_, ext) in std::mem::take(&mut exts) {
                    for obs_id in ext.observer_ids {
                        props.unobserve(obs_id);
                    }
                }
                break;
            }
        }
    }
}

fn quarantine_ext(
    ext_id: &str,
    reason: &str,
    exts: &mut BTreeMap<String, LoadedExt>,
    props: &Arc<PropertyStore>,
    slots: &Arc<Mutex<SlotHost>>,
    evt_tx: &Sender<LuauEvent>,
) {
    tracing::warn!(ext_id, reason, "quarantining Luau extension");
    if let Some(old) = exts.remove(ext_id) {
        for obs_id in old.observer_ids {
            props.unobserve(obs_id);
        }
    }
    if let Ok(mut host) = slots.lock() {
        host.quarantine(ext_id.to_string());
    }
    let _ = evt_tx.try_send(LuauEvent::Quarantined {
        ext_id: ext_id.to_string(),
        reason: reason.to_string(),
    });
    let _ = evt_tx.try_send(LuauEvent::SlotsDirty);
    let _ = evt_tx.try_send(LuauEvent::Toast {
        message: format!("Extension '{ext_id}' disabled: {reason}"),
    });
}

fn load_extension(
    dir: &Path,
    props: &Arc<PropertyStore>,
    slots: &Arc<Mutex<SlotHost>>,
    cmd_tx: &Sender<LuauCommand>,
    evt_tx: &Sender<LuauEvent>,
) -> Result<LoadedExt, (String, String)> {
    let manifest_raw = std::fs::read_to_string(dir.join("manifest.toml"))
        .map_err(|e| (dir.to_string_lossy().into_owned(), e.to_string()))?;
    let manifest: ExtensionManifest = toml::from_str(&manifest_raw)
        .map_err(|e| (dir.to_string_lossy().into_owned(), format!("manifest: {e}")))?;
    let ext_id = manifest.id.clone();

    let script_path = dir.join(&manifest.entry);
    let script = std::fs::read_to_string(&script_path)
        .map_err(|e| (ext_id.clone(), format!("read {}: {e}", manifest.entry)))?;

    let lua = Lua::new();
    let _ = lua.sandbox(true);
    let _ = lua.set_memory_limit(DEFAULT_VM_MEMORY_LIMIT);

    let armed_deadline: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let timed_out = Arc::new(AtomicBool::new(false));
    {
        let deadline_ref = Arc::clone(&armed_deadline);
        let timed_out_ref = Arc::clone(&timed_out);
        lua.set_interrupt(move |_| {
            if let Ok(d) = deadline_ref.lock()
                && let Some(limit) = *d
                && Instant::now() >= limit
            {
                timed_out_ref.store(true, Ordering::SeqCst);
                return Err(mlua::Error::RuntimeError(
                    "execution watchdog timeout exceeded".into(),
                ));
            }
            Ok(mlua::VmState::Continue)
        });
    }

    let observer_ids: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let veela_tbl = lua
        .create_table()
        .map_err(|e| (ext_id.clone(), e.to_string()))?;

    // veela.get(path)
    {
        let can_read = manifest.permissions.contains(&Permission::PropsRead);
        let props_c = Arc::clone(props);
        let get_fn = lua
            .create_function(move |lua, path: String| {
                if !can_read {
                    return Err(mlua::Error::RuntimeError(
                        "missing props:read permission".into(),
                    ));
                }
                match props_c.get(&path) {
                    Some(v) => lua.to_value(&v),
                    None => Ok(Value::Nil),
                }
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        veela_tbl
            .set("get", get_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    // veela.set(path, val)
    {
        let can_write = manifest.permissions.contains(&Permission::PropsWrite);
        let props_c = Arc::clone(props);
        let set_fn = lua
            .create_function(move |lua, (path, val): (String, Value)| {
                if !can_write {
                    return Err(mlua::Error::RuntimeError(
                        "missing props:write permission".into(),
                    ));
                }
                let pv: PropertyValue = lua.from_value(val)?;
                props_c.set(path, pv);
                Ok(())
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        veela_tbl
            .set("set", set_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    // veela.command(name, args)
    {
        let can_cmd = manifest.permissions.contains(&Permission::Commands);
        let evt_c = evt_tx.clone();
        let cmd_fn = lua
            .create_function(move |lua, (name, args): (String, Option<Value>)| {
                if !can_cmd {
                    return Err(mlua::Error::RuntimeError(
                        "missing commands permission".into(),
                    ));
                }
                let argv: Vec<PropertyValue> = match args {
                    Some(v) => lua.from_value(v).unwrap_or_default(),
                    None => Vec::new(),
                };
                let _ = evt_c.try_send(LuauEvent::ExecuteCommand { name, args: argv });
                Ok(())
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        veela_tbl
            .set("command", cmd_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    // veela.observe(path, opts_or_fn, maybe_fn)
    {
        let can_read = manifest.permissions.contains(&Permission::PropsRead);
        let props_c = Arc::clone(props);
        let cmd_tx_obs = cmd_tx.clone();
        let obs_ids_ref = Arc::clone(&observer_ids);
        let obs_fn = lua
            .create_function(
                move |lua, (path, a, b): (String, Value, Option<mlua::Function>)| {
                    if !can_read {
                        return Err(mlua::Error::RuntimeError(
                            "missing props:read permission".into(),
                        ));
                    }
                    let (throttle, cb) = match (a, b) {
                        (Value::Function(f), None) => (ThrottlePolicy::Immediate, f),
                        (Value::Table(opts), Some(f)) => {
                            let ms = opts
                                .get::<Option<u64>>("throttle_ms")
                                .ok()
                                .flatten()
                                .or_else(|| {
                                    opts.get::<Option<f64>>("hz")
                                        .ok()
                                        .flatten()
                                        .filter(|hz| *hz > 0.0)
                                        .map(|hz| (1000.0 / hz) as u64)
                                });
                            let t = match ms {
                                Some(m) if m > 0 => {
                                    ThrottlePolicy::Coalesced(Duration::from_millis(m))
                                }
                                _ => ThrottlePolicy::Immediate,
                            };
                            (t, f)
                        }
                        _ => {
                            return Err(mlua::Error::RuntimeError(
                                "usage: veela.observe(path, [opts,] fn)".into(),
                            ));
                        }
                    };
                    let tbl: mlua::Table = lua.named_registry_value("__veela_obs")?;
                    tbl.set(path.clone(), cb)?;
                    let tx = cmd_tx_obs.clone();
                    let obs_id = props_c.observe(path, throttle, move |k, v| {
                        let _ = tx.try_send(LuauCommand::PropertyChanged {
                            path: k.to_string(),
                            value: v.clone(),
                        });
                    });
                    if let Ok(mut ids) = obs_ids_ref.lock() {
                        ids.push(obs_id);
                    }
                    Ok(obs_id)
                },
            )
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        veela_tbl
            .set("observe", obs_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    // veela.hook(kind, priority, fn)
    {
        let can_hook = manifest.permissions.contains(&Permission::Hooks);
        let hook_fn = lua
            .create_function(
                move |lua, (kind, priority, cb): (String, i32, mlua::Function)| {
                    if !can_hook {
                        return Err(mlua::Error::RuntimeError("missing hooks permission".into()));
                    }
                    let tbl: mlua::Table = lua.named_registry_value("__veela_hooks")?;
                    let list: mlua::Table = match tbl.get::<Option<mlua::Table>>(kind.clone())? {
                        Some(t) => t,
                        None => {
                            let t = lua.create_table()?;
                            tbl.set(kind, t.clone())?;
                            t
                        }
                    };
                    let entry = lua.create_table()?;
                    entry.set("priority", priority)?;
                    entry.set("fn", cb)?;
                    list.push(entry)?;
                    Ok(())
                },
            )
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        veela_tbl
            .set("hook", hook_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    // veela.ui table
    let ui_tbl = lua
        .create_table()
        .map_err(|e| (ext_id.clone(), e.to_string()))?;
    {
        let can_ui = manifest.permissions.contains(&Permission::UiSlots);
        let slots_c = Arc::clone(slots);
        let evt_c = evt_tx.clone();
        let id_c = ext_id.clone();
        let mount_fn = lua
            .create_function(move |lua, (slot_str, node_val): (String, Value)| {
                if !can_ui {
                    return Err(mlua::Error::RuntimeError(
                        "missing ui:slots permission".into(),
                    ));
                }
                let slot: SlotId = serde_json::from_value(serde_json::Value::String(slot_str))
                    .map_err(|e| mlua::Error::RuntimeError(format!("invalid slot: {e}")))?;
                let node: VNode = lua.from_value(node_val)?;
                if let Ok(mut host) = slots_c.lock() {
                    host.mount(slot, id_c.clone(), node);
                }
                let _ = evt_c.try_send(LuauEvent::SlotsDirty);
                Ok(())
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        ui_tbl
            .set("mount", mount_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }
    {
        let slots_c = Arc::clone(slots);
        let evt_c = evt_tx.clone();
        let id_c = ext_id.clone();
        let unmount_fn = lua
            .create_function(move |_, _slot_str: Option<String>| {
                if let Ok(mut host) = slots_c.lock() {
                    host.unmount_extension(&id_c);
                }
                let _ = evt_c.try_send(LuauEvent::SlotsDirty);
                Ok(())
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        ui_tbl
            .set("unmount", unmount_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }
    {
        let evt_c = evt_tx.clone();
        let toast_fn = lua
            .create_function(move |_, message: String| {
                let _ = evt_c.try_send(LuauEvent::Toast { message });
                Ok(())
            })
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
        ui_tbl
            .set("toast", toast_fn)
            .map_err(|e| (ext_id.clone(), e.to_string()))?;
    }

    veela_tbl
        .set("ui", ui_tbl)
        .map_err(|e| (ext_id.clone(), e.to_string()))?;

    // Track observers & hooks registered by script via Lua globals table.
    let hooks_tbl = lua
        .create_table()
        .map_err(|e| (ext_id.clone(), e.to_string()))?;
    let obs_tbl = lua
        .create_table()
        .map_err(|e| (ext_id.clone(), e.to_string()))?;
    lua.set_named_registry_value("__veela_hooks", hooks_tbl)
        .map_err(|e| (ext_id.clone(), e.to_string()))?;
    lua.set_named_registry_value("__veela_obs", obs_tbl)
        .map_err(|e| (ext_id.clone(), e.to_string()))?;

    // Collect all registered observer IDs into the LoadedExt for cleanup on reload/quarantine.
    let collected_obs_ids = observer_ids.lock().map(|v| v.clone()).unwrap_or_default();

    lua.globals()
        .set("veela", veela_tbl)
        .map_err(|e| (ext_id.clone(), e.to_string()))?;

    let ext = LoadedExt {
        manifest,
        dir: dir.to_path_buf(),
        lua,
        armed_deadline,
        timed_out,
        observers: Vec::new(),
        hooks: Vec::new(),
        event_handler_key: None,
        observer_ids: collected_obs_ids,
    };

    ext.arm_watchdog(DEFAULT_LOAD_BUDGET);
    let exec_res = ext.lua.load(&script).set_name(&ext.manifest.entry).exec();
    ext.disarm_watchdog();
    if let Err(e) = exec_res {
        return Err((ext_id, e.to_string()));
    }
    let _ = &ext.dir;
    let _ = &ext.observers;
    let _ = &ext.hooks;
    let _ = &ext.event_handler_key;

    Ok(ext)
}

fn call_ui_event(ext: &LoadedExt, action_id: &str, payload: &PropertyValue) -> Result<(), String> {
    let globals = ext.lua.globals();
    let Ok(func) = globals.get::<mlua::Function>("on_ui_event") else {
        return Ok(());
    };
    let val = ext.lua.to_value(payload).map_err(|e| e.to_string())?;
    ext.arm_watchdog(DEFAULT_CALLBACK_BUDGET);
    let res = func.call::<()>((action_id.to_string(), val));
    ext.disarm_watchdog();
    res.map_err(|e| e.to_string())
}

fn call_observers(ext: &LoadedExt, path: &str, value: &PropertyValue) -> Result<(), String> {
    let val = ext.lua.to_value(value).map_err(|e| e.to_string())?;
    if let Ok(tbl) = ext.lua.named_registry_value::<mlua::Table>("__veela_obs")
        && let Ok(func) = tbl.get::<mlua::Function>(path)
    {
        ext.arm_watchdog(DEFAULT_CALLBACK_BUDGET);
        let res = func.call::<()>((path.to_string(), val.clone()));
        ext.disarm_watchdog();
        res.map_err(|e| e.to_string())?;
    }
    let globals = ext.lua.globals();
    let Ok(func) = globals.get::<mlua::Function>("on_property") else {
        return Ok(());
    };
    ext.arm_watchdog(DEFAULT_CALLBACK_BUDGET);
    let res = func.call::<()>((path.to_string(), val));
    ext.disarm_watchdog();
    res.map_err(|e| e.to_string())
}

fn call_hooks(ext: &LoadedExt, kind: &str, path: &str) -> Result<(), String> {
    if let Ok(tbl) = ext.lua.named_registry_value::<mlua::Table>("__veela_hooks")
        && let Ok(list) = tbl.get::<mlua::Table>(kind)
    {
        let mut entries: Vec<(i32, mlua::Function)> = Vec::new();
        for pair in list.pairs::<mlua::Value, mlua::Table>().flatten() {
            if let (Ok(prio), Ok(f)) = (
                pair.1.get::<i32>("priority"),
                pair.1.get::<mlua::Function>("fn"),
            ) {
                entries.push((prio, f));
            }
        }
        entries.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, f) in entries {
            ext.arm_watchdog(DEFAULT_CALLBACK_BUDGET);
            let res = f.call::<()>((kind.to_string(), path.to_string()));
            ext.disarm_watchdog();
            res.map_err(|e| e.to_string())?;
        }
    }
    let globals = ext.lua.globals();
    let Ok(func) = globals.get::<mlua::Function>("on_hook") else {
        return Ok(());
    };
    ext.arm_watchdog(DEFAULT_CALLBACK_BUDGET);
    let res = func.call::<()>((kind.to_string(), path.to_string()));
    ext.disarm_watchdog();
    res.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{LuauEvent, LuauHost};
    use crate::{SlotHost, SlotId, VNode};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use vl_core::PropertyStore;

    #[test]
    fn luau_extension_mounts_vnode_and_quarantines_infinite_loop() {
        let tmp = std::env::temp_dir().join(format!("veela_luau_test_{}", std::process::id()));
        let good_dir = tmp.join("good-hud");
        let loop_dir = tmp.join("bad-loop");
        let err_dir = tmp.join("bad-error");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&good_dir).unwrap();
        std::fs::create_dir_all(&loop_dir).unwrap();
        std::fs::create_dir_all(&err_dir).unwrap();

        std::fs::write(
            good_dir.join("manifest.toml"),
            r#"
id = "good-hud"
version = "0.1.0"
entry = "main.luau"
permissions = ["props:read", "ui:slots"]
slots = ["overlay_hud"]
"#,
        )
        .unwrap();
        std::fs::write(
            good_dir.join("main.luau"),
            r#"
veela.ui.mount("overlay_hud", {
    type = "button",
    id = "skip-intro",
    label = "Skip Intro",
    variant = "primary",
})
"#,
        )
        .unwrap();

        std::fs::write(
            loop_dir.join("manifest.toml"),
            r#"
id = "bad-loop"
version = "0.1.0"
entry = "main.luau"
permissions = ["ui:slots"]
slots = ["overlay_hud"]
"#,
        )
        .unwrap();
        std::fs::write(loop_dir.join("main.luau"), "while true do end").unwrap();

        std::fs::write(
            err_dir.join("manifest.toml"),
            r#"
id = "bad-error"
version = "0.1.0"
entry = "main.luau"
permissions = ["ui:slots"]
slots = ["overlay_hud"]
"#,
        )
        .unwrap();
        std::fs::write(err_dir.join("main.luau"), "error('boom')").unwrap();

        let props = Arc::new(PropertyStore::new());
        let slots = Arc::new(Mutex::new(SlotHost::new()));
        let mut host = LuauHost::spawn(props, Arc::clone(&slots));
        host.scan_dir(&tmp);

        let deadline = Instant::now() + Duration::from_millis(2000);
        let mut quarantined: Vec<String> = Vec::new();
        loop {
            for evt in host.poll_events() {
                if let LuauEvent::Quarantined { ext_id, .. } = evt
                    && !quarantined.contains(&ext_id)
                {
                    quarantined.push(ext_id);
                }
            }
            let mounted_count = slots
                .lock()
                .unwrap()
                .slot_nodes(SlotId::OverlayHud)
                .len();
            let has_loop = quarantined.iter().any(|id| id.as_str() == "bad-loop");
            let has_error = quarantined.iter().any(|id| id.as_str() == "bad-error");
            if has_loop && has_error && mounted_count == 1 {
                break;
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out after 2000 ms waiting for quarantine/mount state \
                     (expected bad-loop and bad-error quarantined and good-hud mounted; \
                     quarantined={quarantined:?}, mounted={mounted_count})"
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(quarantined.contains(&"bad-loop".to_string()));
        assert!(quarantined.contains(&"bad-error".to_string()));

        let guard = slots.lock().unwrap();
        let mounted = guard.slot_nodes(SlotId::OverlayHud);
        assert_eq!(mounted.len(), 1);
        assert_eq!(mounted[0].0, "good-hud");
        assert!(matches!(mounted[0].1, VNode::Button { .. }));
        drop(guard);

        host.shutdown();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
