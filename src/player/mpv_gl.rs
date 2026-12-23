use std::ffi::{CString, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_glow;
use eframe::glow::{self, HasContext};
use libmpv2::Mpv;
use libmpv2::events::Event;
use libmpv2::mpv_end_file_reason;
use libmpv2::render::{OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType, mpv_render_update};
use tracing::{debug, error, info, warn};

use super::{
    GlProcAddressFn, MAX_AUTO_RETRIES, PlaybackStatus, SlotSnapshot, StreamRequest,
    ensure_c_numeric_locale,
};

const RECONNECT_DELAY: Duration = Duration::from_secs(3);
const CONNECT_GRACE_PERIOD: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(100);

struct GlProcCtx {
    loader: GlProcAddressFn,
}

fn mpv_get_proc_address(ctx: &GlProcCtx, name: &str) -> *mut c_void {
    match CString::new(name) {
        Ok(cname) => (ctx.loader)(&cname) as *mut c_void,
        Err(_) => std::ptr::null_mut(),
    }
}

struct SlotFbo {
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    width: i32,
    height: i32,
}

impl SlotFbo {
    unsafe fn create(gl: &glow::Context, width: i32, height: i32) -> Result<Self, String> {
        let width = width.max(1);
        let height = height.max(1);

        let texture = unsafe { gl.create_texture()? };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width,
                height,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
        }

        let framebuffer = unsafe { gl.create_framebuffer()? };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
                return Err(format!("incomplete OpenGL framebuffer (status 0x{status:x})"));
            }
        }

        Ok(Self {
            framebuffer,
            texture,
            width,
            height,
        })
    }

    unsafe fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_texture(self.texture);
        }
    }

    fn gl_id(&self) -> i32 {
        self.framebuffer.0.get() as i32
    }
}

/// Owns a single `libmpv` instance and its lazily initialized OpenGL `RenderContext` + FBO.
///
/// Field drop order is critical: `render_ctx` MUST be dropped before `mpv`.
struct SlotRuntime {
    // Dropped first!
    render_ctx: Option<RenderContext<'static>>,
    fbo: Option<SlotFbo>,
    mpv: Box<Mpv>,

    needs_render: Arc<AtomicBool>,
    standby: Arc<AtomicBool>,
    egui_ctx: egui::Context,
    get_proc_address: Option<GlProcAddressFn>,

    current_request: Option<StreamRequest>,
    status: PlaybackStatus,
    source_aspect: Option<f32>,
    has_frame: bool,
    awaiting_stream: bool,
    saw_start_file: bool,
    load_started_at: Option<Instant>,
    retry_at: Option<Instant>,
    retry_attempts: u8,
    resize_deferred: bool,
    pending_resize: Option<((i32, i32), Instant)>,
}

// SAFETY: `SlotRuntime` is only accessed while holding its `Mutex`. All OpenGL calls
// (`ensure_gl_ready`, `render_and_blit`, `destroy_gl`) happen strictly on the eframe GL thread.
unsafe impl Send for SlotRuntime {}

impl Drop for SlotRuntime {
    fn drop(&mut self) {
        // Guarantee `RenderContext` is freed strictly before `Mpv`.
        let _ = self.render_ctx.take();
    }
}

impl SlotRuntime {
    fn new(
        egui_ctx: egui::Context,
        get_proc_address: Option<GlProcAddressFn>,
    ) -> Result<Self, String> {
        ensure_c_numeric_locale();

        let mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "libmpv")?;
            init.set_option("hwdec", "auto-safe")?;
            init.set_option("keepaspect", "no")?;
            init.set_option("idle", "yes")?;
            init.set_option("terminal", "no")?;
            init.set_option("osc", "no")?;
            init.set_option("osd-level", 0i64)?;
            init.set_option("input-default-bindings", "no")?;
            init.set_option("input-vo-keyboard", "no")?;
            // Muted / no audio decoding by default for live grid efficiency.
            init.set_option("aid", "no")?;
            init.set_option("mute", "yes")?;
            // Low-latency live RTSP tuning for Intelbras/Dahua NVRs (H.264/H.265).
            init.set_option("cache", "no")?;
            init.set_option("untimed", "yes")?;
            init.set_option("video-sync", "desync")?;
            init.set_option("video-timing-offset", 0.0f64)?;
            init.set_option("demuxer-readahead-secs", 0.0f64)?;
            init.set_option("framedrop", "vo")?;
            init.set_option("demuxer-lavf-o", "rtsp_transport=tcp,fflags=nobuffer,stimeout=5000000")?;
            Ok(())
        })
        .map_err(|err| format!("failed to initialize libmpv: {err:?}"))?;

        Ok(Self {
            render_ctx: None,
            fbo: None,
            mpv: Box::new(mpv),
            needs_render: Arc::new(AtomicBool::new(false)),
            standby: Arc::new(AtomicBool::new(false)),
            egui_ctx,
            get_proc_address,
            current_request: None,
            status: PlaybackStatus::Idle,
            source_aspect: None,
            has_frame: false,
            awaiting_stream: false,
            saw_start_file: false,
            load_started_at: None,
            retry_at: None,
            retry_attempts: 0,
            resize_deferred: false,
            pending_resize: None,
        })
    }

    fn drain_events(&mut self) {
        while self.mpv.wait_event(0.0).is_some() {}
    }

    fn current_mpv_path_matches(&self, expected_url: &str) -> bool {
        self.mpv
            .get_property::<String>("path")
            .map(|p| p == expected_url)
            .unwrap_or(false)
    }

    fn schedule_retry_or_fail(&mut self, channel: u8, reason: &str) {
        self.has_frame = false;
        self.awaiting_stream = true;
        self.saw_start_file = false;
        self.load_started_at = None;

        if self.retry_attempts < MAX_AUTO_RETRIES {
            self.retry_attempts += 1;
            let attempt = self.retry_attempts;
            warn!(
                channel,
                attempt,
                max_attempts = MAX_AUTO_RETRIES,
                reason,
                "Scheduling automatic RTSP retry"
            );
            self.status = PlaybackStatus::Retrying {
                attempt,
                max_attempts: MAX_AUTO_RETRIES,
            };
            self.retry_at = Some(Instant::now() + RECONNECT_DELAY);
        } else {
            warn!(
                channel,
                max_attempts = MAX_AUTO_RETRIES,
                reason,
                "RTSP retry limit reached; waiting for manual retry"
            );
            self.retry_at = None;
            let _ = self.mpv.command("stop", &[]);
            self.status = PlaybackStatus::Failed(format!(
                "{reason} (stopped after {MAX_AUTO_RETRIES} retries)"
            ));
        }
        self.egui_ctx.request_repaint();
    }

    fn load_stream(&mut self, request: StreamRequest, reset_retries: bool) {
        if reset_retries {
            self.retry_attempts = 0;
        }
        info!(
            channel = request.channel,
            stream = request.stream.label(),
            attempt = self.retry_attempts,
            "Loading live RTSP stream into mpv slot"
        );
        self.drain_events();
        self.current_request = Some(request.clone());
        self.status = if self.retry_attempts == 0 {
            PlaybackStatus::Connecting
        } else {
            PlaybackStatus::Retrying {
                attempt: self.retry_attempts,
                max_attempts: MAX_AUTO_RETRIES,
            }
        };
        self.source_aspect = None;
        self.has_frame = false;
        self.awaiting_stream = true;
        self.saw_start_file = false;
        self.load_started_at = Some(Instant::now());
        self.retry_at = None;

        if let Err(err) = self.mpv.command("loadfile", &[&request.url, "replace"]) {
            error!(%err, "mpv loadfile failed");
            self.schedule_retry_or_fail(request.channel, &format!("loadfile failed: {err}"));
            return;
        }
        self.egui_ctx.request_repaint();
    }

    fn stop_stream(&mut self) {
        if self.current_request.is_some() {
            debug!("Stopping mpv slot");
            let _ = self.mpv.command("stop", &[]);
        }
        self.drain_events();
        self.current_request = None;
        self.status = PlaybackStatus::Idle;
        self.source_aspect = None;
        self.has_frame = false;
        self.awaiting_stream = false;
        self.saw_start_file = false;
        self.load_started_at = None;
        self.retry_at = None;
        self.retry_attempts = 0;
    }

    fn poll(&mut self) {
        let Some(req) = self.current_request.clone() else {
            self.drain_events();
            return;
        };

        // Once retries are exhausted, remain paused until the user clicks Retry or changes slot.
        if matches!(self.status, PlaybackStatus::Failed(_)) {
            self.drain_events();
            return;
        }

        // Handle scheduled automatic reconnect after a disconnect or error.
        if let Some(retry_at) = self.retry_at {
            self.drain_events();
            if Instant::now() >= retry_at {
                info!(
                    channel = req.channel,
                    attempt = self.retry_attempts,
                    "Retrying RTSP stream connection"
                );
                self.load_stream(req, false);
            }
            return;
        }

        // Consume mpv lifecycle events so channel/stream switches never misreport the previous
        // stream's `vo-configured` state as ready for the newly requested channel.
        while let Some(ev) = self.mpv.wait_event(0.0) {
            match ev {
                Ok(Event::StartFile) => {
                    if self.current_mpv_path_matches(&req.url) {
                        self.saw_start_file = true;
                    }
                }
                Ok(Event::FileLoaded | Event::VideoReconfig) => {
                    if self.current_mpv_path_matches(&req.url) {
                        self.saw_start_file = true;
                    }
                }
                Ok(Event::PlaybackRestart) => {
                    if self.current_mpv_path_matches(&req.url) {
                        self.saw_start_file = true;
                        self.awaiting_stream = false;
                        self.retry_attempts = 0;
                        self.status = PlaybackStatus::Playing;
                        self.needs_render.store(true, Ordering::Release);
                        self.egui_ctx.request_repaint();
                    }
                }
                Ok(Event::EndFile(reason)) => {
                    // Ignore `EndFile(Stop)` caused by replacing an old stream with a new `loadfile`.
                    let is_current_stream = self.saw_start_file || !self.awaiting_stream;
                    let is_unexpected_end =
                        reason == mpv_end_file_reason::Error || reason == mpv_end_file_reason::Eof;
                    if is_current_stream && is_unexpected_end {
                        self.schedule_retry_or_fail(req.channel, "Channel unavailable");
                        return;
                    }
                }
                _ => {}
            }
        }

        let path_matches = self.current_mpv_path_matches(&req.url);
        let vo_configured = self
            .mpv
            .get_property::<bool>("vo-configured")
            .unwrap_or(false);
        let core_idle = self.mpv.get_property::<bool>("core-idle").unwrap_or(true);
        let idle_active = self
            .mpv
            .get_property::<bool>("idle-active")
            .unwrap_or(false);

        if self.awaiting_stream {
            // Fallback guard if mpv already started decoding the exact requested path.
            if self.saw_start_file && path_matches && vo_configured && !core_idle {
                self.awaiting_stream = false;
                self.retry_attempts = 0;
                self.status = PlaybackStatus::Playing;
                self.needs_render.store(true, Ordering::Release);
            } else {
                let elapsed = self
                    .load_started_at
                    .map(|t| t.elapsed())
                    .unwrap_or(CONNECT_GRACE_PERIOD);
                if (idle_active && elapsed >= CONNECT_GRACE_PERIOD) || elapsed >= CONNECT_TIMEOUT {
                    self.schedule_retry_or_fail(req.channel, "No signal or connection timed out");
                }
            }
            return;
        }

        if vo_configured && path_matches {
            if self.status != PlaybackStatus::Playing {
                self.status = PlaybackStatus::Playing;
                self.retry_attempts = 0;
            }
            if let Ok(aspect) = self.mpv.get_property::<f64>("video-params/aspect")
                && aspect.is_finite()
                && aspect > 0.1
            {
                self.source_aspect = Some(aspect as f32);
            }
        } else if idle_active {
            self.schedule_retry_or_fail(req.channel, "Stream disconnected");
        }
    }

    fn ensure_render_context(&mut self) -> Result<(), String> {
        if self.render_ctx.is_some() {
            return Ok(());
        }

        let loader = self
            .get_proc_address
            .clone()
            .ok_or_else(|| "eframe did not provide an OpenGL get_proc_address loader".to_owned())?;

        // SAFETY: `self.mpv` is heap-allocated inside `Box<Mpv>` and `self.render_ctx` is
        // explicitly dropped before `self.mpv` in `Drop` and `destroy_gl`.
        let mpv_static: &'static Mpv = unsafe { &*(self.mpv.as_ref() as *const Mpv) };

        let mut render_ctx = mpv_static
            .create_render_context(vec![
                RenderParam::ApiType(RenderParamApiType::OpenGl),
                RenderParam::InitParams(OpenGLInitParams {
                    get_proc_address: mpv_get_proc_address,
                    ctx: GlProcCtx { loader },
                }),
            ])
            .map_err(|err| format!("failed to create mpv OpenGL render context: {err:?}"))?;

        let needs_render = Arc::clone(&self.needs_render);
        let standby = Arc::clone(&self.standby);
        let egui_ctx = self.egui_ctx.clone();
        render_ctx.set_update_callback(move || {
            needs_render.store(true, Ordering::Release);
            if !standby.load(Ordering::Acquire) {
                egui_ctx.request_repaint();
            }
        });

        self.render_ctx = Some(render_ctx);
        Ok(())
    }

    fn render_and_blit(
        &mut self,
        info: egui::PaintCallbackInfo,
        gl: &glow::Context,
        defer_resize: bool,
    ) {
        if self.current_request.is_none() {
            return;
        }

        if let Err(err) = self.ensure_render_context() {
            error!("{err}");
            self.status = PlaybackStatus::Failed(err);
            return;
        }

        let vp = info.viewport_in_pixels();
        let target_w = vp.width_px.max(1);
        let target_h = vp.height_px.max(1);

        let fbo_size_matches = self
            .fbo
            .as_ref()
            .is_some_and(|fbo| fbo.width == target_w && fbo.height == target_h);

        let mut fbo_recreated = false;
        let mut suspend_mpv_render = false;

        if self.fbo.is_none() {
            match unsafe { SlotFbo::create(gl, target_w, target_h) } {
                Ok(fbo) => {
                    self.fbo = Some(fbo);
                    fbo_recreated = true;
                }
                Err(err) => {
                    error!("{err}");
                    self.status = PlaybackStatus::Failed(err);
                    return;
                }
            }
        } else if !fbo_size_matches {
            if defer_resize {
                // While actively dragging a divider, keep the existing FBO and GPU-blit it smoothly.
                self.resize_deferred = true;
                self.pending_resize = None;
                suspend_mpv_render = true;
            } else if self.resize_deferred {
                // Drag just finished: reallocate once at the exact final size immediately.
                self.resize_deferred = false;
                self.pending_resize = None;
                if let Some(old_fbo) = self.fbo.take() {
                    unsafe { old_fbo.destroy(gl) };
                }
                match unsafe { SlotFbo::create(gl, target_w, target_h) } {
                    Ok(fbo) => {
                        self.fbo = Some(fbo);
                        fbo_recreated = true;
                    }
                    Err(err) => {
                        error!("{err}");
                        self.status = PlaybackStatus::Failed(err);
                        return;
                    }
                }
            } else {
                // Debounce continuous window/sidebar resizes so we only reallocate once settled.
                let now = Instant::now();
                let ready = match self.pending_resize {
                    Some((size, since)) if size == (target_w, target_h) => {
                        now.duration_since(since) >= RESIZE_DEBOUNCE
                    }
                    _ => {
                        self.pending_resize = Some(((target_w, target_h), now));
                        self.egui_ctx.request_repaint_after(RESIZE_DEBOUNCE);
                        false
                    }
                };

                if ready {
                    self.pending_resize = None;
                    if let Some(old_fbo) = self.fbo.take() {
                        unsafe { old_fbo.destroy(gl) };
                    }
                    match unsafe { SlotFbo::create(gl, target_w, target_h) } {
                        Ok(fbo) => {
                            self.fbo = Some(fbo);
                            fbo_recreated = true;
                        }
                        Err(err) => {
                            error!("{err}");
                            self.status = PlaybackStatus::Failed(err);
                            return;
                        }
                    }
                } else {
                    suspend_mpv_render = true;
                }
            }
        } else {
            self.resize_deferred = false;
            self.pending_resize = None;
            if defer_resize {
                // Even slots whose size did not change pause mpv drawing during divider drag for max UI fluidity.
                suspend_mpv_render = true;
            }
        }

        let Some(fbo) = self.fbo.as_ref() else {
            return;
        };
        let Some(render_ctx) = self.render_ctx.as_ref() else {
            return;
        };

        if !suspend_mpv_render && !self.standby.load(Ordering::Acquire) {
            let update_requested = self.needs_render.swap(false, Ordering::AcqRel);
            let mut should_draw_mpv = fbo_recreated && self.has_frame;

            if update_requested {
                match render_ctx.update() {
                    Ok(flags) => {
                        if (flags & mpv_render_update::Frame) != 0 {
                            should_draw_mpv = true;
                        }
                    }
                    Err(err) => {
                        debug!(?err, "mpv render_context.update returned error");
                    }
                }
            }

            if should_draw_mpv && !self.awaiting_stream {
                // `flip = true` maps video top-down coordinates to OpenGL bottom-up FBO coordinates.
                if let Err(err) =
                    render_ctx.render::<GlProcCtx>(fbo.gl_id(), fbo.width, fbo.height, true)
                {
                    debug!(?err, "mpv render failed");
                } else {
                    let vo_ready = self
                        .mpv
                        .get_property::<bool>("vo-configured")
                        .unwrap_or(false);
                    if vo_ready {
                        self.has_frame = true;
                        self.status = PlaybackStatus::Playing;
                    }
                }
            }
        }

        if self.has_frame {
            let clip = info.clip_rect_in_pixels();
            unsafe {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo.framebuffer));
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(
                    clip.left_px,
                    clip.from_bottom_px,
                    clip.width_px.max(0),
                    clip.height_px.max(0),
                );
                gl.blit_framebuffer(
                    0,
                    0,
                    fbo.width,
                    fbo.height,
                    vp.left_px,
                    vp.from_bottom_px,
                    vp.left_px + vp.width_px,
                    vp.from_bottom_px + vp.height_px,
                    glow::COLOR_BUFFER_BIT,
                    glow::LINEAR,
                );
                gl.disable(glow::SCISSOR_TEST);
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
        } else {
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
        }
    }

    fn destroy_gl(&mut self, gl: Option<&glow::Context>) {
        // Must destroy mpv OpenGL render context while the GL context is still current.
        let _ = self.render_ctx.take();
        if let (Some(fbo), Some(gl)) = (self.fbo.take(), gl) {
            unsafe { fbo.destroy(gl) };
        }
    }

    fn snapshot(&self) -> SlotSnapshot {
        SlotSnapshot {
            status: self.status.clone(),
            source_aspect: self.source_aspect,
            has_frame: self.has_frame,
        }
    }
}

pub struct MpvPlayerManager {
    egui_ctx: egui::Context,
    get_proc_address: Option<GlProcAddressFn>,
    slots: Vec<Arc<Mutex<SlotRuntime>>>,
    standby_flags: Vec<Arc<AtomicBool>>,
    needs_render_flags: Vec<Arc<AtomicBool>>,
    last_requests: Vec<Option<StreamRequest>>,
    init_error: Option<String>,
}

impl MpvPlayerManager {
    pub fn new(egui_ctx: egui::Context, get_proc_address: Option<GlProcAddressFn>) -> Self {
        Self {
            egui_ctx,
            get_proc_address,
            slots: Vec::new(),
            standby_flags: Vec::new(),
            needs_render_flags: Vec::new(),
            last_requests: Vec::new(),
            init_error: None,
        }
    }

    fn ensure_slot_count(&mut self, count: usize) {
        while self.slots.len() < count {
            match SlotRuntime::new(self.egui_ctx.clone(), self.get_proc_address.clone()) {
                Ok(runtime) => {
                    self.standby_flags.push(Arc::clone(&runtime.standby));
                    self.needs_render_flags.push(Arc::clone(&runtime.needs_render));
                    self.slots.push(Arc::new(Mutex::new(runtime)));
                }
                Err(err) => {
                    error!("{err}");
                    self.init_error = Some(err);
                    break;
                }
            }
        }
    }

    pub fn sync_slots(&mut self, requests: &[Option<StreamRequest>]) {
        if self.last_requests.as_slice() == requests {
            return;
        }
        self.last_requests = requests.to_vec();

        let needed = requests
            .iter()
            .enumerate()
            .rev()
            .find_map(|(idx, req)| req.as_ref().map(|_| idx + 1))
            .unwrap_or(0);
        self.ensure_slot_count(needed);

        for (idx, slot_arc) in self.slots.iter().enumerate() {
            let desired = requests.get(idx).and_then(|r| r.as_ref());
            let Ok(mut slot) = slot_arc.lock() else {
                continue;
            };

            match (slot.current_request.as_ref(), desired) {
                (Some(current), Some(target)) if current.url == target.url => {
                    // Same stream is already active; keep playing seamlessly.
                }
                (_, Some(target)) => {
                    slot.load_stream(target.clone(), true);
                }
                (Some(_), None) => {
                    slot.stop_stream();
                }
                (None, None) => {}
            }
        }
    }

    pub fn reconnect_all(&mut self) {
        for slot_arc in &self.slots {
            if let Ok(mut slot) = slot_arc.lock()
                && let Some(req) = slot.current_request.clone()
            {
                slot.load_stream(req, true);
            }
        }
    }

    pub fn reconnect_slot(&mut self, slot_idx: usize) {
        if let Some(slot_arc) = self.slots.get(slot_idx)
            && let Ok(mut slot) = slot_arc.lock()
            && let Some(req) = slot.current_request.clone()
        {
            slot.load_stream(req, true);
        }
    }

    pub fn take_snapshot(&self, slot_idx: usize, dest_path: &Path) -> Result<(), String> {
        let Some(slot_arc) = self.slots.get(slot_idx) else {
            return Err("Camera slot is not active".to_owned());
        };
        let slot = slot_arc
            .lock()
            .map_err(|_| "Failed to lock camera slot".to_owned())?;
        if !slot.has_frame {
            return Err("No video frame available yet".to_owned());
        }
        let path_str = dest_path
            .to_str()
            .ok_or_else(|| "Snapshot path is not valid UTF-8".to_owned())?;
        slot.mpv
            .command("screenshot-to-file", &[path_str, "video"])
            .map_err(|err| format!("libmpv screenshot failed: {err}"))
    }

    pub fn set_slot_standby(&mut self, slot_idx: usize, standby: bool) {
        if let Some(flag) = self.standby_flags.get(slot_idx) {
            let prev = flag.swap(standby, Ordering::AcqRel);
            if prev && !standby {
                if let Some(nr) = self.needs_render_flags.get(slot_idx) {
                    nr.store(true, Ordering::Release);
                }
                self.egui_ctx.request_repaint();
            }
        }
    }

    pub fn set_all_standby(&mut self, standby: bool) {
        let mut woke_any = false;
        for (idx, flag) in self.standby_flags.iter().enumerate() {
            let prev = flag.swap(standby, Ordering::AcqRel);
            if prev && !standby {
                if let Some(nr) = self.needs_render_flags.get(idx) {
                    nr.store(true, Ordering::Release);
                }
                woke_any = true;
            }
        }
        if woke_any {
            self.egui_ctx.request_repaint();
        }
    }

    pub fn poll(&mut self) {
        for slot_arc in &self.slots {
            if let Ok(mut slot) = slot_arc.lock() {
                slot.poll();
            }
        }
    }

    pub fn slot_snapshot(&self, slot_idx: usize) -> SlotSnapshot {
        if let Some(err) = &self.init_error {
            return SlotSnapshot {
                status: PlaybackStatus::Failed(err.clone()),
                source_aspect: None,
                has_frame: false,
            };
        }

        self.slots
            .get(slot_idx)
            .and_then(|s| s.lock().ok().map(|guard| guard.snapshot()))
            .unwrap_or_default()
    }

    pub fn paint_slot(
        &self,
        painter: &egui::Painter,
        slot_idx: usize,
        video_rect: egui::Rect,
        defer_resize: bool,
    ) {
        let Some(slot_arc) = self.slots.get(slot_idx) else {
            return;
        };
        let slot_arc = Arc::clone(slot_arc);

        let callback = egui_glow::CallbackFn::new(move |info, glow_painter| {
            if let Ok(mut slot) = slot_arc.lock() {
                slot.render_and_blit(info, glow_painter.gl(), defer_resize);
            }
        });

        painter.add(egui::PaintCallback {
            rect: video_rect,
            callback: Arc::new(callback),
        });
    }

    pub fn shutdown(&mut self, gl: Option<&glow::Context>) {
        for slot_arc in &self.slots {
            if let Ok(mut slot) = slot_arc.lock() {
                slot.destroy_gl(gl);
            }
        }
        self.slots.clear();
    }
}
