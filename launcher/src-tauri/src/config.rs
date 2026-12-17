use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::settings::{self, DEFAULT, SETTINGS};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const THEME_TOKENS: &[&str] = &[
    "bg",
    "bg-elevated",
    "surface",
    "surface-hover",
    "border",
    "border-strong",
    "fg",
    "fg-muted",
    "fg-subtle",
    "accent",
    "accent-fg",
    "ok",
    "warn",
    "danger",
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Paths {
    pub game_dir: PathBuf,
    pub beer_exe: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub bindings: PathBuf,
    pub shader_replace: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LaunchOptions {
    pub console: String,
    pub resolution: String,
    pub skip_intro: bool,
    pub stream_budget: Option<u64>,
    pub card_budget: Option<u64>,
    pub kept_mips_mb: Option<u64>,
    pub ultimate_edition: bool,
    pub bonus_pack: bool,
    pub dlss_preset: String,
    pub dlss_int8: String,
    pub rt: String,
    pub mip_bias: Option<f32>,
    pub subrender_workers: u8,
    pub lazy_pipelines: bool,
    pub perf_overlay: bool,
    pub hide_pipeline_banner: bool,
    /// Writes a line per frame (frame time, draws, memory) to a CSV file in
    /// the logs folder (`BEER_METRICS`), for comparing runs. Off by default.
    pub record_metrics: bool,
    pub auto_minimize: bool,
    pub game_language: String,
    pub ultrawide: bool,
    pub allow_tearing: bool,
    pub vsync: bool,
    pub async_compute: bool,
    /// The weather: `game` (the game's own, which follows the story chapters),
    /// `fix` (only the fixes) or `varied`. Read from the old `weatherFix`
    /// switch when absent (see [`weather_choice`]).
    #[serde(flatten, with = "weather_choice")]
    pub weather: String,
    /// How much Varied weather changes: `low`, `medium`, `high` or `extreme`.
    pub weather_variance: String,
    /// The screen corner of the FPS counter: `top-left`, `top-right`,
    /// `bottom-left` or `bottom-right`.
    pub perf_corner: String,
    /// Frame pacing (`BEER_FRAME_PACING`): `cap` (the default: the game's
    /// FPS cap holds, as always), `smooth` or `off` (no FPS cap).
    pub frame_pacing: String,
    /// The shown cap (`BEER_FRAME_CAP_SHOWN`): `auto` (the default: just
    /// under the monitor's refresh), `off` or pictures shown a second, frame
    /// generation's included ([`FRAME_CAPS_SHOWN`]). Always passed, so `off`
    /// holds over the game's own default (`beer_gpu::defaults`).
    pub frame_cap_shown: String,
    /// TrueKeys, the native keyboard and mouse mod (`truekeys.rs`). Off by default.
    pub true_keys: bool,
    /// The optional trainer menu (`trainer.rs`). Off by default, and for
    /// configs written before it existed.
    pub trainer: bool,
    /// The trainer's menu key and module list key, as the launcher shows
    /// them (a key name such as `U`, or `Pad Y`). Kept here until the menu's
    /// own `.ini` can be written (`trainer::write_trainer_keys`).
    pub trainer_menu_key: String,
    pub trainer_list_key: String,
    pub ds_triggers: bool,
    pub ds_trigger_strength: String,
    pub ds_lightbar: String,
    pub ds_haptics: bool,
    pub dstorage_cache_gb: Option<u64>,
    pub use_mfg_unlocker: bool,
    pub mfg_unlocker: PathBuf,
    /// Shader translation's faster float math (on by default); off passes
    /// the exact mask in `BEER_SHADER_OPT`.
    pub fast_shader_math: bool,
    /// Console parity (off by default): the launch runs the game the
    /// console's way, for comparing against it, over this config's own
    /// choices and the settings file's (`process::CONSOLE_PARITY_ENV`).
    pub console_parity: bool,
    /// Follow the console's ray tracing and shadow defaults (on by default):
    /// the title's ray-tracing and shadow fields left at default run at the
    /// chosen console's values (`BEER_CONSOLE_RT_DEFAULTS`, always passed,
    /// `1` or `0`).
    pub console_rt_defaults: bool,
    /// Steady shadows near vehicles (on by default): the indirect light's
    /// temporal resolve keeps a short history wherever the last frame
    /// reprojects, and averages the pixels with next to none
    /// (`BEER_GI_STEADY`, always passed, `1` or `0`).
    pub steady_gi: bool,
    /// Shader-building threads while loading (`BEER_PRELOAD_THREADS`):
    /// `auto` (the engine's own count), `medium`, `high` or `max`.
    pub preload_threads: String,
    /// How the player plays, chosen before the first start: `auto` (prompts
    /// follow the last input), `keyboard`, `xbox` or `playstation`. Empty
    /// until chosen.
    pub input: String,
    /// The shader cache's daily clean-up of old builds' shader sets and old
    /// drivers' pipelines (`cache_clean`). On by default.
    pub clean_cache: bool,
    /// The display to play on, by its device name (`\\.\DISPLAY2`, `BEER_DISPLAY`); empty:
    /// where Windows puts the window (the primary display), as before 0.12.
    pub display: String,
    /// The base frames a second the onboarding set the PC up for: 30, 40 or 60.
    pub target_fps: u32,
}

pub const WEATHER_CHOICES: &[&str] = &["game", "fix", "varied"];
pub const WEATHER_VARIANCES: &[&str] = &["low", "medium", "high", "extreme"];
pub const PERF_CORNERS: &[&str] = &["top-left", "top-right", "bottom-left", "bottom-right"];
pub const FRAME_PACINGS: &[&str] = &["cap", "smooth", "off"];
pub const FRAME_CAPS_SHOWN: &[&str] = &["off", "auto", "30", "40", "45", "60", "90", "120", "144", "165", "240"];

// The weather choice replaced the `weatherFix` switch. Read the old key only
// when the new one is absent; a serde alias would reject a config holding both.
mod weather_choice {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Saved {
            #[serde(default)]
            weather: Option<Value>,
            #[serde(default)]
            weather_fix: Option<Value>,
        }
        let saved = Saved::deserialize(deserializer)?;
        if let Some(Value::String(choice)) = saved.weather {
            return Ok(choice);
        }
        // An old `weatherFix: true` was the fix; anything else is the game's own.
        Ok(if saved.weather_fix == Some(Value::Bool(true)) { "fix" } else { "game" }.into())
    }

    pub fn serialize<S: Serializer>(choice: &str, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("weather", choice)])
    }
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            console: "series-x".into(),
            resolution: "2560x1440".into(),
            skip_intro: true,
            stream_budget: None,
            card_budget: None,
            kept_mips_mb: None,
            ultimate_edition: true,
            bonus_pack: false,
            dlss_preset: "M".into(),
            dlss_int8: "off".into(),
            rt: "hardware".into(),
            mip_bias: None,
            subrender_workers: 8,
            lazy_pipelines: false,
            perf_overlay: false,
            hide_pipeline_banner: false,
            record_metrics: false,
            auto_minimize: true,
            game_language: "auto".into(),
            ultrawide: false,
            allow_tearing: true,
            vsync: false,
            async_compute: true,
            weather: "game".into(),
            weather_variance: "high".into(),
            perf_corner: "top-left".into(),
            frame_pacing: "cap".into(),
            frame_cap_shown: "auto".into(),
            true_keys: false,
            trainer: false,
            trainer_menu_key: "U".into(),
            trainer_list_key: "H".into(),
            ds_triggers: true,
            ds_trigger_strength: "strong".into(),
            ds_lightbar: "dynamic".into(),
            ds_haptics: true,
            dstorage_cache_gb: None,
            use_mfg_unlocker: true,
            mfg_unlocker: PathBuf::new(),
            fast_shader_math: true,
            console_parity: false,
            console_rt_defaults: true,
            steady_gi: true,
            preload_threads: "high".into(),
            input: String::new(),
            clean_cache: true,
            display: String::new(),
            target_fps: 30,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Theme {
    pub preset: String,
    pub colors: settings::Values,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            preset: "beer".into(),
            colors: Default::default(),
        }
    }
}

/// The console profile for a card's video memory (the Recommended setup):
/// Series X with 12 GB or more, Series S below (or when it is not known).
pub fn first_console(vram_bytes: Option<usize>) -> &'static str {
    match vram_bytes {
        Some(bytes) if bytes as u64 >= 12 * 1024 * 1024 * 1024 - 512 * 1024 * 1024 => "series-x",
        _ => "series-s",
    }
}

/// Use the Windows display language, which may differ from the regional format.
pub fn system_language() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        let mut name = [0u16; 85];
        // SAFETY: the default sort ID is zero. The binding supplies the buffer length.
        let n = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut name), 0) };
        if n > 1 {
            return String::from_utf16(&name[..n as usize - 1]).ok();
        }
    }
    None
}

fn default_language() -> String {
    "auto".into()
}

pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "auto", "ar", "en", "zh-CN", "zh-TW", "es", "pt-BR", "fr", "de", "ru", "it", "pl", "tr", "ko",
];

pub const SUPPORTED_GAME_LANGUAGES: &[&str] = &[
    "auto", "en-US", "fr-FR", "de-DE", "it-IT", "es-ES", "es-MX", "pt-BR", "pt-PT", "ru-RU",
    "pl-PL", "ko-KR", "zh-CN", "zh-TW",
];

/// How the Linux launcher runs beer.exe (`linux.rs`). Unused on Windows,
/// where it stays empty and out of the saved file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LinuxRunner {
    /// `wine`, or Proton through umu-launcher (anything else, empty included).
    pub runner: String,
    /// The Proton folder. Empty: the newest GE-Proton or Proton Experimental.
    pub proton: PathBuf,
    /// The wine program. Empty: `wine` on the PATH.
    pub wine: PathBuf,
    /// The prefix. Empty: one per runner in `~/.local/share/beer`.
    pub prefix: PathBuf,
}

impl LinuxRunner {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Config {
    pub paths: Paths,
    pub launch: LaunchOptions,
    pub theme: Theme,
    #[serde(default = "default_language")]
    pub language: String,
    /// Which of the launcher's default changes this config has had. A config
    /// without it (0.9.0 and older) gets them once on load ([`Config::load`]).
    #[serde(default, rename = "defaultsRevision")]
    pub defaults_revision: u32,
    #[serde(default, skip_serializing_if = "LinuxRunner::is_default")]
    pub linux: LinuxRunner,
    /// The onboarding's revision this config has been through ([`ONBOARDING_REVISION`]); 0:
    /// not yet (a new install, or one from before 0.12), and the launcher opens on it.
    #[serde(default)]
    pub onboarded: u32,
    /// The shader translator (`SHADER_TRANSLATOR`) this config's shader
    /// cache was last accepted for, and the version it came with: a new
    /// one asks to keep the version or go back to that one.
    #[serde(default, rename = "shaderTranslator", skip_serializing_if = "String::is_empty")]
    pub shader_translator: String,
    #[serde(default, rename = "shaderTranslatorVersion", skip_serializing_if = "String::is_empty")]
    pub shader_translator_version: String,
}

/// The launcher's current onboarding revision. 1: Beer 0.12's first-run setup.
pub const ONBOARDING_REVISION: u32 = 1;

/// The launcher's current defaults revision. 1: Ultimate Edition on.
pub const DEFAULTS_REVISION: u32 = 1;

impl Default for Config {
    fn default() -> Self {
        Self {
            paths: Paths::default(),
            launch: LaunchOptions::default(),
            theme: Theme::default(),
            language: default_language(),
            defaults_revision: DEFAULTS_REVISION,
            linux: LinuxRunner::default(),
            onboarded: 0,
            shader_translator: String::new(),
            shader_translator_version: String::new(),
        }
    }
}

/// Applies the default changes `config` has not had yet. Returns whether it changed.
fn upgrade_defaults(config: &mut Config) -> bool {
    if config.defaults_revision >= DEFAULTS_REVISION {
        return false;
    }
    // 0.9.0 saved `ultimateEdition: false` whether or not anyone chose it.
    if config.defaults_revision < 1 {
        config.launch.ultimate_edition = true;
    }
    config.defaults_revision = DEFAULTS_REVISION;
    true
}

impl Config {
    pub fn initial(base: &Path) -> Self {
        let from_env = |key| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let cwd = env::current_dir().ok();
        let launcher = env::current_exe().ok();
        let beside = launcher.as_deref().and_then(Path::parent);
        let game_dir = from_env("BEER_GAME_DIR")
            .or_else(|| {
                [cwd.as_deref(), beside, beside.and_then(Path::parent)]
                    .into_iter()
                    .flatten()
                    .find(|dir| dir.join(GAME_EXE).is_file())
                    .map(Path::to_owned)
            })
            .unwrap_or_default();
        let beer_exe = [beside, cwd.as_deref(), Some(game_dir.as_path())]
            .into_iter()
            .flatten()
            .filter(|dir| !dir.as_os_str().is_empty())
            .flat_map(|dir| {
                [
                    dir.join("beer.exe"),
                    dir.join("bin").join("beer.exe"),
                ]
            })
            .find(|file| file.is_file())
            .unwrap_or_default();
        let bindings = from_env("BEER_MNK_BINDINGS").unwrap_or_else(|| {
            let file = game_dir.join("bindings.ini");
            if file.is_absolute() && file.is_file() {
                file
            } else {
                PathBuf::new()
            }
        });
        let data_dir = from_env("BEER_DATA_DIR").unwrap_or_else(|| {
            let packaged = game_dir.join("data");
            if packaged.is_absolute() && packaged.is_dir() {
                packaged
            } else {
                base.join("data")
            }
        });
        Self {
            paths: Paths {
                game_dir,
                beer_exe,
                data_dir,
                bindings,
                cache_dir: from_env("BEER_CACHE_DIR").unwrap_or_else(|| base.join("cache")),
                shader_replace: from_env("BEER_SHADER_REPLACE").unwrap_or_default(),
            },
            ..Self::default()
        }
    }

    pub fn load(base: &Path) -> Result<Self> {
        let path = base.join("launcher-config.json");
        match fs::read(&path) {
            Ok(bytes) => {
                // serde_json rejects a UTF-8 byte order mark, which Windows editors add.
                let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                let mut config: Self = serde_json::from_slice(json)
                    .with_context(|| format!("Reading {}", path.display()))?;
                let beside = env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_owned));
                let mut dirty = migrate_core_exe(&mut config.paths, beside.as_deref());
                dirty |= upgrade_defaults(&mut config);
                let launch = &mut config.launch;
                for (value, choices, fallback) in [
                    (&mut launch.weather, WEATHER_CHOICES, "game"),
                    (&mut launch.weather_variance, WEATHER_VARIANCES, "high"),
                    (&mut launch.perf_corner, PERF_CORNERS, "top-left"),
                    (&mut launch.frame_pacing, FRAME_PACINGS, "cap"),
                    (&mut launch.frame_cap_shown, FRAME_CAPS_SHOWN, "auto"),
                ] {
                    if !choices.contains(&value.as_str()) {
                        *value = fallback.into();
                        dirty = true;
                    }
                }
                let clamped = config.launch.subrender_workers.clamp(5, 8);
                if clamped != config.launch.subrender_workers {
                    config.launch.subrender_workers = clamped;
                    dirty = true;
                }
                if config.launch.rt != "hardware" {
                    config.launch.rt = "hardware".into();
                    dirty = true;
                }
                if !SUPPORTED_LANGUAGES.contains(&config.language.as_str()) {
                    config.language = default_language();
                    dirty = true;
                }
                if !SUPPORTED_GAME_LANGUAGES.contains(&config.launch.game_language.as_str()) {
                    config.launch.game_language = "auto".into();
                    dirty = true;
                }
                if dirty {
                    let _ = config.save(base);
                }
                Ok(config)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                #[cfg_attr(test, allow(unused_mut))]
                let mut config = Self::initial(base);
                // A new install starts on its PC's tier ([`crate::recommend`]);
                // on the reference PC that is exactly the defaults.
                #[cfg(not(test))]
                config.start_on_tier(&crate::recommend::recommend(&crate::hardware::detect()));
                Ok(config)
            }
            Err(error) => Err(error).with_context(|| format!("Opening {}", path.display())),
        }
    }

    /// A new install's launch options from `picked`, and its first
    /// settings.ini from `picked`'s values when there is none yet. Nothing
    /// that exists is changed.
    pub fn start_on_tier(&mut self, picked: &crate::recommend::Recommendation) {
        let launch = &mut self.launch;
        launch.console = picked.console.clone();
        launch.resolution = picked.resolution.clone();
        launch.preload_threads = picked.preload_threads.clone();
        launch.dlss_preset = picked.dlss_preset.clone();
        launch.subrender_workers = picked.subrender_workers.clamp(5, 8);
        if !self.paths.data_dir.as_os_str().is_empty() && !settings::path(&self.paths.data_dir).exists() {
            let values: settings::Values =
                picked.settings.iter().filter(|(_, v)| v.as_str() != settings::DEFAULT).map(|(k, v)| (k.clone(), v.clone())).collect();
            if let Err(error) = settings::save(&self.paths.data_dir, &values) {
                eprintln!("first settings for this PC's tier not written: {error:#}");
            }
        }
    }

    pub fn save(&self, base: &Path) -> Result<()> {
        self.validate()?;
        // Every saved config has had the current defaults: a config sent back
        // without the revision must not get them again on the next load.
        let saved = Self {
            defaults_revision: self.defaults_revision.max(DEFAULTS_REVISION),
            ..self.clone()
        };
        let mut bytes = serde_json::to_vec_pretty(&saved)?;
        bytes.push(b'\n');
        settings::atomic_write(&base.join("launcher-config.json"), &bytes)
    }

    pub fn validate(&self) -> Result<()> {
        let options = &self.launch;
        ensure!(
            matches!(options.console.as_str(), "series-x" | "series-s"),
            "Choose a console"
        );
        ensure!(
            options.resolution == DEFAULT
                || SETTINGS.iter().any(|def| {
                    def.key == "resolution"
                        && def
                            .choices
                            .iter()
                            .any(|choice| choice.text == options.resolution)
                }),
            "Choose a supported resolution"
        );
        ensure!(
            matches!(
                options.dlss_preset.as_str(),
                "default" | "M" | "L" | "K" | "J" | "E" | "D" | "C" | "B" | "A"
            ),
            "Choose a supported DLSS preset"
        );
        ensure!(
            matches!(
                options.dlss_int8.as_str(),
                "off"
                    | "auto-precision"
                    | "auto-performance"
                    | "m-int8"
                    | "m-perf"
                    | "l-int8"
                    | "l-perf"
            ),
            "Choose a supported DLSS INT8 mode"
        );
        ensure!(
            matches!(options.rt.as_str(), "hardware" | "off"),
            "Choose a ray tracing mode"
        );
        for key in [&options.trainer_menu_key, &options.trainer_list_key] {
            ensure!(
                !key.is_empty() && key.len() <= 32 && key.chars().all(|c| c.is_ascii_alphanumeric() || " +-_".contains(c)),
                "Choose a supported trainer key"
            );
        }
        ensure!(
            SUPPORTED_LANGUAGES.contains(&self.language.as_str()),
            "Choose a supported launcher language"
        );
        ensure!(
            SUPPORTED_GAME_LANGUAGES.contains(&options.game_language.as_str()),
            "Choose a supported game language"
        );
        ensure!(
            WEATHER_CHOICES.contains(&options.weather.as_str()),
            "Choose a weather mode"
        );
        ensure!(
            WEATHER_VARIANCES.contains(&options.weather_variance.as_str()),
            "Choose a weather variety"
        );
        ensure!(
            PERF_CORNERS.contains(&options.perf_corner.as_str()),
            "Choose an FPS counter position"
        );
        ensure!(
            FRAME_PACINGS.contains(&options.frame_pacing.as_str()),
            "Choose a frame pacing mode"
        );
        ensure!(
            FRAME_CAPS_SHOWN.contains(&options.frame_cap_shown.as_str()),
            "Choose a shown FPS cap"
        );
        ensure!(
            options.mip_bias.is_none_or(f32::is_finite),
            "Mip bias must be a finite number"
        );
        ensure!(
            (5..=8).contains(&options.subrender_workers),
            "Subrender workers must be between 5 and 8"
        );
        for (label, value) in [
            ("Stream budget", options.stream_budget),
            ("Card budget", options.card_budget),
        ] {
            ensure!(
                value.is_none_or(|amount| (1..=(u64::MAX >> 20)).contains(&amount)),
                "{label} must be a positive number of MB"
            );
        }
        ensure!(
            options
                .dstorage_cache_gb
                .is_none_or(|amount| amount <= (u64::MAX >> 30)),
            "DirectStorage cache cap is too large"
        );
        ensure!(
            matches!(
                self.theme.preset.as_str(),
                "beer" | "ember" | "obsidian" | "paper" | "zinc" | "chalk"
            ),
            "Unknown theme"
        );
        for (key, value) in &self.theme.colors {
            let digits = value.strip_prefix('#').unwrap_or("");
            ensure!(
                THEME_TOKENS.contains(&key.as_str())
                    && digits.len() == 6
                    && digits.bytes().all(|digit| digit.is_ascii_hexdigit()),
                "Invalid theme color {key}"
            );
        }
        Ok(())
    }
}

pub fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Choose an absolute path");
    // Keep the user-facing Windows path syntax for arguments and environment variables.
    Ok(path.to_owned())
}

fn is_in_source_tree(path: &Path) -> bool {
    path.ancestors().any(|dir| dir.join(".beer-root").is_file())
}

pub fn writable_dir(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    let parent = path
        .ancestors()
        .find(|dir| dir.exists())
        .context("This drive does not exist")?;
    let resolved = parent.canonicalize()?;
    ensure!(resolved.is_dir(), "{} is a file", parent.display());
    ensure!(
        !is_in_source_tree(&resolved),
        "Choose a folder outside the Beer source tree"
    );
    Ok(path)
}

pub fn data_dir(path: &Path) -> Result<PathBuf> {
    let dir = writable_dir(path)?;
    writable_dir(&dir.join("7952987A"))?;
    Ok(dir)
}

const LAUNCHER_AS_RUNNER: &str =
    "That is the launcher itself (beer-launcher.exe). Select beer.exe instead.";

/// The runner may have any name, but it is never the game's own executable or
/// the launcher. Checks both the saved name and the file it points at.
pub fn validate_runner_target(path: &Path) -> Result<()> {
    let resolved = path.canonicalize().ok();
    check_runner_names(path, resolved.as_deref())
}

fn check_runner_names(path: &Path, resolved: Option<&Path>) -> Result<()> {
    for candidate in std::iter::once(path).chain(resolved) {
        if let Some(name) = candidate.file_name() {
            ensure!(
                !name.eq_ignore_ascii_case(GAME_EXE),
                "That is the game itself ({GAME_EXE}). Select beer.exe instead."
            );
            ensure!(!name.eq_ignore_ascii_case("beer-launcher.exe"), LAUNCHER_AS_RUNNER);
        }
    }
    if let Some(given) = resolved
        && let Ok(current) = env::current_exe().and_then(|p| p.canonicalize())
    {
        ensure!(given != current, LAUNCHER_AS_RUNNER);
    }
    Ok(())
}

pub fn validate_path(key: &str, path: &Path) -> Result<()> {
    match key {
        "gameDir" => {
            ensure!(
                absolute(path)?.join(GAME_EXE).is_file(),
                "Select the folder containing {GAME_EXE}"
            );
        }
        "beerExe" => {
            ensure!(
                absolute(path)?.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
                "Select the Beer executable (beer.exe)"
            );
            validate_runner_target(path)?;
        }
        "dataDir" => {
            data_dir(path)?;
        }
        "cacheDir" => {
            writable_dir(path)?;
        }
        "shaderReplace" => {
            ensure!(
                path.as_os_str().is_empty() || absolute(path)?.is_dir(),
                "Select a shader replacement folder"
            );
        }
        "bindings" | "mfgUnlocker" => {
            let ext = if key == "bindings" { "ini" } else { "dll" };
            ensure!(
                path.as_os_str().is_empty()
                    || (absolute(path)?.is_file()
                        && path
                            .extension()
                            .is_some_and(|given| given.eq_ignore_ascii_case(ext))),
                "Select an existing .{ext} file"
            );
        }
        _ => anyhow::bail!("Unknown path field"),
    }
    Ok(())
}

/// Points `paths` at the core beside the launcher when the saved one is gone.
pub fn migrate_core_exe(paths: &mut Paths, beside: Option<&Path>) -> bool {
    if (paths.beer_exe.as_os_str().is_empty() || !paths.beer_exe.is_file())
        && let Some(dir) = beside
    {
        let beside_beer = dir.join("beer.exe");
        if beside_beer.is_file() {
            paths.beer_exe = beside_beer;
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_install_starts_on_its_tier_and_keeps_existing_settings() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::initial(temp.path());
        config.paths.data_dir = temp.path().join("data");
        let hw = crate::hardware::Hardware::for_test("NVIDIA GeForce RTX 4060", 8 << 30, 12, 16 << 30, (1920, 1080));
        let picked = crate::recommend::recommend(&hw);
        config.start_on_tier(&picked);
        assert_eq!(config.launch.console, "series-s");
        assert_eq!(config.launch.subrender_workers, 6);
        let written = settings::load(&config.paths.data_dir).unwrap();
        assert_eq!(written["texture_detail"], "1 level down");
        assert_eq!(written["ray_reconstruction"], "off");
        // A settings.ini that exists is left as it is.
        let mut again = Config::initial(temp.path());
        again.paths.data_dir = config.paths.data_dir.clone();
        let six = crate::hardware::Hardware::for_test("NVIDIA GeForce RTX 2060", 6 << 30, 8, 16 << 30, (1920, 1080));
        again.start_on_tier(&crate::recommend::recommend(&six));
        assert_eq!(settings::load(&config.paths.data_dir).unwrap()["texture_detail"], "1 level down");
    }

    #[test]
    fn runner_check_uses_both_selected_and_resolved_names() {
        let alias = Path::new("custom-runner.exe");
        let game = Path::new(GAME_EXE);
        let launcher = Path::new("Beer-Launcher.exe");
        assert!(check_runner_names(alias, Some(game)).is_err());
        assert!(check_runner_names(game, Some(alias)).is_err());
        assert!(check_runner_names(alias, Some(launcher)).is_err());
        assert!(check_runner_names(launcher, None).is_err());
        assert!(check_runner_names(alias, Some(Path::new("beer.exe"))).is_ok());
    }

    #[test]
    fn loads_a_config_saved_with_a_utf8_bom() {
        // Windows PowerShell and older Notepad write UTF-8 with a byte order mark.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            "\u{feff}{\"language\":\"de\",\"launch\":{\"console\":\"series-x\"}}",
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.language, "de");
        assert_eq!(loaded.launch.console, "series-x");
    }

    #[test]
    fn ultimate_edition_is_on_by_default_and_turned_on_once_for_old_configs() {
        assert!(LaunchOptions::default().ultimate_edition);
        assert!(!LaunchOptions::default().bonus_pack);
        assert_eq!(Config::default().defaults_revision, DEFAULTS_REVISION);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher-config.json");
        // A 0.9.0 config: no revision, Ultimate Edition saved as off.
        fs::write(&path, r#"{"launch":{"ultimateEdition":false,"bonusPack":false}}"#).unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert!(loaded.launch.ultimate_edition);
        assert!(!loaded.launch.bonus_pack);
        assert_eq!(loaded.defaults_revision, 1);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["defaultsRevision"], 1);
        assert_eq!(saved["launch"]["ultimateEdition"], true);

        // The user's own Off after that is kept.
        let mut config = loaded;
        config.launch.ultimate_edition = false;
        config.save(dir.path()).unwrap();
        assert!(!Config::load(dir.path()).unwrap().launch.ultimate_edition);
        assert!(!Config::load(dir.path()).unwrap().launch.ultimate_edition);

        // A config sent back without the revision is saved with it.
        let mut stale = config.clone();
        stale.defaults_revision = 0;
        stale.save(dir.path()).unwrap();
        let reloaded = Config::load(dir.path()).unwrap();
        assert!(!reloaded.launch.ultimate_edition);
        assert_eq!(reloaded.defaults_revision, 1);
    }

    #[test]
    fn weather_migrates_the_old_switch_and_round_trips_one_choice() {
        for (json, expected) in [
            (r#"{}"#, "game"),
            (r#"{"launch":{}}"#, "game"),
            (r#"{"launch":{"weatherFix":false}}"#, "game"),
            (r#"{"launch":{"weatherFix":true}}"#, "fix"),
            (r#"{"launch":{"weatherFix":"yes"}}"#, "game"),
            (r#"{"launch":{"weatherFix":null}}"#, "game"),
            (r#"{"launch":{"weatherFix":true,"weather":"varied"}}"#, "varied"),
            (r#"{"launch":{"weather":"game","weatherFix":true}}"#, "game"),
        ] {
            let config: Config = serde_json::from_str(json).unwrap();
            assert_eq!(config.launch.weather, expected, "{json}");
        }
        let defaults = LaunchOptions::default();
        assert_eq!(defaults.weather, "game");
        assert_eq!(defaults.weather_variance, "high");
        let mut config = Config::default();
        for choice in WEATHER_CHOICES {
            for variance in WEATHER_VARIANCES {
                config.launch.weather = (*choice).into();
                config.launch.weather_variance = (*variance).into();
                config.validate().unwrap();
                let saved = serde_json::to_value(&config).unwrap();
                assert_eq!(saved["launch"]["weather"], *choice);
                assert_eq!(saved["launch"]["weatherVariance"], *variance);
                assert!(saved["launch"].get("weatherFix").is_none());
                assert_eq!(serde_json::from_value::<Config>(saved).unwrap(), config);
            }
        }
        config.launch.weather = "storm".into();
        assert_eq!(config.validate().unwrap_err().to_string(), "Choose a weather mode");
        config.launch.weather = "game".into();
        config.launch.weather_variance = "wild".into();
        assert_eq!(config.validate().unwrap_err().to_string(), "Choose a weather variety");
    }

    #[test]
    fn loading_replaces_unknown_weather_and_corner_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher-config.json");
        fs::write(&path, r#"{"launch":{"weather":"storm","weatherVariance":"wild","perfCorner":"middle"}}"#).unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.weather, "game");
        assert_eq!(loaded.launch.weather_variance, "high");
        assert_eq!(loaded.launch.perf_corner, "top-left");
        loaded.validate().unwrap();
        fs::write(&path, r#"{"launch":{"weatherFix":true}}"#).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap().launch.weather, "fix");
    }

    #[test]
    fn the_trainer_is_off_by_default_and_for_configs_without_it() {
        let defaults = LaunchOptions::default();
        assert!(!defaults.trainer);
        assert_eq!((defaults.trainer_menu_key.as_str(), defaults.trainer_list_key.as_str()), ("U", "H"));
        let old: LaunchOptions = serde_json::from_str(r#"{"input":"keyboard","trueKeys":true}"#).unwrap();
        assert!(!old.trainer);
        assert_eq!(old.trainer_menu_key, "U");
        let on: LaunchOptions = serde_json::from_str(r#"{"trainer":true,"trainerMenuKey":"F2"}"#).unwrap();
        assert!(on.trainer);
        assert_eq!(on.trainer_menu_key, "F2");
        let json = serde_json::to_value(&on).unwrap();
        assert_eq!((json["trainer"].clone(), json["trainerListKey"].clone()), (true.into(), "H".into()));
        let mut config = Config::default();
        config.launch = on;
        config.validate().unwrap();
        for bad in [String::new(), "a\nb".into(), "x=y".into(), "K".repeat(33)] {
            config.launch.trainer_menu_key = bad.clone();
            assert!(config.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn true_keys_is_off_by_default_and_for_configs_without_it() {
        assert!(!LaunchOptions::default().true_keys);
        let old: LaunchOptions = serde_json::from_str(r#"{"input":"keyboard"}"#).unwrap();
        assert!(!old.true_keys);
        let on: LaunchOptions = serde_json::from_str(r#"{"trueKeys":true}"#).unwrap();
        assert!(on.true_keys);
        assert_eq!(serde_json::to_value(&on).unwrap()["trueKeys"], true);
    }

    #[test]
    fn fps_counter_corner_defaults_to_top_left_and_validates() {
        let mut config = Config::default();
        assert_eq!(config.launch.perf_corner, "top-left");
        for corner in PERF_CORNERS {
            config.launch.perf_corner = (*corner).into();
            config.validate().unwrap();
            let saved = serde_json::to_value(&config).unwrap();
            assert_eq!(saved["launch"]["perfCorner"], *corner);
        }
        config.launch.perf_corner = "middle".into();
        assert_eq!(config.validate().unwrap_err().to_string(), "Choose an FPS counter position");
    }

    #[test]
    fn dlss_int8_defaults_to_off_and_validates_modes() {
        let mut config: Config =
            serde_json::from_str(r#"{"launch": {"dlssPreset": "K"}}"#).unwrap();
        assert_eq!(config.launch.dlss_int8, "off");
        for mode in [
            "off",
            "auto-precision",
            "auto-performance",
            "m-int8",
            "m-perf",
            "l-int8",
            "l-perf",
        ] {
            config.launch.dlss_int8 = mode.into();
            config.validate().unwrap();
        }
        config.launch.dlss_int8 = "unsupported".into();
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "Choose a supported DLSS INT8 mode"
        );
    }

    #[test]
    fn launcher_language_follows_windows_unless_explicitly_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher-config.json");
        for (json, expected) in [
            ("{}", "auto"),
            (r#"{"language":"en"}"#, "en"),
            (r#"{"language":"ar"}"#, "ar"),
            (r#"{"language":"unknown"}"#, "auto"),
        ] {
            fs::write(&path, json).unwrap();
            let config = Config::load(dir.path()).unwrap();
            assert_eq!(config.language, expected);
            assert_eq!(config.launch.game_language, "auto");
            config.validate().unwrap();
        }
    }

    #[test]
    fn migrates_legacy_rt_off_to_hardware() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r#"{"launch": {"rt": "off"}}"#,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.rt, "hardware");
    }

    #[test]
    fn finds_the_core_beside_the_launcher_when_the_saved_one_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("beer.exe");
        fs::write(&core, b"new").unwrap();
        let mut paths = Paths {
            beer_exe: dir.path().join("missing").join("beer.exe"),
            ..Paths::default()
        };
        assert!(migrate_core_exe(&mut paths, Some(dir.path())));
        assert_eq!(paths.beer_exe, core);
        assert!(!migrate_core_exe(&mut paths, Some(dir.path())));
    }

    #[test]
    fn config_round_trips_paths_launch_and_palette() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::initial(dir.path());
        config.launch.resolution = "2560x1440".into();
        config.launch.card_budget = Some(6144);
        config.theme.preset = "paper".into();
        config
            .theme
            .colors
            .insert("accent".into(), "#333333".into());
        config.save(dir.path()).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), config);
        config
            .theme
            .colors
            .insert("accent".into(), "#xyzxyz".into());
        assert!(config.save(dir.path()).is_err());
        assert_eq!(
            Config::load(dir.path()).unwrap().theme.colors["accent"],
            "#333333"
        );
    }
}
