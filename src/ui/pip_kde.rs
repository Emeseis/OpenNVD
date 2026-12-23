//! KDE Plasma (KWin) Wayland helper for Picture-in-Picture always-on-top & overlay stacking.
//!
//! Under Wayland (`xdg-shell`), client applications cannot unilaterally force themselves above
//! other windows (and especially not above fullscreen windows such as Remmina). On KDE Plasma,
//! KWin supports user-configured Window Rules (`~/.config/kwinrulesrc`) that elevate matching
//! windows into the `overlay` layer automatically whenever OpenNVD switches its window title to
//! `"OpenNVD [PiP] …"`, and cleanly restore normal decorations/stacking when the title returns
//! to `"OpenNVD"`.

pub const MAIN_WINDOW_TITLE: &str = "OpenNVD";
pub const PIP_WINDOW_TITLE_PREFIX: &str = "OpenNVD [PiP]";

pub const RULE_ID_PIP: &str = "opennvd-pip-above";
pub const RULE_ID_NORMAL: &str = "opennvd-pip-normal";

#[cfg(target_os = "linux")]
use std::process::Command;

/// Builds the window title used while Picture-in-Picture mode is active.
pub fn pip_window_title(channel_label: &str) -> String {
    if channel_label.trim().is_empty() {
        PIP_WINDOW_TITLE_PREFIX.to_owned()
    } else {
        format!("{PIP_WINDOW_TITLE_PREFIX} · {channel_label}")
    }
}

/// Returns `true` when running inside a KDE Plasma Wayland session on Linux.
pub fn is_kde_wayland() -> bool {
    #[cfg(target_os = "linux")]
    {
        let is_wayland = std::env::var("XDG_SESSION_TYPE")
            .map(|v| v.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
            || std::env::var_os("WAYLAND_DISPLAY").is_some();
        let is_kde = std::env::var("XDG_CURRENT_DESKTOP")
            .map(|v| v.to_ascii_lowercase().contains("kde"))
            .unwrap_or(false)
            || std::env::var("DESKTOP_SESSION")
                .map(|v| v.to_ascii_lowercase().contains("plasma"))
                .unwrap_or(false);
        is_wayland && is_kde
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Parses a KConfig comma-separated `rules=` list into unique, non-empty rule IDs.
pub fn parse_rule_ids(raw: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !ids.iter().any(|existing| existing == trimmed) {
            ids.push(trimmed.to_owned());
        }
    }
    ids
}

/// Merges `add_ids` into an existing KConfig `rules=` string while preserving existing order.
pub fn merge_rule_ids(existing_raw: &str, add_ids: &[&str]) -> Vec<String> {
    let mut ids = parse_rule_ids(existing_raw);
    for id in add_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !ids.iter().any(|existing| existing == trimmed) {
            ids.push(trimmed.to_owned());
        }
    }
    ids
}

/// Removes `drop_ids` from an existing KConfig `rules=` string while preserving remaining order.
pub fn remove_rule_ids(existing_raw: &str, drop_ids: &[&str]) -> Vec<String> {
    parse_rule_ids(existing_raw)
        .into_iter()
        .filter(|id| !drop_ids.contains(&id.as_str()))
        .collect()
}

#[cfg(target_os = "linux")]
fn kreadconfig_bin() -> Option<&'static str> {
    for candidate in ["kreadconfig6", "kreadconfig5"] {
        if Command::new(candidate)
            .arg("--help")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn kwriteconfig_bin() -> Option<&'static str> {
    for candidate in ["kwriteconfig6", "kwriteconfig5"] {
        if Command::new(candidate)
            .arg("--help")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_kwin_rules_raw() -> Result<String, String> {
    let bin = kreadconfig_bin()
        .ok_or_else(|| "kreadconfig6/kreadconfig5 not found in PATH".to_owned())?;
    let out = Command::new(bin)
        .args(["--file", "kwinrulesrc", "--group", "General", "--key", "rules"])
        .output()
        .map_err(|err| format!("failed to run {bin}: {err}"))?;
    if !out.status.success() {
        return Err(format!("{bin} exited with {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(target_os = "linux")]
fn kwrite_set(bin: &str, group: &str, key: &str, value: &str, typ: Option<&str>) -> Result<(), String> {
    let mut cmd = Command::new(bin);
    cmd.args(["--file", "kwinrulesrc", "--group", group, "--key", key]);
    if let Some(t) = typ {
        cmd.args(["--type", t]);
    }
    cmd.arg(value);
    let out = cmd
        .output()
        .map_err(|err| format!("failed to run {bin}: {err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{bin} failed for [{group}] {key}: {stderr}"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn kwrite_delete(bin: &str, group: &str, key: &str) {
    let _ = Command::new(bin)
        .args([
            "--file",
            "kwinrulesrc",
            "--group",
            group,
            "--key",
            key,
            "--delete",
        ])
        .output();
}

#[cfg(target_os = "linux")]
fn reconfigure_kwin() -> Result<(), String> {
    // Prefer gdbus (installed by default on Fedora/Debian/Ubuntu), then qdbus6/qdbus.
    let attempts: [(&str, &[&str]); 3] = [
        (
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                "org.kde.KWin",
                "--object-path",
                "/KWin",
                "--method",
                "org.kde.KWin.reconfigure",
            ],
        ),
        ("qdbus6", &["org.kde.KWin", "/KWin", "reconfigure"]),
        ("qdbus", &["org.kde.KWin", "/KWin", "reconfigure"]),
    ];

    let mut last_err = String::from("no D-Bus tool (gdbus/qdbus6/qdbus) available");
    for (bin, args) in attempts {
        match Command::new(bin).args(args).output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => {
                last_err = format!(
                    "{bin} exited with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(err) => {
                last_err = format!("{bin}: {err}");
            }
        }
    }
    Err(format!("KWin rules saved, but reload failed: {last_err}"))
}

/// Checks whether the OpenNVD PiP window rule is currently registered in `~/.config/kwinrulesrc`.
pub fn is_kwin_rule_installed() -> bool {
    #[cfg(target_os = "linux")]
    {
        if !is_kde_wayland() {
            return false;
        }
        read_kwin_rules_raw()
            .map(|raw| parse_rule_ids(&raw).iter().any(|id| id == RULE_ID_PIP))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Triggers KWin to re-evaluate window rules in the background after a brief delay so the
/// Wayland compositor has already committed the updated window title.
pub fn trigger_kwin_reconfigure_async() {
    #[cfg(target_os = "linux")]
    {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let _ = reconfigure_kwin();
        });
    }
}

/// Applies a one-shot (`ApplyNow`) KWin position for the PiP window (e.g. bottom-left corner)
/// and reloads KWin on a background thread so Wayland places the PiP window cleanly while still
/// allowing free dragging afterward.
pub fn apply_kwin_pip_position_and_reconfigure_async(x: i32, y: i32) {
    #[cfg(target_os = "linux")]
    {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            if let Some(bin) = kwriteconfig_bin() {
                let pos_str = format!("{x},{y}");
                let _ = kwrite_set(bin, RULE_ID_PIP, "position", &pos_str, None);
                // KWin SetRule::ApplyNow = 5 (moves window immediately once, remains freely draggable).
                let _ = kwrite_set(bin, RULE_ID_PIP, "positionrule", "5", None);
            }
            let _ = reconfigure_kwin();
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (x, y);
    }
}

/// Installs KWin Window Rules so OpenNVD PiP floats in the `overlay` layer above fullscreen
/// applications (e.g. Remmina) and cleanly restores normal borders/stacking on exit.
pub fn install_kwin_pip_rules() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let bin = kwriteconfig_bin()
            .ok_or_else(|| "kwriteconfig6/kwriteconfig5 not found in PATH".to_owned())?;
        let existing = read_kwin_rules_raw().unwrap_or_default();
        let merged = merge_rule_ids(&existing, &[RULE_ID_PIP, RULE_ID_NORMAL]);
        let count_str = merged.len().to_string();
        let rules_csv = merged.join(",");

        // Rule 1: PiP mode -> Overlay layer (above fullscreen), Keep Above, No Border.
        // KWin StringMatch: 1 = ExactMatch, 2 = SubstringMatch.
        // KWin SetRule/ForceRule: 2 = Force.
        kwrite_set(
            bin,
            RULE_ID_PIP,
            "Description",
            "OpenNVD Picture-in-Picture (Above Fullscreen)",
            None,
        )?;
        kwrite_set(bin, RULE_ID_PIP, "wmclass", "opennvd", None)?;
        kwrite_set(bin, RULE_ID_PIP, "wmclassmatch", "2", None)?;
        kwrite_set(bin, RULE_ID_PIP, "types", "1", None)?;
        kwrite_set(bin, RULE_ID_PIP, "title", PIP_WINDOW_TITLE_PREFIX, None)?;
        kwrite_set(bin, RULE_ID_PIP, "titlematch", "2", None)?;
        kwrite_set(bin, RULE_ID_PIP, "above", "true", Some("bool"))?;
        kwrite_set(bin, RULE_ID_PIP, "aboverule", "2", None)?;
        kwrite_set(bin, RULE_ID_PIP, "layer", "overlay", None)?;
        kwrite_set(bin, RULE_ID_PIP, "layerrule", "2", None)?;
        kwrite_set(bin, RULE_ID_PIP, "noborder", "true", Some("bool"))?;
        kwrite_set(bin, RULE_ID_PIP, "noborderrule", "2", None)?;

        // Rule 2: Normal main window -> restore borders and clear Keep Above on PiP exit.
        // Intentionally omits `layerrule` so F11 fullscreen in main mode works normally.
        kwrite_set(
            bin,
            RULE_ID_NORMAL,
            "Description",
            "OpenNVD Main Window (Restore Normal)",
            None,
        )?;
        kwrite_set(bin, RULE_ID_NORMAL, "wmclass", "opennvd", None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "wmclassmatch", "2", None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "types", "1", None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "title", MAIN_WINDOW_TITLE, None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "titlematch", "1", None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "above", "false", Some("bool"))?;
        kwrite_set(bin, RULE_ID_NORMAL, "aboverule", "2", None)?;
        kwrite_set(bin, RULE_ID_NORMAL, "noborder", "false", Some("bool"))?;
        kwrite_set(bin, RULE_ID_NORMAL, "noborderrule", "2", None)?;

        kwrite_set(bin, "General", "rules", &rules_csv, None)?;
        kwrite_set(bin, "General", "count", &count_str, None)?;

        reconfigure_kwin()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("KDE Plasma KWin rules are only supported on Linux".to_owned())
    }
}

/// Removes the OpenNVD PiP rules from `~/.config/kwinrulesrc` and reloads KWin.
pub fn remove_kwin_pip_rules() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let bin = kwriteconfig_bin()
            .ok_or_else(|| "kwriteconfig6/kwriteconfig5 not found in PATH".to_owned())?;
        let existing = read_kwin_rules_raw().unwrap_or_default();
        let remaining = remove_rule_ids(&existing, &[RULE_ID_PIP, RULE_ID_NORMAL]);
        let count_str = remaining.len().to_string();
        let rules_csv = remaining.join(",");

        kwrite_set(bin, "General", "rules", &rules_csv, None)?;
        kwrite_set(bin, "General", "count", &count_str, None)?;

        for key in [
            "Description",
            "wmclass",
            "wmclassmatch",
            "types",
            "title",
            "titlematch",
            "above",
            "aboverule",
            "layer",
            "layerrule",
            "noborder",
            "noborderrule",
            "position",
            "positionrule",
        ] {
            kwrite_delete(bin, RULE_ID_PIP, key);
            kwrite_delete(bin, RULE_ID_NORMAL, key);
        }

        reconfigure_kwin()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("KDE Plasma KWin rules are only supported on Linux".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_rule_ids_preserves_existing_and_is_idempotent() {
        let initial = "existing-uuid-1, existing-uuid-2";
        let merged = merge_rule_ids(initial, &[RULE_ID_PIP, RULE_ID_NORMAL]);
        assert_eq!(
            merged,
            vec![
                "existing-uuid-1",
                "existing-uuid-2",
                RULE_ID_PIP,
                RULE_ID_NORMAL
            ]
        );

        let merged_again = merge_rule_ids(&merged.join(","), &[RULE_ID_PIP, RULE_ID_NORMAL]);
        assert_eq!(merged_again, merged);
    }

    #[test]
    fn remove_rule_ids_only_drops_opennvd_rules() {
        let raw = format!("user-rule-a,{RULE_ID_PIP},user-rule-b,{RULE_ID_NORMAL}");
        let remaining = remove_rule_ids(&raw, &[RULE_ID_PIP, RULE_ID_NORMAL]);
        assert_eq!(remaining, vec!["user-rule-a", "user-rule-b"]);
    }

    #[test]
    fn pip_window_title_always_starts_with_kwin_match_prefix() {
        let title = pip_window_title("CH1 · Entrada");
        assert!(title.starts_with(PIP_WINDOW_TITLE_PREFIX));
        assert_ne!(title, MAIN_WINDOW_TITLE);
    }
}
