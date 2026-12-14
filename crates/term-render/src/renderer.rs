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
use core_reducer::backlog::Backlog;
use core_reducer::selection::{Point, Span};
use core_schema::ids::ImageKey;
use core_schema::term::{ImageDraw, RowId, TermModes};

use crate::atlas::{Atlas, AtlasStats};
use crate::color::{Rgba, Theme};
use crate::cpu::{Canvas, Picture, Place};
use crate::font::{BadFont, Bundled, Fallback, Fonts};
use crate::gpu::{AtlasLimits, Gpu, Transform};
use crate::image::{Bitmap, Cells, Shelf, Shown, Wanted, Window as ImageWindow, place};
use crate::layout::{Changed, Grid, Layout, Overlay, Tools, blank, styled};
use crate::raster::Raster;
use crate::scroll::{Bounds, Vertical};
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
    /// The images wanted now, those in view first: each to be given with
    /// [`Renderer::image`] (decoded to fit `long_side`), or said to be
    /// failed with [`Renderer::image_failed`]. Any other is let go.
    fn images_wanted(&self, wanted: Vec<Wanted>, long_side: u32);
}

enum Cmd {
    Attach {
        window: Window,
        size: (u32, u32),
    },
    Canvas {
        size: (u32, u32),
    },
    Resize {
        size: (u32, u32),
    },
    Detach {
        done: mpsc::Sender<()>,
    },
    Screen(Arc<Screen>),
    Backlog(Arc<Backlog>),
    Freeze(Option<Arc<Screen>>),
    Select(Option<Span>),
    Preedit(String),
    Focus(bool),
    Pinch {
        scale: f32,
        x: f32,
        y: f32,
    },
    PinchEnd,
    Pan {
        dx: f32,
    },
    /// The view moved up or down.
    Scrolled,
    Settings(Settings),
    Image(ImageKey, Arc<Bitmap>),
    ImageFailed(ImageKey),
    Stop,
}

#[derive(Default)]
struct Shared {
    diagnostics: Diagnostics,
    /// The person's cell size: what a takeover sizes the host's grid by.
    cell: (u32, u32),
    /// Up and down, moved by the caller and drawn by the thread.
    vertical: Vertical,
    /// Across, as last drawn: the grid's left edge, the cell width and the
    /// columns.
    across: (f32, u32, u16),
    /// The images last drawn, in the view's pixels, bottom first, with
    /// the bitmap each was drawn from once it came.
    images: Vec<([f32; 4], ImageKey, Option<Arc<Bitmap>>)>,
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
            vertical: Vertical::default(),
            across: (0.0, m.cell_w, 0),
            images: Vec::new(),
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

    /// The history held near the view, drawn above the screen.
    pub fn backlog(&self, backlog: Arc<Backlog>) {
        self.send(Cmd::Backlog(backlog));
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

    /// Moves the picture `dx` right and the rows `dy` down (toward
    /// history), as far as they go: returns how far down they went. What
    /// is left at an edge is the caller's.
    #[must_use]
    pub fn pan(&self, dx: f32, dy: f32) -> f32 {
        let moved = lock(&self.shared).vertical.scroll(f64::from(dy));
        if dx != 0.0 {
            self.send(Cmd::Pan { dx });
        }
        if moved != 0.0 {
            self.send(Cmd::Scrolled);
        }
        #[expect(clippy::cast_possible_truncation, reason = "pixels")]
        let moved = moved as f32;
        moved
    }

    /// A row's height as last drawn, in pixels.
    #[must_use]
    pub fn cell_height(&self) -> f32 {
        #[expect(clippy::cast_possible_truncation, reason = "pixels")]
        let h = lock(&self.shared).vertical.bounds.cell_h as f32;
        h
    }

    /// Follows the screen again, as typing does.
    pub fn to_bottom(&self) {
        let mut shared = lock(&self.shared);
        if shared.vertical.follow() {
            drop(shared);
            self.send(Cmd::Scrolled);
        }
    }

    /// The row (numbered as history is) and column under point `x`, `y`
    /// of the view, as last drawn.
    #[must_use]
    pub fn cell_at(&self, x: f32, y: f32) -> Option<(RowId, u16)> {
        let shared = lock(&self.shared);
        let (left, cell_w, _) = shared.across;
        let v = shared.vertical;
        if cell_w == 0 || v.bounds.cell_h <= 0.0 {
            return None;
        }
        let col = ((x - left) / cell_w as f32).floor();
        let row = (v.at() + f64::from(y) / v.bounds.cell_h).floor();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked to be in range first"
        )]
        let cell = (col >= 0.0 && col < f32::from(u16::MAX) && row >= 0.0 && row < v.end())
            .then_some((RowId(row as u64), col as u16));
        cell
    }

    /// The boundary between cells nearest point `x`, `y` of the view, on
    /// the row under it.
    #[must_use]
    pub fn point_at(&self, x: f32, y: f32) -> Option<Point> {
        let (row, _) = self.cell_at(x.max(0.0), y)?;
        let (left, cell_w, cols) = lock(&self.shared).across;
        let col = ((x - left) / cell_w.max(1) as f32)
            .round()
            .clamp(0.0, f32::from(cols));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let col = col as u16;
        Some(Point { row, col })
    }

    /// Where `point` is in the view: its foot, in pixels.
    #[must_use]
    pub fn place_of(&self, point: Point) -> (f32, f32) {
        let shared = lock(&self.shared);
        let (left, cell_w, _) = shared.across;
        let v = shared.vertical;
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            reason = "pixels"
        )]
        let y = ((point.row.0 as f64 - v.at() + 1.0) * v.bounds.cell_h) as f32;
        (left + f32::from(point.col) * cell_w as f32, y)
    }

    /// Draws `screen` instead of the screens that come, until thawed with
    /// `None`: what is selected stays put while output goes on.
    pub fn freeze(&self, screen: Option<Arc<Screen>>) {
        self.send(Cmd::Freeze(screen));
    }

    /// Marks `span` as selected, or nothing.
    pub fn select(&self, span: Option<Span>) {
        self.send(Cmd::Select(span));
    }

    /// The rows of history in view, `from..to`, while any are.
    #[must_use]
    pub fn history_shown(&self) -> Option<(RowId, RowId)> {
        let vertical = lock(&self.shared).vertical;
        let (from, to) = vertical.shown();
        let screen = vertical.bounds.screen;
        (from < screen && !vertical.bounds.alt).then(|| (RowId(from), RowId(to.min(screen))))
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

    /// Image `key` came, for [`Events::images_wanted`].
    pub fn image(&self, key: ImageKey, bitmap: Arc<Bitmap>) {
        self.send(Cmd::Image(key, bitmap));
    }

    /// Image `key` will not come: its cells stay as they are drawn.
    pub fn image_failed(&self, key: ImageKey) {
        self.send(Cmd::ImageFailed(key));
    }

    /// The topmost image drawn at `(x, y)`, in the view's pixels.
    #[must_use]
    pub fn image_at(&self, x: f32, y: f32) -> Option<ImageKey> {
        lock(&self.shared)
            .images
            .iter()
            .rev()
            .find(|([rx, ry, rw, rh], ..)| x >= *rx && x < rx + rw && y >= *ry && y < ry + rh)
            .map(|(_, key, _)| *key)
    }

    /// The bitmap image `key` was last drawn from, if it is drawn: what an
    /// image viewer shows while the original comes.
    #[must_use]
    pub fn image_preview(&self, key: ImageKey) -> Option<Arc<Bitmap>> {
        lock(&self.shared)
            .images
            .iter()
            .find(|(_, k, b)| *k == key && b.is_some())
            .and_then(|(.., b)| b.clone())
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

/// How strongly the block standing in for an image on its way shows.
const BLOCK_ALPHA: u8 = 0x14;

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
    /// Drawn instead of `screen` while set.
    frozen: Option<Arc<Screen>>,
    selection: Option<Span>,
    backlog: Option<Arc<Backlog>>,
    overlay: Overlay,
    view: View,
    /// Where the grid's first row is drawn, up and down: a part of a row.
    offset_y: f32,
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
    shelf: Shelf,
    /// The images last drawn.
    shown: Vec<Shown>,
    /// When a block is next due for an image still on its way.
    image_due: Option<Instant>,
    /// The rows drawn: the first, and how many.
    drawn: (u64, u64),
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
            frozen: None,
            selection: None,
            backlog: None,
            offset_y: 0.0,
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
            shelf: Shelf::default(),
            shown: Vec::new(),
            image_due: None,
            drawn: (0, 0),
        }
    }

    fn run(mut self, rx: &mpsc::Receiver<Cmd>) {
        loop {
            // The phase change waited for, kept: computed again once it
            // is past, the next one would be due, and none ever is.
            let blink_at = self.blink_due();
            let due = if self.settle > 0 {
                Some(Instant::now() + SETTLE)
            } else {
                match (blink_at, self.image_due) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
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
                None => {
                    if blink_at.is_some_and(|at| at <= Instant::now()) {
                        self.blink();
                    }
                    if self.image_due.is_some_and(|due| due <= Instant::now()) {
                        self.image_due = None;
                        self.dirty = true;
                    }
                }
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
                // A view made smaller (the keyboard came) keeps the cursor
                // in it, unless history is being read or a selection holds
                // the picture still.
                if self.frozen.is_none() {
                    self.follow = true;
                }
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
            Cmd::Backlog(backlog) => self.backlog = Some(backlog),
            Cmd::Freeze(screen) => {
                self.frozen = screen;
                self.all = true;
            }
            Cmd::Select(span) => self.selection = span,
            Cmd::Scrolled => self.all = true,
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
            Cmd::Pan { dx } => {
                self.view.x += dx;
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
            Cmd::Image(key, bitmap) => {
                if !self.shelf.give(key, bitmap) {
                    return true;
                }
            }
            Cmd::ImageFailed(key) => {
                if !self.shelf.fail(key) {
                    return true;
                }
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
        {
            // The row under the fingers stays under them.
            let mut shared = lock(&self.shared);
            let v = &mut shared.vertical;
            let at = v.at();
            let fingers = f64::from(fy - self.offset_y) / f64::from(before.cell_h.max(1));
            let scaled = f64::from(fy) / (f64::from(before.cell_h) * f64::from(ry)).max(1.0);
            v.bounds.cell_h = f64::from(after.cell_h);
            let now = at + fingers - scaled;
            v.set(now);
        }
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
        let changed = match self.frozen.clone().or_else(|| self.screen.clone()) {
            Some(screen) => {
                let px = self.wanted_px(screen.cols);
                if px != self.fonts.metrics.px {
                    self.resize_font(px);
                }
                let grid = self.compose(&screen);
                let mut tools = Tools {
                    fonts: &mut self.fonts,
                    raster: &mut self.raster,
                    atlas: &mut self.atlas,
                    theme: &self.settings.theme,
                };
                let changed = self.layout.build(grid, &self.overlay, &mut tools);
                self.place(&screen, changed.all);
                let shown = self.images(&screen);
                if shown != self.shown {
                    self.shown = shown;
                    self.all = true;
                }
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
                present(gpu, self.size, at, bg, &self.shown);
            }
            Target::Canvas(canvas) => {
                canvas.upload(&uploads);
                let place = Place {
                    x: self.view.x,
                    y: self.offset_y,
                };
                if all {
                    canvas.draw(&self.layout, None, (m.cell_h, place), bg, &self.shown);
                } else {
                    let mut rows = changed.rows.clone();
                    rows.extend(&changed.overlay_rows);
                    rows.sort_unstable();
                    rows.dedup();
                    if rows.is_empty() {
                        return;
                    }
                    canvas.draw(
                        &self.layout,
                        Some(&rows),
                        (m.cell_h, place),
                        bg,
                        &self.shown,
                    );
                }
                self.events.picture(canvas.picture.clone());
            }
            Target::None => {}
        }
        self.frames += 1;
        self.last_frame_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.refresh_diagnostics();
    }

    /// The rows in view: history held near it (blank where it is not
    /// held yet), then the screen, starting at the row at the view's top.
    /// Follows the cursor when asked, unless history is being read.
    fn compose(&mut self, screen: &Screen) -> Grid {
        let m = self.fonts.metrics;
        let alt = screen.modes.bits & TermModes::ALT_SCREEN != 0;
        let mut shared = lock(&self.shared);
        let v = &mut shared.vertical;
        v.update(Bounds {
            generation: screen.history.generation,
            first: screen.history.first.0,
            screen: screen.history.top.0,
            rows: screen.rows,
            cell_h: f64::from(m.cell_h),
            view_h: f64::from(self.size.1),
            alt,
        });
        if self.follow {
            v.reveal(screen.cursor.row);
        }
        let (at, start, end) = (v.at(), v.start(), v.end());
        drop(shared);
        let first = at.floor();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a part of a row, in pixels"
        )]
        let offset = (-(at - first) * f64::from(m.cell_h)) as f32;
        if offset.to_bits() != self.offset_y.to_bits() {
            self.offset_y = offset;
            self.all = true;
        }
        let shown = (f64::from(self.size.1) / f64::from(m.cell_h.max(1))).ceil() + 1.0;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "row numbers, far below 2^52"
        )]
        let (first, count) = (first as u64, (shown.min(end - start)).max(0.0) as u64);
        let top = screen.history.top.0;
        let backlog = self.backlog.as_ref().filter(|b| {
            b.history()
                .is_some_and(|h| h.generation == screen.history.generation)
        });
        let rows = (first..first + count)
            .map(|row| {
                if row >= top {
                    let line = usize::try_from(row - top).unwrap_or(usize::MAX);
                    screen
                        .lines
                        .get(line)
                        .map_or_else(|| blank(screen.cols), |l| styled(l, &screen.styles))
                } else {
                    backlog
                        .and_then(|b| b.row(RowId(row)))
                        .map_or_else(|| blank(screen.cols), |(r, styles)| styled(r, styles))
                }
            })
            .collect();
        let cursor_row = (top + u64::from(screen.cursor.row))
            .checked_sub(first)
            .filter(|r| *r < count)
            .and_then(|r| u16::try_from(r).ok());
        self.drawn = (first, count);
        let selected = self.selection.map_or_else(Vec::new, |span| {
            (0..count)
                .filter_map(|i| {
                    let cols = span.on(RowId(first + i), screen.cols)?;
                    Some((usize::try_from(i).ok()?, cols))
                })
                .collect()
        });
        Grid {
            cols: screen.cols,
            rows,
            // A frozen screen's cursor would be where it no longer is.
            cursor: cursor_row.filter(|_| self.frozen.is_none()).map(|row| {
                core_schema::term::Cursor {
                    row,
                    ..screen.cursor
                }
            }),
            selected,
        }
    }

    /// Keeps the grid in the view across and, when asked, the cursor too.
    fn place(&mut self, screen: &Screen, resized: bool) {
        let m = self.fonts.metrics;
        let grid = f32::from(screen.cols) * m.cell_w as f32;
        let view = self.size.0 as f32;
        if std::mem::take(&mut self.follow) || resized {
            let x0 = f32::from(screen.cursor.col) * m.cell_w as f32;
            self.view.x = view::reveal(self.view.x, x0, x0 + m.cell_w as f32, view);
        }
        let x = view::clamp(self.view.x, grid, view);
        if x.to_bits() != self.view.x.to_bits() {
            self.all = true;
        }
        self.view.x = x;
        lock(&self.shared).across = (x, m.cell_w, screen.cols);
    }

    /// The images over the rows drawn, placed on the grid, and what the
    /// owner is told to fetch: those, then those a view's height either
    /// side.
    fn images(&mut self, screen: &Screen) -> Vec<Shown> {
        let (first, count) = self.drawn;
        let m = self.fonts.metrics;
        let cells = Cells {
            cell_w: m.cell_w,
            cell_h: m.cell_h,
            cols: screen.cols,
            rows: u32::try_from(count).unwrap_or(u32::MAX),
            px: screen.cell_px,
        };
        let top = screen.history.top.0;
        let near = (first.saturating_sub(count), first.saturating_add(count * 2));
        let backlog = self.backlog.as_ref().filter(|b| {
            b.history()
                .is_some_and(|h| h.generation == screen.history.generation)
        });
        let history = backlog.map_or_else(Vec::new, |b| {
            b.images(RowId(near.0), RowId(near.1.min(top)))
        });
        let windows = history.into_iter().chain(
            screen
                .images
                .iter()
                .map(|d| (RowId(top), u32::from(screen.rows), d)),
        );
        let (mut placed, mut wanted, mut later) = (Vec::new(), Vec::new(), Vec::new());
        for (from, rows, draw) in windows {
            let row = i64::try_from(from.0).unwrap_or(i64::MAX) - i64::try_from(first).unwrap_or(0);
            if let Some(p) = place(draw, ImageWindow { row, rows }, cells) {
                placed.push((p, draw.image_width as f32));
                wanted.push(wanted_of(draw));
            } else {
                let start = i64::try_from(from.0).unwrap_or(i64::MAX) + i64::from(draw.clip.row);
                let end = start + i64::from(draw.clip.rows);
                let (lo, hi) = (i64::try_from(near.0), i64::try_from(near.1));
                if lo.is_ok_and(|lo| end > lo) && hi.is_ok_and(|hi| start < hi) {
                    later.push(wanted_of(draw));
                }
            }
        }
        wanted.extend(later);
        let mut seen = std::collections::HashSet::new();
        wanted.retain(|w| seen.insert(w.key));
        let now = Instant::now();
        if let Some(keys) = self.shelf.want(wanted, now) {
            let long_side = self.size.0.max(self.size.1).saturating_mul(2);
            self.events.images_wanted(keys, long_side);
        }
        let fg = self.settings.theme.fg;
        let block = Rgba([fg.0[0], fg.0[1], fg.0[2], BLOCK_ALPHA]);
        let (shown, due) = self.shelf.shown(placed, block, now);
        self.image_due = due;
        let at = self.transform();
        lock(&self.shared).images = shown
            .iter()
            .map(|s| {
                let r = s.placed.rect;
                let rect = [
                    r[0] * at.scale + at.x,
                    r[1] * at.scale + at.y,
                    r[2] * at.scale,
                    r[3] * at.scale,
                ];
                let bitmap = match &s.look {
                    crate::image::Look::Bitmap(b) => Some(b.clone()),
                    crate::image::Look::Block(_) => None,
                };
                (rect, s.placed.key, bitmap)
            })
            .collect();
        shown
    }

    fn transform(&self) -> Transform {
        match self.view.pinch {
            // Scaled about the fingers.
            Some((s, fx, fy)) => Transform {
                x: fx + (self.view.x - fx) * s,
                y: fy + (self.offset_y - fy) * s,
                scale: s,
            },
            None => Transform {
                x: self.view.x,
                y: self.offset_y,
                scale: 1.0,
            },
        }
    }
}

fn present(
    target: &mut GpuTarget,
    size: (u32, u32),
    at: Transform,
    bg: crate::color::Rgb,
    images: &[Shown],
) {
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
    target.gpu.draw(&view, size, at, bg, images);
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

/// What a view asks for `draw`.
fn wanted_of(draw: &ImageDraw) -> Wanted {
    Wanted {
        key: draw.key,
        width: draw.image_width,
        height: draw.image_height,
    }
}

#[cfg(test)]
mod tests {
    use core_reducer::backlog::Backlog;
    use core_schema::ids::StyleId;
    use core_schema::term::{History, RowId, StyleEntry, TermRows};

    use super::*;
    use crate::color::tests::theme;
    use crate::font::tests::{Nothing, bundled};
    use crate::layout::tests::{line, screen};

    /// Keeps the pictures a renderer hands out, and the images it wants.
    struct Pictures(Mutex<mpsc::Sender<Picture>>, Mutex<Vec<Vec<ImageKey>>>);

    impl Events for Pictures {
        fn backend(&self, _: Diagnostics) {}

        fn picture(&self, picture: Picture) {
            let _ = lock(&self.0).send(picture);
        }

        fn images_wanted(&self, wanted: Vec<Wanted>, _: u32) {
            lock(&self.1).push(wanted.into_iter().map(|w| w.key).collect());
        }
    }

    const COLS: u16 = 10;
    const ROWS: u16 = 3;

    /// A renderer on a canvas just the grid's size, and its pictures.
    fn renderer() -> (Renderer, mpsc::Receiver<Picture>) {
        let (renderer, rx, _) = watched();
        (renderer, rx)
    }

    /// [`renderer`], and what it wants.
    fn watched() -> (Renderer, mpsc::Receiver<Picture>, Arc<Pictures>) {
        let (tx, rx) = mpsc::channel();
        let settings = Settings {
            font_px: 20,
            theme: theme(),
            disabled: Vec::new(),
        };
        let events = Arc::new(Pictures(Mutex::new(tx), Mutex::default()));
        let renderer =
            Renderer::new(&bundled(), Box::new(Nothing), settings, events.clone()).unwrap();
        let (w, h) = lock(&renderer.shared).cell;
        renderer.canvas(u32::from(COLS) * w, u32::from(ROWS) * h);
        (renderer, rx, events)
    }

    #[test]
    fn an_image_is_asked_for_shown_as_a_block_while_it_comes_then_drawn() {
        let (renderer, pictures, events) = watched();
        let mut screen = screen(vec![line("", COLS); ROWS.into()], COLS, Vec::new());
        let mut draw = crate::image::tests::draw(1, 1);
        draw.clip.cols = 3;
        draw.width = 30;
        screen.images.push(draw);
        renderer.screen(Arc::new(screen));
        // At first nothing; past the wait, a block stands in for it, drawn
        // without anything else changing.
        let blank = pictures.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(lock(&events.1).as_slice(), [vec![draw.key]]);
        let block = settled(&pictures);
        assert_ne!(block, blank);
        let png = crate::image::tests::png(1, 1, &[255, 0, 0, 255]);
        let bitmap = Arc::new(crate::image::decode(&png, 100).unwrap());
        renderer.image(draw.key, bitmap);
        let drawn = settled(&pictures);
        // Beside the cursor, which is drawn over it, it shows.
        let (w, h) = lock(&renderer.shared).cell;
        let at = (w as usize + 1) * 4;
        assert_eq!(drawn.pixels[at..at + 4], [255, 0, 0, 255]);
        assert_eq!(renderer.image_at(1.0, 1.0), Some(draw.key));
        #[expect(clippy::cast_precision_loss, reason = "a few cells")]
        let past = (3 * w) as f32 + 1.0;
        assert_eq!(renderer.image_at(past, 1.0), None);
        assert_eq!(renderer.image_at(1.0, (2 * h) as f32 + 1.0), None);
    }

    /// An idle cursor that blinks, focused, goes off and on again.
    #[test]
    fn an_idle_cursor_blinks() {
        let (renderer, pictures) = renderer();
        renderer.focus(true);
        let mut screen = screen(vec![line("", COLS); ROWS.into()], COLS, Vec::new());
        screen.cursor.visible = true;
        screen.cursor.blinking = true;
        renderer.screen(Arc::new(screen));
        let shown = settled(&pictures);
        let wait = BLINK * 3;
        let off = pictures
            .recv_timeout(wait)
            .expect("the cursor never blinked");
        assert_ne!(off.pixels, shown.pixels);
        let on = pictures.recv_timeout(wait).expect("the cursor stayed off");
        assert_eq!(on.pixels, shown.pixels);
    }

    /// The last picture once none has come for a while.
    fn settled(pictures: &mpsc::Receiver<Picture>) -> Picture {
        let mut last = pictures.recv_timeout(Duration::from_secs(10)).unwrap();
        while let Ok(next) = pictures.recv_timeout(Duration::from_millis(300)) {
            last = next;
        }
        last
    }

    fn history(top: u64) -> History {
        History {
            generation: 7,
            first: RowId(0),
            top: RowId(top),
            image_rev: 0,
        }
    }

    #[test]
    fn scrolled_back_the_view_shows_history_above_the_screen() {
        let texts = ["h0", "h1", "h2", "h3", "h4", "h5"];
        let mut live = screen(
            ["live0", "live1", "live2"]
                .iter()
                .map(|t| line(t, COLS))
                .collect(),
            COLS,
            Vec::new(),
        );
        live.history = history(6);
        let mut backlog = Backlog::default();
        backlog.follow(live.history, COLS);
        let ask = backlog.look(RowId(3), RowId(6))[0];
        assert!(backlog.took(
            ask,
            Ok(TermRows {
                generation: 7,
                from: ask.from,
                rows: texts.iter().map(|t| line(t, COLS)).collect(),
                styles: vec![StyleEntry {
                    id: StyleId(0),
                    style: live.styles[&StyleId(0)],
                }],
                images: Vec::new(),
                image_rev: 0,
            })
        ));

        let (scrolled, pictures) = renderer();
        scrolled.backlog(Arc::new(backlog));
        scrolled.screen(Arc::new(live.clone()));
        settled(&pictures);
        let (_, cell_h) = lock(&scrolled.shared).cell;
        let rows = f32::from(ROWS) * cell_h as f32;
        assert_eq!(scrolled.pan(0.0, rows), rows);
        assert_eq!(scrolled.history_shown(), Some((RowId(3), RowId(6))));
        let shown = settled(&pictures);

        // What a screen holding those rows, its cursor out of sight, shows.
        let (plain, expected) = renderer();
        let mut old = screen(
            ["h3", "h4", "h5"].iter().map(|t| line(t, COLS)).collect(),
            COLS,
            Vec::new(),
        );
        old.cursor.visible = false;
        old.history = history(0);
        plain.screen(Arc::new(old));
        assert!(
            shown == settled(&expected),
            "history is not drawn where it belongs"
        );

        // Back down, the screen is followed again.
        assert_eq!(scrolled.pan(0.0, -2.0 * rows), -rows);
        assert_eq!(scrolled.history_shown(), None);
    }
    #[test]
    fn a_selection_is_tinted_and_holds_its_screen_still() {
        let shows = |texts: [&str; 3]| {
            let mut s = screen(
                texts.iter().map(|t| line(t, COLS)).collect(),
                COLS,
                Vec::new(),
            );
            s.history = history(0);
            s.cursor.visible = false;
            Arc::new(s)
        };
        let before = shows(["one", "two", "three"]);
        let (renderer, pictures) = renderer();
        renderer.screen(before.clone());
        let plain = settled(&pictures);

        renderer.freeze(Some(before.clone()));
        renderer.screen(shows(["four", "five", "six"]));
        assert!(settled(&pictures) == plain, "the frozen screen moved");

        renderer.select(Some(Span {
            anchor: Point {
                row: RowId(0),
                col: 1,
            },
            head: Point {
                row: RowId(1),
                col: 2,
            },
        }));
        let tinted = settled(&pictures);
        assert!(tinted != plain, "nothing is marked as selected");
        let (cell_w, cell_h) = lock(&renderer.shared).cell;
        let pixel = |p: &Picture, col: u32, row: u32| {
            let (x, y) = (col * cell_w + cell_w / 2, row * cell_h + 1);
            let at = ((y * p.width + x) * 4) as usize;
            p.pixels[at..at + 4].to_vec()
        };
        // Outside the span nothing changed; inside, the background did.
        assert_eq!(pixel(&tinted, 0, 0), pixel(&plain, 0, 0));
        assert_ne!(pixel(&tinted, 1, 0), pixel(&plain, 1, 0));
        assert_ne!(pixel(&tinted, 1, 1), pixel(&plain, 1, 1));
        assert_eq!(pixel(&tinted, 2, 1), pixel(&plain, 2, 1));
        assert_eq!(pixel(&tinted, 0, 2), pixel(&plain, 0, 2));

        renderer.select(None);
        renderer.freeze(None);
        assert!(
            settled(&pictures) != plain,
            "thawed, the new screen is not drawn"
        );
    }

    #[test]
    fn a_view_made_smaller_keeps_the_cursor_in_it() {
        let mut live = screen(
            ["$ ", "", ""].iter().map(|t| line(t, COLS)).collect(),
            COLS,
            Vec::new(),
        );
        live.history = history(0);
        live.cursor.row = 0;
        let (renderer, pictures) = renderer();
        renderer.screen(Arc::new(live));
        settled(&pictures);
        let (w, h) = lock(&renderer.shared).cell;
        // The keyboard leaves one row: the prompt's, not the screen's last.
        renderer.resize(u32::from(COLS) * w, h);
        settled(&pictures);
        assert_eq!(
            lock(&renderer.shared).vertical.at().to_bits(),
            0f64.to_bits()
        );
    }
}
