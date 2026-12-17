//! Mouse and keyboard as a pad, from `bindings.ini` (`BEER_MNK_BINDINGS`,
//! the file's path; unset or a file that does not read: off). Ported from
//! upstream's `mnk.rs` (v2026.12.04.01): keys and mouse buttons press the
//! pad's buttons, triggers and left stick as the file binds them; the
//! mouse's motion is the right stick (the cursor kept at the window's
//! centre and hidden while the game window has the focus); each wheel notch
//! is a short press of `WheelUp` or `WheelDown`.
//!
//! Keys are read from the keyboard state the poll already has, so the F10
//! menu, which takes the keys while open, takes these too; the mouse's look
//! rests while it is open.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::menumouse::UiMode;
use super::taps::Taps;
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP,
    VIEW, X, Y,
};
use crate::native_actions::{PadLayout, StickContext, TriggerContext};
use crate::vehicle::{AutoCenterMode, Seat};

/// The settings menu (F10) takes the input: the mouse rests and the cursor
/// is left free. Set by the poll (`menu_input`).
pub(super) static MENU_OPEN: AtomicBool = AtomicBool::new(false);
/// `F5` toggles Force On-Foot Mode live (disables vehicle/aircraft overrides).
static FORCE_ON_FOOT_MODE: AtomicBool = AtomicBool::new(false);
/// `F6` toggles manual cursor unlock so the player can free the mouse anytime.
static USER_UNLOCKED: AtomicBool = AtomicBool::new(false);
/// True while `F10 -> Controls` is listening for the next key or Mouse1..Mouse5 click.
static REBIND_CAPTURING: AtomicBool = AtomicBool::new(false);
/// Captures a Mouse1..Mouse5 click (VK 1, 2, 4, 5, 6) during `REBIND_CAPTURING`.
static REBIND_MOUSE_VK: AtomicU8 = AtomicU8::new(0);
/// Monotonic revision incremented on every live edit to `bindings.ini`.
static CONFIG_REV: AtomicU64 = AtomicU64::new(1);

pub(crate) fn set_capturing_rebind(on: bool) {
    REBIND_CAPTURING.store(on, Release);
    REBIND_MOUSE_VK.store(0, Relaxed);
}

pub(crate) fn take_rebind_mouse_vk() -> Option<u8> {
    match REBIND_MOUSE_VK.swap(0, Acquire) {
        0 => None,
        vk => Some(vk),
    }
}

/// Whether `vk` names a mouse button (`Mouse1`..`Mouse5` are the virtual
/// keys 1, 2, 4, 5 and 6).
fn is_mouse_button(vk: u8) -> bool {
    matches!(vk, 1..=6)
}

/// The mouse buttons the window's message loop has seen down, a bit per
/// virtual key: a press the 8 ms poll races with is still seen, and a
/// release is the real button-up.
static LATCHED: AtomicU32 = AtomicU32::new(0);

fn latched(vk: u8) -> bool {
    LATCHED.load(Relaxed) & (1 << vk) != 0
}

/// Forgets every button: the focus is gone, so no button-up is coming.
pub(crate) fn forget_buttons() {
    LATCHED.store(0, Relaxed);
}

/// Set when the window loses the focus. The focus can come back before the
/// next poll; the poll still lets go of any analog trigger pressure.
static FOCUS_LOST: AtomicBool = AtomicBool::new(false);

/// A mouse button's message: its virtual key and whether it went down.
fn button_message(message: u32, wparam: usize) -> Option<(u8, bool)> {
    Some(match message {
        wm::WM_LBUTTONDOWN => (1u8, true),
        wm::WM_LBUTTONUP => (1u8, false),
        wm::WM_RBUTTONDOWN => (2, true),
        wm::WM_RBUTTONUP => (2, false),
        wm::WM_MBUTTONDOWN => (4, true),
        wm::WM_MBUTTONUP => (4, false),
        // The high word of `wparam`: XBUTTON1 is Mouse4, XBUTTON2 Mouse5.
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let which = ((wparam >> 16) & 0xffff) as u16;
            (if which == 2 { 6 } else { 5 }, message == wm::WM_XBUTTONDOWN)
        }
        _ => return None,
    })
}

/// A mouse message from the window's loop. Returns whether it was a button's.
pub(crate) fn note_button(message: u32, wparam: usize) -> bool {
    let Some((vk, held)) = button_message(message, wparam) else {
        return false;
    };
    if held && beer_gpu::pipeline::holding_input() {
        // The hold may end before the next poll sees this press.
        SWALLOWED.fetch_or(1 << vk, Relaxed);
    } else if held {
        LATCHED.fetch_or(1 << vk, Relaxed);
    } else {
        LATCHED.fetch_and(!(1 << vk), Relaxed);
        SWALLOWED.fetch_and(!(1 << vk), Relaxed);
    }
    true
}

const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers, the left stick's four ways and the right stick's (look,
/// beside the mouse).
const AXES: [&str; 10] =
    ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// The wheel as two pseudo virtual keys (0x0E and 0x0F are unassigned).
const WHEEL_UP: u8 = 0x0E;
const WHEEL_DOWN: u8 = 0x0F;
/// One notch, as `WM_MOUSEWHEEL` counts.
const WHEEL_DELTA: i32 = 120;
/// A notch presses its key this long, then lets go this long.
const WHEEL_PULSE_MS: u64 = 70;
const WHEEL_GAP_MS: u64 = 40;
/// Notches waiting, at most.
const WHEEL_QUEUE_MAX: usize = 16;

/// Wheel deltas as presses: each whole notch one short press, one after
/// another.
#[derive(Default)]
struct Wheel {
    /// Delta short of a whole notch.
    rest: i32,
    queue: VecDeque<u8>,
    /// The key being pressed, and until when (ms).
    now: Option<(u8, u64)>,
    /// No new press before this (ms).
    free_at: u64,
}

impl Wheel {
    /// A delta (positive: up); a turn the other way drops what was left.
    fn scroll(&mut self, delta: i32) {
        if delta != 0 && self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let key = if self.rest > 0 { WHEEL_UP } else { WHEEL_DOWN };
        let n = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.rest %= WHEEL_DELTA;
        for _ in 0..n {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(key);
            }
        }
    }

    /// The pseudo key pressed at `ms`, if any.
    fn poll(&mut self, ms: u64) -> Option<u8> {
        if let Some((key, until)) = self.now {
            if ms < until {
                return Some(key);
            }
            self.now = None;
            self.free_at = until + WHEEL_GAP_MS;
        }
        if ms >= self.free_at
            && let Some(key) = self.queue.pop_front()
        {
            self.now = Some((key, ms + WHEEL_PULSE_MS));
            return Some(key);
        }
        None
    }
}

fn wheel() -> MutexGuard<'static, Wheel> {
    static WHEEL: OnceLock<Mutex<Wheel>> = OnceLock::new();
    WHEEL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A `WM_MOUSEWHEEL` delta from the window procedure: counted while mouse
/// and keyboard is on, the window has the focus and F10 is closed.
pub(crate) fn wheel_scroll(hwnd: HWND, delta: i32) {
    if enabled() && !MENU_OPEN.load(Relaxed) && unsafe { wm::GetForegroundWindow() } == hwnd {
        wheel().scroll(delta);
        crate::native_actions::note_wheel(delta);
    }
}

/// True while mouse button `vk` (`1..=6`) is held in-world (combining `WM_*BUTTONDOWN`
/// latching with live `GetAsyncKeyState` while respecting `SWALLOWED`, a click
/// that brought the window to the front (`FOCUS_CLICK`) and UI focus).
pub(crate) fn mouse_button_held(vk: u8) -> bool {
    if !is_mouse_button(vk) || MENU_OPEN.load(Relaxed) || crate::mouselook::ui_mode() != UiMode::None {
        return false;
    }
    if beer_gpu::pipeline::holding_input() || ignored_buttons() & (1 << vk) != 0 {
        return false;
    }
    // SAFETY: plain Win32 query.
    latched(vk) || unsafe { GetAsyncKeyState(i32::from(vk)) } < 0
}

pub(crate) fn force_on_foot_mode() -> bool {
    FORCE_ON_FOOT_MODE.load(Relaxed)
}

pub(crate) fn user_unlocked() -> bool {
    USER_UNLOCKED.load(Relaxed)
}

pub(crate) fn menu_open() -> bool {
    MENU_OPEN.load(Relaxed)
}

/// The native look's settings (`crate::mouselook`): `NativeAim` (1, or 0
/// for the right stick only), `AimSensitivity` (radians per mouse count,
/// unset: 0.0015), `InvertY` (0 or 1) and `MenuMouse` (1, or 0 for the
/// pad's way on menus and the map).
#[derive(Clone, Copy, Debug)]
pub(crate) struct AimSettings {
    pub native: bool,
    pub sensitivity: Option<f32>,
    pub invert_y: bool,
    pub menus: bool,
}

impl Default for AimSettings {
    fn default() -> Self {
        Self { native: true, sensitivity: None, invert_y: false, menus: true }
    }
}

/// On-screen button prompt style (`Prompts` in `bindings.ini`, read at startup).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptMode {
    /// Keyboard key caps while `bindings.ini` is active, stock Xbox icons otherwise.
    #[default]
    Auto,
    /// Force PC keyboard & mouse key caps matching `bindings.ini`.
    Keys,
    /// Keep stock Xbox icons.
    Xbox,
    /// PlayStation DualSense / DualShock symbols.
    PlayStation,
}

impl PromptMode {
    pub(crate) const ALL: [Self; 4] = [Self::Auto, Self::Keys, Self::Xbox, Self::PlayStation];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Keys => "keys",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "keys" | "keycaps" | "keyboard" | "kb" => Self::Keys,
            "xbox" => Self::Xbox,
            "playstation" | "ps" | "dualsense" => Self::PlayStation,
            _ => return None,
        })
    }
}

/// How the keys press the pad (`KeyStyle` in `bindings.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum KeyStyle {
    /// The rows' keys, and what they do by where the player is: W / S as gas
    /// and brake, the handbrake, the yaw keys, sprint, the game's own keyboard
    /// actions. Made for the game's Classic scheme.
    #[default]
    Smart,
    /// Each `Simple...` row's keys press that pad button and nothing else,
    /// wherever the player is: what a button does is the game's scheme.
    Simple,
}

impl KeyStyle {
    pub(crate) const ALL: [Self; 2] = [Self::Smart, Self::Simple];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Simple => "simple",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "smart" | "classic" => Self::Smart,
            "simple" | "plain" | "pad" => Self::Simple,
            _ => return None,
        })
    }
}

/// The Simple style's rows are the pad's own, each under this prefix
/// (`SimpleA = Enter, Space`), so the two styles keep their keys apart.
const SIMPLE_PREFIX: &str = "Simple";

/// The Simple style's rows and the keys of one the file leaves out
/// (`none` unbinds a row).
const SIMPLE_DEFAULTS: &[(&str, &[u8])] = &[
    ("A", &[0x0D, 0x20]),
    ("B", &[0x08]),
    ("X", &[b'X']),
    ("Y", &[b'Y']),
    ("LB", &[b'Q']),
    ("RB", &[b'E']),
    ("LS", &[b'F', 0x10]),
    ("RS", &[b'H', 4]),
    ("Menu", &[0x1B]),
    ("View", &[0x09]),
    ("DpadUp", &[0x26]),
    ("DpadDown", &[0x28]),
    ("DpadLeft", &[0x25]),
    ("DpadRight", &[0x27]),
    ("LT", &[b'Z', 2]),
    ("RT", &[b'C', 1]),
    ("MoveLeft", &[b'A']),
    ("MoveRight", &[b'D']),
    ("MoveDown", &[b'S']),
    ("MoveUp", &[b'W']),
    ("LookLeft", &[b'J']),
    ("LookRight", &[b'L']),
    ("LookDown", &[b'K']),
    ("LookUp", &[b'I']),
];

/// The Simple row a name is (`SimpleA`), as its place in [`SIMPLE_DEFAULTS`].
fn simple_row(name: &str) -> Option<usize> {
    let rest = name.get(SIMPLE_PREFIX.len()..)?;
    if rest.is_empty() || !name[..SIMPLE_PREFIX.len()].eq_ignore_ascii_case(SIMPLE_PREFIX) {
        return None;
    }
    SIMPLE_DEFAULTS.iter().position(|(row, _)| row.eq_ignore_ascii_case(rest))
}

/// Adds `keys` to the pad row `name` (a button's or an axis's) of a key set.
fn add_row(buttons: &mut Vec<(u8, u32)>, axes: &mut [Vec<u8>; 10], name: &str, keys: impl IntoIterator<Item = u8>) {
    if let Some(&(_, bit)) = BUTTONS.iter().find(|(row, _)| row.eq_ignore_ascii_case(name)) {
        buttons.extend(keys.into_iter().map(|key| (key, bit)));
    } else if let Some(index) = AXES.iter().position(|row| row.eq_ignore_ascii_case(name)) {
        axes[index].extend(keys);
    }
}

/// Vehicle controls settings (`crate::vehicle`), from `bindings.ini`:
/// `KeyboardDriving` (default 1) and `VehicleAutoCenter` (`auto` / `off` / `on`, default `auto`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct VehicleSettings {
    pub keyboard_driving: bool,
    pub auto_center: AutoCenterMode,
}

impl Default for VehicleSettings {
    fn default() -> Self {
        Self { keyboard_driving: true, auto_center: AutoCenterMode::Auto }
    }
}

/// Settings of the bridge to the game's own actions (`crate::native_actions`), from `bindings.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeActionSettings {
    pub enabled: bool,
    /// The Simple style: the wheel's actions alone (`WheelWeaponSwitch`, `WheelZoom`). The
    /// other PC actions stay off there, their keys being pad buttons.
    pub wheel_only: bool,
    pub wheel_weapon_switch: bool,
    /// Through a scope the wheel zooms instead (`WheelZoom`).
    pub wheel_zoom: bool,
    pub headlights: u8,
    pub quick_throw: u8,
    pub switch_shoulder: u8,
    pub dive: u8,
    pub vehicle_aim: u8,
}

impl Default for NativeActionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            wheel_only: false,
            wheel_weapon_switch: true,
            wheel_zoom: true,
            headlights: b'H',
            quick_throw: b'G',
            switch_shoulder: b'X',
            dive: 0x11, // Ctrl
            vehicle_aim: 2, // Mouse2
        }
    }
}

impl NativeActionSettings {
    /// Whether the bridge to the game's own actions runs: all of them, or the wheel's alone.
    pub fn bridged(&self) -> bool {
        self.enabled || self.wheel_only
    }

    /// Whether a wheel notch reaches the game's own actions (weapon switch or scope zoom).
    pub fn wheel(&self) -> bool {
        self.bridged() && (self.wheel_weapon_switch || self.wheel_zoom)
    }
}

/// Metadata for each live-rebindable control shown in `F10 -> Controls`.
#[derive(Clone, Copy)]
pub(crate) struct ControlMeta {
    pub key: &'static str,
    pub aliases: &'static [&'static str],
    pub label: &'static str,
    pub about: &'static str,
    pub default_text: &'static str,
}

pub(crate) const CONTROLS: &[ControlMeta] = &[
    ControlMeta { key: "MoveUp", aliases: &[], label: "Move / Gas (LS Up)", about: "Move forward on foot, accelerate in vehicles when KeyboardDriving=1.", default_text: "W" },
    ControlMeta { key: "MoveDown", aliases: &[], label: "Back / Brake (LS Down)", about: "Move backward on foot, brake/reverse in vehicles when KeyboardDriving=1.", default_text: "S" },
    ControlMeta { key: "MoveLeft", aliases: &[], label: "Strafe / Steer Left", about: "Left stick left.", default_text: "A" },
    ControlMeta { key: "MoveRight", aliases: &[], label: "Strafe / Steer Right", about: "Left stick right.", default_text: "D" },
    ControlMeta { key: "Sprint", aliases: &[], label: "Auto-Sprint (Optional)", about: "Optional dedicated sprint key while moving (uses SprintMode: tap/holda/click/hold). Default none since A = Shift, Enter.", default_text: "none" },
    ControlMeta { key: "RT", aliases: &[], label: "Shoot / Right Trigger", about: "Right trigger (shoot on foot, throttle up in aircraft).", default_text: "Mouse1" },
    ControlMeta { key: "LT", aliases: &[], label: "Aim / Left Trigger", about: "Left trigger (aim on foot, throttle down in aircraft).", default_text: "Mouse2" },
    ControlMeta { key: "A", aliases: &[], label: "Sprint / Confirm (A)", about: "Xbox A button: sprint/run, swim faster, confirm in menus (Shift + Enter by default).", default_text: "Shift, Enter" },
    ControlMeta { key: "B", aliases: &[], label: "Reload / Cancel (B)", about: "Xbox B button (reload, cancel/back).", default_text: "R, Backspace" },
    ControlMeta { key: "X", aliases: &[], label: "Jump / Melee (X)", about: "Xbox X button (jump, climb, boat jump, Auto Drive, Camera 1/2/3 on Hold Down, drive-by weapon switch).", default_text: "Space, X" },
    ControlMeta { key: "Y", aliases: &[], label: "Enter / Exit Vehicle (Y)", about: "Xbox Y button.", default_text: "F" },
    ControlMeta { key: "LB", aliases: &[], label: "Weapon Wheel / Loadout (LB)", about: "Xbox Left Bumper.", default_text: "Tab" },
    ControlMeta { key: "RB", aliases: &[], label: "Cover / Car Fire (RB)", about: "Xbox Right Bumper.", default_text: "Q, Mouse5" },
    ControlMeta { key: "LS", aliases: &[], label: "Crouch / Horn (LS)", about: "Xbox Left Stick click (crouch on foot, horn in vehicles, gear in aircraft).", default_text: "Ctrl" },
    ControlMeta { key: "RS", aliases: &[], label: "Look Behind (RS)", about: "Xbox Right Stick click.", default_text: "C, Mouse3" },
    ControlMeta { key: "Focus", aliases: &[], label: "Focus / Special (LS+RS)", about: "1-button LS + RS press simultaneously.", default_text: "CapsLock, Mouse4" },
    ControlMeta { key: "Menu", aliases: &[], label: "Pause / Menu (Start)", about: "Open pause menu.", default_text: "Esc" },
    ControlMeta { key: "View", aliases: &[], label: "Map / View", about: "Sends the View button to open the map. For Quick Navigation, hold D-Pad Down and press Space to cycle cameras. Press F7 for first-person view.", default_text: "V" },
    ControlMeta { key: "DpadUp", aliases: &[], label: "D-Pad Up (Phone)", about: "D-Pad Up / Cellphone.", default_text: "Up" },
    ControlMeta { key: "DpadDown", aliases: &[], label: "D-Pad Down", about: "Hold for Quick Navigation. Press Space while holding to cycle cameras.", default_text: "Down" },
    ControlMeta { key: "DpadLeft", aliases: &[], label: "D-Pad Left", about: "D-Pad Left / Vehicle Menu.", default_text: "Left" },
    ControlMeta { key: "DpadRight", aliases: &[], label: "D-Pad Right / Interact", about: "D-Pad Right / Context Interact / Partner Menu.", default_text: "E, Right" },
    ControlMeta { key: "Handbrake", aliases: &[], label: "Driving Handbrake (A)", about: "Land-vehicle handbrake when KeyboardDriving=1 (boats keep Space=X to jump).", default_text: "Space" },
    ControlMeta { key: "Horn", aliases: &[], label: "Vehicle Horn (LS)", about: "Honks while driving when KeyboardDriving=1; none leaves the horn on the LS keys.", default_text: "none" },
    ControlMeta { key: "AircraftYawLeft", aliases: &["aircraft_yaw_left", "YawLeft"], label: "Aircraft Yaw Left (X)", about: "Yaw left in aircraft when KeyboardDriving=1 (Space fires RB when Q is yaw).", default_text: "Q" },
    ControlMeta { key: "AircraftYawRight", aliases: &["aircraft_yaw_right", "YawRight"], label: "Aircraft Yaw Right (B)", about: "Yaw right in aircraft when KeyboardDriving=1 (default E; Delete disables).", default_text: "E" },
    ControlMeta { key: "Headlights", aliases: &["headlights"], label: "Vehicle Headlights (Native)", about: "Native PC headlights toggle in cars without ducking (requires NativeActions=1).", default_text: "H" },
    ControlMeta { key: "QuickThrow", aliases: &["quick_throw"], label: "Quick Throw / Detonate", about: "Native PC quick-throw while aiming and detonate explosives (requires NativeActions=1).", default_text: "G" },
    ControlMeta { key: "SwitchShoulder", aliases: &["switch_shoulder"], label: "Switch Shoulder (Aiming)", about: "Native PC camera shoulder swap while aiming on foot without jumping (requires NativeActions=1).", default_text: "X" },
    ControlMeta { key: "Dive", aliases: &["dive"], label: "Swim Dive (Native)", about: "Native PC underwater dive key while swimming (requires NativeActions=1).", default_text: "Ctrl" },
    ControlMeta { key: "VehicleAim", aliases: &["vehicle_aim"], label: "Vehicle Drive-By Aim", about: "Native PC car/boat drive-by aim without braking or opening Weapon Wheel (requires NativeActions=1).", default_text: "Mouse2" },
    ControlMeta { key: "RightStickMouse", aliases: &["right_stick_mouse"], label: "Mouse -> Right Stick", about: "Hold under NativeAim=1 for a steady 360-degree Right Stick with mouse (hotwiring/lockpicking/fishing).", default_text: "Alt" },
    ControlMeta { key: "LookUp", aliases: &[], label: "Right Stick Up (Minigame)", about: "Keyboard Right Stick up fallback (hotwiring/lockpicking; yields W/S back to Left Stick in vehicles).", default_text: "I" },
    ControlMeta { key: "LookDown", aliases: &[], label: "Right Stick Down (Minigame)", about: "Keyboard Right Stick down fallback (hotwiring/lockpicking).", default_text: "K" },
    ControlMeta { key: "LookLeft", aliases: &[], label: "Right Stick Left (Minigame)", about: "Keyboard Right Stick left fallback (hotwiring/lockpicking).", default_text: "J" },
    ControlMeta { key: "LookRight", aliases: &[], label: "Right Stick Right (Minigame)", about: "Keyboard Right Stick right fallback (hotwiring/lockpicking).", default_text: "L" },
    ControlMeta { key: "MenuConfirm", aliases: &["menu_confirm"], label: "Confirm in Menus (A)", about: "Keys that only confirm while a game menu or the map is open; in the world they keep their other bindings (Space confirms and still jumps). Needs MenuMouse=1.", default_text: "none" },
    ControlMeta { key: "SimpleA", aliases: &[], label: "A", about: "Pad button A, everywhere.", default_text: "Enter, Space" },
    ControlMeta { key: "SimpleB", aliases: &[], label: "B", about: "Pad button B, everywhere.", default_text: "Backspace" },
    ControlMeta { key: "SimpleX", aliases: &[], label: "X", about: "Pad button X, everywhere.", default_text: "X" },
    ControlMeta { key: "SimpleY", aliases: &[], label: "Y", about: "Pad button Y, everywhere.", default_text: "Y" },
    ControlMeta { key: "SimpleLB", aliases: &[], label: "Left Bumper (LB)", about: "Pad left bumper, everywhere.", default_text: "Q" },
    ControlMeta { key: "SimpleRB", aliases: &[], label: "Right Bumper (RB)", about: "Pad right bumper, everywhere.", default_text: "E" },
    ControlMeta { key: "SimpleLT", aliases: &[], label: "Left Trigger (LT)", about: "Pad left trigger, everywhere.", default_text: "Z, Mouse2" },
    ControlMeta { key: "SimpleRT", aliases: &[], label: "Right Trigger (RT)", about: "Pad right trigger, everywhere.", default_text: "C, Mouse1" },
    ControlMeta { key: "SimpleLS", aliases: &[], label: "Left Stick Click (LS)", about: "Pad left stick click, everywhere.", default_text: "F, Shift" },
    ControlMeta { key: "SimpleRS", aliases: &[], label: "Right Stick Click (RS)", about: "Pad right stick click, everywhere.", default_text: "H, Mouse3" },
    ControlMeta { key: "SimpleMenu", aliases: &[], label: "Menu (Start)", about: "Pad Menu button, everywhere.", default_text: "Esc" },
    ControlMeta { key: "SimpleView", aliases: &[], label: "View (Back)", about: "Pad View button, everywhere.", default_text: "Tab" },
    ControlMeta { key: "SimpleDpadUp", aliases: &[], label: "D-Pad Up", about: "Pad D-Pad up, everywhere.", default_text: "Up" },
    ControlMeta { key: "SimpleDpadDown", aliases: &[], label: "D-Pad Down", about: "Pad D-Pad down, everywhere.", default_text: "Down" },
    ControlMeta { key: "SimpleDpadLeft", aliases: &[], label: "D-Pad Left", about: "Pad D-Pad left, everywhere.", default_text: "Left" },
    ControlMeta { key: "SimpleDpadRight", aliases: &[], label: "D-Pad Right", about: "Pad D-Pad right, everywhere.", default_text: "Right" },
    ControlMeta { key: "SimpleMoveUp", aliases: &[], label: "Move Forward (LS Up)", about: "Left stick up, everywhere.", default_text: "W" },
    ControlMeta { key: "SimpleMoveDown", aliases: &[], label: "Move Back (LS Down)", about: "Left stick down, everywhere.", default_text: "S" },
    ControlMeta { key: "SimpleMoveLeft", aliases: &[], label: "Move Left (LS Left)", about: "Left stick left, everywhere.", default_text: "A" },
    ControlMeta { key: "SimpleMoveRight", aliases: &[], label: "Move Right (LS Right)", about: "Left stick right, everywhere.", default_text: "D" },
    ControlMeta { key: "SimpleLookUp", aliases: &[], label: "Look Up (RS Up)", about: "Right stick up, beside the mouse.", default_text: "I" },
    ControlMeta { key: "SimpleLookDown", aliases: &[], label: "Look Down (RS Down)", about: "Right stick down, beside the mouse.", default_text: "K" },
    ControlMeta { key: "SimpleLookLeft", aliases: &[], label: "Look Left (RS Left)", about: "Right stick left, beside the mouse.", default_text: "J" },
    ControlMeta { key: "SimpleLookRight", aliases: &[], label: "Look Right (RS Right)", about: "Right stick right, beside the mouse.", default_text: "L" },
];

/// Whether F10 lists a control in `style`: the Simple rows in the Simple
/// style only, the mouse's stick key in both, the others in the Smart style.
pub(crate) fn control_in_style(meta: &ControlMeta, style: KeyStyle) -> bool {
    if meta.key.eq_ignore_ascii_case("RightStickMouse") {
        return true;
    }
    (simple_row(meta.key).is_some()) == (style == KeyStyle::Simple)
}

// Native look's default when a live edit removes AimSensitivity.
const DEFAULT_AIM_SENSITIVITY: f32 = 0.0015;

const DEFAULT_BINDINGS_INI: &str = "\
# Save to reload bindings while playing, or use F10 -> Controls.
# Restart to change Enabled, NativeAim, MenuMouse or prompt icons.
# Live hotkeys: F5 = on-foot mode, F6 = cursor lock, F8 = auto-center, [/] = AimSensitivity
# KeyStyle = smart: the keys below, for the game's Classic controller scheme.
# KeyStyle = simple: the Simple rows at the end, one per pad button, for any scheme.
KeyStyle = smart
Sensitivity = 0.135
NativeAim = 1
AimSensitivity = 0.0015
InvertY = 0
MenuMouse = 1
Prompts = auto
KeyboardDriving = 1
VehicleAutoCenter = auto
NativeActions = 1
WheelWeaponSwitch = 1
WheelZoom = 1
Headlights = H
QuickThrow = G
SwitchShoulder = X
Dive = Ctrl
VehicleAim = Mouse2
Handbrake = Space
Horn = none
AircraftYawLeft = Q
AircraftYawRight = E
Focus = CapsLock, Mouse4
RightStickMouse = Alt
MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
Sprint = none
SprintMode = tap
RT = Mouse1
LT = Mouse2
A = Shift, Enter
B = R, Backspace
X = Space, X
Y = F
LB = Tab
RB = Q, Mouse5
LS = Ctrl
RS = C, Mouse3
Menu = Esc
View = V
DpadUp = Up
DpadDown = Down
DpadLeft = Left
DpadRight = E, Right
LookUp = I
LookDown = K
LookLeft = J
LookRight = L
# Keys that only confirm (A) while a game menu or the map is open, such as Space.
MenuConfirm = none
# The Simple style's keys: each row is one pad button, everywhere.
SimpleA = Enter, Space
SimpleB = Backspace
SimpleX = X
SimpleY = Y
SimpleLB = Q
SimpleRB = E
SimpleLT = Z, Mouse2
SimpleRT = C, Mouse1
SimpleLS = F, Shift
SimpleRS = H, Mouse3
SimpleMenu = Esc
SimpleView = Tab
SimpleDpadUp = Up
SimpleDpadDown = Down
SimpleDpadLeft = Left
SimpleDpadRight = Right
SimpleMoveUp = W
SimpleMoveDown = S
SimpleMoveLeft = A
SimpleMoveRight = D
SimpleLookUp = I
SimpleLookDown = K
SimpleLookLeft = J
SimpleLookRight = L
";

/// The native look's settings; `None` while mouse and keyboard is off.
pub(crate) fn aim_settings() -> Option<AimSettings> {
    load_bindings().map(|b| b.aim)
}

/// Vehicle driving and camera auto-center settings; `None` while mouse and keyboard is off.
pub(crate) fn vehicle_settings() -> Option<VehicleSettings> {
    load_bindings().map(|b| b.vehicle)
}

/// Surgical native-action bridge settings; `None` while mouse and keyboard is off.
pub(crate) fn native_action_settings() -> Option<NativeActionSettings> {
    load_bindings().map(|b| b.native_actions)
}

fn flag(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn is_unbound(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "" | "none" | "unbound" | "off")
}

struct Bindings {
    enabled: bool,
    style: KeyStyle,
    /// The keys of the style in use: a pad button's, and the axes' ([`AXES`]).
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 10],
    /// The other style's keys, kept for F10's rows.
    other_buttons: Vec<(u8, u32)>,
    other_axes: [Vec<u8>; 10],
    /// Keys that press A, and nothing else of theirs, while a menu of the
    /// title or its map is open (`MenuConfirm`; the Smart style).
    menu_confirm: Vec<u8>,
    sensitivity: f32,
    /// Keys that sprint: the left stick clicked as the player starts moving with one held.
    sprint: Vec<u8>,
    sprint_mode: SprintMode,
    aim: AimSettings,
    vehicle: VehicleSettings,
    native_actions: NativeActionSettings,
    prompts: PromptMode,
    /// 1-button Focus / Special (`LS + RS` simultaneously; default CapsLock).
    focus: Vec<u8>,
    /// Land-vehicle handbrake key (`Seat::Driver` -> `A`; default Space; yields to `X`
    /// on boats for boat-to-boat jump and in Cinematic Camera for Auto Drive).
    handbrake: u8,
    /// Aircraft yaw left / right keys (`Seat::AircraftPilot` -> `X` / `B`; default Q / E).
    aircraft_yaw_left: u8,
    aircraft_yaw_right: u8,
    /// Modifier held under `NativeAim = 1` to steer the analog Right Stick with the mouse
    /// (carjacking / lockpicking / fishing; default Alt).
    right_stick_mouse: u8,
    /// Vehicle horn key: the left stick click while driving (none by default,
    /// where the left stick's own keys honk as before).
    horn: u8,
    /// The pad buttons and triggers the keys can press at all, before the
    /// game's layout is followed.
    bound_pad: u32,
    /// With following the game's layout on (`pad_layout`): whether the
    /// on-foot keys follow it (`AutoPadLayout`). By default only while the
    /// keys are the default ones; a custom file may already be made for the
    /// game's layout.
    auto_pad_layout: bool,
    /// The buttons (as pad sources) whose own keys get the driving prompt's
    /// literal key cap: in cars, and in boats.
    land_literals: Vec<u8>,
    boat_literals: Vec<u8>,
    /// With the analog triggers on: the keys that hold LT / RT at half
    /// pressure (U / O), and each side's lower / higher keys (7 8 / 9 0).
    /// Zero where the file uses the key for something else.
    light_triggers: [u8; 2],
    trigger_trim: [[u8; 2]; 2],
}

impl Bindings {
    /// The keys of a style's rows, in use or not.
    fn rows(&self, style: KeyStyle) -> (&[(u8, u32)], &[Vec<u8>; 10]) {
        if style == self.style {
            (&self.buttons, &self.axes)
        } else {
            (&self.other_buttons, &self.other_axes)
        }
    }

    /// Puts the Simple rows in use, and everything that reads a key by where
    /// the player is to rest: the pad the title sees is the rows' alone.
    fn use_simple(&mut self) {
        std::mem::swap(&mut self.buttons, &mut self.other_buttons);
        std::mem::swap(&mut self.axes, &mut self.other_axes);
        self.sprint.clear();
        self.focus.clear();
        self.menu_confirm.clear();
        self.handbrake = 0;
        self.aircraft_yaw_left = 0;
        self.aircraft_yaw_right = 0;
        self.vehicle.keyboard_driving = false;
        self.native_actions.enabled = false;
        // The wheel keeps the game's weapon switch and scope zoom, unless a row presses a pad
        // button with it.
        let wheel_key = |vk: u8| matches!(vk, WHEEL_UP | WHEEL_DOWN);
        let wheel_row = self.buttons.iter().any(|&(vk, _)| wheel_key(vk))
            || self.axes.iter().flatten().any(|&vk| wheel_key(vk));
        let n = &mut self.native_actions;
        n.wheel_only = !wheel_row && (n.wheel_weapon_switch || n.wheel_zoom);
    }
}

/// What a file's lines have set so far, for the rows with a default.
#[derive(Default)]
struct Seen {
    focus: bool,
    /// `AutoPadLayout`, when the file says.
    auto_pad_layout: Option<bool>,
    /// A bit per row of [`SIMPLE_DEFAULTS`].
    simple: u32,
}

fn key(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_uppercase();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name.as_bytes()[0]);
    }
    if let Some(hex) = name.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16).ok().filter(|v| *v > 0 && *v < 255);
    }
    Some(match name.as_str() {
        "MOUSE1" | "LMB" | "LEFTMOUSE" => 1,
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => 2,
        "MOUSE3" | "MMB" => 4,
        "MOUSE4" | "XBUTTON1" => 5,
        "MOUSE5" | "XBUTTON2" => 6,
        "WHEELUP" => WHEEL_UP,
        "WHEELDOWN" => WHEEL_DOWN,
        "BACKSPACE" | "BACK" => 8,
        "TAB" => 9,
        "ENTER" | "RETURN" => 13,
        "SHIFT" => 16,
        "LSHIFT" | "LEFT_SHIFT" | "LEFTSHIFT" => 0xA0,
        "RSHIFT" | "RIGHT_SHIFT" | "RIGHTSHIFT" => 0xA1,
        "CTRL" | "CONTROL" => 17,
        "LCTRL" | "LCONTROL" | "LEFT_CTRL" | "LEFTCTRL" => 0xA2,
        "RCTRL" | "RCONTROL" | "RIGHT_CTRL" | "RIGHTCTRL" => 0xA3,
        "ALT" | "MENU" => 18,
        "LALT" | "LMENU" | "LEFT_ALT" | "LEFTALT" => 0xA4,
        "RALT" | "RMENU" | "RIGHT_ALT" | "RIGHTALT" => 0xA5,
        "CAPSLOCK" | "CAPS" => 0x14,
        "ESC" | "ESCAPE" => 27,
        "SPACE" | "SPACEBAR" => 32,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" | "ARROW_LEFT" => 37,
        "UP" | "ARROW_UP" => 38,
        "RIGHT" | "ARROW_RIGHT" => 39,
        "DOWN" | "ARROW_DOWN" => 40,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "NUM0" | "NUMPAD0" => 0x60,
        "NUM1" | "NUMPAD1" => 0x61,
        "NUM2" | "NUMPAD2" => 0x62,
        "NUM3" | "NUMPAD3" => 0x63,
        "NUM4" | "NUMPAD4" => 0x64,
        "NUM5" | "NUMPAD5" => 0x65,
        "NUM6" | "NUMPAD6" => 0x66,
        "NUM7" | "NUMPAD7" => 0x67,
        "NUM8" | "NUMPAD8" => 0x68,
        "NUM9" | "NUMPAD9" => 0x69,
        "F1" => 0x70,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7A,
        "F12" => 0x7B,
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

pub(crate) fn vk_name(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    match vk {
        1 => "Mouse1".to_owned(),
        2 => "Mouse2".to_owned(),
        4 => "Mouse3".to_owned(),
        5 => "Mouse4".to_owned(),
        6 => "Mouse5".to_owned(),
        WHEEL_UP => "WheelUp".to_owned(),
        WHEEL_DOWN => "WheelDown".to_owned(),
        8 => "Backspace".to_owned(),
        9 => "Tab".to_owned(),
        13 => "Enter".to_owned(),
        16 => "Shift".to_owned(),
        0xA0 => "LShift".to_owned(),
        0xA1 => "RShift".to_owned(),
        17 => "Ctrl".to_owned(),
        0xA2 => "LCtrl".to_owned(),
        0xA3 => "RCtrl".to_owned(),
        18 => "Alt".to_owned(),
        0xA4 => "LAlt".to_owned(),
        0xA5 => "RAlt".to_owned(),
        0x14 => "CapsLock".to_owned(),
        27 => "Esc".to_owned(),
        32 => "Space".to_owned(),
        0x21 => "PageUp".to_owned(),
        0x22 => "PageDown".to_owned(),
        0x23 => "End".to_owned(),
        0x24 => "Home".to_owned(),
        37 => "Left".to_owned(),
        38 => "Up".to_owned(),
        39 => "Right".to_owned(),
        40 => "Down".to_owned(),
        0x2D => "Insert".to_owned(),
        0x2E => "Delete".to_owned(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0xBA => "Semicolon".to_owned(),
        0xBB => "Equals".to_owned(),
        0xBC => "Comma".to_owned(),
        0xBD => "Minus".to_owned(),
        0xBE => "Period".to_owned(),
        0xBF => "Slash".to_owned(),
        0xC0 => "Grave".to_owned(),
        0xDB => "LBracket".to_owned(),
        0xDC => "Backslash".to_owned(),
        0xDD => "RBracket".to_owned(),
        0xDE => "Quote".to_owned(),
        _ => format!("0x{vk:02X}"),
    }
}

fn upsert_ini_key(text: &str, key_name: &str, aliases: &[&str], value: &str) -> String {
    let matches_target = |k: &str| {
        k.eq_ignore_ascii_case(key_name) || aliases.iter().any(|a| k.eq_ignore_ascii_case(a))
    };
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out_lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for raw_line in text.trim_start_matches('\u{FEFF}').lines() {
        let code = raw_line.split('#').next().unwrap_or("").trim();
        if !code.is_empty()
            && let Some((lhs, _)) = code.split_once('=')
            && matches_target(lhs.trim())
        {
            if !replaced {
                out_lines.push(format!("{key_name} = {value}"));
                replaced = true;
            }
            continue;
        }
        out_lines.push(raw_line.to_owned());
    }
    if !replaced {
        out_lines.push(format!("{key_name} = {value}"));
    }
    let mut joined = out_lines.join(eol);
    joined.push_str(eol);
    joined
}

fn save_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("ini.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

fn parse(file: &str) -> Result<Bindings, String> {
    parse_bindings(file, false)
}

/// The keys of a list such as `Shift, Enter`; `none` is an empty list. A key name
/// it does not know fails a live edit, and is skipped at startup.
fn key_list(input: &str, live: bool) -> Result<Vec<u8>, ()> {
    if is_unbound(input) {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    for name in input.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        match key(name) {
            Some(vk) => keys.push(vk),
            None if live => return Err(()),
            None => tracing::warn!(key = name, "bindings.ini: skipping a key name it does not know"),
        }
    }
    Ok(keys)
}

/// A one-key action's key (0 for `none`). Given more, the first is used: older
/// launchers could write `Headlights = H, J`.
fn one_key(input: &str, live: bool) -> Result<u8, ()> {
    if is_unbound(input) {
        return Ok(0);
    }
    let keys = key_list(input, live)?;
    if keys.len() > 1 {
        tracing::warn!(value = input.trim(), "bindings.ini: this action takes one key; using the first");
    }
    keys.first().copied().ok_or(())
}

/// Applies one `Key = Value` line: `Ok(false)` for a key it does not know,
/// `Err` for a value it cannot read.
fn apply_line(b: &mut Bindings, seen: &mut Seen, out: &str, input: &str, live: bool) -> Result<bool, ()> {
    let is = |names: &[&str]| names.iter().any(|name| out.eq_ignore_ascii_case(name));
    let on = || flag(input).ok_or(());
    let number = || input.trim().parse::<f32>().ok().filter(|s| s.is_finite() && *s > 0.0).ok_or(());
    if is(&["Enabled"]) {
        b.enabled = on()?;
    } else if is(&["KeyStyle", "key_style"]) {
        b.style = KeyStyle::parse(input).ok_or(())?;
    } else if is(&["MenuConfirm", "menu_confirm"]) {
        b.menu_confirm.extend(key_list(input, live)?);
    } else if let Some(row) = simple_row(out) {
        // Until the whole file is read the Simple rows are the other style's.
        let keys = key_list(input, live)?;
        seen.simple |= 1 << row;
        add_row(&mut b.other_buttons, &mut b.other_axes, SIMPLE_DEFAULTS[row].0, keys);
    } else if is(&["Sensitivity"]) {
        b.sensitivity = number()?;
    } else if is(&["AimSensitivity", "MouseSensitivity"]) {
        b.aim.sensitivity = Some(number()?);
    } else if is(&["NativeAim"]) {
        b.aim.native = on()?;
    } else if is(&["MenuMouse"]) {
        b.aim.menus = on()?;
    } else if is(&["SprintMode"]) {
        b.sprint_mode = SprintMode::parse(input).ok_or(())?;
    } else if is(&["InvertY"]) {
        b.aim.invert_y = on()?;
    } else if is(&["Prompts"]) {
        b.prompts = PromptMode::parse(input).ok_or(())?;
    } else if is(&["KeyboardDriving", "keyboard_driving"]) {
        b.vehicle.keyboard_driving = on()?;
    } else if is(&["VehicleAutoCenter", "vehicle_auto_center"]) {
        b.vehicle.auto_center = AutoCenterMode::parse(input).ok_or(())?;
    } else if is(&["NativeActions", "native_actions"]) {
        b.native_actions.enabled = on()?;
    } else if is(&["WheelWeaponSwitch", "wheel_weapon_switch"]) {
        b.native_actions.wheel_weapon_switch = on()?;
    } else if is(&["WheelZoom", "wheel_zoom"]) {
        b.native_actions.wheel_zoom = on()?;
    } else if is(&["Headlights"]) {
        b.native_actions.headlights = one_key(input, live)?;
    } else if is(&["QuickThrow", "quick_throw"]) {
        b.native_actions.quick_throw = one_key(input, live)?;
    } else if is(&["SwitchShoulder", "switch_shoulder"]) {
        b.native_actions.switch_shoulder = one_key(input, live)?;
    } else if is(&["Dive"]) {
        b.native_actions.dive = one_key(input, live)?;
    } else if is(&["VehicleAim", "vehicle_aim"]) {
        b.native_actions.vehicle_aim = one_key(input, live)?;
    } else if is(&["Handbrake"]) {
        b.handbrake = one_key(input, live)?;
    } else if is(&["Horn"]) {
        b.horn = one_key(input, live)?;
    } else if is(&["AutoPadLayout", "auto_pad_layout"]) {
        seen.auto_pad_layout = Some(on()?);
    } else if is(&["AircraftYawLeft", "aircraft_yaw_left", "YawLeft"]) {
        b.aircraft_yaw_left = one_key(input, live)?;
    } else if is(&["AircraftYawRight", "aircraft_yaw_right", "YawRight"]) {
        b.aircraft_yaw_right = one_key(input, live)?;
    } else if is(&["RightStickMouse", "right_stick_mouse"]) {
        b.right_stick_mouse = one_key(input, live)?;
    } else if is(&["Focus"]) {
        let keys = key_list(input, live)?;
        if !seen.focus {
            b.focus.clear();
            seen.focus = true;
        }
        b.focus.extend(keys);
    } else if is(&["Sprint"]) {
        b.sprint.extend(key_list(input, live)?);
    } else if let Some(bit) = BUTTONS.iter().find(|(name, _)| name.eq_ignore_ascii_case(out)).map(|(_, bit)| *bit) {
        b.buttons.extend(key_list(input, live)?.into_iter().map(|k| (k, bit)));
    } else if let Some(index) = AXES.iter().position(|s| s.eq_ignore_ascii_case(out)) {
        b.axes[index].extend(key_list(input, live)?);
    } else {
        return Ok(false);
    }
    Ok(true)
}

/// Reads `bindings.ini`. At startup (`live` false) a line it cannot read is
/// skipped with a warning, so one typo never turns mouse and keyboard off. A
/// live edit with such a line is refused whole, and the bindings in use stay.
fn parse_bindings(file: &str, live: bool) -> Result<Bindings, String> {
    let mut recognized = 0usize;
    let mut b = Bindings {
        enabled: true,
        style: KeyStyle::default(),
        buttons: Vec::new(),
        axes: Default::default(),
        other_buttons: Vec::new(),
        other_axes: Default::default(),
        menu_confirm: Vec::new(),
        // As the default file has it.
        sensitivity: 0.135,
        sprint: Vec::new(),
        sprint_mode: SprintMode::default(),
        aim: AimSettings::default(),
        vehicle: VehicleSettings::default(),
        native_actions: NativeActionSettings::default(),
        prompts: PromptMode::default(),
        focus: vec![0x14],
        handbrake: 0x20,
        aircraft_yaw_left: b'Q',
        aircraft_yaw_right: b'E',
        right_stick_mouse: 0x12,
        horn: 0,
        bound_pad: 0,
        auto_pad_layout: false,
        land_literals: Vec::new(),
        boat_literals: Vec::new(),
        light_triggers: [0; 2],
        trigger_trim: [[0; 2]; 2],
    };
    let mut seen = Seen::default();
    for (i, line) in file.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() || (line.starts_with('[') && line.ends_with(']')) {
            continue;
        }
        let read = match line.split_once('=') {
            Some((out, input)) => apply_line(&mut b, &mut seen, out.trim(), input, live),
            None => Err(()),
        };
        match read {
            Ok(true) => recognized += 1,
            Ok(false) => tracing::warn!(line = i + 1, line_text = line, "bindings.ini: ignoring unknown key"),
            Err(()) if live => return Err(format!("line {}: {}", i + 1, line)),
            Err(()) => tracing::warn!(line = i + 1, line_text = line, "bindings.ini: skipping a line it cannot read"),
        }
    }
    if live && recognized == 0 {
        return Err("no recognized bindings yet".to_owned());
    }
    if live && !b.enabled {
        return Err("disabling keyboard input requires a restart".to_owned());
    }
    // A file from before the Simple style has none of its rows.
    for (row, &(name, keys)) in SIMPLE_DEFAULTS.iter().enumerate() {
        if seen.simple & (1 << row) == 0 {
            add_row(&mut b.other_buttons, &mut b.other_axes, name, keys.iter().copied());
        }
    }
    // The style is set only here, so `rows` never names a half-read set.
    if std::mem::take(&mut b.style) == KeyStyle::Simple {
        b.use_simple();
        b.style = KeyStyle::Simple;
    }
    light_trigger_keys(&mut b);
    layout_keys(&mut b, seen.auto_pad_layout);
    Ok(b)
}

/// What following the game's layout needs of the file: the pad buttons it
/// can press, whether its on-foot keys follow the layout, and which driving
/// buttons keep a key cap of their own.
fn layout_keys(b: &mut Bindings, auto_pad_layout: Option<bool>) {
    b.bound_pad = b.buttons.iter().fold(0, |mask, &(_, bit)| mask | bit)
        | if b.axes[0].is_empty() { 0 } else { LT }
        | if b.axes[1].is_empty() { 0 } else { RT };
    b.auto_pad_layout = b.style == KeyStyle::Smart
        && auto_pad_layout.unwrap_or_else(|| stock_bindings_ini().is_some_and(|stock| b.same_keys(stock)));
    // Lean and horn take keys in both seats. Boats keep the land handbrake
    // key (Space for X), so a boat shows a literal cap only where the
    // button's first key really is taken there.
    let mut land = Vec::new();
    let mut boat = Vec::new();
    for (bit, source) in [(A, 6), (B, 5), (X, 7)] {
        let first = b.buttons.iter().find(|&&(_, button)| button == bit).map(|&(vk, _)| vk);
        let has_literal = literal_keys(b, bit).next().is_some();
        let taken_on_both = first.is_some_and(|vk| lean_key(vk) || vk == b.horn);
        if has_literal && taken_on_both {
            boat.push(source);
        }
        if bit == A {
            if has_literal && (b.handbrake != 0 || taken_on_both) {
                land.push(source);
            }
        } else if b.buttons.iter().any(|&(vk, button)| button == bit && reserved_land_key(b, vk)) {
            land.push(source);
        }
    }
    b.land_literals = land;
    b.boat_literals = boat;
}

/// The default file's keys, to tell a default file from a custom one.
fn stock_bindings_ini() -> Option<&'static Bindings> {
    static STOCK: OnceLock<Option<Bindings>> = OnceLock::new();
    STOCK
        .get_or_init(|| {
            // Read with the layout left as the file says: the stock keys
            // compare with themselves, and nothing here asks for them again.
            let mut seen_text = DEFAULT_BINDINGS_INI.to_owned();
            seen_text.push_str("\nAutoPadLayout = 1\n");
            parse_bindings(&seen_text, false).ok()
        })
        .as_ref()
}

impl Bindings {
    /// The same keys as `stock` does for every action, whatever the order,
    /// the key names or the other preferences.
    fn same_keys(&self, stock: &Self) -> bool {
        let single = |b: &Self| {
            [
                b.horn, b.handbrake, b.aircraft_yaw_left, b.aircraft_yaw_right, b.right_stick_mouse,
                b.native_actions.headlights, b.native_actions.quick_throw, b.native_actions.switch_shoulder,
                b.native_actions.dive, b.native_actions.vehicle_aim,
            ]
        };
        fn unique(keys: impl Iterator<Item = u8>) -> impl Iterator<Item = u8> {
            let mut seen = [false; 256];
            keys.filter(move |&vk| !std::mem::replace(&mut seen[usize::from(vk)], true))
        }
        fn buttons(b: &Bindings, bit: u32) -> impl Iterator<Item = u8> + '_ {
            b.buttons.iter().filter_map(move |&(vk, mask)| (bit == mask).then_some(vk))
        }
        self.style == stock.style
            && single(self) == single(stock)
            && unique(self.focus.iter().copied()).eq(stock.focus.iter().copied())
            && unique(self.sprint.iter().copied()).eq(stock.sprint.iter().copied())
            && self.axes.iter().zip(&stock.axes).all(|(keys, default)| unique(keys.iter().copied()).eq(default.iter().copied()))
            && BUTTONS.iter().all(|&(_, bit)| unique(buttons(self, bit)).eq(buttons(stock, bit)))
    }
}

/// The analog triggers' own keys, each only where the file leaves it free
/// and its trigger has a key: a key bound to anything else keeps doing
/// only that.
fn light_trigger_keys(b: &mut Bindings) {
    let occupied = |key| {
        b.buttons.iter().any(|&(vk, _)| vk == key)
            || b.axes.iter().any(|axis| axis.contains(&key))
            || b.sprint.contains(&key)
            || b.focus.contains(&key)
            || b.menu_confirm.contains(&key)
            || [
                b.handbrake, b.horn, b.aircraft_yaw_left, b.aircraft_yaw_right, b.right_stick_mouse,
                b.native_actions.headlights, b.native_actions.quick_throw, b.native_actions.switch_shoulder,
                b.native_actions.dive, b.native_actions.vehicle_aim,
            ].contains(&key)
    };
    let light_key = |axis: usize, key| if b.axes[axis].is_empty() || occupied(key) { 0 } else { key };
    let light = [light_key(0, b'U'), light_key(1, b'O')];
    let trim = [
        [light_key(0, b'7'), light_key(0, b'8')],
        [light_key(1, b'9'), light_key(1, b'0')],
    ];
    b.light_triggers = light;
    b.trigger_trim = trim;
}

struct LiveStore {
    path: PathBuf,
    // Serialize writers separately. Polls refreshing their snapshot never wait on file I/O.
    raw_text: Mutex<String>,
    bindings: Mutex<Arc<Bindings>>,
}

/// Resolves an existing `bindings.ini` (env override -> package root -> exe dir ->
/// `%LOCALAPPDATA%\beer`), or picks where to auto-create one when none exists.
fn resolve_bindings_path(
    env_path: Option<PathBuf>,
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> (PathBuf, bool) {
    if let Some(p) = env_path
        && !p.as_os_str().is_empty()
    {
        let exists = p.is_file();
        return (p, exists);
    }
    let in_bin_dir = exe_dir
        .and_then(|d| d.file_name())
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"));
    let parent_root = if in_bin_dir { exe_dir.and_then(|d| d.parent()) } else { None };
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(4);
    if let Some(root) = parent_root {
        candidates.push(root.join("bindings.ini"));
    }
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("bindings.ini"));
    }
    if let Some(lad) = local_app_data {
        candidates.push(lad.join("beer").join("bindings.ini"));
    }
    for cand in &candidates {
        if cand.is_file() {
            return (cand.clone(), true);
        }
    }
    // None exist yet: prefer package root if `beer.exe` lives in `bin\` beside
    // `options.ini` or `series-x.cmd`, else beside `beer.exe`, else `%LOCALAPPDATA%\beer`.
    if let Some(root) = parent_root
        && (root.join("options.ini").is_file() || root.join("series-x.cmd").is_file())
    {
        return (root.join("bindings.ini"), false);
    }
    if let Some(dir) = exe_dir {
        return (dir.join("bindings.ini"), false);
    }
    if let Some(lad) = local_app_data {
        return (lad.join("beer").join("bindings.ini"), false);
    }
    (PathBuf::from("bindings.ini"), false)
}

fn fallback_base() -> Option<PathBuf> {
    std::env::var_os("BEER_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

fn configured_path() -> (PathBuf, bool) {
    let env_path = std::env::var_os("BEER_MNK_BINDINGS").map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    resolve_bindings_path(env_path, exe_dir.as_deref(), fallback_base().as_deref())
}

fn controller_prompts(b: &Bindings) -> PromptMode {
    match b.prompts {
        PromptMode::Keys => PromptMode::Auto,
        other => other,
    }
}

fn store() -> Option<&'static LiveStore> {
    static STORE: OnceLock<Option<LiveStore>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            if std::env::var("BEER_MNK")
                .ok()
                .and_then(|v| flag(&v))
                == Some(false)
            {
                tracing::info!("mouse and keyboard: off (BEER_MNK=0)");
                return None;
            }
            let (mut path, exists) = configured_path();
            let raw_text = if exists {
                match std::fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(file = %path.display(), "mouse and keyboard: off, bindings.ini does not read: {e}");
                        return None;
                    }
                }
            } else {
                // Auto-create default bindings.ini so MnK works out of the box even
                // without a pre-copied bindings.ini.
                if let Err(e) = save_atomic(&path, DEFAULT_BINDINGS_INI) {
                    if let Some(base) = fallback_base() {
                        let fallback = base.join("beer").join("bindings.ini");
                        if save_atomic(&fallback, DEFAULT_BINDINGS_INI).is_ok() {
                            path = fallback;
                            tracing::info!(file = %path.display(), "mouse and keyboard: created default bindings.ini");
                        } else {
                            tracing::warn!(file = %path.display(), "mouse and keyboard: could not create bindings.ini ({e}); using built-in defaults in memory");
                        }
                    } else {
                        tracing::warn!(file = %path.display(), "mouse and keyboard: could not create bindings.ini ({e}); using built-in defaults in memory");
                    }
                } else {
                    tracing::info!(file = %path.display(), "mouse and keyboard: created default bindings.ini");
                }
                DEFAULT_BINDINGS_INI.to_owned()
            };
            match parse(&raw_text) {
                Ok(b) if !b.enabled => {
                    tracing::info!(file = %path.display(), "mouse and keyboard: off (Enabled = 0 in bindings.ini)");
                    None
                }
                Ok(b) => {
                    tracing::info!(
                        file = %path.display(),
                        style = b.style.as_str(),
                        buttons = b.buttons.len(),
                        sensitivity = b.sensitivity,
                        sprint = ?b.sprint_mode,
                        "mouse and keyboard: on, as bindings.ini binds them"
                    );
                    refresh_trainer_keys();
                    watch_bindings();
                    Some(LiveStore {
                        path,
                        raw_text: Mutex::new(raw_text),
                        bindings: Mutex::new(Arc::new(b)),
                    })
                }
                Err(e) => {
                    tracing::warn!(file = %path.display(), "mouse and keyboard: off, bindings.ini failed to parse: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// Thread-local cached bindings snapshot (never locks `store()` on the 8 ms poll
/// unless the file or in-game controls changed).
fn load_bindings() -> Option<Arc<Bindings>> {
    let live = store()?;
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(u64, Arc<Bindings>)>> = const { std::cell::RefCell::new(None) };
    }
    let rev = CONFIG_REV.load(Acquire);
    CACHE.with(|cell| {
        if let Some((cached_rev, ref b)) = *cell.borrow()
            && cached_rev == rev
        {
            return Some(Arc::clone(b));
        }
        let guard = live.bindings.lock().unwrap_or_else(|e| e.into_inner());
        let b = Arc::clone(&guard);
        let cur_rev = CONFIG_REV.load(Acquire);
        drop(guard);
        *cell.borrow_mut() = Some((cur_rev, Arc::clone(&b)));
        Some(b)
    })
}

impl LiveStore {
    // Called with the writer lock held. Release the new revision only after the
    // snapshot and the settings read directly by native hooks are ready.
    fn publish(&self, raw: &mut String, text: String, b: Bindings) {
        *raw = text;
        let mut snapshot = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        if b.aim.sensitivity != snapshot.aim.sensitivity {
            crate::mouselook::set_sensitivity(b.aim.sensitivity.unwrap_or(DEFAULT_AIM_SENSITIVITY));
        }
        crate::mouselook::set_invert_y(b.aim.invert_y);
        crate::vehicle::set_keyboard_driving(b.vehicle.keyboard_driving);
        crate::vehicle::set_auto_center_mode(b.vehicle.auto_center);
        *snapshot = Arc::new(b);
        CONFIG_REV.fetch_add(1, Release);
    }
}

// A missing file interrupts the sequence. Two equal reads debounce editor saves
// without relying on timestamp granularity or file length.
#[derive(Default)]
struct BindingWatch {
    revision: u64,
    previous: Option<String>,
    pending: bool,
}

impl BindingWatch {
    fn observe(&mut self, revision: u64, text: Option<String>) -> Option<&str> {
        // A quick external undo can match the previous poll even though an
        // in-game save changed the live settings in between.
        if revision != self.revision || text != self.previous {
            self.revision = revision;
            self.pending = text.is_some();
            self.previous = text;
            return None;
        }
        if std::mem::take(&mut self.pending) {
            self.previous.as_deref()
        } else {
            None
        }
    }
}

fn watch_bindings() {
    let worker = std::thread::Builder::new().name("bindings-watch".into()).spawn(move || {
        let Some(live) = store() else { return };
        let path = &live.path;
        let mut watch = BindingWatch::default();
        loop {
            std::thread::sleep(Duration::from_millis(300));
            refresh_trainer_keys();
            let revision = CONFIG_REV.load(Acquire);
            let Some(text) = watch.observe(revision, std::fs::read_to_string(path).ok()) else {
                continue;
            };
            let mut raw = live.raw_text.lock().unwrap_or_else(|e| e.into_inner());
            // If an in-game save raced this read, the next disk sample wins.
            if CONFIG_REV.load(Acquire) != revision || text == raw.as_str() {
                continue;
            }
            match parse_bindings(text, true) {
                Ok(b) => {
                    live.publish(&mut raw, text.to_owned(), b);
                    tracing::info!(file = %path.display(), "reloaded keyboard and mouse bindings");
                }
                Err(error) => tracing::warn!(%error, "keeping previous keyboard and mouse bindings"),
            }
        }
    });
    if let Err(error) = worker {
        tracing::warn!(%error, "could not watch keyboard and mouse bindings");
    }
}

// Merge F10 edits with the latest external save, even before it has been
// debounced. Never publish a new snapshot if saving failed.
fn save_edit(edit: impl Fn(&str) -> Result<String, String>) -> Result<PathBuf, String> {
    let live = store().ok_or("bindings.ini not active")?;
    let mut raw = live.raw_text.lock().unwrap_or_else(|e| e.into_inner());
    let fallback = raw.clone();
    let (text, bindings) = edit_file(&live.path, &fallback, edit)?;
    live.publish(&mut raw, text, bindings);
    Ok(live.path.clone())
}

/// The file's text, `None` when there is none.
fn read_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Why [`write_checked`] did not write.
enum WriteError {
    /// Another writer saved the file after it was read.
    Changed,
    Io(std::io::Error),
}

/// Puts `text` in the place of the file at `path` through a private, flushed
/// sibling file, once the file still reads as `previous` (`None`: none there).
/// The sibling's name is this process's and this call's, so another writer's
/// pending file is never truncated; it is removed again if anything fails.
fn write_checked(path: &Path, previous: Option<&str>, text: &str) -> Result<(), WriteError> {
    use std::io::Write as _;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(WriteError::Io)?;
    }
    let id = NEXT.fetch_add(1, Relaxed);
    let new = path.with_extension(format!("ini.{}.{id}.new", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create_new(&new).map_err(WriteError::Io)?;
        file.write_all(text.as_bytes()).map_err(WriteError::Io)?;
        file.sync_all().map_err(WriteError::Io)?;
        drop(file);
        let now = match std::fs::read_to_string(path) {
            Ok(now) => Some(now),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(WriteError::Io(e)),
        };
        if now.as_deref() != previous {
            return Err(WriteError::Changed);
        }
        std::fs::rename(&new, path).map_err(WriteError::Io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

/// An F10 edit of the file at `path` (a missing file reads as `fallback`,
/// the text loaded at the start): `edit` made on the text on disk, checked
/// by a live parse, and written only over that same text. When the launcher
/// or an editor saves in between, the edit is made again on what they saved
/// (three tries), so neither side loses the other's change.
fn edit_file(path: &Path, fallback: &str, edit: impl Fn(&str) -> Result<String, String>) -> Result<(String, Bindings), String> {
    for _ in 0..3 {
        let before = read_file(path)?;
        let text = edit(before.as_deref().unwrap_or(fallback))?;
        let bindings = parse_bindings(&text, true)?;
        match write_checked(path, before.as_deref(), &text) {
            Ok(()) => return Ok((text, bindings)),
            Err(WriteError::Changed) => continue,
            Err(WriteError::Io(e)) => return Err(e.to_string()),
        }
    }
    Err("bindings.ini kept changing while saving; try again".to_owned())
}

/// The Smart style's rows that are read wherever the player is: a key on
/// two of them presses both. The rows read by where the player is (the
/// handbrake, aircraft yaw, the native actions, Focus, MenuConfirm) share
/// keys with these on purpose. The launcher's Controls tab marks the same
/// (`everywhereActions` in `launcher/src/controls.ts`).
const EVERYWHERE: &[&str] = &[
    "MoveUp", "MoveDown", "MoveLeft", "MoveRight", "Sprint", "RT", "LT", "A", "B", "X", "Y", "LB", "RB", "LS", "RS",
    "Menu", "View", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "LookUp", "LookDown", "LookLeft", "LookRight",
];

/// Whether a row is read everywhere: every Simple row, and [`EVERYWHERE`].
fn everywhere(control_key: &str) -> bool {
    simple_row(control_key).is_some() || EVERYWHERE.iter().any(|k| k.eq_ignore_ascii_case(control_key))
}

/// The labels of the other rows read everywhere, of the same style, that
/// `vk` is bound to: what one press of it would also do.
fn conflicts_of(b: &Bindings, control_key: &str, vk: u8) -> Vec<&'static str> {
    if vk == 0 || !everywhere(control_key) {
        return Vec::new();
    }
    let simple = simple_row(control_key).is_some();
    CONTROLS
        .iter()
        .filter(|m| !m.key.eq_ignore_ascii_case(control_key) && everywhere(m.key))
        .filter(|m| simple_row(m.key).is_some() == simple)
        .filter(|m| listed_keys(b, m.key).is_some_and(|keys| keys.contains(&vk)))
        .map(|m| m.label)
        .collect()
}

/// What else `vk` presses if it is bound to `control_key` (F10 asks before
/// binding a key that is in use).
pub(crate) fn binding_conflicts(control_key: &str, vk: u8) -> Vec<&'static str> {
    load_bindings().map_or_else(Vec::new, |b| conflicts_of(&b, control_key, vk))
}

/// The keys of `control_key` that another row read everywhere also has, with
/// those rows' labels (F10 marks the row).
pub(crate) fn row_conflicts(control_key: &str) -> Vec<(u8, Vec<&'static str>)> {
    let Some(b) = load_bindings() else { return Vec::new() };
    listed_keys(&b, control_key)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|vk| {
            let others = conflicts_of(&b, control_key, vk);
            (!others.is_empty()).then_some((vk, others))
        })
        .collect()
}

fn mutate_key(key_name: &str, aliases: &[&str], value: &str) -> Result<PathBuf, String> {
    save_edit(|text| {
        parse_bindings(text, true)?;
        Ok(upsert_ini_key(text, key_name, aliases, value))
    })
}

pub fn enabled() -> bool {
    store().is_some()
}

pub fn prompt_mode() -> PromptMode {
    if let Some(b) = load_bindings() {
        return b.prompts;
    }
    // Controller-only play still uses the saved icon preference. Never create a binding file here.
    static PAD_PROMPTS: OnceLock<PromptMode> = OnceLock::new();
    *PAD_PROMPTS.get_or_init(|| {
        let (path, exists) = configured_path();
        if !exists {
            return PromptMode::Auto;
        }
        std::fs::read_to_string(path).ok()
            .and_then(|text| parse(&text).ok())
            .map_or(PromptMode::Auto, |b| controller_prompts(&b))
    })
}

pub(crate) fn set_prompt_mode(mode: PromptMode) -> Result<PathBuf, String> {
    mutate_key("Prompts", &[], mode.as_str())
}

/// Maps `bindings.ini` bindings to `PadControl` (first choice first) for
/// `beer_game::prompts::use_bound_keys`. Right-stick directions are omitted
/// so camera-look prompts keep the stick/mouse picture.
pub fn bound_keys() -> Vec<(beer_core::pad::PadControl, Vec<u8>)> {
    let Some(b) = load_bindings() else {
        return Vec::new();
    };
    // The key caps for the game's other layouts are made only with
    // following it on at the start (settings.ini is read later, so its
    // line is looked up here); off, the prompts are as they were.
    let settings = crate::runtime::title().settings_file();
    let at_start = crate::settings::pad_layout_in(&settings).unwrap_or_else(pad_layout_default);
    if at_start && b.style == KeyStyle::Smart {
        beer_game::prompts::use_driving_keys(driving_keys_of(&b));
        LAYOUT_CAPS.store(true, Relaxed);
    }
    bound_keys_of(&b)
}

fn bound_keys_of(b: &Bindings) -> Vec<(beer_core::pad::PadControl, Vec<u8>)> {
    use beer_core::pad::PadControl as C;
    let dedup = |iter: Vec<u8>| -> Vec<u8> {
        let mut out = Vec::new();
        for vk in iter {
            if vk != 0 && vk != WHEEL_UP && vk != WHEEL_DOWN && !out.contains(&vk) {
                out.push(vk);
            }
        }
        out
    };
    let btn = |bit: u32| -> Vec<u8> {
        dedup(
            b.buttons
                .iter()
                .filter(|&&(_, bt)| bt == bit)
                .map(|&(vk, _)| vk)
                .collect(),
        )
    };
    let axis = |idx: usize| -> Vec<u8> { dedup(b.axes[idx].clone()) };
    let a_keys = if !b.sprint.is_empty() && matches!(b.sprint_mode, SprintMode::TapA | SprintMode::HoldA) {
        let mut combined = b.sprint.clone();
        combined.extend(btn(A));
        dedup(combined)
    } else {
        btn(A)
    };
    vec![
        (C::Menu, btn(MENU)),
        (C::View, btn(VIEW)),
        (C::A, a_keys),
        (C::B, btn(B)),
        (C::X, btn(X)),
        (C::Y, btn(Y)),
        (C::Up, btn(UP)),
        (C::Down, btn(DOWN)),
        (C::Left, btn(LEFT)),
        (C::Right, btn(RIGHT)),
        (C::LeftShoulder, btn(LEFT_SHOULDER)),
        (C::RightShoulder, btn(RIGHT_SHOULDER)),
        (C::LeftStick, btn(LEFT_STICK)),
        (C::RightStick, btn(RIGHT_STICK)),
        (C::LeftTrigger, axis(0)),
        (C::RightTrigger, axis(1)),
        (C::LeftStickLeft, axis(2)),
        (C::LeftStickRight, axis(3)),
        (C::LeftStickDown, axis(4)),
        (C::LeftStickUp, axis(5)),
    ]
}

pub(crate) fn bindings_path() -> Option<PathBuf> {
    store().map(|live| live.path.clone())
}

pub(crate) fn aim_sensitivity() -> f32 {
    load_bindings()
        .and_then(|b| b.aim.sensitivity)
        .unwrap_or_else(crate::mouselook::sensitivity)
}

pub(crate) fn set_aim_sensitivity(rad: f32) -> Result<PathBuf, String> {
    let clamped = if rad.is_finite() { rad } else { DEFAULT_AIM_SENSITIVITY }.clamp(0.00005, 0.05);
    mutate_key("AimSensitivity", &["MouseSensitivity"], &clamped.to_string())
}

pub(crate) fn stick_sensitivity() -> f32 {
    load_bindings().map_or(0.135, |b| b.sensitivity)
}

pub(crate) fn set_stick_sensitivity(sens: f32) -> Result<PathBuf, String> {
    let clamped = if sens.is_finite() { sens } else { 0.135 }.clamp(0.02, 0.50);
    mutate_key("Sensitivity", &[], &format!("{clamped:.3}"))
}

pub(crate) fn invert_y() -> bool {
    load_bindings().is_some_and(|b| b.aim.invert_y)
}

pub(crate) fn set_invert_y(on: bool) -> Result<PathBuf, String> {
    mutate_key("InvertY", &[], if on { "1" } else { "0" })
}

pub(crate) fn key_style() -> KeyStyle {
    load_bindings().map_or_else(KeyStyle::default, |b| b.style)
}

pub(crate) fn set_key_style(style: KeyStyle) -> Result<PathBuf, String> {
    mutate_key("KeyStyle", &["key_style"], style.as_str())
}

pub(crate) fn sprint_mode() -> SprintMode {
    load_bindings().map_or_else(SprintMode::default, |b| b.sprint_mode)
}

pub(crate) fn set_sprint_mode(mode: SprintMode) -> Result<PathBuf, String> {
    mutate_key("SprintMode", &[], mode.as_str())
}

pub(crate) fn keyboard_driving_setting() -> bool {
    load_bindings().is_some_and(|b| b.vehicle.keyboard_driving)
}

pub(crate) fn set_keyboard_driving(on: bool) -> Result<PathBuf, String> {
    mutate_key("KeyboardDriving", &["keyboard_driving"], if on { "1" } else { "0" })
}

pub(crate) fn vehicle_auto_center_mode() -> AutoCenterMode {
    load_bindings().map_or_else(AutoCenterMode::default, |b| b.vehicle.auto_center)
}

pub(crate) fn set_vehicle_auto_center_mode(mode: AutoCenterMode) -> Result<PathBuf, String> {
    mutate_key("VehicleAutoCenter", &["vehicle_auto_center"], mode.as_str())
}

pub(crate) fn native_actions_enabled() -> bool {
    load_bindings().is_some_and(|b| b.native_actions.enabled)
}

pub(crate) fn set_native_actions_enabled(on: bool) -> Result<PathBuf, String> {
    mutate_key("NativeActions", &["native_actions"], if on { "1" } else { "0" })
}

pub(crate) fn wheel_weapon_switch_enabled() -> bool {
    load_bindings().is_some_and(|b| b.native_actions.wheel_weapon_switch)
}

pub(crate) fn set_wheel_weapon_switch_enabled(on: bool) -> Result<PathBuf, String> {
    mutate_key("WheelWeaponSwitch", &["wheel_weapon_switch"], if on { "1" } else { "0" })
}

pub(crate) fn wheel_zoom_enabled() -> bool {
    load_bindings().is_some_and(|b| b.native_actions.wheel_zoom)
}

pub(crate) fn set_wheel_zoom_enabled(on: bool) -> Result<PathBuf, String> {
    mutate_key("WheelZoom", &["wheel_zoom"], if on { "1" } else { "0" })
}

pub(crate) fn format_binding(control_key: &str) -> String {
    let Some(b) = load_bindings() else {
        return "(off)".to_owned();
    };
    let fmt_list = |vks: &[u8]| -> String {
        if vks.is_empty() {
            "(unbound)".to_owned()
        } else {
            vks.iter().copied().map(vk_name).collect::<Vec<_>>().join(", ")
        }
    };
    let fmt_one = |vk: u8| -> String {
        if vk == 0 { "(unbound)".to_owned() } else { vk_name(vk) }
    };
    if let Some(list) = listed_keys(&b, control_key) {
        return fmt_list(&list);
    }
    if control_key.eq_ignore_ascii_case("Handbrake") {
        return fmt_one(b.handbrake);
    }
    if control_key.eq_ignore_ascii_case("Horn") {
        return fmt_one(b.horn);
    }
    if control_key.eq_ignore_ascii_case("AircraftYawLeft") {
        return fmt_one(b.aircraft_yaw_left);
    }
    if control_key.eq_ignore_ascii_case("AircraftYawRight") {
        return fmt_one(b.aircraft_yaw_right);
    }
    if control_key.eq_ignore_ascii_case("Headlights") {
        return fmt_one(b.native_actions.headlights);
    }
    if control_key.eq_ignore_ascii_case("QuickThrow") {
        return fmt_one(b.native_actions.quick_throw);
    }
    if control_key.eq_ignore_ascii_case("SwitchShoulder") {
        return fmt_one(b.native_actions.switch_shoulder);
    }
    if control_key.eq_ignore_ascii_case("Dive") {
        return fmt_one(b.native_actions.dive);
    }
    if control_key.eq_ignore_ascii_case("VehicleAim") {
        return fmt_one(b.native_actions.vehicle_aim);
    }
    if control_key.eq_ignore_ascii_case("RightStickMouse") {
        return fmt_one(b.right_stick_mouse);
    }
    "(unknown)".to_owned()
}

/// The keys of a control that takes a list (the buttons, the movement keys,
/// Sprint, Focus, MenuConfirm and the Simple rows); `None` for a one-key action.
fn listed_keys(b: &Bindings, control_key: &str) -> Option<Vec<u8>> {
    if control_key.eq_ignore_ascii_case("Sprint") {
        return Some(b.sprint.clone());
    }
    if control_key.eq_ignore_ascii_case("Focus") {
        return Some(b.focus.clone());
    }
    if control_key.eq_ignore_ascii_case("MenuConfirm") {
        return Some(b.menu_confirm.clone());
    }
    let (row, style) = match simple_row(control_key) {
        Some(row) => (SIMPLE_DEFAULTS[row].0, KeyStyle::Simple),
        None => (control_key, KeyStyle::Smart),
    };
    let (buttons, axes) = b.rows(style);
    if let Some((_, bit)) = BUTTONS.iter().find(|(n, _)| n.eq_ignore_ascii_case(row)) {
        return Some(buttons.iter().filter(|&&(_, bt)| bt == *bit).map(|&(vk, _)| vk).collect());
    }
    AXES.iter().position(|n| n.eq_ignore_ascii_case(row)).map(|idx| axes[idx].clone())
}

/// A list after an F10 rebind: the new key replaces the first, the others stay
/// (`Shift, Enter` rebound to X is `X, Enter`).
fn rebound(old: &[u8], vk: u8) -> Vec<u8> {
    std::iter::once(vk).chain(old.iter().skip(1).copied().filter(|&k| k != vk)).collect()
}

pub(crate) fn set_binding(control_key: &str, vk: Option<u8>) -> Result<PathBuf, String> {
    let aliases = CONTROLS
        .iter()
        .find(|m| m.key.eq_ignore_ascii_case(control_key))
        .map_or(&[][..], |m| m.aliases);
    save_edit(|text| {
        let b = parse_bindings(text, true)?;
        let val = match vk {
            None => "none".to_owned(),
            Some(vk) => {
                let old = listed_keys(&b, control_key).unwrap_or_default();
                rebound(&old, vk).into_iter().map(vk_name).collect::<Vec<_>>().join(", ")
            }
        };
        Ok(upsert_ini_key(text, control_key, aliases, &val))
    })
}

/// The default file, in the key style the player chose.
pub(crate) fn reset_defaults() -> Result<PathBuf, String> {
    save_edit(|text| {
        let style = parse_bindings(text, false).map_or_else(|_| KeyStyle::default(), |b| b.style);
        Ok(upsert_ini_key(DEFAULT_BINDINGS_INI, "KeyStyle", &["key_style"], style.as_str()))
    })
}

/// The cursor is hidden: mouse and keyboard on, F10 closed, not unlocked via F6,
/// and the cursor held at the window's centre for the look.
pub(crate) fn hides_cursor() -> bool {
    enabled()
        && !MENU_OPEN.load(Relaxed)
        && !USER_UNLOCKED.load(Relaxed)
        && (crate::mouselook::captured() || mouse().centered)
}

/// The trainer menu's file names (the optional trainer the launcher can turn on).
const TRAINER_MENU_FILE: &str = "AshleysUtils.asi";
const TRAINER_INI_FILE: &str = "AshleysUtils.ini";

/// The keys that open the trainer menu, one per byte (0 = none), while the
/// menu is loaded. The light trigger keys give way to them.
static TRAINER_KEYS: AtomicU32 = AtomicU32::new(0);

fn trainer_keys() -> [u8; 4] {
    TRAINER_KEYS.load(Relaxed).to_le_bytes()
}

/// The trainer menu's settings file, when the mod loader loads the menu:
/// mods are on and the menu is in `BEER_MODS_DIR` (where the launcher puts
/// it) or in the `mods` folder beside beer.exe.
fn trainer_ini() -> Option<&'static Path> {
    static INI: OnceLock<Option<PathBuf>> = OnceLock::new();
    INI.get_or_init(|| {
        if std::env::var("BEER_NO_MODS").is_ok_and(|v| v.trim() == "1") {
            return None;
        }
        let set = std::env::var_os("BEER_MODS_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
        let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("mods")));
        trainer_ini_in(set.into_iter().chain(beside))
    })
    .as_deref()
}

fn trainer_ini_in(dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    dirs.into_iter()
        .find(|dir| {
            std::fs::read_dir(dir).is_ok_and(|mut entries| {
                entries.any(|entry| {
                    entry.is_ok_and(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(TRAINER_MENU_FILE))
                })
            })
        })
        .map(|dir| dir.join(TRAINER_INI_FILE))
}

/// The trainer menu's open key from its settings (`menu_open_bind`, a
/// virtual key number; in a `16|85` chord the modifiers are left out).
/// Before the menu has written its file, or without the line, it opens with
/// its default, U.
fn trainer_menu_keys(ini: Option<&str>) -> [u8; 4] {
    let modifier = |vk: u8| matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
    let value = ini.and_then(|text| {
        text.lines().find_map(|line| {
            let (key, value) = line.split(';').next()?.split_once('=')?;
            key.trim().eq_ignore_ascii_case("menu_open_bind").then(|| value.trim().to_owned())
        })
    });
    let Some(value) = value else { return [b'U', 0, 0, 0] };
    let mut keys = [0u8; 4];
    let found = value
        .split('|')
        .filter_map(|part| part.trim().parse::<u32>().ok())
        .filter_map(|vk| u8::try_from(vk).ok())
        .filter(|&vk| vk != 0 && vk != 0xFF && !modifier(vk));
    for (slot, vk) in keys.iter_mut().zip(found) {
        *slot = vk;
    }
    keys
}

/// Reads the trainer menu's key again (the menu can change it in game).
/// Nothing is read while the trainer is not loaded, or while the analog
/// triggers (the only keys that give way to it) are off.
fn refresh_trainer_keys() {
    if !analog_triggers_enabled() {
        return;
    }
    let Some(ini) = trainer_ini() else { return };
    let keys = trainer_menu_keys(std::fs::read_to_string(ini).ok().as_deref());
    let packed = u32::from_le_bytes(keys);
    if TRAINER_KEYS.swap(packed, Relaxed) != packed {
        let names: Vec<_> = keys.iter().filter(|&&vk| vk != 0).map(|&vk| vk_name(vk)).collect();
        tracing::info!(keys = ?names, "mouse and keyboard: the trainer menu's key is kept free of the light trigger keys");
    }
}

/// The analog triggers (`analog_triggers` in settings.ini and F10; its
/// default is `BEER_ANALOG_TRIGGERS`, off unless `1`). Off, mouse buttons and
/// keys press the triggers fully, as they always have, and the game's
/// trigger minigames are not looked for.
pub(crate) fn analog_triggers_enabled() -> bool {
    static DEFAULT: OnceLock<bool> = OnceLock::new();
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let default = *DEFAULT.get_or_init(|| {
        std::env::var("BEER_ANALOG_TRIGGERS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    });
    let on = crate::settings::analog_triggers().unwrap_or(default);
    if on && !LOGGED.swap(true, Relaxed) {
        tracing::info!(
            "mouse and keyboard: analog triggers on (BEER_ANALOG_TRIGGERS or analog_triggers): \
             safe drills ramp pressure, workouts click, U / O hold half pressure"
        );
    }
    on
}

/// Following the game's controller layout (`pad_layout` in settings.ini
/// and F10; its default is `BEER_PAD_LAYOUT`, off unless `1`). Off, the
/// keys press the buttons they are bound to, as they always have, and the
/// game's layout is not read.
pub(crate) fn pad_layout_enabled() -> bool {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let on = crate::settings::pad_layout().unwrap_or_else(pad_layout_default);
    if on && !LOGGED.swap(true, Relaxed) {
        tracing::info!(
            "mouse and keyboard: following the game's controller layout (BEER_PAD_LAYOUT or pad_layout): \
             the Smart keys and key caps follow the game's on-foot and driving layouts"
        );
    }
    on
}

fn pad_layout_default() -> bool {
    static DEFAULT: OnceLock<bool> = OnceLock::new();
    *DEFAULT.get_or_init(|| {
        std::env::var("BEER_PAD_LAYOUT")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

/// Whether the key caps for the game's other layouts were made at the start.
static LAYOUT_CAPS: AtomicBool = AtomicBool::new(false);

pub(crate) fn layout_caps_made() -> bool {
    LAYOUT_CAPS.load(Relaxed)
}

/// How held mouse buttons and the light trigger keys press LT and RT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TriggerMode {
    /// Full presses only.
    #[default]
    Off,
    /// A workout's trigger pair: clicks press at once, and the light keys
    /// can still hold and trim a lighter pressure.
    Digital,
    /// The safe drill's pair: held buttons ramp the pressure up and down.
    Scripted,
    /// Anywhere else while `RightStickMouse` is held: the light keys hold
    /// and trim a pressure. The seat is kept, so changing seats starts a
    /// fresh pair of holds.
    Manual(Seat),
}

impl TriggerMode {
    fn select(available: bool, seat: Seat, context: TriggerContext, manual: bool) -> Self {
        if !available {
            Self::Off
        } else if seat == Seat::None && context == TriggerContext::Drill {
            Self::Scripted
        } else if seat == Seat::None && context == TriggerContext::Digital {
            Self::Digital
        } else if manual {
            Self::Manual(seat)
        } else {
            Self::Off
        }
    }

    fn paired(self) -> bool {
        matches!(self, Self::Digital | Self::Scripted)
    }

    /// Each side's trim while its light key is held: -1, 0 or 1. `None`
    /// lets that side go; `Some(0)` holds its pressure where it is. Ctrl
    /// (unless it is the stick modifier), Tab and Enter belong to shortcuts.
    /// `reserved` are keys another program owns (the trainer menu's key):
    /// they never hold or trim a trigger.
    fn trim(self, b: &Bindings, reserved: [u8; 4], held: impl Fn(u8) -> bool) -> [Option<i8>; 2] {
        let ctrl_shortcut = held(0x11)
            && !(matches!(b.right_stick_mouse, 0x11 | 0xA2 | 0xA3) && held(b.right_stick_mouse));
        if self == Self::Off || ctrl_shortcut || held(0x09) || held(0x0D) {
            return [None; 2];
        }
        let down = |vk| vk != 0 && !reserved.contains(&vk) && held(vk);
        [0, 1].map(|i| {
            down(b.light_triggers[i]).then(|| {
                let [lower, higher] = b.trigger_trim[i];
                i8::from(down(higher)) - i8::from(down(lower))
            })
        })
    }
}

/// The ramps and held pressures of both triggers. They live with the mouse
/// so losing the focus or the capture lets go of them with its motion.
#[derive(Default)]
struct AnalogTriggers {
    mode: TriggerMode,
    level: [f32; 2],
    pressure: [Option<f32>; 2],
    last: Option<Instant>,
    /// A trigger held as a trigger minigame ended: it presses nothing in the
    /// world until it is let go.
    held_over: [bool; 2],
}

impl AnalogTriggers {
    fn step(&mut self, now: Instant, mode: TriggerMode, held: [bool; 2], trim: [Option<i8>; 2]) {
        if self.mode != mode {
            self.mode = mode;
            self.pressure = [None; 2];
            self.level = [0.0; 2];
            self.last = None;
        }
        if !mode.paired() {
            // A trigger still down when the minigame finishes must be released
            // before it can become a full digital press in the world.
            for (over, down) in self.held_over.iter_mut().zip(held) {
                *over &= down;
            }
            if mode == TriggerMode::Off {
                return;
            }
        } else {
            self.held_over = held;
        }
        // A hitch counts as at most 100 ms, so it cannot jump the pressure.
        let dt = self.last.replace(now).map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.1));
        for i in 0..2 {
            // A full sweep takes 800 ms. Each hold starts at half, even with
            // a trim key already down.
            self.pressure[i] = trim[i].map(|dir| match self.pressure[i] {
                None => 0.5,
                Some(p) => (p + f32::from(dir) * dt / 0.8).clamp(0.0, 1.0),
            });
            if self.pressure[i].is_some() {
                // No mouse squeeze builds up hidden behind a hold.
                self.level[i] = 0.0;
            } else if mode == TriggerMode::Scripted {
                let rate = if held[i] { 0.8 } else { -0.6 };
                self.level[i] = (self.level[i] + rate * dt).clamp(0.0, 1.0);
            }
        }
    }

    fn finish(&self, mut pad: PadState) -> PadState {
        for (i, trigger) in [&mut pad.left_trigger, &mut pad.right_trigger].into_iter().enumerate() {
            if self.mode == TriggerMode::Scripted {
                *trigger = self.pressure[i].unwrap_or(self.level[i]);
            } else if let Some(p) = self.pressure[i] {
                // A full click wins over a lighter hold.
                *trigger = trigger.max(p);
            }
        }
        pad
    }
}

fn manual_stick_held(b: &Bindings, unlocked: bool, held: impl Fn(u8) -> bool) -> bool {
    !unlocked && b.right_stick_mouse != 0 && held(b.right_stick_mouse) && !held(0x0D) && !held(0x09)
}

#[derive(Default)]
struct Mouse {
    window: usize,
    triggers: AnalogTriggers,
    /// The game's layout in use, kept while a key moved by a rescan is held.
    routing: HeldLayout,
    velocity: [f32; 2],
    stick: [f32; 2],
    /// Positional 360-degree virtual stick for Weapon Wheel (`Tab`), `Alt`
    /// (`RightStickMouse`), and locked-camera minigames (hotwiring/lockpicking):
    /// stays rock-steady at its exact angle when the mouse stops moving.
    pos_stick: [f32; 2],
    /// 0 = inactive, 1 = radial wheel, 2 = Alt right-stick, 3 = locked-camera minigame.
    pos_mode: u8,
    /// Last instant a keyboard Right-Stick key (`I/J/K/L`) was held (1.5 s grace
    /// window in vehicles so alternating `WASD` + `IJKL` keeps `W`/`S` on Left Stick).
    last_look_key: Option<Instant>,
    last: Option<Instant>,
    last_motion: Option<Instant>,
    centered: bool,
}

fn mouse() -> MutexGuard<'static, Mouse> {
    static STATE: OnceLock<Mutex<Mouse>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor's displacement from the client area's centre, and the cursor
/// put back there; `None` without the focus, or with the cursor outside
/// the client area before the look has it.
fn recenter(hwnd: HWND, centered: bool) -> Option<[i32; 2]> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: plain Win32 queries on a window of this process.
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut top_left = POINT { x: 0, y: 0 };
        let mut bottom_right = POINT { x: rect.right, y: rect.bottom };
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut top_left) == 0
            || windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut bottom_right) == 0
            || wm::GetCursorPos(&mut cursor) == 0
            || wm::GetForegroundWindow() != hwnd
        {
            return None;
        }
        // Not pulled from the title bar or outside before the look has it.
        if !centered
            && (cursor.x < top_left.x || cursor.x >= bottom_right.x || cursor.y < top_left.y || cursor.y >= bottom_right.y)
        {
            return None;
        }
        let center = POINT {
            x: top_left.x + (bottom_right.x - top_left.x) / 2,
            y: top_left.y + (bottom_right.y - top_left.y) / 2,
        };
        let delta = [cursor.x - center.x, cursor.y - center.y];
        if delta != [0, 0] && wm::SetCursorPos(center.x, center.y) == 0 {
            return None;
        }
        Some(delta)
    }
}

impl Mouse {
    /// The focus left and came back between polls: let go of the analog
    /// triggers before any new click is sampled.
    /// Whether it did.
    fn sync_focus(&mut self, focus_lost: &AtomicBool) -> bool {
        let lost = focus_lost.swap(false, Acquire);
        if lost {
            self.triggers = AnalogTriggers::default();
        }
        lost
    }

    fn update_look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
            crate::vehicle::note_mouse_motion();
        }
        if self.last_motion.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40)) {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32().max(0.001);
        let weight = 1.0 - (-seconds / 0.020).exp();
        // Velocity filtered before it is limited: clamping bursts first
        // loses motion at low frame rates.
        for (v, d) in self.velocity.iter_mut().zip([delta[0] as f32, -(delta[1] as f32)]) {
            let target = d * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let length = self.velocity[0].hypot(self.velocity[1]);
        if length <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            // Small movements past the controller's dead zone, direction kept.
            let gain = (0.24 + 0.76 * length.min(1.0)) / length;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }

    /// Positional 360-degree virtual thumbstick: integrates mouse counts inside the
    /// unit circle and holds exact angle & deflection steady when the mouse stops.
    fn update_positional_stick(&mut self, delta: [i32; 2], sensitivity: f32) {
        let scale = sensitivity * 0.06;
        let mut x = self.pos_stick[0] + (delta[0] as f32) * scale;
        let mut y = self.pos_stick[1] - (delta[1] as f32) * scale;
        let r = x.hypot(y);
        if r > 1.0 {
            x /= r;
            y /= r;
        }
        self.pos_stick = [x, y];
        self.stick = [x, y];
    }
}

fn normalize_unit_circle(x: f32, y: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len > 1.0 { (x / len, y / len) } else { (x, y) }
}

/// Evaluates the virtual gamepad state for the current seat, UI mode, and
/// held keys, with no trigger held over from a minigame.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn eval_pad(
    b: &Bindings,
    held: impl Fn(u8) -> bool,
    keys: &[KeyState],
    seat: Seat,
    cinematic: bool,
    radial_wheel: bool,
    ui: UiMode,
    ui_pad: PadState,
    sprint_buttons: u32,
    mouse_stick: [f32; 2],
) -> PadState {
    eval_pad_with(
        b, held, keys, seat, cinematic, radial_wheel, ui, ui_pad, sprint_buttons, mouse_stick,
        GameplayControls::default(),
    )
}

const LT: u32 = 1 << 14;
const RT: u32 = 1 << 15;

/// The pad buttons in the order of the game's `0x3000..0x300f` pad sources.
const PAD_SOURCES: [u32; 16] = [
    UP, RIGHT, DOWN, LEFT, Y, B, A, X, LEFT_SHOULDER, LT, LEFT_STICK, RIGHT_SHOULDER, RT, RIGHT_STICK, VIEW, MENU,
];

/// What the gameplay keys press besides their rows: the game's layout to
/// follow (the default layout presses each button as bound), and the
/// triggers held across a trigger minigame's end.
#[derive(Clone, Copy, Default)]
struct GameplayControls {
    layout: PadLayout,
    blocked_triggers: [bool; 2],
}

/// The buttons `pressed` presses on `layout`. Each is read from the
/// original mask, so swaps and cycles cannot cascade.
fn route_bits(layout: PadLayout, pressed: u32) -> u32 {
    if pressed == 0 || layout == PadLayout::default() {
        return pressed;
    }
    let mut routed = 0;
    for (source, bit) in PAD_SOURCES.into_iter().enumerate() {
        if pressed & bit != 0 {
            routed |= PAD_SOURCES[usize::from(layout.source(source as u8))];
        }
    }
    routed
}

impl GameplayControls {
    fn route(self, buttons: u32, left_trigger: f32, right_trigger: f32) -> (u32, f32, f32) {
        let pressed = buttons | if left_trigger > 0.0 { LT } else { 0 } | if right_trigger > 0.0 { RT } else { 0 };
        let routed = route_bits(self.layout, pressed);
        (routed & !(LT | RT), f32::from(u8::from(routed & LT != 0)), f32::from(u8::from(routed & RT != 0)))
    }
}

/// The on-foot layout to follow: none where the file says so, or where a
/// layout would leave a needed button (A, B, X, the left stick click)
/// without a key, as a deliberate unbind can.
fn on_foot_layout(b: &Bindings, layout: PadLayout) -> PadLayout {
    const PRIMARY: u32 = A | B | X | LEFT_STICK;
    if !b.auto_pad_layout || route_bits(layout, b.bound_pad) & PRIMARY != PRIMARY {
        return PadLayout::default();
    }
    layout
}

/// The prompt key caps for the on-foot layout in use (the poll's own pick,
/// a held rescan included).
fn foot_caps(layout: PadLayout) -> beer_game::prompts::KeyCapLayout {
    use beer_game::prompts::KeyCapLayout;
    if layout == PadLayout::default() {
        return KeyCapLayout::default();
    }
    KeyCapLayout::foot(|source| layout.source(source))
}

/// The prompt key caps while driving on `layout`.
fn driving_caps(b: &Bindings, seat: Seat, layout: PadLayout) -> beer_game::prompts::KeyCapLayout {
    // Boats free the handbrake key. If it is then the first fire key, its
    // cap shows at fire's button.
    let boat_fire =
        seat == Seat::BoatDriver && b.handbrake != 0 && driving_fire_keys(b, 0).next() == Some(b.handbrake);
    let literal = if seat == Seat::Driver { &b.land_literals } else { &b.boat_literals };
    beer_game::prompts::KeyCapLayout::driving_with_literals(
        |source| match source {
            6 if boat_fire => Some(layout.source(11)),
            11 if boat_fire => None,
            // Without a Horn key the left stick's own keys honk, unrouted.
            10 if b.horn == 0 => Some(10),
            6 if seat == Seat::BoatDriver || b.handbrake == 0 => None,
            _ => Some(layout.source(source)),
        },
        literal,
    )
}

fn lean_key(vk: u8) -> bool {
    matches!(vk, 0x10 | 0x11 | 0xA0..=0xA3)
}

/// The keys that fire while driving: the mouse buttons of RT, and the RB keys.
fn driving_fire_keys(b: &Bindings, handbrake: u8) -> impl Iterator<Item = u8> + '_ {
    b.axes[1]
        .iter()
        .copied()
        .filter(|&vk| is_mouse_button(vk))
        .chain(b.buttons.iter().filter_map(|&(vk, bit)| (bit == RIGHT_SHOULDER).then_some(vk)))
        .filter(move |&vk| vk != 0 && vk != b.horn && vk != handbrake && !lean_key(vk))
}

fn reserved_land_key(b: &Bindings, vk: u8) -> bool {
    vk == b.handbrake || vk == b.horn || lean_key(vk)
}

/// A button's keys that still press it in a car.
fn literal_keys(b: &Bindings, bit: u32) -> impl Iterator<Item = u8> + '_ {
    b.buttons.iter().filter_map(move |&(vk, button)| {
        (button == bit && vk != 0 && !reserved_land_key(b, vk) && !matches!(vk, WHEEL_UP | WHEEL_DOWN)).then_some(vk)
    })
}

/// The keys of the driving prompt's key caps.
fn driving_keys_of(b: &Bindings) -> Vec<(beer_core::pad::PadControl, Vec<u8>)> {
    use beer_core::pad::PadControl as C;
    let key = |vk| if vk == 0 { Vec::new() } else { vec![vk] };
    let mut horn = key(b.horn);
    if horn.is_empty() {
        horn.extend(b.buttons.iter().filter_map(|&(vk, button)| (button == LEFT_STICK && !lean_key(vk)).then_some(vk)));
    }
    let mut fire = Vec::new();
    for vk in driving_fire_keys(b, b.handbrake) {
        if !fire.contains(&vk) {
            fire.push(vk);
        }
    }
    let literal = |bit| literal_keys(b, bit).collect();
    vec![
        (C::LeftStick, horn),
        (C::A, key(b.handbrake)),
        (beer_game::prompts::LITERAL_A_SLOT, literal(A)),
        (C::X, literal(X)),
        (C::B, literal(B)),
        (C::LeftTrigger, b.axes[4].clone()),
        (C::RightTrigger, b.axes[5].clone()),
        (C::RightShoulder, fire),
    ]
}

/// A rescan that would move a continuous press waits as a whole until it is
/// let go: mixing old and new routes can collide, and the prompts could not
/// be turned back.
#[derive(Default)]
struct HeldLayout {
    seat: Option<Seat>,
    layout: PadLayout,
    down: [u64; 4],
}

impl HeldLayout {
    fn select(&mut self, b: &Bindings, seat: Seat, next: PadLayout, keys: &[KeyState], held: impl Fn(u8) -> bool) -> PadLayout {
        let mut down = [0u64; 4];
        let index = |vk: u8| (usize::from(vk / 64), 1u64 << (vk % 64));
        for vk in keys
            .iter()
            .map(|key| key.virtual_key)
            .chain([1, 2, 4, 5, 6, WHEEL_UP, WHEEL_DOWN].into_iter().filter(|&vk| held(vk)))
        {
            let (word, bit) = index(vk);
            down[word] |= bit;
        }
        let previous = std::mem::replace(&mut self.down, down);
        let same_seat = self.seat.replace(seat) == Some(seat);
        if same_seat && self.layout != next {
            let continuous = |vk| {
                key_sides(vk).into_iter().any(|side| {
                    let (word, bit) = index(side);
                    previous[word] & down[word] & bit != 0
                })
            };
            let moved = |source| self.layout.source(source) != next.source(source);
            let axis = |i: usize, source| moved(source) && b.axes[i].iter().copied().any(continuous);
            let button = b.buttons.iter().any(|&(vk, bit)| {
                (seat == Seat::None || matches!(bit, Y | RIGHT_SHOULDER))
                    && continuous(vk)
                    && PAD_SOURCES.iter().position(|&mask| mask == bit).is_some_and(|i| moved(i as u8))
            });
            let other = if seat == Seat::None {
                axis(0, 9) || axis(1, 12) || (moved(6) && b.sprint.iter().copied().any(continuous))
            } else {
                axis(4, 9)
                    || axis(5, 12)
                    || axis(0, 9)
                    || (moved(10) && b.horn != 0 && continuous(b.horn))
                    || (seat == Seat::Driver && moved(6) && b.handbrake != 0 && continuous(b.handbrake))
                    || b.axes[1].iter().any(|&vk| continuous(vk) && moved(if is_mouse_button(vk) { 11 } else { 12 }))
            };
            if button || other {
                return self.layout;
            }
        }
        self.layout = next;
        next
    }
}

/// Evaluates the virtual gamepad state for the current seat, UI mode, and
/// held keys. The LT / RT keys of `controls.blocked_triggers` press nothing:
/// held as a trigger minigame ended, they wait to be let go. With a layout
/// in `controls`, the gameplay keys press the buttons the game's layout
/// moved their actions to; menus, the radial wheel, Quick Navigation and
/// the UI's own pad stay literal.
#[allow(clippy::too_many_arguments)]
fn eval_pad_with(
    b: &Bindings,
    held: impl Fn(u8) -> bool,
    keys: &[KeyState],
    seat: Seat,
    cinematic: bool,
    radial_wheel: bool,
    ui: UiMode,
    ui_pad: PadState,
    sprint_buttons: u32,
    mouse_stick: [f32; 2],
    controls: GameplayControls,
) -> PadState {
    let in_world = ui == UiMode::None;
    // The Simple rows are the pad's buttons in any seat.
    let seat = if b.style == KeyStyle::Simple { Seat::None } else { seat };
    // On the title's menus and map a `MenuConfirm` key is A alone: Space
    // confirms there, and in the world it is still only what its rows say.
    let menu_keys: &[u8] = if in_world { &[] } else { &b.menu_confirm };
    // Holding D-Pad Down opens the game's Quick Navigation / Camera overlay
    // (`CINEMATIC [Esc]`, `MARKERS [Tab][Q]`, `CAMERA 1/2/3 [Space]`); yield
    // Space handbrake and aircraft yaw/shoot overrides so overlay buttons work
    // natively in cars and aircraft while keeping W/S/A/D driving intact.
    let quick_nav_held = in_world
        && b.buttons
            .iter()
            .any(|&(vk, bit)| bit == DOWN && vk != 0 && held(vk));
    let driving = in_world && matches!(seat, Seat::Driver | Seat::BoatDriver);
    let handbrake_active =
        in_world && seat == Seat::Driver && !cinematic && !quick_nav_held && b.handbrake != 0;
    // A Horn key honks while driving; without one the LS keys do, as before.
    let horn_active = driving && !cinematic && !quick_nav_held && !radial_wheel && b.horn != 0;
    let piloting = in_world && seat == Seat::AircraftPilot && !quick_nav_held;
    let yaw_left_vk = if piloting { b.aircraft_yaw_left } else { 0 };
    let yaw_right_vk = if piloting { b.aircraft_yaw_right } else { 0 };
    let yaw_stole_rb = piloting
        && b.buttons.iter().any(|&(vk, bit)| {
            bit == RIGHT_SHOULDER && vk != 0 && (vk == yaw_left_vk || vk == yaw_right_vk)
        });
    let space_is_only_x = b.buttons.iter().any(|&(vk, bit)| vk == 0x20 && bit == X)
        && !b.buttons.iter().any(|&(vk, bit)| vk == 0x20 && bit != X);
    let shoot_fallback_vk =
        if yaw_stole_rb && space_is_only_x && yaw_left_vk != 0x20 && yaw_right_vk != 0x20 {
            0x20
        } else {
            0
        };
    // While aiming on foot with `NativeActions = 1`, suppress the `SwitchShoulder` key
    // (default `X`) from pressing Xbox pad buttons (e.g. `X = Space, X`) so it only fires
    // native `INPUT_SWITCH_SHOULDER` without jumping/rolling/reloading.
    let aiming_on_foot = in_world
        && seat == Seat::None
        && !radial_wheel
        && b.axes[0].iter().copied().any(&held);
    let suppress_shoulder_vk = if aiming_on_foot
        && b.native_actions.enabled
        && b.native_actions.switch_shoulder != 0
    {
        b.native_actions.switch_shoulder
    } else {
        0
    };

    let mut buttons = b
        .buttons
        .iter()
        .filter(|&&(vk, bit)| {
            !(driving && lean_key(vk) && (bit != LEFT_STICK || b.horn != 0))
                && !(horn_active && vk == b.horn)
                && !(handbrake_active && vk == b.handbrake)
                && !(yaw_left_vk != 0 && vk == yaw_left_vk)
                && !(yaw_right_vk != 0 && vk == yaw_right_vk)
                && !(shoot_fallback_vk != 0 && vk == shoot_fallback_vk)
                && !(suppress_shoulder_vk != 0 && vk == suppress_shoulder_vk)
                && !menu_keys.contains(&vk)
                && held(vk)
        })
        .fold(0, |v, &(_, bit)| v | bit);

    if menu_keys.iter().copied().any(&held) {
        buttons |= A;
    }
    // Driving's own actions, which follow the game's driving layout.
    let mut vehicle_actions = 0;
    if horn_active && held(b.horn) {
        vehicle_actions |= LEFT_STICK;
    }
    if handbrake_active && held(b.handbrake) {
        vehicle_actions |= A;
    }
    if yaw_left_vk != 0 && held(yaw_left_vk) {
        buttons |= X;
    }
    if yaw_right_vk != 0 && held(yaw_right_vk) {
        buttons |= B;
    }
    if shoot_fallback_vk != 0 && held(shoot_fallback_vk) {
        buttons |= RIGHT_SHOULDER;
    }

    let axis_any = |vks: &[u8], skip_vk: &[u8]| -> f32 {
        u8::from(vks.iter().copied().any(|vk| !skip_vk.contains(&vk) && !menu_keys.contains(&vk) && held(vk))) as f32
    };
    let yaw_skip = [yaw_left_vk, yaw_right_vk];
    let trigger = |i: usize| {
        if controls.blocked_triggers[i] {
            0.0
        } else {
            axis_any(&b.axes[i], if piloting { &yaw_skip } else { &[] })
        }
    };
    let lt_base = trigger(0);
    let rt_base = trigger(1);
    let move_left = axis_any(&b.axes[2], &[]);
    let move_right = axis_any(&b.axes[3], &[]);
    let move_down = axis_any(&b.axes[4], &[]);
    let move_up = axis_any(&b.axes[5], &[]);
    let look_left = axis_any(&b.axes[6], &[]);
    let look_right = axis_any(&b.axes[7], &[]);
    let look_down = axis_any(&b.axes[8], &[]);
    let look_up = axis_any(&b.axes[9], &[]);

    let routed = controls.layout != PadLayout::default();
    let mut left_trigger = lt_base;
    let mut right_trigger = rt_base;
    if routed && in_world && seat == Seat::None && !radial_wheel && !quick_nav_held {
        // A sprint's A follows the layout; a sprint's stick click is asked
        // for as such and stays.
        (buttons, left_trigger, right_trigger) = controls.route(buttons | (sprint_buttons & A), lt_base, rt_base);
        buttons |= sprint_buttons & !A;
    } else {
        buttons |= sprint_buttons;
    }
    let mut left_y = move_up - move_down;

    if driving {
        // W / S are gas / brake, Shift / Ctrl lean (left stick Y), and Handbrake
        // sends A (land vehicles only). In normal driving, LMB fires RB without
        // RMB braking or strobing LB; in Cinematic Camera, RMB / LMB stay LT / RT
        // so `SPEED 1 / 2 / 3 [RMB] [LMB]` prompts work alongside W / S.
        if cinematic {
            left_trigger = left_trigger.max(move_down);
            right_trigger = right_trigger.max(move_up);
        } else {
            let lt_kb = axis_any(&b.axes[0], &[2]);
            let rt_kb = axis_any(&b.axes[1], &[1]);
            left_trigger = lt_kb.max(move_down);
            right_trigger = rt_kb.max(move_up);
            if !radial_wheel && held(1) {
                vehicle_actions |= RIGHT_SHOULDER;
            }
            if routed && !radial_wheel && !quick_nav_held {
                // Exit and fire follow the layout too; other buttons stay.
                vehicle_actions |= buttons & (Y | RIGHT_SHOULDER);
                buttons &= !(Y | RIGHT_SHOULDER);
                (vehicle_actions, left_trigger, right_trigger) =
                    controls.route(vehicle_actions, left_trigger, right_trigger);
            }
        }
        let lean_fwd = u8::from(key_held(keys, 0x10)) as f32;
        let lean_back = u8::from(key_held(keys, 0x11)) as f32;
        let lean = lean_fwd - lean_back;
        // In Cinematic / scripted vehicle cameras, let W/S also drive left_y when
        // Shift/Ctrl are not held so scripted vehicle minigames keep W/S on Left Stick.
        left_y = if cinematic && lean == 0.0 {
            move_up - move_down
        } else {
            lean
        };
    }

    // The UI's own pad and the Focus chord are never routed.
    buttons |= vehicle_actions | ui_pad.buttons;
    if in_world && b.focus.iter().copied().any(&held) {
        buttons |= LEFT_STICK | RIGHT_STICK;
    }
    left_trigger = left_trigger.max(ui_pad.left_trigger);
    right_trigger = right_trigger.max(ui_pad.right_trigger);
    let (left_x, left_y) = normalize_unit_circle(move_right - move_left, left_y);
    let (look_x, look_y) = normalize_unit_circle(look_right - look_left, look_up - look_down);
    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        // Keyboard look keys override the mouse while held; normalized to unit circle.
        right_x: if look_x != 0.0 || look_y != 0.0 { look_x } else { mouse_stick[0] },
        right_y: if look_x != 0.0 || look_y != 0.0 { look_y } else { mouse_stick[1] },
    }
}

fn positional_mode(wheel: bool, manual: bool, locked: bool, radio: bool) -> u8 {
    if wheel && !radio {
        1
    } else if manual {
        2
    } else if locked && !radio {
        3
    } else {
        0
    }
}

/// What the keyboard and mouse press on the pad at one poll.
pub(super) struct Sample {
    pub pad: PadState,
    /// Keep presses the title has not read yet ([`Taps`]): on foot in the
    /// world, where a button is a button. Elsewhere (menus, vehicles,
    /// minigames, analog trigger drills) a press is shown only while held.
    pub retain_taps: bool,
}

/// The pad mouse and keyboard make now, `keys` the keyboard's held keys as
/// the poll has them; `None` while off. `taps` is cleared when the game
/// window changes or loses the focus.
pub(super) fn sample(keys: &[KeyState], taps: &mut Taps) -> Option<Sample> {
    let b = load_bindings()?;
    let b = b.as_ref();
    let mut m = mouse();
    // SAFETY: plain Win32 queries.
    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    if MENU_OPEN.load(Relaxed) || hwnd.is_null() || pid != std::process::id() {
        crate::mouselook::set_captured(hwnd, false);
        crate::mouselook::set_right_stick_override(false);
        crate::mouselook::set_stick_routed(false);
        // A click or drag the focus or F10 interrupted is over: no button-up
        // is coming for it.
        if m.window != 0 {
            super::menumouse::cancel();
        }
        *m = Mouse::default();
        *wheel() = Wheel::default();
        crate::native_actions::clear_wheel();
        forget_buttons();
        return Some(Sample { pad: PadState::default(), retain_taps: false });
    }
    if m.window != hwnd as usize {
        *m = Mouse { window: hwnd as usize, ..Default::default() };
        taps.reset();
    }
    if m.sync_focus(&FOCUS_LOST) {
        taps.reset();
    }
    // The mouse buttons held now, a bit per virtual key.
    // SAFETY: plain Win32 queries.
    let physical = [1u8, 2, 4, 5, 6]
        .into_iter()
        .filter(|vk| unsafe { GetAsyncKeyState((*vk).into()) } < 0)
        .fold(0u32, |v, vk| v | 1 << vk);
    // On the title's menus and map the mouse is theirs (`menumouse`): its
    // buttons and wheel are not the bindings'. Back in the world, a button
    // still held from a menu's click does nothing until let go.
    let ui = crate::mouselook::ui_mode();
    let was_ui = UI_WAS_ON.swap(ui != UiMode::None, Relaxed);
    if ui != UiMode::None && !was_ui {
        forget_buttons();
        *wheel() = Wheel::default();
        crate::native_actions::clear_wheel();
    } else if ui == UiMode::None && was_ui {
        SWALLOWED.store(physical, Relaxed);
        forget_buttons();
    }
    // A button pressed while the title is held for its pipelines does
    // nothing until let go, so one held as the hold ends presses nothing.
    if beer_gpu::pipeline::holding_input() {
        SWALLOWED.fetch_or(physical, Relaxed);
        forget_buttons();
    }
    // A focus click let go where the window missed its button-up.
    FOCUS_CLICK.fetch_and(physical, Relaxed);
    SWALLOWED.fetch_and(physical, Relaxed);
    let swallowed = ignored_buttons() & physical;
    let ui_pad = super::menumouse::pad(ui, physical);
    let now = Instant::now();
    static START: OnceLock<Instant> = OnceLock::new();
    let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;
    let wheel_key = wheel().poll(ms);
    let held = |vk: u8| match vk {
        _ if ui != UiMode::None && (is_mouse_button(vk) || vk == WHEEL_UP || vk == WHEEL_DOWN) => false,
        WHEEL_UP | WHEEL_DOWN => wheel_key == Some(vk),
        _ if is_mouse_button(vk) => swallowed & (1 << vk) == 0 && (latched(vk) || physical & (1 << vk) != 0),
        _ => key_held(keys, vk),
    };

    // Hold `RightStickMouse` (default Alt) under `NativeAim = 1` to temporarily
    // pause 1:1 camera look and steer the 360-degree Right Stick with the mouse
    // (carjacking, lockpicking, fishing; ignores Alt+Enter / Alt+Tab).
    let unlocked = USER_UNLOCKED.load(Relaxed);
    let rs_mouse_held = ui == UiMode::None && manual_stick_held(b, unlocked, held);

    // The title's look takes the mouse 1:1 in the world; on its menus (or when
    // unlocked with F6) the cursor is free. On the weapon wheel (`Tab`), while
    // holding `RightStickMouse` (`Alt`), or during a locked-camera minigame
    // (hotwiring / lockpicking / fishing), the mouse drives a positional 360°
    // virtual right stick that holds its exact angle steady when you stop moving.
    let native_eligible = crate::mouselook::installed()
        && crate::mouselook::menu_or_paused().is_none()
        && !unlocked;
    crate::mouselook::set_captured(hwnd, native_eligible);
    let radial_wheel = crate::mouselook::radial_wheel_active();
    let rs_mouse = native_eligible && rs_mouse_held;
    crate::mouselook::set_right_stick_override(rs_mouse);
    let true_cinematic = crate::vehicle::is_true_cinematic_camera_active();
    // Share the seat lookup with driving below. Most contexts need no extra query.
    let current_seat = std::cell::LazyCell::new(crate::vehicle::seat);
    let context = crate::native_actions::right_stick_context(|| *current_seat);
    let native_minigame =
        ui == UiMode::None && !unlocked && !radial_wheel && context == StickContext::Minigame;
    let camera_locked = native_minigame
        || (context == StickContext::Idle
            && native_eligible
            && !radial_wheel
            && !true_cinematic
            && crate::mouselook::camera_locked_for_minigame());
    let pos_mode = positional_mode(
        radial_wheel && (native_eligible || (!crate::mouselook::installed() && !unlocked && ui == UiMode::None)),
        rs_mouse || (!crate::mouselook::installed() && !unlocked && rs_mouse_held),
        camera_locked,
        context == StickContext::Radio,
    );
    let positional_stick = pos_mode != 0;
    crate::mouselook::set_stick_routed(native_eligible && positional_stick);
    let native = native_eligible && !positional_stick;
    let elapsed = m.last.map_or(Duration::from_millis(8), |last| now.duration_since(last));
    if native {
        m.velocity = [0.0; 2];
        m.stick = [0.0; 2];
        m.pos_stick = [0.0; 2];
        m.pos_mode = 0;
        m.centered = false;
        m.last = Some(now);
    } else if positional_stick {
        if m.pos_mode != pos_mode {
            m.pos_stick = [0.0; 2];
            m.stick = [0.0; 2];
            m.pos_mode = pos_mode;
            if crate::mouselook::installed() {
                let _ = crate::mouselook::take_stick_delta();
            }
        }
        let delta = if crate::mouselook::installed() {
            crate::mouselook::take_stick_delta()
        } else if elapsed >= Duration::from_millis(8) {
            let displacement = recenter(hwnd, m.centered);
            let d = if m.centered { displacement.unwrap_or_default() } else { [0, 0] };
            m.centered = displacement.is_some();
            m.last = Some(now);
            d
        } else {
            [0, 0]
        };
        m.update_positional_stick(delta, b.sensitivity);
    } else if unlocked || (crate::mouselook::installed() && !crate::mouselook::captured()) {
        // A menu or F6 unlock: the cursor is the title's and the player's, not the look's.
        *m = Mouse {
            window: hwnd as usize,
            last_look_key: m.last_look_key,
            routing: std::mem::take(&mut m.routing),
            ..Default::default()
        };
    } else if elapsed >= Duration::from_millis(8) {
        m.pos_stick = [0.0; 2];
        m.pos_mode = 0;
        let displacement = recenter(hwnd, m.centered);
        let delta = if m.centered { displacement.unwrap_or_default() } else { [0, 0] };
        m.centered = displacement.is_some();
        m.update_look(delta, now, elapsed, b.sensitivity);
        m.last = Some(now);
    }

    // In vehicles, yield driving remaps back to pure 360° WASD Left Stick while
    // actively in a two-stick minigame (holding Alt, using I/J/K/L within 1.5 s,
    // or when the gameplay camera is locked outside Cinematic/scripted driving —
    // scripted/cinematic vehicle cameras already pass W/S to left_y in eval_pad).
    let look_keys_held = ui == UiMode::None
        && b.axes[6..10].iter().any(|vks| vks.iter().copied().any(&held));
    if look_keys_held {
        m.last_look_key = Some(now);
    }
    let look_keys_recent = look_keys_held
        || m.last_look_key
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(1500));
    let any_cinematic = crate::vehicle::is_cinematic_camera_active();
    let minigame_override =
        rs_mouse_held || look_keys_recent || native_minigame || (camera_locked && !any_cinematic);

    let seat = if ui == UiMode::None
        && !FORCE_ON_FOOT_MODE.load(Relaxed)
        && !minigame_override
        && crate::vehicle::keyboard_driving()
    {
        *current_seat
    } else {
        Seat::None
    };
    let driving = matches!(seat, Seat::Driver | Seat::BoatDriver);
    let cinematic = driving && crate::vehicle::is_cinematic_camera_active();
    let moving = b.axes[2..6].iter().any(|vks| vks.iter().copied().any(&held));
    let sprint_wanted = ui == UiMode::None && !driving && moving && b.sprint.iter().copied().any(&held);
    let sprint_buttons = lock_sprint().step(sprint_wanted, now, b.sprint_mode);

    // The analog triggers, with the switch on: in the game's trigger
    // minigames on foot (or anywhere with `RightStickMouse` held) held
    // buttons and the light keys give pressure instead of full presses.
    // Off, the triggers are pressed exactly as before.
    let mut blocked_triggers = [false; 2];
    let mut paired = false;
    let mut trigger_mode = TriggerMode::Off;
    let analog = analog_triggers_enabled();
    if analog {
        let in_world = ui == UiMode::None && crate::mouselook::menu_or_paused().is_none();
        let actual_seat = if in_world { *current_seat } else { Seat::None };
        let quick_nav = b.buttons.iter().any(|&(vk, bit)| bit == DOWN && vk != 0 && held(vk));
        let gameplay = in_world
            && !radial_wheel
            && !quick_nav
            && (actual_seat == Seat::None || rs_mouse_held)
            && crate::vehicle::in_world();
        let pair = if gameplay && actual_seat == Seat::None {
            crate::native_actions::trigger_context()
        } else {
            TriggerContext::Idle
        };
        let mode = TriggerMode::select(
            gameplay && !unlocked && context != StickContext::Radio && !beer_gpu::pipeline::holding_input(),
            actual_seat,
            pair,
            rs_mouse_held,
        );
        let down = [0, 1].map(|i| b.axes[i].iter().copied().any(&held));
        m.triggers.step(now, mode, down, mode.trim(b, trainer_keys(), held));
        paired = mode.paired();
        trigger_mode = mode;
        if gameplay && !paired {
            blocked_triggers = m.triggers.held_over;
        }
    } else {
        m.triggers = AnalogTriggers::default();
    }

    // Following the game's controller layout, with its switch on and the
    // Smart keys: on foot outside minigames and trigger drills (which want
    // literal buttons), and while keyboard driving a car or boat. Off,
    // nothing here runs and the keys press their buttons as bound.
    let mut layout = PadLayout::default();
    if pad_layout_enabled() {
        let in_world = ui == UiMode::None && crate::mouselook::menu_or_paused().is_none();
        let actual_seat = if in_world { *current_seat } else { Seat::None };
        let quick_nav = b.buttons.iter().any(|&(vk, bit)| bit == DOWN && vk != 0 && held(vk));
        let smart = b.style == KeyStyle::Smart;
        let on_foot = smart
            && in_world
            && actual_seat == Seat::None
            && !radial_wheel
            && !quick_nav
            && !any_cinematic
            && !minigame_override
            && !paired
            && crate::vehicle::in_world();
        let route_driving = smart && in_world && driving && !radial_wheel && !quick_nav && !any_cinematic;
        layout = if (on_foot && b.auto_pad_layout) || route_driving {
            let detected = crate::native_actions::pad_layout(seat);
            let next = if on_foot { on_foot_layout(b, detected) } else { detected };
            m.routing.select(b, seat, next, keys, held)
        } else {
            m.routing = HeldLayout::default();
            PadLayout::default()
        };
        let caps = if on_foot {
            foot_caps(layout)
        } else if route_driving {
            driving_caps(b, seat, layout)
        } else {
            beer_game::prompts::KeyCapLayout::default()
        };
        caps.show();
    }

    let pad = eval_pad_with(
        b,
        held,
        keys,
        seat,
        cinematic,
        radial_wheel,
        ui,
        ui_pad,
        sprint_buttons,
        m.stick,
        GameplayControls { layout, blocked_triggers },
    );
    // On foot in the world, as the player plays it, with the triggers as
    // plain buttons and the camera not unlocked.
    let retain_taps = ui == UiMode::None
        && crate::mouselook::menu_or_paused().is_none()
        && *current_seat == Seat::None
        && !radial_wheel
        && !any_cinematic
        && !minigame_override
        && !unlocked
        && trigger_mode == TriggerMode::Off
        && crate::vehicle::in_world();
    let pad = if analog { m.triggers.finish(pad) } else { pad };
    Some(Sample { pad, retain_taps })
}


/// Whether `vk` is held in `keys`. The poll reports Shift, Ctrl and Alt by
/// side only (`0xA0`..=`0xA5`, as devices do), so their generic keys
/// (`0x10`..=`0x12`, the names Shift, Ctrl and Alt) are either side's.
/// The poll reports Shift, Ctrl and Alt by side only (`0xA0`..=`0xA5`).
/// Each generic modifier (`0x10`..=`0x12`) matches either physical key.
fn key_sides(vk: u8) -> [u8; 2] {
    match vk {
        0x10 => [0xA0, 0xA1],
        0x11 => [0xA2, 0xA3],
        0x12 => [0xA4, 0xA5],
        _ => [vk, vk],
    }
}

fn key_held(keys: &[KeyState], vk: u8) -> bool {
    let sides = key_sides(vk);
    keys.iter().any(|k| sides.contains(&k.virtual_key))
}

/// A sprint click starts this long after the player starts moving (the
/// stick already pushed when the game sees it in), and holds this long.
const SPRINT_DELAY: Duration = Duration::from_millis(60);
const SPRINT_CLICK: Duration = Duration::from_millis(120);
/// `tap`: A pressed this long, then let go this long, over and over.
const SPRINT_TAP_ON: Duration = Duration::from_millis(70);
const SPRINT_TAP_OFF: Duration = Duration::from_millis(90);

/// How the optional dedicated `Sprint` key behaves while moving (`SprintMode` in bindings.ini).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SprintMode {
    /// A tapped over and over while moving (Standard layout full sprint).
    #[default]
    TapA,
    /// A held while moving (Standard layout jog / Hold-to-Sprint).
    HoldA,
    /// Left stick clicked once as the player starts moving (Standard FPS preset; crouches on default layout).
    Click,
    /// Left stick held in while moving (Standard FPS preset).
    HoldLs,
}

impl SprintMode {
    pub(crate) const ALL: [Self; 4] = [Self::TapA, Self::HoldA, Self::Click, Self::HoldLs];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::HoldLs => "hold",
            Self::TapA => "tap",
            Self::HoldA => "holda",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "click" => Self::Click,
            "hold" | "holdls" => Self::HoldLs,
            "tap" | "tapa" => Self::TapA,
            "holda" => Self::HoldA,
            _ => return None,
        })
    }
}

/// Sprint as the pad does it, while the player moves with a sprint key held
/// (never standing still, where the stick's click is another action).
#[derive(Default)]
struct Sprint {
    /// Since when sprint has been wanted.
    since: Option<Instant>,
}

impl Sprint {
    /// The pad buttons sprint presses now.
    fn step(&mut self, wanted: bool, now: Instant, mode: SprintMode) -> u32 {
        if !wanted {
            self.since = None;
            return 0;
        }
        let since = *self.since.get_or_insert(now);
        let t = now.duration_since(since);
        match mode {
            SprintMode::Click => {
                if t >= SPRINT_DELAY && t < SPRINT_DELAY + SPRINT_CLICK {
                    LEFT_STICK
                } else {
                    0
                }
            }
            SprintMode::HoldLs => LEFT_STICK,
            SprintMode::HoldA => A,
            SprintMode::TapA => {
                let period = (SPRINT_TAP_ON + SPRINT_TAP_OFF).as_micros();
                if t.as_micros() % period < SPRINT_TAP_ON.as_micros() { A } else { 0 }
            }
        }
    }
}

fn lock_sprint() -> MutexGuard<'static, Sprint> {
    static SPRINT: OnceLock<Mutex<Sprint>> = OnceLock::new();
    SPRINT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The mouse was the menus' at the last poll.
static UI_WAS_ON: AtomicBool = AtomicBool::new(false);
/// Mouse buttons held since a menu let the mouse go: ignored until let go.
static SWALLOWED: AtomicU32 = AtomicU32::new(0);
/// Mask the activating button before focus changes. The poll thread can
/// see it via GetAsyncKeyState before the window receives its button-down.
static ACTIVATING: AtomicU32 = AtomicU32::new(0);
/// The buttons whose press brought the window to the front, a bit per
/// virtual key: ignored until their button-up message.
static FOCUS_CLICK: AtomicU32 = AtomicU32::new(0);

/// The mouse buttons the bindings ignore now, a bit per virtual key.
fn ignored_buttons() -> u32 {
    SWALLOWED.load(Relaxed) | ACTIVATING.load(Acquire) | FOCUS_CLICK.load(Relaxed)
}

/// Whether this message belongs to a click that only brought the window to
/// the front: neither the title's menus (where a click is A) nor the
/// bindings see it, so tabbing back in with the mouse presses nothing. The
/// window still gets the message. Only a click in the client area counts
/// (`WM_MOUSEACTIVATE`'s hit test): one on the frame of a framed window
/// goes to the frame, and the next click inside is a click.
fn focus_click(message: u32, wparam: usize, lparam: isize) -> bool {
    match message {
        wm::WM_MOUSEACTIVATE => {
            let down = ((lparam >> 16) & 0xffff) as u32;
            let mask = if (lparam & 0xffff) as u32 != wm::HTCLIENT {
                0
            } else if down == wm::WM_XBUTTONDOWN {
                // Only the subsequent button message tells us which X button.
                (1 << 5) | (1 << 6)
            } else if let Some((vk, true)) = button_message(down, 0) {
                1 << vk
            } else {
                0
            };
            ACTIVATING.store(mask, Release);
            false
        }
        wm::WM_KILLFOCUS => {
            ACTIVATING.store(0, Relaxed);
            FOCUS_CLICK.store(0, Relaxed);
            false
        }
        _ => match button_message(message, wparam) {
            Some((vk, true)) => {
                let activating = ACTIVATING.load(Relaxed) & (1 << vk) != 0;
                if activating {
                    FOCUS_CLICK.fetch_or(1 << vk, Relaxed);
                }
                ACTIVATING.store(0, Release);
                activating
            }
            Some((vk, false)) => {
                ACTIVATING.fetch_and(!(1 << vk), Relaxed);
                FOCUS_CLICK.fetch_and(!(1 << vk), Relaxed) & (1 << vk) != 0
            }
            _ => false,
        },
    }
}

static PAD_CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

fn pad_cursor_hidden(was_hidden: bool, pad: bool, keyboard: bool, free: bool) -> bool {
    !free && !keyboard && (pad || was_hidden)
}

/// Refresh a stationary cursor on its owning window thread when the device changes.
pub(super) fn update_pad_cursor(pad: bool, keyboard: bool) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var("BEER_HIDE_PAD_CURSOR").is_ok_and(|s| flag(&s) == Some(true))) {
        return;
    }
    // A held stick must not take the pointer back immediately after mouse movement.
    static PAD_HELD: AtomicBool = AtomicBool::new(false);
    let pressed = !PAD_HELD.swap(pad, Relaxed) && pad;
    let was = PAD_CURSOR_HIDDEN.load(Relaxed);
    let hide = pad_cursor_hidden(was, pressed, keyboard, menu_open() || user_unlocked());
    if hide == was {
        return;
    }
    // SAFETY: only post a cursor refresh to our own foreground client area.
    unsafe {
        let hwnd = wm::GetForegroundWindow();
        let mut pid = 0;
        wm::GetWindowThreadProcessId(hwnd, &mut pid);
        let mut point = POINT::default();
        let mut rect = RECT::default();
        if pid != std::process::id()
            || wm::GetCursorPos(&mut point) == 0
            || wm::WindowFromPoint(point) != hwnd
            || windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point) == 0
            || wm::GetClientRect(hwnd, &mut rect) == 0
            || point.x < 0
            || point.y < 0
            || point.x >= rect.right
            || point.y >= rect.bottom
        {
            PAD_CURSOR_HIDDEN.store(false, Relaxed);
            return;
        }
        PAD_CURSOR_HIDDEN.store(hide, Relaxed);
        if wm::PostMessageW(hwnd, wm::WM_SETCURSOR, hwnd as usize, wm::HTCLIENT as isize) == 0 {
            PAD_CURSOR_HIDDEN.store(false, Relaxed);
        }
    }
}

/// The windows' message handler (`beer_gpu::on_window_input`): mouse
/// buttons and the wheel noted, the buttons forgotten with the focus, and
/// the cursor hidden over the client area while the look holds it. Every
/// message but a hidden cursor's goes on to the window as before.
pub(crate) fn window_message(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if message == wm::WM_KILLFOCUS {
        PAD_CURSOR_HIDDEN.store(false, Relaxed);
        FOCUS_LOST.store(true, Release);
        super::menumouse::cancel();
    } else if message == wm::WM_SETCURSOR && PAD_CURSOR_HIDDEN.load(Relaxed) {
        // Mouse-generated WM_SETCURSOR has a mouse message in the high word.
        if lparam == wm::HTCLIENT as isize
            && !menu_open()
            && !user_unlocked()
            // SAFETY: plain Win32 query on the window thread.
            && unsafe { wm::GetForegroundWindow() } == hwnd
        {
            // SAFETY: on the window thread, only over our client area.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return Some(1);
        }
        PAD_CURSOR_HIDDEN.store(false, Relaxed);
    }
    if !enabled() {
        return None;
    }
    if focus_click(message, wparam, lparam) {
        return None;
    }
    // Capture Mouse1..Mouse5 clicks while `F10 -> Controls` is listening for a rebind.
    if REBIND_CAPTURING.load(Acquire) {
        let mvk = match message {
            wm::WM_LBUTTONDOWN => Some(1u8),
            wm::WM_RBUTTONDOWN => Some(2u8),
            wm::WM_MBUTTONDOWN => Some(4u8),
            wm::WM_XBUTTONDOWN => Some(if ((wparam >> 16) & 0xffff) == 2 { 6u8 } else { 5u8 }),
            _ => None,
        };
        if let Some(vk) = mvk {
            REBIND_MOUSE_VK.store(vk, Release);
            return Some(0);
        }
    }
    crate::mouselook::window_message(hwnd, message, lparam);
    if !MENU_OPEN.load(Relaxed)
        && matches!(
            message,
            wm::WM_LBUTTONDOWN
                | wm::WM_RBUTTONDOWN
                | wm::WM_MBUTTONDOWN
                | wm::WM_XBUTTONDOWN
                | wm::WM_MOUSEWHEEL
        )
    {
        super::note_input(super::LastInput::KeyboardMouse);
    }
    // The title's menus and map: the cursor shows and is theirs.
    let ui = crate::mouselook::ui_mode();
    if ui != UiMode::None {
        match message {
            wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT => {
                // SAFETY: plain Win32 calls on the window's thread; a system cursor.
                unsafe { wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)) };
                return Some(1);
            }
            wm::WM_KILLFOCUS => forget_buttons(),
            _ => {
                super::menumouse::window_message(ui, hwnd, message, wparam, lparam);
            }
        }
        return None;
    }
    match message {
        wm::WM_KEYDOWN => {
            let is_repeat = (lparam & (1 << 30)) != 0;
            if !is_repeat && !MENU_OPEN.load(Relaxed) {
                match wparam {
                    0x74 /* VK_F5 */ => {
                        let next = !FORCE_ON_FOOT_MODE.fetch_xor(true, std::sync::atomic::Ordering::SeqCst);
                        tracing::info!(active = next, "mouse and keyboard: force on-foot mode toggled (F5)");
                    }
                    0x75 /* VK_F6 */ => {
                        let unlocked = !USER_UNLOCKED.fetch_xor(true, std::sync::atomic::Ordering::SeqCst);
                        if unlocked {
                            crate::mouselook::set_captured(hwnd, false);
                            // Show the arrow immediately without waiting for the next WM_SETCURSOR.
                            // SAFETY: plain Win32 call on the window's thread; a system cursor.
                            unsafe { wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)) };
                        }
                        tracing::info!(unlocked, "mouse and keyboard: cursor lock toggled (F6)");
                    }
                    0x77 /* VK_F8 */ if crate::vehicle::auto_center_hook_active() => {
                        let next = crate::vehicle::cycle_auto_center();
                        // A change that is not saved is not applied (as in F10).
                        if let Err(e) = set_vehicle_auto_center_mode(next) {
                            let previous = match next {
                                AutoCenterMode::Off => AutoCenterMode::Auto,
                                AutoCenterMode::On => AutoCenterMode::Off,
                                AutoCenterMode::Auto => AutoCenterMode::On,
                            };
                            crate::vehicle::set_auto_center_mode(previous);
                            tracing::warn!(error = %e, "mouse and keyboard: auto-center not changed (F8): bindings.ini could not be saved");
                        }
                    }
                    0xDB /* '[' */ if crate::mouselook::captured() => {
                        let previous = crate::mouselook::sensitivity();
                        let sens = crate::mouselook::adjust_sensitivity(1.0 / 1.15);
                        match set_aim_sensitivity(sens) {
                            Ok(_) => tracing::info!(aim_sensitivity = sens, "mouse and keyboard: AimSensitivity decreased ([)"),
                            Err(e) => {
                                crate::mouselook::set_sensitivity(previous);
                                tracing::warn!(error = %e, "mouse and keyboard: AimSensitivity not changed ([): bindings.ini could not be saved");
                            }
                        }
                    }
                    0xDD /* ']' */ if crate::mouselook::captured() => {
                        let previous = crate::mouselook::sensitivity();
                        let sens = crate::mouselook::adjust_sensitivity(1.15);
                        match set_aim_sensitivity(sens) {
                            Ok(_) => tracing::info!(aim_sensitivity = sens, "mouse and keyboard: AimSensitivity increased (])"),
                            Err(e) => {
                                crate::mouselook::set_sensitivity(previous);
                                tracing::warn!(error = %e, "mouse and keyboard: AimSensitivity not changed (]): bindings.ini could not be saved");
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        wm::WM_MOUSEWHEEL if !beer_gpu::pipeline::holding_input() => {
            wheel_scroll(hwnd, i32::from((wparam >> 16) as u16 as i16));
        }
        wm::WM_KILLFOCUS => {
            forget_buttons();
            crate::mouselook::clear_motion();
            crate::native_actions::clear_wheel();
        }
        wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT && hides_cursor() => {
            // SAFETY: a plain Win32 call on the window's thread.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return Some(1);
        }
        _ => {
            note_button(message, wparam);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stable_valid_external_edits_can_replace_bindings() {
        let mut watch = BindingWatch::default();
        let original = "MoveUp = W\n";
        let edited = "MoveUp = Z\n";
        assert_eq!(watch.observe(1, Some(original.into())), None);
        assert_eq!(watch.observe(1, Some(edited.into())), None);
        assert_eq!(watch.observe(1, None), None);
        assert_eq!(watch.observe(1, Some(edited.into())), None);
        assert_eq!(watch.observe(1, Some(edited.into())), Some(edited));
        assert_eq!(watch.observe(1, Some(edited.into())), None);
        assert_eq!(watch.observe(2, Some(edited.into())), None);
        assert_eq!(watch.observe(2, Some(edited.into())), Some(edited));
        for invalid in ["", "# saving", "Unknown = X", "MoveUp = bogus", "AimSensitivity = NaN", "Enabled = 0"] {
            assert!(parse_bindings(invalid, true).is_err(), "{invalid}");
        }
        let recovered = parse_bindings("Unknown = X\nMoveUp = Z\nAimSensitivity = 0.0012\n", true).unwrap();
        assert_eq!(recovered.axes[5], vec![b'Z']);
        assert_eq!(recovered.aim.sensitivity, Some(0.0012));
    }

    #[test]
    fn a_typo_at_startup_skips_its_line_only() {
        let file = "MoveUp = W, bogus\nInvertY = maybe\nHeadlights = H, J\nDive = nothing\nA = Shift, Enter\nno equals here\n";
        let b = parse(file).expect("startup reads what it can");
        assert!(b.enabled);
        assert_eq!(b.axes[5], vec![b'W']);
        assert!(!b.aim.invert_y);
        assert_eq!(b.native_actions.headlights, b'H');
        assert_eq!(b.native_actions.dive, NativeActionSettings::default().dive);
        assert_eq!(listed_keys(&b, "A"), Some(vec![0x10, 0x0D]));
        // A live edit with the same typo is refused whole.
        assert!(parse_bindings(file, true).is_err());
        // One-key actions take the first of several, live too.
        assert_eq!(parse_bindings("Headlights = H, J\n", true).unwrap().native_actions.headlights, b'H');
        // The stick sensitivity a file leaves out is the default file's.
        assert_eq!(parse("MoveUp = W\n").unwrap().sensitivity, 0.135);
    }

    #[test]
    fn an_f10_rebind_keeps_the_other_keys() {
        assert_eq!(rebound(&[0x10, 0x0D], b'X'), vec![b'X', 0x0D]);
        assert_eq!(rebound(&[0x10, 0x0D], 0x0D), vec![0x0D]);
        assert_eq!(rebound(&[], b'X'), vec![b'X']);
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        assert_eq!(listed_keys(&b, "Focus"), Some(vec![0x14, 5]));
        assert_eq!(listed_keys(&b, "Headlights"), None);
    }

    #[test]
    fn a_key_on_two_rows_read_everywhere_is_a_conflict() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        // The default file has none, in either style.
        for meta in CONTROLS {
            for vk in listed_keys(&b, meta.key).unwrap_or_default() {
                assert!(conflicts_of(&b, meta.key, vk).is_empty(), "{} {}", meta.key, vk_name(vk));
            }
        }
        // Space is X's: binding it to B too presses both.
        assert_eq!(conflicts_of(&b, "B", 0x20), vec!["Jump / Melee (X)"]);
        // The handbrake shares Space with X on purpose: no conflict either way.
        assert!(conflicts_of(&b, "Handbrake", 0x20).is_empty());
        let x_label = CONTROLS.iter().find(|m| m.key == "X").unwrap().label;
        assert!(!conflicts_of(&b, "Y", 0x20).is_empty());
        assert!(!conflicts_of(&b, "Y", 0x20).contains(&"Driving Handbrake (A)"));
        assert_eq!(conflicts_of(&b, "Y", 0x20), vec![x_label]);
        // The two styles never meet: Simple A's Enter is not Smart A's.
        // Shift is Smart A's and Simple LS's: only Simple LS is named.
        assert_eq!(conflicts_of(&b, "SimpleB", 0x10), vec!["Left Stick Click (LS)"]);
        assert_eq!(conflicts_of(&b, "SimpleB", 0x0D), vec!["A"]);
        assert!(conflicts_of(&b, "SimpleB", b'R').is_empty());
        // A row's own key is not a conflict, and an unbound key never is.
        assert!(conflicts_of(&b, "X", 0x20).is_empty());
        assert!(conflicts_of(&b, "X", 0).is_empty());
        // Once bound on two rows, both are marked.
        let both = parse_bindings(&upsert_ini_key(DEFAULT_BINDINGS_INI, "B", &[], "Space"), true).unwrap();
        assert_eq!(conflicts_of(&both, "B", 0x20), vec![x_label]);
        assert_eq!(conflicts_of(&both, "X", 0x20), vec!["Reload / Cancel (B)"]);
    }

    #[test]
    fn an_f10_save_is_made_again_over_a_save_from_elsewhere() {
        let dir = std::env::temp_dir().join(format!("beer-bindings-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bindings.ini");
        // No file yet: the loaded text is edited and the file is made.
        let (text, b) = edit_file(&path, "MoveUp = W\n", |t| Ok(upsert_ini_key(t, "B", &[], "R"))).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(listed_keys(&b, "B"), Some(vec![b'R']));
        // The launcher saves while the edit is being made: the edit is made again on its text.
        let tries = std::cell::Cell::new(0);
        let (text, _) = edit_file(&path, "", |t| {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                std::fs::write(&path, "MoveUp = Z\nB = R\n").unwrap();
            }
            Ok(upsert_ini_key(t, "X", &[], "Space"))
        })
        .unwrap();
        assert_eq!(tries.get(), 2);
        assert!(text.contains("MoveUp = Z") && text.contains("X = Space"), "{text}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // A file that keeps changing is left as the other writer made it.
        let n = std::cell::Cell::new(0);
        let Err(err) = edit_file(&path, "", |t| {
            n.set(n.get() + 1);
            std::fs::write(&path, format!("MoveUp = W\nB = {}\n", ["R", "T", "U"][n.get() - 1])).unwrap();
            Ok(upsert_ini_key(t, "X", &[], "X"))
        }) else {
            panic!("a file that keeps changing is not written");
        };
        assert!(err.contains("kept changing"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "MoveUp = W\nB = U\n");
        // An edit the live parse refuses writes nothing.
        assert!(edit_file(&path, "", |t| Ok(upsert_ini_key(t, "B", &[], "bogus"))).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "MoveUp = W\nB = U\n");
        // No private sibling file is left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Run in a child so the process-wide store and watcher use a private file.
    #[test]
    fn watch_external_saves() {
        if std::env::var_os("BEER_TEST_BINDINGS_CHILD").is_none() {
            let path = std::env::temp_dir().join(format!("beer-bindings-{}.ini", std::process::id()));
            save_atomic(&path, "MoveUp = W\n").unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "modules::gameinput::mnk::tests::watch_external_saves"])
                .env("BEER_TEST_BINDINGS_CHILD", &path)
                .env("BEER_MNK", "1")
                .env("BEER_MNK_BINDINGS", &path)
                .status()
                .unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(status.success());
            return;
        }
        let path = PathBuf::from(std::env::var_os("BEER_TEST_BINDINGS_CHILD").unwrap());
        assert_eq!(path, PathBuf::from(std::env::var_os("BEER_MNK_BINDINGS").unwrap()));
        assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
        let forward = || load_bindings().unwrap().axes[5].clone();
        assert_eq!(forward(), vec![b'W']);
        std::fs::write(&path, "MoveUp = bogus\n").unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(forward(), vec![b'W']);
        let initial = crate::mouselook::sensitivity();
        assert!(set_aim_sensitivity(0.0014).is_err());
        assert_eq!(crate::mouselook::sensitivity(), initial);
        save_atomic(&path, "MoveUp = Z\nAimSensitivity = 0.0012\n").unwrap();
        let start = Instant::now();
        while forward() != vec![b'Z'] {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(aim_sensitivity(), 0.0012);
        assert_eq!(crate::mouselook::sensitivity(), 0.0012);
        std::fs::write(&path, "MoveUp = S\n").unwrap();
        set_aim_sensitivity(0.0014).unwrap();
        assert_eq!(forward(), vec![b'S']);
        assert!(std::fs::read_to_string(&path).unwrap().contains("MoveUp = S"));
        // Block the save (the file held open without sharing writes or
        // deletes, so nothing can take its place) and check that neither the
        // live hook nor the thread-local cache sees the failed edit.
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).unwrap();
        let result = set_aim_sensitivity(0.002);
        drop(held);
        assert!(result.is_err());
        assert_eq!(aim_sensitivity(), 0.0014);
        assert_eq!(crate::mouselook::sensitivity(), 0.0014);
    }

    fn ks(vk: u8) -> KeyState {
        KeyState { virtual_key: vk, ..Default::default() }
    }

    /// The pad of `vks` held, in `seat` and `ui`.
    fn pad_of(b: &Bindings, vks: &[u8], seat: Seat, ui: UiMode) -> PadState {
        let keys: Vec<KeyState> = vks.iter().copied().filter(|vk| !is_mouse_button(*vk)).map(ks).collect();
        let held = |vk: u8| if is_mouse_button(vk) { vks.contains(&vk) } else { key_held(&keys, vk) };
        eval_pad(b, held, &keys, seat, false, false, ui, PadState::default(), 0, [0.0; 2])
    }

    /// A person's dialogue choices show the A, X, B and Y prompts at once:
    /// each names its control's first key, so no two may show Space, and
    /// the key shown must press exactly that button.
    #[test]
    fn npc_dialogue_prompts_name_distinct_keys_that_press_the_shown_button() {
        use beer_core::pad::PadControl as C;
        let rebound = parse("A = H\nX = K\nB = Space\nY = J\n").unwrap();
        for (name, b, expected) in [
            ("default", parse(DEFAULT_BINDINGS_INI).unwrap(), [0x10, 0x20, b'R', b'F']),
            ("rebound", rebound, [b'H', b'K', 0x20, b'J']),
        ] {
            let bound = bound_keys_of(&b);
            let shown = [C::A, C::X, C::B, C::Y].map(|control| bound.iter().find(|(c, _)| *c == control).unwrap().1[0]);
            assert_eq!(shown, expected, "{name}");
            assert_eq!(shown.iter().filter(|&&vk| vk == 0x20).count(), 1, "{name}");
            for (vk, button) in shown.into_iter().zip([A, X, B, Y]) {
                // A held Shift arrives as its left or right key.
                let pressed = if vk == 0x10 { 0xA0 } else { vk };
                assert_eq!(pad_of(&b, &[pressed], Seat::None, UiMode::None).buttons, button, "{name} key {vk:#x}");
            }
        }
    }

    #[test]
    fn view_sends_the_literal_button_with_default_and_custom_bindings() {
        for (b, key) in [(parse(DEFAULT_BINDINGS_INI).unwrap(), b'V'), (parse("View = M").unwrap(), b'M')] {
            assert_eq!(pad_of(&b, &[key], Seat::None, UiMode::None).buttons, VIEW);
            if key != b'V' {
                assert_eq!(pad_of(&b, &[b'V'], Seat::None, UiMode::None).buttons, 0);
            }
        }
    }

    #[test]
    fn a_menu_confirm_key_is_a_alone_on_menus_and_itself_in_the_world() {
        let b = parse("A = Shift, Enter\nX = Space, X\nLT = Space\nMenuConfirm = Space\n").unwrap();
        assert_eq!(listed_keys(&b, "MenuConfirm"), Some(vec![0x20]));
        for ui in [UiMode::Menu, UiMode::Map] {
            let pad = pad_of(&b, &[0x20], Seat::None, ui);
            assert_eq!(pad.buttons, A, "Space confirms");
            assert_eq!(pad.left_trigger, 0.0);
            assert_eq!(pad_of(&b, &[b'X'], Seat::None, ui).buttons, X, "the X key is still X");
            assert_eq!(pad_of(&b, &[0x0D], Seat::None, ui).buttons, A);
        }
        // In the world (also with F10 open or MenuMouse off, where the mode is None).
        let world = pad_of(&b, &[0x20], Seat::None, UiMode::None);
        assert_eq!(world.buttons, X, "Space jumps without the sprint button");
        assert_eq!(world.left_trigger, 1.0);
    }

    #[test]
    fn menu_confirm_is_off_unless_the_file_binds_it() {
        for file in [DEFAULT_BINDINGS_INI, "X = Space, X\n", "X = Space\nMenuConfirm = none\n"] {
            let b = parse(file).unwrap();
            assert_eq!(listed_keys(&b, "MenuConfirm"), Some(Vec::new()));
            assert_eq!(pad_of(&b, &[0x20], Seat::None, UiMode::Menu).buttons, X);
        }
    }

    #[test]
    fn the_default_file_is_the_smart_style_with_todays_keys() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        assert_eq!(b.style, KeyStyle::Smart);
        assert!(b.vehicle.keyboard_driving && b.native_actions.enabled);
        assert_eq!(b.handbrake, 0x20);
        assert_eq!(listed_keys(&b, "A"), Some(vec![0x10, 0x0D]));
        assert_eq!(listed_keys(&b, "X"), Some(vec![0x20, b'X']));
        assert_eq!(listed_keys(&b, "MoveUp"), Some(vec![b'W']));
        // The Simple rows are read and kept beside them.
        assert_eq!(listed_keys(&b, "SimpleA"), Some(vec![0x0D, 0x20]));
        assert_eq!(listed_keys(&b, "SimpleRT"), Some(vec![b'C', 1]));
        // A file from before the style reads the same.
        let old = parse("A = Shift, Enter\nX = Space, X\nMoveUp = W\n").unwrap();
        assert_eq!(old.style, KeyStyle::Smart);
        assert_eq!(old.buttons, vec![(0x10, A), (0x0D, A), (0x20, X), (b'X', X)]);
        assert_eq!(listed_keys(&old, "SimpleLS"), Some(vec![b'F', 0x10]));
    }

    #[test]
    fn simple_style_leaves_the_wheel_to_a_row_that_uses_it() {
        let row = parse(&format!("{DEFAULT_BINDINGS_INI}KeyStyle = simple\nSimpleY = Y, WheelUp\n")).unwrap();
        assert!(!row.native_actions.wheel_only && !row.native_actions.wheel());
        let off = parse(&format!("{DEFAULT_BINDINGS_INI}KeyStyle = simple\nWheelWeaponSwitch = 0\nWheelZoom = 0\n")).unwrap();
        assert!(!off.native_actions.wheel_only && !off.native_actions.bridged());
        let zoom = parse(&format!("{DEFAULT_BINDINGS_INI}KeyStyle = simple\nWheelWeaponSwitch = 0\n")).unwrap();
        assert!(zoom.native_actions.wheel() && !zoom.native_actions.enabled);
        // The Smart style runs every action and never the wheel alone.
        let smart = parse(DEFAULT_BINDINGS_INI).unwrap();
        assert!(smart.native_actions.enabled && !smart.native_actions.wheel_only);
    }

    #[test]
    fn simple_style_rows_are_the_pad_buttons_everywhere() {
        let b = parse(&format!("{DEFAULT_BINDINGS_INI}KeyStyle = simple\n")).unwrap();
        assert_eq!(b.style, KeyStyle::Simple);
        // Nothing reads a key by where the player is; the wheel keeps its own actions.
        assert!(!b.vehicle.keyboard_driving && !b.native_actions.enabled);
        assert!(b.native_actions.wheel_only && b.native_actions.wheel());
        assert!(b.sprint.is_empty() && b.focus.is_empty() && b.menu_confirm.is_empty());
        assert_eq!((b.handbrake, b.aircraft_yaw_left, b.aircraft_yaw_right), (0, 0, 0));
        let buttons: [(u8, u32); 18] = [
            (0x0D, A), (0x20, A), (0x08, B), (b'X', X), (b'Y', Y), (b'Q', LEFT_SHOULDER), (b'E', RIGHT_SHOULDER),
            (b'F', LEFT_STICK), (0xA0, LEFT_STICK), (b'H', RIGHT_STICK), (4, RIGHT_STICK), (0x1B, MENU), (0x09, VIEW),
            (0x26, UP), (0x28, DOWN), (0x25, LEFT), (0x27, RIGHT), (0xA1, LEFT_STICK),
        ];
        for seat in [Seat::None, Seat::Driver, Seat::BoatDriver, Seat::AircraftPilot] {
            for ui in [UiMode::None, UiMode::Menu] {
                for (vk, bit) in buttons {
                    let pad = pad_of(&b, &[vk], seat, ui);
                    assert_eq!(pad.buttons, bit, "key {vk:#x}");
                    assert_eq!((pad.left_trigger, pad.right_trigger, pad.left_x, pad.left_y), (0.0, 0.0, 0.0, 0.0));
                }
                let moving = pad_of(&b, &[b'W', b'D'], seat, ui);
                assert!(moving.left_y > 0.7 && moving.left_x > 0.7 && moving.buttons == 0);
                assert_eq!((moving.left_trigger, moving.right_trigger), (0.0, 0.0), "W is the stick, not the gas");
                assert_eq!(pad_of(&b, &[b'Z'], seat, ui).left_trigger, 1.0);
                assert_eq!(pad_of(&b, &[b'C'], seat, ui).right_trigger, 1.0);
                assert_eq!(pad_of(&b, &[b'I'], seat, ui).right_y, 1.0);
                assert_eq!(pad_of(&b, &[b'J'], seat, ui).right_x, -1.0);
            }
            // The mouse buttons are the triggers, in a car as on foot.
            let mouse = pad_of(&b, &[1, 2], seat, UiMode::None);
            assert_eq!((mouse.left_trigger, mouse.right_trigger, mouse.buttons), (1.0, 1.0, 0));
        }
        // The Smart rows are kept for the way back.
        assert_eq!(listed_keys(&b, "A"), Some(vec![0x10, 0x0D]));
        assert_eq!(listed_keys(&b, "SimpleA"), Some(vec![0x0D, 0x20]));
    }

    #[test]
    fn simple_rows_take_the_files_keys_and_none() {
        let b = parse("KeyStyle = Simple\nSimpleA = Space\nsimplex = none\nSimpleLT = Mouse2\nSimpleA = Enter\nA = Q\n").unwrap();
        assert_eq!(b.style, KeyStyle::Simple);
        assert_eq!(listed_keys(&b, "SimpleA"), Some(vec![0x20, 0x0D]));
        assert_eq!(listed_keys(&b, "SimpleX"), Some(Vec::new()));
        assert_eq!(listed_keys(&b, "SimpleLT"), Some(vec![2]));
        assert_eq!(listed_keys(&b, "SimpleB"), Some(vec![0x08]), "a row the file leaves out has its default");
        assert_eq!(pad_of(&b, &[b'X'], Seat::None, UiMode::None).buttons, 0);
        assert_eq!(pad_of(&b, &[b'Q'], Seat::None, UiMode::None).buttons, LEFT_SHOULDER, "the Smart A row is not in use");
        assert_eq!(bound_keys_of(&b).iter().find(|(c, _)| *c == beer_core::pad::PadControl::A).unwrap().1, vec![0x20, 0x0D]);
        // A name that is not a row is an unknown key, and a bad style fails a live edit only.
        assert!(parse("SimpleSprint = Q\nMoveUp = W\n").is_ok());
        assert!(parse_bindings("MoveUp = W\nKeyStyle = fancy\n", true).is_err());
        assert_eq!(parse("MoveUp = W\nKeyStyle = fancy\n").unwrap().style, KeyStyle::Smart);
        for name in ["Simple", "SimpleSprint", "Sim", "SimpleHandbrake", "A"] {
            assert_eq!(simple_row(name), None, "{name}");
        }
        assert_eq!(simple_row("simplelookup"), Some(23));
    }

    #[test]
    fn f10_lists_a_styles_own_rows() {
        let shown = |style| -> Vec<&str> {
            CONTROLS.iter().filter(|meta| control_in_style(meta, style)).map(|meta| meta.key).collect()
        };
        let smart = shown(KeyStyle::Smart);
        let simple = shown(KeyStyle::Simple);
        assert!(smart.contains(&"A") && smart.contains(&"MenuConfirm") && smart.contains(&"RightStickMouse"));
        assert!(!smart.iter().any(|key| key.starts_with(SIMPLE_PREFIX)));
        assert_eq!(simple.len(), SIMPLE_DEFAULTS.len() + 1);
        assert!(simple.contains(&"RightStickMouse") && simple.contains(&"SimpleLookRight"));
        // Every Simple row has its F10 line, with the default the parser fills in.
        for &(row, keys) in SIMPLE_DEFAULTS {
            let key = format!("{SIMPLE_PREFIX}{row}");
            let meta = CONTROLS.iter().find(|meta| meta.key == key).unwrap_or_else(|| panic!("{key}"));
            let names: Vec<String> = keys.iter().copied().map(vk_name).collect();
            assert_eq!(meta.default_text, names.join(", "));
        }
    }

    #[test]
    fn reset_keeps_the_style_and_restores_both_key_sets() {
        let text = upsert_ini_key(DEFAULT_BINDINGS_INI, "KeyStyle", &["key_style"], "simple");
        let b = parse(&text).unwrap();
        assert_eq!(b.style, KeyStyle::Simple);
        assert_eq!(text.matches("KeyStyle").count(), DEFAULT_BINDINGS_INI.matches("KeyStyle").count());
        assert_eq!(listed_keys(&b, "SimpleA"), Some(vec![0x0D, 0x20]));
        assert_eq!(listed_keys(&b, "X"), Some(vec![0x20, b'X']));
    }

    fn stock_bindings() -> Bindings {
        parse(
            "NativeAim = 1\n\
             MoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\n\
             Sprint = none\nSprintMode = tap\n\
             RT = Mouse1\nLT = Mouse2\n\
             A = Shift, Enter\nB = R, Backspace\nX = Space, X\nY = F\n\
             LB = Tab\nRB = Q\nLS = Ctrl\nRS = C, Mouse3\n\
             DpadDown = Down\nDpadRight = E, Right\n\
             Focus = CapsLock, Mouse4\n",
        )
        .expect("stock bindings parse")
    }

    #[test]
    fn radio_skips_automatic_stick_routes_but_keeps_manual_control() {
        for wheel in [false, true] {
            assert_eq!(positional_mode(wheel, false, true, true), 0);
            assert_eq!(positional_mode(wheel, true, false, true), 2);
        }
        assert_eq!(positional_mode(true, false, false, false), 1);
        assert_eq!(positional_mode(false, false, true, false), 3);
    }

    #[test]
    fn scripted_triggers_ramp_independently_and_limit_hitches() {
        let mut analog = AnalogTriggers::default();
        let at = Instant::now();
        let mut step = |ms, held| {
            analog.step(at + Duration::from_millis(ms), TriggerMode::Scripted, held, [None; 2]);
            analog.level
        };
        assert_eq!(step(0, [true, true]), [0.0; 2]);
        let [lt, rt] = step(100, [true, true]);
        assert!((lt - 0.08).abs() < 1e-6 && lt == rt);
        let [lt, rt] = step(1100, [true, false]);
        assert!((lt - 0.16).abs() < 1e-6 && (rt - 0.02).abs() < 1e-6);
        for n in 12..25 {
            step(n * 100, [true, false]);
        }
        assert_eq!(step(2500, [true, false]), [1.0, 0.0]);
    }

    fn trigger_sample(mouse: &mut Mouse, b: &Bindings, now: Instant, scripted: bool, vks: &[u8]) -> [f32; 2] {
        let pad = pressure_sample(mouse, b, now, Seat::None, scripted, true, vks);
        [pad.left_trigger, pad.right_trigger]
    }

    fn pressure_sample(
        mouse: &mut Mouse,
        b: &Bindings,
        now: Instant,
        actual_seat: Seat,
        paired: bool,
        available: bool,
        vks: &[u8],
    ) -> PadState {
        let context = if paired { TriggerContext::Drill } else { TriggerContext::Idle };
        sample_triggers(mouse, b, now, actual_seat, context, available, vks)
    }

    /// One poll of the analog triggers as `sample` makes it, with `vks` held
    /// (keys and mouse buttons alike) and the trigger pair the game shows.
    fn sample_triggers(
        mouse: &mut Mouse,
        b: &Bindings,
        now: Instant,
        actual_seat: Seat,
        context: TriggerContext,
        available: bool,
        vks: &[u8],
    ) -> PadState {
        let keys: Vec<_> = vks.iter().copied().map(ks).collect();
        let held = |vk| key_held(&keys, vk);
        let manual = manual_stick_held(b, false, held);
        // Holding the stick modifier takes the keys from the seat, as in `sample`.
        let seat = if manual { Seat::None } else { actual_seat };
        let mode = TriggerMode::select(available, actual_seat, context, manual);
        let down = [0, 1].map(|i| b.axes[i].iter().copied().any(held));
        mouse.triggers.step(now, mode, down, mode.trim(b, [0; 4], held));
        let blocked = if mode.paired() { [false; 2] } else { mouse.triggers.held_over };
        let pad = eval_pad_with(
            b, held, &keys, seat, false, false, UiMode::None, PadState::default(), 0, [0.0; 2],
            GameplayControls { blocked_triggers: blocked, ..Default::default() },
        );
        mouse.triggers.finish(pad)
    }

    #[test]
    fn workout_clicks_press_and_release_independently_without_a_ramp() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let mut mouse = Mouse::default();
        let at = Instant::now();
        let mut press = |ms, keys: &[u8]| {
            let pad = sample_triggers(
                &mut mouse, &b, at + Duration::from_millis(ms), Seat::None, TriggerContext::Digital, true, keys,
            );
            [pad.left_trigger, pad.right_trigger]
        };
        assert_eq!(press(0, &[1]), [0.0, 1.0]);
        assert_eq!(press(1, &[1, 2]), [1.0; 2]);
        assert_eq!(press(2, &[2]), [1.0, 0.0]);
        assert_eq!(press(3, &[1]), [0.0, 1.0]);
        assert_eq!(press(4, &[]), [0.0; 2]);
        assert_eq!(press(5, b"UO"), [0.5; 2]);
        assert_eq!(press(105, &[b'U', b'O', b'8', 1]), [0.625, 1.0]);
        assert_eq!(press(106, &[]), [0.0; 2]);
        assert_eq!(press(107, &[1]), [0.0, 1.0]);
        // Carrying a held mouse button out of a workout must not fire in the world.
        let mut world = |ms, keys: &[u8]| trigger_sample(&mut mouse, &b, at + Duration::from_millis(ms), false, keys);
        assert_eq!(world(108, &[1, 2]), [1.0, 0.0]);
        assert_eq!(world(109, &[]), [0.0; 2]);
        assert_eq!(world(110, &[1]), [0.0, 1.0]);
    }

    #[test]
    fn workout_pressure_resets_on_focus_loss_and_yields_to_vehicle_controls() {
        let b = stock_bindings();
        let mut mouse = Mouse::default();
        let focus_lost = AtomicBool::new(false);
        let at = Instant::now();
        let mut press = |ms, seat, keys: &[u8]| {
            mouse.sync_focus(&focus_lost);
            let pad = sample_triggers(
                &mut mouse, &b, at + Duration::from_millis(ms), seat, TriggerContext::Digital, true, keys,
            );
            [pad.left_trigger, pad.right_trigger]
        };
        assert_eq!(press(0, Seat::None, b"UO"), [0.5; 2]);
        assert_eq!(press(100, Seat::None, b"UO89"), [0.625, 0.375]);
        // The focus left and came back between two polls.
        focus_lost.store(true, Relaxed);
        assert_eq!(press(101, Seat::None, b"UO"), [0.5; 2]);
        assert_eq!(press(201, Seat::None, b"UO89"), [0.625, 0.375]);
        assert_eq!(press(202, Seat::Driver, b"UOW"), [0.0, 1.0]);
        assert_eq!(press(203, Seat::None, b"UO"), [0.5; 2]);
    }

    #[test]
    fn light_triggers_hold_independently_and_never_charge_behind_the_keys() {
        let mut mouse = Mouse::default();
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let at = Instant::now();
        let mut press = |ms, vks: &[u8]| trigger_sample(&mut mouse, &b, at + Duration::from_millis(ms), true, vks);
        assert_eq!(press(0, b"U"), [0.5, 0.0]);
        assert_eq!(press(8, b"UO"), [0.5; 2]);
        assert_eq!(press(60000, b"UO"), [0.5; 2]);
        assert_eq!(press(60008, b"O"), [0.0, 0.5]);
        assert_eq!(press(60016, &[]), [0.0; 2]);
        for n in 1..=20 {
            let [lt, rt] = press(60016 + n * 100, &[b'U', 2, 1]);
            assert_eq!(lt, 0.5);
            assert!((rt - (n as f32 * 0.08).min(1.0)).abs() < 1e-6);
        }
        assert_eq!(press(62116, &[1]), [0.0, 1.0]);
        assert_eq!(press(62216, b"O"), [0.0, 0.5]);
        assert_eq!(press(62316, &[]), [0.0; 2]);
    }

    #[test]
    fn trigger_trim_sustains_clamps_and_restarts_each_hold_at_half() {
        let mut mouse = Mouse::default();
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let at = Instant::now();
        let mut press = |ms, vks: &[u8]| trigger_sample(&mut mouse, &b, at + Duration::from_millis(ms), true, vks);
        assert_eq!(press(0, b"7890"), [0.0; 2]);
        assert_eq!(press(100, b"UO80"), [0.5; 2]);
        assert_eq!(press(200, b"UO89"), [0.625, 0.375]);
        assert_eq!(press(300, b"UO7890"), [0.625, 0.375]);
        assert_eq!(press(400, b"UO"), [0.625, 0.375]);
        assert_eq!(press(60000, b"UO89"), [0.75, 0.25]);
        assert_eq!(press(60100, b"O89"), [0.0, 0.125]);
        assert_eq!(press(60200, b"UO79"), [0.5, 0.0]);
        assert_eq!(press(60300, b"UO79"), [0.375, 0.0]);
        assert_eq!(press(60400, b"U70"), [0.25, 0.0]);
        assert_eq!(press(60500, b"UO70"), [0.125, 0.5]);
        for n in 1..=5 {
            assert_eq!(press(60500 + n * 100, b"UO70"), [0.0, (0.5 + n as f32 * 0.125).min(1.0)]);
        }
        assert_eq!(press(61100, b"UO"), [0.0, 1.0]);
        assert_eq!(press(61200, b"UO89"), [0.125, 0.875]);
        assert_eq!(press(61300, b"89"), [0.0; 2]);
    }

    #[test]
    fn manual_rpm_is_explicit_and_yields_to_clicks_after_driving() {
        let b = stock_bindings();
        for seat in [Seat::Driver, Seat::BoatDriver, Seat::AircraftPilot, Seat::Passenger] {
            let mut mouse = Mouse::default();
            let at = Instant::now();
            let mut press = |ms, vks: &[u8]| {
                // Even a stale pair signal must not automate a vehicle seat.
                let pad = pressure_sample(&mut mouse, &b, at + Duration::from_millis(ms), seat, true, true, vks);
                [pad.left_trigger, pad.right_trigger]
            };
            assert_eq!(press(0, b"UO80"), [0.0; 2]);
            if matches!(seat, Seat::Driver | Seat::BoatDriver) {
                assert_eq!(press(10, b"WUO"), [0.0, 1.0]);
                assert_eq!(press(20, b"SUO"), [1.0, 0.0]);
            }
            assert_eq!(press(100, &[0xA4, b'W', b'O']), [0.0, 0.5]);
            assert_eq!(press(200, &[0xA4, b'S', b'O', b'9']), [0.0, 0.375]);
            assert_eq!(press(300, &[0xA4, b'U', b'O', b'0']), [0.5, 0.5]);
            assert_eq!(press(400, &[0xA4, b'U', b'O', b'7', b'0']), [0.375, 0.625]);
            assert_eq!(press(500, &[0xA4, b'U', b'O', b'8', 1]), [0.5, 1.0]);
            assert_eq!(press(600, &[0xA4, b'U', b'O', 2]), [1.0, 0.625]);
            assert_eq!(press(700, b"UO"), [0.0; 2]);
            assert_eq!(press(800, &[0xA4, b'U']), [0.5, 0.0]);
        }
    }

    #[test]
    fn pressure_resets_between_routes_seats_and_blocked_contexts() {
        let b = stock_bindings();
        let mut mouse = Mouse::default();
        let at = Instant::now();
        let mut press = |ms, seat, paired, available| {
            let keys = &[0xA4, b'U', b'O', b'8', b'9'];
            let pad = pressure_sample(&mut mouse, &b, at + Duration::from_millis(ms), seat, paired, available, keys);
            [pad.left_trigger, pad.right_trigger]
        };
        assert_eq!(press(0, Seat::None, false, true), [0.5; 2]);
        assert_eq!(press(100, Seat::None, false, true), [0.625, 0.375]);
        assert_eq!(press(200, Seat::None, true, true), [0.5; 2]);
        assert_eq!(press(300, Seat::None, true, true), [0.625, 0.375]);
        assert_eq!(press(400, Seat::None, false, true), [0.5; 2]);
        assert_eq!(press(500, Seat::None, false, true), [0.625, 0.375]);
        assert_eq!(press(600, Seat::Driver, false, true), [0.5; 2]);
        assert_eq!(press(700, Seat::Driver, false, true), [0.625, 0.375]);
        assert_eq!(press(800, Seat::Passenger, false, true), [0.5; 2]);
        assert_eq!(press(900, Seat::Passenger, false, false), [0.0; 2]);
        assert_eq!(press(1000, Seat::None, true, false), [0.0; 2]);
        assert_eq!(press(1100, Seat::Passenger, false, true), [0.5; 2]);
    }

    /// Beer keeps no unread clicks for the game, so a held pressure is
    /// exactly what is held: letting go leaves nothing behind.
    #[test]
    fn adjusted_pressure_leaves_no_press_after_release() {
        let b = stock_bindings();
        let at = Instant::now();
        for (seat, paired) in [(Seat::None, true), (Seat::None, false), (Seat::Driver, false)] {
            let mut mouse = Mouse::default();
            let mut press = |ms, keys: &[u8]| {
                let pad = pressure_sample(&mut mouse, &b, at + Duration::from_millis(ms), seat, paired, true, keys);
                [pad.left_trigger, pad.right_trigger]
            };
            assert_eq!(press(0, &[0xA4, b'U', b'O']), [0.5; 2]);
            assert_eq!(press(100, &[0xA4, b'U', b'O', b'8', b'0']), [0.625; 2]);
            assert_eq!(press(200, &[]), [0.0; 2]);
        }
    }

    #[test]
    fn light_triggers_leave_no_press_on_exit_or_focus_reset() {
        let mut mouse = Mouse::default();
        let b = stock_bindings();
        let at = Instant::now();
        assert_eq!(trigger_sample(&mut mouse, &b, at, true, &[b'U', b'O', 1]), [0.5; 2]);
        assert_eq!(trigger_sample(&mut mouse, &b, at, false, &[b'U', b'O', 1]), [0.0; 2]);
        assert_eq!(trigger_sample(&mut mouse, &b, at, false, b"UO"), [0.0; 2]);
        assert_eq!(trigger_sample(&mut mouse, &b, at, false, &[1]), [0.0, 1.0]);
        assert_eq!(trigger_sample(&mut mouse, &b, at, true, b"UO"), [0.5; 2]);
        // sample resets Mouse on focus loss, F10 and window changes.
        mouse = Mouse::default();
        assert_eq!(trigger_sample(&mut mouse, &b, at, true, &[]), [0.0; 2]);
        assert_eq!(trigger_sample(&mut mouse, &b, at, false, &[2]), [1.0, 0.0]);
    }

    #[test]
    fn manual_light_triggers_require_the_stick_modifier_and_preserve_clicks() {
        let mut mouse = Mouse::default();
        let b = stock_bindings();
        let mut press = |vks: &[u8]| trigger_sample(&mut mouse, &b, Instant::now(), false, vks);
        assert_eq!(press(b"UO"), [0.0; 2]);
        assert_eq!(press(&[0xA4, b'U', b'O']), [0.5; 2]);
        assert_eq!(press(&[0xA5, b'O']), [0.0, 0.5]);
        assert_eq!(press(&[0xA4, b'U', 1]), [0.5, 1.0]);
        assert_eq!(press(&[0xA4, b'O', 1]), [0.0, 1.0]);
        assert_eq!(press(&[0xA4, 1, 2]), [1.0; 2]);
        assert_eq!(press(&[0xA4, 9, b'U']), [0.0; 2]);
        assert_eq!(press(&[0xA4, 13, b'O']), [0.0; 2]);
        assert_eq!(press(b"UO"), [0.0; 2]);
        let custom = parse("LT = Mouse2\nRT = Mouse1\nRightStickMouse = P").unwrap();
        assert_eq!(trigger_sample(&mut mouse, &custom, Instant::now(), false, b"PUO"), [0.5; 2]);
    }

    #[test]
    fn pressure_respects_generic_and_sided_ctrl_stick_modifiers() {
        for (binding, key) in [("Ctrl", 0xA2), ("Ctrl", 0xA3), ("LCtrl", 0xA2), ("RCtrl", 0xA3)] {
            let b = parse(&format!("LT = Mouse2\nRT = Mouse1\nRightStickMouse = {binding}")).unwrap();
            let mut mouse = Mouse::default();
            for seat in [Seat::None, Seat::Driver] {
                let mut press = |vk| {
                    pressure_sample(&mut mouse, &b, Instant::now(), seat, false, true, &[vk, b'O']).right_trigger
                };
                assert_eq!(press(key), 0.5);
                if binding != "Ctrl" {
                    assert_eq!(press(key ^ 1), 0.0);
                }
            }
        }
    }

    #[test]
    fn shortcuts_block_pressure_without_changing_manual_stick_semantics() {
        let b = stock_bindings();
        let at = Instant::now();
        for paired in [false, true] {
            for shortcut in [0xA2, 0xA3, 0x09, 0x0D] {
                let mut mouse = Mouse::default();
                let mut press =
                    |ms, vks: &[u8]| trigger_sample(&mut mouse, &b, at + Duration::from_millis(ms), paired, vks);
                assert_eq!(press(0, &[0xA4, b'U', b'O']), [0.5; 2]);
                assert_eq!(press(100, &[0xA4, b'U', b'O', b'8', b'9']), [0.625, 0.375]);
                assert_eq!(press(200, &[0xA4, shortcut, b'U', b'O', b'8', b'9']), [0.0; 2]);
                assert_eq!(press(300, &[0xA4, b'U', b'O']), [0.5; 2]);
            }
        }
        let disabled = parse("LT = Mouse2\nRT = Mouse1\nRightStickMouse = none").unwrap();
        let mut mouse = Mouse::default();
        assert_eq!(trigger_sample(&mut mouse, &disabled, at, false, &[0xA4, b'U', b'O']), [0.0; 2]);
        assert_eq!(trigger_sample(&mut mouse, &disabled, at, true, b"UO"), [0.5; 2]);
    }

    #[test]
    fn trigger_trim_yields_per_direction_and_ignores_numpad_keys() {
        let b = parse("LT = Mouse2\nRT = Mouse1\nA = 7\nHandbrake = 0\nRightStickMouse = P").unwrap();
        let mut mouse = Mouse::default();
        let at = Instant::now();
        let mut press =
            |ms, vks: &[u8]| pressure_sample(&mut mouse, &b, at + Duration::from_millis(ms), Seat::None, false, true, vks);
        let _ = press(0, b"PUO");
        let p = press(100, b"PUO70");
        assert_eq!((p.left_trigger, p.right_trigger, p.buttons), (0.5, 0.5, A));
        let p = press(200, b"PUO89");
        assert_eq!((p.left_trigger, p.right_trigger), (0.625, 0.375));
        let p = press(300, &[b'P', b'U', b'O', 0x68, 0x69]);
        assert_eq!((p.left_trigger, p.right_trigger), (0.625, 0.375));

        let b = parse("LT = Mouse2\nRT = Mouse1\nMoveLeft = 8\nQuickThrow = 9\nFocus = 7\nAircraftYawLeft = 0").unwrap();
        assert_eq!(b.trigger_trim, [[0; 2]; 2]);
        let b = parse("LT = none\nRT = Mouse1\nRightStickMouse = 9").unwrap();
        assert_eq!(b.trigger_trim, [[0, 0], [0, b'0']]);
        let b = parse("LT = Mouse2\nRT = none\nSprint = 8").unwrap();
        assert_eq!(b.trigger_trim, [[b'7', 0], [0, 0]]);
    }

    #[test]
    fn light_triggers_yield_to_bindings_and_disabled_axes_per_side() {
        for assignment in [
            "A = Enter, U", "LookLeft = U", "Sprint = U", "Focus = U", "Handbrake = U", "MenuConfirm = U",
            "RightStickMouse = U", "AircraftYawRight = U", "QuickThrow = U", "RT = U",
        ] {
            let b = parse(&format!("LT = Mouse2\nRT = Mouse1\n{assignment}")).unwrap();
            assert_eq!(b.light_triggers, [0, b'O'], "{assignment}");
        }
        let b = parse("LT = Mouse2\nRT = Mouse1\nX = O").unwrap();
        assert_eq!(b.light_triggers, [b'U', 0]);
        assert_eq!(parse("LT = none\nRT = Mouse1").unwrap().light_triggers, [0, b'O']);
        assert_eq!(parse("LT = Mouse2\nRT = none").unwrap().light_triggers, [b'U', 0]);
        // Both styles' default files leave the six keys free.
        let smart = parse(DEFAULT_BINDINGS_INI).unwrap();
        let simple = parse(&DEFAULT_BINDINGS_INI.replace("KeyStyle = smart", "KeyStyle = simple")).unwrap();
        for b in [smart, simple] {
            assert_eq!(b.light_triggers, [b'U', b'O']);
            assert_eq!(b.trigger_trim, [[b'7', b'8'], [b'9', b'0']]);
        }
    }

    #[test]
    fn light_triggers_give_way_to_the_trainer_menu_key() {
        // The menu's own default, its settings, and a chord's plain key.
        assert_eq!(trainer_menu_keys(None), [b'U', 0, 0, 0]);
        assert_eq!(trainer_menu_keys(Some("[Utilities]\r\nother=1\r\n")), [b'U', 0, 0, 0]);
        assert_eq!(trainer_menu_keys(Some("[Utilities]\r\nmenu_open_bind=72\r\n")), [b'H', 0, 0, 0]);
        assert_eq!(trainer_menu_keys(Some("menu_open_bind = 16|55\nmodule_bind=16|345\n")), [b'7', 0, 0, 0]);
        assert_eq!(trainer_menu_keys(Some("menu_open_bind=345\n")), [0; 4]);

        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let mode = TriggerMode::Scripted;
        let trim = |reserved: [u8; 4], vks: &[u8]| {
            let keys: Vec<_> = vks.iter().copied().map(ks).collect();
            mode.trim(&b, reserved, |vk| key_held(&keys, vk))
        };
        assert_eq!(trim([0; 4], b"UO8"), [Some(1), Some(0)]);
        // The trainer opens with U: only the left hold gives way.
        assert_eq!(trim(trainer_menu_keys(None), b"UO8"), [None, Some(0)]);
        // A trainer key on a trim key leaves that one direction.
        assert_eq!(trim(trainer_menu_keys(Some("menu_open_bind=56")), b"UO8"), [Some(0), Some(0)]);
        assert_eq!(trim(trainer_menu_keys(Some("menu_open_bind=56")), b"UO7"), [Some(-1), Some(0)]);

        // The menu is found only where the mod loader would load it.
        let root = std::env::temp_dir().join(format!("beer-trainer-keys-{}", std::process::id()));
        let (empty, menu) = (root.join("empty"), root.join("menu"));
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&menu).unwrap();
        std::fs::write(menu.join("ashleysutils.ASI"), b"").unwrap();
        assert_eq!(trainer_ini_in([empty.clone()]), None);
        assert_eq!(trainer_ini_in([root.join("missing"), empty, menu.clone()]), Some(menu.join(TRAINER_INI_FILE)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn leaving_the_drill_suppresses_only_a_trigger_held_across_the_transition() {
        let mut analog = AnalogTriggers::default();
        let at = Instant::now();
        let b = stock_bindings();
        analog.step(at, TriggerMode::Scripted, [false, true], [None; 2]);
        let mut press = |held: [bool; 2]| {
            analog.step(at, TriggerMode::Off, held, [None; 2]);
            let pad = eval_pad_with(
                &b, |vk| (vk == 2 && held[0]) || (vk == 1 && held[1]), &[], Seat::None, false, false,
                UiMode::None, PadState::default(), 0, [0.0; 2],
                GameplayControls { blocked_triggers: analog.held_over, ..Default::default() },
            );
            (pad.left_trigger, pad.right_trigger)
        };
        assert_eq!(press([true, true]), (1.0, 0.0));
        assert_eq!(press([false, false]), (0.0, 0.0));
        assert_eq!(press([false, true]), (0.0, 1.0));
    }

    #[test]
    fn refocus_between_polls_discards_scripted_pressure_before_pad_merge() {
        let mut mouse = Mouse::default();
        let focus_lost = AtomicBool::new(false);
        let b = stock_bindings();
        let at = Instant::now();
        let mut poll = |ms, rmb: bool| {
            mouse.sync_focus(&focus_lost);
            let keys: &[u8] = if rmb { &[2] } else { &[] };
            let now = at + Duration::from_millis(ms);
            let pad = pressure_sample(&mut mouse, &b, now, Seat::None, true, true, keys);
            let host = PadState { left_trigger: 0.25, ..PadState::default() };
            super::super::with_keys(host, &pad).left_trigger
        };
        for ms in (0..1300).step_by(100) {
            poll(ms, true);
        }
        assert_eq!(poll(1300, true), 1.0);
        // The focus left and came back, with the button let go outside.
        focus_lost.store(true, Relaxed);
        assert_eq!(poll(1308, false), 0.25);
        assert!((poll(1408, true) - 0.08).abs() < 1e-6);
    }

    #[test]
    fn scripted_mouse_release_decays_and_hands_back_each_trigger() {
        use beer_core::pad::PadControl;
        for (lt, binding) in [(2, "Mouse2"), (5, "Mouse4")] {
            let b = parse(&format!(
                "NativeAim = 1\nNativeActions = 1\nKeyboardDriving = 1\nLT = {binding}\nRT = Mouse1"
            )).unwrap();
            assert!(bound_keys_of(&b).contains(&(PadControl::LeftTrigger, vec![lt])));
            let mut mouse = Mouse::default();
            let at = Instant::now();
            let mut poll = |ms, physical: &[u8], scripted| {
                let now = at + Duration::from_millis(ms);
                let pad = pressure_sample(&mut mouse, &b, now, Seat::None, scripted, true, physical);
                let host = PadState { left_trigger: 0.25, ..PadState::default() };
                let pad = super::super::with_keys(host, &pad);
                (pad.left_trigger, pad.right_trigger)
            };
            let both = [lt, 1];
            for ms in (0..1300).step_by(100) {
                poll(ms, &both, true);
            }
            assert_eq!(poll(1300, &both, true), (1.0, 1.0));
            let (left, right) = poll(1400, &[1], true);
            assert!((left - 0.94).abs() < 1e-6);
            assert_eq!(right, 1.0);
            for ms in (1500..3000).step_by(100) {
                poll(ms, &[1], true);
            }
            assert_eq!(poll(3000, &[1], true), (0.25, 1.0));
            // The drill ends while RT is held. Only a new press may fire.
            assert_eq!(poll(3008, &[1], false), (0.25, 0.0));
            assert_eq!(poll(3016, &[], false), (0.25, 0.0));
            assert_eq!(poll(3024, &[1], false), (0.25, 1.0));
        }
    }

    /// With the analog triggers off, `sample` passes the pad from
    /// `eval_pad_with` straight through with nothing blocked: the same pad
    /// `eval_pad` gives, so clicks stay full presses everywhere.
    #[test]
    fn switched_off_the_triggers_are_the_plain_pads() {
        let b = stock_bindings();
        for seat in [Seat::None, Seat::Driver, Seat::Passenger] {
            for vks in [&[1u8][..], &[2], &[1, 2], b"UO89", &[0xA4, b'U', b'O', 1]] {
                let keys: Vec<_> = vks.iter().copied().map(ks).collect();
                let held = |vk| key_held(&keys, vk);
                let plain = eval_pad(&b, held, &keys, seat, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
                let with = eval_pad_with(
                    &b, held, &keys, seat, false, false, UiMode::None, PadState::default(), 0, [0.0; 2],
                    GameplayControls::default(),
                );
                assert_eq!(plain, with);
                // An Off step leaves a pad as it is.
                let mut analog = AnalogTriggers::default();
                analog.step(Instant::now(), TriggerMode::Off, [true; 2], TriggerMode::Off.trim(&b, [0; 4], held));
                assert_eq!(analog.finish(with), with);
                assert_eq!(analog.held_over, [false; 2]);
            }
        }
    }

    #[test]
    fn parse_supports_extended_keys_and_vehicle_options() {
        let b = parse(
            "KeyboardDriving = 0\n\
             VehicleAutoCenter = off\n\
             Focus = CapsLock, Mouse4\n\
             Handbrake = none\n\
             AircraftYawLeft = Mouse4\n\
             AircraftYawRight = Mouse5\n\
             RightStickMouse = LAlt\n",
        )
        .expect("extended bindings parse");
        assert!(!b.vehicle.keyboard_driving);
        assert_eq!(b.vehicle.auto_center, AutoCenterMode::Off);
        assert_eq!(b.focus, vec![0x14, 5]);
        assert_eq!(b.handbrake, 0);
        assert_eq!(b.aircraft_yaw_left, 5);
        assert_eq!(b.aircraft_yaw_right, 6);
        assert_eq!(b.right_stick_mouse, 0xA4);
    }

    #[test]
    fn driving_allows_left_stick_click_on_lean_keys() {
        let press = |b: &Bindings, vk| {
            let keys = [ks(vk)];
            eval_pad(
                b, |key| key_held(&keys, key), &keys, Seat::Driver, false, false,
                UiMode::None, PadState::default(), 0, [0.0; 2],
            )
        };
        for ctrl in [0xA2, 0xA3] {
            let pad = press(&stock_bindings(), ctrl);
            assert_eq!(pad.buttons, LEFT_STICK);
            assert_eq!(pad.left_y, -1.0);
        }
        let custom = parse("LS = Shift\nA = Shift\n").unwrap();
        assert_eq!(press(&custom, 0xA0).buttons, LEFT_STICK);
        assert_eq!(press(&custom, 0xA2).buttons, 0);
        let numpad = parse("LS = Num2\n").unwrap();
        assert_eq!(press(&numpad, 0x62).buttons, LEFT_STICK);
    }

    #[test]
    fn driving_remaps_gas_brake_lean_handbrake_and_cinematic_auto_drive() {
        let b = stock_bindings();
        let keys = [ks(b'W'), ks(0xA0), ks(0x20)];
        let held = |vk: u8| key_held(&keys, vk);
        let pad = eval_pad(&b, held, &keys, Seat::Driver, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.left_trigger, 0.0);
        assert_eq!(pad.left_y, 1.0);
        assert_eq!(pad.buttons, A, "Space sends A handbrake and suppresses X");

        // Driving with Shift alone (A = Shift, Enter) leans forward without pressing A handbrake.
        let lean_only = eval_pad(
            &b,
            |vk| key_held(&[ks(0xA0)], vk),
            &[ks(0xA0)],
            Seat::Driver,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(lean_only.left_y, 1.0);
        assert_eq!(lean_only.buttons, 0, "Shift leans while driving without triggering A handbrake");

        // Normal driving: LMB fires RB, RMB does not brake or press LB.
        let lmb = eval_pad(&b, |vk| vk == 1, &[], Seat::Driver, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(lmb.buttons, RIGHT_SHOULDER);
        assert_eq!(lmb.right_trigger, 0.0);
        let rmb = eval_pad(&b, |vk| vk == 2, &[], Seat::Driver, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(rmb.buttons, 0);
        assert_eq!(rmb.left_trigger, 0.0);

        // Radial wheel suppresses LMB -> RB.
        let wheel = eval_pad(&b, |vk| vk == 1, &[], Seat::Driver, false, true, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(wheel.buttons, 0);

        // Cinematic Camera: Space yields back to X (Auto Drive), LMB/RMB stay RT/LT.
        let cin = eval_pad(
            &b,
            |vk| vk == 0x20 || vk == 1 || vk == 2,
            &[ks(0x20)],
            Seat::Driver,
            true,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(cin.buttons, X);
        assert_eq!((cin.left_trigger, cin.right_trigger), (1.0, 1.0));

        // Hold D-Pad Down (Quick Nav / Camera overlay) in a car yields Space -> X
        // (`CAMERA 1 / 2 / 3 [Space]`) while keeping W accelerating.
        let qnav_keys = [ks(b'W'), ks(40), ks(0x20)];
        let qnav = eval_pad(
            &b,
            |vk| key_held(&qnav_keys, vk),
            &qnav_keys,
            Seat::Driver,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(qnav.right_trigger, 1.0);
        assert_eq!(qnav.buttons, DOWN | X, "Hold Down + Space sends X for CAMERA 1/2/3, not A handbrake");

        // Literal X key in a car always sends Xbox X without triggering Handbrake.
        let lit_x = eval_pad(
            &b,
            |vk| vk == b'X',
            &[ks(b'X')],
            Seat::Driver,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(lit_x.buttons, X);
    }

    #[test]
    fn a_click_that_brings_the_window_to_the_front_presses_nothing() {
        // `WM_MOUSEACTIVATE`'s lParam: the hit test, then the mouse message.
        let activate = |hit: u32, mouse: u32| ((mouse as isize) << 16) | hit as isize;
        let client = activate(wm::HTCLIENT, wm::WM_LBUTTONDOWN);
        ACTIVATING.store(0, Relaxed);
        FOCUS_CLICK.store(0, Relaxed);
        // The activating click: its down and its up are not seen.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, client));
        assert_ne!(ignored_buttons() & (1 << 1), 0);
        assert!(focus_click(wm::WM_LBUTTONDOWN, 0, 0));
        assert_eq!(FOCUS_CLICK.load(Relaxed), 1 << 1);
        assert!(focus_click(wm::WM_LBUTTONUP, 0, 0));
        assert_eq!(FOCUS_CLICK.load(Relaxed), 0);
        // The next click, in the window already in front, is a click.
        assert!(!focus_click(wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!focus_click(wm::WM_LBUTTONUP, 0, 0));
        // Mouse5 (XBUTTON2) activating, then the focus lost before its up:
        // nothing stays ignored, and no later click is taken for it.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, activate(wm::HTCLIENT, wm::WM_XBUTTONDOWN)));
        assert!(focus_click(wm::WM_XBUTTONDOWN, 2 << 16, 0));
        assert_eq!(FOCUS_CLICK.load(Relaxed), 1 << 6);
        assert!(!focus_click(wm::WM_KILLFOCUS, 0, 0));
        assert_eq!(FOCUS_CLICK.load(Relaxed), 0);
        assert!(!focus_click(wm::WM_RBUTTONDOWN, 0, 0));
        // A focus lost between the activation and its click: no click is eaten.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, client));
        assert!(!focus_click(wm::WM_KILLFOCUS, 0, 0));
        assert!(!focus_click(wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!focus_click(wm::WM_LBUTTONUP, 0, 0));
        // A framed window activated from its title bar: that click is the
        // frame's (`WM_NCLBUTTONDOWN`), and the first click inside is a click.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, activate(wm::HTCAPTION, wm::WM_NCLBUTTONDOWN)));
        assert!(!focus_click(wm::WM_NCLBUTTONDOWN, 0, 0));
        assert!(!focus_click(wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!focus_click(wm::WM_LBUTTONUP, 0, 0));
        assert_eq!(FOCUS_CLICK.load(Relaxed), 0);
        // Activation with no client button down must not eat the next click.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, activate(wm::HTCLIENT, wm::WM_MOUSEMOVE)));
        assert!(!focus_click(wm::WM_LBUTTONDOWN, 0, 0));
        // Native bindings ignore an activating button too.
        assert!(!focus_click(wm::WM_MOUSEACTIVATE, 0, activate(wm::HTCLIENT, wm::WM_RBUTTONDOWN)));
        assert!(focus_click(wm::WM_RBUTTONDOWN, 0, 0));
        assert_ne!(ignored_buttons() & (1 << 2), 0);
        assert!(focus_click(wm::WM_RBUTTONUP, 0, 0));
        assert_eq!(ignored_buttons() & (1 << 2), 0);
    }

    #[test]
    fn controller_cursor_yields_to_keyboard_menu_and_unlock() {
        assert!(pad_cursor_hidden(false, true, false, false));
        assert!(pad_cursor_hidden(true, false, false, false));
        assert!(!pad_cursor_hidden(true, false, true, false));
        assert!(!pad_cursor_hidden(true, true, false, true));
        assert!(!pad_cursor_hidden(false, false, false, false));
    }

    #[test]
    fn boat_driver_keeps_space_as_x_jump_with_ws_throttle() {
        let b = stock_bindings();
        let keys = [ks(b'W'), ks(0x20)];
        let held = |vk: u8| key_held(&keys, vk);
        let pad = eval_pad(&b, held, &keys, Seat::BoatDriver, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.buttons, X, "Boats keep Space as X for boat-to-boat jump");
    }

    #[test]
    fn aircraft_pilot_maps_q_e_to_x_b_yaw_and_space_to_shoot_and_focus() {
        let b = stock_bindings();
        let q = eval_pad(&b, |vk| vk == b'Q', &[ks(b'Q')], Seat::AircraftPilot, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(q.buttons, X);
        let e = eval_pad(&b, |vk| vk == b'E', &[ks(b'E')], Seat::AircraftPilot, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(e.buttons, B);
        let right = eval_pad(&b, |vk| vk == 39, &[ks(39)], Seat::AircraftPilot, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(right.buttons, RIGHT);
        let space = eval_pad(&b, |vk| vk == 0x20, &[ks(0x20)], Seat::AircraftPilot, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(space.buttons, RIGHT_SHOULDER);
        let focus = eval_pad(&b, |vk| vk == 0x14, &[ks(0x14)], Seat::None, false, false, UiMode::None, PadState::default(), 0, [0.0; 2]);
        assert_eq!(focus.buttons, LEFT_STICK | RIGHT_STICK);

        // Hold D-Pad Down in aircraft yields Space -> X (CAMERA 1/2/3) and Q -> RB (MARKERS).
        let air_qnav = eval_pad(
            &b,
            |vk| vk == 40 || vk == 0x20 || vk == b'Q',
            &[ks(40), ks(0x20), ks(b'Q')],
            Seat::AircraftPilot,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(air_qnav.buttons, DOWN | X | RIGHT_SHOULDER);
    }

    #[test]
    fn controller_prompts_are_independent_of_keyboard_input() {
        for (style, expected) in [
            ("xbox", PromptMode::Xbox),
            ("playstation", PromptMode::PlayStation),
            ("auto", PromptMode::Auto),
            ("keys", PromptMode::Auto),
        ] {
            let b = parse(&format!("Enabled = 0\nPrompts = {style}")).unwrap();
            assert_eq!(controller_prompts(&b), expected);
            assert!(!b.enabled);
        }
    }

    #[test]
    fn vk_name_round_trips_and_default_bindings_and_upsert_work() {
        for vk in [1u8, 2, 4, 5, 6, 8, 9, 13, 16, 17, 18, 0x14, 27, 32, 37, 38, 39, 40, b'A', b'Z', b'0', b'9', 0x60, 0x69, 0x70, 0x7B, 0xA0, 0xA5, 0xDB, 0xDD] {
            let name = vk_name(vk);
            assert_eq!(key(&name), Some(vk), "round-trip failed for {vk:#x} ({name})");
        }
        let parsed = parse(DEFAULT_BINDINGS_INI).expect("DEFAULT_BINDINGS_INI must parse");
        assert!(parsed.vehicle.keyboard_driving);
        assert_eq!(parsed.vehicle.auto_center, AutoCenterMode::Auto);
        assert_eq!(parsed.sprint_mode, SprintMode::TapA);
        assert!(parsed.sprint.is_empty());
        assert_eq!(parsed.focus, vec![0x14, 5]);
        assert_eq!(parsed.aircraft_yaw_left, b'Q');
        assert_eq!(parsed.aircraft_yaw_right, b'E');

        let updated = upsert_ini_key("# keep comment\nYawLeft = Q\nInvertY = 0\n", "AircraftYawLeft", &["YawLeft"], "Z");
        assert!(updated.contains("# keep comment"));
        assert!(updated.contains("AircraftYawLeft = Z"));
        assert!(!updated.contains("YawLeft = Q"));
        let cleared = parse("X = none\nRT = unbound\n").expect("unbound buttons/axes parse");
        assert!(!cleared.buttons.iter().any(|&(_, bit)| bit == X));
        assert!(cleared.axes[1].is_empty());

        use beer_core::pad::PadControl as C;
        let bound = bound_keys_of(&parsed);
        let keys_of = |c: C| bound.iter().find(|(k, _)| *k == c).map(|(_, v)| v.clone()).unwrap_or_default();
        assert_eq!(keys_of(C::A), vec![16, 13], "A prompts show Shift first, then Enter");
        assert_eq!(keys_of(C::X), vec![32, b'X']);
        assert_eq!(keys_of(C::Y), vec![b'F']);
        assert_eq!(keys_of(C::RightTrigger), vec![1]);
        assert_eq!(keys_of(C::LeftTrigger), vec![2]);
        assert_eq!(keys_of(C::LeftStickUp), vec![b'W']);
        assert_eq!(keys_of(C::Right), vec![b'E', 39]);
        assert!(keys_of(C::RightStickUp).is_empty());

        // Dedicated Sprint key in tap/holda mode also surfaces Shift on A prompts; click/hold (LS) does not.
        let tap_sprint = parse("Sprint = Shift\nSprintMode = tap\nA = Enter\n").expect("tap sprint parses");
        let tap_bound = bound_keys_of(&tap_sprint);
        assert_eq!(
            tap_bound.iter().find(|(k, _)| *k == C::A).map(|(_, v)| v.clone()).unwrap_or_default(),
            vec![16, 13]
        );
        let click_sprint = parse("Sprint = Shift\nSprintMode = click\nA = Enter\n").expect("click sprint parses");
        assert_eq!(
            click_sprint_keys(&click_sprint),
            vec![13]
        );

        // Legacy v2026.12.05 bindings.ini (Enabled, MouseSensitivity, unknown keys, [section]) parses cleanly.
        let legacy = parse(
            "[Controls]\n\
             Enabled = on\n\
             MouseSensitivity = 0.0020\n\
             InvertY = off\n\
             VehicleAutoCenter = on\n\
             MenuMouse = on\n\
             Prompts = auto\n\
             UnknownLegacyKey = 123\n\
             A = Shift, Enter\n\
             LookUp = I\n",
        )
        .expect("legacy v2026.12.05 bindings.ini parses");
        assert!(legacy.enabled);
        assert_eq!(legacy.aim.sensitivity, Some(0.0020));
        assert_eq!(legacy.vehicle.auto_center, AutoCenterMode::On);
        assert_eq!(legacy.axes[9], vec![b'I']);

        let disabled = parse("Enabled = off\nA = Shift\n").expect("Enabled=off parses");
        assert!(!disabled.enabled);

        // Fallback path resolution checks package root, exe dir, and auto-create target.
        let tmp = std::env::temp_dir().join(format!("beer-mnk-resolve-{}", std::process::id()));
        let bin = tmp.join("bin");
        let lad = tmp.join("lad");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(tmp.join("options.ini"), "frame_rate = 60\n").unwrap();
        // No bindings.ini anywhere -> chooses package root beside options.ini to auto-create.
        assert_eq!(
            resolve_bindings_path(None, Some(&bin), Some(&lad)),
            (tmp.join("bindings.ini"), false)
        );
        // Dropping bindings.ini beside bin\beer.exe (old v2026.12.05 habit) is found automatically.
        std::fs::write(bin.join("bindings.ini"), "A = Shift\n").unwrap();
        assert_eq!(
            resolve_bindings_path(None, Some(&bin), Some(&lad)),
            (bin.join("bindings.ini"), true)
        );
        // Package root bindings.ini takes precedence over bin\bindings.ini.
        std::fs::write(tmp.join("bindings.ini"), "A = Shift\n").unwrap();
        assert_eq!(
            resolve_bindings_path(None, Some(&bin), Some(&lad)),
            (tmp.join("bindings.ini"), true)
        );
        // Default bindings include IJKL right-stick minigame fallback without polluting R-stick prompts.
        assert_eq!(parsed.axes[6], vec![b'J']);
        assert_eq!(parsed.axes[7], vec![b'L']);
        assert_eq!(parsed.axes[8], vec![b'K']);
        assert_eq!(parsed.axes[9], vec![b'I']);

        // Positional 360-degree virtual stick holds exact angle steady when mouse stops,
        // clamps radially to the unit circle, and slides smoothly around the perimeter.
        let mut ms = Mouse::default();
        ms.update_positional_stick([200, 0], 0.135);
        assert!((ms.stick[0] - 1.0).abs() < 1e-5 && ms.stick[1].abs() < 1e-5);
        // Zero mouse movement must keep the exact held position (never snap back to 0).
        ms.update_positional_stick([0, 0], 0.135);
        assert!((ms.stick[0] - 1.0).abs() < 1e-5 && ms.stick[1].abs() < 1e-5);
        // Moving diagonally up-left pulls cleanly inside/along the unit circle.
        ms.update_positional_stick([-100, -100], 0.135);
        assert!(ms.stick[0].hypot(ms.stick[1]) <= 1.0 + 1e-5);
        assert!(ms.stick[1] > 0.0);

        // Diagonal WASD left stick normalizes cleanly to unit circle (radius 1.0, not sqrt(2)).
        let diag = eval_pad(
            &parsed,
            |vk| vk == b'W' || vk == b'D',
            &[ks(b'W'), ks(b'D')],
            Seat::None,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert!((diag.left_x.hypot(diag.left_y) - 1.0).abs() < 1e-4);

        // Scripted/cinematic vehicle camera keeps W/S on left_y when Shift/Ctrl are not held.
        let cin_ws = eval_pad(
            &parsed,
            |vk| vk == b'W',
            &[ks(b'W')],
            Seat::Driver,
            true,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(cin_ws.right_trigger, 1.0);
        assert_eq!(cin_ws.left_y, 1.0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn switch_shoulder_suppresses_x_only_while_aiming_on_foot_and_native_actions_parse() {
        let b = parse(DEFAULT_BINDINGS_INI).expect("default bindings parse");
        assert!(b.native_actions.enabled);
        assert!(b.native_actions.wheel_weapon_switch);
        assert!(b.native_actions.wheel_zoom);
        assert_eq!(b.native_actions.headlights, b'H');
        assert_eq!(b.native_actions.quick_throw, b'G');
        assert_eq!(b.native_actions.switch_shoulder, b'X');
        assert_eq!(b.native_actions.dive, 0x11);
        assert_eq!(b.native_actions.vehicle_aim, 2);

        // Aiming on foot (Mouse2 + X): X is suppressed from Xbox X so only native shoulder swap fires.
        let aim_x = eval_pad(
            &b,
            |vk| vk == 2 || vk == b'X',
            &[ks(b'X')],
            Seat::None,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(aim_x.left_trigger, 1.0);
        assert_eq!(aim_x.buttons & X, 0, "X must not send Xbox X while aiming on foot");

        // Aiming on foot (Mouse2 + Space): Space still sends Xbox X (combat roll / jump).
        let aim_space = eval_pad(
            &b,
            |vk| vk == 2 || vk == 0x20,
            &[ks(0x20)],
            Seat::None,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(aim_space.buttons & X, X);

        // Walking without aiming (X alone): X still sends Xbox X normally.
        let walk_x = eval_pad(
            &b,
            |vk| vk == b'X',
            &[ks(b'X')],
            Seat::None,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(walk_x.buttons & X, X);

        // When NativeActions = 0, aiming + X keeps Xbox X untouched.
        let off = parse("NativeActions = 0\nWheelWeaponSwitch = 0\nWheelZoom = 0\nLT = Mouse2\nX = Space, X\n")
            .expect("native actions off parses");
        assert!(!off.native_actions.enabled);
        assert!(!off.native_actions.wheel_weapon_switch);
        assert!(!off.native_actions.wheel_zoom);
        let off_aim_x = eval_pad(
            &off,
            |vk| vk == 2 || vk == b'X',
            &[ks(b'X')],
            Seat::None,
            false,
            false,
            UiMode::None,
            PadState::default(),
            0,
            [0.0; 2],
        );
        assert_eq!(off_aim_x.buttons & X, X);
    }

    fn click_sprint_keys(b: &Bindings) -> Vec<u8> {
        bound_keys_of(b)
            .into_iter()
            .find(|(k, _)| *k == beer_core::pad::PadControl::A)
            .map(|(_, v)| v)
            .unwrap_or_default()
    }

    // Following the game's controller layout.

    fn routed_pad(
        b: &Bindings, held: impl Fn(u8) -> bool, keys: &[KeyState], seat: Seat, radial: bool, ui: UiMode,
        controls: GameplayControls,
    ) -> PadState {
        eval_pad_with(b, held, keys, seat, false, radial, ui, PadState::default(), 0, [0.0; 2], controls)
    }

    fn on_layout(layout: PadLayout) -> GameplayControls {
        GameplayControls { layout, ..Default::default() }
    }

    #[test]
    fn auto_pad_layout_follows_the_file_and_defaults_to_the_stock_keys() {
        assert!(parse(DEFAULT_BINDINGS_INI).unwrap().auto_pad_layout);
        let b = parse("auto_pad_layout = off").unwrap();
        assert!(!b.auto_pad_layout);
        assert_eq!(b.axes[5], Vec::<u8>::new());
        assert!(parse_bindings("A = Space\nAutoPadLayout = maybe", true).is_err());
        let text = "A = Space\nAutoPadLayout = 0\nAUTO_PAD_LAYOUT = Yes # restore";
        assert!(parse_bindings(text, true).unwrap().auto_pad_layout);
        // The stock keys under other names, and other preferences, are stock.
        let stock = DEFAULT_BINDINGS_INI
            .replace("Shift, Enter", "0x10, Return")
            .replace("Ctrl", "Control")
            .replace("MoveUp = W", "MoveUp = 0x57")
            .replace("Sensitivity = 0.135", "Sensitivity = 0.2");
        assert!(parse(&stock).unwrap().auto_pad_layout);
        assert!(!parse(&format!("{stock}\nAutoPadLayout = 0")).unwrap().auto_pad_layout);
        for custom in [
            DEFAULT_BINDINGS_INI.replace("B = R, Backspace", "B = C, Backspace"),
            DEFAULT_BINDINGS_INI.replace("LS = Ctrl", "LS = none"),
            DEFAULT_BINDINGS_INI.replace("MoveUp = W", "MoveUp = Z"),
            DEFAULT_BINDINGS_INI.replace("SwitchShoulder = X", "SwitchShoulder = Z"),
            DEFAULT_BINDINGS_INI.replace("Horn = none", "Horn = N"),
            "A = Space\nB = Ctrl\nLS = Shift\nX = R".to_owned(),
        ] {
            assert!(!parse(&custom).unwrap().auto_pad_layout, "{custom}");
            assert!(!parse(&format!("{custom}\nAutoPadLayout = 0")).unwrap().auto_pad_layout);
            assert!(parse(&format!("{custom}\nauto_pad_layout = 1")).unwrap().auto_pad_layout);
        }
        // The Simple style is literal by design: its rows never follow.
        let simple = DEFAULT_BINDINGS_INI.replace("KeyStyle = smart", "KeyStyle = simple");
        assert!(!parse(&format!("{simple}\nAutoPadLayout = 1")).unwrap().auto_pad_layout);
    }

    #[test]
    fn horn_is_a_one_key_row_that_is_unbound_by_default() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        assert_eq!(b.horn, 0);
        let meta = CONTROLS.iter().find(|meta| meta.key == "Horn").unwrap();
        assert_eq!(meta.default_text, "none");
        let horn = parse("Horn = N\nLS = Ctrl\n").unwrap();
        assert_eq!(horn.horn, b'N');
        // Unbound, the left stick keys honk in a car as before; bound, the
        // horn key honks and Ctrl only leans.
        let ctrl = pad_of(&b, &[0xA2], Seat::Driver, UiMode::None);
        assert_eq!((ctrl.buttons, ctrl.left_y), (LEFT_STICK, -1.0));
        let ctrl = pad_of(&horn, &[0xA2], Seat::Driver, UiMode::None);
        assert_eq!((ctrl.buttons, ctrl.left_y), (0, -1.0));
        assert_eq!(pad_of(&horn, &[b'N'], Seat::Driver, UiMode::None).buttons, LEFT_STICK);
        assert_eq!(pad_of(&horn, &[b'N'], Seat::None, UiMode::None).buttons, 0);
        assert_eq!(pad_of(&horn, &[0xA2], Seat::None, UiMode::None).buttons, LEFT_STICK);
        // A horn key is not a light trigger key.
        assert_eq!(parse("LT = Mouse2\nRT = Mouse1\nHorn = U").unwrap().light_triggers, [0, b'O']);
    }

    #[test]
    fn npc_dialogue_keys_press_exactly_the_displayed_button_across_layouts() {
        use beer_core::pad::PadControl as C;
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (5, 7), (7, 6)]);
        let classic = PadLayout::default();
        let custom = PadLayout::with_routes(&[(6, 7), (7, 5), (5, 4), (4, 6)]);
        let rebound = parse("AutoPadLayout = 1\nA = H\nX = K\nB = Space\nY = J\nLS = Z").unwrap();
        for (name, b, detected, expected) in [
            ("Standard", parse(DEFAULT_BINDINGS_INI).unwrap(), standard, [0x20, b'R', 0x11, b'F']),
            ("Classic", parse(DEFAULT_BINDINGS_INI).unwrap(), classic, [0x10, 0x20, b'R', b'F']),
            ("Custom", rebound, custom, [b'J', b'H', b'K', 0x20]),
        ] {
            let layout = on_foot_layout(&b, detected);
            let caps = foot_caps(layout);
            let bound = bound_keys_of(&b);
            let displayed = [6, 7, 5, 4].map(|button| {
                let source = caps.foot_label(button).unwrap_or(button);
                let control = match source {
                    6 => C::A,
                    7 => C::X,
                    5 => C::B,
                    4 => C::Y,
                    10 => C::LeftStick,
                    _ => panic!("unexpected dialogue source {source}"),
                };
                bound.iter().find(|(c, _)| *c == control).unwrap().1[0]
            });
            assert_eq!(displayed, expected, "{name}");
            assert_eq!(displayed.iter().filter(|&&vk| vk == 0x20).count(), 1, "{name}");
            for (vk, button) in displayed.into_iter().zip([A, X, B, Y]) {
                let keys = [ks(key_sides(vk)[0])];
                let pad =
                    routed_pad(&b, |vk| key_held(&keys, vk), &keys, Seat::None, false, UiMode::None, on_layout(layout));
                assert_eq!(pad.buttons, button, "{name} key {vk}");
            }
        }
    }

    #[test]
    fn custom_on_foot_buttons_and_labels_can_bypass_the_detected_layout() {
        let detected = PadLayout::with_routes(&[(6, 10), (10, 5), (5, 7), (7, 6)]);
        let keys = "LS = Shift\nA = Space, Enter\nB = Ctrl, Backspace\nX = R, X\n";
        for (setting, auto) in [("", false), ("AutoPadLayout = 1", true), ("AutoPadLayout = 0", false)] {
            let b = parse(&format!("{keys}{setting}")).unwrap();
            let layout = on_foot_layout(&b, detected);
            let caps = foot_caps(layout);
            let press = |vk, ui, radial| {
                let keys = [ks(vk)];
                routed_pad(&b, |vk| key_held(&keys, vk), &keys, Seat::None, radial, ui, on_layout(layout)).buttons
            };
            for (vk, literal, routed) in [(0x20, A, LEFT_STICK), (0xa0, LEFT_STICK, B), (0xa2, B, X), (b'R', X, A)] {
                assert_eq!(press(vk, UiMode::None, false), if auto { routed } else { literal }, "{setting}");
                assert_eq!(press(vk, UiMode::Menu, false), literal);
                assert_eq!(press(vk, UiMode::None, true), literal);
            }
            if auto {
                assert_eq!(caps.foot_label(10), Some(6));
                assert_eq!(caps.foot_label(6), Some(7));
            } else {
                assert_eq!(caps, beer_game::prompts::KeyCapLayout::default());
            }
        }
    }

    #[test]
    fn an_unbound_reload_key_cannot_steal_the_last_jump_button() {
        let b = parse("AutoPadLayout = 1\nA = Shift\nB = none\nX = Space\nLS = Ctrl").unwrap();
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (7, 6), (5, 7)]);
        let layout = on_foot_layout(&b, standard);
        assert_eq!(layout, PadLayout::default());
        assert_eq!(foot_caps(layout), beer_game::prompts::KeyCapLayout::default());
        assert_eq!(route_bits(layout, X), X);
    }

    #[test]
    fn rescans_keep_held_keys_and_prompts_on_one_layout_until_release() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let classic = PadLayout::default();
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (7, 6), (5, 7)]);
        for (vk, from, to) in [(b'R', 5, 7), (0xa2, 10, 5), (0xa0, 6, 10), (0x20, 7, 6)] {
            let mut state = HeldLayout::default();
            let mut sample = |next, down: &[u8]| {
                let keys = down.iter().copied().map(ks).collect::<Vec<_>>();
                let held = |vk| key_held(&keys, vk);
                let layout = state.select(&b, Seat::None, on_foot_layout(&b, next), &keys, held);
                let caps = foot_caps(layout);
                let pad = routed_pad(&b, held, &keys, Seat::None, false, UiMode::None, on_layout(layout));
                (pad.buttons, caps.foot_label(to))
            };
            let routed = (PAD_SOURCES[usize::from(to)], Some(from));
            let literal = (PAD_SOURCES[usize::from(from)], None);
            assert_eq!(sample(standard, &[vk, b'W']), routed);
            for _ in 0..60 {
                assert_eq!(sample(classic, &[vk, b'W']), routed);
            }
            assert_eq!(sample(classic, b"W"), (0, None));
            assert_eq!(sample(classic, &[vk]), literal);
            assert_eq!(sample(standard, &[vk]), literal);
            assert_eq!(sample(standard, &[]), (0, Some(from)));
            assert_eq!(sample(standard, &[vk]), routed);
        }
    }

    #[test]
    fn rescans_distinguish_modifier_sides_sprint_keys_and_vehicle_contexts() {
        let b = parse(&DEFAULT_BINDINGS_INI.replace("Sprint = none", "Sprint = Z")).unwrap();
        let classic = PadLayout::default();
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (7, 6), (5, 7)]);
        let mut state = HeldLayout::default();
        let mut select = |seat, layout, vks: &[u8]| {
            let keys = vks.iter().copied().map(ks).collect::<Vec<_>>();
            state.select(&b, seat, layout, &keys, |vk| key_held(&keys, vk))
        };
        assert_eq!(select(Seat::None, classic, &[0xa0]), classic);
        assert_eq!(select(Seat::None, standard, &[0xa1]), standard);
        assert_eq!(select(Seat::None, standard, b"WZ"), standard);
        assert_eq!(select(Seat::None, classic, b"WZ"), standard, "sprint key held");
        assert_eq!(select(Seat::None, classic, b"W"), classic);
        let driving = PadLayout::with_routes(&[(6, 7)]);
        assert_eq!(select(Seat::None, standard, b" "), standard);
        assert_eq!(select(Seat::Driver, driving, b" "), driving);
        assert_eq!(select(Seat::Driver, classic, b" "), driving);
        assert_eq!(select(Seat::Driver, classic, b"W"), classic);
    }

    #[test]
    fn on_foot_keys_follow_the_active_pad_layout() {
        let b = stock_bindings();
        let alternate = on_layout(PadLayout::with_routes(&[(6, 10), (5, 7), (7, 6), (10, 5), (9, 8)]));
        let press = |vk, controls| {
            let keys = [ks(vk)];
            let held = |key| if is_mouse_button(key) { key == vk } else { key_held(&keys, key) };
            routed_pad(&b, held, &keys, Seat::None, false, UiMode::None, controls)
        };
        assert_eq!(press(b'R', alternate).buttons, X);
        assert_eq!(press(0xa2, alternate).buttons, B);
        assert_eq!(press(0xa0, alternate).buttons, LEFT_STICK);
        assert_eq!(press(0x20, alternate).buttons, A);
        let aim = press(2, alternate);
        assert_eq!(aim.buttons, LEFT_SHOULDER);
        assert_eq!(aim.left_trigger, 0.0);
        // Focus is a chord of its own and never moves.
        assert_eq!(press(0x14, alternate).buttons, LEFT_STICK | RIGHT_STICK);

        let stock = GameplayControls::default();
        assert_eq!(press(b'R', stock).buttons, B);
        assert_eq!(press(0xa2, stock).buttons, LEFT_STICK);
        assert_eq!(press(2, stock).left_trigger, 1.0);
        assert_eq!(press(b'X', stock).buttons, X);
    }

    #[test]
    fn a_sprint_key_presses_the_buttons_sprint_moved_to() {
        let b = parse("MoveUp = W\nSprint = Z\nSprintMode = tap\nA = Shift\nLS = Ctrl\n").unwrap();
        let alternate = on_layout(PadLayout::with_routes(&[(6, 10), (10, 6)]));
        let pad = |sprint, controls| {
            eval_pad_with(&b, |_| false, &[], Seat::None, false, false, UiMode::None, PadState::default(), sprint, [0.0; 2], controls)
                .buttons
        };
        assert_eq!(pad(A, GameplayControls::default()), A);
        assert_eq!(pad(A, alternate), LEFT_STICK);
        // A sprint that asks for the stick click itself keeps it.
        assert_eq!(pad(LEFT_STICK, alternate), LEFT_STICK);
    }

    #[test]
    fn layout_routes_custom_actions_once_and_leaves_menu_and_quick_nav_literal() {
        let b = parse("A = K, Enter\nX = J\nLS = C\nB = L\nRT = Mouse1\nDpadDown = Down\n").unwrap();
        let controls = on_layout(PadLayout::with_routes(&[(6, 10), (10, 5), (5, 7), (7, 6), (12, 11)]));
        let press = |keys: &[u8], ui, radial| routed_pad(&b, |key| keys.contains(&key), &[], Seat::None, radial, ui, controls);
        assert_eq!(press(&[b'K', b'C', 1], UiMode::None, false).buttons, LEFT_STICK | B | RIGHT_SHOULDER);
        assert_eq!(press(&[b'J', b'L'], UiMode::None, false).buttons, A | X);
        assert_eq!(press(&[b'J', 40], UiMode::None, false).buttons, DOWN | X);
        assert_eq!(press(&[13], UiMode::None, true).buttons, A);
        assert_eq!(press(&[13], UiMode::Menu, false).buttons, A);
        assert_eq!(press(&[b'K'], UiMode::None, false).buttons, LEFT_STICK);
        assert_eq!(press(&[], UiMode::None, false).buttons, 0);
        assert_eq!(press(&[b'K'], UiMode::None, false).buttons, LEFT_STICK);
    }

    #[test]
    fn keyboard_labels_and_input_agree_for_swapped_triggers_and_bumpers() {
        let layout = PadLayout::with_routes(&[(12, 11), (11, 12), (9, 8)]);
        let controls = on_layout(layout);
        let caps = beer_game::prompts::KeyCapLayout::foot(|source| layout.source(source));
        assert_eq!(controls.route(0, 0.0, 1.0), (RIGHT_SHOULDER, 0.0, 0.0));
        assert_eq!(caps.foot_label(11), Some(12));
        assert_eq!(controls.route(RIGHT_SHOULDER, 0.0, 0.0), (0, 0.0, 1.0));
        assert_eq!(caps.foot_label(12), Some(11));
        assert_eq!(controls.route(0, 1.0, 0.0), (LEFT_SHOULDER, 0.0, 0.0));
        assert_eq!(caps.foot_label(8), Some(9));
    }

    #[test]
    fn driving_actions_follow_the_layout_without_stealing_manual_stick_clicks() {
        let b = parse("Horn = H\nHandbrake = J\nLS = Num2\nMoveUp = W\nMoveDown = S\nRT = Mouse1\n").unwrap();
        let controls = on_layout(PadLayout::with_routes(&[(10, 6), (6, 10), (12, 7), (11, 12)]));
        let caps = driving_caps(&b, Seat::Driver, controls.layout);
        assert_eq!(caps.driving_label(6), Some(10)); // A shows H (horn)
        assert_eq!(caps.driving_label(10), Some(6)); // L3 shows J (handbrake)
        assert_eq!(caps.driving_label(7), Some(12)); // X shows W (gas)
        assert_eq!(caps.driving_label(12), Some(11)); // RT shows Mouse1
        assert_eq!(caps.driving_label(11), None);
        let drive = |keys: &[u8]| routed_pad(&b, |key| keys.contains(&key), &[], Seat::Driver, false, UiMode::None, controls);
        assert_eq!(drive(&[b'H']).buttons, A);
        assert_eq!(drive(&[b'J']).buttons, LEFT_STICK);
        assert_eq!(drive(&[0x62]).buttons, LEFT_STICK);
        let pad = drive(&[b'W', 1]);
        assert_eq!((pad.buttons, pad.right_trigger), (X, 1.0));
        assert_eq!(drive(&[b'S']).left_trigger, 1.0);
        // Cinematic cameras keep the original buttons.
        let keys = [ks(b'J')];
        let cinematic = eval_pad_with(
            &b, |key| key_held(&keys, key), &keys, Seat::Driver, true, false, UiMode::None, PadState::default(), 0,
            [0.0; 2], controls,
        );
        assert_eq!(cinematic.buttons, 0, "no handbrake in a cinematic camera");
    }

    #[test]
    fn driving_partner_prompts_send_distinct_dpad_right_chords() {
        use beer_core::pad::PadControl as C;
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let normal = bound_keys_of(&b);
        let driving = driving_keys_of(&b);
        for (seat, a_key, x_key) in [(Seat::Driver, 0x20, b'X'), (Seat::Passenger, 0x10, 0x20)] {
            let caps = if seat == Seat::Driver {
                driving_caps(&b, seat, PadLayout::default())
            } else {
                beer_game::prompts::KeyCapLayout::default()
            };
            let prompt = |source, control| {
                let keys = if caps.driving_label(source) == Some(source) { &driving } else { &normal };
                keys.iter().find(|(c, _)| *c == control).unwrap().1[0]
            };
            let right = prompt(1, C::Right);
            assert_eq!(right, b'E');
            for (source, control, expected, button) in [(6, C::A, a_key, A), (7, C::X, x_key, X), (5, C::B, b'R', B)] {
                let shown = prompt(source, control);
                assert_eq!(shown, expected, "{seat:?}");
                let keys = [ks(right), ks(key_sides(shown)[0])];
                let press = |keys: &[KeyState]| {
                    routed_pad(&b, |vk| key_held(keys, vk), keys, seat, false, UiMode::None, GameplayControls::default())
                        .buttons
                };
                assert_eq!(press(&keys), RIGHT | button, "{seat:?}");
                assert_eq!(press(&keys[..1]), RIGHT);
            }
        }
    }

    #[test]
    fn motorcycle_x_prompt_holds_through_throttle_and_releases_independently() {
        use beer_core::pad::PadControl as C;
        for (text, expected) in [
            (DEFAULT_BINDINGS_INI, b'X'),
            ("MoveUp = W\nHandbrake = J\nX = J, K", b'K'),
            ("MoveUp = W\nHandbrake = J\nHorn = Space\nX = Space, K", b'K'),
            ("MoveUp = W\nHandbrake = none\nX = LCtrl, Shift, WheelUp, P", b'P'),
        ] {
            let b = parse(text).unwrap();
            let caps = driving_caps(&b, Seat::Driver, PadLayout::default());
            assert_eq!(caps.driving_label(7), Some(7));
            let keys = driving_keys_of(&b);
            let shown = keys.iter().find(|(control, _)| *control == C::X).unwrap().1[0];
            assert_eq!(shown, expected);
            for held in [false, true, true, true, false] {
                let mut keys = vec![ks(b'W')];
                if held {
                    keys.push(ks(shown));
                }
                let pad = routed_pad(
                    &b, |vk| key_held(&keys, vk), &keys, Seat::Driver, false, UiMode::None, GameplayControls::default(),
                );
                assert_eq!(pad.buttons, if held { X } else { 0 });
                assert_eq!((pad.right_trigger, pad.left_trigger, pad.left_y), (1.0, 0.0, 0.0));
            }
        }
    }

    #[test]
    fn motorcycle_space_tracks_the_riding_layout_and_the_on_foot_seat() {
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let classic = PadLayout::default();
        let moved = PadLayout::with_routes(&[(6, 7)]);
        for (layout, seat, button) in [(classic, Seat::Driver, A), (moved, Seat::Driver, X), (classic, Seat::None, X)] {
            let keys = [ks(b'W'), ks(0x20)];
            let pad = routed_pad(&b, |vk| key_held(&keys, vk), &keys, seat, false, UiMode::None, on_layout(layout));
            assert_eq!(pad.buttons, button);
            if seat == Seat::None {
                assert_eq!((pad.right_trigger, pad.left_y), (0.0, 1.0));
            } else {
                assert_eq!(pad.right_trigger, 1.0);
                let caps = driving_caps(&b, seat, layout);
                assert_eq!(caps.driving_label(layout.source(6)), Some(6));
            }
        }
    }

    #[test]
    fn moving_the_handbrake_frees_a_for_its_literal_key() {
        use beer_core::pad::{PadControl as C, VK_RETURN};
        use beer_game::prompts::LITERAL_A_SLOT;
        let b = parse(DEFAULT_BINDINGS_INI).unwrap();
        let layout = PadLayout::with_routes(&[(6, 7)]);
        let drive = |b: &Bindings, seat, ui, vk| {
            let keys = [ks(vk)];
            routed_pad(b, |key| key_held(&keys, key), &keys, seat, false, ui, on_layout(layout))
        };
        let keys = driving_keys_of(&b);
        assert!(keys.contains(&(C::A, vec![0x20])));
        assert!(keys.contains(&(LITERAL_A_SLOT, vec![VK_RETURN])));
        let caps = driving_caps(&b, Seat::Driver, layout);
        assert_eq!(caps.driving_label(7), Some(6));
        assert_eq!(caps.driving_label(6), Some(6));
        assert_eq!(caps, beer_game::prompts::KeyCapLayout::driving_with_literals(|from| Some(layout.source(from)), &[6]));
        assert_eq!(drive(&b, Seat::Driver, UiMode::None, 0x20).buttons, X);
        assert_eq!(drive(&b, Seat::Driver, UiMode::None, VK_RETURN).buttons, A);
        let shift = drive(&b, Seat::Driver, UiMode::None, 0xA0);
        assert_eq!((shift.buttons, shift.left_y), (0, 1.0));

        let normal = bound_keys_of(&b);
        assert!(normal.contains(&(C::A, vec![0x10, VK_RETURN])));
        for (seat, ui) in [(Seat::Passenger, UiMode::None), (Seat::Driver, UiMode::Menu)] {
            assert_eq!(drive(&b, seat, ui, 0xA0).buttons, A);
            assert_eq!(drive(&b, seat, ui, 0x20).buttons, X);
        }
        assert_eq!(driving_caps(&b, Seat::BoatDriver, layout).driving_label(6), Some(6));
        assert_eq!(drive(&b, Seat::BoatDriver, UiMode::None, 0x20).buttons, X);

        let b = parse("Handbrake = J\nHorn = H\nSprint = P\nA = Shift, J, H, Ctrl, WheelDown, K, L").unwrap();
        assert!(driving_keys_of(&b).contains(&(LITERAL_A_SLOT, vec![b'K', b'L'])));
        assert_eq!(driving_caps(&b, Seat::Driver, layout), caps);
        assert_eq!(drive(&b, Seat::Driver, UiMode::None, b'K').buttons, A);
        assert_eq!(drive(&b, Seat::Driver, UiMode::None, b'J').buttons, X);
        for action in [4, 10, 9, 11, 12] {
            let claimed = PadLayout::with_routes(&[(6, 7), (action, 6)]);
            assert_eq!(driving_caps(&b, Seat::Driver, claimed).driving_label(6), Some(action));
        }
        let ambiguous = PadLayout::with_routes(&[(6, 7), (10, 6), (12, 6)]);
        assert_eq!(driving_caps(&b, Seat::Driver, ambiguous).driving_label(6), None);
        for text in ["Handbrake = none\nA = Enter", "A = none", "A = Ctrl, Space, WheelUp"] {
            let b = parse(text).unwrap();
            assert_eq!(driving_caps(&b, Seat::Driver, layout).driving_label(6), None);
        }
    }

    #[test]
    fn literal_driving_prompts_skip_lean_and_horn_even_without_a_handbrake() {
        use beer_core::pad::{PadControl as C, VK_RETURN};
        for (seat, text) in [
            (Seat::BoatDriver, DEFAULT_BINDINGS_INI),
            (Seat::Driver, "Handbrake = none\nA = Shift, Enter\nX = Space, X"),
        ] {
            let b = parse(text).unwrap();
            let caps = driving_caps(&b, seat, PadLayout::default());
            assert_eq!(caps.driving_label(6), Some(6));
            assert_eq!(caps.driving_label(7), None); // Space remains usable
            let keys = driving_keys_of(&b);
            let shown = keys.iter().find(|(c, _)| *c == beer_game::prompts::LITERAL_A_SLOT).unwrap().1[0];
            assert_eq!(shown, VK_RETURN);
            for (vk, buttons, lean) in [(0xA0, 0, 1.0), (shown, A, 0.0), (0x20, X, 0.0)] {
                let pad = pad_of(&b, &[vk], seat, UiMode::None);
                assert_eq!((pad.buttons, pad.left_y), (buttons, lean));
            }
        }
        let b = parse("Horn = H\nB = H, R\nX = Ctrl, K").unwrap();
        let keys = driving_keys_of(&b);
        assert!(keys.contains(&(C::B, vec![b'R'])));
        assert!(keys.contains(&(C::X, vec![b'K'])));
        for seat in [Seat::Driver, Seat::BoatDriver] {
            let caps = driving_caps(&b, seat, PadLayout::default());
            assert_eq!(caps.driving_label(5), Some(5));
            assert_eq!(caps.driving_label(7), Some(7));
            assert_eq!(pad_of(&b, b"HRK", seat, UiMode::None).buttons, LEFT_STICK | B | X);
        }
    }

    #[test]
    fn land_handbrake_fallbacks_respect_custom_bindings_and_explicit_routes() {
        use beer_core::pad::PadControl as C;
        let b = parse("Handbrake = J\nHorn = H\nX = J, Shift, H, WheelUp, K, L\nB = J, R\n").unwrap();
        let keys = driving_keys_of(&b);
        assert!(keys.contains(&(C::X, vec![b'K', b'L'])));
        assert!(keys.contains(&(C::B, vec![b'R'])));
        let caps = driving_caps(&b, Seat::Driver, PadLayout::default());
        assert_eq!(caps.driving_label(7), Some(7));
        assert_eq!(caps.driving_label(5), Some(5));
        let boat = driving_caps(&b, Seat::BoatDriver, PadLayout::default());
        assert_eq!(boat.driving_label(7), None);
        assert_eq!(boat.driving_label(5), None);
        for action in [6, 10, 4, 11, 9, 12] {
            let layout = PadLayout::with_routes(&[(action, 7)]);
            assert_eq!(driving_caps(&b, Seat::Driver, layout).driving_label(7), Some(action));
        }
        for text in ["X = none", "X = Space", "X = Space, Ctrl, WheelUp"] {
            let b = parse(text).unwrap();
            assert!(driving_keys_of(&b).contains(&(C::X, Vec::new())));
        }
        for text in ["X = none", "X = Space, X\nHandbrake = none", "X = Space, X\nHandbrake = J"] {
            let b = parse(text).unwrap();
            assert_eq!(driving_caps(&b, Seat::Driver, PadLayout::default()).driving_label(7), None);
        }
    }

    #[test]
    fn driving_caps_are_sourced_from_the_players_bindings() {
        use beer_core::pad::PadControl as C;
        let b = parse("Horn = none\nLS = Ctrl, Num2\nHandbrake = Z\nMoveUp = I\nMoveDown = K\nRT = P, Mouse5\n").unwrap();
        let caps = driving_keys_of(&b);
        let keys = |control| caps.iter().find(|(c, _)| *c == control).unwrap().1.clone();
        assert_eq!(keys(C::LeftStick), [0x62]);
        assert_eq!(keys(C::A), [b'Z']);
        assert_eq!(keys(C::LeftTrigger), [b'K']);
        assert_eq!(keys(C::RightTrigger), [b'I']);
        assert_eq!(keys(C::RightShoulder), [6]);
        let bumper = |text| {
            let b = parse(text).unwrap();
            assert_eq!(pad_of(&b, b"Q", Seat::Driver, UiMode::None).buttons, RIGHT_SHOULDER);
            driving_keys_of(&b).into_iter().find(|(c, _)| *c == C::RightShoulder).unwrap().1
        };
        assert_eq!(bumper("RT = P\nRB = Q\nMoveUp = W"), [b'Q']);
        assert_eq!(bumper("RT = Mouse5\nRB = Q, Mouse5, Ctrl"), [6, b'Q']);
    }

    #[test]
    fn boat_fire_can_use_the_land_handbrake_key_and_its_cap() {
        use beer_core::pad::PadControl as C;
        let b = parse("RT = P\nRB = Space\nHandbrake = Space\n").unwrap();
        let drive = |seat, layout| {
            let pad = routed_pad(&b, |vk| vk == 0x20, &[], seat, false, UiMode::None, on_layout(layout));
            (pad.buttons, driving_caps(&b, seat, layout))
        };
        assert!(driving_keys_of(&b).contains(&(C::A, vec![0x20])));
        let (buttons, caps) = drive(Seat::Driver, PadLayout::default());
        assert_eq!(buttons, A);
        assert_eq!(caps.driving_label(6), Some(6));
        let (buttons, caps) = drive(Seat::BoatDriver, PadLayout::default());
        assert_eq!(buttons, RIGHT_SHOULDER);
        assert_eq!(caps.driving_label(11), Some(6));
        assert_eq!(caps.driving_label(6), None);
        let (buttons, caps) = drive(Seat::BoatDriver, PadLayout::with_routes(&[(11, 7)]));
        assert_eq!(buttons, X);
        assert_eq!(caps.driving_label(7), Some(6));
        assert_eq!(caps.driving_label(11), None);
        let b = parse("RT = Mouse1\nRB = Space\nHandbrake = Space\n").unwrap();
        let caps = driving_caps(&b, Seat::BoatDriver, PadLayout::default());
        assert_eq!(caps.driving_label(11), Some(11)); // the mouse comes first
    }

    #[test]
    fn without_a_layout_every_key_presses_exactly_what_it_did() {
        // With the default layout, and Horn unbound as the default file has
        // it, every pad equals the one made before.
        let files = [
            DEFAULT_BINDINGS_INI.to_owned(),
            DEFAULT_BINDINGS_INI.replace("KeyStyle = smart", "KeyStyle = simple"),
            DEFAULT_BINDINGS_INI.replace("Sprint = none", "Sprint = Z").replace("MenuConfirm = none", "MenuConfirm = Space"),
            DEFAULT_BINDINGS_INI.replace("Handbrake = Space", "Handbrake = none").replace("RB = Q, Mouse5", "RB = E, Q"),
        ];
        let ui_pads = [
            PadState::default(),
            PadState { buttons: A | DOWN, left_trigger: 0.5, right_trigger: 1.0, ..Default::default() },
        ];
        let sets: [&[u8]; 16] = [
            b"", b"W", b" ", b"R", &[0xA0, b'W'], &[0xA2], &[1], &[2], b"QE", b"F", &[0x14], &[0x0D],
            &[0x28, 0x20], &[0xA1, 0xA3, b'S'], &[1, 2, b'W', b'S'], b"XZIJKL",
        ];
        for text in &files {
            let b = parse(text).unwrap();
            for seat in [Seat::None, Seat::Driver, Seat::BoatDriver, Seat::AircraftPilot, Seat::Passenger] {
                for vks in sets {
                    let keys: Vec<_> = vks.iter().copied().filter(|vk| !is_mouse_button(*vk)).map(ks).collect();
                    let held = |vk: u8| if is_mouse_button(vk) { vks.contains(&vk) } else { key_held(&keys, vk) };
                    for (cinematic, radial, ui) in [
                        (false, false, UiMode::None),
                        (true, false, UiMode::None),
                        (false, true, UiMode::None),
                        (false, false, UiMode::Menu),
                    ] {
                        for ui_pad in ui_pads {
                            for sprint in [0, A, LEFT_STICK] {
                                for blocked in [[false; 2], [true, false], [false, true]] {
                                    let before = eval_pad_before(
                                        &b, held, &keys, seat, cinematic, radial, ui, ui_pad, sprint, [0.25, -0.5], blocked,
                                    );
                                    let now = eval_pad_with(
                                        &b, held, &keys, seat, cinematic, radial, ui, ui_pad, sprint, [0.25, -0.5],
                                        GameplayControls { layout: PadLayout::default(), blocked_triggers: blocked },
                                    );
                                    assert_eq!(before, now, "{seat:?} {vks:?} {cinematic} {radial} {ui:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The pad as it was made before following the game's layout, kept to
    /// prove that without a layout every key presses exactly what it did.
    #[allow(clippy::too_many_arguments)]
    fn eval_pad_before(
        b: &Bindings,
        held: impl Fn(u8) -> bool,
        keys: &[KeyState],
        seat: Seat,
        cinematic: bool,
        radial_wheel: bool,
        ui: UiMode,
        ui_pad: PadState,
        sprint_buttons: u32,
        mouse_stick: [f32; 2],
        blocked_triggers: [bool; 2],
    ) -> PadState {
        let in_world = ui == UiMode::None;
        // The Simple rows are the pad's buttons in any seat.
        let seat = if b.style == KeyStyle::Simple { Seat::None } else { seat };
        // On the title's menus and map a `MenuConfirm` key is A alone: Space
        // confirms there, and in the world it is still only what its rows say.
        let menu_keys: &[u8] = if in_world { &[] } else { &b.menu_confirm };
        // Holding D-Pad Down opens the game's Quick Navigation / Camera overlay
        // (`CINEMATIC [Esc]`, `MARKERS [Tab][Q]`, `CAMERA 1/2/3 [Space]`); yield
        // Space handbrake and aircraft yaw/shoot overrides so overlay buttons work
        // natively in cars and aircraft while keeping W/S/A/D driving intact.
        let quick_nav_held = in_world
            && b.buttons
                .iter()
                .any(|&(vk, bit)| bit == DOWN && vk != 0 && held(vk));
        let driving = in_world && matches!(seat, Seat::Driver | Seat::BoatDriver);
        let handbrake_active =
            in_world && seat == Seat::Driver && !cinematic && !quick_nav_held && b.handbrake != 0;
        let piloting = in_world && seat == Seat::AircraftPilot && !quick_nav_held;
        let yaw_left_vk = if piloting { b.aircraft_yaw_left } else { 0 };
        let yaw_right_vk = if piloting { b.aircraft_yaw_right } else { 0 };
        let yaw_stole_rb = piloting
            && b.buttons.iter().any(|&(vk, bit)| {
                bit == RIGHT_SHOULDER && vk != 0 && (vk == yaw_left_vk || vk == yaw_right_vk)
            });
        let space_is_only_x = b.buttons.iter().any(|&(vk, bit)| vk == 0x20 && bit == X)
            && !b.buttons.iter().any(|&(vk, bit)| vk == 0x20 && bit != X);
        let shoot_fallback_vk =
            if yaw_stole_rb && space_is_only_x && yaw_left_vk != 0x20 && yaw_right_vk != 0x20 {
                0x20
            } else {
                0
            };
        let lean_key = |vk: u8| matches!(vk, 0x10 | 0x11 | 0xA0..=0xA3);
        // While aiming on foot with `NativeActions = 1`, suppress the `SwitchShoulder` key
        // (default `X`) from pressing Xbox pad buttons (e.g. `X = Space, X`) so it only fires
        // native `INPUT_SWITCH_SHOULDER` without jumping/rolling/reloading.
        let aiming_on_foot = in_world
            && seat == Seat::None
            && !radial_wheel
            && b.axes[0].iter().copied().any(&held);
        let suppress_shoulder_vk = if aiming_on_foot
            && b.native_actions.enabled
            && b.native_actions.switch_shoulder != 0
        {
            b.native_actions.switch_shoulder
        } else {
            0
        };

        let mut buttons = b
            .buttons
            .iter()
            .filter(|&&(vk, bit)| {
                !(driving && lean_key(vk) && bit != LEFT_STICK)
                    && !(handbrake_active && vk == b.handbrake)
                    && !(yaw_left_vk != 0 && vk == yaw_left_vk)
                    && !(yaw_right_vk != 0 && vk == yaw_right_vk)
                    && !(shoot_fallback_vk != 0 && vk == shoot_fallback_vk)
                    && !(suppress_shoulder_vk != 0 && vk == suppress_shoulder_vk)
                    && !menu_keys.contains(&vk)
                    && held(vk)
            })
            .fold(ui_pad.buttons, |v, &(_, bit)| v | bit)
            | sprint_buttons;

        if menu_keys.iter().copied().any(&held) {
            buttons |= A;
        }
        if handbrake_active && held(b.handbrake) {
            buttons |= A;
        }
        if yaw_left_vk != 0 && held(yaw_left_vk) {
            buttons |= X;
        }
        if yaw_right_vk != 0 && held(yaw_right_vk) {
            buttons |= B;
        }
        if shoot_fallback_vk != 0 && held(shoot_fallback_vk) {
            buttons |= RIGHT_SHOULDER;
        }
        if in_world && b.focus.iter().copied().any(&held) {
            buttons |= LEFT_STICK | RIGHT_STICK;
        }

        let axis_any = |vks: &[u8], skip_vk: &[u8]| -> f32 {
            u8::from(vks.iter().copied().any(|vk| !skip_vk.contains(&vk) && !menu_keys.contains(&vk) && held(vk))) as f32
        };
        let yaw_skip = [yaw_left_vk, yaw_right_vk];
        let trigger = |i: usize| {
            if blocked_triggers[i] {
                0.0
            } else {
                axis_any(&b.axes[i], if piloting { &yaw_skip } else { &[] })
            }
        };
        let lt_base = trigger(0);
        let rt_base = trigger(1);
        let move_left = axis_any(&b.axes[2], &[]);
        let move_right = axis_any(&b.axes[3], &[]);
        let move_down = axis_any(&b.axes[4], &[]);
        let move_up = axis_any(&b.axes[5], &[]);
        let look_left = axis_any(&b.axes[6], &[]);
        let look_right = axis_any(&b.axes[7], &[]);
        let look_down = axis_any(&b.axes[8], &[]);
        let look_up = axis_any(&b.axes[9], &[]);

        let mut left_trigger = lt_base.max(ui_pad.left_trigger);
        let mut right_trigger = rt_base.max(ui_pad.right_trigger);
        let mut left_y = move_up - move_down;

        if driving {
            // W / S are gas / brake, Shift / Ctrl lean (left stick Y), and Handbrake
            // sends A (land vehicles only). In normal driving, LMB fires RB without
            // RMB braking or strobing LB; in Cinematic Camera, RMB / LMB stay LT / RT
            // so `SPEED 1 / 2 / 3 [RMB] [LMB]` prompts work alongside W / S.
            if cinematic {
                left_trigger = left_trigger.max(move_down);
                right_trigger = right_trigger.max(move_up);
            } else {
                let lt_kb = axis_any(&b.axes[0], &[2]);
                let rt_kb = axis_any(&b.axes[1], &[1]);
                left_trigger = lt_kb.max(move_down).max(ui_pad.left_trigger);
                right_trigger = rt_kb.max(move_up).max(ui_pad.right_trigger);
                if !radial_wheel && held(1) {
                    buttons |= RIGHT_SHOULDER;
                }
            }
            let lean_fwd = u8::from(key_held(keys, 0x10)) as f32;
            let lean_back = u8::from(key_held(keys, 0x11)) as f32;
            let lean = lean_fwd - lean_back;
            // In Cinematic / scripted vehicle cameras, let W/S also drive left_y when
            // Shift/Ctrl are not held so scripted vehicle minigames keep W/S on Left Stick.
            left_y = if cinematic && lean == 0.0 {
                move_up - move_down
            } else {
                lean
            };
        }

        let (left_x, left_y) = normalize_unit_circle(move_right - move_left, left_y);
        let (look_x, look_y) = normalize_unit_circle(look_right - look_left, look_up - look_down);
        PadState {
            buttons,
            left_trigger,
            right_trigger,
            left_x,
            left_y,
            // Keyboard look keys override the mouse while held; normalized to unit circle.
            right_x: if look_x != 0.0 || look_y != 0.0 { look_x } else { mouse_stick[0] },
            right_y: if look_x != 0.0 || look_y != 0.0 { look_y } else { mouse_stick[1] },
        }
    }
}
