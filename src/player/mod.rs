use crate::config::preset::StreamProfile;

/// Lifecycle state for an individual video slot player.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackStatus {
    Idle,
    Connecting,
    Playing,
    Error(String),
}

/// Logical state tracked per camera slot.
///
/// The next milestone binds each active slot to a `libmpv2::Mpv` instance and an OpenGL
/// `RenderContext` painting directly into an `eframe::egui_glow` FBO/texture.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SlotPlayer {
    pub channel: u8,
    pub stream: StreamProfile,
    pub status: PlaybackStatus,
    pub mpv_backend_available: bool,
}

#[allow(dead_code)]
impl SlotPlayer {
    pub fn new(channel: u8, stream: StreamProfile) -> Self {
        Self {
            channel,
            stream,
            status: PlaybackStatus::Idle,
            mpv_backend_available: cfg!(feature = "mpv"),
        }
    }
}

/// Returns whether the binary was compiled with `libmpv` support enabled.
pub const fn mpv_enabled() -> bool {
    cfg!(feature = "mpv")
}

/// Probes the linked `libmpv` runtime version (e.g. `mpv 0.41.0`) when the `mpv` feature is enabled.
#[cfg(feature = "mpv")]
pub fn probe_mpv_version() -> Result<String, String> {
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
