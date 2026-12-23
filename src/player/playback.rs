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
use libmpv2::render::{
    OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType, mpv_render_update,
};
use tracing::{debug, error, info, warn};

use super::{GlProcAddressFn, PlaybackStatus, PlaybackTelemetry, ensure_c_numeric_locale};

const RESIZE_DEBOUNCE: Duration = Duration::from_millis(100);
const LOAD_TIMEOUT: Duration = Duration::from_secs(12);

struct GlProcCtx {
    loader: GlProcAddressFn,
}

fn mpv_get_proc_address(ctx: &GlProcCtx, name: &str) -> *mut c_void {
    match CString::new(name) {
        Ok(cname) => (ctx.loader)(&cname) as *mut c_void,
        Err(_) => std::ptr::null_mut(),
    }
}

struct PlaybackFbo {
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    width: i32,
    height: i32,
}

impl PlaybackFbo {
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
                return Err(format!(
                    "incomplete playback OpenGL framebuffer (status 0x{status:x})"
                ));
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

struct PlaybackRuntime {
    // Dropped first!
    render_ctx: Option<RenderContext<'static>>,
    fbo: Option<PlaybackFbo>,
    mpv: Box<Mpv>,

    needs_render: Arc<AtomicBool>,
    render_suspended: Arc<AtomicBool>,
    egui_ctx: egui::Context,
    get_proc_address: Option<GlProcAddressFn>,

    current_url: Option<String>,
    status: PlaybackStatus,
    paused: bool,
    muted: bool,
    speed: f64,
    time_pos: f64,
    duration: f64,
    expected_duration: f64,
    duration_finalized: bool,
    cache_end_secs: f64,
    source_aspect: Option<f32>,
    has_frame: bool,
    awaiting_stream: bool,
    saw_start_file: bool,
    eof_signaled: bool,
    eof_pending_event: bool,
    load_started_at: Option<Instant>,
    pending_resize: Option<((i32, i32), Instant)>,
}

// SAFETY: Accessed exclusively through its `Mutex`; all GL calls happen on the eframe GL thread.
unsafe impl Send for PlaybackRuntime {}

impl Drop for PlaybackRuntime {
    fn drop(&mut self) {
        let _ = self.render_ctx.take();
    }
}

impl PlaybackRuntime {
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
            init.set_option("keep-open", "yes")?;
            init.set_option("terminal", "no")?;
            init.set_option("osc", "no")?;
            init.set_option("osd-level", 0i64)?;
            init.set_option("input-default-bindings", "no")?;
            init.set_option("input-vo-keyboard", "no")?;
            init.set_option("mute", "yes")?;
            init.set_option("cache", "yes")?;
            init.set_option("demuxer-max-bytes", "128MiB")?;
            init.set_option("demuxer-max-back-bytes", "64MiB")?;
            init.set_option("demuxer-readahead-secs", 120.0f64)?;
            init.set_option("video-timing-offset", 0.0f64)?;
            init.set_option("demuxer-lavf-o", "rtsp_transport=tcp,stimeout=10000000")?;
            Ok(())
        })
        .map_err(|err| format!("failed to initialize playback libmpv: {err:?}"))?;

        Ok(Self {
            render_ctx: None,
            fbo: None,
            mpv: Box::new(mpv),
            needs_render: Arc::new(AtomicBool::new(false)),
            render_suspended: Arc::new(AtomicBool::new(false)),
            egui_ctx,
            get_proc_address,
            current_url: None,
            status: PlaybackStatus::Idle,
            paused: false,
            muted: true,
            speed: 1.0,
            time_pos: 0.0,
            duration: 0.0,
            expected_duration: 0.0,
            duration_finalized: false,
            cache_end_secs: 0.0,
            source_aspect: None,
            has_frame: false,
            awaiting_stream: false,
            saw_start_file: false,
            eof_signaled: false,
            eof_pending_event: false,
            load_started_at: None,
            pending_resize: None,
        })
    }

    fn drain_events(&mut self) {
        while self.mpv.wait_event(0.0).is_some() {}
    }

    fn path_matches(&self, expected: &str) -> bool {
        self.mpv
            .get_property::<String>("path")
            .map(|p| p == expected)
            .unwrap_or(false)
    }

    fn load(
        &mut self,
        url: String,
        expected_duration: f64,
        http_cookie: Option<String>,
        start_offset_secs: f64,
    ) {
        info!(
            is_http = http_cookie.is_some(),
            start_offset_secs,
            "Loading recording playback stream"
        );
        self.drain_events();
        self.current_url = Some(url.clone());
        self.status = PlaybackStatus::Connecting;
        self.paused = false;
        self.time_pos = start_offset_secs.max(0.0);
        self.expected_duration = expected_duration.max(1.0);
        self.duration = self.expected_duration;
        self.duration_finalized = false;
        self.cache_end_secs = 0.0;
        self.source_aspect = None;
        self.has_frame = false;
        self.awaiting_stream = true;
        self.saw_start_file = false;
        self.eof_signaled = false;
        self.eof_pending_event = false;
        self.load_started_at = Some(Instant::now());

        if let Some(cookie) = http_cookie {
            let header = format!("Cookie: {cookie}");
            let _ = self.mpv.set_property("http-header-fields", header);
        } else {
            let _ = self.mpv.set_property("http-header-fields", "");
        }

        if start_offset_secs > 0.5 {
            let start_str = format!("+{start_offset_secs:.2}");
            let _ = self.mpv.set_property("start", start_str);
        } else {
            let _ = self.mpv.set_property("start", "none");
        }

        let _ = self.mpv.set_property("pause", false);
        let _ = self.mpv.set_property("speed", self.speed);
        let _ = self.mpv.set_property("mute", self.muted);

        if let Err(err) = self.mpv.command("loadfile", &[&url, "replace"]) {
            error!(%err, "playback loadfile failed");
            self.status = PlaybackStatus::Failed(format!("Playback failed: {err}"));
            self.awaiting_stream = false;
        }
        self.egui_ctx.request_repaint();
    }

    fn stop(&mut self) {
        if self.current_url.is_some() {
            debug!("Stopping recording playback");
            let _ = self.mpv.command("stop", &[]);
        }
        self.drain_events();
        self.current_url = None;
        self.status = PlaybackStatus::Idle;
        self.paused = false;
        self.time_pos = 0.0;
        self.duration = 0.0;
        self.expected_duration = 0.0;
        self.duration_finalized = false;
        self.cache_end_secs = 0.0;
        self.source_aspect = None;
        self.has_frame = false;
        self.awaiting_stream = false;
        self.saw_start_file = false;
        self.eof_signaled = false;
        self.eof_pending_event = false;
        self.load_started_at = None;
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        let _ = self.mpv.set_property("pause", paused);
        if !paused {
            self.eof_signaled = false;
        }
        self.egui_ctx.request_repaint();
    }

    fn set_speed(&mut self, speed: f64) {
        let clamped = speed.clamp(0.25, 16.0);
        self.speed = clamped;
        let _ = self.mpv.set_property("speed", clamped);
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        let _ = self.mpv.set_property("mute", muted);
    }

    #[allow(dead_code)]
    fn seek_relative(&mut self, delta_secs: f64) {
        if self.current_url.is_none() {
            return;
        }
        let arg = format!("{delta_secs:.2}");
        let _ = self.mpv.command("seek", &[&arg, "relative"]);
        self.eof_signaled = false;
        self.needs_render.store(true, Ordering::Release);
        self.egui_ctx.request_repaint();
    }

    fn seek_absolute(&mut self, pos_secs: f64) {
        if self.current_url.is_none() {
            return;
        }
        let clamped = pos_secs.max(0.0);
        let arg = format!("{clamped:.2}");
        let _ = self.mpv.command("seek", &[&arg, "absolute"]);
        self.time_pos = clamped;
        self.eof_signaled = false;
        self.needs_render.store(true, Ordering::Release);
        self.egui_ctx.request_repaint();
    }

    fn poll(&mut self) {
        let Some(url) = self.current_url.clone() else {
            self.drain_events();
            return;
        };

        while let Some(ev) = self.mpv.wait_event(0.0) {
            match ev {
                Ok(Event::StartFile | Event::FileLoaded | Event::VideoReconfig) => {
                    if self.path_matches(&url) {
                        self.saw_start_file = true;
                    }
                }
                Ok(Event::PlaybackRestart) => {
                    if self.path_matches(&url) {
                        self.saw_start_file = true;
                        self.awaiting_stream = false;
                        self.status = PlaybackStatus::Playing;
                        self.needs_render.store(true, Ordering::Release);
                        self.egui_ctx.request_repaint();
                    }
                }
                Ok(Event::EndFile(reason)) => {
                    let is_current = self.saw_start_file || !self.awaiting_stream;
                    if is_current && reason == mpv_end_file_reason::Error {
                        warn!("Playback stream ended with error");
                        self.awaiting_stream = false;
                        self.has_frame = false;
                        self.status =
                            PlaybackStatus::Failed("Failed to open recording via RTSP".to_owned());
                        return;
                    } else if is_current && reason == mpv_end_file_reason::Eof {
                        if !self.eof_signaled {
                            self.eof_signaled = true;
                            self.eof_pending_event = true;
                        }
                    }
                }
                _ => {}
            }
        }

        let path_ok = self.path_matches(&url);
        let vo_configured = self
            .mpv
            .get_property::<bool>("vo-configured")
            .unwrap_or(false);

        if self.awaiting_stream {
            if self.saw_start_file && path_ok && vo_configured {
                self.awaiting_stream = false;
                self.status = PlaybackStatus::Playing;
                self.needs_render.store(true, Ordering::Release);
            } else if self
                .load_started_at
                .is_some_and(|t| t.elapsed() >= LOAD_TIMEOUT)
            {
                self.awaiting_stream = false;
                self.status = PlaybackStatus::Failed("Timed out opening recording".to_owned());
            }
            return;
        }

        if path_ok && vo_configured {
            if self.status != PlaybackStatus::Playing {
                self.status = PlaybackStatus::Playing;
            }
            if let Ok(pos) = self.mpv.get_property::<f64>("time-pos")
                && pos.is_finite()
                && pos >= 0.0
            {
                self.time_pos = pos;
                if pos > self.duration {
                    self.duration = pos;
                }
            }
            if let Ok(cache_end) = self.mpv.get_property::<f64>("demuxer-cache-time")
                && cache_end.is_finite()
                && cache_end >= 0.0
            {
                self.cache_end_secs = cache_end;
            }
            // The `dhav` container has no upfront duration header, so FFmpeg's live duration
            // estimate oscillates while HTTP buffering is still in progress. Keep the known
            // `expected_duration` rock-steady until the demuxer cache becomes idle (download done).
            if !self.duration_finalized {
                let cache_idle = self
                    .mpv
                    .get_property::<bool>("demuxer-cache-idle")
                    .unwrap_or(false);
                if cache_idle
                    && self.cache_end_secs > 0.5
                    && let Ok(dur) = self.mpv.get_property::<f64>("duration")
                    && dur.is_finite()
                    && dur > 0.5
                {
                    self.duration = dur.max(self.time_pos);
                    self.duration_finalized = true;
                }
            }
            if let Ok(paused) = self.mpv.get_property::<bool>("pause") {
                self.paused = paused;
            }
            if let Ok(aspect) = self.mpv.get_property::<f64>("video-params/aspect")
                && aspect.is_finite()
                && aspect > 0.1
            {
                self.source_aspect = Some(aspect as f32);
            }
            if let Ok(eof) = self.mpv.get_property::<bool>("eof-reached")
                && eof
                && !self.eof_signaled
            {
                self.eof_signaled = true;
                self.eof_pending_event = true;
            }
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

        // SAFETY: `self.mpv` is boxed on the heap and `self.render_ctx` is dropped strictly before `self.mpv`.
        let mpv_static: &'static Mpv = unsafe { &*(self.mpv.as_ref() as *const Mpv) };

        let mut render_ctx = mpv_static
            .create_render_context(vec![
                RenderParam::ApiType(RenderParamApiType::OpenGl),
                RenderParam::InitParams(OpenGLInitParams {
                    get_proc_address: mpv_get_proc_address,
                    ctx: GlProcCtx { loader },
                }),
            ])
            .map_err(|err| format!("failed to create playback mpv GL context: {err:?}"))?;

        let needs_render = Arc::clone(&self.needs_render);
        let render_suspended = Arc::clone(&self.render_suspended);
        let egui_ctx = self.egui_ctx.clone();
        render_ctx.set_update_callback(move || {
            needs_render.store(true, Ordering::Release);
            if !render_suspended.load(Ordering::Acquire) {
                egui_ctx.request_repaint();
            }
        });

        self.render_ctx = Some(render_ctx);
        Ok(())
    }

    fn render_and_blit(&mut self, info: egui::PaintCallbackInfo, gl: &glow::Context) {
        if self.current_url.is_none() {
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
            match unsafe { PlaybackFbo::create(gl, target_w, target_h) } {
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
                match unsafe { PlaybackFbo::create(gl, target_w, target_h) } {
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
        } else {
            self.pending_resize = None;
        }

        let Some(fbo) = self.fbo.as_ref() else {
            return;
        };
        let Some(render_ctx) = self.render_ctx.as_ref() else {
            return;
        };

        if !suspend_mpv_render {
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
                        debug!(?err, "playback mpv render_context.update error");
                    }
                }
            }

            if should_draw_mpv && !self.awaiting_stream {
                if let Err(err) =
                    render_ctx.render::<GlProcCtx>(fbo.gl_id(), fbo.width, fbo.height, true)
                {
                    debug!(?err, "playback mpv render failed");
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
        let _ = self.render_ctx.take();
        if let (Some(fbo), Some(gl)) = (self.fbo.take(), gl) {
            unsafe { fbo.destroy(gl) };
        }
    }

    fn telemetry(&self) -> PlaybackTelemetry {
        PlaybackTelemetry {
            status: self.status.clone(),
            paused: self.paused,
            muted: self.muted,
            speed: self.speed,
            time_pos: self.time_pos,
            duration: self.duration,
            cache_end_secs: self.cache_end_secs,
            source_aspect: self.source_aspect,
            has_frame: self.has_frame,
        }
    }
}

pub struct MpvPlaybackPlayer {
    egui_ctx: egui::Context,
    get_proc_address: Option<GlProcAddressFn>,
    runtime: Option<Arc<Mutex<PlaybackRuntime>>>,
    init_error: Option<String>,
}

impl MpvPlaybackPlayer {
    pub fn new(egui_ctx: egui::Context, get_proc_address: Option<GlProcAddressFn>) -> Self {
        Self {
            egui_ctx,
            get_proc_address,
            runtime: None,
            init_error: None,
        }
    }

    fn ensure_runtime(&mut self) -> Option<Arc<Mutex<PlaybackRuntime>>> {
        if self.runtime.is_none() && self.init_error.is_none() {
            match PlaybackRuntime::new(self.egui_ctx.clone(), self.get_proc_address.clone()) {
                Ok(rt) => self.runtime = Some(Arc::new(Mutex::new(rt))),
                Err(err) => {
                    error!("{err}");
                    self.init_error = Some(err);
                }
            }
        }
        self.runtime.clone()
    }

    pub fn load(
        &mut self,
        url: String,
        expected_duration: f64,
        http_cookie: Option<String>,
        start_offset_secs: f64,
    ) {
        if let Some(rt) = self.ensure_runtime()
            && let Ok(mut guard) = rt.lock()
        {
            guard.load(url, expected_duration, http_cookie, start_offset_secs);
        }
    }

    pub fn stop(&mut self) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            guard.stop();
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            guard.set_paused(paused);
        }
    }

    pub fn toggle_pause(&mut self) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            let next = !guard.paused;
            guard.set_paused(next);
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        if let Some(rt) = self.ensure_runtime()
            && let Ok(mut guard) = rt.lock()
        {
            guard.set_speed(speed);
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        if let Some(rt) = self.ensure_runtime()
            && let Ok(mut guard) = rt.lock()
        {
            guard.set_muted(muted);
        }
    }

    #[allow(dead_code)]
    pub fn seek_relative(&mut self, delta_secs: f64) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            guard.seek_relative(delta_secs);
        }
    }

    pub fn seek_absolute(&mut self, pos_secs: f64) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            guard.seek_absolute(pos_secs);
        }
    }

    pub fn set_render_suspended(&mut self, suspended: bool) {
        if let Some(rt) = &self.runtime
            && let Ok(guard) = rt.lock()
        {
            let prev = guard.render_suspended.swap(suspended, Ordering::AcqRel);
            if prev && !suspended && guard.current_url.is_some() {
                guard.needs_render.store(true, Ordering::Release);
                guard.egui_ctx.request_repaint();
            }
        }
    }

    pub fn poll(&mut self) {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            guard.poll();
        }
    }

    pub fn take_reached_eof(&mut self) -> bool {
        if let Some(rt) = &self.runtime
            && let Ok(mut guard) = rt.lock()
        {
            let was = guard.eof_pending_event;
            guard.eof_pending_event = false;
            return was;
        }
        false
    }

    pub fn telemetry(&self) -> PlaybackTelemetry {
        if let Some(err) = &self.init_error {
            return PlaybackTelemetry {
                status: PlaybackStatus::Failed(err.clone()),
                ..Default::default()
            };
        }
        self.runtime
            .as_ref()
            .and_then(|rt| rt.lock().ok().map(|g| g.telemetry()))
            .unwrap_or_default()
    }

    pub fn paint(&self, painter: &egui::Painter, video_rect: egui::Rect) {
        let Some(rt) = self.runtime.as_ref() else {
            return;
        };
        let rt = Arc::clone(rt);
        let callback = egui_glow::CallbackFn::new(move |info, glow_painter| {
            if let Ok(mut guard) = rt.lock() {
                guard.render_and_blit(info, glow_painter.gl());
            }
        });
        painter.add(egui::PaintCallback {
            rect: video_rect,
            callback: Arc::new(callback),
        });
    }

    pub fn take_snapshot(&self, dest_path: &Path) -> Result<(), String> {
        let Some(rt) = self.runtime.as_ref() else {
            return Err("No recording is currently playing".to_owned());
        };
        let guard = rt
            .lock()
            .map_err(|_| "Failed to lock playback player".to_owned())?;
        if !guard.has_frame {
            return Err("No video frame available yet".to_owned());
        }
        let path_str = dest_path
            .to_str()
            .ok_or_else(|| "Snapshot path is not valid UTF-8".to_owned())?;
        guard
            .mpv
            .command("screenshot-to-file", &[path_str, "video"])
            .map_err(|err| format!("libmpv screenshot failed: {err}"))
    }

    pub fn shutdown(&mut self, gl: Option<&glow::Context>) {
        if let Some(rt) = self.runtime.take()
            && let Ok(mut guard) = rt.lock()
        {
            guard.destroy_gl(gl);
        }
    }
}
