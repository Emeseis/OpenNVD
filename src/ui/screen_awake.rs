//! Cross-platform display sleep / screensaver inhibitor.
//!
//! Keeps the display awake while live camera streams are visibly displayed on screen, and
//! immediately releases the inhibition when the window is minimized, hidden, switched away
//! from live view, disabled in Settings, or closed.
//!
//! Because both Linux (D-Bus session inhibitors) and Windows (`SetThreadExecutionState`) bind
//! the inhibition to the lifetime of the app's connection/thread, normal OS power settings are
//! automatically restored even if the process terminates unexpectedly.

/// High-level controller owned by the UI application.
///
/// All calls on the UI thread are non-blocking: on Linux, D-Bus IPC runs on a lazily spawned
/// background worker thread; on Windows, `SetThreadExecutionState` is a direct non-blocking
/// Win32 syscall on the UI thread.
pub struct ScreenAwakeInhibitor {
    desired: bool,
    inner: imp::PlatformInhibitor,
}

impl Default for ScreenAwakeInhibitor {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenAwakeInhibitor {
    pub fn new() -> Self {
        Self {
            desired: false,
            inner: imp::PlatformInhibitor::new(),
        }
    }

    /// Returns whether the screen-awake inhibition is currently requested.
    pub fn is_active(&self) -> bool {
        self.desired
    }

    /// Requests enabling (`true`) or releasing (`false`) display sleep inhibition.
    ///
    /// Repeated calls with the same boolean value are cheap no-ops.
    pub fn set_active(&mut self, active: bool) {
        if self.desired == active {
            return;
        }
        self.desired = active;
        self.inner.set_active(active);
    }

    /// Releases any active inhibition and shuts down background resources cleanly.
    pub fn shutdown(&mut self) {
        self.desired = false;
        self.inner.shutdown();
    }
}

impl Drop for ScreenAwakeInhibitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::sync::mpsc::{self, Sender, TryRecvError};
    use std::thread::{self, JoinHandle};

    use tracing::{debug, info, warn};
    use zbus::blocking::Connection;
    use zbus::zvariant::{OwnedObjectPath, Value};

    const APP_NAME: &str = "OpenNVD";
    const APP_ID: &str = "opennvd";
    const REASON: &str = "Watching live cameras";

    // XDG Desktop Portal / GNOME SessionManager inhibit bitmask flags.
    const INHIBIT_SUSPEND: u32 = 4;
    const INHIBIT_IDLE: u32 = 8;

    enum WorkerCmd {
        SetActive(bool),
        Shutdown,
    }

    enum ActiveHold {
        Freedesktop {
            screensaver_path: &'static str,
            screensaver_cookie: u32,
            power_mgmt_cookie: Option<u32>,
        },
        Portal {
            handle: OwnedObjectPath,
        },
        GnomeSession {
            cookie: u32,
        },
    }

    pub struct PlatformInhibitor {
        tx: Option<Sender<WorkerCmd>>,
        worker: Option<JoinHandle<()>>,
    }

    impl PlatformInhibitor {
        pub fn new() -> Self {
            Self {
                tx: None,
                worker: None,
            }
        }

        fn ensure_worker(&mut self) -> Option<&Sender<WorkerCmd>> {
            if self.tx.is_none() {
                let (tx, rx) = mpsc::channel();
                match thread::Builder::new()
                    .name("opennvd-screen-awake".to_owned())
                    .spawn(move || worker_loop(rx))
                {
                    Ok(handle) => {
                        self.tx = Some(tx);
                        self.worker = Some(handle);
                    }
                    Err(err) => {
                        warn!(%err, "Failed to spawn screen-awake D-Bus worker thread");
                        return None;
                    }
                }
            }
            self.tx.as_ref()
        }

        pub fn set_active(&mut self, active: bool) {
            if active {
                if let Some(tx) = self.ensure_worker() {
                    let _ = tx.send(WorkerCmd::SetActive(true));
                }
            } else if let Some(tx) = &self.tx {
                let _ = tx.send(WorkerCmd::SetActive(false));
            }
        }

        pub fn shutdown(&mut self) {
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(WorkerCmd::Shutdown);
            }
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }
    }

    fn worker_loop(rx: mpsc::Receiver<WorkerCmd>) {
        let mut conn: Option<Connection> = None;
        let mut hold: Option<ActiveHold> = None;

        while let Ok(first_cmd) = rx.recv() {
            // Coalesce bursty state transitions so we only apply the latest desired state.
            let mut desired: Option<bool> = None;
            let mut shutdown = false;

            match first_cmd {
                WorkerCmd::SetActive(v) => desired = Some(v),
                WorkerCmd::Shutdown => shutdown = true,
            }

            if !shutdown {
                loop {
                    match rx.try_recv() {
                        Ok(WorkerCmd::SetActive(v)) => desired = Some(v),
                        Ok(WorkerCmd::Shutdown) | Err(TryRecvError::Disconnected) => {
                            shutdown = true;
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
            }

            if shutdown {
                if let (Some(c), Some(h)) = (conn.as_ref(), hold.take()) {
                    release_hold(c, h);
                }
                break;
            }

            let Some(want_active) = desired else {
                continue;
            };

            if want_active && hold.is_none() {
                if conn.is_none() {
                    match Connection::session() {
                        Ok(c) => conn = Some(c),
                        Err(err) => {
                            warn!(%err, "Failed to connect to D-Bus session bus for screen awake");
                            continue;
                        }
                    }
                }
                if let Some(c) = conn.as_ref() {
                    match acquire_hold(c) {
                        Ok(new_hold) => {
                            info!(backend = new_hold.backend_name(), "Screen sleep inhibition active");
                            hold = Some(new_hold);
                        }
                        Err(err) => {
                            warn!(%err, "Unable to inhibit screen sleep via D-Bus");
                        }
                    }
                }
            } else if !want_active
                && let Some(active_hold) = hold.take()
                && let Some(c) = conn.as_ref()
            {
                release_hold(c, active_hold);
            }
        }

        // Belt-and-suspenders release if the channel closed without an explicit Shutdown message.
        if let (Some(c), Some(h)) = (conn.as_ref(), hold.take()) {
            release_hold(c, h);
        }
    }

    impl ActiveHold {
        fn backend_name(&self) -> &'static str {
            match self {
                Self::Freedesktop { .. } => "org.freedesktop.ScreenSaver",
                Self::Portal { .. } => "org.freedesktop.portal.Inhibit",
                Self::GnomeSession { .. } => "org.gnome.SessionManager",
            }
        }
    }

    fn acquire_hold(conn: &Connection) -> Result<ActiveHold, String> {
        // 1. Freedesktop ScreenSaver (KDE Plasma PowerDevil, XFCE, Cinnamon, MATE, LXQt).
        //    Also pair with `org.freedesktop.PowerManagement.Inhibit` when available so idle
        //    auto-suspend does not trigger while live cameras are visibly monitored.
        for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
            match conn.call_method(
                Some("org.freedesktop.ScreenSaver"),
                path,
                Some("org.freedesktop.ScreenSaver"),
                "Inhibit",
                &(APP_NAME, REASON),
            ) {
                Ok(reply) => match reply.body().deserialize::<u32>() {
                    Ok(screensaver_cookie) => {
                        let power_mgmt_cookie = conn
                            .call_method(
                                Some("org.freedesktop.PowerManagement.Inhibit"),
                                "/org/freedesktop/PowerManagement/Inhibit",
                                Some("org.freedesktop.PowerManagement.Inhibit"),
                                "Inhibit",
                                &(APP_NAME, REASON),
                            )
                            .ok()
                            .and_then(|r| r.body().deserialize::<u32>().ok());
                        debug!(
                            path,
                            screensaver_cookie,
                            ?power_mgmt_cookie,
                            "Acquired Freedesktop ScreenSaver inhibition"
                        );
                        return Ok(ActiveHold::Freedesktop {
                            screensaver_path: path,
                            screensaver_cookie,
                            power_mgmt_cookie,
                        });
                    }
                    Err(err) => {
                        debug!(%err, path, "Failed to decode ScreenSaver inhibit cookie");
                    }
                },
                Err(err) => {
                    debug!(%err, path, "Freedesktop ScreenSaver inhibit unavailable");
                }
            }
        }

        // 2. XDG Desktop Portal (GNOME Wayland/X11, Flatpak, modern Wayland compositors).
        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("reason", Value::from(REASON));
        match conn.call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Inhibit"),
            "Inhibit",
            &("", INHIBIT_SUSPEND | INHIBIT_IDLE, options),
        ) {
            Ok(reply) => match reply.body().deserialize::<OwnedObjectPath>() {
                Ok(handle) => {
                    debug!(%handle, "Acquired XDG Portal inhibition");
                    return Ok(ActiveHold::Portal { handle });
                }
                Err(err) => {
                    debug!(%err, "Failed to decode XDG Portal inhibit handle");
                }
            },
            Err(err) => {
                debug!(%err, "XDG Portal inhibit unavailable");
            }
        }

        // 3. GNOME SessionManager fallback (non-portal GNOME sessions).
        match conn.call_method(
            Some("org.gnome.SessionManager"),
            "/org/gnome/SessionManager",
            Some("org.gnome.SessionManager"),
            "Inhibit",
            &(APP_ID, 0u32, REASON, INHIBIT_SUSPEND | INHIBIT_IDLE),
        ) {
            Ok(reply) => match reply.body().deserialize::<u32>() {
                Ok(cookie) => {
                    debug!(cookie, "Acquired GNOME SessionManager inhibition");
                    return Ok(ActiveHold::GnomeSession { cookie });
                }
                Err(err) => {
                    debug!(%err, "Failed to decode GNOME SessionManager cookie");
                }
            },
            Err(err) => {
                debug!(%err, "GNOME SessionManager inhibit unavailable");
            }
        }

        Err("no supported D-Bus screen sleep inhibitor responded".to_owned())
    }

    fn release_hold(conn: &Connection, hold: ActiveHold) {
        let backend = hold.backend_name();
        let res = match hold {
            ActiveHold::Freedesktop {
                screensaver_path,
                screensaver_cookie,
                power_mgmt_cookie,
            } => {
                if let Some(pm_cookie) = power_mgmt_cookie {
                    let _ = conn.call_method(
                        Some("org.freedesktop.PowerManagement.Inhibit"),
                        "/org/freedesktop/PowerManagement/Inhibit",
                        Some("org.freedesktop.PowerManagement.Inhibit"),
                        "UnInhibit",
                        &(pm_cookie,),
                    );
                }
                conn.call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    screensaver_path,
                    Some("org.freedesktop.ScreenSaver"),
                    "UnInhibit",
                    &(screensaver_cookie,),
                )
            }
            ActiveHold::Portal { handle } => conn.call_method(
                Some("org.freedesktop.portal.Desktop"),
                handle.as_str(),
                Some("org.freedesktop.portal.Request"),
                "Close",
                &(),
            ),
            ActiveHold::GnomeSession { cookie } => conn.call_method(
                Some("org.gnome.SessionManager"),
                "/org/gnome/SessionManager",
                Some("org.gnome.SessionManager"),
                "Uninhibit",
                &(cookie,),
            ),
        };

        match res {
            Ok(_) => info!(backend, "Screen sleep inhibition released"),
            Err(err) => debug!(backend, %err, "Failed to explicitly release screen sleep inhibition"),
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use tracing::{info, warn};

    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
    }

    pub struct PlatformInhibitor {
        active: bool,
    }

    impl PlatformInhibitor {
        pub fn new() -> Self {
            Self { active: false }
        }

        pub fn set_active(&mut self, active: bool) {
            if self.active == active {
                return;
            }
            let flags = if active {
                ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            // SAFETY: `SetThreadExecutionState` is a standard kernel32 Win32 API that accepts
            // a bitmask and returns the previous execution state (or 0 on failure).
            let prev = unsafe { SetThreadExecutionState(flags) };
            if prev == 0 {
                warn!(active, "SetThreadExecutionState failed");
            } else {
                self.active = active;
                if active {
                    info!("Screen sleep inhibition active (SetThreadExecutionState)");
                } else {
                    info!("Screen sleep inhibition released (SetThreadExecutionState)");
                }
            }
        }

        pub fn shutdown(&mut self) {
            self.set_active(false);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod imp {
    pub struct PlatformInhibitor;

    impl PlatformInhibitor {
        pub fn new() -> Self {
            Self
        }

        pub fn set_active(&mut self, _active: bool) {}

        pub fn shutdown(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibitor_tracks_state_and_shuts_down_cleanly() {
        let mut inhibitor = ScreenAwakeInhibitor::new();
        assert!(!inhibitor.is_active());

        // Calling set_active(false) before ever activating is a safe no-op.
        inhibitor.set_active(false);
        assert!(!inhibitor.is_active());

        inhibitor.set_active(true);
        assert!(inhibitor.is_active());

        // Idempotent repeat.
        inhibitor.set_active(true);
        assert!(inhibitor.is_active());

        inhibitor.set_active(false);
        assert!(!inhibitor.is_active());

        inhibitor.shutdown();
        assert!(!inhibitor.is_active());
    }
}
