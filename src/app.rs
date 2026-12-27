use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Modifiers, Rect, ResizeDirection, RichText,
    Stroke, StrokeKind, ViewportCommand, WindowLevel,
};
use eframe::glow;
use tracing::{error, info};

use crate::config::AppConfig;
use crate::config::preset::{AspectRatioMode, LayoutKind, Preset, SlotAssignment, StreamProfile};
use crate::nvr::datetime::SimpleDateTime;
use crate::nvr::export::prepare_snapshot_path;
use crate::nvr::{ChannelInfo, SystemInfo, build_live_rtsp_url, client::NvrClient};
use crate::player::{self, PlaybackPlayer, PlaybackStatus, PlayerManager, StreamRequest};
use crate::ui::layout::{
    DividerAxis, LayoutDivider, SplitRatios, clamp_split_ratio, compute_layout, fit_aspect_ratio,
};
use crate::ui::pip_kde::{
    MAIN_WINDOW_TITLE, apply_kwin_pip_position_and_reconfigure_async, install_kwin_pip_rules,
    is_kde_wayland, is_kwin_rule_installed, pip_window_title, remove_kwin_pip_rules,
    trigger_kwin_reconfigure_async,
};
use crate::ui::playback::RecordingsState;
use crate::ui::screen_awake::ScreenAwakeInhibitor;

const NORMAL_MIN_WINDOW_SIZE: egui::Vec2 = egui::vec2(800.0, 480.0);
const DEFAULT_NORMAL_WINDOW_SIZE: egui::Vec2 = egui::vec2(1280.0, 720.0);
const PIP_MIN_WIDTH: f32 = 240.0;
const PIP_MIN_HEIGHT: f32 = 135.0;
const PIP_MIN_WINDOW_SIZE: egui::Vec2 = egui::vec2(PIP_MIN_WIDTH, PIP_MIN_HEIGHT);
const DEFAULT_PIP_PHYSICAL_WIDTH: f32 = 640.0;
const MAX_PIP_WIDTH: f32 = 1280.0;
const PIP_CORNER_MARGIN: f32 = 16.0;
const PIP_RESIZE_MARGIN: f32 = 8.0;
const PIP_SIZE_SETTLE_TIMEOUT: Duration = Duration::from_millis(1200);
const PIP_RESTORE_SETTLE_MIN: Duration = Duration::from_millis(260);
const PIP_RESTORE_SETTLE_TIMEOUT: Duration = Duration::from_millis(900);
const PIP_SNAP_DEBOUNCE: Duration = Duration::from_millis(80);
const PIP_COMPOSITOR_RESIZE_IDLE: Duration = Duration::from_millis(300);
const PIP_TOAST_DURATION: Duration = Duration::from_secs(4);
const BACKGROUND_DISCONNECT_DELAY: Duration = Duration::from_secs(60);
const SCREEN_AWAKE_HIDDEN_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Live,
    Playback,
}

enum NvrProbeOutcome {
    Connected {
        info: SystemInfo,
        channels: Option<Vec<ChannelInfo>>,
        nvr_time: Option<SimpleDateTime>,
    },
    Failed(String),
}

enum SlotContextAction {
    SetAspect(AspectRatioMode),
    SetStream(StreamProfile),
    SetChannel(u8),
    ToggleMaximize,
    EnterPip,
    Snapshot(u8),
    Reconnect,
}

#[derive(Debug, Clone, Copy)]
struct PipActiveResize {
    direction: ResizeDirection,
    aspect: f32,
    start_size: egui::Vec2,
    start_pointer: egui::Pos2,
    start_outer_pos: Option<egui::Pos2>,
}

struct PendingWindowRestore {
    inner_size: egui::Vec2,
    outer_pos: Option<egui::Pos2>,
    maximized: bool,
    fullscreen: bool,
    started_at: Instant,
}

struct PipState {
    slot_idx: usize,
    slot: SlotAssignment,
    prev_inner_size: egui::Vec2,
    prev_outer_pos: Option<egui::Pos2>,
    prev_maximized: bool,
    prev_fullscreen: bool,
    prev_sidebar_visible: bool,
    prev_maximized_slot: Option<usize>,
    always_on_top: bool,
    borderless: bool,
    target_size: egui::Vec2,
    initial_pos: Option<egui::Pos2>,
    entered_at: Instant,
    size_settled: bool,
    kwin_positioned: bool,
    user_resized: bool,
    last_size: egui::Vec2,
    active_resize: Option<PipActiveResize>,
    compositor_resize_dir: Option<(ResizeDirection, Instant)>,
    pending_aspect_snap: Option<(egui::Vec2, Instant)>,
    toast: Option<(String, Instant)>,
}

enum PresetContextAction {
    Edit(usize),
    Duplicate(usize),
    Delete(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewPresetMode {
    FromLayout,
    CloneExisting,
}

struct NewPresetDialog {
    name: String,
    mode: NewPresetMode,
    layout: LayoutKind,
    default_aspect: AspectRatioMode,
    clone_source_idx: usize,
}

struct EditPresetDialog {
    preset_index: usize,
    name: String,
    layout: LayoutKind,
    apply_aspect_all: Option<AspectRatioMode>,
}

struct DeletedPresetUndo {
    index: usize,
    preset: Preset,
}

pub struct OpenNvdApp {
    config: AppConfig,
    saved_config: AppConfig,
    view_mode: ViewMode,
    sidebar_visible: bool,
    is_fullscreen: bool,
    channels: Vec<ChannelInfo>,
    system_info: Option<SystemInfo>,
    status_message: String,
    show_settings: bool,
    new_preset_dialog: Option<NewPresetDialog>,
    edit_preset_dialog: Option<EditPresetDialog>,
    deleted_preset_undo: Option<DeletedPresetUndo>,
    maximized_slot: Option<usize>,
    pip: Option<PipState>,
    last_normal_window_size: egui::Vec2,
    pending_window_restore: Option<PendingWindowRestore>,
    is_kde_wayland: bool,
    kde_pip_rule_installed: bool,
    window_hidden_since: Option<Instant>,
    background_streams_paused: bool,
    screen_awake: ScreenAwakeInhibitor,
    player: PlayerManager,
    playback_player: PlaybackPlayer,
    recordings: RecordingsState,
    probe_rx: Option<Receiver<NvrProbeOutcome>>,
}

impl OpenNvdApp {
    pub fn new(cc: &eframe::CreationContext<'_>, config: AppConfig) -> Self {
        let channels = (1..=config.nvr.max_channels)
            .map(|channel| ChannelInfo {
                channel,
                name: format!("Camera {channel}"),
            })
            .collect();

        let mpv_status = if player::mpv_enabled() {
            match player::probe_mpv_version() {
                Ok(version) => format!("Ready ({version})"),
                Err(err) => format!("libmpv error: {err}"),
            }
        } else {
            "Ready (libmpv disabled)".to_owned()
        };

        let player = PlayerManager::new(cc.egui_ctx.clone(), cc.get_proc_address.clone());
        let playback_player = PlaybackPlayer::new(cc.egui_ctx.clone(), cc.get_proc_address.clone());
        let saved_config = config.clone();
        let kde_wayland = is_kde_wayland();
        let kde_rule = if kde_wayland {
            is_kwin_rule_installed()
        } else {
            false
        };

        let mut app = Self {
            config,
            saved_config,
            view_mode: ViewMode::Live,
            sidebar_visible: true,
            is_fullscreen: false,
            channels,
            system_info: None,
            status_message: mpv_status,
            show_settings: false,
            new_preset_dialog: None,
            edit_preset_dialog: None,
            deleted_preset_undo: None,
            maximized_slot: None,
            pip: None,
            last_normal_window_size: DEFAULT_NORMAL_WINDOW_SIZE,
            pending_window_restore: None,
            is_kde_wayland: kde_wayland,
            kde_pip_rule_installed: kde_rule,
            window_hidden_since: None,
            background_streams_paused: false,
            screen_awake: ScreenAwakeInhibitor::new(),
            player,
            playback_player,
            recordings: RecordingsState::new(),
            probe_rx: None,
        };

        if !app.config.nvr.password.is_empty() {
            app.start_nvr_probe(cc.egui_ctx.clone());
        }

        app
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, fullscreen: bool) {
        self.is_fullscreen = fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(fullscreen));
    }

    fn default_pip_size(ctx: &egui::Context, aspect: Option<f32>) -> egui::Vec2 {
        let ppp = ctx.pixels_per_point().max(0.5);
        let logical_w = (DEFAULT_PIP_PHYSICAL_WIDTH / ppp).clamp(PIP_MIN_WIDTH, MAX_PIP_WIDTH);
        let r = aspect.unwrap_or(16.0 / 9.0);
        compute_aspect_locked_size(logical_w, r, PIP_MIN_WIDTH, MAX_PIP_WIDTH)
    }

    fn initial_pip_size(&self, ctx: &egui::Context, aspect: Option<f32>) -> egui::Vec2 {
        if let Some([w, h]) = self.config.pip_size
            && w.is_finite()
            && h.is_finite()
            && w >= PIP_MIN_WIDTH
            && h >= PIP_MIN_HEIGHT
            && w <= MAX_PIP_WIDTH
            && h <= MAX_PIP_WIDTH
        {
            return match aspect {
                Some(r) => compute_aspect_locked_size(w, r, PIP_MIN_WIDTH, MAX_PIP_WIDTH),
                None => egui::vec2(w.round(), h.round()),
            };
        }
        Self::default_pip_size(ctx, aspect)
    }

    fn compute_bottom_left_pos(ctx: &egui::Context, pip_size: egui::Vec2) -> Option<egui::Pos2> {
        let monitor = ctx.input(|i| i.viewport().monitor_size)?;
        if monitor.x < 100.0 || monitor.y < 100.0 {
            return None;
        }
        let x = PIP_CORNER_MARGIN;
        let y = (monitor.y - pip_size.y - PIP_CORNER_MARGIN).max(PIP_CORNER_MARGIN);
        Some(egui::pos2(x.round(), y.round()))
    }

    fn persist_pip_size(&mut self, size: egui::Vec2) {
        if size.x > MAX_PIP_WIDTH || size.y > MAX_PIP_WIDTH {
            return;
        }
        let clamped = [
            size.x.clamp(PIP_MIN_WIDTH, MAX_PIP_WIDTH).round(),
            size.y.clamp(PIP_MIN_HEIGHT, MAX_PIP_WIDTH).round(),
        ];
        if let Some([prev_w, prev_h]) = self.saved_config.pip_size
            && (prev_w - clamped[0]).abs() < 4.0
            && (prev_h - clamped[1]).abs() < 4.0
        {
            return;
        }
        self.config.pip_size = Some(clamped);
        self.saved_config.pip_size = Some(clamped);
        if let Err(err) = self.saved_config.save() {
            error!(%err, "Failed to persist PiP window size");
        }
    }

    fn clear_saved_pip_size(&mut self) {
        if self.config.pip_size.is_none() && self.saved_config.pip_size.is_none() {
            return;
        }
        self.config.pip_size = None;
        self.saved_config.pip_size = None;
        if let Err(err) = self.saved_config.save() {
            error!(%err, "Failed to clear saved PiP window size");
        }
    }

    fn set_pip_toast(&mut self, msg: impl Into<String>) {
        if let Some(pip) = self.pip.as_mut() {
            pip.toast = Some((msg.into(), Instant::now()));
        }
    }

    fn update_pip_title(&self, ctx: &egui::Context) {
        if let Some(pip) = &self.pip {
            let label = self.channel_label(pip.slot.channel);
            ctx.send_viewport_cmd(ViewportCommand::Title(pip_window_title(&label)));
        }
    }

    fn enter_pip(&mut self, ctx: &egui::Context, requested_slot_idx: usize) {
        if self.pip.is_some() || self.view_mode != ViewMode::Live {
            return;
        }
        let Some(preset) = self.config.active_preset() else {
            return;
        };
        let slot_idx = if requested_slot_idx < preset.slots.len() {
            requested_slot_idx
        } else {
            0
        };
        let Some(slot) = preset.slots.get(slot_idx).cloned() else {
            return;
        };

        let (prev_outer_pos, prev_maximized) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.outer_rect.map(|r| r.min),
                vp.maximized.unwrap_or(false),
            )
        });
        let prev_fullscreen = self.is_fullscreen;
        let content_size = ctx.content_rect().size();
        let prev_inner_size = if !prev_maximized
            && !prev_fullscreen
            && content_size.x >= NORMAL_MIN_WINDOW_SIZE.x - 1.0
            && content_size.y >= NORMAL_MIN_WINDOW_SIZE.y - 1.0
        {
            content_size
        } else {
            self.last_normal_window_size
        };
        let source_aspect = self.player.slot_snapshot(slot_idx).source_aspect;
        let locked_aspect = pip_locked_aspect(slot.aspect_ratio, source_aspect);
        let pip_size = self.initial_pip_size(ctx, locked_aspect);
        let initial_pos = Self::compute_bottom_left_pos(ctx, pip_size);

        if prev_fullscreen {
            self.set_fullscreen(ctx, false);
        }
        if prev_maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        }

        let label = self.channel_label(slot.channel);
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(PIP_MIN_WINDOW_SIZE));
        if !prev_maximized && !prev_fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(pip_size));
            if let Some(pos) = initial_pos {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            }
        }
        ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        ctx.send_viewport_cmd(ViewportCommand::Title(pip_window_title(&label)));

        self.show_settings = false;
        self.new_preset_dialog = None;
        self.edit_preset_dialog = None;
        self.pending_window_restore = None;

        self.pip = Some(PipState {
            slot_idx,
            slot,
            prev_inner_size,
            prev_outer_pos,
            prev_maximized,
            prev_fullscreen,
            prev_sidebar_visible: self.sidebar_visible,
            prev_maximized_slot: self.maximized_slot,
            always_on_top: true,
            borderless: true,
            target_size: pip_size,
            initial_pos,
            entered_at: Instant::now(),
            size_settled: false,
            kwin_positioned: false,
            user_resized: false,
            last_size: pip_size,
            active_resize: None,
            compositor_resize_dir: None,
            pending_aspect_snap: None,
            toast: None,
        });

        info!(
            slot_idx,
            width = pip_size.x,
            height = pip_size.y,
            "Entered Picture-in-Picture mode"
        );
    }

    fn exit_pip(&mut self, ctx: &egui::Context) {
        let Some(pip) = self.pip.take() else {
            return;
        };

        if pip.size_settled && pip.user_resized {
            self.persist_pip_size(pip.last_size);
        }
        self.sidebar_visible = pip.prev_sidebar_visible;
        self.maximized_slot = pip.prev_maximized_slot;

        ctx.send_viewport_cmd(ViewportCommand::Title(MAIN_WINDOW_TITLE.to_owned()));
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
        ctx.send_viewport_cmd(ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(NORMAL_MIN_WINDOW_SIZE));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(pip.prev_inner_size));
        if let Some(pos) = pip.prev_outer_pos {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
        if !self.is_kde_wayland {
            if pip.prev_maximized {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            if pip.prev_fullscreen {
                self.set_fullscreen(ctx, true);
            }
        }
        if self.is_kde_wayland && self.kde_pip_rule_installed {
            trigger_kwin_reconfigure_async();
        }

        // Enforce restoration across frames until KWin/Wayland finishes re-applying normal
        // decorations & rules (which otherwise override a single-frame `InnerSize` back to 800×480).
        self.pending_window_restore = Some(PendingWindowRestore {
            inner_size: pip.prev_inner_size,
            outer_pos: pip.prev_outer_pos,
            maximized: pip.prev_maximized,
            fullscreen: pip.prev_fullscreen,
            started_at: Instant::now(),
        });

        self.status_message = "Exited Picture-in-Picture".to_owned();
        info!(
            width = pip.prev_inner_size.x,
            height = pip.prev_inner_size.y,
            maximized = pip.prev_maximized,
            fullscreen = pip.prev_fullscreen,
            "Exited Picture-in-Picture mode"
        );
    }

    fn poll_pending_window_restore(&mut self, ctx: &egui::Context) {
        let Some(restore) = self.pending_window_restore.as_ref() else {
            return;
        };
        let elapsed = restore.started_at.elapsed();
        let target_size = restore.inner_size;
        let target_pos = restore.outer_pos;
        let target_max = restore.maximized;
        let target_fs = restore.fullscreen;

        let (vp_maximized, vp_fullscreen) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.maximized.unwrap_or(false),
                vp.fullscreen.unwrap_or(self.is_fullscreen),
            )
        });
        let cur_size = ctx.content_rect().size();

        let kde_wait_done = !self.is_kde_wayland
            || !self.kde_pip_rule_installed
            || elapsed >= Duration::from_millis(140);

        let matched = if target_fs {
            vp_fullscreen
        } else if target_max {
            vp_maximized
        } else {
            (cur_size.x - target_size.x).abs() <= 16.0
                && (cur_size.y - target_size.y).abs() <= 16.0
        };

        if elapsed >= PIP_RESTORE_SETTLE_TIMEOUT
            || (matched && elapsed >= PIP_RESTORE_SETTLE_MIN)
        {
            self.pending_window_restore = None;
            return;
        }

        if kde_wait_done && !matched {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(NORMAL_MIN_WINDOW_SIZE));
            if target_fs {
                self.set_fullscreen(ctx, true);
            } else if target_max {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            } else {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(target_size));
                if let Some(pos) = target_pos {
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(40));
    }

    fn install_kde_pip_rule(&mut self) {
        match install_kwin_pip_rules() {
            Ok(()) => {
                self.kde_pip_rule_installed = true;
                let msg = "KDE Plasma KWin rule active (Overlay above fullscreen)".to_owned();
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
                info!("Installed KDE Plasma KWin PiP overlay rules");
            }
            Err(err) => {
                error!(%err, "Failed to install KDE Plasma KWin PiP rules");
                let msg = format!("KDE rule failed: {err}");
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
            }
        }
    }

    fn remove_kde_pip_rule(&mut self) {
        match remove_kwin_pip_rules() {
            Ok(()) => {
                self.kde_pip_rule_installed = false;
                let msg = "Removed KDE Plasma PiP rule".to_owned();
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
                info!("Removed KDE Plasma KWin PiP rules");
            }
            Err(err) => {
                error!(%err, "Failed to remove KDE Plasma KWin PiP rules");
                let msg = format!("Remove KDE rule failed: {err}");
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
            }
        }
    }

    fn take_live_snapshot(&mut self, slot_idx: usize, channel: u8) {
        match prepare_snapshot_path(channel, "live")
            .and_then(|path| self.player.take_snapshot(slot_idx, &path).map(|()| path))
        {
            Ok(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("snapshot.png");
                info!(path = %path.display(), "Saved live camera snapshot");
                let msg = format!("Snapshot saved: {name}");
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
            }
            Err(err) => {
                error!(%err, "Live snapshot failed");
                let msg = format!("Snapshot failed: {err}");
                self.status_message = msg.clone();
                self.set_pip_toast(msg);
            }
        }
    }

    fn channel_label(&self, channel: u8) -> String {
        self.channels
            .iter()
            .find(|c| c.channel == channel)
            .map(|c| format!("CH{channel} · {}", c.name))
            .unwrap_or_else(|| format!("CH{channel}"))
    }

    fn is_preset_dirty(&self, index: usize) -> bool {
        self.config.presets.get(index) != self.saved_config.presets.get(index)
    }

    fn active_preset_dirty(&self) -> bool {
        self.is_preset_dirty(self.config.active_preset_index)
    }

    /// Persists `self.saved_config` to disk and updates status messaging.
    fn persist_saved_config(&mut self, success_message: Option<String>) {
        match self.saved_config.save() {
            Ok(path) => {
                info!(?path, "Saved configuration");
                self.status_message = success_message
                    .unwrap_or_else(|| format!("Saved config to {}", path.display()));
            }
            Err(err) => {
                error!(%err, "Failed to save configuration");
                self.status_message = format!("Save failed: {err}");
            }
        }
    }

    /// Saves the active preset's in-place edits (slots, channels, streams, aspect ratios, dividers).
    fn save_active_preset(&mut self) {
        let idx = self.config.active_preset_index;
        if let Some(active) = self.config.presets.get(idx).cloned() {
            if let Some(saved_slot) = self.saved_config.presets.get_mut(idx) {
                *saved_slot = active.clone();
            }
            self.saved_config.active_preset_index = idx;
            let name = active.name;
            self.persist_saved_config(Some(format!("Saved preset \"{name}\"")));
        }
    }

    /// Reverts unsaved edits on the active preset back to the last saved state.
    fn undo_active_preset(&mut self) {
        let idx = self.config.active_preset_index;
        if let Some(saved) = self.saved_config.presets.get(idx).cloned()
            && let Some(current) = self.config.presets.get_mut(idx)
        {
            *current = saved;
            self.maximized_slot = None;
            self.ensure_active_preset_slots();
            self.status_message = "Reverted unsaved preset changes".to_owned();
        }
    }

    /// Saves NVR connection settings without overwriting unrelated unsaved preset edits.
    fn save_nvr_settings(&mut self) {
        self.saved_config.nvr = self.config.nvr.clone();
        self.saved_config.keep_screen_awake = self.config.keep_screen_awake;
        self.persist_saved_config(Some("Saved NVR settings".to_owned()));
    }

    /// Persists the `keep_screen_awake` toggle immediately without disturbing unsaved preset edits.
    fn save_keep_screen_awake(&mut self) {
        self.saved_config.keep_screen_awake = self.config.keep_screen_awake;
        if !self.config.keep_screen_awake {
            self.screen_awake.set_active(false);
        }
        let msg = if self.config.keep_screen_awake {
            "Keep screen awake enabled"
        } else {
            "Keep screen awake disabled"
        };
        self.persist_saved_config(Some(msg.to_owned()));
    }

    /// Returns `true` when at least one currently visible live camera stream is actively playing.
    fn has_active_live_cameras(&self) -> bool {
        if self.view_mode != ViewMode::Live || self.config.nvr.password.is_empty() {
            return false;
        }
        if let Some(pip) = &self.pip {
            return matches!(
                self.player.slot_snapshot(pip.slot_idx).status,
                PlaybackStatus::Playing
            );
        }
        if let Some(max_idx) = self.maximized_slot {
            return matches!(
                self.player.slot_snapshot(max_idx).status,
                PlaybackStatus::Playing
            );
        }
        let Some(preset) = self.config.active_preset() else {
            return false;
        };
        (0..preset.layout.slot_count()).any(|slot_idx| {
            matches!(
                self.player.slot_snapshot(slot_idx).status,
                PlaybackStatus::Playing
            )
        })
    }

    /// Reorders presets and persists the new order immediately without committing unsaved
    /// per-preset edits.
    fn reorder_and_persist_preset(&mut self, index: usize, delta: isize) {
        let target = index as isize + delta;
        if target < 0 || (target as usize) >= self.config.presets.len() {
            return;
        }
        let target = target as usize;

        self.config.presets.swap(index, target);
        if index < self.saved_config.presets.len() && target < self.saved_config.presets.len() {
            self.saved_config.presets.swap(index, target);
        }

        if self.config.active_preset_index == index {
            self.config.active_preset_index = target;
        } else if self.config.active_preset_index == target {
            self.config.active_preset_index = index;
        }
        self.saved_config.active_preset_index = self.config.active_preset_index;

        if let Some(dialog) = &mut self.edit_preset_dialog {
            if dialog.preset_index == index {
                dialog.preset_index = target;
            } else if dialog.preset_index == target {
                dialog.preset_index = index;
            }
        }

        self.persist_saved_config(Some("Updated preset order".to_owned()));
    }

    fn open_new_preset_dialog(&mut self) {
        let active_idx = self.config.active_preset_index;
        self.new_preset_dialog = Some(NewPresetDialog {
            name: String::new(),
            mode: NewPresetMode::FromLayout,
            layout: LayoutKind::ThreeFeatured,
            default_aspect: AspectRatioMode::SixteenByNine,
            clone_source_idx: active_idx,
        });
    }

    fn open_edit_preset_dialog(&mut self, idx: usize) {
        if let Some(preset) = self.config.presets.get(idx) {
            self.edit_preset_dialog = Some(EditPresetDialog {
                preset_index: idx,
                name: preset.name.clone(),
                layout: preset.layout,
                apply_aspect_all: None,
            });
        }
    }

    fn duplicate_preset(&mut self, idx: usize) {
        let Some(source) = self.config.presets.get(idx).cloned() else {
            return;
        };
        let cloned = Preset {
            name: format!("{} (Copy)", source.name),
            ..source
        };
        let insert_at = idx + 1;
        self.config.presets.insert(insert_at, cloned.clone());
        let saved_insert = insert_at.min(self.saved_config.presets.len());
        self.saved_config.presets.insert(saved_insert, cloned.clone());
        self.config.active_preset_index = insert_at;
        self.saved_config.active_preset_index = insert_at;
        self.maximized_slot = None;
        self.persist_saved_config(Some(format!("Duplicated preset \"{}\"", cloned.name)));
    }

    fn delete_preset(&mut self, idx: usize) {
        if self.config.presets.len() <= 1 || idx >= self.config.presets.len() {
            return;
        }

        let removed = self.config.presets.remove(idx);
        if idx < self.saved_config.presets.len() {
            self.saved_config.presets.remove(idx);
        }

        if self.config.active_preset_index >= self.config.presets.len() {
            self.config.active_preset_index = self.config.presets.len() - 1;
        } else if idx < self.config.active_preset_index {
            self.config.active_preset_index -= 1;
        }
        self.saved_config.active_preset_index = self.config.active_preset_index;
        self.maximized_slot = None;

        if self
            .edit_preset_dialog
            .as_ref()
            .is_some_and(|d| d.preset_index == idx)
        {
            self.edit_preset_dialog = None;
        }

        let deleted_name = removed.name.clone();
        self.deleted_preset_undo = Some(DeletedPresetUndo {
            index: idx,
            preset: removed,
        });
        self.persist_saved_config(Some(format!("Deleted preset \"{deleted_name}\"")));
    }

    fn undo_delete_preset(&mut self) {
        let Some(undo) = self.deleted_preset_undo.take() else {
            return;
        };
        let insert_at = undo.index.min(self.config.presets.len());
        let name = undo.preset.name.clone();
        self.config.presets.insert(insert_at, undo.preset.clone());
        let saved_insert = insert_at.min(self.saved_config.presets.len());
        self.saved_config.presets.insert(saved_insert, undo.preset);
        self.config.active_preset_index = insert_at;
        self.saved_config.active_preset_index = insert_at;
        self.maximized_slot = None;
        self.persist_saved_config(Some(format!("Restored preset \"{name}\"")));
    }

    fn start_nvr_probe(&mut self, ctx: egui::Context) {
        let nvr_cfg = self.config.nvr.clone();
        let (tx, rx) = mpsc::channel();
        self.probe_rx = Some(rx);
        self.status_message = format!("Connecting to {}…", nvr_cfg.host);

        thread::spawn(move || {
            let outcome = match NvrClient::new(nvr_cfg) {
                Ok(client) => match client.get_system_info() {
                    Ok(info) => {
                        let channels = client.get_channel_titles().ok();
                        let nvr_time = client.get_current_time().ok();
                        NvrProbeOutcome::Connected {
                            info,
                            channels,
                            nvr_time,
                        }
                    }
                    Err(err) => NvrProbeOutcome::Failed(format!("NVR error: {err}")),
                },
                Err(err) => NvrProbeOutcome::Failed(format!("HTTP client error: {err}")),
            };
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
    }

    fn poll_nvr_probe(&mut self) {
        let Some(rx) = &self.probe_rx else {
            return;
        };

        match rx.try_recv() {
            Ok(NvrProbeOutcome::Connected {
                info,
                channels,
                nvr_time,
            }) => {
                let model = info.display_model();
                self.system_info = Some(info);
                if let Some(titles) = channels {
                    self.channels = titles;
                }
                if let Some(dt) = nvr_time {
                    self.recordings.set_nvr_today(dt.date);
                }
                self.status_message = format!("Connected to {model} ({})", self.config.nvr.host);
                self.probe_rx = None;
            }
            Ok(NvrProbeOutcome::Failed(err)) => {
                self.status_message = err;
                self.probe_rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.probe_rx = None;
            }
        }
    }

    fn ensure_active_preset_slots(&mut self) {
        let max_channels = self.config.nvr.max_channels.max(1);
        if let Some(preset) = self.config.active_preset_mut() {
            preset.ensure_slot_count(max_channels, AspectRatioMode::SixteenByNine);
            let needed = preset.layout.slot_count();

            if let Some(max_idx) = self.maximized_slot
                && max_idx >= needed
            {
                self.maximized_slot = None;
            }
        }
    }

    fn sync_live_streams(&mut self) {
        if self.view_mode != ViewMode::Live || self.config.nvr.password.is_empty() {
            self.player.sync_slots(&[]);
            return;
        }

        // In Picture-in-Picture mode, keep only the single PiP slot running and pause all others
        // to save CPU, GPU, and network bandwidth while working in other apps.
        if let Some(pip) = &self.pip {
            let mut requests = vec![None; pip.slot_idx + 1];
            requests[pip.slot_idx] =
                build_live_rtsp_url(&self.config.nvr, pip.slot.channel, pip.slot.stream, true)
                    .ok()
                    .map(|url| StreamRequest {
                        channel: pip.slot.channel,
                        stream: pip.slot.stream,
                        url: url.into(),
                    });
            self.player.sync_slots(&requests);
            self.player.set_slot_standby(pip.slot_idx, false);
            return;
        }

        let Some(preset) = self.config.active_preset() else {
            self.player.sync_slots(&[]);
            return;
        };

        let slot_count = preset.layout.slot_count();
        let mut requests = Vec::with_capacity(slot_count);

        for slot_idx in 0..slot_count {
            let req = preset.slots.get(slot_idx).and_then(|slot| {
                build_live_rtsp_url(&self.config.nvr, slot.channel, slot.stream, true)
                    .ok()
                    .map(|url| StreamRequest {
                        channel: slot.channel,
                        stream: slot.stream,
                        url: url.into(),
                    })
            });
            requests.push(req);
        }

        self.player.sync_slots(&requests);

        if let Some(max_idx) = self.maximized_slot {
            for slot_idx in 0..slot_count {
                self.player.set_slot_standby(slot_idx, slot_idx != max_idx);
            }
        } else {
            self.player.set_all_standby(false);
        }
    }

    fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        let active_dirty = self.active_preset_dirty();

        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let toggle_label = if self.sidebar_visible {
                    "◀ Panel"
                } else {
                    "▶ Panel"
                };
                if ui
                    .button(toggle_label)
                    .on_hover_text("Toggle sidebar (Ctrl+B)")
                    .clicked()
                {
                    self.sidebar_visible = !self.sidebar_visible;
                }

                ui.heading("OpenNVD");
                ui.separator();

                let prev_mode = self.view_mode;
                ui.selectable_value(&mut self.view_mode, ViewMode::Live, "Live View");
                ui.selectable_value(&mut self.view_mode, ViewMode::Playback, "Recordings");

                if self.view_mode != prev_mode {
                    match self.view_mode {
                        ViewMode::Live => {
                            self.playback_player.stop();
                        }
                        ViewMode::Playback => {
                            self.player.sync_slots(&[]);
                            self.recordings
                                .ensure_loaded(&self.config.nvr, ui.ctx().clone());
                        }
                    }
                }

                if self.view_mode == ViewMode::Live && self.maximized_slot.is_some() {
                    ui.separator();
                    if ui.button("Exit Full Slot").clicked() {
                        self.maximized_slot = None;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let fs_label = if self.is_fullscreen {
                        "Exit Fullscreen"
                    } else {
                        "Fullscreen"
                    };
                    if ui
                        .button(fs_label)
                        .on_hover_text("Toggle window fullscreen (F11)")
                        .clicked()
                    {
                        self.set_fullscreen(ui.ctx(), !self.is_fullscreen);
                    }
                    if self.view_mode == ViewMode::Live
                        && ui
                            .button("PiP")
                            .on_hover_text(
                                "Picture-in-Picture mode for 1 camera — pauses other slots (P)",
                            )
                            .clicked()
                    {
                        let target = self.maximized_slot.unwrap_or(0);
                        self.enter_pip(ui.ctx(), target);
                    }
                    if ui.button("NVR Settings").clicked() {
                        self.show_settings = true;
                    }
                    if ui.button("Reconnect").clicked() {
                        self.player.reconnect_all();
                        if !self.config.nvr.password.is_empty() {
                            self.start_nvr_probe(ui.ctx().clone());
                        }
                    }

                    // Contextual Save / Undo shown in top bar when the active preset has unsaved edits,
                    // so users still see it even when the sidebar is collapsed.
                    if self.view_mode == ViewMode::Live && active_dirty {
                        ui.separator();
                        if ui
                            .button("Undo")
                            .on_hover_text("Revert unsaved changes to the active preset")
                            .clicked()
                        {
                            self.undo_active_preset();
                        }
                        if ui
                            .button(RichText::new("Save *").strong())
                            .on_hover_text("Save changes to the active preset")
                            .clicked()
                        {
                            self.save_active_preset();
                        }
                    }

                    ui.label(RichText::new(&self.status_message).small().weak());
                });
            });
        });
    }

    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        if !self.sidebar_visible {
            return;
        }

        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(272.0)
            .min_size(230.0)
            .max_size(420.0)
            .show(ui, |ui| {
                if self.view_mode == ViewMode::Playback {
                    self.recordings.draw_sidebar(
                        ui,
                        &self.config.nvr,
                        &self.channels,
                        &mut self.playback_player,
                    );
                    return;
                }

                // Presets header with "+ New" button
                ui.horizontal(|ui| {
                    ui.heading("Presets");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("+ New")
                            .on_hover_text("Create a new preset or clone an existing one")
                            .clicked()
                        {
                            self.open_new_preset_dialog();
                        }
                    });
                });
                ui.add_space(4.0);

                // Temporary undo banner when a preset was just deleted
                let mut trigger_undo_delete = false;
                let mut dismiss_undo_delete = false;
                if let Some(deleted) = &self.deleted_preset_undo {
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(38, 32, 24))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(120, 92, 48)))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Deleted \"{}\"", deleted.preset.name))
                                        .small(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            dismiss_undo_delete = true;
                                        }
                                        if ui.small_button("Undo").clicked() {
                                            trigger_undo_delete = true;
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
                if trigger_undo_delete {
                    self.undo_delete_preset();
                } else if dismiss_undo_delete {
                    self.deleted_preset_undo = None;
                }

                // Clean preset list (left-click selects, right-click edits/duplicates/deletes, arrows reorder & save immediately)
                let previous_preset = self.config.active_preset_index;
                let mut selected = previous_preset;
                let mut move_op: Option<(usize, isize)> = None;
                let mut preset_action: Option<PresetContextAction> = None;
                let preset_count = self.config.presets.len();

                for (idx, preset) in self.config.presets.iter().enumerate() {
                    let is_selected = idx == selected;
                    let is_modified = self.saved_config.presets.get(idx) != Some(preset);
                    let dirty_mark = if is_modified { " *" } else { "" };

                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(idx + 1 < preset_count, egui::Button::new("↓").small())
                                .on_hover_text("Move preset down (saves immediately)")
                                .clicked()
                            {
                                move_op = Some((idx, 1));
                            }
                            if ui
                                .add_enabled(idx > 0, egui::Button::new("↑").small())
                                .on_hover_text("Move preset up (saves immediately)")
                                .clicked()
                            {
                                move_op = Some((idx, -1));
                            }

                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let response = ui.selectable_label(
                                        is_selected,
                                        format!("{}{}\n{}", preset.name, dirty_mark, preset.layout.label()),
                                    );
                                    if response.clicked() {
                                        selected = idx;
                                    }
                                    response.context_menu(|ui| {
                                        ui.label(RichText::new(&preset.name).strong());
                                        ui.separator();
                                        if ui.button("Edit…").clicked() {
                                            preset_action = Some(PresetContextAction::Edit(idx));
                                            ui.close();
                                        }
                                        if ui.button("Duplicate").clicked() {
                                            preset_action = Some(PresetContextAction::Duplicate(idx));
                                            ui.close();
                                        }
                                        ui.separator();
                                        let can_delete = preset_count > 1;
                                        if ui
                                            .add_enabled(can_delete, egui::Button::new("Delete"))
                                            .clicked()
                                        {
                                            preset_action = Some(PresetContextAction::Delete(idx));
                                            ui.close();
                                        }
                                    });
                                },
                            );
                        });
                    });
                }

                if selected != previous_preset {
                    self.config.active_preset_index = selected;
                    self.maximized_slot = None;
                    self.ensure_active_preset_slots();
                }

                if let Some((idx, delta)) = move_op {
                    self.reorder_and_persist_preset(idx, delta);
                }

                if let Some(action) = preset_action {
                    match action {
                        PresetContextAction::Edit(idx) => self.open_edit_preset_dialog(idx),
                        PresetContextAction::Duplicate(idx) => self.duplicate_preset(idx),
                        PresetContextAction::Delete(idx) => self.delete_preset(idx),
                    }
                }

                ui.separator();

                // Active preset Slots section with contextual Save / Undo
                let active_dirty = self.active_preset_dirty();
                ui.horizontal(|ui| {
                    ui.heading("Slots");
                    if active_dirty {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("Undo")
                                .on_hover_text("Revert unsaved changes to this preset")
                                .clicked()
                            {
                                self.undo_active_preset();
                            }
                            if ui
                                .small_button(RichText::new("Save *").strong())
                                .on_hover_text("Save changes to this preset")
                                .clicked()
                            {
                                self.save_active_preset();
                            }
                        });
                    }
                });
                ui.add_space(4.0);

                let max_channels = self.config.nvr.max_channels.max(1);
                if let Some(preset) = self.config.active_preset_mut() {
                    for (slot_idx, slot) in preset.slots.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("#{}", slot_idx + 1));
                            egui::ComboBox::from_id_salt(("slot_ch", slot_idx))
                                .width(66.0)
                                .selected_text(format!("CH {}", slot.channel))
                                .show_ui(ui, |ui| {
                                    for ch in 1..=max_channels {
                                        ui.selectable_value(
                                            &mut slot.channel,
                                            ch,
                                            format!("CH {ch}"),
                                        );
                                    }
                                });
                            egui::ComboBox::from_id_salt(("slot_stream", slot_idx))
                                .width(60.0)
                                .selected_text(slot.stream.label())
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut slot.stream,
                                        StreamProfile::Main,
                                        StreamProfile::Main.label(),
                                    );
                                    ui.selectable_value(
                                        &mut slot.stream,
                                        StreamProfile::Extra,
                                        StreamProfile::Extra.label(),
                                    );
                                });
                            egui::ComboBox::from_id_salt(("slot_aspect", slot_idx))
                                .width(64.0)
                                .selected_text(slot.aspect_ratio.label())
                                .show_ui(ui, |ui| {
                                    for mode in AspectRatioMode::ALL {
                                        ui.selectable_value(
                                            &mut slot.aspect_ratio,
                                            mode,
                                            mode.label(),
                                        );
                                    }
                                });
                        });
                    }
                }

                ui.separator();
                ui.heading("NVR");
                ui.label(format!(
                    "{}:{}",
                    self.config.nvr.host, self.config.nvr.http_port
                ));
                if let Some(info) = &self.system_info {
                    ui.label(RichText::new(info.display_model()).small().weak());
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Right-click a preset or camera for options · Double-click to maximize.",
                    )
                    .small()
                    .weak(),
                );
            });
    }

    fn apply_slot_context_action(
        &mut self,
        ctx: &egui::Context,
        slot_idx: usize,
        action: SlotContextAction,
    ) {
        match action {
            SlotContextAction::SetAspect(aspect) => {
                if let Some(preset) = self.config.active_preset_mut()
                    && let Some(slot) = preset.slots.get_mut(slot_idx)
                {
                    slot.aspect_ratio = aspect;
                }
            }
            SlotContextAction::SetStream(stream) => {
                if let Some(preset) = self.config.active_preset_mut()
                    && let Some(slot) = preset.slots.get_mut(slot_idx)
                {
                    slot.stream = stream;
                }
            }
            SlotContextAction::SetChannel(channel) => {
                if let Some(preset) = self.config.active_preset_mut()
                    && let Some(slot) = preset.slots.get_mut(slot_idx)
                {
                    slot.channel = channel;
                }
            }
            SlotContextAction::ToggleMaximize => {
                self.maximized_slot = if self.maximized_slot == Some(slot_idx) {
                    None
                } else {
                    Some(slot_idx)
                };
            }
            SlotContextAction::EnterPip => {
                self.enter_pip(ctx, slot_idx);
            }
            SlotContextAction::Snapshot(channel) => {
                self.take_live_snapshot(slot_idx, channel);
            }
            SlotContextAction::Reconnect => {
                self.player.reconnect_slot(slot_idx);
            }
        }
    }

    fn draw_camera_slot(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        slot_idx: usize,
        slot: &SlotAssignment,
        slot_rect: Rect,
        is_maximized: bool,
        defer_resize: bool,
    ) {
        let snapshot = self.player.slot_snapshot(slot_idx);
        let video_rect = fit_aspect_ratio(slot_rect, slot.aspect_ratio, snapshot.source_aspect);
        let is_failed = matches!(snapshot.status, PlaybackStatus::Failed(_));

        let interaction = ui.interact(
            slot_rect,
            ui.scope_id().with(("camera_slot", slot_idx)),
            egui::Sense::click(),
        );

        let mut context_action: Option<SlotContextAction> = None;
        let max_channels = self.config.nvr.max_channels.max(1);
        let channel_titles: Vec<(u8, String)> = (1..=max_channels)
            .map(|ch| (ch, self.channel_label(ch)))
            .collect();

        interaction.context_menu(|ui| {
            ui.label(RichText::new(self.channel_label(slot.channel)).strong());
            ui.separator();

            ui.menu_button("Aspect Ratio", |ui| {
                for mode in AspectRatioMode::ALL {
                    if ui
                        .selectable_label(slot.aspect_ratio == mode, mode.label())
                        .clicked()
                    {
                        context_action = Some(SlotContextAction::SetAspect(mode));
                        ui.close();
                    }
                }
            });

            ui.menu_button("Stream Profile", |ui| {
                for profile in [StreamProfile::Main, StreamProfile::Extra] {
                    if ui
                        .selectable_label(slot.stream == profile, profile.label())
                        .clicked()
                    {
                        context_action = Some(SlotContextAction::SetStream(profile));
                        ui.close();
                    }
                }
            });

            ui.menu_button("Channel", |ui| {
                for (ch, label) in &channel_titles {
                    if ui.selectable_label(slot.channel == *ch, label).clicked() {
                        context_action = Some(SlotContextAction::SetChannel(*ch));
                        ui.close();
                    }
                }
            });

            ui.separator();
            let max_label = if is_maximized {
                "Restore Preset Layout"
            } else {
                "Maximize Camera"
            };
            if ui.button(max_label).clicked() {
                context_action = Some(SlotContextAction::ToggleMaximize);
                ui.close();
            }
            if ui.button("Picture-in-Picture").clicked() {
                context_action = Some(SlotContextAction::EnterPip);
                ui.close();
            }
            if ui
                .add_enabled(
                    snapshot.has_frame,
                    egui::Button::new("Save Snapshot (.png)"),
                )
                .clicked()
            {
                context_action = Some(SlotContextAction::Snapshot(slot.channel));
                ui.close();
            }
            if ui.button("Reconnect Slot").clicked() {
                context_action = Some(SlotContextAction::Reconnect);
                ui.close();
            }
        });

        // Outer slot container (matte for letterboxing / pillarboxing)
        painter.rect_filled(slot_rect, 4.0, Color32::from_rgb(12, 14, 18));
        painter.rect_stroke(
            slot_rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(44, 50, 62)),
            StrokeKind::Inside,
        );

        // Inner video target respecting this slot's AspectRatioMode
        painter.rect_filled(video_rect, 2.0, Color32::from_rgb(20, 24, 31));

        // OpenGL libmpv render callback inside video_rect
        if !self.config.nvr.password.is_empty() {
            self.player
                .paint_slot(painter, slot_idx, video_rect, defer_resize);
        }

        // Subtle border around active video area
        let border_color = match snapshot.status {
            PlaybackStatus::Playing => Color32::from_rgb(64, 118, 92),
            PlaybackStatus::Connecting | PlaybackStatus::Retrying { .. } => {
                Color32::from_rgb(164, 134, 62)
            }
            PlaybackStatus::Failed(_) => Color32::from_rgb(168, 66, 66),
            PlaybackStatus::Idle => Color32::from_rgb(62, 74, 96),
        };
        painter.rect_stroke(
            video_rect,
            2.0,
            Stroke::new(1.0, border_color),
            StrokeKind::Inside,
        );

        // Status overlay when no video frame is rendered yet (or while switching channels)
        if !snapshot.has_frame {
            let primary_msg = if self.config.nvr.password.is_empty() {
                "Open 'NVR Settings' to enter your NVR password".to_owned()
            } else {
                match &snapshot.status {
                    PlaybackStatus::Idle => "Idle".to_owned(),
                    PlaybackStatus::Connecting => {
                        format!("Loading CH{} ({})…", slot.channel, slot.stream.label())
                    }
                    PlaybackStatus::Retrying {
                        attempt,
                        max_attempts,
                    } => {
                        format!(
                            "Reconnecting CH{} (attempt {attempt}/{max_attempts})…",
                            slot.channel
                        )
                    }
                    PlaybackStatus::Playing => "Waiting for keyframe…".to_owned(),
                    PlaybackStatus::Failed(err) => err.clone(),
                }
            };

            let rtsp_display =
                build_live_rtsp_url(&self.config.nvr, slot.channel, slot.stream, false)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| "Invalid RTSP URL".to_owned());

            painter.text(
                video_rect.center() - egui::vec2(0.0, 14.0),
                Align2::CENTER_CENTER,
                primary_msg,
                FontId::proportional(14.0),
                Color32::from_rgb(224, 232, 242),
            );
            painter.text(
                video_rect.center() + egui::vec2(0.0, 8.0),
                Align2::CENTER_CENTER,
                rtsp_display,
                FontId::monospace(11.0),
                Color32::from_rgb(138, 152, 174),
            );
        }

        // Draw the manual Retry button above the slot background when auto-retries are exhausted.
        let mut manual_retry_interacted = false;
        if is_failed && !self.config.nvr.password.is_empty() {
            let btn_rect = Rect::from_center_size(
                video_rect.center() + egui::vec2(0.0, 38.0),
                egui::vec2(104.0, 28.0),
            );
            let retry_resp = ui
                .put(btn_rect, egui::Button::new("Retry"))
                .on_hover_text("Restart connection attempts for this channel");
            if retry_resp.clicked() {
                manual_retry_interacted = true;
                self.player.reconnect_slot(slot_idx);
            } else if retry_resp.hovered() {
                manual_retry_interacted = true;
            }
        }

        if interaction.double_clicked() && !manual_retry_interacted {
            self.maximized_slot = if is_maximized { None } else { Some(slot_idx) };
        }
        if let Some(action) = context_action {
            self.apply_slot_context_action(ui.ctx(), slot_idx, action);
        }

        // Compact translucent badge in top-left corner (drawn above the OpenGL video)
        let status_dot_color = match snapshot.status {
            PlaybackStatus::Playing => Color32::from_rgb(72, 214, 128),
            PlaybackStatus::Connecting | PlaybackStatus::Retrying { .. } => {
                Color32::from_rgb(236, 192, 68)
            }
            PlaybackStatus::Failed(_) => Color32::from_rgb(232, 84, 84),
            PlaybackStatus::Idle => Color32::from_rgb(130, 140, 156),
        };
        let badge_text = format!(
            "{}  [{} · {}]",
            self.channel_label(slot.channel),
            slot.stream.label(),
            slot.aspect_ratio.label()
        );
        let badge_pos = video_rect.left_top() + egui::vec2(8.0, 8.0);
        let galley = painter.layout_no_wrap(
            badge_text,
            FontId::proportional(12.0),
            Color32::from_rgb(240, 244, 250),
        );
        let badge_rect = Rect::from_min_size(
            badge_pos,
            egui::vec2(galley.size().x + 24.0, galley.size().y + 8.0),
        );
        painter.rect_filled(badge_rect, 4.0, Color32::from_rgba_unmultiplied(10, 12, 16, 185));
        painter.circle_filled(
            egui::pos2(badge_rect.left() + 10.0, badge_rect.center().y),
            4.0,
            status_dot_color,
        );
        painter.galley(
            egui::pos2(badge_rect.left() + 18.0, badge_rect.top() + 4.0),
            galley,
            Color32::WHITE,
        );

        if is_maximized {
            let hint = "Maximized · Double-click or Esc to restore";
            let hint_galley = painter.layout_no_wrap(
                hint.to_owned(),
                FontId::proportional(12.0),
                Color32::from_rgb(235, 240, 248),
            );
            let hint_size = egui::vec2(hint_galley.size().x + 14.0, hint_galley.size().y + 8.0);
            let hint_rect = Rect::from_min_size(
                egui::pos2(video_rect.right() - hint_size.x - 8.0, video_rect.top() + 8.0),
                hint_size,
            );
            painter.rect_filled(hint_rect, 4.0, Color32::from_rgba_unmultiplied(10, 12, 16, 185));
            painter.galley(
                egui::pos2(hint_rect.left() + 7.0, hint_rect.top() + 4.0),
                hint_galley,
                Color32::WHITE,
            );
        }
    }

    fn draw_layout_divider(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        divider: LayoutDivider,
        divider_idx: usize,
    ) -> bool {
        let hit_rect = divider.rect.expand(2.0);
        let response = ui
            .interact(
                hit_rect,
                ui.scope_id().with(("layout_divider", divider_idx)),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text("Drag to resize · Double-click to reset");

        if response.hovered() || response.dragged() {
            let cursor = match divider.axis {
                DividerAxis::Vertical => CursorIcon::ResizeHorizontal,
                DividerAxis::Horizontal => CursorIcon::ResizeVertical,
            };
            ui.ctx().set_cursor_icon(cursor);
        }

        if response.double_clicked() {
            if let Some(preset) = self.config.active_preset_mut() {
                match divider.axis {
                    DividerAxis::Vertical => preset.split_x = None,
                    DividerAxis::Horizontal => preset.split_y = None,
                }
            }
        } else if response.dragged()
            && divider.span_size > 1.0
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let pos = match divider.axis {
                DividerAxis::Vertical => pointer.x,
                DividerAxis::Horizontal => pointer.y,
            };
            let ratio = clamp_split_ratio((pos - divider.span_min) / divider.span_size);
            if let Some(preset) = self.config.active_preset_mut() {
                match divider.axis {
                    DividerAxis::Vertical => preset.split_x = Some(ratio),
                    DividerAxis::Horizontal => preset.split_y = Some(ratio),
                }
            }
        }

        let handle_color = if response.dragged() {
            Color32::from_rgb(112, 168, 245)
        } else if response.hovered() {
            Color32::from_rgb(88, 126, 184)
        } else {
            Color32::from_rgb(48, 55, 68)
        };
        let handle_rect = match divider.axis {
            DividerAxis::Vertical => Rect::from_center_size(
                divider.rect.center(),
                egui::vec2(2.0, (divider.rect.height() * 0.25).clamp(24.0, 96.0)),
            ),
            DividerAxis::Horizontal => Rect::from_center_size(
                divider.rect.center(),
                egui::vec2((divider.rect.width() * 0.25).clamp(24.0, 96.0), 2.0),
            ),
        };
        painter.rect_filled(handle_rect, 2.0, handle_color);

        response.dragged()
    }

    fn draw_live_grid(&mut self, ui: &mut egui::Ui) {
        let Some(preset) = self.config.active_preset().cloned() else {
            ui.centered_and_justified(|ui| {
                ui.label("No preset selected.");
            });
            return;
        };

        if self.maximized_slot.is_some() && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.maximized_slot = None;
        }

        let available = ui.available_rect_before_wrap();
        let painter = ui.painter_at(available);

        if let Some(max_idx) = self.maximized_slot
            && let Some(slot) = preset.slots.get(max_idx)
        {
            self.draw_camera_slot(ui, &painter, max_idx, slot, available, true, false);
            return;
        }

        let splits = SplitRatios::for_layout(preset.layout, preset.split_x, preset.split_y);
        let computed = compute_layout(available, preset.layout, 8.0, splits);

        // Process dividers before slot interactions so grabbing a divider always wins cleanly.
        let mut dragging_divider = false;
        for (div_idx, divider) in computed.dividers.into_iter().enumerate() {
            if self.draw_layout_divider(ui, &painter, divider, div_idx) {
                dragging_divider = true;
            }
        }

        for (idx, slot_rect) in computed.slots.into_iter().enumerate() {
            if let Some(slot) = preset.slots.get(idx) {
                self.draw_camera_slot(
                    ui,
                    &painter,
                    idx,
                    slot,
                    slot_rect,
                    false,
                    dragging_divider,
                );
            }
        }
    }

    fn draw_new_preset_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.new_preset_dialog.take() else {
            return;
        };

        let mut open = true;
        let mut create_clicked = false;
        let mut cancel_clicked = false;

        let preset_names: Vec<String> = self
            .config
            .presets
            .iter()
            .map(|p| p.name.clone())
            .collect();
        if dialog.clone_source_idx >= preset_names.len() {
            dialog.clone_source_idx = 0;
        }

        egui::Window::new("New Preset")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                egui::Grid::new("new_preset_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Preset Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut dialog.name)
                                .hint_text("e.g. Front & Garage")
                                .desired_width(200.0),
                        );
                        ui.end_row();

                        ui.label("Create From:");
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut dialog.mode,
                                NewPresetMode::FromLayout,
                                "Layout Template",
                            );
                            ui.selectable_value(
                                &mut dialog.mode,
                                NewPresetMode::CloneExisting,
                                "Clone Preset",
                            );
                        });
                        ui.end_row();

                        match dialog.mode {
                            NewPresetMode::FromLayout => {
                                ui.label("Layout:");
                                egui::ComboBox::from_id_salt("new_preset_layout")
                                    .selected_text(dialog.layout.label())
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        for kind in LayoutKind::ALL {
                                            ui.selectable_value(
                                                &mut dialog.layout,
                                                kind,
                                                kind.label(),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label("Initial Aspect:");
                                egui::ComboBox::from_id_salt("new_preset_aspect")
                                    .selected_text(dialog.default_aspect.label())
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        for mode in AspectRatioMode::ALL {
                                            ui.selectable_value(
                                                &mut dialog.default_aspect,
                                                mode,
                                                mode.label(),
                                            );
                                        }
                                    });
                                ui.end_row();
                            }
                            NewPresetMode::CloneExisting => {
                                ui.label("Source Preset:");
                                let selected_label = preset_names
                                    .get(dialog.clone_source_idx)
                                    .cloned()
                                    .unwrap_or_default();
                                egui::ComboBox::from_id_salt("new_preset_clone_src")
                                    .selected_text(selected_label)
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        for (idx, name) in preset_names.iter().enumerate() {
                                            ui.selectable_value(
                                                &mut dialog.clone_source_idx,
                                                idx,
                                                name,
                                            );
                                        }
                                    });
                                ui.end_row();
                            }
                        }
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() {
                        create_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });

        if create_clicked {
            let new_preset = match dialog.mode {
                NewPresetMode::FromLayout => {
                    let name = if dialog.name.trim().is_empty() {
                        format!("Preset {}", self.config.presets.len() + 1)
                    } else {
                        dialog.name.trim().to_owned()
                    };
                    Preset::from_layout(
                        name,
                        dialog.layout,
                        dialog.default_aspect,
                        self.config.nvr.max_channels,
                    )
                }
                NewPresetMode::CloneExisting => {
                    let source = self
                        .config
                        .presets
                        .get(dialog.clone_source_idx)
                        .cloned()
                        .unwrap_or_else(|| {
                            Preset::from_layout(
                                "New Preset".to_owned(),
                                LayoutKind::ThreeFeatured,
                                AspectRatioMode::SixteenByNine,
                                self.config.nvr.max_channels,
                            )
                        });
                    let name = if dialog.name.trim().is_empty() {
                        format!("{} (Copy)", source.name)
                    } else {
                        dialog.name.trim().to_owned()
                    };
                    Preset { name, ..source }
                }
            };

            let created_name = new_preset.name.clone();
            self.config.presets.push(new_preset.clone());
            self.saved_config.presets.push(new_preset);
            let new_idx = self.config.presets.len() - 1;
            self.config.active_preset_index = new_idx;
            self.saved_config.active_preset_index = new_idx;
            self.maximized_slot = None;
            self.persist_saved_config(Some(format!("Created preset \"{created_name}\"")));
        } else if open && !cancel_clicked {
            self.new_preset_dialog = Some(dialog);
        }
    }

    fn draw_edit_preset_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.edit_preset_dialog.take() else {
            return;
        };

        let mut open = true;
        let mut save_clicked = false;
        let mut cancel_clicked = false;

        egui::Window::new("Edit Preset")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                egui::Grid::new("edit_preset_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Preset Name:");
                        ui.add(egui::TextEdit::singleline(&mut dialog.name).desired_width(200.0));
                        ui.end_row();

                        ui.label("Layout:");
                        egui::ComboBox::from_id_salt("edit_preset_layout")
                            .selected_text(dialog.layout.label())
                            .width(200.0)
                            .show_ui(ui, |ui| {
                                for kind in LayoutKind::ALL {
                                    ui.selectable_value(&mut dialog.layout, kind, kind.label());
                                }
                            });
                        ui.end_row();

                        ui.label("Set All Aspects:");
                        let aspect_label = match dialog.apply_aspect_all {
                            None => "Keep individual".to_owned(),
                            Some(mode) => mode.label().to_owned(),
                        };
                        egui::ComboBox::from_id_salt("edit_preset_aspect_all")
                            .selected_text(aspect_label)
                            .width(200.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut dialog.apply_aspect_all,
                                    None,
                                    "Keep individual",
                                );
                                for mode in AspectRatioMode::ALL {
                                    ui.selectable_value(
                                        &mut dialog.apply_aspect_all,
                                        Some(mode),
                                        mode.label(),
                                    );
                                }
                            });
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });

        if save_clicked {
            let idx = dialog.preset_index;
            let max_channels = self.config.nvr.max_channels;
            if let Some(preset) = self.config.presets.get_mut(idx) {
                let trimmed = dialog.name.trim();
                if !trimmed.is_empty() {
                    preset.name = trimmed.to_owned();
                }
                if preset.layout != dialog.layout {
                    preset.layout = dialog.layout;
                    preset.split_x = None;
                    preset.split_y = None;
                    preset.ensure_slot_count(max_channels, AspectRatioMode::SixteenByNine);
                    if self.config.active_preset_index == idx {
                        self.maximized_slot = None;
                    }
                }
                if let Some(mode) = dialog.apply_aspect_all {
                    preset.apply_aspect_to_all(mode);
                }

                let updated = preset.clone();
                if let Some(saved) = self.saved_config.presets.get_mut(idx) {
                    *saved = updated.clone();
                }
                self.persist_saved_config(Some(format!("Saved preset \"{}\"", updated.name)));
            }
        } else if open && !cancel_clicked {
            self.edit_preset_dialog = Some(dialog);
        }
    }

    fn draw_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }

        let mut open = self.show_settings;
        let mut trigger_test = false;
        let mut trigger_save = false;
        let mut trigger_keep_awake_save = false;

        egui::Window::new("NVR Connection Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                egui::Grid::new("nvr_settings_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Host / IP:");
                        ui.text_edit_singleline(&mut self.config.nvr.host);
                        ui.end_row();

                        ui.label("HTTP Port:");
                        ui.add(
                            egui::DragValue::new(&mut self.config.nvr.http_port).range(1..=65535),
                        );
                        ui.end_row();

                        ui.label("RTSP Port:");
                        ui.add(
                            egui::DragValue::new(&mut self.config.nvr.rtsp_port).range(1..=65535),
                        );
                        ui.end_row();

                        ui.label("Username:");
                        ui.text_edit_singleline(&mut self.config.nvr.username);
                        ui.end_row();

                        ui.label("Password:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.config.nvr.password)
                                .password(true),
                        );
                        ui.end_row();

                        ui.label("Max Channels:");
                        ui.add(
                            egui::DragValue::new(&mut self.config.nvr.max_channels).range(1..=16),
                        );
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Test HTTP CGI Connection").clicked() {
                        trigger_test = true;
                    }
                    if ui.button("Save & Connect").clicked() {
                        trigger_save = true;
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.label(RichText::new("Display & Power").strong());
                if ui
                    .checkbox(
                        &mut self.config.keep_screen_awake,
                        "Keep screen awake while watching live cameras",
                    )
                    .changed()
                {
                    trigger_keep_awake_save = true;
                }
                ui.label(
                    RichText::new(
                        "Prevents automatic screen sleep while live cameras are visible \
                         (including PiP). Restores system power settings when minimized or closed.",
                    )
                    .small()
                    .weak(),
                );

                if self.is_kde_wayland {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(RichText::new("KDE Plasma Wayland · PiP Above Fullscreen").strong());
                    ui.label(
                        RichText::new(
                            "Wayland blocks apps from self-pinning above fullscreen windows \
                             (such as Remmina). Install a KWin Window Rule to automatically keep \
                             OpenNVD PiP in the Overlay layer.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if self.kde_pip_rule_installed {
                            ui.label(
                                RichText::new("✓ KWin Overlay rule active")
                                    .color(Color32::from_rgb(92, 212, 132)),
                            );
                            if ui.button("Re-apply").clicked() {
                                self.install_kde_pip_rule();
                            }
                            if ui.button("Remove Rule").clicked() {
                                self.remove_kde_pip_rule();
                            }
                        } else if ui
                            .button("Install KDE PiP Always-on-Top Rule")
                            .on_hover_text(
                                "Writes OpenNVD PiP rules to ~/.config/kwinrulesrc and reloads KWin",
                            )
                            .clicked()
                        {
                            self.install_kde_pip_rule();
                        }
                    });
                }
            });

        self.show_settings = open;
        if trigger_test {
            self.start_nvr_probe(ctx.clone());
        }
        if trigger_keep_awake_save {
            self.save_keep_screen_awake();
        }
        if trigger_save {
            self.save_nvr_settings();
            if !self.config.nvr.password.is_empty() {
                self.start_nvr_probe(ctx.clone());
            }
            self.player.reconnect_all();
        }
    }
    fn draw_pip_view(&mut self, ui: &mut egui::Ui) {
        let Some(pip_snapshot) = self.pip.as_ref().map(|p| {
            (
                p.slot_idx,
                p.slot.clone(),
                p.always_on_top,
                p.borderless,
                p.target_size,
                p.initial_pos,
                p.entered_at,
                p.size_settled,
                p.kwin_positioned,
                p.active_resize,
                p.compositor_resize_dir,
                p.pending_aspect_snap,
                p.toast
                    .as_ref()
                    .filter(|(_, ts)| ts.elapsed() < PIP_TOAST_DURATION)
                    .map(|(msg, _)| msg.clone()),
            )
        }) else {
            return;
        };
        let (
            slot_idx,
            slot,
            always_on_top,
            borderless,
            target_size,
            initial_pos,
            entered_at,
            size_settled,
            kwin_positioned,
            mut active_resize,
            compositor_resize_dir,
            pending_aspect_snap,
            active_toast,
        ) = pip_snapshot;

        let mut exit_requested = false;
        let mut new_channel: Option<u8> = None;
        let mut new_stream: Option<StreamProfile> = None;
        let mut new_aspect: Option<AspectRatioMode> = None;
        let mut reset_default_size = false;
        let mut toggle_always_on_top = false;
        let mut toggle_borderless = false;
        let mut take_snapshot = false;
        let mut trigger_reconnect = false;
        let mut trigger_install_kde_rule = false;
        let mut trigger_remove_kde_rule = false;

        let max_channels = self.config.nvr.max_channels.max(1);
        let channel_titles: Vec<(u8, String)> = (1..=max_channels)
            .map(|ch| (ch, self.channel_label(ch)))
            .collect();
        let active_label = self.channel_label(slot.channel);
        let snapshot = self.player.slot_snapshot(slot_idx);
        let is_failed = matches!(snapshot.status, PlaybackStatus::Failed(_));
        let locked_aspect = pip_locked_aspect(slot.aspect_ratio, snapshot.source_aspect);

        let (vp_maximized, vp_outer_pos, vp_monitor_size) = ui.input(|i| {
            let vp = i.viewport();
            (
                vp.maximized.unwrap_or(false),
                vp.outer_rect.map(|r| r.min),
                vp.monitor_size,
            )
        });
        let max_pip_w = vp_monitor_size
            .map(|m| (m.x * 0.85).clamp(PIP_MIN_WIDTH, MAX_PIP_WIDTH))
            .unwrap_or(MAX_PIP_WIDTH);

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::BLACK))
            .show(ui, |ui| {
                let available = ui.available_rect_before_wrap();
                let current_size = available.size();

                // Wayland compositors (e.g. KWin) process `Maximized(false)` asynchronously and
                // drop `InnerSize` requests while the window is still in the maximized state.
                // Wait for unmaximize, then enforce the target PiP size until it takes effect.
                if !size_settled {
                    let close_to_target = (current_size.x - target_size.x).abs() <= 12.0
                        && (current_size.y - target_size.y).abs() <= 12.0;
                    if close_to_target || entered_at.elapsed() >= PIP_SIZE_SETTLE_TIMEOUT {
                        if let Some(pip) = self.pip.as_mut() {
                            pip.size_settled = true;
                            if close_to_target {
                                pip.last_size = current_size;
                            }
                        }
                        if self.is_kde_wayland && self.kde_pip_rule_installed && !kwin_positioned {
                            if let Some(pip) = self.pip.as_mut() {
                                pip.kwin_positioned = true;
                            }
                            if let Some(pos) = initial_pos
                                .or_else(|| Self::compute_bottom_left_pos(ui.ctx(), target_size))
                            {
                                apply_kwin_pip_position_and_reconfigure_async(
                                    pos.x.round() as i32,
                                    pos.y.round() as i32,
                                );
                            } else {
                                trigger_kwin_reconfigure_async();
                            }
                        }
                    } else if vp_maximized {
                        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(false));
                        ui.ctx()
                            .send_viewport_cmd(ViewportCommand::MinInnerSize(PIP_MIN_WINDOW_SIZE));
                        ui.ctx().request_repaint();
                    } else {
                        ui.ctx()
                            .send_viewport_cmd(ViewportCommand::MinInnerSize(PIP_MIN_WINDOW_SIZE));
                        ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(target_size));
                        if let Some(pos) = initial_pos {
                            ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                        }
                        ui.ctx().request_repaint();
                    }
                } else {
                    // Handle ongoing live aspect-locked custom resize drag.
                    if let Some(resize) = active_resize {
                        if ui.input(|i| i.pointer.primary_down()) {
                            ui.ctx().set_cursor_icon(resize_cursor_icon(resize.direction));
                            if let Some(local_ptr) = ui.input(|i| i.pointer.latest_pos()) {
                                let (new_size, new_pos) = compute_live_pip_resize(
                                    resize.direction,
                                    local_ptr,
                                    resize.start_pointer,
                                    vp_outer_pos,
                                    resize.start_outer_pos,
                                    resize.start_size,
                                    resize.aspect,
                                    PIP_MIN_WIDTH,
                                    max_pip_w,
                                );
                                if let Some(pos) = new_pos {
                                    ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                                }
                                ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(new_size));
                                if let Some(pip) = self.pip.as_mut() {
                                    pip.last_size = new_size;
                                    pip.user_resized = true;
                                    pip.compositor_resize_dir = None;
                                    pip.pending_aspect_snap = None;
                                }
                            }
                        } else {
                            active_resize = None;
                            if let Some(pip) = self.pip.as_mut() {
                                pip.active_resize = None;
                            }
                        }
                    } else if let Some(aspect) = locked_aspect {
                        // During compositor-driven resize on Wayland (North/West/NorthEast/etc.),
                        // KWin anchors the opposite edge/corner while dragging; snap cleanly to the
                        // exact aspect ratio (respecting the dragged axis) as soon as dragging settles.
                        let active_dir = compositor_resize_dir
                            .filter(|(_, ts)| ts.elapsed() < PIP_COMPOSITOR_RESIZE_IDLE)
                            .map(|(d, _)| d);
                        let prev_size = self
                            .pip
                            .as_ref()
                            .map(|p| p.last_size)
                            .unwrap_or(current_size);
                        let ideal = compute_compositor_locked_size(
                            current_size,
                            prev_size,
                            active_dir,
                            aspect,
                            PIP_MIN_WIDTH,
                            max_pip_w,
                        );
                        let off_ratio = (current_size.x - ideal.x).abs() > 3.0
                            || (current_size.y - ideal.y).abs() > 3.0;
                        if off_ratio {
                            let now = Instant::now();
                            match pending_aspect_snap {
                                Some((seen_size, since))
                                    if (seen_size.x - current_size.x).abs() < 1.0
                                        && (seen_size.y - current_size.y).abs() < 1.0 =>
                                {
                                    if now.duration_since(since) >= PIP_SNAP_DEBOUNCE {
                                        ui.ctx()
                                            .send_viewport_cmd(ViewportCommand::InnerSize(ideal));
                                        if let Some(pip) = self.pip.as_mut() {
                                            pip.last_size = ideal;
                                            pip.user_resized = true;
                                            pip.pending_aspect_snap = None;
                                            pip.compositor_resize_dir = None;
                                        }
                                    } else {
                                        ui.ctx().request_repaint_after(PIP_SNAP_DEBOUNCE);
                                    }
                                }
                                _ => {
                                    if let Some(pip) = self.pip.as_mut() {
                                        pip.pending_aspect_snap = Some((current_size, now));
                                        pip.user_resized = true;
                                        if let Some((dir, _)) = pip.compositor_resize_dir {
                                            pip.compositor_resize_dir = Some((dir, now));
                                        }
                                    }
                                    ui.ctx().request_repaint_after(PIP_SNAP_DEBOUNCE);
                                }
                            }
                        } else if let Some(pip) = self.pip.as_mut() {
                            pip.pending_aspect_snap = None;
                            if (current_size.x - pip.last_size.x).abs() > 2.0
                                || (current_size.y - pip.last_size.y).abs() > 2.0
                            {
                                pip.last_size = current_size;
                                pip.user_resized = true;
                                if let Some((dir, _)) = pip.compositor_resize_dir {
                                    pip.compositor_resize_dir = Some((dir, Instant::now()));
                                }
                            } else if pip
                                .compositor_resize_dir
                                .is_some_and(|(_, ts)| ts.elapsed() >= PIP_COMPOSITOR_RESIZE_IDLE)
                            {
                                pip.compositor_resize_dir = None;
                            }
                        }
                    } else if let Some(pip) = self.pip.as_mut()
                        && ((current_size.x - pip.last_size.x).abs() > 2.0
                            || (current_size.y - pip.last_size.y).abs() > 2.0)
                    {
                        pip.last_size = current_size;
                        pip.user_resized = true;
                    }
                }

                // Ctrl + Scroll (or trackpad pinch) resizes PiP cleanly locked to aspect ratio.
                // Read raw wheel/zoom events directly rather than smoothed `zoom_delta()` so one
                // mouse wheel notch triggers one crisp ~40px step instead of repeating across
                // ~10 animation smoothing frames.
                let wheel_delta_w: f32 = ui.input(|i| {
                    let mut total = 0.0_f32;
                    for event in &i.events {
                        match event {
                            egui::Event::MouseWheel {
                                unit,
                                delta,
                                modifiers,
                                ..
                            } if modifiers.ctrl || modifiers.command => {
                                let step = match unit {
                                    egui::MouseWheelUnit::Line => {
                                        delta.y.clamp(-1.0, 1.0) * 40.0
                                    }
                                    egui::MouseWheelUnit::Point => {
                                        (delta.y / 30.0).clamp(-1.5, 1.5) * 40.0
                                    }
                                    egui::MouseWheelUnit::Page => delta.y.signum() * 64.0,
                                };
                                total += step;
                            }
                            egui::Event::Zoom(factor) if (*factor - 1.0).abs() > 0.001 => {
                                total += current_size.x * (*factor - 1.0) * 0.5;
                            }
                            _ => {}
                        }
                    }
                    total
                });
                if size_settled && wheel_delta_w.abs() >= 1.0 && active_resize.is_none() {
                    let base_w = self
                        .pip
                        .as_ref()
                        .map(|p| p.last_size.x)
                        .unwrap_or(current_size.x);
                    let target_w = (base_w + wheel_delta_w).clamp(PIP_MIN_WIDTH, max_pip_w);
                    let r = locked_aspect.unwrap_or_else(|| {
                        (current_size.x / current_size.y.max(1.0)).clamp(0.5, 4.0)
                    });
                    let new_size = compute_aspect_locked_size(target_w, r, PIP_MIN_WIDTH, max_pip_w);
                    ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(new_size));
                    if let Some(pip) = self.pip.as_mut() {
                        pip.last_size = new_size;
                        pip.user_resized = true;
                        pip.compositor_resize_dir = None;
                        pip.pending_aspect_snap = None;
                    }
                }

                let painter = ui.painter_at(available);
                // When the window itself matches the locked aspect ratio (within ~3% rounding
                // tolerance), fill `available` edge-to-edge so there is never even a 1px black bar.
                let video_rect = if let Some(r) = locked_aspect {
                    let win_r = available.width() / available.height().max(1.0);
                    if (win_r - r).abs() <= 0.03 {
                        available
                    } else {
                        fit_aspect_ratio(available, slot.aspect_ratio, snapshot.source_aspect)
                    }
                } else {
                    available
                };

                painter.rect_filled(available, 0.0, Color32::BLACK);
                painter.rect_filled(video_rect, 0.0, Color32::from_rgb(16, 19, 25));

                if !self.config.nvr.password.is_empty() {
                    let defer_fbo = active_resize.is_some()
                        || compositor_resize_dir
                            .is_some_and(|(_, ts)| ts.elapsed() < PIP_COMPOSITOR_RESIZE_IDLE);
                    self.player
                        .paint_slot(&painter, slot_idx, video_rect, defer_fbo);
                }

                // Subtle hairline frame so borderless PiP remains visible over dark fullscreen apps.
                painter.rect_stroke(
                    available,
                    0.0,
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 134, 158, 120)),
                    StrokeKind::Inside,
                );

                let pointer_pos = ui.input(|i| i.pointer.hover_pos());
                let pointer_in_window =
                    pointer_pos.is_some_and(|pos| available.contains(pos));

                // Status message when frame is not yet ready.
                if !snapshot.has_frame {
                    let msg = if self.config.nvr.password.is_empty() {
                        "Set NVR password in Settings".to_owned()
                    } else {
                        match &snapshot.status {
                            PlaybackStatus::Idle => "Idle".to_owned(),
                            PlaybackStatus::Connecting => {
                                format!("Loading CH{}…", slot.channel)
                            }
                            PlaybackStatus::Retrying {
                                attempt,
                                max_attempts,
                            } => format!("Reconnecting ({attempt}/{max_attempts})…"),
                            PlaybackStatus::Playing => "Waiting for keyframe…".to_owned(),
                            PlaybackStatus::Failed(err) => err.clone(),
                        }
                    };
                    painter.text(
                        available.center() - egui::vec2(0.0, if is_failed { 14.0 } else { 0.0 }),
                        Align2::CENTER_CENTER,
                        msg,
                        FontId::proportional(13.0),
                        Color32::from_rgb(228, 234, 244),
                    );
                }

                let show_hud = (pointer_in_window || !snapshot.has_frame) && active_resize.is_none();

                // Track whether any interactive button (HUD buttons or Retry) is hovered/clicked
                // so dragging works seamlessly on BOTH the video AND the HUD title area.
                let mut button_interacted = false;

                if show_hud {
                    let status_dot = match snapshot.status {
                        PlaybackStatus::Playing => Color32::from_rgb(72, 214, 128),
                        PlaybackStatus::Connecting | PlaybackStatus::Retrying { .. } => {
                            Color32::from_rgb(236, 192, 68)
                        }
                        PlaybackStatus::Failed(_) => Color32::from_rgb(232, 84, 84),
                        PlaybackStatus::Idle => Color32::from_rgb(130, 140, 156),
                    };

                    egui::Area::new(egui::Id::unique("pip_hover_hud"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(available.min)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(10, 12, 16, 200))
                                .inner_margin(egui::Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_width((available.width() - 16.0).max(120.0));
                                    ui.horizontal(|ui| {
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(8.0, 8.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(
                                            dot_rect.center(),
                                            4.0,
                                            status_dot,
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&active_label)
                                                    .small()
                                                    .strong()
                                                    .color(Color32::from_rgb(240, 244, 250)),
                                            )
                                            .truncate(),
                                        );

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let exit_btn = ui
                                                    .small_button("Exit")
                                                    .on_hover_text("Restore main window (Esc / P)");
                                                if exit_btn.hovered()
                                                    || exit_btn.is_pointer_button_down_on()
                                                {
                                                    button_interacted = true;
                                                }
                                                if exit_btn.clicked() {
                                                    exit_requested = true;
                                                }

                                                let snap_btn = ui
                                                    .add_enabled(
                                                        snapshot.has_frame,
                                                        egui::Button::new("Snap").small(),
                                                    )
                                                    .on_hover_text("Save PNG snapshot");
                                                if snap_btn.hovered()
                                                    || snap_btn.is_pointer_button_down_on()
                                                {
                                                    button_interacted = true;
                                                }
                                                if snap_btn.clicked() {
                                                    take_snapshot = true;
                                                }

                                                let stream_btn = ui
                                                    .small_button(slot.stream.label())
                                                    .on_hover_text("Toggle Main / Extra stream");
                                                if stream_btn.hovered()
                                                    || stream_btn.is_pointer_button_down_on()
                                                {
                                                    button_interacted = true;
                                                }
                                                if stream_btn.clicked() {
                                                    new_stream = Some(match slot.stream {
                                                        StreamProfile::Main => StreamProfile::Extra,
                                                        StreamProfile::Extra => StreamProfile::Main,
                                                    });
                                                }

                                                if max_channels > 1 {
                                                    let next_btn = ui
                                                        .small_button("▶")
                                                        .on_hover_text("Next camera channel");
                                                    if next_btn.hovered()
                                                        || next_btn.is_pointer_button_down_on()
                                                    {
                                                        button_interacted = true;
                                                    }
                                                    if next_btn.clicked() {
                                                        let next = if slot.channel >= max_channels {
                                                            1
                                                        } else {
                                                            slot.channel + 1
                                                        };
                                                        new_channel = Some(next);
                                                    }

                                                    let prev_btn = ui
                                                        .small_button("◀")
                                                        .on_hover_text("Previous camera channel");
                                                    if prev_btn.hovered()
                                                        || prev_btn.is_pointer_button_down_on()
                                                    {
                                                        button_interacted = true;
                                                    }
                                                    if prev_btn.clicked() {
                                                        let prev = if slot.channel <= 1 {
                                                            max_channels
                                                        } else {
                                                            slot.channel - 1
                                                        };
                                                        new_channel = Some(prev);
                                                    }
                                                }

                                                if self.is_kde_wayland
                                                    && !self.kde_pip_rule_installed
                                                {
                                                    let kde_btn = ui
                                                        .small_button("KDE Top")
                                                        .on_hover_text(
                                                            "Install KDE Plasma KWin Overlay rule \
                                                             so PiP stays above fullscreen apps \
                                                             (e.g. Remmina)",
                                                        );
                                                    if kde_btn.hovered()
                                                        || kde_btn.is_pointer_button_down_on()
                                                    {
                                                        button_interacted = true;
                                                    }
                                                    if kde_btn.clicked() {
                                                        trigger_install_kde_rule = true;
                                                    }
                                                }
                                            },
                                        );
                                    });
                                });
                        });
                }

                if is_failed && !self.config.nvr.password.is_empty() {
                    let btn_rect = Rect::from_center_size(
                        available.center() + egui::vec2(0.0, 22.0),
                        egui::vec2(96.0, 26.0),
                    );
                    let resp = ui.put(btn_rect, egui::Button::new("Retry"));
                    if resp.clicked() {
                        trigger_reconnect = true;
                        button_interacted = true;
                    } else if resp.hovered() || resp.is_pointer_button_down_on() {
                        button_interacted = true;
                    }
                }

                // Visible bottom-center toast for PiP actions (e.g. Snapshot or KDE rule status).
                if let Some(toast_msg) = &active_toast {
                    let toast_galley = painter.layout_no_wrap(
                        toast_msg.clone(),
                        FontId::proportional(11.5),
                        Color32::from_rgb(240, 246, 252),
                    );
                    let toast_size =
                        egui::vec2(toast_galley.size().x + 16.0, toast_galley.size().y + 8.0);
                    let toast_rect = Rect::from_center_size(
                        egui::pos2(
                            available.center().x,
                            available.bottom() - toast_size.y * 0.5 - 8.0,
                        ),
                        toast_size,
                    );
                    painter.rect_filled(
                        toast_rect,
                        4.0,
                        Color32::from_rgba_unmultiplied(12, 16, 22, 220),
                    );
                    painter.galley(
                        toast_rect.min + egui::vec2(8.0, 4.0),
                        toast_galley,
                        Color32::WHITE,
                    );
                }

                // Background interaction for context menu.
                let bg_response = ui.interact(
                    available,
                    ui.scope_id().with("pip_video_surface"),
                    egui::Sense::click(),
                );

                bg_response.context_menu(|ui| {
                    ui.label(RichText::new(&active_label).strong());
                    ui.separator();

                    ui.menu_button("Channel", |ui| {
                        for (ch, label) in &channel_titles {
                            if ui.selectable_label(slot.channel == *ch, label).clicked() {
                                new_channel = Some(*ch);
                                ui.close();
                            }
                        }
                    });

                    ui.menu_button("Stream Profile", |ui| {
                        for profile in [StreamProfile::Main, StreamProfile::Extra] {
                            if ui
                                .selectable_label(slot.stream == profile, profile.label())
                                .clicked()
                            {
                                new_stream = Some(profile);
                                ui.close();
                            }
                        }
                    });

                    ui.menu_button("Aspect Ratio", |ui| {
                        for mode in AspectRatioMode::ALL {
                            if ui
                                .selectable_label(slot.aspect_ratio == mode, mode.label())
                                .clicked()
                            {
                                new_aspect = Some(mode);
                                ui.close();
                            }
                        }
                    });

                    ui.separator();
                    if ui
                        .add_enabled(
                            snapshot.has_frame,
                            egui::Button::new("Save Snapshot (.png)"),
                        )
                        .clicked()
                    {
                        take_snapshot = true;
                        ui.close();
                    }
                    if ui.button("Reconnect Camera").clicked() {
                        trigger_reconnect = true;
                        ui.close();
                    }
                    if ui.button("Reset Default Size (640×360)").clicked() {
                        reset_default_size = true;
                        ui.close();
                    }

                    ui.separator();
                    let top_label = if always_on_top {
                        "✓ Always on Top"
                    } else {
                        "Always on Top"
                    };
                    if ui.button(top_label).clicked() {
                        toggle_always_on_top = true;
                        ui.close();
                    }
                    let border_label = if borderless {
                        "Show Window Titlebar"
                    } else {
                        "Hide Window Titlebar"
                    };
                    if ui.button(border_label).clicked() {
                        toggle_borderless = true;
                        ui.close();
                    }

                    if self.is_kde_wayland {
                        ui.separator();
                        if self.kde_pip_rule_installed {
                            if ui.button("✓ KDE Above-Fullscreen Rule (Re-apply)").clicked() {
                                trigger_install_kde_rule = true;
                                ui.close();
                            }
                            if ui.button("Remove KDE PiP Rule").clicked() {
                                trigger_remove_kde_rule = true;
                                ui.close();
                            }
                        } else if ui.button("Enable KDE Above-Fullscreen Rule").clicked() {
                            trigger_install_kde_rule = true;
                            ui.close();
                        }
                    }

                    ui.separator();
                    if ui.button("Exit Picture-in-Picture (Esc)").clicked() {
                        exit_requested = true;
                        ui.close();
                    }
                });

                // Aspect-locked edge resize & instant compositor move on `primary_pressed()`.
                let menu_open = egui::Popup::is_any_open(ui.ctx());
                if !button_interacted && !menu_open && active_resize.is_none() {
                    let resize_dir = if borderless {
                        pointer_pos.and_then(|pos| {
                            detect_pip_resize_direction(available, pos, PIP_RESIZE_MARGIN)
                        })
                    } else {
                        None
                    };

                    if let Some(dir) = resize_dir {
                        ui.ctx().set_cursor_icon(resize_cursor_icon(dir));
                        if ui.input(|i| i.pointer.primary_pressed()) {
                            // Use custom live-locked resize whenever the top-left corner can stay
                            // fixed (East/South/SouthEast) or OuterPosition is available (Windows/X11).
                            // On Wayland, North/West/NorthEast/NorthWest/SouthWest delegate to KWin's
                            // BeginResize so the opposite side stays anchored, then snap cleanly to
                            // the locked aspect ratio once dragging settles.
                            let can_anchor_live = locked_aspect.is_some()
                                && (matches!(
                                    dir,
                                    ResizeDirection::East
                                        | ResizeDirection::South
                                        | ResizeDirection::SouthEast
                                ) || vp_outer_pos.is_some());
                            if can_anchor_live
                                && let Some(aspect) = locked_aspect
                                && let Some(start_pointer) = pointer_pos
                            {
                                if let Some(pip) = self.pip.as_mut() {
                                    pip.active_resize = Some(PipActiveResize {
                                        direction: dir,
                                        aspect,
                                        start_size: current_size,
                                        start_pointer,
                                        start_outer_pos: vp_outer_pos,
                                    });
                                }
                            } else {
                                if let Some(pip) = self.pip.as_mut() {
                                    pip.compositor_resize_dir = Some((dir, Instant::now()));
                                }
                                ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(dir));
                            }
                        }
                    } else if pointer_in_window && ui.input(|i| i.pointer.primary_pressed()) {
                        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }
            });

        if let Some(ch) = new_channel
            && let Some(pip) = self.pip.as_mut()
        {
            pip.slot.channel = ch;
            self.update_pip_title(ui.ctx());
        }
        if let Some(stream) = new_stream
            && let Some(pip) = self.pip.as_mut()
        {
            pip.slot.stream = stream;
        }
        if let Some(aspect_mode) = new_aspect {
            let current_w = self
                .pip
                .as_ref()
                .map(|p| p.last_size.x)
                .unwrap_or(DEFAULT_PIP_PHYSICAL_WIDTH);
            if let Some(pip) = self.pip.as_mut() {
                pip.slot.aspect_ratio = aspect_mode;
                if let Some(r) = pip_locked_aspect(aspect_mode, snapshot.source_aspect) {
                    let locked = compute_aspect_locked_size(current_w, r, PIP_MIN_WIDTH, max_pip_w);
                    pip.target_size = locked;
                    pip.last_size = locked;
                    pip.compositor_resize_dir = None;
                    pip.pending_aspect_snap = None;
                    ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(locked));
                }
            }
        }
        if reset_default_size {
            self.clear_saved_pip_size();
            let default_size = Self::default_pip_size(ui.ctx(), locked_aspect);
            if let Some(pip) = self.pip.as_mut() {
                pip.target_size = default_size;
                pip.last_size = default_size;
                pip.user_resized = false;
                pip.compositor_resize_dir = None;
                pip.pending_aspect_snap = None;
            }
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::InnerSize(default_size));
            self.set_pip_toast(format!(
                "Reset size to {}×{}",
                default_size.x.round() as i32,
                default_size.y.round() as i32
            ));
        }
        if toggle_always_on_top && let Some(pip) = self.pip.as_mut() {
            pip.always_on_top = !pip.always_on_top;
            let level = if pip.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            };
            ui.ctx().send_viewport_cmd(ViewportCommand::WindowLevel(level));
        }
        if toggle_borderless && let Some(pip) = self.pip.as_mut() {
            pip.borderless = !pip.borderless;
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::Decorations(!pip.borderless));
        }
        if take_snapshot {
            let ch = self.pip.as_ref().map(|p| p.slot.channel).unwrap_or(slot.channel);
            self.take_live_snapshot(slot_idx, ch);
        }
        if trigger_reconnect {
            self.player.reconnect_slot(slot_idx);
        }
        if trigger_install_kde_rule {
            self.install_kde_pip_rule();
        }
        if trigger_remove_kde_rule {
            self.remove_kde_pip_rule();
        }
        if exit_requested {
            self.exit_pip(ui.ctx());
        }
    }
}

fn pip_locked_aspect(mode: AspectRatioMode, source_aspect: Option<f32>) -> Option<f32> {
    match mode {
        AspectRatioMode::SixteenByNine => Some(16.0 / 9.0),
        AspectRatioMode::FourByThree => Some(4.0 / 3.0),
        AspectRatioMode::Original => {
            let native = source_aspect
                .filter(|a| a.is_finite() && *a > 0.2 && *a < 6.0)
                .unwrap_or(16.0 / 9.0);
            Some(native)
        }
        AspectRatioMode::Fill => None,
    }
}

fn compute_aspect_locked_size(
    desired_width: f32,
    aspect: f32,
    min_width: f32,
    max_width: f32,
) -> egui::Vec2 {
    let ratio = if aspect.is_finite() && aspect > 0.2 {
        aspect
    } else {
        16.0 / 9.0
    };
    let effective_min_w = min_width.max(PIP_MIN_HEIGHT * ratio);
    let effective_max_w = max_width.max(effective_min_w);
    let w = desired_width.clamp(effective_min_w, effective_max_w).round();
    let h = (w / ratio).round().max(PIP_MIN_HEIGHT);
    egui::vec2(w, h)
}

fn compute_compositor_locked_size(
    current_size: egui::Vec2,
    prev_size: egui::Vec2,
    dir: Option<ResizeDirection>,
    aspect: f32,
    min_width: f32,
    max_width: f32,
) -> egui::Vec2 {
    let desired_w = match dir {
        Some(ResizeDirection::North | ResizeDirection::South) => current_size.y * aspect,
        Some(ResizeDirection::East | ResizeDirection::West) => current_size.x,
        Some(
            ResizeDirection::NorthEast
            | ResizeDirection::NorthWest
            | ResizeDirection::SouthEast
            | ResizeDirection::SouthWest,
        ) => 0.5 * (current_size.x + current_size.y * aspect),
        None => {
            let dx = (current_size.x - prev_size.x).abs();
            let dy = (current_size.y - prev_size.y).abs();
            if dy > dx * 1.15 {
                current_size.y * aspect
            } else {
                current_size.x
            }
        }
    };
    compute_aspect_locked_size(desired_w, aspect, min_width, max_width)
}

#[allow(clippy::too_many_arguments)]
fn compute_live_pip_resize(
    dir: ResizeDirection,
    pointer_local: egui::Pos2,
    start_pointer: egui::Pos2,
    cur_outer_pos: Option<egui::Pos2>,
    start_outer_pos: Option<egui::Pos2>,
    start_size: egui::Vec2,
    aspect: f32,
    min_width: f32,
    max_width: f32,
) -> (egui::Vec2, Option<egui::Pos2>) {
    match dir {
        ResizeDirection::East => {
            let size = compute_aspect_locked_size(pointer_local.x, aspect, min_width, max_width);
            (size, None)
        }
        ResizeDirection::South => {
            let size =
                compute_aspect_locked_size(pointer_local.y * aspect, aspect, min_width, max_width);
            (size, None)
        }
        ResizeDirection::SouthEast => {
            let projected_w = 0.5 * (pointer_local.x + pointer_local.y * aspect);
            let size = compute_aspect_locked_size(projected_w, aspect, min_width, max_width);
            (size, None)
        }
        ResizeDirection::West
        | ResizeDirection::North
        | ResizeDirection::NorthWest
        | ResizeDirection::NorthEast
        | ResizeDirection::SouthWest => {
            if let (Some(cur_pos), Some(start_pos)) = (cur_outer_pos, start_outer_pos) {
                let global = egui::pos2(cur_pos.x + pointer_local.x, cur_pos.y + pointer_local.y);
                let anchor_right = start_pos.x + start_size.x;
                let anchor_bottom = start_pos.y + start_size.y;

                let desired_w = match dir {
                    ResizeDirection::West => anchor_right - global.x,
                    ResizeDirection::North => (anchor_bottom - global.y) * aspect,
                    ResizeDirection::NorthWest => {
                        0.5 * ((anchor_right - global.x) + (anchor_bottom - global.y) * aspect)
                    }
                    ResizeDirection::NorthEast => {
                        0.5 * ((global.x - start_pos.x) + (anchor_bottom - global.y) * aspect)
                    }
                    ResizeDirection::SouthWest => {
                        0.5 * ((anchor_right - global.x) + (global.y - start_pos.y) * aspect)
                    }
                    _ => start_size.x,
                };
                let size = compute_aspect_locked_size(desired_w, aspect, min_width, max_width);
                let new_x = match dir {
                    ResizeDirection::West
                    | ResizeDirection::NorthWest
                    | ResizeDirection::SouthWest => (anchor_right - size.x).round(),
                    _ => start_pos.x.round(),
                };
                let new_y = match dir {
                    ResizeDirection::North
                    | ResizeDirection::NorthWest
                    | ResizeDirection::NorthEast => (anchor_bottom - size.y).round(),
                    _ => start_pos.y.round(),
                };
                return (size, Some(egui::pos2(new_x, new_y)));
            }

            // Wayland fallback (OuterPosition is unsupported by xdg-shell): keep live aspect-locked
            // resizing with zero black bars using pointer delta from the drag origin.
            let dx = pointer_local.x - start_pointer.x;
            let dy = pointer_local.y - start_pointer.y;
            let desired_w = match dir {
                ResizeDirection::West => start_size.x - dx,
                ResizeDirection::North => (start_size.y - dy) * aspect,
                ResizeDirection::NorthEast => {
                    0.5 * ((start_size.x + dx) + (start_size.y - dy) * aspect)
                }
                ResizeDirection::NorthWest => {
                    0.5 * ((start_size.x - dx) + (start_size.y - dy) * aspect)
                }
                ResizeDirection::SouthWest => {
                    0.5 * ((start_size.x - dx) + (start_size.y + dy) * aspect)
                }
                _ => start_size.x,
            };
            let size = compute_aspect_locked_size(desired_w, aspect, min_width, max_width);
            (size, None)
        }
    }
}

fn detect_pip_resize_direction(
    rect: Rect,
    pos: egui::Pos2,
    margin: f32,
) -> Option<ResizeDirection> {
    if !rect.contains(pos) {
        return None;
    }
    let left = pos.x - rect.left() <= margin;
    let right = rect.right() - pos.x <= margin;
    let top = pos.y - rect.top() <= margin;
    let bottom = rect.bottom() - pos.y <= margin;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        _ => None,
    }
}

const fn resize_cursor_icon(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    }
}

impl eframe::App for OpenNvdApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_nvr_probe();
        self.player.set_all_standby(true);
        self.playback_player.set_render_suspended(true);

        let hidden_since = *self.window_hidden_since.get_or_insert_with(Instant::now);
        let explicitly_minimized = ctx.input(|i| i.viewport().minimized == Some(true));

        if !self.config.keep_screen_awake
            || explicitly_minimized
            || hidden_since.elapsed() >= SCREEN_AWAKE_HIDDEN_GRACE
        {
            self.screen_awake.set_active(false);
        } else if self.screen_awake.is_active() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Keep PiP camera running if the compositor transiently reports occluded; for the normal
        // window, enter lightweight standby immediately and disconnect streams after 60s hidden.
        if self.view_mode == ViewMode::Live
            && self.pip.is_none()
            && !self.config.nvr.password.is_empty()
        {
            if !self.background_streams_paused
                && hidden_since.elapsed() >= BACKGROUND_DISCONNECT_DELAY
            {
                info!("Window hidden for 60s; pausing live RTSP streams to save resources");
                self.player.sync_slots(&[]);
                self.background_streams_paused = true;
            } else if !self.background_streams_paused {
                self.player.poll();
                ctx.request_repaint_after(Duration::from_secs(2));
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.window_hidden_since = None;
        self.playback_player.set_render_suspended(false);
        if self.background_streams_paused {
            self.background_streams_paused = false;
            self.status_message = "Resumed live streams".to_owned();
        }

        if let Some(fs) = ui.input(|i| i.viewport().fullscreen) {
            self.is_fullscreen = fs;
        }

        if self.pip.is_none() {
            self.poll_pending_window_restore(ui.ctx());
            let is_maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
            if self.pending_window_restore.is_none() && !is_maximized && !self.is_fullscreen {
                let sz = ui.ctx().content_rect().size();
                if sz.x >= NORMAL_MIN_WINDOW_SIZE.x - 1.0 && sz.y >= NORMAL_MIN_WINDOW_SIZE.y - 1.0
                {
                    self.last_normal_window_size = sz;
                }
            }
        }

        let wants_kb = ui.ctx().egui_wants_keyboard_input();

        if self.pip.is_some() {
            if !wants_kb
                && (ui.input(|i| i.key_pressed(Key::Escape))
                    || ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::P)))
            {
                self.exit_pip(ui.ctx());
            }
        } else {
            if ui.input(|i| {
                i.modifiers.matches_logically(Modifiers::COMMAND) && i.key_pressed(Key::B)
            }) {
                self.sidebar_visible = !self.sidebar_visible;
            }
            if ui.input(|i| i.key_pressed(Key::F11)) {
                self.set_fullscreen(ui.ctx(), !self.is_fullscreen);
            } else if self.is_fullscreen
                && self.maximized_slot.is_none()
                && !wants_kb
                && ui.input(|i| i.key_pressed(Key::Escape))
            {
                self.set_fullscreen(ui.ctx(), false);
            } else if self.view_mode == ViewMode::Live
                && !wants_kb
                && ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::P))
            {
                let target = self.maximized_slot.unwrap_or(0);
                self.enter_pip(ui.ctx(), target);
            }
        }

        self.poll_nvr_probe();
        if self.view_mode == ViewMode::Live {
            self.sync_live_streams();
            self.player.poll();
        } else {
            self.recordings
                .ensure_loaded(&self.config.nvr, ui.ctx().clone());
            self.recordings
                .poll(&self.config.nvr, &mut self.playback_player);
        }

        // Keep polling at a gentle cadence while live streams or playback are active.
        if !self.config.nvr.password.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }

        let keep_awake = self.config.keep_screen_awake
            && !ui.input(|i| i.viewport().minimized == Some(true))
            && self.has_active_live_cameras();
        self.screen_awake.set_active(keep_awake);

        if self.pip.is_some() {
            self.draw_pip_view(ui);
            return;
        }

        self.draw_top_bar(ui);
        self.draw_sidebar(ui);

        egui::CentralPanel::default().show(ui, |ui| match self.view_mode {
            ViewMode::Live => self.draw_live_grid(ui),
            ViewMode::Playback => self.recordings.draw_central(
                ui,
                &self.config.nvr,
                &self.channels,
                &mut self.playback_player,
            ),
        });

        self.draw_new_preset_dialog(ui.ctx());
        self.draw_edit_preset_dialog(ui.ctx());
        self.draw_settings_window(ui.ctx());
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        self.screen_awake.shutdown();
        if let Some(pip) = self.pip.take()
            && pip.size_settled
            && pip.user_resized
        {
            self.persist_pip_size(pip.last_size);
        }
        self.player.shutdown(gl);
        self.playback_player.shutdown(gl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_pip_resize_direction_identifies_corners_edges_and_interior() {
        let rect = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(480.0, 270.0));
        assert_eq!(
            detect_pip_resize_direction(rect, egui::pos2(2.0, 2.0), 8.0),
            Some(ResizeDirection::NorthWest)
        );
        assert_eq!(
            detect_pip_resize_direction(rect, egui::pos2(478.0, 268.0), 8.0),
            Some(ResizeDirection::SouthEast)
        );
        assert_eq!(
            detect_pip_resize_direction(rect, egui::pos2(240.0, 3.0), 8.0),
            Some(ResizeDirection::North)
        );
        assert_eq!(
            detect_pip_resize_direction(rect, egui::pos2(476.0, 135.0), 8.0),
            Some(ResizeDirection::East)
        );
        assert_eq!(
            detect_pip_resize_direction(rect, egui::pos2(240.0, 135.0), 8.0),
            None
        );
    }

    #[test]
    fn compute_aspect_locked_size_enforces_ratio_and_bounds() {
        let s = compute_aspect_locked_size(640.0, 16.0 / 9.0, 240.0, 1280.0);
        assert_eq!(s, egui::vec2(640.0, 360.0));

        let tiny = compute_aspect_locked_size(100.0, 16.0 / 9.0, 240.0, 1280.0);
        assert_eq!(tiny, egui::vec2(240.0, 135.0));

        let four_three = compute_aspect_locked_size(400.0, 4.0 / 3.0, 240.0, 1280.0);
        assert_eq!(four_three, egui::vec2(400.0, 300.0));
    }

    #[test]
    fn compute_live_pip_resize_locks_all_edges_on_wayland_and_anchors_on_x11_windows() {
        let (east_size, east_pos) = compute_live_pip_resize(
            ResizeDirection::East,
            egui::pos2(512.0, 100.0),
            egui::pos2(638.0, 100.0),
            None,
            None,
            egui::vec2(640.0, 360.0),
            16.0 / 9.0,
            240.0,
            1280.0,
        );
        assert_eq!(east_size, egui::vec2(512.0, 288.0));
        assert_eq!(east_pos, None);

        // Wayland (outer_pos = None) pulling NorthEast up-right grows strictly in 16:9
        let (wl_ne_size, wl_ne_pos) = compute_live_pip_resize(
            ResizeDirection::NorthEast,
            egui::pos2(720.0, -43.0),
            egui::pos2(640.0, 2.0),
            None,
            None,
            egui::vec2(640.0, 360.0),
            16.0 / 9.0,
            240.0,
            1280.0,
        );
        assert_eq!(wl_ne_size, egui::vec2(720.0, 405.0));
        assert_eq!(wl_ne_pos, None);

        // Anchoring bottom-left when dragging NorthEast on X11/Windows
        let start_pos = egui::pos2(16.0, 704.0);
        let start_size = egui::vec2(640.0, 360.0);
        let (ne_size, ne_pos) = compute_live_pip_resize(
            ResizeDirection::NorthEast,
            egui::pos2(800.0, -90.0),
            egui::pos2(640.0, 0.0),
            Some(start_pos),
            Some(start_pos),
            start_size,
            16.0 / 9.0,
            240.0,
            1280.0,
        );
        assert_eq!(ne_size, egui::vec2(800.0, 450.0));
        let pos = ne_pos.expect("anchored outer pos");
        assert_eq!(pos.x, 16.0);
        assert!((pos.y + ne_size.y - (start_pos.y + start_size.y)).abs() <= 1.0);
    }

    #[test]
    fn compute_compositor_locked_size_respects_edge_axis() {
        let prev = egui::vec2(640.0, 360.0);
        // Pulling North edge upward drives width from the new height
        let north = compute_compositor_locked_size(
            egui::vec2(640.0, 450.0),
            prev,
            Some(ResizeDirection::North),
            16.0 / 9.0,
            240.0,
            1280.0,
        );
        assert_eq!(north, egui::vec2(800.0, 450.0));

        // Pulling West edge outward drives height from the new width
        let west = compute_compositor_locked_size(
            egui::vec2(800.0, 360.0),
            prev,
            Some(ResizeDirection::West),
            16.0 / 9.0,
            240.0,
            1280.0,
        );
        assert_eq!(west, egui::vec2(800.0, 450.0));
    }
}
