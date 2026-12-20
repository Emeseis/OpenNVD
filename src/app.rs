use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, FontId, Key, Rect, RichText, Stroke, StrokeKind};
use eframe::glow;
use tracing::{error, info};

use crate::config::AppConfig;
use crate::config::preset::{AspectRatioMode, LayoutKind, Preset, SlotAssignment, StreamProfile};
use crate::nvr::{ChannelInfo, SystemInfo, build_live_rtsp_url, client::NvrClient};
use crate::player::{self, PlaybackStatus, PlayerManager, StreamRequest};
use crate::ui::layout::{compute_slot_rects, fit_aspect_ratio};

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

pub struct OpenNvdApp {
    config: AppConfig,
    view_mode: ViewMode,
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

        let mut app = Self {
            config,
            view_mode: ViewMode::Live,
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

    fn save_config(&mut self) {
        match self.config.save() {
            Ok(path) => {
                info!(?path, "Saved configuration");
                self.status_message = format!("Saved config to {}", path.display());
            }
            Err(err) => {
                error!(%err, "Failed to save configuration");
                self.status_message = format!("Save failed: {err}");
            }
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
                preset.slots.push(SlotAssignment {
                    channel: next_ch,
                    stream: StreamProfile::Extra,
                });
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
                    if ui.button("Save Config").clicked() {
                        self.save_config();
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
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(250.0)
            .min_size(210.0)
            .show(ui, |ui| {
                ui.heading("Presets");
                ui.add_space(4.0);

                let previous_preset = self.config.active_preset_index;
                let mut selected = previous_preset;

                for (idx, preset) in self.config.presets.iter().enumerate() {
                    let subtitle = format!(
                        "{} · {}",
                        preset.layout.label(),
                        preset.aspect_ratio.label()
                    );
                    let is_selected = idx == selected;
                    let response = ui.selectable_label(
                        is_selected,
                        format!("{}\n{}", preset.name, subtitle),
                    );
                    if response.clicked() {
                        selected = idx;
                    }
                }

                if selected != previous_preset {
                    self.config.active_preset_index = selected;
                    self.maximized_slot = None;
                    self.ensure_active_preset_slots();
                }

                ui.add_space(6.0);
                if let Some(preset) = self.config.active_preset_mut() {
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.text_edit_singleline(&mut preset.name);
                    });
                }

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
                        self.save_config();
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
                        self.save_config();
                    }
                });

                ui.separator();
                ui.heading("Slots");
                ui.add_space(4.0);

                let max_channels = self.config.nvr.max_channels.max(1);
                if let Some(preset) = self.config.active_preset_mut() {
                    for (slot_idx, slot) in preset.slots.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("#{}", slot_idx + 1));
                            egui::ComboBox::from_id_salt(("slot_ch", slot_idx))
                                .width(72.0)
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
                                .width(68.0)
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
                    RichText::new("Tip: double-click any camera to maximize (Esc to restore).")
                        .small()
                        .weak(),
                );
            });
    }

    fn draw_camera_slot(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        slot_idx: usize,
        slot: &SlotAssignment,
        aspect_mode: AspectRatioMode,
        slot_rect: Rect,
        is_maximized: bool,
    ) {
        let interaction = ui.interact(
            slot_rect,
            ui.scope_id().with(("camera_slot", slot_idx)),
            egui::Sense::click(),
        );
        if interaction.double_clicked() {
            self.maximized_slot = if is_maximized { None } else { Some(slot_idx) };
        }

        let snapshot = self.player.slot_snapshot(slot_idx);

        // Outer slot container (matte for letterboxing / pillarboxing)
        painter.rect_filled(slot_rect, 4.0, Color32::from_rgb(12, 14, 18));
        painter.rect_stroke(
            slot_rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(44, 50, 62)),
            StrokeKind::Inside,
        );

        // Inner video target respecting the preset's AspectRatioMode
        let video_rect = fit_aspect_ratio(slot_rect, aspect_mode, snapshot.source_aspect);
        painter.rect_filled(video_rect, 2.0, Color32::from_rgb(20, 24, 31));

        // OpenGL libmpv render callback inside video_rect
        if !self.config.nvr.password.is_empty() {
            self.player.paint_slot(painter, slot_idx, video_rect);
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

        // Status overlay when no video frame is rendered yet
        if !snapshot.has_frame {
            let primary_msg = if self.config.nvr.password.is_empty() {
                "Open 'NVR Settings' to enter your NVR password".to_owned()
            } else {
                match &snapshot.status {
                    PlaybackStatus::Idle => "Idle".to_owned(),
                    PlaybackStatus::Connecting => {
                        format!("Connecting to CH{} ({})…", slot.channel, slot.stream.label())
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
        let badge_text = format!(
            "{}  [{} · {}]",
            self.channel_label(slot.channel),
            slot.stream.label(),
            aspect_mode.label()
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
            );
            return;
        }

        let slot_rects = compute_slot_rects(available, preset.layout, 8.0);
        for (idx, slot_rect) in slot_rects.into_iter().enumerate() {
            if let Some(slot) = preset.slots.get(idx) {
                self.draw_camera_slot(
                    ui,
                    &painter,
                    idx,
                    slot,
                    preset.aspect_ratio,
                    slot_rect,
                    false,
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
