use eframe::egui::{self, Align2, Color32, FontId, RichText, Stroke, StrokeKind};
use tracing::{error, info};

use crate::config::AppConfig;
use crate::config::preset::{AspectRatioMode, LayoutKind, Preset, SlotAssignment, StreamProfile};
use crate::nvr::{ChannelInfo, SystemInfo, build_live_rtsp_url, client::NvrClient};
use crate::player;
use crate::ui::layout::{compute_slot_rects, fit_aspect_ratio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Live,
    Playback,
}

pub struct OpenNvdApp {
    config: AppConfig,
    view_mode: ViewMode,
    channels: Vec<ChannelInfo>,
    system_info: Option<SystemInfo>,
    status_message: String,
    show_settings: bool,
    new_preset_name: String,
}

impl OpenNvdApp {
    pub fn new(_cc: &eframe::CreationContext<'_>, config: AppConfig) -> Self {
        let channels = (1..=config.nvr.max_channels)
            .map(|channel| ChannelInfo {
                channel,
                name: format!("Camera {channel}"),
            })
            .collect();

        let mpv_status = if player::mpv_enabled() {
            match player::probe_mpv_version() {
                Ok(version) => format!("libmpv ready ({version})"),
                Err(err) => format!("libmpv error: {err}"),
            }
        } else {
            "libmpv disabled (UI preview)".to_owned()
        };

        Self {
            config,
            view_mode: ViewMode::Live,
            channels,
            system_info: None,
            status_message: format!("Ready ({mpv_status})"),
            show_settings: false,
            new_preset_name: String::new(),
        }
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

    fn test_nvr_connection(&mut self) {
        match NvrClient::new(self.config.nvr.clone()) {
            Ok(client) => match client.get_system_info() {
                Ok(info) => {
                    let model = info.display_model();
                    self.system_info = Some(info);
                    if let Ok(titles) = client.get_channel_titles() {
                        self.channels = titles;
                    }
                    self.status_message = format!("Connected to {model} ({})", self.config.nvr.host);
                }
                Err(err) => {
                    self.status_message = format!("NVR error: {err}");
                }
            },
            Err(err) => {
                self.status_message = format!("HTTP client error: {err}");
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
        }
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
                                if ui.selectable_value(&mut preset.layout, kind, kind.label()).changed() {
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
                        self.ensure_active_preset_slots();
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("NVR Settings").clicked() {
                        self.show_settings = true;
                    }
                    if ui.button("Save Config").clicked() {
                        self.save_config();
                    }
                    ui.label(RichText::new(&self.status_message).small().weak());
                });
            });
        });
    }

    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(240.0)
            .min_size(200.0)
            .show(ui, |ui| {
                ui.heading("Presets");
                ui.add_space(4.0);

                let mut selected = self.config.active_preset_index;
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
                self.config.active_preset_index = selected;

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.new_preset_name);
                    if ui.button("Clone").clicked() {
                        if let Some(current) = self.config.active_preset().cloned() {
                            let name = if self.new_preset_name.trim().is_empty() {
                                format!("{} (Copy)", current.name)
                            } else {
                                self.new_preset_name.trim().to_owned()
                            };
                            self.config.presets.push(Preset { name, ..current });
                            self.config.active_preset_index = self.config.presets.len() - 1;
                            self.new_preset_name.clear();
                            self.save_config();
                        }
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
                                        ui.selectable_value(&mut slot.channel, ch, format!("CH {ch}"));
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
            });
    }

    fn draw_live_grid(&self, ui: &mut egui::Ui) {
        let Some(preset) = self.config.active_preset() else {
            ui.centered_and_justified(|ui| {
                ui.label("No preset selected.");
            });
            return;
        };

        let available = ui.available_rect_before_wrap();
        let (_response, painter) = ui.allocate_painter(available.size(), egui::Sense::hover());

        let slot_rects = compute_slot_rects(available, preset.layout, 8.0);
        for (idx, slot_rect) in slot_rects.into_iter().enumerate() {
            // Outer slot container (letterbox/pillarbox matte)
            painter.rect_filled(slot_rect, 4.0, Color32::from_rgb(16, 18, 22));
            painter.rect_stroke(
                slot_rect,
                4.0,
                Stroke::new(1.0, Color32::from_rgb(48, 54, 66)),
                StrokeKind::Inside,
            );

            // Inner video target respecting the preset's AspectRatioMode
            let video_rect = fit_aspect_ratio(slot_rect, preset.aspect_ratio, Some(16.0 / 9.0));
            painter.rect_filled(video_rect, 2.0, Color32::from_rgb(28, 33, 42));
            painter.rect_stroke(
                video_rect,
                2.0,
                Stroke::new(1.0, Color32::from_rgb(76, 118, 178)),
                StrokeKind::Inside,
            );

            if let Some(slot) = preset.slots.get(idx) {
                let title = format!(
                    "{}  [{} · {}]",
                    self.channel_label(slot.channel),
                    slot.stream.label(),
                    preset.aspect_ratio.label()
                );
                let rtsp_display = build_live_rtsp_url(&self.config.nvr, slot.channel, slot.stream, false)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| "Invalid RTSP URL".to_owned());

                painter.text(
                    video_rect.center() - egui::vec2(0.0, 10.0),
                    Align2::CENTER_CENTER,
                    title,
                    FontId::proportional(15.0),
                    Color32::from_rgb(230, 236, 244),
                );
                painter.text(
                    video_rect.center() + egui::vec2(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    rtsp_display,
                    FontId::monospace(11.0),
                    Color32::from_rgb(142, 156, 176),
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
                        ui.add(egui::DragValue::new(&mut self.config.nvr.http_port).range(1..=65535));
                        ui.end_row();

                        ui.label("RTSP Port:");
                        ui.add(egui::DragValue::new(&mut self.config.nvr.rtsp_port).range(1..=65535));
                        ui.end_row();

                        ui.label("Username:");
                        ui.text_edit_singleline(&mut self.config.nvr.username);
                        ui.end_row();

                        ui.label("Password:");
                        ui.add(egui::TextEdit::singleline(&mut self.config.nvr.password).password(true));
                        ui.end_row();

                        ui.label("Max Channels:");
                        ui.add(egui::DragValue::new(&mut self.config.nvr.max_channels).range(1..=16));
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Test HTTP CGI Connection").clicked() {
                        trigger_test = true;
                    }
                    if ui.button("Save").clicked() {
                        trigger_save = true;
                    }
                });
            });

        self.show_settings = open;
        if trigger_test {
            self.test_nvr_connection();
        }
        if trigger_save {
            self.save_config();
        }
    }
}

impl eframe::App for OpenNvdApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_top_bar(ui);
        self.draw_sidebar(ui);

        egui::CentralPanel::default().show(ui, |ui| match self.view_mode {
            ViewMode::Live => self.draw_live_grid(ui),
            ViewMode::Playback => self.draw_playback_placeholder(ui),
        });

        self.draw_settings_window(ui.ctx());
    }
}
