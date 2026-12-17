//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/beer` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the context, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 XeSS,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the highest
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. Only ever raised ([`raise_most`]), while an explicit driver step-down
/// cap (`streamline::stepped_down_max`) acts as a hard ceiling.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// Takes `most`, a count Streamline just said, into `known` only where it
/// is more: a transient 1 (or 0) on resume or on a first poll never lowers
/// a 4x it said before.
fn raise_most(known: &AtomicU32, most: u32) {
    known.fetch_max(most, Relaxed);
}

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since (capped only if Streamline explicitly stepped down).
fn most_now(generator: Generator, offered: u32) -> u32 {
    let base = most_for(generator, offered, DLSS_MOST.load(Relaxed));
    match (generator, crate::streamline::stepped_down_max()) {
        (Generator::Dlss, Some(cap)) => base.min(cap),
        _ => base,
    }
}

/// For DLSS the more of `offered` and `said` (what Streamline has said,
/// 0 not yet), held to [`MOST_GENERATED`]: a later lower report never takes
/// back an offered multiplier. For FSR `offered`.
fn most_for(generator: Generator, offered: u32, said: u32) -> u32 {
    match generator {
        Generator::Dlss => offered.max(said).min(MOST_GENERATED),
        Generator::Fsr => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 XeSS; `None`: the default, DLSS
/// where it can generate, else FSR), from any thread at any time; taken at the
/// title's next present (XeSS is picked up at startup by [`crate::xefg`]).
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=3)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Multiplier (`2..=4`) requested via `settings.ini` when `frame_generator = xess`
/// (`3`) and `frame_generation` is non-zero (`1..=3` generated frames), else `0`.
pub(crate) fn asked_xess_multiplier() -> u32 {
    if ASKED_GENERATOR.load(Relaxed) != 3 {
        return 0;
    }
    let generated = ASKED.load(Relaxed);
    if (1..=3).contains(&generated) { generated + 1 } else { 0 }
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::xefg::presents() {
        let cap_note = match crate::xefg::capped() {
            Some((req, cap)) => format!(" ({req}x requested; Intel caps XeSS FG at {cap}x on non-Intel GPUs — 3x/4x require Intel Arc)"),
            None => String::new(),
        };
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup){cap_note}; these entries count in a run without it.")
            }
            None => format!("Intel XeSS frame generation is on (chosen at startup){cap_note}, waiting for the upscaler's frames; these entries count in a run without it."),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return format!("Not there: {why}."),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        format!("{}: taken at the title's next present.", generator.name())
    } else {
        match generator {
            Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
            Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        }
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    // XeSS is picked up at startup only (`crate::xefg`): another generator
    // runs in this one.
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        said = format!("XeSS FG starts at the next launch; until then {said}");
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
pub(crate) fn dlss_wanted() -> bool {
    !crate::xefg::on() && {
        let (generator, count) = wanted();
        generator == Generator::Dlss && count != 0
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    // The MFG Unlocker generates up to 4x whatever Streamline reports (#198).
    if crate::streamline::mfg_unlocker_loaded() {
        return Ok(MOST_GENERATED);
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state().map_or(1, |(_, _, most)| most.clamp(1, MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [D3D12_RESOURCE_DESC; 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
    /// Neural rendering's activation ([`crate::dlss::nr`]) and which of its
    /// dispatches these are; both zero while it is off.
    serial: u64,
    nr_epoch: u64,
}

/// A slot with no references outside the pool is safe to write again.
/// Sized with headroom for record-ahead lists, submitted inputs, and pacer/SL holds.
const COPY_SLOTS: usize = 12;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
enum CopySlot {
    Reuse(usize),
    Replace(usize),
    New,
}

fn copy_slot<T>(pool: &[Arc<T>], fits: impl Fn(&T) -> bool) -> Option<CopySlot> {
    let mut idle = None;
    for (index, copies) in pool.iter().enumerate() {
        if Arc::strong_count(copies) == 1 {
            if fits(copies) {
                return Some(CopySlot::Reuse(index));
            }
            idle = Some(index);
        }
    }
    idle.map(CopySlot::Replace).or_else(|| (pool.len() < COPY_SLOTS).then_some(CopySlot::New))
}

/// Inputs by title list until submission, or `None` for a dispatch whose
/// inputs could not be copied.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);
/// The last list submitted with a dispatch carried none of its inputs (the
/// copy failed): Frame Warp drops its prediction when that frame is shown.
static MISSED: AtomicBool = AtomicBool::new(false);

/// Takes the submitted inputs for a present that may warp. A frame shown
/// without inputs after a failed copy also clears Frame Warp's prediction,
/// so the next frame never extrapolates across the gap.
fn take_submitted() -> Option<Inputs> {
    let inputs = held(&SUBMITTED).take();
    if MISSED.swap(false, Relaxed) && inputs.is_none() && crate::framewarp::active() {
        crate::framewarp::missed_present();
    }
    inputs
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// Waits for the first generated picture that ended at their cap before the
/// card had made it (`BEER_FG_PACE`).
static PACE_CAPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::poolheap::keep_on_card(&host.device, t);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Reuses idle copies of the same shape, or makes a pair in a free slot.
/// If all six are held by lists or presents, this frame skips generation.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made_for = [like(depth_desc), like(vectors_desc)];
    let mut pool = held(&COPIES);
    let replace = match copy_slot(&pool, |copies| copies.made_for == made_for)? {
        CopySlot::Reuse(index) => return Some(pool[index].clone()),
        CopySlot::Replace(index) => Some(index),
        CopySlot::New => None,
    };
    let made = Arc::new(InputCopies {
        depth: texture(&made_for[0], INPUT_REST)?,
        vectors: texture(&made_for[1], INPUT_REST)?,
        made_for,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if let Some(index) = replace {
        pool[index] = made.clone();
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    // (`BEER_PIPELINE_BY_PLACE_CAMERA`: the camera's place during cinematics,
    // read here where the title's record for this frame can be read.)
    if crate::pipeline::camera_wanted()
        && let Some(camera) = CAMERA_SOURCE.get().and_then(|read| read())
    {
        crate::pipeline::note_camera(&camera.matrix);
    }
    if !wants_inputs() {
        return;
    }
    let _zone = beer_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        pending_input(title_list, None);
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else {
        pending_input(title_list, None);
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    // COPIED resets at each diagnostics report and cannot name a frame.
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let nr_epoch = crate::dlss::nr::epoch();
    let serial = if nr_epoch == 0 { 0 } else { SERIAL.fetch_add(1, Relaxed) + 1 };
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        consumed: crate::framewarp::snapshot_consumed(),
        serial,
        nr_epoch,
    };
    if crate::framewarp::active() {
        let view = inputs.camera.as_ref().filter(|_| !inputs.reset).and_then(|c| View::of(c, &inputs));
        crate::framewarp::publish_view(view, inputs.consumed);
    }
    pending_input(title_list, Some(inputs));
}

/// Whether anything takes a frame's depth and motion vectors: a generator,
/// Frame Warp, or neural rendering while it is active (one atomic read;
/// off, nothing is copied for it).
fn wants_inputs() -> bool {
    generated_each() != 0
        || crate::xefg::presents()
        || crate::framewarp::wants_inputs()
        || crate::dlss::nr::epoch() != 0
}

fn pending_input(title_list: This, inputs: Option<Inputs>) {
    // (The list the submission will name: with calls written down, not the
    // title's, `crate::list::thin`.)
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            if let Some(inputs) = &mut inputs {
                inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            }
            MISSED.store(inputs.is_none(), Relaxed);
            *submitted = inputs;
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// What neural rendering ([`crate::dlss::nr`]) reads of the frame the title
/// presents next.
pub(crate) struct NrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// The part of the depth texture the frame uses.
    pub(crate) render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    /// Which dispatch they are of ([`Inputs::serial`]).
    pub(crate) serial: u64,
    /// The share of the copies: kept until the list that names them has
    /// run, or the pool writes them again.
    pub(crate) hold: Box<dyn std::any::Any + Send>,
}

/// The inputs of the last frame submitted, for neural rendering, which
/// runs at the present before any generator or Frame Warp: left where they
/// are, for the generator or warp that takes them at the same present, and
/// taken where none will (so a reset no present took is not counted
/// twice). Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn peek_for_nr(epoch: u64) -> Option<NrInputs> {
    let taken_later = crate::xefg::presents()
        || wanted().1 != 0
        || generated_each() != 0
        || crate::framewarp::active();
    read_nr(&mut held(&SUBMITTED), taken_later, |i| {
        if i.nr_epoch != epoch {
            return None;
        }
        Some(NrInputs {
            depth: i.copies.depth.clone(),
            vectors: i.copies.vectors.clone(),
            render: i.render,
            vectors_size: i.vectors_size,
            vectors_scale: i.vectors_scale,
            reset: i.reset,
            depth_inverted: i.depth_inverted,
            serial: i.serial,
            hold: Box::new(i.copies.clone()),
        })
    })
}

/// Reads the submitted inputs; takes them unless a later consumer at the
/// same present (`shared`) will.
fn read_nr<T, R>(submitted: &mut Option<T>, shared: bool, read: impl FnOnce(&T) -> Option<R>) -> Option<R> {
    let result = submitted.as_ref().and_then(read);
    if !shared {
        *submitted = None;
    }
    result
}

/// Neural rendering went off: the inputs it kept are let go unless
/// something else still takes them.
pub(crate) fn release_nr_inputs() {
    if !wants_inputs() && wanted().1 == 0 {
        forget_inputs();
        // Other references on recorded or submitted lists still own their
        // resources until the corresponding fences pass.
        held(&COPIES).clear();
    }
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = held(&SUBMITTED).take()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// Takes the submitted upscaler depth + camera inputs for Reflex 2 Frame Warp
/// when frame generation is not consuming them.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = take_submitted()?;
    let view = i.camera.as_ref().and_then(|c| View::of(c, &i))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Warped HUDless texture produced inside `streamline_frame` when Frame Warp is
/// active alongside DLSS FG / the frame generation unlock, consumed immediately by `host::present`
/// so Streamline's `HUDLessColor` tag and the swapchain backbuffer stay identical.
static SL_WARPED: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn take_streamline_warped() -> Option<ID3D12Resource> {
    held(&SL_WARPED).take()
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(inputs.planes[0].min(inputs.planes[1])), f64::from(inputs.planes[0].max(inputs.planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(inputs.fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if inputs.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: Option<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Frame Warp's distortion field for DLSS-G, kept between frames.
    warp_field: Option<crate::framewarp::field::Field>,
    /// DLSS-G could not take the field: no warp under it until a resize.
    field_refused: bool,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times.
    waiting: VecDeque<(Instant, Shown)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// The first generated picture of the title's last frame, until the card
    /// has made it: our fence's value behind it, and the title's present.
    /// The pictures that wait are shown at their steps from when it is made
    /// ([`pacer`], `BEER_FG_PACE`), not from the present: it is shown the
    /// moment it is made, a generation's time after the present, and the
    /// title's own picture, ready long before its time, would otherwise
    /// follow it by that much less than a step (short and long steps in turn).
    anchor: Option<(u64, Instant)>,
    /// The event a wait for our lists sleeps on ([`Presenting::wait`];
    /// made only with `BEER_FG_PACE_EVENT`).
    event: Option<HANDLE>,
    /// The mid-frame pacer's state (`BEER_FG_MIDFRAME`).
    mid: Midframe,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock), an event handle (usable from any thread)
// and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Drop for Presenting {
    fn drop(&mut self) {
        MIDFRAME_TARGET.store(0, Release);
        // A wait that gave up may have left the fence to signal the event
        // later: then the handle is left open, so the fence never signals a
        // closed (or reused) handle value. That happens only after a 2 s
        // wait ran out (`switch` waits before it drops one).
        if let Some(event) = self.event
            // SAFETY: our fence.
            && unsafe { self.fence.GetCompletedValue() } >= self.sent
        {
            // SAFETY: our event, unused after the drop.
            unsafe {
                let _ = CloseHandle(event);
            }
        }
    }
}

/// `BEER_FG_PACE_EVENT=1` (off): [`pacer`] sleeps on our fence's event until
/// the card has made the first generated picture (or on a wake event when the
/// title's next frame comes), instead of looking at the fence every half
/// millisecond. Windows rounds a condvar's timeout up to a whole
/// millisecond, so the polled wait can see the picture made up to a
/// millisecond late; the event wakes the pacer when it is made.
fn pace_event() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked_on("BEER_FG_PACE_EVENT");
        if on {
            tracing::info!("frame generation: the pacer sleeps on the fence's event (BEER_FG_PACE_EVENT=1)");
        }
        on
    })
}

/// `name` set to `1`, `on`, `true` or `yes`.
fn asked_on(name: &str) -> bool {
    std::env::var(name)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// The auto-reset event that wakes [`pacer`] from a wait on the fence's
/// event when the title's next frame brings pictures (`BEER_FG_PACE_EVENT`;
/// none without it), kept as a number.
fn pacer_wake_event() -> Option<HANDLE> {
    static WAKE: OnceLock<Option<usize>> = OnceLock::new();
    (*WAKE.get_or_init(|| {
        if !pace_event() {
            return None;
        }
        // SAFETY: plain auto-reset event creation.
        unsafe { CreateEventW(None, false, false, None) }.ok().map(|h| h.0 as usize)
    }))
    .map(|raw| HANDLE(raw as *mut c_void))
}

/// Wakes [`pacer`], on the condvar and (`BEER_FG_PACE_EVENT`) its wake event.
fn wake_pacer() {
    if let Some(wake) = pacer_wake_event() {
        // SAFETY: a live event handle made by `pacer_wake_event`.
        unsafe {
            let _ = SetEvent(wake);
        }
    }
    WAITING.notify_one();
}

/// The mid-frame pacer (`BEER_FG_MIDFRAME`): the title's lists sent to the
/// graphics queue since the title's last present, and how many there are to
/// be before its own picture of the last frame is put in (0: none waits).
static MIDFRAME_LISTS: AtomicUsize = AtomicUsize::new(0);
static MIDFRAME_TARGET: AtomicUsize = AtomicUsize::new(0);

/// `BEER_FG_MIDFRAME=1` (off): at 2x, while the card is the limit, the
/// title's own picture of the last frame is put on the graphics queue when
/// half of the next frame's lists have been sent to it, not at a time on the
/// processor's clock. The generated pictures and the title's share that one
/// queue with the title's work: a picture timed from the processor lands
/// behind whatever of the next frame was sent before it, so the title's
/// picture reached the window a few milliseconds after the generated one
/// and long before the next (pictures in pairs). The half is tuned as it
/// runs from when the card finished each picture, so that both steps come
/// out even. Decided once.
fn midframe_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked_on("BEER_FG_MIDFRAME");
        if on {
            tracing::info!(
                "frame generation: the title's picture is put in halfway through the next frame's lists at 2x \
                 (BEER_FG_MIDFRAME=1)"
            );
        }
        on
    })
}

/// The mid-frame pacer's look at the card: how many lists a frame of the
/// title sends, where between them the title's picture goes, and when the
/// card finished our last pictures.
struct Midframe {
    /// The title's lists a frame, smoothed.
    prev_lists: f64,
    /// The share of them after which the title's picture is put in.
    split_frac: f64,
    /// Our pictures the card has yet to finish: our fence's value behind
    /// each, whether it was a generated one, whether it was put in by the
    /// mid-frame pacer. At most [`Midframe::OBSERVED`].
    observe: VecDeque<(u64, bool, bool)>,
    last_gpu_gen: Option<Instant>,
    last_gpu_kept: Option<Instant>,
    /// From the last generated picture to the title's after it, ms, and
    /// whether the title's was put in by the mid-frame pacer.
    last_dt_gen_to_kept: Option<(f64, bool)>,
}

impl Midframe {
    /// The most pictures looked after at once (the oldest is let go).
    const OBSERVED: usize = 12;

    fn new() -> Self {
        Self {
            prev_lists: 0.0,
            split_frac: 0.50,
            observe: VecDeque::new(),
            last_gpu_gen: None,
            last_gpu_kept: None,
            last_dt_gen_to_kept: None,
        }
    }

    /// The title's last frame sent `prev` lists: into the smoothed count, and
    /// the number of the next frame's lists after which the title's picture
    /// goes in (0: the pacer is not armed; only at 2x, `each` 1, and with at
    /// least four lists a frame).
    fn arm_for_next_frame(&mut self, prev: usize, each: u32) -> usize {
        if prev > 0 {
            self.prev_lists = if self.prev_lists == 0.0 { prev as f64 } else { self.prev_lists * 0.85 + prev as f64 * 0.15 };
        }
        if each == 1 && self.prev_lists >= 4.0 {
            (self.prev_lists * self.split_frac).round().clamp(1.0, self.prev_lists) as usize
        } else {
            0
        }
    }

    fn push_observe(&mut self, fence: u64, is_gen: bool, injected: bool) {
        if self.observe.len() >= Self::OBSERVED {
            self.observe.pop_front();
        }
        self.observe.push_back((fence, is_gen, injected));
    }

    /// The card finished a picture `now`: the share moves so that
    /// generated-to-title and title-to-generated come out even.
    fn record_gpu_completion(&mut self, now: Instant, is_gen: bool, injected: bool) {
        if is_gen {
            if let Some(t_kept) = self.last_gpu_kept {
                let dt2 = now.saturating_duration_since(t_kept).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt2)
                    && let Some((dt1, was_injected)) = self.last_dt_gen_to_kept.take()
                    && was_injected
                {
                    let total = dt1 + dt2;
                    if (4.0..=150.0).contains(&total) {
                        let ratio = dt1 / total;
                        let err = (ratio - 0.50).clamp(-0.20, 0.20);
                        self.split_frac = (self.split_frac - 0.10 * err).clamp(0.10, 0.90);
                    }
                }
            }
            self.last_gpu_gen = Some(now);
        } else {
            if let Some(t_gen) = self.last_gpu_gen {
                let dt1 = now.saturating_duration_since(t_gen).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt1) {
                    self.last_dt_gen_to_kept = Some((dt1, injected));
                }
            }
            self.last_gpu_kept = Some(now);
        }
    }

    /// Takes in the pictures the card has finished by now.
    fn drain_completed(&mut self, fence: &ID3D12Fence) {
        // SAFETY: our fence.
        let done = unsafe { fence.GetCompletedValue() };
        self.drain_done(done, Instant::now());
    }

    fn drain_done(&mut self, done: u64, now: Instant) {
        while let Some(&(value, is_gen, injected)) = self.observe.front() {
            if done < value {
                break;
            }
            self.observe.pop_front();
            self.record_gpu_completion(now, is_gen, injected);
        }
    }
}

/// The title's `n_lists` lists were just sent to the graphics queue (no
/// submission lock held). With `BEER_FG_MIDFRAME`, once as many as the
/// mid-frame pacer is armed for have gone since the title's last present
/// and the title's own picture of that frame still waits, it is put on the
/// queue now, behind them.
pub(crate) fn graphics_submitted(host: &Host, n_lists: usize) {
    if n_lists == 0 || !midframe_on() {
        return;
    }
    let total = MIDFRAME_LISTS.fetch_add(n_lists, Relaxed) + n_lists;
    let target = MIDFRAME_TARGET.load(Acquire);
    if target == 0 || total < target {
        return;
    }
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else {
        MIDFRAME_TARGET.store(0, Release);
        return;
    };
    // Again under the lock: the pacer or the next present may have shown it.
    let target = MIDFRAME_TARGET.load(Acquire);
    if target == 0 || total < target {
        return;
    }
    MIDFRAME_TARGET.store(0, Release);
    if let Some((_, shown)) = p.waiting.pop_front() {
        p.anchor = None;
        let before = p.sent;
        p.show_held(host, shown, false);
        if p.sent > before {
            p.mid.push_observe(p.sent, false, true);
        }
        drop(presenting);
        wake_pacer();
    }
}

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: None,
            feature: None,
            refused: None,
            warp_field: None,
            field_refused: false,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            anchor: None,
            // SAFETY: plain auto-reset event creation.
            event: if pace_event() { unsafe { CreateEventW(None, false, false, None) }.ok() } else { None },
            mid: Midframe::new(),
        })
    }

    fn reap(&mut self) -> u64 {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        finished
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        if let Err(error) = host.run_own(&own.list, &self.fence, self.sent + 1) {
            crate::host::fail(format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent += 1;
        own.sent = self.sent;
        true
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown) {
        self.show_held(host, shown, true);
    }

    /// [`Presenting::show`]; `held`: false for a picture the mid-frame pacer
    /// puts in on a submitting thread, which the shown cap counts but never
    /// holds there.
    fn show_held(&mut self, host: &Host, shown: Shown, held: bool) {
        let Some(pictures) = self.pictures.clone() else { return };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if ran {
            self.present(held);
        }
    }

    fn present(&self, held: bool) {
        let _zone = beer_tracy::zone!("frame generation: swap chain Present");
        // The shown cap (`BEER_FRAME_CAP_SHOWN`; nothing otherwise): each
        // picture is a present here.
        crate::framepace::shown(false, held);
        let (sync_interval, flags) = crate::host::present_params();
        crate::host::present_handoff();
        // SAFETY: our swap chain, whose current buffer a list on the queue writes.
        crate::host::presented(unsafe { self.swap_chain.Present(sync_interval, flags) });
        PRESENTED.fetch_add(1, Relaxed);
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        MIDFRAME_TARGET.store(0, Release);
        self.anchor = None;
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept);
                }
            }
        }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals).
    fn wait(&self) {
        // SAFETY: our fence.
        if unsafe { self.fence.GetCompletedValue() } >= self.sent {
            return;
        }
        let until = Instant::now() + Duration::from_secs(2);
        // With `BEER_FG_PACE_EVENT`: asleep on the fence's event first. The
        // event may still be signalled by a completion an earlier wait gave
        // up on: cleared first, and the fence read again after the wait (the
        // loop below), so a stale signal never ends this wait early.
        if let Some(event) = self.event
            // SAFETY: our fence and event.
            && unsafe {
                let _ = ResetEvent(event);
                self.fence.SetEventOnCompletion(self.sent, event)
            }
            .is_ok()
        {
            // SAFETY: a live event handle, a finite wait.
            unsafe { WaitForSingleObject(event, 2000) };
        }
        // SAFETY: our fence.
        while unsafe { self.fence.GetCompletedValue() } < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures.as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = beer_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    // Changing generators must not discard inputs neural rendering still reads.
    if crate::dlss::nr::epoch() != 0 {
        return;
    }
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
        *held(&SUBMITTED) = None;
    }
    held(&COPIES).retain(|copies| Arc::strong_count(copies) > 1);
}

/// Releases stopped FSR state only after its last submitted list finishes.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting.as_mut().is_some_and(|p| p.reap() >= p.sent) {
        *presenting = None;
    }
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.as_mut() {
            // Show the last frame's own picture before the caller presents this one.
            p.catch_up(host);
        }
        drop_finished(presenting);
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("beer-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let target = wanted();
    // DLSS: Streamline generates, presents and paces.
    if target.0 == Generator::Dlss {
        {
            // The layer's own generation (FSR's) goes off first.
            let mut presenting = held(&PRESENTING);
            if running() == Some(Generator::Fsr) {
                switch(&mut presenting, host, swap_chain, (window, format), (Generator::Fsr, 0));
            } else {
                drop_finished(&mut presenting);
            }
        }
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    // FSR, shown by the layer; Streamline's goes off first.
    if SL_EACH.load(Relaxed) != 0 {
        streamline_off();
    } else if crate::streamline::active() && let Some(side) = held(&SL_SIDE).as_mut() {
        side.reap();
    }
    let mut presenting = held(&PRESENTING);
    if target.1 == 0 && generated_each() == 0 {
        drop_finished(&mut presenting);
        return false;
    }
    let _zone = beer_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    if crate::framewarp::active() {
        // FSR FG takes no distortion field, and this path records no warp.
        crate::framewarp::note(crate::framewarp::WarpState::BlockedByFg);
    }
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up(host);
    // Even a present with no captured inputs must free finished slots.
    p.reap();
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // Half the last step and half the one before: one long frame does
        // not double the next frame's steps.
        let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(100));
        p.interval = (p.interval + step) / 2;
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    let ran = p.run(host, |list| {
        if feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                let [right, up, forward, position] = view.axes();
                let frame = crate::fsrfg::Frame {
                    swap_chain,
                    depth: &inputs.copies.depth,
                    vectors: &inputs.copies.vectors,
                    picture: &pictures.kept,
                    output: &pictures.generated[0],
                    size,
                    format,
                    render: inputs.render,
                    jitter: inputs.jitter,
                    vectors_scale: inputs.vectors_scale,
                    planes: inputs.planes,
                    fov: inputs.fov,
                    frame_ms,
                    reset,
                    position,
                    up,
                    right,
                    forward,
                };
                failure = feature.context.generate(list, &frame).err();
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone())));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew = true;
        p.earlier = None;
        p.show(host, Shown::Kept);
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time.
    let before = p.sent;
    p.show(host, Shown::Generated(0));
    if midframe_on() {
        // The lists the title sent for this frame, and the place in the next
        // frame's where its own picture goes in (`graphics_submitted`).
        let prev = MIDFRAME_LISTS.swap(0, Relaxed);
        let target = p.mid.arm_for_next_frame(prev, each);
        if p.sent > before {
            p.mid.push_observe(p.sent, true, false);
            MIDFRAME_TARGET.store(target, Release);
        } else {
            MIDFRAME_TARGET.store(0, Release);
        }
    }
    // The steps start when the card has made that picture ([`pacer`]), if
    // one was presented.
    p.anchor = (fg_pace() && p.sent > before).then_some((p.sent, now));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize)));
    }
    p.waiting.push_back((now + step * each, Shown::Kept));
    drop(presenting);
    wake_pacer();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

/// Streamline's frame generation off, its resources kept.
fn streamline_off() {
    crate::streamline::dlssg(false, 1);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    if let Some(side) = held(&SL_SIDE).as_mut() {
        side.reap();
    }
    forget_inputs();
    *held(&SL_EARLIER) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    static MADE: Mutex<Option<(ID3D12Resource, [u32; 2], i32)>> = Mutex::new(None);
    let mut made = held(&MADE);
    if let Some((t, w, f)) = made.as_ref()
        && *w == window
        && *f == format.0
    {
        return Some(t.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let t = texture(&desc, PICTURE_REST)?;
    // The one made before may still be read by lists in flight.
    if let Some((old, _, _)) = made.replace((t.clone(), window, format.0)) {
        side.retire(Box::new(old));
    }
    Some(t)
}

// A field describes this frame's warp only. An unsuccessful warp can still
// have recorded GPU work, but its output must never reach either picture.
fn use_warped_picture(path: Option<crate::framewarp::WarpPath>, warped: bool, recorded: bool) -> bool {
    use crate::framewarp::WarpPath;
    warped
        && match path {
            Some(WarpPath::FrameGeneration) => true,
            Some(WarpPath::RotationField) => recorded,
            _ => false,
        }
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each (0: off): its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    _over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = beer_tracy::zone!("frame generation: Streamline's inputs");
    if count != SL_EACH.load(Relaxed) {
        if count == 0 {
            streamline_off();
            return false;
        }
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    if count == 0 {
        return false;
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = take_submitted();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let mut side = held(&SL_SIDE);
    if let Some(p) = side.as_mut() {
        p.reap();
    }
    static SL_WAS_ON: AtomicBool = AtomicBool::new(false);
    let off = |earlier: &mut Option<View>, counter: &AtomicU64, reason: &'static str| {
        counter.fetch_add(1, Relaxed);
        *earlier = None;
        if SL_WAS_ON.swap(false, Relaxed) {
            tracing::info!(reason, "DLSS frame generation: paused for frame");
        }
        crate::streamline::dlssg(false, count);
        false
    };
    if plain {
        return off(&mut earlier, &STEPPED_ASIDE, "plain");
    }
    let Some(inputs) = inputs else { return off(&mut earlier, &NO_INPUTS, "no_inputs") };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        return off(&mut earlier, &NO_CAMERA, "no_camera");
    };
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "no_reflex");
    }
    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    };
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    if focus_regained {
        *earlier = None;
    }
    let reset = inputs.reset || earlier.is_none();
    let before = earlier.unwrap_or(view);
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    constants.clip_to_prev_clip = single(&view.clip_to_clip_of(&before));
    constants.prev_clip_to_clip = single(&before.clip_to_clip_of(&view));
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as upstream gives it.
    constants.mvec_scale = if old_mvec_scale() {
        [
            scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
            scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
        ]
    } else {
        mvec_scale(inputs.vectors_scale, inputs.vectors_size)
    };
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = view.near;
    constants.far = view.far;
    constants.fov = view.fov;
    constants.aspect = view.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.reset = u8::from(reset);
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "set_constants");
    }
    if side.is_none() {
        *side = Presenting::new(host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return off(&mut earlier, &FAILED[Generator::Dlss.index()], "presenting_new") };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(size, format, 0, &[]).map(|pictures| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let mut tagged = false;
    let mut warped_for_present: Option<ID3D12Resource> = None;
    let path = crate::framewarp::generation_path(p.field_refused);
    if crate::framewarp::active() {
        // Say why no warp is recorded under DLSS-G; a recorded one says its own.
        use crate::framewarp::{WarpState, note};
        if hudless.is_some() && stretch {
            note(WarpState::Stretched);
        } else if path.is_none() {
            note(if p.field_refused { WarpState::FieldRefused } else { WarpState::BlockedByFg });
        }
    }
    let mut work = crate::framewarp::WarpWork::default();
    let mut field = p.warp_field.take();
    let mut field_recorded = false;
    let mut field_failed = false;
    // With the swap chain on a queue of its own (`crate::host::present_queue_wanted`),
    // nothing holds the graphics queue until frame generation has run: the
    // list below (the HUD-less copy, the tags' copies) and the present's copy
    // after it write what it reads, so they are not sent before it has read
    // the last present's (Streamline's inputs fence, long reached by now as a
    // rule).
    if crate::host::present_queue_active() {
        crate::streamline::wait_inputs_read();
    }
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    // The warp reads the title's picture from where it rests
                    // and puts it back; only an unwarped copy brackets it here.
                    let target = path.and_then(|path| {
                        let fw_in = crate::framewarp::WarpFrameInputs {
                            depth: inputs.copies.depth.clone(),
                            depth_size: inputs.render,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                            view,
                            consumed: inputs.consumed,
                        };
                        crate::framewarp::record_warp(host, list, shown, window, format, &fw_in, path, &mut work)
                    });
                    // After the first warp, write a zero field on still
                    // frames: never leave the preceding rotation in it.
                    if path == Some(crate::framewarp::WarpPath::RotationField) && (target.is_some() || field.is_some()) {
                        match crate::framewarp::field::Field::ensure(&mut field, &host.device, window) {
                            Ok(()) => {
                                field_recorded = field.as_ref().is_some_and(|f| {
                                    f.record(list, &view, &target.unwrap_or(view), constants.mvec_scale)
                                });
                                field_failed = !field_recorded;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "frame warp: could not create the DLSS-G distortion field");
                                field_failed = true;
                            }
                        }
                    }
                    let fw_src = work.output.as_ref().filter(|_| use_warped_picture(path, target.is_some(), field_recorded));
                    let (read, unread) = if fw_src.is_none() {
                        crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE)
                    } else {
                        Default::default()
                    };
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, fw_src.unwrap_or(&shown.texture));
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                    if fw_src.is_some() {
                        warped_for_present = Some(kept.clone());
                    }
                }
            }
        }
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                extent: extent(window[0], window[1]),
            }),
            field.as_ref().filter(|_| field_recorded).map(|f| crate::streamline::Tag {
                texture: &f.texture,
                state: crate::framewarp::field::REST.0 as u32,
                extent: extent(f.size[0], f.size[1]),
            }),
        );
    });
    p.retire(Box::new((hudless.clone(), inputs.copies.clone())));
    // Even a rejected warp recorded work on this list: kept until it has run.
    if work.output.is_some() || field_recorded {
        p.retire(Box::new((work, field.as_ref().filter(|_| field_recorded).cloned())));
    }
    if field_failed || (field_recorded && !tagged) {
        p.field_refused = true;
        crate::framewarp::note(crate::framewarp::WarpState::FieldRefused);
        tracing::warn!("frame warp: distortion field unavailable, leaving DLSS-G unwarped until resize");
    } else {
        p.warp_field = field;
    }
    if !ran || !tagged {
        *held(&SL_WARPED) = None;
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "tag_failed");
    }
    *held(&SL_WARPED) = warped_for_present;
    static REARM_GRACE: AtomicU32 = AtomicU32::new(0);
    const POST_REARM_GRACE: u32 = 5;
    let rearm = |requested, grace| {
        let result = crate::streamline::dlssg_rearm(requested);
        // Only allow estimated presentations after a successful off call.
        REARM_GRACE.store(if result.is_some() { grace } else { 0 }, Relaxed);
        result
    };
    let active_count = if focus_regained {
        let Some(rearmed) = rearm(count, POST_REARM_GRACE) else {
            // Focus recovery already cleared the previous view and tried Off.
            // Do not send a second slDLSSGSetOptions on this frame (#227).
            FAILED[Generator::Dlss.index()].fetch_add(1, Relaxed);
            SL_WAS_ON.store(false, Relaxed);
            tracing::warn!(
                requested = count,
                "DLSS frame generation: window focus regained; re-arm failed, will retry on the next eligible present"
            );
            return false;
        };
        tracing::info!(
            generated_each = rearmed,
            "DLSS frame generation: window focus regained; DLSS-G re-enable scheduled"
        );
        rearmed
    } else {
        let Some(active) = crate::streamline::dlssg(true, count) else {
            return off(&mut earlier, &FAILED[Generator::Dlss.index()], "dlssg_on_failed");
        };
        active
    };
    SL_WAS_ON.store(true, Relaxed);
    if active_count != count {
        SL_EACH.store(active_count, Relaxed);
        GENERATED_EACH.store(active_count, Relaxed);
    }
    *earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As upstream
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    let state = crate::streamline::dlssg_state();
    let (status, presented) = if let Some((status, presented, most)) = state {
        // The panel's shown rate (F9) counts only the frames Streamline actually
        // generated. Allow a brief post-rearm grace window (5 presents) so
        // Alt-Tab recovery does not flicker to 1x, but never fabricate generated
        // frames when DLSS-G has genuinely stopped (#157).
        let grace = REARM_GRACE.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        let extra = if presented >= 2 {
            REARM_GRACE.store(0, Relaxed);
            presented - 1
        } else if status == 0 && focused && grace > 0 {
            active_count
        } else {
            0
        };
        crate::overlay::perf::presented_more(u64::from(extra));
        // What the menu offers and a count asked for is held to (monotonic: a
        // transient 1 on resume never downgrades an offered 4x).
        raise_most(&DLSS_MOST, most);
        static STATUS: AtomicU32 = AtomicU32::new(0);
        if STATUS.swap(status, Relaxed) != status {
            tracing::warn!(
                status = format_args!("{status:#x}"),
                "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
                 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
            );
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            *last = Some(Instant::now());
            tracing::info!(
                status = format_args!("{status:#x}"),
                presented_each = presented,
                most_generated = most,
                hudless = hudless.is_some(),
                "DLSS frame generation: running"
            );
        }
        (status, presented)
    } else {
        // Issue #205: persistent slDLSSGGetState failures must still feed stuck-FG recovery
        // rather than silently bypassing it.
        (u32::MAX, 1)
    };
    static STUCK: AtomicU32 = AtomicU32::new(0);
    static TRIES: AtomicU32 = AtomicU32::new(0);
    static LAST_RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    const SL_STUCK_AFTER: u32 = 90;
    const SL_STUCK_TRIES: u32 = 3;
    const SL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
    if focus_regained || presented >= 2 {
        STUCK.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        *held(&LAST_RETRY) = None;
    } else if !focused {
        // While Alt-Tabbed / unfocused, DWM pauses DLSS-G frame pacing;
        // never burn retry attempts while unfocused.
        STUCK.store(0, Relaxed);
    } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
        let stuck = STUCK.fetch_add(1, Relaxed) + 1;
        if stuck >= SL_STUCK_AFTER {
            STUCK.store(0, Relaxed);
            let tries = TRIES.fetch_add(1, Relaxed) + 1;
            *held(&LAST_RETRY) = Some(Instant::now());
            // During stuck retries keep reporting only observed presentations.
            let outcome = if rearm(active_count, 0).is_some() {
                "DLSS-G re-enable scheduled"
            } else {
                "DLSS-G re-arm failed"
            };
            tracing::warn!(
                presents = SL_STUCK_AFTER,
                tries,
                state_ok = state.is_some(),
                status = format_args!("{status:#x}"),
                "DLSS frame generation: showed one frame per present; {outcome}"
            );
        }
    } else {
        // Issue #67 / #205: 30-fps pause/map screens or transient SDK errors can exhaust
        // SL_STUCK_TRIES while the window stays focused. After a cooldown, re-arm automatically
        // so gameplay recovers FG without needing an Alt-Tab cycle.
        let ready_to_rearm = held(&LAST_RETRY).is_some_and(|t| t.elapsed() >= SL_RETRY_COOLDOWN);
        if ready_to_rearm {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
            *held(&LAST_RETRY) = Some(Instant::now());
            *earlier = None;
            match rearm(active_count, POST_REARM_GRACE) {
                Some(rearmed) => tracing::info!(
                    generated_each = rearmed,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown elapsed after stuck retries; DLSS-G re-enable scheduled"
                ),
                None => tracing::warn!(
                    requested = active_count,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown re-arm failed; Streamline unavailable or refused slDLSSGSetOptions"
                ),
            }
        }
    }
    false
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        // Off for the resize (DLSS-G presents on a thread of its own while
        // on); the next frame with inputs turns it on again.
        crate::streamline::resizing();
        *held(&SL_EARLIER) = None;
        if let Some(p) = held(&SL_SIDE).as_ref() {
            p.wait();
        }
    }
    // The distortion field has the old size, and a refused one may be
    // taken at the new size: both are tried again. Lists that named the
    // field keep their own reference until they have run.
    if let Some(p) = held(&SL_SIDE).as_mut() {
        p.warp_field = None;
        p.field_refused = false;
    }
    crate::framewarp::clear_field_refused();
    MIDFRAME_TARGET.store(0, Release);
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    p.mid.observe.clear();
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.anchor = None;
    p.anew = true;
    p.earlier = None;
    p.wait();
}

/// `BEER_FG_PACE` (on unless `0`): the steps between our shown pictures
/// start when the card has made the first generated one, not at the title's
/// present. Only the layer's own frame generation (FSR) is paced here;
/// Streamline paces DLSS's.
fn fg_pace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_FG_PACE").map_or(true, |v| v.trim() != "0");
        if !on {
            tracing::info!("frame generation: pictures paced from the title's present (BEER_FG_PACE=0)");
        }
        on
    })
}

/// The longest [`pacer`] waits for the first generated picture, and so the
/// most the pictures that wait move: a step less a small margin.
/// `Shown::Kept` waits at `interval * each / (each + 1)` after the title's
/// present; moved by at most this it stays ahead of the next present at 2x,
/// 3x and 4x.
fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

/// How long [`pacer`] sleeps before it looks at the first generated picture
/// again: the time left under `most`, at most half a millisecond.
fn anchor_poll(most: Duration, took: Duration) -> Duration {
    let half_ms = Duration::from_micros(500);
    match most.checked_sub(took) {
        Some(left) if !left.is_zero() => left.min(half_ms),
        _ => half_ms,
    }
}

/// Whole milliseconds of `remaining` for a wait on the fence's event, at
/// most 250; none under a millisecond, where a kernel wait (whole
/// milliseconds) would overshoot the cap.
fn pacer_wait_ms(remaining: Duration) -> Option<u32> {
    match remaining.as_millis() {
        0 => None,
        ms => Some(ms.min(250) as u32),
    }
}

/// How [`pacer`] waits for the first generated picture.
#[derive(Debug, PartialEq, Eq)]
enum AnchorWait {
    /// On the fence's event `fence` and the wake event `wake`, at most `ms`
    /// milliseconds (on the condvar if the fence cannot be armed).
    Event { ms: u32, fence: HANDLE, wake: HANDLE },
    /// Looking at the fence until the cap (under a millisecond is left), and
    /// at the wake event `wake`.
    Spin { wake: HANDLE },
    /// On the condvar ([`anchor_poll`]), as without `BEER_FG_PACE_EVENT`.
    Poll,
}

/// [`AnchorWait`] for a wait `took` into its cap `most`: on the `events`
/// (the fence's and the wake event, where both were made, so only with
/// `BEER_FG_PACE_EVENT`) while the cap is ahead and the mid-frame pacer
/// times no completions (`observing`; it looks at them at every condvar
/// timeout), looking at the fence for the last fraction of a millisecond,
/// and on the condvar otherwise.
fn anchor_wait(took: Duration, most: Duration, observing: bool, events: Option<(HANDLE, HANDLE)>) -> AnchorWait {
    let Some((fence, wake)) = events.filter(|_| took < most && !observing) else {
        return AnchorWait::Poll;
    };
    match pacer_wait_ms(most - took) {
        Some(ms) => AnchorWait::Event { ms, fence, wake },
        None => AnchorWait::Spin { wake },
    }
}

/// The mid-frame pacer's last resort for the title's picture once the card
/// has made the first generated one at `since + took`: a step after that.
/// While the card is the limit `graphics_submitted` puts it in earlier, at
/// the armed share of the next frame's lists; if the processor stalls
/// before that, holding it longer would only leave the card idle.
fn midframe_safety_deadline(since: Instant, took: Duration, step: Duration) -> Instant {
    since + took + step
}

/// Moves the pictures that wait by `shift`, the time the first generated
/// picture took from the title's present at `start`. From 4x up (three or
/// more waiting) moving them all could use up the whole gap before the next
/// frame: they are fitted between the first generated picture and the title's
/// own picture's time instead, which never moves later. When the first one
/// was made only after that time, the generated ones are put at it and
/// [`next_due`] skips them. 2x and 3x move them all by `shift`.
fn anchor_deadlines(waiting: &mut VecDeque<(Instant, Shown)>, start: Instant, shift: Duration) {
    let n = waiting.len() as u32;
    if n >= 3 {
        let Some(&(last, _)) = waiting.back() else { return };
        let first = (start + shift).min(last);
        let span = last.saturating_duration_since(first);
        for (i, (at, _)) in waiting.iter_mut().enumerate() {
            *at = first + span * (i as u32 + 1) / n;
        }
    } else {
        for (at, _) in waiting {
            *at += shift;
        }
    }
}

/// The picture to show `now` of those that wait: the first that is due, or
/// with `BEER_FG_PACE` the newest that is due (a late pacer cannot show
/// pictures at times already past), never skipping the title's own.
fn next_due(waiting: &mut VecDeque<(Instant, Shown)>, now: Instant) -> Option<Shown> {
    if !fg_pace() {
        return waiting.pop_front().map(|(_, shown)| shown);
    }
    take_due(waiting, now).map(|(shown, skipped)| {
        DROPPED.fetch_add(skipped, Relaxed);
        shown
    })
}

/// [`next_due`]'s choice under `BEER_FG_PACE`: the newest picture due at
/// `now`, or the title's own if it is due first, and how many generated ones
/// were let go before it.
fn take_due(waiting: &mut VecDeque<(Instant, Shown)>, now: Instant) -> Option<(Shown, u64)> {
    let mut skipped = 0;
    while let Some(&(at, shown)) = waiting.front() {
        if at > now {
            break;
        }
        waiting.pop_front();
        if shown == Shown::Kept || waiting.front().is_none_or(|&(next, _)| next > now) {
            return Some((shown, skipped));
        }
        skipped += 1;
    }
    None
}

#[cfg(test)]
mod pace_tests {
    use super::{Duration, Instant, Shown, VecDeque, anchor_deadlines, anchor_poll, anchor_wait_cap, take_due};

    fn times(q: &VecDeque<(Instant, Shown)>) -> Vec<Instant> {
        q.iter().map(|(at, _)| *at).collect()
    }

    #[test]
    fn four_x_anchor_preserves_the_title_deadline() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut pending =
            VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
        anchor_deadlines(&mut pending, start, Duration::from_millis(6));
        assert_eq!(times(&pending), [at(12), at(18), at(24)]);

        // 5x and 6x: the title's own time stays, the generated ones are fitted before it.
        let mut five_x = VecDeque::from([
            (at(10), Shown::Generated(1)),
            (at(20), Shown::Generated(2)),
            (at(30), Shown::Generated(3)),
            (at(40), Shown::Kept),
        ]);
        anchor_deadlines(&mut five_x, start, Duration::from_millis(8));
        assert_eq!(times(&five_x), [at(16), at(24), at(32), at(40)]);
        let mut six_x = VecDeque::from([
            (at(8), Shown::Generated(1)),
            (at(16), Shown::Generated(2)),
            (at(24), Shown::Generated(3)),
            (at(32), Shown::Generated(4)),
            (at(40), Shown::Kept),
        ]);
        anchor_deadlines(&mut six_x, start, Duration::from_millis(5));
        assert_eq!(times(&six_x), [at(12), at(19), at(26), at(33), at(40)]);

        // 2x and 3x move them all.
        let mut two_x = VecDeque::from([(at(16), Shown::Kept)]);
        anchor_deadlines(&mut two_x, start, Duration::from_millis(6));
        assert_eq!(times(&two_x), [at(22)]);
        let mut three_x = VecDeque::from([(at(10), Shown::Generated(1)), (at(20), Shown::Kept)]);
        anchor_deadlines(&mut three_x, start, Duration::from_millis(6));
        assert_eq!(times(&three_x), [at(16), at(26)]);

        // A first picture made after the title's time keeps the title at 24 ms;
        // the late generated ones are put at it and skipped.
        let mut late =
            VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
        anchor_deadlines(&mut late, start, Duration::from_millis(30));
        assert_eq!(times(&late), [at(24), at(24), at(24)]);
        assert!(take_due(&mut late, at(24)) == Some((Shown::Kept, 2)));
        assert!(late.is_empty());
    }

    #[test]
    fn four_x_wake_past_the_cap_keeps_the_title_deadline() {
        // At 4x: a 32 ms title interval, the first picture made at 25 ms, the
        // move held to `anchor_wait_cap` (7 ms).
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let most = anchor_wait_cap(Duration::from_millis(32), 3);
        assert_eq!(most, Duration::from_millis(7));
        let took = Duration::from_millis(25);
        let mut pending =
            VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
        anchor_deadlines(&mut pending, start, took.min(most));
        assert_eq!(pending.back().map(|&(at, _)| at), Some(at(24)));
        assert!(take_due(&mut pending, start + took) == Some((Shown::Kept, 2)));
        assert!(pending.is_empty());
    }

    #[test]
    fn late_pacer_skips_only_superseded_generated_pictures() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let batch =
            || VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
        let mut q = batch();
        assert!(take_due(&mut q, at(7)).is_none());
        for (ms, want) in [(8, Shown::Generated(1)), (16, Shown::Generated(2)), (24, Shown::Kept)] {
            assert!(take_due(&mut q, at(ms)) == Some((want, 0)));
        }
        let mut q = batch();
        assert!(take_due(&mut q, at(17)) == Some((Shown::Generated(2), 1)));
        assert!(take_due(&mut q, at(24)) == Some((Shown::Kept, 0)));
        let mut q = batch();
        assert!(take_due(&mut q, at(40)) == Some((Shown::Kept, 2)));
        assert!(q.is_empty());
    }

    #[test]
    fn anchor_wait_cap_keeps_kept_before_next_present() {
        for interval_ms in [8u64, 16, 33, 66] {
            let interval = Duration::from_millis(interval_ms);
            for each in 1..=3u32 {
                let cap = anchor_wait_cap(interval, each);
                // `Kept` waits at interval * each / (each + 1); moved by the cap it
                // still comes before the next present.
                let kept = interval * each / (each + 1);
                assert!(kept + cap < interval, "{interval_ms} ms, {each}");
                assert!(cap > Duration::ZERO);
            }
        }
        assert_eq!(anchor_wait_cap(Duration::from_millis(66), 1), Duration::from_millis(32));
        assert_eq!(anchor_wait_cap(Duration::from_millis(34), 1), Duration::from_millis(16));
    }

    #[test]
    fn anchor_poll_stays_under_the_cap() {
        let ms = Duration::from_millis;
        assert_eq!(anchor_poll(ms(10), ms(2)), Duration::from_micros(500));
        assert_eq!(anchor_poll(ms(10), Duration::from_micros(9_800)), Duration::from_micros(200));
        assert_eq!(anchor_poll(ms(10), ms(10)), Duration::from_micros(500));
        assert_eq!(anchor_poll(ms(10), ms(12)), Duration::from_micros(500));
    }
}

#[cfg(test)]
mod pacer_wait_tests {
    use super::{AnchorWait, Duration, HANDLE, Instant, Midframe, anchor_wait, c_void, midframe_safety_deadline, pacer_wait_ms};

    #[test]
    fn the_anchor_wait_is_on_the_events_only_while_the_cap_is_ahead_and_nothing_is_timed() {
        let ms = Duration::from_millis;
        let us = Duration::from_micros;
        let (fence, wake) = (HANDLE(1 as *mut c_void), HANDLE(2 as *mut c_void));
        let events = Some((fence, wake));
        assert_eq!(anchor_wait(ms(1), ms(10), false, events), AnchorWait::Event { ms: 9, fence, wake });
        assert_eq!(anchor_wait(us(9_500), ms(10), false, events), AnchorWait::Spin { wake });
        // Past the cap (a wait armed for the mid-frame pacer), while the
        // mid-frame pacer times completions, or without events (the switch
        // off): the condvar, as before.
        assert_eq!(anchor_wait(ms(10), ms(10), false, events), AnchorWait::Poll);
        assert_eq!(anchor_wait(ms(12), ms(10), false, events), AnchorWait::Poll);
        assert_eq!(anchor_wait(ms(1), ms(10), true, events), AnchorWait::Poll);
        assert_eq!(anchor_wait(ms(1), ms(10), false, None), AnchorWait::Poll);
    }

    #[test]
    fn the_event_wait_is_in_whole_milliseconds_up_to_a_quarter_second() {
        assert_eq!(pacer_wait_ms(Duration::from_micros(999)), None);
        assert_eq!(pacer_wait_ms(Duration::from_micros(1_999)), Some(1));
        assert_eq!(pacer_wait_ms(Duration::from_millis(16)), Some(16));
        assert_eq!(pacer_wait_ms(Duration::from_secs(5)), Some(250));
    }

    #[test]
    fn the_midframe_pacer_arms_only_at_2x_with_lists_to_split() {
        let mut m = Midframe::new();
        // Nothing seen yet, or too few lists a frame: not armed.
        assert_eq!(m.arm_for_next_frame(0, 1), 0);
        assert_eq!(m.arm_for_next_frame(3, 1), 0);
        let mut m = Midframe::new();
        assert_eq!(m.arm_for_next_frame(40, 1), 20);
        // 3x and 4x: not armed.
        assert_eq!(m.arm_for_next_frame(40, 2), 0);
        assert_eq!(m.arm_for_next_frame(40, 3), 0);
        // The count is smoothed: one frame of 80 moves it by 15 %.
        assert_eq!(m.arm_for_next_frame(80, 1), 23);
    }

    #[test]
    fn the_split_moves_toward_even_steps_on_the_card() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut m = Midframe::new();
        // The title's picture put in 4 ms after the generated one, 26 ms to
        // the next: the share goes up so it goes in later, never past 0.9.
        let mut at = t;
        for _ in 0..40 {
            m.record_gpu_completion(at, true, false);
            m.record_gpu_completion(at + ms(4), false, true);
            at += ms(30);
        }
        assert!(m.split_frac > 0.5, "{}", m.split_frac);
        assert!(m.split_frac <= 0.90);
        // 26 ms after it and 4 ms to the next: it comes down.
        let mut late = Midframe::new();
        let mut at = t;
        for _ in 0..40 {
            late.record_gpu_completion(at, true, false);
            late.record_gpu_completion(at + ms(26), false, true);
            at += ms(30);
        }
        assert!(late.split_frac < 0.5 && late.split_frac >= 0.10, "{}", late.split_frac);
        // Even steps leave it where it is.
        let mut even = Midframe::new();
        let mut at = t;
        for _ in 0..20 {
            even.record_gpu_completion(at, true, false);
            even.record_gpu_completion(at + ms(15), false, true);
            at += ms(30);
        }
        assert!((even.split_frac - 0.5).abs() < 1e-9, "{}", even.split_frac);
        // Pictures the pacer did not put in teach it nothing.
        let mut timed = Midframe::new();
        let mut at = t;
        for _ in 0..20 {
            timed.record_gpu_completion(at, true, false);
            timed.record_gpu_completion(at + ms(4), false, false);
            at += ms(30);
        }
        assert!((timed.split_frac - 0.5).abs() < 1e-9);
    }

    #[test]
    fn the_pictures_looked_after_are_capped_and_drain_to_none() {
        let t = Instant::now();
        let mut m = Midframe::new();
        for value in 1..=40u64 {
            m.push_observe(value, value % 2 == 1, false);
            assert!(m.observe.len() <= Midframe::OBSERVED);
        }
        assert_eq!(m.observe.len(), Midframe::OBSERVED);
        // Only those the fence has passed go.
        m.drain_done(30, t);
        assert_eq!(m.observe.len(), 10);
        m.drain_done(40, t);
        assert!(m.observe.is_empty());
    }

    #[test]
    fn the_safety_deadline_is_a_step_after_the_generated_picture_was_made() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(midframe_safety_deadline(t, ms(9), ms(16)), t + ms(25));
    }
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    // `BEER_FG_PACE_EVENT`: this thread's event for our fence's completions,
    // and the event that wakes it when the title's next frame comes.
    // SAFETY: plain auto-reset event creation.
    let fence_event = if pace_event() { unsafe { CreateEventW(None, false, false, None) }.ok() } else { None };
    let wake_event = pacer_wake_event();
    let midframe = midframe_on();
    let mut presenting = held(&PRESENTING);
    loop {
        if midframe && let Some(p) = presenting.as_mut() {
            p.mid.drain_completed(&p.fence);
        }
        // The first generated picture not yet made (`BEER_FG_PACE`): once the
        // card has made it, the pictures that wait move by the time that
        // took, so that each follows the one before by a whole step. Waited
        // for and moved by at most `anchor_wait_cap`, so the title's own
        // picture stays ahead of its next present; from 4x up
        // `anchor_deadlines` keeps that picture at its own time and fits the
        // generated ones before it. While the mid-frame pacer is armed the
        // wait goes on past the cap: `graphics_submitted` shows the title's
        // picture then.
        if let Some(p) = presenting.as_mut()
            && let Some((value, since)) = p.anchor
        {
            // SAFETY: our fence.
            let made = unsafe { p.fence.GetCompletedValue() } >= value;
            let took = since.elapsed();
            let each = (p.waiting.len() as u32).max(generated_each()).max(1);
            let most = anchor_wait_cap(p.interval, each);
            let mid_armed = midframe && MIDFRAME_TARGET.load(Acquire) != 0;
            if made || (!mid_armed && took >= most) {
                p.anchor = None;
                if !made {
                    PACE_CAPPED.fetch_add(1, Relaxed);
                }
                if mid_armed {
                    let step = p.interval / (each + 1);
                    if took < step / 2 {
                        // A shallow queue on the card (the processor is the
                        // limit, a cap, a menu): the processor's clock paces.
                        MIDFRAME_TARGET.store(0, Release);
                        for (at, _) in p.waiting.iter_mut() {
                            *at += took;
                        }
                    } else {
                        // A deep queue (the card is the limit): the title's
                        // picture goes in at the armed share of the next
                        // frame's lists, at the latest a step after this one.
                        let safety = midframe_safety_deadline(since, took, step);
                        for (at, _) in p.waiting.iter_mut() {
                            *at = safety;
                        }
                    }
                } else {
                    anchor_deadlines(&mut p.waiting, since, took.min(most));
                }
            } else {
                let observing = midframe && !p.mid.observe.is_empty();
                match anchor_wait(took, most, observing, fence_event.zip(wake_event)) {
                    AnchorWait::Event { ms, fence: fe, wake: we } => {
                        let fence = p.fence.clone();
                        // SAFETY: our fence and a live event; a stale signal
                        // is cleared first.
                        let armed = unsafe {
                            let _ = ResetEvent(fe);
                            fence.SetEventOnCompletion(value, fe)
                        }
                        .is_ok();
                        if armed {
                            drop(presenting);
                            // SAFETY: live event handles, a finite wait.
                            unsafe { WaitForMultipleObjects(&[fe, we], false, ms) };
                            presenting = held(&PRESENTING);
                        } else {
                            presenting = WAITING
                                .wait_timeout(presenting, anchor_poll(most, took))
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                    }
                    AnchorWait::Spin { wake: we } => {
                        // Under a millisecond left: a kernel wait would
                        // overshoot the cap; the fence and the wake event
                        // are looked at, yielding in between.
                        let fence = p.fence.clone();
                        let deadline = since + most;
                        drop(presenting);
                        while Instant::now() < deadline {
                            // SAFETY: our fence and a live event; a 0 ms wait never blocks.
                            if unsafe { fence.GetCompletedValue() } >= value
                                || unsafe { WaitForSingleObject(we, 0) } == WAIT_OBJECT_0
                            {
                                break;
                            }
                            std::thread::yield_now();
                        }
                        presenting = held(&PRESENTING);
                    }
                    AnchorWait::Poll => {
                        presenting = WAITING
                            .wait_timeout(presenting, anchor_poll(most, took))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                }
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at));
        // The mid-frame pacer times the card's completions it looks after:
        // it looks at them at least every half millisecond.
        let observing = midframe && presenting.as_ref().is_some_and(|p| !p.mid.observe.is_empty());
        let half_ms = Duration::from_micros(500);
        presenting = match due {
            None if observing => WAITING.wait_timeout(presenting, half_ms).unwrap_or_else(|e| e.into_inner()).0,
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    let wait = if observing { (at - now).min(half_ms) } else { at - now };
                    WAITING.wait_timeout(presenting, wait).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some(shown) = next_due(&mut p.waiting, now)
                    {
                        let _zone = beer_tracy::zone!("frame generation: show a waiting picture");
                        let before = p.sent;
                        p.show(host, shown);
                        if midframe {
                            MIDFRAME_TARGET.store(0, Release);
                            if p.sent > before {
                                p.mid.push_observe(p.sent, false, false);
                            }
                        }
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
    let capped = PACE_CAPPED.swap(0, Relaxed);
    if capped != 0 {
        tracing::debug!(
            "  frame generation pacing: {:.2} waits a frame for the first generated picture ended at their cap",
            capped as f64 / frames
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, COPY_SLOTS, CopySlot, copy_slot};

    #[test]
    fn distortion_field_and_warped_picture_are_paired() {
        use crate::framewarp::WarpPath::{FrameGeneration, RotationField};
        for recorded in [false, true] {
            assert!(!super::use_warped_picture(None, true, recorded));
            assert!(!super::use_warped_picture(Some(RotationField), false, recorded));
            assert!(!super::use_warped_picture(Some(FrameGeneration), false, recorded));
            assert!(super::use_warped_picture(Some(FrameGeneration), true, recorded));
            assert_eq!(super::use_warped_picture(Some(RotationField), true, recorded), recorded);
        }
    }

    #[test]
    fn input_copy_pool_uses_only_idle_slots() {
        let pool: Vec<_> = (0..COPY_SLOTS).map(Arc::new).collect();
        let mut in_flight = pool.clone();
        assert_eq!(copy_slot(&pool[..COPY_SLOTS - 1], |_| true), Some(CopySlot::New));
        assert_eq!(copy_slot(&pool, |_| true), None);

        let last = COPY_SLOTS - 1;
        in_flight.pop();
        assert_eq!(copy_slot(&pool, |&key| key == last), Some(CopySlot::Reuse(last)));
        assert_eq!(copy_slot(&pool, |&key| key == 0), Some(CopySlot::Replace(last)));
    }

    #[test]
    fn nr_leaves_inputs_for_a_later_consumer_and_takes_them_otherwise() {
        for value in [Some(7), None] {
            let mut slot = value;
            assert_eq!(super::read_nr(&mut slot, true, |i| Some(*i)), value);
            assert_eq!(slot, value);
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), value);
            assert_eq!(slot, None);
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), None);
        }
    }
}

/// Streamline's `mvecScale` from the upscaler's motion vector scale (to
/// pixels of the vectors' texture) and that texture's size. A scale of 0
/// says the vectors are already normalised: 1, not 1 over the size, which
/// shrank every vector to almost nothing and left a halo around whatever
/// moved in the generated frames.
fn mvec_scale(vectors_scale: [f32; 2], vectors_size: [u32; 2]) -> [f32; 2] {
    [0, 1].map(|i| if vectors_scale[i] == 0.0 { 1.0 } else { vectors_scale[i] / vectors_size[i].max(1) as f32 })
}

/// `BEER_FG_OLD_MVEC_SCALE=1`: a scale of 0 taken as 1 pixel, as in 0.10.
fn old_mvec_scale() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| matches!(std::env::var("BEER_FG_OLD_MVEC_SCALE").ok().as_deref().map(str::trim), Some("1")))
}

#[cfg(test)]
#[test]
fn a_zero_motion_vector_scale_is_one_not_one_pixel() {
    assert_eq!(mvec_scale([0.0, 0.0], [2560, 1440]), [1.0, 1.0]);
    assert_eq!(mvec_scale([0.0, -720.0], [1920, 1080]), [1.0, -720.0 / 1080.0]);
    assert_eq!(mvec_scale([1920.0, 1080.0], [1920, 1080]), [1.0, 1.0]);
    assert_eq!(mvec_scale([0.0, 0.0], [0, 0]), [1.0, 1.0]);
}
