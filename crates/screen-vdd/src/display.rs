//! Windows' display layout, as far as the virtual monitor needs it.
//!
//! - Attaching goes through `SetDisplayConfig` with every active path
//!   passed through as it is and the virtual monitor's path added; Windows
//!   validates that layout before it is applied. (`ChangeDisplaySettingsEx`
//!   cannot attach this monitor.)
//! - Its size and rate, and detaching it, go through
//!   `ChangeDisplaySettingsEx` on its own GDI device alone.
//! - Nothing here addresses any other display.

#![expect(
    unsafe_code,
    reason = "Windows' display configuration API has no safe wrapper in our dependencies"
)]

use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SetDisplayConfig,
};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows_sys::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID, DM_BITSPERPEL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, EnumDisplaySettingsW,
};

use crate::settings::Mode;

/// The virtual monitor's hardware id, as it appears in its device path.
const MONITOR: &str = "#MTT1337#";

/// A screen of the host's own, as it must stay.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct HostScreen {
    adapter: (u32, i32),
    target: u32,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    /// Refresh rate in millihertz.
    refresh: u64,
}

/// One answer of `QueryDisplayConfig`.
struct Layout {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

fn query(flags: u32) -> Result<Layout, String> {
    // The layout can change between sizing and querying: try again then.
    for _ in 0..5 {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        // SAFETY: both out-pointers are valid for writes.
        let status =
            unsafe { GetDisplayConfigBufferSizes(flags, &raw mut path_count, &raw mut mode_count) };
        if status != ERROR_SUCCESS {
            return Err(format!("GetDisplayConfigBufferSizes: {status}"));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: the arrays hold as many elements as the counts say; the
        // topology id may be null when the flags do not ask for it.
        let status = unsafe {
            QueryDisplayConfig(
                flags,
                &raw mut path_count,
                paths.as_mut_ptr(),
                &raw mut mode_count,
                modes.as_mut_ptr(),
                null_mut(),
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != ERROR_SUCCESS {
            return Err(format!("QueryDisplayConfig: {status}"));
        }
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        return Ok(Layout { paths, modes });
    }
    Err("the display layout kept changing while it was read".to_owned())
}

fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

fn header(
    kind: i32,
    size: usize,
    adapter: windows_sys::Win32::Foundation::LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: u32::try_from(size).unwrap_or(u32::MAX),
        adapterId: adapter,
        id,
    }
}

/// The device path of the monitor on `path`'s target.
fn monitor(path: &DISPLAYCONFIG_PATH_INFO) -> String {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(),
            path.targetInfo.adapterId,
            path.targetInfo.id,
        ),
        ..Default::default()
    };
    // SAFETY: the header starts a DISPLAYCONFIG_TARGET_DEVICE_NAME whose
    // size it states.
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut name.header) } != 0 {
        return String::new();
    }
    text(&name.monitorDevicePath)
}

/// The GDI device (`\\.\DISPLAYn`) of `path`'s source.
fn gdi_name(path: &DISPLAYCONFIG_PATH_INFO) -> Result<String, String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: header(
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
            path.sourceInfo.adapterId,
            path.sourceInfo.id,
        ),
        ..Default::default()
    };
    // SAFETY: as in `monitor`, for a DISPLAYCONFIG_SOURCE_DEVICE_NAME.
    let status = unsafe { DisplayConfigGetDeviceInfo(&raw mut name.header) };
    if status != 0 {
        return Err(format!(
            "DisplayConfigGetDeviceInfo (source name): {status}"
        ));
    }
    Ok(text(&name.viewGdiDeviceName))
}

fn is_virtual(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    monitor(path).to_ascii_uppercase().contains(MONITOR)
}

const fn active(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
}

/// The host's own screens that are on now, in a fixed order.
pub(crate) fn host_screens() -> Result<Vec<HostScreen>, String> {
    let layout = query(QDC_ONLY_ACTIVE_PATHS)?;
    let mut out = Vec::new();
    for path in layout.paths.iter().filter(|p| active(p) && !is_virtual(p)) {
        // SAFETY: without QDC_VIRTUAL_MODE_AWARE the union holds the index.
        let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
        let source = layout
            .modes
            .get(index as usize)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            // SAFETY: a source mode's union holds a source mode.
            .map(|m| unsafe { m.Anonymous.sourceMode })
            .ok_or("a screen of the host's has no source mode")?;
        let rate = path.targetInfo.refreshRate;
        out.push(HostScreen {
            adapter: (
                path.targetInfo.adapterId.LowPart,
                path.targetInfo.adapterId.HighPart,
            ),
            target: path.targetInfo.id,
            width: source.width,
            height: source.height,
            x: source.position.x,
            y: source.position.y,
            refresh: if rate.Denominator == 0 {
                0
            } else {
                u64::from(rate.Numerator) * 1000 / u64::from(rate.Denominator)
            },
        });
    }
    out.sort();
    if out.is_empty() {
        return Err("Windows reports no screen of the host's own".to_owned());
    }
    Ok(out)
}

/// The virtual monitor's GDI device, when it is on the desktop.
pub(crate) fn shown() -> Result<Option<String>, String> {
    let layout = query(QDC_ONLY_ACTIVE_PATHS)?;
    layout
        .paths
        .iter()
        .find(|p| active(p) && is_virtual(p))
        .map(gdi_name)
        .transpose()
}

/// Whether the virtual monitor is connected, on the desktop or not.
pub(crate) fn connected() -> Result<bool, String> {
    Ok(query(QDC_ALL_PATHS)?
        .paths
        .iter()
        .any(|p| p.targetInfo.targetAvailable != 0 && is_virtual(p)))
}

/// Puts the virtual monitor on the desktop beside the host's screens and
/// returns its GDI device. Every active path is passed through unchanged;
/// Windows validates the layout before it is applied.
pub(crate) fn attach() -> Result<String, String> {
    let layout = query(QDC_ALL_PATHS)?;
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> =
        layout.paths.iter().copied().filter(active).collect();
    let taken = |p: &DISPLAYCONFIG_PATH_INFO| {
        paths.iter().any(|a| {
            a.sourceInfo.adapterId.LowPart == p.sourceInfo.adapterId.LowPart
                && a.sourceInfo.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
                && a.sourceInfo.id == p.sourceInfo.id
        })
    };
    let mut path = *layout
        .paths
        .iter()
        .find(|p| !active(p) && p.targetInfo.targetAvailable != 0 && is_virtual(p) && !taken(p))
        .ok_or("the virtual monitor is not connected (is the Virtual Display Driver enabled?)")?;
    path.flags = DISPLAYCONFIG_PATH_ACTIVE;
    path.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    paths.push(path);
    let set = |flags: u32| {
        // SAFETY: the arrays and their lengths match; the active paths'
        // mode indices point into `modes`, as Windows returned them.
        unsafe {
            SetDisplayConfig(
                u32::try_from(paths.len()).unwrap_or(u32::MAX),
                paths.as_ptr(),
                u32::try_from(layout.modes.len()).unwrap_or(u32::MAX),
                layout.modes.as_ptr(),
                SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | flags,
            )
        }
    };
    let status = set(SDC_VALIDATE);
    if status != 0 {
        return Err(format!(
            "Windows would not take the layout with the virtual monitor: {status}"
        ));
    }
    let status = set(SDC_APPLY | SDC_SAVE_TO_DATABASE);
    if status != 0 {
        return Err(format!(
            "Windows did not apply the layout with the virtual monitor: {status}"
        ));
    }
    shown()?.ok_or_else(|| "the virtual monitor did not come on".to_owned())
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(Some(0)).collect()
}

fn change(device: &str, mode: &DEVMODEW) -> Result<(), String> {
    let name = wide(device);
    // SAFETY: `name` is NUL-terminated UTF-16 and `mode` a DEVMODEW whose
    // dmSize is set; no window or parameter is passed.
    let status = unsafe {
        ChangeDisplaySettingsExW(name.as_ptr(), mode, null_mut(), CDS_UPDATEREGISTRY, null())
    };
    if status == DISP_CHANGE_SUCCESSFUL {
        Ok(())
    } else {
        Err(format!("ChangeDisplaySettingsEx on {device}: {status}"))
    }
}

fn devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: u16::try_from(size_of::<DEVMODEW>()).unwrap_or(u16::MAX),
        ..Default::default()
    }
}

/// Sets the virtual monitor at `device` to `mode`.
pub(crate) fn set_mode(device: &str, mode: Mode) -> Result<(), String> {
    let mut m = devmode();
    m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_BITSPERPEL;
    m.dmPelsWidth = u32::from(mode.width);
    m.dmPelsHeight = u32::from(mode.height);
    m.dmDisplayFrequency = u32::from(mode.fps);
    m.dmBitsPerPel = 32;
    change(device, &m)
}

/// Takes the virtual monitor at `device` off the desktop.
pub(crate) fn detach(device: &str) -> Result<(), String> {
    let mut m = devmode();
    m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION;
    change(device, &m)
}

/// Whether `device` offers `mode`.
pub(crate) fn offers(device: &str, mode: Mode) -> bool {
    let name = wide(device);
    let mut m = devmode();
    let mut index = 0;
    // SAFETY: `name` is NUL-terminated UTF-16; `m` is a DEVMODEW whose
    // dmSize is set.
    while unsafe { EnumDisplaySettingsW(name.as_ptr(), index, &raw mut m) } != 0 {
        if m.dmPelsWidth == u32::from(mode.width)
            && m.dmPelsHeight == u32::from(mode.height)
            && m.dmDisplayFrequency == u32::from(mode.fps)
        {
            return true;
        }
        index += 1;
    }
    false
}
