use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    config::{self, Config, GAME_EXE},
    settings::{self, DEFAULT, SETTINGS, Values},
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Play,
    Shaders,
    Profile,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Shaders => "Prepare Shaders",
            Self::Profile => "NVIDIA Shader Profile",
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    kind: Kind,
    active: bool,
    message: String,
    done: Option<u64>,
    total: Option<u64>,
    failed: bool,
}

#[derive(Serialize, Clone)]
pub struct Line {
    pub source: &'static str,
    pub text: String,
}

#[derive(Default)]
struct Active {
    kind: Option<Kind>,
    child: Option<Child>,
    cancelled: bool,
}

#[derive(Clone, Default)]
pub struct Runner {
    active: Arc<Mutex<Active>>,
}

pub fn command(path: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn ps_single_quote(text: &str) -> String {
    // PowerShell reads U+2018, U+2019, U+201A and U+201B as a single quote too.
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for c in text.chars() {
        quoted.push(c);
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

/// A declined UAC prompt exits 1223 (ERROR_CANCELLED), not `exit $null` (0).
#[cfg(windows)]
pub(crate) fn run_nvprofile_elevated(exe: &Path, root: &Path) -> bool {
    let script = format!(
        "try {{ $p = Start-Process -FilePath {} -ArgumentList 'nvprofile' -WorkingDirectory {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop }} catch {{ exit 1223 }}; if (-not $p) {{ exit 1223 }}; exit $p.ExitCode",
        ps_single_quote(&exe.to_string_lossy()),
        ps_single_quote(&root.to_string_lossy()),
    );
    command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .status()
        .is_ok_and(|s| s.success() || s.code() == Some(3))
}

#[cfg(not(windows))]
pub(crate) fn run_nvprofile_elevated(_exe: &Path, _root: &Path) -> bool {
    false
}

/// Warns in the launcher console before Play / Prepare Shaders when foreign
/// files (such as other builds' shader packs) are mixed into
/// Beer's `shader-replace/` folder.
fn warn_foreign_shaders(config: &Config, root: &Path, output: &mut Output) {
    let Some(dir) = crate::pcsetup::resolve_shader_replace_dir(config, root) else {
        return;
    };
    let audit = crate::pcsetup::audit_shader_replace(&dir);
    if audit.foreign_files.is_empty() {
        return;
    }
    let marker = if audit.has_pack_marker {
        " (another build's shader pack detected)"
    } else {
        ""
    };
    output.note(&format!(
        "Warning: found {} foreign file(s) in shader-replace{marker} — foreign shader packs can cause missing pipelines or a black 3D world. Open PC Setup -> Remove foreign shaders to clean it.",
        audit.foreign_files.len(),
    ));
}

/// Silently ensures the NVIDIA driver shader-heap profile is registered for
/// `beer.exe` before launching Play; prompts UAC once only when exit code 2
/// indicates the profile needs administrator privileges to be created/updated.
fn ensure_nvprofile(exe: &Path, root: &Path, output: &mut Output) {
    // The driver profile is the Windows driver's: Linux has none to set.
    if cfg!(target_os = "linux") {
        return;
    }
    let is_nvidia = crate::hardware::detect()
        .gpu
        .is_some_and(|gpu| gpu.to_ascii_lowercase().contains("nvidia"));
    if !is_nvidia || !exe.is_file() {
        return;
    }
    let Ok(status) = command(exe).current_dir(root).arg("nvprofile").status() else {
        return;
    };
    if status.code() == Some(2) {
        output.message("Applying NVIDIA driver shader profile (UAC prompt)…");
        output.note("NVIDIA driver shader heap profile needs one-time administrator approval.");
        if run_nvprofile_elevated(exe, root) {
            output.note("NVIDIA driver shader heap profile applied.");
        } else {
            output.note("Skipped NVIDIA driver shader heap profile (elevation canceled or failed); continuing launch.");
        }
    }
}

pub fn runtime_dir(exe: &Path) -> Result<PathBuf> {
    config::validate_path("beerExe", exe)?;
    Ok(exe
        .parent()
        .context("The Beer executable needs a parent directory")?
        .to_owned())
}

fn resolve_runtime_dir(root: &Path, game_dir: &Path, subdir: &str, marker: &str) -> Option<PathBuf> {
    [root.join(subdir), game_dir.join("bin").join(subdir)]
        .into_iter()
        .find(|dir| dir.join(marker).is_file())
}

/// Whether DLSS frame generation needs the unlocker on this card: RTX 50 has
/// every mode, RTX 40 has 2x (the unlocker adds 3x and 4x), RTX 20 and 30 have
/// none. An unknown card keeps it.
fn unlocker_needed(gpu: Option<&str>, frame_generation: Option<&str>) -> bool {
    match gpu.and_then(crate::recommend::card).map(|(series, _)| series) {
        Some(50) => false,
        Some(40) => matches!(frame_generation, Some("3x" | "4x")),
        _ => true,
    }
}

/// The frame recorder's file for a Play started at `now`: `metrics-<seconds>.csv`
/// in the logs folder, a new file each run.
fn metrics_file(logs: &Path, now: SystemTime) -> PathBuf {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    logs.join(format!("metrics-{secs}.csv"))
}

/// The variables for the input chosen on Home: the button prompts, and the
/// mouse pointer hidden for a controller. `auto` sets nothing (the prompts
/// follow the last input, as `bindings.ini` says).
fn input_env(input: &str) -> &'static [(&'static str, &'static str)] {
    match input {
        "keyboard" => &[("BEER_PROMPTS", "keys")],
        "xbox" => &[("BEER_PROMPTS", "xbox"), ("BEER_HIDE_PAD_CURSOR", "1")],
        "playstation" => &[("BEER_PROMPTS", "ps"), ("BEER_HIDE_PAD_CURSOR", "1")],
        _ => &[],
    }
}

fn resolve_mfg_unlocker(
    root: &Path,
    game_dir: &Path,
    launch: &config::LaunchOptions,
    streamline_present: bool,
) -> Result<Option<PathBuf>> {
    if !launch.use_mfg_unlocker || !streamline_present {
        return Ok(None);
    }
    if !launch.mfg_unlocker.as_os_str().is_empty() {
        config::validate_path("mfgUnlocker", &launch.mfg_unlocker)?;
        return Ok(Some(launch.mfg_unlocker.clone()));
    }
    Ok([
        root.join("mfg").join("MFGUnlocker.dll"),
        game_dir.join("bin").join("mfg").join("MFGUnlocker.dll"),
    ]
    .into_iter()
    .find(|file| file.is_file()))
}

/// The MFG Unlocker's overlay settings, beside the working directory.
const MFG_UI_INI: &str = "RTX40MFG-UI.ini";

/// `text` (an `RTX40MFG-UI.ini`) with `[Overlay] FirstLaunchMenuShown=1`, so
/// the unlocker does not open its menu over the game on the first start, or
/// `None` when it already says so. Users still open it with its hotkey.
fn mfg_menu_marked_seen(text: &str) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut section = String::new();
    let mut overlay_end = None;
    for (i, line) in lines.iter_mut().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            section = trimmed.to_ascii_lowercase();
            continue;
        }
        if section == "[overlay]" {
            overlay_end = Some(i + 1);
            if let Some((key, value)) = trimmed.split_once('=') {
                if key.trim().eq_ignore_ascii_case("FirstLaunchMenuShown") {
                    if value.trim() == "1" {
                        return None;
                    }
                    *line = "FirstLaunchMenuShown=1".to_owned();
                    return Some(lines.join("\r\n") + "\r\n");
                }
            }
        }
    }
    match overlay_end.or_else(|| lines.iter().position(|l| l.trim().eq_ignore_ascii_case("[overlay]")).map(|i| i + 1)) {
        Some(at) => lines.insert(at, "FirstLaunchMenuShown=1".to_owned()),
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[Overlay]".to_owned());
            lines.push("FirstLaunchMenuShown=1".to_owned());
        }
    }
    Some(lines.join("\r\n") + "\r\n")
}

/// Beer already configures the unlocker: keep its first-launch menu closed.
fn mark_mfg_menu_seen(root: &Path) {
    let ini = root.join(MFG_UI_INI);
    // Only a missing file counts as empty: a file that cannot be read as text
    // (not UTF-8, say) keeps the user's settings instead of being replaced.
    let text = match fs::read_to_string(&ini) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(error) => {
            eprintln!("could not read {}: {error}", ini.display());
            None
        }
    };
    if let Some(seen) = text.as_deref().and_then(mfg_menu_marked_seen) {
        // Whole or not at all: a cut file would lose the user's settings.
        if let Err(error) = settings::atomic_write(&ini, seen.as_bytes()) {
            eprintln!("could not write {}: {error}", ini.display());
        }
    }
}

/// The translator's passes without its faster float math, in
/// [`SHADER_OPT_ENV`]. That variable is the user's own override, so it is
/// not managed (cleared): the launcher sets it only when the user has not.
const EXACT_SHADER_OPT: &str = "16383";
const SHADER_OPT_ENV: &str = "BEER_SHADER_OPT";

/// The translator's passes with none of its faster float math: [`EXACT_SHADER_OPT`]
/// without the host multiply for legacy multiplies (256) and the fast-math flags and
/// hardware conversions (512), so 16-bit results round as the console rounds them.
const PARITY_SHADER_OPT: &str = "15615";

/// "Console parity" (`console_parity`, off by default): what the launch sets so the
/// game runs the console's way, for comparing a run against it, over the launcher's
/// own choices and the settings file's (whose saved values are kept). Every
/// enhancement that changes what the game shows or simulates is put back: the
/// game's own upscaler and no generated frames, Reflex or Ray Reconstruction; the
/// screen effects; the console's draw distance, crowds and traffic; the title's five
/// recording threads, with which it keeps its own async compute; the camera's turn
/// limit; no weather changes, mods, ultrawide or pad extras; and a query whose draws
/// were not all drawn answered as visible. [`PARITY_SHADER_OPT`] is set as the fast
/// shader math switch sets its value: only when the user has not set their own.
/// Input, the window, the output size and the frame cap are left as chosen, as are
/// the title's own option fields in the settings file.
pub(crate) const CONSOLE_PARITY_ENV: &[(&str, &str)] = &[
    ("BEER_UPSCALER", "off"),
    ("BEER_RR", "off"),
    ("BEER_FRAME_GENERATION", "off"),
    ("BEER_REFLEX", "off"),
    ("BEER_TEXTURE_DETAIL", "full"),
    ("BEER_DEPTH_OF_FIELD", "on"),
    ("BEER_VIGNETTE", "on"),
    ("BEER_AIM_VIGNETTE", "on"),
    ("BEER_DARK_EDGES", "on"),
    ("BEER_HEAT_HAZE", "on"),
    ("BEER_COLOR_FILTER", "on"),
    ("BEER_FIRST_PERSON", "off"),
    ("BEER_DRAW_SCALE", "100%"),
    ("BEER_CROWD_DENSITY", "100%"),
    ("BEER_TRAFFIC_DENSITY", "100%"),
    ("BEER_SUBRENDER_WORKERS", "5"),
    ("BEER_TURN_LIMIT", "1"),
    ("BEER_WEATHER", "off"),
    ("BEER_ULTRAWIDE", "0"),
    ("BEER_NO_MODS", "1"),
    ("BEER_DS_TRIGGERS", "0"),
    ("BEER_DS_HAPTICS", "0"),
    ("BEER_QUERY_DROPPED_VISIBLE", "1"),
    // The console holds the game to its FPS cap.
    ("BEER_FRAME_PACING", "cap"),
    ("BEER_FRAME_CAP_SHOWN", "off"),
    // The console's own indirect light.
    ("BEER_GI_STEADY", "0"),
];

/// The variables [`CONSOLE_PARITY_ENV`] and [`PARITY_SHADER_OPT`] give a launch,
/// `own_shader_opt` when the user set `BEER_SHADER_OPT` themselves.
fn console_parity_env(own_shader_opt: bool) -> Vec<(&'static str, &'static str)> {
    let mut env = CONSOLE_PARITY_ENV.to_vec();
    if !own_shader_opt {
        env.push((SHADER_OPT_ENV, PARITY_SHADER_OPT));
    }
    env
}

fn overlay_theme_env(theme: &config::Theme) -> String {
    let mut parts = Vec::with_capacity(1 + theme.colors.len());
    parts.push(theme.preset.clone());
    for (key, value) in &theme.colors {
        parts.push(format!("{key}={value}"));
    }
    parts.join(";")
}

/// The `BEER_*` variables `prepare_command` sets (or leaves unset on purpose) from the
/// launcher's settings. The settings page's own launch keys (`SETTINGS` entries with an `env`,
/// such as `BEER_RESOLUTION`) are managed too, through [`is_managed_beer_env`].
const MANAGED_BEER_ENV_KEYS: &[&str] = &[
    "BEER_LOG",
    "BEER_GAME_DIR",
    "BEER_CACHE_DIR",
    "BEER_SHADER_REPLACE",
    "BEER_DATA_DIR",
    "BEER_DLSS_PATH",
    "BEER_FSR_PATH",
    "BEER_XESS_PATH",
    "BEER_STREAMLINE_DIR",
    "BEER_MNK_BINDINGS",
    "BEER_OVERLAY_THEME",
    "BEER_TEXPACK",
    "BEER_PRELOAD_THREADS",
    "BEER_PROMPTS",
    "BEER_HIDE_PAD_CURSOR",
    "BEER_XESS_FG",
    "BEER_MFG_UNLOCKER",
    "BEER_DLSS_PRESET",
    "BEER_DLSS_INT8",
    "BEER_DLSS_INT8_DIR",
    "BEER_OWNED",
    "BEER_RT",
    "BEER_SUBRENDER_WORKERS",
    "BEER_LAZY_PIPELINES",
    "BEER_PERF_OVERLAY",
    "BEER_HIDE_PIPELINE_BANNER",
    "BEER_METRICS",
    "BEER_GAME_LANGUAGE",
    "BEER_DISPLAY",
    "BEER_ULTRAWIDE",
    "BEER_NO_TEARING",
    "BEER_VSYNC",
    "BEER_ASYNC_COMPUTE",
    "BEER_WEATHER",
    "BEER_WEATHER_VARIANCE",
    // No longer set (`BEER_WEATHER` replaced it), but still cleared so an old
    // value cannot override the launcher's choice.
    "BEER_WEATHER_FIX",
    "BEER_PERF_CORNER",
    "BEER_FRAME_PACING",
    "BEER_FRAME_CAP_SHOWN",
    "BEER_DS_TRIGGERS",
    "BEER_DS_HAPTICS",
    "BEER_DS_TRIGGER_STRENGTH",
    "BEER_DS_LIGHTBAR",
    "BEER_MIP_BIAS",
    "BEER_KEPT_MIPS_MB",
    "BEER_DSTORAGE_CACHE_GB",
    "BEER_CONSOLE_RT_DEFAULTS",
    "BEER_GI_STEADY",
];

/// A `BEER_*` variable (its name in upper case) the launcher owns: cleared before each launch
/// so a value from an earlier run or the launcher's own environment cannot leak into this one.
/// Any other `BEER_*` variable is a user's diagnostic or tuning override and passes through.
fn is_managed_beer_env(upper_name: &str) -> bool {
    MANAGED_BEER_ENV_KEYS.contains(&upper_name)
        || SETTINGS
            .iter()
            .filter_map(|def| def.env)
            .any(|key| key.eq_ignore_ascii_case(upper_name))
}

/// Both Play and Prepare Shaders keep their shaders in `<cache>\shaders`. A
/// valid cache folder can still hold a file, or a folder that cannot be written,
/// by that name: say so before starting instead of failing in the engine.
fn shader_cache_dir(cache_dir: &Path) -> Result<PathBuf> {
    let shaders = config::writable_dir(&cache_dir.join("shaders"))?;
    fs::create_dir_all(&shaders)
        .with_context(|| format!("Creating the shader cache folder {}", shaders.display()))?;
    // An unnamed file that Windows deletes as soon as it is closed.
    tempfile::tempfile_in(&shaders)
        .with_context(|| format!("The shader cache folder {} cannot be written to", shaders.display()))?;
    Ok(shaders)
}

/// `BEER_WEATHER` for the launcher's weather choice: the game's own is `off`.
fn weather_env(choice: &str) -> &'static str {
    match choice {
        "fix" => "fix",
        "varied" => "varied",
        _ => "off",
    }
}

fn prepare_command(config: &Config, root: &Path, kind: Kind) -> Result<Command> {
    let paths = &config.paths;
    config::validate_runner_target(&paths.beer_exe)?;
    if let Some(reason) = crate::cpu::incompatibility(&paths.beer_exe) {
        anyhow::bail!(reason);
    }
    let mut child = command(&paths.beer_exe);
    child.current_dir(root);
    child
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Clear only the launcher's own `BEER_*` keys: user overrides such as
    // `BEER_PIPELINE_WORKERS` or `BEER_RT_FAST_TRACE` reach the game (#57, #66).
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if is_managed_beer_env(&name) {
            child.env_remove(key);
        }
    }
    child.env("BEER_LOG", "info").env("NO_COLOR", "1");
    if kind == Kind::Profile {
        return Ok(child);
    }

    config::validate_path("gameDir", &paths.game_dir)?;
    config::validate_path("cacheDir", &paths.cache_dir)?;
    config::validate_path("shaderReplace", &paths.shader_replace)?;
    shader_cache_dir(&paths.cache_dir)?;

    fs::create_dir_all(&paths.cache_dir).context("Creating the shader cache directory")?;
    child
        .env("BEER_GAME_DIR", &paths.game_dir)
        .env("BEER_CACHE_DIR", &paths.cache_dir);
    let shader_replace = if !paths.shader_replace.as_os_str().is_empty() {
        if !paths.shader_replace.is_dir() {
            anyhow::bail!(
                "The configured shader-replace folder does not exist: {}. Extract the full beer-win64.zip archive or fix Shader Replacements in Settings -> Advanced.",
                paths.shader_replace.display()
            );
        }
        Some(paths.shader_replace.clone())
    } else {
        [Some(root.join("shader-replace")), crate::pcsetup::source_shaders()]
            .into_iter()
            .flatten()
            .find(|path| path.is_dir())
    };
    let Some(dir) = shader_replace else {
        anyhow::bail!(
            "Missing 'shader-replace' folder next to beer.exe ({}). Extract the full beer-win64.zip archive (including the shader-replace folder) into one folder, not just the .exe files.",
            root.join("shader-replace").display()
        );
    };
    child.env("BEER_SHADER_REPLACE", dir);
    // What decides the shaders' code is given as Play gives it, so Prepare
    // Shaders fills the cache Play reads.
    // Fast shader math off: the exact passes, unless the user set their own.
    if !config.launch.fast_shader_math && std::env::var_os(SHADER_OPT_ENV).is_none() {
        child.env(SHADER_OPT_ENV, EXACT_SHADER_OPT);
    }
    // Always passed, as the game turns it on by default too.
    child.env("BEER_GI_STEADY", if config.launch.steady_gi { "1" } else { "0" });
    if kind == Kind::Shaders {
        // Console parity's values over those, as for Play (set last there).
        if config.launch.console_parity {
            for (key, value) in console_parity_env(std::env::var_os(SHADER_OPT_ENV).is_some()) {
                child.env(key, value);
            }
        }
        return Ok(child);
    }

    // A moved game folder can leave a stale, automatically saved path (#311).
    // Only a missing file should fall back. Keep reporting invalid or inaccessible paths.
    let saved_bindings = !paths.bindings.as_os_str().is_empty()
        && paths
            .bindings
            .try_exists()
            .context("Checking the key bindings file (Settings -> Keybinds)")?;
    if saved_bindings {
        config::validate_path("bindings", &paths.bindings)
            .context("Key bindings file (Settings -> Keybinds)")?;
    }
    let data = config::data_dir(&paths.data_dir)?;
    child.env("BEER_DATA_DIR", data);
    let dlss_dir = resolve_runtime_dir(root, &paths.game_dir, "dlss", "nvngx_dlss.dll")
        .unwrap_or_else(|| root.join("dlss"));
    let fsr_dir = resolve_runtime_dir(
        root,
        &paths.game_dir,
        "fsr",
        "amd_fidelityfx_loader_dx12.dll",
    )
    .unwrap_or_else(|| root.join("fsr"));
    let xess_dir = resolve_runtime_dir(root, &paths.game_dir, "xess", "libxess.dll")
        .or_else(|| resolve_runtime_dir(root, &paths.game_dir, "xess", "libxess_fg.dll"))
        .unwrap_or_else(|| root.join("xess"));
    let streamline_dir =
        resolve_runtime_dir(root, &paths.game_dir, "streamline", "sl.interposer.dll");
    child
        .env("BEER_DLSS_PATH", dlss_dir)
        .env("BEER_FSR_PATH", fsr_dir)
        .env("BEER_XESS_PATH", &xess_dir);
    if let Some(ref dir) = streamline_dir {
        child.env("BEER_STREAMLINE_DIR", dir);
    }
    let bindings_file = if saved_bindings {
        Some(paths.bindings.clone())
    } else {
        // A stale saved path falls back just like an unset one, to the same
        // file the Controls tab edits.
        crate::bindings::write_resolved(
            Path::new(""),
            &paths.game_dir,
            &paths.data_dir,
            root,
            None,
            |file| {
                if !file.is_file()
                    && let Err(err) = crate::bindings::create_defaults(file)
                {
                    // A simultaneous editor save may have made it first.
                    if !file.is_file() {
                        return Err(err);
                    }
                }
                Ok(file.to_owned())
            },
        )
        .ok()
    };
    if let Some(bindings) = bindings_file {
        child.env("BEER_MNK_BINDINGS", bindings);
    }
    child.env("BEER_OVERLAY_THEME", overlay_theme_env(&config.theme));
    if let Some(tables) = crate::texpack::found(config) {
        child.env("BEER_TEXPACK", tables);
    }

    let launch = &config.launch;
    let saved_settings = crate::settings::load(&paths.data_dir).unwrap_or_default();
    let xess_fg_mult = if saved_settings
        .get("frame_generator")
        .map(String::as_str)
        == Some("xess")
    {
        match saved_settings.get("frame_generation").map(String::as_str) {
            Some("2x") => Some("2"),
            Some("3x") => Some("3"),
            Some("4x") => Some("4"),
            _ => None,
        }
    } else {
        None
    };
    if let Some(mult) = xess_fg_mult {
        child.env("BEER_XESS_FG", mult);
    } else if let Some(mfg) = resolve_mfg_unlocker(root, &paths.game_dir, launch, streamline_dir.is_some())?
        .filter(|_| {
            !launch.mfg_unlocker.as_os_str().is_empty()
                || unlocker_needed(
                    crate::hardware::detect().gpu.as_deref(),
                    saved_settings.get("frame_generation").map(String::as_str),
                )
        })
    {
        child.env("BEER_MFG_UNLOCKER", mfg);
        mark_mfg_menu_seen(root);
    }
    if launch.resolution != DEFAULT {
        let resolution = SETTINGS.iter().find(|def| def.key == "resolution").unwrap();
        child.env(resolution.env.unwrap(), &launch.resolution);
    }
    if launch.dlss_preset != DEFAULT {
        child.env("BEER_DLSS_PRESET", &launch.dlss_preset);
    }
    if !matches!(launch.preload_threads.as_str(), "" | "auto") {
        child.env("BEER_PRELOAD_THREADS", &launch.preload_threads);
    }
    for (key, value) in input_env(&launch.input) {
        child.env(key, value);
    }
    // TrueKeys in the game folder (the option on, or installed by hand):
    // Beer's own keyboard mode, raw mouse thread and prompts give way.
    for (key, value) in crate::truekeys::play_env(&paths.game_dir, launch.true_keys, |key| std::env::var(key).ok())? {
        child.env(key, value);
    }
    // The trainer menu, Play only: the mod loader reads `<data>\trainer`.
    if kind == Kind::Play {
        let source = crate::trainer::source(&paths.beer_exe).or_else(|| Some(root.join(crate::trainer::DIR)));
        for (key, value) in crate::trainer::play_env(launch.trainer, &paths.data_dir, source.as_deref())? {
            child.env(key, value);
        }
    }
    if launch.dlss_int8 != "off" {
        let dir = resolve_runtime_dir(root, &paths.game_dir, "dlss-int8", "dlssg_sm86.dll")
            .unwrap_or_else(|| root.join("dlss-int8"));
        child
            .env("BEER_DLSS_INT8", &launch.dlss_int8)
            .env("BEER_DLSS_INT8_DIR", dir);
    }
    let owned = [
        (launch.ultimate_edition, "9PN4LLBR8RCH"),
        (launch.bonus_pack, "9PLVSSH8849X"),
    ]
    .into_iter()
    .filter_map(|(owned, id)| owned.then_some(id))
    .collect::<Vec<_>>();
    if !owned.is_empty() {
        child.env("BEER_OWNED", owned.join(","));
    }

    child
        .env("BEER_RT", "hardware")
        .env(
            "BEER_SUBRENDER_WORKERS",
            launch.subrender_workers.to_string(),
        )
        .env(
            "BEER_LAZY_PIPELINES",
            if launch.lazy_pipelines { "1" } else { "0" },
        )
        .env(
            "BEER_PERF_OVERLAY",
            if launch.perf_overlay { "1" } else { "0" },
        )
        .env("BEER_ULTRAWIDE", if launch.ultrawide { "1" } else { "0" });
    if launch.hide_pipeline_banner {
        child.env("BEER_HIDE_PIPELINE_BANNER", "1");
    }
    if !launch.game_language.is_empty() && launch.game_language != "auto" {
        child.env("BEER_GAME_LANGUAGE", &launch.game_language);
    }
    if !launch.display.is_empty() {
        child.env("BEER_DISPLAY", &launch.display);
    }
    if !launch.allow_tearing {
        child.env("BEER_NO_TEARING", "1");
    }
    if launch.vsync {
        child.env("BEER_VSYNC", "1");
    }
    if !launch.async_compute {
        child.env("BEER_ASYNC_COMPUTE", "0");
    }
    child.env("BEER_WEATHER", weather_env(&launch.weather));
    if launch.weather == "varied" {
        child.env("BEER_WEATHER_VARIANCE", &launch.weather_variance);
    }
    child.env("BEER_PERF_CORNER", &launch.perf_corner);
    // Left unset at the default (the FPS cap), so the game runs as it always did.
    if launch.frame_pacing != "cap" {
        child.env("BEER_FRAME_PACING", &launch.frame_pacing);
    }
    // Always passed: the game's own default is `auto`, so `off` must be said.
    child.env("BEER_FRAME_CAP_SHOWN", &launch.frame_cap_shown);
    // DualSense: left unset when on, so they turn on only while a PlayStation
    // pad is connected (`1` would force the PS5 rumble curve on Xbox pads too).
    if !launch.ds_triggers {
        child.env("BEER_DS_TRIGGERS", "0");
    }
    if !launch.ds_haptics {
        child.env("BEER_DS_HAPTICS", "0");
    }
    if matches!(launch.ds_trigger_strength.as_str(), "strong" | "medium" | "weak" | "off") {
        child.env("BEER_DS_TRIGGER_STRENGTH", &launch.ds_trigger_strength);
    }
    if launch.ds_lightbar != "dynamic" && !launch.ds_lightbar.is_empty() {
        child.env("BEER_DS_LIGHTBAR", &launch.ds_lightbar);
    }
    if let Some(bias) = launch.mip_bias {
        child.env("BEER_MIP_BIAS", bias.to_string());
    }
    if let Some(mb) = launch.kept_mips_mb {
        child.env("BEER_KEPT_MIPS_MB", mb.to_string());
    }
    if let Some(cap) = launch.dstorage_cache_gb {
        child.env("BEER_DSTORAGE_CACHE_GB", cap.to_string());
    }
    // Always passed: the game follows the console by default, so off must be
    // said for the title's own ray-tracing and shadow values to run.
    child.env("BEER_CONSOLE_RT_DEFAULTS", if launch.console_rt_defaults { "1" } else { "0" });
    // Console parity: set last, over the choices above.
    if launch.console_parity {
        for (key, value) in console_parity_env(std::env::var_os(SHADER_OPT_ENV).is_some()) {
            child.env(key, value);
        }
    }

    child
        .arg("run")
        .arg(paths.game_dir.join(GAME_EXE))
        .arg("--execute")
        .args(["--console", &launch.console]);
    for (flag, value) in [
        // A budget chosen wins; else the test size's (`BEER_TEST_VRAM_GB`), as a real card
        // of that size would get them.
        ("--stream-budget", launch.stream_budget.or_else(crate::hardware::test_stream_budget_mb)),
        ("--card-budget", launch.card_budget.or_else(crate::hardware::test_card_budget_mb)),
    ] {
        if let Some(value) = value {
            child.arg(flag).arg(value.to_string());
        }
    }
    child.arg("--");
    if launch.skip_intro {
        child.arg("-skipToIIS");
    }
    Ok(child)
}

fn progress(text: &str) -> Option<(u64, u64)> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("PROGRESS ") {
        let (done, total) = rest.split_whitespace().next()?.split_once('/')?;
        let (done, total): (u64, u64) = (done.parse().ok()?, total.parse().ok()?);
        return (total > 0).then_some((done.min(total), total));
    }
    if let Some(rest) = text.strip_prefix("programs ") {
        let (done, total) = rest.trim().split_once(" translated of ")?;
        let (done, total): (u64, u64) = (
            done.parse().ok()?,
            total.split_whitespace().next()?.parse().ok()?,
        );
        return (total > 0).then_some((done.min(total), total));
    }
    None
}

fn read_lines(stream: impl Read, source: &'static str, output: mpsc::Sender<Line>) {
    let mut reader = BufReader::new(stream);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&bytes)
                    .trim_end_matches(['\n', '\r'])
                    .to_owned();
                if output.send(Line { source, text }).is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = output.send(Line {
                    source,
                    text: format!("Reading process output: {error}"),
                });
                break;
            }
        }
    }
}

struct RunReport {
    exit: ExitStatus,
    pid: u32,
    started: u64,
    unknown_prepare: bool,
    compatibility_mode: bool,
    /// The most recent Rust panic. Earlier panics may have been caught.
    panic: Option<String>,
    /// The latest runtime fault header and any following title output.
    fault: Vec<String>,
    /// The archive of the last storage read that found broken data
    /// ([`damaged_archive`]).
    damaged: Option<String>,
}

struct Output {
    app: AppHandle,
    log: File,
    status: Status,
    /// How beer.exe is run on Linux: through `linux/run.sh` with this runner.
    #[cfg(target_os = "linux")]
    linux: crate::config::LinuxRunner,
}

impl Output {
    fn message(&mut self, message: impl Into<String>) {
        self.status.message = message.into();
        let _ = self.app.emit("process-status", &self.status);
    }

    fn lines(&mut self, lines: &[Line]) {
        for line in lines {
            let _ = writeln!(self.log, "[{}] {}", line.source, line.text);
        }
        let _ = self.app.emit("process-log", lines);
    }

    fn note(&mut self, text: impl Into<String>) {
        self.lines(&[Line {
            source: "launcher",
            text: text.into(),
        }]);
    }
}

/// launcher.log's size past which a run starts a new one.
const LOG_MOST: u64 = 8 << 20;

/// How long a game asked to close ([`ask_close`]) has to end itself before
/// it is ended.
#[cfg(windows)]
const CLOSE_WAIT: Duration = Duration::from_secs(30);

/// Asks the game's windows (`pid`'s visible top-level ones) to close as
/// Alt+F4 does, by the system close: the game then ends itself, its saves
/// and caches written. A bare `WM_CLOSE` is not enough for it. Whether a
/// window was asked.
#[cfg(windows)]
fn ask_close(pid: u32) -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SC_CLOSE,
        WM_SYSCOMMAND,
    };
    struct Ask {
        pid: u32,
        asked: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: `lparam` is the `Ask` below, alive for the enumeration.
        let ask = unsafe { &mut *(lparam.0 as *mut Ask) };
        let mut pid = 0;
        // SAFETY: plain window queries and a posted message.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
            if pid == ask.pid
                && IsWindowVisible(hwnd).as_bool()
                && GetWindow(hwnd, GW_OWNER).is_err()
                && PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)).is_ok()
            {
                ask.asked = true;
            }
        }
        true.into()
    }
    let mut ask = Ask { pid, asked: false };
    // SAFETY: the callback reads `ask` only while this call runs.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut ask as isize)) };
    ask.asked
}

impl Runner {
    pub fn busy(&self) -> bool {
        self.active.lock().unwrap().kind.is_some()
    }

    /// Whether Play runs (the game, not a preparation).
    pub fn playing(&self) -> bool {
        self.active.lock().unwrap().kind == Some(Kind::Play)
    }

    /// Stops what runs. The game is asked to close as Alt+F4 does, and ended
    /// if it has not after [`CLOSE_WAIT`] (or at a second Stop); before its
    /// window is there, and any other operation, ends at once.
    pub fn stop(&self) -> Result<()> {
        let mut active = self.active.lock().unwrap();
        if active.kind.is_some() {
            let again = std::mem::replace(&mut active.cancelled, true);
            let play = active.kind == Some(Kind::Play);
            if let Some(child) = active.child.as_mut()
                && child.try_wait()?.is_none()
            {
                #[cfg(windows)]
                if play && !again && ask_close(child.id()) {
                    let (pid, runner) = (child.id(), self.clone());
                    drop(active);
                    thread::spawn(move || runner.end_if_left(pid));
                    return Ok(());
                }
                #[cfg(not(windows))]
                let _ = (play, again);
                // On Linux the child is the runner: end its whole group
                // (Wine and beer.exe) first.
                #[cfg(target_os = "linux")]
                crate::linux::stop_group(child.id());
                child.kill().context("Stopping beer.exe")?;
            }
        }
        Ok(())
    }

    /// Ends game `pid` if it is still running [`CLOSE_WAIT`] after it was
    /// asked to close.
    #[cfg(windows)]
    fn end_if_left(&self, pid: u32) {
        let until = Instant::now() + CLOSE_WAIT;
        loop {
            thread::sleep(Duration::from_millis(250));
            let mut active = self.active.lock().unwrap();
            let Some(child) = active.child.as_mut().filter(|c| c.id() == pid) else { return };
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            if Instant::now() >= until {
                let _ = child.kill();
                return;
            }
        }
    }

    pub fn start(
        &self,
        app: AppHandle,
        base: &Path,
        config: Config,
        kind: Kind,
        changes: Values,
    ) -> Result<()> {
        let mut active = self.active.lock().unwrap();
        ensure!(active.kind.is_none(), "An operation is already running");
        #[cfg(target_os = "linux")]
        ensure!(kind != Kind::Profile, "The NVIDIA driver profile is set on Windows only");
        config.validate()?;
        let root = runtime_dir(&config.paths.beer_exe)?;
        let mut first = prepare_command(&config, &root, kind)?;
        if kind == Kind::Play {
            settings::save(&config.paths.data_dir, &changes)?;
        }
        let logs = base.join("logs");
        fs::create_dir_all(&logs)?;
        if kind == Kind::Play && config.launch.record_metrics {
            first.env("BEER_METRICS", metrics_file(&logs, SystemTime::now()));
        }
        let log_path = logs.join("launcher.log");
        // Kept short: past LOG_MOST the old lines go to launcher.old.log
        // (replacing the one before).
        if fs::metadata(&log_path).is_ok_and(|m| m.len() > LOG_MOST) {
            let _ = fs::rename(&log_path, logs.join("launcher.old.log"));
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let mut output = Output {
            app,
            log,
            status: Status {
                kind,
                active: true,
                message: String::new(),
                done: None,
                total: None,
                failed: false,
            },
            #[cfg(target_os = "linux")]
            linux: config.linux.clone(),
        };
        *active = Active {
            kind: Some(kind),
            child: None,
            cancelled: false,
        };
        drop(active);
        let runner = self.clone();
        output.message(format!("Starting {}", kind.label()));
        thread::spawn(move || {
            output.note(format!(
                "{} • {}",
                kind.label(),
                config.paths.beer_exe.display()
            ));
            let result = runner.run(first, &config, &root, &mut output);
            if kind == Kind::Play && config.launch.auto_minimize {
                if let Some(window) = output.app.get_webview_window("main") {
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            }
            let mut active = runner.active.lock().unwrap();
            output.status.active = false;
            let message = if active.cancelled {
                if kind == Kind::Play {
                    "Game stopped".into()
                } else {
                    "Operation canceled".into()
                }
            } else {
                match result {
                    Ok(report) if report.exit.success() && report.compatibility_mode => {
                        "Shader translation finished in compatibility mode".into()
                    }
                    Ok(report) if report.exit.success() => format!("{} finished", kind.label()),
                    Ok(report) if kind == Kind::Profile && report.exit.code() == Some(3) => {
                        "NVIDIA shader profile needs no changes".into()
                    }
                    Ok(report) => {
                        output.status.failed = true;
                        if kind == Kind::Profile && report.exit.code() == Some(2) {
                            "NVIDIA shader profile requires administrator rights".into()
                        } else {
                            diagnose_exit(kind, &report, &root, &config.paths.data_dir)
                        }
                    }
                    Err(error) => {
                        output.status.failed = true;
                        format!("{error:#}")
                    }
                }
            };
            output.note(&message);
            output.message(message);
            *active = Active::default();
        });
        Ok(())
    }

    fn run(
        &self,
        mut first: Command,
        config: &Config,
        root: &Path,
        output: &mut Output,
    ) -> Result<RunReport> {
        let kind = output.status.kind;
        match kind {
            Kind::Play => {
                let bindings = &config.paths.bindings;
                if !bindings.as_os_str().is_empty() && !bindings.exists() {
                    output.note(format!(
                        "Saved key bindings file {} is missing. Using default bindings location.",
                        bindings.display()
                    ));
                }
                warn_foreign_shaders(config, root, output);
                ensure_nvprofile(&config.paths.beer_exe, root, output);
            }
            Kind::Shaders => {
                warn_foreign_shaders(config, root, output);
                first
                    .arg("prepare-shaders")
                    .arg(&config.paths.game_dir)
                    .arg("--pipelines");
            }
            Kind::Profile => {
                first.arg("nvprofile");
            }
        };
        let report = self.execute(first, output, kind == Kind::Play && config.launch.auto_minimize)?;
        if kind == Kind::Profile
            && report.exit.code() == Some(2)
            && !self.active.lock().unwrap().cancelled
        {
            output.message("Applying NVIDIA shader profile (UAC prompt)…");
            if run_nvprofile_elevated(&config.paths.beer_exe, root) {
                let mut recheck = prepare_command(config, root, kind)?;
                recheck.arg("nvprofile");
                return self.execute(recheck, output, false);
            }
        }
        if kind == Kind::Shaders
            && !report.exit.success()
            && report.unknown_prepare
            && !self.active.lock().unwrap().cancelled
        {
            output.status.done = None;
            output.status.total = None;
            output.message("Translating shaders in compatibility mode");
            output.note("This Beer build uses translate --pipelines. Compatibility mode reports shader and pipeline results, and may leave the gameplay cache unchanged.");
            let mut fallback = prepare_command(config, root, kind)?;
            fallback
                .arg("translate")
                .arg(&config.paths.game_dir)
                .arg("--pipelines");
            let mut report = self.execute(fallback, output, false)?;
            report.compatibility_mode = true;
            return Ok(report);
        }
        Ok(report)
    }

    #[cfg_attr(target_os = "linux", allow(unused_mut))]
    fn execute(&self, mut command: Command, output: &mut Output, minimize_window: bool) -> Result<RunReport> {
        #[cfg(target_os = "linux")]
        let mut command = crate::linux::wrap(&command, &output.linux)?;
        let mut active = self.active.lock().unwrap();
        ensure!(!active.cancelled, "Operation canceled");
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut child = command.spawn().context("Starting beer.exe")?;
        let pid = child.id();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        active.child = Some(child);
        drop(active);

        if output.status.kind == Kind::Play {
            output.message("Game running");
            if minimize_window {
                if let Some(window) = output.app.get_webview_window("main") {
                    let _ = window.minimize();
                }
            }
        } else if output.status.kind == Kind::Profile {
            output.message("Applying NVIDIA shader profile");
        } else if !output.status.message.starts_with("Translating") {
            output.message("Preparing shaders");
        }
        let (send, receive) = mpsc::channel();
        let error_send = send.clone();
        thread::spawn(move || read_lines(stdout, "stdout", send));
        thread::spawn(move || read_lines(stderr, "stderr", error_send));
        let mut unknown_prepare = false;
        let mut panic: Option<String> = None;
        let mut fault: Vec<String> = Vec::new();
        let mut damaged: Option<String> = None;
        let mut exit = None;
        let mut disconnected = false;
        let mut exited_at = None;
        while exit.is_none() || !disconnected {
            let mut lines = Vec::new();
            match receive.recv_timeout(Duration::from_millis(60)) {
                Ok(line) => lines.push(line),
                Err(mpsc::RecvTimeoutError::Disconnected) => disconnected = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            for _ in 0..255 {
                match receive.try_recv() {
                    Ok(line) => lines.push(line),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            let mut update = None;
            for line in &lines {
                let lower = line.text.to_ascii_lowercase();
                if let Some(at) = lower.find("panicked at ") {
                    panic = Some(line.text[at..].trim().to_owned());
                }
                if let Some(name) = damaged_archive(&line.text) {
                    damaged = Some(name);
                }
                let trimmed = lower.trim_start();
                if let Some(header) = fault_header(output.status.kind, line, &lower) {
                    fault.clear();
                    fault.push(header);
                } else if !fault.is_empty() && fault.len() < 9 && trimmed.starts_with("title said:") {
                    fault.push(line.text.trim().to_owned());
                }
                unknown_prepare |= lower.contains("prepare-shaders")
                    && (lower.contains("unrecognized subcommand")
                        || lower.contains("unknown command")
                        || lower.contains("unexpected argument")
                        || lower.contains("unknown subcommand"));
                if output.status.kind == Kind::Shaders {
                    if let Some((done, total)) = progress(&line.text) {
                        output.status.done = Some(done);
                        output.status.total = Some(total);
                        update = Some(line.text.clone());
                    } else if lower.starts_with("containers ") || lower.starts_with("programs ") {
                        update = Some(line.text.clone());
                    }
                }
            }
            if !lines.is_empty() {
                output.lines(&lines);
            }
            if let Some(message) = update {
                output.message(message);
            }
            if exit.is_none() {
                exit = self
                    .active
                    .lock()
                    .unwrap()
                    .child
                    .as_mut()
                    .unwrap()
                    .try_wait()?;
                if exit.is_some() {
                    exited_at = Some(Instant::now());
                }
            }
            if exited_at.is_some_and(|time| time.elapsed() > Duration::from_secs(1)) {
                break;
            }
            if disconnected && exit.is_none() {
                thread::sleep(Duration::from_millis(60));
            }
        }
        self.active.lock().unwrap().child = None;
        Ok(RunReport {
            exit: exit.unwrap(),
            pid,
            started,
            unknown_prepare,
            compatibility_mode: false,
            panic,
            fault,
            damaged,
        })
    }
}

/// The archive named by Beer's line for a storage read that found broken
/// data: `dstorage: request failed: zlib (...) ... archive="levels.rpf"`. The
/// same bytes on every read mean the file itself is damaged; the game stops
/// on an assertion when it needs them.
fn damaged_archive(text: &str) -> Option<String> {
    let at = text.find("dstorage: request failed: zlib (")?;
    let rest = &text[at..];
    let start = rest.find("archive=\"")? + "archive=\"".len();
    let name = &rest[start..start + rest[start..].find('"')?];
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ');
    (!name.is_empty() && name.len() <= 64 && name.chars().all(plain) && name.to_ascii_lowercase().ends_with(".rpf"))
        .then(|| name.to_owned())
}

/// The header of a runtime fault in a line of the child's output, as it is
/// kept for the diagnosis, or `None` when the line starts no fault. `lower`
/// is the line in lower case.
fn fault_header(kind: Kind, line: &Line, lower: &str) -> Option<String> {
    let trimmed = lower.trim();
    let import_trap = kind == Kind::Play && line.source == "stderr" && trapped_import(line.text.trim()).is_some();
    // The crash report goes to stderr only; a stdout line never replaces it.
    let gpu_failure = line.source == "stderr" && trimmed.starts_with("beer: host gpu failure:");
    if import_trap || gpu_failure {
        // Kept whole, the same as the crash log's record.
        return Some(line.text.trim().to_owned());
    }
    (trimmed.starts_with("beer: unhandled exception ")
        || trimmed.starts_with("beer: windows commit limit reached")
        || trimmed.starts_with("llvm error: out of memory"))
    .then(|| line.text.trim().trim_start_matches("beer: ").to_owned())
}

/// `dll!function` from the loader's report of a trapped import
/// (`beer: unimplemented import X!Y called`), or `None` for any other line.
fn trapped_import(line: &str) -> Option<&str> {
    let import = line
        .strip_prefix("beer: unimplemented import ")?
        .strip_suffix(" called")?;
    let (dll, symbol) = import.split_once('!')?;
    (!dll.is_empty()
        && !symbol.is_empty()
        && import.len() <= 240
        && import.bytes().all(|b| b.is_ascii_graphic())
        && !symbol.contains('!'))
    .then_some(import)
}

/// The crash log writes one header followed only by the title's output. Never
/// pick a quoted header or one before another fault in the same record.
fn loader_failure_header(tail: &str) -> Option<&str> {
    let mut lines = tail.lines();
    let header = lines.next()?.trim();
    lines
        .all(|line| line.trim_start().starts_with("title said:"))
        .then_some(header)
}

/// The device's own removal reason in a host GPU failure header, when it is a
/// hang or a reset. The engine adds `GetDeviceRemovedReason` after what
/// failed and before the debug layer's message; only that code is kept.
fn removal_reason(header: &str) -> Option<&'static str> {
    let failure = header.strip_prefix("beer: host GPU failure: ")?;
    let mut fields = failure.split("; ").skip(1).take_while(|field| {
        !field.starts_with("debug layer:") && !field.starts_with("no debug layer messages")
    });
    let reason = fields.find_map(|field| field.strip_prefix("device removed: "))?;
    // Exactly one complete code in the last field, even in another language.
    if fields.next().is_some() {
        return None;
    }
    let (description, code) = reason.rsplit_once(" (0x")?;
    if description.trim().is_empty() || description.contains("0x") || description.contains("0X") {
        return None;
    }
    match code {
        "887A0006)" => Some("DXGI_ERROR_DEVICE_HUNG (0x887A0006)"),
        "887A0007)" => Some("DXGI_ERROR_DEVICE_RESET (0x887A0007)"),
        _ => None,
    }
}

/// The loader appends one timestamped record per panic or fault. A stack alone
/// can exceed 24 lines, and the previous run can be just seconds old.
fn latest_crash_record(text: &str, pid: u32, started: u64) -> Option<&str> {
    // The title's output may itself quote a timestamp. Only a whole header at
    // the start of a line ends the record before it.
    let mut end = text.len();
    text.rmatch_indices("unix time ").find_map(|(start, marker)| {
        if start != 0 && !text[..start].ends_with('\n') {
            return None;
        }
        let (header, body) = text[start + marker.len()..end].split_once('\n')?;
        let (time, process) = header.trim_end().split_once(", process ")?;
        let process = process.parse::<u32>().ok()?;
        let time = time.parse::<u64>().ok()?;
        end = start;
        (process == pid && time >= started).then_some(body.trim())
    })
}

fn diagnose_exit(kind: Kind, report: &RunReport, root: &Path, data_dir: &Path) -> String {
    if kind == Kind::Play
        && report.exit.code().map(|raw| raw as u32) == Some(0x8000_0003)
        && let Some(name) = &report.damaged
    {
        return damaged_message(name);
    }
    // Prefer the child's own output. It survives a fault before the file was flushed.
    if !report.fault.is_empty() {
        return diagnose_run(kind, report.exit.code(), report.panic.as_deref(), &report.fault.join("\n"));
    }
    let tail = [data_dir, root]
        .into_iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            let mut file = File::open(dir.join("7952987A").join("crashes.log")).ok()?;
            let start = file.metadata().ok()?.len().saturating_sub(64 * 1024);
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).ok()?;
            latest_crash_record(&String::from_utf8_lossy(&bytes), report.pid, report.started)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    diagnose_run(kind, report.exit.code(), report.panic.as_deref(), &tail)
}

/// The stop message when a storage read found broken data in `name`.
fn damaged_message(name: &str) -> String {
    format!(
        "Game Assertion (0x80000003): {name} in your game folder is damaged (Beer read broken data from it just before the stop). Re-copy that file from your game source."
    )
}

/// Beer stopped on an internal error of its own (a Rust panic). Those also
/// end with 0xC0000409 (a panic on a thread that cannot unwind) or exit code
/// 101, which must not be reported as a VRAM, pagefile or GPU problem.
fn diagnose_panic(kind: Kind, code: Option<i32>, panic: &str) -> String {
    let code = code.map(|raw| format!(" ({:#010x})", raw as u32)).unwrap_or_default();
    let mut at: String = panic.chars().take(160).collect();
    if at.len() < panic.len() {
        at.push('…');
    }
    format!(
        "{} stopped on an internal Beer error{code}: {at}. Update Beer to the latest version; if it still happens, report it on GitHub with your logs (Console → Open Logs Folder).",
        kind.label()
    )
}

/// Match only the last unhandled exception header, never a caller or a
/// first-chance exception. The loader prints optional details after the site.
fn fault_site(lower: &str, code: u32) -> Option<(&str, u64)> {
    let header = lower.lines().rev().find_map(|line| {
        let line = line.trim();
        line.strip_prefix("beer: ")
            .unwrap_or(line)
            .strip_prefix("unhandled exception ")
    })?;
    let (reported, location) = header.split_once(" at ")?;
    if u32::from_str_radix(reported.strip_prefix("0x")?, 16).ok()? != code {
        return None;
    }
    let token = location.split_whitespace().next()?;
    let (module, offset) = token.rsplit_once("+0x")?;
    if token.len() > 120 || module.is_empty() || !offset.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((module, u64::from_str_radix(offset, 16).ok()?))
}

fn diagnose_run(kind: Kind, code: Option<i32>, panic: Option<&str>, crash_tail: &str) -> String {
    let Some(raw) = code else {
        return format!("{} ended unexpectedly", kind.label());
    };
    let hex = raw as u32;
    let lower = crash_tail.to_ascii_lowercase();
    if kind == Kind::Play
        && hex == 0xC000_0409
        && let Some(import) = loader_failure_header(crash_tail).and_then(trapped_import)
    {
        return format!(
            "Play stopped: the game called {import}, which Beer does not provide yet (0xC0000409). Update Beer; if it still happens, report it on GitHub with your logs (Console → Open Logs Folder)."
        );
    }
    // The engine ends with DEVICE_REMOVED even when the device gave a more
    // specific reason for the failure.
    if kind == Kind::Play
        && hex == 0x887A_0005
        && let Some(reason) = loader_failure_header(crash_tail).and_then(removal_reason)
    {
        return format!("GPU failure (0x887A0005). {reason}.");
    }
    if matches!(hex, 0x887A_0005..=0x887A_0007) {
        return format!("GPU failure (0x{hex:08X}). Check the driver and see launcher.log for details.");
    }
    if lower.contains("os error 1455")
        || lower.contains("paging file is too small")
        || lower.contains("windows commit limit reached")
    {
        return "Windows ran out of virtual memory / pagefile (os error 1455): Your Windows commit limit was exhausted. Set Windows pagefile to System Managed in PC Setup (with 20+ GB free on your Windows drive), close heavy background apps, and restart Windows.".into();
    }
    if lower.contains("llvm error: out of memory") {
        return format!("{} stopped because LLVM ran out of memory (0x{hex:08X}). Close heavy apps and check the Windows pagefile.", kind.label());
    }
    // Mip and audio workers can recover from panics. A subsequent fault,
    // GPU failure or unrelated exit code takes precedence over that panic.
    if matches!(hex, 101 | 0xC000_0409) && !lower.contains("unhandled exception ") {
        if lower.contains("host gpu failure")
            || lower.contains("device removed")
            || ["0x887a0005", "0x887a0006", "0x887a0007"]
                .iter()
                .any(|code| lower.contains(code))
        {
            return format!("{} stopped after a reported GPU failure (exit 0x{hex:08X}). Check launcher.log for the device error.", kind.label());
        }
        if let Some(panic) = panic {
            return diagnose_panic(kind, code, panic);
        }
    }
    let site = fault_site(&lower, hex);
    let module = site.map_or("", |(name, _)| name);
    let game_offset = site.and_then(|(name, offset)| {
        (name.starts_with("beer-image-") && name.ends_with(".dll")).then_some(offset)
    });
    match hex {
        0xC000_001D => {
            let location = site
                .map(|(name, offset)| format!(" at {name}+0x{offset:x}"))
                .unwrap_or_default();
            format!(
                "{} stopped on an illegal instruction (0xC000001D){location}. Include your CPU model and launcher.log in the report (Console → Open Logs Folder).",
                kind.label()
            )
        }
        0xC000_0005 if kind == Kind::Shaders => {
            "Shader preparation crashed (0xC0000005). Click Prepare Shaders again: finished shaders are kept, so it continues where it stopped. If it keeps crashing, update your GPU driver, set your Windows pagefile to System Managed, and close other heavy apps.".into()
        }
        0xC000_0005 => {
            if matches!(game_offset, Some(0x2215c35 | 0x23cf683)) {
                "30-Second Hang Watchdog (0xC0000005): A game frame or shader/pipeline compile stalled for over 30s. Click Play again — compiled shaders are already saved. If it happens mid-game, close heavy background apps and check crashes.log.".into()
            } else if module == "amdxc64.dll" {
                "Crash (0xC0000005 in AMD shader compiler): Update your AMD Radeon driver, delete the cache folder, and try Series S.".into()
            } else if matches!(module, "nvwgf2umx.dll" | "sl.interposer.dll") || module.contains("mfgunlocker") {
                "Crash (0xC0000005 in NVIDIA / Frame Gen driver): Try turning off the frame generation unlock or Frame Generation, and update your NVIDIA driver.".into()
            } else if game_offset.is_some() {
                "Crash (0xC0000005 inside game code): Check that your Windows pagefile is System Managed (at least 2x RAM) and verify your game .rpf files are not corrupted.".into()
            } else {
                "Crash (0xC0000005 access violation): Try turning off the frame generation unlock in Graphics, ensure Windows pagefile is System Managed, and check crashes.log in Open Logs Folder.".into()
            }
        }
        0xC000_0409 => {
            format!("{} stopped unexpectedly (0xC0000409). This code alone does not identify the cause. Check launcher.log for the last error (Console → Open Logs Folder).", kind.label())
        }
        0x8000_0003 => {
            if game_offset == Some(0x3e42541) {
                "Game Assertion (0x80000003): Missing data\\ttdb\\graphics\\ttdb_graphics.ttpf in your game folder. Re-verify your game dump.".into()
            } else if matches!(game_offset, Some(0x2237178 | 0x2237320)) {
                "Game Assertion (0x80000003): Missing or corrupted appdata0.rpf. Ensure game_scarlett_master.exe is in the same folder as your .rpf files.".into()
            } else if game_offset == Some(0x2219650) {
                "Game assertion at +0x2219650 (0x80000003). If you use Native/DLAA on Series S, try Quality or Performance. Otherwise check crashes.log for details.".into()
            } else if matches!(game_offset, Some(0x1ce6e13 | 0x29defb1)) {
                "Game Assertion (0x80000003): Corrupted or truncated .rpf archive in your game folder. Re-copy your game files.".into()
            } else if matches!(game_offset, Some(0x2215c35 | 0x23cf683)) {
                "30-Second Hang Watchdog (0x80000003): First-time shader/pipeline compile took over 30s. Simply click Play again — compiled shaders are already saved!".into()
            } else {
                "Game Assertion / Breakpoint (0x80000003): Check data\\7952987A\\crashes.log for the +0x offset, or verify your game files.".into()
            }
        }
        0xE06D_7363 => diagnose_cpp_exception(kind, crash_tail),
        78 => {
            "Unsupported GPU (exit 78): Your GPU does not support DirectX 12 Hardware Ray Tracing (DXR), which the game requires (RTX 20-series / RX 6000-series or newer).".into()
        }
        _ => format!("{} ended with exit code {raw} ({hex:#010x})", kind.label()),
    }
}

/// An unhandled C++ exception (0xE06D7363): thrown by the game or by a graphics
/// component (driver, Streamline, frame generation). Beer's crash line names
/// what was thrown; it is shown, with a hint for the causes it points to.
fn diagnose_cpp_exception(kind: Kind, crash_tail: &str) -> String {
    let lower = crash_tail.to_ascii_lowercase();
    let thrown = crash_tail
        .lines()
        .find(|l| l.contains("0xe06d7363") || l.contains("0xE06D7363"))
        .and_then(|l| l.split_once("(C++ "))
        .map(|(_, rest)| rest.trim_end_matches(')').trim_end_matches(" thrown").to_owned());
    let said = crash_tail
        .lines()
        .filter_map(|l| l.trim().strip_prefix("title said:"))
        .map(str::trim)
        .find(|l| !l.is_empty());
    let mut message = format!(
        "{} stopped on an error the game or a graphics component did not handle (0xE06D7363)",
        kind.label()
    );
    if let Some(said) = said {
        let said: String = said.chars().take(140).collect();
        message.push_str(&format!(": the game said \"{said}\""));
    } else if let Some(thrown) = thrown {
        message.push_str(&format!(" ({thrown})"));
    }
    message.push_str(". ");
    let hint = if lower.contains("887a0005") || lower.contains("887a0006") || lower.contains("887a0007") {
        "The GPU driver reset: run Apply NVIDIA Profile in Settings -> Advanced, use Series S on 8 GB cards, and close browsers and overlays."
    } else if lower.contains("d3d12 xdxr error") || lower.contains("887e0003") {
        "D3D12 / Agility SDK initialization failed: open Runtimes -> verify Direct3D 12 Agility SDK, set beer.exe to High Performance NVIDIA GPU in Windows Graphics Settings, and close overlays (RivaTuner/MSI Afterburner)."
    } else if lower.contains("8007000e") || lower.contains("bad_alloc") || lower.contains("out of memory") {
        "Windows ran out of memory: set your pagefile to System Managed and close other heavy apps."
    } else if lower.contains("sl.") || lower.contains("mfgunlocker") || lower.contains("nvngx") {
        "It came from DLSS / Frame Generation: turn off the frame generation unlock or Frame Generation and update your NVIDIA driver."
    } else {
        "Update your GPU driver, try with Frame Generation and the frame generation unlock off, and click Play again. If it keeps happening, report it on GitHub with your logs (Console -> Open Logs Folder)."
    };
    message.push_str(hint);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_archive_is_named_from_the_storage_line() {
        let line = "[stderr] 2026-12-15T00:36:10.327091Z  WARN beer_hle::modules::dstorage: dstorage: request failed: zlib (archive record was all zeros on both reads) options=0x1 archive=\"levels.rpf\" offset=68094230544 source_size=10077";
        assert_eq!(damaged_archive(line).as_deref(), Some("levels.rpf"));
        assert_eq!(damaged_archive("dstorage: request failed: zlib (x) archive=\"..\\evil.exe\""), None);
        assert_eq!(damaged_archive("dstorage: retried archive read with zlib-rs archive=\"levels.rpf\""), None);
        assert!(damaged_message("levels.rpf").starts_with("Game Assertion (0x80000003): levels.rpf in your game folder is damaged"));
    }

    #[test]
    fn console_parity_gives_each_setting_one_of_its_own_values() {
        let env = console_parity_env(false);
        let keys: Vec<&str> = env.iter().map(|(key, _)| *key).collect();
        for (n, key) in keys.iter().enumerate() {
            assert!(!keys[n + 1..].contains(key), "{key} given twice");
        }
        let mut settings = 0;
        for (key, value) in &env {
            let Some(def) = SETTINGS.iter().find(|def| def.env == Some(*key)) else { continue };
            settings += 1;
            assert!(
                def.choices.iter().any(|c| c.text.eq_ignore_ascii_case(value)),
                "{key}={value} is not one of {}'s values",
                def.key
            );
        }
        assert_eq!(settings, 15);
    }

    #[test]
    fn console_parity_keeps_the_users_own_shader_passes() {
        let shader_opt = |own| {
            console_parity_env(own).iter().find(|(key, _)| *key == SHADER_OPT_ENV).map(|(_, v)| *v)
        };
        assert_eq!(shader_opt(false), Some(PARITY_SHADER_OPT));
        assert_eq!(shader_opt(true), None);
        // The exact passes without the host multiply (256) and fast float math (512).
        assert_eq!(PARITY_SHADER_OPT.parse::<u32>().unwrap(), EXACT_SHADER_OPT.parse::<u32>().unwrap() & !(256 | 512));
    }

    #[test]
    fn breakpoint_hints_require_the_actual_game_fault_site() {
        let diagnose = |tail: &str| diagnose_run(Kind::Play, Some(0x8000_0003_u32 as i32), None, tail);
        let direct = "unhandled exception 0x80000003 at beer-image-test.dll+0x2219650";
        // #485: +0x2219650 was frame 1. The breakpoint was at +0x22106e0.
        let frame = "beer: unhandled exception 0x80000003 at beer-image-test.dll+0x22106e0\n\
                     #1  beer-image-test.dll+0x2219650\n#2  beer-image-test.dll+0x2237178";
        for tail in [
            frame.to_owned(),
            format!("{direct}\n{frame}"),
            format!("{direct}0"),
            direct.replace("beer-image-test", "other"),
            direct.replace("0x80000003", "0xc0000005"),
            direct.replace("unhandled exception", "first-chance exception"),
        ] {
            let message = diagnose(&tail);
            assert!(!message.contains("DLAA") && !message.contains("appdata0"), "{message}");
        }
        for header in [direct.to_owned(), format!("beer: {direct}")] {
            assert!(diagnose(&header).contains("If you use Native/DLAA"));
        }
    }

    #[test]
    fn crash_record_is_scoped_to_this_process_and_launch() {
        let log = format!(
            "unix time 17, process 42\nbeer: panic on thread \"worker\": os error 1455\n\
             unix time 19, process 42\nbeer: unhandled exception 0xc000001d at beer.exe+0x28589f\n{}\
             unix time 20, process 142\nbeer: host GPU failure: device removed\n",
            "  #1  other.dll+0x1\n".repeat(40)
        );
        let record = latest_crash_record(&log, 42, 18).unwrap();
        assert!(record.starts_with("beer: unhandled exception"));
        assert!(!record.contains("1455") && !record.contains("device removed"));
        assert_eq!(latest_crash_record(&log, 42, 20), None);
        assert_eq!(latest_crash_record(&log, 2, 18), None);
    }

    #[test]
    fn a_timestamp_quoted_in_title_output_does_not_split_a_record() {
        let log = "unix time 18, process 42\nbeer: unhandled exception 0xc0000005 at x.dll+0x10\n\
                   \x20 title said: unix time 19, process 42\n\x20 title said: next\n";
        let record = latest_crash_record(log, 42, 17).unwrap();
        assert!(record.starts_with("beer: unhandled exception 0xc0000005"), "{record}");
        assert!(record.ends_with("title said: next"), "{record}");
        // A stale record before it still ends at the newer header.
        let both = format!("unix time 10, process 42\nold\n{log}");
        assert_eq!(latest_crash_record(&both, 42, 17), Some(record));
        assert_eq!(latest_crash_record(&both, 42, 5).unwrap(), record);
    }

    fn fault_of(kind: Kind, lines: &[(&'static str, &str)]) -> Vec<String> {
        let mut fault = Vec::new();
        for (source, text) in lines {
            let line = Line { source: *source, text: (*text).to_owned() };
            let lower = line.text.to_ascii_lowercase();
            if let Some(header) = fault_header(kind, &line, &lower) {
                fault.clear();
                fault.push(header);
            } else if !fault.is_empty() && lower.trim_start().starts_with("title said:") {
                fault.push(line.text.trim().to_owned());
            }
        }
        fault
    }

    const IMPORT_TRAP: &str = "beer: unimplemented import libHttpClient.GDK.dll!HCInitialize called";
    const FAST_FAIL: Option<i32> = Some(0xC000_0409_u32 as i32);

    #[test]
    fn an_import_trap_names_the_missing_function() {
        let fault = fault_of(Kind::Play, &[("stderr", "panicked at mips.rs:42"), ("stderr", IMPORT_TRAP), ("stderr", "  title said: loading")]);
        let tail = fault.join("\n");
        let message = diagnose_run(Kind::Play, FAST_FAIL, Some("panicked at mips.rs:42"), &tail);
        assert!(message.contains("libHttpClient.GDK.dll!HCInitialize"), "{message}");
        assert!(!diagnose_run(Kind::Play, Some(101), None, &tail).contains("HCInitialize"));
        for kind in [Kind::Shaders, Kind::Profile] {
            assert!(fault_of(kind, &[("stderr", IMPORT_TRAP)]).is_empty());
            assert!(!diagnose_run(kind, FAST_FAIL, None, &tail).contains("HCInitialize"));
        }
        // A later fault wins.
        let later = "beer: unhandled exception 0xc0000409 at other.dll+0x1234";
        let fault = fault_of(Kind::Play, &[("stderr", IMPORT_TRAP), ("stderr", later)]);
        assert!(diagnose_run(Kind::Play, FAST_FAIL, None, &fault.join("\n")).contains("This code alone"));
        let mixed = format!("{IMPORT_TRAP}\n{later}");
        assert!(diagnose_run(Kind::Play, FAST_FAIL, None, &mixed).contains("This code alone"));
        // From the crash log as well, but only this child's latest record.
        let current = format!("unix time 19, process 42\n{IMPORT_TRAP}\n  title said: loading\n");
        let tail = latest_crash_record(&current, 42, 17).unwrap();
        assert!(diagnose_run(Kind::Play, FAST_FAIL, None, tail).contains("HCInitialize"));
        let stale = format!("unix time 16, process 42\n{IMPORT_TRAP}\nunix time 18, process 142\n{IMPORT_TRAP}\n");
        assert_eq!(latest_crash_record(&stale, 42, 17), None);
    }

    #[test]
    fn an_import_trap_ignores_stdout_and_quoted_or_malformed_lines() {
        assert!(fault_of(Kind::Play, &[("stdout", IMPORT_TRAP)]).is_empty());
        for text in [
            "WARN beer_loader::thunks: unimplemented import: called dll=x.dll symbol=f",
            "title said: beer: unimplemented import x.dll!f called",
            "unimplemented import x.dll!f called",
            "beer: unimplemented import x.dll! called",
            "beer: unimplemented import !f called",
            "beer: unimplemented import x.dll!f!g called",
            "beer: unimplemented import x.dll!f extra called",
        ] {
            assert!(fault_of(Kind::Play, &[("stderr", text)]).is_empty(), "{text}");
            assert!(diagnose_run(Kind::Play, FAST_FAIL, None, text).contains("This code alone"), "{text}");
        }
        let quoted = format!("beer: unhandled exception 0xc0000409 at other.dll+0x1234\n  title said: {IMPORT_TRAP}");
        assert!(diagnose_run(Kind::Play, FAST_FAIL, None, &quoted).contains("This code alone"));
    }

    const GPU_HUNG: &str = "beer: host GPU failure: host GPU device removed after a submission of 2 lists; \
        device removed: Fehler (0x887A0006); no debug layer messages (BEER_D3D12_DEBUG=1, \
        where the D3D12 has the layer)";
    const HUNG_NOTICE: &str = "GPU failure (0x887A0005). DXGI_ERROR_DEVICE_HUNG (0x887A0006).";
    const RESET_NOTICE: &str = "GPU failure (0x887A0005). DXGI_ERROR_DEVICE_RESET (0x887A0007).";

    #[test]
    fn a_device_removal_tells_a_hang_from_a_reset() {
        let code = Some(0x887A_0005_u32 as i32);
        let removed = |lines: &[&str]| {
            let lines: Vec<(&'static str, &str)> = lines.iter().map(|l| ("stderr", *l)).collect();
            diagnose_run(Kind::Play, code, None, &fault_of(Kind::Play, &lines).join("\n"))
        };
        let reset = GPU_HUNG.replace("887A0006", "887A0007");
        let generic = removed(&[]);
        assert!(generic.starts_with("GPU failure (0x887A0005). Check the driver"));
        assert_eq!(removed(&[GPU_HUNG]), HUNG_NOTICE);
        assert_eq!(removed(&[&reset]), RESET_NOTICE);
        let quoted = format!("  title said: {GPU_HUNG}");
        assert_eq!(removed(&[&reset, &quoted]), RESET_NOTICE);
        let header = reset.split_once("; no debug layer").unwrap().0;
        let debug = format!("{header}; debug layer: previous error (0x887A0006)");
        assert_eq!(removed(&[GPU_HUNG, &debug, &quoted]), RESET_NOTICE);
        assert_eq!(removed(&[header]), RESET_NOTICE);
        for invalid in [
            GPU_HUNG.replace("887A0006", "887A00060"),
            GPU_HUNG.replace("887A0006", "887A0005"),
            GPU_HUNG.replace("; device removed:", "; debug layer: noise; device removed:"),
            GPU_HUNG.replace("; device removed:", "; device removed: X (0x887A0007); device removed:"),
            GPU_HUNG.replace("Fehler", "X (0x887A0007)"),
            "beer: host GPU failure: device removed".into(),
        ] {
            assert_eq!(removed(&[GPU_HUNG, &invalid]), generic, "{invalid}");
        }
        // Only Play's own exit, and never a stdout line.
        assert_eq!(fault_of(Kind::Play, &[("stdout", GPU_HUNG)]), Vec::<String>::new());
        assert!(diagnose_run(Kind::Shaders, code, None, GPU_HUNG).starts_with("GPU failure (0x887A0005). Check"));
        let other = Some(0x887A_0006_u32 as i32);
        assert!(diagnose_run(Kind::Play, other, None, GPU_HUNG).starts_with("GPU failure (0x887A0006). Check"));
    }

    #[test]
    fn illegal_instruction_only_reports_a_matching_site() {
        let code = Some(0xC000_001D_u32 as i32);
        let tail = "beer: unhandled exception 0xc000001d at beer.exe+0x28589f (code 07 85 e9)";
        let message = diagnose_run(Kind::Play, code, None, tail);
        assert!(message.contains("illegal instruction (0xC000001D) at beer.exe+0x28589f"));
        assert!(!message.contains("07 85"));
        for invalid in [
            String::new(),
            tail.replace("28589f", "xyz"),
            format!("{tail}\nbeer: unhandled exception 0xc0000005 at other.dll+0x1"),
        ] {
            let text = diagnose_run(Kind::Shaders, code, None, &invalid);
            assert!(text.starts_with("Prepare Shaders stopped on an illegal instruction (0xC000001D)."));
        }
    }

    #[test]
    fn gpu_exits_keep_their_code_even_after_a_caught_panic() {
        for code in [0x887A_0005_u32, 0x887A_0006, 0x887A_0007] {
            for kind in [Kind::Play, Kind::Shaders] {
                let text = diagnose_run(kind, Some(code as i32), Some("panicked at mips.rs:42"), "");
                assert!(text.starts_with(&format!("GPU failure (0x{code:08X})")), "{text}");
            }
        }
    }

    #[test]
    fn fast_fail_needs_evidence_before_identifying_a_cause() {
        let panic = Some("panicked at mips.rs:42");
        let code = Some(0xC000_0409_u32 as i32);
        for exit in [code, Some(101)] {
            let text = diagnose_run(Kind::Play, exit, panic, "");
            assert!(text.contains("internal Beer error") && text.contains("mips.rs:42"));
            let pagefile = diagnose_run(Kind::Play, exit, panic, "The paging file is too small (os error 1455)");
            assert!(pagefile.contains("os error 1455"));
            let memory = diagnose_run(Kind::Play, exit, panic, "LLVM ERROR: out of memory");
            assert!(memory.contains("LLVM") && !memory.contains("1455"));
            let gpu = diagnose_run(Kind::Play, exit, panic, "beer: host GPU failure: device removed");
            assert!(gpu.contains("GPU failure") && !gpu.contains("internal Beer error"));
        }
        let fault = "unhandled exception 0xc0000409 at other.dll+0x1234";
        for text in [
            diagnose_run(Kind::Play, code, None, ""),
            diagnose_run(Kind::Play, code, panic, fault),
            diagnose_run(Kind::Play, Some(0xC000_0005_u32 as i32), panic, ""),
        ] {
            assert!(!text.contains("internal Beer error") && !text.contains("VRAM"), "{text}");
        }
    }

    #[test]
    fn cpp_exceptions_show_what_was_thrown() {
        let tail = "unhandled exception 0xe06d7363 at KERNELBASE.dll+0xc569a (C++ .J = 0x887e0003 thrown)\ntitle said: D3D12 XDXR Error:";
        let message = diagnose_run(Kind::Play, Some(0xE06D_7363_u32 as i32), None, tail);
        assert!(message.contains("0xE06D7363"), "{message}");
        assert!(message.contains("D3D12 XDXR Error:"), "{message}");
        let message = diagnose_run(Kind::Play, Some(0xE06D_7363_u32 as i32), None, "");
        assert!(message.contains("Update your GPU driver"), "{message}");
        assert!(!message.contains("exit code"), "{message}");
    }

    #[test]
    fn shader_prepare_crashes_get_their_own_advice() {
        let message = diagnose_run(Kind::Shaders, Some(0xC000_0005_u32 as i32), None, "");
        assert!(message.contains("Prepare Shaders again"), "{message}");
        assert!(!message.contains("frame generation unlock"), "{message}");
    }

    #[test]
    fn panics_are_not_reported_as_vram_problems() {
        let text = diagnose_panic(
            Kind::Shaders,
            Some(101),
            "panicked at crates\\beer-shader\\src\\emit\\bitcode\\opt.rs:4211:27:",
        );
        assert!(text.contains("internal Beer error (0x00000065)"));
        assert!(text.contains("opt.rs:4211"));
        assert!(!text.contains("VRAM"));
    }

    #[test]
    fn shader_progress_accepts_both_cli_formats() {
        assert_eq!(progress("PROGRESS 4/12 compiling"), Some((4, 12)));
        assert_eq!(
            progress("programs     59 translated of 60 (600 IR instructions)"),
            Some((59, 60))
        );
        assert_eq!(progress("PROGRESS 0/0"), None);
        assert_eq!(progress("containers   10 (1 duplicates skipped)"), None);
    }

    #[test]
    fn play_falls_back_only_for_missing_saved_bindings() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let game = root.join("game");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game.clone(),
                beer_exe: root.join("beer.exe"),
                data_dir: root.join("data"),
                cache_dir: root.join("cache"),
                bindings: root.join("moved").join("bindings.ini"),
                ..Default::default()
            },
            ..Default::default()
        };
        let selected = |cfg: &Config| {
            let child = prepare_command(cfg, root, Kind::Play).unwrap();
            child
                .get_envs()
                .find(|(k, _)| *k == "BEER_MNK_BINDINGS")
                .and_then(|(_, v)| v.map(PathBuf::from))
                .unwrap()
        };
        let default = game.join("bindings.ini");
        assert_eq!(selected(&config), default);
        assert!(default.is_file() && !config.paths.bindings.exists());
        fs::write(&default, b"existing custom bindings").unwrap();
        assert_eq!(selected(&config), default);
        assert_eq!(fs::read(&default).unwrap(), b"existing custom bindings");
        config.paths.bindings = root.join("custom.ini");
        fs::write(&config.paths.bindings, b"custom").unwrap();
        assert_eq!(selected(&config), config.paths.bindings);
        config.paths.bindings = game.join(GAME_EXE);
        let err = prepare_command(&config, root, Kind::Play).unwrap_err();
        assert!(format!("{err:#}").contains("Key bindings file"));
    }

    #[test]
    fn play_and_the_keybinds_tab_use_the_same_default_bindings_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let game = root.join("game");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let config = Config {
            paths: config::Paths {
                game_dir: game.clone(),
                beer_exe: root.join("beer.exe"),
                data_dir: root.join("data"),
                cache_dir: root.join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        let play = || {
            let child = prepare_command(&config, root, Kind::Play).unwrap();
            child
                .get_envs()
                .find(|(k, _)| *k == "BEER_MNK_BINDINGS")
                .and_then(|(_, v)| v.map(PathBuf::from))
                .unwrap()
        };
        let tab = || {
            let paths = &config.paths;
            crate::bindings::resolve_path(&paths.bindings, &paths.game_dir, &paths.data_dir, root)
        };
        let in_game = game.join("bindings.ini");
        let in_data = config.paths.data_dir.join("bindings.ini");

        // A game folder that takes no bindings.ini (a folder of that name stands in
        // for a read-only one): Play makes the defaults in the data folder, and the
        // Controls tab edits them there.
        fs::create_dir(&in_game).unwrap();
        assert_eq!(play(), in_data);
        assert_eq!(tab(), in_data);

        // The file in use stays in use once the game folder can be written again.
        fs::remove_dir(&in_game).unwrap();
        fs::write(&in_data, b"edited bindings").unwrap();
        assert_eq!(play(), in_data);
        assert_eq!(tab(), in_data);
        assert!(!in_game.exists());
        assert_eq!(fs::read(&in_data).unwrap(), b"edited bindings");

        // A file in the game folder comes first for both.
        fs::write(&in_game, b"custom bindings").unwrap();
        assert_eq!(play(), in_game);
        assert_eq!(tab(), in_game);
    }

    #[test]
    fn play_sets_dlss_int8_environment_only_when_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        let runtime = game.join("bin").join("dlss-int8");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("dlssg_sm86.dll"), b"marker").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                beer_exe: root.join("beer.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        assert!(child.get_envs().all(|(key, value)| {
            !key.to_string_lossy().starts_with("BEER_DLSS_INT8") || value.is_none()
        }));

        config.launch.dlss_int8 = "m-int8".into();
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let env: std::collections::HashMap<_, _> = child.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new("BEER_DLSS_INT8")],
            Some(std::ffi::OsStr::new("m-int8"))
        );
        assert_eq!(
            env[std::ffi::OsStr::new("BEER_DLSS_INT8_DIR")],
            Some(runtime.as_os_str())
        );
    }

    #[test]
    fn truekeys_in_the_game_folder_turns_beers_own_input_off_for_play_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game.clone(),
                beer_exe: root.join("beer.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        config.launch.input = "keyboard".into();
        let env_of = |config: &Config, kind: Kind| -> std::collections::HashMap<String, Option<String>> {
            prepare_command(config, &root, kind)
                .unwrap()
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
                .collect()
        };
        let set = |env: &std::collections::HashMap<String, Option<String>>, key: &str| env.get(key).cloned().flatten();

        // Off and not installed: Beer's own keyboard mode and key prompts.
        let env = env_of(&config, Kind::Play);
        assert_eq!(set(&env, "BEER_MNK"), None);
        assert_eq!(set(&env, "BEER_PROMPTS").as_deref(), Some("keys"));
        // On but not installed: Play stops with the reinstall message.
        config.launch.true_keys = true;
        let error = prepare_command(&config, &root, Kind::Play).unwrap_err();
        assert_eq!(error.to_string(), crate::truekeys::NOT_INSTALLED);

        fs::write(game.join("amd_fidelityfx_loader_xbox_original.dll"), b"the game's loader").unwrap();
        fs::write(game.join("amd_fidelityfx_loader_xbox.dll"), b"the mod's loader").unwrap();
        fs::write(game.join("truekeys.ini"), b"[keys]").unwrap();
        for on in [true, false] {
            // On, or installed by hand with the option off.
            config.launch.true_keys = on;
            let env = env_of(&config, Kind::Play);
            assert_eq!(set(&env, "BEER_MNK").as_deref(), Some("0"), "{on}");
            assert_eq!(set(&env, "BEER_MOUSE_RAW_THREAD").as_deref(), Some("0"), "{on}");
            assert_eq!(set(&env, "BEER_PROMPTS").as_deref(), Some("xbox"), "{on}");
            assert_eq!(set(&env, "BEER_HIDE_PAD_CURSOR"), None, "{on}");
            // Prepare Shaders sets none of it.
            let env = env_of(&config, Kind::Shaders);
            for key in ["BEER_MNK", "BEER_MOUSE_RAW_THREAD", "BEER_PROMPTS"] {
                assert_eq!(set(&env, key), None, "{key}");
            }
        }
    }

    #[test]
    fn the_trainer_sets_the_mods_folder_for_play_only_and_only_when_on() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        let data = temp.path().join("data");
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game.clone(),
                beer_exe: root.join("beer.exe"),
                data_dir: data.clone(),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        let mods = |config: &Config, kind: Kind| {
            prepare_command(config, &root, kind)
                .unwrap()
                .get_envs()
                .find(|(key, _)| *key == "BEER_MODS_DIR")
                .and_then(|(_, value)| value.map(PathBuf::from))
        };
        // Off: nothing set.
        assert_eq!(mods(&config, Kind::Play), None);
        // On without its files: Play stops with the Restore message.
        config.launch.trainer = true;
        let error = prepare_command(&config, &root, Kind::Play).unwrap_err();
        assert_eq!(error.to_string(), crate::trainer::MISSING);
        // Beer's own copy beside beer.exe fills the data folder at Play.
        let shipped = root.join(crate::trainer::DIR);
        fs::create_dir_all(&shipped).unwrap();
        fs::write(shipped.join(crate::trainer::HOST), b"host").unwrap();
        fs::write(shipped.join(crate::trainer::MENU), b"menu").unwrap();
        assert_eq!(mods(&config, Kind::Play), Some(data.join(crate::trainer::DIR)));
        assert!(data.join(crate::trainer::DIR).join(crate::trainer::MENU).is_file());
        // Prepare Shaders never sets it.
        assert_eq!(mods(&config, Kind::Shaders), None);
    }

    #[test]
    fn play_passes_the_weather_choice_and_the_fps_counter_corner() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                beer_exe: root.join("beer.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        let env_of = |config: &Config| -> std::collections::HashMap<String, Option<String>> {
            prepare_command(config, &root, Kind::Play)
                .unwrap()
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
                .collect()
        };
        let set = |env: &std::collections::HashMap<String, Option<String>>, key: &str| env.get(key).cloned().flatten();

        // Defaults: the game's own weather, no variety, the counter top left.
        let env = env_of(&config);
        assert_eq!(set(&env, "BEER_WEATHER").as_deref(), Some("off"));
        assert_eq!(set(&env, "BEER_WEATHER_VARIANCE"), None);
        assert_eq!(set(&env, "BEER_WEATHER_FIX"), None);
        assert_eq!(set(&env, "BEER_PERF_CORNER").as_deref(), Some("top-left"));
        // The shown cap and the console's ray tracing defaults are on by
        // default, and off is passed, since the game defaults them on too.
        assert_eq!(set(&env, "BEER_FRAME_CAP_SHOWN").as_deref(), Some("auto"));
        assert_eq!(set(&env, "BEER_CONSOLE_RT_DEFAULTS").as_deref(), Some("1"));
        assert_eq!(set(&env, "BEER_GI_STEADY").as_deref(), Some("1"));
        let mut off = config.clone();
        off.launch.frame_cap_shown = "off".into();
        off.launch.console_rt_defaults = false;
        off.launch.steady_gi = false;
        let env = env_of(&off);
        assert_eq!(set(&env, "BEER_FRAME_CAP_SHOWN").as_deref(), Some("off"));
        assert_eq!(set(&env, "BEER_CONSOLE_RT_DEFAULTS").as_deref(), Some("0"));
        assert_eq!(set(&env, "BEER_GI_STEADY").as_deref(), Some("0"));

        config.launch.weather = "fix".into();
        config.launch.weather_variance = "extreme".into();
        config.launch.perf_corner = "bottom-right".into();
        let env = env_of(&config);
        assert_eq!(set(&env, "BEER_WEATHER").as_deref(), Some("fix"));
        assert_eq!(set(&env, "BEER_WEATHER_VARIANCE"), None);
        assert_eq!(set(&env, "BEER_PERF_CORNER").as_deref(), Some("bottom-right"));

        config.launch.weather = "varied".into();
        let env = env_of(&config);
        assert_eq!(set(&env, "BEER_WEATHER").as_deref(), Some("varied"));
        assert_eq!(set(&env, "BEER_WEATHER_VARIANCE").as_deref(), Some("extreme"));
        assert_eq!(set(&env, "BEER_WEATHER_FIX"), None);

        // Ultimate Edition is owned by default; the bonus pack is not.
        let mut config = config;
        config.launch = config::LaunchOptions::default();
        let env = env_of(&config);
        assert_eq!(set(&env, "BEER_OWNED").as_deref(), Some("9PN4LLBR8RCH"));
    }

    #[test]
    fn the_shader_cache_must_be_a_writable_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let game = root.join("game");
        let cache = root.join("custom cache");
        fs::create_dir(&game).unwrap();
        fs::create_dir(&cache).unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let config = Config {
            paths: config::Paths {
                game_dir: game,
                beer_exe: root.join("beer.exe"),
                data_dir: root.join("data"),
                cache_dir: cache.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        let shaders = cache.join("shaders");
        fs::write(&shaders, b"existing file").unwrap();
        for kind in [Kind::Shaders, Kind::Play] {
            let error = prepare_command(&config, root, kind).unwrap_err();
            assert!(format!("{error:#}").contains(&shaders.display().to_string()), "{error:#}");
            assert_eq!(fs::read(&shaders).unwrap(), b"existing file");
        }
        fs::remove_file(&shaders).unwrap();
        for kind in [Kind::Shaders, Kind::Play] {
            prepare_command(&config, root, kind).unwrap();
            assert!(shaders.is_dir());
            // The write check leaves nothing behind.
            assert_eq!(fs::read_dir(&shaders).unwrap().count(), 0);
        }
    }

    #[test]
    fn powershell_quotes_double_every_single_quote_form() {
        assert_eq!(ps_single_quote(r"D:\Games\Beer 1"), r"'D:\Games\Beer 1'");
        assert_eq!(ps_single_quote(r"D:\It's"), r"'D:\It''s'");
        assert_eq!(ps_single_quote("D:\\O\u{2019}Brien"), "'D:\\O\u{2019}\u{2019}Brien'");
        assert_eq!(
            ps_single_quote("\u{2018}a\u{201A}b\u{201B}"),
            "'\u{2018}\u{2018}a\u{201A}\u{201A}b\u{201B}\u{201B}'"
        );
    }

    #[test]
    fn an_unreadable_mfg_ini_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let ini = temp.path().join(MFG_UI_INI);
        // Not UTF-8: kept byte for byte.
        let latin1 = b"[Overlay]\r\nName=Caf\xe9\r\n".to_vec();
        fs::write(&ini, &latin1).unwrap();
        mark_mfg_menu_seen(temp.path());
        assert_eq!(fs::read(&ini).unwrap(), latin1);
        // A missing file is written; a readable one is updated.
        fs::remove_file(&ini).unwrap();
        mark_mfg_menu_seen(temp.path());
        assert_eq!(fs::read_to_string(&ini).unwrap(), "[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
        fs::write(&ini, "[Overlay]\r\nFirstLaunchMenuShown=0\r\n").unwrap();
        mark_mfg_menu_seen(temp.path());
        assert_eq!(fs::read_to_string(&ini).unwrap(), "[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
    }

    #[test]
    fn mfg_first_launch_menu_is_marked_seen() {
        assert_eq!(mfg_menu_marked_seen("").unwrap(), "[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
        assert_eq!(
            mfg_menu_marked_seen("[Overlay]\nLayoutScale=1.5\n[Diagnostics]\nLogging=0\n").unwrap(),
            "[Overlay]\r\nLayoutScale=1.5\r\nFirstLaunchMenuShown=1\r\n[Diagnostics]\r\nLogging=0\r\n"
        );
        assert_eq!(
            mfg_menu_marked_seen("[Overlay]\r\nFirstLaunchMenuShown=0\r\n").unwrap(),
            "[Overlay]\r\nFirstLaunchMenuShown=1\r\n"
        );
        assert_eq!(mfg_menu_marked_seen("[overlay]\nFirstLaunchMenuShown = 1\n"), None);
        assert_eq!(
            mfg_menu_marked_seen("[Diagnostics]\nLogging=0").unwrap(),
            "[Diagnostics]\r\nLogging=0\r\n\r\n[Overlay]\r\nFirstLaunchMenuShown=1\r\n"
        );
    }

    #[test]
    fn mfg_unlocker_auto_resolves_and_requires_streamline() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("bin");
        let game = temp.path().join("game");
        let mfg = root.join("mfg").join("MFGUnlocker.dll");
        fs::create_dir_all(mfg.parent().unwrap()).unwrap();
        fs::write(&mfg, b"dll").unwrap();

        let mut launch = config::LaunchOptions::default();
        assert!(launch.use_mfg_unlocker);
        assert_eq!(
            resolve_mfg_unlocker(&root, &game, &launch, false).unwrap(),
            None
        );
        assert_eq!(
            resolve_mfg_unlocker(&root, &game, &launch, true).unwrap(),
            Some(mfg.clone())
        );

        launch.use_mfg_unlocker = false;
        assert_eq!(
            resolve_mfg_unlocker(&root, &game, &launch, true).unwrap(),
            None
        );
    }

    /// Every `"BEER_*"` key literal in `prepare_command`'s source, so a key added there later
    /// without adding it to [`MANAGED_BEER_ENV_KEYS`] fails this test.
    fn prepare_command_literal_keys() -> Vec<String> {
        let source = include_str!("process.rs");
        let start = source.find("fn prepare_command(").expect("prepare_command in process.rs");
        // (up to its closing brace, the first line that is only `}`, whatever the line endings)
        let mut keys = Vec::new();
        let mut closed = false;
        for line in source[start..].lines() {
            if line.trim_end() == "}" {
                closed = true;
                break;
            }
            let mut rest = line;
            while let Some(at) = rest.find("\"BEER_") {
                let tail = &rest[at + 1..];
                let end = tail.find('"').expect("closing quote");
                keys.push(tail[..end].to_owned());
                rest = &tail[end + 1..];
            }
        }
        assert!(closed, "end of prepare_command");
        keys
    }

    #[test]
    fn metrics_go_to_a_new_file_in_the_logs_folder_each_run() {
        let logs = Path::new("logs");
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(metrics_file(logs, at(1_765_800_000)), logs.join("metrics-1765800000.csv"));
        assert_ne!(metrics_file(logs, at(1)), metrics_file(logs, at(2)));
        assert!(is_managed_beer_env("BEER_METRICS"));
    }

    #[test]
    fn every_key_prepare_command_sets_is_managed() {
        let literals = prepare_command_literal_keys();
        // (a sanity check that the scan found the body: these are set on every launch)
        for key in ["BEER_LOG", "BEER_GAME_DIR", "BEER_RT", "BEER_NO_TEARING", "BEER_XESS_FG", "BEER_XESS_PATH"] {
            assert!(literals.iter().any(|k| k == key), "{key} not found in prepare_command");
        }
        for key in &literals {
            assert!(is_managed_beer_env(key), "{key} is set by prepare_command but not managed");
        }
        for def in SETTINGS {
            if let Some(key) = def.env {
                assert!(is_managed_beer_env(&key.to_ascii_uppercase()), "SETTINGS env key {key} not managed");
            }
        }

        // And what a launch with every optional key turned on really sets.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        let runtime = game.join("bin").join("dlss-int8");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("dlssg_sm86.dll"), b"marker").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                beer_exe: root.join("beer.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        let launch = &mut config.launch;
        launch.resolution = "1920x1080".into();
        launch.dlss_preset = "k".into();
        launch.dlss_int8 = "m-int8".into();
        launch.ultimate_edition = true;
        launch.allow_tearing = false;
        launch.ds_triggers = false;
        launch.ds_haptics = false;
        launch.ds_trigger_strength = "weak".into();
        launch.ds_lightbar = "off".into();
        launch.mip_bias = Some(-0.5);
        launch.kept_mips_mb = Some(1024);
        launch.dstorage_cache_gb = Some(4);
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let set: Vec<String> = child
            .get_envs()
            .filter(|(_, value)| value.is_some())
            .map(|(key, _)| key.to_string_lossy().to_ascii_uppercase())
            .filter(|key| key.starts_with("BEER_"))
            .collect();
        for key in ["BEER_RESOLUTION", "BEER_NO_TEARING", "BEER_MIP_BIAS", "BEER_KEPT_MIPS_MB", "BEER_DSTORAGE_CACHE_GB"] {
            assert!(set.iter().any(|k| k == key), "{key} not set by the test launch");
        }
        for key in &set {
            assert!(is_managed_beer_env(key), "{key} is set by prepare_command but not managed");
        }
    }

    #[test]
    fn unmanaged_beer_overrides_pass_through() {
        for key in [
            "BEER_PIPELINE_WORKERS",
            "BEER_SL_BUFFERS",
            "BEER_RT_FAST_TRACE",
            "BEER_SLFG_NO_CAMERA",
            "BEER_SHADER_OPT",
            "BEER_NO_MODS",
        ] {
            assert!(!is_managed_beer_env(key), "{key} is a user override and must not be cleared");
        }
        // (a managed key matches whatever case the variable was set in)
        assert!(is_managed_beer_env("BEER_RESOLUTION"));
        assert!(is_managed_beer_env("BEER_CACHE_DIR"));
    }
}
