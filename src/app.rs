use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Key, Modifiers, Rect, RichText, Stroke, StrokeKind};
use eframe::glow;
use tracing::{error, info};

use crate::config::AppConfig;
use crate::config::preset::{AspectRatioMode, LayoutKind, Preset, SlotAssignment, StreamProfile};
use crate::nvr::{ChannelInfo, SystemInfo, build_live_rtsp_url, client::NvrClient};
use crate::player::{self, PlaybackStatus, PlayerManager, StreamRequest};
use crate::ui::layout::{
    DividerAxis, LayoutDivider, SplitRatios, clamp_split_ratio, compute_layout, fit_aspect_ratio,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Live,
    Playback,
}

enum NvrProbeOutcome {
    Connected {
        info: SystemInfo,
        channels: Option<Vec<ChannelInfo>>,
    },
    Failed(String),
}

enum SlotContextAction {
    SetAspect(Option<AspectRatioMode>),
    SetStream(StreamProfile),
    SetChannel(u8),
    ToggleMaximize,
    Reconnect,
}

pub struct OpenNvdApp {
    config: AppConfig,
    saved_config: AppConfig,
    view_mode: ViewMode,
    sidebar_visible: bool,
    channels: Vec<ChannelInfo>,
    system_info: Option<SystemInfo>,
    status_message: String,
    show_settings: bool,
    new_preset_name: String,
    maximized_slot: Option<usize>,
    player: PlayerManager,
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
        let saved_config = config.clone();

        let mut app = Self {
            config,
            saved_config,
            view_mode: ViewMode::Live,
            sidebar_visible: true,
            channels,
            system_info: None,
            status_message: mpv_status,
            show_settings: false,
            new_preset_name: String::new(),
            maximized_slot: None,
            player,
            probe_rx: None,
        };

        if !app.config.nvr.password.is_empty() {
            app.start_nvr_probe(cc.egui_ctx.clone());
        }

        app
    }

    fn channel_label(&self, channel: u8) -> String {
        self.channels
            .iter()
            .find(|c| c.channel == channel)
            .map(|c| format!("CH{channel} · {}", c.name))
            .unwrap_or_else(|| format!("CH{channel}"))
    }

    fn presets_dirty(&self) -> bool {
        self.config.presets != self.saved_config.presets
            || self.config.active_preset_index != self.saved_config.active_preset_index
    }

    fn active_preset_dirty(&self) -> bool {
        self.config.active_preset() != self.saved_config.presets.get(self.config.active_preset_index)
    }

    fn save_config(&mut self) {
        match self.config.save() {
            Ok(path) => {
                info!(?path, "Saved configuration");
                self.saved_config = self.config.clone();
                self.status_message = format!("Saved config to {}", path.display());
            }
            Err(err) => {
                error!(%err, "Failed to save configuration");
                self.status_message = format!("Save failed: {err}");
            }
        }
    }

    fn undo_preset_changes(&mut self) {
        self.config.presets = self.saved_config.presets.clone();
        self.config.active_preset_index = self
            .saved_config
            .active_preset_index
            .min(self.config.presets.len().saturating_sub(1));
        self.maximized_slot = None;
        self.ensure_active_preset_slots();
        self.status_message = "Reverted unsaved preset changes".to_owned();
    }

    fn move_preset(&mut self, index: usize, delta: isize) {
        let target = index as isize + delta;
        if target < 0 || (target as usize) >= self.config.presets.len() {
            return;
        }
        let target = target as usize;
        self.config.presets.swap(index, target);
        if self.config.active_preset_index == index {
            self.config.active_preset_index = target;
        } else if self.config.active_preset_index == target {
            self.config.active_preset_index = index;
        }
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
                        NvrProbeOutcome::Connected { info, channels }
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
            Ok(NvrProbeOutcome::Connected { info, channels }) => {
                let model = info.display_model();
                self.system_info = Some(info);
                if let Some(titles) = channels {
                    self.channels = titles;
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
            let needed = preset.layout.slot_count();
            while preset.slots.len() < needed {
                let next_ch = ((preset.slots.len() as u8) % max_channels) + 1;
                preset
                    .slots
                    .push(SlotAssignment::new(next_ch, StreamProfile::Extra));
            }
            preset.slots.truncate(needed);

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

                ui.selectable_value(&mut self.view_mode, ViewMode::Live, "Live View");
                ui.selectable_value(&mut self.view_mode, ViewMode::Playback, "Recordings");

                ui.separator();

                if let Some(preset) = self.config.active_preset_mut() {
                    let mut layout_changed = false;
                    egui::ComboBox::from_id_salt("layout_selector")
                        .selected_text(preset.layout.label())
                        .show_ui(ui, |ui| {
                            for kind in LayoutKind::ALL {
                                if ui
                                    .selectable_value(&mut preset.layout, kind, kind.label())
                                    .changed()
                                {
                                    layout_changed = true;
                                }
                            }
                        });

                    egui::ComboBox::from_id_salt("aspect_selector")
                        .selected_text(format!("Aspect: {}", preset.aspect_ratio.label()))
                        .show_ui(ui, |ui| {
                            for mode in AspectRatioMode::ALL {
                                ui.selectable_value(&mut preset.aspect_ratio, mode, mode.label());
                            }
                        });

                    if layout_changed {
                        preset.split_x = None;
                        preset.split_y = None;
                        self.maximized_slot = None;
                        self.ensure_active_preset_slots();
                    }
                }

                if self.maximized_slot.is_some() && ui.button("Exit Full Slot").clicked() {
                    self.maximized_slot = None;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("NVR Settings").clicked() {
                        self.show_settings = true;
                    }
                    if ui.button("Reconnect").clicked() {
                        self.player.reconnect_all();
                        if !self.config.nvr.password.is_empty() {
                            self.start_nvr_probe(ui.ctx().clone());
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
            .default_size(260.0)
            .min_size(220.0)
            .show(ui, |ui| {
                let presets_dirty = self.presets_dirty();

                ui.horizontal(|ui| {
                    ui.heading("Presets");
                    if presets_dirty {
                        ui.label(RichText::new("• unsaved").small().color(Color32::from_rgb(236, 192, 68)));
                    }
                });
                ui.add_space(4.0);

                let previous_preset = self.config.active_preset_index;
                let mut selected = previous_preset;
                let mut move_op: Option<(usize, isize)> = None;
                let preset_count = self.config.presets.len();

                for (idx, preset) in self.config.presets.iter().enumerate() {
                    let is_selected = idx == selected;
                    let is_modified = self.saved_config.presets.get(idx) != Some(preset);
                    let dirty_mark = if is_modified { " *" } else { "" };
                    let subtitle = format!(
                        "{} · {}",
                        preset.layout.label(),
                        preset.aspect_ratio.label()
                    );

                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(idx + 1 < preset_count, egui::Button::new("↓").small())
                                .on_hover_text("Move preset down")
                                .clicked()
                            {
                                move_op = Some((idx, 1));
                            }
                            if ui
                                .add_enabled(idx > 0, egui::Button::new("↑").small())
                                .on_hover_text("Move preset up")
                                .clicked()
                            {
                                move_op = Some((idx, -1));
                            }

                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let response = ui.selectable_label(
                                        is_selected,
                                        format!("{}{}\n{}", preset.name, dirty_mark, subtitle),
                                    );
                                    if response.clicked() {
                                        selected = idx;
                                    }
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
                    self.move_preset(idx, delta);
                }

                ui.add_space(6.0);
                if let Some(preset) = self.config.active_preset_mut() {
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.text_edit_singleline(&mut preset.name);
                    });
                }

                // Explicit Save / Undo controls for preset edits
                ui.horizontal(|ui| {
                    let save_label = if self.active_preset_dirty() || presets_dirty {
                        "Save *"
                    } else {
                        "Save"
                    };
                    if ui
                        .add_enabled(presets_dirty, egui::Button::new(save_label))
                        .on_hover_text("Save presets and layout changes to config.toml")
                        .clicked()
                    {
                        self.save_config();
                    }
                    if ui
                        .add_enabled(presets_dirty, egui::Button::new("Undo"))
                        .on_hover_text("Revert unsaved preset changes")
                        .clicked()
                    {
                        self.undo_preset_changes();
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_preset_name)
                            .hint_text("New preset name")
                            .desired_width(120.0),
                    );
                    if ui.button("Clone").clicked()
                        && let Some(current) = self.config.active_preset().cloned()
                    {
                        let name = if self.new_preset_name.trim().is_empty() {
                            format!("{} (Copy)", current.name)
                        } else {
                            self.new_preset_name.trim().to_owned()
                        };
                        self.config.presets.push(Preset { name, ..current });
                        self.config.active_preset_index = self.config.presets.len() - 1;
                        self.maximized_slot = None;
                        self.new_preset_name.clear();
                    }

                    let can_delete = self.config.presets.len() > 1;
                    if ui
                        .add_enabled(can_delete, egui::Button::new("Delete"))
                        .clicked()
                    {
                        self.config.presets.remove(self.config.active_preset_index);
                        if self.config.active_preset_index >= self.config.presets.len() {
                            self.config.active_preset_index = self.config.presets.len() - 1;
                        }
                        self.maximized_slot = None;
                    }
                });

                ui.separator();
                ui.heading("Slots");
                ui.add_space(4.0);

                let max_channels = self.config.nvr.max_channels.max(1);
                if let Some(preset) = self.config.active_preset_mut() {
                    let preset_aspect = preset.aspect_ratio;
                    for (slot_idx, slot) in preset.slots.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("#{}", slot_idx + 1));
                            egui::ComboBox::from_id_salt(("slot_ch", slot_idx))
                                .width(68.0)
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
                                .width(62.0)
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
                            let aspect_text = match slot.aspect_ratio {
                                Some(m) => format!("{}*", m.label()),
                                None => preset_aspect.label().to_owned(),
                            };
                            egui::ComboBox::from_id_salt(("slot_aspect", slot_idx))
                                .width(64.0)
                                .selected_text(aspect_text)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut slot.aspect_ratio,
                                        None,
                                        format!("Preset ({})", preset_aspect.label()),
                                    );
                                    for mode in AspectRatioMode::ALL {
                                        ui.selectable_value(
                                            &mut slot.aspect_ratio,
                                            Some(mode),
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
                    RichText::new("Tip: right-click a camera for per-slot options, double-click to maximize.")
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
        preset_aspect: AspectRatioMode,
        slot_rect: Rect,
        is_maximized: bool,
        defer_resize: bool,
    ) {
        let interaction = ui.interact(
            slot_rect,
            ui.scope_id().with(("camera_slot", slot_idx)),
            egui::Sense::click(),
        );
        if interaction.double_clicked() {
            self.maximized_slot = if is_maximized { None } else { Some(slot_idx) };
        }

        let mut context_action: Option<SlotContextAction> = None;
        let max_channels = self.config.nvr.max_channels.max(1);
        let channel_titles: Vec<(u8, String)> = (1..=max_channels)
            .map(|ch| (ch, self.channel_label(ch)))
            .collect();

        interaction.context_menu(|ui| {
            ui.label(RichText::new(self.channel_label(slot.channel)).strong());
            ui.separator();

            ui.menu_button("Aspect Ratio", |ui| {
                let default_label = format!("Preset Default ({})", preset_aspect.label());
                if ui
                    .selectable_label(slot.aspect_ratio.is_none(), default_label)
                    .clicked()
                {
                    context_action = Some(SlotContextAction::SetAspect(None));
                    ui.close();
                }
                ui.separator();
                for mode in AspectRatioMode::ALL {
                    if ui
                        .selectable_label(slot.aspect_ratio == Some(mode), mode.label())
                        .clicked()
                    {
                        context_action = Some(SlotContextAction::SetAspect(Some(mode)));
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
                    if ui
                        .selectable_label(slot.channel == *ch, label)
                        .clicked()
                    {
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
            if ui.button("Reconnect Slot").clicked() {
                context_action = Some(SlotContextAction::Reconnect);
                ui.close();
            }
        });

        if let Some(action) = context_action {
            self.apply_slot_context_action(slot_idx, action);
        }

        let effective_aspect = slot.effective_aspect_ratio(preset_aspect);
        let snapshot = self.player.slot_snapshot(slot_idx);

        // Outer slot container (matte for letterboxing / pillarboxing)
        painter.rect_filled(slot_rect, 4.0, Color32::from_rgb(12, 14, 18));
        painter.rect_stroke(
            slot_rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(44, 50, 62)),
            StrokeKind::Inside,
        );

        // Inner video target respecting the slot's effective AspectRatioMode
        let video_rect = fit_aspect_ratio(slot_rect, effective_aspect, snapshot.source_aspect);
        painter.rect_filled(video_rect, 2.0, Color32::from_rgb(20, 24, 31));

        // OpenGL libmpv render callback inside video_rect
        if !self.config.nvr.password.is_empty() {
            self.player
                .paint_slot(painter, slot_idx, video_rect, defer_resize);
        }

        // Subtle border around active video area
        let border_color = match snapshot.status {
            PlaybackStatus::Playing => Color32::from_rgb(64, 118, 92),
            PlaybackStatus::Connecting => Color32::from_rgb(164, 134, 62),
            PlaybackStatus::Error(_) => Color32::from_rgb(168, 66, 66),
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
                    PlaybackStatus::Playing => "Waiting for keyframe…".to_owned(),
                    PlaybackStatus::Error(err) => err.clone(),
                }
            };

            let rtsp_display =
                build_live_rtsp_url(&self.config.nvr, slot.channel, slot.stream, false)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| "Invalid RTSP URL".to_owned());

            painter.text(
                video_rect.center() - egui::vec2(0.0, 10.0),
                Align2::CENTER_CENTER,
                primary_msg,
                FontId::proportional(14.0),
                Color32::from_rgb(224, 232, 242),
            );
            painter.text(
                video_rect.center() + egui::vec2(0.0, 12.0),
                Align2::CENTER_CENTER,
                rtsp_display,
                FontId::monospace(11.0),
                Color32::from_rgb(138, 152, 174),
            );
        }

        // Compact translucent badge in top-left corner (drawn above the OpenGL video)
        let status_dot_color = match snapshot.status {
            PlaybackStatus::Playing => Color32::from_rgb(72, 214, 128),
            PlaybackStatus::Connecting => Color32::from_rgb(236, 192, 68),
            PlaybackStatus::Error(_) => Color32::from_rgb(232, 84, 84),
            PlaybackStatus::Idle => Color32::from_rgb(130, 140, 156),
        };
        let aspect_suffix = if slot.aspect_ratio.is_some() {
            format!("{}*", effective_aspect.label())
        } else {
            effective_aspect.label().to_owned()
        };
        let badge_text = format!(
            "{}  [{} · {}]",
            self.channel_label(slot.channel),
            slot.stream.label(),
            aspect_suffix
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

        // Draw a subtle centered handle pill inside the gap; highlight on hover/drag.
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
            self.draw_camera_slot(
                ui,
                &painter,
                max_idx,
                slot,
                preset.aspect_ratio,
                available,
                true,
                false,
            );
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
                    preset.aspect_ratio,
                    slot_rect,
                    false,
                    dragging_divider,
                );
            }
        }
    }

    fn draw_playback_placeholder(&self, ui: &mut egui::Ui) {
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.heading("HDD Recordings & Playback (Phase 2)");
                ui.add_space(8.0);
                ui.label(
                    "Will query recordings via Intelbras/Dahua HTTP CGI (mediaFileFind.cgi) \
                     and play back over RTSP with calendar and timeline controls.",
                );
            });
        });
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
            .resizable(false)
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
            self.save_config();
            if !self.config.nvr.password.is_empty() {
                self.start_nvr_probe(ctx.clone());
            }
            self.player.reconnect_all();
        }
    }
}

impl eframe::App for OpenNvdApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if ui.input(|i| i.modifiers.matches_logically(Modifiers::COMMAND) && i.key_pressed(Key::B)) {
            self.sidebar_visible = !self.sidebar_visible;
        }

        self.poll_nvr_probe();
        self.sync_live_streams();
        self.player.poll();

        // Keep polling at a gentle cadence while connecting or retrying streams.
        if self.view_mode == ViewMode::Live && !self.config.nvr.password.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }

        self.draw_top_bar(ui);
        self.draw_sidebar(ui);

        egui::CentralPanel::default().show(ui, |ui| match self.view_mode {
            ViewMode::Live => self.draw_live_grid(ui),
            ViewMode::Playback => self.draw_playback_placeholder(ui),
        });

        self.draw_settings_window(ui.ctx());
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        self.player.shutdown(gl);
    }
}
