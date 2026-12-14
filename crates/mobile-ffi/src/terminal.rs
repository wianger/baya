//! A terminal on screen (design §9): [`TerminalView`] attaches a host's
//! terminal and draws every screen the engine folds, on its own render
//! thread, without the screens crossing into Kotlin. Keys, pastes and the
//! keyboard's composing text come back the other way.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use core_reducer::Screen;
use core_reducer::backlog::Backlog;
use core_reducer::selection::{self, Point, Span};
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, ImageKey, TermId};
use core_schema::term::{Row, RowId, TermModes};
use term_render::{
    Backend, Bundled, Diagnostics, Events, Fallback, FontFile, Picture, Renderer, Rgb, Settings,
    Theme,
};

use crate::core::CollieCore;
use core_reducer::keys;

use crate::keys::{KeyView, ModsView};

/// What a terminal view hears from its renderer.
#[uniffi::export(callback_interface)]
pub trait TerminalListener: Send + Sync {
    /// The renderer chose a backend; `Canvas` means the view must show
    /// pictures and call [`TerminalView::canvas`].
    fn on_backend(&self, diagnostics: RenderDiagnostics);
    /// A picture for the Canvas: premultiplied RGBA, row by row.
    fn on_picture(&self, width: u32, height: u32, pixels: Vec<u8>);
    /// Whether what is typed goes to the terminal: its screen is the
    /// host's of now. False while the link is down or it is attached
    /// again; the screen shown stays, to be read.
    fn on_live(&self, live: bool);
    /// Keys or a paste were not sent, and will not be.
    fn on_unsent(&self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BackendView {
    Vulkan,
    Gles,
    Canvas,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FailureView {
    pub backend: BackendView,
    pub why: String,
}

/// The diagnostics page's view of a renderer.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RenderDiagnostics {
    pub backend: Option<BackendView>,
    pub adapter: String,
    pub failures: Vec<FailureView>,
    pub mask_pages: u32,
    pub color_pages: u32,
    pub glyphs: u32,
    pub overflowed: u64,
    pub evicted: u64,
    pub frames: u64,
    pub last_frame_us: u64,
    pub surface_width: u32,
    pub surface_height: u32,
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u32,
    pub cell_height: u32,
    pub font_px: u32,
}

/// Colours as `0xRRGGBB`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ThemeView {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub cursor_text: u32,
    pub preedit_background: u32,
    /// Colours 0–15.
    pub palette: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RenderSettings {
    /// The font size, in device pixels per em.
    pub font_px: u32,
    pub theme: ThemeView,
    pub disable_vulkan: bool,
    pub disable_gles: bool,
}

/// An image as a terminal view drew it: premultiplied RGBA, row by row.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ImagePreview {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum TerminalError {
    #[error("the terminal fonts are not set")]
    NoFonts,
    #[error("{reason}")]
    BadFont { reason: String },
    #[error("no such window")]
    NoWindow,
    #[error("no such host")]
    UnknownHost,
}

fn backend_view(b: Backend) -> BackendView {
    match b {
        Backend::Vulkan => BackendView::Vulkan,
        Backend::Gles => BackendView::Gles,
        Backend::Canvas => BackendView::Canvas,
    }
}

fn diagnostics_view(d: Diagnostics) -> RenderDiagnostics {
    RenderDiagnostics {
        backend: d.backend.map(backend_view),
        adapter: d.adapter,
        failures: d
            .failures
            .into_iter()
            .map(|f| FailureView {
                backend: backend_view(f.backend),
                why: f.why,
            })
            .collect(),
        mask_pages: d.atlas.mask_pages,
        color_pages: d.atlas.color_pages,
        glyphs: d.atlas.glyphs,
        overflowed: d.atlas.overflowed,
        evicted: d.atlas.evicted,
        frames: d.frames,
        last_frame_us: d.last_frame_us,
        surface_width: d.surface.0,
        surface_height: d.surface.1,
        cols: d.grid.0,
        rows: d.grid.1,
        cell_width: d.cell.0,
        cell_height: d.cell.1,
        font_px: d.font_px,
    }
}

fn rgb(v: u32) -> Rgb {
    let [_, r, g, b] = v.to_be_bytes();
    Rgb([r, g, b])
}

fn settings(s: RenderSettings) -> Settings {
    let mut palette = [Rgb([0; 3]); 16];
    for (slot, v) in palette.iter_mut().zip(s.theme.palette) {
        *slot = rgb(v);
    }
    let mut disabled = Vec::new();
    if s.disable_vulkan {
        disabled.push(Backend::Vulkan);
    }
    if s.disable_gles {
        disabled.push(Backend::Gles);
    }
    Settings {
        font_px: s.font_px,
        theme: Theme {
            fg: rgb(s.theme.foreground),
            bg: rgb(s.theme.background),
            cursor: rgb(s.theme.cursor),
            cursor_text: rgb(s.theme.cursor_text),
            preedit_bg: rgb(s.theme.preedit_background),
            palette,
        },
        disabled,
    }
}

/// What a renderer says: pictures and its backend to the app, the images
/// it wants to the engine.
struct Relay {
    listener: Arc<dyn TerminalListener>,
    core: Weak<CollieCore>,
    host: DeviceId,
    term: TermId,
}

impl Events for Relay {
    fn backend(&self, diagnostics: Diagnostics) {
        self.listener.on_backend(diagnostics_view(diagnostics));
    }

    fn picture(&self, picture: Picture) {
        self.listener
            .on_picture(picture.width, picture.height, picture.pixels);
    }

    fn images_wanted(&self, wanted: Vec<term_render::image::Wanted>, long_side: u32) {
        if let Some(core) = self.core.upgrade() {
            core.engine()
                .want_images(self.host, self.term, wanted, long_side);
        }
    }
}

/// The fonts the app bundles, set once by the app.
static FONTS: Mutex<Option<Bundled>> = Mutex::new(None);

/// Sets the bundled terminal fonts: `JetBrains Mono` upright and italic,
/// and Symbols Nerd Font Mono.
#[uniffi::export]
pub fn set_terminal_fonts(regular: Vec<u8>, italic: Vec<u8>, symbols: Vec<u8>) {
    let file = |bytes: Vec<u8>| FontFile {
        data: Arc::new(bytes),
        index: 0,
    };
    *FONTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(Bundled {
        regular: file(regular),
        italic: file(italic),
        symbols: file(symbols),
    });
}

/// The platform's fonts for what the bundled ones lack.
fn system_fonts(locales: &str) -> Box<dyn Fallback> {
    #[cfg(target_os = "android")]
    {
        Box::new(crate::android::SystemFonts::new(locales))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = locales;
        Box::new(NoSystemFonts)
    }
}

/// Off Android there are no system fonts to ask (tests, desktop builds).
#[cfg(not(target_os = "android"))]
struct NoSystemFonts;

#[cfg(not(target_os = "android"))]
impl Fallback for NoSystemFonts {
    fn find(&mut self, _: &str, _: bool, _: bool) -> Option<term_render::SystemFont> {
        None
    }

    fn load(&mut self, _: &term_render::SystemFont) -> Option<term_render::FontData> {
        None
    }
}

/// The views open now, for the engine's screens to find.
#[derive(Default)]
pub(crate) struct Views(Mutex<BTreeMap<(DeviceId, TermId), Weak<TerminalView>>>);

impl Views {
    /// A screen for whichever view shows it.
    pub(crate) fn screen(&self, host: DeviceId, term: TermId, screen: Arc<Screen>) {
        let view = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(host, term))
            .and_then(Weak::upgrade);
        if let Some(view) = view {
            view.show(screen);
        }
    }

    /// An image for whichever view shows the terminal; `None` when it
    /// will not come.
    pub(crate) fn image(
        &self,
        host: DeviceId,
        term: TermId,
        key: ImageKey,
        image: Option<Arc<term_render::image::Bitmap>>,
    ) {
        let view = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(host, term))
            .and_then(Weak::upgrade);
        if let Some(view) = view {
            match image {
                Some(bitmap) => view.renderer.image(key, bitmap),
                None => view.renderer.image_failed(key),
            }
        }
    }

    /// History for whichever view shows the terminal.
    pub(crate) fn backlog(&self, host: DeviceId, term: TermId, backlog: Arc<Backlog>) {
        let view = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(host, term))
            .and_then(Weak::upgrade);
        if let Some(view) = view {
            view.backlog(backlog);
        }
    }

    /// Whether typing into the terminal goes to it, for its view.
    pub(crate) fn live(&self, host: DeviceId, term: TermId, live: bool) {
        if let Some(view) = self.get(host, term) {
            view.listener.on_live(live);
        }
    }

    /// Input was not sent, for the view of the terminal.
    pub(crate) fn unsent(&self, host: DeviceId, term: TermId) {
        if let Some(view) = self.get(host, term) {
            view.listener.on_unsent();
        }
    }

    fn get(&self, host: DeviceId, term: TermId) -> Option<Arc<TerminalView>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(host, term))
            .and_then(Weak::upgrade)
    }

    fn add(&self, host: DeviceId, term: TermId, view: &Arc<TerminalView>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((host, term), Arc::downgrade(view));
    }

    /// Forgets `view`, unless a newer view of the same terminal took its
    /// place.
    fn remove(&self, host: DeviceId, term: TermId, view: &TerminalView) {
        let mut views = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if views
            .get(&(host, term))
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), view))
        {
            views.remove(&(host, term));
        }
    }
}

/// One terminal on screen.
#[derive(uniffi::Object)]
pub struct TerminalView {
    host: DeviceId,
    term: TermId,
    /// Its number with the engine: what it asks of the terminal is
    /// dropped once another view took its place.
    view: u64,
    listener: Arc<dyn TerminalListener>,
    core: Arc<CollieCore>,
    renderer: Renderer,
    /// What was last drawn, for taps to find links in.
    shown: Mutex<Shown>,
    /// Scrolling the screen had no room for, toward the next wheel notch
    /// for a program on the alternate screen.
    wheel: Mutex<f32>,
}

#[derive(Default)]
struct Shown {
    screen: Option<Arc<Screen>>,
    backlog: Option<Arc<Backlog>>,
    selecting: Option<Selecting>,
}

/// A selection under way.
struct Selecting {
    /// The screen as it stood when it began, drawn until it ends.
    frozen: Arc<Screen>,
    /// The newest history held of the frozen screen's generation: drawn
    /// and selected from while a resize moves the host's on to another.
    backlog: Option<Arc<Backlog>>,
    span: Span,
    /// History rows in the span, kept while the view moves away.
    pinned: BTreeMap<u64, Row>,
}

impl Selecting {
    /// Whether `backlog` is history of the frozen screen.
    fn matches(&self, backlog: &Backlog) -> bool {
        backlog
            .history()
            .is_some_and(|h| h.generation == self.frozen.history.generation)
    }
}

impl Shown {
    /// Row `id` as drawn: of the frozen screen while selecting, else of the
    /// screen; then of history held, or pinned.
    fn row(&self, id: RowId) -> Option<&Row> {
        let selecting = self.selecting.as_ref();
        let screen = selecting.map(|s| &s.frozen).or(self.screen.as_ref())?;
        let top = screen.history.top.0;
        if id.0 >= top {
            return screen.lines.get(usize::try_from(id.0 - top).ok()?);
        }
        let backlog = match selecting {
            Some(selecting) => selecting.backlog.as_ref(),
            None => self.backlog.as_ref(),
        };
        let held = backlog
            .filter(|b| {
                b.history()
                    .is_some_and(|h| h.generation == screen.history.generation)
            })
            .and_then(|b| b.row(id))
            .map(|(row, _)| row);
        held.or_else(|| selecting?.pinned.get(&id.0))
    }

    /// The logical line around row `id`, as drawn.
    fn line(&self, id: RowId) -> Option<(Vec<&Row>, RowId, usize)> {
        selection::line(id, |id| self.row(id))
    }

    /// Keeps the history rows of the span that are held now.
    fn pin(&mut self) {
        let Some(selecting) = self.selecting.as_ref() else {
            return;
        };
        let (start, end) = selecting.span.ordered();
        let top = selecting.frozen.history.top.0;
        let rows: Vec<(u64, Row)> = (start.row.0..=end.row.0.min(top.saturating_sub(1)))
            .filter(|id| *id < top && !selecting.pinned.contains_key(id))
            .filter_map(|id| Some((id, self.row(RowId(id))?.clone())))
            .collect();
        if let Some(selecting) = self.selecting.as_mut() {
            selecting.pinned.extend(rows);
        }
    }
}

/// Where the selection's ends are drawn, in view pixels: the foot of each.
#[derive(Clone, Copy, Debug, PartialEq, uniffi::Record)]
pub struct SelectionHandles {
    pub start_x: f32,
    pub start_y: f32,
    pub end_x: f32,
    pub end_y: f32,
    /// A row's height, as drawn.
    pub line_height: f32,
}

impl std::fmt::Debug for TerminalView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalView")
            .field("host", &self.host)
            .field("term", &self.term)
            .finish_non_exhaustive()
    }
}

impl TerminalView {
    /// Opens a view of `term` on `host` and attaches it.
    pub(crate) fn open(
        core: Arc<CollieCore>,
        (host, term): (DeviceId, TermId),
        settings_view: RenderSettings,
        locales: &str,
        listener: Box<dyn TerminalListener>,
    ) -> Result<Arc<Self>, TerminalError> {
        let bundled = FONTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(TerminalError::NoFonts)?;
        let listener: Arc<dyn TerminalListener> = Arc::from(listener);
        let renderer = Renderer::new(
            &bundled,
            system_fonts(locales),
            settings(settings_view),
            Arc::new(Relay {
                listener: listener.clone(),
                core: Arc::downgrade(&core),
                host,
                term,
            }),
        )
        .map_err(|e| TerminalError::BadFont {
            reason: e.to_string(),
        })?;
        let view = Arc::new(Self {
            host,
            term,
            view: core.engine().new_view(),
            listener,
            core,
            renderer,
            shown: Mutex::new(Shown::default()),
            wheel: Mutex::new(0.0),
        });
        view.core.views().add(host, term, &view);
        view.core.engine().attach(host, term, view.view);
        Ok(view)
    }

    fn shown(&self) -> std::sync::MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn show(&self, screen: Arc<Screen>) {
        self.shown().screen = Some(screen.clone());
        self.renderer.screen(screen);
    }

    fn backlog(&self, backlog: Arc<Backlog>) {
        let mut shown = self.shown();
        shown.backlog = Some(backlog.clone());
        // While selecting, only history of the frozen screen is drawn: a
        // resize's reflowed history waits for the selection to end.
        let drawn = match shown.selecting.as_mut() {
            Some(selecting) if selecting.matches(&backlog) => {
                selecting.backlog = Some(backlog.clone());
                true
            }
            Some(_) => false,
            None => true,
        };
        shown.pin();
        drop(shown);
        if drawn {
            self.renderer.backlog(backlog);
        }
    }

    fn modes(&self) -> TermModes {
        self.shown().screen.as_ref().map_or(
            TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            |s| s.modes,
        )
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.core
                .engine()
                .input(self.host, self.term, self.view, bytes);
        }
    }

    /// What the person types goes to the screen, so the view follows it.
    fn typed(&self, bytes: Vec<u8>) {
        self.renderer.to_bottom();
        self.send(bytes);
    }

    /// Scrolling there was no room for, as wheel notches for a program on
    /// the alternate screen, over the cell at point `x`, `y` of the view
    /// (the nearest, if it is beside the screen): a program of several
    /// panes scrolls the one under the finger.
    fn wheel(&self, px: f32, x: f32, y: f32) {
        let Some(screen) = self.shown().screen.clone() else {
            return;
        };
        let cell_h = self.renderer.cell_height();
        if cell_h <= 0.0 || screen.cols == 0 || screen.rows == 0 {
            return;
        }
        let (col, row) = wheel_cell(self.renderer.cell_at(x.max(0.0), y.max(0.0)), &screen);
        let mut left = self.wheel.lock().unwrap_or_else(PoisonError::into_inner);
        *left += px;
        let mut bytes = Vec::new();
        while left.abs() >= cell_h {
            let up = *left > 0.0;
            bytes.extend(keys::wheel(up, col, row, screen.modes));
            *left -= cell_h.copysign(*left);
        }
        drop(left);
        self.send(bytes);
    }
}

/// The screen's cell a wheel over `cell` (a row numbered as history is)
/// goes to: the nearest on the screen, or its middle when the point was
/// over nothing drawn.
fn wheel_cell(cell: Option<(RowId, u16)>, screen: &Screen) -> (u16, u16) {
    let last = (screen.cols.saturating_sub(1), screen.rows.saturating_sub(1));
    cell.map_or((screen.cols / 2, screen.rows / 2), |(id, col)| {
        let row = id.0.saturating_sub(screen.history.top.0);
        (
            col.min(last.0),
            u16::try_from(row).map_or(last.1, |r| r.min(last.1)),
        )
    })
}

#[uniffi::export]
impl TerminalView {
    /// Draws into the window `NativeWindows.acquire` returned, from now on.
    ///
    /// # Errors
    /// No window has that ID (already taken, or never acquired).
    pub fn attach_window(&self, window: u64, width: u32, height: u32) -> Result<(), TerminalError> {
        #[cfg(target_os = "android")]
        {
            let window = crate::android::take_window(window).ok_or(TerminalError::NoWindow)?;
            self.renderer.attach(window, width, height);
            Ok(())
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (window, width, height);
            Err(TerminalError::NoWindow)
        }
    }

    /// Hands out pictures for a Canvas this big instead.
    pub fn canvas(&self, width: u32, height: u32) {
        self.renderer.canvas(width, height);
    }

    pub fn resize(&self, width: u32, height: u32) {
        self.renderer.resize(width, height);
    }

    /// Lets go of the window; returns once the render thread has.
    pub fn detach_window(&self) {
        self.renderer.detach();
    }

    pub fn focus(&self, focused: bool) {
        self.renderer.focus(focused);
    }

    /// The keyboard's composing text, shown at the cursor, sent nowhere.
    pub fn preedit(&self, text: String) {
        self.renderer.preedit(text);
    }

    /// Text the keyboard committed.
    pub fn type_text(&self, text: &str) {
        self.typed(keys::typed(text));
    }

    pub fn key(&self, key: KeyView, mods: ModsView) {
        self.typed(keys::encode(key.into(), mods.into(), self.modes()));
    }

    pub fn paste(&self, text: &str) {
        self.typed(keys::paste(text, self.modes()));
    }

    pub fn pinch(&self, scale: f32, x: f32, y: f32) {
        self.renderer.pinch(scale, x, y);
    }

    pub fn pinch_end(&self) {
        self.renderer.pinch_end();
    }

    /// Moves the picture `dx` right and the rows `dy` down (toward
    /// history): how far down they went. On the alternate screen, what
    /// had no room goes to the program as the wheel over point `x`, `y` of
    /// the view (where the finger is, or let go), and counts as moved.
    pub fn pan(&self, dx: f32, dy: f32, x: f32, y: f32) -> f32 {
        let moved = self.renderer.pan(dx, dy);
        if let Some((from, to)) = self.renderer.history_shown() {
            self.core.engine().look(self.host, self.term, from, to);
        }
        let alt = self.modes().bits & TermModes::ALT_SCREEN != 0;
        if alt && dy - moved != 0.0 {
            self.wheel(dy - moved, x, y);
            return dy;
        }
        moved
    }

    /// The address of the link at point `x`, `y` of the view, if any: one
    /// the program marked, or a URL in the text.
    #[must_use]
    /// The image drawn at `(x, y)`, in view pixels, as
    /// [`CollieCore::read_term_image`] takes it: a long press there opens
    /// its original.
    ///
    /// [`CollieCore::read_term_image`]: crate::core::CollieCore::read_term_image
    pub fn image_at(&self, x: f32, y: f32) -> Option<String> {
        self.renderer.image_at(x, y).map(|key| hex(&key.0))
    }

    /// The image `key` (as [`TerminalView::image_at`] names it) as this
    /// view drew it, its largest level: premultiplied RGBA.
    pub fn image_preview(&self, key: &str) -> Option<ImagePreview> {
        let key = core_schema::hex::unhex(key).map(ImageKey)?;
        let bitmap = self.renderer.image_preview(key)?;
        let top = bitmap.levels.first()?;
        Some(ImagePreview {
            width: top.width,
            height: top.height,
            pixels: top.pixels.clone(),
        })
    }

    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let (id, col) = self.renderer.cell_at(x, y)?;
        let shown = self.shown();
        let (rows, _, index) = shown.line(id)?;
        core_reducer::links::link_at(&rows, index, col)
    }

    /// Starts selecting at point `x`, `y`: the word or link there. The view
    /// holds still on the screen as it stands until the selection ends.
    /// False if there is nothing there.
    pub fn select_word(&self, x: f32, y: f32) -> bool {
        let Some((id, col)) = self.renderer.cell_at(x, y) else {
            return false;
        };
        let mut shown = self.shown();
        let span = shown
            .line(id)
            .and_then(|(rows, first, index)| selection::word(&rows, first, index, col));
        let (Some(span), Some(screen)) = (span, shown.screen.clone()) else {
            return false;
        };
        let backlog = shown.backlog.clone().filter(|b| {
            b.history()
                .is_some_and(|h| h.generation == screen.history.generation)
        });
        shown.selecting = Some(Selecting {
            frozen: screen.clone(),
            backlog,
            span,
            pinned: BTreeMap::new(),
        });
        shown.pin();
        drop(shown);
        self.renderer.freeze(Some(screen));
        self.renderer.select(Some(span));
        true
    }

    /// Moves one end of the selection (the first, or the last) to the
    /// boundary nearest point `x`, `y`.
    pub fn select_move(&self, last: bool, x: f32, y: f32) {
        let Some(point) = self.renderer.point_at(x, y) else {
            return;
        };
        let mut shown = self.shown();
        let Some(selecting) = shown.selecting.as_mut() else {
            return;
        };
        let (start, end) = selecting.span.ordered();
        let (anchor, cols) = (if last { start } else { end }, selecting.frozen.cols);
        let point = Point {
            col: point.col.min(cols),
            ..point
        };
        selecting.span = Span {
            anchor,
            head: point,
        };
        let span = selecting.span;
        shown.pin();
        drop(shown);
        self.renderer.select(Some(span));
    }

    /// Where the selection's ends are, while selecting.
    #[must_use]
    pub fn selection_handles(&self) -> Option<SelectionHandles> {
        let span = self.shown().selecting.as_ref()?.span;
        let (start, end) = span.ordered();
        let (start_x, start_y) = self.renderer.place_of(start);
        let (end_x, end_y) = self.renderer.place_of(end);
        Some(SelectionHandles {
            start_x,
            start_y,
            end_x,
            end_y,
            line_height: self.renderer.cell_height(),
        })
    }

    /// The selected text. `None` while rows of it are not at hand: they
    /// are asked for, and copying again takes them.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let shown = self.shown();
        let span = shown.selecting.as_ref()?.span;
        let (start, end) = span.ordered();
        let rows: Option<Vec<&Row>> = (start.row.0..=end.row.0)
            .map(|id| shown.row(RowId(id)))
            .collect();
        if let Some(rows) = rows {
            return Some(selection::text(&span, &rows));
        }
        drop(shown);
        self.core
            .engine()
            .look(self.host, self.term, start.row, RowId(end.row.0 + 1));
        None
    }

    /// Ends the selection: the view follows the screen again.
    pub fn select_none(&self) {
        let mut shown = self.shown();
        if shown.selecting.take().is_some() {
            let backlog = shown.backlog.clone();
            drop(shown);
            self.renderer.select(None);
            self.renderer.freeze(None);
            // The history that came meanwhile, of the screen as it is now.
            if let Some(backlog) = backlog {
                self.renderer.backlog(backlog);
            }
        }
    }

    pub fn settings(&self, settings_view: RenderSettings) {
        self.renderer.settings(settings(settings_view));
    }

    /// The grid a view this big holds at the person's font size.
    #[must_use]
    pub fn grid_for(&self, width: u32, height: u32) -> GridSize {
        let (cols, rows) = self.renderer.grid_for(width, height);
        GridSize { cols, rows }
    }

    /// Takes the terminal over at `grid`: the host resizes it (SIGWINCH).
    pub fn take_over(&self, grid: GridSize) {
        self.core
            .engine()
            .resize(self.host, self.term, self.view, grid.cols, grid.rows);
    }

    #[must_use]
    pub fn diagnostics(&self) -> RenderDiagnostics {
        diagnostics_view(self.renderer.diagnostics())
    }
}

/// Closing the view (Kotlin's `close()`) detaches the terminal.
impl Drop for TerminalView {
    fn drop(&mut self) {
        self.core.views().remove(self.host, self.term, self);
        self.core.engine().detach(self.host, self.term, self.view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::StyleId;
    use core_schema::term::{
        Cell, CellWidth, Color, Cursor, CursorShape, History, Run, Style, StyleEntry, TermRows,
        Underline,
    };

    /// A row of four cells of `text`, one grapheme.
    fn row(text: &str) -> Row {
        Row {
            runs: vec![Run {
                cell: Cell {
                    grapheme: text.to_owned(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: 4,
            }],
            wrapped: false,
            links: Vec::new(),
        }
    }

    /// A screen of generation `generation` whose top row is row 10.
    fn screen(generation: u64) -> Arc<Screen> {
        Arc::new(Screen {
            term_id: TermId(1),
            frame_no: 1,
            cols: 4,
            rows: 1,
            cursor: Cursor {
                col: 0,
                row: 0,
                visible: true,
                blinking: false,
                shape: CursorShape::Block,
            },
            modes: TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            history: History {
                generation,
                first: RowId(0),
                top: RowId(10),
                image_rev: 0,
            },
            styles: BTreeMap::new(),
            lines: vec![row("s")],
            cell_px: core_schema::term::CellPx {
                width: 10,
                height: 20,
            },
            images: Vec::new(),
        })
    }

    /// History of `generation` holding row 5 as `text`.
    fn backlog(generation: u64, text: &str) -> Arc<Backlog> {
        let mut backlog = Backlog::default();
        backlog.follow(
            History {
                generation,
                first: RowId(0),
                top: RowId(10),
                image_rev: 0,
            },
            4,
        );
        for ask in backlog.look(RowId(5), RowId(6)) {
            let rows = (ask.from.0..ask.from.0 + u64::from(ask.count))
                .map(|id| row(if id == 5 { text } else { "-" }))
                .collect();
            let style = Style {
                fg: Color::Default,
                bg: Color::Default,
                underline_color: Color::Default,
                underline: Underline::None,
                attrs: 0,
            };
            let held = backlog.took(
                ask,
                Ok(TermRows {
                    generation,
                    from: ask.from,
                    rows,
                    styles: vec![StyleEntry {
                        id: StyleId(0),
                        style,
                    }],
                    images: Vec::new(),
                    image_rev: 0,
                }),
            );
            assert!(held, "the page was refused");
        }
        Arc::new(backlog)
    }

    /// A resize renumbers the host's history: the selection still reads
    /// the rows of the screen it froze, not the reflowed ones.
    #[test]
    fn a_resize_leaves_a_frozen_selection_its_rows() {
        let frozen = screen(1);
        let mut shown = Shown {
            screen: Some(frozen.clone()),
            backlog: Some(backlog(1, "o")),
            selecting: None,
        };
        let point = Point {
            row: RowId(5),
            col: 0,
        };
        shown.selecting = Some(Selecting {
            frozen,
            backlog: shown.backlog.clone(),
            span: Span {
                anchor: point,
                head: point,
            },
            pinned: BTreeMap::new(),
        });
        // Reflowed history comes, as the view's backlog does.
        let reflowed = backlog(2, "n");
        shown.backlog = Some(reflowed.clone());
        if let Some(selecting) = shown.selecting.as_mut()
            && selecting.matches(&reflowed)
        {
            selecting.backlog = Some(reflowed);
        }
        assert_eq!(shown.row(RowId(5)), Some(&row("o")));
        // Done selecting: the screen as it is now, and its history.
        shown.selecting = None;
        shown.screen = Some(screen(2));
        assert_eq!(shown.row(RowId(5)), Some(&row("n")));
    }

    /// A screen of 4×1 at row 10: the wheel goes to the cell under the
    /// finger, the nearest on the screen when beside it.
    #[test]
    fn the_wheel_goes_to_the_cell_under_the_finger() {
        let screen = screen(1);
        assert_eq!(wheel_cell(Some((RowId(10), 1)), &screen), (1, 0));
        assert_eq!(wheel_cell(Some((RowId(10), 9)), &screen), (3, 0));
        assert_eq!(wheel_cell(Some((RowId(12), 0)), &screen), (0, 0));
        assert_eq!(wheel_cell(Some((RowId(3), 2)), &screen), (2, 0));
        assert_eq!(wheel_cell(None, &screen), (2, 0));
    }
}
