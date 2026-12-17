//! Beer versions kept as files, to switch between with one button. Each is
//! in `versions\<version>\` beside beer.exe, as published: `beer-win64.zip`
//! and its `SHA256SUMS.txt`. Nothing is downloaded.
//!
//! Before a switch the version being left is kept there too (its program
//! files, zipped), with a copy of its settings, and the saves are backed up.
//! Settings an older launcher does not know are filled back in from that copy
//! when its version returns. A version from before this list (0.11.2 and
//! older) has no switch of its own: `versions\Back to Beer <version>.cmd`
//! starts the kept newer launcher, which switches back.
use super::*;

pub const DIR: &str = "versions";
/// The first version whose launcher lists the kept versions.
const FIRST_WITH_LIST: &str = "0.12.0";
/// A kept version's copy of its settings.
const SETTINGS: &str = "settings";
const CONFIG: &str = "launcher-config.json";
const SETTINGS_INI: &str = "settings.ini";
/// The command line of the way back: `--install-version <version> --settings-from <folder>`.
const ARG: &str = "--install-version";
const BASE_ARG: &str = "--settings-from";
const BACK_PREFIX: &str = "Back to Beer ";

/// One kept version, for the launcher's list.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeptVersion {
    pub version: String,
    /// The version running now.
    pub current: bool,
    /// Its shader translator (`SHADER_TRANSLATOR`), when known: a version
    /// kept by a launcher that has one records it.
    pub shader_translator: Option<String>,
}

/// The file a kept version's shader translator is recorded in.
const TRANSLATOR: &str = "shader-translator.txt";

fn same(a: &str, b: &str) -> bool {
    parse_semver(a).is_some() && !is_newer(a, b) && !is_newer(b, a)
}

fn folder(root: &Path, version: &str) -> PathBuf {
    root.join(DIR).join(version)
}

fn complete(dir: &Path) -> bool {
    dir.join(ASSET_NAME).is_file() && dir.join(CHECKSUMS_NAME).is_file()
}

/// The versions kept in `root\versions`, newest first.
pub fn list(root: &Path) -> Vec<KeptVersion> {
    let Ok(read) = fs::read_dir(root.join(DIR)) else { return Vec::new() };
    let mut kept: Vec<KeptVersion> = read
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|version| plain_name(version) && parse_semver(version).is_some())
        .filter(|version| complete(&folder(root, version)))
        .map(|version| KeptVersion {
            current: same(&version, CURRENT_VERSION),
            shader_translator: fs::read_to_string(folder(root, &version).join(TRANSLATOR))
                .ok()
                .map(|text| text.trim().to_owned())
                .filter(|text| text.len() == 16 && text.bytes().all(|b| b.is_ascii_hexdigit())),
            version,
        })
        .collect();
    kept.sort_by(|a, b| {
        if is_newer(&a.version, &b.version) {
            Ordering::Greater
        } else if is_newer(&b.version, &a.version) {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    });
    kept
}

fn sha256_of(read: &mut impl Read) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(read, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// The kept version in `dir`, its zip checked against its checksum file.
fn verified(dir: &Path) -> Result<install::Package> {
    let sums_path = dir.join(CHECKSUMS_NAME);
    ensure!(
        fs::metadata(&sums_path).context("This version has no SHA256SUMS.txt")?.len() <= MAX_CHECKSUMS,
        "SHA256SUMS.txt of this version is too large"
    );
    let sums = fs::read_to_string(&sums_path).context("Reading SHA256SUMS.txt")?;
    let expected = parse_checksum(&sums, ASSET_NAME).context("SHA256SUMS.txt has no entry for beer-win64.zip")?;
    let mut file = File::open(dir.join(ASSET_NAME)).context("This version has no beer-win64.zip")?;
    ensure!(file.metadata()?.len() <= MAX_RELEASE_ZIP, "beer-win64.zip of this version is too large");
    let actual = sha256_of(&mut file)?;
    ensure!(
        actual.eq_ignore_ascii_case(&expected),
        "beer-win64.zip of this version is damaged: its SHA-256 does not match SHA256SUMS.txt"
    );
    file.seek(SeekFrom::Start(0))?;
    install::unpack(file)
}

/// The shader file names (lower case) any kept version shipped.
fn released_shaders(root: &Path) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for kept in list(root) {
        let Ok(file) = File::open(folder(root, &kept.version).join(ASSET_NAME)) else { continue };
        let Ok(mut archive) = ZipArchive::new(file) else { continue };
        for i in 0..archive.len() {
            let Ok(member) = archive.by_index_raw(i) else { continue };
            if let Some(rel) = allowed_release_entry(member.name())
                && rel.parent() == Some(Path::new("shader-replace"))
                && let Some(name) = rel.file_name().and_then(|n| n.to_str())
            {
                names.insert(name.to_ascii_lowercase());
            }
        }
    }
    names
}

/// `package` set to also remove the shaders other kept versions shipped
/// that it does not have, so none is left over from the version left.
fn with_released(root: &Path, mut package: install::Package) -> install::Package {
    let incoming: std::collections::HashSet<String> = package.shader_names().collect();
    let others = released_shaders(root).into_iter().filter(|name| !incoming.contains(name)).collect();
    package.retire_also(others);
    package
}

/// The program files of the install at `root` that a release ships (the
/// shaders only those this version shipped; a user's own stay out).
fn release_files(root: &Path) -> Result<Vec<String>> {
    let mut files: Vec<String> = [CORE, LAUNCHER, "LICENSE", "README.md", "README.txt", "CHANGELOG.md"]
        .into_iter()
        .filter(|name| root.join(name).is_file())
        .map(str::to_owned)
        .collect();
    let folder_files = |folder: &str, keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        fs::read_dir(root.join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            .filter(|name| keep(name))
            .map(|name| format!("{folder}/{name}"))
            .collect()
    };
    files.extend(folder_files("licenses", &|_| true));
    files.extend(folder_files("scripts", &|_| true));
    files.extend(folder_files("shader-replace", &|name| {
        let lower = name.to_ascii_lowercase();
        lower == crate::pcsetup::SHADER_SUMS.to_ascii_lowercase()
            || crate::pcsetup::SHIPPED_SHADERS.binary_search(&lower.as_str()).is_ok()
    }));
    files.extend(folder_files(crate::trainer::DIR, &|_| true));
    files.retain(|rel| allowed_release_entry(rel).is_some());
    files.sort();
    Ok(files)
}

/// Keeps the running version in `root\versions` before it is left: its
/// program files zipped as a release is, and their checksum. A version
/// already kept is left as it is (the published files beat a copy).
fn keep_current(root: &Path, launcher: &Path) -> Result<()> {
    let dir = folder(root, CURRENT_VERSION);
    fs::create_dir_all(&dir).context("Making the versions folder")?;
    fs::write(dir.join(TRANSLATOR), format!("{}\n", crate::SHADER_TRANSLATOR))?;
    if complete(&dir) {
        return Ok(());
    }
    let mut temp = tempfile::Builder::new().prefix(".beer-version-").tempfile_in(&dir)?;
    {
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut zip = ZipWriter::new(temp.as_file_mut());
        let files = release_files(root)?;
        for rel in &files {
            zip.start_file(rel.as_str(), options)?;
            zip.write_all(&fs::read(root.join(rel)).with_context(|| format!("Reading {rel}"))?)?;
        }
        // A launcher run from elsewhere (a portable copy): it is the one kept.
        if !files.iter().any(|rel| rel == LAUNCHER) {
            zip.start_file(LAUNCHER, options)?;
            zip.write_all(&fs::read(launcher).context("Reading the launcher")?)?;
        }
        zip.finish()?;
    }
    temp.as_file_mut().seek(SeekFrom::Start(0))?;
    let hash = sha256_of(temp.as_file_mut())?;
    // What is kept must install again.
    install::unpack(temp.reopen()?).context("Keeping this version")?;
    temp.persist(dir.join(ASSET_NAME)).map_err(|e| e.error).context("Keeping this version")?;
    fs::write(dir.join(CHECKSUMS_NAME), format!("{hash}  {ASSET_NAME}\n"))?;
    Ok(())
}

/// The game's settings file of the launcher settings in `base`, if one is set.
fn settings_ini(base: &Path) -> Option<PathBuf> {
    let config = crate::config::Config::load(base).ok()?;
    if config.paths.data_dir.as_os_str().is_empty() {
        return None;
    }
    Some(crate::save_backup::title(&config.paths.data_dir).ok()?.join(SETTINGS_INI))
}

/// Copies the running version's settings beside its kept files.
fn keep_settings(root: &Path, base: &Path) -> Result<()> {
    let dir = folder(root, CURRENT_VERSION).join(SETTINGS);
    fs::create_dir_all(&dir)?;
    if base.join(CONFIG).is_file() {
        fs::copy(base.join(CONFIG), dir.join(CONFIG)).context("Keeping the launcher's settings")?;
    }
    if let Some(ini) = settings_ini(base).filter(|path| path.is_file()) {
        fs::copy(ini, dir.join(SETTINGS_INI)).context("Keeping the game's settings")?;
    }
    Ok(())
}

/// Adds to `into` every key of `from` it does not have, at any depth.
fn fill_missing(into: &mut serde_json::Value, from: &serde_json::Value) {
    let (Some(into), Some(from)) = (into.as_object_mut(), from.as_object()) else { return };
    for (key, value) in from {
        match into.get_mut(key) {
            Some(have) => fill_missing(have, value),
            None => {
                into.insert(key.clone(), value.clone());
            }
        }
    }
}

/// `current` with each `key = value` line of `kept` whose key its section
/// lacks added to that section (a section it lacks added at the end).
fn fill_missing_ini(current: &str, kept: &str) -> String {
    fn key(line: &str) -> Option<String> {
        let line = line.trim();
        if line.starts_with(['#', ';', '[']) {
            return None;
        }
        line.split_once('=').map(|(key, _)| key.trim().to_ascii_lowercase())
    }
    fn section(line: &str) -> Option<String> {
        let line = line.trim();
        (line.starts_with('[') && line.ends_with(']')).then(|| line.to_ascii_lowercase())
    }
    // (section, its lines), in order; lines before any section under "".
    let mut sections: Vec<(String, Vec<String>)> = vec![(String::new(), Vec::new())];
    for line in current.lines() {
        if let Some(name) = section(line) {
            sections.push((name, Vec::new()));
        }
        sections.last_mut().expect("never empty").1.push(line.to_owned());
    }
    let mut at = String::new();
    for line in kept.lines() {
        if let Some(name) = section(line) {
            at = name;
            continue;
        }
        let Some(wanted) = key(line) else { continue };
        let index = match sections.iter().position(|(name, _)| *name == at) {
            Some(index) => index,
            None => {
                let header = kept.lines().find(|l| section(l).as_deref() == Some(at.as_str())).unwrap_or_default();
                sections.push((at.clone(), vec![header.trim().to_owned()]));
                sections.len() - 1
            }
        };
        let lines = &mut sections[index].1;
        if !lines.iter().any(|have| key(have).as_deref() == Some(wanted.as_str())) {
            // After the section's last setting, before its trailing blank lines.
            let end = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(lines.len(), |i| i + 1);
            lines.insert(end, line.to_owned());
        }
    }
    let mut out = sections.into_iter().flat_map(|(_, lines)| lines).collect::<Vec<_>>().join("\n");
    out.push('\n');
    out
}

/// Fills in the settings `version` kept when it was left and the running
/// launcher dropped (it did not know them).
fn restore_settings(root: &Path, base: &Path, version: &str) -> Result<()> {
    let dir = folder(root, version).join(SETTINGS);
    let (config, kept_config) = (base.join(CONFIG), dir.join(CONFIG));
    if config.is_file() && kept_config.is_file() {
        let mut now: serde_json::Value = serde_json::from_str(&fs::read_to_string(&config)?)?;
        let kept: serde_json::Value = serde_json::from_str(&fs::read_to_string(&kept_config)?)?;
        fill_missing(&mut now, &kept);
        fs::write(&config, serde_json::to_string_pretty(&now)?)?;
    }
    let kept_ini = dir.join(SETTINGS_INI);
    if let Some(ini) = settings_ini(base).filter(|path| path.is_file())
        && kept_ini.is_file()
    {
        let merged = fill_missing_ini(&fs::read_to_string(&ini)?, &fs::read_to_string(&kept_ini)?);
        fs::write(&ini, merged)?;
    }
    Ok(())
}

/// The way back from a version without this list: a command file in
/// `root\versions` that starts the kept launcher of this version.
fn write_way_back(root: &Path, base: &Path) -> Result<()> {
    let dir = folder(root, CURRENT_VERSION);
    let launcher = dir.join(LAUNCHER);
    let package = verified(&dir)?;
    fs::write(&launcher, package.launcher_bytes().context("The kept version has no launcher")?)?;
    let base = base.to_str().context("The settings folder's name cannot be written in a command file")?;
    ensure!(!base.contains(['"', '%', '\r', '\n']), "The settings folder's name cannot be written in a command file");
    let script = format!(
        "@echo off\r\nrem Puts Beer {CURRENT_VERSION} back, with its settings.\r\nstart \"\" \"%~dp0{CURRENT_VERSION}\\{LAUNCHER}\" {ARG} {CURRENT_VERSION} {BASE_ARG} \"{base}\"\r\n"
    );
    fs::write(root.join(DIR).join(format!("{BACK_PREFIX}{CURRENT_VERSION}.cmd")), script)?;
    Ok(())
}

fn remove_ways_back(root: &Path) {
    for entry in fs::read_dir(root.join(DIR)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(BACK_PREFIX) && name.ends_with(".cmd") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Switches the install of `core_exe` to the kept `version`, then starts its
/// launcher and closes this one. `base` holds the launcher's settings.
pub fn install_and_restart(app: &AppHandle, core_exe: &Path, version: &str, base: &Path) -> Result<()> {
    ensure!(plain_name(version) && parse_semver(version).is_some(), "Not a Beer version: {version}");
    ensure!(!same(version, CURRENT_VERSION), "Beer v{version} is the version running now");
    let current_exe = std::env::current_exe().context("Locating current launcher executable")?;
    let target = UpdateTarget { current: &current_exe, selected: core_exe };
    let root = target.root()?;
    emit_progress(app, "verifying", format!("Checking Beer v{version}…"), 0, None);
    let package = verified(&folder(&root, version))?;
    emit_progress(app, "checking", format!("Keeping Beer v{CURRENT_VERSION}…"), 0, None);
    keep_current(&root, &current_exe)?;
    keep_settings(&root, base)?;
    crate::save_backup::before_update(base)?;
    if is_newer(version, FIRST_WITH_LIST) {
        write_way_back(&root, base)?;
    } else {
        remove_ways_back(&root);
    }
    restore_settings(&root, base, version)?;
    let package = with_released(&root, package);

    let transaction = CLOSE_GATE.begin_install()?;
    emit_progress(app, "installing", format!("Installing Beer v{version}…"), 0, None);
    target.apply(&root, package, |exe| {
        emit_progress(app, "restarting", format!("Switched to v{version} — restarting Beer…"), 0, None);
        process::command(exe)
            .env(crate::RELAUNCHED_ENV, "1")
            .spawn()
            .with_context(|| format!("Starting {}", exe.display()))?;
        Ok(())
    })?;
    drop(transaction);
    app.exit(0);
    Ok(())
}

/// The way back's command line (`Back to Beer <version>.cmd`): `None` when
/// this start is not one, else its exit code once Beer is switched back
/// (or why not, in a message box).
pub fn from_command_line() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let at = args.iter().position(|arg| arg == ARG)?;
    let version = args.get(at + 1).cloned().unwrap_or_default();
    let base = args
        .iter()
        .position(|arg| arg == BASE_ARG)
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    match switch_back(&version, base.as_deref()) {
        Ok(()) => Some(0),
        Err(error) => {
            show_error(&format!("Beer could not switch back to v{version}.\n\n{error:#}"));
            Some(1)
        }
    }
}

fn switch_back(version: &str, base: Option<&Path>) -> Result<()> {
    ensure!(same(version, CURRENT_VERSION), "This launcher is Beer v{CURRENT_VERSION}, not v{version}");
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("Locating the kept version")?;
    let versions = dir.parent().context("Locating the versions folder")?;
    ensure!(
        dir.file_name().and_then(|n| n.to_str()) == Some(version)
            && versions.file_name().is_some_and(|n| n.eq_ignore_ascii_case(DIR)),
        "Run this from Beer's versions folder"
    );
    let root = versions.parent().context("Locating Beer's folder")?.to_path_buf();
    ensure!(root.join(CORE).is_file(), "Beer's folder has no beer.exe");
    ensure!(!launcher_running(), "Close the Beer launcher first, then try again");
    let package = verified(dir)?;
    if let Some(base) = base.filter(|base| base.is_dir()) {
        crate::save_backup::before_update(base)?;
        restore_settings(&root, base, version)?;
    }
    let package = with_released(&root, package);
    let launcher = root.join(LAUNCHER);
    let _transaction = CLOSE_GATE.begin_install()?;
    install::apply(package, &root, Some(&launcher), |exe| {
        process::command(exe).spawn().with_context(|| format!("Starting {}", exe.display()))?;
        Ok(())
    })?;
    remove_ways_back(&root);
    Ok(())
}

#[cfg(windows)]
fn launcher_running() -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    // SAFETY: the launcher's named mutex, opened and closed again at once.
    unsafe {
        let Ok(mutex) = CreateMutexW(None, false, w!("Local\\BeerLauncher")) else { return false };
        let running = GetLastError() == ERROR_ALREADY_EXISTS;
        let _ = CloseHandle(mutex);
        running
    }
}

#[cfg(not(windows))]
fn launcher_running() -> bool {
    false
}

#[cfg(windows)]
fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::{HSTRING, w};
    // SAFETY: a modal message box with no owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Beer"), MB_OK | MB_ICONERROR) };
}

#[cfg(not(windows))]
fn show_error(text: &str) {
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_versions_need_both_files_and_list_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (version, files) in [
            ("0.10.0", &[ASSET_NAME, CHECKSUMS_NAME][..]),
            ("0.11.2", &[ASSET_NAME, CHECKSUMS_NAME][..]),
            ("0.11.0", &[ASSET_NAME][..]),
            ("not-a-version", &[ASSET_NAME, CHECKSUMS_NAME][..]),
            (CURRENT_VERSION, &[ASSET_NAME, CHECKSUMS_NAME][..]),
        ] {
            let at = folder(root, version);
            fs::create_dir_all(&at).unwrap();
            for file in files {
                fs::write(at.join(file), b"x").unwrap();
            }
        }
        let kept = list(root);
        let names: Vec<_> = kept.iter().map(|k| k.version.as_str()).collect();
        assert_eq!(names, [CURRENT_VERSION, "0.11.2", "0.10.0"]);
        assert!(kept[0].current && !kept[1].current);
        assert_eq!(kept[0].shader_translator, None);
        fs::write(folder(root, "0.11.2").join(TRANSLATOR), "0123456789abcdef\n").unwrap();
        assert_eq!(list(root)[1].shader_translator.as_deref(), Some("0123456789abcdef"));
    }

    #[test]
    fn a_damaged_kept_zip_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(ASSET_NAME), b"not the published zip").unwrap();
        fs::write(dir.path().join(CHECKSUMS_NAME), format!("{}  {ASSET_NAME}\n", "0".repeat(64))).unwrap();
        let error = verified(dir.path()).err().unwrap().to_string();
        assert!(error.contains("damaged"), "{error}");
        fs::remove_file(dir.path().join(CHECKSUMS_NAME)).unwrap();
        assert!(verified(dir.path()).is_err());
    }

    #[test]
    fn the_running_version_is_kept_and_installs_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(CORE), b"core").unwrap();
        fs::write(root.join(LAUNCHER), b"launcher").unwrap();
        fs::write(root.join("CHANGELOG.md"), b"log").unwrap();
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        let shipped = crate::pcsetup::SHIPPED_SHADERS[0];
        fs::write(root.join("shader-replace").join(shipped), b"shader").unwrap();
        fs::write(root.join("shader-replace").join("0123456789abcdef.pixel.dxil"), b"the user's own").unwrap();
        fs::write(root.join("launcher-config.json"), b"{}").unwrap();
        keep_current(root, &root.join(LAUNCHER)).unwrap();
        let kept = folder(root, CURRENT_VERSION);
        assert_eq!(fs::read_to_string(kept.join(TRANSLATOR)).unwrap().trim(), crate::SHADER_TRANSLATOR);
        let package = verified(&kept).unwrap();
        let names = package.entry_names();
        assert!(names.contains(&CORE.to_owned()));
        assert!(names.contains(&format!("shader-replace/{shipped}")));
        assert!(!names.iter().any(|n| n.contains("0123456789abcdef") || n.contains("launcher-config")));
        assert_eq!(package.launcher_bytes(), Some(&b"launcher"[..]));
        // Kept once: the published files are not replaced by a copy.
        let before = fs::read(kept.join(CHECKSUMS_NAME)).unwrap();
        fs::write(root.join(CORE), b"changed").unwrap();
        keep_current(root, &root.join(LAUNCHER)).unwrap();
        assert_eq!(fs::read(kept.join(CHECKSUMS_NAME)).unwrap(), before);
    }

    #[test]
    fn settings_an_older_launcher_dropped_come_back() {
        let mut now = serde_json::json!({ "launch": { "weather": "off" }, "paths": {} });
        let kept = serde_json::json!({ "launch": { "weather": "varied", "frameWarp": true }, "newer": 1 });
        fill_missing(&mut now, &kept);
        assert_eq!(now, serde_json::json!({ "launch": { "weather": "off", "frameWarp": true }, "paths": {}, "newer": 1 }));

        let ini = "[picture]\nupscaler = dlss\nreflex = on\n\n[sound]\nvolume = 5\n";
        let kept = "[picture]\nupscaler = fsr\nrain_fix = off\n[other]\nkey = 1\n";
        assert_eq!(
            fill_missing_ini(ini, kept),
            "[picture]\nupscaler = dlss\nreflex = on\nrain_fix = off\n\n[sound]\nvolume = 5\n[other]\nkey = 1\n"
        );
    }

    #[test]
    fn only_the_way_back_command_line_is_taken() {
        // The test runner's own arguments carry no switch.
        assert_eq!(from_command_line(), None);
    }
}
