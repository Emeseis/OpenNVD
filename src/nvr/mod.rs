pub mod client;

use url::Url;

use crate::config::NvrConfig;
use crate::config::preset::StreamProfile;

/// Basic device information returned by `/cgi-bin/magicBox.cgi?action=getSystemInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub device_type: Option<String>,
    pub update_serial: Option<String>,
    pub processor: Option<String>,
    pub serial_number: Option<String>,
    pub hardware_version: Option<String>,
    pub raw_fields: Vec<(String, String)>,
}

impl SystemInfo {
    /// Returns the most human-readable model identifier reported by the recorder.
    ///
    /// Intelbras NVD units often report a numeric `deviceType` (e.g. `31`) alongside
    /// the model name in `updateSerial` (e.g. `NVD1404P`).
    pub fn display_model(&self) -> String {
        if let Some(model) = &self.update_serial
            && !model.is_empty()
        {
            return model.clone();
        }
        if let Some(dtype) = &self.device_type
            && !dtype.is_empty()
        {
            return dtype.clone();
        }
        "Intelbras NVD".to_owned()
    }
}

/// Metadata for a single NVR channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInfo {
    /// 1-based channel number.
    pub channel: u8,
    pub name: String,
}

/// A recorded video segment stored on the NVR hard drive.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSegment {
    pub channel: u8,
    pub start_time: String,
    pub end_time: String,
    pub file_path: String,
    pub length_bytes: Option<u64>,
}

/// Builds an Intelbras/Dahua live RTSP URL for a given 1-based channel and stream profile.
///
/// Format: `rtsp://user:pass@host:port/cam/realmonitor?channel=<ch>&subtype=<0|1>`
pub fn build_live_rtsp_url(
    nvr: &NvrConfig,
    channel: u8,
    stream: StreamProfile,
    include_credentials: bool,
) -> Result<Url, url::ParseError> {
    let mut url = Url::parse(&format!(
        "rtsp://{}:{}/cam/realmonitor",
        nvr.host, nvr.rtsp_port
    ))?;

    if include_credentials && !nvr.username.is_empty() {
        let _ = url.set_username(&nvr.username);
        if !nvr.password.is_empty() {
            let _ = url.set_password(Some(&nvr.password));
        }
    }

    url.query_pairs_mut()
        .append_pair("channel", &channel.to_string())
        .append_pair("subtype", &stream.subtype_id().to_string());

    Ok(url)
}

/// Builds an Intelbras/Dahua RTSP playback URL for recorded video.
///
/// `start_time` and `end_time` use the NVR format `YYYY_MM_DD_HH_MM_SS`.
#[allow(dead_code)]
pub fn build_playback_rtsp_url(
    nvr: &NvrConfig,
    channel: u8,
    start_time: &str,
    end_time: &str,
    include_credentials: bool,
) -> Result<Url, url::ParseError> {
    let mut url = Url::parse(&format!(
        "rtsp://{}:{}/cam/playback",
        nvr.host, nvr.rtsp_port
    ))?;

    if include_credentials && !nvr.username.is_empty() {
        let _ = url.set_username(&nvr.username);
        if !nvr.password.is_empty() {
            let _ = url.set_password(Some(&nvr.password));
        }
    }

    url.query_pairs_mut()
        .append_pair("channel", &channel.to_string())
        .append_pair("starttime", start_time)
        .append_pair("endtime", end_time);

    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_live_rtsp_url_with_escaped_credentials() {
        let nvr = NvrConfig {
            host: "192.168.1.108".to_owned(),
            http_port: 80,
            rtsp_port: 554,
            username: "admin".to_owned(),
            password: "p@ss:word#1".to_owned(),
            max_channels: 4,
        };

        let url = build_live_rtsp_url(&nvr, 2, StreamProfile::Extra, true).expect("valid url");
        assert_eq!(
            url.as_str(),
            "rtsp://admin:p%40ss%3Aword%231@192.168.1.108:554/cam/realmonitor?channel=2&subtype=1"
        );
    }

    #[test]
    fn builds_redacted_live_rtsp_url_for_display() {
        let nvr = NvrConfig::default();
        let url = build_live_rtsp_url(&nvr, 1, StreamProfile::Main, false).expect("valid url");
        assert_eq!(
            url.as_str(),
            "rtsp://192.168.1.108:554/cam/realmonitor?channel=1&subtype=0"
        );
    }

    #[test]
    fn builds_playback_rtsp_url() {
        let nvr = NvrConfig::default();
        let url = build_playback_rtsp_url(
            &nvr,
            1,
            "2026_12_20_08_00_00",
            "2026_12_20_09_00_00",
            false,
        )
        .expect("valid url");
        assert_eq!(
            url.as_str(),
            "rtsp://192.168.1.108:554/cam/playback?channel=1&starttime=2026_12_20_08_00_00&endtime=2026_12_20_09_00_00"
        );
    }
}
