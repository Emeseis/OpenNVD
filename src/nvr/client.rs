use std::time::Duration;

use digest_auth::AuthContext;
use reqwest::StatusCode;
use reqwest::blocking::Client;
use thiserror::Error;

use crate::config::NvrConfig;
use crate::nvr::{ChannelInfo, SystemInfo};

#[derive(Debug, Error)]
pub enum NvrError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("invalid HTTP URI: {0}")]
    InvalidUri(#[from] http::uri::InvalidUri),
    #[error("digest authentication error: {0}")]
    DigestAuth(#[from] digest_auth::Error),
    #[error("authentication failed (HTTP 401): check NVR username and password")]
    Unauthorized,
    #[error("NVR returned unexpected HTTP status {0}")]
    UnexpectedStatus(StatusCode),
    #[error("NVR did not return a WWW-Authenticate header for HTTP 401")]
    MissingChallenge,
}

/// Blocking HTTP/CGI client for Intelbras/Dahua NVD recorders using Digest Authentication.
pub struct NvrClient {
    http: Client,
    config: NvrConfig,
}

impl NvrClient {
    pub fn new(config: NvrConfig) -> Result<Self, NvrError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self { http, config })
    }

    /// Performs an authenticated GET request against an Intelbras/Dahua CGI path
    /// (for example: `/cgi-bin/magicBox.cgi?action=getSystemInfo`).
    pub fn get_cgi(&self, path_and_query: &str) -> Result<String, NvrError> {
        let url = format!(
            "http://{}:{}{}",
            self.config.host, self.config.http_port, path_and_query
        );

        let initial = self.http.get(&url).send()?;
        if initial.status().is_success() {
            return Ok(initial.text()?);
        }

        if initial.status() != StatusCode::UNAUTHORIZED {
            return Err(NvrError::UnexpectedStatus(initial.status()));
        }

        let challenge = initial
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .ok_or(NvrError::MissingChallenge)?;

        let uri: http::Uri = path_and_query.parse()?;
        let digest_uri = uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or(path_and_query);

        let context = AuthContext::new(&self.config.username, &self.config.password, digest_uri);
        let mut prompt = digest_auth::parse(challenge)?;
        let auth_header = prompt.respond(&context)?.to_header_string();

        let authenticated = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, auth_header)
            .send()?;

        if authenticated.status() == StatusCode::UNAUTHORIZED {
            return Err(NvrError::Unauthorized);
        }
        if !authenticated.status().is_success() {
            return Err(NvrError::UnexpectedStatus(authenticated.status()));
        }

        Ok(authenticated.text()?)
    }

    /// Queries `/cgi-bin/magicBox.cgi?action=getSystemInfo`.
    pub fn get_system_info(&self) -> Result<SystemInfo, NvrError> {
        let body = self.get_cgi("/cgi-bin/magicBox.cgi?action=getSystemInfo")?;
        Ok(parse_system_info(&body))
    }

    /// Queries configured channel titles via `/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle`.
    pub fn get_channel_titles(&self) -> Result<Vec<ChannelInfo>, NvrError> {
        let body = self.get_cgi("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle")?;
        Ok(parse_channel_titles(&body, self.config.max_channels))
    }
}

/// Parses Dahua/Intelbras `key=value` text responses.
pub fn parse_key_value_lines(body: &str) -> Vec<(String, String)> {
    body.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (key, value) = trimmed.split_once('=')?;
            Some((key.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

fn parse_system_info(body: &str) -> SystemInfo {
    let fields = parse_key_value_lines(body);
    let mut info = SystemInfo {
        raw_fields: fields.clone(),
        ..Default::default()
    };

    for (key, value) in fields {
        match key.as_str() {
            "deviceType" => info.device_type = Some(value),
            "updateSerial" => info.update_serial = Some(value),
            "processor" => info.processor = Some(value),
            "serialNumber" => info.serial_number = Some(value),
            "hardwareVersion" => info.hardware_version = Some(value),
            _ => {}
        }
    }

    info
}

fn parse_channel_titles(body: &str, max_channels: u8) -> Vec<ChannelInfo> {
    let mut titles: Vec<Option<String>> = vec![None; usize::from(max_channels)];

    for (key, value) in parse_key_value_lines(body) {
        // Expected format: table.ChannelTitle[0].Name=Entrance
        if let Some(rest) = key.strip_prefix("table.ChannelTitle[")
            && let Some((idx_str, suffix)) = rest.split_once("].")
            && suffix == "Name"
            && let Ok(idx) = idx_str.parse::<usize>()
            && idx < titles.len()
            && !value.is_empty()
        {
            titles[idx] = Some(value);
        }
    }

    titles
        .into_iter()
        .enumerate()
        .map(|(idx, name)| {
            let channel = (idx + 1) as u8;
            ChannelInfo {
                channel,
                name: name.unwrap_or_else(|| format!("Camera {channel}")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_system_info_response() {
        let sample = "\
deviceType=31\r\n\
processor=ST7108\r\n\
serialNumber=SAMPLE00000001\r\n\
updateSerial=NVD1404P\r\n";
        let info = parse_system_info(sample);
        assert_eq!(info.device_type.as_deref(), Some("31"));
        assert_eq!(info.processor.as_deref(), Some("ST7108"));
        assert_eq!(info.serial_number.as_deref(), Some("SAMPLE00000001"));
        assert_eq!(info.update_serial.as_deref(), Some("NVD1404P"));
        assert_eq!(info.display_model(), "NVD1404P");
    }

    #[test]
    fn parses_channel_titles_with_fallback() {
        let sample = "\
table.ChannelTitle[0].Name=Front Gate\r\n\
table.ChannelTitle[1].Name=Garage\r\n\
table.ChannelTitle[2].Name=Backyard\r\n\
table.ChannelTitle[3].Name=\r\n";
        let channels = parse_channel_titles(sample, 4);
        assert_eq!(channels.len(), 4);
        assert_eq!(channels[0].name, "Front Gate");
        assert_eq!(channels[1].name, "Garage");
        assert_eq!(channels[2].name, "Backyard");
        assert_eq!(channels[3].name, "Camera 4");
    }
}
