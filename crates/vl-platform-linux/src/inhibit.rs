//! Screen-saver / display-sleep inhibitor using `org.freedesktop.ScreenSaver` over D-Bus.
//!
//! Runs asynchronously on a lightweight background thread so toggling inhibit during
//! play/pause never blocks the GPUI thread.

#[cfg(target_os = "linux")]
use crossbeam_channel::{Sender, bounded};
#[cfg(target_os = "linux")]
use std::thread;
use std::thread::JoinHandle;
#[cfg(target_os = "linux")]
use zbus::blocking::Connection;

/// Non-blocking handle controlling display sleep inhibition.
#[derive(Debug, Clone)]
pub struct SleepInhibitor {
    #[cfg(target_os = "linux")]
    tx: Sender<bool>,
}

impl SleepInhibitor {
    /// Enables or disables screen-saver / sleep inhibition.
    pub fn set_inhibited(&self, inhibit: bool) {
        #[cfg(target_os = "linux")]
        {
            let _ = self.tx.try_send(inhibit);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = inhibit;
        }
    }
}

/// Spawns a background D-Bus screen-saver inhibitor thread (no-op if session bus unavailable).
#[cfg(target_os = "linux")]
pub fn spawn_sleep_inhibitor() -> (SleepInhibitor, Option<JoinHandle<()>>) {
    let (tx, rx) = bounded::<bool>(8);
    let join = thread::Builder::new()
        .name("vl-inhibit".into())
        .spawn(move || {
            let conn = Connection::session().ok();
            let mut cookie: Option<u32> = None;
            let mut active = false;

            while let Ok(mut desired) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    desired = newer;
                }
                if desired == active {
                    continue;
                }
                let Some(ref c) = conn else {
                    active = desired;
                    continue;
                };
                if desired {
                    let reply: zbus::Result<zbus::Message> = c.call_method(
                        Some("org.freedesktop.ScreenSaver"),
                        "/org/freedesktop/ScreenSaver",
                        Some("org.freedesktop.ScreenSaver"),
                        "Inhibit",
                        &("veela", "Playing video"),
                    );
                    if let Ok(msg) = reply
                        && let Ok(val) = msg.body().deserialize::<u32>()
                    {
                        cookie = Some(val);
                        active = true;
                        tracing::debug!(cookie = val, "screen-saver inhibited");
                    }
                } else {
                    if let Some(val) = cookie.take() {
                        let _: zbus::Result<zbus::Message> = c.call_method(
                            Some("org.freedesktop.ScreenSaver"),
                            "/org/freedesktop/ScreenSaver",
                            Some("org.freedesktop.ScreenSaver"),
                            "UnInhibit",
                            &(val,),
                        );
                        tracing::debug!(cookie = val, "screen-saver uninhibited");
                    }
                    active = false;
                }
            }

            if let (Some(c), Some(val)) = (conn.as_ref(), cookie.take()) {
                let _: zbus::Result<zbus::Message> = c.call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "UnInhibit",
                    &(val,),
                );
            }
        })
        .ok();
    (SleepInhibitor { tx }, join)
}

#[cfg(not(target_os = "linux"))]
pub fn spawn_sleep_inhibitor() -> (SleepInhibitor, Option<JoinHandle<()>>) {
    (SleepInhibitor {}, None)
}
