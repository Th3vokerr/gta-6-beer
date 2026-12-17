#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bindings;
mod cache_clean;
mod config;
mod cpu;
mod hardware;
#[cfg(any(target_os = "linux", test))]
mod linux;
mod logs;
mod pcsetup;
mod process;
mod recommend;
mod runtimes;
mod save_archive;
mod save_backup;
mod save_import;
mod settings;
mod setup_probe;
mod shortcut;
mod texpack;
mod trainer;
mod truekeys;
mod updater;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::{Context, Result, ensure};
use config::{Config, LaunchOptions, validate_path};
use serde::Serialize;
use settings::Values;
use tauri::{AppHandle, Manager, State, WindowEvent, async_runtime};

#[derive(Clone)]
struct Launcher {
    base: PathBuf,
    operations: Arc<Mutex<()>>,
    /// Serializes settings and bindings writes; `true` once an update has
    /// begun, when every write is refused.
    settings_io: Arc<Mutex<bool>>,
    runner: process::Runner,
}

impl Launcher {
    fn new(base: PathBuf) -> Self {
        Self { base, operations: Arc::default(), settings_io: Arc::default(), runner: process::Runner::default() }
    }
}

/// The settings lock for a write. The lock serializes saves; once an update
/// has frozen settings, writes are refused instead of waiting, so a late
/// request cannot block the window (closing included) during a download.
fn settings_write(io: &Mutex<bool>) -> Reply<MutexGuard<'_, bool>> {
    let frozen = io.lock().unwrap();
    if *frozen {
        return Err("An update is in progress".into());
    }
    Ok(frozen)
}

/// Always takes `operations` first, then the settings lock: one order
/// everywhere. While `operations` is held no update can freeze settings.
fn begin_operation<'a>(state: &'a Launcher, busy: &str) -> Reply<(MutexGuard<'a, ()>, MutexGuard<'a, bool>)> {
    let operation = state.operations.try_lock().map_err(|_| busy.to_owned())?;
    let settings = settings_write(&state.settings_io)?;
    Ok((operation, settings))
}

/// Runs `update` with settings frozen. On success the relaunched launcher
/// owns the settings from then on; on failure they open again.
fn freeze_for_update<T>(state: &Launcher, update: impl FnOnce() -> Result<T>) -> Result<T> {
    let (_operation, mut frozen) =
        begin_operation(state, "Another installation or update is already in progress").map_err(anyhow::Error::msg)?;
    ensure!(!state.runner.busy(), "Stop Beer before installing an update");
    *frozen = true;
    drop(frozen);
    let result = update();
    if result.is_err() {
        *state.settings_io.lock().unwrap() = false;
    }
    result
}

#[cfg(test)]
mod update_lock_tests {
    use super::*;

    #[test]
    fn a_reload_during_a_failed_update_still_loads() {
        let temp = tempfile::tempdir().unwrap();
        let state = Launcher::new(temp.path().to_owned());
        let replacement = state.clone();
        let mut reloaded = None;
        let failure = freeze_for_update(&state, || -> Result<()> {
            let (notify, pending) = std::sync::mpsc::channel();
            reloaded = Some(std::thread::spawn(move || {
                load_when_available(&replacement, || notify.send(()).unwrap())
            }));
            pending.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            anyhow::bail!("failed to restart")
        });
        assert_eq!(failure.unwrap_err().to_string(), "failed to restart");
        let boot = reloaded.unwrap().join().unwrap().unwrap();
        assert_eq!(boot.config_path, state.base.join("launcher-config.json"));
    }

    #[test]
    fn an_update_waits_for_a_save_refuses_later_ones_and_reopens_only_on_failure() {
        let state = Launcher::new(PathBuf::new());
        let writer = settings_write(&state.settings_io).unwrap();
        std::thread::scope(|scope| {
            let child = scope.spawn(|| {
                freeze_for_update(&state, || -> Result<()> {
                    assert!(state.operations.try_lock().is_err());
                    assert!(*state.settings_io.try_lock().unwrap());
                    assert!(settings_write(&state.settings_io).is_err());
                    anyhow::bail!("simulated update failure")
                })
            });
            assert!(!child.is_finished());
            drop(writer);
            assert_eq!(child.join().unwrap().unwrap_err().to_string(), "simulated update failure");
        });
        assert!(settings_write(&state.settings_io).is_ok());
        assert!(state.operations.try_lock().is_ok());
        freeze_for_update(&state, || Ok(())).unwrap();
        assert!(settings_write(&state.settings_io).is_err());
    }

    #[test]
    fn after_a_successful_update_nothing_writes_and_a_retry_cannot_thaw_settings() {
        let temp = tempfile::tempdir().unwrap();
        let state = Launcher::new(temp.path().to_owned());
        let path = state.base.join("launcher-config.json");
        // An old config that loading would migrate and save.
        let original = br#"{"language":"obsolete"}"#;
        fs::write(&path, original).unwrap();

        freeze_for_update(&state, || Ok(())).unwrap();
        let frozen = "An update is in progress";
        let retry = freeze_for_update(&state, || -> Result<()> { panic!("ran a second update") });
        assert_eq!(retry.unwrap_err().to_string(), frozen);
        assert_eq!(load_bootstrap(&state).err().as_deref(), Some(frozen));
        assert_eq!(fs::read(path).unwrap().as_slice(), original);
        let install = runtime_operation(&state, &state.base.join("beer.exe"), |_| panic!("installed"));
        assert_eq!(install.err().unwrap().to_string(), frozen);
        assert!(*state.settings_io.try_lock().unwrap());
        assert!(state.operations.try_lock().is_ok());
    }

    #[test]
    fn a_runtime_install_keeps_operations_exclusive_and_settings_open() {
        let temp = tempfile::tempdir().unwrap();
        let state = Launcher::new(temp.path().to_owned());
        let exe = state.base.join("beer.exe");
        fs::write(&exe, b"fixture").unwrap();
        runtime_operation(&state, &exe, |_| {
            assert!(!*state.settings_io.try_lock().unwrap());
            assert!(state.operations.try_lock().is_err());
            let update = freeze_for_update(&state, || -> Result<()> { panic!("overlapped install") });
            assert_eq!(update.unwrap_err().to_string(), "Another installation or update is already in progress");
            Ok(())
        })
        .unwrap();
        freeze_for_update(&state, || Ok(())).unwrap();
    }
}

type Reply<T> = std::result::Result<T, String>;

fn reply<T>(result: Result<T>) -> Reply<T> {
    result.map_err(|error| format!("{error:#}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    app_version: String,
    /// `windows` or `linux`: the frontend shows each system's own rows.
    platform: &'static str,
    system_language: Option<String>,
    config: Config,
    config_path: PathBuf,
    default_launch: LaunchOptions,
    /// Beer's starting `settings.ini` values: what Reset returns a setting to.
    starting_values: settings::Values,
    definitions: Vec<settings::Definition>,
    notice: Option<String>,
    /// The onboarding a config must have been through ([`config::ONBOARDING_REVISION`]).
    onboarding_revision: u32,
    /// This version's shader translator ([`SHADER_TRANSLATOR`]).
    shader_translator: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/shader_translator.rs"));

#[tauri::command]
async fn bootstrap(state: State<'_, Launcher>) -> Reply<Bootstrap> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || load_bootstrap(&state))
        .await
        .map_err(|error| error.to_string())?
}

fn load_bootstrap(state: &Launcher) -> Reply<Bootstrap> {
    load_when_available(state, || {})
}

/// A launcher-config.json that could not be loaded, copied (once a run) to
/// `launcher-config.json.broken-<seconds>` before the defaults are saved
/// over it: the copy's name, if there was a file to keep.
fn keep_broken_config(path: &std::path::Path) -> Option<String> {
    static KEPT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    KEPT.get_or_init(|| {
        if !path.is_file() {
            return None;
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("launcher-config.json.broken-{secs}");
        fs::copy(path, path.with_file_name(&name)).ok().map(|_| name)
    })
    .clone()
}

fn load_when_available(state: &Launcher, waiting: impl FnOnce()) -> Reply<Bootstrap> {
    // Loading can migrate and save the config: not during an update. If the
    // update fails, settings open again and loading goes on.
    let _settings = match settings_write(&state.settings_io) {
        Ok(guard) => guard,
        Err(_) => {
            waiting();
            let _operation = state.operations.lock().unwrap();
            settings_write(&state.settings_io)?
        }
    };
    let (config, notice) = match Config::load(&state.base) {
        Ok(config) => (config, None),
        Err(error) => {
            // The file the defaults replace once saved is kept beside it.
            let kept = keep_broken_config(&state.base.join("launcher-config.json"));
            let notice = match kept {
                Some(name) => format!("{error:#} (the file was kept as {name})"),
                None => format!("{error:#}"),
            };
            (Config::initial(&state.base), Some(notice))
        }
    };
    Ok(Bootstrap {
        app_version: updater::CURRENT_VERSION.to_owned(),
        platform: std::env::consts::OS,
        system_language: config::system_language(),
        config,
        config_path: state.base.join("launcher-config.json"),
        default_launch: LaunchOptions::default(),
        starting_values: settings::starting(),
        definitions: settings::definitions(),
        notice,
        onboarding_revision: config::ONBOARDING_REVISION,
        shader_translator: SHADER_TRANSLATOR,
    })
}

#[tauri::command]
fn hardware_info() -> hardware::Hardware {
    hardware::detect()
}

/// Whether the desktop shortcut exists.
#[tauri::command]
fn desktop_shortcut_status() -> bool {
    shortcut::exists()
}

/// Puts the desktop shortcut on the desktop, with the launcher's icon or the picked `.ico`.
#[tauri::command]
fn desktop_shortcut(icon: Option<PathBuf>) -> Reply<PathBuf> {
    reply(shortcut::create(icon.as_deref()))
}

/// The Recommended setup for this PC's hardware.
#[tauri::command]
fn recommended_settings(choices: Option<recommend::Choices>) -> recommend::Recommendation {
    recommend::recommend_with(&hardware::detect(), &choices.unwrap_or_default())
}

/// The estimated effect of each value the onboarding may change (`recommend::effects`).
#[tauri::command]
fn recommendation_effects() -> Vec<recommend::Effect> {
    recommend::effects()
}

/// The displays attached to the desktop, the primary first.
#[tauri::command]
fn display_list() -> Vec<setup_probe::Display> {
    setup_probe::displays()
}

/// The kind of drive `path` is on: nvme, ssd, hdd or unknown.
#[tauri::command]
fn drive_kind(path: PathBuf) -> setup_probe::Drive {
    setup_probe::drive_kind(&path)
}

/// Copies of launcher-config.json and settings.ini (in `data_dir`) before the onboarding
/// changes them, once: the copies made.
#[tauri::command]
fn backup_setup(state: State<'_, Launcher>, data_dir: PathBuf) -> Reply<Vec<PathBuf>> {
    let files = [state.base.join("launcher-config.json"), settings::path(&data_dir)];
    reply(setup_probe::backup(&files))
}

#[tauri::command]
fn check_path(key: String, path: PathBuf) -> Reply<()> {
    reply(validate_path(&key, &path))
}

#[tauri::command]
fn save_config(state: State<'_, Launcher>, config: Config) -> Reply<()> {
    let _lock = settings_write(&state.settings_io)?;
    reply(config.save(&state.base))
}

#[tauri::command]
fn load_settings(state: State<'_, Launcher>, data_dir: PathBuf) -> Reply<Values> {
    let _lock = state.settings_io.lock().unwrap();
    reply(config::data_dir(&data_dir).and_then(|dir| settings::load(&dir)))
}

#[tauri::command]
fn save_settings(state: State<'_, Launcher>, data_dir: PathBuf, changes: Values) -> Reply<Values> {
    let _lock = settings_write(&state.settings_io)?;
    reply(config::data_dir(&data_dir).and_then(|dir| settings::save(&dir, &changes)))
}

#[tauri::command]
fn load_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
    data_dir: PathBuf,
) -> Reply<bindings::BindingsPayload> {
    let _lock = state.settings_io.lock().unwrap();
    let target = bindings::resolve_path(&bindings_path, &game_dir, &data_dir, &state.base);
    reply(bindings::load(&target))
}

/// Saves over exactly the file the Controls tab loaded (`expected`), the one
/// Play uses; a file changed since is refused with `bindings-changed`.
#[tauri::command]
fn save_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
    data_dir: PathBuf,
    expected: bindings::Source,
    bindings: bindings::Bindings,
) -> Reply<bindings::BindingsPayload> {
    let _lock = settings_write(&state.settings_io)?;
    reply(bindings::write_resolved(
        &bindings_path, &game_dir, &data_dir, &state.base, Some(&expected),
        |path| bindings::edit(path, &expected, Some(bindings.clone())),
    ))
}

#[tauri::command]
fn reset_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
    data_dir: PathBuf,
    expected: bindings::Source,
) -> Reply<bindings::BindingsPayload> {
    let _lock = settings_write(&state.settings_io)?;
    reply(bindings::write_resolved(
        &bindings_path, &game_dir, &data_dir, &state.base, Some(&expected),
        |path| bindings::edit(path, &expected, None),
    ))
}

#[tauri::command]
fn start_process(
    app: AppHandle,
    state: State<'_, Launcher>,
    config: Config,
    kind: process::Kind,
    changes: Values,
) -> Reply<()> {
    let (_operation, _settings) = begin_operation(&state, "Runtime installation is in progress")?;
    reply(state.runner.start(app, &state.base, config, kind, changes))
}

/// The shader cache's daily clean-up ([`cache_clean`]): when it is on, due
/// and nothing runs. What it freed goes to the launcher's log too.
#[tauri::command]
async fn clean_cache(app: AppHandle, state: State<'_, Launcher>, config: Config) -> Reply<Option<String>> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let cache = &config.paths.cache_dir;
        if !config.launch.clean_cache || !cache.is_absolute() || state.runner.busy() {
            return Ok(None);
        }
        let now = std::time::SystemTime::now();
        if !reply(cache_clean::due(&state.base, now))? {
            return Ok(None);
        }
        // Steps aside once Play starts: the game reads the cache.
        let runner = state.runner.clone();
        let summary = cache_clean::clean_unless(cache, now, cache_clean::CAP, || runner.busy()).summary();
        if let Some(text) = &summary {
            let logs = state.base.join("logs");
            if fs::create_dir_all(&logs).is_ok()
                && let Ok(mut log) = fs::OpenOptions::new().create(true).append(true).open(logs.join("launcher.log"))
            {
                use std::io::Write;
                let _ = writeln!(log, "[launcher] {text}");
            }
            let _ = tauri::Emitter::emit(&app, "process-log", [process::Line { source: "launcher", text: text.clone() }]);
        }
        Ok(summary)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn stop_process(state: State<'_, Launcher>) -> Reply<()> {
    reply(state.runner.stop())
}

#[tauri::command]
async fn runtime_status(beer_exe: PathBuf) -> Reply<Vec<runtimes::Status>> {
    async_runtime::spawn_blocking(move || {
        let root = process::runtime_dir(&beer_exe).ok();
        runtimes::list(root.as_deref())
    })
    .await
    .map_err(|error| error.to_string())
}

fn runtime_operation(
    state: &Launcher,
    exe: &Path,
    action: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<runtimes::Status>> {
    let (_operation, settings) =
        begin_operation(state, "An installation is already in progress").map_err(anyhow::Error::msg)?;
    // Runtimes do not touch settings: saves can go on meanwhile.
    drop(settings);
    ensure!(
        !state.runner.busy(),
        "Stop the current Beer operation before installing runtimes"
    );
    let root = process::runtime_dir(exe)?;
    action(&root)?;
    Ok(runtimes::list(Some(&root)))
}

#[tauri::command]
async fn install_runtimes(
    app: AppHandle,
    state: State<'_, Launcher>,
    beer_exe: PathBuf,
    id: Option<String>,
) -> Reply<Vec<runtimes::Status>> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply(runtime_operation(&state, &beer_exe, |root| {
            runtimes::install(&app, root, id.as_deref())
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn import_runtime(
    app: AppHandle,
    state: State<'_, Launcher>,
    beer_exe: PathBuf,
    id: String,
    files: Vec<PathBuf>,
) -> Reply<Vec<runtimes::Status>> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply(runtime_operation(&state, &beer_exe, |root| {
            runtimes::import(&app, root, &id, &files)
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn check_update() -> Reply<updater::UpdateInfo> {
    async_runtime::spawn_blocking(|| reply(updater::check()))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn install_update(
    app: AppHandle,
    state: State<'_, Launcher>,
    beer_exe: PathBuf,
) -> Reply<updater::UpdateInfo> {
    // The Linux archive is updated by hand: the installer replaces Windows files.
    if cfg!(target_os = "linux") {
        return Err("Updates on Linux are manual: download the Linux archive from the release page and extract it into a fresh folder.".into());
    }
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let base = state.base.clone();
        reply(freeze_for_update(&state, || {
            updater::install_and_restart(&app, &beer_exe, || save_backup::before_update(&base))
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The Beer versions kept as files beside `beer_exe` (`versions\<version>\`).
#[tauri::command]
async fn list_versions(beer_exe: PathBuf) -> Reply<Vec<updater::versions::KeptVersion>> {
    async_runtime::spawn_blocking(move || {
        let Some(root) = beer_exe.parent().filter(|dir| dir.is_absolute() && dir.is_dir()) else {
            return Ok(Vec::new());
        };
        Ok(updater::versions::list(root))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Switches to the kept `version`: checked, the running one kept, saves and
/// settings backed up, then the launcher restarts as that version.
#[tauri::command]
async fn install_version(
    app: AppHandle,
    state: State<'_, Launcher>,
    beer_exe: PathBuf,
    version: String,
) -> Reply<()> {
    if cfg!(target_os = "linux") {
        return Err("Switching versions on Linux is manual: extract the version's Linux archive into a fresh folder.".into());
    }
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let base = state.base.clone();
        reply(freeze_for_update(&state, || {
            updater::versions::install_and_restart(&app, &beer_exe, &version, &base)
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Links the launcher may open. Only these fixed URLs are accepted.
const COMMUNITY_LINKS: &[(&str, &str)] = &[
    ("nvidia-driver", "https://www.nvidia.com/en-us/geforce/drivers/"),
];

/// The folder `beer.exe` runs from (its runtimes, the MFG ini), or the
/// launcher's own folder when beer.exe is not chosen yet.
fn runtime_root(state: &Launcher, config: &Config) -> PathBuf {
    process::runtime_dir(&config.paths.beer_exe).unwrap_or_else(|_| state.base.clone())
}

#[tauri::command]
async fn pc_checks(state: State<'_, Launcher>, config: Config, console: String, texture: String) -> Reply<Vec<pcsetup::Check>> {
    let root = runtime_root(&state, &config);
    async_runtime::spawn_blocking(move || pcsetup::run_checks(&config, &root, &console, &texture))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn pc_fix(state: State<'_, Launcher>, config: Config, id: String) -> Reply<String> {
    let root = runtime_root(&state, &config);
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        // A fix can write in Beer's folder: never while an update does.
        let (_operation, settings) = begin_operation(&state, "Another launcher operation is in progress")?;
        drop(settings);
        // The game and Prepare Shaders read the shader-replace folder.
        if id == "shaders" && state.runner.busy() {
            return Err("Stop the game or Prepare Shaders first: they read the shader-replace folder.".to_owned());
        }
        reply(pcsetup::apply(&id, &config, &root))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn texpack_status(config: Config) -> texpack::Status {
    texpack::status(&config)
}

#[tauri::command]
fn texpack_import(config: Config, path: PathBuf) -> Reply<texpack::Status> {
    reply(texpack::import(&config, &path))
}

/// The NVIDIA shader heap check alone, for the launcher's status strip.
#[tauri::command]
async fn nvheap_status(state: State<'_, Launcher>, config: Config) -> Reply<Option<pcsetup::Check>> {
    let root = runtime_root(&state, &config);
    async_runtime::spawn_blocking(move || pcsetup::nvprofile_check(&config, &root))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn find_saves(data_dir: PathBuf, extra: Option<PathBuf>) -> Vec<pcsetup::SaveSource> {
    pcsetup::find_saves(&data_dir, extra.as_deref())
}

#[tauri::command]
fn import_saves(state: State<'_, Launcher>, source: PathBuf, data_dir: PathBuf) -> Reply<String> {
    // Match start_process's lock order and hold both locks through the swap.
    let (_operation, _settings) = begin_operation(&state, "Another launcher operation is in progress")?;
    if state.runner.busy() {
        return Err("Stop the current operation before importing saves.".into());
    }
    reply(save_import::import_saves(&source, &data_dir))
}

#[tauri::command]
fn save_summary(data_dir: PathBuf) -> save_archive::SaveSummary {
    save_archive::summary(&data_dir)
}

#[tauri::command]
fn export_saves(state: State<'_, Launcher>, data_dir: PathBuf, dest: PathBuf) -> Reply<String> {
    let _operation = state
        .operations
        .try_lock()
        .map_err(|_| "Another launcher operation is in progress".to_owned())?;
    if state.runner.busy() {
        return Err("Close the game before exporting saves.".into());
    }
    reply(save_archive::export(&data_dir, &dest))
}

/// The save backups, newest first.
#[tauri::command]
fn list_save_backups(data_dir: PathBuf) -> Reply<Vec<save_backup::Backup>> {
    reply(save_backup::title(&data_dir).and_then(|title| save_backup::list(&title)))
}

/// Copies the active saves into a new backup.
#[tauri::command]
fn backup_saves(state: State<'_, Launcher>, data_dir: PathBuf) -> Reply<String> {
    let _operation = state
        .operations
        .try_lock()
        .map_err(|_| "Another launcher operation is in progress".to_owned())?;
    if state.runner.busy() {
        return Err("Close the game before backing up saves.".into());
    }
    reply((|| {
        let backup = save_backup::snapshot(&save_backup::title(&data_dir)?, save_backup::Reason::Manual)?;
        let backup = backup.context("There are no saves to back up yet.")?;
        Ok(format!("Backed up {} story saves.", backup.slots))
    })())
}

/// Makes a backup the active saves again; the saves it replaces are kept
/// as a backup of their own.
#[tauri::command]
fn restore_save_backup(state: State<'_, Launcher>, data_dir: PathBuf, id: String) -> Reply<String> {
    // The same locks, in the same order, as an import.
    let (_operation, _settings) = begin_operation(&state, "Another launcher operation is in progress")?;
    if state.runner.busy() {
        return Err("Close the game before restoring saves.".into());
    }
    reply((|| {
        let slots = save_backup::restore(&save_backup::title(&data_dir)?, &id)?;
        Ok(format!("Restored {slots} story saves. The saves they replaced are kept as a backup."))
    })())
}

#[tauri::command]
fn import_save_archive(state: State<'_, Launcher>, archive: PathBuf, data_dir: PathBuf) -> Reply<String> {
    // The same locks, in the same order, as a folder import.
    let (_operation, _settings) = begin_operation(&state, "Another launcher operation is in progress")?;
    if state.runner.busy() {
        return Err("Stop the current operation before importing saves.".into());
    }
    reply(save_archive::import(&archive, &data_dir))
}

/// Opens a folder or a link with the desktop's own program: Explorer on
/// Windows, `xdg-open` on Linux.
fn desktop_open(target: impl AsRef<std::ffi::OsStr>) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::open(target.as_ref());
    #[cfg(not(target_os = "linux"))]
    {
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .context("The Windows folder could not be located")?
            .join("explorer.exe");
        process::command(explorer).arg(target).spawn()?;
        Ok(())
    }
}

#[tauri::command]
fn open_link(name: String) -> Reply<()> {
    reply((|| {
        let url = COMMUNITY_LINKS
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, url)| *url)
            .context("Unknown link")?;
        desktop_open(url).context("Opening the link in your browser")?;
        Ok(())
    })())
}

/// Saves the logs, a summary of this PC and the game's settings as one
/// `.zip` at `dest`, to share with a problem report (`logs.rs`).
#[tauri::command]
fn save_logs(state: State<'_, Launcher>, dest: PathBuf, data_dir: Option<PathBuf>) -> Reply<PathBuf> {
    reply((|| {
        let hardware = serde_json::to_string_pretty(&hardware::detect()).unwrap_or_default();
        let build = BUILD_ID.trim_start_matches("BEER-BUILD-ID:").trim_end_matches(';');
        let summary = format!(
            "Beer launcher {} (build {build})\n\nThis PC:\n{hardware}\n",
            updater::CURRENT_VERSION
        );
        logs::save(&state.base, data_dir.as_deref().filter(|d| !d.as_os_str().is_empty()), &summary, &dest)
    })())
}

/// The game's save folder in `data_dir`, made when there are no saves yet,
/// so it can always be opened.
fn save_folder(data_dir: &Path) -> Result<PathBuf> {
    let saves = config::data_dir(data_dir)?.join(save_import::TITLE).join("saves");
    fs::create_dir_all(&saves).with_context(|| format!("Creating {}", saves.display()))?;
    Ok(saves)
}

/// Where photo mode's pictures go: `screenshots` in the data folder, as
/// beer.exe writes them; made when there are none yet.
fn screenshot_folder(data_dir: &Path) -> Result<PathBuf> {
    let folder = config::data_dir(data_dir)?.join("screenshots");
    fs::create_dir_all(&folder).with_context(|| format!("Creating {}", folder.display()))?;
    Ok(folder)
}

/// Opens the photo mode folder in Explorer.
#[tauri::command]
fn open_screenshots(data_dir: PathBuf) -> Reply<()> {
    reply((|| {
        let folder = screenshot_folder(&data_dir)?;
        desktop_open(folder).context("Opening the photo folder")?;
        Ok(())
    })())
}

/// Opens the save folder in Explorer.
#[tauri::command]
fn open_saves(data_dir: PathBuf) -> Reply<()> {
    reply((|| {
        let saves = save_folder(&data_dir)?;
        desktop_open(saves).context("Opening the save folder")?;
        Ok(())
    })())
}

#[cfg(test)]
#[test]
fn the_save_folder_is_the_data_folders_saves_and_is_made_when_missing() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let saves = save_folder(&data).unwrap();
    assert_eq!(saves, data.join("7952987A").join("saves"));
    assert!(saves.is_dir());
    // Existing saves are left as they are.
    fs::write(saves.join("slot"), b"save").unwrap();
    assert_eq!(save_folder(&data).unwrap(), saves);
    assert_eq!(fs::read(saves.join("slot")).unwrap(), b"save");
    // No data folder chosen, or a file in its place: an error, nothing made.
    assert!(save_folder(Path::new("")).is_err());
    let file = temp.path().join("file");
    fs::write(&file, b"x").unwrap();
    assert!(save_folder(&file).is_err());
}

/// The trainer menu's files in the data folder (`trainer.rs`).
#[tauri::command]
fn trainer_status(data_dir: PathBuf, beer_exe: PathBuf) -> trainer::State {
    trainer::state(&data_dir, &beer_exe)
}

/// Turning the trainer on, and Restore: copies Beer's files into the data
/// folder, adding only (`trainer::sync_with`).
#[tauri::command]
async fn trainer_enable(state: State<'_, Launcher>, data_dir: PathBuf, beer_exe: PathBuf) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let (_operation, settings) = begin_operation(&state, "Another launcher operation is in progress")?;
        drop(settings);
        if state.runner.busy() {
            return Err("Close the game before changing the trainer.".into());
        }
        // The trainer's files come in their own zip; without them this says
        // so (`trainer::NOT_SHIPPED`).
        reply(trainer::enable(&data_dir, &beer_exe))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The trainer's keys into its own `.ini`: not supported yet, so it says so
/// and changes nothing.
#[tauri::command]
fn trainer_keys(data_dir: PathBuf, menu: String, list: String) -> Reply<()> {
    reply(trainer::write_trainer_keys(&trainer::dir(&data_dir).join(trainer::INI), &menu, &list))
}

/// The keys TrueKeys uses, for the trainer key warning.
#[tauri::command]
fn truekeys_keys(game_dir: PathBuf) -> Vec<String> {
    truekeys::bound_keys(&game_dir)
}

/// Opens the `licenses` folder beside the launcher in Explorer.
#[tauri::command]
fn open_licenses() -> Reply<()> {
    reply((|| {
        let folder = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("licenses")))
            .filter(|dir| dir.is_dir())
            .context("The licenses folder is not beside the launcher. Extract the full release zip again.")?;
        desktop_open(folder).context("Opening the licenses folder")?;
        Ok(())
    })())
}

/// TrueKeys in the game folder (`truekeys.rs`).
#[tauri::command]
fn truekeys_status(game_dir: PathBuf) -> truekeys::State {
    truekeys::state(&game_dir)
}

fn truekeys_operation(
    state: &Launcher,
    action: impl FnOnce() -> Result<String>,
) -> Reply<String> {
    let (_operation, settings) = begin_operation(state, "Another launcher operation is in progress")?;
    drop(settings);
    if state.runner.busy() {
        return Err("Close the game before changing TrueKeys.".into());
    }
    reply(action())
}

/// Downloads the pinned TrueKeys release when needed and installs it into the game folder.
#[tauri::command]
async fn truekeys_install(app: AppHandle, state: State<'_, Launcher>, game_dir: PathBuf, data_dir: PathBuf) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        truekeys_operation(&state, || truekeys::install(&app, &state.base, &game_dir, &data_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Removes TrueKeys from the game folder, keeping a copy of its `truekeys.ini`.
#[tauri::command]
async fn truekeys_uninstall(app: AppHandle, state: State<'_, Launcher>, game_dir: PathBuf, data_dir: PathBuf) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        truekeys_operation(&state, || truekeys::uninstall(&app, &state.base, &game_dir, &data_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn open_logs(state: State<'_, Launcher>) -> Reply<()> {
    reply((|| {
        let logs = state.base.join("logs");
        fs::create_dir_all(&logs).context("Creating the logs folder")?;
        desktop_open(logs).context("Opening the logs folder")?;
        Ok(())
    })())
}

/// The build's identity (`build.rs`), kept in the executable as
/// `BEER-BUILD-ID:<id>;` for scripts/build-release.ps1 to check.
#[used]
static BUILD_ID: &str = concat!("BEER-BUILD-ID:", env!("BEER_BUILD_ID"), ";");

#[cfg(windows)]
fn window_error_message(error: &str, runtime_available: bool) -> String {
    let mut message = format!("Beer could not open the launcher window.\n\n{error}");
    if !runtime_available {
        message.push_str(
            "\n\nThe launcher shows its interface with Microsoft Edge WebView2, \
             and Windows could not find it. Install or repair the Evergreen WebView2 Runtime, \
             then open the launcher again.\n\nhttps://developer.microsoft.com/en-us/microsoft-edge/webview2/",
        );
    }
    message
}

/// The window could not open, so there is no window or web page to show the
/// error in: a plain Windows message box instead.
#[cfg(windows)]
fn show_window_error(error: &tauri::Error) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::{HSTRING, w};

    let message = window_error_message(&error.to_string(), tauri::webview_version().is_ok());
    // SAFETY: both strings live for the whole call; no owner window.
    unsafe {
        let _ = MessageBoxW(None, &HSTRING::from(message), w!("Beer Launcher"), MB_OK | MB_ICONERROR);
    }
}

#[cfg(all(test, windows))]
#[test]
fn webview_guidance_only_appears_when_the_runtime_is_not_found() {
    let missing = window_error_message("window creation failed", false);
    assert!(missing.contains("window creation failed"));
    assert!(missing.contains("Evergreen WebView2 Runtime"));
    let other = window_error_message("access denied", true);
    assert!(other.contains("access denied"));
    assert!(!other.contains("WebView2"));
}

/// Set for the launcher the updater starts in place of the one it updated:
/// it waits for that one to end instead of giving way to it.
pub(crate) const RELAUNCHED_ENV: &str = "BEER_LAUNCHER_RELAUNCHED";

/// One launcher at a time (two would run the game twice and write the same
/// files): whether this is the one. A second one brings the first to the
/// front instead. One the updater started waits for the one it replaces.
#[cfg(windows)]
fn first_launcher() -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    let relaunched = std::env::var_os(RELAUNCHED_ENV).is_some();
    // SAFETY: before any other thread runs.
    unsafe { std::env::remove_var(RELAUNCHED_ENV) };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        // SAFETY: a named mutex; the handle is kept open for the launcher's
        // life (never closed) when this is the first.
        let Ok(mutex) = (unsafe { CreateMutexW(None, false, w!("Local\\BeerLauncher")) }) else {
            return true;
        };
        // SAFETY: the error of the call just made.
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return true;
        }
        // SAFETY: our own handle, not used again.
        let _ = unsafe { CloseHandle(mutex) };
        if !relaunched {
            focus_first_launcher();
            return false;
        }
        if std::time::Instant::now() >= until {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Brings the other launcher's window (a visible top-level window of
/// another process of this executable) to the front, restored.
#[cfg(windows)]
fn focus_first_launcher() {
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE,
        SetForegroundWindow, ShowWindow,
    };
    let Some(me) = std::env::current_exe().ok().and_then(|exe| exe.file_name().map(|n| n.to_ascii_lowercase())) else {
        return;
    };
    struct Look {
        me: std::ffi::OsString,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: `lparam` is the `Look` below, alive for the enumeration.
        let look = unsafe { &mut *(lparam.0 as *mut Look) };
        let mut pid = 0;
        // SAFETY: plain window and process queries; the process handle is closed.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
            if pid == std::process::id() || !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok() {
                return true.into();
            }
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return true.into();
            };
            let mut name = [0u16; 1024];
            let mut len = name.len() as u32;
            let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(name.as_mut_ptr()), &raw mut len);
            let _ = CloseHandle(process);
            if named.is_ok() {
                use std::os::windows::ffi::OsStringExt;
                let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&name[..len as usize]));
                if path.file_name().is_some_and(|n| n.to_ascii_lowercase() == look.me) {
                    look.found = Some(hwnd);
                    return false.into();
                }
            }
        }
        true.into()
    }
    let mut look = Look { me, found: None };
    // SAFETY: the callback reads `look` only while this call runs.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut look as isize)) };
    if let Some(hwnd) = look.found {
        // SAFETY: plain window calls on a live window.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn main() {
    std::hint::black_box(BUILD_ID);
    // `Back to Beer <version>.cmd` (`updater::versions`): switch back, no window.
    if let Some(code) = updater::versions::from_command_line() {
        std::process::exit(code);
    }
    #[cfg(windows)]
    if !first_launcher() {
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            updater::cleanup_old_launcher();
            let user_data = Path::new("F:/UserData");
            let portable = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_owned))
                .filter(|dir| portable_directory(dir));
            let base = if let Some(dir) = portable {
                dir
            } else if user_data.is_dir() {
                user_data.join("beer-launcher")
            } else {
                app.path().app_config_dir()?
            };
            let webview_data = base.join("webview");
            fs::create_dir_all(&webview_data)?;
            app.manage(Launcher::new(base));
            let window = &app.config().app.windows[0];
            let mut builder = tauri::WebviewWindowBuilder::from_config(app, window)?.data_directory(webview_data);
            if let Ok(Some(monitor)) = app.primary_monitor() {
                let scale = monitor.scale_factor();
                let area = monitor.work_area().size;
                let (width, height) = first_size(f64::from(area.width) / scale, f64::from(area.height) / scale);
                builder = builder.inner_size(width, height).center();
            }
            let result = builder.build();
            #[cfg(windows)]
            if let Err(error) = &result {
                show_window_error(error);
            }
            result?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Not while an update moves files or puts them back.
                if !updater::begin_close() {
                    api.prevent_close();
                    return;
                }
                let runner = window.state::<Launcher>().runner.clone();
                // The game is asked to close as with Stop, and the launcher
                // (hidden, still reading the game's output) goes once it has.
                if runner.playing() {
                    api.prevent_close();
                    let _ = window.hide();
                    let _ = runner.stop();
                    let app = window.app_handle().clone();
                    std::thread::spawn(move || {
                        let until = std::time::Instant::now() + std::time::Duration::from_secs(35);
                        while runner.busy() && std::time::Instant::now() < until {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        app.exit(0);
                    });
                    return;
                }
                let _ = runner.stop();
            }
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            hardware_info,
            recommended_settings,
            recommendation_effects,
            display_list,
            drive_kind,
            backup_setup,
            desktop_shortcut_status,
            desktop_shortcut,
            save_logs,
            check_path,
            save_config,
            load_settings,
            save_settings,
            load_bindings,
            save_bindings,
            reset_bindings,
            start_process,
            stop_process,
            clean_cache,
            runtime_status,
            install_runtimes,
            import_runtime,
            check_update,
            install_update,
            list_versions,
            install_version,
            open_logs,
            open_link,
            pc_checks,
            pc_fix,
            texpack_status,
            texpack_import,
            nvheap_status,
            find_saves,
            import_saves,
            save_summary,
            export_saves,
            import_save_archive,
            open_saves,
            open_screenshots,
            list_save_backups,
            backup_saves,
            restore_save_backup,
            truekeys_status,
            truekeys_install,
            truekeys_uninstall,
            truekeys_keys,
            trainer_status,
            trainer_enable,
            trainer_keys,
            open_licenses,
        ])
        .run(tauri::generate_context!())
        .expect("Beer Launcher failed to start");
}

/// The window's size when it opens, in logical pixels: about 62% of the screen's
/// work area across, in the 1040×700 shape the layout is drawn for, no taller than
/// 90% of the work area, and never below 1040×700. Interface size "Auto" then
/// scales the text and controls up to match.
fn first_size(work_width: f64, work_height: f64) -> (f64, f64) {
    const BASE: (f64, f64) = (1040.0, 700.0);
    let mut width = (work_width * 0.62).max(BASE.0);
    let mut height = width * BASE.1 / BASE.0;
    let tallest = (work_height * 0.9).max(BASE.1);
    if height > tallest {
        height = tallest;
        width = height * BASE.0 / BASE.1;
    }
    (width.round(), height.round())
}

#[cfg(test)]
mod window_tests {
    use super::first_size;

    #[test]
    fn the_window_opens_in_proportion_to_the_screen() {
        // 2560×1440 at 100% (taskbar 40 px): bigger than the old 1040×700.
        assert_eq!(first_size(2560.0, 1400.0), (1587.0, 1068.0));
        assert_eq!(first_size(1920.0, 1040.0), (1190.0, 801.0));
        // Small or scaled-up screens keep the designed minimum.
        assert_eq!(first_size(1366.0, 728.0), (1040.0, 700.0));
        assert_eq!(first_size(1536.0, 824.0), (1040.0, 700.0));
        // An ultrawide is limited by its height.
        assert_eq!(first_size(5120.0, 1400.0), (1872.0, 1260.0));
    }
}

fn portable_directory(dir: &Path) -> bool {
    dir.join("launcher-config.json").is_file() || dir.join("beer-portable.txt").is_file()
}

#[test]
fn portable_mode_accepts_a_marker_or_an_existing_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    assert!(!portable_directory(dir));
    let marker = dir.join("beer-portable.txt");
    fs::write(&marker, b"").unwrap();
    assert!(portable_directory(dir));
    assert!(!dir.join("launcher-config.json").exists());
    fs::remove_file(&marker).unwrap();
    fs::create_dir(&marker).unwrap();
    assert!(!portable_directory(dir));
    fs::write(dir.join("launcher-config.json"), b"{}").unwrap();
    assert!(portable_directory(dir));
}
