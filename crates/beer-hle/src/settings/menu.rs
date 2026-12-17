//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `beer_gpu::overlay`.

use std::time::{Duration, Instant};

use beer_game::settings::{Page, Target, When};
use beer_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use crate::modules::gameinput::mnk;
use crate::vehicle::AutoCenterMode;

use super::{Pick, QUEUED, State, file, save_choice, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option even when the menu is closed.
pub const FIRST_PERSON: u32 = 0x200;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PAGES: [Page; 2] = [Page::Picture, Page::Untested];
const CONTROLS_PAGE: usize = 2;
const PAGE_COUNT: usize = 3;

const AIM_SENS_STEPS: &[f32] = &[
    0.0004, 0.0006, 0.0008, 0.0010, 0.0012, 0.0015, 0.0018, 0.0022, 0.0026, 0.0030, 0.0040, 0.0050,
    0.0060,
];

const STICK_SENS_STEPS: &[f32] = &[0.045, 0.075, 0.100, 0.135, 0.175, 0.220, 0.280, 0.350];

#[derive(Clone, Copy, Debug)]
enum ControlRow {
    KeyStyle,
    AimSensitivity,
    StickSensitivity,
    InvertY,
    SprintMode,
    KeyboardDriving,
    VehicleAutoCenter,
    NativeActions,
    WheelWeaponSwitch,
    WheelZoom,
    PromptStyle,
    Bind(usize),
    ResetDefaults,
}

/// The rows of the key style in use: the Simple style has its own keys and
/// none of the options that read a key by where the player is, but the wheel's.
fn control_rows() -> Vec<ControlRow> {
    let style = mnk::key_style();
    let smart = style == mnk::KeyStyle::Smart;
    let mut rows = vec![
        ControlRow::KeyStyle,
        ControlRow::AimSensitivity,
        ControlRow::StickSensitivity,
        ControlRow::InvertY,
    ];
    if smart {
        rows.extend([ControlRow::SprintMode, ControlRow::KeyboardDriving]);
    }
    rows.push(ControlRow::VehicleAutoCenter);
    if smart {
        rows.push(ControlRow::NativeActions);
    }
    rows.extend([ControlRow::WheelWeaponSwitch, ControlRow::WheelZoom]);
    rows.push(ControlRow::PromptStyle);
    for (i, meta) in mnk::CONTROLS.iter().enumerate() {
        if mnk::control_in_style(meta, style) {
            rows.push(ControlRow::Bind(i));
        }
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

fn key_style_text(style: mnk::KeyStyle) -> &'static str {
    match style {
        mnk::KeyStyle::Smart => "smart (Classic)",
        mnk::KeyStyle::Simple => "simple (pad buttons)",
    }
}

fn nearest_idx(steps: &[f32], cur: f32) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
        .map_or(0, |(i, _)| i)
}

#[derive(Clone, Copy, Debug)]
struct Rebind {
    control_idx: usize,
    /// Wait for the Enter/A press that started rebinding to be released first.
    wait_release: bool,
}

/// A key caught for a row that another row read everywhere also has: shown,
/// and bound only once A/Enter says so (B/Esc leaves both rows as they were).
#[derive(Clone, Debug)]
struct PendingBind {
    control_idx: usize,
    vk: u8,
    /// The labels of the rows the key is also on.
    others: Vec<&'static str>,
}

/// The prompt style the launcher's Input fixes through BEER_PROMPTS, read
/// at the start as the run does (bindings.ini's Prompts is then unused).
fn prompts_fixed() -> Option<&'static str> {
    let value = std::env::var("BEER_PROMPTS").ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "xbox" | "none" => Some("xbox"),
        "playstation" | "ps" | "dualsense" => Some("playstation"),
        "keys" | "keycaps" | "keyboard" | "kb" => Some("keys"),
        "auto" => Some("auto"),
        _ => None,
    }
}

/// Binds `vk` to `meta`'s row and says how it went.
fn bind_note(meta: mnk::ControlMeta, vk: u8) -> String {
    let name = mnk::vk_name(vk);
    match mnk::set_binding(meta.key, Some(vk)) {
        Ok(path) => format!(
            "Bound {} -> {name} ({}).",
            meta.label,
            path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
        ),
        Err(e) => format!("Could not bind {} -> {name} ({e}).", meta.label),
    }
}

/// The line that names a caught key's other rows.
fn conflict_text(vk: u8, others: &[&str]) -> String {
    // Two names at most, so the line and its question fit the panel's two rows.
    let named = match others {
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
        [] => "another row".to_owned(),
    };
    format!("{} is also on {named}: one press does both.", mnk::vk_name(vk))
}

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default on settings pages).
    edit: Option<usize>,
    /// While listening for a key or Mouse1..Mouse5 click to rebind.
    rebind: Option<Rebind>,
    /// Swallow keys until all keys are released after a rebind finishes.
    rebind_swallow: bool,
    /// A caught key that is in use elsewhere, waiting for A/Enter or B/Esc.
    confirm_bind: Option<PendingBind>,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed (when), and the title gets nothing until all is let go, or
    /// for [`SWALLOW_AT_MOST`] at most.
    swallow: Option<Instant>,
    /// A line for the next panel (status / feedback note).
    note: Option<String>,
    /// The cursor is on the Exit row at the top of every page.
    exit: bool,
    /// A/Enter was pressed on it once: the next press ends the game.
    exit_armed: bool,
}

/// Up or Down from option `at` of `len`: the option it lands on, or `None`
/// for the Exit row above the first (the list wraps through it).
fn step(at: usize, len: usize, up: bool) -> Option<usize> {
    match (up, at) {
        (true, 0) => None,
        (true, _) => Some(at - 1),
        (false, _) if at + 1 >= len => None,
        (false, _) => Some(at + 1),
    }
}

/// How many options page `page` lists.
fn page_len(s: &State, page: usize) -> usize {
    if page == CONTROLS_PAGE { control_rows().len() } else { on_page(s, page).len() }
}

/// Moves the cursor of the page shown by Up (`up`) or Down from option `at`.
fn move_cursor(s: &mut State, at: usize, up: bool) {
    let page = s.menu.page;
    match step(at, page_len(s, page), up) {
        Some(to) => s.menu.cursor[page] = to,
        None => {
            s.menu.exit = true;
            s.menu.cursor[page] = 0;
            s.menu.top[page] = 0;
        }
    }
}

/// The Exit row: A/Enter twice ends the game the way Alt+F4 does
/// (`lifecycle::end_title`); anything else in between cancels.
fn act_on_exit(s: &mut State, act: u32) {
    let armed = std::mem::take(&mut s.menu.exit_armed);
    s.menu.note = None;
    let page = s.menu.page;
    if act & UP != 0 {
        s.menu.exit = false;
        let n = page_len(s, page);
        s.menu.cursor[page] = n.saturating_sub(1);
        s.menu.top[page] = n.saturating_sub(VISIBLE);
    } else if act & DOWN != 0 {
        s.menu.exit = false;
        s.menu.cursor[page] = 0;
        s.menu.top[page] = 0;
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if armed {
            close(s);
            println!("settings       menu: exit game");
            crate::modules::lifecycle::end_title("exit from the settings menu", Box::new(|| {}));
        } else {
            s.menu.exit_armed = true;
        }
    } else if act & BACK != 0 && !armed {
        close(s);
    }
}

/// The Exit row, first under the title bar on every page.
fn exit_row(s: &State) -> Row {
    if !s.menu.exit {
        return row(Band::Plain, vec![span(LABEL_AT, "Exit game", Tone::Text), span(WHEN_AT, "Alt+F4", Tone::Dim)]);
    }
    let value = if s.menu.exit_armed { "Press A / Enter again" } else { "A / Enter" };
    row(
        Band::Selected,
        vec![
            span(LABEL_AT, "Exit game", Tone::Heading),
            span(VALUE_AT, value, if s.menu.exit_armed { Tone::Later } else { Tone::Value }),
            span(WHEN_AT, "Alt+F4", Tone::Dim),
        ],
    )
}

const EXIT_ABOUT: &str = "Closes the game, the same as Alt+F4 or the window's close button.";
const EXIT_EFFECT: &str = "Press A / Enter, then once more to confirm. Anything else cancels.";
const EXIT_HINTS: &str = "Up/Down move   A/Enter exit (asks twice)   B/Esc close   F10 hide";

/// The options of settings page `page`, by index into the state's: not one given
/// at the launch alone.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == PAGES[page] && !s.opts[i].def.at_launch() && !s.opts[i].def.ini_only())
        .filter(|&i| shown(s.opts[i].def))
        .collect()
}

/// Whether F10 lists an option: the HDR tone mapper only with HDR output on.
fn shown(def: &beer_game::settings::Setting) -> bool {
    def.target != Target::HdrTonemap || beer_gpu::hdr::hdr_enabled()
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Hide Native when the active profile, output or backend cannot use it.
/// Recheck on confirmation too, in case the backend changed while editing.
fn hidden(def: &beer_game::settings::Setting, index: usize) -> bool {
    matches!(def.target, Target::UpscalerScale)
        && pick(index).is_some_and(|i| def.choices[i].value == 1.0)
        && !beer_gpu::dlss::native_available()
}

/// The next choice from `from` by `step` (1 or `n - 1`) of `n`, past those
/// the menu leaves out.
fn step_choice(def: &beer_game::settings::Setting, from: usize, step: usize, n: usize) -> usize {
    let mut at = from;
    for _ in 0..n {
        at = (at + step) % n;
        if !hidden(def, at) {
            break;
        }
    }
    at
}

/// Whether the menu is open (it has the input).
pub fn is_open() -> bool {
    state().as_ref().is_some_and(|s| s.menu.open)
}

/// The menu's share of a poll of the input (without raw keyboard keys).
pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

/// The menu's share of a poll of the input: `held` actions, `anything` pressed,
/// and `raw_vks` (currently held keyboard virtual keys for live key rebinding).
/// Returns true if the title is to get no input from this poll.
pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };

    // While listening for a rebind, capture the next keyboard key or Mouse1..Mouse5 click.
    if s.menu.open
        && let Some(mut rb) = s.menu.rebind
    {
        if rb.wait_release {
            mnk::set_capturing_rebind(false);
            let _ = mnk::take_rebind_mouse_vk();
            if (held & CONFIRM) == 0 && raw_vks.is_empty() {
                rb.wait_release = false;
                s.menu.rebind = Some(rb);
                mnk::set_capturing_rebind(true);
            }
            s.menu.held = held;
            return true;
        }
        let is_modifier = |vk: u8| matches!(vk, 0x10..=0x12 | 0xA0..=0xA5);
        let key_vk = mnk::take_rebind_mouse_vk()
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0 && !is_modifier(vk)))
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0));
        // A pad has no key to send: its B cancels and the chord closes, as
        // Esc and F10 do. With no key held these can only come from a pad.
        let pad_pressed = held & !s.menu.held;
        if key_vk.is_none() && raw_vks.is_empty() && pad_pressed & (BACK | TOGGLE) != 0 {
            mnk::set_capturing_rebind(false);
            let _ = mnk::take_rebind_mouse_vk();
            if pad_pressed & TOGGLE != 0 {
                close(s);
            } else {
                s.menu.rebind = None;
                s.menu.rebind_swallow = true;
                s.menu.note = Some("Rebind cancelled.".to_owned());
                show(s);
            }
            s.menu.held = held;
            return true;
        }
        if let Some(vk) = key_vk {
            mnk::set_capturing_rebind(false);
            if vk == 0x79 /* VK_F10 */ {
                close(s);
                s.menu.held = held;
                return true;
            }
            s.menu.rebind = None;
            s.menu.rebind_swallow = true;
            let meta = mnk::CONTROLS[rb.control_idx];
            if vk == 0x1B /* Esc */ {
                s.menu.note = Some("Rebind cancelled.".to_owned());
            } else if vk == 0x2E /* Delete */ {
                s.menu.note = Some(match mnk::set_binding(meta.key, None) {
                    Ok(path) => format!(
                        "Cleared {} (saved {}).",
                        meta.label,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Cleared {}, could not save ({e}).", meta.label),
                });
            } else {
                // A key another row read everywhere has is shown first, never
                // bound over it unasked.
                let others = mnk::binding_conflicts(meta.key, vk);
                if others.is_empty() {
                    s.menu.note = Some(bind_note(meta, vk));
                } else {
                    s.menu.note = None;
                    s.menu.confirm_bind = Some(PendingBind { control_idx: rb.control_idx, vk, others });
                }
            }
            show(s);
        }
        s.menu.held = held;
        return true;
    }

    if s.menu.open && s.menu.rebind_swallow {
        let _ = mnk::take_rebind_mouse_vk();
        if raw_vks.is_empty() && held == 0 {
            s.menu.rebind_swallow = false;
        }
        s.menu.held = held;
        return true;
    }

    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        // A value the environment fixes is not changed here, as with Enter.
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                if s.menu.open {
                    s.menu.note = Some(format!(
                        "Fixed by {var} in the environment: not changed here."
                    ));
                }
            }
            None => change(s, o, Some(usize::from(!crate::firstperson::on()))),
        }
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.swallow = None;
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if swallowing(s.menu.swallow, anything, Instant::now()) {
            return true;
        }
        s.menu.swallow = None;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn close(s: &mut State) {
    mnk::set_capturing_rebind(false);
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_swallow = false;
    s.menu.confirm_bind = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.exit = false;
    s.menu.exit_armed = false;
    s.menu.swallow = Some(Instant::now());
    overlay::hide();
}

/// The longest the title gets nothing after the menu closes. The press that
/// closed it is let go well within it; a key the host reports held that no
/// one holds must not keep the title's input away until the focus leaves.
/// A key or button held since the menu had the input stays kept from the
/// title past this until let go (`gameinput`'s `HeldOver`).
const SWALLOW_AT_MOST: Duration = Duration::from_secs(1);

/// Whether the title still gets nothing from a poll: the menu closed at
/// `closed`, `anything` pressed in the poll.
fn swallowing(closed: Option<Instant>, anything: bool, now: Instant) -> bool {
    closed.is_some_and(|at| anything && now.saturating_duration_since(at) < SWALLOW_AT_MOST)
}

#[test]
fn the_title_gets_its_input_back_after_the_menu_closes() {
    let closed = Instant::now();
    let soon = closed + Duration::from_millis(200);
    // The press that closed it, still held: nothing for the title.
    assert!(swallowing(Some(closed), true, soon));
    // All let go: the title has its input again.
    assert!(!swallowing(Some(closed), false, soon));
    // Something reported held for good: the title has it again after a second.
    assert!(!swallowing(Some(closed), true, closed + SWALLOW_AT_MOST));
    // Open, or never closed: nothing to swallow.
    assert!(!swallowing(None, true, soon));
}

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::KeyStyle => mnk::KeyStyle::ALL.len(),
        ControlRow::AimSensitivity => AIM_SENS_STEPS.len(),
        ControlRow::StickSensitivity => STICK_SENS_STEPS.len(),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch
        | ControlRow::WheelZoom => 2,
        ControlRow::SprintMode => mnk::SprintMode::ALL.len(),
        ControlRow::VehicleAutoCenter => 3,
        ControlRow::PromptStyle => mnk::PromptMode::ALL.len(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_current_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::KeyStyle => mnk::KeyStyle::ALL
            .iter()
            .position(|&style| style == mnk::key_style())
            .unwrap_or(0),
        ControlRow::AimSensitivity => nearest_idx(AIM_SENS_STEPS, mnk::aim_sensitivity()),
        ControlRow::StickSensitivity => nearest_idx(STICK_SENS_STEPS, mnk::stick_sensitivity()),
        ControlRow::InvertY => usize::from(mnk::invert_y()),
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .iter()
            .position(|&m| m == mnk::sprint_mode())
            .unwrap_or(0),
        ControlRow::KeyboardDriving => usize::from(mnk::keyboard_driving_setting()),
        ControlRow::VehicleAutoCenter => match mnk::vehicle_auto_center_mode() {
            AutoCenterMode::Off => 0,
            AutoCenterMode::Auto => 1,
            AutoCenterMode::On => 2,
        },
        ControlRow::NativeActions => usize::from(mnk::native_actions_enabled()),
        ControlRow::WheelWeaponSwitch => usize::from(mnk::wheel_weapon_switch_enabled()),
        ControlRow::WheelZoom => usize::from(mnk::wheel_zoom_enabled()),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .iter()
            .position(|&m| m == mnk::prompt_mode())
            .unwrap_or(0),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_choice_text(row: ControlRow, idx: usize) -> String {
    match row {
        ControlRow::KeyStyle => {
            key_style_text(mnk::KeyStyle::ALL.get(idx).copied().unwrap_or_default()).to_owned()
        }
        ControlRow::AimSensitivity => {
            format!("{:.4}", AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)])
        }
        ControlRow::StickSensitivity => {
            format!("{:.3}", STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)])
        }
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::WheelWeaponSwitch
        | ControlRow::WheelZoom => {
            if idx != 0 { "on" } else { "off" }.to_owned()
        }
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::VehicleAutoCenter => match idx {
            0 => "off",
            1 => "auto (1.5s)",
            _ => "on",
        }
        .to_owned(),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::Bind(_) | ControlRow::ResetDefaults => String::new(),
    }
}

fn apply_control_choice(s: &mut State, row: ControlRow, idx: usize) {
    let file_label = |p: &std::path::Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bindings.ini")
            .to_owned()
    };
    let res = match row {
        ControlRow::KeyStyle => {
            let style = mnk::KeyStyle::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_key_style(style)
                .map(|p| format!("KeyStyle -> {} ({})", style.as_str(), file_label(&p)))
        }
        ControlRow::AimSensitivity => {
            let v = AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)];
            mnk::set_aim_sensitivity(v).map(|p| format!("AimSensitivity -> {v:.4} ({})", file_label(&p)))
        }
        ControlRow::StickSensitivity => {
            let v = STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)];
            mnk::set_stick_sensitivity(v).map(|p| format!("Sensitivity -> {v:.3} ({})", file_label(&p)))
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mnk::set_invert_y(on).map(|p| {
                format!("InvertY -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::SprintMode => {
            let mode = mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_sprint_mode(mode)
                .map(|p| format!("SprintMode -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mnk::set_keyboard_driving(on).map(|p| {
                format!("KeyboardDriving -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => AutoCenterMode::Off,
                1 => AutoCenterMode::Auto,
                _ => AutoCenterMode::On,
            };
            mnk::set_vehicle_auto_center_mode(mode)
                .map(|p| format!("VehicleAutoCenter -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::NativeActions => {
            let on = idx != 0;
            mnk::set_native_actions_enabled(on).map(|p| {
                format!("NativeActions -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::WheelWeaponSwitch => {
            let on = idx != 0;
            mnk::set_wheel_weapon_switch_enabled(on).map(|p| {
                format!(
                    "WheelWeaponSwitch -> {} ({})",
                    if on { "on" } else { "off" },
                    file_label(&p)
                )
            })
        }
        ControlRow::WheelZoom => {
            let on = idx != 0;
            mnk::set_wheel_zoom_enabled(on).map(|p| {
                format!("WheelZoom -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::PromptStyle => {
            let mode = mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_prompt_mode(mode).map(|p| {
                format!("Prompts -> {} (next start, {})", mode.as_str(), file_label(&p))
            })
        }
        ControlRow::Bind(_) | ControlRow::ResetDefaults => return,
    };
    s.menu.note = Some(match res {
        Ok(msg) => msg,
        Err(e) => format!("Could not save bindings.ini ({e})."),
    });
}

fn act_on_controls(s: &mut State, act: u32) {
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let Some(&row) = list.get(at) else { return };
    if let Some(p) = s.menu.confirm_bind.take() {
        let meta = mnk::CONTROLS[p.control_idx];
        if act & CONFIRM != 0 {
            s.menu.note = Some(bind_note(meta, p.vk));
        } else if act & BACK != 0 {
            s.menu.note = Some(format!("{} not bound to {}; nothing changed.", mnk::vk_name(p.vk), meta.label));
        } else {
            s.menu.confirm_bind = Some(p);
        }
        return;
    }
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        let n = control_choice_count(row).max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_choice(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & (UP | DOWN) != 0 {
        move_cursor(s, at, act & UP != 0);
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if !mnk::enabled() {
            s.menu.note = Some("Mouse & Keyboard inactive (check Enabled=1 or bindings.ini syntax).".to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true });
                return;
            }
            ControlRow::ResetDefaults => {
                s.menu.note = Some(match mnk::reset_defaults() {
                    Ok(p) => format!(
                        "Reset controls to defaults ({}).",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not reset bindings.ini ({e})."),
                });
            }
            ControlRow::PromptStyle if prompts_fixed().is_some() => {
                s.menu.note = Some("Fixed by BEER_PROMPTS in the environment: not changed here.".to_owned());
            }
            _ => s.menu.edit = Some(control_current_idx(row)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on(s: &mut State, act: u32) {
    if s.menu.exit {
        act_on_exit(s, act);
        return;
    }
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        let def = s.opts[o].def;
        let n = def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some(step_choice(def, e, n - 1, n));
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some(step_choice(def, e, 1, n));
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            if !hidden(def, e) {
                change(s, o, pick(e));
            }
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & (UP | DOWN) != 0 {
        move_cursor(s, at, act & UP != 0);
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(format!(
                    "Fixed by {var} in the environment: not changed here."
                ))
            }
            None => {
                let opt = &s.opts[o];
                let current = index(opt.wanted);
                // A saved Native may have come from a different profile.
                // Open on the effective choice without overwriting the file.
                s.menu.edit = Some(if hidden(opt.def, current) {
                    index(opt.def.choices.iter().position(|c| c.text == "quality"))
                } else {
                    current
                });
            }
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    let text = to.map_or("default", |i| def.choices[i].text);
    if let Err(e) = save_choice(&s.path, &mut s.file, def, text) {
        // The choice stays unapplied until the save succeeds, so a retry
        // stays possible and the file never loses what others wrote.
        s.menu.note = Some("Could not save settings.ini. Check file access and try again.".into());
        tracing::warn!(%e, "settings: menu choice not saved");
        return;
    }
    let saved = format!("written to {}", s.path.display());
    let opt = &mut s.opts[o];
    opt.wanted = to;
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
    if def.target == Target::NeuralRendering && to.is_some_and(|i| def.choices[i].value != 0.0) {
        s.menu.note = Some(NEURAL_RENDERING_NOTE.to_owned());
    }
}

/// Shown when DLSS 5 is turned on in F10: it works the card hard, and F9
/// shows the card's temperature and power while it runs.
const NEURAL_RENDERING_NOTE: &str = "DLSS 5 works the card hard: F9 shows its heat. Off if it stays at 83 C+.";

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

fn title_bar(page: usize) -> Row {
    let mut title = vec![span(1, "Beer", Tone::Value), span(7, "Settings", Tone::Heading)];
    let mut column = 42;
    for (i, name) in ["Picture", "Untested", "Controls"].iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 1;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

fn control_row_view(r: ControlRow) -> (&'static str, String, &'static str, &'static str) {
    match r {
        ControlRow::KeyStyle => (
            "Key style",
            key_style_text(mnk::key_style()).to_owned(),
            "now",
            "smart: keys by where you are (car, boat, aircraft), for the game's Classic preset. simple: each key is one pad button, on any preset.",
        ),
        ControlRow::AimSensitivity => (
            "Aim sensitivity",
            format!("{:.4}", mnk::aim_sensitivity()),
            "now",
            "1:1 native mouse sensitivity (rad/count). Hotkeys: [ / ] adjust live.",
        ),
        ControlRow::StickSensitivity => (
            "Stick sensitivity",
            format!("{:.3}", mnk::stick_sensitivity()),
            "now",
            "Mouse-to-right-stick speed (used on weapon wheel and Alt RightStickMouse).",
        ),
        ControlRow::InvertY => (
            "Invert Y",
            if mnk::invert_y() { "on" } else { "off" }.to_owned(),
            "now",
            "Invert vertical 1:1 mouse aiming.",
        ),
        ControlRow::SprintMode => (
            "Sprint mode",
            mnk::sprint_mode().as_str().to_owned(),
            "now",
            "Optional Auto-Sprint mode: tap (auto-tap A), holda (hold A), click/hold (LS for Standard FPS).",
        ),
        ControlRow::KeyboardDriving => (
            "Keyboard driving",
            if mnk::keyboard_driving_setting() { "on" } else { "off" }.to_owned(),
            "now",
            "W/S gas/brake, Shift/Ctrl lean, Space handbrake (boats keep jump), Q/E aircraft yaw. F5 toggles.",
        ),
        ControlRow::VehicleAutoCenter => (
            "Vehicle auto-center",
            match mnk::vehicle_auto_center_mode() {
                AutoCenterMode::Off => "off",
                AutoCenterMode::Auto => "auto (1.5s)",
                AutoCenterMode::On => "on",
            }
            .to_owned(),
            if crate::vehicle::auto_center_hook_active() { "now" } else { "next start" },
            "Vehicle follow camera: auto (1.5s mouse hold), off (never), or on (stock). F8 cycles live.",
        ),
        ControlRow::NativeActions => (
            "Native PC actions",
            if mnk::native_actions_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "The game's native controls: wheel weapon switch, H headlights, G quick-throw, X shoulder, Ctrl dive, RMB car aim.",
        ),
        ControlRow::WheelWeaponSwitch => (
            "Wheel weapon switch",
            if mnk::wheel_weapon_switch_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Scroll wheel cycles weapons on foot and items inside Weapon Wheel (Map zoom and Menus unaffected).",
        ),
        ControlRow::WheelZoom => (
            "Wheel scope zoom",
            if mnk::wheel_zoom_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Through a scope the scroll wheel zooms (up in, down out) and the weapon stays.",
        ),
        ControlRow::PromptStyle => match prompts_fixed() {
            Some(style) => (
                "Button prompts",
                style.to_owned(),
                "launcher",
                "Set by Input in the launcher (BEER_PROMPTS); change it there.",
            ),
            None => (
                "Button prompts",
                mnk::prompt_mode().as_str().to_owned(),
                "next start",
                "On-screen icon style: auto (PC key caps with bindings.ini), keys, xbox, or playstation.",
            ),
        },
        ControlRow::Bind(i) => {
            let m = mnk::CONTROLS[i];
            (m.label, mnk::format_binding(m.key), "rebind", m.about)
        }
        ControlRow::ResetDefaults => (
            "Reset controls to defaults",
            "press Enter".to_owned(),
            "now",
            "Restore all default Mouse & Keyboard settings and bindings in bindings.ini.",
        ),
    }
}

fn show_controls(s: &State) {
    let list = control_rows();
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];
    let mut rows = Vec::new();
    rows.push(title_bar(CONTROLS_PAGE));
    rows.push(exit_row(s));
    rows.push(row(
        Band::Plain,
        vec![
            span(
                1,
                match mnk::key_style() {
                    mnk::KeyStyle::Smart => "Live Mouse & Keyboard (set in-game Controls preset to Classic).",
                    mnk::KeyStyle::Simple => "Live Mouse & Keyboard (simple keys: any in-game Controls preset).",
                },
                Tone::Dim,
            ),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = !s.menu.exit && top + slot == at;
        let (label, value, when, _) = control_row_view(item);
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        // A row with a key another row read everywhere also has.
        let clash = matches!(item, ControlRow::Bind(i) if !mnk::row_conflicts(mnk::CONTROLS[i].key).is_empty());
        let (when, when_tone) = match when {
            "rebind" if clash => ("conflict", Tone::Later),
            "next start" => (when, Tone::Later),
            "rebind" | "launcher" => (when, Tone::Dim),
            _ => (when, Tone::Now),
        };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        if let Some(p) = s.menu.confirm_bind.as_ref().filter(|_| selected) {
            spans.push(span(VALUE_AT, format!("{}? in use", mnk::vk_name(p.vk)), Tone::Later));
            spans.push(span(WHEN_AT, "confirm", Tone::Later));
        } else if selected && s.menu.rebind.is_some() {
            spans.push(span(VALUE_AT, "[ Press key... ]", Tone::Later));
            spans.push(span(WHEN_AT, "listening", Tone::Later));
        } else if clash && s.menu.edit.is_none() {
            spans.push(span(VALUE_AT, value, Tone::Later));
            spans.push(span(WHEN_AT, when, when_tone));
        } else if let Some(e) = s.menu.edit.filter(|_| selected) {
            spans.push(span(VALUE_AT, format!("< {} >", control_choice_text(item, e)), Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        } else {
            spans.push(span(VALUE_AT, value, Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        }
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }

    rows.push(rule());
    let about_text = if s.menu.exit { EXIT_ABOUT } else { list.get(at).map_or("", |&item| control_row_view(item).3) };
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let effect_text = if s.menu.exit {
        EXIT_EFFECT.to_owned()
    } else if let Some(p) = &s.menu.confirm_bind {
        format!("{} A/Enter binds it here too; B/Esc cancels.", conflict_text(p.vk, &p.others))
    } else if s.menu.rebind.is_some() {
        "Press any keyboard key or Mouse1..Mouse5 to bind. Esc or B cancels; Delete clears.".to_owned()
    } else if let Some(ControlRow::Bind(i)) = list.get(at).copied() {
        format!(
            "Default: {}. Applies immediately (key icons at the next start) and saves to bindings.ini.",
            mnk::CONTROLS[i].default_text
        )
    } else {
        "Applies immediately and saves to bindings.ini. Hotkeys: F5 on-foot, F6 cursor, F8 auto-center, [/] sens.".to_owned()
    };
    let mut effect = wrap(&effect_text, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(
            Band::Plain,
            vec![span(
                1,
                line,
                if s.menu.rebind.is_some() || s.menu.confirm_bind.is_some() { Tone::Later } else { Tone::Now },
            )],
        ));
    }

    // The selected row's conflicts, else the file in use.
    let clashes = match list.get(at) {
        Some(&ControlRow::Bind(i)) if !s.menu.exit => mnk::row_conflicts(mnk::CONTROLS[i].key),
        _ => Vec::new(),
    };
    let status = s.menu.note.clone().unwrap_or_else(|| match (clashes.first(), mnk::bindings_path()) {
        (Some((vk, others)), _) => conflict_text(*vk, others),
        (None, Some(p)) => format!("File: {}", p.display()),
        (None, None) => "Inactive: Mouse & Keyboard disabled (BEER_MNK=0, Enabled=0, or invalid bindings.ini).".to_owned(),
    });
    let max_status = (COLUMNS - 2) as usize;
    let status = if status.chars().count() > max_status {
        let tail: String = status
            .chars()
            .rev()
            .take(max_status - 3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{tail}")
    } else {
        status
    };
    rows.push(row(Band::Plain, vec![span(1, status, Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.exit {
        EXIT_HINTS
    } else if s.menu.confirm_bind.is_some() {
        "A/Enter bind anyway   B/Esc cancel   F10 hide"
    } else if s.menu.rebind.is_some() {
        "Press key or Mouse1-5   Esc cancel   Delete clear"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter edit/rebind  Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel { columns: COLUMNS, rows });
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        show_controls(s);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_bar(page));
    rows.push(exit_row(s));
    let about_page = match PAGES[page] {
        Page::Picture => "Read in the title's code.",
        Page::Untested => "Read by the title; their effect on this host is not known.",
    };
    // On the first page, what limits the frames as of the last second
    // (`beer_gpu::overlay::advisor`), as the menu opened or last changed.
    let (about_page, about_tone) = match beer_gpu::overlay::advisor::status().filter(|_| page == 0) {
        Some(limiter) => (limiter, Tone::Value),
        None => (about_page.to_owned(), Tone::Dim),
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, about_tone),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = !s.menu.exit && top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).filter(|_| !s.menu.exit).map(|&o| &s.opts[o]);
    let about_text = if s.menu.exit { EXIT_ABOUT } else { selected.map_or("", |o| o.def.about) };
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                if o.def.target == Target::UpscalerScale {
                    super::ours_status(o.def.target)
                } else {
                    String::new()
                },
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when(when), tone, running)
            }
        },
        None if s.menu.exit => (EXIT_EFFECT.to_owned(), Tone::Now, String::new()),
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.exit {
        EXIT_HINTS
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter change   B/Esc close   F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Exit row sits above the first option: Up from the first and Down
    /// from the last land on it; every other step moves by one.
    #[test]
    fn the_exit_row_is_above_the_first_option() {
        assert_eq!(step(0, 5, true), None);
        assert_eq!(step(4, 5, false), None);
        assert_eq!(step(2, 5, true), Some(1));
        assert_eq!(step(2, 5, false), Some(3));
        assert_eq!(step(0, 1, false), None);
        for text in [EXIT_ABOUT, EXIT_EFFECT, EXIT_HINTS] {
            assert!(text.len() <= usize::from(COLUMNS - 2), "{text}");
        }
    }

    /// A caught key in use elsewhere is named with its rows, and the question
    /// with it fits the panel's two rows of effect text whatever the rows.
    #[test]
    fn a_key_in_use_is_named_and_its_question_fits() {
        let longest: Vec<&str> = {
            let mut labels: Vec<&str> = mnk::CONTROLS.iter().map(|m| m.label).collect();
            labels.sort_by_key(|l| std::cmp::Reverse(l.len()));
            labels
        };
        for n in 1..=4 {
            let text = conflict_text(0x20, &longest[..n]);
            assert!(text.starts_with("Space is also on "), "{text}");
            let question = format!("{text} A/Enter binds it here too; B/Esc cancels.");
            assert!(wrap(&question, (COLUMNS - 2) as usize).len() <= EFFECT_ROWS, "{question}");
        }
        assert_eq!(
            conflict_text(0x20, &["Jump / Melee (X)"]),
            "Space is also on Jump / Melee (X): one press does both."
        );
        assert!(conflict_text(b'Q', &["a", "b", "c", "d"]).contains("a, b and 2 more"));
    }

    /// The HDR tone mapper: listed only with HDR on, its help whole in the panel, and
    /// a change waits for the next start while its shaders are not in the run.
    #[test]
    fn the_hdr_tone_mapper_is_listed_only_with_hdr_and_waits_for_a_start() {
        let def = beer_game::settings::SETTINGS.iter().find(|s| s.key == "hdr_tonemap").unwrap();
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
        // No `BEER_HDR` and no settings file in the tests: HDR is off.
        assert!(!beer_gpu::hdr::hdr_enabled());
        assert!(!shown(def));
        assert!(SETTINGS_SHOWN.iter().all(|key| shown(beer_game::settings::SETTINGS.iter().find(|s| s.key == *key).unwrap())));
        let opt = super::super::Opt { def, wanted: Some(2), running: Some(2), queued: None, title: None, env: None };
        assert!(matches!(opt.when(true), When::Start(_)));
        assert_eq!(opt.text(None), "default (off)");
    }

    /// Options listed whatever the output.
    const SETTINGS_SHOWN: [&str; 3] = ["hdr", "frame_rate", "resolution"];

    /// The screen effects' help texts carry their warnings: each is shown whole in the
    /// panel's rows for it, and each label fits before the value's column.
    #[test]
    fn the_screen_effects_help_fits_the_panel() {
        for key in ["depth_of_field", "vignette", "aim_vignette", "dark_edges", "heat_haze"] {
            let def = beer_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
            let about = wrap(def.about, (COLUMNS - 2) as usize);
            assert!(about.len() <= ABOUT_ROWS, "{key}: {about:?}");
            assert!(def.about.starts_with("Experimental"), "{key}");
            assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT), "{key}");
        }
    }

    /// The launcher's file and the F10 menu agree on neural rendering: the
    /// launcher's choices are read, both rows sit on the picture page and
    /// fit it, a change takes effect at once and is saved without losing
    /// the rest of the file, and going back to default turns it off.
    #[test]
    fn neural_rendering_round_trips_launcher_and_f10_choices() {
        use beer_gpu::dlss::nr;
        let find = |target| beer_game::settings::SETTINGS.iter().find(|s| s.target == target).unwrap();
        let path = std::env::temp_dir().join(format!("beer-nr-menu-{}.ini", std::process::id()));
        let launcher = "[picture]\nneural_rendering = off\nneural_rendering_scale = ultra quality\n; keep\n";
        std::fs::write(&path, launcher).unwrap();
        let file = file::File::parse(launcher);
        let opt = |target, text| {
            let def = find(target);
            let pick = super::super::parse(def, text).unwrap();
            super::super::Opt { def, wanted: pick, running: pick, queued: None, title: None, env: None }
        };
        let mut s = State {
            path: path.clone(),
            file,
            opts: vec![
                opt(Target::NeuralRendering, "off"),
                opt(Target::NeuralRenderingScale, "ultra quality"),
            ],
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let (on, scale) = (0, 1);
        for index in [on, scale] {
            let opt = &s.opts[index];
            assert!(on_page(&s, 0).contains(&index));
            assert!(wrap(opt.def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS, "{}", opt.def.key);
            assert!(opt.def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
            assert_eq!(opt.when(false), When::Now);
            super::super::ours(opt.def.target, opt.written());
        }
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 0.77);
        change(&mut s, on, Some(1));
        change(&mut s, scale, Some(4));
        assert!(nr::asked());
        assert_eq!(nr::scale(), 0.5);
        assert!(nr::status().chars().count() <= usize::from(COLUMNS - 2));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("; keep"));
        assert!(saved.contains("neural_rendering = on"));
        assert!(saved.contains("neural_rendering_scale = performance"));
        change(&mut s, on, None);
        change(&mut s, scale, None);
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 1.0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_limiter_line_ends_before_the_page_count() {
        assert!(beer_gpu::overlay::advisor::SENTENCE_MOST < usize::from(WHEN_AT + 6 - 1));
    }

    #[test]
    fn the_dlss_5_note_fits_one_row() {
        assert!(NEURAL_RENDERING_NOTE.chars().count() <= usize::from(COLUMNS - 2));
    }

    /// The color tint is the first row of the first page, on by default, changes at once
    /// (the value the hook before the title takes its color temperature reads), is saved
    /// without losing the rest of the file, and says when it cannot work.
    #[test]
    fn the_color_filter_is_the_first_row_and_changes_at_once() {
        let _one = crate::timecycle::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!("beer-color-filter-menu-{}.ini", std::process::id()));
        let contents = "[picture]\ncolor_filter = default\n; keep\n";
        std::fs::write(&path, contents).unwrap();
        let mut s = State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts: beer_game::settings::SETTINGS
                .iter()
                .map(|def| super::super::Opt { def, wanted: None, running: None, queued: None, title: None, env: None })
                .collect(),
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let first = on_page(&s, 0)[0];
        let def = s.opts[first].def;
        assert_eq!(def.key, "color_filter");
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
        assert_eq!(s.opts[first].when(false), When::Now);
        assert_eq!(s.opts[first].text(None), "default (on)");
        crate::timecycle::set_color_filter(false);
        super::super::ours(def.target, s.opts[first].written());
        assert!(!crate::timecycle::held());
        for (pick, held, text) in [
            (Some(0), true, "color_filter = off"),
            (Some(1), false, "color_filter = on"),
            (Some(0), true, "color_filter = off"),
            (None, false, "color_filter = default"),
        ] {
            change(&mut s, first, pick);
            assert_eq!(crate::timecycle::held(), held, "{text}");
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(saved.contains("; keep"));
            assert!(saved.contains(text), "{saved}");
        }
        crate::timecycle::mark_hooked(false);
        let not_hooked = super::super::ours_status(def.target);
        crate::timecycle::mark_missing();
        let missing = super::super::ours_status(def.target);
        for line in [not_hooked, missing] {
            assert!(line.starts_with("Not active"), "{line}");
            assert!(line.chars().count() <= usize::from(COLUMNS - 2), "{line}");
        }
        crate::timecycle::mark_hooked(false);
        std::fs::remove_file(path).unwrap();
    }

    /// The analog triggers' row changes at once and is saved without losing
    /// the rest of the file; default goes back to what the launcher asked for
    /// (`BEER_ANALOG_TRIGGERS`, unset here: off).
    #[test]
    fn analog_triggers_change_live_and_default_restores_the_launchers_choice() {
        use crate::modules::gameinput::mnk::analog_triggers_enabled;
        let def = beer_game::settings::SETTINGS.iter().find(|s| s.target == Target::AnalogTriggers).unwrap();
        let path = std::env::temp_dir().join(format!("beer-analog-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nanalog_triggers = default\n; keep\n";
        std::fs::write(&path, contents).unwrap();
        let mut s = State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts: vec![super::super::Opt { def, wanted: None, running: None, queued: None, title: None, env: None }],
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        assert!(on_page(&s, 0).contains(&0));
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
        assert_eq!(s.opts[0].when(false), When::Now);
        assert_eq!(s.opts[0].written(), None);
        let launcher_default = std::env::var("BEER_ANALOG_TRIGGERS").is_ok_and(|v| v.trim() == "1");
        for (pick, expected, text) in [
            (Some(1), Some(true), "analog_triggers = on"),
            (Some(0), Some(false), "analog_triggers = off"),
            (None, None, "analog_triggers = default"),
        ] {
            change(&mut s, 0, pick);
            assert_eq!(crate::settings::analog_triggers(), expected);
            assert_eq!(analog_triggers_enabled(), expected.unwrap_or(launcher_default));
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(saved.contains("; keep"));
            assert!(saved.contains(text), "{saved}");
        }
        std::fs::remove_file(path).unwrap();
    }

    /// Following the game's layout changes at once, is saved without losing
    /// the rest of the file, and default goes back to `BEER_PAD_LAYOUT`
    /// (unset here: off). The file's line is also what the prompt pictures
    /// read at the start.
    #[test]
    fn pad_layout_changes_live_and_default_restores_the_launchers_choice() {
        use crate::modules::gameinput::mnk::pad_layout_enabled;
        let def = beer_game::settings::SETTINGS.iter().find(|s| s.target == Target::PadLayout).unwrap();
        let path = std::env::temp_dir().join(format!("beer-pad-layout-menu-{}.ini", std::process::id()));
        let contents = "[picture]\npad_layout = default\n; keep\n";
        std::fs::write(&path, contents).unwrap();
        let mut s = State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts: vec![super::super::Opt { def, wanted: None, running: None, queued: None, title: None, env: None }],
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        assert!(on_page(&s, 0).contains(&0));
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
        assert_eq!(s.opts[0].when(false), When::Now);
        assert_eq!(crate::settings::pad_layout_in(&path), None);
        let launcher_default = std::env::var("BEER_PAD_LAYOUT").is_ok_and(|v| v.trim() == "1");
        for (pick, expected, text) in [
            (Some(1), Some(true), "pad_layout = on"),
            (Some(0), Some(false), "pad_layout = off"),
            (None, None, "pad_layout = default"),
        ] {
            change(&mut s, 0, pick);
            assert_eq!(crate::settings::pad_layout(), expected);
            assert_eq!(pad_layout_enabled(), expected.unwrap_or(launcher_default));
            assert_eq!(crate::settings::pad_layout_in(&path), expected);
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(saved.contains("; keep"));
            assert!(saved.contains(text), "{saved}");
        }
        std::fs::remove_file(path).unwrap();
    }
}
