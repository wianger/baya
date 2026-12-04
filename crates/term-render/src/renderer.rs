//! A terminal view's render thread (design §9). It owns the fonts, atlas,
//! layout and the drawing target; everything reaches it as a message, so
//! the caller never waits on drawing, except to take the window back:
//! [`Renderer::detach`] returns only once the thread has let go of it.
//!
//! The target is tried in order: Vulkan, then GLES (both through wgpu),
//! then the CPU picture handed out as [`Picture`]s for a Canvas to show.
//! Each step that fails says why, for the diagnostics page.

#![expect(
    clippy::cast_precision_loss,
    reason = "view pixels stay far below 2^23"
)]

use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_reducer::Screen;

use crate::atlas::{Atlas, AtlasStats};
use crate::color::Theme;
use crate::cpu::{Canvas, Picture, Place};
use crate::font::{BadFont, Bundled, Fallback, Fonts};
use crate::gpu::{AtlasLimits, Gpu, Transform};
use crate::layout::{Changed, Layout, Overlay, Tools};
use crate::raster::Raster;
use crate::view::{self, View};

/// A native window and its display, as wgpu needs both.
pub trait NativeWindow:
    wgpu::rwh::HasWindowHandle + wgpu::rwh::HasDisplayHandle + std::fmt::Debug + Send + Sync + 'static
{
}

impl<T> NativeWindow for T where
    T: wgpu::rwh::HasWindowHandle
        + wgpu::rwh::HasDisplayHandle
        + std::fmt::Debug
        + Send
        + Sync
        + 'static
{
}

/// A native window to draw into; the thread holds it only while attached.
pub type Window = Arc<dyn NativeWindow>;

/// What draws the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    Vulkan,
    Gles,
    /// On the CPU, shown by a Canvas.
    Canvas,
}

/// A backend that could not be used, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub backend: Backend,
    pub why: String,
}

/// What the diagnostics page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// `None` until a backend is chosen.
    pub backend: Option<Backend>,
    /// The GPU and its driver, as the backend names them.
    pub adapter: String,
    pub failures: Vec<Failure>,
    pub atlas: AtlasStats,
    pub frames: u64,
    pub last_frame_us: u64,
    pub surface: (u32, u32),
    pub grid: (u16, u16),
    pub cell: (u32, u32),
    pub font_px: u32,
}

/// What the person chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The font size, in device pixels per em.
    pub font_px: u32,
    pub theme: Theme,
    /// Backends turned off on the diagnostics page, to try the next.
    pub disabled: Vec<Backend>,
}

/// What the thread tells its owner.
pub trait Events: Send + Sync + 'static {
    /// A backend was chosen, or every GPU one failed and the owner must
    /// show a Canvas and call [`Renderer::canvas`].
    fn backend(&self, diagnostics: Diagnostics);
    /// A new picture, for the Canvas backend.
    fn picture(&self, picture: Picture);
}

enum Cmd {
    Attach { window: Window, size: (u32, u32) },
    Canvas { size: (u32, u32) },
    Resize { size: (u32, u32) },
    Detach { done: mpsc::Sender<()> },
    Screen(Arc<Screen>),
    Preedit(String),
    Focus(bool),
    Pinch { scale: f32, x: f32, y: f32 },
    PinchEnd,
    Pan { dx: f32, dy: f32 },
    Settings(Settings),
    Stop,
}

#[derive(Default)]
struct Shared {
    diagnostics: Diagnostics,
    /// The person's cell size: what a takeover sizes the host's grid by.
    cell: (u32, u32),
}

/// A terminal view's renderer.
pub struct Renderer {
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Renderer {
    /// A renderer with its thread started, nothing attached yet.
    ///
    /// # Errors
    /// A bundled font does not open.
    ///
    /// # Panics
    /// The system cannot start a thread.
    pub fn new(
        bundled: &Bundled,
        fallback: Box<dyn Fallback>,
        settings: Settings,
        events: Arc<dyn Events>,
    ) -> Result<Self, BadFont> {
        let fonts = Fonts::new(bundled, fallback, settings.font_px)?;
        let m = fonts.metrics;
        let shared = Arc::new(Mutex::new(Shared {
            diagnostics: Diagnostics::default(),
            cell: (m.cell_w, m.cell_h),
        }));
        let (tx, rx) = mpsc::channel();
        let worker = Worker::new(fonts, settings, events, Arc::clone(&shared));
        let thread = std::thread::Builder::new()
            .name("term-render".to_owned())
            .spawn(move || worker.run(&rx))
            .expect("the render thread starts");
        Ok(Self {
            tx,
            shared,
            thread: Some(thread),
        })
    }

    fn send(&self, cmd: Cmd) {
        // The thread only stops when the renderer is dropped.
        let _ = self.tx.send(cmd);
    }

    /// Draw into `window`, `width`×`height` pixels.
    pub fn attach(&self, window: Window, width: u32, height: u32) {
        self.send(Cmd::Attach {
            window,
            size: (width, height),
        });
    }

    /// Draw pictures for a Canvas `width`×`height` pixels.
    pub fn canvas(&self, width: u32, height: u32) {
        self.send(Cmd::Canvas {
            size: (width, height),
        });
    }

    /// The window or canvas is now this big.
    pub fn resize(&self, width: u32, height: u32) {
        self.send(Cmd::Resize {
            size: (width, height),
        });
    }

    /// Lets go of the window; returns once the thread no longer holds it.
    pub fn detach(&self) {
        let (done, wait) = mpsc::channel();
        self.send(Cmd::Detach { done });
        let _ = wait.recv();
    }

    pub fn screen(&self, screen: Arc<Screen>) {
        self.send(Cmd::Screen(screen));
    }

    /// Text the keyboard is composing, shown at the cursor.
    pub fn preedit(&self, text: String) {
        self.send(Cmd::Preedit(text));
    }

    pub fn focus(&self, focused: bool) {
        self.send(Cmd::Focus(focused));
    }

    /// A pinch under way: `scale` since it began, fingers at `x`, `y`.
    pub fn pinch(&self, scale: f32, x: f32, y: f32) {
        self.send(Cmd::Pinch { scale, x, y });
    }

    /// The pinch ended: glyphs are drawn again at the size it reached.
    pub fn pinch_end(&self) {
        self.send(Cmd::PinchEnd);
    }

    pub fn pan(&self, dx: f32, dy: f32) {
        self.send(Cmd::Pan { dx, dy });
    }

    pub fn settings(&self, settings: Settings) {
        self.send(Cmd::Settings(settings));
    }

    /// The grid a view `width`×`height` pixels holds at the person's size.
    #[must_use]
    pub fn grid_for(&self, width: u32, height: u32) -> (u16, u16) {
        let (w, h) = lock(&self.shared).cell;
        let fit =
            |size: u32, cell: u32| u16::try_from(size / cell.max(1)).unwrap_or(u16::MAX).max(1);
        (fit(width, w), fit(height, h))
    }

    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        lock(&self.shared).diagnostics.clone()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.send(Cmd::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A GPU backend in use.
struct GpuTarget {
    backend: Backend,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    gpu: Gpu,
    surface: Option<(wgpu::Surface<'static>, wgpu::SurfaceConfiguration)>,
    /// Set by wgpu when the device fails behind our back.
    broken: Arc<Mutex<Option<String>>>,
}

enum Target {
    None,
    Gpu(Box<GpuTarget>),
    Canvas(Canvas),
}

/// Blink phase length.
const BLINK: Duration = Duration::from_millis(600);
/// Between the frames drawn after a window appears or changes size.
const SETTLE: Duration = Duration::from_millis(16);
/// How many: the swap that resizes, and one more to be sure it is shown.
const SETTLE_FRAMES: u8 = 2;

struct Worker {
    fonts: Fonts,
    raster: Raster,
    atlas: Atlas,
    layout: Layout,
    settings: Settings,
    events: Arc<dyn Events>,
    shared: Arc<Mutex<Shared>>,
    screen: Option<Arc<Screen>>,
    overlay: Overlay,
    view: View,
    target: Target,
    window: Option<Window>,
    size: (u32, u32),
    blink_since: Instant,
    dirty: bool,
    /// Frames still to draw after a new or resized window, a frame apart:
    /// an EGL surface takes its new size only at the next swap, so the
    /// first frame can reach the screen at the old size, or not at all.
    settle: u8,
    /// The whole picture must be drawn again (another size, place, target).
    all: bool,
    follow: bool,
    failures: Vec<Failure>,
    /// Backends that failed while drawing: never tried again.
    lost: Vec<Backend>,
    frames: u64,
    last_frame_us: u64,
}

/// What the CPU target's pages may hold.
const CANVAS_ATLAS: AtlasLimits = AtlasLimits {
    side: 2048,
    masks: 4,
    colors: 2,
};

impl Worker {
    fn new(
        fonts: Fonts,
        settings: Settings,
        events: Arc<dyn Events>,
        shared: Arc<Mutex<Shared>>,
    ) -> Self {
        let m = fonts.metrics;
        Self {
            fonts,
            raster: Raster::new(),
            atlas: Atlas::new(
                CANVAS_ATLAS.side,
                CANVAS_ATLAS.masks,
                CANVAS_ATLAS.colors,
                (m.cell_w, m.cell_h),
            ),
            layout: Layout::default(),
            settings,
            events,
            shared,
            screen: None,
            overlay: Overlay {
                focused: false,
                blink_on: true,
                preedit: String::new(),
            },
            view: View::default(),
            target: Target::None,
            window: None,
            size: (0, 0),
            blink_since: Instant::now(),
            dirty: false,
            settle: 0,
            all: true,
            follow: false,
            failures: Vec::new(),
            lost: Vec::new(),
            frames: 0,
            last_frame_us: 0,
        }
    }

    fn run(mut self, rx: &mpsc::Receiver<Cmd>) {
        loop {
            let due = if self.settle > 0 {
                Some(Instant::now() + SETTLE)
            } else {
                self.blink_due()
            };
            let first = match due {
                Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => return,
                },
            };
            match first {
                Some(cmd) => {
                    if !self.handle(cmd) {
                        return;
                    }
                }
                None if self.settle > 0 => {
                    self.settle -= 1;
                    self.all = true;
                    self.dirty = true;
                }
                None => self.blink(),
            }
            // Everything already waiting, then one frame for all of it.
            while let Ok(cmd) = rx.try_recv() {
                if !self.handle(cmd) {
                    return;
                }
            }
            if self.dirty {
                self.frame();
            }
        }
    }

    /// When the blinking cursor next changes phase, if it blinks.
    fn blink_due(&self) -> Option<Instant> {
        let screen = self.screen.as_ref()?;
        let blinks = screen.cursor.visible
            && screen.cursor.blinking
            && self.overlay.focused
            && self.overlay.preedit.is_empty();
        if !blinks || matches!(self.target, Target::None) {
            return None;
        }
        let phases = self.blink_since.elapsed().as_millis() / BLINK.as_millis() + 1;
        Some(self.blink_since + BLINK * u32::try_from(phases).unwrap_or(u32::MAX))
    }

    fn blink(&mut self) {
        let phases = self.blink_since.elapsed().as_millis() / BLINK.as_millis();
        self.overlay.blink_on = phases.is_multiple_of(2);
        self.dirty = true;
    }

    /// Shown, and blinking from the start: the cursor moved or text came.
    fn wake_blink(&mut self) {
        self.blink_since = Instant::now();
        self.overlay.blink_on = true;
    }

    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Attach { window, size } => {
                self.size = size;
                self.settle = SETTLE_FRAMES;
                self.window = Some(window);
                if !self.reattach() {
                    self.target = Target::None;
                    self.open_gpu();
                }
                self.all = true;
            }
            Cmd::Canvas { size } => {
                self.size = size;
                self.window = None;
                self.target = Target::Canvas(Canvas::new(size.0, size.1, CANVAS_ATLAS.side));
                self.restart_atlas(CANVAS_ATLAS);
                self.announce(Backend::Canvas, "the CPU".to_owned());
            }
            Cmd::Resize { size } => {
                self.size = size;
                self.settle = SETTLE_FRAMES;
                match &mut self.target {
                    Target::Gpu(gpu) => {
                        if let Some((surface, config)) = &mut gpu.surface {
                            config.width = size.0.max(1);
                            config.height = size.1.max(1);
                            surface.configure(&gpu.gpu.device, config);
                        }
                    }
                    Target::Canvas(canvas) => canvas.resize(size.0, size.1),
                    Target::None => {}
                }
                self.all = true;
            }
            Cmd::Detach { done } => {
                if let Target::Gpu(gpu) = &mut self.target {
                    gpu.surface = None;
                }
                self.window = None;
                let _ = done.send(());
            }
            Cmd::Screen(screen) => {
                let moved = self.screen.as_ref().is_none_or(|old| {
                    (old.cursor.col, old.cursor.row) != (screen.cursor.col, screen.cursor.row)
                });
                if moved {
                    self.follow = true;
                    self.wake_blink();
                }
                self.screen = Some(screen);
            }
            Cmd::Preedit(text) => {
                self.overlay.preedit = text;
                self.follow = true;
                self.wake_blink();
            }
            Cmd::Focus(focused) => {
                self.overlay.focused = focused;
                self.wake_blink();
            }
            Cmd::Pinch { scale, x, y } => self.view.pinch = Some((scale, x, y)),
            Cmd::PinchEnd => self.end_pinch(),
            Cmd::Pan { dx, dy } => {
                self.view.x += dx;
                self.view.y += dy;
                self.all = true;
            }
            Cmd::Settings(settings) => {
                if settings.theme != self.settings.theme {
                    self.layout.invalidate();
                    self.all = true;
                }
                let m = self.fonts.metrics_at(settings.font_px);
                lock(&self.shared).cell = (m.cell_w, m.cell_h);
                self.settings = settings;
            }
            Cmd::Stop => return false,
        }
        self.dirty = true;
        true
    }

    /// A window again for the GPU already open (back from the background):
    /// only the surface is new, the atlas pages are still there.
    fn reattach(&mut self) -> bool {
        let off = match &self.target {
            Target::Gpu(gpu) => self.off(gpu.backend),
            _ => true,
        };
        let (Target::Gpu(gpu), Some(window)) = (&mut self.target, &self.window) else {
            return false;
        };
        if gpu.surface.is_some() || off {
            return false;
        }
        match surface(
            &gpu.instance,
            &gpu.adapter,
            &gpu.gpu.device,
            window,
            self.size,
            gpu.gpu.format(),
        ) {
            Ok(configured) => {
                gpu.surface = Some(configured);
                true
            }
            Err(why) => {
                let backend = gpu.backend;
                self.fail(backend, why);
                false
            }
        }
    }

    fn open_gpu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        for backend in [Backend::Vulkan, Backend::Gles] {
            if self.lost.contains(&backend) {
                continue;
            }
            if self.settings.disabled.contains(&backend) {
                self.fail(backend, "turned off on the diagnostics page".to_owned());
                continue;
            }
            match open(backend, &window, self.size) {
                Ok(target) => {
                    let info = target.adapter.get_info();
                    let limits = AtlasLimits::of(&target.gpu.device.limits());
                    self.target = Target::Gpu(Box::new(target));
                    self.restart_atlas(limits);
                    self.announce(
                        backend,
                        format!("{} ({} {})", info.name, info.driver, info.driver_info),
                    );
                    return;
                }
                Err(why) => self.fail(backend, why),
            }
        }
        // No GPU: the owner shows a Canvas and asks for pictures.
        self.window = None;
        self.target = Target::None;
        self.publish(Some(Backend::Canvas), String::new());
        self.events
            .backend(self.diagnostics(Some(Backend::Canvas), String::new()));
    }

    /// Not to be tried: turned off, or failed while drawing.
    fn off(&self, backend: Backend) -> bool {
        self.settings.disabled.contains(&backend) || self.lost.contains(&backend)
    }

    fn fail(&mut self, backend: Backend, why: String) {
        self.failures.retain(|f| f.backend != backend);
        self.failures.push(Failure { backend, why });
    }

    fn announce(&mut self, backend: Backend, adapter: String) {
        self.failures.retain(|f| f.backend != backend);
        self.publish(Some(backend), adapter.clone());
        self.events
            .backend(self.diagnostics(Some(backend), adapter));
    }

    fn diagnostics(&self, backend: Option<Backend>, adapter: String) -> Diagnostics {
        let m = self.fonts.metrics;
        Diagnostics {
            backend,
            adapter,
            failures: self.failures.clone(),
            atlas: self.atlas.stats(),
            frames: self.frames,
            last_frame_us: self.last_frame_us,
            surface: self.size,
            grid: (
                self.layout.cols(),
                u16::try_from(self.layout.rows()).unwrap_or(u16::MAX),
            ),
            cell: (m.cell_w, m.cell_h),
            font_px: m.px,
        }
    }

    fn publish(&self, backend: Option<Backend>, adapter: String) {
        let d = self.diagnostics(backend, adapter);
        lock(&self.shared).diagnostics = d;
    }

    fn refresh_diagnostics(&self) {
        let mut shared = lock(&self.shared);
        let (backend, adapter) = (
            shared.diagnostics.backend,
            std::mem::take(&mut shared.diagnostics.adapter),
        );
        shared.diagnostics = self.diagnostics(backend, adapter);
    }

    /// A new target: its pages are empty, so every glyph is drawn again.
    fn restart_atlas(&mut self, limits: AtlasLimits) {
        let m = self.fonts.metrics;
        self.atlas = Atlas::new(
            limits.side,
            limits.masks,
            limits.colors,
            (m.cell_w, m.cell_h),
        );
        self.layout.invalidate();
        self.all = true;
    }

    /// The font size moved: glyphs and rows are drawn again at it.
    fn resize_font(&mut self, px: u32) {
        self.fonts.resize(px);
        let m = self.fonts.metrics;
        self.atlas.reset((m.cell_w, m.cell_h));
        match &mut self.target {
            Target::Gpu(gpu) => {
                let limits = AtlasLimits {
                    side: self.atlas.side(),
                    masks: self.atlas.max_pages(crate::raster::Kind::Mask),
                    colors: self.atlas.max_pages(crate::raster::Kind::Color),
                };
                gpu.gpu.forget_pages(limits);
            }
            Target::Canvas(canvas) => canvas.forget_pages(self.atlas.side()),
            Target::None => {}
        }
        self.layout.invalidate();
        self.all = true;
    }

    /// The size the screen is drawn at now.
    fn wanted_px(&self, cols: u16) -> u32 {
        let fonts = &self.fonts;
        view::font_px(
            self.settings.font_px,
            cols,
            self.size.0,
            self.view.zoom,
            |px| fonts.metrics_at(px).cell_w,
        )
    }

    fn end_pinch(&mut self) {
        let Some((scale, fx, fy)) = self.view.pinch.take() else {
            return;
        };
        let Some(cols) = self.screen.as_ref().map(|s| s.cols) else {
            return;
        };
        let before = self.fonts.metrics;
        self.view.zoom = (self.view.zoom * scale).clamp(0.0, 1000.0);
        let px = self.wanted_px(cols);
        // The zoom kept to what the size allows, so pinching out again
        // starts from the size shown.
        let fitting = view::font_px(self.settings.font_px, cols, self.size.0, 1.0, |p| {
            self.fonts.metrics_at(p).cell_w
        });
        self.view.zoom = px as f32 / fitting as f32;
        let after = self.fonts.metrics_at(px);
        // The point under the fingers stays under them.
        let (rx, ry) = (
            after.cell_w as f32 / before.cell_w as f32,
            after.cell_h as f32 / before.cell_h as f32,
        );
        self.view.x = fx - (fx - self.view.x) * rx;
        self.view.y = fy - (fy - self.view.y) * ry;
        if px != before.px {
            self.resize_font(px);
        }
        self.all = true;
    }

    fn frame(&mut self) {
        self.dirty = false;
        let broken = match &self.target {
            Target::Gpu(gpu) => lock(&gpu.broken).take().map(|why| (gpu.backend, why)),
            _ => None,
        };
        if let Some((failed, why)) = broken {
            // The GPU failed under us: that backend is done, try the next.
            self.fail(failed, why);
            self.lost.push(failed);
            self.target = Target::None;
            self.open_gpu();
        }
        if matches!(self.target, Target::None) {
            return;
        }
        let started = Instant::now();
        let changed = match self.screen.clone() {
            Some(screen) => {
                let px = self.wanted_px(screen.cols);
                if px != self.fonts.metrics.px {
                    self.resize_font(px);
                }
                let mut tools = Tools {
                    fonts: &mut self.fonts,
                    raster: &mut self.raster,
                    atlas: &mut self.atlas,
                    theme: &self.settings.theme,
                };
                let changed = self.layout.build(&screen, &self.overlay, &mut tools);
                self.place(&screen, changed.all);
                changed
            }
            None => Changed::default(),
        };
        let uploads = self.atlas.take_uploads();
        let all = std::mem::take(&mut self.all) || changed.all;
        let m = self.fonts.metrics;
        let bg = self.settings.theme.bg;
        let at = self.transform();
        match &mut self.target {
            Target::Gpu(gpu) => {
                gpu.gpu.upload(&uploads);
                gpu.gpu.write(&self.layout, &changed);
                present(gpu, self.size, at, bg);
            }
            Target::Canvas(canvas) => {
                canvas.upload(&uploads);
                let place = Place {
                    x: self.view.x,
                    y: self.view.y,
                };
                if all {
                    canvas.draw(&self.layout, None, m.cell_h, place, bg);
                } else {
                    let mut rows = changed.rows.clone();
                    rows.extend(&changed.overlay_rows);
                    rows.sort_unstable();
                    rows.dedup();
                    if rows.is_empty() {
                        return;
                    }
                    canvas.draw(&self.layout, Some(&rows), m.cell_h, place, bg);
                }
                self.events.picture(canvas.picture.clone());
            }
            Target::None => {}
        }
        self.frames += 1;
        self.last_frame_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.refresh_diagnostics();
    }

    /// Keeps the grid in the view and, when asked, the cursor too.
    fn place(&mut self, screen: &Screen, resized: bool) {
        let m = self.fonts.metrics;
        let grid = (
            f32::from(screen.cols) * m.cell_w as f32,
            f32::from(screen.rows) * m.cell_h as f32,
        );
        let view_size = (self.size.0 as f32, self.size.1 as f32);
        if std::mem::take(&mut self.follow) || resized {
            let x0 = f32::from(screen.cursor.col) * m.cell_w as f32;
            let y0 = f32::from(screen.cursor.row) * m.cell_h as f32;
            self.view.x = view::reveal(self.view.x, x0, x0 + m.cell_w as f32, view_size.0);
            self.view.y = view::reveal(self.view.y, y0, y0 + m.cell_h as f32, view_size.1);
        }
        let x = view::clamp(self.view.x, grid.0, view_size.0);
        let y = view::clamp(self.view.y, grid.1, view_size.1);
        if (x, y) != (self.view.x, self.view.y) {
            self.all = true;
        }
        self.view.x = x;
        self.view.y = y;
    }

    fn transform(&self) -> Transform {
        match self.view.pinch {
            // Scaled about the fingers.
            Some((s, fx, fy)) => Transform {
                x: fx + (self.view.x - fx) * s,
                y: fy + (self.view.y - fy) * s,
                scale: s,
            },
            None => Transform {
                x: self.view.x,
                y: self.view.y,
                scale: 1.0,
            },
        }
    }
}

fn present(target: &mut GpuTarget, size: (u32, u32), at: Transform, bg: crate::color::Rgb) {
    let Some((surface, config)) = &target.surface else {
        return;
    };
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
            surface.configure(&target.gpu.device, config);
            return;
        }
        wgpu::CurrentSurfaceTexture::Timeout
        | wgpu::CurrentSurfaceTexture::Occluded
        | wgpu::CurrentSurfaceTexture::Validation => return,
    };
    let view = frame
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
    target.gpu.draw(&view, size, at, bg);
    target.gpu.queue.present(frame);
}

/// Opens `backend` on `window`: instance, adapter, device and a surface
/// configured and shown once.
fn open(backend: Backend, window: &Window, size: (u32, u32)) -> Result<GpuTarget, String> {
    let backends = match backend {
        Backend::Vulkan => wgpu::Backends::VULKAN,
        Backend::Gles => wgpu::Backends::GL,
        Backend::Canvas => return Err("not a GPU backend".to_owned()),
    };
    let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(Arc::clone(window)));
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);
    let surface = instance
        .create_surface(Arc::clone(window))
        .map_err(|e| format!("no surface: {e}"))?;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: Some(&surface),
        apply_limit_buckets: false,
    }))
    .map_err(|e| format!("no adapter: {e}"))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("terminal"),
        required_features: wgpu::Features::empty(),
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| format!("no device: {e}"))?;
    let broken = Arc::new(Mutex::new(None));
    {
        let broken = Arc::clone(&broken);
        device.on_uncaptured_error(Arc::new(move |e| {
            lock(&broken).get_or_insert_with(|| e.to_string());
        }));
    }
    {
        let broken = Arc::clone(&broken);
        device.set_device_lost_callback(move |reason, why| {
            lock(&broken).get_or_insert_with(|| format!("device lost ({reason:?}): {why}"));
        });
    }
    let caps = surface.get_capabilities(&adapter);
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
            )
        })
        .or_else(|| caps.formats.first().copied())
        .ok_or("the surface offers no format")?;
    let config = configure(&surface, &adapter, &device, size, format)?;
    let gpu = Gpu::new(device, queue, format, AtlasLimits::of(&adapter.limits()));
    if let Some(why) = lock(&broken).take() {
        return Err(why);
    }
    Ok(GpuTarget {
        backend,
        instance,
        adapter,
        gpu,
        surface: Some((surface, config)),
        broken,
    })
}

/// A surface on `window` for a device already open, in its `format`.
fn surface(
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    window: &Window,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) -> Result<(wgpu::Surface<'static>, wgpu::SurfaceConfiguration), String> {
    let surface = instance
        .create_surface(Arc::clone(window))
        .map_err(|e| format!("no surface: {e}"))?;
    if !surface.get_capabilities(adapter).formats.contains(&format) {
        return Err(format!("the new surface has no {format:?}"));
    }
    let config = configure(&surface, adapter, device, size, format)?;
    Ok((surface, config))
}

/// Configures `surface` for `device`: `size`, `format`, vsync, opaque.
fn configure(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    size: (u32, u32),
    format: wgpu::TextureFormat,
) -> Result<wgpu::SurfaceConfiguration, String> {
    let caps = surface.get_capabilities(adapter);
    let mut config = surface
        .get_default_config(adapter, size.0.max(1), size.1.max(1))
        .ok_or("the surface does not fit the adapter")?;
    config.format = format;
    config.present_mode = wgpu::PresentMode::AutoVsync;
    config.alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
        wgpu::CompositeAlphaMode::Opaque
    } else {
        caps.alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto)
    };
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(device, &config);
    if let Some(e) = pollster::block_on(scope.pop()) {
        return Err(format!("the surface does not configure: {e}"));
    }
    Ok(config)
}
