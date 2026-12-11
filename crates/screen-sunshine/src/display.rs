//! The screen Sunshine streams: the host's main one.

use core_ports::PortResult;

/// The screen a stream shows.
pub trait Display: Send + Sync {
    /// Its size in pixels as it is now.
    ///
    /// # Errors
    /// The system does not say.
    fn size(&self) -> PortResult<(u16, u16)>;
}

/// The host's main screen, which Sunshine captures when it is told no
/// other (`collie screen setup` leaves `output_name` unset).
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MainScreen;

#[cfg(windows)]
impl Display for MainScreen {
    #[expect(
        unsafe_code,
        reason = "Windows' display settings API has no safe wrapper in our dependencies"
    )]
    fn size(&self) -> PortResult<(u16, u16)> {
        use windows_sys::Win32::Graphics::Gdi::{
            DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
        };

        let mut mode = DEVMODEW {
            dmSize: u16::try_from(size_of::<DEVMODEW>()).expect("DEVMODEW fits a u16"),
            ..Default::default()
        };
        // No device: the main screen. Its pixels, rotation included.
        // SAFETY: `mode` is a DEVMODEW with its size set, as the call asks.
        let ok =
            unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &raw mut mode) };
        if ok == 0 {
            return Err(core_ports::PortError::Io(
                "Windows did not say the main screen's mode".to_owned(),
            ));
        }
        let side = |pixels: u32| {
            u16::try_from(pixels)
                .map_err(|_| core_ports::PortError::Io(format!("a screen {pixels} pixels across")))
        };
        Ok((side(mode.dmPelsWidth)?, side(mode.dmPelsHeight)?))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{Display as _, MainScreen};

    #[test]
    fn the_main_screen_has_a_size() {
        let (width, height) = MainScreen.size().unwrap();
        assert!(width > 0 && height > 0, "{width}x{height}");
    }
}
