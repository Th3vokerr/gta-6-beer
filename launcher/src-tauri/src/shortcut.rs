//! A desktop shortcut to the launcher, "Beer", with the launcher's
//! own icon or an `.ico` the player picks. A picked icon is copied beside the
//! launcher first, so the shortcut keeps it when the original moves.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

#[cfg(not(target_os = "linux"))]
const NAME: &str = "Beer.lnk";
/// On Linux, a desktop entry (freedesktop.org).
#[cfg(target_os = "linux")]
const NAME: &str = "beer.desktop";
/// The copy of a picked icon, beside the launcher.
const ICON_COPY: &str = "desktop-icon.ico";

fn launcher() -> Result<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe().context("Finding the launcher")?;
    let dir = exe.parent().context("The launcher has no folder")?.to_owned();
    Ok((exe, dir))
}

/// Whether the shortcut is on the desktop.
pub fn exists() -> bool {
    desktop().is_ok_and(|dir| dir.join(NAME).is_file())
}

/// Puts the shortcut on the desktop (replacing an older one) and returns its path.
pub fn create(icon: Option<&Path>) -> Result<PathBuf> {
    let (exe, dir) = launcher()?;
    let icon = match icon {
        Some(picked) => {
            ensure!(
                picked.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ico")) && picked.is_file(),
                "Choose an icon file (.ico)."
            );
            let copy = dir.join(ICON_COPY);
            if picked != copy && std::fs::copy(picked, &copy).is_ok() { copy } else { picked.to_owned() }
        }
        None => exe.clone(),
    };
    let target = desktop()?.join(NAME);
    save_link(&exe, &dir, &icon, &target)?;
    Ok(target)
}

#[cfg(windows)]
fn desktop() -> Result<PathBuf> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };
    // SAFETY: the returned string is read, then freed with the COM allocator as documented.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).context("Finding the desktop")?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(PathBuf::from(text.context("Reading the desktop folder")?))
    }
}

#[cfg(windows)]
fn save_link(exe: &Path, dir: &Path, icon: &Path, target: &Path) -> Result<()> {
    use windows::{
        Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
        },
        Win32::UI::Shell::{IShellLinkW, ShellLink},
        core::{HSTRING, Interface},
    };
    // SAFETY: COM is initialized for this thread first (an already initialized
    // thread answers S_FALSE or RPC_E_CHANGED_MODE, both fine to go on with);
    // every string is an owned HSTRING that outlives its call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("Making the shortcut")?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        link.SetDescription(&HSTRING::from("Beer"))?;
        link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(target.as_os_str()), true).context("Saving the shortcut on the desktop")?;
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn desktop() -> Result<PathBuf> {
    anyhow::bail!("Desktop shortcuts are made on Windows only.")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn save_link(_: &Path, _: &Path, _: &Path, _: &Path) -> Result<()> {
    anyhow::bail!("Desktop shortcuts are made on Windows only.")
}

/// The desktop folder: `xdg-user-dir DESKTOP`, or `~/Desktop`.
#[cfg(target_os = "linux")]
fn desktop() -> Result<PathBuf> {
    let asked = std::process::Command::new("xdg-user-dir")
        .arg("DESKTOP")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
        .filter(|dir| dir.is_absolute() && dir.is_dir());
    let dir = match asked {
        Some(dir) => dir,
        None => PathBuf::from(std::env::var_os("HOME").context("Finding the home folder")?).join("Desktop"),
    };
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn save_link(exe: &Path, dir: &Path, icon: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // The launcher itself has no icon on Linux: the archive's `icon.png`.
    let icon = if icon == exe { dir.join("icon.png") } else { icon.to_owned() };
    if let Some(desktop) = target.parent() {
        std::fs::create_dir_all(desktop).context("Finding the desktop")?;
    }
    std::fs::write(target, desktop_entry(exe, dir, &icon)).context("Saving the shortcut on the desktop")?;
    // Desktops start only entries that may be run.
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755)).context("Saving the shortcut on the desktop")?;
    Ok(())
}

/// A desktop entry that starts `exe` in `dir`.
#[cfg(any(target_os = "linux", test))]
fn desktop_entry(exe: &Path, dir: &Path, icon: &Path) -> String {
    // `Exec` quotes an argument in double quotes and escapes `"`, `` ` ``,
    // `$` and `\` in it; a `%` is doubled. Other keys take plain strings.
    let mut exec = String::from("\"");
    for c in exe.to_string_lossy().chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                exec.push('\\');
                exec.push(c);
            }
            '%' => exec.push_str("%%"),
            _ => exec.push(c),
        }
    }
    exec.push('"');
    // `\` escapes in a desktop entry's strings, so it is escaped once more.
    let exec = exec.replace('\\', "\\\\");
    let plain = |path: &Path| path.to_string_lossy().replace(['\n', '\r'], " ");
    format!(
        "[Desktop Entry]\nType=Application\nName=Beer\nComment=Beer launcher\nExec={exec}\nPath={}\nIcon={}\nTerminal=false\nCategories=Game;\n",
        plain(dir),
        plain(icon)
    )
}

#[cfg(test)]
#[test]
fn desktop_entries_quote_the_program() {
    let entry = desktop_entry(Path::new("/games/my $beer/beer-launcher"), Path::new("/games/my $beer"), Path::new("/games/icon.png"));
    assert!(entry.contains("Exec=\"/games/my \\\\$beer/beer-launcher\"\n"), "{entry}");
    assert!(entry.contains("Path=/games/my $beer\n"));
    assert!(entry.starts_with("[Desktop Entry]\n"));
}
