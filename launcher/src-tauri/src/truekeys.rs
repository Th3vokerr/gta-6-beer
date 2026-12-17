//! TrueKeys: an opt-in keyboard and mouse mod (GPL-3.0) for the game build
//! Beer runs. Nothing of it ships with Beer: on request the launcher downloads
//! its pinned release, checks the SHA-256, unpacks it under `tools\` and runs
//! its own installer without a window. That installer puts its loader in
//! place of the game folder's FidelityFX loader (keeping the original as
//! `..._original.dll`) and writes `truekeys.ini` beside the game.
//!
//! TrueKeys and Beer's own keyboard mode patch the same places, so while
//! TrueKeys is in the game folder Play turns Beer's mode, raw mouse thread and
//! prompt replacement off (`play_env`).

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use zip::ZipArchive;

pub const VERSION: &str = "0.4.4";
const ZIP_URL: &str = "https://github.com/FiveNine/truekeys/releases/download/v0.4.4/truekeys-0.4.4-windows.zip";
const ZIP_NAME: &str = "truekeys-0.4.4-windows.zip";
const ZIP_SHA256: &str = "07aca668f166bd896512e932180bb188855a1e194add10555a74284da28ce8d5";
const MAX_ZIP: u64 = 32 * 1024 * 1024;
const MAX_MEMBER: u64 = 32 * 1024 * 1024;
const MAX_MEMBERS: usize = 256;

const INSTALLER: &str = "truekeys-installer.exe";
const LOADER: &str = "amd_fidelityfx_loader_xbox.dll";
const ORIGINAL: &str = "amd_fidelityfx_loader_xbox_original.dll";
const INI: &str = "truekeys.ini";

/// Play's error while TrueKeys is on but not in place; the launcher offers a
/// one-click Reinstall for it.
pub const NOT_INSTALLED: &str = "TrueKeys is on but not installed in the game folder. Reinstall it, or turn it off.";

/// TrueKeys in the game folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// Not there (nor any trace of it).
    Missing,
    /// Its loader is in place and `truekeys.ini` exists.
    Installed,
    /// Some of it is there, but not the loader: a game file check put the
    /// game's own loader back, for example.
    Broken,
}

pub fn state(game_dir: &Path) -> State {
    if game_dir.as_os_str().is_empty() {
        return State::Missing;
    }
    if installed(game_dir) {
        State::Installed
    } else if game_dir.join(INI).is_file() || game_dir.join(ORIGINAL).is_file() {
        State::Broken
    } else {
        State::Missing
    }
}

/// TrueKeys is active: `truekeys.ini` exists and the game's loader differs
/// from the original it kept. The INI alone can survive an uninstall.
pub fn installed(game_dir: &Path) -> bool {
    game_dir.join(INI).is_file() && different_loaders(game_dir).unwrap_or(false)
}

fn different_loaders(game_dir: &Path) -> std::io::Result<bool> {
    let original = game_dir.join(ORIGINAL);
    let active = game_dir.join(LOADER);
    let (a, b) = (original.metadata()?, active.metadata()?);
    if !a.is_file() || !b.is_file() || a.len() == 0 || b.len() == 0 {
        return Ok(false);
    }
    if a.len() != b.len() {
        return Ok(true);
    }
    let (mut original, mut active) = (File::open(original)?, File::open(active)?);
    let (mut left, mut right) = ([0; 8192], [0; 8192]);
    let mut remaining = a.len();
    while remaining > 0 {
        let n = remaining.min(left.len() as u64) as usize;
        original.read_exact(&mut left[..n])?;
        active.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(true);
        }
        remaining -= n as u64;
    }
    Ok(false)
}

/// The variables Play sets while TrueKeys is in the game folder, whether the
/// option is on or someone installed it by hand: Beer's own keyboard mode
/// off, mouse input as WM_INPUT on the game window (which TrueKeys reads), and
/// the game's Xbox prompts (TrueKeys swaps them for keycaps). A value the user
/// set in the launcher's own environment is kept. With the option on and
/// TrueKeys not in place, Play stops with [`NOT_INSTALLED`].
pub fn play_env(game_dir: &Path, enabled: bool, user: impl Fn(&str) -> Option<String>) -> Result<Vec<(&'static str, String)>> {
    match state(game_dir) {
        State::Installed => {}
        _ if enabled => bail!(NOT_INSTALLED),
        _ => return Ok(Vec::new()),
    }
    Ok([("BEER_MNK", "0"), ("BEER_MOUSE_RAW_THREAD", "0"), ("BEER_PROMPTS", "xbox")]
        .into_iter()
        .map(|(key, value)| (key, user(key).unwrap_or_else(|| value.to_owned())))
        .collect())
}

/// Where the pinned release is unpacked: the launcher's own tools folder,
/// never the game folder.
pub fn tools_dir(base: &Path) -> PathBuf {
    base.join("tools").join("truekeys").join(VERSION)
}

fn backup_path(data_dir: &Path) -> PathBuf {
    data_dir.join("truekeys-backup").join(INI)
}

/// Refuses a download whose SHA-256 is not the pinned one.
fn verify(file: &mut File, expected: &str) -> Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    std::io::copy(&mut Read::by_ref(file).take(MAX_ZIP + 1), &mut hash)?;
    let actual = format!("{:x}", hash.finalize());
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "The TrueKeys download does not match its published SHA-256, so it was not used."
    );
    file.seek(SeekFrom::Start(0))?;
    Ok(())
}

/// One path part as Windows reads it: no `.`/`..`, trailing dot or space,
/// stream or reserved character.
fn plain_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.ends_with(['.', ' '])
        && !part.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\'))
}

/// Unpacks the verified archive into `dest`, through a staging folder beside
/// it, so `dest` either holds the whole release or does not exist.
fn extract(archive: File, dest: &Path) -> Result<PathBuf> {
    let parent = dest.parent().context("Missing tools folder")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new().prefix(".truekeys-").tempdir_in(parent)?;
    let mut zip = ZipArchive::new(archive).context("Opening the TrueKeys archive")?;
    ensure!(zip.len() <= MAX_MEMBERS, "The TrueKeys archive has too many files");
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut member = zip.by_index(i)?;
        if member.is_dir() {
            continue;
        }
        let name = member.name().replace('\\', "/");
        let parts: Vec<&str> = name.trim_start_matches("./").split('/').collect();
        ensure!(parts.iter().all(|part| plain_part(part)), "Unexpected file in the TrueKeys archive");
        ensure!(member.size() <= MAX_MEMBER, "A file in the TrueKeys archive is too large");
        total += member.size();
        ensure!(total <= MAX_ZIP, "The TrueKeys archive is too large");
        let path = parts.iter().fold(staging.path().to_owned(), |path, part| path.join(part));
        fs::create_dir_all(path.parent().context("Missing folder")?)?;
        let mut out = File::create_new(&path)?;
        let written = std::io::copy(&mut member.by_ref().take(MAX_MEMBER + 1), &mut out)?;
        ensure!(written == member.size(), "A file in the TrueKeys archive is damaged");
        out.sync_all()?;
    }
    ensure!(find_installer(staging.path()).is_some(), "The TrueKeys archive has no {INSTALLER}");
    if dest.exists() {
        // Only ever our own versioned folder, left incomplete earlier.
        fs::remove_dir_all(dest)?;
    }
    fs::rename(staging.keep(), dest).with_context(|| format!("Moving TrueKeys into {}", dest.display()))?;
    find_installer(dest).context("TrueKeys installer missing after unpacking")
}

/// The installer, at the top of the release or one folder down.
fn find_installer(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join(INSTALLER);
    if direct.is_file() {
        return Some(direct);
    }
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(INSTALLER))
        .find(|path| path.is_file())
}

#[derive(Clone, Serialize)]
struct Progress<'a> {
    message: &'a str,
    bytes: u64,
    total: Option<u64>,
}

/// The installer, downloaded and unpacked first when it is not there yet.
fn prepare(app: &AppHandle, base: &Path) -> Result<PathBuf> {
    let dir = tools_dir(base);
    if let Some(installer) = find_installer(&dir) {
        return Ok(installer);
    }
    let parent = dir.parent().context("Missing tools folder")?;
    fs::create_dir_all(parent)?;
    let client = crate::runtimes::https_client()?;
    let mut file = crate::runtimes::fetch(&client, "TrueKeys", parent, ZIP_URL, ZIP_NAME, MAX_ZIP, &mut |message, bytes, total| {
        let _ = app.emit("truekeys-progress", Progress { message, bytes, total });
    })?;
    verify(file.as_file_mut(), ZIP_SHA256)?;
    extract(file.reopen()?, &dir)
}

/// Runs the installer with no window and logs what it printed. Returns its
/// last line as the short result.
fn run(base: &Path, installer: &Path, flag: &str, game_dir: &Path) -> Result<String> {
    let output = crate::process::command(installer)
        .arg(flag)
        .arg(game_dir)
        .current_dir(installer.parent().context("Missing TrueKeys folder")?)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("Starting {INSTALLER}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let logs = base.join("logs");
    if fs::create_dir_all(&logs).is_ok()
        && let Ok(mut log) = fs::OpenOptions::new().create(true).append(true).open(logs.join("launcher.log"))
    {
        let _ = writeln!(log, "TrueKeys {VERSION} {flag} ({}):\n{}{}", output.status, stdout, stderr);
    }
    let last = stdout.lines().chain(stderr.lines()).map(str::trim).filter(|line| !line.is_empty()).last();
    ensure!(
        output.status.success(),
        "TrueKeys {flag} failed{}. See launcher.log (Console → Open Logs Folder).",
        last.map(|line| format!(": {}", line.chars().take(160).collect::<String>())).unwrap_or_default()
    );
    Ok(last.unwrap_or_default().chars().take(160).collect())
}

/// Installs TrueKeys into the game folder, first putting back the
/// `truekeys.ini` saved when it was last turned off.
pub fn install(app: &AppHandle, base: &Path, game_dir: &Path, data_dir: &Path) -> Result<String> {
    crate::config::validate_path("gameDir", game_dir)?;
    let installer = prepare(app, base)?;
    restore_ini(game_dir, data_dir)?;
    let said = run(base, &installer, "--install", game_dir)?;
    ensure!(installed(game_dir), "TrueKeys finished, but it is not in place in the game folder. See launcher.log.");
    Ok(if said.is_empty() { "TrueKeys installed.".to_owned() } else { said })
}

/// Uninstalling deletes `truekeys.ini`: a copy is kept in the data folder for
/// the next install.
pub fn uninstall(app: &AppHandle, base: &Path, game_dir: &Path, data_dir: &Path) -> Result<String> {
    crate::config::validate_path("gameDir", game_dir)?;
    backup_ini(game_dir, data_dir)?;
    let installer = prepare(app, base)?;
    let said = run(base, &installer, "--uninstall", game_dir)?;
    Ok(if said.is_empty() { "TrueKeys removed.".to_owned() } else { said })
}

fn backup_ini(game_dir: &Path, data_dir: &Path) -> Result<()> {
    let ini = game_dir.join(INI);
    if data_dir.as_os_str().is_empty() || !ini.is_file() {
        return Ok(());
    }
    let bytes = fs::read(&ini).with_context(|| format!("Reading {}", ini.display()))?;
    crate::settings::atomic_write(&backup_path(data_dir), &bytes)
}

fn restore_ini(game_dir: &Path, data_dir: &Path) -> Result<()> {
    let backup = backup_path(data_dir);
    let ini = game_dir.join(INI);
    if data_dir.as_os_str().is_empty() || !backup.is_file() || ini.exists() {
        return Ok(());
    }
    let bytes = fs::read(&backup).with_context(|| format!("Reading {}", backup.display()))?;
    crate::settings::atomic_write(&ini, &bytes)
}

/// The key names in `truekeys.ini`'s values, upper case, for the launcher to
/// warn when another key is the same. Empty when it is not there.
pub fn bound_keys(game_dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(game_dir.join(INI)) else { return Vec::new() };
    let mut keys = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with([';', '#', '[']))
        .filter_map(|line| line.split_once('=').map(|(_, value)| value))
        .flat_map(|value| value.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|token| !token.is_empty() && token.len() <= 16)
        .map(str::to_ascii_uppercase)
        .collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_keys_reads_the_ini_values() {
        let temp = tempfile::tempdir().unwrap();
        assert!(bound_keys(temp.path()).is_empty());
        fs::write(temp.path().join(INI), "[keys]\r\n; F4 = comment\r\nmenu = U\r\njump=Space, Shift+W\r\n").unwrap();
        assert_eq!(bound_keys(temp.path()), ["SHIFT", "SPACE", "U", "W"]);
    }

    fn install_fake(game: &Path) {
        fs::write(game.join(ORIGINAL), b"the game's loader").unwrap();
        fs::write(game.join(LOADER), b"the mod's loader").unwrap();
        fs::write(game.join(INI), b"[keys]\n").unwrap();
    }

    fn no_user(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn play_env_is_set_while_truekeys_is_in_the_game_folder() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        // Off and absent: nothing.
        assert!(play_env(game, false, no_user).unwrap().is_empty());
        // On and absent: Play stops with the reinstall message.
        assert_eq!(play_env(game, true, no_user).unwrap_err().to_string(), NOT_INSTALLED);

        install_fake(game);
        let expected = vec![
            ("BEER_MNK", "0".to_owned()),
            ("BEER_MOUSE_RAW_THREAD", "0".to_owned()),
            ("BEER_PROMPTS", "xbox".to_owned()),
        ];
        assert_eq!(play_env(game, true, no_user).unwrap(), expected);
        // Installed by hand with the option off: the same, so the two never fight.
        assert_eq!(play_env(game, false, no_user).unwrap(), expected);

        // The game's own loader put back: broken.
        fs::write(game.join(LOADER), b"the game's loader").unwrap();
        assert_eq!(state(game), State::Broken);
        assert_eq!(play_env(game, true, no_user).unwrap_err().to_string(), NOT_INSTALLED);
        assert!(play_env(game, false, no_user).unwrap().is_empty());
        // Only an INI left behind is not TrueKeys either.
        fs::remove_file(game.join(ORIGINAL)).unwrap();
        assert!(!installed(game));
    }

    #[test]
    fn a_value_the_user_set_by_hand_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        install_fake(dir.path());
        let user = |key: &str| (key == "BEER_MOUSE_RAW_THREAD").then(|| "1".to_owned());
        let env = play_env(dir.path(), true, user).unwrap();
        assert!(env.contains(&("BEER_MOUSE_RAW_THREAD", "1".to_owned())));
        assert!(env.contains(&("BEER_MNK", "0".to_owned())));
    }

    #[test]
    fn a_download_that_does_not_match_the_pinned_digest_is_refused() {
        let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        writer.start_file(INSTALLER, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(b"not the real installer").unwrap();
        let mut file = writer.finish().unwrap();
        let error = verify(&mut file, ZIP_SHA256).unwrap_err();
        assert!(error.to_string().contains("does not match"), "{error:#}");

        // The same file with its own digest passes, and unpacks.
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).unwrap();
        let own = format!("{:x}", hash.finalize());
        verify(&mut file, &own).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = tools_dir(dir.path());
        let installer = extract(file, &dest).unwrap();
        assert_eq!(installer, dest.join(INSTALLER));
        assert_eq!(fs::read(installer).unwrap(), b"not the real installer");
    }

    #[test]
    fn an_archive_with_unsafe_names_is_not_unpacked() {
        for name in ["../escape.exe", "a/../../b.exe", "truekeys-installer.exe:stream", "dir./x.exe"] {
            let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
            writer.start_file(INSTALLER, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"x").unwrap();
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"x").unwrap();
            let dir = tempfile::tempdir().unwrap();
            let dest = tools_dir(dir.path());
            assert!(extract(writer.finish().unwrap(), &dest).is_err(), "{name}");
            assert!(!dest.exists(), "{name}");
        }
    }

    #[test]
    fn the_ini_is_kept_across_an_uninstall_and_put_back_on_install() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let data = dir.path().join("data");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(INI), b"my keys").unwrap();
        backup_ini(&game, &data).unwrap();
        assert_eq!(fs::read(backup_path(&data)).unwrap(), b"my keys");
        // The uninstaller deletes it; the next install puts it back first.
        fs::remove_file(game.join(INI)).unwrap();
        restore_ini(&game, &data).unwrap();
        assert_eq!(fs::read(game.join(INI)).unwrap(), b"my keys");
        // An INI already in the game folder is never replaced.
        fs::write(game.join(INI), b"newer keys").unwrap();
        restore_ini(&game, &data).unwrap();
        assert_eq!(fs::read(game.join(INI)).unwrap(), b"newer keys");
    }
}
