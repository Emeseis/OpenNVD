use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::Duration;

use digest_auth::AuthContext;
use md5::{Digest, Md5};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use serde_json::{Value, json};
use thiserror::Error;

use crate::config::NvrConfig;
use crate::nvr::datetime::{SimpleDate, SimpleDateTime};
use crate::nvr::{ChannelInfo, RecordingKind, RecordingSegment, SystemInfo};

const FIND_PAGE_SIZE: usize = 100;
const MAX_RECORDINGS_PER_DAY: usize = 5000;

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
    #[error("unexpected NVR response: {0}")]
    InvalidResponse(String),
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
            .timeout(Duration::from_secs(15))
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

    /// Authenticates against the Intelbras/Dahua JSON-RPC endpoint (`/RPC2_Login`)
    /// and returns a session token usable as `DhWebClientSessionID` / `WebClientSessionID`
    /// cookie for fast HTTP `.dav` clip streaming via `/RPC_Loadfile`.
    pub fn login_rpc2_session(&self) -> Result<String, NvrError> {
        let login_url = format!(
            "http://{}:{}/RPC2_Login",
            self.config.host, self.config.http_port
        );

        let challenge_body = json!({
            "method": "global.login",
            "params": {
                "userName": self.config.username,
                "password": "",
                "clientType": "Web3.0",
                "loginType": "Direct",
            },
            "id": 1
        });

        let challenge_resp: Value = self
            .http
            .post(&login_url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(challenge_body.to_string())
            .send()?
            .text()
            .and_then(|t| {
                Ok(serde_json::from_str::<Value>(&t).unwrap_or(Value::Null))
            })?;

        let session = challenge_resp
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| NvrError::InvalidResponse("RPC2_Login missing session".to_owned()))?
            .to_owned();
        let params = challenge_resp
            .get("params")
            .ok_or_else(|| NvrError::InvalidResponse("RPC2_Login missing params".to_owned()))?;
        let realm = params
            .get("realm")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let random = params
            .get("random")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let encryption = params
            .get("encryption")
            .and_then(Value::as_str)
            .unwrap_or("Default");

        let pw_hash = compute_rpc2_password_hash(
            &self.config.username,
            &self.config.password,
            realm,
            random,
        );

        let auth_body = json!({
            "method": "global.login",
            "params": {
                "userName": self.config.username,
                "password": pw_hash,
                "clientType": "Web3.0",
                "loginType": "Direct",
                "authorityType": encryption,
                "passwordType": encryption,
            },
            "id": 2,
            "session": session,
        });

        let auth_resp: Value = self
            .http
            .post(&login_url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(auth_body.to_string())
            .send()?
            .text()
            .and_then(|t| {
                Ok(serde_json::from_str::<Value>(&t).unwrap_or(Value::Null))
            })?;

        if auth_resp.get("result").and_then(Value::as_bool) != Some(true) {
            return Err(NvrError::Unauthorized);
        }

        Ok(session)
    }

    /// Streams a recording file directly from `/RPC_Loadfile` into `dest_path` without
    /// buffering the entire clip in memory. Automatically re-authenticates the `RPC2`
    /// session once if the provided token expired or returned 0 bytes.
    pub fn download_rpc_file(
        &self,
        session: Option<&str>,
        file_path: &str,
        dest_path: &Path,
    ) -> Result<(u64, String), NvrError> {
        let dl_client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()?;

        let active_session = match session {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => self.login_rpc2_session()?,
        };

        let url = crate::nvr::build_rpc_loadfile_url(&self.config, file_path);

        match self.stream_url_with_session(&dl_client, &url, &active_session, dest_path) {
            Ok(bytes) if bytes > 0 => Ok((bytes, active_session)),
            Ok(_) | Err(NvrError::Unauthorized) => {
                // Session may have expired on the NVR: re-login once and retry.
                let fresh = self.login_rpc2_session()?;
                let bytes = self.stream_url_with_session(&dl_client, &url, &fresh, dest_path)?;
                if bytes == 0 {
                    return Err(NvrError::InvalidResponse(
                        "NVR returned 0 bytes for recording download".to_owned(),
                    ));
                }
                Ok((bytes, fresh))
            }
            Err(err) => Err(err),
        }
    }

    fn stream_url_with_session(
        &self,
        dl_client: &Client,
        url: &str,
        session: &str,
        dest_path: &Path,
    ) -> Result<u64, NvrError> {
        let cookie = format!("DhWebClientSessionID={session}; WebClientSessionID={session}");
        let mut resp = dl_client
            .get(url)
            .header(reqwest::header::COOKIE, cookie)
            .send()?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(NvrError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(NvrError::UnexpectedStatus(resp.status()));
        }

        let file = File::create(dest_path).map_err(|e| {
            NvrError::InvalidResponse(format!(
                "failed to create destination file {}: {e}",
                dest_path.display()
            ))
        })?;
        let mut writer = BufWriter::new(file);
        let bytes = std::io::copy(&mut resp, &mut writer).map_err(|e| {
            NvrError::InvalidResponse(format!("failed while saving recording data: {e}"))
        })?;
        Ok(bytes)
    }

    /// Queries `/cgi-bin/magicBox.cgi?action=getSystemInfo`.
    pub fn get_system_info(&self) -> Result<SystemInfo, NvrError> {
        let body = self.get_cgi("/cgi-bin/magicBox.cgi?action=getSystemInfo")?;
        Ok(parse_system_info(&body))
    }

    /// Queries `/cgi-bin/global.cgi?action=getCurrentTime`.
    pub fn get_current_time(&self) -> Result<SimpleDateTime, NvrError> {
        let body = self.get_cgi("/cgi-bin/global.cgi?action=getCurrentTime")?;
        for (key, value) in parse_key_value_lines(&body) {
            if key == "result"
                && let Some(dt) = SimpleDateTime::parse_nvr(&value)
            {
                return Ok(dt);
            }
        }
        Err(NvrError::InvalidResponse(format!(
            "unable to parse NVR current time: {}",
            body.trim()
        )))
    }

    /// Queries configured channel titles via `/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle`.
    pub fn get_channel_titles(&self) -> Result<Vec<ChannelInfo>, NvrError> {
        let body = self.get_cgi("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle")?;
        Ok(parse_channel_titles(&body, self.config.max_channels))
    }

    /// Lists all HDD recordings for a 1-based `channel` on a specific calendar `date`
    /// using the Intelbras/Dahua `mediaFileFind.cgi` session API.
    pub fn find_recordings_for_day(
        &self,
        channel: u8,
        date: SimpleDate,
    ) -> Result<Vec<RecordingSegment>, NvrError> {
        let created = self.get_cgi("/cgi-bin/mediaFileFind.cgi?action=factory.create")?;
        let object_id = parse_key_value_lines(&created)
            .into_iter()
            .find_map(|(k, v)| (k == "result" && !v.is_empty()).then_some(v))
            .ok_or_else(|| {
                NvrError::InvalidResponse(format!(
                    "mediaFileFind factory.create returned no object id: {}",
                    created.trim()
                ))
            })?;

        let result = self.query_media_find_session(&object_id, channel, date);

        // Always close and destroy the session so the NVR never leaks finder handles.
        let _ = self.get_cgi(&format!(
            "/cgi-bin/mediaFileFind.cgi?action=findClose&object={object_id}"
        ));
        let _ = self.get_cgi(&format!(
            "/cgi-bin/mediaFileFind.cgi?action=factory.destroy&object={object_id}"
        ));

        result
    }

    fn query_media_find_session(
        &self,
        object_id: &str,
        channel: u8,
        date: SimpleDate,
    ) -> Result<Vec<RecordingSegment>, NvrError> {
        let day = date.format_iso();
        // Intelbras NVD requires `%20` (not `+`) between date and time in StartTime/EndTime.
        let find_path = format!(
            "/cgi-bin/mediaFileFind.cgi?action=findFile&object={object_id}\
             &condition.Channel={channel}\
             &condition.StartTime={day}%2000:00:00\
             &condition.EndTime={day}%2023:59:59"
        );
        let find_resp = self.get_cgi(&find_path)?;
        if !find_resp.trim().starts_with("OK") {
            return Err(NvrError::InvalidResponse(format!(
                "findFile failed: {}",
                find_resp.trim()
            )));
        }

        let mut all_segments = Vec::new();
        while all_segments.len() < MAX_RECORDINGS_PER_DAY {
            let page_resp = self.get_cgi(&format!(
                "/cgi-bin/mediaFileFind.cgi?action=findNextFile&object={object_id}&count={FIND_PAGE_SIZE}"
            ))?;
            let (found, mut page_items) = parse_media_find_page(&page_resp, channel);
            if found == 0 {
                break;
            }
            all_segments.append(&mut page_items);
            if found < FIND_PAGE_SIZE {
                break;
            }
        }

        all_segments.sort_by_key(|seg| (seg.start, seg.end));
        Ok(all_segments)
    }
}

fn compute_rpc2_password_hash(user: &str, password: &str, realm: &str, random: &str) -> String {
    let pass1 = md5_upper(&format!("{user}:{realm}:{password}"));
    md5_upper(&format!("{user}:{random}:{pass1}"))
}

fn md5_upper(input: &str) -> String {
    let digest = Md5::digest(input.as_bytes());
    hex::encode_upper(digest)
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

#[derive(Default)]
struct RawMediaItem {
    channel_zero_based: Option<u8>,
    start_time: Option<String>,
    end_time: Option<String>,
    file_path: Option<String>,
    length_bytes: Option<u64>,
    flags: Vec<String>,
    events: Vec<String>,
    video_stream: Option<String>,
    media_type: Option<String>,
}

fn parse_media_find_page(body: &str, requested_channel: u8) -> (usize, Vec<RecordingSegment>) {
    let mut found = 0usize;
    let mut raw_items: BTreeMap<usize, RawMediaItem> = BTreeMap::new();

    for (key, value) in parse_key_value_lines(body) {
        if key == "found" {
            found = value.parse::<usize>().unwrap_or(0);
            continue;
        }

        if let Some(rest) = key.strip_prefix("items[")
            && let Some((idx_str, field)) = rest.split_once("].")
            && let Ok(idx) = idx_str.parse::<usize>()
        {
            let entry = raw_items.entry(idx).or_default();
            match field {
                "Channel" => entry.channel_zero_based = value.parse::<u8>().ok(),
                "StartTime" => entry.start_time = Some(value),
                "EndTime" => entry.end_time = Some(value),
                "FilePath" => entry.file_path = Some(value),
                "Length" => entry.length_bytes = value.parse::<u64>().ok(),
                "VideoStream" => entry.video_stream = Some(value),
                "Type" => entry.media_type = Some(value),
                f if f.starts_with("Flags[") => entry.flags.push(value),
                f if f.starts_with("Events[") => entry.events.push(value),
                _ => {}
            }
        }
    }

    let mut segments = Vec::with_capacity(raw_items.len());
    for item in raw_items.into_values() {
        // Ignore non-video entries such as snapshots (`jpg`) if any are returned.
        if let Some(mtype) = &item.media_type
            && mtype.eq_ignore_ascii_case("jpg")
        {
            continue;
        }

        let Some(start) = item.start_time.as_deref().and_then(SimpleDateTime::parse_nvr) else {
            continue;
        };
        let Some(end) = item.end_time.as_deref().and_then(SimpleDateTime::parse_nvr) else {
            continue;
        };

        let kind = classify_recording_kind(&item.flags, &item.events);
        let channel = item
            .channel_zero_based
            .map(|c| c.saturating_add(1))
            .unwrap_or(requested_channel);

        segments.push(RecordingSegment {
            channel,
            start,
            end,
            file_path: item.file_path.unwrap_or_default(),
            length_bytes: item.length_bytes,
            kind,
            event_label: item.events.into_iter().next(),
            video_stream: item.video_stream,
        });
    }

    (found, segments)
}

fn classify_recording_kind(flags: &[String], events: &[String]) -> RecordingKind {
    let has_motion_event = events.iter().any(|e| {
        let lower = e.to_ascii_lowercase();
        lower.contains("motion") || lower.contains("alarm") || lower.contains("ivss")
    });
    if has_motion_event || flags.iter().any(|f| f.eq_ignore_ascii_case("Event")) {
        return RecordingKind::Motion;
    }
    if flags.iter().any(|f| f.eq_ignore_ascii_case("Timing")) {
        return RecordingKind::Continuous;
    }
    RecordingKind::Other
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

    #[test]
    fn computes_rpc2_md5_challenge_hash() {
        let hash = compute_rpc2_password_hash("admin", "secret", "Login to NVR", "123456");
        assert_eq!(hash.len(), 32);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }

    #[test]
    fn parses_media_find_page_from_nvd_format() {
        let sample = "\
found=2\r\n\
items[0].Channel=0\r\n\
items[0].StartTime=2026-12-20 01:25:37\r\n\
items[0].EndTime=2026-12-20 01:25:55\r\n\
items[0].FilePath=/mnt/dvr/2026-12-20/0/dav/01/clip.dav\r\n\
items[0].Length=8650752\r\n\
items[0].Type=dav\r\n\
items[0].Flags[0]=Event\r\n\
items[0].Events[0]=VideoMotion\r\n\
items[0].VideoStream=Main\r\n\
items[1].Channel=1\r\n\
items[1].StartTime=2026-12-20 02:00:00\r\n\
items[1].EndTime=2026-12-20 02:10:00\r\n\
items[1].FilePath=/mnt/dvr/2026-12-20/1/dav/02/regular.dav\r\n\
items[1].Length=52428800\r\n\
items[1].Type=dav\r\n\
items[1].Flags[0]=Timing\r\n\
items[1].VideoStream=Main\r\n";
        let (found, segments) = parse_media_find_page(sample, 1);
        assert_eq!(found, 2);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].channel, 1);
        assert_eq!(segments[0].duration_secs(), 18);
        assert_eq!(segments[0].kind, RecordingKind::Motion);
        assert_eq!(segments[0].event_label.as_deref(), Some("VideoMotion"));
        assert_eq!(segments[1].channel, 2);
        assert_eq!(segments[1].duration_secs(), 600);
        assert_eq!(segments[1].kind, RecordingKind::Continuous);
    }
}
