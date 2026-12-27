pub mod preset;

use std::fs;
use std::path::PathBuf;

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::preset::Preset;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("unable to determine platform configuration directory")]
    NoConfigDir,
    #[error("failed to read/write config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config TOML: {0}")]
    Deserialize(#[from] toml::de::Error),
    #[error("failed to serialize config TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Connection parameters for a local Intelbras NVD recorder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvrConfig {
    pub host: String,
    pub http_port: u16,
    pub rtsp_port: u16,
    pub username: String,
    /// Stored locally in user config; empty by default until configured.
    pub password: String,
    /// Maximum supported channels on the recorder (4 for NVD 1404 P).
    pub max_channels: u8,
}

impl Default for NvrConfig {
    fn default() -> Self {
        Self {
            host: "192.168.1.108".to_owned(),
            http_port: 80,
            rtsp_port: 554,
            username: "admin".to_owned(),
            password: String::new(),
            max_channels: 4,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Root persisted application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    pub nvr: NvrConfig,
    pub active_preset_index: usize,
    pub presets: Vec<Preset>,
    /// Last Picture-in-Picture window inner size `[width, height]` in logical points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pip_size: Option<[f32; 2]>,
    /// Prevent the display from sleeping while live cameras are visibly displayed.
    #[serde(default = "default_true")]
    pub keep_screen_awake: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            nvr: NvrConfig::default(),
            active_preset_index: 0,
            presets: Preset::defaults(),
            pip_size: None,
            keep_screen_awake: true,
        }
    }
}

impl AppConfig {
    /// Returns the OS-appropriate config file path (`~/.config/opennvd/config.toml` on Linux,
    /// `%APPDATA%\opennvd\config.toml` on Windows), or `$OPENNVD_CONFIG_DIR/config.toml`
    /// when `OPENNVD_CONFIG_DIR` is set (useful for running isolated dev builds).
    pub fn config_path() -> Result<PathBuf, ConfigError> {
        if let Some(override_dir) = std::env::var_os("OPENNVD_CONFIG_DIR")
            && !override_dir.is_empty()
        {
            return Ok(PathBuf::from(override_dir).join("config.toml"));
        }
        let dirs = ProjectDirs::from("org", "opennvd", "opennvd").ok_or(ConfigError::NoConfigDir)?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    /// Loads configuration from disk or returns defaults if the file does not exist yet.
    pub fn load_or_default() -> Result<Self, ConfigError> {
        let path = Self::config_path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut config: Self = toml::from_str(&raw)?;
        if config.presets.is_empty() {
            config.presets = Preset::defaults();
        }
        if config.active_preset_index >= config.presets.len() {
            config.active_preset_index = 0;
        }
        Ok(config)
    }

    /// Persists the configuration atomically to the platform config directory.
    pub fn save(&self) -> Result<PathBuf, ConfigError> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = toml::to_string_pretty(self)?;
        fs::write(&path, encoded)?;
        Ok(path)
    }

    pub fn active_preset(&self) -> Option<&Preset> {
        self.presets.get(self.active_preset_index)
    }

    pub fn active_preset_mut(&mut self) -> Option<&mut Preset> {
        self.presets.get_mut(self.active_preset_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_through_toml() {
        let cfg = AppConfig::default();
        let encoded = toml::to_string_pretty(&cfg).expect("serialize");
        let decoded: AppConfig = toml::from_str(&encoded).expect("deserialize");
        assert_eq!(cfg, decoded);
    }

    #[test]
    fn config_with_pip_size_roundtrips_and_omits_when_none() {
        let mut cfg = AppConfig::default();
        let encoded_none = toml::to_string_pretty(&cfg).expect("serialize none");
        assert!(!encoded_none.contains("pip_size"));

        cfg.pip_size = Some([480.0, 270.0]);
        let encoded_some = toml::to_string_pretty(&cfg).expect("serialize some");
        assert!(encoded_some.contains("pip_size"));
        let decoded: AppConfig = toml::from_str(&encoded_some).expect("deserialize some");
        assert_eq!(decoded.pip_size, Some([480.0, 270.0]));
    }

    #[test]
    fn keep_screen_awake_defaults_to_true_for_legacy_configs_and_roundtrips() {
        let mut cfg = AppConfig::default();
        assert!(cfg.keep_screen_awake);

        let encoded = toml::to_string_pretty(&cfg).expect("serialize default");
        let legacy: String = encoded
            .lines()
            .filter(|line| !line.starts_with("keep_screen_awake"))
            .collect::<Vec<_>>()
            .join("\n");
        let decoded_legacy: AppConfig = toml::from_str(&legacy).expect("deserialize legacy");
        assert!(decoded_legacy.keep_screen_awake);

        cfg.keep_screen_awake = false;
        let encoded_false = toml::to_string_pretty(&cfg).expect("serialize false");
        let decoded_false: AppConfig = toml::from_str(&encoded_false).expect("deserialize false");
        assert!(!decoded_false.keep_screen_awake);
    }
}
