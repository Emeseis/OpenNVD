use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{
    self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};

use crate::config::NvrConfig;
use crate::config::preset::AspectRatioMode;
use crate::nvr::client::NvrClient;
use crate::nvr::datetime::{
    SimpleDate, SimpleDateTime, days_in_month, format_clock_hms, format_duration_hms,
};
use crate::nvr::export::{
    ExportResult, export_recording_clip, open_folder_in_file_manager, prepare_snapshot_path,
};
use crate::nvr::{
    ChannelInfo, RecordingKind, RecordingSegment, build_playback_rtsp_url, build_rpc_loadfile_url,
};
use crate::player::{PlaybackPlayer, PlaybackStatus};
use crate::ui::layout::fit_aspect_ratio;

const SPEEDS: [f64; 5] = [0.5, 1.0, 2.0, 4.0, 8.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingFilter {
    All,
    Motion,
    Continuous,
}

impl RecordingFilter {
    const ALL: [Self; 3] = [Self::All, Self::Motion, Self::Continuous];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Motion => "Motion",
            Self::Continuous => "Continuous",
        }
    }

    fn matches(self, seg: &RecordingSegment) -> bool {
        match self {
            Self::All => true,
            Self::Motion => seg.kind == RecordingKind::Motion,
            Self::Continuous => seg.kind == RecordingKind::Continuous,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineZoom {
    Hours24,
    Hours6,
    Hours2,
    Minutes30,
}

impl TimelineZoom {
    const ALL: [Self; 4] = [Self::Hours24, Self::Hours6, Self::Hours2, Self::Minutes30];

    const fn label(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Hours6 => "6h",
            Self::Hours2 => "2h",
            Self::Minutes30 => "30m",
        }
    }

    const fn window_secs(self) -> f32 {
        match self {
            Self::Hours24 => 86_400.0,
            Self::Hours6 => 21_600.0,
            Self::Hours2 => 7_200.0,
            Self::Minutes30 => 1_800.0,
        }
    }

    const fn major_tick_secs(self) -> u32 {
        match self {
            Self::Hours24 => 7_200,   // every 2h
            Self::Hours6 => 1_800,    // every 30m
            Self::Hours2 => 600,      // every 10m
            Self::Minutes30 => 300,   // every 5m
        }
    }
}

enum RecordingSearchOutcome {
    Loaded {
        channel: u8,
        date: SimpleDate,
        segments: Vec<RecordingSegment>,
        rpc2_session: Option<String>,
    },
    Failed {
        channel: u8,
        date: SimpleDate,
        error: String,
    },
}

enum RecordingExportOutcome {
    Done {
        result: ExportResult,
        rpc2_session: String,
    },
    Failed(String),
}

enum ExportBanner {
    Success(ExportResult),
    SnapshotSaved(std::path::PathBuf),
    Error(String),
}

/// Complete UI & query state for the Phase 2 HDD Recordings & Playback view.
pub struct RecordingsState {
    pub selected_channel: u8,
    pub selected_date: SimpleDate,
    nvr_today: SimpleDate,
    calendar_month: SimpleDate,
    filter: RecordingFilter,
    segments: Vec<RecordingSegment>,
    loading: bool,
    error: Option<String>,
    last_loaded: Option<(u8, SimpleDate)>,
    active_segment_idx: Option<usize>,
    active_clip_start_sec: u32,
    active_clip_base_offset: f64,
    active_clip_total_duration: f64,
    active_is_http: bool,
    aspect_ratio: AspectRatioMode,
    selected_speed: f64,
    dragging_seek_pos: Option<f64>,
    auto_next: bool,
    timeline_zoom: TimelineZoom,
    timeline_window_start: f32,
    rpc2_session: Option<String>,
    search_rx: Option<Receiver<RecordingSearchOutcome>>,
    exporting: bool,
    export_rx: Option<Receiver<RecordingExportOutcome>>,
    export_banner: Option<ExportBanner>,
}

impl RecordingsState {
    pub fn new() -> Self {
        let today = SimpleDate::approx_today_utc();
        Self {
            selected_channel: 1,
            selected_date: today,
            nvr_today: today,
            calendar_month: SimpleDate::new(today.year, today.month, 1).unwrap_or(today),
            filter: RecordingFilter::All,
            segments: Vec::new(),
            loading: false,
            error: None,
            last_loaded: None,
            active_segment_idx: None,
            active_clip_start_sec: 0,
            active_clip_base_offset: 0.0,
            active_clip_total_duration: 0.0,
            active_is_http: false,
            aspect_ratio: AspectRatioMode::SixteenByNine,
            selected_speed: 1.0,
            dragging_seek_pos: None,
            auto_next: true,
            timeline_zoom: TimelineZoom::Hours24,
            timeline_window_start: 0.0,
            rpc2_session: None,
            search_rx: None,
            exporting: false,
            export_rx: None,
            export_banner: None,
        }
    }

    /// Updates "today" once the NVR's own clock has been retrieved via `getCurrentTime`.
    pub fn set_nvr_today(&mut self, date: SimpleDate) {
        let should_snap = self.last_loaded.is_none() && self.selected_date == self.nvr_today;
        self.nvr_today = date;
        if should_snap {
            self.selected_date = date;
            self.calendar_month = SimpleDate::new(date.year, date.month, 1).unwrap_or(date);
        }
    }

    /// Triggers an initial recording query when entering the Recordings view if not loaded yet.
    pub fn ensure_loaded(&mut self, nvr: &NvrConfig, ctx: egui::Context) {
        if nvr.password.is_empty() || self.loading {
            return;
        }
        let target = (self.selected_channel, self.selected_date);
        if self.last_loaded != Some(target) {
            self.start_search(nvr, ctx);
        }
    }

    pub fn start_search(&mut self, nvr: &NvrConfig, ctx: egui::Context) {
        if nvr.password.is_empty() {
            self.error = Some("Configure NVR password in 'NVR Settings' first.".to_owned());
            return;
        }

        let cfg = nvr.clone();
        let channel = self.selected_channel;
        let date = self.selected_date;
        let (tx, rx) = mpsc::channel();
        self.search_rx = Some(rx);
        self.loading = true;
        self.error = None;

        thread::spawn(move || {
            let outcome = match NvrClient::new(cfg) {
                Ok(client) => match client.find_recordings_for_day(channel, date) {
                    Ok(segments) => {
                        let rpc2_session = client.login_rpc2_session().ok();
                        RecordingSearchOutcome::Loaded {
                            channel,
                            date,
                            segments,
                            rpc2_session,
                        }
                    }
                    Err(err) => RecordingSearchOutcome::Failed {
                        channel,
                        date,
                        error: err.to_string(),
                    },
                },
                Err(err) => RecordingSearchOutcome::Failed {
                    channel,
                    date,
                    error: err.to_string(),
                },
            };
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
    }

    fn start_export(&mut self, seg_idx: usize, nvr: &NvrConfig, ctx: egui::Context) {
        if self.exporting {
            return;
        }
        let Some(seg) = self.segments.get(seg_idx).cloned() else {
            return;
        };
        let cfg = nvr.clone();
        let session = self.rpc2_session.clone();
        let (tx, rx) = mpsc::channel();
        self.exporting = true;
        self.export_banner = None;
        self.export_rx = Some(rx);

        thread::spawn(move || {
            let outcome = match export_recording_clip(&cfg, session.as_deref(), &seg) {
                Ok((result, rpc2_session)) => RecordingExportOutcome::Done {
                    result,
                    rpc2_session,
                },
                Err(err) => RecordingExportOutcome::Failed(err),
            };
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
    }

    fn take_playback_snapshot(&mut self, player: &PlaybackPlayer) {
        match prepare_snapshot_path(self.selected_channel, "playback")
            .and_then(|path| player.take_snapshot(&path).map(|()| path))
        {
            Ok(path) => {
                self.export_banner = Some(ExportBanner::SnapshotSaved(path));
            }
            Err(err) => {
                self.export_banner = Some(ExportBanner::Error(format!("Snapshot failed: {err}")));
            }
        }
    }

    pub fn poll(&mut self, nvr: &NvrConfig, player: &mut PlaybackPlayer) {
        if let Some(rx) = &self.export_rx {
            match rx.try_recv() {
                Ok(RecordingExportOutcome::Done {
                    result,
                    rpc2_session,
                }) => {
                    self.exporting = false;
                    self.export_rx = None;
                    self.rpc2_session = Some(rpc2_session);
                    self.export_banner = Some(ExportBanner::Success(result));
                }
                Ok(RecordingExportOutcome::Failed(err)) => {
                    self.exporting = false;
                    self.export_rx = None;
                    self.export_banner = Some(ExportBanner::Error(err));
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.exporting = false;
                    self.export_rx = None;
                }
            }
        }

        if let Some(rx) = &self.search_rx {
            match rx.try_recv() {
                Ok(RecordingSearchOutcome::Loaded {
                    channel,
                    date,
                    segments,
                    rpc2_session,
                }) => {
                    self.loading = false;
                    self.search_rx = None;
                    if rpc2_session.is_some() {
                        self.rpc2_session = rpc2_session;
                    }
                    if channel == self.selected_channel && date == self.selected_date {
                        self.segments = segments;
                        self.last_loaded = Some((channel, date));
                        self.error = None;
                        self.active_segment_idx = None;
                    }
                }
                Ok(RecordingSearchOutcome::Failed {
                    channel,
                    date,
                    error,
                }) => {
                    self.loading = false;
                    self.search_rx = None;
                    if channel == self.selected_channel && date == self.selected_date {
                        self.error = Some(error);
                        self.last_loaded = Some((channel, date));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.loading = false;
                    self.search_rx = None;
                }
            }
        }

        player.poll();

        if player.take_reached_eof() && self.auto_next {
            self.play_adjacent(1, nvr, player);
        }
    }

    fn filtered_indices(&self) -> Vec<usize> {
        self.segments
            .iter()
            .enumerate()
            .filter_map(|(idx, seg)| self.filter.matches(seg).then_some(idx))
            .collect()
    }

    fn play_segment(
        &mut self,
        seg_idx: usize,
        custom_start_sec: Option<u32>,
        nvr: &NvrConfig,
        player: &mut PlaybackPlayer,
    ) {
        let Some(seg) = self.segments.get(seg_idx).cloned() else {
            return;
        };

        let (seg_start_sec, _seg_end_sec) = seg.day_span_secs(self.selected_date);
        let total_dur = seg.duration_secs().max(1) as f64;
        let requested_offset = custom_start_sec
            .map(|sec| sec.saturating_sub(seg_start_sec))
            .unwrap_or(0) as f64;

        // If starting near the beginning (<= 5s offset) and RPC2 HTTP streaming is available,
        // stream the full `.dav` progressively at ~3x LAN speed with all 25fps frames and
        // smooth 2x/4x/8x playback. If jumping deep into a long clip, jump directly via RTSP.
        if requested_offset <= 5.0
            && let Some(session) = &self.rpc2_session
            && !seg.file_path.is_empty()
        {
            let url = build_rpc_loadfile_url(nvr, &seg.file_path);
            let cookie = format!("DhWebClientSessionID={session}; WebClientSessionID={session}");

            self.active_segment_idx = Some(seg_idx);
            self.active_clip_start_sec = seg_start_sec;
            self.active_clip_base_offset = 0.0;
            self.active_clip_total_duration = total_dur;
            self.active_is_http = true;
            self.dragging_seek_pos = None;
            self.center_timeline_on(custom_start_sec.unwrap_or(seg_start_sec) as f32);
            player.set_speed(self.selected_speed);
            player.load(url, total_dur, Some(cookie), requested_offset);
            return;
        }

        self.play_segment_rtsp_at(seg_idx, requested_offset, nvr, player);
    }

    fn play_segment_rtsp_at(
        &mut self,
        seg_idx: usize,
        offset_secs: f64,
        nvr: &NvrConfig,
        player: &mut PlaybackPlayer,
    ) {
        let Some(seg) = self.segments.get(seg_idx).cloned() else {
            return;
        };

        let (seg_start_sec, seg_end_sec) = seg.day_span_secs(self.selected_date);
        let total_dur = seg.duration_secs().max(1) as f64;
        let clamped_offset = offset_secs.clamp(0.0, (total_dur - 1.0).max(0.0));
        let abs_start_sec = seg_start_sec
            .saturating_add(clamped_offset as u32)
            .min(seg_end_sec.saturating_sub(1));

        let start_dt = if abs_start_sec > seg_start_sec {
            SimpleDateTime::from_date_and_seconds(self.selected_date, abs_start_sec)
        } else {
            seg.start
        };
        let start_str = start_dt.format_rtsp();
        let end_str = seg.end.format_rtsp();
        let remaining_dur = (total_dur - clamped_offset).max(1.0);

        match build_playback_rtsp_url(nvr, seg.channel, &start_str, &end_str, true) {
            Ok(url) => {
                self.active_segment_idx = Some(seg_idx);
                self.active_clip_start_sec = seg_start_sec;
                self.active_clip_base_offset = clamped_offset;
                self.active_clip_total_duration = total_dur;
                self.active_is_http = false;
                self.dragging_seek_pos = None;
                self.center_timeline_on(abs_start_sec as f32);
                // RTSP playback on NVD 1404 P paces at 1x, so cap speed at 1x during RTSP seeks.
                if self.selected_speed > 1.0 {
                    self.selected_speed = 1.0;
                }
                player.set_speed(self.selected_speed);
                player.load(url.into(), remaining_dur, None, 0.0);
            }
            Err(err) => {
                self.error = Some(format!("Invalid playback URL: {err}"));
            }
        }
    }

    /// Seeks inside the currently loaded clip:
    /// - Instant RAM-cached seek when within the buffered portion of an HTTP `.dav` stream.
    /// - Instant server-side RTSP jump when seeking into an unbuffered future timestamp.
    fn seek_in_active_clip(
        &mut self,
        target_clip_pos: f64,
        nvr: &NvrConfig,
        player: &mut PlaybackPlayer,
        telemetry: &crate::player::PlaybackTelemetry,
    ) {
        let Some(seg_idx) = self.active_segment_idx else {
            return;
        };
        let total_dur = self.effective_clip_duration(telemetry);
        let target = target_clip_pos.clamp(0.0, (total_dur - 0.5).max(0.0));

        if self.active_is_http {
            let fully_cached =
                telemetry.cache_end_secs > 0.5 && telemetry.cache_end_secs >= total_dur - 1.5;
            if fully_cached || target <= telemetry.cache_end_secs {
                player.seek_absolute(target);
            } else {
                // Target is beyond what has downloaded so far: jump directly on the NVR via RTSP.
                self.play_segment_rtsp_at(seg_idx, target, nvr, player);
            }
        } else if target <= 1.0 && self.rpc2_session.is_some() {
            // Seeking back to the very start restores fast HTTP streaming with >1x speed support.
            self.play_segment(seg_idx, None, nvr, player);
        } else {
            self.play_segment_rtsp_at(seg_idx, target, nvr, player);
        }
    }

    fn effective_clip_duration(&self, telemetry: &crate::player::PlaybackTelemetry) -> f64 {
        if self.active_is_http {
            telemetry
                .duration
                .max(self.active_clip_total_duration)
                .max(1.0)
        } else {
            let from_rtsp = self.active_clip_base_offset + telemetry.duration;
            from_rtsp.max(self.active_clip_total_duration).max(1.0)
        }
    }

    fn effective_clip_pos(&self, telemetry: &crate::player::PlaybackTelemetry) -> f64 {
        (self.active_clip_base_offset + telemetry.time_pos.max(0.0))
            .clamp(0.0, self.effective_clip_duration(telemetry))
    }

    fn play_adjacent(&mut self, delta: isize, nvr: &NvrConfig, player: &mut PlaybackPlayer) {
        let filtered = self.filtered_indices();
        if filtered.is_empty() {
            return;
        }
        let next_pos = match self
            .active_segment_idx
            .and_then(|cur| filtered.iter().position(|&i| i == cur))
        {
            Some(pos) => {
                let target = pos as isize + delta;
                if target < 0 || (target as usize) >= filtered.len() {
                    return;
                }
                target as usize
            }
            None => 0,
        };
        self.play_segment(filtered[next_pos], None, nvr, player);
    }

    fn set_zoom(&mut self, zoom: TimelineZoom, anchor_sec: f32) {
        self.timeline_zoom = zoom;
        let window = zoom.window_secs();
        let max_start = (86_400.0 - window).max(0.0);
        self.timeline_window_start = (anchor_sec - window * 0.5).clamp(0.0, max_start);
    }

    fn center_timeline_on(&mut self, sec: f32) {
        let window = self.timeline_zoom.window_secs();
        if window >= 86_400.0 {
            self.timeline_window_start = 0.0;
            return;
        }
        if sec < self.timeline_window_start || sec > self.timeline_window_start + window {
            let max_start = (86_400.0 - window).max(0.0);
            self.timeline_window_start = (sec - window * 0.5).clamp(0.0, max_start);
        }
    }

    pub fn draw_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        nvr: &NvrConfig,
        channels: &[ChannelInfo],
        player: &mut PlaybackPlayer,
    ) {
        ui.heading("Recordings");
        ui.add_space(4.0);

        // Channel selector
        let mut channel_changed = false;
        let current_label = channels
            .iter()
            .find(|c| c.channel == self.selected_channel)
            .map(|c| format!("CH{} · {}", c.channel, c.name))
            .unwrap_or_else(|| format!("CH{}", self.selected_channel));

        egui::ComboBox::from_id_salt("playback_channel_selector")
            .selected_text(current_label)
            .width(210.0)
            .show_ui(ui, |ui| {
                for ch in 1..=nvr.max_channels.max(1) {
                    let label = channels
                        .iter()
                        .find(|c| c.channel == ch)
                        .map(|c| format!("CH{ch} · {}", c.name))
                        .unwrap_or_else(|| format!("CH{ch}"));
                    if ui
                        .selectable_value(&mut self.selected_channel, ch, label)
                        .changed()
                    {
                        channel_changed = true;
                    }
                }
            });

        ui.add_space(8.0);

        // Monthly calendar picker
        let mut date_changed = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.small_button("◀").clicked() {
                    self.calendar_month = self.calendar_month.prev_month();
                }
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        self.calendar_month.month_name(),
                        self.calendar_month.year
                    ))
                    .strong(),
                );
                if ui.small_button("▶").clicked() {
                    self.calendar_month = self.calendar_month.next_month();
                }
            });

            ui.add_space(4.0);

            let first_of_month =
                SimpleDate::new(self.calendar_month.year, self.calendar_month.month, 1)
                    .unwrap_or(self.calendar_month);
            let start_weekday = first_of_month.weekday() as usize;
            let total_days = days_in_month(first_of_month.year, first_of_month.month);

            egui::Grid::new("recordings_calendar_grid")
                .num_columns(7)
                .spacing([2.0, 2.0])
                .min_col_width(24.0)
                .show(ui, |ui| {
                    for hdr in ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"] {
                        ui.label(RichText::new(hdr).small().weak());
                    }
                    ui.end_row();

                    for _ in 0..start_weekday {
                        ui.label("");
                    }

                    let mut col = start_weekday;
                    for day in 1..=total_days {
                        let date = SimpleDate {
                            year: first_of_month.year,
                            month: first_of_month.month,
                            day,
                        };
                        let is_selected = date == self.selected_date;
                        let is_today = date == self.nvr_today;
                        let mut text = RichText::new(format!("{day:2}")).small();
                        if is_today && !is_selected {
                            text = text.strong().color(Color32::from_rgb(122, 186, 255));
                        }
                        if ui.selectable_label(is_selected, text).clicked() {
                            self.selected_date = date;
                            date_changed = true;
                        }
                        col += 1;
                        if col == 7 {
                            ui.end_row();
                            col = 0;
                        }
                    }
                });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("◀ Day").clicked() {
                    self.selected_date = self.selected_date.prev_day();
                    self.calendar_month = SimpleDate::new(
                        self.selected_date.year,
                        self.selected_date.month,
                        1,
                    )
                    .unwrap_or(self.selected_date);
                    date_changed = true;
                }
                if ui.small_button("Today").clicked() {
                    self.selected_date = self.nvr_today;
                    self.calendar_month =
                        SimpleDate::new(self.nvr_today.year, self.nvr_today.month, 1)
                            .unwrap_or(self.nvr_today);
                    date_changed = true;
                }
                if ui.small_button("Day ▶").clicked() {
                    self.selected_date = self.selected_date.next_day();
                    self.calendar_month = SimpleDate::new(
                        self.selected_date.year,
                        self.selected_date.month,
                        1,
                    )
                    .unwrap_or(self.selected_date);
                    date_changed = true;
                }
            });
        });

        if channel_changed || date_changed {
            player.stop();
            self.active_segment_idx = None;
            self.start_search(nvr, ui.ctx().clone());
        }

        ui.add_space(6.0);

        // Filter bar + Refresh
        ui.horizontal(|ui| {
            for f in RecordingFilter::ALL {
                ui.selectable_value(&mut self.filter, f, f.label());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Refresh").clicked() {
                    self.start_search(nvr, ui.ctx().clone());
                }
            });
        });

        let filtered = self.filtered_indices();
        let total_dur_secs: u32 = filtered
            .iter()
            .filter_map(|&idx| self.segments.get(idx))
            .map(RecordingSegment::duration_secs)
            .sum();

        if self.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "Searching CH{} on {}…",
                        self.selected_channel, self.selected_date
                    ))
                    .small(),
                );
            });
        } else if let Some(err) = &self.error {
            ui.label(RichText::new(err).small().color(Color32::from_rgb(232, 96, 96)));
        } else {
            ui.label(
                RichText::new(format!(
                    "{} · {} clips ({} total)",
                    self.selected_date,
                    filtered.len(),
                    format_duration_hms(total_dur_secs)
                ))
                .small()
                .weak(),
            );
        }

        ui.separator();

        // Scrollable clip list
        let mut clicked_clip: Option<usize> = None;
        let mut export_clip_idx: Option<usize> = None;
        let is_exporting = self.exporting;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if filtered.is_empty() && !self.loading {
                    ui.label(RichText::new("No recordings found for this day.").small().weak());
                    return;
                }
                for &seg_idx in &filtered {
                    let Some(seg) = self.segments.get(seg_idx) else {
                        continue;
                    };
                    let is_active = self.active_segment_idx == Some(seg_idx);
                    let dot_color = recording_kind_color(seg.kind);

                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 3.5, dot_color);

                        let label = format!(
                            "{} – {}  ({} · {})",
                            seg.start.format_hms(),
                            seg.end.format_hms(),
                            format_duration_hms(seg.duration_secs()),
                            seg.formatted_size()
                        );
                        let tooltip = match (&seg.event_label, &seg.video_stream) {
                            (Some(ev), Some(st)) => format!("{} ({ev}) · {st} stream", seg.kind.label()),
                            (Some(ev), None) => format!("{} ({ev})", seg.kind.label()),
                            (None, Some(st)) => format!("{} · {st} stream", seg.kind.label()),
                            (None, None) => seg.kind.label().to_owned(),
                        };
                        let resp = ui
                            .selectable_label(is_active, RichText::new(label).monospace().size(11.5))
                            .on_hover_text(tooltip);
                        if resp.clicked() {
                            clicked_clip = Some(seg_idx);
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Play Clip").clicked() {
                                clicked_clip = Some(seg_idx);
                                ui.close();
                            }
                            if ui
                                .add_enabled(!is_exporting, egui::Button::new("Export Clip"))
                                .clicked()
                            {
                                export_clip_idx = Some(seg_idx);
                                ui.close();
                            }
                        });
                    });
                }
            });

        if let Some(seg_idx) = clicked_clip {
            self.play_segment(seg_idx, None, nvr, player);
        }
        if let Some(seg_idx) = export_clip_idx {
            self.start_export(seg_idx, nvr, ui.ctx().clone());
        }
    }

    pub fn draw_central(
        &mut self,
        ui: &mut egui::Ui,
        nvr: &NvrConfig,
        channels: &[ChannelInfo],
        player: &mut PlaybackPlayer,
    ) {
        let telemetry = player.telemetry();

        // Spacebar toggles play/pause when no text input has focus.
        if !ui.ctx().egui_wants_keyboard_input()
            && self.active_segment_idx.is_some()
            && ui.input(|i| i.key_pressed(Key::Space))
        {
            player.toggle_pause();
        }

        let banner_height = if self.export_banner.is_some() { 30.0 } else { 0.0 };
        let controls_height = 68.0 + banner_height;
        let timeline_height = 76.0;
        let total_avail = ui.available_rect_before_wrap();
        let video_area_h = (total_avail.height() - controls_height - timeline_height - 16.0).max(160.0);

        // 1. Video Viewport
        let (slot_rect, video_resp) = ui.allocate_exact_size(
            Vec2::new(total_avail.width(), video_area_h),
            Sense::click(),
        );
        let painter = ui.painter_at(slot_rect);

        painter.rect_filled(slot_rect, 4.0, Color32::from_rgb(12, 14, 18));
        painter.rect_stroke(
            slot_rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(44, 50, 62)),
            StrokeKind::Inside,
        );

        let video_rect = fit_aspect_ratio(slot_rect, self.aspect_ratio, telemetry.source_aspect);
        painter.rect_filled(video_rect, 2.0, Color32::from_rgb(20, 24, 31));

        if self.active_segment_idx.is_some() {
            player.paint(&painter, video_rect);
        }

        let border_color = match telemetry.status {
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

        // Right-click context menu on playback video
        let mut take_snap_from_menu = false;
        video_resp.context_menu(|ui| {
            ui.menu_button("Aspect Ratio", |ui| {
                for mode in AspectRatioMode::ALL {
                    if ui
                        .selectable_label(self.aspect_ratio == mode, mode.label())
                        .clicked()
                    {
                        self.aspect_ratio = mode;
                        ui.close();
                    }
                }
            });
            if self.active_segment_idx.is_some() {
                ui.separator();
                let label = if telemetry.paused { "Resume" } else { "Pause" };
                if ui.button(label).clicked() {
                    player.toggle_pause();
                    ui.close();
                }
                if ui
                    .add_enabled(
                        telemetry.has_frame,
                        egui::Button::new("Save Snapshot (.png)"),
                    )
                    .clicked()
                {
                    take_snap_from_menu = true;
                    ui.close();
                }
                if ui.button("Stop").clicked() {
                    player.stop();
                    self.active_segment_idx = None;
                    ui.close();
                }
            }
        });
        if take_snap_from_menu {
            self.take_playback_snapshot(player);
        }

        // Placeholder / loading overlay when no video frame is drawn yet
        if !telemetry.has_frame {
            let msg = match &telemetry.status {
                PlaybackStatus::Idle => {
                    "Select a clip on the left or click a colored block on the 24h timeline below"
                        .to_owned()
                }
                PlaybackStatus::Connecting => "Loading recording from NVR…".to_owned(),
                PlaybackStatus::Playing => "Buffering first frame…".to_owned(),
                PlaybackStatus::Retrying { attempt, max_attempts } => {
                    format!("Retrying ({attempt}/{max_attempts})…")
                }
                PlaybackStatus::Failed(err) => err.clone(),
            };
            painter.text(
                video_rect.center(),
                Align2::CENTER_CENTER,
                msg,
                FontId::proportional(14.0),
                Color32::from_rgb(208, 218, 232),
            );
        }

        // Top-left playback HUD badge
        let channel_name = channels
            .iter()
            .find(|c| c.channel == self.selected_channel)
            .map(|c| format!("CH{} · {}", c.channel, c.name))
            .unwrap_or_else(|| format!("CH{}", self.selected_channel));

        let clip_total_dur = self.effective_clip_duration(&telemetry);
        let clip_cur_pos = self.effective_clip_pos(&telemetry);

        let current_clock = if self.active_segment_idx.is_some() {
            let cur_sec = self
                .active_clip_start_sec
                .saturating_add(clip_cur_pos as u32);
            let mode_tag = if !self.active_is_http {
                " · RTSP".to_owned()
            } else if clip_total_dur > 0.5 && telemetry.cache_end_secs > 0.1 {
                let pct = ((telemetry.cache_end_secs / clip_total_dur) * 100.0)
                    .clamp(0.0, 100.0) as u32;
                if pct < 99 {
                    format!(" · buf {pct}%")
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            format!(
                "{} {}  [{:.1}x · {}{}]",
                self.selected_date,
                format_clock_hms(cur_sec),
                telemetry.speed,
                self.aspect_ratio.label(),
                mode_tag
            )
        } else {
            format!("{}  [{}]", self.selected_date, self.aspect_ratio.label())
        };

        let dot_color = match telemetry.status {
            PlaybackStatus::Playing if !telemetry.paused => Color32::from_rgb(72, 214, 128),
            PlaybackStatus::Playing => Color32::from_rgb(122, 186, 255),
            PlaybackStatus::Connecting | PlaybackStatus::Retrying { .. } => {
                Color32::from_rgb(236, 192, 68)
            }
            PlaybackStatus::Failed(_) => Color32::from_rgb(232, 84, 84),
            PlaybackStatus::Idle => Color32::from_rgb(130, 140, 156),
        };
        let badge_text = format!("{channel_name}  ·  {current_clock}");
        let galley = painter.layout_no_wrap(
            badge_text,
            FontId::proportional(12.0),
            Color32::from_rgb(240, 244, 250),
        );
        let badge_rect = Rect::from_min_size(
            video_rect.left_top() + Vec2::new(8.0, 8.0),
            Vec2::new(galley.size().x + 24.0, galley.size().y + 8.0),
        );
        painter.rect_filled(badge_rect, 4.0, Color32::from_rgba_unmultiplied(10, 12, 16, 190));
        painter.circle_filled(
            Pos2::new(badge_rect.left() + 10.0, badge_rect.center().y),
            4.0,
            dot_color,
        );
        painter.galley(
            Pos2::new(badge_rect.left() + 18.0, badge_rect.top() + 4.0),
            galley,
            Color32::WHITE,
        );

        ui.add_space(6.0);

        // 2. Transport Controls & Buffered Clip Scrubber
        let has_clip = self.active_segment_idx.is_some();
        let display_pos = self
            .dragging_seek_pos
            .unwrap_or(clip_cur_pos)
            .clamp(0.0, clip_total_dur);
        let mut pending_seek: Option<f64> = None;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format_duration_hms(display_pos as u32))
                    .monospace()
                    .small(),
            );

            let bar_w = (ui.available_width() - 56.0).max(80.0);
            let (bar_rect, bar_resp) = ui.allocate_exact_size(
                Vec2::new(bar_w, 18.0),
                if has_clip {
                    Sense::click_and_drag()
                } else {
                    Sense::hover()
                },
            );
            let p = ui.painter_at(bar_rect);
            let track_rect = Rect::from_center_size(bar_rect.center(), Vec2::new(bar_rect.width(), 6.0));
            p.rect_filled(track_rect, 3.0, Color32::from_rgb(38, 44, 56));

            if has_clip && clip_total_dur > 0.0 {
                // Buffered cache portion (YouTube-style light gray bar)
                if self.active_is_http && telemetry.cache_end_secs > 0.1 {
                    let cache_frac = (telemetry.cache_end_secs / clip_total_dur).clamp(0.0, 1.0) as f32;
                    let cache_rect = Rect::from_min_size(
                        track_rect.min,
                        Vec2::new(track_rect.width() * cache_frac, track_rect.height()),
                    );
                    p.rect_filled(cache_rect, 3.0, Color32::from_rgb(86, 98, 118));
                }

                // Played portion (blue)
                let pos_frac = (display_pos / clip_total_dur).clamp(0.0, 1.0) as f32;
                let played_rect = Rect::from_min_size(
                    track_rect.min,
                    Vec2::new(track_rect.width() * pos_frac, track_rect.height()),
                );
                p.rect_filled(played_rect, 3.0, Color32::from_rgb(76, 152, 236));

                // Draggable thumb
                let thumb_x = track_rect.left() + track_rect.width() * pos_frac;
                let thumb_r = if bar_resp.hovered() || bar_resp.dragged() {
                    7.0
                } else {
                    5.5
                };
                p.circle_filled(
                    Pos2::new(thumb_x, track_rect.center().y),
                    thumb_r,
                    Color32::from_rgb(232, 240, 250),
                );
                p.circle_stroke(
                    Pos2::new(thumb_x, track_rect.center().y),
                    thumb_r,
                    Stroke::new(1.2, Color32::from_rgb(36, 72, 124)),
                );

                // Hover tooltip with exact clip timestamp
                if let Some(hover_pos) = bar_resp.hover_pos() {
                    let hfrac = ((hover_pos.x - track_rect.left()) / track_rect.width().max(1.0))
                        .clamp(0.0, 1.0);
                    let hsecs = (hfrac as f64 * clip_total_dur) as u32;
                    let hint = if self.active_is_http && (hsecs as f64) <= telemetry.cache_end_secs {
                        format!("{} (cached)", format_duration_hms(hsecs))
                    } else {
                        format_duration_hms(hsecs)
                    };
                    bar_resp.clone().on_hover_text_at_pointer(hint);
                }

                let pointer_to_secs = |x: f32| -> f64 {
                    let frac = ((x - track_rect.left()) / track_rect.width().max(1.0))
                        .clamp(0.0, 1.0);
                    frac as f64 * clip_total_dur
                };

                if bar_resp.dragged()
                    && let Some(pos) = bar_resp.interact_pointer_pos()
                {
                    self.dragging_seek_pos = Some(pointer_to_secs(pos.x));
                } else if bar_resp.drag_stopped() {
                    let target = self.dragging_seek_pos.take().unwrap_or(display_pos);
                    pending_seek = Some(target);
                } else if bar_resp.clicked()
                    && let Some(pos) = bar_resp.interact_pointer_pos()
                {
                    self.dragging_seek_pos = None;
                    pending_seek = Some(pointer_to_secs(pos.x));
                }
            }

            ui.label(
                RichText::new(format_duration_hms(if has_clip {
                    clip_total_dur as u32
                } else {
                    0
                }))
                .monospace()
                .small(),
            );
        });

        if let Some(target) = pending_seek {
            self.seek_in_active_clip(target, nvr, player, &telemetry);
        }

        ui.horizontal(|ui| {
            if ui
                .add_enabled(has_clip, egui::Button::new("⏮ Prev"))
                .clicked()
            {
                self.play_adjacent(-1, nvr, player);
            }
            if ui
                .add_enabled(has_clip, egui::Button::new("⏪ -10s"))
                .clicked()
            {
                self.seek_in_active_clip(clip_cur_pos - 10.0, nvr, player, &telemetry);
            }
            let play_label = if telemetry.paused || !has_clip {
                "▶ Play"
            } else {
                "⏸ Pause"
            };
            if ui.button(play_label).clicked() {
                if has_clip {
                    player.toggle_pause();
                } else {
                    self.play_adjacent(0, nvr, player);
                }
            }
            if ui
                .add_enabled(has_clip, egui::Button::new("⏩ +10s"))
                .clicked()
            {
                self.seek_in_active_clip(clip_cur_pos + 10.0, nvr, player, &telemetry);
            }
            if ui
                .add_enabled(has_clip, egui::Button::new("⏭ Next"))
                .clicked()
            {
                self.play_adjacent(1, nvr, player);
            }
            if ui
                .add_enabled(has_clip, egui::Button::new("⏹ Stop"))
                .clicked()
            {
                player.stop();
                self.active_segment_idx = None;
                self.dragging_seek_pos = None;
            }

            ui.separator();
            ui.label(RichText::new("Speed:").small().weak());
            for spd in SPEEDS {
                let is_cur = (self.selected_speed - spd).abs() < 0.05;
                let txt = if spd.fract() == 0.0 {
                    format!("{spd:.0}x")
                } else {
                    format!("{spd:.1}x")
                };
                let enabled = self.active_is_http || !has_clip || spd <= 1.0;
                if ui
                    .add_enabled(enabled, egui::Button::selectable(is_cur, txt))
                    .on_disabled_hover_text(
                        "Fast-forward (>1x) requires HTTP cached mode; play from start to re-enable",
                    )
                    .clicked()
                {
                    self.selected_speed = spd;
                    player.set_speed(spd);
                }
            }

            ui.separator();
            let mute_label = if telemetry.muted { "🔇 Muted" } else { "🔊 Audio" };
            if ui.button(mute_label).clicked() {
                player.set_muted(!telemetry.muted);
            }

            ui.separator();
            if ui
                .add_enabled(telemetry.has_frame, egui::Button::new("Snapshot"))
                .on_hover_text("Save native-resolution PNG snapshot to Pictures/OpenNVD")
                .clicked()
            {
                self.take_playback_snapshot(player);
            }
            if self.exporting {
                ui.spinner();
                ui.label(RichText::new("Exporting…").small());
            } else if ui
                .add_enabled(has_clip, egui::Button::new("Export Clip"))
                .on_hover_text("Download clip to Videos/OpenNVD (remuxes to .mp4 when ffmpeg is available)")
                .clicked()
                && let Some(seg_idx) = self.active_segment_idx
            {
                self.start_export(seg_idx, nvr, ui.ctx().clone());
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.checkbox(&mut self.auto_next, "Auto-next");
                egui::ComboBox::from_id_salt("playback_aspect_ratio")
                    .selected_text(format!("Aspect: {}", self.aspect_ratio.label()))
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for mode in AspectRatioMode::ALL {
                            ui.selectable_value(&mut self.aspect_ratio, mode, mode.label());
                        }
                    });
            });
        });

        // Optional status banner for completed / failed clip export
        let mut dismiss_banner = false;
        let mut open_export_dir: Option<std::path::PathBuf> = None;
        if let Some(banner) = &self.export_banner {
            ui.add_space(4.0);
            match banner {
                ExportBanner::Success(res) => {
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(22, 38, 28))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(56, 128, 82)))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let file_name = res
                                    .path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("clip");
                                let fmt_note = if res.remuxed_mp4 { "MP4" } else { "DAV" };
                                ui.label(
                                    RichText::new(format!(
                                        "Exported {file_name} ({fmt_note} · {})",
                                        res.formatted_size()
                                    ))
                                    .small()
                                    .color(Color32::from_rgb(198, 240, 212)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            dismiss_banner = true;
                                        }
                                        if ui.small_button("Open Folder").clicked()
                                            && let Some(parent) = res.path.parent()
                                        {
                                            open_export_dir = Some(parent.to_path_buf());
                                        }
                                    },
                                );
                            });
                        });
                }
                ExportBanner::SnapshotSaved(path) => {
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(22, 38, 28))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(56, 128, 82)))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let file_name = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("snapshot.png");
                                ui.label(
                                    RichText::new(format!("Snapshot saved: {file_name}"))
                                        .small()
                                        .color(Color32::from_rgb(198, 240, 212)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            dismiss_banner = true;
                                        }
                                        if ui.small_button("Open Folder").clicked()
                                            && let Some(parent) = path.parent()
                                        {
                                            open_export_dir = Some(parent.to_path_buf());
                                        }
                                    },
                                );
                            });
                        });
                }
                ExportBanner::Error(err) => {
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(44, 22, 22))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(148, 56, 56)))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Export failed: {err}"))
                                        .small()
                                        .color(Color32::from_rgb(248, 194, 194)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            dismiss_banner = true;
                                        }
                                    },
                                );
                            });
                        });
                }
            }
        }
        if let Some(dir) = open_export_dir {
            open_folder_in_file_manager(&dir);
        }
        if dismiss_banner {
            self.export_banner = None;
        }

        ui.add_space(6.0);

        // 3. Interactive 24-Hour Timeline Bar
        self.draw_timeline(ui, nvr, player, &telemetry);
    }

    fn draw_timeline(
        &mut self,
        ui: &mut egui::Ui,
        nvr: &NvrConfig,
        player: &mut PlaybackPlayer,
        telemetry: &crate::player::PlaybackTelemetry,
    ) {
        let playhead_sec = self.active_segment_idx.map(|_| {
            (self.active_clip_start_sec as f32 + self.effective_clip_pos(telemetry) as f32)
                .clamp(0.0, 86_400.0)
        });

        // Timeline header: legend + zoom + pan
        ui.horizontal(|ui| {
            ui.label(RichText::new("24h Timeline").strong().small());
            ui.add_space(8.0);
            ui.label(RichText::new("■ Motion").small().color(recording_kind_color(RecordingKind::Motion)));
            ui.label(
                RichText::new("■ Continuous")
                    .small()
                    .color(recording_kind_color(RecordingKind::Continuous)),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let window = self.timeline_zoom.window_secs();
                let can_pan = window < 86_400.0;
                if can_pan {
                    let step = window * 0.35;
                    let max_start = (86_400.0 - window).max(0.0);
                    if ui.small_button("▶").on_hover_text("Pan later").clicked() {
                        self.timeline_window_start = (self.timeline_window_start + step).min(max_start);
                    }
                    if ui.small_button("◀").on_hover_text("Pan earlier").clicked() {
                        self.timeline_window_start = (self.timeline_window_start - step).max(0.0);
                    }
                }

                for zoom in TimelineZoom::ALL.into_iter().rev() {
                    if ui
                        .selectable_label(self.timeline_zoom == zoom, zoom.label())
                        .clicked()
                    {
                        let anchor = playhead_sec
                            .unwrap_or(self.timeline_window_start + window * 0.5);
                        self.set_zoom(zoom, anchor);
                    }
                }
                ui.label(RichText::new("Zoom:").small().weak());
            });
        });

        let bar_size = Vec2::new(ui.available_width().max(120.0), 44.0);
        let (bar_rect, bar_resp) = ui.allocate_exact_size(bar_size, Sense::click_and_drag());
        let painter = ui.painter_at(bar_rect);

        let window_secs = self.timeline_zoom.window_secs();
        let max_start = (86_400.0 - window_secs).max(0.0);
        self.timeline_window_start = self.timeline_window_start.clamp(0.0, max_start);

        // Dragging horizontally pans the timeline when zoomed in.
        if bar_resp.dragged() && window_secs < 86_400.0 && bar_rect.width() > 1.0 {
            let dx = bar_resp.drag_delta().x;
            let secs_per_px = window_secs / bar_rect.width();
            self.timeline_window_start =
                (self.timeline_window_start - dx * secs_per_px).clamp(0.0, max_start);
        }

        let win_start = self.timeline_window_start;
        let win_end = win_start + window_secs;

        let sec_to_x = |sec: f32| -> f32 {
            bar_rect.left() + ((sec - win_start) / window_secs) * bar_rect.width()
        };
        let x_to_sec = |x: f32| -> f32 {
            (win_start + ((x - bar_rect.left()) / bar_rect.width().max(1.0)) * window_secs)
                .clamp(0.0, 86_399.0)
        };

        // Background track
        painter.rect_filled(bar_rect, 4.0, Color32::from_rgb(18, 22, 28));
        painter.rect_stroke(
            bar_rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(52, 60, 74)),
            StrokeKind::Inside,
        );

        let track_top = bar_rect.top() + 18.0;
        let track_bottom = bar_rect.bottom() - 4.0;

        // Draw recorded segments
        let filtered = self.filtered_indices();
        for &seg_idx in &filtered {
            let Some(seg) = self.segments.get(seg_idx) else {
                continue;
            };
            let (s0, s1) = seg.day_span_secs(self.selected_date);
            let s0f = s0 as f32;
            let s1f = s1 as f32;
            if s1f < win_start || s0f > win_end {
                continue;
            }
            let x0 = sec_to_x(s0f.max(win_start));
            let x1 = sec_to_x(s1f.min(win_end)).max(x0 + 2.0);
            let seg_rect = Rect::from_min_max(
                Pos2::new(x0, track_top),
                Pos2::new(x1.min(bar_rect.right()), track_bottom),
            );
            let is_active = self.active_segment_idx == Some(seg_idx);
            let mut color = recording_kind_color(seg.kind);
            if is_active {
                color = Color32::from_rgb(112, 214, 152);
            }
            painter.rect_filled(seg_rect, 1.0, color);
        }

        // Draw ruler ticks & hour/minute labels
        let tick_step = self.timeline_zoom.major_tick_secs();
        let first_tick = ((win_start as u32) / tick_step) * tick_step;
        let mut t = first_tick;
        while (t as f32) <= win_end {
            if (t as f32) >= win_start {
                let x = sec_to_x(t as f32);
                painter.line_segment(
                    [Pos2::new(x, bar_rect.top()), Pos2::new(x, track_top)],
                    Stroke::new(1.0, Color32::from_rgb(76, 86, 104)),
                );
                let label = format!("{:02}:{:02}", (t / 3600).min(24), (t % 3600) / 60);
                if x + 28.0 < bar_rect.right() {
                    painter.text(
                        Pos2::new(x + 3.0, bar_rect.top() + 2.0),
                        Align2::LEFT_TOP,
                        label,
                        FontId::monospace(10.0),
                        Color32::from_rgb(156, 168, 188),
                    );
                }
            }
            t = t.saturating_add(tick_step);
            if t > 86_400 {
                break;
            }
        }

        // Draw current playhead
        if let Some(ph) = playhead_sec
            && ph >= win_start
            && ph <= win_end
        {
            let x = sec_to_x(ph);
            painter.line_segment(
                [Pos2::new(x, bar_rect.top()), Pos2::new(x, bar_rect.bottom())],
                Stroke::new(2.0, Color32::from_rgb(245, 92, 92)),
            );
        }

        // Hover crosshair + clock tooltip
        if let Some(hover_pos) = bar_resp.hover_pos() {
            let hover_sec = x_to_sec(hover_pos.x) as u32;
            painter.line_segment(
                [
                    Pos2::new(hover_pos.x, bar_rect.top()),
                    Pos2::new(hover_pos.x, bar_rect.bottom()),
                ],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(240, 244, 250, 140)),
            );
            bar_resp.clone().on_hover_text_at_pointer(format!(
                "{} {}",
                self.selected_date,
                format_clock_hms(hover_sec)
            ));
        }

        // Click to jump directly to a recording at (or near) the clicked timestamp
        if bar_resp.clicked()
            && let Some(click_pos) = bar_resp.interact_pointer_pos()
        {
            let clicked_sec = x_to_sec(click_pos.x) as u32;
            let px_tolerance_secs = ((window_secs / bar_rect.width().max(1.0)) * 6.0).max(15.0) as u32;
            if let Some((seg_idx, start_sec)) =
                self.find_segment_at_or_near(&filtered, clicked_sec, px_tolerance_secs)
            {
                self.play_segment(seg_idx, Some(start_sec), nvr, player);
            }
        }
    }

    fn find_segment_at_or_near(
        &self,
        filtered: &[usize],
        target_sec: u32,
        tolerance_secs: u32,
    ) -> Option<(usize, u32)> {
        // 1. Exact containment match
        for &idx in filtered {
            let seg = &self.segments[idx];
            let (s0, s1) = seg.day_span_secs(self.selected_date);
            if target_sec >= s0 && target_sec <= s1 {
                return Some((idx, target_sec));
            }
        }
        // 2. Nearest segment within pixel tolerance
        let mut best: Option<(usize, u32, u32)> = None;
        for &idx in filtered {
            let seg = &self.segments[idx];
            let (s0, s1) = seg.day_span_secs(self.selected_date);
            let dist = if target_sec < s0 {
                s0 - target_sec
            } else {
                target_sec.saturating_sub(s1)
            };
            if dist <= tolerance_secs {
                let replace = best.is_none_or(|(_, _, best_d)| dist < best_d);
                if replace {
                    best = Some((idx, s0, dist));
                }
            }
        }
        best.map(|(idx, s0, _)| (idx, s0))
    }
}

const fn recording_kind_color(kind: RecordingKind) -> Color32 {
    match kind {
        RecordingKind::Motion => Color32::from_rgb(236, 138, 56),
        RecordingKind::Continuous => Color32::from_rgb(76, 146, 224),
        RecordingKind::Other => Color32::from_rgb(138, 152, 174),
    }
}
