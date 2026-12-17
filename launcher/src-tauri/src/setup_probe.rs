//! What the first-run onboarding asks the PC: the displays to play on, the kind of drive the
//! game is on, and a copy of the player's files before it changes them.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

/// A display attached to the desktop.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    /// Its device name (`\\.\DISPLAY2`): what `BEER_DISPLAY` names.
    pub device: String,
    /// The monitor's own name where Windows gives one.
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Refresh rate in Hz, 0 when unknown.
    pub hz: u32,
    pub primary: bool,
}

/// The displays attached to the desktop, the primary first.
#[cfg(windows)]
pub fn displays() -> Vec<Display> {
    use windows::{
        Win32::Graphics::Gdi::{DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW},
        core::PCWSTR,
    };
    const ATTACHED_TO_DESKTOP: u32 = 0x1;
    const PRIMARY: u32 = 0x4;
    let text = |wide: &[u16]| {
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end]).trim().to_owned()
    };
    let mut list = Vec::new();
    for index in 0..16 {
        let mut device = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        // SAFETY: a sized structure Windows fills; no device name lists the adapters' outputs.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        // The flags' type differs between crate versions; both are one u32.
        // SAFETY: `StateFlags` is a u32 or a transparent wrapper of one.
        let flags: u32 = unsafe { std::mem::transmute_copy(&device.StateFlags) };
        if flags & ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: the device's own name, nul-terminated in its array; the mode is sized above.
        if !unsafe { EnumDisplaySettingsW(PCWSTR(device.DeviceName.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool()
        {
            continue;
        }
        let mut monitor = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        // SAFETY: as above, for the monitor on this output.
        let named = unsafe { EnumDisplayDevicesW(PCWSTR(device.DeviceName.as_ptr()), 0, &mut monitor, 0) }.as_bool();
        list.push(Display {
            device: text(&device.DeviceName),
            name: if named { text(&monitor.DeviceString) } else { String::new() },
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            hz: mode.dmDisplayFrequency,
            primary: flags & PRIMARY != 0,
        });
    }
    sort_primary_first(&mut list);
    list
}

#[cfg(not(windows))]
pub fn displays() -> Vec<Display> {
    Vec::new()
}

fn sort_primary_first(list: &mut [Display]) {
    list.sort_by_key(|display| !display.primary);
}

/// The kind of drive a folder is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Drive {
    Nvme,
    Ssd,
    Hdd,
    Unknown,
}

/// The drive letter `path` starts with (`C:`), if it does.
fn drive_letter(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// What `seek_penalty` (whether the drive seeks) and `bus` (the adapter's bus type) say.
fn drive_from(seek_penalty: Option<bool>, bus: Option<u8>) -> Drive {
    /// `STORAGE_BUS_TYPE`'s NVMe.
    const BUS_NVME: u8 = 17;
    match (seek_penalty, bus) {
        (_, Some(BUS_NVME)) => Drive::Nvme,
        (Some(true), _) => Drive::Hdd,
        (Some(false), _) => Drive::Ssd,
        _ => Drive::Unknown,
    }
}

/// The kind of drive `path` is on: asked of the volume's device (one disk per volume; a
/// spanned or network volume is unknown).
#[cfg(windows)]
pub fn drive_kind(path: &Path) -> Drive {
    use windows::{
        Win32::{
            Foundation::CloseHandle,
            Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
            System::IO::DeviceIoControl,
        },
        core::HSTRING,
    };
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_ADAPTER_PROPERTY: u32 = 1;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    let Some(letter) = drive_letter(path) else { return Drive::Unknown };
    let volume = HSTRING::from(format!(r"\\.\{letter}"));
    // SAFETY: opening a volume for queries only (no access rights asked).
    let Ok(handle) = (unsafe {
        CreateFileW(&volume, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None)
    }) else {
        return Drive::Unknown;
    };
    let ask = |property: u32, at: usize| -> Option<u8> {
        // STORAGE_PROPERTY_QUERY: the property, a standard query (0), no parameters.
        let query: [u32; 3] = [property, 0, 0];
        let mut out = [0u8; 64];
        let mut got = 0u32;
        // SAFETY: plain buffers of the sizes given; the handle is the volume opened above.
        unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(query.as_ptr().cast()),
                std::mem::size_of_val(&query) as u32,
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut got),
                None,
            )
        }
        .ok()?;
        (got as usize > at).then_some(out[at])
    };
    // DEVICE_SEEK_PENALTY_DESCRIPTOR: Version, Size, then IncursSeekPenalty (offset 8).
    let seek_penalty = ask(STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, 8).map(|b| b != 0);
    // STORAGE_ADAPTER_DESCRIPTOR: five u32s and four bytes, then BusType (offset 24).
    let bus = ask(STORAGE_ADAPTER_PROPERTY, 24);
    // SAFETY: the handle opened above, closed once.
    let _ = unsafe { CloseHandle(handle) };
    drive_from(seek_penalty, bus)
}

#[cfg(not(windows))]
pub fn drive_kind(_path: &Path) -> Drive {
    Drive::Unknown
}

/// Copies of `files` that exist, beside each as `<name>.before-setup` (an older copy is kept
/// as it is: the first one holds what the player had before Beer's first setup). The copies
/// made, to show.
pub fn backup(files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut made = Vec::new();
    for file in files.iter().filter(|file| file.is_file()) {
        let mut name = file.file_name().context("a file name")?.to_os_string();
        name.push(".before-setup");
        let copy = file.with_file_name(name);
        if copy.exists() {
            continue;
        }
        std::fs::copy(file, &copy).with_context(|| format!("Copying {}", file.display()))?;
        made.push(copy);
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_letters_are_read_from_plain_and_long_paths() {
        assert_eq!(drive_letter(Path::new(r"e:\beer")), Some("E:".into()));
        assert_eq!(drive_letter(Path::new(r"\\?\D:\Games")), Some("D:".into()));
        assert_eq!(drive_letter(Path::new(r"\\server\share\game")), None);
        assert_eq!(drive_letter(Path::new("relative")), None);
    }

    #[test]
    fn the_drive_kind_follows_the_bus_then_the_seek_penalty() {
        assert_eq!(drive_from(Some(false), Some(17)), Drive::Nvme);
        assert_eq!(drive_from(None, Some(17)), Drive::Nvme);
        assert_eq!(drive_from(Some(false), Some(11)), Drive::Ssd);
        assert_eq!(drive_from(Some(true), Some(11)), Drive::Hdd);
        assert_eq!(drive_from(None, None), Drive::Unknown);
    }

    #[test]
    fn the_primary_display_comes_first() {
        let display = |device: &str, primary| Display {
            device: device.into(),
            name: String::new(),
            width: 1920,
            height: 1080,
            hz: 60,
            primary,
        };
        let mut list = vec![display("2", false), display("1", true), display("3", false)];
        sort_primary_first(&mut list);
        assert_eq!(list.iter().map(|d| d.device.as_str()).collect::<Vec<_>>(), ["1", "2", "3"]);
    }

    #[test]
    fn a_backup_is_made_once_and_never_over_an_older_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("launcher-config.json");
        std::fs::write(&file, "first").unwrap();
        let missing = dir.path().join("settings.ini");
        assert_eq!(backup(&[file.clone(), missing]).unwrap().len(), 1);
        std::fs::write(&file, "second").unwrap();
        assert!(backup(std::slice::from_ref(&file)).unwrap().is_empty());
        let copy = dir.path().join("launcher-config.json.before-setup");
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "first");
    }
}
