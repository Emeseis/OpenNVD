#[cfg(feature = "mpv")]
mod mpv_gl;

use std::ffi::{CStr, c_void};
use std::sync::Arc;

use eframe::{egui, glow};

use crate::config::preset::StreamProfile;

/// OpenGL symbol loader forwarded from `eframe::CreationContext::get_proc_address`.
pub type GlProcAddressFn = Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

/// Maximum automatic reconnection attempts before stopping and offering a manual Retry button.
#[cfg(feature = "mpv")]
pub const MAX_AUTO_RETRIES: u8 = 3;

/// Lifecycle state for an individual video slot player.
#[cfg_attr(not(feature = "mpv"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackStatus {
    Idle,
    Connecting,
    Playing,
    Retrying { attempt: u8, max_attempts: u8 },
    Failed(String),
}

/// Desired stream target for a single layout slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    pub channel: u8,
    pub stream: StreamProfile,
    pub url: String,
}

/// Snapshot of runtime telemetry for a slot (read by the UI each frame).
#[derive(Debug, Clone)]
pub struct SlotSnapshot {
    pub status: PlaybackStatus,
    pub source_aspect: Option<f32>,
    pub has_frame: bool,
}

impl Default for SlotSnapshot {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Idle,
            source_aspect: None,
            has_frame: false,
        }
    }
}

/// Ensures `LC_NUMERIC` is set to `"C"` on Unix systems before creating any `libmpv` handle.
///
/// `libmpv` refuses to initialize if a GUI toolkit or locale library changed `LC_NUMERIC`
/// to a comma-decimal locale such as `pt_BR.UTF-8`.
#[cfg(unix)]
pub fn ensure_c_numeric_locale() {
    const C_LOCALE: &CStr = c"C";
    // SAFETY: `setlocale` with a static NUL-terminated `"C"` string is safe and required by libmpv.
    unsafe {
        libc::setlocale(libc::LC_NUMERIC, C_LOCALE.as_ptr());
    }
}

#[cfg(not(unix))]
pub fn ensure_c_numeric_locale() {}

/// Returns whether the binary was compiled with `libmpv` support enabled.
pub const fn mpv_enabled() -> bool {
    cfg!(feature = "mpv")
}

/// Probes the linked `libmpv` runtime version (e.g. `mpv 0.41.0`) when the `mpv` feature is enabled.
#[cfg(feature = "mpv")]
pub fn probe_mpv_version() -> Result<String, String> {
    ensure_c_numeric_locale();
    let mpv = libmpv2::Mpv::with_initializer(|init| {
        init.set_option("vo", "libmpv")?;
        init.set_option("terminal", "no")?;
        Ok(())
    })
    .map_err(|err| format!("{err:?}"))?;

    mpv.get_property::<String>("mpv-version")
        .map_err(|err| format!("{err:?}"))
}

#[cfg(not(feature = "mpv"))]
pub fn probe_mpv_version() -> Result<String, String> {
    Err("libmpv feature disabled at compile time".to_owned())
}

/// Manages up to 4 live camera slots backed by `libmpv2` OpenGL render contexts.
pub struct PlayerManager {
    #[cfg(feature = "mpv")]
    inner: mpv_gl::MpvPlayerManager,
    #[cfg(not(feature = "mpv"))]
    _placeholder: (),
}

impl PlayerManager {
    pub fn new(
        egui_ctx: egui::Context,
        get_proc_address: Option<GlProcAddressFn>,
    ) -> Self {
        #[cfg(feature = "mpv")]
        {
            Self {
                inner: mpv_gl::MpvPlayerManager::new(egui_ctx, get_proc_address),
            }
        }
        #[cfg(not(feature = "mpv"))]
        {
            let _ = (egui_ctx, get_proc_address);
            Self { _placeholder: () }
        }
    }

    /// Synchronizes active player slots with the desired stream requests for the current preset.
    ///
    /// Slots whose stream URL did not change keep playing without reconnecting.
    pub fn sync_slots(&mut self, requests: &[Option<StreamRequest>]) {
        #[cfg(feature = "mpv")]
        self.inner.sync_slots(requests);
        #[cfg(not(feature = "mpv"))]
        let _ = requests;
    }

    /// Forces a reconnect on all currently assigned slots (e.g. after changing NVR credentials).
    pub fn reconnect_all(&mut self) {
        #[cfg(feature = "mpv")]
        self.inner.reconnect_all();
    }

    /// Forces a reconnect on a single slot index.
    pub fn reconnect_slot(&mut self, slot_idx: usize) {
        #[cfg(feature = "mpv")]
        self.inner.reconnect_slot(slot_idx);
        #[cfg(not(feature = "mpv"))]
        let _ = slot_idx;
    }

    /// Polls playback state, aspect ratio telemetry, and handles automatic reconnection timers.
    pub fn poll(&mut self) {
        #[cfg(feature = "mpv")]
        self.inner.poll();
    }

    /// Returns the latest status and native video aspect ratio for a slot.
    pub fn slot_snapshot(&self, slot_idx: usize) -> SlotSnapshot {
        #[cfg(feature = "mpv")]
        {
            self.inner.slot_snapshot(slot_idx)
        }
        #[cfg(not(feature = "mpv"))]
        {
            let _ = slot_idx;
            SlotSnapshot::default()
        }
    }

    /// Schedules an OpenGL paint callback that renders and blits `slot_idx` into `video_rect`.
    ///
    /// When `defer_resize` is true (e.g. while dragging a layout divider), FBO reallocation and
    /// `libmpv` re-rendering are suspended and the last rendered frame is GPU-blitted smoothly.
    pub fn paint_slot(
        &self,
        painter: &egui::Painter,
        slot_idx: usize,
        video_rect: egui::Rect,
        defer_resize: bool,
    ) {
        #[cfg(feature = "mpv")]
        self.inner.paint_slot(painter, slot_idx, video_rect, defer_resize);
        #[cfg(not(feature = "mpv"))]
        let _ = (painter, slot_idx, video_rect, defer_resize);
    }

    /// Releases all `libmpv` OpenGL render contexts and FBO/texture resources while the GL context is alive.
    pub fn shutdown(&mut self, gl: Option<&glow::Context>) {
        #[cfg(feature = "mpv")]
        self.inner.shutdown(gl);
        #[cfg(not(feature = "mpv"))]
        let _ = gl;
    }
}

#[cfg(all(test, feature = "mpv"))]
mod tests {
    use super::*;

    #[test]
    fn initializes_libmpv_and_reads_version() {
        let version = probe_mpv_version().expect("libmpv should initialize cleanly");
        assert!(
            version.to_lowercase().contains("mpv"),
            "unexpected mpv version string: {version}"
        );
    }
}
