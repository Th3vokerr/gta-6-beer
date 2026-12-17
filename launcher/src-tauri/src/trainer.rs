//! The optional trainer menu, off by default. Beer ships its files in a
//! `trainer` folder beside the launcher; turning it on copies them into
//! `<data folder>\trainer`, and Play then points `BEER_MODS_DIR` there (the
//! mod loader loads the host DLL, which loads the menu's `.asi`). Prepare
//! Shaders never sets it, and with the option off nothing is set.
//!
//! The copy only adds: a file the user put there, or changed, is never
//! replaced, and the menu's own `.ini` (its keys and options) is never
//! touched. Only a host DLL or `.asi` that is byte for byte one Beer shipped
//! is updated to the one this Beer ships.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// The folder name, beside the launcher and in the data folder.
pub const DIR: &str = "trainer";
/// The host DLL the mod loader looks for, and the menu it loads.
pub const HOST: &str = "ViceHook.dll";
pub const MENU: &str = "AshleysUtils.asi";
/// The menu's settings, written by the menu itself.
pub const INI: &str = "AshleysUtils.ini";

/// SHA-256 of every host DLL and menu Beer has shipped: only a file that is
/// one of these is ever replaced.
pub const SHIPPED: &[&str] = &[
    // Host DLL.
    "81adb1532212907b597b9acc150198626749b0fdee0d7ed48809e774a687f86c",
    // Menu, this release.
    "34497ccaeb38a1e670ac0b003db1e7cd572200fac9e7b8a2ba999ebf2dca8599",
    // Menu, older releases.
    "6d265bd7cf45c8fa8b94a8552a0299578180d4c38e964a74b67f756508892b16",
    "36133308c171a3a39c59d89dd02e2fc459a63e846abf075b6c052105ee125346",
];

/// Play's error while the trainer is on but its files are gone; the launcher
/// offers a one-click Restore for it.
pub const MISSING: &str = "The trainer menu is on but its files are missing. Restore them, or turn it off.";
/// Beer's own folder lacks the trainer files (a partial copy of the release).
pub const NOT_SHIPPED: &str = "The trainer's files are not in Beer's folder. Extract beer-trainer.zip into the folder that has beer-launcher.exe (it adds a folder named trainer), then turn the trainer on again.";
/// Writing the menu's keys into its `.ini` is not supported yet.
pub const KEYS_NOT_SUPPORTED: &str = "Changing the trainer keys from the launcher is not supported yet. Change them in game with F4 for now.";

/// The trainer in the data folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// Both the host DLL and the menu are in `<data>\trainer`.
    pub installed: bool,
    /// Beer's own folder has the files to copy.
    pub shipped: bool,
    /// The folder Play would point at.
    pub dir: PathBuf,
}

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

fn ready(dir: &Path) -> bool {
    [HOST, MENU].iter().all(|name| dir.join(name).is_file())
}

/// Where Beer's own copy is: beside the launcher, else beside `beer.exe`.
pub fn source(beer_exe: &Path) -> Option<PathBuf> {
    let launcher = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(DIR)));
    let beer = beer_exe.parent().map(|dir| dir.join(DIR));
    [launcher, beer].into_iter().flatten().find(|dir| ready(dir))
}

pub fn state(data_dir: &Path, beer_exe: &Path) -> State {
    let dir = dir(data_dir);
    State { installed: !data_dir.as_os_str().is_empty() && ready(&dir), shipped: source(beer_exe).is_some(), dir }
}

fn sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).with_context(|| format!("Reading {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// What [`sync_with`] did, by file name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub kept: Vec<String>,
}

/// Copies the files in `src` into `dst`: a missing file is added; an existing
/// host DLL or menu is replaced only when its SHA-256 is in `shipped` (one
/// Beer shipped, never the user's own); everything else, the menu's `.ini`
/// first, stays as it is.
pub fn sync_with(src: &Path, dst: &Path, shipped: &[&str]) -> Result<Synced> {
    fs::create_dir_all(dst).with_context(|| format!("Creating {}", dst.display()))?;
    let mut done = Synced::default();
    let mut entries = fs::read_dir(src)
        .with_context(|| format!("Reading {}", src.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let label = name.to_string_lossy().into_owned();
        let target = dst.join(&name);
        let replaceable = [HOST, MENU].iter().any(|known| known.eq_ignore_ascii_case(&label));
        if !target.exists() {
            copy_new(&entry.path(), &target)?;
            done.added.push(label);
        } else if replaceable && target.is_file() {
            let theirs = sha256(&target)?;
            let ours = sha256(&entry.path())?;
            if theirs != ours && shipped.iter().any(|hash| hash.eq_ignore_ascii_case(&theirs)) {
                copy_new(&entry.path(), &target)?;
                done.updated.push(label);
            } else {
                done.kept.push(label);
            }
        } else {
            done.kept.push(label);
        }
    }
    Ok(done)
}

/// Writes `to` from `from` through a temporary file, so a failed copy never
/// leaves half a file in its place.
fn copy_new(from: &Path, to: &Path) -> Result<()> {
    let part = to.with_extension("part");
    fs::copy(from, &part).with_context(|| format!("Copying {}", from.display()))?;
    fs::rename(&part, to).with_context(|| format!("Writing {}", to.display()))?;
    Ok(())
}

/// Turning it on (and Restore): Beer's files into `<data>\trainer`.
pub fn enable(data_dir: &Path, beer_exe: &Path) -> Result<String> {
    if data_dir.as_os_str().is_empty() {
        bail!("Choose the data folder first.");
    }
    let Some(src) = source(beer_exe) else { bail!(NOT_SHIPPED) };
    sync_with(&src, &dir(data_dir), SHIPPED)?;
    Ok("Trainer menu files are in place.".into())
}

/// What Play sets: nothing when off; with it on, `BEER_MODS_DIR` at the data
/// folder's copy, refreshed from `source` first (add-only, see [`sync_with`]).
pub fn play_env(enabled: bool, data_dir: &Path, source: Option<&Path>) -> Result<Vec<(&'static str, PathBuf)>> {
    if !enabled {
        return Ok(Vec::new());
    }
    let dir = dir(data_dir);
    if let Some(src) = source.filter(|src| ready(src)) {
        // A failed refresh leaves the copy there as it was.
        let _ = sync_with(src, &dir, SHIPPED);
    }
    if !ready(&dir) {
        bail!(MISSING);
    }
    Ok(vec![("BEER_MODS_DIR", dir)])
}

/// Writes the menu key and the module list key into the menu's `.ini`. Its
/// key format is not known yet, so this changes nothing and says so; when it
/// is, only those two lines may change, every other byte stays.
pub fn write_trainer_keys(_ini: &Path, _menu: &str, _list: &str) -> Result<()> {
    bail!(KEYS_NOT_SUPPORTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED_HOST: &[u8] = b"host shipped by an older Beer";
    const NEW_HOST: &[u8] = b"host shipped by this Beer";

    fn hash(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn release(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(HOST), NEW_HOST).unwrap();
        fs::write(dir.join(MENU), b"menu").unwrap();
    }

    #[test]
    fn the_copy_adds_files_and_never_touches_the_ini_or_a_users_own_file() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = (temp.path().join("src"), temp.path().join("dst"));
        release(&src);
        fs::write(src.join(INI), b"[Utilities]\nmenu_open_bind=85\n").unwrap();
        fs::create_dir_all(&dst).unwrap();
        let ini = b"[Utilities]\r\nmenu_open_bind=72\r\n; mine\r\n";
        fs::write(dst.join(INI), ini).unwrap();
        fs::write(dst.join(HOST), b"my own host build").unwrap();
        let shipped = hash(SHIPPED_HOST);
        let done = sync_with(&src, &dst, &[shipped.as_str()]).unwrap();
        assert_eq!(done.added, vec![MENU.to_owned()]);
        assert!(done.updated.is_empty());
        assert_eq!(fs::read(dst.join(INI)).unwrap(), ini);
        assert_eq!(fs::read(dst.join(HOST)).unwrap(), b"my own host build");
        assert_eq!(fs::read(dst.join(MENU)).unwrap(), b"menu");
        // Again: nothing changes.
        let again = sync_with(&src, &dst, &[shipped.as_str()]).unwrap();
        assert!(again.added.is_empty() && again.updated.is_empty());
    }

    #[test]
    fn a_host_or_menu_beer_shipped_before_is_updated() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = (temp.path().join("src"), temp.path().join("dst"));
        release(&src);
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join(HOST), SHIPPED_HOST).unwrap();
        fs::write(dst.join(MENU), b"older shipped menu").unwrap();
        let shipped = [hash(SHIPPED_HOST), hash(b"older shipped menu")];
        let done = sync_with(&src, &dst, &[shipped[0].as_str(), shipped[1].as_str()]).unwrap();
        assert_eq!(done.updated, vec![MENU.to_owned(), HOST.to_owned()]);
        assert_eq!(fs::read(dst.join(HOST)).unwrap(), NEW_HOST);
        assert_eq!(fs::read(dst.join(MENU)).unwrap(), b"menu");
        assert!(!dst.join(Path::new(HOST).with_extension("part")).exists());
    }

    #[test]
    fn the_shipped_hashes_cover_both_files_and_the_older_menus() {
        assert_eq!(SHIPPED.len(), 4);
        assert!(SHIPPED.iter().all(|hash| hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())));
    }

    #[test]
    fn play_sets_the_mods_folder_only_when_on_and_asks_for_a_restore_when_files_are_gone() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        assert!(play_env(false, &data, None).unwrap().is_empty());
        assert_eq!(play_env(true, &data, None).unwrap_err().to_string(), MISSING);
        // The release copy fills a missing folder at Play.
        let src = temp.path().join("release");
        release(&src);
        assert_eq!(play_env(true, &data, Some(&src)).unwrap(), vec![("BEER_MODS_DIR", data.join(DIR))]);
        // Off sets nothing even with the files there.
        assert!(play_env(false, &data, Some(&src)).unwrap().is_empty());
        fs::remove_file(data.join(DIR).join(MENU)).unwrap();
        assert_eq!(play_env(true, &data, None).unwrap_err().to_string(), MISSING);
    }

    #[test]
    fn writing_the_keys_is_not_supported_yet_and_leaves_the_ini_alone() {
        let temp = tempfile::tempdir().unwrap();
        let ini = temp.path().join(INI);
        let bytes = b"[Utilities]\r\nmenu_open_bind=85\r\nmodule_bind=16|345\r\n";
        fs::write(&ini, bytes).unwrap();
        assert_eq!(write_trainer_keys(&ini, "F2", "H").unwrap_err().to_string(), KEYS_NOT_SUPPORTED);
        assert_eq!(fs::read(&ini).unwrap(), bytes);
    }

    #[test]
    fn state_reports_the_data_folder_copy() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        assert!(!state(&data, Path::new("")).installed);
        release(&dir(&data));
        let state = state(&data, Path::new(""));
        assert!(state.installed);
        assert_eq!(state.dir, data.join(DIR));
        assert!(!super::state(Path::new(""), Path::new("")).installed);
    }
}
