use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::settings;

pub const ACTION_KEYS: &[&str] = &[
    "MoveUp",
    "MoveDown",
    "MoveLeft",
    "MoveRight",
    "Sprint",
    "RT",
    "LT",
    "A",
    "B",
    "X",
    "Y",
    "LB",
    "RB",
    "LS",
    "RS",
    "Menu",
    "View",
    "DpadUp",
    "DpadDown",
    "DpadLeft",
    "DpadRight",
    "Headlights",
    "QuickThrow",
    "SwitchShoulder",
    "Dive",
    "VehicleAim",
    "Handbrake",
    "Horn",
    "AircraftYawLeft",
    "AircraftYawRight",
    "Focus",
    "RightStickMouse",
    "LookUp",
    "LookDown",
    "LookLeft",
    "LookRight",
    "MenuConfirm",
    "SimpleA",
    "SimpleB",
    "SimpleX",
    "SimpleY",
    "SimpleLB",
    "SimpleRB",
    "SimpleLT",
    "SimpleRT",
    "SimpleLS",
    "SimpleRS",
    "SimpleMenu",
    "SimpleView",
    "SimpleDpadUp",
    "SimpleDpadDown",
    "SimpleDpadLeft",
    "SimpleDpadRight",
    "SimpleMoveUp",
    "SimpleMoveDown",
    "SimpleMoveLeft",
    "SimpleMoveRight",
    "SimpleLookUp",
    "SimpleLookDown",
    "SimpleLookLeft",
    "SimpleLookRight",
];

/// The Simple key style's rows: one per pad button, read only in that style
/// (`KeyStyle = simple`). A row the file leaves out has its default keys.
pub const SIMPLE_ACTIONS: &[(&str, &[&str])] = &[
    ("SimpleA", &["Enter", "Space"]),
    ("SimpleB", &["Backspace"]),
    ("SimpleX", &["X"]),
    ("SimpleY", &["Y"]),
    ("SimpleLB", &["Q"]),
    ("SimpleRB", &["E"]),
    ("SimpleLT", &["Z", "Mouse2"]),
    ("SimpleRT", &["C", "Mouse1"]),
    ("SimpleLS", &["F", "Shift"]),
    ("SimpleRS", &["H", "Mouse3"]),
    ("SimpleMenu", &["Esc"]),
    ("SimpleView", &["Tab"]),
    ("SimpleDpadUp", &["Up"]),
    ("SimpleDpadDown", &["Down"]),
    ("SimpleDpadLeft", &["Left"]),
    ("SimpleDpadRight", &["Right"]),
    ("SimpleMoveUp", &["W"]),
    ("SimpleMoveDown", &["S"]),
    ("SimpleMoveLeft", &["A"]),
    ("SimpleMoveRight", &["D"]),
    ("SimpleLookUp", &["I"]),
    ("SimpleLookDown", &["K"]),
    ("SimpleLookLeft", &["J"]),
    ("SimpleLookRight", &["L"]),
];

fn is_simple(action: &str) -> bool {
    SIMPLE_ACTIONS.iter().any(|(name, _)| *name == action)
}

/// Actions the game reads one key for: given a list, it takes the first.
pub const ONE_KEY_ACTIONS: &[&str] = &[
    "Headlights",
    "QuickThrow",
    "SwitchShoulder",
    "Dive",
    "VehicleAim",
    "Handbrake",
    "Horn",
    "AircraftYawLeft",
    "AircraftYawRight",
    "RightStickMouse",
];

/// Newer native/vehicle/minigame action keys whose defaults are filled in when
/// loading an older `bindings.ini` that didn't mention them at all.
const BACKFILL_ACTIONS: &[&str] = &[
    "Headlights",
    "QuickThrow",
    "SwitchShoulder",
    "Dive",
    "VehicleAim",
    "Handbrake",
    "AircraftYawLeft",
    "AircraftYawRight",
    "Focus",
    "RightStickMouse",
];

/// The file the Controls tab loaded, and its contents' SHA-256: a save or
/// reset is refused when the file in use is another one or has changed since.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub path: PathBuf,
    /// `None` for a missing file (not the same as an empty one).
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingsPayload {
    pub source: Source,
    /// `None` when the file cannot be read as bindings (see `error`); Reset can still repair it.
    pub bindings: Option<Bindings>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Bindings {
    /// The Keybinds tab has no master switch. Preserve the user's INI setting.
    pub enabled: bool,
    pub sensitivity: f32,
    pub native_aim: bool,
    pub aim_sensitivity: f32,
    pub invert_y: bool,
    pub menu_mouse: bool,
    pub prompts: String,
    pub keyboard_driving: bool,
    pub vehicle_auto_center: String,
    pub native_actions: bool,
    pub wheel_weapon_switch: bool,
    /// Through a scope the wheel zooms instead (`WheelZoom`).
    pub wheel_zoom: bool,
    pub sprint_mode: String,
    /// `smart` (the keys by where the player is, for the game's Classic
    /// scheme) or `simple` (the Simple rows: each key is one pad button).
    pub key_style: String,
    pub keys: BTreeMap<String, Vec<String>>,
}

impl Default for Bindings {
    fn default() -> Self {
        let mut keys = BTreeMap::new();
        for &(action, list) in [
            ("MoveUp", &["W"][..]),
            ("MoveDown", &["S"][..]),
            ("MoveLeft", &["A"][..]),
            ("MoveRight", &["D"][..]),
            // Default is empty because A = Shift, Enter maps Shift directly to
            // Run/Sprint on the game's Classic scheme without crouching.
            ("Sprint", &[][..]),
            ("RT", &["Mouse1"][..]),
            ("LT", &["Mouse2"][..]),
            ("A", &["Shift", "Enter"][..]),
            ("B", &["R", "Backspace"][..]),
            ("X", &["Space", "X"][..]),
            ("Y", &["F"][..]),
            ("LB", &["Tab"][..]),
            ("RB", &["Q", "Mouse5"][..]),
            ("LS", &["Ctrl"][..]),
            ("RS", &["C", "Mouse3"][..]),
            ("Menu", &["Esc"][..]),
            ("View", &["V"][..]),
            ("DpadUp", &["Up"][..]),
            ("DpadDown", &["Down"][..]),
            ("DpadLeft", &["Left"][..]),
            ("DpadRight", &["E", "Right"][..]),
            ("Headlights", &["H"][..]),
            ("QuickThrow", &["G"][..]),
            ("SwitchShoulder", &["X"][..]),
            ("Dive", &["Ctrl"][..]),
            ("VehicleAim", &["Mouse2"][..]),
            ("Handbrake", &["Space"][..]),
            ("Horn", &[][..]),
            ("AircraftYawLeft", &["Q"][..]),
            ("AircraftYawRight", &["E"][..]),
            ("Focus", &["CapsLock", "Mouse4"][..]),
            ("RightStickMouse", &["Alt"][..]),
            ("LookUp", &["I"][..]),
            ("LookDown", &["K"][..]),
            ("LookLeft", &["J"][..]),
            ("LookRight", &["L"][..]),
            ("MenuConfirm", &[][..]),
        ]
        .iter()
        .chain(SIMPLE_ACTIONS)
        {
            keys.insert(
                action.to_owned(),
                list.iter().map(|s| (*s).to_owned()).collect(),
            );
        }
        Self {
            enabled: true,
            sensitivity: 0.135,
            native_aim: true,
            aim_sensitivity: 0.0015,
            invert_y: false,
            menu_mouse: true,
            prompts: "auto".to_owned(),
            keyboard_driving: true,
            vehicle_auto_center: "auto".to_owned(),
            native_actions: true,
            wheel_weapon_switch: true,
            wheel_zoom: true,
            sprint_mode: "tap".to_owned(),
            key_style: "smart".to_owned(),
            keys,
        }
    }
}

const FILE: &str = "bindings.ini";
/// The error of a save or reset whose file changed after it was loaded.
pub const CHANGED: &str = "bindings-changed";

/// The default file: the game folder's, unless only the data folder has one
/// (Play makes it there when the game folder cannot take it). Once made there it
/// stays in use, even after the game folder can be written; a file in the game
/// folder still comes first.
fn default_path(game_dir: &Path, data_dir: &Path) -> PathBuf {
    let in_game = game_dir.join(FILE);
    if data_dir.as_os_str().is_empty() {
        return in_game;
    }
    let in_data = data_dir.join(FILE);
    match fs::metadata(&in_game) {
        // A folder by that name blocks both reading and making the file.
        Ok(meta) if meta.is_dir() => in_data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && in_data.is_file() => in_data,
        _ => in_game,
    }
}

/// Whether the file chosen in Settings is the one to use. A moved install can
/// leave a stale chosen path: only a file confirmed missing falls back, as Play
/// does; any other access error is reported by the caller.
pub fn use_configured(bindings: &Path) -> bool {
    !bindings.as_os_str().is_empty() && !matches!(bindings.try_exists(), Ok(false))
}

/// The bindings file Play uses, and the Controls tab edits.
pub fn resolve_path(bindings: &Path, game_dir: &Path, data_dir: &Path, base: &Path) -> PathBuf {
    if use_configured(bindings) {
        return bindings.to_owned();
    }
    if !game_dir.as_os_str().is_empty() {
        return default_path(game_dir, data_dir);
    }
    base.join(FILE)
}

/// Writes the resolved file with `write`. Play, Save and Reset fall back to the
/// data folder only when making a missing default file in the game folder
/// fails; an explicit path, a validation error or an existing file's error is
/// never redirected. With `expected`, the resolved file must be the one loaded.
pub fn write_resolved<T>(
    bindings: &Path,
    game_dir: &Path,
    data_dir: &Path,
    base: &Path,
    expected: Option<&Source>,
    write: impl Fn(&Path) -> Result<T>,
) -> Result<T> {
    let target = resolve_path(bindings, game_dir, data_dir, base);
    if let Some(source) = expected {
        ensure!(target == source.path, CHANGED);
    }
    let error = match write(&target) {
        Ok(payload) => return Ok(payload),
        Err(error) => error,
    };
    let default_in_game = !use_configured(bindings)
        && !game_dir.as_os_str().is_empty()
        && !data_dir.as_os_str().is_empty()
        && target == game_dir.join(FILE)
        && expected.is_none_or(|source| source.digest.is_none());
    let fallback = data_dir.join(FILE);
    if !default_in_game
        || fallback == target
        || !error.chain().any(|cause| cause.is::<std::io::Error>())
        || !matches!(target.try_exists(), Ok(false))
    {
        return Err(error);
    }
    // A fallback made meanwhile is never overwritten with the old draft.
    write(&fallback).map_err(|second| if second.to_string() == CHANGED { second } else { error })
}

fn parse_flag(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn is_unbound(input: &str) -> bool {
    matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "" | "none" | "unbound" | "off"
    )
}

fn normalize_sprint_mode(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "click" => Some("click"),
        "hold" | "holdls" => Some("hold"),
        "tap" | "tapa" => Some("tap"),
        "holda" => Some("holda"),
        _ => None,
    }
}

fn normalize_key_style(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "smart" | "classic" => Some("smart"),
        "simple" | "plain" | "pad" => Some("simple"),
        _ => None,
    }
}

fn normalize_prompts(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "auto" => Some("auto"),
        "keys" | "keycaps" | "keyboard" | "kb" => Some("keys"),
        "xbox" => Some("xbox"),
        "playstation" | "ps" | "dualsense" => Some("playstation"),
        _ => None,
    }
}

fn normalize_auto_center(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "auto" | "delay" | "pc" => Some("auto"),
        "0" | "off" | "false" | "no" | "never" => Some("off"),
        "1" | "on" | "true" | "yes" | "stock" => Some("on"),
        _ => None,
    }
}

pub fn normalize_key(token: &str) -> Result<String> {
    let trimmed = token.trim();
    ensure!(!trimmed.is_empty(), "Key binding cannot be empty");
    let upper = trimmed.to_ascii_uppercase();
    if upper.len() == 1 && upper.as_bytes()[0].is_ascii_alphanumeric() {
        return Ok(upper);
    }
    if let Some(hex) = upper.strip_prefix("0X") {
        let code = u8::from_str_radix(hex, 16)
            .with_context(|| format!("Invalid hex virtual key code: {trimmed}"))?;
        ensure!(
            code > 0 && code < 255,
            "Virtual key code must be between 0x01 and 0xFE: {trimmed}"
        );
        return Ok(format!("0x{code:02X}"));
    }
    if let Some(rest) = upper.strip_prefix('F')
        && let Ok(n) = rest.parse::<u8>()
        && (1..=12).contains(&n)
    {
        return Ok(format!("F{n}"));
    }
    if let Some(rest) = upper.strip_prefix("NUMPAD").or_else(|| upper.strip_prefix("NUM"))
        && rest.len() == 1
        && rest.as_bytes()[0].is_ascii_digit()
    {
        return Ok(format!("Num{rest}"));
    }
    // The game's punctuation names (it writes them when a key is rebound in
    // game, F10): kept as virtual key codes, as the Controls tab records them.
    if let Some(code) = punctuation_vk(&upper) {
        return Ok(format!("0x{code:02X}"));
    }
    // Every name the game reads (crates/beer-hle gameinput/mnk.rs `key`).
    let named = match upper.as_str() {
        "MOUSE1" | "LMB" | "LEFTMOUSE" => "Mouse1",
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => "Mouse2",
        "MOUSE3" | "MMB" => "Mouse3",
        "MOUSE4" | "MB4" | "XBUTTON1" => "Mouse4",
        "MOUSE5" | "MB5" | "XBUTTON2" => "Mouse5",
        "WHEELUP" => "WheelUp",
        "WHEELDOWN" => "WheelDown",
        "BACKSPACE" | "BKSP" | "BACK" => "Backspace",
        "TAB" => "Tab",
        "ENTER" | "RETURN" => "Enter",
        "SHIFT" => "Shift",
        "LSHIFT" | "LEFT_SHIFT" | "LEFTSHIFT" => "LShift",
        "RSHIFT" | "RIGHT_SHIFT" | "RIGHTSHIFT" => "RShift",
        "CTRL" | "CONTROL" => "Ctrl",
        "LCTRL" | "LCONTROL" | "LEFT_CTRL" | "LEFTCTRL" => "LCtrl",
        "RCTRL" | "RCONTROL" | "RIGHT_CTRL" | "RIGHTCTRL" => "RCtrl",
        "ALT" | "MENU" => "Alt",
        "LALT" | "LMENU" | "LEFT_ALT" | "LEFTALT" => "LAlt",
        "RALT" | "RMENU" | "RIGHT_ALT" | "RIGHTALT" => "RAlt",
        "CAPSLOCK" | "CAPS" => "CapsLock",
        "ESC" | "ESCAPE" => "Esc",
        "SPACE" | "SPACEBAR" => "Space",
        "PAGEUP" | "PGUP" => "PageUp",
        "PAGEDOWN" | "PGDN" => "PageDown",
        "END" => "End",
        "HOME" => "Home",
        "INSERT" | "INS" => "Insert",
        "DELETE" | "DEL" => "Delete",
        "LEFT" | "ARROW_LEFT" => "Left",
        "UP" | "ARROW_UP" => "Up",
        "RIGHT" | "ARROW_RIGHT" => "Right",
        "DOWN" | "ARROW_DOWN" => "Down",
        _ => bail!("Unsupported key binding: {trimmed}"),
    };
    Ok(named.to_owned())
}

/// The virtual key code of a punctuation key by the game's name for it.
fn punctuation_vk(upper: &str) -> Option<u8> {
    Some(match upper {
        "SEMICOLON" => 0xBA,
        "EQUALS" | "PLUS" => 0xBB,
        "COMMA" => 0xBC,
        "MINUS" => 0xBD,
        "PERIOD" | "DOT" => 0xBE,
        "SLASH" => 0xBF,
        "GRAVE" | "TILDE" => 0xC0,
        "LBRACKET" => 0xDB,
        "BACKSLASH" => 0xDC,
        "RBRACKET" => 0xDD,
        "QUOTE" | "APOSTROPHE" => 0xDE,
        _ => return None,
    })
}

/// Older action names the game still reads.
const ACTION_ALIASES: &[(&str, &str)] = &[
    ("quick_throw", "QuickThrow"),
    ("switch_shoulder", "SwitchShoulder"),
    ("vehicle_aim", "VehicleAim"),
    ("aircraft_yaw_left", "AircraftYawLeft"),
    ("YawLeft", "AircraftYawLeft"),
    ("aircraft_yaw_right", "AircraftYawRight"),
    ("YawRight", "AircraftYawRight"),
    ("right_stick_mouse", "RightStickMouse"),
    ("menu_confirm", "MenuConfirm"),
];

fn canonical_action(name: &str) -> Option<&'static str> {
    ACTION_KEYS
        .iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(name))
        .or_else(|| {
            ACTION_ALIASES
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
                .map(|&(_, action)| action)
        })
}

pub fn parse(text: &str) -> Result<Bindings> {
    parse_with_extras(text, |_| {})
}

fn parse_with_extras(text: &str, mut keep: impl FnMut(&str)) -> Result<Bindings> {
    let defaults = Bindings::default();
    let mut b = Bindings {
        enabled: defaults.enabled,
        sensitivity: 0.135,
        native_aim: true,
        aim_sensitivity: 0.0015,
        invert_y: false,
        menu_mouse: true,
        prompts: defaults.prompts.clone(),
        keyboard_driving: defaults.keyboard_driving,
        vehicle_auto_center: defaults.vehicle_auto_center.clone(),
        native_actions: defaults.native_actions,
        wheel_weapon_switch: defaults.wheel_weapon_switch,
        wheel_zoom: defaults.wheel_zoom,
        // The game's own default when the file leaves it out.
        sprint_mode: defaults.sprint_mode.clone(),
        key_style: defaults.key_style.clone(),
        keys: ACTION_KEYS
            .iter()
            .map(|&k| (k.to_owned(), Vec::new()))
            .collect(),
    };
    let mut seen_actions = std::collections::HashSet::<&'static str>::new();
    for (idx, raw_line) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            keep(raw_line);
            continue;
        }
        let line_no = idx + 1;
        let Some((lhs, rhs)) = line.split_once('=') else {
            bail!("bindings.ini line {line_no}: expected Key = Value");
        };
        let key = lhs.trim();
        let val = rhs.trim();
        if key.eq_ignore_ascii_case("Enabled") {
            b.enabled = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid Enabled"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("Sensitivity") {
            let parsed: f32 = val
                .parse()
                .ok()
                .filter(|v: &f32| v.is_finite() && *v > 0.0)
                .with_context(|| format!("bindings.ini line {line_no}: invalid Sensitivity"))?;
            b.sensitivity = parsed;
            continue;
        }
        if key.eq_ignore_ascii_case("AimSensitivity") || key.eq_ignore_ascii_case("MouseSensitivity") {
            let parsed: f32 = val
                .parse()
                .ok()
                .filter(|v: &f32| v.is_finite() && *v > 0.0)
                .with_context(|| format!("bindings.ini line {line_no}: invalid AimSensitivity"))?;
            b.aim_sensitivity = parsed;
            continue;
        }
        if key.eq_ignore_ascii_case("NativeAim") {
            b.native_aim = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid NativeAim"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("InvertY") {
            b.invert_y = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid InvertY"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("MenuMouse") {
            b.menu_mouse = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid MenuMouse"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("Prompts") {
            b.prompts = normalize_prompts(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid Prompts"))?
                .to_owned();
            continue;
        }
        if key.eq_ignore_ascii_case("KeyboardDriving") || key.eq_ignore_ascii_case("keyboard_driving") {
            b.keyboard_driving = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid KeyboardDriving"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("VehicleAutoCenter") || key.eq_ignore_ascii_case("vehicle_auto_center") {
            b.vehicle_auto_center = normalize_auto_center(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid VehicleAutoCenter"))?
                .to_owned();
            continue;
        }
        if key.eq_ignore_ascii_case("NativeActions") || key.eq_ignore_ascii_case("native_actions") {
            b.native_actions = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid NativeActions"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("WheelWeaponSwitch") || key.eq_ignore_ascii_case("wheel_weapon_switch") {
            b.wheel_weapon_switch = parse_flag(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid WheelWeaponSwitch"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("WheelZoom") || key.eq_ignore_ascii_case("wheel_zoom") {
            b.wheel_zoom = parse_flag(val).with_context(|| format!("bindings.ini line {line_no}: invalid WheelZoom"))?;
            continue;
        }
        if key.eq_ignore_ascii_case("KeyStyle") || key.eq_ignore_ascii_case("key_style") {
            b.key_style = normalize_key_style(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid KeyStyle"))?
                .to_owned();
            continue;
        }
        if key.eq_ignore_ascii_case("SprintMode") {
            b.sprint_mode = normalize_sprint_mode(val)
                .with_context(|| format!("bindings.ini line {line_no}: invalid SprintMode"))?
                .to_owned();
            continue;
        }
        // The game skips unknown settings. Keep them for newer versions and mods.
        let Some(action) = canonical_action(key) else {
            keep(raw_line);
            continue;
        };
        seen_actions.insert(action);
        let entry = b.keys.entry(action.to_owned()).or_default();
        // The game uses the last assignment for single-key actions. Combining
        // an alias with its replacement would produce an unreadable key list.
        if ONE_KEY_ACTIONS.contains(&action) {
            entry.clear();
        }
        // The game adds the keys of every row of a button, axis, Sprint or
        // Focus: an unbound row adds nothing and removes nothing.
        if is_unbound(val) {
            continue;
        }
        for part in val.split(',') {
            if is_unbound(part) {
                continue;
            }
            let norm = normalize_key(part)
                .with_context(|| format!("bindings.ini line {line_no}: invalid key"))?;
            if !entry.iter().any(|k| k.eq_ignore_ascii_case(&norm)) {
                entry.push(norm);
            }
        }
        if ONE_KEY_ACTIONS.contains(&action) {
            entry.truncate(1);
        }
    }
    // Backfill newly added native/vehicle/minigame action defaults when reading
    // an older bindings.ini that never specified them.
    // The game reads a missing Focus line as CapsLock alone. Never add the
    // default file's Mouse4 to Focus when the file gives it to another action.
    let focus_mouse_taken = b
        .keys
        .iter()
        .filter(|(action, _)| !is_simple(action))
        .flat_map(|(_, keys)| keys)
        .any(|key| key == "Mouse4" || key == "0x05");
    for &action in BACKFILL_ACTIONS.iter().chain(SIMPLE_ACTIONS.iter().map(|(name, _)| name)) {
        if !seen_actions.contains(action)
            && let Some(def_keys) = defaults.keys.get(action)
        {
            let mut keys = def_keys.clone();
            if action == "Focus" && focus_mouse_taken {
                keys.retain(|key| key != "Mouse4");
            }
            b.keys.insert(action.to_owned(), keys);
        }
    }
    Ok(b)
}

pub fn validate_and_normalize(mut b: Bindings) -> Result<Bindings> {
    ensure!(
        b.sensitivity.is_finite() && (0.005..=5.0).contains(&b.sensitivity),
        "Stick sensitivity must be between 0.005 and 5.0"
    );
    ensure!(
        b.aim_sensitivity.is_finite() && (0.00005..=0.05).contains(&b.aim_sensitivity),
        "1:1 Aim sensitivity must be between 0.00005 and 0.05"
    );
    b.sprint_mode = normalize_sprint_mode(&b.sprint_mode)
        .context("Sprint mode must be click, hold, tap, or holda")?
        .to_owned();
    b.prompts = normalize_prompts(&b.prompts)
        .context("Prompts must be auto, keys, xbox, or playstation")?
        .to_owned();
    b.vehicle_auto_center = normalize_auto_center(&b.vehicle_auto_center)
        .context("Vehicle auto-center must be auto, off, or on")?
        .to_owned();
    b.key_style = normalize_key_style(&b.key_style)
        .context("Key style must be smart or simple")?
        .to_owned();

    let mut normalized_keys: BTreeMap<String, Vec<String>> = ACTION_KEYS
        .iter()
        .map(|&k| (k.to_owned(), Vec::new()))
        .collect();
    for (action, list) in b.keys {
        let Some(canon) = canonical_action(&action) else {
            bail!("Unknown keybind action '{action}'");
        };
        let mut out = Vec::new();
        for token in list {
            if is_unbound(&token) {
                continue;
            }
            let norm = normalize_key(&token)?;
            if !out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&norm))
            {
                out.push(norm);
            }
        }
        if ONE_KEY_ACTIONS.contains(&canon) {
            out.truncate(1);
        }
        normalized_keys.insert(canon.to_owned(), out);
    }
    b.keys = normalized_keys;
    Ok(b)
}

pub fn format_ini(b: &Bindings) -> String {
    let mut out = String::new();
    out.push_str("# Edit while the game is closed, or live via F10 -> Controls.\n");
    out.push_str("# Multiple keys for one button are separated by commas. Mouse1 = left, Mouse2 = right.\n");
    out.push_str("# A-Z, 0-9, named keys (CapsLock, Shift, Ctrl, Alt, Mouse1..5, WheelUp/WheelDown, F1..F12,\n");
    out.push_str("# Num0..Num9, Arrows), or Windows virtual key codes such as 0xA2.\n");
    out.push_str("# Live hotkeys: F5 = on-foot mode, F6 = cursor lock, F7 = first-person, F8 = auto-center, [/] = AimSensitivity\n");
    out.push_str("# Enabled = 0 disables Beer's mouse and keyboard input.\n");
    out.push_str(&format!("Enabled = {}\n", u8::from(b.enabled)));
    out.push_str("# KeyStyle = smart: the keys by where you are, for the game's Classic controller scheme.\n");
    out.push_str("# KeyStyle = simple: the Simple rows at the end, one per pad button, for any scheme.\n");
    out.push_str(&format!("KeyStyle = {}\n", b.key_style));
    out.push_str(&format!("Sensitivity = {}\n", b.sensitivity));
    out.push_str(&format!("NativeAim = {}\n", u8::from(b.native_aim)));
    out.push_str(&format!("AimSensitivity = {}\n", b.aim_sensitivity));
    out.push_str(&format!("InvertY = {}\n", u8::from(b.invert_y)));
    out.push_str(&format!("MenuMouse = {}\n", u8::from(b.menu_mouse)));
    out.push_str(&format!("Prompts = {}\n", b.prompts));
    out.push_str(&format!("KeyboardDriving = {}\n", u8::from(b.keyboard_driving)));
    out.push_str(&format!("VehicleAutoCenter = {}\n", b.vehicle_auto_center));
    out.push_str(&format!("NativeActions = {}\n", u8::from(b.native_actions)));
    out.push_str(&format!("WheelWeaponSwitch = {}\n", u8::from(b.wheel_weapon_switch)));
    out.push_str(&format!("WheelZoom = {}\n", u8::from(b.wheel_zoom)));

    let write_action = |out: &mut String, action: &str, write_none: bool| {
        if let Some(list) = b.keys.get(action)
            && !list.is_empty()
        {
            out.push_str(&format!("{action} = {}\n", list.join(", ")));
        } else if write_none {
            out.push_str(&format!("{action} = none\n"));
        }
    };

    for action in [
        "Headlights",
        "QuickThrow",
        "SwitchShoulder",
        "Dive",
        "VehicleAim",
        "Handbrake",
        "Horn",
        "AircraftYawLeft",
        "AircraftYawRight",
        "Focus",
        "RightStickMouse",
    ] {
        write_action(&mut out, action, true);
    }

    for action in ["MoveUp", "MoveDown", "MoveLeft", "MoveRight"] {
        write_action(&mut out, action, false);
    }
    write_action(&mut out, "Sprint", true);
    out.push_str(&format!("SprintMode = {}\n", b.sprint_mode));
    for action in [
        "RT",
        "LT",
        "A",
        "B",
        "X",
        "Y",
        "LB",
        "RB",
        "LS",
        "RS",
        "Menu",
        "View",
        "DpadUp",
        "DpadDown",
        "DpadLeft",
        "DpadRight",
        "LookUp",
        "LookDown",
        "LookLeft",
        "LookRight",
    ] {
        write_action(&mut out, action, false);
    }
    out.push_str("# Keys that only confirm (A) while a game menu or the map is open, such as Space.\n");
    write_action(&mut out, "MenuConfirm", true);
    out.push_str("# The Simple style's keys: each row is one pad button, everywhere.\n");
    for (action, _) in SIMPLE_ACTIONS {
        // A row left out would read as its default keys.
        write_action(&mut out, action, true);
    }
    out
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub fn load(path: &Path) -> Result<BindingsPayload> {
    let original = read(path)?;
    let source = Source {
        path: path.to_owned(),
        digest: original.as_deref().map(digest),
    };
    // A file that does not parse still has a revision, so Reset can repair it
    // without overwriting a later edit.
    Ok(match original.as_deref().map(parse).transpose() {
        Ok(bindings) => BindingsPayload { source, bindings: Some(bindings.unwrap_or_default()), error: None },
        Err(error) => BindingsPayload { source, bindings: None, error: Some(format!("{error:#}")) },
    })
}

/// Saves `bindings`, or with `None` resets to the defaults, over exactly the
/// file the Controls tab loaded (`expected`). A missing file is made, but
/// never over one that appeared meanwhile.
pub fn edit(path: &Path, expected: &Source, bindings: Option<Bindings>) -> Result<BindingsPayload> {
    let original = read(path)?;
    ensure!(original.as_deref().map(digest) == expected.digest, CHANGED);
    let original = original.as_deref().unwrap_or_default();
    // Preserve sections and unknown assignments from disk without exposing
    // arbitrary INI lines as writable fields in the frontend payload.
    let mut extras = String::new();
    let clean = if let Some(bindings) = bindings {
        let mut clean = validate_and_normalize(bindings)?;
        if !original.is_empty() {
            // The user may have edited the switch while the Keybinds tab was open.
            clean.enabled = parse_with_extras(original, |line| {
                extras.push_str(line);
                extras.push('\n');
            })?
            .enabled;
        }
        clean
    } else {
        // Reset restores the default keybinds but keeps the on-disk `Enabled`
        // switch (even when the rest does not parse): the Keybinds tab neither
        // shows nor owns it, so a reset must not turn Beer's mouse and keyboard
        // back on for users of another input tool.
        // The key style is the player's choice of layout, not a binding: kept too.
        let mut defaults = Bindings::default();
        if let Some(enabled) = scan_enabled(original) {
            defaults.enabled = enabled;
        }
        if let Some(style) = scan_key_style(original) {
            defaults.key_style = style.to_owned();
        }
        defaults
    };
    write_bindings(path, clean, &extras, expected.digest.as_deref())
}

/// Makes the default file at `path`, never over an existing one.
pub fn create_defaults(path: &Path) -> Result<()> {
    write_bindings(path, Bindings::default(), "", None).map(|_| ())
}

fn write_bindings(path: &Path, clean: Bindings, extras: &str, expected: Option<&str>) -> Result<BindingsPayload> {
    let mut ini = format_ini(&clean);
    ini.push_str(extras);
    let staged = settings::stage_write(path, ini.as_bytes())?;
    if let Some(expected) = expected {
        // F10 writes from another process, outside the launcher's settings
        // lock: looked at again before each try of the replace.
        settings::persist(staged, path, || {
            ensure!(read(path)?.as_deref().map(digest).as_deref() == Some(expected), CHANGED);
            Ok(())
        })?;
    } else if let Err(error) = staged.persist_noclobber(path) {
        ensure!(error.error.kind() != std::io::ErrorKind::AlreadyExists && !path.is_file(), CHANGED);
        return Err(error).with_context(|| format!("Creating {}", path.display()));
    }
    Ok(BindingsPayload {
        source: Source { path: path.to_owned(), digest: Some(digest(&ini)) },
        bindings: Some(clean),
        error: None,
    })
}

/// Lenient read of the `Enabled` switch (last valid line wins, like `parse`),
/// so a reset keeps it even when the rest of the file no longer parses.
fn scan_enabled(text: &str) -> Option<bool> {
    text.trim_start_matches('\u{FEFF}').lines().rev().find_map(|raw| {
        let (key, val) = raw.split('#').next().unwrap_or("").split_once('=')?;
        if key.trim().eq_ignore_ascii_case("Enabled") {
            parse_flag(val)
        } else {
            None
        }
    })
}

/// Lenient read of `KeyStyle` (last valid line wins, like `parse`).
fn scan_key_style(text: &str) -> Option<&'static str> {
    text.trim_start_matches('\u{FEFF}').lines().rev().find_map(|raw| {
        let (key, val) = raw.split('#').next().unwrap_or("").split_once('=')?;
        let key = key.trim();
        if key.eq_ignore_ascii_case("KeyStyle") || key.eq_ignore_ascii_case("key_style") {
            normalize_key_style(val)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_style_rows_are_read_written_and_back_filled() {
        // A file from before the style: smart, with the Simple rows' defaults.
        let old = parse("A = Shift, Enter\nX = Space, X\n").unwrap();
        assert_eq!(old.key_style, "smart");
        assert_eq!(old.keys["SimpleA"], ["Enter", "Space"]);
        assert_eq!(old.keys["SimpleRT"], ["C", "Mouse1"]);
        assert!(old.keys["MenuConfirm"].is_empty());
        // The file's own rows, `none` and the older spellings.
        let b = parse("key_style = Plain\nSimpleA = space\nsimplex = none\nmenu_confirm = Space\nSimpleLT = Mouse2\n").unwrap();
        assert_eq!(b.key_style, "simple");
        assert_eq!(b.keys["SimpleA"], ["Space"]);
        assert!(b.keys["SimpleX"].is_empty());
        assert_eq!(b.keys["MenuConfirm"], ["Space"]);
        assert_eq!(b.keys["SimpleB"], ["Backspace"]);
        // A save and a load give the same bindings, an unbound row included.
        let saved = format_ini(&validate_and_normalize(b.clone()).unwrap());
        assert!(saved.contains("\nKeyStyle = simple\n") && saved.contains("\nSimpleX = none\n"), "{saved}");
        assert!(saved.contains("\nMenuConfirm = Space\n"));
        assert_eq!(parse(&saved).unwrap(), validate_and_normalize(b).unwrap());
        assert!(parse("KeyStyle = fancy\n").is_err());
        let mut bad = Bindings::default();
        bad.key_style = "fancy".to_owned();
        assert!(validate_and_normalize(bad).is_err());
        // The default file is the smart style with no menu key.
        let defaults = format_ini(&Bindings::default());
        assert!(defaults.contains("\nKeyStyle = smart\n") && defaults.contains("\nMenuConfirm = none\n"));
        assert_eq!(parse(&defaults).unwrap(), Bindings::default());
        // A Mouse4 on a Simple row does not take Focus's default key.
        assert_eq!(parse("SimpleRS = Mouse4\n").unwrap().keys["Focus"], ["CapsLock", "Mouse4"]);
    }

    #[test]
    fn every_simple_row_is_an_action_with_its_default() {
        assert_eq!(SIMPLE_ACTIONS.len(), 24);
        let defaults = Bindings::default();
        for (action, keys) in SIMPLE_ACTIONS {
            assert!(ACTION_KEYS.contains(action), "{action}");
            assert!(!ONE_KEY_ACTIONS.contains(action), "{action}");
            assert_eq!(defaults.keys[*action], *keys, "{action}");
        }
        assert_eq!(scan_key_style("A = Q\nKeyStyle = simple # mine\n"), Some("simple"));
        assert_eq!(scan_key_style("KeyStyle = what\n"), None);
    }

    fn save(path: &Path, bindings: Bindings) -> Result<BindingsPayload> {
        edit(path, &load(path)?.source, Some(bindings))
    }

    fn reset(path: &Path) -> Result<BindingsPayload> {
        edit(path, &load(path)?.source, None)
    }

    #[test]
    fn legacy_focus_does_not_take_an_existing_key() {
        // The game reads a file that has actions but no Focus line as Focus =
        // CapsLock only, so a Mouse4 such a file gives to another action does
        // one thing in game. Saving writes the Focus line, so loading must not
        // add Mouse4 to it.
        for action in ["RB = Q, Mouse4", "LB = mouse4", "Y = 0x05", "Headlights = XButton1", "B = MB4"] {
            let parsed = parse(action).unwrap();
            assert_eq!(parsed.keys["Focus"], ["CapsLock"], "{action}");
            let saved = format_ini(&validate_and_normalize(parsed.clone()).unwrap());
            assert!(saved.contains("\nFocus = CapsLock\n"), "{action}: {saved}");
            assert_eq!(parse(&saved).unwrap().keys, parsed.keys, "{action}");
        }
        // An explicit choice is kept, a shared key included.
        assert_eq!(parse("RB = Mouse4\nFocus = Mouse4").unwrap().keys["Focus"], ["Mouse4"]);
        assert!(parse("RB = Mouse4\nFocus = none").unwrap().keys["Focus"].is_empty());
        assert_eq!(parse("A = Enter").unwrap().keys["Focus"], ["CapsLock", "Mouse4"]);
    }

    #[test]
    fn an_unbound_row_does_not_remove_keys_from_another_row() {
        // The game adds the keys of every row of a button, axis, Sprint or
        // Focus; a `none` row adds nothing and removes nothing.
        let parsed = parse("A = Shift\nA = none\nSprint = none\nSprint = Z\nFocus = Mouse4\nFocus = off\n").unwrap();
        assert_eq!(parsed.keys["A"], vec!["Shift"]);
        assert_eq!(parsed.keys["Sprint"], vec!["Z"]);
        assert_eq!(parsed.keys["Focus"], vec!["Mouse4"]);
        // Single-key actions: the last row wins, `none` included.
        assert!(parse("Headlights = H\nHeadlights = none\n").unwrap().keys["Headlights"].is_empty());
        assert_eq!(parse("Headlights = none\nHeadlights = J\n").unwrap().keys["Headlights"], ["J"]);
    }

    #[test]
    fn default_bindings_roundtrip_and_preserve_pc_defaults() {
        let def = Bindings::default();
        let text = format_ini(&def);
        assert!(text.contains("Prompts = auto"));
        assert!(text.contains("KeyboardDriving = 1"));
        assert!(text.contains("VehicleAutoCenter = auto"));
        assert!(text.contains("NativeActions = 1"));
        assert!(text.contains("WheelWeaponSwitch = 1"));
        assert!(text.contains("WheelZoom = 1"));
        assert!(text.contains("Sprint = none"));
        assert!(text.contains("A = Shift, Enter"));
        assert!(text.contains("Enabled = 1"));
        let parsed = parse(&text).expect("default ini should parse cleanly");
        assert_eq!(parsed, def);
    }

    #[test]
    fn enabled_off_survives_load_save_and_reset() {
        // Users of another input tool turn Beer's mouse and keyboard off by
        // hand; saving from the Keybinds tab must not turn it back on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bindings.ini");
        fs::write(&path, "\u{FEFF}Enabled = 0\nSensitivity = 0.2\nA = Enter\n").unwrap();

        let loaded = load(&path).unwrap();
        assert!(!loaded.bindings.as_ref().unwrap().enabled);

        // Simulate a Keybinds tab edit (the frontend sends the loaded object back).
        let payload = serde_json::to_value(&loaded.bindings).unwrap();
        assert_eq!(payload["enabled"], serde_json::Value::Bool(false));
        let mut edited: Bindings = serde_json::from_value(payload).unwrap();
        edited.keys.insert("B".to_owned(), vec!["R".to_owned()]);
        let saved = save(&path, edited).unwrap();
        assert!(!saved.bindings.unwrap().enabled);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\nEnabled = 0\n"), "{text}");
        let reloaded = load(&path).unwrap().bindings.unwrap();
        assert!(!reloaded.enabled);
        assert_eq!(reloaded.keys["A"], vec!["Enter"]);
        assert_eq!(reloaded.keys["B"], vec!["R"]);

        // Reset restores default keys but keeps the switch, even when the rest
        // of the file is broken.
        fs::write(&path, "\u{FEFF}Enabled = off\nA = NotAKey\n").unwrap();
        assert!(load(&path).unwrap().error.is_some());
        let reset_payload = reset(&path).unwrap();
        assert!(!reset_payload.bindings.as_ref().unwrap().enabled);
        assert_eq!(reset_payload.bindings.as_ref().unwrap().keys, Bindings::default().keys);
        assert!(!load(&path).unwrap().bindings.unwrap().enabled);

        // No file / no Enabled line keeps the default (on).
        let fresh = dir.path().join("fresh.ini");
        assert!(reset(&fresh).unwrap().bindings.unwrap().enabled);
        assert!(parse("A = Enter\n").unwrap().enabled);
        assert!(parse("Enabled = maybe\n").is_err());
        // The lenient scan follows parse's last-line-wins and skips comments.
        assert_eq!(scan_enabled("Enabled = 0\n# Enabled = 1\n"), Some(false));
        assert_eq!(scan_enabled("Enabled = 0\nenabled = on # x\n"), Some(true));
        assert_eq!(scan_enabled("Enabled = maybe\n"), None);
    }

    #[test]
    fn legacy_bindings_backfill_native_actions_without_clobbering_custom_keys() {
        let legacy = "Sensitivity = 0.12\nMoveUp = W\nA = Enter\nSprint = Shift\nSprintMode = click\n";
        let parsed = parse(legacy).expect("legacy ini should parse");
        assert_eq!(parsed.keys["A"], vec!["Enter"]);
        assert_eq!(parsed.keys["Sprint"], vec!["Shift"]);
        assert_eq!(parsed.sprint_mode, "click");
        assert!(parsed.native_actions);
        assert!(parsed.keyboard_driving);
        assert_eq!(parsed.keys["Headlights"], vec!["H"]);
        assert_eq!(parsed.keys["Focus"], vec!["CapsLock", "Mouse4"]);
    }

    #[test]
    fn one_key_actions_keep_one_key_and_sprint_mode_follows_the_game() {
        let parsed = parse("Headlights = H, J\nA = Shift, Enter\n").unwrap();
        assert_eq!(parsed.keys["Headlights"], vec!["H"]);
        assert_eq!(parsed.keys["A"], vec!["Shift", "Enter"]);
        assert_eq!(parsed.sprint_mode, "tap");
        let mut edited = Bindings::default();
        edited.keys.insert("Dive".into(), vec!["Ctrl".into(), "Z".into()]);
        assert_eq!(validate_and_normalize(edited).unwrap().keys["Dive"], vec!["Ctrl"]);
    }

    #[test]
    fn normalizes_named_alpha_and_hex_keys() {
        assert_eq!(normalize_key("w").unwrap(), "W");
        assert_eq!(normalize_key("mouse1").unwrap(), "Mouse1");
        assert_eq!(normalize_key("wheelup").unwrap(), "WheelUp");
        assert_eq!(normalize_key("capslock").unwrap(), "CapsLock");
        assert_eq!(normalize_key("f8").unwrap(), "F8");
        assert_eq!(normalize_key("numpad4").unwrap(), "Num4");
        assert_eq!(normalize_key("0xa2").unwrap(), "0xA2");
        assert!(normalize_key("0x00").is_err());
        assert!(normalize_key("0xFF").is_err());
        assert!(normalize_key("NotAKey").is_err());
    }

    #[test]
    fn editing_bindings_preserves_unknown_assignments_with_their_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bindings.ini");
        fs::write(&path, "[Controls]\nA = Comma\n").unwrap();
        let mut edited = load(&path).unwrap().bindings.unwrap();
        edited.keys.insert("A".to_owned(), vec!["Enter".to_owned()]);
        let updated = "[Controls]\nEnabled = 0\nA = Comma\n[Plugin]\nCustom = 42 # keep\n";
        fs::write(&path, updated).unwrap();
        for _ in 0..2 {
            edited = save(&path, edited).unwrap().bindings.unwrap();
            assert!(!edited.enabled);
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("[Controls]\n[Plugin]\nCustom = 42 # keep\n"));
        assert_eq!(text.matches("Custom =").count(), 1);
        assert_eq!(load(&path).unwrap().bindings.unwrap().keys["A"], vec!["Enter"]);
    }

    #[test]
    fn legacy_aliases_preserve_overrides_and_unbound_actions() {
        let legacy = "keyboard_driving = off\nvehicle_auto_center = never\n\
                      native_actions = no\nwheel_weapon_switch = 0\n\
                      YawLeft = Q\nAircraftYawLeft = Z\nright_stick_mouse = none\n\
                      Focus = CapsLock\nFocus = Mouse4\n";
        let parsed = parse(legacy).unwrap();
        assert!(!parsed.keyboard_driving);
        assert_eq!(parsed.vehicle_auto_center, "off");
        assert!(!parsed.native_actions);
        assert!(!parsed.wheel_weapon_switch);
        assert_eq!(parsed.keys["AircraftYawLeft"], vec!["Z"]);
        assert!(parsed.keys["RightStickMouse"].is_empty());
        assert_eq!(parsed.keys["Focus"], vec!["CapsLock", "Mouse4"]);
        assert_eq!(parse(&format_ini(&parsed)).unwrap(), parsed);
    }

    #[test]
    fn reads_what_the_game_writes() {
        // Named keys and punctuation emitted by the in-game F10 menu.
        for name in [
            "Mouse1", "Mouse5", "WheelUp", "Backspace", "LShift", "RCtrl", "LAlt", "CapsLock", "Esc",
            "PageUp", "Insert", "Num0", "F12", "Semicolon", "Equals", "Comma", "Minus", "Period",
            "Slash", "Grave", "LBracket", "Backslash", "RBracket", "Quote", "0x7C",
        ] {
            assert!(normalize_key(name).is_ok(), "{name}");
        }
        assert_eq!(normalize_key("Comma").unwrap(), "0xBC");
        assert_eq!(normalize_key("tilde").unwrap(), "0xC0");
        assert_eq!(normalize_key("LBracket").unwrap(), "0xDB");
        assert_eq!(normalize_key("Quote").unwrap(), "0xDE");
        assert_eq!(normalize_key("LeftMouse").unwrap(), "Mouse1");
        assert_eq!(normalize_key("Spacebar").unwrap(), "Space");
        assert_eq!(normalize_key("LControl").unwrap(), "LCtrl");
        assert_eq!(normalize_key("arrow_up").unwrap(), "Up");

        // An older file: a section header, an unknown key and old names, as the game reads it.
        let legacy = "[Controls]\nMouseSensitivity = 0.002\nUnknownLegacyKey = 123\n\
                      YawLeft = Z\nquick_throw = Grave\nA = Shift, Comma\nLookUp = I\n";
        let parsed = parse(legacy).expect("legacy ini should parse");
        assert_eq!(parsed.aim_sensitivity, 0.002);
        assert_eq!(parsed.keys["AircraftYawLeft"], vec!["Z"]);
        assert_eq!(parsed.keys["QuickThrow"], vec!["0xC0"]);
        assert_eq!(parsed.keys["A"], vec!["Shift", "0xBC"]);
        assert_eq!(parsed.keys["LookUp"], vec!["I"]);
        assert_eq!(parse(&format_ini(&parsed)).unwrap(), parsed);
        assert!(parse("A = NotAKey\n").is_err());
        assert!(parse("just text\n").is_err());
    }

    #[test]
    fn the_default_file_is_the_game_folders_unless_only_the_data_folder_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let (game, data, base) = (dir.path().join("game"), dir.path().join("data"), dir.path().join("base"));
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&data).unwrap();
        let none = Path::new("");
        let (in_game, in_data) = (game.join("bindings.ini"), data.join("bindings.ini"));

        // Neither is there yet: the game folder's, made on the first edit.
        assert_eq!(resolve_path(none, &game, &data, &base), in_game);
        // Play made the defaults in the data folder: that is the file to edit.
        fs::write(&in_data, "A = Enter\n").unwrap();
        assert_eq!(resolve_path(none, &game, &data, &base), in_data);
        // The game folder's own file comes first, as it does for Play.
        fs::write(&in_game, "A = Enter\n").unwrap();
        assert_eq!(resolve_path(none, &game, &data, &base), in_game);

        // A stale path follows Play's fallback until the chosen file returns.
        let chosen = dir.path().join("custom.ini");
        assert_eq!(resolve_path(&chosen, &game, &data, &base), in_game);
        fs::write(&chosen, "X = Space\n").unwrap();
        assert_eq!(resolve_path(&chosen, &game, &data, &base), chosen);
        // Without a data folder, and without a game folder, as before.
        fs::remove_file(&in_game).unwrap();
        assert_eq!(resolve_path(none, &game, none, &base), in_game);
        assert_eq!(resolve_path(none, none, &data, &base), base.join("bindings.ini"));
    }

    #[test]
    fn a_default_file_the_game_folder_refuses_is_written_to_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (game, data, base) = (dir.path().join("game"), dir.path().join("data"), dir.path().join("base"));
        fs::create_dir_all(&game).unwrap();
        let none = Path::new("");
        let (in_game, in_data) = (game.join("bindings.ini"), data.join("bindings.ini"));
        let loaded = load(&resolve_path(none, &game, &data, &base)).unwrap();
        let mut edited = loaded.bindings.unwrap();
        edited.sensitivity = 0.2;
        // A refused file, without relying on the platform's access rules.
        let saved = write_resolved(none, &game, &data, &base, Some(&loaded.source), |path| {
            if path == in_game {
                return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
            }
            edit(path, &loaded.source, Some(edited.clone()))
        })
        .unwrap();
        assert_eq!(saved.source.path, in_data);
        assert!(saved.source.digest.is_some());
        assert_eq!(load(&in_data).unwrap().bindings.unwrap().sensitivity, 0.2);
        assert!(!in_game.exists());
        // From then on it is the file loaded and reset too.
        assert_eq!(resolve_path(none, &game, &data, &base), in_data);
        let defaults = write_resolved(none, &game, &data, &base, None, reset).unwrap();
        assert_eq!(defaults.source.path, in_data);
        assert_eq!(defaults.bindings.unwrap().sensitivity, Bindings::default().sensitivity);

        // Bindings that do not validate are refused once, with their own error.
        fs::remove_file(&in_data).unwrap();
        let invalid = Bindings { sensitivity: -1.0, ..Bindings::default() };
        let error = write_resolved(none, &game, &data, &base, None, |path| save(path, invalid.clone())).unwrap_err();
        assert!(format!("{error:#}").contains("sensitivity"), "{error:#}");
        assert!(!in_data.exists());

        // A folder taking the name also moves the first load to the data folder.
        fs::create_dir(&in_game).unwrap();
        let fresh = load(&resolve_path(none, &game, &data, &base)).unwrap();
        assert!(fresh.source.digest.is_none());
        assert_eq!(fresh.source.path, in_data);
        assert_eq!(write_resolved(none, &game, &data, &base, None, reset).unwrap().source.path, in_data);
    }

    #[test]
    fn only_a_missing_default_file_falls_back_to_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (game, data, base) = (dir.path().join("game"), dir.path().join("data"), dir.path().join("base"));
        fs::create_dir_all(&game).unwrap();
        let none = Path::new("");
        let (in_game, in_data) = (game.join("bindings.ini"), data.join("bindings.ini"));
        let tried = std::cell::RefCell::new(Vec::new());
        let refuse = |path: &Path| -> Result<BindingsPayload> {
            tried.borrow_mut().push(path.to_owned());
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)).with_context(|| format!("refused {}", path.display()))
        };
        let attempts = |bindings: &Path, game: &Path, data: &Path| {
            tried.borrow_mut().clear();
            let error = write_resolved(bindings, game, data, &base, None, refuse).unwrap_err();
            // The error reported is the first file's.
            assert!(format!("{error:#}").contains(&tried.borrow()[0].display().to_string()));
            tried.borrow().clone()
        };
        // The default file is not there: the game folder, then the data folder.
        assert_eq!(attempts(none, &game, &data), [in_game.clone(), in_data.clone()]);
        // It is there but cannot be written: its error, as Play keeps reading it.
        fs::write(&in_game, "A = Enter\n").unwrap();
        assert_eq!(attempts(none, &game, &data), [in_game.clone()]);
        // A file chosen in Settings, or no data or game folder: no other file.
        let chosen = dir.path().join("custom.ini");
        fs::write(&chosen, "B = X").unwrap();
        assert_eq!(attempts(&chosen, &game, &data), [chosen.clone()]);
        fs::remove_file(&in_game).unwrap();
        assert_eq!(attempts(none, &game, none), [in_game.clone()]);
        assert_eq!(attempts(none, none, &data), [base.join("bindings.ini")]);
    }

    #[test]
    fn save_and_reset_refuse_another_file_or_a_changed_one() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let game = base.join("game");
        let data = base.join("data");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&data).unwrap();
        let game_file = game.join(FILE);
        let data_file = data.join(FILE);
        let none = Path::new("");
        let open = |chosen: &Path| load(&resolve_path(chosen, &game, &data, base)).unwrap();
        let reject = |chosen: &Path, stale: &BindingsPayload| {
            let before = (fs::read(&game_file).ok(), fs::read(&data_file).ok(), fs::read(chosen).ok());
            for draft in [stale.bindings.clone(), None] {
                let err = write_resolved(chosen, &game, &data, base, Some(&stale.source), |path| {
                    edit(path, &stale.source, draft.clone())
                })
                .unwrap_err();
                assert_eq!(err.to_string(), CHANGED);
                assert_eq!((fs::read(&game_file).ok(), fs::read(&data_file).ok(), fs::read(chosen).ok()), before);
            }
        };
        // Loaded with no file; Play then made the fallback and F10 changed it.
        let fresh = open(none);
        fs::write(&data_file, "A = S\n").unwrap();
        reject(none, &fresh);
        // The same contents in the other folder are still another file.
        let from_data = open(none);
        fs::copy(&data_file, &game_file).unwrap();
        reject(none, &from_data);
        let from_game = open(none);
        fs::remove_file(&game_file).unwrap();
        reject(none, &from_game);
        // Same size and path: the contents decide, not the file time.
        fs::write(&data_file, "A = D\n").unwrap();
        reject(none, &from_data);
        let custom = base.join("custom.ini");
        fs::write(&custom, "A = X\n").unwrap();
        let pinned = open(&custom);
        fs::remove_file(&custom).unwrap();
        reject(&custom, &pinned);
        let fallback = open(&custom);
        assert_eq!(fallback.source.path, data_file);
        fs::write(&custom, "A = X\n").unwrap();
        reject(&custom, &fallback);
    }

    #[test]
    fn a_first_write_never_replaces_a_file_made_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let missing = load(&path).unwrap();
        fs::write(&path, "A = K\n").unwrap();
        assert_eq!(create_defaults(&path).unwrap_err().to_string(), CHANGED);
        assert_eq!(edit(&path, &missing.source, None).unwrap_err().to_string(), CHANGED);
        assert_eq!(fs::read_to_string(&path).unwrap(), "A = K\n");
    }
}
