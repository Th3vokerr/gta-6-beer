//! Surgical bridge to the game's own control system, for retail `b99f876b` (build `1.0.2.1`).
//!
//! Keeps our proven pad-emulation layer (`gameinput::mnk`), 1:1 `look_pull` mouse
//! aiming (`mouselook`), upstream map/menu mouse, `VehicleAutoCenter`, and full
//! Xbox/PS5 controller coexistence completely intact, while hooking the game's
//! per-frame input update (`0x142232ff0`) for two targeted purposes:
//!
//! 1. **Instant (0 ms) read-only active-context minigame detection:** inspects
//!    active mappings (`+0x41 == 1`) under Right Stick sources (`0x3012`/`0x3013`)
//!    for lockpick/hotwire/fishing/rotate right-stick controls, replacing the
//!    250 ms idle heuristic with immediate frame-0 activation.
//! 2. **PC-only & conflict-free native actions** (when `NativeActions = 1`):
//!    subscribes the control system (`0x41c9310(0)`) to the KBM device
//!    (`0x9ab1bc0`) and wires only the surgical PC actions console pad emulation
//!    cannot express cleanly:
//!    - `WheelDown` / `WheelUp` on foot -> `INPUT_NEXT_WEAPON` / `INPUT_PREV_WEAPON`
//!      (PC-only created mappings via `0x1405630`, anchored to `INPUT_JUMP`)
//!    - `WheelDown` / `WheelUp` in Weapon Wheel -> `INPUT_HUD_QUICK_SELECT_NEXT/PREV_ITEM`
//!    - `WheelUp` / `WheelDown` through a scope (`WheelZoom = 1`) ->
//!      `INPUT_SNIPER_ZOOM_IN_ONLY` / `INPUT_SNIPER_ZOOM_OUT_ONLY`; the weapon
//!      is not switched meanwhile
//!    - `WheelUp` / `WheelDown` in a scripted camera view (`WheelZoom = 1`; the
//!      binoculars) -> `INPUT_SCRIPT_PAD_UP` / `INPUT_SCRIPT_PAD_DOWN`, the D-pad
//!      zoom the view shows
//!    - `Headlights` (`H`) -> `INPUT_VEH_HEADLIGHT_NEXT` (tap without ducking)
//!    - `QuickThrow` (`G`) -> `INPUT_QUICK_THROW_AIM`, `INPUT_DETONATE`, `INPUT_SCOPED_DETONATE`
//!    - `SwitchShoulder` (`X`) -> `INPUT_SWITCH_SHOULDER`
//!    - `Dive` (`Ctrl`) -> `INPUT_DIVE`
//!    - `VehicleAim` (`Mouse2`) -> `INPUT_VEH_CAR_AIM`, `INPUT_VEH_BOAT_AIM`
//!
//! Every mapping patch clones its own source set (and per-entry `states` array for
//! `CLASS_PLAIN`) via the game's allocator (`0x4d9c140`) without mutating shared
//! sets, without allocating unused `results` buffers, and without per-frame
//! `ReadProcessMemory` syscalls.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use beer_loader::callhook::{self, Regs};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::modules::gameinput::menumouse::UiMode;
use crate::modules::gameinput::mnk;
use crate::vehicle::Seat;

/// The build these RVAs belong to (preferred base `0x140000000`).
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

// ---------------------------------------------------------------------------
// Verified RVAs and function prologues for build 1.0.2.1
// ---------------------------------------------------------------------------

const INPUT_UPDATE: usize = 0x0223_2ff0;
const INPUT_UPDATE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48];

const SUBSCRIBE: usize = 0x041c_9310;
const SUBSCRIBE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80];

const LOCK_FN: usize = 0x0000_4b40;
const LOCK_FN_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];

const UNLOCK_FN: usize = 0x04d9_dab0;
const UNLOCK_FN_PROLOGUE: [u8; 6] = [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10];

const GAME_ALLOC: usize = 0x04d9_c140;
const GAME_ALLOC_PROLOGUE: [u8; 6] = [0x48, 0x89, 0xc8, 0x48, 0x89, 0xd1];

const MAP_FIND_INSERT: usize = 0x0509_1ff0;
const MAP_FIND_INSERT_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];

const LIST_APPEND: usize = 0x001d_69d0;
const LIST_APPEND_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];

const MAPPING_CTOR: usize = 0x0140_5630;
const MAPPING_CTOR_PROLOGUE: [u8; 6] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48];

const MAPPING_SET_ACTIVE: usize = 0x001d_6990;
const MAPPING_SET_ACTIVE_PROLOGUE: [u8; 6] = [0x88, 0x51, 0x41, 0x8b, 0x41, 0x1c];

const KBM_SET_SOURCE: usize = 0x00a7_5a50;
const KBM_SET_SOURCE_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x70];

/// Control system globals (RVAs from image base).
const SYSTEM_LOCK: usize = 0x0ab7_7b98;
const CONTROLS_COUNT: usize = 0x0ab7_7bd4;
const CONTROL_SIZE: usize = 0x160;
/// Offset of the per-frame control state flags byte inside each `0x160`-byte control entry.
/// Bit 1 (`0x02`) is set by `0x1401d66b0` (`or byte [rcx+0x158], 2`) when enabled and cleared
/// by `0x1401d6790` (`and byte [rcx+0x158], 0xfd`) when disabled (e.g. `DISABLE_CONTROL_ACTION`).
const CONTROL_FLAGS_OFFSET: u64 = 0x158;
const CONTROL_ENABLED_BIT: u8 = 0x02;
const SOURCES_CAP: usize = 0x0ab7_7e80;
const SUB_SLOTS: usize = 0x0ab7_a0c0;
const KBM_DEVICE: usize = 0x09ab_1bc0;

/// Mapping class vtable RVAs.
const CLASS_PLAIN: u64 = 0x065b_4c80;
const CLASS_STEPS: u64 = 0x065b_4e00;
const CLASS_THRESHOLD: u64 = 0x065b_4f20;

/// Sentinel for "no second source" in a 12-byte mapping source entry.
const NO_SOURCE: u32 = 0xf000;

/// Pad stick sources (`0x3010..=0x3013`).
const LEFT_X: u32 = 0x3010;
const LEFT_Y: u32 = 0x3011;
const RIGHT_X: u32 = 0x3012;
const RIGHT_Y: u32 = 0x3013;
/// Pad trigger sources.
const LEFT_TRIGGER: u32 = 0x3009;
const RIGHT_TRIGGER: u32 = 0x300c;
/// A scripted minigame that reads both triggers as pressure (the gym's
/// lifts, the safe drill) maps these two controls to LT and RT.
const HASH_SCRIPT_LT: u32 = joaat("INPUT_SCRIPT_LT");
const HASH_SCRIPT_RT: u32 = joaat("INPUT_SCRIPT_RT");
/// Controls only the safe drill enables next to that pair: with one of
/// them active the pair is a drill that wants smooth pressure, without
/// them it is a workout that wants plain clicks.
const DRILL_SIGNATURE: [u32; 3] = [0x296A_FCEA, 0xB291_5FE0, 0x597C_337F];

/// Button copy sources (`0x1020..=0x102c`) and analog combo sources (`0x2200..=0x220c`).
/// Never overlaps `0x1040`/`0x1041` (cursor buttons).
const BUTTON_SRC_BASE: u32 = 0x1020;
const COMBO_SRC_BASE: u32 = 0x2200;

/// How often (in input-update frames, ~60 Hz) to scan for newly created context mappings.
const SCAN_CADENCE: u64 = 30;

// ---------------------------------------------------------------------------
// Control hashes (`joaat` of lowercase `INPUT_*` names)
// ---------------------------------------------------------------------------

const HASH_NEXT_WEAPON: u32 = 0xfd0f_0c2c;
const HASH_PREV_WEAPON: u32 = 0xcc10_75a7;
const HASH_JUMP: u32 = 0xd9d0_e1c0;
const HASH_HUD_QUICK_SELECT_NEXT_ITEM: u32 = 0x1dfc_62af;
const HASH_HUD_QUICK_SELECT_PREV_ITEM: u32 = 0x038a_c8cf;
const HASH_VEH_HEADLIGHT_NEXT: u32 = 0xde54_e22b;
const HASH_QUICK_THROW_AIM: u32 = 0x2bec_bdec;
const HASH_DETONATE: u32 = 0x7384_6677;
const HASH_SCOPED_DETONATE: u32 = 0xf2b5_002a;
const HASH_SWITCH_SHOULDER: u32 = 0x827e_9ee8;
const HASH_DIVE: u32 = 0x0605_2d11;
const HASH_VEH_CAR_AIM: u32 = 0x6777_b840;
const HASH_VEH_BOAT_AIM: u32 = 0x92f5_f01e;
const HASH_SNIPER_ZOOM: u32 = joaat("INPUT_SNIPER_ZOOM");
const HASH_SNIPER_ZOOM_IN_ONLY: u32 = joaat("INPUT_SNIPER_ZOOM_IN_ONLY");
const HASH_SNIPER_ZOOM_OUT_ONLY: u32 = joaat("INPUT_SNIPER_ZOOM_OUT_ONLY");
/// The scope's zoom controls: one of them mapped, active and enabled means
/// the player looks through a scope.
const SCOPE_ZOOM_HASHES: [u32; 3] = [HASH_SNIPER_ZOOM, HASH_SNIPER_ZOOM_IN_ONLY, HASH_SNIPER_ZOOM_OUT_ONLY];
const HASH_SCRIPT_PAD_UP: u32 = joaat("INPUT_SCRIPT_PAD_UP");
const HASH_SCRIPT_PAD_DOWN: u32 = joaat("INPUT_SCRIPT_PAD_DOWN");
/// A scripted camera view (the binoculars): the script's right stick looks
/// and its D-pad up and down zoom. Both kinds live means the wheel zooms there.
const VIEW_LOOK_HASHES: [u32; 2] = [joaat("INPUT_SCRIPT_RIGHT_AXIS_X"), joaat("INPUT_SCRIPT_RIGHT_AXIS_Y")];

// The radio station list also suppresses normal camera look.
const RADIO_STICK_HASH: u32 = 0x69cf_4b1f;

// The game's controller layout, read only while following it is on
// (`mnk::pad_layout_enabled`). Offsets into the 0x3000..0x300f pad
// sources: each action's source on the default (Classic) layout. The keys
// follow the game's current assignment; unknown, disabled or chord-only
// actions are left alone.
const FOOT: &[(u32, u8)] = &[
    (joaat("INPUT_SPRINT"), 6),       // A
    (joaat("INPUT_RELOAD"), 5),       // B
    (joaat("INPUT_JUMP"), 7),         // X
    (joaat("INPUT_DUCK"), 10),        // L3
    (joaat("INPUT_COVER"), 11),       // RB
    (joaat("INPUT_AIM"), 9),          // LT
    (joaat("INPUT_ATTACK"), 12),      // RT
    (joaat("INPUT_ENTER"), 4),        // Y
    (joaat("INPUT_LOOK_BEHIND"), 13), // R3
];
const DRIVING: &[(u32, u8)] = &[
    (joaat("INPUT_VEH_HORN"), 10),
    (joaat("INPUT_VEH_HANDBRAKE"), 6),
    (joaat("INPUT_VEH_EXIT"), 4),
    (joaat("INPUT_VEH_ACCELERATE"), 12),
    (joaat("INPUT_VEH_BRAKE"), 9),
    (joaat("INPUT_VEH_ATTACK"), 11),
];
const CAR: &[(u32, u8)] = &[
    (joaat("INPUT_VEH_CAR_ACCELERATE"), 12),
    (joaat("INPUT_VEH_CAR_BRAKE"), 9),
    (joaat("INPUT_VEH_CAR_ATTACK"), 11),
];
const BOAT: &[(u32, u8)] = &[
    (joaat("INPUT_VEH_BOAT_ACCELERATE"), 12),
    (joaat("INPUT_VEH_BOAT_BRAKE"), 9),
    (joaat("INPUT_VEH_BOAT_ATTACK"), 11),
];

/// An action whose pad source the layout scan reads: its default source,
/// and whether it is the car's or boat's own control (which wins over the
/// shared driving one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutTarget {
    source: u8,
    specific: bool,
}

fn layout_target(seat: Option<Seat>, hash: u32) -> Option<LayoutTarget> {
    let (common, specific) = match seat? {
        Seat::None => (FOOT, &[][..]),
        Seat::Driver => (DRIVING, CAR),
        Seat::BoatDriver => (DRIVING, BOAT),
        _ => return None,
    };
    let find = |table: &[(u32, u8)], specific| {
        table.iter().find(|&&(h, _)| h == hash).map(|&(_, source)| LayoutTarget { source, specific })
    };
    find(specific, true).or_else(|| find(common, false))
}

/// Minigame right-stick actions that require a steady positional 360-degree stick
/// (dual-stick and single-stick lockpicking, car slimjim/hotwire, safe cracking,
/// fishing reel, rotate-right-stick minigames).
const MINIGAME_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOCKPICK_RIGHT_LR"),
    joaat("INPUT_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_LOCKPICK_LR"),
    joaat("INPUT_LOCKPICK_UD"),
    joaat("INPUT_LOCKPICK_X"),
    joaat("INPUT_LOCKPICK_Y"),
    joaat("INPUT_LOCKPICK_AXIS_X"),
    joaat("INPUT_LOCKPICK_AXIS_Y"),
    joaat("INPUT_LOCKPICK_ROTATE_X"),
    joaat("INPUT_LOCKPICK_ROTATE_Y"),
    joaat("INPUT_SLIMJIM_LR"),
    joaat("INPUT_SLIMJIM_UD"),
    joaat("INPUT_SLIMJIM_RIGHT_LR"),
    joaat("INPUT_SLIMJIM_RIGHT_UD"),
    joaat("INPUT_SLIMJIM_X"),
    joaat("INPUT_SLIMJIM_Y"),
    joaat("INPUT_VEH_LOCKPICK_LR"),
    joaat("INPUT_VEH_LOCKPICK_UD"),
    joaat("INPUT_VEH_LOCKPICK_RIGHT_LR"),
    joaat("INPUT_VEH_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_VEH_SLIMJIM_LR"),
    joaat("INPUT_VEH_SLIMJIM_UD"),
    joaat("INPUT_VEH_HOTWIRE_LR"),
    joaat("INPUT_VEH_HOTWIRE_UD"),
    joaat("INPUT_VEH_HOTWIRE_RIGHT_LR"),
    joaat("INPUT_VEH_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_VEHICLE_LOCKPICK_LR"),
    joaat("INPUT_VEHICLE_LOCKPICK_UD"),
    joaat("INPUT_CARJACK_LR"),
    joaat("INPUT_CARJACK_UD"),
    joaat("INPUT_HIJACK_LR"),
    joaat("INPUT_HIJACK_UD"),
    joaat("INPUT_DOOR_LOCKPICK_LR"),
    joaat("INPUT_DOOR_LOCKPICK_UD"),
    joaat("INPUT_HOTWIRE_RIGHT_LR"),
    joaat("INPUT_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_HOTWIRE_LR"),
    joaat("INPUT_HOTWIRE_UD"),
    joaat("INPUT_SAFE_CRACK_LR"),
    joaat("INPUT_SAFE_CRACK_UD"),
    joaat("INPUT_SAFE_DIAL_LR"),
    joaat("INPUT_SAFE_DIAL_UD"),
    joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X"),
    joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_X"),
    joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_AXIS_X"),
    joaat("INPUT_MINIGAME_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_RIGHT_LR"),
    joaat("INPUT_MINIGAME_RIGHT_UD"),
    joaat("INPUT_MINIGAME_RIGHT_STICK_X"),
    joaat("INPUT_MINIGAME_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_X"),
    joaat("INPUT_MINIGAME_RIGHT_Y"),
    joaat("INPUT_MINIGAME_STICK_LR"),
    joaat("INPUT_MINIGAME_STICK_UD"),
    // The van's slim jim break-in (names unknown): it disables `INPUT_LOOK_LR` / `INPUT_LOOK_UD`
    // but leaves `INPUT_LOOK_*_ONLY` enabled, so the camera-look fallback below misses it.
    0x8ca2_e22a,
    0xbba2_a415,
];

/// Normal world camera-look right-stick actions. When NONE of these are enabled
/// (`mapping + 0x41 == 1` AND `[control + 0x158] & 2 != 0`) while another right-stick
/// control IS enabled, the game has suppressed camera look (e.g. via `DISABLE_CONTROL_ACTION`
/// in clone-car-key / slimjim / single-stick minigames) and handed the right stick to a
/// minigame, so mouse routes automatically to the positional 360° right stick without holding Alt.
/// Frontend menus and the weapon wheel are already gated separately in `mnk.rs`.
const CAMERA_LOOK_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOOK_LR"),
    joaat("INPUT_LOOK_UD"),
    joaat("INPUT_LOOK_UP_ONLY"),
    joaat("INPUT_LOOK_DOWN_ONLY"),
    joaat("INPUT_LOOK_LEFT_ONLY"),
    joaat("INPUT_LOOK_RIGHT_ONLY"),
    joaat("INPUT_VEH_LOOK_LR"),
    joaat("INPUT_VEH_LOOK_UD"),
    joaat("INPUT_VEH_GUN_LR"),
    joaat("INPUT_VEH_GUN_UD"),
    joaat("INPUT_VEH_TURRET_LR"),
    joaat("INPUT_VEH_TURRET_UD"),
    joaat("INPUT_VEH_SUB_TURN_LR"),
    joaat("INPUT_VEH_SUB_PITCH_UD"),
    joaat("INPUT_AIM_LOOK_LR"),
    joaat("INPUT_AIM_LOOK_UD"),
];

/// Logical action slots.
const SLOT_WHEEL_NEXT_FOOT: usize = 0;
const SLOT_WHEEL_PREV_FOOT: usize = 1;
const SLOT_WHEEL_NEXT_HUD: usize = 2;
const SLOT_WHEEL_PREV_HUD: usize = 3;
const SLOT_HEADLIGHTS: usize = 4;
const SLOT_QUICK_THROW: usize = 5;
const SLOT_SWITCH_SHOULDER: usize = 6;
const SLOT_DIVE: usize = 7;
const SLOT_VEHICLE_AIM: usize = 8;
const SLOT_ZOOM_IN: usize = 9;
const SLOT_ZOOM_OUT: usize = 10;
const SLOT_VIEW_ZOOM_IN: usize = 11;
const SLOT_VIEW_ZOOM_OUT: usize = 12;
const SLOT_COUNT: usize = 13;

/// Existing-mapping actions to patch: `(control_hash, slot, label)`.
const PATCH_TARGETS: [(u32, usize, &str); 13] = [
    (HASH_HUD_QUICK_SELECT_NEXT_ITEM, SLOT_WHEEL_NEXT_HUD, "INPUT_HUD_QUICK_SELECT_NEXT_ITEM"),
    (HASH_HUD_QUICK_SELECT_PREV_ITEM, SLOT_WHEEL_PREV_HUD, "INPUT_HUD_QUICK_SELECT_PREV_ITEM"),
    (HASH_VEH_HEADLIGHT_NEXT, SLOT_HEADLIGHTS, "INPUT_VEH_HEADLIGHT_NEXT"),
    (HASH_QUICK_THROW_AIM, SLOT_QUICK_THROW, "INPUT_QUICK_THROW_AIM"),
    (HASH_DETONATE, SLOT_QUICK_THROW, "INPUT_DETONATE"),
    (HASH_SCOPED_DETONATE, SLOT_QUICK_THROW, "INPUT_SCOPED_DETONATE"),
    (HASH_SWITCH_SHOULDER, SLOT_SWITCH_SHOULDER, "INPUT_SWITCH_SHOULDER"),
    (HASH_DIVE, SLOT_DIVE, "INPUT_DIVE"),
    (HASH_VEH_CAR_AIM, SLOT_VEHICLE_AIM, "INPUT_VEH_CAR_AIM"),
    (HASH_SNIPER_ZOOM_IN_ONLY, SLOT_ZOOM_IN, "INPUT_SNIPER_ZOOM_IN_ONLY"),
    (HASH_SNIPER_ZOOM_OUT_ONLY, SLOT_ZOOM_OUT, "INPUT_SNIPER_ZOOM_OUT_ONLY"),
    (HASH_SCRIPT_PAD_UP, SLOT_VIEW_ZOOM_IN, "INPUT_SCRIPT_PAD_UP"),
    (HASH_SCRIPT_PAD_DOWN, SLOT_VIEW_ZOOM_OUT, "INPUT_SCRIPT_PAD_DOWN"),
];

/// Whether the last input update found the player looking through a scope
/// ([`scope_active`]), read by [`feed_slots`] after the lock is let go.
static SCOPED: AtomicBool = AtomicBool::new(false);
/// Whether the last input update found a scripted camera view ([`view_active`]).
static VIEWING: AtomicBool = AtomicBool::new(false);

/// Boat aim shares `SLOT_VEHICLE_AIM` with car aim.
const EXTRA_VEHICLE_AIM_HASH: u32 = HASH_VEH_BOAT_AIM;

/// PC-only controls with no console mapping: created via `MAPPING_CTOR` and kept
/// active alongside `INPUT_JUMP`.
const CREATED_TARGETS: [(u32, usize, &str); 2] = [
    (HASH_NEXT_WEAPON, SLOT_WHEEL_NEXT_FOOT, "INPUT_NEXT_WEAPON"),
    (HASH_PREV_WEAPON, SLOT_WHEEL_PREV_FOOT, "INPUT_PREV_WEAPON"),
];

/// Jenkins one-at-a-time hash (ASCII-lowercased).
pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let mut b = bytes[i];
        if b >= b'A' && b <= b'Z' {
            b += 32;
        }
        h = h.wrapping_add(b as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

const fn button_src(slot: usize) -> u32 {
    BUTTON_SRC_BASE + slot as u32
}

const fn combo_src(slot: usize) -> u32 {
    COMBO_SRC_BASE + slot as u32
}

fn is_stick(src: u32) -> bool {
    matches!(src, LEFT_X | LEFT_Y | RIGHT_X | RIGHT_Y)
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn slot_for_hash(hash: u32) -> Option<usize> {
    if hash == EXTRA_VEHICLE_AIM_HASH {
        return Some(SLOT_VEHICLE_AIM);
    }
    PATCH_TARGETS
        .iter()
        .find(|&&(h, _, _)| h == hash)
        .map(|&(_, slot, _)| slot)
}

fn label_for_hash(hash: u32) -> &'static str {
    if hash == EXTRA_VEHICLE_AIM_HASH {
        return "INPUT_VEH_BOAT_AIM";
    }
    PATCH_TARGETS
        .iter()
        .find(|&&(h, _, _)| h == hash)
        .map_or("INPUT_?", |&(_, _, lbl)| lbl)
}

// ---------------------------------------------------------------------------
// Scroll-wheel pulse timer (100 ms press + 60 ms release gap)
// ---------------------------------------------------------------------------

const WHEEL_DELTA: i32 = 120;
const WHEEL_HOLD_MS: u64 = 100;
const WHEEL_GAP_MS: u64 = 60;
const WHEEL_QUEUE_MAX: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelDir {
    Up,
    Down,
}

#[derive(Default)]
struct WheelPulse {
    rest: i32,
    queue: VecDeque<WheelDir>,
    active: Option<(WheelDir, u64)>,
    free_at: u64,
}

impl WheelPulse {
    fn scroll(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        // Reversing scroll direction drops fractional remainder and opposite-direction backlog.
        if self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        let dir = if delta > 0 { WheelDir::Up } else { WheelDir::Down };
        if self.queue.front().is_some_and(|&queued| queued != dir) {
            self.queue.clear();
        }
        self.rest = self.rest.saturating_add(delta);
        let notches = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.rest %= WHEEL_DELTA;
        for _ in 0..notches {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(dir);
            }
        }
    }

    fn clear(&mut self) {
        self.rest = 0;
        self.queue.clear();
        self.active = None;
        self.free_at = 0;
    }

    fn poll(&mut self, now_ms: u64) -> Option<WheelDir> {
        if let Some((dir, until)) = self.active {
            if now_ms < until {
                return Some(dir);
            }
            self.active = None;
            self.free_at = until + WHEEL_GAP_MS;
        }
        if now_ms >= self.free_at
            && let Some(dir) = self.queue.pop_front()
        {
            self.active = Some((dir, now_ms + WHEEL_HOLD_MS));
            return Some(dir);
        }
        None
    }
}

fn wheel_pulse() -> std::sync::MutexGuard<'static, WheelPulse> {
    static PULSE: OnceLock<Mutex<WheelPulse>> = OnceLock::new();
    PULSE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Records an in-world `WM_MOUSEWHEEL` delta for native weapon / Weapon Wheel cycling.
pub(crate) fn note_wheel(delta: i32) {
    if BASE.load(Ordering::Acquire) == 0 || delta == 0 {
        return;
    }
    // Weapon switch or scope zoom: either needs the notch (zoom alone did not get it before).
    if mnk::native_action_settings().is_some_and(|cfg| cfg.wheel()) {
        wheel_pulse().scroll(delta);
    }
}

/// Clears any pending native wheel pulses (called on UI transition, F10 open, or focus loss).
pub(crate) fn clear_wheel() {
    if BASE.load(Ordering::Acquire) != 0 {
        wheel_pulse().clear();
    }
}

// ---------------------------------------------------------------------------
// Runtime state
// ---------------------------------------------------------------------------

static BASE: AtomicUsize = AtomicUsize::new(0);
static KBM_SUBSCRIBED: AtomicBool = AtomicBool::new(false);
static STICK_CONTEXT: AtomicU8 = AtomicU8::new(StickContext::Idle as u8);
static TRIGGER_CONTEXT: AtomicU8 = AtomicU8::new(TriggerContext::Idle as u8);
/// The game's current controller layout for one seat ([`PadLayout`]); zero
/// while following it is off.
static LAYOUT: AtomicU64 = AtomicU64::new(0);
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static FORCE_RESCAN: AtomicBool = AtomicBool::new(false);
static SLOT_USES_BUTTON: [AtomicBool; SLOT_COUNT] = [const { AtomicBool::new(false) }; SLOT_COUNT];
static SLOT_USES_COMBO: [AtomicBool; SLOT_COUNT] = [const { AtomicBool::new(false) }; SLOT_COUNT];
static SLOT_BTN_STATE: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];
static SLOT_COMBO_STATE: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];

/// Created PC-only mapping entry `(control_hash, slot, mapping_ptr)`.
struct CreatedMap {
    hash: u32,
    slot: usize,
    mapping: u64,
    label: &'static str,
}

/// Mutable state owned exclusively by the `input_update` thread (guarded by `Mutex`
/// for Rust soundness, never contended in practice).
#[derive(Default)]
struct EngineState {
    /// Cached control indices populated once controls exist.
    controls_len: usize,
    minigame_ctls: Vec<u16>,
    camera_look_ctls: Vec<u16>,
    jump_ctl: Option<u16>,
    /// The scope's zoom controls ([`SCOPE_ZOOM_HASHES`]) this table has.
    scope_ctls: Vec<u16>,
    /// A scripted view's look controls ([`VIEW_LOOK_HASHES`]) and its zoom
    /// controls (`INPUT_SCRIPT_PAD_UP`, `INPUT_SCRIPT_PAD_DOWN`) in this table.
    view_look_ctls: Vec<u16>,
    view_zoom_ctls: Vec<u16>,
    /// The scope's zoom controls and their mapping counts, logged once.
    scope_logged: bool,
    /// Mapping address -> our patched `new_set` pointer, so each mapping is patched once
    /// and a recycled heap address with a fresh game set is safely detected and re-patched.
    patched: HashMap<u64, u64>,
    /// Actions we've already logged once on first patch.
    logged_hashes: Vec<u32>,
    /// Active `RIGHT_X`/`RIGHT_Y` control hashes already logged once this run (diagnostic).
    seen_right_stick_hashes: Vec<u32>,
    /// `BEER_LOG_CONTROLS`: the (control hash, pad source) pairs active at the last scan.
    traced: Vec<(u32, u32)>,
    /// Created PC-only mappings (`INPUT_NEXT_WEAPON`, `INPUT_PREV_WEAPON`).
    created: Vec<CreatedMap>,
    /// Whether all KBM source records (`0x1020..`, `0x2200..`) have been pre-registered.
    sources_registered: bool,
    /// The layout scan's own cache, filled only while following the game's
    /// layout is on: the control table and seat it was built for, each
    /// control's layout action, and the controls that have one.
    layout_ptr: u64,
    layout_seat: Option<Seat>,
    layout_targets: Vec<Option<LayoutTarget>>,
    layout_indices: Vec<usize>,
    logged_layouts: [Option<PadLayout>; 3],
}

fn engine_state() -> std::sync::MutexGuard<'static, EngineState> {
    static STATE: OnceLock<Mutex<EngineState>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StickContext {
    Idle,
    Minigame,
    Radio,
}

impl StickContext {
    // Preserve the single-stick fallback on foot. In a vehicle the radio
    // keeps cycling stations if the mouse holds a positional stick angle.
    fn resolve(code: u8, seat: impl FnOnce() -> crate::vehicle::Seat) -> Self {
        match code {
            c if c == Self::Minigame as u8 => Self::Minigame,
            c if c == Self::Radio as u8 => {
                if seat() == crate::vehicle::Seat::None { Self::Minigame } else { Self::Radio }
            }
            _ => Self::Idle,
        }
    }
}

pub(crate) fn right_stick_context(seat: impl FnOnce() -> crate::vehicle::Seat) -> StickContext {
    StickContext::resolve(STICK_CONTEXT.load(Ordering::Acquire), seat)
}

/// The scripted trigger pair the game has active on foot: none, a workout
/// (plain clicks) or a safe drill (smooth pressure). Read only while the
/// analog triggers are on (`mnk::analog_triggers_enabled`); always `Idle`
/// otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum TriggerContext {
    Idle,
    Digital,
    Drill,
}

pub(crate) fn trigger_context() -> TriggerContext {
    match TRIGGER_CONTEXT.load(Ordering::Acquire) {
        c if c == TriggerContext::Digital as u8 => TriggerContext::Digital,
        c if c == TriggerContext::Drill as u8 => TriggerContext::Drill,
        _ => TriggerContext::Idle,
    }
}

/// Where the game's current controller layout puts each default pad
/// source, as one snapshot for the polling thread. Each nibble holds the
/// difference (XOR) from the source, so zero is the default layout. Sources
/// 14 and 15 (View and Menu) never move. The high byte names the seat it
/// was read for, so a foot layout is never used in a vehicle or the other
/// way round while the seat changes.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PadLayout(u64);

impl PadLayout {
    fn tag(seat: Seat) -> u64 {
        (seat as u64 + 1) << 56
    }

    fn for_seat(packed: u64, seat: Seat) -> Self {
        if packed >> 56 == Self::tag(seat) >> 56 { Self(packed ^ Self::tag(seat)) } else { Self::default() }
    }

    /// The source the action of default source `from` is on now.
    pub(crate) fn source(self, from: u8) -> u8 {
        from ^ ((self.0 >> (4 * from)) & 15) as u8
    }

    fn set(&mut self, from: u8, to: u8) {
        debug_assert!(from < 14 && to < 16);
        let shift = 4 * from;
        self.0 = (self.0 & !(15 << shift)) | (u64::from(from ^ to) << shift);
    }

    #[cfg(test)]
    pub(crate) fn with_routes(routes: &[(u8, u8)]) -> Self {
        let mut result = Self::default();
        for &(from, to) in routes {
            result.set(from, to);
        }
        result
    }
}

/// The game's layout for `seat`: the default while following it is off,
/// or before it was read for that seat.
pub(crate) fn pad_layout(seat: Seat) -> PadLayout {
    PadLayout::for_seat(LAYOUT.load(Ordering::Acquire), seat)
}

/// Installs the surgical native-action and active-context hook when `mnk` is active
/// and the loaded image matches retail build `1.0.2.1` (`b99f876b`). Call before the
/// title starts running.
pub fn install_for(blake3_hex: &str, base: usize) {
    let Some(cfg) = mnk::native_action_settings() else {
        return;
    };
    if !blake3_hex.eq_ignore_ascii_case(BUILD) {
        tracing::info!("native actions: off (no hooks for this build)");
        return;
    }
    // SAFETY: mapped image of `BUILD` before any title thread runs.
    let checks: &[(&str, usize, &[u8])] = &[
        ("INPUT_UPDATE", INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE),
        ("SUBSCRIBE", SUBSCRIBE, &SUBSCRIBE_PROLOGUE),
        ("LOCK_FN", LOCK_FN, &LOCK_FN_PROLOGUE),
        ("UNLOCK_FN", UNLOCK_FN, &UNLOCK_FN_PROLOGUE),
        ("GAME_ALLOC", GAME_ALLOC, &GAME_ALLOC_PROLOGUE),
        ("MAP_FIND_INSERT", MAP_FIND_INSERT, &MAP_FIND_INSERT_PROLOGUE),
        ("LIST_APPEND", LIST_APPEND, &LIST_APPEND_PROLOGUE),
        ("MAPPING_CTOR", MAPPING_CTOR, &MAPPING_CTOR_PROLOGUE),
        ("MAPPING_SET_ACTIVE", MAPPING_SET_ACTIVE, &MAPPING_SET_ACTIVE_PROLOGUE),
        ("KBM_SET_SOURCE", KBM_SET_SOURCE, &KBM_SET_SOURCE_PROLOGUE),
    ];
    for &(name, rva, expected) in checks {
        let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            tracing::warn!(
                func = name,
                rva = format_args!("{rva:#x}"),
                "native actions: prologue mismatch; not installed"
            );
            return;
        }
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: prologue verified above; `INPUT_UPDATE` runs on the title's input-update thread.
    match unsafe { callhook::hook_entry(base + INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE, input_update) } {
        Ok(()) => {
            tracing::info!(
                native_actions = cfg.enabled,
                wheel_only = cfg.wheel_only,
                wheel_weapon_switch = cfg.wheel_weapon_switch,
                wheel_zoom = cfg.wheel_zoom,
                "native actions: hooked input update (instant minigame context + surgical PC actions)"
            );
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "native actions: failed to hook input update; off");
        }
    }
}

// ---------------------------------------------------------------------------
// Input-update hook (runs on the game's own input-update thread)
// ---------------------------------------------------------------------------

unsafe extern "C" fn input_update(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let cfg = mnk::native_action_settings().unwrap_or_default();
        let frame = FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
        // The scripted trigger pair is looked for only with the analog
        // triggers on: off, the scan and everything it reads stay as before.
        let analog = mnk::analog_triggers_enabled();
        let analog_world = analog.then(|| {
            let world = crate::vehicle::in_world();
            let on_foot = world && crate::vehicle::seat() == crate::vehicle::Seat::None;
            let paused = crate::mouselook::menu_or_paused().is_some() || mnk::menu_open();
            (on_foot, paused)
        });
        // The game's controller layout is read only while following it is
        // on: on foot, and in a car or boat with keyboard driving. Off,
        // nothing more is read.
        let layout_seat = mnk::pad_layout_enabled()
            .then(|| {
                let world = crate::vehicle::in_world() && crate::mouselook::menu_or_paused().is_none();
                let seat = if world { crate::vehicle::seat() } else { Seat::None };
                let driving = crate::vehicle::keyboard_driving() && matches!(seat, Seat::Driver | Seat::BoatDriver);
                (seat == Seat::None || driving).then_some(seat)
            })
            .flatten();

        if cfg.bridged() {
            // SAFETY: verified RVAs for this build on the title's input-update thread.
            unsafe { subscribe_keyboard(base) };
        }

        let subscribed = KBM_SUBSCRIBED.load(Ordering::Acquire);
        let due_scan = FORCE_RESCAN.swap(false, Ordering::AcqRel) || frame % SCAN_CADENCE == 0;

        // SAFETY: acquires the control system's own lock around control/source-map reads & patches.
        unsafe {
            let lock: extern "win64" fn(usize) = std::mem::transmute(base + LOCK_FN);
            let unlock: extern "win64" fn(usize) = std::mem::transmute(base + UNLOCK_FN);
            lock(base + SYSTEM_LOCK);
            let mut st = engine_state();
            update_control_indices(base as u64, &mut st);
            let scan = scan_minigame_active(base as u64, &st.minigame_ctls, &st.camera_look_ctls, analog);
            let (context, matched_ctl) = scan.stick;
            let previous = trigger_context();
            let triggers = match analog_world {
                Some((on_foot, paused)) => scan.triggers(on_foot, paused, previous),
                None => TriggerContext::Idle,
            };
            if triggers != previous {
                TRIGGER_CONTEXT.store(triggers as u8, Ordering::Release);
                tracing::info!(?triggers, "native actions: trigger minigame context switched");
            }
            if due_scan {
                log_new_right_stick_controls(base as u64, &mut st.seen_right_stick_hashes);
                if log_controls() {
                    trace_controls(base as u64, &mut st.traced);
                }
            }
            if context as u8 != STICK_CONTEXT.swap(context as u8, Ordering::Release) {
                let matched_hash = matched_ctl.and_then(|ctl| {
                    controls_header(base as u64).and_then(|(count, cptr)| {
                        (usize::from(ctl) < count).then(|| control_hash(cptr, usize::from(ctl)))
                    })
                });
                tracing::info!(
                    active = context == StickContext::Minigame,
                    ?context,
                    control_hash = format_args!("{:#010x}", matched_hash.unwrap_or(0)),
                    "native actions: right-stick minigame context switched"
                );
            }
            if cfg.bridged() && subscribed {
                if due_scan {
                    bind_actions(base, &mut st);
                }
                sync_created_mappings(base, &st);
            }
            let scoped = cfg.bridged() && cfg.wheel_zoom && scope_active(base as u64, &mut st);
            if scoped != SCOPED.swap(scoped, Ordering::Relaxed) {
                tracing::debug!(scoped, "native actions: scope zoom context switched");
            }
            let viewing = cfg.bridged() && cfg.wheel_zoom && view_active(base as u64, &st);
            if viewing != VIEWING.swap(viewing, Ordering::Relaxed) {
                tracing::info!(viewing, "native actions: camera view zoom context switched");
            }
            // Off, and with nothing left from being on, this is skipped.
            if layout_seat.is_some() || st.layout_ptr != 0 || st.layout_seat.is_some() {
                follow_layout(base as u64, &mut st, layout_seat, due_scan);
            }
            drop(st);
            unlock(base + SYSTEM_LOCK);
        }

        if subscribed {
            // SAFETY: verified `KBM_SET_SOURCE` & `KBM_DEVICE` on input-update thread.
            unsafe { feed_slots(base, cfg) };
        }
    });
}

/// Subscribes the game's control system to KBM device index `0` once a pad (`1..0x20`)
/// is present in one of the 8 subscription slots.
unsafe fn subscribe_keyboard(base: usize) {
    let slots: [u8; 8] = std::array::from_fn(|n| unsafe {
        ((base + SUB_SLOTS + n * 0x30 + 0x28) as *const u8).read_volatile()
    });
    let pad = slots.iter().any(|s| (1..0x20).contains(s));
    if pad && slots.contains(&0) {
        if !KBM_SUBSCRIBED.swap(true, Ordering::AcqRel) {
            FORCE_RESCAN.store(true, Ordering::Release);
            tracing::info!(slots = ?slots, "native actions: KBM device subscribed to control system");
        }
        return;
    }
    if KBM_SUBSCRIBED.swap(false, Ordering::AcqRel) {
        reset_slot_states();
        tracing::info!(slots = ?slots, "native actions: KBM subscription reset by game; re-subscribing");
    }
    if !pad {
        return;
    }
    // SAFETY: verified `SUBSCRIBE` prologue; idempotent in the engine.
    let sub: extern "win64" fn(u8) = unsafe { std::mem::transmute(base + SUBSCRIBE) };
    sub(0);
}

fn reset_slot_states() {
    for s in &SLOT_BTN_STATE {
        s.store(0, Ordering::Relaxed);
    }
    for s in &SLOT_COMBO_STATE {
        s.store(0, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Read-only control-index cache & instant minigame context reader
// ---------------------------------------------------------------------------

/// Reads `(count, ptr)` of the title's controls array (`CONTROLS_COUNT`).
unsafe fn controls_header(base: u64) -> Option<(usize, u64)> {
    let hdr = (base as usize + CONTROLS_COUNT) as *const u8;
    let count = unsafe { hdr.cast::<u32>().read_unaligned() } as usize;
    let cptr = unsafe { hdr.add(4).cast::<u64>().read_unaligned() };
    if count == 0 || count >= 100_000 || !ptr_ok(cptr) {
        return None;
    }
    Some((count, cptr))
}

unsafe fn control_hash(cptr: u64, idx: usize) -> u32 {
    unsafe { ((cptr + (idx * CONTROL_SIZE) as u64 + 0x128) as *const u32).read_unaligned() }
}

unsafe fn control_enabled(cptr: u64, count: usize, ctl: u16) -> bool {
    if cptr == 0 || usize::from(ctl) >= count {
        return true;
    }
    let flags = unsafe {
        ((cptr + (usize::from(ctl) * CONTROL_SIZE) as u64 + CONTROL_FLAGS_OFFSET) as *const u8)
            .read()
    };
    (flags & CONTROL_ENABLED_BIT) != 0
}

/// Refreshes the cached minigame right-stick and `INPUT_JUMP` control indices
/// whenever the controls array length changes (normally runs once at startup).
unsafe fn update_control_indices(base: u64, st: &mut EngineState) {
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        return;
    };
    if st.controls_len == count {
        return;
    }
    st.controls_len = count;
    st.minigame_ctls.clear();
    st.camera_look_ctls.clear();
    st.jump_ctl = None;
    st.scope_ctls.clear();
    st.view_look_ctls.clear();
    st.view_zoom_ctls.clear();
    for i in 0..count {
        let h = unsafe { control_hash(cptr, i) };
        if h == HASH_JUMP {
            st.jump_ctl = u16::try_from(i).ok();
        }
        if SCOPE_ZOOM_HASHES.contains(&h)
            && let Ok(idx) = u16::try_from(i)
        {
            st.scope_ctls.push(idx);
        }
        if let Ok(idx) = u16::try_from(i) {
            if VIEW_LOOK_HASHES.contains(&h) {
                st.view_look_ctls.push(idx);
            } else if h == HASH_SCRIPT_PAD_UP || h == HASH_SCRIPT_PAD_DOWN {
                st.view_zoom_ctls.push(idx);
            }
        }
        if MINIGAME_RIGHT_STICK_HASHES.contains(&h)
            && let Ok(idx) = u16::try_from(i)
        {
            st.minigame_ctls.push(idx);
        }
        if CAMERA_LOOK_RIGHT_STICK_HASHES.contains(&h)
            && let Ok(idx) = u16::try_from(i)
        {
            st.camera_look_ctls.push(idx);
        }
    }
}

/// Reads the game's controller layout for `seat` (`None`: not followed
/// now) into [`LAYOUT`], on the scan cadence or when the control table or
/// the seat changed. Read only: the game's own mappings stay as they are.
unsafe fn follow_layout(base: u64, st: &mut EngineState, seat: Option<Seat>, due_scan: bool) {
    let Some(seat) = seat else {
        if st.layout_seat.take().is_some() || st.layout_ptr != 0 {
            st.layout_ptr = 0;
            st.layout_targets.clear();
            st.layout_indices.clear();
            LAYOUT.store(0, Ordering::Release);
        }
        return;
    };
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        LAYOUT.store(0, Ordering::Release);
        return;
    };
    let changed = st.layout_ptr != cptr || st.layout_targets.len() != count || st.layout_seat != Some(seat);
    if changed {
        st.layout_ptr = cptr;
        st.layout_seat = Some(seat);
        st.layout_targets.clear();
        st.layout_indices.clear();
        for i in 0..count {
            let target = layout_target(Some(seat), unsafe { control_hash(cptr, i) });
            if target.is_some() {
                st.layout_indices.push(i);
            }
            st.layout_targets.push(target);
        }
        LAYOUT.store(0, Ordering::Release);
    }
    if !(due_scan || changed) {
        return;
    }
    let candidates = unsafe { collect_layout_mappings(base, count, cptr, st) };
    let layout = unsafe { read_layout(base, count, cptr, st, &candidates) };
    LAYOUT.store(PadLayout::tag(seat) | layout.0, Ordering::Release);
    let slot = match seat {
        Seat::Driver => 1,
        Seat::BoatDriver => 2,
        _ => 0,
    };
    if st.logged_layouts[slot] != Some(layout) {
        st.logged_layouts[slot] = Some(layout);
        tracing::info!(
            ?seat,
            sprint_or_handbrake = layout.source(6),
            jump = layout.source(7),
            crouch_or_horn = layout.source(10),
            reload = layout.source(5),
            "keyboard controls: the game's pad layout"
        );
    }
}

/// The mappings of the layout's actions: their controls' own lists and
/// the context mappings listed under pad sources (`0x3000..=0x3013`).
unsafe fn collect_layout_mappings(base: u64, count: usize, cptr: u64, st: &EngineState) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(64);
    let mut push_unique = |m: u64| {
        if ptr_ok(m) && !out.contains(&m) {
            out.push(m);
        }
    };
    for &i in &st.layout_indices {
        if i >= count {
            continue;
        }
        let obj = cptr + (i * CONTROL_SIZE) as u64;
        let n = unsafe { ((obj + 4) as *const u32).read_unaligned() } as usize;
        let mptr = unsafe { ((obj + 8) as *const u64).read_unaligned() };
        if n == 0 || n > 16 || !ptr_ok(mptr) {
            continue;
        }
        for k in 0..n {
            push_unique(unsafe { ((mptr + (k * 8) as u64) as *const u64).read_unaligned() });
        }
    }
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups > 0 && groups < 4096 && ptr_ok(gptr) {
        for g in 0..groups {
            let blk = gptr + (g * 0x790) as u64;
            for j in 0..16u64 {
                let ctrl = unsafe { ((blk + j) as *const u8).read() };
                if ctrl >= 0x80 {
                    continue;
                }
                let rec = blk + 0x10 + j * 0x78;
                let key = unsafe { (rec as *const u32).read_unaligned() };
                if !(0x3000..=0x3013).contains(&key) {
                    continue;
                }
                for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                    let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                    let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                    if n == 0 || n > 256 || !ptr_ok(p) {
                        continue;
                    }
                    for q in 0..n {
                        let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                        if !ptr_ok(m) {
                            continue;
                        }
                        let ctl = usize::from(unsafe { ((m + 0x18) as *const u16).read_unaligned() });
                        if ctl < count && st.layout_targets.get(ctl).is_some_and(Option::is_some) {
                            push_unique(m);
                        }
                    }
                }
            }
        }
    }
    out
}

/// The single pad buttons a mapping is active on now, as bits of
/// `0x3000..0x3010`. A source paired with another source or a stick
/// direction cannot stand in for a key. Inactive mappings give `None`; an
/// active but disabled or unreadable one gives no button.
unsafe fn active_pad_sources(base: u64, m: u64, enabled: bool) -> Option<u16> {
    if unsafe { ((m + 0x41) as *const u8).read() } != 1 {
        return None;
    }
    if !enabled {
        return Some(0);
    }
    let class = unsafe { (m as *const u64).read_unaligned() }.wrapping_sub(base);
    if !matches!(class, CLASS_PLAIN | CLASS_STEPS | CLASS_THRESHOLD) {
        return Some(0);
    }
    let set = unsafe { ((m + 0x10) as *const u64).read_unaligned() };
    if !ptr_ok(set) {
        return Some(0);
    }
    let count = unsafe { ((set + 4) as *const u32).read_unaligned() } as usize;
    let entries = unsafe { ((set + 8) as *const u64).read_unaligned() };
    let capacity = unsafe { (set as *const u32).read_unaligned() } as usize;
    if count == 0 || count > 32 || count > capacity || !ptr_ok(entries) {
        return Some(0);
    }
    let mut sources = 0;
    for entry in 0..count {
        let addr = entries + (entry * 12) as u64;
        let source = unsafe { (addr as *const u32).read_unaligned() };
        let second = unsafe { ((addr + 4) as *const u32).read_unaligned() };
        if (0x3000..0x3010).contains(&source) && second == NO_SOURCE {
            sources |= 1 << (source - 0x3000);
        }
    }
    Some(sources)
}

/// The action's button: its default one when that is among `sources`, else
/// the only one; several others are ambiguous.
fn choose_pad_source(sources: u16, preferred: u8) -> Option<u8> {
    if sources & (1 << preferred) != 0 {
        Some(preferred)
    } else if sources.is_power_of_two() {
        Some(sources.trailing_zeros() as u8)
    } else {
        None
    }
}

#[derive(Default)]
struct LayoutMasks {
    common: [u16; 14],
    specific: [u16; 14],
}

impl LayoutMasks {
    fn include(&mut self, target: LayoutTarget, mask: u16) {
        let masks = if target.specific { &mut self.specific } else { &mut self.common };
        masks[usize::from(target.source)] |= mask;
    }

    fn resolve(&self, seat: Option<Seat>) -> PadLayout {
        let foot = seat == Some(Seat::None);
        // Standard moves sprint A -> LS, crouch LS -> B and jump X -> A.
        // X is then the only place left for reload, even when the scene
        // shows reload only as a chord, a disabled record or several
        // buttons. A readable assignment without X is never overridden.
        let standard =
            foot && self.common[6] == 1 << 10 && self.common[10] == 1 << 5 && self.common[7] == 1 << 6;
        let mut layout = PadLayout::default();
        for (from, (&common, &specific)) in self.common.iter().zip(&self.specific).enumerate() {
            let mask = if specific != 0 { specific } else { common };
            if standard && from == 5 && (mask == 0 || mask & (1 << 7) != 0) {
                layout.set(5, 7);
            } else if let Some(to) = choose_pad_source(mask, from as u8) {
                layout.set(from as u8, to);
            } else if foot && mask != 0 {
                return PadLayout::default();
            }
        }
        // On foot every one of the 16 inputs has to land on its own button:
        // collision free, and the prompt pictures can be turned back.
        if foot {
            let destinations = (0..16).fold(0u16, |bits, from| bits | (1 << layout.source(from)));
            if destinations != u16::MAX {
                return PadLayout::default();
            }
        }
        layout
    }
}

/// The layout the active mappings give. Read only.
unsafe fn read_layout(base: u64, count: usize, cptr: u64, st: &EngineState, candidates: &[u64]) -> PadLayout {
    let mut masks = LayoutMasks::default();
    for &mapping in candidates {
        let ctl = unsafe { ((mapping + 0x18) as *const u16).read_unaligned() };
        if let Some(&Some(target)) = st.layout_targets.get(usize::from(ctl))
            && let Some(mask) = unsafe { active_pad_sources(base, mapping, control_enabled(cptr, count, ctl)) }
        {
            masks.include(target, mask);
        }
    }
    masks.resolve(st.layout_seat)
}

/// What one scan of the source map found: the right-stick context and the
/// control that decided it, and with the analog triggers on, the scripted
/// trigger pair and the drill's own controls.
struct MinigameScan {
    stick: (StickContext, Option<u16>),
    trigger_pair: bool,
    drill_marker: bool,
}

impl MinigameScan {
    const IDLE: Self = Self { stick: (StickContext::Idle, None), trigger_pair: false, drill_marker: false };

    /// The trigger context from this scan and the last one. The drill's
    /// controls can drop out for a moment during a squeeze, so a confirmed
    /// drill stays one while the pair is uninterrupted and across an F10 or
    /// pause overlay; workouts show the pair alone.
    fn triggers(&self, on_foot: bool, overlay_paused: bool, previous: TriggerContext) -> TriggerContext {
        if !on_foot {
            TriggerContext::Idle
        } else if overlay_paused {
            previous
        } else if !self.trigger_pair {
            TriggerContext::Idle
        } else if self.drill_marker || previous == TriggerContext::Drill {
            TriggerContext::Drill
        } else {
            TriggerContext::Digital
        }
    }
}

/// Return the active right-stick context and matching control index, and
/// with `triggers` the scripted trigger pair. A known minigame takes
/// priority over the radio, which takes priority over the guess based on
/// missing camera look. A minigame is detected when either:
/// 1. Any active mapping (`+0x41 == 1`) under `RIGHT_X` (`0x3012`) or `RIGHT_Y` (`0x3013`)
///    belongs to `minigame_ctls`, OR
/// 2. At least one right-stick mapping is active while NO normal camera/look/frontend
///    mapping (`camera_look_ctls`) is active — catching single-right-stick minigames
///    (e.g. car door slimjim/lockpick) even when their `INPUT_*` name is unknown.
///
/// Split into a pure slice/pointer helper [`scan_context_in_map`] so unit tests
/// can validate the exact source-map and mapping offsets against a synthetic arena.
unsafe fn scan_minigame_active(
    base: u64,
    minigame_ctls: &[u16],
    camera_look_ctls: &[u16],
    triggers: bool,
) -> MinigameScan {
    if !triggers && minigame_ctls.is_empty() && camera_look_ctls.is_empty() {
        return MinigameScan::IDLE;
    }
    let (controls_count, controls_ptr) = unsafe { controls_header(base) }.unwrap_or((0, 0));
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    unsafe {
        scan_context_in_map(
            groups,
            gptr,
            controls_count,
            controls_ptr,
            minigame_ctls,
            camera_look_ctls,
            triggers,
        )
    }
}

/// With `triggers` off this reads exactly what it read before the trigger
/// pair was looked for: right-stick records only, stopping at the first
/// known minigame. On, it also reads the trigger and left-stick records and
/// finishes the scan, since the pair can follow a known minigame.
unsafe fn scan_context_in_map(
    groups: usize,
    gptr: u64,
    controls_count: usize,
    controls_ptr: u64,
    minigame_ctls: &[u16],
    camera_look_ctls: &[u16],
    triggers: bool,
) -> MinigameScan {
    let scan_sticks = !minigame_ctls.is_empty() || !camera_look_ctls.is_empty();
    // The pair's hashes come from the control table, not the stick caches.
    let scan_triggers = triggers && controls_count != 0 && ptr_ok(controls_ptr);
    if groups == 0 || groups >= 4096 || !ptr_ok(gptr) || !(scan_sticks || scan_triggers) {
        return MinigameScan::IDLE;
    }
    let mut script_lt = false;
    let mut script_rt = false;
    let mut drill_marker = false;
    let mut known = None;
    let mut any_camera_look = false;
    let mut radio = None;
    let mut first_active_non_camera: Option<u16> = None;
    for g in 0..groups {
        let blk = gptr + (g * 0x790) as u64;
        for j in 0..16u64 {
            let ctrl = unsafe { ((blk + j) as *const u8).read() };
            if ctrl >= 0x80 {
                continue;
            }
            let rec = blk + 0x10 + j * 0x78;
            let key = unsafe { (rec as *const u32).read_unaligned() };
            let trigger_source = match key {
                LEFT_TRIGGER | RIGHT_TRIGGER | LEFT_X | LEFT_Y if scan_triggers => true,
                RIGHT_X | RIGHT_Y if scan_sticks => false,
                _ => continue,
            };
            for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                if n == 0 || n > 256 || !ptr_ok(p) {
                    continue;
                }
                for q in 0..n {
                    let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                    if !ptr_ok(m) {
                        continue;
                    }
                    let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
                    let active = unsafe { ((m + 0x41) as *const u8).read() };
                    if active != 1 {
                        continue;
                    }
                    if !unsafe { control_enabled(controls_ptr, controls_count, ctl) } {
                        continue;
                    }
                    // A drill control can sit under either trigger or the left stick.
                    if trigger_source {
                        if usize::from(ctl) < controls_count {
                            let hash = unsafe { control_hash(controls_ptr, usize::from(ctl)) };
                            script_lt |= key == LEFT_TRIGGER && hash == HASH_SCRIPT_LT;
                            script_rt |= key == RIGHT_TRIGGER && hash == HASH_SCRIPT_RT;
                            drill_marker |= DRILL_SIGNATURE.contains(&hash);
                        }
                        continue;
                    }
                    if minigame_ctls.contains(&ctl) {
                        if !triggers {
                            return MinigameScan { stick: (StickContext::Minigame, Some(ctl)), ..MinigameScan::IDLE };
                        }
                        // Finish the scan: trigger records may follow.
                        known.get_or_insert(ctl);
                        continue;
                    }
                    if camera_look_ctls.contains(&ctl) {
                        any_camera_look = true;
                    } else if !any_camera_look && radio.is_none() {
                        first_active_non_camera.get_or_insert(ctl);
                        if controls_ptr != 0 && usize::from(ctl) < controls_count
                            && unsafe { control_hash(controls_ptr, usize::from(ctl)) } == RADIO_STICK_HASH
                        {
                            radio = Some(ctl);
                        }
                    }
                }
            }
        }
    }
    let stick = if known.is_some() {
        (StickContext::Minigame, known)
    } else if !camera_look_ctls.is_empty() && !any_camera_look && radio.is_some() {
        (StickContext::Radio, radio)
    } else if !camera_look_ctls.is_empty() && !any_camera_look && first_active_non_camera.is_some() {
        (StickContext::Minigame, first_active_non_camera)
    } else {
        (StickContext::Idle, None)
    };
    MinigameScan { stick, trigger_pair: script_lt && script_rt, drill_marker }
}

/// `BEER_LOG_CONTROLS=1`: logs each game control as it gains or loses an active mapping
/// under a pad source, by name where [`TRACE_NAMES`] knows it, to find which control a
/// context reads (the binoculars' zoom, the phone camera's). Off by default.
fn log_controls() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("BEER_LOG_CONTROLS").is_ok_and(|v| v.trim() == "1"))
}

/// Control names the trace can put to a hash; any other shows as its hash.
const TRACE_NAMES: &[&str] = &[
    "INPUT_NEXT_CAMERA", "INPUT_LOOK_LR", "INPUT_LOOK_UD", "INPUT_LOOK_UP_ONLY", "INPUT_LOOK_DOWN_ONLY",
    "INPUT_LOOK_LEFT_ONLY", "INPUT_LOOK_RIGHT_ONLY", "INPUT_CINEMATIC_SLOWMO", "INPUT_SCRIPTED_FLY_UD",
    "INPUT_SCRIPTED_FLY_LR", "INPUT_SCRIPTED_FLY_ZUP", "INPUT_SCRIPTED_FLY_ZDOWN", "INPUT_WEAPON_WHEEL_UD",
    "INPUT_WEAPON_WHEEL_LR", "INPUT_WEAPON_WHEEL_NEXT", "INPUT_WEAPON_WHEEL_PREV", "INPUT_SELECT_NEXT_WEAPON",
    "INPUT_SELECT_PREV_WEAPON", "INPUT_SKIP_CUTSCENE", "INPUT_CHARACTER_WHEEL", "INPUT_MULTIPLAYER_INFO",
    "INPUT_SPRINT", "INPUT_JUMP", "INPUT_ENTER", "INPUT_ATTACK", "INPUT_AIM", "INPUT_LOOK_BEHIND", "INPUT_PHONE",
    "INPUT_SPECIAL_ABILITY", "INPUT_SPECIAL_ABILITY_SECONDARY", "INPUT_MOVE_LR", "INPUT_MOVE_UD",
    "INPUT_MOVE_UP_ONLY", "INPUT_MOVE_DOWN_ONLY", "INPUT_MOVE_LEFT_ONLY", "INPUT_MOVE_RIGHT_ONLY", "INPUT_DUCK",
    "INPUT_SELECT_WEAPON", "INPUT_PICKUP", "INPUT_SNIPER_ZOOM", "INPUT_SNIPER_ZOOM_IN_ONLY",
    "INPUT_SNIPER_ZOOM_OUT_ONLY", "INPUT_SNIPER_ZOOM_IN_SECONDARY", "INPUT_SNIPER_ZOOM_OUT_SECONDARY",
    "INPUT_SNIPER_ZOOM_IN", "INPUT_SNIPER_ZOOM_OUT", "INPUT_COVER", "INPUT_RELOAD", "INPUT_TALK", "INPUT_DETONATE",
    "INPUT_HUD_SPECIAL", "INPUT_ARREST", "INPUT_ACCURATE_AIM", "INPUT_CONTEXT", "INPUT_CONTEXT_SECONDARY",
    "INPUT_WEAPON_SPECIAL", "INPUT_WEAPON_SPECIAL_TWO", "INPUT_DIVE", "INPUT_DROP_WEAPON", "INPUT_DROP_AMMO",
    "INPUT_THROW_GRENADE", "INPUT_VEH_MOVE_LR", "INPUT_VEH_MOVE_UD", "INPUT_VEH_SPECIAL", "INPUT_VEH_GUN_LR",
    "INPUT_VEH_GUN_UD", "INPUT_VEH_AIM", "INPUT_VEH_ATTACK", "INPUT_VEH_ATTACK2", "INPUT_VEH_ACCELERATE",
    "INPUT_VEH_BRAKE", "INPUT_VEH_DUCK", "INPUT_VEH_HEADLIGHT", "INPUT_VEH_EXIT", "INPUT_VEH_HANDBRAKE",
    "INPUT_VEH_HOTWIRE_LEFT", "INPUT_VEH_HOTWIRE_RIGHT", "INPUT_VEH_LOOK_BEHIND", "INPUT_VEH_CIN_CAM",
    "INPUT_VEH_NEXT_RADIO", "INPUT_VEH_PREV_RADIO", "INPUT_VEH_NEXT_RADIO_TRACK", "INPUT_VEH_PREV_RADIO_TRACK",
    "INPUT_VEH_RADIO_WHEEL", "INPUT_VEH_HORN", "INPUT_VEH_FLY_THROTTLE_UP", "INPUT_VEH_FLY_THROTTLE_DOWN",
    "INPUT_VEH_FLY_YAW_LEFT", "INPUT_VEH_FLY_YAW_RIGHT", "INPUT_VEH_PASSENGER_AIM", "INPUT_VEH_PASSENGER_ATTACK",
    "INPUT_VEH_SPECIAL_ABILITY_FRANKLIN", "INPUT_VEH_STUNT_UD", "INPUT_VEH_CINEMATIC_UD",
    "INPUT_VEH_CINEMATIC_UP_ONLY", "INPUT_VEH_CINEMATIC_DOWN_ONLY", "INPUT_VEH_CINEMATIC_LR",
    "INPUT_VEH_SELECT_NEXT_WEAPON", "INPUT_VEH_SELECT_PREV_WEAPON", "INPUT_VEH_ROOF", "INPUT_VEH_JUMP",
    "INPUT_VEH_GRAPPLING_HOOK", "INPUT_VEH_SHUFFLE", "INPUT_VEH_DROP_PROJECTILE",
    "INPUT_VEH_MOUSE_CONTROL_OVERRIDE", "INPUT_VEH_FLY_ROLL_LR", "INPUT_VEH_FLY_ROLL_LEFT_ONLY",
    "INPUT_VEH_FLY_ROLL_RIGHT_ONLY", "INPUT_VEH_FLY_PITCH_UD", "INPUT_VEH_FLY_PITCH_UP_ONLY",
    "INPUT_VEH_FLY_PITCH_DOWN_ONLY", "INPUT_VEH_FLY_UNDERCARRIAGE", "INPUT_VEH_FLY_ATTACK",
    "INPUT_VEH_FLY_SELECT_NEXT_WEAPON", "INPUT_VEH_FLY_SELECT_PREV_WEAPON", "INPUT_VEH_FLY_SELECT_TARGET_LEFT",
    "INPUT_VEH_FLY_SELECT_TARGET_RIGHT", "INPUT_VEH_FLY_VERTICAL_FLIGHT_MODE", "INPUT_VEH_FLY_DUCK",
    "INPUT_VEH_FLY_ATTACK_CAMERA", "INPUT_VEH_FLY_MOUSE_CONTROL_OVERRIDE", "INPUT_VEH_SUB_TURN_LR",
    "INPUT_VEH_SUB_PITCH_UD", "INPUT_VEH_SUB_THROTTLE_UP", "INPUT_VEH_SUB_THROTTLE_DOWN", "INPUT_VEH_SUB_ASCEND",
    "INPUT_VEH_SUB_DESCEND", "INPUT_VEH_PUSHBIKE_PEDAL", "INPUT_VEH_PUSHBIKE_SPRINT",
    "INPUT_VEH_PUSHBIKE_FRONT_BRAKE", "INPUT_VEH_PUSHBIKE_REAR_BRAKE", "INPUT_MELEE_ATTACK_LIGHT",
    "INPUT_MELEE_ATTACK_HEAVY", "INPUT_MELEE_ATTACK_ALTERNATE", "INPUT_MELEE_BLOCK", "INPUT_PARACHUTE_DEPLOY",
    "INPUT_PARACHUTE_DETACH", "INPUT_PARACHUTE_TURN_LR", "INPUT_PARACHUTE_PITCH_UD", "INPUT_PARACHUTE_BRAKE_LEFT",
    "INPUT_PARACHUTE_BRAKE_RIGHT", "INPUT_PARACHUTE_SMOKE", "INPUT_PARACHUTE_PRECISION_LANDING", "INPUT_MAP",
    "INPUT_SELECT_WEAPON_UNARMED", "INPUT_SELECT_WEAPON_MELEE", "INPUT_SELECT_WEAPON_HANDGUN",
    "INPUT_SELECT_WEAPON_SHOTGUN", "INPUT_SELECT_WEAPON_SMG", "INPUT_SELECT_WEAPON_AUTO_RIFLE",
    "INPUT_SELECT_WEAPON_SNIPER", "INPUT_SELECT_WEAPON_HEAVY", "INPUT_SELECT_WEAPON_SPECIAL",
    "INPUT_SELECT_CHARACTER_MICHAEL", "INPUT_CELLPHONE_UP", "INPUT_CELLPHONE_DOWN", "INPUT_CELLPHONE_LEFT",
    "INPUT_CELLPHONE_RIGHT", "INPUT_CELLPHONE_SELECT", "INPUT_CELLPHONE_CANCEL", "INPUT_CELLPHONE_OPTION",
    "INPUT_CELLPHONE_EXTRA_OPTION", "INPUT_CELLPHONE_SCROLL_FORWARD", "INPUT_CELLPHONE_SCROLL_BACKWARD",
    "INPUT_CELLPHONE_CAMERA_FOCUS_LOCK", "INPUT_CELLPHONE_CAMERA_GRID", "INPUT_CELLPHONE_CAMERA_SELFIE",
    "INPUT_CELLPHONE_CAMERA_DOF", "INPUT_CELLPHONE_CAMERA_EXPRESSION", "INPUT_CELLPHONE_CAMERA_ZOOM",
    "INPUT_CELLPHONE_CAMERA_ZOOM_IN", "INPUT_CELLPHONE_CAMERA_ZOOM_OUT", "INPUT_FRONTEND_DOWN",
    "INPUT_FRONTEND_UP", "INPUT_FRONTEND_LEFT", "INPUT_FRONTEND_RIGHT", "INPUT_FRONTEND_RDOWN",
    "INPUT_FRONTEND_RUP", "INPUT_FRONTEND_RLEFT", "INPUT_FRONTEND_RRIGHT", "INPUT_FRONTEND_AXIS_X",
    "INPUT_FRONTEND_AXIS_Y", "INPUT_FRONTEND_RIGHT_AXIS_X", "INPUT_FRONTEND_RIGHT_AXIS_Y", "INPUT_FRONTEND_PAUSE",
    "INPUT_FRONTEND_PAUSE_ALTERNATE", "INPUT_FRONTEND_ACCEPT", "INPUT_FRONTEND_CANCEL", "INPUT_FRONTEND_X",
    "INPUT_FRONTEND_Y", "INPUT_FRONTEND_LB", "INPUT_FRONTEND_RB", "INPUT_FRONTEND_LT", "INPUT_FRONTEND_RT",
    "INPUT_FRONTEND_LS", "INPUT_FRONTEND_RS", "INPUT_FRONTEND_LEADERBOARD", "INPUT_FRONTEND_SOCIAL_CLUB",
    "INPUT_FRONTEND_SELECT", "INPUT_FRONTEND_DELETE", "INPUT_FRONTEND_ENDSCREEN_ACCEPT",
    "INPUT_FRONTEND_ENDSCREEN_EXPAND", "INPUT_SCRIPT_LEFT_AXIS_X", "INPUT_SCRIPT_LEFT_AXIS_Y",
    "INPUT_SCRIPT_RIGHT_AXIS_X", "INPUT_SCRIPT_RIGHT_AXIS_Y", "INPUT_SCRIPT_RUP", "INPUT_SCRIPT_RDOWN",
    "INPUT_SCRIPT_RLEFT", "INPUT_SCRIPT_RRIGHT", "INPUT_SCRIPT_LB", "INPUT_SCRIPT_RB", "INPUT_SCRIPT_LT",
    "INPUT_SCRIPT_RT", "INPUT_SCRIPT_LS", "INPUT_SCRIPT_RS", "INPUT_SCRIPT_PAD_UP", "INPUT_SCRIPT_PAD_DOWN",
    "INPUT_SCRIPT_PAD_LEFT", "INPUT_SCRIPT_PAD_RIGHT", "INPUT_SCRIPT_SELECT", "INPUT_CURSOR_ACCEPT",
    "INPUT_CURSOR_CANCEL", "INPUT_CURSOR_X", "INPUT_CURSOR_Y", "INPUT_CURSOR_SCROLL_UP",
    "INPUT_CURSOR_SCROLL_DOWN", "INPUT_ENTER_CHEAT_CODE", "INPUT_INTERACTION_MENU", "INPUT_MP_TEXT_CHAT_ALL",
    "INPUT_REPLAY_START_STOP_RECORDING", "INPUT_SAVE_REPLAY_CLIP", "INPUT_SPECIAL_ABILITY_PC",
    "INPUT_CELLPHONE_CAMERA_FOCUS", "INPUT_ZOOM_IN", "INPUT_ZOOM_OUT", "INPUT_ZOOM", "INPUT_BINOCULARS_ZOOM",
    "INPUT_BINOCULARS_ZOOM_IN", "INPUT_BINOCULARS_ZOOM_OUT", "INPUT_BINOCULARS", "INPUT_CAMERA_ZOOM",
    "INPUT_CAMERA_ZOOM_IN", "INPUT_CAMERA_ZOOM_OUT", "INPUT_PHOTO_ZOOM", "INPUT_PHOTO_MODE", "INPUT_VEH_CAR_AIM",
    "INPUT_VEH_BOAT_AIM", "INPUT_NEXT_WEAPON", "INPUT_PREV_WEAPON", "INPUT_HUD_QUICK_SELECT_NEXT_ITEM",
    "INPUT_HUD_QUICK_SELECT_PREV_ITEM", "INPUT_SCOPED_DETONATE", "INPUT_QUICK_THROW_AIM", "INPUT_SWITCH_SHOULDER",
    "INPUT_VEH_HEADLIGHT_NEXT", "INPUT_MAP_POI", "INPUT_MAP_ZOOM", "INPUT_MAP_ZOOM_IN", "INPUT_MAP_ZOOM_OUT",
];

/// A control's name for the trace, or its hash.
fn trace_name(hash: u32) -> String {
    TRACE_NAMES.iter().find(|n| joaat(n) == hash).map_or_else(|| format!("{hash:#010x}"), |n| (*n).to_owned())
}

/// A pad source for the trace: its button or axis where known.
fn trace_source(key: u32) -> String {
    let known = match key {
        0x3004 => "Y",
        0x3005 => "B",
        0x3006 => "A",
        0x3007 => "X",
        LEFT_TRIGGER => "LT",
        0x300a => "L3",
        0x300b => "RB",
        RIGHT_TRIGGER => "RT",
        0x300d => "R3",
        LEFT_X => "left stick X",
        LEFT_Y => "left stick Y",
        RIGHT_X => "right stick X",
        RIGHT_Y => "right stick Y",
        _ => "",
    };
    if known.is_empty() { format!("{key:#06x}") } else { format!("{key:#06x} {known}") }
}

/// One `BEER_LOG_CONTROLS` scan: the active (control, pad source) pairs now, and a line for
/// each that came or went since the last scan.
unsafe fn trace_controls(base: u64, last: &mut Vec<(u32, u32)>) {
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        return;
    };
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups == 0 || groups >= 4096 || !ptr_ok(gptr) {
        return;
    }
    let mut now: Vec<(u32, u32)> = Vec::with_capacity(last.len() + 8);
    for g in 0..groups {
        let blk = gptr + (g * 0x790) as u64;
        for j in 0..16u64 {
            let ctrl = unsafe { ((blk + j) as *const u8).read() };
            if ctrl >= 0x80 {
                continue;
            }
            let rec = blk + 0x10 + j * 0x78;
            let key = unsafe { (rec as *const u32).read_unaligned() };
            if !(0x3000..=0x3013).contains(&key) {
                continue;
            }
            for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                if n == 0 || n > 256 || !ptr_ok(p) {
                    continue;
                }
                for q in 0..n {
                    let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                    if !ptr_ok(m) || unsafe { ((m + 0x41) as *const u8).read() } != 1 {
                        continue;
                    }
                    let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
                    if usize::from(ctl) >= count || !unsafe { control_enabled(cptr, count, ctl) } {
                        continue;
                    }
                    let pair = (unsafe { control_hash(cptr, usize::from(ctl)) }, key);
                    if !now.contains(&pair) {
                        now.push(pair);
                    }
                }
            }
        }
    }
    // The first scan lists everything once; later scans only what changed.
    let first = last.is_empty();
    for &(hash, key) in now.iter().filter(|p| !last.contains(p)) {
        tracing::info!(control = trace_name(hash), source = trace_source(key), first, "controls: active");
    }
    for &(hash, key) in last.iter().filter(|p| !now.contains(p)) {
        tracing::info!(control = trace_name(hash), source = trace_source(key), "controls: inactive");
    }
    *last = now;
}

/// Logs each distinct active (`+0x41 == 1`) control hash bound to `RIGHT_X`/`RIGHT_Y`
/// once per session so any new minigame right-stick control is immediately identifiable
/// in `launcher.log`.
unsafe fn log_new_right_stick_controls(base: u64, seen: &mut Vec<u32>) {
    if seen.len() >= 64 {
        return;
    }
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        return;
    };
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups == 0 || groups >= 4096 || !ptr_ok(gptr) {
        return;
    }
    for g in 0..groups {
        let blk = gptr + (g * 0x790) as u64;
        for j in 0..16u64 {
            let ctrl = unsafe { ((blk + j) as *const u8).read() };
            if ctrl >= 0x80 {
                continue;
            }
            let rec = blk + 0x10 + j * 0x78;
            let key = unsafe { (rec as *const u32).read_unaligned() };
            if key != RIGHT_X && key != RIGHT_Y {
                continue;
            }
            for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                if n == 0 || n > 256 || !ptr_ok(p) {
                    continue;
                }
                for q in 0..n {
                    let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                    if !ptr_ok(m) {
                        continue;
                    }
                    let active = unsafe { ((m + 0x41) as *const u8).read() };
                    if active != 1 {
                        continue;
                    }
                    let ctl = usize::from(unsafe { ((m + 0x18) as *const u16).read_unaligned() });
                    if ctl >= count {
                        continue;
                    }
                    let h = unsafe { control_hash(cptr, ctl) };
                    if !seen.contains(&h) {
                        seen.push(h);
                        tracing::debug!(
                            axis = if key == RIGHT_X { "RIGHT_X" } else { "RIGHT_Y" },
                            ctl,
                            hash = format_args!("{h:#010x}"),
                            "native actions: observed active right-stick control"
                        );
                        if seen.len() >= 64 {
                            return;
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Surgical mapping patcher & PC-only created mappings (held under SYSTEM_LOCK)
// ---------------------------------------------------------------------------

unsafe fn record_value(
    find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize,
    base: usize,
    key: u32,
) -> Option<u64> {
    let mut out = [0u8; 0x40];
    find_insert(base + SOURCES_CAP, out.as_mut_ptr(), &key);
    let gbase = u64::from_le_bytes(out[0..8].try_into().ok()?);
    let idx = u64::from(u32::from_le_bytes(out[0xc..0x10].try_into().ok()?));
    if !ptr_ok(gbase) {
        return None;
    }
    let val = gbase + (idx >> 4) * 0x790 + (idx & 0xf) * 0x78 + 0x18;
    if !ptr_ok(val - 8) {
        return None;
    }
    let stored = unsafe { ((val - 8) as *const u32).read_unaligned() };
    (stored == key).then_some(val)
}

unsafe fn list_has(list: u64, m: u64) -> bool {
    if !ptr_ok(list) {
        return true; // unreadable: never append
    }
    let n = unsafe { ((list + 4) as *const u32).read_unaligned() } as usize;
    let p = unsafe { ((list + 8) as *const u64).read_unaligned() };
    if n == 0 {
        return false;
    }
    if n > 4096 || !ptr_ok(p) {
        return true;
    }
    for q in 0..n {
        if unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() } == m {
            return true;
        }
    }
    false
}

/// Collects candidate mapping pointers from target controls' own lists AND from
/// active pad-source records (`0x3000..=0x3013`), plus `INPUT_JUMP` mappings.
unsafe fn collect_target_mappings(base: u64, count: usize, cptr: u64, jump_ctl: Option<u16>) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(64);
    let mut push_unique = |m: u64| {
        if ptr_ok(m) && !out.contains(&m) {
            out.push(m);
        }
    };

    // 1. Direct control lists for our ~10 target controls + INPUT_JUMP.
    for i in 0..count {
        let h = unsafe { control_hash(cptr, i) };
        if slot_for_hash(h).is_none() && h != HASH_JUMP {
            continue;
        }
        let obj = cptr + (i * CONTROL_SIZE) as u64;
        let n = unsafe { ((obj + 4) as *const u32).read_unaligned() } as usize;
        let mptr = unsafe { ((obj + 8) as *const u64).read_unaligned() };
        if n == 0 || n > 16 || !ptr_ok(mptr) {
            continue;
        }
        for k in 0..n {
            push_unique(unsafe { ((mptr + (k * 8) as u64) as *const u64).read_unaligned() });
        }
    }

    // 2. Context mappings listed under pad sources (0x3000..=0x3013).
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups > 0 && groups < 4096 && ptr_ok(gptr) {
        for g in 0..groups {
            let blk = gptr + (g * 0x790) as u64;
            for j in 0..16u64 {
                let ctrl = unsafe { ((blk + j) as *const u8).read() };
                if ctrl >= 0x80 {
                    continue;
                }
                let rec = blk + 0x10 + j * 0x78;
                let key = unsafe { (rec as *const u32).read_unaligned() };
                if !(0x3000..=0x3013).contains(&key) {
                    continue;
                }
                for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                    let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                    let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                    if n == 0 || n > 256 || !ptr_ok(p) {
                        continue;
                    }
                    for q in 0..n {
                        let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                        if !ptr_ok(m) {
                            continue;
                        }
                        let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
                        let idx = usize::from(ctl);
                        if idx >= count {
                            continue;
                        }
                        if jump_ctl == Some(ctl) || slot_for_hash(unsafe { control_hash(cptr, idx) }).is_some() {
                            push_unique(m);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Mirrors an already-active mapping `m` (`+0x41 == 1`) onto `new_src`'s record list A/B
/// wherever `m` is currently listed under any of its original pad sources (`0x3000..=0x3013`).
unsafe fn mirror_active_listing(
    find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize,
    append: extern "win64" fn(usize, usize, usize),
    base: usize,
    m: u64,
    orig_entries: &[(u32, u32, u32)],
    new_src: u32,
) {
    let Some(kval) = (unsafe { record_value(find_insert, base, new_src) }) else {
        return;
    };
    for &(pad_src, _, _) in orig_entries {
        if !(0x3000..=0x3013).contains(&pad_src) {
            continue;
        }
        let Some(pval) = (unsafe { record_value(find_insert, base, pad_src) }) else {
            continue;
        };
        for which in 0..2u64 {
            let p_list = pval + which * 0x10;
            let k_list = kval + which * 0x10;
            if unsafe { list_has(p_list, m) && !list_has(k_list, m) } {
                append(kval as usize, k_list as usize, m as usize);
            }
        }
    }
}

/// Patches existing mappings for our surgical PC actions and creates mappings for the
/// two PC-only weapon-cycle controls (`INPUT_NEXT_WEAPON` / `INPUT_PREV_WEAPON`).
unsafe fn bind_actions(base: usize, st: &mut EngineState) {
    let alloc: extern "win64" fn(usize, usize) -> usize = unsafe { std::mem::transmute(base + GAME_ALLOC) };
    let find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize =
        unsafe { std::mem::transmute(base + MAP_FIND_INSERT) };
    let append: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(base + LIST_APPEND) };

    // Pre-register every KBM source record BEFORE patching or walking any mapping so
    // the engine's source map never reallocates mid-walk.
    if !st.sources_registered {
        for slot in 0..SLOT_COUNT {
            for key in [button_src(slot), combo_src(slot)] {
                let mut out = [0u8; 0x40];
                find_insert(base + SOURCES_CAP, out.as_mut_ptr(), &key);
            }
        }
        st.sources_registered = true;
    }

    let Some((count, cptr)) = (unsafe { controls_header(base as u64) }) else {
        return;
    };
    let cands = unsafe { collect_target_mappings(base as u64, count, cptr, st.jump_ctl) };

    // 1. Patch existing mappings for our dedicated PC actions.
    let mut newly_patched = 0u32;
    for &m in &cands {
        let ctl = usize::from(unsafe { ((m + 0x18) as *const u16).read_unaligned() });
        if ctl >= count {
            continue;
        }
        let hash = unsafe { control_hash(cptr, ctl) };
        let Some(slot) = slot_for_hash(hash) else {
            continue;
        };
        let cur_set = unsafe { ((m + 0x10) as *const u64).read_unaligned() };
        if !ptr_ok(cur_set) {
            continue;
        }
        if st.patched.get(&m) == Some(&cur_set) {
            continue;
        }

        let cap = unsafe { (cur_set as *const u32).read_unaligned() } as usize;
        let cnt = unsafe { ((cur_set + 4) as *const u32).read_unaligned() } as usize;
        let eptr = unsafe { ((cur_set + 8) as *const u64).read_unaligned() };
        if cnt == 0 || cnt > 32 || cap < cnt || !ptr_ok(eptr) {
            continue;
        }
        let mut entries: Vec<(u32, u32, u32)> = Vec::with_capacity(cnt);
        for j in 0..cnt {
            let at = eptr + (j * 12) as u64;
            let a = unsafe { (at as *const u32).read_unaligned() };
            let b = unsafe { ((at + 4) as *const u32).read_unaligned() };
            let c = unsafe { ((at + 8) as *const u32).read_unaligned() };
            entries.push((a, b, c));
        }

        let vt = unsafe { (m as *const u64).read_unaligned() }.wrapping_sub(base as u64);
        let active = unsafe { ((m + 0x41) as *const u8).read() } == 1;

        match vt {
            CLASS_PLAIN => {
                let bsrc = button_src(slot);
                if entries.iter().any(|e| e.0 == bsrc || e.1 == bsrc) {
                    st.patched.insert(m, cur_set);
                    SLOT_USES_BUTTON[slot].store(true, Ordering::Release);
                    continue;
                }
                let st_cnt = unsafe { ((m + 0x4c) as *const u32).read_unaligned() } as usize;
                let st_ptr = unsafe { ((m + 0x50) as *const u64).read_unaligned() };
                let rs_cnt = unsafe { ((m + 0x2c) as *const u32).read_unaligned() } as usize;
                let owner = unsafe { ((m + 0x08) as *const u64).read_unaligned() };
                if st_cnt != cnt || st_cnt > 32 || rs_cnt != cnt || !ptr_ok(st_ptr) || !ptr_ok(owner) {
                    continue;
                }
                let fresh = u64::from(unsafe { ((owner + 0x10) as *const u32).read_unaligned() });
                let total = cnt + 1;
                let pad_mode = entries
                    .iter()
                    .find(|e| e.0 >= 0x3000 && !is_stick(e.0))
                    .map_or(0, |e| e.2);

                let states = alloc(8, total * 8);
                let new_set = alloc(8, 0x10 + total * 12);
                if states == 0 || new_set == 0 {
                    continue;
                }
                // SAFETY: fresh game-heap allocations; written under SYSTEM_LOCK on the
                // input-update thread. State array updated with Release fence before set ptr
                // so entry count never exceeds state array length. Result array (+0x28) is
                // intentionally left untouched (no leak, no broken button state).
                unsafe {
                    std::ptr::copy_nonoverlapping(st_ptr as *const u8, states as *mut u8, st_cnt * 8);
                    ((states + st_cnt * 8) as *mut u64).write_unaligned(fresh);

                    let hdr = new_set as *mut u32;
                    hdr.write_unaligned(total as u32);
                    hdr.add(1).write_unaligned(total as u32);
                    ((new_set + 8) as *mut u64).write_unaligned((new_set + 0x10) as u64);
                    let ents = new_set + 0x10;
                    std::ptr::copy_nonoverlapping(eptr as *const u8, ents as *mut u8, cnt * 12);
                    let extra = (ents + cnt * 12) as *mut u32;
                    extra.write_unaligned(bsrc);
                    extra.add(1).write_unaligned(NO_SOURCE);
                    extra.add(2).write_unaligned(pad_mode);

                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x50) as *mut u64).write_volatile(states as u64);
                    ((m + 0x48) as *mut u32).write_volatile(total as u32);
                    ((m + 0x4c) as *mut u32).write_volatile(total as u32);
                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x10) as *mut u64).write_volatile(new_set as u64);
                }
                if active {
                    unsafe { mirror_active_listing(find_insert, append, base, m, &entries, bsrc) };
                }
                SLOT_USES_BUTTON[slot].store(true, Ordering::Release);
                st.patched.insert(m, new_set as u64);
                newly_patched += 1;
                if !st.logged_hashes.contains(&hash) {
                    st.logged_hashes.push(hash);
                    tracing::info!(
                        action = label_for_hash(hash),
                        source = format_args!("{bsrc:#x}"),
                        kind = "plain",
                        active,
                        "native actions: bound action"
                    );
                }
            }
            CLASS_STEPS | CLASS_THRESHOLD => {
                let csrc = combo_src(slot);
                if entries.iter().any(|e| e.1 == csrc) {
                    st.patched.insert(m, cur_set);
                    SLOT_USES_COMBO[slot].store(true, Ordering::Release);
                    continue;
                }
                let mut changed = false;
                let mut new_entries = entries.clone();
                for entry in &mut new_entries {
                    if entry.1 == NO_SOURCE && entry.0 >= 0x3000 && !is_stick(entry.0) {
                        entry.1 = csrc;
                        changed = true;
                    }
                }
                if !changed {
                    continue;
                }
                let new_set = alloc(8, 0x10 + cnt * 12);
                if new_set == 0 {
                    continue;
                }
                // SAFETY: same entry count so mapping's internal stage/threshold arrays stay valid.
                unsafe {
                    let hdr = new_set as *mut u32;
                    hdr.write_unaligned(cnt as u32);
                    hdr.add(1).write_unaligned(cnt as u32);
                    ((new_set + 8) as *mut u64).write_unaligned((new_set + 0x10) as u64);
                    for (j, &(a, b, c)) in new_entries.iter().enumerate() {
                        let at = (new_set + 0x10 + j * 12) as *mut u32;
                        at.write_unaligned(a);
                        at.add(1).write_unaligned(b);
                        at.add(2).write_unaligned(c);
                    }
                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x10) as *mut u64).write_volatile(new_set as u64);
                }
                if active {
                    unsafe { mirror_active_listing(find_insert, append, base, m, &entries, csrc) };
                }
                SLOT_USES_COMBO[slot].store(true, Ordering::Release);
                st.patched.insert(m, new_set as u64);
                newly_patched += 1;
                if !st.logged_hashes.contains(&hash) {
                    st.logged_hashes.push(hash);
                    tracing::info!(
                        action = label_for_hash(hash),
                        source = format_args!("{csrc:#x}"),
                        kind = if vt == CLASS_STEPS { "steps" } else { "threshold" },
                        active,
                        "native actions: bound action"
                    );
                }
            }
            _ => {}
        }
    }

    // 2. Create mappings once for PC-only controls (`INPUT_NEXT_WEAPON` / `INPUT_PREV_WEAPON`)
    //    anchored to `INPUT_JUMP`'s context.
    if st.created.len() < CREATED_TARGETS.len()
        && let Some(jump_ctl) = st.jump_ctl
    {
        let mut anchor: Option<(u64, u8)> = None;
        for &m in &cands {
            let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
            if ctl != jump_ctl {
                continue;
            }
            let owner = unsafe { ((m + 0x08) as *const u64).read_unaligned() };
            let stamp = unsafe { ((m + 0x1a) as *const u8).read() };
            let active = unsafe { ((m + 0x41) as *const u8).read() } == 1;
            if ptr_ok(owner) && (anchor.is_none() || active) {
                anchor = Some((owner, stamp));
                if active {
                    break;
                }
            }
        }
        if let Some((ctx, stamp)) = anchor {
            let ctor: extern "win64" fn(usize, usize, *const u8) -> usize =
                unsafe { std::mem::transmute(base + MAPPING_CTOR) };
            for &(hash, slot, label) in &CREATED_TARGETS {
                if st.created.iter().any(|c| c.hash == hash) {
                    continue;
                }
                let Some(ctl) = (0..count).find(|&i| unsafe { control_hash(cptr, i) } == hash) else {
                    continue;
                };
                // Only create when the console build left the control without mappings.
                let existing = unsafe { ((cptr + (ctl * CONTROL_SIZE) as u64 + 4) as *const u32).read_unaligned() };
                if existing != 0 {
                    continue;
                }
                let src = button_src(slot);
                let set = alloc(8, 0x10 + 12);
                if set == 0 {
                    continue;
                }
                unsafe {
                    let h = set as *mut u32;
                    h.write_unaligned(1);
                    h.add(1).write_unaligned(1);
                    ((set + 8) as *mut u64).write_unaligned((set + 0x10) as u64);
                    let e = (set + 0x10) as *mut u32;
                    e.write_unaligned(src);
                    e.add(1).write_unaligned(NO_SOURCE);
                    e.add(2).write_unaligned(0);
                }
                let id = [ctl as u8, (ctl >> 8) as u8, stamp, 0];
                let m = ctor(ctx as usize, set, id.as_ptr()) as u64;
                if ptr_ok(m) {
                    SLOT_USES_BUTTON[slot].store(true, Ordering::Release);
                    st.created.push(CreatedMap {
                        hash,
                        slot,
                        mapping: m,
                        label,
                    });
                    tracing::info!(
                        action = label,
                        ctl = format_args!("{ctl:#x}"),
                        source = format_args!("{src:#x}"),
                        mapping = format_args!("{m:#x}"),
                        "native actions: created PC-only mapping anchored to INPUT_JUMP"
                    );
                }
            }
        }
    }

    if newly_patched > 0 {
        tracing::debug!(newly_patched, total = st.patched.len(), "native actions: mapping scan updated");
    }
}

/// Whether the player looks through a scope: one of the scope's zoom
/// controls is enabled and has an active mapping (`+0x41 == 1`) in its own
/// list. The first look logs which zoom controls the table has and how many
/// mappings each, so a run shows what the wheel can reach.
unsafe fn scope_active(base: u64, st: &mut EngineState) -> bool {
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        return false;
    };
    if !st.scope_logged {
        st.scope_logged = true;
        let found: Vec<String> = st
            .scope_ctls
            .iter()
            .map(|&ctl| {
                let obj = cptr + (usize::from(ctl) * CONTROL_SIZE) as u64;
                let n = unsafe { ((obj + 4) as *const u32).read_unaligned() };
                format!("{:#010x}: {n} mappings", unsafe { control_hash(cptr, usize::from(ctl)) })
            })
            .collect();
        tracing::info!(controls = ?found, "native actions: the scope's zoom controls (WheelZoom)");
    }
    st.scope_ctls.iter().any(|&ctl| unsafe { ctl_live(cptr, count, ctl) })
}

/// Whether a control is enabled and has an active mapping (`+0x41 == 1`) in
/// its own list.
unsafe fn ctl_live(cptr: u64, count: usize, ctl: u16) -> bool {
    let idx = usize::from(ctl);
    if idx >= count || !unsafe { control_enabled(cptr, count, ctl) } {
        return false;
    }
    let obj = cptr + (idx * CONTROL_SIZE) as u64;
    let n = unsafe { ((obj + 4) as *const u32).read_unaligned() } as usize;
    let mptr = unsafe { ((obj + 8) as *const u64).read_unaligned() };
    n > 0
        && n <= 16
        && ptr_ok(mptr)
        && (0..n).any(|k| {
            let m = unsafe { ((mptr + (k * 8) as u64) as *const u64).read_unaligned() };
            ptr_ok(m) && unsafe { ((m + 0x41) as *const u8).read() } == 1
        })
}

/// Whether a scripted camera view is up (the binoculars): the script's right
/// stick looks and both its D-pad up and down are live, the view's zoom.
unsafe fn view_active(base: u64, st: &EngineState) -> bool {
    let Some((count, cptr)) = (unsafe { controls_header(base) }) else {
        return false;
    };
    st.view_zoom_ctls.len() >= 2
        && st.view_look_ctls.iter().any(|&ctl| unsafe { ctl_live(cptr, count, ctl) })
        && st.view_zoom_ctls.iter().all(|&ctl| unsafe { ctl_live(cptr, count, ctl) })
}

/// Keeps created PC-only mappings (`INPUT_NEXT_WEAPON` / `INPUT_PREV_WEAPON`) active
/// whenever `INPUT_JUMP` is active, and listed under their button source while active.
unsafe fn sync_created_mappings(base: usize, st: &EngineState) {
    if st.created.is_empty() {
        return;
    }
    let Some(jump_ctl) = st.jump_ctl else {
        return;
    };
    let Some((count, cptr)) = (unsafe { controls_header(base as u64) }) else {
        return;
    };
    let jump_idx = usize::from(jump_ctl);
    if jump_idx >= count {
        return;
    }

    // Check INPUT_JUMP's own mapping list first (fast path); if none there is active,
    // also inspect active pad-source records in case an active context mapping lives only there.
    let mut jump_active = false;
    let obj = cptr + (jump_idx * CONTROL_SIZE) as u64;
    let n = unsafe { ((obj + 4) as *const u32).read_unaligned() } as usize;
    let mptr = unsafe { ((obj + 8) as *const u64).read_unaligned() };
    if n > 0 && n <= 16 && ptr_ok(mptr) {
        for k in 0..n {
            let m = unsafe { ((mptr + (k * 8) as u64) as *const u64).read_unaligned() };
            if ptr_ok(m) && unsafe { ((m + 0x41) as *const u8).read() } == 1 {
                jump_active = true;
                break;
            }
        }
    }
    if !jump_active {
        let hdr = (base + SOURCES_CAP) as *const u8;
        let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
        let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
        if groups > 0 && groups < 4096 && ptr_ok(gptr) {
            'outer: for g in 0..groups {
                let blk = gptr + (g * 0x790) as u64;
                for j in 0..16u64 {
                    if unsafe { ((blk + j) as *const u8).read() } >= 0x80 {
                        continue;
                    }
                    let rec = blk + 0x10 + j * 0x78;
                    let key = unsafe { (rec as *const u32).read_unaligned() };
                    if !(0x3000..=0x3013).contains(&key) {
                        continue;
                    }
                    for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                        let ln = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                        let lp = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                        if ln == 0 || ln > 256 || !ptr_ok(lp) {
                            continue;
                        }
                        for q in 0..ln {
                            let m = unsafe { ((lp + (q * 8) as u64) as *const u64).read_unaligned() };
                            if ptr_ok(m)
                                && unsafe { ((m + 0x18) as *const u16).read_unaligned() } == jump_ctl
                                && unsafe { ((m + 0x41) as *const u8).read() } == 1
                            {
                                jump_active = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
    }

    let set_active: extern "win64" fn(usize, u8) = unsafe { std::mem::transmute(base + MAPPING_SET_ACTIVE) };
    let find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize =
        unsafe { std::mem::transmute(base + MAP_FIND_INSERT) };
    let append: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(base + LIST_APPEND) };

    for cm in &st.created {
        if !ptr_ok(cm.mapping) {
            continue;
        }
        let active = unsafe { ((cm.mapping + 0x41) as *const u8).read() } == 1;
        if active != jump_active {
            set_active(cm.mapping as usize, u8::from(jump_active));
            tracing::trace!(action = cm.label, active = jump_active, "native actions: synced created mapping");
        }
        if jump_active {
            let src = button_src(cm.slot);
            if let Some(val) = unsafe { record_value(find_insert, base, src) }
                && unsafe { !list_has(val, cm.mapping) }
            {
                append(val as usize, val as usize, cm.mapping as usize);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-frame source feeder (sends KBM events ONLY on state changes)
// ---------------------------------------------------------------------------

fn our_window_in_front() -> bool {
    // SAFETY: plain Win32 queries.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid == GetCurrentProcessId()
    }
}

fn vk_down(vk: u8) -> bool {
    match vk {
        0 => false,
        1..=6 => mnk::mouse_button_held(vk),
        // Generic Shift / Ctrl / Alt match either left or right side.
        0x10 => unsafe { GetAsyncKeyState(0xA0) < 0 || GetAsyncKeyState(0xA1) < 0 },
        0x11 => unsafe { GetAsyncKeyState(0xA2) < 0 || GetAsyncKeyState(0xA3) < 0 },
        0x12 => unsafe { GetAsyncKeyState(0xA4) < 0 || GetAsyncKeyState(0xA5) < 0 },
        _ => unsafe { GetAsyncKeyState(i32::from(vk)) < 0 },
    }
}

/// Where a wheel step goes: `(weapon switch or weapon wheel, scope zoom)`.
/// Through a scope (and with the weapon wheel shut) it zooms, up in and
/// down out, and switches nothing.
fn wheel_route(dir: Option<WheelDir>, scoped: bool, radial: bool) -> (Option<WheelDir>, Option<WheelDir>) {
    if scoped && !radial { (None, dir) } else { (dir, None) }
}

/// Keyboard keys seen held at an input poll (every 8 ms) since the game's
/// controls were last fed, a bit per virtual key. The feed runs once a game
/// frame, so a key pressed and let go between two frames would be missed.
static SEEN_HELD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// When the feed ran last ([`now_ms`]).
static LAST_FEED_MS: AtomicU64 = AtomicU64::new(0);
/// Presses older than this are dropped: a load or long stall, not a hitch.
const SEEN_KEEP_MS: u64 = 1000;

/// The input poll's held keyboard keys (sided Shift, Ctrl and Alt also
/// count as the generic key).
pub(crate) fn note_held_keys(vks: impl IntoIterator<Item = u8>) {
    let mark = |vk: u8| SEEN_HELD[usize::from(vk >> 6)].fetch_or(1 << (vk & 63), Ordering::Relaxed);
    for vk in vks {
        mark(vk);
        if (0xA0..=0xA5).contains(&vk) {
            mark(0x10 + (vk - 0xA0) / 2);
        }
    }
}

/// The keys seen since the last call, unless that call was more than
/// [`SEEN_KEEP_MS`] ago.
fn take_seen_keys(now: u64) -> [u64; 4] {
    let seen = SEEN_HELD.each_ref().map(|bits| bits.swap(0, Ordering::Relaxed));
    let last = LAST_FEED_MS.swap(now, Ordering::Relaxed);
    if now.saturating_sub(last) > SEEN_KEEP_MS { [0; 4] } else { seen }
}

fn seen_key(seen: &[u64; 4], vk: u8) -> bool {
    vk != 0 && seen[usize::from(vk >> 6)] & (1 << (vk & 63)) != 0
}

unsafe fn feed_slots(base: usize, cfg: mnk::NativeActionSettings) {
    // A key tapped since the last frame shows held for this one frame.
    let seen = take_seen_keys(now_ms());
    let key = |vk: u8| vk_down(vk) || seen_key(&seen, vk);
    let in_world = cfg.bridged()
        && our_window_in_front()
        && !mnk::menu_open()
        && crate::mouselook::ui_mode() == UiMode::None;
    let unlocked = mnk::user_unlocked();
    let radial = in_world && crate::mouselook::radial_wheel_active();
    let cinematic = in_world && crate::vehicle::is_cinematic_camera_active();

    // Through a scope or in a camera view the wheel zooms (`WheelZoom`) and the weapon stays.
    let scoped = in_world && cfg.wheel_zoom && SCOPED.load(Ordering::Relaxed);
    let viewing = in_world && cfg.wheel_zoom && !scoped && VIEWING.load(Ordering::Relaxed);
    let wheel_dir = if in_world && (cfg.wheel_weapon_switch || scoped || viewing) && !unlocked {
        wheel_pulse().poll(now_ms())
    } else {
        wheel_pulse().clear();
        None
    };
    let (switch_dir, zoom_dir) = wheel_route(wheel_dir, scoped || viewing, radial);

    // The Simple style's wheel alone: its other actions' keys are pad buttons there.
    let actions = in_world && cfg.enabled;
    let vehicle_aim_allowed = actions
        && !unlocked
        && !radial
        && !cinematic
        && !mnk::force_on_foot_mode()
        && crate::vehicle::keyboard_driving();

    let desired: [bool; SLOT_COUNT] = [
        switch_dir == Some(WheelDir::Down) && cfg.wheel_weapon_switch && !radial, // SLOT_WHEEL_NEXT_FOOT
        switch_dir == Some(WheelDir::Up) && cfg.wheel_weapon_switch && !radial,   // SLOT_WHEEL_PREV_FOOT
        switch_dir == Some(WheelDir::Down) && radial,  // SLOT_WHEEL_NEXT_HUD
        switch_dir == Some(WheelDir::Up) && radial,    // SLOT_WHEEL_PREV_HUD
        actions && key(cfg.headlights),           // SLOT_HEADLIGHTS
        actions && key(cfg.quick_throw),          // SLOT_QUICK_THROW
        actions && key(cfg.switch_shoulder),      // SLOT_SWITCH_SHOULDER
        actions && key(cfg.dive),                 // SLOT_DIVE
        vehicle_aim_allowed && key(cfg.vehicle_aim), // SLOT_VEHICLE_AIM
        scoped && zoom_dir == Some(WheelDir::Up),    // SLOT_ZOOM_IN
        scoped && zoom_dir == Some(WheelDir::Down),  // SLOT_ZOOM_OUT
        viewing && zoom_dir == Some(WheelDir::Up),   // SLOT_VIEW_ZOOM_IN
        viewing && zoom_dir == Some(WheelDir::Down), // SLOT_VIEW_ZOOM_OUT
    ];

    // SAFETY: verified `KBM_SET_SOURCE` prologue and `KBM_DEVICE` address.
    let set: extern "win64" fn(usize, *mut f32, u32, *const u32, f32) =
        unsafe { std::mem::transmute(base + KBM_SET_SOURCE) };

    for (slot, &down) in desired.iter().enumerate() {
        let value = if down { 1.0f32 } else { 0.0f32 };

        if SLOT_USES_BUTTON[slot].load(Ordering::Acquire) {
            let mut state = f32::from_bits(SLOT_BTN_STATE[slot].load(Ordering::Relaxed));
            if state != value {
                let flags: u32 = if down { 7 } else { 0xb };
                set(base + KBM_DEVICE, &mut state, button_src(slot), &flags, value);
                SLOT_BTN_STATE[slot].store(value.to_bits(), Ordering::Relaxed);
            }
        }
        if SLOT_USES_COMBO[slot].load(Ordering::Acquire) {
            let mut state = f32::from_bits(SLOT_COMBO_STATE[slot].load(Ordering::Relaxed));
            if state != value {
                let flags: u32 = 3;
                set(base + KBM_DEVICE, &mut state, combo_src(slot), &flags, value);
                SLOT_COMBO_STATE[slot].store(value.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stick context as the scan found it before the trigger pair was
    /// looked for. The scan that also looks for the pair must agree.
    unsafe fn scan_minigame_active_in_map(
        groups: usize,
        gptr: u64,
        controls_count: usize,
        controls_ptr: u64,
        minigame_ctls: &[u16],
        camera_look_ctls: &[u16],
    ) -> (StickContext, Option<u16>) {
        let scan = |triggers| unsafe {
            scan_context_in_map(groups, gptr, controls_count, controls_ptr, minigame_ctls, camera_look_ctls, triggers)
        };
        let (off, on) = (scan(false), scan(true));
        assert_eq!(off.stick, on.stick, "looking for the trigger pair changed the stick context");
        assert!(!off.trigger_pair && !off.drill_marker);
        off.stick
    }

    #[test]
    fn joaat_matches_known_controls() {
        assert_eq!(joaat("INPUT_NEXT_WEAPON"), HASH_NEXT_WEAPON);
        assert_eq!(joaat("INPUT_PREV_WEAPON"), HASH_PREV_WEAPON);
        assert_eq!(joaat("INPUT_JUMP"), HASH_JUMP);
        assert_eq!(joaat("INPUT_HUD_QUICK_SELECT_NEXT_ITEM"), HASH_HUD_QUICK_SELECT_NEXT_ITEM);
        assert_eq!(joaat("INPUT_HUD_QUICK_SELECT_PREV_ITEM"), HASH_HUD_QUICK_SELECT_PREV_ITEM);
        assert_eq!(joaat("INPUT_VEH_HEADLIGHT_NEXT"), HASH_VEH_HEADLIGHT_NEXT);
        assert_eq!(joaat("INPUT_QUICK_THROW_AIM"), HASH_QUICK_THROW_AIM);
        assert_eq!(joaat("INPUT_DETONATE"), HASH_DETONATE);
        assert_eq!(joaat("INPUT_SCOPED_DETONATE"), HASH_SCOPED_DETONATE);
        assert_eq!(joaat("INPUT_SWITCH_SHOULDER"), HASH_SWITCH_SHOULDER);
        assert_eq!(joaat("INPUT_DIVE"), HASH_DIVE);
        assert_eq!(joaat("INPUT_VEH_CAR_AIM"), HASH_VEH_CAR_AIM);
        assert_eq!(joaat("INPUT_VEH_BOAT_AIM"), HASH_VEH_BOAT_AIM);
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0xbd20_44f6)); // INPUT_LOCKPICK_RIGHT_LR
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x1aaa_e62a)); // INPUT_LOCKPICK_RIGHT_UD
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x4fd4_e558)); // INPUT_MINIGAME_FISHING_RIGHT_AXIS_X
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x95f2_f193)); // INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x39ce_21f8)); // INPUT_MINIGAME_ROTATE_RIGHT_STICK_X
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x4b91_c57f)); // INPUT_MINIGAME_ROTATE_RIGHT_STICK_Y
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0x8ca2_e22a)); // van slim jim break-in, X
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0xbba2_a415)); // van slim jim break-in, Y
        // Case-insensitive parity.
        assert_eq!(joaat("input_next_weapon"), joaat("INPUT_NEXT_WEAPON"));
    }

    #[test]
    fn through_a_scope_the_wheel_zooms_and_switches_nothing() {
        use WheelDir::{Down, Up};
        assert_eq!(wheel_route(Some(Up), true, false), (None, Some(Up)));
        assert_eq!(wheel_route(Some(Down), true, false), (None, Some(Down)));
        assert_eq!(wheel_route(Some(Down), false, false), (Some(Down), None));
        // The weapon wheel open wins over the scope.
        assert_eq!(wheel_route(Some(Up), true, true), (Some(Up), None));
        assert_eq!(wheel_route(None, true, false), (None, None));
        assert_eq!(HASH_SNIPER_ZOOM_IN_ONLY, 0xa5bd_cd3c);
        assert_eq!(HASH_SNIPER_ZOOM_OUT_ONLY, 0x4305_93aa);
        assert!(PATCH_TARGETS.iter().all(|&(_, slot, _)| slot < SLOT_COUNT));
        assert_eq!(HASH_SCRIPT_PAD_UP, 0x0dc1_5add);
        assert_eq!(HASH_SCRIPT_PAD_DOWN, 0xb1da_5574);
        assert_eq!(VIEW_LOOK_HASHES, [0xa6b7_69e9, 0x27a5_ebc0]);
        // Every slot has a distinct key below the cursor buttons.
        assert!(button_src(SLOT_COUNT - 1) < 0x1040);
    }

    #[test]
    fn a_key_seen_between_frames_counts_once_and_a_stall_drops_it() {
        let mut bits = [0u64; 4];
        let mut mark = |vk: u8| bits[usize::from(vk >> 6)] |= 1 << (vk & 63);
        mark(b'Q');
        mark(0xA1);
        assert!(seen_key(&bits, b'Q') && seen_key(&bits, 0xA1));
        assert!(!seen_key(&bits, b'E') && !seen_key(&bits, 0));
        // Through the statics: once, then gone; after a stall, dropped.
        let base = 1_000_000;
        take_seen_keys(base);
        note_held_keys([0xA4]);
        let seen = take_seen_keys(base + 33);
        assert!(seen_key(&seen, 0xA4) && seen_key(&seen, 0x12));
        assert!(!seen_key(&take_seen_keys(base + 66), 0x12));
        note_held_keys([b'F']);
        assert!(!seen_key(&take_seen_keys(base + 66 + SEEN_KEEP_MS + 1), b'F'));
    }

    #[test]
    fn wheel_pulse_holds_100ms_with_60ms_gap() {
        let mut p = WheelPulse::default();
        // Two downward notches queued.
        p.scroll(-240);
        assert_eq!(p.poll(1000), Some(WheelDir::Down));
        assert_eq!(p.poll(1050), Some(WheelDir::Down));
        assert_eq!(p.poll(1099), Some(WheelDir::Down));
        // Released at 1100 ms; stays in 60 ms gap until 1160 ms.
        assert_eq!(p.poll(1100), None);
        assert_eq!(p.poll(1159), None);
        // Second notch starts at 1160 ms and holds for 100 ms.
        assert_eq!(p.poll(1160), Some(WheelDir::Down));
        assert_eq!(p.poll(1259), Some(WheelDir::Down));
        assert_eq!(p.poll(1260), None);

        // Direction reversal clears opposite-direction backlog.
        p.scroll(-360);
        p.scroll(120);
        assert_eq!(p.poll(1400), Some(WheelDir::Up));
        assert_eq!(p.poll(1600), None);
    }

    #[test]
    fn active_context_reader_detects_lockpick_mapping() {
        #[repr(C, align(8))]
        struct FakeMapping {
            bytes: [u8; 0x60],
        }
        #[repr(C, align(8))]
        struct FakeGroup {
            bytes: [u8; 0x790],
        }

        let mut mapping = FakeMapping { bytes: [0; 0x60] };
        let lockpick_ctl: u16 = 0x003d;
        mapping.bytes[0x18..0x1a].copy_from_slice(&lockpick_ctl.to_le_bytes());
        mapping.bytes[0x41] = 0; // initially inactive

        let list_entries: [u64; 1] = [std::ptr::addr_of!(mapping) as u64];

        let mut group = FakeGroup { bytes: [0xff; 0x790] };
        // Slot 2 occupied (< 0x80) with key = RIGHT_X (0x3012), list A pointing at `list_entries`.
        group.bytes[2] = 0x01;
        let rec_off = 0x10 + 2 * 0x78;
        group.bytes[rec_off..rec_off + 4].copy_from_slice(&RIGHT_X.to_le_bytes());
        group.bytes[rec_off + 0x0c..rec_off + 0x10].copy_from_slice(&1u32.to_le_bytes());
        group.bytes[rec_off + 0x10..rec_off + 0x18]
            .copy_from_slice(&(list_entries.as_ptr() as u64).to_le_bytes());
        group.bytes[rec_off + 0x1c..rec_off + 0x20].copy_from_slice(&0u32.to_le_bytes());

        let gptr = std::ptr::addr_of!(group) as u64;
        let minigame_ctls = [lockpick_ctl, 0x01a5];
        let camera_ctls = [0x0007u16];

        // Inactive mapping -> false.
        assert_eq!(
            unsafe { scan_minigame_active_in_map(1, gptr, 0, 0, &minigame_ctls, &camera_ctls) },
            (StickContext::Idle, None)
        );

        // Activate known minigame mapping (+0x41 = 1) -> detected immediately.
        mapping.bytes[0x41] = 1;
        assert_eq!(
            unsafe { scan_minigame_active_in_map(1, gptr, 0, 0, &minigame_ctls, &camera_ctls) },
            (StickContext::Minigame, Some(lockpick_ctl))
        );

        // Normal camera look control active -> false (normal gameplay).
        let camera_ctl: u16 = 0x0007;
        mapping.bytes[0x18..0x1a].copy_from_slice(&camera_ctl.to_le_bytes());
        assert_eq!(
            unsafe { scan_minigame_active_in_map(1, gptr, 0, 0, &minigame_ctls, &camera_ctls) },
            (StickContext::Idle, None)
        );

        // Unknown single-stick minigame active while camera look is inactive -> detected!
        let single_stick_ctl: u16 = 0x02bb;
        mapping.bytes[0x18..0x1a].copy_from_slice(&single_stick_ctl.to_le_bytes());
        assert_eq!(
            unsafe { scan_minigame_active_in_map(1, gptr, 0, 0, &minigame_ctls, &camera_ctls) },
            (StickContext::Minigame, Some(single_stick_ctl))
        );

        // Camera look mapping stays active (+0x41 == 1), but script disables it via
        // `DISABLE_CONTROL_ACTION` (clearing bit 1 of `[control + 0x158]`) while a
        // script right-stick control remains enabled -> detected immediately!
        #[derive(Clone)]
        #[repr(C, align(8))]
        struct FakeControl {
            bytes: [u8; CONTROL_SIZE],
        }
        let mut controls = vec![FakeControl { bytes: [0; CONTROL_SIZE] }; 16];
        let cam_ctl: u16 = 3;
        let script_rs_ctl: u16 = 5;
        controls[usize::from(cam_ctl)].bytes[CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
        controls[usize::from(script_rs_ctl)].bytes[CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;

        let mut cam_map = FakeMapping { bytes: [0; 0x60] };
        cam_map.bytes[0x18..0x1a].copy_from_slice(&cam_ctl.to_le_bytes());
        cam_map.bytes[0x41] = 1;
        let mut script_map = FakeMapping { bytes: [0; 0x60] };
        script_map.bytes[0x18..0x1a].copy_from_slice(&script_rs_ctl.to_le_bytes());
        script_map.bytes[0x41] = 1;

        let both_entries: [u64; 2] = [
            std::ptr::addr_of!(cam_map) as u64,
            std::ptr::addr_of!(script_map) as u64,
        ];
        group.bytes[rec_off + 0x0c..rec_off + 0x10].copy_from_slice(&2u32.to_le_bytes());
        group.bytes[rec_off + 0x10..rec_off + 0x18]
            .copy_from_slice(&(both_entries.as_ptr() as u64).to_le_bytes());

        let cptr = controls.as_ptr() as u64;
        // Both enabled -> normal camera look (not minigame).
        assert_eq!(
            unsafe {
                scan_minigame_active_in_map(1, gptr, controls.len(), cptr, &minigame_ctls, &[cam_ctl])
            },
            (StickContext::Idle, None)
        );
        // Script disables camera look (`[control + 0x158] &= ~2`) -> minigame activates immediately!
        controls[usize::from(cam_ctl)].bytes[CONTROL_FLAGS_OFFSET as usize] = 0;
        assert_eq!(
            unsafe {
                scan_minigame_active_in_map(1, gptr, controls.len(), cptr, &minigame_ctls, &[cam_ctl])
            },
            (StickContext::Minigame, Some(script_rs_ctl))
        );

        controls[usize::from(script_rs_ctl)].bytes[0x128..0x12c]
            .copy_from_slice(&0x69cf_4b1fu32.to_le_bytes());
        let scan = |known: &[u16]| unsafe {
            scan_minigame_active_in_map(1, gptr, controls.len(), cptr, known, &[cam_ctl])
        };
        assert_eq!(scan(&minigame_ctls), (StickContext::Radio, Some(script_rs_ctl)));
        assert_eq!(scan(&[script_rs_ctl]), (StickContext::Minigame, Some(script_rs_ctl)));

        // An unrelated mapping preceding the radio must not hide it. A known
        // minigame still wins, and an enabled camera cancels the fallback.
        controls[usize::from(cam_ctl)].bytes[CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
        let scan_both = |known: &[u16], camera: &[u16]| unsafe {
            scan_minigame_active_in_map(1, gptr, controls.len(), cptr, known, camera)
        };
        assert_eq!(scan_both(&[], &[7]), (StickContext::Radio, Some(script_rs_ctl)));
        assert_eq!(scan_both(&[cam_ctl], &[7]), (StickContext::Minigame, Some(cam_ctl)));
        assert_eq!(scan_both(&[], &[cam_ctl]), (StickContext::Idle, None));
    }

    #[test]
    fn drill_triggers_without_stick_caches() {
        #[repr(align(8))]
        struct Aligned<T>(T);
        // Only the two headers and the gap between them need backing storage.
        const MAP: usize = SOURCES_CAP - CONTROLS_COUNT;
        let scan = |count: u32, lt_enabled: bool, rt_active: bool, keys: [u32; 2], triggers: bool| {
            let mut headers = [0u8; MAP + 16];
            let mut controls = Aligned([[0u8; CONTROL_SIZE]; 2]);
            let mut mappings = Aligned([[0u8; 0x60]; 2]);
            let mut entries = [0u64; 2];
            let mut group = Aligned([0xffu8; 0x790]);
            for (i, hash) in [HASH_SCRIPT_LT, HASH_SCRIPT_RT].into_iter().enumerate() {
                controls.0[i][0x128..0x12c].copy_from_slice(&hash.to_le_bytes());
                if i != 0 || lt_enabled {
                    controls.0[i][CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
                }
                mappings.0[i][0x18..0x1a].copy_from_slice(&(i as u16).to_le_bytes());
                mappings.0[i][0x41] = u8::from(i != 1 || rt_active);
                entries[i] = mappings.0[i].as_ptr() as u64;
                group.0[i] = 1;
                let rec = 0x10 + i * 0x78;
                group.0[rec..rec + 4].copy_from_slice(&keys[i].to_le_bytes());
                // Put LT in list A and RT in list B.
                let list = rec + 0x0c + i * 0x10;
                group.0[list..list + 4].copy_from_slice(&1u32.to_le_bytes());
                let entry = std::ptr::addr_of!(entries[i]) as u64;
                group.0[list + 4..list + 12].copy_from_slice(&entry.to_le_bytes());
            }
            headers[..4].copy_from_slice(&count.to_le_bytes());
            headers[4..12].copy_from_slice(&(controls.0.as_ptr() as u64).to_le_bytes());
            headers[MAP..MAP + 4].copy_from_slice(&1u32.to_le_bytes());
            headers[MAP + 8..MAP + 16].copy_from_slice(&(group.0.as_ptr() as u64).to_le_bytes());
            let base = headers.as_ptr() as u64 - CONTROLS_COUNT as u64;
            // SAFETY: both header RVAs point into headers and all referenced arrays stay live.
            let result = unsafe { scan_minigame_active(base, &[], &[], triggers) };
            assert_eq!(result.stick, (StickContext::Idle, None));
            result.trigger_pair
        };
        let triggers = [0x3009, 0x300c];
        assert!(scan(2, true, true, triggers, true));
        assert!(!scan(2, true, true, triggers, false), "switched off, the pair is not looked for");
        assert!(!scan(2, false, true, triggers, true));
        assert!(!scan(2, true, false, triggers, true));
        assert!(!scan(2, true, true, [0x300c, 0x3009], true));
        assert!(!scan(1, true, true, triggers, true)); // RT index out of bounds
        assert!(!scan(0, true, true, triggers, true)); // no control table
    }

    // Each entry is (source, control hash, enabled, mapping active).
    fn scan_trigger_sources<const N: usize>(sources: [(u32, u32, bool, bool); N], sticks: &[u16]) -> MinigameScan {
        #[repr(align(8))]
        struct Aligned<T>(T);
        assert!(N <= 16);
        let mut controls = Aligned([[0u8; CONTROL_SIZE]; N]);
        let mut mappings = Aligned([[0u8; 0x60]; N]);
        let mut entries = [0u64; N];
        let mut group = Aligned([0xffu8; 0x790]);
        for (i, (key, hash, enabled, active)) in sources.into_iter().enumerate() {
            if enabled {
                controls.0[i][CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
            }
            controls.0[i][0x128..0x12c].copy_from_slice(&hash.to_le_bytes());
            mappings.0[i][0x18..0x1a].copy_from_slice(&(i as u16).to_le_bytes());
            mappings.0[i][0x41] = u8::from(active);
            entries[i] = mappings.0[i].as_ptr() as u64;
            group.0[i] = 1;
            let rec = 0x10 + i * 0x78;
            group.0[rec..rec + 4].copy_from_slice(&key.to_le_bytes());
            group.0[rec + 0x0c..rec + 0x10].copy_from_slice(&1u32.to_le_bytes());
            let list = std::ptr::addr_of!(entries[i]) as u64;
            group.0[rec + 0x10..rec + 0x18].copy_from_slice(&list.to_le_bytes());
        }
        let scan = |triggers| unsafe {
            // SAFETY: the group, lists, mappings and controls above stay live during the scan.
            scan_context_in_map(1, group.0.as_ptr() as u64, N, controls.0.as_ptr() as u64, sticks, &[], triggers)
        };
        // Switched off, the same map yields the same stick and no pair.
        let off = scan(false);
        let on = scan(true);
        assert_eq!(off.stick, on.stick);
        assert!(!off.trigger_pair && !off.drill_marker);
        on
    }

    #[test]
    fn trigger_minigame_requires_both_enabled_matching_sources() {
        assert_eq!(HASH_SCRIPT_LT, 0x2b31_4a1e);
        assert_eq!(HASH_SCRIPT_RT, 0x26e9_cd17);
        let scan = |lt_enabled, rt_active, rt_hash| {
            scan_trigger_sources([
                (RIGHT_X, 0, true, true),
                (LEFT_TRIGGER, HASH_SCRIPT_LT, lt_enabled, true),
                (RIGHT_TRIGGER, rt_hash, true, rt_active),
            ], &[0])
        };
        let both = scan(true, true, HASH_SCRIPT_RT);
        assert_eq!(both.stick, (StickContext::Minigame, Some(0)));
        assert!(both.trigger_pair);
        assert!(!scan(false, true, HASH_SCRIPT_RT).trigger_pair);
        assert!(!scan(true, false, HASH_SCRIPT_RT).trigger_pair);
        assert!(!scan(true, true, HASH_SCRIPT_LT).trigger_pair);
    }

    #[test]
    fn workouts_stay_digital_until_an_enabled_active_drill_marker_follows_the_pair() {
        use TriggerContext::*;
        let lt = (LEFT_TRIGGER, HASH_SCRIPT_LT, true, true);
        let rt = (RIGHT_TRIGGER, HASH_SCRIPT_RT, true, true);
        let gym = scan_trigger_sources([lt, rt], &[]);
        assert_eq!(gym.triggers(true, false, Idle), Digital);
        for hash in [0x296A_FCEA, 0xB291_5FE0, 0x597C_337F] {
            for source in [LEFT_TRIGGER, RIGHT_TRIGGER, LEFT_X, LEFT_Y] {
                let scan = |enabled, active| scan_trigger_sources([lt, rt, (source, hash, enabled, active)], &[]);
                assert_eq!(scan(false, true).triggers(true, false, Digital), Digital);
                assert_eq!(scan(true, false).triggers(true, false, Digital), Digital);
                let drill = scan(true, true);
                assert_eq!(drill.triggers(true, false, Digital), Drill);
                assert_eq!(drill.stick, (StickContext::Idle, None));
            }
            let unrelated = scan_trigger_sources([lt, rt, (RIGHT_X, hash, true, true)], &[2]);
            assert_eq!(unrelated.triggers(true, false, Idle), Digital);
            assert_eq!(unrelated.stick, (StickContext::Minigame, Some(2)));
        }
    }

    #[test]
    fn drill_confirmation_lasts_only_for_an_uninterrupted_on_foot_pair() {
        use TriggerContext::*;
        let lt = (LEFT_TRIGGER, HASH_SCRIPT_LT, true, true);
        let rt = (RIGHT_TRIGGER, HASH_SCRIPT_RT, true, true);
        let marker = (LEFT_Y, DRILL_SIGNATURE[0], true, true);
        let paired = scan_trigger_sources([lt, rt], &[]);
        let drill = scan_trigger_sources([marker, lt, rt], &[]);
        let confirmed = drill.triggers(true, false, Idle);
        assert_eq!(confirmed, Drill);
        assert_eq!(paired.triggers(true, false, confirmed), Drill);

        // Transient F10 or pause overlay preserves drill confirmation even when
        // the drill marker is absent while paused and on resume.
        let paused_empty = scan_trigger_sources([], &[]).triggers(true, true, confirmed);
        assert_eq!(paused_empty, Drill);
        assert_eq!(paired.triggers(true, false, paused_empty), Drill);
        // Leaving the world (or entering a seat) while paused still clears it,
        // as does resuming after the trigger pair has ended.
        assert_eq!(paired.triggers(false, true, confirmed), Idle);
        assert_eq!(scan_trigger_sources([marker, lt], &[]).triggers(true, false, paused_empty), Idle);

        for reset in [
            scan_trigger_sources([marker, lt], &[]).triggers(true, false, confirmed),
            scan_trigger_sources([marker, rt], &[]).triggers(true, false, confirmed),
            drill.triggers(false, false, confirmed),
        ] {
            assert_eq!(reset, Idle);
            assert_eq!(paired.triggers(true, false, reset), Digital);
        }
    }

    /// A pair found while a known right-stick minigame is also active is
    /// still found, and the stick context is the one found without it.
    #[test]
    fn a_known_minigame_before_the_pair_keeps_its_stick_context() {
        let lt = (LEFT_TRIGGER, HASH_SCRIPT_LT, true, true);
        let rt = (RIGHT_TRIGGER, HASH_SCRIPT_RT, true, true);
        let scan = scan_trigger_sources([(RIGHT_Y, 0, true, true), lt, rt], &[0]);
        assert_eq!(scan.stick, (StickContext::Minigame, Some(0)));
        assert!(scan.trigger_pair);
        assert_eq!(scan.triggers(true, false, TriggerContext::Idle), TriggerContext::Digital);
    }

    #[test]
    fn radio_context_only_suppresses_stick_in_a_vehicle() {
        use crate::vehicle::Seat;
        use StickContext::*;
        assert_eq!(StickContext::resolve(Radio as u8, || Seat::None), Minigame);
        for seat in [Seat::Driver, Seat::BoatDriver, Seat::AircraftPilot, Seat::Passenger] {
            assert_eq!(StickContext::resolve(Radio as u8, || seat), Radio);
        }
        assert_eq!(StickContext::resolve(Minigame as u8, || unreachable!()), Minigame);
        assert_eq!(StickContext::resolve(Idle as u8, || unreachable!()), Idle);
    }

    #[test]
    fn layout_scan_uses_active_single_pad_inputs_and_prefers_the_original_button() {
        #[repr(C)]
        struct Sources {
            capacity: u32,
            count: u32,
            entries: u64,
        }

        let entries: [[u32; 3]; 4] = [
            [0x3007, NO_SOURCE, 0], // Xbox X
            [0x3006, 0x300a, 0],   // A + L3 chord
            [RIGHT_X, NO_SOURCE, 0],
            [0x1020, NO_SOURCE, 0], // native KBM source
        ];
        let sources = Sources {
            capacity: 4,
            count: 4,
            entries: entries.as_ptr() as u64,
        };
        let base = 0x1_4000_0000;
        let mut mapping = [0u64; 9];
        mapping[0] = base + CLASS_PLAIN;
        mapping[2] = std::ptr::addr_of!(sources) as u64;
        let address = mapping.as_ptr() as u64;
        assert_eq!(unsafe { active_pad_sources(base, address, true) }, None);
        mapping[8] = 1 << 8; // active flag at +0x41
        let mask = unsafe { active_pad_sources(base, mapping.as_ptr() as u64, true) }.unwrap();
        assert_eq!(mask, 1 << 7);
        assert_eq!(choose_pad_source(mask, 5), Some(7));
        assert_eq!(choose_pad_source(mask | (1 << 5), 5), Some(5));
        assert_eq!(choose_pad_source(mask | (1 << 6), 5), None);
    }

    fn standard_without_reload() -> LayoutMasks {
        let mut masks = LayoutMasks::default();
        for (from, to) in [(6, 10), (10, 5), (7, 6)] {
            masks.include(LayoutTarget { source: from, specific: false }, 1 << to);
        }
        masks
    }

    #[test]
    fn standard_interaction_keeps_reload_and_crouch_distinct_when_reload_is_absent() {
        let layout = standard_without_reload().resolve(Some(Seat::None));
        assert_eq!([7, 5, 10, 6].map(|from| layout.source(from)), [6, 7, 5, 10]);
        let caps = beer_game::prompts::KeyCapLayout::foot(|from| layout.source(from));
        assert_eq!(caps.foot_label(7), Some(5), "X shows the reload key");
        assert_eq!(caps.foot_label(5), Some(10), "B shows the crouch key");
        assert_eq!(caps.foot_label(6), Some(7), "A shows the jump key");
    }

    #[test]
    fn standard_interaction_completes_unusable_reload_records() {
        let base = 0x1_4000_0000;
        let foot = Some(Seat::None);
        let st = EngineState {
            layout_seat: foot,
            layout_targets: ["INPUT_SPRINT", "INPUT_DUCK", "INPUT_JUMP", "INPUT_RELOAD"]
                .map(|name| layout_target(foot, joaat(name))).to_vec(),
            ..Default::default()
        };
        let mut controls = [[0u8; CONTROL_SIZE]; 4];
        let entries = [
            [0x300a, NO_SOURCE, 0],
            [0x3005, NO_SOURCE, 0],
            [0x3006, NO_SOURCE, 0],
            [0x3004, 0x3006, 0],
        ];
        let sets = entries.each_ref().map(|entry| [1u64 | (1 << 32), entry.as_ptr() as u64]);
        let mut mappings = [[0u64; 9]; 4];
        for (i, mapping) in mappings.iter_mut().enumerate() {
            controls[i][CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
            mapping[0] = base + CLASS_PLAIN;
            mapping[2] = sets[i].as_ptr() as u64;
            mapping[3] = i as u64;
            mapping[8] = 1 << 8;
        }
        let scan = |controls: &[[u8; CONTROL_SIZE]; 4], mappings: &[[u64; 9]; 4]| {
            let candidates = mappings.each_ref().map(|mapping| mapping.as_ptr() as u64);
            unsafe { read_layout(base, controls.len(), controls.as_ptr() as u64, &st, &candidates) }
        };
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (7, 6), (5, 7)]);
        assert_eq!(scan(&controls, &mappings), standard, "active chord");
        controls[3][CONTROL_FLAGS_OFFSET as usize] = 0;
        assert_eq!(scan(&controls, &mappings), standard, "active but disabled");
        controls[3][CONTROL_FLAGS_OFFSET as usize] = CONTROL_ENABLED_BIT;
        mappings[3][2] = 0;
        assert_eq!(scan(&controls, &mappings), standard, "unreadable source set");
        mappings[3][8] = 0;
        assert_eq!(scan(&controls, &mappings), standard, "no active reload");
    }

    #[test]
    fn standard_interaction_respects_other_assignments_and_contexts() {
        let foot = Some(Seat::None);
        for seat in [None, Some(Seat::Driver), Some(Seat::BoatDriver)] {
            assert_eq!(standard_without_reload().resolve(seat).source(5), 5);
        }
        let classic = PadLayout::default();
        let standard = PadLayout::with_routes(&[(6, 10), (10, 5), (7, 6), (5, 7)]);
        let mut masks = LayoutMasks::default();
        for &(_, source) in FOOT {
            masks.common[source as usize] = 1 << source;
        }
        assert_eq!(masks.resolve(foot), classic);
        for (source, mask, expected) in [
            (5, 0, standard),
            (5, 1 << 7, standard),
            (5, (1 << 7) | (1 << 6), standard), // only X is free
            (5, 1 << 5, classic),
            (5, 1 << 4, classic),
            (5, (1 << 4) | (1 << 6), classic),
            (11, 1 << 7, classic), // cover claims X
            (9, 1 << 8, classic),  // collides with literal LB
            (6, 1 << 4, classic),  // ambiguous sprint
            (4, (1 << 9) | (1 << 11), classic), // unrelated ambiguity
        ] {
            let mut masks = standard_without_reload();
            masks.include(LayoutTarget { source, specific: false }, mask);
            assert_eq!(masks.resolve(foot), expected, "source {source}, mask {mask:#x}");
        }
        for missing in [6, 7, 10] {
            let mut masks = standard_without_reload();
            masks.common[missing] = 0;
            assert_eq!(masks.resolve(foot), classic);
        }
    }

    #[test]
    fn every_primary_assignment_preserves_all_literal_and_remapped_destinations() {
        let mut masks = LayoutMasks::default();
        for mut combination in 0..5usize.pow(4) {
            for from in [5, 6, 7, 10] {
                masks.common[from] = [0, 1 << 5, 1 << 6, 1 << 7, 1 << 10][combination % 5];
                combination /= 5;
            }
            let layout = masks.resolve(Some(Seat::None));
            let mut actual = std::array::from_fn::<_, 16, _>(|from| layout.source(from as u8));
            actual.sort_unstable();
            assert_eq!(actual, std::array::from_fn(|i| i as u8));
        }
    }

    #[test]
    fn vehicle_layout_prefers_its_own_controls_and_never_leaks_into_foot_input() {
        let car = Some(Seat::Driver);
        let boat = Some(Seat::BoatDriver);
        let common = layout_target(car, joaat("INPUT_VEH_ACCELERATE")).unwrap();
        let specific = layout_target(car, joaat("INPUT_VEH_CAR_ACCELERATE")).unwrap();
        assert_eq!(layout_target(boat, joaat("INPUT_VEH_CAR_ACCELERATE")), None);
        assert_eq!(layout_target(car, joaat("INPUT_SPRINT")), None);
        assert_eq!(layout_target(None, joaat("INPUT_VEH_HORN")), None);
        let mut masks = LayoutMasks::default();
        masks.include(common, 1 << 5);
        assert_eq!(masks.resolve(car).source(12), 5);
        masks.include(specific, 1 << 7);
        masks.include(layout_target(car, joaat("INPUT_VEH_HORN")).unwrap(), 1 << 6);
        let active = masks.resolve(car);
        assert_eq!((active.source(12), active.source(10)), (7, 6));
        let packed = PadLayout::tag(Seat::Driver) | active.0;
        assert_eq!(PadLayout::for_seat(packed, Seat::Driver), active);
        assert_eq!(PadLayout::for_seat(packed, Seat::None), PadLayout::default());
        assert_eq!(PadLayout::for_seat(packed, Seat::BoatDriver), PadLayout::default());
        masks.include(specific, 1 << 8);
        assert_eq!(masks.resolve(car).source(12), 12, "ambiguous assignments stay literal");
    }
}
