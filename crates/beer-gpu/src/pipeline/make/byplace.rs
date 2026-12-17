//! `BEER_PIPELINE_BY_PLACE=1` (off by default): graphics pipelines made
//! ahead of their first draw by where the player stands, and given back
//! once the player is away.
//!
//! A graphics pipeline that nothing has drawn with yet in a run is made for
//! its blob at the start and released ([`Pending::make`]); its first draw
//! makes it again from the blob on the thread that asks, a few to tens of
//! milliseconds, and a street turned into for the first time asks for dozens
//! at once. The pipelines drawn in earlier runs are kept from the start
//! (the drawn preload), but only while memory allows, and not at all with
//! `BEER_LAZY_PIPELINES=1`.
//!
//! So each first ask in play is written down with the cell the player
//! stood in (25 m x 25 m, 8 m high, so floors above and below are cells of
//! their own) in `place-pipelines.txt` in the pipeline cache folder, a list
//! that only grows ([`LIBRARY_CAP`] pairs and [`FILE_CAP_BYTES`] at most).
//! In later runs, while the player moves, the pipelines of the cells around
//! (100 m on foot, 150 m in a vehicle) are made from their blobs on a thread
//! of this module before a draw asks, and kept.
//!
//! How it lives with the rest of the makers:
//!
//! - What is made already (the drawn preload, `BEER_KEEP_GRAPHICS_PIPELINES`,
//!   a draw) is passed over: the warm list wins.
//! - Only a pipeline no one has queued, asked for or is making is taken, and
//!   it is taken under the queue's lock as a title thread takes one
//!   ([`super::claim`]): the workers and title threads pass it over from then
//!   on, and a draw that asks meanwhile waits for this make, never a second.
//! - Never compiled from scratch ahead: one whose blob is not known to be on
//!   disk is left to its first draw.
//! - Lowest priority: one thread at the lowest priority, one make at a time,
//!   only in play, only while no draw is asking for a pipeline and no title
//!   thread waits for or makes one, and only over the drawn preload's memory
//!   floor. These makes are not in the workers' queue, so nothing waits for
//!   them (`wait_until_all_made`, the progress count, the watchdog feeding).
//! - A mesh pipeline made here is drawn with once here (`BEER_MESH_WARM`).
//!
//! Given back (`super::release`; on unless `BEER_PIPELINE_BY_PLACE_RELEASE=0`),
//! every [`RELEASE_EVERY`] while the player's position is known:
//!
//! - one made ahead and never asked for, once the place it was made for is
//!   [`RELEASE_FOOT_M`] (on foot) / [`RELEASE_CAR_M`] (in a vehicle) away
//!   and no cell near the player wants it;
//! - one asked for and unused for [`IDLE_FRAMES`] frames whose every known
//!   cell is that far, unless it is general ([`general`]: wanted
//!   everywhere), held after a late re-ask ([`reask`]), or used in half the
//!   frames since its first ask (it joins the general ones then). One the
//!   list of places does not know is kept: nothing would make it ahead again.
//! - under memory pressure, the oldest unused for five minutes ([`pressure`]).
//!
//! Nothing is given back while a cinematic runs ([`camera`]), whose camera's
//! cells are made ahead as the player's are. A released pipeline's next ask
//! makes it again from its blob; the player coming back makes it ahead
//! again.
//!
//! Memory: what is made ahead and not asked for yet is held; at most
//! `BEER_PIPELINE_BY_PLACE_MAX` (default [`BUDGET_DEFAULT`]) at once, leaving
//! that count when a draw asks or when it is given back out of range. The
//! queue of keys to make ahead holds [`QUEUE_CAP`] at most, and the keys
//! handed over are forgotten out of range, so both run empty when the player
//! leaves or stands still; the first asks, uses again and returns waiting to
//! be written down are [`ASKS_CAP`] at most each and taken every quarter
//! second. Released host pipelines wait [`release::GRAVE_FRAMES`] frames
//! before they are let go, at most [`release::GRAVE_CAP`]. The counts are in
//! the 30 s line.
//!
//! The player's position is read from the title's globals
//! (`beer_game::hooks::PlayerPosition`) every quarter second, each read
//! through `ReadProcessMemory`, so a stale pointer reads as nothing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::release::{self, Back, Dropped};
use super::{MAKING, NOT_QUEUED, Pending, QUEUE, REQUESTED};

/// `BEER_PIPELINE_BY_PLACE_CAMERA`: the camera's place during cinematics.
pub(in crate::pipeline) mod camera;
/// The pipelines wanted everywhere, never given back.
mod general;
/// `BEER_PIPELINE_BY_PLACE_PRESSURE`: given back under memory pressure.
mod pressure;
/// `BEER_PIPELINE_BY_PLACE_REASK`: the re-ask rules.
mod reask;

/// A cell of the world: x, y (25 m), z (8 m).
type Cell = (i32, i32, i32);

const CELL_XY: f32 = 25.0;
const CELL_Z: f32 = 8.0;

/// A pipeline's key ([`super::key_of`]: 32 hex digits) as a number.
type Key = u128;

const FILE: &str = "place-pipelines.txt";
/// Most pairs of a cell and a key read, learned and written.
const LIBRARY_CAP: usize = 100_000;
/// The file is not appended to past this size.
const FILE_CAP_BYTES: u64 = 8 << 20;
/// Most keys waiting to be made ahead.
const QUEUE_CAP: usize = 1024;
/// Most first asks (and uses again, returns) waiting to be written down.
const ASKS_CAP: usize = 4096;
/// Most keys one pass around the player plans.
const PLAN_MAX: usize = 2048;
/// Pipelines made ahead and not asked for yet, at most, by default.
const BUDGET_DEFAULT: usize = 2000;
/// The rings are scanned again in the same cell after this long.
const RESCAN: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(250);
/// Most time a tick spends making ahead.
const SLICE: Duration = Duration::from_millis(200);
/// How often the release looks.
const RELEASE_EVERY: Duration = Duration::from_secs(5);
/// Frames a pipeline must have gone unused before its release out of range.
const IDLE_FRAMES: u64 = 600;
/// Released only when every cell it was seen in is this far, m.
const RELEASE_FOOT_M: f32 = 300.0;
const RELEASE_CAR_M: f32 = 400.0;
// Past the rings (100 m / 150 m), so nothing made ahead for where the player
// is now is given back.
const _: () = assert!(RELEASE_FOOT_M > 100.0 && RELEASE_CAR_M > 150.0);
/// Most released out of range in one look.
const RELEASE_MAX: usize = 512;
/// Asked for within this many seconds of entering the world: general.
const ENTRY_SECS: f64 = 30.0;
/// Seen in cells this far apart: general.
const SPREAD_M: f32 = 100.0;

/// `BEER_PIPELINE_BY_PLACE=1`, read once.
fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("BEER_PIPELINE_BY_PLACE").is_ok_and(|v| v.trim() == "1"))
}

/// `BEER_PIPELINE_BY_PLACE_RELEASE`: the release out of range, on unless `0` (read once).
fn release_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("BEER_PIPELINE_BY_PLACE_RELEASE").is_ok_and(|v| v.trim() == "0");
        if off {
            tracing::info!("pipelines by place: nothing is given back out of range (BEER_PIPELINE_BY_PLACE_RELEASE=0)");
        }
        !off
    })
}

/// `BEER_PIPELINE_BY_PLACE_MAX`: most pipelines held made ahead and not asked for.
fn budget() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("BEER_PIPELINE_BY_PLACE_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(BUDGET_DEFAULT, |n| n.min(20_000))
    })
}

/// The thread runs ([`install`]): first asks are written down.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Host pipelines made ahead and kept with no ask yet (`Pending::make`).
pub(in crate::pipeline) static KEPT: AtomicU64 = AtomicU64::new(0);
/// Made ahead (taken by this module) and not asked for yet: the budget's count.
static HELD: AtomicU64 = AtomicU64::new(0);

/// First asks since the last tick, as keys.
static ASKS: Mutex<Vec<Key>> = Mutex::new(Vec::new());
/// Keys used again after an idle gap since the last tick ([`note_again`]).
static AGAIN: Mutex<Vec<Key>> = Mutex::new(Vec::new());
/// First asks after a release since the last tick ([`note_back`]): the key,
/// whether it was made by then, how its ask waits.
static BACKS: Mutex<Vec<(Key, bool, Option<Back>)>> = Mutex::new(Vec::new());
/// Pairs learned and not on disk yet.
static FRESH: Mutex<Vec<(Cell, Key)>> = Mutex::new(Vec::new());

/// Counts for the 30 s line.
#[derive(Clone, Copy)]
enum C {
    /// Pairs learned this run.
    Noted,
    /// First asks with no position (menus, loading).
    NoPosition,
    /// First asks not written down, [`ASKS`] full.
    AsksDropped,
    /// Keys handed to the queue.
    Queued,
    /// Keys not queued, the queue or budget full.
    OverCap,
    /// Taken and made ahead.
    Made,
    /// First asks of one made ahead: made by then, or being made.
    Ready,
    Late,
    /// Passed over: made already, no blob on disk, taken by others, not of this run.
    MadeAlready,
    NoBlob,
    Busy,
    Unknown,
    /// Ticks that stopped making for a draw's ask, or for memory.
    DemandPauses,
    MemoryPauses,
    /// Asked for, released, and made ahead again here.
    MadeAgain,
    /// Released out of range (asked for before), and made ahead never asked for, dropped.
    Released,
    DroppedAhead,
    /// First asks after a release: made again by then, or not.
    BackReady,
    BackLate,
    /// Places written down again for a use after an idle gap.
    NotedAgain,
    /// Release looks passed over: a cinematic, the grave full.
    ReleaseHeld,
    GraveFull,
}
const COUNTS: usize = 22;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

fn count(c: C, n: u64) {
    COUNT[c as usize].fetch_add(n, Ordering::Relaxed);
}

fn counted(c: C) -> u64 {
    COUNT[c as usize].load(Ordering::Relaxed)
}

fn parse_key(text: &str) -> Option<Key> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Key::from_str_radix(text, 16).ok()
}

fn key_text(key: Key) -> String {
    format!("{key:032x}")
}

fn cell_of(p: [f32; 3]) -> Cell {
    ((p[0] / CELL_XY).floor() as i32, (p[1] / CELL_XY).floor() as i32, (p[2] / CELL_Z).floor() as i32)
}

/// How far the middle of cell `c` is from `p`, horizontally, m.
fn horizontal(c: Cell, p: [f32; 3]) -> f32 {
    let mx = c.0 as f32 * CELL_XY + CELL_XY / 2.0;
    let my = c.1 as f32 * CELL_XY + CELL_XY / 2.0;
    (mx - p[0]).hypot(my - p[1])
}

/// Whether one of `cells` is nearer `p` than `r` m.
fn within(cells: &[Cell], p: [f32; 3], r: f32) -> bool {
    cells.iter().any(|c| horizontal(*c, p) < r)
}

/// What is kept around the player: [`RELEASE_FOOT_M`] / [`RELEASE_CAR_M`].
fn keep_radius(car: bool) -> f32 {
    if car { RELEASE_CAR_M } else { RELEASE_FOOT_M }
}

/// Whether cells lie [`SPREAD_M`] or more apart (their bounding box's diagonal).
fn spread(cells: &[Cell]) -> bool {
    let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    for c in cells {
        x0 = x0.min(c.0);
        x1 = x1.max(c.0);
        y0 = y0.min(c.1);
        y1 = y1.max(c.1);
    }
    let dx = (x1 - x0) as f32 * CELL_XY;
    let dy = (y1 - y0) as f32 * CELL_XY;
    cells.len() > 1 && dx.hypot(dy) >= SPREAD_M
}

/// Used in half the frames or more since its first ask, [`IDLE_FRAMES`] on: general (`share`).
fn shared_often(frames_used: u64, since_first: u64) -> bool {
    since_first >= IDLE_FRAMES && frames_used * 2 >= since_first
}

/// Why a first ask's key joins the general pipelines, if it does: asked
/// within [`ENTRY_SECS`] of world entry, or its cells spread ([`spread`]).
fn general_why(since_entry_s: Option<f64>, spread_now: bool) -> Option<general::Why> {
    if since_entry_s.is_some_and(|s| s < ENTRY_SECS) {
        Some(general::Why::Entry)
    } else {
        spread_now.then_some(general::Why::Spread)
    }
}

/// What [`Library::add`] did.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Added {
    New,
    Known,
    Full,
}

/// Which pipelines were first asked for in which cells, and the cells of
/// each pipeline (both bounded by [`LIBRARY_CAP`] pairs).
#[derive(Default)]
struct Library {
    cells: HashMap<Cell, HashSet<Key>>,
    key_cells: HashMap<Key, Vec<Cell>>,
    pairs: usize,
}

impl Library {
    fn add(&mut self, cell: Cell, key: Key) -> Added {
        if self.cells.get(&cell).is_some_and(|keys| keys.contains(&key)) {
            return Added::Known;
        }
        if self.pairs >= LIBRARY_CAP {
            return Added::Full;
        }
        self.cells.entry(cell).or_default().insert(key);
        self.key_cells.entry(key).or_default().push(cell);
        self.pairs += 1;
        Added::New
    }

    /// The file's pairs (`cx cy cz key` a line; others passed over), up to the cap.
    fn parse(text: &str) -> Library {
        let mut lib = Library::default();
        for line in text.lines() {
            let mut it = line.split_ascii_whitespace();
            let (Some(x), Some(y), Some(z), Some(key), None) = (it.next(), it.next(), it.next(), it.next(), it.next())
            else {
                continue;
            };
            let (Ok(x), Ok(y), Ok(z), Some(key)) = (x.parse(), y.parse(), z.parse(), parse_key(key)) else {
                continue;
            };
            if lib.add((x, y, z), key) == Added::Full {
                break;
            }
        }
        lib
    }

    /// The keys of `cells`, each once, in their order, `max` at most.
    fn keys_in(&self, cells: &[Cell], max: usize) -> Vec<Key> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for cell in cells {
            for &key in self.cells.get(cell).into_iter().flatten() {
                if out.len() >= max {
                    return out;
                }
                if seen.insert(key) {
                    out.push(key);
                }
            }
        }
        out
    }

    /// The cells `key` was asked for in, if any.
    fn cells_of(&self, key: Key) -> Option<&[Cell]> {
        self.key_cells.get(&key).map(Vec::as_slice)
    }
}

/// The lines appended to the file for `pairs`.
fn library_lines(pairs: &[(Cell, Key)]) -> String {
    pairs.iter().map(|((x, y, z), key)| format!("{x} {y} {z} {}\n", key_text(*key))).collect()
}

/// The keys waiting to be made ahead, and those handed over, with where
/// the player was then (never queued twice while handed; forgotten once out
/// of range, [`Ahead::forget_out_of_range`], so bounded by the keys near).
struct Ahead {
    queue: VecDeque<Key>,
    handed: HashMap<Key, [f32; 2]>,
    cap: usize,
}

impl Ahead {
    fn new(cap: usize) -> Ahead {
        Ahead { queue: VecDeque::new(), handed: HashMap::new(), cap }
    }

    /// Queues the keys not handed over yet (for the player at `at`), while
    /// the queue has room and fewer than `room` are added; how many were
    /// added and how many were left out for want of room.
    fn plan(&mut self, keys: impl IntoIterator<Item = Key>, room: usize, at: [f32; 3]) -> (usize, usize) {
        let (mut added, mut left) = (0, 0);
        for key in keys {
            if self.handed.contains_key(&key) {
                continue;
            }
            if self.queue.len() >= self.cap || added >= room {
                left += 1;
                continue;
            }
            self.handed.insert(key, [at[0], at[1]]);
            self.queue.push_back(key);
            added += 1;
        }
        (added, left)
    }

    fn pop(&mut self) -> Option<Key> {
        self.queue.pop_front()
    }

    fn len(&self) -> usize {
        self.queue.len()
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Forgets the keys `released` (a release took them: they may be planned again).
    fn forget(&mut self, released: &HashSet<Key>) {
        if released.is_empty() {
            return;
        }
        self.handed.retain(|key, _| !released.contains(key));
        self.queue.retain(|key| !released.contains(key));
    }

    /// The keys handed over [`keep_radius`] or more from `p` and not
    /// `wanted` there: out of the queue and forgotten (they may be planned
    /// again when the player comes back); those of them made ahead and
    /// never asked for are returned, to be dropped.
    fn forget_out_of_range(&mut self, p: [f32; 3], car: bool, wanted: impl Fn(Key) -> bool) -> Vec<Key> {
        let r = keep_radius(car);
        let far: HashSet<Key> = self
            .handed
            .iter()
            .filter(|(key, at)| (at[0] - p[0]).hypot(at[1] - p[1]) >= r && !wanted(**key))
            .map(|(key, _)| *key)
            .collect();
        if far.is_empty() {
            return Vec::new();
        }
        let queued: HashSet<Key> = self.queue.iter().copied().filter(|key| far.contains(key)).collect();
        self.queue.retain(|key| !far.contains(key));
        self.handed.retain(|key, _| !far.contains(key));
        far.into_iter().filter(|key| !queued.contains(key)).collect()
    }
}

/// The cells within reach of `p` (100 m on foot, 150 m in a vehicle,
/// horizontally to the cell's middle; the player's floor and one above and
/// below, two within the nearer half), nearest first (a floor counting 8 m).
fn ring_cells(p: [f32; 3], car: bool) -> Vec<Cell> {
    let far = if car { 150.0f32 } else { 100.0 };
    let near = far / 2.0;
    let c = cell_of(p);
    let reach = (far / CELL_XY).ceil() as i32 + 1;
    let mut out = Vec::new();
    for dx in -reach..=reach {
        for dy in -reach..=reach {
            let mx = (c.0 + dx) as f32 * CELL_XY + CELL_XY / 2.0;
            let my = (c.1 + dy) as f32 * CELL_XY + CELL_XY / 2.0;
            let d = (mx - p[0]).hypot(my - p[1]);
            if d > far + CELL_XY * 0.71 {
                continue;
            }
            let floors: i32 = if d <= near + CELL_XY * 0.71 { 2 } else { 1 };
            for z in -floors..=floors {
                out.push((d + z.unsigned_abs() as f32 * CELL_Z, (c.0 + dx, c.1 + dy, c.2 + z)));
            }
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, cell)| cell).collect()
}

/// Whether the rings are scanned again: a new cell (or on foot / in a
/// vehicle changed), or [`RESCAN`] in the same one.
fn rescan_due(last: Option<(Cell, bool)>, now: (Cell, bool), since_last: Duration) -> bool {
    last != Some(now) || since_last >= RESCAN
}

/// The world position in the character's packed words: x and y within a
/// 32 m sector ([-32, 0]), z as it is, then the sector's x and y as two
/// signed 16-bit numbers (low half x); world = sector * 32 + local. `None`
/// while the world loads (the sector word 0) or for values no place has.
fn unpack(packed: [u32; 4]) -> Option<[f32; 3]> {
    if packed[3] == 0 {
        return None;
    }
    let local = f32::from_bits;
    let sector_x = f32::from(packed[3] as u16 as i16);
    let sector_y = f32::from((packed[3] >> 16) as u16 as i16);
    let p = [sector_x * 32.0 + local(packed[0]), sector_y * 32.0 + local(packed[1]), local(packed[2])];
    let sane = p.iter().all(|v| v.is_finite() && v.abs() < 50_000.0) && p.iter().any(|v| *v != 0.0);
    sane.then_some(p)
}

/// Reads `T` at `at` in this process, or nothing where it is not readable.
fn read<T: Copy + Default>(at: usize) -> Option<T> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if at < 0x10000 {
        return None;
    }
    let mut out = T::default();
    let mut n = 0usize;
    // SAFETY: the copy goes into `out`, of `size_of::<T>()` bytes; the
    // source is checked by the call, which fails on an unreadable page.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, (&mut out as *mut T).cast(), std::mem::size_of::<T>(), &mut n)
    };
    (ok != 0 && n == std::mem::size_of::<T>()).then_some(out)
}

/// The title's globals for the player ([`install`]), as addresses.
struct Addresses {
    ped: usize,
    position_at: usize,
    vehicle: usize,
}

/// The player's position and whether they are in a vehicle.
fn position(a: &Addresses) -> Option<([f32; 3], bool)> {
    let ped: usize = read(a.ped)?;
    let p = unpack(read(ped.checked_add(a.position_at)?)?)?;
    let vehicle: usize = read(a.vehicle).unwrap_or(0);
    Some((p, vehicle != 0))
}

/// Starts the pipelines by place for the title mapped at `base`, with `at`
/// the offsets of its player globals (character, position in it, vehicle),
/// `None` if this build has none. Nothing without `BEER_PIPELINE_BY_PLACE=1`.
pub(in crate::pipeline) fn install(base: usize, at: Option<(usize, usize, usize)>) {
    if !wanted() {
        return;
    }
    let Some((ped, position_at, vehicle)) = at else {
        tracing::warn!("pipelines by place: no player position known for this build, BEER_PIPELINE_BY_PLACE stays off");
        return;
    };
    let a = Addresses { ped: base + ped, position_at, vehicle: base + vehicle };
    RUNNING.store(true, Ordering::SeqCst);
    // The use counters for the release, from the first draw on.
    let releasing = release_on() || pressure::mode() != pressure::Mode::Off;
    release::COUNTING.store(releasing, Ordering::SeqCst);
    let spawned = crate::pipeline::worker_builder().name("beer-pipelines-by-place".into()).spawn(move || run(a));
    match spawned {
        Ok(_) => tracing::info!(
            budget = budget(),
            queue_cap = QUEUE_CAP,
            library_cap = LIBRARY_CAP,
            release = release_on(),
            pressure = ?pressure::mode(),
            general = general::on(),
            reask = reask::on(),
            camera = camera::on(),
            "pipelines by place: on (BEER_PIPELINE_BY_PLACE=1): pipelines first drawn near the player in earlier runs are made ahead, 100 m on foot, 150 m in a vehicle, and given back 300 m / 400 m away"
        ),
        Err(e) => {
            RUNNING.store(false, Ordering::SeqCst);
            release::COUNTING.store(false, Ordering::SeqCst);
            tracing::warn!(error = %e, "pipelines by place: no thread, it stays off");
        }
    }
}

/// Pushes `item` on a queue of the title's threads for the by-place
/// thread, unless it holds [`ASKS_CAP`] already; whether it did.
fn hand<T>(queue: &Mutex<Vec<T>>, item: T) -> bool {
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= ASKS_CAP {
        return false;
    }
    q.push(item);
    true
}

/// A draw or dispatch asked for `p` for the first time in the run
/// (`super::ready`); `made` whether it was made by then.
pub(super) fn first_ask(p: &Pending, made: bool) {
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    if settle_ask(p, &HELD) {
        count(if made { C::Ready } else { C::Late }, 1);
    }
    if p.computes() {
        return;
    }
    let Some(key) = parse_key(&p.key) else { return };
    if !hand(&ASKS, key) {
        count(C::AsksDropped, 1);
    }
}

/// `p` was asked for again after [`release::AGAIN_FRAMES`] idle frames: its
/// place is written down again (it may be used somewhere else).
pub(super) fn note_again(p: &Pending) {
    if !RUNNING.load(Ordering::Relaxed) || p.computes() || p.base.is_some() {
        return;
    }
    if let Some(key) = parse_key(&p.key) {
        hand(&AGAIN, key);
    }
}

/// The first ask after `p` was released: `made` again by then (ahead),
/// `waits` how its ask waits.
pub(super) fn note_back(p: &Pending, made: bool, waits: Option<Back>) {
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    if made && waits == Some(Back::Pressed) {
        pressure::asked_again_made();
    }
    if let Some(key) = parse_key(&p.key) {
        hand(&BACKS, (key, made, waits));
    }
}

/// An ask waited `waited` for one released and marked ([`Back`]); `made` by its end.
pub(super) fn back_waited(back: Back, waited: Duration, made: bool) {
    match back {
        Back::Pressed => pressure::waited(waited, made),
        Back::Reask => reask::waited(waited, made),
    }
}

/// The ask's side of the hand-over of `p` from this module: whether it was
/// held made ahead, which then leaves `held`. Its asked frame is set before
/// (`super::ready`); with [`mark_held`]'s order exactly one of the two
/// takes it out.
fn settle_ask(p: &Pending, held: &AtomicU64) -> bool {
    std::sync::atomic::fence(Ordering::SeqCst);
    if p.by_place.load(Ordering::Relaxed) && p.by_place.swap(false, Ordering::SeqCst) {
        held.fetch_sub(1, Ordering::Relaxed);
        return true;
    }
    false
}

/// This module's side: `p` (taken, not made yet) is held made ahead and
/// counted in `held`, unless a draw asked for it meanwhile; whether it was
/// asked for by then (and is out of `held` again).
fn mark_held(p: &Pending, held: &AtomicU64) -> bool {
    held.fetch_add(1, Ordering::Relaxed);
    p.by_place.store(true, Ordering::SeqCst);
    std::sync::atomic::fence(Ordering::SeqCst);
    if p.asked.load(Ordering::SeqCst) != u64::MAX && p.by_place.swap(false, Ordering::SeqCst) {
        held.fetch_sub(1, Ordering::Relaxed);
        return true;
    }
    false
}

/// What [`make_ahead`] did with a key.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Made,
    MadeAgain,
    MadeAlready,
    NoBlob,
    Busy,
    Unknown,
}

/// The title's pipeline with `key`, if this run has one.
fn lookup(key: &str) -> Option<Arc<Pending>> {
    super::SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(key).cloned()
}

/// Makes the pipeline with `key` here and keeps it, if no one has it in hand
/// and its blob is on disk: one never asked for (held made ahead, in the
/// budget), or one asked for and released since (kept for draws again).
fn make_ahead(key: Key) -> Outcome {
    let text = key_text(key);
    let Some(p) = lookup(&text) else { return Outcome::Unknown };
    if p.computes() || p.shaders.is_empty() || crate::pipeline::skipped_shader(&p.shaders).is_some() {
        return Outcome::Unknown;
    }
    if p.made.get().is_some() {
        return Outcome::MadeAlready;
    }
    let again = p.place.released();
    if p.asked.load(Ordering::Relaxed) != u64::MAX && !again {
        return Outcome::Busy;
    }
    let blob = p.warmed.load(Ordering::Relaxed)
        || crate::pipeline::manifest::expected(&text).is_some_and(|name| crate::pipeline::blobs::on_disk(&name));
    if !blob {
        return Outcome::NoBlob;
    }
    {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED
            || p.made.get().is_some()
            || (p.asked.load(Ordering::Relaxed) != u64::MAX && !again)
        {
            return Outcome::Busy;
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
    }
    // Asked for before: kept for its draws, not held in the budget.
    if p.asked.load(Ordering::SeqCst) != u64::MAX {
        p.make_caught();
        return Outcome::MadeAgain;
    }
    if mark_held(&p, &HELD) {
        count(C::Late, 1);
    }
    p.make_caught();
    Outcome::Made
}

/// Whether a draw wants a pipeline now: one asked for in the queue, a title
/// thread waiting for one or making one; or the startup's bulk making.
fn demand_now() -> bool {
    super::bulk_building()
        || super::IN_WAIT.load(Ordering::Relaxed) > 0
        || super::HERE_NOW.load(Ordering::Relaxed) > 0
        || QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .requested
            .iter()
            .any(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
}

/// Makes the queued keys ahead for at most [`SLICE`], while nothing else wants a pipeline.
fn drain(ahead: &mut Ahead) {
    let began = Instant::now();
    while !ahead.is_empty() && began.elapsed() < SLICE {
        if demand_now() {
            count(C::DemandPauses, 1);
            return;
        }
        if !super::headroom_allows_preload(super::avail_memory_headroom(), super::PRELOAD_DRAWN_FLOOR_BYTES) {
            count(C::MemoryPauses, 1);
            return;
        }
        let Some(key) = ahead.pop() else { return };
        count(
            match make_ahead(key) {
                Outcome::Made => C::Made,
                Outcome::MadeAgain => C::MadeAgain,
                Outcome::MadeAlready => C::MadeAlready,
                Outcome::NoBlob => C::NoBlob,
                Outcome::Busy => C::Busy,
                Outcome::Unknown => C::Unknown,
            },
            1,
        );
    }
}

/// The keys of `keys` as numbers (the release's keys are texts).
fn keys_of(keys: &[String]) -> HashSet<Key> {
    keys.iter().filter_map(|k| parse_key(k)).collect()
}

/// One look of the release, with the player at `p`: what was made ahead
/// and never asked for, out of range now, is dropped; what was asked for,
/// is idle and out of range is given back ([`release::release_idle`]); and
/// under memory pressure the oldest idle ([`pressure`]).
fn release_pass(lib: &Library, ahead: &mut Ahead, p: [f32; 3], car: bool) {
    release::bury(crate::frame::current());
    if camera::holds_release() {
        count(C::ReleaseHeld, 1);
        return;
    }
    if release::grave_full() {
        count(C::GraveFull, 1);
        return;
    }
    let general = general::keys();
    let r = keep_radius(car);
    let near = |key: Key| lib.cells_of(key).is_some_and(|cells| within(cells, p, r));
    if release_on() {
        // Made ahead and never asked for, out of range now: dropped.
        let far = ahead.forget_out_of_range(p, car, |key| general.contains(&key) || near(key));
        let mut dropped = 0u64;
        for key in far {
            if let Some(q) = lookup(&key_text(key))
                && release::drop_ahead(&q, &HELD) == Dropped::Released
            {
                dropped += 1;
            }
        }
        count(C::DroppedAhead, dropped);
        // Asked for and idle, out of range: given back.
        let held: HashSet<Key> = if reask::on() { reask::held() } else { HashSet::new() };
        let now = crate::frame::current();
        let mut share = Vec::new();
        let mut keep = |q: &Pending| -> bool {
            let Some(key) = parse_key(&q.key) else { return true };
            if general.contains(&key) || held.contains(&key) {
                return true;
            }
            // Not known by place: nothing would make it ahead again.
            let Some(cells) = lib.cells_of(key) else { return true };
            if general::on() && shared_often(q.place.frames_used(), now.saturating_sub(q.asked.load(Ordering::Relaxed))) {
                share.push(key);
                return true;
            }
            within(cells, p, r)
        };
        let released = release::release_idle(&mut keep, IDLE_FRAMES, reask::on(), RELEASE_MAX);
        for key in share {
            general::add(key, general::Why::Share);
        }
        if !released.is_empty() || dropped > 0 {
            count(C::Released, released.len() as u64);
            tracing::debug!(
                released = released.len(),
                dropped_ahead = dropped,
                released_total = counted(C::Released),
                dropped_ahead_total = counted(C::DroppedAhead),
                x = format_args!("{:.0}", p[0]),
                y = format_args!("{:.0}", p[1]),
                "pipelines by place: given back out of range"
            );
        }
        ahead.forget(&keys_of(&released));
    }
    if let Some((cutoff, why)) = pressure::due() {
        let radius = if car { pressure::KEEP_CAR_M } else { pressure::KEEP_FOOT_M };
        let mut keep = |q: &Pending| -> bool {
            parse_key(&q.key)
                .is_none_or(|key| general.contains(&key) || lib.cells_of(key).is_some_and(|c| within(c, p, radius)))
        };
        let released = release::release_oldest(&mut keep, cutoff, pressure::BATCH);
        pressure::released(released.len(), p, why);
        ahead.forget(&keys_of(&released));
    }
}

fn load_library() -> Library {
    let lib = crate::pipeline::blobs::dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(FILE)).ok())
        .map_or_else(Library::default, |text| Library::parse(&text));
    tracing::info!(cells = lib.cells.len(), pairs = lib.pairs, "pipelines by place: list read");
    general::load();
    lib
}

/// Appends the pairs learned and not on disk yet (every 30 s, and at the end
/// of the run with the pipeline cache), and the general pipelines. The file
/// only grows, up to its caps.
pub(in crate::pipeline) fn save() {
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    let Some(dir) = crate::pipeline::blobs::dir() else { return };
    general::save(dir);
    let fresh = std::mem::take(&mut *FRESH.lock().unwrap_or_else(|e| e.into_inner()));
    if fresh.is_empty() {
        return;
    }
    let path = dir.join(FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= FILE_CAP_BYTES) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(cap_mb = FILE_CAP_BYTES >> 20, "pipelines by place: the list is full, nothing more is written to it");
        }
        return;
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(library_lines(&fresh).as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, pairs = fresh.len(), "pipelines by place: the list was not written");
    }
}

/// The 30 s line, when something changed since the last (`last`: its counts).
fn report(lib: &Library, ahead: &Ahead, last: &mut u64) {
    let graved = release::graved();
    let now = COUNT.iter().map(|c| c.load(Ordering::Relaxed)).sum::<u64>()
        + HELD.load(Ordering::Relaxed)
        + ahead.len() as u64
        + graved as u64;
    if std::mem::replace(last, now) == now {
        return;
    }
    let [entry, spread_n, share, late] = general::added();
    let (pressed, pressed_back, pressed_waited_ms, pressed_longest_ms) = pressure::counts();
    let (cinematics, cinematic_s) = camera::cinematics();
    tracing::info!(
        library_pairs = lib.pairs,
        noted_this_run = counted(C::Noted),
        noted_again = counted(C::NotedAgain),
        queue = ahead.len(),
        queue_cap = QUEUE_CAP,
        handed_near = ahead.handed.len(),
        held_not_asked = HELD.load(Ordering::Relaxed),
        budget = budget(),
        kept_not_asked = KEPT.load(Ordering::Relaxed),
        queued = counted(C::Queued),
        not_queued_full = counted(C::OverCap),
        made_ahead = counted(C::Made),
        made_again_ahead = counted(C::MadeAgain),
        first_draw_ready = counted(C::Ready),
        first_draw_late = counted(C::Late),
        made_already = counted(C::MadeAlready),
        no_blob = counted(C::NoBlob),
        busy = counted(C::Busy),
        unknown = counted(C::Unknown),
        asks_without_position = counted(C::NoPosition),
        asks_dropped = counted(C::AsksDropped),
        demand_pauses = counted(C::DemandPauses),
        memory_pauses = counted(C::MemoryPauses),
        released_out_of_range = counted(C::Released),
        dropped_ahead = counted(C::DroppedAhead),
        released_under_pressure = pressed,
        back_ready = counted(C::BackReady),
        back_late = counted(C::BackLate),
        back_pressed = ?pressed_back,
        back_pressed_waited_ms = format_args!("{pressed_waited_ms:.1}"),
        back_pressed_longest_ms = format_args!("{pressed_longest_ms:.1}"),
        grave = graved,
        grave_cap = release::GRAVE_CAP,
        releases_held_cinematic = counted(C::ReleaseHeld),
        releases_held_grave_full = counted(C::GraveFull),
        asked_tracked = release::asked(),
        general = general::count(),
        general_new = ?[entry, spread_n, share, late],
        reask_held = reask::held_count(),
        cinematics,
        cinematic_s = format_args!("{cinematic_s:.0}"),
        "pipelines by place"
    );
}

/// Writes down the first asks, uses again and returns since the last tick,
/// with the player in `cell` (`None`: no position), `entered` when the world
/// was entered.
fn learn(lib: &mut Library, cell: Option<Cell>, entered: Option<Instant>, said_full: &mut bool) {
    let asks = std::mem::take(&mut *ASKS.lock().unwrap_or_else(|e| e.into_inner()));
    let again = std::mem::take(&mut *AGAIN.lock().unwrap_or_else(|e| e.into_inner()));
    let backs = std::mem::take(&mut *BACKS.lock().unwrap_or_else(|e| e.into_inner()));
    for (key, made, waits) in backs {
        let (kind, promote) =
            reask::back_kind(made, waits == Some(Back::Pressed), waits == Some(Back::Reask), reask::on());
        match kind {
            "back_ready" => count(C::BackReady, 1),
            "back_late" => count(C::BackLate, 1),
            _ => {}
        }
        if promote {
            general::add(key, general::Why::LateAfterRelease);
        } else if !made && reask::on() {
            reask::late(key);
        }
    }
    if reask::on() {
        for &key in &asks {
            general::used(key);
        }
    }
    let Some(cell) = cell else {
        count(C::NoPosition, asks.len() as u64);
        return;
    };
    let mut fresh = Vec::new();
    let since_entry = entered.map(|t| t.elapsed().as_secs_f64());
    for (key, first) in asks.into_iter().map(|k| (k, true)).chain(again.into_iter().map(|k| (k, false))) {
        match lib.add(cell, key) {
            Added::New => {
                fresh.push((cell, key));
                count(if first { C::Noted } else { C::NotedAgain }, 1);
                let spread_now = lib.cells_of(key).is_some_and(spread);
                if general::on()
                    && let Some(why) = general_why(if first { since_entry } else { None }, spread_now)
                {
                    general::add(key, why);
                }
            }
            Added::Known => {}
            Added::Full => {
                if !*said_full {
                    *said_full = true;
                    tracing::info!(cap = LIBRARY_CAP, "pipelines by place: the list is full, nothing more is learned");
                }
            }
        }
    }
    FRESH.lock().unwrap_or_else(|e| e.into_inner()).extend(fresh);
}

fn run(a: Addresses) {
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    crate::host::background_thread(true);
    // A mesh pipeline made here gets its driver compile here (`BEER_MESH_WARM`).
    super::meshwarm::worker_started();
    camera::want_camera();
    let mut lib: Option<Library> = None;
    let mut ahead = Ahead::new(QUEUE_CAP);
    let mut last_cell: Option<(Cell, bool)> = None;
    let mut last_camera_cell: Option<Cell> = None;
    let mut last_rescan = Instant::now();
    let mut last_save = Instant::now();
    let mut last_report = Instant::now();
    let mut last_release = Instant::now();
    let mut entered: Option<Instant> = None;
    let mut general_planned = false;
    let mut said_full = false;
    let mut last_counts = 0u64;
    loop {
        std::thread::sleep(TICK);
        if !super::in_play() {
            continue;
        }
        let lib = lib.get_or_insert_with(load_library);
        let got = position(&a);
        if got.is_some() && entered.is_none() {
            entered = Some(Instant::now());
        }
        learn(lib, got.map(|(p, _)| cell_of(p)), entered, &mut said_full);
        reask::minute();
        let now = Instant::now();
        // The title is often ended by force: keep what was learned on disk.
        if now - last_save >= Duration::from_secs(30) {
            last_save = now;
            save();
        }
        if now - last_report >= Duration::from_secs(30) {
            last_report = now;
            report(lib, &ahead, &mut last_counts);
        }
        // The general pipelines first, once the world is entered.
        if got.is_some() && !general_planned {
            general_planned = true;
            let held = usize::try_from(HELD.load(Ordering::Relaxed)).unwrap_or(usize::MAX);
            let room = budget().saturating_sub(held).saturating_sub(ahead.len());
            let at = got.map_or([0.0; 3], |(p, _)| p);
            let (added, left) = ahead.plan(general::keys(), room, at);
            count(C::Queued, added as u64);
            count(C::OverCap, left as u64);
        }
        // During a cinematic, the cells around the camera too.
        if let Some(c) = camera::watch(got.map(|(p, _)| p)) {
            let cell = cell_of(c);
            if last_camera_cell != Some(cell) {
                last_camera_cell = Some(cell);
                let held = usize::try_from(HELD.load(Ordering::Relaxed)).unwrap_or(usize::MAX);
                let room = budget().saturating_sub(held).saturating_sub(ahead.len());
                let (added, left) = ahead.plan(lib.keys_in(&ring_cells(c, false), PLAN_MAX), room, c);
                count(C::Queued, added as u64);
                count(C::OverCap, left as u64);
            }
        } else {
            last_camera_cell = None;
        }
        if let Some((p, car)) = got {
            let here = (cell_of(p), car);
            if rescan_due(last_cell, here, now - last_rescan) {
                last_cell = Some(here);
                last_rescan = now;
                let held = usize::try_from(HELD.load(Ordering::Relaxed)).unwrap_or(usize::MAX);
                let room = budget().saturating_sub(held).saturating_sub(ahead.len());
                let (added, left) = ahead.plan(lib.keys_in(&ring_cells(p, car), PLAN_MAX), room, p);
                count(C::Queued, added as u64);
                count(C::OverCap, left as u64);
            }
            if release::COUNTING.load(Ordering::Relaxed) && now - last_release >= RELEASE_EVERY {
                last_release = now;
                release_pass(lib, &mut ahead, p, car);
            }
        }
        drain(&mut ahead);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packed words for a world position: x and y within their 32 m
    /// sector ([-32, 0]), z, then the sectors (x low, y high, signed 16-bit).
    fn packed(p: [f32; 3]) -> [u32; 4] {
        let sector = |v: f32| (v / 32.0).ceil();
        let (sx, sy) = (sector(p[0]), sector(p[1]));
        let word3 = u32::from(sx as i16 as u16) | (u32::from(sy as i16 as u16) << 16);
        [(p[0] - sx * 32.0).to_bits(), (p[1] - sy * 32.0).to_bits(), p[2].to_bits(), word3]
    }

    const HOME: [f32; 3] = [-2351.5, -5530.0, 6.0];

    #[test]
    fn by_place_position_is_sector_times_32_plus_local() {
        let words = packed(HOME);
        assert_eq!(words[3], u32::from(-73i16 as u16) | (u32::from(-172i16 as u16) << 16));
        assert_eq!(f32::from_bits(words[0]), -15.5);
        assert_eq!(f32::from_bits(words[1]), -26.0);
        assert_eq!(unpack(words), Some(HOME));
        assert_eq!(
            unpack([(-2.0f32).to_bits(), (-30.0f32).to_bits(), 1.0f32.to_bits(), 3 | (5 << 16)]),
            Some([94.0, 130.0, 1.0])
        );
    }

    #[test]
    fn by_place_sector_word_of_0_or_junk_is_no_position() {
        let mut words = packed(HOME);
        words[3] = 0;
        assert_eq!(unpack(words), None);
        let mut words = packed(HOME);
        words[0] = f32::NAN.to_bits();
        assert_eq!(unpack(words), None);
        let mut words = packed(HOME);
        words[2] = 1e9f32.to_bits();
        assert_eq!(unpack(words), None);
    }

    #[test]
    fn by_place_cells_are_25_m_by_25_m_by_8_m() {
        assert_eq!(cell_of([0.0, 0.0, 0.0]), (0, 0, 0));
        assert_eq!(cell_of([24.9, 24.9, 7.9]), (0, 0, 0));
        assert_eq!(cell_of([25.0, -0.1, 8.0]), (1, -1, 1));
        assert_eq!(cell_of(HOME), (-95, -222, 0));
    }

    #[test]
    fn by_place_keys_are_32_hex_digits() {
        let text = "0123456789abcdef0123456789abcdef";
        let key = parse_key(text).unwrap();
        assert_eq!(key_text(key), text);
        assert_eq!(key_text(parse_key("00000000000000000000000000000001").unwrap()), "00000000000000000000000000000001");
        assert_eq!(parse_key("0123"), None);
        assert_eq!(parse_key("0123456789abcdef0123456789abcdeg"), None);
        assert_eq!(parse_key("+123456789abcdef0123456789abcdef"), None);
        // A key as the makers write it.
        let made = super::super::key_of([("vertex", "a"), ("pixel", "b")].into_iter(), None);
        assert_eq!(key_text(parse_key(&made).unwrap()), made);
    }

    #[test]
    fn by_place_list_parses_appends_and_passes_junk_over() {
        let a = parse_key("0123456789abcdef0123456789abcdef").unwrap();
        let b = parse_key("fedcba9876543210fedcba9876543210").unwrap();
        let text = library_lines(&[((1, -2, 0), a), ((1, -2, 0), b), ((-5, 7, -1), a)]);
        assert_eq!(text.lines().count(), 3);
        let junk = format!("{text}x y z key\n1 2 3\n1 2 3 nothex\n1 2 3 {} extra\n\n", key_text(a));
        let mut lib = Library::parse(&junk);
        assert_eq!(lib.pairs, 3);
        assert_eq!(lib.add((1, -2, 0), a), Added::Known);
        assert_eq!(lib.add((2, -2, 0), a), Added::New);
        assert_eq!(lib.keys_in(&[(1, -2, 0), (-5, 7, -1), (9, 9, 9)], 10).len(), 2, "each key once");
        assert_eq!(lib.keys_in(&[(1, -2, 0)], 1).len(), 1, "at most max");
    }

    #[test]
    fn by_place_list_stops_at_its_cap() {
        let mut lib = Library::default();
        for i in 0..LIBRARY_CAP as u128 {
            assert_eq!(lib.add((0, 0, 0), i), Added::New);
        }
        assert_eq!(lib.add((0, 0, 0), u128::MAX), Added::Full);
        assert_eq!(lib.add((0, 0, 0), 5), Added::Known);
        assert_eq!(lib.pairs, LIBRARY_CAP);
        let text = library_lines(&(0..LIBRARY_CAP as u128 + 10).map(|i| ((1, 1, 1), i)).collect::<Vec<_>>());
        assert_eq!(Library::parse(&text).pairs, LIBRARY_CAP);
    }

    #[test]
    fn by_place_rings_reach_100_m_on_foot_and_150_m_in_a_vehicle_nearest_first() {
        let p = [12.5, 12.5, 4.0];
        let foot = ring_cells(p, false);
        let car = ring_cells(p, true);
        assert_eq!(foot[0], (0, 0, 0), "the player's own cell first");
        assert!(car.len() > foot.len());
        let far = |cells: &[Cell]| cells.iter().map(|c| c.0.abs().max(c.1.abs())).max().unwrap();
        assert_eq!(far(&foot), 4);
        assert_eq!(far(&car), 6);
        assert!(foot.contains(&(0, 0, 2)) && !foot.contains(&(4, 0, 2)), "two floors near, one far");
    }

    #[test]
    fn by_place_rings_are_scanned_on_a_new_cell_or_every_5_s() {
        let here = ((0, 0, 0), false);
        assert!(rescan_due(None, here, Duration::ZERO));
        assert!(!rescan_due(Some(here), here, Duration::from_secs(1)));
        assert!(rescan_due(Some(here), here, RESCAN));
        assert!(rescan_due(Some(here), ((0, 0, 0), true), Duration::ZERO));
        assert!(rescan_due(Some(here), ((1, 0, 0), false), Duration::ZERO));
    }

    #[test]
    fn by_place_queue_has_a_hard_cap_and_room() {
        let mut ahead = Ahead::new(4);
        assert_eq!(ahead.plan(0..10, usize::MAX, HOME), (4, 6));
        assert_eq!(ahead.len(), 4);
        let mut ahead = Ahead::new(100);
        assert_eq!(ahead.plan(0..10, 3, HOME), (3, 7), "the budget's room");
        assert_eq!(ahead.len(), 3);
    }

    #[test]
    fn by_place_queue_drains_to_zero_while_the_player_stands_still() {
        let mut lib = Library::default();
        for key in 0..500u128 {
            lib.add(((key % 7) as i32, 0, 0), key);
        }
        let p = [60.0, 10.0, 2.0];
        let mut ahead = Ahead::new(QUEUE_CAP);
        let (added, _) = ahead.plan(lib.keys_in(&ring_cells(p, false), PLAN_MAX), usize::MAX, p);
        assert_eq!(added, 500);
        // Standing still: every rescan of the same cells adds nothing, and
        // each tick makes a few.
        for _ in 0..200 {
            let (added, left) = ahead.plan(lib.keys_in(&ring_cells(p, false), PLAN_MAX), usize::MAX, p);
            assert_eq!((added, left), (0, 0));
            for _ in 0..5 {
                ahead.pop();
            }
        }
        assert_eq!(ahead.len(), 0);
        assert!(ahead.handed.len() <= lib.pairs, "handed is bounded by the list");
    }

    #[test]
    fn by_place_held_count_returns_to_zero_whoever_comes_first() {
        let held = AtomicU64::new(0);
        // Taken, then asked for: the ask takes it out.
        let p = Pending::new(Vec::new(), None);
        assert!(!mark_held(&p, &held));
        assert_eq!(held.load(Ordering::Relaxed), 1);
        p.asked.store(7, Ordering::SeqCst);
        assert!(settle_ask(&p, &held));
        assert!(!settle_ask(&p, &held), "once");
        assert_eq!(held.load(Ordering::Relaxed), 0);
        // Asked for before it was marked: the mark takes it out again.
        let q = Pending::new(Vec::new(), None);
        q.asked.store(9, Ordering::SeqCst);
        assert!(!settle_ask(&q, &held));
        assert!(mark_held(&q, &held));
        assert_eq!(held.load(Ordering::Relaxed), 0);
        assert!(!q.by_place.load(Ordering::Relaxed));
        // Threads racing: every pair ends at zero.
        for _ in 0..200 {
            let r = Arc::new(Pending::new(Vec::new(), None));
            let held = Arc::new(AtomicU64::new(0));
            let (r2, held2) = (r.clone(), held.clone());
            let asker = std::thread::spawn(move || {
                r2.asked.store(1, Ordering::SeqCst);
                settle_ask(&r2, &held2);
            });
            mark_held(&r, &held);
            asker.join().unwrap();
            assert_eq!(held.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn by_place_knows_the_cells_of_each_key() {
        let mut lib = Library::default();
        assert_eq!(lib.add((0, 0, 0), 7), Added::New);
        assert_eq!(lib.add((9, 0, 0), 7), Added::New);
        assert_eq!(lib.add((9, 0, 0), 7), Added::Known);
        assert_eq!(lib.cells_of(7), Some(&[(0, 0, 0), (9, 0, 0)][..]));
        assert_eq!(lib.cells_of(8), None);
        // 225 m apart: spread; one cell, or two side by side: not.
        assert!(spread(lib.cells_of(7).unwrap()));
        assert!(!spread(&[(0, 0, 0)]));
        assert!(!spread(&[(0, 0, 0), (1, 1, 0)]));
    }

    #[test]
    fn by_place_general_reasons() {
        assert_eq!(general_why(Some(10.0), false), Some(general::Why::Entry));
        assert_eq!(general_why(Some(31.0), false), None);
        assert_eq!(general_why(Some(31.0), true), Some(general::Why::Spread));
        assert_eq!(general_why(None, true), Some(general::Why::Spread));
        // Used in half the frames, from 600 frames on.
        assert!(!shared_often(500, 599));
        assert!(shared_often(300, 600));
        assert!(!shared_often(299, 600));
    }

    #[test]
    fn by_place_keeps_what_is_near_and_releases_past_300_m_on_foot_400_m_in_a_vehicle() {
        let p = HOME;
        let cell = |d: f32| cell_of([p[0] + d, p[1], p[2]]);
        assert!(within(&[cell(250.0)], p, keep_radius(false)));
        assert!(!within(&[cell(350.0)], p, keep_radius(false)));
        assert!(within(&[cell(350.0)], p, keep_radius(true)));
        assert!(!within(&[cell(450.0)], p, keep_radius(true)));
    }

    /// What was handed over is forgotten once the player is away, unless a
    /// cell near still wants it; what was still queued leaves the queue, the
    /// rest is to be dropped; the player coming back plans them again. Both
    /// run empty when the player has left.
    #[test]
    fn by_place_handed_keys_are_forgotten_out_of_range() {
        let mut ahead = Ahead::new(QUEUE_CAP);
        let here = HOME;
        assert_eq!(ahead.plan(0..10u128, usize::MAX, here), (10, 0));
        // Five made (popped), five still queued.
        for _ in 0..5 {
            ahead.pop();
        }
        assert!(ahead.forget_out_of_range(here, false, |_| false).is_empty(), "near: kept");
        let away = [here[0] + 350.0, here[1], here[2]];
        let mut dropped = ahead.forget_out_of_range(away, false, |key| key == 0);
        dropped.sort_unstable();
        assert_eq!(dropped, [1, 2, 3, 4], "made ahead ones to drop; key 0 still wanted");
        assert_eq!(ahead.len(), 0, "the queued ones left the queue");
        assert_eq!(ahead.handed.len(), 1);
        assert!(ahead.forget_out_of_range(away, true, |_| false).is_empty(), "within 400 m in a vehicle");
        assert_eq!(ahead.forget_out_of_range(away, false, |_| false), vec![0]);
        assert!(ahead.handed.is_empty() && ahead.is_empty());
        // Back: planned again.
        assert_eq!(ahead.plan(0..10u128, usize::MAX, here), (10, 0));
        // A release forgets its keys too.
        ahead.forget(&[3u128, 4].into());
        assert_eq!(ahead.len(), 8);
        assert_eq!(ahead.handed.len(), 8);
    }

    /// Made ahead, then dropped out of range before any ask: the held count
    /// is back to zero, as after an ask.
    #[test]
    fn by_place_held_count_returns_to_zero_after_a_drop() {
        let held = AtomicU64::new(0);
        let p = Pending::new(Vec::new(), None);
        assert!(!mark_held(&p, &held));
        assert_eq!(held.load(Ordering::Relaxed), 1);
        // The drop's side of the hand-over, as `release::drop_ahead` does it.
        if p.by_place.swap(false, Ordering::SeqCst) {
            held.fetch_sub(1, Ordering::Relaxed);
        }
        assert_eq!(held.load(Ordering::Relaxed), 0);
        // An ask after it finds nothing held.
        p.asked.store(4, Ordering::SeqCst);
        assert!(!settle_ask(&p, &held));
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }
}
