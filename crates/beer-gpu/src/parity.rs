//! `BEER_LIGHTING_PARITY=<path>` (diagnostics builds; off): what the split
//! lighting phase (or phase 11, `BEER_PARITY_PHASE=11`) records, draw by
//! draw, for comparing a split run with an unsplit one. Each bind of a
//! recording thread that runs a part is noted with the part (its role, set
//! by the scheduler), the last lighting marker it passed, whether it is a
//! dispatch, its targets, a hash of its programs, its viewport, which root
//! slots hold something, how many views it reads are null, and a hash of
//! its root constants. Frames 160 to 162 with 200 or more such binds are
//! appended to the file, the parts' binds in role order (A, A2, B, C); then
//! the notes stop. Off, nothing is noted.
//!
//! The notes are held until the frame's end, in four lists of at most
//! [`MOST_A_PART`] each: binds past that are counted and dropped.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// One bind of a part's draw or dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParityDraw {
    pub role: u8,
    pub marker: u8,
    pub compute: bool,
    pub rt_count: u8,
    pub has_dsv: bool,
    pub shader_hash: u64,
    pub vp_w: u32,
    pub vp_h: u32,
    pub root_mask: u64,
    /// Null root views (high 16 bits) and null table entries (low 16).
    pub null_roots: u32,
    pub const_hash: u64,
}

/// Binds a part's list holds at most before a frame's end.
pub const MOST_A_PART: usize = 16_384;
/// Binds a frame needs to be written (fewer: the phase did not run split).
const LEAST_A_FRAME: usize = 200;
/// The frames written (counted among those with enough binds).
const FIRST_FRAME: u64 = 160;
const LAST_FRAME: u64 = 162;

static ENABLED: AtomicBool = AtomicBool::new(false);
static PATH: OnceLock<String> = OnceLock::new();
static FRAMES: AtomicU64 = AtomicU64::new(0);
static BUF: Mutex<[Vec<ParityDraw>; 4]> = Mutex::new([Vec::new(), Vec::new(), Vec::new(), Vec::new()]);
/// Binds held now, and binds dropped past [`MOST_A_PART`].
static HELD: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The part this thread runs (0: none) and the last marker it passed.
    static ROLE: std::cell::Cell<(u8, u8)> = const { std::cell::Cell::new((0, 0)) };
}

/// Reads `BEER_LIGHTING_PARITY` (once); true where it names a file.
pub fn init() -> bool {
    static INIT: OnceLock<bool> = OnceLock::new();
    *INIT.get_or_init(|| {
        let path = std::env::var("BEER_LIGHTING_PARITY").unwrap_or_default();
        let path = path.trim();
        if path.is_empty() {
            return false;
        }
        let _ = PATH.set(path.to_owned());
        ENABLED.store(true, Ordering::Release);
        tracing::info!(
            path,
            phase = phase(),
            "lighting parity: a split phase's binds noted, frames {FIRST_FRAME} to {LAST_FRAME} written (BEER_LIGHTING_PARITY)"
        );
        true
    })
}

/// Whether binds are being noted.
#[inline]
pub fn active() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// `BEER_PARITY_PHASE`: the phase whose parts are noted, 1 (the lighting
/// phase, the default) or 11.
pub fn phase() -> u32 {
    static PHASE: OnceLock<u32> = OnceLock::new();
    *PHASE.get_or_init(|| phase_from(std::env::var("BEER_PARITY_PHASE").ok().as_deref()))
}

fn phase_from(text: Option<&str>) -> u32 {
    match text.map(str::trim).and_then(|t| t.parse::<u32>().ok()) {
        Some(11) => 11,
        _ => 1,
    }
}

/// This thread runs part `role` (1 to 4; 0: none), starting at `marker`.
pub fn set_role(role: u8, marker: u8) {
    if active() || role == 0 {
        ROLE.with(|c| c.set((role, marker)));
    }
}

/// This thread passed lighting marker `marker` (noted while it runs a part).
pub fn set_marker(marker: u8) {
    if active() {
        ROLE.with(|c| {
            let (role, _) = c.get();
            if role != 0 {
                c.set((role, marker));
            }
        });
    }
}

/// The part this thread runs (0: none).
pub fn role() -> u8 {
    if active() { ROLE.with(|c| c.get().0) } else { 0 }
}

/// A bind of this thread's part.
pub(crate) fn record(mut d: ParityDraw) {
    let (role, marker) = ROLE.with(|c| c.get());
    if role == 0 {
        return;
    }
    d.role = role;
    d.marker = marker;
    push(d);
}

fn push(d: ParityDraw) {
    let slot = usize::from(d.role.saturating_sub(1)).min(3);
    let mut buf = BUF.lock().unwrap_or_else(|e| e.into_inner());
    if buf[slot].len() >= MOST_A_PART {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    buf[slot].push(d);
    HELD.fetch_add(1, Ordering::Relaxed);
}

/// Binds held until the frame's end now.
pub fn held() -> usize {
    HELD.load(Ordering::Relaxed)
}

/// The frame's render phases are done: its binds written if it is one of
/// the frames asked for, and let go either way.
pub fn finish_frame() {
    if !active() {
        return;
    }
    let parts = take();
    let Some(n) = count_frame(&parts) else { return };
    if n > LAST_FRAME {
        ENABLED.store(false, Ordering::Release);
        // Nothing more is noted: let go of what a late bind left.
        drop(take());
        tracing::info!(dropped = DROPPED.load(Ordering::Relaxed), "lighting parity: done");
        return;
    }
    if n < FIRST_FRAME {
        return;
    }
    if let Some(path) = PATH.get() {
        match std::fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(mut f) => {
                let _ = write_frame(&mut f, n, &parts);
            }
            Err(e) => tracing::warn!("lighting parity: {path}: {e}"),
        }
    }
}

fn take() -> [Vec<ParityDraw>; 4] {
    let mut buf = BUF.lock().unwrap_or_else(|e| e.into_inner());
    let parts = std::mem::take(&mut *buf);
    HELD.fetch_sub(parts.iter().map(Vec::len).sum(), Ordering::Relaxed);
    parts
}

/// The frame's number among those with enough binds, if it has enough.
fn count_frame(parts: &[Vec<ParityDraw>; 4]) -> Option<u64> {
    let total: usize = parts.iter().map(Vec::len).sum();
    (total >= LEAST_A_FRAME).then(|| FRAMES.fetch_add(1, Ordering::Relaxed) + 1)
}

fn write_frame(f: &mut impl Write, n: u64, parts: &[Vec<ParityDraw>; 4]) -> std::io::Result<()> {
    let total: usize = parts.iter().map(Vec::len).sum();
    writeln!(
        f,
        "=== FRAME {n} total={total} s0={} s1={} s2={} s3={} ===",
        parts[0].len(),
        parts[1].len(),
        parts[2].len(),
        parts[3].len()
    )?;
    for (i, d) in parts.iter().flatten().enumerate() {
        writeln!(
            f,
            "{i:04} role={} m={:#04x} cmp={} rt={} dsv={} vp={}x{} sh={:016x} rmask={:016x} null={} ch={:016x}",
            d.role,
            d.marker,
            u8::from(d.compute),
            d.rt_count,
            u8::from(d.has_dsv),
            d.vp_w,
            d.vp_h,
            d.shader_hash,
            d.root_mask,
            d.null_roots,
            d.const_hash,
        )?;
    }
    Ok(())
}

/// FNV-1a over `bytes`, from `hash`.
pub(crate) fn fnv(mut hash: u64, bytes: impl IntoIterator<Item = u8>) -> u64 {
    for b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// FNV-1a's start.
pub(crate) const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phase_is_1_unless_11() {
        assert_eq!(phase_from(None), 1);
        assert_eq!(phase_from(Some(" 11 ")), 11);
        assert_eq!(phase_from(Some("1")), 1);
        assert_eq!(phase_from(Some("7")), 1);
        assert_eq!(phase_from(Some("x")), 1);
    }

    #[test]
    fn the_parts_lists_are_capped_and_let_go_at_the_frames_end() {
        // (The lists are the process's: this test alone fills them.)
        let d = |role| ParityDraw { role, ..ParityDraw::default() };
        for _ in 0..MOST_A_PART + 10 {
            push(d(1));
        }
        push(d(3));
        push(d(9));
        assert_eq!(held(), MOST_A_PART + 2);
        assert_eq!(DROPPED.load(Ordering::Relaxed), 10);
        let parts = take();
        assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [MOST_A_PART, 0, 1, 1]);
        assert_eq!(held(), 0);
        assert!(take().iter().all(Vec::is_empty));
    }

    #[test]
    fn a_frame_is_written_in_role_order() {
        let d = |role, marker| ParityDraw { role, marker, compute: role == 2, shader_hash: 0xab, ..ParityDraw::default() };
        let parts = [vec![d(1, 0x3e)], vec![d(2, 0x46)], vec![], vec![d(4, 0x49)]];
        let mut out = Vec::new();
        write_frame(&mut out, 160, &parts).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "=== FRAME 160 total=3 s0=1 s1=1 s2=0 s3=1 ===");
        assert!(lines[1].starts_with("0000 role=1 m=0x3e cmp=0"), "{}", lines[1]);
        assert!(lines[2].starts_with("0001 role=2 m=0x46 cmp=1"), "{}", lines[2]);
        assert!(lines[3].starts_with("0002 role=4 m=0x49"), "{}", lines[3]);
        assert!(lines[3].contains("sh=00000000000000ab"));
    }

    #[test]
    fn fnv_is_fnv_1a() {
        assert_eq!(fnv(FNV_START, *b""), FNV_START);
        assert_eq!(fnv(FNV_START, *b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
