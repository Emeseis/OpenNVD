use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Modifiers, Rect, RichText, Stroke, StrokeKind,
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
use crate::ui::playback::RecordingsState;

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
    Snapshot(u8),
    Reconnect,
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
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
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
        self.persist_saved_config(Some("Saved NVR settings".to_owned()));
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

    fn apply_slot_context_action(&mut self, slot_idx: usize, action: SlotContextAction) {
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
            SlotContextAction::Snapshot(channel) => {
                match prepare_snapshot_path(channel, "live")
                    .and_then(|path| self.player.take_snapshot(slot_idx, &path).map(|()| path))
                {
                    Ok(path) => {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("snapshot.png");
                        info!(path = %path.display(), "Saved live camera snapshot");
                        self.status_message = format!("Snapshot saved: {name}");
                    }
                    Err(err) => {
                        error!(%err, "Live snapshot failed");
                        self.status_message = format!("Snapshot failed: {err}");
                    }
                }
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
            self.apply_slot_context_action(slot_idx, action);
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
            });

        self.show_settings = open;
        if trigger_test {
            self.start_nvr_probe(ctx.clone());
        }
        if trigger_save {
            self.save_nvr_settings();
            if !self.config.nvr.password.is_empty() {
                self.start_nvr_probe(ctx.clone());
            }
            self.player.reconnect_all();
        }
    }
}

impl eframe::App for OpenNvdApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(fs) = ui.input(|i| i.viewport().fullscreen) {
            self.is_fullscreen = fs;
        }
        if ui.input(|i| i.modifiers.matches_logically(Modifiers::COMMAND) && i.key_pressed(Key::B)) {
            self.sidebar_visible = !self.sidebar_visible;
        }
        if ui.input(|i| i.key_pressed(Key::F11)) {
            self.set_fullscreen(ui.ctx(), !self.is_fullscreen);
        } else if self.is_fullscreen
            && self.maximized_slot.is_none()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_pressed(Key::Escape))
        {
            self.set_fullscreen(ui.ctx(), false);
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
        self.player.shutdown(gl);
        self.playback_player.shutdown(gl);
    }
}
