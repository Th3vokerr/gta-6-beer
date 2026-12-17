//! `BEER_LIGHTING_SPLIT` (off; `1` or `4`: four parts, `3`: three, `2`:
//! two): the lighting phase (title+0x15b4aa0, the longest render phase, some
//! 22 ms of one recording thread in a heavy frame) is run as parts on as
//! many threads. At `frame_run_render_phases`' start, records of our own
//! that name the same function body follow the lighting phase in the frame's
//! phase list, so the title makes a task of each, records each on a command
//! list of its own and submits them in the list's order: the parts reach the
//! card one after another, as the whole did. On the recording threads each
//! part runs the function's prologue and then jumps to where its part
//! begins, and leaves for the epilogue where it ends. The cuts are where no
//! render target is locked and no branch crosses:
//!
//! - two parts: A runs markers 0x3e to 0x48, B 0x49 to the end;
//! - three: B stops before the second render-target lock (title+0x15b63b4),
//!   and C runs from there to the end;
//! - four: A is cut once more after the depth copy and its unlock
//!   (title+0x15b5120): A1 runs up to there, A2 from there to 0x48.
//!
//! What a later part reads from an earlier one is handed on: B waits, before
//! its step that reads the history the earlier part writes (title+0x15b6207),
//! until A (or A2) has passed marker 0x47, and with two parts it waits before
//! marker 0x4e until A is done. `BEER_LIGHTING_SPLIT_SYNC=none|past46|past47|full`
//! (past46) makes C wait too: until A passed 0x47, 0x48, or until A and B
//! are done. Past 0x46 is the least that keeps the title's order: before
//! marker 0x47 A writes three globals (title+0x8769dc0, +0x8769dc4,
//! +0x8769d2c, through title+0x16c8260) that C's steps read. C is not taken
//! ahead of its turn while it would only wait ([`held`]). A later part's
//! thread binds the per-thread state the skipped part of the prologue would
//! have left (the G-buffers, the depth view, the lighting's constant
//! buffers).
//!
//! Three things the skipped code leaves that the parts made up for wrong
//! (`BEER_SPLIT_FIXES=0` leaves them as 0.11 did):
//! - A2 starts with `dil` as A1 computes it (title+0x15b4dd8..0x15b4e09:
//!   the lighting state at title+0x8fdc570 has a shadow map and lights),
//!   which A2 tests three times; it began with the low byte of the phase
//!   object instead, and lit with whatever that byte said.
//! - B (after its history step) and C (at its start) bind the deferred
//!   mirrors' two constant buffers as A's steps leave them: without them
//!   planar and interior mirrors drew black.
//! - Phase 11's A, leaving at marker 0x6d, closes the render-target flag
//!   its steps opened (gctx+0x1237c, as title+0x4addf0 does), which stayed
//!   set on its recording thread. Each fix compares the title's bytes it
//!   relies on first; a split whose fix cannot be placed is not placed.
//!
//! The guards, because a part that waits on another for good would hold the
//! frame for good: each wait belongs to its frame (a new frame's start lets
//! the last one's waiters go), a part that leaves its function by any path
//! says it is done, and no wait lasts more than [`WAIT_MOST`]: after that
//! the part goes on, the frame may show the one race, and it is logged
//! (once) and counted. A record of ours is never handed to the title's free
//! list of phases (its `free_phase`, title+0x4ea5b20, is detoured for them).
//!
//! `BEER_P11_SPLIT=1` (off): render phase 11 (title+0x1258ad0: the scene's
//! water and screen-space reflections, some 10 ms) as two parts the same
//! way: A runs markers 0x58 to 0x6c, B from marker 0x6d (title+0x12590ba)
//! to the end. A keeps the phase's dependency; B, a record of ours with
//! none, waits at its start until A has started (its dependency met), and
//! is never taken ahead of A while it would wait so. B's thread sets its own
//! viewport of the phase object's (one per recording thread) and the bindings
//! the skipped steps leave.
//!
//! Placed only for build b99f876b (its `run_phases` at title+0x43c38a0, as
//! the scheduler), with the recording threads' detour of
//! `frame_run_render_phases` and the worker loop's call of
//! `subrender_exec_task` replaced; each call replaced is compared with its
//! 5 bytes first, and with any of them not this build's nothing is placed.
//!
//! Ported (GPL-3.0-or-later), with a timeout on every wait
//! and the waits' signals kept per frame.

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::BASE;

/// The lighting phase's function, its body and the places in the body.
const LIGHTING: usize = super::LIGHTING;
const LIGHTING_BODY: usize = 0x015B_4AB0;
/// Where B (marker 0x49), C (before the second lock) and A2 (after the
/// depth copy's unlock) begin, and the epilogue.
const LIGHTING_B: usize = 0x015B_5C3C;
const LIGHTING_C: usize = 0x015B_63AB;
const LIGHTING_A2: usize = 0x015B_5120;
const LIGHTING_END: usize = 0x015B_6D84;
/// The marker function every phase calls between its steps.
const MARKER: usize = 0x0036_9A50;

/// Phase 11's function and id, its body, where B begins (marker 0x6d) and
/// the epilogue.
const SCENE_FN: usize = 0x0125_8AD0;
const SCENE_ID: u32 = 0x0B;
const SCENE_BODY: usize = 0x0125_8AE0;
const SCENE_PART_B: usize = 0x0125_90B2;
const SCENE_END: usize = 0x0125_9375;
/// Sets the viewport (one per recording thread in the phase object, from
/// +0x7c0, by the thread's index byte in the TLS block), and binds global 0.
const SET_VIEWPORT: usize = 0x0500_3EE0;
const VIEWPORTS: usize = 0x7C0;
const VIEWPORT: usize = 0x730;
const TLS_INDEX_BYTE: usize = 0x1294;
const BIND_GLOBAL: usize = 0x050C_C3C0;

/// The calls replaced in the lighting body: where, the 5 bytes there, and
/// what they call.
struct Site {
    at: usize,
    old: [u8; 5],
    callee: usize,
}

/// The prologue's marker 0x3f: a later part jumps from here to its start.
const AT_3F: Site = Site { at: 0x015B_4B71, old: [0xE8, 0xDA, 0x4E, 0xDB, 0xFE], callee: MARKER };
/// Marker 0x47: A (A2) has passed 0x46.
const AT_47: Site = Site { at: 0x015B_58AE, old: [0xE8, 0x9D, 0x41, 0xDB, 0xFE], callee: MARKER };
/// Marker 0x48: A (A2) has passed 0x47.
const AT_48: Site = Site { at: 0x015B_5C14, old: [0xE8, 0x37, 0x3E, 0xDB, 0xFE], callee: MARKER };
/// Marker 0x49: A (A2) ends here.
const AT_49: Site = Site { at: 0x015B_5C66, old: [0xE8, 0xE5, 0x3D, 0xDB, 0xFE], callee: MARKER };
/// The step that reads the history A writes: B waits for 0x47 first.
const AT_49B: Site = Site { at: 0x015B_6207, old: [0xE8, 0x04, 0x23, 0xCE, 0x01], callee: 0x0329_8510 };
/// The second render-target lock: three parts' B ends, C waits here.
const AT_63B4: Site = Site { at: 0x015B_63B4, old: [0xE8, 0x27, 0xBF, 0xD1, 0x03], callee: 0x052D_22E0 };
/// Marker 0x4e: two parts' B waits for A to be done.
const AT_4E: Site = Site { at: 0x015B_644A, old: [0xE8, 0x01, 0x36, 0xDB, 0xFE], callee: MARKER };
/// After the depth copy's unlock: four parts' A1 ends here.
const AT_5120: Site = Site { at: 0x015B_5120, old: [0xE8, 0x4B, 0x7A, 0xB1, 0x03], callee: 0x050C_CB70 };

/// Phase 11's marker 0x58 (B's thread jumps from here to marker 0x6d) and
/// marker 0x6d (A leaves for the epilogue).
const AT_58: Site = Site { at: 0x0125_8B62, old: [0xE8, 0xE9, 0x0E, 0x11, 0xFF], callee: MARKER };
const AT_6D: Site = Site { at: 0x0125_90BA, old: [0xE8, 0x91, 0x09, 0x11, 0xFF], callee: MARKER };

/// The title's `free_phase(manager, phase)` and its end, and the store in it
/// that clears the thread's current phase (`mov qword [rax+0x10e8], 0`).
const FREE_PHASE: usize = 0x04EA_5B20;
const FREE_PHASE_END: u32 = 0x04EA_5B74;
const FREE_CLEAR_AT: usize = 0x04EA_5B43;
const FREE_CLEAR_OLD: [u8; 11] = [0x48, 0xC7, 0x80, 0xE8, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
/// The thread's current phase, in the title's TLS block.
const TLS_PHASE: usize = 0x10E8;

/// Per-thread binders a later part calls in place of the prologue's: the
/// G-buffers (`gctx`), the depth view, two constant buffers and the global
/// illumination's; a constant buffer bound by id (`gctx`, id, 0) and two
/// static buffers with the ids that name them.
const BIND_GBUFFERS: usize = 0x050D_0D10;
const BIND_DEPTH: usize = 0x050C_CB70;
const BIND_CB_1: usize = 0x001D_9C50;
const BIND_CB_2: usize = 0x001D_9CF0;
const BIND_GI: usize = 0x0357_4440;
const BIND_NOTIFY: usize = 0x04DA_8E20;
/// The deferred mirrors' constant buffers (`BEER_SPLIT_FIXES`): the title's
/// upload of a constant buffer's bytes (`gctx`, id, bytes, length; returns
/// where they went), the UAV binder A's steps call before them, the ids'
/// cells, the flags word, the blend weights' getter (five floats), the
/// time constant's getter, `expf` and the frame's time step.
const MIRROR_UPLOAD: usize = 0x04E3_D460;
const MIRROR_BIND_UAV: usize = 0x0202_E7D0;
const MIRROR_IDS: [usize; 2] = [0x0765_8A00, 0x0765_8A02];
const MIRROR_FLAGS: usize = 0x0765_8974;
const MIRROR_WEIGHTS: usize = 0x025E_85C0;
const MIRROR_TAU: usize = 0x025E_6980;
const TITLE_EXPF: usize = 0x05F4_0780;
const FRAME_DT: usize = 0x0A94_3794;
/// The lighting state A1 reads for `dil` (a pointer cell).
const LIGHT_STATE: usize = 0x08FD_C570;
/// Where gctx keeps the render-target flag `EndRenderTargets` clears.
const RT_ACTIVE: usize = 0x1_237C;

/// Bytes [`install`] compares before the fixes rely on them.
struct ByteCheck {
    rva: usize,
    expected: &'static [u8],
}

/// A1's `dil` (`mov rax, [title+0x8fdc570]`, `cmp qword [rax+0x248], 0`,
/// `setne dil`, `cmp dword [rax+8], 0`, `setne sil`; `and dil, sil`), A2's
/// three tests of it, and `mov rdi, rbx` after the last: where B and C begin
/// rdi is the phase object again.
const DIL_CHECKS: [ByteCheck; 5] = [
    ByteCheck {
        rva: 0x015B_4DD8,
        expected: &[
            0x48, 0x8B, 0x05, 0x91, 0x77, 0xA2, 0x07, 0x48, 0x83, 0xB8, 0x48, 0x02, 0x00, 0x00, 0x00, 0x40, 0x0F, 0x95,
            0xC7, 0x83, 0x78, 0x08, 0x00, 0x40, 0x0F, 0x95, 0xC6,
        ],
    },
    ByteCheck { rva: 0x015B_4E09, expected: &[0x40, 0x20, 0xF7] },
    ByteCheck { rva: 0x015B_57E8, expected: &[0x40, 0x84, 0xFF] },
    ByteCheck { rva: 0x015B_5875, expected: &[0x40, 0x84, 0xFF] },
    ByteCheck { rva: 0x015B_59EA, expected: &[0x40, 0x84, 0xFF, 0x48, 0x89, 0xDF] },
];

/// `EndRenderTargets`: `cmp byte [rcx+0x1237c], 1; jne; mov byte [rcx+0x1237c], 0; ret`.
const END_RT_CHECK: ByteCheck = ByteCheck {
    rva: 0x004A_DDF0,
    expected: &[0x80, 0xB9, 0x7C, 0x23, 0x01, 0x00, 0x01, 0x75, 0x07, 0xC6, 0x81, 0x7C, 0x23, 0x01, 0x00, 0x00, 0xC3],
};

/// The heads of the functions the mirrors' rebind calls.
const MIRROR_CHECKS: [ByteCheck; 6] = [
    ByteCheck { rva: MIRROR_UPLOAD, expected: &[0x48, 0x81, 0xC1, 0x80, 0x27, 0x01, 0x00, 0xE9] },
    ByteCheck { rva: BIND_NOTIFY, expected: &[0x0F, 0xB7, 0xD2, 0x41, 0xB1, 0x01, 0xC1, 0xEA] },
    ByteCheck { rva: MIRROR_BIND_UAV, expected: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x8B, 0x05] },
    ByteCheck { rva: MIRROR_WEIGHTS, expected: &[0xE9, 0x6B, 0xAE, 0x31, 0x00, 0xCC] },
    ByteCheck { rva: MIRROR_TAU, expected: &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x27, 0xE0, 0xBA] },
    ByteCheck { rva: TITLE_EXPF, expected: &[0xFF, 0x25, 0xEA, 0x3E, 0x85, 0x00] },
];

/// The first of `checks` whose bytes are not this build's.
///
/// # Safety
/// `base` is the mapped image.
unsafe fn first_differing(base: usize, checks: &[ByteCheck]) -> Option<usize> {
    checks
        .iter()
        // SAFETY: mapped code and data of the image (by contract).
        .find(|c| unsafe { std::slice::from_raw_parts((base + c.rva) as *const u8, c.expected.len()) } != c.expected)
        .map(|c| c.rva)
}

/// `BEER_SPLIT_FIXES` (on): the three fixes above; `0` leaves the parts as
/// 0.11 ran them.
fn fixes_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !matches!(std::env::var("BEER_SPLIT_FIXES").ok().as_deref().map(str::trim), Some("0" | "off")))
}

/// The fixes placed with the splits ([`install`]): A2's `dil`, the mirrors,
/// phase 11's flag.
static FIX_DIL: AtomicBool = AtomicBool::new(false);
static FIX_MIRRORS: AtomicBool = AtomicBool::new(false);
static FIX_END_RT: AtomicBool = AtomicBool::new(false);
const STATIC_CBS: [(usize, usize); 2] = [(0x0876_A790, 0x0876_A750), (0x0876_F2E0, 0x0876_F2A0)];
/// In the TLS block: the thread's `gctx`, the depth-copied flag and its
/// count, and the reflections' state a part after A2 reads.
const TLS_GCTX: usize = 0x12A8;

/// The longest a part waits on another before it goes on.
const WAIT_MOST: Duration = Duration::from_millis(200);

/// What the time table keys a part by: functions of no phase.
const KEYS: usize = 0x07F0_0000;

/// A phase record as the title lays it out: the dependency semaphore, the
/// function, its object and argument, the phase id.
#[repr(C, align(64))]
#[allow(dead_code, reason = "the title reads it")]
struct PhaseRecord {
    dependency: usize,
    function: usize,
    this: usize,
    arg: u32,
    id: u32,
    rest: [u64; 4],
}

/// A record of ours: the title reads it and clears its dependency word.
struct Record(UnsafeCell<PhaseRecord>);

// SAFETY: written on the render thread before the frame's phases are queued;
// the title reads it (and writes its first word) on the recording threads.
unsafe impl Sync for Record {}

impl Record {
    const fn new(id: u32) -> Self {
        Self(UnsafeCell::new(PhaseRecord { dependency: 0, function: 0, this: 0, arg: 0, id, rest: [0; 4] }))
    }

    fn at(&self) -> usize {
        self.0.get() as usize
    }

    /// # Safety
    /// No task of the record is queued or running.
    unsafe fn fill(&self, function: usize, this: usize, arg: u32, id: u32) {
        let r = self.0.get();
        // SAFETY: by contract nothing else reads it now.
        unsafe {
            (&raw mut (*r).dependency).write_volatile(0);
            (&raw mut (*r).function).write_volatile(function);
            (&raw mut (*r).this).write_volatile(this);
            (&raw mut (*r).arg).write_volatile(arg);
            (&raw mut (*r).id).write_volatile(id);
        }
    }
}

static LIGHT_A2: Record = Record::new(1);
static LIGHT_B: Record = Record::new(1);
static LIGHT_C: Record = Record::new(1);
static SCENE_B: Record = Record::new(SCENE_ID);

/// Which part of a split phase a phase is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Part {
    /// Not a split phase's.
    None,
    /// The lighting phase this frame (its first part when split).
    Lighting,
    LightingA2,
    LightingB,
    LightingC,
    /// Phase 11 this frame (its first part when split).
    Scene,
    SceneB,
}

/// The lighting split's parts this frame (0: not split), and those placed.
static LIGHT_NOW: AtomicU8 = AtomicU8::new(0);
static LIGHT_PLACED: AtomicU8 = AtomicU8::new(0);
/// Phase 11 split this frame, and the split placed.
static SCENE_NOW: AtomicBool = AtomicBool::new(false);
static SCENE_PLACED: AtomicBool = AtomicBool::new(false);
static SCENE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Frames split, waits that ran out, and whether that was said.
static SPLIT_FRAMES: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_SAID: AtomicBool = AtomicBool::new(false);
/// The title's TLS index, the marker function, and the callees of the
/// two other calls replaced (the thunks go on to them).
static TLS_INDEX: AtomicUsize = AtomicUsize::new(0);
static MARKER_AT: AtomicUsize = AtomicUsize::new(0);
static AT_5120_TO: AtomicUsize = AtomicUsize::new(0);
static AT_63B4_TO: AtomicUsize = AtomicUsize::new(0);
/// `free_phase` as it was.
static FREE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The lighting parts' signals (one frame's: [`Signals`]).
const PAST_46: u8 = 1;
const PAST_47: u8 = 2;
const A_DONE: u8 = 4;
const B_DONE: u8 = 8;
static LIGHT: Signals = Signals::new();
/// Phase 11's signal: A has started (its dependency is met).
const READY: u8 = 1;
static SCENE: Signals = Signals::new();

thread_local! {
    /// The lighting part this thread runs: 0 none, 1 A (A1), 2 B, 3 C, 4 A2.
    static LIGHT_ROLE: Cell<u8> = const { Cell::new(0) };
    /// The frame (the signals' epoch) of the part it runs.
    static LIGHT_EPOCH: Cell<u64> = const { Cell::new(0) };
    /// Microseconds this thread waited on another part, for the weights.
    static WAITED_US: Cell<u64> = const { Cell::new(0) };
    /// The phase 11 part this thread runs: 0 none, 1 A, 2 B; its frame.
    static SCENE_ROLE: Cell<u8> = const { Cell::new(0) };
    static SCENE_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// `BEER_LIGHTING_SPLIT`: the parts asked for (0: off).
fn lighting_asked() -> u8 {
    static WAYS: OnceLock<u8> = OnceLock::new();
    *WAYS.get_or_init(|| ways_from(std::env::var("BEER_LIGHTING_SPLIT").ok().as_deref()))
}

fn ways_from(text: Option<&str>) -> u8 {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "0" | "off" | "no" | "false") => 0,
        Some("1" | "on" | "yes" | "true" | "4") => 4,
        Some("3") => 3,
        Some("2") => 2,
        Some(other) => {
            tracing::warn!("lighting split: BEER_LIGHTING_SPLIT={other} is not 0, 1, 2, 3 or 4; off");
            0
        }
    }
}

/// `BEER_LIGHTING_SPLIT_SYNC`: what C waits for (three or four parts).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CWaits {
    None,
    Past46,
    Past47,
    Full,
}

fn sync() -> CWaits {
    static SYNC: OnceLock<CWaits> = OnceLock::new();
    *SYNC.get_or_init(|| sync_from(std::env::var("BEER_LIGHTING_SPLIT_SYNC").ok().as_deref()))
}

fn sync_from(text: Option<&str>) -> CWaits {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "past46" | "46") => CWaits::Past46,
        Some("none" | "0" | "off") => CWaits::None,
        Some("past47" | "47") => CWaits::Past47,
        Some("full" | "all") => CWaits::Full,
        Some(other) => {
            tracing::warn!("lighting split: BEER_LIGHTING_SPLIT_SYNC={other} is not none, past46, past47 or full; past46");
            CWaits::Past46
        }
    }
}

fn c_waits_for(sync: CWaits) -> u8 {
    match sync {
        CWaits::None => 0,
        CWaits::Past46 => PAST_46,
        CWaits::Past47 => PAST_47,
        CWaits::Full => A_DONE | B_DONE,
    }
}

/// Whether a split is asked for (it needs the worker loop's exec call).
pub(super) fn asked() -> bool {
    lighting_asked() != 0 || scene_asked()
}

/// `BEER_P11_SPLIT=1`.
fn scene_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| beer_core::switch::on("BEER_P11_SPLIT"))
}

/// Whether a split is placed (then `frame_run_render_phases`' detour calls
/// [`frame_start`] and [`frame_end`]).
pub(super) fn installed() -> bool {
    LIGHT_PLACED.load(Ordering::Acquire) != 0 || SCENE_PLACED.load(Ordering::Acquire)
}

/// One frame's signals between the parts: bits raised in the frame (its
/// epoch) they were raised for. A new frame's start lets the last one's
/// waiters go; a part of an earlier frame raises nothing in a later one.
pub(super) struct Signals {
    /// The epoch (high 56 bits) and the bits raised (low 8).
    now: AtomicU64,
    lock: Mutex<()>,
    changed: Condvar,
}

/// How a wait ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Waited {
    /// The bits were raised.
    Met,
    /// Its frame is over.
    Over,
    /// [`WAIT_MOST`] (or the given most) went by.
    TimedOut,
}

impl Signals {
    /// Epoch 0 with every bit raised: nothing waits before a frame starts.
    pub(super) const fn new() -> Self {
        Self { now: AtomicU64::new(0xFF), lock: Mutex::new(()), changed: Condvar::new() }
    }

    /// A new frame, with `raised` already raised; returns its epoch.
    pub(super) fn start(&self, raised: u8) -> u64 {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = (self.now.load(Ordering::Acquire) >> 8).wrapping_add(1) & ((1 << 56) - 1);
        self.now.store(epoch << 8 | u64::from(raised), Ordering::Release);
        self.changed.notify_all();
        epoch
    }

    pub(super) fn epoch(&self) -> u64 {
        self.now.load(Ordering::Acquire) >> 8
    }

    /// Whether `bits` are raised in the current frame.
    pub(super) fn raised(&self, bits: u8) -> bool {
        self.now.load(Ordering::Acquire) as u8 & bits == bits
    }

    /// Raises `bits` in frame `epoch`, if it is still the current one.
    pub(super) fn raise(&self, epoch: u64, bits: u8) {
        let changed = self.now.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            (v >> 8 == epoch && v as u8 & bits != bits).then_some(v | u64::from(bits))
        });
        if changed.is_ok() {
            // Under the lock: a waiter between its look and its sleep holds it.
            let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.changed.notify_all();
        }
    }

    /// Waits until `bits` are raised in frame `epoch`, its frame is over,
    /// or `most` went by.
    pub(super) fn wait(&self, epoch: u64, bits: u8, most: Duration) -> Waited {
        let look = |v: u64| {
            if v >> 8 != epoch {
                Some(Waited::Over)
            } else if v as u8 & bits == bits {
                Some(Waited::Met)
            } else {
                None
            }
        };
        if let Some(w) = look(self.now.load(Ordering::Acquire)) {
            return w;
        }
        let until = Instant::now() + most;
        let mut held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(w) = look(self.now.load(Ordering::Acquire)) {
                return w;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Waited::TimedOut;
            }
            held = self.changed.wait_timeout(held, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// A part's wait on another, timed for the weights; a timeout is counted
/// and said once.
fn wait_on(signals: &Signals, epoch: u64, bits: u8, what: &str) {
    if bits == 0 {
        return;
    }
    let start = Instant::now();
    let waited = signals.wait(epoch, bits, WAIT_MOST);
    WAITED_US.with(|w| w.set(w.get().saturating_add(start.elapsed().as_micros() as u64)));
    if waited == Waited::TimedOut {
        let n = TIMEOUTS.fetch_add(1, Ordering::Relaxed) + 1;
        if !TIMEOUT_SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                timeouts = n,
                "render phase split: {what} waited {} ms on another part and went on (counted in the minute's report)",
                WAIT_MOST.as_millis()
            );
        }
    }
}

/// Microseconds this thread waited on other parts since the last call.
pub(super) fn take_waited_us() -> u64 {
    WAITED_US.with(|w| w.replace(0))
}

/// The lighting split's parts this frame (0: not split).
pub(super) fn lighting_ways() -> u8 {
    LIGHT_NOW.load(Ordering::Acquire)
}

/// Which part `phase` (whose function is title+`function`) is.
pub(super) fn part(phase: usize, function: usize) -> Part {
    if phase == 0 {
        Part::None
    } else if phase == LIGHT_A2.at() {
        Part::LightingA2
    } else if phase == LIGHT_B.at() {
        Part::LightingB
    } else if phase == LIGHT_C.at() {
        Part::LightingC
    } else if phase == SCENE_B.at() {
        Part::SceneB
    } else if function == LIGHTING {
        Part::Lighting
    } else if function == SCENE_FN {
        Part::Scene
    } else {
        Part::None
    }
}

/// The (phase id, function) the time table keys a phase by: each part apart
/// from the others and from the whole phase.
pub(super) fn key(part: Part, pid: u32, function: usize) -> (u32, usize) {
    let ways = LIGHT_NOW.load(Ordering::Relaxed);
    match part {
        Part::Lighting if ways != 0 => (1, KEYS + 0x10 * usize::from(ways)),
        Part::LightingA2 => (1, KEYS + 0x100),
        Part::LightingB => (1, KEYS + 0x110 + 0x10 * usize::from(ways)),
        Part::LightingC => (1, KEYS + 0x200),
        Part::Scene if SCENE_NOW.load(Ordering::Relaxed) => (SCENE_ID, KEYS + 0x300),
        Part::SceneB => (SCENE_ID, KEYS + 0x310),
        _ => (pid, function),
    }
}

/// A part's weight before it is measured, in microseconds (the original's
/// measures); `None`: the phase's own.
pub(super) fn seed(part: Part) -> Option<u32> {
    let ways = LIGHT_NOW.load(Ordering::Relaxed);
    match part {
        Part::Lighting => match ways {
            4 => Some(5_000),
            3 => Some(11_000),
            _ => None,
        },
        Part::LightingA2 => Some(6_000),
        Part::LightingB => Some(if ways >= 3 { 7_500 } else { 22_500 }),
        Part::LightingC => Some(5_500),
        Part::Scene => SCENE_NOW.load(Ordering::Relaxed).then_some(4_800),
        Part::SceneB => Some(5_200),
        Part::None => None,
    }
}

/// Whether a part must not be taken ahead of its turn now (it would only
/// wait on the part before it).
pub(super) fn held(part: Part) -> bool {
    match part {
        // Phase 11's B before A has started: never ahead of A.
        Part::SceneB => !SCENE.raised(READY),
        // The lighting's C before what it waits for: it would only hold a
        // recording thread while the part it waits on has none.
        Part::LightingC => c_held(&LIGHT, sync()),
        _ => false,
    }
}

/// Whether C would only wait now: what `sync` makes it wait for is not
/// raised yet in `signals`' frame.
fn c_held(signals: &Signals, sync: CWaits) -> bool {
    !signals.raised(c_waits_for(sync))
}

/// Whether the lighting boost (`BEER_LIGHTING_BOOST`) applies to `part`:
/// every part but C (which is short and starts last).
pub(super) fn lighting(part: Part) -> bool {
    matches!(part, Part::Lighting | Part::LightingA2 | Part::LightingB)
}

/// Whether a part's thread leaves the heap pass to the others (the lighting
/// split's parts, when split, as the split was measured).
pub(super) fn defers_heap_pass(part: Part) -> bool {
    match part {
        Part::Lighting => LIGHT_NOW.load(Ordering::Relaxed) != 0,
        Part::LightingA2 | Part::LightingB | Part::LightingC => true,
        _ => false,
    }
}

/// A task's part starts on this recording thread (before
/// `subrender_exec_task`).
pub(super) fn begin(part: Part) {
    match part {
        Part::Scene if SCENE_NOW.load(Ordering::Acquire) => {
            // The worker loop waited on the phase's dependency before this call.
            let epoch = SCENE.epoch();
            SCENE_ROLE.set(1);
            SCENE_EPOCH.set(epoch);
            SCENE.raise(epoch, READY);
            return;
        }
        Part::SceneB => {
            let epoch = SCENE.epoch();
            SCENE_ROLE.set(2);
            SCENE_EPOCH.set(epoch);
            wait_on(&SCENE, epoch, READY, "phase 11's part B");
            return;
        }
        _ => {}
    }
    let role = match part {
        Part::Lighting if LIGHT_NOW.load(Ordering::Acquire) != 0 => 1,
        Part::LightingB => 2,
        Part::LightingC => 3,
        Part::LightingA2 => 4,
        _ => return,
    };
    LIGHT_ROLE.set(role);
    LIGHT_EPOCH.set(LIGHT.epoch());
}

/// A task's part ended (after `subrender_exec_task`): whatever path it left
/// its function by, the parts after it may go on.
pub(super) fn end(part: Part) {
    if SCENE_ROLE.replace(0) == 1 {
        SCENE.raise(SCENE_EPOCH.get(), READY);
    }
    let role = LIGHT_ROLE.replace(0);
    if role == 0 {
        return;
    }
    let epoch = LIGHT_EPOCH.get();
    let four = LIGHT_NOW.load(Ordering::Acquire) == 4;
    match part {
        Part::Lighting if !four => LIGHT.raise(epoch, PAST_46 | PAST_47 | A_DONE),
        Part::LightingA2 => LIGHT.raise(epoch, PAST_46 | PAST_47 | A_DONE),
        Part::LightingB => LIGHT.raise(epoch, B_DONE),
        _ => {}
    }
}

/// The parts' records follow the lighting phase in the frame's phase list
/// (the render thread, at `frame_run_render_phases`' start). Returns the
/// parts this frame (0: not split).
///
/// # Safety
/// `list` is the phase list `frame_run_render_phases` was called with, on
/// the render thread before the function runs.
unsafe fn split_lighting(list: usize, base: usize, ways: u8) -> u8 {
    let add = usize::from(ways.saturating_sub(1));
    if list == 0 || add == 0 {
        return 0;
    }
    let ours = [LIGHT_A2.at(), LIGHT_B.at(), LIGHT_C.at()];
    // SAFETY: by contract.
    let Some(at) = (unsafe { find(list, base + LIGHTING, 1, true, add, &ours) }) else { return 0 };
    // SAFETY: a phase of the list; the records are not queued (the last
    // frame's phases are done).
    unsafe {
        let source = phase_at(list, at);
        let (this, arg) = (((source + 0x10) as *const usize).read(), ((source + 0x18) as *const u32).read());
        let entry = lighting_entry as *const () as usize;
        let records: &[&Record] = match ways {
            4 => &[&LIGHT_A2, &LIGHT_B, &LIGHT_C],
            3 => &[&LIGHT_B, &LIGHT_C],
            _ => &[&LIGHT_B],
        };
        for r in records {
            r.fill(entry, this, arg, 1);
        }
        let added: Vec<usize> = records.iter().map(|r| r.at()).collect();
        insert(list, at, &added);
    }
    LIGHT.start(0);
    ways
}

/// Phase 11's B record follows the phase in the frame's phase list (as
/// [`split_lighting`]). Returns whether it was split.
///
/// # Safety
/// As [`split_lighting`].
unsafe fn split_scene(list: usize, base: usize) -> bool {
    if list == 0 {
        return false;
    }
    // SAFETY: by contract.
    let Some(at) = (unsafe { find(list, base + SCENE_FN, SCENE_ID, false, 1, &[SCENE_B.at()]) }) else {
        return false;
    };
    // SAFETY: a phase of the list, and its dependency semaphore (whose first
    // word is its count: below 0 when signalled); the record is not queued.
    let ready = unsafe {
        let source = phase_at(list, at);
        let dependency = (source as *const usize).read();
        let ready = dependency == 0 || (*(dependency as *const std::sync::atomic::AtomicI32)).load(Ordering::Acquire) < 0;
        let (this, arg) = (((source + 0x10) as *const usize).read(), ((source + 0x18) as *const u32).read());
        SCENE_B.fill(scene_entry as *const () as usize, this, arg, SCENE_ID);
        insert(list, at, &[SCENE_B.at()]);
        ready
    };
    SCENE.start(if ready { READY } else { 0 });
    true
}

/// The list's queue: 128 phases from +0x50, then the write and read
/// indices and the count, and at +0x530 the phase ids' flags.
const LIST_PHASES: usize = 0x50;
const LIST_WRITE: usize = 0x450;
const LIST_READ: usize = 0x454;
const LIST_COUNT: usize = 0x458;
const LIST_FLAGS: usize = 0x530;
/// A phase id's flag when the phase runs on the render thread itself.
const SERIAL: u32 = 0x8000_0000;

/// # Safety
/// `list` is a live phase list nothing else changes now.
unsafe fn phase_at(list: usize, k: usize) -> usize {
    // SAFETY: by contract.
    unsafe {
        let read = ((list + LIST_READ) as *const u32).read() as usize;
        ((list + LIST_PHASES) as *const usize).add((read + 1 + k) % 128).read()
    }
}

/// Where in the list the phase of `function` and id `pid` is queued (its
/// dependency none if `free` says so), if it runs on the recording threads
/// and `add` more fit.
///
/// # Safety
/// As [`phase_at`].
unsafe fn find(list: usize, function: usize, pid: u32, free: bool, add: usize, ours: &[usize]) -> Option<usize> {
    // SAFETY: by contract.
    unsafe {
        let write = ((list + LIST_WRITE) as *const u32).read() as usize;
        let read = ((list + LIST_READ) as *const u32).read() as usize;
        let count = ((list + LIST_COUNT) as *const u32).read() as usize;
        if count < 4 || count + add > 121 || (read + count) % 128 != write % 128 {
            return None;
        }
        // A list that holds a record of ours already is not split again.
        if (0..count).any(|k| ours.contains(&phase_at(list, k))) {
            return None;
        }
        let flags = ((list + LIST_FLAGS) as *const usize).read();
        if flags == 0 || ((flags + pid as usize * 4) as *const u32).read() == SERIAL {
            return None;
        }
        (0..count).find(|&k| {
            let phase = phase_at(list, k);
            phase != 0
                && (!free || (phase as *const usize).read() == 0)
                && ((phase + 0x08) as *const usize).read() == function
                && ((phase + 0x1C) as *const u32).read() == pid
        })
    }
}

/// `added` right after the list's phase `at`; the rest move back.
///
/// # Safety
/// As [`phase_at`], and [`find`] said they fit.
unsafe fn insert(list: usize, at: usize, added: &[usize]) {
    // SAFETY: by contract.
    unsafe {
        let phases = (list + LIST_PHASES) as *mut usize;
        let write = (list + LIST_WRITE) as *mut u32;
        let count = (list + LIST_COUNT) as *mut u32;
        let read = ((list + LIST_READ) as *const u32).read() as usize;
        let n = count.read() as usize;
        let add = added.len();
        for k in (at + 1..n).rev() {
            phases.add((read + 1 + k + add) % 128).write(phases.add((read + 1 + k) % 128).read());
        }
        for (j, &phase) in added.iter().enumerate() {
            phases.add((read + 1 + at + 1 + j) % 128).write(phase);
        }
        write.write(((write.read() as usize + add) % 128) as u32);
        count.write((n + add) as u32);
    }
}

/// A frame's render phases start (the render thread, before
/// `frame_run_render_phases` runs): the splits placed go into its list.
pub(super) fn frame_start(list: usize) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let placed = LIGHT_PLACED.load(Ordering::Acquire);
    if placed != 0 {
        // SAFETY: the list `frame_run_render_phases` was called with, before it runs.
        let ways = unsafe { split_lighting(list, base, placed) };
        if ways != 0 {
            SPLIT_FRAMES.fetch_add(1, Ordering::Relaxed);
        }
        LIGHT_NOW.store(ways, Ordering::Release);
    }
    if SCENE_PLACED.load(Ordering::Acquire) {
        // SAFETY: as above.
        let split = unsafe { split_scene(list, base) };
        if split {
            SCENE_FRAMES.fetch_add(1, Ordering::Relaxed);
        }
        SCENE_NOW.store(split, Ordering::Release);
    }
}

/// The frame's render phases are done: nothing waits on its signals.
pub(super) fn frame_end() {
    if LIGHT_NOW.swap(0, Ordering::AcqRel) != 0 {
        LIGHT.raise(LIGHT.epoch(), 0xFF);
    }
    if SCENE_NOW.swap(false, Ordering::AcqRel) {
        SCENE.raise(SCENE.epoch(), 0xFF);
    }
}

/// The minute's counts, for the scheduler's report.
pub(super) fn report() {
    if !installed() {
        return;
    }
    tracing::info!(
        lighting_frames = SPLIT_FRAMES.load(Ordering::Relaxed),
        phase11_frames = SCENE_FRAMES.load(Ordering::Relaxed),
        timeouts = TIMEOUTS.load(Ordering::Relaxed),
        "render phase split: frames split so far (BEER_LIGHTING_SPLIT, BEER_P11_SPLIT), and waits on another part \
         that ran out"
    );
}

/// The record's function: the lighting body, whose prologue jumps to the
/// part this thread runs ([`on_light_at_3f`]).
extern "system" fn lighting_entry(this: usize, arg: u32) -> u64 {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the title's lighting body (this build, checked at install).
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(base + LIGHTING_BODY) };
    body(this, arg)
}

/// Phase 11's B record's function: the body, whose marker 0x58 jumps to
/// marker 0x6d ([`on_scene_at_58`]).
extern "system" fn scene_entry(this: usize, arg: u32) -> u64 {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the title's phase 11 body (this build, checked at install).
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(base + SCENE_BODY) };
    body(this, arg)
}

/// The title's TLS block on this thread.
///
/// # Safety
/// A thread of the title's, with its TLS index known.
unsafe fn tls_block() -> usize {
    let array: usize;
    // SAFETY: `gs:[0x58]` is the thread's TLS array.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags));
        ((array + TLS_INDEX.load(Ordering::Relaxed) * 8) as *const usize).read()
    }
}

/// In place of `free_phase(manager, phase)`: our records only clear the
/// thread's current phase, as the function does, and stay ours.
extern "system" fn free_phase(manager: usize, phase: usize) -> u64 {
    if [LIGHT_A2.at(), LIGHT_B.at(), LIGHT_C.at(), SCENE_B.at()].contains(&phase) {
        // SAFETY: a recording thread of the title's; its current phase.
        unsafe { ((tls_block() + TLS_PHASE) as *mut usize).write(0) };
        return 0;
    }
    // SAFETY: the function's moved start the detour stored.
    let original: extern "system" fn(usize, usize) -> u64 =
        unsafe { std::mem::transmute(FREE_ORIGINAL.load(Ordering::Acquire)) };
    original(manager, phase)
}

/// Binds static constant buffer `cb` under the id the title keeps at `id`
/// into `gctx`, as the title's own binder does.
///
/// # Safety
/// `gctx` is this thread's context; `base` the image.
unsafe fn bind_static_cb(base: usize, gctx: usize, id: usize, cb: usize) {
    // SAFETY: by contract; the slots and the dirty word are the context's.
    unsafe {
        let id = u32::from(((base + id) as *const u16).read());
        if id == 0 {
            return;
        }
        let slot = (id >> 2) as usize;
        let cb = (base + cb) as u64;
        let cell = (gctx + 0x5540 + slot * 8) as *mut u64;
        if cell.read() != cb {
            cell.write(cb);
            let dirty = (gctx + 0x20) as *mut u64;
            dirty.write(dirty.read() | (0x1000u64 << (id & 3)));
            let notify: extern "system" fn(usize, u32, u32) = std::mem::transmute(base + BIND_NOTIFY);
            notify(gctx, id, 0);
            ((gctx + 0x70C0 + slot * 2) as *mut u16).write(0);
        }
    }
}

/// The per-thread state a later part's thread needs that the skipped steps
/// would have left: the G-buffers and the static constant buffers, and
/// unless `a2`, the depth view and the lighting's constant buffers.
///
/// # Safety
/// A recording thread inside the body's prologue.
unsafe fn bind_part(base: usize, a2: bool) {
    // SAFETY: by contract; the binders are the title's, per-thread.
    unsafe {
        let gctx = ((tls_block() + TLS_GCTX) as *const usize).read();
        if gctx != 0 {
            let gbuffers: extern "system" fn(usize) = std::mem::transmute(base + BIND_GBUFFERS);
            gbuffers(gctx);
            for (id, cb) in STATIC_CBS {
                bind_static_cb(base, gctx, id, cb);
            }
        }
        if !a2 {
            for f in [BIND_DEPTH, BIND_CB_1, BIND_CB_2, BIND_GI] {
                let bind: extern "system" fn() = std::mem::transmute(base + f);
                bind();
            }
        }
    }
}

/// A1's `dil` (title+0x15b4dd8..0x15b4e09): the lighting state the cell
/// at `state` points to has a shadow map (+0x248) and lights (+0x8).
///
/// # Safety
/// `state` is readable; the object it points to, when not null, as well.
unsafe fn a2_dil(state: *const usize) -> usize {
    // SAFETY: by contract.
    unsafe {
        let p = state.read_volatile();
        if p == 0 {
            return 0;
        }
        let shadow = ((p + 0x248) as *const u64).read_volatile() != 0;
        let lights = ((p + 0x8) as *const u32).read_volatile() != 0;
        usize::from(shadow && lights)
    }
}

/// The deferred mirrors' two constant buffers, as A's steps bind them
/// (`BEER_SPLIT_FIXES`): the flags word, and the blend weights with two
/// decays of the frame's time step.
///
/// # Safety
/// `gctx` is this recording thread's context; `base` the image, its
/// functions compared at install ([`MIRROR_CHECKS`]).
unsafe fn bind_mirrors(base: usize, gctx: usize) {
    #[repr(C, align(16))]
    struct Constants<T>(T);
    // SAFETY: by contract.
    unsafe {
        let upload: extern "system" fn(usize, u32, *const u8, usize) -> usize = std::mem::transmute(base + MIRROR_UPLOAD);
        let notify: extern "system" fn(usize, u32, usize) = std::mem::transmute(base + BIND_NOTIFY);
        let bind = |id: u16, data: *const u8, len: usize| {
            let at = upload(gctx, u32::from(id), data, len);
            notify(gctx, u32::from(id), at);
            ((gctx + 0x70C0 + usize::from(id >> 2) * 2) as *mut u16).write(0);
        };
        let id = ((base + MIRROR_IDS[0]) as *const u16).read();
        if id != 0 {
            let flags = Constants([((base + MIRROR_FLAGS) as *const u32).read(), 0, 0, 0]);
            bind(id, flags.0.as_ptr().cast(), size_of_val(&flags));
        }
        let id = ((base + MIRROR_IDS[1]) as *const u16).read();
        if id != 0 {
            let weights: extern "system" fn() -> *const [f32; 5] = std::mem::transmute(base + MIRROR_WEIGHTS);
            let tau: extern "system" fn() -> f32 = std::mem::transmute(base + MIRROR_TAU);
            let expf: extern "system" fn(f32) -> f32 = std::mem::transmute(base + TITLE_EXPF);
            let [w0, w1, w2, w3, w6] = weights().read();
            let dt = ((base + FRAME_DT) as *const f32).read();
            let blend = Constants(mirror_blend([w0, w1, w2, w3, w6], dt, tau(), tau(), |x| expf(x)));
            bind(id, blend.0.as_ptr().cast(), size_of_val(&blend));
        }
    }
}

/// The blend constants A's steps write: the five weights, then
/// `exp(-dt / tau)` and `exp(dt / (tau * -0.5))`.
fn mirror_blend([w0, w1, w2, w3, w6]: [f32; 5], dt: f32, tau_1: f32, tau_2: f32, expf: impl Fn(f32) -> f32) -> [f32; 12] {
    let d1 = expf(-dt / tau_1);
    let d2 = expf(dt / (tau_2 * -0.5));
    [w0, w1, w2, w3, w6, 0.0, 0.0, 0.0, d1, d2, 0.0, 0.0]
}

/// At the prologue's marker 0x3f: a later part's thread binds what it
/// needs, says what rdi holds where it begins (`out_rdi`) and gets where it
/// begins (0: go on as the title would). `this` is rbx there, the phase
/// object.
extern "C" fn on_light_at_3f(this: usize, out_rdi: *mut usize) -> usize {
    let role = LIGHT_ROLE.get();
    if !(2..=4).contains(&role) {
        return 0;
    }
    let base = BASE.load(Ordering::Relaxed);
    // A2 begins before A1's `mov rdi, rbx` and tests `dil`; B and C after it.
    let rdi = if role == 4 && FIX_DIL.load(Ordering::Relaxed) {
        // SAFETY: the title's lighting-state cell (compared at install).
        unsafe { a2_dil((base + LIGHT_STATE) as *const usize) }
    } else {
        this
    };
    // SAFETY: the thunk's own slot.
    unsafe { out_rdi.write(rdi) };
    // SAFETY: a part's recording thread after the prologue made its TLS
    // state and context. The depth copy is A1's (on the card before these
    // parts); the reflections' state is what A2 leaves for B and C.
    unsafe {
        let tls = tls_block();
        ((tls + 0x973) as *mut u8).write(1);
        ((tls + 0x974) as *mut u32).write(0);
        if role != 4 {
            ((tls + 0x9A0) as *mut u32).write(0);
            ((tls + 0x9A4) as *mut u8).write(1);
            ((tls + 0x9A5) as *mut u8).write(0);
        }
        bind_part(base, role == 4);
        if role == 3 && FIX_MIRRORS.load(Ordering::Relaxed) {
            let gctx = ((tls + TLS_GCTX) as *const usize).read();
            if gctx != 0 {
                bind_mirrors(base, gctx);
            }
        }
    }
    base + match role {
        4 => LIGHTING_A2,
        3 => LIGHTING_C,
        _ => LIGHTING_B,
    }
}

/// After the depth copy's unlock: four parts' A1 leaves for the epilogue.
extern "C" fn on_light_at_5120() -> usize {
    if LIGHT_NOW.load(Ordering::Acquire) == 4 && LIGHT_ROLE.get() == 1 {
        BASE.load(Ordering::Relaxed) + LIGHTING_END
    } else {
        0
    }
}

/// At marker 0x49: A (A2) is done and leaves for the epilogue.
extern "C" fn on_light_at_49() -> usize {
    let role = LIGHT_ROLE.get();
    if role != 1 && role != 4 {
        return 0;
    }
    LIGHT.raise(LIGHT_EPOCH.get(), PAST_46 | PAST_47 | A_DONE);
    BASE.load(Ordering::Relaxed) + LIGHTING_END
}

/// Before the second render-target lock: three parts' B is done and leaves
/// for the epilogue; C waits as `BEER_LIGHTING_SPLIT_SYNC` says.
extern "C" fn on_light_at_63b4() -> usize {
    if LIGHT_NOW.load(Ordering::Acquire) < 3 {
        return 0;
    }
    match LIGHT_ROLE.get() {
        2 => {
            LIGHT.raise(LIGHT_EPOCH.get(), B_DONE);
            BASE.load(Ordering::Relaxed) + LIGHTING_END
        }
        3 => {
            wait_on(&LIGHT, LIGHT_EPOCH.get(), c_waits_for(sync()), "the lighting's part C");
            0
        }
        _ => 0,
    }
}

/// At phase 11's marker 0x58 (`this`: the phase object): B's thread sets
/// its own viewport and the bindings A's steps leave, and gets marker 0x6d.
extern "C" fn on_scene_at_58(this: usize) -> usize {
    if SCENE_ROLE.get() != 2 {
        return 0;
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: B's recording thread after the prologue (rdi, the object, as
    // the thunk passes it); the object has a viewport for every recording
    // thread's index byte, the added ones' too.
    unsafe {
        let index = usize::from(((tls_block() + TLS_INDEX_BYTE) as *const u8).read());
        bind_part(base, true);
        let set_viewport: extern "system" fn(usize) = std::mem::transmute(base + SET_VIEWPORT);
        set_viewport(this + VIEWPORTS + index * VIEWPORT);
        let bind_global: extern "system" fn(u32) = std::mem::transmute(base + BIND_GLOBAL);
        bind_global(0);
        for f in [BIND_DEPTH, BIND_CB_1, BIND_CB_2, BIND_GI] {
            let bind: extern "system" fn() = std::mem::transmute(base + f);
            bind();
        }
    }
    base + SCENE_PART_B
}

/// At phase 11's marker 0x6d: A leaves for the epilogue.
extern "C" fn on_scene_at_6d() -> usize {
    if SCENE_ROLE.get() == 1 && SCENE_NOW.load(Ordering::Acquire) {
        if FIX_END_RT.load(Ordering::Relaxed) {
            // SAFETY: A's recording thread, its TLS block and context.
            unsafe { end_render_targets(((tls_block() + TLS_GCTX) as *const usize).read()) };
        }
        BASE.load(Ordering::Relaxed) + SCENE_END
    } else {
        0
    }
}

/// As `EndRenderTargets` (title+0x4addf0): `gctx`'s render-target flag from
/// 1 to 0; any other value stays.
///
/// # Safety
/// `gctx` is 0 or a recording thread's context.
unsafe fn end_render_targets(gctx: usize) {
    if gctx == 0 {
        return;
    }
    // SAFETY: by contract.
    unsafe {
        let flag = (gctx + RT_ACTIVE) as *mut u8;
        if flag.read() == 1 {
            flag.write(0);
        }
    }
}

fn marker(ctx: usize, id: u32) -> u64 {
    // SAFETY: the title's marker function (its call sites were checked).
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(MARKER_AT.load(Ordering::Relaxed)) };
    f(ctx, id)
}

/// Marker 0x47: A (A2) has passed 0x46.
extern "system" fn light_at_47(ctx: usize, id: u32) -> u64 {
    if matches!(LIGHT_ROLE.get(), 1 | 4) {
        LIGHT.raise(LIGHT_EPOCH.get(), PAST_46);
    }
    marker(ctx, id)
}

/// Marker 0x48: A (A2) has passed 0x47.
extern "system" fn light_at_48(ctx: usize, id: u32) -> u64 {
    if matches!(LIGHT_ROLE.get(), 1 | 4) {
        LIGHT.raise(LIGHT_EPOCH.get(), PAST_46 | PAST_47);
    }
    marker(ctx, id)
}

/// The step that reads the history A writes: B waits until A passed 0x46.
extern "system" fn light_at_49b(a: usize, b: usize, c: usize, d: usize) -> u64 {
    if LIGHT_ROLE.get() == 2 {
        wait_on(&LIGHT, LIGHT_EPOCH.get(), PAST_46, "the lighting's part B");
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the call's own callee (its site was checked).
    let f: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(base + AT_49B.callee) };
    let result = f(a, b, c, d);
    if LIGHT_ROLE.get() == 2 && FIX_MIRRORS.load(Ordering::Relaxed) {
        // SAFETY: B's recording thread; the binders compared at install.
        unsafe {
            let gctx = ((tls_block() + TLS_GCTX) as *const usize).read();
            if gctx != 0 {
                let bind_uav: extern "system" fn(usize, u8) = std::mem::transmute(base + MIRROR_BIND_UAV);
                bind_uav(gctx, 0);
                bind_mirrors(base, gctx);
            }
        }
    }
    result
}

/// Marker 0x4e: two parts' B waits until A is done.
extern "system" fn light_at_4e(ctx: usize, id: u32) -> u64 {
    if LIGHT_ROLE.get() == 2 {
        wait_on(&LIGHT, LIGHT_EPOCH.get(), A_DONE, "the lighting's part B");
    }
    marker(ctx, id)
}

unsafe extern "C" {
    fn beer_light_at_3f();
    fn beer_light_at_5120();
    fn beer_light_at_49();
    fn beer_light_at_63b4();
    fn beer_scene_at_58();
    fn beer_scene_at_6d();
}

// Called in place of a call in the lighting body: the decider (`on_*`) says
// 0, and the thunk goes on to the call's own callee with its arguments; or
// an address in the body, and the thunk drops the call's return address and
// jumps there, in the body's own frame (at marker 0x3f with rdi as
// `on_light_at_3f` says: A1's `dil` for A2, the phase object, rbx, for B and
// C, as the body has it where each begins).
std::arch::global_asm!(
    "
    .globl beer_light_at_3f
beer_light_at_3f:
    push rcx
    push rdx
    sub rsp, 0x38
    mov rcx, rbx
    lea rdx, [rsp + 0x20]
    call {on_3f}
    test rax, rax
    jnz 1f
    add rsp, 0x38
    pop rdx
    pop rcx
    mov rax, [rip + {marker}]
    jmp rax
1:
    mov r10, [rsp + 0x20]
    add rsp, 0x38
    pop rdx
    pop rcx
    add rsp, 8
    mov rdi, r10
    jmp rax

    .globl beer_light_at_5120
beer_light_at_5120:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_5120}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {to_5120}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl beer_light_at_49
beer_light_at_49:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_49}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl beer_light_at_63b4
beer_light_at_63b4:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_63b4}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {to_63b4}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl beer_scene_at_58
beer_scene_at_58:
    push rcx
    push rdx
    sub rsp, 0x28
    mov rcx, rdi
    call {on_58}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl beer_scene_at_6d
beer_scene_at_6d:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_6d}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax
    ",
    on_3f = sym on_light_at_3f,
    on_5120 = sym on_light_at_5120,
    on_49 = sym on_light_at_49,
    on_63b4 = sym on_light_at_63b4,
    on_58 = sym on_scene_at_58,
    on_6d = sym on_scene_at_6d,
    marker = sym MARKER_AT,
    to_5120 = sym AT_5120_TO,
    to_63b4 = sym AT_63B4_TO,
);

/// The sites `ways` parts need, and what each is replaced by.
fn lighting_sites(ways: u8) -> Vec<(&'static Site, usize)> {
    let mut sites: Vec<(&'static Site, usize)> = vec![
        (&AT_3F, beer_light_at_3f as *const () as usize),
        (&AT_47, light_at_47 as *const () as usize),
        (&AT_49, beer_light_at_49 as *const () as usize),
        (&AT_49B, light_at_49b as *const () as usize),
        (&AT_4E, light_at_4e as *const () as usize),
    ];
    if ways >= 3 {
        sites.push((&AT_48, light_at_48 as *const () as usize));
        sites.push((&AT_63B4, beer_light_at_63b4 as *const () as usize));
    }
    if ways >= 4 {
        sites.push((&AT_5120, beer_light_at_5120 as *const () as usize));
    }
    sites
}

/// The callee a call's 5 bytes at title+`at` name.
#[cfg(test)]
fn callee(at: usize, old: &[u8; 5]) -> usize {
    let rel = i32::from_le_bytes([old[1], old[2], old[3], old[4]]);
    (at + 5).wrapping_add_signed(rel as isize)
}

/// Every site's 5 bytes as this build has them, then each replaced; on a
/// failure the ones replaced are put back.
///
/// # Safety
/// `base` is the mapped image and no title code runs yet.
unsafe fn place_sites(base: usize, sites: &[(&Site, usize)]) -> Result<(), String> {
    // SAFETY: mapped code (by contract).
    let differs = sites
        .iter()
        .find(|(s, _)| unsafe { std::slice::from_raw_parts((base + s.at) as *const u8, 5) } != s.old);
    if let Some((s, _)) = differs {
        return Err(format!("the call at title+{:#x} is not this build's", s.at));
    }
    for (k, (s, hook)) in sites.iter().enumerate() {
        // SAFETY: by contract; the bytes were compared.
        if let Err(e) = unsafe { beer_loader::call_site(base + s.at, &s.old, *hook) } {
            for (s, _) in &sites[..k] {
                // SAFETY: as above; our own call put back.
                let placed: [u8; 5] = unsafe { std::slice::from_raw_parts((base + s.at) as *const u8, 5) }
                    .try_into()
                    .unwrap_or(s.old);
                if unsafe { beer_loader::patch(base + s.at, &placed, &s.old) }.is_err() {
                    tracing::error!("render phase split: the call at title+{:#x} could not be put back", s.at);
                }
            }
            return Err(format!("the call at title+{:#x} not replaced: {e}", s.at));
        }
    }
    Ok(())
}

/// `free_phase` detoured, once (any split needs it).
///
/// # Safety
/// As [`place_sites`].
unsafe fn place_free(base: usize) -> Result<(), String> {
    static PLACED: OnceLock<Result<(), String>> = OnceLock::new();
    PLACED
        .get_or_init(|| {
            // SAFETY: by contract.
            unsafe {
                if std::slice::from_raw_parts((base + FREE_CLEAR_AT) as *const u8, FREE_CLEAR_OLD.len()) != FREE_CLEAR_OLD {
                    return Err(format!("free_phase at title+{FREE_PHASE:#x} is not this build's"));
                }
                match beer_loader::function_ends(base, &[FREE_PHASE as u32]).first().copied().flatten() {
                    Some(FREE_PHASE_END) => {}
                    _ => return Err(format!("free_phase at title+{FREE_PHASE:#x} does not end where this build's does")),
                }
                beer_loader::detour_found(
                    base + FREE_PHASE,
                    base + FREE_PHASE_END as usize,
                    free_phase as *const () as usize,
                    &FREE_ORIGINAL,
                )
                .map_err(|e| format!("free_phase at title+{FREE_PHASE:#x} not detoured: {e}"))
            }
        })
        .clone()
}

/// Places the splits asked for, after the scheduler's install found this
/// build and replaced the worker loop's call of `subrender_exec_task`.
///
/// # Safety
/// `base` is the mapped image and no title code runs yet.
pub(super) unsafe fn install(base: usize) {
    let Some(tls) = beer_loader::title_tls_index() else {
        tracing::warn!("render phase split: the title's TLS index is not known; nothing placed");
        return;
    };
    TLS_INDEX.store(tls as usize, Ordering::Relaxed);
    MARKER_AT.store(base + MARKER, Ordering::Relaxed);
    AT_5120_TO.store(base + AT_5120.callee, Ordering::Relaxed);
    AT_63B4_TO.store(base + AT_63B4.callee, Ordering::Relaxed);
    let fixes = fixes_asked();
    if scene_asked() {
        let sites = [
            (&AT_58, beer_scene_at_58 as *const () as usize),
            (&AT_6D, beer_scene_at_6d as *const () as usize),
        ];
        // SAFETY: by contract (the image is mapped).
        let end_rt = match unsafe { first_differing(base, std::slice::from_ref(&END_RT_CHECK)) } {
            Some(at) if fixes => Err(format!("EndRenderTargets at title+{at:#x} is not this build's")),
            _ => Ok(()),
        };
        // SAFETY: by contract.
        match end_rt.and_then(|()| unsafe { place_free(base).and_then(|()| place_sites(base, &sites)) }) {
            Ok(()) => {
                FIX_END_RT.store(fixes, Ordering::Release);
                SCENE_PLACED.store(true, Ordering::Release);
                tracing::info!(
                    "phase 11 split: render phase 11 runs as two parts, B after A has started (BEER_P11_SPLIT=1; off by \
                     default)"
                );
            }
            Err(e) => tracing::warn!("phase 11 split: {e}; off, the title left as it is"),
        }
    }
    let mut ways = lighting_asked();
    if ways == 0 {
        return;
    }
    if fixes {
        // SAFETY: by contract (the image is mapped).
        if let Some(at) = unsafe { first_differing(base, &MIRROR_CHECKS) } {
            tracing::warn!(
                "lighting split: the mirrors' binders (title+{at:#x}) are not this build's; off, the title left as it is \
                 (mirrors would draw black)"
            );
            return;
        }
        // SAFETY: as above.
        if ways == 4 && let Some(at) = unsafe { first_differing(base, &DIL_CHECKS) } {
            tracing::warn!("lighting split: A1's lighting test at title+{at:#x} is not this build's; three parts, not four");
            ways = 3;
        }
    }
    // SAFETY: by contract.
    let placed = unsafe { place_free(base).and_then(|()| place_sites(base, &lighting_sites(ways))) };
    match placed {
        Ok(()) => {
            FIX_DIL.store(fixes && ways == 4, Ordering::Release);
            FIX_MIRRORS.store(fixes, Ordering::Release);
            LIGHT_PLACED.store(ways, Ordering::Release);
            tracing::info!(
                parts = ways,
                sync = ?sync(),
                fixes,
                "lighting split: the lighting phase runs as {ways} parts on as many recording threads \
                 (BEER_LIGHTING_SPLIT; off by default)"
            );
        }
        Err(e) => tracing::warn!("lighting split: {e}; off, the title left as it is"),
    }
}

/// Says the split is not placed (the exec call could not be replaced).
pub(super) fn not_placed(why: &str) {
    if asked() {
        tracing::warn!("render phase split: {why}; off");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_read_as_documented() {
        assert_eq!(ways_from(None), 0);
        assert_eq!(ways_from(Some("0")), 0);
        assert_eq!(ways_from(Some(" 1 ")), 4);
        assert_eq!(ways_from(Some("4")), 4);
        assert_eq!(ways_from(Some("3")), 3);
        assert_eq!(ways_from(Some("2")), 2);
        assert_eq!(ways_from(Some("7")), 0);
        assert_eq!(sync_from(None), CWaits::Past46);
        assert_eq!(sync_from(Some("")), CWaits::Past46);
        assert_eq!(sync_from(Some("unknown")), CWaits::Past46);
        assert_eq!(sync_from(Some("none")), CWaits::None);
        assert_eq!(sync_from(Some("0")), CWaits::None);
        assert_eq!(sync_from(Some("past47")), CWaits::Past47);
        assert_eq!(sync_from(Some("FULL")), CWaits::Full);
        assert_eq!(c_waits_for(CWaits::Full), A_DONE | B_DONE);
        assert_eq!(c_waits_for(CWaits::None), 0);
    }

    #[test]
    fn the_sites_call_what_the_build_calls_there() {
        for s in [&AT_3F, &AT_47, &AT_48, &AT_49, &AT_49B, &AT_63B4, &AT_4E, &AT_5120, &AT_58, &AT_6D] {
            assert_eq!(callee(s.at, &s.old), s.callee, "title+{:#x}", s.at);
        }
        // The cuts lie in the body's order.
        let order = [AT_3F.at, AT_5120.at, AT_47.at, AT_48.at, AT_49.at, AT_49B.at, AT_63B4.at, AT_4E.at, LIGHTING_END];
        assert!(order.windows(2).all(|w| w[0] < w[1]));
        assert!(LIGHTING_B < AT_49.at && LIGHTING_C < AT_63B4.at && LIGHTING_A2 == AT_5120.at);
        assert_eq!(lighting_sites(2).len(), 5);
        assert_eq!(lighting_sites(3).len(), 7);
        assert_eq!(lighting_sites(4).len(), 8);
        assert!(SCENE_FN < SCENE_BODY && SCENE_BODY < AT_58.at && AT_58.at < SCENE_PART_B && SCENE_PART_B < AT_6D.at);
        assert!(AT_6D.at < SCENE_END);
    }

    #[test]
    fn phase_11s_b_follows_a_and_waits_until_a_has_started() {
        let base = 0x1_4000_0000;
        let count = Box::new(0i32);
        let dependency = Box::into_raw(count) as usize;
        let scene = phase(dependency, base + SCENE_FN, SCENE_ID);
        let other = phase(0, base + 0x100, 30);
        let (p, o) = (&*scene as *const PhaseRecord as usize, &*other as *const PhaseRecord as usize);
        let mut list = List::new(10, &[o, p, o, o], &[]);
        assert!(unsafe { split_scene(list.at(), base) });
        assert_eq!(list.queued(), [o, p, SCENE_B.at(), o, o]);
        // The dependency not yet met: B is held, A not.
        assert!(held(Part::SceneB) && !held(Part::Scene));
        assert_eq!(part(SCENE_B.at(), 0), Part::SceneB);
        assert_eq!(part(p, SCENE_FN), Part::Scene);
        // A starts: B may go.
        SCENE.raise(SCENE.epoch(), READY);
        assert!(!held(Part::SceneB));
        // Not split twice.
        assert!(!unsafe { split_scene(list.at(), base) });
        // Its dependency already met at the frame's start: B is free from the start.
        // SAFETY: the test's own count.
        unsafe { (dependency as *mut i32).write(-1) };
        let mut met = List::new(0, &[o, p, o, o], &[]);
        assert!(unsafe { split_scene(met.at(), base) });
        assert!(!held(Part::SceneB));
        // Phase 11 on the render thread itself: left alone.
        let mut serial = List::new(0, &[o, p, o, o], &[SCENE_ID]);
        assert!(!unsafe { split_scene(serial.at(), base) });
    }

    #[test]
    fn a_held_b_is_never_taken_ahead_of_a() {
        use super::super::dynpop::{Queued, pick};
        let q = |number, ready, weight| Queued { number: Some(number), ready, weight };
        // A waits on its dependency at the head, B (held: not ready) right
        // behind it, light ready work after: the pop takes the light work.
        let queue = [q(10, false, 4_800), q(11, false, 5_200), q(12, true, 300)];
        assert_eq!(pick(&queue, 60), 2);
        // Only B and A, neither ready: the head, A, as queued.
        assert_eq!(pick(&queue[..2], 60), 0);
    }

    #[test]
    fn a2s_dil_is_a1s_test_of_the_lighting_state() {
        let null: usize = 0;
        assert_eq!(unsafe { a2_dil(&null) }, 0);
        let mut state = vec![0u8; 0x260];
        let cell = state.as_ptr() as usize;
        unsafe {
            assert_eq!(a2_dil(&cell), 0);
            (state.as_mut_ptr().add(0x248) as *mut u64).write(0x1234);
            assert_eq!(a2_dil(&cell), 0, "a shadow map but no lights");
            (state.as_mut_ptr().add(0x8) as *mut u32).write(1);
            assert_eq!(a2_dil(&cell), 1);
            (state.as_mut_ptr().add(0x248) as *mut u64).write(0);
            assert_eq!(a2_dil(&cell), 0, "lights but no shadow map");
        }
    }

    #[test]
    fn ending_render_targets_clears_only_an_open_flag() {
        unsafe { end_render_targets(0) };
        let mut gctx = vec![0u8; RT_ACTIVE + 1];
        let at = gctx.as_mut_ptr() as usize;
        gctx[RT_ACTIVE] = 1;
        unsafe { end_render_targets(at) };
        assert_eq!(gctx[RT_ACTIVE], 0);
        gctx[RT_ACTIVE] = 2;
        unsafe { end_render_targets(at) };
        assert_eq!(gctx[RT_ACTIVE], 2);
    }

    #[test]
    fn the_mirrors_blend_is_laid_out_as_the_title_writes_it() {
        let got = mirror_blend([1.0, 2.0, 3.0, 4.0, 6.0], 0.5, 2.0, 4.0, |x| x);
        assert_eq!(got, [1.0, 2.0, 3.0, 4.0, 6.0, 0.0, 0.0, 0.0, -0.25, -0.25, 0.0, 0.0]);
    }

    #[test]
    fn c_is_held_until_what_it_waits_for() {
        let s = Signals::new();
        assert!(!c_held(&s, CWaits::Past46), "before any frame nothing waits");
        let e = s.start(0);
        assert!(c_held(&s, CWaits::Past46) && c_held(&s, CWaits::Full));
        assert!(!c_held(&s, CWaits::None));
        s.raise(e, PAST_46);
        assert!(!c_held(&s, CWaits::Past46) && c_held(&s, CWaits::Past47));
        assert!(!held(Part::LightingB) && !held(Part::LightingA2));
    }

    #[test]
    fn the_checks_name_the_bytes_this_build_has() {
        // The first check's own `mov rax, [rip + disp]` names the lighting-state cell.
        let dil = DIL_CHECKS[0].expected;
        let disp = i32::from_le_bytes([dil[3], dil[4], dil[5], dil[6]]);
        assert_eq!((DIL_CHECKS[0].rva + 7).wrapping_add_signed(disp as isize), LIGHT_STATE);
        // A2 begins after A1's `and dil, sil`, and B after the last test and its `mov rdi, rbx`.
        assert!(DIL_CHECKS[1].rva < LIGHTING_A2 && LIGHTING_A2 < DIL_CHECKS[2].rva);
        assert!(DIL_CHECKS[4].rva + DIL_CHECKS[4].expected.len() <= LIGHTING_B);
        assert_eq!(END_RT_CHECK.expected[2..5], [0x7C, 0x23, 0x01]);
        assert_eq!(RT_ACTIVE, 0x1_237C);
        // A buffer holding the expected bytes passes, one changed byte does not.
        let mut image = vec![0u8; 0x100];
        let checks = [ByteCheck { rva: 0x10, expected: &[1, 2, 3] }, ByteCheck { rva: 0x40, expected: &[4] }];
        image[0x10..0x13].copy_from_slice(&[1, 2, 3]);
        image[0x40] = 4;
        let base = image.as_ptr() as usize;
        assert_eq!(unsafe { first_differing(base, &checks) }, None);
        image[0x41 - 1] = 5;
        assert_eq!(unsafe { first_differing(base, &checks) }, Some(0x40));
    }

    #[test]
    fn signals_belong_to_their_frame() {
        let s = Signals::new();
        assert!(s.raised(0xFF), "before any frame nothing waits");
        let e1 = s.start(0);
        assert!(!s.raised(PAST_46));
        s.raise(e1, PAST_46);
        assert!(s.raised(PAST_46) && !s.raised(A_DONE));
        assert_eq!(s.wait(e1, PAST_46, Duration::ZERO), Waited::Met);
        let e2 = s.start(0);
        // A late part of the last frame raises nothing in this one.
        s.raise(e1, A_DONE);
        assert!(!s.raised(A_DONE));
        assert_eq!(s.wait(e1, A_DONE, Duration::from_secs(5)), Waited::Over, "the last frame's waiter goes");
        assert_eq!(s.wait(e2, A_DONE, Duration::from_millis(20)), Waited::TimedOut);
    }

    #[test]
    fn a_waiter_wakes_when_raised_or_when_the_frame_ends() {
        static S: Signals = Signals::new();
        let e = S.start(0);
        let waiter = std::thread::spawn(move || S.wait(e, A_DONE, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        S.raise(e, A_DONE);
        assert_eq!(waiter.join().unwrap(), Waited::Met);
        let e = S.start(0);
        let waiter = std::thread::spawn(move || S.wait(e, B_DONE, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        S.start(0);
        assert_eq!(waiter.join().unwrap(), Waited::Over);
    }

    #[test]
    fn a_wait_that_runs_out_is_counted_and_goes_on() {
        static S: Signals = Signals::new();
        let e = S.start(0);
        let before = TIMEOUTS.load(Ordering::Relaxed);
        let start = Instant::now();
        wait_on(&S, e, A_DONE, "a test part");
        assert!(start.elapsed() >= WAIT_MOST);
        assert!(TIMEOUTS.load(Ordering::Relaxed) > before);
        assert!(take_waited_us() >= WAIT_MOST.as_micros() as u64);
        assert_eq!(take_waited_us(), 0);
    }

    /// A phase list as the title lays it out, with `phases` queued from
    /// read index `read`.
    struct List {
        bytes: Vec<u64>,
        flags: Vec<u32>,
    }

    impl List {
        fn new(read: u32, phases: &[usize], serial: &[u32]) -> Self {
            let mut flags = vec![0u32; 128];
            for &pid in serial {
                flags[pid as usize] = SERIAL;
            }
            let mut list = Self { bytes: vec![0u64; 0x540 / 8], flags };
            let at = list.at();
            unsafe {
                for (k, &p) in phases.iter().enumerate() {
                    ((at + LIST_PHASES) as *mut usize).add((read as usize + 1 + k) % 128).write(p);
                }
                ((at + LIST_READ) as *mut u32).write(read);
                ((at + LIST_WRITE) as *mut u32).write((read + phases.len() as u32) % 128);
                ((at + LIST_COUNT) as *mut u32).write(phases.len() as u32);
                ((at + LIST_FLAGS) as *mut usize).write(list.flags.as_ptr() as usize);
            }
            list
        }

        fn at(&mut self) -> usize {
            self.bytes.as_mut_ptr() as usize
        }

        fn queued(&mut self) -> Vec<usize> {
            let at = self.at();
            let n = unsafe { ((at + LIST_COUNT) as *const u32).read() } as usize;
            let (read, write) = unsafe { (((at + LIST_READ) as *const u32).read(), ((at + LIST_WRITE) as *const u32).read()) };
            assert_eq!((read as usize + n) % 128, write as usize % 128, "the indices agree with the count");
            (0..n).map(|k| unsafe { phase_at(at, k) }).collect()
        }
    }

    fn phase(dependency: usize, function: usize, pid: u32) -> Box<PhaseRecord> {
        Box::new(PhaseRecord { dependency, function, this: 0x1234, arg: 7, id: pid, rest: [0; 4] })
    }

    #[test]
    fn the_parts_follow_the_lighting_phase_in_the_list() {
        let base = 0x1_4000_0000;
        let others: Vec<Box<PhaseRecord>> = (0..5).map(|k| phase(0, base + 0x100 * k, 30 + k as u32)).collect();
        let light = phase(0, base + LIGHTING, 1);
        let at = |p: &PhaseRecord| p as *const PhaseRecord as usize;
        let queued = [at(&others[0]), at(&others[1]), at(&light), 0, at(&others[2]), at(&others[3])];
        // The read index near the ring's end: the insert wraps.
        let mut list = List::new(124, &queued, &[]);
        let ways = unsafe { split_lighting(list.at(), base, 4) };
        assert_eq!(ways, 4);
        let got = list.queued();
        assert_eq!(got, [queued[0], queued[1], queued[2], LIGHT_A2.at(), LIGHT_B.at(), LIGHT_C.at(), 0, queued[4], queued[5]]);
        for r in [&LIGHT_A2, &LIGHT_B, &LIGHT_C] {
            let p = unsafe { &*r.0.get() };
            assert_eq!((p.dependency, p.function, p.this, p.arg, p.id), (0, lighting_entry as *const () as usize, 0x1234, 7, 1));
        }
        assert!(!LIGHT.raised(PAST_46), "a new frame's signals");
        // A list with our records already in it is not split twice.
        let mut again = List::new(0, &got, &[]);
        assert_eq!(unsafe { split_lighting(again.at(), base, 4) }, 0);
        assert_eq!(again.queued(), got);
        let _ = &others;
    }

    #[test]
    fn a_list_that_cannot_take_the_parts_is_left_alone() {
        let base = 0x1_4000_0000;
        let light = phase(0, base + LIGHTING, 1);
        let other = phase(0, base + 0x100, 30);
        let (l, o) = (&*light as *const PhaseRecord as usize, &*other as *const PhaseRecord as usize);
        // Too few.
        let mut few = List::new(0, &[o, l, o], &[]);
        assert_eq!(unsafe { split_lighting(few.at(), base, 2) }, 0);
        // The lighting phase on the render thread itself.
        let mut serial = List::new(0, &[o, l, o, o], &[1]);
        assert_eq!(unsafe { split_lighting(serial.at(), base, 2) }, 0);
        assert_eq!(serial.queued(), [o, l, o, o]);
        // Full.
        let full: Vec<usize> = std::iter::once(l).chain(std::iter::repeat_n(o, 119)).collect();
        let mut full_list = List::new(3, &full, &[]);
        assert_eq!(unsafe { split_lighting(full_list.at(), base, 4) }, 0);
        // The lighting phase waiting on a dependency: not this split's.
        let dependent = phase(0x5000, base + LIGHTING, 1);
        let d = &*dependent as *const PhaseRecord as usize;
        let mut dep = List::new(0, &[o, d, o, o], &[]);
        assert_eq!(unsafe { split_lighting(dep.at(), base, 2) }, 0);
    }

    #[test]
    fn parts_are_weighed_apart_from_the_whole_phase() {
        assert_eq!(part(0, LIGHTING), Part::None);
        assert_eq!(part(0x10, LIGHTING), Part::Lighting);
        assert_eq!(part(LIGHT_B.at(), 0x7777), Part::LightingB);
        assert_eq!(part(0x10, 0x93_cd10), Part::None);
        assert_eq!(key(Part::None, 78, 0x93_cd10), (78, 0x93_cd10));
        let keys = [key(Part::LightingA2, 1, 0), key(Part::LightingC, 1, 0), key(Part::LightingB, 1, 0)];
        assert!(keys.iter().all(|&(pid, f)| pid == 1 && f >= KEYS && f != LIGHTING));
        assert_eq!(seed(Part::LightingA2), Some(6_000));
        assert_eq!(seed(Part::LightingC), Some(5_500));
        assert_eq!(seed(Part::None), None);
        assert!(lighting(Part::LightingB) && !lighting(Part::LightingC) && !lighting(Part::None));
    }
}
