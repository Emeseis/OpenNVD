use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use directories::UserDirs;
use tracing::{info, warn};

use crate::config::NvrConfig;
use crate::nvr::RecordingSegment;
use crate::nvr::client::NvrClient;
use crate::nvr::datetime::{SimpleDate, SimpleDateTime};

/// Result of exporting a single NVR recording clip to disk.
#[derive(Debug, Clone)]
pub struct ExportResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub remuxed_mp4: bool,
}

impl ExportResult {
    pub fn formatted_size(&self) -> String {
        if self.bytes >= 1_073_741_824 {
            format!("{:.2} GB", self.bytes as f64 / 1_073_741_824.0)
        } else if self.bytes >= 1_048_576 {
            format!("{:.1} MB", self.bytes as f64 / 1_048_576.0)
        } else if self.bytes >= 1024 {
            format!("{:.0} KB", self.bytes as f64 / 1024.0)
        } else {
            format!("{} B", self.bytes)
        }
    }
}

/// Returns the default cross-platform directory for saved snapshots (`~/Pictures/OpenNVD`
/// on Linux, `%USERPROFILE%\Pictures\OpenNVD` on Windows).
pub fn default_snapshot_dir() -> PathBuf {
    let base = UserDirs::new()
        .and_then(|u| {
            u.picture_dir()
                .map(Path::to_path_buf)
                .or_else(|| u.download_dir().map(Path::to_path_buf))
                .or_else(|| Some(u.home_dir().to_path_buf()))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("OpenNVD")
}

/// Prepares the snapshot folder and returns a unique `.png` destination path.
pub fn prepare_snapshot_path(channel: u8, tag: &str) -> Result<PathBuf, String> {
    let dir = default_snapshot_dir();
    fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "Failed to create snapshot folder {}: {err}",
            dir.display()
        )
    })?;

    let stem = build_snapshot_stem(channel, tag, current_utc_datetime());
    Ok(unique_path(&dir, &stem, "png"))
}

fn current_utc_datetime() -> SimpleDateTime {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let date = SimpleDate::approx_today_utc();
    let secs_of_day = (secs % 86_400) as u32;
    SimpleDateTime::from_date_and_seconds(date, secs_of_day)
}

pub fn build_snapshot_stem(channel: u8, tag: &str, ts: SimpleDateTime) -> String {
    format!(
        "CH{}_{}_{}_{:02}-{:02}-{:02}",
        channel,
        tag,
        ts.date.format_iso(),
        ts.hour,
        ts.minute,
        ts.second
    )
}

/// Returns the default cross-platform directory for exported clips (`~/Videos/OpenNVD` on Linux,
/// `%USERPROFILE%\Videos\OpenNVD` on Windows, falling back to Downloads or Home).
pub fn default_export_dir() -> PathBuf {
    let base = UserDirs::new()
        .and_then(|u| {
            u.video_dir()
                .map(Path::to_path_buf)
                .or_else(|| u.download_dir().map(Path::to_path_buf))
                .or_else(|| Some(u.home_dir().to_path_buf()))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("OpenNVD")
}

/// Builds a clean, cross-platform filename stem (no `:` or `/` characters).
pub fn build_export_stem(seg: &RecordingSegment) -> String {
    let date = seg.start.date.format_iso();
    let start_hms = format!(
        "{:02}-{:02}-{:02}",
        seg.start.hour, seg.start.minute, seg.start.second
    );
    let end_hms = format!(
        "{:02}-{:02}-{:02}",
        seg.end.hour, seg.end.minute, seg.end.second
    );
    format!("CH{}_{}_{}_to_{}", seg.channel, date, start_hms, end_hms)
}

/// Finds a non-colliding file path in `dir` for `stem.ext`.
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 1..=999 {
        let candidate = dir.join(format!("{stem}_{n}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_export.{ext}"))
}

/// Downloads a recording clip from the NVR via `/RPC_Loadfile` and losslessly remuxes it
/// to `.mp4` via `ffmpeg` when available (falling back to `.dav` if `ffmpeg` is not installed).
pub fn export_recording_clip(
    nvr: &NvrConfig,
    session: Option<&str>,
    seg: &RecordingSegment,
) -> Result<(ExportResult, String), String> {
    if seg.file_path.is_empty() {
        return Err("Recording has no NVR file path to download.".to_owned());
    }

    let out_dir = default_export_dir();
    fs::create_dir_all(&out_dir).map_err(|err| {
        format!(
            "Failed to create export folder {}: {err}",
            out_dir.display()
        )
    })?;

    let stem = build_export_stem(seg);
    let tmp_dav = out_dir.join(format!(".{stem}.dav.part"));

    let client = NvrClient::new(nvr.clone()).map_err(|e| e.to_string())?;
    let (raw_bytes, fresh_session) = client
        .download_rpc_file(session, &seg.file_path, &tmp_dav)
        .map_err(|err| {
            let _ = fs::remove_file(&tmp_dav);
            format!("Download failed: {err}")
        })?;

    // Attempt fast lossless remux to standard `.mp4` via system `ffmpeg`.
    let mp4_path = unique_path(&out_dir, &stem, "mp4");
    let remux_ok = try_remux_dav_to_mp4(&tmp_dav, &mp4_path);
    if remux_ok {
        let _ = fs::remove_file(&tmp_dav);
        let mp4_bytes = fs::metadata(&mp4_path)
            .map(|m| m.len())
            .unwrap_or(raw_bytes);
        info!(path = %mp4_path.display(), bytes = mp4_bytes, "Exported MP4 clip");
        return Ok((
            ExportResult {
                path: mp4_path,
                bytes: mp4_bytes,
                remuxed_mp4: true,
            },
            fresh_session,
        ));
    }

    // Fallback: keep the raw `.dav` file when `ffmpeg` is unavailable or fails.
    let _ = fs::remove_file(&mp4_path);
    let dav_path = unique_path(&out_dir, &stem, "dav");
    fs::rename(&tmp_dav, &dav_path).map_err(|err| {
        let _ = fs::remove_file(&tmp_dav);
        format!("Failed to finalize .dav export: {err}")
    })?;
    info!(path = %dav_path.display(), bytes = raw_bytes, "Exported raw DAV clip");

    Ok((
        ExportResult {
            path: dav_path,
            bytes: raw_bytes,
            remuxed_mp4: false,
        },
        fresh_session,
    ))
}

fn try_remux_dav_to_mp4(src_dav: &Path, dst_mp4: &Path) -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-v", "error", "-i"])
        .arg(src_dav)
        .args(["-c:v", "copy", "-c:a", "aac", "-movflags", "+faststart"])
        .arg(dst_mp4);

    // Prevent a console window from briefly flashing on Windows GUI builds.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let status = cmd.status();

    match status {
        Ok(exit) if exit.success() => fs::metadata(dst_mp4).is_ok_and(|m| m.len() > 0),
        Ok(exit) => {
            warn!(?exit, "ffmpeg remux failed; falling back to raw .dav");
            false
        }
        Err(err) => {
            warn!(%err, "ffmpeg unavailable; falling back to raw .dav");
            false
        }
    }
}

/// Opens a directory in the OS native file manager (Dolphin/Nautilus on Linux, Explorer on Windows).
pub fn open_folder_in_file_manager(dir: &Path) {
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(dir).spawn();

    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(dir).spawn();

    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(dir).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nvr::RecordingKind;
    use crate::nvr::datetime::{SimpleDate, SimpleDateTime};

    #[test]
    fn builds_safe_cross_platform_export_filename_stem() {
        let date = SimpleDate::new(2026, 12, 20).unwrap();
        let seg = RecordingSegment {
            channel: 1,
            start: SimpleDateTime::new(date, 1, 25, 37).unwrap(),
            end: SimpleDateTime::new(date, 1, 25, 55).unwrap(),
            file_path: "/mnt/dvr/test.dav".to_owned(),
            length_bytes: Some(8_650_752),
            kind: RecordingKind::Motion,
            event_label: Some("VideoMotion".to_owned()),
            video_stream: Some("Main".to_owned()),
        };

        let stem = build_export_stem(&seg);
        assert_eq!(stem, "CH1_2026-12-20_01-25-37_to_01-25-55");
        assert!(!stem.contains(':'));
        assert!(!stem.contains('/'));

        let snap = build_snapshot_stem(1, "live", seg.start);
        assert_eq!(snap, "CH1_live_2026-12-20_01-25-37");
    }
}
