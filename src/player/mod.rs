#[cfg(feature = "mpv")]
mod mpv_gl;
#[cfg(feature = "mpv")]
mod playback;

use std::ffi::{CStr, c_void};
use std::path::Path;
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

    /// Saves a native-resolution PNG snapshot of a live camera slot to `dest_path`.
    pub fn take_snapshot(&self, slot_idx: usize, dest_path: &Path) -> Result<(), String> {
        #[cfg(feature = "mpv")]
        {
            self.inner.take_snapshot(slot_idx, dest_path)
        }
        #[cfg(not(feature = "mpv"))]
        {
            let _ = (slot_idx, dest_path);
            Err("libmpv feature disabled".to_owned())
        }
    }

    /// Puts a single live camera slot into low-power standby (suppresses repaints/OpenGL renders
    /// and skips non-keyframe decoding while keeping the RTSP connection alive for fast resume).
    pub fn set_slot_standby(&mut self, slot_idx: usize, standby: bool) {
        #[cfg(feature = "mpv")]
        self.inner.set_slot_standby(slot_idx, standby);
        #[cfg(not(feature = "mpv"))]
        let _ = (slot_idx, standby);
    }

    /// Sets low-power standby state on all live camera slots.
    pub fn set_all_standby(&mut self, standby: bool) {
        #[cfg(feature = "mpv")]
        self.inner.set_all_standby(standby);
        #[cfg(not(feature = "mpv"))]
        let _ = standby;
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

/// Snapshot of runtime telemetry for the dedicated recording playback player.
#[derive(Debug, Clone)]
pub struct PlaybackTelemetry {
    pub status: PlaybackStatus,
    pub paused: bool,
    pub muted: bool,
    pub speed: f64,
    pub time_pos: f64,
    pub duration: f64,
    pub cache_end_secs: f64,
    pub source_aspect: Option<f32>,
    pub has_frame: bool,
}

impl Default for PlaybackTelemetry {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Idle,
            paused: false,
            muted: true,
            speed: 1.0,
            time_pos: 0.0,
            duration: 0.0,
            cache_end_secs: 0.0,
            source_aspect: None,
            has_frame: false,
        }
    }
}

/// Dedicated single-stream `libmpv` player tuned for HDD recording playback (seek, pause, speed).
pub struct PlaybackPlayer {
    #[cfg(feature = "mpv")]
    inner: playback::MpvPlaybackPlayer,
    #[cfg(not(feature = "mpv"))]
    _placeholder: (),
}

impl PlaybackPlayer {
    pub fn new(egui_ctx: egui::Context, get_proc_address: Option<GlProcAddressFn>) -> Self {
        #[cfg(feature = "mpv")]
        {
            Self {
                inner: playback::MpvPlaybackPlayer::new(egui_ctx, get_proc_address),
            }
        }
        #[cfg(not(feature = "mpv"))]
        {
            let _ = (egui_ctx, get_proc_address);
            Self { _placeholder: () }
        }
    }

    pub fn load(
        &mut self,
        url: String,
        expected_duration: f64,
        http_cookie: Option<String>,
        start_offset_secs: f64,
    ) {
        #[cfg(feature = "mpv")]
        self.inner
            .load(url, expected_duration, http_cookie, start_offset_secs);
        #[cfg(not(feature = "mpv"))]
        let _ = (url, expected_duration, http_cookie, start_offset_secs);
    }

    pub fn stop(&mut self) {
        #[cfg(feature = "mpv")]
        self.inner.stop();
    }

    #[allow(dead_code)]
    pub fn set_paused(&mut self, paused: bool) {
        #[cfg(feature = "mpv")]
        self.inner.set_paused(paused);
        #[cfg(not(feature = "mpv"))]
        let _ = paused;
    }

    pub fn toggle_pause(&mut self) {
        #[cfg(feature = "mpv")]
        self.inner.toggle_pause();
    }

    pub fn set_speed(&mut self, speed: f64) {
        #[cfg(feature = "mpv")]
        self.inner.set_speed(speed);
        #[cfg(not(feature = "mpv"))]
        let _ = speed;
    }

    pub fn set_muted(&mut self, muted: bool) {
        #[cfg(feature = "mpv")]
        self.inner.set_muted(muted);
        #[cfg(not(feature = "mpv"))]
        let _ = muted;
    }

    #[allow(dead_code)]
    pub fn seek_relative(&mut self, delta_secs: f64) {
        #[cfg(feature = "mpv")]
        self.inner.seek_relative(delta_secs);
        #[cfg(not(feature = "mpv"))]
        let _ = delta_secs;
    }

    pub fn seek_absolute(&mut self, pos_secs: f64) {
        #[cfg(feature = "mpv")]
        self.inner.seek_absolute(pos_secs);
        #[cfg(not(feature = "mpv"))]
        let _ = pos_secs;
    }

    /// Suspends or resumes repaint wakeups from the playback engine (used when window is hidden).
    pub fn set_render_suspended(&mut self, suspended: bool) {
        #[cfg(feature = "mpv")]
        self.inner.set_render_suspended(suspended);
        #[cfg(not(feature = "mpv"))]
        let _ = suspended;
    }

    pub fn poll(&mut self) {
        #[cfg(feature = "mpv")]
        self.inner.poll();
    }

    pub fn take_reached_eof(&mut self) -> bool {
        #[cfg(feature = "mpv")]
        {
            self.inner.take_reached_eof()
        }
        #[cfg(not(feature = "mpv"))]
        {
            false
        }
    }

    pub fn telemetry(&self) -> PlaybackTelemetry {
        #[cfg(feature = "mpv")]
        {
            self.inner.telemetry()
        }
        #[cfg(not(feature = "mpv"))]
        {
            PlaybackTelemetry::default()
        }
    }

    pub fn paint(&self, painter: &egui::Painter, video_rect: egui::Rect) {
        #[cfg(feature = "mpv")]
        self.inner.paint(painter, video_rect);
        #[cfg(not(feature = "mpv"))]
        let _ = (painter, video_rect);
    }

    /// Saves a native-resolution PNG snapshot of the current recording frame to `dest_path`.
    pub fn take_snapshot(&self, dest_path: &Path) -> Result<(), String> {
        #[cfg(feature = "mpv")]
        {
            self.inner.take_snapshot(dest_path)
        }
        #[cfg(not(feature = "mpv"))]
        {
            let _ = dest_path;
            Err("libmpv feature disabled".to_owned())
        }
    }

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
