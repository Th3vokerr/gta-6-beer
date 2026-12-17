//! `gameinput.dll`: input devices from the host. The title gets two: one
//! gamepad and the keyboard, both connected from the start to the end.
//!
//! The host's pads (host slots 0-3) come from SDL3 when its DLL is there
//! and starts (`sdl`: XInput's pads and the DualShock 4 and DualSense
//! too), else from XInput (`host`). Every poll they are joined into the one
//! gamepad ([`merged`]), with the keyboard's and mouse's stand-in presses
//! on top (`FALLBACK_BUTTONS`, or `mnk` with a bindings file). The title
//! is one player's: which host slot a pad sits in, what else the host lists
//! as a pad ahead of it (a keyboard's analog-joystick interface, a virtual
//! pad), and a pad that sleeps, goes and comes back in another slot are
//! then nothing the title has to follow: its device never changes.
//!
//! A poll thread turns host state into readings (a new one per change).
//! `BEER_INPUT_SCRIPT` plays a script of presses on host slot 0 (`script`).
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

pub(crate) mod menumouse;
pub mod mnk;
pub mod playstation;
mod feedback;
mod haptics;
mod ps5_trigger;
pub(crate) mod sticks;
mod taps;
mod touchpad;
pub(crate) use feedback::set_feedback_strength;
pub(crate) use mnk::aim_settings;

/// The F10 settings menu has the input.
pub(crate) fn f10_open() -> bool {
    mnk::MENU_OPEN.load(Ordering::Relaxed)
}
mod script;
mod sdl;
mod stats;

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Host pad slots: what the host's source lists, joined into [`PAD`].
const PADS: usize = 4;
/// The title's devices: the gamepad, the keyboard.
const PAD: usize = 0;
const KEYBOARD: usize = 1;
const DEVICES: usize = 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 32;
const POLL: Duration = Duration::from_millis(8);

/// The keyboard's stand-in gamepad (virtual key, button); README lists it.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

impl PadState {
    /// Whether anything on the pad is pressed or held off its rest.
    fn pressed(&self) -> bool {
        self.buttons != 0
            || [self.left_trigger, self.right_trigger, self.left_x, self.left_y, self.right_x, self.right_y]
                .iter()
                .any(|v| v.abs() > 0.25)
    }
}

/// The kind of device the player used last, for live auto-switching prompts
/// (`BEER_PROMPTS=auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastInput {
    /// A key, a mouse button/wheel, or deliberate mouse movement.
    KeyboardMouse,
    /// An Xbox / generic host pad read through XInput or SDL.
    Pad,
    /// A DualSense / DualSense Edge / DualShock 4 read over native HID or SDL.
    PlayStationPad,
}

/// [`LastInput`] encoded as a u8; 0 until any input is seen.
static LAST_INPUT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl LastInput {
    const fn code(self) -> u8 {
        match self {
            Self::KeyboardMouse => 1,
            Self::Pad => 2,
            Self::PlayStationPad => 3,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::KeyboardMouse),
            2 => Some(Self::Pad),
            3 => Some(Self::PlayStationPad),
            _ => None,
        }
    }
}

/// Returns `true` if any XInput controller (Xbox / XInput-compatible pad) is
/// currently connected on slots 0..4. Used at startup so auto-switching prompts
/// pick Xbox icons as the base icon movie instead of keyboard key caps.
pub fn xinput_connected() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
        for slot in 0..4u32 {
            // SAFETY: plain-data struct zeroed and filled by XInputGetState.
            let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
            if unsafe { XInputGetState(slot, &mut state) } == 0 {
                return true;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Installs the DualSense adaptive-trigger, R2 vehicle notch, PS5 rumble curve,
/// dynamic light bar and USB PadHaptics hooks (ported from upstream). Call once the title is mapped, before it runs.
pub fn install_dualsense_triggers() {
    #[cfg(windows)]
    {
        playstation::install_hook();
        haptics::install();
    }
}

/// Stops rumble and releases DualSense adaptive triggers on all open
/// PlayStation pads; `true` when a pad was told to.
pub fn stop_playstation_rumble() -> bool {
    #[cfg(windows)]
    {
        playstation::stop_rumble()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Releases DualSense adaptive triggers, stops rumble on PlayStation pads and
/// stops USB PadHaptics. Safe from any exit path, more than once.
pub fn shutdown() {
    #[cfg(windows)]
    {
        haptics::stop();
        playstation::stop_rumble();
    }
}

pub(crate) fn note_input(input: LastInput) {
    LAST_INPUT.store(input.code(), Ordering::Relaxed);
}

/// The kind of device the player used last; `None` until any input is seen.
pub fn last_input() -> Option<LastInput> {
    LastInput::from_code(LAST_INPUT.load(Ordering::Relaxed))
}

/// A pad of the host's (not the script, not the keyboard) has pressed
/// something since the start.
static HOST_PAD_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Per host slot: the times the host's state for it changed (its packet
/// number), since the last report.
static HOST_PACKETS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];
/// Per host slot: by how much its packet number rose, since the last
/// report (above [`HOST_PACKETS`]: the host's state changed more than once
/// between two polls).
static HOST_PACKET_STEPS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];

/// What a read of a host slot with a pad feeds besides its state, for
/// either host source: the counts of its packet number ([`HOST_PACKETS`],
/// [`HOST_PACKET_STEPS`]), a debug line per press and release, and
/// [`HOST_PAD_USED`].
#[derive(Default)]
struct Packets {
    /// The packet number last seen per slot.
    packet: [Option<u32>; PADS],
    /// Per slot, what was down when last read: XInput's button bits, and
    /// above them the two triggers past half way.
    down: [u32; PADS],
}

impl Packets {
    /// A read of `slot`: its packet number (a count of the host state's
    /// changes), what is down (in [`Packets::down`]'s layout), its state.
    fn read(&mut self, slot: usize, packet: u32, down: u32, pad: &PadState) {
        let steps = self.packet[slot].map_or(0, |before| packet.wrapping_sub(before));
        if self.packet[slot] != Some(packet) {
            self.packet[slot] = Some(packet);
            HOST_PACKETS[slot].fetch_add(1, Ordering::Relaxed);
            HOST_PACKET_STEPS[slot].fetch_add(u64::from(steps), Ordering::Relaxed);
        }
        // A line per press and release, with the log's own time: beside
        // the kernel's time for the same event (`evtest` on the pad) it
        // gives the delay below this read.
        if down != self.down[slot] {
            tracing::debug!(
                "input edge: host slot {slot} buttons {:#06x} -> {:#06x}, triggers down (left, right) {:?} -> {:?}, \
                 packet number up {steps}",
                self.down[slot] & 0xffff,
                down & 0xffff,
                (self.down[slot] >> 16 & 1, self.down[slot] >> 17 & 1),
                (down >> 16 & 1, down >> 17 & 1),
            );
            self.down[slot] = down;
        }
        if pad.pressed() {
            menumouse::on_pad_activity();
            if !HOST_PAD_USED.load(Ordering::Relaxed) {
                HOST_PAD_USED.store(true, Ordering::Relaxed);
                tracing::debug!(slot, "input: a host pad is in use, the keyboard no longer presses the pads");
            }
        }
    }

    /// `slot` was found empty: the next pad there starts a count of its own.
    fn gone(&mut self, slot: usize) {
        self.packet[slot] = None;
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The host's input.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Whether the pad in host slot `slot` is a PlayStation controller.
    fn pad_is_playstation(&self, _slot: usize) -> bool {
        false
    }
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// What sets a pad's motor speeds on the host (slot; low frequency,
    /// left; high frequency, right). Apart from the source: the host's call
    /// can block, and must not hold up the readings.
    fn rumbler(&self) -> Rumbler;
}

type Rumbler = Box<dyn FnMut(usize, u16, u16) + Send>;

fn fallback(keys: &[KeyState]) -> PadState {
    let on = |vk: u8| {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    PadState {
        buttons: FALLBACK_BUTTONS
            .iter()
            .filter(|(vk, _)| on(*vk) != 0.0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(b'Z'),
        right_trigger: on(b'C'),
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: on(b'L') - on(b'J'),
        right_y: on(b'I') - on(b'K'),
    }
}

/// The host's pads as one: every button held on any of them, each trigger
/// its furthest press, each stick the one pushed furthest. It is how the
/// title itself joins the devices of one player, so a second pad in the
/// player's hands, or lying on the desk, acts as it would there.
fn merged(pads: &[Option<PadState>; PADS]) -> PadState {
    pads.iter().flatten().fold(PadState::default(), join)
}

/// How far a stick is pushed (squared).
fn reach(x: f32, y: f32) -> f32 {
    x * x + y * y
}

/// The stick pushed further of two, as an (x, y) pair: a stick resting or
/// drifting on one never cancels the other's push.
fn further(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    if reach(b.0, b.1) > reach(a.0, a.1) { b } else { a }
}

/// Two pads as one: every button held on either, each trigger its furthest
/// press, each stick the one pushed further.
fn join(a: PadState, b: &PadState) -> PadState {
    let (left_x, left_y) = further((a.left_x, a.left_y), (b.left_x, b.left_y));
    let (right_x, right_y) = further((a.right_x, a.right_y), (b.right_x, b.right_y));
    PadState {
        buttons: a.buttons | b.buttons,
        left_trigger: a.left_trigger.max(b.left_trigger),
        right_trigger: a.right_trigger.max(b.right_trigger),
        left_x,
        left_y,
        right_x,
        right_y,
    }
}

/// A pad with the keyboard's stand-in state on top: its buttons added, a
/// trigger the keys drive taking the keys' value while held, and each stick
/// the one pushed further. A mouse-held stick (a minigame's, at rest where
/// it was left) never cancels the pad's stick, and the pad's drift never
/// cancels the keys'.
fn with_keys(pad: PadState, keys: &PadState) -> PadState {
    let or = |pad: f32, key: f32| if key != 0.0 { key } else { pad };
    let (left_x, left_y) = further((pad.left_x, pad.left_y), (keys.left_x, keys.left_y));
    let (right_x, right_y) = further((pad.right_x, pad.right_y), (keys.right_x, keys.right_y));
    PadState {
        buttons: pad.buttons | keys.buttons,
        left_trigger: or(pad.left_trigger, keys.left_trigger),
        right_trigger: or(pad.right_trigger, keys.right_trigger),
        left_x,
        left_y,
        right_x,
        right_y,
    }
}

#[test]
fn a_held_mouse_stick_never_cancels_the_pad_stick() {
    let pad = PadState { right_x: 0.9, ..PadState::default() };
    let mouse = PadState { right_x: 0.04, right_y: -0.045, ..PadState::default() };
    let both = with_keys(pad, &mouse);
    assert_eq!((both.right_x, both.right_y), (0.9, 0.0));
    // The keys pushed full beat the pad's drift.
    let drift = PadState { left_x: 0.02, left_y: -0.01, ..PadState::default() };
    let keys = PadState { left_y: 1.0, ..PadState::default() };
    let both = with_keys(drift, &keys);
    assert_eq!((both.left_x, both.left_y), (0.0, 1.0));
    // Nothing on the keys: the pad as it is.
    let both = with_keys(drift, &PadState::default());
    assert_eq!((both.left_x, both.left_y), (0.02, -0.01));
}

/// Enter pressed with Alt held is Alt+Enter, the window's full-screen key:
/// it is kept from everyone (the menu, the bindings, the title) until let
/// go, so it never also presses what Enter is bound to.
fn alt_enter(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    // Bit 0: Enter kept; bit 1: Enter held at the last poll.
    static LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let vks: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
    let last = LAST.load(Ordering::Relaxed);
    let latched = alt_enter_latch(last & 1 != 0, last & 2 != 0, &vks);
    LAST.store(u8::from(latched) | u8::from(vks.contains(&VK_RETURN)) << 1, Ordering::Relaxed);
    if latched {
        keys.retain(|k| k.virtual_key != VK_RETURN);
    }
    keys
}

const VK_RETURN: u8 = 0x0D;

/// Whether Enter is kept from the poll of `vks`: `latched` it was kept at
/// the last poll, `was` it was held then.
fn alt_enter_latch(latched: bool, was: bool, vks: &[u8]) -> bool {
    let enter = vks.contains(&VK_RETURN);
    let alt = vks.iter().any(|vk| matches!(vk, 0x12 | 0xA4 | 0xA5));
    enter && (latched || (!was && alt))
}

#[test]
fn alt_enter_is_kept_from_the_title_until_enter_is_let_go() {
    let (mut latched, mut was) = (false, false);
    let mut poll = |vks: &[u8]| {
        latched = alt_enter_latch(latched, was, vks);
        was = vks.contains(&VK_RETURN);
        latched
    };
    assert!(!poll(&[VK_RETURN]));
    // Alt pressed while Enter is held: no Alt+Enter, Enter stays.
    assert!(!poll(&[VK_RETURN, 0xA4]));
    assert!(!poll(&[]));
    assert!(!poll(&[0xA4]));
    assert!(poll(&[0xA4, VK_RETURN]));
    // Alt let go first: Enter is still the full-screen press.
    assert!(poll(&[VK_RETURN]));
    assert!(!poll(&[]));
    assert!(!poll(&[VK_RETURN]));
}

/// The performance panel's key, F9 (`beer_gpu::overlay::perf`): each
/// press shows or hides the panel. The title is not given the key.
fn perf_key(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const F9: u8 = 0x78;
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let held = keys.iter().any(|k| k.virtual_key == F9);
    if HELD.swap(held, Ordering::Relaxed) != held && held {
        beer_gpu::overlay::perf::toggle();
    }
    keys.retain(|k| k.virtual_key != F9);
    keys
}

/// Diagnostics: F6 captures the next frame with its targets
/// (`beer_gpu::capture::key`); F8, while the pass recorder is on
/// (`beer_gpu::passrec`), starts or stops its continuous recording. The
/// title is not given a key taken here.
#[cfg(feature = "diagnostics")]
fn record_keys(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const KEYS: [u8; 2] = [0x75, 0x77];
    static HELD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let taken = [true, beer_gpu::passrec::on()];
    for (i, key) in KEYS.into_iter().enumerate() {
        if !taken[i] {
            continue;
        }
        let held = keys.iter().any(|k| k.virtual_key == key);
        if HELD[i].swap(held, Ordering::Relaxed) != held && held {
            if i == 0 {
                beer_gpu::capture::key();
            } else {
                beer_gpu::passrec::key();
            }
        }
    }
    keys.retain(|k| !KEYS.iter().zip(taken).any(|(&key, taken)| taken && k.virtual_key == key));
    keys
}

/// Whether View and Menu held together on one pad toggle the settings menu
/// (on unless `BEER_F10_CHORD=0`, for a title or a remapper that binds the
/// two together).
fn f10_chord_on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let off = std::env::var("BEER_F10_CHORD")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("settings menu: View + Menu leave the menu alone (BEER_F10_CHORD=0)");
        }
        !off
    });
    *ON
}

/// View and Menu held together on one pad: F10, for a player with only a
/// pad in hand. Both on the same pad, so two players each holding one of
/// them open nothing.
fn menu_chord(pads: &[Option<PadState>; PADS], hid: &[PadState]) -> bool {
    pads.iter().flatten().chain(hid).any(|pad| pad.buttons & (VIEW | MENU) == (VIEW | MENU))
}

/// The settings menu's actions held on the host's pads (joined) and
/// keyboard, and F10 by the pad's chord ([`menu_chord`]) when `chord`.
fn menu_held(pad: &PadState, keys: &[KeyState], chord: bool) -> u32 {
    use crate::settings as menu;
    // Virtual keys: F10, F7, the arrows, Enter, Escape, Tab, Page Up, Page Down.
    const KEYS: [(u8, u32); 11] = [
        (0x79, menu::TOGGLE),
        (0x76, menu::FIRST_PERSON),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x09, menu::NEXT_PAGE),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
    ];
    const BUTTONS: [(u32, u32); 8] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (B, menu::BACK),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
    ];
    let mut held = KEYS
        .iter()
        .filter(|(vk, _)| keys.iter().any(|k| k.virtual_key == *vk))
        .fold(0, |all, (_, action)| all | action);
    held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
    if chord {
        held |= menu::TOGGLE;
    }
    // The left stick as a d-pad.
    for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
        if on {
            held |= action;
        }
    }
    held
}

#[test]
fn view_and_menu_together_toggle_the_settings_menu() {
    use crate::settings as menu;
    let pad = |buttons| PadState { buttons, ..PadState::default() };
    let held = |buttons| {
        let mut pads = [None; PADS];
        pads[0] = Some(pad(buttons));
        menu_held(&pad(buttons), &[], menu_chord(&pads, &[]))
    };
    assert_eq!(held(MENU | VIEW), menu::TOGGLE);
    assert_eq!(held(MENU | VIEW | A), menu::TOGGLE | menu::CONFIRM);
    for one in [MENU, VIEW, 0] {
        assert_eq!(held(one), 0);
    }
    // Turned off, the chord is two plain buttons the menu does not use.
    assert_eq!(menu_held(&pad(MENU | VIEW), &[], false), 0);
    let f10 = [KeyState { virtual_key: 0x79, ..KeyState::default() }];
    assert_eq!(menu_held(&pad(0), &f10, false), menu::TOGGLE);
}

#[test]
fn the_chord_needs_both_buttons_on_one_pad() {
    let one = |buttons| PadState { buttons, ..PadState::default() };
    let pad = |buttons| Some(one(buttons));
    let mut pads = [None; PADS];
    pads[0] = pad(VIEW);
    assert!(!menu_chord(&pads, &[one(MENU)]));
    pads[1] = pad(MENU);
    assert!(!menu_chord(&pads, &[]));
    assert!(menu_chord(&pads, &[one(VIEW | MENU | A)]));
    // Two PlayStation pads over HID, one button each: nothing.
    assert!(!menu_chord(&[None; PADS], &[one(VIEW), one(MENU)]));
    assert!(menu_chord(&[None; PADS], &[one(A), one(VIEW | MENU)]));
    pads[2] = pad(VIEW | MENU);
    assert!(menu_chord(&pads, &[]));
}

/// The settings menu's share of a poll (`crate::settings`). While the menu
/// takes the input the title gets a pad at rest and no keys.
fn menu_input(mut pad: PadState, mut keys: Vec<KeyState>, chord: bool) -> (PadState, Vec<KeyState>) {
    use crate::settings as menu;
    static HELD_OVER: Mutex<HeldOver> = Mutex::new(HeldOver { buttons: 0, keys: Vec::new() });
    let held = menu_held(&pad, &keys, chord);
    let anything = !keys.is_empty() || pad.pressed();
    let raw_vks: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
    let was_open = menu::is_open();
    let taken = menu::input_with_keys(held, anything, &raw_vks);
    keys.retain(|key| key.virtual_key != 0x76);
    lock(&HELD_OVER).pass(was_open || menu::is_open(), &mut pad, &mut keys);
    mnk::MENU_OPEN.store(taken, Ordering::Relaxed);
    mnk::update_pad_cursor(pad.pressed(), !raw_vks.is_empty());
    let holding = beer_gpu::pipeline::holding_input();
    beer_gpu::framewarp::set_menu_locked(taken || holding);
    if taken {
        (PadState::default(), Vec::new())
    } else {
        // Each stick's response, in gameplay only; before Frame Warp reads it.
        let pad = sticks::shaped(pad, crate::mouselook::pad_gameplay);
        if !holding {
            if beer_gpu::framewarp::active() {
                beer_gpu::framewarp::set_vehicle(!matches!(crate::vehicle::seat(), crate::vehicle::Seat::None));
            }
            beer_gpu::framewarp::record_stick(pad.right_x, pad.right_y);
        }
        (pad, keys)
    }
}

/// The buttons and keys held while the settings menu had the input: the
/// title gets none of them until each is let go, however long it is held
/// (the Esc that closed the menu must not also open the title's pause).
#[derive(Debug, Default)]
struct HeldOver {
    buttons: u32,
    keys: Vec<u8>,
}

impl HeldOver {
    /// One poll: `open` the menu had the input before or after it. While
    /// open, what is held is noted; after, what is still held of it is kept
    /// from `pad` and `keys`.
    fn pass(&mut self, open: bool, pad: &mut PadState, keys: &mut Vec<KeyState>) {
        if open {
            self.buttons = pad.buttons;
            self.keys = keys.iter().map(|k| k.virtual_key).collect();
            return;
        }
        self.buttons &= pad.buttons;
        self.keys.retain(|vk| keys.iter().any(|k| k.virtual_key == *vk));
        pad.buttons &= !self.buttons;
        keys.retain(|k| !self.keys.contains(&k.virtual_key));
    }
}

#[test]
fn a_key_held_over_the_menu_closing_waits_for_its_release() {
    let key = |vk| KeyState { virtual_key: vk, ..KeyState::default() };
    let pad = |buttons| PadState { buttons, ..PadState::default() };
    let mut over = HeldOver::default();
    // Esc and B close the menu.
    let (mut p, mut k) = (pad(B), vec![key(0x1B)]);
    over.pass(true, &mut p, &mut k);
    // Still held, long after: kept from the title; a new key passes.
    let (mut p, mut k) = (pad(B | A), vec![key(0x1B), key(b'W')]);
    over.pass(false, &mut p, &mut k);
    assert_eq!(p.buttons, A);
    assert_eq!(k, vec![key(b'W')]);
    // Let go, and pressed again: the title has them.
    let (mut p, mut k) = (pad(0), Vec::new());
    over.pass(false, &mut p, &mut k);
    let (mut p, mut k) = (pad(B), vec![key(0x1B)]);
    over.pass(false, &mut p, &mut k);
    assert_eq!(p.buttons, B);
    assert_eq!(k, vec![key(0x1B)]);
}

/// Auto gives any connected host pad priority, including a remapper's
/// virtual Xbox pad. Never read a PlayStation device already open in SDL
/// a second time through HID, even when both sources are requested.
fn use_native_hid(mode: playstation::Mode, pads: &[Option<PadState>; PADS], ps_slots: &[bool; PADS]) -> bool {
    !ps_slots.iter().any(|&ps| ps)
        && match mode {
            playstation::Mode::Off => false,
            playstation::Mode::Auto => pads.iter().all(Option::is_none),
            playstation::Mode::Both => true,
        }
}

#[test]
fn native_hid_respects_remappers_and_sdl_playstation_devices() {
    use playstation::Mode;
    let mut pads = [None; PADS];
    let mut ps_slots = [false; PADS];
    assert!(use_native_hid(Mode::Auto, &pads, &ps_slots));
    assert!(!use_native_hid(Mode::Off, &pads, &ps_slots));
    // Even an idle virtual controller in a nonzero slot owns input in Auto.
    pads[PADS - 1] = Some(PadState::default());
    assert!(!use_native_hid(Mode::Auto, &pads, &ps_slots));
    assert!(use_native_hid(Mode::Both, &pads, &ps_slots));
    ps_slots[PADS - 1] = true;
    assert!(!use_native_hid(Mode::Both, &pads, &ps_slots));
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..4].copy_from_slice(b"beer");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency, plus the trigger motors when the
            // DualSense hooks are on (their levels drive the trigger rumble
            // fallback).
            rumble_motors: if index == PAD {
                if playstation::hooks_enabled() { 0xF } else { 0x3 }
            } else {
                0
            },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    slots: [Slot; DEVICES],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
    /// Keyboard and mouse presses the title has not read yet.
    taps: taps::Taps,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// Sets motor speeds on the host; taken by the rumble thread alone.
    rumbler: Mutex<Rumbler>,
    /// The motor levels the title asked for last and the rumble thread has
    /// not set yet: [`RUMBLE_SET`], the low motor's level << 16, the high's.
    rumble: AtomicU64,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            rumbler: Mutex::new(source.rumbler()),
            rumble: AtomicU64::new(0),
            source: Mutex::new(source),
            state: Mutex::new(State {
                slots: Default::default(),
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
                taps: Default::default(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source);
        beer_gpu::on_every_report(stats::report);
        beer_gpu::queue::on_present(stats::presented);
        hub.poll();
        std::thread::spawn(move || {
            beer_tracy::thread_name("gameinput: poll");
            super::placement::title_thread();
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        std::thread::spawn(move || {
            beer_tracy::thread_name("gameinput: rumble");
            loop {
                std::thread::sleep(POLL);
                hub.rumble();
            }
        });
        hub
    }

    /// Sets on the host the newest motor levels the title asked for since
    /// the last time, on every host pad: they are all the one pad's.
    fn rumble(&self) {
        let mut wanted = self.rumble.swap(0, Ordering::Relaxed);
        if feedback::take_stop() {
            wanted = RUMBLE_SET;
        }
        if wanted & RUMBLE_SET != 0 {
            // Checked again here: a level stored just before a mute is not sent.
            let (low, high) = feedback::gate((wanted >> 16) as u16, wanted as u16);
            let mut rumbler = lock(&self.rumbler);
            for slot in 0..PADS {
                rumbler(slot, low, high);
            }
            drop(rumbler);
            // PlayStation pads read over HID: their readers send the speeds
            // with the next report (with the adaptive triggers and light bar).
            for &id in PS_IDS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                playstation::rumble(id, low, high);
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        stats::poll_begins();
        let (pads, ps_slots, keys) = {
            let asked = Instant::now();
            let mut source = lock(&self.source);
            let wait = asked.elapsed();
            let pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let ps_slots: [bool; PADS] = std::array::from_fn(|slot| source.pad_is_playstation(slot));
            let typed = Instant::now();
            let keys = source.keys();
            stats::poll_host(wait, typed.elapsed());
            (pads, ps_slots, keys)
        };
        let native_hid = use_native_hid(playstation::mode(), &pads, &ps_slots);
        let hid_ps_pads: Vec<PadState> = if native_hid {
            let mut pads = Vec::new();
            playstation::pads_into(&mut pads);
            *PS_IDS.lock().unwrap_or_else(|e| e.into_inner()) = pads.iter().map(|&(id, _)| id).collect();
            pads.into_iter().map(|(_, pad)| pad).collect()
        } else {
            // A remapper may appear during rumble. The HID reader keeps
            // sending the last speeds until told to stop.
            for id in PS_IDS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                playstation::rumble(id, 0, 0);
            }
            Vec::new()
        };
        // An Xbox (or remapper's) pad is the one played: the title's
        // PlayStation feedback has no pad to go to.
        let other_pad = pads.iter().zip(ps_slots.iter()).any(|(p, &is_ps)| !is_ps && p.is_some());
        let ps_pad = pads.iter().zip(ps_slots.iter()).any(|(p, &is_ps)| is_ps && p.is_some());
        playstation::set_host_pad_wins(!native_hid && other_pad && !ps_pad);
        let any_ps_pressed = pads
            .iter()
            .zip(ps_slots.iter())
            .any(|(p, &is_ps)| is_ps && p.is_some_and(|s| s.pressed()))
            || hid_ps_pads.iter().any(PadState::pressed);
        let any_xbox_pressed = pads
            .iter()
            .zip(ps_slots.iter())
            .any(|(p, &is_ps)| !is_ps && p.is_some_and(|s| s.pressed()));
        if any_ps_pressed {
            note_input(LastInput::PlayStationPad);
            menumouse::on_pad_activity();
            HOST_PAD_USED.store(true, Ordering::Relaxed);
        } else if any_xbox_pressed {
            note_input(LastInput::Pad);
        }
        stats::host_pads(&pads, now());
        #[cfg(feature = "diagnostics")]
        let keys = record_keys(keys);
        let host_pad = hid_ps_pads.iter().fold(merged(&pads), join);
        let chord = f10_chord_on() && menu_chord(&pads, &hid_ps_pads);
        let (pad, keys) = menu_input(host_pad, alt_enter(perf_key(keys)), chord);
        let events = self.state().poll(&self.devices, pad, keys);
        stats::polled();
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    /// A poll's state for the two devices: `pad` the host's pads joined,
    /// `keys` the keyboard's.
    fn poll(&mut self, devices: &[Device; DEVICES], pad: PadState, keys: Vec<KeyState>) -> Vec<Event> {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        // One hold decision covers the whole poll. Keep sampling the mouse to
        // track releases, but a menu click must not start the world while
        // the layer compiles pipelines, even on the last poll of the hold.
        let holding = beer_gpu::pipeline::holding_input();
        let (pad, keys) = if holding { (PadState::default(), Vec::new()) } else { (pad, keys) };
        // The keyboard's and mouse's presses on the pad: from bindings.ini
        // when it is on (`mnk`), with a host pad or without; else the fixed
        // table's keys until a host pad has pressed something (with a pad
        // in the user's hands the keyboard is a keyboard).
        crate::native_actions::note_held_keys(keys.iter().map(|k| k.virtual_key));
        let (typed, retain_taps) = match mnk::sample(&keys, &mut self.taps) {
            _ if holding => (PadState::default(), false),
            Some(sample) => (sample.pad, sample.retain_taps),
            None if HOST_PAD_USED.load(Ordering::Relaxed) => (PadState::default(), false),
            None => (fallback(&keys), false),
        };
        if !pad.pressed() && (!keys.is_empty() || typed.pressed()) {
            note_input(LastInput::KeyboardMouse);
        }
        // A press released before the title read the pad still reaches it.
        let typed = self.taps.poll(typed, retain_taps, now);
        self.update(devices, PAD, Some(Value::Pad(with_keys(pad, &typed))), now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        events
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if matches!(value, Value::Pad(_)) {
                stats::changed(index, slot.sequence, now);
            }
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::debug!(device = index, connected = !was, "input device: connection changed");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

/// The host's input: pads from SDL when it starts, else from XInput; the
/// keyboard either way.
fn host() -> Box<dyn Source> {
    match sdl::start() {
        Ok(sdl) => sdl,
        Err(why) => {
            tracing::warn!("host pads: from XInput, which sees no DualShock 4 or DualSense: {why}");
            Box::new(host::Host::default())
        }
    }
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(script::wrap(host())));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::debug!("GameInputCreate: called");
    beer_gpu::on_window_input(mnk::window_message);
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input: QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    stats::timestamp();
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Current, hub.index(device));
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "input: current reading"
    );
    counted(&state, hub.index(device), found, true);
    let seen = found.and_then(|reading| match reading.value {
        Value::Pad(pad) => Some(pad),
        Value::Keys(_) => None,
    });
    let result = hand(out, found);
    // Only a pad reading the title got counts as a press it has read.
    if result == S_OK
        && let Some(pad) = seen
    {
        state.taps.read(pad);
    }
    result
}

/// Counts what a reading call on `device` answers (`stats`).
fn counted(state: &State, device: Option<usize>, found: Option<&Ref>, current: bool) {
    match found {
        Some(r) if matches!(r.value, Value::Pad(_)) => {
            // SAFETY: our readings name one of the hub's devices.
            let index = unsafe { (*r.device).index };
            let newest = state.slots[index].sequence;
            stats::pad_reading(index, r.sequence, r.timestamp, newest, current);
        }
        Some(_) => {}
        None => stats::failed(device, false),
    }
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let call = if forward {
        stats::Call::Next
    } else {
        stats::Call::Previous
    };
    stats::call(call, hub.index(reference.device));
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        stats::failed(Some(index), true);
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    counted(&state, Some(index), found, false);
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Temporal, hub.index(device));
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    let found = history.iter().rev().find(|r| r.timestamp <= time);
    counted(&state, Some(index), found, false);
    hand(out, found)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input: reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::debug!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input: device callback registered"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input: dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("input: aggregate device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// shortcut: trigger motors are dropped. XInput has none; SDL drives them
// (`SDL_RumbleGamepadTriggers`) on pads that have them, and is not asked to.
// The title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.index != PAD {
        return;
    }
    let [low, high, left_trigger, right_trigger] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    if playstation::enabled() {
        playstation::set_levels(left_trigger, right_trigger);
    }
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    // The call returns at once, as the API's does: the levels are left for
    // the rumble thread, which sets the newest on the host. The title calls
    // this from its input update; the host's call can block, and under the
    // source's lock it held up the readings as well.
    let asked = Instant::now();
    let wanted = RUMBLE_SET | u64::from(speed(low)) << 16 | u64::from(speed(high));
    device.hub().rumble.store(wanted, Ordering::Relaxed);
    stats::rumble(asked.elapsed());
}

const RUMBLE_SET: u64 = 1 << 32;

/// The connection ids of the PlayStation pads read over HID at the last poll
/// (their rumble goes to them by id).
static PS_IDS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device: method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow (up to 67 ms),
    /// so a thread of its own does it, this often
    /// ([`empty_slots`]); the poll thread asks only about slots with a pad.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);
    /// Per host slot: a pad was there when it was last asked about.
    static CONNECTED: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];
    /// A trigger pressed past this counts as down in the edge lines.
    const TRIGGER_DOWN: u8 = 128;

    /// Asks XInput about every slot that had no pad when last asked.
    fn empty_slots() {
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.load(Ordering::Relaxed) {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let found = unsafe { XInputGetState(slot as u32, &mut state) } == 0;
            stats::get_state(asked.elapsed(), false);
            connected.store(found, Ordering::Relaxed);
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// Our button bits as XInput's.
    pub(super) fn xinput_buttons(buttons: u32) -> u16 {
        BUTTONS.iter().filter(|(_, bit)| buttons & bit != 0).fold(0, |all, (host, _)| all | host)
    }

    #[derive(Default)]
    pub(super) struct Host {
        packets: Packets,
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            // The slots are asked about once here, so that the first poll
            // sees the pads there are, then by a thread of their own.
            static EMPTY: std::sync::Once = std::sync::Once::new();
            EMPTY.call_once(|| {
                empty_slots();
                std::thread::spawn(|| {
                    beer_tracy::thread_name("gameinput: empty slots");
                    loop {
                        std::thread::sleep(EMPTY_SLOT_RECHECK);
                        empty_slots();
                    }
                });
            });
            if !CONNECTED[slot].load(Ordering::Relaxed) {
                return None;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let failed = unsafe { XInputGetState(slot as u32, &mut state) } != 0;
            stats::get_state(asked.elapsed(), !failed);
            if failed {
                CONNECTED[slot].store(false, Ordering::Relaxed);
                self.packets.gone(slot);
                return None;
            }
            let down = u32::from(state.Gamepad.wButtons)
                | (u32::from(state.Gamepad.bLeftTrigger >= TRIGGER_DOWN) << 16)
                | (u32::from(state.Gamepad.bRightTrigger >= TRIGGER_DOWN) << 17);
            let pad = convert(&state.Gamepad);
            self.packets.read(slot, state.dwPacketNumber, down, &pad);
            Some(pad)
        }

        fn keys(&mut self) -> Vec<KeyState> {
            keys()
        }

        fn rumbler(&self) -> Rumbler {
            Box::new(|slot, low, high| {
                // Every slot is asked to rumble; XInput is slow on an empty one.
                if !CONNECTED[slot].load(Ordering::Relaxed) {
                    return;
                }
                let speeds = XINPUT_VIBRATION {
                    wLeftMotorSpeed: low,
                    wRightMotorSpeed: high,
                };
                let asked = Instant::now();
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &speeds) };
                stats::set_state(asked.elapsed());
            })
        }
    }

    /// Keys held down while our process has focus, none without it.
    pub(super) fn keys() -> Vec<KeyState> {
        if !focused() {
            return Vec::new();
        }
        // Left/right modifier keys only, as devices report them; no mouse buttons (below 0x08).
        let held = (0x08..=0xFE_u8)
            .filter(|&vk| keyboard_key(vk))
            // SAFETY: plain queries.
            .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0);
        key_states(held)
    }

    /// Whether the keyboard has virtual key `vk`: not Shift, Ctrl or Alt
    /// without a side (their left and right keys are read), and not a
    /// controller's. Windows also gives a controller's buttons, triggers and
    /// sticks as virtual keys (0x88-0x8F navigation, 0xC3-0xDA gamepad); the
    /// pads are read on their own, and such a key can stay held with the
    /// controller at rest (the left trigger's, 0xC9, was seen so), which kept
    /// the title's input away after F10 until the focus left.
    pub(super) fn keyboard_key(vk: u8) -> bool {
        !matches!(vk, 0x10..=0x12 | 0x88..=0x8F | 0xC3..=0xDA)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_controller_s_virtual_keys_are_not_the_keyboard_s() {
            // The gamepad's (A 0xC3 to the right stick's left 0xDA), the left
            // trigger's among them, and the navigation keys 0x88-0x8F.
            for vk in (0xC3..=0xDA).chain(0x88..=0x8F) {
                assert!(!keyboard_key(vk), "{vk:#04x}");
            }
            for vk in [0x10, 0x11, 0x12] {
                assert!(!keyboard_key(vk));
            }
            // Keys around them stay: Backspace, W, F10, the sided modifiers,
            // the OEM keys either side of the gamepad's.
            for vk in [0x08, b'W', 0x79, 0x87, 0x90, 0xA0, 0xA5, 0xC0, 0xC1, 0xC2, 0xDB, 0xDE, 0xFE] {
                assert!(keyboard_key(vk), "{vk:#04x}");
            }
        }

        #[test]
        fn key_states_preserve_order_and_virtual_keys() {
            let keys = key_states([b'A', b'B', b'Z'].into_iter());

            assert_eq!(
                keys.iter().map(|key| key.virtual_key).collect::<Vec<_>>(),
                [b'A', b'B', b'Z']
            );
            assert!(keys.iter().all(|key| key.code_point == 0 && !key.dead_key));
        }
    }

    fn key_states(held: impl Iterator<Item = u8>) -> Vec<KeyState> {
        held.map(|vk| KeyState {
            // SAFETY: plain query.
            scan_code: super::extended_scan_code(
                vk,
                unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
            ),
            virtual_key: vk,
            // shortcut: no characters (code point 0);
            // the title reads scan codes and virtual keys only.
            ..Default::default()
        })
        .collect()
    }

    /// The foreground window is one of ours (the title's or our fallback).
    fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

}

/// Applies the `0xE000` extended-key scan-code prefix for navigation, arrow,
/// numpad-divide, Windows/Apps, and right-side modifier keys.
pub(super) fn extended_scan_code(vk: u8, raw_scan: u32) -> u32 {
    let extended = matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B..=0x5D | 0x6F | 0xA3 | 0xA5
    );
    if extended {
        raw_scan | 0xE000
    } else {
        raw_scan
    }
}

#[cfg(test)]
mod extended_scan_tests {
    use super::extended_scan_code;

    #[test]
    fn extended_scan_code_flags_arrows_and_nav_keys() {
        for &(vk, raw) in &[
            (0x21u8, 0x49u32),
            (0x22, 0x51),
            (0x23, 0x4F),
            (0x24, 0x47),
            (0x25, 0x4B),
            (0x26, 0x48),
            (0x27, 0x4D),
            (0x28, 0x50),
            (0x2D, 0x52),
            (0x2E, 0x53),
            (0x5B, 0x5B),
            (0x5C, 0x5C),
            (0x5D, 0x5D),
            (0x6F, 0x35),
            (0xA3, 0x1D),
            (0xA5, 0x38),
        ] {
            assert_eq!(extended_scan_code(vk, raw), raw | 0xE000, "vk {vk:#x}");
        }
        for &(vk, raw) in &[
            (b'W', 0x11u32),
            (0x20, 0x39),
            (0x60, 0x52),
            (0x64, 0x4B),
            (0x68, 0x48),
            (0xA0, 0x2A),
            (0xA2, 0x1D),
            (0xA4, 0x38),
        ] {
            assert_eq!(extended_scan_code(vk, raw), raw, "vk {vk:#x}");
        }
    }
}
