//! Android only (design §9): native windows from Java `Surface`s for the
//! terminal renderer, and the system's fonts through `AFontMatcher` for
//! text the bundled fonts lack, mapped rather than read.

#![expect(
    unsafe_code,
    reason = "the NDK's C API: ANativeWindow, AFontMatcher, mmap"
)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use term_render::rwh::{
    AndroidNdkWindowHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
    RawWindowHandle, WindowHandle,
};
use term_render::{Fallback, FontData, SystemFont};

/// An acquired `ANativeWindow`, released when dropped.
#[derive(Debug)]
pub(crate) struct AndroidWindow(NonNull<ndk_sys::ANativeWindow>);

// SAFETY: an ANativeWindow is reference counted and safe to use from any
// thread; this one stays acquired until dropped.
unsafe impl Send for AndroidWindow {}
// SAFETY: as above; the handle is only ever read.
unsafe impl Sync for AndroidWindow {}

impl HasWindowHandle for AndroidWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(self.0.cast()));
        // SAFETY: the window is acquired for as long as `self` lives.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for AndroidWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

impl Drop for AndroidWindow {
    fn drop(&mut self) {
        // SAFETY: acquired by `ANativeWindow_fromSurface`, released once.
        unsafe { ndk_sys::ANativeWindow_release(self.0.as_ptr()) }
    }
}

/// Windows acquired and not yet attached, by the ID Kotlin holds.
static WINDOWS: Mutex<BTreeMap<u64, AndroidWindow>> = Mutex::new(BTreeMap::new());
static NEXT_WINDOW: AtomicU64 = AtomicU64::new(1);

/// The window acquired as `id`, for the renderer to own.
pub(crate) fn take_window(id: u64) -> Option<term_render::Window> {
    let window = WINDOWS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&id)?;
    Some(Arc::new(window))
}

/// `NativeWindows.acquire(surface)`: the surface's window, held under an
/// ID for `TerminalView.attachWindow`; 0 when it has none.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_wianger_cockpit_ffi_NativeWindows_acquire(
    env: *mut c_void,
    _class: *mut c_void,
    surface: *mut c_void,
) -> i64 {
    // SAFETY: JNI calls this with its live environment and a local
    // reference to an android.view.Surface.
    let window = unsafe { ndk_sys::ANativeWindow_fromSurface(env.cast(), surface.cast()) };
    let Some(window) = NonNull::new(window) else {
        return 0;
    };
    let id = NEXT_WINDOW.fetch_add(1, Ordering::Relaxed);
    WINDOWS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id, AndroidWindow(window));
    i64::try_from(id).unwrap_or(0)
}

/// `NativeWindows.release(id)`: a window acquired but never attached.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_wianger_cockpit_ffi_NativeWindows_release(
    _env: *mut c_void,
    _class: *mut c_void,
    id: i64,
) {
    if let Ok(id) = u64::try_from(id) {
        WINDOWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }
}

/// The system's font matching, for one renderer's thread.
pub(crate) struct SystemFonts {
    matcher: NonNull<ndk_sys::AFontMatcher>,
}

// SAFETY: the matcher is only ever used by the one thread that owns it
// (the renderer's); it moves there once.
unsafe impl Send for SystemFonts {}

impl SystemFonts {
    /// A matcher preferring `locales` (BCP 47, comma separated).
    pub(crate) fn new(locales: &str) -> Self {
        // SAFETY: creates a matcher we own until drop.
        let matcher = NonNull::new(unsafe { ndk_sys::AFontMatcher_create() })
            .expect("AFontMatcher_create never fails");
        if let Ok(tags) = CString::new(locales) {
            // SAFETY: a valid matcher and a NUL-terminated string it copies.
            unsafe { ndk_sys::AFontMatcher_setLocales(matcher.as_ptr(), tags.as_ptr()) };
        }
        Self { matcher }
    }
}

impl Drop for SystemFonts {
    fn drop(&mut self) {
        // SAFETY: created in `new`, destroyed once.
        unsafe { ndk_sys::AFontMatcher_destroy(self.matcher.as_ptr()) }
    }
}

impl Fallback for SystemFonts {
    fn find(&mut self, text: &str, bold: bool, italic: bool) -> Option<SystemFont> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let len = u32::try_from(utf16.len()).ok()?;
        let mut run = 0u32;
        // SAFETY: a valid matcher; the family is NUL-terminated; the text
        // pointer and length describe `utf16`; `run` outlives the call.
        let font = unsafe {
            ndk_sys::AFontMatcher_setStyle(
                self.matcher.as_ptr(),
                if bold { 700 } else { 400 },
                italic,
            );
            ndk_sys::AFontMatcher_match(
                self.matcher.as_ptr(),
                c"monospace".as_ptr(),
                utf16.as_ptr(),
                len,
                &raw mut run,
            )
        };
        let font = NonNull::new(font)?;
        // SAFETY: a font the matcher returned, read and then closed once;
        // the path string lives until the close.
        let (path, index) = unsafe {
            let path = CStr::from_ptr(ndk_sys::AFont_getFontFilePath(font.as_ptr()))
                .to_str()
                .map(str::to_owned);
            let index = ndk_sys::AFont_getCollectionIndex(font.as_ptr());
            ndk_sys::AFont_close(font.as_ptr());
            (path, index)
        };
        // The font must draw the whole grapheme, not just its start.
        (run == len).then_some(())?;
        Some(SystemFont {
            path: path.ok()?,
            index: u32::try_from(index).ok()?,
        })
    }

    fn load(&mut self, font: &SystemFont) -> Option<FontData> {
        let file = std::fs::File::open(&font.path).ok()?;
        // SAFETY: system font files are read-only and never change while
        // the system runs.
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        Some(Arc::new(map))
    }
}
