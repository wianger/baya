//! A terminal on screen (design §9): [`TerminalView`] attaches a host's
//! terminal and draws every screen the engine folds, on its own render
//! thread, without the screens crossing into Kotlin. Keys, pastes and the
//! keyboard's composing text come back the other way.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use core_reducer::Screen;
use core_schema::ids::{DeviceId, TermId};
use core_schema::term::TermModes;
use term_render::{
    Backend, Bundled, Diagnostics, Events, Fallback, FontFile, Picture, Renderer, Rgb, Settings,
    Theme,
};

use crate::core::CockpitCore;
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

struct Relay(Box<dyn TerminalListener>);

impl Events for Relay {
    fn backend(&self, diagnostics: Diagnostics) {
        self.0.on_backend(diagnostics_view(diagnostics));
    }

    fn picture(&self, picture: Picture) {
        self.0
            .on_picture(picture.width, picture.height, picture.pixels);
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
    core: Arc<CockpitCore>,
    renderer: Renderer,
    modes: Mutex<TermModes>,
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
        core: Arc<CockpitCore>,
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
        let renderer = Renderer::new(
            &bundled,
            system_fonts(locales),
            settings(settings_view),
            Arc::new(Relay(listener)),
        )
        .map_err(|e| TerminalError::BadFont {
            reason: e.to_string(),
        })?;
        let view = Arc::new(Self {
            host,
            term,
            core,
            renderer,
            modes: Mutex::new(TermModes {
                bits: 0,
                kitty_keyboard: 0,
            }),
        });
        view.core.views().add(host, term, &view);
        view.core.engine().attach(host, term);
        Ok(view)
    }

    fn show(&self, screen: Arc<Screen>) {
        *self.modes.lock().unwrap_or_else(PoisonError::into_inner) = screen.modes;
        self.renderer.screen(screen);
    }

    fn modes(&self) -> TermModes {
        *self.modes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.core.engine().input(self.host, self.term, bytes);
        }
    }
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
        self.send(keys::typed(text));
    }

    pub fn key(&self, key: KeyView, mods: ModsView) {
        self.send(keys::encode(key.into(), mods.into(), self.modes()));
    }

    pub fn paste(&self, text: &str) {
        self.send(keys::paste(text, self.modes()));
    }

    pub fn pinch(&self, scale: f32, x: f32, y: f32) {
        self.renderer.pinch(scale, x, y);
    }

    pub fn pinch_end(&self) {
        self.renderer.pinch_end();
    }

    pub fn pan(&self, dx: f32, dy: f32) {
        self.renderer.pan(dx, dy);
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
            .resize(self.host, self.term, grid.cols, grid.rows);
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
        self.core.engine().detach(self.host, self.term);
    }
}
