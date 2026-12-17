//! The texture table file (`texpack.bin`) that the title's packed textures
//! need. It is not part of the source or the release: each user supplies
//! their own copy. It is looked for at `BEER_TEXPACK`, beside `beer.exe` and
//! in the data folder; when none of those is the right file, a message and
//! a Windows Open File window ask for it, and a copy is kept beside
//! `beer.exe` (or in the data folder when that folder cannot be written).
//! Any file name is accepted: the contents are checked
//! ([`beer_formats::texpack::verify`]).

use std::path::{Path, PathBuf};

use anyhow::Result;
use beer_formats::{texpack, texpack_fast};

/// The name a copy is kept under.
const FILE: &str = "texpack.bin";
const CAPTION: &str = "Beer";

/// Installs the table file for this run, asking for it if it is not found.
pub fn ensure(data_dir: &Path) -> Result<()> {
    if texpack::is_installed() {
        return Ok(());
    }
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(FILE)));
    let in_data = data_dir.join(FILE);
    let mut places: Vec<PathBuf> = std::env::var_os("BEER_TEXPACK").map(PathBuf::from).into_iter().collect();
    places.extend(beside.clone());
    places.push(in_data.clone());

    let mut problem: Option<String> = None;
    for path in &places {
        let Ok(bytes) = std::fs::read(path) else { continue };
        match texpack::install(bytes.clone()) {
            Ok(()) => {
                texpack_fast::install(&bytes);
                println!("texpack        {}", path.display());
                return Ok(());
            }
            Err(e) => problem = Some(format!("{}: {e}", path.display())),
        }
    }

    let mut intro = String::from(
        "Beer needs the texture table file (texpack.bin). It is not included with Beer.\n\n\
         Choose your copy of the file in the next window. Beer keeps a copy of it, so you are asked only once.",
    );
    if let Some(problem) = &problem {
        intro = format!("{intro}\n\nThe file found was not the right one:\n{problem}");
    }
    if !ask(&intro) {
        cancelled();
    }
    loop {
        let Some(chosen) = pick_file() else { cancelled() };
        let bytes = match std::fs::read(&chosen) {
            Ok(bytes) => bytes,
            Err(e) => {
                if !ask(&format!("{} could not be read: {e}\n\nChoose the file again?", chosen.display())) {
                    cancelled();
                }
                continue;
            }
        };
        if let Err(e) = texpack::verify(&bytes) {
            if !ask(&format!("{} is not the texture table file ({e}).\n\nChoose the file again?", chosen.display())) {
                cancelled();
            }
            continue;
        }
        let kept = [beside.clone(), Some(in_data.clone())].into_iter().flatten().find(|dest| keep(dest, &bytes));
        match &kept {
            Some(dest) => println!("texpack        {} (copied from {})", dest.display(), chosen.display()),
            None => println!("texpack        {} (could not keep a copy)", chosen.display()),
        }
        texpack::install(bytes.clone())?;
        texpack_fast::install(&bytes);
        return Ok(());
    }
}

/// Writes a copy at `dest`; false when the folder cannot be written.
fn keep(dest: &Path, bytes: &[u8]) -> bool {
    if dest.is_file() && std::fs::read(dest).is_ok_and(|old| old == bytes) {
        return true;
    }
    if let Some(dir) = dest.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    let part = dest.with_extension("bin.part");
    if std::fs::write(&part, bytes).is_err() {
        let _ = std::fs::remove_file(&part);
        return false;
    }
    std::fs::rename(&part, dest).is_ok() || {
        let _ = std::fs::remove_file(&part);
        false
    }
}

fn cancelled() -> ! {
    tell(
        "Beer cannot run without the texture table file (texpack.bin).\n\n\
         Start Beer again and choose the file, or set it in the launcher (System > Texture tables).",
    );
    eprintln!("texpack: no texture table file was chosen; the run is cancelled");
    std::process::exit(2);
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn ask(text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDOK, MB_ICONINFORMATION, MB_OKCANCEL, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    };
    let (text, caption) = (wide(text), wide(CAPTION));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
    let answer = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OKCANCEL | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    answer == IDOK
}

#[cfg(windows)]
fn tell(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW};
    let (text, caption) = (wide(text), wide(CAPTION));
    // SAFETY: as in `ask`.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

/// The Open File window; `None` when the user closes it.
#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = "Texture tables (*.bin)\0*.bin\0All files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title = wide("Beer: choose texpack.bin");
    let mut file = vec![0u16; 32 * 1024];
    // SAFETY: an all-zero OPENFILENAMEW is a valid starting point (null
    // pointers, no hook); every pointer set below outlives the call.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    // SAFETY: `ofn` is initialised above and its buffers are alive.
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&file[..len])))
}

#[cfg(not(windows))]
fn ask(text: &str) -> bool {
    eprintln!("{text}");
    false
}

#[cfg(not(windows))]
fn tell(text: &str) {
    eprintln!("{text}");
}

#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    None
}

